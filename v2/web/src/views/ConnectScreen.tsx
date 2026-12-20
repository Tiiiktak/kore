import { useState, type FormEvent } from 'react'
import { ArrowRight, Eye, EyeOff, Link2, Loader2, Server, ShieldAlert, Trash2 } from 'lucide-react'
import { toast } from 'sonner'
import { BrandMark } from '@/components/icons/BrandMark'
import { parsePairingUri } from '@/core/pairing'
import { appStore, useAppStore } from '@/core/store'
import { formatRelTime } from '@/views/viewUtils'

export function ConnectScreen() {
  const { profiles, authError } = useAppStore()
  const [baseUrl, setBaseUrl] = useState(() => window.location.origin)
  const [token, setToken] = useState('')
  const [name, setName] = useState('')
  const [pairUri, setPairUri] = useState('')
  const [showToken, setShowToken] = useState(false)
  const [busy, setBusy] = useState(false)
  const [switchingId, setSwitchingId] = useState<string | null>(null)
  const [localError, setLocalError] = useState<string | null>(null)

  const sortedProfiles = [...profiles].sort((a, b) => b.lastUsedAt - a.lastUsedAt)
  const errorText = localError || authError

  async function handlePairUriConnect() {
    const parsed = parsePairingUri(pairUri)
    if (!parsed.ok) {
      setLocalError(parsed.error)
      return
    }
    setLocalError(null)
    setBusy(true)
    try {
      const res = await appStore.connectPairingUri(pairUri)
      if (!res.ok) setLocalError(res.error || '配对连接失败')
      else toast.success('已通过 kore://pair 连接到主机')
    } finally {
      setBusy(false)
    }
  }

  async function handleSubmit(e: FormEvent) {
    e.preventDefault()
    const trimmedUrl = baseUrl.trim().replace(/\/+$/, '')
    const trimmedToken = token.trim()
    if (!trimmedUrl) {
      setLocalError('请输入服务器地址')
      return
    }
    if (!trimmedToken) {
      setLocalError('请输入访问 Token')
      return
    }
    setLocalError(null)
    setBusy(true)
    try {
      const ok = await appStore.connectProfile(trimmedUrl, trimmedToken, name.trim() || undefined)
      if (!ok) {
        setLocalError('连接或鉴权失败，请检查服务器地址与 Bearer Token')
      } else {
        toast.success('已连接到 Kore 节点')
      }
    } catch (err) {
      setLocalError(err instanceof Error ? err.message : '无法连接目标服务器')
    } finally {
      setBusy(false)
    }
  }

  async function handleReconnect(id: string) {
    setLocalError(null)
    setSwitchingId(id)
    try {
      const ok = await appStore.switchProfile(id)
      if (!ok) setLocalError('该配置连接失败，可能 Token 已更新或节点离线')
    } finally {
      setSwitchingId(null)
    }
  }

  async function handleRemove(id: string, label: string) {
    await appStore.removeProfile(id)
    toast.success(`已移除配置 ${label}`)
  }

  return (
    <div className="relative flex min-h-dvh w-full items-center justify-center overflow-hidden bg-[var(--app-canvas)] p-4 text-foreground sm:p-6">
      <div className="relative w-full max-w-[440px] space-y-4">
        <div className="rounded-[20px] border border-border bg-popover p-6 text-popover-foreground shadow-2xl">
          <div className="mb-6 flex items-center gap-3.5">
            <div className="flex size-11 shrink-0 items-center justify-center rounded-xl border border-border bg-card">
              <BrandMark animate="hover" className="size-6 text-[var(--claude)]" />
            </div>
            <div className="min-w-0">
              <h1 className="text-lg leading-tight font-semibold tracking-tight text-foreground">
                Kore
              </h1>
              <p className="mt-0.5 text-xs text-muted-foreground">
                连接到您的多机终端与 Agent 工作台
              </p>
            </div>
          </div>

          {errorText && (
            <div className="mb-4 flex items-start gap-2 rounded-xl border border-[var(--bad)]/30 bg-[var(--bad-bg)] px-3 py-2 text-xs text-[var(--bad)]">
              <ShieldAlert className="mt-0.5 size-4 shrink-0" />
              <span className="break-words">{errorText}</span>
            </div>
          )}

          <div className="mb-4 rounded-xl border border-border/75 bg-background/60 p-2.5">
            <div className="mb-1.5 flex items-center gap-1.5 text-[11px] font-medium text-muted-foreground">
              <Link2 className="size-3 text-[var(--claude)]" />
              <span>快速配对 (kore://pair)</span>
            </div>
            <div className="flex items-center gap-1.5">
              <input
                type="text"
                value={pairUri}
                onChange={(e) => {
                  const val = e.target.value
                  setPairUri(val)
                  const parsed = parsePairingUri(val)
                  if (parsed.ok) {
                    setBaseUrl(parsed.baseUrl)
                    if (parsed.token) setToken(parsed.token)
                    if (parsed.label) setName(parsed.label)
                    setLocalError(null)
                  }
                }}
                placeholder="粘贴 kore://pair?... 配对 URI"
                className="h-8 min-w-0 flex-1 rounded-lg border border-border bg-card px-2.5 font-mono text-xs text-foreground placeholder:text-muted-foreground/65 outline-none focus:border-foreground/30"
              />
              <button
                type="button"
                disabled={busy || !pairUri.trim()}
                onClick={() => void handlePairUriConnect()}
                className="h-8 shrink-0 rounded-lg border border-border bg-card px-2.5 text-xs font-medium text-foreground transition-colors hover:bg-accent disabled:opacity-45 cursor-pointer"
              >
                配对
              </button>
            </div>
          </div>

          <form onSubmit={handleSubmit} className="space-y-3.5">
            <div>
              <label className="mb-1 block text-[11px] font-medium text-muted-foreground">
                服务器地址 (Server URL)
              </label>
              <input
                type="url"
                value={baseUrl}
                onChange={(e) => setBaseUrl(e.target.value)}
                placeholder="http://127.0.0.1:8198"
                autoComplete="url"
                className="h-9 w-full rounded-lg border border-border bg-background px-3 font-mono text-sm text-foreground placeholder:text-muted-foreground/70 outline-none transition-colors focus:border-foreground/30"
              />
            </div>

            <div>
              <label className="mb-1 block text-[11px] font-medium text-muted-foreground">
                访问令牌 (Bearer Token)
              </label>
              <div className="relative">
                <input
                  type={showToken ? 'text' : 'password'}
                  value={token}
                  onChange={(e) => setToken(e.target.value)}
                  placeholder="输入 Daemon Bearer Token"
                  autoComplete="current-password"
                  className="h-9 w-full rounded-lg border border-border bg-background pr-9 pl-3 font-mono text-sm text-foreground placeholder:text-muted-foreground/70 outline-none transition-colors focus:border-foreground/30"
                />
                <button
                  type="button"
                  onClick={() => setShowToken((v) => !v)}
                  aria-label={showToken ? '隐藏 Token' : '显示 Token'}
                  className="absolute top-1/2 right-2 -translate-y-1/2 p-1 text-muted-foreground hover:text-foreground cursor-pointer"
                >
                  {showToken ? <EyeOff className="size-4" /> : <Eye className="size-4" />}
                </button>
              </div>
            </div>

            <div>
              <label className="mb-1 block text-[11px] font-medium text-muted-foreground">
                配置名称 <span className="opacity-65">(可选)</span>
              </label>
              <input
                type="text"
                value={name}
                onChange={(e) => setName(e.target.value)}
                placeholder="例如：主工作站 / GPU 集群"
                className="h-9 w-full rounded-lg border border-border bg-background px-3 text-sm text-foreground placeholder:text-muted-foreground/70 outline-none transition-colors focus:border-foreground/30"
              />
            </div>

            <button
              type="submit"
              disabled={busy}
              className="mt-1 flex h-10 w-full items-center justify-center gap-2 rounded-lg bg-primary text-sm font-medium text-primary-foreground transition-opacity hover:opacity-90 active:scale-[0.99] disabled:opacity-60 cursor-pointer"
            >
              {busy ? (
                <>
                  <Loader2 className="size-4 animate-spin" />
                  <span>正在连接…</span>
                </>
              ) : (
                <>
                  <span>连接并保存</span>
                  <ArrowRight className="size-4" />
                </>
              )}
            </button>
          </form>
        </div>

        {sortedProfiles.length > 0 && (
          <div className="rounded-[20px] border border-border bg-popover p-4 text-popover-foreground shadow-xl">
            <div className="mb-2.5 flex items-center justify-between px-1">
              <span className="text-xs font-medium text-muted-foreground">已保存的服务器</span>
              <span className="text-[11px] text-muted-foreground">{sortedProfiles.length} 个</span>
            </div>
            <div className="scrollbar-sleek max-h-56 space-y-2 overflow-y-auto pr-0.5">
              {sortedProfiles.map((p) => {
                const isLoading = switchingId === p.id
                return (
                  <div
                    key={p.id}
                    className="group flex items-center gap-2.5 rounded-xl border border-border/75 bg-card px-3 py-2.5 transition-colors hover:border-foreground/20 hover:bg-accent/40"
                  >
                    <button
                      type="button"
                      disabled={isLoading || busy}
                      onClick={() => handleReconnect(p.id)}
                      className="flex min-w-0 flex-1 items-center gap-2.5 text-left disabled:opacity-60 cursor-pointer"
                    >
                      <div className="flex size-8 shrink-0 items-center justify-center rounded-lg border border-border bg-muted/50 text-foreground">
                        {isLoading ? (
                          <Loader2 className="size-4 animate-spin" />
                        ) : (
                          <Server className="size-4" />
                        )}
                      </div>
                      <div className="min-w-0 flex-1">
                        <div className="truncate text-xs font-medium text-foreground">
                          {p.name || p.baseUrl}
                        </div>
                        <div className="truncate font-mono text-[11px] text-muted-foreground">
                          {p.baseUrl} · {formatRelTime(Math.floor(p.lastUsedAt / 1000))}
                        </div>
                      </div>
                    </button>
                    <button
                      type="button"
                      onClick={() => handleRemove(p.id, p.name || p.baseUrl)}
                      aria-label="删除服务器配置"
                      className="rounded-lg p-1.5 text-muted-foreground transition-colors hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] cursor-pointer"
                    >
                      <Trash2 className="size-3.5" />
                    </button>
                  </div>
                )
              })}
            </div>
          </div>
        )}
      </div>
    </div>
  )
}
