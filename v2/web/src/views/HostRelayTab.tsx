import { useCallback, useEffect, useState, type FormEvent } from 'react'
import { Copy, Link2, Loader2, Play, Square, Wifi, WifiOff } from 'lucide-react'
import { toast } from 'sonner'
import { apiGet, apiPost } from '@/core/api'
import { copyText, errMsg, formatExpiry } from '@/views/viewUtils'

interface RemoteStatus {
  running: boolean
  connected: boolean
  relay_url: string
  host_id: string
  label: string
  lan_url?: string
  effective_url?: string
}

interface PairResult {
  code: string
  pair_url: string
  expires_at: number
}

export function HostRelayTab() {
  const [status, setStatus] = useState<RemoteStatus | null>(null)
  const [relayUrl, setRelayUrl] = useState('')
  const [relayToken, setRelayToken] = useState('')
  const [pair, setPair] = useState<PairResult | null>(null)
  const [busy, setBusy] = useState<string | null>(null)

  const load = useCallback(async () => {
    try {
      const res = await apiGet<RemoteStatus & { ok: boolean }>('/api/v2/remote/status')
      if (res.ok) {
        setStatus(res)
        setRelayUrl((prev) => prev || res.relay_url || '')
      }
    } catch (e) { toast.error(errMsg(e)) }
  }, [])

  useEffect(() => { void load() }, [load])

  async function saveConfig(e: FormEvent) {
    e.preventDefault()
    setBusy('save')
    try {
      const res = await apiPost<RemoteStatus & { ok: boolean; error?: string }>('/api/v2/remote/config', {
        relay_url: relayUrl.trim(),
        relay_token: relayToken.trim() || undefined,
      })
      if (!res.ok) throw new Error(res.error || '保存配置失败')
      setStatus(res)
      toast.success('Relay 配置已保存')
    } catch (e) { toast.error(errMsg(e)) } finally { setBusy(null) }
  }

  async function toggleRelay(start: boolean) {
    setBusy(start ? 'start' : 'stop')
    try {
      const res = await apiPost<RemoteStatus & { ok: boolean; error?: string }>(
        start ? '/api/v2/remote/start' : '/api/v2/remote/stop',
        start ? { relay_url: relayUrl.trim() || undefined, relay_token: relayToken.trim() || undefined } : {},
      )
      if (!res.ok) throw new Error(res.error || (start ? '启动 Relay 失败' : '停止 Relay 失败'))
      setStatus(res)
      toast.success(start ? 'Relay 已启动' : 'Relay 已停止')
    } catch (e) { toast.error(errMsg(e)) } finally { setBusy(null) }
  }

  async function generatePair() {
    setBusy('pair')
    try {
      const res = await apiPost<PairResult & { ok: boolean; error?: string }>('/api/v2/remote/pair', { ttl_s: 900 })
      if (!res.ok) throw new Error(res.error || '生成配对链接失败')
      setPair(res)
      toast.success('已生成 15 分钟一次性配对链接')
    } catch (e) { toast.error(errMsg(e)) } finally { setBusy(null) }
  }

  return (
    <div className="space-y-4">
      <div className="rounded-xl border border-[var(--border)] bg-[var(--bg-canvas)] p-3.5 flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2.5 min-w-0">
          {status?.connected ? <Wifi className="w-4 h-4 text-[var(--ok)] shrink-0" /> : <WifiOff className="w-4 h-4 text-[var(--text-muted)] shrink-0" />}
          <div className="min-w-0">
            <div className="text-xs font-medium flex items-center gap-2">
              <span>Outbound Relay</span>
              <span
                className={`text-[10px] px-1.5 py-0.5 rounded-full ${
                  status?.connected
                    ? 'bg-[var(--ok)]/15 text-[var(--ok)]'
                    : status?.running
                      ? 'bg-[var(--warn)]/15 text-[var(--warn)]'
                      : 'bg-[var(--bg-hover)] text-[var(--text-muted)]'
                }`}
              >
                {status?.connected ? '已连接' : status?.running ? '重连中' : '未运行'}
              </span>
            </div>
            <div className="text-[11px] text-[var(--text-muted)] font-mono truncate mt-0.5">
              {status?.effective_url || status?.lan_url || '—'}
            </div>
          </div>
        </div>
        <div className="flex items-center gap-1.5">
          <button type="button" disabled={busy !== null} onClick={() => void toggleRelay(true)} className="h-8 px-2.5 rounded-lg bg-[var(--brand)] text-white text-xs font-medium flex items-center gap-1 disabled:opacity-50 cursor-pointer">
            {busy === 'start' ? <Loader2 className="w-3.5 h-3.5 animate-spin" /> : <Play className="w-3.5 h-3.5" />} 启动
          </button>
          <button type="button" disabled={busy !== null || !status?.running} onClick={() => void toggleRelay(false)} className="h-8 px-2.5 rounded-lg border border-[var(--border)] hover:bg-[var(--bg-hover)] text-xs flex items-center gap-1 disabled:opacity-40 cursor-pointer">
            <Square className="w-3 h-3" /> 停止
          </button>
        </div>
      </div>

      <form onSubmit={saveConfig} className="rounded-xl border border-[var(--border)] bg-[var(--bg-canvas)] p-3.5 space-y-2.5">
        <div className="text-xs font-medium">Relay 服务器配置</div>
        <div className="grid grid-cols-1 sm:grid-cols-2 gap-2">
          <input type="text" value={relayUrl} onChange={(e) => setRelayUrl(e.target.value)} placeholder="wss://relay.example.com" className="h-8 rounded-lg border border-[var(--border)] bg-[var(--bg-elevated)] px-2.5 text-xs font-mono outline-none focus:border-[var(--brand)]" />
          <input type="password" value={relayToken} onChange={(e) => setRelayToken(e.target.value)} placeholder="Relay Token（留空保持不变）" className="h-8 rounded-lg border border-[var(--border)] bg-[var(--bg-elevated)] px-2.5 text-xs font-mono outline-none focus:border-[var(--brand)]" />
        </div>
        <button type="submit" disabled={busy !== null} className="h-8 px-3 rounded-lg border border-[var(--border)] hover:bg-[var(--bg-hover)] text-xs font-medium cursor-pointer">
          保存配置
        </button>
      </form>

      <div className="rounded-xl border border-[var(--border)] bg-[var(--bg-canvas)] p-3.5 space-y-2.5">
        <div className="flex items-center justify-between gap-2">
          <div>
            <div className="text-xs font-medium flex items-center gap-1.5">
              <Link2 className="w-3.5 h-3.5 text-[var(--brand)]" /> 一次性设备配对链接
            </div>
            <div className="text-[11px] text-[var(--text-muted)]">打开后自动兑换 Token 并登录（单次有效，15 分钟过期）</div>
          </div>
          <button type="button" disabled={busy !== null} onClick={() => void generatePair()} className="h-8 px-3 rounded-lg bg-[var(--brand)] text-white text-xs font-medium shrink-0 cursor-pointer">
            {busy === 'pair' ? '生成中…' : '生成配对链接'}
          </button>
        </div>
        {pair && (
          <div className="rounded-lg border border-[var(--brand)]/40 bg-[var(--brand)]/5 p-2.5 space-y-1.5">
            <div className="flex items-center gap-2">
              <code className="flex-1 text-[11px] font-mono break-all">{pair.pair_url}</code>
              <button type="button" onClick={() => void copyText(pair.pair_url, '配对链接已复制')} className="h-7 px-2 rounded-md bg-[var(--brand)] text-white text-xs flex items-center gap-1 shrink-0 cursor-pointer">
                <Copy className="w-3 h-3" /> 复制
              </button>
            </div>
            <div className="text-[10px] text-[var(--text-muted)]">
              配对码 <span className="font-mono">{pair.code}</span> · {formatExpiry(pair.expires_at)}
            </div>
          </div>
        )}
      </div>
    </div>
  )
}
