//! Đổi kích thước FAT32 / exFAT (giữ điểm bắt đầu) — việc Windows không làm được.
//!
//! Hai cách, [`resize_journaled`] tự chọn:
//! - Tại chỗ (file này): mở rộng tới mức bảng FAT (và allocation bitmap của exFAT) hiện có còn chứa đủ cluster;
//!   thu nhỏ khi mọi cluster nằm trong phần bị cắt đều trống. Không cần journal.
//! - Dời dữ liệu ([`crate::fatmove`]): thu nhỏ khi phần đuôi có file, hoặc mở rộng cần bảng FAT lớn hơn.
//!
//! Thứ tự ghi khi làm tại chỗ:
//! - Mở rộng: bảng phân vùng → xóa sạch entry FAT/bit bitmap mới → boot sector (backup trước, chính sau).
//! - Thu nhỏ: boot sector (backup trước, chính sau) → bảng phân vùng.
//!   Ở mọi thời điểm file system không lớn hơn partition chứa nó.

use crate::device::BlockDevice;
use crate::error::{invalid, Error, Result};
use crate::mover::Progress;
use crate::table::{self, PartitionEntry};
use crate::{ebr, fatmove};
use serde::Serialize;
use std::path::Path;

/// FAT32 phải có ≥ 65525 cluster, nếu không sẽ bị hiểu là FAT16.
pub(crate) const MIN_FAT32: u64 = 65_525;
pub(crate) const MAX_FAT32: u64 = 0x0FFF_FFF4;
pub(crate) const MAX_EXFAT: u64 = 0xFFFF_FFF5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum FatKind {
    Fat32,
    ExFat,
}

/// Giới hạn kích thước partition (byte) có thể đặt cho file system này.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FatLimits {
    pub kind: FatKind,
    pub current: u64,
    /// Nhỏ nhất / lớn nhất nếu được dời dữ liệu (chưa xét chỗ trống trên disk).
    pub min: u64,
    pub max: u64,
    /// Khoảng làm được tại chỗ, không dời dữ liệu.
    pub min_in_place: u64,
    pub max_in_place: u64,
    pub cluster_size: u64,
}

pub(crate) fn u16le(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes(b[o..o + 2].try_into().unwrap())
}
pub(crate) fn u32le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
pub(crate) fn u64le(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

pub(crate) fn read(dev: &dyn BlockDevice, offset: u64, len: u64) -> Result<Vec<u8>> {
    let mut b = vec![0u8; len as usize];
    dev.read_at(offset, &mut b)?;
    Ok(b)
}

// ---------------- FAT32 ----------------

pub(crate) struct Fat32 {
    pub base: u64,
    pub bps: u64,
    pub spc: u64,
    pub rsvd: u64,
    pub nfats: u64,
    pub fatsz: u64,
    pub fsinfo: u64,
    pub bkboot: u64,
    pub clusters: u64,
}

impl Fat32 {
    fn parse(base: u64, b: &[u8]) -> Option<Self> {
        if &b[82..90] != b"FAT32   " || b[510] != 0x55 || b[511] != 0xAA {
            return None;
        }
        let bps = u16le(b, 11) as u64;
        let spc = b[13] as u64;
        let rsvd = u16le(b, 14) as u64;
        let nfats = b[16] as u64;
        let tot = u32le(b, 32) as u64;
        let fatsz = u32le(b, 36) as u64;
        if bps == 0 || spc == 0 || fatsz == 0 || tot == 0 {
            return None;
        }
        let data = rsvd + nfats * fatsz;
        // Bảng FAT phải chứa đủ entry cho mọi cluster, nếu không là boot sector hỏng
        if nfats == 0 || tot <= data || fatsz * bps / 4 < (tot - data) / spc + 2 {
            return None;
        }
        Some(Self {
            base,
            bps,
            spc,
            rsvd,
            nfats,
            fatsz,
            fsinfo: u16le(b, 48) as u64,
            bkboot: u16le(b, 50) as u64,
            clusters: (tot - data) / spc,
        })
    }
    pub fn data_start(&self) -> u64 {
        self.rsvd + self.nfats * self.fatsz
    }
    /// Số cluster tối đa bảng FAT chứa được.
    pub fn fat_capacity(&self) -> u64 {
        self.fatsz * self.bps / 4 - 2
    }
    fn len_for(&self, clusters: u64) -> u64 {
        (self.data_start() + clusters * self.spc) * self.bps
    }
    pub fn fat(&self, dev: &dyn BlockDevice) -> Result<Vec<u8>> {
        read(dev, self.base + self.rsvd * self.bps, self.fatsz * self.bps)
    }
}

fn fat32_limits(dev: &dyn BlockDevice, f: &Fat32) -> Result<FatLimits> {
    let fat = f.fat(dev)?;
    let mut last_used = 1u64; // cluster 0,1 dự trữ
    let mut used = 0u64;
    for c in 2..f.clusters + 2 {
        if u32le(&fat, c as usize * 4) & 0x0FFF_FFFF != 0 {
            last_used = c;
            used += 1;
        }
    }
    let biggest = f.rsvd + f.nfats * ((MAX_FAT32 + 2) * 4).div_ceil(f.bps) + MAX_FAT32 * f.spc;
    let max_in_place = f.len_for(f.fat_capacity()).min(u32::MAX as u64 * f.bps);
    Ok(FatLimits {
        kind: FatKind::Fat32,
        current: f.len_for(f.clusters),
        min: f.len_for(used.max(MIN_FAT32)),
        max: (biggest.min(u32::MAX as u64) * f.bps).max(max_in_place),
        min_in_place: f.len_for((last_used - 1).max(MIN_FAT32)),
        max_in_place,
        cluster_size: f.spc * f.bps,
    })
}

fn fat32_write(dev: &dyn BlockDevice, f: &Fat32, new_clusters: u64) -> Result<()> {
    let ss = f.bps;
    let new_tot = f.data_start() + new_clusters * f.spc;
    let new_tot32 = u32::try_from(new_tot).map_err(|_| Error::Invalid("FAT32 tối đa 2^32 sector".into()))?;

    // Mở rộng: xóa entry FAT của cluster mới ở mọi bản FAT (phòng rác)
    let mut fat = f.fat(dev)?;
    if new_clusters > f.clusters {
        for c in f.clusters + 2..new_clusters + 2 {
            fat[c as usize * 4..c as usize * 4 + 4].fill(0);
        }
        for i in 0..f.nfats {
            dev.write_at(f.base + (f.rsvd + i * f.fatsz) * ss, &fat)?;
        }
    }
    let free = (2..new_clusters + 2).filter(|&c| u32le(&fat, c as usize * 4) & 0x0FFF_FFFF == 0).count() as u32;

    // backup boot + FSInfo backup trước, bản chính sau
    let mut targets = vec![];
    if f.bkboot != 0 && f.bkboot != 0xFFFF {
        targets.push((f.bkboot, f.bkboot + 1));
    }
    targets.push((0, f.fsinfo));
    for (boot, info) in targets {
        let mut b = read(dev, f.base + boot * ss, ss)?;
        b[32..36].copy_from_slice(&new_tot32.to_le_bytes());
        let mut i = read(dev, f.base + info * ss, ss)?;
        if u32le(&i, 0) == 0x4161_5252 && u32le(&i, 484) == 0x6141_7272 {
            i[488..492].copy_from_slice(&free.to_le_bytes());
            i[492..496].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // NxtFree: không rõ
            dev.write_at(f.base + info * ss, &i)?;
        }
        dev.write_at(f.base + boot * ss, &b)?;
        dev.flush()?;
    }
    Ok(())
}

// ---------------- exFAT ----------------

pub(crate) struct ExFat {
    pub base: u64,
    pub bps: u64,
    pub spc: u64,
    pub fat_off: u64,
    pub fat_len: u64,
    pub heap_off: u64,
    pub clusters: u64,
    pub root: u32,
}

impl ExFat {
    fn parse(base: u64, b: &[u8]) -> Option<Self> {
        if &b[3..11] != b"EXFAT   " || b[510] != 0x55 || b[511] != 0xAA {
            return None;
        }
        let bps_shift = b[108];
        let spc_shift = b[109];
        if !(9..=12).contains(&bps_shift) || spc_shift > 25 {
            return None;
        }
        Some(Self {
            base,
            bps: 1 << bps_shift,
            spc: 1 << spc_shift,
            fat_off: u32le(b, 80) as u64,
            fat_len: u32le(b, 84) as u64,
            heap_off: u32le(b, 88) as u64,
            clusters: u32le(b, 92) as u64,
            root: u32le(b, 96),
        })
    }
    fn cluster_bytes(&self) -> u64 {
        self.bps * self.spc
    }
    fn cluster_offset(&self, c: u32) -> u64 {
        self.base + (self.heap_off + (c as u64 - 2) * self.spc) * self.bps
    }
    fn len_for(&self, clusters: u64) -> u64 {
        (self.heap_off + clusters * self.spc) * self.bps
    }
    pub fn fat(&self, dev: &dyn BlockDevice) -> Result<Vec<u8>> {
        read(dev, self.base + self.fat_off * self.bps, self.fat_len * self.bps)
    }
    /// Đọc chuỗi cluster theo FAT (dừng ở EOC/0, tối đa `max`).
    fn chain(&self, fat: &[u8], first: u32, max: usize) -> Vec<u32> {
        let mut out = vec![];
        let mut c = first;
        while (2..(self.clusters as u32 + 2)).contains(&c) && out.len() < max {
            out.push(c);
            let next = u32le(fat, c as usize * 4);
            if next == 0 || next >= 0xFFFF_FFF7 {
                break;
            }
            c = next;
        }
        out
    }
    /// Vị trí allocation bitmap: (cluster đầu, độ dài byte, danh sách cluster).
    pub fn bitmap(&self, dev: &dyn BlockDevice, fat: &[u8]) -> Result<(Vec<u32>, u64)> {
        for c in self.chain(fat, self.root, 64) {
            let dir = read(dev, self.cluster_offset(c), self.cluster_bytes())?;
            for e in dir.chunks_exact(32) {
                if e[0] == 0x81 {
                    let first = u32le(e, 20);
                    let len = u64le(e, 24);
                    let need = len.div_ceil(self.cluster_bytes()) as usize;
                    let mut chain = self.chain(fat, first, need);
                    if chain.len() < need {
                        // bitmap liền mạch, không ghi chuỗi trong FAT
                        chain = (first..first + need as u32).collect();
                    }
                    return Ok((chain, len));
                }
                if e[0] == 0x00 {
                    break;
                }
            }
        }
        Err(Error::BadTable("exFAT: không tìm thấy allocation bitmap".into()))
    }
    pub fn read_bitmap(&self, dev: &dyn BlockDevice, chain: &[u32], len: u64) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(len as usize);
        for &c in chain {
            out.extend(read(dev, self.cluster_offset(c), self.cluster_bytes())?);
        }
        out.truncate(len as usize);
        Ok(out)
    }
}

pub(crate) fn bit(bm: &[u8], i: u64) -> bool {
    bm[(i / 8) as usize] & (1 << (i % 8)) != 0
}

fn exfat_limits(dev: &dyn BlockDevice, x: &ExFat) -> Result<FatLimits> {
    let fat = x.fat(dev)?;
    let (chain, len) = x.bitmap(dev, &fat)?;
    let bm = x.read_bitmap(dev, &chain, len)?;
    let last_used = (0..x.clusters).rev().find(|&i| bit(&bm, i)).map(|i| i + 1).unwrap_or(1);
    let used = (0..x.clusters).filter(|&i| bit(&bm, i)).count() as u64;
    let cap = (x.fat_len * x.bps / 4 - 2).min(len * 8).min(MAX_EXFAT);
    Ok(FatLimits {
        kind: FatKind::ExFat,
        current: x.len_for(x.clusters),
        min: x.len_for(used.max(1)),
        max: x.len_for(MAX_EXFAT),
        min_in_place: x.len_for(last_used),
        max_in_place: x.len_for(cap),
        cluster_size: x.cluster_bytes(),
    })
}

/// Checksum vùng boot exFAT (sector 0..10, bỏ VolumeFlags 106-107 và PercentInUse 112).
pub(crate) fn exfat_checksum(sectors: &[u8], bps: usize) -> u32 {
    let mut sum = 0u32;
    for (i, &b) in sectors[..11 * bps].iter().enumerate() {
        if i == 106 || i == 107 || i == 112 {
            continue;
        }
        sum = (if sum & 1 != 0 { 0x8000_0000 } else { 0 }) + (sum >> 1) + b as u32;
    }
    sum
}

fn exfat_write(dev: &dyn BlockDevice, x: &ExFat, new_clusters: u64) -> Result<()> {
    let bps = x.bps;
    if new_clusters > x.clusters {
        // xóa entry FAT + bit bitmap của cluster mới
        let mut fat = x.fat(dev)?;
        for c in x.clusters + 2..new_clusters + 2 {
            fat[c as usize * 4..c as usize * 4 + 4].fill(0);
        }
        dev.write_at(x.base + x.fat_off * bps, &fat)?;
        let (chain, len) = x.bitmap(dev, &fat)?;
        let mut bm = x.read_bitmap(dev, &chain, len)?;
        for i in x.clusters..new_clusters {
            bm[(i / 8) as usize] &= !(1 << (i % 8));
        }
        let cb = x.cluster_bytes() as usize;
        for (k, &c) in chain.iter().enumerate() {
            let mut buf = vec![0u8; cb];
            let from = k * cb;
            if from < bm.len() {
                let n = cb.min(bm.len() - from);
                buf[..n].copy_from_slice(&bm[from..from + n]);
                // giữ nguyên phần đuôi cluster ngoài độ dài bitmap
                if n < cb {
                    let old = read(dev, x.cluster_offset(c), cb as u64)?;
                    buf[n..].copy_from_slice(&old[n..]);
                }
            }
            dev.write_at(x.cluster_offset(c), &buf)?;
        }
        dev.flush()?;
    }

    let new_len = x.heap_off + new_clusters * x.spc;
    // vùng boot backup (sector 12..23) trước, chính (0..11) sau
    for region in [12u64, 0] {
        let mut boot = read(dev, x.base + region * bps, 12 * bps)?;
        boot[72..80].copy_from_slice(&new_len.to_le_bytes());
        boot[92..96].copy_from_slice(&(new_clusters as u32).to_le_bytes());
        boot[112] = 0xFF; // PercentInUse: không rõ
        let sum = exfat_checksum(&boot, bps as usize).to_le_bytes();
        let cs = &mut boot[11 * bps as usize..12 * bps as usize];
        for chunk in cs.chunks_exact_mut(4) {
            chunk.copy_from_slice(&sum);
        }
        dev.write_at(x.base + region * bps, &boot)?;
        dev.flush()?;
    }
    Ok(())
}

// ---------------- API ----------------

pub(crate) enum Fs {
    Fat32(Fat32),
    ExFat(ExFat),
}

fn detect(dev: &dyn BlockDevice, offset: u64) -> Result<Fs> {
    let b = read(dev, offset, dev.sector_size() as u64)?;
    if let Some(f) = Fat32::parse(offset, &b) {
        if f.bps != dev.sector_size() as u64 {
            return Err(Error::Unsupported("BytesPerSector của FAT32 khác sector của disk".into()));
        }
        return Ok(Fs::Fat32(f));
    }
    if let Some(x) = ExFat::parse(offset, &b) {
        if x.bps != dev.sector_size() as u64 {
            return Err(Error::Unsupported("BytesPerSector của exFAT khác sector của disk".into()));
        }
        return Ok(Fs::ExFat(x));
    }
    Err(Error::Unsupported("partition không phải FAT32 hoặc exFAT".into()))
}

/// Giới hạn kích thước (byte) partition FAT32/exFAT tại `offset` có thể đổi sang.
pub fn limits(dev: &dyn BlockDevice, offset: u64) -> Result<FatLimits> {
    match detect(dev, offset)? {
        Fs::Fat32(f) => fat32_limits(dev, &f),
        Fs::ExFat(x) => exfat_limits(dev, &x),
    }
}

/// Kiểm tra yêu cầu so với bảng phân vùng: partition tồn tại và phần mở rộng không đè lên gì phía sau.
fn check_target(dev: &dyn BlockDevice, offset: u64, new_length: u64) -> Result<PartitionEntry> {
    let ss = dev.sector_size() as u64;
    if new_length % ss != 0 || new_length == 0 {
        return invalid("kích thước mới không căn sector");
    }
    let layout = table::read_layout(dev)?;
    let p = layout
        .partitions
        .iter()
        .find(|p| p.offset == offset && !table::is_mbr_container(&p.type_id))
        .ok_or_else(|| Error::Invalid(format!("không có partition tại byte {offset}")))?;
    let end = offset + new_length;
    let mut next = layout
        .partitions
        .iter()
        .filter(|o| o.offset > offset && !(o.logical && !p.logical))
        .map(|o| o.offset)
        .min()
        .unwrap_or(layout.usable_end)
        .min(layout.usable_end);
    if p.logical {
        // EBR của logical phía sau nằm trong khe trước nó, không được đè lên
        let ebrs = ebr::read_model(dev)?.logicals.into_iter().map(|l| l.ebr * ss);
        next = ebrs.filter(|&e| e > offset).fold(next, u64::min);
    }
    if end > next {
        return invalid(format!("kích thước mới chồng lên partition phía sau (tối đa {} byte)", next - offset));
    }
    Ok(p.clone())
}

fn limits_of(dev: &dyn BlockDevice, fs: &Fs) -> Result<FatLimits> {
    match fs {
        Fs::Fat32(f) => fat32_limits(dev, f),
        Fs::ExFat(x) => exfat_limits(dev, x),
    }
}

impl FatLimits {
    /// Làm được mà không dời dữ liệu.
    pub fn in_place(&self, new_length: u64) -> bool {
        new_length >= self.min_in_place && new_length <= self.max_in_place.max(self.current) + self.cluster_size
    }
}

/// Đổi kích thước partition FAT32/exFAT tại `offset` thành `new_length` byte (giữ điểm bắt đầu), dời dữ liệu nếu cần.
/// Bị ngắt sau khi `journal` xuất hiện → chạy tiếp bằng [`crate::pending::resume`]; trước đó thì file system chưa đổi.
/// `journal` phải nằm ngoài partition này.
pub fn resize_journaled(
    dev: &dyn BlockDevice,
    device_path: &str,
    offset: u64,
    new_length: u64,
    journal: &Path,
    progress: Progress,
) -> Result<FatLimits> {
    let p = check_target(dev, offset, new_length)?;
    let _locks = dev.lock_volumes(&[(offset, p.length)], true)?;
    let fs = detect(dev, offset)?;
    let lim = limits_of(dev, &fs)?;
    if lim.in_place(new_length) {
        return resize_locked(dev, &p, new_length);
    }
    if new_length < lim.min || new_length > lim.max + lim.cluster_size {
        return invalid(format!("kích thước hợp lệ: {} – {} byte", lim.min, lim.max));
    }
    fatmove::run(dev, device_path, &fs, offset, p.length, new_length, journal, progress)?;
    limits(dev, offset)
}

/// Đổi kích thước tại chỗ, từ chối nếu phải dời dữ liệu.
/// File system dùng trọn số cluster vừa với `new_length`; phần lẻ cuối partition để trống.
pub fn resize(dev: &dyn BlockDevice, offset: u64, new_length: u64) -> Result<FatLimits> {
    let p = check_target(dev, offset, new_length)?;
    let _locks = dev.lock_volumes(&[(offset, p.length)], true)?;
    resize_locked(dev, &p, new_length)
}

fn resize_locked(dev: &dyn BlockDevice, p: &PartitionEntry, new_length: u64) -> Result<FatLimits> {
    let offset = p.offset;
    let fs = detect(dev, offset)?;
    let lim = limits_of(dev, &fs)?;
    if !lim.in_place(new_length) {
        return invalid(format!(
            "không dời dữ liệu thì chỉ đổi được trong khoảng {} – {} byte",
            lim.min_in_place, lim.max_in_place
        ));
    }

    let grow = new_length > p.length;
    if grow {
        table::set_partition_length(dev, p.slot, new_length)?;
    }
    match &fs {
        Fs::Fat32(f) => {
            let clusters = ((new_length / f.bps).saturating_sub(f.data_start()) / f.spc).min(f.fat_capacity());
            fat32_write(dev, f, clusters)?;
        }
        Fs::ExFat(x) => {
            let cap = (x.fat_len * x.bps / 4 - 2).min(MAX_EXFAT);
            let clusters = ((new_length / x.bps).saturating_sub(x.heap_off) / x.spc).min(cap);
            exfat_write(dev, x, clusters)?;
        }
    }
    if !grow {
        table::set_partition_length(dev, p.slot, new_length)?;
    }
    dev.refresh_os_view()?;
    limits(dev, offset)
}
