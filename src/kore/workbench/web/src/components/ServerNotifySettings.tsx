import { useEffect, useState } from 'react'
import {
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Loader2,
  Plus,
  Send,
  Trash2,
  XCircle,
} from 'lucide-react'
import { toast } from 'sonner'
import {
  kConfigGet,
  kConfigSet,
  kNotifyHistory,
  kNotifyTest,
  type NotificationChannel,
  type NotificationChannelKind,
  type NotificationConfig,
  type NotificationReceipt,
} from '@/lib/api'
import { Button } from '@/components/ui/button'
import { cn } from '@/lib/utils'

const CHANNEL_PRESETS: Array<{
  kind: NotificationChannelKind
  label: string
  urlPlaceholder: string
  hint: string
  needsGroupId?: boolean
}> = [
  {
    kind: 'infoflow',
    label: 'Infoflow 机器人',
    urlPlaceholder: 'https://im.example.com/api/msg/groupmsgsend?access_token=...',
    hint: '企业 IM 群机器人实时推送，支持群号 (toid) 与直达会话链接',
    needsGroupId: true,
  },
  {
    kind: 'bark',
    label: 'iOS Bark',
    urlPlaceholder: 'https://api.day.app/<your-key>/',
    hint: '离网 iOS 原生 APNs 强提醒，点通知直接跳回 Kore 会话',
  },
  {
    kind: 'feishu',
    label: '飞书机器人',
    urlPlaceholder: 'https://open.feishu.cn/open-apis/bot/v2/hook/...',
    hint: '发送飞书交互式告警卡片',
  },
  {
    kind: 'dingtalk',
    label: '钉钉机器人',
    urlPlaceholder: 'https://oapi.dingtalk.com/robot/send?access_token=...',
    hint: '发送钉钉 Markdown 通知',
  },
  {
    kind: 'ntfy',
    label: 'ntfy',
    urlPlaceholder: 'https://ntfy.sh/<your-topic>',
    hint: '支持公网 ntfy.sh 或自建 ntfy 服务，跨端免费推送',
  },
  {
    kind: 'webhook',
    label: '通用 Webhook',
    urlPlaceholder: 'https://your-service.example.com/kore-hook',
    hint: 'POST JSON {event, title, body, url, node_ip, session}',
  },
]

const DEFAULT_CFG: NotificationConfig = {
  enabled: false,
  events: { waiting: true, done: true, error: true },
  cooldown_s: 30,
  quiet_hours: '',
  external_url: '',
  channels: [],
}

function fmtAgo(ts: number): string {
  const s = Math.max(0, Math.round(Date.now() / 1000 - ts))
  if (s < 60) return `${s}s 前`
  if (s < 3600) return `${Math.floor(s / 60)}m 前`
  return `${Math.floor(s / 3600)}h 前`
}

export function ServerNotifySettings() {
  const [cfg, setCfg] = useState<NotificationConfig>(DEFAULT_CFG)
  const [history, setHistory] = useState<NotificationReceipt[]>([])
  const [loading, setLoading] = useState(true)
  const [saving, setSaving] = useState(false)
  const [testingId, setTestingId] = useState<string | null>(null)
  const [showHistory, setShowHistory] = useState(false)

  useEffect(() => {
    let alive = true
    Promise.all([kConfigGet(), kNotifyHistory().catch(() => null)])
      .then(([cRes, hRes]) => {
        if (!alive) return
        if (cRes?.config?.notifications) setCfg(cRes.config.notifications)
        if (hRes?.history) setHistory(hRes.history)
      })
      .catch(() => {})
      .finally(() => {
        if (alive) setLoading(false)
      })
    return () => {
      alive = false
    }
  }, [])

  const saveConfig = async (next: NotificationConfig, silent = false) => {
    setCfg(next)
    setSaving(true)
    try {
      const updated = await kConfigSet({ notifications: next })
      if (updated.notifications) setCfg(updated.notifications)
      if (!silent) toast.success('服务端通知配置已保存')
    } catch (err) {
      toast.error('保存失败', { description: (err as Error).message })
    } finally {
      setSaving(false)
    }
  }

  const addChannel = (kind: NotificationChannelKind) => {
    const preset = CHANNEL_PRESETS.find((p) => p.kind === kind)
    const ch: NotificationChannel = {
      id: `ch_${Date.now().toString(36)}`,
      name: preset?.label || kind,
      kind,
      enabled: true,
      url: '',
      secret: '',
      group_id: '',
    }
    setCfg((prev) => ({ ...prev, enabled: true, channels: [...prev.channels, ch] }))
  }

  const updateChannel = (id: string, patch: Partial<NotificationChannel>) => {
    setCfg((prev) => ({
      ...prev,
      channels: prev.channels.map((c) => (c.id === id ? { ...c, ...patch } : c)),
    }))
  }

  const removeChannel = (id: string) => {
    const next = { ...cfg, channels: cfg.channels.filter((c) => c.id !== id) }
    void saveConfig(next)
  }

  const testChannel = async (channelId?: string) => {
    setTestingId(channelId || '__all__')
    try {
      const res = await kNotifyTest({ channel_id: channelId, config: cfg })
      if (Array.isArray(res.history)) setHistory(res.history)
      const first = res.results?.[0]
      if (res.ok) {
        toast.success('测试通知已送达', {
          description: first ? `${first.name} · HTTP ${first.status} (${first.latency_ms}ms)` : undefined,
        })
      } else {
        toast.error('测试通知失败', {
          description: first?.error || res.error || '请检查 Webhook 地址与网络连通性',
        })
      }
    } catch (err) {
      toast.error('测试发送失败', { description: (err as Error).message })
    } finally {
      setTestingId(null)
    }
  }

  if (loading) {
    return (
      <div className="flex items-center gap-2 py-4 text-xs text-muted-foreground">
        <Loader2 className="size-3.5 animate-spin" />
        <span>加载服务端推送配置…</span>
      </div>
    )
  }

  return (
    <div className="mt-5 flex flex-col gap-4 border-t border-border/60 pt-5">
      <div className="flex items-start justify-between gap-4">
        <div className="min-w-0 flex-1">
          <div className="text-[13.5px] font-medium text-foreground">
            服务端离线强提醒（IM 机器人 / Bark / Webhook）
          </div>
          <p className="mt-0.5 text-xs leading-relaxed text-muted-foreground">
            无需保持浏览器打开：当任意机器上的 Agent 需要审批、完成任务或报错时，由 Kore 服务端直接推送并附上会话直达链接。
          </p>
        </div>
        <button
          type="button"
          role="switch"
          aria-checked={cfg.enabled}
          onClick={() => void saveConfig({ ...cfg, enabled: !cfg.enabled }, true)}
          className={cn(
            'relative mt-0.5 h-5.5 w-10 shrink-0 cursor-pointer rounded-full border transition-colors',
            cfg.enabled
              ? 'border-transparent bg-[var(--claude)]'
              : 'border-border bg-muted dark:bg-zinc-700/80',
          )}
        >
          <span
            className={cn(
              'absolute top-[2px] size-4 rounded-full shadow-xs transition-all',
              cfg.enabled ? 'left-[20px] bg-white' : 'left-[2px] bg-white/90 dark:bg-zinc-300',
            )}
          />
        </button>
      </div>

      {/* Trigger rules */}
      <div className="grid grid-cols-1 gap-3 rounded-xl border border-border/60 bg-foreground/[0.02] p-3 sm:grid-cols-3 dark:bg-white/[0.025]">
        <div>
          <div className="mb-1.5 text-[11px] font-medium text-muted-foreground">触发事件</div>
          <div className="flex flex-wrap gap-1">
            {(
              [
                ['waiting', '需审批'],
                ['done', '刚完成'],
                ['error', '报错'],
              ] as const
            ).map(([k, label]) => {
              const on = cfg.events[k]
              return (
                <button
                  key={k}
                  type="button"
                  onClick={() =>
                    setCfg((p) => ({ ...p, events: { ...p.events, [k]: !p.events[k] } }))
                  }
                  className={cn(
                    'rounded-full px-2 py-0.5 text-[11px] font-medium transition-colors',
                    on
                      ? 'bg-foreground text-background'
                      : 'bg-foreground/[0.06] text-muted-foreground hover:text-foreground',
                  )}
                >
                  {label}
                </button>
              )
            })}
          </div>
        </div>
        <div>
          <label className="mb-1 block text-[11px] font-medium text-muted-foreground">
            单会话冷却（秒）
          </label>
          <input
            type="number"
            min={0}
            max={3600}
            value={cfg.cooldown_s}
            onChange={(e) =>
              setCfg((p) => ({ ...p, cooldown_s: Math.max(0, Number(e.target.value) || 0) }))
            }
            className="h-7 w-full rounded-lg border border-border/70 bg-background px-2 font-mono text-xs text-foreground outline-none focus:border-foreground/40"
          />
        </div>
        <div>
          <label className="mb-1 block text-[11px] font-medium text-muted-foreground">
            勿扰时段（可选）
          </label>
          <input
            value={cfg.quiet_hours}
            onChange={(e) => setCfg((p) => ({ ...p, quiet_hours: e.target.value }))}
            placeholder="如 23:00-08:00"
            className="h-7 w-full rounded-lg border border-border/70 bg-background px-2 font-mono text-xs text-foreground placeholder:text-muted-foreground/60 outline-none focus:border-foreground/40"
          />
        </div>
      </div>

      {/* Configured channels */}
      <div className="flex flex-col gap-2.5">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <span className="text-xs font-medium text-foreground">
            通知渠道 ({cfg.channels.length})
          </span>
          <div className="flex flex-wrap items-center gap-1">
            {CHANNEL_PRESETS.slice(0, 4).map((p) => (
              <button
                key={p.kind}
                type="button"
                onClick={() => addChannel(p.kind)}
                className="inline-flex h-6.5 items-center gap-1 rounded-full border border-border/70 bg-background/80 px-2.5 text-[11px] text-muted-foreground transition-colors hover:border-foreground/30 hover:text-foreground"
              >
                <Plus className="size-3" />
                <span>{p.label.replace('机器人', '')}</span>
              </button>
            ))}
            <button
              type="button"
              onClick={() => addChannel('webhook')}
              className="inline-flex h-6.5 items-center gap-1 rounded-full border border-border/70 bg-background/80 px-2.5 text-[11px] text-muted-foreground transition-colors hover:border-foreground/30 hover:text-foreground"
            >
              <Plus className="size-3" />
              <span>Webhook</span>
            </button>
          </div>
        </div>

        {cfg.channels.length === 0 ? (
          <div className="rounded-xl border border-dashed border-border/70 px-4 py-4 text-center text-xs text-muted-foreground">
            点击上方按钮添加「Infoflow」「iOS Bark」「飞书」「钉钉」或「Webhook」，手机不在内网也能实时收到审批提醒。
          </div>
        ) : (
          cfg.channels.map((ch) => {
            const preset = CHANNEL_PRESETS.find((p) => p.kind === ch.kind)
            const isTesting = testingId === ch.id
            return (
              <div
                key={ch.id}
                className="flex flex-col gap-2 rounded-xl border border-border/70 bg-card/50 p-3 dark:bg-white/[0.02]"
              >
                <div className="flex flex-wrap items-center gap-2">
                  <select
                    value={ch.kind}
                    onChange={(e) =>
                      updateChannel(ch.id, { kind: e.target.value as NotificationChannelKind })
                    }
                    className="h-7 rounded-lg border border-border/70 bg-background px-2 text-xs text-foreground outline-none"
                  >
                    {CHANNEL_PRESETS.map((p) => (
                      <option key={p.kind} value={p.kind}>
                        {p.label}
                      </option>
                    ))}
                  </select>
                  <input
                    value={ch.name}
                    onChange={(e) => updateChannel(ch.id, { name: e.target.value })}
                    placeholder="渠道名称"
                    className="h-7 min-w-0 flex-1 rounded-lg border border-border/70 bg-background px-2 text-xs text-foreground outline-none"
                  />
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    disabled={!ch.url || isTesting}
                    onClick={() => void testChannel(ch.id)}
                    className="h-7 gap-1 rounded-lg px-2.5 text-[11px]"
                  >
                    {isTesting ? (
                      <Loader2 className="size-3 animate-spin" />
                    ) : (
                      <Send className="size-3" />
                    )}
                    测试
                  </Button>
                  <button
                    type="button"
                    onClick={() => removeChannel(ch.id)}
                    aria-label="删除渠道"
                    className="flex size-7 items-center justify-center rounded-lg text-muted-foreground transition-colors hover:bg-accent hover:text-destructive"
                  >
                    <Trash2 className="size-3.5" />
                  </button>
                </div>

                <input
                  value={ch.url}
                  onChange={(e) => updateChannel(ch.id, { url: e.target.value })}
                  placeholder={preset?.urlPlaceholder || 'https://...'}
                  className="h-7.5 w-full rounded-lg border border-border/70 bg-background px-2.5 font-mono text-[11.5px] text-foreground placeholder:text-muted-foreground/55 outline-none focus:border-foreground/40"
                />

                <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                  {preset?.needsGroupId && (
                    <input
                      value={ch.group_id || ''}
                      onChange={(e) => updateChannel(ch.id, { group_id: e.target.value })}
                      placeholder="群号 toid（如 1234567，可选）"
                      className="h-7 rounded-lg border border-border/70 bg-background px-2.5 font-mono text-[11.5px] text-foreground placeholder:text-muted-foreground/55 outline-none"
                    />
                  )}
                  <input
                    type="password"
                    value={ch.secret || ''}
                    onChange={(e) => updateChannel(ch.id, { secret: e.target.value })}
                    placeholder="Bearer Token / Secret（可选）"
                    className="h-7 rounded-lg border border-border/70 bg-background px-2.5 font-mono text-[11.5px] text-foreground placeholder:text-muted-foreground/55 outline-none"
                  />
                </div>
                {preset?.hint && (
                  <div className="text-[11px] text-muted-foreground/80">{preset.hint}</div>
                )}
              </div>
            )
          })
        )}

        <div className="flex items-center justify-between gap-2 pt-1">
          <button
            type="button"
            onClick={() => setShowHistory((v) => !v)}
            className="inline-flex items-center gap-1 text-xs text-muted-foreground transition-colors hover:text-foreground"
          >
            {showHistory ? (
              <ChevronDown className="size-3.5" />
            ) : (
              <ChevronRight className="size-3.5" />
            )}
            <span>最近推送记录 ({history.length})</span>
          </button>

          <Button
            type="button"
            size="sm"
            disabled={saving}
            onClick={() => void saveConfig(cfg)}
            className="h-7.5 gap-1.5 rounded-lg px-3.5 text-xs"
          >
            {saving && <Loader2 className="size-3 animate-spin" />}
            保存推送配置
          </Button>
        </div>

        {showHistory && history.length > 0 && (
          <div className="scrollbar-sleek flex max-h-40 flex-col gap-1 overflow-y-auto rounded-xl border border-border/60 bg-background/60 p-2 text-[11px]">
            {history.slice(0, 15).map((h, i) => (
              <div
                key={`${h.id}-${h.ts}-${i}`}
                className="flex items-center gap-2 rounded-lg px-2 py-1 hover:bg-accent/50"
              >
                {h.ok ? (
                  <CheckCircle2 className="size-3.5 shrink-0 text-[var(--ok)]" />
                ) : (
                  <XCircle className="size-3.5 shrink-0 text-destructive" />
                )}
                <span className="shrink-0 font-medium text-foreground">{h.name}</span>
                <span className="min-w-0 flex-1 truncate text-muted-foreground">
                  {h.ok ? `${h.title || h.event} · HTTP ${h.status} (${h.latency_ms}ms)` : h.error}
                </span>
                <span className="shrink-0 font-mono text-[10px] text-muted-foreground/75">
                  {fmtAgo(h.ts)}
                </span>
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  )
}
