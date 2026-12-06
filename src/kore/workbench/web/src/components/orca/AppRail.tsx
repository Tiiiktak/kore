import type { ReactNode } from 'react'
import {
  Columns2,
  Globe,
  LayoutGrid,
  PanelLeft,
  PanelRight,
  Search,
  Terminal,
} from 'lucide-react'
import { BrandMark } from '@/components/BrandMark'
import { Hint } from '@/components/Hint'
import { SettingsMenu } from '@/components/SettingsMenu'
import { openCommandPalette } from '@/components/CommandPalette'
import { useRosterCtx } from '@/lib/roster-context'
import { effectiveState, useSeenVersion } from '@/lib/seen'
import { paneStore, usePaneState } from '@/lib/pane/store'
import { setUi } from '@/lib/ui'
import { cn } from '@/lib/utils'

function RailButton({
  label,
  active,
  indicator,
  onClick,
  children,
}: {
  label: string
  active?: boolean
  indicator?: boolean
  onClick: () => void
  children: ReactNode
}) {
  return (
    <Hint label={label} side="right">
      <button
        type="button"
        onClick={onClick}
        aria-label={label}
        aria-pressed={active}
        className={cn(
          'relative flex size-8 items-center justify-center rounded-lg transition-colors',
          active
            ? 'bg-[var(--worktree-sidebar-accent)] text-foreground shadow-2xs'
            : 'text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)]/75 hover:text-foreground',
        )}
      >
        {indicator && active && (
          <span
            aria-hidden
            className="bg-foreground/80 absolute top-1.5 bottom-1.5 -left-[6px] w-[2.5px] rounded-r-full"
          />
        )}
        {children}
      </button>
    </Hint>
  )
}

export function AppRail() {
  const pane = usePaneState()
  useSeenVersion()
  const { roster, error, fetchedAt } = useRosterCtx()
  const visible = paneStore.visibleSessionKeys()

  const sessions = roster?.sessions || []
  const needsYou = sessions.some((s) => effectiveState(s, visible, fetchedAt) === 'waiting')
  const doneSomewhere = !needsYou && sessions.some((s) => effectiveState(s, visible, fetchedAt) === 'done')
  const version = roster?.version || ''
  const hasDegradedNodes = Boolean(
    roster?.stale || (roster?.unreachable_nodes && roster.unreachable_nodes.length > 0),
  )
  const healthDotCls = error
    ? 'bg-[var(--bad)]'
    : hasDegradedNodes
      ? 'bg-[var(--warn)]'
      : 'bg-[var(--ok)]'
  const healthHint = error
    ? `连接异常 · ${error}`
    : hasDegradedNodes
      ? `部分节点离线或数据过期${version ? ` · ${version}` : ''}`
      : version
        ? `版本与升级 · ${version}`
        : '版本与升级'
  const inOverview = pane.mainMode === 'overview'
  const leftVisible = !inOverview && pane.leftOpen
  const rightVisible = !inOverview && pane.rightOpen

  return (
    <aside
      aria-label="主导航栏"
      className="bg-[var(--worktree-sidebar)] border-[var(--worktree-sidebar-border)] flex w-[44px] shrink-0 flex-col items-center gap-1.5 border-r py-2.5 select-none"
    >
      {/* Top Kore brand anchor */}
      <Hint label="Kore 工作台" side="right">
        <button
          type="button"
          onClick={() => paneStore.setMainMode('workbench')}
          aria-label="Kore 工作台"
          className="hover:bg-[var(--worktree-sidebar-accent)]/75 mb-1 flex size-8 items-center justify-center rounded-lg transition-colors"
        >
          <BrandMark animate="hover" className="size-5 text-[var(--claude)]" />
        </button>
      </Hint>

      {/* Primary navigation modes & quick launchers */}
      <RailButton
        label="工作台 (Workbench)"
        active={pane.mainMode === 'workbench'}
        indicator
        onClick={() => paneStore.setMainMode('workbench')}
      >
        <Columns2 className="size-[17px]" />
      </RailButton>

      <RailButton
        label="集群总览 (Overview)"
        active={pane.mainMode === 'overview'}
        indicator
        onClick={() => paneStore.setMainMode('overview')}
      >
        <LayoutGrid className="size-[17px]" />
        {needsYou ? (
          <span
            className="kore-blink absolute top-1 right-1 size-2 rounded-full"
            style={{
              background: 'var(--st-waiting)',
              boxShadow: '0 0 0 2px var(--worktree-sidebar)',
            }}
            aria-label="有会话需要你回复"
          />
        ) : doneSomewhere ? (
          <span
            className="absolute top-1 right-1 size-2 rounded-full"
            style={{
              background: 'var(--st-done)',
              boxShadow: '0 0 0 2px var(--worktree-sidebar)',
            }}
            aria-label="有会话刚完成"
          />
        ) : null}
      </RailButton>

      <RailButton label="命令面板 (⌘K)" onClick={openCommandPalette}>
        <Search className="size-[17px]" />
      </RailButton>

      <RailButton
        label="新建浏览器标签"
        onClick={() => {
          paneStore.setMainMode('workbench')
          paneStore.openBrowser('')
        }}
      >
        <Globe className="size-[17px]" />
      </RailButton>

      <div className="flex-1" />

      {/* Bottom utility toggles & settings */}
      <div className="bg-[var(--worktree-sidebar-border)] mb-0.5 h-px w-5" />

      <RailButton
        label={leftVisible ? '隐藏左侧会话栏 (⌘B)' : '展开左侧会话栏 (⌘B)'}
        active={leftVisible}
        onClick={() => {
          if (inOverview) {
            paneStore.setMainMode('workbench')
            paneStore.setLeftOpen(true)
          } else {
            paneStore.toggleLeft()
          }
        }}
      >
        <PanelLeft className="size-[17px]" />
      </RailButton>

      <RailButton
        label={rightVisible ? '隐藏右侧检查器 (⌘\\)' : '展开右侧检查器 (⌘\\)'}
        active={rightVisible}
        onClick={() => {
          if (inOverview) {
            paneStore.setMainMode('workbench')
            paneStore.setRightOpen(true)
          } else {
            paneStore.toggleRight()
          }
        }}
      >
        <PanelRight className="size-[17px]" />
      </RailButton>

      <RailButton
        label={pane.floatingTermOpen ? '隐藏悬浮终端 (⌘J)' : '打开悬浮终端 (⌘J)'}
        active={pane.floatingTermOpen}
        onClick={() => paneStore.toggleFloatingTerm()}
      >
        <Terminal className="size-[17px]" />
      </RailButton>

      <SettingsMenu placement="rail" />

      <Hint label={healthHint} side="right">
        <button
          type="button"
          onClick={() => setUi({ system: true })}
          aria-label={healthHint}
          className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground flex h-6 w-8 items-center justify-center rounded-md text-[10px] font-medium tabular-nums transition-colors"
        >
          <span className={cn('size-1.5 rounded-full', healthDotCls)} aria-hidden />
        </button>
      </Hint>
    </aside>
  )
}
