import { useCallback, useEffect, useState, type FormEvent } from 'react'
import {
  Copy,
  Link2,
  Loader2,
  Play,
  QrCode,
  RefreshCw,
  ShieldCheck,
  Smartphone,
  Square,
  Trash2,
  Wifi,
  WifiOff,
} from 'lucide-react'
import { toast } from 'sonner'
import { apiGet, apiPost } from '@/core/api'
import { cn } from '@/core/utils'
import { copyText, errMsg, formatRelTime } from '@/views/viewUtils'

interface RemoteStatus {
  running: boolean
  connected: boolean
  relay_url: string
  host_id: string
  label: string
  lan_url?: string
  effective_url?: string
}

interface PairSessionResponse {
  ok: boolean
  session_id: string
  code: string
  verify_code: string
  uri: string
  qr_text: string
  expires_at: number
  ttl_s: number
  addrs: string[]
  tls_fingerprint?: string
  error?: string
}

interface PairedDeviceInfo {
  token_id: string
  device_name: string
  client_kind: string
  scope: string[]
  created_at: number
  last_used_at: number
}

const TTL_OPTIONS = [
  { label: '5 分钟', value: 300 },
  { label: '15 分钟', value: 900 },
  { label: '30 分钟', value: 1800 },
] as const

function formatCountdown(expiresAtSec: number, nowMs: number): { text: string; expired: boolean } {
  const remain = Math.floor(expiresAtSec - nowMs / 1000)
  if (remain <= 0) return { text: '已过期，请重新生成', expired: true }
  const mins = Math.floor(remain / 60)
  const secs = remain % 60
  return {
    text: `剩余 ${String(mins).padStart(2, '0')}:${String(secs).padStart(2, '0')}`,
    expired: false,
  }
}

export function HostRelayTab() {
  const [status, setStatus] = useState<RemoteStatus | null>(null)
  const [relayUrl, setRelayUrl] = useState('')
  const [relayToken, setRelayToken] = useState('')
  const [pairTtl, setPairTtl] = useState<number>(300)
  const [pair, setPair] = useState<PairSessionResponse | null>(null)
  const [nowMs, setNowMs] = useState(() => Date.now())
  const [devices, setDevices] = useState<PairedDeviceInfo[]>([])
  const [loadingDevices, setLoadingDevices] = useState(false)
  const [revokingId, setRevokingId] = useState<string | null>(null)
  const [busy, setBusy] = useState<string | null>(null)

  const loadStatus = useCallback(async () => {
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

  const loadDevices = useCallback(async () => {
    setLoadingDevices(true)
    try {
      const res = await apiGet<{ ok: boolean; devices?: PairedDeviceInfo[] }>('/api/v2/pair/devices')
      if (res.ok) setDevices(res.devices ?? [])
    } catch (e) {
      toast.error(errMsg(e))
    } finally {
      setLoadingDevices(false)
    }
  }, [])

  useEffect(() => {
    void loadStatus()
    void loadDevices()
  }, [loadStatus, loadDevices])

  useEffect(() => {
    if (!pair) return
    setNowMs(Date.now())
    const timer = window.setInterval(() => setNowMs(Date.now()), 1000)
    return () => window.clearInterval(timer)
  }, [pair])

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
      setRelayToken('')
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
      const res = await apiPost<PairSessionResponse>('/api/v2/pair', {
        ttl_s: pairTtl,
      })
      if (!res.ok) throw new Error(res.error || '生成配对会话失败')
      setPair(res)
      setNowMs(Date.now())
      toast.success(`已生成一次性配对码（${Math.round(res.ttl_s / 60)} 分钟有效）`)
    } catch (e) {
      toast.error(errMsg(e))
    } finally {
      setBusy(null)
    }
  }

  async function revokeDevice(dev: PairedDeviceInfo) {
    setRevokingId(dev.token_id)
    try {
      const res = await apiPost<{ ok: boolean; error?: string }>('/api/v2/pair/revoke', {
        token_id: dev.token_id,
      })
      if (!res.ok) throw new Error(res.error || '吊销设备失败')
      setDevices((prev) => prev.filter((d) => d.token_id !== dev.token_id))
      toast.success(`已吊销设备「${dev.device_name}」`)
    } catch (e) {
      toast.error(errMsg(e))
    } finally {
      setRevokingId(null)
    }
  }

  const countdown = pair ? formatCountdown(pair.expires_at, nowMs) : null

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
            <div className="flex flex-wrap items-center gap-2 text-xs font-semibold text-foreground">
              <span>Outbound Relay</span>
              {status?.label && (
                <span className="rounded-full bg-foreground/[0.06] px-2 py-0.5 text-[10.5px] font-medium text-foreground">
                  {status.label}
                </span>
              )}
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
              {status?.host_id ? ` · host_id: ${status.host_id}` : ''}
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
            <span>{status?.running ? '重连' : '启动'}</span>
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

      {/* v2.1 Single-use Device Pairing (`POST /api/v2/pair`) */}
      <div className="flex flex-col gap-3 rounded-[14px] border border-border/70 bg-muted/35 p-3.5">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="min-w-0">
            <div className="flex items-center gap-1.5 text-xs font-semibold text-foreground">
              <QrCode className="size-3.5 shrink-0 text-[var(--claude)]" />
              <span>配对新设备 (kore://pair)</span>
            </div>
            <div className="mt-0.5 text-[11px] text-muted-foreground">
              生成单次有效的配对二维码与 URI，客户端通过 <code className="font-mono">/api/v2/pair/claim</code> 兑换独立设备令牌
            </div>
          </div>
          <div className="flex items-center gap-1.5">
            <select
              value={pairTtl}
              onChange={(e) => setPairTtl(Number(e.target.value))}
              aria-label="配对码有效期"
              className="h-8 rounded-full border border-border bg-card px-2.5 text-xs text-foreground outline-none"
            >
              {TTL_OPTIONS.map((opt) => (
                <option key={opt.value} value={opt.value}>
                  {opt.label}
                </option>
              ))}
            </select>
            <button
              type="button"
              disabled={busy !== null}
              onClick={() => void generatePair()}
              className="inline-flex h-8 shrink-0 items-center gap-1.5 rounded-full bg-primary px-3.5 text-xs font-medium text-primary-foreground transition-opacity hover:opacity-90 disabled:opacity-45 cursor-pointer"
            >
              {busy === 'pair' ? <Loader2 className="size-3.5 animate-spin" /> : <Link2 className="size-3.5" />}
              <span>{busy === 'pair' ? '生成中…' : pair ? '重新生成' : '生成配对码'}</span>
            </button>
          </div>
        </div>

        {pair && (
          <div className="flex flex-col gap-3 rounded-xl border border-border bg-card p-3.5">
            <div className="flex flex-col gap-3 sm:flex-row sm:items-start">
              {pair.qr_text && (
                <div className="flex shrink-0 flex-col items-center justify-center self-center rounded-xl border border-border bg-white p-2.5 text-black sm:self-start">
                  <pre
                    aria-label="设备配对二维码"
                    className="select-none font-mono text-[6px] leading-[6px] tracking-normal whitespace-pre"
                  >
                    {pair.qr_text}
                  </pre>
                </div>
              )}

              <div className="flex min-w-0 flex-1 flex-col gap-2">
                <div className="flex flex-wrap items-center gap-2">
                  <span className="inline-flex items-center gap-1 rounded-full bg-[var(--ok-bg)] px-2 py-0.5 font-mono text-[11px] font-semibold text-[var(--ok)]">
                    <ShieldCheck className="size-3" />
                    <span>核验码 {pair.verify_code}</span>
                  </span>
                  {countdown && (
                    <span
                      className={cn(
                        'rounded-full px-2 py-0.5 font-mono text-[10.5px] font-medium tabular-nums',
                        countdown.expired
                          ? 'bg-[var(--bad-bg)] text-[var(--bad)]'
                          : 'bg-foreground/[0.06] text-muted-foreground',
                      )}
                    >
                      {countdown.text}
                    </span>
                  )}
                </div>

                <div className="flex items-start gap-2 rounded-lg border border-border/80 bg-background/70 p-2">
                  <code className="min-w-0 flex-1 break-all font-mono text-[11px] text-foreground">
                    {pair.uri}
                  </code>
                  <button
                    type="button"
                    onClick={() => void copyText(pair.uri, 'kore://pair URI 已复制')}
                    className="inline-flex h-7 shrink-0 items-center gap-1 rounded-full bg-primary px-2.5 text-xs font-medium text-primary-foreground hover:opacity-90 cursor-pointer"
                  >
                    <Copy className="size-3" />
                    <span>复制</span>
                  </button>
                </div>

                <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-[10.5px] text-muted-foreground">
                  <span>
                    配对码 <span className="font-mono font-medium text-foreground">{pair.code}</span>
                  </span>
                  {pair.tls_fingerprint && (
                    <span className="truncate font-mono">
                      TLS Pin: {pair.tls_fingerprint.slice(0, 22)}…
                    </span>
                  )}
                </div>
              </div>
            </div>
          </div>
        )}
      </div>

      {/* Paired Devices Management (`GET /api/v2/pair/devices` + `POST /api/v2/pair/revoke`) */}
      <div className="flex flex-col gap-2.5 rounded-[14px] border border-border/70 bg-muted/35 p-3.5">
        <div className="flex items-center justify-between gap-2">
          <div className="flex items-center gap-1.5 text-xs font-semibold text-foreground">
            <Smartphone className="size-3.5 text-muted-foreground" />
            <span>已配对设备 ({devices.length})</span>
          </div>
          <button
            type="button"
            disabled={loadingDevices}
            onClick={() => void loadDevices()}
            className="inline-flex items-center gap-1 text-[11px] text-muted-foreground transition-colors hover:text-foreground disabled:opacity-50 cursor-pointer"
          >
            <RefreshCw className={cn('size-3', loadingDevices && 'animate-spin')} />
            <span>刷新</span>
          </button>
        </div>

        {devices.length === 0 ? (
          <div className="rounded-xl border border-dashed border-border/75 py-5 text-center text-xs text-muted-foreground">
            {loadingDevices ? '正在加载已配对设备…' : '暂无已配对客户端设备'}
          </div>
        ) : (
          <div className="flex flex-col gap-1.5">
            {devices.map((dev) => (
              <div
                key={dev.token_id}
                className="flex items-center gap-3 rounded-xl border border-border/70 bg-card/85 px-3 py-2 text-xs"
              >
                <div className="min-w-0 flex-1">
                  <div className="flex flex-wrap items-center gap-1.5">
                    <span className="truncate font-medium text-foreground">{dev.device_name}</span>
                    <span className="rounded-full bg-foreground/[0.07] px-1.5 py-0.2 font-mono text-[10px] text-muted-foreground uppercase">
                      {dev.client_kind || 'client'}
                    </span>
                    {dev.scope.map((sc) => (
                      <span
                        key={sc}
                        className="rounded-full bg-[var(--info-bg)] px-1.5 py-0.2 font-mono text-[9.5px] text-[var(--info)]"
                      >
                        {sc}
                      </span>
                    ))}
                  </div>
                  <div className="mt-0.5 truncate font-mono text-[10.5px] text-muted-foreground">
                    {dev.token_id} · 创建于 {formatRelTime(dev.created_at)} · 最近使用{' '}
                    {formatRelTime(dev.last_used_at)}
                  </div>
                </div>
                <button
                  type="button"
                  disabled={revokingId === dev.token_id}
                  onClick={() => void revokeDevice(dev)}
                  title="吊销该设备访问权限"
                  aria-label={`吊销设备 ${dev.device_name}`}
                  className="inline-flex h-7 shrink-0 items-center gap-1 rounded-full border border-border bg-background px-2.5 text-[11px] font-medium text-muted-foreground transition-colors hover:border-[var(--bad)]/40 hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] disabled:opacity-45 cursor-pointer"
                >
                  {revokingId === dev.token_id ? (
                    <Loader2 className="size-3 animate-spin" />
                  ) : (
                    <Trash2 className="size-3" />
                  )}
                  <span>吊销</span>
                </button>
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  )
}
