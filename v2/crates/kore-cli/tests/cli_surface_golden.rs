//! Golden integration tests for Track (B) CLI parity surface fixes against Rex 1.0.1.
//!
//! Covers P0-9 (token redaction), P0-3 (`send-key`), P0-8 (`capture`), P1-10 (Cobra errors
//! & help layout), P1-11 (bare commands exit 0), P1-12 (`-S` unknown label exits 4),
//! P1-13 (target errors), P1-14 (`version`/`whoami`), P1-17 (`hosts`), P1-18 (`kill`/`open`/`cp`),
//! P1-19 (`forward`), P1-20 (`skill`), and P2-22 (`[Kore-only]` markers).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

fn kore_bin() -> &'static str {
    env!("CARGO_BIN_EXE_kore")
}

struct TestEnv {
    root: PathBuf,
    home: PathBuf,
    rdir: PathBuf,
}

impl TestEnv {
    fn new(tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "kore-surface-{}-{}-{}",
            tag,
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        let home = root.join("home");
        let rdir = root.join("rt");
        std::fs::create_dir_all(&home).unwrap();
        Self { root, home, rdir }
    }

    fn cmd(&self) -> Command {
        let mut c = Command::new(kore_bin());
        c.env_remove("KORE_SERVER")
            .env_remove("KORE_TOKEN")
            .env_remove("KORE_BLOCK")
            .env_remove("KORE_HOST")
            .env_remove("KORE_CLIENT")
            .env_remove("KORE_RELAY_TOKEN")
            .env_remove("KORE_JOIN_URL")
            .env_remove("XDG_RUNTIME_DIR")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env("HOME", &self.home)
            .env("KORE_RUNTIME_DIR", &self.rdir)
            .env("KORE_ALLOW_ROOT", "1");
        c
    }

    fn kill_daemons(&self) {
        #[cfg(target_os = "linux")]
        {
            let needle = self.root.to_string_lossy().to_string();
            for sig in [libc::SIGTERM, libc::SIGKILL] {
                if let Ok(entries) = std::fs::read_dir("/proc") {
                    for ent in entries.flatten() {
                        let Ok(pid) = ent.file_name().to_string_lossy().parse::<i32>() else {
                            continue;
                        };
                        if pid <= 1 || pid == std::process::id() as i32 {
                            continue;
                        }
                        if let Ok(raw) = std::fs::read(ent.path().join("cmdline")) {
                            if String::from_utf8_lossy(&raw).contains(&needle) {
                                unsafe {
                                    libc::kill(pid, sig);
                                }
                            }
                        }
                    }
                }
                if sig == libc::SIGTERM {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        self.kill_daemons();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn s_out(out: &std::process::Output) -> (i32, String, String) {
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn golden_p0_9_and_p1_17_hosts_token_redaction_and_crud() {
    let env = TestEnv::new("hosts");

    // Empty hosts list ignores -S and prints Rex message
    let (rc, out, err) = s_out(
        &env.cmd()
            .args(["-S", "unix:///nonexistent.sock", "hosts", "list"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "stderr={err}");
    assert_eq!(out.trim(), "No hosts. Add one with: kore hosts add LABEL ENDPOINT");

    // Empty hosts check --json
    let (rc, out, _) = s_out(&env.cmd().args(["hosts", "check", "--json"]).output().unwrap());
    assert_eq!(rc, 0);
    let chk_empty: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(chk_empty["hosts"], serde_json::json!([]));

    // Add host with bearer token + multiple endpoints + icon
    let sample_tok = "tok-redaction-check-987654321";
    let (rc, out, err) = s_out(
        &env.cmd()
            .args([
                "hosts",
                "add",
                "devbox",
                "http://127.0.0.1:19991",
                "http://127.0.0.1:19992",
                "--icon",
                "laptop",
                "--token",
                sample_tok,
            ])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "stderr={err}");
    assert_eq!(out.trim(), "Added devbox.");

    // P0-9 SECURITY: hosts list --json & bare hosts --json MUST NOT expose token anywhere
    for args in [&["hosts", "list", "--json"][..], &["hosts", "--json"][..]] {
        let (rc, out, err) = s_out(&env.cmd().args(args).output().unwrap());
        assert_eq!(rc, 0, "stderr={err}");
        assert!(!out.contains(sample_tok), "SECURITY LEAK: bearer token in stdout:\n{out}");
        assert!(!out.contains("\"token\""), "SECURITY LEAK: token key in JSON:\n{out}");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert!(v["home"]["this_machine"].as_bool().unwrap());
        assert_eq!(v["hosts"][0]["host"]["label"], "devbox");
        assert_eq!(v["hosts"][0]["host"]["endpoints"][0], "http://127.0.0.1:19991");
        assert_eq!(v["hosts"][0]["host"]["endpoints"][1], "http://127.0.0.1:19992");
        assert_eq!(v["hosts"][0]["host"]["icon"], "laptop");
        assert_eq!(v["hosts"][0]["from"], "home");
        assert_eq!(v["hosts"][0]["held"], false);
        assert!(v["warnings"].is_array());
    }

    // Duplicate add (case-insensitive) -> exit 1 + exact Rex two-line error
    let (rc, out, err) = s_out(
        &env.cmd()
            .args(["hosts", "add", "DEVBOX", "http://127.0.0.1:19993"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 1);
    assert!(out.is_empty());
    assert!(
        err.contains(r#"Error: a host named "devbox" already exists (http://127.0.0.1:19991)."#),
        "unexpected dup err: {err}"
    );
    assert!(err.contains("kore hosts edit devbox --endpoint http://127.0.0.1:19993"));

    // Edit with no flags -> exit 2 + Rex wording
    let (rc, _, err) = s_out(&env.cmd().args(["hosts", "edit", "devbox"]).output().unwrap());
    assert_eq!(rc, 2);
    assert!(
        err.contains("Error: give --label, --endpoint or --icon to say what to change"),
        "unexpected edit no-flags err: {err}"
    );

    // Edit rename + clear icon
    let (rc, out, err) = s_out(
        &env.cmd()
            .args(["hosts", "edit", "DEVBOX", "--label", "devbox2", "--icon", ""])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "stderr={err}");
    assert_eq!(out.trim(), "Changed devbox2.");

    // Check exits 0 even when unreachable, and never leaks token
    let (rc, out, err) = s_out(
        &env.cmd()
            .args(["--timeout", "500ms", "hosts", "check", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "stderr={err}");
    assert!(!out.contains(sample_tok));
    let chk: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(chk["hosts"][0]["label"], "devbox2");
    assert_eq!(chk["hosts"][0]["status"], "not reachable from here");

    // Remove (case-insensitive) + unknown remove exits 1
    let (rc, out, err) = s_out(&env.cmd().args(["hosts", "remove", "DEVBOX2"]).output().unwrap());
    assert_eq!(rc, 0, "stderr={err}");
    assert_eq!(out.trim(), "Removed devbox2.");

    let (rc, out, err) = s_out(&env.cmd().args(["hosts", "remove", "zz-missing"]).output().unwrap());
    assert_eq!(rc, 1);
    assert!(out.is_empty());
    assert_eq!(err.trim(), r#"Error: no host has that label: "zz-missing""#);
}

#[test]
fn golden_p1_10_p1_11_p1_12_p1_14_p2_22_offline_surface() {
    let env = TestEnv::new("offline");

    // P1-11: Bare kore and bare groups print help to stdout and exit 0
    for argv in [&[][..], &["api"][..], &["forward"][..], &["skill"][..]] {
        let (rc, out, err) = s_out(&env.cmd().args(argv).output().unwrap());
        assert_eq!(rc, 0, "bare {argv:?} failed: stderr={err}");
        assert!(err.is_empty(), "bare {argv:?} wrote to stderr: {err}");
        assert!(out.contains("Usage:"), "bare {argv:?} missing Usage: in stdout:\n{out}");
        assert!(out.contains("[flags]"), "bare {argv:?} missing [flags]:\n{out}");
        assert!(!out.contains("[OPTIONS]"), "bare {argv:?} leaked [OPTIONS]:\n{out}");
    }

    // P1-10: Cobra parse errors (no tip:, no For more information)
    let cases: &[(&[&str], &str)] = &[
        (&["--version"], "Error: unknown flag: --version"),
        (&["ls", "--no-such-flag"], "Error: unknown flag: --no-such-flag"),
        (&["capture", "--ansi"], "Error: unknown flag: --ansi"),
        (&["resize", "-Z", "x"], "Error: unknown shorthand flag: 'Z' in -Z"),
        (&["nosuchcmd"], r#"Error: unknown command "nosuchcmd" for "kore""#),
        (&["ls", "extra"], r#"Error: unknown command "extra" for "kore ls""#),
        (&["wait"], "Error: accepts 1 arg(s), received 0"),
        (&["run"], "Error: command is required after --"),
        (
            &["--timeout", "abc", "ls"],
            r#"Error: invalid argument "abc" for "--timeout" flag: time: invalid duration "abc""#,
        ),
        (
            &["wait", "--for", "abc", "blk"],
            r#"Error: invalid argument "abc" for "--for" flag: time: invalid duration "abc""#,
        ),
        (
            &["--color", "purple", "ls"],
            r#"Error: invalid argument "purple" for "--color" flag: invalid color mode "purple" (want auto, always, or never)"#,
        ),
        (
            &["send-key", "-b", "zz", "NotARealKeyXYZ"],
            r#"Error: invalid key "NotARealKeyXYZ": unknown key "NotARealKeyXYZ""#,
        ),
        (
            &["capture", "-b", "zz", "--format", "pdf"],
            r#"Error: invalid format "pdf": want text, html, or vt"#,
        ),
        (
            &["wait", "bad\tq"],
            r#"Error: target "bad\tq" contains a control character"#,
        ),
        (
            &["capture", "-b", "bad\x1bq"],
            r#"Error: target "bad\x1bq" contains a control character"#,
        ),
        (
            &["forward", "new", "-L", "not-a-spec"],
            r#"Error: forward "not-a-spec": want [bind_address:]port:host:hostport, [bind_address:]port:socket, socket:host:hostport or socket:socket"#,
        ),
        (&["skill", "remove", "--force"], "Error: unknown flag: --force"),
    ];
    for (argv, expected_first_line) in cases {
        let (rc, out, err) = s_out(&env.cmd().args(*argv).output().unwrap());
        assert_eq!(rc, 2, "argv={argv:?} expected exit 2, got {rc}; stderr={err}");
        assert!(out.is_empty(), "argv={argv:?} wrote to stdout: {out}");
        let first = err.lines().next().unwrap_or("");
        assert_eq!(first, *expected_first_line, "argv={argv:?} stderr:\n{err}");
        assert!(!err.contains("tip:"), "clap tip leaked for {argv:?}:\n{err}");
        assert!(
            !err.contains("For more information, try '--help'."),
            "clap tail leaked for {argv:?}:\n{err}"
        );
    }

    // P1-12: -S with an unknown host label exits 4 (unreachable), NOT 1
    let (rc, out, _err) = s_out(
        &env.cmd()
            .args(["--autostart=false", "--timeout", "1s", "-S", "zz-no-such-host.invalid", "ls"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 4, "unknown -S label must exit 4");
    assert!(out.is_empty());

    // P1-14: version human + --json
    let (rc, out, err) = s_out(&env.cmd().args(["version"]).output().unwrap());
    assert_eq!(rc, 0, "stderr={err}");
    let vlines: Vec<&str> = out.lines().collect();
    assert_eq!(vlines.len(), 4, "version human output must have 4 lines:\n{out}");
    assert!(vlines[0].starts_with("kore "));
    assert!(vlines[1].starts_with("commit: "));
    assert!(vlines[2].starts_with("built: "));
    assert_eq!(vlines[3], "api: revision 31 (supports 0 to 31)");

    let (rc, out, err) = s_out(&env.cmd().args(["version", "--json"]).output().unwrap());
    assert_eq!(rc, 0, "stderr={err}");
    let vj: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(vj["kore_version"].is_string());
    assert!(vj["platform"].as_str().unwrap().contains('_'));
    assert!(vj["commit"].is_string());
    assert!(vj["built_at"].is_string());
    assert!(vj["dirty"].is_boolean());
    assert_eq!(vj["api_revision"], 31);

    // P1-20: skill status human + --json + setup --dry-run (unified v2.1 AgentProfile registry)
    let (rc, out, err) = s_out(&env.cmd().args(["skill", "status"]).output().unwrap());
    assert_eq!(rc, 0, "stderr={err}");
    assert!(out.contains("claude"), "out={out}");
    assert!(out.contains("codex"), "out={out}");
    assert!(out.contains("agy"), "out={out}");

    let (rc, out, err) = s_out(&env.cmd().args(["skill", "status", "--json"]).output().unwrap());
    assert_eq!(rc, 0, "stderr={err}");
    let sj: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(sj["ok"], true);
    assert_eq!(sj["scope"], "user");
    assert!(sj["skills"].as_array().unwrap().len() >= 3);
    assert!(sj["hooks"].as_array().unwrap().len() >= 3);

    let (rc, out, err) = s_out(
        &env.cmd()
            .args(["skill", "setup", "--agent", "claude", "--dry-run", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "stderr={err}");
    assert!(!env.home.join(".claude").exists(), "--dry-run must not write files");
    let dry_j: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(dry_j["dry_run"], true);

    // P2-22: Help contains [Kore-only] markers
    let (rc, out, _) = s_out(&env.cmd().args(["--help"]).output().unwrap());
    assert_eq!(rc, 0);
    assert!(out.contains("Global options:"));
    assert!(out.contains("[Kore-only]"));
}

#[test]
fn golden_live_daemon_send_key_capture_kill_open_cp_forward_whoami_and_targets() {
    let env = TestEnv::new("live");

    // Cold autostart + verify whoami human & --json (P1-14)
    let (rc, out, err) = s_out(
        &env.cmd()
            .args(["--timeout", "30s", "whoami"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "whoami failed: stderr={err}");
    // The v2.1 daemon reports its control revision (`KORE_API_REVISION`).
    let api_line = format!(
        "api: revision {r} (supports 0 to {r})",
        r = kore_proto::object_model::KORE_API_REVISION
    );
    for prefix in [
        "you: ",
        "endpoint: unix://",
        "listener: unix://",
        "pid: ",
        "instance: ",
        "host: ",
        "started: ",
        "version: ",
        api_line.as_str(),
        "exit-empty: false",
        "sessions: ",
        "tailscale: disabled",
        "session: -",
        "window: -",
        "block: -",
    ] {
        assert!(out.contains(prefix), "whoami missing {prefix:?}:\n{out}");
    }

    let (rc, out, err) = s_out(&env.cmd().args(["whoami", "--json"]).output().unwrap());
    assert_eq!(rc, 0, "stderr={err}");
    let wj: serde_json::Value = serde_json::from_str(&out).unwrap();
    for key in [
        "principal",
        "account",
        "endpoint",
        "pid",
        "instance_id",
        "host_id",
        "started_at",
        "kore_version",
        "api_revision",
        "exit_empty",
        "session_count",
        "tailscale",
    ] {
        assert!(wj.get(key).is_some(), "whoami --json missing key {key}: {wj}");
    }
    assert!(wj.get("block_id").is_none(), "block_id must be omitted outside a terminal");

    // Create a block emitting > 250 scrollback lines to test P0-8 full scrollback + formats
    let (rc, out, err) = s_out(
        &env.cmd()
            .args(["new", "capblk", "--json", "--", "/bin/sh", "-c", "seq 1 260; sleep 30"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "new capblk failed: stderr={err}");
    let created: serde_json::Value = serde_json::from_str(&out).unwrap();
    let cap_sess_id = created["session_id"].as_str().unwrap().to_string();
    let blk_id = created["initial_windows"][0]["block_ids"][0]
        .as_str()
        .or_else(|| created["entity_id"].as_str())
        .or_else(|| created["block"]["id"].as_str())
        .unwrap()
        .to_string();
    std::thread::sleep(Duration::from_millis(400));

    // P0-8: Full scrollback capture (> 200 lines!), trailing newline, html, vt, trim, unwrap
    let (rc, cap_text, err) = s_out(
        &env.cmd()
            .args(["capture", "-s", "capblk", "-b", &blk_id, "--trim"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "capture text failed: stderr={err}");
    assert!(cap_text.ends_with('\n'), "capture must end with newline");
    assert!(cap_text.contains("\n1\n") || cap_text.starts_with("1\n"), "line 1 truncated (not full scrollback):\n{}", &cap_text[..cap_text.len().min(300)]);
    assert!(cap_text.contains("260"), "line 260 missing from capture");

    let (rc, cap_html, err) = s_out(
        &env.cmd()
            .args(["capture", "-s", "capblk", "-b", &blk_id, "--format", "html"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "capture html failed: stderr={err}");
    assert!(cap_html.ends_with('\n'));
    assert!(cap_html.contains('<') && cap_html.contains("260"), "unexpected html output");

    let (rc, cap_vt, err) = s_out(
        &env.cmd()
            .args(["capture", "-s", "capblk", "-b", &blk_id, "--format", "vt", "--unwrap"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "capture vt failed: stderr={err}");
    assert!(cap_vt.ends_with('\n'));
    assert!(cap_vt.contains("260"));

    // P0-3: send-key Rex syntax (`G`, `shift+g`, `[KeyQ]`, `ctrl+c`, `--action release`)
    let (rc, out, err) = s_out(
        &env.cmd()
            .args(["new", "keyblk", "--json", "--", "/bin/cat"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "new keyblk failed: stderr={err}");
    let created_key: serde_json::Value = serde_json::from_str(&out).unwrap();
    let key_sess_id = created_key["session_id"].as_str().unwrap().to_string();
    let key_blk_id = created_key["initial_windows"][0]["block_ids"][0]
        .as_str()
        .unwrap()
        .to_string();
    std::thread::sleep(Duration::from_millis(250));

    let (rc, out, err) = s_out(
        &env.cmd()
            .args(["send-key", "-s", "keyblk", "-b", &key_blk_id, "G", "shift+g", "[KeyQ]", "enter"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "send-key failed: stderr={err}");
    assert!(out.is_empty());

    let (rc, _, err) = s_out(
        &env.cmd()
            .args(["send-key", "-s", "keyblk", "-b", &key_blk_id, "--action", "release", "ctrl+c"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "send-key --action release failed: stderr={err}");
    std::thread::sleep(Duration::from_millis(200));

    let (rc, key_cap, _) = s_out(
        &env.cmd()
            .args(["capture", "-s", "keyblk", "-b", &key_blk_id])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0);
    assert!(key_cap.contains("gGq"), "expected gGq from G + shift+g + [KeyQ], got:\n{key_cap}");

    // P1-13: Target error wording for focus, wait, kill, and ambiguous targets
    let (rc, _, err) = s_out(&env.cmd().args(["focus", "-s", "capblk", "zz-missing"]).output().unwrap());
    assert_eq!(rc, 3);
    assert!(
        err.trim().starts_with(r#"Error: block or window target "zz-missing" not found"#),
        "unexpected focus err: {err}"
    );

    let (rc, _, err) = s_out(&env.cmd().args(["wait", "-s", "capblk", "zz-missing"]).output().unwrap());
    assert_eq!(rc, 3);
    assert!(
        err.trim().starts_with(r#"Error: block, window, or session target "zz-missing" not found"#),
        "unexpected wait err: {err}"
    );

    let (rc, _, err) = s_out(&env.cmd().args(["kill", "zz-missing"]).output().unwrap());
    assert_eq!(rc, 3);
    assert!(
        err.trim().starts_with(r#"Error: session target "zz-missing" not found"#),
        "unexpected kill err: {err}"
    );

    // Ambiguous target drops `; matches:`
    let _ = env.cmd().args(["new", "dup-name", "--", "/bin/sleep", "30"]).output().unwrap();
    let _ = env.cmd().args(["new", "dup-name", "--", "/bin/sleep", "30"]).output().unwrap();
    let (rc, _, err) = s_out(&env.cmd().args(["session", "inspect", "dup-name"]).output().unwrap());
    assert_eq!(rc, 3);
    assert!(
        err.starts_with("Error: session target \"dup-name\" is ambiguous\n"),
        "ambiguous error had unexpected header:\n{err}"
    );
    assert!(!err.contains("; matches:"), "ambiguous error still has '; matches:':\n{err}");

    // P1-18: kill atomic pre-resolution + silent stdout
    let (rc, out, err) = s_out(
        &env.cmd()
            .args(["kill", "keyblk", "zz-does-not-exist"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 3);
    assert!(out.is_empty());
    assert!(
        err.trim().starts_with(r#"Error: session target "zz-does-not-exist" not found"#),
        "unexpected kill multi err: {err}"
    );
    // keyblk MUST still be alive because kill resolves all before destroying any!
    let (rc, _, _) = s_out(
        &env.cmd()
            .args(["capture", "-s", "keyblk", "-b", &key_blk_id])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "atomic kill destroyed keyblk even though second target failed!");

    let (rc, out, err) = s_out(&env.cmd().args(["kill", &key_sess_id, &cap_sess_id]).output().unwrap());
    assert_eq!(rc, 0, "kill multi failed: stderr={err}");
    assert!(out.is_empty(), "kill must be silent on stdout: {out:?}");

    // P1-18: open with no app client -> exit 3 exact Rex wording
    let (rc, out, err) = s_out(
        &env.cmd()
            .args(["open", "https://example.com", "https://example.org"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 3);
    assert!(out.is_empty());
    assert_eq!(
        err.trim(),
        "Error: client target default not found: no app client is connected"
    );

    // P1-18: cp missing local source (exit 1), dir without -r (exit 2), silent upload
    let (rc, _, err) = s_out(
        &env.cmd()
            .args(["cp", "/nonexistent-kore-cp-file-xyz", ":/tmp/out"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 1);
    assert_eq!(
        err.trim(),
        "Error: stat /nonexistent-kore-cp-file-xyz: no such file or directory"
    );

    let (rc, _, err) = s_out(&env.cmd().args(["cp", "/tmp", ":/tmp/out"]).output().unwrap());
    assert_eq!(rc, 2);
    assert!(
        err.starts_with("Error: /tmp: is a directory; copying one needs recursion\n"),
        "unexpected cp dir err:\n{err}"
    );

    let local_file = env.root.join("hello.txt");
    let remote_file = env.home.join("uploaded.txt");
    std::fs::write(&local_file, "hello rex cp").unwrap();
    let (rc, out, err) = s_out(
        &env.cmd()
            .args([
                "cp",
                local_file.to_str().unwrap(),
                &format!(":{}", remote_file.display()),
            ])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "cp upload failed: stderr={err}");
    assert!(out.is_empty(), "cp must be silent on stdout: {out:?}");
    assert_eq!(std::fs::read_to_string(&remote_file).unwrap(), "hello rex cp");

    // P1-19: forward ls empty table + --json + forward close not found
    let (rc, out, err) = s_out(&env.cmd().args(["forward", "ls"]).output().unwrap());
    assert_eq!(rc, 0, "stderr={err}");
    assert_eq!(out.trim(), "STATE  ID  DIRECTION  CLIENT  LISTEN  CONNECT  CONNS");

    let (rc, out, err) = s_out(&env.cmd().args(["forward", "ls", "--json"]).output().unwrap());
    assert_eq!(rc, 0, "stderr={err}");
    let fj: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(fj, serde_json::json!({ "forwards": [] }));

    let (rc, _, err) = s_out(&env.cmd().args(["forward", "close", "zz-missing"]).output().unwrap());
    assert_eq!(rc, 3);
    assert_eq!(err.trim(), r#"Error: block target "zz-missing" not found"#);

    // Also verify api list header & api describe not found wording
    let (rc, out, err) = s_out(&env.cmd().args(["api", "list"]).output().unwrap());
    assert_eq!(rc, 0, "stderr={err}");
    assert!(out.starts_with("METHOD"), "api list missing METHOD header:\n{out}");

    let (rc, _, err) = s_out(&env.cmd().args(["api", "describe", "does.not.exist"]).output().unwrap());
    assert_eq!(rc, 3);
    assert_eq!(
        err.trim(),
        r#"Error: API method "does.not.exist" not found. Run kore api list"#
    );

    let (rc, _, err) = s_out(&env.cmd().args(["api", "call", "server.version", "{bad"]).output().unwrap());
    assert_eq!(rc, 2);
    assert!(err.starts_with("Error: invalid JSON in argument\n"), "unexpected api call err:\n{err}");

    let _ = Path::new(&env.root);
}
