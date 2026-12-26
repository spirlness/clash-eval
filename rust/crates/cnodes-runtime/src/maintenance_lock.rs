//! Serialize CLI commands that can change the live Clash controller or recover its files.

use anyhow::{bail, Context, Result};

const BUSY: cnodes_domain::result::Failure = cnodes_domain::result::Failure::Busy;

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
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

        let uid = unsafe { libc::geteuid() };
        // 同一用户的交互终端与守护服务可能有不同的 XDG_RUNTIME_DIR 和 TMPDIR。
        let path = std::path::Path::new("/tmp").join(format!("clash-eval-cnodes-{uid}.lock"));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .context("无法打开 cnodes 维护锁文件")?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.uid() != uid {
            bail!("维护锁必须是当前用户拥有的普通文件");
        }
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

#[cfg(all(test, unix))]
#[test]
fn lock_is_shared_across_session_directories() {
    const PROBE: &str = "CNODES_TEST_LOCK_CHILD";
    if std::env::var_os(PROBE).is_some() {
        let err = MaintenanceLock::acquire()
            .err()
            .expect("子进程不应取得维护锁");
        assert_eq!(err.to_string(), BUSY.to_string());
        return;
    }
    let _guard = MaintenanceLock::acquire().unwrap();
    let other = tempfile::tempdir().unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "maintenance_lock::lock_is_shared_across_session_directories",
        ])
        .env(PROBE, "1")
        .env("XDG_RUNTIME_DIR", other.path())
        .env("TMPDIR", other.path())
        .status()
        .unwrap();
    assert!(status.success());
}
