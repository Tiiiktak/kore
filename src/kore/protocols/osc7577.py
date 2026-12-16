"""OSC 7577 Program Resume Protocol parser, MAC verifier & Trust Engine (REX-03).

100% Python stdlib only. Exact compliance with verified REX OSC 7577 spec:
- Format: ``OSC 7577 ; key=value:...:mac=<64-lowercase-hex> (BEL | ST)``
- Exact 7 fields: ``pid``, ``time``, ``mac`` (MUST be last), ``argv`` (b64 CSV,
  mutually exclusive with ``clear=1``), ``clear``, ``cwd`` (optional b64 abs path),
  ``need`` (optional CSV deps).
- CRITICAL CRYPTOGRAPHIC SPEC: ``mac`` is **NOT** HMAC (RFC 2104) — it is
  suffix-keyed plain SHA-256: ``SHA256(body_before_mac + ":" + token)``.
- Default-deny Trust Engine with explicit allowlist rules, flag stripping
  (built-in Claude rule strips ``--dangerously-skip-permissions``), PATH no-dot
  guard, PID+start_time lineage check, crash-loop double-resume protection,
  non-root policy guard, and command redaction in broadcast events.
"""

from __future__ import annotations

import base64
import hashlib
import hmac
import os
import re
import secrets
import time
from dataclasses import dataclass, field
from typing import Any, Callable

MAX_OSC7577_RAW_BYTES = 4096
MAX_TIME_SKEW_SECS = 60
MIN_TOKEN_LEN = 16

_MAC_HEX_RE = re.compile(r"^[0-9a-f]{64}$")
_ALLOWED_KEYS: frozenset[str] = frozenset({"pid", "time", "mac", "argv", "clear", "cwd", "need"})


def generate_osc7577_token() -> str:
    """Generate a >=128-bit (192-bit) per-pane random hex token for OSC7577_TOKEN."""
    return secrets.token_hex(24)


def compute_osc7577_mac(body_before_mac: str, token: str) -> str:
    """Compute suffix-keyed plain SHA-256 MAC (strictly NOT HMAC-SHA256)."""
    return hashlib.sha256(f"{body_before_mac}:{token}".encode("utf-8")).hexdigest()


def read_pid_start_ticks(pid: int) -> int:
    """Read Linux ``/proc/<pid>/stat`` field 22 (starttime in clock ticks); 0 if unavailable."""
    if pid <= 0:
        return 0
    try:
        with open(f"/proc/{pid}/stat", "r", encoding="utf-8") as fh:
            raw = fh.read()
        rparen = raw.rfind(")")
        if rparen < 0:
            return 0
        fields = raw[rparen + 2 :].split()
        # Field 3 is index 0 after ')'; field 22 (starttime) is index 19.
        if len(fields) > 19:
            return int(fields[19])
    except (OSError, ValueError):
        pass
    return 0


def check_path_safe(path_env: str | None) -> tuple[bool, str]:
    """Reject empty, '.' or relative entries in PATH."""
    if path_env is None:
        return True, ""
    if not path_env:
        return False, "empty PATH"
    for entry in path_env.split(":"):
        if entry == "" or entry == "." or not os.path.isabs(entry):
            return False, f"unsafe relative or '.' entry in PATH: {entry!r}"
    return True, ""


def _decode_b64_arg(raw_b64: str) -> str | None:
    s = raw_b64.strip()
    if not s:
        return None
    pad = (-len(s)) % 4
    if pad:
        s += "=" * pad
    try:
        raw = base64.b64decode(s.encode("ascii"), validate=True)
        if b"\x00" in raw:
            return None
        return raw.decode("utf-8")
    except Exception:  # noqa: BLE001
        return None


@dataclass
class ResumeIntent:
    """Parsed & cryptographically verified OSC 7577 resume intent."""

    pid: int
    timestamp: int
    argv: list[str]
    cwd: str = ""
    need: list[str] = field(default_factory=list)
    pid_start_ticks: int = 0
    verified: bool = False
    clear: bool = False


@dataclass
class ResumeTrustRule:
    """Explicit opt-in trust allowlist rule for program resume."""

    name: str
    binaries: tuple[str, ...]
    allowed_cwd_roots: tuple[str, ...] = ()
    strip_flags: tuple[str, ...] = ()
    deny_flags: tuple[str, ...] = ()


def default_claude_trust_rule(
    *, allowed_cwd_roots: tuple[str, ...] = ()
) -> ResumeTrustRule:
    """Built-in Claude Code resume trust rule that strips dangerous bypass flags."""
    return ResumeTrustRule(
        name="resume.trust.claude",
        binaries=("claude",),
        allowed_cwd_roots=allowed_cwd_roots,
        strip_flags=(
            "--dangerously-skip-permissions",
            "--allow-dangerously-skip-permissions",
        ),
    )


BUILTIN_TRUST_RULES: dict[str, ResumeTrustRule] = {
    "claude": default_claude_trust_rule(),
    "codex": ResumeTrustRule(
        name="resume.trust.codex",
        binaries=("codex",),
        strip_flags=("--dangerously-bypass-approvals-and-sandbox", "--yolo"),
    ),
    "opencode": ResumeTrustRule(name="resume.trust.opencode", binaries=("opencode",)),
    "pi": ResumeTrustRule(name="resume.trust.pi", binaries=("pi",)),
    "agy": ResumeTrustRule(name="resume.trust.agy", binaries=("agy",)),
    "vim": ResumeTrustRule(name="resume.trust.vim", binaries=("vim", "nvim")),
    "less": ResumeTrustRule(name="resume.trust.less", binaries=("less",)),
}


def build_osc7577_payload(
    *,
    pid: int,
    timestamp: int,
    token: str,
    argv: list[str] | None = None,
    clear: bool = False,
    cwd: str = "",
    need: list[str] | None = None,
) -> str:
    """Build a valid signed OSC 7577 payload string (useful for tools & tests)."""
    parts = [f"pid={int(pid)}", f"time={int(timestamp)}"]
    if clear:
        parts.append("clear=1")
    elif argv is not None:
        enc_args = [
            base64.b64encode(str(a).encode("utf-8")).decode("ascii") for a in argv
        ]
        parts.append(f"argv={','.join(enc_args)}")
    if cwd:
        parts.append(f"cwd={base64.b64encode(cwd.encode('utf-8')).decode('ascii')}")
    if need:
        parts.append(f"need={','.join(str(x) for x in need if x)}")
    body_before_mac = ":".join(parts)
    mac = compute_osc7577_mac(body_before_mac, token)
    return f"{body_before_mac}:mac={mac}"


def parse_and_verify_osc7577(
    raw_payload: str,
    *,
    token: str,
    now: float | None = None,
    last_time: int = 0,
) -> ResumeIntent | None:
    """Parse and cryptographically verify an OSC 7577 payload.

    Returns ``None`` on any structural, time-window, monotonic, or MAC failure.
    """
    if not raw_payload or not token or len(token) < MIN_TOKEN_LEN:
        return None
    if len(raw_payload.encode("utf-8", errors="ignore")) > MAX_OSC7577_RAW_BYTES:
        return None

    # MAC MUST be the last field separated by ':mac='
    sep_idx = raw_payload.rfind(":mac=")
    if sep_idx <= 0:
        return None
    body_before_mac = raw_payload[:sep_idx]
    mac_val = raw_payload[sep_idx + 5 :]
    if not _MAC_HEX_RE.match(mac_val):
        return None

    # Verify suffix-keyed plain SHA-256 (NEVER HMAC) in constant time.
    expected = compute_osc7577_mac(body_before_mac, token)
    if not hmac.compare_digest(mac_val, expected):
        return None

    # Parse fields strictly; reject unknown or duplicate keys.
    fields: dict[str, str] = {}
    for item in body_before_mac.split(":"):
        if not item or "=" not in item:
            return None
        k, v = item.split("=", 1)
        if k not in _ALLOWED_KEYS or k == "mac" or k in fields:
            return None
        fields[k] = v

    # Required: pid & time
    if "pid" not in fields or "time" not in fields:
        return None
    try:
        pid = int(fields["pid"])
        ts = int(fields["time"])
    except ValueError:
        return None
    if pid <= 0 or ts <= 0:
        return None

    # Time window ±60s and monotonically non-decreasing per session.
    cur_now = time.time() if now is None else float(now)
    if abs(cur_now - ts) > MAX_TIME_SKEW_SECS:
        return None
    if last_time > 0 and ts < int(last_time):
        return None

    # argv and clear=1 are strictly mutually exclusive, and one MUST be present.
    has_argv = "argv" in fields
    has_clear = "clear" in fields
    if has_argv == has_clear:
        return None

    argv: list[str] = []
    is_clear = False
    if has_clear:
        if fields["clear"] != "1":
            return None
        is_clear = True
    else:
        raw_argv = fields["argv"]
        if not raw_argv:
            return None
        for part in raw_argv.split(","):
            dec = _decode_b64_arg(part)
            if dec is None:
                return None
            argv.append(dec)
        if not argv or not argv[0]:
            return None

    cwd = ""
    if "cwd" in fields:
        dec_cwd = _decode_b64_arg(fields["cwd"])
        if dec_cwd is None or not os.path.isabs(dec_cwd):
            return None
        cwd = dec_cwd

    need: list[str] = []
    if "need" in fields and fields["need"]:
        need = [x.strip() for x in fields["need"].split(",") if x.strip()]

    return ResumeIntent(
        pid=pid,
        timestamp=ts,
        argv=argv,
        cwd=cwd,
        need=need,
        pid_start_ticks=read_pid_start_ticks(pid),
        verified=True,
        clear=is_clear,
    )


def _strip_matching_flags(
    args: list[str], strip_flags: tuple[str, ...]
) -> list[str]:
    if not strip_flags:
        return list(args)
    strip_set = set(strip_flags)
    out: list[str] = []
    for idx, tok in enumerate(args):
        if idx == 0:
            out.append(tok)
            continue
        if tok in strip_set:
            continue
        if any(tok.startswith(f"{flag}=") for flag in strip_set):
            continue
        out.append(tok)
    return out


def _matches_denied_flag(args: list[str], deny_flags: tuple[str, ...]) -> str | None:
    if not deny_flags:
        return None
    deny_set = set(deny_flags)
    for tok in args[1:]:
        if tok in deny_set:
            return tok
        for flag in deny_set:
            if tok.startswith(f"{flag}="):
                return flag
    return None


def _cwd_allowed(cwd: str, allowed_roots: tuple[str, ...]) -> bool:
    if not allowed_roots:
        return True
    if not cwd or not os.path.isabs(cwd):
        return False
    real_cwd = os.path.realpath(cwd)
    for root in allowed_roots:
        real_root = os.path.realpath(os.path.expanduser(root))
        if real_cwd == real_root or real_cwd.startswith(real_root.rstrip("/") + "/"):
            return True
    return False


def evaluate_resume_trust(
    intent: ResumeIntent,
    rules: list[ResumeTrustRule],
    *,
    euid: int | None = None,
    allow_root: bool = False,
    spawn_path: str | None = None,
    already_resumed: bool = False,
    config_valid: bool = True,
    verify_lineage: Callable[[int, int], bool] | None = None,
) -> tuple[bool, list[str], str]:
    """Evaluate a ResumeIntent against default-deny trust rules & security guards.

    Returns ``(allowed, sanitized_argv, reason)``.
    """
    if not config_valid:
        return False, [], "resume trust config invalid (fail-closed)"

    if not intent.verified:
        return False, [], "resume intent MAC not verified"

    if intent.clear or not intent.argv:
        return False, [], "resume intent has no command (clear or empty)"

    eff_euid = os.geteuid() if euid is None else int(euid)
    if eff_euid == 0 and not allow_root:
        return False, [], "resume refused for root user by default policy"

    if already_resumed:
        return False, [], "crash-loop guard: refusing double-resume"

    path_ok, path_reason = check_path_safe(spawn_path)
    if not path_ok:
        return False, [], path_reason

    if verify_lineage is not None:
        try:
            if not verify_lineage(intent.pid, intent.pid_start_ticks):
                return False, [], "process lineage verification failed"
        except Exception as exc:  # noqa: BLE001
            return False, [], f"lineage check error: {exc}"

    if not rules:
        return False, [], "default-deny: no trust rules configured"

    binary = os.path.basename(intent.argv[0])
    if not binary or binary in (".", ".."):
        return False, [], f"invalid binary name: {intent.argv[0]!r}"

    matched_rule: ResumeTrustRule | None = None
    for rule in rules:
        if binary in rule.binaries:
            if _cwd_allowed(intent.cwd, rule.allowed_cwd_roots):
                matched_rule = rule
                break

    if matched_rule is None:
        return False, [], f"default-deny: no trust rule matched binary={binary!r} cwd={intent.cwd!r}"

    denied = _matches_denied_flag(intent.argv, matched_rule.deny_flags)
    if denied is not None:
        return False, [], f"flag {denied!r} denied by rule {matched_rule.name}"

    sanitized = _strip_matching_flags(intent.argv, matched_rule.strip_flags)
    return True, sanitized, f"allowed by {matched_rule.name}"


def redact_resume_event(intent: ResumeIntent | None) -> dict[str, Any]:
    """Produce a broadcast-safe dict with raw command arguments strictly redacted."""
    if intent is None:
        return {"has_intent": False}
    binary = os.path.basename(intent.argv[0]) if intent.argv else ""
    return {
        "has_intent": not intent.clear and bool(intent.argv),
        "pid": intent.pid,
        "timestamp": intent.timestamp,
        "binary": binary,
        "argc": len(intent.argv),
        "cwd": intent.cwd,
        "need": list(intent.need),
        "verified": intent.verified,
        "clear": intent.clear,
        "command_redacted": True,
    }


class Osc7577Tracker:
    """Streaming OSC 7577 parser & per-session verified resume intent store."""

    def __init__(self, *, token: str | None = None) -> None:
        self.token: str = token or generate_osc7577_token()
        self.last_time: int = 0
        self.current_intent: ResumeIntent | None = None
        self.resumed_once: bool = False
        self.rejected_count: int = 0

        # Streaming OSC parser state (0=ground, 1=ESC, 2=OSC, 3=ESC-in-OSC, 4=overflow, 5=ESC-in-overflow)
        self._pstate: int = 0
        self._pbuf = bytearray()

    def feed_bytes(self, data: bytes, *, now: float | None = None) -> ResumeIntent | None:
        """Feed raw PTY output bytes; returns the latest verified ResumeIntent if updated."""
        if not data:
            return None
        latest: ResumeIntent | None = None
        pstate = self._pstate
        pbuf = self._pbuf

        for b in data:
            if pstate == 0:
                if b == 0x1B:
                    pstate = 1
            elif pstate == 1:
                if b == 0x5D:
                    pbuf.clear()
                    pstate = 2
                elif b == 0x1B:
                    pstate = 1
                else:
                    pstate = 0
            elif pstate == 2:
                if b == 0x07:
                    res = self._handle_osc(bytes(pbuf), now=now)
                    if res is not None:
                        latest = res
                    pbuf.clear()
                    pstate = 0
                elif b == 0x1B:
                    pstate = 3
                else:
                    if len(pbuf) >= MAX_OSC7577_RAW_BYTES:
                        pbuf.clear()
                        pstate = 4
                    else:
                        pbuf.append(b)
            elif pstate == 3:
                if b == 0x5C:
                    res = self._handle_osc(bytes(pbuf), now=now)
                    if res is not None:
                        latest = res
                    pbuf.clear()
                    pstate = 0
                elif b == 0x5D:
                    pbuf.clear()
                    pstate = 2
                else:
                    pbuf.clear()
                    pstate = 1 if b == 0x1B else 0
            elif pstate == 4:
                if b == 0x07:
                    pstate = 0
                elif b == 0x1B:
                    pstate = 5
            elif pstate == 5:
                if b == 0x5C:
                    pstate = 0
                elif b == 0x5D:
                    pbuf.clear()
                    pstate = 2
                elif b == 0x1B:
                    pstate = 5
                else:
                    pstate = 4

        self._pstate = pstate
        return latest

    def _handle_osc(self, raw_body: bytes, *, now: float | None = None) -> ResumeIntent | None:
        if len(raw_body) + 4 > MAX_OSC7577_RAW_BYTES:
            return None
        try:
            body = raw_body.decode("utf-8")
        except UnicodeDecodeError:
            return None
        if not body.startswith("7577;"):
            return None
        payload = body[5:]
        intent = parse_and_verify_osc7577(
            payload, token=self.token, now=now, last_time=self.last_time
        )
        if intent is None:
            self.rejected_count += 1
            return None
        self.last_time = max(self.last_time, intent.timestamp)
        if intent.clear:
            self.current_intent = None
            return intent
        self.current_intent = intent
        return intent

    def redacted_summary(self) -> dict[str, Any]:
        return redact_resume_event(self.current_intent)
