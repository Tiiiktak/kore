import { useState, type FormEvent } from 'react'
import { Check, Globe, Link2, Loader2, Pencil, Plus, Server, Trash2, X } from 'lucide-react'
import { toast } from 'sonner'
import { koreRpc } from '@/core/rpc'
import { appStore, useAppStore } from '@/core/store'
import type { ServerProfile } from '@/core/types'
import { cn, normalizeBaseUrl } from '@/core/utils'
import { formatRelTime } from '@/views/viewUtils'

export function SettingsHostsTab({ onOpenPair }: { onOpenPair?: () => void }) {
  const { profiles, activeProfileId, model } = useAppStore()
  const [adding, setAdding] = useState(false)
  const [mode, setMode] = useState<'direct' | 'relay'>('direct')
  const [name, setName] = useState('')
  const [baseUrl, setBaseUrl] = useState('')
  const [token, setToken] = useState('')
  const [relayUrl, setRelayUrl] = useState('')
  const [hostId, setHostId] = useState('')
  const [busyId, setBusyId] = useState<string | null>(null)
  const [editing, setEditing] = useState<ServerProfile | null>(null)

  const resetForm = () => {
    setName('')
    setBaseUrl('')
    setToken('')
    setRelayUrl('')
    setHostId('')
    setMode('direct')
    setAdding(false)
    setEditing(null)
  }

  const startEdit = (p: ServerProfile) => {
    setEditing(p)
    setAdding(true)
    setMode(p.relayUrl && p.hostId ? 'relay' : 'direct')
    setName(p.name)
    setBaseUrl(p.baseUrl)
    setToken(p.token)
    setRelayUrl(p.relayUrl || '')
    setHostId(p.hostId || '')
  }

  async function handleSubmit(e: FormEvent) {
    e.preventDefault()
    const isRelay = mode === 'relay'
    const targetBase = isRelay
      ? normalizeBaseUrl(relayUrl.replace(/^wss:/i, 'https:').replace(/^ws:/i, 'http:'))
      : normalizeBaseUrl(baseUrl)
    if (!targetBase) {
      toast.error(isRelay ? '请输入 Relay 地址' : '请输入服务器地址')
      return
    }
    if (isRelay && !hostId.trim()) {
      toast.error('Relay 模式需要填写目标 Host ID')
      return
    }
    if (!token.trim()) {
      toast.error('请输入访问令牌 (Token)')
      return
    }

    setBusyId('save')
    try {
      if (editing && editing.id !== activeProfileId) {
        await appStore.saveProfileOnly({
          ...editing,
          name: name.trim() || editing.name,
          baseUrl: targetBase,
          token: token.trim(),
          relayUrl: isRelay ? relayUrl.trim() : undefined,
          hostId: isRelay ? hostId.trim() : undefined,
        })
        toast.success('主机配置已更新')
        resetForm()
        return
      }

      const ok = await appStore.connectProfile(targetBase, token.trim(), name.trim() || undefined, {
        relayUrl: isRelay ? relayUrl.trim() : undefined,
        hostId: isRelay ? hostId.trim() : undefined,
        profileId: editing?.id,
      })
      if (ok) {
        toast.success(editing ? '主机配置已更新并重连' : '已连接并保存主机')
        resetForm()
      } else {
        toast.error(appStore.getSnapshot().authError || '连接失败，请检查地址与 Token')
      }
    } finally {
      setBusyId(null)
    }
  }

  async function handleSwitch(id: string) {
    if (id === activeProfileId) return
    setBusyId(id)
    try {
      const ok = await appStore.switchProfile(id)
      if (ok) toast.success('已切换主机')
      else toast.error(appStore.getSnapshot().authError || '切换主机失败')
    } finally {
      setBusyId(null)
    }
  }

  async function handleRemove(p: ServerProfile) {
    setBusyId(p.id)
    try {
      await appStore.removeProfile(p.id)
      toast.success(`已移除主机 ${p.name || p.baseUrl}`)
    } finally {
      setBusyId(null)
    }
  }

  async function handleRemoveFederated(id: string, label: string) {
    setBusyId(`fed:${id}`)
    try {
      await koreRpc.hostsRemove(id)
      toast.success(`已从联邦移除 ${label}`)
      void appStore.syncNow()
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '移除联邦主机失败')
    } finally {
      setBusyId(null)
    }
  }

  const sortedProfiles = [...profiles].sort((a, b) => b.lastUsedAt - a.lastUsedAt)

  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div>
          <h3 className="text-[11.5px] font-semibold tracking-wide text-muted-foreground">
            已保存主机配置 ({sortedProfiles.length})
          </h3>
          <p className="mt-0.5 text-xs text-muted-foreground/85">
            管理直连主机、Relay 穿透主机或通过 kore://pair 快速配对。
          </p>
        </div>
        <div className="flex items-center gap-1.5">
          {onOpenPair && (
            <button
              type="button"
              onClick={onOpenPair}
              className="inline-flex h-7.5 items-center gap-1.5 rounded-full border border-border bg-card px-3 text-xs font-medium text-foreground transition-colors hover:bg-accent cursor-pointer"
            >
              <Link2 className="size-3.5 text-[var(--claude)]" />
              <span>配对主机</span>
            </button>
          )}
          <button
            type="button"
            onClick={() => {
              if (adding) resetForm()
              else setAdding(true)
            }}
            className="inline-flex h-7.5 items-center gap-1 rounded-full bg-primary px-3 text-xs font-medium text-primary-foreground transition-opacity hover:opacity-90 cursor-pointer"
          >
            {adding ? <X className="size-3.5" /> : <Plus className="size-3.5" />}
            <span>{adding ? '取消' : '添加主机'}</span>
          </button>
        </div>
      </div>

      {adding && (
        <form
          onSubmit={handleSubmit}
          className="flex flex-col gap-2.5 rounded-2xl border border-border/75 bg-muted/35 p-3.5"
        >
          <div className="flex items-center justify-between gap-2">
            <span className="text-xs font-semibold text-foreground">
              {editing ? `编辑主机 · ${editing.name}` : '添加新主机'}
            </span>
            <div className="agy-onyx-well inline-flex items-center gap-0.5 rounded-full p-[2px]">
              {(['direct', 'relay'] as const).map((m) => (
                <button
                  key={m}
                  type="button"
                  onClick={() => setMode(m)}
                  className={cn(
                    'h-6 rounded-full px-2.5 text-[11px] font-medium transition-all cursor-pointer',
                    mode === m ? 'agy-onyx-key text-foreground' : 'text-muted-foreground hover:text-foreground',
                  )}
                >
                  {m === 'direct' ? '直连 HTTP/TLS' : 'Relay 穿透'}
                </button>
              ))}
            </div>
          </div>

          <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
            <input
              type="text"
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="主机名称（如 Studio / GPU-01）"
              className="h-8 rounded-lg border border-border bg-background px-2.5 text-xs text-foreground placeholder:text-muted-foreground/70 outline-none focus:border-foreground/30"
            />
            {mode === 'direct' ? (
              <input
                type="text"
                value={baseUrl}
                onChange={(e) => setBaseUrl(e.target.value)}
                placeholder="https://192.0.2.10:8198"
                className="h-8 rounded-lg border border-border bg-background px-2.5 font-mono text-xs text-foreground placeholder:text-muted-foreground/70 outline-none focus:border-foreground/30"
              />
            ) : (
              <input
                type="text"
                value={relayUrl}
                onChange={(e) => setRelayUrl(e.target.value)}
                placeholder="wss://relay.example.com"
                className="h-8 rounded-lg border border-border bg-background px-2.5 font-mono text-xs text-foreground placeholder:text-muted-foreground/70 outline-none focus:border-foreground/30"
              />
            )}
            {mode === 'relay' && (
              <input
                type="text"
                value={hostId}
                onChange={(e) => setHostId(e.target.value)}
                placeholder="Host ID（如 studio-1）"
                className="h-8 rounded-lg border border-border bg-background px-2.5 font-mono text-xs text-foreground placeholder:text-muted-foreground/70 outline-none focus:border-foreground/30"
              />
            )}
            <input
              type="password"
              value={token}
              onChange={(e) => setToken(e.target.value)}
              placeholder="Bearer Token / Relay Token"
              className={cn(
                'h-8 rounded-lg border border-border bg-background px-2.5 font-mono text-xs text-foreground placeholder:text-muted-foreground/70 outline-none focus:border-foreground/30',
                mode === 'direct' && 'sm:col-span-2',
              )}
            />
          </div>

          <div className="flex justify-end gap-2">
            <button
              type="button"
              onClick={resetForm}
              className="h-7.5 rounded-lg border border-border bg-card px-3 text-xs text-foreground hover:bg-accent cursor-pointer"
            >
              取消
            </button>
            <button
              type="submit"
              disabled={busyId !== null}
              className="inline-flex h-7.5 items-center gap-1.5 rounded-lg bg-primary px-3.5 text-xs font-medium text-primary-foreground hover:opacity-90 disabled:opacity-45 cursor-pointer"
            >
              {busyId === 'save' && <Loader2 className="size-3 animate-spin" />}
              <span>{editing ? '保存修改' : '连接并保存'}</span>
            </button>
          </div>
        </form>
      )}

      <div className="flex flex-col gap-1.5">
        {sortedProfiles.map((p) => {
          const isActive = p.id === activeProfileId
          const isRelay = Boolean(p.relayUrl && p.hostId)
          return (
            <div
              key={p.id}
              className={cn(
                'flex items-center gap-2.5 rounded-xl border px-3 py-2.5 transition-colors',
                isActive
                  ? 'border-foreground/25 bg-[var(--onyx-selected)]'
                  : 'border-border/65 bg-muted/25 hover:border-foreground/15',
              )}
            >
              <button
                type="button"
                disabled={busyId !== null}
                onClick={() => void handleSwitch(p.id)}
                className="flex min-w-0 flex-1 items-center gap-2.5 text-left cursor-pointer disabled:opacity-60"
              >
                <div className="flex size-8 shrink-0 items-center justify-center rounded-lg border border-border bg-card">
                  {busyId === p.id ? (
                    <Loader2 className="size-3.5 animate-spin text-[var(--claude)]" />
                  ) : isRelay ? (
                    <Globe className="size-3.5 text-[var(--info)]" />
                  ) : (
                    <Server className="size-3.5 text-foreground/80" />
                  )}
                </div>
                <div className="min-w-0 flex-1">
                  <div className="flex items-center gap-1.5">
                    <span className="truncate text-[13px] font-medium text-foreground">
                      {p.name || p.baseUrl}
                    </span>
                    {isActive && (
                      <span className="inline-flex items-center gap-0.5 rounded-full bg-[var(--ok-bg)] px-1.5 py-0.2 text-[10px] font-medium text-[var(--ok)]">
                        <Check className="size-2.5" />
                        当前
                      </span>
                    )}
                    {isRelay && (
                      <span className="rounded-full bg-[var(--info-bg)] px-1.5 py-0.2 font-mono text-[9.5px] text-[var(--info)]">
                        Relay
                      </span>
                    )}
                  </div>
                  <div className="mt-0.5 truncate font-mono text-[11px] text-muted-foreground">
                    {isRelay ? `${p.relayUrl} → ${p.hostId}` : p.baseUrl} ·{' '}
                    {formatRelTime(Math.floor(p.lastUsedAt / 1000))}
                  </div>
                </div>
              </button>

              <div className="flex shrink-0 items-center gap-0.5">
                <button
                  type="button"
                  onClick={() => startEdit(p)}
                  title="编辑主机配置"
                  aria-label={`编辑 ${p.name}`}
                  className="flex size-7 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-accent hover:text-foreground cursor-pointer"
                >
                  <Pencil className="size-3.5" />
                </button>
                <button
                  type="button"
                  disabled={busyId !== null}
                  onClick={() => void handleRemove(p)}
                  title="删除主机配置"
                  aria-label={`删除 ${p.name}`}
                  className="flex size-7 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] disabled:opacity-45 cursor-pointer"
                >
                  <Trash2 className="size-3.5" />
                </button>
              </div>
            </div>
          )
        })}
        {sortedProfiles.length === 0 && (
          <div className="rounded-xl border border-dashed border-border/75 py-6 text-center text-xs text-muted-foreground">
            暂无已保存主机配置
          </div>
        )}
      </div>

      {model.hosts.length > 0 && (
        <section className="flex flex-col gap-2 pt-1">
          <h3 className="text-[11.5px] font-semibold tracking-wide text-muted-foreground">
            当前守护进程联邦主机 ({model.hosts.length})
          </h3>
          <div className="divide-y divide-border/60 rounded-2xl border border-border/65 bg-muted/25 px-3.5 py-1">
            {model.hosts.map((h) => {
              const key = h.id || h.host_id || h.node_id || h.label
              const online =
                (h.node_id && h.node_id in model.hostReachability
                  ? model.hostReachability[h.node_id]
                  : h.host_id && h.host_id in model.hostReachability
                    ? model.hostReachability[h.host_id]
                    : h.online) !== false
              return (
                <div key={key} className="flex items-center gap-2.5 py-2.5 text-xs">
                  <span
                    className={cn(
                      'size-2 shrink-0 rounded-full',
                      online ? 'bg-[var(--ok)]' : 'bg-[var(--bad)]',
                    )}
                  />
                  <div className="min-w-0 flex-1">
                    <div className="truncate font-medium text-foreground">
                      {h.label || h.host_id || h.node_id}
                      {h.host_id && (
                        <span className="ml-1.5 font-mono text-[10.5px] font-normal text-muted-foreground">
                          {h.host_id}
                        </span>
                      )}
                    </div>
                    {h.endpoints.length > 0 && (
                      <div className="truncate font-mono text-[10.5px] text-muted-foreground">
                        {h.endpoints.join(' · ')}
                      </div>
                    )}
                  </div>
                  {h.id && (
                    <button
                      type="button"
                      disabled={busyId !== null}
                      onClick={() => void handleRemoveFederated(h.id!, h.label || h.id!)}
                      title="移除联邦主机"
                      aria-label={`移除联邦主机 ${h.label}`}
                      className="flex size-7 shrink-0 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] cursor-pointer"
                    >
                      <Trash2 className="size-3.5" />
                    </button>
                  )}
                </div>
              )
            })}
          </div>
        </section>
      )}
    </div>
  )
}
