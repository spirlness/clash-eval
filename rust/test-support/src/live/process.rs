//! Local Windows process checks. Use the owning PID before sending any sandbox secret.
use anyhow::{ensure, Context, Result};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io,
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
    process::{Child, Command, Stdio},
};
use windows_sys::Win32::{
    Foundation::{ERROR_INSUFFICIENT_BUFFER, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
    },
    Networking::WinSock::AF_INET,
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        },
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
        Threading::{
            OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
        },
    },
};

pub struct Running(pub Child);

impl Running {
    // Wake immediately at exit so the 200 ms sampling interval does not bias
    // the strict 420 s wall-clock gate.
    pub fn wait_for_sample(&self) -> io::Result<()> {
        // SAFETY: the Child owns this process handle for the whole wait.
        match unsafe { WaitForSingleObject(self.0.as_raw_handle(), 200) } {
            WAIT_OBJECT_0 | WAIT_TIMEOUT => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }

    pub fn start(command: &mut Command, log: &Path) -> Result<Self> {
        let output = File::create(log)?;
        let child = command
            .stdin(Stdio::null())
            .stdout(output.try_clone()?)
            .stderr(output)
            .spawn()?;
        Ok(Self(child))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

pub fn owns_listener(pid: u32, port: u16) -> Result<bool> {
    let mut table = vec![0u32; 1024];
    loop {
        let mut bytes = u32::try_from(table.len() * 4)?;
        // SAFETY: u32 alignment matches both the header and each IPv4 row.
        // GetExtendedTcpTable receives the full capacity in bytes.
        let rc = unsafe {
            GetExtendedTcpTable(
                table.as_mut_ptr().cast(),
                &mut bytes,
                0,
                AF_INET.into(),
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if rc == ERROR_INSUFFICIENT_BUFFER {
            table.resize((bytes as usize).div_ceil(4), 0);
            continue;
        }
        ensure!(
            rc == 0,
            "cannot check sandbox port owner (GetExtendedTcpTable returned {rc})"
        );
        let count = table[0] as usize;
        ensure!(
            count <= (table.len() - 1) * 4 / size_of::<MIB_TCPROW_OWNER_PID>(),
            "invalid TCP table"
        );
        // SAFETY: the validated count fits the initialized, aligned storage above.
        let rows = unsafe {
            std::slice::from_raw_parts(table[1..].as_ptr().cast::<MIB_TCPROW_OWNER_PID>(), count)
        };
        return Ok(rows.iter().any(|row| {
            row.dwOwningPid == pid
                && row.dwLocalAddr.to_ne_bytes() == [127, 0, 0, 1]
                && u16::from_be(row.dwLocalPort as u16) == port
        }));
    }
}

fn descendants(root: u32) -> io::Result<HashSet<u32>> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    // SAFETY: the snapshot is owned for the entire enumeration, and dwSize
    // matches the writable PROCESSENTRY32W passed to each call.
    unsafe {
        let raw = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let snapshot = OwnedHandle::from_raw_handle(raw);
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snapshot.as_raw_handle(), &mut entry) == 0 {
            return Err(io::Error::last_os_error());
        }
        loop {
            children
                .entry(entry.th32ParentProcessID)
                .or_default()
                .push(entry.th32ProcessID);
            if Process32NextW(snapshot.as_raw_handle(), &mut entry) == 0 {
                break;
            }
        }
    }
    let mut pending = vec![root];
    let mut seen = HashSet::new();
    while let Some(pid) = pending.pop() {
        if seen.insert(pid) {
            pending.extend(children.remove(&pid).unwrap_or_default());
        }
    }
    Ok(seen)
}

fn working_set(pid: u32) -> Option<usize> {
    // SAFETY: own only the query handle returned by OpenProcess. A process may
    // exit between snapshot and query, in which case the sample is skipped.
    unsafe {
        let raw = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, 0, pid);
        if raw.is_null() {
            return None;
        }
        let handle = OwnedHandle::from_raw_handle(raw);
        let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        let mut info = PROCESS_MEMORY_COUNTERS {
            cb: size,
            ..Default::default()
        };
        (GetProcessMemoryInfo(handle.as_raw_handle(), &mut info, size) != 0)
            .then_some(info.WorkingSetSize)
    }
}

pub fn tree_rss(root: u32, sandbox: u32) -> Result<usize> {
    let mut pids = descendants(root)?;
    pids.insert(sandbox);
    pids.into_iter()
        .map(working_set)
        .sum::<Option<usize>>()
        .context("process ended during memory sampling")
}

#[test]
fn checks_actual_listener_and_process_memory() -> Result<()> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    let pid = std::process::id();
    let port = listener.local_addr()?.port();
    assert!(owns_listener(pid, port)?);
    assert!(!owns_listener(0, port)?);
    assert!(tree_rss(pid, pid)? > 0);
    Ok(())
}
