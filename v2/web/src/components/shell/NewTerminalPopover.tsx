import { useEffect, useMemo, useRef, useState } from 'react'
import { CornerDownLeft, Folder, Loader2, Server, Terminal, X } from 'lucide-react'
import { toast } from 'sonner'
import { appStore, useAppStore } from '@/core/store'
import { AgentIcon } from '@/components/icons/AgentIcon'
import { shortCwd } from '@/components/shell/helpers'

const PRESETS = [
  { id: 'shell', label: 'Shell' },
  { id: 'claude', label: 'Claude', provider: 'claude', command: ['claude'] },
  { id: 'codex', label: 'Codex', provider: 'codex', command: ['codex'] },
  { id: 'agy', label: 'AGY', provider: 'antigravity', command: ['agy'] },
  { id: 'gemini', label: 'Gemini', provider: 'gemini', command: ['gemini'] },
  { id: 'opencode', label: 'OpenCode', provider: 'opencode', command: ['opencode'] },
] as const

export function NewTerminalPopover({
  open,
  onClose,
  defaultNodeIp,
  defaultCwd,
  split,
  mobile = false,
}: {
  open: boolean
  onClose: () => void
  defaultNodeIp?: string
  defaultCwd?: string
  split?: 'right' | 'down'
  mobile?: boolean
}) {
  const snap = useAppStore()
  const nodes = snap.roster?.nodes ?? []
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

  const [nodeIp, setNodeIp] = useState(fallbackNode)
  const [cwd, setCwd] = useState(defaultCwd || snap.prefs.defaultCwd || '~')
  const [presetId, setPresetId] = useState<string>('shell')
  const [customCmd, setCustomCmd] = useState('')
  const [launching, setLaunching] = useState(false)
  const panelRef = useRef<HTMLDivElement>(null)
  const cwdRef = useRef<HTMLInputElement>(null)

  useEffect(() => {
    if (!open) return
    setNodeIp(fallbackNode)
    setCwd(defaultCwd || snap.prefs.defaultCwd || '~')
    setPresetId('shell')
    setCustomCmd('')
    setLaunching(false)
    const t = window.setTimeout(() => cwdRef.current?.focus(), 20)
    const onKey = (e: KeyboardEvent) => e.key === 'Escape' && onClose()
    const onDown = (e: MouseEvent) => {
      if (panelRef.current && !panelRef.current.contains(e.target as Node)) onClose()
    }
    window.addEventListener('keydown', onKey)
    window.addEventListener('mousedown', onDown)
    return () => {
      window.clearTimeout(t)
      window.removeEventListener('keydown', onKey)
      window.removeEventListener('mousedown', onDown)
    }
  }, [open, fallbackNode, defaultCwd, snap.prefs.defaultCwd, onClose])

  const recentDirs = useMemo(() => {
    const out: string[] = []
    const seen = new Set<string>()
    const add = (p?: string) => {
      const v = (p || '').trim()
      if (v && !seen.has(v)) {
        seen.add(v)
        out.push(v)
      }
    }
    for (const d of snap.recentDirs[nodeIp] ?? []) add(d)
    for (const p of snap.savedProjects) if (!nodeIp || p.node_ip === nodeIp) add(p.cwd)
    for (const s of snap.roster?.sessions ?? []) if (!nodeIp || s.node_ip === nodeIp) add(s.live_cwd || s.cwd)
    return out.slice(0, 8)
  }, [nodeIp, snap.recentDirs, snap.savedProjects, snap.roster?.sessions])

  if (!open) return null

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault()
    if (launching) return
    setLaunching(true)
    try {
      const preset = PRESETS.find((p) => p.id === presetId)
      const trimmed = customCmd.trim()
      const command = trimmed ? trimmed.split(/\s+/).filter(Boolean) : preset && 'command' in preset ? [...preset.command] : undefined
      const provider = trimmed ? undefined : preset && 'provider' in preset ? preset.provider : undefined
      const ok = await appStore.launchTerminal({
        node_ip: nodeIp || undefined,
        cwd: cwd.trim() || '~',
        provider,
        command,
        split,
      })
      if (ok) {
        if (mobile) appStore.setMobileTab('stage')
        onClose()
      } else {
        toast.error('创建终端失败')
      }
    } finally {
      setLaunching(false)
    }
  }

  return (
    <div
      className={
        mobile
          ? 'fixed inset-0 z-50 flex items-end justify-center bg-black/60 p-3 backdrop-blur-xs'
          : 'absolute top-[46px] right-2 left-2 z-40'
      }
    >
      <div
        ref={panelRef}
        className={`w-full overflow-hidden rounded-xl border border-[var(--border)] bg-[var(--bg-elevated)] shadow-2xl ${
          mobile ? 'max-w-[440px] pb-[env(safe-area-inset-bottom)]' : ''
        }`}
      >
        <div className="flex items-center justify-between border-b border-[var(--border)] px-3 py-2">
          <div className="flex items-center gap-1.5 text-[12px] font-semibold">
            <Terminal className="size-3.5 text-[var(--brand)]" />
            <span>新建终端</span>
          </div>
          <button
            type="button"
            onClick={onClose}
            className="rounded p-0.5 text-[var(--text-muted)] hover:bg-[var(--bg-hover)] hover:text-[var(--text)]"
          >
            <X className="size-3.5" />
          </button>
        </div>

        <form onSubmit={handleSubmit} className="space-y-2.5 p-3">
          {nodes.length > 0 && (
            <div className="space-y-1">
              <div className="flex items-center gap-1 text-[10.5px] font-medium text-[var(--text-muted)]">
                <Server className="size-3" />
                <span>目标机器</span>
              </div>
              <div className="flex flex-wrap gap-1">
                {nodes.map((n) => (
                  <button
                    key={n.node_ip}
                    type="button"
                    onClick={() => setNodeIp(n.node_ip)}
                    className={`inline-flex items-center gap-1.5 rounded-md border px-2 py-1 text-[11px] font-medium transition-colors ${
                      n.node_ip === nodeIp
                        ? 'border-[var(--brand)] bg-[var(--brand)]/15 text-[var(--text)]'
                        : 'border-[var(--border)] bg-[var(--bg-canvas)] text-[var(--text-muted)] hover:text-[var(--text)]'
                    }`}
                  >
                    <span className={`size-1.5 rounded-full ${unreachable.has(n.node_ip) ? 'bg-[var(--bad)]' : 'bg-[var(--ok)]'}`} />
                    <span className="max-w-[110px] truncate">{appStore.nodeLabel(n.node_ip)}</span>
                  </button>
                ))}
              </div>
            </div>
          )}

          <div className="space-y-1">
            <label className="flex items-center gap-1 text-[10.5px] font-medium text-[var(--text-muted)]">
              <Folder className="size-3" />
              <span>工作目录</span>
            </label>
            <input
              ref={cwdRef}
              type="text"
              value={cwd}
              onChange={(e) => setCwd(e.target.value)}
              placeholder="~/projects/..."
              className="w-full rounded-lg border border-[var(--border)] bg-[var(--bg-canvas)] px-2.5 py-1.5 font-mono text-[12px] text-[var(--text)] outline-none focus:border-[var(--brand)]"
            />
            {recentDirs.length > 0 && (
              <div className="flex flex-wrap gap-1 pt-0.5">
                {recentDirs.map((dir) => (
                  <button
                    key={dir}
                    type="button"
                    onClick={() => setCwd(dir)}
                    title={dir}
                    className={`max-w-[140px] truncate rounded-md px-1.5 py-0.5 font-mono text-[10.5px] transition-colors ${
                      cwd === dir
                        ? 'bg-[var(--bg-selected)] text-[var(--text)]'
                        : 'bg-[var(--bg-canvas)]/70 text-[var(--text-muted)] hover:bg-[var(--bg-hover)] hover:text-[var(--text)]'
                    }`}
                  >
                    {shortCwd(dir)}
                  </button>
                ))}
              </div>
            )}
          </div>

          <div className="space-y-1">
            <div className="text-[10.5px] font-medium text-[var(--text-muted)]">启动 Agent / 命令</div>
            <div className="grid grid-cols-3 gap-1">
              {PRESETS.map((p) => {
                const selected = presetId === p.id && !customCmd.trim()
                return (
                  <button
                    key={p.id}
                    type="button"
                    onClick={() => {
                      setPresetId(p.id)
                      setCustomCmd('')
                    }}
                    className={`flex items-center gap-1.5 rounded-md border px-2 py-1.5 text-[11px] font-medium transition-colors ${
                      selected
                        ? 'border-[var(--brand)] bg-[var(--brand)]/15 text-[var(--text)]'
                        : 'border-[var(--border)] bg-[var(--bg-canvas)] text-[var(--text-muted)] hover:bg-[var(--bg-hover)] hover:text-[var(--text)]'
                    }`}
                  >
                    <AgentIcon provider={'provider' in p ? p.provider : 'shell'} size={13} />
                    <span className="truncate">{p.label}</span>
                  </button>
                )
              })}
            </div>
            <input
              type="text"
              value={customCmd}
              onChange={(e) => setCustomCmd(e.target.value)}
              placeholder="自定义命令（可选，留空使用上方预设）"
              className="w-full rounded-lg border border-[var(--border)] bg-[var(--bg-canvas)] px-2.5 py-1.5 font-mono text-[11.5px] text-[var(--text)] outline-none focus:border-[var(--brand)]"
            />
          </div>

          <div className="flex items-center justify-between pt-0.5">
            <span className="text-[10.5px] text-[var(--text-muted)]">Enter 立即启动</span>
            <button
              type="submit"
              disabled={launching}
              className="inline-flex items-center gap-1.5 rounded-lg bg-[var(--brand)] px-3 py-1.5 text-[12px] font-medium text-white shadow-xs transition hover:brightness-110 disabled:opacity-50"
            >
              {launching ? <Loader2 className="size-3.5 animate-spin" /> : <CornerDownLeft className="size-3.5" />}
              <span>{launching ? '启动中…' : '创建终端'}</span>
            </button>
          </div>
        </form>
      </div>
    </div>
  )
}
