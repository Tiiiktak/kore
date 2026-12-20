//! Regression tests from PR #12 round-2 review (F1–F4).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use kore_daemon::auth::AuthContext;
use kore_daemon::server::DaemonState;
use kore_daemon::ws::outbox::{PriorityOutbox, WsFrame};
use kore_daemon::ws::session::run_ws_session;
use kore_daemon::ws::{pack_frame, FTYPE_TERM_INPUT};
use kore_proto::model::PaneSize;
use kore_pty::{CreateBlockOpts, PtyManager};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use uuid::Uuid;

const CHUNK: usize = 64 * 1024;

const READER: &str = r#"import os, sys, time, tty, select
fd = 0
tty.setraw(fd)
stall = float(sys.argv[1]); out = sys.argv[2]; target = int(sys.argv[3])
time.sleep(stall)
got = 0
with open(out, 'wb') as f:
    while got < target:
        r, _, _ = select.select([fd], [], [], 6)
        if not r:
            break
        d = os.read(fd, 65536)
        if not d:
            break
        f.write(d); f.flush(); got += len(d)
open(out + '.done', 'w').write(str(got))
time.sleep(60)
"#;

fn tagged(i: usize, len: usize) -> Vec<u8> {
    format!("{:07}|", i).into_bytes().repeat(len / 8)
}

fn runs(data: &[u8]) -> (Vec<(usize, usize)>, usize) {
    let mut out: Vec<(usize, usize)> = Vec::new();
    let mut bad = 0;
    for unit in data.chunks(8) {
        let id = std::str::from_utf8(unit)
            .ok()
            .and_then(|s| s.strip_suffix('|'))
            .and_then(|s| s.parse::<usize>().ok());
        match id {
            Some(id) => match out.last_mut() {
                Some((t, n)) if *t == id => *n += 1,
                _ => out.push((id, 1)),
            },
            None => bad += 1,
        }
    }
    (out, bad)
}

async fn make_state(host_id: &str, runtime_dir: PathBuf) -> DaemonState {
    let pty = PtyManager::boot(host_id.to_string(), runtime_dir.clone()).await.unwrap();
    DaemonState::new(
        host_id.to_string(),
        host_id.to_string(),
        "test-host".into(),
        "127.0.0.1".into(),
        0,
        "tok-rv2".into(),
        None,
        None,
        pty,
        &runtime_dir,
    )
}

async fn reader_block(st: &DaemonState, root: &Path, name: &str, stall: f64, target: usize) -> (String, PathBuf) {
    let script = root.join("reader.py");
    if !script.exists() {
        std::fs::write(&script, READER).unwrap();
    }
    let out = root.join(format!("{name}.bin"));
    let blk = st
        .pty
        .create_block(CreateBlockOpts {
            name: Some(name.into()),
            cwd: Some(root.to_string_lossy().to_string()),
            command: Some(vec![
                "python3".into(),
                "-u".into(),
                script.to_string_lossy().to_string(),
                stall.to_string(),
                out.to_string_lossy().to_string(),
                target.to_string(),
            ]),
            size: Some(PaneSize::clamped(80, 24, 640, 384)),
            ..Default::default()
        })
        .await
        .unwrap();
    (blk.id, out)
}

struct Sess {
    tx: mpsc::UnboundedSender<WsFrame>,
    ctl: mpsc::UnboundedReceiver<Value>,
    task: tokio::task::JoinHandle<()>,
}

async fn open_session(st: &DaemonState, client_id: &str) -> Sess {
    let (in_tx, in_rx) = mpsc::unbounded_channel::<WsFrame>();
    let (outbox, mut out_rx) = PriorityOutbox::new();
    let task = tokio::spawn(run_ws_session(
        st.clone(),
        AuthContext::local_current_user(None),
        in_rx,
        outbox.clone(),
    ));
    let (ctl_tx, mut ctl) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(f) = out_rx.recv().await {
            if let WsFrame::Text(t) = f {
                if let Ok(v) = serde_json::from_str::<Value>(&t) {
                    let _ = ctl_tx.send(v);
                }
            }
        }
    });
    // v2.1 ControlHello: the same `instance_id` under the same principal
    // keys input dedup across reconnects (PROTOCOL_V2.md, Input dedup identity).
    in_tx
        .send(WsFrame::Text(
            json!({"t":"hello","api_revision":1,
                   "client":{"kind":"app","platform":"macos","instance_id":client_id}})
            .to_string(),
        ))
        .unwrap();
    loop {
        let v: Value = tokio::time::timeout(Duration::from_secs(5), ctl.recv()).await.unwrap().unwrap();
        if v["t"] == "welcome" {
            break;
        }
    }
    Sess { tx: in_tx, ctl, task }
}

fn sub(s: &Sess, block: &str) {
    s.tx.send(WsFrame::Text(json!({"t":"sub","id":"p1","sub_id":1,"name":block,"since_seq":0}).to_string()))
        .unwrap();
}

fn send(s: &Sess, seq: u64, payload: &[u8]) {
    s.tx.send(WsFrame::Binary(pack_frame(FTYPE_TERM_INPUT, 1, seq, payload))).unwrap();
}

async fn drain_acks(s: &mut Sess, quiet_ms: u64, ok: &mut HashSet<u64>, errs: &mut Vec<(u64, String)>) {
    while let Ok(Some(v)) = tokio::time::timeout(Duration::from_millis(quiet_ms), s.ctl.recv()).await {
        if v["t"] == "term_input_ack" {
            let seq = v["client_seq"].as_u64().unwrap();
            if v["ok"] == true {
                ok.insert(seq);
            } else {
                errs.push((seq, v["error"].as_str().unwrap_or("").to_string()));
            }
        }
    }
}

async fn wait_done(out: &Path, secs: u64) -> Vec<u8> {
    let done = PathBuf::from(format!("{}.done", out.display()));
    let dl = Instant::now() + Duration::from_secs(secs);
    while !done.exists() && Instant::now() < dl {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(done.exists(), "reader never finished: {:?}", std::fs::metadata(out).map(|m| m.len()));
    std::fs::read(out).unwrap()
}

fn tmp_root(tag: &str) -> PathBuf {
    let r = std::env::temp_dir().join(format!("rv12b-{tag}-{}", &Uuid::new_v4().simple().to_string()[..8]));
    std::fs::create_dir_all(&r).unwrap();
    r
}

/// F1 regression: after a reconnect while old session A has queued input, new seqs
/// sent on B MUST land behind A's queued seqs in strict `client_seq` FIFO order.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rv2_reconnect_new_input_overtakes_old_session_queue() {
    let root = tmp_root("order");
    let st = make_state("host-rv2a", root.join("run")).await;
    let n_old = 40usize;
    let n_new = 4usize;
    let total = n_old + n_new;
    let (bid, out) = reader_block(&st, &root, "o1", 4.0, total * CHUNK).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let mut a = open_session(&st, "cli-order").await;
    sub(&a, &bid);
    tokio::time::sleep(Duration::from_millis(300)).await;
    for i in 0..n_old {
        send(&a, (i + 1) as u64, &tagged(i, CHUNK));
    }
    tokio::time::sleep(Duration::from_millis(800)).await;
    let mut ok = HashSet::new();
    let mut errs = Vec::new();
    drain_acks(&mut a, 200, &mut ok, &mut errs).await;

    let mut b = open_session(&st, "cli-order").await;
    sub(&b, &bid);
    tokio::time::sleep(Duration::from_millis(300)).await;
    for i in 0..n_old {
        if !ok.contains(&((i + 1) as u64)) {
            send(&b, (i + 1) as u64, &tagged(i, CHUNK));
        }
    }
    for i in n_old..total {
        send(&b, (i + 1) as u64, &tagged(i, CHUNK));
    }
    let mut b_errs = Vec::new();
    drain_acks(&mut b, 300, &mut ok, &mut b_errs).await;

    drop(a.tx);
    let _ = tokio::time::timeout(Duration::from_secs(5), a.task).await;

    let dl = Instant::now() + Duration::from_secs(25);
    while ok.len() < total && Instant::now() < dl {
        for i in 0..total {
            if !ok.contains(&((i + 1) as u64)) {
                send(&b, (i + 1) as u64, &tagged(i, CHUNK));
            }
        }
        let mut e2 = Vec::new();
        drain_acks(&mut b, 400, &mut ok, &mut e2).await;
    }
    assert_eq!(ok.len(), total, "not all seqs acked");

    let data = wait_done(&out, 40).await;
    let (rs, bad) = runs(&data);
    let order: Vec<usize> = rs.iter().map(|(t, _)| *t).collect();
    let mut counts = std::collections::BTreeMap::new();
    for (t, units) in &rs {
        *counts.entry(*t).or_insert(0usize) += units;
    }
    let wrong_count: Vec<_> = counts.iter().filter(|(_, u)| **u != CHUNK / 8).collect();
    let in_order = order.windows(2).all(|w| w[0] < w[1]);
    let _ = st.pty.kill_block(&bid);
    drop(b.tx);
    let _ = std::fs::remove_dir_all(&root);
    assert!(wrong_count.is_empty() && bad == 0, "exactly-once violated: {wrong_count:?}");
    assert!(in_order, "acked input reached the PTY out of client_seq order: {order:?}");
}

/// F3 regression: after seq 4 is rejected for byte budget, smaller seq 5 MUST also
/// be rejected so no hole opens in the input stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rv2_byte_budget_rejection_then_smaller_item_accepted() {
    let root = tmp_root("budget");
    let st = make_state("host-rv2b", root.join("run")).await;
    let sizes: [usize; 5] = [4 << 20, 4 << 20, (7 << 20) / 2, 1 << 20, CHUNK];
    let total: usize = sizes.iter().sum();
    let (bid, _out) = reader_block(&st, &root, "b1", 30.0, total).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut s = open_session(&st, "cli-budget").await;
    sub(&s, &bid);
    tokio::time::sleep(Duration::from_millis(300)).await;
    for (i, sz) in sizes.iter().enumerate() {
        send(&s, (i + 1) as u64, &tagged(i, *sz));
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    let mut ok = HashSet::new();
    let mut errs = Vec::new();
    drain_acks(&mut s, 500, &mut ok, &mut errs).await;
    let _ = st.pty.kill_block(&bid);
    drop(s.tx);
    let _ = tokio::time::timeout(Duration::from_secs(3), s.task).await;
    let _ = std::fs::remove_dir_all(&root);
    let rejected_4 = errs.iter().any(|(q, e)| *q == 4 && e == "in_flight");
    let rejected_5 = errs.iter().any(|(q, e)| *q == 5 && e == "in_flight");
    assert!(
        rejected_4 && rejected_5,
        "seq 4 (byte budget) and smaller seq 5 must both answer retryable in_flight while backpressured ({errs:?})"
    );
}

/// N1 regression: once queue/block drains, transient `in_flight` backpressure MUST
/// clear automatically without waiting for a specific seq to be resent (even with
/// `client_seq == 0` traffic).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rv3_backpressure_clears_automatically_after_drain_without_resubmit() {
    let root = tmp_root("n1clear");
    let st = make_state("host-rv3-n1", root.join("run")).await;
    let sizes: [usize; 3] = [4 << 20, 4 << 20, (7 << 20) / 2];
    let accepted: usize = sizes.iter().sum();
    let (bid, out) = reader_block(&st, &root, "n1", 1.5, accepted + 16).await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    let mut s = open_session(&st, "cli-n1").await;
    sub(&s, &bid);
    tokio::time::sleep(Duration::from_millis(250)).await;
    for (i, sz) in sizes.iter().enumerate() {
        send(&s, (i + 1) as u64, &tagged(i + 1, *sz));
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    send(&s, 4, &tagged(4, 1 << 20));
    tokio::time::sleep(Duration::from_millis(120)).await;
    send(&s, 5, &tagged(5, CHUNK));
    let mut ok = HashSet::new();
    let mut errs = Vec::new();
    drain_acks(&mut s, 400, &mut ok, &mut errs).await;
    assert!(
        errs.iter().any(|(q, e)| *q == 4 && e == "in_flight"),
        "setup: expected seq 4 in_flight, got {errs:?}"
    );
    assert!(
        errs.iter().any(|(q, e)| *q == 5 && e == "in_flight"),
        "setup: expected seq 5 in_flight, got {errs:?}"
    );

    // Wait for seqs 1..3 to drain completely without ever resending 4 or 5.
    let dl = Instant::now() + Duration::from_secs(20);
    while Instant::now() < dl {
        let len = std::fs::metadata(&out).map(|m| m.len() as usize).unwrap_or(0);
        if len >= accepted {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(250)).await;
    // Send unsequenced traffic + new seq 6 (client dropped 4 & 5).
    send(&s, 0, b"0000000|");
    send(&s, 6, &tagged(6, 8));
    let mut got_6 = false;
    let dl2 = Instant::now() + Duration::from_secs(5);
    while Instant::now() < dl2 && !got_6 {
        if let Ok(Some(v)) = tokio::time::timeout(Duration::from_millis(300), s.ctl.recv()).await {
            if v["t"] == "term_input_ack" && v["client_seq"].as_u64() == Some(6) && v["ok"] == true {
                got_6 = true;
            }
        }
    }
    let _ = st.pty.kill_block(&bid);
    drop(s.tx);
    let _ = tokio::time::timeout(Duration::from_secs(3), s.task).await;
    let _ = std::fs::remove_dir_all(&root);
    assert!(got_6, "new seq 6 was not accepted immediately after queue drained");
}

/// N2 regression: a late frame from old connection A after B subscribed and sent
/// seqs 41..50 MUST NEVER steal B's ACKs onto A's closing outbox.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rv3_stale_connection_frame_never_steals_acks() {
    let root = tmp_root("n2steal");
    let st = make_state("host-rv3-n2", root.join("run")).await;
    let (bid, out) = reader_block(&st, &root, "n2", 2.5, 50 * CHUNK).await;
    tokio::time::sleep(Duration::from_millis(250)).await;

    let mut a = open_session(&st, "cli-steal").await;
    sub(&a, &bid);
    tokio::time::sleep(Duration::from_millis(250)).await;
    for q in 1..=40u64 {
        send(&a, q, &tagged(q as usize, CHUNK));
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut a_ok = HashSet::new();
    let mut a_errs = Vec::new();
    drain_acks(&mut a, 200, &mut a_ok, &mut a_errs).await;

    let mut b = open_session(&st, "cli-steal").await;
    sub(&b, &bid);
    tokio::time::sleep(Duration::from_millis(250)).await;
    for q in 1..=40u64 {
        if !a_ok.contains(&q) {
            send(&b, q, &tagged(q as usize, CHUNK));
        }
    }
    for q in 41..=50u64 {
        send(&b, q, &tagged(q as usize, CHUNK));
    }
    let mut b_ok = HashSet::new();
    let mut b_errs = Vec::new();
    drain_acks(&mut b, 250, &mut b_ok, &mut b_errs).await;

    // Late stale frame on A right before A disconnects.
    send(&a, 3, &tagged(3, CHUNK));
    tokio::time::sleep(Duration::from_millis(150)).await;
    drop(a.tx);
    let _ = tokio::time::timeout(Duration::from_secs(5), a.task).await;

    let _ = wait_done(&out, 30).await;
    let dl = Instant::now() + Duration::from_secs(10);
    while Instant::now() < dl && !(41..=50u64).all(|q| b_ok.contains(&q)) {
        drain_acks(&mut b, 250, &mut b_ok, &mut b_errs).await;
    }
    let missing_b: Vec<u64> = (41..=50).filter(|q| !b_ok.contains(q)).collect();
    let _ = st.pty.kill_block(&bid);
    drop(b.tx);
    let _ = tokio::time::timeout(Duration::from_secs(3), b.task).await;
    let _ = std::fs::remove_dir_all(&root);
    assert!(
        missing_b.is_empty(),
        "stale frame on old connection stole ACKs for B's seqs: {missing_b:?}"
    );
}

/// N4 regression: shared per-block byte budget (32 MiB) bounds total queued
/// memory across many distinct disconnected `client_id`s on one stalled block.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rv3_per_block_byte_budget_bounds_disconnected_clients() {
    let root = tmp_root("n4mem");
    let st = make_state("host-rv3-n4", root.join("run")).await;
    let (bid, _out) = reader_block(&st, &root, "n4", 600.0, 240 << 20).await;
    let mut accepted_bytes = 0usize;
    let mut saw_in_flight = false;
    for c in 0..16usize {
        let mut s = open_session(&st, &format!("cli-mem-{c}")).await;
        sub(&s, &bid);
        tokio::time::sleep(Duration::from_millis(60)).await;
        for q in 1..=8u64 {
            send(&s, q, &vec![b'x'; 1 << 20]);
        }
        let mut ok = HashSet::new();
        let mut errs = Vec::new();
        drain_acks(&mut s, 250, &mut ok, &mut errs).await;
        if errs.iter().any(|(_, e)| e == "in_flight") {
            saw_in_flight = true;
        }
        let rejected: HashSet<u64> = errs.iter().map(|(q, _)| *q).collect();
        accepted_bytes += (1..=8u64).filter(|q| !rejected.contains(q)).count() << 20;
        drop(s.tx);
        let _ = tokio::time::timeout(Duration::from_secs(3), s.task).await;
    }
    let _ = st.pty.kill_block(&bid);
    st.layout_remove_leaf(&bid);
    let _ = std::fs::remove_dir_all(&root);
    assert!(saw_in_flight, "expected shared per-block byte budget to answer in_flight");
    assert!(
        accepted_bytes <= 48 << 20,
        "shared per-block budget failed to bound queued input across disconnected clients: {} MiB",
        accepted_bytes >> 20
    );
}

/// F2 regression: same-connection resubscribe while input is backpressured MUST
/// deliver the real `term_input_ack` for every in-flight seq on this connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rv2_same_conn_resubscribe_in_flight_item_never_acked() {
    let root = tmp_root("resub");
    let st = make_state("host-rv2c", root.join("run")).await;
    let n = 30usize;
    let (bid, out) = reader_block(&st, &root, "s1", 3.0, n * CHUNK).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut s = open_session(&st, "cli-resub").await;
    sub(&s, &bid);
    tokio::time::sleep(Duration::from_millis(300)).await;
    for i in 0..n {
        send(&s, (i + 1) as u64, &tagged(i, CHUNK));
    }
    tokio::time::sleep(Duration::from_millis(700)).await;
    let mut ok = HashSet::new();
    let mut errs = Vec::new();
    drain_acks(&mut s, 200, &mut ok, &mut errs).await;
    sub(&s, &bid);
    for i in 0..n {
        if !ok.contains(&((i + 1) as u64)) {
            send(&s, (i + 1) as u64, &tagged(i, CHUNK));
        }
    }
    let mut inflight_seqs = Vec::new();
    let dl = Instant::now() + Duration::from_secs(20);
    while Instant::now() < dl {
        if let Ok(Some(v)) = tokio::time::timeout(Duration::from_millis(300), s.ctl.recv()).await {
            if v["t"] == "term_input_ack" {
                let q = v["client_seq"].as_u64().unwrap();
                if v["ok"] == true {
                    ok.insert(q);
                } else if v["error"] == "in_flight" {
                    inflight_seqs.push(q);
                } else {
                    errs.push((q, v["error"].to_string()));
                }
            }
        }
        if PathBuf::from(format!("{}.done", out.display())).exists() && ok.len() >= n {
            break;
        }
    }
    let never_acked: Vec<u64> = inflight_seqs.iter().copied().filter(|q| !ok.contains(q)).collect();
    let data = wait_done(&out, 30).await;
    let (rs, bad) = runs(&data);
    let order: Vec<usize> = rs.iter().map(|(t, _)| *t).collect();
    let _ = st.pty.kill_block(&bid);
    drop(s.tx);
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(bad, 0);
    assert!(order.windows(2).all(|w| w[0] < w[1]), "out of order: {order:?}");
    assert!(never_acked.is_empty(), "in_flight seqs whose original ack never arrives: {never_acked:?}");
}

/// F4 regression: REST input wraps cancel-safe `enqueue_input` with the timeout, so
/// any call that times out NEVER delivers bytes to the PTY later.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rv2_enqueue_timeout_never_delivers_timed_out_bytes() {
    let root = tmp_root("rest");
    let st = make_state("host-rv2d", root.join("run")).await;
    let (bid, out) = reader_block(&st, &root, "r1", 4.0, 64 * CHUNK).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let mut sent = 0usize;
    let mut timed_out = Vec::new();
    for i in 0..80usize {
        let fut = st.pty.enqueue_input(&bid, bytes::Bytes::from(tagged(i, CHUNK)));
        match tokio::time::timeout(Duration::from_millis(150), fut).await {
            Ok(Ok(_pending)) => sent += 1,
            Ok(Err(e)) => panic!("err {e}"),
            Err(_) => {
                timed_out.push(i);
                break;
            }
        }
    }
    assert!(!timed_out.is_empty(), "expected enqueue_input to time out once shim channel fills (sent={sent})");
    let data = wait_done(&out, 30).await;
    let (rs, _) = runs(&data);
    let tags: HashSet<usize> = rs.iter().map(|(t, _)| *t).collect();
    let written_after_timeout: Vec<usize> = timed_out.iter().copied().filter(|t| tags.contains(t)).collect();
    let _ = st.pty.kill_block(&bid);
    let _ = std::fs::remove_dir_all(&root);
    assert!(
        written_after_timeout.is_empty(),
        "timed-out enqueue_input still delivered bytes to PTY: {written_after_timeout:?}"
    );
}
