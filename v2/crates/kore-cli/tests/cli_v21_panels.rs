//! CLI E2E tests for polymorphic panels (`kore open --flavor`, `kore split --flavor`,
//! `kore block set-config`, `kore tab`/`kore panel` aliases, `kore view`, `kore api describe`,
//! and `kore __internal skill`).

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;
use uuid::Uuid;

fn kore_bin() -> &'static str {
    env!("CARGO_BIN_EXE_kore")
}

struct CliDaemon {
    root: PathBuf,
    rdir: PathBuf,
    home: PathBuf,
    child: Child,
}

impl CliDaemon {
    fn start(tag: &str) -> Self {
        let base = if cfg!(target_os = "macos") {
            PathBuf::from("/tmp")
        } else {
            std::env::temp_dir()
        };
        let root = base.join(format!(
            "kclip-{tag}-{}-{}",
            std::process::id(),
            &Uuid::new_v4().simple().to_string()[..6]
        ));
        let rdir = root.join("rt");
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        // Let `kore daemon` create `rdir` with strict 0700 permissions.

        let mut child = Command::new(kore_bin())
            .args(["daemon", "--allow-root", "--runtime-dir", rdir.to_str().unwrap()])
            .env("HOME", &home)
            .env("KORE_RUNTIME_DIR", &rdir)
            .env("KORE_ALLOW_ROOT", "1")
            .env_remove("KORE_SERVER")
            .env_remove("KORE_TOKEN")
            .env_remove("KORE_BLOCK")
            .env_remove("KORE_SESSION")
            .env_remove("KORE_WINDOW")
            .env_remove("XDG_RUNTIME_DIR")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn kore daemon");

        let sock = rdir.join("daemon.sock");
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if sock.exists() && std::os::unix::net::UnixStream::connect(&sock).is_ok() {
                break;
            }
            if let Ok(Some(st)) = child.try_wait() {
                let mut err = String::new();
                if let Some(mut se) = child.stderr.take() {
                    let _ = std::io::Read::read_to_string(&mut se, &mut err);
                }
                panic!("daemon exited early ({st}): {err}");
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        assert!(sock.exists(), "daemon.sock did not appear in time");

        Self {
            root,
            rdir,
            home,
            child,
        }
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let out = Command::new(kore_bin())
            .args(args)
            .env("HOME", &self.home)
            .env("KORE_RUNTIME_DIR", &self.rdir)
            .env("KORE_ALLOW_ROOT", "1")
            .env_remove("KORE_SERVER")
            .env_remove("KORE_TOKEN")
            .env_remove("KORE_BLOCK")
            .env_remove("KORE_SESSION")
            .env_remove("KORE_WINDOW")
            .env_remove("XDG_RUNTIME_DIR")
            .output()
            .expect("run kore cli");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }
}

impl Drop for CliDaemon {
    fn drop(&mut self) {
        let _ = self.run(&["server", "stop"]);
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn cli_polymorphic_panels_open_split_set_config_view_and_skill() {
    let d = CliDaemon::start("poly");

    // 1. Create a session starting with a `file` panel (0 PTYs)
    let (rc, out, err) = d.run(&[
        "new",
        "demo",
        "--flavor",
        "file",
        "--path",
        "/tmp/repo",
        "--json",
    ]);
    assert_eq!(rc, 0, "kore new --flavor file failed: stderr={err}");
    let sc: Value = serde_json::from_str(&out).unwrap();
    let sid = sc["session_id"].as_str().unwrap().to_string();

    // 2. Open a new `browser` Tab via `kore open --flavor browser --url ...`
    let (rc, out, err) = d.run(&[
        "open",
        "-s",
        &sid,
        "--flavor",
        "browser",
        "--url",
        "http://localhost:3000",
        "--window-label",
        "PreviewTab",
        "--json",
    ]);
    assert_eq!(rc, 0, "kore open --flavor browser failed: stderr={err}");
    let open_j: Value = serde_json::from_str(&out).unwrap();
    let browser_bid = open_j["block_ids"][0].as_str().unwrap().to_string();

    // 3. Split right with a `file` panel via `kore split --direction right --flavor file --path ...`
    let (rc, out, err) = d.run(&[
        "split",
        "-s",
        &sid,
        "-b",
        &browser_bid,
        "--direction",
        "right",
        "--flavor",
        "file",
        "--path",
        "/tmp/repo/src",
        "--json",
    ]);
    assert_eq!(rc, 0, "kore split --flavor file failed: stderr={err}");
    let split_j: Value = serde_json::from_str(&out).unwrap();
    let file_bid = split_j["block_ids"][0].as_str().unwrap().to_string();

    // 4. Update browser panel config via `kore panel set-config` (using `panel` alias!)
    let (rc, out, err) = d.run(&[
        "panel",
        "set-config",
        &browser_bid,
        "-s",
        &sid,
        "--url",
        "http://localhost:5173",
        "--json",
    ]);
    assert_eq!(rc, 0, "kore panel set-config failed: stderr={err}");
    let cfg_j: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(cfg_j["block_id"], browser_bid);
    assert_eq!(cfg_j["panel_config"]["url"], "http://localhost:5173");

    // 5. Inspect via `kore view --all --json` and human `kore view` + `kore tab ls`
    let (rc, out, err) = d.run(&["view", "--all", "--json"]);
    assert_eq!(rc, 0, "kore view --all --json failed: stderr={err}");
    let view_j: Value = serde_json::from_str(&out).unwrap();
    assert!(view_j["node_id"].is_string());
    let demo_sess = view_j["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["session_id"] == sid)
        .expect("demo session must appear in kore view --all --json");
    let tabs = demo_sess["windows"].as_array().unwrap();
    assert_eq!(tabs.len(), 2);

    let (rc, human_view, err) = d.run(&["view", "-A"]);
    assert_eq!(rc, 0, "kore view -A failed: stderr={err}");
    assert!(human_view.contains("Node:"), "view missing Node header:\n{human_view}");
    assert!(human_view.contains("flavor=browser"), "view missing browser flavor:\n{human_view}");
    assert!(human_view.contains("url=http://localhost:5173"), "view missing updated url:\n{human_view}");
    assert!(human_view.contains("path=/tmp/repo/src"), "view missing file path:\n{human_view}");

    let (rc, tab_ls, err) = d.run(&["tab", "ls", "-s", &sid]);
    assert_eq!(rc, 0, "kore tab ls failed: stderr={err}");
    assert!(tab_ls.contains("PreviewTab"));

    let (rc, block_ls, err) = d.run(&["block", "ls", "-s", &sid]);
    assert_eq!(rc, 0, "kore block ls failed: stderr={err}");
    assert!(block_ls.contains("CONFIG"));
    assert!(block_ls.contains("url=http://localhost:5173"));
    assert!(block_ls.contains(&file_bid[file_bid.len() - 6..]));

    // 6. Verify `kore api describe session.set_block_config --json` and `kore __internal skill`
    let (rc, desc_out, err) = d.run(&["api", "describe", "session.set_block_config", "--json"]);
    assert_eq!(rc, 0, "api describe session.set_block_config failed: stderr={err}");
    let desc_j: Value = serde_json::from_str(&desc_out).unwrap();
    assert_eq!(desc_j["name"], "session.set_block_config");

    let (rc, skill_out, err) = d.run(&["__internal", "skill"]);
    assert_eq!(rc, 0, "__internal skill failed: stderr={err}");
    assert!(skill_out.contains("Host Node"));
    assert!(skill_out.contains("session.set_block_config"));
    assert!(skill_out.contains("--flavor"));
}
