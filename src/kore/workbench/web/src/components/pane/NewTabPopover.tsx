import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import {
  FolderOpen,
  Globe,
  LayoutGrid,
  Loader2,
  MessageSquare,
  Plus,
  Search,
  Terminal,
} from 'lucide-react'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { isSignalState, StatusDot } from '@/components/StatusDot'
import { Hint } from '@/components/Hint'
import { useQuickTerminal } from '@/hooks/useQuickTerminal'
import { apiGet } from '@/lib/api'
import { buildNodes, emptyLabels, nodeName, nodeOrder, sessKey, sessName, type NodeView } from '@/lib/kore'
import { paneStore } from '@/lib/pane/store'
import type { PaneTab } from '@/lib/pane/types'
import { useRosterCtx } from '@/lib/roster-context'
import { isTerminalOnlyProvider } from '@/lib/runtime/client-runtime'
import { effectiveState, useSeenVersion } from '@/lib/seen'
import type { Session } from '@/lib/types'
import { openLaunch } from '@/lib/ui'
import { cn } from '@/lib/utils'

const QUICK_PORTS = ['3000', '5173', '8000', '8080', '8427']

export interface NewTabPopoverProps {
  groupId: string
  activeTab?: PaneTab | null
  trigger?: ReactNode
  align?: 'start' | 'center' | 'end'
}

export function NewTabPopover({
  groupId,
  activeTab = null,
  trigger,
  align = 'start',
}: NewTabPopoverProps) {
  useSeenVersion()
  const { roster, fetchedAt } = useRosterCtx()
  const [open, setOpen] = useState(false)
  const [query, setQuery] = useState('')
  const [browserMode, setBrowserMode] = useState(false)
  const [urlInput, setUrlInput] = useState('')
  const [openingFiles, setOpeningFiles] = useState(false)
  const quickTerm = useQuickTerminal()
  const urlRef = useRef<HTMLInputElement>(null)
  const searchRef = useRef<HTMLInputElement>(null)

  const prefix = roster?.prefix || 'kore-'
  const labels = roster?.labels || emptyLabels
  const nodes = useMemo<Record<string, NodeView>>(() => buildNodes(roster?.nodes || []), [roster])
  const sessions = useMemo(() => roster?.sessions || [], [roster])
  const visible = paneStore.visibleSessionKeys()

  // Resolve the context session (from active tab in this group, else first session)
  const activeSession = useMemo<Session | null>(() => {
    if (activeTab && (activeTab.kind === 'chat' || activeTab.kind === 'terminal')) {
      const hit = sessions.find(
        (s) => s.node_ip === activeTab.node_ip && s.name === activeTab.name,
      )
      if (hit) return hit
    }
    return null
  }, [activeTab, sessions])

  const termTarget = quickTerm.resolveTarget({
    contextSession: activeSession,
    nodeIp: activeTab?.kind === 'files' ? activeTab.node_ip : undefined,
    cwd: activeTab?.kind === 'files' ? activeTab.path : undefined,
  })

  const defaultChatSession = useMemo<Session | null>(() => {
    return activeSession || sessions[0] || null
  }, [activeSession, sessions])

  useEffect(() => {
    if (!open) {
      setQuery('')
      setBrowserMode(false)
      setUrlInput('')
      setOpeningFiles(false)
    }
  }, [open])

  useEffect(() => {
    if (browserMode) {
      requestAnimationFrame(() => urlRef.current?.focus())
    }
  }, [browserMode])

  const filteredSessions = useMemo(() => {
    const q = query.trim().toLowerCase()
    const base = q
      ? sessions.filter((s) => {
          const hay = `${sessName(s, labels, prefix)} ${s.name} ${nodeName(s.node_ip, nodes, labels)} ${s.provider || ''}`.toLowerCase()
          return hay.includes(q)
        })
      : sessions
    const ctxIp = activeSession?.node_ip
    return [...base].sort((a, b) => {
      if (ctxIp) {
        const sameDiff = Number(b.node_ip === ctxIp) - Number(a.node_ip === ctxIp)
        if (sameDiff !== 0) return sameDiff
      }
      const na = nodeOrder(a.node_ip, nodes)
      const nb = nodeOrder(b.node_ip, nodes)
      return na < nb ? -1 : na > nb ? 1 : 0
    })
  }, [sessions, query, labels, prefix, nodes, activeSession])

  const openSessionInGroup = (s: Session, kind?: 'chat' | 'terminal') => {
    paneStore.openSession(
      {
        node_ip: s.node_ip,
        name: s.name,
        writable: s.writable,
        label: sessName(s, labels, prefix),
        node: nodeName(s.node_ip, nodes, labels),
        provider: s.provider,
        runtime: s.runtime,
        kind: s.runtime === 'structured' ? 'chat' : kind,
      },
      { groupId },
    )
    setOpen(false)
  }

  const handleQuickChat = () => {
    if (defaultChatSession) {
      openSessionInGroup(defaultChatSession, 'chat')
    } else {
      setOpen(false)
      openLaunch('new')
    }
  }

  const handleQuickTerminal = async () => {
    const ok = await quickTerm.spawn({
      groupId,
      contextSession: activeSession,
      nodeIp: activeTab?.kind === 'files' ? activeTab.node_ip : undefined,
      cwd: activeTab?.kind === 'files' ? activeTab.path : undefined,
    })
    if (ok) setOpen(false)
  }

  const handleOpenBrowser = (raw?: string) => {
    const target = (raw ?? urlInput).trim()
    paneStore.openBrowser(target, { groupId })
    setOpen(false)
  }

  const handleQuickFiles = async () => {
    const selfIp = Object.values(nodes).find((n) => n.self)?.ip || Object.keys(nodes)[0] || ''
    const targetIp =
      activeSession?.node_ip ||
      (activeTab && activeTab.kind === 'files' ? activeTab.node_ip : '') ||
      selfIp
    if (!targetIp) {
      setOpen(false)
      return
    }
    const targetNodeName = nodeName(targetIp, nodes, labels)
    const directCwd = activeSession?.live_cwd || activeSession?.cwd
    if (directCwd) {
      paneStore.openFiles(
        { node_ip: targetIp, root: directCwd, path: directCwd, nodeName: targetNodeName },
        { groupId },
      )
      setOpen(false)
      return
    }

    setOpeningFiles(true)
    try {
      const d = await apiGet<{ ok: boolean; roots?: Array<{ label: string; path: string }> }>(
        '/api/kore/fs/roots?node_ip=' + encodeURIComponent(targetIp),
      )
      const roots = d.ok && Array.isArray(d.roots) ? d.roots : []
      let picked = roots[0]?.path || ''
      if (activeSession) {
        const bare = activeSession.name.startsWith(prefix)
          ? activeSession.name.slice(prefix.length)
          : activeSession.name
        const matched = roots.find((r) => String(r.label || '').split(' · ')[0] === bare)
        if (matched?.path) picked = matched.path
      }
      if (picked) {
        paneStore.openFiles(
          { node_ip: targetIp, root: picked, path: picked, nodeName: targetNodeName },
          { groupId },
        )
      }
    } catch {
      /* ignore transient fetch failure */
    } finally {
      setOpeningFiles(false)
      setOpen(false)
    }
  }

  return (
    <Popover open={open} onOpenChange={setOpen}>
      {trigger ? (
        <PopoverTrigger asChild>{trigger}</PopoverTrigger>
      ) : (
        <Hint label="新建标签">
          <PopoverTrigger asChild>
            <button
              type="button"
              aria-label="新建标签"
              className="text-muted-foreground hover:bg-muted/80 hover:text-foreground aria-expanded:bg-muted flex size-7 shrink-0 items-center justify-center rounded-lg transition-colors"
            >
              <Plus className="size-4" />
            </button>
          </PopoverTrigger>
        </Hint>
      )}
      <PopoverContent
        align={align}
        sideOffset={6}
        className="w-[376px] p-3 shadow-lg"
        onOpenAutoFocus={(e) => {
          e.preventDefault()
          searchRef.current?.focus()
        }}
      >
        <div className="flex flex-col gap-2">
          {/* 2x2 Quick-action tiles */}
          <div className="grid grid-cols-2 gap-1.5">
            <button
              type="button"
              onClick={handleQuickChat}
              className="hover:bg-accent/80 border-border/60 bg-muted/35 flex items-center gap-2.5 rounded-lg border px-3 py-2.5 text-left transition-colors"
            >
              <span className="bg-[var(--claude)]/12 text-[var(--claude)] flex size-8 shrink-0 items-center justify-center rounded-lg">
                <MessageSquare className="size-4" />
              </span>
              <span className="min-w-0 flex-1">
                <span className="block truncate text-[13.5px] font-medium">对话</span>
                <span className="text-muted-foreground block truncate text-xs">
                  {defaultChatSession ? sessName(defaultChatSession, labels, prefix) : '新建会话'}
                </span>
              </span>
            </button>

            <button
              type="button"
              disabled={quickTerm.busy}
              onClick={() => void handleQuickTerminal()}
              className="hover:bg-accent/80 border-border/60 bg-muted/35 flex items-center gap-2.5 rounded-lg border px-3 py-2.5 text-left transition-colors disabled:opacity-60"
            >
              <span className="bg-ok-bg text-ok flex size-8 shrink-0 items-center justify-center rounded-lg">
                {quickTerm.busy ? (
                  <Loader2 className="size-4 animate-spin" />
                ) : (
                  <Terminal className="size-4" />
                )}
              </span>
              <span className="min-w-0 flex-1">
                <span className="block truncate text-[13.5px] font-medium">终端</span>
                <span className="text-muted-foreground block truncate text-xs">
                  {quickTerm.busy
                    ? '正在启动新终端…'
                    : termTarget.nodeIp
                      ? `新开 Shell · ${termTarget.cwdBase}`
                      : '新开独立终端'}
                </span>
              </span>
            </button>

            <button
              type="button"
              onClick={() => setBrowserMode((v) => !v)}
              className={cn(
                'hover:bg-accent/80 border-border/60 flex items-center gap-2.5 rounded-lg border px-3 py-2.5 text-left transition-colors',
                browserMode ? 'bg-accent border-ring/50' : 'bg-muted/35',
              )}
            >
              <span className="bg-info-bg text-info flex size-8 shrink-0 items-center justify-center rounded-lg">
                <Globe className="size-4" />
              </span>
              <span className="min-w-0 flex-1">
                <span className="block truncate text-[13.5px] font-medium">浏览器</span>
                <span className="text-muted-foreground block truncate text-xs">端口 / 内部页</span>
              </span>
            </button>

            <button
              type="button"
              disabled={openingFiles}
              onClick={handleQuickFiles}
              className="hover:bg-accent/80 border-border/60 bg-muted/35 flex items-center gap-2.5 rounded-lg border px-3 py-2.5 text-left transition-colors disabled:opacity-60"
            >
              <span className="bg-brand-bg text-brand flex size-8 shrink-0 items-center justify-center rounded-lg">
                {openingFiles ? (
                  <Loader2 className="size-4 animate-spin" />
                ) : (
                  <FolderOpen className="size-4" />
                )}
              </span>
              <span className="min-w-0 flex-1">
                <span className="block truncate text-[13.5px] font-medium">文件</span>
                <span className="text-muted-foreground block truncate text-xs">
                  {activeSession?.live_cwd
                    ? activeSession.live_cwd.split('/').filter(Boolean).pop() || '/'
                    : '工作目录'}
                </span>
              </span>
            </button>
          </div>

          {/* Inline Browser URL/port input when expanded */}
          {browserMode && (
            <div className="bg-muted/40 border-border/60 flex flex-col gap-1.5 rounded-lg border p-2">
              <div className="flex items-center gap-1.5">
                <input
                  ref={urlRef}
                  value={urlInput}
                  onChange={(e) => setUrlInput(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter') {
                      e.preventDefault()
                      handleOpenBrowser()
                    } else if (e.key === 'Escape') {
                      setBrowserMode(false)
                    }
                  }}
                  spellCheck={false}
                  autoComplete="off"
                  placeholder="5173、localhost:3000 或 http://..."
                  className="bg-card text-foreground placeholder:text-muted-foreground h-7 min-w-0 flex-1 rounded-md border border-border px-2 text-xs outline-none focus:border-ring"
                />
                <button
                  type="button"
                  onClick={() => handleOpenBrowser()}
                  className="bg-primary text-primary-foreground hover:bg-primary/90 h-7 shrink-0 rounded-md px-2.5 text-xs font-medium transition-colors"
                >
                  打开
                </button>
              </div>
              <div className="flex flex-wrap items-center gap-1">
                {QUICK_PORTS.map((port) => (
                  <button
                    key={port}
                    type="button"
                    onClick={() => handleOpenBrowser(port)}
                    className="bg-card hover:bg-accent text-muted-foreground hover:text-foreground border-border/70 rounded border px-1.5 py-0.5 font-mono text-[10.5px] transition-colors"
                  >
                    :{port}
                  </button>
                ))}
                <button
                  type="button"
                  onClick={() => handleOpenBrowser('')}
                  className="text-muted-foreground hover:text-foreground ml-auto text-[10.5px] underline-offset-2 hover:underline"
                >
                  空白预览
                </button>
              </div>
            </div>
          )}

          {/* Searchable session list */}
          <div className="relative">
            <Search className="text-muted-foreground pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2" />
            <input
              ref={searchRef}
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder="搜索会话或机器…"
              aria-label="搜索会话"
              className="bg-muted/45 text-foreground placeholder:text-muted-foreground border-border/60 h-8.5 w-full rounded-lg border pr-3 pl-8 text-[13px] outline-none focus:border-ring"
            />
          </div>

          <div className="scrollbar-sleek flex max-h-[240px] flex-col gap-0.5 overflow-y-auto pr-0.5">
            {filteredSessions.map((s) => {
              const st = effectiveState(s, visible, fetchedAt)
              const isStructured = s.runtime === 'structured'
              return (
                <div
                  key={sessKey(s)}
                  className="group/row hover:bg-accent/75 flex h-9 items-center gap-2 rounded-lg px-2 transition-colors"
                >
                  <button
                    type="button"
                    onClick={() => openSessionInGroup(s)}
                    className="flex min-w-0 flex-1 items-center gap-2 text-left"
                  >
                    {isSignalState(st) ? (
                      <StatusDot state={st} />
                    ) : isTerminalOnlyProvider(s.provider) ? (
                      <Terminal className="size-3.5 shrink-0 text-muted-foreground/65" />
                    ) : (
                      <MessageSquare className="size-3.5 shrink-0 text-muted-foreground/65" />
                    )}
                    <span className="text-foreground min-w-0 truncate text-[13.5px] font-medium">
                      {sessName(s, labels, prefix)}
                    </span>
                    <span className="text-muted-foreground/80 shrink-0 text-xs">
                      {nodeName(s.node_ip, nodes, labels)}
                    </span>
                  </button>
                  <div className="flex shrink-0 items-center gap-1">
                    <button
                      type="button"
                      onClick={() => openSessionInGroup(s, 'chat')}
                      title="以对话标签打开"
                      className="text-muted-foreground hover:bg-background hover:text-foreground border-transparent hover:border-border/70 flex h-6 items-center gap-1 rounded-md border px-2 text-xs transition-colors"
                    >
                      <MessageSquare className="size-3.5 text-[var(--claude)]" />
                      <span>对话</span>
                    </button>
                    {!isStructured && (
                      <button
                        type="button"
                        onClick={() => openSessionInGroup(s, 'terminal')}
                        title="以终端标签打开"
                        className="text-muted-foreground hover:bg-background hover:text-foreground border-transparent hover:border-border/70 flex h-6 items-center gap-1 rounded-md border px-2 text-xs transition-colors"
                      >
                        <Terminal className="size-3.5" />
                        <span>终端</span>
                      </button>
                    )}
                  </div>
                </div>
              )
            })}
            {filteredSessions.length === 0 && (
              <div className="text-muted-foreground py-5 text-center text-xs">
                {sessions.length ? '没有匹配的会话' : '暂无活跃会话'}
              </div>
            )}
          </div>

          {/* Footer actions */}
          <div className="border-border/60 flex items-center gap-1.5 border-t pt-2">
            <button
              type="button"
              onClick={() => {
                setOpen(false)
                openLaunch('new')
              }}
              className="hover:bg-accent text-foreground flex flex-1 items-center justify-center gap-1 rounded-md px-2 py-1.5 text-xs font-medium transition-colors"
            >
              <Plus className="size-3.5" />
              新建会话
            </button>
            <div className="bg-border/70 h-4 w-px" />
            <button
              type="button"
              onClick={() => {
                paneStore.openTab({ kind: 'overview' }, { groupId })
                setOpen(false)
              }}
              className="hover:bg-accent text-muted-foreground hover:text-foreground flex flex-1 items-center justify-center gap-1 rounded-md px-2 py-1.5 text-xs transition-colors"
            >
              <LayoutGrid className="size-3.5" />
              打开总览标签
            </button>
          </div>
        </div>
      </PopoverContent>
    </Popover>
  )
}
