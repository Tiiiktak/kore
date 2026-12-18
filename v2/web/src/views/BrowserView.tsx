import { useCallback, useEffect, useState, type FormEvent } from 'react'
import { ExternalLink, Globe, Loader2, Radio, RefreshCw } from 'lucide-react'
import { toast } from 'sonner'
import { apiGet, apiUrl } from '@/core/api'
import type { PortInfo } from '@/core/types'
import { errMsg, strToBase64UrlNoPad } from '@/views/viewUtils'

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
    } catch { /* ignore transient port scan errors */ }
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
    <div className="h-full w-full flex flex-col bg-[var(--bg-canvas)] text-[var(--text)] overflow-hidden">
      <div className="px-2.5 py-2 border-b border-[var(--border)] bg-[var(--bg-elevated)] space-y-2 shrink-0">
        <form onSubmit={handleSubmit} className="flex items-center gap-1.5">
          <Globe className="w-4 h-4 text-[var(--brand)] shrink-0 ml-1" />
          <input
            type="text"
            value={inputUrl}
            onChange={(e) => setInputUrl(e.target.value)}
            placeholder="输入本地服务地址，例如 http://127.0.0.1:8080 或 :3000"
            className="flex-1 h-8 rounded-lg border border-[var(--border)] bg-[var(--bg-canvas)] px-2.5 text-xs font-mono outline-none focus:border-[var(--brand)]"
          />
          <button type="submit" className="h-8 px-3 rounded-lg bg-[var(--brand)] hover:brightness-110 text-white text-xs font-medium cursor-pointer">
            前往
          </button>
          <button
            type="button"
            onClick={() => { void refreshPorts(); setFrameKey((k) => k + 1) }}
            className="h-8 w-8 rounded-lg border border-[var(--border)] hover:bg-[var(--bg-hover)] flex items-center justify-center text-[var(--text-muted)] hover:text-[var(--text)] cursor-pointer"
            title="刷新"
          >
            <RefreshCw className={`w-3.5 h-3.5 ${loadingTicket ? 'animate-spin' : ''}`} />
          </button>
          <button
            type="button"
            disabled={!iframeSrc}
            onClick={() => iframeSrc && window.open(iframeSrc, '_blank', 'noopener,noreferrer')}
            className="h-8 w-8 rounded-lg border border-[var(--border)] hover:bg-[var(--bg-hover)] disabled:opacity-40 flex items-center justify-center text-[var(--text-muted)] hover:text-[var(--text)] cursor-pointer"
            title="新标签页打开"
          >
            <ExternalLink className="w-3.5 h-3.5" />
          </button>
        </form>

        {ports.length > 0 && (
          <div className="flex items-center gap-1.5 overflow-x-auto pb-0.5">
            <span className="text-[10px] text-[var(--text-muted)] flex items-center gap-1 shrink-0">
              <Radio className="w-3 h-3 text-[var(--ok)]" /> 监听端口
            </span>
            {ports.slice(0, 14).map((p) => {
              const target = `http://127.0.0.1:${p.port}/`
              const selected = activeUrl === target
              return (
                <button
                  key={`${p.bind}:${p.port}`}
                  type="button"
                  onClick={() => navigateTo(target)}
                  className={`px-2 py-0.5 rounded-full text-[11px] font-mono border shrink-0 transition cursor-pointer ${
                    selected
                      ? 'border-[var(--brand)] bg-[var(--brand)]/15 text-[var(--brand)]'
                      : 'border-[var(--border)] bg-[var(--bg-canvas)] text-[var(--text-muted)] hover:text-[var(--text)]'
                  }`}
                >
                  :{p.port}{p.process ? ` ${p.process}` : ''}
                </button>
              )
            })}
          </div>
        )}
      </div>

      <div className="flex-1 min-h-0 relative bg-[var(--bg-canvas)]">
        {iframeSrc ? (
          <iframe
            key={frameKey}
            src={iframeSrc}
            title={`WView ${activeUrl}`}
            className="w-full h-full border-0 bg-white"
            sandbox="allow-scripts allow-same-origin allow-forms allow-popups allow-downloads"
          />
        ) : (
          <div className="h-full flex flex-col items-center justify-center gap-2 text-xs text-[var(--text-muted)] p-6">
            {loadingTicket ? (
              <><Loader2 className="w-5 h-5 animate-spin text-[var(--brand)]" /><span>正在申请代理票据…</span></>
            ) : (
              <><Globe className="w-8 h-8 opacity-30" /><span>选择上方监听端口或输入本地 URL 以内嵌预览</span></>
            )}
          </div>
        )}
      </div>
    </div>
  )
}
