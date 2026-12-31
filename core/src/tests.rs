use crate::device::{BlockDevice, FileDevice};
use crate::error::Error;
use crate::mover::{self, load_journal};
use crate::table::{self, testutil, PartitionStyle, MIB};
use std::fs::File;
use tempfile::TempDir;

const SS: u64 = 512;

fn image(dir: &TempDir, size: u64) -> (FileDevice, String) {
    let path = dir.path().join("disk.img");
    File::create(&path).unwrap().set_len(size).unwrap();
    let dev = FileDevice::open(&path, true, SS as u32).unwrap();
    (dev, path.to_string_lossy().into_owned())
}

/// Dữ liệu giả phụ thuộc vị trí tương đối trong partition.
fn pattern(rel: u64) -> u8 {
    let x = rel.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (rel >> 9);
    (x >> 24) as u8
}

fn fill(dev: &dyn BlockDevice, offset: u64, len: u64) {
    let mut buf = vec![0u8; MIB as usize];
    let mut rel = 0;
    while rel < len {
        let n = MIB.min(len - rel);
        for (i, b) in buf[..n as usize].iter_mut().enumerate() {
            *b = pattern(rel + i as u64);
        }
        dev.write_at(offset + rel, &buf[..n as usize]).unwrap();
        rel += n;
    }
}

fn verify(dev: &dyn BlockDevice, offset: u64, len: u64) {
    let mut buf = vec![0u8; MIB as usize];
    let mut rel = 0;
    while rel < len {
        let n = MIB.min(len - rel);
        dev.read_at(offset + rel, &mut buf[..n as usize]).unwrap();
        for (i, &b) in buf[..n as usize].iter().enumerate() {
            assert_eq!(b, pattern(rel + i as u64), "sai dữ liệu tại byte {}", rel + i as u64);
        }
        rel += n;
    }
}

fn lba(off: u64) -> u64 {
    off / SS
}

#[test]
fn doc_gpt() {
    let dir = TempDir::new().unwrap();
    let (dev, _) = image(&dir, 64 * MIB);
    testutil::create_gpt(&dev, &[(lba(MIB), lba(17 * MIB) - 1), (lba(40 * MIB), lba(50 * MIB) - 1)]);
    let l = table::read_layout(&dev).unwrap();
    assert_eq!(l.style, PartitionStyle::Gpt);
    assert_eq!(l.partitions.len(), 2);
    assert_eq!(l.partitions[0].offset, MIB);
    assert_eq!(l.partitions[0].length, 16 * MIB);
    assert_eq!(l.partitions[0].name, "Dữ liệu");
    assert_eq!(l.partitions[0].type_id, "{EBD0A0A2-B9E5-4433-87C0-68B6B72699C7}");
}

fn move_and_check(new_off: u64, chunk: u64) {
    let dir = TempDir::new().unwrap();
    let (dev, path) = image(&dir, 64 * MIB);
    let (old, len) = (8 * MIB, 16 * MIB);
    testutil::create_gpt(&dev, &[(lba(old), lba(old + len) - 1)]);
    fill(&dev, old, len);

    let j = dir.path().join("move.json");
    mover::move_partition(&dev, &path, 0, new_off, chunk, &j, &mut |_, _| true).unwrap();

    let l = table::read_layout(&dev).unwrap();
    assert_eq!(l.partitions[0].offset, new_off);
    assert_eq!(l.partitions[0].length, len);
    verify(&dev, new_off, len);
    assert!(!j.exists());
}

#[test]
fn doi_trai_khong_stage() {
    move_and_check(MIB, 4 * MIB); // shift 7 MiB >= chunk
}

#[test]
fn doi_phai_khong_stage() {
    move_and_check(30 * MIB, 4 * MIB);
}

#[test]
fn doi_trai_chong_lan_can_stage() {
    move_and_check(7 * MIB, 4 * MIB); // shift 1 MiB < chunk
}

#[test]
fn doi_phai_chong_lan_can_stage() {
    move_and_check(9 * MIB, 4 * MIB);
}

#[test]
fn dung_giua_chung_roi_resume() {
    for (new_off, chunk) in [(9 * MIB, 4 * MIB), (2 * MIB, 2 * MIB), (20 * MIB, 2 * MIB)] {
        let dir = TempDir::new().unwrap();
        let (dev, path) = image(&dir, 64 * MIB);
        let (old, len) = (8 * MIB, 16 * MIB);
        testutil::create_gpt(&dev, &[(lba(old), lba(old + len) - 1)]);
        fill(&dev, old, len);
        let j = dir.path().join("move.json");

        let mut calls = 0;
        let r = mover::move_partition(&dev, &path, 0, new_off, chunk, &j, &mut |_, _| {
            calls += 1;
            calls < 3
        });
        assert!(matches!(r, Err(Error::Cancelled)));
        let pending = load_journal(&j).unwrap().unwrap();
        assert!(pending.done > 0 && pending.done < len);
        // bảng chưa đổi
        assert_eq!(table::read_layout(&dev).unwrap().partitions[0].offset, old);

        mover::resume(&dev, &j, &mut |_, _| true).unwrap();
        assert_eq!(table::read_layout(&dev).unwrap().partitions[0].offset, new_off);
        verify(&dev, new_off, len);
    }
}

#[test]
fn resume_tu_stage_sau_mat_dien() {
    // Mô phỏng: stage + journal đã ghi, nguồn của chunk đã bị ghi đè dở dang.
    let dir = TempDir::new().unwrap();
    let (dev, path) = image(&dir, 64 * MIB);
    let (old, len, new_off, chunk) = (8 * MIB, 16 * MIB, 9 * MIB, 4 * MIB);
    testutil::create_gpt(&dev, &[(lba(old), lba(old + len) - 1)]);
    fill(&dev, old, len);
    let j = dir.path().join("move.json");

    // chạy tới khi stage chunk đầu (đi giảm dần: chunk cuối) rồi dừng ở lượt 2
    let mut calls = 0;
    let _ = mover::move_partition(&dev, &path, 0, new_off, chunk, &j, &mut |_, _| {
        calls += 1;
        calls < 2
    });
    let mut pending = load_journal(&j).unwrap().unwrap();
    assert_eq!(pending.done, chunk);

    // Giả lập: chunk thứ 2 đã stage, đang ghi thì mất điện → vùng đích bị rác.
    let pos = len - 2 * chunk;
    let mut data = vec![0u8; chunk as usize];
    dev.read_at(old + pos, &mut data).unwrap();
    let stage = dir.path().join("move.json.stage");
    {
        use std::io::Write;
        let mut f = File::create(&stage).unwrap();
        f.write_all(&pos.to_le_bytes()).unwrap();
        f.write_all(&chunk.to_le_bytes()).unwrap();
        f.write_all(&crc32fast::hash(&data).to_le_bytes()).unwrap();
        f.write_all(&data).unwrap();
    }
    pending.staged = Some(pos);
    std::fs::write(&j, serde_json::to_vec(&pending).unwrap()).unwrap();
    dev.write_at(new_off + pos, &vec![0xCC; chunk as usize]).unwrap(); // rác đè lên cả nguồn

    mover::resume(&dev, &j, &mut |_, _| true).unwrap();
    verify(&dev, new_off, len);
}

#[test]
fn tu_choi_chong_partition_khac() {
    let dir = TempDir::new().unwrap();
    let (dev, path) = image(&dir, 64 * MIB);
    testutil::create_gpt(&dev, &[(lba(MIB), lba(9 * MIB) - 1), (lba(10 * MIB), lba(20 * MIB) - 1)]);
    let j = dir.path().join("m.json");
    let r = mover::move_partition(&dev, &path, 0, 5 * MIB, MIB, &j, &mut |_, _| true);
    assert!(matches!(r, Err(Error::Invalid(_))));
    let r = mover::move_partition(&dev, &path, 0, 60 * MIB, MIB, &j, &mut |_, _| true);
    assert!(matches!(r, Err(Error::Invalid(_))), "vượt usable_end");
    assert!(!j.exists());
}

#[test]
fn mbr_move() {
    let dir = TempDir::new().unwrap();
    let (dev, path) = image(&dir, 64 * MIB);
    testutil::create_mbr(&dev, &[(lba(4 * MIB) as u32, lba(8 * MIB) as u32)]);
    fill(&dev, 4 * MIB, 8 * MIB);
    let j = dir.path().join("m.json");
    mover::move_partition(&dev, &path, 0, MIB, 2 * MIB, &j, &mut |_, _| true).unwrap();
    let l = table::read_layout(&dev).unwrap();
    assert_eq!(l.style, PartitionStyle::Mbr);
    assert_eq!(l.disk_id, "1234ABCD");
    assert_eq!(l.partitions[0].offset, MIB);
    verify(&dev, MIB, 8 * MIB);
}

#[test]
fn ffi_doc_layout() {
    use std::ffi::{CStr, CString};
    let dir = TempDir::new().unwrap();
    let (dev, path) = image(&dir, 64 * MIB);
    testutil::create_gpt(&dev, &[(lba(MIB), lba(5 * MIB) - 1)]);
    let c = CString::new(path).unwrap();
    unsafe {
        let p = crate::pf_read_layout(c.as_ptr());
        assert!(!p.is_null());
        let json = CStr::from_ptr(p).to_str().unwrap().to_owned();
        crate::pf_free_string(p);
        assert!(json.contains("\"style\":\"gpt\""), "{json}");
        assert!(json.contains("Dữ liệu"));
    }
}

// ---------- copy partition ----------

use crate::copier::copy_partition;

fn second_image(dir: &TempDir, size: u64) -> FileDevice {
    let path = dir.path().join("disk2.img");
    File::create(&path).unwrap().set_len(size).unwrap();
    FileDevice::open(&path, true, SS as u32).unwrap()
}

#[test]
fn copy_cung_disk_gpt() {
    let dir = TempDir::new().unwrap();
    let (dev, _) = image(&dir, 64 * MIB);
    testutil::create_gpt(&dev, &[(lba(MIB), lba(9 * MIB) - 1)]);
    fill(&dev, MIB, 8 * MIB);

    let r = copy_partition(&dev, MIB, &dev, 20 * MIB, true, false, 2 * MIB, &mut |_, _| true).unwrap();
    assert_eq!(r.slot, 1);
    verify(&dev, 20 * MIB, 8 * MIB);
    verify(&dev, MIB, 8 * MIB); // nguồn nguyên vẹn

    let l = table::read_layout(&dev).unwrap();
    assert_eq!(l.partitions.len(), 2);
    let (a, b) = (&l.partitions[0], &l.partitions[1]);
    assert_eq!(b.offset, 20 * MIB);
    assert_eq!(b.length, a.length);
    assert_eq!(b.type_id, a.type_id);
    assert_eq!(b.name, "Dữ liệu");
    assert_ne!(b.unique_id, a.unique_id, "phải có GUID mới");
}

#[test]
fn copy_gpt_sang_mbr_map_type() {
    let dir = TempDir::new().unwrap();
    let (src, _) = image(&dir, 64 * MIB);
    testutil::create_gpt(&src, &[(lba(MIB), lba(5 * MIB) - 1)]);
    fill(&src, MIB, 4 * MIB);
    // giả boot sector FAT32 ở đầu partition
    let mut boot = vec![0u8; SS as usize];
    src.read_at(MIB, &mut boot).unwrap();
    boot[82..90].copy_from_slice(b"FAT32   ");
    src.write_at(MIB, &boot).unwrap();

    let dst = second_image(&dir, 32 * MIB);
    testutil::create_mbr(&dst, &[]);
    let r = copy_partition(&src, MIB, &dst, 2 * MIB, false, true, MIB, &mut |_, _| true).unwrap();
    assert_eq!(r.file_system.as_deref(), Some("FAT32"));
    let l = table::read_layout(&dst).unwrap();
    assert_eq!(l.partitions[0].type_id, "0x0C");
    assert_eq!(l.partitions[0].offset, 2 * MIB);
}

#[test]
fn copy_mbr_sang_gpt() {
    let dir = TempDir::new().unwrap();
    let (src, _) = image(&dir, 32 * MIB);
    testutil::create_mbr(&src, &[(lba(MIB) as u32, lba(4 * MIB) as u32)]);
    fill(&src, MIB, 4 * MIB);
    let dst = second_image(&dir, 64 * MIB);
    testutil::create_gpt(&dst, &[]);

    copy_partition(&src, MIB, &dst, 10 * MIB, false, false, MIB, &mut |_, _| true).unwrap();
    let l = table::read_layout(&dst).unwrap();
    assert_eq!(l.partitions[0].type_id, "{EBD0A0A2-B9E5-4433-87C0-68B6B72699C7}");
    verify(&dst, 10 * MIB, 4 * MIB);
}

#[test]
fn copy_dung_giua_chung_khong_doi_bang() {
    let dir = TempDir::new().unwrap();
    let (dev, _) = image(&dir, 64 * MIB);
    testutil::create_gpt(&dev, &[(lba(MIB), lba(9 * MIB) - 1)]);
    let mut n = 0;
    let r = copy_partition(&dev, MIB, &dev, 20 * MIB, true, false, MIB, &mut |_, _| {
        n += 1;
        n < 3
    });
    assert!(matches!(r, Err(Error::Cancelled)));
    assert_eq!(table::read_layout(&dev).unwrap().partitions.len(), 1);
}

#[test]
fn copy_tu_choi() {
    let dir = TempDir::new().unwrap();
    let (dev, _) = image(&dir, 64 * MIB);
    testutil::create_gpt(&dev, &[(lba(MIB), lba(9 * MIB) - 1), (lba(30 * MIB), lba(40 * MIB) - 1)]);
    let ok = |_: u64, _: u64| true;
    // chồng partition khác
    assert!(matches!(copy_partition(&dev, MIB, &dev, 25 * MIB, true, false, MIB, &mut { ok }), Err(Error::Invalid(_))));
    // chồng chính nguồn
    assert!(matches!(copy_partition(&dev, MIB, &dev, 4 * MIB, true, false, MIB, &mut { ok }), Err(Error::Invalid(_))));
    // giữ GUID trên cùng disk
    assert!(matches!(copy_partition(&dev, MIB, &dev, 50 * MIB, true, true, MIB, &mut { ok }), Err(Error::Invalid(_))));
    // sector khác nhau
    let path = dir.path().join("4k.img");
    File::create(&path).unwrap().set_len(64 * MIB).unwrap();
    let dst4k = FileDevice::open(&path, true, 4096).unwrap();
    assert!(matches!(copy_partition(&dev, MIB, &dst4k, MIB, false, false, MIB, &mut { ok }), Err(Error::Unsupported(_))));
}

// ---------- clone disk ----------

use crate::cloner::{clone_disk, CloneMap};

#[test]
fn clone_gpt_doi_recovery_ve_cuoi() {
    let dir = TempDir::new().unwrap();
    let (src, _) = image(&dir, 64 * MIB);
    // ESP 1–5, "C:" 5–40, Recovery 40–48
    testutil::create_gpt(&src, &[(lba(MIB), lba(5 * MIB) - 1), (lba(5 * MIB), lba(40 * MIB) - 1), (lba(40 * MIB), lba(48 * MIB) - 1)]);
    fill(&src, MIB, 4 * MIB);
    fill(&src, 5 * MIB, 35 * MIB);
    fill(&src, 40 * MIB, 8 * MIB);
    let dst = second_image(&dir, 128 * MIB);

    let maps = [
        CloneMap { src_offset: MIB, dst_offset: MIB },
        CloneMap { src_offset: 5 * MIB, dst_offset: 5 * MIB },
        CloneMap { src_offset: 40 * MIB, dst_offset: 119 * MIB }, // dời về cuối disk mới
    ];
    let id = "11223344-5566-7788-99AA-BBCCDDEEFF00";
    let l = clone_disk(&src, &dst, &maps, id, true, 4 * MIB, &mut |_, _| true).unwrap();

    assert_eq!(l.style, PartitionStyle::Gpt);
    assert_eq!(l.disk_id, "{11223344-5566-7788-99AA-BBCCDDEEFF00}");
    assert_eq!(l.partitions.len(), 3);
    assert_eq!(l.partitions[2].offset, 119 * MIB);
    verify(&dst, MIB, 4 * MIB);
    verify(&dst, 5 * MIB, 35 * MIB);
    verify(&dst, 119 * MIB, 8 * MIB);

    let s = table::read_layout(&src).unwrap();
    for (a, b) in s.partitions.iter().zip(&l.partitions) {
        assert_eq!(a.unique_id, b.unique_id, "keep_part_ids phải giữ GUID partition");
        assert_eq!(a.type_id, b.type_id);
        assert_eq!(a.name, b.name);
    }
}

#[test]
fn clone_guid_moi_va_tu_choi() {
    let dir = TempDir::new().unwrap();
    let (src, _) = image(&dir, 64 * MIB);
    testutil::create_gpt(&src, &[(lba(MIB), lba(20 * MIB) - 1)]);
    let dst = second_image(&dir, 64 * MIB);
    let maps = [CloneMap { src_offset: MIB, dst_offset: MIB }];
    let ok = |_: u64, _: u64| true;

    // đích quá nhỏ cho vị trí
    let far = [CloneMap { src_offset: MIB, dst_offset: 50 * MIB }];
    assert!(matches!(clone_disk(&src, &dst, &far, "11223344-5566-7788-99AA-BBCCDDEEFF00", false, MIB, &mut { ok }), Err(Error::Invalid(_))));
    // id sai
    assert!(matches!(clone_disk(&src, &dst, &maps, "xyz", false, MIB, &mut { ok }), Err(Error::Invalid(_))));

    // dừng giữa chừng → đích chưa có bảng
    let mut n = 0;
    let r = clone_disk(&src, &dst, &maps, "11223344-5566-7788-99AA-BBCCDDEEFF00", false, MIB, &mut |_, _| {
        n += 1;
        n < 3
    });
    assert!(matches!(r, Err(Error::Cancelled)));
    assert!(table::read_layout(&dst).is_err(), "chưa được có bảng phân vùng");

    let l = clone_disk(&src, &dst, &maps, "{11223344-5566-7788-99aa-bbccddeeff00}", false, MIB, &mut { ok }).unwrap();
    let s = table::read_layout(&src).unwrap();
    assert_ne!(l.partitions[0].unique_id, s.partitions[0].unique_id);

    // chạy lại khi đích đã có partition → từ chối
    assert!(matches!(clone_disk(&src, &dst, &maps, "11223344-5566-7788-99AA-BBCCDDEEFF00", false, MIB, &mut { ok }), Err(Error::Invalid(_))));
}

#[test]
fn clone_mbr_giu_boot_code_va_active() {
    let dir = TempDir::new().unwrap();
    let (src, _) = image(&dir, 32 * MIB);
    testutil::create_mbr(&src, &[(lba(MIB) as u32, lba(8 * MIB) as u32)]);
    let mut mbr = vec![0u8; SS as usize];
    src.read_at(0, &mut mbr).unwrap();
    mbr[0..4].copy_from_slice(&[0xEB, 0x63, 0x90, 0x10]); // boot code giả
    mbr[446] = 0x80; // active
    src.write_at(0, &mbr).unwrap();
    src.write_at(SS * 5, &[0x5Au8; 512]).unwrap(); // dữ liệu boot loader sau MBR
    fill(&src, MIB, 8 * MIB);

    let dst = second_image(&dir, 64 * MIB);
    let l = clone_disk(&src, &dst, &[CloneMap { src_offset: MIB, dst_offset: MIB }], "CAFEBABE", false, MIB, &mut |_, _| true).unwrap();
    assert_eq!(l.disk_id, "CAFEBABE");
    let mut out = vec![0u8; SS as usize];
    dst.read_at(0, &mut out).unwrap();
    assert_eq!(&out[0..4], &[0xEB, 0x63, 0x90, 0x10]);
    assert_eq!(out[446], 0x80);
    dst.read_at(SS * 5, &mut out).unwrap();
    assert!(out.iter().all(|&b| b == 0x5A));
    verify(&dst, MIB, 8 * MIB);
}

// ---------- convert MBR <-> GPT ----------

use crate::converter::convert_disk;

#[test]
fn convert_mbr_gpt_khu_hoi() {
    let dir = TempDir::new().unwrap();
    let (dev, _) = image(&dir, 64 * MIB);
    testutil::create_mbr(&dev, &[(lba(MIB) as u32, lba(10 * MIB) as u32), (lba(20 * MIB) as u32, lba(30 * MIB) as u32)]);
    fill(&dev, MIB, 10 * MIB);
    fill(&dev, 20 * MIB, 30 * MIB);

    let l = convert_disk(&dev, PartitionStyle::Gpt, "AABBCCDD-0000-1111-2222-333344445555").unwrap();
    assert_eq!(l.style, PartitionStyle::Gpt);
    assert_eq!(l.disk_id, "{AABBCCDD-0000-1111-2222-333344445555}");
    assert_eq!(l.partitions.len(), 2);
    assert_eq!((l.partitions[1].offset, l.partitions[1].length), (20 * MIB, 30 * MIB));
    assert_eq!(l.partitions[0].type_id, "{EBD0A0A2-B9E5-4433-87C0-68B6B72699C7}");
    verify(&dev, MIB, 10 * MIB);
    verify(&dev, 20 * MIB, 30 * MIB);

    let back = convert_disk(&dev, PartitionStyle::Mbr, "0BADCAFE").unwrap();
    assert_eq!(back.style, PartitionStyle::Mbr);
    assert_eq!(back.disk_id, "0BADCAFE");
    assert_eq!(back.partitions[0].type_id, "0x07");
    verify(&dev, 20 * MIB, 30 * MIB);
    // chữ ký GPT cũ đã bị xóa
    let mut sec = vec![0u8; SS as usize];
    dev.read_at(SS, &mut sec).unwrap();
    assert_ne!(&sec[0..8], b"EFI PART");
}

#[test]
fn convert_tu_choi() {
    let dir = TempDir::new().unwrap();
    let (dev, _) = image(&dir, 64 * MIB);
    // partition kéo tới sector cuối → không còn chỗ cho GPT backup
    testutil::create_mbr(&dev, &[(lba(MIB) as u32, lba(63 * MIB) as u32)]);
    assert!(matches!(convert_disk(&dev, PartitionStyle::Gpt, "AABBCCDD-0000-1111-2222-333344445555"), Err(Error::Invalid(_))));
    assert!(matches!(convert_disk(&dev, PartitionStyle::Mbr, "12345678"), Err(Error::Invalid(_))), "đã là MBR");
    // vẫn là MBR nguyên vẹn
    assert_eq!(table::read_layout(&dev).unwrap().style, PartitionStyle::Mbr);

    let (dev2, _) = {
        let p = dir.path().join("g.img");
        File::create(&p).unwrap().set_len(64 * MIB).unwrap();
        (FileDevice::open(&p, true, SS as u32).unwrap(), ())
    };
    let five: Vec<(u64, u64)> = (0..5).map(|i| (lba((1 + i * 5) * MIB), lba((5 + i * 5) * MIB) - 1)).collect();
    testutil::create_gpt(&dev2, &five);
    assert!(matches!(convert_disk(&dev2, PartitionStyle::Mbr, "12345678"), Err(Error::Invalid(_))), "5 partition");
    assert_eq!(table::read_layout(&dev2).unwrap().style, PartitionStyle::Gpt);
}

// ---------- logical / EBR ----------

use crate::ebr;

/// MBR: P0 1–9 MiB, P1 10–20 MiB, P2 21–30 MiB (có khe 1 MiB trước P1, P2 để đặt EBR).
fn mbr_three(dir: &TempDir) -> (FileDevice, String) {
    let (dev, path) = image(dir, 64 * MIB);
    testutil::create_mbr(&dev, &[
        (lba(MIB) as u32, lba(8 * MIB) as u32),
        (lba(10 * MIB) as u32, lba(10 * MIB) as u32),
        (lba(21 * MIB) as u32, lba(9 * MIB) as u32),
    ]);
    fill(&dev, MIB, 8 * MIB);
    fill(&dev, 10 * MIB, 10 * MIB);
    fill(&dev, 21 * MIB, 9 * MIB);
    (dev, path)
}

fn check_three(dev: &dyn BlockDevice) {
    verify(dev, MIB, 8 * MIB);
    verify(dev, 10 * MIB, 10 * MIB);
    verify(dev, 21 * MIB, 9 * MIB);
}

#[test]
fn primary_logical_khu_hoi() {
    let dir = TempDir::new().unwrap();
    let (dev, _) = mbr_three(&dir);

    ebr::to_logical(&dev, 1).unwrap();
    let l = table::read_layout(&dev).unwrap();
    let logical: Vec<_> = l.partitions.iter().filter(|p| p.logical).collect();
    assert_eq!(logical.len(), 1);
    assert_eq!((logical[0].slot, logical[0].offset), (4, 10 * MIB));
    assert!(l.partitions.iter().any(|p| table::is_mbr_container(&p.type_id)));

    ebr::to_logical(&dev, 2).unwrap(); // nằm sau extended
    let l = table::read_layout(&dev).unwrap();
    let offs: Vec<u64> = l.partitions.iter().filter(|p| p.logical).map(|p| p.offset).collect();
    assert_eq!(offs, vec![10 * MIB, 21 * MIB]);
    check_three(&dev);

    // logical đầu → primary, rồi logical còn lại → primary (extended biến mất)
    ebr::to_primary(&dev, 4).unwrap();
    ebr::to_primary(&dev, 4).unwrap();
    let l = table::read_layout(&dev).unwrap();
    assert!(l.partitions.iter().all(|p| !p.logical && !table::is_mbr_container(&p.type_id)));
    let mut offs: Vec<u64> = l.partitions.iter().map(|p| p.offset).collect();
    offs.sort();
    assert_eq!(offs, vec![MIB, 10 * MIB, 21 * MIB]);
    check_three(&dev);
}

#[test]
fn logical_tu_choi() {
    let dir = TempDir::new().unwrap();
    let (dev, _) = image(&dir, 64 * MIB);
    // P1 sát ngay sau P0 → không có chỗ cho EBR
    testutil::create_mbr(&dev, &[(lba(MIB) as u32, lba(9 * MIB) as u32), (lba(10 * MIB) as u32, lba(5 * MIB) as u32)]);
    assert!(matches!(ebr::to_logical(&dev, 1), Err(Error::Invalid(_))));

    let dir2 = TempDir::new().unwrap();
    let (dev2, _) = image(&dir2, 64 * MIB);
    testutil::create_mbr(&dev2, &[
        (lba(MIB) as u32, lba(8 * MIB) as u32),
        (lba(10 * MIB) as u32, lba(5 * MIB) as u32),
        (lba(16 * MIB) as u32, lba(5 * MIB) as u32),
        (lba(22 * MIB) as u32, lba(5 * MIB) as u32),
    ]);
    ebr::to_logical(&dev2, 1).unwrap();
    ebr::to_logical(&dev2, 2).unwrap();
    ebr::to_logical(&dev2, 3).unwrap();
    assert!(matches!(ebr::to_primary(&dev2, 5), Err(Error::Invalid(_))), "logical ở giữa");
    // logical không di chuyển được
    let l = table::read_layout(&dev2).unwrap();
    assert!(matches!(mover::validate_move(&l, 5, 40 * MIB), Err(Error::Unsupported(_))));
}

#[test]
fn mbr_co_logical_sang_gpt_va_copy_tu_logical() {
    let dir = TempDir::new().unwrap();
    let (dev, _) = mbr_three(&dir);
    ebr::to_logical(&dev, 1).unwrap();
    ebr::to_logical(&dev, 2).unwrap();

    // copy từ logical sang disk khác (thành primary)
    let dst = second_image(&dir, 64 * MIB);
    testutil::create_mbr(&dst, &[]);
    copy_partition(&dev, 21 * MIB, &dst, 2 * MIB, false, false, MIB, &mut |_, _| true).unwrap();
    verify(&dst, 2 * MIB, 9 * MIB);

    let l = convert_disk(&dev, PartitionStyle::Gpt, "AABBCCDD-0000-1111-2222-333344445555").unwrap();
    assert_eq!(l.partitions.len(), 3, "extended bị bỏ, 2 logical thành GPT");
    check_three(&dev);
}

// ---------- quét bề mặt / wipe ----------

use crate::surface::{scan, wipe, WipeMode};

/// Thiết bị giả: đọc lỗi tại các sector chỉ định.
struct Flaky<'a> {
    inner: &'a FileDevice,
    bad: Vec<u64>,
}

impl BlockDevice for Flaky<'_> {
    fn sector_size(&self) -> u32 {
        self.inner.sector_size()
    }
    fn size(&self) -> u64 {
        self.inner.size()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> crate::error::Result<()> {
        let end = offset + buf.len() as u64;
        if self.bad.iter().any(|&b| b >= offset && b < end) {
            return Err(std::io::Error::other("CRC").into());
        }
        self.inner.read_at(offset, buf)
    }
    fn write_at(&self, offset: u64, buf: &[u8]) -> crate::error::Result<()> {
        self.inner.write_at(offset, buf)
    }
    fn flush(&self) -> crate::error::Result<()> {
        self.inner.flush()
    }
}

#[test]
fn quet_be_mat_tim_dung_sector_loi() {
    let dir = TempDir::new().unwrap();
    let (dev, _) = image(&dir, 16 * MIB);
    let bad = vec![3 * MIB + 7 * SS, 3 * MIB + 8 * SS, 12 * MIB];
    let flaky = Flaky { inner: &dev, bad: bad.clone() };
    let r = scan(&flaky, 0, 0, MIB, &mut |_, _| true).unwrap();
    assert_eq!(r.scanned, 16 * MIB);
    assert_eq!(r.bad_sectors, bad);
    assert!(!r.cancelled);

    let mut n = 0;
    let r = scan(&flaky, 0, 0, MIB, &mut |_, _| { n += 1; n < 4 }).unwrap();
    assert!(r.cancelled);
    assert_eq!(r.scanned, 3 * MIB);
}

#[test]
fn wipe_cac_che_do() {
    let dir = TempDir::new().unwrap();
    let (dev, _) = image(&dir, 16 * MIB);
    fill(&dev, 0, 16 * MIB);

    wipe(&dev, 2 * MIB, 4 * MIB, WipeMode::Zero, MIB, &mut |_, _| true).unwrap();
    let mut buf = vec![0u8; (4 * MIB) as usize];
    dev.read_at(2 * MIB, &mut buf).unwrap();
    assert!(buf.iter().all(|&b| b == 0));
    // ngoài vùng không bị đụng
    verify(&dev, 0, 2 * MIB);

    wipe(&dev, 2 * MIB, 4 * MIB, WipeMode::ThreePass, MIB, &mut |_, _| true).unwrap();
    dev.read_at(2 * MIB, &mut buf).unwrap();
    let zeros = buf.iter().filter(|&&b| b == 0).count();
    assert!(zeros < buf.len() / 100, "lượt cuối là ngẫu nhiên");

    assert!(matches!(wipe(&dev, 15 * MIB, 2 * MIB, WipeMode::Zero, MIB, &mut |_, _| true), Err(Error::Invalid(_))));
    let mut n = 0;
    assert!(matches!(wipe(&dev, 0, 0, WipeMode::Random, MIB, &mut |_, _| { n += 1; n < 2 }), Err(Error::Cancelled)));
}

// ---------- resize FAT32 / exFAT ----------

use crate::fatresize;

fn le32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

/// FAT32 tối giản: partition MBR 1–41 MiB, 1 sector/cluster, FAT dư chỗ (800 sector/FAT).
/// Cluster 3..1000 được đánh dấu dùng, chứa dữ liệu mẫu.
fn make_fat32(dir: &TempDir) -> FileDevice {
    let (dev, _) = image(dir, 64 * MIB);
    let base = MIB;
    testutil::create_mbr(&dev, &[(lba(base) as u32, lba(40 * MIB) as u32)]);
    let (rsvd, fatsz, tot) = (32u64, 800u64, lba(40 * MIB));
    let mut bs = vec![0u8; SS as usize];
    bs[0..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
    bs[11..13].copy_from_slice(&512u16.to_le_bytes());
    bs[13] = 1;
    bs[14..16].copy_from_slice(&(rsvd as u16).to_le_bytes());
    bs[16] = 2;
    bs[21] = 0xF8;
    le32(&mut bs, 32, tot as u32);
    le32(&mut bs, 36, fatsz as u32);
    le32(&mut bs, 44, 2);
    bs[48..50].copy_from_slice(&1u16.to_le_bytes());
    bs[50..52].copy_from_slice(&6u16.to_le_bytes());
    bs[82..90].copy_from_slice(b"FAT32   ");
    bs[510] = 0x55;
    bs[511] = 0xAA;
    let mut fsi = vec![0u8; SS as usize];
    le32(&mut fsi, 0, 0x4161_5252);
    le32(&mut fsi, 484, 0x6141_7272);
    le32(&mut fsi, 508, 0xAA55_0000);
    for (b, i) in [(0u64, 1u64), (6, 7)] {
        dev.write_at(base + b * SS, &bs).unwrap();
        dev.write_at(base + i * SS, &fsi).unwrap();
    }
    let mut fat = vec![0u8; (fatsz * SS) as usize];
    le32(&mut fat, 0, 0x0FFF_FFF8);
    le32(&mut fat, 4, 0x0FFF_FFFF);
    le32(&mut fat, 8, 0x0FFF_FFFF);
    for c in 3..1000u32 {
        le32(&mut fat, c as usize * 4, c + 1);
    }
    le32(&mut fat, 1000 * 4, 0x0FFF_FFFF);
    for k in 0..2 {
        dev.write_at(base + (rsvd + k * fatsz) * SS, &fat).unwrap();
    }
    let data_start = base + (rsvd + 2 * fatsz) * SS;
    fill(&dev, data_start + SS, 998 * SS); // cluster 3..1000
    dev
}

fn fat32_tot(dev: &dyn BlockDevice, sector: u64) -> u32 {
    let mut b = vec![0u8; SS as usize];
    dev.read_at(MIB + sector * SS, &mut b).unwrap();
    u32::from_le_bytes(b[32..36].try_into().unwrap())
}

#[test]
fn fat32_mo_rong_thu_nho() {
    let dir = TempDir::new().unwrap();
    let dev = make_fat32(&dir);
    let lim = fatresize::limits(&dev, MIB).unwrap();
    assert_eq!(lim.current, 40 * MIB);
    assert_eq!(lim.min, (1632 + 65_525) * SS, "tối thiểu 65525 cluster cho FAT32");
    assert_eq!(lim.max, (1632 + 800 * 128 - 2) * SS);

    fatresize::resize(&dev, MIB, 48 * MIB).unwrap();
    assert_eq!(fat32_tot(&dev, 0), lba(48 * MIB) as u32);
    assert_eq!(fat32_tot(&dev, 6), lba(48 * MIB) as u32, "boot sector backup");
    assert_eq!(table::read_layout(&dev).unwrap().partitions[0].length, 48 * MIB);
    verify(&dev, MIB + 1633 * SS, 998 * SS);

    fatresize::resize(&dev, MIB, 36 * MIB).unwrap();
    assert_eq!(fat32_tot(&dev, 0), lba(36 * MIB) as u32);
    assert_eq!(table::read_layout(&dev).unwrap().partitions[0].length, 36 * MIB);

    assert!(matches!(fatresize::resize(&dev, MIB, 30 * MIB), Err(Error::Invalid(_))), "dưới min");
    assert!(matches!(fatresize::resize(&dev, MIB, 63 * MIB), Err(Error::Invalid(_))), "vượt dung lượng FAT / disk");
}

#[test]
fn fat32_khong_thu_nho_khi_cuoi_dang_dung() {
    let dir = TempDir::new().unwrap();
    let dev = make_fat32(&dir);
    // đánh dấu cluster 80000 đang dùng
    let mut s = vec![0u8; SS as usize];
    let off = MIB + 32 * SS + (80_000 * 4 / SS) * SS;
    dev.read_at(off, &mut s).unwrap();
    let i = (80_000 * 4 % SS) as usize;
    s[i..i + 4].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
    dev.write_at(off, &s).unwrap();
    assert!(matches!(fatresize::resize(&dev, MIB, 36 * MIB), Err(Error::Invalid(_))));
    assert_eq!(fat32_tot(&dev, 0), lba(40 * MIB) as u32, "không đổi gì");
}

/// exFAT tối giản: partition MBR 1–41 MiB, cluster 4 KiB, FAT 128 sector, bitmap 2048 byte ở cluster 2,
/// thư mục gốc ở cluster 3, dữ liệu cluster 4..100.
fn make_exfat(dir: &TempDir) -> FileDevice {
    let (dev, _) = image(dir, 64 * MIB);
    let base = MIB;
    testutil::create_mbr(&dev, &[(lba(base) as u32, lba(40 * MIB) as u32)]);
    let (fat_off, fat_len, heap) = (128u32, 128u32, 256u32);
    let clusters = ((lba(40 * MIB) - heap as u64) / 8) as u32;
    let mut boot = vec![0u8; 12 * SS as usize];
    boot[0..3].copy_from_slice(&[0xEB, 0x76, 0x90]);
    boot[3..11].copy_from_slice(b"EXFAT   ");
    boot[72..80].copy_from_slice(&lba(40 * MIB).to_le_bytes());
    le32(&mut boot, 80, fat_off);
    le32(&mut boot, 84, fat_len);
    le32(&mut boot, 88, heap);
    le32(&mut boot, 92, clusters);
    le32(&mut boot, 96, 3);
    boot[104] = 0x00;
    boot[105] = 0x01;
    boot[108] = 9;
    boot[109] = 3;
    boot[110] = 1;
    boot[510] = 0x55;
    boot[511] = 0xAA;
    let sum = fatresize::exfat_checksum(&boot, SS as usize).to_le_bytes();
    for c in boot[11 * SS as usize..].chunks_exact_mut(4) {
        c.copy_from_slice(&sum);
    }
    dev.write_at(base, &boot).unwrap();
    dev.write_at(base + 12 * SS, &boot).unwrap();

    let mut fat = vec![0u8; (fat_len as u64 * SS) as usize];
    le32(&mut fat, 0, 0xFFFF_FFF8);
    le32(&mut fat, 4, 0xFFFF_FFFF);
    le32(&mut fat, 8, 0xFFFF_FFFF);
    le32(&mut fat, 12, 0xFFFF_FFFF);
    dev.write_at(base + fat_off as u64 * SS, &fat).unwrap();

    let cl = |c: u64| base + (heap as u64 + (c - 2) * 8) * SS;
    let mut bm = vec![0u8; 4096];
    for i in 0..99u64 {
        bm[(i / 8) as usize] |= 1 << (i % 8); // cluster 2..100
    }
    dev.write_at(cl(2), &bm).unwrap();
    let mut root = vec![0u8; 4096];
    root[0] = 0x81;
    le32(&mut root, 20, 2);
    root[24..32].copy_from_slice(&2048u64.to_le_bytes());
    dev.write_at(cl(3), &root).unwrap();
    fill(&dev, cl(4), 97 * 4096);
    dev
}

fn exfat_boot(dev: &dyn BlockDevice, region: u64) -> Vec<u8> {
    let mut b = vec![0u8; 12 * SS as usize];
    dev.read_at(MIB + region * SS, &mut b).unwrap();
    b
}

fn check_exfat(dev: &dyn BlockDevice, len: u64) {
    for region in [0, 12] {
        let b = exfat_boot(dev, region);
        assert_eq!(u64::from_le_bytes(b[72..80].try_into().unwrap()), lba(len));
        assert_eq!(u32::from_le_bytes(b[92..96].try_into().unwrap()) as u64, (lba(len) - 256) / 8);
        let sum = fatresize::exfat_checksum(&b, SS as usize);
        assert_eq!(u32::from_le_bytes(b[11 * SS as usize..11 * SS as usize + 4].try_into().unwrap()), sum, "checksum vùng {region}");
    }
}

#[test]
fn exfat_mo_rong_thu_nho() {
    let dir = TempDir::new().unwrap();
    let dev = make_exfat(&dir);
    let lim = fatresize::limits(&dev, MIB).unwrap();
    assert_eq!(lim.kind, fatresize::FatKind::ExFat);
    assert_eq!(lim.min, (256 + 99 * 8) * SS);

    fatresize::resize(&dev, MIB, 48 * MIB).unwrap();
    check_exfat(&dev, 48 * MIB);
    assert_eq!(table::read_layout(&dev).unwrap().partitions[0].length, 48 * MIB);

    fatresize::resize(&dev, MIB, 20 * MIB).unwrap();
    check_exfat(&dev, 20 * MIB);
    verify(&dev, MIB + (256 + 2 * 8) * SS, 97 * 4096);
}

#[test]
fn exfat_khong_thu_nho_khi_cuoi_dang_dung() {
    let dir = TempDir::new().unwrap();
    let dev = make_exfat(&dir);
    let addr = MIB + 256 * SS + 9000 / 8 / SS * SS;
    let mut s = vec![0u8; SS as usize];
    dev.read_at(addr, &mut s).unwrap();
    s[(9000 / 8 % SS) as usize] |= 1 << (9000 % 8);
    dev.write_at(addr, &s).unwrap();
    assert!(matches!(fatresize::resize(&dev, MIB, 20 * MIB), Err(Error::Invalid(_))));
    check_exfat(&dev, 40 * MIB);
}
