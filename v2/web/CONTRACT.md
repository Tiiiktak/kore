# Kore v2 Native Web App (`v2/web/`) — Module Contract

All 4 workers (`web-v2-core`, `web-v2-terminal`, `web-v2-shell`, `web-v2-views`) MUST use these EXACT file paths, exported symbol names, and types so `tsc -b && vite build` passes on the first try.

- Path alias `@/*` maps to `v2/web/src/*`.
- Strict modularity: every `.ts` / `.tsx` file `<450` LOC.
- Visual tokens (defined in `src/styles/app.css`):
  - `--bg-canvas`, `--bg-rail`, `--bg-elevated`, `--bg-hover`, `--bg-selected`, `--border`, `--text`, `--text-muted`, `--brand` (`#d77757`), `--ok`, `--warn`, `--bad`, `--info`.
  - Dark theme is default (`:root`), light theme uses `html.light`.

---

## 1. `src/core/types.ts` (owned by `web-v2-core`)

Exports:
- `HostNode`: `{ node_ip: string; self?: boolean; hostname?: string; agent_started?: number; pid?: number }`
- `SessionState`: `'idle' | 'busy' | 'waiting' | 'done' | 'dormant' | 'exited'`
- `SessionBlock`: `{ name: string; node_ip: string; entity_id: string; state: SessionState; state_since?: number; writable: boolean; cwd: string; live_cwd?: string; summary?: string; title?: string; command?: string; provider?: string; detected_provider?: string; fg_process?: string; fg_pid?: number; first_prompt?: string; generated_title?: string; title_source?: string; ephemeral?: boolean; dormant?: boolean }`
- `LabelEntry`: `{ name: string; icon?: string }`
- `LabelsMap`: `{ nodes: Record<string, LabelEntry>; sessions: Record<string, LabelEntry> }`
- `RosterData`: `{ ok: boolean; sessions: SessionBlock[]; nodes: HostNode[]; prefix: string; version: string; labels: LabelsMap; stale?: boolean; fetched_at?: number; unreachable_nodes?: string[] }`
- `GpuMetric`: `{ util: number; mem_used: number; mem_total: number }`
- `NodeMetrics`: `{ load1?: number; load5?: number; load15?: number; cpus?: number; mem_total_kb?: number; mem_avail_kb?: number; disk_used_kb?: number; disk_total_kb?: number; gpus?: GpuMetric[]; kore_version?: string }`
- `ServerSplitNode`: `{ type: 'leaf'; block_id: string } | { type: 'split'; id: string; dir: 'row' | 'col'; ratio: number; a: ServerSplitNode; b: ServerSplitNode }`
- `ServerLayoutTree`: `{ revision: number; root: ServerSplitNode | null; focused_block: string | null; zoomed_block: string | null }`
- `PaneTab`:
  - `{ id: string; kind: 'terminal'; node_ip: string; name: string; entity_id?: string; cwd?: string; label?: string; provider?: string; ephemeral?: boolean }`
  - `{ id: string; kind: 'files'; node_ip: string; root: string; path: string; selectedFile?: string }`
  - `{ id: string; kind: 'browser'; node_ip?: string; url: string }`
  - `{ id: string; kind: 'overview' }`
- `UiSplitNode`: `{ type: 'pane'; paneId: string } | { type: 'split'; id: string; dir: 'row' | 'col'; ratio: number; a: UiSplitNode; b: UiSplitNode }`
- `Workspace`: `{ id: string; title?: string; node_ip: string; cwd: string; pinned?: boolean; root: UiSplitNode; panes: Record<string, PaneTab>; focusedPaneId: string; zoomedPaneId: string | null; updatedAt: number }`
- `ServerProfile`: `{ id: string; name: string; baseUrl: string; token: string; lastUsedAt: number }`
- `AppPrefs`: `{ theme: 'dark' | 'light'; fontSize: number; fontFamily: string; mobileReflow: boolean; soundEnabled: boolean; defaultNodeIp: string; defaultCwd: string; sidebarGroupBy: 'project' | 'node' }`
- `SavedProject`: `{ key: string; node_ip: string; cwd: string; alias?: string; pinned?: boolean }`
- `SyncedAppState`: `{ version: 2; workspaces: Workspace[]; activeWorkspaceId: string | null; savedProjects: SavedProject[]; prefs: AppPrefs; seenSeqs: Record<string, number>; recentDirs: Record<string, string[]> }`
- `TermCacheEntry`: `{ key: string; cols: number; rows: number; cx: number; cy: number; modeBits: number; viewportAnsi: string; scrollbackLines: number; updatedAt: number }`
- `TunnelInfo`: `{ id: string; listen_port: number; target_host: string; target_port: number; node_ip: string; active: boolean; bytes_tx: number; bytes_rx: number; created_at: number }`
- `PortInfo`: `{ port: number; bind: string; pid?: number; process?: string }`
- `FsEntry`: `{ name: string; kind: 'dir' | 'file' | 'link' | 'other'; size?: number; mtime?: number; target?: string; broken?: boolean }`
- `ActivityRecord`: `{ session_key: string; node_ip: string; name: string; id: string; state: 'blocked' | 'error' | 'done' | 'working' | 'idle'; kind?: string; progress?: number | null; app?: string; title?: string; msg?: string; priority: number; updated_at: number }`
- `ShareInfo`: `{ id: string; node_ip: string; name: string; url: string; created_at: number; expires_at?: number; revoked?: boolean }`
- `WsConnState`: `'idle' | 'connecting' | 'open' | 'reconnecting' | 'offline'`

## 2. `src/core/idb.ts` (owned by `web-v2-core`)

Exports `idb`:
- `idb.getProfiles(): Promise<ServerProfile[]>`
- `idb.saveProfile(p: ServerProfile): Promise<void>`
- `idb.deleteProfile(id: string): Promise<void>`
- `idb.getTermCache(key: string): Promise<TermCacheEntry | null>`
- `idb.putTermCache(entry: TermCacheEntry): Promise<void>`
- `idb.deleteTermCache(key: string): Promise<void>`
- `idb.getKV<T>(key: string): Promise<T | null>`
- `idb.setKV<T>(key: string, value: T): Promise<void>`
- `idb.clearAll(): Promise<void>`

## 3. `src/core/wire.ts` (owned by `web-v2-core`)

Exports:
- `WIRE_VERSION = 1`, `HEADER_SIZE = 12`
- `FTYPE_TERM_DATA = 0x01`, `FTYPE_TERM_VIEWPORT = 0x02`, `FTYPE_TERM_INPUT = 0x03`, `FTYPE_TERM_RESIZE = 0x04`, `FTYPE_TERM_RESUME_ACK = 0x05`, `FTYPE_TERM_SCROLLBACK = 0x06`, `FTYPE_TERM_SCROLLBACK_REQ = 0x07`, `FTYPE_TERM_EVENT = 0x08`, `FTYPE_PING = 0x09`
- `MODE_ALT_SCREEN = 1 << 0` .. `MODE_AUTO_WRAP = 1 << 9`, `MODE_KITTY_KEYBOARD = 1 << 10`
- `DecodedFrame`: `{ version: number; ftype: number; subId: number; seq: number; payload: Uint8Array }`
- `ViewportSnapshot`: `{ size: { cols: number; rows: number; pixel_w?: number; pixel_h?: number }; cursor: { x: number; y: number; visible: boolean; style?: number }; mode_bits: number; seq: number; scrollback_lines: number; title?: string; cwd?: string; viewport_ansi: string; scrollback_ansi?: string }`
- `ScrollbackChunk`: `{ start_line: number; total_lines: number; lines: string[] }`
- `packFrame(ftype: number, subId: number, seq: number, payload?: Uint8Array): Uint8Array`
- `unpackFrame(raw: ArrayBuffer | Uint8Array): DecodedFrame | null`
- `decodeViewportSnapshot(bytes: Uint8Array): Promise<ViewportSnapshot | null>`
- `buildViewportRestoreAnsi(vp: { cursor: { x: number; y: number; visible: boolean }; mode_bits: number; viewport_ansi: string }): string`

## 4. `src/core/api.ts` (owned by `web-v2-core`)

Exports:
- `setActiveConnection(baseUrl: string, token: string): void`
- `getActiveConnection(): { baseUrl: string; token: string }`
- `apiUrl(path: string, withTokenQuery?: boolean): string`
- `apiGet<T>(path: string): Promise<T>`
- `apiPost<T>(path: string, body?: unknown): Promise<T>`
- `apiDelete<T>(path: string): Promise<T>`
- `createBlock(opts: { node_ip?: string; name?: string; cwd?: string; provider?: string; command?: string[]; ephemeral?: boolean }): Promise<{ ok: boolean; name: string; node_ip: string; cwd: string; entity_id: string; ephemeral?: boolean; error?: string }>` (includes sync mutex + 650ms dedup + `client_request_id`!)
- `killBlock(node_ip: string, name: string): Promise<{ ok: boolean }>`
- `wakeBlock(node_ip: string, name: string): Promise<{ ok: boolean }>`
- `promoteBlock(node_ip: string, name: string): Promise<{ ok: boolean }>`
- `uploadFileToSession(file: File, node_ip: string, name: string, cwd?: string): Promise<{ remote_path: string; escaped_path: string }>`

## 5. `src/core/ws.ts` (owned by `web-v2-core`)

Exports `koreWs` singleton:
- `koreWs.configure(baseUrl: string, token: string): void`
- `koreWs.disconnect(): void`
- `koreWs.state(): WsConnState`
- `koreWs.rttMs(): number | null`
- `koreWs.onStatus(fn: (st: WsConnState, rttMs: number | null) => void): () => void`
- `koreWs.onControl(fn: (msg: Record<string, unknown>) => void): () => void`
- `koreWs.subscribe(id: string, node_ip: string, name: string, handlers: { getSinceSeq: () => number; onFrame: (f: DecodedFrame) => void; onInputAck?: (clientSeq: number) => void; onGeom?: (cols: number, rows: number) => void; onError?: (err: string) => void; onDisconnect?: () => void; onReconnect?: () => void }): number` (returns allocated `subId: number`)
- `koreWs.unsubscribe(id: string): void`
- `koreWs.sendInput(subId: number, clientSeq: number, bytes: Uint8Array): boolean`
- `koreWs.sendResize(subId: number, cols: number, rows: number, pixel_w?: number, pixel_h?: number, lease?: 'take' | 'request' | 'disown'): boolean`
- `koreWs.ownBlock(node_ip: string, name: string, action: 'take' | 'request' | 'disown', geom?: { cols: number; rows: number; pixel_w?: number; pixel_h?: number }): boolean`
- `koreWs.focusTerm(id: string): boolean`
- `koreWs.pauseTerm(id: string): boolean`
- `koreWs.resumeTerm(id: string, sinceSeq: number): boolean`
- `koreWs.requestScrollback(subId: number, beforeLine: number | null, count?: number): boolean`
- `koreWs.sendJson(obj: Record<string, unknown>): boolean`

## 6. `src/core/store.ts` (owned by `web-v2-core`)

Exports `appStore` + `useAppStore()` hook (via `useSyncExternalStore`):
- State snapshot `AppStoreSnapshot`:
  - `ready: boolean` (true once IDB bootstrap done)
  - `authenticated: boolean`
  - `authError: string | null`
  - `profiles: ServerProfile[]`
  - `activeProfileId: string | null`
  - `wsState: WsConnState`
  - `rttMs: number | null`
  - `roster: RosterData | null`
  - `sysinfo: Record<string, NodeMetrics>`
  - `activities: ActivityRecord[]`
  - `workspaces: Workspace[]`
  - `activeWorkspaceId: string | null`
  - `mainView: 'workspace' | 'overview'`
  - `savedProjects: SavedProject[]`
  - `prefs: AppPrefs`
  - `seenSeqs: Record<string, number>`
  - `recentDirs: Record<string, string[]>`
  - `sidebarWidth: number`
  - `sidebarCollapsed: boolean`
  - `mobileTab: 'projects' | 'stage' | 'overview'`
  - `nodeFilter: string | null`
  - `searchQuery: string`
  - `cloudSyncRev: number`
  - `canGoBack: boolean`
  - `canGoForward: boolean`
- Actions on `appStore`:
  - `bootstrap(): Promise<void>` (auto-ingests `?token=` -> saves profile -> strips URL via `history.replaceState` -> hydrates IDB -> connects WS + pulls roster/sysinfo/app_state!)
  - `connectProfile(baseUrl: string, token: string, name?: string): Promise<boolean>`
  - `switchProfile(id: string): Promise<boolean>`
  - `removeProfile(id: string): Promise<void>`
  - `refreshRoster(): Promise<void>`
  - `refreshSysinfo(): Promise<void>`
  - `openSession(sess: SessionBlock, opts?: { split?: 'right' | 'down'; asNewWorkspace?: boolean }): void`
  - `launchTerminal(opts?: { node_ip?: string; cwd?: string; name?: string; provider?: string; command?: string[]; split?: 'right' | 'down'; asNewWorkspace?: boolean }): Promise<boolean>`
  - `openFiles(node_ip: string, path: string, opts?: { split?: 'right' | 'down' }): void`
  - `openBrowser(url: string, opts?: { node_ip?: string; split?: 'right' | 'down' }): void`
  - `setMainView(v: 'workspace' | 'overview'): void`
  - `activateWorkspace(id: string): void`
  - `closePane(paneId: string): void`
  - `focusPane(paneId: string): void`
  - `toggleZoomPane(paneId?: string): void`
  - `setSplitRatio(splitId: string, ratio: number): void`
  - `balanceSplits(): void`
  - `applyServerLayoutTree(tree: ServerLayoutTree): void`
  - `navigateBack(): void`
  - `navigateForward(): void`
  - `setPrefs(patch: Partial<AppPrefs>): void`
  - `togglePinProject(node_ip: string, cwd: string): void`
  - `setSidebarWidth(w: number): void`
  - `toggleSidebar(): void`
  - `setMobileTab(t: 'projects' | 'stage' | 'overview'): void`
  - `setNodeFilter(ip: string | null): void`
  - `setSearchQuery(q: string): void`
  - `markSeen(sessionKey: string): void`
  - `sessionTitle(s: SessionBlock): string`
  - `nodeLabel(ip: string): string`
  - `resetLocalCache(): Promise<void>`

## 7. Component Contracts Across Workers
- `src/components/icons/BrandMark.tsx`: `export function BrandMark({ animate?, className?, ... })`
- `src/components/icons/AgentIcon.tsx`: `export function AgentIcon({ provider?: string; size?: number; className?: string })`
- `src/terminal/TerminalPane.tsx`: `export function TerminalPane({ nodeIp, name, cwd, paneId, focused, visible, mobile, reloadKey, session }: { nodeIp: string; name: string; cwd?: string; paneId: string; focused: boolean; visible: boolean; mobile: boolean; reloadKey?: number; session?: SessionBlock | null })`
- `src/components/shell/AppTopBar.tsx`: `export function AppTopBar({ mobile, onOpenPalette, onOpenHosts, onOpenSettings }: { mobile: boolean; onOpenPalette: () => void; onOpenHosts: () => void; onOpenSettings: () => void })`
- `src/components/shell/Sidebar.tsx`: `export function Sidebar({ mobile, onOpenHosts, onOpenSettings, onOpenShare }: { mobile: boolean; onOpenHosts: () => void; onOpenSettings: () => void; onOpenShare: (s: SessionBlock) => void })`
- `src/components/shell/CommandPalette.tsx`: `export function CommandPalette({ open, onClose, onOpenHosts, onOpenSettings }: { open: boolean; onClose: () => void; onOpenHosts: () => void; onOpenSettings: () => void })`
- `src/components/stage/SplitStage.tsx`: `export function SplitStage({ mobile, onOpenShare, renderFiles, renderBrowser }: { mobile: boolean; onOpenShare: (s: SessionBlock) => void; renderFiles: (tab: Extract<PaneTab, { kind: 'files' }>) => React.ReactNode; renderBrowser: (tab: Extract<PaneTab, { kind: 'browser' }>) => React.ReactNode })`
