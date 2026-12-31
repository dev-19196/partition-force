//! Test mất điện: mọi thao tác ghi thô bị cắt ở từng lần ghi (kể cả ghi dở một phần), rồi resume và kiểm tra lại
//! toàn bộ nội dung. Bộ đọc FAT32/exFAT ở đây được viết độc lập với code chính.

use crate::device::BlockDevice;
use crate::error::Result;
use crate::table::{self, testutil, MIB};
use crate::{cloner, ebr, fatresize, mover, pending};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use tempfile::TempDir;

const SS: u64 = 512;

/// Disk trong RAM. `left` = số lần ghi còn được phép; hết thì lần ghi đó chỉ xuống được một nửa rồi "mất điện".
struct Mem {
    data: RefCell<Vec<u8>>,
    left: Cell<u64>,
    writes: Cell<u64>,
}

impl Mem {
    fn new(size: u64) -> Self {
        Self::from(vec![0; size as usize])
    }
    fn from(data: Vec<u8>) -> Self {
        Self { data: RefCell::new(data), left: Cell::new(u64::MAX), writes: Cell::new(0) }
    }
    fn cut(data: &[u8], after: u64) -> Self {
        let m = Self::from(data.to_vec());
        m.left.set(after);
        m
    }
    fn bytes(&self) -> Vec<u8> {
        self.data.borrow().clone()
    }
}

impl BlockDevice for Mem {
    fn sector_size(&self) -> u32 {
        SS as u32
    }
    fn size(&self) -> u64 {
        self.data.borrow().len() as u64
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        crate::device::check_io(self, offset, buf.len())?;
        if self.left.get() == 0 {
            return Err(std::io::Error::other("mất điện").into());
        }
        buf.copy_from_slice(&self.data.borrow()[offset as usize..offset as usize + buf.len()]);
        Ok(())
    }
    fn write_at(&self, offset: u64, buf: &[u8]) -> Result<()> {
        crate::device::check_io(self, offset, buf.len())?;
        let left = self.left.get();
        if left == 0 {
            return Err(std::io::Error::other("mất điện").into());
        }
        self.left.set(left - 1);
        self.writes.set(self.writes.get() + 1);
        // sector là đơn vị atomic: lần ghi cuối chỉ xuống được nửa đầu số sector
        let n = if left == 1 { buf.len() / SS as usize / 2 * SS as usize } else { buf.len() };
        self.data.borrow_mut()[offset as usize..offset as usize + n].copy_from_slice(&buf[..n]);
        if left == 1 {
            return Err(std::io::Error::other("mất điện").into());
        }
        Ok(())
    }
    fn flush(&self) -> Result<()> {
        if self.left.get() == 0 {
            return Err(std::io::Error::other("mất điện").into());
        }
        Ok(())
    }
}

/// Chạy `op` bị cắt ở nhiều điểm; sau mỗi lần: còn journal → resume (lại bị cắt một lần nữa) rồi `after`;
/// không có journal → `before` (chưa có gì thay đổi).
fn crash_everywhere(
    image: &[u8],
    max_points: u64,
    op: &dyn Fn(&Mem, &Path) -> Result<()>,
    before: &dyn Fn(&Mem),
    after: &dyn Fn(&Mem),
) {
    let dir = TempDir::new().unwrap();
    let j = dir.path().join("op.json");
    let full = Mem::from(image.to_vec());
    op(&full, &j).unwrap();
    after(&full);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "xong rồi mà còn file journal/stage/redo");
    let total = full.writes.get();
    let step = total.div_ceil(max_points).max(1);
    let points = (1..=total).filter(|i| i % step == 0 || *i <= 3 || *i + 12 > total);

    let (mut resumed, mut untouched) = (0, 0);
    for cut in points {
        let dev = Mem::cut(image, cut);
        assert!(op(&dev, &j).is_err(), "cắt ở lần ghi {cut}/{total} phải lỗi");
        let mut state = dev.bytes();
        if j.exists() {
            // mất điện lần nữa ngay trong lúc resume
            let again = Mem::cut(&state, 1 + cut % 5);
            let r = pending::resume(&again, &j, &mut |_, _| true);
            state = again.bytes();
            let dev = Mem::from(state);
            if r.is_err() {
                assert!(j.exists(), "resume lỗi phải giữ journal");
                pending::resume(&dev, &j, &mut |_, _| true).unwrap_or_else(|e| panic!("resume sau khi cắt ở {cut}/{total}: {e}"));
            }
            after(&dev);
            resumed += 1;
        } else {
            before(&Mem::from(state));
            untouched += 1;
        }
        for f in std::fs::read_dir(dir.path()).unwrap() {
            std::fs::remove_file(f.unwrap().path()).unwrap();
        }
    }
    assert!(resumed > 0, "không có điểm cắt nào rơi vào giai đoạn cần resume");
    println!("{total} lần ghi: {resumed} điểm resume, {untouched} điểm chưa cam kết");
}

/// Ngắt ở mọi lần ghi: file system dở dang không bao giờ được mount được (`usable` = boot sector còn hợp lệ ở vị trí
/// mà bảng phân vùng đang trỏ tới). Hợp lệ chỉ khi nội dung còn nguyên hoặc đã xong hẳn.
fn never_mountable_midway(image: &[u8], op: &dyn Fn(&Mem, &Path) -> Result<()>, intact: &dyn Fn(&Mem) -> bool) {
    let dir = TempDir::new().unwrap();
    let j = dir.path().join("op.json");
    let full = Mem::from(image.to_vec());
    op(&full, &j).unwrap();
    let total = full.writes.get();
    let mut blocked = 0;
    for cut in 1..=total {
        let dev = Mem::cut(image, cut);
        assert!(op(&dev, &j).is_err());
        let dev = Mem::from(dev.bytes());
        // vị trí partition theo bảng hiện tại; bảng GPT đang ghi dở thì Windows cũng dùng bản backup
        let _ = table::repair_gpt(&dev);
        let at = table::read_layout(&dev).unwrap().partitions[0].offset;
        let boot = rd(&dev, at, SS);
        if boot[510..512] == [0x55, 0xAA] {
            assert!(intact(&dev), "cắt ở {cut}/{total}: boot sector hợp lệ nhưng dữ liệu dở dang");
        } else {
            blocked += 1;
        }
        for f in std::fs::read_dir(dir.path()).unwrap() {
            std::fs::remove_file(f.unwrap().path()).unwrap();
        }
    }
    assert!(blocked > 0);
}

#[test]
fn dang_do_thi_khong_mount_duoc() {
    let mut rng = Rng(31);
    let dev = make_exfat(&ExSpec { disk: 8 * MIB, len: 4 * MIB, spc_shift: 2, slack: 4 }, &mut || 2 + rng.next(1900) as u32);
    let tree = read_exfat(&dev, MIB).0;
    let ok = |d: &Mem| {
        let at = table::read_layout(d).unwrap().partitions[0].offset;
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| read_exfat(d, at).0 == tree)).unwrap_or(false)
    };
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {})); // bộ đọc panic khi file system hỏng: ở đây chỉ là câu trả lời "không"
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        never_mountable_midway(&dev.bytes(), &resize_op(2 * MIB), &ok);
        never_mountable_midway(&dev.bytes(), &resize_op(6 * MIB), &ok);
        for to in [2, 4] {
            never_mountable_midway(&dev.bytes(), &move_logical(0, to), &ok);
        }
    }));
    std::panic::set_hook(hook);
    if let Err(e) = r {
        panic!("{:?}", e.downcast_ref::<String>());
    }
}

struct Rng(u64);
impl Rng {
    fn next(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next(256) as u8).collect()
    }
}

fn w16(b: &mut [u8], o: usize, v: u16) {
    b[o..o + 2].copy_from_slice(&v.to_le_bytes());
}
fn w32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}
fn w64(b: &mut [u8], o: usize, v: u64) {
    b[o..o + 8].copy_from_slice(&v.to_le_bytes());
}
fn r16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes(b[o..o + 2].try_into().unwrap())
}
fn r32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn r64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}
fn rd(dev: &dyn BlockDevice, at: u64, len: u64) -> Vec<u8> {
    let mut b = vec![0; len as usize];
    dev.read_at(at, &mut b).unwrap();
    b
}

/// Nội dung cây thư mục: đường dẫn → dữ liệu file; thư mục có dữ liệu None.
type Tree = BTreeMap<String, Option<Vec<u8>>>;

enum Node {
    File(Vec<u8>),
    Dir(Vec<(String, Node)>),
}

/// Cây mẫu: thư mục lồng nhau, file rỗng, file lẻ cluster, thư mục nhiều cluster.
fn sample(rng: &mut Rng, cb: usize) -> Vec<(String, Node)> {
    let mut many = Vec::new();
    for i in 0..60 {
        let n = rng.next(3 * cb as u64) as usize;
        many.push((format!("M{i:03}"), Node::File(rng.bytes(n))));
    }
    vec![
        ("EMPTY".into(), Node::File(vec![])),
        ("BIG".into(), Node::File(rng.bytes(40 * cb + 17))),
        ("MANY".into(), Node::Dir(many)),
        ("SUB".into(), Node::Dir(vec![
            ("DEEP".into(), Node::Dir(vec![
                ("LEAF".into(), Node::File(rng.bytes(5 * cb))),
                ("NONE".into(), Node::Dir(vec![])),
            ])),
            ("ONE".into(), Node::File(rng.bytes(1))),
        ])),
    ]
}

/// Cấp phát cluster: `pick(n)` chọn vị trí ưu tiên, dò tiếp tới khi gặp cluster trống.
struct Alloc<'a> {
    used: Vec<bool>,
    pick: &'a mut dyn FnMut() -> u32,
}

impl Alloc<'_> {
    fn one(&mut self) -> u32 {
        let n = self.used.len() as u32;
        let mut c = (self.pick)().clamp(2, n - 1);
        while self.used[c as usize] {
            c = if c + 1 < n { c + 1 } else { 2 };
        }
        self.used[c as usize] = true;
        c
    }
    fn many(&mut self, k: usize) -> Vec<u32> {
        (0..k).map(|_| self.one()).collect()
    }
    /// Dãy liền nhau.
    fn run(&mut self, k: usize) -> Vec<u32> {
        let n = self.used.len();
        let mut s = ((self.pick)() as usize).clamp(2, n - k);
        while (s..s + k).any(|c| self.used[c]) {
            s = if s + 1 + k <= n { s + 1 } else { 2 };
        }
        (s..s + k).for_each(|c| self.used[c] = true);
        (s as u32..(s + k) as u32).collect()
    }
}

// ================= FAT32 =================

struct Fat32Spec {
    disk: u64,
    len: u64,
    spc: u64,
    rsvd: u64,
}

fn data_sector(rsvd: u64, fatsz: u64) -> u64 {
    rsvd + 2 * fatsz
}

fn make_fat32(s: &Fat32Spec, pick: &mut dyn FnMut() -> u32) -> Mem {
    let dev = Mem::new(s.disk);
    let base = MIB;
    testutil::create_mbr(&dev, &[((base / SS) as u32, (s.len / SS) as u32)]);
    // bảng FAT vừa khít: không còn chỗ cho cluster mới
    let tot = s.len / SS;
    let fatsz = (1..).find(|&f| f * SS / 4 >= (tot - data_sector(s.rsvd, f)) / s.spc + 2).unwrap();
    let data = data_sector(s.rsvd, fatsz);
    let n = (tot - data) / s.spc;
    let cb = (s.spc * SS) as usize;

    let mut fat = vec![0u32; (fatsz * SS / 4) as usize];
    fat[0] = 0x0FFF_FFF8;
    fat[1] = 0x0FFF_FFFF;
    let mut al = Alloc { used: vec![false; n as usize + 2], pick };
    let mut rng = Rng(7);

    struct Ctx<'a, 'b> {
        dev: &'a Mem,
        fat: &'a mut Vec<u32>,
        al: &'a mut Alloc<'b>,
        base: u64,
        data: u64,
        spc: u64,
        cb: usize,
    }
    impl Ctx<'_, '_> {
        fn store(&mut self, clusters: &[u32], bytes: &[u8]) {
            for (i, &c) in clusters.iter().enumerate() {
                let mut block = vec![0xEE; self.cb]; // rác ở phần thừa cluster cuối
                let part = &bytes[(i * self.cb).min(bytes.len())..((i + 1) * self.cb).min(bytes.len())];
                block[..part.len()].copy_from_slice(part);
                self.dev.write_at(self.base + (self.data + (c as u64 - 2) * self.spc) * SS, &block).unwrap();
                self.fat[c as usize] = clusters.get(i + 1).copied().unwrap_or(0x0FFF_FFFF);
            }
        }
        /// Trả cluster đầu. `parent`: 0 nếu cha là gốc.
        fn dir(&mut self, items: &[(String, Node)], parent: Option<u32>) -> u32 {
            let count = 3 + items.len() * 3 + 1;
            let clusters = self.al.many((count * 32).div_ceil(self.cb));
            let me = clusters[0];
            let mut out = Vec::new();
            let entry = |name: &str, attr: u8, c: u32, size: u32| {
                let mut e = [0u8; 32];
                e[..11].copy_from_slice(format!("{name:<11}").as_bytes());
                e[11] = attr;
                w16(&mut e, 20, (c >> 16) as u16);
                w16(&mut e, 26, c as u16);
                w32(&mut e, 28, size);
                e
            };
            match parent {
                Some(p) => {
                    out.extend(entry(".", 0x10, me, 0));
                    out.extend(entry("..", 0x10, p, 0));
                }
                None => out.extend(entry("NHAN", 0x08, 0, 0)),
            }
            for (name, node) in items {
                // mục đã xóa với cluster rác: không được đụng tới
                let mut dead = entry(name, 0x20, 0x00AB_CDEF, 5);
                dead[0] = 0xE5;
                out.extend(dead);
                // tên dài: byte 20..28 là ký tự, không phải số cluster
                let mut lfn = [0x41u8; 32];
                lfn[11] = 0x0F;
                w16(&mut lfn, 26, 0);
                out.extend(lfn);
                match node {
                    Node::File(d) => {
                        let c = self.al.many(d.len().div_ceil(self.cb));
                        self.store(&c, d);
                        out.extend(entry(name, 0x20, c.first().copied().unwrap_or(0), d.len() as u32));
                    }
                    Node::Dir(sub) => {
                        let c = self.dir(sub, Some(if parent.is_none() { 0 } else { me }));
                        out.extend(entry(name, 0x10, c, 0));
                    }
                }
            }
            out.resize(clusters.len() * self.cb, 0);
            self.store(&clusters, &out);
            me
        }
    }
    let tree = sample(&mut rng, cb);
    let root = Ctx { dev: &dev, fat: &mut fat, al: &mut al, base, data, spc: s.spc, cb }.dir(&tree, None);

    let raw: Vec<u8> = fat.iter().flat_map(|v| v.to_le_bytes()).collect();
    for i in 0..2 {
        dev.write_at(base + (s.rsvd + i * fatsz) * SS, &raw).unwrap();
    }
    let mut b = vec![0u8; SS as usize];
    w16(&mut b, 11, SS as u16);
    b[13] = s.spc as u8;
    w16(&mut b, 14, s.rsvd as u16);
    b[16] = 2;
    w32(&mut b, 32, tot as u32);
    w32(&mut b, 36, fatsz as u32);
    w32(&mut b, 44, root);
    w16(&mut b, 48, 1);
    w16(&mut b, 50, 6);
    b[82..90].copy_from_slice(b"FAT32   ");
    w16(&mut b, 510, 0xAA55);
    let mut i = vec![0u8; SS as usize];
    w32(&mut i, 0, 0x4161_5252);
    w32(&mut i, 484, 0x6141_7272);
    w32(&mut i, 488, fat[2..n as usize + 2].iter().filter(|&&v| v == 0).count() as u32);
    w32(&mut i, 508, 0xAA55_0000);
    for (sector, data) in [(0, &b), (1, &i), (6, &b), (7, &i)] {
        dev.write_at(base + sector * SS, data).unwrap();
    }
    dev
}

/// fsck + đọc toàn bộ cây.
fn read_fat32(dev: &dyn BlockDevice) -> (Tree, u64) {
    let p = table::read_layout(dev).unwrap().partitions[0].clone();
    let base = p.offset;
    let b = rd(dev, base, SS);
    assert_eq!(b, rd(dev, base + 6 * SS, SS), "boot sector backup khác bản chính");
    let (spc, rsvd, fatsz, tot) = (b[13] as u64, r16(&b, 14) as u64, r32(&b, 36) as u64, r32(&b, 32) as u64);
    assert!(tot * SS <= p.length, "file system lớn hơn partition");
    assert!(rsvd >= 9);
    let data = data_sector(rsvd, fatsz);
    let n = (tot - data) / spc;
    assert!(n >= 65_525 && fatsz * SS / 4 >= n + 2);
    let f0 = rd(dev, base + rsvd * SS, fatsz * SS);
    assert_eq!(f0, rd(dev, base + (rsvd + fatsz) * SS, fatsz * SS), "hai bản FAT khác nhau");
    let val = |c: u32| r32(&f0, c as usize * 4) & 0x0FFF_FFFF;
    let mut seen = HashSet::new();
    let mut chain = |first: u32| {
        let mut out = Vec::new();
        let mut c = first;
        loop {
            assert!((2..n as u32 + 2).contains(&c), "cluster {c} ngoài vùng");
            assert!(seen.insert(c), "cluster {c} dùng hai lần");
            out.extend(rd(dev, base + (data + (c as u64 - 2) * spc) * SS, spc * SS));
            match val(c) {
                v if v >= 0x0FFF_FFF8 => return out,
                v => c = v,
            }
        }
    };
    let mut tree = Tree::new();
    let mut stack = vec![(String::new(), r32(&b, 44), 0u32)];
    while let Some((path, first, parent)) = stack.pop() {
        let root = path.is_empty();
        for e in chain(first).chunks_exact(32) {
            if e[0] == 0 {
                break;
            }
            if e[0] == 0xE5 {
                assert_eq!((r16(e, 20), r16(e, 26)), (0x00AB, 0xCDEF), "mục đã xóa bị sửa");
                continue;
            }
            if e[11] == 0x0F {
                assert_eq!(e[20], 0x41, "mục tên dài bị sửa");
                continue;
            }
            if e[11] == 0x08 {
                continue;
            }
            let c = (r16(e, 20) as u32) << 16 | r16(e, 26) as u32;
            let name = String::from_utf8(e[..11].to_vec()).unwrap().trim().to_string();
            match name.as_str() {
                "." => assert_eq!(c, first, "'.' của {path}"),
                ".." => assert_eq!(c, parent, "'..' của {path}"),
                _ if e[11] == 0x10 => {
                    tree.insert(format!("{path}/{name}"), None);
                    stack.push((format!("{path}/{name}"), c, if root { 0 } else { first }));
                }
                _ => {
                    let size = r32(e, 28) as usize;
                    let mut d = if size == 0 { vec![] } else { chain(c) };
                    assert_eq!(d.len(), size.div_ceil((spc * SS) as usize) * (spc * SS) as usize, "độ dài chuỗi {name}");
                    d.truncate(size);
                    tree.insert(format!("{path}/{name}"), Some(d));
                }
            }
        }
    }
    let used = (2..n as u32 + 2).filter(|&c| val(c) != 0).count();
    assert_eq!(used, seen.len(), "có cluster thất lạc");
    for s in [1, 7] {
        assert_eq!(r32(&rd(dev, base + s * SS, SS), 488) as u64, n - used as u64, "FSInfo");
    }
    (tree, p.length)
}

fn resize_op(len: u64) -> impl Fn(&Mem, &Path) -> Result<()> {
    move |d, j| fatresize::resize_journaled(d, "mem", MIB, len, j, &mut |_, _| true).map(|_| ())
}

fn check_fat32(spec: Fat32Spec, new_len: u64, tail: bool, points: u64) {
    let clusters = (spec.len / SS / spec.spc) as u32;
    let mut rng = Rng(42);
    // rải khắp ổ; `tail` = dồn nhiều vào phần cuối
    let mut pick = || if tail && rng.next(3) > 0 { clusters - 1 - rng.next(3000) as u32 } else { 2 + rng.next(clusters as u64) as u32 };
    let dev = make_fat32(&spec, &mut pick);
    let (tree, len) = read_fat32(&dev);
    assert_eq!(len, spec.len);
    assert!(tree.len() > 60);
    let lim = fatresize::limits(&dev, MIB).unwrap();
    assert!(!lim.in_place(new_len), "ca này phải cần dời dữ liệu");
    assert!(lim.min <= new_len && new_len <= lim.max);

    crash_everywhere(
        &dev.bytes(),
        points,
        &resize_op(new_len),
        &|d| assert!(read_fat32(d) == (tree.clone(), spec.len), "chưa cam kết thì phải y nguyên"),
        &|d| {
            let (t, l) = read_fat32(d);
            assert_eq!(l, new_len);
            assert!(t == tree, "nội dung file thay đổi");
        },
    );
}

#[test]
fn fat32_thu_nho_khi_duoi_co_file() {
    check_fat32(Fat32Spec { disk: 48 * MIB, len: 42 * MIB, spc: 1, rsvd: 32 }, 34 * MIB, true, 40);
}

#[test]
fn fat32_noi_bang_fat_phai_danh_so_lai() {
    // vùng dự trữ chỉ 32 sector → bảng FAT mới đè lên các cluster đầu
    check_fat32(Fat32Spec { disk: 48 * MIB, len: 34 * MIB, spc: 1, rsvd: 32 }, 46 * MIB, false, 40);
}

#[test]
fn fat32_noi_bang_fat_bang_vung_du_tru() {
    // vùng dự trữ rộng như Windows format → vùng dữ liệu đứng yên
    let spec = Fat32Spec { disk: 48 * MIB, len: 35 * MIB, spc: 1, rsvd: 2000 };
    check_fat32(spec, 46 * MIB, false, 30);
}

#[test]
fn fat32_noi_bang_fat_cluster_lon() {
    // số sector thêm vào bảng FAT không chia hết cho cluster → phải bù để vùng dữ liệu vẫn thẳng hàng
    for new in [180, 181, 190] {
        check_fat32(Fat32Spec { disk: 200 * MIB, len: 140 * MIB, spc: 4, rsvd: 33 }, new * MIB, false, 1);
    }
}

#[test]
fn fat32_tu_choi_khi_khong_nhat_quan() {
    let spec = || Fat32Spec { disk: 48 * MIB, len: 42 * MIB, spc: 1, rsvd: 32 };
    let make = || {
        let mut rng = Rng(5);
        make_fat32(&spec(), &mut || 80_000 - rng.next(2000) as u32)
    };
    let dir = TempDir::new().unwrap();
    let j = dir.path().join("j.json");
    let refuse = |dev: &Mem, what: &str| {
        let before = dev.bytes();
        let e = resize_op(34 * MIB)(dev, &j).unwrap_err().to_string();
        assert!(e.contains("chkdsk"), "{what}: {e}");
        assert!(dev.bytes() == before, "{what}: không được ghi gì");
        assert!(!j.exists());
    };
    let fat = |c: u64| MIB + 32 * SS + c * 4 / SS * SS;
    let poke = |dev: &Mem, copies: u64, c: u64, v: u32| {
        let fatsz = r32(&rd(dev, MIB, SS), 36) as u64;
        for i in 0..copies {
            let at = fat(c) + i * fatsz * SS;
            let mut s = rd(dev, at, SS);
            w32(&mut s, (c * 4 % SS) as usize, v);
            dev.write_at(at, &s).unwrap();
        }
    };
    let dev = make();
    poke(&dev, 2, 1, 0x07FF_FFFF);
    refuse(&dev, "volume chưa đóng sạch");
    let dev = make();
    poke(&dev, 1, 100, 0x0FFF_FFFF);
    refuse(&dev, "hai bản FAT lệch nhau");
    let dev = make();
    poke(&dev, 2, 100, 200);
    refuse(&dev, "trỏ tới cluster trống");
    let root = r32(&rd(&dev, MIB, SS), 44);
    let dev = make();
    poke(&dev, 2, 100, root);
    poke(&dev, 2, 101, root);
    refuse(&dev, "hai cluster cùng trỏ tới một chỗ");
}

#[test]
fn dung_truoc_cam_ket_khong_de_lai_gi() {
    let mut rng = Rng(9);
    let dev = make_fat32(&Fat32Spec { disk: 48 * MIB, len: 42 * MIB, spc: 1, rsvd: 32 }, &mut || 80_000 - rng.next(2000) as u32);
    let want = read_fat32(&dev);
    let dir = TempDir::new().unwrap();
    let j = dir.path().join("j.json");
    let mut calls = 0;
    let r = fatresize::resize_journaled(&dev, "mem", MIB, 34 * MIB, &j, &mut |_, _| {
        calls += 1;
        calls < 3
    });
    assert!(matches!(r, Err(crate::error::Error::Cancelled)));
    assert!(!j.exists());
    assert!(read_fat32(&dev) == want);
}

// ================= exFAT =================

struct ExSpec {
    disk: u64,
    len: u64,
    spc_shift: u8,
    /// Số sector giữa bảng FAT vừa khít và vùng dữ liệu.
    slack: u64,
}

fn set_sum(set: &[u8]) -> u16 {
    let mut s = 0u16;
    for (i, &b) in set.iter().enumerate() {
        if i != 2 && i != 3 {
            s = (if s & 1 != 0 { 0x8000u16 } else { 0 }).wrapping_add(s >> 1).wrapping_add(b as u16);
        }
    }
    s
}

fn make_exfat(s: &ExSpec, pick: &mut dyn FnMut() -> u32) -> Mem {
    let dev = Mem::new(s.disk);
    let base = MIB;
    testutil::create_mbr(&dev, &[((base / SS) as u32, (s.len / SS) as u32)]);
    let spc = 1u64 << s.spc_shift;
    let cb = (spc * SS) as usize;
    let vol = s.len / SS;
    let fat_off = 24u64;
    let fat_len = (1..).find(|&f| f * SS / 4 >= (vol - fat_off - f - s.slack) / spc + 2).unwrap();
    let heap = fat_off + fat_len + s.slack;
    let n = (vol - heap) / spc;

    let mut fat = vec![0x1234_5678u32; (fat_len * SS / 4) as usize]; // entry không dùng là rác, như spec cho phép
    fat[0] = 0xFFFF_FFF8;
    fat[1] = 0xFFFF_FFFF;
    let mut al = Alloc { used: vec![false; n as usize + 2], pick };
    let mut rng = Rng(11);

    struct Ctx<'a, 'b> {
        dev: &'a Mem,
        fat: &'a mut Vec<u32>,
        al: &'a mut Alloc<'b>,
        heap_at: u64,
        cb: usize,
        rng: Rng,
    }
    impl Ctx<'_, '_> {
        fn store(&mut self, clusters: &[u32], bytes: &[u8], chained: bool) {
            for (i, &c) in clusters.iter().enumerate() {
                let mut block = vec![0xEE; self.cb];
                let part = &bytes[(i * self.cb).min(bytes.len())..((i + 1) * self.cb).min(bytes.len())];
                block[..part.len()].copy_from_slice(part);
                self.dev.write_at(self.heap_at + (c as u64 - 2) * self.cb as u64, &block).unwrap();
                if chained {
                    self.fat[c as usize] = clusters.get(i + 1).copied().unwrap_or(0xFFFF_FFFF);
                }
            }
        }
        /// Cấp phát ngẫu nhiên liền mạch hoặc phân mảnh. Trả (clusters, NoFatChain).
        fn place(&mut self, bytes: usize) -> (Vec<u32>, bool) {
            let k = bytes.div_ceil(self.cb);
            if k > 0 && self.rng.next(2) == 0 { (self.al.run(k), true) } else { (self.al.many(k), false) }
        }
        fn items(&mut self, items: &[(String, Node)], out: &mut Vec<u8>) {
            for (name, node) in items {
                let (dir, bytes) = match node {
                    Node::File(d) => (false, d.clone()),
                    Node::Dir(sub) => {
                        let mut b = Vec::new();
                        self.items(sub, &mut b);
                        b.resize((b.len() + 32).div_ceil(self.cb) * self.cb, 0);
                        (true, b)
                    }
                };
                let (c, contiguous) = self.place(bytes.len());
                self.store(&c, &bytes, !contiguous);
                // mục đã xóa
                out.extend([0x05u8; 32]);
                let mut set = vec![0u8; 96];
                set[0] = 0x85;
                set[1] = 2;
                w16(&mut set, 4, if dir { 0x10 } else { 0x20 });
                set[32] = 0xC0;
                set[33] = if c.is_empty() { 0 } else if contiguous { 3 } else { 1 };
                set[35] = name.len() as u8;
                w64(&mut set, 40, bytes.len() as u64);
                w32(&mut set, 52, c.first().copied().unwrap_or(0));
                w64(&mut set, 56, bytes.len() as u64);
                set[64] = 0xC1;
                for (i, ch) in name.encode_utf16().enumerate() {
                    w16(&mut set, 66 + i * 2, ch);
                }
                let sum = set_sum(&set);
                w16(&mut set, 2, sum);
                out.extend(set);
            }
        }
    }
    let heap_at = base + heap * SS;
    let bm_len = n.div_ceil(8);
    let tree = sample(&mut rng, cb);
    let mut cx = Ctx { dev: &dev, fat: &mut fat, al: &mut al, heap_at, cb, rng };
    let bm = {
        // như Windows: bitmap ở đầu vùng dữ liệu
        let k = (bm_len as usize).div_ceil(cb);
        (2..2 + k).for_each(|c| cx.al.used[c] = true);
        (2..2 + k as u32).collect::<Vec<_>>()
    };
    let up: Vec<u8> = (0..3 * cb + 5).map(|i| i as u8).collect();
    let upc = cx.al.many(up.len().div_ceil(cb));
    cx.store(&upc, &up, true);
    let mut root = vec![0u8; 96];
    root[0] = 0x81;
    w32(&mut root, 20, bm[0]);
    w64(&mut root, 24, bm_len);
    root[32] = 0x82;
    w32(&mut root, 52, upc[0]);
    w64(&mut root, 56, up.len() as u64);
    root[64] = 0x83;
    cx.items(&tree, &mut root);
    root.resize((root.len() + 32).div_ceil(cb) * cb, 0);
    let rc = cx.al.many(root.len() / cb);
    cx.store(&rc, &root, true);
    let mut bits = vec![0u8; bm_len as usize];
    for c in 2..n as usize + 2 {
        if cx.al.used[c] {
            bits[(c - 2) / 8] |= 1 << ((c - 2) % 8);
        }
    }
    cx.store(&bm, &bits, true);

    let raw: Vec<u8> = fat.iter().flat_map(|v| v.to_le_bytes()).collect();
    dev.write_at(base + fat_off * SS, &raw).unwrap();
    let mut b = vec![0u8; 12 * SS as usize];
    b[3..11].copy_from_slice(b"EXFAT   ");
    w64(&mut b, 72, vol);
    w32(&mut b, 80, fat_off as u32);
    w32(&mut b, 84, fat_len as u32);
    w32(&mut b, 88, heap as u32);
    w32(&mut b, 92, n as u32);
    w32(&mut b, 96, rc[0]);
    b[108] = 9;
    b[109] = s.spc_shift;
    b[110] = 1;
    w16(&mut b, 510, 0xAA55);
    let sum = boot_sum(&b);
    b[11 * SS as usize..].chunks_exact_mut(4).for_each(|c| c.copy_from_slice(&sum.to_le_bytes()));
    dev.write_at(base, &b).unwrap();
    dev.write_at(base + 12 * SS, &b).unwrap();
    dev
}

fn boot_sum(b: &[u8]) -> u32 {
    let mut s = 0u32;
    for (i, &v) in b[..11 * SS as usize].iter().enumerate() {
        if ![106, 107, 112].contains(&i) {
            s = s.rotate_right(1).wrapping_add(v as u32);
        }
    }
    s
}

fn read_exfat(dev: &dyn BlockDevice, offset: u64) -> (Tree, u64) {
    let p = table::read_layout(dev).unwrap().partitions.into_iter().find(|p| p.offset == offset && p.type_id == "0x07").unwrap();
    let base = p.offset;
    let b = rd(dev, base, 12 * SS);
    assert_eq!(b, rd(dev, base + 12 * SS, 12 * SS), "vùng boot backup khác bản chính");
    let sum = boot_sum(&b);
    assert!(b[11 * SS as usize..].chunks_exact(4).all(|c| r32(c, 0) == sum), "checksum vùng boot");
    let (vol, fat_off, fat_len, heap, n) = (r64(&b, 72), r32(&b, 80) as u64, r32(&b, 84) as u64, r32(&b, 88) as u64, r32(&b, 92));
    let spc = 1u64 << b[109];
    let cb = (spc * SS) as usize;
    assert!(vol * SS <= p.length, "file system lớn hơn partition");
    assert!(fat_off + fat_len <= heap && fat_len * SS / 4 >= n as u64 + 2 && heap + n as u64 * spc <= vol);
    let fat = rd(dev, base + fat_off * SS, fat_len * SS);
    let mut seen = HashSet::new();
    let mut load = |first: u32, len: Option<u64>, contiguous: bool| {
        let mut out = Vec::new();
        let mut c = first;
        loop {
            assert!((2..n + 2).contains(&c), "cluster {c} ngoài vùng");
            assert!(seen.insert(c), "cluster {c} dùng hai lần");
            out.extend(rd(dev, base + (heap + (c as u64 - 2) * spc) * SS, cb as u64));
            let done = len.is_some_and(|l| out.len() as u64 >= l);
            if contiguous {
                if done {
                    break;
                }
                c += 1;
            } else {
                match r32(&fat, c as usize * 4) {
                    0xFFFF_FFFF => break,
                    v => c = v,
                }
            }
        }
        if let Some(l) = len {
            assert_eq!(out.len(), (l as usize).div_ceil(cb) * cb, "độ dài chuỗi từ cluster {first}");
            out.truncate(l as usize);
        }
        out
    };
    let mut tree = Tree::new();
    let mut bitmap = None;
    let mut stack = vec![(String::new(), load(r32(&b, 96), None, false))];
    while let Some((path, dir)) = stack.pop() {
        let mut i = 0;
        while i < dir.len() && dir[i] != 0 {
            let e = &dir[i..i + 32];
            match e[0] {
                0x81 => {
                    assert_eq!(r64(e, 24), (n as u64).div_ceil(8), "độ dài bitmap");
                    bitmap = Some(load(r32(e, 20), Some(r64(e, 24)), false));
                }
                0x82 => {
                    let up = load(r32(e, 20), Some(r64(e, 24)), false);
                    assert!(up.iter().enumerate().all(|(i, &v)| v == i as u8), "up-case table");
                }
                0x85 => {
                    let set = &dir[i..i + 96];
                    assert_eq!(set_sum(set), r16(set, 2), "checksum mục thư mục");
                    let name: String = (0..set[35] as usize).map(|k| r16(set, 66 + k * 2) as u8 as char).collect();
                    let len = r64(set, 56);
                    let data = if len == 0 { vec![] } else { load(r32(set, 52), Some(len), set[33] & 2 != 0) };
                    let full = format!("{path}/{name}");
                    if r16(set, 4) & 0x10 != 0 {
                        tree.insert(full.clone(), None);
                        stack.push((full, data));
                    } else {
                        tree.insert(full, Some(data));
                    }
                    i += 64;
                }
                0x83 => {}
                t => assert_eq!(t, 0x05, "mục lạ"),
            }
            i += 32;
        }
    }
    let bm = bitmap.unwrap();
    for c in 2..n + 2 {
        let set = bm[(c as usize - 2) / 8] & (1 << ((c - 2) % 8)) != 0;
        assert_eq!(set, seen.contains(&c), "bitmap sai ở cluster {c}");
    }
    (tree, p.length)
}

fn check_exfat(spec: ExSpec, new_len: u64, tail: bool, points: u64) {
    let clusters = (spec.len / SS >> spec.spc_shift) as u32;
    let mut rng = Rng(77);
    let mut pick = || if tail { clusters - 1 - rng.next(clusters as u64 / 3) as u32 } else { 2 + rng.next(clusters as u64) as u32 };
    let dev = make_exfat(&spec, &mut pick);
    let (tree, _) = read_exfat(&dev, MIB);
    assert!(!fatresize::limits(&dev, MIB).unwrap().in_place(new_len), "ca này phải cần dời dữ liệu");
    crash_everywhere(
        &dev.bytes(),
        points,
        &resize_op(new_len),
        &|d| assert!(read_exfat(d, MIB) == (tree.clone(), spec.len), "chưa cam kết thì phải y nguyên"),
        &|d| {
            let (t, l) = read_exfat(d, MIB);
            assert_eq!(l, new_len);
            assert!(t == tree, "nội dung file thay đổi");
        },
    );
}

#[test]
fn exfat_thu_nho_khi_duoi_co_file() {
    check_exfat(ExSpec { disk: 8 * MIB, len: 6 * MIB, spc_shift: 2, slack: 8 }, 3 * MIB, true, 150);
}

#[test]
fn exfat_noi_bang_fat_va_bitmap() {
    // cluster 512 byte: bitmap cần thêm cluster, bảng FAT đè lên bitmap cũ và các cluster đầu
    check_exfat(ExSpec { disk: 12 * MIB, len: 4 * MIB, spc_shift: 0, slack: 0 }, 11 * MIB, false, 150);
}

#[test]
fn exfat_noi_bang_fat_trong_khe_co_san() {
    check_exfat(ExSpec { disk: 12 * MIB, len: 4 * MIB, spc_shift: 1, slack: 200 }, 10 * MIB, false, 60);
}

#[test]
fn exfat_thu_nho_sat_muc_toi_thieu() {
    let mut rng = Rng(3);
    let dev = make_exfat(&ExSpec { disk: 8 * MIB, len: 6 * MIB, spc_shift: 1, slack: 3 }, &mut || 2 + rng.next(6000) as u32);
    let (tree, _) = read_exfat(&dev, MIB);
    let lim = fatresize::limits(&dev, MIB).unwrap();
    let dir = TempDir::new().unwrap();
    let j = dir.path().join("j.json");
    // dưới mức tối thiểu: từ chối, không đổi gì
    let before = dev.bytes();
    assert!(resize_op(lim.min - lim.cluster_size)(&dev, &j).is_err());
    assert!(dev.bytes() == before);
    resize_op(lim.min)(&dev, &j).unwrap();
    assert!(read_exfat(&dev, MIB).0 == tree);
}

#[test]
fn exfat_tu_choi_cluster_that_lac() {
    let mut rng = Rng(8);
    let dev = make_exfat(&ExSpec { disk: 8 * MIB, len: 6 * MIB, spc_shift: 2, slack: 8 }, &mut || 2000 + rng.next(900) as u32);
    let b = rd(&dev, MIB, SS);
    let at = MIB + r32(&b, 88) as u64 * SS;
    let mut s = rd(&dev, at, SS);
    s[100] |= 0x10; // cluster không thuộc file nào
    dev.write_at(at, &s).unwrap();
    let before = dev.bytes();
    let dir = TempDir::new().unwrap();
    let e = resize_op(3 * MIB)(&dev, &dir.path().join("j.json")).unwrap_err().to_string();
    assert!(e.contains("chkdsk"), "{e}");
    assert!(dev.bytes() == before);
}

// ================= logical (EBR) =================

fn pat(seed: u64, i: u64) -> u8 {
    ((i.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ seed.wrapping_mul(0xD6E8_FEB8_6659_FD93)) >> 40) as u8
}

fn fill(dev: &Mem, off: u64, len: u64, seed: u64) {
    dev.write_at(off, &(0..len).map(|i| pat(seed, i)).collect::<Vec<_>>()).unwrap();
}

/// (offset, độ dài) các logical theo MiB; seed = độ dài để nhận ra partition sau khi đổi chỗ.
fn logicals(dev: &dyn BlockDevice) -> Vec<(u64, u64)> {
    let l = table::read_layout(dev).unwrap();
    for p in l.partitions.iter().filter(|p| !table::is_mbr_container(&p.type_id)) {
        let seed = p.length / MIB;
        let data = rd(dev, p.offset, p.length);
        assert!(data.iter().enumerate().all(|(i, &b)| b == pat(seed, i as u64)), "hỏng partition {seed} MiB");
    }
    l.partitions.iter().filter(|p| p.logical).map(|p| (p.offset / MIB, p.length / MIB)).collect()
}

/// P0 1–2; logical 4–6 (2), 8–11 (3), 13–17 (4); trống tới 32 MiB. EBR cách 1 MiB trước mỗi logical.
fn disk_with_logicals() -> Mem {
    let dev = Mem::new(32 * MIB);
    let s = |m: u64| (m * MIB / SS) as u32;
    testutil::create_mbr(&dev, &[(s(1), s(1)), (s(4), s(2)), (s(8), s(3)), (s(13), s(4))]);
    for i in 1..4 {
        ebr::to_logical(&dev, i).unwrap();
    }
    // EBR về vị trí thường gặp (1 MiB trước dữ liệu) như Windows tạo
    let mut m = ebr::read_model(&dev).unwrap();
    m.logicals.iter_mut().for_each(|l| l.ebr = l.lba - MIB / SS);
    ebr::write_model(&dev, &m).unwrap();
    for (off, len) in [(1, 1), (4, 2), (8, 3), (13, 4)] {
        fill(&dev, off * MIB, len * MIB, len);
    }
    assert_eq!(logicals(&dev), [(4, 2), (8, 3), (13, 4)]);
    dev
}

fn move_logical(slot: u32, to: u64) -> impl Fn(&Mem, &Path) -> Result<()> {
    move |d, j| mover::move_partition(d, "mem", slot, to * MIB, MIB, j, &mut |_, _| true)
}

#[test]
fn logical_di_chuyen_moi_huong_va_mat_dien() {
    let img = disk_with_logicals().bytes();
    for (slot, to, want) in [
        (5, 7, vec![(4, 2), (7, 3), (13, 4)]),  // trái 1 MiB: đè lên chính EBR của nó
        (5, 9, vec![(4, 2), (9, 3), (13, 4)]),  // phải, sát EBR của logical sau
        (4, 3, vec![(3, 2), (8, 3), (13, 4)]),  // logical đầu sang trái: đầu extended dời theo
        (4, 5, vec![(5, 2), (8, 3), (13, 4)]),  // logical đầu sang phải: đầu extended co lại
        (6, 25, vec![(4, 2), (8, 3), (25, 4)]), // vượt cuối extended → extended nới ra
        (4, 20, vec![(8, 3), (13, 4), (20, 2)]), // nhảy qua hai logical khác
        (6, 12, vec![(4, 2), (8, 3), (12, 4)]), // không đủ 1 MiB cho EBR → đặt sát trước
    ] {
        let ok = mover::validate_on_disk(&Mem::from(img.clone()), slot, to * MIB);
        ok.unwrap_or_else(|e| panic!("slot {slot} → {to}: {e}"));
        let check = |d: &Mem| {
            assert_eq!(logicals(d), want, "slot {slot} → {to}");
            let l = table::read_layout(d).unwrap();
            let ext = l.partitions.iter().find(|p| table::is_mbr_container(&p.type_id)).unwrap();
            assert!(ext.offset > 2 * MIB - 1 && ext.offset < want[0].0 * MIB);
            assert!(ext.offset + ext.length >= (want[2].0 + want[2].1) * MIB);
        };
        // chưa cam kết = chưa copy gì; journal của mover được tạo ngay từ đầu nên `before` không bao giờ chạy
        crash_everywhere(&img, 1000, &move_logical(slot, to), &|_| panic!("mover phải có journal"), &check);
    }
}

#[test]
fn logical_di_chuyen_tu_choi() {
    let dev = disk_with_logicals();
    let bad = |slot, to: u64| assert!(mover::validate_on_disk(&dev, slot, to * MIB).is_err(), "slot {slot} → {to}");
    bad(5, 10); // đè lên EBR của logical sau (12 MiB)
    bad(5, 5); // chồng logical trước
    bad(5, 6); // sát logical trước, không còn sector cho EBR
    bad(4, 2); // sát primary, không còn sector cho EBR
    bad(6, 29); // vượt cuối disk
    // primary không được dời vào trong extended
    bad(0, 11);
    // có primary chắn giữa
    let dev = Mem::from(dev.bytes());
    let mut m = ebr::read_model(&dev).unwrap();
    let at = |x: u64| x * MIB / SS;
    m.primaries[2] = Some(ebr::MbrSlot { status: 0, ptype: 7, lba: at(20), sectors: at(1) });
    fill(&dev, 20 * MIB, MIB, 1);
    ebr::write_model(&dev, &m).unwrap();
    assert!(mover::validate_on_disk(&dev, 6, 25 * MIB).is_err(), "extended sẽ đè lên primary ở giữa");
    mover::validate_on_disk(&dev, 6, 15 * MIB).unwrap();
}

#[test]
fn resume_logical_tu_choi_khi_bang_da_bi_sua() {
    let img = disk_with_logicals().bytes();
    let dir = TempDir::new().unwrap();
    let j = dir.path().join("j.json");
    let dev = Mem::cut(&img, 6);
    assert!(move_logical(5, 9)(&dev, &j).is_err());
    let dev = Mem::from(dev.bytes());
    ebr::to_primary(&dev, 4).unwrap(); // công cụ khác đổi bảng trong lúc còn journal
    let before = dev.bytes();
    let e = pending::resume(&dev, &j, &mut |_, _| true).unwrap_err().to_string();
    assert!(e.contains("đã bị thay đổi"), "{e}");
    assert!(dev.bytes() == before && j.exists());
}

#[test]
fn exfat_trong_logical_resize_duoc() {
    let mut rng = Rng(21);
    // dựng exFAT 6 MiB rồi đổi partition thành logical
    let dev = make_exfat(&ExSpec { disk: 16 * MIB, len: 6 * MIB, spc_shift: 2, slack: 8 }, &mut || 2000 + rng.next(900) as u32);
    let (tree, _) = read_exfat(&dev, MIB);
    ebr::to_logical(&dev, 0).unwrap();
    let dir = TempDir::new().unwrap();
    let j = dir.path().join("j.json");
    for len in [3, 14] {
        resize_op(len * MIB)(&dev, &j).unwrap();
        let (t, l) = read_exfat(&dev, MIB);
        assert_eq!(l, len * MIB);
        assert!(t == tree);
    }
    let l = table::read_layout(&dev).unwrap();
    let ext = l.partitions.iter().find(|p| table::is_mbr_container(&p.type_id)).unwrap();
    assert!(ext.offset + ext.length >= 15 * MIB, "extended phải nới theo");
}

#[test]
fn clone_mbr_co_logical() {
    let src = disk_with_logicals();
    let mut s0 = rd(&src, 0, SS);
    s0[0..4].copy_from_slice(&[0xEB, 0x63, 0x90, 0x10]);
    s0[446] = 0x80;
    src.write_at(0, &s0).unwrap();
    let dst = Mem::new(64 * MIB);
    // logical cuối dời về cuối disk mới
    let maps = cloner::parse_maps(&[(1, 1), (4, 4), (8, 8), (13, 40)].map(|(a, b)| format!("{}:{}", a * MIB, b * MIB)).join(",")).unwrap();
    let l = cloner::clone_disk(&src, &dst, &maps, "CAFEBABE", false, MIB, &mut |_, _| true).unwrap();
    assert_eq!(l.disk_id, "CAFEBABE");
    assert_eq!(logicals(&dst), [(4, 2), (8, 3), (40, 4)]);
    let out = rd(&dst, 0, SS);
    assert_eq!((&out[..4], out[446]), (&[0xEB, 0x63, 0x90, 0x10][..], 0x80), "boot code + Active");
    let ext = l.partitions.iter().find(|p| table::is_mbr_container(&p.type_id)).unwrap();
    assert_eq!((ext.offset, ext.offset + ext.length), (3 * MIB, 64 * MIB), "extended kéo tới cuối disk đích");

    // hai logical sát nhau ở đích → không còn chỗ cho EBR: báo lỗi trước khi copy
    let dst = Mem::new(64 * MIB);
    let maps = cloner::parse_maps(&[(4, 4), (8, 6)].map(|(a, b)| format!("{}:{}", a * MIB, b * MIB)).join(",")).unwrap();
    assert!(cloner::clone_disk(&src, &dst, &maps, "CAFEBABE", false, MIB, &mut |_, _| true).is_err());
    assert_eq!(dst.writes.get(), 0);
}

#[test]
fn di_chuyen_gpt_mat_dien_moi_diem() {
    // gồm cả lúc đang ghi mảng entry / header của GPT chính
    let dev = Mem::new(32 * MIB);
    let l = |m: u64| m * MIB / SS;
    testutil::create_gpt(&dev, &[(l(4), l(8) - 1), (l(20), l(22) - 1)]);
    fill(&dev, 4 * MIB, 4 * MIB, 4);
    for to in [3, 6, 12] {
        crash_everywhere(&dev.bytes(), 1000, &move_logical(0, to), &|_| panic!("mover phải có journal"), &|d| {
            let p = table::read_layout(d).unwrap().partitions[0].clone();
            assert_eq!((p.offset, p.length), (to * MIB, 4 * MIB));
            assert!(rd(d, p.offset, p.length).iter().enumerate().all(|(i, &b)| b == pat(4, i as u64)));
        });
    }
}

#[test]
fn logical_khac_van_doc_duoc_trong_luc_di_chuyen() {
    // Dời 8 → 7 MiB đè lên chính EBR của nó (7 MiB). Windows đọc lại bảng bất kỳ lúc nào cũng phải thấy hai logical kia.
    let img = disk_with_logicals().bytes();
    let dir = TempDir::new().unwrap();
    let j = dir.path().join("j.json");
    let full = Mem::from(img.clone());
    move_logical(5, 7)(&full, &j).unwrap();
    for cut in 1..=full.writes.get() {
        let dev = Mem::cut(&img, cut);
        assert!(move_logical(5, 7)(&dev, &j).is_err());
        let dev = Mem::from(dev.bytes());
        let l = table::read_layout(&dev).unwrap_or_else(|e| panic!("cắt ở {cut}: bảng không đọc được: {e}"));
        let seen: Vec<_> = l.partitions.iter().filter(|p| p.logical).map(|p| (p.offset / MIB, p.length / MIB)).collect();
        for want in [(4, 2), (13, 4)] {
            assert!(seen.contains(&want), "cắt ở {cut}: mất logical {want:?}, còn {seen:?}");
        }
        for f in std::fs::read_dir(dir.path()).unwrap() {
            std::fs::remove_file(f.unwrap().path()).unwrap();
        }
    }
}
