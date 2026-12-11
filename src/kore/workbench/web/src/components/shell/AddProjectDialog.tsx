import { useEffect, useMemo, useState } from 'react'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { DirPicker } from '@/components/DirPicker'
import { buildNodes, emptyLabels, nodeName, nodeOrder } from '@/lib/kore'
import { projectsStore } from '@/lib/projects'
import type { Roster } from '@/lib/types'
import { cn } from '@/lib/utils'

export function AddProjectDialog({
  open,
  onOpenChange,
  roster,
}: {
  open: boolean
  onOpenChange: (v: boolean) => void
  roster: Roster | null
}) {
  const labels = roster?.labels || emptyLabels
  const nodes = useMemo(() => buildNodes(roster?.nodes || []), [roster])
  const ips = useMemo(
    () => Object.keys(nodes).sort((a, b) => (nodeOrder(a, nodes) < nodeOrder(b, nodes) ? -1 : 1)),
    [nodes],
  )

  const [node, setNode] = useState('')
  const [cwd, setCwd] = useState('~')
  const [alias, setAlias] = useState('')

  useEffect(() => {
    if (!open) return
    setNode(ips.find((i) => nodes[i]?.self) || ips[0] || '')
    setCwd('~')
    setAlias('')
  }, [open, ips, nodes])

  const submit = () => {
    if (!node || !cwd.trim()) return
    projectsStore.addProject(node, cwd.trim(), alias.trim() || undefined)
    projectsStore.setGroupMode('project')
    onOpenChange(false)
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-[440px]">
        <DialogHeader>
          <DialogTitle>添加项目</DialogTitle>
          <DialogDescription>
            选择一台机器和一个工作目录作为项目，后续可直接在项目下新建 Agent 或开启独立终端。
          </DialogDescription>
        </DialogHeader>

        <div className="flex min-w-0 flex-col gap-3.5 py-1">
          <div className="flex min-w-0 flex-col gap-1.5">
            <label className="text-muted-foreground text-[11.5px] font-medium">机器</label>
            <div className="scrollbar-sleek flex max-h-24 min-w-0 flex-wrap gap-1.5 overflow-y-auto">
              {ips.map((ip) => {
                const selected = ip === node
                const label = nodeName(ip, nodes, labels)
                return (
                  <button
                    key={ip}
                    type="button"
                    onClick={() => setNode(ip)}
                    className={cn(
                      'inline-flex max-w-full min-w-0 items-center gap-1.5 rounded-full border px-3 py-1 text-xs transition-all',
                      selected
                        ? 'border-transparent bg-foreground font-medium text-background shadow-xs'
                        : 'border-border/65 bg-foreground/[0.03] text-muted-foreground hover:border-foreground/20 hover:bg-foreground/[0.06] hover:text-foreground dark:border-white/[0.08] dark:bg-white/[0.035]',
                    )}
                  >
                    <span className="min-w-0 truncate">{label}</span>
                  </button>
                )
              })}
            </div>
          </div>

          <div className="flex min-w-0 flex-col gap-1.5">
            <label className="text-muted-foreground text-[11.5px] font-medium">项目目录</label>
            <DirPicker nodeIp={node} value={cwd} onChange={setCwd} />
          </div>

          <div className="flex min-w-0 flex-col gap-1.5">
            <label className="text-muted-foreground text-[11.5px] font-medium">显示别名（可选）</label>
            <Input
              value={alias}
              onChange={(e) => setAlias(e.target.value)}
              placeholder="默认取文件夹名，例如 danmi-aio"
              onKeyDown={(e) => {
                if (e.key === 'Enter') {
                  e.preventDefault()
                  submit()
                }
              }}
            />
          </div>
        </div>

        <DialogFooter>
          <Button variant="ghost" onClick={() => onOpenChange(false)}>
            取消
          </Button>
          <Button onClick={submit} disabled={!node || !cwd.trim()}>
            添加项目
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
