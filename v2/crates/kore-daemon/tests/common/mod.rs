//! RAII test runtime cleanup guard so E2E tests never leak immortal `kore-pty-shim`
//! processes or temporary directories, even when an assertion panics.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use kore_pty::PtyManager;

pub struct TestRuntimeGuard {
    pub dir: PathBuf,
    ptys: Vec<Arc<PtyManager>>,
}

impl TestRuntimeGuard {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir, ptys: Vec::new() }
    }

    pub fn track(&mut self, pty: Arc<PtyManager>) {
        self.ptys.push(pty);
    }
}

impl Drop for TestRuntimeGuard {
    fn drop(&mut self) {
        let mut had_blocks = false;
        let mut child_pids = Vec::new();
        for pty in &self.ptys {
            for blk in pty.list_blocks() {
                had_blocks = true;
                if let Some(pid) = blk.pid {
                    child_pids.push(pid as i32);
                }
                let _ = pty.kill_block(&blk.id);
            }
        }
        // Give async shim pump tasks a brief window to deliver `KillAndExit`,
        // then force-terminate any surviving child processes so shims exit cleanly.
        if had_blocks {
            std::thread::sleep(Duration::from_millis(80));
            for pid in child_pids {
                if pid > 1 {
                    unsafe {
                        let _ = libc::kill(pid, libc::SIGKILL);
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(40));
        }

        // Also sweep any `kore-pty-shim` processes scoped to this test's unique
        // runtime directory (e.g., blocks killed manually right before test exit
        // before the async shim pump could flush `KillAndExit`).
        #[cfg(target_os = "linux")]
        kill_scoped_shims(&self.dir);

        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(target_os = "linux")]
fn kill_scoped_shims(runtime_dir: &std::path::Path) {
    let dir_needle = runtime_dir.to_string_lossy();
    if dir_needle.is_empty() {
        return;
    }
    let my_pid = std::process::id() as i32;
    let find_pids = || -> Vec<i32> {
        let mut pids = Vec::new();
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return pids;
        };
        for entry in entries.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else {
                continue;
            };
            if pid <= 1 || pid == my_pid {
                continue;
            }
            let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) else {
                continue;
            };
            let text = String::from_utf8_lossy(&cmdline);
            if text.contains("kore-pty-shim") && text.contains(dir_needle.as_ref()) {
                pids.push(pid);
            }
        }
        pids
    };

    let pids = find_pids();
    if pids.is_empty() {
        return;
    }
    for &pid in &pids {
        unsafe {
            let _ = libc::kill(pid, libc::SIGTERM);
        }
    }
    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(25));
        if find_pids().is_empty() {
            return;
        }
    }
    for pid in find_pids() {
        unsafe {
            let _ = libc::kill(pid, libc::SIGKILL);
        }
    }
}
