//! Quét bề mặt (tìm sector đọc lỗi) và xóa sạch dữ liệu (wipe).

use crate::device::{AlignedBuf, BlockDevice};
use crate::error::{invalid, Error, Result};
use crate::mover::Progress;
use serde::Serialize;

/// Giới hạn số sector lỗi ghi vào báo cáo (disk hỏng nặng có thể có hàng triệu).
const MAX_BAD: usize = 10_000;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanReport {
    pub offset: u64,
    pub length: u64,
    pub scanned: u64,
    /// Byte offset (tuyệt đối trên disk) của các sector đọc lỗi.
    pub bad_sectors: Vec<u64>,
    /// Có nhiều sector lỗi hơn MAX_BAD (danh sách bị cắt).
    pub truncated: bool,
    pub cancelled: bool,
}

/// Chỉ đọc. Đọc theo khối lớn; khối lỗi được đọc lại từng sector để xác định sector hỏng.
/// `len` = 0 → tới cuối disk. Dừng giữa chừng → trả báo cáo với `cancelled = true`.
pub fn scan(dev: &dyn BlockDevice, offset: u64, len: u64, chunk: u64, progress: Progress) -> Result<ScanReport> {
    let ss = dev.sector_size() as u64;
    let len = if len == 0 { dev.size().saturating_sub(offset) } else { len };
    if offset % ss != 0 || len % ss != 0 || offset + len > dev.size() {
        return invalid("vùng quét không căn sector hoặc vượt kích thước disk");
    }
    let chunk = chunk.max(ss) / ss * ss;
    let mut buf = AlignedBuf::new(chunk as usize);
    let mut report = ScanReport { offset, length: len, scanned: 0, bad_sectors: vec![], truncated: false, cancelled: false };

    while report.scanned < len {
        if !progress(report.scanned, len) {
            report.cancelled = true;
            return Ok(report);
        }
        let c = chunk.min(len - report.scanned);
        let pos = offset + report.scanned;
        if dev.read_at(pos, &mut buf[..c as usize]).is_err() {
            for s in (0..c).step_by(ss as usize) {
                if dev.read_at(pos + s, &mut buf[..ss as usize]).is_err() {
                    if report.bad_sectors.len() < MAX_BAD {
                        report.bad_sectors.push(pos + s);
                    } else {
                        report.truncated = true;
                    }
                }
            }
        }
        report.scanned += c;
    }
    progress(len, len);
    Ok(report)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WipeMode {
    /// 1 lượt ghi 0.
    Zero,
    /// 1 lượt dữ liệu ngẫu nhiên.
    Random,
    /// 3 lượt: 0x00, 0xFF, ngẫu nhiên (kiểu DoD 5220.22-M rút gọn).
    ThreePass,
}

impl WipeMode {
    pub fn parse(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "zero" => Ok(Self::Zero),
            "random" => Ok(Self::Random),
            "3pass" | "threepass" => Ok(Self::ThreePass),
            _ => invalid(format!("chế độ wipe không hợp lệ: {s} (zero|random|3pass)")),
        }
    }

    fn passes(self) -> &'static [Option<u8>] {
        match self {
            Self::Zero => &[Some(0x00)],
            Self::Random => &[None],
            Self::ThreePass => &[Some(0x00), Some(0xFF), None],
        }
    }
}

/// xorshift64* — đủ cho mục đích ghi đè (không phải mật mã), nhanh hơn nhiều so với CSPRNG.
struct Rng(u64);

impl Rng {
    fn new() -> Self {
        let seed = u64::from_le_bytes(uuid::Uuid::new_v4().as_bytes()[..8].try_into().unwrap());
        Self(seed | 1)
    }
    fn fill(&mut self, buf: &mut [u8]) {
        for chunk in buf.chunks_mut(8) {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            let v = self.0.wrapping_mul(0x2545_F491_4F6C_DD1D).to_le_bytes();
            chunk.copy_from_slice(&v[..chunk.len()]);
        }
    }
}

/// Ghi đè vùng [offset, offset+len). `len` = 0 → tới cuối disk.
/// Không thể hoàn tác. Dừng giữa chừng → Err(Cancelled), phần đã ghi giữ nguyên.
pub fn wipe(dev: &dyn BlockDevice, offset: u64, len: u64, mode: WipeMode, chunk: u64, progress: Progress) -> Result<()> {
    let ss = dev.sector_size() as u64;
    let len = if len == 0 { dev.size().saturating_sub(offset) } else { len };
    if offset % ss != 0 || len % ss != 0 || offset + len > dev.size() || len == 0 {
        return invalid("vùng wipe không căn sector hoặc vượt kích thước disk");
    }
    let _locks = dev.lock_volumes(&[(offset, len)], true)?;
    let chunk = chunk.max(ss) / ss * ss;
    let passes = mode.passes();
    let total = len * passes.len() as u64;
    let mut buf = AlignedBuf::new(chunk as usize);
    let mut rng = Rng::new();
    let mut done_total = 0u64;

    for pass in passes {
        if let Some(b) = pass {
            buf.fill(*b);
        }
        let mut done = 0u64;
        while done < len {
            if !progress(done_total, total) {
                dev.flush()?;
                return Err(Error::Cancelled);
            }
            let c = chunk.min(len - done);
            if pass.is_none() {
                rng.fill(&mut buf[..c as usize]);
            }
            dev.write_at(offset + done, &buf[..c as usize])?;
            done += c;
            done_total += c;
        }
        dev.flush()?;
    }
    dev.refresh_os_view()?;
    progress(total, total);
    Ok(())
}
