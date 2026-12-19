//! Adversarial review stress tests for monotonic scrollback coordinates.
use kore_proto::model::PaneSize;
use kore_vt::{GhosttyVtEngine, VtEngine};

fn strip(s: &str) -> String {
    let mut out = String::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == 0x1b {
            i += 1;
            if i < b.len() && b[i] == b'[' {
                i += 1;
                while i < b.len() && !(0x40..=0x7e).contains(&b[i]) {
                    i += 1;
                }
                i += 1;
            } else if i < b.len() && b[i] == b']' {
                while i < b.len() && b[i] != 0x07 && b[i] != 0x1b {
                    i += 1;
                }
                i += 1;
            } else {
                i += 1;
            }
        } else {
            out.push(b[i] as char);
            i += 1;
        }
    }
    out.trim_end().to_string()
}

/// Every retained line at monotonic index `k` (within one epoch) must be `L{k}`
/// assuming line `k` was the k-th line ever printed in that epoch.
fn verify_all(engine: &GhosttyVtEngine, label: &str) -> (u64, u64, usize) {
    let vp = engine.viewport_snapshot(0, false);
    let base = vp.scrollback_base_line as usize;
    let total = vp.scrollback_lines;
    let mut before = base + total;
    let mut checked = 0usize;
    while before > base {
        let ch = engine.scrollback_slice(Some(before), 2000, Some(vp.scrollback_epoch));
        assert_eq!(ch.epoch, vp.scrollback_epoch);
        assert!(!ch.lines.is_empty(), "{label}: empty chunk before {before}");
        for (i, raw) in ch.lines.iter().enumerate() {
            let abs = ch.start_line + i;
            let txt = strip(raw);
            assert_eq!(
                txt,
                format!("L{abs:06}"),
                "{label}: index {abs} drifted (base={base} total={total} epoch={})",
                vp.scrollback_epoch
            );
            checked += 1;
        }
        before = ch.start_line;
    }
    (vp.scrollback_epoch, vp.scrollback_base_line, checked)
}

#[test]
fn rv_hard_15k_lines_small_chunks_10k_cap() {
    let mut e = GhosttyVtEngine::new(PaneSize::clamped(100, 24, 800, 384), 10_000);
    let e0 = e.viewport_snapshot(0, false).scrollback_epoch;
    let mut n = 0u64;
    while n < 15_000 {
        let mut buf = String::new();
        while buf.len() < 4000 && n < 15_000 {
            buf.push_str(&format!("L{n:06}\r\n"));
            n += 1;
        }
        e.feed(buf.as_bytes());
    }
    let (epoch, base, checked) = verify_all(&e, "15k");
    assert_eq!(epoch, e0, "incremental trims must not bump epoch");
    assert!(base > 0);
    assert!(checked >= 9_000);
}

#[test]
fn rv_hard_single_burst_exceeding_cap_bumps_epoch_or_keeps_valid_coords() {
    let mut e = GhosttyVtEngine::new(PaneSize::clamped(100, 24, 800, 384), 1_000);
    let mut buf = String::new();
    for n in 0..500u64 {
        buf.push_str(&format!("L{n:06}\r\n"));
    }
    e.feed(buf.as_bytes());
    let vp0 = e.viewport_snapshot(0, false);

    // One single feed with 20k lines (> 1000-line cap) evicts the entire ring.
    let mut big = String::new();
    for n in 500..20_500u64 {
        big.push_str(&format!("L{n:06}\r\n"));
    }
    e.feed(big.as_bytes());
    let vp1 = e.viewport_snapshot(0, false);
    if vp1.scrollback_epoch == vp0.scrollback_epoch {
        let tail = e.scrollback_slice(None, 5, Some(vp1.scrollback_epoch));
        for (i, raw) in tail.lines.iter().enumerate() {
            let abs = tail.start_line + i;
            assert_eq!(
                strip(raw),
                format!("L{abs:06}"),
                "same-epoch coordinate drift after full-ring burst"
            );
        }
    } else {
        assert_eq!(vp1.scrollback_base_line, 0);
    }
}

#[test]
fn rv_hard_row_grow_and_shrink_resize_should_not_bump_epoch() {
    let mut e = GhosttyVtEngine::new(PaneSize::clamped(100, 24, 800, 384), 10_000);
    let mut buf = String::new();
    for n in 0..2_000u64 {
        buf.push_str(&format!("L{n:06}\r\n"));
    }
    e.feed(buf.as_bytes());
    let vp0 = e.viewport_snapshot(0, false);
    e.resize(PaneSize::clamped(100, 40, 800, 640));
    let vp1 = e.viewport_snapshot(0, false);
    assert_eq!(
        vp1.scrollback_epoch, vp0.scrollback_epoch,
        "rows-only grow resize must not bump epoch"
    );
    assert_eq!(vp1.scrollback_base_line, vp0.scrollback_base_line);
    verify_all(&e, "after-row-grow");

    // Shrink rows back down; scrollback grows again and stays in the same epoch.
    e.resize(PaneSize::clamped(100, 20, 800, 320));
    let vp2 = e.viewport_snapshot(0, false);
    assert_eq!(
        vp2.scrollback_epoch, vp0.scrollback_epoch,
        "rows-only shrink resize must not bump epoch"
    );
    assert_eq!(vp2.scrollback_base_line, vp0.scrollback_base_line);
    verify_all(&e, "after-row-shrink");
}

#[test]
fn rv_hard_cols_resize_in_alt_screen_then_trim() {
    let mut e = GhosttyVtEngine::new(PaneSize::clamped(100, 24, 800, 384), 1_000);
    let mut n = 0u64;
    let emit = |e: &mut GhosttyVtEngine, cnt: u64, n: &mut u64| {
        let mut buf = String::new();
        for _ in 0..cnt {
            buf.push_str(&format!("L{:06}\r\n", *n));
            *n += 1;
        }
        e.feed(buf.as_bytes());
    };
    emit(&mut e, 900, &mut n);
    e.feed(b"\x1b[?1049h");
    e.resize(PaneSize::clamped(90, 24, 720, 384));
    e.resize(PaneSize::clamped(100, 24, 800, 384));
    let mut buf = String::from("\x1b[?1049l");
    for _ in 0..3000u64 {
        buf.push_str(&format!("X{n:06}\r\n"));
        n += 1;
    }
    e.feed(buf.as_bytes());
    let vp = e.viewport_snapshot(0, false);
    let tail0 = e.scrollback_slice(None, 1, Some(vp.scrollback_epoch));
    let t0 = strip(&tail0.lines[0]);
    let abs0 = tail0.start_line;
    let mut buf = String::new();
    for _ in 0..500u64 {
        buf.push_str(&format!("X{n:06}\r\n"));
        n += 1;
    }
    e.feed(buf.as_bytes());
    let vp2 = e.viewport_snapshot(0, false);
    if vp2.scrollback_epoch == vp.scrollback_epoch && (abs0 as u64) >= vp2.scrollback_base_line {
        let again = e.scrollback_slice(Some(abs0 + 1), 1, Some(vp2.scrollback_epoch));
        assert_eq!(
            strip(&again.lines[0]),
            t0,
            "monotonic index {abs0} changed content within the same epoch"
        );
    }
}

#[test]
fn rv_hard_reset_and_csi3j_epochs() {
    let mut e = GhosttyVtEngine::new(PaneSize::clamped(100, 24, 800, 384), 10_000);
    let mut buf = String::new();
    for n in 0..200u64 {
        buf.push_str(&format!("L{n:06}\r\n"));
    }
    e.feed(buf.as_bytes());
    let e1 = e.viewport_snapshot(0, false).scrollback_epoch;
    e.feed(b"\x1bc");
    let e2 = e.viewport_snapshot(0, false).scrollback_epoch;
    assert!(e2 > e1, "RIS must bump epoch ({e1} -> {e2})");
    e.feed(buf.as_bytes());
    e.feed(b"\x1b[3J");
    let e3 = e.viewport_snapshot(0, false).scrollback_epoch;
    assert!(e3 > e2, "CSI 3 J must bump epoch");
    e.feed(buf.as_bytes());
    let e4 = e.viewport_snapshot(0, false).scrollback_epoch;
    let mut both = String::from("\x1b[3J");
    both.push_str(&buf);
    e.feed(both.as_bytes());
    let vp5 = e.viewport_snapshot(0, false);
    assert!(
        vp5.scrollback_epoch > e4,
        "CSI 3 J + output in one feed must bump epoch"
    );
}

#[test]
fn rv_hard_legacy_client_tail_request_after_eviction() {
    let mut e = GhosttyVtEngine::new(PaneSize::clamped(100, 24, 800, 384), 10_000);
    let mut n = 0u64;
    while n < 15_000 {
        let mut buf = String::new();
        while buf.len() < 4000 && n < 15_000 {
            buf.push_str(&format!("L{n:06}\r\n"));
            n += 1;
        }
        e.feed(buf.as_bytes());
    }
    let vp = e.viewport_snapshot(0, false);
    assert!(vp.scrollback_base_line > 0);
    // Legacy client omitting `epoch` sends before_line = vp.scrollback_lines -> must return newest tail
    // in consistent relative coordinates (start_line in 0..total_lines, base_line=0, epoch=0).
    let web = e.scrollback_slice(Some(vp.scrollback_lines), 250, None);
    let tail = e.scrollback_slice(None, 250, None);
    assert_eq!(web.start_line, tail.start_line);
    assert_eq!(web.base_line, 0);
    assert_eq!(web.epoch, 0);
    assert_eq!(web.start_line + web.lines.len(), web.total_lines);
    assert_eq!(web.lines, tail.lines);
}

#[test]
fn rv3_legacy_pagination_second_page_after_eviction() {
    let mut e = GhosttyVtEngine::new(PaneSize::clamped(100, 24, 800, 384), 10_000);
    let mut n = 0u64;
    while n < 30_000 {
        let mut buf = String::new();
        while buf.len() < 4000 && n < 30_000 {
            buf.push_str(&format!("L{n:06}\r\n"));
            n += 1;
        }
        e.feed(buf.as_bytes());
    }
    let vp = e.viewport_snapshot(0, false);
    assert!(vp.scrollback_base_line > 15_000);
    let p1 = e.scrollback_slice(None, 250, None);
    assert_eq!(p1.lines.len(), 250);
    assert_eq!(p1.base_line, 0);
    assert_eq!(p1.epoch, 0);
    // Every line index fits in 0..total_lines (legacy merge contract).
    assert!(p1.start_line + p1.lines.len() <= p1.total_lines);

    // Passing p1.start_line straight back must fetch the strictly older page 2!
    let p2 = e.scrollback_slice(Some(p1.start_line), 250, None);
    assert_eq!(p2.lines.len(), 250);
    assert_eq!(p2.start_line + 250, p1.start_line);
    assert_ne!(strip(&p2.lines[0]), strip(&p1.lines[0]));
    // Verify p2's last line immediately precedes p1's first line.
    let p1_first: u64 = strip(&p1.lines[0])[1..].parse().unwrap();
    let p2_last: u64 = strip(&p2.lines[249])[1..].parse().unwrap();
    assert_eq!(p2_last + 1, p1_first);
}

#[test]
fn rv3_alt_exit_plus_csi3j_same_feed_must_bump_epoch() {
    let mut e = GhosttyVtEngine::new(PaneSize::clamped(100, 24, 800, 384), 10_000);
    let mut n = 0u64;
    while n < 15_000 {
        let mut buf = String::new();
        while buf.len() < 4000 && n < 15_000 {
            buf.push_str(&format!("L{n:06}\r\n"));
            n += 1;
        }
        e.feed(buf.as_bytes());
    }
    let pre = e.viewport_snapshot(0, false);
    assert!(pre.scrollback_base_line > 0 && pre.scrollback_lines > 0);

    // Enter alt screen, then leave alt screen AND clear scrollback in one single feed.
    e.feed(b"\x1b[?1049h");
    e.feed(b"\x1b[?1049l\x1b[H\x1b[2J\x1b[3J");
    let mid = e.viewport_snapshot(0, false);
    assert!(
        mid.scrollback_epoch > pre.scrollback_epoch,
        "alt-exit + CSI 3J in one feed must bump epoch ({} -> {})",
        pre.scrollback_epoch,
        mid.scrollback_epoch
    );
    assert_eq!(mid.scrollback_base_line, 0);
    assert_eq!(mid.scrollback_lines, 0);

    // Subsequent lines start fresh at index 0 in the new epoch without reusing old epoch coords.
    let mut after = String::new();
    for k in 0..500u64 {
        after.push_str(&format!("L{k:06}\r\n"));
    }
    e.feed(after.as_bytes());
    let (post_epoch, _, checked) = verify_all(&e, "post-alt-exit-csi3j");
    assert_eq!(post_epoch, mid.scrollback_epoch);
    assert!(checked >= 450);
}

#[test]
fn rv3_rows_grow_consuming_all_scrollback_preserves_epoch() {
    let mut e = GhosttyVtEngine::new(PaneSize::clamped(80, 10, 640, 160), 1_000);
    for n in 0..17u64 {
        e.feed(format!("L{n:06}\r\n").as_bytes());
    }
    let vp0 = e.viewport_snapshot(0, false);
    assert!(vp0.scrollback_lines >= 5 && vp0.scrollback_lines <= 10);

    // Grow rows enough to pull ALL scrollback rows into the active screen (scrollback_lines -> 0).
    e.resize(PaneSize::clamped(80, 30, 640, 480));
    let vp1 = e.viewport_snapshot(0, false);
    assert_eq!(vp1.scrollback_lines, 0);
    assert_eq!(
        vp1.scrollback_epoch, vp0.scrollback_epoch,
        "rows-only grow consuming all scrollback must not bump epoch"
    );

    // Shrink rows back: original lines return to scrollback under the exact same epoch & indices.
    e.resize(PaneSize::clamped(80, 10, 640, 160));
    let vp2 = e.viewport_snapshot(0, false);
    assert_eq!(vp2.scrollback_lines, vp0.scrollback_lines);
    assert_eq!(vp2.scrollback_epoch, vp0.scrollback_epoch);
    verify_all(&e, "rows-grow-all-then-shrink");
}

#[test]
fn rv3_restore_after_post_checkpoint_bump_never_repeats_live_epoch() {
    let mut pre = GhosttyVtEngine::new(PaneSize::clamped(80, 24, 640, 384), 500);
    for i in 0..40 {
        pre.feed(format!("line-{i:03}\r\n").as_bytes());
    }
    // Take checkpoint BEFORE subsequent epoch bumps, simulating a 30s-old checkpoint.
    let stale_checkpoint = pre.viewport_snapshot(1000, true);
    // Live engine bumps epoch multiple times before a simulated SIGKILL crash.
    for _ in 0..5 {
        pre.feed(b"\x1b[3J");
        pre.feed(b"after-clear\r\n");
    }
    let live_epoch_at_crash = pre.viewport_snapshot(2000, false).scrollback_epoch;
    assert_eq!(live_epoch_at_crash, stale_checkpoint.scrollback_epoch + 5);

    let mut post = GhosttyVtEngine::new(PaneSize::clamped(80, 24, 640, 384), 500);
    post.restore_snapshot(&stale_checkpoint);
    let restored = post.viewport_snapshot(1000, false);
    assert!(
        restored.scrollback_epoch > live_epoch_at_crash,
        "restored epoch {} must strictly exceed pre-crash live epoch {} (checkpoint was {})",
        restored.scrollback_epoch,
        live_epoch_at_crash,
        stale_checkpoint.scrollback_epoch
    );
    assert!(
        restored.scrollback_epoch < (1u64 << 53),
        "scrollback_epoch must remain JS-safe (< 2^53), got {}",
        restored.scrollback_epoch
    );
}

#[test]
fn rv_hard_restore_snapshot_epoch_never_goes_backwards() {
    let mut pre = GhosttyVtEngine::new(PaneSize::clamped(80, 24, 640, 384), 500);
    let e0 = pre.viewport_snapshot(0, false).scrollback_epoch;
    for i in 0..40 {
        pre.feed(format!("line-{i:03}\r\n").as_bytes());
    }
    for _ in 0..6 {
        pre.feed(b"\x1b[3J");
        pre.feed(b"after-clear\r\n");
    }
    let snap = pre.viewport_snapshot(1234, true);
    let pre_epoch = snap.scrollback_epoch;
    assert!(pre_epoch >= e0 + 6, "expected pre_epoch >= {}, got {pre_epoch}", e0 + 6);

    let mut post = GhosttyVtEngine::new(PaneSize::clamped(80, 24, 640, 384), 500);
    post.restore_snapshot(&snap);
    let post_snap = post.viewport_snapshot(1234, false);
    assert!(
        post_snap.scrollback_epoch > pre_epoch,
        "post-restart epoch {} must strictly exceed persisted epoch {}",
        post_snap.scrollback_epoch,
        pre_epoch
    );
}
