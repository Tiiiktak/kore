//! Regression tests from PR #12 round-2 review (F1–F4).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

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
    let task = tokio::spawn(run_ws_session(st.clone(), in_rx, outbox.clone()));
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
    let _ = ctl.recv().await;
    in_tx
        .send(WsFrame::Text(json!({"t":"hello","client_id":client_id,"client_kind":"macos"}).to_string()))
        .unwrap();
    loop {
        let v: Value = tokio::time::timeout(Duration::from_secs(5), ctl.recv()).await.unwrap().unwrap();
        if v["t"] == "hello" && v["dedup_client_id"] == client_id {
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
    let rejected_4 = errs.iter().any(|(q, e)| *q == 4 && e.contains("budget"));
    let seq5_not_rejected = !errs.iter().any(|(q, _)| *q == 5);
    assert!(
        !(rejected_4 && seq5_not_rejected),
        "seq 4 rejected for budget while later seq 5 was accepted: hole in input stream ({errs:?})"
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
