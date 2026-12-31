//! pforge — CLI dùng lại pforge_core, chạy được trong WinPE (không cần .NET).
//!
//! pforge layout   <device>
//! pforge validate <device> --from <offset> --to <offset>
//! pforge move     <device> --from <offset> --to <offset> --journal <file> [--chunk <bytes>]
//! pforge resume   --journal <file>
//! pforge copy     <src-device> <dst-device> --from <offset> --to <offset> [--keep-guid 1]
//! pforge clone    <src-device> <dst-device> --map <src:dst,...> --disk-id <id> [--keep-part-ids 1]
//! pforge convert  <device> --to <gpt|mbr> --disk-id <id>
//! pforge logical  <device> --at <offset>        (primary → logical)
//! pforge primary  <device> --at <offset>        (logical → primary)
//! pforge scan     <device> [--from <offset>] [--length <bytes>]
//! pforge wipe     <device> --from <offset> --length <bytes|0> --mode <zero|random|3pass>
//! pforge fatsize  <device> --at <offset> [--length <bytes> --journal <file>]   (không có --length: chỉ in giới hạn)
//! pforge journal  <file>
//! pforge find     <disk-id>
//!
//! offset tính bằng byte. Kết quả JSON ra stdout, tiến độ ra stderr dạng "progress <done> <total>".
//! Mã thoát: 0 OK, 1 đã dừng (resume được), 2 lỗi, 64 sai cú pháp.

use pforge_core::device::{find_physical_drive, open_device};
use pforge_core::error::{Error, Result};
use pforge_core::{cloner, converter, copier, ebr, fatresize, mover, pending, surface, table};
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

const USAGE: &str = "\
Cách dùng:
  pforge layout   <device>
  pforge validate <device> --from <offset> --to <offset>
  pforge move     <device> --from <offset> --to <offset> --journal <file> [--chunk <bytes>]
  pforge resume   --journal <file>
  pforge copy     <src-device> <dst-device> --from <offset> --to <offset> [--keep-guid 1]
  pforge clone    <src-device> <dst-device> --map <src:dst,...> --disk-id <id> [--keep-part-ids 1]
  pforge convert  <device> --to <gpt|mbr> --disk-id <id>
  pforge logical  <device> --at <offset>
  pforge primary  <device> --at <offset>
  pforge scan     <device> [--from <offset>] [--length <bytes>]
  pforge wipe     <device> --from <offset> --length <bytes|0> --mode <zero|random|3pass>
  pforge fatsize  <device> --at <offset> [--length <bytes> --journal <file>]
  pforge journal  <file>
  pforge find     <disk-id>
device: \\\\.\\PhysicalDriveN hoặc file image. offset tính bằng byte.";

struct Args {
    positional: Vec<String>,
    opts: Vec<(String, String)>,
}

impl Args {
    fn parse(raw: impl Iterator<Item = String>) -> std::result::Result<Self, String> {
        let mut positional = Vec::new();
        let mut opts = Vec::new();
        let mut it = raw.peekable();
        while let Some(a) = it.next() {
            if let Some(name) = a.strip_prefix("--") {
                let v = it.next().ok_or_else(|| format!("thiếu giá trị cho --{name}"))?;
                opts.push((name.to_owned(), v));
            } else {
                positional.push(a);
            }
        }
        Ok(Self { positional, opts })
    }

    fn pos(&self, i: usize, name: &str) -> std::result::Result<&str, String> {
        self.positional.get(i).map(String::as_str).ok_or_else(|| format!("thiếu <{name}>"))
    }

    fn opt(&self, name: &str) -> Option<&str> {
        self.opts.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    fn req(&self, name: &str) -> std::result::Result<&str, String> {
        self.opt(name).ok_or_else(|| format!("thiếu --{name}"))
    }

    fn num(&self, name: &str) -> std::result::Result<u64, String> {
        self.req(name)?.parse().map_err(|_| format!("--{name} phải là số nguyên (byte)"))
    }
}

/// Ghi trọn một dòng ra stderr trong MỘT lần ghi. `eprintln!` ghi rời từng mảnh ("progress ", số, dấu cách…)
/// và PowerShell 5.1 (run-plan.ps1) nhận đúng từng mảnh đó thay vì cả dòng. Lỗi ghi bị bỏ qua: mất cửa sổ
/// console không được làm dừng việc đang ghi disk.
fn say(line: String) {
    let _ = std::io::stderr().write_all((line + "\n").as_bytes());
}

/// In tiến độ ra stderr, mỗi khi tăng >= 1%.
fn progress_printer() -> impl FnMut(u64, u64) -> bool {
    let mut last_pct = u64::MAX;
    move |done, total| {
        let pct = if total == 0 { 100 } else { done * 100 / total };
        if pct != last_pct {
            last_pct = pct;
            say(format!("progress {done} {total}"));
        }
        true
    }
}

fn slot_at(device: &str, offset: u64) -> Result<u32> {
    let dev = open_device(device, false)?;
    let layout = table::read_layout(dev.as_ref())?;
    layout
        .partitions
        .iter()
        .find(|p| p.offset == offset)
        .map(|p| p.slot)
        .ok_or_else(|| Error::Invalid(format!("không có partition bắt đầu tại byte {offset}")))
}

fn run(cmd: &str, a: &Args) -> std::result::Result<Result<String>, String> {
    Ok(match cmd {
        "layout" => {
            let device = a.pos(0, "device")?;
            (|| {
                let dev = open_device(device, false)?;
                Ok(serde_json::to_string_pretty(&table::read_layout(dev.as_ref())?)?)
            })()
        }
        "validate" => {
            let (device, from, to) = (a.pos(0, "device")?, a.num("from")?, a.num("to")?);
            (|| {
                let slot = slot_at(device, from)?;
                mover::validate_on_disk(open_device(device, false)?.as_ref(), slot, to)?;
                Ok(format!(r#"{{"ok":true,"slot":{slot}}}"#))
            })()
        }
        "move" => {
            let (device, from, to) = (a.pos(0, "device")?, a.num("from")?, a.num("to")?);
            let journal = a.req("journal")?;
            let chunk = match a.opt("chunk") {
                Some(_) => a.num("chunk")?,
                None => mover::DEFAULT_CHUNK,
            };
            (|| {
                let slot = slot_at(device, from)?;
                let dev = open_device(device, true)?;
                mover::move_partition(dev.as_ref(), device, slot, to, chunk, Path::new(journal), &mut progress_printer())?;
                Ok(format!(r#"{{"ok":true,"slot":{slot},"newOffset":{to}}}"#))
            })()
        }
        "resume" => {
            let journal = Path::new(a.req("journal")?);
            (|| {
                let j = pending::load(journal)?.ok_or_else(|| Error::Invalid("không có journal".into()))?;
                // Số disk có thể đổi sau khi khởi động lại → dò theo disk_id nếu cần
                let matches = |path: &str| -> bool {
                    open_device(path, false)
                        .and_then(|d| table::read_identity(d.as_ref()))
                        .map(|(_, id)| id.eq_ignore_ascii_case(j.disk_id()))
                        .unwrap_or(false)
                };
                let device = if matches(j.device_path()) {
                    j.device_path().to_owned()
                } else {
                    let found = find_physical_drive(j.disk_id()).ok_or_else(|| {
                        Error::Invalid(format!("không tìm thấy disk có id {} để resume", j.disk_id()))
                    })?;
                    say(format!("disk {} giờ là {found}", j.disk_id()));
                    found
                };
                let dev = open_device(&device, true)?;
                pending::resume(dev.as_ref(), journal, &mut progress_printer())?;
                Ok(format!(r#"{{"ok":true,"device":{}}}"#, serde_json::to_string(&device)?))
            })()
        }
        "copy" => {
            let (src, dst) = (a.pos(0, "src-device")?, a.pos(1, "dst-device")?);
            let (from, to) = (a.num("from")?, a.num("to")?);
            let keep = a.opt("keep-guid").is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
            (|| {
                let r = pforge_core::with_devices(src, dst, |s, d, same| {
                    copier::copy_partition(s, from, d, to, same, keep, 0, &mut progress_printer())
                })?;
                Ok(serde_json::to_string(&r)?)
            })()
        }
        "clone" => {
            let (src, dst) = (a.pos(0, "src-device")?, a.pos(1, "dst-device")?);
            let (map, id) = (a.req("map")?, a.req("disk-id")?);
            let keep = a.opt("keep-part-ids").is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
            if src.eq_ignore_ascii_case(dst) {
                return Err("nguồn và đích là cùng một disk".into());
            }
            (|| {
                let maps = cloner::parse_maps(map)?;
                let s = open_device(src, false)?;
                let d = open_device(dst, true)?;
                let l = cloner::clone_disk(s.as_ref(), d.as_ref(), &maps, id, keep, 0, &mut progress_printer())?;
                Ok(serde_json::to_string(&l)?)
            })()
        }
        "convert" => {
            let device = a.pos(0, "device")?;
            let style = pforge_core::parse_style(a.req("to")?)?;
            let id = a.req("disk-id")?;
            (|| {
                let d = open_device(device, true)?;
                Ok(serde_json::to_string(&converter::convert_disk(d.as_ref(), style, id)?)?)
            })()
        }
        "logical" | "primary" => {
            let device = a.pos(0, "device")?;
            let at = a.num("at")?;
            (|| {
                let d = open_device(device, true)?;
                let slot = slot_at(device, at)?;
                if cmd == "logical" { ebr::to_logical(d.as_ref(), slot)? } else { ebr::to_primary(d.as_ref(), slot)? }
                Ok(serde_json::to_string_pretty(&table::read_layout(d.as_ref())?)?)
            })()
        }
        "scan" => {
            let device = a.pos(0, "device")?;
            let from = if a.opt("from").is_some() { a.num("from")? } else { 0 };
            let length = if a.opt("length").is_some() { a.num("length")? } else { 0 };
            (|| {
                let d = open_device(device, false)?;
                Ok(serde_json::to_string(&surface::scan(d.as_ref(), from, length, 4 << 20, &mut progress_printer())?)?)
            })()
        }
        "wipe" => {
            let device = a.pos(0, "device")?;
            let (from, length) = (a.num("from")?, a.num("length")?);
            let mode = a.req("mode")?;
            (|| {
                let mode = surface::WipeMode::parse(mode)?;
                let d = open_device(device, true)?;
                surface::wipe(d.as_ref(), from, length, mode, 8 << 20, &mut progress_printer())?;
                Ok(r#"{"ok":true}"#.to_string())
            })()
        }
        "fatsize" => {
            let device = a.pos(0, "device")?;
            let at = a.num("at")?;
            let length = if a.opt("length").is_some() { Some(a.num("length")?) } else { None };
            // Không có --journal: chỉ làm nếu không phải dời dữ liệu
            let journal = a.opt("journal").map(Path::new);
            (|| {
                let lim = match (length, journal) {
                    (Some(len), Some(j)) => {
                        let d = open_device(device, true)?;
                        fatresize::resize_journaled(d.as_ref(), device, at, len, j, &mut progress_printer())?
                    }
                    (Some(len), None) => fatresize::resize(open_device(device, true)?.as_ref(), at, len)?,
                    (None, _) => fatresize::limits(open_device(device, false)?.as_ref(), at)?,
                };
                Ok(serde_json::to_string(&lim)?)
            })()
        }
        "journal" => {
            let path = a.pos(0, "file")?;
            (|| Ok(serde_json::to_string_pretty(&pending::load(Path::new(path))?)?))()
        }
        "find" => {
            let id = a.pos(0, "disk-id")?;
            match find_physical_drive(id) {
                Some(p) => serde_json::to_string(&p).map_err(Error::from),
                None => Err(Error::Invalid(format!("không có disk {id}"))),
            }
        }
        _ => return Err(format!("lệnh lạ: {cmd}")),
    })
}

fn main() -> ExitCode {
    let mut raw = std::env::args().skip(1);
    let Some(cmd) = raw.next() else {
        say(USAGE.to_string());
        return ExitCode::from(64);
    };
    if cmd == "-h" || cmd == "--help" || cmd == "help" {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }

    let outcome = Args::parse(raw).and_then(|a| run(&cmd, &a));
    match outcome {
        Err(usage) => {
            say(format!("lỗi cú pháp: {usage}\n\n{USAGE}"));
            ExitCode::from(64)
        }
        Ok(Ok(json)) => {
            println!("{json}");
            ExitCode::SUCCESS
        }
        Ok(Err(Error::Cancelled)) => {
            say(format!("error: {}", Error::Cancelled));
            ExitCode::from(1)
        }
        Ok(Err(e)) => {
            say(format!("error: {e}"));
            ExitCode::from(2)
        }
    }
}
