use std::fs::File;
use std::io;

/// Mark an open writable file as sparse when required by the platform (Windows NTFS).
/// On Unix-like filesystems, seeking past EOF creates sparse holes automatically.
#[cfg(windows)]
pub fn enable_sparse(file: &File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;

    let handle = file.as_raw_handle() as HANDLE;
    let mut bytes_returned: u32 = 0;

    // SAFETY: `handle` is borrowed from a valid open `File`; `FSCTL_SET_SPARSE` takes no input/output buffers.
    let ok = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_SET_SPARSE,
            null(),
            0,
            null_mut(),
            0,
            &mut bytes_returned,
            null_mut(),
        )
    };

    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
pub fn enable_sparse(_file: &File) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Seek, SeekFrom};

    use super::*;

    #[test]
    fn enable_sparse_and_seek_reads_zeros() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sparse_test.bin");
        let mut file = File::options()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .open(&path)
            .unwrap();

        enable_sparse(&file).unwrap();
        file.set_len(1024 * 1024).unwrap();
        file.seek(SeekFrom::Start(512 * 1024)).unwrap();

        let mut buf = [0xFFu8; 64];
        file.read_exact(&mut buf).unwrap();
        assert!(buf.iter().all(|&b| b == 0));
    }
}
