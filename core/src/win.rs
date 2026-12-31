//! Disk vật lý trên Windows: \\.\PhysicalDriveN, I/O không cache + write-through.
//! Khai báo kernel32 trực tiếp để không phụ thuộc phiên bản crate `windows`.

use crate::device::{check_io, pread, pwrite, AlignedBuf, BlockDevice, VolumeLocks, IO_ALIGN};
use crate::error::{Error, Result};
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;

const FILE_SHARE_READ: u32 = 0x1;
const FILE_SHARE_WRITE: u32 = 0x2;
const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
const FILE_FLAG_WRITE_THROUGH: u32 = 0x8000_0000;

// CTL_CODE(IOCTL_DISK_BASE = 7, fn, METHOD_BUFFERED, access)
const IOCTL_DISK_GET_DRIVE_GEOMETRY_EX: u32 = 0x0007_00A0;
const IOCTL_DISK_GET_LENGTH_INFO: u32 = 0x0007_405C;
const IOCTL_DISK_UPDATE_PROPERTIES: u32 = 0x0007_0140;
const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;
const FSCTL_LOCK_VOLUME: u32 = 0x0009_0018;
const FSCTL_DISMOUNT_VOLUME: u32 = 0x0009_0020;

#[link(name = "kernel32")]
extern "system" {
    fn DeviceIoControl(
        h_device: *mut c_void,
        io_control_code: u32,
        in_buffer: *const c_void,
        in_buffer_size: u32,
        out_buffer: *mut c_void,
        out_buffer_size: u32,
        bytes_returned: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
    fn FindFirstVolumeW(name: *mut u16, len: u32) -> *mut c_void;
    fn FindNextVolumeW(find: *mut c_void, name: *mut u16, len: u32) -> i32;
    fn FindVolumeClose(find: *mut c_void) -> i32;
    fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
}

/// Đổi tên (đè lên file cũ) và chỉ trả về khi việc đổi tên đã xuống disk.
pub(crate) fn rename_write_through(from: &Path, to: &Path) -> std::io::Result<()> {
    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<u16>>();
    let (from, to) = (wide(from), wide(to));
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Tên mọi volume, dạng `\\?\Volume{guid}` (không có `\` cuối: mở volume chứ không phải thư mục gốc).
fn volume_names() -> Vec<String> {
    let mut out = Vec::new();
    let mut buf = [0u16; 64];
    let find = unsafe { FindFirstVolumeW(buf.as_mut_ptr(), buf.len() as u32) };
    if find as isize == -1 {
        return out;
    }
    loop {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        out.push(String::from_utf16_lossy(&buf[..end]).trim_end_matches('\\').to_owned());
        if unsafe { FindNextVolumeW(find, buf.as_mut_ptr(), buf.len() as u32) } == 0 {
            break;
        }
    }
    unsafe { FindVolumeClose(find) };
    out
}

/// Volume có phần nào nằm trên `disk`, trong một trong các vùng `(offset, độ dài)` không.
fn volume_in(volume: &File, disk: u32, ranges: &[(u64, u64)]) -> bool {
    // VOLUME_DISK_EXTENTS: số extent (u32, đệm tới 8 byte) rồi mỗi extent 24 byte: disk (u32 + đệm), đầu, độ dài
    let mut out = vec![0u8; 8 + 24 * 32];
    if ioctl(volume, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &mut out).is_err() {
        return false;
    }
    let count = u32::from_le_bytes(out[..4].try_into().unwrap()) as usize;
    out[8..].chunks_exact(24).take(count).any(|e| {
        let start = u64::from_le_bytes(e[8..16].try_into().unwrap());
        let len = u64::from_le_bytes(e[16..24].try_into().unwrap());
        u32::from_le_bytes(e[..4].try_into().unwrap()) == disk
            && ranges.iter().any(|&(o, l)| start < o + l && o < start + len)
    })
}

/// Khóa + dismount volume `name`, chờ tối đa vài giây nếu đang bận. Volume mở khóa khi `File` trả về bị thả.
fn lock_volume(name: &str, force: bool) -> Result<File> {
    let open = || {
        OpenOptions::new().read(true).write(true).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE).open(name)
    };
    // Mỗi lần thử mở lại volume: sau khi bị dismount, handle cũ vẫn gắn với lần mount đã hủy và không khóa được nữa
    let try_lock = || -> Result<Option<File>> {
        for i in 0..16 {
            if i > 0 {
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            let volume = open()?;
            if ioctl(&volume, FSCTL_LOCK_VOLUME, &mut []).is_ok() {
                return Ok(Some(volume));
            }
        }
        Ok(None)
    };
    let mut locked = try_lock()?;
    if locked.is_none() && force {
        // Có chương trình đang mở file: dismount làm các handle đó mất hiệu lực
        ioctl(&open()?, FSCTL_DISMOUNT_VOLUME, &mut [])?;
        locked = try_lock()?;
    }
    let volume = locked.ok_or_else(|| {
        Error::Invalid("volume đang được dùng, không khóa được. Đóng các chương trình đang mở file trên đó rồi thử lại".into())
    })?;
    ioctl(&volume, FSCTL_DISMOUNT_VOLUME, &mut [])?;
    Ok(volume)
}

pub struct WinDevice {
    file: File,
    /// N trong `\\.\PhysicalDriveN`; None nếu mở thứ khác (vd một volume).
    number: Option<u32>,
    sector_size: u32,
    size: u64,
}

fn ioctl(file: &File, code: u32, out: &mut [u8]) -> std::io::Result<u32> {
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle() as *mut c_void,
            code,
            std::ptr::null(),
            0,
            if out.is_empty() { std::ptr::null_mut() } else { out.as_mut_ptr() as *mut c_void },
            out.len() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(returned)
    }
}

impl WinDevice {
    pub fn open(path: &str, writable: bool) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(writable)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH)
            .open(path)?;

        // DISK_GEOMETRY_EX: DISK_GEOMETRY (24 byte, BytesPerSector ở offset 20) + DiskSize (i64, offset 24)
        let mut geo = [0u8; 256];
        ioctl(&file, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &mut geo)?;
        let sector_size = u32::from_le_bytes(geo[20..24].try_into().unwrap());

        // GET_LENGTH_INFO chính xác hơn DiskSize của geometry
        let mut len = [0u8; 8];
        ioctl(&file, IOCTL_DISK_GET_LENGTH_INFO, &mut len)?;
        let size = i64::from_le_bytes(len) as u64;

        let number = path.to_ascii_lowercase().strip_prefix(r"\\.\physicaldrive").and_then(|n| n.parse().ok());
        Ok(Self { file, number, sector_size, size })
    }

    fn aligned(buf: &[u8]) -> bool {
        (buf.as_ptr() as usize) % IO_ALIGN == 0
    }
}

impl BlockDevice for WinDevice {
    fn sector_size(&self) -> u32 {
        self.sector_size
    }
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        check_io(self, offset, buf.len())?;
        if Self::aligned(buf) {
            return Ok(pread(&self.file, buf, offset)?);
        }
        // bounce buffer cho caller không căn lề
        let mut tmp = AlignedBuf::new(buf.len());
        pread(&self.file, &mut tmp, offset)?;
        buf.copy_from_slice(&tmp);
        Ok(())
    }

    fn write_at(&self, offset: u64, buf: &[u8]) -> Result<()> {
        check_io(self, offset, buf.len())?;
        if Self::aligned(buf) {
            return Ok(pwrite(&self.file, buf, offset)?);
        }
        let mut tmp = AlignedBuf::new(buf.len());
        tmp.copy_from_slice(buf);
        Ok(pwrite(&self.file, &tmp, offset)?)
    }

    fn flush(&self) -> Result<()> {
        // FlushFileBuffers
        Ok(self.file.sync_all()?)
    }

    fn lock_volumes(&self, ranges: &[(u64, u64)], force: bool) -> Result<VolumeLocks> {
        let mut locks = Vec::new();
        let Some(disk) = self.number else { return Ok(locks) };
        for name in volume_names() {
            // access 0: đủ để hỏi vị trí, không đụng tới volume không liên quan
            let mut query = OpenOptions::new();
            query.access_mode(0).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
            match query.open(&name) {
                Ok(v) if volume_in(&v, disk, ranges) => {}
                _ => continue,
            }
            locks.push(lock_volume(&name, force)?);
        }
        Ok(locks)
    }

    fn refresh_os_view(&self) -> Result<()> {
        ioctl(&self.file, IOCTL_DISK_UPDATE_PROPERTIES, &mut [])?;
        Ok(())
    }
}
