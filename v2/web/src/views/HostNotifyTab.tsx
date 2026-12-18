import { useCallback, useEffect, useState, type FormEvent } from 'react'
import { Bell, Loader2, Plus, Send, Trash2 } from 'lucide-react'
import { toast } from 'sonner'
import { apiGet, apiPost } from '@/core/api'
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
        apiGet<{ ok: boolean; config?: { notifications?: { enabled?: boolean; channels?: NotifyChannel[] } } }>('/api/v2/config'),
        apiGet<{ ok: boolean; history?: NotifyHistoryEntry[]; enabled?: boolean }>('/api/v2/notify/history'),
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
    } catch (e) { toast.error(errMsg(e)) }
  }, [])

  useEffect(() => { void load() }, [load])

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
    } catch (e) { toast.error(errMsg(e)) } finally { setSaving(false) }
  }

  async function addChannel(e: FormEvent) {
    e.preventDefault()
    if (!newUrl.trim()) return
    const next: NotifyChannel[] = [
      ...channels,
      { id: `ch_${Date.now().toString(36)}`, type: newType, url: newUrl.trim(), enabled: true, token: newToken.trim() || undefined },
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
        body: '这是一条来自 Kore v2 工作台的测试消息',
      })
      if (!res.ok) throw new Error(res.error || '测试发送失败')
      toast.success('测试通知已触发')
      void load()
    } catch (e) { toast.error(errMsg(e)) } finally { setTesting(false) }
  }

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-[var(--border)] bg-[var(--bg-canvas)] p-3">
        <label className="flex items-center gap-2 text-xs font-medium cursor-pointer">
          <input type="checkbox" checked={enabled} disabled={saving} onChange={(e) => void persist(e.target.checked, channels)} className="accent-[var(--brand)]" />
          <Bell className="w-3.5 h-3.5 text-[var(--brand)]" />
          <span>启用事件推送通知（waiting / done / error）</span>
        </label>
        <button type="button" disabled={testing} onClick={() => void sendTest()} className="h-8 px-3 rounded-lg bg-[var(--brand)] text-white text-xs font-medium flex items-center gap-1.5 disabled:opacity-50 cursor-pointer">
          {testing ? <Loader2 className="w-3.5 h-3.5 animate-spin" /> : <Send className="w-3.5 h-3.5" />} 发送测试通知
        </button>
      </div>

      <form onSubmit={addChannel} className="grid grid-cols-1 sm:grid-cols-12 gap-2">
        <select value={newType} onChange={(e) => setNewType(e.target.value)} className="sm:col-span-3 h-8 rounded-lg border border-[var(--border)] bg-[var(--bg-canvas)] px-2 text-xs outline-none">
          <option value="webhook">Webhook</option>
          <option value="feishu">飞书</option>
          <option value="dingtalk">钉钉</option>
          <option value="infoflow">如流</option>
          <option value="bark">Bark</option>
          <option value="ntfy">ntfy</option>
        </select>
        <input type="url" value={newUrl} onChange={(e) => setNewUrl(e.target.value)} placeholder="Webhook / 推送地址" className="sm:col-span-5 h-8 rounded-lg border border-[var(--border)] bg-[var(--bg-canvas)] px-2.5 text-xs font-mono outline-none focus:border-[var(--brand)]" />
        <input type="text" value={newToken} onChange={(e) => setNewToken(e.target.value)} placeholder="Token（可选）" className="sm:col-span-2 h-8 rounded-lg border border-[var(--border)] bg-[var(--bg-canvas)] px-2 text-xs font-mono outline-none" />
        <button type="submit" disabled={saving || !newUrl.trim()} className="sm:col-span-2 h-8 rounded-lg border border-[var(--border)] bg-[var(--bg-elevated)] hover:bg-[var(--bg-hover)] text-xs font-medium flex items-center justify-center gap-1 cursor-pointer">
          <Plus className="w-3.5 h-3.5" /> 添加
        </button>
      </form>

      <div className="space-y-1.5">
        {channels.map((c) => (
          <div key={c.id} className="flex items-center gap-2 rounded-lg border border-[var(--border)] bg-[var(--bg-canvas)] px-3 py-2 text-xs">
            <input
              type="checkbox"
              checked={c.enabled}
              onChange={(e) => void persist(enabled, channels.map((x) => (x.id === c.id ? { ...x, enabled: e.target.checked } : x)))}
              className="accent-[var(--brand)]"
            />
            <span className="px-1.5 py-0.5 rounded bg-[var(--bg-elevated)] text-[10px] uppercase font-mono">{c.type}</span>
            <span className="flex-1 truncate font-mono text-[11px] text-[var(--text-muted)]">{c.url}</span>
            <button type="button" onClick={() => void persist(enabled, channels.filter((x) => x.id !== c.id))} className="p-1 text-[var(--text-muted)] hover:text-[var(--bad)] cursor-pointer" title="删除渠道">
              <Trash2 className="w-3.5 h-3.5" />
            </button>
          </div>
        ))}
        {channels.length === 0 && (
          <div className="text-xs text-[var(--text-muted)] text-center py-3 border border-dashed border-[var(--border)] rounded-lg">尚未配置通知渠道</div>
        )}
      </div>

      <div className="space-y-1.5">
        <div className="text-[11px] font-medium text-[var(--text-muted)]">最近推送记录 ({history.length})</div>
        <div className="max-h-44 overflow-y-auto space-y-1">
          {history.slice(0, 20).map((h) => (
            <div key={h.id} className="flex items-center gap-2 rounded-lg border border-[var(--border)] bg-[var(--bg-canvas)] px-2.5 py-1.5 text-[11px]">
              <span className={`w-1.5 h-1.5 rounded-full shrink-0 ${h.ok ? 'bg-[var(--ok)]' : 'bg-[var(--bad)]'}`} />
              <span className="font-mono text-[var(--text-muted)] shrink-0">{h.channel_type}</span>
              <span className="truncate flex-1">{h.title || h.body || h.event}</span>
              {!h.ok && <span className="text-[var(--bad)] truncate max-w-[160px]" title={h.error}>{h.error || `HTTP ${h.status_code}`}</span>}
              <span className="text-[var(--text-muted)] shrink-0">{formatRelTime(h.ts)}</span>
            </div>
          ))}
          {history.length === 0 && <div className="text-[11px] text-[var(--text-muted)] py-2 text-center">暂无推送历史</div>}
        </div>
      </div>
    </div>
  )
}
