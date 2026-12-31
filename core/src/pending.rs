//! Thao tác dở dang ghi trong journal: di chuyển partition ([`mover`]) hoặc resize FAT có dời dữ liệu ([`fatmove`]).

use crate::device::BlockDevice;
use crate::error::{Error, Result};
use crate::fatmove::{self, FatJournal};
use crate::mover::{self, Journal, Progress};
use serde::Serialize;
use std::path::Path;

/// JSON có trường `kind` = "move" | "fat". Journal di chuyển trên disk không có `kind` (định dạng cũ).
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Pending {
    Move(Journal),
    Fat(FatJournal),
}

impl Pending {
    pub fn device_path(&self) -> &str {
        match self {
            Self::Move(j) => &j.device_path,
            Self::Fat(j) => &j.device_path,
        }
    }
    pub fn disk_id(&self) -> &str {
        match self {
            Self::Move(j) => &j.disk_id,
            Self::Fat(j) => &j.disk_id,
        }
    }
}

/// Đọc journal dở dang (nếu có).
pub fn load(path: &Path) -> Result<Option<Pending>> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let v: serde_json::Value = serde_json::from_slice(&bytes)?;
    if v.get("kind").and_then(|k| k.as_str()) == Some("fat") {
        return Ok(Some(Pending::Fat(serde_json::from_value(v)?)));
    }
    Ok(mover::load_journal(path)?.map(Pending::Move))
}

/// Chạy tiếp thao tác dở dang tới khi xong rồi xóa journal.
pub fn resume(dev: &dyn BlockDevice, path: &Path, progress: Progress) -> Result<()> {
    match load(path)?.ok_or_else(|| Error::Invalid("không có journal".into()))? {
        Pending::Move(_) => mover::resume(dev, path, progress),
        Pending::Fat(j) => {
            let _locks = dev.lock_volumes(&[(j.offset, j.old_length.max(j.new_length))], true)?;
            fatmove::finish(dev, &j, path)
        }
    }
}
