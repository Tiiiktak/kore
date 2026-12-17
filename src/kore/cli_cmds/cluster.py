"""Cluster, host, server, config, and terminfo commands for the unified `kore` CLI.

Commands:
- `whoami`
- `status`   (fast local default + `--cluster`/`--all` & `--gpu` multi-node fleet dashboard)
- `hosts`    (`list|add|edit|remove|check|pause|resume`)
- `node`     (`add|join|pause|suspend|resume|upgrade|restart`)
- `server`   (`start|status|stop|restart|logs|install|uninstall`)
- `config`   (`get|set|check|reload`)
- `terminfo` (`status|setup|remove|show|host (install|forget|ls)`)

100% Python stdlib only. Never imports `kore.workbench.server`.
"""
from __future__ import annotations

import argparse
import inspect
import json
import os
import re
import shutil
import subprocess
import sys
import time
import urllib.parse
from typing import Any, Mapping, Sequence

import kore.cli_runtime as cli_runtime
from kore.cli_runtime import (
    EXIT_ERR,
    EXIT_OK,
    CliContext,
    CliError,
    NotFoundError,
    UsageError,
    emit_json,
    emit_table,
    extract_global_flags,
    short_id,
    use_color,
)


class _FallbackStyle:
    """Fallback ANSI styler matching `cli_runtime.Style` while parallel runtime lands."""

    def __init__(self, enabled: bool = False) -> None:
        self.enabled = bool(enabled)

    @classmethod
    def for_ctx(cls, ctx_or_opts: Any = "auto", *, stream: Any = None) -> "_FallbackStyle":
        try:
            return cls(enabled=bool(use_color(ctx_or_opts, stream=stream)))
        except TypeError:
            mode = getattr(getattr(ctx_or_opts, "opts", ctx_or_opts), "color", ctx_or_opts)
            return cls(enabled=bool(use_color(str(mode or "auto"), stream=stream)))

    def wrap(self, code: str, text: Any) -> str:
        s = str(text)
        return f"{code}{s}\x1b[0m" if (self.enabled and s) else s

    def bold(self, text: Any) -> str: return self.wrap("\x1b[1m", text)
    def dim(self, text: Any) -> str: return self.wrap("\x1b[2m", text)
    def red(self, text: Any) -> str: return self.wrap("\x1b[31m", text)
    def green(self, text: Any) -> str: return self.wrap("\x1b[32m", text)
    def yellow(self, text: Any) -> str: return self.wrap("\x1b[33m", text)
    def cyan(self, text: Any) -> str: return self.wrap("\x1b[36m", text)

    def state(self, value: Any) -> str:
        s = str(value or "")
        low = s.strip().lower()
        if low in ("dormant", "sleeping", "sleep"):
            return self.cyan(s)
        if low in ("online", "working", "busy", "running", "current", "ok", "active", "connected", "reachable", "done", "installed", "pass", "ready"):
            return self.green(s)
        if low in ("blocked", "waiting", "outdated", "paused", "suspended", "grace", "away", "orphaned", "warn", "missing", "tmux_only"):
            return self.yellow(s)
        if low in ("offline", "error", "foreign", "failed", "dead", "down", "unreadable", "fail", "refused"):
            return self.red(s)
        if low in ("idle", "stopped", "exited", "-", ""):
            return self.dim(s)
        return s


def _style_for_ctx(ctx: CliContext, *, stream: Any = None) -> Any:
    style_cls = getattr(cli_runtime, "Style", None)
    if style_cls is not None:
        return style_cls.for_ctx(ctx, stream=stream)
    return _FallbackStyle.for_ctx(ctx, stream=stream)


def _emit_table(
    headers: Sequence[str],
    rows: Sequence[Sequence[Any]],
    *,
    empty_message: str = "",
    style: Any = None,
) -> None:
    if "style" in inspect.signature(emit_table).parameters:
        emit_table(headers, rows, empty_message=empty_message, style=style)
    else:
        emit_table(headers, rows, empty_message=empty_message)


def _resolve_node_label(
    node_ip: str,
    labels: Mapping[str, Any] | None = None,
    nodes: Sequence[Mapping[str, Any]] = (),
    *,
    fallback: str = "",
) -> str:
    fn = getattr(cli_runtime, "resolve_node_label", None)
    if fn is not None:
        return str(fn(node_ip, labels, nodes, fallback=fallback))
    if isinstance(labels, Mapping):
        nodes_bucket = labels.get("nodes")
        if isinstance(nodes_bucket, Mapping):
            rec = nodes_bucket.get(node_ip)
            if isinstance(rec, Mapping) and str(rec.get("name") or "").strip():
                return str(rec["name"]).strip()
            if isinstance(rec, str) and rec.strip():
                return rec.strip()
        flat_rec = labels.get(node_ip) if node_ip not in ("nodes", "sessions") else None
        if isinstance(flat_rec, str) and flat_rec.strip():
            return flat_rec.strip()
        if isinstance(flat_rec, Mapping) and str(flat_rec.get("name") or "").strip():
            return str(flat_rec["name"]).strip()
    if fallback and fallback != node_ip:
        return fallback
    for n in nodes:
        if isinstance(n, Mapping) and (n.get("node_ip") == node_ip or n.get("ip") == node_ip):
            cand = str(n.get("label") or n.get("hostname") or "").strip()
            if cand:
                return cand
    return fallback or node_ip or "-"


def _is_loopback_ip(ip: str) -> bool:
    return str(ip or "").strip().lower() in ("127.0.0.1", "localhost", "::1", "0.0.0.0")


def _semver_lt(a: str, b: str) -> bool:
    ma = re.match(r"^v?(\d+)\.(\d+)\.(\d+)$", str(a or "").strip())
    mb = re.match(r"^v?(\d+)\.(\d+)\.(\d+)$", str(b or "").strip())
    if not ma or not mb:
        return False
    return tuple(int(x) for x in ma.groups()) < tuple(int(x) for x in mb.groups())


class _ArgParser(argparse.ArgumentParser):
    def error(self, message: str) -> None:  # type: ignore[override]
        raise UsageError(f"{self.prog}: {message}")


def _parse_with_globals(
    parser: argparse.ArgumentParser,
    argv: Sequence[str],
    ctx: CliContext,
    *,
    skip_flags: frozenset[str] = frozenset(),
) -> tuple[argparse.Namespace, CliContext]:
    new_opts, cleaned = extract_global_flags(argv, base=ctx.opts, skip_flags=skip_flags)
    if new_opts != ctx.opts:
        ctx = CliContext(new_opts, env=ctx.env)
    try:
        ns = parser.parse_args(cleaned)
    except SystemExit as exc:
        code = int(exc.code) if isinstance(exc.code, int) else 0
        if code == 0:
            raise
        raise UsageError("invalid command arguments") from exc
    return ns, ctx


# ----------------------------------------------------------------- whoami


def cmd_whoami(argv: Sequence[str], ctx: CliContext) -> int:
    ap = _ArgParser(
        prog="kore whoami",
        description="Report verified live Kore terminal identity, server metadata, and cluster node count.",
    )
    _, ctx = _parse_with_globals(ap, argv, ctx)

    ctx.ensure_host_resolved()
    params: dict[str, str] = {}
    eb = ctx.inherited_block()
    es = ctx.inherited_session()
    if eb:
        params["block"] = eb
    if es:
        params["session"] = es
    if ctx.target_node_ip and not _is_loopback_ip(ctx.target_node_ip):
        params["node_ip"] = ctx.target_node_ip
    qs = ("?" + urllib.parse.urlencode(params)) if params else ""
    _, res = ctx.client.request("GET", f"/api/kore/whoami{qs}", check=True)
    if not isinstance(res, dict):
        res = {"ok": True, "server_url": ctx.client.base_url}

    if ctx.opts.as_json:
        emit_json(res)
        return EXIT_OK

    st = _style_for_ctx(ctx)
    nip = str(res.get("target_node_ip") or res.get("local_node_ip") or "-")
    nlabel = str(res.get("node_label") or "").strip()
    hostname = str(res.get("hostname") or "").strip()
    friendly = nlabel if (nlabel and nlabel != nip) else (hostname if (hostname and hostname != nip) else "")
    node_str = f"{nip} ({st.cyan(friendly)})" if friendly else nip

    in_term = bool(res.get("in_kore_terminal"))
    pane_known = bool(res.get("pane_known"))
    term_str = st.green("yes") if in_term else st.dim("no")
    pane_str = st.green("yes") if pane_known else st.dim("no")

    backend = str(res.get("backend") or res.get("runtime") or "").strip()
    provider = str(res.get("provider") or res.get("detected_provider") or "").strip()
    bp_str = f"{st.cyan(backend or '-')} / {st.cyan(provider or '-')}" if (backend or provider) else st.dim("-")

    srv_meta = f"(id={res.get('server_id') or '-'}, v{res.get('version') or '?'}, api_rev={res.get('api_revision') or '?'})"
    sys.stdout.write(
        f"{st.dim('Server:')}        {res.get('server_url') or ctx.client.base_url} "
        f"{st.dim(srv_meta)}\n"
        f"{st.dim('Node:')}          {node_str}\n"
        f"{st.dim('Principal:')}     {res.get('principal') or '-'}\n"
        f"{st.dim('In Terminal:')}   {term_str} (pane_known={pane_str})\n"
        f"{st.dim('Backend/Prov:')}  {bp_str}\n"
        f"{st.dim('Session/Block:')} {res.get('session_id') or '-'} / {res.get('block_id') or '-'} ({res.get('session_key') or '-'})\n"
        f"{st.dim('Cluster Nodes:')} {st.green(str(res.get('cluster_nodes_online', 1)))} online\n"
    )
    return EXIT_OK


# ----------------------------------------------------------------- status


def cmd_status(argv: Sequence[str], ctx: CliContext) -> int:
    ap = _ArgParser(
        prog="kore status",
        description="Local daemon status, or multi-node cluster fleet & GPU dashboard (--cluster --gpu).",
    )
    ap.add_argument("--cluster", "--all", dest="cluster", action="store_true",
                    help="show unified multi-node fleet dashboard (roster + sysinfo + activity + tunnels)")
    ap.add_argument("--gpu", action="store_true", help="include per-node NVIDIA GPU utilization and VRAM table")
    args, ctx = _parse_with_globals(ap, argv, ctx)

    if not args.cluster and not args.gpu and not ctx.opts.as_json and not ctx.opts.host:
        from kore import cli as cli_mod  # noqa: PLC0415
        return cli_mod._status([])

    ctx.ensure_host_resolved()
    _, ros = ctx.client.request("GET", "/api/kore/roster?scan=cluster", check=True)
    sysinfo_path = "/api/kore/sysinfo?gpu=1" if args.gpu else "/api/kore/sysinfo"
    _, sysinfo = ctx.client.request("GET", sysinfo_path)
    _, activity = ctx.client.request("GET", "/api/kore/activity?include_idle=1")
    _, tunnels = ctx.client.request("GET", "/api/kore/tunnels")

    try:
        from kore import __version__ as local_kore_version  # noqa: PLC0415
    except Exception:
        local_kore_version = ""

    nodes_raw = ros.get("nodes") if isinstance(ros, dict) and isinstance(ros.get("nodes"), list) else []
    sessions_raw = ros.get("sessions") if isinstance(ros, dict) and isinstance(ros.get("sessions"), list) else []
    labels = ros.get("labels") if isinstance(ros, dict) and isinstance(ros.get("labels"), dict) else {}

    server_ver = str(
        (sysinfo.get("server_version") if isinstance(sysinfo, dict) else "")
        or (ros.get("version") if isinstance(ros, dict) else "")
        or local_kore_version
    ).strip()

    # Normalize sysinfo keyed by node_ip
    sysinfo_by_node: dict[str, dict[str, Any]] = {}
    if isinstance(sysinfo, dict):
        if isinstance(sysinfo.get("nodes"), dict):
            for nip, info in sysinfo["nodes"].items():
                if isinstance(info, dict):
                    sysinfo_by_node[str(nip)] = info
        elif isinstance(sysinfo.get("nodes"), list):
            for info in sysinfo["nodes"]:
                if isinstance(info, dict):
                    nip = str(info.get("node_ip") or info.get("ip") or "")
                    if nip:
                        sysinfo_by_node[nip] = info
        elif sysinfo.get("node_ip"):
            sysinfo_by_node[str(sysinfo["node_ip"])] = sysinfo

    act_records = activity.get("records") if isinstance(activity, dict) and isinstance(activity.get("records"), list) else []
    tunnel_list = tunnels.get("tunnels") if isinstance(tunnels, dict) and isinstance(tunnels.get("tunnels"), list) else []

    if ctx.target_node_ip:
        sessions_scoped = [s for s in sessions_raw if isinstance(s, dict) and str(s.get("node_ip") or "") == ctx.target_node_ip]
        act_scoped = [
            r for r in act_records
            if isinstance(r, dict)
            and (
                (str(r.get("session_key") or "").split("/", 1)[0] if "/" in str(r.get("session_key") or "") else str(r.get("node_ip") or ""))
                == ctx.target_node_ip
            )
        ]
        tunnels_scoped = [t for t in tunnel_list if isinstance(t, dict) and str(t.get("node_ip") or "") == ctx.target_node_ip]
    else:
        sessions_scoped = sessions_raw
        act_scoped = act_records
        tunnels_scoped = tunnel_list

    # Aggregate session & activity stats per node
    sess_counts: dict[str, int] = {}
    state_counts: dict[str, dict[str, int]] = {}
    for s in sessions_scoped:
        if isinstance(s, dict):
            nip = str(s.get("node_ip") or "")
            sess_counts[nip] = sess_counts.get(nip, 0) + 1
    for rec in act_scoped:
        if isinstance(rec, dict):
            sk = str(rec.get("session_key") or "")
            nip = sk.split("/", 1)[0] if "/" in sk else str(rec.get("node_ip") or "")
            st_name = str(rec.get("state") or "idle").lower()
            state_counts.setdefault(nip, {})[st_name] = state_counts.get(nip, {}).get(st_name, 0) + 1

    fleet_nodes: list[dict[str, Any]] = []
    gpu_rows: list[dict[str, Any]] = []

    for n in nodes_raw:
        if not isinstance(n, dict):
            continue
        nip = str(n.get("node_ip") or n.get("ip") or "")
        if not nip:
            continue
        if ctx.target_node_ip and nip != ctx.target_node_ip:
            continue
        si = sysinfo_by_node.get(nip, {})
        gpus = si.get("gpus") if isinstance(si.get("gpus"), list) else (n.get("gpus") if isinstance(n.get("gpus"), list) else [])
        st_map = state_counts.get(nip, {})

        if n.get("suspended"):
            node_status = "paused"
        elif str(n.get("status") or "").strip():
            node_status = str(n["status"]).strip()
        elif n.get("live") is True or n.get("online") is True or n.get("alive") is True:
            node_status = "online"
        else:
            node_status = "offline"

        kore_ver = str(si.get("kore_version") or n.get("kore_version") or (server_ver if n.get("self") else "") or "").strip()
        ver_outdated = _semver_lt(kore_ver, server_ver)

        # Load / CPU normalization (supports live load1/cpus AND mock cpu_pct)
        load1_raw = si.get("load1")
        load1 = float(load1_raw) if isinstance(load1_raw, (int, float)) else None
        cpus = int(si.get("cpus") or 0) if isinstance(si.get("cpus"), (int, float)) else 0
        cpu_pct = si.get("cpu_pct", si.get("cpu_percent"))

        # Memory normalization (supports live mem_total_kb/mem_avail_kb AND mock mem_used_gb/mem_total_gb/mem_pct)
        mem_used_gb: float | None = si.get("mem_used_gb") if isinstance(si.get("mem_used_gb"), (int, float)) else None
        mem_total_gb: float | None = si.get("mem_total_gb") if isinstance(si.get("mem_total_gb"), (int, float)) else None
        mem_pct_raw = si.get("mem_pct", si.get("mem_percent"))
        mem_pct: int | float | None = float(mem_pct_raw) if isinstance(mem_pct_raw, (int, float)) else None
        if si.get("mem_total_kb"):
            tot_kb = float(si["mem_total_kb"])
            avail_kb = float(si.get("mem_avail_kb") or 0)
            used_kb = max(0.0, tot_kb - avail_kb)
            if tot_kb > 0:
                mem_used_gb = used_kb / (1024 * 1024)
                mem_total_gb = tot_kb / (1024 * 1024)
                mem_pct = round(100.0 * used_kb / tot_kb)
        elif mem_pct is None and mem_used_gb is not None and mem_total_gb:
            mem_pct = round(100.0 * float(mem_used_gb) / float(mem_total_gb))

        # Disk normalization
        disk_used_gb: float | None = None
        disk_total_gb: float | None = None
        disk_pct: int | None = None
        if si.get("disk_total_kb"):
            dtot_kb = float(si["disk_total_kb"])
            dused_kb = float(si.get("disk_used_kb") or 0)
            if dtot_kb > 0:
                disk_used_gb = round(dused_kb / (1024 * 1024), 1)
                disk_total_gb = round(dtot_kb / (1024 * 1024), 1)
                disk_pct = round(100.0 * dused_kb / dtot_kb)

        entry = {
            "node_ip": nip,
            "label": _resolve_node_label(nip, labels, nodes_raw, fallback=str(n.get("label") or n.get("hostname") or nip)),
            "status": node_status,
            "kore_version": kore_ver,
            "version_outdated": ver_outdated,
            "sessions": sess_counts.get(nip, 0),
            "working": st_map.get("working", 0),
            "blocked": st_map.get("blocked", 0),
            "done": st_map.get("done", 0),
            "load1": load1,
            "cpus": cpus,
            "cpu_pct": cpu_pct,
            "mem_used_gb": mem_used_gb,
            "mem_total_gb": mem_total_gb,
            "mem_pct": mem_pct,
            "disk_used_gb": disk_used_gb,
            "disk_total_gb": disk_total_gb,
            "disk_pct": disk_pct,
            "gpus": gpus,
        }
        fleet_nodes.append(entry)
        for gidx, g in enumerate(gpus):
            if isinstance(g, dict):
                gpu_rows.append({
                    "node_ip": nip,
                    "node_label": entry["label"],
                    "index": g.get("index", gidx),
                    "name": str(g.get("name") or "GPU"),
                    "util_pct": g.get("util_pct", g.get("utilization_gpu", g.get("util"))),
                    "mem_used_mb": g.get("mem_used_mb", g.get("memory_used_mb", g.get("mem_used"))),
                    "mem_total_mb": g.get("mem_total_mb", g.get("memory_total_mb", g.get("mem_total"))),
                    "temp_c": g.get("temp_c", g.get("temperature_c")),
                })

    summary = {
        "ok": True,
        "server_url": ctx.client.base_url,
        "server_version": server_ver,
        "nodes_count": len(fleet_nodes),
        "sessions_count": len(sessions_scoped),
        "tunnels_count": len(tunnels_scoped),
        "nodes": fleet_nodes,
        "gpus": gpu_rows,
        "activity": act_scoped,
        "tunnels": tunnels_scoped,
    }
    if ctx.opts.as_json:
        emit_json(summary)
        return EXIT_OK

    st = _style_for_ctx(ctx)
    node_rows = []
    for n in fleet_nodes:
        # LOAD/CPU cell
        if n["load1"] is not None:
            l1 = float(n["load1"])
            c_cnt = int(n["cpus"] or 0)
            cpu_txt = f"{l1:.1f}/{c_cnt}c" if c_cnt > 0 else f"{l1:.1f}"
            if c_cnt > 0 and (l1 / c_cnt) >= 1.5:
                cpu_cell = st.red(cpu_txt)
            elif c_cnt > 0 and (l1 / c_cnt) >= 1.0:
                cpu_cell = st.yellow(cpu_txt)
            else:
                cpu_cell = cpu_txt
        elif isinstance(n["cpu_pct"], (int, float)):
            cp = float(n["cpu_pct"])
            cpu_txt = f"{cp:.0f}%"
            cpu_cell = st.red(cpu_txt) if cp >= 90 else (st.yellow(cpu_txt) if cp >= 75 else cpu_txt)
        else:
            cpu_cell = "-"

        # MEM cell
        mp = n["mem_pct"]
        if isinstance(n["mem_used_gb"], (int, float)) and isinstance(n["mem_total_gb"], (int, float)):
            pct_suffix = f" ({round(mp)}%)" if isinstance(mp, (int, float)) else ""
            mem_txt = f"{n['mem_used_gb']:.1f}/{n['mem_total_gb']:.0f}G{pct_suffix}"
        elif isinstance(mp, (int, float)):
            mem_txt = f"{mp:.0f}%"
        else:
            mem_txt = "-"
        if mem_txt != "-" and isinstance(mp, (int, float)):
            mem_cell = st.red(mem_txt) if mp >= 90 else (st.yellow(mem_txt) if mp >= 75 else mem_txt)
        else:
            mem_cell = mem_txt

        # VER cell
        ver = n["kore_version"] or "-"
        if ver == "-":
            ver_cell = "-"
        elif n["version_outdated"]:
            ver_cell = st.yellow(ver)
        else:
            ver_cell = st.dim(ver)

        # GPU cell
        node_gpus = [g for g in gpu_rows if g["node_ip"] == n["node_ip"]]
        if node_gpus:
            num_utils = [float(g["util_pct"]) for g in node_gpus if isinstance(g["util_pct"], (int, float))]
            if num_utils:
                avg_u = sum(num_utils) / len(num_utils)
                gpu_summary = f"{len(node_gpus)}x {round(avg_u)}%"
            else:
                gpu_summary = f"{len(node_gpus)} GPU"
        else:
            gpu_summary = "-"

        act_str = f"W:{n['working']} B:{n['blocked']} D:{n['done']}"
        node_rows.append([
            n["label"],
            n["node_ip"],
            st.state(n["status"]),
            ver_cell,
            str(n["sessions"]),
            act_str,
            cpu_cell,
            mem_cell,
            gpu_summary,
        ])

    _emit_table(
        ["NODE", "IP", "STATE", "VER", "SESS", "AGENTS", "LOAD/CPU", "MEM", "GPU"],
        node_rows,
        empty_message="No cluster nodes online.",
        style=st,
    )

    if args.gpu:
        sys.stdout.write("\n")
        g_table = []
        for g in gpu_rows:
            util = f"{g['util_pct']}%" if g["util_pct"] is not None else "-"
            vram = f"{g['mem_used_mb']}/{g['mem_total_mb']} MiB" if (g["mem_used_mb"] is not None and g["mem_total_mb"] is not None) else "-"
            temp = f"{g['temp_c']}C" if g["temp_c"] is not None else "-"
            g_table.append([g["node_label"], str(g["index"]), g["name"], util, vram, temp])
        _emit_table(["NODE", "IDX", "MODEL", "UTIL", "VRAM", "TEMP"], g_table, empty_message="No GPUs reported.", style=st)

    if tunnels_scoped:
        sys.stdout.write(f"\nActive tunnels: {len(tunnels_scoped)}\n")
    return EXIT_OK


# ----------------------------------------------------------------- daemon


def _local_pty_client(*, auto_start: bool = False) -> Any:
    from kore.backends.native_pty import NativePtyClient  # noqa: PLC0415

    raw_rt = (os.environ.get("KORE_RUNTIME_DIR") or "").strip() or None
    if raw_rt:
        return NativePtyClient(runtime_dir=raw_rt, auto_start=auto_start)
    return NativePtyClient(auto_start=auto_start)


def _daemon_runtime_paths() -> tuple[str, str]:
    """Return ``(runtime_dir, socket_path)`` for the local PtyDaemon canonical path."""
    import tempfile  # noqa: PLC0415

    raw_rt = (os.environ.get("KORE_RUNTIME_DIR") or "").strip() or None
    try:
        from kore.backends import native_pty as npty  # noqa: PLC0415
        sock = npty.default_pty_socket_path(raw_rt)
        return os.path.dirname(sock), sock
    except Exception:  # noqa: BLE001
        base = os.path.abspath(os.path.expanduser(raw_rt)) if raw_rt else os.path.join(
            tempfile.gettempdir(), f"kore-{os.getuid()}"
        )
        if os.path.basename(os.path.normpath(base)) == "pty":
            return base, os.path.join(base, "daemon.sock")
        d = os.path.join(base, "pty")
        return d, os.path.join(d, "daemon.sock")


def _peek_shim_binary() -> tuple[str, str, str]:
    """Return ``(shim_binary_path, mode, compiler_path)`` without compiling anything."""
    import hashlib  # noqa: PLC0415

    if os.environ.get("KORE_PTY_SHIM", "1").strip() == "0":
        return "", "disabled", ""
    compiler = shutil.which("gcc") or shutil.which("cc") or shutil.which("clang") or ""
    try:
        from kore.backends import shim_client as sc  # noqa: PLC0415
        env_bin = os.environ.get("KORE_PTY_SHIM_BIN", "").strip()
        if env_bin and os.path.isfile(env_bin) and os.access(env_bin, os.X_OK):
            return env_bin, "c99", compiler
        cached = getattr(sc, "_CACHED_SHIM_BIN", None)
        if cached and os.path.isfile(cached) and os.access(cached, os.X_OK):
            return str(cached), "c99", compiler
        src = getattr(sc, "_SHIM_SOURCE_PATH", "")
        if src and os.path.isfile(src):
            with open(src, "rb") as fh:
                h = hashlib.sha256(fh.read()).hexdigest()[:12]
            d = sc._shim_cache_dir()
            out = os.path.join(d, f"kore-pty-shim-{h}")
            if os.path.isfile(out) and os.access(out, os.X_OK):
                return out, "c99", compiler
    except Exception:  # noqa: BLE001
        pass
    return "", "python-fallback", compiler


def _daemon_status_info() -> dict[str, Any]:
    """Collect local PtyDaemon, shim, vt_store and libghostty-vt health."""
    rt_dir, sock_path = _daemon_runtime_paths()
    pid_path = os.path.join(rt_dir, "daemon.pid")
    lock_path = os.path.join(rt_dir, "daemon.lock")
    alive = False
    pid: int | None = None
    probe_reason = "none"
    try:
        from kore.backends import native_pty as npty  # noqa: PLC0415
        probe_fn = getattr(npty, "_probe_existing_daemon", None)
        if callable(probe_fn):
            alive, pid, probe_reason = probe_fn(rt_dir)
    except Exception:  # noqa: BLE001
        pass
    socket_exists = os.path.exists(sock_path)
    sessions: list[dict[str, Any]] = []
    ping_res: dict[str, Any] = {}
    if socket_exists:
        try:
            client = _local_pty_client(auto_start=False)
            try:
                pr = client.ping(timeout=0.6)
                if isinstance(pr, dict) and pr.get("ok"):
                    ping_res = pr
                    if not alive:
                        alive = True
                        probe_reason = "ping"
                    if pid is None and pr.get("pid"):
                        pid = int(pr["pid"])
            except Exception:  # noqa: BLE001
                pass
            sessions = [r for r in client.list_sessions() if isinstance(r, dict)]
        except Exception:  # noqa: BLE001
            sessions = []
    if pid is None:
        try:
            with open(pid_path, encoding="utf-8") as fh:
                raw_pid = fh.read().strip()
            pid = int(raw_pid) if raw_pid.lstrip("-").isdigit() else None
        except (OSError, ValueError):
            pid = None

    active = 0
    dormant = 0
    for s in sessions:
        is_d = str(s.get("status") or "").strip().lower() == "dormant" or bool(s.get("dormant"))
        if is_d:
            dormant += 1
        else:
            active += 1

    reloading = False
    try:
        st = os.stat(os.path.join(rt_dir, "daemon.reloading"))
        reloading = (time.time() - float(st.st_mtime)) < 15.0
    except OSError:
        reloading = False

    shim_bin, shim_mode, shim_cc = _peek_shim_binary()

    ghostty_available = False
    ghostty_path = ""
    try:
        from kore.protocols import vt_engine as vte  # noqa: PLC0415
        find_fn = getattr(vte, "find_libghostty_vt", None)
        if callable(find_fn):
            found = find_fn()
            ghostty_path = str(found or "")
            ghostty_available = bool(found)
        elif hasattr(vte, "GhosttyVtEngine"):
            ghostty_available = bool(vte.GhosttyVtEngine.is_available())
    except Exception:  # noqa: BLE001
        pass

    vt_dir = os.path.join(rt_dir, "vt")
    vt_count = 0
    try:
        from kore.protocols.vt_store import VtStore  # noqa: PLC0415
        ckpts = VtStore(vt_dir).load_all()
        vt_count = len(ckpts)
    except Exception:  # noqa: BLE001
        try:
            if os.path.isdir(vt_dir):
                vt_count = len([f for f in os.listdir(vt_dir) if f.endswith(".meta.json")])
        except OSError:
            vt_count = 0

    return {
        "ok": True,
        "running": bool(alive),
        "pid": pid,
        "probe": probe_reason,
        "runtime_dir": rt_dir,
        "socket_path": sock_path,
        "socket_exists": bool(socket_exists),
        "pid_path": pid_path,
        "lock_path": lock_path,
        "lock_held": bool(alive and probe_reason in ("flock", "pidfile", "ping")),
        "reloading": bool(reloading),
        "supports_reload": bool(ping_res.get("supports_reload", False)),
        "daemon_shim_mode": bool(ping_res.get("shim_mode", False)) if ping_res else False,
        "sessions_total": len(sessions),
        "sessions_active": active,
        "sessions_dormant": dormant,
        "shim_enabled": shim_mode != "disabled",
        "shim_binary": shim_bin,
        "shim_mode": shim_mode,
        "shim_compiler": shim_cc,
        "libghostty_vt": bool(ghostty_available),
        "libghostty_vt_path": ghostty_path,
        "vt_store_dir": vt_dir,
        "vt_store_checkpoints": vt_count,
    }


def _daemon_status_line(info: dict[str, Any]) -> str:
    if info.get("running"):
        who = f"running (pid {info.get('pid') or '?'}, {info.get('probe') or 'live'})"
    else:
        who = "stopped"
    shim = info.get("shim_mode") or "unknown"
    if info.get("shim_binary"):
        shim += f" ({info['shim_binary']})"
    return (
        f"PtyDaemon: {who}, socket={info.get('socket_path')}, "
        f"sessions={info.get('sessions_active', 0)} active / {info.get('sessions_dormant', 0)} dormant, "
        f"shim={shim}, vt_store={info.get('vt_store_checkpoints', 0)} checkpoint(s), "
        f"libghostty-vt={'yes' if info.get('libghostty_vt') else 'no'}"
    )


def _daemon_pid_now(rt_dir: str) -> int | None:
    try:
        with open(os.path.join(rt_dir, "daemon.pid"), encoding="utf-8") as fh:
            raw = fh.read().strip()
        return int(raw) if raw.lstrip("-").isdigit() else None
    except (OSError, ValueError):
        return None


def _wait_daemon_ready(
    client: Any,
    timeout: float,
    exclude_pid: int | None = None,
) -> tuple[bool, int | None]:
    deadline = time.monotonic() + max(0.5, float(timeout))
    last_pid: int | None = None
    while time.monotonic() < deadline:
        try:
            res = client.ping(timeout=0.8)
            if isinstance(res, dict) and res.get("ok"):
                pid = res.get("pid")
                if isinstance(pid, int) and not isinstance(pid, bool) and pid > 0:
                    if exclude_pid is not None and pid == exclude_pid:
                        time.sleep(0.1)
                        continue
                    last_pid = pid
                    return True, last_pid
                if exclude_pid is None:
                    return True, last_pid
        except Exception:  # noqa: BLE001
            pass
        time.sleep(0.1)
    return False, last_pid


def cmd_daemon(argv: Sequence[str], ctx: CliContext) -> int:
    pre_opts, rem = extract_global_flags(argv, base=ctx.opts, stop_at_positional=True)
    if pre_opts != ctx.opts:
        ctx = CliContext(pre_opts, env=ctx.env)
    if rem and rem[0] in ("-h", "--help"):
        sys.stdout.write(
            "usage: kore daemon [status|reload|restart|stop] [options]\n\n"
            "Subcommands:\n"
            "  status     Show PtyDaemon PID, socket, sessions, kore-pty-shim & vt_store health\n"
            "  reload     Hot-reload PtyDaemon in place keeping all shims/sessions alive\n"
            "  restart    Reload when running, otherwise start a fresh PtyDaemon\n"
            "  stop       Stop PtyDaemon (default preserves shims; --kill-sessions to kill)\n\n"
            "Options:\n"
            "  --kill-sessions   With `stop`, also terminate child PTY sessions\n"
            "  --timeout SEC     Reload wait timeout (default: 10s)\n"
            "  -h, --help        Show this help message and exit\n"
        )
        return EXIT_OK
    rest = list(rem)
    sub = "status"
    if rest and not rest[0].startswith("-"):
        sub = rest.pop(0).strip().lower()
    if sub not in ("status", "reload", "restart", "stop"):
        raise UsageError(f"kore daemon: unknown subcommand {sub!r} (expected status|reload|restart|stop)")

    if sub == "status":
        ap = _ArgParser(prog="kore daemon status", description="Show local PtyDaemon health.")
        _, ctx = _parse_with_globals(ap, rest, ctx)
        info = _daemon_status_info()
        if ctx.opts.as_json:
            emit_json(info)
            return EXIT_OK if info.get("running") else 1
        sys.stdout.write(_daemon_status_line(info) + "\n")
        sys.stdout.write(
            (
                f"  runtime: {info.get('runtime_dir')}  pid_file: {info.get('pid_path')}\n"
                f"  lock: {'held' if info.get('lock_held') else 'free'} ({info.get('probe')})"
                f"  reloading: {'yes' if info.get('reloading') else 'no'}\n"
                f"  kore-pty-shim: mode={info.get('shim_mode')} binary={info.get('shim_binary') or '-'}"
                f" compiler={info.get('shim_compiler') or '-'}\n"
                f"  libghostty-vt: {'available' if info.get('libghostty_vt') else 'fallback'} "
                f"{info.get('libghostty_vt_path') or ''}"
            ).rstrip()
            + "\n"
        )
        return EXIT_OK if info.get("running") else 1

    if sub == "reload":
        ap = _ArgParser(prog="kore daemon reload", description="Hot-reload local PtyDaemon.")
        ap.add_argument("--timeout", type=float, default=10.0, help="wait timeout seconds (default: 10)")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        info = _daemon_status_info()
        client = _local_pty_client(auto_start=False)
        old_pid = info.get("pid")
        before = int(info.get("sessions_total") or 0)
        res: dict[str, Any]
        try:
            reload_fn = getattr(client, "reload", None)
            if callable(reload_fn):
                try:
                    res = reload_fn(timeout=args.timeout)
                except TypeError:
                    res = reload_fn()
            else:
                rpc_fn = getattr(client, "_raw_rpc", None) or getattr(client, "_rpc", None)
                if not callable(rpc_fn):
                    res = {"ok": False, "error": "NativePtyClient does not support reload"}
                else:
                    try:
                        res = rpc_fn({"op": "reload", "timeout": args.timeout}, timeout=args.timeout)
                    except TypeError:
                        res = rpc_fn({"op": "reload", "timeout": args.timeout})
            if not isinstance(res, dict):
                res = {"ok": True, "reloading": True}
        except Exception as exc:  # noqa: BLE001
            res = {"ok": False, "error": f"{type(exc).__name__}: {exc}"}
        ok = bool(res.get("ok")) or bool(res.get("reloading"))
        new_pid = _daemon_pid_now(info["runtime_dir"])
        after = before
        if ok:
            ready, ping_pid = _wait_daemon_ready(
                client, float(args.timeout), exclude_pid=old_pid
            )
            if ping_pid is not None:
                new_pid = ping_pid
            if not new_pid or new_pid == old_pid:
                new_pid = _daemon_pid_now(info["runtime_dir"]) or new_pid
            try:
                after = len(client.list_sessions())
            except Exception:  # noqa: BLE001
                after = before
            if not ready:
                ok = False
                res = {**res, "error": res.get("error") or "PtyDaemon did not answer after reload"}
        dropped = max(0, before - after)
        out = {
            "ok": ok,
            "action": "reload",
            "old_pid": old_pid,
            "new_pid": new_pid,
            "reloading": bool(res.get("reloading", True)),
            "sessions_before": before,
            "sessions_after": after,
            "sessions_dropped": dropped,
            "result": res,
        }
        if ctx.opts.as_json:
            emit_json(out)
            return EXIT_OK if ok else 1
        if ok:
            sys.stdout.write(
                f"PtyDaemon reloaded: {old_pid or '?'} -> {new_pid or '?'} "
                f"({after} session(s) preserved, {dropped} dropped)\n"
            )
            return EXIT_OK
        sys.stdout.write(f"PtyDaemon reload failed: {res.get('error') or 'unknown error'}\n")
        return 1

    if sub == "restart":
        ap = _ArgParser(prog="kore daemon restart", description="Restart local PtyDaemon.")
        ap.add_argument("--timeout", type=float, default=10.0, help="wait timeout seconds (default: 10)")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        if _daemon_status_info().get("running"):
            return cmd_daemon(["reload", "--timeout", str(args.timeout)], ctx)
        client = _local_pty_client(auto_start=False)
        try:
            ensure_fn = getattr(client, "ensure_daemon", None)
            res = ensure_fn() if callable(ensure_fn) else {"ok": True}
            ready, ping_pid = _wait_daemon_ready(client, float(args.timeout))
            pid = ping_pid or _daemon_pid_now(_daemon_runtime_paths()[0])
            out = {"ok": bool(ready), "action": "restart", "old_pid": None, "new_pid": pid,
                   "started": bool(ready), "result": res}
        except Exception as exc:  # noqa: BLE001
            out = {"ok": False, "action": "restart", "old_pid": None, "new_pid": None,
                   "error": f"{type(exc).__name__}: {exc}"}
        if ctx.opts.as_json:
            emit_json(out)
            return EXIT_OK if out.get("ok") else 1
        if out.get("ok"):
            sys.stdout.write(f"PtyDaemon started: pid {out.get('new_pid') or '?'}\n")
            return EXIT_OK
        sys.stdout.write(f"PtyDaemon restart failed: {out.get('error') or 'daemon did not start'}\n")
        return 1

    # stop
    ap = _ArgParser(prog="kore daemon stop", description="Stop local PtyDaemon.")
    ap.add_argument("--kill-sessions", action="store_true",
                    help="Also terminate child PTY sessions (default: detach shims, preserve them)")
    args, ctx = _parse_with_globals(ap, rest, ctx)
    info = _daemon_status_info()
    old_pid = info.get("pid")
    if not info.get("running"):
        out = {"ok": True, "action": "stop", "stopped": True, "was_running": False,
               "kill_sessions": bool(args.kill_sessions), "old_pid": old_pid}
        if ctx.opts.as_json:
            emit_json(out)
        else:
            sys.stdout.write("PtyDaemon is not running.\n")
        return EXIT_OK
    client = _local_pty_client(auto_start=False)
    res: dict[str, Any]
    try:
        shutdown_fn = getattr(client, "shutdown", None)
        if callable(shutdown_fn):
            try:
                ret = shutdown_fn(kill_sessions=bool(args.kill_sessions))
            except TypeError:
                ret = shutdown_fn()
            if isinstance(ret, dict):
                res = ret
            else:
                res = {"ok": bool(ret)}
                if not res["ok"]:
                    res["error"] = "PtyDaemon shutdown refused"
        else:
            rpc_fn = getattr(client, "_raw_rpc", None) or getattr(client, "_rpc", None)
            res = rpc_fn({"op": "shutdown", "kill_sessions": bool(args.kill_sessions)}, timeout=5.0) if callable(rpc_fn) else {"ok": False}
    except Exception as exc:  # noqa: BLE001
        res = {"ok": False, "error": f"{type(exc).__name__}: {exc}"}
    ok = bool(res.get("ok", True))
    out = {
        "ok": ok,
        "action": "stop",
        "stopped": ok,
        "was_running": True,
        "old_pid": old_pid,
        "kill_sessions": bool(args.kill_sessions),
        "result": res,
    }
    if ctx.opts.as_json:
        emit_json(out)
        return EXIT_OK if ok else 1
    if ok:
        sys.stdout.write(
            f"PtyDaemon stopped (pid {old_pid or '?'}, "
            f"{'sessions killed' if args.kill_sessions else 'shims preserved'})\n"
        )
        return EXIT_OK
    sys.stdout.write(f"PtyDaemon stop failed: {res.get('error') or 'unknown error'}\n")
    return 1


# ----------------------------------------------------------------- hosts


def cmd_hosts(argv: Sequence[str], ctx: CliContext) -> int:
    pre_opts, rem = extract_global_flags(argv, base=ctx.opts, stop_at_positional=True)
    if pre_opts != ctx.opts:
        ctx = CliContext(pre_opts, env=ctx.env)

    # Bare `kore hosts` or `kore hosts --json` -> `list`
    if not rem or rem[0].startswith("-"):
        if rem and rem[0] in ("-h", "--help"):
            sys.stdout.write(
                "usage: kore hosts [list|add|edit|remove|check|pause|resume] [options]\n\n"
                "Subcommands:\n"
                "  list    List cluster worker nodes and saved remote hosts (default)\n"
                "  add     Save a remote host label with one or more endpoints\n"
                "  edit    Update a saved host's label, endpoints, or icon\n"
                "  remove  Remove a saved host\n"
                "  check   Concurrently probe host reachability\n"
                "  pause   Suspend a worker node/host\n"
                "  resume  Resume a suspended worker node/host\n"
            )
            return EXIT_OK
        sub, rest = "list", list(rem)
    else:
        sub, rest = rem[0], list(rem[1:])

    if sub in ("list", "ls"):
        ap = _ArgParser(prog="kore hosts list", description="List cluster worker nodes and saved hosts.")
        _, ctx = _parse_with_globals(ap, rest, ctx)
        _, res = ctx.client.request("GET", "/api/kore/hosts", check=True)
        hosts = res.get("hosts") if isinstance(res, dict) and isinstance(res.get("hosts"), list) else []
        if ctx.opts.as_json:
            emit_json(res if isinstance(res, dict) else {"ok": True, "hosts": hosts})
            return EXIT_OK
        if ctx.opts.quiet:
            for h in hosts:
                if isinstance(h, dict):
                    sys.stdout.write(f"{h.get('label') or h.get('alias') or h.get('node_ip') or ''}\n")
            return EXIT_OK
        st = _style_for_ctx(ctx)
        rows = []
        for h in hosts:
            if not isinstance(h, dict):
                continue
            eps = h.get("endpoints") or ([h.get("node_ip")] if h.get("node_ip") else [])
            ep_str = ", ".join(str(e) for e in eps) if isinstance(eps, list) else str(eps)
            if h.get("suspended"):
                h_state = "paused"
            elif str(h.get("state") or h.get("status") or "").strip():
                h_state = str(h.get("state") or h.get("status")).strip()
            else:
                h_state = "online" if h.get("online", True) else "offline"
            rows.append([
                h.get("label") or h.get("alias") or h.get("name") or "-",
                ep_str or "-",
                st.state(h_state),
                h.get("source") or h.get("kind") or "cluster",
                st.dim(short_id(str(h.get("server_id") or ""), short=ctx.opts.short) or "-"),
            ])
        _emit_table(["LABEL", "ENDPOINTS", "STATE", "SOURCE", "SERVER_ID"], rows, empty_message="No hosts configured.", style=st)
        return EXIT_OK

    if sub == "add":
        ap = _ArgParser(prog="kore hosts add", description="Add a named host with one or more endpoints.")
        ap.add_argument("label", help="host label")
        ap.add_argument("endpoints", nargs="+", help="endpoint URL(s) or ssh:// / ip:port")
        ap.add_argument("--icon", default="", help="optional icon name")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        body = {"op": "add", "label": args.label, "endpoints": list(args.endpoints), "icon": args.icon}
        _, res = ctx.client.request("POST", "/api/kore/hosts", body=body, check=True)
        if ctx.opts.as_json:
            emit_json(res if isinstance(res, dict) else {"ok": True, "label": args.label})
        else:
            sys.stdout.write(f"added host {args.label} ({', '.join(args.endpoints)})\n")
        return EXIT_OK

    if sub == "edit":
        ap = _ArgParser(prog="kore hosts edit", description="Edit a saved host.")
        ap.add_argument("label", help="existing host label")
        ap.add_argument("--label", dest="new_label", default="", help="new host label")
        ap.add_argument("--endpoint", dest="endpoints", action="append", default=[], help="replace endpoints (repeatable)")
        ap.add_argument("--icon", default="", help="icon name")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        body: dict[str, Any] = {"op": "edit", "label": args.label}
        if args.new_label:
            body["new_label"] = args.new_label
        if args.endpoints:
            body["endpoints"] = list(args.endpoints)
        if args.icon:
            body["icon"] = args.icon
        _, res = ctx.client.request("POST", "/api/kore/hosts", body=body, check=True)
        if ctx.opts.as_json:
            emit_json(res if isinstance(res, dict) else {"ok": True})
        else:
            sys.stdout.write(f"updated host {args.label}\n")
        return EXIT_OK

    if sub == "remove":
        ap = _ArgParser(prog="kore hosts remove", description="Remove a saved host.")
        ap.add_argument("label", help="host label")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        _, res = ctx.client.request("POST", "/api/kore/hosts", body={"op": "remove", "label": args.label}, check=True)
        if ctx.opts.as_json:
            emit_json(res if isinstance(res, dict) else {"ok": True, "label": args.label})
        else:
            sys.stdout.write(f"removed host {args.label}\n")
        return EXIT_OK

    if sub == "check":
        ap = _ArgParser(prog="kore hosts check", description="Probe reachability of hosts.")
        ap.add_argument("labels", nargs="*", help="optional subset of host labels")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        _, res = ctx.client.request(
            "POST",
            "/api/kore/hosts",
            body={"op": "check", "aliases": list(args.labels), "timeout_s": float(ctx.opts.timeout)},
            check=True,
        )
        if ctx.opts.as_json:
            emit_json(res if isinstance(res, dict) else {"ok": True})
            return EXIT_OK
        results = res.get("results") or res.get("hosts") or [] if isinstance(res, dict) else []
        st = _style_for_ctx(ctx)
        rows = []
        for r in results:
            if not isinstance(r, dict):
                continue
            host_name = str(r.get("alias") or r.get("label") or r.get("node_ip") or "-")
            if r.get("suspended"):
                status_str = "paused"
            elif str(r.get("status") or "").strip():
                status_str = str(r["status"]).strip()
            elif r.get("ok") is True or r.get("reachable") is True:
                status_str = "reachable"
            else:
                status_str = "offline"
            rows.append([
                host_name,
                st.state(status_str),
                r.get("endpoint") or "-",
                f"{r.get('latency_ms')}ms" if r.get("latency_ms") is not None else "-",
            ])
        _emit_table(["HOST", "STATUS", "ENDPOINT", "LATENCY"], rows, empty_message="No hosts checked.", style=st)
        return EXIT_OK

    if sub in ("pause", "suspend", "resume"):
        ap = _ArgParser(prog=f"kore hosts {sub}", description=f"{sub.title()} a host/worker node.")
        ap.add_argument("host", help="host label or node IP")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        op_name = "resume" if sub == "resume" else "pause"
        target_id = args.host.strip()
        try:
            resolved_ip = ctx.resolve_node_alias(target_id)
        except NotFoundError:
            resolved_ip = target_id
        code, res = ctx.client.request(
            "POST",
            "/api/kore/hosts",
            body={"op": op_name, "target": target_id, "host": target_id, "node_ip": resolved_ip},
        )
        if code == 404:
            act = "resume" if sub == "resume" else "suspend"
            _, res = ctx.client.request("POST", "/api/kore/host/pause", body={"action": act, "node_ip": resolved_ip}, check=True)
        elif code >= 400:
            ctx.client._check_response(code, res, "/api/kore/hosts")
        if ctx.opts.as_json:
            emit_json(res if isinstance(res, dict) else {"ok": True, "op": op_name, "host": args.host})
        else:
            sys.stdout.write(f"{op_name}d host {args.host}\n")
        return EXIT_OK

    raise UsageError(f"unknown hosts subcommand: {sub!r}")


# ----------------------------------------------------------------- node


def cmd_node(argv: Sequence[str], ctx: CliContext) -> int:
    pre_opts, rem = extract_global_flags(argv, base=ctx.opts, stop_at_positional=True)
    if pre_opts != ctx.opts:
        ctx = CliContext(pre_opts, env=ctx.env)

    if not rem or rem[0] in ("-h", "--help"):
        sys.stdout.write(
            "usage: kore node <add|join|pause|suspend|resume|upgrade|restart> [options]\n"
        )
        return EXIT_OK

    sub = rem[0]
    rest = list(rem[1:])

    if sub == "join":
        from kore import cli as cli_mod  # noqa: PLC0415
        return cli_mod._client(rest)

    if sub in ("pause", "suspend", "resume"):
        ap = _ArgParser(prog=f"kore node {sub}", description=f"{sub.title()} a worker node.")
        ap.add_argument("uri", help="node IP or host alias")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        act = "resume" if sub == "resume" else "suspend"
        nip = ctx.resolve_node_alias(args.uri.strip())
        _, res = ctx.client.request("POST", "/api/kore/host/pause", body={"action": act, "node_ip": nip}, check=True)
        if ctx.opts.as_json:
            emit_json(res if isinstance(res, dict) else {"ok": True, "node_ip": nip})
        else:
            sys.stdout.write(f"node {args.uri} ({nip}): {act}\n")
        return EXIT_OK

    if sub in ("upgrade", "restart"):
        ap = _ArgParser(prog=f"kore node {sub}", description=f"Trigger remote node {sub}.")
        ap.add_argument("node_ip", help="node IP or host alias")
        if sub == "upgrade":
            ap.add_argument("--version", "--ref", dest="version", default="",
                            help="target semver release tag (e.g. v0.8.1)")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        nip = ctx.resolve_node_alias(args.node_ip)
        body: dict[str, Any] = {"node_ip": nip, "confirm": f"node-{sub}:{nip}"}
        if sub == "upgrade" and getattr(args, "version", "").strip():
            body["version"] = args.version.strip()
        _, res = ctx.client.request("POST", f"/api/kore/node/{sub}", body=body, check=True)
        if ctx.opts.as_json:
            emit_json(res if isinstance(res, dict) else {"ok": True, "node_ip": nip})
        else:
            sys.stdout.write(f"node {sub} triggered on {nip}\n")
        return EXIT_OK

    if sub == "add":
        ap = _ArgParser(prog="kore node add", description="Bootstrap and join a remote SSH host as a worker node.")
        ap.add_argument("uri", help="ssh://[user@]host[:port]")
        ap.add_argument("--reverse", action="store_true", default=True, help="use outbound reverse WS agent")
        ap.add_argument("--dry-run", action="store_true", help="preview bootstrap commands without executing")
        ap.add_argument("--tarball", "--tarball-file", dest="tarball", default="", help="offline tarball path")
        args, ctx = _parse_with_globals(ap, rest, ctx)

        from kore import cli as cli_mod  # noqa: PLC0415
        srv_url = ctx.client.base_url
        agent_tok = cli_mod._env("AGENT_TOKEN") or cli_mod._load_agent_token()
        try:
            from kore.multihost.ssh_bootstrap import bootstrap_remote_host  # noqa: PLC0415
            res = bootstrap_remote_host(
                args.uri,
                server_url=srv_url,
                agent_token=agent_tok,
                reverse=bool(args.reverse),
                dry_run=bool(args.dry_run),
                offline_tarball=args.tarball,
            )
        except ImportError:
            host = args.uri.split("://", 1)[-1]
            plan = [
                f"ssh -o ControlMaster=no {host} 'curl -fsSL {cli_mod.INSTALL_URL} | sh'"
                if not args.tarball
                else f"scp {args.tarball} {host}:/tmp/kore-offline.tgz && ssh {host} 'tar -xzf /tmp/kore-offline.tgz -C ~/.local/kore'",
                f"ssh -o ControlMaster=no {host} 'kore client --reverse --server {srv_url} --token <KORE_AGENT_TOKEN>'",
            ]
            res = {"ok": True, "uri": args.uri, "dry_run": bool(args.dry_run), "plan": plan}
        if ctx.opts.as_json or isinstance(res, dict):
            emit_json(res)
        return EXIT_OK if (isinstance(res, dict) and res.get("ok") is not False) else EXIT_ERR

    raise UsageError(f"unknown node subcommand: {sub!r}")


# ----------------------------------------------------------------- server


def cmd_server(argv: Sequence[str], ctx: CliContext) -> int:
    from kore import cli as cli_mod  # noqa: PLC0415

    pre_opts, rem = extract_global_flags(argv, base=ctx.opts, stop_at_positional=True)
    if pre_opts != ctx.opts:
        ctx = CliContext(pre_opts, env=ctx.env)

    if rem and rem[0] in ("-h", "--help"):
        sys.stdout.write(
            "usage: kore server [start|status|stop|restart|logs|install|uninstall] [options]\n\n"
            "Subcommands:\n"
            "  start      Start local Kore workbench server (default)\n"
            "  status     Show cluster/server status\n"
            "  stop       Stop local Kore server and worker client\n"
            "  restart    Restart local Kore server\n"
            "  logs       Show or follow local server logs\n"
            "  install    Install systemd unit files\n"
            "  uninstall  Uninstall systemd unit files\n"
        )
        return EXIT_OK

    if not rem or rem[0].startswith("-"):
        return cli_mod._server(list(argv))

    sub = rem[0]
    rest = list(rem[1:])

    if sub == "start":
        return cli_mod._server(rest)
    if sub == "restart":
        return cli_mod._server(["--restart", *rest])
    if sub == "stop":
        return cli_mod._down(rest)
    if sub == "status":
        return cmd_status(rest, ctx)

    if sub == "logs":
        ap = _ArgParser(prog="kore server logs", description="Show or follow local kore server logs.")
        ap.add_argument("-f", "--follow", action="store_true", help="follow new log lines")
        ap.add_argument("-n", "--lines", type=int, default=200, help="number of trailing lines (default: 200)")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        log_path = cli_mod.LOGFILE
        if not os.path.isfile(log_path):
            raise CliError(f"server log file not found: {log_path}")
        with open(log_path, encoding="utf-8", errors="replace") as fh:
            lines = fh.readlines()
            for ln in lines[-max(1, int(args.lines)) :]:
                sys.stdout.write(ln)
            sys.stdout.flush()
            if args.follow:
                try:
                    while True:
                        ln = fh.readline()
                        if ln:
                            sys.stdout.write(ln)
                            sys.stdout.flush()
                        else:
                            time.sleep(0.25)
                except KeyboardInterrupt:
                    pass
        return EXIT_OK

    if sub in ("install", "uninstall"):
        ap = _ArgParser(prog=f"kore server {sub}", description=f"{sub.title()} systemd service units for Kore.")
        ap.add_argument("target", nargs="?", default="", help="optional ssh://HOST (default: local)")
        ap.add_argument("--mode", default="personal", choices=["personal", "shared", "login-server"])
        ap.add_argument("--user", dest="svc_user", default=os.environ.get("USER", "kore"))
        ap.add_argument("--dry-run", action="store_true", help="print unit files without writing")
        args, ctx = _parse_with_globals(ap, rest, ctx)

        from kore.multihost.device_policy import render_systemd_units  # noqa: PLC0415

        binary = shutil.which("kore") or "/usr/local/bin/kore"
        units = render_systemd_units(args.mode, binary=binary, user=args.svc_user)
        unit_dir = (
            os.path.expanduser("~/.config/systemd/user")
            if args.mode == "personal"
            else "/etc/systemd/system"
        )
        written: list[str] = []
        if sub == "install":
            if not args.dry_run and not args.target:
                os.makedirs(unit_dir, exist_ok=True)
                for fname, content in units.items():
                    if "/" in fname:
                        continue
                    dest = os.path.join(unit_dir, fname)
                    with open(dest, "w", encoding="utf-8") as fh:
                        fh.write(content)
                    written.append(dest)
            out = {"ok": True, "action": "install", "mode": args.mode, "unit_dir": unit_dir, "dry_run": bool(args.dry_run), "units": list(units.keys()), "written": written}
        else:
            removed: list[str] = []
            if not args.dry_run and not args.target:
                for fname in units:
                    if "/" in fname:
                        continue
                    dest = os.path.join(unit_dir, fname)
                    if os.path.isfile(dest):
                        os.unlink(dest)
                        removed.append(dest)
            out = {"ok": True, "action": "uninstall", "mode": args.mode, "unit_dir": unit_dir, "dry_run": bool(args.dry_run), "removed": removed}

        if ctx.opts.as_json:
            emit_json(out)
        else:
            sys.stdout.write(f"kore server {sub} ({args.mode}): {unit_dir} -> {', '.join(units.keys())}\n")
        return EXIT_OK

    raise UsageError(f"unknown server subcommand: {sub!r}")


# ----------------------------------------------------------------- config


def _default_config_path() -> str:
    state_home = os.path.expanduser(os.environ.get("KORE_STATE_HOME") or "~/.kore")
    for cand in ("config.jsonc", "config.json"):
        p = os.path.join(state_home, cand)
        if os.path.exists(p):
            return p
    return os.path.join(state_home, "config.jsonc")


def cmd_config(argv: Sequence[str], ctx: CliContext) -> int:
    pre_opts, rem = extract_global_flags(argv, base=ctx.opts, stop_at_positional=True)
    if pre_opts != ctx.opts:
        ctx = CliContext(pre_opts, env=ctx.env)

    if not rem or rem[0] in ("-h", "--help"):
        sys.stdout.write(
            "usage: kore config <get|set|check|reload> [options]\n\n"
            "Subcommands:\n"
            "  get [KEY]     Read server runtime configuration\n"
            "  set KEY VAL   Update a server configuration key\n"
            "  check [PATH]  Validate ~/.kore/config.jsonc, device-policy, and resume trust rules\n"
            "  reload        Ask server to reload configuration\n"
        )
        return EXIT_OK

    sub = rem[0]
    rest = list(rem[1:])

    if sub == "get":
        ap = _ArgParser(prog="kore config get", description="Read Kore server configuration.")
        ap.add_argument("key", nargs="?", default="", help="optional key to inspect")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        _, res = ctx.client.request("GET", "/api/kore/config", check=True)
        cfg = res.get("config") if isinstance(res, dict) and isinstance(res.get("config"), dict) else res
        if args.key and isinstance(cfg, dict):
            val = cfg.get(args.key)
            if ctx.opts.as_json:
                emit_json({"ok": True, "key": args.key, "value": val})
            else:
                sys.stdout.write(f"{json.dumps(val, ensure_ascii=False) if isinstance(val, (dict, list, bool)) else val}\n")
            return EXIT_OK
        if ctx.opts.as_json:
            emit_json(res if isinstance(res, dict) else {"ok": True, "config": cfg})
        else:
            emit_json(cfg)
        return EXIT_OK

    if sub == "set":
        ap = _ArgParser(prog="kore config set", description="Set a Kore server configuration key.")
        ap.add_argument("key", help="configuration key")
        ap.add_argument("value", help="configuration value (JSON or string)")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        try:
            val = json.loads(args.value)
        except ValueError:
            val = args.value
        _, res = ctx.client.request("POST", "/api/kore/config", body={"key": args.key, "value": val, args.key: val}, check=True)
        if ctx.opts.as_json:
            emit_json(res if isinstance(res, dict) else {"ok": True, "key": args.key, "value": val})
        else:
            sys.stdout.write(f"set {args.key} = {val!r}\n")
        return EXIT_OK

    if sub == "reload":
        ap = _ArgParser(prog="kore config reload", description="Reload server configuration.")
        _, ctx = _parse_with_globals(ap, rest, ctx)
        _, res = ctx.client.request("POST", "/api/kore/config", body={"action": "reload"}, check=True)
        if ctx.opts.as_json:
            emit_json(res if isinstance(res, dict) else {"ok": True, "reloaded": True})
        else:
            sys.stdout.write("config reloaded.\n")
        return EXIT_OK

    if sub == "check":
        ap = _ArgParser(prog="kore config check", description="Validate Kore config.jsonc, device policy, and trust rules.")
        ap.add_argument("path", nargs="?", default="", help="optional config.jsonc path")
        args, ctx = _parse_with_globals(ap, rest, ctx)

        from kore.multihost.device_policy import load_device_policy, strip_jsonc_comments  # noqa: PLC0415

        cfg_path = os.path.abspath(os.path.expanduser(args.path)) if args.path else _default_config_path()
        exists = os.path.isfile(cfg_path)
        errors: list[str] = []
        warnings: list[str] = []
        parsed_cfg: dict[str, Any] = {}

        if exists:
            try:
                with open(cfg_path, encoding="utf-8") as fh:
                    raw = fh.read()
                stripped = strip_jsonc_comments(raw)
                loaded = json.loads(stripped) if stripped.strip() else {}
                if not isinstance(loaded, dict):
                    errors.append(f"config root must be a JSON object in {cfg_path}")
                else:
                    parsed_cfg = loaded
            except (OSError, ValueError) as exc:
                errors.append(f"config parse error in {cfg_path}: {exc}")
        elif args.path:
            errors.append(f"config file not found: {cfg_path}")

        policy = load_device_policy()
        if policy.is_fail_closed:
            errors.append(f"device policy fail-closed: {policy.error}")

        trust_rules: list[str] = []
        try:
            from kore.protocols.osc7577 import BUILTIN_TRUST_RULES  # noqa: PLC0415
            if isinstance(BUILTIN_TRUST_RULES, dict):
                trust_rules = sorted(str(k) for k in BUILTIN_TRUST_RULES.keys())
            else:
                trust_rules = [str(getattr(r, "name", r)) for r in BUILTIN_TRUST_RULES]
        except Exception:
            pass

        ok = len(errors) == 0
        report = {
            "ok": ok,
            "path": cfg_path,
            "exists": exists,
            "keys": sorted(parsed_cfg.keys()),
            "device_policy": policy.to_dict(),
            "resume_trust_rules": trust_rules,
            "errors": errors,
            "warnings": warnings,
        }
        if ctx.opts.as_json:
            emit_json(report)
        else:
            status_word = "OK" if ok else "ERROR"
            sys.stdout.write(
                f"Config check: {status_word}\n"
                f"  Path:         {cfg_path} ({'exists' if exists else 'default/not created'})\n"
                f"  DevicePolicy: enforced={policy.enforced} fail_closed={policy.is_fail_closed}\n"
                f"  Trust rules:  {len(trust_rules)} ({', '.join(trust_rules) or 'none'})\n"
            )
            for e in errors:
                sys.stderr.write(f"  ERROR: {e}\n")
        return EXIT_OK if ok else EXIT_ERR

    raise UsageError(f"unknown config subcommand: {sub!r}")


# ----------------------------------------------------------------- terminfo


def _terminfo_paths() -> dict[str, str]:
    xdg = os.environ.get("XDG_CONFIG_HOME") or os.path.expanduser("~/.config")
    kore_cfg = os.path.join(xdg, "kore")
    return {
        "user_terminfo": os.path.expanduser("~/.terminfo"),
        "system_terminfo": "/usr/share/terminfo",
        "user_ssh_guard": os.path.join(kore_cfg, "ssh_config"),
        "system_ssh_guard": "/etc/ssh/ssh_config.d/50-kore.conf",
        "user_ssh_config": os.path.expanduser("~/.ssh/config"),
        "hosts_file": os.path.join(kore_cfg, "terminfo-hosts"),
    }


def _detect_openssh_version() -> tuple[str, tuple[int, int] | None]:
    try:
        r = subprocess.run(["ssh", "-V"], capture_output=True, text=True, timeout=5)
        raw = (r.stderr or r.stdout or "").strip()
    except Exception:
        return "", None
    m = re.search(r"OpenSSH_(\d+)\.(\d+)", raw)
    return raw, ((int(m.group(1)), int(m.group(2))) if m else None)


def _terminfo_entry_installed(term_name: str = "xterm-kore") -> bool:
    for root in (os.path.expanduser("~/.terminfo"), "/usr/share/terminfo", "/lib/terminfo"):
        if os.path.isfile(os.path.join(root, term_name[0], term_name)):
            return True
    if shutil.which("infocmp"):
        try:
            r = subprocess.run(["infocmp", term_name], capture_output=True, timeout=5)
            return r.returncode == 0
        except Exception:
            return False
    return False


def _read_terminfo_hosts(path: str) -> list[str]:
    if not os.path.isfile(path):
        return []
    try:
        with open(path, encoding="utf-8") as fh:
            return [ln.strip() for ln in fh if ln.strip() and not ln.strip().startswith("#")]
    except OSError:
        return []


def _write_terminfo_hosts(path: str, hosts: Sequence[str]) -> None:
    os.makedirs(os.path.dirname(path), exist_ok=True)
    unique = list(dict.fromkeys(h.strip() for h in hosts if h.strip()))
    with open(path, "w", encoding="utf-8") as fh:
        for h in unique:
            fh.write(h + "\n")


def cmd_terminfo(argv: Sequence[str], ctx: CliContext) -> int:
    pre_opts, rem = extract_global_flags(argv, base=ctx.opts, stop_at_positional=True)
    if pre_opts != ctx.opts:
        ctx = CliContext(pre_opts, env=ctx.env)

    if not rem or rem[0] in ("-h", "--help"):
        sys.stdout.write(
            "usage: kore terminfo <status|setup|remove|show|host> [options]\n\n"
            "Subcommands:\n"
            "  status  Check xterm-kore terminfo, OpenSSH SetEnv support, and SSH downgrade guard\n"
            "  setup   Compile xterm-kore terminfo and install OpenSSH downgrade guard\n"
            "  remove  Remove SSH downgrade guard (preserves terminfo entry for live shells)\n"
            "  show    Print raw xterm-kore terminfo source\n"
            "  host    Manage remote hosts with xterm-kore installed (install|forget|ls)\n"
        )
        return EXIT_OK

    from kore.multihost.device_policy import (  # noqa: PLC0415
        render_ssh_term_downgrade_config,
        render_xterm_kore_terminfo,
    )

    sub = rem[0]
    rest = list(rem[1:])
    paths = _terminfo_paths()

    if sub == "show":
        sys.stdout.write(render_xterm_kore_terminfo())
        return EXIT_OK

    if sub == "status":
        ap = _ArgParser(prog="kore terminfo status", description="Inspect xterm-kore terminfo and SSH guard status.")
        _, ctx = _parse_with_globals(ap, rest, ctx)
        entry_ok = _terminfo_entry_installed("xterm-kore")
        ssh_ver_str, ssh_ver = _detect_openssh_version()
        setenv_ok = bool(ssh_ver is not None and ssh_ver >= (7, 8))
        user_guard = os.path.isfile(paths["user_ssh_guard"])
        sys_guard = os.path.isfile(paths["system_ssh_guard"])
        include_present = False
        if os.path.isfile(paths["user_ssh_config"]):
            try:
                txt = open(paths["user_ssh_config"], encoding="utf-8", errors="replace").read()
                include_present = paths["user_ssh_guard"] in txt or "~/.config/kore/ssh_config" in txt
            except OSError:
                pass
        guard_ok = (user_guard and include_present) or sys_guard
        ready = entry_ok and guard_ok and setenv_ok
        effective_term = "xterm-kore" if ready else "xterm-256color"
        hosts = _read_terminfo_hosts(paths["hosts_file"])
        fix = "" if ready else "kore terminfo setup"
        report = {
            "ok": True,
            "effective_term": effective_term,
            "ready": ready,
            "terminfo_installed": entry_ok,
            "openssh_version": ssh_ver_str,
            "openssh_setenv_supported": setenv_ok,
            "user_guard_installed": user_guard and include_present,
            "system_guard_installed": sys_guard,
            "recorded_hosts": hosts,
            "conclusion": "xterm-kore active" if ready else "using xterm-256color (run `kore terminfo setup`)",
            "fix": fix,
        }
        if ctx.opts.as_json:
            emit_json(report)
        else:
            sys.stdout.write(
                f"Effective TERM:  {effective_term}\n"
                f"Terminfo entry:  {'installed' if entry_ok else 'missing'}\n"
                f"OpenSSH:         {ssh_ver_str or 'not found'} (SetEnv={'yes' if setenv_ok else 'no'})\n"
                f"SSH guard:       {'installed' if guard_ok else 'missing'}\n"
                f"Recorded hosts:  {len(hosts)}\n"
                f"Conclusion:      {report['conclusion']}\n"
            )
        return EXIT_OK

    if sub == "setup":
        ap = _ArgParser(prog="kore terminfo setup", description="Install xterm-kore terminfo and SSH downgrade guard.")
        ap.add_argument("--entry-only", action="store_true", help="compile terminfo entry only, skip SSH guard")
        ap.add_argument("--dry-run", action="store_true", help="preview actions without modifying files")
        ap.add_argument("--system", action="store_true", help="install system-wide (/usr/share/terminfo & /etc/ssh/ssh_config.d)")
        args, ctx = _parse_with_globals(ap, rest, ctx)

        ti_src = render_xterm_kore_terminfo()
        ti_dir = paths["system_terminfo"] if args.system else paths["user_terminfo"]
        guard_path = paths["system_ssh_guard"] if args.system else paths["user_ssh_guard"]
        actions: list[str] = []

        if not args.dry_run:
            tic = shutil.which("tic")
            if not tic:
                raise CliError("`tic` (ncurses) is not installed on PATH; run `kore terminfo show | tic -x -` manually")
            os.makedirs(ti_dir, exist_ok=True)
            r = subprocess.run([tic, "-x", "-o", ti_dir, "-"], input=ti_src, text=True, capture_output=True, timeout=15)
            if r.returncode != 0:
                raise CliError(f"tic failed: {(r.stderr or r.stdout).strip()}")
        actions.append(f"compile xterm-kore -> {ti_dir}")

        if not args.entry_only:
            guard_txt = render_ssh_term_downgrade_config()
            if not args.dry_run:
                os.makedirs(os.path.dirname(guard_path), exist_ok=True)
                with open(guard_path, "w", encoding="utf-8") as fh:
                    fh.write(guard_txt)
                if not args.system:
                    ssh_cfg = paths["user_ssh_config"]
                    os.makedirs(os.path.dirname(ssh_cfg), mode=0o700, exist_ok=True)
                    include_line = f"Include {guard_path}\n"
                    existing = ""
                    if os.path.isfile(ssh_cfg):
                        existing = open(ssh_cfg, encoding="utf-8", errors="replace").read()
                    if guard_path not in existing:
                        with open(ssh_cfg, "w", encoding="utf-8") as fh:
                            fh.write(include_line + existing)
            actions.append(f"install SSH guard -> {guard_path}")

        out = {"ok": True, "dry_run": bool(args.dry_run), "system": bool(args.system), "actions": actions}
        if ctx.opts.as_json:
            emit_json(out)
        else:
            for a in actions:
                sys.stdout.write(f"  {'[dry-run] ' if args.dry_run else '✓ '}{a}\n")
        return EXIT_OK

    if sub == "remove":
        ap = _ArgParser(prog="kore terminfo remove", description="Remove SSH downgrade guard (keeps terminfo entry).")
        ap.add_argument("--dry-run", action="store_true")
        ap.add_argument("--system", action="store_true")
        args, ctx = _parse_with_globals(ap, rest, ctx)

        guard_path = paths["system_ssh_guard"] if args.system else paths["user_ssh_guard"]
        removed: list[str] = []
        if os.path.isfile(guard_path):
            if not args.dry_run:
                os.unlink(guard_path)
            removed.append(guard_path)
        if not args.system and os.path.isfile(paths["user_ssh_config"]):
            raw = open(paths["user_ssh_config"], encoding="utf-8", errors="replace").read()
            new_lines = [ln for ln in raw.splitlines(keepends=True) if guard_path not in ln]
            if len(new_lines) != len(raw.splitlines(keepends=True)):
                if not args.dry_run:
                    with open(paths["user_ssh_config"], "w", encoding="utf-8") as fh:
                        fh.writelines(new_lines)
                removed.append(f"Include {guard_path}")
        out = {"ok": True, "dry_run": bool(args.dry_run), "removed": removed}
        if ctx.opts.as_json:
            emit_json(out)
        else:
            sys.stdout.write(f"removed: {', '.join(removed) or 'nothing to remove'}\n")
        return EXIT_OK

    if sub == "host":
        if not rest or rest[0] in ("-h", "--help"):
            sys.stdout.write("usage: kore terminfo host <install|forget|ls> ...\n")
            return EXIT_OK
        hsub, hrest = rest[0], rest[1:]
        if hsub in ("ls", "list"):
            ap = _ArgParser(prog="kore terminfo host ls")
            _, ctx = _parse_with_globals(ap, hrest, ctx)
            hosts = _read_terminfo_hosts(paths["hosts_file"])
            if ctx.opts.as_json:
                emit_json({"ok": True, "hosts": hosts})
            else:
                for h in hosts:
                    sys.stdout.write(f"{h}\n")
                if not hosts:
                    sys.stdout.write("No recorded terminfo hosts.\n")
            return EXIT_OK
        if hsub == "forget":
            ap = _ArgParser(prog="kore terminfo host forget")
            ap.add_argument("host", help="host to forget")
            args, ctx = _parse_with_globals(ap, hrest, ctx)
            hosts = [h for h in _read_terminfo_hosts(paths["hosts_file"]) if h != args.host]
            _write_terminfo_hosts(paths["hosts_file"], hosts)
            if ctx.opts.as_json:
                emit_json({"ok": True, "forgotten": args.host})
            else:
                sys.stdout.write(f"forgot {args.host}\n")
            return EXIT_OK
        if hsub == "install":
            ap = _ArgParser(prog="kore terminfo host install")
            ap.add_argument("destination", help="SSH destination host")
            ap.add_argument("--dry-run", action="store_true")
            ap.add_argument("ssh_opts", nargs=argparse.REMAINDER)
            args, ctx = _parse_with_globals(ap, hrest, ctx)
            ssh_extra = [x for x in args.ssh_opts if x != "--"]
            cmd = ["ssh", *ssh_extra, args.destination, "tic -x -"]
            if not args.dry_run:
                r = subprocess.run(cmd, input=render_xterm_kore_terminfo(), text=True, capture_output=True, timeout=30)
                if r.returncode != 0:
                    raise CliError(f"remote tic failed on {args.destination}: {(r.stderr or r.stdout).strip()}")
                hosts = _read_terminfo_hosts(paths["hosts_file"])
                hosts.append(args.destination)
                _write_terminfo_hosts(paths["hosts_file"], hosts)
            out = {"ok": True, "destination": args.destination, "dry_run": bool(args.dry_run), "command": cmd}
            if ctx.opts.as_json:
                emit_json(out)
            else:
                sys.stdout.write(f"installed xterm-kore on {args.destination}\n")
            return EXIT_OK
        raise UsageError(f"unknown terminfo host subcommand: {hsub!r}")

    raise UsageError(f"unknown terminfo subcommand: {sub!r}")


# ----------------------------------------------------------------- keymap


def _load_user_keybindings() -> dict[str, str]:
    cfg_path = _default_config_path()
    if not os.path.isfile(cfg_path):
        return {}
    try:
        from kore.multihost.device_policy import strip_jsonc_comments  # noqa: PLC0415

        with open(cfg_path, encoding="utf-8") as fh:
            raw = fh.read()
        stripped = strip_jsonc_comments(raw)
        loaded = json.loads(stripped) if stripped.strip() else {}
        if isinstance(loaded, dict) and isinstance(loaded.get("keybindings"), dict):
            return {str(k): str(v) for k, v in loaded["keybindings"].items()}
    except Exception:
        pass
    return {}


def cmd_keymap(argv: Sequence[str], ctx: CliContext) -> int:
    ap = _ArgParser(
        prog="kore keymap",
        description="Show default and effective workbench keybindings and key modes (offline-safe).",
    )
    ap.add_argument("--category", default="", help="filter by category, category_id, or mode")
    ap.add_argument("--platform", default="auto", choices=["auto", "mac", "linux", "win"],
                    help="target platform for default chords (auto|mac|linux|win)")
    args, ctx = _parse_with_globals(ap, argv, ctx)

    from kore.contracts.schema import DEFAULT_KEY_MODES, DEFAULT_KEYBINDINGS  # noqa: PLC0415

    plat = ("mac" if sys.platform == "darwin" else "linux") if args.platform == "auto" else args.platform
    is_mac = plat == "mac"
    cat_q = args.category.strip().lower()
    user_overrides = _load_user_keybindings()

    bindings_out: list[dict[str, Any]] = []
    for b in DEFAULT_KEYBINDINGS:
        if cat_q and (
            cat_q not in b.category.lower()
            and cat_q not in b.category_id.lower()
            and cat_q not in b.mode.lower()
        ):
            continue
        default_key = b.default_binding if is_mac else (b.non_mac_default_binding or b.default_binding)
        if b.id in user_overrides:
            eff_key = user_overrides[b.id]
            source = "config"
        else:
            eff_key = default_key
            source = "default"
        bindings_out.append({
            "id": b.id,
            "key": eff_key,
            "default_key": default_key,
            "category": b.category,
            "category_id": b.category_id,
            "label": b.label,
            "mode": b.mode,
            "allow_in_input": b.allow_in_input,
            "source": source,
        })

    modes_out: list[dict[str, Any]] = []
    for km in DEFAULT_KEY_MODES:
        if cat_q and cat_q not in km.id.lower() and cat_q not in km.label.lower() and cat_q != "modes":
            continue
        modes_out.append(km.to_dict())

    if ctx.opts.as_json:
        emit_json({
            "ok": True,
            "platform": plat,
            "count": len(bindings_out),
            "bindings": bindings_out,
            "modes": modes_out,
        })
        return EXIT_OK

    if ctx.opts.quiet:
        for b in bindings_out:
            sys.stdout.write(f"{b['key']}\t{b['id']}\n")
        return EXIT_OK

    st = _style_for_ctx(ctx)
    rows = [
        [
            st.cyan(b["key"] or "(unbound)"),
            b["id"],
            b["category"],
            b["label"],
            st.green(b["source"]) if b["source"] == "config" else st.dim(b["source"]),
        ]
        for b in bindings_out
    ]
    _emit_table(["KEY", "ACTION", "CATEGORY", "DESCRIPTION", "SOURCE"], rows, empty_message="No matching keybindings.", style=st)

    if modes_out:
        sys.stdout.write("\n" + st.bold("Modes:") + "\n")
        mode_rows: list[list[str]] = []
        for km in modes_out:
            flags_parts = []
            if km.get("exclusive"):
                flags_parts.append("exclusive")
            if km.get("once"):
                flags_parts.append("once")
            flags_str = ",".join(flags_parts) or "-"
            for mkey, mcmd in (km.get("bindings") or {}).items():
                mode_rows.append([
                    km["id"],
                    st.cyan(mkey),
                    mcmd,
                    st.dim(flags_str),
                ])
        _emit_table(["MODE", "KEY", "ACTION", "FLAGS"], mode_rows, empty_message="No key modes.", style=st)

    return EXIT_OK
