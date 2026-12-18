import { useEffect, useRef, useState } from 'react'
import { Check, ChevronDown, Plus, X } from 'lucide-react'
import { toast } from 'sonner'
import { appStore, useAppStore } from '@/core/store'
import { cn } from '@/core/utils'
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
  const hasMultiple = snap.profiles.length > 1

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
    <div ref={ref} className="relative min-w-0">
      <button
        type="button"
        onClick={() => {
          setOpen((v) => !v)
          setAdding(false)
        }}
        title={`服务器配置${activeProfile ? ` · ${activeProfile.name}` : ''}`}
        aria-label="切换服务器配置"
        aria-expanded={open}
        className="group -ml-1.5 flex h-7 max-w-full items-center gap-2 rounded-lg px-1.5 transition-colors hover:bg-[var(--worktree-sidebar-accent)]"
      >
        <BrandMark animate="hover" className="size-4 shrink-0 text-[var(--claude)]" />
        <span className="text-foreground font-mono text-[14px] font-semibold tracking-tight">kore</span>
        {hasMultiple && activeProfile && (
          <span className="text-muted-foreground/75 max-w-[78px] truncate rounded bg-foreground/[0.05] px-1.5 py-0.5 text-[10.5px] font-normal">
            {activeProfile.name}
          </span>
        )}
        <ChevronDown
          className={cn(
            'size-3 shrink-0 text-muted-foreground/65 transition-opacity',
            open || hasMultiple ? 'opacity-100' : 'opacity-0 group-hover:opacity-100',
          )}
        />
      </button>

      {open && (
        <div className="border-border bg-popover text-popover-foreground absolute top-[calc(100%+6px)] left-0 z-50 w-[280px] overflow-hidden rounded-xl border shadow-lg">
          <div className="border-border/70 text-muted-foreground flex items-center justify-between border-b px-3 py-2 text-[11.5px] font-medium">
            <span>服务器配置</span>
            {adding && (
              <button
                type="button"
                onClick={() => setAdding(false)}
                aria-label="返回列表"
                className="text-muted-foreground hover:bg-accent hover:text-foreground rounded p-0.5 transition-colors"
              >
                <X className="size-3.5" />
              </button>
            )}
          </div>

          {!adding ? (
            <>
              <div className="scrollbar-sleek max-h-[220px] overflow-y-auto p-1.5">
                {snap.profiles.length === 0 ? (
                  <div className="text-muted-foreground px-2.5 py-3 text-center text-xs">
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
                        className={cn(
                          'flex w-full items-center gap-2 rounded-[8px] px-2.5 py-1.5 text-left transition-colors',
                          isCur
                            ? 'bg-[var(--onyx-selected)] text-foreground font-medium'
                            : 'text-foreground/80 hover:bg-[var(--onyx-selected)]/65 hover:text-foreground',
                        )}
                      >
                        <div className="min-w-0 flex-1">
                          <div className="truncate text-[12.5px]">{p.name}</div>
                          <div className="text-muted-foreground truncate font-mono text-[10.5px]">
                            {cleanHostUrl(p.baseUrl)}
                          </div>
                        </div>
                        {isCur && <Check className="size-3.5 shrink-0 text-[var(--claude)]" />}
                      </button>
                    )
                  })
                )}
              </div>
              <div className="border-border/70 border-t p-1.5">
                <button
                  type="button"
                  onClick={() => setAdding(true)}
                  className="text-muted-foreground hover:bg-[var(--onyx-selected)] hover:text-foreground flex w-full items-center gap-2 rounded-[8px] px-2.5 py-1.5 text-[12px] font-medium transition-colors"
                >
                  <Plus className="size-3.5" />
                  <span>连接其他服务器…</span>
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
                className="bg-card border-border/75 text-foreground placeholder:text-muted-foreground/65 focus:border-ring h-8 w-full rounded-lg border px-2.5 text-xs outline-none"
              />
              <input
                type="url"
                required
                value={url}
                onChange={(e) => setUrl(e.target.value)}
                placeholder="https://host:port"
                className="bg-card border-border/75 text-foreground placeholder:text-muted-foreground/65 focus:border-ring h-8 w-full rounded-lg border px-2.5 font-mono text-[11.5px] outline-none"
              />
              <input
                type="password"
                required
                value={token}
                onChange={(e) => setToken(e.target.value)}
                placeholder="Bearer Token"
                className="bg-card border-border/75 text-foreground placeholder:text-muted-foreground/65 focus:border-ring h-8 w-full rounded-lg border px-2.5 font-mono text-[11.5px] outline-none"
              />
              <button
                type="submit"
                disabled={connecting}
                className="bg-primary text-primary-foreground hover:bg-primary/90 h-8 w-full rounded-lg text-xs font-medium shadow-xs transition-colors disabled:opacity-50"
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
