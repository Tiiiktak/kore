import { useCallback, useEffect, useState, type FormEvent } from 'react'
import { ExternalLink, Globe, Loader2, Radio, RefreshCw } from 'lucide-react'
import { toast } from 'sonner'
import { apiGet, apiUrl } from '@/core/api'
import type { PortInfo } from '@/core/types'
import { cn } from '@/core/utils'
import { errMsg, strToBase64UrlNoPad } from '@/views/viewUtils'

const QUICK_FALLBACK_PORTS = [3000, 5173, 8000, 8080, 8427] as const

function normalizeTargetUrl(raw: string): string {
  const s = raw.trim()
  if (!s) return ''
  if (/^:\d+/.test(s)) return `http://127.0.0.1${s}`
  if (/^\d+$/.test(s)) return `http://127.0.0.1:${s}/`
  return /^https?:\/\//i.test(s) ? s : `http://${s}`
}

function buildWviewSrc(ticket: string, rawUrl: string): string | null {
  try {
    const u = new URL(normalizeTargetUrl(rawUrl))
    if (u.protocol !== 'http:' && u.protocol !== 'https:') return null
    const b64 = strToBase64UrlNoPad(u.origin)
    const rest = (u.pathname + u.search).replace(/^\/+/, '')
    return apiUrl(`/api/v2/wview/${encodeURIComponent(ticket)}/${b64}${rest ? `/${rest}` : ''}`)
  } catch {
    return null
  }
}

export function BrowserView({ initialUrl = '', nodeIp }: { initialUrl?: string; nodeIp?: string }) {
  const [inputUrl, setInputUrl] = useState(initialUrl)
  const [activeUrl, setActiveUrl] = useState(initialUrl ? normalizeTargetUrl(initialUrl) : '')
  const [ticket, setTicket] = useState<string | null>(null)
  const [ports, setPorts] = useState<PortInfo[]>([])
  const [loadingTicket, setLoadingTicket] = useState(false)
  const [frameKey, setFrameKey] = useState(0)

  const refreshTicket = useCallback(async () => {
    setLoadingTicket(true)
    try {
      const res = await apiGet<{ ok: boolean; ticket?: string; error?: string }>('/api/v2/wview-ticket')
      if (!res.ok || !res.ticket) throw new Error(res.error || '无法获取预览票据')
      setTicket(res.ticket)
    } catch (e) {
      toast.error(errMsg(e))
    } finally {
      setLoadingTicket(false)
    }
  }, [])

  const refreshPorts = useCallback(async () => {
    try {
      const qs = nodeIp ? `?node_ip=${encodeURIComponent(nodeIp)}` : ''
      const res = await apiGet<{ ok: boolean; ports?: PortInfo[] }>(`/api/v2/ports${qs}`)
      if (res.ok) setPorts(res.ports ?? [])
    } catch {
      /* ignore transient port scan errors */
    }
  }, [nodeIp])

  useEffect(() => {
    void refreshTicket()
    void refreshPorts()
  }, [refreshTicket, refreshPorts])

  function navigateTo(url: string) {
    const norm = normalizeTargetUrl(url)
    if (!norm) return
    setInputUrl(norm)
    setActiveUrl(norm)
    setFrameKey((k) => k + 1)
  }

  function handleSubmit(e: FormEvent) {
    e.preventDefault()
    navigateTo(inputUrl)
  }

  const iframeSrc = ticket && activeUrl ? buildWviewSrc(ticket, activeUrl) : null

  return (
    <div className="flex h-full w-full flex-col overflow-hidden bg-card text-foreground">
      <div className="shrink-0 space-y-2 border-b border-border/70 bg-muted/30 px-2.5 py-2">
        <form onSubmit={handleSubmit} className="flex items-center gap-1.5">
          <Globe className="ml-1 size-4 shrink-0 text-muted-foreground" />
          <input
            type="text"
            value={inputUrl}
            onChange={(e) => setInputUrl(e.target.value)}
            placeholder="输入本地服务地址，例如 http://127.0.0.1:8080 或 :3000"
            className="h-8 flex-1 rounded-lg border border-border bg-background px-2.5 font-mono text-xs text-foreground placeholder:text-muted-foreground/70 outline-none focus:border-foreground/30"
          />
          <button
            type="submit"
            className="h-8 rounded-lg bg-primary px-3 text-xs font-medium text-primary-foreground transition-opacity hover:opacity-90 cursor-pointer"
          >
            前往
          </button>
          <button
            type="button"
            onClick={() => {
              if (!ticket) void refreshTicket()
              void refreshPorts()
              setFrameKey((k) => k + 1)
            }}
            className="flex size-8 items-center justify-center rounded-lg border border-border bg-card text-muted-foreground transition-colors hover:bg-accent hover:text-foreground cursor-pointer"
            title="刷新"
          >
            <RefreshCw className={cn('size-3.5', loadingTicket && 'animate-spin')} />
          </button>
          <button
            type="button"
            disabled={!iframeSrc}
            onClick={() => iframeSrc && window.open(iframeSrc, '_blank', 'noopener,noreferrer')}
            className="flex size-8 items-center justify-center rounded-lg border border-border bg-card text-muted-foreground transition-colors hover:bg-accent hover:text-foreground disabled:opacity-40 cursor-pointer"
            title="新标签页打开"
          >
            <ExternalLink className="size-3.5" />
          </button>
        </form>

        <div className="scrollbar-sleek flex items-center gap-1.5 overflow-x-auto pb-0.5">
          <span className="flex shrink-0 items-center gap-1 text-[10.5px] text-muted-foreground">
            <Radio className={cn('size-3', ports.length > 0 ? 'text-[var(--ok)]' : 'text-muted-foreground/70')} />
            <span>{ports.length > 0 ? '监听端口' : '快捷端口'}</span>
          </span>
          {ports.length > 0
            ? ports.slice(0, 14).map((p, idx) => {
                const target = `http://127.0.0.1:${p.port}/`
                const selected = activeUrl === target
                return (
                  <button
                    key={`${p.bind}:${p.port}:${p.pid ?? idx}`}
                    type="button"
                    onClick={() => navigateTo(target)}
                    className={cn(
                      'shrink-0 rounded-full border px-2.5 py-0.5 font-mono text-[11px] transition-colors cursor-pointer',
                      selected
                        ? 'border-transparent bg-primary text-primary-foreground'
                        : 'border-border bg-card text-muted-foreground hover:bg-accent hover:text-foreground',
                    )}
                  >
                    :{p.port}
                    {p.process ? ` ${p.process}` : ''}
                  </button>
                )
              })
            : QUICK_FALLBACK_PORTS.map((port) => {
                const target = `http://127.0.0.1:${port}/`
                const selected = activeUrl === target
                return (
                  <button
                    key={port}
                    type="button"
                    onClick={() => navigateTo(target)}
                    className={cn(
                      'shrink-0 rounded-full border px-2.5 py-0.5 font-mono text-[11px] transition-colors cursor-pointer',
                      selected
                        ? 'border-transparent bg-primary text-primary-foreground'
                        : 'border-border bg-card text-muted-foreground hover:bg-accent hover:text-foreground',
                    )}
                  >
                    :{port}
                  </button>
                )
              })}
        </div>
      </div>

      <div className="relative min-h-0 flex-1 bg-background">
        {iframeSrc ? (
          <iframe
            key={frameKey}
            src={iframeSrc}
            title={`WView ${activeUrl}`}
            className="h-full w-full border-0 bg-white"
            sandbox="allow-scripts allow-same-origin allow-forms allow-popups allow-downloads"
          />
        ) : (
          <div className="flex h-full flex-col items-center justify-center gap-2 p-6 text-xs text-muted-foreground">
            {loadingTicket ? (
              <>
                <Loader2 className="size-5 animate-spin text-foreground" />
                <span>正在申请代理票据…</span>
              </>
            ) : (
              <>
                <Globe className="size-8 opacity-30" />
                <span>选择上方监听端口或输入本地 URL 以内嵌预览</span>
              </>
            )}
          </div>
        )}
      </div>
    </div>
  )
}
