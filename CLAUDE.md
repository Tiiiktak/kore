# CLAUDE.md

**Kore 0.8.8** is a native Rust multi-node workspace multiplexer (`v2/crates/`), single-file Web workbench (`src/kore/workbench/web/`, embedded from the committed `src/kore/workbench/index.html`; `v2/web/` is frozen), and native Apple macOS/iPad/iOS client (`v2/apple/`) sharing one authoritative v2.1 control & data protocol ([v2/PROTOCOL_V2.md](v2/PROTOCOL_V2.md)). Read [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and [docs/CLI.md](docs/CLI.md) for the full design; this file is the canonical fast path for engineers and agents working in this repository.

## Canonical Global Architecture Contract (Kore 0.8.8 — Mandatory)

1. **Unified 4-Level Hierarchy (`Host Node → Session → Tab → Polymorphic Panel`)**:
   - Every surface (Rust daemon, CLI, macOS/iPad/iOS native apps, Web Onyx) MUST model the workspace identically:
     - **Level 1 — Host Node (节点)**: A Kore daemon (`node_id` / `host_id`), local `0600` UDS or remote federated/TLS/SSH/Relay host (`~/.config/kore/hosts.json`).
     - **Level 2 — Session (项目)**: A logical project/workspace container (`session:<uuid>`) owned by a Host Node.
     - **Level 3 — Tab (标签页 / Window)**: A tab (`window:<uuid>`) inside a Session containing an authoritative tiled `SplitTree` plus zero or more `Floating` layers. Tabs with ≥2 panels render stacked overlapping panel-flavor icons with dynamic focus/hover z-order.
     - **Level 4 — Polymorphic Panel (面板 / Block)**: A pane (`block:<uuid>`) inside a Tab (tiled in any arbitrary horizontal/vertical split tree, floating, or detached) dispatched polymorphically by `flavor` + optional persisted `panel_config` JSON object:
       - `terminal` (canonical `kore.terminal.shell`, creator `kore.terminal`) — PTY-backed interactive shell or coding agent (`libghostty-vt` + immortal C99 PTY shim).
       - `file` (creator `kore.file`, zero-PTY) — embedded remote file browser/preview/editor (`panel_config: {"path": "..."}`).
       - `browser` (creator `kore.browser`, zero-PTY) — embedded web browser / dev-server preview (`panel_config: {"url": "..."}`).
       - Extensible custom panels (`kore.panel.<name>` / `custom:<name>`, creator `kore.panel`, zero-PTY).
   - **Never silo `Files` or `Browser` into fullscreen top-level modes** that replace the workspace; they are first-class panels that split, float, dock, zoom, undo-close, and sync across all clients via `session.set_block_config` (`block_config_changed` + `session_view_changed`).
   - **Zero wasted PTYs**: Non-terminal panels MUST NEVER spawn shell PTYs, MUST survive daemon restarts (`reconcile_boot`), and MUST guard terminal-only RPCs (`kore.terminal.*`, `block.event`, `data.connect`) cleanly.

2. **100% Bilingual i18n Parity (`zh-Hans` + `en`)**:
   - Every user-visible string across Apple (`v2/apple/App/Resources/{zh-Hans,en}.lproj/*.strings`) and Web Onyx (`v2/web/`) MUST exist in BOTH Simplified Chinese (`zh-Hans`) and English (`en`) with 100% key parity and zero mixed-language leaks.
   - Canonical hierarchy terminology: `Host Node / 节点`, `Session / 项目`, `Tab / 标签页`, `Panel / 面板`, `Terminal / 终端`, `Files / 文件`, `Browser / 浏览器`.

3. **Zero-Keychain Local Auth & Rex-Grade UI Craft**:
   - **macOS Local Auth**: NEVER trigger macOS Keychain prompts; store local auth tokens in `0600` private files synced with `~/.config/kore/hosts.json` and use zero-token `0600` peer-UID UDS (`<runtime_dir>/daemon.sock`) locally.
   - **UI Craft & Apple HIG Motion**: Match Rex-grade density, clarity, tactile hover/press feedback, smooth spring transitions, `<16ms` optimistic local updates reconciled with authoritative daemon revisions, and Apple HIG / Liquid Glass conventions on macOS/iOS and Antigravity Onyx dark craft on Web.

4. **Modular Convergence & Verification Gates**:
   - Converge behavior into shared protocol types (`v2/crates/kore-proto/src/object_model.rs`), daemon state-machine ops (`v2/crates/kore-daemon/src/object_ops.rs`), and polymorphic panel renderers rather than ad-hoc branching.
   - Verification commands:
     - Rust workspace (zero warnings): `cd v2 && RUSTFLAGS="-D warnings" cargo test --workspace`
     - Canonical Web workbench: `cd src/kore/workbench/web && npm run lint && npm test && npm run build`, then `cmp dist/index.html ../index.html`
     - Reproducible static-musl release: `bash v2/scripts/build-release.sh`
     - Frozen Web Onyx (until unique features are ported): `cd v2/web && npm run typecheck && npm test && npm run build`
     - Apple SwiftPM + Xcode: `cd v2/apple && swift test` (+ macOS Release & iOS Simulator `xcodebuild`)
     - Secret hygiene: `python3 scripts/leakscan --staged` (never bypass `scripts/leakscan` hooks).

## Common Commands (Kore 0.8.8)

```bash
# Rust Workspace (kore-proto, kore-vt, kore-pty, kore-daemon, kore-relay, kore-cli)
cd v2 && RUSTFLAGS="-D warnings" cargo test --workspace
cd v2 && cargo build --release --bin kore

# Polymorphic Panel CLI Examples
kore open --flavor file --path /workspace
kore open --flavor browser --url http://localhost:3000 --floating
kore split --direction right --flavor browser --url http://localhost:3000
kore split --direction down --flavor terminal
kore block set-config <block_id> --path /workspace/src
kore view --all

# Web Onyx Frontend (v2/web — React + TS + Vite single-file bundle)
cd v2/web && npm run typecheck && npm test && npm run build

# Apple Native Client (v2/apple — macOS + iPad + iPhone SwiftUI + Metal/libghostty-vt)
cd v2/apple && swift test
```

## Module Map (v0.8.8)

- `v2/crates/kore-proto/` — Single source of truth for v2.1 object model (`object_model.rs`), polymorphic panel flavors & `panel_config`, `session.set_block_config`, ordered events, binary `!BBHQ` wire codec, TLS pinning, and `kore://pair`.
- `v2/crates/kore-vt/` & `v2/crates/kore-pty/` — `libghostty-vt` engine, C99 immortal PTY shim (`0600` UDS + ring buffer), `VtStore` checkpoints, OSC 7501/7577/133/9;4, and universal 3-layer Agent Skill/Hook injection (`agent_inject.rs`).
- `v2/crates/kore-daemon/` — Authoritative `ObjectModelStore` (`model_store.rs`, `object_ops.rs`), unified `/ws` + `/api/v2/call/*` RPC dispatcher (`api/rpc.rs`, `api/schema.rs`), 4-Tier `WsOutbox`, multi-host federation, and `/ws/data` tunnel/file streams.
- `v2/crates/kore-cli/` — Rex-parity & polymorphic panel CLI (`kore open|split|view|window|tab|block|panel|session|api|skill|acp|daemon|relay`).
- `v2/apple/` — Native macOS/iPad/iOS SwiftUI + Metal (`libghostty-vt`) workspace implementing `Host Node → Session → Tab → Panel` with bilingual `zh-Hans`/`en` localization and zero-Keychain `0600` auth.
- `src/kore/workbench/web/` — **canonical** Web workbench served by `kore-daemon` (embedded from committed `src/kore/workbench/index.html`; mobile Infoflow HTTP long-poll + Chrome 97 CSS downlevel).
- `v2/web/` — frozen Web Onyx workbench (bilingual i18n, PWA, profiles/pairing, ACP launcher, BrowserView telemetry source for porting); not embedded by default.

## Critical Gotchas

- **Hot local state vs. network mounts (NFS/GPFS)**: Never place `KORE_RUNTIME_DIR`, `VtStore`, PTY sockets, or `object_model.json` on NFS/GPFS.
- **Zero-PTY virtual panels on boot**: `ObjectModelStore::reconcile_boot` MUST preserve non-terminal panels (`!is_terminal_block`) across daemon restarts even though they have no local PTY shim.
- **Never commit build/runtime artifacts**: Keep `v2/target/`, `v2/Cargo.lock`, `v2/web/dist/`, and `*.token` out of commits.
- **Legacy v0.8.1 Python reference**: Legacy `src/kore/` (stdlib-only Python) remains strictly stdlib-only (`dependencies = []`) if maintained; `docs/LESSONS.md` entries must continue to resolve to real test functions (`tests/test_lessons.py`).
