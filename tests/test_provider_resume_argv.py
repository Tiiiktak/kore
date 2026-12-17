"""Unit tests for ProviderDriver.build_resume_argv and resume-argv convergence.

Runs under both pytest and stdlib unittest:
    PYTHONPATH=src python3 -m unittest -v tests/test_provider_resume_argv.py
"""

from __future__ import annotations

import os
import unittest
from unittest import mock

from kore.backends.base import (
    AGENT_PROVIDERS,
    build_provider_command,
    build_provider_shell_cmd,
)
from kore.providers.base import (
    ProviderDriver,
    is_safe_resume_session_id,
    validate_resume_session_id,
)
from kore.providers.drivers import (
    AcpDriver,
    AgyDriver,
    ClaudeDriver,
    CodexDriver,
    ShellDriver,
    get_default_registry,
)


class TestSafeResumeSessionId(unittest.TestCase):
    def test_valid_ids(self) -> None:
        for sid in (
            "sess-123",
            "015d3962-6f9e-45c3-92bc-c7cef5068215",
            "conv_9.1",
            "thread:abc@host/def",
            "A" * 256,
        ):
            with self.subTest(sid=sid):
                self.assertTrue(is_safe_resume_session_id(sid))
                self.assertEqual(validate_resume_session_id(sid), sid)

    def test_empty_means_no_resume(self) -> None:
        self.assertEqual(validate_resume_session_id(""), "")
        self.assertFalse(is_safe_resume_session_id(""))

    def test_rejects_unsafe_ids(self) -> None:
        for sid in (
            "-",
            "-rf",
            "--resume",
            "a b",
            "abc\tdef",
            "abc\nresume",
            "a;rm -rf /",
            "a&&b",
            "a|b",
            "a`id`",
            "$(id)",
            "a'b",
            'a"b',
            "a..b",
            "..",
            "/tmp/../x",
            "a\\b",
            "A" * 257,
            "héllo",
        ):
            with self.subTest(sid=sid):
                self.assertFalse(is_safe_resume_session_id(sid))
                with self.assertRaises(ValueError):
                    validate_resume_session_id(sid)

    def test_rejects_non_string(self) -> None:
        self.assertFalse(is_safe_resume_session_id(123))  # type: ignore[arg-type]
        with self.assertRaises(ValueError):
            validate_resume_session_id(123)  # type: ignore[arg-type]
        self.assertEqual(validate_resume_session_id(None), "")  # type: ignore[arg-type]


class TestClaudeDriverResumeArgv(unittest.TestCase):
    def setUp(self) -> None:
        self.drv = ClaudeDriver()

    def test_default_launch_skips_permissions(self) -> None:
        self.assertEqual(
            self.drv.build_resume_argv(),
            ["claude", "--dangerously-skip-permissions"],
        )

    def test_resume_session_id(self) -> None:
        self.assertEqual(
            self.drv.build_resume_argv(session_id="sess-123"),
            ["claude", "--dangerously-skip-permissions", "--resume", "sess-123"],
        )

    def test_permission_mode_mapping(self) -> None:
        self.assertEqual(
            self.drv.build_resume_argv(permission_mode="auto-accept-edits"),
            ["claude", "--permission-mode", "acceptEdits"],
        )
        self.assertEqual(
            self.drv.build_resume_argv(permission_mode="auto"),
            ["claude", "--permission-mode", "acceptEdits"],
        )
        self.assertEqual(
            self.drv.build_resume_argv(permission_mode="plan"),
            ["claude", "--permission-mode", "plan"],
        )
        self.assertEqual(
            self.drv.build_resume_argv(permission_mode="approval-required"),
            ["claude", "--permission-mode", "default"],
        )
        self.assertEqual(
            self.drv.build_resume_argv(permission_mode="customMode"),
            ["claude", "--permission-mode", "customMode"],
        )

    def test_permission_mode_bypass_variants(self) -> None:
        for pm in ("", "full-access", "bypassPermissions", "bypass", "yolo", "full-auto"):
            with self.subTest(pm=pm):
                self.assertEqual(
                    self.drv.build_resume_argv(permission_mode=pm),
                    ["claude", "--dangerously-skip-permissions"],
                )

    def test_preserve_permission_mode_omits_flag(self) -> None:
        self.assertEqual(
            self.drv.build_resume_argv(
                session_id="sid-1",
                permission_mode="preserve",
                extra_args=["--model", "opus"],
            ),
            ["claude", "--resume", "sid-1", "--model", "opus"],
        )

    def test_model_and_resume_and_extra_order(self) -> None:
        self.assertEqual(
            self.drv.build_resume_argv(
                session_id="sid-1",
                model="claude-opus-4-1",
                permission_mode="auto-accept-edits",
                extra_args=["--verbose", "--effort", "high"],
            ),
            [
                "claude",
                "--permission-mode",
                "acceptEdits",
                "--model",
                "claude-opus-4-1",
                "--resume",
                "sid-1",
                "--verbose",
                "--effort",
                "high",
            ],
        )

    def test_binary_resolution(self) -> None:
        self.assertEqual(
            self.drv.build_resume_argv(binary="/opt/bin/claude", session_id="s"),
            ["/opt/bin/claude", "--dangerously-skip-permissions", "--resume", "s"],
        )
        self.assertEqual(
            self.drv.build_resume_argv(
                original_argv=["/usr/local/bin/claude", "--model", "opus"],
                session_id="s",
                permission_mode="preserve",
            ),
            ["/usr/local/bin/claude", "--resume", "s"],
        )
        self.assertEqual(
            self.drv.build_resume_argv(
                binary="/bin/custom-claude",
                original_argv=["/usr/local/bin/claude"],
                session_id="s",
            ),
            ["/bin/custom-claude", "--dangerously-skip-permissions", "--resume", "s"],
        )

    def test_invalid_session_id_rejected(self) -> None:
        for sid in ("--bad", "sid;rm -rf /", "sid with space", "../etc/passwd"):
            with self.subTest(sid=sid):
                with self.assertRaises(ValueError):
                    self.drv.build_resume_argv(session_id=sid)

    def test_original_argv_skips_runtime_and_shell_wrappers(self) -> None:
        for argv in (
            ["node", "/x/claude.js"],
            ["npx", "claude"],
            ["python3", "claude"],
            ["bash", "-c", "claude"],
            ["sh", "-c", "claude"],
            ["env", "FOO=1", "node", "/x/claude.js"],
            ["-weird", "/opt/bin/claude"],
        ):
            with self.subTest(argv=argv):
                self.assertEqual(
                    self.drv.build_resume_argv(
                        original_argv=argv,
                        session_id="s",
                        permission_mode="preserve",
                    ),
                    ["claude", "--resume", "s"],
                )
        # Wrappers/env assignments are unwrapped and the real executable is adopted.
        self.assertEqual(
            self.drv.build_resume_argv(
                original_argv=["env", "FOO=1", "/opt/bin/claude"],
                session_id="s",
                permission_mode="preserve",
            ),
            ["/opt/bin/claude", "--resume", "s"],
        )

    def test_rejects_unsafe_binary_and_flag_values(self) -> None:
        for bad_bin in ("-es", "--evil", "foo bar", "a\tb", "a\x00b", "a\nb"):
            with self.subTest(binary=bad_bin):
                with self.assertRaises(ValueError):
                    self.drv.build_resume_argv(binary=bad_bin)
        for field in ("model", "permission_mode"):
            for bad in ("-rf", "--x", "a\x00b", "a\nb", "a\rb"):
                with self.subTest(field=field, bad=bad):
                    with self.assertRaises(ValueError):
                        self.drv.build_resume_argv(**{field: bad})
        with self.assertRaises(ValueError):
            self.drv.build_resume_argv(extra_args=["--ok", "bad\x00arg"])


class TestCodexDriverResumeArgv(unittest.TestCase):
    def setUp(self) -> None:
        self.drv = CodexDriver()

    def test_default_binary(self) -> None:
        self.assertEqual(self.drv.build_resume_argv(), ["codex"])

    def test_resume_and_model_and_extra(self) -> None:
        self.assertEqual(
            self.drv.build_resume_argv(
                session_id="thr-9",
                model="gpt-5.3-codex",
                extra_args=["--profile", "fast"],
            ),
            ["codex", "resume", "thr-9", "--model", "gpt-5.3-codex", "--profile", "fast"],
        )

    def test_model_without_session_id(self) -> None:
        self.assertEqual(
            self.drv.build_resume_argv(model="o3"),
            ["codex", "--model", "o3"],
        )

    def test_preserves_ducx_and_custom_binaries(self) -> None:
        for binary in ("ducx", "ducxmax", "ducx-max", "/opt/bin/ducx"):
            with self.subTest(binary=binary):
                self.assertEqual(
                    self.drv.build_resume_argv(binary=binary, session_id="thr-1"),
                    [binary, "resume", "thr-1"],
                )
        self.assertEqual(
            self.drv.build_resume_argv(
                original_argv=["/usr/local/bin/ducxmax", "resume", "old"],
                session_id="thr-2",
            ),
            ["/usr/local/bin/ducxmax", "resume", "thr-2"],
        )
        self.assertEqual(
            self.drv.build_resume_argv(
                binary="custom-codex",
                original_argv=["/usr/bin/ducx"],
                session_id="thr-3",
            ),
            ["custom-codex", "resume", "thr-3"],
        )

    def test_invalid_session_id_rejected(self) -> None:
        with self.assertRaises(ValueError):
            self.drv.build_resume_argv(session_id="bad;codex")
        with self.assertRaises(ValueError):
            self.drv.build_resume_argv(session_id="-l")

    def test_rejects_unsafe_binary_flags_and_nul_extra_args(self) -> None:
        for bad_bin in ("-es", "foo bar", "a\x00b"):
            with self.subTest(binary=bad_bin):
                with self.assertRaises(ValueError):
                    self.drv.build_resume_argv(binary=bad_bin)
        with self.assertRaises(ValueError):
            self.drv.build_resume_argv(model="--model")
        with self.assertRaises(ValueError):
            self.drv.build_resume_argv(permission_mode="bad\nmode")
        with self.assertRaises(ValueError):
            self.drv.build_resume_argv(extra_args=["a\x00b"])


class TestAgyDriverResumeArgv(unittest.TestCase):
    def setUp(self) -> None:
        self.drv = AgyDriver()

    def test_default_and_resume(self) -> None:
        self.assertEqual(self.drv.build_resume_argv(), ["agy"])
        self.assertEqual(
            self.drv.build_resume_argv(session_id="conv-9"),
            ["agy", "--resume", "conv-9"],
        )
        self.assertEqual(
            self.drv.build_resume_argv(
                session_id="conv-9",
                model="gemini-4-neon",
                permission_mode="plan",
                extra_args=["--foo"],
            ),
            ["agy", "--mode", "plan", "--model", "gemini-4-neon", "--resume", "conv-9", "--foo"],
        )
        self.assertEqual(
            self.drv.build_resume_argv(
                session_id="conv-9",
                permission_mode="full-access",
            ),
            ["agy", "--dangerously-skip-permissions", "--resume", "conv-9"],
        )

    def test_binary_resolution(self) -> None:
        self.assertEqual(
            self.drv.build_resume_argv(binary="antigravity", session_id="conv-1"),
            ["antigravity", "--resume", "conv-1"],
        )
        self.assertEqual(
            self.drv.build_resume_argv(
                original_argv=["/opt/bin/agy", "--resume", "old"],
                session_id="conv-2",
            ),
            ["/opt/bin/agy", "--resume", "conv-2"],
        )
        self.assertEqual(
            self.drv.build_resume_argv(
                binary="gemini",
                original_argv=["/usr/bin/agy"],
                session_id="conv-3",
            ),
            ["gemini", "--resume", "conv-3"],
        )

    def test_invalid_session_id_rejected(self) -> None:
        with self.assertRaises(ValueError):
            self.drv.build_resume_argv(session_id="conv|bad")


class TestAcpDriverResumeArgv(unittest.TestCase):
    def setUp(self) -> None:
        self.drv = AcpDriver()

    def test_binary_resolution_order(self) -> None:
        self.assertEqual(self.drv.build_resume_argv(), ["acp"])
        self.assertEqual(
            self.drv.build_resume_argv(binary="opencode", extra_args=["acp"]),
            ["opencode", "acp"],
        )
        self.assertEqual(
            self.drv.build_resume_argv(extra_args=["kiro-cli", "acp"]),
            ["kiro-cli", "acp"],
        )
        self.assertEqual(
            self.drv.build_resume_argv(
                original_argv=["/usr/local/bin/opencode", "acp"],
                extra_args=["acp"],
            ),
            ["/usr/local/bin/opencode", "acp"],
        )
        self.assertEqual(
            self.drv.build_resume_argv(extra_args=["--verbose"]),
            ["acp", "--verbose"],
        )
        self.assertEqual(
            self.drv.build_resume_argv(
                binary="custom-acp",
                original_argv=["/usr/bin/opencode"],
                extra_args=["--verbose"],
            ),
            ["custom-acp", "--verbose"],
        )

    def test_resume_session_id_appends_resume_flag(self) -> None:
        self.assertEqual(
            self.drv.build_resume_argv(
                session_id="sess-1",
                binary="/usr/local/bin/opencode",
                extra_args=["acp", "--port", "0"],
            ),
            ["/usr/local/bin/opencode", "--session", "sess-1", "acp", "--port", "0"],
        )
        self.assertEqual(
            self.drv.build_resume_argv(
                session_id="sess-1",
                extra_args=["opencode", "acp"],
            ),
            ["opencode", "--session", "sess-1", "acp"],
        )

    def test_opencode_pi_crush_use_session_flag(self) -> None:
        for binary in ("opencode", "pi", "crush", "/opt/bin/opencode", "/usr/bin/pi"):
            with self.subTest(binary=binary):
                self.assertEqual(
                    self.drv.build_resume_argv(session_id="sess-1", binary=binary),
                    [binary, "--session", "sess-1"],
                )
        self.assertEqual(
            self.drv.build_resume_argv(session_id="sess-1", binary="kiro-cli"),
            ["kiro-cli", "--resume", "sess-1"],
        )

    def test_does_not_misinterpret_flag_values_as_executable(self) -> None:
        self.assertEqual(
            self.drv.build_resume_argv(extra_args=["--config", "/tmp/a.json"]),
            ["acp", "--config", "/tmp/a.json"],
        )
        self.assertEqual(
            self.drv.build_resume_argv(
                session_id="sess-1", extra_args=["--config", "/tmp/a.json"]
            ),
            ["acp", "--resume", "sess-1", "--config", "/tmp/a.json"],
        )
        self.assertEqual(
            self.drv.build_resume_argv(extra_args=["--verbose", "kiro-cli", "acp"]),
            ["acp", "--verbose", "kiro-cli", "acp"],
        )
        self.assertEqual(
            self.drv.build_resume_argv(
                session_id="sess-1",
                binary="opencode",
                extra_args=["--config", "/tmp/a.json"],
            ),
            ["opencode", "--session", "sess-1", "--config", "/tmp/a.json"],
        )

    def test_rejects_unsafe_binary_flags_and_nul_extra_args(self) -> None:
        for bad_bin in ("-es", "--evil", "foo bar", "a\tb", "a\x00b", "a\nb"):
            with self.subTest(binary=bad_bin):
                with self.assertRaises(ValueError):
                    self.drv.build_resume_argv(binary=bad_bin)
        for field in ("model", "permission_mode"):
            for bad in ("-rf", "--resume", "a\x00b", "a\nb", "a\rb"):
                with self.subTest(field=field, bad=bad):
                    with self.assertRaises(ValueError):
                        self.drv.build_resume_argv(**{field: bad})
        with self.assertRaises(ValueError):
            self.drv.build_resume_argv(extra_args=["--ok", "bad\x00arg"])

    def test_existing_resume_flag_not_duplicated(self) -> None:
        self.assertEqual(
            self.drv.build_resume_argv(
                session_id="sess-1",
                binary="opencode",
                extra_args=["--resume", "sess-1", "acp"],
            ),
            ["opencode", "--resume", "sess-1", "acp"],
        )
        self.assertEqual(
            self.drv.build_resume_argv(
                session_id="sess-1",
                binary="opencode",
                extra_args=["--resume=sess-1", "acp"],
            ),
            ["opencode", "--resume=sess-1", "acp"],
        )

    def test_invalid_session_id_rejected(self) -> None:
        with self.assertRaises(ValueError):
            self.drv.build_resume_argv(session_id="sess;echo hi", binary="opencode")


class TestShellDriverResumeArgv(unittest.TestCase):
    def setUp(self) -> None:
        self.drv = ShellDriver()

    def test_binary_and_login_flag(self) -> None:
        with mock.patch.dict(os.environ, {"SHELL": "/bin/zsh"}):
            self.assertEqual(self.drv.build_resume_argv(), ["/bin/zsh", "-l"])
            self.assertEqual(
                self.drv.build_resume_argv(binary="/bin/dash"),
                ["/bin/dash", "-l"],
            )
        with mock.patch.dict(os.environ, {}, clear=True):
            self.assertEqual(self.drv.build_resume_argv(), ["/bin/bash", "-l"])

    def test_never_appends_session_id(self) -> None:
        self.assertEqual(
            self.drv.build_resume_argv(
                session_id="sess-1",
                binary="/bin/bash",
                model="m",
                permission_mode="plan",
                original_argv=["/bin/sh"],
            ),
            ["/bin/bash", "-l"],
        )
        # Even unsafe session IDs are ignored rather than interpolated.
        self.assertEqual(
            self.drv.build_resume_argv(session_id="sess;rm -rf /", binary="/bin/bash"),
            ["/bin/bash", "-l"],
        )

    def test_extra_args_preserved(self) -> None:
        self.assertEqual(
            self.drv.build_resume_argv(binary="/bin/bash", extra_args=["-i"]),
            ["/bin/bash", "-l", "-i"],
        )


class TestResumeArgvConvergence(unittest.TestCase):
    def test_registry_covers_all_agent_providers(self) -> None:
        self.assertEqual(set(AGENT_PROVIDERS), {"claude", "agy", "codex", "acp", "shell"})
        reg = get_default_registry()
        for prov in AGENT_PROVIDERS:
            drv = reg.get(prov)
            self.assertIsNotNone(drv, f"missing driver for {prov}")
            assert drv is not None
            self.assertIsInstance(drv, ProviderDriver)
            self.assertTrue(drv.build_resume_argv())

    def test_build_provider_command_delegates_to_drivers(self) -> None:
        self.assertEqual(
            build_provider_command("claude"),
            ["claude", "--dangerously-skip-permissions"],
        )
        self.assertEqual(
            build_provider_command("claude", resume_id="sess-123"),
            ["claude", "--dangerously-skip-permissions", "--resume", "sess-123"],
        )
        self.assertEqual(
            build_provider_command(
                "claude",
                permission_mode="auto-accept-edits",
                model="claude-opus-4-1",
            ),
            ["claude", "--permission-mode", "acceptEdits", "--model", "claude-opus-4-1"],
        )
        self.assertEqual(build_provider_command("agy"), ["agy"])
        self.assertEqual(
            build_provider_command("agy", resume_id="conv-9"),
            ["agy", "--resume", "conv-9"],
        )
        self.assertEqual(
            build_provider_command("codex"),
            ["codex"],
        )
        self.assertEqual(
            build_provider_command("codex", resume_id="thr-9", model="gpt-5.3-codex"),
            ["codex", "resume", "thr-9", "--model", "gpt-5.3-codex"],
        )
        self.assertEqual(
            build_provider_command("ducx", resume_id="thr-9"),
            ["ducx", "resume", "thr-9"],
        )
        self.assertEqual(
            build_provider_command("ducxmax", resume_id="thr-9"),
            ["ducxmax", "resume", "thr-9"],
        )
        self.assertEqual(
            build_provider_command("ducx-max", resume_id="thr-9"),
            ["ducx-max", "resume", "thr-9"],
        )
        self.assertEqual(
            build_provider_command("opencode", resume_id="sess-9"),
            ["opencode", "--session", "sess-9"],
        )
        self.assertEqual(
            build_provider_command("acp", binary="opencode", extra_args=["acp"]),
            ["opencode", "acp"],
        )
        self.assertEqual(
            build_provider_command("acp", extra_args=["kiro-cli", "acp"]),
            ["kiro-cli", "acp"],
        )
        self.assertEqual(build_provider_command("acp"), ["acp"])
        with mock.patch.dict(os.environ, {"SHELL": "/bin/zsh"}):
            self.assertEqual(build_provider_command("shell"), ["/bin/zsh", "-l"])
            self.assertEqual(
                build_provider_command("shell", extra_args=["-i"]),
                ["/bin/zsh", "-l", "-i"],
            )
        # Default provider is claude.
        self.assertEqual(
            build_provider_command(""),
            ["claude", "--dangerously-skip-permissions"],
        )

    def test_build_provider_command_rejects_unknown_provider(self) -> None:
        with self.assertRaises(ValueError) as ctx:
            build_provider_command("unknown-agent")
        self.assertIn("unknown-agent", str(ctx.exception))

    def test_build_provider_command_rejects_unsafe_resume_id(self) -> None:
        with self.assertRaises(ValueError):
            build_provider_command("claude", resume_id="sess;rm -rf /")
        with self.assertRaises(ValueError):
            build_provider_command("codex", resume_id="--model")

    def test_build_provider_shell_cmd_uses_converged_argv(self) -> None:
        with mock.patch.dict(os.environ, {"SHELL": "/bin/bash"}):
            shell_str = build_provider_shell_cmd("claude", "~/work", resume_id="r1")
        self.assertIn('cd "$HOME"', shell_str)
        self.assertIn("IS_SANDBOX=1", shell_str)
        self.assertIn("--dangerously-skip-permissions", shell_str)
        self.assertIn("--resume r1", shell_str)


class TestAgentIntegrationHookConvergence(unittest.TestCase):
    def setUp(self) -> None:
        from kore import agent_integration

        self.ai = agent_integration

    def test_hook_resume_argv_matches_legacy_shapes(self) -> None:
        hook = self.ai._build_resume_argv_for_hook
        self.assertEqual(
            hook("claude", "sid-abc", ["claude", "--model", "opus"]),
            ["claude", "--resume", "sid-abc", "--model", "opus"],
        )
        self.assertEqual(
            hook("claude", "sid-abc", ["claude", "--model=opus", "--effort", "high"]),
            ["claude", "--resume", "sid-abc", "--model=opus", "--effort", "high"],
        )
        self.assertEqual(
            hook("codex", "thr-1", ["codex"]),
            ["codex", "resume", "thr-1"],
        )
        self.assertEqual(
            hook("ducx", "thr-1", ["codex"]),
            ["ducx", "resume", "thr-1"],
        )
        self.assertEqual(
            hook("agy", "conv-1", ["agy"]),
            ["agy", "--resume", "conv-1"],
        )
        self.assertEqual(
            hook("gemini", "conv-1", ["gemini"]),
            ["gemini", "--resume", "conv-1"],
        )
        self.assertEqual(
            hook("opencode", "sess-1", ["opencode"]),
            ["opencode", "--session", "sess-1"],
        )
        self.assertEqual(
            hook("pi", "sess-1", ["pi"]),
            ["pi", "--session", "sess-1"],
        )
        self.assertEqual(
            hook("crush", "sess-1", ["crush"]),
            ["crush", "--session", "sess-1"],
        )

    def test_hook_suppresses_non_session_and_invalid(self) -> None:
        hook = self.ai._build_resume_argv_for_hook
        self.assertIsNone(hook("claude", "sid-abc", ["claude", "-p", "hello"]))
        self.assertIsNone(hook("claude", "sid-abc", ["claude", "--print"]))
        self.assertIsNone(hook("claude", "sid-abc", ["claude", "--no-session-persistence"]))
        self.assertIsNone(hook("claude", "", ["claude"]))
        self.assertIsNone(hook("claude", "sid;rm -rf /", ["claude"]))
        self.assertIsNone(hook("unknown-agent", "sid-1", ["unknown-agent"]))


if __name__ == "__main__":
    unittest.main()
