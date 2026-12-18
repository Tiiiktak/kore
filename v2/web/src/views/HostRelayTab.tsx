import { useCallback, useEffect, useState, type FormEvent } from 'react'
import { Copy, Link2, Loader2, Play, Square, Wifi, WifiOff } from 'lucide-react'
import { toast } from 'sonner'
import { apiGet, apiPost } from '@/core/api'
import { cn } from '@/core/utils'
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
    } catch (e) {
      toast.error(errMsg(e))
    }
  }, [])

  useEffect(() => {
    void load()
  }, [load])

  async function saveConfig(e: FormEvent) {
    e.preventDefault()
    setBusy('save')
    try {
      const res = await apiPost<RemoteStatus & { ok: boolean; error?: string }>(
        '/api/v2/remote/config',
        {
          relay_url: relayUrl.trim(),
          relay_token: relayToken.trim() || undefined,
        },
      )
      if (!res.ok) throw new Error(res.error || '保存配置失败')
      setStatus(res)
      toast.success('Relay 配置已保存')
    } catch (e) {
      toast.error(errMsg(e))
    } finally {
      setBusy(null)
    }
  }

  async function toggleRelay(start: boolean) {
    setBusy(start ? 'start' : 'stop')
    try {
      const res = await apiPost<RemoteStatus & { ok: boolean; error?: string }>(
        start ? '/api/v2/remote/start' : '/api/v2/remote/stop',
        start
          ? {
              relay_url: relayUrl.trim() || undefined,
              relay_token: relayToken.trim() || undefined,
            }
          : {},
      )
      if (!res.ok) throw new Error(res.error || (start ? '启动 Relay 失败' : '停止 Relay 失败'))
      setStatus(res)
      toast.success(start ? 'Relay 已启动' : 'Relay 已停止')
    } catch (e) {
      toast.error(errMsg(e))
    } finally {
      setBusy(null)
    }
  }

  async function generatePair() {
    setBusy('pair')
    try {
      const res = await apiPost<PairResult & { ok: boolean; error?: string }>(
        '/api/v2/remote/pair',
        { ttl_s: 900 },
      )
      if (!res.ok) throw new Error(res.error || '生成配对链接失败')
      setPair(res)
      toast.success('已生成 15 分钟一次性配对链接')
    } catch (e) {
      toast.error(errMsg(e))
    } finally {
      setBusy(null)
    }
  }

  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center justify-between gap-2 rounded-[14px] border border-border/70 bg-muted/35 p-3.5">
        <div className="flex min-w-0 items-center gap-2.5">
          {status?.connected ? (
            <Wifi className="size-4 shrink-0 text-[var(--ok)]" />
          ) : (
            <WifiOff className="size-4 shrink-0 text-muted-foreground" />
          )}
          <div className="min-w-0">
            <div className="flex items-center gap-2 text-xs font-semibold text-foreground">
              <span>Outbound Relay</span>
              <span
                className={cn(
                  'rounded-full px-2 py-0.5 text-[10px] font-medium',
                  status?.connected
                    ? 'bg-[var(--ok-bg)] text-[var(--ok)]'
                    : status?.running
                      ? 'bg-[var(--warn-bg)] text-[var(--warn)]'
                      : 'bg-muted text-muted-foreground',
                )}
              >
                {status?.connected ? '已连接' : status?.running ? '重连中' : '未运行'}
              </span>
            </div>
            <div className="mt-0.5 truncate font-mono text-[11px] text-muted-foreground">
              {status?.effective_url || status?.lan_url || '—'}
            </div>
          </div>
        </div>
        <div className="flex items-center gap-1.5">
          <button
            type="button"
            disabled={busy !== null}
            onClick={() => void toggleRelay(true)}
            className="inline-flex h-8 items-center gap-1 rounded-full bg-primary px-3 text-xs font-medium text-primary-foreground transition-opacity hover:opacity-90 disabled:opacity-45 cursor-pointer"
          >
            {busy === 'start' ? (
              <Loader2 className="size-3.5 animate-spin" />
            ) : (
              <Play className="size-3.5" />
            )}
            <span>启动</span>
          </button>
          <button
            type="button"
            disabled={busy !== null || !status?.running}
            onClick={() => void toggleRelay(false)}
            className="inline-flex h-8 items-center gap-1 rounded-full border border-border bg-card px-3 text-xs font-medium text-foreground transition-colors hover:bg-accent disabled:opacity-40 cursor-pointer"
          >
            <Square className="size-3" />
            <span>停止</span>
          </button>
        </div>
      </div>

      <form
        onSubmit={saveConfig}
        className="flex flex-col gap-2.5 rounded-[14px] border border-border/70 bg-muted/35 p-3.5"
      >
        <div className="text-xs font-semibold text-foreground">Relay 服务器配置</div>
        <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
          <input
            type="text"
            value={relayUrl}
            onChange={(e) => setRelayUrl(e.target.value)}
            placeholder="wss://relay.example.com"
            className="h-8 rounded-lg border border-border bg-background px-2.5 font-mono text-xs text-foreground placeholder:text-muted-foreground/70 outline-none focus:border-foreground/30"
          />
          <input
            type="password"
            value={relayToken}
            onChange={(e) => setRelayToken(e.target.value)}
            placeholder="Relay Token（留空保持不变）"
            className="h-8 rounded-lg border border-border bg-background px-2.5 font-mono text-xs text-foreground placeholder:text-muted-foreground/70 outline-none focus:border-foreground/30"
          />
        </div>
        <div>
          <button
            type="submit"
            disabled={busy !== null}
            className="h-8 rounded-full border border-border bg-card px-3.5 text-xs font-medium text-foreground transition-colors hover:bg-accent disabled:opacity-45 cursor-pointer"
          >
            保存配置
          </button>
        </div>
      </form>

      <div className="flex flex-col gap-2.5 rounded-[14px] border border-border/70 bg-muted/35 p-3.5">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="min-w-0">
            <div className="flex items-center gap-1.5 text-xs font-semibold text-foreground">
              <Link2 className="size-3.5 shrink-0 text-[var(--claude)]" />
              <span>一次性设备配对链接</span>
            </div>
            <div className="mt-0.5 text-[11px] text-muted-foreground">
              打开后自动兑换 Token 并登录（单次有效，15 分钟过期）
            </div>
          </div>
          <button
            type="button"
            disabled={busy !== null}
            onClick={() => void generatePair()}
            className="h-8 shrink-0 rounded-full bg-primary px-3.5 text-xs font-medium text-primary-foreground transition-opacity hover:opacity-90 disabled:opacity-45 cursor-pointer"
          >
            {busy === 'pair' ? '生成中…' : '生成配对链接'}
          </button>
        </div>
        {pair && (
          <div className="flex flex-col gap-1.5 rounded-xl border border-border bg-card p-3">
            <div className="flex items-center gap-2">
              <code className="flex-1 break-all font-mono text-[11px] text-foreground">
                {pair.pair_url}
              </code>
              <button
                type="button"
                onClick={() => void copyText(pair.pair_url, '配对链接已复制')}
                className="inline-flex h-7 shrink-0 items-center gap-1 rounded-full bg-primary px-2.5 text-xs font-medium text-primary-foreground hover:opacity-90 cursor-pointer"
              >
                <Copy className="size-3" />
                <span>复制</span>
              </button>
            </div>
            <div className="text-[10.5px] text-muted-foreground">
              配对码 <span className="font-mono font-medium text-foreground">{pair.code}</span> ·{' '}
              {formatExpiry(pair.expires_at)}
            </div>
          </div>
        )}
      </div>
    </div>
  )
}
