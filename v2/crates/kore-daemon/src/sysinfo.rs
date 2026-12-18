//! Pure-Rust host system telemetry (`/proc/loadavg`, `/proc/meminfo`, `statvfs`,
//! `/proc/net/tcp*` listening ports, and optional `nvidia-smi` GPU metrics).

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

/// Scan `/proc/net/tcp` and `/proc/net/tcp6` for local TCP LISTEN sockets (`st == 0A`).
pub fn list_listening_ports() -> Vec<PortInfo> {
    let mut by_port: HashMap<u16, PortInfo> = HashMap::new();
    for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
        let Ok(txt) = fs::read_to_string(path) else { continue };
        for line in txt.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 4 || cols[3] != "0A" {
                continue;
            }
            let Some((ip_hex, port_hex)) = cols[1].split_once(':') else { continue };
            let Ok(port) = u16::from_str_radix(port_hex, 16) else { continue };
            let host = if ip_hex == "0100007F" || ip_hex.ends_with("01000000") {
                "127.0.0.1".to_string()
            } else {
                "0.0.0.0".to_string()
            };
            by_port.entry(port).or_insert(PortInfo {
                port,
                host,
                process: "listen".into(),
                pid: None,
            });
        }
    }
    let mut out: Vec<_> = by_port.into_values().collect();
    out.sort_by_key(|p| p.port);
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
