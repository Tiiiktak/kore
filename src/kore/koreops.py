#!/usr/bin/env python3
"""koreops — the one door for driving Claude Code tmux sessions on the cluster.

Why this file exists
    `kore-bridge.py` already had every verb needed to manage kore sessions
    (start/stop/send/keys/read/status); the workbench just never called them, so the
    dashboard could look but not touch. Wiring them to HTTP is R1 — but they are
    *remote writes*, so they inherit the eight boundaries M1 set for `dispatch.py`
    instead of getting a looser story of their own:

      * ONE door      — server.py never calls bridge's write verbs itself.
      * liveness      — a node is a write target only while the engine can route to it:
                        the server's own node, or a client with a fresh agent (`alive`).
      * allowlist     — the `kore` section of dispatch-allowlist.json says which nodes,
                        which verbs, which tmux keys, which cwd roots. Config, not code.
      * no shell hole — every caller-supplied byte is validated here before it can
                        reach a remote shell. bridge interpolated `cwd`,
                        `claude_path` and `key` straight into `tmux` commands; those
                        three holes were closed in the same change, but this door
                        validates independently and does not rely on that fix.
      * audit         — every attempt, refusals included, appends one line to
                        state/ccops/log.jsonl. Append-only, no delete path.
      * reversible    — these verbs act on a tmux session and nothing else. No
                        service is started, stopped or restarted anywhere.
      * not suicide   — `protected_sessions` names the sessions no write may touch. It
                        is an EMPTY list since 2026-10-10 (owner: "this project has no
                        session that needs protecting"); the interlock in `_validate()`
                        is untouched, so adding a name back protects it again with no
                        code change and no restart. Because the list is empty, the
                        "don't kill your own operator" job is done one layer up instead:
                        `self_session()` finds the tmux session this board runs in and
                        the roster marks that row `is_self`, which the frontend turns
                        into a second confirmation. That is a confirmation, not a
                        refusal — see self_session().
      * no sync wait  — `kore_send(wait=True)` blocks up to 600s. Callers get a job id
                        back immediately and poll it, so the dashboard can never hang
                        on a remote agent's thinking time.
      * no shared fate — the node-touching work runs in resident CHILD processes, not in
                        the dashboard. Reads go through ONE resident read agent child,
                        writes through ONE resident write agent child that owns bridge's
                        per-session locks — two separate processes, so a crash on either
                        side leaves the other serving and the board itself untouched. See
                        "Resident agents".

    `deny_nodes` names nodes no dashboard click may ever drive, even when they are live.
    It is EMPTY by default; the check in `_validate()` and the roster's `write_block`
    branch are always there, so adding an IP back is a config edit, not a code change.
    Any assertion about that branch must inject a synthetic IP into an in-process policy
    copy — reading the live board proves only what the list is today.

CLI
    koreops.py policy
    koreops.py roster [--cluster]
    koreops.py read   <node_ip> <name> [--lines N]
    koreops.py status <node_ip> <name>
    koreops.py start  <node_ip> <name> --cwd /path [--role ...]
    koreops.py send   <node_ip> <name> -m "..."
    koreops.py keys   <node_ip> <name> --key Escape
    koreops.py stop   <node_ip> <name>
    koreops.py jobs   [--limit N]
    koreops.py log    [--limit N]
    koreops.py probe  --kind roster-registry|roster-cluster|alive|read|status
                    [--args '{"node_ip":…}']      # internal: one-shot diagnostic
    koreops.py write-agent                          # internal, see "Resident agents"
    koreops.py read-agent                           # internal, see "Resident agents"

    Every write verb also takes --origin-run/--origin-round/--origin-task: the caller's
    claim about which loop run/round/task this write serves. Recorded in the audit,
    never checked, and never able to refuse a write. See _clean_origin().
"""

from __future__ import annotations

import argparse
import base64
import getpass
import hashlib
import importlib.util
import inspect
import json
import os
import re
import secrets
import select
import shlex
import signal
import subprocess
import sys
import tempfile
import threading
import time
from collections import deque
from concurrent.futures import ThreadPoolExecutor
from typing import Any

HERE = os.path.dirname(os.path.abspath(__file__))
ALLOWLIST = os.environ.get("RSI_DISPATCH_ALLOWLIST", os.path.join(HERE, "dispatch-allowlist.json"))


def _default_audit_dir() -> str:
    explicit = (os.environ.get("KORE_AUDIT_DIR") or os.environ.get("RSI_CCOPS_STATE") or "").strip()
    if explicit:
        return os.path.abspath(os.path.expanduser(explicit))
    rt = (os.environ.get("KORE_RUNTIME_DIR") or "").strip()
    if rt:
        base = os.path.abspath(os.path.expanduser(rt))
    else:
        try:
            uid = os.getuid()
        except AttributeError:
            uid = 0
        base = os.path.join(tempfile.gettempdir(), f"kore-{uid}")
    return os.path.join(base, "ccops")


AUDIT_DIR = _default_audit_dir()
AUDIT_LOG = os.path.join(AUDIT_DIR, "log.jsonl")
# ROUND8: keystrokes get their own ledger.
INPUT_LOG = os.path.join(AUDIT_DIR, "input.jsonl")
KORE_BRIDGE = os.environ.get("KORE_BRIDGE_PATH", os.path.join(HERE, "kore-bridge.py"))
# Only loaded to tap the SERVER'S OWN node in-process, for kore-agent's PaneTap class
# (see _tap_local). Hyphen in the filename => importlib, like bridge above, not `import`.
KORE_AGENT = os.environ.get("KORE_AGENT_PATH", os.path.join(HERE, "kore-agent.py"))

IP_RE = re.compile(r"^[0-9]{1,3}(\.[0-9]{1,3}){3}\Z")
NAME_RE = re.compile(r"^[A-Za-z0-9_-]{1,48}\Z")
CWD_RE = re.compile(r"^/[A-Za-z0-9._/+-]{0,255}\Z")
# `~` or `~/<path>` — a home-relative cwd. bridge's quote_path expands the leading `~` to
# "$HOME" and quotes the rest, so the same safe-character class as CWD_RE applies. This is
# the dashboard's neutral default (the per-node home dir).
HOME_CWD_RE = re.compile(r"^~(/[A-Za-z0-9._/+-]{0,255})?\Z")
KEY_RE = re.compile(r"^[A-Za-z0-9-]{1,16}\Z")
# ROUND8 `input`: keystrokes travel as HEX CODEPOINTS, never as a literal string.
# `tmux send-keys -H 1b 5b 41` types ESC [ A — the exact three bytes an arrow key sends.
# Why hex and not `send-keys -l <literal>`: the remote side is a shell, and the literal
# would have to survive `'`-escaping in a single-quoted argument on its way through
# `sh()`. A codepoint list has no quoting surface at all: this regex is the whole input
# alphabet, so there is nothing to escape and nothing to get wrong. It also makes the
# unprintable half of a terminal (ESC, C-c, C-d, arrows, F-keys) expressible without a
# second "special key" vocabulary to keep in sync with tmux's own key names.
HEX_RE = re.compile(r"^[0-9a-f]{1,6}( [0-9a-f]{1,6})*\Z")
ROLE_RE = re.compile(r"^[^\x00-\x1f]{0,200}\Z")
# R6-DASHBOARD: `origin` is the caller's claim about WHY this write happened
# ({run_id, round, task_id}), echoed verbatim into the audit so the dashboard can draw the
# "main loop round -> kore-session" edge. It is NOT a permission input: it never appears in
# _validate(), and a malformed origin must never turn an otherwise-allowed write into a
# refusal (see _clean_origin). These regexes only keep junk out of the audit log.
ORIGIN_ID_RE = re.compile(r"^[A-Za-z0-9._-]{1,64}\Z")

WRITE_VERBS = ("start", "stop", "send", "keys", "input", "resize", "adopt", "manage")

# tmux window-management actions the dashboard may drive (approach A: dashboard actions ->
# tmux commands, NOT raw Ctrl-b). Allowlisted; anything else is refused by _validate_params.
MANAGE_ACTIONS = ("new-window", "kill-window", "rename-window", "split-window", "kill-pane", "resize-pane")
# A tmux window name the dashboard may set: no shell metacharacters, no quotes, no control.
WIN_NAME_RE = re.compile(r"^[A-Za-z0-9_.\- ]{1,40}\Z")
PANE_ID_RE = re.compile(r"^%[0-9]{1,8}\Z")
ENV_KEY_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]{0,63}\Z")
RESUME_ID_RE = re.compile(r"^[A-Za-z0-9_.:-]{1,128}\Z")
SAFE_SUBAGENT_RE = re.compile(r"^[A-Za-z0-9._-]{1,128}\Z")


def _is_valid_ip(v: Any) -> bool:
    return isinstance(v, str) and bool(IP_RE.match(v)) and all(0 <= int(p) <= 255 for p in v.split("."))


def _is_valid_name(v: Any) -> bool:
    return isinstance(v, str) and bool(NAME_RE.match(v))


def _int_param(
    raw: Any,
    field: str,
    lo: int,
    hi: int,
    *,
    default: int | None = None,
    clamp: bool = False,
) -> int:
    """Parse an integer caller parameter safely, raising KoreOpsError instead of ValueError/TypeError."""
    if raw is None or raw == "":
        if default is not None:
            return default
        raise KoreOpsError(f"refused: {field} must be an integer")
    if isinstance(raw, bool):
        raise KoreOpsError(f"refused: {field} must be an integer")
    try:
        val = int(raw)
    except (TypeError, ValueError):
        raise KoreOpsError(f"refused: {field} {raw!r} must be an integer") from None
    if clamp:
        return max(lo, min(hi, val))
    if not (lo <= val <= hi):
        raise KoreOpsError(f"refused: {field} {val} outside [{lo}, {hi}]")
    return val


def _validate_chat_pane(pane: Any) -> str:
    """Validate optional tmux pane ID (`%N`) for chat operations."""
    if pane is None or pane == "":
        return ""
    if not isinstance(pane, str):
        raise KoreOpsError(f"refused: pane {pane!r} must be a string")
    ps = pane.strip()
    if not ps:
        return ""
    if not PANE_ID_RE.match(ps):
        raise KoreOpsError(f"refused: invalid pane id {ps!r}")
    return ps


def _validate_launch_overrides(
    binary: Any,
    extra_args: Any,
    env: Any,
) -> tuple[str, list[str], dict[str, str]]:
    """Shared validator for launch overrides (`binary`, `extra_args`, `env`) used by both `start` and `chat_handoff`."""
    bin_s = ""
    if binary is not None and binary != "":
        if not isinstance(binary, str):
            raise KoreOpsError("refused: binary must be a string")
        bin_s = binary.strip()
        if len(bin_s) > 256 or any(c in bin_s for c in "\x00\r\n;|&$`<>"):
            raise KoreOpsError("refused: binary contains invalid characters")

    args_clean: list[str] = []
    if extra_args is not None:
        if not isinstance(extra_args, list) or len(extra_args) > 32:
            raise KoreOpsError("refused: extra_args must be a list of <= 32 strings")
        for a in extra_args:
            s = str(a)
            if len(s) > 256 or any(c in s for c in "\x00\r\n"):
                raise KoreOpsError("refused: extra_args item contains invalid characters")
            if s:
                args_clean.append(s)

    env_clean: dict[str, str] = {}
    if env is not None:
        if not isinstance(env, dict) or len(env) > 32:
            raise KoreOpsError("refused: env must be a dict of <= 32 entries")
        for k, v in env.items():
            if not isinstance(k, str):
                raise KoreOpsError(f"refused: invalid env var name {k!r}")
            ks = k.strip()
            vs = str(v)
            if not ENV_KEY_RE.match(ks):
                raise KoreOpsError(f"refused: invalid env var name {ks!r}")
            if len(vs) > 8192 or any(c in vs for c in "\x00\r\n"):
                raise KoreOpsError(f"refused: invalid env value for {ks!r}")
            env_clean[ks] = vs

    return bin_s, args_clean, env_clean
"""Every verb that can change something on a remote host. Membership here is what makes
`_validate()` run (nodes / deny_nodes / protected_sessions / verbs) and what `do_POST`
checks before it will route a request at all — so a new write verb that is NOT in this
tuple is unreachable, and one that IS in it cannot skip the gate.

ROUND8 added `input` (xterm.js keystroke passthrough). It is a write like the other four
— same `_validate()`, same Bearer-only POST — with one shape difference: it is SYNCHRONOUS
and leaves no job row. See `input_keys()` for why (one ledger row per keystroke would both
evict the real writes from `job_keep` and make `max_per_minute` meaningless), and note
that `submit()` refuses it explicitly so there is exactly one door per verb.

ROUND9 added `resize` (`tmux resize-window`), same synchronous shape for the same reason:
it fires while somebody drags a browser window, not once per deliberate action. It is the
only verb here that changes nothing INSIDE the session — no bytes reach the far tty — but
it is a write all the same: tmux repaints the pane, every other client attached to that
window sees the new geometry, and `resize-window` flips that window's `window-size` option
to `manual` (verified on tmux 3.4), which outlives this request. A thing with a lasting
remote effect goes through the gate, whatever its motive."""
READ_VERBS = ("read", "status")

DEFAULT_POLICY: dict[str, Any] = {
    "enabled": True,
    "nodes": ["*"],
    # EMPTY by default: no node is denied. The CHECK in _validate() is untouched — it is the
    # mechanism, this is only its subject list; add an IP here to deny that node (e.g. a host
    # a dashboard click must never start or kill processes on) without a code change.
    "deny_nodes": [],
    "verbs": {"start": True, "stop": True, "send": True, "keys": True, "input": True,
              "resize": True, "adopt": True, "manage": True},
    # Interlock, not a permission. Keep in sync with the allowlist's `kore.protected_sessions`,
    # which overrides this whole list. Empty by default: nothing is protected unless the
    # allowlist names it. The CHECK in _validate() is untouched — it is the mechanism, this
    # is only its subject list. Both lists stay the same shape of empty on purpose: a default
    # that protected MORE than the allowlist would silently re-protect sessions the day the
    # allowlist goes missing.
    "protected_sessions": [],
    # Still the SEVEN keys the four legacy buttons need, deliberately NOT widened to
    # "every key" by ROUND8. The task doc approved full-key passthrough; this list is not
    # the thing that carries it. `keys` sends ONE tmux key NAME per call through a job row
    # and a 1.5s settle — that is the shape of a button, and widening it to 200 names
    # would just be a second, worse spelling of the terminal input path. Full keys ship as
    # the `input` verb below (hex codepoints, no name vocabulary at all), which is why
    # this list can stay narrow and auditable instead of becoming an allow-everything.
    "allowed_keys": ["Enter", "Escape", "Up", "Down", "Tab", "BSpace", "C-c"],
    # ---- ROUND8 terminal emulation (read side: ANSI capture; write side: `input`) ----
    # How many scrollback lines the FIRST term frame carries. 400 ANSI lines measured
    # 41-45KB on the two live panes (vs 23-32KB with the codes stripped); a per-tick
    # repaint of the visible screen alone is 1.3-3.8KB, which is why the stream sends
    # history once and repaints the screen after that.
    "term_lines": 2000,
    # Hard cap on one term payload. The ANSI text does NOT go through bridge's clean()
    # (that is the function that strips the escape codes), so its 20000-char clip does not
    # apply here and this is the only thing standing between a 100k-line scrollback and
    # the browser. Trimmed from the FRONT: the newest lines are the ones being looked at.
    "term_max_bytes": 1048576,
    # One `sh()` round trip's budget for the term capture (has-session + display-message
    # + up to two capture-panes). Same order as bridge's own 20s capture timeout.
    "term_capture_timeout_s": 20,
    # Seconds between `send-keys` and the capture that comes back with it. claude-code
    # needs a frame to redraw; 0 would echo the screen as it was BEFORE the keystroke,
    # which looks exactly like a dropped key. bridge's kore_keys() uses 1.5s for the same
    # reason, which is unusable at typing speed.
    "input_settle_s": 0.12,
    # ROUND10：`echo: false` 的那条路上，一次 `sh()` 只跑一条 `tmux send-keys` —— 没有
    # settle、没有 display-message、没有 capture-pane。所以它不该共用上面那个按「抓一屏」
    # 定的预算：那个数要覆盖最坏情况下的 has-session + 两次 capture-pane，而这里只有一条
    # 命令，久到 20s 就是对面节点出了别的事，再等下去只会让浏览器那一发白挂着。
    "input_send_timeout_s": 20,
    # Keystroke budget. Separate from `max_per_minute` (20) on purpose: typing is
    # thousands of events an hour and start/stop/send/keys are twenty. Sharing one counter
    # would mean either "typing stops after 20 characters" or "twenty real writes a minute
    # becomes six hundred". Coalesced batches, not raw keys: the browser sends one POST
    # per ~25ms of typing, so 600/min is roughly ten seconds of held-down autorepeat.
    "max_input_per_minute": 2400,
    # Codepoints per batch. Large pastes are chunked client-side and delivered via tmux
    # paste-buffer on the backend, so generous batches avoid artificial stalls/refusals.
    "max_input_codepoints": 16384,
    # The keystroke audit is its own file (state/ccops/input.jsonl) with its own cap, NOT
    # log.jsonl. Reason: `_rate_ok()` counts real writes inside the last 400 audit rows,
    # and keyboard-rate rows would push them out of that window — the rate limit would
    # get LOOSER the faster somebody types. Rotation is a single .1 generation; this file
    # is a keystroke ledger, not an archive.
    "input_log_max_bytes": 8388608,
    # ROUND9 `resize`: the bounds a browser box may ask a far window to become. Not
    # cosmetic limits — they are what keeps a view-fit request from being a resource
    # request: 400x200 is 80k cells, and claude-code redraws all of them. The floor
    # matters as much as the ceiling: a 1x1 window would make the far side unusable for
    # whoever attaches to it next, and the resize outlives this browser tab (tmux flips
    # that window's `window-size` to `manual`).
    "resize_min_cols": 20,
    "resize_max_cols": 400,
    "resize_min_rows": 5,
    "resize_max_rows": 200,
    # Its own minute budget, separate from both `max_per_minute` (20 real writes) and
    # `max_input_per_minute` (600 keystroke batches). A window drag coalesces client-side
    # to one request per ~250ms of quiet, so 60/min is a minute of continuous resizing.
    "max_resize_per_minute": 240,
    # ---- `tap`: the byte stream (tmux control mode), read side ------------------------
    # A capture-pane poll on a tick had visible lag (far read ~21-23ms, but the tick was
    # 1000ms idle / 130ms typing — the lag was the tick, not the node). A control-mode
    # client on the node turns that into one hop (1.2ms byte→driver, measured), and the
    # keys below are all of its budget. The tap is READ-ONLY by construction: it attaches
    # with `tmux -C attach -r` (measured: size-neutral, does not touch the far window) and
    # never issues a command on that connection. Geometry still goes through the `resize`
    # write door, because that is a write.
    # Scrollback in the first paint. Same number and the same reason as `term_lines`:
    # 400 ANSI lines measured 41-45KB on the two live panes.
    "tap_hist_lines": 2000,
    # What one `pull()` may hand back. The byte stream is not clean()ed and not clipped
    # anywhere else, so this is the only thing between `yes` in a pane and the browser.
    # Overflow is NOT truncated in the middle (half an escape sequence corrupts the
    # emulator for good) — the tap drops the backlog and repaints the screen instead.
    "tap_chunk_max_bytes": 1048576,
    # Concurrent taps, i.e. remote `tmux -C` processes this board may hold open at once.
    # Each one is a resident process on somebody else's node: that is the cost the poll
    # tick did not have, and this is the cap on it.
    "tap_max_streams": 32,
    # How long `pull()` waits for the first byte before coming back empty. Not a latency
    # knob (a byte returns the instant it arrives) — it is the heartbeat period: every
    # empty pull writes one `h` line down the pipe, and a reader that has gone away turns
    # that write into a broken pipe. That is the whole liveness mechanism; there is no
    # timer deciding when a tap is stale, because the pipe already knows.
    "tap_pull_wait_s": 2.0,
    "cwd_roots": ["/data", "/root", "/tmp", "/home"],
    "max_message_bytes": 2097152,
    "max_per_minute": 120,
    # A read costs ~20ms on the resident read agent, so this TTL's job is only to collapse
    # the N viewers of ONE pane into one round trip per tick — and the SSE stream polls at
    # ~0.8s, so a TTL at or above that would serve the second viewer a frame that is a whole
    # tick stale. KEEP IN SYNC with dispatch-allowlist.json, which sets this key explicitly
    # and therefore overrides.
    "read_cache_s": 0.5,
    "read_cache_max": 64,
    "roster_ttl_s": 20.0,
    # A cluster sweep is what the dashboard polls, and it carries every session's live state
    # (busy/waiting/idle) — so a long TTL is exactly what makes "需要你" feel laggy. The sweep
    # is cheap on a healthy fleet (parallel fanout, a wedged node only costs its own slot's
    # timeout), so keep this short for a responsive attention signal. KEEP IN SYNC with
    # dispatch-allowlist.json, which overrides.
    "cluster_ttl_s": 6.0,
    # Read-agent timeouts. probe_python "" = whatever interpreter is running us. These bound
    # how long a READ in the resident read agent may take before the parent stops waiting.
    # Must exceed child sh() budget (20s) + _sh_http slack (15s) = 35s.
    "probe_timeout_s": 40.0,
    "chat_probe_timeout_s": 45.0,
    "cluster_probe_timeout_s": 90.0,
    "alive_stale_max_s": 300.0,
    "probe_python": "",
    "send_timeout_s": 300,
    "send_timeout_max_s": 600,
    "job_keep": 200,
    # Write isolation. The resident write agent's own stderr log is capped here.
    "write_agent_log_max_bytes": 1048576,
    "write_agent_pad_s": 60.0,
    "write_timeout_s": 240.0,
    # A keystroke is not a `send`. Must exceed child input/capture budget (20-25s) +
    # _sh_http slack (15s) so a slow node returns a clean error instead of killing the agent.
    "input_timeout_s": 45.0,
    "audit_log_max_bytes": 16777216,
    # Read isolation. Same shape as the write agent's log cap; the slot count bounds reads
    # in flight to the read agent — see `_read_slot()`.
    "read_agent_log_max_bytes": 1048576,
    "read_agent_slots": 8,
    # ---- file-browser WRITES (Phase 2) -----------------------------------------------
    # Each op is gated here AND on the node (the fixed `_FS_WRITE_SCRIPT` re-checks roots +
    # deny on every call). `put_chunk_bytes` is NOT a size cap — uploads are unlimited and
    # sent as many `put` chunks — it is the per-chunk RAW byte budget that keeps the whole
    # `sh -c` command under MAX_ARG_STRLEN (128 KiB for one execve argument; 48 KiB raw ->
    # ~87 KiB base64 argv). KEEP IN SYNC with dispatch-allowlist.json, which sets it
    # explicitly and therefore overrides.
    "fs": {"enabled": True,
           "ops": {"mkdir": True, "rename": True, "delete": True, "put": True},
           "put_chunk_bytes": 49152},
    # Node-side budget for one file write (rmtree of a big tree is the slow case). The
    # parent's write-agent wait (fs_write_timeout_s) must stay above this + _sh_http slack.
    "fs_write_node_timeout_s": 30,
    "fs_write_timeout_s": 60.0,
    # ---- node lifecycle actions (restart / upgrade the agent or board) ----------------
    # Not a new permission boundary — a WB-token holder can already RCE every node via the
    # session write door — so this is the on/off, and the real fence stays the agent token +
    # the server-built FIXED command. KEEP IN SYNC with dispatch-allowlist.json.
    "node_actions": {"enabled": True, "actions": {"restart": True, "upgrade": True}},
}


class KoreOpsError(RuntimeError):
    """A refusal. Surfaced to the caller verbatim — never swallowed into a blank panel."""


_bridge = None


def use_bridge(mod: Any) -> None:
    """Share one bridge instance with the caller.

    bridge keeps per-session threading locks in module globals; two importlib
    copies in one process would each have their own, and two concurrent sends could
    interleave keystrokes into the same pane. server.py hands us state.py's copy.
    """
    global _bridge
    _bridge = mod


def bridge():
    global _bridge
    if _bridge is None:
        spec = importlib.util.spec_from_file_location("koreops_bridge", KORE_BRIDGE)
        mod = importlib.util.module_from_spec(spec)
        sys.modules["koreops_bridge"] = mod
        spec.loader.exec_module(mod)
        _bridge = mod
    return _bridge


_agent_mod = None


def agent_mod():
    """Load kore-agent.py as a library, for `local` mode's in-process PaneTap only."""
    global _agent_mod
    if _agent_mod is None:
        spec = importlib.util.spec_from_file_location("koreops_agent", KORE_AGENT)
        mod = importlib.util.module_from_spec(spec)
        sys.modules["koreops_agent"] = mod
        spec.loader.exec_module(mod)
        _agent_mod = mod
    return _agent_mod


# ------------------------------------------------------------------------ policy


_POLICY_CACHE_MU = threading.Lock()
_POLICY_CACHE_TTL_S = 2.0
# (allowlist_path, monotonic_ts, stat_sig_or_none, policy_dict)
_POLICY_CACHE: tuple[str, float, tuple[int, int] | None, dict[str, Any]] | None = None


def _policy_copy(pol: dict[str, Any]) -> dict[str, Any]:
    out = dict(pol)
    if isinstance(pol.get("verbs"), dict):
        out["verbs"] = dict(pol["verbs"])
    return out


def policy() -> dict[str, Any]:
    """Merge the allowlist's `kore` section over the defaults. Missing file = defaults.

    Cached for 2.0s under `_POLICY_CACHE_MU` BEFORE calling `os.stat(path)` so hot paths
    (keystrokes, reads, audits) incur zero GPFS/NFS stat syscalls inside the TTL window.
    """
    global _POLICY_CACHE
    path = ALLOWLIST
    now = time.monotonic()

    with _POLICY_CACHE_MU:
        cached = _POLICY_CACHE
        if (
            cached is not None
            and cached[0] == path
            and (now - cached[1]) < _POLICY_CACHE_TTL_S
        ):
            return _policy_copy(cached[3])

    stat_sig: tuple[int, int] | None = None
    try:
        st = os.stat(path)
        stat_sig = (st.st_mtime_ns, st.st_size)
    except OSError:
        stat_sig = None

    with _POLICY_CACHE_MU:
        cached = _POLICY_CACHE
        if cached is not None and cached[0] == path and cached[2] == stat_sig:
            _POLICY_CACHE = (path, now, stat_sig, cached[3])
            return _policy_copy(cached[3])

    out = dict(DEFAULT_POLICY)
    loaded_ok = True
    try:
        with open(path, encoding="utf-8") as f:
            cfg = json.load(f)
        if not isinstance(cfg, dict):
            raise ValueError("allowlist root must be a JSON object")
        section = cfg.get("kore")
        if isinstance(section, dict):
            for k, v in section.items():
                if not k.startswith("_"):
                    out[k] = v
    except FileNotFoundError:
        pass
    except (OSError, ValueError, TypeError, AttributeError):
        loaded_ok = False
        with _POLICY_CACHE_MU:
            cached = _POLICY_CACHE
            if cached is not None and cached[0] == path:
                _POLICY_CACHE = (path, now, cached[2], cached[3])
                return _policy_copy(cached[3])
    verbs = dict(DEFAULT_POLICY["verbs"])
    raw_verbs = out.get("verbs")
    if isinstance(raw_verbs, dict):
        verbs.update(raw_verbs)
    out["verbs"] = verbs
    if loaded_ok:
        with _POLICY_CACHE_MU:
            _POLICY_CACHE = (path, now, stat_sig, _policy_copy(out))
    return out


# ------------------------------------------------------------------------- audit

_AUDIT_MU = threading.Lock()


def _audit(record: dict[str, Any]) -> dict[str, Any]:
    try:
        cap = max(65536, int(policy().get("audit_log_max_bytes", 16777216) or 16777216))
    except Exception:  # noqa: BLE001
        cap = 16777216
    line = json.dumps(record, ensure_ascii=False) + "\n"
    with _AUDIT_MU:
        os.makedirs(AUDIT_DIR, exist_ok=True)
        try:
            if os.path.getsize(AUDIT_LOG) > cap:
                os.replace(AUDIT_LOG, AUDIT_LOG + ".1")
        except OSError:
            pass
        with open(AUDIT_LOG, "a", encoding="utf-8") as f:
            f.write(line)
    return record


def read_audit(limit: int = 20) -> list[dict[str, Any]]:
    """Tail-seek the last *limit* JSONL rows from AUDIT_LOG without reading the whole file."""
    lim = int(limit or 0)
    if lim <= 0:
        return []
    try:
        with open(AUDIT_LOG, "rb") as f:
            f.seek(0, os.SEEK_END)
            pos = f.tell()
            if pos == 0:
                return []
            chunk_size = 8192
            buf = b""
            nl_count = 0
            while pos > 0 and nl_count <= lim:
                read_sz = min(chunk_size, pos)
                pos -= read_sz
                f.seek(pos)
                piece = f.read(read_sz)
                buf = piece + buf
                nl_count += piece.count(b"\n")
    except FileNotFoundError:
        return []
    raw_lines = [ln for ln in buf.splitlines() if ln.strip()]
    out: list[dict[str, Any]] = []
    for raw_ln in raw_lines[-lim:]:
        try:
            out.append(json.loads(raw_ln.decode("utf-8", "replace")))
        except json.JSONDecodeError:
            continue
    return out


_write_hits: list[float] = []
_write_rate_mu = threading.Lock()


def _rate_ok(max_per_minute: int) -> tuple[bool, int]:
    """Lock-protected monotonic in-memory 60s sliding window shared by submit() and chat_* writes."""
    now = time.monotonic()
    with _write_rate_mu:
        _write_hits[:] = [t for t in _write_hits if now - t < 60.0]
        n = len(_write_hits)
        if n >= max_per_minute:
            return False, n
        _write_hits.append(now)
        return True, n


# ------------------------------------------------------------- read isolation
#
# The node-touching work runs in resident CHILD processes, not in the dashboard. The
# containment argument is simple: a child that crashes (a wedged subprocess, a far node
# that hangs an HTTP call, a segfault in anything it links) is an exit code for the parent
# to read, not a dead board. The parent sees EOF, fails the reads in flight with a reason,
# and the next read builds generation N+1. The board is never restarted.
#
# Why two agents, not one:
#   * the read agent and the write agent are DIFFERENT processes with their own locks and
#     their own generation counters, so killing either one leaves the other serving (that
#     is asserted, not asserted-by-comment: see m45/m46);
#   * `_read_dispatch()` still enumerates five read kinds explicitly and still never does
#     getattr(br, kind) — a child that can be told which function to call is a new hole,
#     not a fix.
#
# The one-shot `koreops.py probe --kind …` verb survives as a HAND-RUN DIAGNOSTIC (it runs
# one read in a throwaway child, without touching the board's agent at all) and it shares
# `_read_dispatch()` with the resident path, so it cannot rot into a second, divergent
# implementation of the same five reads.

PROBE_SENTINEL = "<<<KOREOPS-PROBE>>>"
"""A child can print log noise on stdout, so the child prefixes its one real answer and
the parent reads only that line. Without this, one stray stdout line becomes a parse error
and the panel goes blank for a reason that has nothing to do with the read."""

_PROBE_KINDS = ("roster-registry", "roster-cluster", "alive", "read", "status", "unmanaged",
                "fs", "chat", "windows", "panes")
"""Reads only, and an explicit list rather than "any bridge attribute" — a child
that can be told which function to call is a new hole, not a fix.

`start` / `stop` / `send` / `keys` are NOT here and never will be. Reads and writes have
different correctness requirements and so they get different agents:

  * WRITES must be resident: bridge keeps a per-session threading lock in module
    globals (`use_bridge`), so two processes each get their own copy and two concurrent
    sends to one pane would stop being serialized. For writes, residency is CORRECTNESS.
  * READS (`kore_read` / `kore_status` / `kore_cluster` / `kore_list` / `alive_ips`) take no
    session lock at all, so for reads residency is purely crash containment plus latency.

Keeping them in two agents rather than one is what makes "a read that crashes cannot cost
a write" a structural fact instead of a hope: the write agent is a different pid, holding
different locks, counting its own generations."""


def _read_slot() -> threading.Semaphore:
    """Bound on reads in flight to the read agent.

    The resident agent answers one thread per request, so this caps how many a
    ThreadingHTTPServer with many panes open can have in flight at once — eight concurrent
    captures queue behind each other for ~20ms apiece instead of growing threads without
    limit in the child. Rebuilt when the operator changes the number, which is why this is
    a function."""
    global _read_slots
    n = max(1, int(policy().get("read_agent_slots", 8) or 8))
    with _read_slots_mu:
        if _read_slots is None or _read_slots[0] != n:
            _read_slots = (n, threading.Semaphore(n))
        return _read_slots[1]


_read_slots: tuple[int, threading.Semaphore] | None = None
_read_slots_mu = threading.Lock()


def _resolve_reverse_proxy_url() -> str:
    """Resolve the server's loopback internal reverse-agent proxy URL."""
    env_url = (os.environ.get("KORE_REVERSE_PROXY_URL") or "").strip().rstrip("/")
    if env_url:
        return env_url
    try:
        uid = os.getuid()
    except AttributeError:
        uid = 0
    rt_dir = (os.environ.get("KORE_RUNTIME_DIR") or "").strip() or os.path.join(
        tempfile.gettempdir(), f"kore-{uid}"
    )
    url_file = os.path.join(os.path.abspath(os.path.expanduser(rt_dir)), "reverse_proxy.url")
    try:
        with open(url_file, encoding="utf-8") as fh:
            val = fh.read().strip().rstrip("/")
        if val.startswith(("http://127.0.0.1:", "http://[::1]:", "http://localhost:")):
            return val
    except OSError:
        pass
    return ""


def _canonical_pty_runtime_dir() -> str:
    """Resolve the single canonical PtyDaemon runtime directory (no split-brain)."""
    pkg_parent = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    if pkg_parent not in sys.path:
        sys.path.insert(0, pkg_parent)
    raw_rt = (os.environ.get("KORE_RUNTIME_DIR") or "").strip() or None
    try:
        from kore.backends import native_pty as _npty  # noqa: PLC0415
        if hasattr(_npty, "default_pty_socket_path"):
            return os.path.dirname(_npty.default_pty_socket_path(raw_rt))
    except Exception:  # noqa: BLE001
        pass
    try:
        from kore import node_runtime as _nr  # noqa: PLC0415
        return _nr.runtime_dir()
    except Exception:  # noqa: BLE001
        pass
    if raw_rt:
        return os.path.abspath(os.path.expanduser(raw_rt))
    try:
        uid = os.getuid()
    except AttributeError:
        uid = 0
    return os.path.join(tempfile.gettempdir(), f"kore-{uid}")


def _child_env() -> dict[str, str]:
    """Environment inherited by every resident-agent child — parent env + reverse proxy URL."""
    env = dict(os.environ)
    if not env.get("KORE_REVERSE_PROXY_URL"):
        rp = _resolve_reverse_proxy_url()
        if rp:
            env["KORE_REVERSE_PROXY_URL"] = rp
    return env


def _probe_python() -> str:
    """Interpreter for the child. Defaults to whatever is running us; `kore.probe_python`
    in the allowlist overrides."""
    return str(policy().get("probe_python") or sys.executable or "python3")


def _probe_timeout(kind: str) -> float:
    pol = policy()
    if kind == "roster-cluster":
        # A cluster sweep pays a long timeout per wedged node, serially in the worst
        # case, so it cannot share the registry scan's budget.
        return max(5.0, float(pol.get("cluster_probe_timeout_s", 90.0)))
    if kind == "fs":
        # Node-side budget (fs_timeout_s, 10s) + the /exec HTTP slack _sh_http adds (15s) + margin.
        child_budget = float(pol.get("fs_timeout_s", 10.0)) + 20.0
        return max(5.0, float(pol.get("fs_probe_timeout_s", 30.0)), child_budget)
    if kind == "chat":
        # Chat read ops call _runtime_call(..., 25) + _sh_http slack (15s) = 40s worst case.
        return max(5.0, float(pol.get("chat_probe_timeout_s", 45.0)), 45.0)
    # read / status / windows / panes / unmanaged / alive / roster-registry:
    # Must exceed child term_capture_timeout_s (20s) + _sh_http slack (15s) = 35s.
    child_budget = float(pol.get("term_capture_timeout_s", 20.0)) + 20.0
    return max(5.0, float(pol.get("probe_timeout_s", 40.0)), child_budget)


def _name_label(name: Any) -> str:
    """A refused session name, in a form that is safe to put in JSON and on a page."""
    s = "" if name is None else str(name)
    return "".join(c if c.isascii() and (c.isalnum() or c in "._-") else "?"
                   for c in s[:32])


def _roster_keep(sessions: Any, out: dict[str, Any]) -> list[Any]:
    """Keep the rows whose session name matches NAME_RE; count and name the rest.

    These names are not ours. bridge builds them by splitting `tmux ls` output on ':'
    (`kore_list`), so whatever anyone can name a tmux session on any node in the cluster
    arrives here as a string — spaces, quotes, `$(…)`, control bytes. One consumer
    downstream interpolates the name into a shell command unquoted (`_term_cmd`), and the
    thing that currently stops a bad one is bridge's `norm_name()`, i.e. a check in a
    different file that a future caller can forget to go through. A roster row is also a
    label on the page and the argument a client POSTs back, so the cheap fix is to drop
    the row at the boundary rather than ask every consumer to re-validate.

    Dropping them SILENTLY would be the wrong kind of quiet — an operator whose session
    is missing from the board has to be able to see that it was dropped, and why. So the
    count and a sanitized form of each refused name ride along in the answer.

    The rule is koreops's NAME_RE, deliberately the same one `_validate()` applies to
    writes, which is stricter than bridge's SESSION_NAME_RE on length (48 vs 64): a
    49-character session used to be readable but never writable, and one rule for "a
    session name this board will handle" is simpler than two that disagree.
    """
    kept, bad = [], []
    for s in sessions or []:
        nm = s.get("name") if isinstance(s, dict) else None
        if isinstance(nm, str) and NAME_RE.match(nm):
            kept.append(s)
        else:
            bad.append(_name_label(nm))
    out["skipped_names"] = bad
    out["skipped_name_count"] = len(bad)
    return kept


def _roster_raw(scan: str, br: Any) -> dict[str, Any]:
    """The node-touching half of `roster()`. Runs ONLY inside a read-agent child — the
    board process never calls this, which is the whole point. Post-processing (protected /
    writable / sort) stays in the parent: policy decisions do not belong in a process that
    is expected to die."""
    out: dict[str, Any] = {"sessions": [], "unreachable_nodes": [],
                           "nodes": [], "scanned_nodes": [],
                           "skipped_names": [], "skipped_name_count": 0}
    out["nodes"] = br.kore_cluster().get("nodes", [])
    if scan == "registry":
        r = br.kore_list(None, True)
        out["sessions"] = _roster_keep(r.get("sessions", []), out)
        out["unreachable_nodes"] = r.get("unreachable_nodes") or []
        out["scanned_nodes"] = sorted({s.get("node_ip") for s in out["sessions"]})
        return out
    ips = br.alive_ips()
    out["scanned_nodes"] = ips

    def one(ip: str) -> dict[str, Any]:
        try:
            return br.kore_list(ip, True)
        except Exception as exc:  # noqa: BLE001 - one bad node, not the sweep
            return {"unreachable_nodes": [ip], "sessions": [],
                    "error": f"{type(exc).__name__}: {exc}"}

    with ThreadPoolExecutor(max_workers=max(1, min(8, len(ips)))) as pool:
        for r in pool.map(one, ips):
            out["sessions"].extend(r.get("sessions") or [])
            out["unreachable_nodes"].extend(r.get("unreachable_nodes") or [])
    out["sessions"] = _roster_keep(out["sessions"], out)
    return out


_TERM_G = "<<<KORE-GEOM>>>"
_TERM_H = "<<<KORE-HIST>>>"
_TERM_S = "<<<KORE-SCREEN>>>"
"""Section markers for the one-shell-command term capture.

Three facts have to come back together or the emulation is wrong: the geometry (xterm
must be resized to the far side's cols/rows before a row-addressed repaint lands), the
cursor (a terminal without a cursor is a screenshot), and the bytes. Asking for them in
three `sh()` calls would be three round trips AND three different moments in time —
the cursor would belong to a screen that no longer exists. One command, one moment.

Markers rather than JSON because the producer is `tmux` and `printf`, not a program that
could serialize. They are printed on their own line; a pane whose own output contains one
of these strings would confuse the parser, which is why they are this ugly."""


def _window_arg(params: dict[str, Any]) -> int | None:
    """An optional tmux WINDOW index from caller params, validated to a small non-negative
    int. Kept as its own field (never folded into the session NAME, which forbids ':') so it
    can be interpolated as ':<n>' after a NAME_RE-checked name and still be shell-safe."""
    w = params.get("window")
    if w is None or w == "":
        return None
    try:
        w = int(w)
    except (TypeError, ValueError):
        raise KoreOpsError(f"refused: window {w!r} must be an integer") from None
    if not (0 <= w < 1000):
        raise KoreOpsError(f"refused: window {w!r} out of range [0, 1000)")
    return w


def _pane_arg(params: dict[str, Any]) -> int | None:
    """An optional tmux PANE index (within a window), validated like `_window_arg`. Only
    meaningful together with a window; honored by the caller only when window is set."""
    p = params.get("pane")
    if p is None or p == "":
        return None
    try:
        p = int(p)
    except (TypeError, ValueError):
        raise KoreOpsError(f"refused: pane {p!r} must be an integer") from None
    if not (0 <= p < 1000):
        raise KoreOpsError(f"refused: pane {p!r} out of range [0, 1000)")
    return p


def _tgt(name: str, window: int | None, pane: int | None = None) -> str:
    """tmux target: '<session>' | '<session>:<window>' | '<session>:<window>.<pane>'. All parts
    are validated ints, so `%d`-style interpolation keeps the target shell-safe. A pane without
    a window is ignored (a pane index needs a window to address)."""
    if window is None:
        return name
    t = f"{name}:{int(window)}"
    if pane is not None:
        t += f".{int(pane)}"
    return t


def _term_cmd(name: str, lines: int, screen_only: bool, settle: str = "", window: int | None = None, pane: int | None = None) -> str:
    """The shell command for one term capture. `name` goes in UNQUOTED, so it is checked
    here too, not only upstream (2026-10-12: upstream is `norm_name()` in a frozen file
    one import away; a check at the point of interpolation cannot be bypassed by a new
    caller that forgets it. NAME_RE is the same rule writes use).

    `has-session` first, with `&&` rather than `;`: a dead session must produce NO geometry
    section (so the parser can say "not found" instead of inventing an 80x24 blank screen)
    and, when `settle` carries a `send-keys`, must not type into whatever takes that name
    next. Keystrokes and capture share this function so an input echo cannot drift from a
    stream frame — the same two captures, parsed by the same parser."""
    if not _is_valid_name(name):
        raise KoreOpsError(f"refused: session name {name!r} must match {NAME_RE.pattern}")
    tgt = _tgt(name, window, pane)  # '<session>[:<window>[.<pane>]]' (parts pre-validated)
    fmt = ("#{pane_width} #{pane_height} #{history_size} #{cursor_x} #{cursor_y} "
           "#{cursor_flag} #{alternate_on} #{pane_in_mode}")
    hist = "" if screen_only else (
        f"printf '%s\\n' '{_TERM_H}'; tmux capture-pane -e -p -t {tgt} -S -{lines} -E -1; ")
    # has-session still checks the SESSION (a window index alone can't name a session); the
    # per-window target only scopes display-message / capture-pane to that window's pane.
    return (f"tmux has-session -t {name} 2>/dev/null && {{ {settle}"
            f"printf '%s\\n' '{_TERM_G}'; tmux display-message -p -t {tgt} '{fmt}'; "
            f"{hist}"
            f"printf '%s\\n' '{_TERM_S}'; tmux capture-pane -e -p -t {tgt} -S 0 -E -; }}")


def _term_section(out: str, marker: str) -> str | None:
    """Text after `marker`'s line, up to the next marker line. None when absent."""
    lines = out.split("\n")
    try:
        i = lines.index(marker)
    except ValueError:
        return None
    end = len(lines)
    for j in range(i + 1, len(lines)):
        if lines[j] in (_TERM_G, _TERM_H, _TERM_S):
            end = j
            break
    return "\n".join(lines[i + 1:end])


def _term_parse(br: Any, node_ip: str, name: str, out: str, stderr: str,
                screen_only: bool, max_bytes: int) -> dict[str, Any]:
    """Turn one capture's stdout into the frame payload. Runs in a CHILD (read agent or
    write agent), which is why it takes `br` instead of importing bridge itself."""
    geom = _term_section(out, _TERM_G)
    if geom is None:
        return {"ok": False, "name": name,
                "error": f"session {name!r} not found on {node_ip}"
                         + (f" (tmux said: {stderr.strip()[:200]})" if stderr.strip() else "")}
    parts = geom.strip().split()
    if len(parts) != 8 or not all(p.lstrip("-").isdigit() for p in parts):
        return {"ok": False, "name": name,
                "error": f"tmux geometry came back unreadable: {geom.strip()[:200]!r}"}
    cols, rows, hist_size, cx, cy, cvis, alt, in_mode = (int(p) for p in parts)
    screen = _term_section(out, _TERM_S) or ""
    # tmux returns the visible pane as exactly `rows` lines (verified on both live panes:
    # 24 rows -> 24 lines, 36 -> 36). Padding anyway, because the whole repaint protocol
    # assumes it: the client writes row i of the frame at absolute row i+1, so a frame
    # that is short by one line would leave the bottom row of the viewport stale forever.
    srows = screen.split("\n")
    while srows and srows[-1] == "":
        srows.pop()
    srows = (srows + [""] * rows)[:rows]
    screen = "\n".join(srows)
    history = "" if screen_only else (_term_section(out, _TERM_H) or "")
    if alt and history:
        # The alternate screen (vim / less / anything that asked for 1049h) has no
        # scrollback of its own: `-S -400` would hand back the MAIN buffer's history,
        # which is unrelated text that happens to be behind the current screen. Showing
        # it above the pane would be a lie that looks like a feature.
        history = ""
    text = (history.rstrip("\n") + "\n" + screen) if history.strip() else screen
    raw = len(text.encode("utf-8"))
    clipped = 0
    if raw > max_bytes:
        # From the front: the newest lines are the ones somebody is looking at. Cut on a
        # line boundary so the first surviving line cannot start mid escape sequence.
        keep = text.encode("utf-8")[-max_bytes:].decode("utf-8", "ignore")
        text = keep.split("\n", 1)[1] if "\n" in keep else keep
        clipped = raw - len(text.encode("utf-8"))
    plain = br.clean(screen)
    return {"ok": True, "name": name, "state": br.pane_state(plain),
            "output": text, "ansi": True, "screen_only": bool(screen_only),
            "cols": cols, "rows": rows, "history_size": hist_size,
            "cursor_x": cx, "cursor_y": cy, "cursor_vis": bool(cvis),
            "alt": bool(alt), "in_mode": bool(in_mode),
            "bytes": len(text.encode("utf-8")), "clipped_bytes": clipped,
            "screen_bytes": len(screen.encode("utf-8"))}


def _term_read(br: Any, node_ip: str, name: str, lines: int,
               screen_only: bool, window: int | None = None, pane: int | None = None) -> dict[str, Any]:
    """`capture-pane -e` — the same read as `kore_read`, with the escape codes LEFT IN.

    ROUND8's whole premise: `kore_read` runs the capture through bridge's `clean()`, which
    deletes exactly the bytes a terminal emulator needs (colour, box drawing attributes,
    cursor addressing). Stripping them is right for a `<pre>` snapshot and fatal for
    xterm.js, so the ANSI path is a separate read KIND rather than a flag inside kore_read —
    `kore-bridge.py` is frozen, and this composes its primitives instead of editing it.

    Read-only by construction: the command it builds is `has-session` + `display-message`
    + `capture-pane`. No `send-keys`, no `kill-session`, nothing that takes the session
    lock — reads do not serialize against each other and never have."""
    br.validate_ip(node_ip)
    full = br.norm_name(name)
    pol = policy()
    if window is None and pane is None:
        try:
            from kore.backends.router import default_router  # noqa: PLC0415
            pty_res = default_router.read_pty(
                br, node_ip, full, lines=max(1, min(2000, lines)),
                ansi=True, screen=bool(screen_only),
                max_bytes=int(pol.get("term_max_bytes", 262144)),
            )
            if pty_res is not None:
                text = str(pty_res.get("text") or "")
                cols = int(pty_res.get("cols") or 120)
                rows = int(pty_res.get("rows") or 36)
                cx_val = pty_res.get("cursor_x")
                cy_val = pty_res.get("cursor_y")
                cx = max(0, min(cols - 1, int(cx_val))) if isinstance(cx_val, int) else 0
                cy = max(0, min(rows - 1, int(cy_val))) if isinstance(cy_val, int) else max(0, min(rows - 1, text.count("\n")))
                cvis = bool(pty_res.get("cursor_vis", True))
                alt = bool(pty_res.get("alt", False))
                return {
                    "ok": True,
                    "name": full,
                    "node_ip": node_ip,
                    "runtime": "native-pty",
                    "state": (
                        "dormant"
                        if str(pty_res.get("status") or "").strip().lower() == "dormant"
                        else ("idle" if pty_res.get("status") == "running" else "dead")
                    ),
                    "output": text,
                    "cols": cols,
                    "rows": rows,
                    "cursor_x": cx,
                    "cursor_y": cy,
                    "cursor_vis": cvis,
                    "alt": alt,
                    "cx": cx,
                    "cy": cy,
                    "cvis": cvis,
                    "screen_only": screen_only,
                }
        except Exception:  # noqa: BLE001 - fall through to tmux
            pass
    r = br.sh(node_ip, _term_cmd(full, max(1, min(2000, lines)), screen_only, window=window, pane=pane),
              int(pol.get("term_capture_timeout_s", 20)))
    return _term_parse(br, node_ip, full, r.get("stdout") or "", r.get("stderr") or "",
                       screen_only, int(pol.get("term_max_bytes", 262144)))


# ------------------------------------------------------------- file browser (read-only)
#
# The file-browser window lists directories and reads files on a node. Everything that
# touches the file system runs ON THE NODE inside one FIXED Python program (`_FS_SCRIPT`),
# reached through the same `br.sh()` chokepoint as every other read and from inside the
# resident read agent (kind "fs"), so a hung NFS mount costs one read, never the board.
#
# User input (the path, flags) never becomes shell or Python source: it travels as ONE
# base64-encoded JSON argv element, shlex-quoted. The policy (roots, deny list) is enforced
# by the script itself, after os.path.realpath, because only the node knows what a symlink
# there really points at. Roots are recomputed on the node on every call — nothing the
# client sends can widen them.

_FS_SENTINEL = "<<<KORE-FS>>>"
_FS_OPS = ("roots", "list", "read", "readb")

_FS_SCRIPT = r'''
import base64, heapq, json, os, re, stat, subprocess, sys
CAP_ENTRIES = 2000
SCAN_CAP = 20000
CAP_BYTES = 512 * 1024
SNIFF = 8192
def u(s):
    if isinstance(s, bytes):
        return s.decode("utf-8", "replace")
    return s.encode("utf-8", "surrogateescape").decode("utf-8", "replace")
def out(o):
    sys.stdout.write("<<<KORE-FS>>>" + json.dumps(o, ensure_ascii=True) + "\n")
    sys.stdout.flush()
    sys.exit(0)
def refuse(m):
    out({"ok": False, "refused": m})
def err(m):
    out({"ok": False, "error": m})
try:
    A = json.loads(base64.b64decode(sys.argv[1]).decode("utf-8"))
    assert isinstance(A, dict)
except Exception:
    refuse("参数无法解析")
def under(p, base):
    b = base.rstrip("/") or "/"
    return p.startswith("/") if b == "/" else (p == b or p.startswith(b + "/"))
def homes():
    hs = [os.environ.get("HOME") or ""]
    try:
        import pwd
        hs.append(pwd.getpwuid(os.getuid()).pw_dir)
    except Exception:
        pass
    return [h for h in dict.fromkeys(hs) if h.startswith("/")]
def env_paths(name):
    return [os.path.normpath(x) for x in (os.environ.get(name) or "").split(os.pathsep) if x.startswith("/")]
EXTRA_ROOTS = env_paths("KORE_FS_ROOTS")
# A deny list that silently drops an entry denies less than its owner thinks. Any non-absolute
# entry in KORE_FS_DENY / KORE_FS_ROOTS makes the whole browser refuse (fail closed) until fixed.
BAD_FS_ENV = [x for n in ("KORE_FS_DENY", "KORE_FS_ROOTS")
              for x in (os.environ.get(n) or "").split(os.pathsep) if x and not x.startswith("/")]
SYS_DIRS = ("/proc", "/sys", "/dev")
SECRET_DIRS = []
for h in homes() + EXTRA_ROOTS:
    for d in (".ssh", ".kore", ".cc-bridge-dsh", ".gnupg", ".aws"):
        p = os.path.join(h, d)
        SECRET_DIRS += [os.path.normpath(p), os.path.realpath(p)]
for p in env_paths("KORE_FS_DENY"):
    SECRET_DIRS += [p, os.path.realpath(p)]
DENY_FILES = set()
_raw_deny_extra = A.get("deny_extra")
if isinstance(_raw_deny_extra, list):
    for f in _raw_deny_extra:
        if isinstance(f, str) and f.startswith("/"):
            DENY_FILES.update((os.path.normpath(f), os.path.realpath(f)))
SECRET_NAME = re.compile(r"^(id_(rsa|dsa|ecdsa|ed25519).*|.*\.pem|.*\.key|\.?[A-Za-z0-9_-]*\.token"
                         r"|\.netrc|\.git-credentials|\.pgpass)$")
SECRET_DIR_NAMES = (".ssh", ".kore", ".cc-bridge-dsh", ".gnupg", ".aws")
def denied(p):
    for b in SYS_DIRS:
        if under(p, b):
            return "系统目录 /proc、/sys、/dev 不允许浏览"
    for b in SECRET_DIRS:
        if under(p, b):
            return "这个目录存放密钥或凭据（~/.ssh、~/.kore 等），不允许浏览"
    # Match secret directory names unconditionally at any depth (home, session cwds, cwd_roots).
    if any(c in SECRET_DIR_NAMES for c in p.split("/")):
        return "这个目录存放密钥或凭据（.ssh、.kore 等），不允许浏览"
    if p in DENY_FILES or SECRET_NAME.match(os.path.basename(p)):
        return "疑似密钥或令牌文件，不允许读取"
    return None
def roots():
    pre = A.get("prefix") or ""
    found = []
    if isinstance(pre, str) and pre:
        try:
            r = subprocess.run(["tmux", "list-sessions", "-F", "#{session_name}\t#{pane_current_path}"],
                               stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=5)
            for ln in r.stdout.decode("utf-8", "surrogateescape").splitlines():
                nm, _, path = ln.partition("\t")
                if nm.startswith(pre) and path.startswith("/"):
                    found.append((nm[len(pre):], path))
        except Exception:
            pass
    h = homes()
    if h:
        found.append((None, h[0]))
    found += [("", x) for x in EXTRA_ROOTS]      # KORE_FS_ROOTS, set on the node itself
    # cwd-pick scenario (new-session directory picker): also offer cwd_roots, the SAME range
    # `start` accepts for a session cwd — so "a directory you can browse to" matches "a cwd
    # you can create". File-manager browsing does NOT set this, so its sandbox is unchanged;
    # denied() still blocks key dirs (~/.ssh, ~/.kore) and /proc here too.
    if A.get("cwd_pick"):
        for c in (A.get("cwd_roots") or []):
            if isinstance(c, str) and c.startswith("/"):
                found.append(("", c))   # "" = a cwd_root (labelled by its path, not 主目录)
    res, seen = [], set()
    for nm, path in found:
        rp = os.path.realpath(path)
        if rp in seen or rp == "/" or denied(rp) or not os.path.isdir(rp):
            continue
        seen.add(rp)
        label = "主目录" if nm is None else (rp if nm == "" else nm + " · " + (os.path.basename(rp) or rp))
        res.append({"id": u(rp), "label": u(label), "path": u(rp), "_raw": rp})
    return res
def resolve(raw):
    if not isinstance(raw, str) or not raw.startswith("/") or "\x00" in raw or len(raw) > 4096:
        refuse("路径必须是绝对路径")
    rp = os.path.realpath(raw)
    for c in (os.path.normpath(raw), rp):
        why = denied(c)
        if why:
            refuse(why)
    R = roots()
    hits = [r["_raw"] for r in R if os.path.commonpath([r["_raw"], rp]) == r["_raw"]]
    if not hits:
        refuse("这个路径不在任何 session 的工作目录或主目录之下")
    return rp, max(hits, key=len), set(r["_raw"] for r in R)
def stat_or_err(rp):
    try:
        return os.stat(rp)
    except FileNotFoundError:
        err("路径不存在：" + u(rp))
    except PermissionError:
        err("没有权限访问：" + u(rp))
    except OSError as e:
        err("无法访问 " + u(rp) + "：" + u(e.strerror or str(e)))
def kind_of(mode):
    if stat.S_ISDIR(mode):
        return "dir"
    if stat.S_ISREG(mode):
        return "file"
    return "other"
def nkey(n):
    return [int(t) if i % 2 else t.casefold() for i, t in enumerate(re.split(r"(\d+)", n))]
def do_list():
    rp, root, rootset = resolve(A.get("path"))
    st = stat_or_err(rp)
    if not stat.S_ISDIR(st.st_mode):
        err("不是目录：" + u(rp))
    hidden = bool(A.get("hidden"))
    items = []
    scanned = 0
    total_matched = 0
    scan_truncated = False
    sort_key = lambda t: (t[0], t[1], t[2])
    try:
        with os.scandir(rp) as it:
            for e in it:
                if scanned >= SCAN_CAP:
                    scan_truncated = True
                    break
                scanned += 1
                n = e.name
                if not hidden and n.startswith("."):
                    continue
                full_p = os.path.join(rp, n)
                if denied(full_p):
                    continue
                try:
                    is_link = e.is_symlink()
                except OSError:
                    is_link = False
                if is_link:
                    try:
                        if denied(os.path.realpath(full_p)):
                            continue
                    except OSError:
                        continue
                    try:
                        isd = e.is_dir(follow_symlinks=True)
                    except OSError:
                        isd = False
                else:
                    try:
                        isd = e.is_dir(follow_symlinks=False)
                    except OSError:
                        isd = False
                total_matched += 1
                items.append((0 if isd else 1, nkey(n), n, e, is_link))
                if len(items) >= CAP_ENTRIES * 2:
                    items = heapq.nsmallest(CAP_ENTRIES, items, key=sort_key)
    except PermissionError:
        err("没有权限读取目录：" + u(rp))
    except OSError as e:
        err("无法读取目录 " + u(rp) + "：" + u(e.strerror or str(e)))
    top = heapq.nsmallest(CAP_ENTRIES, items, key=sort_key)
    entries = []
    for _rank, _k, n, e, link in top:
        d = {"name": u(n)}
        try:
            lst = e.stat(follow_symlinks=False)
        except OSError:
            lst = None
        st2 = lst
        if link:
            full_p = os.path.join(rp, n)
            try:
                if denied(os.path.realpath(full_p)):
                    continue
            except OSError:
                continue
            try:
                d["target"] = u(os.readlink(full_p))
            except OSError:
                d["target"] = ""
            try:
                st2 = e.stat()
                d["kind"] = kind_of(st2.st_mode)
            except OSError:
                st2 = lst
                d["kind"] = "link"
                d["broken"] = True
        else:
            d["kind"] = kind_of(lst.st_mode) if lst else "other"
        d["size"] = int(st2.st_size) if st2 else 0
        d["mtime"] = float(st2.st_mtime) if st2 else 0.0
        entries.append(d)
    out({"ok": True, "path": u(rp), "parent": None if rp in rootset else u(os.path.dirname(rp)),
         "root": u(root), "entries": entries, "truncated": scan_truncated or total_matched > CAP_ENTRIES})
def decode(b):
    t = b.decode("utf-8", "replace")
    bad = t.count("\ufffd")
    if bad > max(4, len(t) // 100):
        t2 = b.decode("gb18030", "replace")
        b2 = t2.count("\ufffd")
        # gb18030 maps almost any high-byte noise to some hanzi, so it only wins when the
        # file decodes (nearly) cleanly — otherwise the utf-8 error count decides "binary".
        if b2 < bad and b2 <= len(t2) // 200:
            t, bad = t2, b2
    return t, bad
def open_reg_ro(rp):
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
    try:
        fd = os.open(rp, flags)
    except FileNotFoundError:
        err("路径不存在：" + u(rp))
    except PermissionError:
        err("没有权限读取：" + u(rp))
    except OSError as e:
        err("无法读取 " + u(rp) + "：" + u(e.strerror or str(e)))
    try:
        fst = os.fstat(fd)
        if stat.S_ISDIR(fst.st_mode):
            os.close(fd)
            err("这是目录，不是文件：" + u(rp))
        if not stat.S_ISREG(fst.st_mode):
            os.close(fd)
            err("不是普通文件：" + u(rp))
        return os.fdopen(fd, "rb"), fst
    except SystemExit:
        raise
    except Exception:
        try:
            os.close(fd)
        except OSError:
            pass
        raise
def do_read():
    rp, _root, _rs = resolve(A.get("path"))
    tail = A.get("tail")
    try:
        f, fst = open_reg_ro(rp)
        with f:
            size = fst.st_size
            head = f.read(SNIFF)
            if tail is None:
                f.seek(0)
                data = f.read(CAP_BYTES)
                truncated = size > CAP_BYTES
            else:
                start = max(0, size - CAP_BYTES)
                f.seek(start)
                data = f.read(CAP_BYTES)
                truncated = start > 0
                if start > 0 and b"\n" in data:
                    data = data.split(b"\n", 1)[1]
                try:
                    n = int(tail)
                except (TypeError, ValueError):
                    n = 0
                if n > 0:
                    nl = data.endswith(b"\n")
                    lines = (data[:-1] if nl else data).split(b"\n")
                    if len(lines) > n:
                        lines = lines[-n:]
                        truncated = True
                    data = b"\n".join(lines) + (b"\n" if nl and lines else b"")
    except PermissionError:
        err("没有权限读取：" + u(rp))
    except OSError as e:
        err("无法读取 " + u(rp) + "：" + u(e.strerror or str(e)))
    binary = b"\x00" in head or b"\x00" in data[:SNIFF]
    text = ""
    if not binary and data:
        text, bad = decode(data)
        binary = bad > 0.3 * max(1, len(text))
    out({"ok": True, "path": u(rp), "size": int(size), "mtime": float(fst.st_mtime),
         "binary": bool(binary), "truncated": bool(truncated), "text": "" if binary else text})
def do_readb():
    # One byte RANGE of a file, as base64. Same read-only policy as every other op; the
    # browser loops on `offset` to pull an image / a download in order. CAP bounds one
    # round trip, not the file: a 2GB download is 2048 of these, not one 2GB stdout line.
    CAP = 1048576
    rp, _root, _rs = resolve(A.get("path"))
    try:
        off = max(0, int(A.get("offset") or 0))
    except (TypeError, ValueError):
        off = 0
    try:
        ln = int(A.get("len") or 0)
    except (TypeError, ValueError):
        ln = 0
    if ln <= 0 or ln > CAP:
        ln = CAP
    try:
        f, fst = open_reg_ro(rp)
        with f:
            size = fst.st_size
            f.seek(off)
            data = f.read(ln)
    except PermissionError:
        err("没有权限读取：" + u(rp))
    except OSError as e:
        err("无法读取 " + u(rp) + "：" + u(e.strerror or str(e)))
    out({"ok": True, "path": u(rp), "size": int(size), "offset": int(off),
         "len": len(data), "eof": off + len(data) >= size,
         "data": base64.b64encode(data).decode("ascii")})
try:
    OP = A.get("op")
    if BAD_FS_ENV:
        refuse("KORE_FS_DENY/KORE_FS_ROOTS 里有非绝对路径 %r —— 为了不让 deny 悄悄失效，文件浏览整体拒绝，请修正后重启" % BAD_FS_ENV[0])
    if OP == "roots":
        out({"ok": True, "roots": [{k: v for k, v in r.items() if k != "_raw"} for r in roots()]})
    elif OP == "list":
        do_list()
    elif OP == "read":
        do_read()
    elif OP == "readb":
        do_readb()
    else:
        refuse("未知的文件操作")
except PermissionError as e:
    err("没有权限：" + u(str(e)))
except Exception as e:
    err("读取失败：" + type(e).__name__ + ": " + u(str(e)))
'''
"""The node-side half of the file browser. A FIXED program: it is never formatted,
templated or concatenated with anything. Its only input is argv[1], base64(JSON) of
`{"op", "path", "hidden", "tail", "offset", "len", "prefix", "deny_extra"}`, and its only output is one
`<<<KORE-FS>>>{json}` line on stdout:

    {"ok": true, ...}                       the answer
    {"ok": false, "error": "<中文>"}       not found / not a dir / permission (HTTP 200)
    {"ok": false, "refused": "<中文>"}     policy (outside roots, /proc, ~/.ssh, keys …)

Written for python3 >= 3.6 because it runs on whatever interpreter the node has (`-I`:
no cwd / user-site / PYTHON* env on sys.path, so a planted module cannot hijack it)."""


def _fs_cmd(req: dict[str, Any]) -> str:
    """The one shell command for one file-browser op: the fixed script plus one opaque,
    quoted argument. Nothing the client sent is ever interpolated."""
    arg = base64.b64encode(json.dumps(req, ensure_ascii=False).encode("utf-8")).decode("ascii")
    return f"python3 -I -c {shlex.quote(_FS_SCRIPT)} {shlex.quote(arg)}"


def _fs_parse(stdout: str) -> dict[str, Any] | None:
    for ln in reversed((stdout or "").splitlines()):
        if ln.startswith(_FS_SENTINEL):
            try:
                obj = json.loads(ln[len(_FS_SENTINEL):])
            except json.JSONDecodeError:
                return None
            return obj if isinstance(obj, dict) else None
    return None


def _fs_run(br: Any, node_ip: str, req: dict[str, Any]) -> dict[str, Any]:
    """Child side of kind "fs": run the fixed script on the node, hand back its dict."""
    br.validate_ip(node_ip)
    if req.get("op") not in _FS_OPS:
        return {"ok": False, "refused": "未知的文件操作"}
    req = {**req, "prefix": getattr(br, "TMUX_PREFIX", "kore-")}
    extra = [os.environ.get("WB_TOKEN_FILE") or "",
             os.path.join(HERE, "workbench", ".token")]
    req["deny_extra"] = [p for p in extra if p.startswith("/")]
    # cwd-pick scenario: hand the node the cwd_roots it may offer as browsable roots, matching
    # `start`'s own cwd_roots gate. Only when asked (the file manager never sets cwd_pick).
    if req.get("cwd_pick"):
        req["cwd_roots"] = policy().get("cwd_roots") or []
    r = br.sh(node_ip, _fs_cmd(req), int(policy().get("fs_timeout_s", 10)))
    got = _fs_parse(r.get("stdout") or "")
    if got is None:
        why = (r.get("stderr") or "").strip()[-300:]
        return {"ok": False, "error": f"节点上的文件读取脚本没有给出结果（rc={r.get('rc')}）"
                                      + (f"：{why}" if why else "")}
    return got


# -------------------------------------------------------------- file browser WRITES
#
# The write half of the file browser. It is NOT a new permission boundary: whoever holds
# the WB token can already RCE every node through the gated `send`/`input` verbs (the agent
# token guards the far `/exec`). So the job here is to reuse the read sandbox's node-side
# policy verbatim, run every write inside the FIXED `_FS_WRITE_SCRIPT`, and send each op
# through the SAME write-agent + audit pipeline the tmux verbs use — so a file write is
# accountable (one `_audit` row) and can never reach outside the roots or touch a key file.
#
# Why a second fixed script rather than widening `_FS_SCRIPT`: `under()/denied()/roots()/
# resolve()` are copied EXACTLY so the write policy cannot drift from the read policy, but
# keeping the two programs separate means the read agent (which serves every pane capture)
# literally cannot be asked to mutate anything — it only knows `_FS_SCRIPT`.
#
# Chunking (`put`): the whole command reaches the node as one `sh -c "<cmd>"` string, and a
# single execve argument is capped at MAX_ARG_STRLEN (128 KiB, measured), NOT the 2 MB
# total ARG_MAX. So an upload of any size is MANY `put` calls of `put_chunk_bytes` raw bytes
# each (first truncates, rest append), never one giant argv. 48 KiB raw -> ~87 KiB of
# argv-safe base64 inside ~96 KiB of command, comfortably under the ceiling.

FS_WRITE_OPS = ("mkdir", "rename", "delete", "put")

_FS_WRITE_SCRIPT = r'''
import base64, json, os, re, shutil, stat, subprocess, sys
def u(s):
    if isinstance(s, bytes):
        return s.decode("utf-8", "replace")
    return s.encode("utf-8", "surrogateescape").decode("utf-8", "replace")
def out(o):
    sys.stdout.write("<<<KORE-FS>>>" + json.dumps(o, ensure_ascii=True) + "\n")
    sys.stdout.flush()
    sys.exit(0)
def refuse(m):
    out({"ok": False, "refused": m})
def err(m):
    out({"ok": False, "error": m})
try:
    A = json.loads(base64.b64decode(sys.argv[1]).decode("utf-8"))
    assert isinstance(A, dict)
except Exception:
    refuse("参数无法解析")
def under(p, base):
    b = base.rstrip("/") or "/"
    return p.startswith("/") if b == "/" else (p == b or p.startswith(b + "/"))
def homes():
    hs = [os.environ.get("HOME") or ""]
    try:
        import pwd
        hs.append(pwd.getpwuid(os.getuid()).pw_dir)
    except Exception:
        pass
    return [h for h in dict.fromkeys(hs) if h.startswith("/")]
def env_paths(name):
    return [os.path.normpath(x) for x in (os.environ.get(name) or "").split(os.pathsep) if x.startswith("/")]
EXTRA_ROOTS = env_paths("KORE_FS_ROOTS")
# A deny list that silently drops an entry denies less than its owner thinks. Any non-absolute
# entry in KORE_FS_DENY / KORE_FS_ROOTS makes the whole browser refuse (fail closed) until fixed.
BAD_FS_ENV = [x for n in ("KORE_FS_DENY", "KORE_FS_ROOTS")
              for x in (os.environ.get(n) or "").split(os.pathsep) if x and not x.startswith("/")]
SYS_DIRS = ("/proc", "/sys", "/dev")
SECRET_DIRS = []
for h in homes() + EXTRA_ROOTS:
    for d in (".ssh", ".kore", ".cc-bridge-dsh", ".gnupg", ".aws"):
        p = os.path.join(h, d)
        SECRET_DIRS += [os.path.normpath(p), os.path.realpath(p)]
for p in env_paths("KORE_FS_DENY"):
    SECRET_DIRS += [p, os.path.realpath(p)]
DENY_FILES = set()
_raw_deny_extra = A.get("deny_extra")
if isinstance(_raw_deny_extra, list):
    for f in _raw_deny_extra:
        if isinstance(f, str) and f.startswith("/"):
            DENY_FILES.update((os.path.normpath(f), os.path.realpath(f)))
SECRET_NAME = re.compile(r"^(id_(rsa|dsa|ecdsa|ed25519).*|.*\.pem|.*\.key|\.?[A-Za-z0-9_-]*\.token"
                         r"|\.netrc|\.git-credentials|\.pgpass)$")
SECRET_DIR_NAMES = (".ssh", ".kore", ".cc-bridge-dsh", ".gnupg", ".aws")
def denied(p):
    for b in SYS_DIRS:
        if under(p, b):
            return "系统目录 /proc、/sys、/dev 不允许写"
    for b in SECRET_DIRS:
        if under(p, b):
            return "这个目录存放密钥或凭据（~/.ssh、~/.kore 等），不允许写"
    if any(c in SECRET_DIR_NAMES for c in p.split("/")):
        return "这个目录存放密钥或凭据（.ssh、.kore 等），不允许写"
    if p in DENY_FILES or SECRET_NAME.match(os.path.basename(p)):
        return "疑似密钥或令牌文件，不允许写"
    return None
def contains_denied(rp):
    for d in SECRET_DIRS:
        if under(d, rp):
            return "目标目录包含受保护的密钥或凭据目录，不允许操作"
    for f in DENY_FILES:
        if under(f, rp):
            return "目标目录包含受保护的凭据文件，不允许操作"
    if os.path.isdir(rp) and not os.path.islink(rp):
        walk_err = []
        seen_entries = 0
        MAX_WALK = 20000
        def _on_err(e):
            walk_err.append(e)
        for root_d, dirs, files in os.walk(rp, followlinks=False, onerror=_on_err):
            if walk_err:
                return "目标目录包含无法检查的子目录，拒绝操作"
            why_r = denied(root_d)
            if why_r:
                return "目标目录包含受保护的密钥或凭据目录，不允许操作"
            for dn in dirs:
                seen_entries += 1
                if seen_entries > MAX_WALK:
                    return "目标目录条目过多，无法确认不含受保护凭据，拒绝操作"
                dp = os.path.join(root_d, dn)
                if dn in SECRET_DIR_NAMES or denied(dp):
                    return "目标目录包含受保护的密钥或凭据目录，不允许操作"
            for fn in files:
                seen_entries += 1
                if seen_entries > MAX_WALK:
                    return "目标目录条目过多，无法确认不含受保护凭据，拒绝操作"
                fp = os.path.join(root_d, fn)
                if fp in DENY_FILES or SECRET_NAME.match(fn) or denied(fp):
                    return "目标目录包含受保护的凭据文件，不允许操作"
        if walk_err:
            return "目标目录包含无法检查的子目录，拒绝操作"
    return None
def roots():
    pre = A.get("prefix") or ""
    found = []
    if isinstance(pre, str) and pre:
        try:
            r = subprocess.run(["tmux", "list-sessions", "-F", "#{session_name}\t#{pane_current_path}"],
                               stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=5)
            for ln in r.stdout.decode("utf-8", "surrogateescape").splitlines():
                nm, _, path = ln.partition("\t")
                if nm.startswith(pre) and path.startswith("/"):
                    found.append(path)
        except Exception:
            pass
    h = homes()
    if h:
        found.append(h[0])
    found += EXTRA_ROOTS
    res, seen = [], set()
    for path in found:
        rp = os.path.realpath(path)
        if rp in seen or rp == "/" or denied(rp) or not os.path.isdir(rp):
            continue
        seen.add(rp)
        res.append(rp)
    return res
def resolve_no_leaf(raw):
    if not isinstance(raw, str) or not raw.startswith("/") or "\x00" in raw or len(raw) > 4096:
        refuse("路径必须是绝对路径")
    norm_raw = os.path.normpath(raw)
    if norm_raw == "/":
        refuse("不能操作根目录")
    parent_rp = os.path.realpath(os.path.dirname(norm_raw))
    leaf = os.path.basename(norm_raw)
    if not leaf or leaf in (".", ".."):
        refuse("非法路径")
    lp = os.path.join(parent_rp, leaf)
    for c in (norm_raw, lp):
        why = denied(c)
        if why:
            refuse(why)
    R = roots()
    rset = set(R)
    hits = [r for r in R if os.path.commonpath([r, lp]) == r]
    if not hits:
        refuse("这个路径不在任何 session 的工作目录或主目录之下")
    return lp, rset
def resolve(raw):
    # realpath resolves symlinks in the EXISTING prefix even when the leaf does not exist
    # yet (mkdir / put a new file), so a parent symlink escaping the roots is caught here.
    if not isinstance(raw, str) or not raw.startswith("/") or "\x00" in raw or len(raw) > 4096:
        refuse("路径必须是绝对路径")
    rp = os.path.realpath(raw)
    for c in (os.path.normpath(raw), rp):
        why = denied(c)
        if why:
            refuse(why)
    R = roots()
    hits = [r for r in R if os.path.commonpath([r, rp]) == r]
    if not hits:
        refuse("这个路径不在任何 session 的工作目录或主目录之下")
    return rp, set(R)
def do_mkdir():
    rp, _rs = resolve(A.get("path"))
    if os.path.lexists(rp):
        err("已存在：" + u(rp))
    parent = os.path.dirname(rp)
    if not os.path.isdir(parent):
        err("父目录不存在：" + u(parent))
    try:
        os.mkdir(rp)
    except OSError as e:
        err("建目录失败：" + u(e.strerror or str(e)))
    out({"ok": True, "op": "mkdir", "path": u(rp)})
def do_rename():
    lp, rset = resolve_no_leaf(A.get("path"))
    dp, _ = resolve_no_leaf(A.get("dst"))
    if lp in rset:
        refuse("不能重命名根目录")
    if not os.path.lexists(lp):
        err("源不存在：" + u(lp))
    if os.path.lexists(dp):
        err("目标已存在：" + u(dp))
    if not os.path.isdir(os.path.dirname(dp)):
        err("目标父目录不存在：" + u(os.path.dirname(dp)))
    if not os.path.islink(lp):
        rp = os.path.realpath(lp)
        why_rp = denied(rp)
        if why_rp:
            refuse(why_rp)
        if rp in rset:
            refuse("不能重命名根目录")
        why_sub = contains_denied(rp)
        if why_sub:
            refuse(why_sub)
    try:
        os.rename(lp, dp)
    except OSError as e:
        err("重命名失败：" + u(e.strerror or str(e)))
    out({"ok": True, "op": "rename", "path": u(lp), "dst": u(dp)})
def do_delete():
    lp, rset = resolve_no_leaf(A.get("path"))
    if lp in rset:
        refuse("不能删除根目录")
    if not os.path.lexists(lp):
        err("路径不存在：" + u(lp))
    try:
        st = os.lstat(lp)
        if stat.S_ISLNK(st.st_mode):
            os.unlink(lp)
            kind = "link"
        else:
            rp = os.path.realpath(lp)
            why_rp = denied(rp)
            if why_rp:
                refuse(why_rp)
            if rp in rset:
                refuse("不能删除根目录")
            why_sub = contains_denied(rp)
            if why_sub:
                refuse(why_sub)
            if not stat.S_ISDIR(st.st_mode):
                os.remove(lp)
                kind = "file"
            else:
                try:
                    os.rmdir(lp)
                    kind = "dir"
                except OSError:
                    shutil.rmtree(lp)   # hard rm of a non-empty tree (owner's choice)
                    kind = "tree"
    except OSError as e:
        err("删除失败：" + u(e.strerror or str(e)))
    out({"ok": True, "op": "delete", "path": u(lp), "deleted": kind})
def do_put():
    lp, _rs = resolve_no_leaf(A.get("path"))
    parent = os.path.dirname(lp)
    if not os.path.isdir(parent):
        err("父目录不存在：" + u(parent))
    try:
        data = base64.b64decode((A.get("data") or "").encode("ascii"), validate=True)
    except Exception:
        refuse("data 不是合法 base64")
    existing_mode = 0o644
    try:
        lst = os.lstat(lp)
    except FileNotFoundError:
        lst = None
    except OSError as e:
        err("无法访问 " + u(lp) + "：" + u(e.strerror or str(e)))
    if lst is not None:
        if stat.S_ISLNK(lst.st_mode):
            refuse("不允许向符号链接写入：" + u(lp))
        if stat.S_ISDIR(lst.st_mode):
            err("这是目录，不能写：" + u(lp))
        if not stat.S_ISREG(lst.st_mode):
            err("不是普通文件，不能写：" + u(lp))
        existing_mode = stat.S_IMODE(lst.st_mode)
    append = bool(A.get("append"))
    nofollow = getattr(os, "O_NOFOLLOW", 0)
    nonblock = getattr(os, "O_NONBLOCK", 0)
    try:
        if append:
            fd = os.open(lp, os.O_WRONLY | os.O_CREAT | os.O_APPEND | nofollow | nonblock, existing_mode)
            try:
                fst = os.fstat(fd)
                if not stat.S_ISREG(fst.st_mode):
                    os.close(fd)
                    err("不是普通文件，不能写：" + u(lp))
                with os.fdopen(fd, "wb") as f:
                    f.write(data)
                    f.flush()
                    size = os.fstat(f.fileno()).st_size
            except SystemExit:
                raise
            except Exception:
                try:
                    os.close(fd)
                except OSError:
                    pass
                raise
        else:
            tmp_p = os.path.join(parent, ".kore_put_" + str(os.getpid()) + "_" + os.urandom(8).hex())
            fd = os.open(tmp_p, os.O_WRONLY | os.O_CREAT | os.O_EXCL | nofollow, existing_mode)
            try:
                with os.fdopen(fd, "wb") as f:
                    f.write(data)
                    f.flush()
                    size = os.fstat(f.fileno()).st_size
                try:
                    lst2 = os.lstat(lp)
                except FileNotFoundError:
                    lst2 = None
                if lst2 is not None:
                    if stat.S_ISLNK(lst2.st_mode):
                        os.unlink(tmp_p)
                        refuse("不允许向符号链接写入：" + u(lp))
                    if stat.S_ISDIR(lst2.st_mode):
                        os.unlink(tmp_p)
                        err("这是目录，不能写：" + u(lp))
                    if not stat.S_ISREG(lst2.st_mode):
                        os.unlink(tmp_p)
                        err("不是普通文件，不能写：" + u(lp))
                os.replace(tmp_p, lp)
            except SystemExit:
                raise
            except Exception:
                try:
                    os.unlink(tmp_p)
                except OSError:
                    pass
                raise
    except SystemExit:
        raise
    except OSError as e:
        err("写文件失败：" + u(e.strerror or str(e)))
    out({"ok": True, "op": "put", "path": u(lp), "bytes": len(data),
         "size": int(size), "append": append})
try:
    OP = A.get("op")
    if BAD_FS_ENV:
        refuse("KORE_FS_DENY/KORE_FS_ROOTS 里有非绝对路径 %r —— 为了不让 deny 悄悄失效，文件浏览整体拒绝，请修正后重启" % BAD_FS_ENV[0])
    if OP == "mkdir":
        do_mkdir()
    elif OP == "rename":
        do_rename()
    elif OP == "delete":
        do_delete()
    elif OP == "put":
        do_put()
    else:
        refuse("未知的写操作")
except PermissionError as e:
    err("没有权限：" + u(str(e)))
except Exception as e:
    err("写入失败：" + type(e).__name__ + ": " + u(str(e)))
'''
"""The node-side half of the file-browser WRITES. A FIXED program, same contract as
`_FS_SCRIPT`: input is argv[1] = base64(JSON) of
`{"op", "path", "dst", "data", "append", "prefix", "deny_extra"}`, output is one
`<<<KORE-FS>>>{json}` line. `under/denied/roots/resolve` are copied verbatim from
`_FS_SCRIPT` on purpose — the write policy must never drift from the read policy. Any
out-of-roots / key path is `refused`; run with `python3 -I` so a planted module cannot
hijack it."""


def _fs_write_cmd(req: dict[str, Any]) -> str:
    """One shell command for one file WRITE: the fixed write script plus one opaque,
    quoted base64 argument. Nothing the client sent is ever interpolated."""
    arg = base64.b64encode(json.dumps(req, ensure_ascii=False).encode("utf-8")).decode("ascii")
    return f"python3 -I -c {shlex.quote(_FS_WRITE_SCRIPT)} {shlex.quote(arg)}"


def _fs_write_exec(br: Any, node_ip: str, req: dict[str, Any]) -> dict[str, Any]:
    """Child side of write verb "fs": run the fixed WRITE script on the node. Runs inside
    the resident WRITE agent (same process that owns `session_lock`), so a wedged NFS write
    costs one job, never the board. The parent has already injected prefix + deny_extra."""
    br.validate_ip(node_ip)
    if req.get("op") not in FS_WRITE_OPS:
        return {"ok": False, "refused": "未知的写操作"}
    r = br.sh(node_ip, _fs_write_cmd(req), int(policy().get("fs_write_node_timeout_s", 30)))
    got = _fs_parse(r.get("stdout") or "")
    if got is None:
        why = (r.get("stderr") or "").strip()[-300:]
        return {"ok": False, "error": f"节点上的文件写入脚本没有给出结果（rc={r.get('rc')}）"
                                      + (f"：{why}" if why else "")}
    return got


# ---------------------------------------------------- legacy remote chat fallback (404)

_CHAT_SENTINEL = "<<<KORE-CHAT>>>"
_OLD_AGENT_RUNTIME_ERROR = (
    "该节点 kore-agent 版本较旧，不支持原生对话/交接；请在总览页点击该机器的「升级并重启」完成升级。"
)

_REMOTE_CHAT_PROBE_SCRIPT = r'''
import base64, calendar, collections, json, os, re, shlex, shutil, subprocess, sys, tempfile, time

def out(obj):
    sys.stdout.write("<<<KORE-CHAT>>>" + json.dumps(obj, ensure_ascii=True) + "\n")
    sys.stdout.flush()
    sys.exit(0)

def _excepthook(exc_type, exc_val, _tb):
    if issubclass(exc_type, SystemExit):
        return
    try:
        out({"ok": False, "error": "remote chat probe failed: " + exc_type.__name__ + ": " + str(exc_val)})
    except SystemExit:
        pass

sys.excepthook = _excepthook

def to_int(v, default=0):
    if v is None or v == "" or isinstance(v, bool):
        return default
    try:
        return int(v)
    except (TypeError, ValueError):
        return default

try:
    A = json.loads(base64.b64decode(sys.argv[1]).decode("utf-8"))
    assert isinstance(A, dict)
except Exception:
    out({"ok": False, "error": "invalid remote chat probe args"})

OP = str(A.get("op") or "")
SESSION = str(A.get("session") or "").strip()
PANE = str(A.get("pane") or "").strip()

SGR_RE = re.compile(r"\x1b\[[0-9;:?]*[A-Za-z]")
SGR_COLOR_RE = re.compile(r"\x1b\[[0-9;:]*m")
RULE_RE = re.compile(r"^[─━]{16,}\s*$")
ART_RE = re.compile(r"[░▒▓█▄▀▐▌▛▜▝▘▗▖]")
SPIN_RE = re.compile(r"^\s*[·✢✳✶✻✽*⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏]\s+([A-Z][^…]{1,48}…)\s*(?:\((.*)\))?\s*$")
RE_WATCH = re.compile(r"❯\s*1\.|No, and tell Claude what to do|Do you want to proceed\?|Do you trust the files")
OPT_RE = re.compile(r"^\s*(?:❯\s*)?(\d)\.\s+(.+?)\s*$")
CTX_RE = re.compile(r"(?:^|·|\s)(\d{1,3})%(?:\s|·|$)")
SHELL_RE = re.compile(r"^-?(bash|zsh|sh|fish|dash|csh|tcsh|ksh|ash)$", re.I)
SAFE_ID_RE = re.compile(r"^[A-Za-z0-9._-]+$")
AGY_BRAIN_RE = re.compile(r"(?:antigravity-cli/)?brain/([A-Za-z0-9._-]+)/", re.I)
AGY_CONV_DB_RE = re.compile(r"antigravity-cli/conversations/([A-Za-z0-9._-]+)\.(?:db|sqlite|pb)(?:-(?:wal|shm))?$", re.I)
AGY_CID_RE = re.compile(r'"conversationId"\s*:\s*"([A-Za-z0-9._-]{1,128})"')
AGY_MSG_RE = re.compile(r"(?m)^\[Message\]\s+timestamp=(\S+)\s+sender=([A-Za-z0-9._-]{4,128})\s+priority=\S+\s+content=")
AGY_IDLE_RE = re.compile(r"Subagent\s+([A-Za-z0-9._-]{8,128})\s+has gone idle\b", re.I)
AGY_ERR_RE = re.compile(r'subagent\s+.+?\s+with id\s+"([A-Za-z0-9._-]{8,128})"\s+encountered an error', re.I)
CODEX_ROLLOUT_RE = re.compile(r"rollout-\d{4}-\d{2}-\d{2}T\d{2}-\d{2}-\d{2}-([A-Za-z0-9._-]+)\.jsonl$", re.I)
RULE_LINE_RE = re.compile(r"^[\s─━╭╰│╯╮┌┐└┘\-_=]{6,}$")
PAST_DUR_RE = re.compile(r"^[A-Z][a-z-]+ed for \d+\s*[hms]\b|·\s*done\b")
LEAD_GLYPH_RE = re.compile(r"^[\s│|●❯>⎿•\-*·✢✳✶✻✽]+")
WS_RE = re.compile(r"\s+")
CHROME_SUBS = (
    "bypass permissions","auto mode on","accept edits on","plan mode on","manual mode on",
    "shift+tab","esc to interrupt","esc to cancel","new task?","/clear to save","? for shortcuts",
    "← for agents","api usage billing","claude code v","welcome back","for getting started",
    "enter to select","↑/↓ to navigate","ctrl+o to expand","⏵⏵",
)
WRAPPER_BINS = set(["env","timeout","stdbuf","nohup","nice","ionice","caffeinate","exec","time"])
RUNTIME_BINS = set(["node","nodejs","npx","bun","deno","python","python3"])
ALLOWED_KEYS = set(["1","2","3","4","5","6","7","8","9","Escape","Enter","Up","Down","Left","Right","Tab","BTab","C-c"])
NOISE_TYPES = set([
    "queue-operation","attachment","api-request","api-request-shape","api-request-blob",
    "last-prompt","cost-state","atis-latch","progress","file-history-snapshot",
    "mode","permission-mode","tools-used",
])

def tmux_run(args, timeout=4.0):
    try:
        return subprocess.run(["tmux"] + args, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                              universal_newlines=True, timeout=timeout)
    except Exception:
        return None

def target_of(sess, pane):
    if pane and re.match(r"^%[0-9]{1,8}$", pane):
        return pane
    return "=" + sess + ":"

def exit_copy_mode(tgt):
    r = tmux_run(["display-message", "-p", "-t", tgt, "#{pane_in_mode}"], 3.0)
    if r and r.returncode == 0 and (r.stdout or "").strip() == "1":
        tmux_run(["copy-mode", "-q", "-t", tgt], 3.0)

def parse_spinner(plain_cap):
    lines = [x for x in plain_cap.splitlines() if x.strip()][-16:]
    for ln in reversed(lines):
        m = SPIN_RE.match(ln)
        if m:
            verb = m.group(1).strip()
            if "done" in verb.lower():
                continue
            return {"verb": verb, "meta": (m.group(2) or "").strip()[:120]}
    return None

def parse_draft(ansi_cap):
    if not ansi_cap:
        return None
    raw = ansi_cap.splitlines()
    plain = [SGR_COLOR_RE.sub("", l) for l in raw]
    boxes = [i for i in range(1, len(plain))
             if RULE_RE.match(plain[i - 1]) and re.match(r"^❯[\s\u00a0]", plain[i])]
    if not boxes:
        return None
    i = boxes[-1]
    m = re.match(r"^(?:\x1b\[[0-9;:]*m)*❯[\s\u00a0]*((?:\x1b\[[0-9;:]*m)*)", raw[i])
    if m and re.search(r"\[(?:2|90|38;5;(?:2[3-4]\d|8))m", m.group(1)):
        return ""
    res = [plain[i][2:].rstrip()]
    for ln in plain[i + 1:]:
        if RULE_RE.match(ln):
            break
        res.append(ln[2:].rstrip())
    return "\n".join(res).strip()

def parse_prompt_screen(plain_cap):
    if not plain_cap:
        return None
    lines = [l.replace("│", " ").rstrip() for l in plain_cap.splitlines() if l.strip()]
    if not lines or not RE_WATCH.search("\n".join(lines[-16:])):
        return None
    first = None
    for i in range(len(lines) - 1, -1, -1):
        m = OPT_RE.match(lines[i])
        if m and m.group(1) == "1":
            first = i
            break
    if first is None:
        return None
    opts = []
    for ln in lines[first:]:
        m = OPT_RE.match(ln)
        if m:
            opts.append({"n": m.group(1), "label": m.group(2).strip()})
        elif opts and ln.startswith("   ") and not re.match(r"^\s*(Esc to|Enter to|Tab to)", ln):
            opts[-1]["label"] += " " + ln.strip()
        else:
            break
    if not opts:
        return None
    qi = first - 1
    q = lines[qi].strip() if qi >= 0 and lines[qi].strip().endswith(("?", ":", "？", "：")) else ""
    top = qi if q else first
    rule = max(0, top - 14)
    for i in range(top - 1, -1, -1):
        if re.match(r"^\s*[─━-]{8,}\s*$", lines[i]):
            rule = i
            break
    detail = []
    tip = False
    for ln in lines[rule + 1:top]:
        if ART_RE.search(ln):
            continue
        if ln.strip().startswith("Tip:"):
            tip = True
            continue
        if tip and ln.startswith(" ") and not ln.startswith("   "):
            continue
        tip = False
        detail.append(ln)
    for o in opts:
        o["label"] = o["label"][:120]
    return {"question": q[:200], "opts": opts[:9], "detail": "\n".join(detail)[:1500]}

def parse_footer_meta(plain_cap):
    tail = "\n".join(plain_cap.splitlines()[-10:])
    mode = ""
    if "bypass permissions" in tail:
        mode = "bypass"
    elif "auto mode on" in tail:
        mode = "auto"
    elif "accept edits on" in tail:
        mode = "accept-edits"
    elif "plan mode on" in tail:
        mode = "plan"
    elif re.search(r"manual mode on|\? for shortcuts|esc to interrupt", tail):
        mode = "normal"
    ctx_pct = None
    for ln in reversed(tail.splitlines()):
        if any(ch in ln for ch in ("━", "─", "█", "▓", "·", "context")):
            m = CTX_RE.search(ln)
            if m:
                v = int(m.group(1))
                if 0 <= v <= 100:
                    ctx_pct = v
                    break
    return mode, ctx_pct

def inspect_pane(sess, pane_id):
    tgt = target_of(sess, pane_id)
    r = tmux_run(["display-message", "-p", "-t", tgt, "#{pane_current_command}\t#{pane_current_path}\t#{pane_id}\t#{pane_pid}\t#{pane_title}"], 3.0)
    cmd = cwd = pid_str = title = ""
    pane_pid = 0
    if r and r.returncode == 0 and r.stdout:
        parts = r.stdout.rstrip("\r\n").split("\t")
        cmd = parts[0].strip() if len(parts) > 0 else ""
        cwd = parts[1].strip() if len(parts) > 1 else ""
        pid_str = parts[2].strip() if len(parts) > 2 else ""
        pane_pid = int(parts[3].strip()) if len(parts) > 3 and parts[3].strip().isdigit() else 0
        title = "\t".join(parts[4:]) if len(parts) > 4 else ""
    if not cmd:
        return ({"live": False, "cmd": "", "cwd": "", "title": "", "pane_id": pid_str, "pane_pid": 0, "away": None,
                 "status": "idle", "spinner": None, "terminal_draft": "",
                 "prompt_screen": None, "permission_mode": "", "context_pct": None}, "")
    cap = tmux_run(["capture-pane", "-p", "-e", "-t", tgt, "-S", "-60"], 4.0)
    ansi_cap = cap.stdout if cap and cap.returncode == 0 else ""
    plain_cap = SGR_RE.sub("", ansi_cap)
    if SHELL_RE.match(cmd):
        return ({"live": True, "cmd": cmd, "cwd": cwd, "title": title, "pane_id": pid_str, "pane_pid": pane_pid,
                 "away": {"cmd": cmd, "shell": True}, "status": "idle", "spinner": None,
                 "terminal_draft": "", "prompt_screen": None, "permission_mode": "", "context_pct": None}, plain_cap)
    spin = parse_spinner(plain_cap)
    scr = parse_prompt_screen(plain_cap)
    dr = parse_draft(ansi_cap)
    mode, ctx_pct = parse_footer_meta(plain_cap)
    if scr is not None:
        st = "waiting"
    elif spin is not None:
        st = "busy"
    elif dr is not None:
        st = "idle"
    elif plain_cap and any("esc to interrupt" in ln for ln in plain_cap.splitlines()[-6:]):
        st = "busy"
    else:
        st = ""
    return ({"live": True, "cmd": cmd, "cwd": cwd, "title": title, "pane_id": pid_str, "pane_pid": pane_pid,
             "away": None, "status": st, "spinner": spin, "terminal_draft": dr or "",
             "prompt_screen": scr, "permission_mode": mode, "context_pct": ctx_pct}, plain_cap)

if OP == "chat_capabilities":
    msg = "该节点 kore-agent 版本较旧，升级后支持原生对话与 PTY"
    out({
        "ok": True,
        "legacy_agent": True,
        "agy_acp": {"available": False, "error": msg},
        "claude_stream": {"available": False, "error": msg},
        "codex_cli": {"available": bool(shutil.which("codex"))},
        "native_pty": {"available": False, "error": msg},
    })

if OP == "chat_sessions":
    out({"ok": True, "sessions": [], "legacy_agent": True})

if OP == "chat_permission":
    if not SESSION:
        out({"ok": False, "error": "session required"})
    tgt = target_of(SESSION, PANE)
    exit_copy_mode(tgt)
    act = str(A.get("option_id") or A.get("decision") or "").strip()
    if act == "send-draft":
        r = tmux_run(["send-keys", "-t", tgt, "Enter"], 3.0)
        out({"ok": bool(r and r.returncode == 0), "action": "send-draft"})
    if act == "clear-draft":
        tmux_run(["send-keys", "-t", tgt, "Escape"], 3.0)
        time.sleep(0.25)
        r = tmux_run(["send-keys", "-t", tgt, "Escape"], 3.0)
        out({"ok": bool(r and r.returncode == 0), "action": "clear-draft"})
    if act in ALLOWED_KEYS:
        r = tmux_run(["send-keys", "-t", tgt, act], 3.0)
        out({"ok": bool(r and r.returncode == 0), "key": act})
    out({"ok": False, "error": "unsupported tmux screen action " + repr(act)})

if OP not in ("chat_history", "chat_delta", "chat_subagent_history"):
    out({"ok": False, "error": "unsupported remote chat op " + repr(OP)})

if not SESSION:
    out({"ok": False, "error": "session required"})

def is_safe_id(v):
    return (isinstance(v, str) and 1 <= len(v) <= 128 and v not in (".", "..")
            and "/" not in v and "\\" not in v and ".." not in v and "\x00" not in v
            and bool(SAFE_ID_RE.match(v)))

if OP not in ("chat_capabilities", "chat_sessions") and SESSION and not is_safe_id(SESSION):
    out({"ok": False, "error": "invalid session id " + repr(SESSION)})

AGENT_ID = str(A.get("agent_id") or "").strip()
if OP == "chat_subagent_history" and not is_safe_id(AGENT_ID):
    out({"ok": False, "error": "invalid subagent id " + repr(AGENT_ID), "agent_id": AGENT_ID})

def state_dirs():
    rdir = os.environ.get("KORE_RUNTIME_DIR") or os.path.join(tempfile.gettempdir(), "kore-" + str(os.getuid()))
    ds = [os.path.join(rdir, "agent-state"), os.path.join(os.path.expanduser("~"), ".kore", "agent-state")]
    return [d for d in ds if os.path.isdir(d)]

def read_hook(sess, pane):
    if not is_safe_id(sess):
        return {}
    cands = []
    clean_p = re.sub(r"[^A-Za-z0-9_-]", "", pane.lstrip("%")) if pane else ""
    for d in state_dirs():
        if clean_p:
            cands.append(os.path.join(d, sess + "__p" + clean_p + ".json"))
        cands.append(os.path.join(d, sess + ".json"))
    for p in cands:
        try:
            with open(p, "r", encoding="utf-8") as fh:
                rec = json.load(fh)
            if isinstance(rec, dict):
                if pane and isinstance(rec.get("panes"), dict) and isinstance(rec["panes"].get(pane), dict):
                    return rec["panes"][pane]
                return rec
        except Exception:
            continue
    return {}

def allowed_roots(prov, extra_roots=None):
    home = os.path.expanduser("~")
    rels = {"claude": [".claude/projects"], "agy": [".gemini/antigravity-cli/brain"], "codex": [".codex/sessions", ".ducx/sessions"]}
    raw = []
    if prov in rels:
        for r in rels[prov]:
            raw.append(os.path.join(home, r))
    else:
        for rs in rels.values():
            for r in rs:
                raw.append(os.path.join(home, r))
    if prov in ("", "codex"):
        for ek in ("CODEX_HOME", "DUCX_HOME"):
            ev = (os.environ.get(ek) or "").strip()
            if ev:
                raw.append(os.path.join(ev, "sessions"))
    if prov in ("", "claude"):
        ev = (os.environ.get("CLAUDE_CONFIG_DIR") or "").strip()
        if ev:
            raw.append(os.path.join(ev, "projects"))
    for part in (os.environ.get("KORE_CHAT_TRANSCRIPT_ROOTS") or "").split(os.pathsep):
        if part.strip():
            raw.append(part.strip())
    if extra_roots:
        for part in extra_roots:
            if part and isinstance(part, str) and "\x00" not in part:
                raw.append(part)
    out_r, seen = [], set()
    for p in raw:
        rp = os.path.realpath(os.path.expanduser(p))
        if rp not in seen:
            seen.add(rp)
            out_r.append(rp)
    return out_r

def validate_path(path, prov, extra_roots=None):
    if not isinstance(path, str) or not path.strip() or "\x00" in path:
        return None
    rp = os.path.realpath(os.path.expanduser(path.strip()))
    if not rp.lower().endswith(".jsonl") or not os.path.isfile(rp):
        return None
    for root in allowed_roots(prov, extra_roots=extra_roots):
        try:
            if os.path.commonpath([rp, root]) == root and rp != root:
                return rp
        except ValueError:
            continue
    return None

def claude_slugs(cwd):
    if not cwd:
        return []
    paths = [cwd.rstrip("/") or "/"]
    rc = os.path.realpath(cwd)
    if rc and rc not in paths:
        paths.append(rc)
    cands = []
    for p in paths:
        for s in (re.sub(r"[^A-Za-z0-9-]", "-", p), p.replace("/", "-")):
            if s and s not in cands:
                cands.append(s)
    return cands

def claimed_paths(exclude_sess):
    claimed = set()
    live = None
    r = tmux_run(["list-sessions", "-F", "#{session_name}"], 3.0)
    if r and r.returncode == 0:
        live = set([x.strip() for x in (r.stdout or "").splitlines() if x.strip()])
    for d in state_dirs():
        try:
            entries = list(os.scandir(d))
        except OSError:
            continue
        for e in entries:
            if not e.name.endswith(".json"):
                continue
            stem = e.name[:-5]
            base_s = stem.split("__p", 1)[0]
            if exclude_sess and (stem == exclude_sess or base_s == exclude_sess):
                continue
            if live is not None and base_s not in live:
                continue
            try:
                with open(e.path, "r", encoding="utf-8") as fh:
                    rec = json.load(fh)
            except Exception:
                continue
            if not isinstance(rec, dict) or str(rec.get("state") or "").lower() == "ended":
                continue
            tp = rec.get("transcript_path")
            if isinstance(tp, str) and tp.strip():
                claimed.add(os.path.realpath(os.path.expanduser(tp.strip())))
            if isinstance(rec.get("panes"), dict):
                for sub in rec["panes"].values():
                    if isinstance(sub, dict) and str(sub.get("state") or "").lower() != "ended":
                        stp = sub.get("transcript_path")
                        if isinstance(stp, str) and stp.strip():
                            claimed.add(os.path.realpath(os.path.expanduser(stp.strip())))
    return claimed

def parse_proc_ppid(pid_dir):
    try:
        with open(os.path.join(pid_dir, "stat"), "r", encoding="utf-8", errors="replace") as fh:
            raw = fh.read(512)
        rp = raw.rfind(")")
        if rp != -1:
            fs = raw[rp + 1:].split()
            if len(fs) >= 2 and fs[1].lstrip("-").isdigit():
                return int(fs[1])
    except OSError:
        pass
    try:
        with open(os.path.join(pid_dir, "status"), "r", encoding="utf-8", errors="replace") as fh:
            for ln in fh:
                if ln.startswith("PPid:"):
                    v = ln.split(":", 1)[1].strip()
                    if v.lstrip("-").isdigit():
                        return int(v)
                    break
    except OSError:
        pass
    return None

def collect_descendants(root_pid):
    if not isinstance(root_pid, int) or root_pid <= 0:
        return [], {}
    if os.path.isdir("/proc"):
        children = {}
        try:
            with os.scandir("/proc") as it:
                for e in it:
                    if not e.name.isdigit():
                        continue
                    pp = parse_proc_ppid(e.path)
                    if pp is not None:
                        children.setdefault(pp, []).append(int(e.name))
        except OSError:
            children = None
        if children is not None:
            for ks in children.values():
                ks.sort()
            ordered, seen = [], set()
            q = collections.deque([root_pid])
            while q and len(ordered) < 512:
                cur = q.popleft()
                if cur in seen:
                    continue
                seen.add(cur)
                ordered.append(cur)
                for k in children.get(cur, ()):
                    if k not in seen:
                        q.append(k)
            cmds = {}
            for p in ordered:
                try:
                    with open("/proc/" + str(p) + "/cmdline", "rb") as fh:
                        raw = fh.read(16384)
                    if raw:
                        toks = [x.decode("utf-8", "replace") for x in raw.split(b"\x00")]
                        while toks and not toks[-1]:
                            toks.pop()
                        toks = [x for x in toks if x]
                        if toks:
                            cmds[p] = toks
                except OSError:
                    continue
            return ordered, cmds
    try:
        pr = subprocess.run(["ps", "-eo", "pid=,ppid=,args="], stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            universal_newlines=True, timeout=3.0)
        if pr.returncode != 0 or not pr.stdout:
            return [root_pid], {}
        children, raw_a = {}, {}
        for ln in pr.stdout.splitlines():
            ps = ln.strip().split(None, 2)
            if len(ps) >= 2 and ps[0].isdigit() and ps[1].isdigit():
                children.setdefault(int(ps[1]), []).append(int(ps[0]))
                raw_a[int(ps[0])] = ps[2] if len(ps) > 2 else ""
        ordered, seen = [], set()
        q = collections.deque([root_pid])
        while q and len(ordered) < 512:
            cur = q.popleft()
            if cur in seen:
                continue
            seen.add(cur)
            ordered.append(cur)
            for k in sorted(children.get(cur, ())):
                if k not in seen:
                    q.append(k)
        cmds = {}
        for p in ordered:
            s = raw_a.get(p, "")
            if s:
                try:
                    cmds[p] = shlex.split(s)
                except ValueError:
                    cmds[p] = s.split()
        return ordered, cmds
    except Exception:
        return [root_pid], {}

def classify_argv(argv):
    if not argv:
        return ""
    idx, n = 0, len(argv)
    while idx < n:
        tok = str(argv[idx] or "").strip()
        if not tok or ("=" in tok and not tok.startswith("-")):
            idx += 1
            continue
        b = os.path.basename(tok).lower()
        if b in WRAPPER_BINS:
            idx += 1
            while idx < n and str(argv[idx] or "").startswith("-"):
                idx += 1
            continue
        break
    if idx >= n:
        return ""
    cmd = str(argv[idx] or "").strip()
    b = os.path.basename(cmd).lower()
    low = cmd.replace("\\", "/").lower()
    if b in ("claude", "claude-code", "@anthropic-ai/claude-code") or "/claude/versions/" in low or "/@anthropic-ai/claude-code/" in low:
        return "claude"
    if b in ("agy", "antigravity", "antigravity-cli") or "/antigravity-cli/" in low or "/antigravity/" in low:
        return "agy"
    if b in ("codex", "@openai/codex", "ducx", "ducxmax", "ducx-max") or b.startswith("ducxmax-") or "/@openai/codex/" in low or "/codex-du/" in low:
        return "codex"
    if b in RUNTIME_BINS:
        for arg in argv[idx + 1:]:
            tok = str(arg or "").strip()
            if not tok or tok == "--":
                break
            if tok.startswith("-"):
                continue
            ab = os.path.basename(tok).lower()
            al = tok.replace("\\", "/").lower()
            if ab in ("claude", "claude-code", "@anthropic-ai/claude-code") or "@anthropic-ai/claude-code" in al or "/claude-code/" in al or al.endswith("/claude"):
                return "claude"
            if ab in ("agy", "antigravity", "antigravity-cli") or "antigravity-cli" in al or "/antigravity/" in al or al.endswith("/agy"):
                return "agy"
            if ab in ("codex", "@openai/codex", "ducx", "ducxmax", "ducx-max") or ab.startswith("ducxmax-") or "@openai/codex" in al or "/codex-du/" in al or al.endswith("/codex") or al.endswith("/ducx") or al.endswith("/ducxmax"):
                return "codex"
            break
    return ""

def extract_resume_id(argv):
    if classify_argv(argv) != "claude":
        return ""
    toks = [str(t or "") for t in argv]
    for i, t in enumerate(toks):
        if t in ("--resume", "-r") and i + 1 < len(toks):
            c = toks[i + 1].strip()
            if not c.startswith("-") and SAFE_ID_RE.match(c) and ".." not in c:
                return c
        elif t.startswith("--resume="):
            c = t.split("=", 1)[1].strip()
            if SAFE_ID_RE.match(c) and ".." not in c:
                return c
    return ""

def read_proc_btime():
    try:
        with open("/proc/stat", "r", encoding="utf-8", errors="replace") as fh:
            for ln in fh:
                if ln.startswith("btime "):
                    ps = ln.split()
                    if len(ps) >= 2 and ps[1].isdigit():
                        return float(int(ps[1]))
                    break
    except OSError:
        pass
    return 0.0

def read_proc_start_time(pid, btime):
    if not isinstance(pid, int) or pid <= 0 or btime <= 0.0:
        return 0.0
    try:
        clk = float(os.sysconf("SC_CLK_TCK"))
    except Exception:
        clk = 100.0
    if clk <= 0.0:
        clk = 100.0
    try:
        with open("/proc/" + str(pid) + "/stat", "r", encoding="utf-8", errors="replace") as fh:
            raw = fh.read(1024)
        rp = raw.rfind(")")
        if rp != -1:
            fs = raw[rp + 1:].split()
            if len(fs) >= 20 and fs[19].isdigit():
                return btime + (float(int(fs[19])) / clk)
    except OSError:
        pass
    return 0.0

def hook_timestamp(h):
    if not isinstance(h, dict):
        return 0.0
    for k in ("ts", "updated_at", "since"):
        v = h.get(k)
        if isinstance(v, (int, float)) and v > 0:
            fv = float(v)
            return fv / 1000.0 if fv > 1e12 else fv
        if isinstance(v, str) and v.strip():
            try:
                fv = float(v.strip())
                if fv > 0:
                    return fv / 1000.0 if fv > 1e12 else fv
            except ValueError:
                continue
    return 0.0

def read_claude_pid_session(pid):
    if not isinstance(pid, int) or pid <= 0:
        return None
    bases = []
    ev_dir = (os.environ.get("CLAUDE_CONFIG_DIR") or "").strip()
    if ev_dir:
        bases.append(os.path.expanduser(ev_dir))
    try:
        with open("/proc/" + str(pid) + "/environ", "rb") as efh:
            raw_e = efh.read(65536)
        for entry in raw_e.split(b"\x00"):
            if entry.startswith(b"CLAUDE_CONFIG_DIR="):
                val = entry.split(b"=", 1)[1].decode("utf-8", errors="ignore").strip()
                if val and os.path.isabs(val) and "\x00" not in val:
                    bases.append(val)
                break
    except OSError:
        pass
    bases.append(os.path.join(os.path.expanduser("~"), ".claude"))
    d = None
    matched_base = ""
    seen_b = set()
    for b in bases:
        rb = os.path.realpath(b)
        if rb in seen_b:
            continue
        seen_b.add(rb)
        p = os.path.join(b, "sessions", str(pid) + ".json")
        try:
            with open(p, "r", encoding="utf-8") as fh:
                parsed = json.load(fh)
            if isinstance(parsed, dict):
                d = parsed
                matched_base = b
                break
        except Exception:
            continue
    if not isinstance(d, dict):
        return None
    sid_v = str(d.get("sessionId") or d.get("session_id") or "").strip()
    if not sid_v or not SAFE_ID_RE.match(sid_v) or ".." in sid_v:
        return None
    return {"sessionId": sid_v, "cwd": str(d.get("cwd") or "").strip(), "pid": pid, "config_dir": matched_base}

def read_proc_claude_roots(pids):
    roots_c, seen_c = [], set()
    if not os.path.isdir("/proc"):
        return roots_c
    for pid in pids:
        try:
            with open(os.path.join("/proc", str(pid), "environ"), "rb") as fh:
                raw = fh.read(65536)
        except OSError:
            continue
        for entry in raw.split(b"\x00"):
            if entry.startswith(b"CLAUDE_CONFIG_DIR="):
                val = entry.split(b"=", 1)[1].decode("utf-8", errors="ignore").strip()
                if val and os.path.isabs(val) and "\x00" not in val:
                    pd = os.path.join(val, "projects")
                    if pd not in seen_c and os.path.isdir(pd):
                        seen_c.add(pd)
                        roots_c.append(pd)
                break
    return roots_c

def find_claude_by_sid(sid_v, cwd_v, extra_roots=None):
    if not sid_v or not cwd_v or not SAFE_ID_RE.match(sid_v) or ".." in sid_v:
        return None
    for root in allowed_roots("claude", extra_roots=extra_roots):
        for sl in claude_slugs(cwd_v):
            cand = validate_path(os.path.join(root, sl, sid_v + ".jsonl"), "claude", extra_roots=extra_roots)
            if cand:
                return cand
    return None

def extract_agy_cid(path):
    if not path:
        return ""
    norm = path.replace("\\", "/")
    m = AGY_BRAIN_RE.search(norm) or AGY_CONV_DB_RE.search(norm)
    if m and SAFE_ID_RE.match(m.group(1)) and ".." not in m.group(1):
        return m.group(1)
    return ""

def resolve_agy_path(path="", cid=""):
    if path:
        vp = validate_path(path, "agy")
        if vp:
            if os.path.basename(vp) == "transcript.jsonl":
                fc = validate_path(os.path.join(os.path.dirname(vp), "transcript_full.jsonl"), "agy")
                if fc:
                    return fc
            return vp
    if cid and SAFE_ID_RE.match(cid) and ".." not in cid:
        for root in allowed_roots("agy"):
            for fn in ("transcript_full.jsonl", "transcript.jsonl"):
                cand = validate_path(os.path.join(root, cid, ".system_generated", "logs", fn), "agy")
                if cand:
                    return cand
    return None

def iter_fd_targets(pids):
    out_t = []
    if not os.path.isdir("/proc"):
        return out_t
    for pid in pids:
        fd_dir = "/proc/" + str(pid) + "/fd"
        try:
            with os.scandir(fd_dir) as it:
                for e in it:
                    try:
                        out_t.append(os.readlink(e.path))
                    except OSError:
                        continue
        except OSError:
            continue
    return out_t

def score_agy_cand(cid, tp, live_cwd):
    try:
        st = os.stat(tp)
        sz, mt = st.st_size, float(st.st_mtime)
    except OSError:
        return (0, 0, 0, 0.0)
    head = ""
    try:
        with open(tp, "r", encoding="utf-8", errors="replace") as fh:
            head = fh.read(8192)
    except OSError:
        pass
    hl = head.lower()
    is_sub = ("you are running as a subagent" in hl or '"is_subagent": true' in hl or '"is_subagent":true' in hl)
    return (0 if is_sub else 1, 1 if (live_cwd and live_cwd in head) else 0, 1 if sz > 0 else 0, mt)

def detect_live_agy(pids, hook_tp, live_cwd):
    h_cid = extract_agy_cid(hook_tp) if hook_tp else ""
    h_res = resolve_agy_path(path=hook_tp) if h_cid else None
    if h_res:
        h_cid = extract_agy_cid(h_res) or h_cid
    open_cids, seen, direct = [], set(), {}
    for tgt in iter_fd_targets(pids):
        cid = extract_agy_cid(tgt)
        if not cid:
            continue
        if cid not in seen:
            seen.add(cid)
            open_cids.append(cid)
        if tgt.lower().endswith(".jsonl"):
            if cid not in direct or os.path.basename(tgt) == "transcript_full.jsonl":
                direct[cid] = tgt
    fd_cands = []
    for cid in open_cids:
        tp = resolve_agy_path(cid=cid) or (resolve_agy_path(path=direct[cid]) if cid in direct else None)
        if tp:
            fd_cands.append((cid, tp))
    if h_cid and h_res and (not fd_cands or any(c == h_cid for c, _ in fd_cands)):
        return h_cid, h_res
    if fd_cands:
        return max(fd_cands, key=lambda x: score_agy_cand(x[0], x[1], live_cwd))
    if h_cid and h_res:
        return h_cid, h_res
    return "", None

def read_proc_codex_roots(pids):
    roots, seen = [], set()
    if not os.path.isdir("/proc"):
        return roots
    for pid in pids:
        try:
            with open(os.path.join("/proc", str(pid), "environ"), "rb") as fh:
                raw = fh.read(65536)
        except OSError:
            continue
        for entry in raw.split(b"\x00"):
            if b"=" not in entry:
                continue
            kb, vb = entry.split(b"=", 1)
            if kb in (b"CODEX_HOME", b"DUCX_HOME"):
                val = vb.decode("utf-8", errors="ignore").strip()
                if val and os.path.isabs(val) and "\x00" not in val:
                    sd = os.path.join(val, "sessions")
                    if sd not in seen and os.path.isdir(sd):
                        seen.add(sd)
                        roots.append(sd)
    return roots

def detect_live_codex(pids):
    proc_roots = read_proc_codex_roots(pids)
    cands, seen = [], set()
    for tgt in iter_fd_targets(pids):
        if not tgt.lower().endswith(".jsonl"):
            continue
        vp = validate_path(tgt, "codex", extra_roots=proc_roots)
        if vp and vp not in seen:
            seen.add(vp)
            try:
                mt = float(os.stat(vp).st_mtime)
            except OSError:
                mt = 0.0
            cands.append((mt, vp))
    if not cands:
        return "", None
    cands.sort(key=lambda x: x[0], reverse=True)
    bp = cands[0][1]
    csid = ""
    try:
        with open(bp, "r", encoding="utf-8", errors="replace") as fh:
            fl = fh.readline(8192).strip()
        if fl:
            obj = json.loads(fl)
            if isinstance(obj, dict) and obj.get("type") == "session_meta" and isinstance(obj.get("payload"), dict):
                v = str(obj["payload"].get("id") or "").strip()
                if SAFE_ID_RE.match(v) and ".." not in v:
                    csid = v
    except Exception:
        pass
    if not csid:
        bn = os.path.basename(bp)
        m = CODEX_ROLLOUT_RE.match(bn)
        csid = m.group(1) if m else bn[:-6]
    return csid, bp

def infer_hook_provider(hk):
    if not isinstance(hk, dict) or not hk:
        return ""
    tp = str(hk.get("transcript_path") or "").replace("\\", "/").lower()
    if "antigravity-cli/brain/" in tp or "/.system_generated/logs/transcript" in tp:
        return "agy"
    if "/.claude/projects/" in tp:
        return "claude"
    if "/.codex/sessions/" in tp or "/.ducx/sessions/" in tp:
        return "codex"
    al = {"claude":"claude","claude-code":"claude","claude_code":"claude","agy":"agy","antigravity":"agy","codex":"codex","openai-codex":"codex","ducx":"codex","ducxmax":"codex"}
    ex = str(hk.get("provider") or hk.get("agent") or "").strip().lower()
    if ex in al:
        return al[ex]
    if hk.get("hook_event_name") or hk.get("claude_session_id"):
        return "claude"
    return ""

def screen_fingerprints(text):
    if not text:
        return []
    plain = SGR_RE.sub("", text)
    fps, seen = [], set()
    for ln in plain.splitlines():
        if not ln.strip() or RULE_LINE_RE.match(ln) or SPIN_RE.match(ln):
            continue
        cl = WS_RE.sub(" ", LEAD_GLYPH_RE.sub("", ln).strip())
        if not cl:
            continue
        low = cl.lower()
        if any(m in low for m in CHROME_SUBS) or PAST_DUR_RE.search(cl):
            continue
        has_cjk = any(ord(c) > 0x2E7F for c in cl)
        if len(cl) < (8 if has_cjk else 16):
            continue
        if cl not in seen:
            seen.add(cl)
            fps.append(cl)
    return fps[-20:]

def tail_corpus(path):
    try:
        sz = os.stat(path).st_size
    except OSError:
        return ""
    if sz <= 0:
        return ""
    start = max(0, sz - 128 * 1024)
    try:
        with open(path, "rb") as fh:
            if start > 0:
                fh.seek(start)
            raw = fh.read(128 * 1024)
    except OSError:
        return ""
    lines = raw.split(b"\n")
    if start > 0 and lines:
        lines = lines[1:]
    chunks = []
    for lb in lines:
        if not lb.strip():
            continue
        try:
            rec = json.loads(lb.decode("utf-8", "replace"))
        except Exception:
            continue
        if not isinstance(rec, dict):
            continue
        rt = str(rec.get("type") or "")
        if not rt or rt in NOISE_TYPES or rec.get("isSidechain") is True or (rt == "user" and rec.get("isMeta") is True):
            continue
        msg = rec.get("message")
        if not isinstance(msg, dict):
            continue
        c = msg.get("content")
        pts = []
        if isinstance(c, str):
            pts.append(c)
        elif isinstance(c, list):
            for b in c:
                if not isinstance(b, dict):
                    continue
                if b.get("type") == "text" and isinstance(b.get("text"), str):
                    pts.append(b["text"])
                elif b.get("type") == "tool_use" and isinstance(b.get("input"), dict):
                    for k in ("command", "file_path", "pattern"):
                        v = b["input"].get(k)
                        if isinstance(v, str) and v:
                            pts.append(v)
        if pts:
            chunks.append(WS_RE.sub(" ", "\n".join(pts)))
    return "\n".join(chunks)

def match_by_screen(cands, screen_text):
    fps = screen_fingerprints(screen_text)
    if not fps:
        return None
    scored = []
    for mt, vp, csid in cands[:12]:
        corp = tail_corpus(vp)
        if not corp:
            continue
        hits = sum(1 for fp in fps if fp in corp)
        if hits > 0:
            scored.append((hits, mt, vp, csid))
    if not scored:
        return None
    if len(scored) == 1:
        return scored[0][2], scored[0][3]
    scored.sort(key=lambda x: (x[0], x[1]), reverse=True)
    if scored[0][0] >= 2 and scored[0][0] >= scored[1][0] + 2:
        return scored[0][2], scored[0][3]
    return None

probe, screen_plain = inspect_pane(SESSION, PANE)
live_pane_id = str(probe.get("pane_id") or "")
hook = read_hook(SESSION, live_pane_id or PANE)
hook_state = str(hook.get("state") or "idle").strip().lower()
hook_pane = str(hook.get("pane_id") or "").strip()
hook_tpath = str(hook.get("transcript_path") or "").strip()
hook_sid = str(hook.get("provider_session_id") or "").strip()
hook_prov = infer_hook_provider(hook)
hook_ok = bool(hook) and hook_state != "ended" and (not live_pane_id or not hook_pane or hook_pane == live_pane_id)

prov = "shell"
sid = ""
resolved = None
auth_claude_sid = ""
claude_extra_roots = []

if probe.get("live"):
    desc_pids, desc_cmds = collect_descendants(int(probe.get("pane_pid") or 0))
    live_agent = ""
    for p in desc_pids:
        if p in desc_cmds:
            c = classify_argv(desc_cmds[p])
            if c:
                live_agent = c
                break
    pid_sessions = {}
    if not live_agent or live_agent == "claude":
        claude_extra_roots = read_proc_claude_roots(desc_pids)
        for p in desc_pids:
            ps = read_claude_pid_session(p)
            if ps:
                pid_sessions[p] = ps
                cfg_d = str(ps.get("config_dir") or "").strip()
                if cfg_d:
                    proj_d = os.path.join(cfg_d, "projects")
                    if proj_d not in claude_extra_roots:
                        claude_extra_roots.append(proj_d)
        if not live_agent and pid_sessions:
            live_agent = "claude"
    if not live_agent and probe.get("cmd"):
        live_agent = classify_argv([probe["cmd"]])
    live_agent = live_agent or "shell"
    prov = live_agent
    live_cwd = str(probe.get("cwd") or "")

    if live_agent == "shell":
        probe["status"] = "idle"
        probe["away"] = {"cmd": probe.get("cmd") or "", "shell": True}
    else:
        if hook_ok:
            btime = read_proc_btime()
            if btime > 0.0:
                starts = []
                for p in desc_pids:
                    av = desc_cmds.get(p)
                    if (av and classify_argv(av) == live_agent) or (live_agent == "claude" and p in pid_sessions):
                        st_ts = read_proc_start_time(p, btime)
                        if st_ts > 0.0:
                            starts.append(st_ts)
                hts = hook_timestamp(hook)
                if starts and hts > 0.0 and hts < (min(starts) - 2.0):
                    hook_ok = False
        if not probe.get("status"):
            probe["status"] = hook_state if (hook_ok and hook_state in ("busy", "waiting", "idle")) else "idle"
        # Tier 1: live process ground truth
        if live_agent == "claude":
            for p in desc_pids:
                ps = pid_sessions.get(p)
                if not ps:
                    continue
                if not auth_claude_sid:
                    auth_claude_sid = ps["sessionId"]
                for try_cwd in (ps.get("cwd") or "", live_cwd):
                    if not try_cwd:
                        continue
                    cand = find_claude_by_sid(ps["sessionId"], try_cwd, extra_roots=claude_extra_roots)
                    if cand:
                        resolved, sid = cand, ps["sessionId"]
                        break
                if resolved:
                    break
            if not resolved and auth_claude_sid:
                sid = auth_claude_sid
                if hook_ok and hook_prov == "claude" and hook_tpath:
                    vp = validate_path(hook_tpath, "claude", extra_roots=claude_extra_roots)
                    if vp and os.path.basename(vp) == auth_claude_sid + ".jsonl":
                        resolved = vp
            if not resolved and not auth_claude_sid:
                for p in desc_pids:
                    rid = extract_resume_id(desc_cmds.get(p) or [])
                    if rid:
                        cand = find_claude_by_sid(rid, live_cwd, extra_roots=claude_extra_roots)
                        if cand:
                            resolved, sid = cand, rid
                            break
        elif live_agent == "agy":
            agy_ht = hook_tpath if (hook_ok and hook_prov == "agy") else ""
            cid, ap = detect_live_agy(desc_pids, agy_ht, live_cwd)
            if ap:
                resolved, sid = ap, cid
        elif live_agent == "codex":
            csid, cp = detect_live_codex(desc_pids)
            if cp:
                resolved, sid = cp, csid

        # Tier 2: live-consistent hook
        if not resolved and not auth_claude_sid and hook_ok and hook_prov == live_agent:
            if hook_tpath:
                resolved = (
                    resolve_agy_path(path=hook_tpath)
                    if live_agent == "agy"
                    else validate_path(hook_tpath, live_agent, extra_roots=claude_extra_roots if live_agent == "claude" else None)
                )
            if not resolved and hook_sid:
                if live_agent == "agy":
                    resolved = resolve_agy_path(cid=hook_sid)
                elif live_agent == "claude" and live_cwd:
                    resolved = find_claude_by_sid(hook_sid, live_cwd, extra_roots=claude_extra_roots)
            if resolved:
                if live_agent == "agy":
                    sid = extract_agy_cid(resolved)
                elif live_agent == "claude":
                    stem = os.path.basename(resolved)[:-6]
                    sid = stem if SAFE_ID_RE.match(stem) else hook_sid
                else:
                    sid = hook_sid

        # Tier 3: strictly live_cwd + screen-verified fallback (zero blind collisions)
        if not resolved and not auth_claude_sid and live_agent == "claude" and live_cwd:
            claimed = claimed_paths(SESSION)
            now = time.time()
            seen_d, seen_f, cands = set(), set(), []
            for root in allowed_roots("claude", extra_roots=claude_extra_roots):
                for sl in claude_slugs(live_cwd):
                    pdir = os.path.join(root, sl)
                    if pdir in seen_d or not os.path.isdir(pdir):
                        continue
                    seen_d.add(pdir)
                    try:
                        with os.scandir(pdir) as it:
                            for e in it:
                                if not e.name.endswith(".jsonl") or e.name.startswith("agent-"):
                                    continue
                                try:
                                    if not e.is_file(follow_symlinks=True):
                                        continue
                                    st = e.stat(follow_symlinks=True)
                                except OSError:
                                    continue
                                vp = validate_path(e.path, "claude", extra_roots=claude_extra_roots)
                                if vp and vp not in claimed and vp not in seen_f and (now - float(st.st_mtime)) <= 7 * 86400.0:
                                    seen_f.add(vp)
                                    cands.append((float(st.st_mtime), vp, e.name[:-6]))
                    except OSError:
                        continue
            cands.sort(key=lambda x: x[0], reverse=True)
            if len(cands) == 1:
                resolved, sid = cands[0][1], cands[0][2]
            elif len(cands) > 1 and screen_plain:
                matched = match_by_screen(cands, screen_plain)
                if matched:
                    resolved, sid = matched
else:
    probe["status"] = hook_state if hook_state in ("busy", "waiting", "idle") else "idle"
    prov_aliases = {"claude":"claude","claude-code":"claude","claude_code":"claude","agy":"agy","antigravity":"agy","codex":"codex","openai-codex":"codex"}
    ex_p = str(A.get("provider") or "").strip().lower()
    prov = "agy" if hook_prov == "agy" else (prov_aliases.get(ex_p) or hook_prov or "shell")
    eff_cwd = str(A.get("cwd") or hook.get("cwd") or "")
    if hook_ok and prov in ("claude", "agy", "codex") and (not hook_prov or hook_prov == prov):
        if hook_tpath:
            resolved = resolve_agy_path(path=hook_tpath) if prov == "agy" else validate_path(hook_tpath, prov)
        if not resolved and hook_sid:
            if prov == "agy":
                resolved = resolve_agy_path(cid=hook_sid)
            elif prov == "claude" and eff_cwd:
                resolved = find_claude_by_sid(hook_sid, eff_cwd)
        if resolved:
            if prov == "agy":
                sid = extract_agy_cid(resolved)
            elif prov == "claude":
                stem = os.path.basename(resolved)[:-6]
                sid = stem if SAFE_ID_RE.match(stem) else hook_sid
            else:
                sid = hook_sid
    if not resolved and prov == "claude" and eff_cwd:
        claimed = claimed_paths(SESSION)
        now = time.time()
        seen_d, seen_f, cands = set(), set(), []
        for root in allowed_roots("claude"):
            for sl in claude_slugs(eff_cwd):
                pdir = os.path.join(root, sl)
                if pdir in seen_d or not os.path.isdir(pdir):
                    continue
                seen_d.add(pdir)
                try:
                    with os.scandir(pdir) as it:
                        for e in it:
                            if not e.name.endswith(".jsonl") or e.name.startswith("agent-"):
                                continue
                            try:
                                if not e.is_file(follow_symlinks=True):
                                    continue
                                st = e.stat(follow_symlinks=True)
                            except OSError:
                                continue
                            vp = validate_path(e.path, "claude")
                            if vp and vp not in claimed and vp not in seen_f and (now - float(st.st_mtime)) <= 7 * 86400.0:
                                seen_f.add(vp)
                                cands.append((float(st.st_mtime), vp, e.name[:-6]))
                except OSError:
                    continue
        if len(cands) == 1:
            resolved, sid = cands[0][1], cands[0][2]

def parse_ts(v):
    if isinstance(v, (int, float)):
        return float(v) / 1000.0 if v > 1e12 else float(v)
    if isinstance(v, str) and v.strip():
        s = v.strip()
        try:
            fv = float(s)
            return fv / 1000.0 if fv > 1e12 else fv
        except ValueError:
            pass
        m = re.match(r"^(\d{4}-\d{2}-\d{2})[T ](\d{2}:\d{2}:\d{2})(?:\.\d+)?(Z|[+-]\d{2}:?\d{2})?$", s)
        if m:
            try:
                ts = float(calendar.timegm(time.strptime(m.group(1) + " " + m.group(2), "%Y-%m-%d %H:%M:%S")))
                tz = m.group(3)
                if tz and tz != "Z":
                    sgn = 1 if tz[0] == "+" else -1
                    tzs = tz[1:].replace(":", "")
                    ts -= sgn * (int(tzs[:2]) * 3600 + int(tzs[2:4]) * 60)
                return ts
            except Exception:
                pass
    return 0.0

def one_line(s, n=160):
    f = WS_RE.sub(" ", s or "").strip()
    return f if len(f) <= n else f[:n - 1] + "\u2026"

def read_json_dict(path, max_b=65536):
    try:
        st_m = os.stat(path)
        if st_m.st_size <= 0 or st_m.st_size > max_b:
            return {}
        with open(path, "r", encoding="utf-8", errors="replace") as fh:
            d = json.load(fh)
        return d if isinstance(d, dict) else {}
    except Exception:
        return {}

def read_last_rec(path, tail_b=16384):
    try:
        sz = os.stat(path).st_size
    except OSError:
        return None
    if sz <= 0:
        return None
    start = max(0, sz - tail_b)
    try:
        with open(path, "rb") as fh:
            if start > 0:
                fh.seek(start)
            raw = fh.read(tail_b)
    except OSError:
        return None
    lines = raw.split(b"\n")
    if start > 0 and lines:
        lines = lines[1:]
    for lb in reversed(lines):
        if not lb.strip():
            continue
        try:
            obj = json.loads(lb.decode("utf-8", "replace"))
            if isinstance(obj, dict):
                return obj
        except Exception:
            continue
    return None

def infer_claude_sub_state(tp, mt, now):
    last = read_last_rec(tp)
    if isinstance(last, dict):
        rt = str(last.get("type") or "").strip().lower()
        if rt == "result":
            return "completed"
        if rt == "assistant":
            msg = last.get("message") if isinstance(last.get("message"), dict) else {}
            sr = str(msg.get("stop_reason") or "").strip().lower()
            if sr == "end_turn":
                return "completed"
            if sr != "tool_use":
                c = msg.get("content")
                if isinstance(c, list):
                    if not any(isinstance(b, dict) and b.get("type") == "tool_use" for b in c):
                        return "completed"
                elif isinstance(c, str) and c.strip():
                    return "completed"
    return "working" if (now - mt) <= 15.0 else "idle"

def list_claude_subagents(main_p, cap=64, extra_roots=None):
    if not main_p or not main_p.lower().endswith(".jsonl"):
        return []
    sdir = os.path.join(main_p[:-6], "subagents")
    if not os.path.isdir(sdir):
        return []
    raw_e, scanned, max_scan = [], 0, max(cap * 4, 256)
    try:
        with os.scandir(sdir) as it:
            for e in it:
                nm = e.name
                if not nm.startswith("agent-") or not nm.endswith(".jsonl"):
                    continue
                scanned += 1
                if scanned > max_scan:
                    break
                try:
                    if not e.is_file(follow_symlinks=True):
                        continue
                    st_e = e.stat(follow_symlinks=True)
                except OSError:
                    continue
                vp = validate_path(e.path, "claude", extra_roots=extra_roots)
                if vp:
                    raw_e.append((float(st_e.st_mtime), int(st_e.st_size), nm[:-6], vp))
    except OSError:
        return []
    raw_e.sort(key=lambda x: (x[0], x[2]), reverse=True)
    now, res_l = time.time(), []
    for mt, sz, stem, vp in raw_e[:cap]:
        aid = stem[6:]
        if not is_safe_id(aid):
            continue
        mp = os.path.join(sdir, stem + ".meta.json")
        meta = read_json_dict(mp) if os.path.isfile(mp) else {}
        nm = str(meta.get("name") or "").strip()
        at = str(meta.get("agentType") or meta.get("spawnedAgentType") or meta.get("agent_type") or "").strip()
        desc = str(meta.get("description") or "").strip()
        res_l.append({
            "agent_id": aid,
            "name": nm,
            "label": nm or desc or at or aid,
            "agent_type": at,
            "description": desc,
            "model": str(meta.get("model") or "").strip(),
            "color": str(meta.get("color") or "").strip(),
            "team_name": str(meta.get("teamName") or meta.get("team_name") or "").strip(),
            "has_transcript": True,
            "size": sz,
            "updated_at": round(mt, 3),
            "state": infer_claude_sub_state(vp, mt, now),
        })
    return res_l

def dec_agy_arg(v):
    if v is None:
        return ""
    if isinstance(v, str):
        s = v.strip()
        if not s:
            return ""
        try:
            d = json.loads(s)
            if isinstance(d, str):
                return d.strip()
        except Exception:
            pass
        return s
    return str(v).strip()

def dec_agy_list(v):
    if isinstance(v, list):
        return [str(x).strip() for x in v if str(x).strip()]
    if isinstance(v, str) and v.strip():
        try:
            d = json.loads(v.strip())
            if isinstance(d, list):
                return [str(x).strip() for x in d if str(x).strip()]
            if isinstance(d, str) and d.strip():
                return [d.strip()]
        except Exception:
            return [v.strip()]
    return []

def resolve_agy_sub(main_p, cid):
    if not is_safe_id(cid):
        return None
    if main_p:
        cur = os.path.dirname(main_p)
        if os.path.basename(cur) == "logs" and os.path.basename(os.path.dirname(cur)) == ".system_generated":
            bdir = os.path.dirname(os.path.dirname(os.path.dirname(cur)))
            for fn in ("transcript_full.jsonl", "transcript.jsonl"):
                vp = validate_path(os.path.join(bdir, cid, ".system_generated", "logs", fn), "agy")
                if vp:
                    return vp
    return resolve_agy_path(cid=cid)

def list_agy_subagents(main_p, cap=64):
    if not main_p:
        return []
    try:
        sz = os.stat(main_p).st_size
    except OSError:
        return []
    if sz <= 0:
        return []
    main_cid = extract_agy_cid(main_p)
    start = max(0, sz - 2 * 1024 * 1024)
    try:
        with open(main_p, "rb") as fh:
            if start > 0:
                fh.seek(start)
            raw = fh.read(2 * 1024 * 1024)
    except OSError:
        return []
    lines = raw.split(b"\n")
    if start > 0 and lines:
        lines = lines[1:]
    pending, disc, done_ts, failed_s, stopped_s = collections.deque(), {}, {}, set(), set()
    for lb in lines:
        sb = lb.strip()
        if not sb or (b"invoke_subagent" not in sb and b"conversationId" not in sb and b"[Message]" not in sb and b"manage_subagents" not in sb):
            continue
        try:
            rec = json.loads(sb.decode("utf-8", "replace"))
        except Exception:
            continue
        if not isinstance(rec, dict):
            continue
        rt = str(rec.get("type") or "").upper()
        rts = parse_ts(rec.get("created_at") or rec.get("timestamp") or rec.get("ts"))
        if rt == "PLANNER_RESPONSE":
            tcs = rec.get("tool_calls")
            if isinstance(tcs, list):
                for tc in tcs:
                    if not isinstance(tc, dict):
                        continue
                    tcn = str(tc.get("name") or "")
                    ra = tc.get("args")
                    if isinstance(ra, str):
                        try:
                            ra = json.loads(ra)
                        except Exception:
                            ra = {}
                    args = ra if isinstance(ra, dict) else {}
                    if tcn == "invoke_subagent":
                        pending.append({
                            "name": dec_agy_arg(args.get("Role") or args.get("role")),
                            "agent_type": dec_agy_arg(args.get("TypeName") or args.get("type_name")),
                            "model": dec_agy_arg(args.get("Model") or args.get("model")),
                            "description": one_line(dec_agy_arg(args.get("Prompt") or args.get("prompt"))),
                        })
                    elif tcn == "manage_subagents":
                        act = dec_agy_arg(args.get("Action") or args.get("action")).lower()
                        if act == "kill":
                            for c in dec_agy_list(args.get("ConversationIds") or args.get("conversation_ids")):
                                if is_safe_id(c):
                                    stopped_s.add(c)
                        elif act == "kill_all":
                            for c in list(disc.keys()):
                                if c not in done_ts and c not in failed_s:
                                    stopped_s.add(c)
            continue
        if rt == "SYSTEM_MESSAGE":
            sc = str(rec.get("content") or "")
            if "[Message]" in sc:
                for m in AGY_MSG_RE.finditer(sc):
                    snd = m.group(2)
                    mts = parse_ts(m.group(1)) or rts
                    if snd.lower() == "system" or "/task-" in snd or snd.startswith("task-"):
                        continue
                    if is_safe_id(snd) and (not main_cid or snd != main_cid) and mts >= done_ts.get(snd, 0.0):
                        done_ts[snd] = mts
                for em in AGY_ERR_RE.finditer(sc):
                    if is_safe_id(em.group(1)):
                        failed_s.add(em.group(1))
                for im in AGY_IDLE_RE.finditer(sc):
                    if is_safe_id(im.group(1)) and im.group(1) not in done_ts:
                        done_ts[im.group(1)] = rts
            continue
        tpts = [rec[f] for f in ("content", "output") if isinstance(rec.get(f), str) and "conversationId" in rec[f]]
        if not tpts:
            continue
        comb = "\n".join(tpts)
        la, lb_i = comb.find("["), comb.rfind("]")
        list_items = []
        if la != -1 and lb_i > la and '"conversationId"' in comb[la:lb_i + 1]:
            try:
                pa = json.loads(comb[la:lb_i + 1])
                if isinstance(pa, list):
                    list_items = [x for x in pa if isinstance(x, dict)]
            except Exception:
                pass
        if list_items:
            for it in list_items:
                c = str(it.get("conversationId") or "").strip()
                if not is_safe_id(c) or (main_cid and c == main_cid):
                    continue
                sl = disc.setdefault(c, {})
                if it.get("role") and not sl.get("name"):
                    sl["name"] = str(it["role"]).strip()
                if it.get("type") and not sl.get("agent_type"):
                    sl["agent_type"] = str(it["type"]).strip()
                if rts > float(sl.get("seen_ts") or 0.0):
                    sl["seen_ts"] = rts
            continue
        cids = AGY_CID_RE.findall(comb)
        is_cr = "created the following subagent" in comb.lower()
        for c in cids:
            if not is_safe_id(c) or (main_cid and c == main_cid):
                continue
            sl = disc.setdefault(c, {})
            if (is_cr or len(cids) == 1) and pending:
                inv = pending.popleft()
                for k, v in inv.items():
                    if v and not sl.get(k):
                        sl[k] = v
            if rts > float(sl.get("seen_ts") or 0.0):
                sl["seen_ts"] = rts
    now, res_l = time.time(), []
    for cid, info in disc.items():
        sub_p = resolve_agy_sub(main_p, cid)
        has_t = bool(sub_p and os.path.isfile(sub_p))
        sz_s, mt = 0, float(info.get("seen_ts") or 0.0)
        if has_t:
            try:
                st_s = os.stat(sub_p)
                sz_s, mt = int(st_s.st_size), float(st_s.st_mtime)
            except OSError:
                has_t = False
        if cid in stopped_s:
            st_v = "stopped"
        elif cid in failed_s:
            st_v = "failed"
        elif has_t:
            last = read_last_rec(sub_p)
            if isinstance(last, dict) and str(last.get("type") or "").upper() == "PLANNER_RESPONSE" and not (isinstance(last.get("tool_calls"), list) and len(last["tool_calls"]) > 0):
                st_v = "completed"
            elif cid in done_ts and (done_ts[cid] <= 0.0 or done_ts[cid] >= mt - 2.0):
                st_v = "completed"
            elif (now - mt) <= 15.0:
                st_v = "working"
            else:
                st_v = "idle"
        elif cid in done_ts:
            st_v = "completed"
        else:
            st_v = "idle"
        nm = str(info.get("name") or "").strip()
        at = str(info.get("agent_type") or "").strip()
        res_l.append({
            "agent_id": cid,
            "name": nm,
            "label": nm or at or cid,
            "agent_type": at,
            "description": str(info.get("description") or "").strip(),
            "model": str(info.get("model") or "").strip(),
            "color": "",
            "team_name": "",
            "has_transcript": has_t,
            "size": sz_s,
            "updated_at": round(mt, 3),
            "state": st_v,
        })
    res_l.sort(key=lambda x: (x["updated_at"], x["agent_id"]), reverse=True)
    return res_l[:cap]

def list_subagents(p, mp, cap=64):
    if not mp:
        return []
    if p == "claude":
        return list_claude_subagents(mp, cap, extra_roots=claude_extra_roots)
    if p == "agy":
        return list_agy_subagents(mp, cap)
    return []

def resolve_subagent_path(p, main_p, aid):
    if not is_safe_id(aid):
        return None
    if p == "claude":
        if not main_p or not main_p.lower().endswith(".jsonl"):
            return None
        sdir = os.path.join(main_p[:-6], "subagents")
        names = [aid + ".jsonl", "agent-" + aid + ".jsonl"] if aid.startswith("agent-") else ["agent-" + aid + ".jsonl", aid + ".jsonl"]
        for fn in names:
            vp = validate_path(os.path.join(sdir, fn), "claude", extra_roots=claude_extra_roots)
            if vp:
                return vp
        return None
    if p == "agy":
        return resolve_agy_sub(main_p, aid)
    return None

def is_noise(rec, skip_sidechain=True):
    if prov != "claude":
        return False
    rt = str(rec.get("type") or "")
    if not rt or rt in NOISE_TYPES:
        return True
    if skip_sidechain and rec.get("isSidechain") is True:
        return True
    if rt == "user" and rec.get("isMeta") is True:
        return True
    return False

def read_tail_records(path, limit, before, skip_sidechain=True):
    try:
        st_f = os.stat(path)
    except OSError as exc:
        return {"ok": False, "error": "transcript stat failed: " + str(exc)}
    end = st_f.st_size if before is None else max(0, min(to_int(before, st_f.st_size), st_f.st_size))
    if end <= 0:
        return {
            "ok": True,
            "records": [],
            "window_start": 0,
            "end_offset": 0,
            "inode": st_f.st_ino,
            "size": st_f.st_size,
        }
    chunk_bytes = 256 * 1024
    max_scan = 16 * 1024 * 1024
    want_recs = max(limit * 2, limit + 24)
    rev_recs = []
    tail_end = end
    earliest_complete = end
    cursor = end
    bytes_read = 0
    carry = b""
    first_chunk = True
    reached = False
    try:
        with open(path, "rb") as fh:
            while cursor > 0 and bytes_read < max_scan and not reached:
                step = min(cursor, chunk_bytes, max_scan - bytes_read)
                new_cursor = cursor - step
                fh.seek(new_cursor)
                raw = fh.read(step)
                if not raw:
                    break
                bytes_read += len(raw)
                buf = raw + carry
                parts = buf.split(b"\n")
                if new_cursor > 0:
                    carry = parts[0]
                    complete = parts[1:]
                    pos = new_cursor + len(parts[0]) + 1
                else:
                    carry = b""
                    complete = parts
                    pos = 0
                entries = []
                cur_off = pos
                for pt in complete:
                    entries.append((cur_off, pt))
                    cur_off += len(pt) + 1
                if first_chunk and entries:
                    lo, lb = entries[-1]
                    if before is None and lb.strip():
                        try:
                            pl = json.loads(lb.decode("utf-8"))
                            if not isinstance(pl, dict):
                                tail_end = lo
                                entries.pop()
                        except Exception:
                            tail_end = lo
                            entries.pop()
                    first_chunk = False
                elif first_chunk and new_cursor == 0:
                    first_chunk = False
                if entries and entries[0][0] < end:
                    earliest_complete = entries[0][0]
                for off, lb in reversed(entries):
                    if not lb.strip():
                        continue
                    try:
                        obj = json.loads(lb.decode("utf-8", "replace"))
                    except Exception:
                        continue
                    if not isinstance(obj, dict) or is_noise(obj, skip_sidechain=skip_sidechain):
                        continue
                    rev_recs.append([off, obj])
                    if len(rev_recs) >= want_recs:
                        reached = True
                        break
                cursor = new_cursor
    except OSError as exc:
        return {"ok": False, "error": "transcript read failed: " + str(exc)}
    rev_recs.reverse()
    if reached and rev_recs:
        win_start = rev_recs[0][0]
    elif cursor == 0:
        win_start = 0
    else:
        win_start = earliest_complete if earliest_complete < end else cursor
    return {
        "ok": True,
        "records": rev_recs,
        "window_start": win_start,
        "end_offset": tail_end,
        "inode": st_f.st_ino,
        "size": st_f.st_size,
    }

if OP == "chat_subagent_history":
    sub_path = resolve_subagent_path(prov, resolved, AGENT_ID)
    if not sub_path:
        out({
            "ok": False,
            "error": "subagent transcript not found for " + repr(AGENT_ID),
            "agent_id": AGENT_ID,
            "provider": prov,
        })
    limit = max(1, min(500, to_int(A.get("limit"), 80)))
    before = A.get("before_offset")
    if before == "":
        before = None
    res_t = read_tail_records(sub_path, limit, before, skip_sidechain=False)
    if not res_t.get("ok"):
        out(res_t)
    out({
        "ok": True,
        "provider": prov,
        "agent_id": AGENT_ID,
        "records": res_t["records"],
        "window_start": res_t["window_start"],
        "end_offset": res_t["end_offset"],
        "inode": res_t["inode"],
        "size": res_t["size"],
    })

if not resolved:
    req_off = max(0, to_int(A.get("offset"), 0))
    req_ino = max(0, to_int(A.get("inode"), 0))
    out({
        "ok": True,
        "provider": prov,
        "provider_session_id": sid,
        "transcript_bound": False,
        "probe": probe,
        "subagents": [],
        "records": [],
        "next_before_offset": None,
        "has_more": False,
        "end_offset": 0,
        "offset": 0,
        "inode": 0,
        "size": 0,
        "compacted": bool(req_off > 0 or req_ino > 0),
    })

if OP == "chat_history":
    limit = max(1, min(500, to_int(A.get("limit"), 80)))
    before = A.get("before_offset")
    if before == "":
        before = None
    res_t = read_tail_records(resolved, limit, before, skip_sidechain=True)
    if not res_t.get("ok"):
        out(res_t)
    out({
        "ok": True,
        "provider": prov,
        "provider_session_id": sid,
        "transcript_bound": True,
        "probe": probe,
        "subagents": list_subagents(prov, resolved),
        "records": res_t["records"],
        "window_start": res_t["window_start"],
        "end_offset": res_t["end_offset"],
        "inode": res_t["inode"],
        "size": res_t["size"],
    })

try:
    st = os.stat(resolved)
except OSError as exc:
    out({"ok": False, "error": "transcript stat failed: " + str(exc)})

# chat_delta
offset = max(0, to_int(A.get("offset"), 0))
inode = max(0, to_int(A.get("inode"), 0))
compacted = False
if (inode and st.st_ino != inode) or st.st_size < offset:
    compacted = True
    offset = 0
avail = st.st_size - offset
recs = []
committed = offset
MAX_DELTA_CHUNK = 2 * 1024 * 1024
MAX_OVERSIZED_LINE = 16 * 1024 * 1024
if avail > 0:
    to_read = min(avail, MAX_DELTA_CHUNK)
    try:
        with open(resolved, "rb") as fh:
            fh.seek(offset)
            chunk = fh.read(to_read)
            if chunk:
                lines = chunk.split(b"\n")
                partial = lines.pop()
                if not lines and (offset + len(chunk)) < st.st_size:
                    # Single JSONL line > 2 MiB: scan forward for '\n' up to 16 MiB cap so
                    # live streaming never deadlocks permanently at this offset.
                    scanned = len(chunk)
                    found_nl = False
                    scan_step = 256 * 1024
                    while scanned < MAX_OVERSIZED_LINE and (offset + scanned) < st.st_size:
                        more = fh.read(min(scan_step, MAX_OVERSIZED_LINE - scanned))
                        if not more:
                            break
                        nl_pos = more.find(b"\n")
                        if nl_pos != -1:
                            scanned += nl_pos + 1
                            found_nl = True
                            break
                        scanned += len(more)
                    if found_nl or scanned >= MAX_OVERSIZED_LINE:
                        committed = offset + scanned
                else:
                    committed = offset + len(chunk) - len(partial)
                    for lb in lines:
                        if not lb.strip():
                            continue
                        try:
                            obj = json.loads(lb.decode("utf-8", "replace"))
                        except Exception:
                            continue
                        if isinstance(obj, dict) and not is_noise(obj):
                            recs.append(obj)
    except OSError as exc:
        out({"ok": False, "error": "transcript read failed: " + str(exc)})
out({
    "ok": True,
    "provider": prov,
    "provider_session_id": sid,
    "transcript_bound": True,
    "probe": probe,
    "subagents": list_subagents(prov, resolved),
    "records": recs,
    "offset": committed,
    "inode": st.st_ino,
    "size": st.st_size,
    "compacted": compacted,
})
'''


def _is_runtime_404(exc_or_res: Any) -> bool:
    """Return True when a remote kore-agent rejected POST /runtime with HTTP 404."""
    import urllib.error  # noqa: PLC0415

    if isinstance(exc_or_res, urllib.error.HTTPError):
        return exc_or_res.code == 404
    if isinstance(exc_or_res, BaseException):
        msg = str(exc_or_res)
        return "HTTP Error 404" in msg or "404: Not Found" in msg
    if isinstance(exc_or_res, dict) and not exc_or_res.get("ok"):
        err = str(exc_or_res.get("error") or "")
        return (
            "HTTP Error 404" in err
            or "404: Not Found" in err
            or ("404" in err and "HTTPError" in err)
        )
    return False


def _remote_chat_probe_cmd(req: dict[str, Any]) -> str:
    arg = base64.b64encode(json.dumps(req, ensure_ascii=False).encode("utf-8")).decode("ascii")
    return f"python3 -I -c {shlex.quote(_REMOTE_CHAT_PROBE_SCRIPT)} {shlex.quote(arg)}"


def _remote_chat_probe_parse(stdout: str) -> dict[str, Any] | None:
    for ln in reversed((stdout or "").splitlines()):
        if ln.startswith(_CHAT_SENTINEL):
            try:
                obj = json.loads(ln[len(_CHAT_SENTINEL):])
            except json.JSONDecodeError:
                return None
            return obj if isinstance(obj, dict) else None
    return None


def _remote_chat_probe_run(
    br: Any,
    node_ip: str,
    op: str,
    params: dict[str, Any],
    timeout: int = 25,
) -> dict[str, Any]:
    """Execute the pure-stdlib chat fallback probe over `br.sh` on an older remote agent."""
    br.validate_ip(node_ip)
    req = {"op": op, **dict(params or {})}
    r = br.sh(node_ip, _remote_chat_probe_cmd(req), timeout)
    got = _remote_chat_probe_parse(r.get("stdout") or "")
    if got is None:
        why = (r.get("stderr") or "").strip()[-300:]
        return {
            "ok": False,
            "error": f"远端兼容聊天探针未返回结果（rc={r.get('rc')}）" + (f"：{why}" if why else ""),
        }
    if not got.get("ok") or op in ("chat_capabilities", "chat_sessions", "chat_permission"):
        return got

    # Convert raw transcript records into normalized ChatEvent v1 using Kore's real adapters.
    pkg_parent = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    if pkg_parent not in sys.path:
        sys.path.insert(0, pkg_parent)
    from kore.chat.registry import _RENDERABLE_TYPES, _latest_context_tokens, get_adapter  # noqa: PLC0415

    session = str(params.get("session") or "")
    provider = str(got.get("provider") or "shell")

    def _slice_tail_window(
        prov_name: str,
        raw_pairs: list[Any],
        win_start: int,
        *,
        sess_id: str,
        want: int,
        allow_sidechain: bool = False,
    ) -> tuple[str, list[dict[str, Any]], int | None, bool]:
        try:
            ad = get_adapter(prov_name, allow_sidechain=allow_sidechain)
        except ValueError:
            ad = get_adapter("claude", allow_sidechain=allow_sidechain)
        parsed_records: list[tuple[int, dict[str, Any]]] = []
        collected: list[tuple[int, dict[str, Any]]] = []
        for item in raw_pairs:
            if not (isinstance(item, list) and len(item) == 2 and isinstance(item[1], dict)):
                continue
            if not isinstance(item[0], int) or isinstance(item[0], bool):
                continue
            off = int(item[0])
            rec = item[1]
            parsed_records.append((off, rec))
            for ev in ad.parse_record(rec, session_id=sess_id):
                collected.append((off, ev))
        renderable = [c for c in collected if c[1].get("type") in _RENDERABLE_TYPES]
        if len(renderable) > want:
            first_kept = renderable[-want][0]
        else:
            first_kept = win_start
        kept_records = [rec for off, rec in parsed_records if off >= first_kept]
        fresh_ad = get_adapter(ad.provider, allow_sidechain=allow_sidechain)
        evs = fresh_ad.parse_records(kept_records, session_id=sess_id)
        has_more = first_kept > 0
        return fresh_ad.provider, evs, (first_kept if has_more else None), has_more

    if op == "chat_subagent_history":
        agent_id = str(got.get("agent_id") or params.get("agent_id") or "").strip()
        want = max(1, min(500, int(params.get("limit") or 80)))
        eff_prov, events, next_before, has_more = _slice_tail_window(
            provider,
            got.get("records") or [],
            int(got.get("window_start") or 0),
            sess_id=f"{session}:{agent_id}",
            want=want,
            allow_sidechain=True,
        )
        return {
            "ok": True,
            "provider": eff_prov,
            "events": events,
            "next_before_offset": next_before,
            "has_more": has_more,
            "end_offset": int(got.get("end_offset") or 0),
            "inode": int(got.get("inode") or 0),
            "size": int(got.get("size") or 0),
            "agent_id": agent_id,
            "session_id": session,
            "context_tokens": _latest_context_tokens(events),
        }

    probe = got.get("probe") if isinstance(got.get("probe"), dict) else {}
    bound = bool(got.get("transcript_bound"))
    subagents = got.get("subagents") if isinstance(got.get("subagents"), list) else []
    base_meta = {
        "ok": True,
        "provider": provider,
        "runtime": "tmux",
        "session_id": session,
        "provider_session_id": str(got.get("provider_session_id") or ""),
        "status": str(probe.get("status") or "idle"),
        "spinner": probe.get("spinner"),
        "terminal_draft": str(probe.get("terminal_draft") or ""),
        "prompt_screen": probe.get("prompt_screen"),
        "permission_mode": str(probe.get("permission_mode") or ""),
        "context_pct": probe.get("context_pct"),
        "away": probe.get("away"),
        "transcript_bound": bound,
        "subagents": subagents,
    }

    if not bound:
        if op == "chat_history":
            return {
                **base_meta,
                "events": [],
                "next_before_offset": None,
                "has_more": False,
                "end_offset": 0,
                "inode": 0,
                "size": 0,
            }
        return {
            **base_meta,
            "events": [],
            "offset": 0,
            "inode": 0,
            "size": 0,
            "compacted": bool(got.get("compacted")),
        }

    if op == "chat_history":
        want = max(1, min(500, int(params.get("limit") or 80)))
        eff_prov, events, next_before, has_more = _slice_tail_window(
            provider,
            got.get("records") or [],
            int(got.get("window_start") or 0),
            sess_id=session,
            want=want,
            allow_sidechain=False,
        )
        return {
            **base_meta,
            "provider": eff_prov,
            "events": events,
            "next_before_offset": next_before,
            "has_more": has_more,
            "end_offset": int(got.get("end_offset") or 0),
            "inode": int(got.get("inode") or 0),
            "size": int(got.get("size") or 0),
            "context_tokens": _latest_context_tokens(events),
        }

    try:
        adapter = get_adapter(provider)
    except ValueError:
        adapter = get_adapter("claude")

    # chat_delta
    raw_recs = [rec for rec in (got.get("records") or []) if isinstance(rec, dict)]
    events = adapter.parse_records(raw_recs, session_id=session)
    return {
        **base_meta,
        "provider": adapter.provider,
        "events": events,
        "offset": int(got.get("offset") or 0),
        "inode": int(got.get("inode") or 0),
        "size": int(got.get("size") or 0),
        "compacted": bool(got.get("compacted")),
        "context_tokens": _latest_context_tokens(events),
    }


def _runtime_call(
    br: Any,
    node_ip: str,
    op: str,
    params: dict[str, Any] | None = None,
    timeout: int = 25,
) -> dict[str, Any]:
    """Call `br.node_runtime_call` with seamless HTTP 404 fallback for older remote agents."""
    p = dict(params or {})
    try:
        res = br.node_runtime_call(node_ip, op, p, timeout)
    except Exception as exc:  # noqa: BLE001
        if not _is_runtime_404(exc):
            raise
        res = {"ok": False, "error": f"{type(exc).__name__}: {exc}"}

    if not _is_runtime_404(res):
        return res

    if op in (
        "chat_history",
        "chat_delta",
        "chat_subagent_history",
        "chat_capabilities",
        "chat_sessions",
        "chat_permission",
    ):
        return _remote_chat_probe_run(br, node_ip, op, p, timeout=timeout)
    if op == "list_extra_sessions":
        return {"ok": True, "structured": [], "native_pty": [], "legacy_agent": True}
    if op in (
        "chat_create",
        "pty_create",
        "pty_wake",
        "pty_reload",
        "pty_update_binding",
        "chat_handoff_to_structured",
        "chat_handoff_to_terminal",
    ):
        return {"ok": False, "error": _OLD_AGENT_RUNTIME_ERROR}
    return res


def _read_dispatch(kind: str, args: dict[str, Any], br: Any) -> Any:
    """The five reads, enumerated. The ONLY place that maps a kind to a bridge call.

    Shared by both child-side entries — the resident read agent (`_read_agent_child`,
    the serving path) and the hand-run `koreops.py probe --kind …` diagnostic. One
    implementation on purpose: two would be free to drift, and the drift would be in the
    code that decides what a read is allowed to touch.

    Explicit if/elif, never `getattr(br, kind)`: a child that can be told which function
    to call is a new hole, not a fix."""
    if kind == "alive":
        # The node TABLE, not `br.alive_ips()`: each row carries the alive/status facts
        # that `node_live` needs, which a bare IP list cannot.
        return br.kore_cluster().get("nodes", [])
    if kind in ("roster-registry", "roster-cluster"):
        return _roster_raw("cluster" if kind.endswith("cluster") else "registry", br)
    if kind == "read":
        if args.get("ansi"):
            # ROUND8: same pane, same read-only shell, higher fidelity. Explicitly a
            # BRANCH and not a different `kind`, because READ_VERBS / _PROBE_KINDS are
            # load-bearing lists that other suites assert on by equality — "a read of a
            # pane" did not become a new kind of access just because the client can now
            # render the colours.
            return _term_read(br, str(args["node_ip"]), str(args["name"]),
                              int(args.get("lines") or 120), bool(args.get("screen")),
                              window=(int(args["window"]) if args.get("window") is not None else None),
                              pane=(int(args["pane"]) if args.get("pane") is not None else None))
        return br.kore_read(str(args["node_ip"]), str(args["name"]),
                          int(args.get("lines") or 120))
    if kind == "status":
        return br.kore_status(str(args["node_ip"]), str(args["name"]))
    if kind == "unmanaged":
        # tmux sessions WITHOUT the prefix, for the "add an existing session" picker.
        return br.list_unmanaged(str(args["node_ip"]))
    if kind == "windows":
        return br.list_windows(str(args["node_ip"]), str(args["name"]))
    if kind == "panes":
        return br.list_panes(str(args["node_ip"]), str(args["name"]), int(args["window"]))
    if kind == "fs":
        # File browser: one of the fixed ops in `_FS_SCRIPT`, run on the node.
        return _fs_run(br, str(args["node_ip"]), dict(args.get("req") or {}))
    if kind == "chat":
        # Chat read ops (history / delta / capabilities): run in the isolated read child so a
        # wedged NFS/GPFS home mount behind ~/.claude or ~/.gemini can never stall server.py.
        op = str(args.get("op") or "")
        if op not in (
            "chat_history",
            "chat_delta",
            "chat_subagent_history",
            "chat_capabilities",
            "chat_sessions",
            "chat_models",
        ):
            raise KoreOpsError(f"refused: chat read op {op!r} not allowed")
        return _runtime_call(br, str(args["node_ip"]), op, dict(args.get("params") or {}), 25)
    raise KoreOpsError(f"refused: {kind!r} is not a probe kind")


def _probe_child(kind: str, args: dict[str, Any]) -> int:
    """One-shot child, for `koreops.py probe --kind …` typed by a human.

    NOT the serving path (that is the resident read agent) — it is the way to run one read
    in a throwaway child without going anywhere near the board's agents, which is what you
    want when you are debugging the agents themselves.

    Deliberately has no try/except: if the read crashes or raises, dying IS the contract."""
    data = _read_dispatch(kind, args, bridge())
    sys.stdout.write(PROBE_SENTINEL + json.dumps(data, ensure_ascii=False) + "\n")
    sys.stdout.flush()
    return 0


# ----------------------------------------------------------- write isolation
#
# ------------------------------------------------- Resident agents (write + read)
#
# The node-touching work runs in resident child processes so a crash there cannot take the
# dashboard with it: `/api/kore/roster` and `POST /api/kore/send` both reach a far node, and
# a far node can wedge or a subprocess can die under either.
#
# Writes can't just use one-child-per-call, and the reason is in bridge: `session_lock()`
# keeps one threading.Lock PER SESSION in module globals. Two children each get their own
# copy of that dict, so two concurrent sends to one pane would stop being serialized and
# their keystrokes would interleave into that pane. Losing the interlock to gain crash
# containment is not a trade worth making.
#
# So: exactly ONE resident child (the "write agent") owns bridge and therefore owns
# the locks. It reads one JSON request per line on stdin and answers sentinel-prefixed
# JSON lines on stdout, one thread per request — writes to different panes still run
# concurrently, writes to the SAME pane still queue behind one lock, exactly as before.
#
# Reads get a resident child too, for crash containment and latency rather than locking.
# Rather than copy ~200 lines of lifecycle, the lifecycle below is PARAMETERIZED by
# `_Role`: one implementation, two roles, and every piece of per-role mutable state
# (current agent, its lock, its generation counter) lives on the role object.
#
# Two things about that are load-bearing, not stylistic:
#
#   * `_Role.mu` is PER ROLE. `_agent_ensure()` spawns while holding it; one shared lock
#     would let one role's spawn block an unrelated role's spawn.
#   * `_Role.gen` is PER ROLE. Generations are reported to the caller and asserted on
#     (m46 case C: the first write is generation 1, its self-heal is generation 2). A
#     shared counter would make the first write generation 2, because `_validate()` ->
#     `alive_ips()` always reads before any write happens.
#
# Nothing ABOUT a role is visible to callers except through `meta()`: argv is
# [python, koreops.py, "write-agent"], the log is state/ccops/write-agent.log, meta is
# {isolated, pid, generation, up_s}, and the ack-then-retry rule is untouched.
#
# What stays HERE, in the parent, is everything that decides: policy() / _validate() /
# allowlist / protected_sessions / deny_nodes / rate limit / _audit() / the job ledger.
# A process that is expected to die must not be the one holding the rules.
#
# Lifecycle is koreops's own: spawned lazily on first use, respawned by the next caller
# after it dies. No systemd unit, no port, no second config file.

WRITE_SENTINEL = "<<<KOREOPS-WRITE>>>"
"""Same reason as PROBE_SENTINEL: a child can print log noise on stdout, so the agent's
real answers are the only lines carrying this prefix and everything else is log noise."""

AGENT_LOG = os.path.join(AUDIT_DIR, "write-agent.log")
READ_AGENT_LOG = os.path.join(AUDIT_DIR, "read-agent.log")


class _Agent:
    """Parent-side handle on one resident child. One instance per generation."""

    def __init__(self, role: "_Role", proc: subprocess.Popen, gen: int) -> None:
        self.role = role
        self.proc = proc
        self.gen = gen
        self.started_at = time.time()
        self.pending: dict[str, dict[str, Any]] = {}
        self.mu = threading.Lock()          # guards `pending` and death state (never held across pipe I/O)
        self.write_mu = threading.Lock()    # serializes stdin writes & close (lock order: write_mu -> mu)
        self.stdin_closed = False
        self.stdin_fd: int | None = None
        if proc.stdin is not None:
            try:
                fd = proc.stdin.fileno()
                os.set_blocking(fd, False)
                self.stdin_fd = fd
            except (OSError, ValueError, AttributeError):
                self.stdin_fd = None
        self.tail: deque[str] = deque(maxlen=60)
        self.dead = ""                  # readable death reason, set once by the reader
        self.dead_signal = ""           # "SIGABRT" etc, structured; "" if not signalled
        self.dead_rc: int | None = None

    def meta(self) -> dict[str, Any]:
        return {"isolated": True, "pid": self.proc.pid, "generation": self.gen,
                "up_s": round(time.time() - self.started_at, 1)}


class _Role:
    """Everything that differs between the write agent and the read agent.

    `cur` / `mu` / `gen` are the per-role mutable state that used to be the module
    globals `_agent` / `_agent_mu` / `_agent_gen`."""

    def __init__(self, cmd: str, log: str, label: str, sentinel: str,
                 log_cap_key: str) -> None:
        self.cmd = cmd                  # argv verb, also the thread-name prefix
        self.log = log
        self.label = label              # what the operator reads: 写代理 / 读代理
        self.sentinel = sentinel
        self.log_cap_key = log_cap_key
        self.cur: _Agent | None = None
        self.mu = threading.Lock()
        self.gen = 0


WRITE = _Role("write-agent", AGENT_LOG, "写代理", WRITE_SENTINEL,
              "write_agent_log_max_bytes")
READ = _Role("read-agent", READ_AGENT_LOG, "读代理", PROBE_SENTINEL,
             "read_agent_log_max_bytes")


_AGENT_LOG_Q: "deque[tuple[_Role, str]]" = deque(maxlen=1024)
_AGENT_LOG_MU = threading.Lock()
_AGENT_LOG_CV = threading.Condition(_AGENT_LOG_MU)
_AGENT_LOG_THREAD: threading.Thread | None = None


def _agent_log_flush_one(role: _Role, formatted: str) -> None:
    try:
        cap = max(4096, int(policy().get(role.log_cap_key, 1048576) or 1048576))
    except Exception:  # noqa: BLE001
        cap = 1048576
    log_dir = os.path.dirname(role.log) or AUDIT_DIR
    try:
        os.makedirs(log_dir, exist_ok=True)
        if os.path.getsize(role.log) > cap:
            os.replace(role.log, role.log + ".1")
    except OSError:
        pass
    try:
        with open(role.log, "a", encoding="utf-8") as f:
            f.write(formatted)
    except OSError:
        pass


def _agent_log_worker() -> None:
    while True:
        with _AGENT_LOG_CV:
            while not _AGENT_LOG_Q:
                _AGENT_LOG_CV.wait(timeout=1.0)
            role, formatted = _AGENT_LOG_Q.popleft()
        _agent_log_flush_one(role, formatted)


def _agent_log_write(role: _Role, line: str) -> None:
    """Host-local, non-blocking capped agent log writer (bounded ring; never stalls callers)."""
    global _AGENT_LOG_THREAD
    formatted = time.strftime("%Y-%m-%d %H:%M:%S ") + line.rstrip("\n") + "\n"
    with _AGENT_LOG_CV:
        if _AGENT_LOG_THREAD is None or not _AGENT_LOG_THREAD.is_alive():
            t = threading.Thread(target=_agent_log_worker, daemon=True, name="koreops-agent-log")
            _AGENT_LOG_THREAD = t
            t.start()
        _AGENT_LOG_Q.append((role, formatted))
        _AGENT_LOG_CV.notify()


def _agent_death_reason(a: _Agent, rc: int | None) -> str:
    """Readable, and it names the mechanism. "取不到" with no cause is how six days got
    spent on an empty panel; a write that fails must say what killed it."""
    sig = ""
    if rc is not None and rc < 0:
        try:
            sig = signal.Signals(-rc).name
        except ValueError:
            sig = f"signal {-rc}"
    a.dead_signal, a.dead_rc = sig, rc
    tail = next((ln.strip()[:300] for ln in reversed(a.tail) if ln.strip()), "")
    if sig == "SIGABRT":
        head = f"{a.role.label}被 SIGABRT 干掉了（子进程崩了）—— 看板本身没事"
    elif sig:
        head = f"{a.role.label}被 {sig} 干掉了 —— 看板本身没事"
    else:
        head = f"{a.role.label}退出码 {rc} —— 看板本身没事"
    return f"{head}：{tail}" if tail else head


def _agent_reader(a: _Agent) -> None:
    """Demultiplex the child's answers by request id until EOF.

    EOF means the child is gone, and then every request still waiting has to be failed
    with a reason — a dead agent must not leave callers parked on an Event nobody will
    ever set."""
    try:
        for raw in a.proc.stdout:                       # type: ignore[union-attr]
            if not raw.startswith(a.role.sentinel):
                if raw.strip():
                    _agent_log_write(a.role, "[stdout] " + raw.rstrip())
                continue
            try:
                msg = json.loads(raw[len(a.role.sentinel):])
            except json.JSONDecodeError as exc:
                _agent_log_write(a.role, f"[bad-answer] {exc}: {raw[:200]!r}")
                continue
            rid = str(msg.get("rid") or "")
            with a.mu:
                slot = a.pending.get(rid)
                if slot is None:
                    continue
                if msg.get("ack"):
                    slot["acked"] = True    # receipt of the request, not of the result
                    continue
                a.pending.pop(rid, None)
                slot["res"] = msg.get("res")
            slot["ev"].set()
    except (OSError, ValueError):
        pass
    finally:
        try:
            if a.proc.stdout is not None:
                a.proc.stdout.close()
        except (OSError, ValueError):
            pass
        try:
            rc = a.proc.wait(timeout=5.0)
        except (subprocess.TimeoutExpired, OSError):
            rc = a.proc.poll()
        death_msg = _agent_death_reason(a, rc)
        with a.mu:
            a.dead = death_msg
            waiting = list(a.pending.items())
            a.pending.clear()
        for _rid, slot in waiting:
            slot["res"] = {"ok": False, "error": death_msg, "agent_died": True}
            slot["ev"].set()
        _agent_log_write(a.role,
                         f"[agent] generation {a.gen} pid {a.proc.pid} exited: {death_msg}")


def _agent_stderr(a: _Agent) -> None:
    """Drain stderr, always. A child can be chatty; an unread pipe fills at 64K and then
    the agent blocks mid-write for reasons that look like a hung node."""
    try:
        for raw in a.proc.stderr:                       # type: ignore[union-attr]
            a.tail.append(raw.rstrip())
            _agent_log_write(a.role, "[stderr] " + raw.rstrip())
    except (OSError, ValueError):
        pass
    finally:
        try:
            if a.proc.stderr is not None:
                a.proc.stderr.close()
        except (OSError, ValueError):
            pass


def _agent_spawn(role: _Role) -> _Agent:
    cmd = [_probe_python(), os.path.abspath(__file__), role.cmd]
    proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE, text=True, bufsize=1,
                            env=_child_env(), start_new_session=True)
    role.gen += 1
    a = _Agent(role, proc, role.gen)
    threading.Thread(target=_agent_reader, args=(a,), daemon=True,
                     name=f"koreops-{role.cmd}{a.gen}-out").start()
    threading.Thread(target=_agent_stderr, args=(a,), daemon=True,
                     name=f"koreops-{role.cmd}{a.gen}-err").start()
    _agent_log_write(role, f"[agent] generation {a.gen} pid {proc.pid} up ({cmd[0]})")
    return a


def _agent_ensure(role: _Role) -> _Agent:
    """The self-heal: a dead agent is replaced by the next caller, and the caller that
    found the corpse pays for the respawn. The dashboard is never restarted for this."""
    with role.mu:
        a = role.cur
        if a is None or a.dead or a.proc.poll() is not None:
            role.cur = a = _agent_spawn(role)
        return a


def _write_pipe_bounded(fd: int, data: bytes, timeout: float) -> None:
    """Write all bytes to non-blocking pipe `fd` within `timeout` seconds, else raise TimeoutError."""
    deadline = time.monotonic() + max(0.2, float(timeout))
    view = memoryview(data)
    written = 0
    total = len(data)
    while written < total:
        rem = deadline - time.monotonic()
        if rem <= 0:
            raise TimeoutError(f"pipe write timed out after {timeout:.1f}s ({written}/{total}B)")
        _, wready, _ = select.select([], [fd], [], min(0.5, rem))
        if not wready:
            continue
        try:
            n = os.write(fd, view[written:])
        except BlockingIOError:
            continue
        if n <= 0:
            raise BrokenPipeError("short write to agent stdin")
        written += n


def _agent_send(
    a: _Agent,
    rid: str,
    slot: dict[str, Any],
    payload: dict[str, Any],
    *,
    write_timeout: float = 5.0,
) -> tuple[bool, str, bool]:
    """Register `rid` under `a.mu` and write JSON line to child stdin WITHOUT holding `a.mu`.

    Returns `(sent_ok, error_why, raced_dead)`.
    """
    wt = max(0.5, float(write_timeout))
    if not a.write_mu.acquire(timeout=wt):
        return False, f"{a.role.label}写通道阻塞超过 {wt:.1f}s", False
    try:
        with a.mu:
            if a.dead or a.stdin_closed:
                return False, a.dead or f"{a.role.label}通道已关闭", True
            a.pending[rid] = slot
        line = json.dumps(payload, ensure_ascii=False) + "\n"
        try:
            if a.stdin_fd is not None:
                _write_pipe_bounded(a.stdin_fd, line.encode("utf-8"), wt)
            elif a.proc.stdin is not None:
                a.proc.stdin.write(line)
                a.proc.stdin.flush()
            else:
                raise BrokenPipeError("agent stdin is None")
        except (OSError, ValueError, TimeoutError) as exc:
            with a.mu:
                a.pending.pop(rid, None)
            return False, f"{a.role.label}递不进去：{type(exc).__name__}: {exc}", False
        return True, "", False
    finally:
        a.write_mu.release()


def _agent_ping(a: _Agent, timeout: float = 2.0) -> bool:
    """Short liveness ping to distinguish a single slow node from a wedged agent child."""
    if a.dead or a.proc.poll() is not None:
        return False
    ping_rid = f"p{int(time.time() * 1000)}-{secrets.token_hex(3)}"
    pslot: dict[str, Any] = {"ev": threading.Event(), "res": None, "acked": False}
    sent_ok, _why, _dead = _agent_send(
        a, ping_rid, pslot, {"rid": ping_rid, "ping": True}, write_timeout=min(1.0, timeout)
    )
    if not sent_ok:
        return False
    if not pslot["ev"].wait(timeout):
        with a.mu:
            a.pending.pop(ping_rid, None)
        return False
    return bool(isinstance(pslot["res"], dict) and pslot["res"].get("pong"))


def _agent_kill(a: _Agent, why: str) -> None:
    """Retire a generation. SIGKILL pgrp + wait() FIRST so stdout/stderr hit EOF cleanly
    and any blocked pipe writer wakes immediately, then mark dead and close stdin safely."""
    _agent_log_write(a.role,
                     f"[agent] generation {a.gen} pid {a.proc.pid} retired: {why}")
    with a.role.mu:
        if a.role.cur is a:
            a.role.cur = None
    try:
        os.killpg(os.getpgid(a.proc.pid), signal.SIGKILL)
    except OSError:
        try:
            a.proc.kill()
        except OSError:
            pass
    try:
        a.proc.wait(timeout=2.0)
    except (subprocess.TimeoutExpired, OSError):
        pass
    with a.mu:
        if not a.dead:
            a.dead = f"{a.role.label}已回收：{why}"
    acquired = a.write_mu.acquire(timeout=2.0)
    try:
        a.stdin_closed = True
        a.stdin_fd = None
        if a.proc.stdin is not None:
            try:
                a.proc.stdin.close()
            except (OSError, ValueError):
                pass
    finally:
        if acquired:
            a.write_mu.release()


def _agent_timeout(verb: str, clean: dict[str, Any]) -> float:
    """A `send` that waits gets the caller's own budget plus a pad; everything else is a
    handful of round trips. Every parent timeout strictly exceeds child sh() + 15s HTTP slack."""
    pol = policy()
    pad = max(10.0, float(pol.get("write_agent_pad_s", 60.0)))
    if verb == "send" and clean.get("wait", True):
        send_to = max(1.0, float(clean.get("timeout") or pol.get("send_timeout_s", 300)))
        return max(5.0, send_to + pad)
    if verb == "input":
        # Child runs send/paste (20-25s + 15s HTTP slack) and optional capture (20s + 15s slack).
        child_s = max(float(pol.get("term_capture_timeout_s", 20.0)),
                      float(pol.get("input_send_timeout_s", 20.0)), 25.0)
        large_echo = int(clean.get("count") or 0) > 512 and bool(clean.get("echo", True))
        min_budget = (child_s * 2.0 + 35.0) if large_echo else (child_s + 20.0)
        return max(5.0, float(pol.get("input_timeout_s", 45.0)), min_budget)
    if verb == "resize":
        # Child calls br.sh(..., term_capture_timeout_s) + 15s HTTP slack.
        min_budget = float(pol.get("term_capture_timeout_s", 20.0)) + 20.0
        return max(5.0, float(pol.get("input_timeout_s", 45.0)), min_budget)
    if verb == "fs":
        # Must exceed fs_write_node_timeout_s (30s) + _sh_http's 15s slack + margin.
        min_budget = float(pol.get("fs_write_node_timeout_s", 30.0)) + 20.0
        return max(5.0, float(pol.get("fs_write_timeout_s", 60.0)), min_budget)
    return max(5.0, float(pol.get("write_timeout_s", 240.0)) + pad)


def _agent_call(verb: str, node_ip: str, name: str, clean: dict[str, Any]) -> dict[str, Any]:
    """Hand one already-validated write to the write agent and wait for its receipt.

    Never raises for agent trouble — same contract as `_read_call()`: the failure comes
    back as `{"ok": False, "error": <readable>}`, so the ledger gets a `failed` row with
    a cause instead of a request that silently vanished."""
    timeout = _agent_timeout(verb, clean)
    req = {"verb": verb, "node_ip": node_ip, "name": name, "params": clean}
    for attempt in (1, 2):
        try:
            a = _agent_ensure(WRITE)
        except OSError as exc:
            return {"ok": False, "error": f"写代理启动失败：{type(exc).__name__}: {exc}"}
        rid = f"r{int(time.time() * 1000)}-{secrets.token_hex(3)}"
        slot: dict[str, Any] = {"ev": threading.Event(), "res": None, "acked": False}
        sent_ok, why, raced_dead = _agent_send(
            a, rid, slot, {**req, "rid": rid}, write_timeout=min(5.0, timeout)
        )
        if raced_dead:
            continue                                      # raced a dying generation
        if not sent_ok:
            _agent_kill(a, why)
            if attempt == 1:
                continue
            return {"ok": False, "error": why, "agent": a.meta()}
        if not slot["ev"].wait(timeout):
            with a.mu:
                a.pending.pop(rid, None)
            if _agent_ping(a, timeout=2.0):
                return {"ok": False, "agent": a.meta(), "timed_out": True,
                        "error": f"远端 {verb} 超过 {timeout:.0f}s 没回执（写代理仍存活，未回收其他节点请求）；"
                                 f"这次 {verb} 的真实结果未知，先 read 一眼 pane 再决定重试"}
            _agent_kill(a, f"{verb} 超过 {timeout:.0f}s 没回执")
            return {"ok": False, "agent": a.meta(), "timed_out": True,
                    "error": f"写代理 {timeout:.0f}s 没给回执，已回收重建（看板没事）；"
                             f"这次 {verb} 的真实结果未知，先 read 一眼 pane 再决定重试"}
        res = slot["res"]
        if not isinstance(res, dict):
            return {"ok": False, "error": "写代理的回执不是一个 JSON 对象", "agent": a.meta()}
        if res.pop("agent_died", False) and attempt == 1 and not slot["acked"]:
            # Died before it even acknowledged the request: provably not executed, so a
            # retry cannot double-send keystrokes. An ACKED request is never retried —
            # "did it type half the message" is not a question a retry can answer.
            _agent_log_write(WRITE,
                             f"[agent] {verb} never acked before the agent died; retrying once")
            continue
        return {**res, "agent": a.meta()}
    return {"ok": False, "error": "写代理连起两次都没接住这次写 —— 这次写没有执行，"
                                  "原因看 state/ccops/write-agent.log"}


def _read_call(kind: str, args: dict[str, Any] | None = None) -> dict[str, Any]:
    """Run one read on the resident read agent and bring back its answer.

    Contract (every caller and every downstream `probe.*` reader depends on it):

        {"ok": True,  "probe": meta, "data": …}
        {"ok": False, "probe": meta, "error": <readable, names the mechanism>}

    `meta` carries `isolated: True` (the boundary is a process boundary) and the
    mechanical facts `pid` / `generation` / `up_s`.

    Retried ONCE, and only when the agent died without answering. Reads are idempotent
    so there is no ack rule to respect (unlike `_agent_call`), but a TIMEOUT is not
    retried: a hung read is not made less hung by asking twice, and doubling the wall
    clock on the way to the same answer is how a slow panel becomes a stuck one."""
    if kind not in _PROBE_KINDS:
        raise KoreOpsError(f"refused: {kind!r} is not a probe kind")
    timeout = _probe_timeout(kind)
    meta: dict[str, Any] = {"kind": kind, "isolated": True, "timeout_s": timeout}
    t0 = time.monotonic()
    last = ""
    for attempt in (1, 2):
        try:
            a = _agent_ensure(READ)
        except OSError as exc:
            meta.update(duration_s=round(time.monotonic() - t0, 2), timed_out=False)
            return {"ok": False, "probe": meta,
                    "error": f"读代理启动失败：{type(exc).__name__}: {exc}"}
        meta.update(a.meta())
        # A corpse's facts belong to the generation that produced them: if attempt 1 died
        # of SIGABRT and attempt 2 answers, the answer must not carry attempt 1's signal.
        meta.pop("signal", None)
        meta.pop("exit_code", None)
        rid = f"q{int(time.time() * 1000)}-{secrets.token_hex(3)}"
        slot: dict[str, Any] = {"ev": threading.Event(), "res": None, "acked": False}
        # The slot is held across the handoff AND the wait, not just the wait: the point
        # is to bound how many requests the child has in flight, and by the time stdin is
        # flushed the child has already started a thread for it.
        with _read_slot():
            sent_ok, why, raced_dead = _agent_send(
                a, rid, slot, {"rid": rid, "kind": kind, "args": args or {}},
                write_timeout=min(5.0, timeout),
            )
            if raced_dead:
                last = why
                continue                                  # raced a dying generation
            if not sent_ok:
                _agent_kill(a, why)
                last = why
                if attempt == 1:
                    continue
                meta.update(duration_s=round(time.monotonic() - t0, 2), timed_out=False)
                return {"ok": False, "probe": meta, "error": why}
            got = slot["ev"].wait(timeout)
        meta.update(duration_s=round(time.monotonic() - t0, 2))
        if not got:
            with a.mu:
                a.pending.pop(rid, None)
            meta["timed_out"] = True
            if _agent_ping(a, timeout=2.0):
                return {"ok": False, "probe": meta,
                        "error": f"远端 {kind} 读请求超过 {timeout:.0f}s 没回话（读代理仍存活）"}
            _agent_kill(a, f"{kind} 超过 {timeout:.0f}s 没回话")
            return {"ok": False, "probe": meta,
                    "error": f"读代理超过 {timeout:.0f}s 没回话，已回收重建（看板本身没事）"}
        meta["timed_out"] = False
        res = slot["res"] if isinstance(slot["res"], dict) else {}
        if res.get("agent_died"):
            # The crash path. `a.dead_*` were set by the reader thread while it was
            # collecting the corpse, so the signal is a FIELD here, not a substring of a
            # sentence — m45 asserts on `probe.signal == "SIGABRT"`.
            meta.update(exit_code=a.dead_rc)
            if a.dead_signal:
                meta["signal"] = a.dead_signal
            last = a.dead
            if attempt == 1:
                continue
            return {"ok": False, "probe": meta, "error": a.dead}
        if not res.get("ok"):
            return {"ok": False, "probe": meta,
                    "error": str(res.get("error") or "读代理没说清为什么失败")}
        return {"ok": True, "probe": meta, "data": res.get("data")}
    meta.setdefault("duration_s", round(time.monotonic() - t0, 2))
    meta.setdefault("timed_out", False)
    return {"ok": False, "probe": meta,
            "error": last or "读代理连起两次都没接住这次读 —— "
                             "原因看 state/ccops/read-agent.log"}


def _send_bytes_cmd(full: str, raw: bytes, window: int | None = None, pane: int | None = None) -> str:
    """Shell command that types the bytes `raw` into session `full`, on any tmux version.

    `send-keys -H <hex …>` (tmux >= 3.0) sends exact bytes. Older tmux lacks `-H`, so on
    failure we fall back to `send-keys -l` (literal, available far longer) with the same
    bytes rebuilt by POSIX `printf '%b'` from octal escapes. Nothing caller-supplied is
    quoted here: both encodings are generated from validated bytes, so the only characters
    that reach the shell are hex digits, backslashes and octal digits. The trailing `X`
    survives command substitution's newline stripping and is removed with `${k%X}`.
    """
    hexs = " ".join(f"{b:02x}" for b in raw)
    octs = "".join(f"\\0{b:03o}" for b in raw)
    tgt = _tgt(full, window, pane)
    return (f"{{ tmux send-keys -t {tgt} -H {hexs} 2>/dev/null || "
            f"{{ k=\"$(printf '%b' '{octs}X')\"; tmux send-keys -t {tgt} -l -- \"${{k%X}}\"; }}; }}")


def _tmux_paste_raw_bytes(
    br: Any,
    node_ip: str,
    full: str,
    raw: bytes,
    window: int | None = None,
    pane: int | None = None,
    timeout_s: int = 25,
) -> dict[str, Any]:
    """Deliver arbitrary-length raw terminal bytes to tmux via load-buffer + paste-buffer.

    Avoids shell MAX_ARG_STRLEN limits when pasting multi-KB payloads while preserving
    exact raw bytes (UTF-8, newlines, bracketed-paste sequences from xterm.js).
    """
    tgt = _tgt(full, window, pane)
    buf_name = f"kore_in_{os.getpid()}_{secrets.token_hex(8)}"
    chunk_raw = 24576  # 24 KiB raw -> ~32 KiB base64, safely under 128 KiB MAX_ARG_STRLEN
    if len(raw) <= chunk_raw:
        b64 = base64.b64encode(raw).decode("ascii")
        cmd = (
            f"python3 -I -c 'import base64,subprocess,sys; "
            f"p=subprocess.run([\"tmux\",\"load-buffer\",\"-b\",sys.argv[1],\"-\"], "
            f"input=base64.b64decode(sys.argv[2])); sys.exit(p.returncode)' "
            f"{buf_name} {b64} && {{ tmux paste-buffer -d -b {buf_name} -t {tgt} || "
            f"{{ rc=$?; tmux delete-buffer -b {buf_name} 2>/dev/null || true; exit $rc; }}; }}"
        )
        return br.sh(node_ip, cmd, timeout_s)
    first = True
    for i in range(0, len(raw), chunk_raw):
        b64 = base64.b64encode(raw[i:i + chunk_raw]).decode("ascii")
        cmd = (
            f"python3 -I -c 'import base64,subprocess,sys; "
            f"p=subprocess.run([\"tmux\",\"load-buffer\",\"-b\",sys.argv[1],\"-\"], "
            f"input=base64.b64decode(sys.argv[2])); sys.exit(p.returncode)' "
            f"{buf_name} {b64}"
        ) if first else (
            f"python3 -I -c 'import base64,subprocess,sys; "
            f"prev=subprocess.run([\"tmux\",\"show-buffer\",\"-b\",sys.argv[1]],capture_output=True).stdout; "
            f"p=subprocess.run([\"tmux\",\"load-buffer\",\"-b\",sys.argv[1],\"-\"], "
            f"input=prev+base64.b64decode(sys.argv[2])); sys.exit(p.returncode)' "
            f"{buf_name} {b64}"
        )
        r = br.sh(node_ip, cmd, timeout_s)
        if int(r.get("rc") or 0) != 0:
            br.sh(node_ip, f"tmux delete-buffer -b {buf_name} 2>/dev/null || true", 10)
            return r
        first = False
    r = br.sh(node_ip, f"tmux paste-buffer -d -b {buf_name} -t {tgt}", timeout_s)
    if int(r.get("rc") or 0) != 0:
        br.sh(node_ip, f"tmux delete-buffer -b {buf_name} 2>/dev/null || true", 10)
    return r


def _input_apply(br: Any, node_ip: str, name: str, p: dict[str, Any]) -> dict[str, Any]:
    """Type validated codepoints into a pane and bring back the screen they produced.

    Runs in the WRITE agent, under bridge's per-session lock, for the same reason
    `kore_send` does: two viewers typing into one pane must not interleave half a keystroke
    sequence (an arrow key is three bytes; ESC alone means something else entirely).

    One `sh()` call does send + settle + geometry + capture. Not three: the echo has to be
    the screen THIS keystroke produced, and three round trips would be three different
    screens, the last of which could already include somebody else's keystroke.

    ROUND10: `echo=False` drops the settle and the capture — see the branch below. The
    caller that asks for it is one that already has a byte stream on the same pane, so the
    screen in the receipt would be both redundant and older than what it is already
    showing. Nothing else about the call changes.
    """
    br.validate_ip(node_ip)
    full = br.norm_name(name)
    window = _window_arg(p)
    pane = _pane_arg(p)
    pol = policy()
    settle = float(pol.get("input_settle_s", 0.12))
    hx = str(p.get("hex") or "")
    if not HEX_RE.match(hx):
        # Belt and braces: this already went through _validate_params in the parent. The
        # child re-checks because it is the process that holds the shell, and "the caller
        # validated it" is not a property the shell can see.
        return {"ok": False, "error": f"refused: hex {hx[:40]!r} is not a codepoint list"}
    # ROUND8 阶段2，真目标实测逼出来的一行：tmux 3.4 的 `send-keys -H` 收的是**字节**，
    # 不是码点 —— man 的原话是 "a hexadecimal number for an ASCII character"。实测
    # `send-keys -H 952e`（键）退出码 0、屏上一个字都不出：它不报错，它静悄悄地吞掉。
    # 所以在挨着 tmux 的这一行把码点按 UTF-8 展开，送过去的正是一个真终端在有人用输入法
    # 打出「键」时放到 tty 上的东西（e9 94 ae）。
    # 线上协议故意不改（浏览器发的仍是码点，一个汉字一个键）：码点才是「一次按键」的单位，
    # 字节只是 tmux 这一层的方言，翻译就该发生在方言的边界上，而不是让浏览器去懂 tmux。
    try:
        if bool(p.get("raw_bytes", False)):
            raw = bytes(int(c, 16) for c in hx.split(" ") if c)
        else:
            raw = b"".join(chr(int(c, 16)).encode("utf-8") for c in hx.split(" ") if c)
    except (ValueError, OverflowError, UnicodeEncodeError) as exc:
        return {"ok": False, "error": f"refused: hex {hx[:40]!r} 翻不成 UTF-8：{exc}"}
    # ROUND10：回执里那一屏现在是**可选的**，默认仍然带（`echo` 不传 = True，所以老的
    # 调用方、CLI、bridge 那边一个字都不用改）。
    # 为什么要有这条路：ROUND10 之前，浏览器唯一能看见自己打的字的办法就是这一屏 ——
    # 服务端的行 diff 是拿它自己上一拍抓的屏比出来的，一个刚打进去的字在它眼里不算「变了」。
    # 所以每一发按键都得等 settle + 抓一整屏，真板子实测 140ms/批（0.12s 是 settle，剩下
    # 是抓屏），而客户端一次只许一发在路上 —— 连打的时候是一卡一卡地往外蹦，owner 的原话
    # 是「发送好像 也有点不正常」。
    # 字节流（`tap`，tmux 控制模式）上来之后那一屏就是死重：对面产生的字节 1.5-2.0ms 就
    # 到驱动了（实测），回执再带一屏回来，带的还是**更旧**的那一瞬。所以让调用方说一声
    # 「我有别的路看屏」，这一发就只剩 send-keys 本身。
    # 省掉的只有「看」，没有省掉任何一道闸：Bearer + POST + confirm、_validate 的码点字母
    # 表、600/min、per-session lock，上面每一行都照跑。ok 仍然是真的 —— rc≠0 就是没落下去。
    # Native PTY route via cached BackendRouter: zero redundant pty_list calls per keystroke.
    if window is None and pane is None:
        try:
            from kore.backends.router import default_router  # noqa: PLC0415
            routed = default_router.write_pty_input(
                br, node_ip, full, raw, len([c for c in hx.split(" ") if c]),
            )
            if routed is not None:
                return routed
        except Exception:  # noqa: BLE001 - fall through to tmux
            pass
    if not bool(p.get("echo", True)):
        timeout_s = int(pol.get("input_send_timeout_s", 20))
        with br.session_lock(node_ip, full):
            if len(raw) > 512:
                r = _tmux_paste_raw_bytes(br, node_ip, full, raw, window, pane, timeout_s=max(timeout_s, 25))
            else:
                r = br.sh(node_ip, _send_bytes_cmd(full, raw, window, pane), timeout_s)
        rc = int(r.get("rc") or 0)
        err = (r.get("stderr") or "").strip()
        return {"ok": rc == 0, "echo": False, "screen_only": True,
                "error": "" if rc == 0 else (err or f"tmux send-keys 退出码 {rc}")[:200],
                "sent_codepoints": len([c for c in hx.split(" ") if c]),
                "sent_bytes": len(raw)}
    if len(raw) > 512:
        with br.session_lock(node_ip, full):
            r_in = _tmux_paste_raw_bytes(br, node_ip, full, raw, window, pane, timeout_s=25)
            if int(r_in.get("rc") or 0) != 0:
                return {"ok": False, "error": (r_in.get("stderr") or "tmux paste-buffer failed")[:200]}
            r = br.sh(node_ip,
                      _term_cmd(full, 0, True, settle=f"sleep {settle:.3f}; ", window=window, pane=pane),
                      int(pol.get("term_capture_timeout_s", 20)))
    else:
        settle_cmd = f"{_send_bytes_cmd(full, raw, window, pane)}; sleep {settle:.3f}; "
        with br.session_lock(node_ip, full):
            r = br.sh(node_ip,
                      _term_cmd(full, 0, True, settle=settle_cmd, window=window, pane=pane),
                      int(pol.get("term_capture_timeout_s", 20)))
    res = _term_parse(br, node_ip, full, r.get("stdout") or "", r.get("stderr") or "",
                      True, int(pol.get("term_max_bytes", 262144)))
    res["sent_codepoints"] = len(hx.split(" "))
    res["sent_bytes"] = len(raw)
    return res


def _resize_apply(br: Any, node_ip: str, name: str, p: dict[str, Any]) -> dict[str, Any]:
    """Borrow the far window at `cols`×`rows` (or hand it back), and bring back the screen.

    Same shape as `_input_apply` and for the same reasons: one `sh()` so the geometry in
    the receipt is the geometry this call created (two round trips could straddle somebody
    else's resize), and under the per-session lock so a resize cannot land between a
    keystroke and its capture.

    The window follows whoever is using it — the semantics tmux >= 3.1 calls
    `window-size latest`, emulated here so it works on every version:
      * BORROW (`auto` false): the dashboard is in focus. `tmux resize-window` fits the
        window to the browser's box; tmux pins the window's `window-size` to `manual`, so
        it stays at the browser's size while the browser is being used (an attached
        terminal sees the browser's geometry for that time);
      * RELEASE (`auto` true): the dashboard lost focus / went to the background / closed
        the pane. The window option is UNSET (`set-option -w -u`), which hands sizing back
        to the user's own tmux default on every version — no version-specific value such as
        `latest` (3.1+) is ever written. An attached terminal immediately gets its size
        back; with no terminal attached tmux keeps the current geometry.

    Portability: `resize-window` / `window-size` need tmux >= 2.9. On older tmux both fail
    silently (stderr dropped) and the browser shows the window at its own size.
    """
    br.validate_ip(node_ip)
    full = br.norm_name(name)
    window = _window_arg(p)
    pane = _pane_arg(p)
    pol = policy()
    cols, rows = int(p.get("cols") or 0), int(p.get("rows") or 0)
    auto = bool(p.get("auto"))
    # %d, not a string: the only characters that can reach the far shell from here are
    # digits. The bounds were checked in the parent; re-check the shape in the process that
    # actually holds the shell, like _input_apply does.
    if not (0 < cols < 10000 and 0 < rows < 10000):
        return {"ok": False, "error": f"refused: resize {cols}x{rows} is not a geometry"}
    if window is None and pane is None:
        try:
            from kore.backends.router import default_router  # noqa: PLC0415
            routed = default_router.resize_pty(
                br, node_ip, full, cols, rows,
                auto=auto, owner=str(p.get("owner") or ""),
            )
            if routed is not None:
                return routed
        except Exception:  # noqa: BLE001 - fall through to tmux
            pass
    tgt = _tgt(full, window)
    pre = f"tmux resize-window -t {tgt} -x {cols:d} -y {rows:d} 2>/dev/null; "
    if auto:
        # Order matters: resize first, then unset. With no terminal attached the unset
        # keeps this geometry; with one attached, the window follows that terminal.
        pre += f"tmux set-option -t {tgt} -w -u window-size 2>/dev/null; "
    with br.session_lock(node_ip, full):
        r = br.sh(node_ip,
                  _term_cmd(full, 0, True, settle=pre, window=window, pane=pane),
                  int(pol.get("term_capture_timeout_s", 20)))
    res = _term_parse(br, node_ip, full, r.get("stdout") or "", r.get("stderr") or "",
                      True, int(pol.get("term_max_bytes", 262144)))
    res["asked"] = {"cols": cols, "rows": rows, "auto": auto}
    return res


def _manage_apply(br: Any, node_ip: str, name: str, p: dict[str, Any]) -> dict[str, Any]:
    """Run one validated tmux window/pane management command (rename/new/kill/split). Under the
    per-session lock, like input/resize, so a management command can't land between a keystroke
    and its capture."""
    br.validate_ip(node_ip)
    full = br.norm_name(name)
    with br.session_lock(node_ip, full):
        return br.tmux_manage(node_ip, name, str(p.get("action") or ""),
                              window=p.get("window"), pane=p.get("pane"),
                              title=str(p.get("title") or ""), direction=str(p.get("dir") or "h"),
                              cols=p.get("cols"), rows=p.get("rows"))


def _resolve_verified_tmux_pane(br: Any, node_ip: str, full: str, pane: str) -> tuple[str | None, str]:
    """Resolve tmux target for chat writes, verifying that any `%N` pane belongs to session `full`.

    Prevents cross-session pane targeting (which would bypass `protected_sessions` and `session_lock`).
    """
    ps = str(pane or "").strip()
    if not ps:
        return full, ""
    if not PANE_ID_RE.match(ps):
        return None, f"refused: invalid pane id {ps!r}"
    r = br.sh(node_ip, f"tmux display-message -p -t {ps} '#{{session_name}}' 2>/dev/null", 10)
    owner = (r.get("stdout") or "").strip() if isinstance(r, dict) else ""
    rc = int(r.get("rc") or 0) if isinstance(r, dict) else 1
    if rc != 0 or owner != full:
        return None, f"refused: pane {ps} does not belong to session {full}"
    return ps, ""


def _strip_bracketed_paste_markers(text: str) -> str:
    """Strip embedded bracketed-paste ESC markers so payload text cannot break out of paste mode."""
    return str(text or "").replace("\x1b[200~", "").replace("\x1b[201~", "")


def _tmux_deliver_chat_text(br: Any, node_ip: str, full: str, text: str, pane: str = "") -> dict[str, Any]:
    """Deliver arbitrary (possibly multiline / long UTF-8) chat text into a tmux pane safely.

    Strips embedded bracketed-paste markers, chunks base64 payloads below 32 KiB per
    `sh -c` call (well under MAX_ARG_STRLEN 128 KiB), loads into a session-unique tmux
    paste buffer, pastes with bracketed paste (`-p`), deletes the buffer, and waits
    0.18s (clearing codex-rs/tui's ~100-150ms paste-burst detector) before sending Enter.
    """
    safe_text = _strip_bracketed_paste_markers(text)
    raw = safe_text.encode("utf-8")
    tgt, pane_err = _resolve_verified_tmux_pane(br, node_ip, full, pane)
    if tgt is None:
        return {"ok": False, "error": pane_err}
    # Canonical exact target: `%N` for pane IDs, `=<session>:` for session names (avoids prefix collision).
    exact_tgt = tgt if tgt.startswith("%") else f"={tgt}:"
    # Exit tmux copy-mode first if the user scrolled up in Terminal view — otherwise tmux
    # silently swallows paste-buffer and Enter until copy-mode is exited (learned from cccr).
    br.sh(node_ip, f"[ \"$(tmux display-message -p -t {exact_tgt} '#{{pane_in_mode}}' 2>/dev/null)\" = '1' ] && tmux copy-mode -q -t {exact_tgt} || true", 10)
    buf_name = f"kore_chat_{os.getpid()}_{secrets.token_hex(8)}"
    chunk_raw = 24576  # 24 KiB raw -> ~32 KiB base64, safely under 128 KiB MAX_ARG_STRLEN
    if len(raw) <= 1024 and "\n" not in safe_text and "\r" not in safe_text:
        # Fast path for single-line messages; 0.18s delay clears codex-rs/tui paste-burst window (~100-150ms)
        r = br.sh(node_ip, f"{_send_bytes_cmd(exact_tgt, raw)}; sleep 0.18; tmux send-keys -t {exact_tgt} Enter", 25)
        if int(r.get("rc") or 0) != 0:
            return {"ok": False, "error": (r.get("stderr") or "tmux send-keys failed")[:200]}
        br.mark_busy(node_ip, full)
        return {"ok": True, "runtime": "tmux", "sent_bytes": len(raw)}

    # Multiline or large payload: stream base64 chunks into a named tmux buffer
    first = True
    for i in range(0, len(raw), chunk_raw):
        b64 = base64.b64encode(raw[i:i + chunk_raw]).decode("ascii")
        flag = "" if first else "-a "
        cmd = (
            f"python3 -I -c 'import base64,subprocess,sys; "
            f"p=subprocess.run([\"tmux\",\"load-buffer\",\"-b\",sys.argv[1],\"-\"], "
            f"input=base64.b64decode(sys.argv[2])); sys.exit(p.returncode)' "
            f"{buf_name} {b64}"
        ) if first else (
            f"python3 -I -c 'import base64,subprocess,sys; "
            f"prev=subprocess.run([\"tmux\",\"show-buffer\",\"-b\",sys.argv[1]],capture_output=True).stdout; "
            f"p=subprocess.run([\"tmux\",\"load-buffer\",\"-b\",sys.argv[1],\"-\"], "
            f"input=prev+base64.b64decode(sys.argv[2])); sys.exit(p.returncode)' "
            f"{buf_name} {b64}"
        )
        del flag
        r = br.sh(node_ip, cmd, 25)
        if int(r.get("rc") or 0) != 0:
            br.sh(node_ip, f"tmux delete-buffer -b {buf_name} 2>/dev/null || true", 10)
            return {"ok": False, "error": (r.get("stderr") or "tmux load-buffer failed")[:200]}
        first = False
    r = br.sh(
        node_ip,
        f"tmux paste-buffer -d -p -b {buf_name} -t {exact_tgt} && sleep 0.18 && tmux send-keys -t {exact_tgt} Enter",
        25,
    )
    if int(r.get("rc") or 0) != 0:
        br.sh(node_ip, f"tmux delete-buffer -b {buf_name} 2>/dev/null || true", 10)
        return {"ok": False, "error": (r.get("stderr") or "tmux paste-buffer failed")[:200]}
    br.mark_busy(node_ip, full)
    return {"ok": True, "runtime": "tmux", "sent_bytes": len(raw)}


def _native_pty_deliver_chat_text(
    br: Any,
    node_ip: str,
    full: str,
    text: str,
    *,
    submit_delay_ms: int = 150,
) -> dict[str, Any]:
    """Deliver chat text + delayed submit CR to a native-pty session cleanly.

    Passes `bracketed_paste=True, submit=True, submit_delay_ms=150` so the daemon gates
    bracketed paste on `sess.vt.bracketed_paste` and schedules a non-blocking CR timer.
    Falls back gracefully on older remote daemons that reject extra kwargs by splitting
    text + `time.sleep(0.16)` + `b"\\r"`.
    """
    safe_text = _strip_bracketed_paste_markers(text)
    payload = safe_text.encode("utf-8")
    req = {
        "session": full,
        "data_b64": base64.b64encode(payload).decode("ascii"),
        "bracketed_paste": True,
        "submit": True,
        "submit_delay_ms": int(submit_delay_ms),
    }
    fallback_needed = False
    wr: dict[str, Any] = {}
    try:
        wr = _runtime_call(br, node_ip, "pty_write", req, timeout=20)
        if not wr.get("ok"):
            err_low = str(wr.get("error") or "").lower()
            if any(
                tok in err_low
                for tok in ("submit_delay_ms", "unexpected keyword", "typeerror", "unknown argument")
            ):
                fallback_needed = True
    except TypeError:
        fallback_needed = True

    if fallback_needed:
        sent_total = 0
        if payload:
            w1 = _runtime_call(
                br,
                node_ip,
                "pty_write",
                {"session": full, "data_b64": base64.b64encode(payload).decode("ascii")},
                timeout=20,
            )
            if not w1.get("ok"):
                return {
                    "ok": False,
                    "runtime": "native-pty",
                    "error": str(w1.get("error") or "pty text write failed"),
                    "sent_bytes": 0,
                }
            sent_total += int(w1.get("sent_bytes") or len(payload))
            time.sleep(0.16)
        w2 = _runtime_call(
            br,
            node_ip,
            "pty_write",
            {"session": full, "data_b64": base64.b64encode(b"\r").decode("ascii")},
            timeout=15,
        )
        return {
            "ok": bool(w2.get("ok")),
            "runtime": "native-pty",
            "error": str(w2.get("error") or ""),
            "sent_bytes": sent_total + (int(w2.get("sent_bytes") or 1) if w2.get("ok") else 0),
        }

    return {
        "ok": bool(wr.get("ok")),
        "runtime": "native-pty",
        "error": str(wr.get("error") or ""),
        "sent_bytes": int(wr.get("sent_bytes") or len(payload)),
    }


def _append_attachment_paths(text: str, attachments: list[dict[str, Any]] | None) -> str:
    if not attachments:
        return text
    att_paths = [str(a.get("path") or a.get("url") or "") for a in attachments if isinstance(a, dict)]
    att_paths = [ap for ap in att_paths if ap]
    if not att_paths:
        return text
    suffix = " ".join(att_paths)
    return f"{text}\n{suffix}".strip() if text else suffix


def _chat_write_exec(br: Any, node_ip: str, name: str, p: dict[str, Any]) -> dict[str, Any]:
    """Execute one validated chat write op inside the resident write agent."""
    br.validate_ip(node_ip)
    full = br.norm_name(name)
    op = str(p.get("op") or "")
    if op == "handoff":
        target_runtime = str(p.get("target_runtime") or "structured")
        mode = str(p.get("mode") or "resume")
        new_name = str(p.get("new_name") or "").strip()
        if target_runtime == "structured":
            with br.session_lock(node_ip, full):
                target_full = br.norm_name(new_name) if new_name else br.norm_name(f"{name}-chat")
                ho_payload: dict[str, Any] = {
                    "source_session": full,
                    "new_name": target_full,
                    "mode": mode,
                }
                for k in ("pane", "provider", "binary", "extra_args", "env"):
                    if p.get(k):
                        ho_payload[k] = p[k]
                res = _runtime_call(br, node_ip, "chat_handoff_to_structured", ho_payload, timeout=60)
                if not res.get("ok"):
                    return res
                srec = res.get("session") or {}
                br.register(target_full, node_ip, str(srec.get("cwd") or "~"),
                            str(srec.get("role") or ""),
                            provider=str(srec.get("provider") or "agy"),
                            runtime="structured", view="chat")
                return {
                    "ok": True,
                    "name": target_full,
                    "runtime": "structured",
                    "provider": srec.get("provider", "agy"),
                    "provider_session_id": srec.get("provider_session_id", ""),
                }
        if target_runtime in ("tmux", "native-pty"):
            term_payload: dict[str, Any] = {
                "source_session": full,
                "mode": mode,
            }
            if p.get("pane"):
                term_payload["pane"] = str(p["pane"])
            with br.session_lock(node_ip, full):
                info = _runtime_call(br, node_ip, "chat_handoff_to_terminal", term_payload, timeout=20)
            if not info.get("ok"):
                return info
            # Release session_lock(node_ip, full) BEFORE calling br.kore_start() to prevent
            # self-deadlock when target_full == full or nested session locking occurs.
            target_full = br.norm_name(new_name) if new_name else br.norm_name(f"{name}-term")
            eff_bin, eff_args, eff_env = _validate_launch_overrides(
                p.get("binary") if p.get("binary") else info.get("binary"),
                (
                    p.get("extra_args")
                    if isinstance(p.get("extra_args"), list)
                    else (info.get("extra_args") if isinstance(info.get("extra_args"), list) else None)
                ),
                (
                    p.get("env")
                    if isinstance(p.get("env"), dict)
                    else (info.get("env") if isinstance(info.get("env"), dict) else None)
                ),
            )
            started = br.kore_start(
                node_ip,
                target_full,
                str(info.get("cwd") or "~"),
                "",
                provider=str(p.get("provider") or info.get("provider") or "claude"),
                runtime=target_runtime,
                view="terminal",
                resume_id=str(info.get("provider_session_id") or ""),
                binary=eff_bin,
                extra_args=eff_args or None,
                env=eff_env or None,
            )
            if not started.get("ok"):
                return started
            return {
                "ok": True,
                "name": target_full,
                "runtime": target_runtime,
                "provider": p.get("provider") or info.get("provider", "claude"),
                "provider_session_id": info.get("provider_session_id", ""),
            }
        return {"ok": False, "error": f"unsupported target_runtime {target_runtime!r}"}

    with br.session_lock(node_ip, full):
        if op == "send":
            text = str(p.get("text") or "")
            pane = str(p.get("pane") or "")
            attachments = p.get("attachments") if isinstance(p.get("attachments"), list) else None
            # 1. Try structured runtime first (404 on old agents falls back cleanly to tmux)
            extra = _runtime_call(br, node_ip, "list_extra_sessions", {}, timeout=10)
            struct_names = {str(s.get("name") or "") for s in (extra.get("structured") or [])}
            pty_names = {str(s.get("name") or "") for s in (extra.get("native_pty") or [])}
            if full in struct_names or name in struct_names:
                send_payload: dict[str, Any] = {"session": full, "text": text}
                if attachments:
                    send_payload["attachments"] = attachments
                for k in ("model", "effort", "runtime_mode", "interaction_mode", "service_tier"):
                    if p.get(k):
                        send_payload[k] = str(p[k])
                return _runtime_call(br, node_ip, "chat_send", send_payload, timeout=30)
            tmux_text = _append_attachment_paths(text, attachments)
            if full in pty_names:
                return _native_pty_deliver_chat_text(br, node_ip, full, tmux_text, submit_delay_ms=150)
            if not br.has_session(node_ip, full):
                return {"ok": False, "error": f"session {full!r} not found on {node_ip}"}
            return _tmux_deliver_chat_text(br, node_ip, full, tmux_text, pane=pane)

        if op == "cancel":
            force = bool(p.get("force", False))
            pane = str(p.get("pane") or "")
            extra = _runtime_call(br, node_ip, "list_extra_sessions", {}, timeout=10)
            struct_names = {str(s.get("name") or "") for s in (extra.get("structured") or [])}
            pty_names = {str(s.get("name") or "") for s in (extra.get("native_pty") or [])}
            if full in struct_names or name in struct_names:
                return _runtime_call(br, node_ip, "chat_cancel", {"session": full, "force": force}, timeout=15)
            if full in pty_names:
                return _runtime_call(
                    br, node_ip, "pty_write",
                    {"session": full, "data_b64": base64.b64encode(b"\x03").decode("ascii")},
                    timeout=15,
                )
            if br.has_session(node_ip, full):
                tgt, pane_err = _resolve_verified_tmux_pane(br, node_ip, full, pane)
                if tgt is None:
                    return {"ok": False, "error": pane_err}
                br.send_keys(node_ip, tgt, key="C-c")
                return {"ok": True, "name": full, "runtime": "tmux", "sent_key": "C-c"}
            return {"ok": False, "error": f"session {full!r} not found on {node_ip}"}

        if op == "permission":
            perm_payload: dict[str, Any] = {
                "session": full,
                "request_id": str(p.get("request_id") or ""),
                "decision": str(p.get("decision") or "decline"),
                "option_id": str(p.get("option_id") or ""),
            }
            if p.get("feedback"):
                perm_payload["feedback"] = str(p["feedback"])
            if isinstance(p.get("answers"), dict):
                perm_payload["answers"] = dict(p["answers"])
            if p.get("pane"):
                pane_v = str(p["pane"])
                tgt_p, pane_err = _resolve_verified_tmux_pane(br, node_ip, full, pane_v)
                if tgt_p is None:
                    return {"ok": False, "error": pane_err}
                perm_payload["pane"] = tgt_p
            if p.get("interrupt") is not None:
                perm_payload["interrupt"] = bool(p["interrupt"])
            return _runtime_call(br, node_ip, "chat_permission", perm_payload, timeout=15)

        if op == "set_mode":
            extra = _runtime_call(br, node_ip, "list_extra_sessions", {}, timeout=10)
            struct_names = {str(s.get("name") or "") for s in (extra.get("structured") or [])}
            if full in struct_names or name in struct_names:
                return _runtime_call(br, node_ip, "chat_set_mode", {
                    "session": full,
                    "runtime_mode": str(p.get("runtime_mode") or ""),
                    "interaction_mode": str(p.get("interaction_mode") or ""),
                }, timeout=15)
            return {
                "ok": True,
                "supported": False,
                "runtime": "tmux",
                "runtime_mode": str(p.get("runtime_mode") or ""),
                "interaction_mode": str(p.get("interaction_mode") or ""),
            }

        if op == "set_model":
            extra = _runtime_call(br, node_ip, "list_extra_sessions", {}, timeout=10)
            struct_names = {str(s.get("name") or "") for s in (extra.get("structured") or [])}
            pty_names = {str(s.get("name") or "") for s in (extra.get("native_pty") or [])}
            if full in struct_names or name in struct_names:
                return _runtime_call(br, node_ip, "chat_set_model", {
                    "session": full,
                    "model": str(p.get("model") or ""),
                    "effort": str(p.get("effort") or ""),
                    "service_tier": str(p.get("service_tier") or ""),
                }, timeout=15)
            model_val = str(p.get("model") or "").strip()
            if full in pty_names:
                if model_val:
                    wr = _native_pty_deliver_chat_text(br, node_ip, full, f"/model {model_val}", submit_delay_ms=150)
                    return {**wr, "model": model_val}
                return {"ok": True, "supported": False, "runtime": "native-pty", "model": model_val}
            if model_val and br.has_session(node_ip, full):
                return _tmux_deliver_chat_text(br, node_ip, full, f"/model {model_val}", pane=str(p.get("pane") or ""))
            return {"ok": True, "supported": False, "runtime": "tmux", "model": model_val}

        if op == "compact":
            instructions = str(p.get("instructions") or "").strip()
            extra = _runtime_call(br, node_ip, "list_extra_sessions", {}, timeout=10)
            struct_names = {str(s.get("name") or "") for s in (extra.get("structured") or [])}
            pty_names = {str(s.get("name") or "") for s in (extra.get("native_pty") or [])}
            if full in struct_names or name in struct_names:
                return _runtime_call(br, node_ip, "chat_compact", {
                    "session": full,
                    "instructions": instructions,
                }, timeout=30)
            if full in pty_names:
                cmd = f"/compact {instructions}" if instructions else "/compact"
                return _native_pty_deliver_chat_text(br, node_ip, full, cmd, submit_delay_ms=150)
            if br.has_session(node_ip, full):
                cmd = f"/compact {instructions}" if instructions else "/compact"
                return _tmux_deliver_chat_text(br, node_ip, full, cmd, pane=str(p.get("pane") or ""))
            return {"ok": False, "error": f"session {full!r} not found on {node_ip}"}

        if op == "steer":
            text = str(p.get("text") or "").strip()
            interrupt = bool(p.get("interrupt", False))
            pane = str(p.get("pane") or "")
            attachments = p.get("attachments") if isinstance(p.get("attachments"), list) else None
            extra = _runtime_call(br, node_ip, "list_extra_sessions", {}, timeout=10)
            struct_names = {str(s.get("name") or "") for s in (extra.get("structured") or [])}
            pty_names = {str(s.get("name") or "") for s in (extra.get("native_pty") or [])}
            if full in struct_names or name in struct_names:
                steer_payload: dict[str, Any] = {
                    "session": full,
                    "text": text,
                    "interrupt": interrupt,
                }
                if attachments:
                    steer_payload["attachments"] = attachments
                return _runtime_call(br, node_ip, "chat_steer", steer_payload, timeout=30)
            steer_text = _append_attachment_paths(text, attachments)
            if full in pty_names:
                if interrupt:
                    esc_wr = _runtime_call(
                        br, node_ip, "pty_write",
                        {
                            "session": full,
                            "data_b64": base64.b64encode(b"\x1b").decode("ascii"),
                        },
                        timeout=15,
                    )
                    if not esc_wr.get("ok"):
                        return {
                            "ok": False,
                            "runtime": "native-pty",
                            "error": str(esc_wr.get("error") or "pty interrupt write failed"),
                            "sent_bytes": 0,
                        }
                    time.sleep(0.08)
                return _native_pty_deliver_chat_text(br, node_ip, full, steer_text, submit_delay_ms=150)
            if br.has_session(node_ip, full):
                if interrupt:
                    tgt, pane_err = _resolve_verified_tmux_pane(br, node_ip, full, pane)
                    if tgt is None:
                        return {"ok": False, "error": pane_err}
                    br.send_keys(node_ip, tgt, key="Escape")
                    time.sleep(0.08)
                return _tmux_deliver_chat_text(br, node_ip, full, steer_text, pane=pane)
            return {"ok": False, "error": f"session {full!r} not found on {node_ip}"}

        return {"ok": False, "error": f"unknown chat write op {op!r}"}


def _write_agent_child() -> int:
    """The resident child. Owns bridge, therefore owns `session_lock()`; one thread per
    request, so different panes stay concurrent while one pane stays serialized.

    Like `_probe_child` it has no blanket guard: if the child crashes, dying IS the
    contract — the parent reads the corpse, fails that one job, and respawns."""
    br = bridge()
    out_mu = threading.Lock()

    def answer(obj: dict[str, Any]) -> None:
        with out_mu:
            sys.stdout.write(WRITE_SENTINEL + json.dumps(obj, ensure_ascii=False) + "\n")
            sys.stdout.flush()

    def handle(req: dict[str, Any]) -> None:
        rid, verb = str(req.get("rid") or ""), str(req.get("verb") or "")
        ip, name = str(req.get("node_ip") or ""), str(req.get("name") or "")
        p = req.get("params") or {}
        answer({"rid": rid, "ack": True})    # receipt first: it is what makes retry safe
        try:
            if verb == "start":
                start_kw: dict[str, Any] = {
                    "provider": str(p.get("provider") or "claude"),
                    "runtime": str(p.get("runtime") or "tmux"),
                    "view": str(p.get("view") or "terminal"),
                    "resume_id": str(p.get("resume_id") or ""),
                    "ephemeral": bool(p.get("ephemeral", False)),
                    "binary": str(p.get("binary") or ""),
                    "extra_args": p.get("extra_args") if isinstance(p.get("extra_args"), list) else None,
                    "env": p.get("env") if isinstance(p.get("env"), dict) else None,
                    "model": str(p.get("model") or ""),
                    "effort": str(p.get("effort") or ""),
                    "permission_mode": str(p.get("permission_mode") or ""),
                    "runtime_mode": str(p.get("runtime_mode") or ""),
                    "interaction_mode": str(p.get("interaction_mode") or ""),
                    "service_tier": str(p.get("service_tier") or ""),
                    "sandbox": str(p.get("sandbox") or ""),
                    "profile_id": str(p.get("profile_id") or ""),
                }
                cmd_val = str(p.get("command") or "")
                try:
                    sig_p = inspect.signature(br.kore_start).parameters
                    if "command" in sig_p or any(
                        sp.kind == inspect.Parameter.VAR_KEYWORD for sp in sig_p.values()
                    ):
                        start_kw["command"] = cmd_val
                except (TypeError, ValueError):
                    if cmd_val:
                        start_kw["command"] = cmd_val
                res = br.kore_start(
                    ip, name, str(p.get("cwd") or ""), str(p.get("role") or ""),
                    **start_kw,
                )
            elif verb == "stop":
                res = br.kore_stop(ip, name)
                try:
                    from kore.backends.router import default_router  # noqa: PLC0415
                    default_router.forget(ip, br.norm_name(name))
                except Exception:  # noqa: BLE001
                    pass
            elif verb == "pty":
                from kore.backends.router import default_router  # noqa: PLC0415
                if str(p.get("op") or "") == "promote":
                    res = default_router.promote_pty(br, ip, br.norm_name(name))
                else:
                    res = {"ok": False, "error": f"refused: unknown pty op {p.get('op')!r}"}
            elif verb == "adopt":
                # `name` is the session's CURRENT, unprefixed name; it becomes <prefix><name>.
                res = br.kore_adopt(ip, name)
            elif verb == "send":
                res = br.kore_send(ip, name, str(p.get("message") or ""),
                                 bool(p.get("wait", True)), int(p.get("timeout") or 300))
            elif verb == "keys":
                res = br.kore_keys(ip, name, str(p.get("key") or ""))
            elif verb == "input":
                res = _input_apply(br, ip, name, p)
            elif verb == "resize":
                res = _resize_apply(br, ip, name, p)
            elif verb == "manage":
                res = _manage_apply(br, ip, name, p)
            elif verb == "fs":
                # The file-browser write ops. `p` is the full fixed-script request the
                # parent already validated and stamped with prefix + deny_extra; this child
                # only runs it on the node (inside the write agent, which owns the bridge).
                res = _fs_write_exec(br, ip, p)
            elif verb == "chat":
                res = _chat_write_exec(br, ip, name, p)
            else:
                # Explicit verbs, never getattr(br, verb): a child that can be told
                # which function to call is a new hole, not a fix.
                res = {"ok": False, "error": f"refused: {verb!r} is not a write verb"}
        except Exception as exc:  # noqa: BLE001 - a failed write is reported, not lost
            res = {"ok": False, "error": f"{type(exc).__name__}: {exc}"}
        answer({"rid": rid, "res": res})

    while True:
        line = sys.stdin.readline()
        if not line:                         # parent gone: nothing left to serve
            return 0
        if not line.strip():
            continue
        try:
            req = json.loads(line)
        except json.JSONDecodeError:
            continue
        if isinstance(req, dict) and req.get("ping"):
            answer({"rid": str(req.get("rid") or ""), "res": {"ok": True, "pong": True}})
            continue
        threading.Thread(target=handle, args=(req,), daemon=True,
                         name=f"wa-{req.get('rid')}").start()


def _read_agent_child() -> int:
    """The resident READ child. Same shape as `_write_agent_child`, different job.

    One thread per request, so a slow sweep against a wedged node does not park the pane
    captures queued behind it. Unlike the write child there is no session lock to own here
    — reads take none — so concurrency inside this process is free.

    The difference from `_write_agent_child` worth stating: this one DOES wrap the work in
    `except Exception`. A read that raises is a read that failed, and the caller is a panel
    that must render a reason; killing the whole agent (and with it every other pane's
    capture) over one bad session name would be a worse answer. A hard crash (a signal, not
    an exception) still takes this process down — the parent reads the corpse, and
    generation N+1 serves the next read.
    """
    br = bridge()
    out_mu = threading.Lock()

    def answer(obj: dict[str, Any]) -> None:
        with out_mu:
            sys.stdout.write(PROBE_SENTINEL + json.dumps(obj, ensure_ascii=False) + "\n")
            sys.stdout.flush()

    def handle(req: dict[str, Any]) -> None:
        rid, kind = str(req.get("rid") or ""), str(req.get("kind") or "")
        args = req.get("args") or {}
        try:
            res = {"ok": True, "data": _read_dispatch(kind, args, br)}
        except Exception as exc:  # noqa: BLE001 - a failed read is reported, not lost
            res = {"ok": False, "error": f"{type(exc).__name__}: {exc}"}
        answer({"rid": rid, "res": res})

    while True:
        line = sys.stdin.readline()
        if not line:                         # parent gone: nothing left to serve
            return 0
        if not line.strip():
            continue
        try:
            req = json.loads(line)
        except json.JSONDecodeError:
            continue
        if isinstance(req, dict) and req.get("ping"):
            answer({"rid": str(req.get("rid") or ""), "res": {"ok": True, "pong": True}})
            continue
        threading.Thread(target=handle, args=(req,), daemon=True,
                         name=f"ra-{req.get('rid')}").start()


# -------------------------------------------------------------------- validation

_alive_cache: tuple[float, list[dict[str, Any]]] | None = None

_JOB_DEAD_STATES = ("stopped", "error", "timeout")
"""Optional per-node status values that mean the node is no longer ours to write to. The
engine leaves `status` empty for a routable node; this list exists so a deployment that
DOES populate it (a scheduler in front of the nodes) can mark a node unwritable without a
code change. An empty status counts as live — see `node_live`."""


def node_live(node: dict[str, Any]) -> tuple[bool, str, str]:
    """(live?, reason, source) for one node table row.

    Two questions:

      1. Is the node routable? `job_map()` lists the server's own node plus every client
         with a fresh agent and marks each `alive: True`; a row that is not `alive` is a
         node the engine can no longer reach.
      2. Is its status a dead one? The engine leaves `status` empty, so this only matters
         when something upstream populates it; a dead status (stopped/error/timeout) means
         writing into a pane there would land work in a session about to be torn down.

    An UNKNOWN status (empty string) counts as live: that is the normal case, and treating
    it as dead would make every node unwritable.
    """
    ip = str(node.get("node_ip") or "")
    if not node.get("alive"):
        return False, f"{ip} 不在可路由的节点里（没有存活的 agent）", "engine"
    st = str(node.get("status") or "").strip().lower()
    if st in _JOB_DEAD_STATES:
        job = str(node.get("job_name") or "?")
        return False, f"节点状态是 {st}（{job}），这个节点不再属于我们", "engine"
    return True, "节点可路由（本机或有存活 agent）", "engine"


def node_liveness(force: bool = False) -> dict[str, Any]:
    """The whole liveness answer: per-node decision + the derived writable IP list.

    Asked on the other side of a process boundary (the read agent), and a failed ask falls
    back to the last good node table while it is younger than `alive_stale_max_s`, then
    fails closed. Both halves matter — an empty list refuses *every* write, so treating a
    30s-old table as fatal turns a transient hiccup into a locked-out dashboard; but a
    2-hour-old table could name a node that has since gone away, so it does expire.

    Reached from `_validate()` -> `alive_ips()` on every read and every write, so it is
    cached (`roster_ttl_s`): without the cache every frame of an SSE pane would re-ask.
    """
    global _alive_cache
    pol = policy()
    ttl = float(pol.get("roster_ttl_s", 20.0))
    stale = False
    err = ""
    probe: dict[str, Any] = {}
    nodes: list[dict[str, Any]] | None = None
    cached = _alive_cache
    if not force and cached is not None and time.time() - cached[0] < ttl:
        nodes = cached[1]
    else:
        res = _read_call("alive")
        probe = res.get("probe") or {}
        if res.get("ok"):
            nodes = [n for n in (res.get("data") or []) if isinstance(n, dict)]
            _alive_cache = (time.time(), nodes)
        else:
            err = str(res.get("error") or "")
            cached2 = _alive_cache
            if cached2 is not None and (time.time() - cached2[0]
                                        < float(pol.get("alive_stale_max_s", 300.0))):
                nodes, stale = cached2[1], True
    if nodes is None:
        return {"ok": False, "stale": False, "error": err, "nodes": [], "alive": [],
                "probe": probe}
    out = []
    for n in nodes:
        live, why, srcs = node_live(n)
        out.append({**n, "live": live, "reason": why, "liveness_source": srcs})
    return {"ok": not err, "stale": stale, "error": err, "nodes": out,
            "alive": [str(n["node_ip"]) for n in out if n["live"]], "probe": probe}


def invalidate_alive_cache() -> None:
    """Clear the cached node liveness table (e.g. immediately when a reverse agent joins)."""
    global _alive_cache
    _alive_cache = None


_hosts_susp_cache: tuple[str, float, set[str]] = ("", -1.0, set())


def _suspended_node_ips() -> set[str]:
    """Return currently suspended node IPs from HostRegistry (mtime-reloaded across processes)."""
    global _hosts_susp_cache
    susp: set[str] = set()
    try:
        br = bridge()
        hosts_path = str(getattr(br, "KORE_HOSTS_FILE", "") or "")
        if hosts_path and os.path.isfile(hosts_path):
            try:
                mt = os.path.getmtime(hosts_path)
            except OSError:
                mt = -1.0
            c_path, c_mt, c_set = _hosts_susp_cache
            if c_path == hosts_path and c_mt == mt and mt >= 0:
                susp.update(c_set)
            else:
                loaded: set[str] = set()
                try:
                    with open(hosts_path, encoding="utf-8") as fh:
                        data = json.load(fh)
                    if isinstance(data, dict):
                        for x in data.get("suspended_nodes") or []:
                            sx = str(x).strip()
                            if sx:
                                loaded.add(sx)
                        hosts = data.get("hosts")
                        if isinstance(hosts, dict):
                            for h in hosts.values():
                                if isinstance(h, dict) and h.get("suspended") and h.get("node_ip"):
                                    loaded.add(str(h["node_ip"]).strip())
                except (OSError, ValueError):
                    pass
                _hosts_susp_cache = (hosts_path, mt, loaded)
                susp.update(loaded)
        # Also consult in-process HostRegistry instance (if mutated without disk flush or mocked)
        if hasattr(br, "host_registry"):
            reg = br.host_registry()
            if reg is not None and hasattr(reg, "_suspended_ips"):
                susp.update(str(x) for x in getattr(reg, "_suspended_ips", ()) if x)
    except Exception:  # noqa: BLE001
        pass
    return susp


def alive_ips(force: bool = False) -> list[str]:
    """IPs that may be written to. `nodes: ["*"]` is bounded by this list.

    It is the `node_live` decision over the routable node table (self + fresh client
    agents + live in-process ReverseAgentHub nodes), excluding explicitly suspended hosts."""
    ips = list(node_liveness(force=force)["alive"])
    try:
        from kore.multihost.reverse_ws import get_reverse_hub  # noqa: PLC0415
        hub = get_reverse_hub()
        if hub is not None:
            for rec in hub.list_nodes():
                nip = str(rec.get("node_ip") or "") if isinstance(rec, dict) else str(rec or "")
                if IP_RE.match(nip) and nip not in ips:
                    ips.append(nip)
    except Exception:  # noqa: BLE001
        pass
    susp = _suspended_node_ips()
    if susp:
        try:
            self_ip = bridge()._local_node_ip()
        except Exception:  # noqa: BLE001
            self_ip = ""
        ips = [ip for ip in ips if ip == self_ip or ip not in susp]
    return ips


def _alive_ips_direct(br: Any) -> list[str]:
    """In-process node liveness check (no nested `read-agent` subprocess fork).

    Used by `koreops.py tap` children, which are already isolated processes and
    previously spawned one throwaway `koreops.py read-agent` child per pane attach.
    """
    ips: list[str] = []
    try:
        nodes = br.kore_cluster().get("nodes", [])
        for n in nodes:
            if isinstance(n, dict) and node_live(n)[0]:
                nip = str(n.get("node_ip") or "")
                if IP_RE.match(nip) and nip not in ips:
                    ips.append(nip)
    except Exception:  # noqa: BLE001
        pass
    try:
        self_ip = str(br._local_node_ip() or "")
        if IP_RE.match(self_ip) and self_ip not in ips:
            ips.append(self_ip)
    except Exception:  # noqa: BLE001
        self_ip = ""
    susp = _suspended_node_ips()
    if susp:
        ips = [ip for ip in ips if ip == self_ip or ip not in susp]
    return ips


def mint_session_name() -> str:
    """Auto-mint an opaque internal session name `t-<8hex>` for zero-friction create."""
    return f"t-{secrets.token_hex(4)}"


def full_name(name: str) -> str:
    """The tmux session name bridge will actually use (adds the configured prefix,
    default `kore-`; see TMUX_PREFIX / KORE_BRIDGE_PREFIX)."""
    prefix = getattr(bridge(), "TMUX_PREFIX", "kore-")
    return name if name.startswith(prefix) else prefix + name


def list_windows(node_ip: str, name: str) -> dict[str, Any]:
    """The tmux windows of one session, for the dashboard's window switcher. Read-only
    (`list-windows` only), gated by `validate_node_gate` and isolated in the read agent."""
    _read_node_gate(node_ip)
    if not _is_valid_name(name):
        raise KoreOpsError(f"refused: session name {name!r} must match {NAME_RE.pattern}")
    res = _read_call("windows", {"node_ip": node_ip, "name": name})
    if not res.get("ok"):
        return {"ok": False, "node_ip": node_ip, "name": full_name(name),
                "windows": [], "error": str(res.get("error") or "list_windows failed")}
    data = res.get("data")
    return data if isinstance(data, dict) else {"ok": False, "node_ip": node_ip, "name": full_name(name),
                                                "windows": [], "error": "invalid list_windows response"}


def list_panes(node_ip: str, name: str, window: Any) -> dict[str, Any]:
    """The panes of one tmux window, for the pane switcher. Read-only, gated and isolated."""
    _read_node_gate(node_ip)
    if not _is_valid_name(name):
        raise KoreOpsError(f"refused: session name {name!r} must match {NAME_RE.pattern}")
    w = _window_arg({"window": window})
    if w is None:
        raise KoreOpsError("refused: panes needs a window index")
    res = _read_call("panes", {"node_ip": node_ip, "name": name, "window": w})
    if not res.get("ok"):
        return {"ok": False, "node_ip": node_ip, "name": full_name(name),
                "window": w, "panes": [], "error": str(res.get("error") or "list_panes failed")}
    data = res.get("data")
    return data if isinstance(data, dict) else {"ok": False, "node_ip": node_ip, "name": full_name(name),
                                                "window": w, "panes": [], "error": "invalid list_panes response"}


def _self_tmux_descendants() -> dict[int, str]:
    """pid -> tmux session name, for every pane pid on this host and its descendants.

    `tmux list-panes -a` gives one pid per pane (the pane's shell); the board is a
    grandchild of that shell, so the pid itself is never in the list. We therefore walk
    /proc children downwards from each pane pid.
    """
    out: dict[int, str] = {}
    try:
        r = subprocess.run(["tmux", "list-panes", "-a", "-F", "#{session_name} #{pane_pid}"],
                           capture_output=True, text=True, timeout=5.0)
    except Exception:
        return out
    if r.returncode != 0:
        return out
    roots: list[tuple[int, str]] = []
    for line in (r.stdout or "").splitlines():
        parts = line.split()
        if len(parts) == 2 and parts[1].isdigit():
            roots.append((int(parts[1]), parts[0]))
    for pid, sess in roots:
        stack = [pid]
        seen = set()
        while stack:
            p = stack.pop()
            if p in seen:
                continue
            seen.add(p)
            out.setdefault(p, sess)
            try:
                with open(f"/proc/{p}/task/{p}/children", "r") as fh:
                    kids = fh.read().split()
            except OSError:
                continue
            stack.extend(int(k) for k in kids if k.isdigit())
    return out


def self_session() -> str | None:
    """The tmux session THIS process runs in, or None if it cannot be established.

    R7FIX-3 任务四④. Recomputed on every call on purpose: the board is a long-lived
    process and the answer is a property of the environment it was started in, not a
    constant to bake in at import time — and a stale constant here would put the extra
    confirmation on the wrong row.

    Three ways, in order of how much they can be trusted:

      1. `KORE_SELF_SESSION` — explicit override, for a deployment with no tmux at all.
      2. `$TMUX_PANE` / `$TMUX` — inherited from whoever started the board. service.sh
         uses nohup and does not scrub the environment, so starting the board from
         inside a tmux pane gives the real answer with no guessing.
      3. the /proc descendant walk — covers the case where the environment was lost
         (e.g. the board was re-parented to init) but the process tree still ends at a
         tmux pane.

    Unknown is `None`, and `None` must never block or confirm anything: not knowing
    which session we are in is not evidence that a write is self-directed. The refusal
    side of this file is untouched — see roster()'s `is_self`, which only ever adds a
    *frontend* confirmation.
    """
    env = (os.environ.get("KORE_SELF_SESSION") or "").strip()
    if env:
        return env
    pane = (os.environ.get("TMUX_PANE") or "").strip()
    if pane and (os.environ.get("TMUX") or "").strip():
        try:
            r = subprocess.run(["tmux", "display-message", "-p", "-t", pane, "#S"],
                               capture_output=True, text=True, timeout=5.0)
            if r.returncode == 0 and (r.stdout or "").strip():
                return r.stdout.strip()
        except Exception:
            pass
    tree = _self_tmux_descendants()
    if tree:
        pid = os.getpid()
        for _ in range(64):
            if pid in tree:
                return tree[pid]
            if pid <= 1:
                break
            try:
                with open(f"/proc/{pid}/stat", "rb") as fh:
                    blob = fh.read()
                pid = int(blob[blob.rindex(b")") + 2:].split()[1])
            except Exception:
                break
    return None


def write_block_reason(nm: str, ip: str, protected: set[str] | list[str],
                       denied: set[str] | list[str], live: bool, why: str) -> str:
    """Why a write to `nm` on `ip` would be refused, or "" if it would not.

    Pulled out of roster() so the three branches can be exercised directly. Each branch
    names the rule that fired and nothing else, because this string is shown to the
    operator verbatim (index.html renders `s.write_block` as the badge title) and a reason
    that is one rule off is worse than no reason at all. "Don't write to your own board"
    is a separate mechanism — `is_self` + self_session() — not a branch here.

    Order matters and matches _validate(): the allowlist rules are cheap and
    unconditional, liveness is the one that depends on the node being reachable.
    """
    if nm in protected:
        return f"{nm} 在 protected_sessions 名单里"
    if ip in denied:
        return f"节点 {ip} 在 deny_nodes 里"
    return "" if live else why


def _validate(pol: dict[str, Any], verb: str, node_ip: str, name: str,
              params: dict[str, Any], *, direct_liveness: bool = False) -> dict[str, Any]:
    """Every rejection path lives here. Returns the cleaned params.

    Deliberately strict rather than clever: a value that does not match one of these
    regexes is refused instead of escaped, because the remote side is a shell.
    """
    if not pol.get("enabled", True):
        raise KoreOpsError("refused: kore operations are disabled in the allowlist")
    if verb in WRITE_VERBS and not pol["verbs"].get(verb, False):
        raise KoreOpsError(f"refused: verb {verb!r} is disabled in the allowlist")
    if not _is_valid_ip(node_ip):
        raise KoreOpsError(f"refused: {node_ip!r} is not an IPv4 address")
    if node_ip in (pol.get("deny_nodes") or []):
        raise KoreOpsError(f"refused: {node_ip} is in deny_nodes (a node this board must never drive)")
    if not _is_valid_name(name):
        raise KoreOpsError(f"refused: session name {name!r} must match {NAME_RE.pattern}")
    if verb in WRITE_VERBS and full_name(name) in (pol.get("protected_sessions") or []):
        raise KoreOpsError(
            f"refused: {full_name(name)!r} is in protected_sessions — somebody is working "
            f"in it, so {verb} from this workbench is never allowed (reads still are)"
        )
    # Node membership last: it is the only check that costs a round trip, so an obviously
    # bad request is refused without touching any node at all.
    clean = _validate_params(pol, verb, params)
    allowed = pol.get("nodes") or []
    if "*" in allowed:
        live = _alive_ips_direct(bridge()) if direct_liveness else alive_ips()
        if node_ip not in live:
            raise KoreOpsError(f"refused: {node_ip} is not a routable node. routable: {', '.join(live)}")
    elif node_ip not in allowed:
        raise KoreOpsError(f"refused: {node_ip} is not in kore.nodes. allowed: {', '.join(allowed)}")
    else:
        susp = _suspended_node_ips()
        if susp and node_ip in susp:
            try:
                self_ip = bridge()._local_node_ip()
            except Exception:  # noqa: BLE001
                self_ip = ""
            if node_ip != self_ip:
                raise KoreOpsError(f"refused: {node_ip} is suspended")
    return clean


def _validate_params(pol: dict[str, Any], verb: str, params: dict[str, Any]) -> dict[str, Any]:
    """Per-verb argument checks. Anything a caller types goes through here."""
    clean: dict[str, Any] = {}
    if verb == "start":
        cwd = str(params.get("cwd") or "").strip() or "~"
        home = bool(HOME_CWD_RE.match(cwd))
        if not home and not CWD_RE.match(cwd):
            raise KoreOpsError(
                f"refused: cwd {cwd!r} must be an absolute path or ~ / ~/<path>")
        if ".." in cwd.split("/"):
            raise KoreOpsError("refused: cwd may not contain '..'")
        # A home-relative cwd (~ or ~/<path>) is the per-node home dir, the safe default, so
        # it is always allowed; cwd_roots only bounds absolute paths.
        roots = pol.get("cwd_roots") or []
        if not home and roots and not any(
                cwd == r or cwd.startswith(r.rstrip("/") + "/") for r in roots):
            raise KoreOpsError(f"refused: cwd {cwd!r} is outside cwd_roots {roots}")
        role = str(params.get("role") or "")
        if not ROLE_RE.match(role):
            raise KoreOpsError("refused: role contains control characters")
        command = str(params.get("command") or "")
        if len(command) > 8192 or "\x00" in command:
            raise KoreOpsError("refused: command is too long or contains NUL")
        raw_provider = str(params.get("provider") or "claude").strip().lower()
        provider = raw_provider
        binary = str(params.get("binary") or "").strip()
        if provider not in ("claude", "agy", "codex", "acp", "shell"):
            resolved_p = ""
            try:
                from kore.providers.drivers import create_default_registry  # noqa: PLC0415
                reg = create_default_registry()
                drv = reg.get(raw_provider)
                if drv is not None:
                    resolved_p = drv.driver_id
            except Exception:  # noqa: BLE001
                resolved_p = ""
            if resolved_p in ("claude", "agy", "codex", "acp", "shell"):
                provider = resolved_p
                if not binary and raw_provider == "ducx":
                    binary = "ducx"
            else:
                raise KoreOpsError(f"refused: unknown provider {raw_provider!r}")
        runtime = str(params.get("runtime") or "tmux").strip().lower()
        if runtime not in ("tmux", "structured", "native-pty"):
            raise KoreOpsError(f"refused: unknown runtime {runtime!r}")
        if runtime == "structured" and provider == "shell":
            raise ValueError("structured runtime is not supported for shell; use native-pty or tmux")
        if runtime == "structured" and provider not in ("claude", "agy", "codex", "acp"):
            raise ValueError(
                f"structured runtime is not supported for provider {provider!r}; use native-pty or tmux"
            )
        view = str(params.get("view") or ("chat" if runtime == "structured" else "terminal")).strip().lower()
        if view not in ("terminal", "chat"):
            raise KoreOpsError(f"refused: unknown view {view!r}")
        resume_id = str(params.get("resume_id") or "").strip()
        if resume_id and not RESUME_ID_RE.match(resume_id):
            raise KoreOpsError("refused: bad resume_id")
        binary, extra_args, env_clean = _validate_launch_overrides(
            binary, params.get("extra_args"), params.get("env")
        )

        def _clean_opt(field_name: str, max_len: int = 128) -> str:
            val = str(params.get(field_name) or "").strip()
            if val and (len(val) > max_len or any(c in val for c in "\x00\r\n;|&$`<>")):
                raise KoreOpsError(f"refused: {field_name} contains invalid characters")
            return val

        clean = {
            "cwd": cwd,
            "role": role,
            "command": command,
            "provider": provider,
            "runtime": runtime,
            "view": view,
            "resume_id": resume_id,
            "ephemeral": bool(params.get("ephemeral", False)),
            "binary": binary,
            "extra_args": extra_args,
            "env": env_clean,
            "model": _clean_opt("model"),
            "effort": _clean_opt("effort", 32),
            "permission_mode": _clean_opt("permission_mode", 64),
            "runtime_mode": _clean_opt("runtime_mode", 64),
            "interaction_mode": _clean_opt("interaction_mode", 32),
            "service_tier": _clean_opt("service_tier", 32),
            "sandbox": _clean_opt("sandbox", 64),
            "profile_id": _clean_opt("profile_id", 64),
        }
    elif verb == "send":
        msg = params.get("message")
        if not isinstance(msg, str) or not msg.strip():
            raise KoreOpsError("refused: empty message")
        nbytes = len(msg.encode("utf-8"))
        cap = int(pol.get("max_message_bytes", 2097152))
        if nbytes > cap:
            raise KoreOpsError(f"refused: message is {nbytes}B, limit is {cap}B")
        if "\n" in msg:
            # tmux send-keys would submit at the first newline and leave the rest typed
            # into a fresh prompt: a silently truncated instruction.
            raise KoreOpsError("refused: message contains a newline — send one line per call")
        raw_to = params.get("timeout")
        to_max = max(1, int(pol.get("send_timeout_max_s", 600) or 600))
        default_to = max(1, min(to_max, int(pol.get("send_timeout_s", 300) or 300)))
        if raw_to is None or raw_to == "":
            to_val = default_to
        else:
            if isinstance(raw_to, bool):
                raise KoreOpsError("refused: timeout must be a positive integer")
            try:
                to_val = int(raw_to)
            except (TypeError, ValueError):
                raise KoreOpsError(f"refused: timeout {raw_to!r} must be an integer") from None
            if to_val <= 0:
                raise KoreOpsError(f"refused: timeout {to_val} must be > 0")
            to_val = min(to_max, to_val)
        clean = {"message": msg, "wait": bool(params.get("wait", True)), "timeout": to_val}
    elif verb == "keys":
        key = str(params.get("key") or "")
        if not KEY_RE.match(key) or key not in (pol.get("allowed_keys") or []):
            raise KoreOpsError(
                f"refused: key {key!r} is not in allowed_keys {pol.get('allowed_keys')}")
        clean = {"key": key}
    elif verb == "input":
        # The whole alphabet is this regex. Nothing here is escaped on the way to the
        # remote shell because nothing here CAN be: lowercase hex and single spaces.
        hx = str(params.get("hex") or "").strip()
        if not hx:
            raise KoreOpsError("refused: input needs a hex codepoint list, e.g. '1b 5b 41'")
        if not HEX_RE.match(hx):
            raise KoreOpsError(
                f"refused: hex {hx[:40]!r} must be space-separated lowercase codepoints "
                f"matching {HEX_RE.pattern}")
        cps = hx.split(" ")
        cap = int(pol.get("max_input_codepoints", 16384))
        if len(cps) > cap:
            raise KoreOpsError(f"refused: {len(cps)} codepoints in one batch, limit is {cap}")
        raw_bytes_mode = bool(params.get("raw_bytes", False))
        for c in cps:
            val_c = int(c, 16)
            if raw_bytes_mode:
                if val_c > 0xFF:
                    raise KoreOpsError(f"refused: {c!r} is not a byte value")
            elif val_c > 0x10FFFF:
                raise KoreOpsError(f"refused: {c!r} is not a Unicode codepoint")
        clean = {"hex": hx, "count": len(cps), "raw_bytes": raw_bytes_mode}
        # ROUND10: whether the receipt should carry the resulting screen. Default True, so
        # every existing caller keeps the old 200. `False` is a request for LESS — one
        # `tmux send-keys` and nothing else — so it cannot widen anything: the alphabet,
        # the batch cap, the rate limit and the gate above are all untouched by it. It is
        # normalized to a real bool here for the same reason `read`'s flags are: a
        # 1/"1"/True trio would be three different values for one request downstream.
        clean["echo"] = bool(params.get("echo", True))
    elif verb == "resize":
        # Two integers and a boolean. Nothing here reaches a shell as text: the child
        # formats them back with %d, so the only way a bad value can hurt is by being a
        # *number* that is wrong — which is what the bounds are for.
        try:
            cols, rows = int(params.get("cols")), int(params.get("rows"))
        except (TypeError, ValueError):
            raise KoreOpsError("refused: resize needs integer cols and rows") from None
        lo_c, hi_c = int(pol.get("resize_min_cols", 20)), int(pol.get("resize_max_cols", 400))
        lo_r, hi_r = int(pol.get("resize_min_rows", 5)), int(pol.get("resize_max_rows", 200))
        if not lo_c <= cols <= hi_c:
            raise KoreOpsError(f"refused: cols {cols} outside [{lo_c}, {hi_c}]")
        if not lo_r <= rows <= hi_r:
            raise KoreOpsError(f"refused: rows {rows} outside [{lo_r}, {hi_r}]")
        # `auto` is the RELEASE: the browser stopped using the window, so the window option
        # is unset and sizing goes back to tmux (see _resize_apply). It is the same verb and
        # the same gate because it is the same authority: it writes an option on somebody
        # else's window.
        clean = {"cols": cols, "rows": rows, "auto": bool(params.get("auto"))}
        owner = str(params.get("owner") or "").strip()
        if owner:
            if len(owner) > 128 or any(ord(c) < 32 for c in owner):
                raise KoreOpsError("refused: resize owner contains invalid characters")
            clean["owner"] = owner
    elif verb == "read":
        clean = {"lines": _int_param(params.get("lines"), "lines", 10, 600, default=120, clamp=True)}
        # ROUND8 flags, normalized to real bools here so the cache key cannot be split by
        # 1 vs True vs "1" (three keys for one capture = three round trips a tick).
        if params.get("ansi"):
            clean["ansi"] = True
            clean["screen"] = bool(params.get("screen"))
    elif verb == "manage":
        # Window/pane management → an allowlisted tmux command. window/pane/title are validated
        # here and composed shell-safely in bridge.tmux_manage (ints via %d, name char-whitelisted).
        action = str(params.get("action") or "")
        if action not in MANAGE_ACTIONS:
            raise KoreOpsError(f"refused: action {action!r} not in {MANAGE_ACTIONS}")
        clean = {"action": action}
        # pane-scoped actions MUST name a window+pane; window-scoped ones may omit the window
        # (tmux then targets the session's active window — what the leader-key menu relies on).
        if action in ("kill-pane", "resize-pane"):
            w = _window_arg(params)
            if w is None:
                raise KoreOpsError(f"refused: action {action!r} needs a window")
            clean["window"] = w
        else:
            w = _window_arg(params)
            if w is not None:
                clean["window"] = w
        if action in ("kill-pane", "resize-pane"):
            pn = _pane_arg(params)
            if pn is None:
                raise KoreOpsError(f"refused: {action} needs a pane")
            clean["pane"] = pn
        if action == "resize-pane":
            # at least one of cols/rows, each a sane cell count
            got = False
            for k in ("cols", "rows"):
                v = params.get(k)
                if v is None or v == "":
                    continue
                try:
                    iv = int(v)
                except (TypeError, ValueError):
                    raise KoreOpsError(f"refused: {k} must be an integer") from None
                if not (1 <= iv <= 10000):
                    raise KoreOpsError(f"refused: {k} {iv} out of range")
                clean[k] = iv
                got = True
            if not got:
                raise KoreOpsError("refused: resize-pane needs cols and/or rows")
        if action == "split-window":
            pn = _pane_arg(params)  # optional: split the given pane, else the window's active one
            if pn is not None:
                clean["pane"] = pn
            clean["dir"] = "v" if str(params.get("dir") or "h") == "v" else "h"
        elif action == "rename-window":
            title = str(params.get("title") or "")
            if not WIN_NAME_RE.match(title):
                raise KoreOpsError(f"refused: window name {title!r} must match {WIN_NAME_RE.pattern}")
            clean["title"] = title
        elif action == "new-window":
            title = str(params.get("title") or "")
            if title and not WIN_NAME_RE.match(title):
                raise KoreOpsError(f"refused: window name {title!r} must match {WIN_NAME_RE.pattern}")
            if title:
                clean["title"] = title
    # Optional tmux window index — valid on the pane-scoped verbs. Validated to a small int
    # and carried as its own field (never merged into the session name).
    if verb in ("input", "resize", "read"):
        w = _window_arg(params)
        if w is not None:
            clean["window"] = w
        pn = _pane_arg(params)
        if pn is not None:
            clean["pane"] = pn
    return clean


# ------------------------------------------------------------------------ roster

_roster_cache: dict[str, tuple[float, dict[str, Any]]] = {}
_roster_lock = threading.Lock()


def invalidate_roster_cache(scan: str | None = None) -> None:
    """Expire cached roster entries so the next `roster()` sees recent lifecycle changes immediately."""
    with _roster_lock:
        if scan is None:
            _roster_cache.clear()
        else:
            _roster_cache.pop(scan, None)


def _degraded_roster(scan: str, res: dict[str, Any]) -> dict[str, Any]:
    """A failed probe comes back as data, never as an exception and never as a blank
    panel. Last good answer + `stale` + how old it is, so an operator sees something
    and knows not to trust it; only a cold cache returns empty.

    The stale payload is NOT written back to the cache — its age has to keep growing,
    otherwise a permanently broken cluster would look 0.1s fresh forever.
    """
    with _roster_lock:
        hit = _roster_cache.get(scan)
    base: dict[str, Any]
    if hit:
        base = dict(hit[1])
        base.update(stale=True, stale_age_s=round(time.time() - hit[0], 1))
    else:
        base = {"scan": scan, "sessions": [], "unreachable_nodes": [], "nodes": [],
                "scanned_nodes": [], "session_count": 0, "stale": False,
                "skipped_names": [], "skipped_name_count": 0,
                "fetched_at": time.time()}
    base.update(ok=False, error=res.get("error") or "", probe=res.get("probe") or {})
    return base


def roster(scan: str = "registry", force: bool = False) -> dict[str, Any]:
    """The session list. `scan="cluster"` sweeps every live node, not just registered ones.

    bridge's `kore_list(None)` only visits nodes named in its on-disk registry, so a
    session someone else started elsewhere is invisible. "cluster" fans out over the
    routable nodes in parallel — one dead node then costs one slot's timeout instead
    of stalling the whole sweep. Never raises: a failed sweep must come back as a stated
    reason, not a blank panel.

    The node-touching half runs in a read-agent child (`_roster_raw`), so a crash in there
    costs one child, not the dashboard. Failure returns the last good roster marked
    `stale`.
    """
    scan = "cluster" if scan == "cluster" else "registry"
    pol = policy()
    # A cluster sweep pays a long timeout for every node that is wedged, so it gets its
    # own, much longer TTL — otherwise every click would re-pay it. The registry scan is
    # the cheap one the page polls.
    ttl = float(pol.get("cluster_ttl_s", 120.0) if scan == "cluster"
                else pol.get("roster_ttl_s", 20.0))
    with _roster_lock:
        hit = _roster_cache.get(scan)
        age = (time.time() - hit[0]) if hit else 0.0
        if not force and hit and age < ttl:
            return hit[1]
        # Stale-while-revalidate: an expired-but-present answer goes out at once and ONE
        # background sweep replaces it, bounded by max_stale so arbitrarily ancient
        # snapshots (e.g. 75s+ old) are never served instead of a fresh scan.
        max_stale = max(ttl * 3.0, 60.0)
        if not force and hit and age < max_stale:
            if scan not in _roster_refreshing:
                _roster_refreshing.add(scan)
                threading.Thread(target=_roster_refresh, args=(scan,), daemon=True,
                                 name="koreops-roster-" + scan).start()
            return hit[1]
    return _roster_scan(scan, pol)


_roster_refreshing: set[str] = set()


def _roster_refresh(scan: str) -> None:
    try:
        _roster_scan(scan, policy())
    except Exception as exc:  # noqa: BLE001 - the next poll just retries
        print(f"[koreops] background roster refresh failed: {exc!r}", file=sys.stderr, flush=True)
    finally:
        with _roster_lock:
            _roster_refreshing.discard(scan)


def _roster_scan(scan: str, pol: dict[str, Any]) -> dict[str, Any]:
    """One sweep through the read-agent child; caches and returns the answer."""
    res = _read_call("roster-" + scan)
    if not res.get("ok"):
        return _degraded_roster(scan, res)
    raw = res.get("data") or {}
    out: dict[str, Any] = {
        "ok": True, "scan": scan, "stale": False, "error": "",
        "sessions": list(raw.get("sessions") or []),
        "unreachable_nodes": list(raw.get("unreachable_nodes") or []),
        "nodes": list(raw.get("nodes") or []),
        "scanned_nodes": list(raw.get("scanned_nodes") or []),
        # 2026-10-12: rows the child refused to pass on (name not NAME_RE — see
        # _roster_keep). Carried through to the answer so a missing session is a stated
        # fact on the board instead of a silent gap.
        "skipped_names": list(raw.get("skipped_names") or []),
        "skipped_name_count": int(raw.get("skipped_name_count") or 0),
        "probe": res.get("probe") or {},
    }
    protected = set(pol.get("protected_sessions") or [])
    denied = set(pol.get("deny_nodes") or [])
    # The roster answers with the same liveness rule `alive_ips()` gates writes with, so a
    # row that says "writable" and a gate that refuses can never be two answers to one
    # question; `write_block` carries the reason so the UI never has to guess.
    for n in out["nodes"]:
        n["live"], n["reason"], n["liveness_source"] = node_live(n)
    live_by_ip = {str(n.get("node_ip") or ""): (n["live"], n["reason"])
                  for n in out["nodes"]}
    # The three reasons live in write_block_reason() so each branch names the rule that
    # actually fired and can be exercised without a round trip. The protected test compares
    # full_name(), matching _validate(), so the row and the gate agree for a bare name
    # ("work") and the prefixed tmux one ("kore-work").
    me = self_session()
    out["self_session"] = me or ""
    for s in out["sessions"]:
        ip = str(s.get("node_ip") or "")
        nm = full_name(str(s.get("name") or ""))
        s["protected"] = nm in protected
        s["is_self"] = bool(me) and nm == full_name(me)
        live, why = live_by_ip.get(ip, (False, f"{ip} 不在可路由的节点表里"))
        block = write_block_reason(nm, ip, protected, denied, live, why)
        s["writable"] = not block
        s["write_block"] = block
    out["sessions"].sort(key=lambda s: (s.get("node_ip") or "", s.get("name") or ""))
    out["session_count"] = len(out["sessions"])
    out["fetched_at"] = time.time()
    with _roster_lock:
        _roster_cache[scan] = (time.time(), out)
        if scan == "cluster":
            # Cluster sweep is a superset of registry; drop stale registry cache so
            # GET /api/kore/roster (default scan="registry") never lags behind cluster updates.
            _roster_cache.pop("registry", None)
    return out


# -------------------------------------------------------------------- read verbs

_read_cache: dict[tuple, tuple[float, dict[str, Any]]] = {}
_read_cache_mu = threading.Lock()
"""This cache is written by every SSE stream thread, once per ~0.8s tick, and read by
every browser poll, so the lock is load-bearing: unlocked dict mutation across a
connection's worth of threads hitting the same key is not something to leave to luck."""


def _read_cache_put(key: tuple, res: dict[str, Any]) -> None:
    """Store, and keep the cache bounded. `read` keys include `lines`, so a browser that
    walks the lines parameter — or N panes across M nodes — grows the key space without
    limit otherwise. Oldest-first eviction by timestamp: the entries that matter are the
    ones being refreshed every tick."""
    cap = max(8, int(policy().get("read_cache_max", 64) or 64))
    with _read_cache_mu:
        _read_cache[key] = (time.time(), res)
        if len(_read_cache) > cap:
            for k, _v in sorted(_read_cache.items(), key=lambda kv: kv[1][0])[:len(_read_cache) - cap]:
                _read_cache.pop(k, None)


def validate_node_gate(
    pol: dict[str, Any] | None,
    node_ip: str,
    *,
    require_routable: bool = True,
    direct_liveness: bool = False,
) -> str:
    """Unified node policy gate enforcing `enabled`, strict IPv4 (`0..255`), `deny_nodes`,
    `nodes` allowlist, and `alive_ips()` routability. Raises KoreOpsError (-> 403)."""
    eff_pol = policy() if pol is None else pol
    if not eff_pol.get("enabled", True):
        raise KoreOpsError("refused: kore operations are disabled in the allowlist")
    if not _is_valid_ip(node_ip):
        raise KoreOpsError(f"refused: {node_ip!r} is not an IPv4 address")
    if node_ip in (eff_pol.get("deny_nodes") or []):
        raise KoreOpsError(f"refused: {node_ip} is in deny_nodes (a node this board must never drive)")
    allowed = eff_pol.get("nodes") or []
    if "*" not in allowed and node_ip not in allowed:
        raise KoreOpsError(f"refused: {node_ip} is not in kore.nodes. allowed: {', '.join(allowed)}")
    if require_routable:
        live = _alive_ips_direct(bridge()) if direct_liveness else alive_ips()
        if node_ip not in live:
            raise KoreOpsError(f"refused: {node_ip} is not a routable node. routable: {', '.join(live)}")
    return node_ip


def _read_node_gate(node_ip: str) -> None:
    """The node gate every node-wide read/write (no session name) goes through: enabled,
    IPv4, deny_nodes, nodes allowlist, and currently routable. Raises KoreOpsError (-> 403)."""
    validate_node_gate(policy(), node_ip, require_routable=True)


def unmanaged(node_ip: str) -> dict[str, Any]:
    """Read-only: tmux sessions on a routable node that do not carry the prefix (the
    candidates for the `adopt` write). Same node gate as every read; no session name."""
    _read_node_gate(node_ip)
    res = _read_call("unmanaged", {"node_ip": node_ip})
    if not res.get("ok"):
        return {"ok": False, "node_ip": node_ip, "error": res.get("error") or "read failed"}
    return {"ok": True, "node_ip": node_ip, "prefix": full_name(""),
            "sessions": res.get("data") or []}


def _fs_path_arg(path: Any) -> str:
    if not isinstance(path, str) or not path.startswith("/"):
        raise KoreOpsError("refused: 路径必须是绝对路径")
    if "\x00" in path or len(path) > 4096:
        raise KoreOpsError("refused: 路径含非法字符或过长")
    return path


def _fs_call(node_ip: str, req: dict[str, Any]) -> dict[str, Any]:
    """One file-browser op through the resident read agent. Not audited (a read).

    `{"ok": false, "error"}` for not-found / not-a-dir / permission / a dead or slow node;
    KoreOpsError for every POLICY refusal, including the ones only the node can decide
    (outside the roots, /proc, ~/.ssh, key files)."""
    _read_node_gate(node_ip)
    res = _read_call("fs", {"node_ip": node_ip, "req": req})
    if not res.get("ok"):
        return {"ok": False, "node_ip": node_ip, "error": res.get("error") or "读取失败"}
    data = res.get("data") if isinstance(res.get("data"), dict) else {}
    if data.get("refused"):
        raise KoreOpsError(f"refused: {data['refused']}")
    if not data.get("ok"):
        return {"ok": False, "node_ip": node_ip, "error": str(data.get("error") or "读取失败")}
    return {"ok": True, "node_ip": node_ip, **{k: v for k, v in data.items() if k != "ok"}}


def fs_roots(node_ip: str, cwd_pick: bool = False) -> dict[str, Any]:
    """The browsable roots on a node: each prefixed session's cwd, then $HOME, then the
    node's own $KORE_FS_ROOTS (read where the fixed script runs, i.e. per node). With
    `cwd_pick` (the new-session directory picker) it also offers cwd_roots — the range
    `start` accepts for a cwd — so a browsable dir matches a creatable cwd."""
    return _fs_call(node_ip, {"op": "roots", "cwd_pick": bool(cwd_pick)})


def fs_list(node_ip: str, path: str, hidden: bool = False, cwd_pick: bool = False) -> dict[str, Any]:
    """One directory listing (dirs first, natural sort, capped at 2000). `cwd_pick` widens
    the allowed roots to cwd_roots, same as fs_roots — so drilling into a cwd_root works."""
    return _fs_call(node_ip, {"op": "list", "path": _fs_path_arg(path), "hidden": bool(hidden), "cwd_pick": bool(cwd_pick)})


def fs_read(node_ip: str, path: str, tail: int | None = None) -> dict[str, Any]:
    """One file, capped at 512 KiB (the head, or the tail / last `tail` lines)."""
    req: dict[str, Any] = {"op": "read", "path": _fs_path_arg(path)}
    if tail is not None:
        req["tail"] = max(0, min(1_000_000, int(tail)))
    return _fs_call(node_ip, req)


def fs_readb(node_ip: str, path: str, offset: int = 0, length: int = 0) -> dict[str, Any]:
    """One byte RANGE of a file as base64 (image preview + download). Read-only, same
    policy, through the read agent (not audited — it is a read). The browser loops on
    `offset` to pull a file of any size; one call is capped at 1 MiB on the node."""
    return _fs_call(node_ip, {"op": "readb", "path": _fs_path_arg(path),
                              "offset": max(0, int(offset)), "len": max(0, int(length))})


def _fs_write_validate(pol: dict[str, Any], op: str, params: dict[str, Any]) -> dict[str, Any]:
    """Per-op argument checks for a file WRITE. The node's fixed script is the real policy
    (roots + deny); this is the parent-side shape gate — op enabled in the allowlist, paths
    absolute (by path, not NAME_RE — the target IS a path), `put` data a legal base64 chunk
    no larger than `put_chunk_bytes`."""
    fs = pol.get("fs") or {}
    if not fs.get("enabled", True):
        raise KoreOpsError("refused: 文件写操作在 allowlist 里被关掉了（kore.fs.enabled=false）")
    if op not in FS_WRITE_OPS:
        raise KoreOpsError(f"refused: {op!r} 不是文件写操作，已知：{', '.join(FS_WRITE_OPS)}")
    if not (fs.get("ops") or {}).get(op, False):
        raise KoreOpsError(f"refused: 文件写操作 {op!r} 在 allowlist 里被关掉了")
    clean: dict[str, Any] = {"op": op, "path": _fs_path_arg(params.get("path"))}
    if op == "rename":
        clean["dst"] = _fs_path_arg(params.get("dst"))
    elif op == "put":
        data = params.get("data")
        if not isinstance(data, str):
            raise KoreOpsError("refused: put 需要一个 base64 字符串 data")
        try:
            raw = base64.b64decode(data.encode("ascii"), validate=True)
        except Exception:  # noqa: BLE001 - binascii.Error / ascii / padding all mean "bad"
            raise KoreOpsError("refused: put 的 data 不是合法 base64") from None
        chunk = int(fs.get("put_chunk_bytes", 49152))
        if len(raw) > chunk:
            raise KoreOpsError(f"refused: 这一块 {len(raw)}B 超过 put_chunk_bytes {chunk}B "
                               "（上传不限大小，但要分块发）")
        clean["data"] = data
        clean["append"] = bool(params.get("append"))
        clean["_bytes"] = len(raw)
    return clean


def fs_write(node_ip: str, op: str, params: dict[str, Any], *,
             who: str = "unknown") -> dict[str, Any]:
    """One file-browser WRITE (mkdir / rename / delete / put), through the SAME write-agent
    pipeline as the tmux verbs and with the SAME accountability: every op lands two audit
    rows (accepted / finished), keyed BY PATH rather than by session name.

    Not a new permission boundary — a WB-token holder can already RCE every node — so the
    gate here is the node's fixed script (roots + deny on every op), not this parent. A
    POLICY refusal (out of roots, a key file, op disabled) comes back as KoreOpsError (403);
    a plain failure (not found, permission, father missing) as `{"ok": false, "error"}`."""
    pol = policy()
    _read_node_gate(node_ip)        # IPv4 + deny_nodes + routable, same as every read
    clean = _fs_write_validate(pol, op, params)
    base = {"at": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "at_epoch": time.time(),
            "verb": "fs", "op": op, "who": who, "node_ip": node_ip, "path": clean["path"]}
    if op == "rename":
        base["dst"] = clean["dst"]
    if op == "put":
        base["bytes"] = clean.get("_bytes", 0)
        base["append"] = clean.get("append", False)
    # prefix + deny_extra injected here (like _fs_run), so the node recomputes roots and the
    # WB-token file is denied even to a write. The `_`-prefixed audit-only keys never travel.
    req = {k: v for k, v in clean.items() if not k.startswith("_")}
    req["prefix"] = getattr(bridge(), "TMUX_PREFIX", "kore-")
    extra = [os.environ.get("WB_TOKEN_FILE") or "", os.path.join(HERE, "workbench", ".token")]
    req["deny_extra"] = [p for p in extra if p.startswith("/")]
    _audit({**base, "action": "accepted"})
    res = _agent_call("fs", node_ip, "", req)
    ok = bool(res.get("ok"))
    refused = res.get("refused")
    _audit({**base, "action": "finished", "ok": ok,
            "error": "" if ok else str(res.get("error") or refused or "")[:500]})
    if refused:
        raise KoreOpsError(f"refused: {refused}")
    return {"ok": ok, "node_ip": node_ip,
            **{k: v for k, v in res.items() if k not in ("ok", "agent")}}


NODE_ACTIONS = ("restart", "upgrade")


def node_action(action: str, node_ip: str, cmd: str, *, kind: str = "node",
                who: str = "unknown", timeout: int = 20) -> dict[str, Any]:
    """Run a FIXED lifecycle command (restart / upgrade) on a node's host, audited.

    NOT a new permission boundary — a WB-token holder can already RCE every node via the
    session write door — so the gate is: policy toggle + a closed action allowlist + the fact
    that `cmd` is built by the server from a template (no user text in it) + this audit log.
    `node_ip` is validated like every read. A restart/upgrade REPLACES the very agent/board
    servicing this call, so `cmd` is expected to be detached (setsid) and the call may return a
    dropped connection instead of a clean rc — that is 'dispatched', not a failure."""
    pol = policy()
    np = pol.get("node_actions") or {}
    if not np.get("enabled", True):
        raise KoreOpsError("refused: node 动作在写策略里被关闭了（node_actions.enabled=false）")
    if action not in NODE_ACTIONS or not (np.get("actions") or {}).get(action, False):
        raise KoreOpsError(f"refused: node 动作 {action!r} 不被允许，已开启：{NODE_ACTIONS}")
    _read_node_gate(node_ip)        # IPv4 + deny_nodes + routable, same as every read/write
    base = {"at": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "at_epoch": time.time(),
            "verb": "node", "op": action, "kind": kind, "who": who, "node_ip": node_ip}
    _audit({**base, "action": "accepted", "cmd": cmd[:500]})
    note = ""
    try:
        res = bridge().sh(node_ip, cmd, timeout)
    except Exception as exc:  # noqa: BLE001 - a restart replaces the agent mid-call; a dropped
        res, note = {}, str(exc)[:200]   # connection is the EXPECTED outcome, not a failure
    out = res.get("stdout", "") if isinstance(res, dict) else ""
    _audit({**base, "action": "finished", "ok": True, "note": note})
    return {"ok": True, "node_ip": node_ip, "action": action, "kind": kind,
            "dispatched": True, "note": note, "stdout": str(out)[:2000]}


def read_verb(verb: str, node_ip: str, name: str, *, who: str = "unknown",
              max_age: float | None = None, **params: Any) -> dict[str, Any]:
    """`read` / `status`: remote but read-only. Cached briefly so a polling browser
    cannot turn one open pane into a round trip every frame.

    Not written to the audit log: the log exists so every *write* to a remote host is
    accountable, and a dashboard polling a pane every few seconds would bury those
    lines under thousands of harmless captures. `who` is still taken so the caller's
    identity is available if that trade is ever revisited.

    Isolated like roster: the read runs in the resident read agent, so a crash there
    costs one child, not the dashboard. A cache miss costs ~20ms, which is what lets
    `/api/kore/stream` answer in under a second and lets `read_cache_s` sit at 0.5 so the
    SECOND viewer of one pane is cheap without being a tick stale.

    ROUND9: `max_age` 是调用方说出「这一拍我最多能接受多旧的屏」。它**只收紧**不放松 ——
    ttl = min(policy 的 read_cache_s, max_age) —— 所以它不是一个绕过缓存策略的旋钮，
    最坏情况是把自己退化成不吃缓存、每拍真读一次（在常驻 read agent 上约 20ms）。为什么
    需要它：方案 C② 打字时把 SSE 的节奏提到 0.13s，而 read_cache_s=0.5 会让其中四拍原地
    拿回同一张旧屏，高频纠正变成高频重复。**不接 HTTP 查询串**：这个值由服务端自己按
    「这个 pane 刚才有没有人打字」算出来，读者递不进来，否则一个只读接口就成了资源旋钮。
    """
    if verb not in READ_VERBS:
        raise KoreOpsError(f"refused: {verb!r} is not a read verb")
    pol = policy()
    clean = _validate(pol, verb, node_ip, name, params)
    # The ANSI flags are PART OF THE KEY. They were not, for ten minutes, and that bug is
    # worth a comment: `read` and `read --ansi` are two different payloads for one pane,
    # so a key without them hands the `<pre>` fallback a screen full of escape codes (or
    # hands xterm.js a stripped one) depending on who asked first inside the TTL.
    key = (verb, node_ip, name, clean.get("lines"), clean.get("ansi"), clean.get("screen"), clean.get("window"), clean.get("pane"))
    ttl = float(pol.get("read_cache_s", 0.5))
    if max_age is not None:
        ttl = min(ttl, max(0.0, float(max_age)))
    with _read_cache_mu:
        hit = _read_cache.get(key)
    if hit and time.time() - hit[0] < ttl:
        return hit[1]
    probe = _read_call(verb, {"node_ip": node_ip, "name": name,
                              "lines": clean.get("lines"),
                              "ansi": clean.get("ansi"),
                              "screen": clean.get("screen"),
                              "window": clean.get("window"),
                              "pane": clean.get("pane")})
    if probe.get("ok"):
        res = dict(probe.get("data") or {})
        res["probe"] = probe.get("probe") or {}
    else:
        res = {"ok": False, "error": probe.get("error") or "probe failed",
               "probe": probe.get("probe") or {}}
    res = {**res, "verb": verb, "node_ip": node_ip, "name": full_name(name),
           "fetched_at": time.time()}
    _read_cache_put(key, res)
    return res


# --------------------------------------------------------------------- write jobs

_jobs: dict[str, dict[str, Any]] = {}
_jobs_order: list[str] = []
_jobs_lock = threading.Lock()


def _remember(job: dict[str, Any]) -> None:
    try:
        keep = max(1, int(policy().get("job_keep", 200) or 200))
    except (TypeError, ValueError):
        keep = 200
    with _jobs_lock:
        _jobs[job["id"]] = job
        _jobs_order.append(job["id"])
        while len(_jobs_order) > keep:
            _jobs.pop(_jobs_order.pop(0), None)


def job(job_id: str) -> dict[str, Any] | None:
    with _jobs_lock:
        j = _jobs.get(job_id)
        return dict(j) if j else None


def jobs(limit: int = 30) -> list[dict[str, Any]]:
    with _jobs_lock:
        ids = _jobs_order[-limit:]
        return [dict(_jobs[i]) for i in reversed(ids) if i in _jobs]


def _worker(j: dict[str, Any], clean: dict[str, Any]) -> None:
    j["state"] = "running"
    j["started_at"] = time.time()
    verb, ip, name = j["verb"], j["node_ip"], j["name_arg"]
    try:
        # The write verbs run in the resident agent child, not here. Validation already
        # happened (submit -> _validate); this parent keeps the ledger and the audit
        # trail, and a crash on the far side of the pipe costs one failed job.
        res = _agent_call(verb, ip, name, clean)
        j["result"] = res
        j["ok"] = bool(res.get("ok"))
        j["error"] = "" if j["ok"] else str(res.get("error") or "")
        j["state"] = "done" if j["ok"] else "failed"
    except Exception as exc:  # noqa: BLE001 - a failed job must be visible, not vanish
        j["state"] = "failed"
        j["ok"] = False
        j["error"] = f"{type(exc).__name__}: {exc}"
        j["result"] = {}
    j["finished_at"] = time.time()
    j["elapsed_s"] = round(j["finished_at"] - j["started_at"], 1)
    if verb in ("start", "stop", "adopt"):
        invalidate_roster_cache()
    try:
        _audit({"at": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "at_epoch": j["finished_at"],
                "action": "finished", "job_id": j["id"], "verb": verb, "who": j["who"],
                "node_ip": ip, "name": j["name"], "ok": j["ok"], "error": j["error"][:500],
                "elapsed_s": j["elapsed_s"],
                # Re-stamped here, not only on `accepted`: the dashboard joins the two halves
                # of an edge on job_id, and a reader that only ever sees `finished` rows (the
                # audit is tailed, `read_audit(limit)` can cut between the pair) would
                # otherwise see a completed write with no idea which round asked for it.
                **({"origin": j["origin"]} if j.get("origin") else {}),
                **({"origin_invalid": j["origin_invalid"]} if j.get("origin_invalid") else {}),
                "result_state": (j.get("result") or {}).get("state", "")})
    except OSError:
        pass


def _clean_origin(raw: Any) -> tuple[dict[str, Any] | None, str]:
    """Shape-check the caller's `origin` claim. Returns (origin, invalid_reason).

    R6-DASHBOARD. Contract, in order of importance:

    1. **It can never refuse a write.** A bad origin yields (None, "<reason>") and the
       caller proceeds exactly as if it had sent nothing. If a malformed origin could
       block a write, `origin` would have become a permission input through the back
       door, and every future caller would have to get it right to be allowed to work.
    2. **Bad input is reported, not silently dropped.** The reason lands in the audit as
       `origin_invalid`, so "somebody is stamping junk" is visible instead of looking
       identical to "nobody stamped anything".
    3. **It is bounded.** The audit log is append-only with no delete path, so an
       unbounded caller-supplied field is a disk-growth hole. Three small fields only.
    """
    if raw is None:
        return None, ""
    if not isinstance(raw, dict):
        return None, f"origin must be an object, got {type(raw).__name__}"
    extra = sorted(set(raw) - {"run_id", "round", "task_id"})
    if extra:
        return None, f"origin has unknown keys: {', '.join(extra)}"
    run_id, task_id = str(raw.get("run_id") or ""), str(raw.get("task_id") or "")
    if not ORIGIN_ID_RE.match(run_id):
        return None, f"origin.run_id must match {ORIGIN_ID_RE.pattern}"
    if not ORIGIN_ID_RE.match(task_id):
        return None, f"origin.task_id must match {ORIGIN_ID_RE.pattern}"
    try:
        rnd = int(raw.get("round"))
    except (TypeError, ValueError):
        return None, "origin.round must be an integer"
    if not 1 <= rnd <= 9999:
        return None, f"origin.round {rnd} is outside 1..9999"
    return {"run_id": run_id, "round": rnd, "task_id": task_id}, ""


def submit(verb: str, node_ip: str, name: str, *, who: str = "unknown",
           **params: Any) -> dict[str, Any]:
    """Validate now, run in a background thread, return a job id immediately.

    Nothing here blocks: `kore_send(wait=True)` can take minutes, and an HTTP handler
    that waited for it would freeze the dashboard for every other viewer too.
    """
    pol = policy()
    at = time.time()
    # Zero-friction REX-style start: auto-mint opaque `t-<8hex>` name and default node/cwd/runtime/provider
    if verb == "start":
        if not str(node_ip or "").strip():
            try:
                node_ip = str(bridge()._local_node_ip() or "")
            except Exception:  # noqa: BLE001
                node_ip = ""
        if not str(name or "").strip():
            name = mint_session_name()
            if not str(params.get("runtime") or "").strip():
                params["runtime"] = "native-pty"
            if not str(params.get("provider") or "").strip():
                params["provider"] = "shell"
        if not str(params.get("cwd") or "").strip():
            params["cwd"] = "~"
    msg = params.get("message")
    # Lifted out of `params` BEFORE validation on purpose: _validate() must not even see
    # it. _validate_params() builds `clean` from scratch per verb, so an extra key would
    # be dropped anyway — but "happens to be ignored" is not the same guarantee as
    # "never reaches the validator", and this is the line that makes it the latter.
    origin, origin_invalid = _clean_origin(params.pop("origin", None))
    base = {
        "at": time.strftime("%Y-%m-%dT%H:%M:%S%z", time.localtime(at)),
        "at_epoch": at, "verb": verb, "who": who, "node_ip": node_ip,
        "name": full_name(name) if _is_valid_name(name) else str(name)[:64],
    }
    if origin is not None:
        base["origin"] = origin
    if origin_invalid:
        base["origin_invalid"] = origin_invalid
    if isinstance(msg, str):
        base["message"] = msg[:200]
        if len(msg) > 200:
            base["message_truncated"] = True
        base["message_sha256"] = hashlib.sha256(msg.encode("utf-8")).hexdigest()
        base["message_bytes"] = len(msg.encode("utf-8"))

    def refuse(reason: str) -> None:
        _audit({**base, "action": "refused", "ok": False, "reason": reason})
        raise KoreOpsError(reason)

    if verb not in WRITE_VERBS:
        refuse(f"refused: {verb!r} is not a write verb. known: {', '.join(WRITE_VERBS)}")
    if verb == "input":
        # One door per verb. `input` IS a write and IS in WRITE_VERBS (that is what makes
        # do_POST and _validate cover it), but its door is `input_keys()`: synchronous, its
        # own minute budget, its own ledger. Letting it through here too would give one
        # verb two gates with two different budgets — and the job-row path is the one that
        # blows `job_keep` at typing speed. Refused loudly rather than quietly allowed.
        refuse("refused: 'input' is synchronous — use koreops.input_keys() / POST "
               "/api/kore/input, not the job queue")
    if verb == "resize":
        # Same rule, same reason (ROUND9). A window drag is not an action worth a job row,
        # and its door is `resize_window()`: synchronous, its own minute budget, its own
        # ledger rows in input.jsonl.
        refuse("refused: 'resize' is synchronous — use koreops.resize_window() / POST "
               "/api/kore/resize, not the job queue")
    try:
        clean = _validate(pol, verb, node_ip, name, params)
    except KoreOpsError as exc:
        refuse(str(exc))
        raise  # unreachable; keeps type checkers honest
    except ValueError as exc:
        _audit({**base, "action": "refused", "ok": False, "reason": str(exc)})
        raise
    ok, recent = _rate_ok(int(pol.get("max_per_minute", 120)))
    if not ok:
        refuse(f"refused: rate limit — {recent} kore writes in the last 60s")

    j = {**base, "id": f"j{int(at)}-{secrets.token_hex(3)}", "name_arg": name,
         "params": {k: v for k, v in clean.items() if k != "message"},
         "state": "queued", "ok": None, "error": "", "result": {},
         "submitted_at": at, "started_at": None, "finished_at": None}
    try:
        _audit({**base, "action": "accepted", "job_id": j["id"], "params": j["params"]})
    except OSError as exc:
        j["state"] = "failed"
        j["ok"] = False
        j["error"] = f"audit write failed: {exc}"
        j["finished_at"] = time.time()
        _remember(j)
        raise
    _remember(j)
    threading.Thread(target=_worker, args=(j, clean), daemon=True,
                     name=f"koreops-{j['id']}").start()
    return dict(j)


def run_sync(verb: str, node_ip: str, name: str, *, timeout: float = 660.0,
             **kw: Any) -> dict[str, Any]:
    """CLI helper: submit then poll until the job settles."""
    j = submit(verb, node_ip, name, **kw)
    deadline = time.time() + timeout
    while time.time() < deadline:
        cur = job(j["id"])
        if cur and cur["state"] in ("done", "failed"):
            return cur
        time.sleep(0.5)
    return job(j["id"]) or j


# --------------------------------------------------------- ROUND8 terminal input
#
# `input` is the fifth write verb and the only synchronous one. The three things that
# make it a different SHAPE from start/stop/send/keys — and why each is not a loophole:
#
#   1. No job row. `job_keep` is 200 and typing a sentence is ~30 batches, so one row per
#      batch would evict every real write from the jobs panel within a minute of typing.
#      The receipt a keystroke needs is the SCREEN, which comes back in the response.
#   2. Its own minute budget. `max_per_minute: 20` is the right number for "somebody
#      clicked 派活"; it is the wrong number for a keyboard by a factor of thirty.
#   3. Its own ledger file. Accountability is unchanged (every batch is recorded, with
#      who / when / where / how many codepoints / a sha256 of the bytes) but it cannot
#      drown the write audit that `_rate_ok` reads.
#
# What is NOT different: `_validate()`. Same enabled / verbs / IPv4 / deny_nodes /
# NAME_RE / protected_sessions / cluster-membership path as every other write, called
# from the same place, with no `if verb == "input"` shortcut anywhere inside it. And the
# only HTTP door is an authenticated POST — `do_POST` reaches this through
# `verb in WRITE_VERBS`, while `_get_api` has no branch that can call it at all.

_input_hits: list[float] = []
_input_mu = threading.Lock()
# ROUND9: `resize`'s own window. A separate list, not a shared one — a browser being
# dragged must not be able to spend the typing budget, and a fast typist must not be able
# to make the board refuse to fit the terminal.
_resize_hits: list[float] = []


def _input_rate_ok(max_per_minute: int) -> tuple[bool, int]:
    """Keystroke budget, counted in memory over a 60s window.

    Deliberately NOT read from a log file the way `_rate_ok` is: that function re-reads
    400 audit rows on every call, which is fine twenty times a minute and absurd six
    hundred times a minute. The trade is that a board restart forgets the window — which
    for a typing budget is the right way to be wrong (worst case: one extra batch).
    """
    return _window_ok(_input_hits, max_per_minute)


def _resize_rate_ok(max_per_minute: int) -> tuple[bool, int]:
    """Same clock, same 60s window, its own list. See `_resize_hits`."""
    return _window_ok(_resize_hits, max_per_minute)


def _window_ok(hits: list[float], max_per_minute: int) -> tuple[bool, int]:
    now = time.monotonic()
    with _input_mu:
        hits[:] = [t for t in hits if now - t < 60.0]
        n = len(hits)
        if n >= max_per_minute:
            return False, n
        hits.append(now)
        return True, n


_INPUT_AUDIT_MU = threading.Lock()


def _audit_input(record: dict[str, Any]) -> dict[str, Any]:
    """Append to the keystroke ledger, rotating at one generation under `_INPUT_AUDIT_MU`.

    No plaintext: `sha256` + `codepoints` (+ `bytes` on accepted rows, which is what the
    far side's tty actually received after the UTF-8 expansion in `_input_apply` — see
    that function for why the two numbers differ), same discipline the `send` audit uses
    for its message. What somebody typed into a claude-code prompt is content; THAT a
    write happened, to which host, at what time, by whom, is the accountability.
    """
    cap = int(policy().get("input_log_max_bytes", 8388608))
    line = json.dumps(record, ensure_ascii=False) + "\n"
    with _INPUT_AUDIT_MU:
        os.makedirs(AUDIT_DIR, exist_ok=True)
        try:
            if os.path.getsize(INPUT_LOG) > cap:
                os.replace(INPUT_LOG, INPUT_LOG + ".1")
        except OSError:
            pass
        with open(INPUT_LOG, "a", encoding="utf-8") as f:
            f.write(line)
    return record


_INPUT_DEDUP_MU = threading.Lock()
_INPUT_DEDUP_RING: dict[tuple[str, str], deque[int]] = {}
_INPUT_DEDUP_INFLIGHT: set[tuple[str, str, int]] = set()
_INPUT_DEDUP_MAX = 64
_INPUT_DEDUP_MAX_KEYS = 512

_ENTITY_REG_MU = threading.Lock()
_ENTITY_REG: Any = None
_ENTITY_REG_KEY: tuple[str, str] = ("", "")
_ENTITY_REG_FALLBACK: Any = None
_ENTITY_REG_FALLBACK_UNTIL: float = 0.0
_ENTITY_REG_FALLBACK_COOLDOWN_S = 5.0
_ENTITY_REG_FALLBACK_MAX = 4096


class _FallbackEntityRegistry:
    """Bounded in-memory fallback used transiently if persistent EntityRegistry fails to load."""

    def __init__(self, max_entries: int = _ENTITY_REG_FALLBACK_MAX) -> None:
        self._mu = threading.Lock()
        self._max = max(64, int(max_entries))
        self._by_key: dict[tuple[str, str], str] = {}
        self._by_id: dict[str, dict[str, Any]] = {}

    def ensure(self, kind: str, key: str, *, label: str = "") -> str:
        k = (str(kind), str(key))
        with self._mu:
            eid = self._by_key.get(k)
            if eid is None:
                if len(self._by_key) >= self._max:
                    old_k = next(iter(self._by_key))
                    old_eid = self._by_key.pop(old_k, None)
                    if old_eid is not None:
                        self._by_id.pop(old_eid, None)
                eid = f"{kind}:{secrets.token_hex(10)}"
                self._by_key[k] = eid
                self._by_id[eid] = {"id": eid, "kind": kind, "key": key, "label": label}
            elif label:
                self._by_id[eid]["label"] = label
            return eid

    def resolve(self, entity_id: str) -> dict[str, Any] | None:
        with self._mu:
            rec = self._by_id.get(str(entity_id))
            return dict(rec) if rec else None

    def key_to_id(self, kind: str, key: str) -> str | None:
        with self._mu:
            return self._by_key.get((str(kind), str(key)))

    def set_label(self, entity_id: str, label: str) -> bool:
        with self._mu:
            rec = self._by_id.get(str(entity_id))
            if not rec:
                return False
            rec["label"] = str(label)
            return True


def _host_local_entity_path() -> str:
    env_rt = (os.environ.get("KORE_RUNTIME_DIR") or "").strip()
    if env_rt:
        base = os.path.abspath(os.path.expanduser(env_rt))
    else:
        try:
            uid = os.getuid()
        except AttributeError:
            uid = 0
        base = os.path.join(tempfile.gettempdir(), f"kore-{uid}")
    return os.path.join(base, "state", "entities.json")


def _get_entity_registry() -> Any:
    """Lazy-load immutable entity ID registry (`kore.protocols.entity_ids` with bounded fallback).

    Uses host-local runtime path (mirroring `BackendRouter`) whenever state sits on GPFS/NFS
    so hot entity operations never stall on shared FS locks, and never permanently pins the
    in-memory fallback on a transient OSError.
    """
    global _ENTITY_REG, _ENTITY_REG_KEY, _ENTITY_REG_FALLBACK, _ENTITY_REG_FALLBACK_UNTIL
    pkg_parent = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    if pkg_parent not in sys.path:
        sys.path.insert(0, pkg_parent)
    local_path = ""
    durable_path = ""
    use_local = True
    try:
        from kore.backends.native_pty import _resolve_pty_state_dir_and_shared  # noqa: PLC0415
        from kore.protocols.entity_ids import default_local_entity_registry_path  # noqa: PLC0415
        durable_dir, on_shared = _resolve_pty_state_dir_and_shared()
        durable_path = os.path.join(durable_dir, "entities.json")
        explicit_state_env = bool(
            (os.environ.get("KORE_PTY_STATE_DIR") or "").strip()
            or (os.environ.get("KORE_STATE_HOME") or "").strip()
        )
        if on_shared or not explicit_state_env:
            local_path = default_local_entity_registry_path()
            use_local = True
        else:
            local_path = durable_path
            use_local = False
    except Exception:  # noqa: BLE001
        local_path = _host_local_entity_path()
        durable_path = local_path
        use_local = True

    mirror_durable = durable_path if (use_local and durable_path and durable_path != local_path) else ""
    cache_key = (local_path, mirror_durable or local_path)
    now = time.monotonic()

    with _ENTITY_REG_MU:
        if _ENTITY_REG is not None and _ENTITY_REG_KEY == cache_key:
            return _ENTITY_REG
        if _ENTITY_REG_FALLBACK is not None and now < _ENTITY_REG_FALLBACK_UNTIL:
            return _ENTITY_REG_FALLBACK
        try:
            from kore.protocols.entity_ids import EntityRegistry, open_local_entity_registry  # noqa: PLC0415
            if mirror_durable:
                reg = open_local_entity_registry(local_path, durable_path=mirror_durable)
            else:
                reg = EntityRegistry(local_path)
            _ENTITY_REG = reg
            _ENTITY_REG_KEY = cache_key
            _ENTITY_REG_FALLBACK_UNTIL = 0.0
            return _ENTITY_REG
        except Exception:  # noqa: BLE001
            if _ENTITY_REG_FALLBACK is None:
                _ENTITY_REG_FALLBACK = _FallbackEntityRegistry()
            _ENTITY_REG_FALLBACK_UNTIL = now + _ENTITY_REG_FALLBACK_COOLDOWN_S
            return _ENTITY_REG_FALLBACK


def ensure_entity_id(kind: str, key: str, *, label: str = "") -> str:
    """Return a stable immutable entity ID (`session:<hex>`, `block:<hex>`, `node:<hex>`)."""
    return str(_get_entity_registry().ensure(kind, key, label=label))


def resolve_entity_id(entity_id: str) -> dict[str, Any] | None:
    """Resolve an immutable entity ID back to `{id, kind, key, label}`."""
    return _get_entity_registry().resolve(entity_id)


def _dedup_is_seen(client_id: str, session_key: str, client_seq: int | None) -> bool:
    """Return True if `(client_id, session_key, client_seq)` was already accepted or is in flight."""
    if not client_id or client_seq is None:
        return False
    seq_i = int(client_seq)
    if seq_i <= 0:
        return False
    key = (str(client_id), str(session_key))
    fkey = (key[0], key[1], seq_i)
    with _INPUT_DEDUP_MU:
        if fkey in _INPUT_DEDUP_INFLIGHT:
            return True
        ring = _INPUT_DEDUP_RING.get(key)
        return bool(ring is not None and seq_i in ring)


def _dedup_try_reserve_state(client_id: str, session_key: str, client_seq: int | None) -> str:
    """Atomically check & reserve `(client_id, session_key, client_seq)`.

    Returns:
      - `"committed"` if already succeeded (safe to return `ok: True, dedup: True`)
      - `"in_flight"` if another call is currently executing (caller MUST NOT return `ok: True`!)
      - `"fresh"` if freshly reserved (caller owns reservation and MUST commit or release)
    """
    if not client_id or client_seq is None:
        return "fresh"
    seq_i = int(client_seq)
    if seq_i <= 0:
        return "fresh"
    key = (str(client_id), str(session_key))
    fkey = (key[0], key[1], seq_i)
    with _INPUT_DEDUP_MU:
        ring = _INPUT_DEDUP_RING.get(key)
        if ring is not None and seq_i in ring:
            return "committed"
        if fkey in _INPUT_DEDUP_INFLIGHT:
            return "in_flight"
        _INPUT_DEDUP_INFLIGHT.add(fkey)
        return "fresh"


def _dedup_try_reserve(client_id: str, session_key: str, client_seq: int | None) -> bool:
    """Atomically check & reserve `(client_id, session_key, client_seq)` as in-flight.

    Returns True if ALREADY seen or currently in-flight (duplicate -> caller must NOT execute).
    Returns False if freshly reserved (caller owns the reservation and MUST call either
    `_dedup_commit` on success or `_dedup_release` on failure/refusal).
    """
    return _dedup_try_reserve_state(client_id, session_key, client_seq) != "fresh"


def _dedup_release(client_id: str, session_key: str, client_seq: int | None) -> None:
    """Release an in-flight reservation after a failed/refused write so retries can proceed."""
    if not client_id or client_seq is None:
        return
    seq_i = int(client_seq)
    if seq_i <= 0:
        return
    fkey = (str(client_id), str(session_key), seq_i)
    with _INPUT_DEDUP_MU:
        _INPUT_DEDUP_INFLIGHT.discard(fkey)


def _dedup_record(client_id: str, session_key: str, client_seq: int | None) -> None:
    """Record `(client_id, session_key, client_seq)` AFTER rate-limit passes and write succeeds."""
    if not client_id or client_seq is None:
        return
    seq_i = int(client_seq)
    if seq_i <= 0:
        return
    key = (str(client_id), str(session_key))
    fkey = (key[0], key[1], seq_i)
    with _INPUT_DEDUP_MU:
        _INPUT_DEDUP_INFLIGHT.discard(fkey)
        ring = _INPUT_DEDUP_RING.get(key)
        if ring is None:
            if len(_INPUT_DEDUP_RING) >= _INPUT_DEDUP_MAX_KEYS:
                oldest = next(iter(_INPUT_DEDUP_RING))
                _INPUT_DEDUP_RING.pop(oldest, None)
            ring = deque(maxlen=_INPUT_DEDUP_MAX)
            _INPUT_DEDUP_RING[key] = ring
        if seq_i not in ring:
            ring.append(seq_i)


_dedup_commit = _dedup_record


def _dedup_seen_or_record(client_id: str, session_key: str, client_seq: int | None) -> bool:
    """Legacy atomic check-and-record helper; new callers should use `_dedup_is_seen` + `_dedup_record`."""
    if not client_id or client_seq is None:
        return False
    seq_i = int(client_seq)
    if seq_i <= 0:
        return False
    key = (str(client_id), str(session_key))
    with _INPUT_DEDUP_MU:
        ring = _INPUT_DEDUP_RING.get(key)
        if ring is None:
            if len(_INPUT_DEDUP_RING) >= _INPUT_DEDUP_MAX_KEYS:
                oldest = next(iter(_INPUT_DEDUP_RING))
                _INPUT_DEDUP_RING.pop(oldest, None)
            ring = deque(maxlen=_INPUT_DEDUP_MAX)
            _INPUT_DEDUP_RING[key] = ring
        if seq_i in ring:
            return True
        ring.append(seq_i)
        return False


def input_keys(node_ip: str, name: str, *, hex_keys: str,
               echo: bool = True, window: int | None = None, pane: int | None = None,
               who: str = "unknown", client_id: str = "", client_seq: int | None = None,
               submit: bool = False, raw_bytes: bool = False) -> dict[str, Any]:
    """One batch of keystrokes, typed now, with the resulting screen as the receipt.

    Synchronous on purpose (see the section comment): the caller is a terminal waiting to
    repaint, not a dashboard waiting for a job id. Everything that can refuse this call
    refuses it BEFORE the write agent is touched, and every refusal is in the ledger.

    `echo=False` asks for the receipt WITHOUT that screen (ROUND10) — for a caller that is
    already watching the same pane as a byte stream. It is written into the ledger row, so
    the ledger still says what happened and under which shape.

    REX-16 extensions:
    - `client_id` + `client_seq`: 64-entry per-(client, session) idempotency ring so WS
      reconnect retries never double-type.
    - `submit=True`: atomically appends CR (`0d`) in the same hex batch if not already
      terminated by CR/LF, guaranteeing no concurrent interleaving between payload and Enter.
    """
    pol = policy()
    at = time.time()
    cps = [c for c in str(hex_keys or "").strip().split(" ") if c]
    if submit and (not cps or cps[-1].lower() not in ("0d", "0a")):
        cps.append("0d")
    eff_hex = " ".join(cps)
    sess_name = full_name(name) if _is_valid_name(name) else str(name)[:64]
    base = {"at": time.strftime("%Y-%m-%dT%H:%M:%S%z", time.localtime(at)),
            "at_epoch": at, "verb": "input", "who": who, "node_ip": node_ip,
            "name": sess_name,
            "codepoints": len(cps), "echo": bool(echo),
            "sha256": hashlib.sha256(" ".join(cps).encode("utf-8")).hexdigest()}
    if client_seq is not None:
        base["client_seq"] = _int_param(client_seq, "client_seq", 0, 2**63 - 1)

    def refuse(reason: str) -> None:
        _audit_input({**base, "action": "refused", "ok": False, "reason": reason})
        raise KoreOpsError(reason)

    try:
        clean = _validate(pol, "input", node_ip, name, {
            "hex": eff_hex, "echo": echo, "window": window, "pane": pane, "raw_bytes": bool(raw_bytes),
        })
    except KoreOpsError as exc:
        refuse(str(exc))
        raise  # unreachable; keeps type checkers honest

    skey = f"{node_ip}/{sess_name}"
    d_state = _dedup_try_reserve_state(client_id, skey, client_seq)
    if d_state == "committed":
        _audit_input({**base, "action": "dedup", "ok": True})
        return {
            "ok": True,
            "dedup": True,
            "sent_bytes": 0,
            "client_seq": int(client_seq) if client_seq is not None else None,
            "fetched_at": time.time(),
            "verb": "input",
            "node_ip": node_ip,
            "name": full_name(name),
        }
    if d_state == "in_flight":
        _audit_input({**base, "action": "dedup_inflight", "ok": False})
        return {
            "ok": False,
            "in_flight": True,
            "retryable": True,
            "dedup": True,
            "error": "request with same client_seq is still in flight; retry if needed",
            "sent_bytes": 0,
            "client_seq": int(client_seq) if client_seq is not None else None,
            "fetched_at": time.time(),
            "verb": "input",
            "node_ip": node_ip,
            "name": full_name(name),
        }

    committed = False
    try:
        ok, recent = _input_rate_ok(int(pol.get("max_input_per_minute", 2400)))
        if not ok:
            refuse(f"refused: input rate limit — {recent} keystroke batches in the last 60s")
        res = _agent_call("input", node_ip, name, clean)
        if res.get("ok"):
            _dedup_commit(client_id, skey, client_seq)
            committed = True
    finally:
        if not committed:
            _dedup_release(client_id, skey, client_seq)
    _audit_input({**base, "action": "accepted", "ok": bool(res.get("ok")),
                  "error": str(res.get("error") or "")[:200],
                  "bytes": res.get("sent_bytes"),
                  "agent": (res.get("agent") or {}).get("pid")})
    # ROUND8 阶段2: stamp the receipt with the same clock, in the same process, that
    # read() stamps `fetched_at` with. The browser has two sources for one pane — this
    # echo and the SSE ticks — and it decides which screen is newer by comparing these
    # numbers. Two clocks (or a missing stamp, which makes the comparison silently
    # vacuous) would turn that into a coin flip and let a pre-keystroke tick paint over
    # the screen the keystroke produced. Not stamped in the write agent for the same
    # reason: that is a different process.
    out = {**res, "fetched_at": time.time(), "verb": "input",
           "node_ip": node_ip, "name": full_name(name)}
    if client_seq is not None:
        out["client_seq"] = int(client_seq)
    return out


def input_raw_bytes(
    node_ip: str,
    name: str,
    data: bytes,
    *,
    submit: bool = False,
    echo: bool = False,
    window: int | None = None,
    pane: int | None = None,
    who: str = "unknown",
    client_id: str = "",
    client_seq: int | None = None,
) -> dict[str, Any]:
    """REX-16 WS-friendly raw UTF-8/VT bytes input through the exact same allowlist & audit door."""
    raw = bytes(data or b"")
    if submit and (not raw or raw[-1:] not in (b"\r", b"\n")):
        raw += b"\r"
    if not raw:
        return {"ok": True, "sent_bytes": 0, "node_ip": node_ip, "name": full_name(name)}
    try:
        decoded_text = raw.decode("utf-8")
        hex_str = " ".join(f"{ord(ch):02x}" for ch in decoded_text)
        use_raw_bytes = False
    except UnicodeDecodeError:
        hex_str = " ".join(f"{b:02x}" for b in raw)
        use_raw_bytes = True
    return input_keys(
        node_ip,
        name,
        hex_keys=hex_str,
        echo=echo,
        window=window,
        pane=pane,
        who=who,
        client_id=client_id,
        client_seq=client_seq,
        submit=False,
        raw_bytes=use_raw_bytes,
    )


def send_atomic(
    node_ip: str,
    name: str,
    text: str,
    *,
    submit: bool = False,
    bracketed: bool = True,
    window: int | None = None,
    pane: int | None = None,
    who: str = "unknown",
    client_id: str = "",
    client_seq: int | None = None,
) -> dict[str, Any]:
    """REX-16/18 atomic bracketed-paste + optional CR in one serialized input batch."""
    raw = str(text or "").encode("utf-8")
    if bracketed and (b"\n" in raw or b"\r" in raw or len(raw) > 64):
        safe_raw = raw.replace(b"\x1b[200~", b"").replace(b"\x1b[201~", b"")
        payload = b"\x1b[200~" + safe_raw + b"\x1b[201~"
    else:
        payload = raw
    return input_raw_bytes(
        node_ip,
        name,
        payload,
        submit=submit,
        echo=False,
        window=window,
        pane=pane,
        who=who,
        client_id=client_id,
        client_seq=client_seq,
    )


def capture_pane(
    node_ip: str,
    name: str,
    *,
    lines: int = 200,
    ansi: bool = False,
    screen: bool = False,
    window: int | None = None,
    pane: int | None = None,
    who: str = "unknown",
) -> dict[str, Any]:
    """REX-18 capture viewport + scrollback helper for CLI & API consumers."""
    return read_verb(
        "read",
        node_ip,
        name,
        who=who,
        lines=max(1, min(5000, int(lines or 200))),
        ansi=bool(ansi),
        screen=bool(screen),
        window=window,
        pane=pane,
    )


def wait_session(
    node_ip: str,
    name: str,
    *,
    timeout: float = 0.0,
    poll_interval: float = 0.25,
    who: str = "unknown",
) -> dict[str, Any]:
    """REX-18 block until target session exits and return its exit_code verbatim."""
    deadline = (time.monotonic() + float(timeout)) if timeout and float(timeout) > 0 else None
    step = max(0.05, min(2.0, float(poll_interval or 0.25)))
    last: dict[str, Any] = {}
    while True:
        st = read_verb("status", node_ip, name, who=who, max_age=0.0)
        last = st if isinstance(st, dict) else {}
        state_str = str(last.get("state") or "").strip().lower()
        exited = (
            state_str in ("exited", "dead", "stopped")
            or (last.get("ok") is True and last.get("tmux") is False and last.get("alive") is not True)
            or (last.get("exit_code") is not None and state_str != "running")
        )
        if exited:
            raw_rc = last.get("exit_code")
            try:
                exit_code = int(raw_rc) if raw_rc is not None else 0
            except (TypeError, ValueError):
                exit_code = 0
            return {
                "ok": True,
                "exited": True,
                "exit_code": exit_code,
                "node_ip": node_ip,
                "name": full_name(name),
                "status": last,
            }
        if deadline is not None:
            rem = deadline - time.monotonic()
            if rem <= 0:
                return {
                    "ok": False,
                    "exited": False,
                    "timed_out": True,
                    "exit_code": 124,
                    "node_ip": node_ip,
                    "name": full_name(name),
                    "status": last,
                }
            time.sleep(min(step, rem))
        else:
            time.sleep(step)


def resize_window(node_ip: str, name: str, *, cols: int, rows: int, auto: bool = False,
                  window: int | None = None, pane: int | None = None, who: str = "unknown",
                  owner: str = "") -> dict[str, Any]:
    """Make the far window `cols`×`rows` now, with the resulting screen as the receipt.

    Same door shape as `input_keys()`: synchronous, no job row, its own minute budget, its
    own ledger rows. Every refusal is written down before the write agent is touched.

    Why this verb exists at all (ROUND9): the browser's terminal must have exactly the far
    side's cols×rows, because the frame protocol repaints by absolute row number. Until now
    the only free variable was the font, so a 131-column session in a narrow window drove
    the font to the 6px floor and still clipped. Pinning the font and resizing the far
    window instead is the chosen fix, and it is a write, so it comes through here.
    """
    pol = policy()
    at = time.time()
    base = {"at": time.strftime("%Y-%m-%dT%H:%M:%S%z", time.localtime(at)),
            "at_epoch": at, "verb": "resize", "who": who, "node_ip": node_ip,
            "name": full_name(name) if _is_valid_name(name) else str(name)[:64],
            "cols": cols if isinstance(cols, int) else str(cols)[:16],
            "rows": rows if isinstance(rows, int) else str(rows)[:16],
            "auto": bool(auto)}

    def refuse(reason: str) -> None:
        _audit_input({**base, "action": "refused", "ok": False, "reason": reason})
        raise KoreOpsError(reason)

    try:
        clean = _validate(pol, "resize", node_ip, name,
                          {"cols": cols, "rows": rows, "auto": auto, "window": window, "pane": pane, "owner": owner})
    except KoreOpsError as exc:
        refuse(str(exc))
        raise  # unreachable; keeps type checkers honest
    ok, recent = _resize_rate_ok(int(pol.get("max_resize_per_minute", 240)))
    if not ok:
        refuse(f"refused: resize rate limit — {recent} resizes in the last 60s")
    res = _agent_call("resize", node_ip, name, clean)
    _audit_input({**base, "action": "accepted", "ok": bool(res.get("ok")),
                  "error": str(res.get("error") or "")[:200],
                  "got": f"{res.get('cols')}x{res.get('rows')}",
                  "agent": (res.get("agent") or {}).get("pid")})
    # Stamped in this process, like input's receipt, because the browser decides which of
    # its two screens is newer by comparing these numbers. See input_keys().
    return {**res, "fetched_at": time.time(), "verb": "resize",
            "node_ip": node_ip, "name": full_name(name)}


def manage_window(node_ip: str, name: str, *, action: str, window: int | None = None,
                  pane: int | None = None, title: str = "", direction: str = "h",
                  cols: int | None = None, rows: int | None = None,
                  who: str = "unknown") -> dict[str, Any]:
    """One tmux window/pane management command (approach A: dashboard action -> tmux command).
    Same door shape as input_keys/resize_window: synchronous, its own ledger rows, every refusal
    written before the write agent is touched. The action set is allowlisted (MANAGE_ACTIONS)."""
    pol = policy()
    at = time.time()
    base = {"at": time.strftime("%Y-%m-%dT%H:%M:%S%z", time.localtime(at)),
            "at_epoch": at, "verb": "manage", "who": who, "node_ip": node_ip,
            "name": full_name(name) if _is_valid_name(name) else str(name)[:64],
            "action": str(action)[:32], "window": window, "pane": pane,
            "title": str(title)[:48]}

    def refuse(reason: str) -> None:
        _audit_input({**base, "action_result": "refused", "ok": False, "reason": reason})
        raise KoreOpsError(reason)

    try:
        clean = _validate(pol, "manage", node_ip, name,
                          {"action": action, "window": window, "pane": pane,
                           "title": title, "dir": direction, "cols": cols, "rows": rows})
    except KoreOpsError as exc:
        refuse(str(exc))
        raise  # unreachable; keeps type checkers honest
    ok, recent = _resize_rate_ok(int(pol.get("max_resize_per_minute", 240)))
    if not ok:
        refuse(f"refused: manage rate limit — {recent} ops in the last 60s")
    res = _agent_call("manage", node_ip, name, clean)
    if res.get("ok"):
        invalidate_roster_cache()
    _audit_input({**base, "action_result": "accepted", "ok": bool(res.get("ok")),
                  "error": str(res.get("error") or "")[:200]})
    return {**res, "fetched_at": time.time(), "verb": "manage",
            "node_ip": node_ip, "name": full_name(name)}


# ------------------------------------------------------- unified Chat API (read + write)


def _validate_chat_node_session(
    pol: dict[str, Any],
    node_ip: str,
    name: str,
    *,
    write: bool,
    allow_empty_name: bool = False,
) -> str:
    if not pol.get("enabled", True):
        raise KoreOpsError("refused: kore operations are disabled in the allowlist")
    if not _is_valid_ip(node_ip):
        raise KoreOpsError(f"refused: {node_ip!r} is not an IPv4 address")
    if node_ip in (pol.get("deny_nodes") or []):
        raise KoreOpsError(f"refused: {node_ip} is in deny_nodes")
    if name is None or name == "":
        if not allow_empty_name:
            raise KoreOpsError(f"refused: session name {name!r} must match {NAME_RE.pattern}")
        full = ""
    else:
        if not _is_valid_name(name):
            raise KoreOpsError(f"refused: session name {name!r} must match {NAME_RE.pattern}")
        full = full_name(name)
        if write and full in (pol.get("protected_sessions") or []):
            raise KoreOpsError(f"refused: {full!r} is in protected_sessions")
    if write and not pol.get("verbs", {}).get("send", False):
        raise KoreOpsError("refused: send verb is disabled in the allowlist")
    allowed = pol.get("nodes") or []
    if "*" in allowed:
        live = alive_ips()
        if node_ip not in live:
            raise KoreOpsError(f"refused: {node_ip} is not a routable node")
    elif node_ip not in allowed:
        raise KoreOpsError(f"refused: {node_ip} is not in kore.nodes")
    else:
        susp = _suspended_node_ips()
        if susp and node_ip in susp:
            try:
                self_ip = bridge()._local_node_ip()
            except Exception:  # noqa: BLE001
                self_ip = ""
            if node_ip != self_ip:
                raise KoreOpsError(f"refused: {node_ip} is suspended")
    return full


def chat_history(
    node_ip: str,
    name: str,
    *,
    limit: int = 80,
    before_offset: int | None = None,
    pane: str = "",
) -> dict[str, Any]:
    """Read paginated normalized ChatEvents for a session (isolated in read-agent)."""
    pol = policy()
    full = _validate_chat_node_session(pol, node_ip, name, write=False)
    params: dict[str, Any] = {
        "session": full,
        "limit": _int_param(limit, "limit", 1, 500, default=80, clamp=True),
        "pane": _validate_chat_pane(pane),
    }
    if before_offset is not None and before_offset != "":
        params["before_offset"] = _int_param(before_offset, "before_offset", 0, 2**62, clamp=True)
    got = _read_call("chat", {"node_ip": node_ip, "op": "chat_history", "params": params})
    if not got.get("ok"):
        return {"ok": False, "error": str(got.get("error") or "chat history failed")}
    data = got.get("data")
    return data if isinstance(data, dict) else {"ok": False, "error": "invalid chat history response"}


def chat_delta(
    node_ip: str,
    name: str,
    *,
    offset: int = 0,
    inode: int = 0,
    after_seq: int = 0,
    pane: str = "",
) -> dict[str, Any]:
    """Read incremental normalized ChatEvents for a session (isolated in read-agent)."""
    pol = policy()
    full = _validate_chat_node_session(pol, node_ip, name, write=False)
    params = {
        "session": full,
        "offset": _int_param(offset, "offset", 0, 2**62, default=0, clamp=True),
        "inode": _int_param(inode, "inode", 0, 2**63 - 1, default=0, clamp=True),
        "after_seq": _int_param(after_seq, "after_seq", 0, 2**62, default=0, clamp=True),
        "pane": _validate_chat_pane(pane),
    }
    got = _read_call("chat", {"node_ip": node_ip, "op": "chat_delta", "params": params})
    if not got.get("ok"):
        return {"ok": False, "error": str(got.get("error") or "chat delta failed")}
    data = got.get("data")
    return data if isinstance(data, dict) else {"ok": False, "error": "invalid chat delta response"}


def chat_subagent_history(
    node_ip: str,
    name: str,
    agent_id: str,
    *,
    limit: int = 80,
    before_offset: int | None = None,
    pane: str = "",
) -> dict[str, Any]:
    """Read paginated normalized ChatEvents for one subagent (isolated in read-agent)."""
    pol = policy()
    full = _validate_chat_node_session(pol, node_ip, name, write=False)
    aid = agent_id.strip() if isinstance(agent_id, str) else ""
    if not aid or not SAFE_SUBAGENT_RE.match(aid) or aid in (".", ".."):
        raise KoreOpsError(f"refused: invalid subagent id {agent_id!r}")
    params: dict[str, Any] = {
        "session": full,
        "agent_id": aid,
        "limit": _int_param(limit, "limit", 1, 500, default=80, clamp=True),
        "pane": _validate_chat_pane(pane),
    }
    if before_offset is not None and before_offset != "":
        params["before_offset"] = _int_param(before_offset, "before_offset", 0, 2**62, clamp=True)
    got = _read_call("chat", {"node_ip": node_ip, "op": "chat_subagent_history", "params": params})
    if not got.get("ok"):
        return {"ok": False, "error": str(got.get("error") or "subagent history failed")}
    data = got.get("data")
    return data if isinstance(data, dict) else {"ok": False, "error": "invalid subagent history response"}


def chat_capabilities(node_ip: str) -> dict[str, Any]:
    """Probe available structured/native runtimes on a node (cached 60s on node)."""
    pol = policy()
    _validate_chat_node_session(pol, node_ip, "", write=False, allow_empty_name=True)
    got = _read_call("chat", {"node_ip": node_ip, "op": "chat_capabilities", "params": {}})
    if not got.get("ok"):
        return {"ok": False, "error": str(got.get("error") or "capabilities probe failed")}
    data = got.get("data")
    return data if isinstance(data, dict) else {"ok": False, "error": "invalid capabilities response"}


def pty_promote(node_ip: str, name: str, *, who: str = "unknown") -> dict[str, Any]:
    """Promote an ephemeral native-pty scratch terminal into a persistent sidebar session."""
    pol = policy()
    full = _validate_chat_node_session(pol, node_ip, name, write=True)
    res = _agent_call("pty", node_ip, name, {"op": "promote"})
    if res.get("ok"):
        invalidate_roster_cache()
    _audit_input({
        "at": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "at_epoch": time.time(),
        "verb": "pty-promote", "who": who, "node_ip": node_ip, "name": full,
        "ok": bool(res.get("ok")), "error": str(res.get("error") or "")[:200],
    })
    return {**res, "node_ip": node_ip, "name": full}


_ALLOWED_PERMISSION_DECISIONS = frozenset({
    "accept",
    "acceptForSession",
    "acceptAlways",
    "decline",
    "cancel",
    "allow",
    "deny",
    "approve",
    "reject",
    "allow_once",
    "allow_always",
    "reject_once",
    "reject_always",
    "pick",
    "key",
})


def _clean_attachments(attachments: Any) -> list[dict[str, Any]]:
    if not isinstance(attachments, list):
        return []
    out: list[dict[str, Any]] = []
    for item in attachments[:16]:
        if isinstance(item, dict):
            out.append(dict(item))
    return out


def chat_send(
    node_ip: str,
    name: str,
    text: str,
    *,
    attachments: list[dict[str, Any]] | None = None,
    model: str = "",
    effort: str = "",
    runtime_mode: str = "",
    interaction_mode: str = "",
    service_tier: str = "",
    pane: str = "",
    who: str = "unknown",
) -> dict[str, Any]:
    """Send a chat prompt to a structured, native-pty, or tmux session via the write agent."""
    pol = policy()
    full = _validate_chat_node_session(pol, node_ip, name, write=True)
    clean_att = _clean_attachments(attachments)
    if (not isinstance(text, str) or not text.strip()) and not clean_att:
        raise KoreOpsError("refused: empty chat message")
    text_str = text if isinstance(text, str) else ""
    nbytes = len(text_str.encode("utf-8"))
    cap = max(int(pol.get("max_message_bytes", 2097152)), 4 * 1024 * 1024)
    if nbytes > cap:
        raise KoreOpsError(f"refused: chat message is {nbytes}B, limit is {cap}B")
    clean_pane = _validate_chat_pane(pane)
    ok, recent = _rate_ok(int(pol.get("max_per_minute", 120)))
    if not ok:
        raise KoreOpsError(f"refused: rate limit — {recent} writes in the last 60s")
    payload: dict[str, Any] = {"op": "send", "text": text_str, "pane": clean_pane}
    if clean_att:
        payload["attachments"] = clean_att
    if model:
        payload["model"] = str(model)[:128]
    if effort:
        payload["effort"] = str(effort)[:32]
    if runtime_mode:
        payload["runtime_mode"] = str(runtime_mode)[:64]
    if interaction_mode:
        payload["interaction_mode"] = str(interaction_mode)[:32]
    if service_tier:
        payload["service_tier"] = str(service_tier)[:32]
    res = _agent_call("chat", node_ip, name, payload)
    if res.get("ok"):
        invalidate_roster_cache()
    _audit_input({
        "at": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "at_epoch": time.time(),
        "verb": "chat-send", "who": who, "node_ip": node_ip, "name": full,
        "bytes": nbytes, "ok": bool(res.get("ok")), "error": str(res.get("error") or "")[:200],
    })
    return {**res, "node_ip": node_ip, "name": full}


def chat_cancel(
    node_ip: str,
    name: str,
    *,
    force: bool = False,
    pane: str = "",
    who: str = "unknown",
) -> dict[str, Any]:
    pol = policy()
    full = _validate_chat_node_session(pol, node_ip, name, write=True)
    clean_pane = _validate_chat_pane(pane)
    ok, recent = _rate_ok(int(pol.get("max_per_minute", 120)))
    if not ok:
        raise KoreOpsError(f"refused: rate limit — {recent} writes in the last 60s")
    payload: dict[str, Any] = {"op": "cancel", "force": bool(force)}
    if clean_pane:
        payload["pane"] = clean_pane
    res = _agent_call("chat", node_ip, name, payload)
    _audit_input({
        "at": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "at_epoch": time.time(),
        "verb": "chat-cancel", "who": who, "node_ip": node_ip, "name": full,
        "ok": bool(res.get("ok")), "error": str(res.get("error") or "")[:200],
    })
    return {**res, "node_ip": node_ip, "name": full}


def chat_permission(
    node_ip: str,
    name: str,
    request_id: str,
    decision: str,
    *,
    option_id: str = "",
    feedback: str = "",
    answers: dict[str, Any] | None = None,
    pane: str = "",
    interrupt: bool = False,
    who: str = "unknown",
) -> dict[str, Any]:
    pol = policy()
    full = _validate_chat_node_session(pol, node_ip, name, write=True)
    if not request_id or len(request_id) > 128:
        raise KoreOpsError("refused: invalid request_id")
    if decision not in _ALLOWED_PERMISSION_DECISIONS:
        raise KoreOpsError(f"refused: invalid permission decision {decision!r}")
    clean_pane = _validate_chat_pane(pane)
    ok, recent = _rate_ok(int(pol.get("max_per_minute", 120)))
    if not ok:
        raise KoreOpsError(f"refused: rate limit — {recent} writes in the last 60s")
    payload: dict[str, Any] = {
        "op": "permission",
        "request_id": request_id,
        "decision": decision,
        "option_id": str(option_id or "")[:128],
    }
    if feedback:
        payload["feedback"] = str(feedback)[:4096]
    if isinstance(answers, dict):
        payload["answers"] = dict(answers)
    if clean_pane:
        payload["pane"] = clean_pane
    if interrupt:
        payload["interrupt"] = True
    res = _agent_call("chat", node_ip, name, payload)
    _audit_input({
        "at": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "at_epoch": time.time(),
        "verb": "chat-permission", "who": who, "node_ip": node_ip, "name": full,
        "request_id": request_id, "decision": decision,
        "ok": bool(res.get("ok")), "error": str(res.get("error") or "")[:200],
    })
    return {**res, "node_ip": node_ip, "name": full}


def chat_set_mode(
    node_ip: str,
    name: str,
    *,
    runtime_mode: str = "",
    interaction_mode: str = "",
    who: str = "unknown",
) -> dict[str, Any]:
    pol = policy()
    full = _validate_chat_node_session(pol, node_ip, name, write=True)
    rt = str(runtime_mode or "").strip()
    inter = str(interaction_mode or "").strip()
    if not rt and not inter:
        raise KoreOpsError("refused: runtime_mode or interaction_mode is required")
    if len(rt) > 64 or len(inter) > 32:
        raise KoreOpsError("refused: invalid mode value")
    ok, recent = _rate_ok(int(pol.get("max_per_minute", 120)))
    if not ok:
        raise KoreOpsError(f"refused: rate limit — {recent} writes in the last 60s")
    res = _agent_call("chat", node_ip, name, {
        "op": "set_mode",
        "runtime_mode": rt,
        "interaction_mode": inter,
    })
    _audit_input({
        "at": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "at_epoch": time.time(),
        "verb": "chat-set-mode", "who": who, "node_ip": node_ip, "name": full,
        "runtime_mode": rt, "interaction_mode": inter,
        "ok": bool(res.get("ok")), "error": str(res.get("error") or "")[:200],
    })
    return {**res, "node_ip": node_ip, "name": full}


def chat_set_model(
    node_ip: str,
    name: str,
    *,
    model: str = "",
    effort: str = "",
    service_tier: str = "",
    pane: str = "",
    who: str = "unknown",
) -> dict[str, Any]:
    pol = policy()
    full = _validate_chat_node_session(pol, node_ip, name, write=True)
    m = str(model or "").strip()
    eff = str(effort or "").strip()
    tier = str(service_tier or "").strip()
    if not m and not eff and not tier:
        raise KoreOpsError("refused: model, effort, or service_tier is required")
    if len(m) > 128 or len(eff) > 32 or len(tier) > 32:
        raise KoreOpsError("refused: invalid model parameter")
    clean_pane = _validate_chat_pane(pane)
    ok, recent = _rate_ok(int(pol.get("max_per_minute", 120)))
    if not ok:
        raise KoreOpsError(f"refused: rate limit — {recent} writes in the last 60s")
    res = _agent_call("chat", node_ip, name, {
        "op": "set_model",
        "model": m,
        "effort": eff,
        "service_tier": tier,
        "pane": clean_pane,
    })
    _audit_input({
        "at": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "at_epoch": time.time(),
        "verb": "chat-set-model", "who": who, "node_ip": node_ip, "name": full,
        "model": m, "effort": eff, "service_tier": tier,
        "ok": bool(res.get("ok")), "error": str(res.get("error") or "")[:200],
    })
    return {**res, "node_ip": node_ip, "name": full}


def chat_compact(
    node_ip: str,
    name: str,
    *,
    instructions: str = "",
    pane: str = "",
    who: str = "unknown",
) -> dict[str, Any]:
    pol = policy()
    full = _validate_chat_node_session(pol, node_ip, name, write=True)
    clean_pane = _validate_chat_pane(pane)
    ok, recent = _rate_ok(int(pol.get("max_per_minute", 120)))
    if not ok:
        raise KoreOpsError(f"refused: rate limit — {recent} writes in the last 60s")
    inst = str(instructions or "").strip()[:4096]
    res = _agent_call("chat", node_ip, name, {
        "op": "compact",
        "instructions": inst,
        "pane": clean_pane,
    })
    _audit_input({
        "at": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "at_epoch": time.time(),
        "verb": "chat-compact", "who": who, "node_ip": node_ip, "name": full,
        "ok": bool(res.get("ok")), "error": str(res.get("error") or "")[:200],
    })
    return {**res, "node_ip": node_ip, "name": full}


def chat_steer(
    node_ip: str,
    name: str,
    text: str,
    *,
    interrupt: bool = False,
    attachments: list[dict[str, Any]] | None = None,
    pane: str = "",
    who: str = "unknown",
) -> dict[str, Any]:
    pol = policy()
    full = _validate_chat_node_session(pol, node_ip, name, write=True)
    if not isinstance(text, str) or not text.strip():
        raise KoreOpsError("refused: empty steer text")
    nbytes = len(text.encode("utf-8"))
    cap = max(int(pol.get("max_message_bytes", 2097152)), 4 * 1024 * 1024)
    if nbytes > cap:
        raise KoreOpsError(f"refused: steer message is {nbytes}B, limit is {cap}B")
    clean_pane = _validate_chat_pane(pane)
    ok, recent = _rate_ok(int(pol.get("max_per_minute", 120)))
    if not ok:
        raise KoreOpsError(f"refused: rate limit — {recent} writes in the last 60s")
    payload: dict[str, Any] = {
        "op": "steer",
        "text": text,
        "interrupt": bool(interrupt),
        "pane": clean_pane,
    }
    clean_att = _clean_attachments(attachments)
    if clean_att:
        payload["attachments"] = clean_att
    res = _agent_call("chat", node_ip, name, payload)
    _audit_input({
        "at": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "at_epoch": time.time(),
        "verb": "chat-steer", "who": who, "node_ip": node_ip, "name": full,
        "bytes": nbytes, "interrupt": bool(interrupt),
        "ok": bool(res.get("ok")), "error": str(res.get("error") or "")[:200],
    })
    return {**res, "node_ip": node_ip, "name": full}


def chat_models(node_ip: str, name: str, *, refresh: bool = False) -> dict[str, Any]:
    """List available models for a structured session (isolated in read-agent)."""
    pol = policy()
    full = _validate_chat_node_session(pol, node_ip, name, write=False)
    got = _read_call("chat", {
        "node_ip": node_ip,
        "op": "chat_models",
        "params": {"session": full, "refresh": bool(refresh)},
    })
    if not got.get("ok"):
        return {"ok": False, "error": str(got.get("error") or "chat models failed")}
    data = got.get("data")
    return data if isinstance(data, dict) else {"ok": False, "error": "invalid chat models response"}


def chat_handoff(
    node_ip: str,
    name: str,
    target_runtime: str,
    *,
    mode: str = "resume",
    new_name: str = "",
    pane: str = "",
    provider: str = "",
    binary: str = "",
    extra_args: list[str] | None = None,
    env: dict[str, str] | None = None,
    who: str = "unknown",
) -> dict[str, Any]:
    pol = policy()
    full = _validate_chat_node_session(pol, node_ip, name, write=True)
    if not pol.get("verbs", {}).get("start", False):
        raise KoreOpsError("refused: verb 'start' is disabled in the allowlist")
    if target_runtime not in ("structured", "tmux", "native-pty"):
        raise KoreOpsError(f"refused: unknown target_runtime {target_runtime!r}")
    if mode not in ("resume", "fork"):
        raise KoreOpsError(f"refused: unknown handoff mode {mode!r}")
    if new_name is not None and new_name != "":
        if not _is_valid_name(new_name):
            raise KoreOpsError(f"refused: new_name {new_name!r} must match {NAME_RE.pattern}")
        eff_new_name = new_name
    else:
        eff_new_name = ""
    target_session = eff_new_name or f"{name}-{'chat' if target_runtime == 'structured' else 'term'}"
    target_full = full_name(target_session)
    if target_full in (pol.get("protected_sessions") or []):
        raise KoreOpsError(f"refused: {target_full!r} is in protected_sessions")
    clean_pane = _validate_chat_pane(pane)
    clean_provider = ""
    if provider is not None and provider != "":
        if not isinstance(provider, str):
            raise KoreOpsError("refused: provider must be a string")
        clean_provider = provider.strip().lower()
        if len(clean_provider) > 32 or any(c in clean_provider for c in "\x00\r\n;|&$`<>"):
            raise KoreOpsError("refused: provider contains invalid characters")
    if target_runtime == "structured" and clean_provider == "shell":
        raise ValueError("structured runtime is not supported for shell; use native-pty or tmux")
    clean_bin, clean_args, clean_env = _validate_launch_overrides(binary, extra_args, env)
    ok, recent = _rate_ok(int(pol.get("max_per_minute", 120)))
    if not ok:
        raise KoreOpsError(f"refused: rate limit — {recent} writes in the last 60s")
    ho_payload: dict[str, Any] = {
        "op": "handoff",
        "target_runtime": target_runtime,
        "mode": mode,
        "new_name": eff_new_name,
    }
    if clean_pane:
        ho_payload["pane"] = clean_pane
    if clean_provider:
        ho_payload["provider"] = clean_provider
    if clean_bin:
        ho_payload["binary"] = clean_bin
    if clean_args:
        ho_payload["extra_args"] = clean_args
    if clean_env:
        ho_payload["env"] = clean_env
    res = _agent_call("chat", node_ip, name, ho_payload)
    if res.get("ok"):
        invalidate_roster_cache()
    _audit_input({
        "at": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "at_epoch": time.time(),
        "verb": "chat-handoff", "who": who, "node_ip": node_ip, "name": full,
        "target_runtime": target_runtime, "mode": mode,
        "ok": bool(res.get("ok")), "error": str(res.get("error") or "")[:200],
    })
    return res


# ------------------------------------------------------- ROUND10 tap (byte stream)
#
# Why there is a second read path at all. The `read` verb hands back a *screen*: a
# capture, ~21ms of far-side work, which a client then has to ask for on a tick. Measured
# on this board the tick was the whole lag (1000ms idle / 130ms while typing), and no tick
# is short enough — polling for keystroke echo means paying for a round trip per frame
# whether or not anything happened. This path hands back *bytes*: one resident
# `tmux -C attach -r` on the node, and the bytes it sees arrive here 1.2ms later
# (measured). It is read-only by construction — the control connection is opened with `-r`
# and never written to, so the only way this path can change the far side is not to exist.
# Geometry still goes through the `resize` write door, which is where authority lives.


def _tap_say(kind: str, payload: str = "") -> bool:
    """One line of the stdout protocol. False means the reader is gone.

    The protocol, one event per line, newline-framed so a relay can forward it without
    understanding any of it:
        r <cols>x<rows>   attached; this is the far geometry right now
        o <base64>        a block of bytes for the emulator
        g <cols>x<rows>   the far window changed size (a repaint rides in the next `o`)
        h <epoch>         heartbeat: nothing happened over there, still attached
        e <message>       over — refused, dead session, or the stream was closed
    base64 because this is a byte stream going down a line-framed pipe and then into an
    SSE event, and both of those end at a newline.
    """
    try:
        sys.stdout.write(f"{kind} {payload}\n" if payload else f"{kind}\n")
        sys.stdout.flush()
        return True
    except (BrokenPipeError, ValueError):
        # The reader went away. That is the liveness signal for this whole path: no timer
        # decides when a tap is stale, the pipe does.
        return False


class _TapStop(BaseException):
    """Internal clean-shutdown exception for `koreops.py tap` SIGTERM handling."""


def _tap_sigterm(signum, frame):  # noqa: ARG001 - signal handler signature
    raise _TapStop()


def tap_stream(node_ip: str, name: str, *, window: int | None = None, pane: int | None = None,
               who: str = "unknown", since_seq: int = 0) -> int:
    """`koreops.py tap <node_ip> <name>`: own one byte tap, print its bytes, forever.

    Runs in a child so a wedged node can never park the board. It is a READ door —
    `_validate` with the `read` verb, no rate ledger, no job row, nothing written anywhere
    near the far side.
    """
    pol = policy()
    try:
        # SIGTERM is how the board lets go of a tap (the browser closed the pane). Default
        # SIGTERM would kill this process without running the `finally` below, and the far
        # `tmux -C` would then only go away when its owner's death was noticed. Raising
        # instead means the normal shutdown path runs and the remote process is gone now.
        signal.signal(signal.SIGTERM, _tap_sigterm)
    except (ValueError, OSError):
        pass  # not the main thread: the finally still runs on every other exit
    try:
        # Direct in-process liveness check: NEVER spawn a nested `read-agent` subprocess per tap!
        _validate(pol, "read", node_ip, name, {}, direct_liveness=True)
        sess = full_name(name)
        # Written to the input ledger, NOT log.jsonl, and for the same reason keystrokes are:
        # `_rate_ok()` counts accepted writes inside the last 400 rows of log.jsonl, so rows
        # that are not writes would widen that window and make the write rate limit looser the
        # more panes somebody watches. A tap is a read; it has no business in the write ledger.
        _audit_input({"at": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "at_epoch": time.time(),
                      "verb": "tap", "who": who, "node_ip": node_ip, "name": sess,
                      "action": "attach", "ok": True, "since_seq": max(0, int(since_seq or 0))})
        # Everything above here is node-agnostic (refusal gate + audit). The tail routes PER
        # NODE exactly as the engine's `sh()` does — the server's own node taps in-process,
        # any other node taps through its agent over HTTP — and both re-emit the IDENTICAL
        # r/o/g/h/e protocol, so tap_spawn, server.py's _sse_bytes/_tap_relay and index.html
        # never learn which backend produced the bytes.
        br = bridge()
        if node_ip == br._local_node_ip():
            return _tap_local(br, node_ip, sess, pol, window, pane, since_seq=max(0, int(since_seq or 0)))
        return _tap_http(br, node_ip, sess, pol, window, pane, since_seq=max(0, int(since_seq or 0)))
    except KoreOpsError as exc:
        _tap_say("e", str(exc))
        return 2
    except (_TapStop, KeyboardInterrupt):
        return 0
    finally:
        # Restore default SIGTERM before interpreter/threading._shutdown() runs, so a
        # late SIGTERM during process teardown never raises `_TapStop` into stderr.
        try:
            signal.signal(signal.SIGTERM, signal.SIG_DFL)
        except (ValueError, OSError):
            pass


def validate_local_upload_path(dest_dir: str, filename: str = "", *, check_realpath: bool = True) -> str:
    """Enforce koreops FS write deny policy (`KORE_FS_DENY`, secret dirs, `cwd_roots`) on uploads.

    Set `check_realpath=False` when pre-validating a remote node path before forwarding.
    Returns the canonical path of `dest_dir` or raises `KoreOpsError` (403).
    """
    for env_name in ("KORE_FS_DENY", "KORE_FS_ROOTS"):
        for item in (os.environ.get(env_name) or "").split(os.pathsep):
            if item and not item.startswith("/"):
                raise KoreOpsError(f"refused: {env_name} contains non-absolute path {item!r}")

    if not isinstance(dest_dir, str) or not dest_dir or not os.path.isabs(dest_dir) or "\x00" in dest_dir:
        raise KoreOpsError("refused: upload cwd must be an absolute path")
    if ".." in dest_dir.replace("\\", "/").split("/"):
        raise KoreOpsError("refused: upload cwd may not contain '..'")
    norm_dir = os.path.normpath(dest_dir)
    real_dir = os.path.realpath(dest_dir) if check_realpath else norm_dir

    def _under(p: str, base: str) -> bool:
        b = base.rstrip("/") or "/"
        if b == "/":
            return p.startswith("/")
        return p == b or p.startswith(b + "/")

    secret_dir_names = (".ssh", ".kore", ".cc-bridge-dsh", ".gnupg", ".aws")
    deny_env_list = [d for d in (os.environ.get("KORE_FS_DENY") or "").split(os.pathsep) if d and d.startswith("/")]

    def _check_denied_path(p: str) -> None:
        for sys_dir in ("/proc", "/sys", "/dev", "/etc"):
            if _under(p, sys_dir):
                raise KoreOpsError(f"refused: uploads to system directory {sys_dir} are forbidden")
        parts = [seg for seg in p.split("/") if seg]
        if any(seg in secret_dir_names for seg in parts):
            raise KoreOpsError("refused: uploads to secret/credential directory are forbidden")
        if any(parts[i:i + 2] == [".config", "systemd"] for i in range(len(parts) - 1)):
            raise KoreOpsError("refused: uploads to .config/systemd are forbidden")
        for deny_raw in deny_env_list:
            if _under(p, os.path.normpath(deny_raw)) or (
                check_realpath and _under(p, os.path.realpath(deny_raw))
            ):
                raise KoreOpsError(f"refused: target directory is denied by KORE_FS_DENY ({deny_raw})")

    _check_denied_path(norm_dir)
    if real_dir != norm_dir:
        _check_denied_path(real_dir)

    pol = policy()
    roots = pol.get("cwd_roots") or []
    if roots and not any(
        _under(real_dir, os.path.normpath(r)) or (check_realpath and _under(real_dir, os.path.realpath(r)))
        for r in roots
    ):
        raise KoreOpsError(f"refused: upload directory {real_dir!r} is outside cwd_roots")

    if filename:
        if (
            not isinstance(filename, str)
            or "\x00" in filename
            or "/" in filename
            or "\\" in filename
            or filename in (".", "..")
        ):
            raise KoreOpsError(f"refused: invalid upload filename {filename!r}")
        target = os.path.join(real_dir, filename)
        real_target = os.path.realpath(target) if check_realpath else os.path.normpath(target)
        if not _under(real_target, real_dir):
            raise KoreOpsError("refused: upload filename escapes target directory")
        _check_denied_path(real_target)
        secret_file_re = re.compile(
            r"^(authorized_keys|id_(rsa|dsa|ecdsa|ed25519).*|.*\.pem|.*\.key|"
            r"\.?[A-Za-z0-9_-]*\.token|\.netrc|\.git-credentials|\.pgpass)\Z"
        )
        if secret_file_re.match(filename) or secret_file_re.match(os.path.basename(real_target)):
            raise KoreOpsError(f"refused: uploading secret/credential file {filename!r} is forbidden")
        for extra_deny in (os.environ.get("WB_TOKEN_FILE") or "", os.path.join(HERE, "workbench", ".token")):
            if extra_deny and extra_deny.startswith("/"):
                deny_cands = {os.path.normpath(extra_deny)}
                if check_realpath:
                    deny_cands.add(os.path.realpath(extra_deny))
                if real_target in deny_cands or os.path.normpath(target) in deny_cands:
                    raise KoreOpsError("refused: overwriting token file is forbidden")

    return real_dir


def pty_format_slice(
    node_ip: str,
    name: str,
    *,
    mode: str = "viewport",
    lines: int = 120,
    ansi: bool = False,
    max_bytes: int = 262144,
    inline_limit: int = 524288,
) -> dict[str, Any]:
    """REX-04 format a PTY EventRing slice (`viewport|tail|scrollback|full`) locally or remotely."""
    _read_node_gate(node_ip)
    if not _is_valid_name(name):
        raise KoreOpsError(f"refused: session name {name!r} must match {NAME_RE.pattern}")
    br = bridge()
    full = full_name(name)
    m_clean = str(mode or "viewport").strip().lower()
    l_clean = _int_param(lines, "lines", 1, 50000, default=120, clamp=True)
    mb_clean = _int_param(max_bytes, "max_bytes", 4096, 8 * 1024 * 1024, default=262144, clamp=True)
    il_clean = _int_param(inline_limit, "inline_limit", 4096, 64 * 1024 * 1024, default=524288, clamp=True)
    if node_ip == br._local_node_ip():
        from kore.backends.native_pty import NativePtyClient  # noqa: PLC0415
        cli = NativePtyClient(runtime_dir=_canonical_pty_runtime_dir(), auto_start=False)
        if hasattr(cli, "format_slice"):
            return cli.format_slice(
                full,
                mode=m_clean,
                lines=l_clean,
                ansi=bool(ansi),
                max_bytes=mb_clean,
                inline_limit=il_clean,
            )
        return {"ok": False, "error": "format_slice unsupported"}
    return br.node_runtime_call(
        node_ip,
        "pty_format_slice",
        {
            "session": full,
            "mode": m_clean,
            "lines": l_clean,
            "ansi": bool(ansi),
            "max_bytes": mb_clean,
            "inline_limit": il_clean,
        },
    )


def pty_blob_read(
    node_ip: str,
    blob_id: str,
    *,
    offset: int = 0,
    max_bytes: int = 65536,
) -> dict[str, Any]:
    """REX-04 UTF-8 boundary-safe paginated blob reader locally or remotely."""
    _read_node_gate(node_ip)
    bid = blob_id.strip() if isinstance(blob_id, str) else ""
    if not RESUME_ID_RE.match(bid):
        raise KoreOpsError("refused: invalid blob_id")
    off_clean = _int_param(offset, "offset", 0, 2**62, default=0, clamp=True)
    mb_clean = _int_param(max_bytes, "max_bytes", 1, 1048576, default=65536, clamp=True)
    br = bridge()
    if node_ip == br._local_node_ip():
        from kore.backends.native_pty import NativePtyClient  # noqa: PLC0415
        cli = NativePtyClient(runtime_dir=_canonical_pty_runtime_dir(), auto_start=False)
        if hasattr(cli, "blob_read"):
            return cli.blob_read(bid, offset=off_clean, max_bytes=mb_clean)
        return {"ok": False, "error": "blob_read unsupported"}
    return br.node_runtime_call(
        node_ip,
        "pty_blob_read",
        {"blob_id": bid, "offset": off_clean, "max_bytes": mb_clean},
    )


def validate_wake_cwd(pol: dict[str, Any], cwd: Any) -> str:
    """Validate an optional wake ``cwd`` against CWD_RE / ``..`` / ``cwd_roots``.

    Raises ``ValueError`` (-> HTTP 400) on malformed or out-of-root paths.
    """
    if cwd is None:
        return ""
    if not isinstance(cwd, str):
        raise ValueError("cwd must be a string")
    cwd_s = cwd.strip()
    if not cwd_s:
        return ""
    home = bool(HOME_CWD_RE.match(cwd_s))
    if not home and not CWD_RE.match(cwd_s):
        raise ValueError(f"cwd {cwd_s!r} must be an absolute path or ~ / ~/<path>")
    if ".." in cwd_s.split("/"):
        raise ValueError("cwd may not contain '..'")
    roots = pol.get("cwd_roots") or []
    if not home and roots and not any(
        cwd_s == str(r) or cwd_s.startswith(str(r).rstrip("/") + "/") for r in roots
    ):
        raise ValueError(f"cwd {cwd_s!r} is outside cwd_roots {roots}")
    return cwd_s


def validate_wake_resume_id(resume_id: Any) -> str:
    """Validate an optional wake ``resume_id`` via the shared provider validator (ValueError on invalid)."""
    if resume_id is None:
        return ""
    if not isinstance(resume_id, str):
        raise ValueError(f"invalid resume_id: {resume_id!r}")
    rid = resume_id.strip()
    if not rid:
        return ""
    try:
        from kore.providers.base import validate_resume_session_id  # noqa: PLC0415

        return validate_resume_session_id(rid)
    except ValueError:
        raise ValueError(f"unsafe resume_id: {resume_id!r}") from None


def wake_policy_gate(
    pol: dict[str, Any],
    node_ip: str,
    name: str,
    *,
    local_ip: str = "",
) -> str:
    """Full write-policy gate for waking a dormant session. Raises ``KoreOpsError`` (-> 403)."""
    if not pol.get("enabled", True):
        raise KoreOpsError("refused: kore operations are disabled in the allowlist")
    verbs = pol.get("verbs") or {}
    if not (verbs.get("start") or verbs.get("send")):
        raise KoreOpsError("refused: wake requires verbs.start or verbs.send in the allowlist")
    if not _is_valid_ip(node_ip):
        raise KoreOpsError(f"refused: {node_ip!r} is not an IPv4 address")
    if node_ip in (pol.get("deny_nodes") or []):
        raise KoreOpsError(f"refused: {node_ip} is in deny_nodes (a node this board must never drive)")
    if not _is_valid_name(name):
        raise KoreOpsError(f"refused: session name {name!r} must match {NAME_RE.pattern}")
    full = full_name(name)
    protected = pol.get("protected_sessions") or []
    if full in protected or name in protected:
        raise KoreOpsError(
            f"refused: {full!r} is in protected_sessions — somebody is working in it"
        )
    validate_node_gate(pol, node_ip)
    try:
        susp = _suspended_node_ips()
    except Exception:  # noqa: BLE001
        susp = set()
    if susp and node_ip in susp and node_ip != local_ip:
        raise KoreOpsError(f"refused: {node_ip} is suspended")
    return full


def wake_session(
    node_ip: str,
    name: str,
    *,
    command: str | list[str] | None = None,
    cwd: str = "",
    provider: str = "",
    resume_id: str = "",
    server_url: str = "",
    wb_token: str = "",
    node_label: str = "",
    ssh_auth_sock: str = "",
    bin_dir: str = "",
    timeout: float = 25.0,
    who: str = "unknown",
    record_audit: bool = True,
) -> dict[str, Any]:
    """Wake a dormant native-pty session locally (in-process PtyDaemon) or on a remote node.

    Enforces the full write policy (``enabled``, ``verbs.start|send``, node gate,
    ``protected_sessions``, suspended nodes) and records audit rows. Internal ``command``
    may be a ``list[str]`` and is never coerced to its ``repr``.
    """
    pol = policy()
    br = bridge()
    try:
        self_ip = str(br._local_node_ip() or "")
    except Exception:  # noqa: BLE001
        self_ip = ""
    at = time.time()
    audit_base: dict[str, Any] = {
        "at": time.strftime("%Y-%m-%dT%H:%M:%S%z", time.localtime(at)),
        "at_epoch": at,
        "verb": "wake",
        "who": who,
        "node_ip": node_ip,
        "name": full_name(name) if _is_valid_name(name) else str(name)[:64],
    }

    def _refuse(reason: str) -> None:
        if record_audit:
            try:
                _audit({**audit_base, "action": "refused", "ok": False, "reason": reason[:500]})
            except OSError:
                pass
        raise KoreOpsError(reason)

    try:
        full = wake_policy_gate(pol, node_ip, name, local_ip=self_ip)
    except KoreOpsError as exc:
        _refuse(str(exc))

    try:
        cwd_s = validate_wake_cwd(pol, cwd)
        resume_s = validate_wake_resume_id(resume_id)
    except ValueError as exc:
        _refuse(f"refused: {exc}")

    prov_s = str(provider or "").strip()
    if prov_s and (len(prov_s) > 64 or any(ord(c) < 0x20 or ord(c) == 0x7F for c in prov_s)):
        _refuse("refused: invalid provider")
    if prov_s:
        try:
            from kore.providers.drivers import create_default_registry  # noqa: PLC0415

            if create_default_registry().get(prov_s) is None and prov_s.lower() not in ("shell",):
                # Keep forward compatibility with custom profile ids but reject control/injection.
                if any(c in prov_s for c in "\x00\r\n;|&$`<>"):
                    _refuse("refused: invalid provider")
        except Exception:  # noqa: BLE001
            pass

    cmd_val: str | list[str] | None
    if command is None:
        cmd_val = None
    elif isinstance(command, str):
        if "\x00" in command or len(command) > 8192:
            _refuse("refused: command is too long or contains NUL")
        cmd_val = command
    elif isinstance(command, (list, tuple)):
        items: list[str] = []
        for part in command:
            s = "" if part is None else str(part)
            if not s:
                continue
            if "\x00" in s or len(s) > 8192:
                _refuse("refused: command contains NUL or is too long")
            items.append(s)
        cmd_val = items
    else:
        _refuse("refused: command must be a string or list of strings")

    env_opts: dict[str, str] = {}
    for _k, _v in (
        ("server_url", server_url),
        ("wb_token", wb_token),
        ("node_label", node_label),
        ("ssh_auth_sock", ssh_auth_sock),
        ("bin_dir", bin_dir),
    ):
        _s = str(_v or "").strip()
        if _s:
            env_opts[_k] = _s

    payload: dict[str, Any] = {"session": full, "name": full}
    if cmd_val is not None:
        payload["command"] = cmd_val
    if cwd_s:
        payload["cwd"] = cwd_s
    if prov_s:
        payload["provider"] = prov_s
    if resume_s:
        payload["resume_id"] = resume_s
    payload.update(env_opts)
    if record_audit:
        try:
            _audit({
                **audit_base,
                "action": "accepted",
                "cwd": cwd_s,
                "provider": prov_s,
                "resume_id": resume_s,
                "has_command": cmd_val is not None,
            })
        except OSError:
            pass

    res: dict[str, Any] = {"ok": False, "error": "wake did not run", "session": full}
    try:
        if node_ip == self_ip:
            from kore.backends.native_pty import NativePtyClient  # noqa: PLC0415
            cli = NativePtyClient(runtime_dir=_canonical_pty_runtime_dir(), auto_start=False)
            wake_fn = getattr(cli, "wake", None)
            if callable(wake_fn):
                kw: dict[str, Any] = {}
                if cmd_val is not None:
                    kw["command"] = cmd_val
                if cwd_s:
                    kw["cwd"] = cwd_s
                if prov_s:
                    kw["provider"] = prov_s
                if resume_s:
                    kw["resume_id"] = resume_s
                kw.update(env_opts)
                try:
                    res = wake_fn(full, **kw)
                except TypeError:
                    res = wake_fn(full)
                res = res if isinstance(res, dict) else {"ok": True, "session": full, "result": res}
            else:
                rpc_fn = getattr(cli, "_rpc", None)
                if callable(rpc_fn):
                    try:
                        res = rpc_fn({"op": "wake", **payload}, timeout=float(timeout))
                    except TypeError:
                        res = rpc_fn({"op": "wake", **payload})
                    res = res if isinstance(res, dict) else {"ok": True, "session": full, "result": res}
                else:
                    res = {"ok": False, "error": "NativePtyClient does not support wake", "session": full}
        else:
            res = _runtime_call(br, node_ip, "pty_wake", payload, timeout=int(max(1.0, float(timeout))))
            if not isinstance(res, dict):
                res = {"ok": False, "error": "invalid wake response", "session": full}
    except Exception as exc:  # noqa: BLE001
        res = {"ok": False, "error": f"{type(exc).__name__}: {exc}", "session": full}
    ok = bool(res.get("ok"))
    if ok:
        invalidate_roster_cache()
    if record_audit:
        try:
            _audit({
                **audit_base,
                "action": "finished",
                "ok": ok,
                "error": "" if ok else str(res.get("error") or "")[:500],
            })
        except OSError:
            pass
    return res if isinstance(res, dict) else {"ok": ok, "session": full, "result": res}


def _tap_http(br: Any, node_ip: str, sess: str, pol: dict[str, Any], window: int | None = None,
              pane: int | None = None, *, since_seq: int = 0) -> int:
    """HTTP backend: the node's kore-agent holds the `tmux -C` and streams the r/o/g/h/e
    protocol as chunked text; this just forwards each line to `_tap_say` verbatim (the
    agent emits the identical vocabulary). Teardown is the three-layer story from the
    plan: SIGTERM here -> `finally` closes the response (TCP FIN) -> the agent's next
    write BrokenPipes and it closes its pane; and if the agent goes silent, the socket
    read-timeout (3x heartbeat) ends us with an `e` rather than hanging."""
    import socket as _socket  # noqa: PLC0415

    try:
        url = br.resolve_agent_url(node_ip)
    except Exception as exc:  # noqa: BLE001 - unknown/stale node is a stated reason
        _tap_say("e", f"找不到 {node_ip} 的 kore-agent：{exc}")
        return 2
    query: dict[str, Any] = {"session": sess,
                             "hist": int(pol.get("tap_hist_lines", 400)),
                             "max_bytes": int(pol.get("tap_chunk_max_bytes", 262144))}
    if window is not None:
        query["window"] = int(window)
    if pane is not None:
        query["pane"] = int(pane)
    if since_seq and int(since_seq) > 0:
        query["since_seq"] = int(since_seq)
    read_timeout = max(6.0, float(pol.get("tap_pull_wait_s", 2.0)) * 3)
    tap_path = "/tap"
    if url.startswith("reverse://"):
        proxy_url = _resolve_reverse_proxy_url()
        if not proxy_url:
            _tap_say("e", f"reverse node {node_ip} 需要 KORE_REVERSE_PROXY_URL 才能 /tap")
            return 2
        url = proxy_url
        tap_path = f"/_internal/reverse-agent/{node_ip}/tap"
    try:
        resp = br._agent_stream(url, tap_path, query, timeout=read_timeout)
    except Exception as exc:  # noqa: BLE001
        _tap_say("e", f"连 {url}{tap_path} 没连上：{type(exc).__name__}: {exc}")
        return 2
    try:
        for raw in resp:
            line = raw.rstrip(b"\r\n")
            if not line:
                continue
            kind, _, payload = line.partition(b" ")
            k = kind.decode("ascii", "replace")
            p = payload.decode("utf-8", "replace")
            if k == "e":
                _tap_say("e", p)
                return 0
            if not _tap_say(k, p):  # the reader went away — stop, `finally` closes the TCP
                return 0
        _tap_say("e", "agent 的 /tap 流到头了（对面 detach 或 agent 退了）")
        return 0
    except _socket.timeout:
        _tap_say("e", f"agent 静默超时（{read_timeout:.0f}s 内没有任何帧，含心跳），tap 收了")
        return 0
    except (KeyboardInterrupt, _TapStop):
        _tap_say("e", "收到停手信号（Ctrl-C 或者板子撤了），tap 收了")
        return 0
    except Exception as exc:  # noqa: BLE001 - a mid-stream cut on teardown is normal
        _tap_say("e", f"tap 流断了：{type(exc).__name__}: {exc}")
        return 0
    finally:
        try:
            resp.close()  # TCP FIN -> the agent's next write BrokenPipes -> pane.close()
        except Exception:  # noqa: BLE001
            pass


def _tap_local(br: Any, node_ip: str, sess: str, pol: dict[str, Any], window: int | None = None,
               pane: int | None = None, *, since_seq: int = 0) -> int:
    """Self-node backend: run PaneTap (tmux) or NativePtyTap (native-pty) in THIS process,
    re-emitting via `_tap_say` verbatim as the HTTP relay does. No agent, no round trip."""
    wait = float(pol.get("tap_pull_wait_s", 2.0))
    use_pty = False
    if window is None and pane is None:
        # Fast stat check BEFORE importing any PTY/runtime module (avoids cold GPFS import storm on tmux!)
        env_rt = (os.environ.get("KORE_RUNTIME_DIR") or "").strip()
        if env_rt:
            base_rt = os.path.abspath(os.path.expanduser(env_rt))
        else:
            try:
                uid = os.getuid()
            except AttributeError:
                uid = 0
            base_rt = os.path.join(tempfile.gettempdir(), f"kore-{uid}")
        sock_candidates = (
            os.path.join(base_rt, "pty", "daemon.sock"),
            os.path.join(base_rt, "daemon.sock"),
        )
        if any(os.path.exists(p) for p in sock_candidates):
            try:
                pkg_parent = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
                if pkg_parent not in sys.path:
                    sys.path.insert(0, pkg_parent)
                from kore.backends.native_pty import NativePtyClient  # noqa: PLC0415
                ncli = NativePtyClient(runtime_dir=_canonical_pty_runtime_dir(), auto_start=False)
                use_pty = bool(ncli.info(sess))
            except Exception:  # noqa: BLE001
                use_pty = False
    tap_events: list[dict[str, Any]] = []
    tap_ev_lock = threading.Lock()

    def _on_tap_event(ev: dict[str, Any]) -> None:
        if isinstance(ev, dict) and ev.get("type") in (
            "session_dormant", "session_woken", "daemon_reloading"
        ):
            with tap_ev_lock:
                tap_events.append(dict(ev))

    def _emit_tap_events() -> bool:
        with tap_ev_lock:
            evs = list(tap_events)
            tap_events.clear()
        for ev in evs:
            try:
                raw_ev = json.dumps(ev, separators=(",", ":"))
            except (TypeError, ValueError):
                continue
            if not _tap_say("v", raw_ev):
                return False
        return True

    if use_pty:
        pkg_parent = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        if pkg_parent not in sys.path:
            sys.path.insert(0, pkg_parent)
        from kore.backends.native_pty import NativePtyTap  # noqa: PLC0415
        hist_lines = int(pol.get("tap_hist_lines", 400))
        max_bytes = int(pol.get("tap_chunk_max_bytes", 262144))
        tap_kw: dict[str, Any] = {"runtime_dir": _canonical_pty_runtime_dir()}
        try:
            sig_params = inspect.signature(NativePtyTap.__init__).parameters
            if "since_seq" in sig_params:
                tap_kw["since_seq"] = max(0, int(since_seq or 0))
            if "hist_lines" in sig_params:
                tap_kw["hist_lines"] = hist_lines
            if "max_bytes" in sig_params:
                tap_kw["max_bytes"] = max_bytes
            if "on_event" in sig_params:
                tap_kw["on_event"] = _on_tap_event
        except (TypeError, ValueError):
            pass
        tap = NativePtyTap(sess, **tap_kw)
    else:
        PaneTap = agent_mod().PaneTap
        tap = PaneTap(sess, int(pol.get("tap_hist_lines", 400)),
                      int(pol.get("tap_chunk_max_bytes", 262144)), window=window, pane=pane)
    try:
        res = tap.start()
        if not res.get("ok"):
            _tap_say("e", str(res.get("error") or "attach 失败，没说为什么"))
            return 2
        if res.get("seq_gap"):
            gap = res["seq_gap"] if isinstance(res["seq_gap"], dict) else {}
            _tap_say("q", f"{int(gap.get('base_seq') or 0)}:{int(gap.get('requested_seq') or since_seq)}")
        if not _tap_say("r", f"{res['cols']}x{res['rows']}"):
            return 0
        if res.get("paint") and not _tap_say(
                "o", base64.b64encode(res["paint"]).decode("ascii")):
            return 0
        if not _emit_tap_events():
            return 0
        while True:
            got = tap.pull(wait)
            if not _emit_tap_events():
                return 0
            if got.get("seq_gap"):
                gap = got["seq_gap"] if isinstance(got["seq_gap"], dict) else {}
                _tap_say("q", f"{int(gap.get('base_seq') or 0)}:{int(gap.get('requested_seq') or since_seq)}")
            if got.get("geom") and not _tap_say("g", got["geom"]):
                return 0
            data = got.get("bytes") or b""
            if got.get("dropped"):
                print(f"[tap] 丢了 {got['dropped']}B 积压（超过 tap_chunk_max_bytes），"
                      f"已整屏重画", file=sys.stderr, flush=True)
            if data:
                seq_val = got.get("seq")
                b64_data = base64.b64encode(data).decode("ascii")
                if seq_val is not None:
                    if not _tap_say("s", f"{int(seq_val)} {b64_data}"):
                        return 0
                else:
                    if not _tap_say("o", b64_data):
                        return 0
            elif not got.get("dead") and not _tap_say("h", f"{time.time():.3f}"):
                return 0
            if got.get("dead"):
                _tap_say("e", str(got["dead"]))
                return 0
    except (KeyboardInterrupt, _TapStop):
        _tap_say("e", "收到停手信号（Ctrl-C 或者板子撤了），tap 收了")
        return 0
    except Exception as exc:  # noqa: BLE001
        _tap_say("e", f"{type(exc).__name__}: {exc}")
        return 2
    finally:
        try:
            tap.close()  # kills the local `tmux -C attach -r`
        except Exception:  # noqa: BLE001
            pass


def tap_spawn(node_ip: str, name: str, *, window: int | None = None, pane: int | None = None,
              who: str = "unknown", since_seq: int = 0) -> subprocess.Popen:
    """Start a `tap` child for somebody else to read, and hand back the process.

    Here rather than in the caller so the board does not grow its own idea of how to
    launch a koreops child: same interpreter (`_probe_python()`) and same environment
    (`_child_env()`) as the read and write agents, chosen in one place.

    argv list, never a shell string — and `node_ip`/`name` are validated *inside* the
    child, so a bad one is a line on stdout rather than something that reached a shell.
    Refusals are not raised from here on purpose: the child prints `e <reason>` and exits
    2, which is also how a dead session and a lost agent connection report, so a relay has
    exactly one place to look.

    stderr is inherited, not piped: it carries the child's own notes (e.g. dropped-backlog)
    and an unread pipe would eventually block the child mid-stream.
    """
    cmd = [
        _probe_python(),
        os.path.abspath(__file__),
        "tap",
        f"--who={who or 'unknown'}",
    ]
    if window is not None:
        cmd.append(f"--window={int(window)}")
    if pane is not None:
        cmd.append(f"--pane={int(pane)}")
    if since_seq and int(since_seq) > 0:
        cmd.append(f"--since-seq={int(since_seq)}")
    cmd += ["--", str(node_ip), str(name)]
    return subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                            env=_child_env())


# --------------------------------------------------------------------------- CLI


def _cli_who() -> str:
    try:
        return f"cli:{getpass.getuser()}@{os.uname().nodename}"
    except Exception:  # noqa: BLE001
        return "cli:unknown"


def _dump(obj: Any) -> None:
    print(json.dumps(obj, ensure_ascii=False, indent=2))


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="koreops.py", description=__doc__.splitlines()[0])
    sub = p.add_subparsers(dest="cmd", required=True)

    sub.add_parser("policy", help="show the effective kore policy")

    # The write-gate's own answer, printable. An in-process predicate nobody can query is
    # a predicate nobody can test — this is the check made observable.
    sub.add_parser("alive", help="which nodes may be written to, and why (read-only)")

    pr = sub.add_parser("roster", help="list kore sessions")
    pr.add_argument("--cluster", action="store_true", help="sweep every live node")
    pr.add_argument("--force", action="store_true")

    def target(sp: argparse.ArgumentParser) -> argparse.ArgumentParser:
        sp.add_argument("node_ip")
        sp.add_argument("name")
        return sp

    def origin_flags(sp: argparse.ArgumentParser) -> argparse.ArgumentParser:
        """R6-DASHBOARD: let a caller stamp WHY this write happened (audit only).

        Write verbs only — a read leaves no edge to attribute. All three must be given
        together or the stamp is dropped with a reason in the audit; see _clean_origin.
        """
        sp.add_argument("--origin-run", default="", metavar="RUN_ID",
                        help="loop run_id this write belongs to (recorded, never checked)")
        sp.add_argument("--origin-round", default="", metavar="N",
                        help="loop round number (recorded, never checked)")
        sp.add_argument("--origin-task", default="", metavar="TASK_ID",
                        help="task id within the round (recorded, never checked)")
        return sp

    prd = target(sub.add_parser("read", help="capture the pane (read-only)"))
    prd.add_argument("--lines", type=int, default=120)
    prd.add_argument("--ansi", action="store_true",
                     help="keep the ANSI escape codes (capture-pane -e) + geometry/cursor")
    prd.add_argument("--screen", action="store_true",
                     help="with --ansi: the visible screen only, no scrollback")
    target(sub.add_parser("status", help="tmux/claude liveness (read-only)"))

    pst = origin_flags(target(sub.add_parser("start", help="start a kore session")))
    pst.add_argument("--cwd", required=True)
    pst.add_argument("--role", default="")

    psn = origin_flags(target(sub.add_parser("send", help="send one line of work")))
    psn.add_argument("--message", "-m", required=True)
    psn.add_argument("--no-wait", action="store_true")

    pk = origin_flags(target(sub.add_parser("keys", help="send one allowlisted key")))
    pk.add_argument("--key", required=True)

    # ROUND8: the terminal input path, by hand. `--hex 1b 5b 41` is Up; `--hex 03` is
    # Ctrl-C; `--hex 68 69 0d` types "hi" and Enter. No origin flags: this verb does not
    # go through submit() and has no job row for an origin stamp to hang off.
    pin = target(sub.add_parser("input", help="type hex codepoints into the pane"))
    pin.add_argument("--hex", required=True, metavar="'1b 5b 41'",
                     help="space-separated lowercase hex codepoints")
    # ROUND10：不要回执里那一屏。给「已经在用 `tap` 看同一个 pane」的调用方用 —— 省掉
    # settle + capture（真板子实测 140ms → ~20ms）。默认仍然带屏。
    pin.add_argument("--no-echo", dest="echo", action="store_false", default=True,
                     help="don't capture the resulting screen into the receipt")

    # The window-geometry path, by hand. Without `--auto` the browser borrows the window
    # (pinned at this size); `--auto` releases it back to tmux's own sizing. No origin
    # flags, same reason as `input`.
    prz = target(sub.add_parser("resize", help="resize the far tmux window"))
    prz.add_argument("--cols", type=int, required=True)
    prz.add_argument("--rows", type=int, required=True)
    prz.add_argument("--auto", action="store_true",
                     help="release: hand the window back to tmux (follow attached terminals)")

    origin_flags(target(sub.add_parser("stop", help="kill the tmux session")))

    # ROUND10: the byte stream, by hand. Not in READ_VERBS — `read`/`status` answer once
    # with a dict, and this one answers in lines until somebody stops reading. It prints
    # the `r`/`o`/`g`/`h`/`e` protocol on stdout and nothing else, which is what makes it
    # usable both as the server's child and as a diagnostic you can eyeball:
    #     python3 koreops.py tap 10.0.0.9 work | head -3
    ptp = target(sub.add_parser("tap", help="stream the pane's bytes (control mode, read-only)"))
    ptp.add_argument("--who", default="",
                     help="who is watching, for the ledger row (the board passes its user)")
    ptp.add_argument("--window", type=int, default=None,
                     help="tmux window index to stream (default: the session's active window)")
    ptp.add_argument("--pane", type=int, default=None,
                     help="tmux pane index within --window (default: that window's active pane)")
    ptp.add_argument("--since-seq", type=int, default=0,
                     help="resume monotonic sequence offset for native-pty streams")

    pj = sub.add_parser("jobs", help="recent write jobs (this process only)")
    pj.add_argument("--limit", type=int, default=30)
    pl = sub.add_parser("log", help="tail the audit log")
    pl.add_argument("--limit", type=int, default=20)

    # Internal: the one-shot child, kept as a hand-run diagnostic (it shares
    # `_read_dispatch()` with the resident read agent, so it cannot drift from it).
    # Not the serving path — the resident read agent is.
    pp = sub.add_parser("probe", help="internal: run one read in a throwaway child")
    pp.add_argument("--kind", required=True, choices=list(_PROBE_KINDS))
    pp.add_argument("--args", default="")

    # Internal: the resident halves of the isolation. Same reasoning as `probe` — the
    # mechanism is a documented verb, not a hidden env-var branch. Both read JSON
    # requests on stdin, answer sentinel-prefixed lines on stdout, and exit at EOF.
    sub.add_parser("write-agent", help="internal: resident write agent (stdin/stdout JSON)")
    sub.add_parser("read-agent", help="internal: resident read agent (stdin/stdout JSON)")

    args = p.parse_args(argv)
    try:
        if args.cmd == "probe":
            # No _dump() here: stdout carries exactly one sentinel line.
            return _probe_child(args.kind, json.loads(args.args) if args.args else {})
        if args.cmd == "write-agent":
            return _write_agent_child()
        if args.cmd == "read-agent":
            return _read_agent_child()
        if args.cmd == "policy":
            _dump({"ok": True, "allowlist": ALLOWLIST, "policy": policy()})
            return 0
        if args.cmd == "alive":
            _dump(node_liveness(force=True))
            return 0
        if args.cmd == "roster":
            _dump(roster("cluster" if args.cluster else "registry", force=args.force))
            return 0
        if args.cmd in READ_VERBS:
            kw = ({"lines": args.lines, "ansi": args.ansi, "screen": args.screen}
                  if args.cmd == "read" else {})
            res = read_verb(args.cmd, args.node_ip, args.name, who=_cli_who(), **kw)
            _dump(res)
            return 0 if res.get("ok") else 2
        if args.cmd == "tap":
            # No _dump(): stdout is the line protocol, and a JSON blob on it would be a
            # frame the reader cannot parse.
            return tap_stream(
                args.node_ip, args.name,
                window=args.window, pane=args.pane,
                who=args.who or _cli_who(),
                since_seq=int(args.since_seq or 0),
            )
        if args.cmd == "input":
            # Not run_sync(): submit() refuses this verb on purpose (one door per verb).
            res = input_keys(args.node_ip, args.name, hex_keys=args.hex,
                             echo=args.echo, who=_cli_who())
            _dump(res)
            return 0 if res.get("ok") else 2
        if args.cmd == "resize":
            # Same: submit() refuses `resize` too, for the same one-door-per-verb reason.
            res = resize_window(args.node_ip, args.name, cols=args.cols, rows=args.rows,
                                auto=args.auto, who=_cli_who())
            _dump(res)
            return 0 if res.get("ok") else 2
        if args.cmd == "jobs":
            _dump(jobs(args.limit))
            return 0
        if args.cmd == "log":
            for r in read_audit(args.limit):
                print(json.dumps(r, ensure_ascii=False))
            return 0

        kw: dict[str, Any] = {}
        if args.cmd == "start":
            kw = {"cwd": args.cwd, "role": args.role}
        elif args.cmd == "send":
            kw = {"message": args.message, "wait": not args.no_wait}
        elif args.cmd == "keys":
            kw = {"key": args.key}
        # Only pass `origin` through when the caller actually asked for one. Sending
        # {"run_id": "", ...} would make every un-stamped CLI write log an
        # `origin_invalid` reason, which is noise, and noise gets ignored.
        if any((args.origin_run, args.origin_round, args.origin_task)):
            kw["origin"] = {"run_id": args.origin_run, "round": args.origin_round,
                            "task_id": args.origin_task}
        res = run_sync(args.cmd, args.node_ip, args.name, who=_cli_who(), **kw)
        _dump(res)
        return 0 if res.get("ok") else 2
    except KoreOpsError as exc:
        print(json.dumps({"ok": False, "refused": str(exc)}, ensure_ascii=False, indent=2),
              file=sys.stderr)
        return 3
    except ValueError as exc:
        print(json.dumps({"ok": False, "error": str(exc)}, ensure_ascii=False, indent=2),
              file=sys.stderr)
        return 3
    except (_TapStop, KeyboardInterrupt):
        return 0


if __name__ == "__main__":
    sys.exit(main())
