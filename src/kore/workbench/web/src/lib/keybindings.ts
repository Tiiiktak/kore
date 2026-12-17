// REX-44: 3-Layer Keybinding Engine (Default < Server < User Override)
// Supports physical key codes ([KeyA], [Digit1]), multi-key Key Sequences (ctrl+b>c),
// stackable / one-shot / exclusive Key Modes (e.g. `resize`), Which-Key hints, and persistence.

import { useSyncExternalStore } from 'react'

export type KeyLayer = 'default' | 'server' | 'user'

export interface KeybindingDef {
  id: string
  label: string
  category: string
  defaultBinding: string // empty string = unbound; e.g. 'mod+k', 'ctrl+b>c', 'alt+mod+[BracketLeft]'
  nonMacDefaultBinding?: string // optional Linux/Windows default when macOS binding would conflict
  mode?: string // defaults to 'normal'
  allowInInput?: boolean
  description?: string
}

export interface KeyModeDef {
  id: string
  label: string
  exclusive?: boolean
  once?: boolean
  bindings: Record<string, string> // normalized chord -> commandId
}

export interface ResolvedBinding {
  def: KeybindingDef
  binding: string // effective binding ('' if unbound)
  source: KeyLayer
}

export interface WhichKeyHint {
  key: string
  displayKey: string
  commandId: string
  label: string
  isPrefix: boolean
}

export interface KeybindingSnapshot {
  version: number
  activeMode: KeyModeDef | null
  modeStack: KeyModeDef[]
  pendingSequence: string[]
  whichKeyHints: WhichKeyHint[]
  userOverrides: Record<string, string>
  serverOverrides: Record<string, string>
}

export interface KeyMatchResult {
  matched: boolean
  commandId?: string
  prefix?: boolean
  passthroughChord?: string
}

const USER_STORAGE_KEY = 'kore.keybindings.user.v1'
const SEQUENCE_TIMEOUT_MS = 4000

export const DEFAULT_KEYBINDINGS: KeybindingDef[] = [
  // Palette & Navigation
  { id: 'palette.open', label: '命令面板', category: '命令与检索', defaultBinding: 'mod+k', allowInInput: true },
  { id: 'palette.commands', label: '命令面板（全部命令）', category: '命令与检索', defaultBinding: 'mod+shift+p', allowInInput: true },
  { id: 'palette.go_to_anything', label: 'Go to Anything 快速跳转', category: '命令与检索', defaultBinding: 'mod+p', allowInInput: true },
  { id: 'activity.toggle', label: 'Activity Mode 跨机注意力面板', category: '命令与检索', defaultBinding: 'mod+.', allowInInput: true },
  { id: 'shortcuts.toggle', label: '快捷键说明', category: '命令与检索', defaultBinding: 'mod+/', allowInInput: true },
  {
    id: 'path.insert',
    label: 'Path Browser 插入路径',
    category: '命令与检索',
    defaultBinding: 'ctrl+mod+i',
    nonMacDefaultBinding: 'ctrl+alt+i',
    allowInInput: true,
  },
  { id: 'path.goto', label: 'Path Browser 跳转目录', category: '命令与检索', defaultBinding: 'mod+shift+g', allowInInput: true },
  { id: 'quicklook.open', label: 'Quick Look 预览文件/链接', category: '命令与检索', defaultBinding: 'mod+y', allowInInput: false },

  // Chrome & Layout
  { id: 'chrome.toggle_sidebar', label: '展开 / 折叠工作区栏', category: '界面与布局', defaultBinding: 'mod+b', allowInInput: true },
  { id: 'chrome.cycle_dock', label: '切换工具栏 4 方位停靠', category: '界面与布局', defaultBinding: 'mod+shift+s', allowInInput: true },
  { id: 'chrome.peek', label: '临时偷瞄隐藏的侧栏', category: '界面与布局', defaultBinding: 'alt+mod+t', allowInInput: true },
  { id: 'chrome.peek_header', label: '临时偷瞄隐藏的窗格顶栏', category: '界面与布局', defaultBinding: 'alt+mod+shift+t', allowInInput: true },
  { id: 'quick_terminal.toggle', label: 'Global Quick Terminal', category: '界面与布局', defaultBinding: 'mod+`', allowInInput: true },
  {
    id: 'hosts.open',
    label: '主机与隧道管理器',
    category: '界面与布局',
    defaultBinding: 'ctrl+b>h',
    nonMacDefaultBinding: 'ctrl+shift+b>h',
    allowInInput: true,
  },

  // Pane Splitting & Focus
  {
    id: 'pane.split.right',
    label: '向右分屏',
    category: '窗格与分屏',
    defaultBinding: 'mod+d',
    nonMacDefaultBinding: 'ctrl+shift+d',
    allowInInput: false,
  },
  {
    id: 'pane.split.down',
    label: '向下分屏',
    category: '窗格与分屏',
    defaultBinding: 'mod+shift+d',
    nonMacDefaultBinding: 'ctrl+alt+d',
    allowInInput: false,
  },
  { id: 'pane.split.auto', label: '智能 Best-Fit 分屏', category: '窗格与分屏', defaultBinding: 'mod+enter', allowInInput: false },
  { id: 'pane.zoom', label: '放大 / 还原当前窗格', category: '窗格与分屏', defaultBinding: 'mod+shift+enter', allowInInput: true },
  { id: 'pane.focus.left', label: '向左切换焦点窗格', category: '窗格与分屏', defaultBinding: 'alt+mod+arrowleft', allowInInput: true },
  { id: 'pane.focus.right', label: '向右切换焦点窗格', category: '窗格与分屏', defaultBinding: 'alt+mod+arrowright', allowInInput: true },
  { id: 'pane.focus.up', label: '向上切换焦点窗格', category: '窗格与分屏', defaultBinding: 'alt+mod+arrowup', allowInInput: true },
  { id: 'pane.focus.down', label: '向下切换焦点窗格', category: '窗格与分屏', defaultBinding: 'alt+mod+arrowdown', allowInInput: true },
  {
    id: 'pane.balance',
    label: '自动均分所有分屏',
    category: '窗格与分屏',
    defaultBinding: 'ctrl+b>=',
    nonMacDefaultBinding: 'ctrl+shift+b>=',
    allowInInput: true,
  },
  { id: 'pane.float', label: '将当前窗格切换为悬浮窗', category: '窗格与分屏', defaultBinding: 'alt+mod+enter', allowInInput: true },
  { id: 'pane.float.minimize', label: '最小化当前悬浮窗为角落胶囊', category: '窗格与分屏', defaultBinding: 'alt+mod+m', allowInInput: true },
  { id: 'pane.close', label: '关闭当前窗格', category: '窗格与分屏', defaultBinding: 'alt+w', allowInInput: true },
  { id: 'pane.undo_close', label: '撤销关闭（恢复活进程）', category: '窗格与分屏', defaultBinding: 'mod+shift+t', allowInInput: true },
  {
    id: 'mode.resize',
    label: '进入分屏比例调整模式 (Resize Mode)',
    category: '窗格与分屏',
    defaultBinding: 'ctrl+b>r',
    nonMacDefaultBinding: 'ctrl+shift+b>r',
    allowInInput: true,
  },

  // Navigation History & Workspace
  { id: 'nav.back', label: '焦点历史后退', category: '导航与会话', defaultBinding: 'alt+mod+[', allowInInput: true },
  { id: 'nav.forward', label: '焦点历史前进', category: '导航与会话', defaultBinding: 'alt+mod+]', allowInInput: true },
  { id: 'workspace.prev', label: '上一个工作区', category: '导航与会话', defaultBinding: 'mod+shift+[', allowInInput: true },
  { id: 'workspace.next', label: '下一个工作区', category: '导航与会话', defaultBinding: 'mod+shift+]', allowInInput: true },
  { id: 'session.toggle_mode', label: '切换对话 / 终端视图', category: '导航与会话', defaultBinding: 'mod+shift+m', allowInInput: false },
  { id: 'session.mark_unread', label: '标记当前会话为未读', category: '导航与会话', defaultBinding: 'alt+mod+u', allowInInput: true },

  // Terminal UX & Leader Key Sequences (tmux-familiar chords)
  { id: 'term.find', label: '在终端中搜索', category: '终端操作', defaultBinding: 'mod+f', allowInInput: true },
  { id: 'term.copy_mode', label: '切换 Vim Copy Mode', category: '终端操作', defaultBinding: 'mod+shift+c', allowInInput: true },
  {
    id: 'leader.new_split_right',
    label: '和弦：右侧分屏',
    category: '多键和弦 (Leader)',
    defaultBinding: 'ctrl+b>v',
    nonMacDefaultBinding: 'ctrl+shift+b>v',
    allowInInput: true,
  },
  {
    id: 'leader.new_split_down',
    label: '和弦：下方分屏',
    category: '多键和弦 (Leader)',
    defaultBinding: 'ctrl+b>s',
    nonMacDefaultBinding: 'ctrl+shift+b>s',
    allowInInput: true,
  },
  {
    id: 'leader.new_session',
    label: '和弦：新建会话',
    category: '多键和弦 (Leader)',
    defaultBinding: 'ctrl+b>c',
    nonMacDefaultBinding: 'ctrl+shift+b>c',
    allowInInput: true,
  },
  {
    id: 'leader.zoom',
    label: '和弦：缩放窗格',
    category: '多键和弦 (Leader)',
    defaultBinding: 'ctrl+b>z',
    nonMacDefaultBinding: 'ctrl+shift+b>z',
    allowInInput: true,
  },
  {
    id: 'leader.close',
    label: '和弦：关闭窗格',
    category: '多键和弦 (Leader)',
    defaultBinding: 'ctrl+b>x',
    nonMacDefaultBinding: 'ctrl+shift+b>x',
    allowInInput: true,
  },
  {
    id: 'leader.activity',
    label: '和弦：Activity Mode',
    category: '多键和弦 (Leader)',
    defaultBinding: 'ctrl+b>a',
    nonMacDefaultBinding: 'ctrl+shift+b>a',
    allowInInput: true,
  },
  {
    id: 'leader.float',
    label: '和弦：悬浮窗格',
    category: '多键和弦 (Leader)',
    defaultBinding: 'ctrl+b>f',
    nonMacDefaultBinding: 'ctrl+shift+b>f',
    allowInInput: true,
  },
]

export const RESIZE_KEY_MODE: KeyModeDef = {
  id: 'resize',
  label: 'RESIZE MODE',
  exclusive: true,
  once: false,
  bindings: {
    h: 'pane.resize.left',
    arrowleft: 'pane.resize.left',
    l: 'pane.resize.right',
    arrowright: 'pane.resize.right',
    k: 'pane.resize.up',
    arrowup: 'pane.resize.up',
    j: 'pane.resize.down',
    arrowdown: 'pane.resize.down',
    '=': 'pane.balance',
  },
}

const DEF_BY_ID = new Map<string, KeybindingDef>(DEFAULT_KEYBINDINGS.map((d) => [d.id, d]))

export function isMacPlatform(): boolean {
  if (typeof navigator === 'undefined') return true
  return /Mac|iPhone|iPad|iPod/i.test(navigator.platform || navigator.userAgent)
}

function normalizeSingleChord(raw: string): string {
  const parts = raw
    .trim()
    .split('+')
    .map((p) => p.trim())
    .filter(Boolean)
  if (parts.length === 0) return ''
  let ctrl = false
  let alt = false
  let shift = false
  let mod = false
  let meta = false
  let key = ''
  for (const part of parts) {
    const low = part.toLowerCase()
    if (low === 'ctrl' || low === 'control') ctrl = true
    else if (low === 'alt' || low === 'opt' || low === 'option') alt = true
    else if (low === 'shift') shift = true
    else if (low === 'mod') mod = true
    else if (low === 'cmd' || low === 'meta' || low === 'super') meta = true
    else if (part.startsWith('[') && part.endsWith(']')) key = part // physical key code e.g. [KeyA]
    else key = low
  }
  if (!key) return ''
  const out: string[] = []
  if (ctrl) out.push('ctrl')
  if (alt) out.push('alt')
  if (mod) out.push('mod')
  if (meta) out.push('meta')
  if (shift) out.push('shift')
  out.push(key)
  return out.join('+')
}

export function normalizeBinding(raw: string): string {
  if (!raw || !raw.trim()) return ''
  return raw
    .split('>')
    .map(normalizeSingleChord)
    .filter(Boolean)
    .join('>')
}

function resolveEventKey(e: KeyboardEvent): string {
  let logicalKey = e.key.toLowerCase()
  if (logicalKey === ' ') logicalKey = 'space'
  if (logicalKey === 'escape') logicalKey = 'escape'
  // Handle Option+key producing special glyphs on macOS by falling back to e.code
  if (e.altKey && e.code) {
    if (e.code === 'BracketLeft') logicalKey = '['
    else if (e.code === 'BracketRight') logicalKey = ']'
    else if (e.code === 'Period') logicalKey = '.'
    else if (e.code === 'Slash') logicalKey = '/'
    else if (e.code === 'Backquote') logicalKey = '`'
    else if (e.code.startsWith('Key') && e.code.length === 4) {
      logicalKey = e.code.slice(3).toLowerCase()
    } else if (e.code.startsWith('Digit') && e.code.length === 6) {
      logicalKey = e.code.slice(5)
    }
  }
  if (e.shiftKey) {
    if (e.code === 'BracketLeft') logicalKey = '['
    else if (e.code === 'BracketRight') logicalKey = ']'
    else if (e.code === 'Period') logicalKey = '.'
    else if (e.code === 'Slash') logicalKey = '/'
  }
  return logicalKey
}

/** Convert a KeyboardEvent into a normalized chord string (and optional physical code variant). */
export function eventToChords(e: KeyboardEvent): { logical: string; physical: string } | null {
  const k = e.key
  if (
    k === 'Shift' ||
    k === 'Control' ||
    k === 'Alt' ||
    k === 'Meta' ||
    k === 'CapsLock' ||
    k === 'Dead'
  ) {
    return null
  }
  const mac = isMacPlatform()
  const isMod = mac ? e.metaKey : e.ctrlKey
  const isCtrl = mac ? e.ctrlKey : false
  const isMeta = mac ? false : e.metaKey

  const mods: string[] = []
  if (isCtrl) mods.push('ctrl')
  if (e.altKey) mods.push('alt')
  if (isMod) mods.push('mod')
  if (isMeta) mods.push('meta')
  if (e.shiftKey) mods.push('shift')

  const logicalKey = resolveEventKey(e)
  const logical = [...mods, logicalKey].join('+')
  const physical = e.code ? [...mods, `[${e.code}]`].join('+') : logical
  return { logical, physical }
}

/**
 * Return all matching chord forms for a KeyboardEvent while strictly distinguishing
 * `ctrl` vs `meta`:
 * - Platform `mod` form (`mod` = Meta on macOS, Ctrl on Linux/Windows)
 * - Exact physical modifier form (`ctrl` / `meta` explicitly, so `ctrl+b` !== `meta+b`)
 */
function eventCandidates(e: KeyboardEvent): string[] {
  const base = eventToChords(e)
  if (!base) return []
  const set = new Set<string>([base.logical, base.physical])
  const exactMods: string[] = []
  if (e.ctrlKey) exactMods.push('ctrl')
  if (e.altKey) exactMods.push('alt')
  if (e.metaKey) exactMods.push('meta')
  if (e.shiftKey) exactMods.push('shift')
  const logicalKey = resolveEventKey(e)
  set.add([...exactMods, logicalKey].join('+'))
  if (e.code) {
    set.add([...exactMods, `[${e.code}]`].join('+'))
  }
  return Array.from(set)
}

export function formatChordForDisplay(chord: string): string {
  const mac = isMacPlatform()
  return chord
    .split('>')
    .map((step) =>
      step
        .split('+')
        .map((part) => {
          const low = part.toLowerCase()
          if (low === 'mod') return mac ? '⌘' : 'Ctrl'
          if (low === 'meta') return mac ? '⌘' : 'Super'
          if (low === 'ctrl') return mac ? '⌃' : 'Ctrl'
          if (low === 'alt') return mac ? '⌥' : 'Alt'
          if (low === 'shift') return mac ? '⇧' : 'Shift'
          if (low === 'enter') return '↵'
          if (low === 'arrowleft') return '←'
          if (low === 'arrowright') return '→'
          if (low === 'arrowup') return '↑'
          if (low === 'arrowdown') return '↓'
          if (low === 'escape') return 'Esc'
          if (part.startsWith('[') && part.endsWith(']')) {
            return part.slice(1, -1).replace(/^Key|^Digit/, '')
          }
          return part.length === 1 ? part.toUpperCase() : part
        })
        .join(mac ? '' : '+'),
    )
    .join(' › ')
}

function loadUserOverrides(): Record<string, string> {
  try {
    const raw = localStorage.getItem(USER_STORAGE_KEY)
    if (!raw) return {}
    const parsed = JSON.parse(raw)
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {}
    const out: Record<string, string> = {}
    for (const [k, v] of Object.entries(parsed)) {
      if (typeof v === 'string') out[k] = v
    }
    return out
  } catch {
    return {}
  }
}

function saveUserOverrides(map: Record<string, string>): void {
  try {
    localStorage.setItem(USER_STORAGE_KEY, JSON.stringify(map))
  } catch {
    /* ignore */
  }
}

let version = 0
let userOverrides: Record<string, string> = loadUserOverrides()
let serverOverrides: Record<string, string> = {}
let modeStack: KeyModeDef[] = []
let pendingSequence: string[] = []
let seqTimer: ReturnType<typeof setTimeout> | null = null
const listeners = new Set<() => void>()
const layoutSyncHooks = new Set<(overrides: Record<string, string>) => void>()

function clearSeqTimer(): void {
  if (seqTimer) {
    clearTimeout(seqTimer)
    seqTimer = null
  }
}

function defaultBindingForPlatform(def: KeybindingDef): string {
  // Avoid bare `ctrl+b` default leader prefix on macOS as well as Linux/Windows so
  // tmux (`Ctrl+B`) and readline (`^B`) inside terminals/inputs are never hijacked.
  if (
    def.nonMacDefaultBinding !== undefined &&
    def.nonMacDefaultBinding !== '' &&
    (!isMacPlatform() || def.defaultBinding.startsWith('ctrl+b>'))
  ) {
    return def.nonMacDefaultBinding
  }
  if (!isMacPlatform() && def.nonMacDefaultBinding !== undefined) {
    return def.nonMacDefaultBinding
  }
  return def.defaultBinding
}

function isBareCtrlChordInEditable(e: KeyboardEvent, inEditable: boolean): boolean {
  return inEditable && e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey
}

function getAllResolved(): ResolvedBinding[] {
  return DEFAULT_KEYBINDINGS.map((def) => {
    if (Object.prototype.hasOwnProperty.call(userOverrides, def.id)) {
      return { def, binding: normalizeBinding(userOverrides[def.id]), source: 'user' as KeyLayer }
    }
    if (Object.prototype.hasOwnProperty.call(serverOverrides, def.id)) {
      return { def, binding: normalizeBinding(serverOverrides[def.id]), source: 'server' as KeyLayer }
    }
    return { def, binding: normalizeBinding(defaultBindingForPlatform(def)), source: 'default' as KeyLayer }
  })
}

function computeWhichKeyHints(): WhichKeyHint[] {
  if (pendingSequence.length === 0) return []
  const prefix = pendingSequence.join('>') + '>'
  const hints: WhichKeyHint[] = []
  const seen = new Set<string>()
  for (const r of getAllResolved()) {
    if (!r.binding || !r.binding.startsWith(prefix)) continue
    const rest = r.binding.slice(prefix.length)
    const nextStep = rest.split('>')[0]
    if (!nextStep || seen.has(nextStep)) continue
    seen.add(nextStep)
    hints.push({
      key: nextStep,
      displayKey: formatChordForDisplay(nextStep),
      commandId: r.def.id,
      label: r.def.label,
      isPrefix: rest.includes('>'),
    })
  }
  return hints
}

let cachedSnapshot: KeybindingSnapshot = {
  version: 0,
  activeMode: null,
  modeStack: [],
  pendingSequence: [],
  whichKeyHints: [],
  userOverrides,
  serverOverrides,
}

function emit(): void {
  version++
  cachedSnapshot = {
    version,
    activeMode: modeStack.length > 0 ? modeStack[modeStack.length - 1] : null,
    modeStack: [...modeStack],
    pendingSequence: [...pendingSequence],
    whichKeyHints: computeWhichKeyHints(),
    userOverrides: { ...userOverrides },
    serverOverrides: { ...serverOverrides },
  }
  for (const fn of listeners) fn()
}

export const keybindingsStore = {
  subscribe(fn: () => void): () => void {
    listeners.add(fn)
    return () => listeners.delete(fn)
  },

  getSnapshot(): KeybindingSnapshot {
    return cachedSnapshot
  },

  /**
   * Effective non-default overrides to persist to `/api/kore/layout` (`server < user`).
   * Preserves remote server overrides from other browsers when this browser has empty
   * or disjoint local `userOverrides`, while keeping local `userOverrides` authoritative.
   */
  getSyncedOverrides(): Record<string, string> {
    return { ...serverOverrides, ...userOverrides }
  },

  onUserOverridesChange(fn: (overrides: Record<string, string>) => void): () => void {
    layoutSyncHooks.add(fn)
    return () => layoutSyncHooks.delete(fn)
  },

  listResolved(): ResolvedBinding[] {
    return getAllResolved()
  },

  getBindingForCommand(commandId: string): string {
    if (Object.prototype.hasOwnProperty.call(userOverrides, commandId)) {
      return normalizeBinding(userOverrides[commandId])
    }
    if (Object.prototype.hasOwnProperty.call(serverOverrides, commandId)) {
      return normalizeBinding(serverOverrides[commandId])
    }
    const def = DEF_BY_ID.get(commandId)
    return def ? normalizeBinding(defaultBindingForPlatform(def)) : ''
  },

  setServerOverrides(map: Record<string, string>): void {
    serverOverrides = { ...map }
    emit()
  },

  setUserBinding(commandId: string, rawBinding: string): void {
    const norm = normalizeBinding(rawBinding)
    userOverrides = { ...userOverrides, [commandId]: norm }
    saveUserOverrides(userOverrides)
    emit()
    for (const hook of layoutSyncHooks) hook(userOverrides)
  },

  unbindCommand(commandId: string): void {
    this.setUserBinding(commandId, '')
  },

  resetUserBinding(commandId: string): void {
    const hadUser = Object.prototype.hasOwnProperty.call(userOverrides, commandId)
    const hadServer = Object.prototype.hasOwnProperty.call(serverOverrides, commandId)
    if (!hadUser && !hadServer) return
    if (hadUser) {
      const next = { ...userOverrides }
      delete next[commandId]
      userOverrides = next
      saveUserOverrides(userOverrides)
    }
    if (hadServer) {
      const nextServer = { ...serverOverrides }
      delete nextServer[commandId]
      serverOverrides = nextServer
    }
    emit()
    for (const hook of layoutSyncHooks) hook(this.getSyncedOverrides())
  },

  resetAllUserBindings(): void {
    userOverrides = {}
    serverOverrides = {}
    saveUserOverrides(userOverrides)
    emit()
    for (const hook of layoutSyncHooks) hook(this.getSyncedOverrides())
  },

  hydrateUserOverrides(map: Record<string, string>): void {
    if (!map || typeof map !== 'object') return
    userOverrides = { ...map }
    saveUserOverrides(userOverrides)
    emit()
  },

  pushMode(mode: KeyModeDef): void {
    pendingSequence = []
    clearSeqTimer()
    modeStack = [...modeStack.filter((m) => m.id !== mode.id), mode]
    emit()
  },

  popMode(modeId?: string): void {
    if (modeStack.length === 0) return
    if (modeId) {
      modeStack = modeStack.filter((m) => m.id !== modeId)
    } else {
      modeStack = modeStack.slice(0, -1)
    }
    emit()
  },

  clearModes(): void {
    if (modeStack.length === 0) return
    modeStack = []
    emit()
  },

  cancelPendingSequence(): void {
    if (pendingSequence.length === 0) return
    pendingSequence = []
    clearSeqTimer()
    emit()
  },

  /**
   * Pure read-only predicate: returns true if `matchKeyEvent(e, inEditable)` would consume
   * this KeyboardEvent (active Key Mode, pending Key Sequence, sequence prefix, or bound command).
   * Never mutates store state or timers.
   */
  wouldMatchEvent(e: KeyboardEvent, inEditable: boolean): boolean {
    if (e.isComposing) return false

    // Escape cancels pending sequence or pops active Key Mode
    if (e.key === 'Escape' && !e.metaKey && !e.ctrlKey && !e.altKey) {
      return pendingSequence.length > 0 || modeStack.length > 0
    }

    const candidates = eventCandidates(e)
    if (candidates.length === 0) return false

    // 1. Active Key Mode (exclusive or overlay)
    const activeMode = modeStack.length > 0 ? modeStack[modeStack.length - 1] : null
    if (activeMode) {
      if (e.key === 'Enter' && !e.metaKey && !e.ctrlKey && !e.altKey) {
        return true
      }
      for (const c of candidates) {
        if (activeMode.bindings[c]) return true
      }
      if (activeMode.exclusive) return true
    }

    // 2. Continue pending Key Sequence
    if (pendingSequence.length > 0) {
      return true
    }

    // 3. Normal mode: sequence prefix starts first, then exact resolved binding
    const resolved = getAllResolved()
    if (!isBareCtrlChordInEditable(e, inEditable)) {
      for (const cand of candidates) {
        if (
          resolved.some(
            (r) => r.binding.startsWith(cand + '>') && (!inEditable || Boolean(r.def.allowInInput)),
          )
        ) {
          return true
        }
      }
    }
    for (const cand of candidates) {
      const exact = resolved.find((r) => r.binding === cand)
      if (exact) {
        if (inEditable && !exact.def.allowInInput) {
          return false
        }
        return true
      }
    }

    return false
  },

  /**
   * Process a KeyboardEvent against active Key Modes, pending Key Sequences, and 3-layer bindings.
   * Returns `{ matched: true, commandId }` if a command should fire, `{ matched: true, prefix: true }`
   * if a prefix chord was consumed (showing Which-Key HUD), or `{ matched: false }`.
   */
  matchKeyEvent(e: KeyboardEvent, inEditable: boolean): KeyMatchResult {
    if (e.isComposing) return { matched: false }

    // Escape cancels pending sequence or pops active Key Mode
    if (e.key === 'Escape' && !e.metaKey && !e.ctrlKey && !e.altKey) {
      if (pendingSequence.length > 0) {
        this.cancelPendingSequence()
        return { matched: true }
      }
      if (modeStack.length > 0) {
        this.popMode()
        return { matched: true }
      }
      return { matched: false }
    }

    const candidates = eventCandidates(e)
    if (candidates.length === 0) return { matched: false }

    // 1. Active Key Mode (exclusive or overlay)
    const activeMode = modeStack.length > 0 ? modeStack[modeStack.length - 1] : null
    if (activeMode) {
      if (e.key === 'Enter' && !e.metaKey && !e.ctrlKey && !e.altKey) {
        this.popMode()
        return { matched: true }
      }
      for (const c of candidates) {
        const cmd = activeMode.bindings[c]
        if (cmd) {
          if (activeMode.once) this.popMode()
          return { matched: true, commandId: cmd }
        }
      }
      if (activeMode.exclusive) {
        return { matched: true }
      }
    }

    const resolved = getAllResolved()

    // 2. Continue pending Key Sequence
    if (pendingSequence.length > 0) {
      const repeatedLeader =
        pendingSequence.length === 1 && candidates.includes(pendingSequence[0])
          ? pendingSequence[0]
          : undefined
      for (const cand of candidates) {
        const fullSeq = [...pendingSequence, cand].join('>')
        const exact = resolved.find((r) => r.binding === fullSeq)
        if (exact) {
          pendingSequence = []
          clearSeqTimer()
          emit()
          if (inEditable && !exact.def.allowInInput) {
            return { matched: false }
          }
          return { matched: true, commandId: exact.def.id }
        }
        const prefixMatch = resolved.some(
          (r) =>
            r.binding.startsWith(fullSeq + '>') && (!inEditable || Boolean(r.def.allowInInput)),
        )
        if (prefixMatch) {
          pendingSequence = [...pendingSequence, cand]
          clearSeqTimer()
          seqTimer = setTimeout(() => this.cancelPendingSequence(), SEQUENCE_TIMEOUT_MS)
          emit()
          return { matched: true, prefix: true }
        }
      }
      // Double-tapping a custom leader prefix (e.g. `ctrl+b > ctrl+b`) cancels sequence and forwards passthrough
      this.cancelPendingSequence()
      if (repeatedLeader) {
        return { matched: true, passthroughChord: repeatedLeader }
      }
      return { matched: true }
    }

    // 3. Normal mode: check sequence prefix starts across all candidates first, then exact matches
    if (!isBareCtrlChordInEditable(e, inEditable)) {
      for (const cand of candidates) {
        const startsSequence = resolved.some(
          (r) => r.binding.startsWith(cand + '>') && (!inEditable || Boolean(r.def.allowInInput)),
        )
        if (startsSequence) {
          pendingSequence = [cand]
          clearSeqTimer()
          seqTimer = setTimeout(() => this.cancelPendingSequence(), SEQUENCE_TIMEOUT_MS)
          emit()
          return { matched: true, prefix: true }
        }
      }
    }
    for (const cand of candidates) {
      const exact = resolved.find((r) => r.binding === cand)
      if (exact) {
        if (inEditable && !exact.def.allowInInput) {
          return { matched: false }
        }
        return { matched: true, commandId: exact.def.id }
      }
    }

    return { matched: false }
  },
}

export function formatCommandShortcut(commandId: string): string {
  const binding = keybindingsStore.getBindingForCommand(commandId)
  return binding ? formatChordForDisplay(binding) : ''
}

export function useKeybindings(): KeybindingSnapshot {
  return useSyncExternalStore(
    keybindingsStore.subscribe,
    keybindingsStore.getSnapshot,
    keybindingsStore.getSnapshot,
  )
}
