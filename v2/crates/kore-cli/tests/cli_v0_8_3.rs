//! Kore v0.8.3 CLI E2E: `workspace apply|snapshot|diff|undo`, `--dry-run`
//! impact plans, and `kore mcp` (stdio JSON-RPC) against an isolated daemon.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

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
            "kore-083-e2e-{}-{}-{}",
            tag,
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        let home = root.join("home");
        let rdir = root.join("run");
        std::fs::create_dir_all(&home).unwrap();

        let mut child = Command::new(kore_bin())
            .args([
                "daemon",
                "--allow-root",
                "--runtime-dir",
                rdir.to_str().unwrap(),
                "--label",
                "e2e-083",
            ])
            .env_remove("KORE_SERVER")
            .env_remove("KORE_TOKEN")
            .env_remove("KORE_BLOCK")
            .env_remove("KORE_SESSION")
            .env_remove("KORE_CLIENT")
            .env_remove("KORE_RELAY_URL")
            .env_remove("KORE_RELAY_TOKEN")
            .env_remove("KORE_JOIN_URL")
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

    fn base_cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(kore_bin());
        c.args(args)
            .env_remove("KORE_SERVER")
            .env_remove("KORE_TOKEN")
            .env_remove("KORE_BLOCK")
            .env_remove("KORE_SESSION")
            .env_remove("KORE_CLIENT")
            .env_remove("XDG_RUNTIME_DIR")
            .env("HOME", &self.home)
            .env("KORE_RUNTIME_DIR", &self.rdir)
            .env("KORE_ALLOW_ROOT", "1");
        c
    }

    fn cmd(&self, args: &[&str]) -> Output {
        self.base_cmd(args).output().expect("run kore cli")
    }

    fn cmd_stdin(&self, args: &[&str], input: &str) -> Output {
        let mut c = self.base_cmd(args);
        c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = c.spawn().expect("spawn kore cli");
        if let Some(mut sin) = child.stdin.take() {
            let _ = sin.write_all(input.as_bytes());
        }
        child.wait_with_output().expect("wait kore cli")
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

const MANIFEST: &str = r#"{
  "tabs": [
    { "window_label": "dev", "layout": { "block": { "flavor": "terminal", "label": "shell" } } },
    { "window_label": "preview", "layout": { "split": {
        "direction": "horizontal", "ratio": 0.6,
        "before": { "block": { "flavor": "file", "panel_config": { "path": "/tmp" } } },
        "after":  { "block": { "flavor": "browser", "panel_config": { "url": "http://127.0.0.1:9/" } } }
    } } }
  ]
}"#;

#[test]
fn e2e_workspace_apply_snapshot_diff_undo_and_dry_run() {
    let d = IsolatedDaemon::start("ws");

    // Apply the manifest from stdin.
    let out = d.cmd_stdin(&["workspace", "apply", "-f", "-", "--json"], MANIFEST);
    assert!(
        out.status.success(),
        "workspace apply failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let applied: Value = serde_json::from_slice(&out.stdout).expect("apply JSON");
    assert_eq!(applied["ok"], true);
    let windows = applied["windows"].as_array().unwrap();
    assert_eq!(windows.len(), 2, "expected 2 windows: {applied}");
    assert_eq!(windows[0]["window_id"], windows[0]["window_id"].as_str().unwrap());
    assert_eq!(windows[1]["block_ids"].as_array().unwrap().len(), 2);

    // Snapshot returns the same number of tabs and preserves flavors/labels.
    let snap = d.run_json(&["workspace", "snapshot", "--json"]);
    let tabs = snap["tabs"].as_array().unwrap();
    assert_eq!(tabs.len(), 2, "snapshot tabs: {snap}");
    assert_eq!(tabs[0]["window_label"], "dev");
    assert_eq!(tabs[0]["layout"]["block"]["flavor"], "terminal");
    assert_eq!(tabs[1]["layout"]["split"]["before"]["block"]["flavor"], "file");
    assert_eq!(tabs[1]["layout"]["split"]["after"]["block"]["panel_config"]["url"], "http://127.0.0.1:9/");

    // Diff the original manifest against the live session -> equal.
    let out = d.cmd_stdin(&["workspace", "diff", "-f", "-", "--json"], MANIFEST);
    assert!(out.status.success(), "workspace diff failed: {}", String::from_utf8_lossy(&out.stderr));
    let diff: Value = serde_json::from_slice(&out.stdout).expect("diff JSON");
    assert_eq!(diff["equal"], true, "diff should be equal: {diff}");
    assert_eq!(diff["differences"].as_array().unwrap().len(), 0);

    // A modified manifest reports a difference.
    let changed = MANIFEST.replace("\"label\": \"shell\"", "\"label\": \"renamed\"");
    let out = d.cmd_stdin(&["workspace", "diff", "-f", "-", "--json"], &changed);
    assert!(out.status.success());
    let diff: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(diff["equal"], false, "changed manifest should differ: {diff}");
    assert!(!diff["differences"].as_array().unwrap().is_empty());

    // Dry-run kill must not close anything and must report the risk level.
    let first_block = windows[0]["block_ids"][0].as_str().unwrap().to_string();
    let plan = d.run_json(&["kill", "--dry-run", &first_block]);
    assert_eq!(plan["ok"], true);
    assert_eq!(plan["dry_run"], true);
    assert_eq!(plan["action"], "block.close");
    assert_eq!(plan["risk"], "R3");
    assert_eq!(plan["targets"][0]["block_id"], first_block.as_str());
    let still = d.run_json(&["block", "ls", "--json"]);
    assert!(still["blocks"].as_array().unwrap().iter().any(|b| b["block_id"] == first_block.as_str()),
        "dry-run must not close the block: {still}");

    // Undo closes both windows created by apply.
    let undo = d.run_json(&["workspace", "undo", "--json"]);
    assert_eq!(undo["ok"], true, "undo: {undo}");
    assert_eq!(undo["closed"].as_array().unwrap().len(), 2);
    assert!(undo["residual"].as_array().unwrap().is_empty());

    // A second undo has nothing left.
    let second = d.cmd(&["workspace", "undo", "--json"]);
    assert!(!second.status.success(), "second undo should fail");
    assert_eq!(second.status.code(), Some(1));

    // Bad manifest -> usage error (exit 2).
    let bad = d.cmd_stdin(&["workspace", "apply", "-f", "-"], r#"{"tabs": [], "bogus": 1}"#);
    assert_eq!(bad.status.code(), Some(2), "invalid manifest must exit 2");
}

#[test]
fn e2e_mcp_stdio_initialize_list_and_call() {
    let d = IsolatedDaemon::start("mcp");
    // Ensure at least one session exists for kore_ls.
    let _ = d.run_json(&["ls", "--json"]);

    let mut c = d.base_cmd(&["mcp"]);
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().expect("spawn kore mcp");
    let mut stdin = child.stdin.take().unwrap();
    let requests = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"kore_ls","arguments":{}}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"nope","arguments":{}}}),
    ];
    for r in &requests {
        writeln!(stdin, "{}", serde_json::to_string(r).unwrap()).unwrap();
    }
    drop(stdin);
    let out = child.wait_with_output().expect("wait kore mcp");
    assert!(
        out.status.success(),
        "kore mcp failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lines: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("bad JSON line {l:?}: {e}")))
        .collect();
    // 4 responses (the notification gets no response).
    assert_eq!(lines.len(), 4, "responses: {lines:?}");

    let init = &lines[0];
    assert_eq!(init["id"], 1);
    assert_eq!(init["result"]["serverInfo"]["name"], "kore");
    assert_eq!(init["result"]["capabilities"]["tools"], json!({}));

    let list = &lines[1];
    assert_eq!(list["id"], 2);
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    for want in ["kore_ls", "kore_run", "kore_block_verify", "kore_workspace_apply"] {
        assert!(names.contains(&want), "missing tool {want} in {names:?}");
    }

    let call = &lines[2];
    assert_eq!(call["id"], 3);
    assert_eq!(call["result"]["isError"], false, "kore_ls call: {call}");
    let text = call["result"]["content"][0]["text"].as_str().unwrap();
    let parsed: Value = serde_json::from_str(text).expect("kore_ls output should be JSON");
    assert!(parsed["sessions"].is_array(), "kore_ls JSON: {parsed}");

    let unknown = &lines[3];
    assert_eq!(unknown["id"], 4);
    assert_eq!(unknown["result"]["isError"], true);
}
