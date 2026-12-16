"""Machine-ID sharded state directory helper for NFS/GPFS safety (REX-10).

100% Python stdlib only. When a durable state root (such as ``~/.kore``) sits on
a shared network filesystem (NFS, GPFS, Lustre, CIFS/SMB, Ceph, Gluster, etc.),
per-machine state (snapshots, runtime metadata) is sharded automatically into
``<base_dir>/machines/<machine_id>`` (mode 0700) while shared user config files
remain at ``<base_dir>/config.json``.
"""

from __future__ import annotations

import hashlib
import os
import platform
import re
import socket
import subprocess
import sys
import uuid

_SAFE_ID_RE = re.compile(r"[^a-z0-9_-]+")

_SHARED_FSTYPES: frozenset[str] = frozenset(
    {
        "nfs",
        "nfs4",
        "gpfs",
        "lustre",
        "cifs",
        "smb",
        "smb3",
        "smbfs",
        "ceph",
        "glusterfs",
        "fuse.sshfs",
        "fuse.gcsfuse",
        "fuse.s3fs",
        "afs",
        "9p",
        "beegfs",
        "panfs",
        "ocfs2",
        "gfs2",
        "weka",
        "wekafs",
    }
)

_SHARED_PREFIXES: tuple[str, ...] = ("nfs", "gpfs", "lustre", "cifs", "smb", "ceph")


def _normalize_id(raw: str) -> str:
    cleaned = raw.strip().lower().replace("-", "")
    cleaned = _SAFE_ID_RE.sub("", cleaned)
    return cleaned[:64]


def _read_first_line(path: str) -> str:
    try:
        with open(path, "r", encoding="utf-8") as fh:
            return fh.readline().strip()
    except OSError:
        return ""


def get_machine_id() -> str:
    """Resolve a stable, filesystem-safe machine ID across Linux, macOS, and FreeBSD."""
    env_override = os.environ.get("KORE_MACHINE_ID", "").strip()
    if env_override:
        norm = _normalize_id(env_override)
        if norm:
            return norm

    # 1. Linux standard machine-id locations
    for candidate in ("/etc/machine-id", "/var/lib/dbus/machine-id", "/sys/class/dmi/id/product_uuid"):
        val = _normalize_id(_read_first_line(candidate))
        if val:
            return val

    # 2. FreeBSD kern.hostuuid
    if sys.platform.startswith("freebsd"):
        try:
            out = subprocess.check_output(
                ["sysctl", "-n", "kern.hostuuid"], stderr=subprocess.DEVNULL, text=True, timeout=2.0
            )
            val = _normalize_id(out)
            if val:
                return val
        except Exception:  # noqa: BLE001
            pass

    # 3. macOS IOPlatformUUID
    if sys.platform == "darwin":
        try:
            out = subprocess.check_output(
                ["ioreg", "-rd1", "-c", "IOPlatformExpertDevice"],
                stderr=subprocess.DEVNULL,
                text=True,
                timeout=2.0,
            )
            m = re.search(r'"IOPlatformUUID"\s*=\s*"([^"]+)"', out)
            if m:
                val = _normalize_id(m.group(1))
                if val:
                    return val
        except Exception:  # noqa: BLE001
            pass

    # 4. Stable deterministic fallback (hostname + node + MAC address hash)
    seed = f"{socket.gethostname()}:{platform.node()}:{uuid.getnode()}".encode("utf-8")
    return hashlib.sha256(seed).hexdigest()[:32]


def _unescape_mount_field(raw: str) -> str:
    # /proc/mounts encodes spaces/tabs/newlines/backslashes as octal escapes (\040 etc.)
    return re.sub(r"\\([0-7]{3})", lambda m: chr(int(m.group(1), 8)), raw)


def is_shared_filesystem(path: str, *, mounts_path: str = "/proc/mounts") -> bool:
    """Return True if *path* resides on a shared/network filesystem (NFS/GPFS/Lustre/CIFS/etc.)."""
    expanded = os.path.abspath(os.path.expanduser(path))
    target = os.path.realpath(expanded) if os.path.exists(expanded) else expanded

    if not os.path.isfile(mounts_path):
        return False

    best_mp = ""
    best_fstype = ""
    try:
        with open(mounts_path, "r", encoding="utf-8", errors="replace") as fh:
            for line in fh:
                parts = line.split()
                if len(parts) < 3:
                    continue
                mp = _unescape_mount_field(parts[1])
                fstype = parts[2].strip().lower()
                if mp == "/":
                    matched = target.startswith("/")
                else:
                    mp_norm = mp.rstrip("/")
                    matched = target == mp_norm or target.startswith(mp_norm + "/")
                if matched and len(mp) >= len(best_mp):
                    best_mp = mp
                    best_fstype = fstype
    except OSError:
        return False

    if not best_fstype:
        return False
    if best_fstype in _SHARED_FSTYPES:
        return True
    return any(best_fstype.startswith(pfx) for pfx in _SHARED_PREFIXES)


def resolve_sharded_state_dir(
    base_dir: str,
    *,
    mounts_path: str = "/proc/mounts",
    machine_id: str | None = None,
    force_shard: bool = False,
) -> str:
    """Resolve the state directory, sharding to ``<base_dir>/machines/<machine_id>`` on shared FS.

    Shared config files (e.g. ``<base_dir>/config.json``) stay at ``base_dir``.
    """
    base = os.path.abspath(os.path.expanduser(base_dir))
    if force_shard or is_shared_filesystem(base, mounts_path=mounts_path):
        mid = _normalize_id(machine_id) if machine_id else get_machine_id()
        if not mid:
            mid = get_machine_id()
        sharded = os.path.join(base, "machines", mid)
        os.makedirs(sharded, mode=0o700, exist_ok=True)
        try:
            os.chmod(sharded, 0o700)
        except OSError:
            pass
        return sharded

    os.makedirs(base, mode=0o700, exist_ok=True)
    try:
        os.chmod(base, 0o700)
    except OSError:
        pass
    return base


def shared_config_path(base_dir: str, filename: str = "config.json") -> str:
    """Return the shared (non-sharded) config path inside *base_dir*."""
    return os.path.join(os.path.abspath(os.path.expanduser(base_dir)), filename)
