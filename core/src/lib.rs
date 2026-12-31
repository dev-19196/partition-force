//! PartitionForge core — C ABI cho UI (.NET P/Invoke).
//!
//! Quy ước:
//! - Chuỗi vào/ra là UTF-8, NUL-terminated.
//! - Chuỗi trả về do Rust cấp phát → caller gọi `pf_free_string`.
//! - Hàm trả i32: 0 = OK, 1 = đã dừng (resume được), -1 = lỗi (xem `pf_last_error`).

pub mod cloner;
pub mod converter;
pub mod copier;
pub mod device;
pub mod ebr;
pub mod error;
mod fatmove;
pub mod fatresize;
pub mod mover;
pub mod pending;
pub mod surface;
pub mod table;
#[cfg(windows)]
mod win;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_crash;

use std::cell::RefCell;
use std::ffi::{c_char, c_void, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;

thread_local! {
    static LAST_ERROR: RefCell<String> = const { RefCell::new(String::new()) };
}

fn set_error(msg: impl Into<String>) {
    LAST_ERROR.with(|e| *e.borrow_mut() = msg.into());
}

fn to_c(s: String) -> *mut c_char {
    CString::new(s.replace('\0', " ")).unwrap().into_raw()
}

unsafe fn from_c<'a>(p: *const c_char) -> Result<&'a str, String> {
    if p.is_null() {
        return Err("tham số chuỗi null".into());
    }
    CStr::from_ptr(p).to_str().map_err(|_| "chuỗi không phải UTF-8".to_string())
}

/// Chạy f, đổi lỗi/panic thành mã trả về.
fn guard_i32(f: impl FnOnce() -> error::Result<()>) -> i32 {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(())) => 0,
        Ok(Err(error::Error::Cancelled)) => {
            set_error(error::Error::Cancelled.to_string());
            1
        }
        Ok(Err(e)) => {
            set_error(e.to_string());
            -1
        }
        Err(_) => {
            set_error("panic trong core");
            -1
        }
    }
}

fn guard_str(f: impl FnOnce() -> Result<String, String>) -> *mut c_char {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(s)) => to_c(s),
        Ok(Err(e)) => {
            set_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_error("panic trong core");
            std::ptr::null_mut()
        }
    }
}

/// Callback tiến độ: trả về khác 0 để tiếp tục, 0 để dừng an toàn.
pub type ProgressCallback = Option<extern "C" fn(done: u64, total: u64, ctx: *mut c_void) -> i32>;

fn make_progress(cb: ProgressCallback, ctx: *mut c_void) -> impl FnMut(u64, u64) -> bool {
    move |done, total| match cb {
        Some(f) => f(done, total, ctx) != 0,
        None => true,
    }
}

#[no_mangle]
pub extern "C" fn pf_version() -> *mut c_char {
    to_c(env!("CARGO_PKG_VERSION").to_string())
}

#[no_mangle]
pub extern "C" fn pf_last_error() -> *mut c_char {
    to_c(LAST_ERROR.with(|e| e.borrow().clone()))
}

/// # Safety
/// `s` phải là con trỏ do thư viện này trả về (hoặc null).
#[no_mangle]
pub unsafe extern "C" fn pf_free_string(s: *mut c_char) {
    if !s.is_null() {
        drop(CString::from_raw(s));
    }
}

/// Đọc bảng phân vùng → JSON `DiskLayout`. Trả null nếu lỗi.
///
/// # Safety
/// `device_path` là chuỗi UTF-8 hợp lệ.
#[no_mangle]
pub unsafe extern "C" fn pf_read_layout(device_path: *const c_char) -> *mut c_char {
    guard_str(|| {
        let path = from_c(device_path)?;
        let dev = device::open_device(path, false).map_err(|e| e.to_string())?;
        let layout = table::read_layout(dev.as_ref()).map_err(|e| e.to_string())?;
        serde_json::to_string(&layout).map_err(|e| e.to_string())
    })
}

/// Kiểm tra trước một yêu cầu di chuyển (không ghi gì). 0 = hợp lệ.
///
/// # Safety
/// `device_path` là chuỗi UTF-8 hợp lệ.
#[no_mangle]
pub unsafe extern "C" fn pf_validate_move(device_path: *const c_char, slot: u32, new_offset: u64) -> i32 {
    guard_i32(|| {
        let path = from_c(device_path).map_err(error::Error::Invalid)?;
        let dev = device::open_device(path, false)?;
        mover::validate_on_disk(dev.as_ref(), slot, new_offset)
    })
}

/// Di chuyển partition ở `slot` tới `new_offset` (byte, căn 1 MiB).
/// `chunk_bytes` = 0 → mặc định 8 MiB.
///
/// # Safety
/// Các chuỗi là UTF-8 hợp lệ; `ctx` được truyền nguyên vẹn cho callback.
#[no_mangle]
pub unsafe extern "C" fn pf_move_partition(
    device_path: *const c_char,
    slot: u32,
    new_offset: u64,
    chunk_bytes: u64,
    journal_path: *const c_char,
    cb: ProgressCallback,
    ctx: *mut c_void,
) -> i32 {
    guard_i32(|| {
        let path = from_c(device_path).map_err(error::Error::Invalid)?;
        let jpath = from_c(journal_path).map_err(error::Error::Invalid)?;
        let dev = device::open_device(path, true)?;
        let chunk = if chunk_bytes == 0 { mover::DEFAULT_CHUNK } else { chunk_bytes };
        let mut progress = make_progress(cb, ctx);
        mover::move_partition(dev.as_ref(), path, slot, new_offset, chunk, Path::new(jpath), &mut progress)
    })
}

/// Đọc journal dở dang → JSON [`pending::Pending`], hoặc chuỗi "null" nếu không có. Null nếu lỗi.
///
/// # Safety
/// `journal_path` là chuỗi UTF-8 hợp lệ.
#[no_mangle]
pub unsafe extern "C" fn pf_read_journal(journal_path: *const c_char) -> *mut c_char {
    guard_str(|| {
        let jpath = from_c(journal_path)?;
        let j = pending::load(Path::new(jpath)).map_err(|e| e.to_string())?;
        serde_json::to_string(&j).map_err(|e| e.to_string())
    })
}

/// Tiếp tục thao tác dở dang (mở lại đúng device ghi trong journal).
///
/// # Safety
/// `journal_path` là chuỗi UTF-8 hợp lệ.
#[no_mangle]
pub unsafe extern "C" fn pf_resume(journal_path: *const c_char, cb: ProgressCallback, ctx: *mut c_void) -> i32 {
    guard_i32(|| {
        let jpath = Path::new(from_c(journal_path).map_err(error::Error::Invalid)?);
        let j = pending::load(jpath)?.ok_or_else(|| error::Error::Invalid("không có journal".into()))?;
        let dev = device::open_device(j.device_path(), true)?;
        let mut progress = make_progress(cb, ctx);
        pending::resume(dev.as_ref(), jpath, &mut progress)
    })
}

/// Mở nguồn/đích; cùng đường dẫn → mở một lần (ghi được) và dùng cho cả hai.
pub fn with_devices<T>(
    src_path: &str,
    dst_path: &str,
    f: impl FnOnce(&dyn device::BlockDevice, &dyn device::BlockDevice, bool) -> error::Result<T>,
) -> error::Result<T> {
    if src_path.eq_ignore_ascii_case(dst_path) {
        let dev = device::open_device(dst_path, true)?;
        f(dev.as_ref(), dev.as_ref(), true)
    } else {
        let src = device::open_device(src_path, false)?;
        let dst = device::open_device(dst_path, true)?;
        f(src.as_ref(), dst.as_ref(), false)
    }
}

/// Sao chép partition bắt đầu tại `src_offset` sang `dst_offset` (căn 1 MiB) trên disk đích.
/// Trả JSON `CopyResult`, hoặc null nếu lỗi/dừng (xem `pf_last_error`).
///
/// # Safety
/// Các chuỗi là UTF-8 hợp lệ; `ctx` được truyền nguyên vẹn cho callback.
#[no_mangle]
pub unsafe extern "C" fn pf_copy_partition(
    src_path: *const c_char,
    src_offset: u64,
    dst_path: *const c_char,
    dst_offset: u64,
    keep_guid: i32,
    cb: ProgressCallback,
    ctx: *mut c_void,
) -> *mut c_char {
    guard_str(|| {
        let src = from_c(src_path)?;
        let dst = from_c(dst_path)?;
        let mut progress = make_progress(cb, ctx);
        let r = with_devices(src, dst, |s, d, same| {
            copier::copy_partition(s, src_offset, d, dst_offset, same, keep_guid != 0, 0, &mut progress)
        })
        .map_err(|e| e.to_string())?;
        serde_json::to_string(&r).map_err(|e| e.to_string())
    })
}

/// Clone disk theo ánh xạ `maps_json` = `[{"srcOffset":..,"dstOffset":..}]`.
/// Trả JSON `DiskLayout` của disk đích, hoặc null nếu lỗi/dừng (xem `pf_last_error`).
///
/// # Safety
/// Các chuỗi là UTF-8 hợp lệ; `ctx` được truyền nguyên vẹn cho callback.
#[no_mangle]
pub unsafe extern "C" fn pf_clone_disk(
    src_path: *const c_char,
    dst_path: *const c_char,
    maps_json: *const c_char,
    new_disk_id: *const c_char,
    keep_part_ids: i32,
    cb: ProgressCallback,
    ctx: *mut c_void,
) -> *mut c_char {
    guard_str(|| {
        let src = from_c(src_path)?;
        let dst = from_c(dst_path)?;
        if src.eq_ignore_ascii_case(dst) {
            return Err("nguồn và đích là cùng một disk".into());
        }
        let maps: Vec<cloner::CloneMap> = serde_json::from_str(from_c(maps_json)?).map_err(|e| e.to_string())?;
        let id = from_c(new_disk_id)?;
        let mut progress = make_progress(cb, ctx);
        let layout = (|| {
            let s = device::open_device(src, false)?;
            let d = device::open_device(dst, true)?;
            cloner::clone_disk(s.as_ref(), d.as_ref(), &maps, id, keep_part_ids != 0, 0, &mut progress)
        })()
        .map_err(|e| e.to_string())?;
        serde_json::to_string(&layout).map_err(|e| e.to_string())
    })
}

/// Đổi kiểu bảng phân vùng tại chỗ. `to` = "gpt" | "mbr"; `new_disk_id` = GUID (GPT) hoặc signature hex (MBR).
/// Trả JSON `DiskLayout` mới, hoặc null nếu lỗi.
///
/// # Safety
/// Các chuỗi là UTF-8 hợp lệ.
#[no_mangle]
pub unsafe extern "C" fn pf_convert_disk(device_path: *const c_char, to: *const c_char, new_disk_id: *const c_char) -> *mut c_char {
    guard_str(|| {
        let path = from_c(device_path)?;
        let style = parse_style(from_c(to)?)?;
        let id = from_c(new_disk_id)?;
        let layout = device::open_device(path, true)
            .and_then(|d| converter::convert_disk(d.as_ref(), style, id))
            .map_err(|e| e.to_string())?;
        serde_json::to_string(&layout).map_err(|e| e.to_string())
    })
}

pub fn parse_style(s: &str) -> Result<table::PartitionStyle, String> {
    match s.to_ascii_lowercase().as_str() {
        "gpt" => Ok(table::PartitionStyle::Gpt),
        "mbr" => Ok(table::PartitionStyle::Mbr),
        _ => Err(format!("kiểu bảng không hợp lệ: {s} (gpt|mbr)")),
    }
}

fn slot_at_offset(dev: &dyn device::BlockDevice, offset: u64) -> error::Result<u32> {
    table::read_layout(dev)?
        .partitions
        .iter()
        .find(|p| p.offset == offset)
        .map(|p| p.slot)
        .ok_or_else(|| error::Error::Invalid(format!("không có partition tại byte {offset}")))
}

/// Đổi partition primary bắt đầu tại `offset` thành logical (`to_logical` != 0) hoặc ngược lại.
///
/// # Safety
/// `device_path` là chuỗi UTF-8 hợp lệ.
#[no_mangle]
pub unsafe extern "C" fn pf_set_logical(device_path: *const c_char, offset: u64, to_logical: i32) -> i32 {
    guard_i32(|| {
        let path = from_c(device_path).map_err(error::Error::Invalid)?;
        let dev = device::open_device(path, true)?;
        let slot = slot_at_offset(dev.as_ref(), offset)?;
        if to_logical != 0 {
            ebr::to_logical(dev.as_ref(), slot)
        } else {
            ebr::to_primary(dev.as_ref(), slot)
        }
    })
}

/// Quét bề mặt (chỉ đọc). `length` = 0 → tới cuối disk. Trả JSON `ScanReport`, null nếu lỗi.
///
/// # Safety
/// `device_path` là chuỗi UTF-8 hợp lệ; `ctx` được truyền nguyên vẹn cho callback.
#[no_mangle]
pub unsafe extern "C" fn pf_scan(device_path: *const c_char, offset: u64, length: u64, cb: ProgressCallback, ctx: *mut c_void) -> *mut c_char {
    guard_str(|| {
        let path = from_c(device_path)?;
        let mut progress = make_progress(cb, ctx);
        let report = device::open_device(path, false)
            .and_then(|d| surface::scan(d.as_ref(), offset, length, 4 << 20, &mut progress))
            .map_err(|e| e.to_string())?;
        serde_json::to_string(&report).map_err(|e| e.to_string())
    })
}

/// Ghi đè vùng disk. `mode` = "zero" | "random" | "3pass"; `length` = 0 → tới cuối disk.
///
/// # Safety
/// Các chuỗi là UTF-8 hợp lệ; `ctx` được truyền nguyên vẹn cho callback.
#[no_mangle]
pub unsafe extern "C" fn pf_wipe(
    device_path: *const c_char,
    offset: u64,
    length: u64,
    mode: *const c_char,
    cb: ProgressCallback,
    ctx: *mut c_void,
) -> i32 {
    guard_i32(|| {
        let path = from_c(device_path).map_err(error::Error::Invalid)?;
        let mode = surface::WipeMode::parse(from_c(mode).map_err(error::Error::Invalid)?)?;
        let dev = device::open_device(path, true)?;
        let mut progress = make_progress(cb, ctx);
        surface::wipe(dev.as_ref(), offset, length, mode, 8 << 20, &mut progress)
    })
}

/// Giới hạn resize FAT32/exFAT của partition tại `offset` → JSON `FatLimits`, null nếu lỗi/không phải FAT.
///
/// # Safety
/// `device_path` là chuỗi UTF-8 hợp lệ.
#[no_mangle]
pub unsafe extern "C" fn pf_fat_limits(device_path: *const c_char, offset: u64) -> *mut c_char {
    guard_str(|| {
        let path = from_c(device_path)?;
        let lim = device::open_device(path, false)
            .and_then(|d| fatresize::limits(d.as_ref(), offset))
            .map_err(|e| e.to_string())?;
        serde_json::to_string(&lim).map_err(|e| e.to_string())
    })
}

/// Đổi kích thước partition FAT32/exFAT tại `offset` (giữ điểm bắt đầu), dời dữ liệu nếu cần. 0 = OK.
/// Journal chỉ được dùng khi phải dời dữ liệu; còn journal sau khi hàm lỗi → `pf_resume`.
///
/// # Safety
/// Các chuỗi là UTF-8 hợp lệ; `ctx` được truyền nguyên vẹn cho callback.
#[no_mangle]
pub unsafe extern "C" fn pf_fat_resize(
    device_path: *const c_char,
    offset: u64,
    new_length: u64,
    journal_path: *const c_char,
    cb: ProgressCallback,
    ctx: *mut c_void,
) -> i32 {
    guard_i32(|| {
        let path = from_c(device_path).map_err(error::Error::Invalid)?;
        let jpath = from_c(journal_path).map_err(error::Error::Invalid)?;
        let dev = device::open_device(path, true)?;
        let mut progress = make_progress(cb, ctx);
        fatresize::resize_journaled(dev.as_ref(), path, offset, new_length, Path::new(jpath), &mut progress).map(|_| ())
    })
}
