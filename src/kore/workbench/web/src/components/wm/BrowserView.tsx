import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import {
  ArrowLeft,
  ArrowRight,
  ArrowRightLeft,
  Check,
  Clock,
  Copy,
  ExternalLink,
  Globe,
  Home,
  Loader2,
  Monitor,
  Plus,
  Radio,
  RotateCcw,
  RotateCw,
  Server,
  Shield,
  Smartphone,
  Star,
  Tablet,
  Trash2,
  X,
} from 'lucide-react'
import { toast } from 'sonner'
import { Hint } from '@/components/Hint'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import {
  kPortsList,
  kTunnelClose,
  kTunnelCreate,
  kTunnelsList,
  safeHttpUrl,
  type PortInfo,
  type TunnelRecord,
} from '@/lib/api'
import { copyText } from '@/lib/clipboard'
import { formatChordForDisplay, keybindingsStore, useKeybindings } from '@/lib/keybindings'
import { buildNodes, emptyLabels, nodeName, nodeOrder } from '@/lib/kore'
import { useRosterCtx } from '@/lib/roster-context'
import { cn } from '@/lib/utils'
import { normUrl, proxyUrl } from '@/lib/wm/web'

type LivePort = PortInfo

interface Bookmark {
  url: string
  label: string
}

type ViewportPreset = 'desktop' | 'tablet' | 'mobile'
type LoadMode = 'proxy' | 'direct'

const PRESET_PORTS = ['3000', '5173', '8000', '8080', '8427']
const BOOKMARKS_KEY = 'kore.browser.bookmarks.v1'
const RECENTS_KEY = 'kore.browser.recents.v1'

const VIEWPORT_DIMS: Record<Exclude<ViewportPreset, 'desktop'>, { w: number; h: number; label: string }> = {
  tablet: { w: 768, h: 1024, label: '平板' },
  mobile: { w: 390, h: 844, label: '手机' },
}

function loadJson<T>(key: string, fallback: T): T {
  try {
    const raw = localStorage.getItem(key)
    if (!raw) return fallback
    return JSON.parse(raw) as T
  } catch {
    return fallback
  }
}

function saveJson(key: string, val: unknown) {
  try {
    localStorage.setItem(key, JSON.stringify(val))
  } catch {
    /* ignore */
  }
}

function shortHostLabel(u: string): string {
  try {
    const parsed = new URL(u)
    const p = parsed.pathname && parsed.pathname !== '/' ? parsed.pathname : ''
    return `${parsed.host}${p}`.slice(0, 40)
  } catch {
    return u.slice(0, 40)
  }
}

export function BrowserView({
  winId: _winId,
  url: initial,
  isFocused,
  onUrlChange,
}: {
  winId: string
  url?: string
  isFocused?: boolean
  onUrlChange?: (url: string) => void
}) {
  const frameRef = useRef<HTMLIFrameElement>(null)
  const [value, setValue] = useState(initial || '')
  const [url, setUrl] = useState(initial || '')
  const [hist, setHist] = useState<string[]>(() => (initial ? [initial] : []))
  const [histIdx, setHistIdx] = useState<number>(() => (initial ? 0 : -1))
  const [loading, setLoading] = useState(false)
  const [loadErr, setLoadErr] = useState('')
  const [reloadTick, setReloadTick] = useState(0)

  const [viewport, setViewport] = useState<ViewportPreset>('desktop')
  const [landscape, setLandscape] = useState(false)
  const [mode, setMode] = useState<LoadMode>('proxy')
  const [copied, setCopied] = useState(false)

  const { roster } = useRosterCtx()
  const kb = useKeybindings()
  void kb.version
  const hostsBinding = keybindingsStore.getBindingForCommand('hosts.open')
  const hostsShortcut = hostsBinding ? formatChordForDisplay(hostsBinding) : ''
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

  const [selectedNodeIp, setSelectedNodeIp] = useState('')
  const effectiveNodeIp = selectedNodeIp && nodes[selectedNodeIp] ? selectedNodeIp : selfIp
  const [livePorts, setLivePorts] = useState<LivePort[]>([])
  const [portFilter, setPortFilter] = useState('')
  const [portsLoading, setPortsLoading] = useState(false)
  const [tunnels, setTunnels] = useState<TunnelRecord[]>([])
  const [tunnelPopoverOpen, setTunnelPopoverOpen] = useState(false)
  const [bookmarks, setBookmarks] = useState<Bookmark[]>(() => loadJson<Bookmark[]>(BOOKMARKS_KEY, []))
  const [recents, setRecents] = useState<string[]>(() => loadJson<string[]>(RECENTS_KEY, []))

  const fetchPorts = useCallback(
    async (targetIp?: string) => {
      const ip = targetIp ?? effectiveNodeIp
      setPortsLoading(true)
      try {
        const r = await kPortsList(ip || undefined)
        if (r.ok && Array.isArray(r.ports)) {
          setLivePorts(r.ports)
        } else {
          setLivePorts([])
        }
      } catch {
        setLivePorts([])
      } finally {
        setPortsLoading(false)
      }
    },
    [effectiveNodeIp],
  )

  const fetchTunnels = useCallback(async () => {
    try {
      const r = await kTunnelsList()
      if (r.ok && Array.isArray(r.tunnels)) setTunnels(r.tunnels)
    } catch {
      /* v2 server fallback */
    }
  }, [])

  useEffect(() => {
    if (!url) void fetchPorts()
  }, [url, fetchPorts])

  useEffect(() => {
    if (tunnelPopoverOpen) void fetchTunnels()
  }, [tunnelPopoverOpen, fetchTunnels])

  // Sync external `url` prop updates
  useEffect(() => {
    const next = initial || ''
    if (next !== url) {
      setUrl(next)
      setValue(next)
      if (next) {
        setHist((prev) => {
          const updated = prev[histIdx] === next ? prev : [...prev.slice(0, histIdx + 1), next]
          setHistIdx(updated.length - 1)
          return updated
        })
      }
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [initial])

  // Only allow `allow-same-origin` in Direct mode when targeting a strictly different origin
  // from the Kore Workbench (the browser SOP still isolates it from Workbench localStorage/tokens,
  // while letting cross-origin apps use their own storage/cookies/same-origin APIs).
  // In Proxy mode (or same-origin Direct), omit `allow-same-origin` to enforce opaque isolation.
  const iframeSandbox = useMemo(() => {
    const base = 'allow-scripts allow-forms allow-popups allow-modals allow-downloads'
    if (mode !== 'direct' || !url) return base
    try {
      const targetOrigin = new URL(url).origin
      if (targetOrigin && targetOrigin !== 'null' && targetOrigin !== window.location.origin) {
        return `${base} allow-same-origin`
      }
    } catch {
      /* ignore invalid URL */
    }
    return base
  }, [mode, url])

  // Drive iframe source via Kore sandboxed proxy (default) or direct mode
  useEffect(() => {
    if (!url) {
      setLoading(false)
      setLoadErr('')
      return
    }
    let alive = true
    setLoading(true)
    setLoadErr('')

    const resolveSrc = mode === 'proxy' ? proxyUrl(url) : Promise.resolve(url)
    resolveSrc
      .then((src) => {
        if (!alive || !frameRef.current) return
        if (frameRef.current.src === src && reloadTick > 0) {
          frameRef.current.src = 'about:blank'
          requestAnimationFrame(() => {
            if (alive && frameRef.current) frameRef.current.src = src
          })
        } else {
          frameRef.current.src = src
        }
      })
      .catch((e) => {
        if (!alive) return
        setLoading(false)
        setLoadErr((e as Error)?.message || '代理地址生成失败')
      })

    return () => {
      alive = false
    }
  }, [url, reloadTick, mode, iframeSandbox])

  const recordRecent = (u: string) => {
    setRecents((prev) => {
      const next = [u, ...prev.filter((x) => x !== u)].slice(0, 8)
      saveJson(RECENTS_KEY, next)
      return next
    })
  }

  const commitUrl = (u: string) => {
    setValue(u)
    setUrl(u)
    onUrlChange?.(u)
  }

  const navigate = (raw: string) => {
    const u = normUrl(raw)
    if (!u) {
      toast.error('请输入有效的端口或网址')
      return
    }
    setHist((prev) => {
      const base = histIdx >= 0 ? prev.slice(0, histIdx + 1) : []
      if (base[base.length - 1] === u) {
        setHistIdx(base.length - 1)
        return base
      }
      const next = [...base, u].slice(-30)
      setHistIdx(next.length - 1)
      return next
    })
    recordRecent(u)
    commitUrl(u)
  }

  const canBack = url ? histIdx > 0 : histIdx >= 0 && hist.length > 0
  const canForward = histIdx >= 0 && histIdx < hist.length - 1

  const goBack = () => {
    if (!url && histIdx >= 0 && hist[histIdx]) {
      commitUrl(hist[histIdx])
      return
    }
    if (histIdx <= 0) return
    const nextIdx = histIdx - 1
    setHistIdx(nextIdx)
    commitUrl(hist[nextIdx])
  }

  const goForward = () => {
    if (histIdx < 0 || histIdx >= hist.length - 1) return
    const nextIdx = histIdx + 1
    setHistIdx(nextIdx)
    commitUrl(hist[nextIdx])
  }

  const goHome = () => {
    setUrl('')
    setValue('')
    setLoading(false)
    setLoadErr('')
    onUrlChange?.('')
  }

  const reload = () => {
    if (url) setReloadTick((t) => t + 1)
    else if (value.trim()) navigate(value)
    else void fetchPorts()
  }

  const isBookmarked = Boolean(url && bookmarks.some((b) => b.url === url))
  const toggleBookmark = () => {
    if (!url) return
    setBookmarks((prev) => {
      const exists = prev.some((b) => b.url === url)
      const next = exists
        ? prev.filter((b) => b.url !== url)
        : [{ url, label: shortHostLabel(url) }, ...prev].slice(0, 12)
      saveJson(BOOKMARKS_KEY, next)
      toast(exists ? '已取消收藏' : '已加入收藏夹', { description: shortHostLabel(url) })
      return next
    })
  }

  const removeBookmark = (targetUrl: string) => {
    setBookmarks((prev) => {
      const next = prev.filter((b) => b.url !== targetUrl)
      saveJson(BOOKMARKS_KEY, next)
      return next
    })
  }

  const clearRecents = () => {
    setRecents([])
    saveJson(RECENTS_KEY, [])
  }

  const copyCurrentUrl = () => {
    if (!url) return
    void copyText(url).then((ok) => {
      if (ok) {
        setCopied(true)
        setTimeout(() => setCopied(false), 1400)
      }
    })
  }

  const deviceDims =
    viewport === 'desktop'
      ? null
      : landscape
        ? { w: VIEWPORT_DIMS[viewport].h, h: VIEWPORT_DIMS[viewport].w, label: VIEWPORT_DIMS[viewport].label }
        : VIEWPORT_DIMS[viewport]

  return (
    <div
      data-browser-view=""
      className="bg-chat-canvas absolute inset-0 flex min-w-0 flex-col select-none"
    >
      {/* Unified Arc/T3-style browser navigation bar */}
      <div className="relative flex h-10 min-w-0 shrink-0 items-center gap-1 overflow-hidden border-b border-border/50 px-2 sm:gap-1.5">
        {/* Back / Forward / Reload / Home */}
        <div className="flex shrink-0 items-center gap-0.5">
          <Hint label="后退" side="bottom">
            <button
              type="button"
              onClick={goBack}
              disabled={!canBack}
              aria-label="后退"
              className="text-muted-foreground hover:bg-foreground/[0.06] hover:text-foreground flex size-7 items-center justify-center rounded-lg transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:pointer-events-none disabled:opacity-30"
            >
              <ArrowLeft className="size-3.5" />
            </button>
          </Hint>
          <Hint label="前进" side="bottom">
            <button
              type="button"
              onClick={goForward}
              disabled={!canForward}
              aria-label="前进"
              className="text-muted-foreground hover:bg-foreground/[0.06] hover:text-foreground hidden size-7 items-center justify-center rounded-lg transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:pointer-events-none disabled:opacity-30 sm:flex"
            >
              <ArrowRight className="size-3.5" />
            </button>
          </Hint>
          <Hint label={url ? '刷新' : '刷新端口'} side="bottom">
            <button
              type="button"
              onClick={reload}
              aria-label={url ? '刷新页面' : '刷新活跃端口'}
              className="text-muted-foreground hover:bg-foreground/[0.06] hover:text-foreground flex size-7 items-center justify-center rounded-lg transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            >
              <RotateCw className={cn('size-3.5', (loading || portsLoading) && 'animate-spin')} />
            </button>
          </Hint>
          {url && (
            <Hint label="启动台" side="bottom">
              <button
                type="button"
                onClick={goHome}
                aria-label="返回启动台"
                className="text-muted-foreground hover:bg-foreground/[0.06] hover:text-foreground flex size-7 items-center justify-center rounded-lg transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
              >
                <Home className="size-3.5" />
              </button>
            </Hint>
          )}
        </div>

        {/* Omnibox address bar */}
        <div className="bg-foreground/[0.04] hover:bg-foreground/[0.055] focus-within:bg-background/90 focus-within:ring-ring flex h-7 min-w-0 flex-1 items-center gap-1 rounded-full px-1.5 ring-1 ring-border/55 transition-colors focus-within:ring-2">
          <Hint
            label={mode === 'proxy' ? '代理模式 · 点击切直连' : '直连模式 · 点击切代理'}
            side="bottom"
          >
            <button
              type="button"
              onClick={() => setMode((m) => (m === 'proxy' ? 'direct' : 'proxy'))}
              aria-label={mode === 'proxy' ? '当前代理模式，点击切换为直连模式' : '当前直连模式，点击切换为代理模式'}
              className={cn(
                'inline-flex h-5 shrink-0 items-center gap-1 rounded-full px-1.5 text-[10.5px] font-medium transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring',
                mode === 'proxy'
                  ? 'bg-emerald-500/12 text-emerald-700 hover:bg-emerald-500/20 dark:text-emerald-300/90'
                  : 'bg-amber-500/12 text-amber-700 hover:bg-amber-500/20 dark:text-amber-300/90',
              )}
            >
              {mode === 'proxy' ? <Shield className="size-3" /> : <Globe className="size-3" />}
              <span className="hidden md:inline">{mode === 'proxy' ? '代理' : '直连'}</span>
            </button>
          </Hint>

          <input
            value={value}
            onChange={(e) => setValue(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') {
                e.preventDefault()
                navigate(value)
              } else if (e.key === 'Escape') {
                setValue(url)
                ;(e.target as HTMLInputElement).blur()
              }
            }}
            onFocus={(e) => e.currentTarget.select()}
            spellCheck={false}
            autoComplete="off"
            placeholder="输入端口（5173 / 8427）或内部服务地址…"
            aria-label="预览地址"
            className="text-foreground placeholder:text-muted-foreground/60 min-w-0 flex-1 bg-transparent px-1 font-mono text-[12px] focus-visible:outline-none"
          />

          {url && (
            <div className="flex shrink-0 items-center gap-0.5 pr-0.5">
              <Hint label={isBookmarked ? '取消收藏' : '收藏'} side="bottom">
                <button
                  type="button"
                  onClick={toggleBookmark}
                  aria-label={isBookmarked ? '取消收藏' : '收藏'}
                  className={cn(
                    'flex size-5.5 items-center justify-center rounded-full transition-colors',
                    isBookmarked
                      ? 'text-amber-500 hover:bg-foreground/[0.06]'
                      : 'text-muted-foreground/70 hover:bg-foreground/[0.06] hover:text-foreground',
                  )}
                >
                  <Star className={cn('size-3', isBookmarked && 'fill-current')} />
                </button>
              </Hint>
              <Hint label="复制地址" side="bottom">
                <button
                  type="button"
                  onClick={copyCurrentUrl}
                  aria-label="复制地址"
                  className="text-muted-foreground/70 hover:bg-foreground/[0.06] hover:text-foreground flex size-5.5 items-center justify-center rounded-full transition-colors"
                >
                  {copied ? (
                    <Check className="size-3 text-emerald-500" />
                  ) : (
                    <Copy className="size-3" />
                  )}
                </button>
              </Hint>
            </div>
          )}
        </div>

        {/* Viewport preset switcher (Desktop / Tablet / Mobile) + External link */}
        <div className="flex shrink-0 items-center gap-1">
          {url && (
            <>
              <div
                role="group"
                aria-label="预览视口"
                className="hidden h-[26px] items-center rounded-full bg-foreground/[0.05] p-[2px] ring-1 ring-foreground/[0.06] sm:inline-flex"
              >
                {(
                  [
                    { id: 'desktop', label: '桌面', Icon: Monitor },
                    { id: 'tablet', label: '平板', Icon: Tablet },
                    { id: 'mobile', label: '手机', Icon: Smartphone },
                  ] as const
                ).map(({ id, label, Icon }) => (
                  <Hint key={id} label={label} side="bottom">
                    <button
                      type="button"
                      aria-label={label}
                      aria-pressed={viewport === id}
                      onClick={() => setViewport(id)}
                      className={cn(
                        'flex h-[22px] w-6.5 items-center justify-center rounded-full transition-colors',
                        viewport === id
                          ? 'bg-background text-foreground shadow-2xs dark:bg-white/[0.12]'
                          : 'text-muted-foreground/75 hover:text-foreground',
                      )}
                    >
                      <Icon className="size-3.5" />
                    </button>
                  </Hint>
                ))}
              </div>

              {viewport !== 'desktop' && (
                <Hint label="旋转屏幕" side="bottom">
                  <button
                    type="button"
                    onClick={() => setLandscape((v) => !v)}
                    aria-label="横竖屏旋转"
                    className="text-muted-foreground hover:bg-foreground/[0.06] hover:text-foreground hidden size-7 items-center justify-center rounded-lg transition-colors sm:flex"
                  >
                    <RotateCcw className="size-3.5" />
                  </button>
                </Hint>
              )}
            </>
          )}

          <Popover open={tunnelPopoverOpen} onOpenChange={setTunnelPopoverOpen}>
            <Hint
              label={hostsShortcut ? `端口隧道 (-L / -R) · 主机管理 ${hostsShortcut}` : '端口隧道 (-L / -R)'}
              side="bottom"
            >
              <PopoverTrigger asChild>
                <button
                  type="button"
                  aria-label="端口隧道管理"
                  className="text-muted-foreground hover:bg-foreground/[0.06] hover:text-foreground relative flex size-7 shrink-0 items-center justify-center rounded-lg transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                >
                  <ArrowRightLeft className="size-3.5" />
                  {tunnels.filter((t) => t.state === 'active').length > 0 && (
                    <span className="absolute top-1 right-1 size-1.5 rounded-full bg-emerald-500" />
                  )}
                </button>
              </PopoverTrigger>
            </Hint>
            <PopoverContent align="end" className="w-[min(320px,calc(100vw-16px))] p-3">
              <div className="flex items-center justify-between gap-2 pb-1">
                <span className="text-xs font-semibold text-foreground">活跃端口隧道</span>
                <button
                  type="button"
                  onClick={() => void fetchTunnels()}
                  className="text-[11px] text-muted-foreground hover:text-foreground"
                >
                  刷新
                </button>
              </div>
              {tunnels.length === 0 ? (
                <div className="py-3 text-center text-xs text-muted-foreground">暂无活跃隧道</div>
              ) : (
                <div className="flex max-h-48 flex-col gap-1.5 overflow-y-auto">
                  {tunnels.map((t) => (
                    <div
                      key={t.tunnel_id}
                      className="flex items-center justify-between gap-2 rounded-lg border border-border/60 bg-foreground/[0.03] px-2.5 py-1.5 text-[11px]"
                    >
                      <div className="min-w-0 font-mono">
                        <div className="truncate font-medium text-foreground">
                          -{t.direction} :{t.bind_port} → :{t.target_port}
                        </div>
                        <div className="truncate text-[10px] text-muted-foreground">
                          {nodeName(t.node_ip, nodes, labels)} · {t.state}
                        </div>
                      </div>
                      <div className="flex shrink-0 items-center gap-0.5">
                        <button
                          type="button"
                          onClick={() => {
                            const fwd = `http://${t.bind_host === '0.0.0.0' ? '127.0.0.1' : t.bind_host}:${t.bind_port}/`
                            void copyText(fwd).then(
                              (ok) => ok && toast.success('已复制转发链接', { description: fwd }),
                            )
                          }}
                          title="复制转发链接"
                          aria-label="复制转发链接"
                          className="text-muted-foreground hover:text-foreground p-1"
                        >
                          <Copy className="size-3" />
                        </button>
                        <button
                          type="button"
                          onClick={() => {
                            void kTunnelClose(t.tunnel_id)
                              .then(() => fetchTunnels())
                              .catch(() => {})
                          }}
                          aria-label="关闭隧道"
                          className="text-muted-foreground hover:text-[var(--bad)] p-1"
                        >
                          <Trash2 className="size-3" />
                        </button>
                      </div>
                    </div>
                  ))}
                </div>
              )}
              {livePorts.length > 0 && effectiveNodeIp && (
                <div className="mt-1 border-t border-border/50 pt-2">
                  <div className="mb-1 text-[10.5px] text-muted-foreground">快速为发现的端口建 -L 转发：</div>
                  <div className="flex flex-wrap gap-1">
                    {livePorts.slice(0, 4).map((p) => (
                      <button
                        key={p.port}
                        type="button"
                        onClick={() => {
                          void kTunnelCreate({
                            node_ip: effectiveNodeIp,
                            direction: 'L',
                            bind_port: 0,
                            target_host: '127.0.0.1',
                            target_port: p.port,
                          })
                            .then(() => {
                              toast.success(`已建立 -L :${p.port} 转发`)
                              return fetchTunnels()
                            })
                            .catch((e) =>
                              toast.error('建立隧道失败', { description: (e as Error).message }),
                            )
                        }}
                        className="inline-flex items-center gap-1 rounded-full bg-foreground/[0.06] px-2 py-0.5 font-mono text-[10.5px] hover:bg-foreground/[0.12]"
                      >
                        <Plus className="size-2.5" />
                        <span>:{p.port}</span>
                      </button>
                    ))}
                  </div>
                </div>
              )}
            </PopoverContent>
          </Popover>

          <Hint label="新标签打开" side="bottom">
            <button
              type="button"
              onClick={() => {
                const safe = safeHttpUrl(url)
                if (safe) window.open(safe, '_blank', 'noopener,noreferrer')
              }}
              disabled={!url}
              aria-label="在新标签页打开"
              className="text-muted-foreground hover:bg-foreground/[0.06] hover:text-foreground flex size-7 shrink-0 items-center justify-center rounded-lg transition-colors disabled:opacity-30 disabled:pointer-events-none"
            >
              <ExternalLink className="size-3.5" />
            </button>
          </Hint>
        </div>

        {/* Sleek top loading progress hairline */}
        {loading && (
          <div className="pointer-events-none absolute right-0 bottom-0 left-0 h-[2px] overflow-hidden bg-transparent">
            <div className="bg-[var(--brand)] h-full w-1/3 animate-pulse rounded-full" />
          </div>
        )}
      </div>

      {/* Main area: Launcher Home OR Sandboxed Preview Canvas */}
      {!url ? (
        <div className="flex min-h-0 flex-1 flex-col items-center overflow-y-auto px-5 py-8">
          <div className="flex w-[min(560px,100%)] flex-col gap-6">
            {/* Hero launcher */}
            <div className="flex flex-col gap-3">
              <div className="flex items-center gap-2.5">
                <span className="bg-foreground/[0.06] text-foreground/85 flex size-9 shrink-0 items-center justify-center rounded-xl border border-border/60">
                  <Globe className="size-4.5" />
                </span>
                <div className="min-w-0">
                  <div className="text-foreground text-[14.5px] font-semibold">网页实时预览</div>
                  <div className="text-muted-foreground text-[12px]">
                    自动发现本机监听服务，经 Kore 安全沙箱反代嵌入，支持桌面/平板/手机多端预览
                  </div>
                </div>
              </div>

              <div className="flex min-w-0 items-center gap-2">
                <input
                  value={value}
                  onChange={(e) => setValue(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter') {
                      e.preventDefault()
                      navigate(value)
                    }
                  }}
                  autoFocus={Boolean(isFocused)}
                  spellCheck={false}
                  autoComplete="off"
                  aria-label="输入端口或完整 URL"
                  placeholder="输入端口（如 5173、8427）或完整 URL…"
                  className="bg-foreground/[0.035] text-foreground placeholder:text-muted-foreground/60 border-border/70 h-9 min-w-0 flex-1 rounded-xl border px-3.5 font-mono text-[12.5px] transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                />
                <button
                  type="button"
                  onClick={() => navigate(value)}
                  className="bg-foreground text-background hover:opacity-90 flex h-9 shrink-0 items-center gap-1.5 rounded-xl px-4 text-xs font-medium transition-opacity"
                >
                  <span>打开</span>
                  <ArrowRight className="size-3.5" />
                </button>
              </div>
            </div>

            {/* Live detected ports across ANY cluster node */}
            <div className="flex flex-col gap-2">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2">
                  <span className="text-muted-foreground flex items-center gap-1.5 text-[11.5px] font-medium">
                    <Radio className="size-3 text-emerald-500" />
                    <span>活跃监听服务</span>
                    {livePorts.length > 0 && (
                      <span className="text-muted-foreground/60 font-mono">({livePorts.length})</span>
                    )}
                  </span>
                  {nodeIps.length > 1 && (
                    <div className="inline-flex items-center gap-1 rounded-full border border-border/60 bg-foreground/[0.04] px-2 py-0.5 text-[11px]">
                      <Server className="size-3 text-muted-foreground" />
                      <select
                        aria-label="选择扫描端口的节点"
                        value={effectiveNodeIp}
                        onChange={(e) => {
                          setSelectedNodeIp(e.target.value)
                          void fetchPorts(e.target.value)
                        }}
                        className="rounded bg-transparent text-xs text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                      >
                        {nodeIps.map((ip) => {
                          const label = nodeName(ip, nodes, labels)
                          return (
                            <option key={ip} value={ip} className="bg-popover text-foreground">
                              {nodes[ip]?.self && label !== '本机' ? `${label} (本机)` : label}
                            </option>
                          )
                        })}
                      </select>
                    </div>
                  )}
                </div>
                <div className="flex items-center gap-2">
                  {livePorts.length > 6 && (
                    <input
                      value={portFilter}
                      onChange={(e) => setPortFilter(e.target.value)}
                      placeholder="筛选端口或进程…"
                      aria-label="筛选端口或进程"
                      className="bg-foreground/[0.04] text-foreground placeholder:text-muted-foreground/55 border-border/50 h-6 w-32 rounded-md border px-2 font-mono text-[11px] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                    />
                  )}
                  <button
                    type="button"
                    onClick={() => void fetchPorts()}
                    disabled={portsLoading}
                    className="text-muted-foreground hover:text-foreground inline-flex items-center gap-1 text-[11px] transition-colors"
                  >
                    {portsLoading ? (
                      <Loader2 className="size-3 animate-spin" />
                    ) : (
                      <RotateCw className="size-3" />
                    )}
                    <span>重新探测</span>
                  </button>
                </div>
              </div>

              {livePorts.length > 0 ? (
                <div className="grid grid-cols-2 gap-2 sm:grid-cols-3">
                  {livePorts
                    .filter((p) => {
                      const q = portFilter.trim().toLowerCase()
                      if (!q) return true
                      return String(p.port).includes(q) || (p.process || '').toLowerCase().includes(q)
                    })
                    .slice(0, 12)
                    .map((p) => {
                      const targetHost =
                        effectiveNodeIp && effectiveNodeIp !== selfIp ? effectiveNodeIp : 'localhost'
                      const targetUrl = `http://${targetHost}:${p.port}/`
                      return (
                        <div
                          key={`${targetHost}:${p.port}`}
                          className="group bg-foreground/[0.03] hover:bg-foreground/[0.07] border-border/55 flex items-center gap-1.5 rounded-xl border px-3 py-2 text-left transition-colors"
                        >
                          <button
                            type="button"
                            onClick={() => navigate(targetUrl)}
                            className="flex min-w-0 flex-1 items-center gap-2 text-left"
                          >
                            <span className="size-1.5 shrink-0 rounded-full bg-emerald-500" />
                            <div className="min-w-0 flex-1">
                              <div className="text-foreground font-mono text-[12.5px] font-medium">
                                :{p.port}
                              </div>
                              <div className="text-muted-foreground/70 truncate font-mono text-[10.5px]">
                                {p.process || p.host}
                              </div>
                            </div>
                          </button>
                          <button
                            type="button"
                            title="复制转发链接"
                            aria-label={`复制 :${p.port} 转发链接`}
                            onClick={(e) => {
                              e.stopPropagation()
                              void (async () => {
                                let copyVal = targetUrl
                                try {
                                  const proxied = await proxyUrl(targetUrl)
                                  copyVal = new URL(proxied, window.location.origin).href
                                } catch {
                                  /* fallback to direct targetUrl */
                                }
                                const ok = await copyText(copyVal)
                                if (ok) toast.success('已复制转发链接', { description: `:${p.port}` })
                              })()
                            }}
                            className="text-muted-foreground/60 hover:bg-foreground/[0.08] hover:text-foreground flex size-6 shrink-0 items-center justify-center rounded-md transition-colors"
                          >
                            <Copy className="size-3" />
                          </button>
                          <ArrowRight className="text-muted-foreground/40 group-hover:text-foreground size-3 shrink-0 transition-colors" />
                        </div>
                      )
                    })}
                </div>
              ) : (
                <div className="flex flex-wrap gap-1.5">
                  {PRESET_PORTS.map((port) => (
                    <button
                      key={port}
                      type="button"
                      onClick={() => navigate(port)}
                      className="bg-foreground/[0.03] hover:bg-foreground/[0.07] text-foreground border-border/55 flex items-center gap-1 rounded-lg border px-2.5 py-1.5 font-mono text-xs transition-colors"
                    >
                      <span className="text-muted-foreground">:</span>
                      {port}
                    </button>
                  ))}
                </div>
              )}
            </div>

            {/* Bookmarks */}
            {bookmarks.length > 0 && (
              <div className="flex flex-col gap-2">
                <div className="text-muted-foreground flex items-center gap-1.5 text-[11.5px] font-medium">
                  <Star className="size-3 text-amber-500" />
                  <span>收藏夹</span>
                </div>
                <div className="grid grid-cols-1 gap-1.5 sm:grid-cols-2">
                  {bookmarks.map((b) => (
                    <div
                      key={b.url}
                      className="group bg-foreground/[0.03] hover:bg-foreground/[0.065] border-border/55 flex items-center gap-2 rounded-xl border px-3 py-2 transition-colors"
                    >
                      <button
                        type="button"
                        onClick={() => navigate(b.url)}
                        className="min-w-0 flex-1 truncate text-left font-mono text-[12px] text-foreground"
                        title={b.url}
                      >
                        {b.label}
                      </button>
                      <button
                        type="button"
                        onClick={() => removeBookmark(b.url)}
                        aria-label={`移除收藏 ${b.label}`}
                        className="text-muted-foreground/60 hover:text-foreground flex size-6 shrink-0 items-center justify-center rounded-md opacity-100 transition-opacity focus-visible:opacity-100 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring sm:opacity-0 sm:group-hover:opacity-100 touch:opacity-100"
                      >
                        <X className="size-3" />
                      </button>
                    </div>
                  ))}
                </div>
              </div>
            )}

            {/* Recent URLs */}
            {recents.length > 0 && (
              <div className="flex flex-col gap-2">
                <div className="flex items-center justify-between">
                  <span className="text-muted-foreground flex items-center gap-1.5 text-[11.5px] font-medium">
                    <Clock className="size-3" />
                    <span>最近访问</span>
                  </span>
                  <button
                    type="button"
                    onClick={clearRecents}
                    className="text-muted-foreground/65 hover:text-foreground text-[11px] transition-colors"
                  >
                    清空
                  </button>
                </div>
                <div className="flex flex-wrap gap-1.5">
                  {recents.map((u) => (
                    <button
                      key={u}
                      type="button"
                      onClick={() => navigate(u)}
                      title={u}
                      className="bg-foreground/[0.03] hover:bg-foreground/[0.07] text-foreground/85 border-border/50 max-w-[240px] truncate rounded-lg border px-2.5 py-1 font-mono text-[11.5px] transition-colors"
                    >
                      {shortHostLabel(u)}
                    </button>
                  ))}
                </div>
              </div>
            )}
          </div>
        </div>
      ) : loadErr ? (
        <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-3 p-6 text-center">
          <div className="text-muted-foreground text-xs">加载失败：{loadErr}</div>
          <div className="flex items-center gap-2">
            <button
              type="button"
              onClick={reload}
              className="bg-foreground/[0.06] hover:bg-foreground/[0.1] text-foreground rounded-lg px-3 py-1.5 text-xs font-medium"
            >
              重试
            </button>
            <button
              type="button"
              onClick={goHome}
              className="text-muted-foreground hover:text-foreground rounded-lg px-3 py-1.5 text-xs"
            >
              返回启动台
            </button>
          </div>
        </div>
      ) : (
        <div
          className={cn(
            'flex min-h-0 flex-1 flex-col',
            deviceDims ? 'items-center overflow-auto p-5' : 'overflow-hidden',
          )}
          style={
            deviceDims
              ? {
                  backgroundImage:
                    'radial-gradient(circle, color-mix(in srgb, currentColor 8%, transparent) 1px, transparent 1px)',
                  backgroundSize: '18px 18px',
                }
              : undefined
          }
        >
          {deviceDims && (
            <div className="mb-2.5 flex shrink-0 items-center gap-2 rounded-full bg-foreground/[0.06] px-3 py-1 font-mono text-[11px] text-muted-foreground">
              <span>{deviceDims.label}</span>
              <span className="opacity-40">·</span>
              <span>
                {deviceDims.w} × {deviceDims.h}
              </span>
            </div>
          )}
          <div
            style={deviceDims ? { width: deviceDims.w, height: deviceDims.h } : undefined}
            className={cn(
              'flex flex-col overflow-hidden bg-card',
              deviceDims
                ? 'border-border/80 shrink-0 rounded-[22px] border-2 shadow-lg dark:shadow-[0_12px_40px_rgba(0,0,0,0.45)]'
                : 'min-h-0 flex-1',
            )}
          >
            <iframe
              key={iframeSandbox}
              ref={frameRef}
              onLoad={() => setLoading(false)}
              className="h-full w-full flex-1 bg-card"
              referrerPolicy="no-referrer"
              sandbox={iframeSandbox}
              title="浏览器窗口"
            />
          </div>
        </div>
      )}
    </div>
  )
}
