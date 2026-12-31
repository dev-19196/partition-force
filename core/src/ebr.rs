//! Partition logical trong extended partition (MBR): đọc chuỗi EBR, đổi Primary ⇄ Logical.
//!
//! Quy ước: logical được đánh slot = 4 + chỉ số (theo thứ tự vị trí trên disk).
//! Mỗi logical có một EBR (1 sector) nằm ngay trước nó, trong vùng extended:
//!   entry 1: logical (LBA tương đối so với EBR của nó)
//!   entry 2: liên kết tới EBR kế tiếp (LBA tương đối so với ĐẦU extended)
//! Ghi: EBR từ cuối về đầu (đích của liên kết luôn có trước liên kết), sector 0 (MBR) sau cùng.
//! Đổi điểm đầu extended làm mọi liên kết tương đối đổi theo → không atomic; thao tác dài (di chuyển)
//! phải giữ ảnh các sector trong journal để ghi lại được, xem [`plan_move`].

use crate::device::BlockDevice;
use crate::error::{invalid, Error, Result};
use crate::table::{read_sectors, MIB};
use serde::{Deserialize, Serialize};

const TABLE: usize = 446;

pub fn is_container(t: u8) -> bool {
    matches!(t, 0x05 | 0x0F | 0x85)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MbrSlot {
    pub status: u8,
    pub ptype: u8,
    pub lba: u64,
    pub sectors: u64,
}

impl MbrSlot {
    pub fn end(&self) -> u64 {
        self.lba + self.sectors
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Logical {
    /// LBA tuyệt đối của EBR mô tả logical này.
    pub ebr: u64,
    pub status: u8,
    pub ptype: u8,
    /// LBA tuyệt đối của dữ liệu.
    pub lba: u64,
    pub sectors: u64,
}

impl Logical {
    pub fn end(&self) -> u64 {
        self.lba + self.sectors
    }
}

#[derive(Debug, Clone)]
pub struct MbrModel {
    pub sector0: Vec<u8>,
    pub primaries: [Option<MbrSlot>; 4],
    /// Slot của extended partition (nếu có).
    pub ext_slot: Option<usize>,
    /// Sắp theo LBA.
    pub logicals: Vec<Logical>,
    /// Giữ extended kéo dài ít nhất tới LBA này (vùng trống cuối extended). None = ôm sát logical cuối.
    pub keep_end: Option<u64>,
}

/// Một sector của MBR/EBR cần ghi. Lưu được trong journal (dữ liệu dạng hex).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectorWrite {
    pub lba: u64,
    #[serde(with = "hex")]
    pub data: Vec<u8>,
}

pub(crate) mod hex_opt {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    struct Hex(#[serde(with = "super::hex")] Vec<u8>);

    pub fn serialize<S: Serializer>(data: &Option<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
        data.clone().map(Hex).serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<u8>>, D::Error> {
        Ok(Option::<Hex>::deserialize(d)?.map(|h| h.0))
    }
}

mod hex {
    use serde::{de::Error, Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(data: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&data.iter().map(|b| format!("{b:02x}")).collect::<String>())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        if s.len() % 2 != 0 || !s.is_ascii() {
            return Err(D::Error::custom("chuỗi hex không hợp lệ"));
        }
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(D::Error::custom)).collect()
    }
}

fn u32le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

fn entry(b: &[u8], i: usize) -> (u8, u8, u32, u32) {
    let o = TABLE + i * 16;
    (b[o], b[o + 4], u32le(b, o + 8), u32le(b, o + 12))
}

fn put_entry(b: &mut [u8], i: usize, status: u8, ptype: u8, lba: u64, sectors: u64) -> Result<()> {
    let lba = u32::try_from(lba).map_err(|_| Error::Invalid("vượt giới hạn 32-bit LBA của MBR".into()))?;
    let n = u32::try_from(sectors).map_err(|_| Error::Invalid("partition vượt giới hạn MBR".into()))?;
    let o = TABLE + i * 16;
    b[o] = status;
    b[o + 1..o + 4].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
    b[o + 4] = ptype;
    b[o + 5..o + 8].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
    b[o + 8..o + 12].copy_from_slice(&lba.to_le_bytes());
    b[o + 12..o + 16].copy_from_slice(&n.to_le_bytes());
    Ok(())
}

pub fn read_model(dev: &dyn BlockDevice) -> Result<MbrModel> {
    let sector0 = read_sectors(dev, 0, 1)?;
    if sector0[510] != 0x55 || sector0[511] != 0xAA {
        return Err(Error::BadTable("không có chữ ký 0x55AA ở sector 0".into()));
    }
    let mut primaries = [None; 4];
    let mut ext_slot = None;
    for (i, slot) in primaries.iter_mut().enumerate() {
        let (status, ptype, lba, sectors) = entry(&sector0, i);
        if ptype == 0xEE {
            return invalid("disk GPT, không có partition logical");
        }
        if ptype != 0 && sectors != 0 {
            *slot = Some(MbrSlot { status, ptype, lba: lba as u64, sectors: sectors as u64 });
            if is_container(ptype) {
                if ext_slot.is_some() {
                    return Err(Error::BadTable("có nhiều hơn một extended partition".into()));
                }
                ext_slot = Some(i);
            }
        }
    }
    let logicals = match ext_slot.and_then(|i| primaries[i]) {
        Some(ext) => walk(dev, ext.lba, ext.end())?,
        None => Vec::new(),
    };
    Ok(MbrModel { sector0, primaries, ext_slot, logicals, keep_end: None })
}

fn walk(dev: &dyn BlockDevice, ext_start: u64, ext_end: u64) -> Result<Vec<Logical>> {
    let mut out = Vec::new();
    let mut ebr = ext_start;
    for _ in 0..256 {
        let sec = read_sectors(dev, ebr, 1)?;
        if sec[510] != 0x55 || sec[511] != 0xAA {
            // extended rỗng mới tạo có thể chưa có EBR hợp lệ
            if out.is_empty() && ebr == ext_start {
                return Ok(out);
            }
            return Err(Error::BadTable(format!("EBR tại LBA {ebr} thiếu chữ ký 0x55AA")));
        }
        let (status, ptype, rel, sectors) = entry(&sec, 0);
        if ptype != 0 && sectors != 0 {
            out.push(Logical { ebr, status, ptype, lba: ebr + rel as u64, sectors: sectors as u64 });
        }
        let (_, next_type, next_rel, _) = entry(&sec, 1);
        if next_type == 0 || next_rel == 0 {
            break;
        }
        ebr = ext_start + next_rel as u64;
        if ebr >= ext_end {
            return Err(Error::BadTable("liên kết EBR trỏ ra ngoài extended".into()));
        }
    }
    out.sort_by_key(|l| l.lba);
    Ok(out)
}

/// Ghi lại MBR + chuỗi EBR theo model. Extended tự co/giãn theo các logical; không còn logical → bỏ extended.
pub fn write_model(dev: &dyn BlockDevice, m: &MbrModel) -> Result<()> {
    apply(dev, &render(dev.sector_size() as usize, m)?)?;
    dev.refresh_os_view()
}

/// Ghi các sector đã dựng. Phần tử cuối luôn là sector 0. Chạy lại bao nhiêu lần cũng cho cùng kết quả.
pub fn apply(dev: &dyn BlockDevice, writes: &[SectorWrite]) -> Result<()> {
    let ss = dev.sector_size() as u64;
    for w in writes {
        if w.lba == 0 {
            dev.flush()?;
        }
        dev.write_at(w.lba * ss, &w.data)?;
    }
    dev.flush()
}

/// Kiểm tra model và dựng các sector cần ghi: EBR cuối → đầu, rồi sector 0. Không ghi gì xuống disk.
pub fn render(ss: usize, m: &MbrModel) -> Result<Vec<SectorWrite>> {
    let mut out = Vec::new();
    let mut logs = m.logicals.clone();
    logs.sort_by_key(|l| l.lba);
    let mut prim = m.primaries;

    match (logs.first(), logs.last()) {
        (Some(first), Some(last)) => {
            let ext_start = first.ebr;
            let ext_end = last.end().max(m.keep_end.unwrap_or(0));
            for (i, l) in logs.iter().enumerate() {
                if l.ebr >= l.lba {
                    return invalid("EBR phải nằm trước partition logical của nó");
                }
                if i > 0 && l.ebr < logs[i - 1].end() {
                    return invalid("EBR chồng lên partition logical trước nó");
                }
            }
            let slot = match m.ext_slot {
                Some(s) => s,
                None => (0..4).find(|&i| prim[i].is_none()).ok_or_else(|| Error::Invalid("hết entry primary cho extended".into()))?,
            };
            let ptype = m.ext_slot.and_then(|s| prim[s]).map(|e| e.ptype).filter(|&t| is_container(t)).unwrap_or(0x0F);
            prim[slot] = Some(MbrSlot { status: 0, ptype, lba: ext_start, sectors: ext_end - ext_start });

            // extended không được chồng primary khác
            for (i, p) in prim.iter().enumerate() {
                if let Some(p) = p {
                    if i != slot && p.lba < ext_end && ext_start < p.end() {
                        return invalid(format!("extended chồng lên partition primary slot {i}"));
                    }
                }
            }

            for (i, l) in logs.iter().enumerate().rev() {
                let mut sec = vec![0u8; ss];
                put_entry(&mut sec, 0, l.status, l.ptype, l.lba - l.ebr, l.sectors)?;
                if let Some(next) = logs.get(i + 1) {
                    put_entry(&mut sec, 1, 0, 0x05, next.ebr - ext_start, next.end() - next.ebr)?;
                }
                sec[510] = 0x55;
                sec[511] = 0xAA;
                out.push(SectorWrite { lba: l.ebr, data: sec });
            }
        }
        _ => {
            if let Some(s) = m.ext_slot {
                if prim[s].is_some_and(|e| is_container(e.ptype)) {
                    prim[s] = None;
                }
            }
        }
    }

    // các primary không chồng nhau
    let used: Vec<MbrSlot> = prim.iter().flatten().copied().collect();
    for (i, a) in used.iter().enumerate() {
        for b in &used[i + 1..] {
            if a.lba < b.end() && b.lba < a.end() {
                return invalid("các entry primary chồng lên nhau");
            }
        }
    }

    let mut s0 = m.sector0.clone();
    s0[TABLE..510].fill(0);
    for (i, p) in prim.iter().enumerate() {
        if let Some(p) = p {
            put_entry(&mut s0, i, p.status, p.ptype, p.lba, p.sectors)?;
        }
    }
    s0[510] = 0x55;
    s0[511] = 0xAA;
    out.push(SectorWrite { lba: 0, data: s0 });
    Ok(out)
}

/// Các sector bảng phân vùng cho việc di chuyển một logical, tính trước khi copy và lưu trong journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogicalMove {
    /// CRC sector 0 lúc lập kế hoạch: nhận ra bảng đã bị công cụ khác sửa trước khi resume.
    pub original_crc: u32,
    /// Ghi TRƯỚC khi copy: đưa EBR ra khỏi vùng sắp bị ghi đè (rỗng nếu EBR không bị đè).
    pub pre: Vec<SectorWrite>,
    /// Ghi SAU khi copy: partition ở vị trí mới.
    pub post: Vec<SectorWrite>,
}

impl LogicalMove {
    /// Sector 0 hiện tại phải là một trong ba trạng thái mà thao tác này có thể để lại.
    pub fn check_table(&self, dev: &dyn BlockDevice) -> Result<()> {
        let now = crc32fast::hash(&read_sectors(dev, 0, 1)?);
        let known = |w: &[SectorWrite]| w.last().is_some_and(|w| crc32fast::hash(&w.data) == now);
        if now == self.original_crc || known(&self.pre) || known(&self.post) {
            return Ok(());
        }
        invalid("bảng phân vùng đã bị thay đổi sau khi thao tác bị ngắt, dừng để kiểm tra tay")
    }
}

/// Chỗ đặt EBR cho logical bắt đầu ở `lba`: giữ khoảng cách cũ (tối đa 1 MiB), không đủ chỗ thì sát ngay trước.
/// `prev_end` = LBA đầu tiên còn trống phía trước.
pub fn place_ebr(lba: u64, old_gap: u64, prev_end: u64, ss: u64) -> Result<u64> {
    let mib = (MIB / ss).max(1);
    [old_gap.min(mib), 1]
        .into_iter()
        .find(|&gap| gap > 0 && lba >= prev_end + gap)
        .map(|gap| lba - gap)
        .ok_or_else(|| Error::Invalid("cần ít nhất 1 sector trống ngay trước vị trí mới để đặt EBR".into()))
}

/// Dựng bảng với vùng trống cuối extended được giữ lại nếu có thể.
fn render_keeping(ss: usize, m: &mut MbrModel, ext_end: u64) -> Result<Vec<SectorWrite>> {
    m.keep_end = Some(ext_end);
    render(ss, m).or_else(|_| {
        m.keep_end = None;
        render(ss, m)
    })
}

/// Kiểm tra và tính các sector MBR/EBR để dời logical ở `slot` tới `new_lba`.
/// Extended tự nới ra (hoặc co đầu vào) theo logical, nhưng không được đè lên partition primary.
pub fn plan_move(dev: &dyn BlockDevice, slot: u32, new_lba: u64) -> Result<LogicalMove> {
    let ss = dev.sector_size() as usize;
    let m = read_model(dev)?;
    let idx = (slot as usize)
        .checked_sub(4)
        .filter(|&i| i < m.logicals.len())
        .ok_or_else(|| Error::Invalid(format!("không có partition logical ở slot {slot}")))?;
    let cur = m.logicals[idx];
    let ext = m.ext_slot.and_then(|s| m.primaries[s]).ok_or_else(|| Error::BadTable("mất extended".into()))?;
    let new_end = new_lba + cur.sectors;

    // (đầu, cuối, EBR) của mọi partition khác
    let mut prev_end = 1u64;
    let others = m.logicals.iter().enumerate().filter(|(i, _)| *i != idx).map(|(_, l)| (l.lba, l.end(), Some(l.ebr)));
    let primaries = m.primaries.iter().enumerate().filter(|(i, _)| Some(*i) != m.ext_slot);
    for (lba, end, ebr) in others.chain(primaries.filter_map(|(_, p)| p.map(|p| (p.lba, p.end(), None)))) {
        if new_lba < end && lba < new_end {
            return invalid("vị trí mới chồng lên partition khác");
        }
        if ebr.is_some_and(|e| e >= new_lba && e < new_end) {
            return invalid("vị trí mới đè lên EBR của partition logical phía sau (chừa 1 MiB trước partition đó)");
        }
        if end <= new_lba {
            prev_end = prev_end.max(end);
        }
    }
    let ebr = place_ebr(new_lba, cur.lba - cur.ebr, prev_end, ss as u64)?;

    let with = |ebr: u64, lba: u64| {
        let mut n = m.clone();
        n.logicals[idx] = Logical { ebr, lba, ..cur };
        n.logicals.sort_by_key(|l| l.lba);
        render_keeping(ss, &mut n, ext.end())
    };
    let post = with(ebr, new_lba)?;
    // Copy sẽ đè lên chính EBR của partition này → chuyển EBR tới chỗ mới trước
    let pre = if cur.ebr >= new_lba && cur.ebr < new_end { with(ebr, cur.lba)? } else { Vec::new() };
    Ok(LogicalMove { original_crc: crc32fast::hash(&m.sector0), pre, post })
}

/// Đổi độ dài logical ở `slot` (giữ điểm bắt đầu). Extended nới theo nếu cần. Caller validate chồng lấn.
pub fn set_logical_sectors(dev: &dyn BlockDevice, slot: u32, sectors: u64) -> Result<()> {
    let mut m = read_model(dev)?;
    let ext_end = m.ext_slot.and_then(|s| m.primaries[s]).map_or(0, |e| e.end());
    let l = (slot as usize)
        .checked_sub(4)
        .and_then(|i| m.logicals.get_mut(i))
        .ok_or_else(|| Error::Invalid(format!("không có partition logical ở slot {slot}")))?;
    l.sectors = sectors;
    apply(dev, &render_keeping(dev.sector_size() as usize, &mut m, ext_end)?)
}

fn sector_free(m: &MbrModel, lba: u64, skip_primary: Option<usize>) -> bool {
    lba >= 1
        && m.primaries.iter().enumerate().all(|(i, p)| {
            Some(i) == skip_primary || Some(i) == m.ext_slot || p.is_none_or(|p| lba < p.lba || lba >= p.end())
        })
        && m.logicals.iter().all(|l| lba != l.ebr && (lba < l.lba || lba >= l.end()))
}

/// Đổi partition primary ở `slot` thành logical (không di chuyển dữ liệu).
/// Điều kiện: có ít nhất 1 sector trống ngay trước partition (cho EBR) và partition nằm liền kề
/// vùng extended hiện có (không có primary nào xen giữa).
pub fn to_logical(dev: &dyn BlockDevice, slot: u32) -> Result<()> {
    let mut m = read_model(dev)?;
    let s = slot as usize;
    let p = m.primaries.get(s).copied().flatten().ok_or_else(|| Error::Invalid(format!("không có primary ở slot {slot}")))?;
    if is_container(p.ptype) {
        return invalid("đây là extended partition");
    }
    if p.status == 0x80 {
        return invalid("partition đang Active (khởi động) — bỏ Active trước");
    }

    if let (Some(first), Some(last)) = (m.logicals.first().copied(), m.logicals.last().copied()) {
        let (es, ee) = (first.ebr, last.end());
        let others: Vec<MbrSlot> = m
            .primaries
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != s && Some(*i) != m.ext_slot)
            .filter_map(|(_, p)| *p)
            .collect();
        let between = |a: u64, b: u64| others.iter().any(|o| o.lba < b && a < o.end());
        if p.end() <= es {
            if between(p.end(), es) {
                return invalid("có partition primary nằm giữa partition này và vùng extended");
            }
        } else if p.lba >= ee {
            if between(ee, p.lba) {
                return invalid("có partition primary nằm giữa vùng extended và partition này");
            }
        } else {
            return invalid("partition nằm trong vùng extended");
        }
    }

    let ebr = p.lba - 1;
    if !sector_free(&m, ebr, Some(s)) {
        return invalid("không còn sector trống ngay trước partition để đặt EBR");
    }

    m.primaries[s] = None;
    m.logicals.push(Logical { ebr, status: 0, ptype: p.ptype, lba: p.lba, sectors: p.sectors });
    m.logicals.sort_by_key(|l| l.lba);
    if m.ext_slot.is_none() {
        m.ext_slot = Some(s);
    }
    write_model(dev, &m)
}

/// Đổi partition logical (slot >= 4) thành primary. Chỉ được với logical đầu hoặc cuối chuỗi
/// (vùng extended co lại, không bị tách đôi) và còn entry primary trống.
pub fn to_primary(dev: &dyn BlockDevice, slot: u32) -> Result<()> {
    let mut m = read_model(dev)?;
    let idx = (slot as usize).checked_sub(4).filter(|&i| i < m.logicals.len())
        .ok_or_else(|| Error::Invalid(format!("không có partition logical ở slot {slot}")))?;
    if idx != 0 && idx != m.logicals.len() - 1 {
        return invalid("chỉ đổi được partition logical đầu hoặc cuối vùng extended");
    }
    let l = m.logicals.remove(idx);

    let target = if m.logicals.is_empty() {
        // extended biến mất → dùng luôn entry của nó
        let s = m.ext_slot.take().ok_or_else(|| Error::BadTable("mất extended".into()))?;
        m.primaries[s] = None;
        s
    } else {
        (0..4)
            .find(|&i| m.primaries[i].is_none())
            .ok_or_else(|| Error::Invalid("MBR đã đủ 4 entry primary (gồm extended)".into()))?
    };
    m.primaries[target] = Some(MbrSlot { status: 0, ptype: l.ptype, lba: l.lba, sectors: l.sectors });
    write_model(dev, &m)
}
