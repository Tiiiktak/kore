"""Pure server-side WorkspaceLayout binary split-tree engine.

100% Python standard library. Mirrors `web/src/lib/pane/{types,tree,store}.ts` so
CLI commands (`kore split|focus|zoom|move|swap|resize`, `kore window ...`) can
mutate layouts atomically even with 0 browsers connected, persist to `EVENT_STORE`,
and broadcast live updates via `BROKER.publish_layout_sync(...)`.
"""
from __future__ import annotations

import copy
import math
import re
import time
from typing import Any

_TRAILING_NUM_RE = re.compile(r"(\d+)$")

_MIN_RATIO = 0.08
_MAX_RATIO = 0.92

_SPLIT_DIR_MAP: dict[str, tuple[str, str]] = {
    "right": ("row", "after"),
    "h": ("row", "after"),
    "horizontal": ("row", "after"),
    "left": ("row", "before"),
    "below": ("col", "after"),
    "down": ("col", "after"),
    "v": ("col", "after"),
    "vertical": ("col", "after"),
    "above": ("col", "before"),
    "up": ("col", "before"),
}


def _now_ms() -> int:
    return int(time.time() * 1000)


def _clamp_ratio(val: float) -> float:
    return max(_MIN_RATIO, min(_MAX_RATIO, float(val)))


def _parse_float_strict(raw: Any, name: str) -> float:
    if isinstance(raw, bool):
        raise ValueError(f"invalid {name}: boolean is not a numeric scalar")
    if not isinstance(raw, (int, float, str)):
        raise ValueError(f"invalid {name}: expected numeric scalar, got {type(raw).__name__}")
    try:
        v = float(raw)
    except (TypeError, ValueError) as exc:
        raise ValueError(f"invalid {name}: {raw!r}") from exc
    if not math.isfinite(v):
        raise ValueError(f"invalid {name}: must be finite, got {raw!r}")
    return v


def _parse_ratio(raw: Any, default: float = 0.5) -> float:
    if raw is None or raw == "":
        return default
    v = _parse_float_strict(raw, "ratio")
    if v > 1.0:
        v = v / 100.0
    return _clamp_ratio(v)


def _parse_delta(raw: Any, default: float = 0.05) -> float:
    if raw is None or raw == "":
        return default
    v = _parse_float_strict(raw, "delta")
    if abs(v) > 1.0:
        v = v / 100.0
    return v


# ------------------------------------------------------------------ Tree helpers (1:1 tree.ts)


def list_group_ids(node: dict[str, Any], acc: list[str] | None = None) -> list[str]:
    out = acc if acc is not None else []
    if not isinstance(node, dict):
        return out
    if node.get("type") == "group":
        gid = str(node.get("groupId") or "")
        if gid:
            out.append(gid)
    elif node.get("type") == "split":
        list_group_ids(node.get("a") or {}, out)
        list_group_ids(node.get("b") or {}, out)
    return out


def has_group(node: dict[str, Any], group_id: str) -> bool:
    if not isinstance(node, dict):
        return False
    if node.get("type") == "group":
        return node.get("groupId") == group_id
    if node.get("type") == "split":
        return has_group(node.get("a") or {}, group_id) or has_group(node.get("b") or {}, group_id)
    return False


def compute_group_rects(
    root: dict[str, Any],
    x: float = 0.0,
    y: float = 0.0,
    w: float = 1000.0,
    h: float = 1000.0,
    gap: float = 8.0,
    col_gap: float = 4.0,
) -> list[dict[str, Any]]:
    rects: list[dict[str, Any]] = []

    def _walk(node: dict[str, Any], nx: float, ny: float, nw: float, nh: float) -> None:
        if not isinstance(node, dict):
            return
        if node.get("type") == "group":
            rects.append({
                "groupId": str(node.get("groupId") or ""),
                "x": nx,
                "y": ny,
                "w": max(0.0, nw),
                "h": max(0.0, nh),
            })
            return
        if node.get("type") != "split":
            return
        horiz = node.get("dir") == "row"
        g = gap if horiz else col_gap
        total = nw if horiz else nh
        avail = max(0.0, total - g)
        raw_ratio = float(node.get("ratio", 0.5))
        ratio = raw_ratio if (0.05 < raw_ratio < 0.95) else 0.5
        a_sz = round(avail * ratio)
        b_sz = max(0.0, avail - a_sz)
        if horiz:
            _walk(node.get("a") or {}, nx, ny, a_sz, nh)
            _walk(node.get("b") or {}, nx + a_sz + g, ny, b_sz, nh)
        else:
            _walk(node.get("a") or {}, nx, ny, nw, a_sz)
            _walk(node.get("b") or {}, nx, ny + a_sz + g, nw, b_sz)

    _walk(root, x, y, w, h)
    return rects


def insert_group_split(
    root: dict[str, Any],
    target_group_id: str,
    split_dir: str,
    place: str,
    new_group_id: str,
    split_id: str,
    *,
    ratio: float = 0.5,
    manual_ratio: bool = False,
) -> dict[str, Any] | None:
    if not isinstance(root, dict):
        return None
    if root.get("type") == "group":
        if root.get("groupId") != target_group_id:
            return None
        existing = {"type": "group", "groupId": target_group_id}
        added = {"type": "group", "groupId": new_group_id}
        node: dict[str, Any] = {
            "type": "split",
            "id": split_id,
            "dir": split_dir,
            "ratio": _clamp_ratio(ratio),
            "a": added if place == "before" else existing,
            "b": existing if place == "before" else added,
        }
        if manual_ratio:
            node["manualRatio"] = True
        return node
    if root.get("type") == "split":
        next_a = insert_group_split(
            root.get("a") or {},
            target_group_id,
            split_dir,
            place,
            new_group_id,
            split_id,
            ratio=ratio,
            manual_ratio=manual_ratio,
        )
        if next_a is not None:
            return {**root, "a": next_a}
        next_b = insert_group_split(
            root.get("b") or {},
            target_group_id,
            split_dir,
            place,
            new_group_id,
            split_id,
            ratio=ratio,
            manual_ratio=manual_ratio,
        )
        if next_b is not None:
            return {**root, "b": next_b}
    return None


def remove_group_from_tree(root: dict[str, Any], group_id: str) -> dict[str, Any] | None:
    if not isinstance(root, dict):
        return None
    if root.get("type") == "group":
        return None if root.get("groupId") == group_id else root
    if root.get("type") != "split":
        return root
    a = root.get("a") or {}
    b = root.get("b") or {}
    if a.get("type") == "group" and a.get("groupId") == group_id:
        return b
    if b.get("type") == "group" and b.get("groupId") == group_id:
        return a
    if has_group(a, group_id):
        next_a = remove_group_from_tree(a, group_id)
        return {**root, "a": next_a} if next_a is not None else b
    if has_group(b, group_id):
        next_b = remove_group_from_tree(b, group_id)
        return {**root, "b": next_b} if next_b is not None else a
    return root


def swap_groups_in_tree(root: dict[str, Any], gid_a: str, gid_b: str) -> dict[str, Any]:
    if not isinstance(root, dict):
        return root
    if root.get("type") == "group":
        gid = root.get("groupId")
        if gid == gid_a:
            return {"type": "group", "groupId": gid_b}
        if gid == gid_b:
            return {"type": "group", "groupId": gid_a}
        return root
    if root.get("type") == "split":
        return {
            **root,
            "a": swap_groups_in_tree(root.get("a") or {}, gid_a, gid_b),
            "b": swap_groups_in_tree(root.get("b") or {}, gid_a, gid_b),
        }
    return root


def count_axis_leaves(node: dict[str, Any], split_dir: str) -> int:
    if not isinstance(node, dict) or node.get("type") == "group":
        return 1
    if node.get("type") == "split" and node.get("dir") == split_dir:
        return count_axis_leaves(node.get("a") or {}, split_dir) + count_axis_leaves(
            node.get("b") or {}, split_dir
        )
    return 1


def balance_split_tree(node: dict[str, Any], *, force: bool = True) -> dict[str, Any]:
    if not isinstance(node, dict) or node.get("type") != "split":
        return node
    next_a = balance_split_tree(node.get("a") or {}, force=force)
    next_b = balance_split_tree(node.get("b") or {}, force=force)
    if not force and node.get("manualRatio") is True:
        return {**node, "a": next_a, "b": next_b}
    sdir = str(node.get("dir") or "row")
    wa = count_axis_leaves(next_a, sdir)
    wb = count_axis_leaves(next_b, sdir)
    ratio = _clamp_ratio(wa / max(1, wa + wb))
    return {
        **node,
        "ratio": ratio,
        "manualRatio": False,
        "a": next_a,
        "b": next_b,
    }


def _find_ancestor_splits(
    root: dict[str, Any],
    group_id: str,
) -> list[tuple[dict[str, Any], str]]:
    """Return path from root to *group_id* as list of (split_node, 'a'|'b')."""
    if not isinstance(root, dict):
        return []
    if root.get("type") == "group":
        return [] if root.get("groupId") == group_id else []
    if root.get("type") != "split":
        return []
    a = root.get("a") or {}
    b = root.get("b") or {}
    if has_group(a, group_id):
        return [(root, "a")] + _find_ancestor_splits(a, group_id)
    if has_group(b, group_id):
        return [(root, "b")] + _find_ancestor_splits(b, group_id)
    return []


# ------------------------------------------------------------------ Normalization & Synthesis


def _collect_max_id_num(payload: dict[str, Any]) -> int:
    max_n = 0

    def _bump(val: Any) -> None:
        nonlocal max_n
        if not isinstance(val, str):
            return
        m = _TRAILING_NUM_RE.search(val)
        if m:
            n = int(m.group(1))
            if n > max_n:
                max_n = n

    def _walk_splits(node: Any) -> None:
        if not isinstance(node, dict):
            return
        if node.get("type") == "group":
            _bump(node.get("groupId"))
        elif node.get("type") == "split":
            _bump(node.get("id"))
            _walk_splits(node.get("a"))
            _walk_splits(node.get("b"))

    wss = payload.get("workspaces")
    if isinstance(wss, dict):
        for wid, ws in wss.items():
            _bump(wid)
            if not isinstance(ws, dict):
                continue
            lay = ws.get("layout")
            if isinstance(lay, dict):
                _walk_splits(lay.get("root"))
                for gid in (lay.get("groups") or {}):
                    _bump(gid)
                for tid in (lay.get("tabs") or {}):
                    _bump(tid)
    return max_n


class _IdGen:
    def __init__(self, start: int = 0) -> None:
        self._n = max(0, int(start))

    def next(self, prefix: str) -> str:
        self._n += 1
        return f"{prefix}-{self._n}"


def _build_tab(raw: dict[str, Any] | None, tab_id: str) -> dict[str, Any] | None:
    if not isinstance(raw, dict):
        return None
    kind = str(raw.get("kind") or "").strip().lower()
    if not kind:
        if raw.get("url"):
            kind = "browser"
        elif raw.get("root"):
            kind = "files"
        elif raw.get("name") or raw.get("node_ip"):
            rt = str(raw.get("runtime") or "").strip().lower()
            kind = "chat" if rt == "structured" else "terminal"
        else:
            return None

    if kind in ("terminal", "chat"):
        node_ip = str(raw.get("node_ip") or "").strip()
        name = str(raw.get("name") or "").strip()
        if not (node_ip and name):
            return None
        tab: dict[str, Any] = {
            "id": str(raw.get("id") or tab_id),
            "kind": kind,
            "node_ip": node_ip,
            "name": name,
            "writable": raw.get("writable", True) is not False,
        }
        for k in ("label", "node", "provider", "runtime", "cwd", "block_id", "session_id", "entity_id"):
            if raw.get(k):
                tab[k] = str(raw[k])
        if tab.get("session_id") and not tab.get("entity_id"):
            tab["entity_id"] = tab["session_id"]
        elif tab.get("entity_id") and not tab.get("session_id") and str(tab["entity_id"]).startswith("session:"):
            tab["session_id"] = tab["entity_id"]
        if kind == "terminal":
            if isinstance(raw.get("window"), int):
                tab["window"] = raw["window"]
            if isinstance(raw.get("pane"), int):
                tab["pane"] = raw["pane"]
            if raw.get("ephemeral") is True:
                tab["ephemeral"] = True
        elif kind == "chat" and raw.get("pane"):
            tab["pane"] = str(raw["pane"])
        return tab

    if kind == "browser":
        tab = {
            "id": str(raw.get("id") or tab_id),
            "kind": "browser",
            "url": str(raw.get("url") or ""),
        }
        if raw.get("title"):
            tab["title"] = str(raw["title"])
        return tab

    if kind == "files":
        node_ip = str(raw.get("node_ip") or "").strip()
        root_p = str(raw.get("root") or raw.get("path") or "~").strip()
        if not node_ip:
            return None
        tab = {
            "id": str(raw.get("id") or tab_id),
            "kind": "files",
            "node_ip": node_ip,
            "root": root_p,
            "path": str(raw.get("path") or root_p),
        }
        if raw.get("nodeName"):
            tab["nodeName"] = str(raw["nodeName"])
        if raw.get("selectedFile"):
            tab["selectedFile"] = str(raw["selectedFile"])
        return tab

    if kind == "overview":
        return {"id": str(raw.get("id") or tab_id), "kind": "overview"}

    return None


def synthesize_default_layout(sessions: list[dict[str, Any]] | None = None) -> dict[str, Any]:
    """Build a canonical multi-workspace layout when EVENT_STORE has no saved layout yet."""
    now = _now_ms()
    idg = _IdGen(0)
    workspaces: dict[str, dict[str, Any]] = {}
    workspace_order: list[str] = []

    sess_list = [s for s in (sessions or []) if isinstance(s, dict) and s.get("node_ip") and s.get("name")]
    if not sess_list:
        ws_id = idg.next("ws")
        gid = idg.next("g")
        workspaces[ws_id] = {
            "id": ws_id,
            "title": "Workspace 1",
            "node_ip": "",
            "cwd": "~",
            "layout": {
                "root": {"type": "group", "groupId": gid},
                "groups": {gid: {"id": gid, "tabIds": [], "activeTabId": None}},
                "tabs": {},
                "focusedGroupId": gid,
                "zoomedGroupId": None,
            },
            "createdAt": now,
            "updatedAt": now,
        }
        workspace_order.append(ws_id)
    else:
        for idx, s in enumerate(sess_list[:32]):
            ws_id = idg.next("ws")
            gid = idg.next("g")
            tid = idg.next("t")
            rt = str(s.get("runtime") or "").strip().lower()
            tab_spec = {
                "id": tid,
                "kind": "chat" if rt == "structured" else "terminal",
                "node_ip": str(s.get("node_ip") or ""),
                "name": str(s.get("name") or ""),
                "label": str(s.get("label") or s.get("title") or s.get("name") or ""),
                "provider": str(s.get("provider") or ""),
                "runtime": rt,
                "cwd": str(s.get("cwd") or s.get("live_cwd") or "~"),
                "writable": True,
            }
            if s.get("block_id"):
                tab_spec["block_id"] = str(s["block_id"])
            if s.get("session_id"):
                tab_spec["session_id"] = str(s["session_id"])
            if s.get("entity_id"):
                tab_spec["entity_id"] = str(s["entity_id"])
            elif s.get("session_id"):
                tab_spec["entity_id"] = str(s["session_id"])
            tab = _build_tab(tab_spec, tid)
            tabs = {tid: tab} if tab else {}
            groups = {
                gid: {
                    "id": gid,
                    "tabIds": [tid] if tab else [],
                    "activeTabId": tid if tab else None,
                }
            }
            title = str(s.get("label") or s.get("title") or s.get("name") or f"Workspace {idx + 1}")
            workspaces[ws_id] = {
                "id": ws_id,
                "title": title,
                "node_ip": str(s.get("node_ip") or ""),
                "cwd": str(s.get("cwd") or s.get("live_cwd") or "~"),
                "layout": {
                    "root": {"type": "group", "groupId": gid},
                    "groups": groups,
                    "tabs": tabs,
                    "focusedGroupId": gid,
                    "zoomedGroupId": None,
                },
                "createdAt": now,
                "updatedAt": now,
            }
            workspace_order.append(ws_id)

    active_id = workspace_order[0]
    return {
        "workspaces": workspaces,
        "workspaceOrder": workspace_order,
        "activeWorkspaceId": active_id,
    }


def _normalize_layout(
    layout: dict[str, Any] | None,
    sessions: list[dict[str, Any]] | None = None,
) -> dict[str, Any]:
    """Return a deep-copied, normalized multi-workspace payload preserving extra keys."""
    if not isinstance(layout, dict) or not layout:
        return synthesize_default_layout(sessions)

    out = copy.deepcopy(layout)
    wss = out.get("workspaces")
    if not isinstance(wss, dict) or not wss:
        # Support flat single-workspace layout dict `{root, groups, tabs, focusedGroupId, zoomedGroupId}`
        if isinstance(out.get("root"), dict) and isinstance(out.get("groups"), dict):
            now = _now_ms()
            ws_id = "ws-1"
            gids = list_group_ids(out["root"])
            fgid = str(out.get("focusedGroupId") or (gids[0] if gids else "g-1"))
            zgid = out.get("zoomedGroupId")
            if zgid not in out["groups"]:
                zgid = None
            out["workspaces"] = {
                ws_id: {
                    "id": ws_id,
                    "title": "Workspace 1",
                    "node_ip": "",
                    "cwd": "~",
                    "layout": {
                        "root": out["root"],
                        "groups": out["groups"],
                        "tabs": out.get("tabs") if isinstance(out.get("tabs"), dict) else {},
                        "focusedGroupId": fgid,
                        "zoomedGroupId": zgid,
                    },
                    "createdAt": now,
                    "updatedAt": now,
                }
            }
            out["workspaceOrder"] = [ws_id]
            out["activeWorkspaceId"] = ws_id
        else:
            synth = synthesize_default_layout(sessions)
            out["workspaces"] = synth["workspaces"]
            out["workspaceOrder"] = synth["workspaceOrder"]
            out["activeWorkspaceId"] = synth["activeWorkspaceId"]
            return out

    # Filter out non-dict workspaces and ensure workspaceOrder and activeWorkspaceId are consistent
    clean_wss: dict[str, dict[str, Any]] = {
        wid: ws for wid, ws in out["workspaces"].items() if isinstance(wid, str) and isinstance(ws, dict)
    }
    out["workspaces"] = clean_wss
    raw_order = out.get("workspaceOrder")
    order: list[str] = []
    if isinstance(raw_order, list):
        for wid in raw_order:
            if isinstance(wid, str) and wid in clean_wss and wid not in order:
                order.append(wid)
    for wid in clean_wss:
        if wid not in order:
            order.append(wid)
    if not order:
        synth = synthesize_default_layout(sessions)
        out["workspaces"] = synth["workspaces"]
        out["workspaceOrder"] = synth["workspaceOrder"]
        out["activeWorkspaceId"] = synth["activeWorkspaceId"]
        return out

    out["workspaceOrder"] = order
    active_ws = out.get("activeWorkspaceId")
    if not isinstance(active_ws, str) or active_ws not in clean_wss:
        out["activeWorkspaceId"] = order[0]

    for wid in order:
        ws = clean_wss[wid]
        lay = ws.get("layout")
        if not isinstance(lay, dict) or not isinstance(lay.get("root"), dict):
            gid = f"g-{_collect_max_id_num(out) + 1}"
            ws["layout"] = {
                "root": {"type": "group", "groupId": gid},
                "groups": {gid: {"id": gid, "tabIds": [], "activeTabId": None}},
                "tabs": {},
                "focusedGroupId": gid,
                "zoomedGroupId": None,
            }
            continue
        if not isinstance(lay.get("groups"), dict):
            lay["groups"] = {}
        if not isinstance(lay.get("tabs"), dict):
            lay["tabs"] = {}
        gids = list_group_ids(lay["root"])
        if not gids:
            gid = f"g-{_collect_max_id_num(out) + 1}"
            lay["root"] = {"type": "group", "groupId": gid}
            lay["groups"][gid] = {"id": gid, "tabIds": [], "activeTabId": None}
            gids = [gid]
        for gid in gids:
            grp = lay["groups"].get(gid)
            if not isinstance(grp, dict):
                lay["groups"][gid] = {"id": gid, "tabIds": [], "activeTabId": None}
            else:
                grp.setdefault("id", gid)
                if not isinstance(grp.get("tabIds"), list):
                    grp["tabIds"] = []
                grp.setdefault("activeTabId", grp["tabIds"][0] if grp["tabIds"] else None)
        if lay.get("focusedGroupId") not in gids:
            lay["focusedGroupId"] = gids[0]
        if lay.get("zoomedGroupId") and lay["zoomedGroupId"] not in gids:
            lay["zoomedGroupId"] = None

    return out


def _merge_group_tabs_into_layout(
    dst_lay: dict[str, Any],
    grp: dict[str, Any],
    incoming_tabs: dict[str, Any],
    idg: _IdGen,
) -> None:
    """Insert `incoming_tabs` into `dst_lay['tabs']`, remapping any colliding tabIds cleanly."""
    dst_tabs = dst_lay["tabs"]
    remap: dict[str, str] = {}
    for old_tid, tab_obj in incoming_tabs.items():
        if not isinstance(tab_obj, dict):
            continue
        new_tid = old_tid
        if new_tid in dst_tabs:
            while True:
                cand = idg.next("t")
                if cand not in dst_tabs and cand not in incoming_tabs:
                    new_tid = cand
                    break
            remap[old_tid] = new_tid
        tab_copy = copy.deepcopy(tab_obj)
        tab_copy["id"] = new_tid
        dst_tabs[new_tid] = tab_copy
    if remap:
        grp["tabIds"] = [remap.get(t, t) for t in (grp.get("tabIds") or [])]
        active_tid = grp.get("activeTabId")
        if active_tid in remap:
            grp["activeTabId"] = remap[active_tid]


# ------------------------------------------------------------------ Target location helpers


def _tab_identity_tokens(tab: dict[str, Any]) -> set[str]:
    tokens: set[str] = set()
    if not isinstance(tab, dict):
        return tokens
    for k in ("id", "block_id", "session_id", "entity_id", "session_key", "name", "label"):
        val = str(tab.get(k) or "").strip()
        if val:
            tokens.add(val)
    nip = str(tab.get("node_ip") or "").strip()
    nm = str(tab.get("name") or "").strip()
    if nip and nm:
        tokens.add(f"{nip}/{nm}")
    if nm.startswith("kore-") and len(nm) > 5:
        short_nm = nm[5:]
        tokens.add(short_nm)
        if nip:
            tokens.add(f"{nip}/{short_nm}")
    return tokens


def _tab_matches_query(
    tab: dict[str, Any],
    *,
    block_id: str = "",
    tab_id: str = "",
    session_key: str = "",
    session_id: str = "",
) -> bool:
    if not isinstance(tab, dict):
        return False
    tokens = _tab_identity_tokens(tab)
    if not tokens:
        return False
    for raw_q in (tab_id, block_id, session_id, session_key):
        q = str(raw_q or "").strip()
        if not q:
            continue
        if q in tokens:
            return True
        if "/" in q:
            q_nip, q_nm = q.split("/", 1)
            if q_nm and not q_nm.startswith("kore-") and f"{q_nip}/kore-{q_nm}" in tokens:
                return True
        elif not q.startswith(("kore-", "block:", "session:", "window:")) and f"kore-{q}" in tokens:
            return True
    return False


def _locate_group(
    payload: dict[str, Any],
    *,
    group_id: str = "",
    block_id: str = "",
    tab_id: str = "",
    session_key: str = "",
    session_id: str = "",
    workspace_id: str = "",
) -> tuple[str, str] | None:
    wss = payload["workspaces"]
    order = payload["workspaceOrder"]
    active = payload["activeWorkspaceId"]

    if workspace_id and workspace_id in wss:
        search_order = [workspace_id]
    else:
        search_order = [active] + [w for w in order if w != active]

    gid_q = str(group_id or "").strip()
    bid_q = str(block_id or "").strip()
    tid_q = str(tab_id or "").strip()
    skey_q = str(session_key or "").strip()
    sid_q = str(session_id or "").strip()

    # 1. Exact group_id match (also accept group_id passed in block_id)
    for direct_gid in (gid_q, bid_q):
        if direct_gid:
            for wid in search_order:
                lay = wss[wid]["layout"]
                if direct_gid in lay["groups"]:
                    return wid, direct_gid

    # 2. Match by block_id / tab_id / session_key / session_id / polymorphic group_id
    if gid_q or bid_q or tid_q or skey_q or sid_q:
        for wid in search_order:
            lay = wss[wid]["layout"]
            tabs = lay["tabs"]
            for gid in list_group_ids(lay["root"]):
                grp = lay["groups"].get(gid) or {}
                for tid in grp.get("tabIds") or []:
                    tab = tabs.get(tid) or {}
                    if _tab_matches_query(
                        tab,
                        block_id=bid_q or gid_q,
                        tab_id=tid_q,
                        session_key=skey_q or gid_q,
                        session_id=sid_q,
                    ):
                        return wid, gid
    return None


def _locate_workspace(
    payload: dict[str, Any],
    *,
    workspace_id: str = "",
    index: Any = None,
    label: str = "",
) -> str | None:
    wss = payload["workspaces"]
    order = payload["workspaceOrder"]

    if workspace_id:
        if workspace_id in wss:
            return workspace_id
        # Allow matching by title/label if passed in workspace_id
        for wid in order:
            if str(wss[wid].get("title") or "").strip().lower() == workspace_id.strip().lower():
                return wid
        return None

    if index is not None and index != "":
        try:
            idx_i = int(index)
        except (TypeError, ValueError):
            return None
        if 1 <= idx_i <= len(order):
            return order[idx_i - 1]
        return None

    if label:
        want = label.strip().lower()
        for wid in order:
            if str(wss[wid].get("title") or "").strip().lower() == want:
                return wid
        return None

    return payload["activeWorkspaceId"]


def _active_tab_of_group(ws_layout: dict[str, Any], gid: str) -> str:
    grp = ws_layout["groups"].get(gid) or {}
    return str(grp.get("activeTabId") or "")


def _directional_neighbor(
    root: dict[str, Any],
    from_gid: str,
    direction: str,
    *,
    wrap: bool = True,
) -> str | None:
    rects = compute_group_rects(root, 0.0, 0.0, 1000.0, 1000.0)
    cur = next((r for r in rects if r["groupId"] == from_gid), None)
    if cur is None or len(rects) <= 1:
        return None

    cx = cur["x"] + cur["w"] / 2.0
    cy = cur["y"] + cur["h"] / 2.0
    eps = 1.0

    best_gid: str | None = None
    best_score: tuple[float, float, float] | None = None

    for r in rects:
        if r["groupId"] == from_gid:
            continue
        rx = r["x"] + r["w"] / 2.0
        ry = r["y"] + r["h"] / 2.0
        if direction == "left":
            if rx >= cx - eps:
                continue
            primary = max(0.0, cur["x"] - (r["x"] + r["w"]))
            overlap = max(0.0, min(cur["y"] + cur["h"], r["y"] + r["h"]) - max(cur["y"], r["y"]))
            secondary = abs(ry - cy)
        elif direction == "right":
            if rx <= cx + eps:
                continue
            primary = max(0.0, r["x"] - (cur["x"] + cur["w"]))
            overlap = max(0.0, min(cur["y"] + cur["h"], r["y"] + r["h"]) - max(cur["y"], r["y"]))
            secondary = abs(ry - cy)
        elif direction == "up":
            if ry >= cy - eps:
                continue
            primary = max(0.0, cur["y"] - (r["y"] + r["h"]))
            overlap = max(0.0, min(cur["x"] + cur["w"], r["x"] + r["w"]) - max(cur["x"], r["x"]))
            secondary = abs(rx - cx)
        elif direction == "down":
            if ry <= cy + eps:
                continue
            primary = max(0.0, r["y"] - (cur["y"] + cur["h"]))
            overlap = max(0.0, min(cur["x"] + cur["w"], r["x"] + r["w"]) - max(cur["x"], r["x"]))
            secondary = abs(rx - cx)
        else:
            return None

        # Prefer overlapping orthogonal span first, then smallest primary gap, then closest center.
        score = (0.0 if overlap > 0 else 1.0, primary, secondary)
        if best_score is None or score < best_score:
            best_score = score
            best_gid = r["groupId"]

    if best_gid is not None:
        return best_gid

    if not wrap:
        return None

    # Wrap to the opposite edge along the requested axis
    others = [r for r in rects if r["groupId"] != from_gid]
    if not others:
        return None
    if direction == "left":
        return max(others, key=lambda r: (r["x"] + r["w"] / 2.0, -abs((r["y"] + r["h"] / 2.0) - cy)))["groupId"]
    if direction == "right":
        return min(others, key=lambda r: (r["x"] + r["w"] / 2.0, abs((r["y"] + r["h"] / 2.0) - cy)))["groupId"]
    if direction == "up":
        return max(others, key=lambda r: (r["y"] + r["h"] / 2.0, -abs((r["x"] + r["w"] / 2.0) - cx)))["groupId"]
    if direction == "down":
        return min(others, key=lambda r: (r["y"] + r["h"] / 2.0, abs((r["x"] + r["w"] / 2.0) - cx)))["groupId"]
    return None


# ------------------------------------------------------------------ Public API


def apply_layout_op(
    layout: dict[str, Any] | None,
    op: str,
    params: dict[str, Any] | None = None,
    sessions: list[dict[str, Any]] | None = None,
) -> tuple[dict[str, Any], dict[str, Any]]:
    """Apply a pure layout tree mutation and return `(new_layout, meta)`.

    Supported ops:
      `split`, `focus`, `zoom`, `move`, `swap`, `resize`, `balance`, `close_group`,
      `window.new`, `window.close`, `window.rename`, `window.move`, `window.focus`.
    """
    p = dict(params) if isinstance(params, dict) else {}
    norm_op = str(op or "").strip().lower()
    alias_map = {
        "close.group": "close_group",
        "group.close": "close_group",
        "close": "close_group",
        "new_workspace": "window.new",
        "workspace.new": "window.new",
        "close_workspace": "window.close",
        "workspace.close": "window.close",
        "rename_workspace": "window.rename",
        "workspace.rename": "window.rename",
        "move_workspace": "window.move",
        "workspace.move": "window.move",
        "select_workspace": "window.focus",
        "workspace.focus": "window.focus",
        "workspace.select": "window.focus",
    }
    norm_op = alias_map.get(norm_op, norm_op)

    state = _normalize_layout(layout, sessions)
    idg = _IdGen(_collect_max_id_num(state))
    now = _now_ms()

    def _result(
        ws_id: str,
        gid: str,
        tid: str,
        *,
        changed: bool,
    ) -> tuple[dict[str, Any], dict[str, Any]]:
        active_id = state["activeWorkspaceId"]
        active_lay = state["workspaces"][active_id]["layout"]
        meta = {
            "active_workspace_id": active_id,
            "focused_group_id": active_lay["focusedGroupId"],
            "zoomed_group_id": active_lay.get("zoomedGroupId"),
            "group_id": gid,
            "tab_id": tid,
            "workspace_id": ws_id,
            "changed": bool(changed),
        }
        return state, meta

    # ---- split ----
    if norm_op == "split":
        raw_dir = str(p.get("direction") or p.get("dir") or "right").strip().lower()
        if raw_dir not in _SPLIT_DIR_MAP:
            raise ValueError(f"unsupported split direction: {raw_dir!r}")
        split_dir, place = _SPLIT_DIR_MAP[raw_dir]
        has_custom_ratio = p.get("ratio") is not None and p.get("ratio") != ""
        ratio = _parse_ratio(p.get("ratio"), 0.5)

        anchor_loc = _locate_group(
            state,
            group_id=str(p.get("anchor_group_id") or p.get("group_id") or ""),
            block_id=str(p.get("anchor_block_id") or p.get("block_id") or ""),
            session_key=str(p.get("anchor_session_key") or p.get("anchor_session") or p.get("session_key") or ""),
            session_id=str(p.get("anchor_session_id") or ""),
            workspace_id=str(p.get("workspace_id") or ""),
        )
        if anchor_loc is None:
            has_explicit_anchor = bool(
                p.get("anchor_group_id")
                or p.get("group_id")
                or p.get("anchor_block_id")
                or p.get("block_id")
                or p.get("anchor_session_key")
                or p.get("anchor_session")
                or p.get("anchor_session_id")
            )
            if has_explicit_anchor and not p.get("fallback_focused"):
                raise ValueError("anchor group/block not found in layout")
            ws_id = str(p.get("workspace_id") or state["activeWorkspaceId"])
            if ws_id not in state["workspaces"]:
                raise ValueError(f"workspace not found: {ws_id!r}")
            anchor_gid = state["workspaces"][ws_id]["layout"]["focusedGroupId"]
        else:
            ws_id, anchor_gid = anchor_loc

        ws = state["workspaces"][ws_id]
        lay = ws["layout"]
        new_gid = idg.next("g")
        split_id = idg.next("s")
        new_root = insert_group_split(
            lay["root"],
            anchor_gid,
            split_dir,
            place,
            new_gid,
            split_id,
            ratio=ratio,
            manual_ratio=has_custom_ratio,
        )
        if new_root is None:
            raise ValueError(f"failed to split anchor group {anchor_gid!r}")

        tab_spec = p.get("tab") if isinstance(p.get("tab"), dict) else None
        if tab_spec is None and p.get("node_ip") and p.get("name"):
            tab_spec = {
                "kind": str(p.get("kind") or ("chat" if p.get("runtime") == "structured" else "terminal")),
                "node_ip": p["node_ip"],
                "name": p["name"],
                "label": p.get("label"),
                "provider": p.get("provider"),
                "runtime": p.get("runtime"),
                "cwd": p.get("cwd"),
                "block_id": p.get("new_block_id"),
                "session_id": p.get("new_session_id") or p.get("session_id"),
                "entity_id": p.get("entity_id") or p.get("new_session_id") or p.get("session_id"),
            }
        tid = ""
        tab_obj = _build_tab(tab_spec, idg.next("t")) if tab_spec else None
        if tab_obj is not None:
            tid = tab_obj["id"]
            lay["tabs"][tid] = tab_obj
            lay["groups"][new_gid] = {"id": new_gid, "tabIds": [tid], "activeTabId": tid}
        else:
            lay["groups"][new_gid] = {"id": new_gid, "tabIds": [], "activeTabId": None}

        lay["root"] = new_root
        lay["zoomedGroupId"] = None
        if p.get("focus", True) is not False:
            lay["focusedGroupId"] = new_gid
            state["activeWorkspaceId"] = ws_id
        ws["updatedAt"] = now
        return _result(ws_id, new_gid, tid, changed=True)

    # ---- focus ----
    if norm_op == "focus":
        direction = str(p.get("direction") or "").strip().lower()
        wrap = p.get("wrap", True) is not False
        target_ws_id = str(p.get("workspace_id") or "")
        if target_ws_id and target_ws_id not in state["workspaces"]:
            raise ValueError(f"workspace not found: {target_ws_id!r}")

        ws_id = target_ws_id or state["activeWorkspaceId"]
        ws = state["workspaces"][ws_id]
        lay = ws["layout"]
        prev_ws = state["activeWorkspaceId"]
        prev_gid = lay["focusedGroupId"]

        if direction in ("left", "right", "up", "down"):
            nxt = _directional_neighbor(lay["root"], prev_gid, direction, wrap=wrap)
            if nxt is None:
                return _result(ws_id, prev_gid, _active_tab_of_group(lay, prev_gid), changed=False)
            lay["focusedGroupId"] = nxt
            if lay.get("zoomedGroupId") and lay["zoomedGroupId"] != nxt:
                lay["zoomedGroupId"] = None
            state["activeWorkspaceId"] = ws_id
            ws["updatedAt"] = now
            return _result(ws_id, nxt, _active_tab_of_group(lay, nxt), changed=(nxt != prev_gid or ws_id != prev_ws))

        if direction in ("next", "prev"):
            gids = list_group_ids(lay["root"])
            if len(gids) <= 1:
                return _result(ws_id, prev_gid, _active_tab_of_group(lay, prev_gid), changed=False)
            try:
                idx = gids.index(prev_gid)
            except ValueError:
                idx = 0
            step = 1 if direction == "next" else -1
            if wrap:
                nxt = gids[(idx + step) % len(gids)]
            else:
                nxt_i = max(0, min(len(gids) - 1, idx + step))
                nxt = gids[nxt_i]
            lay["focusedGroupId"] = nxt
            if lay.get("zoomedGroupId") and lay["zoomedGroupId"] != nxt:
                lay["zoomedGroupId"] = None
            state["activeWorkspaceId"] = ws_id
            ws["updatedAt"] = now
            return _result(ws_id, nxt, _active_tab_of_group(lay, nxt), changed=(nxt != prev_gid or ws_id != prev_ws))

        if p.get("index") is not None and p.get("index") != "":
            try:
                idx_1 = int(p["index"])
            except (TypeError, ValueError) as exc:
                raise ValueError(f"invalid focus index: {p.get('index')!r}") from exc
            gids = list_group_ids(lay["root"])
            if not (1 <= idx_1 <= len(gids)):
                raise ValueError(f"focus index {idx_1} out of range (1..{len(gids)})")
            nxt = gids[idx_1 - 1]
            lay["focusedGroupId"] = nxt
            if lay.get("zoomedGroupId") and lay["zoomedGroupId"] != nxt:
                lay["zoomedGroupId"] = None
            state["activeWorkspaceId"] = ws_id
            ws["updatedAt"] = now
            return _result(ws_id, nxt, _active_tab_of_group(lay, nxt), changed=(nxt != prev_gid or ws_id != prev_ws))

        loc = _locate_group(
            state,
            group_id=str(p.get("group_id") or p.get("target") or ""),
            block_id=str(p.get("block_id") or ""),
            tab_id=str(p.get("tab_id") or ""),
            session_key=str(p.get("session_key") or ""),
            session_id=str(p.get("session_id") or ""),
            workspace_id=target_ws_id,
        )
        if loc is None:
            raise ValueError("focus target not found in layout")
        hit_ws, hit_gid = loc
        hit_lay = state["workspaces"][hit_ws]["layout"]
        changed = (hit_ws != prev_ws) or (hit_gid != hit_lay["focusedGroupId"])
        state["activeWorkspaceId"] = hit_ws
        hit_lay["focusedGroupId"] = hit_gid
        if hit_lay.get("zoomedGroupId") and hit_lay["zoomedGroupId"] != hit_gid:
            hit_lay["zoomedGroupId"] = None
            changed = True
        if changed:
            state["workspaces"][hit_ws]["updatedAt"] = now
        return _result(hit_ws, hit_gid, _active_tab_of_group(hit_lay, hit_gid), changed=changed)

    # ---- zoom ----
    if norm_op == "zoom":
        mode = str(p.get("mode") or "toggle").strip().lower()
        if mode not in ("toggle", "on", "off"):
            raise ValueError(f"unsupported zoom mode: {mode!r}")
        loc = _locate_group(
            state,
            group_id=str(p.get("group_id") or ""),
            block_id=str(p.get("block_id") or ""),
            session_key=str(p.get("session_key") or ""),
            session_id=str(p.get("session_id") or ""),
            workspace_id=str(p.get("workspace_id") or ""),
        )
        if loc is None:
            if p.get("group_id") or p.get("block_id") or p.get("session_key") or p.get("session_id"):
                raise ValueError("zoom target not found in layout")
            ws_id = str(p.get("workspace_id") or state["activeWorkspaceId"])
            if ws_id not in state["workspaces"]:
                raise ValueError(f"workspace not found: {ws_id!r}")
            gid = state["workspaces"][ws_id]["layout"]["focusedGroupId"]
        else:
            ws_id, gid = loc

        ws = state["workspaces"][ws_id]
        lay = ws["layout"]
        prev_zoom = lay.get("zoomedGroupId")
        if mode == "on":
            new_zoom: str | None = gid
        elif mode == "off":
            new_zoom = None
        else:
            new_zoom = None if prev_zoom == gid else gid

        changed = new_zoom != prev_zoom
        lay["zoomedGroupId"] = new_zoom
        if new_zoom is not None:
            lay["focusedGroupId"] = gid
            state["activeWorkspaceId"] = ws_id
        if changed:
            ws["updatedAt"] = now
        return _result(ws_id, gid, _active_tab_of_group(lay, gid), changed=changed)

    # ---- move ----
    if norm_op == "move":
        raw_dir = str(p.get("direction") or p.get("dir") or "right").strip().lower()
        if raw_dir not in _SPLIT_DIR_MAP:
            raise ValueError(f"unsupported move direction: {raw_dir!r}")
        split_dir, place = _SPLIT_DIR_MAP[raw_dir]
        has_custom_ratio = p.get("ratio") is not None and p.get("ratio") != ""
        ratio = _parse_ratio(p.get("ratio"), 0.5)

        src_loc = _locate_group(
            state,
            group_id=str(p.get("source_group_id") or p.get("group_id") or ""),
            block_id=str(p.get("source_block_id") or p.get("block_id") or ""),
            session_key=str(p.get("source_session_key") or ""),
            session_id=str(p.get("source_session_id") or ""),
        )
        if src_loc is None:
            if (
                p.get("source_group_id")
                or p.get("source_block_id")
                or p.get("source_session_key")
                or p.get("source_session_id")
                or p.get("group_id")
                or p.get("block_id")
            ):
                raise ValueError("source group/block not found")
            src_ws_id = state["activeWorkspaceId"]
            src_gid = state["workspaces"][src_ws_id]["layout"]["focusedGroupId"]
        else:
            src_ws_id, src_gid = src_loc

        dst_loc = _locate_group(
            state,
            group_id=str(p.get("anchor_group_id") or p.get("target_group_id") or ""),
            block_id=str(p.get("anchor_block_id") or p.get("target_block_id") or ""),
            session_key=str(p.get("anchor_session_key") or p.get("target_session_key") or ""),
            session_id=str(p.get("anchor_session_id") or p.get("target_session_id") or ""),
        )
        if dst_loc is None:
            raise ValueError("anchor group/block not found for move")
        dst_ws_id, dst_gid = dst_loc

        if src_ws_id == dst_ws_id and src_gid == dst_gid:
            lay = state["workspaces"][src_ws_id]["layout"]
            return _result(src_ws_id, src_gid, _active_tab_of_group(lay, src_gid), changed=False)

        src_ws = state["workspaces"][src_ws_id]
        dst_ws = state["workspaces"][dst_ws_id]
        src_lay = src_ws["layout"]
        dst_lay = dst_ws["layout"]

        if src_ws_id == dst_ws_id:
            stripped = remove_group_from_tree(src_lay["root"], src_gid)
            if stripped is None:
                return _result(src_ws_id, src_gid, _active_tab_of_group(src_lay, src_gid), changed=False)
            rebuilt = insert_group_split(
                stripped,
                dst_gid,
                split_dir,
                place,
                src_gid,
                idg.next("s"),
                ratio=ratio,
                manual_ratio=has_custom_ratio,
            )
            if rebuilt is None:
                raise ValueError("failed to re-insert moved group beside anchor")
            src_lay["root"] = rebuilt
            src_lay["focusedGroupId"] = src_gid
            src_lay["zoomedGroupId"] = None
            src_ws["updatedAt"] = now
            return _result(src_ws_id, src_gid, _active_tab_of_group(src_lay, src_gid), changed=True)

        # Cross-workspace move
        moved_grp = copy.deepcopy(src_lay["groups"].pop(src_gid))
        moved_tabs: dict[str, Any] = {}
        for tid in list(moved_grp.get("tabIds") or []):
            t_obj = src_lay["tabs"].pop(tid, None)
            if t_obj is not None:
                moved_tabs[tid] = t_obj

        rem_root = remove_group_from_tree(src_lay["root"], src_gid)
        if rem_root is None:
            # Source workspace had only that group: leave a fresh empty group
            fresh_gid = idg.next("g")
            src_lay["root"] = {"type": "group", "groupId": fresh_gid}
            src_lay["groups"] = {fresh_gid: {"id": fresh_gid, "tabIds": [], "activeTabId": None}}
            src_lay["focusedGroupId"] = fresh_gid
            src_lay["zoomedGroupId"] = None
        else:
            src_lay["root"] = rem_root
            rem_gids = list_group_ids(rem_root)
            if src_lay["focusedGroupId"] == src_gid:
                src_lay["focusedGroupId"] = rem_gids[0]
            if src_lay.get("zoomedGroupId") == src_gid:
                src_lay["zoomedGroupId"] = None
        src_ws["updatedAt"] = now

        new_gid = src_gid if src_gid not in dst_lay["groups"] else idg.next("g")
        moved_grp["id"] = new_gid
        _merge_group_tabs_into_layout(dst_lay, moved_grp, moved_tabs, idg)
        dst_lay["groups"][new_gid] = moved_grp
        rebuilt = insert_group_split(
            dst_lay["root"],
            dst_gid,
            split_dir,
            place,
            new_gid,
            idg.next("s"),
            ratio=ratio,
            manual_ratio=has_custom_ratio,
        )
        if rebuilt is None:
            raise ValueError("failed to insert moved group into destination workspace")
        dst_lay["root"] = rebuilt
        dst_lay["focusedGroupId"] = new_gid
        dst_lay["zoomedGroupId"] = None
        dst_ws["updatedAt"] = now
        state["activeWorkspaceId"] = dst_ws_id
        return _result(dst_ws_id, new_gid, _active_tab_of_group(dst_lay, new_gid), changed=True)

    # ---- swap ----
    if norm_op == "swap":
        loc_a = _locate_group(
            state,
            group_id=str(p.get("a_group_id") or p.get("a") or ""),
            block_id=str(p.get("a_block_id") or ""),
            session_key=str(p.get("a_session_key") or ""),
            session_id=str(p.get("a_session_id") or ""),
        )
        if loc_a is None:
            if p.get("a_group_id") or p.get("a_block_id") or p.get("a_session_key") or p.get("a_session_id") or p.get("a"):
                raise ValueError("swap target A not found")
            ws_a = state["activeWorkspaceId"]
            gid_a = state["workspaces"][ws_a]["layout"]["focusedGroupId"]
        else:
            ws_a, gid_a = loc_a

        loc_b = _locate_group(
            state,
            group_id=str(p.get("b_group_id") or p.get("b") or ""),
            block_id=str(p.get("b_block_id") or ""),
            session_key=str(p.get("b_session_key") or ""),
            session_id=str(p.get("b_session_id") or ""),
        )
        if loc_b is None:
            raise ValueError("swap target B not found")
        ws_b, gid_b = loc_b

        if ws_a == ws_b and gid_a == gid_b:
            lay = state["workspaces"][ws_a]["layout"]
            return _result(ws_a, gid_a, _active_tab_of_group(lay, gid_a), changed=False)

        lay_a = state["workspaces"][ws_a]["layout"]
        lay_b = state["workspaces"][ws_b]["layout"]
        if ws_a == ws_b:
            lay_a["root"] = swap_groups_in_tree(lay_a["root"], gid_a, gid_b)
            lay_a["zoomedGroupId"] = None
            state["workspaces"][ws_a]["updatedAt"] = now
            return _result(ws_a, gid_a, _active_tab_of_group(lay_a, gid_a), changed=True)

        # Cross-workspace swap: exchange group tab lists & tab dicts cleanly (remapping colliding tabIds)
        grp_a = lay_a["groups"][gid_a]
        grp_b = lay_b["groups"][gid_b]
        tabs_a = {tid: lay_a["tabs"].pop(tid) for tid in list(grp_a.get("tabIds") or []) if tid in lay_a["tabs"]}
        tabs_b = {tid: lay_b["tabs"].pop(tid) for tid in list(grp_b.get("tabIds") or []) if tid in lay_b["tabs"]}
        grp_a["tabIds"], grp_b["tabIds"] = list(grp_b.get("tabIds") or []), list(grp_a.get("tabIds") or [])
        grp_a["activeTabId"], grp_b["activeTabId"] = grp_b.get("activeTabId"), grp_a.get("activeTabId")
        _merge_group_tabs_into_layout(lay_a, grp_a, tabs_b, idg)
        _merge_group_tabs_into_layout(lay_b, grp_b, tabs_a, idg)
        lay_a["zoomedGroupId"] = None
        lay_b["zoomedGroupId"] = None
        state["workspaces"][ws_a]["updatedAt"] = now
        state["workspaces"][ws_b]["updatedAt"] = now
        return _result(ws_a, gid_a, _active_tab_of_group(lay_a, gid_a), changed=True)

    # ---- resize ----
    if norm_op == "resize":
        loc = _locate_group(
            state,
            group_id=str(p.get("group_id") or ""),
            block_id=str(p.get("block_id") or ""),
            session_key=str(p.get("session_key") or ""),
            session_id=str(p.get("session_id") or ""),
            workspace_id=str(p.get("workspace_id") or ""),
        )
        if loc is None:
            if p.get("group_id") or p.get("block_id") or p.get("session_key") or p.get("session_id"):
                raise ValueError("resize target not found")
            ws_id = str(p.get("workspace_id") or state["activeWorkspaceId"])
            if ws_id not in state["workspaces"]:
                raise ValueError(f"workspace not found: {ws_id!r}")
            gid = state["workspaces"][ws_id]["layout"]["focusedGroupId"]
        else:
            ws_id, gid = loc

        ws = state["workspaces"][ws_id]
        lay = ws["layout"]
        ancestors = _find_ancestor_splits(lay["root"], gid)
        if not ancestors:
            return _result(ws_id, gid, _active_tab_of_group(lay, gid), changed=False)

        direction = str(p.get("direction") or "").strip().lower()
        want_axis = ""
        if direction in ("left", "right"):
            want_axis = "row"
        elif direction in ("up", "down"):
            want_axis = "col"
        elif p.get("axis") in ("row", "col"):
            want_axis = str(p["axis"])

        chosen: tuple[dict[str, Any], str] | None = None
        if want_axis:
            for sp, side in reversed(ancestors):
                if sp.get("dir") == want_axis:
                    chosen = (sp, side)
                    break
        if chosen is None:
            chosen = ancestors[-1]

        split_node, side = chosen
        cur_ratio = float(split_node.get("ratio", 0.5))

        if p.get("ratio") is not None and p.get("ratio") != "":
            target_share = _parse_ratio(p["ratio"], 0.5)
            new_ratio = target_share if side == "a" else _clamp_ratio(1.0 - target_share)
        elif p.get("delta") is not None and p.get("delta") != "":
            delta = _parse_delta(p["delta"], 0.05)
            new_ratio = _clamp_ratio(cur_ratio + delta if side == "a" else cur_ratio - delta)
        elif direction in ("left", "right", "up", "down"):
            step = abs(_parse_delta(p.get("step"), 0.05))
            signed = step if direction in ("right", "down") else -step
            new_ratio = _clamp_ratio(cur_ratio + signed)
        else:
            raise ValueError("resize requires ratio, delta, or direction")

        changed = abs(new_ratio - cur_ratio) > 1e-6 or split_node.get("manualRatio") is not True
        split_node["ratio"] = round(new_ratio, 4)
        split_node["manualRatio"] = True
        if changed:
            ws["updatedAt"] = now
        return _result(ws_id, gid, _active_tab_of_group(lay, gid), changed=changed)

    # ---- balance ----
    if norm_op == "balance":
        ws_id = _locate_workspace(
            state,
            workspace_id=str(p.get("workspace_id") or ""),
            index=p.get("index"),
            label=str(p.get("label") or ""),
        )
        if ws_id is None:
            raise ValueError("workspace not found for balance")
        ws = state["workspaces"][ws_id]
        lay = ws["layout"]
        before = copy.deepcopy(lay["root"])
        lay["root"] = balance_split_tree(lay["root"], force=p.get("force", True) is not False)
        changed = lay["root"] != before
        if changed:
            ws["updatedAt"] = now
        fgid = lay["focusedGroupId"]
        return _result(ws_id, fgid, _active_tab_of_group(lay, fgid), changed=changed)

    # ---- close_group ----
    if norm_op == "close_group":
        loc = _locate_group(
            state,
            group_id=str(p.get("group_id") or ""),
            block_id=str(p.get("block_id") or ""),
            session_key=str(p.get("session_key") or ""),
            session_id=str(p.get("session_id") or ""),
            workspace_id=str(p.get("workspace_id") or ""),
        )
        if loc is None:
            if p.get("group_id") or p.get("block_id") or p.get("session_key") or p.get("session_id"):
                raise ValueError("group/block not found for close_group")
            ws_id = str(p.get("workspace_id") or state["activeWorkspaceId"])
            if ws_id not in state["workspaces"]:
                raise ValueError(f"workspace not found: {ws_id!r}")
            gid = state["workspaces"][ws_id]["layout"]["focusedGroupId"]
        else:
            ws_id, gid = loc

        ws = state["workspaces"][ws_id]
        lay = ws["layout"]
        gids = list_group_ids(lay["root"])
        if len(gids) <= 1:
            grp = lay["groups"][gid]
            had_tabs = bool(grp.get("tabIds"))
            for tid in list(grp.get("tabIds") or []):
                lay["tabs"].pop(tid, None)
            grp["tabIds"] = []
            grp["activeTabId"] = None
            lay["zoomedGroupId"] = None
            if had_tabs:
                ws["updatedAt"] = now
            return _result(ws_id, gid, "", changed=had_tabs)

        idx = gids.index(gid)
        removed_grp = lay["groups"].pop(gid, None)
        if isinstance(removed_grp, dict):
            for tid in list(removed_grp.get("tabIds") or []):
                lay["tabs"].pop(tid, None)
        new_root = remove_group_from_tree(lay["root"], gid)
        if new_root is None:
            raise ValueError("failed to remove group from split tree")
        lay["root"] = new_root
        rem_gids = list_group_ids(new_root)
        next_focus = rem_gids[min(idx, len(rem_gids) - 1)]
        if lay["focusedGroupId"] == gid:
            lay["focusedGroupId"] = next_focus
        if lay.get("zoomedGroupId") == gid:
            lay["zoomedGroupId"] = None
        ws["updatedAt"] = now
        fgid = lay["focusedGroupId"]
        return _result(ws_id, fgid, _active_tab_of_group(lay, fgid), changed=True)

    # ---- window.new ----
    if norm_op == "window.new":
        ws_id = idg.next("ws")
        gid = idg.next("g")
        label = str(p.get("label") or p.get("title") or "").strip() or f"Workspace {len(state['workspaceOrder']) + 1}"
        tab_spec = p.get("tab") if isinstance(p.get("tab"), dict) else None
        if tab_spec is None and p.get("node_ip") and p.get("name"):
            tab_spec = {
                "kind": str(p.get("kind") or ("chat" if p.get("runtime") == "structured" else "terminal")),
                "node_ip": p["node_ip"],
                "name": p["name"],
                "label": p.get("tab_label") or label,
                "provider": p.get("provider"),
                "runtime": p.get("runtime"),
                "cwd": p.get("cwd"),
                "block_id": p.get("block_id"),
                "session_id": p.get("session_id"),
                "entity_id": p.get("entity_id") or p.get("session_id"),
            }
        tab_obj = _build_tab(tab_spec, idg.next("t")) if tab_spec else None
        tid = tab_obj["id"] if tab_obj else ""
        tabs = {tid: tab_obj} if tab_obj else {}
        groups = {
            gid: {
                "id": gid,
                "tabIds": [tid] if tid else [],
                "activeTabId": tid if tid else None,
            }
        }
        node_ip = str(p.get("node_ip") or (tab_obj.get("node_ip") if tab_obj else "") or "")
        cwd = str(p.get("cwd") or (tab_obj.get("cwd") if tab_obj else "") or "~")
        state["workspaces"][ws_id] = {
            "id": ws_id,
            "title": label,
            "node_ip": node_ip,
            "cwd": cwd,
            "layout": {
                "root": {"type": "group", "groupId": gid},
                "groups": groups,
                "tabs": tabs,
                "focusedGroupId": gid,
                "zoomedGroupId": None,
            },
            "createdAt": now,
            "updatedAt": now,
        }
        state["workspaceOrder"].append(ws_id)
        if p.get("focus", True) is not False:
            state["activeWorkspaceId"] = ws_id
        return _result(ws_id, gid, tid, changed=True)

    # ---- window.close ----
    if norm_op == "window.close":
        ws_id = _locate_workspace(
            state,
            workspace_id=str(p.get("workspace_id") or ""),
            index=p.get("index"),
            label=str(p.get("label") or p.get("title") or ""),
        )
        if ws_id is None:
            raise ValueError("workspace not found for window.close")
        order = state["workspaceOrder"]
        if len(order) <= 1:
            raise ValueError("cannot close the last remaining workspace")
        idx = order.index(ws_id)
        order.pop(idx)
        state["workspaces"].pop(ws_id, None)
        if state["activeWorkspaceId"] == ws_id:
            state["activeWorkspaceId"] = order[min(idx, len(order) - 1)]
        cur_ws_id = state["activeWorkspaceId"]
        cur_lay = state["workspaces"][cur_ws_id]["layout"]
        fgid = cur_lay["focusedGroupId"]
        return _result(cur_ws_id, fgid, _active_tab_of_group(cur_lay, fgid), changed=True)

    # ---- window.rename ----
    if norm_op == "window.rename":
        ws_id = _locate_workspace(
            state,
            workspace_id=str(p.get("workspace_id") or ""),
            index=p.get("index"),
        )
        if ws_id is None:
            raise ValueError("workspace not found for window.rename")
        new_label = str(p.get("label") or p.get("title") or "").strip()
        if not new_label:
            raise ValueError("window.rename requires a non-empty label")
        ws = state["workspaces"][ws_id]
        changed = ws.get("title") != new_label
        ws["title"] = new_label
        if changed:
            ws["updatedAt"] = now
        fgid = ws["layout"]["focusedGroupId"]
        return _result(ws_id, fgid, _active_tab_of_group(ws["layout"], fgid), changed=changed)

    # ---- window.move ----
    if norm_op == "window.move":
        ws_id = _locate_workspace(
            state,
            workspace_id=str(p.get("workspace_id") or ""),
            label=str(p.get("label") or ""),
        )
        if ws_id is None:
            raise ValueError("workspace not found for window.move")
        order = state["workspaceOrder"]
        old_idx = order.index(ws_id)
        new_order = [w for w in order if w != ws_id]

        if p.get("before"):
            target_ws = _locate_workspace(state, workspace_id=str(p["before"]))
            if target_ws is None or target_ws not in new_order:
                raise ValueError(f"before target workspace not found: {p.get('before')!r}")
            ins_idx = new_order.index(target_ws)
        elif p.get("after"):
            target_ws = _locate_workspace(state, workspace_id=str(p["after"]))
            if target_ws is None or target_ws not in new_order:
                raise ValueError(f"after target workspace not found: {p.get('after')!r}")
            ins_idx = new_order.index(target_ws) + 1
        elif p.get("index") is not None and p.get("index") != "":
            try:
                raw_idx = int(p["index"])
            except (TypeError, ValueError) as exc:
                raise ValueError(f"invalid window.move index: {p.get('index')!r}") from exc
            # Accept 1-based positive indices (1..N) and 0 (front)
            zero_idx = 0 if raw_idx <= 1 else raw_idx - 1
            ins_idx = max(0, min(len(new_order), zero_idx))
        else:
            raise ValueError("window.move requires index, before, or after")

        new_order.insert(ins_idx, ws_id)
        changed = new_order != order
        state["workspaceOrder"] = new_order
        if changed:
            state["workspaces"][ws_id]["updatedAt"] = now
        lay = state["workspaces"][ws_id]["layout"]
        fgid = lay["focusedGroupId"]
        return _result(ws_id, fgid, _active_tab_of_group(lay, fgid), changed=changed)

    # ---- window.focus ----
    if norm_op == "window.focus":
        direction = str(p.get("direction") or "").strip().lower()
        order = state["workspaceOrder"]
        prev_ws = state["activeWorkspaceId"]
        if direction in ("next", "prev"):
            idx = order.index(prev_ws) if prev_ws in order else 0
            step = 1 if direction == "next" else -1
            ws_id = order[(idx + step) % len(order)]
        else:
            ws_id = _locate_workspace(
                state,
                workspace_id=str(p.get("workspace_id") or ""),
                index=p.get("index"),
                label=str(p.get("label") or p.get("title") or ""),
            )
        if ws_id is None:
            raise ValueError("workspace not found for window.focus")
        changed = ws_id != prev_ws
        state["activeWorkspaceId"] = ws_id
        lay = state["workspaces"][ws_id]["layout"]
        fgid = lay["focusedGroupId"]
        return _result(ws_id, fgid, _active_tab_of_group(lay, fgid), changed=changed)

    raise ValueError(f"unsupported layout op: {op!r}")
