//! Đổi kích thước FAT32 / exFAT khi phải DỜI DỮ LIỆU: thu nhỏ khi phần đuôi có file, mở rộng quá sức chứa bảng FAT.
//!
//! An toàn khi mất điện:
//! 1. Chỉ đọc: quét toàn bộ cây thư mục, tính ánh xạ cluster cũ → mới và mọi sector metadata cần đổi.
//!    Gặp điều gì không nhất quán (cluster dùng chung, chuỗi hỏng, volume chưa đóng sạch) → dừng, yêu cầu chkdsk.
//! 2. Chép dữ liệu sang các cluster đang TRỐNG (hoặc vùng trống sau partition). File system cũ còn nguyên vẹn.
//! 3. Ghi mọi thay đổi metadata ra file redo (CRC, fsync) rồi mới tạo journal. Journal xuất hiện = điểm cam kết.
//! 4. Phát lại file redo lên disk và sửa bảng phân vùng. Mất điện ở đây → resume phát lại từ đầu, kết quả như nhau.
//!    Boot sector bị xóa trước tiên và ghi lại sau cùng, để Windows không mount được file system đang ghi dở.
//!
//! Dừng hoặc lỗi trước điểm cam kết → không có gì phải khôi phục.
//!
//! Nới bảng FAT đẩy đầu vùng dữ liệu lùi lại `shift` cluster: dữ liệu đứng yên nhưng SỐ của mọi cluster giảm `shift`,
//! nên mọi tham chiếu (bảng FAT, thư mục, boot sector) được viết lại. Chỉ các cluster nằm trong vùng bảng FAT mới
//! chiếm chỗ mới phải dời thật.

use crate::device::{AlignedBuf, BlockDevice};
use crate::error::{invalid, Error, Result};
use crate::fatresize::{bit, exfat_checksum, read, u16le, u32le, u64le, ExFat, Fat32, Fs, MAX_EXFAT, MAX_FAT32, MIN_FAT32};
use crate::mover::{remove_journal, save_json, Progress};
use crate::pending::Pending;
use crate::table::{self, is_mbr_container, PartitionStyle, MIB};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

const JOURNAL_VERSION: u32 = 1;
const REDO_MAGIC: &[u8; 8] = b"PFREDO1\0";
const COPY_CHUNK: u64 = 4 * MIB;
/// Kích thước tối đa một bản ghi redo.
const RECORD: usize = MIB as usize;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FatJournal {
    pub version: u32,
    pub device_path: String,
    pub disk_id: String,
    pub style: PartitionStyle,
    /// Điểm bắt đầu partition (không đổi).
    pub offset: u64,
    pub old_length: u64,
    pub new_length: u64,
    pub redo_bytes: u64,
    pub redo_crc: u32,
}

fn inconsistent<T>(what: impl std::fmt::Display) -> Result<T> {
    invalid(format!("file system không nhất quán ({what}). Chạy chkdsk /f rồi thử lại; chưa có gì bị thay đổi"))
}

fn put_u16(b: &mut [u8], o: usize, v: u16) {
    b[o..o + 2].copy_from_slice(&v.to_le_bytes());
}
fn put_u32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}
fn put_u64(b: &mut [u8], o: usize, v: u64) {
    b[o..o + 8].copy_from_slice(&v.to_le_bytes());
}

// ---------------- kế hoạch ----------------

/// Ghi cùng một dữ liệu vào nhiều vị trí (các bản sao của bảng FAT).
struct Redo {
    offsets: Vec<u64>,
    data: Vec<u8>,
}

#[derive(Default)]
struct Plan {
    /// (nguồn, đích, độ dài) byte tuyệt đối. Đích luôn là vùng trống của file system cũ.
    copies: Vec<(u64, u64, u64)>,
    /// Khối metadata đặt vào vùng trống (thư mục bị dời, bitmap mới), ghi sau `copies`.
    fresh: Vec<(u64, Vec<u8>)>,
    /// Metadata đè lên file system cũ: chỉ ghi sau điểm cam kết.
    redo: Vec<Redo>,
}

impl Plan {
    /// Thêm vào redo các sector của `new` khác với nội dung hiện tại tại `offset`.
    fn overwrite(&mut self, dev: &dyn BlockDevice, offset: u64, new: &[u8]) -> Result<()> {
        let old = read(dev, offset, new.len() as u64)?;
        self.diff(dev.sector_size() as usize, offset, &old, new);
        Ok(())
    }

    fn diff(&mut self, ss: usize, offset: u64, old: &[u8], new: &[u8]) {
        let mut start = None;
        for i in 0..=new.len() / ss {
            let changed = i * ss < new.len() && old[i * ss..(i + 1) * ss] != new[i * ss..(i + 1) * ss];
            match (changed, start) {
                (true, None) => start = Some(i * ss),
                (false, Some(s)) => {
                    self.redo.push(Redo { offsets: vec![offset + s as u64], data: new[s..i * ss].to_vec() });
                    start = None;
                }
                _ => {}
            }
        }
    }

    /// Boot sector chính: luôn có mặt và luôn là bản ghi cuối cùng, vì [`finish`] xóa nó trước khi phát lại.
    fn boot_sector(&mut self, offset: u64, sector: &[u8]) {
        self.redo.push(Redo { offsets: vec![offset], data: sector.to_vec() });
    }

    /// Bảng FAT mới, ghi vào mọi bản sao; bỏ qua khối đã giống sẵn.
    fn fat_table(&mut self, dev: &dyn BlockDevice, copies: &[u64], fat: &[u8]) -> Result<()> {
        for (i, chunk) in fat.chunks(RECORD).enumerate() {
            let at = (i * RECORD) as u64;
            let mut offsets = Vec::new();
            for &c in copies {
                if read(dev, c + at, chunk.len() as u64)? != chunk {
                    offsets.push(c + at);
                }
            }
            if !offsets.is_empty() {
                self.redo.push(Redo { offsets, data: chunk.to_vec() });
            }
        }
        Ok(())
    }
}

/// Hình học trước / sau. Số cluster bắt đầu từ 2 như trên disk.
struct Space {
    base: u64,
    bps: u64,
    spc: u64,
    /// Sector đầu vùng dữ liệu (tương đối trong partition).
    old_data: u64,
    new_data: u64,
    old_n: u64,
    new_n: u64,
    /// (new_data - old_data) / spc: cluster đứng yên có số mới = số cũ - shift.
    shift: u64,
}

impl Space {
    fn new(base: u64, bps: u64, spc: u64, old_data: u64, new_data: u64, old_n: u64, new_n: u64) -> Self {
        debug_assert!(new_data >= old_data && (new_data - old_data) % spc == 0);
        Self { base, bps, spc, old_data, new_data, old_n, new_n, shift: (new_data - old_data) / spc }
    }
    fn cb(&self) -> u64 {
        self.bps * self.spc
    }
    fn old_pos(&self, c: u32) -> u64 {
        self.base + (self.old_data + (c as u64 - 2) * self.spc) * self.bps
    }
    fn new_pos(&self, n: u32) -> u64 {
        self.base + (self.new_data + (n as u64 - 2) * self.spc) * self.bps
    }
    fn valid(&self, c: u32) -> bool {
        (2..self.old_n + 2).contains(&(c as u64))
    }
    /// Cluster cũ nằm trọn trong vùng dữ liệu mới → không phải dời.
    fn stays(&self, c: u32) -> bool {
        let c = c as u64;
        c >= self.shift + 2 && c - self.shift < self.new_n + 2
    }
}

/// Số cluster cũ → mới.
struct Remap<'a> {
    sp: &'a Space,
    /// (cũ, mới), sắp theo số cũ.
    moved: Vec<(u32, u32)>,
}

impl Remap<'_> {
    fn moved_to(&self, c: u32) -> Option<u32> {
        self.moved.binary_search_by_key(&c, |m| m.0).ok().map(|i| self.moved[i].1)
    }
    fn get(&self, c: u32) -> Result<u32> {
        match self.moved_to(c) {
            Some(n) => Ok(n),
            None if self.sp.stays(c) => Ok((c as u64 - self.sp.shift) as u32),
            None => inconsistent(format!("cluster {c} được tham chiếu nhưng không được đánh dấu đang dùng")),
        }
    }
    /// Gom các cluster dời liền nhau thành từng đoạn copy.
    fn copies(&self) -> Vec<(u64, u64, u64)> {
        let cb = self.sp.cb();
        let mut out: Vec<(u64, u64, u64)> = Vec::new();
        for &(c, n) in &self.moved {
            let (src, dst) = (self.sp.old_pos(c), self.sp.new_pos(n));
            match out.last_mut() {
                Some(l) if l.0 + l.2 == src && l.1 + l.2 == dst => l.2 += cb,
                _ => out.push((src, dst, cb)),
            }
        }
        out
    }
}

/// Chọn chỗ mới cho mọi cluster đang dùng nằm ngoài vùng dữ liệu mới.
/// - `skip`: cluster do caller tự xử lý (allocation bitmap của exFAT).
/// - `run` > 0: đồng thời tìm một dãy `run` cluster trống liền nhau, trả về số cluster (mới) đầu dãy.
///
/// Chỗ mới luôn là cluster TRỐNG của file system cũ, để tới điểm cam kết file system cũ vẫn dùng được.
fn relocate<'a>(
    sp: &'a Space,
    used: &dyn Fn(u32) -> bool,
    bad: &dyn Fn(u32) -> bool,
    skip: &dyn Fn(u32) -> bool,
    run: u64,
) -> Result<(Remap<'a>, u32)> {
    let end = sp.new_n + 2;
    let free = |n: u64| {
        let old = n + sp.shift;
        old >= sp.old_n + 2 || !(used(old as u32) || bad(old as u32))
    };
    let no_room = || Error::Invalid("không đủ chỗ trống trong kích thước mới để dời dữ liệu".into());

    let mut reserved = 0..0u64;
    if run > 0 {
        let mut len = 0;
        let last = (2..end).find(|&n| {
            len = if free(n) { len + 1 } else { 0 };
            len == run
        });
        let last = last.ok_or_else(|| Error::Invalid("không có vùng trống liền mạch đủ lớn cho allocation bitmap".into()))?;
        reserved = last + 1 - run..last + 1;
    }

    let mut moved = Vec::new();
    let mut next = 2u64;
    for c in 2..(sp.old_n + 2) as u32 {
        if sp.stays(c) || skip(c) {
            continue;
        }
        if bad(c) {
            if (c as u64) < sp.shift + 2 {
                return invalid(format!("cluster {c} bị đánh dấu hỏng nằm đúng chỗ bảng FAT mới"));
            }
            continue; // cluster hỏng ở phần bị cắt: bỏ
        }
        if !used(c) {
            continue;
        }
        while next < end && (reserved.contains(&next) || !free(next)) {
            next += 1;
        }
        if next >= end {
            return Err(no_room());
        }
        moved.push((c, next as u32));
        next += 1;
    }
    Ok((Remap { sp, moved }, reserved.start as u32))
}

/// Tập cluster đã gặp: phát hiện cluster bị hai file dùng chung và cluster thất lạc.
struct Seen(Vec<u8>);

impl Seen {
    fn new(n: u64) -> Self {
        Self(vec![0; (n / 8 + 1) as usize])
    }
    fn has(&self, c: u32) -> bool {
        bit(&self.0, c as u64)
    }
    fn mark(&mut self, c: u32) -> Result<()> {
        if self.has(c) {
            return inconsistent(format!("cluster {c} bị dùng hai lần"));
        }
        self.0[c as usize / 8] |= 1 << (c % 8);
        Ok(())
    }
}

/// Đưa nội dung thư mục đã sửa vào kế hoạch: cluster bị dời → ghi ở chỗ mới, đứng yên → redo các sector khác biệt.
fn emit_dir(plan: &mut Plan, map: &Remap, clusters: &[u32], old: &[u8], new: &[u8]) {
    let cb = map.sp.cb() as usize;
    for (i, &c) in clusters.iter().enumerate() {
        let (o, n) = (&old[i * cb..(i + 1) * cb], &new[i * cb..(i + 1) * cb]);
        match map.moved_to(c) {
            Some(to) => plan.fresh.push((map.sp.new_pos(to), n.to_vec())),
            None => plan.diff(map.sp.bps as usize, map.sp.old_pos(c), o, n),
        }
    }
}

fn read_clusters(dev: &dyn BlockDevice, sp: &Space, clusters: &[u32]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(clusters.len() * sp.cb() as usize);
    for &c in clusters {
        out.extend(read(dev, sp.old_pos(c), sp.cb())?);
    }
    Ok(out)
}

// ---------------- FAT32 ----------------

const FAT32_MASK: u32 = 0x0FFF_FFFF;
const FAT32_BAD: u32 = 0x0FFF_FFF7;
const FAT32_CLEAN: u32 = 0x0800_0000;

/// Chọn (số sector dự trữ, số sector mỗi bảng FAT) cho `tot` sector.
fn fat32_geometry(f: &Fat32, tot: u64) -> Result<(u64, u64)> {
    let want = (tot.saturating_sub(f.data_start()) / f.spc).min(MAX_FAT32);
    if want <= f.fat_capacity() {
        return Ok((f.rsvd, f.fatsz));
    }
    let fatsz = ((want + 2) * 4).div_ceil(f.bps);
    let add = f.nfats * (fatsz - f.fatsz);
    // Boot sector + FSInfo + bản backup phải còn nguyên trong vùng dự trữ
    let keep = if f.bkboot != 0 && f.bkboot != 0xFFFF { f.bkboot + 3 } else { f.fsinfo + 2 };
    let min_rsvd = keep.max(32);
    if f.rsvd >= min_rsvd + add {
        // Windows thường format với vùng dự trữ rất rộng → lấy chỗ ở đó, vùng dữ liệu đứng yên hoàn toàn
        return Ok((f.rsvd - add, fatsz));
    }
    // Vùng dữ liệu phải lùi đúng bội số cluster
    let over = add % f.spc;
    let rsvd = if over == 0 {
        f.rsvd
    } else if f.rsvd + f.spc - over <= u16::MAX as u64 {
        f.rsvd + f.spc - over
    } else {
        f.rsvd - over
    };
    Ok((rsvd, fatsz))
}

fn plan_fat32(dev: &dyn BlockDevice, f: &Fat32, new_length: u64) -> Result<Plan> {
    let boot = read(dev, f.base, f.bps)?;
    if u16le(&boot, 40) & 0x80 != 0 {
        return Err(Error::Unsupported("FAT32 tắt chế độ nhân bản bảng FAT".into()));
    }
    let fat = f.fat(dev)?;
    let entries = (f.clusters + 2) as usize * 4;
    for i in 1..f.nfats {
        let other = read(dev, f.base + (f.rsvd + i * f.fatsz) * f.bps, f.fatsz * f.bps)?;
        if other[8..entries] != fat[8..entries] {
            return inconsistent("hai bản bảng FAT khác nhau");
        }
    }
    let raw = |c: u32| u32le(&fat, c as usize * 4);
    let val = |c: u32| raw(c) & FAT32_MASK;
    if raw(1) & FAT32_CLEAN == 0 {
        return inconsistent("volume chưa được đóng sạch");
    }

    let tot = (new_length / f.bps).min(u32::MAX as u64);
    let (rsvd, fatsz) = fat32_geometry(f, tot)?;
    let new_data = rsvd + f.nfats * fatsz;
    let new_n = (tot.saturating_sub(new_data) / f.spc).min(fatsz * f.bps / 4 - 2).min(MAX_FAT32);
    if new_n < MIN_FAT32 {
        return invalid(format!("FAT32 cần ít nhất {MIN_FAT32} cluster"));
    }
    let sp = Space::new(f.base, f.bps, f.spc, f.data_start(), new_data, f.clusters, new_n);
    let bad = |c: u32| val(c) == FAT32_BAD;
    let used = |c: u32| val(c) != 0 && !bad(c);
    let (map, _) = relocate(&sp, &used, &bad, &|_| false, 0)?;
    let mut plan = Plan { copies: map.copies(), ..Default::default() };

    // Bảng FAT mới
    let mut table = vec![0u8; (fatsz * f.bps) as usize];
    table[..8].copy_from_slice(&fat[..8]);
    let mut referenced = Seen::new(f.clusters + 2);
    let mut used_new = 0u64;
    for c in 2..(f.clusters + 2) as u32 {
        let v = val(c);
        if v == 0 || (bad(c) && !sp.stays(c)) {
            continue;
        }
        let next = match v {
            FAT32_BAD.. => v,
            _ if sp.valid(v) && used(v) => {
                referenced.mark(v)?;
                map.get(v)?
            }
            _ => return inconsistent(format!("cluster {c} trỏ tới {v}")),
        };
        let n = if bad(c) { (c as u64 - sp.shift) as u32 } else { map.get(c)? };
        put_u32(&mut table, n as usize * 4, (raw(c) & !FAT32_MASK) | next);
        used_new += 1;
    }

    // Thư mục: sửa cluster đầu của mọi mục, kể cả "." và ".."
    let root = u32le(&boot, 44) & FAT32_MASK;
    let mut dirs = vec![root];
    let mut seen = Seen::new(f.clusters + 2);
    while let Some(first) = dirs.pop() {
        let mut chain = Vec::new();
        let mut c = first;
        loop {
            if !sp.valid(c) || !used(c) {
                return inconsistent(format!("chuỗi cluster của thư mục hỏng tại {c}"));
            }
            seen.mark(c)?;
            chain.push(c);
            match val(c) {
                v if v > FAT32_BAD => break,
                v => c = v,
            }
        }
        let old = read_clusters(dev, &sp, &chain)?;
        let mut new = old.clone();
        for e in new.chunks_exact_mut(32) {
            if e[0] == 0 {
                break;
            }
            let attr = e[11];
            let long_name = attr & 0x3F == 0x0F;
            if e[0] == 0xE5 || long_name || attr & 0x08 != 0 {
                continue; // đã xóa, tên dài, nhãn volume: không có cluster
            }
            let c = ((u16le(e, 20) as u32) << 16 | u16le(e, 26) as u32) & FAT32_MASK;
            if c == 0 {
                continue; // file rỗng, hoặc ".." trỏ về thư mục gốc
            }
            if !sp.valid(c) || !used(c) {
                return inconsistent(format!("mục thư mục trỏ tới cluster {c} không được cấp phát"));
            }
            let dot = &e[..11] == b".          " || &e[..11] == b"..         ";
            if attr & 0x10 != 0 && !dot {
                dirs.push(c);
            }
            let n = map.get(c)?;
            put_u16(e, 20, (n >> 16) as u16);
            put_u16(e, 26, n as u16);
        }
        emit_dir(&mut plan, &map, &chain, &old, &new);
    }

    let fats: Vec<u64> = (0..f.nfats).map(|i| f.base + (rsvd + i * fatsz) * f.bps).collect();
    plan.fat_table(dev, &fats, &table)?;

    // Boot sector + FSInfo: backup trước, chính sau
    let mut targets = vec![(0, f.fsinfo)];
    if f.bkboot != 0 && f.bkboot != 0xFFFF {
        targets.insert(0, (f.bkboot, f.bkboot + 1));
    }
    for (b, i) in targets {
        let mut info = read(dev, f.base + i * f.bps, f.bps)?;
        if u32le(&info, 0) == 0x4161_5252 && u32le(&info, 484) == 0x6141_7272 {
            put_u32(&mut info, 488, (new_n - used_new) as u32);
            put_u32(&mut info, 492, 0xFFFF_FFFF);
            plan.overwrite(dev, f.base + i * f.bps, &info)?;
        }
        let mut sec = read(dev, f.base + b * f.bps, f.bps)?;
        put_u16(&mut sec, 14, rsvd as u16);
        put_u32(&mut sec, 32, (new_data + new_n * f.spc) as u32);
        put_u32(&mut sec, 36, fatsz as u32);
        put_u32(&mut sec, 44, map.get(root)?);
        match b {
            0 => plan.boot_sector(f.base, &sec),
            _ => plan.overwrite(dev, f.base + b * f.bps, &sec)?,
        }
    }
    Ok(plan)
}

// ---------------- exFAT ----------------

const EXFAT_BAD: u32 = 0xFFFF_FFF7;
const EXFAT_EOC: u32 = 0xFFFF_FFFF;

/// Viết lại các chuỗi cluster của exFAT sang bảng FAT mới và kiểm tra tính nhất quán khi đi qua.
struct ExWalk<'a> {
    sp: &'a Space,
    map: &'a Remap<'a>,
    fat: &'a [u8],
    bitmap: &'a [u8],
    table: Vec<u8>,
    seen: Seen,
}

impl ExWalk<'_> {
    fn visit(&mut self, c: u32) -> Result<u32> {
        if !self.sp.valid(c) || !bit(self.bitmap, c as u64 - 2) || u32le(self.fat, c as usize * 4) == EXFAT_BAD {
            return inconsistent(format!("cluster {c} được tham chiếu nhưng không được cấp phát"));
        }
        self.seen.mark(c)?;
        self.map.get(c)
    }

    /// Danh sách cluster (cũ) của một đối tượng. `bytes` None = theo chuỗi FAT tới hết (thư mục gốc).
    fn clusters(&self, first: u32, bytes: Option<u64>, contiguous: bool) -> Result<Vec<u32>> {
        let count = bytes.map(|b| b.div_ceil(self.sp.cb()));
        if contiguous {
            let n = count.unwrap_or(1);
            if first as u64 + n > self.sp.old_n + 2 {
                return inconsistent(format!("vùng liền mạch từ cluster {first} vượt cuối volume"));
            }
            return Ok((first..first + n as u32).collect());
        }
        let mut out = Vec::new();
        let mut c = first;
        loop {
            if !self.sp.valid(c) || out.len() as u64 > self.sp.old_n {
                return inconsistent(format!("chuỗi cluster hỏng tại {c}"));
            }
            out.push(c);
            match u32le(self.fat, c as usize * 4) {
                EXFAT_EOC => break,
                next => c = next,
            }
        }
        if count.is_some_and(|n| n != out.len() as u64) {
            return inconsistent(format!("độ dài file bắt đầu ở cluster {first} không khớp chuỗi cluster"));
        }
        Ok(out)
    }

    /// Đưa đối tượng sang bố cục mới. Trả (cluster đầu mới, còn liền mạch hay không).
    /// Vùng liền mạch bị đứt vì dời một phần → chuyển sang chuỗi FAT.
    fn place(&mut self, clusters: &[u32], contiguous: bool) -> Result<(u32, bool)> {
        let mut new = Vec::with_capacity(clusters.len());
        for &c in clusters {
            new.push(self.visit(c)?);
        }
        let keep = contiguous && new.windows(2).all(|w| w[1] == w[0] + 1);
        if !keep {
            self.link(&new);
        }
        Ok((new[0], keep))
    }

    fn link(&mut self, new: &[u32]) {
        for (i, &n) in new.iter().enumerate() {
            put_u32(&mut self.table, n as usize * 4, new.get(i + 1).copied().unwrap_or(EXFAT_EOC));
        }
    }
}

fn exfat_set_checksum(set: &[u8]) -> u16 {
    set.iter()
        .enumerate()
        .filter(|(i, _)| *i != 2 && *i != 3)
        .fold(0u16, |sum, (_, &b)| sum.rotate_right(1).wrapping_add(b as u16))
}

fn plan_exfat(dev: &dyn BlockDevice, x: &ExFat, new_length: u64) -> Result<Plan> {
    let boot = read(dev, x.base, x.bps)?;
    if boot[110] != 1 {
        return Err(Error::Unsupported("exFAT có hai bảng FAT (TexFAT)".into()));
    }
    if u16le(&boot, 106) & 0x0002 != 0 {
        return inconsistent("volume chưa được đóng sạch");
    }
    let fat = x.fat(dev)?;
    let (old_bm, bm_len) = x.bitmap(dev, &fat)?;
    let bitmap = x.read_bitmap(dev, &old_bm, bm_len)?;
    if bm_len * 8 < x.clusters {
        return inconsistent("allocation bitmap quá ngắn");
    }

    // Hình học mới
    let vol = new_length / x.bps;
    let want = (vol.saturating_sub(x.heap_off) / x.spc).min(MAX_EXFAT);
    let (fat_len, heap) = if want <= x.fat_len * x.bps / 4 - 2 {
        (x.fat_len, x.heap_off)
    } else {
        let len = ((want + 2) * 4).div_ceil(x.bps);
        let over = (x.fat_off + len).saturating_sub(x.heap_off);
        (len, x.heap_off + over.div_ceil(x.spc) * x.spc)
    };
    let new_n = (vol.saturating_sub(heap) / x.spc).min(fat_len * x.bps / 4 - 2).min(MAX_EXFAT);
    if new_n == 0 {
        return invalid("kích thước mới quá nhỏ");
    }
    let sp = Space::new(x.base, x.bps, x.spc, x.heap_off, heap, x.clusters, new_n);

    // Bitmap: lớn hơn chỗ cũ, hoặc chỗ cũ phải nhường → cấp một vùng liền mạch mới
    let bm_bytes = new_n.div_ceil(8);
    let bm_need = bm_bytes.div_ceil(sp.cb()) as usize;
    let bm_moves = bm_need > old_bm.len() || old_bm[..bm_need].iter().any(|&c| !sp.stays(c));
    let bad = |c: u32| u32le(&fat, c as usize * 4) == EXFAT_BAD;
    let used = |c: u32| bit(&bitmap, c as u64 - 2) && !bad(c);
    let (map, run) = relocate(&sp, &used, &bad, &|c| old_bm.contains(&c), if bm_moves { bm_need as u64 } else { 0 })?;
    let new_bm: Vec<u32> = if bm_moves {
        (run..run + bm_need as u32).collect()
    } else {
        old_bm[..bm_need].iter().map(|&c| (c as u64 - sp.shift) as u32).collect()
    };
    let mut plan = Plan { copies: map.copies(), ..Default::default() };

    let mut table = vec![0u8; (fat_len * x.bps) as usize];
    table[..8].copy_from_slice(&fat[..8]);
    let mut w = ExWalk { sp: &sp, map: &map, fat: &fat, bitmap: &bitmap, table, seen: Seen::new(x.clusters + 2) };
    for &c in &old_bm {
        w.seen.mark(c)?;
    }
    w.link(&new_bm);

    // Duyệt cây thư mục
    let root_clusters = w.clusters(x.root, None, false)?;
    let (new_root, _) = w.place(&root_clusters, false)?;
    let mut dirs = vec![root_clusters];
    while let Some(clusters) = dirs.pop() {
        let old = read_clusters(dev, &sp, &clusters)?;
        let mut new = old.clone();
        let count = new.len() / 32;
        let mut i = 0;
        while i < count {
            let at = i * 32;
            match new[at] {
                0 => break,
                t if t & 0x80 == 0 => i += 1, // mục đã xóa
                0x81 => {
                    put_u32(&mut new, at + 20, new_bm[0]);
                    put_u64(&mut new, at + 24, bm_bytes);
                    i += 1;
                }
                0x82 => {
                    let (first, len) = (u32le(&new, at + 20), u64le(&new, at + 24));
                    let c = w.clusters(first, Some(len), false)?;
                    put_u32(&mut new, at + 20, w.place(&c, false)?.0);
                    i += 1;
                }
                0x83 => i += 1, // nhãn volume
                0x85 | 0xA0..=0xBF => {
                    let n = 1 + new[at + 1] as usize;
                    if i + n > count {
                        return inconsistent("bộ mục thư mục bị cắt cụt");
                    }
                    let is_dir = new[at] == 0x85 && u16le(&new, at + 4) & 0x10 != 0;
                    let set = &mut new[at..at + n * 32];
                    if exfat_set_checksum(set) != u16le(set, 2) {
                        return inconsistent("checksum mục thư mục sai");
                    }
                    for e in set.chunks_exact_mut(32).skip(1) {
                        if e[0] & 0xC0 != 0xC0 {
                            return inconsistent("bộ mục thư mục thiếu mục phụ");
                        }
                        let first = u32le(e, 20);
                        if e[1] & 1 == 0 || first == 0 {
                            continue; // không cấp phát cluster
                        }
                        let contiguous = e[1] & 2 != 0;
                        let c = w.clusters(first, Some(u64le(e, 24)), contiguous)?;
                        if c.is_empty() {
                            return inconsistent("file rỗng nhưng có cluster đầu");
                        }
                        let (to, keep) = w.place(&c, contiguous)?;
                        put_u32(e, 20, to);
                        if contiguous && !keep {
                            e[1] &= !2;
                        }
                        if is_dir && e[0] == 0xC0 {
                            dirs.push(c);
                        }
                    }
                    let sum = exfat_set_checksum(set);
                    put_u16(set, 2, sum);
                    i += n;
                }
                t => return Err(Error::Unsupported(format!("exFAT có loại mục thư mục lạ 0x{t:02X}"))),
            }
        }
        emit_dir(&mut plan, &map, &clusters, &old, &new);
    }

    // Bitmap mới; cluster đánh dấu dùng mà không file nào trỏ tới = thất lạc
    let cb = sp.cb() as usize;
    let mut bm = vec![0u8; bm_need * cb];
    let mut set = |n: u32| bm[(n as usize - 2) / 8] |= 1 << ((n - 2) % 8);
    for c in 2..(x.clusters + 2) as u32 {
        if bad(c) && sp.stays(c) {
            let n = (c as u64 - sp.shift) as u32;
            put_u32(&mut w.table, n as usize * 4, EXFAT_BAD);
            if bit(&bitmap, c as u64 - 2) {
                set(n);
            }
        } else if used(c) && !w.seen.has(c) {
            return inconsistent(format!("cluster {c} được đánh dấu đang dùng nhưng không thuộc file nào"));
        } else if used(c) && !old_bm.contains(&c) {
            set(map.get(c)?);
        }
    }
    new_bm.iter().for_each(|&n| set(n));
    for (block, &n) in bm.chunks_exact(cb).zip(&new_bm) {
        if bm_moves {
            plan.fresh.push((sp.new_pos(n), block.to_vec()));
        } else {
            plan.overwrite(dev, sp.new_pos(n), block)?;
        }
    }

    plan.fat_table(dev, &[x.base + x.fat_off * x.bps], &w.table)?;

    // Vùng boot backup (sector 12..23) trước, chính (0..11) sau
    for region in [12u64, 0] {
        let at = x.base + region * x.bps;
        let mut b = read(dev, at, 12 * x.bps)?;
        put_u64(&mut b, 72, heap + new_n * x.spc);
        put_u32(&mut b, 84, fat_len as u32);
        put_u32(&mut b, 88, heap as u32);
        put_u32(&mut b, 92, new_n as u32);
        put_u32(&mut b, 96, new_root);
        b[112] = 0xFF; // PercentInUse: không rõ
        let sum = exfat_checksum(&b, x.bps as usize);
        for c in b[11 * x.bps as usize..].chunks_exact_mut(4) {
            c.copy_from_slice(&sum.to_le_bytes());
        }
        let first = x.bps as usize;
        if region == 0 {
            plan.overwrite(dev, at + x.bps, &b[first..])?;
            plan.boot_sector(at, &b[..first]);
        } else {
            plan.overwrite(dev, at, &b)?;
        }
    }
    Ok(plan)
}

// ---------------- file redo ----------------

fn redo_path(journal: &Path) -> PathBuf {
    let mut p = journal.as_os_str().to_owned();
    p.push(".redo");
    PathBuf::from(p)
}

/// Ghi bản ghi redo ra file. Trả (số byte, CRC).
fn write_redo(path: &Path, redo: &[Redo]) -> Result<(u64, u32)> {
    struct Tee<W>(W, crc32fast::Hasher, u64);
    impl<W: Write> Tee<W> {
        fn put(&mut self, b: &[u8]) -> std::io::Result<()> {
            self.1.update(b);
            self.2 += b.len() as u64;
            self.0.write_all(b)
        }
    }
    let mut out = Tee(BufWriter::with_capacity(RECORD, File::create(path)?), crc32fast::Hasher::new(), 0);
    out.put(REDO_MAGIC)?;
    for r in redo {
        for data in r.data.chunks(RECORD).enumerate() {
            let (i, chunk) = data;
            out.put(&(r.offsets.len() as u32).to_le_bytes())?;
            for o in &r.offsets {
                out.put(&(o + (i * RECORD) as u64).to_le_bytes())?;
            }
            out.put(&(chunk.len() as u32).to_le_bytes())?;
            out.put(chunk)?;
        }
    }
    let Tee(file, crc, bytes) = out;
    file.into_inner().map_err(|e| e.into_error())?.sync_all()?;
    Ok((bytes, crc.finalize()))
}

fn damaged() -> Error {
    Error::Invalid("file redo hỏng hoặc thiếu, không thể hoàn tất tự động".into())
}

/// Kiểm tra CRC toàn file trước khi động vào disk.
fn check_redo(path: &Path, j: &FatJournal) -> Result<File> {
    let mut crc = crc32fast::Hasher::new();
    let mut buf = AlignedBuf::new(RECORD);
    let mut total = 0u64;
    let mut f = File::open(path)?;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        crc.update(&buf[..n]);
        total += n as u64;
    }
    if total != j.redo_bytes || crc.finalize() != j.redo_crc {
        return Err(damaged());
    }
    Ok(File::open(path)?)
}

/// Ghi từng bản ghi redo xuống disk theo đúng thứ tự.
fn apply_redo(dev: &dyn BlockDevice, file: File, total: u64) -> Result<()> {
    let mut buf = AlignedBuf::new(RECORD);
    let mut f = BufReader::with_capacity(RECORD, file);
    let mut pos = REDO_MAGIC.len() as u64;
    let mut magic = [0u8; 8];
    f.read_exact(&mut magic)?;
    if &magic != REDO_MAGIC {
        return Err(damaged());
    }
    while pos < total {
        let mut w = [0u8; 4];
        f.read_exact(&mut w)?;
        let count = u32::from_le_bytes(w) as u64;
        let mut offsets = Vec::new();
        for _ in 0..count {
            let mut o = [0u8; 8];
            f.read_exact(&mut o)?;
            offsets.push(u64::from_le_bytes(o));
        }
        f.read_exact(&mut w)?;
        let len = u32::from_le_bytes(w) as usize;
        if len > RECORD {
            return Err(damaged());
        }
        f.read_exact(&mut buf[..len])?;
        for o in offsets {
            dev.write_at(o, &buf[..len])?;
        }
        pos += 8 + count * 8 + len as u64;
    }
    dev.flush()
}

// ---------------- thực thi ----------------

/// Đổi kích thước bằng cách dời dữ liệu. Caller đã kiểm tra vùng đích không chồng partition khác.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run(
    dev: &dyn BlockDevice,
    device_path: &str,
    fs: &Fs,
    offset: u64,
    old_length: u64,
    new_length: u64,
    journal: &Path,
    progress: Progress,
) -> Result<()> {
    if journal.exists() {
        return invalid("đã có journal dở dang, hãy resume trước");
    }
    let plan = match fs {
        Fs::Fat32(f) => plan_fat32(dev, f, new_length)?,
        Fs::ExFat(x) => plan_exfat(dev, x, new_length)?,
    };

    // Chép sang vùng trống
    let total: u64 = plan.copies.iter().map(|c| c.2).sum();
    let mut done = 0u64;
    let mut buf = AlignedBuf::new(COPY_CHUNK as usize);
    for &(src, dst, len) in &plan.copies {
        let mut at = 0;
        while at < len {
            if !progress(done, total) {
                return Err(Error::Cancelled);
            }
            let n = COPY_CHUNK.min(len - at);
            let data = &mut buf[..n as usize];
            dev.read_at(src + at, data)?;
            dev.write_at(dst + at, data)?;
            at += n;
            done += n;
        }
    }
    for (at, data) in &plan.fresh {
        dev.write_at(*at, data)?;
    }
    dev.flush()?;

    // Điểm cam kết
    let (redo_bytes, redo_crc) = write_redo(&redo_path(journal), &plan.redo)?;
    let (style, disk_id) = table::read_identity(dev)?;
    let j = FatJournal {
        version: JOURNAL_VERSION,
        device_path: device_path.to_owned(),
        disk_id,
        style,
        offset,
        old_length,
        new_length,
        redo_bytes,
        redo_crc,
    };
    save_json(journal, &Pending::Fat(j.clone()))?;
    finish(dev, &j, journal)?;
    progress(total.max(1), total.max(1));
    Ok(())
}

/// Hoàn tất thao tác đã cam kết. Chạy lại bao nhiêu lần cũng cho cùng kết quả.
pub(crate) fn finish(dev: &dyn BlockDevice, j: &FatJournal, journal: &Path) -> Result<()> {
    if j.version != JOURNAL_VERSION {
        return Err(Error::Unsupported(format!("journal FAT version {}", j.version)));
    }
    let (style, disk_id) = table::read_identity(dev)?;
    if disk_id != j.disk_id || style != j.style {
        return invalid(format!("disk không khớp journal (disk_id {disk_id} ≠ {})", j.disk_id));
    }
    table::repair_gpt(dev)?;
    let layout = table::read_layout(dev)?;
    let p = layout
        .partitions
        .iter()
        .find(|p| p.offset == j.offset && !is_mbr_container(&p.type_id))
        .ok_or_else(|| Error::Invalid(format!("không còn partition tại byte {}", j.offset)))?;
    if p.length != j.old_length && p.length != j.new_length {
        return invalid("partition đã bị đổi kích thước sau khi thao tác bị ngắt, dừng để kiểm tra tay");
    }

    // File system không bao giờ lớn hơn partition: nới bảng trước, thu bảng sau
    if j.new_length > p.length {
        table::set_partition_length(dev, p.slot, j.new_length)?;
    }
    let redo = check_redo(&redo_path(journal), j)?;
    dev.write_at(j.offset, &vec![0u8; dev.sector_size() as usize])?;
    dev.flush()?;
    apply_redo(dev, redo, j.redo_bytes)?;
    if j.new_length < p.length {
        table::set_partition_length(dev, p.slot, j.new_length)?;
    }
    dev.refresh_os_view()?;
    remove_journal(journal)?;
    let _ = fs::remove_file(redo_path(journal));
    Ok(())
}
