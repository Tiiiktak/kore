import { useEffect, useMemo, useRef, useState } from 'react'
import {
  BellRing,
  CircleCheck,
  Columns2,
  FolderOpen,
  Globe,
  Import,
  Keyboard,
  LayoutGrid,
  Maximize2,
  MessageSquare,
  Monitor,
  Moon,
  PanelLeft,
  Pencil,
  Plus,
  Rows2,
  Search,
  Server,
  Sun,
  Terminal,
  TerminalSquare,
  Trash2,
} from 'lucide-react'
import { toast } from 'sonner'
import { Dialog, DialogContent, DialogDescription, DialogTitle } from '@/components/ui/dialog'
import { Button } from '@/components/ui/button'
import { isSignalState, StatusDot } from '@/components/StatusDot'
import { useRosterCtx } from '@/lib/roster-context'
import {
  isTerminalOnlyProvider,
  resolveProviderCapabilities,
} from '@/lib/runtime/client-runtime'
import { STATE_LABEL, buildNodes, emptyLabels, nodeName, nodeOrder, sessKey, sessName } from '@/lib/kore'
import { kFsRoots, kPost } from '@/lib/api'
import { effectiveState, markActed } from '@/lib/seen'
import { setTheme } from '@/lib/theme'
import { openLaunch, setUi } from '@/lib/ui'
import { paneStore, usePaneVersion } from '@/lib/pane/store'
import type { Session } from '@/lib/types'
import { cn } from '@/lib/utils'

const OPEN_EVENT = 'kore:open-command-palette'

export function openCommandPalette() {
  window.dispatchEvent(new CustomEvent(OPEN_EVENT))
}

interface QuickAction {
  title: string
  icon: typeof Plus
  run: () => void
}

interface Item {
  id: string
  group: string
  label: string
  sub?: string
  icon?: typeof Plus
  stateDot?: string
  keywords: string
  confirmable?: boolean
  quickActions?: QuickAction[]
  run: () => void
}

// An irreversible palette action asks first, inside the palette itself (Enter confirms, Esc backs out).
interface Confirm {
  title: string
  desc: string
  label: string
  run: () => Promise<unknown>
}

// ⌘K / Ctrl+K palette wired to paneStore (multi-pane workbench).
export function CommandPalette() {
  usePaneVersion()
  const [open, setOpen] = useState(false)
  const [q, setQ] = useState('')
  const [sel, setSel] = useState(0)
  const [confirm, setConfirm] = useState<Confirm | null>(null)
  const [busy, setBusy] = useState(false)
  const { roster, fetchedAt, refresh } = useRosterCtx()
  const listRef = useRef<HTMLDivElement>(null)

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && !e.altKey && e.key.toLowerCase() === 'k') {
        e.preventDefault()
        setOpen((o) => !o)
      }
    }
    const onOpenEvt = () => setOpen(true)
    document.addEventListener('keydown', onKey)
    window.addEventListener(OPEN_EVENT, onOpenEvt)
    return () => {
      document.removeEventListener('keydown', onKey)
      window.removeEventListener(OPEN_EVENT, onOpenEvt)
    }
  }, [])

  useEffect(() => {
    if (open) {
      setQ('')
      setSel(0)
      setConfirm(null)
    }
  }, [open])

  useEffect(() => {
    const el = listRef.current?.querySelector('[data-sel="1"]') as HTMLElement | null
    el?.scrollIntoView({ block: 'nearest' })
  })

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

    // Cycle through the sessions in a state, starting after the active one.
    const jumpNext = (want: 'waiting' | 'done') => {
      const list = sessions
        .filter((x) => effectiveState(x, visible, fetchedAt) === want)
        .sort((a, b) => (nodeOrder(a.node_ip, nodes) + a.name < nodeOrder(b.node_ip, nodes) + b.name ? -1 : 1))
      if (!list.length) return
      const curKey =
        inWorkbench && activeTab && (activeTab.kind === 'chat' || activeTab.kind === 'terminal')
          ? `${activeTab.node_ip}/${activeTab.name}`
          : ''
      const idx = curKey ? list.findIndex((x) => sessKey(x) === curKey) : -1
      const next = list[(idx + 1) % list.length]
      openSession(next)
    }

    const nWaiting = sessions.filter((x) => effectiveState(x, visible, fetchedAt) === 'waiting').length
    const nDone = sessions.filter((x) => effectiveState(x, visible, fetchedAt) === 'done').length

    const list: Item[] = []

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

    list.push(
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
        group: '视图与窗口',
        label: '向右分屏',
        icon: Columns2,
        keywords: 'split right row pane fenping zuoyou',
        run: () => paneStore.splitGroup(activeGroupId, 'row'),
      },
      {
        id: 'split-down',
        group: '视图与窗口',
        label: '向下分屏',
        icon: Rows2,
        keywords: 'split down col pane fenping shangxia',
        run: () => paneStore.splitGroup(activeGroupId, 'col'),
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
        group: '视图与窗口',
        label: '切换左侧会话栏',
        sub: '⌘B',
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
        group: '视图与窗口',
        label: '快捷键说明',
        sub: '⌘/',
        icon: Keyboard,
        keywords: 'shortcuts keyboard help keymap kuaijiejian bangzhu jianpan ?',
        run: () => window.dispatchEvent(new CustomEvent('kore:open-shortcuts-dialog')),
      },
    )

    if (inWorkbench && activeGroupId) {
      list.push({
        id: 'toggle-zoom',
        group: '视图与窗口',
        label: paneStore.zoomedGroupId() === activeGroupId ? '还原分屏大小' : '最大化当前面板',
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
          group: '当前会话',
          label: nextKind === 'chat' ? `以对话视图打开：${nm}` : `以终端视图打开：${nm}`,
          sub: '⌘⇧M',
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
        icon: terminalOnly ? Terminal : MessageSquare,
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
  }, [roster, open, fetchedAt])

  const filtered = useMemo(() => {
    const t = q.trim().toLowerCase()
    return t ? items.filter((it) => (it.label + ' ' + it.keywords).toLowerCase().includes(t)) : items
  }, [items, q])

  const selClamped = Math.min(sel, Math.max(0, filtered.length - 1))

  const runAt = (i: number) => {
    const it = filtered[i]
    if (!it) return
    if (it.confirmable) {
      it.run()
      return
    }
    setOpen(false)
    it.run()
  }

  const doConfirm = async () => {
    if (!confirm || busy) return
    setBusy(true)
    try {
      await confirm.run()
      setOpen(false)
    } catch (e) {
      toast.error('操作失败', { description: (e as Error).message })
    } finally {
      setBusy(false)
    }
  }

  // Group in render order while keeping a flat index for keyboard navigation.
  const groups: Array<{ name: string; items: Array<{ it: Item; idx: number }> }> = []
  filtered.forEach((it, idx) => {
    let g = groups.find((x) => x.name === it.group)
    if (!g) {
      g = { name: it.group, items: [] }
      groups.push(g)
    }
    g.items.push({ it, idx })
  })

  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogContent
        showCloseButton={false}
        className="top-[14%] max-w-[580px] translate-y-0 gap-0 overflow-hidden p-0"
        onEscapeKeyDown={(e) => {
          if (confirm) {
            e.preventDefault()
            setConfirm(null)
          }
        }}
      >
        <DialogTitle className="sr-only">命令面板</DialogTitle>
        <DialogDescription className="sr-only">搜索并打开会话、分屏、浏览器、文件或切换界面</DialogDescription>
        {confirm ? (
          <div
            className="flex flex-col gap-3 p-4"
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
            <div className="flex h-12 items-center gap-2.5 border-b px-3.5">
              <Search className="size-4 shrink-0 text-muted-foreground" />
              <input
                autoFocus
                value={q}
                onChange={(e) => {
                  setQ(e.target.value)
                  setSel(0)
                }}
                onKeyDown={(e) => {
                  if (e.key === 'ArrowDown') {
                    e.preventDefault()
                    setSel((s) => (s + 1) % Math.max(1, filtered.length))
                  } else if (e.key === 'ArrowUp') {
                    e.preventDefault()
                    setSel((s) => (s - 1 + filtered.length) % Math.max(1, filtered.length))
                  } else if (e.key === 'Enter') {
                    e.preventDefault()
                    runAt(selClamped)
                  }
                }}
                placeholder="搜索会话、命令…"
                className="placeholder:text-muted-foreground h-full min-w-0 flex-1 bg-transparent text-sm outline-none"
                aria-label="命令"
              />
            </div>
            <div ref={listRef} className="scrollbar-sleek max-h-[54vh] overflow-auto p-1.5" role="listbox">
              {filtered.length === 0 && <div className="text-muted-foreground p-6 text-center text-sm">没有匹配项</div>}
              {groups.map((g) => (
                <div key={g.name}>
                  <div className="text-muted-foreground px-2 pt-2 pb-1 text-[11px] font-medium tracking-wide">
                    {g.name}
                  </div>
                  {g.items.map(({ it, idx }) => {
                    const selected = idx === selClamped
                    const Icon = it.icon
                    return (
                      <div
                        key={it.id}
                        role="option"
                        aria-selected={selected}
                        onMouseMove={() => setSel(idx)}
                        data-sel={selected ? '1' : undefined}
                        onClick={() => runAt(idx)}
                        className={cn(
                          'group/item flex h-9 w-full cursor-pointer items-center gap-2.5 rounded-[10px] px-2.5 text-left text-[13px] transition-colors',
                          selected ? 'bg-accent text-accent-foreground' : 'text-foreground',
                        )}
                      >
                        {it.stateDot ? (
                          <StatusDot state={it.stateDot} />
                        ) : Icon ? (
                          <Icon className="text-muted-foreground size-4 shrink-0" />
                        ) : null}
                        <span className="min-w-0 flex-1 truncate">{it.label}</span>
                        {it.quickActions && it.quickActions.length > 0 && (
                          <div
                            className={cn(
                              'flex shrink-0 items-center gap-0.5 transition-opacity',
                              selected ? 'opacity-100' : 'opacity-0 group-hover/item:opacity-100',
                            )}
                          >
                            {it.quickActions.map((qa) => (
                              <button
                                key={qa.title}
                                type="button"
                                title={qa.title}
                                aria-label={qa.title}
                                onClick={(e) => {
                                  e.stopPropagation()
                                  setOpen(false)
                                  qa.run()
                                }}
                                className="text-muted-foreground hover:bg-background/80 hover:text-foreground flex size-6 items-center justify-center rounded-full transition-colors"
                              >
                                <qa.icon className="size-3.5" />
                              </button>
                            ))}
                          </div>
                        )}
                        {it.sub && (
                          <span className="text-muted-foreground max-w-[40%] shrink-0 truncate font-mono text-[11px]">{it.sub}</span>
                        )}
                      </div>
                    )
                  })}
                </div>
              ))}
            </div>
            <div className="text-muted-foreground flex items-center justify-between border-t border-border/60 bg-foreground/[0.02] px-3.5 py-2 text-[11px] dark:border-white/[0.07] dark:bg-white/[0.02]">
              <div className="flex items-center gap-2.5">
                <span className="inline-flex items-center gap-1">
                  <kbd className="rounded-md border border-border/75 bg-foreground/[0.05] px-1.5 py-0.5 font-mono text-[10px] leading-none dark:border-white/[0.1] dark:bg-white/[0.08]">↑↓</kbd>
                  <span>选择</span>
                </span>
                <span aria-hidden>·</span>
                <span className="inline-flex items-center gap-1">
                  <kbd className="rounded-md border border-border/75 bg-foreground/[0.05] px-1.5 py-0.5 font-mono text-[10px] leading-none dark:border-white/[0.1] dark:bg-white/[0.08]">↵</kbd>
                  <span>执行</span>
                </span>
                <span aria-hidden>·</span>
                <span className="inline-flex items-center gap-1">
                  <kbd className="rounded-md border border-border/75 bg-foreground/[0.05] px-1.5 py-0.5 font-mono text-[10px] leading-none dark:border-white/[0.1] dark:bg-white/[0.08]">Esc</kbd>
                  <span>关闭</span>
                </span>
              </div>
              <span className="tabular-nums">{filtered.length} 项</span>
            </div>
          </>
        )}
      </DialogContent>
    </Dialog>
  )
}
