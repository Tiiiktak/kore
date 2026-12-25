import { useCallback, useEffect, useRef, useState, type FormEvent } from 'react'
import { ArrowLeft, ArrowRight, ExternalLink, Globe, Loader2, Radio, RefreshCw } from 'lucide-react'
import { toast } from 'sonner'
import { apiGet, apiPost, apiUrl } from '@/core/api'
import { useI18n } from '@/core/useI18n'
import type { PortInfo } from '@/core/types'
import { cn } from '@/core/utils'
import { errMsg, strToBase64UrlNoPad } from '@/views/viewUtils'

const QUICK_FALLBACK_PORTS = [3000, 5173, 8000, 8080, 8427] as const

export function normalizeTargetUrl(raw: string): string {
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

export function BrowserView({
  initialUrl = '',
  nodeIp,
  onUrlChange,
  blockId,
}: {
  initialUrl?: string
  nodeIp?: string
  onUrlChange?: (url: string) => void
  blockId?: string
}) {
  const { t } = useI18n()
  const initialNorm = initialUrl ? normalizeTargetUrl(initialUrl) : ''
  const [inputUrl, setInputUrl] = useState(initialNorm)
  const [history, setHistory] = useState<string[]>(() => (initialNorm ? [initialNorm] : []))
  const [histIdx, setHistIdx] = useState(() => (initialNorm ? 0 : -1))
  const [ticket, setTicket] = useState<string | null>(null)
  const [ports, setPorts] = useState<PortInfo[]>([])
  const [loadingTicket, setLoadingTicket] = useState(false)
  const [frameKey, setFrameKey] = useState(0)
  const lastExternalUrlRef = useRef(initialNorm)
  const onUrlChangeRef = useRef(onUrlChange)
  onUrlChangeRef.current = onUrlChange

  const activeUrl = histIdx >= 0 && histIdx < history.length ? history[histIdx] : ''
  const canBack = histIdx > 0
  const canForward = histIdx >= 0 && histIdx < history.length - 1

  const refreshTicket = useCallback(async () => {
    setLoadingTicket(true)
    try {
      const res = await apiGet<{ ok: boolean; ticket?: string; error?: string }>('/api/v2/wview-ticket')
      if (!res.ok || !res.ticket) throw new Error(res.error || t('browser.ticketError'))
      setTicket(res.ticket)
    } catch (e) {
      toast.error(errMsg(e))
    } finally {
      setLoadingTicket(false)
    }
  }, [t])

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

  // Sync external panel_config.url changes (e.g. from another connected client)
  useEffect(() => {
    const norm = initialUrl ? normalizeTargetUrl(initialUrl) : ''
    if (norm && norm !== lastExternalUrlRef.current) {
      lastExternalUrlRef.current = norm
      setInputUrl(norm)
      setHistory((prev) => {
        const sliced = histIdx >= 0 ? prev.slice(0, histIdx + 1) : []
        if (sliced[sliced.length - 1] === norm) return prev
        return [...sliced, norm]
      })
      setHistIdx((prev) => (prev < 0 ? 0 : prev + 1))
      setFrameKey((k) => k + 1)
    }
  }, [initialUrl, histIdx])

  function navigateTo(url: string) {
    const norm = normalizeTargetUrl(url)
    if (!norm) return
    setInputUrl(norm)
    setHistory((prev) => {
      const base = histIdx >= 0 ? prev.slice(0, histIdx + 1) : []
      if (base[base.length - 1] === norm) return base
      return [...base, norm]
    })
    setHistIdx((prev) => {
      const cur = prev >= 0 ? history[prev] : ''
      return cur === norm ? prev : prev + 1
    })
    setFrameKey((k) => k + 1)
    if (norm !== lastExternalUrlRef.current) {
      lastExternalUrlRef.current = norm
      onUrlChangeRef.current?.(norm)
    }
  }

  function goBack() {
    if (!canBack) return
    const nextIdx = histIdx - 1
    const nextUrl = history[nextIdx]
    setHistIdx(nextIdx)
    setInputUrl(nextUrl)
    setFrameKey((k) => k + 1)
    lastExternalUrlRef.current = nextUrl
    onUrlChangeRef.current?.(nextUrl)
  }

  function goForward() {
    if (!canForward) return
    const nextIdx = histIdx + 1
    const nextUrl = history[nextIdx]
    setHistIdx(nextIdx)
    setInputUrl(nextUrl)
    setFrameKey((k) => k + 1)
    lastExternalUrlRef.current = nextUrl
    onUrlChangeRef.current?.(nextUrl)
  }

  function handleSubmit(e: FormEvent) {
    e.preventDefault()
    navigateTo(inputUrl)
  }

  const iframeSrc = ticket && activeUrl ? buildWviewSrc(ticket, activeUrl) : null

  const reportTelemetry = useCallback(
    (loadState: 'loading' | 'loaded' | 'error') => {
      if (!blockId) return
      void apiPost<void>(`/api/v2/blocks/${encodeURIComponent(blockId)}/telemetry`, {
        kind: 'browser',
        load_state: loadState,
        url: activeUrl,
      }).catch(() => {})
    },
    [blockId, activeUrl],
  )

  useEffect(() => {
    if (!blockId || !iframeSrc || !activeUrl) return
    reportTelemetry('loading')
  }, [blockId, iframeSrc, activeUrl, reportTelemetry])

  return (
    <div
      data-panel-flavor="browser"
      className="@container flex h-full w-full flex-col overflow-hidden bg-card text-foreground"
    >
      <div className="shrink-0 space-y-1.5 border-b border-border/70 bg-muted/30 px-2 py-1.5">
        <form onSubmit={handleSubmit} className="flex items-center gap-1">
          <div className="flex shrink-0 items-center gap-0.5">
            <button
              type="button"
              disabled={!canBack}
              onClick={goBack}
              title={t('browser.back')}
              aria-label={t('browser.back')}
              className="flex size-7 items-center justify-center rounded-lg text-muted-foreground transition-colors hover:bg-accent hover:text-foreground disabled:opacity-35 cursor-pointer disabled:cursor-default"
            >
              <ArrowLeft className="size-3.5" />
            </button>
            <button
              type="button"
              disabled={!canForward}
              onClick={goForward}
              title={t('browser.forward')}
              aria-label={t('browser.forward')}
              className="flex size-7 items-center justify-center rounded-lg text-muted-foreground transition-colors hover:bg-accent hover:text-foreground disabled:opacity-35 cursor-pointer disabled:cursor-default"
            >
              <ArrowRight className="size-3.5" />
            </button>
            <button
              type="button"
              onClick={() => {
                if (!ticket) void refreshTicket()
                void refreshPorts()
                setFrameKey((k) => k + 1)
              }}
              className="flex size-7 items-center justify-center rounded-lg text-muted-foreground transition-colors hover:bg-accent hover:text-foreground cursor-pointer"
              title={t('browser.reload')}
              aria-label={t('browser.reload')}
            >
              <RefreshCw className={cn('size-3.5', loadingTicket && 'animate-spin')} />
            </button>
          </div>

          <div className="flex h-7.5 min-w-0 flex-1 items-center gap-1.5 rounded-lg border border-border bg-background px-2 focus-within:border-foreground/30">
            <Globe className="hidden size-3.5 shrink-0 text-muted-foreground @[340px]:block" />
            <input
              type="text"
              value={inputUrl}
              onChange={(e) => setInputUrl(e.target.value)}
              placeholder={t('browser.urlPlaceholder')}
              aria-label={t('popover.urlAria')}
              className="min-w-0 flex-1 bg-transparent font-mono text-xs text-foreground placeholder:text-muted-foreground/65 outline-none"
            />
          </div>

          <button
            type="submit"
            className="h-7.5 shrink-0 rounded-lg bg-primary px-2.5 text-xs font-medium text-primary-foreground transition-opacity hover:opacity-90 cursor-pointer"
          >
            {t('browser.go')}
          </button>

          <button
            type="button"
            disabled={!iframeSrc}
            onClick={() => iframeSrc && window.open(iframeSrc, '_blank', 'noopener,noreferrer')}
            className="flex size-7.5 shrink-0 items-center justify-center rounded-lg border border-border bg-card text-muted-foreground transition-colors hover:bg-accent hover:text-foreground disabled:opacity-40 cursor-pointer"
            title={t('browser.openExternal')}
            aria-label={t('browser.openExternal')}
          >
            <ExternalLink className="size-3.5" />
          </button>
        </form>

        <div className="scrollbar-sleek flex items-center gap-1.5 overflow-x-auto pb-0.5">
          <span className="flex shrink-0 items-center gap-1 text-[10.5px] text-muted-foreground">
            <Radio className={cn('size-3', ports.length > 0 ? 'text-[var(--ok)]' : 'text-muted-foreground/70')} />
            <span className="hidden @[340px]:inline">
              {ports.length > 0 ? t('browser.listeningPorts') : t('browser.quickPorts')}
            </span>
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
                      'shrink-0 rounded-full border px-2 py-0.5 font-mono text-[10.5px] transition-colors cursor-pointer',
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
                      'shrink-0 rounded-full border px-2 py-0.5 font-mono text-[10.5px] transition-colors cursor-pointer',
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
            title={`Browser ${activeUrl}`}
            className="h-full w-full border-0 bg-white"
            sandbox="allow-scripts allow-forms allow-popups allow-downloads"
            onLoad={() => reportTelemetry('loaded')}
            onError={() => reportTelemetry('error')}
          />
        ) : (
          <div className="flex h-full flex-col items-center justify-center gap-2 p-6 text-center text-xs text-muted-foreground">
            {loadingTicket ? (
              <>
                <Loader2 className="size-5 animate-spin text-foreground" />
                <span>{t('browser.loadingTicket')}</span>
              </>
            ) : (
              <>
                <Globe className="size-8 opacity-30" />
                <span>{t('browser.emptyHint')}</span>
              </>
            )}
          </div>
        )}
      </div>
    </div>
  )
}
