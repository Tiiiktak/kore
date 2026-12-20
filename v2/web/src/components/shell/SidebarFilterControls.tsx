import { useEffect, useRef, useState } from 'react'
import { FolderPlus, Server, X } from 'lucide-react'
import { toast } from 'sonner'
import { appStore } from '@/core/store'
import { useI18n } from '@/core/useI18n'
import type { HostNode } from '@/core/types'
import { cn } from '@/core/utils'
import { nodeDotColor } from '@/components/shell/helpers'

export function SidebarFilterControls({
  groupBy,
  nodeFilter,
  nodes,
  unreachable,
  totalSessions,
  defaultNodeIp,
  activityBadge = 0,
}: {
  groupBy: 'workspace' | 'activity' | 'project' | 'node'
  nodeFilter: string | null
  nodes: HostNode[]
  unreachable: Set<string>
  totalSessions: number
  defaultNodeIp: string
  activityBadge?: number
}) {
  const { t } = useI18n()
  const [nodeMenuOpen, setNodeMenuOpen] = useState(false)
  const [addProjOpen, setAddProjOpen] = useState(false)
  const [addProjPath, setAddProjPath] = useState('~')
  const [addProjNode, setAddProjNode] = useState('')
  const nodeMenuRef = useRef<HTMLDivElement>(null)
  const multiHost = nodes.length > 1

  useEffect(() => {
    if (!nodeMenuOpen) return
    const onDown = (e: MouseEvent) => {
      if (nodeMenuRef.current && !nodeMenuRef.current.contains(e.target as Node)) setNodeMenuOpen(false)
    }
    window.addEventListener('mousedown', onDown)
    return () => window.removeEventListener('mousedown', onDown)
  }, [nodeMenuOpen])

  const handleAddProject = (e: React.FormEvent) => {
    e.preventDefault()
    const path = addProjPath.trim()
    if (!path) return
    appStore.togglePinProject(addProjNode || defaultNodeIp, path)
    if (groupBy !== 'project') appStore.setPrefs({ sidebarGroupBy: 'project' })
    setAddProjOpen(false)
    setAddProjPath('~')
    toast.success(t('sidebar.pinnedToast'))
  }

  return (
    <>
      <div className="flex items-center justify-between gap-1 pt-0.5">
        <div
          role="group"
          aria-label={t('sidebar.groupByAria')}
          className="inline-flex h-[26px] items-center rounded-full bg-foreground/[0.055] p-[2px] text-[11.5px] ring-1 ring-foreground/[0.06] dark:bg-white/[0.055] dark:ring-white/[0.07]"
        >
          {(['workspace', 'activity', 'project'] as const).map((mode) => {
            const active = groupBy === mode || (mode === 'project' && groupBy === 'node')
            return (
              <button
                key={mode}
                type="button"
                aria-pressed={active}
                onClick={() => appStore.setPrefs({ sidebarGroupBy: mode })}
                className={cn(
                  'inline-flex h-[22px] items-center gap-1 rounded-full px-2 transition-all duration-150 cursor-pointer',
                  active
                    ? 'bg-background text-foreground font-medium shadow-[0_1px_2px_rgba(0,0,0,0.12)] dark:bg-white/[0.13] dark:text-zinc-50 dark:shadow-[0_1px_3px_rgba(0,0,0,0.35)]'
                    : 'text-muted-foreground/80 hover:text-foreground',
                )}
              >
                <span>
                  {mode === 'workspace'
                    ? t('sidebar.modeWorkspace')
                    : mode === 'activity'
                      ? t('sidebar.modeActivity')
                      : t('sidebar.modeProject')}
                </span>
                {mode === 'activity' && activityBadge > 0 && (
                  <span className="size-1.5 rounded-full bg-[var(--st-waiting)]" aria-hidden />
                )}
              </button>
            )
          })}
        </div>

        <div className="flex items-center gap-0.5">
          {multiHost && (
            <div ref={nodeMenuRef} className="relative">
              <button
                type="button"
                aria-label={t('sidebar.filterByNode')}
                onClick={() => setNodeMenuOpen((v) => !v)}
                className={cn(
                  'hover:bg-[var(--onyx-selected)] inline-flex h-6.5 max-w-[84px] items-center gap-1 rounded-[7px] px-1.5 text-[11px] transition-colors cursor-pointer',
                  nodeFilter
                    ? 'bg-[var(--onyx-selected)] text-foreground font-medium'
                    : 'text-muted-foreground hover:text-foreground',
                )}
              >
                {nodeFilter ? (
                  <span className="size-1.5 shrink-0 rounded-full" style={{ background: nodeDotColor(nodeFilter) }} aria-hidden />
                ) : (
                  <Server className="size-3 shrink-0 opacity-70" />
                )}
                <span className="truncate">{nodeFilter ? appStore.nodeLabel(nodeFilter) : t('sidebar.allNodes')}</span>
              </button>

              {nodeMenuOpen && (
                <div className="border-border bg-popover text-popover-foreground absolute top-[calc(100%+4px)] right-0 z-40 w-44 rounded-xl border p-1 shadow-lg">
                  <button
                    type="button"
                    onClick={() => { appStore.setNodeFilter(null); setNodeMenuOpen(false) }}
                    className={cn(
                      'flex w-full items-center gap-2 rounded-lg px-2 py-1.5 text-left text-xs transition-colors cursor-pointer',
                      !nodeFilter ? 'bg-[var(--onyx-selected)] text-foreground font-medium' : 'text-muted-foreground hover:bg-accent hover:text-foreground',
                    )}
                  >
                    <span>{t('sidebar.allNodes')} ({totalSessions})</span>
                  </button>
                  <div className="bg-border/70 my-1 h-px" />
                  {nodes.map((n, idx) => (
                    <button
                      key={n.node_ip}
                      type="button"
                      onClick={() => { appStore.setNodeFilter(n.node_ip); setNodeMenuOpen(false) }}
                      className={cn(
                        'flex w-full items-center gap-2 rounded-lg px-2 py-1.5 text-left text-xs transition-colors cursor-pointer',
                        nodeFilter === n.node_ip ? 'bg-[var(--onyx-selected)] text-foreground font-medium' : 'text-foreground/80 hover:bg-accent hover:text-foreground',
                      )}
                    >
                      <span
                        className="size-2 shrink-0 rounded-full"
                        style={{ background: unreachable.has(n.node_ip) ? 'var(--bad)' : nodeDotColor(n.node_ip, idx) }}
                        aria-hidden
                      />
                      <span className="truncate">{appStore.nodeLabel(n.node_ip)}</span>
                    </button>
                  ))}
                </div>
              )}
            </div>
          )}

          <button
            type="button"
            aria-label={t('sidebar.addProject')}
            title={t('sidebar.addProject')}
            onClick={() => { setAddProjNode(nodeFilter || defaultNodeIp); setAddProjOpen((v) => !v) }}
            className="text-muted-foreground hover:bg-[var(--onyx-selected)] hover:text-foreground flex size-6.5 items-center justify-center rounded-full transition-colors cursor-pointer"
          >
            <FolderPlus className="size-3.5" />
          </button>
        </div>
      </div>

      {addProjOpen && (
        <form onSubmit={handleAddProject} className="border-border bg-popover flex flex-col gap-1.5 rounded-xl border p-2 shadow-md">
          <div className="text-muted-foreground flex items-center justify-between text-[11px] font-medium">
            <span>{t('sidebar.pinProjectTitle')}</span>
            <button type="button" onClick={() => setAddProjOpen(false)} className="hover:text-foreground rounded p-0.5 cursor-pointer">
              <X className="size-3" />
            </button>
          </div>
          {multiHost && (
            <select
              value={addProjNode}
              onChange={(e) => setAddProjNode(e.target.value)}
              aria-label={t('sidebar.selectNode')}
              className="bg-card border-border/75 text-foreground h-7 rounded-md border px-2 text-[11.5px] outline-none"
            >
              {nodes.map((n) => (
                <option key={n.node_ip} value={n.node_ip}>{appStore.nodeLabel(n.node_ip)}</option>
              ))}
            </select>
          )}
          <div className="flex items-center gap-1">
            <input
              value={addProjPath}
              onChange={(e) => setAddProjPath(e.target.value)}
              placeholder="/path/to/project"
              className="bg-card border-border/75 text-foreground focus:border-ring h-7 min-w-0 flex-1 rounded-md border px-2 font-mono text-[11.5px] outline-none"
            />
            <button type="submit" className="bg-primary text-primary-foreground hover:bg-primary/90 h-7 shrink-0 rounded-md px-2.5 text-[11.5px] font-medium cursor-pointer">
              {t('sidebar.add')}
            </button>
          </div>
        </form>
      )}
    </>
  )
}
