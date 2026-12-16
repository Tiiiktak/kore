// REX-44: Enhanced Command Palette (⌘K / ⇧⌘P) + Go to Anything (⌘P)
// Features: multi-word out-of-order fuzzy search, ⌘Return inline shortcut recorder/rebind,
// ⌃J / ⌃K Vim list navigation, click-outside pass-through close, and full REX command set.

import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import {
  Activity,
  BellRing,
  CircleCheck,
  Columns2,
  Compass,
  FolderOpen,
  Globe,
  History,
  Import,
  Keyboard,
  LayoutGrid,
  Maximize2,
  MessageSquare,
  Monitor,
  Moon,
  PanelLeft,
  PanelTop,
  Pencil,
  PictureInPicture2,
  Plus,
  Rows2,
  Search,
  Server,
  Sparkles,
  Sun,
  Terminal,
  TerminalSquare,
  Trash2,
  Undo2,
} from 'lucide-react'
import { toast } from 'sonner'
import { Button } from '@/components/ui/button'
import { ProgramIcon } from '@/components/shell/ProgramIcon'
import { isSignalState, StatusDot } from '@/components/StatusDot'
import { useKeyboardInset } from '@/hooks/useKeyboardInset'
import { useActivityStore } from '@/lib/activity'
import { kFsRoots, kPost } from '@/lib/api'
import {
  eventToChords,
  formatChordForDisplay,
  keybindingsStore,
  RESIZE_KEY_MODE,
  useKeybindings,
} from '@/lib/keybindings'
import { STATE_LABEL, buildNodes, emptyLabels, nodeName, nodeOrder, sessKey, sessName } from '@/lib/kore'
import { paneStore, tabTitle, usePaneVersion, workspaceOrderedTabs, workspaceTitle } from '@/lib/pane/store'
import { useRosterCtx } from '@/lib/roster-context'
import {
  isTerminalOnlyProvider,
  resolveProviderCapabilities,
} from '@/lib/runtime/client-runtime'
import { effectiveState, markActed } from '@/lib/seen'
import { setTheme } from '@/lib/theme'
import type { Session } from '@/lib/types'
import { openLaunch, setUi } from '@/lib/ui'
import { cn } from '@/lib/utils'

const OPEN_EVENT = 'kore:open-command-palette'
const OPEN_GO_EVENT = 'kore:open-go-to-anything'

export type PaletteMode = 'all' | 'go'

export function openCommandPalette(mode?: PaletteMode | unknown) {
  const m: PaletteMode = mode === 'go' ? 'go' : 'all'
  window.dispatchEvent(new CustomEvent(OPEN_EVENT, { detail: { mode: m } }))
}

export function openGoToAnything() {
  window.dispatchEvent(new CustomEvent(OPEN_GO_EVENT))
}

interface QuickAction {
  title: string
  icon: typeof Plus
  run: () => void
}

interface Item {
  id: string
  commandId?: string
  group: string
  label: string
  sub?: string
  icon?: typeof Plus
  programIcon?: string
  stateDot?: string
  keywords: string
  confirmable?: boolean
  quickActions?: QuickAction[]
  run: () => void
}

interface Confirm {
  title: string
  desc: string
  label: string
  run: () => Promise<unknown>
}

/** Multi-word out-of-order fuzzy match scorer (returns -1 if no match, higher = better). */
function fuzzyScore(query: string, hay: string): number {
  const tokens = query
    .trim()
    .toLowerCase()
    .split(/\s+/)
    .filter(Boolean)
  if (tokens.length === 0) return 1
  const target = hay.toLowerCase()
  let score = 0
  for (const tok of tokens) {
    const idx = target.indexOf(tok)
    if (idx >= 0) {
      score += idx === 0 ? 12 : 6
      continue
    }
    // Subsequence fuzzy fallback for each token
    let ti = 0
    for (let i = 0; i < target.length && ti < tok.length; i++) {
      if (target[i] === tok[ti]) ti++
    }
    if (ti < tok.length) return -1
    score += 2
  }
  return score
}

export function CommandPalette() {
  const [open, setOpen] = useState(false)
  const [mode, setMode] = useState<PaletteMode>('all')

  useEffect(() => {
    const onOpenEvt = (e: Event) => {
      const detail = (e as CustomEvent<{ mode?: PaletteMode }>).detail
      setMode(detail?.mode === 'go' ? 'go' : 'all')
      setOpen(true)
    }
    const onOpenGo = () => {
      setMode('go')
      setOpen(true)
    }
    window.addEventListener(OPEN_EVENT, onOpenEvt)
    window.addEventListener(OPEN_GO_EVENT, onOpenGo)
    return () => {
      window.removeEventListener(OPEN_EVENT, onOpenEvt)
      window.removeEventListener(OPEN_GO_EVENT, onOpenGo)
    }
  }, [])

  const closePalette = useCallback(() => {
    setOpen(false)
    window.dispatchEvent(new CustomEvent('kore:restore-terminal-focus'))
  }, [])

  if (!open) return null
  return (
    <CommandPaletteContent
      mode={mode}
      setMode={setMode}
      onClose={closePalette}
    />
  )
}

function CommandPaletteContent({
  mode,
  setMode,
  onClose,
}: {
  mode: PaletteMode
  setMode: (mode: PaletteMode) => void
  onClose: () => void
}) {
  usePaneVersion()
  const kb = useKeybindings()
  const act = useActivityStore()
  const kbInset = useKeyboardInset()
  const [q, setQ] = useState('')
  const [sel, setSel] = useState(0)
  const [confirm, setConfirm] = useState<Confirm | null>(null)
  const [recordingCmdId, setRecordingCmdId] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const { roster, fetchedAt, refresh } = useRosterCtx()
  const listRef = useRef<HTMLDivElement>(null)
  const panelRef = useRef<HTMLDivElement>(null)
  const inputRef = useRef<HTMLInputElement>(null)
  const lastPointerRef = useRef<{ x: number; y: number } | null>(null)
  const keyboardNavRef = useRef(false)

  useEffect(() => {
    setQ('')
    setSel(0)
    setConfirm(null)
    setRecordingCmdId(null)
    const raf = requestAnimationFrame(() => inputRef.current?.focus())
    return () => cancelAnimationFrame(raf)
  }, [mode])

  // Inline shortcut recorder
  useEffect(() => {
    if (!recordingCmdId) return
    const onKey = (e: KeyboardEvent) => {
      if (e.repeat) return
      e.preventDefault()
      e.stopPropagation()
      if (e.key === 'Escape' && !e.metaKey && !e.ctrlKey && !e.altKey) {
        setRecordingCmdId(null)
        return
      }
      if (e.key === 'Backspace' && !e.metaKey && !e.ctrlKey && !e.altKey) {
        keybindingsStore.unbindCommand(recordingCmdId)
        toast('已清除快捷键绑定')
        setRecordingCmdId(null)
        return
      }
      const chords = eventToChords(e)
      if (!chords) return
      keybindingsStore.setUserBinding(recordingCmdId, chords.logical)
      toast.success('快捷键已改绑', { description: formatChordForDisplay(chords.logical) })
      setRecordingCmdId(null)
    }
    window.addEventListener('keydown', onKey, true)
    return () => window.removeEventListener('keydown', onKey, true)
  }, [recordingCmdId])

  // Escape closes palette cleanly and restores terminal focus
  useEffect(() => {
    if (recordingCmdId) return
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault()
        e.stopPropagation()
        if (confirm) setConfirm(null)
        else onClose()
      }
    }
    window.addEventListener('keydown', onKey, true)
    return () => window.removeEventListener('keydown', onKey, true)
  }, [confirm, recordingCmdId, onClose])

  const items = useMemo<Item[]>(() => {
    const prefix = roster?.prefix || 'kore-'
    const labels = roster?.labels || emptyLabels
    const nodes = buildNodes(roster?.nodes || [])
    const sessions = roster?.sessions || []
    const paneState = paneStore.get()
    const inWorkbench = paneState.mainMode === 'workbench'
    const activeGroupId = paneStore.activeGroupId()
    const activeTab = paneStore.activeTab()
    const visible = paneStore.visibleSessionKeys()

    const openSession = (
      sess: Session,
      opts?: { kind?: 'chat' | 'terminal'; split?: 'right' | 'down' },
    ) => {
      const st = effectiveState(sess, visible, fetchedAt)
      if (st === 'waiting') {
        markActed(sessKey(sess))
        refresh()
      }
      paneStore.setMainMode('workbench')
      paneStore.openSession(
        {
          node_ip: sess.node_ip,
          name: sess.name,
          writable: sess.writable,
          label: sessName(sess, labels, prefix),
          node: nodeName(sess.node_ip, nodes, labels),
          provider: sess.provider,
          runtime: sess.runtime,
          cwd: sess.live_cwd || sess.cwd,
          kind: opts?.kind,
          defaultKind: sess.default_view,
        },
        opts?.split ? { split: opts.split } : undefined,
      )
    }

    const openFilesBrowser = () => {
      const activeNodeIp =
        activeTab && (activeTab.kind === 'chat' || activeTab.kind === 'terminal' || activeTab.kind === 'files')
          ? activeTab.node_ip
          : (roster?.nodes || []).find((n) => n.self)?.node_ip || roster?.nodes?.[0]?.node_ip || ''
      if (!activeNodeIp) {
        toast.error('暂无可用机器')
        return
      }
      const nLabel = nodeName(activeNodeIp, nodes, labels)
      const activeSess =
        activeTab && (activeTab.kind === 'chat' || activeTab.kind === 'terminal')
          ? sessions.find((x) => x.node_ip === activeTab.node_ip && x.name === activeTab.name)
          : undefined
      const directCwd = activeSess?.live_cwd || (activeSess?.cwd?.startsWith('/') ? activeSess.cwd : '')
      paneStore.setMainMode('workbench')
      if (directCwd) {
        paneStore.openFiles({ node_ip: activeNodeIp, root: directCwd, path: directCwd, nodeName: nLabel })
        return
      }
      void kFsRoots(activeNodeIp)
        .then((res) => {
          const first = res.ok && res.roots?.length ? res.roots[0].path : '/'
          paneStore.openFiles({ node_ip: activeNodeIp, root: first, path: first, nodeName: nLabel })
        })
        .catch(() => {
          paneStore.openFiles({ node_ip: activeNodeIp, root: '/', path: '/', nodeName: nLabel })
        })
    }

    const list: Item[] = []

    // ---- Go to Anything mode (⌘P): Activity Processes + Workspaces + Open Panes + Sessions ----
    if (mode === 'go') {
      // 1. Reported active processes (OSC 7501)
      for (const rec of act.records) {
        if (rec.state === 'idle') continue
        const s = sessions.find((x) => x.node_ip === rec.node_ip && x.name === rec.name)
        list.push({
          id: `go-act:${rec.session_key}:${rec.id}`,
          group: '活动进程 (Activity)',
          label: `${rec.title || rec.name}${rec.msg ? ` — ${rec.msg}` : ''}`,
          sub: `${rec.state.toUpperCase()} · ${nodeName(rec.node_ip, nodes, labels)}`,
          programIcon: rec.app || rec.name,
          keywords: `${rec.state} ${rec.app || ''} ${rec.title || ''} ${rec.msg || ''} ${rec.name} ${rec.node_ip}`,
          run: () => {
            if (s) openSession(s)
            else {
              paneStore.setMainMode('workbench')
              paneStore.openSession({
                node_ip: rec.node_ip,
                name: rec.name,
                writable: true,
                label: rec.title || rec.name,
                node: nodeName(rec.node_ip, nodes, labels),
              })
            }
          },
        })
      }

      // 2. Workspaces & Blocks
      for (const wid of paneState.workspaceOrder) {
        const ws = paneState.workspaces[wid]
        if (!ws) continue
        const title = workspaceTitle(ws, labels, prefix)
        const tabs = workspaceOrderedTabs(ws)
        list.push({
          id: `go-ws:${wid}`,
          group: '工作区 (Workspaces)',
          label: title,
          sub: `${tabs.length} 窗格 · ${ws.cwd}`,
          icon: LayoutGrid,
          keywords: `${title} ${ws.cwd} ${tabs.map((t) => tabTitle(t, labels, prefix)).join(' ')}`,
          run: () => paneStore.activateWorkspace(wid),
        })
      }

      // 3. All live sessions across all hosts
      for (const sess of sessions) {
        const nm = sessName(sess, labels, prefix)
        const nn = nodeName(sess.node_ip, nodes, labels)
        const st = effectiveState(sess, visible, fetchedAt)
        list.push({
          id: `go-sess:${sessKey(sess)}`,
          group: '所有会话 (Sessions)',
          label: nm,
          sub: `${sess.command || sess.provider || 'shell'} · ${nn}`,
          programIcon: sess.command || sess.provider || 'shell',
          stateDot: isSignalState(st) ? st : undefined,
          keywords: `${nm} ${sess.name} ${nn} ${sess.provider || ''} ${sess.command || ''} ${sess.live_cwd || ''}`,
          run: () => openSession(sess),
        })
      }

      return list
    }

    // ---- Standard Command Palette mode ----
    const jumpNext = (want: 'waiting' | 'done') => {
      const filteredList = sessions
        .filter((x) => effectiveState(x, visible, fetchedAt) === want)
        .sort((a, b) => (nodeOrder(a.node_ip, nodes) + a.name < nodeOrder(b.node_ip, nodes) + b.name ? -1 : 1))
      if (!filteredList.length) return
      const curKey =
        inWorkbench && activeTab && (activeTab.kind === 'chat' || activeTab.kind === 'terminal')
          ? `${activeTab.node_ip}/${activeTab.name}`
          : ''
      const idx = curKey ? filteredList.findIndex((x) => sessKey(x) === curKey) : -1
      openSession(filteredList[(idx + 1) % filteredList.length])
    }

    const nWaiting = sessions.filter((x) => effectiveState(x, visible, fetchedAt) === 'waiting').length
    const nDone = sessions.filter((x) => effectiveState(x, visible, fetchedAt) === 'done').length

    if (nWaiting) {
      list.push({
        id: 'nextwait',
        group: '跳转',
        label: `下一个${STATE_LABEL.waiting}的会话`,
        sub: `${nWaiting} 个`,
        icon: BellRing,
        keywords: 'next waiting needs you xuyao huihua session',
        run: () => jumpNext('waiting'),
      })
    }
    if (nDone) {
      list.push({
        id: 'nextdone',
        group: '跳转',
        label: `下一个${STATE_LABEL.done}的会话`,
        sub: `${nDone} 个`,
        icon: CircleCheck,
        keywords: 'next done finished wancheng huihua session',
        run: () => jumpNext('done'),
      })
    }

    const bindSub = (cmdId: string) => {
      const b = keybindingsStore.getBindingForCommand(cmdId)
      return b ? formatChordForDisplay(b) : undefined
    }

    list.push(
      {
        id: 'rex-activity',
        commandId: 'activity.toggle',
        group: 'REX 工作流',
        label: 'Activity Mode 跨机注意力面板',
        sub: bindSub('activity.toggle'),
        icon: Sparkles,
        keywords: 'activity mode attention blocked working done progress 活动 注意力',
        run: () => window.dispatchEvent(new CustomEvent('kore:activity-open', { detail: {} })),
      },
      {
        id: 'rex-go-anything',
        commandId: 'palette.go_to_anything',
        group: 'REX 工作流',
        label: 'Go to Anything 快速跳转',
        sub: bindSub('palette.go_to_anything'),
        icon: Compass,
        keywords: 'go to anything jump session block workspace 跳转',
        run: () => setTimeout(() => openGoToAnything(), 0),
      },
      {
        id: 'rex-quick-term',
        commandId: 'quick_terminal.toggle',
        group: 'REX 工作流',
        label: 'Global Quick Terminal 下拉终端',
        sub: bindSub('quick_terminal.toggle'),
        icon: Terminal,
        keywords: 'quick terminal dropdown quake scratch remote 下拉终端',
        run: () => window.dispatchEvent(new CustomEvent('kore:quick-terminal-toggle', { detail: {} })),
      },
      {
        id: 'rex-path-browser',
        commandId: 'path.insert',
        group: 'REX 工作流',
        label: 'Path Browser 插入远程路径',
        sub: bindSub('path.insert'),
        icon: FolderOpen,
        keywords: 'path browser insert directory mru 路径 浏览器',
        run: () => window.dispatchEvent(new CustomEvent('kore:open-path-browser', { detail: { mode: 'insert' } })),
      },
      {
        id: 'rex-hosts',
        commandId: 'hosts.open',
        group: 'REX 工作流',
        label: '主机、远端端口与 Tunnel Blocks 管理',
        sub: bindSub('hosts.open'),
        icon: Server,
        keywords: 'host ssh bootstrap tunnel port forward remote 主机 隧道 端口',
        run: () => window.dispatchEvent(new CustomEvent('kore:open-host-manager', { detail: {} })),
      },
      {
        id: 'rex-undo-close',
        commandId: 'pane.undo_close',
        group: 'REX 工作流',
        label: '撤销关闭（恢复活进程 PTY）',
        sub: bindSub('pane.undo_close'),
        icon: Undo2,
        keywords: 'undo close restore reopen tab pty 撤销 关闭 恢复',
        run: () => window.dispatchEvent(new CustomEvent('kore:undo-close-trigger', { detail: {} })),
      },
      {
        id: 'rex-copy-mode',
        commandId: 'term.copy_mode',
        group: 'REX 工作流',
        label: '切换终端 Vim Copy Mode',
        sub: bindSub('term.copy_mode'),
        icon: Activity,
        keywords: 'vim copy mode scrollback yank 复制 模式',
        run: () => {
          const winId =
            (window as unknown as { __koreLastFocusedTermWinId?: string })
              .__koreLastFocusedTermWinId || paneStore.activeTab()?.id
          window.dispatchEvent(
            new CustomEvent('kore:term-copy-mode-toggle', { detail: { winId } }),
          )
        },
      },
      {
        id: 'rex-term-find',
        commandId: 'term.find',
        group: 'REX 工作流',
        label: '终端内查找文本',
        sub: bindSub('term.find'),
        icon: Search,
        keywords: 'find search terminal 查找 搜索',
        run: () => {
          const winId =
            (window as unknown as { __koreLastFocusedTermWinId?: string })
              .__koreLastFocusedTermWinId || paneStore.activeTab()?.id
          window.dispatchEvent(
            new CustomEvent('kore:term-search-open', { detail: { winId } }),
          )
        },
      },
      {
        id: 'newsess',
        group: '快捷命令',
        label: '新建会话',
        icon: Plus,
        keywords: 'new session create xinjian huihua',
        run: () => openLaunch('new'),
      },
      {
        id: 'adopt',
        group: '快捷命令',
        label: '接管已有 tmux 会话…',
        icon: Import,
        keywords: 'adopt existing tmux session jieguan huihua',
        run: () => openLaunch('adopt'),
      },
      {
        id: 'addmachine',
        group: '快捷命令',
        label: '添加机器…',
        icon: Server,
        keywords: 'add machine node client tianjia jiqi',
        run: () => openLaunch('machine'),
      },
      {
        id: 'split-right',
        commandId: 'pane.split.right',
        group: '视图与窗口',
        label: '向右分屏',
        sub: bindSub('pane.split.right'),
        icon: Columns2,
        keywords: 'split right row pane fenping zuoyou',
        run: () => paneStore.splitGroup(activeGroupId, 'row'),
      },
      {
        id: 'split-down',
        commandId: 'pane.split.down',
        group: '视图与窗口',
        label: '向下分屏',
        sub: bindSub('pane.split.down'),
        icon: Rows2,
        keywords: 'split down col pane fenping shangxia',
        run: () => paneStore.splitGroup(activeGroupId, 'col'),
      },
      {
        id: 'split-auto',
        commandId: 'pane.split.auto',
        group: '视图与窗口',
        label: '智能 Best-Fit 分屏',
        sub: bindSub('pane.split.auto'),
        icon: Columns2,
        keywords: 'split auto best fit smart fenping',
        run: () => paneStore.splitAuto(activeGroupId),
      },
      {
        id: 'pane-balance',
        commandId: 'pane.balance',
        group: '视图与窗口',
        label: '均分全部窗格比例 (Balance Splits)',
        sub: bindSub('pane.balance'),
        icon: LayoutGrid,
        keywords: 'balance splits equal ratio 均分 比例',
        run: () => paneStore.balanceSplits(),
      },
      {
        id: 'pane-float',
        commandId: 'pane.float',
        group: '视图与窗口',
        label: '将当前窗格切换为悬浮窗',
        sub: bindSub('pane.float'),
        icon: PictureInPicture2,
        keywords: 'float floating pane pip overlay 悬浮窗',
        run: () => paneStore.floatGroup(activeGroupId),
      },
      {
        id: 'mode-resize',
        commandId: 'mode.resize',
        group: '视图与窗口',
        label: '进入 Resize 键盘调比例模式',
        sub: bindSub('mode.resize'),
        icon: Keyboard,
        keywords: 'resize mode split ratio 调整 比例 模式',
        run: () => keybindingsStore.pushMode(RESIZE_KEY_MODE),
      },
      {
        id: 'cycle-dock',
        commandId: 'chrome.cycle_dock',
        group: '视图与窗口',
        label: '切换工具栏 4 方位停靠 (左/上/右/下)',
        sub: bindSub('chrome.cycle_dock'),
        icon: PanelTop,
        keywords: 'dock position toolbar sidebar left right top bottom 方位',
        run: () => paneStore.cycleDockPosition(),
      },
      {
        id: 'toggle-density',
        group: '视图与窗口',
        label: `切换布局密度（当前：${paneState.density === 'compact' ? 'Compact 紧凑' : 'Comfortable 舒适'}）`,
        icon: LayoutGrid,
        keywords: 'density comfortable compact 密度 紧凑 舒适',
        run: () => paneStore.setDensity(paneState.density === 'compact' ? 'comfortable' : 'compact'),
      },
      {
        id: 'nav-back',
        commandId: 'nav.back',
        group: '视图与窗口',
        label: '焦点历史后退',
        sub: bindSub('nav.back'),
        icon: History,
        keywords: 'navigate back focus history 后退 历史',
        run: () => paneStore.navigateBack(),
      },
      {
        id: 'nav-forward',
        commandId: 'nav.forward',
        group: '视图与窗口',
        label: '焦点历史前进',
        sub: bindSub('nav.forward'),
        icon: History,
        keywords: 'navigate forward focus history 前进 历史',
        run: () => paneStore.navigateForward(),
      },
      {
        id: 'open-browser',
        group: '视图与窗口',
        label: '新建浏览器标签',
        icon: Globe,
        keywords: 'browser preview web tab liulanqi yulan',
        run: () => {
          paneStore.setMainMode('workbench')
          paneStore.openBrowser('')
        },
      },
      {
        id: 'open-files',
        group: '视图与窗口',
        label: '新建文件浏览器标签',
        icon: FolderOpen,
        keywords: 'files explorer tree wenjian liulanqi',
        run: openFilesBrowser,
      },
      {
        id: 'toggle-left',
        commandId: 'chrome.toggle_sidebar',
        group: '视图与窗口',
        label: '切换工作区侧栏',
        sub: bindSub('chrome.toggle_sidebar'),
        icon: PanelLeft,
        keywords: 'sidebar left toggle zuocelan huihualan',
        run: () => {
          if (paneStore.get().mainMode === 'overview') {
            paneStore.setMainMode('workbench')
            paneStore.setLeftOpen(true)
          } else {
            paneStore.toggleLeft()
          }
        },
      },
      {
        id: 'mode-overview',
        group: '视图与窗口',
        label: '集群总览',
        icon: LayoutGrid,
        keywords: 'overview home cluster zonglan jiqun',
        run: () => paneStore.setMainMode('overview'),
      },
      {
        id: 'mode-workbench',
        group: '视图与窗口',
        label: '工作台',
        icon: Columns2,
        keywords: 'workbench stage panes gongzuotai',
        run: () => paneStore.setMainMode('workbench'),
      },
      {
        id: 'shortcuts',
        commandId: 'shortcuts.toggle',
        group: '视图与窗口',
        label: '快捷键说明与自定义',
        sub: bindSub('shortcuts.toggle'),
        icon: Keyboard,
        keywords: 'shortcuts keyboard help keymap kuaijiejian bangzhu jianpan ?',
        run: () => window.dispatchEvent(new CustomEvent('kore:open-shortcuts-dialog')),
      },
    )

    if (inWorkbench && activeGroupId) {
      list.push({
        id: 'toggle-zoom',
        commandId: 'pane.zoom',
        group: '视图与窗口',
        label: paneStore.zoomedGroupId() === activeGroupId ? '还原分屏大小' : '最大化当前面板',
        sub: bindSub('pane.zoom'),
        icon: Maximize2,
        keywords: 'zoom maximize restore zuidahua huanyuan',
        run: () => paneStore.toggleZoom(activeGroupId),
      })
    }

    const activeSess =
      inWorkbench && activeTab && (activeTab.kind === 'chat' || activeTab.kind === 'terminal')
        ? sessions.find((x) => x.node_ip === activeTab.node_ip && x.name === activeTab.name)
        : undefined

    if (activeSess && activeTab && (activeTab.kind === 'chat' || activeTab.kind === 'terminal')) {
      const nm = sessName(activeSess, labels, prefix)
      const isStructured = activeSess.runtime === 'structured'
      if (!isStructured) {
        const nextKind: 'chat' | 'terminal' = activeTab.kind === 'chat' ? 'terminal' : 'chat'
        list.push({
          id: 'switch-tab-kind',
          commandId: 'session.toggle_mode',
          group: '当前会话',
          label: nextKind === 'chat' ? `以对话视图打开：${nm}` : `以终端视图打开：${nm}`,
          sub: bindSub('session.toggle_mode'),
          icon: nextKind === 'chat' ? MessageSquare : TerminalSquare,
          keywords: 'switch chat terminal duihua zhongduan qiehuan',
          run: () => openSession(activeSess, { kind: nextKind }),
        })
      }
      list.push(
        {
          id: 'rename',
          group: '当前会话',
          label: `改备注名：${nm}`,
          icon: Pencil,
          keywords: 'rename label beizhu gaiming',
          run: () =>
            setUi({
              rename: {
                kind: 'session',
                key: sessKey(activeSess),
                current: labels.sessions[sessKey(activeSess)]?.name || '',
                placeholder: activeSess.name,
              },
            }),
        },
        {
          id: 'kill',
          group: '当前会话',
          label: `结束会话：${nm}…`,
          icon: Trash2,
          keywords: 'kill stop end session jieshu huihua',
          confirmable: true,
          run: () =>
            setConfirm({
              title: `结束 ${nm}？`,
              desc:
                activeSess.runtime === 'structured'
                  ? '关闭原生对话会话（终止当前会话进程），不可撤销。'
                  : '结束整个会话（含其中所有窗口和进程），不可撤销。',
              label: '结束会话',
              run: async () => {
                await kPost('stop', { node_ip: activeSess.node_ip, name: activeSess.name })
                toast('已结束会话', { description: nm })
                setTimeout(refresh, 1200)
              },
            }),
        },
      )
    }

    const sortedSessions = [...sessions].sort((a, b) => {
      const na = nodeOrder(a.node_ip, nodes) + a.name
      const nb = nodeOrder(b.node_ip, nodes) + b.name
      return na < nb ? -1 : na > nb ? 1 : 0
    })

    for (const sess of sortedSessions) {
      const nm = sessName(sess, labels, prefix)
      const nn = nodeName(sess.node_ip, nodes, labels)
      const st = effectiveState(sess, visible, fetchedAt)
      const quickActions: QuickAction[] = []
      const terminalOnly = isTerminalOnlyProvider(sess.provider)
      const provCaps = sess.provider ? resolveProviderCapabilities(sess.provider) : null
      if (!terminalOnly) {
        quickActions.push({
          title: '对话标签打开',
          icon: MessageSquare,
          run: () => openSession(sess, { kind: 'chat' }),
        })
      }
      if (sess.runtime !== 'structured') {
        quickActions.push({
          title: '终端标签打开',
          icon: Terminal,
          run: () => openSession(sess, { kind: 'terminal' }),
        })
      }
      quickActions.push({
        title: '右侧分屏打开',
        icon: Columns2,
        run: () => openSession(sess, { split: 'right' }),
      })

      list.push({
        id: 'sess:' + sess.node_ip + '/' + sess.name,
        group: '打开会话',
        label: nm,
        sub: [provCaps && !terminalOnly ? provCaps.label : '', nn].filter(Boolean).join(' · '),
        programIcon: sess.command || sess.provider || 'shell',
        stateDot: isSignalState(st) ? st : undefined,
        keywords: `${nm} ${sess.name} ${nn} ${sess.provider || ''} ${sess.node_ip}`.toLowerCase(),
        quickActions,
        run: () => openSession(sess),
      })
    }

    list.push(
      { id: 'thlight', group: '外观', label: '浅色主题', icon: Sun, keywords: 'theme light qianse zhuti', run: () => setTheme('light') },
      { id: 'thdark', group: '外观', label: '深色主题', icon: Moon, keywords: 'theme dark shense zhuti', run: () => setTheme('dark') },
      { id: 'thauto', group: '外观', label: '主题跟随系统', icon: Monitor, keywords: 'theme auto system gensui zhuti', run: () => setTheme('auto') },
    )

    return list
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [roster, mode, fetchedAt, kb.version, act.version])

  const filtered = useMemo(() => {
    const t = q.trim()
    if (!t) return items
    return items
      .map((it) => ({ it, score: fuzzyScore(t, `${it.label} ${it.sub || ''} ${it.keywords}`) }))
      .filter((x) => x.score >= 0)
      .sort((a, b) => b.score - a.score)
      .map((x) => x.it)
  }, [items, q])

  const selClamped = Math.min(sel, Math.max(0, filtered.length - 1))

  useEffect(() => {
    const el = listRef.current?.querySelector('[data-sel="1"]') as HTMLElement | null
    el?.scrollIntoView({ block: 'nearest' })
  }, [selClamped, mode])

  const runAt = (i: number) => {
    const it = filtered[i]
    if (!it) return
    if (it.confirmable) {
      it.run()
      return
    }
    onClose()
    it.run()
  }

  const doConfirm = async () => {
    if (!confirm || busy) return
    setBusy(true)
    try {
      await confirm.run()
      onClose()
    } catch (e) {
      toast.error('操作失败', { description: (e as Error).message })
    } finally {
      setBusy(false)
    }
  }

  const groups: Array<{ name: string; items: Array<{ it: Item; idx: number }> }> = []
  filtered.forEach((it, idx) => {
    let g = groups.find((x) => x.name === it.group)
    if (!g) {
      g = { name: it.group, items: [] }
      groups.push(g)
    }
    g.items.push({ it, idx })
  })

  const ctrlJ = formatChordForDisplay('ctrl+j')
  const ctrlK = formatChordForDisplay('ctrl+k')
  const modEnter = formatChordForDisplay('mod+enter')

  return (
    <div
      data-overlay-modal="true"
      data-command-palette="true"
      style={kbInset > 0 ? { paddingBottom: kbInset } : undefined}
      className="fixed inset-0 z-50 flex items-start justify-center bg-black/35 pt-3 backdrop-blur-[2px] sm:pt-[12vh]"
      onMouseDown={(e) => {
        if (panelRef.current && !panelRef.current.contains(e.target as Node)) {
          e.preventDefault()
          onClose()
        }
      }}
    >
      <div
        ref={panelRef}
        role="dialog"
        aria-modal="true"
        aria-label={mode === 'go' ? 'Go to Anything' : '命令面板'}
        className="w-[min(600px,calc(100vw-16px))] overflow-hidden rounded-[20px] border border-border/80 bg-popover text-popover-foreground shadow-xl dark:border-white/[0.1] dark:shadow-[0_24px_64px_-16px_rgba(0,0,0,0.65)]"
      >
        {confirm ? (
          <div
            className="flex flex-col gap-3 p-5"
            onKeyDown={(e) => {
              if (e.key === 'Enter') {
                e.preventDefault()
                void doConfirm()
              }
            }}
          >
            <div className="min-w-0 text-sm font-medium break-words [overflow-wrap:anywhere]">{confirm.title}</div>
            <p className="text-muted-foreground min-w-0 text-xs leading-relaxed break-words [overflow-wrap:anywhere]">{confirm.desc}</p>
            <div className="flex justify-end gap-1.5">
              <Button variant="ghost" size="sm" onClick={() => setConfirm(null)} disabled={busy}>
                取消（Esc）
              </Button>
              <Button variant="destructive" size="sm" onClick={() => void doConfirm()} disabled={busy} autoFocus>
                {busy ? '执行中…' : `${confirm.label}（Enter）`}
              </Button>
            </div>
          </div>
        ) : (
          <>
            <div className="flex h-12 items-center gap-2.5 border-b border-border/60 px-3.5">
              {mode === 'go' ? (
                <Compass className="size-4 shrink-0 text-[var(--claude)]" />
              ) : (
                <Search className="size-4 shrink-0 text-muted-foreground" />
              )}
              <input
                ref={inputRef}
                autoFocus
                value={q}
                onChange={(e) => {
                  setQ(e.target.value)
                  setSel(0)
                }}
                onKeyDown={(e) => {
                  if (recordingCmdId || e.nativeEvent.isComposing) return
                  const isDown =
                    e.key === 'ArrowDown' ||
                    (e.ctrlKey && !e.metaKey && !e.altKey && e.key.toLowerCase() === 'j')
                  const isUp =
                    e.key === 'ArrowUp' ||
                    (e.ctrlKey && !e.metaKey && !e.altKey && e.key.toLowerCase() === 'k')
                  if (isDown) {
                    e.preventDefault()
                    keyboardNavRef.current = true
                    lastPointerRef.current = null
                    setSel((s) => (s + 1) % Math.max(1, filtered.length))
                  } else if (isUp) {
                    e.preventDefault()
                    keyboardNavRef.current = true
                    lastPointerRef.current = null
                    setSel((s) => (s - 1 + Math.max(1, filtered.length)) % Math.max(1, filtered.length))
                  } else if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) {
                    const hit = filtered[selClamped]
                    if (hit?.commandId) {
                      e.preventDefault()
                      setRecordingCmdId(hit.commandId)
                    }
                  } else if (e.key === 'Enter') {
                    e.preventDefault()
                    runAt(selClamped)
                  }
                }}
                placeholder={
                  mode === 'go'
                    ? 'Go to Anything：输入任意会话、窗格、工作区或活动进程…'
                    : `多词乱序模糊搜索命令或会话…（${ctrlJ}/${ctrlK} 移动，${modEnter} 改键）`
                }
                className="placeholder:text-muted-foreground h-full min-w-0 flex-1 bg-transparent text-sm outline-none"
                aria-label="命令"
              />
              <div className="inline-flex shrink-0 items-center gap-0.5 rounded-full bg-foreground/[0.05] p-0.5 text-[11px]">
                <button
                  type="button"
                  onClick={() => setMode('all')}
                  className={cn(
                    'rounded-full px-2 py-0.5 transition-colors',
                    mode === 'all' ? 'bg-background text-foreground font-medium dark:bg-white/[0.12]' : 'text-muted-foreground',
                  )}
                >
                  命令
                </button>
                <button
                  type="button"
                  onClick={() => setMode('go')}
                  className={cn(
                    'rounded-full px-2 py-0.5 transition-colors',
                    mode === 'go' ? 'bg-background text-foreground font-medium dark:bg-white/[0.12]' : 'text-muted-foreground',
                  )}
                >
                  跳转
                </button>
              </div>
            </div>

            <div
              ref={listRef}
              className="scrollbar-sleek max-h-[min(54dvh,calc(100dvh-160px))] overflow-auto p-1.5"
              role="listbox"
            >
              {filtered.length === 0 && <div className="text-muted-foreground p-6 text-center text-sm">没有匹配项</div>}
              {groups.map((g) => (
                <div key={g.name}>
                  <div className="text-muted-foreground px-2 pt-2 pb-1 text-[11px] font-medium tracking-wide">
                    {g.name}
                  </div>
                  {g.items.map(({ it, idx }) => {
                    const selected = idx === selClamped
                    const Icon = it.icon
                    const isRecording = Boolean(it.commandId && recordingCmdId === it.commandId)
                    return (
                      <div
                        key={it.id}
                        data-sel={selected ? '1' : undefined}
                        onMouseMove={(e) => {
                          const prev = lastPointerRef.current
                          if (!prev) {
                            lastPointerRef.current = { x: e.clientX, y: e.clientY }
                            if (keyboardNavRef.current) return
                          } else if (
                            Math.abs(e.clientX - prev.x) < 2 &&
                            Math.abs(e.clientY - prev.y) < 2
                          ) {
                            return
                          } else {
                            lastPointerRef.current = { x: e.clientX, y: e.clientY }
                            keyboardNavRef.current = false
                          }
                          setSel(idx)
                        }}
                        className={cn(
                          'group/item flex h-9 w-full items-center gap-1.5 rounded-[10px] px-2 text-left text-[13px] transition-colors',
                          selected ? 'bg-accent text-accent-foreground' : 'text-foreground',
                        )}
                      >
                        <button
                          type="button"
                          role="option"
                          aria-selected={selected}
                          onClick={() => runAt(idx)}
                          className="flex h-full min-w-0 flex-1 items-center gap-2.5 text-left focus-visible:outline-none"
                        >
                          {it.stateDot ? (
                            <StatusDot state={it.stateDot} />
                          ) : it.programIcon ? (
                            <ProgramIcon program={it.programIcon} size="xs" />
                          ) : Icon ? (
                            <Icon className="text-muted-foreground size-4 shrink-0" />
                          ) : null}
                          <span className="min-w-0 flex-1 truncate">{it.label}</span>
                        </button>
                        {it.quickActions && it.quickActions.length > 0 && (
                          <div
                            className={cn(
                              'flex shrink-0 items-center gap-0.5 transition-opacity touch:opacity-100',
                              selected ? 'opacity-100' : 'opacity-0 group-hover/item:opacity-100 group-focus-within/item:opacity-100',
                            )}
                          >
                            {it.quickActions.map((qa) => (
                              <button
                                key={qa.title}
                                type="button"
                                title={qa.title}
                                aria-label={qa.title}
                                onClick={() => {
                                  onClose()
                                  qa.run()
                                }}
                                className="text-muted-foreground hover:bg-background/80 hover:text-foreground flex size-7 items-center justify-center rounded-full transition-colors sm:size-6"
                              >
                                <qa.icon className="size-3.5" />
                              </button>
                            ))}
                          </div>
                        )}
                        {isRecording ? (
                          <span className="shrink-0 rounded-full bg-[var(--claude)]/15 px-2 py-0.5 font-mono text-[10.5px] font-semibold text-[var(--claude)]">
                            请按键改绑 (Esc 取消)
                          </span>
                        ) : it.sub ? (
                          <span className="text-muted-foreground max-w-[40%] shrink-0 truncate font-mono text-[11px]">{it.sub}</span>
                        ) : null}
                      </div>
                    )
                  })}
                </div>
              ))}
            </div>

            <div className="text-muted-foreground flex items-center justify-between border-t border-border/60 bg-foreground/[0.02] px-3.5 py-2 text-[11px] dark:border-white/[0.07] dark:bg-white/[0.02]">
              <div className="hidden flex-wrap items-center gap-2 sm:flex">
                <span className="inline-flex items-center gap-1">
                  <kbd className="rounded-md border border-border/75 bg-foreground/[0.05] px-1.5 py-0.5 font-mono text-[10px] leading-none">
                    ↑↓ / {ctrlJ} {ctrlK}
                  </kbd>
                  <span>选择</span>
                </span>
                <span aria-hidden>·</span>
                <span className="inline-flex items-center gap-1">
                  <kbd className="rounded-md border border-border/75 bg-foreground/[0.05] px-1.5 py-0.5 font-mono text-[10px] leading-none">↵</kbd>
                  <span>执行</span>
                </span>
                {mode === 'all' && (
                  <>
                    <span aria-hidden>·</span>
                    <span className="inline-flex items-center gap-1">
                      <kbd className="rounded-md border border-border/75 bg-foreground/[0.05] px-1.5 py-0.5 font-mono text-[10px] leading-none">{modEnter}</kbd>
                      <span>原地改键</span>
                    </span>
                  </>
                )}
              </div>
              <span className="text-[11px] sm:hidden">点选项目执行</span>
              <span className="tabular-nums">{filtered.length} 项</span>
            </div>
          </>
        )}
      </div>
    </div>
  )
}
