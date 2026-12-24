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
        (&["skill", "remove", "--bogus-flag"], "Error: unknown flag: --bogus-flag"),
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
        err.trim().starts_with(r#"Error: block or window target "zz-missing" not found"#),
        "unexpected wait err: {err}"
    );

    let (rc, _, err) = s_out(&env.cmd().args(["kill", "zz-missing"]).output().unwrap());
    assert_eq!(rc, 3);
    assert!(
        err.trim().starts_with(r#"Error: block target "zz-missing" not found"#),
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

    // P1-18 + v0.8.2 safety: `kore kill` kills blocks ONLY (never sessions) with atomic pre-resolution;
    // `kore session kill` handles sessions with atomic pre-resolution + silent stdout.
    let (rc, out, err) = s_out(
        &env.cmd()
            .args(["kill", &key_blk_id, "zz-does-not-exist"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 3);
    assert!(out.is_empty());
    assert!(
        err.trim().starts_with(r#"Error: block target "zz-does-not-exist" not found"#),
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

    let (rc, out, err) = s_out(
        &env.cmd()
            .args(["session", "kill", "keyblk", "zz-does-not-exist"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 3);
    assert!(out.is_empty());
    assert!(
        err.trim().starts_with(r#"Error: session target "zz-does-not-exist" not found"#),
        "unexpected session kill multi err: {err}"
    );

    let (rc, out, err) = s_out(
        &env.cmd()
            .args(["session", "kill", &key_sess_id, &cap_sess_id])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "session kill multi failed: stderr={err}");
    assert!(out.is_empty(), "session kill must be silent on stdout: {out:?}");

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

    // Also verify api list header (server methods + Block methods:) & api describe not found wording
    let (rc, out, err) = s_out(&env.cmd().args(["api", "list"]).output().unwrap());
    assert_eq!(rc, 0, "stderr={err}");
    assert!(out.starts_with("METHOD"), "api list missing METHOD header:\n{out}");
    assert!(out.contains("Block methods:"), "api list missing Block methods: section:\n{out}");

    let (rc, _, err) = s_out(&env.cmd().args(["api", "describe", "does.not.exist"]).output().unwrap());
    assert_eq!(rc, 3);
    assert_eq!(
        err.trim(),
        r#"Error: API method "does.not.exist" not found. Run kore api list"#
    );

    let (rc, _, err) = s_out(&env.cmd().args(["api", "call", "server.version", "{bad"]).output().unwrap());
    assert_eq!(rc, 2);
    assert!(err.starts_with("Error: invalid JSON in argument\n"), "unexpected api call err:\n{err}");

    let _ = env.cmd().args(["server", "stop"]).output();
    let _ = Path::new(&env.root);
}

#[test]
fn golden_all_34_rex_commands_help_polish_and_six_new_commands() {
    let env = TestEnv::new("rex34");

    // 1. Verify ALL 34 Rex top-level commands (+ help, version) exist in `kore --help`.
    let (rc, root_help, err) = s_out(&env.cmd().args(["--help"]).output().unwrap());
    assert_eq!(rc, 0, "stderr={err}");
    let rex_top_level = [
        "new", "ls", "run", "split", "do", "send", "send-key", "capture", "kill", "open", "cp",
        "forward", "focus", "zoom", "move", "swap", "resize", "session", "window", "block",
        "client", "events", "wait", "api", "actions", "server", "config", "keymap",
        "login-server", "hosts", "whoami", "completion", "terminfo", "skill", "help", "version",
    ];
    for cmd_name in rex_top_level {
        assert!(
            root_help
                .lines()
                .any(|l| l.trim_start().starts_with(cmd_name)),
            "missing Rex top-level command {cmd_name:?} in `kore --help`:\n{root_help}"
        );
    }
    assert!(root_help.contains("[alias: list]"), "expected visible list alias on ls:\n{root_help}");
    assert!(root_help.contains("[alias: fwd]"), "expected visible fwd alias on forward:\n{root_help}");

    // 2. Verify `--fp` is under `Global options:` and NOT duplicated into subcommand `Options:`.
    let (rc, ls_help, err) = s_out(&env.cmd().args(["ls", "--help"]).output().unwrap());
    assert_eq!(rc, 0, "stderr={err}");
    let (opts_section, global_section) = ls_help
        .split_once("Global options:")
        .expect("ls help must have Global options:");
    assert!(!opts_section.contains("--fp"), "--fp leaked into subcommand Options:\n{opts_section}");
    assert!(global_section.contains("--fp"), "--fp missing from Global options:\n{global_section}");

    // 3. `kore completion` generates scripts for bash, zsh, fish, powershell, nu.
    for shell in ["bash", "zsh", "fish", "powershell", "nu"] {
        let (rc, out, err) = s_out(&env.cmd().args(["completion", shell]).output().unwrap());
        assert_eq!(rc, 0, "completion {shell} failed: stderr={err}");
        assert!(out.contains("kore"), "completion {shell} missing kore:\n{out}");
        assert!(out.contains("server"), "completion {shell} missing server command:\n{out}");
    }

    // 4. `kore terminfo show`, `status --json`, `setup --dry-run --json`.
    let (rc, ti_src, err) = s_out(&env.cmd().args(["terminfo", "show"]).output().unwrap());
    assert_eq!(rc, 0, "terminfo show failed: stderr={err}");
    assert!(ti_src.contains("xterm-kore"));
    assert!(ti_src.contains("xterm-ghostty"));
    assert!(ti_src.contains("Pst="));

    let (rc, ti_st, err) = s_out(&env.cmd().args(["terminfo", "status", "--json"]).output().unwrap());
    assert_eq!(rc, 0, "terminfo status failed: stderr={err}");
    let ti_j: serde_json::Value = serde_json::from_str(&ti_st).unwrap();
    assert!(ti_j["term"].is_string());

    let (rc, ti_dry, err) = s_out(
        &env.cmd()
            .args(["terminfo", "setup", "--dry-run", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "terminfo setup --dry-run failed: stderr={err}");
    let ti_dry_j: serde_json::Value = serde_json::from_str(&ti_dry).unwrap();
    assert_eq!(ti_dry_j["dry_run"], true);

    // 5. `kore config path|set|get|show|check` round-trip.
    let (rc, cfg_path_out, err) = s_out(&env.cmd().args(["config", "path"]).output().unwrap());
    assert_eq!(rc, 0, "config path failed: stderr={err}");
    assert!(cfg_path_out.trim().ends_with("kore.toml"));

    let (rc, _, err) = s_out(
        &env.cmd()
            .args(["config", "set", "keymap.ctrl+k", "pane.split"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "config set failed: stderr={err}");

    let (rc, got_val, err) = s_out(
        &env.cmd()
            .args(["config", "get", "keymap.ctrl+k"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "config get failed: stderr={err}");
    assert_eq!(got_val.trim(), "pane.split");

    let (rc, chk_out, err) = s_out(&env.cmd().args(["config", "check", "--json"]).output().unwrap());
    assert_eq!(rc, 0, "config check failed: stderr={err}");
    let chk_j: serde_json::Value = serde_json::from_str(&chk_out).unwrap();
    assert_eq!(chk_j["ok"], true);
    assert_eq!(chk_j["bindings"], 1);

    // 6. `kore keymap --local` (bare, list, check, export toml/json).
    let (rc, km_out, err) = s_out(&env.cmd().args(["keymap", "--local", "--json"]).output().unwrap());
    assert_eq!(rc, 0, "keymap --local failed: stderr={err}");
    let km_j: serde_json::Value = serde_json::from_str(&km_out).unwrap();
    assert_eq!(km_j["bindings"][0]["action"], "pane.split");

    let (rc, km_toml, err) = s_out(
        &env.cmd()
            .args(["keymap", "export", "--local", "--format", "toml"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "keymap export failed: stderr={err}");
    assert!(km_toml.contains("[keymap]") && km_toml.contains("pane.split"));

    // 7. `kore server apple privacy-status --json` & `kore server tailscale --json`.
    let (rc, apple_out, err) = s_out(
        &env.cmd()
            .args(["server", "apple", "privacy-status", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "server apple privacy-status failed: stderr={err}");
    let _apple_j: serde_json::Value = serde_json::from_str(&apple_out).unwrap();

    let (rc, ts_out, err) = s_out(
        &env.cmd()
            .args(["server", "tailscale", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "server tailscale failed: stderr={err}");
    let ts_j: serde_json::Value = serde_json::from_str(&ts_out).unwrap();
    assert_eq!(ts_j["tailscale"]["state"], "disabled");

    // 8. Live daemon: `login-server --print-socket --json`, `server status`, `server reload`,
    //    `server pairing open/status/close`, `do -e`, `run --wait` exit code, `block stream`,
    //    `forward new -L/-R` (TCP + Unix), and `server stop --if-idle`.
    let (rc, ls_sock_out, err) = s_out(
        &env.cmd()
            .args(["login-server", "--print-socket", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "login-server --print-socket failed: stderr={err}");
    let ls_j: serde_json::Value = serde_json::from_str(&ls_sock_out).unwrap();
    assert!(ls_j["socket"].as_str().unwrap().ends_with("daemon.sock"));

    let (rc, st_out, err) = s_out(&env.cmd().args(["server", "status", "--json"]).output().unwrap());
    assert_eq!(rc, 0, "server status failed: stderr={err}");
    let st_j: serde_json::Value = serde_json::from_str(&st_out).unwrap();
    assert!(st_j["pid"].as_u64().unwrap() > 0);

    let (rc, rel_out, err) = s_out(&env.cmd().args(["server", "reload", "--json"]).output().unwrap());
    assert_eq!(rc, 0, "server reload failed: stderr={err}");
    let rel_j: serde_json::Value = serde_json::from_str(&rel_out).unwrap();
    assert!(rel_j["generation"].as_u64().unwrap() >= 1);

    let (rc, pair_open, err) = s_out(
        &env.cmd()
            .args(["server", "pairing", "open", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "server pairing open failed: stderr={err}");
    let pair_j: serde_json::Value = serde_json::from_str(&pair_open).unwrap();
    assert_eq!(pair_j["pairing"]["state"], "on");
    assert!(pair_j["pairing"]["open_until"].is_string());
    assert!(pair_j["link"].as_str().unwrap().starts_with("kore://pair?"));

    let (rc, pair_close, err) = s_out(
        &env.cmd()
            .args(["server", "pairing", "close", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "server pairing close failed: stderr={err}");
    let pair_cj: serde_json::Value = serde_json::from_str(&pair_close).unwrap();
    assert_eq!(pair_cj["pairing"]["state"], "off");
    assert!(pair_cj["pairing"].get("open_until").is_none());

    // `kore do -e` over WS v2.1
    let (rc, do_out, err) = s_out(
        &env.cmd()
            .args(["do", "-e", r#"return rex.call("session.list")"#, "--for", "5s", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "kore do -e failed: stderr={err}");
    let do_j: serde_json::Value = serde_json::from_str(&do_out).unwrap();
    assert!(do_j["sessions"].is_array(), "unexpected do -e output: {do_j}");

    // `kore new` + `kore run --wait` exits with exact child exit code (7) via v2.1 control events!
    let (rc, _, err) = s_out(
        &env.cmd()
            .args(["new", "work", "--", "/bin/sleep", "30"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "new work failed: stderr={err}");

    let (rc, run_out, _err) = s_out(
        &env.cmd()
            .args(["run", "-s", "work", "--wait", "--", "/bin/sh", "-c", "exit 7"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 7, "kore run --wait must return exact child exit code 7; stdout={run_out}");
    assert!(!run_out.trim().is_empty(), "kore run --wait must print created block id");

    // `kore block stream` streams real live output and exits cleanly on block exit!
    let (rc, stream_blk_out, err) = s_out(
        &env.cmd()
            .args([
                "run",
                "-s",
                "work",
                "--",
                "/bin/sh",
                "-c",
                "sleep 1.0; echo STREAM_TOKEN_991; sleep 0.5",
            ])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "run for stream failed: stderr={err}");
    let stream_bid = stream_blk_out.trim().to_string();
    let (rc, streamed, err) = s_out(
        &env.cmd()
            .args(["block", "stream", "-s", "work", &stream_bid])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "kore block stream failed: stderr={err}");
    assert!(
        streamed.contains("STREAM_TOKEN_991"),
        "kore block stream missed live PTY output: {streamed:?}"
    );

    // `kore forward new -L` (TCP + Unix) AND `-R` (TCP) over real `/ws/data?ticket=...`!
    {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};
        let echo_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let echo_port = echo_listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in echo_listener.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut s = stream;
                    let mut buf = [0u8; 256];
                    if let Ok(n) = s.read(&mut buf) {
                        let _ = s.write_all(&buf[..n]);
                    }
                });
            }
        });

        let l_local = TcpListener::bind("127.0.0.1:0").unwrap();
        let l_remote = TcpListener::bind("127.0.0.1:0").unwrap();
        let fwd_local_port = l_local.local_addr().unwrap().port();
        let fwd_remote_port = l_remote.local_addr().unwrap().port();
        drop((l_local, l_remote));
        let fwd_local_sock = env.root.join("fwd-local.sock");

        let mut fwd_child = env
            .cmd()
            .args([
                "forward",
                "new",
                "-s",
                "work",
                "-L",
                &format!("{fwd_local_port}:127.0.0.1:{echo_port}"),
                "-L",
                &format!("{}:127.0.0.1:{echo_port}", fwd_local_sock.display()),
                "-R",
                &format!("{fwd_remote_port}:127.0.0.1:{echo_port}"),
            ])
            .spawn()
            .unwrap();

        // Wait up to 3s for all listeners to come up
        let mut ready = false;
        for _ in 0..30 {
            if TcpStream::connect(("127.0.0.1", fwd_local_port)).is_ok()
                && TcpStream::connect(("127.0.0.1", fwd_remote_port)).is_ok()
                && fwd_local_sock.exists()
            {
                ready = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(ready, "forward new listeners did not become ready in time");

        // Test -L TCP echo
        let mut c1 = TcpStream::connect(("127.0.0.1", fwd_local_port)).unwrap();
        c1.write_all(b"ping-local-tcp").unwrap();
        let mut b1 = [0u8; 64];
        let n1 = c1.read(&mut b1).unwrap();
        assert_eq!(&b1[..n1], b"ping-local-tcp");

        // Test -L Unix socket -> remote TCP echo
        #[cfg(unix)]
        {
            let mut c2 = std::os::unix::net::UnixStream::connect(&fwd_local_sock).unwrap();
            c2.write_all(b"ping-local-unix").unwrap();
            let mut b2 = [0u8; 64];
            let n2 = c2.read(&mut b2).unwrap();
            assert_eq!(&b2[..n2], b"ping-local-unix");
        }

        // Test -R remote TCP -> local TCP echo
        let mut c3 = TcpStream::connect(("127.0.0.1", fwd_remote_port)).unwrap();
        c3.write_all(b"ping-remote-tcp").unwrap();
        let mut b3 = [0u8; 64];
        let n3 = c3.read(&mut b3).unwrap();
        assert_eq!(&b3[..n3], b"ping-remote-tcp");

        // Verify `kore forward ls --json` lists all 3 active tunnel blocks
        let (rc, fls_out, err) = s_out(&env.cmd().args(["forward", "ls", "--json"]).output().unwrap());
        assert_eq!(rc, 0, "forward ls failed: stderr={err}");
        let fls_j: serde_json::Value = serde_json::from_str(&fls_out).unwrap();
        assert_eq!(fls_j["forwards"].as_array().unwrap().len(), 3, "fls={fls_j}");

        // Close all forwards via `kore forward close --all` and verify `forward new` exits cleanly!
        let (rc, _, err) = s_out(&env.cmd().args(["forward", "close", "--all"]).output().unwrap());
        assert_eq!(rc, 0, "forward close --all failed: stderr={err}");
        let mut exited = false;
        for _ in 0..30 {
            if fwd_child.try_wait().unwrap().is_some() {
                exited = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if !exited {
            let _ = fwd_child.kill();
            let _ = fwd_child.wait();
        }
        assert!(exited, "kore forward new did not exit after all forwards were closed");
    }

    // `kore server stop --if-idle` refuses while `work` session exists (exit 1)!
    let (rc, _, err) = s_out(&env.cmd().args(["server", "stop", "--if-idle"]).output().unwrap());
    assert_eq!(rc, 1, "server stop --if-idle should refuse while busy; stderr={err}");

    // Kill all remaining sessions, then `kore server stop --if-idle` succeeds (exit 0)!
    let (rc, ls_q, err) = s_out(&env.cmd().args(["ls", "-q"]).output().unwrap());
    assert_eq!(rc, 0, "ls -q failed: stderr={err}");
    let sids: Vec<String> = ls_q.lines().map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string).collect();
    if !sids.is_empty() {
        let mut kill_args = vec!["session".to_string(), "kill".to_string()];
        kill_args.extend(sids);
        let (rc, _, err) = s_out(&env.cmd().args(&kill_args).output().unwrap());
        assert_eq!(rc, 0, "session kill all sessions failed: stderr={err}");
    }

    let (rc, _, err) = s_out(&env.cmd().args(["server", "stop", "--if-idle"]).output().unwrap());
    assert_eq!(rc, 0, "server stop --if-idle after killing all sessions failed: stderr={err}");
}

#[test]
fn golden_universal_agent_injection_project_scope_codex_json_and_acp_help() {
    let env = TestEnv::new("agent-universal");

    // 1. `kore acp --help` documents ACP bridge flags cleanly
    let (rc, out, err) = s_out(&env.cmd().args(["acp", "--help"]).output().unwrap());
    assert_eq!(rc, 0, "acp --help failed: stderr={err}");
    assert!(out.contains("--inject-context"), "out={out}");
    assert!(out.contains("--osc-bridge"), "out={out}");
    assert!(out.contains("--osc-log"), "out={out}");

    // 2. `kore __internal skill --feature-session-naming=true` has accurate v2.1 guide & zero stale v2.0 commands
    let (rc, out, err) = s_out(
        &env.cmd()
            .args(["__internal", "skill", "--feature-session-naming=true"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "stderr={err}");
    assert!(out.contains("kore ls"), "missing v2.1 kore ls");
    assert!(out.contains("kore run ") && out.contains("run --wait"), "missing kore run --wait");
    assert!(out.contains("kore acp"), "missing kore acp");
    assert!(out.contains("Session Naming"), "missing session naming guidance");
    assert!(!out.contains("kore session list"), "stale v2.0 command found");
    assert!(!out.contains("kore forward add"), "stale v2.0 command found");
    assert!(!out.contains("kore send-key C-a"), "stale v2.0 command found");

    // 3. `kore __internal session-start --agent codex` emits valid Codex JSON hookSpecificOutput
    let (rc, out, err) = s_out(
        &env.cmd()
            .env("KORE_BLOCK", "block:gold01")
            .env("KORE_SESSION", "session:gold01")
            .args(["__internal", "session-start", "--agent", "codex"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "stderr={err}");
    let cj: serde_json::Value = serde_json::from_str(&out).expect("codex session-start must emit JSON");
    assert_eq!(cj["hookSpecificOutput"]["hookEventName"], "SessionStart");
    assert!(
        cj["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("KORE_BLOCK=block:gold01")
    );

    // 4. `kore skill setup --project --json` writes under CWD (project repo) and NEVER touches $HOME!
    let project_dir = env.root.join("my-repo");
    std::fs::create_dir_all(&project_dir).unwrap();
    let (rc, out, err) = s_out(
        &env.cmd()
            .current_dir(&project_dir)
            .args(["skill", "setup", "--project", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "skill setup --project failed: stderr={err}");
    let pj: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(pj["scope"], "project");
    assert!(
        project_dir.join(".agents/skills/kore/SKILL.md").exists(),
        "universal shared skill should be installed under project root"
    );
    assert!(
        !env.home.join(".agents/skills/kore/SKILL.md").exists(),
        "--project must NOT write into $HOME"
    );

    // 5. `kore skill setup` in an empty $HOME (no detected agents) STILL installs universal ~/.agents/skills/kore/SKILL.md!
    let (rc, _out, err) = s_out(
        &env.cmd()
            .args(["skill", "setup", "--session-naming=true", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(rc, 0, "universal fallback setup failed: stderr={err}");
    let shared_skill = env.home.join(".agents/skills/kore/SKILL.md");
    assert!(shared_skill.exists(), "universal fallback skill must exist");
    let stub = std::fs::read_to_string(&shared_skill).unwrap();
    assert!(stub.contains("kore __internal skill --feature-session-naming=true"));
}
