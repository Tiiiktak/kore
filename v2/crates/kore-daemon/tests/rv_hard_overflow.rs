//! Adversarial review: force deterministic PriorityOutbox overflow on the real
//! `PtyManager` + `run_ws_session` + `spawn_local_pump` stack and verify:
//! 1. `seq_gap(reason="outbox_overflow")` + fresh `TERM_VIEWPORT`, with zero
//!    duplicate `TERM_DATA` (`seq <= vp.seq`) and zero silent holes;
//! 2. Paused subscription evicted by a noisy neighbor burns ~0% CPU (no
//!    `wait_resync` busy-spin) and emits `seq_gap(outbox_overflow)` + fresh
//!    `TERM_VIEWPORT` when later resumed with `term_resume(since_seq=0)`.
mod common;

use std::time::{Duration, Instant};

use kore_daemon::server::DaemonState;
use kore_daemon::auth::AuthContext;
use kore_daemon::ws::outbox::{PriorityOutbox, WsFrame};
use kore_daemon::ws::session::run_ws_session;
use kore_daemon::ws::{unpack_frame, FTYPE_TERM_DATA, FTYPE_TERM_EVENT, FTYPE_TERM_VIEWPORT};
use kore_proto::model::PaneSize;
use kore_pty::{CreateBlockOpts, PtyManager};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use uuid::Uuid;

async fn make_test_state(host_id: &str, runtime_dir: std::path::PathBuf) -> DaemonState {
    let pty = PtyManager::boot(host_id.to_string(), runtime_dir.clone())
        .await
        .unwrap();
    DaemonState::new(
        host_id.to_string(),
        host_id.to_string(),
        "test-host".into(),
        "127.0.0.1".into(),
        0,
        "tok-rvhard".into(),
        None,
        None,
        pty,
        &runtime_dir,
    )
}

fn sh(name: &str) -> CreateBlockOpts {
    CreateBlockOpts {
        name: Some(name.into()),
        session_id: None,
        cwd: Some("/tmp".into()),
        command: Some(vec!["/bin/sh".into()]),
        size: Some(PaneSize::clamped(100, 30, 800, 480)),
        env: Vec::new(),
        ephemeral: false,
        ..Default::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rv_hard_outbox_overflow_resync_no_dup_no_silent_hole() {
    let rdir = std::env::temp_dir().join(format!(
        "kore-rvhard-{}",
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    kore_proto::fs_sec::ensure_private_dir(&rdir).unwrap();
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let state = make_test_state("host-rvhard", rdir.clone()).await;
    guard.track(state.pty.clone());

    let blk = state.pty.create_block(sh("flood")).await.unwrap();
    let (in_tx, in_rx) = mpsc::unbounded_channel::<WsFrame>();
    let (outbox, mut out_rx) = PriorityOutbox::new();
    let sess_task = tokio::spawn(run_ws_session(
        state.clone(),
        AuthContext::local_current_user(None),
        in_rx,
        outbox.clone(),
    ));

    in_tx
        .send(WsFrame::Text(json!({"t":"hello","api_revision":1}).to_string()))
        .unwrap();
    let _welcome = out_rx.recv().await.unwrap();
    in_tx
        .send(WsFrame::Text(
            json!({"t":"sub","id":"f","sub_id":3,"name":blk.name,"since_seq":0}).to_string(),
        ))
        .unwrap();

    // Wait for initial viewport.
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(5), out_rx.recv())
            .await
            .unwrap()
            .unwrap();
        if let WsFrame::Binary(raw) = frame {
            if let Some((FTYPE_TERM_VIEWPORT, 3, _, _)) = unpack_frame(&raw) {
                break;
            }
        }
    }

    // Stall out_rx while flooding PTY until PriorityOutbox deterministically overflows!
    state
        .pty
        .write_input(
            &blk.id,
            bytes::Bytes::from_static(
                b"yes 'ROW-abcdefghijklmnopqrstuvwxyz0123456789-0123456789' | head -n 80000; echo FLOOD_DONE\r",
            ),
        )
        .unwrap();
    let overflow_deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < overflow_deadline {
        let d = outbox.dropped_counts();
        if d[1] + d[2] > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        outbox.dropped_counts()[1] + outbox.dropped_counts()[2] > 0,
        "expected PriorityOutbox overflow while reader is stalled"
    );

    // Let pump enqueue overflow resync while we start draining frames.
    let mut last_data_seq: Option<u64> = None;
    let mut last_vp_seq: Option<u64> = None;
    let mut gap_reasons: Vec<String> = Vec::new();
    let mut gap_pending = false;
    let mut dups_after_vp = 0usize;
    let mut silent_holes = 0usize;
    let mut data_frames = 0usize;
    let mut viewports = 0usize;
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut idle = 0;
    while Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(500), out_rx.recv()).await {
            Err(_) => {
                idle += 1;
                if idle >= 2 {
                    break;
                }
                continue;
            }
            Ok(None) => break,
            Ok(Some(WsFrame::Binary(raw))) => {
                idle = 0;
                let Some((ft, sid, seq, pl)) = unpack_frame(&raw) else {
                    continue;
                };
                if sid != 3 {
                    continue;
                }
                match ft {
                    FTYPE_TERM_EVENT => {
                        if let Ok(v) = serde_json::from_slice::<Value>(pl) {
                            if v["type"] == "seq_gap" {
                                gap_reasons.push(v["reason"].as_str().unwrap_or("").to_string());
                                gap_pending = true;
                            }
                        }
                    }
                    FTYPE_TERM_VIEWPORT => {
                        viewports += 1;
                        last_vp_seq = Some(seq);
                        last_data_seq = Some(seq);
                        gap_pending = false;
                    }
                    FTYPE_TERM_DATA => {
                        data_frames += 1;
                        let start = seq.saturating_sub(pl.len() as u64);
                        if let Some(vp) = last_vp_seq {
                            if seq <= vp {
                                dups_after_vp += 1;
                            }
                        }
                        if let Some(prev) = last_data_seq {
                            if start > prev && !gap_pending {
                                silent_holes += 1;
                            }
                        }
                        if last_data_seq.map_or(true, |p| seq > p) {
                            last_data_seq = Some(seq);
                        }
                    }
                    _ => {}
                }
            }
            Ok(Some(WsFrame::Text(_))) | Ok(Some(WsFrame::Close { .. })) => {}
        }
    }
    drop(in_tx);
    let _ = sess_task.await;
    eprintln!(
        "data_frames={data_frames} viewports={viewports} gaps={gap_reasons:?} dups_after_vp={dups_after_vp} silent_holes={silent_holes} dropped={:?}",
        outbox.dropped_counts()
    );
    assert!(
        gap_reasons.iter().any(|r| r == "outbox_overflow"),
        "no outbox_overflow seq_gap observed: {gap_reasons:?}"
    );
    assert!(viewports >= 1, "expected fresh TERM_VIEWPORT after outbox_overflow");
    assert_eq!(silent_holes, 0, "TERM_DATA hole without seq_gap");
    assert_eq!(
        dups_after_vp, 0,
        "TERM_DATA with seq <= resync TERM_VIEWPORT seq delivered after the viewport"
    );
}

fn proc_cpu_ticks() -> u64 {
    let s = std::fs::read_to_string("/proc/self/stat").unwrap();
    let rest = &s[s.rfind(')').unwrap() + 2..];
    let f: Vec<&str> = rest.split_whitespace().collect();
    f[11].parse::<u64>().unwrap() + f[12].parse::<u64>().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rv_hard_paused_sub_evicted_by_noisy_neighbor_does_not_spin_and_resyncs_on_resume() {
    let rdir = std::env::temp_dir().join(format!(
        "kore-rvhard2-{}",
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    kore_proto::fs_sec::ensure_private_dir(&rdir).unwrap();
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let state = make_test_state("host-rvhard2", rdir.clone()).await;
    guard.track(state.pty.clone());

    let c = state.pty.create_block(sh("idle")).await.unwrap();
    let a = state.pty.create_block(sh("quiet")).await.unwrap();
    let b = state.pty.create_block(sh("noisy")).await.unwrap();

    let (in_tx, in_rx) = mpsc::unbounded_channel::<WsFrame>();
    let (outbox, mut out_rx) = PriorityOutbox::new();
    let sess_task = tokio::spawn(run_ws_session(
        state.clone(),
        AuthContext::local_current_user(None),
        in_rx,
        outbox.clone(),
    ));
    in_tx
        .send(WsFrame::Text(json!({"t":"hello","api_revision":1}).to_string()))
        .unwrap();
    let _welcome = out_rx.recv().await.unwrap();

    for (id, sid, name) in [("c", 1u16, &c.name), ("a", 2, &a.name), ("b", 3, &b.name)] {
        in_tx
            .send(WsFrame::Text(
                json!({"t":"sub","id":id,"sub_id":sid,"name":name}).to_string(),
            ))
            .unwrap();
    }
    // Drain initial attach viewports for all 3 subs.
    let mut seen_vps = 0usize;
    let init_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < init_deadline && seen_vps < 3 {
        if let Ok(Some(WsFrame::Binary(raw))) =
            tokio::time::timeout(Duration::from_millis(500), out_rx.recv()).await
        {
            if let Some((FTYPE_TERM_VIEWPORT, _, _, _)) = unpack_frame(&raw) {
                seen_vps += 1;
            }
        }
    }
    assert_eq!(seen_vps, 3, "expected initial viewports for all 3 subs");

    // Stop reading out_rx:
    // 1) Queue 2 quiet frames on sub C (must NOT be evicted when noisy sub B floods — largest-backlog victim selection).
    // 2) Queue frames on sub A, pause A, then overflow Tier 2 directly on A so A is evicted while paused
    //    (proving paused pump does NOT spin at 100% CPU and DOES emit seq_gap + TERM_VIEWPORT on term_resume).
    state
        .pty
        .write_input(&c.id, bytes::Bytes::from_static(b"echo quiet-neighbor\r"))
        .unwrap();
    state
        .pty
        .write_input(
            &a.id,
            bytes::Bytes::from_static(b"for j in 1 2 3 4 5 6 7 8; do echo quiet-$j; done\r"),
        )
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    in_tx
        .send(WsFrame::Text(json!({"t":"term_pause","id":"a"}).to_string()))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Flooding sub B should evict B (the largest backlog), sparing quiet sub C (sub_id=1).
    state
        .pty
        .write_input(
            &b.id,
            bytes::Bytes::from_static(
                b"yes 'NOISY-abcdefghijklmnopqrstuvwxyz0123456789-0123456789'\r",
            ),
        )
        .unwrap();
    let evict_b_deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < evict_b_deadline && outbox.dropped_counts()[2] == 0 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        outbox.dropped_counts()[2] > 0,
        "flooding sub B (sub_id=3) should trigger Tier 2 overflow"
    );
    assert!(
        !outbox.needs_resync(1),
        "quiet neighbor sub C (sub_id=1) must NOT be evicted by flooding sub B"
    );

    // Now force eviction on paused sub A (sub_id=2) via synthetic backlog push so its pump
    // sits paused with pending_resync=true and must not busy-loop.
    for s in 100_000..100_300u64 {
        outbox.send_binary_sub(2, kore_daemon::ws::pack_frame(FTYPE_TERM_DATA, 2, s, b"x"));
    }
    assert!(
        outbox.needs_resync(2),
        "paused sub A (sub_id=2) should be flagged for resync after its own backlog overflows"
    );

    // Stop B's flood so only a spinning pump would burn CPU.
    let _ = state.pty.write_input(&b.id, bytes::Bytes::from_static(b"\x03"));
    tokio::time::sleep(Duration::from_millis(800)).await;

    let hz = 100u64;
    let t0 = proc_cpu_ticks();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let used = proc_cpu_ticks() - t0;
    eprintln!(
        "idle-phase CPU over 2s: {:.0}%",
        used as f64 * 100.0 / (2 * hz) as f64
    );
    assert!(
        used < hz,
        "paused pump busy-spins: {used} ticks in 2s ({}%)",
        used * 100 / (2 * hz)
    );

    // Resume A with since_seq=0: because A was evicted while paused (`needs_resync(2) == true`),
    // `handle_resume` MUST emit `seq_gap(outbox_overflow)` + fresh `TERM_VIEWPORT`.
    in_tx
        .send(WsFrame::Text(
            json!({"t":"term_resume","id":"a","since_seq":0}).to_string(),
        ))
        .unwrap();

    let mut saw_a_gap = false;
    let mut saw_a_vp = false;
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline && !(saw_a_gap && saw_a_vp) {
        match tokio::time::timeout(Duration::from_millis(500), out_rx.recv()).await {
            Ok(Some(WsFrame::Binary(raw))) => {
                if let Some((ft, 2, _, pl)) = unpack_frame(&raw) {
                    if ft == FTYPE_TERM_EVENT {
                        if let Ok(v) = serde_json::from_slice::<Value>(pl) {
                            if v["type"] == "seq_gap" && v["reason"] == "outbox_overflow" {
                                saw_a_gap = true;
                            }
                        }
                    } else if ft == FTYPE_TERM_VIEWPORT && saw_a_gap {
                        saw_a_vp = true;
                    }
                }
            }
            Ok(Some(WsFrame::Text(_))) | Ok(Some(WsFrame::Close { .. })) => {}
            _ => break,
        }
    }
    drop(in_tx);
    let _ = sess_task.await;
    assert!(
        saw_a_gap && saw_a_vp,
        "resuming an overflowed paused sub must emit seq_gap(outbox_overflow) + TERM_VIEWPORT (gap={saw_a_gap}, vp={saw_a_vp})"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rv3_metadata_notifications_survive_overflow_resync() {
    let rdir = std::env::temp_dir().join(format!(
        "kore-rvhard3-{}",
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    kore_proto::fs_sec::ensure_private_dir(&rdir).unwrap();
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let state = make_test_state("host-rvhard3", rdir.clone()).await;
    guard.track(state.pty.clone());

    let blk = state.pty.create_block(sh("meta-flood")).await.unwrap();
    let (in_tx, in_rx) = mpsc::unbounded_channel::<WsFrame>();
    let (outbox, mut out_rx) = PriorityOutbox::new();
    let sess_task = tokio::spawn(run_ws_session(
        state.clone(),
        AuthContext::local_current_user(None),
        in_rx,
        outbox.clone(),
    ));

    in_tx
        .send(WsFrame::Text(json!({"t":"hello","api_revision":1}).to_string()))
        .unwrap();
    let _welcome = out_rx.recv().await.unwrap();
    in_tx
        .send(WsFrame::Text(
            json!({"t":"sub","id":"m","sub_id":4,"name":blk.name,"since_seq":0}).to_string(),
        ))
        .unwrap();

    // Wait for initial attach viewport.
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(5), out_rx.recv())
            .await
            .unwrap()
            .unwrap();
        if let WsFrame::Binary(raw) = frame {
            if let Some((FTYPE_TERM_VIEWPORT, 4, _, _)) = unpack_frame(&raw) {
                break;
            }
        }
    }

    // Emit 4000 lines with an OSC 9 desktop notification every 100 lines (40 total).
    // Use python3 so each line is a separate write and deterministically triggers
    // outbox_overflow resyncs while the reader stalls between batches.
    let cmd = concat!(
        "python3 -c 'import sys\n",
        "for i in range(1, 4001):\n",
        "    sys.stdout.write(f\"LINE-{i:04}-abcdefghijklmnopqrstuvwxyz0123456789\\r\\n\")\n",
        "    if i % 100 == 0:\n",
        "        sys.stdout.write(f\"\\x1b]9;NOTE-{i // 100:02}\\x07\")\n",
        "    sys.stdout.flush()\n",
        "print(\"META_FLOOD_DONE\", flush=True)\n",
        "'\r"
    );
    state
        .pty
        .write_input(&blk.id, bytes::Bytes::from(cmd.as_bytes().to_vec()))
        .unwrap();

    // Intentionally stall before draining in small batches to induce overflow resyncs.
    tokio::time::sleep(Duration::from_millis(120)).await;

    let mut notes: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut overflow_gaps = 0usize;
    let mut batch_count = 0usize;
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut idle = 0usize;
    while Instant::now() < deadline && notes.len() < 40 {
        match tokio::time::timeout(Duration::from_millis(400), out_rx.recv()).await {
            Err(_) => {
                idle += 1;
                if idle >= 3 {
                    break;
                }
            }
            Ok(None) => break,
            Ok(Some(WsFrame::Binary(raw))) => {
                idle = 0;
                batch_count += 1;
                if batch_count % 32 == 0 {
                    tokio::time::sleep(Duration::from_millis(40)).await;
                }
                if let Some((FTYPE_TERM_EVENT, 4, _, pl)) = unpack_frame(&raw) {
                    if let Ok(v) = serde_json::from_slice::<Value>(pl) {
                        if v["type"] == "seq_gap" && v["reason"] == "outbox_overflow" {
                            overflow_gaps += 1;
                        } else if v["type"] == "notification" {
                            if let Some(body) = v["body"].as_str() {
                                if body.starts_with("NOTE-") {
                                    notes.insert(body.to_string());
                                }
                            }
                        }
                    }
                }
            }
            Ok(Some(WsFrame::Text(_))) | Ok(Some(WsFrame::Close { .. })) => {}
        }
    }
    drop(in_tx);
    let _ = sess_task.await;
    eprintln!(
        "rv3_metadata_notifications: notes={}/40 overflow_gaps={overflow_gaps}",
        notes.len()
    );
    assert!(
        overflow_gaps >= 1,
        "expected at least 1 outbox_overflow resync during metadata flood test"
    );
    assert_eq!(
        notes.len(),
        40,
        "all 40 OSC 9 desktop notifications must survive overflow resync (got {}/40, gaps={overflow_gaps})",
        notes.len()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rv4_term_resume_since_seq_zero_preserves_queued_term_data_without_silent_gap() {
    let rdir = std::env::temp_dir().join(format!(
        "kore-rvhard4-{}",
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    kore_proto::fs_sec::ensure_private_dir(&rdir).unwrap();
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let state = make_test_state("host-rvhard4", rdir.clone()).await;
    guard.track(state.pty.clone());

    let blk = state.pty.create_block(sh("resume-fifo")).await.unwrap();
    let (in_tx, in_rx) = mpsc::unbounded_channel::<WsFrame>();
    let (outbox, mut out_rx) = PriorityOutbox::new();
    let sess_task = tokio::spawn(run_ws_session(
        state.clone(),
        AuthContext::local_current_user(None),
        in_rx,
        outbox.clone(),
    ));
    in_tx
        .send(WsFrame::Text(json!({"t":"hello","api_revision":1}).to_string()))
        .unwrap();
    let _welcome = out_rx.recv().await.unwrap();

    in_tx
        .send(WsFrame::Text(
            json!({"t":"sub","id":"r","sub_id":5,"name":blk.name,"since_seq":0}).to_string(),
        ))
        .unwrap();

    // Drain initial viewport and record its seq.
    let mut last_seq: u64 = loop {
        let frame = tokio::time::timeout(Duration::from_secs(5), out_rx.recv())
            .await
            .unwrap()
            .unwrap();
        if let WsFrame::Binary(raw) = frame {
            if let Some((FTYPE_TERM_VIEWPORT, 5, seq, _)) = unpack_frame(&raw) {
                break seq;
            }
        }
    };

    // Do NOT drain out_rx yet: emit BEFORE_PAUSE_MARKER so the pump enqueues
    // TERM_DATA into outbox and advances last_sent_seq ahead of what the client received.
    state
        .pty
        .write_input(
            &blk.id,
            bytes::Bytes::from_static(b"printf 'BEFORE_PAUSE_MARKER\\n'\r"),
        )
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Pause, emit WHILE_PAUSED_MARKER, then resume with since_seq=0 (plain delta resume).
    in_tx
        .send(WsFrame::Text(json!({"t":"term_pause","id":"r"}).to_string()))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;
    state
        .pty
        .write_input(
            &blk.id,
            bytes::Bytes::from_static(b"printf 'WHILE_PAUSED_MARKER\\n'\r"),
        )
        .unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;
    in_tx
        .send(WsFrame::Text(
            json!({"t":"term_resume","id":"r","since_seq":0}).to_string(),
        ))
        .unwrap();

    // Drain everything and verify byte-exact continuity with zero silent seq jump.
    let mut collected = Vec::new();
    let mut silent_holes = 0usize;
    let mut saw_resume_ack = false;
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(300), out_rx.recv()).await {
            Ok(Some(WsFrame::Binary(raw))) => {
                if let Some((ft, 5, seq, pl)) = unpack_frame(&raw) {
                    if ft == kore_daemon::ws::FTYPE_TERM_RESUME_ACK {
                        saw_resume_ack = true;
                    } else if ft == FTYPE_TERM_DATA {
                        let start = seq.saturating_sub(pl.len() as u64);
                        if start > last_seq {
                            silent_holes += 1;
                        }
                        if seq > last_seq {
                            last_seq = seq;
                        }
                        collected.extend_from_slice(pl);
                    }
                }
            }
            Ok(Some(WsFrame::Text(_))) | Ok(Some(WsFrame::Close { .. })) => {}
            _ => {
                if saw_resume_ack
                    && String::from_utf8_lossy(&collected).contains("WHILE_PAUSED_MARKER")
                {
                    break;
                }
            }
        }
    }
    drop(in_tx);
    let _ = sess_task.await;
    let text = String::from_utf8_lossy(&collected);
    assert!(saw_resume_ack, "expected TERM_RESUME_ACK on plain delta resume");
    assert_eq!(
        silent_holes, 0,
        "term_resume(since_seq=0) must never silently drop queued TERM_DATA (silent_holes={silent_holes})"
    );
    assert!(
        text.contains("BEFORE_PAUSE_MARKER"),
        "queued TERM_DATA before term_pause was lost! got={text:?}"
    );
    assert!(
        text.contains("WHILE_PAUSED_MARKER"),
        "delta TERM_DATA during pause was lost! got={text:?}"
    );
}

async fn wait_viewport_seq(
    out_rx: &mut kore_daemon::ws::outbox::OutboxReceiver,
    sub: u16,
) -> u64 {
    loop {
        let f = tokio::time::timeout(Duration::from_secs(5), out_rx.recv())
            .await
            .unwrap()
            .unwrap();
        if let WsFrame::Binary(raw) = f {
            if let Some((FTYPE_TERM_VIEWPORT, s, seq, _)) = unpack_frame(&raw) {
                if s == sub {
                    return seq;
                }
            }
        }
    }
}

/// PR #10 R5 N1 (Probe A + Probe E): `term_resume` with explicit `since_seq > 0`
/// (the web/engine.ts path) while earlier `TERM_DATA` is still queued in the
/// outbox and additional output arrives while paused MUST deliver every byte
/// exactly once with zero overlapping `TERM_DATA`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rv5_resume_explicit_since_with_queued_and_paused_output_no_dup() {
    let rd = std::env::temp_dir().join(format!(
        "kore-r5-resume-{}",
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    kore_proto::fs_sec::ensure_private_dir(&rd).unwrap();
    let mut guard = common::TestRuntimeGuard::new(rd.clone());

    let state = make_test_state("host-r5-resume", rd.clone()).await;
    guard.track(state.pty.clone());
    let blk = state.pty.create_block(sh("r5-resume")).await.unwrap();

    let (in_tx, in_rx) = mpsc::unbounded_channel::<WsFrame>();
    let (outbox, mut out_rx) = PriorityOutbox::new();
    let sess = tokio::spawn(run_ws_session(
        state.clone(),
        AuthContext::local_current_user(None),
        in_rx,
        outbox.clone(),
    ));
    in_tx
        .send(WsFrame::Text(json!({"t":"hello","api_revision":1}).to_string()))
        .unwrap();
    let _hello = out_rx.recv().await.unwrap();

    in_tx
        .send(WsFrame::Text(
            json!({"t":"sub","id":"e","sub_id":7,"name":blk.name,"since_seq":0}).to_string(),
        ))
        .unwrap();
    let mut applied = wait_viewport_seq(&mut out_rx, 7).await;

    state
        .pty
        .write_input(&blk.id, bytes::Bytes::from_static(b"printf 'W%s\\n' ARM\r"))
        .unwrap();
    let mut warm_buf = Vec::new();
    let dl = Instant::now() + Duration::from_secs(5);
    while Instant::now() < dl && !String::from_utf8_lossy(&warm_buf).contains("WARM") {
        if let Ok(Some(WsFrame::Binary(raw))) =
            tokio::time::timeout(Duration::from_millis(300), out_rx.recv()).await
        {
            if let Some((FTYPE_TERM_DATA, 7, seq, pl)) = unpack_frame(&raw) {
                warm_buf.extend_from_slice(pl);
                applied = applied.max(seq);
            }
        }
    }
    while let Ok(Some(WsFrame::Binary(raw))) =
        tokio::time::timeout(Duration::from_millis(300), out_rx.recv()).await
    {
        if let Some((FTYPE_TERM_DATA, 7, seq, _)) = unpack_frame(&raw) {
            applied = applied.max(seq);
        }
    }
    let client_applied = applied;
    assert!(client_applied > 0);

    // Slow link: stop reading so QUEUED stays in the outbox.
    state
        .pty
        .write_input(&blk.id, bytes::Bytes::from_static(b"printf 'Q%s\\n' UEUED\r"))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    in_tx
        .send(WsFrame::Text(json!({"t":"term_pause","id":"e"}).to_string()))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    state
        .pty
        .write_input(&blk.id, bytes::Bytes::from_static(b"printf 'P%s\\n' AUSED\r"))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    in_tx
        .send(WsFrame::Text(
            json!({"t":"term_resume","id":"e","since_seq":client_applied}).to_string(),
        ))
        .unwrap();

    let mut collected = Vec::new();
    let mut overlaps = 0usize;
    let mut holes = 0usize;
    let drain_dl = Instant::now() + Duration::from_secs(5);
    while Instant::now() < drain_dl {
        match tokio::time::timeout(Duration::from_millis(400), out_rx.recv()).await {
            Ok(Some(WsFrame::Binary(raw))) => {
                if let Some((FTYPE_TERM_DATA, 7, seq, pl)) = unpack_frame(&raw) {
                    if seq <= applied {
                        continue;
                    }
                    let start = seq - pl.len() as u64;
                    if start < applied {
                        overlaps += 1;
                    } else if start > applied {
                        holes += 1;
                    }
                    applied = seq;
                    collected.extend_from_slice(pl);
                }
            }
            Ok(Some(WsFrame::Text(_))) => {}
            _ => {
                let s = String::from_utf8_lossy(&collected);
                if s.contains("QUEUED") && s.contains("PAUSED") {
                    break;
                }
            }
        }
    }
    drop(in_tx);
    let _ = sess.await;
    let text = String::from_utf8_lossy(&collected);
    assert_eq!(overlaps, 0, "overlapping TERM_DATA delivered: {text:?}");
    assert_eq!(holes, 0, "silent hole in TERM_DATA stream: {text:?}");
    assert_eq!(
        text.matches("QUEUED").count(),
        1,
        "QUEUED rendered {} times: {text:?}",
        text.matches("QUEUED").count()
    );
    assert_eq!(
        text.matches("PAUSED").count(),
        1,
        "PAUSED rendered {} times: {text:?}",
        text.matches("PAUSED").count()
    );
}

/// PR #10 R5 N2 (Probe B): hierarchical OSC 7501 `clear(p)` followed by `set(p)`
/// while the WS reader is stalled MUST NOT be coalesced away.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rv5_program_status_clear_survives_coalescing_with_later_set() {
    let rd = std::env::temp_dir().join(format!(
        "kore-r5-clear-{}",
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    kore_proto::fs_sec::ensure_private_dir(&rd).unwrap();
    let mut guard = common::TestRuntimeGuard::new(rd.clone());

    let state = make_test_state("host-r5-clear", rd.clone()).await;
    guard.track(state.pty.clone());
    let blk = state.pty.create_block(sh("r5-clear")).await.unwrap();

    let (in_tx, in_rx) = mpsc::unbounded_channel::<WsFrame>();
    let (outbox, mut out_rx) = PriorityOutbox::new();
    let sess = tokio::spawn(run_ws_session(
        state.clone(),
        AuthContext::local_current_user(None),
        in_rx,
        outbox.clone(),
    ));
    in_tx
        .send(WsFrame::Text(json!({"t":"hello","api_revision":1}).to_string()))
        .unwrap();
    let _hello = out_rx.recv().await.unwrap();

    in_tx
        .send(WsFrame::Text(
            json!({"t":"sub","id":"b","sub_id":6,"name":blk.name,"since_seq":0}).to_string(),
        ))
        .unwrap();
    let _ = wait_viewport_seq(&mut out_rx, 6).await;

    state
        .pty
        .write_input(
            &blk.id,
            bytes::Bytes::from_static(b"printf '\\033]7501;id=p/a:state=working\\033\\\\'\r"),
        )
        .unwrap();
    let mut got_child = false;
    let dl = Instant::now() + Duration::from_secs(5);
    while Instant::now() < dl && !got_child {
        if let Ok(Some(WsFrame::Binary(raw))) =
            tokio::time::timeout(Duration::from_millis(300), out_rx.recv()).await
        {
            if let Some((FTYPE_TERM_EVENT, 6, _, pl)) = unpack_frame(&raw) {
                if String::from_utf8_lossy(pl).contains("p/a") {
                    got_child = true;
                }
            }
        }
    }
    assert!(got_child, "child record p/a never delivered");
    while tokio::time::timeout(Duration::from_millis(200), out_rx.recv())
        .await
        .is_ok()
    {}

    // Reader stalls while shell clears parent `p` (removing `p/a`) then sets `p` again.
    state
        .pty
        .write_input(
            &blk.id,
            bytes::Bytes::from_static(
                b"printf '\\033]7501;id=p:state=clear\\033\\\\'; printf '\\033]7501;id=p:state=working\\033\\\\'\r",
            ),
        )
        .unwrap();
    tokio::time::sleep(Duration::from_millis(600)).await;

    let mut events = Vec::new();
    while let Ok(Some(WsFrame::Binary(raw))) =
        tokio::time::timeout(Duration::from_millis(300), out_rx.recv()).await
    {
        if let Some((FTYPE_TERM_EVENT, 6, _, pl)) = unpack_frame(&raw) {
            events.push(String::from_utf8_lossy(pl).to_string());
        }
    }
    drop(in_tx);
    let _ = sess.await;

    let clear_pos = events.iter().position(|e| e.contains("\"clear\""));
    let working_pos = events
        .iter()
        .rposition(|e| e.contains("\"id\":\"p\"") && e.contains("\"working\""));
    assert!(
        clear_pos.is_some(),
        "clear(p) was coalesced away! events={events:?}"
    );
    assert!(
        working_pos.is_some() && clear_pos.unwrap() < working_pos.unwrap(),
        "clear(p) must arrive before working(p)! events={events:?}"
    );
}

/// PR #10 R5 N2 (resync root clear) + Probe C (no livelock with 64 records + notification).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rv5_program_status_64_records_no_livelock_and_overflow_emits_root_clear() {
    let rd = std::env::temp_dir().join(format!(
        "kore-r5-cap-{}",
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    kore_proto::fs_sec::ensure_private_dir(&rd).unwrap();
    let mut guard = common::TestRuntimeGuard::new(rd.clone());

    let state = make_test_state("host-r5-cap", rd.clone()).await;
    guard.track(state.pty.clone());
    let blk = state.pty.create_block(sh("r5-cap")).await.unwrap();

    let (in_tx, in_rx) = mpsc::unbounded_channel::<WsFrame>();
    let (outbox, mut out_rx) = PriorityOutbox::new();
    let sess = tokio::spawn(run_ws_session(
        state.clone(),
        AuthContext::local_current_user(None),
        in_rx,
        outbox.clone(),
    ));
    in_tx
        .send(WsFrame::Text(json!({"t":"hello","api_revision":1}).to_string()))
        .unwrap();
    let _hello = out_rx.recv().await.unwrap();

    in_tx
        .send(WsFrame::Text(
            json!({"t":"sub","id":"c","sub_id":9,"name":blk.name,"since_seq":0}).to_string(),
        ))
        .unwrap();
    let _ = wait_viewport_seq(&mut out_rx, 9).await;
    while tokio::time::timeout(Duration::from_millis(200), out_rx.recv())
        .await
        .is_ok()
    {}

    // 1. Probe C: 64 program_status records + 1 OSC 9 notification with stalled reader
    //    must NOT enter a resync/eviction livelock.
    state
        .pty
        .write_input(
            &blk.id,
            bytes::Bytes::from_static(
                b"i=0; while [ $i -lt 64 ]; do printf '\\033]7501;id=r%d:state=working\\033\\\\' $i; i=$((i+1)); done; printf '\\033]9;hello\\033\\\\'\r",
            ),
        )
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let d0: u64 = outbox.dropped_counts().iter().sum();
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let d1: u64 = outbox.dropped_counts().iter().sum();
    assert_eq!(
        d1 - d0,
        0,
        "outbox must not evict/resync while PTY is idle with 64 program_status records (delta={})",
        d1 - d0
    );

    // Drain, then force a real outbox overflow while clearing all records and setting `only-new`,
    // and assert the overflow resync emits a root clear (`id:""`, `state:"clear"`) BEFORE `only-new`.
    while tokio::time::timeout(Duration::from_millis(150), out_rx.recv())
        .await
        .is_ok()
    {}
    state
        .pty
        .write_input(
            &blk.id,
            bytes::Bytes::from_static(
                b"printf '\\033]7501;id=:state=clear\\033\\\\'; printf '\\033]7501;id=only-new:state=working\\033\\\\'; yes 'ROW-abcdefghijklmnopqrstuvwxyz0123456789-0123456789' | head -n 80000; echo OVERFLOW_DONE\r",
            ),
        )
        .unwrap();
    let overflow_deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < overflow_deadline {
        let d = outbox.dropped_counts();
        if d[1] + d[2] > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(250)).await;

    let mut post_gap_events = Vec::new();
    let mut saw_gap = false;
    while let Ok(Some(WsFrame::Binary(raw))) =
        tokio::time::timeout(Duration::from_millis(300), out_rx.recv()).await
    {
        if let Some((FTYPE_TERM_EVENT, 9, _, pl)) = unpack_frame(&raw) {
            let s = String::from_utf8_lossy(pl).to_string();
            if s.contains("\"outbox_overflow\"") {
                saw_gap = true;
                post_gap_events.clear();
            } else if saw_gap {
                post_gap_events.push(s);
            }
        }
    }
    outbox.close();
    drop(in_tx);
    let _ = sess.await;

    assert!(saw_gap, "expected outbox_overflow resync during seq 1 4000 burst");
    let root_clear_idx = post_gap_events
        .iter()
        .position(|e| e.contains("\"id\":\"\"") && e.contains("\"state\":\"clear\""));
    let only_new_idx = post_gap_events
        .iter()
        .position(|e| e.contains("\"id\":\"only-new\""));
    assert!(
        root_clear_idx.is_some(),
        "overflow resync must emit root clear before program_status snapshot! events={post_gap_events:?}"
    );
    assert!(
        only_new_idx.is_some() && root_clear_idx.unwrap() < only_new_idx.unwrap(),
        "root clear must precede live record `only-new` after overflow resync! events={post_gap_events:?}"
    );
}
