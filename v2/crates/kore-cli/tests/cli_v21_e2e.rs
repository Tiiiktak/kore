//! Real end-to-end tests for the Kore v2.1 Agent-Facing CLI against an isolated
//! M3 v2.1 daemon (private temp runtime dir, UDS only, zero leftover shims).
//!
//! Covers: `session`, `window`, `block`/`float`/`unfloat`/`detach`/`attach`/`call`,
//! `split`/`focus`/`zoom`/`move`/`swap`/`resize`, `run --wait`, `send`, `send-key`,
//! `capture`, `wait`, `cp` (`-r`, glob, error codes), `forward`, `client ls`, `actions`,
//! `do`, plus human output, `--json` schemas, and Rex Q16 exit codes (0/1/2/3/4/child).

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

fn kore_bin() -> &'static str {
    env!("CARGO_BIN_EXE_kore")
}

struct IsolatedDaemon {
    root: PathBuf,
    home: PathBuf,
    rdir: PathBuf,
    child: Child,
}

impl IsolatedDaemon {
    fn start(tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "kore-v21-e2e-{}-{}-{}",
            tag,
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        let home = root.join("home");
        let rdir = root.join("run");
        std::fs::create_dir_all(&home).unwrap();
        // Do NOT pre-create `rdir` with 0755; let `kore daemon` create it with strict 0700.

        let mut child = Command::new(kore_bin())
            .args([
                "daemon",
                "--allow-root",
                "--runtime-dir",
                rdir.to_str().unwrap(),
                "--label",
                "e2e-v21",
            ])
            .env_remove("KORE_SERVER")
            .env_remove("KORE_TOKEN")
            .env_remove("KORE_BLOCK")
            .env_remove("KORE_SESSION")
            .env_remove("KORE_CLIENT")
            .env_remove("KORE_RELAY_URL")
            .env_remove("KORE_RELAY_TOKEN")
            .env_remove("KORE_JOIN_URL")
            .env_remove("REX_BLOCK")
            .env_remove("REX_SESSION")
            .env_remove("REX_CLIENT")
            .env_remove("REX_SERVER")
            .env_remove("XDG_RUNTIME_DIR")
            .env("HOME", &home)
            .env("KORE_RUNTIME_DIR", &rdir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn isolated kore daemon");

        let sock = rdir.join("daemon.sock");
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if sock.exists() && std::os::unix::net::UnixStream::connect(&sock).is_ok() {
                return Self {
                    root,
                    home,
                    rdir,
                    child,
                };
            }
            if let Ok(Some(st)) = child.try_wait() {
                let mut err = String::new();
                if let Some(mut se) = child.stderr.take() {
                    let _ = std::io::Read::read_to_string(&mut se, &mut err);
                }
                panic!("isolated daemon exited early ({st}): {err}");
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        panic!("isolated daemon socket {} did not become ready", sock.display());
    }

    fn cmd(&self, args: &[&str]) -> Output {
        Command::new(kore_bin())
            .args(args)
            .env_remove("KORE_SERVER")
            .env_remove("KORE_TOKEN")
            .env_remove("KORE_BLOCK")
            .env_remove("KORE_SESSION")
            .env_remove("KORE_CLIENT")
            .env_remove("REX_BLOCK")
            .env_remove("REX_SESSION")
            .env_remove("REX_CLIENT")
            .env_remove("REX_SERVER")
            .env_remove("XDG_RUNTIME_DIR")
            .env("HOME", &self.home)
            .env("KORE_RUNTIME_DIR", &self.rdir)
            .env("KORE_ALLOW_ROOT", "1")
            .output()
            .expect("run kore cli")
    }

    fn run_ok(&self, args: &[&str]) -> String {
        let out = self.cmd(args);
        assert!(
            out.status.success(),
            "kore {args:?} failed (rc={:?}):\nstdout={}\nstderr={}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).to_string()
    }

    fn run_json(&self, args: &[&str]) -> Value {
        let stdout = self.run_ok(args);
        serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("invalid JSON from kore {args:?}: {e}\nraw={stdout:?}"))
    }
}

impl Drop for IsolatedDaemon {
    fn drop(&mut self) {
        // Destroy all sessions first so shims exit cleanly.
        let out = self.cmd(&["--autostart=false", "ls", "-q"]);
        if out.status.success() {
            let ids: Vec<String> = String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();
            if !ids.is_empty() {
                let mut args = vec!["--autostart=false", "session", "kill"];
                let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
                args.extend(refs);
                let _ = self.cmd(&args);
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        kill_stragglers(&self.root);
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn kill_stragglers(root: &Path) {
    let _ = root;
    #[cfg(target_os = "linux")]
    {
        let needle = root.to_string_lossy().to_string();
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
                            libc::kill(pid, libc::SIGKILL);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn e2e_v21_sessions_windows_blocks_float_and_layout() {
    let d = IsolatedDaemon::start("layout");

    // 1. Fresh daemon starts with seeded `default` session; `kore kill <session_id>`
    //    MUST NOT destroy sessions (blocks only, exit 3); `kore session kill <sid>` destroys it.
    let init_ls = d.run_json(&["ls", "--json"]);
    for s in init_ls["sessions"].as_array().unwrap() {
        let sid = s["session_id"].as_str().unwrap();
        let refused = d.cmd(&["kill", sid]);
        assert_eq!(refused.status.code(), Some(3), "kore kill must refuse session IDs");
        assert_eq!(d.run_ok(&["session", "kill", sid]), "");
    }
    assert_eq!(d.run_ok(&["ls"]), "LABEL  ID\n");
    let empty_ls = d.run_json(&["ls", "--json"]);
    assert_eq!(empty_ls["sessions"].as_array().unwrap().len(), 0);

    // 2. Unreachable server with --autostart=false exits 4.
    let unreach = d.cmd(&[
        "--autostart=false",
        "-S",
        &format!("unix://{}/no-such.sock", d.rdir.display()),
        "ls",
    ]);
    assert_eq!(unreach.status.code(), Some(4));

    // 3. Create sessions (`new` and `session new`).
    let s1_json = d.run_json(&["new", "alpha", "--window", "main", "--json"]);
    let s1_id = s1_json["session_id"].as_str().unwrap().to_string();
    let b1_id = s1_json["initial_windows"][0]["block_ids"][0]
        .as_str()
        .unwrap()
        .to_string();
    assert!(s1_id.starts_with("session:"));
    assert!(b1_id.starts_with("block:"));

    let s2_human = d.run_ok(&["session", "new", "beta"]);
    let s2_id = s2_human.trim().to_string();
    assert!(s2_id.starts_with("session:"));

    // 4. `ls` human (short vs --short=false vs -q) & `session inspect` (human + --json).
    let ls_human = d.run_ok(&["ls"]);
    assert!(ls_human.starts_with("LABEL"));
    assert!(ls_human.contains("alpha"));
    assert!(ls_human.contains("beta"));
    let ls_quiet = d.run_ok(&["session", "ls", "-q"]);
    assert!(ls_quiet.contains(&s1_id));
    assert!(ls_quiet.contains(&s2_id));
    let ls_full = d.run_ok(&["ls", "--short=false"]);
    assert!(ls_full.contains(&s1_id));

    let insp_human = d.run_ok(&["session", "inspect", "alpha"]);
    assert!(insp_human.contains(&format!("session: {s1_id}")));
    assert!(insp_human.contains("label: alpha"));
    let insp_json = d.run_json(&["session", "inspect", "alpha", "--json"]);
    assert_eq!(insp_json["session_id"], s1_id);
    assert!(insp_json["clients"].is_array());
    assert_eq!(insp_json["windows"].as_array().unwrap().len(), 1);

    // 5. `session rename`, `session move`, `session focus`.
    assert_eq!(d.run_ok(&["session", "rename", "alpha", "alpha-renamed"]), "");
    assert_eq!(d.run_ok(&["session", "move", "beta", "--index", "1"]), "");
    let after_move = d.run_json(&["ls", "--json"]);
    assert_eq!(after_move["sessions"][0]["label"], "beta");
    assert_eq!(after_move["sessions"][1]["label"], "alpha-renamed");
    assert_eq!(d.run_ok(&["session", "focus", "alpha-renamed"]), "");

    // 6. CLI validation & Q16 exit codes (control char -> 2, long label -> 2, not found -> 3, ambiguous -> 3).
    let ctrl_err = d.cmd(&["session", "inspect", "bad\nquery"]);
    assert_eq!(ctrl_err.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&ctrl_err.stderr).contains("contains a control character"));

    let long_label = "x".repeat(129);
    let lbl_err = d.cmd(&["new", &long_label]);
    assert_eq!(lbl_err.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&lbl_err.stderr).contains("at most 128 characters"));

    let nf_err = d.cmd(&["session", "inspect", "does-not-exist"]);
    assert_eq!(nf_err.status.code(), Some(3));

    // Atomic session kill: valid + invalid session destroys NEITHER (exit 3).
    let atomic_kill = d.cmd(&["session", "kill", "beta", "nonexistent-session"]);
    assert_eq!(atomic_kill.status.code(), Some(3));
    assert!(d.run_ok(&["ls", "-q"]).contains(&s2_id));

    // Duplicate label ambiguity -> exit 3 with candidate lines.
    let dup1 = d.run_ok(&["new", "dup-label"]).trim().to_string();
    let dup2 = d.run_ok(&["new", "dup-label"]).trim().to_string();
    let amb = d.cmd(&["session", "inspect", "dup-label"]);
    assert_eq!(amb.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&amb.stderr).contains("is ambiguous"));
    assert_eq!(d.run_ok(&["session", "kill", &dup1, &dup2]), "");

    // 7. Window lifecycle: `new`, `ls`, `inspect`, `rename`, `focus`, `move` (reorder + transfer), `close`.
    let w2_json = d.run_json(&["window", "new", "-s", "alpha-renamed", "tab2", "--json"]);
    let w2_id = w2_json["window_id"].as_str().unwrap().to_string();
    let w3_id = d
        .run_ok(&["window", "new", "-s", "alpha-renamed", "tab3"])
        .trim()
        .to_string();
    assert!(w3_id.starts_with("window:"));

    let wls_human = d.run_ok(&["window", "ls", "-s", "alpha-renamed"]);
    assert!(wls_human.contains("tab2"));
    assert!(wls_human.contains("tab3"));
    let wls_json = d.run_json(&["window", "ls", "-s", "alpha-renamed", "--json"]);
    assert_eq!(wls_json["windows"].as_array().unwrap().len(), 3);

    let winsp = d.run_json(&["window", "inspect", "-s", "alpha-renamed", "tab2", "--json"]);
    assert_eq!(winsp["session_id"], s1_id);
    assert_eq!(winsp["window_id"], w2_id);

    assert_eq!(d.run_ok(&["window", "rename", "-s", "alpha-renamed", "tab2", "tab2-ren"]), "");
    assert_eq!(d.run_ok(&["window", "focus", "-s", "alpha-renamed", "1"]), "");
    assert_eq!(d.run_ok(&["window", "focus", "-s", "alpha-renamed", "next", "--wrap"]), "");

    // `--index 0` -> exit 2
    let bad_idx = d.cmd(&["window", "move", "-s", "alpha-renamed", "tab3", "--index", "0"]);
    assert_eq!(bad_idx.status.code(), Some(2));

    assert_eq!(d.run_ok(&["window", "move", "-s", "alpha-renamed", "tab3", "--index", "1"]), "");
    assert_eq!(
        d.run_ok(&["window", "move", "-s", "alpha-renamed", "tab3", "--to", "beta", "--focus"]),
        ""
    );
    let beta_wins = d.run_json(&["window", "ls", "-s", "beta", "--json"]);
    assert_eq!(beta_wins["windows"].as_array().unwrap().len(), 2);
    assert_eq!(d.run_ok(&["window", "close", "-s", "beta", "tab3"]), "");

    // 8. Split, Block inspect/rename/float/unfloat/detach/attach/call, Focus, Zoom, Swap, Move, Resize!
    assert_eq!(d.run_ok(&["window", "focus", "-s", "alpha-renamed", "main"]), "");
    let bad_ratio = d.cmd(&["split", "-s", "alpha-renamed", "--ratio", "0"]);
    assert_eq!(bad_ratio.status.code(), Some(2));

    let sp = d.run_json(&[
        "split",
        "-s",
        "alpha-renamed",
        "-b",
        &b1_id,
        "--split",
        "right",
        "--ratio",
        "40",
        "--label",
        "pane-two",
        "--json",
    ]);
    let b2_id = sp["block_ids"][0].as_str().unwrap().to_string();
    assert!(b2_id.starts_with("block:"));

    let bls_human = d.run_ok(&["block", "ls", "-s", "alpha-renamed"]);
    assert!(bls_human.contains("WINDOW"));
    assert!(bls_human.contains("pane-two"));
    let bls_json = d.run_json(&["block", "ls", "-s", "alpha-renamed", "--json"]);
    assert!(bls_json["blocks"].as_array().unwrap().len() >= 3);

    let binsp = d.run_json(&["block", "inspect", "-s", "alpha-renamed", &b2_id, "--json"]);
    assert_eq!(binsp["session_id"], s1_id);
    assert_eq!(binsp["block"]["label"], "pane-two");
    assert!(binsp["api"]["methods"].is_object());

    assert_eq!(d.run_ok(&["block", "rename", "-s", "alpha-renamed", &b2_id, "pane-2"]), "");

    // Float & Unfloat
    let fl = d.run_json(&[
        "block",
        "float",
        "-s",
        "alpha-renamed",
        &b2_id,
        "--bounds",
        "0.1,0.1,0.5,0.5",
        "--json",
    ]);
    assert!(fl["layer_id"].as_str().unwrap().starts_with("layer:"));
    let win_floating = d.run_json(&["window", "inspect", "-s", "alpha-renamed", "main", "--json"]);
    assert!(
        win_floating["layers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["kind"] == "floating"),
        "expected floating layer after block float: {win_floating}"
    );
    assert_eq!(
        d.run_ok(&["block", "unfloat", "-s", "alpha-renamed", &b2_id, "--anchor", &b1_id]),
        ""
    );

    // Detach & Attach
    assert_eq!(d.run_ok(&["block", "detach", "-s", "alpha-renamed", &b2_id]), "");
    let after_detach = d.run_json(&["block", "inspect", "-s", "alpha-renamed", &b2_id, "--json"]);
    assert_eq!(after_detach["block"]["placement"], "detached");
    assert_eq!(
        d.run_ok(&[
            "block",
            "attach",
            "-s",
            "alpha-renamed",
            &b2_id,
            "--anchor",
            &b1_id,
            "--split",
            "right"
        ]),
        ""
    );
    let after_attach = d.run_json(&["block", "inspect", "-s", "alpha-renamed", &b2_id, "--json"]);
    assert_eq!(after_attach["block"]["placement"], "placed");

    // Focus, Zoom, Swap, Move, Resize
    assert_eq!(d.run_ok(&["focus", "-s", "alpha-renamed", "left"]), "");
    assert_eq!(d.run_ok(&["focus", "-s", "alpha-renamed", "next", "--wrap"]), "");
    assert_eq!(d.run_ok(&["zoom", "-s", "alpha-renamed", "-b", &b1_id, "--on"]), "");
    let zoomed = d.run_json(&["window", "inspect", "-s", "alpha-renamed", "main", "--json"]);
    assert_eq!(zoomed["zoomed_block_id"], b1_id);
    assert_eq!(d.run_ok(&["zoom", "-s", "alpha-renamed", "-b", &b1_id, "--off"]), "");

    assert_eq!(d.run_ok(&["swap", "-s", "alpha-renamed", &b1_id, &b2_id]), "");
    // `swap A A` is rejected by server `bad_request` -> exit 1 (NOT exit 2!)
    let swap_same = d.cmd(&["swap", "-s", "alpha-renamed", &b1_id, &b1_id]);
    assert_eq!(swap_same.status.code(), Some(1));

    assert_eq!(d.run_ok(&["move", "-s", "alpha-renamed", &b2_id, "below", &b1_id, "--ratio", "35"]), "");
    assert_eq!(d.run_ok(&["resize", "-s", "alpha-renamed", &b1_id, "--ratio", "60"]), "");
    let resized = d.run_json(&["window", "inspect", "-s", "alpha-renamed", "main", "--json"]);
    let ratio = resized["layers"][0]["layout"]["split"]["ratio"].as_f64().unwrap();
    assert!((ratio - 0.60).abs() < 1e-6, "expected resized ratio 0.60, got {ratio}");

    // `block call` validation (bad JSON -> exit 2, unknown method -> exit 1 with Rex methods list)
    let bc_bad_json = d.cmd(&["block", "call", "-s", "alpha-renamed", "-b", &b1_id, "process", "{bad"]);
    assert_eq!(bc_bad_json.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bc_bad_json.stderr).contains("invalid JSON in argument"));

    let bc_unknown = d.cmd(&["block", "call", "-s", "alpha-renamed", "-b", &b1_id, "no_such_method"]);
    assert_eq!(bc_unknown.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&bc_unknown.stderr).contains("has no method \"no_such_method\""));

    // `block types`
    let btypes = d.run_json(&["block", "types", "--json"]);
    assert!(!btypes["creators"].as_array().unwrap().is_empty());

    // `block close`
    assert_eq!(d.run_ok(&["block", "close", "-s", "alpha-renamed", &b2_id]), "");
}

#[test]
fn e2e_v21_run_wait_send_key_capture_cp_client_actions_and_forward() {
    let d = IsolatedDaemon::start("io");

    // Seed one session with a shell in a dedicated temp cwd.
    let work_dir = d.home.join("work");
    std::fs::create_dir_all(&work_dir).unwrap();
    let s_json = d.run_json(&[
        "new",
        "agent",
        "-c",
        work_dir.to_str().unwrap(),
        "--json",
        "--",
        "/bin/sh",
    ]);
    let shell_bid = s_json["initial_windows"][0]["block_ids"][0]
        .as_str()
        .unwrap()
        .to_string();

    // 1. `run --wait` exit 0 (human) and non-zero exit 7 (`--json` passthrough + stderr).
    let run0 = d.run_ok(&["run", "-s", "agent", "--wait", "--", "/bin/sh", "-c", "exit 0"]);
    assert!(run0.trim().starts_with("block:"));

    let run7 = d.cmd(&["run", "-s", "agent", "--wait", "--json", "--", "/bin/sh", "-c", "exit 7"]);
    assert_eq!(run7.status.code(), Some(7));
    let run7_val: Value = serde_json::from_slice(&run7.stdout).expect("run --wait --json stdout");
    assert!(run7_val["block_ids"][0].as_str().unwrap().starts_with("block:"));
    assert!(String::from_utf8_lossy(&run7.stderr).contains("exit status 7"));

    // 2. `send` + `send-key` (Rex syntax) + `capture` (and reject `--ansi` -> exit 2).
    assert_eq!(
        d.run_ok(&["send", "-s", "agent", "-b", &shell_bid, "echo KORE_E2E_TOKEN_42"]),
        ""
    );
    assert_eq!(
        d.run_ok(&["send-key", "-s", "agent", "-b", &shell_bid, "enter"]),
        ""
    );

    let deadline = Instant::now() + Duration::from_secs(6);
    let mut captured = String::new();
    while Instant::now() < deadline {
        captured = d.run_ok(&["capture", "-s", "agent", "-b", &shell_bid, "--trim"]);
        if captured.contains("KORE_E2E_TOKEN_42") {
            break;
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    assert!(
        captured.contains("KORE_E2E_TOKEN_42") && captured.ends_with('\n'),
        "capture did not contain expected marker: {captured:?}"
    );

    // Rex key syntax & error codes
    assert_eq!(d.run_ok(&["send-key", "-s", "agent", "-b", &shell_bid, "ctrl+c"]), "");
    assert_eq!(d.run_ok(&["send-key", "-s", "agent", "-b", &shell_bid, "G"]), "");
    let bad_key = d.cmd(&["send-key", "-s", "agent", "-b", &shell_bid, "NotARealKeyXYZ"]);
    assert_eq!(bad_key.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bad_key.stderr).contains("unknown key"));

    let bad_cap = d.cmd(&["capture", "--ansi"]);
    assert_eq!(bad_cap.status.code(), Some(2));

    // 3. `wait --for` expiry exits 1 and leaves the block alive.
    let wait_exp = d.cmd(&["wait", "-s", "agent", &shell_bid, "--for", "200ms"]);
    assert_eq!(wait_exp.status.code(), Some(1));
    assert!(d.run_ok(&["block", "inspect", "-s", "agent", &shell_bid]).contains(&shell_bid));

    // 4. `cp`: upload file, download file, `-r` directory, remote glob, and exact Rex exit codes.
    let local_src = d.root.join("local-src");
    let local_dst = d.root.join("local-dst");
    std::fs::create_dir_all(local_src.join("sub")).unwrap();
    std::fs::create_dir_all(&local_dst).unwrap();
    std::fs::write(local_src.join("hello.txt"), b"hello-kore-v21\n").unwrap();
    std::fs::write(local_src.join("sub/a.txt"), b"file-a").unwrap();
    std::fs::write(local_src.join("sub/b.txt"), b"file-b").unwrap();

    // Upload file relative to block cwd (`-b <shell_bid>`)
    assert_eq!(
        d.run_ok(&[
            "cp",
            "-s",
            "agent",
            "-b",
            &shell_bid,
            local_src.join("hello.txt").to_str().unwrap(),
            ":uploaded.txt"
        ]),
        ""
    );
    assert_eq!(
        std::fs::read(work_dir.join("uploaded.txt")).unwrap(),
        b"hello-kore-v21\n"
    );

    // Download file back
    let dl_file = local_dst.join("downloaded.txt");
    assert_eq!(
        d.run_ok(&[
            "cp",
            "-s",
            "agent",
            "-b",
            &shell_bid,
            ":uploaded.txt",
            dl_file.to_str().unwrap()
        ]),
        ""
    );
    assert_eq!(std::fs::read(&dl_file).unwrap(), b"hello-kore-v21\n");

    // Upload dir without -r -> exit 2
    let dir_no_r = d.cmd(&[
        "cp",
        "-s",
        "agent",
        "-b",
        &shell_bid,
        local_src.join("sub").to_str().unwrap(),
        ":sub_copy",
    ]);
    assert_eq!(dir_no_r.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&dir_no_r.stderr).contains("is a directory; copying one needs recursion"));

    // Upload dir with -r -> exit 0
    assert_eq!(
        d.run_ok(&[
            "cp",
            "-r",
            "-s",
            "agent",
            "-b",
            &shell_bid,
            local_src.join("sub").to_str().unwrap(),
            ":sub_copy"
        ]),
        ""
    );
    assert_eq!(std::fs::read(work_dir.join("sub_copy/a.txt")).unwrap(), b"file-a");
    assert_eq!(std::fs::read(work_dir.join("sub_copy/b.txt")).unwrap(), b"file-b");

    // Download remote glob `:sub_copy/*.txt`
    let glob_dst = local_dst.join("glob_out");
    std::fs::create_dir_all(&glob_dst).unwrap();
    assert_eq!(
        d.run_ok(&[
            "cp",
            "-s",
            "agent",
            "-b",
            &shell_bid,
            ":sub_copy/*.txt",
            glob_dst.to_str().unwrap()
        ]),
        ""
    );
    assert_eq!(std::fs::read(glob_dst.join("a.txt")).unwrap(), b"file-a");
    assert_eq!(std::fs::read(glob_dst.join("b.txt")).unwrap(), b"file-b");

    // Missing local/remote/glob -> exit 1
    assert_eq!(
        d.cmd(&["cp", local_src.join("nope.txt").to_str().unwrap(), ":x"]).status.code(),
        Some(1)
    );
    assert_eq!(
        d.cmd(&["cp", ":no-such-remote.txt", local_dst.to_str().unwrap()]).status.code(),
        Some(1)
    );
    assert_eq!(
        d.cmd(&["cp", "-s", "agent", "-b", &shell_bid, ":sub_copy/*.nomatch", local_dst.to_str().unwrap()])
            .status
            .code(),
        Some(1)
    );

    // 5. `client ls` + `actions` + `forward` + `do`
    let cls_human = d.run_ok(&["client", "ls"]);
    assert!(cls_human.starts_with("LABEL"));
    let cls_json = d.run_json(&["client", "ls", "--json"]);
    assert!(cls_json["clients"].is_array());

    let act_human = d.run_ok(&["actions"]);
    assert!(act_human.starts_with("NAME"));
    assert!(act_human.contains("kore.terminal.write"));
    let act_json = d.run_json(&["actions", "--json"]);
    assert!(!act_json["actions"].as_array().unwrap().is_empty());

    let fls_human = d.run_ok(&["forward", "ls"]);
    assert!(fls_human.starts_with("STATE"));
    let fls_json = d.run_json(&["forward", "ls", "--json"]);
    assert_eq!(fls_json["forwards"].as_array().unwrap().len(), 0);
    assert_eq!(d.cmd(&["forward", "new", "-L", "not-a-spec"]).status.code(), Some(2));
    assert_eq!(
        d.cmd(&["forward", "new", "-s", "no-such-sess", "-L", "127.0.0.1:0:127.0.0.1:80"])
            .status
            .code(),
        Some(3)
    );
    assert_eq!(d.cmd(&["forward", "close", "nonexistent-fwd"]).status.code(), Some(3));
    assert_eq!(d.cmd(&["forward", "open", "8080", "--json"]).status.code(), Some(2));

    // `do` invalid JSON args -> exit 2; `-e` evaluates over WS v2.1 `client.action` -> exit 0
    assert_eq!(d.cmd(&["do", "--args", "{bad", "pane.split"]).status.code(), Some(2));
    let do_eval = d.cmd(&["do", "-e", "return 1"]);
    assert_eq!(do_eval.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&do_eval.stdout).trim(), "1");
}

#[test]
fn e2e_v21_streaming_events_window_wait_and_live_forward() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    let d = IsolatedDaemon::start("stream");

    // 1. Live WS `kore.control.v2` streaming via `kore events --all --json`
    let ev_child = Command::new(kore_bin())
        .args(["events", "--all", "--json"])
        .env_remove("KORE_SERVER")
        .env_remove("KORE_TOKEN")
        .env_remove("KORE_BLOCK")
        .env_remove("KORE_SESSION")
        .env_remove("XDG_RUNTIME_DIR")
        .env("HOME", &d.home)
        .env("KORE_RUNTIME_DIR", &d.rdir)
        .env("KORE_ALLOW_ROOT", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn kore events");

    std::thread::sleep(Duration::from_millis(180));
    let ev_sess = d.run_ok(&["new", "ev-sess"]).trim().to_string();
    let ev_win = d.run_ok(&["window", "new", "-s", &ev_sess, "ev-win"]).trim().to_string();

    // Also test `kore wait` on a window target!
    let win_wait_child = Command::new(kore_bin())
        .args(["wait", "-s", &ev_sess, &ev_win, "--json"])
        .env_remove("KORE_SERVER")
        .env_remove("KORE_TOKEN")
        .env_remove("XDG_RUNTIME_DIR")
        .env("HOME", &d.home)
        .env("KORE_RUNTIME_DIR", &d.rdir)
        .env("KORE_ALLOW_ROOT", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn kore wait on window");

    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(d.run_ok(&["window", "close", "-s", &ev_sess, &ev_win]), "");
    let ww_out = win_wait_child.wait_with_output().expect("wait window close");
    assert!(
        ww_out.status.success(),
        "kore wait on window failed: stderr={}",
        String::from_utf8_lossy(&ww_out.stderr)
    );
    let ww_json: Value = serde_json::from_slice(&ww_out.stdout).expect("window wait json");
    assert_eq!(ww_json["window_id"], ev_win);

    // Interrupt `kore events` with SIGINT and verify events were streamed as NDJSON + exit 130.
    unsafe {
        libc::kill(ev_child.id() as i32, libc::SIGINT);
    }
    let ev_out = ev_child.wait_with_output().expect("wait events");
    assert_eq!(
        ev_out.status.code(),
        Some(130),
        "events SIGINT must exit 130; stderr={}",
        String::from_utf8_lossy(&ev_out.stderr)
    );
    let ev_lines: Vec<Value> = String::from_utf8_lossy(&ev_out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("valid NDJSON event"))
        .collect();
    assert!(
        ev_lines.iter().any(|v| v["type"] == "session_created"),
        "expected session_created event in stream: {ev_lines:?}"
    );

    // 2. Live `kore forward new -L` + real TCP echo + `forward ls` + `forward close --all`
    let echo_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let echo_port = echo_listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        if let Ok((mut s, _)) = echo_listener.accept() {
            let _ = s.write_all(b"PONG_V21\n");
            let _ = s.flush();
        }
    });

    let listen_port = {
        let tmp = TcpListener::bind("127.0.0.1:0").unwrap();
        tmp.local_addr().unwrap().port()
    };
    let spec = format!("127.0.0.1:{listen_port}:127.0.0.1:{echo_port}");
    let fwd_child = Command::new(kore_bin())
        .args(["forward", "new", "-s", &ev_sess, "-L", &spec])
        .env_remove("KORE_SERVER")
        .env_remove("KORE_TOKEN")
        .env_remove("XDG_RUNTIME_DIR")
        .env("HOME", &d.home)
        .env("KORE_RUNTIME_DIR", &d.rdir)
        .env("KORE_ALLOW_ROOT", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn kore forward new");

    let mut got_pong = String::new();
    let dl = Instant::now() + Duration::from_secs(5);
    while Instant::now() < dl {
        if let Ok(mut conn) = std::net::TcpStream::connect(format!("127.0.0.1:{listen_port}")) {
            let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = conn.read_to_string(&mut got_pong);
            if !got_pong.is_empty() {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(60));
    }
    assert_eq!(got_pong, "PONG_V21\n");

    let fls = d.run_json(&["forward", "ls", "--json"]);
    assert_eq!(fls["forwards"].as_array().unwrap().len(), 1);
    assert_eq!(d.run_ok(&["forward", "close", "--all"]), "");
    let fwd_out = fwd_child.wait_with_output().expect("wait forward new exit");
    assert!(
        fwd_out.status.success(),
        "forward new should exit 0 after forward close --all; stderr={}",
        String::from_utf8_lossy(&fwd_out.stderr)
    );

    // 3. `kore forward open --url-only` rewrites URL and exits 0 on SIGINT.
    let mut open_child = Command::new(kore_bin())
        .args([
            "forward",
            "open",
            "--url-only",
            &format!("http://127.0.0.1:{echo_port}/hello"),
        ])
        .env_remove("KORE_SERVER")
        .env_remove("KORE_TOKEN")
        .env_remove("XDG_RUNTIME_DIR")
        .env("HOME", &d.home)
        .env("KORE_RUNTIME_DIR", &d.rdir)
        .env("KORE_ALLOW_ROOT", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn kore forward open");

    let mut reader = BufReader::new(open_child.stdout.take().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).expect("read rewritten url");
    assert!(
        line.starts_with("http://localhost:") && line.trim().ends_with("/hello"),
        "unexpected rewritten URL: {line:?}"
    );
    unsafe {
        libc::kill(open_child.id() as i32, libc::SIGINT);
    }
    let open_status = open_child.wait().expect("wait forward open");
    assert!(open_status.success());
}
