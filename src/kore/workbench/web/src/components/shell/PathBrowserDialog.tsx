// REX-47: Path Browser (⌃⌘I Insert Path / ⇧⌘G Go to Directory) with per-host MRU history
// (`Option+Return` dispatches `kore:term-insert-text`) + Quick Look (⌘Y) inline file/URL preview modal.

import { useEffect, useMemo, useRef, useState } from 'react'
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
import { formatChordForDisplay, keybindingsStore, useKeybindings } from '@/lib/keybindings'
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

  const kb = useKeybindings()
  const [nodeIp, setNodeIp] = useState(defaultIp)
  const [cwd, setCwd] = useState(defaultCwd)
  const [entries, setEntries] = useState<FsEntry[]>([])
  const [loading, setLoading] = useState(false)
  const [filter, setFilter] = useState('')
  const [sel, setSel] = useState(0)
  const [mruMap, setMruMap] = useState<Record<string, string[]>>(loadMru)
  const wasOpenRef = useRef(false)
  const listRef = useRef<HTMLDivElement>(null)
  const lastPointerRef = useRef<{ x: number; y: number }>({ x: -1, y: -1 })
  const selByKeyboardRef = useRef(false)

  // Only initialize host & directory on fresh dialog open (false -> true) so background
  // roster_update ticks never yank the user out of a navigated directory.
  useEffect(() => {
    if (!open) {
      wasOpenRef.current = false
      return
    }
    if (wasOpenRef.current) return
    wasOpenRef.current = true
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

  useEffect(() => {
    if (!open || !selByKeyboardRef.current) return
    selByKeyboardRef.current = false
    const el = listRef.current?.querySelector<HTMLElement>('[data-pb-sel="1"]')
    el?.scrollIntoView({ block: 'nearest' })
  }, [clampedSel, open])

  void kb.version
  const titleBinding = keybindingsStore.getBindingForCommand(
    mode === 'goto' ? 'path.goto' : 'path.insert',
  )
  const titleShortcut = titleBinding ? formatChordForDisplay(titleBinding) : ''
  const quickLookShortcut = formatChordForDisplay(
    keybindingsStore.getBindingForCommand('quicklook.open') || 'mod+y',
  )

  const altEnterHint = formatChordForDisplay('alt+enter')
  const enterHint = formatChordForDisplay('enter')

  const fullPathOf = (entry: FsEntry) =>
    `${cwd.replace(/\/+$/, '')}/${entry.name}`

  const insertPathToTerminal = (targetPath: string, cdCommand = false) => {
    recordMru(nodeIp, targetPath)
    const escaped = shellEscapePath(targetPath)
    const text = cdCommand ? `cd ${escaped}\r` : `${escaped} `
    const winId =
      (window as unknown as { __koreLastFocusedTermWinId?: string }).__koreLastFocusedTermWinId ||
      paneStore.activeTab()?.id
    const detail = { text, winId, handled: false }
    window.dispatchEvent(new CustomEvent('kore:term-insert-text', { detail }))
    if (detail.handled) {
      toast.success(cdCommand ? '已发送 cd 目录命令' : '已插入转义路径到终端', {
        description: targetPath,
      })
      onOpenChange(false)
      return
    }
    void copyText(escaped).then((ok) => {
      if (ok) {
        toast.success('未检测到活跃终端，已复制转义路径', {
          description: targetPath,
        })
        onOpenChange(false)
      } else {
        toast.error('未检测到可写入的终端且复制失败')
      }
    })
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
      <DialogContent className="flex max-h-[90dvh] max-w-[calc(100vw-16px)] flex-col gap-0 overflow-hidden p-0 sm:max-w-[min(600px,calc(100vw-2rem))]">
        <DialogHeader className="shrink-0 border-b px-4 py-3 pr-11">
          <DialogTitle className="flex items-center gap-2 text-[14.5px]">
            <Folder className="size-4 shrink-0 text-[var(--info)]" />
            <span className="min-w-0 truncate">
              {mode === 'goto' ? 'Go to Directory' : 'Path Browser'}
              {titleShortcut ? ` (${titleShortcut})` : ''}
            </span>
          </DialogTitle>
          <DialogDescription className="truncate font-mono text-[11px]">
            {cwd || '/'}
          </DialogDescription>
        </DialogHeader>

        {/* Host selector + Search + Parent toolbar (cleanly below header so Close X never collides) */}
        <div className="flex shrink-0 flex-wrap items-center gap-2 border-b border-border/60 px-3 py-2">
          <div className="flex shrink-0 items-center gap-1 rounded-full border border-border/65 bg-foreground/[0.04] px-2 py-0.5 text-[11px]">
            <Server className="size-3 shrink-0 text-muted-foreground" />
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
              className="max-w-[140px] truncate rounded bg-transparent text-xs text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            >
              {nodeIps.map((ip) => (
                <option key={ip} value={ip} className="bg-popover text-foreground">
                  {nodeName(ip, nodes, labels)}
                </option>
              ))}
            </select>
          </div>
          <button
            type="button"
            onClick={goParent}
            disabled={!cwd || cwd === '/'}
            aria-label="上一级目录"
            title="上一级目录"
            className="text-muted-foreground hover:bg-foreground/[0.07] hover:text-foreground flex size-7 shrink-0 items-center justify-center rounded-lg focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-35"
          >
            <ArrowUp className="size-3.5" />
          </button>
          <div className="flex min-w-[160px] flex-1 items-center gap-1.5 rounded-lg bg-foreground/[0.04] px-2.5 py-1 focus-within:ring-2 focus-within:ring-ring">
            <Search className="size-3.5 shrink-0 text-muted-foreground" />
            <input
              autoFocus
              aria-label="筛选路径"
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
                  selByKeyboardRef.current = true
                  setSel((i) => (i + 1) % Math.max(1, filteredEntries.length))
                } else if (isUp) {
                  e.preventDefault()
                  selByKeyboardRef.current = true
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
              placeholder={`筛选路径… (${enterHint} 进入 / ${altEnterHint} 插入终端)`}
              className="min-w-0 flex-1 bg-transparent text-xs focus-visible:outline-none"
            />
          </div>
        </div>

        {/* Per-host MRU pills */}
        {hostMru.length > 0 && !filter && (
          <div className="flex shrink-0 items-center gap-1.5 overflow-x-auto border-b border-border/50 px-3 py-1.5 [scrollbar-width:none] [&::-webkit-scrollbar]:hidden">
            <Clock className="size-3 shrink-0 text-muted-foreground/70" />
            {hostMru.slice(0, 6).map((p) => (
              <button
                key={p}
                type="button"
                onClick={() => insertPathToTerminal(p, mode === 'goto')}
                title={p}
                className="shrink-0 rounded-full border border-border/65 bg-foreground/[0.03] px-2 py-0.5 font-mono text-[10.5px] text-foreground/85 hover:bg-accent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
              >
                {p.split('/').filter(Boolean).slice(-2).join('/') || '/'}
              </button>
            ))}
          </div>
        )}

        {/* Directory entries */}
        <div
          ref={listRef}
          role="listbox"
          aria-label="目录列表"
          className="scrollbar-sleek min-h-[180px] flex-1 overflow-y-auto p-1.5"
        >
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
                  role="option"
                  aria-selected={selected}
                  data-pb-sel={selected ? '1' : undefined}
                  onMouseMove={(e) => {
                    const last = lastPointerRef.current
                    if (Math.abs(e.clientX - last.x) > 1 || Math.abs(e.clientY - last.y) > 1) {
                      lastPointerRef.current = { x: e.clientX, y: e.clientY }
                      setSel(idx)
                    }
                  }}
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
                    'group flex min-h-[36px] cursor-pointer items-center gap-2 rounded-[8px] px-2.5 py-1 text-xs transition-colors',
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
                    className="flex shrink-0 items-center gap-1 opacity-100 transition-opacity sm:opacity-0 sm:group-hover:opacity-100 sm:group-focus-within:opacity-100 touch:opacity-100"
                    onClick={(e) => e.stopPropagation()}
                  >
                    {entry.kind === 'file' && onQuickLook && (
                      <button
                        type="button"
                        aria-label={`Quick Look 预览 ${entry.name}`}
                        title={`Quick Look 预览 (${quickLookShortcut})`}
                        onClick={() => onQuickLook({ kind: 'file', nodeIp, path: full })}
                        className="text-muted-foreground hover:text-foreground flex min-h-[28px] min-w-[28px] items-center justify-center rounded px-1.5 py-0.5 text-[10.5px] hover:bg-background/70 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                      >
                        <Eye className="size-3.5" />
                      </button>
                    )}
                    <button
                      type="button"
                      aria-label={`插入路径 ${entry.name}`}
                      title={`插入转义路径到终端 (${altEnterHint})`}
                      onClick={() => insertPathToTerminal(full, false)}
                      className="min-h-[28px] rounded bg-foreground/[0.08] px-2 py-0.5 text-[10.5px] hover:bg-foreground/[0.15] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                    >
                      插入
                    </button>
                    <button
                      type="button"
                      aria-label={`复制路径 ${entry.name}`}
                      title="复制路径"
                      onClick={() => {
                        void copyText(full).then((ok) => ok && toast.success('已复制路径'))
                      }}
                      className="text-muted-foreground hover:text-foreground flex min-h-[28px] min-w-[28px] items-center justify-center rounded p-1 hover:bg-background/70 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                    >
                      <Copy className="size-3.5" />
                    </button>
                  </div>
                </div>
              )
            })
          )}
        </div>

        <div className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-t border-border/60 bg-foreground/[0.02] px-4 py-2 text-[11px] text-muted-foreground">
          <span>
            {altEnterHint} 插入转义路径 · {enterHint} {mode === 'goto' ? '执行 cd' : '进入目录'}
          </span>
          <Button
            size="sm"
            variant="ghost"
            className="h-7 text-xs"
            onClick={() => insertPathToTerminal(cwd, mode === 'goto')}
          >
            使用当前目录
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  )
}

// ---- REX-47: Quick Look inline file & URL preview modal ----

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
      <DialogContent className="flex max-h-[90dvh] max-w-[calc(100vw-16px)] flex-col gap-0 overflow-hidden p-0 sm:max-w-[min(680px,calc(100vw-2rem))]">
        <DialogHeader className="shrink-0 border-b px-4 py-3 pr-11">
          <DialogTitle className="flex items-center gap-2 text-[14px]">
            {target.kind === 'url' ? (
              <Globe className="size-4 shrink-0 text-[var(--info)]" />
            ) : (
              <Eye className="size-4 shrink-0 text-[var(--claude)]" />
            )}
            <span className="min-w-0 flex-1 truncate font-mono text-xs">
              {target.kind === 'url' ? validatedUrl || target.url : target.path}
            </span>
          </DialogTitle>
          <DialogDescription className="sr-only">Quick Look 预览</DialogDescription>
        </DialogHeader>

        {target.kind === 'url' ? (
          validatedUrl ? (
            <div className="flex min-h-0 flex-1 flex-col">
              <iframe
                src={validatedUrl}
                title="Quick Look URL Preview"
                sandbox="allow-scripts allow-forms allow-popups"
                referrerPolicy="no-referrer"
                className="h-[min(440px,52dvh)] w-full flex-1 bg-card"
              />
              <div className="flex shrink-0 items-center justify-end gap-2 border-t border-border/60 bg-background px-4 py-2">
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
          <div className="scrollbar-sleek min-h-0 flex-1 overflow-auto border-t border-border/40 bg-muted p-4 text-foreground">
            {loading ? (
              <div className="flex items-center justify-center gap-2 py-12 text-xs text-muted-foreground">
                <Loader2 className="size-4 animate-spin" />
                <span>加载预览…</span>
              </div>
            ) : error ? (
              <div className="py-8 text-center text-xs text-[var(--bad)]">{error}</div>
            ) : (
              <pre className="font-mono text-[12px] leading-relaxed whitespace-pre-wrap text-foreground">
                {textContent}
              </pre>
            )}
          </div>
        )}
      </DialogContent>
    </Dialog>
  )
}
