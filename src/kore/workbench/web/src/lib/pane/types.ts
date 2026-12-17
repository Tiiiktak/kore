export type PaneTabKind = 'chat' | 'terminal' | 'browser' | 'files' | 'overview'

export interface ChatPaneTab {
  id: string
  kind: 'chat'
  node_ip: string
  name: string
  label?: string
  node?: string
  provider?: string
  runtime?: string
  chatCapable?: boolean
  writable: boolean
  pane?: string
  cwd?: string
}

export interface TerminalPaneTab {
  id: string
  kind: 'terminal'
  node_ip: string
  name: string
  label?: string
  node?: string
  provider?: string
  runtime?: string
  chatCapable?: boolean
  writable: boolean
  window?: number
  pane?: number
  ephemeral?: boolean
  cwd?: string
}

export interface BrowserPaneTab {
  id: string
  kind: 'browser'
  url: string
  title?: string
}

export interface FilesPaneTab {
  id: string
  kind: 'files'
  node_ip: string
  root: string
  path: string
  nodeName?: string
  selectedFile?: string
}

export interface OverviewPaneTab {
  id: string
  kind: 'overview'
}

export type PaneTab =
  | ChatPaneTab
  | TerminalPaneTab
  | BrowserPaneTab
  | FilesPaneTab
  | OverviewPaneTab

export type NewPaneTab =
  | Omit<ChatPaneTab, 'id'>
  | Omit<TerminalPaneTab, 'id'>
  | Omit<BrowserPaneTab, 'id'>
  | Omit<FilesPaneTab, 'id'>
  | Omit<OverviewPaneTab, 'id'>

export interface TabGroup {
  id: string
  tabIds: string[]
  activeTabId: string | null
}

export type SplitDir = 'row' | 'col'
export type SplitPlace = 'before' | 'after'
export type DropZone = 'left' | 'right' | 'top' | 'bottom' | 'center'

export type PaneSplitNode =
  | { type: 'group'; groupId: string }
  | {
      type: 'split'
      id: string
      dir: SplitDir
      ratio: number
      manualRatio?: boolean
      a: PaneSplitNode
      b: PaneSplitNode
    }

export type MainShellMode = 'workbench' | 'overview'

export type DockPosition = 'left' | 'right' | 'top' | 'bottom'
export type ChromeVisibility = 'always' | 'hover' | 'hidden'
export type LayoutDensity = 'comfortable' | 'compact'
export type FillProgramColorsMode = 'off' | 'auto' | 'always'
export type FloatingCorner = 'top-left' | 'top-right' | 'bottom-left' | 'bottom-right'

export interface FloatingPaneItem {
  id: string
  tab: PaneTab
  x: number
  y: number
  w: number
  h: number
  minimized: boolean
  corner: FloatingCorner
  zIndex: number
}

export interface WorkspaceLayout {
  root: PaneSplitNode
  groups: Record<string, TabGroup>
  tabs: Record<string, PaneTab>
  focusedGroupId: string
  zoomedGroupId: string | null
}

export interface Workspace {
  id: string
  title?: string
  node_ip: string
  cwd: string
  pinned?: boolean
  layout: WorkspaceLayout
  createdAt: number
  updatedAt: number
}

export interface PaneState {
  // Active workspace projection (kept in sync with workspaces[activeWorkspaceId].layout)
  root: PaneSplitNode
  groups: Record<string, TabGroup>
  tabs: Record<string, PaneTab>
  focusedGroupId: string
  zoomedGroupId: string | null

  // Multi-workspace registry
  workspaces: Record<string, Workspace>
  workspaceOrder: string[]
  activeWorkspaceId: string
  /** Session keys (`node_ip/name`) explicitly removed from sidebar workspaces (still visible in Overview). */
  dismissedSessions: string[]

  // Shell chrome state (persisted & synced via /api/kore/layout)
  mainMode: MainShellMode
  leftOpen: boolean
  leftWidth: number
  dockPosition: DockPosition
  chromeVisibility: ChromeVisibility
  paneHeaderVisibility: ChromeVisibility
  density: LayoutDensity
  autoBalance: boolean
  fillProgramColors: FillProgramColorsMode
  fillIncludeHeader: boolean
  floatingPanes: FloatingPaneItem[]
  pausedHosts: string[]
}
