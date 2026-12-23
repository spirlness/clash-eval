//! Serialize CLI commands that can change the live Clash controller or recover its files.

use anyhow::{bail, Context, Result};

const BUSY: &str = "另一个 cnodes 进程正在维护 Clash，请等它结束后重试";

#[cfg(windows)]
pub struct MaintenanceLock(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl MaintenanceLock {
    pub fn acquire() -> Result<Self> {
        use windows_sys::Win32::Foundation::{
            CloseHandle, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
        };
        use windows_sys::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};

        // The scheduler and a manual CLI can run in different Windows sessions.
        let name: Vec<u16> = "Global\\clash-eval-cnodes-maintenance\0"
            .encode_utf16()
            .collect();
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error()).context("无法打开 cnodes 维护互斥锁");
        }
        match unsafe { WaitForSingleObject(handle, 0) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Self(handle)),
            result => {
                let error = std::io::Error::last_os_error();
                unsafe { CloseHandle(handle) };
                if result == WAIT_TIMEOUT {
                    bail!(BUSY);
                }
                Err(error).context("无法获取 cnodes 维护互斥锁")
            }
        }
    }
}

#[cfg(windows)]
impl Drop for MaintenanceLock {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::ReleaseMutex;

        unsafe {
            ReleaseMutex(self.0);
            CloseHandle(self.0);
        }
    }
}

#[cfg(unix)]
pub struct MaintenanceLock {
    _file: std::fs::File,
}

#[cfg(unix)]
impl MaintenanceLock {
    pub fn acquire() -> Result<Self> {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::OpenOptionsExt;

        let uid = unsafe { libc::geteuid() };
        let base_dir = std::env::var_os("XDG_RUNTIME_DIR")
            .map(std::path::PathBuf::from)
            .filter(|dir| dir.is_dir())
            .unwrap_or_else(std::env::temp_dir);
        let path = base_dir.join(format!("clash-eval-cnodes-{uid}.lock"));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .context("无法打开 cnodes 维护锁文件")?;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::WouldBlock {
                bail!(BUSY);
            }
            return Err(error).context("无法获取 cnodes 维护锁");
        }
        Ok(Self { _file: file })
    }
}
