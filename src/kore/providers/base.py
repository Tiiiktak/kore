"""Base interface for capability-driven Kore provider drivers.

Orchestration and UI clients read capabilities from `ProviderCapabilities` rather than
branching on provider names. New coding agents (including any ACP-compatible CLI) can be
registered as a driver or user profile without modifying UI components.
"""
from __future__ import annotations

import os
import re
import shlex
from typing import Any

from kore.contracts.schema import ProviderCapabilities


class ProviderDriver:
    """Abstract base driver describing one coding-agent family."""

    driver_id: str = ""
    default_binary: str = ""
    detect_pattern: re.Pattern[str] | None = None

    def capabilities(self) -> ProviderCapabilities:
        raise NotImplementedError

    def aliases(self) -> tuple[str, ...]:
        return self.capabilities().aliases

    def matches_name(self, name: str) -> bool:
        key = (name or "").strip().lower()
        if not key:
            return False
        return key == self.driver_id or key in {a.lower() for a in self.aliases()}

    def matches_command(self, command: str) -> bool:
        if not command or not isinstance(command, str):
            return False
        try:
            tokens = shlex.split(command)
        except ValueError:
            tokens = command.split()
        for tok in tokens:
            if "=" in tok and not tok.startswith("-"):
                continue
            base = os.path.basename(tok).lower()
            if base in ("env", "npx", "node", "python", "python3", "bash", "sh", "zsh"):
                continue
            if self.matches_name(base):
                return True
            break
        if self.detect_pattern is not None:
            return bool(self.detect_pattern.search(command))
        return False

    def build_launch_command(
        self,
        *,
        binary: str = "",
        args: list[str] | None = None,
        extra_env: dict[str, str] | None = None,
    ) -> dict[str, Any]:
        exe = (binary or self.default_binary or self.driver_id).strip()
        return {
            "driver": self.driver_id,
            "binary": exe,
            "args": list(args or []),
            "env": dict(extra_env or {}),
        }
