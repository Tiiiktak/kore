import { useEffect, useState } from 'react'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { apiGet } from '@/lib/api'
import { CopyLine } from '@/components/CopyLine'

interface JoinInfo {
  ok: boolean
  server: string
  install: string
  command: string
  enabled: boolean
  clients: Array<{ node_ip: string; hostname: string; online: boolean; last_seen_s: number; sessions: number }>
}

// "Add a machine": read-only instructions. Shows the exact `kore client` line to run on the
// other machine so it registers as a worker, plus the current clients and their health.
export function AddMachineDialog({ open, onOpenChange }: { open: boolean; onOpenChange: (v: boolean) => void }) {
  const [info, setInfo] = useState<JoinInfo | null>(null)
  const [err, setErr] = useState('')
  useEffect(() => {
    if (!open) return
    setErr('')
    apiGet<JoinInfo>('/api/join')
      .then(setInfo)
      .catch((e) => setErr((e as Error).message))
  }, [open])

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-[520px]">
        <DialogHeader>
          <DialogTitle>添加机器</DialogTitle>
          <DialogDescription>在另一台机器上运行下面这行，它就会作为 client 加入（不改任何现有 session）。</DialogDescription>
        </DialogHeader>
        {err && <div className="text-bad text-sm">{err}</div>}
        {info && (
          <div className="flex min-w-0 flex-col gap-3">
            {info.enabled && info.command ? (
              <>
                {/* install + join in one paste; the launcher's full path, because a fresh
                    install's bin dir is not on this shell's PATH yet */}
                <CopyLine
                  label="在新机器上运行（安装并加入）"
                  text={`${info.install} && "$HOME/.local/bin/kore" ${info.command.replace(/^kore /, '')}`}
                />
                <CopyLine label="已装过 kore？只需加入" text={info.command} />
              </>
            ) : (
              <>
                <div className="text-muted-foreground rounded-xl border border-border/60 bg-foreground/[0.03] px-3.5 py-2.5 text-xs dark:border-white/[0.08] dark:bg-white/[0.035]">
                  服务端未配置 agent token（<span className="font-mono">KORE_AGENT_TOKEN</span>），暂时无法加入新机器。
                </div>
                <CopyLine label="安装 kore" text={info.install} />
              </>
            )}
            <div>
              <div className="text-muted-foreground mb-1.5 text-[11.5px] font-medium">已加入的机器</div>
              {info.clients.length === 0 && (
                <div className="rounded-xl border border-dashed border-border/60 py-4 text-center text-xs text-muted-foreground">
                  还没有 client 机器加入
                </div>
              )}
              <div className="flex flex-col gap-1.5">
                {info.clients.map((c) => (
                  <div
                    key={c.node_ip}
                    className="flex min-w-0 items-center gap-2.5 rounded-xl border border-border/55 bg-foreground/[0.02] px-3 py-2 text-xs dark:border-white/[0.07] dark:bg-white/[0.025]"
                  >
                    <span className="size-1.5 shrink-0 rounded-full" style={{ background: c.online ? 'var(--ok)' : 'var(--muted-foreground)' }} />
                    <span className="shrink-0 font-medium text-foreground">{c.hostname || c.node_ip}</span>
                    <span className="text-muted-foreground min-w-0 truncate font-mono text-[11px]">{c.node_ip}</span>
                    <span className="text-muted-foreground ml-auto shrink-0 whitespace-nowrap text-[11px]">
                      {c.online ? `${c.sessions} 个会话` : `${c.last_seen_s}s 前离线`}
                    </span>
                  </div>
                ))}
              </div>
            </div>
          </div>
        )}
      </DialogContent>
    </Dialog>
  )
}
