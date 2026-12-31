//! Sao chép partition sang vùng trống (cùng disk hoặc disk khác).
//!
//! An toàn theo thiết kế: nguồn chỉ đọc; bảng phân vùng đích chỉ được sửa SAU khi copy + flush xong.
//! Dừng/mất điện giữa chừng → vùng đích vẫn là vùng trống, chỉ cần chạy lại.

use crate::device::{AlignedBuf, BlockDevice, VolumeLocks};
use crate::error::{invalid, Error, Result};
use crate::mover::{Progress, ALIGNMENT, DEFAULT_CHUNK};
use crate::table::{self, is_mbr_container, PartitionStyle};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CopyResult {
    pub slot: u32,
    pub offset: u64,
    pub length: u64,
    pub file_system: Option<String>,
}

/// Khóa volume nguồn để dữ liệu nhất quán. Partition khởi động (ESP, Active) của Windows đang chạy luôn có file mở và
/// hầu như không bị ghi: không khóa được thì vẫn đọc, và không bao giờ ép dismount.
pub(crate) fn lock_source(src: &dyn BlockDevice, entry: &table::RawEntry, range: (u64, u64)) -> Result<VolumeLocks> {
    let system = entry.is_system();
    match src.lock_volumes(&[range], !system) {
        Err(_) if system => Ok(Vec::new()),
        r => r,
    }
}

#[allow(clippy::too_many_arguments)]
/// `same_device` = true khi src và dst là cùng một disk (caller truyền cùng một tham chiếu).
pub fn copy_partition(
    src: &dyn BlockDevice,
    src_offset: u64,
    dst: &dyn BlockDevice,
    dst_offset: u64,
    same_device: bool,
    keep_guid: bool,
    chunk: u64,
    progress: Progress,
) -> Result<CopyResult> {
    if src.sector_size() != dst.sector_size() {
        return Err(Error::Unsupported(format!(
            "sector khác nhau ({} vs {} byte) — file system sẽ hỏng nếu copy thô",
            src.sector_size(),
            dst.sector_size()
        )));
    }
    let ss = dst.sector_size() as u64;
    let chunk = if chunk == 0 { DEFAULT_CHUNK } else { chunk };
    if chunk % ss != 0 {
        return invalid("chunk phải là bội số sector");
    }
    if same_device && keep_guid {
        return invalid("không giữ GUID khi copy trên cùng disk (hai partition trùng GUID)");
    }

    // --- nguồn ---
    let src_layout = table::read_layout(src)?;
    let part = src_layout
        .partitions
        .iter()
        .find(|p| p.offset == src_offset)
        .ok_or_else(|| Error::Invalid(format!("nguồn: không có partition tại byte {src_offset}")))?;
    if src_layout.style == PartitionStyle::Mbr && is_mbr_container(&part.type_id) {
        return Err(Error::Unsupported("copy extended partition (MBR)".into()));
    }
    let template = table::read_raw_entry(src, part.slot)?;
    let len = part.length;
    let _locks = lock_source(src, &template, (src_offset, len))?;

    // --- đích ---
    let dst_layout = table::read_layout(dst)?;
    if dst_offset % ALIGNMENT != 0 {
        return invalid("vị trí đích phải căn 1 MiB");
    }
    let dst_end = dst_offset.checked_add(len).ok_or_else(|| Error::Invalid("tràn số".into()))?;
    if dst_offset < dst_layout.usable_start || dst_end > dst_layout.usable_end {
        return invalid("vùng đích nằm ngoài vùng usable của disk đích");
    }
    if let Some(o) = dst_layout.partitions.iter().find(|o| dst_offset < o.offset + o.length && o.offset < dst_end) {
        return invalid(format!("vùng đích chồng lên partition slot {}", o.slot));
    }
    match dst_layout.style {
        PartitionStyle::Mbr if dst_layout.partitions.iter().filter(|p| !p.logical).count() >= 4 => {
            return invalid("MBR đích đã đủ 4 entry primary")
        }
        _ => {}
    }

    // --- copy ---
    let mut buf = AlignedBuf::new(chunk as usize);
    let mut done = 0u64;
    let mut fs = None;
    while done < len {
        if !progress(done, len) {
            return Err(Error::Cancelled);
        }
        let c = chunk.min(len - done);
        let data = &mut buf[..c as usize];
        src.read_at(src_offset + done, data)?;
        if done == 0 {
            fs = table::detect_fs(data);
        }
        dst.write_at(dst_offset + done, data)?;
        done += c;
    }
    dst.flush()?;

    // --- thêm entry ---
    let unique = (!keep_guid).then(|| {
        let mut g = [0u8; 16];
        g.copy_from_slice(uuid::Uuid::new_v4().to_bytes_le().as_slice());
        g
    });
    let slot = table::add_partition(dst, dst_offset, len, &template, fs, unique)?;
    dst.refresh_os_view()?;
    progress(len, len);

    Ok(CopyResult { slot, offset: dst_offset, length: len, file_system: fs.map(str::to_owned) })
}
