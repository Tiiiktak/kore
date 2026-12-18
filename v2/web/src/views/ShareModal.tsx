import { useCallback, useEffect, useState, type FormEvent } from 'react'
import { Copy, Link2, Loader2, Share2, Trash2, X } from 'lucide-react'
import { toast } from 'sonner'
import { apiGet, apiPost, getActiveConnection } from '@/core/api'
import { appStore } from '@/core/store'
import type { SessionBlock } from '@/core/types'
import { copyText, errMsg, formatExpiry } from '@/views/viewUtils'

interface ShareItem {
  id: string
  label?: string
  expires_at: number
  token?: string
}

const TTL_OPTIONS = [
  { label: '15 分钟', value: 900 },
  { label: '1 小时', value: 3600 },
  { label: '24 小时', value: 86400 },
  { label: '7 天', value: 7 * 86400 },
]

export function ShareModal({
  session,
  onClose,
}: {
  session: SessionBlock | null
  onClose: () => void
}) {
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
    } catch (e) {
      toast.error(errMsg(e))
    }
  }, [session])

  useEffect(() => {
    setCreatedUrl(null)
    setLabel('')
    if (session) void load()
  }, [session, load])

  useEffect(() => {
    if (!session) return
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose()
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [session, onClose])

  if (!session) return null

  async function handleCreate(e: FormEvent) {
    e.preventDefault()
    if (!session) return
    setBusy(true)
    try {
      const res = await apiPost<{ ok: boolean; share?: ShareItem; error?: string }>(
        '/api/v2/shares',
        {
          node_ip: session.node_ip,
          name: session.name,
          scope: 'read',
          ttl_s: ttl,
          label: label.trim() || appStore.sessionTitle(session),
        },
      )
      if (!res.ok || !res.share?.token) throw new Error(res.error || '创建分享链接失败')
      const base = (getActiveConnection().baseUrl || window.location.origin).replace(/\/+$/, '')
      const url = `${base}/s/${res.share.token}`
      setCreatedUrl(url)
      setLabel('')
      await copyText(url, '只读分享链接已创建并复制')
      void load()
    } catch (err) {
      toast.error(errMsg(err))
    } finally {
      setBusy(false)
    }
  }

  async function handleRevoke(id: string) {
    try {
      const res = await apiPost<{ ok: boolean }>('/api/v2/shares/revoke', { id })
      if (!res.ok) throw new Error('撤销失败')
      toast.success('分享链接已撤销')
      setShares((prev) => prev.filter((s) => s.id !== id))
    } catch (err) {
      toast.error(errMsg(err))
    }
  }

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-3 backdrop-blur-[2px]"
      onMouseDown={(e) => e.target === e.currentTarget && onClose()}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-label="分享只读会话"
        className="w-full max-w-md overflow-hidden rounded-[20px] border border-border bg-popover text-popover-foreground shadow-2xl"
      >
        <div className="flex items-center justify-between gap-2 border-b border-border/60 px-5 py-3.5">
          <div className="flex min-w-0 items-center gap-2 text-sm font-semibold text-foreground">
            <Share2 className="size-4 shrink-0 text-[var(--claude)]" />
            <span className="truncate">分享只读会话 · {appStore.sessionTitle(session)}</span>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="关闭分享窗口"
            className="flex size-7 shrink-0 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-accent hover:text-foreground cursor-pointer"
          >
            <X className="size-4" />
          </button>
        </div>

        <div className="space-y-4 p-5 text-xs">
          <form onSubmit={handleCreate} className="space-y-2.5">
            <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
              <input
                type="text"
                value={label}
                onChange={(e) => setLabel(e.target.value)}
                placeholder="分享备注（可选）"
                className="h-8 rounded-lg border border-border bg-background px-2.5 text-foreground placeholder:text-muted-foreground/70 outline-none focus:border-foreground/30"
              />
              <select
                value={ttl}
                onChange={(e) => setTtl(Number(e.target.value))}
                className="h-8 rounded-lg border border-border bg-background px-2 text-foreground outline-none"
              >
                {TTL_OPTIONS.map((o) => (
                  <option key={o.value} value={o.value}>
                    有效期：{o.label}
                  </option>
                ))}
              </select>
            </div>
            <button
              type="submit"
              disabled={busy}
              className="flex h-9 w-full items-center justify-center gap-1.5 rounded-lg bg-primary font-medium text-primary-foreground transition-opacity hover:opacity-90 disabled:opacity-50 cursor-pointer"
            >
              {busy ? <Loader2 className="size-4 animate-spin" /> : <Link2 className="size-4" />}
              <span>生成只读分享链接</span>
            </button>
          </form>

          {createdUrl && (
            <div className="flex items-center gap-2 rounded-xl border border-border bg-muted/40 p-2.5">
              <code className="flex-1 break-all font-mono text-[11px] text-foreground">
                {createdUrl}
              </code>
              <button
                type="button"
                onClick={() => void copyText(createdUrl, '分享链接已复制')}
                className="inline-flex h-7 shrink-0 items-center gap-1 rounded-full bg-primary px-2.5 text-primary-foreground hover:opacity-90 cursor-pointer"
              >
                <Copy className="size-3" />
                <span>复制</span>
              </button>
            </div>
          )}

          <div className="space-y-1.5">
            <div className="text-[11px] font-medium text-muted-foreground">
              当前有效链接 ({shares.length})
            </div>
            <div className="scrollbar-sleek max-h-48 space-y-1.5 overflow-y-auto">
              {shares.map((s) => (
                <div
                  key={s.id}
                  className="flex items-center justify-between gap-2 rounded-[12px] border border-border/65 bg-card/75 px-3 py-2"
                >
                  <div className="min-w-0">
                    <div className="truncate font-medium text-foreground">{s.label || s.id}</div>
                    <div className="text-[11px] text-muted-foreground">
                      {formatExpiry(s.expires_at)}
                    </div>
                  </div>
                  <button
                    type="button"
                    onClick={() => void handleRevoke(s.id)}
                    aria-label="撤销分享链接"
                    title="撤销"
                    className="flex size-7 shrink-0 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] cursor-pointer"
                  >
                    <Trash2 className="size-3.5" />
                  </button>
                </div>
              ))}
              {shares.length === 0 && (
                <div className="rounded-[12px] border border-dashed border-border/75 py-4 text-center text-muted-foreground">
                  暂无有效分享链接
                </div>
              )}
            </div>
          </div>
        </div>
      </div>
    </div>
  )
}
