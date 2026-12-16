"""Unit tests for kore.protocols (REX-01, REX-02, REX-03, REX-10, REX-12/14 wire).

Uses stdlib unittest.TestCase only (zero third-party dependencies).
"""

from __future__ import annotations

import base64
import hashlib
import hmac
import os
import stat
import struct
import sys
import tempfile
import time
import unittest
import zlib

SRC_DIR = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src")
if SRC_DIR not in sys.path:
    sys.path.insert(0, SRC_DIR)

from kore.protocols.binary_wire import (
    AUDIO_CODEC_PCM16K_MONO,
    AUDIO_DIR_MIC_UP,
    FTYPE_AUDIO_PCM,
    FTYPE_TERM_APC_EVENT,
    FTYPE_TERM_DATA,
    FTYPE_TERM_INPUT,
    FTYPE_TERM_RESUME_ACK,
    FTYPE_TERM_RESUME_REQ,
    FTYPE_TERM_SEQ_GAP,
    FTYPE_TERM_SNAPSHOT,
    GHOSTSNP_MAGIC,
    GHOSTSNP_TAG_FINISH,
    GHOSTSNP_TAG_MODES,
    GHOSTSNP_TAG_SCROLLBACK,
    GHOSTSNP_TAG_VIEWPORT,
    HEADER_SIZE,
    MODE_ALT_SCREEN,
    MODE_CANONICAL_ECHO,
    WIRE_VERSION,
    decode_apc_event,
    decode_ghostsnp,
    decode_snapshot,
    encode_apc_event,
    encode_ghostsnp,
    encode_snapshot,
    generate_apc_nonce,
    pack_audio_pcm,
    pack_frame,
    unpack_audio_pcm,
    unpack_frame,
)
from kore.protocols.entity_ids import (
    DEFAULT_BLOCK_REGISTRY,
    BlockTypeSpec,
    EntityRegistry,
    build_default_block_registry,
    is_valid_entity_id,
    make_id,
    new_entity_id,
    parse_id,
)
from kore.protocols.machine_id import (
    get_machine_id,
    is_shared_filesystem,
    resolve_sharded_state_dir,
    shared_config_path,
)
from kore.protocols.osc7501 import (
    MAX_PENDING_PROBE_REPLIES,
    OSC_7501_PROBE_REPLY,
    PRIORITY_RANK,
    Osc7501Tracker,
    parse_osc7501_payload,
    sanitize_text,
)
from kore.protocols.osc7577 import (
    BUILTIN_TRUST_RULES,
    Osc7577Tracker,
    ResumeTrustRule,
    build_osc7577_payload,
    check_path_safe,
    compute_osc7577_mac,
    default_claude_trust_rule,
    evaluate_resume_trust,
    generate_osc7577_token,
    parse_and_verify_osc7577,
    redact_resume_event,
)


class TestEntityIdsRex01(unittest.TestCase):
    def test_make_and_parse_id_roundtrip(self) -> None:
        for kind in ("session", "window", "block", "node"):
            eid = make_id(kind)
            self.assertTrue(eid.startswith(f"{kind}:"))
            self.assertTrue(is_valid_entity_id(eid, expected_kind=kind))
            parsed_kind, raw_uuid = parse_id(eid)
            self.assertEqual(parsed_kind, kind)
            self.assertEqual(len(raw_uuid), 20)
        self.assertFalse(is_valid_entity_id("bad-no-colon"))
        self.assertFalse(is_valid_entity_id("session:nothex!"))
        with self.assertRaises(ValueError):
            new_entity_id("BAD KIND!")
        with self.assertRaises(ValueError):
            parse_id("session:short")

    def test_registry_immutable_uuid_across_rename_and_restart(self) -> None:
        with tempfile.TemporaryDirectory(prefix="kp-ent-") as td:
            reg_path = os.path.join(td, "entities.json")
            reg1 = EntityRegistry(reg_path)
            eid = reg1.ensure("session", "10.0.0.1/kore-dev", label="dev", block_type="terminal")
            self.assertEqual(reg1.ensure("session", "10.0.0.1/kore-dev"), eid)
            self.assertEqual(reg1.key_to_id("session", "10.0.0.1/kore-dev"), eid)

            # Mutate label and rebind key -> UUID MUST stay constant
            self.assertTrue(reg1.set_label(eid, "primary-dev"))
            self.assertTrue(reg1.rebind_key(eid, "10.0.0.1/kore-renamed"))
            self.assertEqual(reg1.key_to_id("session", "10.0.0.1/kore-renamed"), eid)
            self.assertIsNone(reg1.key_to_id("session", "10.0.0.1/kore-dev"))

            # Verify 0600 permissions
            mode = stat.S_IMODE(os.stat(reg_path).st_mode)
            self.assertEqual(mode, 0o600)

            # Reload from disk (simulating daemon restart)
            reg2 = EntityRegistry(reg_path)
            resolved = reg2.resolve(eid)
            self.assertIsNotNone(resolved)
            assert resolved is not None
            self.assertEqual(resolved["label"], "primary-dev")
            self.assertEqual(resolved["key"], "10.0.0.1/kore-renamed")
            self.assertEqual(reg2.ensure("session", "10.0.0.1/kore-renamed"), eid)

    def test_pluggable_block_type_registry(self) -> None:
        for btype in ("terminal", "chat", "files", "browser", "tunnel", "fs", "audio"):
            spec = DEFAULT_BLOCK_REGISTRY.get(btype)
            self.assertIsNotNone(spec)
            assert spec is not None
            self.assertEqual(spec.type_id, btype)
            self.assertEqual(DEFAULT_BLOCK_REGISTRY.get(spec.canonical_id), spec)

        reg = build_default_block_registry()
        custom = BlockTypeSpec(
            type_id="metrics",
            canonical_id="com.kore.plugin.metrics",
            display_name="Metrics",
            capabilities=("stream",),
        )
        reg.register(custom)
        self.assertTrue(reg.has("metrics"))
        self.assertEqual(reg.get("com.kore.plugin.metrics"), custom)
        self.assertTrue(reg.unregister("metrics"))
        self.assertFalse(reg.has("metrics"))


class TestOsc7501Rex02(unittest.TestCase):
    def test_all_seven_fields_and_validation(self) -> None:
        title_b64 = base64.b64encode("Allow bash?".encode("utf-8")).decode("ascii")
        msg_b64 = base64.b64encode("line1\nline2\tOK".encode("utf-8")).decode("ascii")
        payload = (
            f"state=blocked:id=build/test/unit:kind=permission:progress=65:"
            f"app=claude:title={title_b64}:msg={msg_b64}"
        )
        rec = parse_osc7501_payload(payload, now=1000.0)
        self.assertIsNotNone(rec)
        assert rec is not None
        self.assertEqual(rec.state, "blocked")
        self.assertEqual(rec.id, "build/test/unit")
        self.assertEqual(rec.kind, "permission")
        self.assertEqual(rec.progress, 65)
        self.assertEqual(rec.app, "claude")
        self.assertEqual(rec.title, "Allow bash?")
        self.assertEqual(rec.msg, "line1 line2 OK")
        self.assertEqual(rec.priority, PRIORITY_RANK["blocked"])

        # kind is ignored on non-blocked states; progress is ignored on done/error/idle
        rec2 = parse_osc7501_payload("state=done:kind=permission:progress=50:app=cargo")
        assert rec2 is not None
        self.assertEqual(rec2.kind, "")
        self.assertIsNone(rec2.progress)

        # >8 id levels or >128B id rejected
        self.assertIsNone(parse_osc7501_payload("state=working:id=a/b/c/d/e/f/g/h/i"))
        self.assertIsNone(parse_osc7501_payload(f"state=working:id={'x' * 129}"))
        # 8 levels exact accepted
        self.assertIsNotNone(parse_osc7501_payload("state=working:id=a/b/c/d/e/f/g/h"))

        # Field length clamping: app <=32B, title <=192B, msg <=2048B (while total raw <=4096B)
        long_title = base64.b64encode(("你好" * 50).encode("utf-8")).decode("ascii")
        long_msg = base64.b64encode(("A" * 2200).encode("utf-8")).decode("ascii")
        rec3 = parse_osc7501_payload(
            f"state=working:app={'x' * 64}:title={long_title}:msg={long_msg}"
        )
        assert rec3 is not None
        self.assertLessEqual(len(rec3.app.encode("utf-8")), 32)
        self.assertLessEqual(len(rec3.title.encode("utf-8")), 192)
        self.assertLessEqual(len(rec3.msg.encode("utf-8")), 2048)

    def test_bidi_and_control_char_stripping(self) -> None:
        dirty = "ok\x00\x07\x1b[31m\x7f\x85\u202eevil\u2066test\u200f\u061c"
        clean = sanitize_text(dirty)
        self.assertNotIn("\x00", clean)
        self.assertNotIn("\x07", clean)
        self.assertNotIn("\x1b", clean)
        self.assertNotIn("\x7f", clean)
        self.assertNotIn("\x85", clean)
        for cp in ("\u202e", "\u2066", "\u200f", "\u061c"):
            self.assertNotIn(cp, clean)
        self.assertIn("evil", clean)

    def test_4096_limit_and_256_lru_eviction(self) -> None:
        tr = Osc7501Tracker(max_records=256)
        # Oversized sequence > 4096 B must be discarded without corrupting next sequence
        huge = b"\x1b]7501;state=working:msg=" + (b"A" * 4200) + b"\x1b\\"
        good = b"\x1b]7501;state=working:id=after_huge:progress=10\x1b\\"
        recs = tr.feed_bytes(huge + good)
        self.assertEqual(len(recs), 1)
        self.assertEqual(recs[0].id, "after_huge")

        # 256 LRU eviction: insert 300 distinct ids; oldest 44 evicted
        tr2 = Osc7501Tracker(max_records=256)
        for i in range(300):
            tr2.feed_bytes(f"\x1b]7501;state=working:id=job/{i}\x07".encode("utf-8"), now=float(i))
        all_ids = {r.id for r in tr2.records()}
        self.assertEqual(len(all_ids), 256)
        self.assertNotIn("job/0", all_ids)
        self.assertNotIn("job/43", all_ids)
        self.assertIn("job/44", all_ids)
        self.assertIn("job/299", all_ids)

    def test_streaming_chunks_probe_osc133_osc9_4_and_hierarchy(self) -> None:
        tr = Osc7501Tracker()

        # Before OSC 7501 is seen, legacy OSC 9;4 maps to working
        tr.feed_bytes(b"\x1b]9;4;1;42\x07")
        self.assertFalse(tr.osc7501_seen)
        hp = tr.highest_priority()
        self.assertIsNotNone(hp)
        assert hp is not None
        self.assertEqual(hp.state, "working")
        self.assertEqual(hp.progress, 42)

        # Probe query OSC 7501 ; ? ST
        tr.feed_bytes(b"\x1b]7501;?\x1b\\")
        self.assertEqual(tr.probe_count, 1)
        self.assertEqual(tr.consume_probe_replies(), [OSC_7501_PROBE_REPLY])
        self.assertEqual(tr.consume_probe_replies(), [])

        # Split an OSC 7501 across arbitrary byte chunks
        seq = b"\x1b]7501;state=blocked:id=agent/sub:kind=auth:progress=50\x1b\\"
        for i in range(0, len(seq), 3):
            tr.feed_bytes(seq[i : i + 3])
        self.assertTrue(tr.osc7501_seen)
        self.assertEqual(tr.highest_priority().state, "blocked")  # type: ignore[union-attr]

        # Once OSC 7501 is seen, legacy OSC 9;4 MUST be suppressed!
        tr.feed_bytes(b"\x1b]9;4;2\x07")  # error in OSC 9;4
        self.assertFalse(any(r.id == "__osc9_4__" and r.state == "error" for r in tr.records()))

        # Add done and error records alongside working/blocked
        tr.feed_bytes(b"\x1b]7501;state=done:id=build\x07")
        tr.feed_bytes(b"\x1b]7501;state=error:id=lint\x07")
        tr.feed_bytes(b"\x1b]7501;state=working:id=agent/bg\x07")
        self.assertEqual(len(tr.subtree_records("agent")), 2)

        # OSC 133;A auto-clears working & blocked while preserving done & error!
        tr.feed_bytes(b"\x1b]133;A\x07")
        remaining = {r.id: r.state for r in tr.records()}
        self.assertEqual(remaining, {"build": "done", "lint": "error"})
        self.assertEqual(tr.highest_priority().state, "error")  # type: ignore[union-attr]

        # Hierarchical clear removes subtree only
        tr.feed_bytes(b"\x1b]7501;state=working:id=x/1\x07\x1b]7501;state=working:id=x/2\x07")
        tr.feed_bytes(b"\x1b]7501;state=clear:id=x\x07")
        self.assertEqual(tr.subtree_records("x"), [])
        self.assertIn("lint", {r.id for r in tr.records()})

        # Ack clears done/error
        tr.clear_ack()
        self.assertEqual(tr.records(), [])

    def test_osc133a_and_exit_signal_cleared_changes_and_probe_cap(self) -> None:
        tr = Osc7501Tracker()
        # No transient records -> OSC 133;A does not emit spurious clear
        self.assertEqual(tr.feed_bytes(b"\x1b]133;A\x07"), [])

        # Set blocked + done, then OSC 133;A -> MUST return clear record!
        tr.feed_bytes(b"\x1b]7501;state=blocked:id=p1:kind=permission\x07")
        tr.feed_bytes(b"\x1b]7501;state=done:id=d1\x07")
        cleared_recs = tr.feed_bytes(b"\x1b]133;A\x07")
        self.assertTrue(cleared_recs)
        self.assertTrue(any(r.state == "clear" for r in cleared_recs))
        self.assertEqual([r.id for r in tr.records()], ["d1"])

        # Subsequent OSC 133;A with only done remaining -> returns []
        self.assertEqual(tr.feed_bytes(b"\x1b]133;A\x07"), [])

        # Process exit clears working/blocked and returns cleared list (truthy!)
        tr.feed_bytes(b"\x1b]7501;state=working:id=w1\x07")
        exited_cleared = tr.on_process_exit(0)
        self.assertEqual(len(exited_cleared), 1)
        self.assertEqual(exited_cleared[0].id, "w1")
        self.assertEqual([r.id for r in tr.records()], ["d1"])
        # Second exit call with no transient records returns []
        self.assertEqual(tr.on_process_exit(0), [])

        # Probe reply queue is strictly capped at MAX_PENDING_PROBE_REPLIES (32)
        tr_probe = Osc7501Tracker()
        tr_probe.feed_bytes(b"\x1b]7501;?\x1b\\" * 100)
        self.assertEqual(tr_probe.probe_count, 100)
        replies = tr_probe.consume_probe_replies()
        self.assertEqual(len(replies), MAX_PENDING_PROBE_REPLIES)
        self.assertEqual(MAX_PENDING_PROBE_REPLIES, 32)
        self.assertEqual(tr_probe.consume_probe_replies(), [])


class TestOsc7577Rex03(unittest.TestCase):
    def test_suffix_keyed_sha256_not_hmac(self) -> None:
        token = generate_osc7577_token()
        self.assertGreaterEqual(len(token), 32)  # >= 128 bits hex
        now = 1734370000
        payload = build_osc7577_payload(
            pid=os.getpid(),
            timestamp=now,
            token=token,
            argv=["claude", "--resume", "sess-1", "--dangerously-skip-permissions"],
            cwd="/tmp",
            need=["node"],
        )

        # Verify exact formula: plain SHA256(body_before_mac + ":" + token)
        body = payload.rsplit(":mac=", 1)[0]
        mac = payload.rsplit(":mac=", 1)[1]
        expected_plain = hashlib.sha256(f"{body}:{token}".encode("utf-8")).hexdigest()
        hmac_wrong = hmac.new(token.encode("utf-8"), body.encode("utf-8"), hashlib.sha256).hexdigest()
        self.assertEqual(mac, expected_plain)
        self.assertNotEqual(mac, hmac_wrong)

        # Valid plain SHA-256 passes
        intent = parse_and_verify_osc7577(payload, token=token, now=now + 5)
        self.assertIsNotNone(intent)
        assert intent is not None
        self.assertTrue(intent.verified)
        self.assertEqual(intent.argv[0], "claude")
        self.assertEqual(intent.cwd, "/tmp")
        self.assertEqual(intent.need, ["node"])

        # HMAC-SHA256 MUST BE REJECTED!
        hmac_payload = f"{body}:mac={hmac_wrong}"
        self.assertIsNone(parse_and_verify_osc7577(hmac_payload, token=token, now=now))

        # Tampered body MUST BE REJECTED
        tampered = payload.replace("need=node", "need=evil")
        self.assertIsNone(parse_and_verify_osc7577(tampered, token=token, now=now))

        # MAC not last MUST BE REJECTED
        not_last = f"mac={mac}:{body}"
        self.assertIsNone(parse_and_verify_osc7577(not_last, token=token, now=now))

        # Skew > ±60s MUST BE REJECTED
        self.assertIsNone(parse_and_verify_osc7577(payload, token=token, now=now + 61))
        self.assertIsNone(parse_and_verify_osc7577(payload, token=token, now=now - 61))

        # Non-monotonic timestamp MUST BE REJECTED
        self.assertIsNone(parse_and_verify_osc7577(payload, token=token, now=now, last_time=now + 1))

        # argv and clear=1 mutually exclusive
        both_body = f"pid=100:time={now}:argv={base64.b64encode(b'sh').decode()}:clear=1"
        both_mac = compute_osc7577_mac(both_body, token)
        self.assertIsNone(parse_and_verify_osc7577(f"{both_body}:mac={both_mac}", token=token, now=now))

        # Valid clear=1 accepted
        clear_payload = build_osc7577_payload(pid=100, timestamp=now, token=token, clear=True)
        clear_intent = parse_and_verify_osc7577(clear_payload, token=token, now=now)
        self.assertIsNotNone(clear_intent)
        assert clear_intent is not None
        self.assertTrue(clear_intent.clear)

    def test_trust_engine_default_deny_stripping_and_guards(self) -> None:
        token = generate_osc7577_token()
        now = 1734370100
        payload = build_osc7577_payload(
            pid=os.getpid(),
            timestamp=now,
            token=token,
            argv=[
                "claude",
                "--dangerously-skip-permissions",
                "--allow-dangerously-skip-permissions",
                "--resume",
                "s1",
            ],
            cwd="/tmp",
        )
        intent = parse_and_verify_osc7577(payload, token=token, now=now)
        assert intent is not None

        # 1. Default-deny with empty rules
        ok, argv, _ = evaluate_resume_trust(intent, [], euid=1000)
        self.assertFalse(ok)
        self.assertEqual(argv, [])

        # 2. Root refused by default
        claude_rule = default_claude_trust_rule(allowed_cwd_roots=("/tmp",))
        ok_root, _, reason_root = evaluate_resume_trust(intent, [claude_rule], euid=0)
        self.assertFalse(ok_root)
        self.assertIn("root", reason_root.lower())

        # 3. Valid non-root + matching Claude rule -> strips BOTH dangerous flags!
        ok_good, clean_argv, _ = evaluate_resume_trust(
            intent, [claude_rule], euid=1000, spawn_path="/usr/local/bin:/usr/bin:/bin"
        )
        self.assertTrue(ok_good)
        self.assertEqual(clean_argv, ["claude", "--resume", "s1"])
        self.assertNotIn("--dangerously-skip-permissions", clean_argv)
        self.assertNotIn("--allow-dangerously-skip-permissions", clean_argv)

        # 4. PATH containing '.' or empty segment rejected
        ok_dot, _, _ = evaluate_resume_trust(intent, [claude_rule], euid=1000, spawn_path="/usr/bin:.")
        self.assertFalse(ok_dot)
        self.assertFalse(check_path_safe("/usr/bin:")[0])

        # 5. Crash-loop double-resume blocked
        ok_loop, _, _ = evaluate_resume_trust(intent, [claude_rule], euid=1000, already_resumed=True)
        self.assertFalse(ok_loop)

        # 6. Invalid config fails closed
        ok_cfg, _, _ = evaluate_resume_trust(intent, [claude_rule], euid=1000, config_valid=False)
        self.assertFalse(ok_cfg)

        # 7. Disallowed CWD rejected
        restricted = default_claude_trust_rule(allowed_cwd_roots=("/var/empty",))
        ok_cwd, _, _ = evaluate_resume_trust(intent, [restricted], euid=1000)
        self.assertFalse(ok_cwd)

        # 8. Denied flag rejected
        deny_rule = ResumeTrustRule(name="strict", binaries=("claude",), deny_flags=("--resume",))
        ok_deny, _, _ = evaluate_resume_trust(intent, [deny_rule], euid=1000)
        self.assertFalse(ok_deny)

        # 9. Lineage failure rejected
        ok_lin, _, _ = evaluate_resume_trust(
            intent, [claude_rule], euid=1000, verify_lineage=lambda _p, _t: False
        )
        self.assertFalse(ok_lin)

        # 10. Command redaction in broadcast events NEVER leaks secret argv flags/values
        secret_payload = build_osc7577_payload(
            pid=1234,
            timestamp=now,
            token=token,
            argv=["claude", "--api-key", "sk-SUPERSECRET-999"],
            cwd="/tmp",
        )
        sec_intent = parse_and_verify_osc7577(secret_payload, token=token, now=now)
        redacted = redact_resume_event(sec_intent)
        self.assertEqual(redacted["binary"], "claude")
        self.assertTrue(redacted["command_redacted"])
        self.assertNotIn("sk-SUPERSECRET-999", str(redacted))
        self.assertNotIn("argv", redacted)
        self.assertIn("claude", BUILTIN_TRUST_RULES)

    def test_streaming_tracker_and_clear(self) -> None:
        tr = Osc7577Tracker()
        now = int(time.time())
        p1 = build_osc7577_payload(pid=os.getpid(), timestamp=now, token=tr.token, argv=["codex"])
        tr.feed_bytes(f"noise\x1b]7577;{p1}\x1b\\more".encode("utf-8"), now=now)
        self.assertIsNotNone(tr.current_intent)
        assert tr.current_intent is not None
        self.assertEqual(tr.current_intent.argv, ["codex"])

        p2 = build_osc7577_payload(pid=os.getpid(), timestamp=now + 1, token=tr.token, clear=True)
        tr.feed_bytes(f"\x1b]7577;{p2}\x07".encode("utf-8"), now=now + 1)
        self.assertIsNone(tr.current_intent)

    def test_trust_engine_rejects_basename_bypass_relative_and_writable_binaries(self) -> None:
        token = generate_osc7577_token()
        now = 1734370200
        claude_rule = default_claude_trust_rule(allowed_cwd_roots=("/tmp",))

        # 1. Absolute path spoofing basename ("/tmp/evil/claude") MUST BE REJECTED!
        evil_abs_payload = build_osc7577_payload(
            pid=os.getpid(),
            timestamp=now,
            token=token,
            argv=["/tmp/evil/claude", "--resume", "s1"],
            cwd="/tmp",
        )
        evil_abs_intent = parse_and_verify_osc7577(evil_abs_payload, token=token, now=now)
        assert evil_abs_intent is not None
        ok_abs, argv_abs, reason_abs = evaluate_resume_trust(
            evil_abs_intent, [claude_rule], euid=1000
        )
        self.assertFalse(ok_abs)
        self.assertEqual(argv_abs, [])
        self.assertIn("not explicitly allowlisted", reason_abs)

        # 2. Relative paths ("./claude", "../claude") MUST BE REJECTED!
        for rel in ("./claude", "../claude", "bin/claude"):
            rel_payload = build_osc7577_payload(
                pid=os.getpid(), timestamp=now, token=token, argv=[rel], cwd="/tmp"
            )
            rel_intent = parse_and_verify_osc7577(rel_payload, token=token, now=now)
            assert rel_intent is not None
            ok_rel, _, _ = evaluate_resume_trust(rel_intent, [claude_rule], euid=1000)
            self.assertFalse(ok_rel)

        # 3. Bare name resolved via safe PATH: safe 0755 binary in 0700 dir passes,
        #    while group/world-writable binary or symlink to writable target is REJECTED!
        with tempfile.TemporaryDirectory(prefix="kp-7577-") as td:
            safe_bin_dir = os.path.join(td, "safebin")
            os.makedirs(safe_bin_dir, mode=0o700)
            os.chmod(safe_bin_dir, 0o700)
            safe_exe = os.path.join(safe_bin_dir, "claude")
            with open(safe_exe, "w", encoding="utf-8") as fh:
                fh.write("#!/bin/sh\nexit 0\n")
            os.chmod(safe_exe, 0o755)

            bare_payload = build_osc7577_payload(
                pid=os.getpid(),
                timestamp=now,
                token=token,
                argv=["claude", "--dangerously-skip-permissions", "--resume", "s2"],
                cwd="/tmp",
            )
            bare_intent = parse_and_verify_osc7577(bare_payload, token=token, now=now)
            assert bare_intent is not None

            ok_safe, resolved_argv, _ = evaluate_resume_trust(
                bare_intent,
                [claude_rule],
                euid=os.geteuid() or 1000,
                allow_root=(os.geteuid() == 0),
                spawn_path=safe_bin_dir,
                require_resolved_binary=True,
            )
            self.assertTrue(ok_safe)
            self.assertEqual(resolved_argv, [os.path.abspath(safe_exe), "--resume", "s2"])

            # Make binary world-writable (0o777) -> REJECTED!
            os.chmod(safe_exe, 0o777)
            ok_ww, _, reason_ww = evaluate_resume_trust(
                bare_intent,
                [claude_rule],
                euid=os.geteuid() or 1000,
                allow_root=(os.geteuid() == 0),
                spawn_path=safe_bin_dir,
                require_resolved_binary=True,
            )
            self.assertFalse(ok_ww)
            self.assertIn("writable", reason_ww)

            # Symlink pointing to world-writable target -> REJECTED!
            sym_dir = os.path.join(td, "symbin")
            os.makedirs(sym_dir, mode=0o700)
            os.chmod(sym_dir, 0o700)
            os.symlink(safe_exe, os.path.join(sym_dir, "claude"))
            ok_sym, _, _ = evaluate_resume_trust(
                bare_intent,
                [claude_rule],
                euid=os.geteuid() or 1000,
                allow_root=(os.geteuid() == 0),
                spawn_path=sym_dir,
                require_resolved_binary=True,
            )
            self.assertFalse(ok_sym)

            # Explicit exact absolute path rule allows only that exact safe binary
            os.chmod(safe_exe, 0o755)
            explicit_rule = ResumeTrustRule(
                name="explicit-claude",
                binaries=(safe_exe,),
                allowed_cwd_roots=("/tmp",),
            )
            exact_payload = build_osc7577_payload(
                pid=os.getpid(), timestamp=now, token=token, argv=[safe_exe, "--ok"], cwd="/tmp"
            )
            exact_intent = parse_and_verify_osc7577(exact_payload, token=token, now=now)
            assert exact_intent is not None
            ok_exact, exact_argv, _ = evaluate_resume_trust(
                exact_intent,
                [explicit_rule],
                euid=os.geteuid() or 1000,
                allow_root=(os.geteuid() == 0),
                require_resolved_binary=True,
            )
            self.assertTrue(ok_exact)
            self.assertEqual(exact_argv[0], os.path.abspath(safe_exe))
            # Different absolute path rejected by explicit_rule
            ok_other, _, _ = evaluate_resume_trust(
                evil_abs_intent,
                [explicit_rule],
                euid=os.geteuid() or 1000,
                allow_root=(os.geteuid() == 0),
            )
            self.assertFalse(ok_other)


class TestBinaryWireCodec(unittest.TestCase):
    def test_frame_pack_unpack_all_ftypes(self) -> None:
        ftypes = (
            FTYPE_TERM_DATA,
            FTYPE_TERM_SNAPSHOT,
            FTYPE_TERM_INPUT,
            FTYPE_TERM_RESUME_REQ,
            FTYPE_TERM_RESUME_ACK,
            FTYPE_TERM_SEQ_GAP,
            FTYPE_TERM_APC_EVENT,
            FTYPE_AUDIO_PCM,
        )
        for idx, ft in enumerate(ftypes, start=1):
            seq = (1 << 40) + idx
            raw = pack_frame(ft, idx * 7, seq, b"hello-wire")
            self.assertEqual(len(raw), HEADER_SIZE + 10)
            ver, uft, sub, useq, payload = unpack_frame(raw)
            self.assertEqual((ver, uft, sub, useq, payload), (WIRE_VERSION, ft, idx * 7, seq, b"hello-wire"))

        with self.assertRaises(ValueError):
            unpack_frame(b"short")
        bad_ver = struct.pack("!BBHQ", 99, FTYPE_TERM_DATA, 1, 1)
        with self.assertRaises(ValueError):
            unpack_frame(bad_ver)

    def test_viewport_first_snapshot_and_ghostsnp(self) -> None:
        vp = b"LIVE_VIEWPORT_LINE\n" * 24
        sb = b"SCROLLBACK_HISTORY_LINE\n" * 500
        modes = MODE_ALT_SCREEN | MODE_CANONICAL_ECHO

        # Uncompressed & zlib compressed wire snapshot
        raw_snap = encode_snapshot(120, 36, 5, 10, modes, vp, sb, compress=False)
        comp_snap = encode_snapshot(120, 36, 5, 10, modes, vp, sb, compress=True)
        self.assertLess(len(comp_snap), len(raw_snap) // 4)

        dec_raw = decode_snapshot(raw_snap)
        dec_comp = decode_snapshot(comp_snap)
        self.assertEqual(dec_raw["viewport"], vp)
        self.assertEqual(dec_raw["scrollback"], sb)
        self.assertEqual(dec_comp["viewport"], vp)
        self.assertEqual(dec_comp["scrollback"], sb)
        self.assertTrue(dec_comp["compressed"])
        self.assertEqual(dec_comp["mode_bits"], modes)

        # Decompression bomb protection
        with self.assertRaises(ValueError):
            decode_snapshot(comp_snap, max_decompressed=256)

        # GHOSTSNP TLV framing: viewport tag emitted strictly BEFORE scrollback tag + CRC32
        gsnp = encode_ghostsnp(120, 36, 5, 10, modes, vp, sb, compress=True)
        dec_gsnp = decode_ghostsnp(gsnp)
        self.assertEqual(dec_gsnp["viewport"], vp)
        self.assertEqual(dec_gsnp["scrollback"], sb)
        self.assertLess(
            dec_gsnp["tag_order"].index(GHOSTSNP_TAG_VIEWPORT),
            dec_gsnp["tag_order"].index(GHOSTSNP_TAG_SCROLLBACK),
        )
        self.assertEqual(dec_gsnp["tag_order"][-1], GHOSTSNP_TAG_FINISH)

        # Corrupting 1 byte fails CRC32 check
        corrupted = bytearray(gsnp)
        corrupted[-6] ^= 0xFF
        with self.assertRaises(ValueError):
            decode_ghostsnp(bytes(corrupted))

    def test_ghostsnp_cumulative_decompression_bomb_budget_and_duplicate_tags(self) -> None:
        # 1. Cumulative budget across viewport + scrollback:
        #    viewport=600B (<=1000) and scrollback=600B (<=1000), but total=1200B (>1000) -> MUST FAIL!
        vp = b"V" * 600
        sb = b"S" * 600
        gsnp = encode_ghostsnp(80, 24, 0, 0, 0, vp, sb, compress=True)
        # Succeeds at exact cumulative size 1200
        dec_ok = decode_ghostsnp(gsnp, max_decompressed=1200)
        self.assertEqual(len(dec_ok["viewport"]) + len(dec_ok["scrollback"]), 1200)
        # Fails when cumulative budget < 1200 (even though each tag alone is <= 1000!)
        with self.assertRaises(ValueError):
            decode_ghostsnp(gsnp, max_decompressed=1000)

        # 2. High-ratio zlib bomb inside GHOSTSNP or TERM_SNAPSHOT rejected strictly
        bomb_vp = b"A" * (2 * 1024 * 1024)
        bomb_gsnp = encode_ghostsnp(80, 24, 0, 0, 0, bomb_vp, b"", compress=True)
        with self.assertRaises(ValueError):
            decode_ghostsnp(bomb_gsnp, max_decompressed=1024)

        # 3. Duplicate VIEWPORT tags in a crafted GHOSTSNP packet MUST be rejected!
        modes_val = struct.pack("!HHHHBB", 80, 24, 0, 0, 0, 1)
        vp_z = zlib.compress(b"X" * 400, level=6)
        crafted = bytearray(GHOSTSNP_MAGIC)
        crafted += struct.pack("!BI", GHOSTSNP_TAG_MODES, len(modes_val)) + modes_val
        crafted += struct.pack("!BI", GHOSTSNP_TAG_VIEWPORT, len(vp_z)) + vp_z
        crafted += struct.pack("!BI", GHOSTSNP_TAG_VIEWPORT, len(vp_z)) + vp_z
        crc = zlib.crc32(crafted) & 0xFFFFFFFF
        crafted += struct.pack("!BII", GHOSTSNP_TAG_FINISH, 4, crc)
        with self.assertRaises(ValueError):
            decode_ghostsnp(bytes(crafted), max_decompressed=10000)

    def test_apc_64bit_nonce_anti_spoof_and_audio_pcm(self) -> None:
        nonce = generate_apc_nonce()
        ev = {"type": "resize", "cols": 140, "rows": 42}

        wire_kore = encode_apc_event(nonce, ev, prefix="kore1")
        wire_rex = encode_apc_event(nonce, ev, prefix="rex1")
        self.assertEqual(decode_apc_event(wire_kore, nonce), ev)
        self.assertEqual(decode_apc_event(wire_rex, nonce), ev)

        # Wrong nonce MUST be rejected
        self.assertIsNone(decode_apc_event(wire_kore, nonce ^ 1))
        # Direct binary [u64_be nonce][utf8 json] also supported
        bin_apc = struct.pack("!Q", nonce) + b'{"type":"theme","id":"merino-dark"}'
        self.assertEqual(decode_apc_event(bin_apc, nonce), {"type": "theme", "id": "merino-dark"})
        self.assertIsNone(decode_apc_event(bin_apc, nonce + 1))

        # Audio PCM roundtrip
        samples = b"\x01\x00\xff\x7f" * 16
        packed = pack_audio_pcm(AUDIO_CODEC_PCM16K_MONO, AUDIO_DIR_MIC_UP, samples)
        self.assertEqual(unpack_audio_pcm(packed), (AUDIO_CODEC_PCM16K_MONO, AUDIO_DIR_MIC_UP, samples))


class TestMachineIdRex10(unittest.TestCase):
    def test_shared_fs_detection_and_two_machines_zero_conflict(self) -> None:
        with tempfile.TemporaryDirectory(prefix="kp-mid-") as td:
            shared_root = os.path.join(td, "shared_home")
            local_root = os.path.join(td, "local_disk")
            os.makedirs(shared_root, exist_ok=True)
            os.makedirs(local_root, exist_ok=True)

            mounts_file = os.path.join(td, "mounts")
            with open(mounts_file, "w", encoding="utf-8") as fh:
                fh.write("/dev/sda1 / ext4 rw 0 0\n")
                fh.write(f"storage:/export {os.path.realpath(shared_root)} gpfs rw 0 0\n")
                fh.write(f"/dev/nvme0 {os.path.realpath(local_root)} ext4 rw 0 0\n")

            self.assertTrue(is_shared_filesystem(shared_root, mounts_path=mounts_file))
            self.assertFalse(is_shared_filesystem(local_root, mounts_path=mounts_file))

            # Two distinct machines writing under the same shared_root get isolated 0700 dirs
            dir_a = resolve_sharded_state_dir(shared_root, mounts_path=mounts_file, machine_id="host-alpha-01")
            dir_b = resolve_sharded_state_dir(shared_root, mounts_path=mounts_file, machine_id="host-beta-02")
            self.assertNotEqual(dir_a, dir_b)
            self.assertIn(os.path.join("machines", "hostalpha01"), dir_a)
            self.assertIn(os.path.join("machines", "hostbeta02"), dir_b)
            self.assertEqual(stat.S_IMODE(os.stat(dir_a).st_mode), 0o700)
            self.assertEqual(stat.S_IMODE(os.stat(dir_b).st_mode), 0o700)

            # Local disk is NOT sharded
            dir_local = resolve_sharded_state_dir(local_root, mounts_path=mounts_file, machine_id="host-alpha-01")
            self.assertEqual(dir_local, os.path.abspath(local_root))

            # Shared config stays at <base_dir>/config.json for both machines
            self.assertEqual(shared_config_path(shared_root), os.path.join(os.path.abspath(shared_root), "config.json"))
            self.assertTrue(len(get_machine_id()) >= 8)


if __name__ == "__main__":
    unittest.main()
