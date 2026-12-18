import { useState, type FormEvent } from 'react'
import { ArrowRight, Eye, EyeOff, Loader2, Server, ShieldAlert, Trash2 } from 'lucide-react'
import { toast } from 'sonner'
import { BrandMark } from '@/components/icons/BrandMark'
import { appStore, useAppStore } from '@/core/store'
import { formatRelTime } from '@/views/viewUtils'

export function ConnectScreen() {
  const { profiles, authError } = useAppStore()
  const [baseUrl, setBaseUrl] = useState(() => window.location.origin)
  const [token, setToken] = useState('')
  const [name, setName] = useState('')
  const [showToken, setShowToken] = useState(false)
  const [busy, setBusy] = useState(false)
  const [switchingId, setSwitchingId] = useState<string | null>(null)
  const [localError, setLocalError] = useState<string | null>(null)

  const sortedProfiles = [...profiles].sort((a, b) => b.lastUsedAt - a.lastUsedAt)
  const errorText = localError || authError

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
    <div className="min-h-dvh w-full bg-[var(--bg-canvas)] text-[var(--text)] flex items-center justify-center p-4 sm:p-6 relative overflow-hidden">
      <div
        className="pointer-events-none absolute -top-40 left-1/2 -translate-x-1/2 w-[560px] h-[320px] rounded-full opacity-20 blur-3xl"
        style={{ background: 'radial-gradient(circle, var(--brand), transparent 70%)' }}
      />

      <div className="relative w-full max-w-[440px] space-y-4">
        <div className="rounded-2xl border border-[var(--border)] bg-[var(--bg-elevated)] p-6 shadow-2xl">
          <div className="flex items-center gap-3.5 mb-6">
            <div className="w-11 h-11 rounded-xl bg-[var(--bg-canvas)] border border-[var(--border)] flex items-center justify-center shrink-0">
              <BrandMark animate="hover" className="w-6 h-6 text-[var(--brand)]" />
            </div>
            <div className="min-w-0">
              <h1 className="text-lg font-semibold tracking-tight leading-tight">Kore</h1>
              <p className="text-xs text-[var(--text-muted)] mt-0.5">
                连接到您的多机终端与 Agent 工作台
              </p>
            </div>
          </div>

          {errorText && (
            <div className="mb-4 flex items-start gap-2 rounded-lg border border-[var(--bad)]/40 bg-[var(--bad)]/10 px-3 py-2 text-xs text-[var(--bad)]">
              <ShieldAlert className="w-4 h-4 shrink-0 mt-0.5" />
              <span className="break-words">{errorText}</span>
            </div>
          )}

          <form onSubmit={handleSubmit} className="space-y-3.5">
            <div>
              <label className="block text-[11px] font-medium text-[var(--text-muted)] mb-1">
                服务器地址 (Server URL)
              </label>
              <input
                type="url"
                value={baseUrl}
                onChange={(e) => setBaseUrl(e.target.value)}
                placeholder="http://127.0.0.1:8198"
                autoComplete="url"
                className="w-full h-9 rounded-lg border border-[var(--border)] bg-[var(--bg-canvas)] px-3 text-sm outline-none focus:border-[var(--brand)] transition-colors font-mono"
              />
            </div>

            <div>
              <label className="block text-[11px] font-medium text-[var(--text-muted)] mb-1">
                访问令牌 (Bearer Token)
              </label>
              <div className="relative">
                <input
                  type={showToken ? 'text' : 'password'}
                  value={token}
                  onChange={(e) => setToken(e.target.value)}
                  placeholder="输入 Daemon Bearer Token"
                  autoComplete="current-password"
                  className="w-full h-9 rounded-lg border border-[var(--border)] bg-[var(--bg-canvas)] pl-3 pr-9 text-sm outline-none focus:border-[var(--brand)] transition-colors font-mono"
                />
                <button
                  type="button"
                  onClick={() => setShowToken((v) => !v)}
                  aria-label={showToken ? '隐藏 Token' : '显示 Token'}
                  className="absolute right-2 top-1/2 -translate-y-1/2 p-1 text-[var(--text-muted)] hover:text-[var(--text)]"
                >
                  {showToken ? <EyeOff className="w-4 h-4" /> : <Eye className="w-4 h-4" />}
                </button>
              </div>
            </div>

            <div>
              <label className="block text-[11px] font-medium text-[var(--text-muted)] mb-1">
                配置名称 <span className="opacity-60">(可选)</span>
              </label>
              <input
                type="text"
                value={name}
                onChange={(e) => setName(e.target.value)}
                placeholder="例如：主工作站 / GPU 集群"
                className="w-full h-9 rounded-lg border border-[var(--border)] bg-[var(--bg-canvas)] px-3 text-sm outline-none focus:border-[var(--brand)] transition-colors"
              />
            </div>

            <button
              type="submit"
              disabled={busy}
              className="w-full h-10 mt-1 rounded-lg bg-[var(--brand)] hover:brightness-110 active:scale-[0.99] disabled:opacity-60 text-white text-sm font-medium flex items-center justify-center gap-2 transition cursor-pointer"
            >
              {busy ? (
                <>
                  <Loader2 className="w-4 h-4 animate-spin" />
                  <span>正在连接…</span>
                </>
              ) : (
                <>
                  <span>连接并保存</span>
                  <ArrowRight className="w-4 h-4" />
                </>
              )}
            </button>
          </form>
        </div>

        {sortedProfiles.length > 0 && (
          <div className="rounded-2xl border border-[var(--border)] bg-[var(--bg-elevated)] p-4">
            <div className="flex items-center justify-between mb-2.5 px-1">
              <span className="text-xs font-medium text-[var(--text-muted)]">已保存的服务器</span>
              <span className="text-[11px] text-[var(--text-muted)]">{sortedProfiles.length} 个</span>
            </div>
            <div className="space-y-2 max-h-56 overflow-y-auto pr-0.5">
              {sortedProfiles.map((p) => {
                const isLoading = switchingId === p.id
                return (
                  <div
                    key={p.id}
                    className="group flex items-center gap-2.5 rounded-xl border border-[var(--border)] bg-[var(--bg-canvas)] px-3 py-2.5 hover:border-[var(--brand)]/50 transition-colors"
                  >
                    <button
                      type="button"
                      disabled={isLoading || busy}
                      onClick={() => handleReconnect(p.id)}
                      className="flex-1 min-w-0 flex items-center gap-2.5 text-left cursor-pointer disabled:opacity-60"
                    >
                      <div className="w-8 h-8 rounded-lg bg-[var(--bg-elevated)] border border-[var(--border)] flex items-center justify-center shrink-0 text-[var(--brand)]">
                        {isLoading ? (
                          <Loader2 className="w-4 h-4 animate-spin" />
                        ) : (
                          <Server className="w-4 h-4" />
                        )}
                      </div>
                      <div className="min-w-0 flex-1">
                        <div className="text-xs font-medium truncate">{p.name || p.baseUrl}</div>
                        <div className="text-[11px] text-[var(--text-muted)] truncate font-mono">
                          {p.baseUrl} · {formatRelTime(Math.floor(p.lastUsedAt / 1000))}
                        </div>
                      </div>
                    </button>
                    <button
                      type="button"
                      onClick={() => handleRemove(p.id, p.name || p.baseUrl)}
                      aria-label="删除服务器配置"
                      className="p-1.5 rounded-lg text-[var(--text-muted)] hover:text-[var(--bad)] hover:bg-[var(--bg-hover)] transition-colors cursor-pointer"
                    >
                      <Trash2 className="w-3.5 h-3.5" />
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
