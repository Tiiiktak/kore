"""Built-in provider drivers (Claude, Codex/DUCX, Antigravity, generic ACP, Shell) and registry."""
from __future__ import annotations

import re
from typing import Any

from kore.contracts.schema import (
    PROTOCOL_VERSION,
    CapabilitiesManifest,
    ProviderCapabilities,
    SlashCommandSpec,
)
from .base import ProviderDriver


class ClaudeDriver(ProviderDriver):
    driver_id = "claude"
    default_binary = "claude"
    detect_pattern = re.compile(r"(?:^|[\s/\\_-])claude(?:-code)?(?:$|[\s._-])", re.IGNORECASE)

    def capabilities(self) -> ProviderCapabilities:
        return ProviderCapabilities(
            id="claude",
            label="Claude",
            aliases=("claude-code", "claude_code", "@anthropic-ai/claude-code"),
            supports_structured=True,
            supports_tmux=True,
            supports_native_pty=False,
            supports_handoff=True,
            supports_fork=True,
            supports_cancel=True,
            supports_permissions=True,
            supports_subagents=True,
            supports_plan_mode=True,
            supports_acp=False,
            supports_active_steering=False,
            supports_feedback=True,
            supports_compact=True,
            supports_model_switch=True,
            supports_effort=True,
            supports_attachments=True,
            supports_questions=True,
            default_runtime="tmux",
            default_view="chat",
            slash_commands=(
                SlashCommandSpec("/compact", "压缩当前对话上下文", True),
                SlashCommandSpec("/clear", "清空对话上下文", True),
                SlashCommandSpec("/status", "查看会话与模型状态", True),
                SlashCommandSpec("/model", "查看或切换当前模型", False),
                SlashCommandSpec("/cost", "查看 Token 与费用消耗", True),
                SlashCommandSpec("/plan", "进入规划模式", False),
                SlashCommandSpec("/help", "查看可用斜杠命令", True),
            ),
            permission_modes=("default", "acceptEdits", "plan", "bypassPermissions"),
            supported_runtime_modes=("approval-required", "auto-accept-edits", "auto", "full-access"),
            reasoning_efforts=("low", "medium", "high", "max"),
            service_tiers=("default", "fast"),
            default_models=("claude-sonnet-4-5", "claude-opus-4-1", "claude-haiku-4-5"),
        )


class CodexDriver(ProviderDriver):
    driver_id = "codex"
    default_binary = "codex"
    detect_pattern = re.compile(r"(?:^|[\s/\\_-])(?:codex|ducx)(?:$|[\s._-])", re.IGNORECASE)

    def capabilities(self) -> ProviderCapabilities:
        return ProviderCapabilities(
            id="codex",
            label="Codex",
            aliases=("openai-codex", "@openai/codex", "ducx"),
            supports_structured=True,
            supports_tmux=True,
            supports_native_pty=False,
            supports_handoff=True,
            supports_fork=True,
            supports_cancel=True,
            supports_permissions=True,
            supports_subagents=True,
            supports_plan_mode=True,
            supports_acp=False,
            supports_active_steering=True,
            supports_feedback=True,
            supports_compact=True,
            supports_model_switch=True,
            supports_effort=True,
            supports_attachments=True,
            supports_questions=True,
            default_runtime="tmux",
            default_view="chat",
            slash_commands=(
                SlashCommandSpec("/model", "切换模型或思考深度", False),
                SlashCommandSpec("/compact", "压缩当前对话上下文", True),
                SlashCommandSpec("/status", "查看会话、模型与配额状态", True),
                SlashCommandSpec("/diff", "查看当前工作区 Git 改动", True),
                SlashCommandSpec("/approvals", "查看或调整审批策略", False),
                SlashCommandSpec("/new", "开启新对话轮次", True),
                SlashCommandSpec("/help", "查看可用斜杠命令", True),
            ),
            permission_modes=("suggest", "auto-edit", "full-auto"),
            supported_runtime_modes=("approval-required", "auto-accept-edits", "auto", "full-access"),
            reasoning_efforts=("minimal", "low", "medium", "high", "xhigh"),
            service_tiers=("default", "fast"),
            default_models=("gpt-5.3-codex", "gpt-5.2-codex", "o3"),
        )


class AgyDriver(ProviderDriver):
    driver_id = "agy"
    default_binary = "agy"
    detect_pattern = re.compile(r"(?:^|[\s/\\_-])(?:agy|antigravity)(?:$|[\s._-])", re.IGNORECASE)

    def capabilities(self) -> ProviderCapabilities:
        return ProviderCapabilities(
            id="agy",
            label="Antigravity",
            aliases=("antigravity", "antigravity-cli"),
            supports_structured=True,
            supports_tmux=True,
            supports_native_pty=False,
            supports_handoff=True,
            supports_fork=True,
            supports_cancel=True,
            supports_permissions=True,
            supports_subagents=True,
            supports_plan_mode=True,
            supports_acp=True,
            supports_active_steering=False,
            supports_feedback=True,
            supports_compact=True,
            supports_model_switch=True,
            supports_effort=False,
            supports_attachments=True,
            supports_questions=True,
            default_runtime="tmux",
            default_view="chat",
            slash_commands=(
                SlashCommandSpec("/plan", "先制定详细步骤方案再执行", False),
                SlashCommandSpec("/compact", "压缩当前对话上下文", True),
                SlashCommandSpec("/goal", "开启持久目标模式直到完全达成", False),
                SlashCommandSpec("/grill-me", "通过交互式追问对齐设计决策", False),
                SlashCommandSpec("/boost", "深度思考、多视角与严格校验", False),
                SlashCommandSpec("/swarm", "拉起多 Agent 协作群组", False),
                SlashCommandSpec("/learn", "沉淀本次经验到持久化记忆", True),
                SlashCommandSpec("/schedule", "设置定时任务或单次提醒", False),
            ),
            permission_modes=("default", "acceptEdits", "plan", "yolo"),
            supported_runtime_modes=("approval-required", "auto-accept-edits", "auto", "full-access"),
        )


class AcpDriver(ProviderDriver):
    """Generic Agent Client Protocol (ACP) driver for arbitrary ACP-compatible CLIs."""

    driver_id = "acp"
    default_binary = ""
    detect_pattern = re.compile(r"(?:^|[\s/\\_-])(?:opencode|kiro|pi|muse|acp)(?:$|[\s._-])", re.IGNORECASE)

    def capabilities(self) -> ProviderCapabilities:
        return ProviderCapabilities(
            id="acp",
            label="ACP Agent",
            aliases=("opencode", "kiro", "pi", "muse"),
            supports_structured=True,
            supports_tmux=True,
            supports_native_pty=False,
            supports_handoff=True,
            supports_fork=False,
            supports_cancel=True,
            supports_permissions=True,
            supports_subagents=True,
            supports_plan_mode=True,
            supports_acp=True,
            supports_active_steering=False,
            supports_feedback=True,
            supports_compact=True,
            supports_model_switch=True,
            supports_effort=False,
            supports_attachments=True,
            supports_questions=True,
            default_runtime="structured",
            default_view="chat",
            slash_commands=(
                SlashCommandSpec("/status", "查看会话状态", True),
                SlashCommandSpec("/compact", "压缩当前对话上下文", True),
                SlashCommandSpec("/help", "查看可用斜杠命令", True),
            ),
            permission_modes=("default", "auto", "full-access"),
            supported_runtime_modes=("approval-required", "auto-accept-edits", "auto", "full-access"),
        )


class ShellDriver(ProviderDriver):
    driver_id = "shell"
    default_binary = "bash"
    detect_pattern = None

    def capabilities(self) -> ProviderCapabilities:
        return ProviderCapabilities(
            id="shell",
            label="Shell",
            aliases=("bash", "zsh", "sh", "terminal"),
            supports_structured=False,
            supports_tmux=True,
            supports_native_pty=True,
            supports_handoff=False,
            supports_fork=False,
            supports_cancel=True,
            supports_permissions=False,
            supports_subagents=False,
            supports_plan_mode=False,
            supports_acp=False,
            supports_active_steering=False,
            supports_feedback=False,
            supports_compact=False,
            supports_model_switch=False,
            supports_effort=False,
            supports_attachments=False,
            supports_questions=False,
            default_runtime="native-pty",
            default_view="terminal",
            slash_commands=(),
            permission_modes=(),
            supported_runtime_modes=(),
            reasoning_efforts=(),
            service_tiers=(),
            default_models=(),
        )


class ProviderRegistry:
    """Capability-driven registry mapping provider IDs/aliases and user profiles to drivers."""

    def __init__(self) -> None:
        self._drivers: dict[str, ProviderDriver] = {}
        self._aliases: dict[str, str] = {}

    def register(self, driver: ProviderDriver) -> None:
        did = driver.driver_id.strip().lower()
        if not did:
            raise ValueError("driver_id must be non-empty")
        self._drivers[did] = driver
        self._aliases[did] = did
        for alias in driver.aliases():
            self._aliases[alias.strip().lower()] = did

    def resolve_id(self, name: str) -> str:
        key = (name or "").strip().lower()
        return self._aliases.get(key, key)

    def get(self, name: str) -> ProviderDriver | None:
        did = self.resolve_id(name)
        return self._drivers.get(did)

    def detect_from_command(self, command: str) -> str:
        for did in ("agy", "claude", "codex", "acp"):
            drv = self._drivers.get(did)
            if drv and drv.matches_command(command):
                return did
        return "shell"

    def capabilities_for(self, name: str) -> ProviderCapabilities:
        drv = self.get(name)
        if drv is not None:
            return drv.capabilities()
        return ProviderCapabilities(
            id=(name or "unknown").strip().lower() or "unknown",
            label=name or "Agent",
            supports_structured=False,
            supports_tmux=True,
            supports_cancel=True,
            default_runtime="tmux",
            default_view="chat",
        )

    def manifest(self, profiles: list[dict[str, Any]] | None = None) -> CapabilitiesManifest:
        providers: dict[str, ProviderCapabilities] = {
            did: drv.capabilities() for did, drv in self._drivers.items()
        }
        enriched_profiles: list[dict[str, Any]] = []
        for prof in (profiles or []):
            if not isinstance(prof, dict):
                continue
            driver_key = str(prof.get("driver") or "claude").strip().lower()
            base_cap = self.capabilities_for(driver_key)
            pid = str(prof.get("id") or "").strip().lower()
            entry = {
                **prof,
                "resolved_driver": base_cap.id,
                "capabilities": base_cap.to_dict(),
            }
            enriched_profiles.append(entry)
            # Also expose custom profile IDs (e.g. "ducx") directly in providers map
            if pid and pid not in providers:
                providers[pid] = ProviderCapabilities(
                    id=pid,
                    label=str(prof.get("name") or base_cap.label),
                    aliases=(base_cap.id,),
                    supports_structured=base_cap.supports_structured,
                    supports_tmux=base_cap.supports_tmux,
                    supports_native_pty=base_cap.supports_native_pty,
                    supports_handoff=base_cap.supports_handoff,
                    supports_fork=base_cap.supports_fork,
                    supports_cancel=base_cap.supports_cancel,
                    supports_permissions=base_cap.supports_permissions,
                    supports_subagents=base_cap.supports_subagents,
                    supports_plan_mode=base_cap.supports_plan_mode,
                    supports_acp=base_cap.supports_acp,
                    supports_active_steering=base_cap.supports_active_steering,
                    supports_feedback=base_cap.supports_feedback,
                    supports_compact=base_cap.supports_compact,
                    supports_model_switch=base_cap.supports_model_switch,
                    supports_effort=base_cap.supports_effort,
                    supports_attachments=base_cap.supports_attachments,
                    supports_questions=base_cap.supports_questions,
                    default_runtime=str(prof.get("default_runtime") or base_cap.default_runtime),
                    default_view=str(prof.get("default_view") or base_cap.default_view),
                    slash_commands=base_cap.slash_commands,
                    permission_modes=base_cap.permission_modes,
                    supported_runtime_modes=base_cap.supported_runtime_modes,
                    reasoning_efforts=base_cap.reasoning_efforts,
                    service_tiers=base_cap.service_tiers,
                    default_models=tuple(prof["default_models"])
                    if isinstance(prof.get("default_models"), list)
                    else base_cap.default_models,
                )
        return CapabilitiesManifest(
            protocol_version=PROTOCOL_VERSION,
            providers=providers,
            profiles=tuple(enriched_profiles),
        )


def create_default_registry() -> ProviderRegistry:
    reg = ProviderRegistry()
    reg.register(ClaudeDriver())
    reg.register(CodexDriver())
    reg.register(AgyDriver())
    reg.register(AcpDriver())
    reg.register(ShellDriver())
    return reg
