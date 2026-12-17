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
import json
import os
import re
import shutil
import subprocess
import sys
import time
import urllib.parse
from typing import Any, Sequence

from kore.cli_runtime import (
    EXIT_ERR,
    EXIT_OK,
    CliContext,
    CliError,
    UsageError,
    emit_json,
    emit_table,
    extract_global_flags,
    short_id,
)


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
    if ctx.target_node_ip:
        params["node_ip"] = ctx.target_node_ip
    qs = ("?" + urllib.parse.urlencode(params)) if params else ""
    _, res = ctx.client.request("GET", f"/api/kore/whoami{qs}", check=True)
    if not isinstance(res, dict):
        res = {"ok": True, "server_url": ctx.client.base_url}

    if ctx.opts.as_json:
        emit_json(res)
        return EXIT_OK

    sys.stdout.write(
        f"Server:        {res.get('server_url') or ctx.client.base_url} (id={res.get('server_id') or '-'}, v{res.get('version') or '?'}, api_rev={res.get('api_revision') or '?'})\n"
        f"Node:          {res.get('target_node_ip') or res.get('local_node_ip') or '-'} ({res.get('node_label') or res.get('hostname') or '-'})\n"
        f"Principal:     {res.get('principal') or '-'}\n"
        f"In Terminal:   {'yes' if res.get('in_kore_terminal') else 'no'} (pane_known={'yes' if res.get('pane_known') else 'no'})\n"
        f"Session/Block: {res.get('session_id') or '-'} / {res.get('block_id') or '-'} ({res.get('session_key') or '-'})\n"
        f"Cluster Nodes: {res.get('cluster_nodes_online', 1)} online\n"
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
    _, sysinfo = ctx.client.request("GET", "/api/kore/sysinfo")
    _, activity = ctx.client.request("GET", "/api/kore/activity?include_idle=1")
    _, tunnels = ctx.client.request("GET", "/api/kore/tunnels")

    nodes_raw = ros.get("nodes") if isinstance(ros, dict) and isinstance(ros.get("nodes"), list) else []
    sessions_raw = ros.get("sessions") if isinstance(ros, dict) and isinstance(ros.get("sessions"), list) else []
    labels = ros.get("labels") if isinstance(ros, dict) and isinstance(ros.get("labels"), dict) else {}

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

    # Aggregate session & activity stats per node
    sess_counts: dict[str, int] = {}
    state_counts: dict[str, dict[str, int]] = {}
    for s in sessions_raw:
        if isinstance(s, dict):
            nip = str(s.get("node_ip") or "")
            sess_counts[nip] = sess_counts.get(nip, 0) + 1
    for rec in act_records:
        if isinstance(rec, dict):
            sk = str(rec.get("session_key") or "")
            nip = sk.split("/", 1)[0] if "/" in sk else str(rec.get("node_ip") or "")
            st = str(rec.get("state") or "idle").lower()
            state_counts.setdefault(nip, {})[st] = state_counts.get(nip, {}).get(st, 0) + 1

    fleet_nodes: list[dict[str, Any]] = []
    gpu_rows: list[dict[str, Any]] = []
    seen_ips: set[str] = set()

    for n in nodes_raw:
        if not isinstance(n, dict):
            continue
        nip = str(n.get("node_ip") or n.get("ip") or "")
        if not nip:
            continue
        if ctx.target_node_ip and nip != ctx.target_node_ip:
            continue
        seen_ips.add(nip)
        si = sysinfo_by_node.get(nip, {})
        gpus = si.get("gpus") if isinstance(si.get("gpus"), list) else (n.get("gpus") if isinstance(n.get("gpus"), list) else [])
        st_map = state_counts.get(nip, {})
        entry = {
            "node_ip": nip,
            "label": str(labels.get(nip) or n.get("label") or n.get("hostname") or nip),
            "status": str(n.get("status") or ("online" if n.get("online", True) else "offline")),
            "sessions": sess_counts.get(nip, 0),
            "working": st_map.get("working", 0),
            "blocked": st_map.get("blocked", 0),
            "done": st_map.get("done", 0),
            "cpu_pct": si.get("cpu_pct", si.get("cpu_percent")),
            "mem_used_gb": si.get("mem_used_gb"),
            "mem_total_gb": si.get("mem_total_gb"),
            "mem_pct": si.get("mem_pct", si.get("mem_percent")),
            "gpus": gpus,
        }
        fleet_nodes.append(entry)
        for gidx, g in enumerate(gpus):
            if isinstance(g, dict):
                gpu_rows.append({
                    "node_ip": nip,
                    "node_label": entry["label"],
                    "index": g.get("index", gidx),
                    "name": g.get("name") or "GPU",
                    "util_pct": g.get("util_pct", g.get("utilization_gpu")),
                    "mem_used_mb": g.get("mem_used_mb", g.get("memory_used_mb")),
                    "mem_total_mb": g.get("mem_total_mb", g.get("memory_total_mb")),
                    "temp_c": g.get("temp_c", g.get("temperature_c")),
                })

    summary = {
        "ok": True,
        "server_url": ctx.client.base_url,
        "nodes_count": len(fleet_nodes),
        "sessions_count": len(sessions_raw),
        "tunnels_count": len(tunnel_list),
        "nodes": fleet_nodes,
        "gpus": gpu_rows,
        "activity": act_records,
        "tunnels": tunnel_list,
    }
    if ctx.opts.as_json:
        emit_json(summary)
        return EXIT_OK

    node_rows = []
    for n in fleet_nodes:
        cpu = f"{n['cpu_pct']:.0f}%" if isinstance(n["cpu_pct"], (int, float)) else "-"
        if isinstance(n["mem_used_gb"], (int, float)) and isinstance(n["mem_total_gb"], (int, float)):
            mem = f"{n['mem_used_gb']:.1f}/{n['mem_total_gb']:.0f}G"
        elif isinstance(n["mem_pct"], (int, float)):
            mem = f"{n['mem_pct']:.0f}%"
        else:
            mem = "-"
        gpu_summary = f"{len(n['gpus'])} GPU" if n["gpus"] else "-"
        act_str = f"W:{n['working']} B:{n['blocked']} D:{n['done']}"
        node_rows.append([n["label"], n["node_ip"], n["status"], str(n["sessions"]), act_str, cpu, mem, gpu_summary])

    emit_table(["NODE", "IP", "STATE", "SESS", "AGENTS", "CPU", "MEM", "GPU"], node_rows, empty_message="No cluster nodes online.")

    if args.gpu:
        sys.stdout.write("\n")
        g_table = []
        for g in gpu_rows:
            util = f"{g['util_pct']}%" if g["util_pct"] is not None else "-"
            vram = f"{g['mem_used_mb']}/{g['mem_total_mb']} MiB" if (g["mem_used_mb"] is not None and g["mem_total_mb"] is not None) else "-"
            temp = f"{g['temp_c']}C" if g["temp_c"] is not None else "-"
            g_table.append([g["node_label"], str(g["index"]), g["name"], util, vram, temp])
        emit_table(["NODE", "IDX", "MODEL", "UTIL", "VRAM", "TEMP"], g_table, empty_message="No GPUs reported.")

    if tunnel_list:
        sys.stdout.write(f"\nActive tunnels: {len(tunnel_list)}\n")
    return EXIT_OK


# ----------------------------------------------------------------- hosts


def cmd_hosts(argv: Sequence[str], ctx: CliContext) -> int:
    # Bare `kore hosts` or `kore hosts --json` -> `list`
    if not argv or argv[0].startswith("-"):
        if argv and argv[0] in ("-h", "--help"):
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
        sub, rest = "list", list(argv)
    else:
        sub, rest = argv[0], list(argv[1:])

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
                    sys.stdout.write(f"{h.get('label') or h.get('node_ip') or ''}\n")
            return EXIT_OK
        rows = []
        for h in hosts:
            if not isinstance(h, dict):
                continue
            eps = h.get("endpoints") or ([h.get("node_ip")] if h.get("node_ip") else [])
            ep_str = ", ".join(str(e) for e in eps) if isinstance(eps, list) else str(eps)
            rows.append([
                h.get("label") or h.get("name") or "-",
                ep_str or "-",
                h.get("state") or h.get("status") or "online",
                h.get("source") or h.get("kind") or "cluster",
                short_id(str(h.get("server_id") or ""), short=ctx.opts.short) or "-",
            ])
        emit_table(["LABEL", "ENDPOINTS", "STATE", "SOURCE", "SERVER_ID"], rows, empty_message="No hosts configured.")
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
            body={"op": "check", "labels": list(args.labels), "timeout_ms": int(ctx.opts.timeout * 1000)},
            check=True,
        )
        if ctx.opts.as_json:
            emit_json(res if isinstance(res, dict) else {"ok": True})
            return EXIT_OK
        results = res.get("results") or res.get("hosts") or [] if isinstance(res, dict) else []
        rows = [
            [
                r.get("label") or r.get("node_ip") or "-",
                r.get("status") or ("reachable" if r.get("reachable") else "down"),
                r.get("endpoint") or "-",
                f"{r.get('latency_ms')}ms" if r.get("latency_ms") is not None else "-",
            ]
            for r in results
            if isinstance(r, dict)
        ]
        emit_table(["HOST", "STATUS", "ENDPOINT", "LATENCY"], rows, empty_message="No hosts checked.")
        return EXIT_OK

    if sub in ("pause", "suspend", "resume"):
        ap = _ArgParser(prog=f"kore hosts {sub}", description=f"{sub.title()} a host/worker node.")
        ap.add_argument("host", help="host label or node IP")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        op_name = "resume" if sub == "resume" else "pause"
        code, res = ctx.client.request("POST", "/api/kore/hosts", body={"op": op_name, "host": args.host, "node_ip": args.host})
        if code == 404:
            act = "resume" if sub == "resume" else "suspend"
            _, res = ctx.client.request("POST", "/api/kore/host/pause", body={"action": act, "node_ip": args.host}, check=True)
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
    if not argv or argv[0] in ("-h", "--help"):
        sys.stdout.write(
            "usage: kore node <add|join|pause|suspend|resume|upgrade|restart> [options]\n"
        )
        return EXIT_OK

    sub = argv[0]
    rest = list(argv[1:])

    if sub == "join":
        from kore import cli as cli_mod  # noqa: PLC0415
        return cli_mod._client(rest)

    if sub in ("pause", "suspend", "resume"):
        ap = _ArgParser(prog=f"kore node {sub}", description=f"{sub.title()} a worker node.")
        ap.add_argument("uri", help="node IP or host alias")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        act = "resume" if sub == "resume" else "suspend"
        _, res = ctx.client.request("POST", "/api/kore/host/pause", body={"action": act, "node_ip": args.uri.strip()}, check=True)
        if ctx.opts.as_json:
            emit_json(res if isinstance(res, dict) else {"ok": True})
        else:
            sys.stdout.write(f"node {args.uri}: {act}\n")
        return EXIT_OK

    if sub in ("upgrade", "restart"):
        ap = _ArgParser(prog=f"kore node {sub}", description=f"Trigger remote node {sub}.")
        ap.add_argument("node_ip", help="node IP or host alias")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        nip = ctx.resolve_node_alias(args.node_ip)
        _, res = ctx.client.request("POST", f"/api/kore/node/{sub}", body={"node_ip": nip}, check=True)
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

    if not argv or argv[0].startswith("-"):
        return cli_mod._server(list(argv))

    sub = argv[0]
    rest = list(argv[1:])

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
    if not argv or argv[0] in ("-h", "--help"):
        sys.stdout.write(
            "usage: kore config <get|set|check|reload> [options]\n\n"
            "Subcommands:\n"
            "  get [KEY]     Read server runtime configuration\n"
            "  set KEY VAL   Update a server configuration key\n"
            "  check [PATH]  Validate ~/.kore/config.jsonc, device-policy, and resume trust rules\n"
            "  reload        Ask server to reload configuration\n"
        )
        return EXIT_OK

    sub = argv[0]
    rest = list(argv[1:])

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
    if not argv or argv[0] in ("-h", "--help"):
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

    sub = argv[0]
    rest = list(argv[1:])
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
