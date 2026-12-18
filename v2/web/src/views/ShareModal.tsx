import { useCallback, useEffect, useState, type FormEvent } from 'react'
import { Copy, Link2, Loader2, Share2, Trash2, X } from 'lucide-react'
import { toast } from 'sonner'
import { apiGet, apiPost, getActiveConnection } from '@/core/api'
import { appStore } from '@/core/store'
import type { SessionBlock } from '@/core/types'
import { copyText, errMsg, formatExpiry } from '@/views/viewUtils'

interface ShareItem { id: string; label?: string; expires_at: number; token?: string }

const TTL_OPTIONS = [
  { label: '15 分钟', value: 900 },
  { label: '1 小时', value: 3600 },
  { label: '24 小时', value: 86400 },
  { label: '7 天', value: 7 * 86400 },
]

export function ShareModal({ session, onClose }: { session: SessionBlock | null; onClose: () => void }) {
  const [shares, setShares] = useState<ShareItem[]>([])
  const [ttl, setTtl] = useState(3600)
  const [label, setLabel] = useState('')
  const [createdUrl, setCreatedUrl] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)

  const load = useCallback(async () => {
    if (!session) return
    try {
      const qs = `node_ip=${encodeURIComponent(session.node_ip)}&name=${encodeURIComponent(session.name)}`
      const res = await apiGet<{ ok: boolean; shares?: ShareItem[] }>(`/api/v2/shares?${qs}`)
      if (res.ok) setShares(res.shares ?? [])
    } catch (e) { toast.error(errMsg(e)) }
  }, [session])

  useEffect(() => {
    setCreatedUrl(null)
    setLabel('')
    if (session) void load()
  }, [session, load])

  useEffect(() => {
    if (!session) return
    const onKey = (e: KeyboardEvent) => { if (e.key === 'Escape') onClose() }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [session, onClose])

  if (!session) return null

  async function handleCreate(e: FormEvent) {
    e.preventDefault()
    if (!session) return
    setBusy(true)
    try {
      const res = await apiPost<{ ok: boolean; share?: ShareItem; error?: string }>('/api/v2/shares', {
        node_ip: session.node_ip,
        name: session.name,
        scope: 'read',
        ttl_s: ttl,
        label: label.trim() || appStore.sessionTitle(session),
      })
      if (!res.ok || !res.share?.token) throw new Error(res.error || '创建分享链接失败')
      const base = (getActiveConnection().baseUrl || window.location.origin).replace(/\/+$/, '')
      const url = `${base}/s/${res.share.token}`
      setCreatedUrl(url)
      setLabel('')
      await copyText(url, '只读分享链接已创建并复制')
      void load()
    } catch (err) { toast.error(errMsg(err)) } finally { setBusy(false) }
  }

  async function handleRevoke(id: string) {
    try {
      const res = await apiPost<{ ok: boolean }>('/api/v2/shares/revoke', { id })
      if (!res.ok) throw new Error('撤销失败')
      toast.success('分享链接已撤销')
      setShares((prev) => prev.filter((s) => s.id !== id))
    } catch (err) { toast.error(errMsg(err)) }
  }

  return (
    <div className="fixed inset-0 z-50 bg-black/60 backdrop-blur-xs flex items-center justify-center p-3" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div className="w-full max-w-md rounded-2xl border border-[var(--border)] bg-[var(--bg-elevated)] text-[var(--text)] shadow-2xl overflow-hidden">
        <div className="px-4 py-3 border-b border-[var(--border)] flex items-center justify-between">
          <div className="font-semibold text-sm flex items-center gap-2 truncate">
            <Share2 className="w-4 h-4 text-[var(--brand)] shrink-0" />
            <span className="truncate">分享只读会话 · {appStore.sessionTitle(session)}</span>
          </div>
          <button type="button" onClick={onClose} className="p-1.5 rounded-lg text-[var(--text-muted)] hover:text-[var(--text)] hover:bg-[var(--bg-hover)] cursor-pointer"><X className="w-4 h-4" /></button>
        </div>

        <div className="p-4 space-y-4 text-xs">
          <form onSubmit={handleCreate} className="space-y-2.5">
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-2">
              <input type="text" value={label} onChange={(e) => setLabel(e.target.value)} placeholder="分享备注（可选）" className="h-8 rounded-lg border border-[var(--border)] bg-[var(--bg-canvas)] px-2.5 outline-none focus:border-[var(--brand)]" />
              <select value={ttl} onChange={(e) => setTtl(Number(e.target.value))} className="h-8 rounded-lg border border-[var(--border)] bg-[var(--bg-canvas)] px-2 outline-none">
                {TTL_OPTIONS.map((o) => <option key={o.value} value={o.value}>有效期：{o.label}</option>)}
              </select>
            </div>
            <button type="submit" disabled={busy} className="w-full h-9 rounded-lg bg-[var(--brand)] hover:brightness-110 disabled:opacity-50 text-white font-medium flex items-center justify-center gap-1.5 cursor-pointer">
              {busy ? <Loader2 className="w-4 h-4 animate-spin" /> : <Link2 className="w-4 h-4" />} 生成只读分享链接
            </button>
          </form>

          {createdUrl && (
            <div className="rounded-xl border border-[var(--brand)]/40 bg-[var(--brand)]/10 p-2.5 flex items-center gap-2">
              <code className="flex-1 text-[11px] font-mono break-all">{createdUrl}</code>
              <button type="button" onClick={() => void copyText(createdUrl, '分享链接已复制')} className="h-7 px-2 rounded-md bg-[var(--brand)] text-white flex items-center gap-1 shrink-0 cursor-pointer">
                <Copy className="w-3 h-3" /> 复制
              </button>
            </div>
          )}

          <div className="space-y-1.5">
            <div className="text-[11px] font-medium text-[var(--text-muted)]">当前有效链接 ({shares.length})</div>
            <div className="max-h-48 overflow-y-auto space-y-1.5">
              {shares.map((s) => (
                <div key={s.id} className="flex items-center justify-between gap-2 rounded-lg border border-[var(--border)] bg-[var(--bg-canvas)] px-3 py-2">
                  <div className="min-w-0">
                    <div className="font-medium truncate">{s.label || s.id}</div>
                    <div className="text-[11px] text-[var(--text-muted)]">{formatExpiry(s.expires_at)}</div>
                  </div>
                  <button type="button" onClick={() => void handleRevoke(s.id)} className="p-1.5 rounded-lg text-[var(--text-muted)] hover:text-[var(--bad)] hover:bg-[var(--bg-hover)] cursor-pointer" title="撤销">
                    <Trash2 className="w-3.5 h-3.5" />
                  </button>
                </div>
              ))}
              {shares.length === 0 && <div className="text-center py-4 text-[var(--text-muted)] border border-dashed border-[var(--border)] rounded-lg">暂无有效分享链接</div>}
            </div>
          </div>
        </div>
      </div>
    </div>
  )
}
