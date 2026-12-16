// REX-47: Path Browser (⌃⌘I Insert Path / ⇧⌘G Go to Directory) with per-host MRU history
// (`Option+Return` dispatches `kore:term-insert-text`) + Quick Look (⌘Y) inline file/URL preview modal.

import { useEffect, useMemo, useState } from 'react'
import {
  ArrowUp,
  Clock,
  Copy,
  ExternalLink,
  Eye,
  FileText,
  Folder,
  Globe,
  Loader2,
  Search,
  Server,
} from 'lucide-react'
import { toast } from 'sonner'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { kFsList, kFsReadB, kFsRoots, safeHttpUrl, type FsEntry } from '@/lib/api'
import { copyText } from '@/lib/clipboard'
import { isMacPlatform } from '@/lib/keybindings'
import { buildNodes, emptyLabels, nodeName, nodeOrder } from '@/lib/kore'
import { paneStore } from '@/lib/pane/store'
import { useRosterCtx } from '@/lib/roster-context'
import { cn } from '@/lib/utils'

const MRU_STORAGE_KEY = 'kore.pathBrowser.mru.v1'

function loadMru(): Record<string, string[]> {
  try {
    const raw = JSON.parse(localStorage.getItem(MRU_STORAGE_KEY) || '{}')
    return raw && typeof raw === 'object' ? raw : {}
  } catch {
    return {}
  }
}

function saveMru(map: Record<string, string[]>): void {
  try {
    localStorage.setItem(MRU_STORAGE_KEY, JSON.stringify(map))
  } catch {
    /* ignore */
  }
}

function shellEscapePath(p: string): string {
  if (/^[A-Za-z0-9_./~:-]+$/.test(p)) return p
  return `'${p.replace(/'/g, `'\\''`)}'`
}

export function PathBrowserDialog({
  open,
  mode = 'insert',
  onOpenChange,
  onQuickLook,
}: {
  open: boolean
  mode?: 'insert' | 'goto'
  onOpenChange: (open: boolean) => void
  onQuickLook?: (target: { kind: 'file'; nodeIp: string; path: string }) => void
}) {
  const { roster } = useRosterCtx()
  const labels = roster?.labels || emptyLabels
  const nodes = useMemo(() => buildNodes(roster?.nodes || []), [roster])
  const nodeIps = useMemo(
    () => Object.keys(nodes).sort((a, b) => (nodeOrder(a, nodes) < nodeOrder(b, nodes) ? -1 : 1)),
    [nodes],
  )

  const activeTab = paneStore.activeTab()
  const defaultIp =
    (activeTab && 'node_ip' in activeTab && activeTab.node_ip) ||
    Object.values(nodes).find((n) => n.self)?.ip ||
    nodeIps[0] ||
    ''
  const defaultCwd =
    activeTab && (activeTab.kind === 'chat' || activeTab.kind === 'terminal') && activeTab.cwd
      ? activeTab.cwd
      : activeTab && activeTab.kind === 'files'
        ? activeTab.path
        : ''

  const [nodeIp, setNodeIp] = useState(defaultIp)
  const [cwd, setCwd] = useState(defaultCwd)
  const [entries, setEntries] = useState<FsEntry[]>([])
  const [loading, setLoading] = useState(false)
  const [filter, setFilter] = useState('')
  const [sel, setSel] = useState(0)
  const [mruMap, setMruMap] = useState<Record<string, string[]>>(loadMru)

  useEffect(() => {
    if (!open) return
    const nextIp = defaultIp
    setNodeIp(nextIp)
    setFilter('')
    setSel(0)
    if (defaultCwd && defaultCwd.startsWith('/')) {
      setCwd(defaultCwd)
    } else if (nextIp) {
      void kFsRoots(nextIp)
        .then((res) => {
          const first = res.ok && res.roots?.[0]?.path ? res.roots[0].path : '/'
          setCwd(first)
        })
        .catch(() => setCwd('/'))
    }
  }, [open, defaultIp, defaultCwd])

  useEffect(() => {
    if (!open || !nodeIp || !cwd) return
    let alive = true
    setLoading(true)
    void kFsList(nodeIp, cwd, false, true)
      .then((res) => {
        if (!alive) return
        if (res.ok && Array.isArray(res.entries)) {
          const sorted = [...res.entries].sort((a, b) => {
            if (a.kind === 'dir' && b.kind !== 'dir') return -1
            if (a.kind !== 'dir' && b.kind === 'dir') return 1
            return a.name.localeCompare(b.name)
          })
          setEntries(sorted)
        } else {
          setEntries([])
        }
      })
      .catch(() => {
        if (alive) setEntries([])
      })
      .finally(() => {
        if (alive) setLoading(false)
      })
    return () => {
      alive = false
    }
  }, [open, nodeIp, cwd])

  const recordMru = (ip: string, path: string) => {
    if (!ip || !path) return
    setMruMap((prev) => {
      const cur = prev[ip] || []
      const next = { ...prev, [ip]: [path, ...cur.filter((p) => p !== path)].slice(0, 12) }
      saveMru(next)
      return next
    })
  }

  const hostMru = mruMap[nodeIp] || []

  const filteredEntries = useMemo(() => {
    const q = filter.trim().toLowerCase()
    if (!q) return entries
    return entries.filter((e) => e.name.toLowerCase().includes(q))
  }, [entries, filter])

  const clampedSel = Math.min(sel, Math.max(0, filteredEntries.length - 1))

  const fullPathOf = (entry: FsEntry) =>
    `${cwd.replace(/\/+$/, '')}/${entry.name}`

  const insertPathToTerminal = (targetPath: string, cdCommand = false) => {
    recordMru(nodeIp, targetPath)
    const escaped = shellEscapePath(targetPath)
    const text = cdCommand ? `cd ${escaped}\r` : `${escaped} `
    const winId = activeTab?.id
    window.dispatchEvent(
      new CustomEvent('kore:term-insert-text', { detail: { text, winId } }),
    )
    toast.success(cdCommand ? '已发送 cd 目录命令' : '已插入转义路径到终端', {
      description: targetPath,
    })
    onOpenChange(false)
  }

  const goParent = () => {
    if (!cwd || cwd === '/') return
    const clean = cwd.replace(/\/+$/, '')
    const idx = clean.lastIndexOf('/')
    setCwd(idx <= 0 ? '/' : clean.slice(0, idx))
    setFilter('')
    setSel(0)
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="gap-0 overflow-hidden p-0 sm:max-w-[600px]">
        <DialogHeader className="border-b px-4 py-3">
          <DialogTitle className="flex items-center justify-between gap-2 text-[14.5px]">
            <span className="flex items-center gap-2">
              <Folder className="size-4 text-[var(--info)]" />
              <span>
                {mode === 'goto'
                  ? `Go to Directory (${isMacPlatform() ? '⇧⌘G' : 'Ctrl+Shift+G'})`
                  : `Path Browser (${isMacPlatform() ? '⌃⌘I' : 'Ctrl+Alt+I'})`}
              </span>
            </span>
            <div className="flex items-center gap-1 rounded-full bg-foreground/[0.05] px-2 py-0.5 text-[11px] font-normal">
              <Server className="size-3 text-muted-foreground" />
              <select
                aria-label="选择主机"
                value={nodeIp}
                onChange={(e) => {
                  const next = e.target.value
                  setNodeIp(next)
                  setFilter('')
                  setSel(0)
                  void kFsRoots(next)
                    .then((res) => setCwd(res.ok && res.roots?.[0]?.path ? res.roots[0].path : '/'))
                    .catch(() => setCwd('/'))
                }}
                className="bg-transparent text-xs outline-none"
              >
                {nodeIps.map((ip) => (
                  <option key={ip} value={ip} className="bg-popover text-foreground">
                    {nodeName(ip, nodes, labels)}
                  </option>
                ))}
              </select>
            </div>
          </DialogTitle>
          <DialogDescription className="truncate font-mono text-[11px]">
            {cwd || '/'}
          </DialogDescription>
        </DialogHeader>

        {/* Search + Parent */}
        <div className="flex items-center gap-2 border-b border-border/60 px-3 py-2">
          <button
            type="button"
            onClick={goParent}
            disabled={!cwd || cwd === '/'}
            title="上一级目录"
            className="text-muted-foreground hover:bg-foreground/[0.07] hover:text-foreground flex size-7 shrink-0 items-center justify-center rounded-lg disabled:opacity-35"
          >
            <ArrowUp className="size-3.5" />
          </button>
          <div className="flex min-w-0 flex-1 items-center gap-1.5 rounded-lg bg-foreground/[0.04] px-2.5 py-1">
            <Search className="size-3.5 shrink-0 text-muted-foreground" />
            <input
              autoFocus
              value={filter}
              onChange={(e) => {
                setFilter(e.target.value)
                setSel(0)
              }}
              onKeyDown={(e) => {
                const isDown = e.key === 'ArrowDown' || (e.ctrlKey && e.key.toLowerCase() === 'j')
                const isUp = e.key === 'ArrowUp' || (e.ctrlKey && e.key.toLowerCase() === 'k')
                if (isDown) {
                  e.preventDefault()
                  setSel((i) => (i + 1) % Math.max(1, filteredEntries.length))
                } else if (isUp) {
                  e.preventDefault()
                  setSel(
                    (i) =>
                      (i - 1 + Math.max(1, filteredEntries.length)) %
                      Math.max(1, filteredEntries.length),
                  )
                } else if (e.key === 'Backspace' && !filter) {
                  e.preventDefault()
                  goParent()
                } else if (e.key === 'Enter') {
                  e.preventDefault()
                  const hit = filteredEntries[clampedSel]
                  const targetPath = hit ? fullPathOf(hit) : cwd
                  if (e.altKey) {
                    insertPathToTerminal(targetPath, false)
                  } else if (hit && hit.kind === 'dir') {
                    if (mode === 'goto') {
                      insertPathToTerminal(targetPath, true)
                    } else {
                      recordMru(nodeIp, targetPath)
                      setCwd(targetPath)
                      setFilter('')
                      setSel(0)
                    }
                  } else if (targetPath) {
                    insertPathToTerminal(targetPath, mode === 'goto')
                  }
                }
              }}
              placeholder="筛选路径… (Enter 进入 / Option+Enter 插入终端)"
              className="min-w-0 flex-1 bg-transparent text-xs outline-none"
            />
          </div>
        </div>

        {/* Per-host MRU pills */}
        {hostMru.length > 0 && !filter && (
          <div className="flex items-center gap-1.5 overflow-x-auto border-b border-border/50 px-3 py-1.5 [scrollbar-width:none]">
            <Clock className="size-3 shrink-0 text-muted-foreground/70" />
            {hostMru.slice(0, 6).map((p) => (
              <button
                key={p}
                type="button"
                onClick={() => insertPathToTerminal(p, mode === 'goto')}
                title={p}
                className="shrink-0 rounded-full border border-border/65 bg-foreground/[0.03] px-2 py-0.5 font-mono text-[10.5px] text-foreground/85 hover:bg-accent"
              >
                {p.split('/').filter(Boolean).slice(-2).join('/') || '/'}
              </button>
            ))}
          </div>
        )}

        {/* Directory entries */}
        <div className="scrollbar-sleek max-h-[320px] min-h-[180px] overflow-y-auto p-1.5">
          {loading ? (
            <div className="flex items-center justify-center gap-2 py-12 text-xs text-muted-foreground">
              <Loader2 className="size-4 animate-spin" />
              <span>读取目录…</span>
            </div>
          ) : filteredEntries.length === 0 ? (
            <div className="py-12 text-center text-xs text-muted-foreground">空目录或无匹配项</div>
          ) : (
            filteredEntries.map((entry, idx) => {
              const selected = idx === clampedSel
              const full = fullPathOf(entry)
              return (
                <div
                  key={entry.name}
                  onMouseMove={() => setSel(idx)}
                  onClick={() => {
                    if (entry.kind === 'dir') {
                      recordMru(nodeIp, full)
                      setCwd(full)
                      setFilter('')
                      setSel(0)
                    } else {
                      insertPathToTerminal(full, false)
                    }
                  }}
                  className={cn(
                    'group flex h-8 cursor-pointer items-center gap-2 rounded-[8px] px-2.5 text-xs transition-colors',
                    selected ? 'bg-accent text-accent-foreground' : 'text-foreground',
                  )}
                >
                  {entry.kind === 'dir' ? (
                    <Folder className="size-3.5 shrink-0 text-[var(--info)]" />
                  ) : (
                    <FileText className="size-3.5 shrink-0 text-muted-foreground" />
                  )}
                  <span className="min-w-0 flex-1 truncate font-mono">{entry.name}</span>
                  <div
                    className="flex shrink-0 items-center gap-1 opacity-0 transition-opacity group-hover:opacity-100"
                    onClick={(e) => e.stopPropagation()}
                  >
                    {entry.kind === 'file' && onQuickLook && (
                      <button
                        type="button"
                        title="Quick Look 预览 (⌘Y)"
                        onClick={() => onQuickLook({ kind: 'file', nodeIp, path: full })}
                        className="text-muted-foreground hover:text-foreground rounded px-1.5 py-0.5 text-[10.5px] hover:bg-background/70"
                      >
                        <Eye className="size-3" />
                      </button>
                    )}
                    <button
                      type="button"
                      title="插入转义路径到终端 (⌥↵)"
                      onClick={() => insertPathToTerminal(full, false)}
                      className="rounded bg-foreground/[0.08] px-1.5 py-0.5 text-[10.5px] hover:bg-foreground/[0.15]"
                    >
                      插入
                    </button>
                    <button
                      type="button"
                      title="复制路径"
                      onClick={() => {
                        void copyText(full).then((ok) => ok && toast.success('已复制路径'))
                      }}
                      className="text-muted-foreground hover:text-foreground rounded p-1 hover:bg-background/70"
                    >
                      <Copy className="size-3" />
                    </button>
                  </div>
                </div>
              )
            })
          )}
        </div>

        <div className="flex items-center justify-between border-t border-border/60 bg-foreground/[0.02] px-4 py-2 text-[11px] text-muted-foreground">
          <span>⌥↵ 插入转义路径 · ↵ {mode === 'goto' ? '执行 cd' : '进入目录'}</span>
          <Button
            size="sm"
            variant="ghost"
            className="h-6 text-xs"
            onClick={() => insertPathToTerminal(cwd, mode === 'goto')}
          >
            使用当前目录
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  )
}

// ---- REX-47: Quick Look (⌘Y) inline file & URL preview modal ----

export type QuickLookTarget =
  | { kind: 'file'; nodeIp: string; path: string }
  | { kind: 'url'; url: string }

export function QuickLookModal({
  target,
  onClose,
}: {
  target: QuickLookTarget | null
  onClose: () => void
}) {
  const [loading, setLoading] = useState(false)
  const [textContent, setTextContent] = useState('')
  const [error, setError] = useState('')

  useEffect(() => {
    if (!target || target.kind !== 'file') {
      setTextContent('')
      setError('')
      return
    }
    let alive = true
    setLoading(true)
    setError('')
    void kFsReadB(target.nodeIp, target.path, 0, 64 * 1024)
      .then((res) => {
        if (!alive) return
        if (!res.ok) {
          setError(res.error || '无法读取文件')
          return
        }
        try {
          const bin = atob(res.data || '')
          const bytes = new Uint8Array(bin.length)
          for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i)
          setTextContent(new TextDecoder('utf-8', { fatal: false }).decode(bytes))
        } catch {
          setError('二进制文件暂不支持文本预览')
        }
      })
      .catch((e) => {
        if (alive) setError((e as Error).message)
      })
      .finally(() => {
        if (alive) setLoading(false)
      })
    return () => {
      alive = false
    }
  }, [target])

  if (!target) return null

  const validatedUrl = target.kind === 'url' ? safeHttpUrl(target.url) : null

  return (
    <Dialog open onOpenChange={(v) => !v && onClose()}>
      <DialogContent className="gap-0 overflow-hidden p-0 sm:max-w-[680px]">
        <DialogHeader className="border-b px-4 py-3">
          <DialogTitle className="flex items-center gap-2 text-[14px]">
            {target.kind === 'url' ? (
              <Globe className="size-4 text-[var(--info)]" />
            ) : (
              <Eye className="size-4 text-[var(--claude)]" />
            )}
            <span className="min-w-0 flex-1 truncate font-mono text-xs">
              {target.kind === 'url' ? validatedUrl || target.url : target.path}
            </span>
          </DialogTitle>
          <DialogDescription className="sr-only">Quick Look 预览</DialogDescription>
        </DialogHeader>

        {target.kind === 'url' ? (
          validatedUrl ? (
            <div className="flex flex-col">
              <iframe
                src={validatedUrl}
                title="Quick Look URL Preview"
                sandbox="allow-scripts allow-forms allow-popups"
                referrerPolicy="no-referrer"
                className="h-[440px] w-full bg-white"
              />
              <div className="flex items-center justify-end gap-2 border-t border-border/60 px-4 py-2">
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() => window.open(validatedUrl, '_blank', 'noopener,noreferrer')}
                >
                  <ExternalLink className="size-3.5" />
                  新标签打开
                </Button>
              </div>
            </div>
          ) : (
            <div className="py-10 px-6 text-center text-xs text-[var(--bad)]">
              已拦截不安全的链接协议（Quick Look 仅允许预览 http:// 或 https:// 链接）
            </div>
          )
        ) : (
          <div className="scrollbar-sleek max-h-[480px] overflow-auto bg-[var(--term-bg)] p-4">
            {loading ? (
              <div className="flex items-center justify-center gap-2 py-12 text-xs text-muted-foreground">
                <Loader2 className="size-4 animate-spin" />
                <span>加载预览…</span>
              </div>
            ) : error ? (
              <div className="py-8 text-center text-xs text-[var(--bad)]">{error}</div>
            ) : (
              <pre className="font-mono text-[12px] leading-relaxed whitespace-pre-wrap text-zinc-200">
                {textContent}
              </pre>
            )}
          </div>
        )}
      </DialogContent>
    </Dialog>
  )
}
