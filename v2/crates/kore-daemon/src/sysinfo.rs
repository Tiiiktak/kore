//! Pure-Rust host system telemetry (`/proc/loadavg`, `/proc/meminfo`, `statvfs`,
//! `/proc/net/tcp*` listening ports with PID/process resolution, and optional `nvidia-smi`).

use std::collections::HashMap;
use std::fs;
use std::process::Command;

use kore_proto::APP_VERSION;
use serde::Serialize;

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
    pub mem_total_kb: u64,
    pub mem_avail_kb: u64,
    pub disk_used_kb: u64,
    pub disk_total_kb: u64,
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

pub fn collect_local_metrics(include_gpu: bool) -> NodeMetrics {
    let (load1, load5, load15) = read_loadavg();
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let (mem_total_kb, mem_avail_kb) = read_meminfo();
    let (disk_used_kb, disk_total_kb) = read_disk_kb("/");
    let gpus = if include_gpu { read_gpus() } else { Vec::new() };

    NodeMetrics {
        load1,
        load5,
        load15,
        cpus,
        mem_total_kb,
        mem_avail_kb,
        disk_used_kb,
        disk_total_kb,
        gpus,
        kore_version: APP_VERSION.to_string(),
    }
}

fn read_loadavg() -> (f64, f64, f64) {
    let Ok(s) = fs::read_to_string("/proc/loadavg") else {
        return (0.0, 0.0, 0.0);
    };
    let mut it = s.split_whitespace();
    let l1 = it.next().and_then(|v| v.parse().ok()).unwrap_or(0.0);
    let l5 = it.next().and_then(|v| v.parse().ok()).unwrap_or(0.0);
    let l15 = it.next().and_then(|v| v.parse().ok()).unwrap_or(0.0);
    (l1, l5, l15)
}

fn read_meminfo() -> (u64, u64) {
    let Ok(s) = fs::read_to_string("/proc/meminfo") else {
        return (0, 0);
    };
    let mut total = 0u64;
    let mut avail = 0u64;
    for line in s.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total = rest.split_whitespace().next().and_then(|v| v.parse().ok()).unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail = rest.split_whitespace().next().and_then(|v| v.parse().ok()).unwrap_or(0);
        }
    }
    (total, avail)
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
    let frsize = st.f_frsize as u64;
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
fn map_socket_inodes() -> HashMap<u64, (u32, String)> {
    let mut out = HashMap::new();
    let Ok(procs) = fs::read_dir("/proc") else { return out };
    for ent in procs.flatten().take(1500) {
        let fname = ent.file_name();
        let Ok(pid) = fname.to_string_lossy().parse::<u32>() else { continue };
        let fd_dir = ent.path().join("fd");
        let Ok(fds) = fs::read_dir(&fd_dir) else { continue };
        let mut comm: Option<String> = None;
        for f in fds.flatten().take(256) {
            if let Ok(link) = fs::read_link(f.path()) {
                let s = link.to_string_lossy();
                if let Some(rest) = s.strip_prefix("socket:[").and_then(|r| r.strip_suffix(']')) {
                    if let Ok(ino) = rest.parse::<u64>() {
                        let name = comm.get_or_insert_with(|| {
                            fs::read_to_string(ent.path().join("comm"))
                                .map(|c| c.trim().to_string())
                                .unwrap_or_else(|_| "proc".into())
                        });
                        out.insert(ino, (pid, name.clone()));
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
        let inode_map = map_socket_inodes();
        let mut by_port: HashMap<u16, PortInfo> = HashMap::new();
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
                let (pid, process) = inode_map
                    .get(&inode)
                    .map(|(p, c)| (Some(*p), c.clone()))
                    .unwrap_or((None, "listen".into()));
                let host = if ip_hex == "0100007F" || ip_hex.ends_with("01000000") {
                    "127.0.0.1".to_string()
                } else {
                    "0.0.0.0".to_string()
                };
                by_port.entry(port).or_insert(PortInfo {
                    port,
                    bind: host.clone(),
                    host,
                    process,
                    pid,
                });
            }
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
