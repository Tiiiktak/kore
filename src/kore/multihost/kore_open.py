"""`BROWSER=kore-open` OAuth auto-tunneling and streaming atomic file uploads.

Pure Python standard library only.

Implements:
- REX-30: `BROWSER=kore-open` remote URL handler detecting `http://localhost:<port>/...` /
  `127.0.0.1:<port>` OAuth callback URLs, auto-creating an ephemeral `-L` tunnel and
  auto-tearing it down after the callback completes or 180s TTL expires.
- REX-31: Streaming atomic file upload/staging helper (`AtomicUploadManager`) bypassing
  `sh -c` `MAX_ARG_STRLEN` (128 KiB), committing via `os.replace` with preserved mode/mtime,
  2 GiB per-terminal quota, <2 GiB free-disk refusal, and Unicode BiDi/ZWSP filename sanitizer.
"""
from __future__ import annotations

import base64
import fnmatch
import hashlib
import http.client
import json
import os
import re
import secrets
import shlex
import shutil
import sys
import threading
import time
from typing import Any, BinaryIO, Callable, Sequence
from urllib.parse import parse_qsl, unquote, urlencode, urlsplit, urlunsplit

DEFAULT_OAUTH_TTL_S = 180.0
DEFAULT_TERMINAL_QUOTA_BYTES = 2 * 1024 * 1024 * 1024  # 2 GiB
MIN_FREE_DISK_BYTES = 2 * 1024 * 1024 * 1024           # 2 GiB
DEFAULT_STAGED_UPLOAD_TTL_S = 3600.0                   # 1 hour
_UPLOAD_ID_RE = re.compile(r"^[A-Za-z0-9_-]{1,64}$")

# H-R1: Upload destination path & filename denylist (enforced locally AND on remote agents)
_DEFAULT_UPLOAD_CWD_ROOTS = ("/data", "/root", "/tmp", "/home")
_DENIED_DIR_SEGMENTS = frozenset({
    ".ssh",
    ".aws",
    ".kore",
    ".cc-bridge-dsh",
    ".gnupg",
    ".kube",
    ".docker",
})
_DENIED_SUBPATHS = (
    (".config", "systemd"),
)
_DENIED_SYSTEM_ROOTS = (
    "/etc",
    "/proc",
    "/sys",
    "/dev",
    "/boot",
    "/bin",
    "/sbin",
    "/usr/bin",
    "/usr/sbin",
    "/lib",
    "/lib64",
)
_DENIED_FILENAMES = frozenset({
    "authorized_keys",
    "authorized_keys2",
    ".token",
    "wb.token",
    "id_rsa",
    "id_ed25519",
    "id_ecdsa",
    "id_dsa",
    "known_hosts",
    ".netrc",
    ".git-credentials",
    ".pgpass",
    "dispatch-allowlist.json",
    "device-policy.json",
    "device-policy.jsonc",
})
_SECRET_FILE_RE = re.compile(
    r"^(authorized_keys2?|id_(rsa|dsa|ecdsa|ed25519).*|.*\.pem|.*\.key|"
    r"\.?[A-Za-z0-9_-]*\.token|\.netrc|\.git-credentials|\.pgpass|"
    r"known_hosts|dispatch-allowlist\.json|device-policy\.jsonc?)$",
    re.IGNORECASE,
)


def _path_under(path: str, base: str) -> bool:
    b = os.path.normpath(base).rstrip(os.sep) or os.sep
    p = os.path.normpath(path)
    if b == os.sep:
        return p.startswith(os.sep)
    return p == b or p.startswith(b + os.sep)


def _check_fs_deny_patterns(norm: str, parts: Sequence[str], deny_patterns: Sequence[str], label: str) -> None:
    for pat in deny_patterns:
        if any(ch in pat for ch in "*?["):
            if fnmatch.fnmatch(norm, pat) or any(fnmatch.fnmatch(p, pat) for p in parts):
                raise PermissionError(f"{label} denied by KORE_FS_DENY ({pat!r}): {norm}")
        else:
            denied_norm = os.path.normpath(pat)
            denied_real = os.path.realpath(pat)
            if _path_under(norm, denied_norm) or _path_under(norm, denied_real):
                raise PermissionError(f"{label} denied by KORE_FS_DENY: {norm}")


def _parse_fs_deny_patterns() -> list[str]:
    """Parse `KORE_FS_DENY` strictly fail-closed (every non-empty entry must be absolute)."""
    raw = os.environ.get("KORE_FS_DENY", "").strip()
    if not raw:
        return []
    out: list[str] = []
    for part in raw.split(os.pathsep):
        s = part.strip()
        if not s:
            continue
        if not os.path.isabs(s):
            raise PermissionError(f"upload denied (KORE_FS_DENY contains non-absolute path {s!r})")
        out.append(s)
    return out


def _resolve_upload_cwd_roots(cwd_roots: Sequence[str] | None = None) -> tuple[str, ...]:
    """Resolve allowed `cwd_roots` on the target host (env -> allowlist -> safe defaults)."""
    if cwd_roots is not None:
        out = tuple(str(r).strip() for r in cwd_roots if str(r).strip())
        for r in out:
            if not os.path.isabs(r):
                raise PermissionError(f"upload denied (cwd_roots contains non-absolute path {r!r})")
        return out

    for env_name in ("KORE_FS_ROOTS", "KORE_CWD_ROOTS"):
        raw_env = os.environ.get(env_name, "").strip()
        if raw_env:
            items: list[str] = []
            for part in raw_env.split(os.pathsep):
                s = part.strip()
                if not s:
                    continue
                if not os.path.isabs(s):
                    raise PermissionError(f"upload denied ({env_name} contains non-absolute path {s!r})")
                items.append(s)
            if items:
                return tuple(items)

    allowlist_path = os.environ.get("RSI_DISPATCH_ALLOWLIST", "").strip() or os.path.join(
        os.path.dirname(os.path.dirname(os.path.abspath(__file__))),
        "dispatch-allowlist.json",
    )
    if allowlist_path and os.path.isfile(allowlist_path):
        try:
            with open(allowlist_path, "r", encoding="utf-8") as fh:
                data = json.load(fh)
            kore_cfg = data.get("kore") if isinstance(data, dict) else None
            roots = kore_cfg.get("cwd_roots") if isinstance(kore_cfg, dict) else None
            if isinstance(roots, list) and roots:
                parsed = [str(r).strip() for r in roots if isinstance(r, str) and str(r).strip()]
                if parsed:
                    for r in parsed:
                        if not os.path.isabs(r):
                            raise PermissionError(
                                f"upload denied (allowlist cwd_roots contains non-absolute path {r!r})"
                            )
                    return tuple(parsed)
        except PermissionError:
            raise
        except (OSError, ValueError):
            pass

    return _DEFAULT_UPLOAD_CWD_ROOTS


def validate_upload_destination(
    dest_dir: str,
    filename: str = "",
    *,
    cwd_roots: Sequence[str] | None = None,
) -> str:
    """Enforce upload destination directory & filename denylist (fail-closed on secret/system dirs).

    Enforces `cwd_roots`, fail-closed `KORE_FS_DENY`, protected credential directories
    (including `.cc-bridge-dsh`), and `_SECRET_FILE_RE` on the target host.
    Returns the canonical resolved `dest_dir` path, or raises `PermissionError` if denied.
    """
    if "\x00" in str(dest_dir or "") or "\x00" in str(filename or ""):
        raise PermissionError("upload destination denied (null byte in path)")
    if ".." in str(dest_dir or "").replace("\\", "/").split("/"):
        raise PermissionError(f"upload destination denied (traversal '..'): {dest_dir!r}")

    # Validate KORE_FS_DENY & cwd_roots fail-closed before accepting any destination.
    deny_patterns = _parse_fs_deny_patterns()
    allowed_roots = _resolve_upload_cwd_roots(cwd_roots)

    raw_dir = os.path.abspath(os.path.expanduser(dest_dir or "."))
    abs_dir = os.path.realpath(raw_dir)
    for cand in (raw_dir, abs_dir):
        norm = os.path.normpath(cand)
        for root in _DENIED_SYSTEM_ROOTS:
            if _path_under(norm, root):
                raise PermissionError(f"upload destination denied (system path): {norm}")
        parts = [p for p in norm.split(os.sep) if p]
        lower_parts = [p.lower() for p in parts]
        for seg in lower_parts:
            if seg in _DENIED_DIR_SEGMENTS:
                raise PermissionError(f"upload destination denied (protected directory {seg!r}): {norm}")
        for sub in _DENIED_SUBPATHS:
            n_sub = len(sub)
            for i in range(len(lower_parts) - n_sub + 1):
                if tuple(lower_parts[i : i + n_sub]) == sub:
                    raise PermissionError(
                        f"upload destination denied (protected subpath {'/'.join(sub)!r}): {norm}"
                    )
        _check_fs_deny_patterns(norm, parts, deny_patterns, "upload destination")

    if allowed_roots and not any(
        _path_under(abs_dir, os.path.normpath(r)) or _path_under(abs_dir, os.path.realpath(r))
        for r in allowed_roots
    ):
        raise PermissionError(f"upload destination denied (outside cwd_roots): {abs_dir}")

    if filename:
        # Check both raw basename and sanitized filename (e.g. ".token"/".netrc" strip leading dots on sanitize)
        raw_base = str(filename).replace("\\", "/").rsplit("/", 1)[-1].strip()
        raw_low = raw_base.lower()
        clean_name = ""
        clean_low = ""
        try:
            clean_name = sanitize_filename(filename)
            clean_low = clean_name.lower()
        except ValueError:
            pass
        for fname_cand in (raw_low, clean_low):
            if fname_cand and (fname_cand in _DENIED_FILENAMES or _SECRET_FILE_RE.match(fname_cand)):
                raise PermissionError(f"upload filename denied (sensitive file): {filename!r}")
        if deny_patterns:
            seen_targets: set[str] = set()
            for nm in (raw_base, clean_name):
                if not nm:
                    continue
                for tgt_raw in (os.path.join(raw_dir, nm), os.path.join(abs_dir, nm), os.path.realpath(os.path.join(abs_dir, nm))):
                    tgt_norm = os.path.normpath(tgt_raw)
                    if tgt_norm in seen_targets:
                        continue
                    seen_targets.add(tgt_norm)
                    tgt_parts = [p for p in tgt_norm.split(os.sep) if p]
                    _check_fs_deny_patterns(tgt_norm, tgt_parts, deny_patterns, "upload filename")
        wb_tok = (os.environ.get("WB_TOKEN_FILE") or "").strip()
        if wb_tok and os.path.isabs(wb_tok):
            wb_paths = {os.path.normpath(wb_tok), os.path.realpath(wb_tok)}
            for nm in (raw_base, clean_name):
                if not nm:
                    continue
                tgt = os.path.join(abs_dir, nm)
                if os.path.normpath(tgt) in wb_paths or os.path.realpath(tgt) in wb_paths:
                    raise PermissionError(f"upload filename denied (overwriting WB_TOKEN_FILE): {filename!r}")
    return abs_dir

_LOCALHOST_NAMES = frozenset({"localhost", "127.0.0.1", "::1"})
_OAUTH_PARAM_PRIORITY = (
    "redirect_uri",
    "redirect_url",
    "callback",
    "callback_url",
    "return_to",
    "redirect",
    "next",
    "continue",
    "cb",
    "post_logout_redirect_uri",
)

# Dangerous Unicode codepoints to strip from uploaded filenames:
# - BiDi overrides/embeddings/isolates: U+202A..U+202E, U+2066..U+2069, U+200E, U+200F, U+061C
# - Zero-width / invisible formatting chars: U+200B..U+200D, U+FEFF, U+2060, U+00AD
_STRIP_CODEPOINTS = frozenset({
    0x00AD,
    0x061C,
    0x200B, 0x200C, 0x200D, 0x200E, 0x200F,
    0x202A, 0x202B, 0x202C, 0x202D, 0x202E,
    0x2060,
    0x2066, 0x2067, 0x2068, 0x2069,
    0xFEFF,
})


# ----------------------------------------------------------------- REX-30: kore-open & OAuth


def _parse_localhost_url(candidate: str) -> dict[str, Any] | None:
    raw = (candidate or "").strip()
    if not raw.startswith(("http://", "https://")):
        return None
    try:
        u = urlsplit(raw)
    except ValueError:
        return None
    host = (u.hostname or "").strip().lower()
    if host not in _LOCALHOST_NAMES:
        return None
    port = u.port
    if port is None or not (1 <= port <= 65535):
        return None
    return {
        "callback_url": raw,
        "scheme": u.scheme.lower(),
        "host": host,
        "port": int(port),
        "path": u.path or "/",
    }


def detect_oauth_localhost_callback(url: str) -> dict[str, Any] | None:
    """Detect a `localhost:<port>` / `127.0.0.1:<port>` OAuth callback inside *url*.

    Checks well-known OAuth redirect query parameters first, then any remaining query
    parameter, and finally *url* itself.
    """
    raw = (url or "").strip()
    if not raw:
        return None
    try:
        u = urlsplit(raw)
    except ValueError:
        return None

    q_items = parse_qsl(u.query, keep_blank_values=True)
    # 1. Priority OAuth redirect params
    by_name = {k.lower(): (k, v) for k, v in q_items}
    for pname in _OAUTH_PARAM_PRIORITY:
        if pname in by_name:
            orig_k, val = by_name[pname]
            parsed = _parse_localhost_url(val)
            if parsed is not None:
                parsed["param_name"] = orig_k
                return parsed

    # 2. Any other query param pointing to localhost:<port>
    for k, val in q_items:
        parsed = _parse_localhost_url(val)
        if parsed is not None:
            parsed["param_name"] = k
            return parsed

    # 3. Direct localhost:<port> URL itself
    direct = _parse_localhost_url(raw)
    if direct is not None:
        direct["param_name"] = ""
        return direct
    return None


def _rewrite_url_port(url: str, param_name: str, old_port: int, new_port: int) -> str:
    if old_port == new_port:
        return url
    u = urlsplit(url)
    if not param_name:
        host = u.hostname or "127.0.0.1"
        if ":" in host:
            host = f"[{host}]"
        netloc = f"{host}:{new_port}"
        return urlunsplit((u.scheme, netloc, u.path, u.query, u.fragment))
    q_items = parse_qsl(u.query, keep_blank_values=True)
    updated: list[tuple[str, str]] = []
    for k, v in q_items:
        if k == param_name:
            cu = urlsplit(v)
            chost = cu.hostname or "127.0.0.1"
            if ":" in chost:
                chost = f"[{chost}]"
            v = urlunsplit((cu.scheme, f"{chost}:{new_port}", cu.path, cu.query, cu.fragment))
        updated.append((k, v))
    return urlunsplit((u.scheme, u.netloc, u.path, urlencode(updated), u.fragment))


class OAuthTunnelCoordinator:
    """Auto-creates ephemeral `-L` tunnels for remote OAuth `localhost` callbacks and tears them down."""

    def __init__(
        self,
        tunnel_manager: Any = None,
        *,
        default_ttl_s: float = DEFAULT_OAUTH_TTL_S,
        teardown_delay_s: float = 0.25,
    ) -> None:
        self._tm = tunnel_manager
        self.default_ttl_s = float(default_ttl_s)
        self.teardown_delay_s = float(teardown_delay_s)
        self._timers_lock = threading.Lock()
        self._teardown_timers: dict[str, threading.Timer] = {}

    def close(self) -> None:
        """Cancel any tracked OAuth teardown timers."""
        with self._timers_lock:
            timers = list(self._teardown_timers.values())
            self._teardown_timers.clear()
        for t in timers:
            t.cancel()

    def _manager(self) -> Any:
        if self._tm is not None:
            return self._tm
        from kore.multihost.port_tunnel import get_port_tunnel_manager  # noqa: PLC0415
        return get_port_tunnel_manager()

    def handle_open_url(
        self,
        node_ip: str,
        session: str,
        url: str,
        *,
        ttl_s: float | None = None,
        prefer_same_port: bool = True,
        start_forwarder: bool = True,
        connector: Callable[[Any], Any] | None = None,
    ) -> dict[str, Any]:
        """Process a `kore-open` request; auto-tunnel if an OAuth localhost callback is detected."""
        clean_url = (url or "").strip()
        if not clean_url.startswith(("http://", "https://")):
            return {"ok": False, "error": "only http:// and https:// URLs are allowed"}

        cb = detect_oauth_localhost_callback(clean_url)
        if cb is None:
            return {
                "ok": True,
                "url": clean_url,
                "open_url": clean_url,
                "oauth_detected": False,
                "tunnel_id": "",
                "local_port": 0,
                "node_ip": node_ip,
                "session_key": f"{node_ip}/{session}" if node_ip and session else session,
            }

        mgr = self._manager()
        eff_ttl = float(ttl_s if ttl_s is not None else self.default_ttl_s)
        target_port = int(cb["port"])
        target_host = "127.0.0.1" if cb["host"] in ("localhost", "127.0.0.1") else cb["host"]

        teardown_scheduled = threading.Event()

        def _on_callback_done(rec: Any) -> None:
            if teardown_scheduled.is_set():
                return
            teardown_scheduled.set()
            delay = max(0.0, self.teardown_delay_s)
            if delay <= 0:
                mgr.close_tunnel(rec.tunnel_id)
                return
            if hasattr(mgr, "schedule_close"):
                mgr.schedule_close(rec.tunnel_id, delay)
                return

            def _do_close() -> None:
                with self._timers_lock:
                    self._teardown_timers.pop(rec.tunnel_id, None)
                mgr.close_tunnel(rec.tunnel_id)

            t = threading.Timer(delay, _do_close)
            t.daemon = True
            with self._timers_lock:
                prev = self._teardown_timers.pop(rec.tunnel_id, None)
                self._teardown_timers[rec.tunnel_id] = t
            if prev is not None:
                prev.cancel()
            t.start()

        rec = None
        if prefer_same_port:
            try:
                rec = mgr.create_tunnel(
                    node_ip,
                    direction="L",
                    bind_port=target_port,
                    target_host=target_host,
                    target_port=target_port,
                    ephemeral_oauth=True,
                    owner_session=session,
                    start_forwarder=start_forwarder,
                    ttl_s=eff_ttl,
                    connector=connector,
                    on_connection=_on_callback_done,
                )
            except OSError:
                rec = None
        if rec is None:
            rec = mgr.create_tunnel(
                node_ip,
                direction="L",
                bind_port=0,
                target_host=target_host,
                target_port=target_port,
                ephemeral_oauth=True,
                owner_session=session,
                start_forwarder=start_forwarder,
                ttl_s=eff_ttl,
                connector=connector,
                on_connection=_on_callback_done,
            )

        open_url = _rewrite_url_port(clean_url, str(cb.get("param_name") or ""), target_port, rec.bind_port)
        return {
            "ok": True,
            "url": clean_url,
            "open_url": open_url,
            "oauth_detected": True,
            "callback": cb,
            "tunnel_id": rec.tunnel_id,
            "local_port": rec.bind_port,
            "remote_port": target_port,
            "ttl_s": eff_ttl,
            "node_ip": node_ip,
            "session_key": f"{node_ip}/{session}" if node_ip and session else session,
        }


_SCHEME_RE = re.compile(r"^([A-Za-z][A-Za-z0-9+.-]*):")


def is_browser_open_disabled(env: dict[str, str] | None = None) -> bool:
    """Return True when `KORE_BROWSER=off` (or 0/false/no/disabled) opts out of browser open."""
    src = os.environ if env is None else env
    val = str(src.get("KORE_BROWSER") or "").strip().lower()
    return val in ("off", "0", "false", "no", "disabled")


def classify_open_target(target: str) -> dict[str, Any]:
    """Validate and classify a single `kore-open` target as a URL or local file."""
    raw = str(target or "").strip()
    if not raw:
        raise ValueError("empty open target")
    if "\x00" in raw or "\r" in raw or "\n" in raw:
        raise ValueError(f"invalid control character in open target: {raw!r}")
    low = raw.lower()
    if low.startswith(("http://", "https://")):
        u = urlsplit(raw)
        if not u.hostname:
            raise ValueError(f"invalid URL (missing host): {raw!r}")
        return {"kind": "url", "target": raw, "url": raw}
    if low.startswith("file://"):
        u = urlsplit(raw)
        fpath = unquote(u.path or "")
        if not fpath:
            raise ValueError(f"invalid file:// URL (missing path): {raw!r}")
        abs_path = os.path.abspath(os.path.expanduser(fpath))
        if not os.path.exists(abs_path):
            raise FileNotFoundError(f"local file not found: {abs_path!r}")
        return {
            "kind": "file",
            "target": raw,
            "path": abs_path,
            "is_dir": os.path.isdir(abs_path),
        }
    m_scheme = _SCHEME_RE.match(raw)
    if m_scheme and ("://" in raw or m_scheme.group(1).lower() in ("javascript", "data", "vbscript", "mailto")):
        raise ValueError(f"unsupported URL scheme: {m_scheme.group(1)!r}")

    abs_path = os.path.abspath(os.path.expanduser(raw))
    if not os.path.exists(abs_path):
        raise FileNotFoundError(f"local file not found: {raw!r}")
    return {
        "kind": "file",
        "target": raw,
        "path": abs_path,
        "is_dir": os.path.isdir(abs_path),
    }


def validate_open_targets(targets: Sequence[str]) -> list[dict[str, Any]]:
    """Atomically pre-validate all targets before opening any of them."""
    if not targets:
        raise ValueError("at least one URL or file path is required")
    validated: list[dict[str, Any]] = []
    errors: list[str] = []
    for raw in targets:
        try:
            validated.append(classify_open_target(raw))
        except (ValueError, FileNotFoundError) as exc:
            errors.append(str(exc))
    if errors:
        raise ValueError("; ".join(errors))
    return validated


def _post_open_payload(
    payload: dict[str, Any],
    *,
    server_url: str = "",
    wb_token: str = "",
    timeout: float = 10.0,
) -> dict[str, Any]:
    srv = (
        server_url
        or os.environ.get("KORE_SERVER_URL")
        or os.environ.get("KORE_SERVER")
        or ""
    ).strip().rstrip("/")
    tok = (wb_token or os.environ.get("KORE_WB_TOKEN") or "").strip()
    if not srv:
        return {"ok": False, "error": "KORE_SERVER_URL is not set"}

    u = urlsplit(srv)
    scheme = (u.scheme or "http").lower()
    host = u.hostname or "127.0.0.1"
    port = u.port or (443 if scheme == "https" else 80)
    path = (u.path or "").rstrip("/") + "/api/kore/open-url"
    body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
    headers = {"Content-Type": "application/json", "Content-Length": str(len(body))}
    if tok:
        headers["Authorization"] = f"Bearer {tok}"

    conn: http.client.HTTPConnection
    if scheme == "https":
        conn = http.client.HTTPSConnection(host, port, timeout=timeout)
    else:
        conn = http.client.HTTPConnection(host, port, timeout=timeout)
    try:
        conn.request("POST", path, body=body, headers=headers)
        resp = conn.getresponse()
        raw = resp.read()
        data = json.loads(raw.decode("utf-8") or "{}")
        if resp.status >= 400:
            return {"ok": False, "status": resp.status, **(data if isinstance(data, dict) else {})}
        return data if isinstance(data, dict) else {"ok": True}
    finally:
        conn.close()


def open_url_remote(
    url: str,
    *,
    server_url: str = "",
    wb_token: str = "",
    node_ip: str = "",
    session: str = "",
    client_id: str = "",
    timeout: float = 10.0,
) -> dict[str, Any]:
    """Client-side `BROWSER=kore-open` call to server `POST /api/kore/open-url`."""
    if is_browser_open_disabled():
        return {"ok": False, "disabled": True, "error": "browser open disabled (KORE_BROWSER=off)"}
    nip = (node_ip or os.environ.get("KORE_NODE_IP") or os.environ.get("KORE_NODE") or "").strip()
    sess = (session or os.environ.get("KORE_SESSION") or "").strip()
    payload: dict[str, Any] = {"node_ip": nip, "session": sess, "url": url}
    if client_id:
        payload["client_id"] = str(client_id).strip()
    return _post_open_payload(payload, server_url=server_url, wb_token=wb_token, timeout=timeout)


def open_file_remote(
    path: str,
    *,
    server_url: str = "",
    wb_token: str = "",
    node_ip: str = "",
    session: str = "",
    client_id: str = "",
    timeout: float = 10.0,
) -> dict[str, Any]:
    """Open a validated local file path via server `POST /api/kore/open-url` (`kind='file'`)."""
    if is_browser_open_disabled():
        return {"ok": False, "disabled": True, "error": "browser open disabled (KORE_BROWSER=off)"}
    info = classify_open_target(path)
    if info["kind"] != "file":
        return open_url_remote(
            info["url"],
            server_url=server_url,
            wb_token=wb_token,
            node_ip=node_ip,
            session=session,
            client_id=client_id,
            timeout=timeout,
        )
    nip = (node_ip or os.environ.get("KORE_NODE_IP") or os.environ.get("KORE_NODE") or "").strip()
    sess = (session or os.environ.get("KORE_SESSION") or "").strip()
    payload: dict[str, Any] = {
        "kind": "file",
        "node_ip": nip,
        "session": sess,
        "path": info["path"],
        "is_dir": bool(info.get("is_dir", False)),
    }
    if client_id:
        payload["client_id"] = str(client_id).strip()
    return _post_open_payload(payload, server_url=server_url, wb_token=wb_token, timeout=timeout)


def open_targets(
    targets: Sequence[str],
    *,
    server_url: str = "",
    wb_token: str = "",
    node_ip: str = "",
    session: str = "",
    client_id: str = "",
    timeout: float = 10.0,
) -> dict[str, Any]:
    """Atomically pre-validate all URL/file targets, then open each one."""
    if is_browser_open_disabled():
        return {"ok": False, "disabled": True, "error": "browser open disabled (KORE_BROWSER=off)"}
    try:
        validated = validate_open_targets(targets)
    except ValueError as exc:
        return {"ok": False, "validation_error": True, "error": str(exc)}

    results: list[dict[str, Any]] = []
    all_ok = True
    for item in validated:
        if item["kind"] == "url":
            res = open_url_remote(
                item["url"],
                server_url=server_url,
                wb_token=wb_token,
                node_ip=node_ip,
                session=session,
                client_id=client_id,
                timeout=timeout,
            )
        else:
            res = open_file_remote(
                item["path"],
                server_url=server_url,
                wb_token=wb_token,
                node_ip=node_ip,
                session=session,
                client_id=client_id,
                timeout=timeout,
            )
        if not res.get("ok"):
            all_ok = False
        results.append({"target": item["target"], "kind": item["kind"], **res})
    return {"ok": all_ok, "count": len(results), "results": results}


def main(argv: list[str] | None = None) -> int:
    args = list(sys.argv[1:] if argv is None else argv)
    if not args or args[0] in ("-h", "--help"):
        print("usage: kore-open [-C CLIENT] <url|file> [<url|file> ...]", file=sys.stderr)
        return 2
    client_id = ""
    targets: list[str] = []
    i = 0
    while i < len(args):
        tok = args[i]
        if tok in ("-C", "--client"):
            if i + 1 >= len(args):
                print("[kore-open] missing value for --client", file=sys.stderr)
                return 2
            client_id = args[i + 1]
            i += 2
        elif tok.startswith("--client="):
            client_id = tok.split("=", 1)[1]
            i += 1
        elif tok == "--":
            targets.extend(args[i + 1 :])
            break
        elif tok.startswith("-"):
            print(f"[kore-open] unknown option: {tok}", file=sys.stderr)
            return 2
        else:
            targets.append(tok)
            i += 1

    if not targets:
        print("usage: kore-open [-C CLIENT] <url|file> [<url|file> ...]", file=sys.stderr)
        return 2
    if is_browser_open_disabled():
        print("[kore-open] disabled: KORE_BROWSER=off", file=sys.stderr)
        return 1
    try:
        validate_open_targets(targets)
    except ValueError as exc:
        print(f"[kore-open] validation failed (nothing opened): {exc}", file=sys.stderr)
        return 2

    if len(targets) == 1:
        item = classify_open_target(targets[0])
        res = (
            open_url_remote(item["url"], client_id=client_id)
            if item["kind"] == "url"
            else open_file_remote(item["path"], client_id=client_id)
        )
        if not res.get("ok"):
            print(f"[kore-open] failed: {res.get('error', 'unknown error')}", file=sys.stderr)
            return 1
        print(json.dumps(res, ensure_ascii=False))
        return 0

    res_multi = open_targets(targets, client_id=client_id)
    if not res_multi.get("ok"):
        print(f"[kore-open] failed: {res_multi.get('error', 'one or more targets failed')}", file=sys.stderr)
        print(json.dumps(res_multi, ensure_ascii=False))
        return 1
    print(json.dumps(res_multi, ensure_ascii=False))
    return 0


# ----------------------------------------------------------------- REX-31: Atomic Upload


def sanitize_filename(filename: str) -> str:
    """Sanitize an uploaded filename against path traversal, C0/C1 controls, and BiDi/ZWSP spoofing."""
    raw = str(filename or "")
    # Take basename across both POSIX and Windows separators
    raw = raw.replace("\\", "/")
    raw = raw.rsplit("/", 1)[-1]

    cleaned_chars: list[str] = []
    for ch in raw:
        cp = ord(ch)
        if cp < 0x20 or (0x7F <= cp <= 0x9F):
            continue
        if cp in _STRIP_CODEPOINTS:
            continue
        cleaned_chars.append(ch)
    clean = "".join(cleaned_chars).strip()
    # Collapse or reject traversal names
    while clean.startswith("."):
        clean = clean[1:].lstrip()
    clean = clean.replace("..", ".")
    # Enforce 255-byte filesystem filename cap (UTF-8 safe truncation)
    if len(clean.encode("utf-8")) > 255:
        root, ext = os.path.splitext(clean)
        ext_b = ext.encode("utf-8")[:32]
        max_root = 255 - len(ext_b)
        root_b = root.encode("utf-8")[:max_root]
        clean = root_b.decode("utf-8", errors="ignore") + ext_b.decode("utf-8", errors="ignore")
    if not clean or clean in (".", ".."):
        raise ValueError(f"invalid filename after sanitization: {filename!r}")
    return clean


def _validate_upload_id(upload_id: str) -> str:
    uid = str(upload_id or "").strip()
    if not _UPLOAD_ID_RE.match(uid):
        raise ValueError(f"invalid upload_id (must match ^[A-Za-z0-9_-]{{1,64}}$): {upload_id!r}")
    return uid


class _StagedUpload:
    def __init__(
        self,
        upload_id: str,
        session_key: str,
        dest_dir: str,
        filename: str,
        tmp_path: str,
        mode: int | None,
        mtime: float | None,
    ) -> None:
        self.upload_id = upload_id
        self.session_key = session_key
        self.dest_dir = dest_dir
        self.filename = filename
        self.tmp_path = tmp_path
        self.mode = mode
        self.mtime = mtime
        self.written = 0
        self.reserved = 0
        self.hasher = hashlib.sha256()
        self.created_at = time.time()
        self.updated_at = self.created_at
        self.closed = False
        self.lock = threading.Lock()


class AtomicUploadManager:
    """Streaming atomic file upload manager with 2 GiB/terminal quota and <2 GiB free-disk refusal."""

    def __init__(
        self,
        *,
        terminal_quota_bytes: int = DEFAULT_TERMINAL_QUOTA_BYTES,
        min_free_disk_bytes: int = MIN_FREE_DISK_BYTES,
        free_disk_fn: Callable[[str], int] | None = None,
        staged_ttl_s: float = DEFAULT_STAGED_UPLOAD_TTL_S,
    ) -> None:
        self.terminal_quota_bytes = int(terminal_quota_bytes)
        self.min_free_disk_bytes = int(min_free_disk_bytes)
        self.staged_ttl_s = max(0.0, float(staged_ttl_s))
        self._free_disk_fn = free_disk_fn or (lambda p: int(shutil.disk_usage(p).free))
        self._lock = threading.RLock()
        self._session_usage: dict[str, int] = {}
        self._reserved_usage: dict[str, int] = {}
        self._staged: dict[str, _StagedUpload] = {}

    def _check_disk(self, dest_dir: str, incoming_bytes: int) -> None:
        free_bytes = int(self._free_disk_fn(dest_dir))
        if free_bytes < self.min_free_disk_bytes or (free_bytes - incoming_bytes) < self.min_free_disk_bytes:
            raise OSError(
                f"insufficient free disk space ({free_bytes} bytes free; minimum {self.min_free_disk_bytes} bytes required)"
            )

    def _reserve_quota(self, dest_dir: str, session_key: str, delta_bytes: int) -> None:
        delta = max(0, int(delta_bytes))
        self._check_disk(dest_dir, delta)
        with self._lock:
            used = self._session_usage.get(session_key, 0) + self._reserved_usage.get(session_key, 0)
            if used + delta > self.terminal_quota_bytes:
                raise ValueError(
                    f"per-terminal upload quota exceeded ({used + delta} > {self.terminal_quota_bytes} bytes)"
                )
            if delta > 0:
                self._reserved_usage[session_key] = self._reserved_usage.get(session_key, 0) + delta

    def _commit_reserved(self, session_key: str, nbytes: int) -> None:
        n = max(0, int(nbytes))
        with self._lock:
            rem = self._reserved_usage.get(session_key, 0) - n
            if rem > 0:
                self._reserved_usage[session_key] = rem
            else:
                self._reserved_usage.pop(session_key, None)
            self._session_usage[session_key] = self._session_usage.get(session_key, 0) + n

    def _release_reserved(self, session_key: str, nbytes: int) -> None:
        n = max(0, int(nbytes))
        if n <= 0:
            return
        with self._lock:
            rem = self._reserved_usage.get(session_key, 0) - n
            if rem > 0:
                self._reserved_usage[session_key] = rem
            else:
                self._reserved_usage.pop(session_key, None)

    def reap_expired_staged(self, *, now: float | None = None) -> int:
        """Remove abandoned staged uploads past `staged_ttl_s`, unlink temp files, and release quota."""
        if self.staged_ttl_s <= 0:
            return 0
        ts = time.time() if now is None else float(now)
        expired: list[_StagedUpload] = []
        with self._lock:
            for uid, st in list(self._staged.items()):
                if ts - st.updated_at >= self.staged_ttl_s:
                    expired.append(self._staged.pop(uid))
        for st in expired:
            with st.lock:
                st.closed = True
                res_n = st.reserved
                st.reserved = 0
                tmp_path = st.tmp_path
            self._release_reserved(st.session_key, res_n)
            try:
                if os.path.exists(tmp_path):
                    os.unlink(tmp_path)
            except OSError:
                pass
        return len(expired)

    def session_usage(self, session_key: str) -> int:
        with self._lock:
            return self._session_usage.get(session_key, 0)

    def save_stream(
        self,
        dest_dir: str,
        filename: str,
        stream: BinaryIO | bytes,
        *,
        session_key: str = "default",
        expected_size: int | None = None,
        mode: int | None = None,
        mtime: float | None = None,
        chunk_size: int = 65536,
    ) -> dict[str, Any]:
        """Stream a file to a hidden temp file and atomically commit via `os.replace`."""
        self.reap_expired_staged()
        abs_dir = validate_upload_destination(dest_dir, filename)
        clean_name = sanitize_filename(filename)
        if not os.path.isdir(abs_dir):
            raise FileNotFoundError(f"destination directory does not exist: {abs_dir}")

        if expected_size is not None and int(expected_size) < 0:
            raise ValueError(f"invalid expected_size: {expected_size}")
        reserved = 0
        if isinstance(stream, (bytes, bytearray, memoryview)):
            raw: bytes | None = bytes(stream)
            self._reserve_quota(abs_dir, session_key, len(raw))
            reserved = len(raw)
        else:
            self._reserve_quota(abs_dir, session_key, int(expected_size or 0))
            reserved = max(0, int(expected_size or 0))
            raw = None

        tmp_name = f".kore-upload.{secrets.token_hex(8)}.tmp"
        tmp_path = os.path.join(abs_dir, tmp_name)
        final_path = os.path.join(abs_dir, clean_name)
        hasher = hashlib.sha256()
        total = 0
        open_flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0)

        try:
            fd = os.open(tmp_path, open_flags, 0o600)
            with os.fdopen(fd, "wb") as fh:
                if raw is not None:
                    fh.write(raw)
                    hasher.update(raw)
                    total = len(raw)
                else:
                    rem = int(expected_size) if expected_size is not None else None
                    while True:
                        to_read = chunk_size if rem is None else min(chunk_size, rem)
                        if to_read <= 0:
                            break
                        buf = stream.read(to_read)  # type: ignore[union-attr]
                        if not buf:
                            break
                        need_extra = (total + len(buf)) - reserved
                        if need_extra > 0:
                            self._reserve_quota(abs_dir, session_key, need_extra)
                            reserved += need_extra
                        else:
                            self._check_disk(abs_dir, len(buf))
                        fh.write(buf)
                        hasher.update(buf)
                        total += len(buf)
                        if rem is not None:
                            rem -= len(buf)
                fh.flush()

            if expected_size is not None and total != int(expected_size):
                raise OSError(f"truncated upload stream: expected {int(expected_size)} bytes, got {total}")

            if mode is not None:
                os.chmod(tmp_path, int(mode) & 0o777)
            else:
                os.chmod(tmp_path, 0o644)
            if mtime is not None:
                os.utime(tmp_path, (float(mtime), float(mtime)))
            os.replace(tmp_path, final_path)
            if reserved > total:
                self._release_reserved(session_key, reserved - total)
                reserved = total
            self._commit_reserved(session_key, total)
            reserved = 0
        except Exception:
            self._release_reserved(session_key, reserved)
            try:
                if os.path.exists(tmp_path):
                    os.unlink(tmp_path)
            except OSError:
                pass
            raise

        return {
            "ok": True,
            "filename": clean_name,
            "remote_path": final_path,
            "escaped_path": shlex.quote(final_path),
            "bytes": total,
            "sha256": hasher.hexdigest(),
        }

    # ---- Chunked staging ops (for /runtime upload_chunk + upload_commit) ----------------

    def upload_chunk(
        self,
        *,
        upload_id: str = "",
        dest_dir: str = "",
        filename: str = "",
        data: bytes | None = None,
        data_b64: str = "",
        session_key: str = "default",
        mode: int | None = None,
        mtime: float | None = None,
    ) -> dict[str, Any]:
        self.reap_expired_staged()
        chunk = data if data is not None else (base64.b64decode(data_b64.encode("ascii")) if data_b64 else b"")
        uid_clean = _validate_upload_id(upload_id) if upload_id else ""
        with self._lock:
            staged = self._staged.get(uid_clean) if uid_clean else None

        if staged is None:
            abs_dir = validate_upload_destination(dest_dir, filename)
            clean_name = sanitize_filename(filename)
            if not os.path.isdir(abs_dir):
                raise FileNotFoundError(f"destination directory does not exist: {abs_dir}")
            uid = uid_clean or f"upl_{secrets.token_hex(8)}"
            tmp_path = os.path.join(abs_dir, f".kore-upload.{uid}.tmp")
            self._reserve_quota(abs_dir, session_key, len(chunk))
            open_flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0)
            try:
                fd = os.open(tmp_path, open_flags, 0o600)
                with os.fdopen(fd, "wb") as fh:
                    if chunk:
                        fh.write(chunk)
                        fh.flush()
            except Exception:
                self._release_reserved(session_key, len(chunk))
                try:
                    if os.path.exists(tmp_path):
                        os.unlink(tmp_path)
                except OSError:
                    pass
                raise
            staged = _StagedUpload(uid, session_key, abs_dir, clean_name, tmp_path, mode, mtime)
            staged.written = len(chunk)
            staged.reserved = len(chunk)
            if chunk:
                staged.hasher.update(chunk)
            dup = False
            with self._lock:
                if uid in self._staged:
                    dup = True
                else:
                    self._staged[uid] = staged
            if dup:
                self._release_reserved(session_key, len(chunk))
                try:
                    os.unlink(tmp_path)
                except OSError:
                    pass
                raise ValueError(f"duplicate upload_id: {uid!r}")
            return {
                "ok": True,
                "upload_id": staged.upload_id,
                "filename": staged.filename,
                "written": staged.written,
            }

        with staged.lock:
            if staged.closed:
                raise FileNotFoundError(f"staged upload expired or closed: {staged.upload_id!r}")
            if chunk:
                self._reserve_quota(staged.dest_dir, staged.session_key, len(chunk))
                append_flags = os.O_WRONLY | os.O_APPEND | getattr(os, "O_NOFOLLOW", 0)
                try:
                    fd = os.open(staged.tmp_path, append_flags)
                    with os.fdopen(fd, "ab") as fh:
                        fh.write(chunk)
                        fh.flush()
                except Exception:
                    self._release_reserved(staged.session_key, len(chunk))
                    raise
                staged.written += len(chunk)
                staged.reserved += len(chunk)
                staged.hasher.update(chunk)
            staged.updated_at = time.time()
            return {
                "ok": True,
                "upload_id": staged.upload_id,
                "filename": staged.filename,
                "written": staged.written,
            }

    def upload_commit(self, upload_id: str) -> dict[str, Any]:
        self.reap_expired_staged()
        uid = _validate_upload_id(upload_id)
        with self._lock:
            staged = self._staged.pop(uid, None)
        if staged is None:
            return {"ok": False, "error": f"unknown upload_id {upload_id!r}"}
        with staged.lock:
            staged.closed = True
            final_path = os.path.join(staged.dest_dir, staged.filename)
            try:
                self._check_disk(staged.dest_dir, 0)
                os.chmod(staged.tmp_path, (int(staged.mode) & 0o777) if staged.mode is not None else 0o644)
                if staged.mtime is not None:
                    os.utime(staged.tmp_path, (float(staged.mtime), float(staged.mtime)))
                os.replace(staged.tmp_path, final_path)
                self._commit_reserved(staged.session_key, staged.reserved)
                staged.reserved = 0
                return {
                    "ok": True,
                    "upload_id": staged.upload_id,
                    "filename": staged.filename,
                    "remote_path": final_path,
                    "escaped_path": shlex.quote(final_path),
                    "bytes": staged.written,
                    "sha256": staged.hasher.hexdigest(),
                }
            except Exception:
                self._release_reserved(staged.session_key, staged.reserved)
                staged.reserved = 0
                try:
                    if os.path.exists(staged.tmp_path):
                        os.unlink(staged.tmp_path)
                except OSError:
                    pass
                raise

    def upload_abort(self, upload_id: str) -> bool:
        self.reap_expired_staged()
        uid = _validate_upload_id(upload_id)
        with self._lock:
            staged = self._staged.pop(uid, None)
        if staged is None:
            return False
        with staged.lock:
            self._release_reserved(staged.session_key, staged.reserved)
            staged.reserved = 0
            try:
                if os.path.exists(staged.tmp_path):
                    os.unlink(staged.tmp_path)
            except OSError:
                pass
        return True


_DEFAULT_UPLOAD_LOCK = threading.Lock()
_DEFAULT_UPLOAD_MGR: AtomicUploadManager | None = None


def get_upload_manager() -> AtomicUploadManager:
    global _DEFAULT_UPLOAD_MGR
    if _DEFAULT_UPLOAD_MGR is None:
        with _DEFAULT_UPLOAD_LOCK:
            if _DEFAULT_UPLOAD_MGR is None:
                _DEFAULT_UPLOAD_MGR = AtomicUploadManager()
    return _DEFAULT_UPLOAD_MGR


if __name__ == "__main__":
    sys.exit(main())
