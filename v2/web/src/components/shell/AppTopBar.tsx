import {
  ArrowLeft,
  ArrowRight,
  Columns2,
  LayoutGrid,
  PanelLeftClose,
  PanelLeftOpen,
  Rows2,
  Search,
  Server,
  Settings,
} from 'lucide-react'
import { appStore, useAppStore } from '@/core/store'
import { ServerProfileMenu } from '@/components/shell/ServerProfileMenu'
import { basenameOf } from '@/components/shell/helpers'

export function AppTopBar({
  mobile,
  onOpenPalette,
  onOpenHosts,
  onOpenSettings,
}: {
  mobile: boolean
  onOpenPalette: () => void
  onOpenHosts: () => void
  onOpenSettings: () => void
}) {
  const snap = useAppStore()
  const activeWs = snap.workspaces.find((w) => w.id === snap.activeWorkspaceId)
  const focusedTab = activeWs ? activeWs.panes[activeWs.focusedPaneId] : undefined
  const activeNodeIp =
    (focusedTab && 'node_ip' in focusedTab && focusedTab.node_ip) || activeWs?.node_ip || ''
  const activeCwd =
    (focusedTab && focusedTab.kind === 'terminal' && focusedTab.cwd) ||
    (focusedTab && focusedTab.kind === 'files' && focusedTab.path) ||
    activeWs?.cwd ||
    ''

  const wsBadge =
    snap.wsState === 'open'
      ? {
          dot: 'bg-[var(--ok)]',
          text: snap.rttMs != null ? `${Math.round(snap.rttMs)}ms` : '在线',
          cls: 'text-[var(--ok)] border-[var(--ok)]/25 bg-[var(--ok)]/8',
        }
      : snap.wsState === 'connecting' || snap.wsState === 'reconnecting'
        ? {
            dot: 'bg-[var(--warn)] animate-pulse',
            text: '重连中',
            cls: 'text-[var(--warn)] border-[var(--warn)]/30 bg-[var(--warn)]/10',
          }
        : {
            dot: 'bg-[var(--bad)]',
            text: '离线',
            cls: 'text-[var(--bad)] border-[var(--bad)]/30 bg-[var(--bad)]/10',
          }

  return (
    <header className="relative z-30 flex h-[42px] shrink-0 items-center justify-between gap-2 border-b border-[var(--border)] bg-[var(--bg-rail)] px-2.5 text-[12px] text-[var(--text)] select-none">
      {/* Left: sidebar toggle, brand + profile switcher, history arrows */}
      <div className="flex min-w-0 items-center gap-1.5">
        {!mobile && (
          <button
            type="button"
            onClick={() => appStore.toggleSidebar()}
            title={snap.sidebarCollapsed ? '展开侧边栏 (⌘B)' : '收起侧边栏 (⌘B)'}
            className="flex h-7 w-7 items-center justify-center rounded-md text-[var(--text-muted)] transition-colors hover:bg-[var(--bg-hover)] hover:text-[var(--text)]"
          >
            {snap.sidebarCollapsed ? (
              <PanelLeftOpen className="size-3.5" />
            ) : (
              <PanelLeftClose className="size-3.5" />
            )}
          </button>
        )}

        <ServerProfileMenu />

        {!mobile && (
          <div className="ml-0.5 flex items-center gap-0.5">
            <button
              type="button"
              disabled={!snap.canGoBack}
              onClick={() => appStore.navigateBack()}
              title="后退 (Alt+←)"
              className="flex h-6 w-6 items-center justify-center rounded text-[var(--text-muted)] transition-colors hover:bg-[var(--bg-hover)] hover:text-[var(--text)] disabled:opacity-30"
            >
              <ArrowLeft className="size-3.5" />
            </button>
            <button
              type="button"
              disabled={!snap.canGoForward}
              onClick={() => appStore.navigateForward()}
              title="前进 (Alt+→)"
              className="flex h-6 w-6 items-center justify-center rounded text-[var(--text-muted)] transition-colors hover:bg-[var(--bg-hover)] hover:text-[var(--text)] disabled:opacity-30"
            >
              <ArrowRight className="size-3.5" />
            </button>
          </div>
        )}
      </div>

      {/* Center: active workspace breadcrumb + quick splits */}
      {!mobile && (
        <div className="flex min-w-0 items-center gap-2">
          {snap.mainView === 'overview' ? (
            <div className="flex items-center gap-1.5 rounded-md bg-[var(--bg-elevated)] px-2.5 py-1 text-[11.5px] font-medium">
              <LayoutGrid className="size-3.5 text-[var(--brand)]" />
              <span>Overview</span>
            </div>
          ) : activeWs ? (
            <div className="flex min-w-0 items-center gap-1.5">
              <div className="flex min-w-0 items-center gap-1.5 rounded-md border border-[var(--border)] bg-[var(--bg-canvas)]/70 px-2.5 py-0.5 text-[11.5px]">
                <span className="max-w-[180px] truncate font-medium">
                  {activeWs.title || basenameOf(activeCwd || activeWs.cwd)}
                </span>
                {activeNodeIp && (
                  <>
                    <span className="text-[var(--text-muted)]/50">/</span>
                    <span className="max-w-[110px] truncate font-mono text-[11px] text-[var(--text-muted)]">
                      {appStore.nodeLabel(activeNodeIp)}
                    </span>
                  </>
                )}
              </div>
              <button
                type="button"
                onClick={() =>
                  void appStore.launchTerminal({
                    node_ip: activeNodeIp || undefined,
                    cwd: activeCwd || undefined,
                    split: 'right',
                  })
                }
                title="向右分屏 (⌘\)"
                className="flex h-6 items-center rounded-md px-1.5 text-[var(--text-muted)] transition-colors hover:bg-[var(--bg-hover)] hover:text-[var(--text)]"
              >
                <Columns2 className="size-3.5" />
              </button>
              <button
                type="button"
                onClick={() =>
                  void appStore.launchTerminal({
                    node_ip: activeNodeIp || undefined,
                    cwd: activeCwd || undefined,
                    split: 'down',
                  })
                }
                title="向下分屏 (⌘⇧\)"
                className="flex h-6 items-center rounded-md px-1.5 text-[var(--text-muted)] transition-colors hover:bg-[var(--bg-hover)] hover:text-[var(--text)]"
              >
                <Rows2 className="size-3.5" />
              </button>
            </div>
          ) : (
            <span className="text-[11.5px] text-[var(--text-muted)]">Workspace</span>
          )}
        </div>
      )}

      {/* Right: live WS RTT, Cmd+K, Overview, Hosts, Settings */}
      <div className="flex shrink-0 items-center gap-1">
        <div
          title={`WebSocket: ${snap.wsState}${snap.rttMs != null ? ` · RTT ${Math.round(snap.rttMs)}ms` : ''}`}
          className={`flex h-6 items-center gap-1.5 rounded-full border px-2 font-mono text-[10.5px] font-medium ${wsBadge.cls}`}
        >
          <span className={`size-1.5 rounded-full ${wsBadge.dot}`} />
          <span>{wsBadge.text}</span>
        </div>

        <button
          type="button"
          onClick={onOpenPalette}
          title="命令面板 (⌘K)"
          className="flex h-7 items-center gap-1.5 rounded-md border border-[var(--border)] bg-[var(--bg-canvas)]/70 px-2 text-[11px] text-[var(--text-muted)] transition-colors hover:border-[var(--text-muted)]/40 hover:text-[var(--text)]"
        >
          <Search className="size-3" />
          {!mobile && <kbd className="font-mono text-[10px] opacity-80">⌘K</kbd>}
        </button>

        {!mobile && (
          <button
            type="button"
            onClick={() =>
              appStore.setMainView(snap.mainView === 'overview' ? 'workspace' : 'overview')
            }
            title="集群总览"
            className={`flex h-7 w-7 items-center justify-center rounded-md transition-colors ${
              snap.mainView === 'overview'
                ? 'bg-[var(--brand)]/15 text-[var(--brand)]'
                : 'text-[var(--text-muted)] hover:bg-[var(--bg-hover)] hover:text-[var(--text)]'
            }`}
          >
            <LayoutGrid className="size-3.5" />
          </button>
        )}

        <button
          type="button"
          onClick={onOpenHosts}
          title="节点与端口转发"
          className="flex h-7 w-7 items-center justify-center rounded-md text-[var(--text-muted)] transition-colors hover:bg-[var(--bg-hover)] hover:text-[var(--text)]"
        >
          <Server className="size-3.5" />
        </button>

        <button
          type="button"
          onClick={onOpenSettings}
          title="设置"
          className="flex h-7 w-7 items-center justify-center rounded-md text-[var(--text-muted)] transition-colors hover:bg-[var(--bg-hover)] hover:text-[var(--text)]"
        >
          <Settings className="size-3.5" />
        </button>
      </div>
    </header>
  )
}
