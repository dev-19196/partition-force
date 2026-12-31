//! Disk vật lý trên Windows: \\.\PhysicalDriveN, I/O không cache + write-through.
//! Khai báo kernel32 trực tiếp để không phụ thuộc phiên bản crate `windows`.

use crate::device::{check_io, pread, pwrite, AlignedBuf, BlockDevice, IO_ALIGN};
use crate::error::Result;
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;

const FILE_SHARE_READ: u32 = 0x1;
const FILE_SHARE_WRITE: u32 = 0x2;
const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
const FILE_FLAG_WRITE_THROUGH: u32 = 0x8000_0000;

// CTL_CODE(IOCTL_DISK_BASE = 7, fn, METHOD_BUFFERED, access)
const IOCTL_DISK_GET_DRIVE_GEOMETRY_EX: u32 = 0x0007_00A0;
const IOCTL_DISK_GET_LENGTH_INFO: u32 = 0x0007_405C;
const IOCTL_DISK_UPDATE_PROPERTIES: u32 = 0x0007_0140;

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
}

pub struct WinDevice {
    file: File,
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

        Ok(Self { file, sector_size, size })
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

    fn refresh_os_view(&self) -> Result<()> {
        ioctl(&self.file, IOCTL_DISK_UPDATE_PROPERTIES, &mut [])?;
        Ok(())
    }
}
