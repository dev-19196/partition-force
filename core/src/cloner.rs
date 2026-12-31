//! Clone disk: tạo bảng phân vùng mới cùng kiểu trên disk đích, copy từng partition theo ánh xạ offset.
//!
//! Thứ tự an toàn: copy dữ liệu TRƯỚC, ghi bảng phân vùng SAU CÙNG (sector 0 ghi cuối).
//! Bị ngắt giữa chừng → disk đích vẫn không có bảng hợp lệ → chạy lại từ đầu.
//! Disk đích phải không có partition nào (RAW hoặc bảng rỗng). Nguồn chỉ đọc.

use crate::device::{AlignedBuf, BlockDevice};
use crate::error::{invalid, Error, Result};
use crate::mover::{Progress, ALIGNMENT, DEFAULT_CHUNK};
use crate::table::{self, is_mbr_container, DiskLayout, PartitionStyle};
use serde::Deserialize;

/// Microsoft Reserved Partition — không chứa dữ liệu, được ghi đè khi clone.
pub const MSR_TYPE: &str = "{E3C9E316-0B5C-4DB8-817D-F92DF00215AE}";

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloneMap {
    pub src_offset: u64,
    pub dst_offset: u64,
}

/// Phân tích "src:dst,src:dst" (byte) — dạng dùng cho CLI.
pub fn parse_maps(s: &str) -> Result<Vec<CloneMap>> {
    s.split(',')
        .filter(|p| !p.trim().is_empty())
        .map(|p| {
            let (a, b) = p.split_once(':').ok_or_else(|| Error::Invalid(format!("map sai: {p}")))?;
            let num = |x: &str| x.trim().parse::<u64>().map_err(|_| Error::Invalid(format!("map sai: {p}")));
            Ok(CloneMap { src_offset: num(a)?, dst_offset: num(b)? })
        })
        .collect()
}

/// - `new_disk_id`: GPT = GUID; MBR = signature hex 8 ký tự. Truyền id của nguồn để clone y hệt (thay disk boot).
/// - `keep_part_ids`: giữ GUID từng partition (GPT). Cần khi muốn boot từ disk mới mà không sửa BCD.
#[allow(clippy::too_many_arguments)]
pub fn clone_disk(
    src: &dyn BlockDevice,
    dst: &dyn BlockDevice,
    maps: &[CloneMap],
    new_disk_id: &str,
    keep_part_ids: bool,
    chunk: u64,
    progress: Progress,
) -> Result<DiskLayout> {
    if src.sector_size() != dst.sector_size() {
        return Err(Error::Unsupported(format!(
            "sector khác nhau ({} vs {} byte)",
            src.sector_size(),
            dst.sector_size()
        )));
    }
    let ss = dst.sector_size() as u64;
    let chunk = if chunk == 0 { DEFAULT_CHUNK } else { chunk };
    if chunk % ss != 0 {
        return invalid("chunk phải là bội số sector");
    }
    if maps.is_empty() {
        return invalid("không có partition nào để clone");
    }

    // --- đích phải trống (RAW, bảng rỗng, hoặc chỉ có MSR do Windows tạo khi khởi tạo GPT) ---
    if let Ok(l) = table::read_layout(dst) {
        let real = l.partitions.iter().filter(|p| !p.type_id.eq_ignore_ascii_case(MSR_TYPE)).count();
        if real > 0 {
            return invalid(format!("disk đích còn {real} partition — xóa hết trước khi clone"));
        }
    }

    // --- nguồn + ánh xạ ---
    let src_layout = table::read_layout(src)?;
    let style = src_layout.style;
    let (u_start, u_end) = match style {
        PartitionStyle::Gpt => table::new_gpt_usable(dst),
        PartitionStyle::Mbr => table::new_mbr_usable(dst),
    };
    if style == PartitionStyle::Mbr && maps.len() > 4 {
        return invalid("MBR tối đa 4 partition");
    }

    struct Item {
        src_offset: u64,
        dst_offset: u64,
        length: u64,
        template: table::RawEntry,
    }
    let mut items = Vec::with_capacity(maps.len());
    for m in maps {
        let p = src_layout
            .partitions
            .iter()
            .find(|p| p.offset == m.src_offset)
            .ok_or_else(|| Error::Invalid(format!("nguồn: không có partition tại byte {}", m.src_offset)))?;
        if style == PartitionStyle::Mbr && is_mbr_container(&p.type_id) {
            return Err(Error::Unsupported("clone disk MBR có extended partition".into()));
        }
        if items.iter().any(|i: &Item| i.src_offset == m.src_offset) {
            return invalid(format!("partition tại {} được ánh xạ hai lần", m.src_offset));
        }
        if m.dst_offset % ALIGNMENT != 0 && m.dst_offset != m.src_offset {
            return invalid("vị trí đích phải căn 1 MiB (hoặc giữ nguyên vị trí nguồn)");
        }
        if m.dst_offset % ss != 0 || m.dst_offset < u_start || m.dst_offset + p.length > u_end {
            return invalid(format!("partition tại {} không vừa disk đích ở vị trí {}", m.src_offset, m.dst_offset));
        }
        items.push(Item {
            src_offset: m.src_offset,
            dst_offset: m.dst_offset,
            length: p.length,
            template: table::read_raw_entry(src, p.slot)?,
        });
    }
    items.sort_by_key(|i| i.dst_offset);
    for w in items.windows(2) {
        if w[0].dst_offset + w[0].length > w[1].dst_offset {
            return invalid("các partition đích chồng lên nhau");
        }
    }

    // id disk mới (parse trước khi ghi gì)
    let disk_guid = (style == PartitionStyle::Gpt).then(|| table::parse_guid(new_disk_id)).transpose()?;
    let mbr_sig = match style {
        PartitionStyle::Mbr => Some(
            u32::from_str_radix(new_disk_id.trim(), 16)
                .map_err(|_| Error::Invalid(format!("signature MBR không hợp lệ: {new_disk_id}")))?,
        ),
        PartitionStyle::Gpt => None,
    };

    // --- copy dữ liệu ---
    let total: u64 = items.iter().map(|i| i.length).sum();
    let mut done_total = 0u64;
    let mut buf = AlignedBuf::new(chunk as usize);
    let mut fs = Vec::with_capacity(items.len());
    for it in &items {
        let mut done = 0u64;
        let mut detected = None;
        while done < it.length {
            if !progress(done_total, total) {
                return Err(Error::Cancelled);
            }
            let c = chunk.min(it.length - done);
            let data = &mut buf[..c as usize];
            src.read_at(it.src_offset + done, data)?;
            if done == 0 {
                detected = table::detect_fs(data);
            }
            dst.write_at(it.dst_offset + done, data)?;
            done += c;
            done_total += c;
        }
        fs.push(detected);
    }

    // MBR: copy vùng boot loader sau sector 0 (GRUB…) tới partition đầu tiên, tối đa 1 MiB
    if style == PartitionStyle::Mbr {
        let first_src = src_layout.partitions.iter().map(|p| p.offset).min().unwrap_or(ALIGNMENT);
        let first_dst = items.first().map(|i| i.dst_offset).unwrap_or(ALIGNMENT);
        let gap_end = first_src.min(first_dst).min(ALIGNMENT);
        if gap_end > ss {
            let mut gap = AlignedBuf::new((gap_end - ss) as usize);
            src.read_at(ss, &mut gap)?;
            dst.write_at(ss, &gap)?;
        }
    }
    dst.flush()?;

    // --- ghi bảng (cuối cùng) ---
    match style {
        PartitionStyle::Gpt => {
            let entries: Vec<[u8; 128]> = items
                .iter()
                .map(|it| {
                    let unique = match (keep_part_ids, it.template.gpt_unique()) {
                        (true, Some(u)) => u,
                        _ => uuid::Uuid::new_v4().to_bytes_le(),
                    };
                    let first = it.dst_offset / ss;
                    table::gpt_entry_from(&it.template, first, first + it.length / ss - 1, unique)
                })
                .collect();
            table::write_new_gpt(dst, disk_guid.unwrap(), &entries)?;
        }
        PartitionStyle::Mbr => {
            let boot = table::read_sectors(src, 0, 1)?;
            let entries = items
                .iter()
                .zip(&fs)
                .map(|(it, f)| {
                    let lba = u32::try_from(it.dst_offset / ss).map_err(|_| Error::Invalid("vượt 32-bit LBA".into()))?;
                    let n = u32::try_from(it.length / ss).map_err(|_| Error::Invalid("partition quá lớn cho MBR".into()))?;
                    table::mbr_entry_from(&it.template, *f, lba, n)
                })
                .collect::<Result<Vec<_>>>()?;
            table::write_new_mbr(dst, &boot[..440], mbr_sig.unwrap(), &entries)?;
        }
    }
    dst.refresh_os_view()?;
    progress(total, total);
    table::read_layout(dst)
}
