//! End-to-end tests for CLI cold autostart, concurrent autostart flock handling,
//! SIGKILL wait exit normalization, and real daemon secret-env stripping.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
#[cfg(target_os = "linux")]
use std::time::Duration;

fn kore_bin() -> &'static str {
    env!("CARGO_BIN_EXE_kore")
}

struct DirGuard {
    root: PathBuf,
    daemon_pids: Vec<u32>,
}

impl DirGuard {
    fn new(tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "kore-cli-r3-{}-{}-{}",
            tag,
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&root).unwrap();
        Self {
            root,
            daemon_pids: Vec::new(),
        }
    }

    fn kill_daemons_in(&self, rdir: &Path) {
        let _ = rdir;
        // Kill any daemon still holding daemon.lock or matching runtime dir via /proc
        #[cfg(target_os = "linux")]
        {
            let needle = rdir.to_string_lossy().to_string();
            if let Ok(entries) = std::fs::read_dir("/proc") {
                for ent in entries.flatten() {
                    let Ok(pid) = ent.file_name().to_string_lossy().parse::<i32>() else {
                        continue;
                    };
                    if pid <= 1 || pid == std::process::id() as i32 {
                        continue;
                    }
                    if let Ok(raw) = std::fs::read(ent.path().join("cmdline")) {
                        let cmd = String::from_utf8_lossy(&raw);
                        if cmd.contains(&needle) {
                            unsafe {
                                libc::kill(pid, libc::SIGTERM);
                            }
                        }
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(120));
            if let Ok(entries) = std::fs::read_dir("/proc") {
                for ent in entries.flatten() {
                    let Ok(pid) = ent.file_name().to_string_lossy().parse::<i32>() else {
                        continue;
                    };
                    if pid <= 1 || pid == std::process::id() as i32 {
                        continue;
                    }
                    if let Ok(raw) = std::fs::read(ent.path().join("cmdline")) {
                        let cmd = String::from_utf8_lossy(&raw);
                        if cmd.contains(&needle) {
                            unsafe {
                                libc::kill(pid, libc::SIGKILL);
                            }
                        }
                    }
                }
            }
        }
        for &pid in &self.daemon_pids {
            unsafe {
                libc::kill(pid as i32, libc::SIGKILL);
            }
        }
    }
}

impl Drop for DirGuard {
    fn drop(&mut self) {
        self.kill_daemons_in(&self.root);
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn base_cmd(rdir: &Path, home: &Path) -> Command {
    let mut cmd = Command::new(kore_bin());
    cmd.env_remove("KORE_SERVER")
        .env_remove("KORE_TOKEN")
        .env_remove("KORE_RELAY_TOKEN")
        .env_remove("KORE_JOIN_URL")
        .env_remove("XDG_RUNTIME_DIR")
        .env("HOME", home)
        .env("KORE_RUNTIME_DIR", rdir)
        .env("KORE_ALLOW_ROOT", "1");
    cmd
}

#[test]
fn e2e_cold_autostart_concurrent_sigkill_wait_and_secret_stripping() {
    let guard = DirGuard::new("autostart");
    let home = guard.root.join("home");
    let rdir_cold = guard.root.join("cold");
    std::fs::create_dir_all(&home).unwrap();

    // 1. Cold autostart from an empty runtime dir (includes gcc shim compile on first boot),
    //    with KORE_TOKEN / KORE_RELAY_TOKEN / KORE_JOIN_URL injected into daemon's parent env.
    let out = base_cmd(&rdir_cold, &home)
        .env("KORE_TOKEN", "top-secret-daemon-tok")
        .env("KORE_RELAY_TOKEN", "top-secret-relay-tok")
        .env("KORE_JOIN_URL", "http://10.0.0.1:8198")
        .args(["--timeout", "30s", "ls", "--json"])
        .output()
        .expect("run cold autostart ls");
    assert!(
        out.status.success(),
        "cold autostart ls failed (rc={:?}): stderr={}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );

    // 2. Verify daemon secrets injected into parent env are stripped from PTY children!
    let seed_sess = base_cmd(&rdir_cold, &home)
        .args(["new", "secret-sess", "--json"])
        .output()
        .expect("create session for secret check");
    assert!(
        seed_sess.status.success(),
        "seed session failed: {}",
        String::from_utf8_lossy(&seed_sess.stderr)
    );
    let secret_chk = base_cmd(&rdir_cold, &home)
        .args([
            "run",
            "-s",
            "secret-sess",
            "--keep-open",
            "--wait",
            "--",
            "/bin/sh",
            "-c",
            "printf 'ENV:%s|%s|%s:END\\n' \"${KORE_TOKEN:-NONE}\" \"${KORE_RELAY_TOKEN:-NONE}\" \"${KORE_JOIN_URL:-NONE}\"",
        ])
        .output()
        .expect("run secret check");
    assert!(
        secret_chk.status.success(),
        "secret check failed: stderr={}",
        String::from_utf8_lossy(&secret_chk.stderr)
    );
    let secret_bid = String::from_utf8_lossy(&secret_chk.stdout).trim().to_string();
    assert!(
        secret_bid.starts_with("block:"),
        "run --wait stdout should be block:<uuid>, got {secret_bid:?}"
    );
    let cap_out = base_cmd(&rdir_cold, &home)
        .args(["capture", "-s", "secret-sess", "-b", &secret_bid])
        .output()
        .expect("capture secret check block");
    assert!(
        cap_out.status.success(),
        "capture secret check failed: stderr={}",
        String::from_utf8_lossy(&cap_out.stderr)
    );
    let captured = String::from_utf8_lossy(&cap_out.stdout);
    assert!(
        captured.contains("ENV:NONE|NONE|NONE:END"),
        "daemon secret env vars leaked into PTY child! captured={captured:?}"
    );

    // 3. Verify SIGKILL child exits 1 (NOT 247) and `--json` reports exit_code: -1!
    let new_sig = base_cmd(&rdir_cold, &home)
        .args([
            "new",
            "sigkill-sess",
            "--keep-open",
            "--json",
            "--",
            "/bin/sh",
            "-c",
            "sleep 0.3; kill -9 $$",
        ])
        .output()
        .expect("spawn sigkill session");
    assert!(
        new_sig.status.success(),
        "new sigkill failed: {}",
        String::from_utf8_lossy(&new_sig.stderr)
    );
    let new_sig_json: serde_json::Value =
        serde_json::from_slice(&new_sig.stdout).expect("valid new --json");
    let sig_bid = new_sig_json["initial_windows"][0]["block_ids"][0]
        .as_str()
        .expect("initial block_id")
        .to_string();
    let wait_sig = base_cmd(&rdir_cold, &home)
        .args(["wait", "-s", "sigkill-sess", &sig_bid, "--json"])
        .output()
        .expect("wait sigkill block");
    assert_eq!(
        wait_sig.status.code(),
        Some(1),
        "SIGKILL wait must exit 1 (not 247); stdout={} stderr={}",
        String::from_utf8_lossy(&wait_sig.stdout),
        String::from_utf8_lossy(&wait_sig.stderr)
    );
    let wait_json: serde_json::Value =
        serde_json::from_slice(&wait_sig.stdout).expect("valid wait --json output");
    assert_eq!(wait_json["exit_code"], -1, "SIGKILL JSON exit_code must be -1");
    let wait_stderr = String::from_utf8_lossy(&wait_sig.stderr);
    assert!(
        wait_stderr.contains("signal"),
        "SIGKILL stderr should mention signal: {wait_stderr:?}"
    );
    let _ = base_cmd(&rdir_cold, &home)
        .args(["session", "kill", "secret-sess", "sigkill-sess"])
        .output();

    // 4. Five rounds of 3-way concurrent first-run autostarts against fresh empty runtime dirs
    //    must ALL succeed (verifies daemon.lock acquired before token creation + empty-file retry).
    for round in 0..5 {
        let rdir_round = guard.root.join(format!("conc-{round}"));
        let mut children = Vec::new();
        for _ in 0..3 {
            children.push(
                base_cmd(&rdir_round, &home)
                    .args(["--timeout", "30s", "ls", "--json"])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .expect("spawn concurrent autostart"),
            );
        }
        for (idx, child) in children.into_iter().enumerate() {
            let out = child.wait_with_output().expect("wait concurrent autostart");
            assert!(
                out.status.success(),
                "concurrent autostart round {round} #{idx} failed (rc={:?}): stderr={}",
                out.status.code(),
                String::from_utf8_lossy(&out.stderr)
            );
        }
        guard.kill_daemons_in(&rdir_round);
    }
}
