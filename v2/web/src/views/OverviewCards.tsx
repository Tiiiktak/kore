import { Cpu, FolderOpen, HardDrive, MemoryStick, Plus, Server } from 'lucide-react'
import { ProgramIcon } from '@/components/icons/ProgramIcon'
import { STATE_TAG, StatusDot, isSignalState } from '@/components/icons/StatusDot'
import type { BlockRuntimeMeta } from '@/core/objectModel'
import { appStore } from '@/core/store'
import type { ActivityRecord, HostNode, NodeMetrics, SessionBlock, SessionState } from '@/core/types'
import { cn } from '@/core/utils'

export type StFilter = '' | 'waiting' | 'busy' | 'done' | 'dormant' | 'exited'

export const STATE_LABEL: Record<string, string> = {
  waiting: '等待中',
  busy: '运行中',
  done: '刚完成',
  idle: '空闲',
  dormant: '休眠',
  exited: '已退出',
  error: '异常',
  dead: '已退出',
}

export const ST_TILES: Array<{
  st: Exclude<StFilter, ''>
  label: string
  tone: string
  optional?: boolean
}> = [
  { st: 'waiting', label: '等待中', tone: 'text-[var(--st-waiting,var(--warn))]' },
  { st: 'busy', label: '运行中', tone: 'text-[var(--st-busy,var(--ok))]' },
  { st: 'done', label: '刚完成', tone: 'text-[var(--st-done,var(--info))]' },
  { st: 'dormant', label: '休眠', tone: 'text-muted-foreground', optional: true },
  { st: 'exited', label: '已退出', tone: 'text-[var(--bad)]', optional: true },
]

const NODE_SELF_COLOR = '#d77757'
const NODE_PALETTE = ['#0969da', '#8250df', '#1a7f37', '#bf3989', '#0e7c86', '#9a6700', '#cf222e']

export function nodeColor(ip: string, self?: boolean): string {
  if (self) return NODE_SELF_COLOR
  let h = 0
  for (const c of String(ip)) h = (h * 31 + c.charCodeAt(0)) >>> 0
  return NODE_PALETTE[h % NODE_PALETTE.length]
}

export function stateRank(st?: string): number {
  switch (st) {
    case 'waiting': return 0
    case 'exited':
    case 'dead': return 1
    case 'busy': return 2
    case 'done': return 3
    case 'dormant': return 4
    default: return 5
  }
}

export function activityStateToSession(st?: string): SessionState | undefined {
  switch (st) {
    case 'blocked': return 'waiting'
    case 'working': return 'busy'
    case 'done': return 'done'
    case 'error': return 'exited'
    default: return undefined
  }
}

export function toVisualState(st: SessionState): string {
  return st === 'exited' ? 'dead' : st
}

export function fmtRelativeAge(sinceSec?: number): string {
  if (!sinceSec) return ''
  const delta = Math.max(0, Math.floor(Date.now() / 1000 - sinceSec))
  if (delta < 60) return 'now'
  if (delta < 3600) return `${Math.floor(delta / 60)}m`
  if (delta < 86400) return `${Math.floor(delta / 3600)}h`
  return `${Math.floor(delta / 86400)}d`
}

function fmtGbFromKb(kb?: number): string {
  if (!kb || kb <= 0) return '0G'
  const gb = kb / (1024 * 1024)
  return gb >= 100 ? `${Math.round(gb)}G` : `${gb.toFixed(1)}G`
}

export interface MetricItem {
  key: 'cpu' | 'mem' | 'disk' | 'gpu'
  label: string
  value: string
  sub?: string
  detail?: string
  pct: number
  level: 0 | 1 | 2
}

export function computeMetrics(sys?: NodeMetrics): MetricItem[] {
  if (!sys) return []
  const items: MetricItem[] = []
  if (sys.load1 != null) {
    const ratio = sys.cpus ? sys.load1 / sys.cpus : 0
    const pct = Math.max(2, Math.min(100, Math.round(ratio * 100)))
    items.push({
      key: 'cpu',
      label: 'CPU',
      value: sys.load1.toFixed(1),
      sub: sys.cpus ? `/${sys.cpus}` : undefined,
      detail: sys.cpus ? `${sys.cpus} 核 · load ${sys.load1.toFixed(2)}` : undefined,
      pct,
      level: ratio >= 1.5 ? 2 : ratio >= 1 ? 1 : 0,
    })
  }
  if (sys.mem_total_kb) {
    const usedKb = Math.max(0, sys.mem_total_kb - (sys.mem_avail_kb ?? 0))
    const pct = Math.max(0, Math.min(100, Math.round((100 * usedKb) / sys.mem_total_kb)))
    items.push({
      key: 'mem',
      label: '内存',
      value: `${pct}%`,
      detail: `${fmtGbFromKb(usedKb)}/${fmtGbFromKb(sys.mem_total_kb)}`,
      pct,
      level: pct >= 90 ? 2 : pct >= 75 ? 1 : 0,
    })
  }
  if (sys.disk_total_kb) {
    const usedKb = Math.max(0, sys.disk_used_kb ?? 0)
    const pct = Math.max(0, Math.min(100, Math.round((100 * usedKb) / sys.disk_total_kb)))
    items.push({
      key: 'disk',
      label: '磁盘',
      value: `${pct}%`,
      detail: `${fmtGbFromKb(usedKb)}/${fmtGbFromKb(sys.disk_total_kb)}`,
      pct,
      level: pct >= 90 ? 2 : pct >= 75 ? 1 : 0,
    })
  }
  if (sys.gpus && sys.gpus.length > 0) {
    const avg = Math.round(sys.gpus.reduce((a, g) => a + g.util, 0) / sys.gpus.length)
    items.push({
      key: 'gpu',
      label: 'GPU',
      value: `${avg}%`,
      sub: `×${sys.gpus.length}`,
      pct: Math.max(0, Math.min(100, avg)),
      level: avg >= 90 ? 2 : avg >= 75 ? 1 : 0,
    })
  }
  return items
}

const LEVEL_TONE = ['', 'text-[var(--warn)]', 'text-[var(--bad)]'] as const
const LEVEL_BAR = ['bg-[var(--ok)]', 'bg-[var(--warn)]', 'bg-[var(--bad)]'] as const

export function HostTelemetryCard({
  node,
  color,
  metrics,
  sessionCount,
  online,
  active,
  version,
  onSelect,
  onNewTerm,
  onBrowseFiles,
}: {
  node: HostNode
  color: string
  metrics?: NodeMetrics
  sessionCount: number
  online: boolean
  active: boolean
  version?: string
  onSelect: () => void
  onNewTerm: () => void
  onBrowseFiles: () => void
}) {
  const ip = node.node_ip
  const label = appStore.nodeLabel(ip)
  const host = (node.hostname || '').split('.')[0]
  const items = computeMetrics(metrics)
  const rawVer = metrics?.kore_version || version || ''
  const verTag = rawVer ? `v${rawVer.replace(/^v/, '')}` : ''

  return (
    <div
      className={cn(
        'flex flex-col gap-2.5 rounded-[14px] border bg-card p-3 transition-colors',
        active ? 'border-foreground/30 ring-1 ring-foreground/15' : 'border-border/75 hover:border-foreground/20',
      )}
    >
      <div className="flex items-center gap-2">
        <button
          type="button"
          onClick={onSelect}
          className="flex min-w-0 flex-1 items-center gap-2 text-left cursor-pointer"
        >
          <span
            className="size-2 shrink-0 rounded-full"
            style={{ background: online ? color : 'var(--bad)' }}
            aria-hidden
          />
          <span className="truncate text-[13.5px] font-semibold tracking-tight text-foreground">
            {label}
          </span>
          <span
            className="shrink-0 rounded-full px-1.5 py-0.2 text-[10px] font-medium text-foreground"
            style={{ background: `color-mix(in srgb, ${color} 20%, transparent)` }}
          >
            {node.self ? '主节点' : '远端'}
          </span>
          {!online && (
            <span className="shrink-0 rounded-full bg-[var(--bad-bg)] px-1.5 py-0.2 text-[10px] font-medium text-[var(--bad)]">
              离线
            </span>
          )}
        </button>

        <div className="flex shrink-0 items-center gap-1">
          {verTag && (
            <span className="hidden rounded-full bg-foreground/[0.06] px-1.5 py-0.5 font-mono text-[10px] text-muted-foreground sm:inline">
              {verTag}
            </span>
          )}
          <span className="font-mono text-[11px] tabular-nums text-muted-foreground">{sessionCount} 会话</span>
          {online && (
            <>
              <button
                type="button"
                onClick={onBrowseFiles}
                title={`浏览 ${label} 文件`}
                aria-label={`浏览 ${label} 文件`}
                className="inline-flex size-6 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-accent hover:text-foreground cursor-pointer"
              >
                <FolderOpen className="size-3.5" />
              </button>
              <button
                type="button"
                onClick={onNewTerm}
                title={`在 ${label} 新建终端`}
                aria-label={`在 ${label} 新建终端`}
                className="inline-flex size-6 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-accent hover:text-foreground cursor-pointer"
              >
                <Plus className="size-3.5" />
              </button>
            </>
          )}
        </div>
      </div>

      {items.length > 0 ? (
        <div className="grid grid-cols-3 gap-2">
          {items.slice(0, 3).map((it) => {
            const Icon = it.key === 'cpu' ? Cpu : it.key === 'mem' ? MemoryStick : HardDrive
            return (
              <div
                key={it.key}
                title={it.detail || `${it.label} ${it.value}`}
                className="flex flex-col gap-1 rounded-lg border border-border/60 bg-muted/35 px-2 py-1.5"
              >
                <div className="flex items-center justify-between gap-1 text-[10.5px]">
                  <span className="inline-flex items-center gap-1 text-muted-foreground">
                    <Icon className="size-3 opacity-75" />
                    <span>{it.label}</span>
                  </span>
                  <span className="font-mono font-semibold tabular-nums">
                    <span className={cn('text-foreground', LEVEL_TONE[it.level])}>{it.value}</span>
                    {it.sub && <span className="font-normal text-muted-foreground">{it.sub}</span>}
                  </span>
                </div>
                <div className="h-1 w-full overflow-hidden rounded-full bg-foreground/[0.08]">
                  <div
                    className={cn('h-full rounded-full transition-[width] duration-300', LEVEL_BAR[it.level])}
                    style={{ width: `${Math.max(4, Math.min(100, it.pct))}%` }}
                  />
                </div>
                {it.detail && (
                  <div className="truncate font-mono text-[9.5px] text-muted-foreground/80">
                    {it.detail}
                  </div>
                )}
              </div>
            )
          })}
        </div>
      ) : (
        <div className="flex items-center justify-between gap-2 text-[11px] text-muted-foreground/75">
          <span className="truncate font-mono">
            {[host && host !== label ? host : '', ip].filter(Boolean).join(' · ') || 'v2.1 Daemon'}
          </span>
          <span>{online ? '正在采样系统遥测…' : '主机不可达'}</span>
        </div>
      )}
    </div>
  )
}

export function GroupHeader({
  node,
  color,
  metrics,
  count,
  online,
  onNewTerm,
  onBrowseFiles,
}: {
  node?: HostNode
  color: string
  metrics?: NodeMetrics
  count: number
  online: boolean
  onNewTerm: () => void
  onBrowseFiles: () => void
}) {
  const ip = node?.node_ip || ''
  const label = appStore.nodeLabel(ip)
  const host = (node?.hostname || '').split('.')[0]
  const items = computeMetrics(metrics)

  return (
    <div className="col-span-full flex flex-wrap items-center gap-2 overflow-hidden px-1 pt-2.5 pb-1 text-[12px] text-muted-foreground first:pt-0.5">
      <span
        className="size-2 shrink-0 rounded-full"
        style={{ background: online ? color : 'var(--bad)' }}
      />
      <Server className="size-3.5 shrink-0 opacity-75" />
      <span
        className="shrink-0 rounded px-1.5 py-0.5 text-[11px] font-semibold text-foreground"
        style={{ background: `color-mix(in srgb, ${color} 22%, transparent)` }}
      >
        {node?.self ? '主节点' : '远端节点'}
      </span>
      <span className="shrink-0 font-semibold whitespace-nowrap text-foreground">{label}</span>
      {host && host !== label && <span className="hidden min-w-0 truncate sm:inline">{host}</span>}
      {ip && <span className="hidden shrink-0 font-mono text-[11px] md:inline">{ip}</span>}
      {!online && (
        <span className="rounded-full bg-[var(--bad-bg)] px-1.5 py-0.5 text-[10px] font-medium text-[var(--bad)]">
          离线
        </span>
      )}
      {items.length > 0 && (
        <div className="hidden shrink-0 items-center gap-1 sm:flex">
          {items.map((it) => (
            <span
              key={it.label}
              title={it.detail}
              className="inline-flex items-center gap-1 rounded bg-muted/70 px-1.5 py-0.5 text-[11px]"
            >
              <span className="text-muted-foreground">{it.label}</span>
              <span className="tabular-nums">
                <span className={LEVEL_TONE[it.level]}>{it.value}</span>
                {it.sub && <span className="text-muted-foreground">{it.sub}</span>}
              </span>
            </span>
          ))}
        </div>
      )}
      <div className="ml-auto flex shrink-0 items-center gap-1.5">
        <span className="tabular-nums text-[11.5px]">{count} 个</span>
        {online && (
          <>
            <button
              type="button"
              onClick={onBrowseFiles}
              title={`浏览 ${label} 文件`}
              className="inline-flex size-6 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-accent hover:text-foreground cursor-pointer"
            >
              <FolderOpen className="size-3.5" />
            </button>
            <button
              type="button"
              onClick={onNewTerm}
              title={`在 ${label} 新建终端`}
              className="inline-flex size-6 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-accent hover:text-foreground cursor-pointer"
            >
              <Plus className="size-3.5" />
            </button>
          </>
        )}
      </div>
    </div>
  )
}

export function OverviewSessionCard({
  s,
  st,
  activity,
  blockMeta,
  onOpen,
}: {
  s: SessionBlock
  st: SessionState
  activity?: ActivityRecord
  blockMeta?: BlockRuntimeMeta
  onOpen: (s: SessionBlock) => void
}) {
  const title = blockMeta?.title?.trim() || appStore.sessionTitle(s)
  const prog =
    blockMeta?.primaryStatus?.effective_app ||
    blockMeta?.primaryStatus?.app ||
    activity?.app ||
    s.detected_provider ||
    s.provider ||
    s.fg_process ||
    'shell'
  const cwd = (blockMeta?.pwd || s.live_cwd || s.cwd || '~').trim() || '~'
  const firstPrompt = (s.first_prompt || '').trim()
  const rawSummary = (s.summary || '')
    .split('\n')
    .map((l) => l.replace(/\s+$/, ''))
    .filter((l) => l.trim())
    .join('\n')
  const liveParts: string[] = []
  const metaProgress = blockMeta?.primaryStatus?.progress ?? blockMeta?.progress?.progress
  if (typeof metaProgress === 'number') liveParts.push(`${Math.round(metaProgress)}%`)
  if (blockMeta?.primaryStatus?.title) liveParts.push(blockMeta.primaryStatus.title)
  if (blockMeta?.primaryStatus?.msg) liveParts.push(blockMeta.primaryStatus.msg)
  if (liveParts.length === 0 && activity) {
    if (typeof activity.progress === 'number') liveParts.push(`${Math.round(activity.progress)}%`)
    if (activity.title) liveParts.push(activity.title)
    if (activity.msg) liveParts.push(activity.msg)
  }
  const previewBody =
    liveParts.join(' · ') ||
    (firstPrompt && firstPrompt !== title ? firstPrompt : '') ||
    rawSummary
  const visualSt = toVisualState(st)
  const statusTagCls = STATE_TAG[visualSt] || 'text-muted-foreground bg-muted/80'
  const isAcp = (s.command || '').toLowerCase().includes('acp') || prog.toLowerCase().includes('acp')

  return (
    <div
      role="button"
      tabIndex={0}
      title={`${title} · ${cwd} (${s.name})`}
      onClick={() => onOpen(s)}
      onKeyDown={(e) => {
        if (e.target === e.currentTarget && (e.key === 'Enter' || e.key === ' ')) {
          e.preventDefault()
          onOpen(s)
        }
      }}
      className="group relative flex h-[144px] cursor-pointer flex-col rounded-[14px] border border-border/75 bg-card p-3.5 text-left transition-colors hover:border-foreground/20 hover:bg-accent/35"
    >
      <div className="flex items-center gap-2">
        <span className="relative flex shrink-0 items-center justify-center">
          <ProgramIcon program={prog} size="sm" />
          {(isSignalState(visualSt) || visualSt === 'dormant') && (
            <span
              data-state={visualSt}
              className="absolute -right-0.5 -bottom-0.5 flex items-center justify-center rounded-full bg-card p-[1px]"
            >
              <StatusDot state={visualSt} className="size-1.5" />
            </span>
          )}
        </span>
        <span className="min-w-0 flex-1 truncate text-[14px] font-semibold tracking-tight text-foreground">
          {title}
        </span>
        <span className={cn('shrink-0 rounded-full px-2 py-0.5 text-[11px] whitespace-nowrap', statusTagCls)}>
          {STATE_LABEL[st] || st}
        </span>
      </div>

      {previewBody ? (
        <div className="mt-2 min-h-0 flex-1">
          <div className="line-clamp-3 text-[12px] leading-[1.48] break-words whitespace-pre-wrap text-muted-foreground">
            {previewBody}
          </div>
        </div>
      ) : (
        <div className="mt-2 flex-1 truncate font-mono text-[11.5px] text-muted-foreground/55">
          {cwd}
        </div>
      )}

      <div className="mt-1.5 flex items-center gap-1.5 text-[10.5px] text-muted-foreground/85">
        <span className="shrink-0 font-medium text-muted-foreground">
          {isAcp ? 'ACP Bridge' : 'Native PTY'}
        </span>
        {!s.writable && (
          <span className="shrink-0 rounded border border-border/80 px-1 py-0 text-[10px] text-muted-foreground">
            只读
          </span>
        )}
        <span
          title={cwd}
          className="ml-auto min-w-0 max-w-[68%] shrink-0 truncate pl-1 font-mono text-[10px] text-muted-foreground/65"
        >
          {cwd}
        </span>
      </div>
    </div>
  )
}
