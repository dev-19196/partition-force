//! Di chuyển partition ở mức sector, an toàn khi mất điện nhờ journal.
//!
//! Bất biến:
//! - Copy theo chiều không ghi đè dữ liệu nguồn chưa copy:
//!   dời sang trái → copy tăng dần; dời sang phải → copy giảm dần.
//! - Nếu khoảng dời >= chunk: vùng đích của chunk không đè lên nguồn của chính nó
//!   → mất điện giữa chừng chỉ cần copy lại chunk đó.
//! - Nếu khoảng dời < chunk: chunk được ghi ra file stage (fsync) trước khi ghi đè,
//!   resume sẽ lấy dữ liệu từ stage.
//! - Journal được ghi atomic (tmp + rename) sau mỗi chunk.
//! - Journal PHẢI nằm trên disk khác disk đang thao tác.

use crate::device::{AlignedBuf, BlockDevice};
use crate::error::{invalid, Error, Result};
use crate::table::{self, is_mbr_container, DiskLayout, PartitionStyle, MIB};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub const DEFAULT_CHUNK: u64 = 8 * MIB;
pub const ALIGNMENT: u64 = MIB;
const JOURNAL_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    Copying,
    UpdatingTable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Journal {
    pub version: u32,
    pub device_path: String,
    pub disk_id: String,
    pub style: PartitionStyle,
    pub slot: u32,
    pub old_offset: u64,
    pub new_offset: u64,
    pub length: u64,
    pub chunk: u64,
    pub phase: Phase,
    /// Số byte đã copy xong (đã flush xuống disk).
    pub done: u64,
    /// Vị trí (tương đối trong partition) của chunk đang nằm trong file stage.
    pub staged: Option<u64>,
}

impl Journal {
    fn ascending(&self) -> bool {
        self.new_offset < self.old_offset
    }
    fn shift(&self) -> u64 {
        self.old_offset.abs_diff(self.new_offset)
    }
    fn needs_stage(&self) -> bool {
        self.shift() < self.chunk
    }
    /// Vị trí chunk kế tiếp (tương đối) và kích thước.
    fn next_chunk(&self) -> (u64, u64) {
        let c = self.chunk.min(self.length - self.done);
        let pos = if self.ascending() { self.done } else { self.length - self.done - c };
        (pos, c)
    }
}

fn stage_path(journal: &Path) -> PathBuf {
    let mut p = journal.as_os_str().to_owned();
    p.push(".stage");
    PathBuf::from(p)
}

fn save_journal(path: &Path, j: &Journal) -> Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    {
        let mut f = File::create(&tmp)?;
        f.write_all(&serde_json::to_vec_pretty(j)?)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Đọc journal dở dang (nếu có).
pub fn load_journal(path: &Path) -> Result<Option<Journal>> {
    match fs::read(path) {
        Ok(bytes) => {
            let j: Journal = serde_json::from_slice(&bytes)?;
            if j.version != JOURNAL_VERSION {
                return Err(Error::Unsupported(format!("journal version {}", j.version)));
            }
            Ok(Some(j))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn write_stage(path: &Path, pos: u64, data: &[u8]) -> Result<()> {
    let mut f = OpenOptions::new().create(true).write(true).truncate(true).open(path)?;
    f.write_all(&pos.to_le_bytes())?;
    f.write_all(&(data.len() as u64).to_le_bytes())?;
    f.write_all(&crc32fast::hash(data).to_le_bytes())?;
    f.write_all(data)?;
    f.sync_all()?;
    Ok(())
}

fn read_stage(path: &Path, expect_pos: u64, buf: &mut AlignedBuf) -> Result<usize> {
    let mut f = File::open(path)?;
    let mut hdr = [0u8; 20];
    f.read_exact(&mut hdr)?;
    let pos = u64::from_le_bytes(hdr[0..8].try_into().unwrap());
    let len = u64::from_le_bytes(hdr[8..16].try_into().unwrap()) as usize;
    let crc = u32::from_le_bytes(hdr[16..20].try_into().unwrap());
    if pos != expect_pos || len > buf.len() {
        return Err(Error::Invalid("file stage không khớp journal".into()));
    }
    f.read_exact(&mut buf[..len])?;
    if crc32fast::hash(&buf[..len]) != crc {
        return Err(Error::Invalid("file stage hỏng (CRC sai)".into()));
    }
    Ok(len)
}

/// Kiểm tra yêu cầu di chuyển trên layout hiện tại.
pub fn validate_move(layout: &DiskLayout, slot: u32, new_offset: u64) -> Result<&table::PartitionEntry> {
    let p = layout
        .find_slot(slot)
        .ok_or_else(|| Error::Invalid(format!("không có partition ở slot {slot}")))?;
    if layout.style == PartitionStyle::Mbr && is_mbr_container(&p.type_id) {
        return Err(Error::Unsupported("di chuyển extended partition (MBR)".into()));
    }
    if p.logical {
        return Err(Error::Unsupported("di chuyển partition logical — đổi sang primary trước".into()));
    }
    if new_offset % ALIGNMENT != 0 {
        return invalid("offset mới phải căn 1 MiB");
    }
    if new_offset == p.offset {
        return invalid("offset mới trùng offset hiện tại");
    }
    let new_end = new_offset
        .checked_add(p.length)
        .ok_or_else(|| Error::Invalid("tràn số".into()))?;
    if new_offset < layout.usable_start || new_end > layout.usable_end {
        return invalid("vị trí mới nằm ngoài vùng usable của disk");
    }
    for o in layout.partitions.iter().filter(|o| o.slot != slot) {
        let (s, e) = (o.offset, o.offset + o.length);
        if new_offset < e && s < new_end {
            return invalid(format!("vị trí mới chồng lên partition slot {}", o.slot));
        }
    }
    Ok(p)
}

pub type Progress<'a> = &'a mut dyn FnMut(u64, u64) -> bool;

/// Bắt đầu di chuyển partition. Tạo journal rồi chạy tới khi xong.
pub fn move_partition(
    dev: &dyn BlockDevice,
    device_path: &str,
    slot: u32,
    new_offset: u64,
    chunk: u64,
    journal_path: &Path,
    progress: Progress,
) -> Result<()> {
    if load_journal(journal_path)?.is_some() {
        return invalid("đã có journal dở dang, hãy resume trước");
    }
    let ss = dev.sector_size() as u64;
    if chunk == 0 || chunk % ss != 0 {
        return invalid("chunk phải là bội số sector");
    }
    let layout = table::read_layout(dev)?;
    let p = validate_move(&layout, slot, new_offset)?;

    let j = Journal {
        version: JOURNAL_VERSION,
        device_path: device_path.to_owned(),
        disk_id: layout.disk_id.clone(),
        style: layout.style,
        slot,
        old_offset: p.offset,
        new_offset,
        length: p.length,
        chunk,
        phase: Phase::Copying,
        done: 0,
        staged: None,
    };
    save_journal(journal_path, &j)?;
    run(dev, j, journal_path, progress)
}

/// Tiếp tục thao tác dở dang từ journal.
pub fn resume(dev: &dyn BlockDevice, journal_path: &Path, progress: Progress) -> Result<()> {
    let j = load_journal(journal_path)?.ok_or_else(|| Error::Invalid("không có journal".into()))?;
    let layout = table::read_layout(dev)?;
    if layout.disk_id != j.disk_id || layout.style != j.style {
        return invalid(format!("disk không khớp journal (disk_id {} ≠ {})", layout.disk_id, j.disk_id));
    }
    run(dev, j, journal_path, progress)
}

fn run(dev: &dyn BlockDevice, mut j: Journal, journal_path: &Path, progress: Progress) -> Result<()> {
    let stage = stage_path(journal_path);
    let mut buf = AlignedBuf::new(j.chunk as usize);

    if j.phase == Phase::Copying {
        // 1) chunk đang stage dở → ghi lại từ stage
        if let Some(pos) = j.staged {
            let n = read_stage(&stage, pos, &mut buf)?;
            dev.write_at(j.new_offset + pos, &buf[..n])?;
            dev.flush()?;
            j.done += n as u64;
            j.staged = None;
            save_journal(journal_path, &j)?;
        }

        // 2) copy các chunk còn lại
        while j.done < j.length {
            if !progress(j.done, j.length) {
                return Err(Error::Cancelled);
            }
            let (pos, c) = j.next_chunk();
            let data = &mut buf[..c as usize];
            dev.read_at(j.old_offset + pos, data)?;

            if j.needs_stage() {
                write_stage(&stage, pos, data)?;
                j.staged = Some(pos);
                save_journal(journal_path, &j)?;
            }

            dev.write_at(j.new_offset + pos, data)?;
            dev.flush()?;
            j.done += c;
            j.staged = None;
            save_journal(journal_path, &j)?;
        }

        j.phase = Phase::UpdatingTable;
        save_journal(journal_path, &j)?;
    }

    // 3) cập nhật bảng phân vùng (idempotent)
    let layout = table::read_layout(dev)?;
    let cur = layout
        .find_slot(j.slot)
        .ok_or_else(|| Error::Invalid(format!("slot {} biến mất khỏi bảng", j.slot)))?;
    if cur.offset == j.old_offset {
        table::set_partition_start(dev, j.slot, j.new_offset)?;
    } else if cur.offset != j.new_offset {
        return invalid(format!("partition slot {} ở offset lạ {}, dừng để kiểm tra tay", j.slot, cur.offset));
    }
    dev.refresh_os_view()?;
    progress(j.length, j.length);

    let _ = fs::remove_file(&stage);
    fs::remove_file(journal_path)?;
    Ok(())
}
