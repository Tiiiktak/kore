// REX-36, REX-37, REX-38, REX-39, REX-40, REX-41:
// Full TerminalView implementing §6.1 TerminalViewProps & §6.3 CustomEvents:
// - `visible` pause/resume flow control (`term_pause`/`term_resume` + `renderingPaused`, zero scrollback wipe)
// - Non-destructive WaitingCover (scrollback stays 100% scrollable)
// - TerminalSearchBar (⌘F / kore:term-search-open)
// - Vim Copy Mode HUD (⇧⌘C / kore:term-copy-mode-toggle)
// - CursorShaderOverlay + Selection Copy Sheen animation
// - OSC 52 clipboard permission gate banner (Ask / Allow / Deny)
// - Drag-drop multi-file upload & ⌘V screenshot paste to /api/v2/upload with progress capsule
// - Preserves Kore Soft Onyx full-brightness unfocused panes & quick selection copy pill
import { useCallback, useEffect, useRef, useState, type ClipboardEvent, type DragEvent, type ReactNode } from 'react'
import { Copy, Loader2, Moon, Play, ShieldAlert, Upload, X } from 'lucide-react'
import { toast } from 'sonner'
import '@xterm/xterm/css/xterm.css'
import {
  createCursorMetricChannel,
  createKoreTerminal,
  getLastFocusedTerminalWinId,
  type CopyBlockOverlay,
  type CopySheenRect,
  type CursorMetricChannel,
  type DormantState,
  type KoreTerminal,
  type Osc52Request,
  type WaitingState,
} from '@/lib/term/terminal'
import type { ActivityRecord } from '@/lib/term/binary-wire'
import type { CopyModeState } from '@/lib/term/copy-mode'
import type { TerminalMobileHandle } from '@/lib/term/mobile-display'
import { initAudioBridge } from '@/lib/term/audio-bridge'
import { kws } from '@/lib/term/kws'
import { kBlockProgramResume, kBlockWake, TOKEN, type ProgramResumeRecord } from '@/lib/api'
import { inspectPasteSafety, type PasteSafetyReport } from '@/lib/term/paste-guard'
import { withBase } from '@/lib/base'
import type { SessionState } from '@/lib/types'
import { cn } from '@/lib/utils'
import {
  MobileTerminalDock,
  type UploadFilesResult,
} from '@/components/mobile/MobileTerminalDock'
import { TerminalSearchBar } from './TerminalSearchBar'
import { WaitingCover } from './WaitingCover'
import { CursorShaderOverlay } from './CursorShaderOverlay'
import { useKeyboardInset } from '@/hooks/useKeyboardInset'
import { BrandMark } from '@/components/BrandMark'
import { copyText } from '@/lib/clipboard'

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
  mobileKeyboardOpen?: boolean
  onMobileHandle?: (handle: TerminalMobileHandle | null) => void
  reloadKey?: number
  statusBar?: ReactNode
  cwd?: string
  sessionState?: SessionState
  provider?: string
  boundSessionId?: string
  onWake?: () => Promise<void> | void
  onProgramBgChange?: (bgHex: string | null) => void
  onActivityEvent?: (records: ActivityRecord[]) => void
}

const SUPPRESSED_TERM_STATES = new Set(['idle', 'busy', 'waiting', 'done', 'dormant'])

const DORMANT_PROVIDER_LABELS: Record<string, string> = {
  claude: 'Claude',
  'claude-code': 'Claude',
  codex: 'Codex',
  ducx: 'Codex',
  agy: 'AGY',
  antigravity: 'AGY',
  opencode: 'OpenCode',
  kiro: 'Kiro',
  gemini: 'Gemini',
  aider: 'Aider',
  acp: 'ACP',
}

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

  let res = await fetch(withBase(`/api/v2/upload?${qs.toString()}`), {
    method: 'POST',
    headers,
    body: file,
  })

  // Fallback to JSON base64 payload if backend rejects raw binary Content-Type
  if (res.status === 400 || res.status === 415) {
    const data_b64 = await fileToBase64(file)
    res = await fetch(withBase('/api/v2/upload'), {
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
  mobileKeyboardOpen,
  onMobileHandle,
  reloadKey = 0,
  statusBar,
  cwd,
  sessionState,
  provider,
  boundSessionId,
  onWake,
  onProgramBgChange,
  onActivityEvent,
}: TerminalViewProps) {
  const hostRef = useRef<HTMLDivElement>(null)
  const engineRef = useRef<KoreTerminal | null>(null)
  const focusedRef = useRef(focused)
  focusedRef.current = focused
  const writableRef = useRef(writable)
  writableRef.current = writable
  const sessionStateRef = useRef(sessionState)
  sessionStateRef.current = sessionState
  const onMobileHandleRef = useRef(onMobileHandle)
  onMobileHandleRef.current = onMobileHandle
  const onWakeRef = useRef(onWake)
  onWakeRef.current = onWake
  const dormantRef = useRef<DormantState | null>(null)
  const wakingRef = useRef(false)
  // Live-wake suppression: once `session_woken` arrives or handleWake() succeeds, ignore a
  // stale roster `sessionState === 'dormant'` until the roster transitions away (or a fresh
  // backend `session_dormant` event arrives).
  const wokenLocallyRef = useRef(false)
  const prevSessionStateRef = useRef<SessionState | undefined>(sessionState)

  const [status, setStatus] = useState('')
  const [ctrlArmed, setCtrlArmed] = useState(false)
  const [compose, setCompose] = useState(false)
  const [ready, setReady] = useState(false)
  const [selectedText, setSelectedText] = useState('')
  const [waiting, setWaiting] = useState<WaitingState | null>(null)
  const [dormant, setDormant] = useState<DormantState | null>(null)
  const [resumeRecord, setResumeRecord] = useState<ProgramResumeRecord | null>(null)
  const [liveWoken, setLiveWoken] = useState(false)
  const [waking, setWaking] = useState(false)
  const [pendingPaste, setPendingPaste] = useState<{ text: string; report: PasteSafetyReport } | null>(null)
  const [queuedChars, setQueuedChars] = useState(0)
  const [searchOpen, setSearchOpen] = useState(false)
  const [searchMatch, setSearchMatch] = useState({ resultIndex: -1, resultCount: 0 })
  const [copyModeState, setCopyModeState] = useState<CopyModeState | null>(null)
  const [copyBlockRect, setCopyBlockRect] = useState<CopyBlockOverlay | null>(null)
  const [osc52Req, setOsc52Req] = useState<Osc52Request | null>(null)
  const [sheenRect, setSheenRect] = useState<CopySheenRect | null>(null)
  const [dragOver, setDragOver] = useState(false)
  const [uploadProgress, setUploadProgress] = useState<UploadProgress | null>(null)
  const [hasProgramBg, setHasProgramBg] = useState(false)
  const [pinchZoomFont, setPinchZoomFont] = useState<number | null>(null)
  const [mobileHandle, setMobileHandle] = useState<TerminalMobileHandle | null>(null)

  // Imperative zero-re-render cursor channel for CursorShaderOverlay (REX-40 perf fix!)
  const cursorChannelRef = useRef<CursorMetricChannel | null>(null)
  if (!cursorChannelRef.current) {
    cursorChannelRef.current = createCursorMetricChannel()
  }
  const onProgramBgChangeRef = useRef(onProgramBgChange)
  onProgramBgChangeRef.current = onProgramBgChange
  const onActivityEventRef = useRef(onActivityEvent)
  onActivityEventRef.current = onActivityEvent

  const kbInset = useKeyboardInset()
  const effectiveMobileKbOpen = mobileKeyboardOpen ?? kbInset > 0
  const sheenTimerRef = useRef<ReturnType<typeof setTimeout> | 0>(0)
  const pinchBadgeTimerRef = useRef<ReturnType<typeof setTimeout> | 0>(0)
  const dragDepthRef = useRef(0)

  // Non-destructive wake: explicit `onWake` when wired by TabGroupPanel, otherwise a built-in
  // POST /api/v2/blocks/wake fallback so FloatingPanes / QuickTerminal work seamlessly.
  const wakeUp = async () => {
    if (wakingRef.current) return
    if (!writableRef.current) return
    wakingRef.current = true
    setWaking(true)
    setDormant((prev) => (prev ? { ...prev, waking: true } : prev))
    try {
      if (onWakeRef.current) {
        await onWakeRef.current()
      } else {
        await kBlockWake(nodeIp, name)
      }
      // Wake accepted: immediately leave dormant UI and suppress a stale roster `dormant`
      // state so the banner never re-locks before the roster refreshes.
      wokenLocallyRef.current = true
      setLiveWoken(true)
      dormantRef.current = null
      setDormant(null)
      engineRef.current?.setDormant?.(null)
    } catch (err) {
      toast.error('唤醒失败', {
        description: err instanceof Error ? err.message : String(err),
      })
    } finally {
      wakingRef.current = false
      setWaking(false)
      setDormant((prev) => (prev ? { ...prev, waking: false } : prev))
      requestAnimationFrame(() => engineRef.current?.focus(!mobile))
    }
  }
  const wakeUpRef = useRef(wakeUp)
  wakeUpRef.current = wakeUp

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
    setDormant(null)
    setWaking(false)
    dormantRef.current = null
    wakingRef.current = false
    wokenLocallyRef.current = false
    setLiveWoken(false)
    prevSessionStateRef.current = sessionStateRef.current
    setQueuedChars(0)
    setCopyModeState(null)
    setCopyBlockRect(null)
    setOsc52Req(null)
    setHasProgramBg(false)
    onProgramBgChangeRef.current?.(null)
    cursorChannelRef.current?.push(null)

    const engine = createKoreTerminal(
      host,
      { node_ip: nodeIp, name, writable: writableRef.current, window: tmuxWindow, pane: tmuxPane },
      (msg) => setStatus(formatTermStatus(msg)),
      winId,
      setCtrlArmed,
      () => setReady(true),
      (sel) => setSelectedText(sel.trim()),
      {
        mobile,
        visible,
        onWaitingState: setWaiting,
        onDormantChange: (st) => {
          if (st) {
            // A brand-new backend `session_dormant` event arrived: release local wake
            // suppression so the dormant banner can lock again.
            wokenLocallyRef.current = false
            setLiveWoken(false)
          } else if (sessionStateRef.current === 'dormant') {
            // Live `session_woken` arrived while roster still says `dormant`: suppress the
            // stale roster state until the roster catches up.
            wokenLocallyRef.current = true
            setLiveWoken(true)
          }
          dormantRef.current = st
          setDormant(st)
          if (!st) {
            wakingRef.current = false
            setWaking(false)
          }
        },
        onRequestWake: () => {
          void wakeUpRef.current()
        },
        onQueuedCount: setQueuedChars,
        onCopyModeChange: (st) => setCopyModeState(st.active ? st : null),
        onCopyBlockOverlay: setCopyBlockRect,
        onProgramBgChange: (bg) => {
          setHasProgramBg(Boolean(bg))
          onProgramBgChangeRef.current?.(bg)
        },
        onActivityEvent: (recs) => onActivityEventRef.current?.(recs),
        onOsc52Prompt: setOsc52Req,
        onCursorChange: (metric) => {
          // Imperative push directly to canvas overlay -> ZERO React re-renders of TerminalView!
          cursorChannelRef.current?.push(metric)
        },
        onSearchResults: setSearchMatch,
        onPinchZoomBadge: (fontPx) => {
          if (pinchBadgeTimerRef.current) {
            clearTimeout(pinchBadgeTimerRef.current)
            pinchBadgeTimerRef.current = 0
          }
          if (fontPx !== null) {
            setPinchZoomFont(fontPx)
          } else {
            pinchBadgeTimerRef.current = setTimeout(() => {
              pinchBadgeTimerRef.current = 0
              setPinchZoomFont(null)
            }, 650)
          }
        },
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
    const handle = engine.getMobileHandle()
    handle.setKeyboardOpen(effectiveMobileKbOpen)
    setMobileHandle(handle)
    onMobileHandleRef.current?.(handle)
    if (focusedRef.current) engine.focus(!mobile)
    else engine.blur()

    // Fit container dimensions cleanly on ResizeObserver (remote resize is debounced inside terminal.ts)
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
      if (pinchBadgeTimerRef.current) {
        clearTimeout(pinchBadgeTimerRef.current)
        pinchBadgeTimerRef.current = 0
      }
      ro.disconnect()
      setMobileHandle(null)
      onMobileHandleRef.current?.(null)
      onProgramBgChangeRef.current?.(null)
      cursorChannelRef.current?.push(null)
      engine.dispose()
      engineRef.current = null
    }
    // `writable` is synced imperatively via `engine.setWritable(writable)` below so transient
    // roster flickers NEVER destroy & recreate the live KoreTerminal instance!
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [nodeIp, name, winId, tmuxWindow, tmuxPane, reloadKey])

  useEffect(() => {
    engineRef.current?.setWritable(writable)
  }, [writable])

  useEffect(() => {
    engineRef.current?.getMobileHandle().setKeyboardOpen(effectiveMobileKbOpen)
  }, [effectiveMobileKbOpen])

  useEffect(() => {
    const e = engineRef.current
    if (!e) return
    if (focused) e.focus(!mobile)
    else e.blur()
  }, [focused, mobile])

  useEffect(() => {
    engineRef.current?.setVisible(visible)
  }, [visible])

  // P0-4: Live-sync mobile env transitions (e.g. resizing desktop window narrow <-> wide)
  useEffect(() => {
    engineRef.current?.setMobile(mobile)
  }, [mobile])

  // Clear local wake suppression once the roster transitions away from `dormant`
  // (a fresh backend `session_dormant` event clears it in `onDormantChange` above).
  useEffect(() => {
    const prev = prevSessionStateRef.current
    prevSessionStateRef.current = sessionState
    if (prev === 'dormant' && sessionState !== 'dormant' && wokenLocallyRef.current) {
      wokenLocallyRef.current = false
      setLiveWoken(false)
    }
  }, [sessionState])

  // Sync roster-declared dormancy into the engine (covers QuickTerminal and initial paint
  // before the stream's `session_dormant` APC event arrives).
  useEffect(() => {
    const e = engineRef.current
    if (!e?.setDormant) return
    if (sessionState === 'dormant') {
      if (wokenLocallyRef.current) return
      if (!dormantRef.current?.active) {
        e.setDormant({
          active: true,
          provider: provider || undefined,
          boundSessionId: boundSessionId || undefined,
          cwd: cwd || undefined,
        })
      }
    } else if (sessionState && sessionState !== 'dormant') {
      if (dormantRef.current?.active) e.setDormant(null)
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sessionState, provider, boundSessionId, cwd, reloadKey])

  // §6.3 Cross-Pane CustomEvents: search, copy mode, insert-text (works in docked, Floating, & QuickTerminal!)
  useEffect(() => {
    const matchesTarget = (detail?: { winId?: string }) =>
      detail?.winId
        ? detail.winId === winId
        : focusedRef.current || getLastFocusedTerminalWinId() === winId

    const onSearchOpen = (ev: Event) => {
      const detail = (ev as CustomEvent<{ winId?: string }>).detail
      if (matchesTarget(detail)) setSearchOpen(true)
    }
    const onCopyToggle = (ev: Event) => {
      const detail = (ev as CustomEvent<{ winId?: string }>).detail
      if (matchesTarget(detail)) engineRef.current?.toggleCopyMode()
    }
    const onInsertText = (ev: Event) => {
      const detail = (ev as CustomEvent<{ text?: string; winId?: string; handled?: boolean }>).detail
      if (!detail || detail.handled || !detail.text || !writableRef.current) return
      if (!matchesTarget(detail)) return
      const ok = engineRef.current?.insertText(detail.text) ?? false
      if (ok) {
        detail.handled = true
        window.dispatchEvent(
          new CustomEvent('kore:term-insert-ack', {
            detail: { winId, text: detail.text, ok: true },
          }),
        )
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

  // Parallel multi-file upload to `/api/v2/upload` preserving deterministic index order
  const uploadFiles = useCallback(
    async (files: File[], autoInject = true): Promise<UploadFilesResult> => {
      if (!writable || files.length === 0) {
        return { escapedPaths: [], failedIndices: [], errors: [] }
      }
      setUploadProgress({ total: files.length, done: 0, currentName: files[0].name || 'file' })
      let completed = 0
      const slots: Array<{ ok: boolean; path?: string; error?: string }> = new Array(files.length)

      await Promise.all(
        files.map(async (file, idx) => {
          try {
            const escaped = await uploadSingleFileToSession(file, nodeIp, name, cwd)
            slots[idx] = { ok: true, path: escaped }
          } catch (err) {
            slots[idx] = {
              ok: false,
              error: `${file.name || 'file'}: ${err instanceof Error ? err.message : String(err)}`,
            }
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

      const escapedPaths: string[] = []
      const failedIndices: number[] = []
      const errors: string[] = []
      for (let i = 0; i < slots.length; i++) {
        const s = slots[i]
        if (s?.ok && s.path) {
          escapedPaths.push(s.path)
        } else {
          failedIndices.push(i)
          if (s?.error) errors.push(s.error)
        }
      }

      setUploadProgress(null)
      if (escapedPaths.length > 0 && autoInject) {
        engineRef.current?.insertText(escapedPaths.join(' ') + ' ')
        toast.success(`已上传 ${escapedPaths.length} 个文件并插入路径`)
      }
      if (errors.length > 0 && autoInject) {
        toast.error('部分文件上传失败', { description: errors[0] })
      }
      return { escapedPaths, failedIndices, errors }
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
      return
    }
    // Safe multi-line / control-sequence paste guard (skip non-terminal inputs like search bar)
    const target = e.target as Element | null
    if (target && !target.closest('.xterm') && target.closest('input, textarea, select')) {
      return
    }
    const text = e.clipboardData.getData('text/plain')
    if (!text) return
    const report = inspectPasteSafety(text)
    const inBracketed = engineRef.current?.isBracketedPasteActive() ?? false
    if (report.hasDangerousControl || (report.hasNewline && !inBracketed)) {
      e.preventDefault()
      e.stopPropagation()
      setPendingPaste({ text, report })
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

  const audioSubKey =
    winId +
    '|' +
    nodeIp +
    '/' +
    name +
    (tmuxWindow != null ? '#' + tmuxWindow + (tmuxPane != null ? '.' + tmuxPane : '') : '')
  const getAudioSubId = useCallback(() => kws.subNumFor(audioSubKey), [audioSubKey])

  const recordTermFocus = () => {
    if (typeof window !== 'undefined') {
      ;(window as unknown as { __koreLastFocusedTermWinId?: string }).__koreLastFocusedTermWinId =
        winId
    }
  }

  const isDormant = Boolean(dormant?.active || (sessionState === 'dormant' && !liveWoken))

  // Fetch verified OSC 7577 program-resume metadata from Rust daemon when session is dormant
  useEffect(() => {
    if (!isDormant) {
      setResumeRecord(null)
      return
    }
    let alive = true
    void kBlockProgramResume(nodeIp, name)
      .then((res) => {
        if (!alive || !res.ok || !Array.isArray(res.records)) return
        const trusted = res.records.find((r) => r.trusted) || res.records[0] || null
        setResumeRecord(trusted)
      })
      .catch(() => {})
    return () => {
      alive = false
    }
  }, [isDormant, nodeIp, name])

  const wakingNow = waking || Boolean(dormant?.waking)
  const dormantProviderRaw = String(dormant?.provider || provider || '').trim().toLowerCase()
  const dormantIsShell = !dormantProviderRaw || dormantProviderRaw === 'shell'
  const dormantCwd = (dormant?.cwd || cwd || '').trim()
  const dormantProviderLabel = DORMANT_PROVIDER_LABELS[dormantProviderRaw] || dormantProviderRaw
  const dormantHint =
    resumeRecord?.trusted && resumeRecord.command?.length
      ? `${resumeRecord.app || dormantProviderLabel} · OSC 7577 已验证恢复 (${resumeRecord.command.slice(0, 3).join(' ')})`
      : dormantIsShell
        ? `Shell${dormantCwd ? ` · ${dormantCwd}` : ''}`
        : dormant?.boundSessionId || boundSessionId
          ? `${dormantProviderLabel} · 可恢复对话`
          : `${dormantProviderLabel} · 可恢复会话`

  return (
    <div
      className={cn(
        'flex size-full flex-col overflow-hidden',
        onProgramBgChange || hasProgramBg ? 'bg-transparent' : 'bg-[var(--term-bg)]',
      )}
      onFocusCapture={recordTermFocus}
      onPointerDownCapture={recordTermFocus}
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
          data-ready={ready ? 'true' : 'false'}
          className={cn(
            "tw-host absolute inset-0 overflow-hidden [&.scroll]:overflow-auto [&:not([data-ready='true'])_.xterm-cursor-layer]:opacity-0 [&[data-custom-cursor='true']_.xterm-cursor-layer]:opacity-0 [&_.xterm]:!bg-transparent [&_.xterm-viewport]:!bg-transparent",
            mobile ? '[&_.xterm]:px-1 [&_.xterm]:pt-0.5' : '[&_.xterm]:px-2.5 [&_.xterm]:pt-1.5',
          )}
        />

        {/* 2-finger Pinch-to-Zoom live font size badge */}
        {pinchZoomFont !== null && (
          <div
            aria-live="polite"
            className="border-border/80 bg-popover/90 text-foreground pointer-events-none absolute top-3 left-1/2 z-[6] -translate-x-1/2 rounded-full border px-3 py-1 font-mono text-[12px] font-medium shadow-md backdrop-blur-md"
          >
            {pinchZoomFont}px
          </div>
        )}

        {/* REX-40: Imperative Zero-Re-Render Cursor Overlay & Trail Shaders */}
        <CursorShaderOverlay channel={cursorChannelRef.current} />

        {/* REX-39: True rectangular visual-block (Ctrl+V) selection highlight overlay */}
        {copyBlockRect && (
          <>
            <div
              aria-hidden
              data-copy-block-overlay="true"
              className="pointer-events-none absolute z-[3] rounded-[2px] border border-amber-400/80 bg-amber-400/25"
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
                className="pointer-events-none absolute z-[3] rounded-[1px] bg-amber-400/60 ring-1 ring-amber-300"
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

        {/* REX-40: Selection Copy Sheen animated highlight sweep (Light & Dark tone adaptive) */}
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
            <div
              className="kore-copy-sheen size-full rounded-sm"
              style={{
                backgroundImage:
                  sheenRect.tone === 'light'
                    ? 'linear-gradient(110deg, transparent 20%, rgba(28, 30, 26, 0.22) 50%, transparent 80%)'
                    : 'linear-gradient(110deg, transparent 20%, rgba(255, 255, 255, 0.28) 50%, transparent 80%)',
              }}
            />
          </div>
        )}

        {/* Initial Connecting Overlay (suppressed while dormant — scrollback stays visible) */}
        {!ready && !waiting?.visible && !isDormant && (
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
          state={isDormant ? null : waiting}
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
            requestAnimationFrame(() => {
              engineRef.current?.focus(!mobile)
              if (!mobile) {
                const ta = hostRef.current?.querySelector('.xterm-helper-textarea') as HTMLElement | null
                ta?.focus({ preventScroll: true })
              }
            })
          }}
        />

        {/* REX-38: OSC 52 Clipboard Permission Gate Banner */}
        {osc52Req && (
          <div
            role="alertdialog"
            aria-label="剪贴板权限请求"
            className="border-border/80 bg-popover/95 text-popover-foreground dark:border-white/[0.12] absolute top-3 left-1/2 z-[8] flex w-[min(92%,420px)] -translate-x-1/2 flex-col gap-2 rounded-[14px] border p-3 text-[12px] shadow-xl backdrop-blur-md"
          >
            <div className="flex items-start gap-2">
              <ShieldAlert className="mt-0.5 size-4 shrink-0 text-amber-500 dark:text-amber-400" />
              <div className="min-w-0 flex-1">
                <div className="font-medium">
                  {osc52Req.kind === 'read'
                    ? '终端程序请求读取剪贴板 (OSC 52)'
                    : '终端程序请求写入剪贴板 (OSC 52)'}
                </div>
                {osc52Req.preview && (
                  <div className="bg-muted text-foreground/90 mt-1 truncate rounded px-2 py-0.5 font-mono text-[11px]">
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
                className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground min-h-[28px] rounded-full px-2.5 py-1 text-[11px]"
              >
                拒绝
              </button>
              <button
                type="button"
                onClick={() => {
                  osc52Req.respond(true)
                  setOsc52Req(null)
                }}
                className="bg-foreground/10 text-foreground hover:bg-foreground/16 min-h-[28px] rounded-full px-2.5 py-1 text-[11px] font-medium"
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
                  className="bg-foreground text-background min-h-[28px] rounded-full px-2.5 py-1 text-[11px] font-medium hover:opacity-90"
                >
                  始终允许
                </button>
              )}
            </div>
          </div>
        )}

        {/* REX-41: Drag-and-Drop File Upload Target Overlay */}
        {dragOver && (
          <div className="pointer-events-none absolute inset-2 z-[7] flex flex-col items-center justify-center gap-2 rounded-[12px] border-2 border-dashed border-sky-500/70 bg-sky-500/15 text-sky-950 backdrop-blur-[2px] dark:bg-sky-950/40 dark:text-sky-100">
            <Upload className="size-7 text-sky-600 dark:text-sky-300" />
            <div className="text-[13px] font-medium">松开上传文件并插入转义路径</div>
            {cwd && (
              <div className="max-w-[80%] truncate font-mono text-[11px] text-sky-800/80 dark:text-sky-200/80">
                {cwd}
              </div>
            )}
          </div>
        )}

        {/* REX-41: Upload Progress Capsule */}
        {uploadProgress && (
          <div
            aria-live="polite"
            className="border-border/80 bg-popover/95 text-popover-foreground dark:border-white/[0.12] pointer-events-none absolute top-3 left-1/2 z-[7] flex max-w-[calc(100%-24px)] -translate-x-1/2 items-center gap-2 rounded-full border px-3 py-1 text-[11.5px] shadow-lg backdrop-blur-md"
          >
            <Upload className="size-3.5 shrink-0 animate-pulse text-sky-500 dark:text-sky-400" />
            <span className="truncate">
              上传中 {uploadProgress.done}/{uploadProgress.total} ·{' '}
              <span className="text-muted-foreground font-mono">{uploadProgress.currentName}</span>
            </span>
          </div>
        )}

        {/* REX-39: Client-side 0-RTT Vim Copy Mode HUD */}
        {copyModeState && (
          <div
            aria-live="polite"
            className="bg-popover/95 text-popover-foreground absolute bottom-2 left-3 z-[6] flex max-w-[calc(100%-24px)] items-center gap-2 rounded-full border border-amber-500/40 px-3 py-1 font-mono text-[11px] shadow-lg backdrop-blur-md"
          >
            <span className="shrink-0 rounded-full bg-amber-500/15 px-2 py-0.5 text-[10px] font-semibold tracking-wider text-amber-700 dark:text-amber-300">
              -- {copyModeBadge} --
            </span>
            <span className="text-muted-foreground shrink-0 tabular-nums">
              {copyModeState.cursor.row + 1}:{copyModeState.cursor.col + 1}
            </span>
            {copyModeState.countBuffer && (
              <span className="shrink-0 text-sky-600 dark:text-sky-300">{copyModeState.countBuffer}</span>
            )}
            {copyModeState.pendingOp && (
              <span className="shrink-0 text-amber-700 dark:text-amber-300">{copyModeState.pendingOp}_</span>
            )}
            {copyModeState.searchActive ? (
              <span className="truncate text-emerald-700 dark:text-emerald-300">
                {copyModeState.searchDir === 1 ? '/' : '?'}
                {copyModeState.searchQuery}
                <span className="animate-pulse">▎</span>
              </span>
            ) : copyModeState.statusMessage ? (
              <span className="text-foreground/85 truncate">{copyModeState.statusMessage}</span>
            ) : (
              <span className="text-muted-foreground hidden truncate sm:inline">
                hjkl/wbe · v/V/^V · y yank · / search · Esc
              </span>
            )}
            <button
              type="button"
              onClick={() => engineRef.current?.exitCopyMode()}
              aria-label="退出 Copy Mode"
              className="text-muted-foreground hover:bg-foreground/10 hover:text-foreground ml-0.5 flex size-6 shrink-0 items-center justify-center rounded-full touch:size-8"
            >
              <X className="size-3.5" />
            </button>
          </div>
        )}

        {/* REX-35: Offline/Retrying Queued Keystroke Pill (positioned top-left so it NEVER overlaps bottom status/error footer) */}
        {queuedChars > 0 && !waiting?.visible && (
          <div
            aria-live="polite"
            className={cn(
              'bg-popover/95 absolute left-3 z-[4] flex items-center gap-2 rounded-full border border-amber-500/35 px-2.5 py-0.5 font-mono text-[10.5px] text-amber-800 shadow-md backdrop-blur-md dark:text-amber-200',
              searchOpen ? 'top-13' : 'top-2',
            )}
          >
            <span>已缓存 {queuedChars} 字符</span>
            <button
              type="button"
              onClick={() => engineRef.current?.clearInputQueue()}
              className="underline decoration-amber-600/60 hover:text-foreground dark:decoration-amber-300/60"
            >
              Esc 清空
            </button>
          </div>
        )}

        {/* Selection Quick-Copy Floating Pill */}
        {selectedText && !copyModeState && (
          <div className="border-border/80 bg-popover/95 text-popover-foreground dark:border-white/[0.12] absolute right-3 bottom-9 z-[4] flex items-center gap-1 rounded-full border p-1 text-[11.5px] shadow-lg backdrop-blur-md">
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
              className="bg-foreground/10 text-foreground hover:bg-foreground/16 inline-flex min-h-[28px] items-center gap-1.5 rounded-full px-2.5 font-medium transition-colors touch:min-h-[36px]"
            >
              <Copy className="size-3.5" />
              <span>复制选区</span>
            </button>
          </div>
        )}

        {/* Safe multi-line / control-byte paste confirmation (aligned with Rex/Ghostty) */}
        {pendingPaste && (
          <div className="pointer-events-none absolute inset-x-0 bottom-3 z-[8] flex justify-center px-3">
            <div
              role="dialog"
              aria-label="确认粘贴多行或控制字符内容"
              className="border-border/80 bg-popover/95 text-popover-foreground pointer-events-auto flex w-full max-w-[460px] flex-col gap-2 rounded-xl border p-3 text-xs shadow-2xl backdrop-blur-md"
            >
              <div className="flex items-center justify-between gap-2">
                <span className="flex items-center gap-1.5 font-medium text-[var(--warn)]">
                  <ShieldAlert className="size-3.5 shrink-0" />
                  <span>
                    确认粘贴 {pendingPaste.report.lineCount} 行内容（{pendingPaste.report.byteLength} 字节）？
                  </span>
                </span>
                <button
                  type="button"
                  onClick={() => setPendingPaste(null)}
                  className="text-muted-foreground hover:text-foreground rounded p-0.5"
                  aria-label="取消粘贴"
                >
                  <X className="size-3.5" />
                </button>
              </div>
              <pre className="bg-background/80 border-border/60 max-h-28 overflow-auto rounded-lg border px-2.5 py-1.5 font-mono text-[11px] leading-snug whitespace-pre-wrap text-foreground/90">
                {pendingPaste.report.preview}
              </pre>
              <div className="flex items-center justify-end gap-2">
                <button
                  type="button"
                  onClick={() => {
                    setPendingPaste(null)
                    engineRef.current?.focus(true)
                  }}
                  className="border-border text-muted-foreground hover:text-foreground rounded-md border px-2.5 py-1 text-[11.5px]"
                >
                  取消
                </button>
                <button
                  type="button"
                  onClick={() => {
                    const text = pendingPaste.text
                    setPendingPaste(null)
                    const inBracketed = engineRef.current?.isBracketedPasteActive() ?? false
                    const payload = inBracketed ? `\x1b[200~${text}\x1b[201~` : text.replace(/\r?\n/g, '\r')
                    engineRef.current?.insertText(payload)
                    engineRef.current?.focus(true)
                  }}
                  className="bg-[var(--claude)] rounded-md px-2.5 py-1 text-[11.5px] font-medium text-white hover:opacity-90"
                >
                  确认粘贴
                </button>
              </div>
            </div>
          </div>
        )}

        {/* Immortal dormancy: non-destructive bottom divider banner. The wrapper is pointer-events-none
            so the full preserved scrollback/selection above stays usable; only the capsule opts in. */}
        {isDormant && (
          <div className="pointer-events-none absolute inset-x-0 bottom-3 z-[5] flex justify-center px-3">
            <div
              role="status"
              aria-live="polite"
              className="border-border/80 bg-popover/95 text-popover-foreground dark:border-white/[0.12] pointer-events-auto flex max-w-full items-center gap-2 rounded-full border py-1 pr-1 pl-2.5 text-[11.5px] shadow-xl backdrop-blur-md"
            >
              <span className="text-st-dormant bg-st-dormant-bg inline-flex shrink-0 items-center gap-1 rounded-full px-2 py-0.5 text-[10.5px] font-semibold">
                <Moon className="size-3 shrink-0" aria-hidden />
                <span>已休眠</span>
              </span>
              {writable ? (
                <span className="text-muted-foreground hidden shrink-0 sm:inline">历史已保留</span>
              ) : (
                <span className="text-muted-foreground shrink-0">只读模式 · 历史已保留</span>
              )}
              <span aria-hidden className="bg-border/80 hidden h-3.5 w-px shrink-0 sm:inline-block" />
              <span className="text-foreground/85 hidden min-w-0 truncate font-mono text-[11px] md:inline">
                {dormantHint}
              </span>
              {writable && (
                <button
                  type="button"
                  disabled={wakingNow}
                  onClick={(e) => {
                    e.stopPropagation()
                    void wakeUpRef.current()
                  }}
                  onMouseDown={(e) => e.preventDefault()}
                  className="bg-st-dormant text-background hover:opacity-90 disabled:opacity-70 inline-flex min-h-[26px] shrink-0 items-center gap-1.5 rounded-full px-2.5 py-1 text-[11px] font-medium transition-opacity touch:min-h-[34px]"
                >
                  {wakingNow ? (
                    <Loader2 className="size-3 shrink-0 animate-spin" aria-hidden />
                  ) : (
                    <Play className="size-3 shrink-0 fill-current" aria-hidden />
                  )}
                  <span className="sm:hidden">{wakingNow ? '正在唤醒…' : '点击唤醒'}</span>
                  <span className="hidden sm:inline">
                    {wakingNow ? '正在唤醒…' : '按 Enter 或点击唤醒'}
                  </span>
                </button>
              )}
            </div>
          </div>
        )}

        {status && !waiting?.visible && !isDormant && (
          <div
            aria-live="polite"
            className="border-border/70 bg-popover/90 text-muted-foreground pointer-events-none absolute right-3 bottom-2 z-[2] max-w-[calc(100%-24px)] truncate rounded-md border px-2 py-0.5 font-mono text-[10px] shadow-sm backdrop-blur-xs"
          >
            {status}
          </div>
        )}
      </div>

      {/* Status bar sits ABOVE the mobile key row (which floats on top of the soft keyboard) */}
      {statusBar}
      {mobile && writable && !onMobileHandle && (
        <MobileTerminalDock
          send={(d) => engineRef.current?.send(d)}
          setCtrl={(on) => engineRef.current?.setCtrl(on)}
          ctrlArmed={ctrlArmed}
          keyboardUp={effectiveMobileKbOpen}
          compose={compose}
          onComposeChange={setCompose}
          onUploadFiles={(files) => uploadFiles(files, false)}
          getAudioSubId={getAudioSubId}
          mobileHandle={mobileHandle}
          winId={winId}
          nodeIp={nodeIp}
          name={name}
        />
      )}
    </div>
  )
}
