// REX-36, REX-37, REX-38, REX-39, REX-40, REX-41:
// Full TerminalView implementing §6.1 TerminalViewProps & §6.3 CustomEvents:
// - `visible` >15s auto-unsub & `since_seq` instant wake
// - Non-destructive WaitingCover (scrollback stays 100% scrollable)
// - TerminalSearchBar (⌘F / kore:term-search-open)
// - Vim Copy Mode HUD (⇧⌘C / kore:term-copy-mode-toggle)
// - CursorShaderOverlay + Selection Copy Sheen animation
// - OSC 52 clipboard permission gate banner (Ask / Allow / Deny)
// - Drag-drop multi-file upload & ⌘V screenshot paste to /api/kore/upload with progress capsule
// - Preserves Kore Soft Onyx full-brightness unfocused panes & "引用到对话" composer quote pill
import { useCallback, useEffect, useRef, useState, type ClipboardEvent, type DragEvent, type ReactNode } from 'react'
import { Copy, MessageSquareQuote, ShieldAlert, Upload, X } from 'lucide-react'
import { toast } from 'sonner'
import '@xterm/xterm/css/xterm.css'
import {
  createKoreTerminal,
  type CopyBlockOverlay,
  type CopySheenRect,
  type CursorMetric,
  type KoreTerminal,
  type Osc52Request,
  type WaitingState,
} from '@/lib/term/terminal'
import type { ActivityRecord } from '@/lib/term/binary-wire'
import type { CopyModeState } from '@/lib/term/copy-mode'
import { initAudioBridge } from '@/lib/term/audio-bridge'
import { cursorShaderGet } from '@/lib/term/settings'
import { kws } from '@/lib/term/kws'
import { TOKEN } from '@/lib/api'
import { withBase } from '@/lib/base'
import { MobileInput } from './MobileInput'
import { TerminalSearchBar } from './TerminalSearchBar'
import { WaitingCover } from './WaitingCover'
import { CursorShaderOverlay } from './CursorShaderOverlay'
import { useKeyboardInset } from '@/hooks/useKeyboardInset'
import { BrandMark } from '@/components/BrandMark'
import { copyText } from '@/lib/clipboard'
import { getActiveComposerKey, pushComposerContext } from '@/lib/chat/composer-bridge'
import { chatKey } from '@/lib/chat/store'
import { isMacPlatform } from '@/lib/keybindings'

// Exact §6.1 TerminalViewProps seam shared with ui-layout-eng
export interface TerminalViewProps {
  nodeIp: string
  name: string
  writable: boolean
  winId: string
  window?: number
  pane?: number
  focused?: boolean
  visible?: boolean
  mobile?: boolean
  reloadKey?: number
  statusBar?: ReactNode
  cwd?: string
  onProgramBgChange?: (bgHex: string | null) => void
  onActivityEvent?: (records: ActivityRecord[]) => void
}

const SUPPRESSED_TERM_STATES = new Set(['idle', 'busy', 'waiting', 'done'])

function formatTermStatus(msg: string): string {
  const text = msg.trim()
  if (!text || SUPPRESSED_TERM_STATES.has(text.toLowerCase())) return ''
  return text
}

// Strip BiDi override & zero-width characters from uploaded filenames (REX-31 / REX-41)
function sanitizeUploadFilename(raw: string): string {
  let out = ''
  for (let i = 0; i < raw.length; i++) {
    const c = raw.charCodeAt(i)
    if (
      c <= 0x1f ||
      c === 0x7f ||
      (c >= 0x202a && c <= 0x202e) ||
      (c >= 0x2066 && c <= 0x2069) ||
      (c >= 0x200b && c <= 0x200f) ||
      c === 0x061c ||
      c === 0xfeff
    ) {
      continue
    }
    out += raw[i]
  }
  const clean = out.replace(/[/\\]/g, '_').trim()
  return clean || `upload-${Date.now()}.bin`
}

function shellEscapePosix(path: string): string {
  if (/^[A-Za-z0-9_./:@+-]+$/.test(path)) return path
  return "'" + path.replace(/'/g, "'\\''") + "'"
}

async function fileToBase64(file: File): Promise<string> {
  const buf = await file.arrayBuffer()
  const bytes = new Uint8Array(buf)
  let bin = ''
  const chunk = 0x8000
  for (let i = 0; i < bytes.length; i += chunk) {
    bin += String.fromCharCode(...bytes.subarray(i, i + chunk))
  }
  return btoa(bin)
}

async function uploadSingleFileToSession(
  file: File,
  nodeIp: string,
  name: string,
  cwd: string | undefined,
): Promise<string> {
  const filename = sanitizeUploadFilename(file.name || `paste-${Date.now()}.png`)
  const qs = new URLSearchParams({
    node_ip: nodeIp,
    name,
    filename,
    ...(cwd ? { cwd } : {}),
  })
  const headers: Record<string, string> = {
    'Content-Type': 'application/octet-stream',
    'X-Kore-Node-Ip': nodeIp,
    'X-Kore-Session': name,
    'X-Kore-Filename': encodeURIComponent(filename),
  }
  if (cwd) headers['X-Kore-Cwd'] = encodeURIComponent(cwd)
  if (TOKEN) headers.Authorization = 'Bearer ' + TOKEN

  let res = await fetch(withBase(`/api/kore/upload?${qs.toString()}`), {
    method: 'POST',
    headers,
    body: file,
  })

  // Fallback to JSON base64 payload if backend rejects raw binary Content-Type
  if (res.status === 400 || res.status === 415) {
    const data_b64 = await fileToBase64(file)
    res = await fetch(withBase('/api/kore/upload'), {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        ...(TOKEN ? { Authorization: 'Bearer ' + TOKEN } : {}),
      },
      body: JSON.stringify({
        node_ip: nodeIp,
        name,
        filename,
        cwd: cwd || '',
        data_b64,
      }),
    })
  }

  const data = await res.json().catch(() => ({ error: `HTTP ${res.status}` }))
  if (!res.ok || !data.ok) {
    throw new Error(data.refused || data.error || `上传失败 (${res.status})`)
  }
  if (typeof data.escaped_path === 'string' && data.escaped_path) {
    return data.escaped_path
  }
  if (typeof data.remote_path === 'string' && data.remote_path) {
    return shellEscapePosix(data.remote_path)
  }
  return shellEscapePosix(filename)
}

interface UploadProgress {
  total: number
  done: number
  currentName: string
}

export function TerminalView({
  nodeIp,
  name,
  writable,
  winId,
  window: tmuxWindow,
  pane: tmuxPane,
  focused = true,
  visible = true,
  mobile = false,
  reloadKey = 0,
  statusBar,
  cwd,
  onProgramBgChange,
  onActivityEvent,
}: TerminalViewProps) {
  const hostRef = useRef<HTMLDivElement>(null)
  const engineRef = useRef<KoreTerminal | null>(null)
  const focusedRef = useRef(focused)
  focusedRef.current = focused
  const writableRef = useRef(writable)
  writableRef.current = writable

  const [status, setStatus] = useState('')
  const [ctrlArmed, setCtrlArmed] = useState(false)
  const [compose, setCompose] = useState(false)
  const [ready, setReady] = useState(false)
  const [selectedText, setSelectedText] = useState('')
  const [waiting, setWaiting] = useState<WaitingState | null>(null)
  const [queuedChars, setQueuedChars] = useState(0)
  const [searchOpen, setSearchOpen] = useState(false)
  const [searchMatch, setSearchMatch] = useState({ resultIndex: -1, resultCount: 0 })
  const [copyModeState, setCopyModeState] = useState<CopyModeState | null>(null)
  const [copyBlockRect, setCopyBlockRect] = useState<CopyBlockOverlay | null>(null)
  const [osc52Req, setOsc52Req] = useState<Osc52Request | null>(null)
  const [cursorMetric, setCursorMetric] = useState<CursorMetric | null>(null)
  const [sheenRect, setSheenRect] = useState<CopySheenRect | null>(null)
  const [dragOver, setDragOver] = useState(false)
  const [uploadProgress, setUploadProgress] = useState<UploadProgress | null>(null)

  const kbInset = useKeyboardInset()
  const sheenTimerRef = useRef<ReturnType<typeof setTimeout> | 0>(0)
  const dragDepthRef = useRef(0)

  // Wire global `kore:notify-sound` Web Audio listener once
  useEffect(() => {
    initAudioBridge()
  }, [])

  useEffect(() => {
    const host = hostRef.current
    if (!host) return
    setStatus('')
    setReady(false)
    setSelectedText('')
    setWaiting(null)
    setQueuedChars(0)
    setCopyModeState(null)
    setCopyBlockRect(null)
    setOsc52Req(null)

    const engine = createKoreTerminal(
      host,
      { node_ip: nodeIp, name, writable, window: tmuxWindow, pane: tmuxPane },
      (msg) => setStatus(formatTermStatus(msg)),
      winId,
      setCtrlArmed,
      () => setReady(true),
      (sel) => setSelectedText(sel.trim()),
      {
        onWaitingState: setWaiting,
        onQueuedCount: setQueuedChars,
        onCopyModeChange: (st) => setCopyModeState(st.active ? st : null),
        onCopyBlockOverlay: setCopyBlockRect,
        onProgramBgChange,
        onActivityEvent,
        onOsc52Prompt: setOsc52Req,
        onCursorChange: setCursorMetric,
        onSearchResults: setSearchMatch,
        onCopySheen: (rect) => {
          setSheenRect(rect)
          if (sheenTimerRef.current) clearTimeout(sheenTimerRef.current)
          sheenTimerRef.current = setTimeout(() => {
            sheenTimerRef.current = 0
            setSheenRect(null)
          }, 500)
        },
      },
    )
    engineRef.current = engine
    engine.setVisible(visible)
    if (focused) engine.focus(!mobile)
    else engine.blur()

    // REX-37: 0-RTT immediate local reflow on ResizeObserver (debounced only for remote resize)
    let rafFit = 0
    const ro = new ResizeObserver(() => {
      if (rafFit) cancelAnimationFrame(rafFit)
      rafFit = requestAnimationFrame(() => {
        rafFit = 0
        engine.fit()
      })
    })
    ro.observe(host)

    return () => {
      if (rafFit) cancelAnimationFrame(rafFit)
      if (sheenTimerRef.current) {
        clearTimeout(sheenTimerRef.current)
        sheenTimerRef.current = 0
      }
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

  useEffect(() => {
    engineRef.current?.setVisible(visible)
  }, [visible])

  // §6.3 Cross-Pane CustomEvents: search, copy mode, insert-text
  useEffect(() => {
    const matchesTarget = (detail?: { winId?: string }) =>
      detail?.winId ? detail.winId === winId : focusedRef.current

    const onSearchOpen = (ev: Event) => {
      const detail = (ev as CustomEvent<{ winId?: string }>).detail
      if (matchesTarget(detail)) setSearchOpen(true)
    }
    const onCopyToggle = (ev: Event) => {
      const detail = (ev as CustomEvent<{ winId?: string }>).detail
      if (matchesTarget(detail)) engineRef.current?.toggleCopyMode()
    }
    const onInsertText = (ev: Event) => {
      const detail = (ev as CustomEvent<{ text?: string; winId?: string }>).detail
      if (detail?.text && writableRef.current && matchesTarget(detail)) {
        engineRef.current?.send(detail.text)
      }
    }

    window.addEventListener('kore:term-search-open', onSearchOpen)
    window.addEventListener('kore:term-copy-mode-toggle', onCopyToggle)
    window.addEventListener('kore:term-insert-text', onInsertText)
    return () => {
      window.removeEventListener('kore:term-search-open', onSearchOpen)
      window.removeEventListener('kore:term-copy-mode-toggle', onCopyToggle)
      window.removeEventListener('kore:term-insert-text', onInsertText)
    }
  }, [winId])

  // Local keyboard shortcut for ⌘F / Ctrl+F (search) when terminal pane is focused.
  // ⇧⌘C / Ctrl+Shift+C (Vim Copy Mode) is emitted exclusively by App.tsx -> kore:term-copy-mode-toggle
  // to prevent double-toggling on macOS; macOS Ctrl+F stays free for shell readline.
  useEffect(() => {
    if (!focused) return
    const onKeyDown = (ev: KeyboardEvent) => {
      const mac = isMacPlatform()
      const mod = mac ? ev.metaKey : ev.ctrlKey || ev.metaKey
      if (!mod || (mac && ev.ctrlKey)) return
      const key = ev.key.toLowerCase()
      if (key === 'f' && !ev.shiftKey && !ev.altKey) {
        ev.preventDefault()
        setSearchOpen(true)
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [focused])

  // REX-41: Parallel multi-file upload to `/api/kore/upload` with progress capsule + path injection
  const uploadFiles = useCallback(
    async (files: File[], autoInject = true): Promise<string[]> => {
      if (!writable || files.length === 0) return []
      setUploadProgress({ total: files.length, done: 0, currentName: files[0].name || 'file' })
      let completed = 0
      const escapedPaths: string[] = []
      const errors: string[] = []

      await Promise.all(
        files.map(async (file) => {
          try {
            const escaped = await uploadSingleFileToSession(file, nodeIp, name, cwd)
            escapedPaths.push(escaped)
          } catch (err) {
            errors.push(`${file.name || 'file'}: ${err instanceof Error ? err.message : String(err)}`)
          } finally {
            completed += 1
            setUploadProgress({
              total: files.length,
              done: completed,
              currentName: file.name || 'file',
            })
          }
        }),
      )

      setUploadProgress(null)
      if (escapedPaths.length > 0 && autoInject) {
        engineRef.current?.send(escapedPaths.join(' ') + ' ')
        toast.success(`已上传 ${escapedPaths.length} 个文件并插入路径`)
      }
      if (errors.length > 0) {
        toast.error('部分文件上传失败', { description: errors[0] })
      }
      return escapedPaths
    },
    [cwd, name, nodeIp, writable],
  )

  const handleDragEnter = (e: DragEvent<HTMLDivElement>) => {
    if (!writable || !e.dataTransfer?.types?.includes('Files')) return
    e.preventDefault()
    dragDepthRef.current += 1
    setDragOver(true)
  }
  const handleDragOver = (e: DragEvent<HTMLDivElement>) => {
    if (!writable || !e.dataTransfer?.types?.includes('Files')) return
    e.preventDefault()
    e.dataTransfer.dropEffect = 'copy'
  }
  const handleDragLeave = (e: DragEvent<HTMLDivElement>) => {
    if (!writable) return
    e.preventDefault()
    dragDepthRef.current = Math.max(0, dragDepthRef.current - 1)
    if (dragDepthRef.current === 0) setDragOver(false)
  }
  const handleDrop = (e: DragEvent<HTMLDivElement>) => {
    if (!writable) return
    e.preventDefault()
    dragDepthRef.current = 0
    setDragOver(false)
    const files = Array.from(e.dataTransfer.files || [])
    if (files.length > 0) {
      void uploadFiles(files, true)
    }
  }

  // REX-41: ⌘V screenshot / clipboard image paste -> upload & inject escaped remote path
  const handlePaste = (e: ClipboardEvent<HTMLDivElement>) => {
    if (!writable || !e.clipboardData) return
    const items = Array.from(e.clipboardData.items || [])
    const imageFiles: File[] = []
    for (const item of items) {
      if (item.kind === 'file') {
        const f = item.getAsFile()
        if (f && (f.type.startsWith('image/') || !e.clipboardData.getData('text/plain'))) {
          const named =
            f.name && f.name !== 'image.png'
              ? f
              : new File([f], `screenshot-${Date.now()}.png`, { type: f.type || 'image/png' })
          imageFiles.push(named)
        }
      }
    }
    if (imageFiles.length > 0) {
      e.preventDefault()
      e.stopPropagation()
      void uploadFiles(imageFiles, true)
    }
  }

  const copyModeBadge = copyModeState
    ? copyModeState.mode === 'visual-char'
      ? 'VISUAL'
      : copyModeState.mode === 'visual-line'
        ? 'VISUAL LINE'
        : copyModeState.mode === 'visual-block'
          ? 'VISUAL BLOCK'
          : 'COPY'
    : ''

  const audioSubId = kws.subNumFor(
    winId +
      '|' +
      nodeIp +
      '/' +
      name +
      (tmuxWindow != null ? '#' + tmuxWindow + (tmuxPane != null ? '.' + tmuxPane : '') : ''),
  )

  return (
    <div
      className="flex size-full flex-col overflow-hidden bg-[var(--term-bg)]"
      onDragEnter={handleDragEnter}
      onDragOver={handleDragOver}
      onDragLeave={handleDragLeave}
      onDrop={handleDrop}
      onPasteCapture={handlePaste}
    >
      <div className="relative min-h-0 flex-1">
        {/* Main xterm host (full brightness even when unfocused per Soft Onyx invariant!) */}
        <div
          ref={hostRef}
          onClick={mobile && writable ? () => setCompose(true) : undefined}
          className="tw-host absolute inset-0 overflow-hidden [&.scroll]:overflow-auto [&_.xterm]:px-2.5 [&_.xterm]:pt-1.5"
        />

        {/* REX-40: Optional Smooth Interpolated Cursor Trail Overlay */}
        <CursorShaderOverlay cursor={cursorMetric} mode={cursorShaderGet()} />

        {/* REX-39: True rectangular visual-block (Ctrl+V) selection highlight overlay */}
        {copyBlockRect && (
          <>
            <div
              aria-hidden
              data-copy-block-overlay="true"
              className="pointer-events-none absolute z-[3] rounded-[2px] border border-amber-300/75 bg-amber-400/25"
              style={{
                left: copyBlockRect.x,
                top: copyBlockRect.y,
                width: copyBlockRect.width,
                height: copyBlockRect.height,
              }}
            />
            {copyBlockRect.cursorX !== null && copyBlockRect.cursorY !== null && (
              <div
                aria-hidden
                className="pointer-events-none absolute z-[3] rounded-[1px] bg-amber-300/60 ring-1 ring-amber-200"
                style={{
                  left: copyBlockRect.cursorX,
                  top: copyBlockRect.cursorY,
                  width: copyBlockRect.cellW,
                  height: copyBlockRect.cellH,
                }}
              />
            )}
          </>
        )}

        {/* REX-40: Selection Copy Sheen animated highlight sweep */}
        {sheenRect && (
          <div
            key={sheenRect.nonce}
            aria-hidden
            className="pointer-events-none absolute z-[3] overflow-hidden rounded-sm"
            style={{
              left: sheenRect.x,
              top: sheenRect.y,
              width: sheenRect.width,
              height: sheenRect.height,
            }}
          >
            <div className="kore-copy-sheen size-full rounded-sm" />
          </div>
        )}

        {/* Initial Connecting Overlay */}
        {!ready && !waiting?.visible && (
          <div
            aria-hidden
            className="pointer-events-none absolute inset-0 z-[1] flex flex-col items-center justify-center gap-4 [animation:termLoadIn_.2s_ease_.3s_both]"
            style={{ transform: 'translateY(-5%)' }}
          >
            <BrandMark
              animate="loop"
              className="size-11 text-[var(--claude)] select-none"
              style={{
                filter: 'drop-shadow(0 0 7px color-mix(in oklch, var(--claude) 60%, transparent))',
              }}
            />
            <div className="text-muted-foreground text-[10px] font-medium tracking-[0.3em] uppercase">
              Connecting…
            </div>
          </div>
        )}

        {/* REX-36: Non-destructive Waiting Cover (keeps scrollback 100% scrollable) */}
        <WaitingCover
          state={waiting}
          queuedChars={queuedChars}
          onRetry={() => engineRef.current?.retryConnection()}
          onClearQueue={() => engineRef.current?.clearInputQueue()}
        />

        {/* REX-38: Incremental Terminal Search Bar (⌘F) */}
        <TerminalSearchBar
          open={searchOpen}
          matchIndex={searchMatch.resultIndex}
          matchCount={searchMatch.resultCount}
          onFindNext={(q, o) => {
            engineRef.current?.searchFindNext(q, o)
          }}
          onFindPrev={(q, o) => {
            engineRef.current?.searchFindPrev(q, o)
          }}
          onClear={() => {
            engineRef.current?.searchClear()
            setSearchMatch({ resultIndex: -1, resultCount: 0 })
          }}
          onClose={() => {
            setSearchOpen(false)
            engineRef.current?.focus(!mobile)
          }}
        />

        {/* REX-38: OSC 52 Clipboard Permission Gate Banner */}
        {osc52Req && (
          <div
            role="alertdialog"
            aria-label="剪贴板权限请求"
            className="absolute top-3 left-1/2 z-[8] flex w-[min(92%,420px)] -translate-x-1/2 flex-col gap-2 rounded-[14px] border border-white/[0.12] bg-[#16161a]/96 p-3 text-[12px] text-zinc-100 shadow-xl backdrop-blur-md"
          >
            <div className="flex items-start gap-2">
              <ShieldAlert className="mt-0.5 size-4 shrink-0 text-amber-400" />
              <div className="min-w-0 flex-1">
                <div className="font-medium">
                  {osc52Req.kind === 'read'
                    ? '终端程序请求读取剪贴板 (OSC 52)'
                    : '终端程序请求写入剪贴板 (OSC 52)'}
                </div>
                {osc52Req.preview && (
                  <div className="mt-1 truncate rounded bg-white/[0.06] px-2 py-0.5 font-mono text-[11px] text-zinc-300">
                    {osc52Req.preview}
                  </div>
                )}
              </div>
            </div>
            <div className="flex items-center justify-end gap-1.5">
              <button
                type="button"
                onClick={() => {
                  osc52Req.respond(false, 'deny')
                  setOsc52Req(null)
                }}
                className="rounded-full px-2.5 py-1 text-[11px] text-zinc-400 hover:bg-white/[0.08] hover:text-zinc-100"
              >
                拒绝
              </button>
              <button
                type="button"
                onClick={() => {
                  osc52Req.respond(true)
                  setOsc52Req(null)
                }}
                className="rounded-full bg-white/[0.1] px-2.5 py-1 text-[11px] font-medium text-white hover:bg-white/[0.18]"
              >
                允许一次
              </button>
              {osc52Req.kind === 'write' && (
                <button
                  type="button"
                  onClick={() => {
                    osc52Req.respond(true, 'allow')
                    setOsc52Req(null)
                  }}
                  className="rounded-full bg-white px-2.5 py-1 text-[11px] font-medium text-zinc-950 hover:bg-zinc-200"
                >
                  始终允许
                </button>
              )}
            </div>
          </div>
        )}

        {/* REX-41: Drag-and-Drop File Upload Target Overlay */}
        {dragOver && (
          <div className="pointer-events-none absolute inset-2 z-[7] flex flex-col items-center justify-center gap-2 rounded-[12px] border-2 border-dashed border-sky-400/70 bg-sky-950/35 text-sky-100 backdrop-blur-[2px]">
            <Upload className="size-7 text-sky-300" />
            <div className="text-[13px] font-medium">松开上传文件并插入转义路径</div>
            {cwd && <div className="max-w-[80%] truncate font-mono text-[11px] text-sky-200/80">{cwd}</div>}
          </div>
        )}

        {/* REX-41: Upload Progress Capsule */}
        {uploadProgress && (
          <div className="pointer-events-none absolute top-3 left-1/2 z-[7] flex -translate-x-1/2 items-center gap-2 rounded-full border border-white/[0.12] bg-[#16161a]/94 px-3 py-1 text-[11.5px] text-zinc-100 shadow-lg backdrop-blur-md">
            <Upload className="size-3.5 animate-pulse text-sky-400" />
            <span>
              上传中 {uploadProgress.done}/{uploadProgress.total} ·{' '}
              <span className="font-mono text-zinc-300">{uploadProgress.currentName}</span>
            </span>
          </div>
        )}

        {/* REX-39: Client-side 0-RTT Vim Copy Mode HUD */}
        {copyModeState && (
          <div className="absolute bottom-2 left-3 z-[6] flex items-center gap-2 rounded-full border border-amber-400/35 bg-[#16161a]/95 px-3 py-1 font-mono text-[11px] text-zinc-100 shadow-lg backdrop-blur-md">
            <span className="rounded-full bg-amber-400/20 px-2 py-0.5 text-[10px] font-semibold tracking-wider text-amber-300">
              -- {copyModeBadge} --
            </span>
            <span className="text-zinc-400 tabular-nums">
              {copyModeState.cursor.row + 1}:{copyModeState.cursor.col + 1}
            </span>
            {copyModeState.countBuffer && (
              <span className="text-sky-300">{copyModeState.countBuffer}</span>
            )}
            {copyModeState.pendingOp && (
              <span className="text-amber-300">{copyModeState.pendingOp}_</span>
            )}
            {copyModeState.searchActive ? (
              <span className="text-emerald-300">
                {copyModeState.searchDir === 1 ? '/' : '?'}
                {copyModeState.searchQuery}
                <span className="animate-pulse">▎</span>
              </span>
            ) : copyModeState.statusMessage ? (
              <span className="text-zinc-300">{copyModeState.statusMessage}</span>
            ) : (
              <span className="hidden text-zinc-500 sm:inline">
                hjkl/wbe · v/V/^V · y yank · / search · Esc
              </span>
            )}
            <button
              type="button"
              onClick={() => engineRef.current?.exitCopyMode()}
              aria-label="退出 Copy Mode"
              className="ml-0.5 rounded-full p-0.5 text-zinc-400 hover:bg-white/[0.1] hover:text-white"
            >
              <X className="size-3" />
            </button>
          </div>
        )}

        {/* REX-35: Offline/Retrying Queued Keystroke Pill (when WaitingCover isn't shown) */}
        {queuedChars > 0 && !waiting?.visible && (
          <div className="absolute bottom-2 left-3 z-[4] flex items-center gap-2 rounded-full border border-amber-400/25 bg-[#16161a]/92 px-2.5 py-0.5 font-mono text-[10.5px] text-amber-200 shadow">
            <span>已缓存 {queuedChars} 字符</span>
            <button
              type="button"
              onClick={() => engineRef.current?.clearInputQueue()}
              className="underline decoration-amber-300/60 hover:text-white"
            >
              Esc 清空
            </button>
          </div>
        )}

        {/* Selection Quote-to-Chat & Copy Floating Pill (Kore rich-block moat) */}
        {selectedText && !copyModeState && (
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
                engineRef.current?.triggerCopySelection()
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

        {status && !waiting?.visible && (
          <div className="pointer-events-none absolute right-3 bottom-2 z-[2] rounded-md border border-white/[0.08] bg-[#141416]/90 px-2 py-0.5 font-mono text-[10px] text-zinc-300 shadow-sm backdrop-blur-xs">
            {status}
          </div>
        )}
      </div>

      {/* Status bar sits ABOVE the mobile key row (which floats on top of the soft keyboard) */}
      {statusBar}
      {mobile && writable && (
        <MobileInput
          send={(d) => engineRef.current?.send(d)}
          setCtrl={(on) => engineRef.current?.setCtrl(on)}
          ctrlArmed={ctrlArmed}
          keyboardUp={kbInset > 0}
          compose={compose}
          onComposeChange={setCompose}
          onUploadFiles={(files) => uploadFiles(files, false)}
          audioSubId={audioSubId}
        />
      )}
    </div>
  )
}
