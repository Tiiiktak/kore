import { useCallback, useEffect, useState, type FormEvent } from 'react'
import { Bell, Loader2, Plus, Send, Trash2 } from 'lucide-react'
import { toast } from 'sonner'
import { apiGet, apiPost } from '@/core/api'
import { cn } from '@/core/utils'
import { errMsg, formatRelTime } from '@/views/viewUtils'

interface NotifyChannel {
  id: string
  type: string
  url: string
  enabled: boolean
  token?: string
}

interface NotifyHistoryEntry {
  id: string
  channel_type: string
  event: string
  title: string
  body: string
  ok: boolean
  status_code: number
  error: string
  ts: number
}

export function HostNotifyTab() {
  const [enabled, setEnabled] = useState(false)
  const [channels, setChannels] = useState<NotifyChannel[]>([])
  const [history, setHistory] = useState<NotifyHistoryEntry[]>([])
  const [newType, setNewType] = useState('webhook')
  const [newUrl, setNewUrl] = useState('')
  const [newToken, setNewToken] = useState('')
  const [testing, setTesting] = useState(false)
  const [saving, setSaving] = useState(false)

  const load = useCallback(async () => {
    try {
      const [cfgRes, histRes] = await Promise.all([
        apiGet<{
          ok: boolean
          config?: { notifications?: { enabled?: boolean; channels?: NotifyChannel[] } }
        }>('/api/v2/config'),
        apiGet<{ ok: boolean; history?: NotifyHistoryEntry[]; enabled?: boolean }>(
          '/api/v2/notify/history',
        ),
      ])
      const notif = cfgRes.config?.notifications
      setEnabled(Boolean(notif?.enabled ?? histRes.enabled))
      const rawCh = Array.isArray(notif?.channels) ? notif.channels : []
      setChannels(
        rawCh.map((c, idx) => ({
          id: c.id || `ch_${idx}`,
          type: c.type || 'webhook',
          url: c.url || '',
          enabled: c.enabled !== false,
          token: c.token,
        })),
      )
      if (histRes.ok) setHistory(histRes.history ?? [])
    } catch (e) {
      toast.error(errMsg(e))
    }
  }, [])

  useEffect(() => {
    void load()
  }, [load])

  async function persist(nextEnabled: boolean, nextChannels: NotifyChannel[]) {
    setSaving(true)
    try {
      const res = await apiPost<{ ok: boolean; error?: string }>('/api/v2/config', {
        notifications: { enabled: nextEnabled, channels: nextChannels },
      })
      if (!res.ok) throw new Error(res.error || '保存通知配置失败')
      setEnabled(nextEnabled)
      setChannels(nextChannels)
      toast.success('通知配置已更新')
    } catch (e) {
      toast.error(errMsg(e))
    } finally {
      setSaving(false)
    }
  }

  async function addChannel(e: FormEvent) {
    e.preventDefault()
    if (!newUrl.trim()) return
    const next: NotifyChannel[] = [
      ...channels,
      {
        id: `ch_${Date.now().toString(36)}`,
        type: newType,
        url: newUrl.trim(),
        enabled: true,
        token: newToken.trim() || undefined,
      },
    ]
    await persist(true, next)
    setNewUrl('')
    setNewToken('')
  }

  async function sendTest() {
    setTesting(true)
    try {
      const res = await apiPost<{ ok: boolean; error?: string }>('/api/v2/notify/test', {
        title: 'Kore 测试通知',
        body: '这是一条来自 Kore 2.1 工作台的测试消息',
      })
      if (!res.ok) throw new Error(res.error || '测试发送失败')
      toast.success('测试通知已触发')
      void load()
    } catch (e) {
      toast.error(errMsg(e))
    } finally {
      setTesting(false)
    }
  }

  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center justify-between gap-2 rounded-[14px] border border-border/70 bg-muted/35 p-3.5">
        <label className="flex items-center gap-2 text-xs font-medium text-foreground cursor-pointer">
          <input
            type="checkbox"
            checked={enabled}
            disabled={saving}
            onChange={(e) => void persist(e.target.checked, channels)}
            className="size-3.5 accent-primary cursor-pointer"
          />
          <Bell className="size-3.5 shrink-0 text-[var(--claude)]" />
          <span>启用事件推送通知（waiting / done / error）</span>
        </label>
        <button
          type="button"
          disabled={testing}
          onClick={() => void sendTest()}
          className="inline-flex h-8 items-center gap-1.5 rounded-full bg-primary px-3.5 text-xs font-medium text-primary-foreground transition-opacity hover:opacity-90 disabled:opacity-45 cursor-pointer"
        >
          {testing ? <Loader2 className="size-3.5 animate-spin" /> : <Send className="size-3.5" />}
          <span>发送测试通知</span>
        </button>
      </div>

      <form
        onSubmit={addChannel}
        className="grid grid-cols-1 gap-2 rounded-[14px] border border-border/70 bg-muted/35 p-3 sm:grid-cols-12"
      >
        <select
          value={newType}
          onChange={(e) => setNewType(e.target.value)}
          className="h-8 rounded-lg border border-border bg-background px-2 text-xs text-foreground outline-none sm:col-span-3"
        >
          <option value="webhook">Webhook</option>
          <option value="feishu">飞书</option>
          <option value="dingtalk">钉钉</option>
          <option value="infoflow">如流</option>
          <option value="bark">Bark</option>
          <option value="ntfy">ntfy</option>
        </select>
        <input
          type="url"
          value={newUrl}
          onChange={(e) => setNewUrl(e.target.value)}
          placeholder="Webhook / 推送地址"
          className="h-8 rounded-lg border border-border bg-background px-2.5 font-mono text-xs text-foreground placeholder:text-muted-foreground/70 outline-none focus:border-foreground/30 sm:col-span-5"
        />
        <input
          type="text"
          value={newToken}
          onChange={(e) => setNewToken(e.target.value)}
          placeholder="Token（可选）"
          className="h-8 rounded-lg border border-border bg-background px-2 font-mono text-xs text-foreground placeholder:text-muted-foreground/70 outline-none focus:border-foreground/30 sm:col-span-2"
        />
        <button
          type="submit"
          disabled={saving || !newUrl.trim()}
          className="inline-flex h-8 items-center justify-center gap-1 rounded-full border border-border bg-card px-3 text-xs font-medium text-foreground transition-colors hover:bg-accent disabled:opacity-45 cursor-pointer sm:col-span-2"
        >
          <Plus className="size-3.5" />
          <span>添加</span>
        </button>
      </form>

      <div className="flex flex-col gap-1.5">
        {channels.map((c) => (
          <div
            key={c.id}
            className="flex items-center gap-2 rounded-[12px] border border-border/65 bg-card/75 px-3 py-2 text-xs"
          >
            <input
              type="checkbox"
              checked={c.enabled}
              onChange={(e) =>
                void persist(
                  enabled,
                  channels.map((x) => (x.id === c.id ? { ...x, enabled: e.target.checked } : x)),
                )
              }
              className="size-3.5 accent-primary cursor-pointer"
            />
            <span className="rounded bg-muted px-1.5 py-0.5 font-mono text-[10px] font-medium uppercase text-foreground">
              {c.type}
            </span>
            <span className="flex-1 truncate font-mono text-[11px] text-muted-foreground">
              {c.url}
            </span>
            <button
              type="button"
              onClick={() => void persist(enabled, channels.filter((x) => x.id !== c.id))}
              aria-label="删除渠道"
              title="删除渠道"
              className="flex size-6 shrink-0 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] cursor-pointer"
            >
              <Trash2 className="size-3.5" />
            </button>
          </div>
        ))}
        {channels.length === 0 && (
          <div className="rounded-[12px] border border-dashed border-border/75 py-4 text-center text-xs text-muted-foreground">
            尚未配置通知渠道
          </div>
        )}
      </div>

      <div className="flex flex-col gap-1.5">
        <div className="text-xs font-medium text-muted-foreground">
          最近推送记录 ({history.length})
        </div>
        <div className="scrollbar-sleek flex max-h-44 flex-col gap-1 overflow-y-auto">
          {history.slice(0, 20).map((h) => (
            <div
              key={h.id}
              className="flex items-center gap-2 rounded-[10px] border border-border/65 bg-card/75 px-2.5 py-1.5 text-[11px]"
            >
              <span
                className={cn(
                  'size-1.5 shrink-0 rounded-full',
                  h.ok ? 'bg-[var(--ok)]' : 'bg-[var(--bad)]',
                )}
              />
              <span className="shrink-0 font-mono text-muted-foreground">{h.channel_type}</span>
              <span className="flex-1 truncate text-foreground">
                {h.title || h.body || h.event}
              </span>
              {!h.ok && (
                <span
                  className="max-w-[160px] truncate rounded-full bg-[var(--bad-bg)] px-1.5 py-0.5 text-[10px] text-[var(--bad)]"
                  title={h.error}
                >
                  {h.error || `HTTP ${h.status_code}`}
                </span>
              )}
              <span className="shrink-0 text-muted-foreground">{formatRelTime(h.ts)}</span>
            </div>
          ))}
          {history.length === 0 && (
            <div className="py-2 text-center text-[11px] text-muted-foreground">暂无推送历史</div>
          )}
        </div>
      </div>
    </div>
  )
}
