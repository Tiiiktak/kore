import { useMemo, useState } from 'react'
import {
  Folder,
  Loader2,
  MessageSquare,
  Pin,
  RotateCw,
  Terminal,
} from 'lucide-react'
import { toast } from 'sonner'
import { Hint } from '@/components/Hint'
import { StatusDot } from '@/components/StatusDot'
import { ShareMenu } from '@/components/wm/ShareMenu'
import { kPtyPromote } from '@/lib/api'
import { buildNodes, emptyLabels, nodeName } from '@/lib/kore'
import { paneStore } from '@/lib/pane/store'
import type { ChatPaneTab, TerminalPaneTab } from '@/lib/pane/types'
import { projectBaseName } from '@/lib/projects'
import { useRosterCtx } from '@/lib/roster-context'
import { effectiveState, useSeenVersion } from '@/lib/seen'
import { cn } from '@/lib/utils'

function providerDisplay(provider?: string): string {
  const p = (provider || 'shell').toLowerCase()
  if (p === 'claude') return 'Claude'
  if (p === 'agy' || p === 'antigravity') return 'AGY'
  if (p === 'codex') return 'Codex'
  return 'Shell'
}

function runtimeDisplay(runtime?: string): string {
  if (runtime === 'native-pty') return 'Native PTY'
  if (runtime === 'structured') return '原生对话'
  return 'tmux'
}

function stateDisplay(st?: string): string {
  switch (st) {
    case 'busy':
      return '运行中'
    case 'waiting':
      return '等待确认'
    case 'done':
      return '刚完成'
    case 'dead':
      return '已结束'
    default:
      return '空闲'
  }
}

export function SessionContextBar({
  groupId,
  tab,
  onReloadTerminal,
}: {
  groupId: string
  tab: ChatPaneTab | TerminalPaneTab
  onReloadTerminal?: (tabId: string) => void
}) {
  useSeenVersion()
  const { roster, fetchedAt, refresh } = useRosterCtx()
  const [promoting, setPromoting] = useState(false)

  const labels = roster?.labels || emptyLabels
  const nodes = useMemo(() => buildNodes(roster?.nodes || []), [roster])
  const session = roster?.sessions?.find(
    (s) => s.node_ip === tab.node_ip && s.name === tab.name,
  )

  const visible = paneStore.visibleSessionKeys()
  const st = session ? effectiveState(session, visible, fetchedAt) : undefined
  const runtime = session?.runtime || tab.runtime || 'tmux'
  const provider = session?.provider || tab.provider || 'shell'
  const isStructured = runtime === 'structured'
  const isEphemeral =
    tab.kind === 'terminal' && Boolean(tab.ephemeral ?? session?.ephemeral)
  const canToggleMode = !isStructured && provider !== 'shell' && !isEphemeral

  const nodeLabel = nodeName(tab.node_ip, nodes, labels) || tab.node || tab.node_ip
  const nodeColor = nodes[tab.node_ip]?.color
  const cwd = session?.live_cwd || session?.cwd || tab.cwd || ''
  const projName = cwd ? projectBaseName(cwd) : ''
  const isDarkTermSurface = tab.kind === 'terminal'

  const handlePromote = async () => {
    if (promoting) return
    setPromoting(true)
    try {
      await kPtyPromote(tab.node_ip, tab.name)
      paneStore.updateTab(tab.id, { ephemeral: false })
      refresh()
      setTimeout(refresh, 1000)
      toast('已固定到侧栏', { description: `${tab.label || tab.name} · 现为持久终端` })
    } catch (e) {
      toast.error('固定失败', { description: (e as Error).message })
    } finally {
      setPromoting(false)
    }
  }

  const openProjectFiles = () => {
    if (!cwd || !cwd.startsWith('/')) return
    paneStore.openFiles(
      { node_ip: tab.node_ip, root: cwd, path: cwd, nodeName: nodeLabel },
      { groupId, split: 'right' },
    )
  }

  return (
    <div
      data-session-context-bar=""
      className={cn(
        'flex h-[34px] shrink-0 items-center justify-between gap-2 px-3 text-[12px] select-none',
        isDarkTermSurface
          ? 'border-b border-white/[0.06] bg-[#141418] text-zinc-300 dark:bg-[#070708]'
          : 'border-b border-border/55 bg-chat-canvas text-muted-foreground',
      )}
    >
      {/* Left: Machine · Project Folder · Agent/Terminal & Runtime Status */}
      <div className="flex min-w-0 items-center gap-1.5 overflow-hidden">
        {/* Machine */}
        <span
          className={cn(
            'inline-flex shrink-0 items-center gap-1.5 rounded-md px-1.5 py-0.5 text-[11.5px]',
            isDarkTermSurface ? 'bg-white/[0.05] text-zinc-200' : 'bg-foreground/[0.045] text-foreground/85',
          )}
          title={`${nodeLabel} (${tab.node_ip})`}
        >
          {nodeColor && (
            <span
              className="size-1.5 shrink-0 rounded-full"
              style={{ background: nodeColor }}
              aria-hidden
            />
          )}
          <span className="max-w-[90px] truncate">{nodeLabel}</span>
        </span>

        {/* Project folder */}
        {projName && (
          <Hint label={cwd ? `项目路径: ${cwd}（点击右侧浏览文件）` : projName} side="bottom">
            <button
              type="button"
              onClick={openProjectFiles}
              disabled={!cwd.startsWith('/')}
              className={cn(
                'inline-flex min-w-0 max-w-[160px] items-center gap-1 rounded-md px-1.5 py-0.5 font-mono text-[11.5px] transition-colors',
                isDarkTermSurface
                  ? 'text-zinc-300 hover:bg-white/[0.06] hover:text-zinc-100 disabled:hover:bg-transparent'
                  : 'text-foreground/80 hover:bg-foreground/[0.05] hover:text-foreground disabled:hover:bg-transparent',
              )}
            >
              <Folder className="size-3 shrink-0 opacity-70" />
              <span className="truncate">{projName}</span>
            </button>
          </Hint>
        )}

        <span className="opacity-30" aria-hidden>
          ·
        </span>

        {/* Type + Runtime + Live Status */}
        <span className="flex min-w-0 items-center gap-1.5 truncate text-[11.5px]">
          {isEphemeral ? (
            <span className="inline-flex shrink-0 items-center gap-1 rounded-full bg-emerald-500/15 px-2 py-0.5 text-[11px] font-medium text-emerald-400">
              <Terminal className="size-3" />
              临时终端 · {runtimeDisplay(runtime)}
            </span>
          ) : (
            <>
              {st && <StatusDot state={st} className="size-1.5 shrink-0" />}
              <span
                className={cn(
                  'shrink-0 font-medium',
                  isDarkTermSurface ? 'text-zinc-200' : 'text-foreground/90',
                )}
              >
                {providerDisplay(provider)}
              </span>
              <span className="hidden opacity-60 sm:inline">· {runtimeDisplay(runtime)}</span>
              {st && provider !== 'shell' && (
                <span className="hidden opacity-70 md:inline">· {stateDisplay(st)}</span>
              )}
            </>
          )}
        </span>
      </div>

      {/* Right: Dedicated Chat <-> Terminal switch (completely detached from top tab strip!) */}
      <div className="flex shrink-0 items-center gap-1.5">
        {isEphemeral && runtime === 'native-pty' && (
          <Hint label="转为持久终端并固定到左侧栏（关闭标签不再销毁）" side="bottom">
            <button
              type="button"
              disabled={promoting}
              onClick={() => void handlePromote()}
              className="inline-flex h-6 items-center gap-1 rounded-md border border-white/12 bg-white/[0.06] px-2 text-[11.5px] font-medium text-zinc-100 transition-colors hover:bg-white/[0.12] disabled:opacity-50"
            >
              {promoting ? (
                <Loader2 className="size-3 animate-spin" />
              ) : (
                <Pin className="size-3" />
              )}
              <span>固定到侧栏</span>
            </button>
          </Hint>
        )}

        {canToggleMode && (
          <div
            role="group"
            aria-label="切换对话或终端视图"
            data-session-mode-switch=""
            className={cn(
              'inline-flex h-[24px] items-center rounded-[7px] p-0.5 text-[11.5px]',
              isDarkTermSurface
                ? 'border border-white/[0.08] bg-white/[0.05]'
                : 'agy-onyx-well',
            )}
          >
            <button
              type="button"
              aria-pressed={tab.kind === 'chat'}
              onClick={() => paneStore.setTabMode(tab.id, 'chat')}
              className={cn(
                'inline-flex h-[18px] items-center gap-1 rounded-[5px] px-2 transition-colors',
                tab.kind === 'chat'
                  ? 'agy-onyx-key text-foreground font-medium'
                  : isDarkTermSurface
                    ? 'text-zinc-400 hover:text-zinc-100'
                    : 'text-muted-foreground hover:text-foreground',
              )}
            >
              <MessageSquare className="size-3 text-[var(--claude)]" />
              <span>对话</span>
            </button>
            <button
              type="button"
              aria-pressed={tab.kind === 'terminal'}
              onClick={() => paneStore.setTabMode(tab.id, 'terminal')}
              className={cn(
                'inline-flex h-[18px] items-center gap-1 rounded-[5px] px-2 transition-colors',
                tab.kind === 'terminal'
                  ? 'bg-white/[0.14] text-zinc-50 font-medium shadow-2xs'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              <Terminal className="size-3" />
              <span>终端</span>
            </button>
          </div>
        )}

        {tab.kind === 'terminal' && (
          <>
            {!isEphemeral && <ShareMenu nodeIp={tab.node_ip} name={tab.name} />}
            <Hint label="重连终端" side="bottom">
              <button
                type="button"
                onClick={() => onReloadTerminal?.(tab.id)}
                aria-label="重连终端"
                className="flex size-6 items-center justify-center rounded-md text-zinc-400 transition-colors hover:bg-white/[0.08] hover:text-zinc-100"
              >
                <RotateCw className="size-3.5" />
              </button>
            </Hint>
          </>
        )}
      </div>
    </div>
  )
}
