import { useEffect, useMemo, useState, type FormEvent } from 'react'
import { CheckCircle2, Globe, Link2, Loader2, ShieldAlert, ShieldCheck, X } from 'lucide-react'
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
  const isExpired = Boolean(
    preview?.ok && typeof preview.expiresAt === 'number' && Date.now() / 1000 > preview.expiresAt,
  )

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
        className="border-border bg-popover text-popover-foreground w-full max-w-[480px] overflow-hidden rounded-[18px] border shadow-2xl"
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
            className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-7 items-center justify-center rounded-full transition-colors cursor-pointer"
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
              placeholder="kore://pair?host=studio&addrs=https://host:8198&code=..."
              className="border-border bg-background text-foreground placeholder:text-muted-foreground/65 focus:border-foreground/30 h-9 w-full rounded-lg border px-3 font-mono text-xs outline-none transition-colors"
            />
          </div>

          {preview && (
            <div
              className={
                preview.ok && !isExpired
                  ? 'border-[var(--ok)]/30 bg-[var(--ok-bg)] text-foreground flex items-start gap-2 rounded-xl border px-3 py-2.5 text-xs'
                  : 'border-[var(--bad)]/30 bg-[var(--bad-bg)] text-[var(--bad)] flex items-start gap-2 rounded-xl border px-3 py-2.5 text-xs'
              }
            >
              {preview.ok ? (
                <>
                  {isExpired ? (
                    <ShieldAlert className="mt-0.5 size-3.5 shrink-0" />
                  ) : (
                    <CheckCircle2 className="mt-0.5 size-3.5 shrink-0 text-[var(--ok)]" />
                  )}
                  <div className="min-w-0 flex-1 space-y-1">
                    <div className="flex items-center gap-1.5">
                      <span className="truncate font-mono text-[11.5px] text-foreground">
                        {preview.baseUrl}
                      </span>
                      {preview.addrs.length > 1 && (
                        <span className="rounded-full bg-foreground/[0.08] px-1.5 py-0.2 font-mono text-[10px] text-muted-foreground">
                          +{preview.addrs.length - 1}
                        </span>
                      )}
                    </div>
                    <div className="text-muted-foreground flex flex-wrap items-center gap-x-2 gap-y-0.5 text-[11px]">
                      {preview.label && <span className="font-medium text-foreground/90">{preview.label}</span>}
                      {preview.hostId && <span className="font-mono">host: {preview.hostId}</span>}
                      <span>
                        {preview.token ? 'Bearer Token 直连' : '一次性配对码 · 自动兑换 Token'}
                      </span>
                    </div>
                    {(preview.relayUrl || preview.fingerprint || isExpired) && (
                      <div className="flex flex-wrap items-center gap-1.5 pt-0.5">
                        {preview.relayUrl && (
                          <span className="inline-flex items-center gap-1 rounded-full bg-[var(--info-bg)] px-2 py-0.2 font-mono text-[10px] text-[var(--info)]">
                            <Globe className="size-2.5" />
                            Relay
                          </span>
                        )}
                        {preview.fingerprint && (
                          <span className="inline-flex items-center gap-1 rounded-full bg-foreground/[0.07] px-2 py-0.2 font-mono text-[10px] text-muted-foreground">
                            <ShieldCheck className="size-2.5" />
                            {preview.fingerprint.slice(0, 18)}…
                          </span>
                        )}
                        {isExpired && (
                          <span className="font-medium text-[var(--bad)]">
                            该配对码已过期，请在目标主机重新生成
                          </span>
                        )}
                      </div>
                    )}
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
              className="border-border hover:bg-accent h-8 rounded-lg border px-3 text-xs transition-colors cursor-pointer"
            >
              取消
            </button>
            <button
              type="submit"
              disabled={busy || !preview?.ok || isExpired}
              className="bg-primary text-primary-foreground hover:bg-primary/90 inline-flex h-8 items-center gap-1.5 rounded-lg px-3.5 text-xs font-medium transition-opacity disabled:opacity-45 cursor-pointer"
            >
              {busy && <Loader2 className="size-3.5 animate-spin" />}
              <span>{busy ? '配对兑换中…' : preview?.ok && !preview.token ? '兑换并连接' : '立即连接'}</span>
            </button>
          </div>
        </form>
      </div>
    </div>
  )
}
