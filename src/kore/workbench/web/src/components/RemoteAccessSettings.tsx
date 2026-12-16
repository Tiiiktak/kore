import { useEffect, useState } from 'react'
import {
  Check,
  Copy,
  Globe,
  Loader2,
  Play,
  QrCode,
  RefreshCw,
  Square,
  Terminal,
} from 'lucide-react'
import { toast } from 'sonner'
import {
  kRemoteConfig,
  kRemotePair,
  kRemoteStart,
  kRemoteStatus,
  kRemoteStop,
  type RemoteAccessConfig,
  type RemotePairResp,
  type RemoteStatusResp,
  type RemoteTunnelMode,
} from '@/lib/api'
import { copyText } from '@/lib/clipboard'
import { Button } from '@/components/ui/button'
import { Segmented } from '@/components/Segmented'
import { QrCodeSvg } from '@/components/QrCodeSvg'
import { cn } from '@/lib/utils'

const MODE_OPTIONS: Array<{ value: RemoteTunnelMode; label: string }> = [
  { value: 'custom_url', label: '自定义域名' },
  { value: 'ssh_reverse', label: 'SSH 反向隧道' },
  { value: 'cloudflared', label: 'Cloudflare' },
  { value: 'tailscale', label: 'Tailscale' },
]

export function RemoteAccessSettings() {
  const [status, setStatus] = useState<RemoteStatusResp | null>(null)
  const [form, setForm] = useState<RemoteAccessConfig | null>(null)
  const [loading, setLoading] = useState(true)
  const [busy, setBusy] = useState<'save' | 'start' | 'stop' | 'pair' | null>(null)
  const [pair, setPair] = useState<RemotePairResp | null>(null)
  const [copiedUrl, setCopiedUrl] = useState(false)
  const [showLogs, setShowLogs] = useState(false)

  const load = async () => {
    try {
      const st = await kRemoteStatus()
      setStatus(st)
      setForm((prev) => prev ?? st.config)
    } catch (err) {
      toast.error('获取远程状态失败', { description: (err as Error).message })
    } finally {
      setLoading(false)
    }
  }

  useEffect(() => {
    void load()
  }, [])

  const save = async () => {
    if (!form) return
    setBusy('save')
    try {
      const st = await kRemoteConfig(form)
      setStatus(st)
      setForm(st.config)
      toast.success('远程访问配置已保存')
    } catch (err) {
      toast.error('保存失败', { description: (err as Error).message })
    } finally {
      setBusy(null)
    }
  }

  const startTunnel = async () => {
    if (!form) return
    setBusy('start')
    try {
      const st = await kRemoteStart(form)
      setStatus(st)
      setForm(st.config)
      toast.success('隧道已启动')
      // Poll once after 2.5s to pick up dynamic trycloudflare URL or early SSH error
      setTimeout(() => {
        void kRemoteStatus()
          .then((s2) => setStatus(s2))
          .catch(() => {})
      }, 2500)
    } catch (err) {
      toast.error('启动隧道失败', { description: (err as Error).message })
    } finally {
      setBusy(null)
    }
  }

  const stopTunnel = async () => {
    setBusy('stop')
    try {
      const st = await kRemoteStop()
      setStatus(st)
      toast('已停止隧道')
    } catch (err) {
      toast.error('停止失败', { description: (err as Error).message })
    } finally {
      setBusy(null)
    }
  }

  const generatePair = async () => {
    setBusy('pair')
    try {
      const res = await kRemotePair(300)
      setPair(res)
    } catch (err) {
      toast.error('生成配对码失败', { description: (err as Error).message })
    } finally {
      setBusy(null)
    }
  }

  if (loading || !status || !form) {
    return (
      <div className="flex items-center gap-2 py-8 text-xs text-muted-foreground">
        <Loader2 className="size-4 animate-spin" />
        <span>正在检测宿主机网络与隧道工具…</span>
      </div>
    )
  }

  const isRunning = status.state === 'running' || status.state === 'starting'
  const stateColor =
    status.state === 'running' || status.state === 'configured'
      ? 'bg-[var(--ok)]'
      : status.state === 'starting'
        ? 'bg-[var(--warn)]'
        : status.state === 'error'
          ? 'bg-destructive'
          : 'bg-muted-foreground/45'
  const stateLabel =
    status.state === 'running'
      ? '隧道运行中'
      : status.state === 'configured'
        ? '已配置外部入口'
        : status.state === 'starting'
          ? '启动中…'
          : status.state === 'error'
            ? '连接异常'
            : '仅内网直连'

  return (
    <div className="flex flex-col gap-4">
      {/* Live Endpoint & Mobile QR Pairing Hero */}
      <div className="rounded-2xl border border-border/70 bg-muted/40 p-3.5">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <span className={cn('size-2 rounded-full', stateColor)} />
            <span className="text-[13px] font-medium text-foreground">{stateLabel}</span>
            {status.pid && (
              <span className="rounded-full bg-foreground/[0.06] px-2 py-0.5 font-mono text-[10px] text-muted-foreground">
                PID {status.pid}
              </span>
            )}
          </div>
          <div className="flex items-center gap-1.5">
            <Button
              type="button"
              size="sm"
              variant="ghost"
              onClick={() => void load()}
              className="h-7 gap-1 rounded-lg px-2 text-xs text-muted-foreground"
            >
              <RefreshCw className="size-3" />
              刷新
            </Button>
            <Button
              type="button"
              size="sm"
              disabled={busy === 'pair'}
              onClick={() => void generatePair()}
              className="h-7 gap-1.5 rounded-lg px-3 text-xs"
            >
              {busy === 'pair' ? (
                <Loader2 className="size-3 animate-spin" />
              ) : (
                <QrCode className="size-3.5" />
              )}
              生成手机扫码配对
            </Button>
          </div>
        </div>

        <div className="mt-2.5 flex flex-col gap-1 text-xs">
          <div className="flex items-center gap-2">
            <Globe className="size-3.5 shrink-0 text-muted-foreground" />
            <span className="shrink-0 text-muted-foreground">当前入口:</span>
            <span className="min-w-0 flex-1 truncate font-mono text-foreground">
              {status.effective_url}
            </span>
            <button
              type="button"
              aria-label="复制当前访问入口地址"
              onClick={() => {
                void copyText(status.effective_url).then((ok) => {
                  if (ok) {
                    setCopiedUrl(true)
                    setTimeout(() => setCopiedUrl(false), 1500)
                  }
                })
              }}
              className="inline-flex h-6 shrink-0 items-center gap-1 rounded-md px-2 text-[11px] text-muted-foreground transition-colors hover:bg-accent hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            >
              {copiedUrl ? <Check className="size-3 text-[var(--ok)]" /> : <Copy className="size-3" />}
              复制
            </button>
          </div>
          {status.effective_url !== status.lan_url && (
            <div className="pl-5.5 font-mono text-[11px] text-muted-foreground/80">
              内网直连: {status.lan_url}
            </div>
          )}
          {status.error && (
            <div className="mt-1 rounded-lg border border-destructive/30 bg-destructive/10 px-2.5 py-1.5 text-[11.5px] text-destructive">
              {status.error}
            </div>
          )}
        </div>

        {/* One-time Mobile QR Pairing Card */}
        {pair && (
          <div className="mt-3 flex flex-col items-center gap-3 rounded-xl border border-border/70 bg-background/80 p-3.5 sm:flex-row sm:items-start">
            <QrCodeSvg value={pair.pair_url} size={132} className="shrink-0 rounded-xl shadow-xs" />
            <div className="min-w-0 flex-1 text-center sm:text-left">
              <div className="text-[13px] font-medium text-foreground">
                手机扫码自动登录 Kore
              </div>
              <p className="mt-1 text-[11.5px] leading-relaxed text-muted-foreground">
                一次性配对链接，5 分钟内有效，扫码后自动注入令牌并失效，无需手工复制 Token。
              </p>
              <div className="mt-2 flex flex-wrap items-center justify-center gap-1.5 sm:justify-start">
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  onClick={() => {
                    void copyText(pair.pair_url).then((ok) => {
                      if (ok) toast.success('已复制配对链接')
                    })
                  }}
                  className="h-7 gap-1 rounded-lg text-[11px]"
                >
                  <Copy className="size-3" />
                  复制配对链接
                </Button>
                <Button
                  type="button"
                  size="sm"
                  variant="ghost"
                  onClick={() => setPair(null)}
                  className="h-7 rounded-lg text-[11px] text-muted-foreground"
                >
                  收起
                </Button>
              </div>
            </div>
          </div>
        )}
      </div>

      {/* Mode Selector */}
      <div className="flex flex-col gap-2">
        <div className="text-xs font-medium text-foreground">穿透方式</div>
        <Segmented
          ariaLabel="远程访问方式"
          value={form.mode}
          onChange={(v) => setForm((p) => (p ? { ...p, mode: v } : p))}
          options={MODE_OPTIONS}
        />
      </div>

      {/* Per-mode config form */}
      {form.mode === 'custom_url' && (
        <div className="flex flex-col gap-2 rounded-xl border border-border/60 p-3.5">
          <label htmlFor="remote-custom-url" className="text-xs font-medium text-foreground">
            外部可访问地址
          </label>
          <input
            id="remote-custom-url"
            aria-label="外部可访问地址"
            value={form.custom_url}
            onChange={(e) => setForm((p) => (p ? { ...p, custom_url: e.target.value } : p))}
            placeholder="https://kore.your-domain.com 或反向代理地址"
            className="h-8 w-full rounded-lg border border-border/70 bg-background px-2.5 font-mono text-xs text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
          />
          <p className="text-[11px] text-muted-foreground">
            填写你已配置好的反向代理 / frp / 内网穿透网关地址；所有扫码配对和离线通知直达链接都会自动使用此入口。
          </p>
          <div className="flex justify-end pt-1">
            <Button size="sm" disabled={busy === 'save'} onClick={() => void save()} className="h-7.5 text-xs">
              {busy === 'save' && <Loader2 className="size-3 animate-spin" />}
              保存入口地址
            </Button>
          </div>
        </div>
      )}

      {form.mode === 'ssh_reverse' && (
        <div className="flex flex-col gap-2.5 rounded-xl border border-border/60 p-3.5">
          <div className="flex items-center justify-between text-xs">
            <span className="font-medium text-foreground">SSH 反向端口转发（ssh -N -R）</span>
            <span
              className={cn(
                'rounded-full px-2 py-0.5 text-[10.5px]',
                status.tools.ssh
                  ? 'bg-[var(--ok)]/15 text-[var(--ok)]'
                  : 'bg-destructive/15 text-destructive',
              )}
            >
              {status.tools.ssh ? '宿主机 ssh 可用' : '未检测到 ssh'}
            </span>
          </div>
          <div className="grid grid-cols-1 gap-2 sm:grid-cols-3">
            <div className="sm:col-span-2">
              <label htmlFor="remote-ssh-target" className="mb-1 block text-[11px] text-muted-foreground">
                跳板机 / 公网 VPS（user@host）
              </label>
              <input
                id="remote-ssh-target"
                aria-label="跳板机或公网 VPS 地址"
                value={form.ssh_target}
                onChange={(e) => setForm((p) => (p ? { ...p, ssh_target: e.target.value } : p))}
                placeholder="ubuntu@your-vps.example.com"
                className="h-7.5 w-full rounded-lg border border-border/70 bg-background px-2.5 font-mono text-xs text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
              />
            </div>
            <div>
              <label htmlFor="remote-ssh-port" className="mb-1 block text-[11px] text-muted-foreground">
                SSH 端口
              </label>
              <input
                id="remote-ssh-port"
                aria-label="SSH 端口"
                type="number"
                value={form.ssh_port}
                onChange={(e) =>
                  setForm((p) => (p ? { ...p, ssh_port: Number(e.target.value) || 22 } : p))
                }
                className="h-7.5 w-full rounded-lg border border-border/70 bg-background px-2.5 font-mono text-xs text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
              />
            </div>
          </div>
          <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
            <div>
              <label htmlFor="remote-ssh-rport" className="mb-1 block text-[11px] text-muted-foreground">
                远端监听端口
              </label>
              <input
                id="remote-ssh-rport"
                aria-label="远端监听端口"
                type="number"
                value={form.ssh_remote_port}
                onChange={(e) =>
                  setForm((p) =>
                    p ? { ...p, ssh_remote_port: Number(e.target.value) || 18198 } : p,
                  )
                }
                className="h-7.5 w-full rounded-lg border border-border/70 bg-background px-2.5 font-mono text-xs text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
              />
            </div>
            <div>
              <label htmlFor="remote-ssh-key" className="mb-1 block text-[11px] text-muted-foreground">
                SSH 私钥路径（可选）
              </label>
              <input
                id="remote-ssh-key"
                aria-label="SSH 私钥路径"
                value={form.ssh_identity_file}
                onChange={(e) =>
                  setForm((p) => (p ? { ...p, ssh_identity_file: e.target.value } : p))
                }
                placeholder="~/.ssh/id_ed25519"
                className="h-7.5 w-full rounded-lg border border-border/70 bg-background px-2.5 font-mono text-xs text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
              />
            </div>
          </div>
          <div>
            <label htmlFor="remote-ssh-puburl" className="mb-1 block text-[11px] text-muted-foreground">
              公网访问 URL（可选，填了 HTTPS 域名优先展示）
            </label>
            <input
              id="remote-ssh-puburl"
              aria-label="公网访问 URL"
              value={form.ssh_public_url}
              onChange={(e) => setForm((p) => (p ? { ...p, ssh_public_url: e.target.value } : p))}
              placeholder="https://kore.your-vps.com"
              className="h-7.5 w-full rounded-lg border border-border/70 bg-background px-2.5 font-mono text-xs text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            />
          </div>
          <div className="flex flex-wrap items-center justify-between gap-2 pt-1">
            <label className="flex items-center gap-2 text-xs text-muted-foreground">
              <input
                type="checkbox"
                aria-label="Kore 服务启动时自动拉起隧道"
                checked={form.auto_start}
                onChange={(e) => setForm((p) => (p ? { ...p, auto_start: e.target.checked } : p))}
                className="rounded border-border accent-[var(--claude)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
              />
              <span>Kore 服务启动时自动拉起隧道</span>
            </label>
            <div className="flex items-center gap-1.5">
              <Button size="sm" variant="outline" disabled={busy !== null} onClick={() => void save()} className="h-7.5 text-xs">
                保存
              </Button>
              {isRunning ? (
                <Button size="sm" variant="destructive" disabled={busy !== null} onClick={() => void stopTunnel()} className="h-7.5 gap-1 text-xs">
                  <Square className="size-3 fill-current" />
                  停止隧道
                </Button>
              ) : (
                <Button size="sm" disabled={busy !== null || !status.tools.ssh} onClick={() => void startTunnel()} className="h-7.5 gap-1 text-xs">
                  {busy === 'start' ? <Loader2 className="size-3 animate-spin" /> : <Play className="size-3" />}
                  启动隧道
                </Button>
              )}
            </div>
          </div>
        </div>
      )}

      {form.mode === 'cloudflared' && (
        <div className="flex flex-col gap-2.5 rounded-xl border border-border/60 p-3.5">
          <div className="flex items-center justify-between text-xs">
            <span className="font-medium text-foreground">Cloudflare Quick Tunnel</span>
            <span
              className={cn(
                'rounded-full px-2 py-0.5 text-[10.5px]',
                status.tools.cloudflared
                  ? 'bg-[var(--ok)]/15 text-[var(--ok)]'
                  : 'bg-muted text-muted-foreground',
              )}
            >
              {status.tools.cloudflared ? 'cloudflared 已安装' : '未安装 cloudflared'}
            </span>
          </div>
          <p className="text-[11.5px] leading-relaxed text-muted-foreground">
            一键生成公网 HTTPS 地址（<code className="font-mono">*.trycloudflare.com</code>），无需公网 VPS。若本机未安装，可切换「SSH 反向隧道」或「自定义域名」。
          </p>
          <div className="flex justify-end gap-1.5">
            {isRunning ? (
              <Button size="sm" variant="destructive" disabled={busy !== null} onClick={() => void stopTunnel()} className="h-7.5 gap-1 text-xs">
                <Square className="size-3 fill-current" />
                停止隧道
              </Button>
            ) : (
              <Button
                size="sm"
                disabled={busy !== null || !status.tools.cloudflared}
                onClick={() => void startTunnel()}
                className="h-7.5 gap-1 text-xs"
              >
                {busy === 'start' ? <Loader2 className="size-3 animate-spin" /> : <Play className="size-3" />}
                启动 Quick Tunnel
              </Button>
            )}
          </div>
        </div>
      )}

      {form.mode === 'tailscale' && (
        <div className="flex flex-col gap-2 rounded-xl border border-border/60 p-3.5">
          <div className="flex items-center justify-between text-xs">
            <span className="font-medium text-foreground">Tailscale 组网直连</span>
            <span
              className={cn(
                'rounded-full px-2 py-0.5 text-[10.5px]',
                status.tools.tailscale
                  ? 'bg-[var(--ok)]/15 text-[var(--ok)]'
                  : 'bg-muted text-muted-foreground',
              )}
            >
              {status.tools.tailscale ? 'tailscale 已安装' : '未安装 tailscale'}
            </span>
          </div>
          <p className="text-[11.5px] leading-relaxed text-muted-foreground">
            手机与宿主机登录同一 Tailscale 账号后，自动识别 MagicDNS / 100.x IP 并生成扫码配对链接。
          </p>
          <div className="flex justify-end">
            <Button size="sm" variant="outline" disabled={busy !== null} onClick={() => void save()} className="h-7.5 text-xs">
              启用 Tailscale 模式
            </Button>
          </div>
        </div>
      )}

      {/* Tunnel runtime logs */}
      {status.logs.length > 0 && (
        <div>
          <button
            type="button"
            aria-expanded={showLogs}
            aria-label={showLogs ? '收起隧道日志' : `查看隧道日志 (${status.logs.length} 行)`}
            onClick={() => setShowLogs((v) => !v)}
            className="inline-flex items-center gap-1.5 rounded-md text-xs text-muted-foreground hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
          >
            <Terminal className="size-3.5" />
            <span>{showLogs ? '收起隧道日志' : `查看隧道日志 (${status.logs.length} 行)`}</span>
          </button>
          {showLogs && (
            <pre className="scrollbar-sleek mt-1.5 max-h-36 overflow-auto rounded-xl border border-border/70 bg-muted p-2.5 font-mono text-[10.5px] leading-relaxed text-foreground">
              {status.logs.join('\n')}
            </pre>
          )}
        </div>
      )}
    </div>
  )
}
