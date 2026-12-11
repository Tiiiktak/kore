import { useEffect, useMemo, useState } from 'react'
import { Terminal } from 'lucide-react'
import { toast } from 'sonner'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { apiGet, kPost } from '@/lib/api'
import { buildNodes, emptyLabels, nodeName, nodeOrder } from '@/lib/kore'
import type { Roster } from '@/lib/types'
import { cn } from '@/lib/utils'

interface Unmanaged {
  name: string
  cwd?: string
  windows?: number
  attached?: boolean
  adoptable?: boolean
  why?: string
}

// Adopt an existing (unprefixed) tmux session on a machine — rename it into the kore prefix.
// Nothing inside the session is touched. GET /api/kore/unmanaged → list, POST adopt per pick.
export function AdoptDialog({
  open,
  onOpenChange,
  roster,
  onAdopted,
}: {
  open: boolean
  onOpenChange: (v: boolean) => void
  roster: Roster | null
  onAdopted: () => void
}) {
  const prefix = roster?.prefix || 'kore-'
  const labels = roster?.labels || emptyLabels
  const nodes = useMemo(() => buildNodes(roster?.nodes || []), [roster])
  const ips = useMemo(() => Object.keys(nodes).sort((a, b) => (nodeOrder(a, nodes) < nodeOrder(b, nodes) ? -1 : 1)), [nodes])
  const [node, setNode] = useState('')
  const [list, setList] = useState<Unmanaged[]>([])
  const [err, setErr] = useState('')
  const [loading, setLoading] = useState(false)
  const [busyName, setBusyName] = useState('')

  useEffect(() => {
    if (open) setNode('')
  }, [open])
  useEffect(() => {
    if (open && !node && ips.length) setNode(ips.find((i) => nodes[i]?.self) || ips[0])
  }, [open, node, ips, nodes])

  useEffect(() => {
    if (!open || !node) return
    let alive = true
    setLoading(true)
    setErr('')
    setList([])
    apiGet<{ ok: boolean; sessions: Unmanaged[]; error?: string }>('/api/kore/unmanaged?node_ip=' + encodeURIComponent(node))
      .then((d) => {
        if (!alive) return
        if (!d.ok) throw new Error(d.error || '读取失败')
        setList(d.sessions || [])
      })
      .catch((e) => alive && setErr((e as Error).message))
      .finally(() => alive && setLoading(false))
    return () => {
      alive = false
    }
  }, [open, node])

  const adopt = async (name: string) => {
    setBusyName(name)
    try {
      await kPost('adopt', { node_ip: node, name })
      toast('已接管', { description: `${name} → ${prefix}${name}` })
      setList((l) => l.filter((x) => x.name !== name))
      setTimeout(onAdopted, 1500)
    } catch (e) {
      toast.error('接管失败', { description: (e as Error).message })
    } finally {
      setBusyName('')
    }
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-[468px]">
        <DialogHeader>
          <DialogTitle>接管已有会话</DialogTitle>
          <DialogDescription>将未带 {prefix} 前缀的 tmux 会话纳入管理，仅重命名会话，不影响内部进程。</DialogDescription>
        </DialogHeader>

        {/* Unified rounded pill machine selector */}
        <div className="flex flex-col gap-1.5">
          <span className="text-[11.5px] font-medium text-muted-foreground">机器</span>
          {ips.length === 0 ? (
            <div className="rounded-xl border border-dashed border-border/70 px-3 py-2 text-xs text-muted-foreground">
              暂无可用机器
            </div>
          ) : (
            <div className="scrollbar-sleek flex max-h-24 flex-wrap gap-1.5 overflow-y-auto">
              {ips.map((ip) => {
                const selected = ip === node
                const info = nodes[ip]
                const label = nodeName(ip, nodes, labels)
                return (
                  <button
                    key={ip}
                    type="button"
                    onClick={() => setNode(ip)}
                    className={cn(
                      'inline-flex items-center gap-1.5 rounded-full border px-3 py-1 text-xs transition-all',
                      selected
                        ? 'border-transparent bg-foreground font-medium text-background shadow-xs'
                        : 'border-border/65 bg-foreground/[0.03] text-muted-foreground hover:border-foreground/20 hover:bg-foreground/[0.06] hover:text-foreground dark:border-white/[0.08] dark:bg-white/[0.035]',
                    )}
                    title={`${label} (${ip})`}
                  >
                    <span>{label}</span>
                    {info?.self && label !== '本机' && (
                      <span
                        className={cn(
                          'rounded-full px-1.5 text-[10px]',
                          selected ? 'bg-background/20 text-background' : 'bg-foreground/[0.06] text-muted-foreground',
                        )}
                      >
                        本机
                      </span>
                    )}
                  </button>
                )
              })}
            </div>
          )}
        </div>

        {/* Unmanaged sessions list */}
        <div className="scrollbar-sleek flex max-h-[42vh] flex-col gap-1.5 overflow-y-auto">
          {loading && (
            <div className="rounded-xl border border-dashed border-border/60 py-7 text-center text-xs text-muted-foreground">
              正在扫描 tmux 会话…
            </div>
          )}
          {err && (
            <div className="rounded-xl border border-[var(--bad)]/25 bg-[var(--bad)]/[0.05] px-3.5 py-4 text-center text-xs text-[var(--bad)]">
              {err}
            </div>
          )}
          {!loading && !err && list.length === 0 && (
            <div className="rounded-xl border border-dashed border-border/60 py-7 text-center text-xs text-muted-foreground">
              这台机器上没有未纳管的 tmux 会话
            </div>
          )}
          {list.map((u) => (
            <div
              key={u.name}
              className="flex items-center gap-3 rounded-xl border border-border/55 bg-foreground/[0.02] px-3.5 py-2.5 transition-colors hover:bg-foreground/[0.045] dark:border-white/[0.07] dark:bg-white/[0.025]"
            >
              <div className="flex size-8 shrink-0 items-center justify-center rounded-lg bg-foreground/[0.05] text-muted-foreground dark:bg-white/[0.06]">
                <Terminal className="size-3.5" />
              </div>
              <div className="min-w-0 flex-1">
                <div className="truncate font-mono text-[13px] font-medium text-foreground">{u.name}</div>
                <div className="mt-0.5 truncate text-[11px] text-muted-foreground">
                  {[u.windows ? `${u.windows} 窗口` : '', u.attached ? '已连接' : '', u.cwd].filter(Boolean).join(' · ')}
                  {u.adoptable === false && u.why ? ` · ${u.why}` : ''}
                </div>
              </div>
              <Button
                size="sm"
                variant="outline"
                disabled={!!busyName || u.adoptable === false}
                title={u.adoptable === false ? u.why : undefined}
                onClick={() => adopt(u.name)}
                className={cn('shrink-0', busyName === u.name && 'opacity-60')}
              >
                {busyName === u.name ? '接管中…' : '接管'}
              </Button>
            </div>
          ))}
        </div>
      </DialogContent>
    </Dialog>
  )
}
