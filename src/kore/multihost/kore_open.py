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
import hashlib
import http.client
import json
import os
import secrets
import shlex
import shutil
import sys
import threading
import time
from typing import Any, BinaryIO, Callable
from urllib.parse import parse_qsl, urlencode, urlsplit, urlunsplit

DEFAULT_OAUTH_TTL_S = 180.0
DEFAULT_TERMINAL_QUOTA_BYTES = 2 * 1024 * 1024 * 1024  # 2 GiB
MIN_FREE_DISK_BYTES = 2 * 1024 * 1024 * 1024           # 2 GiB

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
            else:
                t = threading.Timer(delay, mgr.close_tunnel, args=(rec.tunnel_id,))
                t.daemon = True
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


def open_url_remote(
    url: str,
    *,
    server_url: str = "",
    wb_token: str = "",
    node_ip: str = "",
    session: str = "",
    timeout: float = 10.0,
) -> dict[str, Any]:
    """Client-side `BROWSER=kore-open` call to server `POST /api/kore/open-url`."""
    srv = (server_url or os.environ.get("KORE_SERVER_URL") or "").strip().rstrip("/")
    tok = (wb_token or os.environ.get("KORE_WB_TOKEN") or "").strip()
    nip = (node_ip or os.environ.get("KORE_NODE_IP") or "").strip()
    sess = (session or os.environ.get("KORE_SESSION") or "").strip()
    if not srv:
        return {"ok": False, "error": "KORE_SERVER_URL is not set"}

    u = urlsplit(srv)
    scheme = (u.scheme or "http").lower()
    host = u.hostname or "127.0.0.1"
    port = u.port or (443 if scheme == "https" else 80)
    path = (u.path or "").rstrip("/") + "/api/kore/open-url"
    body = json.dumps({"node_ip": nip, "session": sess, "url": url}).encode("utf-8")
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


def main(argv: list[str] | None = None) -> int:
    args = list(sys.argv[1:] if argv is None else argv)
    if not args or args[0] in ("-h", "--help"):
        print("usage: kore-open <url>", file=sys.stderr)
        return 2
    url = args[0]
    res = open_url_remote(url)
    if not res.get("ok"):
        print(f"[kore-open] failed: {res.get('error', 'unknown error')}", file=sys.stderr)
        return 1
    print(json.dumps(res, ensure_ascii=False))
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
        self.hasher = hashlib.sha256()
        self.created_at = time.time()


class AtomicUploadManager:
    """Streaming atomic file upload manager with 2 GiB/terminal quota and <2 GiB free-disk refusal."""

    def __init__(
        self,
        *,
        terminal_quota_bytes: int = DEFAULT_TERMINAL_QUOTA_BYTES,
        min_free_disk_bytes: int = MIN_FREE_DISK_BYTES,
        free_disk_fn: Callable[[str], int] | None = None,
    ) -> None:
        self.terminal_quota_bytes = int(terminal_quota_bytes)
        self.min_free_disk_bytes = int(min_free_disk_bytes)
        self._free_disk_fn = free_disk_fn or (lambda p: int(shutil.disk_usage(p).free))
        self._lock = threading.Lock()
        self._session_usage: dict[str, int] = {}
        self._staged: dict[str, _StagedUpload] = {}

    def _check_disk_and_quota(self, dest_dir: str, session_key: str, incoming_bytes: int) -> None:
        free_bytes = int(self._free_disk_fn(dest_dir))
        if free_bytes < self.min_free_disk_bytes or (free_bytes - incoming_bytes) < self.min_free_disk_bytes:
            raise OSError(
                f"insufficient free disk space ({free_bytes} bytes free; minimum {self.min_free_disk_bytes} bytes required)"
            )
        with self._lock:
            used = self._session_usage.get(session_key, 0)
            if used + incoming_bytes > self.terminal_quota_bytes:
                raise ValueError(
                    f"per-terminal upload quota exceeded ({used + incoming_bytes} > {self.terminal_quota_bytes} bytes)"
                )

    def _account_bytes(self, session_key: str, nbytes: int) -> None:
        with self._lock:
            self._session_usage[session_key] = self._session_usage.get(session_key, 0) + nbytes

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
        clean_name = sanitize_filename(filename)
        abs_dir = os.path.realpath(os.path.expanduser(dest_dir or "."))
        if not os.path.isdir(abs_dir):
            raise FileNotFoundError(f"destination directory does not exist: {abs_dir}")

        if isinstance(stream, (bytes, bytearray, memoryview)):
            raw = bytes(stream)
            self._check_disk_and_quota(abs_dir, session_key, len(raw))
        else:
            self._check_disk_and_quota(abs_dir, session_key, int(expected_size or 0))
            raw = None

        tmp_name = f".kore-upload.{secrets.token_hex(8)}.tmp"
        tmp_path = os.path.join(abs_dir, tmp_name)
        final_path = os.path.join(abs_dir, clean_name)
        hasher = hashlib.sha256()
        total = 0

        try:
            fd = os.open(tmp_path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
            try:
                with os.fdopen(fd, "wb") as fh:
                    if raw is not None:
                        fh.write(raw)
                        hasher.update(raw)
                        total = len(raw)
                    else:
                        rem = expected_size
                        while True:
                            to_read = chunk_size if rem is None else min(chunk_size, rem)
                            if to_read <= 0:
                                break
                            buf = stream.read(to_read)  # type: ignore[union-attr]
                            if not buf:
                                break
                            self._check_disk_and_quota(abs_dir, session_key, total + len(buf))
                            fh.write(buf)
                            hasher.update(buf)
                            total += len(buf)
                            if rem is not None:
                                rem -= len(buf)
                    fh.flush()
            except Exception:
                raise

            if mode is not None:
                os.chmod(tmp_path, int(mode) & 0o777)
            else:
                os.chmod(tmp_path, 0o644)
            if mtime is not None:
                os.utime(tmp_path, (float(mtime), float(mtime)))
            os.replace(tmp_path, final_path)
            self._account_bytes(session_key, total)
        except Exception:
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
        chunk = data if data is not None else (base64.b64decode(data_b64.encode("ascii")) if data_b64 else b"")
        with self._lock:
            staged = self._staged.get(upload_id) if upload_id else None

        if staged is None:
            clean_name = sanitize_filename(filename)
            abs_dir = os.path.realpath(os.path.expanduser(dest_dir or "."))
            if not os.path.isdir(abs_dir):
                raise FileNotFoundError(f"destination directory does not exist: {abs_dir}")
            uid = upload_id or f"upl_{secrets.token_hex(8)}"
            tmp_path = os.path.join(abs_dir, f".kore-upload.{uid}.tmp")
            self._check_disk_and_quota(abs_dir, session_key, len(chunk))
            fd = os.open(tmp_path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
            os.close(fd)
            staged = _StagedUpload(uid, session_key, abs_dir, clean_name, tmp_path, mode, mtime)
            with self._lock:
                self._staged[uid] = staged
        else:
            self._check_disk_and_quota(staged.dest_dir, staged.session_key, staged.written + len(chunk))

        if chunk:
            with open(staged.tmp_path, "ab") as fh:
                fh.write(chunk)
            staged.written += len(chunk)
            staged.hasher.update(chunk)
        return {
            "ok": True,
            "upload_id": staged.upload_id,
            "filename": staged.filename,
            "written": staged.written,
        }

    def upload_commit(self, upload_id: str) -> dict[str, Any]:
        with self._lock:
            staged = self._staged.pop(upload_id, None)
        if staged is None:
            return {"ok": False, "error": f"unknown upload_id {upload_id!r}"}
        final_path = os.path.join(staged.dest_dir, staged.filename)
        try:
            self._check_disk_and_quota(staged.dest_dir, staged.session_key, staged.written)
            os.chmod(staged.tmp_path, (int(staged.mode) & 0o777) if staged.mode is not None else 0o644)
            if staged.mtime is not None:
                os.utime(staged.tmp_path, (float(staged.mtime), float(staged.mtime)))
            os.replace(staged.tmp_path, final_path)
            self._account_bytes(staged.session_key, staged.written)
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
            try:
                if os.path.exists(staged.tmp_path):
                    os.unlink(staged.tmp_path)
            except OSError:
                pass
            raise

    def upload_abort(self, upload_id: str) -> bool:
        with self._lock:
            staged = self._staged.pop(upload_id, None)
        if staged is None:
            return False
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
