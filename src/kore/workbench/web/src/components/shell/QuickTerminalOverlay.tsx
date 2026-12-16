// REX-46: Global Quick Terminal Overlay — dockable to 4 edges (top/bottom/left/right),
// configurable % width/height, local or ANY remote host selector, hide-on-blur,
// and privacy / screen-sharing mask toggle.

import { useEffect, useMemo, useState } from 'react'
import {
  Eye,
  EyeOff,
  Loader2,
  PanelBottom,
  PanelLeft,
  PanelRight,
  PanelTop,
  Plus,
  Server,
  Terminal,
  X,
} from 'lucide-react'
import { toast } from 'sonner'
import { apiGet, kPost } from '@/lib/api'
import { buildNodes, emptyLabels, nodeName, nodeOrder } from '@/lib/kore'
import { paneStore } from '@/lib/pane/store'
import { RexTerminalView } from '@/lib/rex-term-bridge'
import { useRosterCtx } from '@/lib/roster-context'
import { cn } from '@/lib/utils'

type QuickEdge = 'top' | 'bottom' | 'left' | 'right'

interface QuickTermPrefs {
  edge: QuickEdge
  widthPct: number
  heightPct: number
  hideOnBlur: boolean
  privacyMask: boolean
  nodeIp: string
}

const PREFS_KEY = 'kore.quickTerminal.prefs.v1'

function loadPrefs(): QuickTermPrefs {
  try {
    const raw = JSON.parse(localStorage.getItem(PREFS_KEY) || '{}')
    return {
      edge: raw.edge === 'bottom' || raw.edge === 'left' || raw.edge === 'right' ? raw.edge : 'top',
      widthPct: typeof raw.widthPct === 'number' ? Math.max(30, Math.min(100, raw.widthPct)) : 78,
      heightPct: typeof raw.heightPct === 'number' ? Math.max(25, Math.min(90, raw.heightPct)) : 44,
      hideOnBlur: raw.hideOnBlur !== false,
      privacyMask: raw.privacyMask === true,
      nodeIp: typeof raw.nodeIp === 'string' ? raw.nodeIp : '',
    }
  } catch {
    return {
      edge: 'top',
      widthPct: 78,
      heightPct: 44,
      hideOnBlur: true,
      privacyMask: false,
      nodeIp: '',
    }
  }
}

export function QuickTerminalOverlay({
  open,
  onOpenChange,
  preferredNodeIp,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  preferredNodeIp?: string
}) {
  const { roster, refresh } = useRosterCtx()
  const [prefs, setPrefs] = useState<QuickTermPrefs>(loadPrefs)
  const [spawning, setSpawning] = useState(false)
  const [sessionByHost, setSessionByHost] = useState<Record<string, string>>({})
  const [termFocused, setTermFocused] = useState(false)
  const [prevOpenMask, setPrevOpenMask] = useState({ open, mask: prefs.privacyMask })

  if (prevOpenMask.open !== open || prevOpenMask.mask !== prefs.privacyMask) {
    setPrevOpenMask({ open, mask: prefs.privacyMask })
    setTermFocused(open && !prefs.privacyMask)
  }

  const labels = roster?.labels || emptyLabels
  const nodes = useMemo(() => buildNodes(roster?.nodes || []), [roster])
  const nodeIps = useMemo(
    () => Object.keys(nodes).sort((a, b) => (nodeOrder(a, nodes) < nodeOrder(b, nodes) ? -1 : 1)),
    [nodes],
  )
  const selfIp = useMemo(
    () => Object.values(nodes).find((n) => n.self)?.ip || nodeIps[0] || '',
    [nodes, nodeIps],
  )

  const activeNodeIp =
    (preferredNodeIp && nodes[preferredNodeIp] ? preferredNodeIp : '') ||
    (prefs.nodeIp && nodes[prefs.nodeIp] ? prefs.nodeIp : '') ||
    selfIp

  const patchPrefs = (p: Partial<QuickTermPrefs>) => {
    setPrefs((prev) => {
      const next = { ...prev, ...p }
      try {
        localStorage.setItem(PREFS_KEY, JSON.stringify(next))
      } catch {
        /* ignore */
      }
      return next
    })
  }

  // Pick an existing terminal session on activeNodeIp or spawn a scratch quick-terminal
  const boundSessionName = useMemo(() => {
    if (!activeNodeIp) return ''
    const existing = sessionByHost[activeNodeIp]
    if (
      existing &&
      roster?.sessions?.some((s) => s.node_ip === activeNodeIp && s.name === existing)
    ) {
      return existing
    }
    const candidate = roster?.sessions?.find(
      (s) => s.node_ip === activeNodeIp && s.runtime !== 'structured',
    )
    return candidate?.name || existing || ''
  }, [activeNodeIp, sessionByHost, roster?.sessions])

  const spawnScratchOnHost = async (targetIp: string) => {
    if (!targetIp || spawning) return
    setSpawning(true)
    try {
      const suffix = Math.random().toString(36).slice(2, 6)
      const bareName = `quick-${suffix}`
      const fullName = `${roster?.prefix || 'kore-'}${bareName}`
      const res = await kPost<{ id?: string }>('start', {
        node_ip: targetIp,
        name: bareName,
        cwd: '~',
        role: '',
        provider: 'shell',
        runtime: 'native-pty',
        view: 'terminal',
        ephemeral: true,
      })
      if (res?.id) {
        for (let i = 0; i < 30; i++) {
          const j = await apiGet<{
            state?: string
            ok?: boolean
            error?: string
            result?: { ok?: boolean; error?: string }
          }>('/api/kore/job?id=' + encodeURIComponent(res.id)).catch(() => null)
          if (j?.state === 'failed' || j?.ok === false || j?.result?.ok === false) {
            throw new Error(j.error || j.result?.error || '启动失败')
          }
          if (j?.state === 'done') {
            break
          }
          await new Promise((r) => setTimeout(r, 250))
        }
      }
      paneStore.protectSession(targetIp, fullName, 20_000)
      setSessionByHost((prev) => ({ ...prev, [targetIp]: fullName }))
      refresh()
    } catch (e) {
      toast.error('启动 Quick Terminal 失败', { description: (e as Error).message })
    } finally {
      setSpawning(false)
    }
  }

  // Close Quick Terminal on Shift+Esc anywhere, or bare Esc ONLY when terminal (.xterm) is NOT focused
  // so Vim / Copy Mode / TUI Escape keys inside Quick Terminal work undisturbed (toggle hotkey ⌘` also works).
  useEffect(() => {
    if (!open) return
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || e.metaKey || e.ctrlKey || e.altKey) return
      const targetEl = e.target instanceof Element ? e.target : null
      const inXterm = Boolean(targetEl?.closest('.xterm'))
      if (e.shiftKey || !inXterm) {
        e.preventDefault()
        onOpenChange(false)
      }
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [open, onOpenChange])

  if (!open) return null

  const horizEdge = prefs.edge === 'top' || prefs.edge === 'bottom'
  const panelStyle: React.CSSProperties = horizEdge
    ? {
        width: `${prefs.widthPct}vw`,
        height: `${prefs.heightPct}vh`,
      }
    : {
        width: `${Math.min(72, prefs.widthPct)}vw`,
        height: '92vh',
      }

  const containerAlign =
    prefs.edge === 'top'
      ? 'items-start justify-center pt-2'
      : prefs.edge === 'bottom'
        ? 'items-end justify-center pb-2'
        : prefs.edge === 'left'
          ? 'items-center justify-start pl-2'
          : 'items-center justify-end pr-2'

  return (
    <div
      className={cn(
        'fixed inset-0 z-45 flex bg-black/30 backdrop-blur-[1.5px]',
        containerAlign,
      )}
      onMouseDown={(e) => {
        if (prefs.hideOnBlur && e.target === e.currentTarget) {
          onOpenChange(false)
        }
      }}
    >
      <div
        role="dialog"
        aria-label="Global Quick Terminal"
        style={panelStyle}
        className="flex flex-col overflow-hidden rounded-[16px] border border-foreground/20 bg-popover/98 shadow-[0_24px_64px_-16px_rgba(0,0,0,0.72)] backdrop-blur-md dark:border-white/[0.12]"
      >
        {/* Control strip */}
        <div className="flex h-10 shrink-0 items-center justify-between gap-2 border-b border-border/60 px-3 select-none">
          <div className="flex min-w-0 items-center gap-2">
            <Terminal className="size-3.5 shrink-0 text-[var(--claude)]" />
            <span className="text-xs font-semibold text-foreground">Quick Terminal</span>

            {/* Local or ANY Remote Host selector */}
            <div className="flex items-center gap-1 rounded-full bg-foreground/[0.05] px-2 py-0.5 text-[11px]">
              <Server className="size-3 text-muted-foreground" />
              <select
                aria-label="选择目标主机"
                value={activeNodeIp}
                onChange={(e) => patchPrefs({ nodeIp: e.target.value })}
                className="bg-transparent text-xs font-medium text-foreground outline-none"
              >
                {nodeIps.map((ip) => (
                  <option key={ip} value={ip} className="bg-popover text-foreground">
                    {nodeName(ip, nodes, labels)} {nodes[ip]?.self ? '(本机)' : `(${ip})`}
                  </option>
                ))}
              </select>
            </div>

            <button
              type="button"
              disabled={spawning || !activeNodeIp}
              onClick={() => void spawnScratchOnHost(activeNodeIp)}
              title="在当前主机新开临时终端"
              className="inline-flex h-6 items-center gap-1 rounded-full border border-border/60 bg-foreground/[0.04] px-2 text-[11px] text-muted-foreground hover:bg-foreground/[0.09] hover:text-foreground disabled:opacity-50"
            >
              {spawning ? <Loader2 className="size-3 animate-spin" /> : <Plus className="size-3" />}
              <span>新 Shell</span>
            </button>
          </div>

          <div className="flex shrink-0 items-center gap-1.5">
            {/* 4-edge dock switcher */}
            <div className="hidden items-center gap-0.5 rounded-full bg-foreground/[0.05] p-0.5 sm:flex">
              {(
                [
                  { id: 'top', Icon: PanelTop, label: '停靠顶部' },
                  { id: 'bottom', Icon: PanelBottom, label: '停靠底部' },
                  { id: 'left', Icon: PanelLeft, label: '停靠左侧' },
                  { id: 'right', Icon: PanelRight, label: '停靠右侧' },
                ] as const
              ).map(({ id, Icon, label }) => (
                <button
                  key={id}
                  type="button"
                  title={label}
                  aria-label={label}
                  onClick={() => patchPrefs({ edge: id })}
                  className={cn(
                    'flex size-6 items-center justify-center rounded-full transition-colors',
                    prefs.edge === id
                      ? 'bg-background text-foreground shadow-2xs dark:bg-white/[0.14]'
                      : 'text-muted-foreground hover:text-foreground',
                  )}
                >
                  <Icon className="size-3" />
                </button>
              ))}
            </div>

            {/* Size % quick slider */}
            <label className="hidden items-center gap-1 text-[10.5px] text-muted-foreground md:inline-flex">
              <span>{horizEdge ? '高' : '宽'}</span>
              <input
                type="range"
                min={30}
                max={85}
                value={horizEdge ? prefs.heightPct : prefs.widthPct}
                onChange={(e) => {
                  const v = Number(e.target.value)
                  patchPrefs(horizEdge ? { heightPct: v } : { widthPct: v })
                }}
                className="w-16 accent-[var(--claude)]"
              />
            </label>

            {/* Hide on blur toggle */}
            <button
              type="button"
              onClick={() => patchPrefs({ hideOnBlur: !prefs.hideOnBlur })}
              className={cn(
                'rounded-full px-2 py-0.5 text-[10.5px] font-medium transition-colors',
                prefs.hideOnBlur
                  ? 'bg-foreground/[0.1] text-foreground'
                  : 'text-muted-foreground hover:text-foreground',
              )}
              title="点击外部自动隐藏"
            >
              失焦隐藏
            </button>

            {/* Privacy / Screen-share mask */}
            <button
              type="button"
              onClick={() => patchPrefs({ privacyMask: !prefs.privacyMask })}
              title={prefs.privacyMask ? '取消隐私遮罩' : '开启录屏/共享隐私遮罩'}
              aria-label="隐私遮罩"
              className={cn(
                'flex size-6.5 items-center justify-center rounded-full transition-colors',
                prefs.privacyMask
                  ? 'bg-[var(--warn-bg)] text-[var(--warn)]'
                  : 'text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground',
              )}
            >
              {prefs.privacyMask ? <EyeOff className="size-3.5" /> : <Eye className="size-3.5" />}
            </button>

            <button
              type="button"
              onClick={() => onOpenChange(false)}
              title="隐藏 Quick Terminal (Shift+Esc 或 ⌘`)"
              aria-label="隐藏 Quick Terminal"
              className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-6.5 items-center justify-center rounded-full"
            >
              <X className="size-3.5" />
            </button>
          </div>
        </div>

        {/* Terminal Surface */}
        <div
          className="relative min-h-0 flex-1 bg-[var(--term-bg)]"
          onPointerDownCapture={() => setTermFocused(true)}
          onFocusCapture={() => setTermFocused(true)}
          onBlurCapture={(e) => {
            if (!e.currentTarget.contains(e.relatedTarget as Node | null)) {
              setTermFocused(false)
            }
          }}
        >
          {boundSessionName && activeNodeIp ? (
            <RexTerminalView
              nodeIp={activeNodeIp}
              name={boundSessionName}
              writable
              winId={`quick-term-${activeNodeIp}-${boundSessionName}`}
              focused={open && !prefs.privacyMask && termFocused}
              visible
            />
          ) : (
            <div className="flex size-full flex-col items-center justify-center gap-3 p-6 text-center">
              <div className="text-sm font-medium text-foreground">
                主机 {activeNodeIp ? nodeName(activeNodeIp, nodes, labels) : '本机'} 暂无活跃终端
              </div>
              <button
                type="button"
                disabled={spawning || !activeNodeIp}
                onClick={() => void spawnScratchOnHost(activeNodeIp)}
                className="inline-flex h-8 items-center gap-1.5 rounded-full bg-foreground px-4 text-xs font-medium text-background hover:opacity-90 disabled:opacity-50"
              >
                {spawning ? <Loader2 className="size-3.5 animate-spin" /> : <Plus className="size-3.5" />}
                <span>在此主机启动 Quick Terminal</span>
              </button>
            </div>
          )}

          {prefs.privacyMask && (
            <div className="absolute inset-0 z-20 flex flex-col items-center justify-center gap-2 bg-black/80 backdrop-blur-xl">
              <EyeOff className="size-7 text-[var(--warn)]" />
              <div className="text-sm font-medium text-white">隐私遮罩已开启</div>
              <div className="text-xs text-zinc-400">屏幕共享 / 录屏期间隐藏终端输出</div>
              <button
                type="button"
                onClick={() => patchPrefs({ privacyMask: false })}
                className="mt-1 rounded-full bg-white/15 px-3 py-1 text-xs font-medium text-white hover:bg-white/25"
              >
                恢复显示
              </button>
            </div>
          )}
        </div>
      </div>
    </div>
  )
}
