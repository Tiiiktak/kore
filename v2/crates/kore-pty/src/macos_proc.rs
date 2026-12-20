//! Native macOS process inspection via `sysctl(CTL_KERN, KERN_PROCARGS2, pid)` and
//! `libproc` (`proc_pidinfo`, `proc_pidpath`, `proc_listchildpids`) + `getpwuid_r`.
//!
//! Zero subprocesses; runs natively on macOS for OSC 7577 verification and `kore.terminal.process`.

use std::collections::BTreeMap;
use std::ffi::{CStr, OsStr};
use std::mem::{size_of, zeroed};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr;

use kore_proto::terminal_event::ProcessOwner;

const PROC_PIDTBSDINFO: libc::c_int = 3;
const PROC_PIDVNODEPATHINFO: libc::c_int = 9;
const PROC_PIDPATHINFO_MAXSIZE: usize = 4096;

extern "C" {
    fn proc_pidinfo(
        pid: libc::c_int,
        flavor: libc::c_int,
        arg: u64,
        buffer: *mut libc::c_void,
        buffersize: libc::c_int,
    ) -> libc::c_int;

    fn proc_pidpath(
        pid: libc::c_int,
        buffer: *mut libc::c_void,
        buffersize: u32,
    ) -> libc::c_int;

    fn proc_listchildpids(
        ppid: libc::c_int,
        buffer: *mut libc::c_void,
        buffersize: libc::c_int,
    ) -> libc::c_int;
}

/// Read `proc_bsdinfo` for `pid` via `proc_pidinfo(PROC_PIDTBSDINFO)`.
pub fn read_bsdinfo(pid: u32) -> Option<libc::proc_bsdinfo> {
    if pid == 0 {
        return None;
    }
    let mut info: libc::proc_bsdinfo = unsafe { zeroed() };
    let ret = unsafe {
        proc_pidinfo(
            pid as libc::c_int,
            PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size_of::<libc::proc_bsdinfo>() as libc::c_int,
        )
    };
    if ret as usize == size_of::<libc::proc_bsdinfo>() {
        Some(info)
    } else {
        None
    }
}

/// Read parent PID (`pbi_ppid`) for `pid` on macOS.
pub fn read_ppid(pid: u32) -> Option<u32> {
    let info = read_bsdinfo(pid)?;
    Some(info.pbi_ppid)
}

/// Read user ID (`pbi_uid`) for `pid` on macOS.
pub fn read_uid(pid: u32) -> Option<u32> {
    let info = read_bsdinfo(pid)?;
    Some(info.pbi_uid)
}

/// Resolve Unix UID to username via `getpwuid_r`.
pub fn username_for_uid(uid: u32) -> Option<String> {
    let mut pwd: libc::passwd = unsafe { zeroed() };
    let mut buf = vec![0u8; 4096];
    let mut result: *mut libc::passwd = ptr::null_mut();
    let rc = unsafe {
        libc::getpwuid_r(
            uid as libc::uid_t,
            &mut pwd,
            buf.as_mut_ptr().cast(),
            buf.len(),
            &mut result,
        )
    };
    if rc == 0 && !result.is_null() && !pwd.pw_name.is_null() {
        let name = unsafe { CStr::from_ptr(pwd.pw_name) }
            .to_string_lossy()
            .into_owned();
        if !name.is_empty() {
            return Some(name);
        }
    }
    None
}

/// Read full executable path via `proc_pidpath`.
pub fn read_pidpath(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let mut buf = vec![0u8; PROC_PIDPATHINFO_MAXSIZE];
    let ret = unsafe {
        proc_pidpath(
            pid as libc::c_int,
            buf.as_mut_ptr().cast(),
            buf.len() as u32,
        )
    };
    if ret > 0 {
        let slice = &buf[..(ret as usize).min(buf.len())];
        Some(String::from_utf8_lossy(slice).into_owned())
    } else {
        None
    }
}

/// Read short process name (`pbi_name` / `pbi_comm` / basename of `proc_pidpath`).
pub fn read_comm(pid: u32) -> String {
    if let Some(info) = read_bsdinfo(pid) {
        let name_bytes: Vec<u8> = info
            .pbi_name
            .iter()
            .take_while(|&&c| c != 0)
            .map(|&c| c as u8)
            .collect();
        if !name_bytes.is_empty() {
            return String::from_utf8_lossy(&name_bytes).into_owned();
        }
        let comm_bytes: Vec<u8> = info
            .pbi_comm
            .iter()
            .take_while(|&&c| c != 0)
            .map(|&c| c as u8)
            .collect();
        if !comm_bytes.is_empty() {
            return String::from_utf8_lossy(&comm_bytes).into_owned();
        }
    }
    read_pidpath(pid)
        .and_then(|p| {
            Path::new(&p)
                .file_name()
                .and_then(|n| n.to_str())
                .map(ToString::to_string)
        })
        .unwrap_or_default()
}

/// Read `ProcessOwner { pid, name }` on macOS.
pub fn read_owner(pid: u32) -> Option<ProcessOwner> {
    if pid == 0 {
        return None;
    }
    let name = read_comm(pid);
    if name.is_empty() && read_bsdinfo(pid).is_none() {
        return None;
    }
    Some(ProcessOwner { pid, name })
}

/// Read current working directory via `proc_pidinfo(PROC_PIDVNODEPATHINFO)`.
pub fn read_cwd(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let mut vpi: libc::proc_vnodepathinfo = unsafe { zeroed() };
    let ret = unsafe {
        proc_pidinfo(
            pid as libc::c_int,
            PROC_PIDVNODEPATHINFO,
            0,
            (&mut vpi as *mut libc::proc_vnodepathinfo).cast(),
            size_of::<libc::proc_vnodepathinfo>() as libc::c_int,
        )
    };
    if ret as usize != size_of::<libc::proc_vnodepathinfo>() {
        return None;
    }
    let bytes: Vec<u8> = vpi
        .pvi_cdir
        .vip_path
        .iter()
        .flatten()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    if bytes.is_empty() {
        None
    } else {
        Some(OsStr::from_bytes(&bytes).to_string_lossy().into_owned())
    }
}

/// Read immediate child PIDs of `ppid` via `proc_listchildpids`.
pub fn list_child_pids(ppid: u32) -> Vec<u32> {
    if ppid == 0 {
        return Vec::new();
    }
    let mut pids = vec![0 as libc::pid_t; 128];
    let bytes = unsafe {
        proc_listchildpids(
            ppid as libc::c_int,
            pids.as_mut_ptr().cast(),
            (pids.len() * size_of::<libc::pid_t>()) as libc::c_int,
        )
    };
    if bytes <= 0 {
        return Vec::new();
    }
    let count = (bytes as usize / size_of::<libc::pid_t>()).min(pids.len());
    pids[..count]
        .iter()
        .filter_map(|&p| (p > 1).then_some(p as u32))
        .collect()
}

/// Read raw `KERN_PROCARGS2` buffer and split into `(argv, env)`.
pub fn read_procargs2(pid: u32) -> Option<(Vec<String>, BTreeMap<String, String>)> {
    if pid == 0 {
        return None;
    }
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as libc::c_int];
    let mut size: libc::size_t = 0;
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            ptr::null_mut(),
            &mut size,
            ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || size < size_of::<libc::c_int>() {
        return None;
    }
    // Add modest headroom in case args grow slightly between calls.
    let alloc = size.saturating_add(1024).min(1024 * 1024);
    let mut buf = vec![0u8; alloc];
    let mut actual = buf.len();
    let rc2 = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            buf.as_mut_ptr().cast(),
            &mut actual,
            ptr::null_mut(),
            0,
        )
    };
    if rc2 != 0 || actual < size_of::<libc::c_int>() {
        return None;
    }
    buf.truncate(actual);

    let argc = i32::from_ne_bytes(buf[0..4].try_into().ok()?);
    if argc <= 0 || argc > 65_536 {
        return None;
    }
    let mut pos = 4usize;

    // 1. Skip exec_path (NUL-terminated).
    while pos < buf.len() && buf[pos] != 0 {
        pos += 1;
    }
    // 2. Skip NUL padding between exec_path and argv[0].
    while pos < buf.len() && buf[pos] == 0 {
        pos += 1;
    }

    // 3. Read `argc` NUL-terminated argv strings.
    let mut argv = Vec::with_capacity(argc as usize);
    for _ in 0..argc {
        if pos >= buf.len() {
            break;
        }
        let start = pos;
        while pos < buf.len() && buf[pos] != 0 {
            pos += 1;
        }
        argv.push(String::from_utf8_lossy(&buf[start..pos]).into_owned());
        if pos < buf.len() {
            pos += 1; // skip trailing NUL
        }
    }

    // 4. Skip any padding NULs before envp, then read `KEY=VALUE` entries until empty string / end.
    while pos < buf.len() && buf[pos] == 0 {
        pos += 1;
    }
    let mut env = BTreeMap::new();
    while pos < buf.len() {
        let start = pos;
        while pos < buf.len() && buf[pos] != 0 {
            pos += 1;
        }
        if pos == start {
            break;
        }
        let entry = String::from_utf8_lossy(&buf[start..pos]);
        if let Some((k, v)) = entry.split_once('=') {
            if !k.is_empty() {
                env.insert(k.to_string(), v.to_string());
            }
        }
        if pos < buf.len() {
            pos += 1;
        }
    }

    if argv.is_empty() {
        None
    } else {
        Some((argv, env))
    }
}

/// Verify on macOS that `pid` is `root_pid` or a descendant of `root_pid` via `pbi_ppid` walk.
pub fn is_pid_in_tree(pid: u32, root_pid: u32) -> bool {
    if pid == 0 || root_pid == 0 {
        return false;
    }
    if pid == root_pid {
        return true;
    }
    let mut cur = pid;
    for _ in 0..64 {
        let Some(ppid) = read_ppid(cur) else {
            return false;
        };
        if ppid == 0 || ppid == cur {
            return false;
        }
        if ppid == root_pid {
            return true;
        }
        cur = ppid;
    }
    false
}
