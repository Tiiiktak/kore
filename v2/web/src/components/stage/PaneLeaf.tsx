import {
  Columns2,
  FolderOpen,
  Globe,
  LayoutGrid,
  Maximize2,
  Minimize2,
  RotateCw,
  Rows2,
  Share2,
  X,
} from 'lucide-react'
import { appStore } from '@/core/store'
import type { PaneTab, SessionBlock } from '@/core/types'
import { TerminalPane } from '@/terminal/TerminalPane'
import { AgentIcon } from '@/components/icons/AgentIcon'
import {
  humanSessionTitle,
  sessionProvider,
  shortCwd,
  statusDotClass,
} from '@/components/shell/helpers'

export function PaneLeaf({
  tab,
  focused,
  visible,
  zoomed,
  otherZoomed,
  mobile,
  multiHost,
  session,
  reloadKey,
  onReload,
  onOpenShare,
  renderFiles,
  renderBrowser,
}: {
  tab: PaneTab
  focused: boolean
  visible: boolean
  zoomed: boolean
  otherZoomed: boolean
  mobile: boolean
  multiHost: boolean
  session: SessionBlock | null
  reloadKey: number
  onReload: () => void
  onOpenShare: (s: SessionBlock) => void
  renderFiles: (tab: Extract<PaneTab, { kind: 'files' }>) => React.ReactNode
  renderBrowser: (tab: Extract<PaneTab, { kind: 'browser' }>) => React.ReactNode
}) {
  const nodeIp = 'node_ip' in tab ? tab.node_ip : undefined
  const liveCwd =
    tab.kind === 'terminal'
      ? session?.live_cwd || session?.cwd || tab.cwd || '~'
      : tab.kind === 'files'
        ? tab.path
        : undefined

  const title =
    tab.kind === 'terminal'
      ? session
        ? humanSessionTitle(session, appStore.sessionTitle(session))
        : tab.label || shortCwd(tab.cwd) || 'Terminal'
      : tab.kind === 'files'
        ? 'Files'
        : tab.kind === 'browser'
          ? tab.url
          : 'Overview'

  return (
    <section
      onPointerDown={() => !focused && appStore.focusPane(tab.id)}
      className={`flex min-h-0 min-w-0 flex-1 flex-col bg-[var(--bg-canvas)] ${
        zoomed
          ? 'absolute inset-0 z-20'
          : otherZoomed
            ? 'pointer-events-none invisible'
            : ''
      }`}
    >
      <header
        className={`flex h-8 shrink-0 items-center justify-between gap-2 border-b px-2 text-[11.5px] select-none transition-colors ${
          focused
            ? 'border-b-[var(--border)] border-t-2 border-t-[var(--brand)] bg-[var(--bg-rail)] text-[var(--text)]'
            : 'border-b-[var(--border)] border-t-2 border-t-transparent bg-[var(--bg-rail)]/65 text-[var(--text-muted)]'
        }`}
      >
        <div className="flex min-w-0 items-center gap-1.5">
          {tab.kind === 'terminal' ? (
            <>
              <AgentIcon provider={sessionProvider(session) || tab.provider} size={14} />
              <span className="max-w-[180px] truncate font-medium text-[var(--text)]">{title}</span>
              {session && (
                <span className={`size-1.5 shrink-0 rounded-full ${statusDotClass(session.state, session.dormant)}`} />
              )}
            </>
          ) : tab.kind === 'files' ? (
            <>
              <FolderOpen className="size-3.5 shrink-0 text-[var(--brand)]" />
              <span className="font-medium text-[var(--text)]">Files</span>
            </>
          ) : tab.kind === 'browser' ? (
            <>
              <Globe className="size-3.5 shrink-0 text-[var(--info)]" />
              <span className="max-w-[220px] truncate font-mono text-[11px] text-[var(--text)]">{tab.url}</span>
            </>
          ) : (
            <>
              <LayoutGrid className="size-3.5 shrink-0 text-[var(--brand)]" />
              <span className="font-medium text-[var(--text)]">Overview</span>
            </>
          )}

          {liveCwd && !mobile && (
            <span
              title={liveCwd}
              className="max-w-[190px] truncate rounded bg-[var(--bg-canvas)]/80 px-1.5 py-0.5 font-mono text-[10px] text-[var(--text-muted)]"
            >
              {shortCwd(liveCwd)}
            </span>
          )}

          {multiHost && nodeIp && (
            <span className="hidden shrink-0 rounded-full border border-[var(--border)] bg-[var(--bg-elevated)] px-1.5 font-mono text-[10px] text-[var(--text-muted)] sm:inline">
              {appStore.nodeLabel(nodeIp)}
            </span>
          )}
        </div>

        <div className="flex shrink-0 items-center gap-0.5">
          {tab.kind === 'terminal' && (
            <button
              type="button"
              onClick={onReload}
              title="重新连接终端"
              className="rounded p-1 text-[var(--text-muted)] hover:bg-[var(--bg-hover)] hover:text-[var(--text)]"
            >
              <RotateCw className="size-3" />
            </button>
          )}
          {!mobile && nodeIp && (
            <>
              <button
                type="button"
                onClick={() => void appStore.launchTerminal({ node_ip: nodeIp, cwd: liveCwd || '~', split: 'right' })}
                title="向右分屏"
                className="rounded p-1 text-[var(--text-muted)] hover:bg-[var(--bg-hover)] hover:text-[var(--text)]"
              >
                <Columns2 className="size-3" />
              </button>
              <button
                type="button"
                onClick={() => void appStore.launchTerminal({ node_ip: nodeIp, cwd: liveCwd || '~', split: 'down' })}
                title="向下分屏"
                className="rounded p-1 text-[var(--text-muted)] hover:bg-[var(--bg-hover)] hover:text-[var(--text)]"
              >
                <Rows2 className="size-3" />
              </button>
              <button
                type="button"
                onClick={() => appStore.openFiles(nodeIp, liveCwd || '~', { split: 'right' })}
                title="在此打开文件浏览"
                className="rounded p-1 text-[var(--text-muted)] hover:bg-[var(--bg-hover)] hover:text-[var(--text)]"
              >
                <FolderOpen className="size-3" />
              </button>
            </>
          )}
          {tab.kind === 'terminal' && session && (
            <button
              type="button"
              onClick={() => onOpenShare(session)}
              title="分享只读链接"
              className="rounded p-1 text-[var(--text-muted)] hover:bg-[var(--bg-hover)] hover:text-[var(--text)]"
            >
              <Share2 className="size-3" />
            </button>
          )}
          {!mobile && (
            <button
              type="button"
              onClick={() => appStore.toggleZoomPane(tab.id)}
              title={zoomed ? '还原分屏' : '最大化面板'}
              className={`rounded p-1 hover:bg-[var(--bg-hover)] ${
                zoomed ? 'text-[var(--brand)]' : 'text-[var(--text-muted)] hover:text-[var(--text)]'
              }`}
            >
              {zoomed ? <Minimize2 className="size-3" /> : <Maximize2 className="size-3" />}
            </button>
          )}
          <button
            type="button"
            onClick={() => appStore.closePane(tab.id)}
            title="关闭面板"
            className="rounded p-1 text-[var(--text-muted)] hover:bg-[var(--bad)]/15 hover:text-[var(--bad)]"
          >
            <X className="size-3.5" />
          </button>
        </div>
      </header>

      <div className="relative flex min-h-0 min-w-0 flex-1 overflow-hidden">
        {tab.kind === 'terminal' ? (
          <TerminalPane
            nodeIp={tab.node_ip}
            name={tab.name}
            cwd={liveCwd}
            paneId={tab.id}
            focused={focused}
            visible={visible}
            mobile={mobile}
            reloadKey={reloadKey}
            session={session}
          />
        ) : tab.kind === 'files' ? (
          renderFiles(tab)
        ) : tab.kind === 'browser' ? (
          renderBrowser(tab)
        ) : (
          <div className="flex flex-1 items-center justify-center">
            <button
              type="button"
              onClick={() => appStore.setMainView('overview')}
              className="rounded-lg border border-[var(--border)] bg-[var(--bg-elevated)] px-3 py-1.5 text-[12px] text-[var(--text)] hover:bg-[var(--bg-hover)]"
            >
              前往集群总览
            </button>
          </div>
        )}
      </div>
    </section>
  )
}
