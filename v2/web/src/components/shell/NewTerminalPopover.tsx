import { useEffect, useMemo, useRef, useState } from 'react'
import {
  Bot,
  ChevronRight,
  Columns2,
  Folder,
  FolderOpen,
  Globe,
  Loader2,
  PictureInPicture2,
  Rows2,
  Search,
  Server,
  SlidersHorizontal,
  Terminal,
  AppWindow,
} from 'lucide-react'
import { toast } from 'sonner'
import { ACP_QUICK_AGENTS, buildAcpBridgeCommand, inferAcpProvider, splitShellTokens } from '@/core/acp'
import { appStore, useAppStore } from '@/core/store'
import { useI18n } from '@/core/useI18n'
import { cn, normalizePath } from '@/core/utils'
import { BrandIcon, ProgramIcon } from '@/components/icons/ProgramIcon'
import { StatusDot, isSignalState } from '@/components/icons/StatusDot'
import {
  basenameOf,
  effectiveSessionState,
  humanSessionTitle,
  nodeDotColor,
  sessionProvider,
  statusLabel,
} from '@/components/shell/helpers'

const QUICK_PORTS = ['3000', '5173', '8000', '8080', '8427']

const PRESETS = [
  { id: 'shell', label: 'Shell', driver: 'shell' },
  { id: 'claude', label: 'Claude', driver: 'claude', command: ['claude'], acpCmd: 'claude-code-acp' },
  { id: 'codex', label: 'Codex', driver: 'codex', command: ['codex'], acpCmd: 'codex-acp' },
  { id: 'agy', label: 'AGY', driver: 'antigravity', command: ['agy'], acpCmd: 'agy' },
  { id: 'gemini', label: 'Gemini', driver: 'gemini', command: ['gemini'], acpCmd: 'gemini --experimental-acp' },
  { id: 'opencode', label: 'OpenCode', driver: 'opencode', command: ['opencode'], acpCmd: 'opencode acp' },
  { id: 'acp', label: 'ACP Bridge', driver: 'acp', acpCmd: 'claude-code-acp' },
] as const

type FlavorChoice = 'terminal' | 'file' | 'browser'
type PlacementChoice = 'tab' | 'split-right' | 'split-down' | 'floating'

function normalizePreviewUrl(raw: string): string {
  const s = raw.trim()
  if (!s) return ''
  if (/^\d{2,5}$/.test(s)) return `http://127.0.0.1:${s}`
  return /^https?:\/\//i.test(s) ? s : `http://${s}`
}

export function NewTerminalPopover({
  open,
  onClose,
  defaultNodeIp,
  defaultCwd,
  split,
  mobile = false,
  anchorClassName,
  onAfterAction,
}: {
  open: boolean
  onClose: () => void
  defaultNodeIp?: string
  defaultCwd?: string
  split?: 'right' | 'down'
  mobile?: boolean
  anchorClassName?: string
  onAfterAction?: () => void
}) {
  const snap = useAppStore()
  const { t, lang } = useI18n()
  const nodes = snap.roster?.nodes ?? []
  const sessions = snap.roster?.sessions ?? []
  const unreachable = useMemo(
    () => new Set(snap.roster?.unreachable_nodes ?? []),
    [snap.roster?.unreachable_nodes],
  )
  const fallbackNode =
    defaultNodeIp ||
    snap.nodeFilter ||
    snap.prefs.defaultNodeIp ||
    nodes.find((n) => n.self)?.node_ip ||
    nodes[0]?.node_ip ||
    ''

  const hasActiveSession = snap.model.sessions.length > 0

  const [flavor, setFlavor] = useState<FlavorChoice>('terminal')
  const [placement, setPlacement] = useState<PlacementChoice>(() =>
    split === 'right' ? 'split-right' : split === 'down' ? 'split-down' : 'tab',
  )
  const [nodeIp, setNodeIp] = useState(fallbackNode)
  const [cwd, setCwd] = useState(defaultCwd || snap.prefs.defaultCwd || '~')
  const [advancedOpen, setAdvancedOpen] = useState(false)
  const [presetId, setPresetId] = useState<string>('shell')
  const [acpBridge, setAcpBridge] = useState(false)
  const [acpCmd, setAcpCmd] = useState('claude-code-acp')
  const [customCmd, setCustomCmd] = useState('')
  const [customName, setCustomName] = useState('')
  const [urlInput, setUrlInput] = useState('')
  const [query, setQuery] = useState('')
  const [launching, setLaunching] = useState(false)
  const panelRef = useRef<HTMLDivElement>(null)
  const cwdRef = useRef<HTMLInputElement>(null)
  const acpInputRef = useRef<HTMLInputElement>(null)
  const urlRef = useRef<HTMLInputElement>(null)

  useEffect(() => {
    if (!open) return
    setFlavor('terminal')
    setPlacement(split === 'right' ? 'split-right' : split === 'down' ? 'split-down' : 'tab')
    setNodeIp(fallbackNode)
    setCwd(defaultCwd || snap.prefs.defaultCwd || '~')
    setAdvancedOpen(false)
    setPresetId('shell')
    setAcpBridge(false)
    setAcpCmd('claude-code-acp')
    setCustomCmd('')
    setCustomName('')
    setUrlInput('')
    setQuery('')
    setLaunching(false)
    const timer = window.setTimeout(() => { cwdRef.current?.focus(); cwdRef.current?.select() }, 20)
    const onKey = (e: KeyboardEvent) => { if (e.key === 'Escape') { e.preventDefault(); onClose() } }
    const onDown = (e: MouseEvent) => {
      if (panelRef.current && !panelRef.current.contains(e.target as Node)) onClose()
    }
    window.addEventListener('keydown', onKey)
    window.addEventListener('mousedown', onDown)
    return () => {
      window.clearTimeout(timer)
      window.removeEventListener('keydown', onKey)
      window.removeEventListener('mousedown', onDown)
    }
  }, [open, fallbackNode, defaultCwd, snap.prefs.defaultCwd, split, onClose])

  useEffect(() => {
    if (!open) return
    if (flavor === 'browser') requestAnimationFrame(() => urlRef.current?.focus())
    else requestAnimationFrame(() => cwdRef.current?.focus())
  }, [flavor, open])

  const recentDirs = useMemo(() => {
    const out: Array<{ path: string; label: string }> = []
    const seen = new Set<string>()
    const add = (raw?: string, alias?: string) => {
      const norm = normalizePath(raw || '')
      if (!norm || seen.has(norm)) return
      seen.add(norm)
      out.push({ path: norm, label: alias || basenameOf(norm) })
    }
    for (const d of snap.recentDirs[nodeIp] ?? []) add(d)
    for (const p of snap.savedProjects) if (!nodeIp || p.node_ip === nodeIp) add(p.cwd, p.alias)
    for (const s of sessions) if (!nodeIp || s.node_ip === nodeIp) add(s.live_cwd || s.cwd)
    add('~', '~')
    return out.slice(0, 6)
  }, [nodeIp, snap.recentDirs, snap.savedProjects, sessions])

  const filteredSessions = useMemo(() => {
    const q = query.trim().toLowerCase()
    const base = q
      ? sessions.filter((s) => {
          const title = humanSessionTitle(s, appStore.sessionTitle(s))
          return `${title} ${s.name} ${s.live_cwd || s.cwd} ${appStore.nodeLabel(s.node_ip)} ${sessionProvider(s) || ''}`
            .toLowerCase()
            .includes(q)
        })
      : sessions
    return base.slice(0, 8)
  }, [sessions, query])

  if (!open) return null

  const activePreset = PRESETS.find((p) => p.id === presetId) ?? PRESETS[0]
  const resolvedAcpArgv = acpBridge
    ? buildAcpBridgeCommand(acpCmd.trim() || customCmd.trim(), activePreset.id)
    : null
  const submitLabel =
    flavor === 'file'
      ? t('popover.openFiles')
      : flavor === 'browser'
        ? t('popover.openBrowser')
        : acpBridge
          ? activePreset.id !== 'shell' && activePreset.id !== 'acp'
            ? `ACP · ${activePreset.label}`
            : t('popover.launchAcp')
          : activePreset.driver !== 'shell' && !customCmd.trim()
            ? t('popover.launchPreset', { preset: activePreset.label })
            : t('popover.launchTerminal')

  const finish = () => { onClose(); onAfterAction?.() }
  const effectiveSplit: 'right' | 'down' | undefined =
    placement === 'split-right' ? 'right' : placement === 'split-down' ? 'down' : undefined
  const isFloating = placement === 'floating'

  const selectPreset = (p: (typeof PRESETS)[number]) => {
    setPresetId(p.id)
    setCustomCmd('')
    if (p.id === 'acp') {
      setAcpBridge(true)
      if (!acpCmd.trim()) setAcpCmd(p.acpCmd)
      requestAnimationFrame(() => acpInputRef.current?.focus())
      return
    }
    if (p.id === 'shell') {
      setAcpBridge(false)
      return
    }
    if ('acpCmd' in p && p.acpCmd) {
      setAcpCmd(p.acpCmd)
    }
  }

  const toggleAcpBridge = () => {
    setAcpBridge((prev) => {
      const next = !prev
      if (next) {
        if ('acpCmd' in activePreset && activePreset.acpCmd) {
          setAcpCmd(activePreset.acpCmd)
        } else if (customCmd.trim()) {
          setAcpCmd(customCmd.trim())
        } else if (!acpCmd.trim()) {
          setAcpCmd('claude-code-acp')
        }
        requestAnimationFrame(() => acpInputRef.current?.focus())
      } else if (presetId === 'acp') {
        setPresetId('shell')
      }
      return next
    })
  }

  const handleOpenBrowser = (raw?: string) => {
    appStore.openBrowser(normalizePreviewUrl(raw ?? urlInput), {
      node_ip: nodeIp || undefined,
      split: effectiveSplit,
      floating: isFloating,
      label: customName.trim() || undefined,
    })
    if (mobile) appStore.setMobileTab('stage')
    finish()
  }

  const handleOpenFiles = () => {
    appStore.openFiles(nodeIp, cwd.trim() || '~', {
      split: effectiveSplit,
      floating: isFloating,
      label: customName.trim() || undefined,
    })
    if (mobile) appStore.setMobileTab('stage')
    finish()
  }

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault()
    if (launching) return
    if (flavor === 'file') {
      handleOpenFiles()
      return
    }
    if (flavor === 'browser') {
      handleOpenBrowser()
      return
    }

    setLaunching(true)
    try {
      const trimmed = customCmd.trim()
      let command: string[] | undefined
      let provider: string | undefined

      if (acpBridge) {
        const argv = buildAcpBridgeCommand(acpCmd.trim() || trimmed, activePreset.id)
        command = argv
        provider = inferAcpProvider(argv, activePreset.driver)
      } else {
        const usePreset = activePreset.id !== 'shell' && !trimmed
        command = trimmed
          ? splitShellTokens(trimmed)
          : usePreset && 'command' in activePreset
            ? [...activePreset.command]
            : undefined
        provider = usePreset ? activePreset.driver : undefined
      }

      if (isFloating && snap.v21Ready) {
        const ok = await appStore.createFloatingLayer({
          host: nodeIp || undefined,
          cwd: cwd.trim() || '~',
          label: customName.trim() || undefined,
          provider,
          command,
        })
        if (ok) {
          if (mobile) appStore.setMobileTab('stage')
          finish()
        } else toast.error(t('popover.createFailed'))
        return
      }

      const ok = await appStore.launchTerminal({
        node_ip: nodeIp || undefined,
        cwd: cwd.trim() || '~',
        name: customName.trim() || undefined,
        provider,
        command,
        split: effectiveSplit,
      })
      if (ok) {
        if (mobile) appStore.setMobileTab('stage')
        finish()
      } else toast.error(t('popover.createFailed'))
    } finally {
      setLaunching(false)
    }
  }

  return (
    <div
      className={cn(
        mobile
          ? 'fixed inset-0 z-50 flex items-end justify-center bg-black/55 p-3 backdrop-blur-xs'
          : anchorClassName || 'fixed top-[84px] left-2 z-50',
      )}
    >
      <div
        ref={panelRef}
        data-new-tab-popover=""
        className={cn(
          'border-border bg-popover text-popover-foreground w-[min(412px,calc(100vw-24px))] rounded-xl border p-3 shadow-lg',
          mobile && 'sheet-slide-up pb-[calc(0.75rem+env(safe-area-inset-bottom,0px))]',
        )}
      >
        <div className="flex flex-col gap-2.5">
          {/* Panel Flavor Segmented Picker: Terminal | Files | Browser */}
          <div className="grid grid-cols-3 gap-1" role="tablist" aria-label={t('popover.panelType')}>
            {(
              [
                { id: 'terminal', label: t('flavor.terminal'), icon: Terminal, tone: 'text-foreground' },
                { id: 'file', label: t('flavor.file'), icon: FolderOpen, tone: 'text-[var(--claude)]' },
                { id: 'browser', label: t('flavor.browser'), icon: Globe, tone: 'text-[var(--info)]' },
              ] as const
            ).map(({ id, label, icon: Icon, tone }) => {
              const active = flavor === id
              return (
                <button
                  key={id}
                  type="button"
                  role="tab"
                  aria-selected={active}
                  onClick={() => setFlavor(id)}
                  className={cn(
                    'flex h-8 items-center justify-center gap-1.5 rounded-lg border text-xs font-medium transition-colors cursor-pointer',
                    active
                      ? 'border-foreground/25 bg-[var(--onyx-selected)] text-foreground shadow-2xs'
                      : 'border-border/60 bg-muted/25 text-muted-foreground hover:bg-accent/70 hover:text-foreground',
                  )}
                >
                  <Icon className={cn('size-3.5', active ? tone : 'opacity-80')} />
                  <span>{label}</span>
                </button>
              )
            })}
          </div>

          {/* Placement Selector: New Tab | Split Right | Split Down | Floating */}
          {hasActiveSession && (
            <div className="flex items-center gap-1">
              <span className="text-muted-foreground shrink-0 text-[11px] font-medium">
                {t('popover.placement')}
              </span>
              <div className="flex min-w-0 flex-1 items-center gap-1">
                {(
                  [
                    { id: 'tab', label: t('popover.placeTab'), icon: AppWindow },
                    { id: 'split-right', label: t('popover.placeSplitRight'), icon: Columns2 },
                    { id: 'split-down', label: t('popover.placeSplitDown'), icon: Rows2 },
                    { id: 'floating', label: t('popover.placeFloat'), icon: PictureInPicture2 },
                  ] as const
                ).map(({ id, label, icon: Icon }) => {
                  const active = placement === id
                  return (
                    <button
                      key={id}
                      type="button"
                      aria-pressed={active}
                      onClick={() => setPlacement(id)}
                      className={cn(
                        'inline-flex h-6.5 flex-1 items-center justify-center gap-1 rounded-md border px-1.5 text-[10.5px] transition-colors cursor-pointer',
                        active
                          ? 'border-foreground/25 bg-foreground text-background font-medium'
                          : 'border-border/65 bg-card/70 text-muted-foreground hover:bg-accent hover:text-foreground',
                      )}
                    >
                      <Icon className="size-3 shrink-0" />
                      <span className="truncate">{label}</span>
                    </button>
                  )
                })}
              </div>
            </div>
          )}

          <form onSubmit={handleSubmit} className="bg-muted/35 border-border/60 flex flex-col gap-2 rounded-xl border p-2.5">
            {/* Target Host Node */}
            <div className="flex items-center gap-1.5">
              <span className="text-muted-foreground flex shrink-0 items-center gap-1 text-[11.5px] font-medium">
                <Server className="size-3 opacity-75" />
                {t('popover.node')}
              </span>
              <div className="flex min-w-0 flex-1 items-center gap-1 overflow-x-auto [scrollbar-width:none] [&::-webkit-scrollbar]:hidden">
                {nodes.length > 0 ? (
                  nodes.map((n, idx) => {
                    const active = n.node_ip === nodeIp
                    const offline = unreachable.has(n.node_ip)
                    return (
                      <button
                        key={n.node_ip}
                        type="button"
                        onClick={() => {
                          if (n.node_ip !== nodeIp) {
                            setNodeIp(n.node_ip)
                            setCwd(n.node_ip === fallbackNode ? defaultCwd || '~' : '~')
                          }
                        }}
                        className={cn(
                          'inline-flex h-6 shrink-0 items-center gap-1.5 rounded-full px-2.5 text-[11.5px] transition-colors cursor-pointer',
                          active
                            ? 'bg-foreground text-background font-medium shadow-2xs'
                            : 'bg-background/80 text-muted-foreground hover:bg-accent hover:text-foreground border border-border/60',
                          offline && 'opacity-55',
                        )}
                      >
                        <span
                          className="size-1.5 shrink-0 rounded-full"
                          style={{ background: offline ? 'var(--bad)' : active ? 'var(--ok)' : nodeDotColor(n.node_ip, idx) }}
                          aria-hidden
                        />
                        <span className="max-w-[96px] truncate">{appStore.nodeLabel(n.node_ip)}</span>
                      </button>
                    )
                  })
                ) : (
                  <span className="text-muted-foreground text-[11.5px]">{t('popover.local')}</span>
                )}
              </div>
            </div>

            {flavor === 'browser' ? (
              <>
                <div className="flex items-center gap-1.5">
                  <div className="bg-card border-border/75 focus-within:border-ring flex h-8 min-w-0 flex-1 items-center gap-1.5 rounded-lg border px-2.5 transition-colors">
                    <Globe className="text-[var(--info)] size-3.5 shrink-0" />
                    <input
                      ref={urlRef}
                      value={urlInput}
                      onChange={(e) => setUrlInput(e.target.value)}
                      spellCheck={false}
                      autoComplete="off"
                      placeholder={t('popover.urlPlaceholder')}
                      aria-label={t('popover.urlAria')}
                      className="text-foreground placeholder:text-muted-foreground/65 min-w-0 flex-1 bg-transparent font-mono text-[12px] outline-none"
                    />
                  </div>
                  <button
                    type="submit"
                    className="bg-primary text-primary-foreground hover:bg-primary/90 inline-flex h-8 shrink-0 items-center gap-1.5 rounded-lg px-3 text-xs font-medium shadow-xs transition-colors cursor-pointer"
                  >
                    <Globe className="size-3.5" />
                    <span className="max-w-[110px] truncate">{submitLabel}</span>
                  </button>
                </div>
                <div className="flex flex-wrap items-center gap-1">
                  {QUICK_PORTS.map((port) => (
                    <button
                      key={port}
                      type="button"
                      onClick={() => handleOpenBrowser(port)}
                      className="bg-card hover:bg-accent text-muted-foreground hover:text-foreground border-border/70 rounded border px-1.5 py-0.5 font-mono text-[10.5px] transition-colors cursor-pointer"
                    >
                      :{port}
                    </button>
                  ))}
                  <button
                    type="button"
                    onClick={() => handleOpenBrowser('')}
                    className="text-muted-foreground hover:text-foreground ml-auto text-[10.5px] underline-offset-2 hover:underline cursor-pointer"
                  >
                    {t('popover.blankPreview')}
                  </button>
                </div>
              </>
            ) : (
              <>
                <div className="flex items-center gap-1.5">
                  <div className="bg-card border-border/75 focus-within:border-ring flex h-8 min-w-0 flex-1 items-center gap-1.5 rounded-lg border px-2.5 transition-colors">
                    <Folder className="text-muted-foreground/70 size-3.5 shrink-0" />
                    <input
                      ref={cwdRef}
                      value={cwd}
                      onChange={(e) => setCwd(e.target.value)}
                      spellCheck={false}
                      autoComplete="off"
                      placeholder={t('popover.cwdPlaceholder')}
                      aria-label={t('popover.cwdAria')}
                      className="text-foreground placeholder:text-muted-foreground/65 min-w-0 flex-1 bg-transparent font-mono text-[12px] outline-none"
                    />
                  </div>
                  <button
                    type="submit"
                    disabled={launching}
                    className="bg-primary text-primary-foreground hover:bg-primary/90 inline-flex h-8 shrink-0 items-center gap-1.5 rounded-lg px-3 text-xs font-medium shadow-xs transition-colors disabled:opacity-60 cursor-pointer"
                  >
                    {launching ? (
                      <Loader2 className="size-3.5 animate-spin" />
                    ) : flavor === 'file' ? (
                      <FolderOpen className="size-3.5" />
                    ) : (
                      <Terminal className="size-3.5" />
                    )}
                    <span className="max-w-[110px] truncate">{submitLabel}</span>
                  </button>
                </div>

                {recentDirs.length > 0 && (
                  <div className="flex flex-wrap items-center gap-1">
                    {recentDirs.map((dir) => {
                      const isSelected = normalizePath(cwd) === dir.path
                      return (
                        <button
                          key={dir.path}
                          type="button"
                          title={dir.path}
                          onClick={() => { setCwd(dir.path); cwdRef.current?.focus() }}
                          className={cn(
                            'inline-flex max-w-[140px] items-center gap-1 rounded-md border px-1.5 py-0.5 font-mono text-[10.5px] transition-colors cursor-pointer',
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

                {flavor === 'terminal' && (
                  <>
                    {/* Agent & ACP Agent Bridge quick-launch presets */}
                    <div className="border-border/50 flex flex-col gap-2 border-t pt-2">
                      <div className="flex items-center justify-between gap-2">
                        <span className="text-muted-foreground text-[11px] font-medium">
                          {t('popover.quickLaunch')}
                        </span>
                        <button
                          type="button"
                          role="switch"
                          aria-checked={acpBridge}
                          onClick={toggleAcpBridge}
                          title={t('popover.acpTooltip')}
                          className={cn(
                            'inline-flex h-6 items-center gap-1.5 rounded-full border px-2 text-[10.5px] font-medium transition-colors cursor-pointer',
                            acpBridge
                              ? 'border-[var(--brand)]/50 bg-[var(--brand-bg)] text-[var(--brand)]'
                              : 'border-border/70 bg-card/80 text-muted-foreground hover:bg-accent hover:text-foreground',
                          )}
                        >
                          <Bot className="size-3 shrink-0" />
                          <span>ACP Bridge</span>
                          <span
                            className={cn(
                              'inline-block size-1.5 rounded-full transition-colors',
                              acpBridge ? 'bg-[var(--brand)]' : 'bg-muted-foreground/45',
                            )}
                            aria-hidden
                          />
                        </button>
                      </div>

                      <div className="flex flex-wrap gap-1">
                        {PRESETS.map((p) => {
                          const active =
                            p.id === 'acp'
                              ? acpBridge && presetId === 'acp'
                              : presetId === p.id && !customCmd.trim()
                          return (
                            <button
                              key={p.id}
                              type="button"
                              onClick={() => selectPreset(p)}
                              className={cn(
                                'inline-flex h-7 items-center gap-1.5 rounded-lg border px-2 text-xs transition-colors cursor-pointer',
                                active
                                  ? 'border-foreground/30 bg-foreground text-background font-medium shadow-2xs'
                                  : 'border-border/65 bg-card text-foreground hover:bg-accent',
                              )}
                            >
                              <BrandIcon name={p.driver} size={13} colored={!active} />
                              <span className="max-w-[96px] truncate">{p.label}</span>
                            </button>
                          )
                        })}
                      </div>

                      {acpBridge && (
                        <div className="bg-card/85 border-[var(--brand)]/35 flex flex-col gap-1.5 rounded-lg border p-2">
                          <div className="flex items-center justify-between gap-1 text-[10.5px]">
                            <span className="font-medium text-foreground">{t('popover.acpCommand')}</span>
                            <span className="font-mono text-[10px] text-[var(--brand)]">kore acp -- &lt;cmd&gt;</span>
                          </div>
                          <input
                            ref={acpInputRef}
                            value={acpCmd}
                            onChange={(e) => setAcpCmd(e.target.value)}
                            spellCheck={false}
                            autoComplete="off"
                            placeholder="claude-code-acp / codex-acp / opencode acp …"
                            aria-label={t('popover.acpCommand')}
                            className="bg-background border-border/75 text-foreground placeholder:text-muted-foreground/65 focus:border-ring h-7 rounded-md border px-2 font-mono text-[11px] outline-none"
                          />
                          <div className="flex flex-wrap items-center gap-1">
                            {ACP_QUICK_AGENTS.map((ag) => {
                              const selected = acpCmd.trim() === ag.command
                              return (
                                <button
                                  key={ag.id}
                                  type="button"
                                  onClick={() => setAcpCmd(ag.command)}
                                  className={cn(
                                    'rounded border px-1.5 py-0.5 font-mono text-[10px] transition-colors cursor-pointer',
                                    selected
                                      ? 'border-[var(--brand)]/50 bg-[var(--brand-bg)] text-[var(--brand)] font-medium'
                                      : 'border-border/65 bg-muted/40 text-muted-foreground hover:bg-accent hover:text-foreground',
                                  )}
                                >
                                  {ag.command}
                                </button>
                              )
                            })}
                          </div>
                          {resolvedAcpArgv && (
                            <div className="bg-muted/50 text-muted-foreground truncate rounded px-1.5 py-0.5 font-mono text-[10px]">
                              $ {resolvedAcpArgv.join(' ')}
                            </div>
                          )}
                        </div>
                      )}
                    </div>

                    <div className="border-border/50 border-t pt-1.5">
                      <button
                        type="button"
                        aria-expanded={advancedOpen}
                        onClick={() => setAdvancedOpen((v) => !v)}
                        className="text-muted-foreground hover:text-foreground flex w-full items-center gap-1 text-[11px] transition-colors cursor-pointer"
                      >
                        <ChevronRight className={cn('size-3 transition-transform duration-150', advancedOpen && 'rotate-90')} />
                        <SlidersHorizontal className="size-3 opacity-75" />
                        <span>{t('popover.advanced')}</span>
                      </button>
                      {advancedOpen && (
                        <div className="mt-2 grid grid-cols-2 gap-1.5">
                          <input
                            value={customName}
                            onChange={(e) => setCustomName(e.target.value)}
                            placeholder={t('popover.namePlaceholder')}
                            aria-label={t('popover.nameAria')}
                            className="bg-card border-border/70 text-foreground placeholder:text-muted-foreground/65 focus:border-ring h-7 rounded-md border px-2 text-[11.5px] outline-none"
                          />
                          <input
                            value={customCmd}
                            onChange={(e) => setCustomCmd(e.target.value)}
                            placeholder={acpBridge ? t('popover.cmdAcpPlaceholder') : t('popover.cmdPlaceholder')}
                            aria-label={t('popover.cmdAria')}
                            disabled={acpBridge}
                            className="bg-card border-border/70 text-foreground placeholder:text-muted-foreground/65 focus:border-ring h-7 rounded-md border px-2 font-mono text-[11px] outline-none disabled:opacity-50"
                          />
                        </div>
                      )}
                    </div>
                  </>
                )}
              </>
            )}
          </form>

          {sessions.length > 0 && (
            <div className="border-border/55 flex flex-col gap-1.5 border-t pt-2">
              <div className="relative">
                <Search className="text-muted-foreground pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2" />
                <input
                  value={query}
                  onChange={(e) => setQuery(e.target.value)}
                  placeholder={t('popover.switchExisting')}
                  aria-label={t('popover.switchExisting')}
                  className="bg-muted/40 text-foreground placeholder:text-muted-foreground border-border/55 focus:border-ring h-7.5 w-full rounded-lg border pr-2.5 pl-8 text-xs outline-none"
                />
              </div>
              <div className="scrollbar-sleek flex max-h-[152px] flex-col gap-0.5 overflow-y-auto pr-0.5">
                {filteredSessions.map((s) => {
                  const effSt = effectiveSessionState(s)
                  const title = humanSessionTitle(s, appStore.sessionTitle(s))
                  return (
                    <button
                      key={`${s.node_ip}/${s.name}`}
                      type="button"
                      onClick={() => {
                        appStore.openSession(s, effectiveSplit ? { split: effectiveSplit } : undefined)
                        appStore.markSeen(`${s.node_ip}/${s.name}`)
                        if (mobile) appStore.setMobileTab('stage')
                        finish()
                      }}
                      className="hover:bg-accent/75 flex min-h-9 items-center gap-2 rounded-lg px-2 py-1 text-left transition-colors cursor-pointer"
                    >
                      <span className="relative flex shrink-0 items-center justify-center">
                        <ProgramIcon program={sessionProvider(s) || 'shell'} size="xs" />
                        {isSignalState(effSt) && (
                          <span className="absolute -top-0.5 -right-0.5">
                            <StatusDot state={effSt} className="size-1.5" />
                          </span>
                        )}
                      </span>
                      <span className="flex min-w-0 flex-1 flex-col">
                        <span className="text-foreground truncate text-[12.5px] font-medium leading-4">{title}</span>
                        <span className="text-muted-foreground/75 truncate text-[10.5px] leading-3.5">
                          {statusLabel(effSt, s.dormant, lang)}
                          {nodes.length > 1 ? ` · ${appStore.nodeLabel(s.node_ip)}` : ''}
                        </span>
                      </span>
                    </button>
                  )
                })}
                {filteredSessions.length === 0 && (
                  <div className="text-muted-foreground py-3 text-center text-xs">
                    {t('popover.noMatchingSession')}
                  </div>
                )}
              </div>
            </div>
          )}
        </div>
      </div>
    </div>
  )
}
