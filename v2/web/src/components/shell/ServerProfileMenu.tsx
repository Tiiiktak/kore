import { useEffect, useRef, useState } from 'react'
import { Check, ChevronDown, Plus, X } from 'lucide-react'
import { toast } from 'sonner'
import { appStore, useAppStore } from '@/core/store'
import { BrandMark } from '@/components/icons/BrandMark'

function cleanHostUrl(url: string): string {
  return url.replace(/^https?:\/\//, '').replace(/\/+$/, '') || 'local'
}

export function ServerProfileMenu() {
  const snap = useAppStore()
  const [open, setOpen] = useState(false)
  const [adding, setAdding] = useState(false)
  const [url, setUrl] = useState(() => (typeof window !== 'undefined' ? window.location.origin : ''))
  const [token, setToken] = useState('')
  const [name, setName] = useState('')
  const [connecting, setConnecting] = useState(false)
  const ref = useRef<HTMLDivElement>(null)

  useEffect(() => {
    if (!open) return
    const onDown = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) {
        setOpen(false)
        setAdding(false)
      }
    }
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        setOpen(false)
        setAdding(false)
      }
    }
    window.addEventListener('mousedown', onDown)
    window.addEventListener('keydown', onKey)
    return () => {
      window.removeEventListener('mousedown', onDown)
      window.removeEventListener('keydown', onKey)
    }
  }, [open])

  const activeProfile = snap.profiles.find((p) => p.id === snap.activeProfileId)

  const handleSwitch = async (id: string) => {
    setOpen(false)
    setAdding(false)
    if (id === snap.activeProfileId) return
    const ok = await appStore.switchProfile(id)
    if (!ok) toast.error('切换服务器失败')
  }

  const handleConnect = async (e: React.FormEvent) => {
    e.preventDefault()
    if (!url.trim() || !token.trim()) return
    setConnecting(true)
    try {
      const ok = await appStore.connectProfile(url.trim(), token.trim(), name.trim() || undefined)
      if (ok) {
        toast.success('已连接并保存服务器')
        setToken('')
        setName('')
        setAdding(false)
        setOpen(false)
      } else {
        toast.error('连接失败，请检查地址和 Token')
      }
    } finally {
      setConnecting(false)
    }
  }

  return (
    <div ref={ref} className="relative">
      <button
        type="button"
        onClick={() => {
          setOpen((v) => !v)
          setAdding(false)
        }}
        className="group flex h-7 items-center gap-1.5 rounded-md px-1.5 transition-colors hover:bg-[var(--bg-hover)]"
        title="切换服务器配置"
      >
        <BrandMark animate="hover" className="size-4 shrink-0" />
        <span className="font-semibold tracking-tight text-[var(--text)]">Kore</span>
        <span className="hidden text-[var(--text-muted)]/50 sm:inline">/</span>
        <span className="max-w-[96px] truncate rounded bg-[var(--bg-elevated)] px-1.5 py-0.5 text-[11px] font-medium text-[var(--text-muted)] group-hover:text-[var(--text)]">
          {activeProfile?.name || 'Local'}
        </span>
        <ChevronDown className="size-3 text-[var(--text-muted)]" />
      </button>

      {open && (
        <div className="absolute top-[calc(100%+6px)] left-0 z-50 w-[288px] overflow-hidden rounded-xl border border-[var(--border)] bg-[var(--bg-elevated)] shadow-2xl">
          <div className="flex items-center justify-between border-b border-[var(--border)] px-3 py-2 text-[11px] font-medium text-[var(--text-muted)]">
            <span>服务器配置</span>
            {adding && (
              <button
                type="button"
                onClick={() => setAdding(false)}
                className="rounded p-0.5 hover:bg-[var(--bg-hover)] hover:text-[var(--text)]"
              >
                <X className="size-3.5" />
              </button>
            )}
          </div>

          {!adding ? (
            <>
              <div className="max-h-[220px] overflow-y-auto p-1.5">
                {snap.profiles.length === 0 ? (
                  <div className="px-2.5 py-3 text-center text-[11px] text-[var(--text-muted)]">
                    暂无已保存服务器
                  </div>
                ) : (
                  snap.profiles.map((p) => {
                    const isCur = p.id === snap.activeProfileId
                    return (
                      <button
                        key={p.id}
                        type="button"
                        onClick={() => void handleSwitch(p.id)}
                        className={`flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left transition-colors ${
                          isCur
                            ? 'bg-[var(--bg-selected)] text-[var(--text)]'
                            : 'text-[var(--text-muted)] hover:bg-[var(--bg-hover)] hover:text-[var(--text)]'
                        }`}
                      >
                        <div className="min-w-0 flex-1">
                          <div className="truncate text-[12px] font-medium text-[var(--text)]">{p.name}</div>
                          <div className="truncate font-mono text-[10px] text-[var(--text-muted)]">
                            {cleanHostUrl(p.baseUrl)}
                          </div>
                        </div>
                        {isCur && <Check className="size-3.5 shrink-0 text-[var(--brand)]" />}
                      </button>
                    )
                  })
                )}
              </div>
              <div className="border-t border-[var(--border)] p-1.5">
                <button
                  type="button"
                  onClick={() => setAdding(true)}
                  className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-[12px] font-medium text-[var(--brand)] transition-colors hover:bg-[var(--bg-hover)]"
                >
                  <Plus className="size-3.5" />
                  <span>Connect another server…</span>
                </button>
              </div>
            </>
          ) : (
            <form onSubmit={handleConnect} className="space-y-2 p-3">
              <input
                type="text"
                value={name}
                onChange={(e) => setName(e.target.value)}
                placeholder="名称（可选，如 GPU 集群）"
                className="w-full rounded-md border border-[var(--border)] bg-[var(--bg-canvas)] px-2.5 py-1.5 text-[12px] text-[var(--text)] outline-none focus:border-[var(--brand)]"
              />
              <input
                type="url"
                required
                value={url}
                onChange={(e) => setUrl(e.target.value)}
                placeholder="https://host:port"
                className="w-full rounded-md border border-[var(--border)] bg-[var(--bg-canvas)] px-2.5 py-1.5 font-mono text-[11px] text-[var(--text)] outline-none focus:border-[var(--brand)]"
              />
              <input
                type="password"
                required
                value={token}
                onChange={(e) => setToken(e.target.value)}
                placeholder="Bearer Token"
                className="w-full rounded-md border border-[var(--border)] bg-[var(--bg-canvas)] px-2.5 py-1.5 font-mono text-[11px] text-[var(--text)] outline-none focus:border-[var(--brand)]"
              />
              <button
                type="submit"
                disabled={connecting}
                className="w-full rounded-md bg-[var(--brand)] py-1.5 text-[12px] font-medium text-white transition hover:brightness-110 disabled:opacity-50"
              >
                {connecting ? '连接中…' : '连接并保存'}
              </button>
            </form>
          )}
        </div>
      )}
    </div>
  )
}
