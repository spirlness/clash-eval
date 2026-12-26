//! Assign each temporary process to a private job at creation, including -t.
//! A parent crash closes the last job handle. Never break out of an enclosing job.
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io,
    mem::{size_of, size_of_val},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::ExitStatusExt,
    },
    path::Path,
    process::ExitStatus,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::{JobObjects::*, Threading::*},
};

pub(super) struct Child {
    process: OwnedHandle,
    _job: OwnedHandle,
    pid: u32,
}
fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
impl Child {
    pub fn id(&self) -> u32 {
        self.pid
    }
    pub fn kill(&mut self) -> io::Result<()> {
        // SAFETY: the process handle is owned and live for the call.
        check(unsafe { TerminateProcess(self.process.as_raw_handle(), 1) })
    }
    fn poll(&self, ms: u32) -> io::Result<Option<ExitStatus>> {
        let h = self.process.as_raw_handle();
        // SAFETY: the handle remains owned and code points to an initialized u32.
        unsafe {
            match WaitForSingleObject(h, ms) {
                WAIT_TIMEOUT => Ok(None),
                WAIT_OBJECT_0 => {
                    let mut code = 0;
                    check(GetExitCodeProcess(h, &mut code))?;
                    Ok(Some(ExitStatus::from_raw(code)))
                }
                _ => Err(io::Error::last_os_error()),
            }
        }
    }
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.poll(0)
    }
    pub fn wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.poll(INFINITE)
    }
}

struct Attributes(Vec<usize>);
impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: constructed only after successful initialization, never resized.
        unsafe { DeleteProcThreadAttributeList(self.0.as_mut_ptr().cast()) }
    }
}

#[test]
fn paths_with_spaces_unicode_and_trailing_separator() {
    let args = [OsStr::new(r"C:\测试 目录\"), OsStr::new("-f")];
    let line = quoted(&args).unwrap();
    assert_eq!(
        String::from_utf16(&line[..line.len() - 1]).unwrap(),
        r#""C:\测试 目录\\" "-f""#
    );
    assert!(quoted(&[OsStr::new("broken\0path")]).is_err());
}
fn quoted(args: &[&OsStr]) -> io::Result<Vec<u16>> {
    let mut result = Vec::new();
    for arg in args {
        if !result.is_empty() {
            result.push(32);
        }
        result.push(34);
        let mut trailing = 0;
        for ch in arg.encode_wide() {
            if ch == 0 || ch == 34 {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid path"));
            }
            result.push(ch);
            trailing = if ch == 92 { trailing + 1 } else { 0 };
        }
        result.extend(std::iter::repeat_n(92, trailing));
        result.push(34);
    }
    result.push(0);
    Ok(result)
}

pub(super) fn spawn_core(
    exe: &str,
    dir: &Path,
    config: &Path,
    test: bool,
    output: &File,
) -> io::Result<Child> {
    let exe = OsString::from(exe);
    let mut args = vec![exe.as_os_str()];
    if test {
        args.push(OsStr::new("-t"));
    }
    args.extend([
        OsStr::new("-d"),
        dir.as_os_str(),
        OsStr::new("-f"),
        config.as_os_str(),
    ]);
    spawn_in_job(&args, output)
}

#[cfg(test)]
pub(super) fn spawn_for_test(args: &[&OsStr], output: &File) -> io::Result<Child> {
    spawn_in_job(args, output)
}

fn spawn_in_job(args: &[&OsStr], output: &File) -> io::Result<Child> {
    let mut line = quoted(args)?;
    let stdin = File::open("NUL")?;
    let stdout = output.try_clone()?;
    let stdio = [stdin.as_raw_handle(), stdout.as_raw_handle()];
    // SAFETY: private non-inheritable job, inherited handles explicitly allowlisted.
    // Both attribute arrays and the aligned backing store outlive CreateProcessW.
    // All acquired handles are transferred exactly once to OwnedHandle.
    unsafe {
        let raw = CreateJobObjectW(null(), null());
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = OwnedHandle::from_raw_handle(raw);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        check(SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of_val(&limits) as u32,
        ))?;
        for h in stdio {
            check(SetHandleInformation(
                h,
                HANDLE_FLAG_INHERIT,
                HANDLE_FLAG_INHERIT,
            ))?;
        }
        let mut size = 0;
        InitializeProcThreadAttributeList(null_mut(), 2, 0, &mut size);
        if size == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut storage = vec![0usize; size.div_ceil(size_of::<usize>())];
        let list = storage.as_mut_ptr().cast();
        check(InitializeProcThreadAttributeList(list, 2, 0, &mut size))?;
        let _attributes = Attributes(storage);
        let jobs = [raw];
        for (key, handles) in [
            (PROC_THREAD_ATTRIBUTE_JOB_LIST, &jobs[..]),
            (PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &stdio[..]),
        ] {
            check(UpdateProcThreadAttribute(
                list,
                0,
                key as usize,
                handles.as_ptr().cast(),
                std::mem::size_of_val(handles),
                null_mut(),
                null(),
            ))?;
        }
        let mut si = STARTUPINFOEXW::default();
        si.StartupInfo.cb = size_of_val(&si) as u32;
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.StartupInfo.hStdInput = stdio[0];
        si.StartupInfo.hStdOutput = stdio[1];
        si.StartupInfo.hStdError = stdio[1];
        si.lpAttributeList = list;
        let mut pi = PROCESS_INFORMATION::default();
        if let Err(err) = check(CreateProcessW(
            null(),
            line.as_mut_ptr(),
            null(),
            null(),
            1,
            CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT,
            null(),
            null(),
            &si.StartupInfo,
            &mut pi,
        )) {
            if err.raw_os_error() == Some(5) {
                let mut in_job = 0;
                if IsProcessInJob(GetCurrentProcess(), null_mut(), &mut in_job) != 0 && in_job != 0
                {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("外层作业对象不允许嵌套子进程作业：{err}"),
                    ));
                }
            }
            return Err(err);
        }
        drop(OwnedHandle::from_raw_handle(pi.hThread));
        Ok(Child {
            process: OwnedHandle::from_raw_handle(pi.hProcess),
            _job: job,
            pid: pi.dwProcessId,
        })
    }
}
