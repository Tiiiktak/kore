"""Exhaustive stdlib unit & isolated integration tests for Kore Phase 1:
- Unified `agent_integration.py` (8 harnesses + shared fallback, foreign-file guard,
  --force, --project, --dry-run, --session-naming preservation, SessionStart zero-noise,
  shared-process pane_known=False guard, signed OSC 7577 MAC relay, activity hooks)
- Convergent `build_kore_terminal_env()` & `render_shell_init()` for native-pty & tmux
- Upgraded OSC 7501 probe reply & OSC 7577 trust rules / TTY relay
- `kore-agent.py` delegation & `python3 -I` isolated import verification

100% Python stdlib (`unittest.TestCase`).
"""

from __future__ import annotations

import importlib.util
import io
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from typing import Any
from unittest import mock

ROOT = Path(__file__).resolve().parent.parent
SRC_DIR = ROOT / "src"
if str(SRC_DIR) not in sys.path:
    sys.path.insert(0, str(SRC_DIR))

from kore import __version__ as KORE_VERSION
from kore import agent_integration as ai
from kore.backends.base import (
    MAX_KORE_HOSTS_BYTES,
    SessionSpec,
    build_kore_terminal_env,
    render_shell_init,
    resolve_kore_bin_dir,
)
from kore.backends.tmux import TmuxBackend, build_tmux_new_session_cmd
from kore.protocols.osc7501 import OSC_7501_PROBE_REPLY, Osc7501Tracker
from kore.protocols.osc7577 import (
    BUILTIN_TRUST_RULES,
    generate_osc7577_token,
    is_valid_osc7577_token,
    parse_and_verify_osc7577,
    relay_osc7577_to_tty,
)


def _make_fake_proc(
    proc_root: Path,
    pid: int,
    ppid: int,
    comm: str,
    argv: list[str],
    *,
    start_ticks: int = 98765,
) -> None:
    pdir = proc_root / str(pid)
    pdir.mkdir(parents=True, exist_ok=True)
    fields = ["S", str(ppid)] + ["0"] * 17 + [str(start_ticks), "0"]
    (pdir / "stat").write_text(f"{pid} ({comm}) {' '.join(fields)}\n", encoding="utf-8")
    (pdir / "cmdline").write_bytes(b"\x00".join(a.encode("utf-8") for a in argv) + b"\x00")


def _load_script_module(name: str, rel_path: str) -> Any:
    path = SRC_DIR / "kore" / rel_path
    spec = importlib.util.spec_from_file_location(name, str(path))
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class TestIsolatedImportAndProtocols(unittest.TestCase):
    def test_agent_integration_importable_under_python_isolated_mode(self) -> None:
        code = (
            f"import sys; sys.path.insert(0, {str(SRC_DIR)!r}); "
            "import kore.agent_integration as ai; "
            "assert 'kore.workbench.server' not in sys.modules; "
            "print(len(ai.KNOWN_AGENTS), ai.render_skill_stub().splitlines()[1])"
        )
        r = subprocess.run(
            [sys.executable, "-I", "-c", code],
            capture_output=True,
            text=True,
            timeout=10,
            check=True,
        )
        self.assertIn("8 name: kore", r.stdout)

    def test_osc7501_rex_compatible_probe_reply(self) -> None:
        expected = b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\"
        self.assertEqual(OSC_7501_PROBE_REPLY, expected)
        tr = Osc7501Tracker()
        tr.feed_bytes(b"\x1b]7501;?\x1b\\")
        self.assertEqual(tr.consume_probe_replies(), [expected])

    def test_osc7577_builtin_trust_rules_and_relay_mac_verification(self) -> None:
        required_agents = {
            "claude",
            "codex",
            "ducx",
            "agy",
            "gemini",
            "opencode",
            "copilot",
            "crush",
            "pi",
            "vibe",
            "cursor",
        }
        self.assertTrue(required_agents.issubset(set(BUILTIN_TRUST_RULES.keys())))

        tok = generate_osc7577_token()
        self.assertTrue(is_valid_osc7577_token(tok))
        self.assertFalse(is_valid_osc7577_token("short"))
        self.assertFalse(is_valid_osc7577_token("bad!char!" * 4))

        with tempfile.TemporaryDirectory(prefix="kore-tty-") as td:
            tty_file = os.path.join(td, "fake_tty")
            with open(tty_file, "wb"):
                pass
            now_ts = int(time.time())
            ok = relay_osc7577_to_tty(
                12345,
                ["claude", "--resume", "sid-abc", "--model", "opus"],
                tok,
                tty_path=tty_file,
                cwd="/tmp/work",
                timestamp=now_ts,
            )
            self.assertTrue(ok)
            raw = Path(tty_file).read_bytes().decode("utf-8")
            self.assertTrue(raw.startswith("\x1b]7577;"))
            self.assertTrue(raw.endswith("\x1b\\"))
            payload = raw[len("\x1b]7577;") : -len("\x1b\\")]
            intent = parse_and_verify_osc7577(payload, token=tok, now=float(now_ts))
            self.assertIsNotNone(intent)
            assert intent is not None
            self.assertEqual(intent.pid, 12345)
            self.assertEqual(intent.argv, ["claude", "--resume", "sid-abc", "--model", "opus"])
            self.assertEqual(intent.cwd, "/tmp/work")
            # Tampered token fails verification
            self.assertIsNone(parse_and_verify_osc7577(payload, token="0" * 48, now=float(now_ts)))


class TestSkillStubAndGuide(unittest.TestCase):
    def test_skill_stub_format_and_token_budget(self) -> None:
        stub_off = ai.render_skill_stub(session_naming=False)
        stub_on = ai.render_skill_stub(session_naming=True)
        self.assertIn('kore-stub: "2"', stub_off)
        self.assertIn(ai.SKILL_OWNERSHIP_MARKER, stub_off)
        self.assertIn("kore __internal skill --feature-session-naming=false", stub_off)
        self.assertIn("kore __internal skill`", stub_on)
        self.assertNotIn("--feature-session-naming=false", stub_on)

        # Description stays well within the ~38-50 token budget
        desc_line = [ln for ln in stub_off.splitlines() if ln.startswith("description:")][0]
        words = desc_line.split(":", 1)[1].strip().split()
        self.assertLessEqual(len(words), 35)

    def test_skill_guide_sections_and_session_naming_diff(self) -> None:
        guide_on = ai.render_skill_guide(session_naming=True)
        guide_off = ai.render_skill_guide(session_naming=False)
        self.assertIn("without waiting for the user", guide_on)
        self.assertIn("Rename the session only when the user asks", guide_off)
        line_count = len(guide_on.splitlines())
        self.assertGreaterEqual(line_count, 220)
        self.assertLessEqual(line_count, 500)
        for needle in (
            "KORE_BLOCK",
            "kore whoami --json",
            "kore split",
            "kore send-key",
            "kore capture",
            "kore kill --undoable",
            "kore forward open",
            "kore status --cluster --gpu",
            "kore hosts",
            "kore prompt",
            "kore -C CLIENT do",
            "## Safety rules",
        ):
            self.assertIn(needle, guide_on)


class TestMultiAgentSkillSetupStatusRemove(unittest.TestCase):
    def setUp(self) -> None:
        self._td = tempfile.TemporaryDirectory(prefix="kore-home-")
        self.home = Path(self._td.name) / "home"
        self.proj = Path(self._td.name) / "repo"
        self.home.mkdir()
        self.proj.mkdir()
        self.clean_env = {
            "HOME": str(self.home),
            "PATH": "",  # isolate from host-installed agent binaries
            "KORE_RUNTIME_DIR": str(Path(self._td.name) / "rt"),
        }

    def tearDown(self) -> None:
        self._td.cleanup()

    def test_empty_home_fallback_installs_only_shared_agents_skill(self) -> None:
        with mock.patch.dict(os.environ, self.clean_env, clear=True):
            res = ai.skill_setup()
            self.assertTrue(res["ok"])
            self.assertTrue(res["fallback"])
            shared = self.home / ".agents" / "skills" / "kore" / "SKILL.md"
            self.assertTrue(shared.is_file())
            self.assertEqual(shared.read_text(encoding="utf-8"), ai.render_skill_stub(False))
            self.assertFalse((self.home / ".claude" / "settings.json").exists())

            # Remove cleans up shared fallback too
            rem = ai.skill_remove()
            self.assertTrue(rem["ok"])
            self.assertFalse(shared.exists())

    def test_all_8_agents_setup_status_permissions_legacy_cleanup_and_surgical_remove(self) -> None:
        # Create config dirs for all 8 agents
        for rel in (
            ".claude",
            ".codex",
            ".ducx",
            ".gemini/config",
            ".gemini/antigravity-cli",
            ".config/opencode",
            ".cursor",
            ".pi/agent",
        ):
            (self.home / rel).mkdir(parents=True, exist_ok=True)

        # Pre-seed user settings with custom 4-space indentation, foreign keys, user hook, and legacy kore-agent.py hook!
        claude_settings = self.home / ".claude" / "settings.json"
        claude_settings.write_text(
            json.dumps(
                {
                    "theme": "dark",
                    "hooks": {
                        "PreToolUse": [{"hooks": [{"type": "command", "command": "echo keep-me"}]}],
                        "SessionStart": [
                            {"hooks": [{"type": "command", "command": "echo user-start"}]},
                            {
                                "hooks": [
                                    {
                                        "type": "command",
                                        "command": "[ -f /old/kore-agent.py ] && python3 -I /old/kore-agent.py hook SessionStart; exit 0",
                                    }
                                ]
                            },
                        ],
                    },
                },
                indent=4,
            )
            + "\n",
            encoding="utf-8",
        )

        # Pre-seed legacy Kore-owned skill dirs for codex/opencode/pi
        for legacy in (
            self.home / ".codex" / "skills" / "kore" / "SKILL.md",
            self.home / ".config" / "opencode" / "skills" / "kore" / "SKILL.md",
            self.home / ".pi" / "agent" / "skills" / "kore" / "SKILL.md",
        ):
            legacy.parent.mkdir(parents=True, exist_ok=True)
            legacy.write_text(ai.render_skill_stub(False), encoding="utf-8")

        with mock.patch.dict(os.environ, self.clean_env, clear=True):
            # Legacy hook is detected as outdated before setup
            pre_st = ai.skill_status()
            self.assertEqual(pre_st["agents"]["claude"]["hooks"]["status"], "outdated")
            self.assertEqual(pre_st["agents"]["opencode"]["hooks"]["status"], "unsupported")
            self.assertEqual(pre_st["agents"]["pi"]["hooks"]["status"], "unsupported")

            setup_res = ai.skill_setup()
            self.assertTrue(setup_res["ok"])
            self.assertFalse(setup_res["fallback"])
            self.assertEqual(set(setup_res["agents"].keys()), set(ai.KNOWN_AGENTS))

            # Verify Claude settings preserved 4-space indent, foreign keys, user hooks, and purged legacy entry
            raw_claude = claude_settings.read_text(encoding="utf-8")
            self.assertIn('    "theme": "dark"', raw_claude)
            self.assertNotIn("kore-agent.py hook", raw_claude)
            parsed_claude = json.loads(raw_claude)
            self.assertEqual(parsed_claude["theme"], "dark")
            self.assertEqual(len(parsed_claude["hooks"]["PreToolUse"]), 1)
            self.assertEqual(len(parsed_claude["hooks"]["SessionStart"]), 2)  # user-start + kore
            self.assertIn("kore __internal session-start --agent claude", json.dumps(parsed_claude["hooks"]["SessionStart"]))

            # Verify Codex & DUCX hooks.json have mode 0600 and statusMessage
            for ag_dir in (".codex", ".ducx"):
                hp = self.home / ag_dir / "hooks.json"
                self.assertTrue(hp.is_file())
                mode = stat.S_IMODE(os.stat(hp).st_mode)
                self.assertEqual(mode, 0o600, f"{hp} must be 0600")
                hd = json.loads(hp.read_text(encoding="utf-8"))
                self.assertEqual(
                    hd["hooks"]["SessionStart"][0]["hooks"][0]["statusMessage"],
                    "Loading Kore terminal context",
                )

            # Verify Cursor camelCase hooks + Gemini settings + AGY hooks
            cursor_hooks = json.loads((self.home / ".cursor" / "hooks.json").read_text(encoding="utf-8"))
            self.assertIn("sessionStart", cursor_hooks["hooks"])
            self.assertIn("stop", cursor_hooks["hooks"])
            gemini_settings = json.loads((self.home / ".gemini" / "settings.json").read_text(encoding="utf-8"))
            self.assertIn("SessionStart", gemini_settings["hooks"])
            self.assertIn("AfterAgent", gemini_settings["hooks"])
            self.assertTrue((self.home / ".gemini" / "config" / "skills" / "kore" / "SKILL.md").is_file())
            self.assertTrue((self.home / ".gemini" / "antigravity-cli" / "hooks.json").is_file())

            # Legacy skill dirs were cleaned
            self.assertFalse((self.home / ".codex" / "skills" / "kore" / "SKILL.md").exists())
            self.assertFalse((self.home / ".config" / "opencode" / "skills" / "kore" / "SKILL.md").exists())
            self.assertFalse((self.home / ".pi" / "agent" / "skills" / "kore" / "SKILL.md").exists())

            # Post-setup status: every skill current; supported hooks current; opencode/pi unsupported
            st = ai.skill_status()
            for aid in ai.KNOWN_AGENTS:
                self.assertEqual(st["agents"][aid]["skill"]["status"], "current", aid)
                if aid in ("opencode", "pi"):
                    self.assertEqual(st["agents"][aid]["hooks"]["status"], "unsupported")
                else:
                    self.assertEqual(st["agents"][aid]["hooks"]["status"], "current", aid)

            # Surgical removal leaves user settings/hooks intact and removes only Kore items
            rem = ai.skill_remove()
            self.assertTrue(rem["ok"])
            post_claude = json.loads(claude_settings.read_text(encoding="utf-8"))
            self.assertEqual(post_claude["theme"], "dark")
            self.assertEqual(len(post_claude["hooks"]["PreToolUse"]), 1)
            self.assertEqual(len(post_claude["hooks"]["SessionStart"]), 1)
            self.assertEqual(
                post_claude["hooks"]["SessionStart"][0]["hooks"][0]["command"], "echo user-start"
            )
            self.assertNotIn("Stop", post_claude["hooks"])
            self.assertFalse((self.home / ".claude" / "skills" / "kore" / "SKILL.md").exists())
            self.assertFalse((self.home / ".agents" / "skills" / "kore" / "SKILL.md").exists())

    def test_foreign_file_protection_force_dry_run_unreadable_and_project_scope(self) -> None:
        (self.home / ".claude").mkdir(parents=True)
        foreign_skill = self.home / ".claude" / "skills" / "kore" / "SKILL.md"
        foreign_skill.parent.mkdir(parents=True)
        foreign_skill.write_text("# My hand-written kore skill\n", encoding="utf-8")

        # Unreadable JSON file for gemini
        (self.home / ".gemini").mkdir(parents=True)
        (self.home / ".gemini" / "settings.json").write_text("{not valid json", encoding="utf-8")

        with mock.patch.dict(os.environ, self.clean_env, clear=True):
            st = ai.skill_status(agents=["claude", "gemini"])
            self.assertEqual(st["agents"]["claude"]["skill"]["status"], "foreign")
            self.assertEqual(st["agents"]["gemini"]["hooks"]["status"], "unreadable")

            # Without --force: conflict, foreign file untouched
            res_no_force = ai.skill_setup(agents=["claude"])
            self.assertFalse(res_no_force["ok"])
            self.assertEqual(res_no_force["agents"]["claude"]["skill"]["action"], "conflict")
            self.assertEqual(foreign_skill.read_text(encoding="utf-8"), "# My hand-written kore skill\n")

            # skill_remove NEVER deletes foreign files
            ai.skill_remove(agents=["claude"])
            self.assertTrue(foreign_skill.is_file())

            # --dry-run with --force does not mutate disk
            res_dry = ai.skill_setup(agents=["claude"], force=True, dry_run=True)
            self.assertTrue(res_dry["ok"])
            self.assertEqual(foreign_skill.read_text(encoding="utf-8"), "# My hand-written kore skill\n")

            # --force replaces foreign file
            res_force = ai.skill_setup(agents=["claude"], force=True)
            self.assertTrue(res_force["ok"])
            self.assertEqual(foreign_skill.read_text(encoding="utf-8"), ai.render_skill_stub(False))

            # Project scope (--project)
            proj_res = ai.skill_setup(agents=["claude", "codex", "cursor"], project_dir=str(self.proj))
            self.assertTrue(proj_res["ok"])
            self.assertTrue((self.proj / ".claude" / "skills" / "kore" / "SKILL.md").is_file())
            self.assertTrue((self.proj / ".claude" / "settings.local.json").is_file())
            self.assertTrue((self.proj / ".agents" / "skills" / "kore" / "SKILL.md").is_file())
            self.assertEqual(proj_res["agents"]["codex"]["hooks"]["action"], "unsupported")
            self.assertTrue((self.proj / ".cursor" / "hooks.json").is_file())

    def test_session_naming_preservation_and_consensus(self) -> None:
        (self.home / ".claude").mkdir(parents=True)
        (self.home / ".codex").mkdir(parents=True)
        with mock.patch.dict(os.environ, self.clean_env, clear=True):
            # Initial install with session_naming=True on claude
            r1 = ai.skill_setup(agents=["claude"], session_naming=True)
            self.assertTrue(r1["agents"]["claude"]["session_naming"])
            # Re-run with session_naming=None adding codex -> claude keeps True AND codex inherits True consensus!
            r2 = ai.skill_setup(agents=["claude", "codex"], session_naming=None)
            self.assertTrue(r2["agents"]["claude"]["session_naming"])
            self.assertTrue(r2["agents"]["codex"]["session_naming"])
            # Explicit False flips both
            r3 = ai.skill_setup(agents=["claude", "codex"], session_naming=False)
            self.assertFalse(r3["agents"]["claude"]["session_naming"])
            self.assertFalse(r3["agents"]["codex"]["session_naming"])
            self.assertIn(
                "--feature-session-naming=false",
                (self.home / ".claude" / "skills" / "kore" / "SKILL.md").read_text(encoding="utf-8"),
            )


class TestSessionStartAndActivityHooks(unittest.TestCase):
    def setUp(self) -> None:
        self._td = tempfile.TemporaryDirectory(prefix="kore-hook-")
        self.tmp = Path(self._td.name)
        self.rdir = self.tmp / "rt"
        self.proc_root = self.tmp / "proc"
        self.rdir.mkdir()
        self.proc_root.mkdir()

    def tearDown(self) -> None:
        self._td.cleanup()

    def test_zero_noise_outside_kore(self) -> None:
        env = {"HOME": str(self.tmp), "KORE_RUNTIME_DIR": str(self.rdir)}
        rc, out = ai.run_session_start(agent="claude", env=env, proc_root=str(self.proc_root))
        self.assertEqual(rc, 0)
        self.assertEqual(out, "")
        self.assertFalse((self.rdir / "agent-state").exists())

    def test_session_start_context_activity_state_and_osc7577_tty_relay(self) -> None:
        tok = generate_osc7577_token()
        tty_file = self.tmp / "fake_tty"
        tty_file.write_bytes(b"")

        # Fake /proc ancestry: child(900) -> sh(800) -> claude --model opus (700)
        _make_fake_proc(self.proc_root, 700, 1, "claude", ["claude", "--model", "opus"], start_ticks=55555)
        _make_fake_proc(self.proc_root, 800, 700, "sh", ["/bin/sh", "-c", "kore"], start_ticks=55556)
        _make_fake_proc(self.proc_root, 900, 800, "python3", ["python3", "kore"], start_ticks=55557)

        env = {
            "HOME": str(self.tmp),
            "KORE_RUNTIME_DIR": str(self.rdir),
            "KORE_SERVER_URL": "http://10.0.0.1:8198",
            "KORE_NODE": "10.0.0.2",
            "KORE_NODE_LABEL": "gpu-02",
            "KORE_SESSION": "kore-dev",
            "KORE_ENTITY_ID": "session:11223344556677889900",
            "KORE_BLOCK": "block:aabbccddeeff00112233",
            "KORE_BACKEND": "native-pty",
            "OSC7577_TOKEN": tok,
        }
        stdin_json = json.dumps(
            {
                "hook_event_name": "SessionStart",
                "session_id": "015d3962-6f9e-45c3-92bc-c7cef5068215",
                "transcript_path": "/tmp/t.jsonl",
                "cwd": "/work/proj",
            }
        )
        with mock.patch("os.getpid", return_value=900), mock.patch("os.getppid", return_value=800):
            rc, out = ai.run_session_start(
                agent="claude",
                session_naming=True,
                stdin_data=stdin_json,
                env=env,
                proc_root=str(self.proc_root),
                tty_path=str(tty_file),
            )
        self.assertEqual(rc, 0)
        self.assertIn("You're running in a Kore terminal.", out)
        self.assertIn("KORE_SERVER=http://10.0.0.1:8198", out)
        self.assertIn("KORE_NODE=10.0.0.2 (gpu-02)", out)
        self.assertIn("KORE_SESSION=kore-dev", out)
        self.assertIn("KORE_BLOCK=block:aabbccddeeff00112233", out)
        self.assertIn("The kore skill (/kore)", out)
        self.assertIn("kore session rename <short-kebab-label>", out)
        # Never leaks escape sequences into stdout
        self.assertNotIn("\x1b]", out)

        # 1. Local-SSD activity state written
        st_file = self.rdir / "agent-state" / "kore-dev.json"
        self.assertTrue(st_file.is_file())
        st_rec = json.loads(st_file.read_text(encoding="utf-8"))
        self.assertEqual(st_rec["state"], "idle")
        self.assertEqual(st_rec["event"], "SessionStart")
        self.assertEqual(st_rec["provider_session_id"], "015d3962-6f9e-45c3-92bc-c7cef5068215")
        self.assertEqual(st_rec["hook_pid"], 700)
        self.assertEqual(st_rec["hook_pid_start_ticks"], 55555)

        # 2. Signed OSC 7577 relayed to TTY and MAC-verified
        raw_tty = tty_file.read_bytes().decode("utf-8")
        self.assertTrue(raw_tty.startswith("\x1b]7577;"))
        payload = raw_tty[len("\x1b]7577;") : -len("\x1b\\")]
        intent = parse_and_verify_osc7577(payload, token=tok)
        self.assertIsNotNone(intent)
        assert intent is not None
        self.assertEqual(intent.pid, 700)
        self.assertEqual(
            intent.argv,
            ["claude", "--resume", "015d3962-6f9e-45c3-92bc-c7cef5068215", "--model", "opus"],
        )

        # 3. Non-interactive `claude -p` suppresses OSC 7577 relay
        tty_file2 = self.tmp / "fake_tty2"
        tty_file2.write_bytes(b"")
        _make_fake_proc(self.proc_root, 701, 1, "claude", ["claude", "-p", "hello"], start_ticks=55560)
        _make_fake_proc(self.proc_root, 801, 701, "sh", ["/bin/sh", "-c", "kore"], start_ticks=55561)
        _make_fake_proc(self.proc_root, 901, 801, "python3", ["python3", "kore"], start_ticks=55562)
        with mock.patch("os.getpid", return_value=901), mock.patch("os.getppid", return_value=801):
            ai.run_session_start(
                agent="claude",
                stdin_data=stdin_json,
                env=env,
                proc_root=str(self.proc_root),
                tty_path=str(tty_file2),
            )
        self.assertEqual(tty_file2.read_bytes(), b"")

    def test_shared_background_process_detection_and_pane_known_false(self) -> None:
        cases = [
            ("codex", ["codex", "app-server"], "codex app-server"),
            ("python3", ["codex app-server", "-c", "pass"], "codex app-server"),
            ("sh", ["/bin/sh", "-c", "exec codex app-server --stdio"], "codex app-server"),
            ("node", ["node", "/opt/@openai/codex/bin/codex.js", "app-server"], "codex app-server"),
            ("codex (app) 1", ["/opt/bin/codex-linux", "app-server"], "codex app-server"),
            ("claude", ["claude", "bg-spare"], "claude bg-spare"),
            ("sh", ["/bin/sh", "-c", "claude bg-spare --port 0"], "claude bg-spare"),
            ("node", ["node", "cli.js", "--bg-pty-host"], "--bg-pty-host"),
            ("python3", ["python3", "/opt/kore/chat/runtime/worker.py"], "kore/chat/runtime/"),
            ("agy", ["agy", "language-server"], "agy language-server"),
        ]
        struct_proc_dir: Path | None = None
        for idx, (comm, argv, expected_reason) in enumerate(cases, start=1):
            pr = self.tmp / f"proc_{idx}"
            _make_fake_proc(pr, 100, 1, comm, argv)
            _make_fake_proc(pr, 101, 100, "sh", ["/bin/sh"])
            _make_fake_proc(pr, 102, 101, "python3", ["python3"])
            if expected_reason == "kore/chat/runtime/":
                struct_proc_dir = pr
            shared, reason = ai.detect_shared_background_process(pid=102, proc_root=str(pr))
            self.assertTrue(shared, f"should detect {comm!r} {argv!r}")
            self.assertEqual(reason, expected_reason)

            env = {
                "HOME": str(self.tmp),
                "KORE_RUNTIME_DIR": str(self.rdir),
                "KORE_BLOCK": "block:11112222333344445555",
                "KORE_SESSION": "kore-shared",
            }
            with mock.patch("os.getpid", return_value=102), mock.patch("os.getppid", return_value=101):
                rc, out = ai.run_session_start(agent="codex", env=env, proc_root=str(pr))
            self.assertEqual(rc, 0)
            self.assertIn("Kore can't tell which terminal pane you're in.", out)
            self.assertNotIn("KORE_BLOCK=block:11112222333344445555", out)

        # Explicit KORE_STRUCTURED_SESSION=1 allows kore/chat/runtime/ to be pane_known
        assert struct_proc_dir is not None
        shared_bound, _ = ai.detect_shared_background_process(
            pid=102, proc_root=str(struct_proc_dir), env={"KORE_STRUCTURED_SESSION": "1"}
        )
        self.assertFalse(shared_bound)

    def test_shared_background_process_real_proc_subprocess(self) -> None:
        if not os.path.isdir("/proc") or not shutil.which("bash"):
            self.skipTest("requires Linux /proc and bash")
        py_bin = os.path.realpath(sys.executable)
        child_script = (
            f"import sys; sys.path.insert(0, {str(SRC_DIR)!r}); "
            "from kore.agent_integration import run_session_start; "
            "rc, out = run_session_start(agent='codex'); "
            "sys.stdout.write(out); sys.exit(rc)"
        )
        parent_script = (
            "import subprocess, sys; "
            f"r = subprocess.run([{py_bin!r}, '-c', {child_script!r}], "
            "capture_output=True, text=True, timeout=10); "
            "sys.stdout.write(r.stdout); sys.stderr.write(r.stderr); sys.exit(r.returncode)"
        )
        base_env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": str(self.tmp),
            "KORE_RUNTIME_DIR": str(self.rdir),
            "KORE_BLOCK": "block:99887766554433221100",
        }
        expected_warning = (
            "Kore can't tell which terminal pane you're in. This session runs inside a shared "
            "background process that can serve multiple panes, so `KORE_BLOCK` and `kore whoami` "
            "may refer to another pane."
        )
        variants = [
            (
                "argv_split",
                [
                    "bash",
                    "-c",
                    'exec -a codex "$1" -c "$2" app-server',
                    "_",
                    py_bin,
                    parent_script,
                ],
            ),
            (
                "argv0_combined",
                [
                    "bash",
                    "-c",
                    'exec -a "codex app-server" "$1" -c "$2"',
                    "_",
                    py_bin,
                    parent_script,
                ],
            ),
            (
                "sh_c_wrapper",
                [
                    "/bin/sh",
                    "-c",
                    'true codex app-server; "$1" -c "$2"',
                    "_",
                    py_bin,
                    child_script,
                ],
            ),
        ]
        for label, cmd in variants:
            with self.subTest(variant=label):
                r = subprocess.run(
                    cmd,
                    env=base_env,
                    capture_output=True,
                    text=True,
                    timeout=15,
                )
                self.assertEqual(r.returncode, 0, f"{label}: stderr={r.stderr!r}")
                self.assertIn(expected_warning, r.stdout, f"{label}: stdout={r.stdout!r}")
                self.assertNotIn("KORE_BLOCK=block:99887766554433221100", r.stdout)
                self.assertNotIn("You're running in a Kore terminal.", r.stdout)

    def test_activity_hook_lifecycle_variants(self) -> None:
        env = {
            "HOME": str(self.tmp),
            "KORE_RUNTIME_DIR": str(self.rdir),
            "KORE_BACKEND": "native-pty",
            "KORE_SESSION": "kore-act",
            "KORE_ENTITY_ID": "session:abcdef0123456789abcd",
        }
        self.assertEqual(ai.run_activity_hook("UserPromptSubmit", agent="claude", env=env), 0)
        rec = json.loads((self.rdir / "agent-state" / "kore-act.json").read_text(encoding="utf-8"))
        self.assertEqual(rec["state"], "busy")

        # Permission notification -> waiting
        notif = json.dumps({"notification_type": "permission_prompt", "message": "Approve command?"})
        ai.run_activity_hook("Notification", agent="claude", stdin_data=notif, env=env)
        rec = json.loads((self.rdir / "agent-state" / "kore-act.json").read_text(encoding="utf-8"))
        self.assertEqual(rec["state"], "waiting")
        self.assertEqual(rec["detail"], "permission")

        # Stop preserves pending permission
        ai.run_activity_hook("Stop", agent="claude", env=env)
        rec = json.loads((self.rdir / "agent-state" / "kore-act.json").read_text(encoding="utf-8"))
        self.assertEqual(rec["state"], "waiting")

        # Gemini AfterAgent & Cursor stop map to Stop -> idle after UserPromptSubmit
        ai.run_activity_hook("UserPromptSubmit", agent="gemini", env=env)
        ai.run_activity_hook("AfterAgent", agent="gemini", env=env)
        rec = json.loads((self.rdir / "agent-state" / "kore-act.json").read_text(encoding="utf-8"))
        self.assertEqual(rec["state"], "idle")
        self.assertEqual(rec["agent"], "gemini")


class TestConvergentTerminalEnvAndShellInit(unittest.TestCase):
    def test_build_kore_terminal_env_native_pty_and_tmux_and_browser_and_hosts_cap(self) -> None:
        with tempfile.TemporaryDirectory(prefix="kore-env-") as td:
            bin_dir = os.path.join(td, "bin")
            os.makedirs(bin_dir)
            kore_open = os.path.join(bin_dir, "kore-open")
            with open(kore_open, "w", encoding="utf-8") as fh:
                fh.write("#!/bin/sh\nexit 0\n")
            os.chmod(kore_open, 0o755)

            base = {"HOME": td, "PATH": "/usr/bin:/bin", "TMUX": "/tmp/tmux-0/default,1,0", "TMUX_PANE": "%1"}
            long_hosts = ",".join(f"node-{i:03d}.cluster.internal" for i in range(100))

            # 1. native-pty full env: strips TMUX, sets BROWSER=kore-open, caps KORE_HOSTS <= 1 KiB
            env_pty = build_kore_terminal_env(
                session_name="kore-demo",
                block_id="block:0123456789abcdef0123",
                entity_id="session:fedcba9876543210fedc",
                backend="native-pty",
                node_ip="10.1.2.3",
                node_label="gpu-01",
                server_url="http://10.1.2.1:8198",
                wb_token="wb-secret",
                osc7577_token="a" * 48,
                bin_dir=bin_dir,
                ssh_auth_sock="/tmp/vssh.sock",
                hosts_hint=long_hosts,
                provider="claude",
                base_env=base,
                include_base=True,
            )
            self.assertNotIn("TMUX", env_pty)
            self.assertNotIn("TMUX_PANE", env_pty)
            self.assertEqual(env_pty["KORE_BLOCK"], "block:0123456789abcdef0123")
            self.assertEqual(env_pty["KORE_SESSION"], "kore-demo")
            self.assertEqual(env_pty["KORE_SESSION_ID"], "session:fedcba9876543210fedc")
            self.assertEqual(env_pty["KORE_ENTITY_ID"], "session:fedcba9876543210fedc")
            self.assertEqual(env_pty["KORE_NODE"], "10.1.2.3")
            self.assertEqual(env_pty["KORE_NODE_IP"], "10.1.2.3")
            self.assertEqual(env_pty["KORE_NODE_LABEL"], "gpu-01")
            self.assertEqual(env_pty["KORE_SERVER"], "http://10.1.2.1:8198")
            self.assertEqual(env_pty["KORE_SERVER_URL"], "http://10.1.2.1:8198")
            self.assertEqual(env_pty["KORE_WB_TOKEN"], "wb-secret")
            self.assertEqual(env_pty["KORE_BACKEND"], "native-pty")
            self.assertEqual(env_pty["BROWSER"], "kore-open")
            self.assertEqual(env_pty["TERM_PROGRAM"], "kore")
            self.assertEqual(env_pty["TERM_PROGRAM_VERSION"], KORE_VERSION)
            self.assertEqual(env_pty["COLORTERM"], "truecolor")
            self.assertEqual(env_pty["TERM"], "xterm-256color")
            self.assertEqual(env_pty["IS_SANDBOX"], "1")
            self.assertEqual(env_pty["SSH_AUTH_SOCK"], "/tmp/vssh.sock")
            self.assertTrue(env_pty["PATH"].startswith(f"{bin_dir}:"))
            self.assertLessEqual(len(env_pty["KORE_HOSTS"].encode("utf-8")), MAX_KORE_HOSTS_BYTES)
            self.assertTrue(env_pty["KORE_HOSTS"].startswith("node-000.cluster.internal"))

            # 2. KORE_BROWSER=off opt-out & existing BROWSER preservation & missing kore-open
            env_no_browser = build_kore_terminal_env(
                session_name="kore-demo",
                block_id="block:0123456789abcdef0123",
                bin_dir=bin_dir,
                base_env={**base, "KORE_BROWSER": "off"},
            )
            self.assertNotIn("BROWSER", env_no_browser)

            env_existing_browser = build_kore_terminal_env(
                session_name="kore-demo",
                block_id="block:0123456789abcdef0123",
                bin_dir=bin_dir,
                base_env={**base, "BROWSER": "firefox"},
            )
            self.assertEqual(env_existing_browser["BROWSER"], "firefox")

            empty_bin = os.path.join(td, "empty_bin")
            os.makedirs(empty_bin)
            env_missing_open = build_kore_terminal_env(
                session_name="kore-demo",
                block_id="block:0123456789abcdef0123",
                bin_dir=empty_bin,
                base_env={"HOME": td, "PATH": empty_bin},
            )
            self.assertNotIn("BROWSER", env_missing_open)

            # 3. TERM=xterm-kore when BOTH terminfo + SSH guard exist; KORE_TERM overrides
            ti_file = Path(td) / ".terminfo" / "x" / "xterm-kore"
            ti_file.parent.mkdir(parents=True)
            ti_file.write_bytes(b"fake-terminfo")
            ssh_conf = Path(td) / ".ssh" / "config.d" / "50-kore.conf"
            ssh_conf.parent.mkdir(parents=True)
            ssh_conf.write_text("Match host * exec \"test $TERM = xterm-kore\"\n SetEnv TERM=xterm-256color\n", encoding="utf-8")

            env_xk = build_kore_terminal_env(
                session_name="kore-demo",
                block_id="block:0123456789abcdef0123",
                bin_dir=bin_dir,
                base_env=base,
            )
            self.assertEqual(env_xk["TERM"], "xterm-kore")

            env_override = build_kore_terminal_env(
                session_name="kore-demo",
                block_id="block:0123456789abcdef0123",
                bin_dir=bin_dir,
                base_env={**base, "KORE_TERM": "screen-256color"},
            )
            self.assertEqual(env_override["TERM"], "screen-256color")

            # 4. tmux delta env (`include_base=False`)
            env_tmux = build_kore_terminal_env(
                session_name="kore-t1",
                block_id="block:0123456789abcdef0123",
                entity_id="session:fedcba9876543210fedc",
                backend="tmux",
                node_ip="10.1.2.3",
                server_url="http://10.1.2.1:8198",
                wb_token="tok-tmux",
                osc7577_token="b" * 48,
                bin_dir=bin_dir,
                base_env=base,
                include_base=False,
            )
            self.assertEqual(env_tmux["KORE_BACKEND"], "tmux")
            self.assertEqual(env_tmux["KORE_WB_TOKEN"], "tok-tmux")
            self.assertNotIn("HOME", env_tmux)
            self.assertTrue(resolve_kore_bin_dir({"KORE_BIN_DIR": bin_dir}) == bin_dir)

    def test_render_shell_init_all_shells_and_bash_syntax(self) -> None:
        for sh in ("bash", "zsh", "fish", "/bin/bash"):
            out = render_shell_init(sh)
            self.assertIn("133;A", out)
            self.assertIn("133;B", out)
            self.assertIn("133;C", out)
            self.assertIn("133;D", out)
            self.assertIn("7;file://", out)
            self.assertIn("KORE_SHELL_INTEGRATION", out)
            self.assertIn("VSCODE_SHELL_INTEGRATION", out)
        # Re-exported cleanly from agent_integration
        self.assertEqual(ai.render_shell_init("bash"), render_shell_init("bash"))
        with self.assertRaises(ValueError):
            render_shell_init("tcsh")

        # Validate bash snippet passes `bash -n`
        if shutil.which("bash"):
            r = subprocess.run(
                ["bash", "-n"],
                input=render_shell_init("bash"),
                text=True,
                capture_output=True,
                timeout=5,
            )
            self.assertEqual(r.returncode, 0, r.stderr)

    def test_isolated_tmux_env_injection_without_scrollback_leak(self) -> None:
        if not shutil.which("tmux"):
            self.skipTest("tmux not installed")
        with tempfile.TemporaryDirectory(prefix="kore-tmux-iso-") as td:
            sock_name = f"kore-test-{os.getpid()}"
            # Hygiene: dedicated TMUX_TMPDIR + -L socket + explicitly strip TMUX/TMUX_PANE!
            iso_env = {k: v for k, v in os.environ.items() if k not in ("TMUX", "TMUX_PANE")}
            iso_env["TMUX_TMPDIR"] = td

            term_env = build_kore_terminal_env(
                session_name="kore-iso1",
                block_id="block:deadbeef0123456789ab",
                entity_id="session:0123456789abcdef0123",
                backend="tmux",
                node_ip="10.9.8.7",
                node_label="iso-node",
                server_url="http://127.0.0.1:8198",
                wb_token="secret-wb-token-never-echo",
                osc7577_token="c" * 48,
                base_env=iso_env,
                include_base=False,
            )
            raw_cmd = build_tmux_new_session_cmd("kore-iso1", td, term_env, cols=100, rows=30)
            # Scope every `tmux <subcmd>` invocation to our isolated `-L sock_name` server
            # (without touching the value `tmux` in `KORE_BACKEND tmux`).
            import re as _re

            iso_cmd = _re.sub(
                r"\btmux(?=\s+(?:new-session|set-environment|respawn-pane|send-keys)\b)",
                f"tmux -L {sock_name}",
                raw_cmd,
            )

            try:
                r = subprocess.run(
                    ["/bin/sh", "-c", iso_cmd],
                    env=iso_env,
                    capture_output=True,
                    text=True,
                    timeout=15,
                )
                self.assertEqual(r.returncode, 0, r.stderr)
                self.assertIn("OK", r.stdout)

                # Capture initial scrollback: secret tokens MUST NOT be echoed!
                cap = subprocess.run(
                    ["tmux", "-L", sock_name, "capture-pane", "-p", "-t", "kore-iso1"],
                    env=iso_env,
                    capture_output=True,
                    text=True,
                    timeout=10,
                )
                self.assertNotIn("secret-wb-token-never-echo", cap.stdout)
                self.assertNotIn("c" * 48, cap.stdout)

                # Verify env vars (including TERM_PROGRAM=kore & TERM_PROGRAM_VERSION
                # which tmux 3.2+ otherwise overwrites!) exist inside the live tmux pane!
                out_file = os.path.join(td, "pane_env.txt")
                subprocess.run(
                    [
                        "tmux",
                        "-L",
                        sock_name,
                        "send-keys",
                        "-t",
                        "kore-iso1",
                        (
                            f'printf "%s|%s|%s|%s|%s|%s|%s|%s\\n" '
                            f'"$KORE_BLOCK" "$KORE_SESSION" "$KORE_NODE" "$KORE_SERVER_URL" '
                            f'"$KORE_WB_TOKEN" "$OSC7577_TOKEN" "$TERM_PROGRAM" '
                            f'"$TERM_PROGRAM_VERSION" > {out_file}'
                        ),
                        "Enter",
                    ],
                    env=iso_env,
                    timeout=10,
                    check=True,
                )
                dl = time.monotonic() + 5.0
                while (not os.path.isfile(out_file) or os.path.getsize(out_file) == 0) and time.monotonic() < dl:
                    time.sleep(0.05)
                self.assertTrue(os.path.isfile(out_file))
                content = Path(out_file).read_text(encoding="utf-8").strip()
                self.assertEqual(
                    content,
                    f"block:deadbeef0123456789ab|kore-iso1|10.9.8.7|http://127.0.0.1:8198|secret-wb-token-never-echo|{'c' * 48}|kore|{KORE_VERSION}",
                )

                # Also verify the tmux < 3.2 fallback branch (new-session + set-environment + respawn-pane -k)
                # preserves KORE_* AND TERM_PROGRAM=kore / TERM_PROGRAM_VERSION without leaking tokens!
                fb_raw = build_tmux_new_session_cmd("kore-iso-fb", td, term_env, cols=100, rows=30)
                self.assertIn(" || (", fb_raw)
                fb_branch = fb_raw.split(" || (", 1)[1].rsplit(")) && echo OK", 1)[0]
                fb_cmd = _re.sub(
                    r"\btmux(?=\s+(?:new-session|set-environment|respawn-pane|send-keys)\b)",
                    f"tmux -L {sock_name}",
                    fb_branch,
                )
                r_fb = subprocess.run(
                    ["/bin/sh", "-c", fb_cmd],
                    env=iso_env,
                    capture_output=True,
                    text=True,
                    timeout=15,
                )
                self.assertEqual(r_fb.returncode, 0, r_fb.stderr)

                cap_fb = subprocess.run(
                    ["tmux", "-L", sock_name, "capture-pane", "-p", "-t", "kore-iso-fb"],
                    env=iso_env,
                    capture_output=True,
                    text=True,
                    timeout=10,
                )
                self.assertNotIn("secret-wb-token-never-echo", cap_fb.stdout)
                self.assertNotIn("c" * 48, cap_fb.stdout)

                fb_out = os.path.join(td, "pane_env_fb.txt")
                subprocess.run(
                    [
                        "tmux",
                        "-L",
                        sock_name,
                        "send-keys",
                        "-t",
                        "kore-iso-fb",
                        f'printf "%s|%s|%s|%s\\n" "$KORE_BLOCK" "$KORE_WB_TOKEN" "$TERM_PROGRAM" "$TERM_PROGRAM_VERSION" > {fb_out}',
                        "Enter",
                    ],
                    env=iso_env,
                    timeout=10,
                    check=True,
                )
                dl_fb = time.monotonic() + 5.0
                while (not os.path.isfile(fb_out) or os.path.getsize(fb_out) == 0) and time.monotonic() < dl_fb:
                    time.sleep(0.05)
                self.assertTrue(os.path.isfile(fb_out))
                self.assertEqual(
                    Path(fb_out).read_text(encoding="utf-8").strip(),
                    f"block:deadbeef0123456789ab|secret-wb-token-never-echo|kore|{KORE_VERSION}",
                )
            finally:
                subprocess.run(
                    ["tmux", "-L", sock_name, "kill-server"],
                    env=iso_env,
                    capture_output=True,
                    timeout=5,
                )


class TestKoreAgentDelegation(unittest.TestCase):
    def test_kore_agent_install_hooks_and_session_start_delegate_to_agent_integration(self) -> None:
        with tempfile.TemporaryDirectory(prefix="kore-ka-") as td:
            home = Path(td) / "home"
            rdir = Path(td) / "rt"
            (home / ".claude").mkdir(parents=True)
            rdir.mkdir()
            settings_path = home / ".claude" / "settings.json"
            clean_env = {
                "HOME": str(home),
                "PATH": "",
                "KORE_RUNTIME_DIR": str(rdir),
                "KORE_CLAUDE_SETTINGS": str(settings_path),
            }
            with mock.patch.dict(os.environ, clean_env, clear=True):
                agent_mod = _load_script_module("test_ka_del", "kore-agent.py")
                self.assertTrue(agent_mod.install_hooks())
                data = json.loads(settings_path.read_text(encoding="utf-8"))
                self.assertIn("kore __internal session-start --agent claude", json.dumps(data["hooks"]["SessionStart"]))

                # SessionStart inside Kore emits context to stdout
                os.environ["KORE_BLOCK"] = "block:1234567890abcdef1234"
                os.environ["KORE_SESSION"] = "kore-ka1"
                os.environ["KORE_BACKEND"] = "native-pty"
                buf = io.StringIO()
                with mock.patch.object(sys, "stdin", io.StringIO("{}")), mock.patch.object(sys, "stdout", buf):
                    agent_mod._hook_work("SessionStart")
                self.assertIn("You're running in a Kore terminal.", buf.getvalue())


if __name__ == "__main__":
    unittest.main()
