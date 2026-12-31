//! Đọc / sửa bảng phân vùng MBR và GPT trực tiếp từ sector.

use crate::device::BlockDevice;
use crate::error::{invalid, Error, Result};
use serde::{Deserialize, Serialize};

pub const MIB: u64 = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PartitionStyle {
    Mbr,
    Gpt,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PartitionEntry {
    /// Vị trí slot trong bảng (MBR: 0..3, GPT: 0..NumberOfEntries-1).
    pub slot: u32,
    /// Byte offset trên disk.
    pub offset: u64,
    /// Kích thước (byte).
    pub length: u64,
    /// MBR: "0x07"; GPT: "{EBD0A0A2-B9E5-4433-87C0-68B6B72699C7}".
    pub type_id: String,
    pub unique_id: Option<String>,
    pub name: String,
    /// Partition logical trong extended (MBR). Slot = 4 + chỉ số.
    #[serde(default)]
    pub logical: bool,
    /// Logical: byte offset của EBR mô tả nó.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ebr_offset: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskLayout {
    pub style: PartitionStyle,
    /// MBR: disk signature (hex); GPT: disk GUID.
    pub disk_id: String,
    pub sector_size: u32,
    pub disk_size: u64,
    /// Vùng được phép đặt partition: [usable_start, usable_end) (byte).
    pub usable_start: u64,
    pub usable_end: u64,
    pub partitions: Vec<PartitionEntry>,
}

impl DiskLayout {
    pub fn find_slot(&self, slot: u32) -> Option<&PartitionEntry> {
        self.partitions.iter().find(|p| p.slot == slot)
    }
}

// ---------- tiện ích byte ----------

fn u16le(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes(b[o..o + 2].try_into().unwrap())
}
fn u32le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u64le(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}
fn put_u32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}
fn put_u64(b: &mut [u8], o: usize, v: u64) {
    b[o..o + 8].copy_from_slice(&v.to_le_bytes());
}

pub fn guid_to_string(g: &[u8]) -> String {
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        u32le(g, 0),
        u16le(g, 4),
        u16le(g, 6),
        g[8], g[9], g[10], g[11], g[12], g[13], g[14], g[15]
    )
}

pub(crate) fn read_sectors(dev: &dyn BlockDevice, lba: u64, count: u64) -> Result<Vec<u8>> {
    let ss = dev.sector_size() as u64;
    let mut buf = vec![0u8; (count * ss) as usize];
    dev.read_at(lba * ss, &mut buf)?;
    Ok(buf)
}

// ---------- MBR ----------

const MBR_TABLE: usize = 446;

struct MbrEntry {
    ptype: u8,
    lba: u32,
    sectors: u32,
}

fn mbr_entries(mbr: &[u8]) -> [MbrEntry; 4] {
    std::array::from_fn(|i| {
        let o = MBR_TABLE + i * 16;
        MbrEntry { ptype: mbr[o + 4], lba: u32le(mbr, o + 8), sectors: u32le(mbr, o + 12) }
    })
}

pub fn is_mbr_container(type_id: &str) -> bool {
    matches!(type_id, "0x05" | "0x0F" | "0x85")
}

// ---------- GPT ----------

struct GptHeader {
    header_size: usize,
    my_lba: u64,
    alt_lba: u64,
    first_usable: u64,
    last_usable: u64,
    disk_guid: [u8; 16],
    entries_lba: u64,
    num_entries: u32,
    entry_size: u32,
}

fn parse_gpt_header(sec: &[u8]) -> Result<GptHeader> {
    if &sec[0..8] != b"EFI PART" {
        return Err(Error::BadTable("thiếu chữ ký 'EFI PART'".into()));
    }
    let header_size = u32le(sec, 12) as usize;
    if !(92..=sec.len()).contains(&header_size) {
        return Err(Error::BadTable(format!("HeaderSize lạ: {header_size}")));
    }
    let mut raw = sec[..header_size].to_vec();
    put_u32(&mut raw, 16, 0);
    if crc32fast::hash(&raw) != u32le(sec, 16) {
        return Err(Error::BadTable("CRC header GPT sai".into()));
    }
    let entry_size = u32le(sec, 84);
    if entry_size < 128 || entry_size % 8 != 0 {
        return Err(Error::BadTable(format!("SizeOfPartitionEntry lạ: {entry_size}")));
    }
    Ok(GptHeader {
        header_size,
        my_lba: u64le(sec, 24),
        alt_lba: u64le(sec, 32),
        first_usable: u64le(sec, 40),
        last_usable: u64le(sec, 48),
        disk_guid: sec[56..72].try_into().unwrap(),
        entries_lba: u64le(sec, 72),
        num_entries: u32le(sec, 80),
        entry_size,
    })
}

fn entries_sectors(dev: &dyn BlockDevice, h: &GptHeader) -> u64 {
    let bytes = h.num_entries as u64 * h.entry_size as u64;
    bytes.div_ceil(dev.sector_size() as u64)
}

fn read_gpt_entries(dev: &dyn BlockDevice, h: &GptHeader, header_sec: &[u8]) -> Result<Vec<u8>> {
    let bytes = h.num_entries as usize * h.entry_size as usize;
    let mut buf = read_sectors(dev, h.entries_lba, entries_sectors(dev, h))?;
    buf.truncate(bytes);
    if crc32fast::hash(&buf) != u32le(header_sec, 88) {
        return Err(Error::BadTable("CRC mảng partition entry GPT sai".into()));
    }
    Ok(buf)
}

fn read_gpt(dev: &dyn BlockDevice) -> Result<DiskLayout> {
    let ss = dev.sector_size() as u64;
    let hsec = read_sectors(dev, 1, 1)?;
    let h = parse_gpt_header(&hsec)?;
    let ents = read_gpt_entries(dev, &h, &hsec)?;

    let mut partitions = Vec::new();
    for i in 0..h.num_entries as usize {
        let e = &ents[i * h.entry_size as usize..(i + 1) * h.entry_size as usize];
        if e[0..16].iter().all(|&b| b == 0) {
            continue;
        }
        let first = u64le(e, 32);
        let last = u64le(e, 40);
        if last < first {
            return Err(Error::BadTable(format!("entry {i}: LastLBA < FirstLBA")));
        }
        let name_u16: Vec<u16> = e[56..128]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&c| c != 0)
            .collect();
        partitions.push(PartitionEntry {
            slot: i as u32,
            offset: first * ss,
            length: (last - first + 1) * ss,
            type_id: guid_to_string(&e[0..16]),
            unique_id: Some(guid_to_string(&e[16..32])),
            name: String::from_utf16_lossy(&name_u16),
            logical: false,
            ebr_offset: None,
        });
    }

    Ok(DiskLayout {
        style: PartitionStyle::Gpt,
        disk_id: guid_to_string(&h.disk_guid),
        sector_size: dev.sector_size(),
        disk_size: dev.size(),
        usable_start: h.first_usable * ss,
        usable_end: (h.last_usable + 1) * ss,
        partitions,
    })
}

/// Vùng `(offset, độ dài)` byte của header và mảng entry, cả bản chính lẫn bản backup. Luôn nằm ngoài vùng đặt partition.
pub fn gpt_areas(dev: &dyn BlockDevice) -> Result<Vec<(u64, u64)>> {
    let ss = dev.sector_size() as u64;
    let primary = parse_gpt_header(&read_sectors(dev, 1, 1)?)?;
    let mut headers = vec![(1, primary)];
    // Bản backup hỏng thì không biết mảng entry của nó ở đâu: bỏ qua
    let alt = headers[0].1.alt_lba;
    if let Ok(h) = read_sectors(dev, alt, 1).and_then(|s| parse_gpt_header(&s)) {
        headers.push((alt, h));
    }
    Ok(headers
        .iter()
        .flat_map(|(lba, h)| [(lba * ss, ss), (h.entries_lba * ss, entries_sectors(dev, h) * ss)])
        .collect())
}

/// Mất điện giữa lúc ghi mảng entry và header của GPT chính → CRC lệch, bảng không đọc được.
/// Bản backup luôn được ghi xong trước, nên chép lại từ đó. Không làm gì nếu bảng chính còn tốt (hoặc disk MBR).
pub fn repair_gpt(dev: &dyn BlockDevice) -> Result<()> {
    if !mbr_entries(&read_sectors(dev, 0, 1)?).iter().any(|e| e.ptype == 0xEE) {
        return Ok(());
    }
    let hsec = read_sectors(dev, 1, 1)?;
    let h = parse_gpt_header(&hsec)?;
    if read_gpt_entries(dev, &h, &hsec).is_ok() {
        return Ok(());
    }
    let bsec = read_sectors(dev, h.alt_lba, 1)?;
    let backup = parse_gpt_header(&bsec)?;
    if backup.disk_guid != h.disk_guid {
        return Err(Error::BadTable("GPT backup không cùng disk với GPT chính".into()));
    }
    let ents = read_gpt_entries(dev, &backup, &bsec)?;
    write_gpt_copy(dev, 1, &ents)?;
    dev.flush()
}

/// Kiểu bảng + id disk, không đọc danh sách partition: dùng được cả khi chuỗi EBR đang ghi dở (resume).
pub fn read_identity(dev: &dyn BlockDevice) -> Result<(PartitionStyle, String)> {
    let mbr = read_sectors(dev, 0, 1)?;
    if mbr[510] != 0x55 || mbr[511] != 0xAA {
        return Err(Error::BadTable("không có chữ ký 0x55AA ở sector 0 (disk RAW?)".into()));
    }
    if mbr_entries(&mbr).iter().any(|e| e.ptype == 0xEE) {
        let h = parse_gpt_header(&read_sectors(dev, 1, 1)?)?;
        return Ok((PartitionStyle::Gpt, guid_to_string(&h.disk_guid)));
    }
    Ok((PartitionStyle::Mbr, format!("{:08X}", u32le(&mbr, 440))))
}

/// Đọc bảng phân vùng. Disk có MBR bảo vệ (type 0xEE) được đọc như GPT.
pub fn read_layout(dev: &dyn BlockDevice) -> Result<DiskLayout> {
    let ss = dev.sector_size() as u64;
    let mbr = read_sectors(dev, 0, 1)?;
    if mbr[510] != 0x55 || mbr[511] != 0xAA {
        return Err(Error::BadTable("không có chữ ký 0x55AA ở sector 0 (disk RAW?)".into()));
    }
    let entries = mbr_entries(&mbr);
    if entries.iter().any(|e| e.ptype == 0xEE) {
        return read_gpt(dev);
    }

    let mut partitions: Vec<PartitionEntry> = entries
        .iter()
        .enumerate()
        .filter(|(_, e)| e.ptype != 0 && e.sectors != 0)
        .map(|(i, e)| PartitionEntry {
            slot: i as u32,
            offset: e.lba as u64 * ss,
            length: e.sectors as u64 * ss,
            type_id: format!("0x{:02X}", e.ptype),
            unique_id: None,
            name: String::new(),
            logical: false,
            ebr_offset: None,
        })
        .collect();
    if entries.iter().any(|e| crate::ebr::is_container(e.ptype) && e.sectors != 0) {
        let model = crate::ebr::read_model(dev)?;
        partitions.extend(model.logicals.iter().enumerate().map(|(i, l)| PartitionEntry {
            slot: 4 + i as u32,
            offset: l.lba * ss,
            length: l.sectors * ss,
            type_id: format!("0x{:02X}", l.ptype),
            unique_id: None,
            name: String::new(),
            logical: true,
            ebr_offset: Some(l.ebr * ss),
        }));
    }

    Ok(DiskLayout {
        style: PartitionStyle::Mbr,
        disk_id: format!("{:08X}", u32le(&mbr, 440)),
        sector_size: dev.sector_size(),
        disk_size: dev.size(),
        usable_start: ss,
        // MBR chỉ địa chỉ hóa được 2^32 sector
        usable_end: dev.size().min(u32::MAX as u64 * ss),
        partitions,
    })
}

fn write_gpt_copy(dev: &dyn BlockDevice, header_lba: u64, ents: &[u8]) -> Result<()> {
    let ss = dev.sector_size() as u64;
    let mut hsec = read_sectors(dev, header_lba, 1)?;
    let h = parse_gpt_header(&hsec)?;
    if h.my_lba != header_lba {
        return Err(Error::BadTable(format!("MyLBA={} khác vị trí header {header_lba}", h.my_lba)));
    }
    if ents.len() != h.num_entries as usize * h.entry_size as usize {
        return Err(Error::BadTable("hai bản GPT có kích thước mảng entry khác nhau".into()));
    }

    // giữ nguyên phần đuôi sector cuối của mảng entry (nếu có)
    let mut ebuf = read_sectors(dev, h.entries_lba, entries_sectors(dev, &h))?;
    ebuf[..ents.len()].copy_from_slice(ents);
    dev.write_at(h.entries_lba * ss, &ebuf)?;

    put_u32(&mut hsec, 88, crc32fast::hash(ents));
    put_u32(&mut hsec, 16, 0);
    let crc = crc32fast::hash(&hsec[..h.header_size]);
    put_u32(&mut hsec, 16, crc);
    dev.write_at(header_lba * ss, &hsec)?;
    Ok(())
}

/// Đổi vị trí bắt đầu của partition ở `slot`, giữ nguyên kích thước.
/// GPT: ghi bản backup trước rồi tới bản primary, tính lại CRC cả hai.
/// Không kiểm tra chồng lấn: caller (mover) phải validate trước.
pub fn set_partition_start(dev: &dyn BlockDevice, slot: u32, new_offset: u64) -> Result<()> {
    let ss = dev.sector_size() as u64;
    if new_offset % ss != 0 {
        return invalid("offset mới không căn sector");
    }
    let new_first = new_offset / ss;
    let mut mbr = read_sectors(dev, 0, 1)?;

    if mbr_entries(&mbr).iter().any(|e| e.ptype == 0xEE) {
        let hsec = read_sectors(dev, 1, 1)?;
        let primary = parse_gpt_header(&hsec)?;
        let mut ents = read_gpt_entries(dev, &primary, &hsec)?;
        if slot >= primary.num_entries {
            return invalid(format!("slot {slot} vượt NumberOfEntries"));
        }
        let o = slot as usize * primary.entry_size as usize;
        let first = u64le(&ents, o + 32);
        let last = u64le(&ents, o + 40);
        put_u64(&mut ents, o + 32, new_first);
        put_u64(&mut ents, o + 40, new_first + (last - first));

        write_gpt_copy(dev, primary.alt_lba, &ents)?;
        write_gpt_copy(dev, 1, &ents)?;
    } else {
        if slot > 3 {
            return invalid("MBR chỉ có slot 0..3");
        }
        let new_lba = u32::try_from(new_first)
            .map_err(|_| Error::Invalid("offset vượt giới hạn 32-bit LBA của MBR".into()))?;
        let o = MBR_TABLE + slot as usize * 16;
        // CHS không còn dùng: đặt giá trị "dùng LBA" chuẩn
        mbr[o + 1..o + 4].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
        mbr[o + 5..o + 8].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
        put_u32(&mut mbr, o + 8, new_lba);
        dev.write_at(0, &mbr)?;
    }
    dev.flush()
}

// ---------- thêm partition (dùng cho copy) ----------

const GUID_BASIC_DATA: [u8; 16] = [
    0xA2, 0xA0, 0xD0, 0xEB, 0xE5, 0xB9, 0x33, 0x44, 0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7,
];
const GUID_EFI_SYSTEM: [u8; 16] = [
    0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11, 0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B,
];
const GUID_WINRE: [u8; 16] = [
    0xA4, 0xBB, 0x94, 0xDE, 0xD1, 0x06, 0x40, 0x4D, 0xA1, 0x6A, 0xBF, 0xD5, 0x01, 0x79, 0xD6, 0xAC,
];
const GUID_LINUX_FS: [u8; 16] = [
    0xAF, 0x3D, 0xC6, 0x0F, 0x83, 0x84, 0x72, 0x47, 0x8E, 0x79, 0x3D, 0x69, 0xD8, 0x47, 0x7D, 0xE4,
];

/// Entry thô của một partition (giữ nguyên type, tên, thuộc tính khi copy).
#[derive(Debug, Clone)]
pub struct RawEntry {
    pub style: PartitionStyle,
    /// GPT: entry_size byte; MBR: 16 byte.
    pub bytes: Vec<u8>,
}

impl RawEntry {
    fn gpt_type(&self) -> [u8; 16] {
        self.bytes[0..16].try_into().unwrap()
    }
    /// Partition chứa boot loader: ESP, hoặc partition Active trên MBR.
    pub fn is_system(&self) -> bool {
        match self.style {
            PartitionStyle::Gpt => self.gpt_type() == GUID_EFI_SYSTEM,
            PartitionStyle::Mbr => self.bytes[0] == 0x80 || self.bytes[4] == 0xEF,
        }
    }
    pub fn gpt_unique(&self) -> Option<[u8; 16]> {
        (self.style == PartitionStyle::Gpt).then(|| self.bytes[16..32].try_into().unwrap())
    }
}

pub fn read_raw_entry(dev: &dyn BlockDevice, slot: u32) -> Result<RawEntry> {
    let mbr = read_sectors(dev, 0, 1)?;
    if mbr_entries(&mbr).iter().any(|e| e.ptype == 0xEE) {
        let hsec = read_sectors(dev, 1, 1)?;
        let h = parse_gpt_header(&hsec)?;
        if slot >= h.num_entries {
            return invalid(format!("slot {slot} vượt NumberOfEntries"));
        }
        let ents = read_gpt_entries(dev, &h, &hsec)?;
        let o = slot as usize * h.entry_size as usize;
        Ok(RawEntry { style: PartitionStyle::Gpt, bytes: ents[o..o + h.entry_size as usize].to_vec() })
    } else {
        if slot > 3 {
            // logical: chỉ cần status + type làm mẫu
            let m = crate::ebr::read_model(dev)?;
            let l = m.logicals.get(slot as usize - 4).ok_or_else(|| Error::Invalid(format!("không có logical slot {slot}")))?;
            let mut bytes = vec![0u8; 16];
            bytes[0] = l.status;
            bytes[4] = l.ptype;
            return Ok(RawEntry { style: PartitionStyle::Mbr, bytes });
        }
        let o = MBR_TABLE + slot as usize * 16;
        Ok(RawEntry { style: PartitionStyle::Mbr, bytes: mbr[o..o + 16].to_vec() })
    }
}

/// Nhận dạng file system từ boot sector (để chọn type MBR phù hợp khi đổi kiểu bảng).
pub fn detect_fs(boot: &[u8]) -> Option<&'static str> {
    if boot.len() < 90 {
        return None;
    }
    match () {
        _ if &boot[3..11] == b"NTFS    " => Some("NTFS"),
        _ if &boot[3..11] == b"EXFAT   " => Some("exFAT"),
        _ if &boot[82..90] == b"FAT32   " => Some("FAT32"),
        _ if &boot[54..59] == b"FAT16" || &boot[54..59] == b"FAT12" => Some("FAT"),
        _ => None,
    }
}

fn mbr_type_to_gpt(t: u8) -> [u8; 16] {
    match t {
        0xEF => GUID_EFI_SYSTEM,
        0x27 => GUID_WINRE,
        0x83 => GUID_LINUX_FS,
        _ => GUID_BASIC_DATA,
    }
}

fn gpt_type_to_mbr(g: &[u8; 16], fs: Option<&str>) -> Result<u8> {
    Ok(match *g {
        GUID_EFI_SYSTEM => 0xEF,
        GUID_WINRE => 0x27,
        GUID_LINUX_FS => 0x83,
        GUID_BASIC_DATA => match fs {
            Some("FAT32") => 0x0C,
            Some("FAT") => 0x0E,
            _ => 0x07, // NTFS / exFAT / không rõ
        },
        _ => {
            return Err(Error::Unsupported(format!(
                "loại partition GPT {} không có tương đương MBR",
                guid_to_string(g)
            )))
        }
    })
}

/// Thêm partition vào slot trống đầu tiên. `template` lấy type/tên/thuộc tính từ partition nguồn;
/// `unique` = GUID mới cho GPT (None = giữ GUID của nguồn). Trả về slot.
/// Không kiểm tra chồng lấn: caller phải validate.
pub fn add_partition(
    dev: &dyn BlockDevice,
    offset: u64,
    length: u64,
    template: &RawEntry,
    fs: Option<&str>,
    unique: Option<[u8; 16]>,
) -> Result<u32> {
    let ss = dev.sector_size() as u64;
    if offset % ss != 0 || length % ss != 0 || length == 0 {
        return invalid("offset/kích thước không căn sector");
    }
    let first = offset / ss;
    let last = first + length / ss - 1;
    let mut mbr = read_sectors(dev, 0, 1)?;

    if mbr_entries(&mbr).iter().any(|e| e.ptype == 0xEE) {
        let hsec = read_sectors(dev, 1, 1)?;
        let primary = parse_gpt_header(&hsec)?;
        let mut ents = read_gpt_entries(dev, &primary, &hsec)?;
        let es = primary.entry_size as usize;
        let slot = (0..primary.num_entries as usize)
            .find(|&i| ents[i * es..i * es + 16].iter().all(|&b| b == 0))
            .ok_or_else(|| Error::Invalid("bảng GPT hết slot trống".into()))?;
        let e = &mut ents[slot * es..(slot + 1) * es];
        e.fill(0);
        match template.style {
            PartitionStyle::Gpt => {
                let n = es.min(template.bytes.len());
                e[..n].copy_from_slice(&template.bytes[..n]);
            }
            PartitionStyle::Mbr => e[0..16].copy_from_slice(&mbr_type_to_gpt(template.bytes[4])),
        }
        match unique.or_else(|| template.gpt_unique()) {
            Some(u) => e[16..32].copy_from_slice(&u),
            None => e[16..32].copy_from_slice(uuid::Uuid::new_v4().to_bytes_le().as_slice()),
        }
        put_u64(e, 32, first);
        put_u64(e, 40, last);

        write_gpt_copy(dev, primary.alt_lba, &ents)?;
        write_gpt_copy(dev, 1, &ents)?;
        dev.flush()?;
        Ok(slot as u32)
    } else {
        let entries = mbr_entries(&mbr);
        let slot = (0..4)
            .find(|&i| entries[i].ptype == 0 || entries[i].sectors == 0)
            .ok_or_else(|| Error::Invalid("MBR đã đủ 4 partition primary".into()))?;
        let lba = u32::try_from(first).map_err(|_| Error::Invalid("vượt giới hạn 32-bit LBA của MBR".into()))?;
        let count = u32::try_from(last - first + 1)
            .map_err(|_| Error::Invalid("partition quá lớn cho MBR (> 2 TiB với sector 512)".into()))?;
        let ptype = match template.style {
            PartitionStyle::Mbr => template.bytes[4],
            PartitionStyle::Gpt => gpt_type_to_mbr(&template.gpt_type(), fs)?,
        };
        let o = MBR_TABLE + slot * 16;
        mbr[o] = 0x00; // không active
        mbr[o + 1..o + 4].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
        mbr[o + 4] = ptype;
        mbr[o + 5..o + 8].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
        put_u32(&mut mbr, o + 8, lba);
        put_u32(&mut mbr, o + 12, count);
        dev.write_at(0, &mbr)?;
        dev.flush()?;
        Ok(slot as u32)
    }
}

// ---------- tạo bảng mới (dùng cho clone) ----------

const GPT_ENTRIES: u64 = 128;
const GPT_ENTRY_SIZE: u64 = 128;

/// Vùng usable [start, end) byte nếu ghi GPT mới (128 entry) lên disk này.
pub fn new_gpt_usable(dev: &dyn BlockDevice) -> (u64, u64) {
    let ss = dev.sector_size() as u64;
    let total = dev.size() / ss;
    let ent = (GPT_ENTRIES * GPT_ENTRY_SIZE).div_ceil(ss);
    ((2 + ent) * ss, (total - 1 - ent) * ss)
}

/// Vùng usable [start, end) byte nếu ghi MBR mới.
pub fn new_mbr_usable(dev: &dyn BlockDevice) -> (u64, u64) {
    let ss = dev.sector_size() as u64;
    (ss, dev.size().min(u32::MAX as u64 * ss))
}

pub fn parse_guid(s: &str) -> Result<[u8; 16]> {
    let u = uuid::Uuid::parse_str(s.trim().trim_matches(|c| c == '{' || c == '}'))
        .map_err(|_| Error::Invalid(format!("GUID không hợp lệ: {s}")))?;
    Ok(u.to_bytes_le())
}

/// Ghi GPT mới: backup trước, primary sau, protective MBR CUỐI CÙNG (bảng chỉ "xuất hiện" khi mọi thứ đã ghi).
/// `entries`: tối đa 128, mỗi entry 128 byte (FirstLBA/LastLBA đã điền).
pub fn write_new_gpt(dev: &dyn BlockDevice, disk_guid: [u8; 16], entries: &[[u8; 128]]) -> Result<()> {
    if entries.len() as u64 > GPT_ENTRIES {
        return invalid("quá 128 partition");
    }
    let ss = dev.sector_size() as u64;
    let total = dev.size() / ss;
    let ent_sectors = (GPT_ENTRIES * GPT_ENTRY_SIZE).div_ceil(ss);
    let (start, end) = new_gpt_usable(dev);

    let mut ents = vec![0u8; (ent_sectors * ss) as usize];
    for (i, e) in entries.iter().enumerate() {
        ents[i * 128..(i + 1) * 128].copy_from_slice(e);
    }
    let ecrc = crc32fast::hash(&ents[..(GPT_ENTRIES * GPT_ENTRY_SIZE) as usize]);

    for (my, alt, elba) in [(total - 1, 1, total - 1 - ent_sectors), (1, total - 1, 2)] {
        let mut h = vec![0u8; ss as usize];
        h[0..8].copy_from_slice(b"EFI PART");
        put_u32(&mut h, 8, 0x0001_0000);
        put_u32(&mut h, 12, 92);
        put_u64(&mut h, 24, my);
        put_u64(&mut h, 32, alt);
        put_u64(&mut h, 40, start / ss);
        put_u64(&mut h, 48, end / ss - 1);
        h[56..72].copy_from_slice(&disk_guid);
        put_u64(&mut h, 72, elba);
        put_u32(&mut h, 80, GPT_ENTRIES as u32);
        put_u32(&mut h, 84, GPT_ENTRY_SIZE as u32);
        put_u32(&mut h, 88, ecrc);
        let crc = crc32fast::hash(&h[..92]);
        put_u32(&mut h, 16, crc);
        dev.write_at(elba * ss, &ents)?;
        dev.write_at(my * ss, &h)?;
    }
    dev.flush()?;

    let mut mbr = vec![0u8; ss as usize];
    mbr[MBR_TABLE + 1..MBR_TABLE + 4].copy_from_slice(&[0x00, 0x02, 0x00]);
    mbr[MBR_TABLE + 4] = 0xEE;
    mbr[MBR_TABLE + 5..MBR_TABLE + 8].copy_from_slice(&[0xFF, 0xFF, 0xFF]);
    put_u32(&mut mbr, MBR_TABLE + 8, 1);
    put_u32(&mut mbr, MBR_TABLE + 12, (total - 1).min(u32::MAX as u64) as u32);
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    dev.write_at(0, &mbr)?;
    dev.flush()
}

/// Ghi MBR mới: boot code (≤ 440 byte), signature, tối đa 4 entry 16 byte.
pub fn write_new_mbr(dev: &dyn BlockDevice, boot_code: &[u8], signature: u32, entries: &[[u8; 16]]) -> Result<()> {
    if entries.len() > 4 {
        return invalid("MBR tối đa 4 partition primary");
    }
    let mut mbr = vec![0u8; dev.sector_size() as usize];
    let n = boot_code.len().min(440);
    mbr[..n].copy_from_slice(&boot_code[..n]);
    put_u32(&mut mbr, 440, signature);
    for (i, e) in entries.iter().enumerate() {
        mbr[MBR_TABLE + i * 16..MBR_TABLE + (i + 1) * 16].copy_from_slice(e);
    }
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    dev.write_at(0, &mbr)?;
    dev.flush()
}

/// Entry GPT 128 byte từ entry thô nguồn (GPT: giữ type/tên/thuộc tính; MBR: đổi type).
pub fn gpt_entry_from(template: &RawEntry, first_lba: u64, last_lba: u64, unique: [u8; 16]) -> [u8; 128] {
    let mut e = [0u8; 128];
    match template.style {
        PartitionStyle::Gpt => {
            let n = 128.min(template.bytes.len());
            e[..n].copy_from_slice(&template.bytes[..n]);
        }
        PartitionStyle::Mbr => e[0..16].copy_from_slice(&mbr_type_to_gpt(template.bytes[4])),
    }
    e[16..32].copy_from_slice(&unique);
    put_u64(&mut e, 32, first_lba);
    put_u64(&mut e, 40, last_lba);
    e
}

/// Entry MBR 16 byte, giữ status (active) và type của nguồn MBR.
pub fn mbr_entry_from(template: &RawEntry, fs: Option<&str>, lba: u32, sectors: u32) -> Result<[u8; 16]> {
    let mut e = [0u8; 16];
    let (status, ptype) = match template.style {
        PartitionStyle::Mbr => (template.bytes[0], template.bytes[4]),
        PartitionStyle::Gpt => (0, gpt_type_to_mbr(&template.gpt_type(), fs)?),
    };
    e[0] = status;
    e[1..4].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
    e[4] = ptype;
    e[5..8].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
    put_u32(&mut e, 8, lba);
    put_u32(&mut e, 12, sectors);
    Ok(e)
}

/// Đổi độ dài partition ở `slot` (giữ điểm bắt đầu). Caller validate chồng lấn.
pub fn set_partition_length(dev: &dyn BlockDevice, slot: u32, new_length: u64) -> Result<()> {
    let ss = dev.sector_size() as u64;
    if new_length % ss != 0 || new_length == 0 {
        return invalid("độ dài mới không căn sector");
    }
    let mut mbr = read_sectors(dev, 0, 1)?;
    if mbr_entries(&mbr).iter().any(|e| e.ptype == 0xEE) {
        let hsec = read_sectors(dev, 1, 1)?;
        let primary = parse_gpt_header(&hsec)?;
        let mut ents = read_gpt_entries(dev, &primary, &hsec)?;
        if slot >= primary.num_entries {
            return invalid(format!("slot {slot} vượt NumberOfEntries"));
        }
        let o = slot as usize * primary.entry_size as usize;
        let first = u64le(&ents, o + 32);
        put_u64(&mut ents, o + 40, first + new_length / ss - 1);
        write_gpt_copy(dev, primary.alt_lba, &ents)?;
        write_gpt_copy(dev, 1, &ents)?;
    } else {
        if slot > 3 {
            return crate::ebr::set_logical_sectors(dev, slot, new_length / ss);
        }
        let n = u32::try_from(new_length / ss).map_err(|_| Error::Invalid("vượt giới hạn MBR".into()))?;
        put_u32(&mut mbr, MBR_TABLE + slot as usize * 16 + 12, n);
        dev.write_at(0, &mbr)?;
    }
    dev.flush()
}

// ---------- tạo bảng (dùng cho test) ----------

#[cfg(test)]
pub(crate) mod testutil {
    use super::*;

    pub const BASIC_DATA: [u8; 16] = [
        0xA2, 0xA0, 0xD0, 0xEB, 0xE5, 0xB9, 0x33, 0x44, 0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7,
    ];

    /// Tạo GPT 128 entry. `parts`: (first_lba, last_lba).
    pub fn create_gpt(dev: &dyn BlockDevice, parts: &[(u64, u64)]) {
        let ss = dev.sector_size() as u64;
        let total = dev.size() / ss;
        let ent_sectors = 128 * 128 / ss;

        let mut mbr = vec![0u8; ss as usize];
        mbr[MBR_TABLE + 4] = 0xEE;
        put_u32(&mut mbr, MBR_TABLE + 8, 1);
        put_u32(&mut mbr, MBR_TABLE + 12, (total - 1).min(u32::MAX as u64) as u32);
        mbr[510] = 0x55;
        mbr[511] = 0xAA;
        dev.write_at(0, &mbr).unwrap();

        let mut ents = vec![0u8; 128 * 128];
        for (i, &(f, l)) in parts.iter().enumerate() {
            let o = i * 128;
            ents[o..o + 16].copy_from_slice(&BASIC_DATA);
            ents[o + 16] = i as u8 + 1; // unique GUID giả
            put_u64(&mut ents, o + 32, f);
            put_u64(&mut ents, o + 40, l);
            for (k, c) in "Dữ liệu".encode_utf16().enumerate() {
                ents[o + 56 + k * 2..o + 58 + k * 2].copy_from_slice(&c.to_le_bytes());
            }
        }
        let ecrc = crc32fast::hash(&ents);

        let first_usable = 2 + ent_sectors;
        let last_usable = total - 2 - ent_sectors;
        for (my, alt, elba) in [(1, total - 1, 2), (total - 1, 1, total - 1 - ent_sectors)] {
            let mut h = vec![0u8; ss as usize];
            h[0..8].copy_from_slice(b"EFI PART");
            put_u32(&mut h, 8, 0x0001_0000);
            put_u32(&mut h, 12, 92);
            put_u64(&mut h, 24, my);
            put_u64(&mut h, 32, alt);
            put_u64(&mut h, 40, first_usable);
            put_u64(&mut h, 48, last_usable);
            h[56] = 0xAB; // disk GUID giả
            put_u64(&mut h, 72, elba);
            put_u32(&mut h, 80, 128);
            put_u32(&mut h, 84, 128);
            put_u32(&mut h, 88, ecrc);
            let crc = crc32fast::hash(&h[..92]);
            put_u32(&mut h, 16, crc);
            dev.write_at(elba * ss, &ents).unwrap();
            dev.write_at(my * ss, &h).unwrap();
        }
    }

    /// Tạo MBR với các partition primary type 0x07. `parts`: (lba, sectors).
    pub fn create_mbr(dev: &dyn BlockDevice, parts: &[(u32, u32)]) {
        let mut mbr = vec![0u8; dev.sector_size() as usize];
        put_u32(&mut mbr, 440, 0x1234_ABCD);
        for (i, &(lba, n)) in parts.iter().enumerate() {
            let o = MBR_TABLE + i * 16;
            mbr[o + 4] = 0x07;
            put_u32(&mut mbr, o + 8, lba);
            put_u32(&mut mbr, o + 12, n);
        }
        mbr[510] = 0x55;
        mbr[511] = 0xAA;
        dev.write_at(0, &mbr).unwrap();
    }
}
