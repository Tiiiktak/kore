"""Structured Agent Runtime subsystem (ACP v1 + Claude stream-json + session manager).

Pure Python standard library (zero third-party runtime dependencies).
"""
from __future__ import annotations

from .acp import (
    AcpClient,
    AcpClosedError,
    AcpError,
    AcpSession,
    AcpTimeoutError,
    probe_agy_acp,
    translate_acp_update,
)
from .claude_stream import (
    ClaudeStreamError,
    ClaudeStreamSession,
    translate_claude_message,
)
from .manager import (
    OwnershipConflictError,
    SessionNotFoundError,
    StructuredSessionManager,
    default_runtime_dir,
)

__all__ = [
    "AcpClient",
    "AcpClosedError",
    "AcpError",
    "AcpSession",
    "AcpTimeoutError",
    "ClaudeStreamError",
    "ClaudeStreamSession",
    "OwnershipConflictError",
    "SessionNotFoundError",
    "StructuredSessionManager",
    "default_runtime_dir",
    "probe_agy_acp",
    "translate_acp_update",
    "translate_claude_message",
]
