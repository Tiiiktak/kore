import { useMemo, useState } from 'react'
import { ArrowUpRight, Plus, RotateCw, Terminal, X } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Hint } from '@/components/Hint'
import { TerminalView } from '@/components/terminal/TerminalView'
import { buildNodes, emptyLabels, nodeName, nodeOrder, sessKey, sessName } from '@/lib/kore'
import { paneStore, usePaneState } from '@/lib/pane/store'
import { useRosterCtx } from '@/lib/roster-context'
import { setUi } from '@/lib/ui'

export function FloatingTerminalDrawer() {
  const pane = usePaneState()
  const { roster } = useRosterCtx()
  const [manualKey, setManualKey] = useState('')
  const [reloadKey, setReloadKey] = useState(0)

  const prefix = roster?.prefix || 'kore-'
  const labels = roster?.labels || emptyLabels
  const nodes = useMemo(() => buildNodes(roster?.nodes || []), [roster])

  // Only tmux / native-pty sessions can attach to TerminalView
  const termSessions = useMemo(() => {
    return (roster?.sessions || [])
      .filter((s) => s.runtime !== 'structured')
      .sort((a, b) => {
        const na = nodeOrder(a.node_ip, nodes) + a.name
        const nb = nodeOrder(b.node_ip, nodes) + b.name
        return na < nb ? -1 : na > nb ? 1 : 0
      })
  }, [roster, nodes])

  const activeTab = paneStore.activeTab()

  const target = useMemo(() => {
    if (manualKey) {
      const picked = termSessions.find((s) => sessKey(s) === manualKey)
      if (picked) return picked
    }
    if (activeTab && (activeTab.kind === 'chat' || activeTab.kind === 'terminal')) {
      const fromActive = termSessions.find(
        (s) => s.node_ip === activeTab.node_ip && s.name === activeTab.name,
      )
      if (fromActive) return fromActive
    }
    return termSessions[0] || null
  }, [manualKey, termSessions, activeTab])

  if (!pane.floatingTermOpen) return null

  const targetKey = target ? sessKey(target) : ''
  const targetLabel = target ? sessName(target, labels, prefix) : ''
  const targetNode = target ? nodeName(target.node_ip, nodes, labels) : ''

  const promoteToTab = () => {
    if (!target) return
    paneStore.setMainMode('workbench')
    paneStore.openSession({
      node_ip: target.node_ip,
      name: target.name,
      writable: target.writable,
      label: targetLabel,
      node: targetNode,
      provider: target.provider,
      runtime: target.runtime,
      kind: 'terminal',
    })
    paneStore.setFloatingTermOpen(false)
  }

  return (
    <section
      aria-label="悬浮快捷终端"
      className="border-border fixed right-4 bottom-4 z-30 flex h-[360px] w-[min(680px,calc(100vw-2rem))] flex-col overflow-hidden rounded-xl border bg-[var(--term-bg)] shadow-2xl"
    >
      {/* Sleek mini header */}
      <div className="flex h-9 shrink-0 items-center gap-2 border-b border-white/10 bg-black/25 px-2.5 text-xs text-zinc-200 select-none">
        <Terminal className="size-3.5 shrink-0 text-[var(--claude)]" />
        <span className="shrink-0 font-medium text-zinc-300">快捷终端</span>

        {termSessions.length > 0 ? (
          <select
            value={targetKey}
            onChange={(e) => setManualKey(e.target.value)}
            aria-label="选择终端会话"
            className="h-6 max-w-[240px] min-w-0 flex-1 truncate rounded border border-white/10 bg-white/[0.06] px-2 text-xs text-zinc-100 outline-none focus:border-white/30"
          >
            {termSessions.map((s) => {
              const k = sessKey(s)
              return (
                <option key={k} value={k} className="bg-zinc-900 text-zinc-100">
                  {sessName(s, labels, prefix)} · {nodeName(s.node_ip, nodes, labels)}
                </option>
              )
            })}
          </select>
        ) : (
          <span className="text-zinc-500">无可用终端会话</span>
        )}

        <div className="ml-auto flex shrink-0 items-center gap-1">
          {target && (
            <>
              <Hint label="重连终端">
                <button
                  type="button"
                  onClick={() => setReloadKey((k) => k + 1)}
                  aria-label="重连终端"
                  className="flex size-6 items-center justify-center rounded text-zinc-400 transition-colors hover:bg-white/10 hover:text-zinc-100"
                >
                  <RotateCw className="size-3.5" />
                </button>
              </Hint>
              <Hint label="转为主面板标签">
                <button
                  type="button"
                  onClick={promoteToTab}
                  aria-label="转为主面板标签"
                  className="flex h-6 items-center gap-1 rounded px-1.5 text-[11px] text-zinc-300 transition-colors hover:bg-white/10 hover:text-white"
                >
                  <ArrowUpRight className="size-3.5" />
                  <span className="hidden sm:inline">转为主面板标签</span>
                </button>
              </Hint>
            </>
          )}
          <Hint label="关闭悬浮终端 (⌘J)">
            <button
              type="button"
              onClick={() => paneStore.setFloatingTermOpen(false)}
              aria-label="关闭悬浮终端"
              className="flex size-6 items-center justify-center rounded text-zinc-400 transition-colors hover:bg-white/10 hover:text-white"
            >
              <X className="size-3.5" />
            </button>
          </Hint>
        </div>
      </div>

      {/* Live xterm body */}
      <div className="relative min-h-0 flex-1">
        {target ? (
          <TerminalView
            key={targetKey}
            nodeIp={target.node_ip}
            name={target.name}
            writable={target.writable}
            winId="floating-quick-term"
            focused
            reloadKey={reloadKey}
          />
        ) : (
          <div className="flex h-full flex-col items-center justify-center gap-2.5 px-4 text-center text-xs text-zinc-400">
            <Terminal className="size-6 text-zinc-500" />
            <div>当前没有可连接的 tmux / Native PTY 会话</div>
            <Button
              size="sm"
              variant="secondary"
              className="h-7 text-xs"
              onClick={() => setUi({ newSession: true })}
            >
              <Plus className="size-3.5" />
              新建 Session
            </Button>
          </div>
        )}
      </div>
    </section>
  )
}
