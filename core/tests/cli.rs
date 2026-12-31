//! Test CLI `pforge` trên disk image MBR (chạy được trên Linux/Windows).

use pforge_core::device::{BlockDevice, FileDevice};
use pforge_core::{mover, table};
use std::fs::File;
use std::path::Path;
use std::process::{Command, Output};

const MIB: u64 = 1 << 20;
const SS: u64 = 512;

fn pforge(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_pforge")).args(args).output().unwrap()
}

fn byte(rel: u64) -> u8 {
    (rel.wrapping_mul(2_654_435_761) >> 13) as u8
}

/// Image 32 MiB, MBR, 1 partition type 0x07 tại `off`, dài `len`, có dữ liệu mẫu.
fn make_image(path: &Path, off: u64, len: u64) {
    File::create(path).unwrap().set_len(32 * MIB).unwrap();
    let dev = FileDevice::open(path, true, SS as u32).unwrap();
    let mut mbr = vec![0u8; SS as usize];
    mbr[440..444].copy_from_slice(&0xCAFE_F00Du32.to_le_bytes());
    mbr[446 + 4] = 0x07;
    mbr[446 + 8..446 + 12].copy_from_slice(&((off / SS) as u32).to_le_bytes());
    mbr[446 + 12..446 + 16].copy_from_slice(&((len / SS) as u32).to_le_bytes());
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    dev.write_at(0, &mbr).unwrap();
    let data: Vec<u8> = (0..len).map(byte).collect();
    dev.write_at(off, &data).unwrap();
}

fn check(path: &Path, off: u64, len: u64) {
    let dev = FileDevice::open(path, false, SS as u32).unwrap();
    let mut buf = vec![0u8; len as usize];
    dev.read_at(off, &mut buf).unwrap();
    assert!(buf.iter().enumerate().all(|(i, &b)| b == byte(i as u64)), "dữ liệu sai sau khi move");
    let l = table::read_layout(&dev).unwrap();
    assert_eq!(l.partitions[0].offset, off);
}

#[test]
fn layout_move_journal() {
    let dir = tempfile::TempDir::new().unwrap();
    let img = dir.path().join("disk.img");
    let jrn = dir.path().join("j.json");
    make_image(&img, 8 * MIB, 6 * MIB);
    let img_s = img.to_str().unwrap();

    let out = pforge(&["layout", img_s]);
    assert!(out.status.success());
    let json = String::from_utf8(out.stdout).unwrap();
    assert!(json.contains("\"diskId\": \"CAFEF00D\""), "{json}");

    let from = (8 * MIB).to_string();
    let to = (2 * MIB).to_string();
    assert!(pforge(&["validate", img_s, "--from", &from, "--to", &to]).status.success());

    let bad = pforge(&["validate", img_s, "--from", &from, "--to", &(30 * MIB).to_string()]);
    assert_eq!(bad.status.code(), Some(2), "vượt cuối disk phải lỗi");

    let out = pforge(&["move", img_s, "--from", &from, "--to", &to, "--journal", jrn.to_str().unwrap(),
        "--chunk", &MIB.to_string()]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stderr).contains("progress"));
    check(&img, 2 * MIB, 6 * MIB);

    let out = pforge(&["journal", jrn.to_str().unwrap()]);
    assert_eq!(String::from_utf8(out.stdout).unwrap().trim(), "null");
}

#[test]
fn resume_sau_khi_dung() {
    let dir = tempfile::TempDir::new().unwrap();
    let img = dir.path().join("disk.img");
    let jrn = dir.path().join("j.json");
    make_image(&img, 4 * MIB, 8 * MIB);

    // Dừng giữa chừng bằng thư viện (giống process bị kill / mất điện ở ranh giới chunk)
    {
        let dev = FileDevice::open(&img, true, SS as u32).unwrap();
        let mut n = 0;
        let r = mover::move_partition(&dev, img.to_str().unwrap(), 0, 5 * MIB, 4 * MIB, &jrn, &mut |_, _| {
            n += 1;
            n < 2
        });
        assert!(r.is_err());
    }
    assert!(jrn.exists());

    let out = pforge(&["resume", "--journal", jrn.to_str().unwrap()]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    check(&img, 5 * MIB, 8 * MIB);
    assert!(!jrn.exists());
}

#[test]
fn sai_cu_phap() {
    assert_eq!(pforge(&["move", "x"]).status.code(), Some(64));
    assert_eq!(pforge(&[]).status.code(), Some(64));
    assert!(pforge(&["--help"]).status.success());
}

#[test]
fn clone_qua_cli() {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src.img");
    let dst = dir.path().join("dst.img");
    make_image(&src, 2 * MIB, 6 * MIB);
    File::create(&dst).unwrap().set_len(32 * MIB).unwrap();
    let map = format!("{}:{}", 2 * MIB, 4 * MIB);
    let out = pforge(&["clone", src.to_str().unwrap(), dst.to_str().unwrap(), "--map", &map, "--disk-id", "0BADF00D"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    check(&dst, 4 * MIB, 6 * MIB);

    // cùng disk → sai cú pháp
    let same = pforge(&["clone", src.to_str().unwrap(), src.to_str().unwrap(), "--map", &map, "--disk-id", "1"]);
    assert_eq!(same.status.code(), Some(64));
}
