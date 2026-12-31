//! Đổi kiểu bảng phân vùng MBR ↔ GPT tại chỗ, giữ nguyên dữ liệu (partition không di chuyển).
//!
//! Sector 0 là điểm chuyển kiểu bảng:
//! - MBR → GPT: backup GPT, primary GPT ghi trước; protective MBR (sector 0) ghi CUỐI CÙNG.
//! - GPT → MBR: MBR mới ghi vào sector 0 trước, SAU ĐÓ mới xóa hai bản GPT cũ (header và mảng entry). Phải xóa cả mảng
//!   entry: còn sót thì Windows đọc được partition nhưng không nhận volume nào trên disk.
//! Mất điện trước khi ghi sector 0 → disk vẫn là kiểu cũ, hợp lệ.
//! Không xử lý khởi động: chỉ dùng cho disk dữ liệu.

use crate::device::BlockDevice;
use crate::error::{invalid, Error, Result};
use crate::table::{self, is_mbr_container, DiskLayout, PartitionStyle};

pub const MSR_TYPE: &str = crate::cloner::MSR_TYPE;

pub fn convert_disk(dev: &dyn BlockDevice, to: PartitionStyle, new_disk_id: &str) -> Result<DiskLayout> {
    let ss = dev.sector_size() as u64;
    let layout = table::read_layout(dev)?;
    if layout.style == to {
        return invalid(format!("disk đã là {to:?}"));
    }
    let _locks = dev.lock_volumes(&[(0, dev.size())], true)?;
    let mut parts = layout.partitions.clone();
    parts.sort_by_key(|p| p.offset);

    match to {
        PartitionStyle::Gpt => {
            // extended chỉ là vỏ chứa: bỏ; các logical thành partition GPT bình thường
            parts.retain(|p| !is_mbr_container(&p.type_id));
            if parts.len() > 128 {
                return invalid("quá 128 partition cho GPT");
            }
            let (us, ue) = table::new_gpt_usable(dev);
            if let Some(p) = parts.iter().find(|p| p.offset < us || p.offset + p.length > ue) {
                return invalid(format!(
                    "partition slot {} chồng vùng cấu trúc GPT (cần {} KiB trống ở đầu và cuối disk)",
                    p.slot,
                    us / 1024
                ));
            }
            let disk_guid = table::parse_guid(new_disk_id)?;
            let entries = parts
                .iter()
                .map(|p| {
                    let raw = table::read_raw_entry(dev, p.slot)?;
                    let first = p.offset / ss;
                    Ok(table::gpt_entry_from(&raw, first, first + p.length / ss - 1, uuid::Uuid::new_v4().to_bytes_le()))
                })
                .collect::<Result<Vec<_>>>()?;
            table::write_new_gpt(dev, disk_guid, &entries)?;
        }
        PartitionStyle::Mbr => {
            let data: Vec<_> = parts.iter().filter(|p| !p.type_id.eq_ignore_ascii_case(MSR_TYPE)).collect();
            if data.len() > 4 {
                return invalid(format!("MBR chỉ chứa được 4 partition, disk có {}", data.len()));
            }
            let sig = u32::from_str_radix(new_disk_id.trim(), 16)
                .map_err(|_| Error::Invalid(format!("signature MBR không hợp lệ: {new_disk_id}")))?;
            let mut boot = vec![0u8; ss as usize];
            let entries = data
                .iter()
                .map(|p| {
                    let raw = table::read_raw_entry(dev, p.slot)?;
                    dev.read_at(p.offset, &mut boot)?;
                    let lba = u32::try_from(p.offset / ss)
                        .map_err(|_| Error::Invalid(format!("partition slot {} nằm ngoài giới hạn 2 TiB của MBR", p.slot)))?;
                    let n = u32::try_from(p.length / ss)
                        .map_err(|_| Error::Invalid(format!("partition slot {} lớn hơn giới hạn MBR", p.slot)))?;
                    if lba as u64 + n as u64 > u32::MAX as u64 {
                        return invalid(format!("partition slot {} kết thúc ngoài giới hạn 2 TiB của MBR", p.slot));
                    }
                    table::mbr_entry_from(&raw, table::detect_fs(&boot), lba, n)
                })
                .collect::<Result<Vec<_>>>()?;

            let old = table::gpt_areas(dev)?;
            table::write_new_mbr(dev, &[0u8; 440], sig, &entries)?;
            for (offset, len) in old {
                dev.write_at(offset, &vec![0u8; len as usize])?;
            }
            dev.flush()?;
        }
    }
    dev.refresh_os_view()?;
    table::read_layout(dev)
}
