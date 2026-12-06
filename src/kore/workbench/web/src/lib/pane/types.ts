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
  writable: boolean
  pane?: string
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
  writable: boolean
  window?: number
  pane?: number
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
  | { type: 'split'; id: string; dir: SplitDir; ratio: number; a: PaneSplitNode; b: PaneSplitNode }

export type RightInspectorTab = 'files' | 'preview' | 'node'
export type MainShellMode = 'workbench' | 'overview'

export interface PaneState {
  root: PaneSplitNode
  groups: Record<string, TabGroup>
  tabs: Record<string, PaneTab>
  focusedGroupId: string
  zoomedGroupId: string | null
  // Shell chrome state (persisted)
  mainMode: MainShellMode
  leftOpen: boolean
  leftWidth: number
  rightOpen: boolean
  rightWidth: number
  rightTab: RightInspectorTab
  floatingTermOpen: boolean
}
