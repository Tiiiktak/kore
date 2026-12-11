import { useCallback, useEffect, useRef, useState } from 'react'
import {
  ArrowLeft,
  ArrowRight,
  Check,
  Clock,
  Copy,
  ExternalLink,
  Globe,
  Home,
  Loader2,
  Monitor,
  Radio,
  RotateCcw,
  RotateCw,
  Shield,
  Smartphone,
  Star,
  Tablet,
  X,
} from 'lucide-react'
import { toast } from 'sonner'
import { Hint } from '@/components/Hint'
import { apiGet } from '@/lib/api'
import { copyText } from '@/lib/clipboard'
import { cn } from '@/lib/utils'
import { wmStore } from '@/lib/wm/store'
import { normUrl, proxyUrl } from '@/lib/wm/web'

interface LivePort {
  port: number
  host: string
  process: string
}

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
  winId,
  url: initial,
  onUrlChange,
}: {
  winId: string
  url?: string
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

  const [livePorts, setLivePorts] = useState<LivePort[]>([])
  const [portFilter, setPortFilter] = useState('')
  const [portsLoading, setPortsLoading] = useState(false)
  const [bookmarks, setBookmarks] = useState<Bookmark[]>(() => loadJson<Bookmark[]>(BOOKMARKS_KEY, []))
  const [recents, setRecents] = useState<string[]>(() => loadJson<string[]>(RECENTS_KEY, []))

  const fetchPorts = useCallback(async () => {
    setPortsLoading(true)
    try {
      const r = await apiGet<{ ok: boolean; ports?: LivePort[] }>('/api/kore/ports')
      if (r.ok && Array.isArray(r.ports)) {
        setLivePorts(r.ports)
      }
    } catch {
      /* ignore */
    } finally {
      setPortsLoading(false)
    }
  }, [])

  useEffect(() => {
    if (!url) void fetchPorts()
  }, [url, fetchPorts])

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
  }, [url, reloadTick, mode])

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
    if (onUrlChange) onUrlChange(u)
    else wmStore.setWin(winId, 'web', { url: u })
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
    if (onUrlChange) onUrlChange('')
    else wmStore.setWin(winId, 'web', { url: '' })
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
      <div className="relative flex h-10 shrink-0 items-center gap-1.5 border-b border-border/50 px-2">
        {/* Back / Forward / Reload / Home */}
        <div className="flex shrink-0 items-center gap-0.5">
          <Hint label="后退" side="bottom">
            <button
              type="button"
              onClick={goBack}
              disabled={!canBack}
              aria-label="后退"
              className="text-muted-foreground hover:bg-foreground/[0.06] hover:text-foreground flex size-7 items-center justify-center rounded-lg transition-colors disabled:opacity-30 disabled:pointer-events-none"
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
              className="text-muted-foreground hover:bg-foreground/[0.06] hover:text-foreground flex size-7 items-center justify-center rounded-lg transition-colors disabled:opacity-30 disabled:pointer-events-none"
            >
              <ArrowRight className="size-3.5" />
            </button>
          </Hint>
          <Hint label={url ? '刷新页面' : '刷新端口探测'} side="bottom">
            <button
              type="button"
              onClick={reload}
              aria-label="刷新"
              className="text-muted-foreground hover:bg-foreground/[0.06] hover:text-foreground flex size-7 items-center justify-center rounded-lg transition-colors"
            >
              <RotateCw className={cn('size-3.5', (loading || portsLoading) && 'animate-spin')} />
            </button>
          </Hint>
          {url && (
            <Hint label="返回启动台（活跃端口 & 收藏）" side="bottom">
              <button
                type="button"
                onClick={goHome}
                aria-label="返回启动台"
                className="text-muted-foreground hover:bg-foreground/[0.06] hover:text-foreground flex size-7 items-center justify-center rounded-lg transition-colors"
              >
                <Home className="size-3.5" />
              </button>
            </Hint>
          )}
        </div>

        {/* Omnibox address bar */}
        <div className="bg-foreground/[0.04] hover:bg-foreground/[0.055] focus-within:bg-background/90 focus-within:ring-ring/50 flex h-7 min-w-0 flex-1 items-center gap-1 rounded-full px-1.5 ring-1 ring-border/55 transition-colors focus-within:ring-2">
          <Hint
            label={
              mode === 'proxy'
                ? '当前：Kore 沙箱反代（穿透内网/单端口可用，点击切直连）'
                : '当前：浏览器直连模式（点击切回 Kore 反代）'
            }
            side="bottom"
          >
            <button
              type="button"
              onClick={() => setMode((m) => (m === 'proxy' ? 'direct' : 'proxy'))}
              aria-label="切换代理模式"
              className={cn(
                'inline-flex h-5 shrink-0 items-center gap-1 rounded-full px-1.5 text-[10.5px] font-medium transition-colors',
                mode === 'proxy'
                  ? 'bg-emerald-500/12 text-emerald-600 hover:bg-emerald-500/20 dark:text-emerald-300/90'
                  : 'bg-amber-500/12 text-amber-600 hover:bg-amber-500/20 dark:text-amber-300/90',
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
            aria-label="地址"
            className="text-foreground placeholder:text-muted-foreground/60 min-w-0 flex-1 bg-transparent px-1 font-mono text-[12px] outline-none"
          />

          {url && (
            <div className="flex shrink-0 items-center gap-0.5 pr-0.5">
              <Hint label={isBookmarked ? '取消收藏' : '收藏到启动台'} side="bottom">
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
                    { id: 'desktop', label: '桌面自适应', Icon: Monitor },
                    { id: 'tablet', label: '平板 768×1024', Icon: Tablet },
                    { id: 'mobile', label: '手机 390×844', Icon: Smartphone },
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
                <Hint label="横竖屏旋转" side="bottom">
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

          <Hint label="在新标签页打开" side="bottom">
            <button
              type="button"
              onClick={() => url && window.open(url, '_blank', 'noopener')}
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

              <div className="flex items-center gap-2">
                <input
                  value={value}
                  onChange={(e) => setValue(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter') {
                      e.preventDefault()
                      navigate(value)
                    }
                  }}
                  autoFocus
                  spellCheck={false}
                  autoComplete="off"
                  placeholder="输入端口（如 5173、8427）或完整 URL…"
                  className="bg-foreground/[0.035] text-foreground placeholder:text-muted-foreground/60 border-border/70 focus:border-ring h-9 min-w-0 flex-1 rounded-xl border px-3.5 font-mono text-[12.5px] outline-none transition-colors"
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

            {/* Live detected ports on this host */}
            <div className="flex flex-col gap-2">
              <div className="flex items-center justify-between gap-2">
                <span className="text-muted-foreground flex items-center gap-1.5 text-[11.5px] font-medium">
                  <Radio className="size-3 text-emerald-500" />
                  <span>本机活跃监听服务</span>
                  {livePorts.length > 0 && (
                    <span className="text-muted-foreground/60 font-mono">({livePorts.length})</span>
                  )}
                </span>
                <div className="flex items-center gap-2">
                  {livePorts.length > 6 && (
                    <input
                      value={portFilter}
                      onChange={(e) => setPortFilter(e.target.value)}
                      placeholder="筛选端口或进程…"
                      aria-label="筛选端口或进程"
                      className="bg-foreground/[0.04] text-foreground placeholder:text-muted-foreground/55 border-border/50 h-6 w-32 rounded-md border px-2 font-mono text-[11px] outline-none focus:border-ring"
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
                    .map((p) => (
                    <button
                      key={p.port}
                      type="button"
                      onClick={() => navigate(`http://localhost:${p.port}/`)}
                      className="group bg-foreground/[0.03] hover:bg-foreground/[0.07] border-border/55 flex items-center gap-2 rounded-xl border px-3 py-2 text-left transition-colors"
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
                      <ArrowRight className="text-muted-foreground/40 group-hover:text-foreground size-3 shrink-0 transition-colors" />
                    </button>
                  ))}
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
                        aria-label="移除收藏"
                        className="text-muted-foreground/50 hover:text-foreground opacity-0 transition-opacity group-hover:opacity-100"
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
              'flex flex-col overflow-hidden bg-white',
              deviceDims
                ? 'border-border/80 shrink-0 rounded-[22px] border-2 shadow-[0_12px_40px_rgba(0,0,0,0.28)]'
                : 'min-h-0 flex-1',
            )}
          >
            <iframe
              ref={frameRef}
              onLoad={() => setLoading(false)}
              className="h-full w-full flex-1 bg-white"
              referrerPolicy="no-referrer"
              sandbox="allow-scripts allow-forms allow-popups allow-popups-to-escape-sandbox allow-modals allow-downloads"
              title="浏览器窗口"
            />
          </div>
        </div>
      )}
    </div>
  )
}
