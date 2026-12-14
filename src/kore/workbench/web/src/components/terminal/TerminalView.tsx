import { useEffect, useRef, useState, type ReactNode } from 'react'
import { Copy, MessageSquareQuote } from 'lucide-react'
import { toast } from 'sonner'
import '@xterm/xterm/css/xterm.css'
import { createKoreTerminal, type KoreTerminal } from '@/lib/term/terminal'
import { MobileInput } from './MobileInput'
import { useKeyboardInset } from '@/hooks/useKeyboardInset'
import { BrandMark } from '@/components/BrandMark'
import { copyText } from '@/lib/clipboard'
import { getActiveComposerKey, pushComposerContext } from '@/lib/chat/composer-bridge'
import { chatKey } from '@/lib/chat/store'

// Bare backend session states are already surfaced via tab dots and sidebar badges; suppress
// them from the terminal canvas overlay so they never clutter or cover prompts.
const SUPPRESSED_TERM_STATES = new Set(['idle', 'busy', 'waiting', 'done'])

function formatTermStatus(msg: string): string {
  const text = msg.trim()
  if (!text || SUPPRESSED_TERM_STATES.has(text.toLowerCase())) return ''
  return text
}

// Mounts the imperative terminal engine into a ref'd host. Keyed by winId upstream so the host
// survives re-renders (layout changes only reposition it). `focused` gates keyboard input;
// fit is debounced so split/sash drags don't spam the backend with resize calls. On mobile a
// compose box + key row (MobileInput) is attached, and the key row floats above the soft keyboard.
export function TerminalView({
  nodeIp,
  name,
  writable,
  winId,
  window: tmuxWindow,
  pane: tmuxPane,
  focused = true,
  mobile = false,
  reloadKey = 0,
  statusBar,
}: {
  nodeIp: string
  name: string
  writable: boolean
  winId: string
  window?: number
  pane?: number
  focused?: boolean
  mobile?: boolean
  reloadKey?: number
  statusBar?: ReactNode
}) {
  const hostRef = useRef<HTMLDivElement>(null)
  const engineRef = useRef<KoreTerminal | null>(null)
  const [status, setStatus] = useState('')
  const [ctrlArmed, setCtrlArmed] = useState(false)
  const [compose, setCompose] = useState(false)
  const [ready, setReady] = useState(false)
  const [selectedText, setSelectedText] = useState('')
  const kbInset = useKeyboardInset()

  useEffect(() => {
    const host = hostRef.current
    if (!host) return
    setStatus('')
    setReady(false)
    setSelectedText('')
    const engine = createKoreTerminal(
      host,
      { node_ip: nodeIp, name, writable, window: tmuxWindow, pane: tmuxPane },
      (msg) => setStatus(formatTermStatus(msg)),
      winId,
      setCtrlArmed,
      () => setReady(true),
      (sel) => setSelectedText(sel.trim()),
    )
    engineRef.current = engine
    // On mobile, keep the window logically focused (so compose/key-row sends pass the input
    // gate) but don't DOM-focus xterm (that would aim the soft keyboard at the wrong surface).
    if (focused) engine.focus(!mobile)
    else engine.blur()
    let t: ReturnType<typeof setTimeout> | null = null
    const ro = new ResizeObserver(() => {
      if (t) clearTimeout(t)
      t = setTimeout(() => engine.fit(), 120)
    })
    ro.observe(host)
    return () => {
      if (t) clearTimeout(t)
      ro.disconnect()
      engine.dispose()
      engineRef.current = null
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [nodeIp, name, writable, winId, tmuxWindow, tmuxPane, reloadKey])

  useEffect(() => {
    const e = engineRef.current
    if (!e) return
    if (focused) e.focus(!mobile)
    else e.blur()
  }, [focused, mobile])

  return (
    <div className="flex size-full flex-col overflow-hidden bg-[var(--term-bg)]">
      <div className="relative min-h-0 flex-1">
        {/* Mobile: a tap (click fires only on a tap, not a scroll-drag) opens the compose box,
            so the user can start typing / dictating without first hitting the keyboard key. */}
        <div
          ref={hostRef}
          onClick={mobile && writable ? () => setCompose(true) : undefined}
          className="tw-host absolute inset-0 overflow-hidden [&.scroll]:overflow-auto [&_.xterm]:px-2.5 [&_.xterm]:pt-1.5"
        />
        {/* Connecting overlay — our brand mark with a diagonal "pixel wave", delayed 0.3s so a
            fast local connect never flashes it; torn down the moment the first real frame paints
            (engine onReady). Replaces the old board's #c-pane-loading. */}
        {!ready && (
          <div
            aria-hidden
            className="pointer-events-none absolute inset-0 z-[1] flex flex-col items-center justify-center gap-4 [animation:termLoadIn_.2s_ease_.3s_both]"
            style={{ transform: 'translateY(-5%)' }}
          >
            <BrandMark
              animate="loop"
              className="size-11 text-[var(--claude)] select-none"
              style={{ filter: 'drop-shadow(0 0 7px color-mix(in oklch, var(--claude) 60%, transparent))' }}
            />
            <div className="text-muted-foreground text-[10px] font-medium tracking-[0.3em] uppercase">Connecting…</div>
          </div>
        )}
        {selectedText && (
          <div className="absolute right-3 bottom-9 z-[4] flex items-center gap-1 rounded-full border border-white/[0.12] bg-[#16161a]/92 p-1 text-[11.5px] text-zinc-200 shadow-lg backdrop-blur-md">
            <button
              type="button"
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => {
                const lines = selectedText.split('\n').length
                const target = getActiveComposerKey() || chatKey(nodeIp, name)
                pushComposerContext(target, {
                  kind: 'terminal',
                  label: `终端选区 (${lines} 行)`,
                  text: selectedText,
                  source: name,
                })
                engineRef.current?.clearSelection()
                setSelectedText('')
                toast.success('已添加到对话上下文', {
                  description: `已引用 ${lines} 行终端内容`,
                })
              }}
              className="inline-flex h-6 items-center gap-1.5 rounded-full bg-white/[0.1] px-2.5 font-medium text-white transition-colors hover:bg-white/[0.18]"
            >
              <MessageSquareQuote className="size-3.5" />
              <span>引用到对话</span>
            </button>
            <button
              type="button"
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => {
                void copyText(selectedText).then((ok) => {
                  if (ok) toast.success(`已复制 ${selectedText.length} 字符`)
                })
                engineRef.current?.clearSelection()
                setSelectedText('')
              }}
              aria-label="复制选区"
              className="flex size-6 items-center justify-center rounded-full text-zinc-300 transition-colors hover:bg-white/[0.12] hover:text-white"
            >
              <Copy className="size-3" />
            </button>
          </div>
        )}
        {status && (
          <div className="pointer-events-none absolute right-3 bottom-2 z-[2] rounded-md border border-white/[0.08] bg-[#141416]/90 px-2 py-0.5 font-mono text-[10px] text-zinc-300 shadow-sm backdrop-blur-xs">
            {status}
          </div>
        )}
      </div>
      {/* status bar sits ABOVE the mobile key row (which floats on top of the soft keyboard) */}
      {statusBar}
      {mobile && writable && (
        <MobileInput
          send={(d) => engineRef.current?.send(d)}
          setCtrl={(on) => engineRef.current?.setCtrl(on)}
          ctrlArmed={ctrlArmed}
          keyboardUp={kbInset > 0}
          compose={compose}
          onComposeChange={setCompose}
        />
      )}
    </div>
  )
}
