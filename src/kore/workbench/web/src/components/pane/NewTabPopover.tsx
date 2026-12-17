import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import {
  ChevronRight,
  Folder,
  FolderOpen,
  Globe,
  Import,
  LayoutGrid,
  Loader2,
  MessageSquare,
  Plus,
  Search,
  Server,
  SlidersHorizontal,
  Terminal,
} from 'lucide-react'
import { Popover, PopoverAnchor, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { Hint } from '@/components/Hint'
import { BrandIcon, ProgramIcon } from '@/components/shell/ProgramIcon'
import { isSignalState, StatusDot } from '@/components/StatusDot'
import { useSessionLauncher } from '@/hooks/useSessionLauncher'
import { useAgentProfiles, type AgentProfile } from '@/lib/agents'
import type { RuntimeMode } from '@/lib/contracts.generated'
import {
  buildNodes,
  effectiveSessionCwd,
  effectiveSessionProgram,
  effectiveSessionProvider,
  emptyLabels,
  nodeName,
  nodeOrder,
  sessKey,
  sessionDisplayTitle,
  sessionLiveStatusLabel,
  sessionSupportsChatToggle,
  type NodeView,
} from '@/lib/kore'
import { paneStore } from '@/lib/pane/store'
import type { PaneTab } from '@/lib/pane/types'
import { normalizeProjectPath, projectBaseName, useProjectsState } from '@/lib/projects'
import { useRosterCtx } from '@/lib/roster-context'
import {
  isTerminalOnlyProvider,
  useProviderCapabilities,
} from '@/lib/runtime/client-runtime'
import { effectiveState, useSeenVersion } from '@/lib/seen'
import { openProjectFiles } from '@/lib/session-actions'
import { useAutoTitleMode } from '@/lib/term/settings'
import type { Session } from '@/lib/types'
import { cn } from '@/lib/utils'
import { normUrl } from '@/lib/wm/web'

const QUICK_PORTS = ['3000', '5173', '8000', '8080', '8427']

type RuntimeChoice = 'native-pty' | 'tmux' | 'structured'

const RUNTIME_MODE_OPTIONS: Array<{ value: RuntimeMode | ''; label: string }> = [
  { value: '', label: '默认权限' },
  { value: 'approval-required', label: '需审批' },
  { value: 'auto-accept-edits', label: '自动编辑' },
  { value: 'auto', label: '自动' },
  { value: 'full-access', label: '完全访问' },
]

export interface NewTabPopoverProps {
  groupId?: string
  activeTab?: PaneTab | null
  trigger?: ReactNode
  /** Visible non-trigger positioning anchor for controlled popovers opened from menus. */
  anchor?: ReactNode
  align?: 'start' | 'center' | 'end'
  side?: 'top' | 'right' | 'bottom' | 'left'
  hint?: string
  hintSide?: 'top' | 'right' | 'bottom' | 'left'
  asNewWorkspace?: boolean
  initialNodeIp?: string
  initialCwd?: string
  initialAdvanced?: boolean
  open?: boolean
  onOpenChange?: (open: boolean) => void
  onAfterAction?: () => void
}

export function NewTabPopover({
  groupId,
  activeTab = null,
  trigger,
  anchor,
  align = 'start',
  side,
  hint,
  hintSide = 'bottom',
  asNewWorkspace = false,
  initialNodeIp,
  initialCwd,
  initialAdvanced = false,
  open: controlledOpen,
  onOpenChange: controlledOnOpenChange,
  onAfterAction,
}: NewTabPopoverProps) {
  useSeenVersion()
  const autoTitleMode = useAutoTitleMode()
  const { roster, fetchedAt } = useRosterCtx()
  const projState = useProjectsState()
  const allProfiles = useAgentProfiles()
  const launcher = useSessionLauncher()

  const enabledProfiles = useMemo(() => {
    const list = allProfiles.filter((p) => p.enabled)
    return list.length > 0 ? list : allProfiles
  }, [allProfiles])

  const [uncontrolledOpen, setUncontrolledOpen] = useState(false)
  const open = controlledOpen ?? uncontrolledOpen
  const setOpen = (next: boolean) => {
    setUncontrolledOpen(next)
    controlledOnOpenChange?.(next)
  }

  const [selectedNodeIp, setSelectedNodeIp] = useState('')
  const [cwdInput, setCwdInput] = useState('~')
  const [advancedOpen, setAdvancedOpen] = useState(false)
  const [selectedProfileId, setSelectedProfileId] = useState<string>('shell')
  const [runtimeChoice, setRuntimeChoice] = useState<RuntimeChoice>('native-pty')
  const [customName, setCustomName] = useState('')
  const [modelInput, setModelInput] = useState('')
  const [runtimeMode, setRuntimeMode] = useState<RuntimeMode | ''>('')
  const [query, setQuery] = useState('')
  const [browserMode, setBrowserMode] = useState(false)
  const [urlInput, setUrlInput] = useState('')
  const [openingFiles, setOpeningFiles] = useState(false)
  const dirRef = useRef<HTMLInputElement>(null)
  const urlRef = useRef<HTMLInputElement>(null)

  const labels = roster?.labels || emptyLabels
  const nodes = useMemo<Record<string, NodeView>>(() => buildNodes(roster?.nodes || []), [roster])
  const nodeIps = useMemo(
    () => Object.keys(nodes).sort((a, b) => (nodeOrder(a, nodes) < nodeOrder(b, nodes) ? -1 : 1)),
    [nodes],
  )
  const unreachableSet = useMemo(
    () => new Set(roster?.unreachable_nodes || []),
    [roster?.unreachable_nodes],
  )
  const sessions = useMemo(() => roster?.sessions || [], [roster])
  const visible = paneStore.visibleSessionKeys()

  const activeSession = useMemo<Session | null>(() => {
    if (activeTab && (activeTab.kind === 'chat' || activeTab.kind === 'terminal')) {
      const hit = sessions.find(
        (s) => s.node_ip === activeTab.node_ip && s.name === activeTab.name,
      )
      if (hit) return hit
    }
    return null
  }, [activeTab, sessions])

  const defaultTarget = useMemo(
    () =>
      launcher.resolveTarget({
        contextSession: activeSession,
        nodeIp: initialNodeIp || (activeTab?.kind === 'files' ? activeTab.node_ip : undefined),
        cwd: initialCwd || (activeTab?.kind === 'files' ? activeTab.path : undefined),
      }),
    [launcher, activeSession, activeTab, initialNodeIp, initialCwd],
  )

  const activeProfile: AgentProfile | undefined = useMemo(() => {
    if (!advancedOpen) return enabledProfiles.find((p) => p.driver === 'shell')
    return (
      enabledProfiles.find((p) => p.id === selectedProfileId) ||
      enabledProfiles.find((p) => p.driver === 'shell') ||
      enabledProfiles[0]
    )
  }, [advancedOpen, enabledProfiles, selectedProfileId])

  const selectedDriver = advancedOpen ? activeProfile?.driver || 'shell' : 'shell'
  const isTerminalOnly = isTerminalOnlyProvider(selectedDriver)
  const providerCaps = useProviderCapabilities(selectedDriver)

  const initOnOpen = () => {
    setSelectedNodeIp(defaultTarget.nodeIp)
    setCwdInput(defaultTarget.cwd || '~')
    setAdvancedOpen(initialAdvanced)
    if (initialAdvanced) {
      const firstAgent = enabledProfiles.find((p) => p.driver !== 'shell') || enabledProfiles[0]
      setSelectedProfileId(firstAgent?.id || 'shell')
      setRuntimeChoice(
        (firstAgent?.default_runtime as RuntimeChoice) ||
          (firstAgent?.driver === 'shell' ? 'native-pty' : 'tmux'),
      )
    } else {
      const shellProf = enabledProfiles.find((p) => p.driver === 'shell')
      setSelectedProfileId(shellProf?.id || 'shell')
      setRuntimeChoice('native-pty')
    }
    setCustomName('')
    setModelInput('')
    setRuntimeMode('')
  }

  const handleOpenChange = (nextOpen: boolean) => {
    setOpen(nextOpen)
    if (nextOpen) {
      initOnOpen()
    } else {
      setQuery('')
      setBrowserMode(false)
      setAdvancedOpen(false)
      setUrlInput('')
      setOpeningFiles(false)
    }
  }

  // Sync defaults when opened programmatically via controlled `open` prop
  const prevOpenRef = useRef(open)
  useEffect(() => {
    if (open && !prevOpenRef.current) {
      initOnOpen()
    }
    prevOpenRef.current = open
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open])

  useEffect(() => {
    if (browserMode) {
      requestAnimationFrame(() => urlRef.current?.focus())
    }
  }, [browserMode])

  const effectiveNodeIp = selectedNodeIp || defaultTarget.nodeIp

  const handleSelectProfile = (p: AgentProfile) => {
    setSelectedProfileId(p.id)
    if (isTerminalOnlyProvider(p.driver)) {
      setRuntimeChoice(p.default_runtime === 'tmux' ? 'tmux' : 'native-pty')
    } else {
      setRuntimeChoice(
        p.default_runtime === 'structured' || p.default_runtime === 'tmux'
          ? p.default_runtime
          : 'native-pty',
      )
    }
  }

  // Recent/project directory pills for the chosen machine (saved projects + active session live_cwds + ~)
  const recentDirs = useMemo(() => {
    const seen = new Set<string>()
    const out: Array<{ path: string; label: string }> = []
    const push = (raw?: string, alias?: string) => {
      const norm = normalizeProjectPath(raw)
      if (!norm || seen.has(norm)) return
      seen.add(norm)
      out.push({ path: norm, label: alias || projectBaseName(norm) })
    }
    if (defaultTarget.cwd && defaultTarget.nodeIp === effectiveNodeIp) {
      push(defaultTarget.cwd)
    }
    for (const sp of projState.savedProjects) {
      if (!effectiveNodeIp || sp.node_ip === effectiveNodeIp) {
        push(sp.cwd, sp.alias)
      }
    }
    for (const s of sessions) {
      if (!effectiveNodeIp || s.node_ip === effectiveNodeIp) {
        push(effectiveSessionCwd(s))
      }
    }
    push('~', '~')
    return out.slice(0, 6)
  }, [defaultTarget.cwd, defaultTarget.nodeIp, effectiveNodeIp, projState.savedProjects, sessions])

  const filteredSessions = useMemo(() => {
    const q = query.trim().toLowerCase()
    const base = q
      ? sessions.filter((s) => {
          const title = sessionDisplayTitle(s, labels.sessions[sessKey(s)]?.name)
          const hay = `${title} ${s.name} ${effectiveSessionCwd(s)} ${nodeName(s.node_ip, nodes, labels)} ${effectiveSessionProvider(s)} ${s.fg_process || ''} ${s.first_prompt || ''}`.toLowerCase()
          return hay.includes(q)
        })
      : sessions
    const ctxIp = effectiveNodeIp || activeSession?.node_ip
    return [...base].sort((a, b) => {
      if (ctxIp) {
        const sameDiff = Number(b.node_ip === ctxIp) - Number(a.node_ip === ctxIp)
        if (sameDiff !== 0) return sameDiff
      }
      const na = nodeOrder(a.node_ip, nodes)
      const nb = nodeOrder(b.node_ip, nodes)
      return na < nb ? -1 : na > nb ? 1 : 0
    })
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sessions, query, labels, nodes, effectiveNodeIp, activeSession, autoTitleMode])

  const resolvedGroupId = groupId || paneStore.activeGroupId()

  // FIX P1-5: honor `asNewWorkspace` instead of silently clobbering active pane group!
  const openSessionInGroup = (s: Session, kind?: 'chat' | 'terminal') => {
    const label = sessionDisplayTitle(s, labels.sessions[sessKey(s)]?.name)
    paneStore.openSession(
      {
        node_ip: s.node_ip,
        name: s.name,
        writable: s.writable,
        label,
        node: nodeName(s.node_ip, nodes, labels),
        provider: effectiveSessionProvider(s),
        runtime: s.runtime,
        chatCapable: sessionSupportsChatToggle(s),
        cwd: s.live_cwd || s.cwd,
        kind: s.runtime === 'structured' ? 'chat' : kind,
      },
      asNewWorkspace ? undefined : { groupId: resolvedGroupId },
    )
    setOpen(false)
    onAfterAction?.()
  }

  const handleLaunch = async (overrideCwd?: string) => {
    const targetCwd = (overrideCwd ?? cwdInput).trim() || '~'
    const prof = advancedOpen ? activeProfile : undefined
    const provider = prof?.driver || 'shell'
    const effectiveRuntime: RuntimeChoice = advancedOpen
      ? isTerminalOnlyProvider(provider) && runtimeChoice === 'structured'
        ? 'native-pty'
        : runtimeChoice
      : 'native-pty'
    const view: 'terminal' | 'chat' =
      effectiveRuntime === 'structured'
        ? 'chat'
        : !isTerminalOnlyProvider(provider) && prof?.default_view === 'chat'
          ? 'chat'
          : 'terminal'

    const res = await launcher.launch({
      groupId: asNewWorkspace ? undefined : resolvedGroupId,
      nodeIp: effectiveNodeIp || undefined,
      cwd: targetCwd,
      name: advancedOpen ? customName.trim() : '',
      provider,
      runtime: effectiveRuntime,
      view,
      profile_id: prof?.id,
      binary: prof?.binary || undefined,
      extra_args: prof?.args && prof.args.length > 0 ? prof.args : undefined,
      env: prof?.env && Object.keys(prof.env).length > 0 ? prof.env : undefined,
      model: advancedOpen && !isTerminalOnlyProvider(provider) ? modelInput.trim() || undefined : undefined,
      runtime_mode:
        advancedOpen && !isTerminalOnlyProvider(provider) ? runtimeMode || undefined : undefined,
      asNewWorkspace,
      silentToast: !advancedOpen || provider === 'shell',
    })
    if (res.ok) {
      setOpen(false)
      onAfterAction?.()
    }
  }

  const handleOpenBrowser = (raw?: string) => {
    const target = (raw ?? urlInput).trim()
    if (asNewWorkspace) {
      const normalized = target ? normUrl(target) : ''
      paneStore.setMainMode('workbench')
      paneStore.createWorkspaceWithTab(
        { kind: 'browser', url: normalized },
        { node_ip: effectiveNodeIp || '', cwd: cwdInput.trim() || '~' },
      )
    } else {
      paneStore.openBrowser(target, { groupId: resolvedGroupId })
    }
    setOpen(false)
    onAfterAction?.()
  }

  const handleQuickFiles = async () => {
    const targetIp = effectiveNodeIp
    if (!targetIp) {
      setOpen(false)
      return
    }
    const targetNodeName = nodeName(targetIp, nodes, labels)
    const directCwd = cwdInput.trim().startsWith('/')
      ? cwdInput.trim()
      : activeSession && activeSession.node_ip === targetIp
        ? effectiveSessionCwd(activeSession)
        : ''
    setOpeningFiles(true)
    try {
      await openProjectFiles({
        nodeIp: targetIp,
        cwd: directCwd,
        nodeName: targetNodeName,
        groupId: asNewWorkspace ? undefined : resolvedGroupId,
        asNewWorkspace,
      })
    } finally {
      setOpeningFiles(false)
      setOpen(false)
      onAfterAction?.()
    }
  }

  const submitLabel =
    advancedOpen && selectedDriver !== 'shell'
      ? `启动 ${activeProfile?.name || selectedDriver}`
      : '新建终端'

  return (
    <Popover open={open} onOpenChange={handleOpenChange}>
      {anchor ? (
        <PopoverAnchor asChild>{anchor}</PopoverAnchor>
      ) : trigger ? (
        hint ? (
          <Hint label={hint} side={hintSide}>
            <PopoverTrigger asChild>{trigger}</PopoverTrigger>
          </Hint>
        ) : (
          <PopoverTrigger asChild>{trigger}</PopoverTrigger>
        )
      ) : (
        <Hint label={hint || '新建终端 / 标签'} side={hintSide}>
          <PopoverTrigger asChild>
            <button
              type="button"
              data-new-tab-trigger=""
              aria-label="新建终端或标签"
              className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground aria-expanded:bg-foreground/[0.1] flex size-7 shrink-0 items-center justify-center rounded-full transition-colors"
            >
              <Plus className="size-3.5" />
            </button>
          </PopoverTrigger>
        </Hint>
      )}
      <PopoverContent
        data-new-tab-popover=""
        align={align}
        side={side}
        sideOffset={6}
        className="w-[min(404px,calc(100vw-24px))] p-3 shadow-lg"
        onOpenAutoFocus={(e) => {
          e.preventDefault()
          dirRef.current?.focus()
          dirRef.current?.select()
        }}
      >
        <div className="flex flex-col gap-2.5">
          {/* REX-style Zero-Friction Primary Terminal & Agent Launcher */}
          <form
            onSubmit={(e) => {
              e.preventDefault()
              void handleLaunch()
            }}
            className="bg-muted/35 border-border/60 flex flex-col gap-2 rounded-xl border p-2.5"
          >
            {/* Machine selector (defaults to current/default/self) */}
            <div className="flex items-center gap-1.5">
              <span className="text-muted-foreground flex shrink-0 items-center gap-1 text-[11.5px] font-medium">
                <Server className="size-3 opacity-75" />
                机器
              </span>
              <div className="flex min-w-0 flex-1 items-center gap-1 overflow-x-auto [scrollbar-width:none] [&::-webkit-scrollbar]:hidden">
                {nodeIps.length > 0 ? (
                  nodeIps.map((ip) => {
                    const active = ip === effectiveNodeIp
                    const offline = unreachableSet.has(ip)
                    return (
                      <button
                        key={ip}
                        type="button"
                        onClick={() => {
                          if (ip !== effectiveNodeIp) {
                            setSelectedNodeIp(ip)
                            // FIX P2-4: reset cwdInput to '~' on machine switch so stale remote paths don't leak
                            setCwdInput(ip === defaultTarget.nodeIp ? defaultTarget.cwd || '~' : '~')
                          }
                        }}
                        className={cn(
                          'inline-flex h-6 shrink-0 items-center gap-1.5 rounded-full px-2.5 text-[11.5px] transition-colors',
                          active
                            ? 'bg-foreground text-background font-medium shadow-2xs'
                            : 'bg-background/80 text-muted-foreground hover:bg-accent hover:text-foreground border border-border/60',
                          offline && 'opacity-55',
                        )}
                      >
                        <span
                          className="size-1.5 shrink-0 rounded-full"
                          style={{
                            background: offline
                              ? 'var(--bad)'
                              : active
                                ? 'var(--ok)'
                                : nodes[ip]?.color || 'var(--ok)',
                          }}
                          aria-hidden
                        />
                        <span className="max-w-[96px] truncate">{nodeName(ip, nodes, labels)}</span>
                      </button>
                    )
                  })
                ) : (
                  <span className="text-muted-foreground text-[11.5px]">本机</span>
                )}
              </div>
            </div>

            {/* Directory input (auto-focused; Enter spawns immediately) */}
            <div className="flex items-center gap-1.5">
              <div className="bg-card border-border/75 focus-within:border-ring flex h-8 min-w-0 flex-1 items-center gap-1.5 rounded-lg border px-2.5 transition-colors">
                <Folder className="text-muted-foreground/70 size-3.5 shrink-0" />
                <input
                  ref={dirRef}
                  value={cwdInput}
                  onChange={(e) => setCwdInput(e.target.value)}
                  spellCheck={false}
                  autoComplete="off"
                  placeholder="~ 或工作目录路径"
                  aria-label="终端启动目录"
                  className="text-foreground placeholder:text-muted-foreground/65 min-w-0 flex-1 bg-transparent font-mono text-[12px] outline-none"
                />
              </div>
              <button
                type="submit"
                disabled={launcher.busy}
                className="bg-primary text-primary-foreground hover:bg-primary/90 inline-flex h-8 shrink-0 items-center gap-1.5 rounded-lg px-3 text-xs font-medium shadow-xs transition-colors disabled:opacity-60"
              >
                {launcher.busy ? (
                  <Loader2 className="size-3.5 animate-spin" />
                ) : (
                  <Terminal className="size-3.5" />
                )}
                <span className="max-w-[100px] truncate">{submitLabel}</span>
              </button>
            </div>

            {/* Quick recent-project directory pills */}
            {recentDirs.length > 0 && (
              <div className="flex flex-wrap items-center gap-1">
                {recentDirs.map((dir) => {
                  const isSelected = normalizeProjectPath(cwdInput) === dir.path
                  return (
                    <button
                      key={dir.path}
                      type="button"
                      title={dir.path}
                      onClick={() => {
                        setCwdInput(dir.path)
                        dirRef.current?.focus()
                      }}
                      className={cn(
                        'inline-flex max-w-[140px] items-center gap-1 rounded-md border px-1.5 py-0.5 font-mono text-[10.5px] transition-colors',
                        isSelected
                          ? 'bg-foreground/[0.09] text-foreground border-foreground/20 font-medium'
                          : 'bg-card/80 text-muted-foreground hover:bg-accent hover:text-foreground border-border/60',
                      )}
                    >
                      <span className="truncate">{dir.label}</span>
                    </button>
                  )
                })}
              </div>
            )}

            {/* Inline Expandable Advanced Options (Dynamic Agent Profiles, Runtime, Name, Model, Permissions) */}
            <div className="border-border/50 border-t pt-1.5">
              <button
                type="button"
                aria-expanded={advancedOpen}
                onClick={() => setAdvancedOpen((v) => !v)}
                className="text-muted-foreground hover:text-foreground flex w-full items-center gap-1 text-[11px] transition-colors"
              >
                <ChevronRight
                  className={cn('size-3 transition-transform duration-150', advancedOpen && 'rotate-90')}
                />
                <SlidersHorizontal className="size-3 opacity-75" />
                <span>高级选项（Agent / 运行时 / 模型与权限）</span>
              </button>
              {advancedOpen && (
                <div className="mt-2 flex flex-col gap-2">
                  {/* Dynamic Agent Profiles from useAgentProfiles() */}
                  <div className="flex flex-wrap gap-1">
                    {enabledProfiles.map((p) => {
                      const active = activeProfile?.id === p.id
                      return (
                        <button
                          key={p.id}
                          type="button"
                          onClick={() => handleSelectProfile(p)}
                          className={cn(
                            'inline-flex h-7 items-center gap-1.5 rounded-lg border px-2 text-xs transition-colors',
                            active
                              ? 'border-foreground/30 bg-foreground text-background font-medium shadow-2xs'
                              : 'border-border/65 bg-card text-foreground hover:bg-accent',
                          )}
                        >
                          <BrandIcon name={p.driver} size={13} colored={!active} />
                          <span className="max-w-[96px] truncate">{p.name}</span>
                        </button>
                      )
                    })}
                  </div>

                  {/* Runtime selector: native-pty / tmux / structured */}
                  <div className="flex items-center gap-1.5">
                    <span className="text-muted-foreground shrink-0 text-[11px]">运行时</span>
                    <div className="inline-flex flex-1 items-center gap-0.5 rounded-lg bg-foreground/[0.05] p-0.5">
                      {(
                        [
                          { id: 'native-pty', label: 'Native PTY', disabled: false },
                          { id: 'tmux', label: 'tmux', disabled: false },
                          { id: 'structured', label: '原生对话', disabled: isTerminalOnly },
                        ] as const
                      ).map((rt) => (
                        <button
                          key={rt.id}
                          type="button"
                          disabled={rt.disabled}
                          onClick={() => setRuntimeChoice(rt.id)}
                          className={cn(
                            'flex-1 rounded-md px-2 py-1 text-[11px] transition-colors disabled:pointer-events-none disabled:opacity-35',
                            runtimeChoice === rt.id
                              ? 'bg-background text-foreground font-medium shadow-2xs dark:bg-white/[0.14]'
                              : 'text-muted-foreground hover:text-foreground',
                          )}
                        >
                          {rt.label}
                        </button>
                      ))}
                    </div>
                  </div>

                  {/* Optional custom name + Model / Permission mode */}
                  <div className="grid grid-cols-2 gap-1.5">
                    <input
                      value={customName}
                      onChange={(e) => setCustomName(e.target.value)}
                      placeholder="会话名（可选，留空自动）"
                      aria-label="自定义会话名"
                      className="bg-card border-border/70 text-foreground placeholder:text-muted-foreground/65 h-7 rounded-md border px-2 text-[11.5px] outline-none focus:border-ring"
                    />
                    {!isTerminalOnly ? (
                      <select
                        aria-label="权限模式"
                        value={runtimeMode}
                        onChange={(e) => setRuntimeMode(e.target.value as RuntimeMode | '')}
                        className="bg-card border-border/70 text-foreground h-7 rounded-md border px-2 text-[11.5px] outline-none focus:border-ring"
                      >
                        {RUNTIME_MODE_OPTIONS.map((opt) => (
                          <option key={opt.value} value={opt.value}>
                            {opt.label}
                          </option>
                        ))}
                      </select>
                    ) : (
                      <button
                        type="button"
                        onClick={() => {
                          setOpen(false)
                          window.dispatchEvent(
                            new CustomEvent('kore:open-host-manager', { detail: { tab: 'adopt' } }),
                          )
                        }}
                        className="text-muted-foreground hover:bg-accent hover:text-foreground border-border/65 inline-flex h-7 items-center justify-center gap-1 rounded-md border px-2 text-[11px] transition-colors"
                      >
                        <Import className="size-3" />
                        <span>接管 tmux</span>
                      </button>
                    )}
                  </div>

                  {!isTerminalOnly && (
                    <div className="flex items-center gap-1.5">
                      <input
                        value={modelInput}
                        onChange={(e) => setModelInput(e.target.value)}
                        list="kore-popover-models"
                        placeholder="模型覆盖（可选，留空使用默认）"
                        aria-label="模型名称"
                        className="bg-card border-border/70 text-foreground placeholder:text-muted-foreground/65 h-7 min-w-0 flex-1 rounded-md border px-2 font-mono text-[11px] outline-none focus:border-ring"
                      />
                      {providerCaps.default_models.length > 0 && (
                        <datalist id="kore-popover-models">
                          {providerCaps.default_models.map((m) => (
                            <option key={m} value={m} />
                          ))}
                        </datalist>
                      )}
                      <button
                        type="button"
                        onClick={() => {
                          setOpen(false)
                          window.dispatchEvent(
                            new CustomEvent('kore:open-host-manager', { detail: { tab: 'adopt' } }),
                          )
                        }}
                        className="text-muted-foreground hover:bg-accent hover:text-foreground inline-flex h-7 shrink-0 items-center gap-1 rounded-md px-2 text-[11px] transition-colors"
                      >
                        <Import className="size-3" />
                        <span>接管 tmux</span>
                      </button>
                    </div>
                  )}
                </div>
              )}
            </div>
          </form>

          {/* Secondary pane utilities: Browser / Files / Overview */}
          <div className="grid grid-cols-3 gap-1">
            <button
              type="button"
              onClick={() => setBrowserMode((v) => !v)}
              className={cn(
                'hover:bg-accent/80 border-border/60 flex h-8 items-center justify-center gap-1.5 rounded-lg border px-2 text-xs font-medium transition-colors',
                browserMode
                  ? 'bg-accent border-ring/50 text-foreground'
                  : 'bg-muted/25 text-muted-foreground hover:text-foreground',
              )}
            >
              <Globe className="size-3.5 text-[var(--info)]" />
              <span>浏览器</span>
            </button>
            <button
              type="button"
              disabled={openingFiles}
              onClick={() => void handleQuickFiles()}
              className="hover:bg-accent/80 border-border/60 bg-muted/25 text-muted-foreground hover:text-foreground flex h-8 items-center justify-center gap-1.5 rounded-lg border px-2 text-xs font-medium transition-colors disabled:opacity-60"
            >
              {openingFiles ? (
                <Loader2 className="size-3.5 animate-spin" />
              ) : (
                <FolderOpen className="size-3.5 text-[var(--brand)]" />
              )}
              <span>文件</span>
            </button>
            <button
              type="button"
              onClick={() => {
                if (asNewWorkspace) {
                  paneStore.setMainMode('overview')
                } else {
                  paneStore.openTab({ kind: 'overview' }, { groupId: resolvedGroupId })
                }
                setOpen(false)
                onAfterAction?.()
              }}
              className="hover:bg-accent/80 border-border/60 bg-muted/25 text-muted-foreground hover:text-foreground flex h-8 items-center justify-center gap-1.5 rounded-lg border px-2 text-xs font-medium transition-colors"
            >
              <LayoutGrid className="size-3.5" />
              <span>总览</span>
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
                      // FIX P2-4: keep outer popover open when dismissing nested browser input
                      e.preventDefault()
                      e.stopPropagation()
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

          {/* Existing active sessions quick-switch */}
          {sessions.length > 0 && (
            <div className="border-border/55 flex flex-col gap-1.5 border-t pt-2">
              <div className="relative">
                <Search className="text-muted-foreground pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2" />
                <input
                  value={query}
                  onChange={(e) => setQuery(e.target.value)}
                  placeholder="切换到已有终端或对话…"
                  aria-label="搜索会话"
                  className="bg-muted/40 text-foreground placeholder:text-muted-foreground border-border/55 h-7.5 w-full rounded-lg border pr-2.5 pl-8 text-xs outline-none focus:border-ring"
                />
              </div>

              <div className="scrollbar-sleek flex max-h-[196px] flex-col gap-0.5 overflow-y-auto pr-0.5">
                {filteredSessions.map((s) => {
                  const st = effectiveState(s, visible, fetchedAt)
                  const isStructured = s.runtime === 'structured'
                  const canChat = isStructured || sessionSupportsChatToggle(s)
                  const title = sessionDisplayTitle(s, labels.sessions[sessKey(s)]?.name)
                  const statusSub = sessionLiveStatusLabel(s, st)
                  const prog = effectiveSessionProgram(s)
                  return (
                    <div
                      key={sessKey(s)}
                      title={`${title} · ${effectiveSessionCwd(s)} (${s.name})`}
                      className="group/row hover:bg-accent/75 flex min-h-9 items-center gap-2 rounded-lg px-2 py-1 transition-colors"
                    >
                      <button
                        type="button"
                        onClick={() => openSessionInGroup(s)}
                        className="flex min-w-0 flex-1 items-center gap-2 text-left"
                      >
                        <span className="relative flex shrink-0 items-center justify-center">
                          <ProgramIcon program={prog} size="xs" />
                          {isSignalState(st) && (
                            <span className="absolute -top-0.5 -right-0.5">
                              <StatusDot state={st} className="size-1.5" />
                            </span>
                          )}
                        </span>
                        <span className="flex min-w-0 flex-1 flex-col">
                          <span className="text-foreground truncate text-[12.5px] font-medium leading-4">
                            {title}
                          </span>
                          <span className="text-muted-foreground/75 truncate text-[10.5px] leading-3.5">
                            {statusSub}
                            {nodeIps.length > 1 ? ` · ${nodeName(s.node_ip, nodes, labels)}` : ''}
                          </span>
                        </span>
                      </button>
                      <div className="flex shrink-0 items-center gap-1">
                        {canChat && (
                          <button
                            type="button"
                            onClick={() => openSessionInGroup(s, 'chat')}
                            title="以对话视图打开"
                            className="text-muted-foreground hover:bg-background hover:text-foreground border-transparent hover:border-border/70 flex h-6 items-center gap-1 rounded-md border px-1.5 text-[11px] transition-colors"
                          >
                            <MessageSquare className="size-3 text-[var(--claude)]" />
                            <span>对话</span>
                          </button>
                        )}
                        {!isStructured && (
                          <button
                            type="button"
                            onClick={() => openSessionInGroup(s, 'terminal')}
                            title="以终端视图打开"
                            className="text-muted-foreground hover:bg-background hover:text-foreground border-transparent hover:border-border/70 flex h-6 items-center gap-1 rounded-md border px-1.5 text-[11px] transition-colors"
                          >
                            <Terminal className="size-3" />
                            <span>终端</span>
                          </button>
                        )}
                      </div>
                    </div>
                  )
                })}
                {filteredSessions.length === 0 && (
                  <div className="text-muted-foreground py-4 text-center text-xs">
                    没有匹配的会话
                  </div>
                )}
              </div>
            </div>
          )}
        </div>
      </PopoverContent>
    </Popover>
  )
}
