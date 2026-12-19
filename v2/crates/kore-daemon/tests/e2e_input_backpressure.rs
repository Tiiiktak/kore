//! End-to-end regression test for PTY input backpressure (shim + kore-pty + WS ACK).
//!
//! Verifies:
//! 1. Sending 10 MiB (`10_485_760` bytes) in 64 KiB `TERM_INPUT` frames into a slow
//!    PTY reader (throttled to 64 KiB / 15 ms, ~2.5s total — guaranteed to overflow
//!    the old 4 MiB drop-on-full `pty_out` buffer) completes with ZERO lost bytes
//!    and exact SHA-256 match.
//! 2. `term_input_ack` actually throttles once shim `pty_out` hits high-water (1 MiB),
//!    so the client's 1 MiB in-flight window provides real flow control.
//! 3. Multiplexed control frames (`ping` -> `pong`) on the same WebSocket stay
//!    unblocked while pane 1's PTY input is backpressured.
//! 4. `kill_block` still terminates a wedged (`SIGSTOP`) child whose shim `pty_out`
//!    is paused at high-water (via out-of-band `C2S_KILL_AND_EXIT`).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kore_daemon::server::DaemonState;
use kore_daemon::ws::outbox::{PriorityOutbox, WsFrame};
use kore_daemon::ws::session::run_ws_session;
use kore_daemon::ws::{pack_frame, FTYPE_TERM_INPUT};
use kore_proto::model::PaneSize;
use kore_pty::{CreateBlockOpts, PtyManager};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;
use uuid::Uuid;

struct TestRuntimeGuard {
    root: PathBuf,
    ptys: Vec<Arc<PtyManager>>,
}

impl TestRuntimeGuard {
    fn new(root: PathBuf) -> Self {
        Self {
            root,
            ptys: Vec::new(),
        }
    }

    fn track(&mut self, pty: Arc<PtyManager>) {
        self.ptys.push(pty);
    }
}

impl Drop for TestRuntimeGuard {
    fn drop(&mut self) {
        for pty in &self.ptys {
            for blk in pty.list_blocks() {
                let _ = pty.kill_block(&blk.id);
            }
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

async fn make_state(host_id: &str, runtime_dir: std::path::PathBuf) -> DaemonState {
    let pty = PtyManager::boot(host_id.to_string(), runtime_dir.clone())
        .await
        .unwrap();
    DaemonState::new(
        host_id.to_string(),
        host_id.to_string(),
        "test-host".into(),
        "127.0.0.1".into(),
        0,
        "tok-bp".into(),
        None,
        None,
        pty,
        &runtime_dir,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_10mib_paste_into_slow_pty_reader_preserves_every_byte_and_backpressures_acks() {
    let total_bytes: usize = 10 * 1024 * 1024; // 10,485,760 bytes
    let chunk_size: usize = 64 * 1024; // 65,536 bytes
    let num_chunks: usize = total_bytes / chunk_size; // 160 chunks
    let max_inflight: usize = 16; // 1 MiB client in-flight window

    let tmp_root = std::env::temp_dir().join(format!(
        "kore-bp-10m-{}",
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    std::fs::create_dir_all(&tmp_root).unwrap();
    let rdir = tmp_root.join("run");
    let out_file = tmp_root.join("received.bin");
    let done_file = tmp_root.join("done.flag");
    let mut guard = TestRuntimeGuard::new(tmp_root.clone());

    let state = make_state("host-bp", rdir.clone()).await;
    guard.track(state.pty.clone());

    // Build deterministic 10 MiB payload (printable ASCII so even without raw mode
    // it's easy to inspect, and still run with raw -echo to avoid canonical 4 KiB
    // line limits and echo overhead).
    let mut payload = vec![0u8; total_bytes];
    let mut hasher = Sha256::new();
    for (i, b) in payload.iter_mut().enumerate() {
        // Non-repeating pattern across 64 KiB boundaries (printable ASCII 0x21..=0x7e)
        *b = 0x21 + (((i.wrapping_mul(31)) ^ (i >> 8) ^ (i >> 16)) % 94) as u8;
    }
    hasher.update(&payload);
    let expected_sha256 = format!("{:x}", hasher.finalize());

    // Spawn a deliberately slow PTY reader: puts slave in raw -echo mode, reads
    // 64 KiB chunks with a 10 ms sleep between reads (~1.6 s for 10 MiB, slow enough
    // to trigger shim EPOLLIN pause and daemon write_input_acked backpressure).
    let script_path = tmp_root.join("slow_reader.py");
    std::fs::write(
        &script_path,
        format!(
            r#"import os, sys, time, tty
fd = sys.stdin.fileno()
tty.setraw(fd)
target = {total_bytes}
got = 0
with open({out:?}, 'wb') as f:
    while got < target:
        chunk = os.read(fd, min(65536, target - got))
        if not chunk:
            break
        f.write(chunk)
        got += len(chunk)
        time.sleep(0.01)
open({done:?}, 'w').write(str(got))
"#,
            out = out_file.to_string_lossy(),
            done = done_file.to_string_lossy(),
        ),
    )
    .unwrap();

    let blk = state
        .pty
        .create_block(CreateBlockOpts {
            name: Some("slow-reader".into()),
            cwd: Some(tmp_root.to_string_lossy().to_string()),
            command: Some(vec![
                "python3".into(),
                "-u".into(),
                script_path.to_string_lossy().to_string(),
            ]),
            size: Some(PaneSize::clamped(80, 24, 640, 384)),
            ..Default::default()
        })
        .await
        .unwrap();

    // Give python3 a moment to call tty.setraw(0) before blasting 10 MiB.
    tokio::time::sleep(Duration::from_millis(250)).await;

    let (in_tx, in_rx) = mpsc::unbounded_channel::<WsFrame>();
    let (outbox, mut out_rx) = PriorityOutbox::new();
    let sess_task = tokio::spawn(run_ws_session(state.clone(), in_rx, outbox.clone()));

    let _hello = out_rx.recv().await.unwrap();
    in_tx
        .send(WsFrame::Text(
            json!({"t":"sub","id":"p1","sub_id":1,"name":blk.name,"since_seq":0}).to_string(),
        ))
        .unwrap();

    // Wait for initial geom/viewport before sending input.
    let init_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < init_deadline {
        if let Ok(Some(WsFrame::Text(txt))) =
            tokio::time::timeout(Duration::from_millis(500), out_rx.recv()).await
        {
            if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                if v["t"] == "geom" {
                    break;
                }
            }
        }
    }

    let started = Instant::now();
    let mut next_send: usize = 0;
    let mut acked: usize = 0;
    let mut inflight: usize = 0;
    let mut hit_window_cap = false;
    let mut ping_sent = false;
    let mut saw_pong_while_backpressured = false;

    let deadline = Instant::now() + Duration::from_secs(45);
    while acked < num_chunks && Instant::now() < deadline {
        while next_send < num_chunks && inflight < max_inflight {
            let start = next_send * chunk_size;
            let seq = (next_send + 1) as u64;
            let frame = pack_frame(
                FTYPE_TERM_INPUT,
                1,
                seq,
                &payload[start..start + chunk_size],
            );
            in_tx.send(WsFrame::Binary(frame)).unwrap();
            next_send += 1;
            inflight += 1;
        }
        if inflight == max_inflight {
            hit_window_cap = true;
            if !ping_sent && next_send >= 32 {
                ping_sent = true;
                in_tx
                    .send(WsFrame::Text(json!({"t":"ping","ts":777}).to_string()))
                    .unwrap();
            }
        }
        match tokio::time::timeout(Duration::from_secs(10), out_rx.recv()).await {
            Ok(Some(WsFrame::Text(txt))) => {
                if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                    if v["t"] == "term_input_ack" && v["sub_id"] == 1 {
                        assert_eq!(
                            v["ok"], true,
                            "expected ok=true ack, got: {v}"
                        );
                        assert_eq!(
                            v["deduped"], false,
                            "unexpected deduped=true on fresh chunk: {v}"
                        );
                        acked += 1;
                        inflight = inflight.saturating_sub(1);
                    } else if v["t"] == "pong" && v["ts"] == 777 {
                        if acked < num_chunks {
                            saw_pong_while_backpressured = true;
                        }
                    }
                }
            }
            Ok(Some(WsFrame::Binary(_))) => {}
            other => panic!("unexpected outbox result while draining ACKs (acked={acked}/{num_chunks}): {other:?}"),
        }
    }

    let send_elapsed = started.elapsed();
    assert_eq!(acked, num_chunks, "all 160 chunks must be acknowledged");
    assert!(hit_window_cap, "client window should have filled");
    assert!(
        saw_pong_while_backpressured,
        "control ping/pong must not be head-of-line blocked while PTY input is backpressured"
    );
    // Because the reader sleeps 10ms per 64 KiB chunk (160 * 10ms = 1.6s) and shim + UDS
    // buffer at most ~1.2 MiB (< 20 chunks), ACKs MUST have throttled for > 500ms rather
    // than returning instantaneously in < 50ms.
    assert!(
        send_elapsed >= Duration::from_millis(500),
        "term_input_ack did not wait for shim backpressure (elapsed={send_elapsed:?})"
    );

    // Wait for slow reader to finish flushing the 10 MiB file.
    let done_deadline = Instant::now() + Duration::from_secs(15);
    while !done_file.is_file() && Instant::now() < done_deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        done_file.is_file(),
        "slow reader never finished reading 10 MiB (bytes on disk so far: {:?})",
        std::fs::metadata(&out_file).map(|m| m.len())
    );

    let received = std::fs::read(&out_file).unwrap();
    assert_eq!(
        received.len(),
        total_bytes,
        "received byte count mismatch (expected {total_bytes}, got {})",
        received.len()
    );
    let mut got_hasher = Sha256::new();
    got_hasher.update(&received);
    let got_sha256 = format!("{:x}", got_hasher.finalize());
    assert_eq!(
        got_sha256, expected_sha256,
        "10 MiB SHA-256 mismatch — bytes were corrupted or reordered"
    );

    drop(in_tx);
    let _ = sess_task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_kill_block_succeeds_while_shim_input_is_backpressured() {
    let tmp_root = std::env::temp_dir().join(format!(
        "kore-bp-kill-{}",
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    std::fs::create_dir_all(&tmp_root).unwrap();
    let rdir = tmp_root.join("run");
    let mut guard = TestRuntimeGuard::new(tmp_root.clone());

    let state = make_state("host-bpkill", rdir.clone()).await;
    guard.track(state.pty.clone());

    // Child puts tty in raw mode and never reads stdin -> fills shim pty_out past 1 MiB.
    let blk = state
        .pty
        .create_block(CreateBlockOpts {
            name: Some("wedged".into()),
            cwd: Some(tmp_root.to_string_lossy().to_string()),
            command: Some(vec![
                "python3".into(),
                "-c".into(),
                "import sys, tty, time; tty.setraw(0); time.sleep(60)".into(),
            ]),
            ..Default::default()
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Push > 2 MiB in a background task so the attached shim socket hits EPOLLIN pause.
    let pty_clone = state.pty.clone();
    let bid_clone = blk.id.clone();
    let flood = tokio::spawn(async move {
        let chunk = bytes::Bytes::from(vec![b'A'; 64 * 1024]);
        for _ in 0..40 {
            if pty_clone
                .write_input_acked(&bid_clone, chunk.clone())
                .await
                .is_err()
            {
                break;
            }
        }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Killing the wedged block must succeed immediately and unblock the pending write with Err.
    state.pty.kill_block(&blk.id).unwrap();
    tokio::time::timeout(Duration::from_secs(5), flood)
        .await
        .expect("kill_block must unblock stalled write_input_acked")
        .unwrap();
}
