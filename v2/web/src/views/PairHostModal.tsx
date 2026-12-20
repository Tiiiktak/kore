import { useEffect, useMemo, useState, type FormEvent } from 'react'
import { CheckCircle2, Link2, Loader2, ShieldAlert, X } from 'lucide-react'
import { toast } from 'sonner'
import { parsePairingUri } from '@/core/pairing'
import { appStore } from '@/core/store'

export function PairHostModal({ open, onClose }: { open: boolean; onClose: () => void }) {
  const [uri, setUri] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    if (!open) return
    setUri('')
    setError(null)
    setBusy(false)
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose()
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [open, onClose])

  const preview = useMemo(() => (uri.trim() ? parsePairingUri(uri) : null), [uri])

  if (!open) return null

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault()
    if (!uri.trim() || busy) return
    setBusy(true)
    setError(null)
    try {
      const res = await appStore.connectPairingUri(uri)
      if (res.ok) {
        toast.success('配对成功，已连接到主机')
        onClose()
      } else {
        setError(res.error || '配对连接失败')
      }
    } finally {
      setBusy(false)
    }
  }

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4 backdrop-blur-xs"
      onMouseDown={(e) => e.target === e.currentTarget && onClose()}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-label="通过 kore://pair 配对主机"
        className="border-border bg-popover text-popover-foreground w-full max-w-[460px] overflow-hidden rounded-[18px] border shadow-2xl"
      >
        <div className="border-border/65 flex items-center justify-between border-b px-5 py-3.5">
          <div className="flex items-center gap-2 text-[14px] font-semibold">
            <Link2 className="size-4 text-[var(--claude)]" />
            <span>配对主机 (kore://pair)</span>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="关闭"
            className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-7 items-center justify-center rounded-full transition-colors"
          >
            <X className="size-4" />
          </button>
        </div>

        <form onSubmit={handleSubmit} className="space-y-3.5 p-5">
          <div>
            <label className="text-muted-foreground mb-1.5 block text-[11.5px] font-medium">
              粘贴配对 URI 或链接
            </label>
            <input
              type="text"
              autoFocus
              value={uri}
              onChange={(e) => {
                setUri(e.target.value)
                setError(null)
              }}
              placeholder="kore://pair?url=https://host:8198&token=..."
              className="border-border bg-background text-foreground placeholder:text-muted-foreground/65 focus:border-foreground/30 h-9 w-full rounded-lg border px-3 font-mono text-xs outline-none transition-colors"
            />
          </div>

          {preview && (
            <div
              className={
                preview.ok
                  ? 'border-[var(--ok)]/30 bg-[var(--ok-bg)] text-foreground flex items-start gap-2 rounded-xl border px-3 py-2 text-xs'
                  : 'border-[var(--bad)]/30 bg-[var(--bad-bg)] text-[var(--bad)] flex items-start gap-2 rounded-xl border px-3 py-2 text-xs'
              }
            >
              {preview.ok ? (
                <>
                  <CheckCircle2 className="mt-0.5 size-3.5 shrink-0 text-[var(--ok)]" />
                  <div className="min-w-0 space-y-0.5">
                    <div className="truncate font-mono text-[11.5px]">{preview.baseUrl}</div>
                    <div className="text-muted-foreground text-[11px]">
                      {preview.label ? `${preview.label} · ` : ''}
                      {preview.token ? 'Bearer Token 鉴权' : '一次性配对码'}
                    </div>
                  </div>
                </>
              ) : (
                <>
                  <ShieldAlert className="mt-0.5 size-3.5 shrink-0" />
                  <span>{preview.error}</span>
                </>
              )}
            </div>
          )}

          {error && (
            <div className="border-[var(--bad)]/30 bg-[var(--bad-bg)] text-[var(--bad)] flex items-start gap-2 rounded-xl border px-3 py-2 text-xs">
              <ShieldAlert className="mt-0.5 size-3.5 shrink-0" />
              <span>{error}</span>
            </div>
          )}

          <div className="flex justify-end gap-2 pt-1">
            <button
              type="button"
              onClick={onClose}
              className="border-border hover:bg-accent h-8 rounded-lg border px-3 text-xs transition-colors"
            >
              取消
            </button>
            <button
              type="submit"
              disabled={busy || !preview?.ok}
              className="bg-primary text-primary-foreground hover:bg-primary/90 inline-flex h-8 items-center gap-1.5 rounded-lg px-3.5 text-xs font-medium transition-opacity disabled:opacity-45"
            >
              {busy && <Loader2 className="size-3.5 animate-spin" />}
              <span>{busy ? '配对连接中…' : '立即连接'}</span>
            </button>
          </div>
        </form>
      </div>
    </div>
  )
}
