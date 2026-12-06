import { useEffect, useRef, useState } from 'react'
import { ArrowRight, ExternalLink, Globe, RotateCw } from 'lucide-react'
import { normUrl, proxyUrl } from '@/lib/wm/web'
import { wmStore } from '@/lib/wm/store'

const PRESET_PORTS = ['3000', '5173', '8000', '8080', '8198', '8427']

// Browser window: Orca-style sleek address bar + sandboxed iframe fed by the board's reverse proxy,
// with a centered Quick Preview launcher when no URL has been entered yet.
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
  const [loading, setLoading] = useState(false)
  const [reloadTick, setReloadTick] = useState(0)

  // Keep local state in sync when `url` prop updates externally.
  useEffect(() => {
    const next = initial || ''
    if (next !== url) {
      setUrl(next)
      setValue(next)
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [initial])

  useEffect(() => {
    if (!url) {
      setLoading(false)
      return
    }
    let alive = true
    setLoading(true)
    proxyUrl(url)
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
      .catch(() => alive && setLoading(false))
    return () => {
      alive = false
    }
  }, [url, reloadTick])

  const navigate = (raw: string) => {
    const u = normUrl(raw)
    if (!u) return
    setValue(u)
    setUrl(u)
    if (onUrlChange) onUrlChange(u)
    else wmStore.setWin(winId, 'web', { url: u })
  }

  const go = () => navigate(value)

  const reload = () => {
    if (url) setReloadTick((t) => t + 1)
    else go()
  }

  return (
    <div className="bg-card absolute inset-0 flex flex-col">
      <div className="border-border/60 bg-[var(--tab-bar,var(--card))] flex h-9 shrink-0 items-center gap-1.5 border-b px-2">
        <button
          type="button"
          onClick={reload}
          disabled={!url && !value.trim()}
          className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-7 shrink-0 items-center justify-center rounded-md transition-colors disabled:opacity-40"
          aria-label="刷新"
          title="刷新"
        >
          <RotateCw className={loading ? 'size-3.5 animate-spin' : 'size-3.5'} />
        </button>
        <div className="relative flex min-w-0 flex-1 items-center">
          <Globe className="text-muted-foreground/75 pointer-events-none absolute left-2.5 size-3.5" />
          <input
            value={value}
            onChange={(e) => setValue(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') {
                e.preventDefault()
                go()
              } else if (e.key === 'Escape') {
                setValue(url)
                ;(e.target as HTMLInputElement).blur()
              }
            }}
            onFocus={(e) => e.currentTarget.select()}
            spellCheck={false}
            autoComplete="off"
            placeholder="5173、localhost:8080 或内部服务地址"
            aria-label="地址"
            className="bg-muted/55 text-foreground placeholder:text-muted-foreground focus:bg-card focus:ring-ring h-7 min-w-0 flex-1 rounded-full pr-3 pl-7 text-xs outline-none ring-1 ring-border/70 transition-colors focus:ring-2"
          />
        </div>
        <button
          type="button"
          onClick={() => url && window.open(url, '_blank', 'noopener')}
          disabled={!url}
          className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-7 shrink-0 items-center justify-center rounded-md transition-colors disabled:opacity-40"
          aria-label="在新标签页打开"
          title="在新标签页打开"
        >
          <ExternalLink className="size-3.5" />
        </button>
      </div>

      {!url ? (
        <div className="bg-card flex min-h-0 flex-1 flex-col items-center justify-center overflow-y-auto px-5 py-8">
          <div className="border-border/70 bg-background/55 flex w-[min(420px,100%)] flex-col gap-4 rounded-xl border p-5 shadow-xs">
            <div className="flex items-center gap-2.5">
              <span className="bg-info-bg text-info flex size-8 shrink-0 items-center justify-center rounded-lg">
                <Globe className="size-4" />
              </span>
              <div className="min-w-0">
                <div className="text-foreground text-[13.5px] font-medium">快速预览</div>
                <div className="text-muted-foreground text-[11.5px]">
                  输入本地端口或内部服务地址，通过 Kore 反向代理实时嵌入预览
                </div>
              </div>
            </div>

            <div className="flex items-center gap-1.5">
              <input
                value={value}
                onChange={(e) => setValue(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter') {
                    e.preventDefault()
                    go()
                  }
                }}
                autoFocus
                spellCheck={false}
                autoComplete="off"
                placeholder="例如 5173、localhost:3000 或 http://..."
                className="bg-card text-foreground placeholder:text-muted-foreground border-border h-8 min-w-0 flex-1 rounded-lg border px-3 text-xs outline-none focus:border-ring"
              />
              <button
                type="button"
                onClick={go}
                className="bg-primary text-primary-foreground hover:bg-primary/90 flex h-8 shrink-0 items-center gap-1 rounded-lg px-3 text-xs font-medium transition-colors"
              >
                打开
                <ArrowRight className="size-3.5" />
              </button>
            </div>

            <div className="flex flex-col gap-1.5">
              <div className="text-muted-foreground text-[11px]">常用本地端口</div>
              <div className="flex flex-wrap gap-1.5">
                {PRESET_PORTS.map((port) => (
                  <button
                    key={port}
                    type="button"
                    onClick={() => navigate(port)}
                    className="bg-card hover:bg-accent text-foreground border-border/75 flex items-center gap-1 rounded-md border px-2.5 py-1 font-mono text-xs transition-colors"
                  >
                    <span className="text-muted-foreground">:</span>
                    {port}
                  </button>
                ))}
              </div>
            </div>
          </div>
        </div>
      ) : (
        <iframe
          ref={frameRef}
          onLoad={() => setLoading(false)}
          className="min-h-0 flex-1 bg-[var(--panel,#fff)]"
          referrerPolicy="no-referrer"
          sandbox="allow-scripts allow-forms allow-popups allow-popups-to-escape-sandbox allow-modals allow-downloads"
          title="浏览器窗口"
        />
      )}
    </div>
  )
}
