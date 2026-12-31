//! Trừu tượng hóa thiết bị khối: disk thật (Windows) hoặc file image (test / VHD raw).

use crate::error::{invalid, Result};
use std::alloc::{alloc_zeroed, dealloc, handle_alloc_error, Layout};
use std::fs::{File, OpenOptions};
use std::ops::{Deref, DerefMut};
use std::path::Path;
use std::ptr::NonNull;

/// Căn lề buffer cho I/O không qua cache (FILE_FLAG_NO_BUFFERING yêu cầu căn theo sector,
/// dùng 4096 để an toàn với cả disk 4Kn).
pub const IO_ALIGN: usize = 4096;

/// Các volume đang bị khóa; thả ra là mở khóa.
pub type VolumeLocks = Vec<File>;

pub trait BlockDevice {
    fn sector_size(&self) -> u32;
    fn size(&self) -> u64;
    /// offset và buf.len() phải là bội của sector_size.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()>;
    /// offset và buf.len() phải là bội của sector_size.
    fn write_at(&self, offset: u64, buf: &[u8]) -> Result<()>;
    fn flush(&self) -> Result<()>;
    /// Khóa + dismount mọi volume nằm trong các vùng `(offset, độ dài)` và giữ khóa tới khi kết quả bị thả.
    /// Windows chặn ghi sector vào vùng của volume đang mount (và cả volume Offline), và nếu không dismount thì
    /// dữ liệu còn trong cache chưa xuống disk. `force`: volume đang có chương trình dùng thì ép dismount.
    /// Phải gọi TRƯỚC khi đọc file system. File image: không làm gì.
    fn lock_volumes(&self, _ranges: &[(u64, u64)], _force: bool) -> Result<VolumeLocks> {
        Ok(Vec::new())
    }
    /// Báo OS đọc lại bảng phân vùng (Windows: IOCTL_DISK_UPDATE_PROPERTIES).
    fn refresh_os_view(&self) -> Result<()> {
        Ok(())
    }
}

pub(crate) fn check_io(dev: &dyn BlockDevice, offset: u64, len: usize) -> Result<()> {
    let ss = dev.sector_size() as u64;
    if offset % ss != 0 || (len as u64) % ss != 0 {
        return invalid(format!("I/O không căn sector: offset={offset}, len={len}, sector={ss}"));
    }
    match offset.checked_add(len as u64) {
        Some(end) if end <= dev.size() => Ok(()),
        _ => invalid(format!("I/O vượt quá kích thước disk: offset={offset}, len={len}")),
    }
}

/// Buffer căn lề 4096 byte, zero-initialized.
pub struct AlignedBuf {
    ptr: NonNull<u8>,
    len: usize,
    layout: Layout,
}

unsafe impl Send for AlignedBuf {}

impl AlignedBuf {
    pub fn new(len: usize) -> Self {
        let layout = Layout::from_size_align(len.max(1), IO_ALIGN).expect("layout");
        let raw = unsafe { alloc_zeroed(layout) };
        let ptr = NonNull::new(raw).unwrap_or_else(|| handle_alloc_error(layout));
        Self { ptr, len, layout }
    }
}

impl Deref for AlignedBuf {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl DerefMut for AlignedBuf {
    fn deref_mut(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl Drop for AlignedBuf {
    fn drop(&mut self) {
        unsafe { dealloc(self.ptr.as_ptr(), self.layout) }
    }
}

// ---------- đọc/ghi theo vị trí, đa nền tảng ----------

#[cfg(unix)]
pub(crate) fn pread(f: &File, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    f.read_exact_at(buf, offset)
}

#[cfg(unix)]
pub(crate) fn pwrite(f: &File, buf: &[u8], offset: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    f.write_all_at(buf, offset)
}

#[cfg(windows)]
pub(crate) fn pread(f: &File, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    let mut done = 0usize;
    while done < buf.len() {
        let n = f.seek_read(&mut buf[done..], offset + done as u64)?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        done += n;
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn pwrite(f: &File, buf: &[u8], offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    let mut done = 0usize;
    while done < buf.len() {
        let n = f.seek_write(&buf[done..], offset + done as u64)?;
        if n == 0 {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        done += n;
    }
    Ok(())
}

/// Thiết bị là một file image (raw disk image, test). Sector mặc định 512.
pub struct FileDevice {
    file: File,
    sector_size: u32,
    size: u64,
}

impl FileDevice {
    pub fn open(path: &Path, writable: bool, sector_size: u32) -> Result<Self> {
        let file = OpenOptions::new().read(true).write(writable).open(path)?;
        let size = file.metadata()?.len();
        Ok(Self { file, sector_size, size })
    }
}

impl BlockDevice for FileDevice {
    fn sector_size(&self) -> u32 {
        self.sector_size
    }
    fn size(&self) -> u64 {
        self.size
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        check_io(self, offset, buf.len())?;
        Ok(pread(&self.file, buf, offset)?)
    }
    fn write_at(&self, offset: u64, buf: &[u8]) -> Result<()> {
        check_io(self, offset, buf.len())?;
        Ok(pwrite(&self.file, buf, offset)?)
    }
    fn flush(&self) -> Result<()> {
        Ok(self.file.sync_data()?)
    }
}

/// Tìm `\\.\PhysicalDriveN` có disk_id (GPT disk GUID / MBR signature) khớp.
/// Số thứ tự disk có thể khác nhau giữa Windows và WinPE, hoặc giữa các lần boot.
#[cfg(windows)]
pub fn find_physical_drive(disk_id: &str) -> Option<String> {
    (0..64).map(|n| format!(r"\\.\PhysicalDrive{n}")).find(|path| {
        open_device(path, false)
            .and_then(|dev| crate::table::read_identity(dev.as_ref()))
            .map(|(_, id)| id.eq_ignore_ascii_case(disk_id))
            .unwrap_or(false)
    })
}

#[cfg(not(windows))]
pub fn find_physical_drive(_disk_id: &str) -> Option<String> {
    None
}

/// Mở thiết bị theo đường dẫn. `\\.\PhysicalDriveN` → disk thật (chỉ Windows), còn lại → file image.
pub fn open_device(path: &str, writable: bool) -> Result<Box<dyn BlockDevice>> {
    #[cfg(windows)]
    {
        if path.starts_with(r"\\.\") || path.starts_with(r"\\?\") {
            return Ok(Box::new(crate::win::WinDevice::open(path, writable)?));
        }
    }
    Ok(Box::new(FileDevice::open(Path::new(path), writable, 512)?))
}
