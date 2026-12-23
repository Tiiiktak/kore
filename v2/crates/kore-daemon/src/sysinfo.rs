//! Pure-Rust host system telemetry on both Linux (`/proc/*`, `statvfs`) and macOS
//! (`getloadavg`, `sysctlbyname`, Mach `host_statistics`/`host_statistics64`, `statvfs`,
//! `lsof`), plus optional `nvidia-smi` GPU reporting.

use std::collections::HashMap;
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

#[cfg(not(target_os = "macos"))]
use std::fs;

use kore_proto::APP_VERSION;
use serde::Serialize;

static LAST_CPU_SAMPLE: Mutex<Option<(u64, u64)>> = Mutex::new(None);

#[derive(Debug, Clone, Serialize)]
pub struct GpuMetric {
    pub util: u32,
    pub mem_used: u32,
    pub mem_total: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct NodeMetrics {
    pub load1: f64,
    pub load5: f64,
    pub load15: f64,
    pub cpus: usize,
    pub cpu_percent: f64,
    pub mem_total_kb: u64,
    pub mem_avail_kb: u64,
    pub mem_used_kb: u64,
    pub mem_percent: f64,
    pub disk_used_kb: u64,
    pub disk_total_kb: u64,
    pub disk_percent: f64,
    pub uptime_s: u64,
    pub gpus: Vec<GpuMetric>,
    pub kore_version: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PortInfo {
    pub port: u16,
    pub bind: String,
    pub host: String,
    pub process: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
}

fn round1(v: f64) -> f64 {
    if !v.is_finite() {
        return 0.0;
    }
    (v * 10.0).round() / 10.0
}

pub fn collect_local_metrics(include_gpu: bool) -> NodeMetrics {
    let (load1, load5, load15) = read_loadavg();
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let cpu_percent = read_cpu_percent(load1, cpus);
    let (mem_total_kb, mem_avail_kb) = read_meminfo();
    let mem_used_kb = mem_total_kb.saturating_sub(mem_avail_kb);
    let mem_percent = if mem_total_kb > 0 {
        round1(((mem_used_kb as f64) / (mem_total_kb as f64) * 100.0).clamp(0.0, 100.0))
    } else {
        0.0
    };
    let (disk_used_kb, disk_total_kb) = read_disk_kb("/");
    let disk_percent = if disk_total_kb > 0 {
        round1(((disk_used_kb as f64) / (disk_total_kb as f64) * 100.0).clamp(0.0, 100.0))
    } else {
        0.0
    };
    let uptime_s = read_uptime_s();
    let gpus = if include_gpu { read_gpus() } else { Vec::new() };

    NodeMetrics {
        load1,
        load5,
        load15,
        cpus,
        cpu_percent,
        mem_total_kb,
        mem_avail_kb,
        mem_used_kb,
        mem_percent,
        disk_used_kb,
        disk_total_kb,
        disk_percent,
        uptime_s,
        gpus,
        kore_version: APP_VERSION.to_string(),
    }
}

#[cfg(target_os = "macos")]
mod macos_mach {
    pub const HOST_CPU_LOAD_INFO: i32 = 3;
    pub const HOST_VM_INFO64: i32 = 4;

    #[repr(C)]
    #[derive(Default)]
    pub struct HostCpuLoadInfo {
        pub cpu_ticks: [u32; 4], // user, system, idle, nice
    }

    /// Stable rev1 subset of `<mach/vm_statistics.h>` `struct vm_statistics64`
    /// (`HOST_VM_INFO64_REV1_COUNT = 38` `integer_t` units = 152 bytes).
    #[repr(C)]
    #[derive(Default)]
    pub struct VmStatistics64Rev1 {
        pub free_count: u32,
        pub active_count: u32,
        pub inactive_count: u32,
        pub wire_count: u32,
        pub zero_fill_count: u64,
        pub reactivations: u64,
        pub pageins: u64,
        pub pageouts: u64,
        pub faults: u64,
        pub cow_faults: u64,
        pub lookups: u64,
        pub hits: u64,
        pub purges: u64,
        pub purgeable_count: u32,
        pub speculative_count: u32,
        pub decompressions: u64,
        pub compressions: u64,
        pub swapins: u64,
        pub swapouts: u64,
        pub compressor_page_count: u32,
        pub throttled_count: u32,
        pub external_page_count: u32,
        pub internal_page_count: u32,
        pub total_uncompressed_pages_in_compressor: u64,
    }

    extern "C" {
        pub fn mach_host_self() -> u32;
        pub fn host_statistics(
            host_priv: u32,
            flavor: i32,
            host_info_out: *mut i32,
            host_info_out_cnt: *mut u32,
        ) -> i32;
        pub fn host_statistics64(
            host_priv: u32,
            flavor: i32,
            host_info_out: *mut i32,
            host_info_out_cnt: *mut u32,
        ) -> i32;
    }
}

fn read_loadavg() -> (f64, f64, f64) {
    #[cfg(target_os = "macos")]
    {
        let mut avg = [0.0f64; 3];
        let rc = unsafe { libc::getloadavg(avg.as_mut_ptr(), 3) };
        if rc == 3 {
            return (avg[0], avg[1], avg[2]);
        }
        (0.0, 0.0, 0.0)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let Ok(s) = fs::read_to_string("/proc/loadavg") else {
            return (0.0, 0.0, 0.0);
        };
        let mut it = s.split_whitespace();
        let l1 = it.next().and_then(|v| v.parse().ok()).unwrap_or(0.0);
        let l5 = it.next().and_then(|v| v.parse().ok()).unwrap_or(0.0);
        let l15 = it.next().and_then(|v| v.parse().ok()).unwrap_or(0.0);
        (l1, l5, l15)
    }
}

fn read_cpu_ticks() -> Option<(u64, u64)> {
    #[cfg(target_os = "macos")]
    {
        let mut info = macos_mach::HostCpuLoadInfo::default();
        let mut count = (std::mem::size_of::<macos_mach::HostCpuLoadInfo>()
            / std::mem::size_of::<i32>()) as u32;
        let rc = unsafe {
            macos_mach::host_statistics(
                macos_mach::mach_host_self(),
                macos_mach::HOST_CPU_LOAD_INFO,
                (&mut info as *mut macos_mach::HostCpuLoadInfo).cast::<i32>(),
                &mut count,
            )
        };
        if rc != 0 {
            return None;
        }
        let user = u64::from(info.cpu_ticks[0]);
        let sys = u64::from(info.cpu_ticks[1]);
        let idle = u64::from(info.cpu_ticks[2]);
        let nice = u64::from(info.cpu_ticks[3]);
        Some((user + sys + idle + nice, idle))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let txt = fs::read_to_string("/proc/stat").ok()?;
        let line = txt.lines().find(|l| l.starts_with("cpu "))?;
        let vals: Vec<u64> = line
            .split_whitespace()
            .skip(1)
            .filter_map(|v| v.parse::<u64>().ok())
            .collect();
        if vals.len() < 4 {
            return None;
        }
        let total: u64 = vals.iter().copied().sum();
        let idle = vals[3].saturating_add(vals.get(4).copied().unwrap_or(0));
        Some((total, idle))
    }
}

fn read_cpu_percent(load1: f64, cpus: usize) -> f64 {
    let fallback = round1((load1 / (cpus.max(1) as f64) * 100.0).clamp(0.0, 100.0));
    let Some(s1) = read_cpu_ticks() else {
        return fallback;
    };
    let prev = {
        let mut guard = LAST_CPU_SAMPLE.lock().unwrap_or_else(|e| e.into_inner());
        let old = *guard;
        if old.is_some() {
            *guard = Some(s1);
        }
        old
    };
    let (base, curr) = match prev {
        Some(p) if s1.0 > p.0 => (p, s1),
        _ => {
            std::thread::sleep(Duration::from_millis(25));
            let s2 = read_cpu_ticks().unwrap_or(s1);
            let mut guard = LAST_CPU_SAMPLE.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(s2);
            (s1, s2)
        }
    };
    let dt = curr.0.saturating_sub(base.0);
    if dt == 0 {
        return fallback;
    }
    let di = curr.1.saturating_sub(base.1).min(dt);
    let busy = dt.saturating_sub(di);
    round1(((busy as f64) / (dt as f64) * 100.0).clamp(0.0, 100.0))
}

fn read_meminfo() -> (u64, u64) {
    #[cfg(target_os = "macos")]
    {
        let mut memsize: u64 = 0;
        let mut len = std::mem::size_of::<u64>();
        let rc_total = unsafe {
            libc::sysctlbyname(
                c"hw.memsize".as_ptr(),
                (&mut memsize as *mut u64).cast::<libc::c_void>(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc_total != 0 || memsize == 0 {
            return (0, 0);
        }
        let total_kb = memsize / 1024;
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let page_bytes = if page_size > 0 { page_size as u64 } else { 4096 };

        let mut vm = macos_mach::VmStatistics64Rev1::default();
        let mut count = (std::mem::size_of::<macos_mach::VmStatistics64Rev1>()
            / std::mem::size_of::<i32>()) as u32;
        let rc_vm = unsafe {
            macos_mach::host_statistics64(
                macos_mach::mach_host_self(),
                macos_mach::HOST_VM_INFO64,
                (&mut vm as *mut macos_mach::VmStatistics64Rev1).cast::<i32>(),
                &mut count,
            )
        };
        if rc_vm != 0 {
            return (total_kb, 0);
        }
        // Activity Monitor formula: App Memory (internal - purgeable) + Wired + Compressed.
        let app_pages = u64::from(vm.internal_page_count).saturating_sub(u64::from(vm.purgeable_count));
        let used_pages = app_pages
            .saturating_add(u64::from(vm.wire_count))
            .saturating_add(u64::from(vm.compressor_page_count));
        let used_kb = used_pages.saturating_mul(page_bytes) / 1024;
        let avail_kb = if used_kb > 0 {
            total_kb.saturating_sub(used_kb)
        } else {
            let free_pages = u64::from(vm.free_count)
                .saturating_add(u64::from(vm.inactive_count))
                .saturating_add(u64::from(vm.purgeable_count));
            (free_pages.saturating_mul(page_bytes) / 1024).min(total_kb)
        };
        (total_kb, avail_kb)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let Ok(s) = fs::read_to_string("/proc/meminfo") else {
            return (0, 0);
        };
        let mut total = 0u64;
        let mut avail = None;
        let mut free = 0u64;
        let mut buffers = 0u64;
        let mut cached = 0u64;
        for line in s.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                total = rest.split_whitespace().next().and_then(|v| v.parse().ok()).unwrap_or(0);
            } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                avail = rest.split_whitespace().next().and_then(|v| v.parse().ok());
            } else if let Some(rest) = line.strip_prefix("MemFree:") {
                free = rest.split_whitespace().next().and_then(|v| v.parse().ok()).unwrap_or(0);
            } else if let Some(rest) = line.strip_prefix("Buffers:") {
                buffers = rest.split_whitespace().next().and_then(|v| v.parse().ok()).unwrap_or(0);
            } else if let Some(rest) = line.strip_prefix("Cached:") {
                cached = rest.split_whitespace().next().and_then(|v| v.parse().ok()).unwrap_or(0);
            }
        }
        let avail_kb = avail.unwrap_or_else(|| free.saturating_add(buffers).saturating_add(cached)).min(total);
        (total, avail_kb)
    }
}

fn read_uptime_s() -> u64 {
    #[cfg(target_os = "macos")]
    {
        let mut tv: libc::timeval = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::timeval>();
        let rc = unsafe {
            libc::sysctlbyname(
                c"kern.boottime".as_ptr(),
                (&mut tv as *mut libc::timeval).cast::<libc::c_void>(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc == 0 && tv.tv_sec > 0 {
            crate::share_store::unix_now().saturating_sub(tv.tv_sec as u64)
        } else {
            0
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        fs::read_to_string("/proc/uptime")
            .ok()
            .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
            .map(|secs| secs.max(0.0) as u64)
            .unwrap_or(0)
    }
}

fn read_disk_kb(path: &str) -> (u64, u64) {
    let Ok(cpath) = std::ffi::CString::new(path) else {
        return (0, 0);
    };
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(cpath.as_ptr(), &mut st) };
    if rc != 0 {
        return (0, 0);
    }
    let frsize = if st.f_frsize > 0 {
        st.f_frsize as u64
    } else {
        st.f_bsize as u64
    };
    let total_kb = (st.f_blocks as u64).saturating_mul(frsize) / 1024;
    let free_kb = (st.f_bavail as u64).saturating_mul(frsize) / 1024;
    (total_kb.saturating_sub(free_kb), total_kb)
}

fn read_gpus() -> Vec<GpuMetric> {
    let Ok(out) = Command::new("nvidia-smi")
        .args([
            "--query-gpu=utilization.gpu,memory.used,memory.total",
            "--format=csv,noheader,nounits",
        ])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let parts: Vec<&str> = line.split(',').map(str::trim).collect();
            if parts.len() < 3 {
                return None;
            }
            Some(GpuMetric {
                util: parts[0].parse().ok()?,
                mem_used: parts[1].parse().ok()?,
                mem_total: parts[2].parse().ok()?,
            })
        })
        .collect()
}

#[cfg(not(target_os = "macos"))]
fn map_socket_inodes(needed: &std::collections::HashSet<u64>) -> HashMap<u64, (u32, String)> {
    let mut out = HashMap::new();
    if needed.is_empty() {
        return out;
    }
    let Ok(procs) = fs::read_dir("/proc") else { return out };
    for ent in procs.flatten() {
        if out.len() >= needed.len() {
            break;
        }
        let fname = ent.file_name();
        let Ok(pid) = fname.to_string_lossy().parse::<u32>() else { continue };
        let fd_dir = ent.path().join("fd");
        let Ok(fds) = fs::read_dir(&fd_dir) else { continue };
        let mut comm: Option<String> = None;
        for f in fds.flatten().take(512) {
            if let Ok(link) = fs::read_link(f.path()) {
                let s = link.to_string_lossy();
                if let Some(rest) = s.strip_prefix("socket:[").and_then(|r| r.strip_suffix(']')) {
                    if let Ok(ino) = rest.parse::<u64>() {
                        if !needed.contains(&ino) {
                            continue;
                        }
                        let name = comm.get_or_insert_with(|| {
                            fs::read_to_string(ent.path().join("comm"))
                                .map(|c| c.trim().to_string())
                                .unwrap_or_else(|_| "proc".into())
                        });
                        out.insert(ino, (pid, name.clone()));
                        if out.len() >= needed.len() {
                            return out;
                        }
                    }
                }
            }
        }
    }
    out
}

/// Scan `/proc/net/tcp` and `/proc/net/tcp6` for local TCP LISTEN sockets (`st == 0A`) with PID/process.
pub fn list_listening_ports() -> Vec<PortInfo> {
    #[cfg(target_os = "macos")]
    {
        return list_listening_ports_macos();
    }
    #[cfg(not(target_os = "macos"))]
    {
        let mut raw_entries: Vec<(u16, String, u64)> = Vec::new();
        let mut needed_inodes: std::collections::HashSet<u64> = std::collections::HashSet::new();
        for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
            let Ok(txt) = fs::read_to_string(path) else { continue };
            for line in txt.lines().skip(1) {
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() < 10 || cols[3] != "0A" {
                    continue;
                }
                let Some((ip_hex, port_hex)) = cols[1].split_once(':') else { continue };
                let Ok(port) = u16::from_str_radix(port_hex, 16) else { continue };
                let inode = cols[9].parse::<u64>().unwrap_or(0);
                let host = if ip_hex == "0100007F" || ip_hex.ends_with("01000000") {
                    "127.0.0.1".to_string()
                } else {
                    "0.0.0.0".to_string()
                };
                if inode > 0 {
                    needed_inodes.insert(inode);
                }
                raw_entries.push((port, host, inode));
            }
        }
        let inode_map = map_socket_inodes(&needed_inodes);
        let mut by_port: HashMap<u16, PortInfo> = HashMap::new();
        for (port, host, inode) in raw_entries {
            let (pid, process) = inode_map
                .get(&inode)
                .map(|(p, c)| (Some(*p), c.clone()))
                .unwrap_or((None, "listen".into()));
            by_port.entry(port).or_insert(PortInfo {
                port,
                bind: host.clone(),
                host,
                process,
                pid,
            });
        }
        let mut out: Vec<_> = by_port.into_values().collect();
        out.sort_by_key(|p| p.port);
        out
    }
}

#[cfg(target_os = "macos")]
fn list_listening_ports_macos() -> Vec<PortInfo> {
    let Ok(output) = Command::new("lsof")
        .args(["-nP", "-iTCP", "-sTCP:LISTEN", "-F", "pcn"])
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut cur_pid: Option<u32> = None;
    let mut cur_cmd = String::new();
    let mut by_key: HashMap<(u16, Option<u32>), PortInfo> = HashMap::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix('p') {
            cur_pid = rest.trim().parse::<u32>().ok();
        } else if let Some(rest) = line.strip_prefix('c') {
            cur_cmd = rest.trim().to_string();
        } else if let Some(rest) = line.strip_prefix('n') {
            if let Some((addr_part, port_part)) = rest.rsplit_once(':') {
                let port_digits = port_part.split_whitespace().next().unwrap_or(port_part);
                if let Ok(port) = port_digits.parse::<u16>() {
                    let clean_addr = addr_part.trim_matches(|c| c == '[' || c == ']');
                    let host = if clean_addr == "*" || clean_addr.is_empty() {
                        "0.0.0.0".to_string()
                    } else {
                        clean_addr.to_string()
                    };
                    by_key.entry((port, cur_pid)).or_insert(PortInfo {
                        port,
                        bind: host.clone(),
                        host,
                        process: if cur_cmd.is_empty() {
                            "listen".into()
                        } else {
                            cur_cmd.clone()
                        },
                        pid: cur_pid,
                    });
                }
            }
        }
    }
    let mut out: Vec<_> = by_key.into_values().collect();
    out.sort_by_key(|p| (p.port, p.pid));
    out
}

/// Detect the primary non-loopback IPv4 address for this host (equivalent to `hostname -i`).
pub fn detect_self_ip() -> String {
    if let Ok(env_ip) = std::env::var("KORE_SELF_IP") {
        let t = env_ip.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    if let Ok(out) = Command::new("hostname").arg("-i").output() {
        if out.status.success() {
            if let Some(ip) = String::from_utf8_lossy(&out.stdout)
                .split_whitespace()
                .find(|s| !s.starts_with("127.") && s.contains('.'))
            {
                return ip.to_string();
            }
        }
    }
    "127.0.0.1".to_string()
}

pub fn has_binary_in_path(bin: &str) -> bool {
    let Ok(path_var) = std::env::var("PATH") else { return false };
    path_var
        .split(':')
        .map(|d| std::path::Path::new(d).join(bin))
        .any(|p| p.is_file())
}
