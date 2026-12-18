//! Empirical benchmark & contract experiment for official `libghostty-vt 1.1.0`
//! `snapshot.h` (incremental READY -> NEXT binary decode) and `ghostty_terminal_compress()`.

use std::ptr;
use std::time::Instant;

use kore_proto::model::PaneSize;
use kore_vt::sys::*;
use kore_vt::{GhosttyVtEngine, VtEngine};

#[test]
fn empirical_snapshot_h_and_scrollback_compression() {
    let mut vt = GhosttyVtEngine::new(PaneSize::clamped(120, 36, 960, 576), 10_000);
    for i in 0..3000 {
        let line = format!(
            "\x1b[38;2;215;119;87m[{i:04}]\x1b[0m \x1b[1;34mcrates/kore-vt/src/engine.rs\x1b[0m: \
             中文输出测试 🚀 line payload padding 0123456789abcdef\r\n"
        );
        vt.feed(line.as_bytes());
    }
    vt.feed(b"\x1b]2;bench-ghostty\x07\x1b[?2004hready> ");

    // 1. Compare KORESNP1 viewport-only vs KORESNP1 full vs libghostty-vt native snapshot.h
    let t0 = Instant::now();
    let koresnp_vp = vt.viewport_snapshot(100, false).to_bytes(true).unwrap();
    let koresnp_vp_us = t0.elapsed().as_micros();

    let t1 = Instant::now();
    let koresnp_full = vt.viewport_snapshot(100, true).to_bytes(true).unwrap();
    let koresnp_full_us = t1.elapsed().as_micros();

    let t2 = Instant::now();
    let mut snap_ptr: *mut u8 = ptr::null_mut();
    let mut snap_len: usize = 0;
    let enc_rc = unsafe {
        ghostty_snapshot_encode_alloc(vt.raw_handle(), ptr::null(), &mut snap_ptr, &mut snap_len)
    };
    let native_enc_us = t2.elapsed().as_micros();
    assert_eq!(enc_rc, GHOSTTY_SUCCESS, "ghostty_snapshot_encode_alloc failed: {enc_rc}");
    assert!(!snap_ptr.is_null() && snap_len > 16);

    let snap_bytes = unsafe { std::slice::from_raw_parts(snap_ptr, snap_len).to_vec() };
    unsafe { ghostty_free(ptr::null(), snap_ptr, snap_len) };

    let magic_ascii: String = snap_bytes[..12]
        .iter()
        .map(|&b| if b.is_ascii_graphic() { b as char } else { '.' })
        .collect();
    let magic_hex: String = snap_bytes[..12].iter().map(|b| format!("{b:02x}")).collect();

    // 2. Incremental READY (viewport-first) -> NEXT (history pages) decode
    let mut dec: GhosttySnapshotDecoder = ptr::null_mut();
    let rc_new = unsafe {
        ghostty_snapshot_decoder_new_buf(ptr::null(), &mut dec, snap_bytes.as_ptr(), snap_bytes.len())
    };
    assert_eq!(rc_new, GHOSTTY_SUCCESS);

    let t3 = Instant::now();
    let mut restored: GhosttyTerminal = ptr::null_mut();
    let rc_ready = unsafe { ghostty_snapshot_decoder_ready(dec, &mut restored) };
    let ready_us = t3.elapsed().as_micros();
    assert_eq!(rc_ready, GHOSTTY_SUCCESS);
    assert!(!restored.is_null());

    // Immediately verify cursor & active viewport are ready BEFORE decoding history!
    let mut r_cx: u16 = 0;
    let mut r_cy: u16 = 0;
    unsafe {
        ghostty_terminal_get(restored, GHOSTTY_TERMINAL_DATA_CURSOR_X, (&mut r_cx as *mut u16).cast());
        ghostty_terminal_get(restored, GHOSTTY_TERMINAL_DATA_CURSOR_Y, (&mut r_cy as *mut u16).cast());
    }
    assert_eq!(r_cx, vt.cursor().x);
    assert_eq!(r_cy, vt.cursor().y);

    let t4 = Instant::now();
    let mut pages = 0usize;
    loop {
        let step = unsafe { ghostty_snapshot_decoder_next(dec) };
        if step == GHOSTTY_SUCCESS {
            pages += 1;
        } else {
            assert_eq!(step, GHOSTTY_NO_VALUE, "unexpected next rc={step}");
            break;
        }
    }
    let next_us = t4.elapsed().as_micros();

    let mut restored_sb: usize = 0;
    unsafe {
        ghostty_terminal_get(
            restored,
            GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS,
            (&mut restored_sb as *mut usize).cast(),
        );
        ghostty_snapshot_decoder_free(dec);
        ghostty_terminal_free(restored);
    }
    assert_eq!(restored_sb, vt.scrollback_len());

    // 3. Measure scrollback compression (`ghostty_terminal_compress`)
    let before = vt.memory_usage().expect("memory_usage supported");
    let t5 = Instant::now();
    let comp_res = vt.compress_scrollback(true);
    let comp_us = t5.elapsed().as_micros();
    let after = vt.memory_usage().expect("memory_usage supported");

    println!(
        "EMPIRICAL_GHOSTTY_1_1_BENCH:\n\
         - scrollback_rows={}\n\
         - KORESNP1 viewport_only: {} bytes in {} us\n\
         - KORESNP1 full_with_sb:  {} bytes in {} us\n\
         - native snapshot.h:      {} bytes in {} us (magic_hex={} ascii={:?})\n\
         - native READY decode:    {} us (immediate renderable cursor=({},{}))\n\
         - native NEXT history:    {} pages in {} us (restored_sb={})\n\
         - compress(FULL):         rc={} supported={} in {} us | resident {} -> {} bytes (compressed_pages={} compressed_bytes={})",
        vt.scrollback_len(),
        koresnp_vp.len(),
        koresnp_vp_us,
        koresnp_full.len(),
        koresnp_full_us,
        snap_bytes.len(),
        native_enc_us,
        magic_hex,
        magic_ascii,
        ready_us,
        r_cx,
        r_cy,
        pages,
        next_us,
        restored_sb,
        comp_res,
        before.compression_supported,
        comp_us,
        before.primary_resident_bytes,
        after.primary_resident_bytes,
        after.primary_compressed_pages,
        after.primary_compressed_bytes,
    );
}
