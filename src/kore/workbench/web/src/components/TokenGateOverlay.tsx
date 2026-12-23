import { useEffect, useState, type FormEvent } from 'react'
import { KeyRound, Loader2 } from 'lucide-react'
import { BrandMark } from '@/components/BrandMark'
import { getToken, isAuthRequired, setToken } from '@/lib/api'
import { withBase } from '@/lib/base'
import { clientRuntime } from '@/lib/runtime/client-runtime'
import { kws } from '@/lib/term/kws'

export function TokenGateOverlay() {
  const [open, setOpen] = useState(() => isAuthRequired())
  const [value, setValue] = useState(() => getToken())
  const [busy, setBusy] = useState(false)
  const [err, setErr] = useState<string | null>(null)

  useEffect(() => {
    if (isAuthRequired()) {
      setValue(getToken())
      setOpen(true)
    }
    const onAuthRequired = () => {
      setValue(getToken())
      setOpen(true)
    }
    const onAuthUpdated = (ev: Event) => {
      const has = (ev as CustomEvent<{ hasToken?: boolean }>).detail?.hasToken
      if (has) setOpen(false)
    }
    window.addEventListener('kore:auth-required', onAuthRequired)
    window.addEventListener('kore:auth-updated', onAuthUpdated)
    return () => {
      window.removeEventListener('kore:auth-required', onAuthRequired)
      window.removeEventListener('kore:auth-updated', onAuthUpdated)
    }
  }, [])

  if (!open) return null

  const submit = async (e: FormEvent) => {
    e.preventDefault()
    const trimmed = value.trim()
    if (!trimmed) {
      setErr('请输入访问 Token')
      return
    }
    setBusy(true)
    setErr(null)
    try {
      const res = await fetch(withBase('/api/v2/host'), {
        cache: 'no-store',
        headers: { Authorization: `Bearer ${trimmed}` },
      })
      if (res.status === 401 || res.status === 403) {
        setErr('Token 无效或无权限，请核对后重试')
        return
      }
      if (!res.ok) {
        setErr(`校验失败 (HTTP ${res.status})`)
        return
      }
      setToken(trimmed)
      setOpen(false)
      kws.forceReconnect()
      void clientRuntime.refresh(true)
    } catch (e2) {
      setErr(e2 instanceof Error ? e2.message : '网络请求失败')
    } finally {
      setBusy(false)
    }
  }

  return (
    <div
      data-overlay-modal="true"
      className="fixed inset-0 z-[100] flex items-center justify-center bg-black/70 p-4 backdrop-blur-sm"
    >
      <form
        onSubmit={submit}
        className="bg-card border-border/80 w-full max-w-[380px] rounded-xl border p-5 shadow-2xl"
      >
        <div className="mb-4 flex items-center gap-2.5">
          <BrandMark className="size-5 shrink-0 text-[var(--claude)]" />
          <div>
            <h2 className="text-foreground text-[14px] font-semibold">连接到 Kore Workbench</h2>
            <p className="text-muted-foreground text-[12px]">请输入服务端访问 Token（保存在本浏览器）</p>
          </div>
        </div>

        <label className="block">
          <span className="text-muted-foreground mb-1.5 flex items-center gap-1.5 text-[11.5px] font-medium">
            <KeyRound className="size-3.5" />
            Access Token
          </span>
          <input
            type="password"
            autoFocus
            value={value}
            onChange={(ev) => setValue(ev.target.value)}
            placeholder="粘贴 Token…"
            className="bg-background border-border text-foreground placeholder:text-muted-foreground/60 focus:border-[var(--claude)] h-9 w-full rounded-lg border px-3 font-mono text-[12.5px] outline-none"
          />
        </label>

        {err && <p className="mt-2 text-[12px] text-[var(--bad)]">{err}</p>}

        <button
          type="submit"
          disabled={busy}
          className="mt-4 inline-flex h-9 w-full items-center justify-center gap-2 rounded-lg bg-[var(--claude)] px-4 text-[13px] font-medium text-white transition-opacity hover:opacity-90 disabled:opacity-60"
        >
          {busy && <Loader2 className="size-3.5 animate-spin" />}
          {busy ? '正在验证…' : '登录并连接'}
        </button>
      </form>
    </div>
  )
}
