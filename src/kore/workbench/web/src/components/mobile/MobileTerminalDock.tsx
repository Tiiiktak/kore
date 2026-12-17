// Convergent REX + HAPI + VibeTunnel + Termius Mobile Terminal Dock.
// - Contextual Agent Approval Strip when session is `waiting` (1 允许 / 2 总是允许 / 3 拒绝 / y / n / Esc 中断)
// - Tier 1: Hybrid Quick Input Bar (16px CJK/Voice-safe auto-growing textarea, Bracketed Paste send,
//   [Direct ⌨] explicit PTY keyboard toggle, [📎] file/image attach, swipe-up full Compose Drawer)
// - Tier 2: Compact horizontal-scroll-safe Thumb Accessory Key Bar (Esc, Tab, ⇧Tab, Sticky/Lockable
//   Ctrl & Alt with underline lock indicator, ^C, REX <ArrowJoystick />, hold-repeat ⌫, [⌨⌄], [⋯])
// - [⋯] Bottom Sheet: Display Sync Mode (pan/zoom/fit + remoteCols×remoteRows + A-/A+), Selection Mode,
//   REX Keyboard Toggles (openKeyboardManually / autocorrect / keepKeyboardOpen), Ctrl-Alpha ^A..^Z grid,
//   Agent Slash Commands, Symbol Characters, Nav/Del keys, and PCM16k Mic / Undo Close utilities.
import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
  type TouchEvent as ReactTouchEvent,
} from 'react'
import {
  ArrowBigUp,
  ChevronDown,
  CornerDownLeft,
  Delete,
  Ellipsis,
  Keyboard,
  Maximize2,
  Mic,
  Minimize2,
  Minus,
  Paperclip,
  Plus,
  Search,
  SendHorizontal,
  Square,
  TextSelect,
  Undo2,
  X,
} from 'lucide-react'
import { toast } from 'sonner'
import { cn } from '@/lib/utils'
import { useActivityStore } from '@/lib/activity'
import { useClientRuntime } from '@/lib/runtime/client-runtime'
import { useVisualViewport } from '@/hooks/useVisualViewport'
import {
  clampMobileFontSize,
  loadMobileDisplayMode,
  loadMobileKeyboardPrefs,
  saveMobileDisplayMode,
  saveMobileKeyboardPrefs,
  type MobileDisplayMode,
  type MobileKeyboardPrefs,
  type ModifierState,
  type TerminalMobileHandle,
  type TerminalMobileState,
} from '@/lib/term/mobile-display'
import { createMicBridge, playNotifySound, type MicBridgeHandle } from '@/lib/term/audio-bridge'
import { ArrowJoystick, type ArrowDirection } from './ArrowJoystick'

export interface UploadFilesResult {
  escapedPaths: string[]
  failedIndices: number[]
  errors: string[]
}

export interface MobileTerminalDockProps {
  /** Shared mobile terminal controller from TerminalView (preferred). */
  mobileHandle?: TerminalMobileHandle | null
  /** Legacy/fallback raw PTY sender when mobileHandle is not yet attached. */
  send?: (data: string) => void
  /** Legacy/fallback Ctrl arm callback. */
  setCtrl?: (on: boolean) => void
  /** Legacy/fallback Ctrl armed flag. */
  ctrlArmed?: boolean
  /** Override soft-keyboard open state (defaults to useVisualViewport().keyboardOpen). */
  keyboardUp?: boolean
  /** Controlled expanded Compose Drawer state (optional). */
  compose?: boolean
  onComposeChange?: (open: boolean) => void
  /** Multi-file/image upload handler returning escaped remote paths. */
  onUploadFiles?: (files: File[]) => Promise<string[] | UploadFilesResult>
  /** Optional live session status (e.g. 'waiting' | 'busy' | 'idle') for contextual approval strip. */
  sessionStatus?: string
  /** Optional session coordinates used to resolve waiting/blocked status when sessionStatus is omitted. */
  nodeIp?: string
  name?: string
  /** Optional terminal window id for triggering search / copy mode events. */
  winId?: string
  /** Optional audio stream subscription resolver for PCM16k mic. */
  audioSubId?: number
  getAudioSubId?: () => number
  className?: string
}

type ModifierMode = ModifierState
type SheetTab = 'settings' | 'ctrl' | 'slash' | 'symbols'

interface AttachedFile {
  id: string
  file: File
  previewUrl?: string
}

const MAX_ATTACHMENTS = 10
const DOUBLE_TAP_MS = 380
const REPEAT_INITIAL_DELAY_MS = 320
const REPEAT_INTERVAL_MS = 70
const REPEAT_DRAG_CANCEL_PX = 10

const APPROVAL_CHIPS: readonly { id: string; label: string; seq: string; accent?: 'ok' | 'bad' }[] = [
  { id: '1', label: '1 允许', seq: '1\r', accent: 'ok' },
  { id: '2', label: '2 总是允许', seq: '2\r', accent: 'ok' },
  { id: '3', label: '3 拒绝', seq: '3\r', accent: 'bad' },
  { id: 'y', label: 'y', seq: 'y\r' },
  { id: 'n', label: 'n', seq: 'n\r' },
  { id: 'esc', label: 'Esc 中断', seq: '\x1b', accent: 'bad' },
]

const AGENT_SLASH_COMMANDS: readonly { cmd: string; desc: string }[] = [
  { cmd: '/compact', desc: '压缩上下文' },
  { cmd: '/clear', desc: '清空对话' },
  { cmd: '/model', desc: '切换模型' },
  { cmd: '/status', desc: '会话状态' },
  { cmd: '/cost', desc: '用量消耗' },
  { cmd: '/exit', desc: '退出代理' },
]

const SYMBOL_CHARS: readonly { label: string; seq: string; title: string }[] = [
  { label: '~', seq: '~', title: '波浪号 ~' },
  { label: '|', seq: '|', title: '管道 |' },
  { label: '/', seq: '/', title: '斜杠 /' },
  { label: '\\', seq: '\\', title: '反斜杠 \\' },
  { label: '`', seq: '`', title: '反引号 `' },
  { label: '-', seq: '-', title: '连字符 -' },
  { label: '_', seq: '_', title: '下划线 _' },
  { label: '[]', seq: '[]', title: '方括号 []' },
  { label: '{}', seq: '{}', title: '花括号 {}' },
  { label: '$', seq: '$', title: '美元符 $' },
  { label: '&', seq: '&', title: '与符号 &' },
  { label: '"', seq: '"', title: '双引号 "' },
]

const CTRL_ALPHA_KEYS: readonly { label: string; seq: string; hint?: string }[] = Array.from(
  { length: 26 },
  (_, idx) => {
    const ch = String.fromCharCode(65 + idx)
    const hints: Record<string, string> = {
      A: '行首',
      B: 'tmux',
      C: '中断',
      D: 'EOF',
      E: '行尾',
      K: '删至尾',
      L: '清屏',
      O: '展开',
      R: '搜历史',
      U: '删至首',
      W: '删前词',
      Z: '挂起',
    }
    return {
      label: `^${ch}`,
      seq: String.fromCharCode(idx + 1),
      hint: hints[ch],
    }
  },
)

const DISPLAY_MODES: readonly {
  id: MobileDisplayMode
  title: string
  sub: string
}[] = [
  { id: 'pan', title: '桌面同步·横滑', sub: '零 Resize · 原宽平移' },
  { id: 'zoom', title: '适配宽度·缩放', sub: '零 Resize · 整行缩屏' },
  { id: 'fit', title: '重排至手机', sub: '接管列宽 · 适配窄屏' },
]

function haptic(ms = 8): void {
  try {
    if (typeof navigator !== 'undefined' && typeof navigator.vibrate === 'function') {
      navigator.vibrate(ms)
    }
  } catch {
    /* ignore */
  }
}

function formatRecDuration(secs: number): string {
  const m = Math.floor(secs / 60)
  const s = secs % 60
  return `${m}:${String(s).padStart(2, '0')}`
}

function defaultMobileState(): TerminalMobileState {
  return {
    displayMode: loadMobileDisplayMode('pan'),
    selectionMode: false,
    fontSize: 13,
    remoteCols: 0,
    remoteRows: 0,
    altScreen: false,
    bracketedPaste: false,
    keyboardPrefs: loadMobileKeyboardPrefs(),
    modifiers: { ctrl: 'off', alt: 'off' },
    directKeyboardActive: false,
  }
}

// Defense-in-depth snapshot cache for React 19 `useSyncExternalStore`: guarantees referential
// stability (`Object.is(prev, next) === true`) even if a handle implementation allocates a new
// state object on `getState()`, preventing React #185 infinite re-render loops.
const cachedHandleStates = new WeakMap<TerminalMobileHandle, TerminalMobileState>()

function mobileStatesEqual(a: TerminalMobileState, b: TerminalMobileState): boolean {
  return (
    a.displayMode === b.displayMode &&
    a.selectionMode === b.selectionMode &&
    a.fontSize === b.fontSize &&
    a.remoteCols === b.remoteCols &&
    a.remoteRows === b.remoteRows &&
    a.altScreen === b.altScreen &&
    a.bracketedPaste === b.bracketedPaste &&
    a.keyboardPrefs.openKeyboardManually === b.keyboardPrefs.openKeyboardManually &&
    a.keyboardPrefs.autocorrect === b.keyboardPrefs.autocorrect &&
    a.keyboardPrefs.keepKeyboardOpen === b.keyboardPrefs.keepKeyboardOpen &&
    a.modifiers.ctrl === b.modifiers.ctrl &&
    a.modifiers.alt === b.modifiers.alt &&
    a.directKeyboardActive === b.directKeyboardActive
  )
}

function getStableHandleState(handle: TerminalMobileHandle): TerminalMobileState {
  const next = handle.getState()
  const prev = cachedHandleStates.get(handle)
  if (prev && (prev === next || mobileStatesEqual(prev, next))) {
    return prev
  }
  cachedHandleStates.set(handle, next)
  return next
}

function arrowFallbackSeq(dir: ArrowDirection): string {
  switch (dir) {
    case 'up':
      return '\x1b[A'
    case 'down':
      return '\x1b[B'
    case 'left':
      return '\x1b[D'
    case 'right':
      return '\x1b[C'
  }
}

// Horizontal-scroll-safe hold-repeat button for REX Asymmetric Key Repeat (⌫ / Del / PgUp / PgDn).
// Cancels hold-repeat if finger drifts >10px so horizontal toolbar panning NEVER misfires keys.
function RepeatKeyButton({
  onTrigger,
  label,
  title,
  className,
  children,
}: {
  onTrigger: () => void
  label: string
  title?: string
  className?: string
  children: ReactNode
}) {
  const triggerRef = useRef(onTrigger)
  useEffect(() => {
    triggerRef.current = onTrigger
  }, [onTrigger])
  const delayRef = useRef<ReturnType<typeof setTimeout> | 0>(0)
  const intervalRef = useRef<ReturnType<typeof setInterval> | 0>(0)
  const downPosRef = useRef<{ x: number; y: number } | null>(null)
  const firedDuringHoldRef = useRef(false)
  const cancelledByDragRef = useRef(false)

  const clearTimers = useCallback(() => {
    if (delayRef.current) {
      clearTimeout(delayRef.current)
      delayRef.current = 0
    }
    if (intervalRef.current) {
      clearInterval(intervalRef.current)
      intervalRef.current = 0
    }
  }, [])

  useEffect(() => clearTimers, [clearTimers])

  const handlePointerDown = (e: ReactPointerEvent<HTMLButtonElement>) => {
    if (e.pointerType === 'mouse' && e.button !== 0) return
    downPosRef.current = { x: e.clientX, y: e.clientY }
    firedDuringHoldRef.current = false
    cancelledByDragRef.current = false
    clearTimers()
    delayRef.current = setTimeout(() => {
      delayRef.current = 0
      if (cancelledByDragRef.current) return
      firedDuringHoldRef.current = true
      triggerRef.current()
      haptic(5)
      intervalRef.current = setInterval(() => {
        if (cancelledByDragRef.current) {
          clearTimers()
          return
        }
        triggerRef.current()
      }, REPEAT_INTERVAL_MS)
    }, REPEAT_INITIAL_DELAY_MS)
  }

  const handlePointerMove = (e: ReactPointerEvent<HTMLButtonElement>) => {
    if (!downPosRef.current) return
    const dist = Math.hypot(e.clientX - downPosRef.current.x, e.clientY - downPosRef.current.y)
    if (dist > REPEAT_DRAG_CANCEL_PX) {
      cancelledByDragRef.current = true
      clearTimers()
    }
  }

  const handlePointerEnd = () => {
    clearTimers()
    downPosRef.current = null
  }

  return (
    <button
      type="button"
      aria-label={label}
      title={title || label}
      onMouseDown={(e) => e.preventDefault()}
      onPointerDown={handlePointerDown}
      onPointerMove={handlePointerMove}
      onPointerUp={handlePointerEnd}
      onPointerCancel={handlePointerEnd}
      onPointerLeave={handlePointerEnd}
      onClick={() => {
        if (firedDuringHoldRef.current || cancelledByDragRef.current) {
          firedDuringHoldRef.current = false
          cancelledByDragRef.current = false
          return
        }
        triggerRef.current()
        haptic(6)
      }}
      className={className}
    >
      {children}
    </button>
  )
}

export function MobileTerminalDock({
  mobileHandle,
  send,
  setCtrl,
  ctrlArmed = false,
  keyboardUp,
  compose: controlledCompose,
  onComposeChange,
  onUploadFiles,
  sessionStatus,
  nodeIp,
  name,
  winId,
  audioSubId = 0,
  getAudioSubId,
  className,
}: MobileTerminalDockProps) {
  const activity = useActivityStore()
  const runtime = useClientRuntime()
  const vv = useVisualViewport()
  const isKeyboardOpen = keyboardUp ?? vv.keyboardOpen

  const [fallbackState, setFallbackState] = useState<TerminalMobileState>(() => defaultMobileState())
  const subscribeHandle = useCallback(
    (onStoreChange: () => void) => {
      if (!mobileHandle) return () => {}
      return mobileHandle.subscribe(onStoreChange)
    },
    [mobileHandle],
  )
  const getHandleSnapshot = useCallback(
    () => (mobileHandle ? getStableHandleState(mobileHandle) : fallbackState),
    [mobileHandle, fallbackState],
  )
  const termState = useSyncExternalStore(subscribeHandle, getHandleSnapshot, getHandleSnapshot)

  const [uncontrolledCompose, setUncontrolledCompose] = useState(false)
  const composeOpen = controlledCompose ?? uncontrolledCompose
  const setComposeOpen = useCallback(
    (next: boolean) => {
      if (onComposeChange) onComposeChange(next)
      else setUncontrolledCompose(next)
    },
    [onComposeChange],
  )

  const [text, setText] = useState('')
  const [attachments, setAttachments] = useState<AttachedFile[]>([])
  const [uploading, setUploading] = useState(false)
  // Fallback modifier state used ONLY when `mobileHandle` is absent; when `mobileHandle` exists,
  // `termState.modifiers` is the single reactive source of truth (P0-3).
  const [fallbackCtrlMode, setFallbackCtrlMode] = useState<ModifierMode>(ctrlArmed ? 'armed' : 'off')
  const [fallbackAltMode, setFallbackAltMode] = useState<ModifierMode>('off')
  const [moreOpen, setMoreOpen] = useState(false)
  const [sheetTab, setSheetTab] = useState<SheetTab>('settings')

  // P1-6: Read true `.xterm-helper-textarea` focus/unlock state directly from MobileImeBridge!
  const directKbActive = termState.directKeyboardActive
  const ctrlMode: ModifierMode = mobileHandle
    ? termState.modifiers.ctrl
    : fallbackCtrlMode === 'locked'
      ? 'locked'
      : fallbackCtrlMode === 'armed'
        ? ctrlArmed
          ? 'armed'
          : 'off'
        : ctrlArmed
          ? 'armed'
          : 'off'
  const altMode: ModifierMode = mobileHandle ? termState.modifiers.alt : fallbackAltMode

  // PCM16k voice bridge state (moved cleanly into [⋯] sheet so Tier 2 stays clutter-free)
  const [micActive, setMicActive] = useState(false)
  const [micStarting, setMicStarting] = useState(false)
  const [micSecs, setMicSecs] = useState(0)

  const quickTaRef = useRef<HTMLTextAreaElement>(null)
  const drawerTaRef = useRef<HTMLTextAreaElement>(null)
  const fileInputRef = useRef<HTMLInputElement>(null)
  const swipeOriginRef = useRef<{ x: number; y: number } | null>(null)
  const lastCtrlTapRef = useRef(0)
  const lastAltTapRef = useRef(0)
  const micRef = useRef<MicBridgeHandle | null>(null)
  const attachmentsRef = useRef<AttachedFile[]>(attachments)
  const audioSubIdRef = useRef(audioSubId)
  const getAudioSubIdRef = useRef(getAudioSubId)

  useEffect(() => {
    attachmentsRef.current = attachments
  }, [attachments])

  useEffect(() => {
    audioSubIdRef.current = audioSubId
    getAudioSubIdRef.current = getAudioSubId
  }, [audioSubId, getAudioSubId])

  // Forward visualViewport keyboard state into TerminalMobileHandle (drives REX dual geometry rule!)
  useEffect(() => {
    mobileHandle?.setKeyboardOpen(isKeyboardOpen)
  }, [mobileHandle, isKeyboardOpen])

  // Track mic elapsed time
  useEffect(() => {
    if (!micActive) return
    const started = Date.now()
    const timer = setInterval(() => {
      setMicSecs(Math.floor((Date.now() - started) / 1000))
    }, 500)
    return () => clearInterval(timer)
  }, [micActive])

  // Clean up object URLs & mic bridge on unmount
  useEffect(() => {
    return () => {
      micRef.current?.dispose()
      micRef.current = null
      for (const att of attachmentsRef.current) {
        if (att.previewUrl) URL.revokeObjectURL(att.previewUrl)
      }
    }
  }, [])

  // Focus compose drawer textarea cleanly without iOS viewport scroll yank
  useEffect(() => {
    if (composeOpen) {
      requestAnimationFrame(() => {
        drawerTaRef.current?.focus({ preventScroll: true })
      })
    }
  }, [composeOpen])

  const syncModifiers = useCallback(
    (nextCtrl: ModifierMode, nextAlt: ModifierMode) => {
      if (mobileHandle) {
        mobileHandle.setStickyModifiers({
          ctrl: nextCtrl,
          alt: nextAlt,
        })
      } else {
        setFallbackCtrlMode(nextCtrl)
        setFallbackAltMode(nextAlt)
        setCtrl?.(nextCtrl !== 'off')
      }
    },
    [mobileHandle, setCtrl],
  )

  const consumeFallbackSingleShotModifiers = useCallback(() => {
    if (mobileHandle) return
    const nextCtrl: ModifierMode = ctrlMode === 'armed' ? 'off' : ctrlMode
    const nextAlt: ModifierMode = altMode === 'armed' ? 'off' : altMode
    if (nextCtrl !== ctrlMode || nextAlt !== altMode) {
      syncModifiers(nextCtrl, nextAlt)
    }
  }, [mobileHandle, ctrlMode, altMode, syncModifiers])

  const emitRaw = useCallback(
    (seq: string, bypassModifiers = false) => {
      if (mobileHandle) {
        mobileHandle.sendRaw(seq, bypassModifiers ? { bypassModifiers: true } : undefined)
      } else {
        send?.(seq)
      }
    },
    [mobileHandle, send],
  )

  // P0-3: When `mobileHandle` exists, delegate modifier encoding solely to `MobileImeBridge`
  // so symbols are NEVER double-transformed and armed/locked state never drifts!
  const emitWithModifiers = useCallback(
    (seq: string) => {
      if (mobileHandle) {
        mobileHandle.sendRaw(seq)
        return
      }
      let out = seq
      if (seq.length === 1) {
        const ch = seq
        if (ctrlMode !== 'off') {
          const code = ch.toUpperCase().charCodeAt(0)
          if (code >= 64 && code <= 95) {
            out = String.fromCharCode(code - 64)
          }
        }
        if (altMode !== 'off') {
          out = `\x1b${out}`
        }
      } else if (altMode !== 'off' && !seq.startsWith('\x1b')) {
        out = `\x1b${seq}`
      }
      send?.(out)
      consumeFallbackSingleShotModifiers()
    },
    [mobileHandle, altMode, ctrlMode, send, consumeFallbackSingleShotModifiers],
  )

  const emitArrow = useCallback(
    (dir: ArrowDirection, count = 1) => {
      if (mobileHandle) {
        mobileHandle.sendArrow(dir, count)
      } else {
        const seq = arrowFallbackSeq(dir)
        send?.(count > 1 ? seq.repeat(count) : seq)
        consumeFallbackSingleShotModifiers()
      }
    },
    [mobileHandle, send, consumeFallbackSingleShotModifiers],
  )

  const emitBracketed = useCallback(
    (payload: string, submit = true) => {
      if (mobileHandle) {
        mobileHandle.sendBracketedText(payload, submit)
        return
      }
      if (payload.includes('\n')) {
        send?.(`\x1b[200~${payload}\x1b[201~`)
        if (submit) {
          setTimeout(() => send?.('\r'), 30)
        }
      } else {
        send?.(payload + (submit ? '\r' : ''))
      }
    },
    [mobileHandle, send],
  )

  // Sticky / Double-Tap Lock handlers for Ctrl and Alt
  const handleCtrlTap = () => {
    const now = performance.now()
    const isDouble = now - lastCtrlTapRef.current <= DOUBLE_TAP_MS
    lastCtrlTapRef.current = now
    haptic(8)

    if (ctrlMode === 'locked') {
      syncModifiers('off', altMode)
    } else if (ctrlMode === 'armed') {
      syncModifiers(isDouble ? 'locked' : 'off', altMode)
    } else {
      syncModifiers('armed', altMode)
    }
  }

  const handleAltTap = () => {
    const now = performance.now()
    const isDouble = now - lastAltTapRef.current <= DOUBLE_TAP_MS
    lastAltTapRef.current = now
    haptic(8)

    if (altMode === 'locked') {
      syncModifiers(ctrlMode, 'off')
    } else if (altMode === 'armed') {
      syncModifiers(ctrlMode, isDouble ? 'locked' : 'off')
    } else {
      syncModifiers(ctrlMode, 'armed')
    }
  }

  const toggleDirectKeyboard = () => {
    haptic(8)
    if (directKbActive) {
      mobileHandle?.blurDirectKeyboard()
      if (document.activeElement instanceof HTMLElement) {
        document.activeElement.blur()
      }
      return
    }
    setMoreOpen(false)
    setComposeOpen(false)
    // P1-6: Do NOT manually override `mobileHandle.setKeyboardOpen(true)` — let VisualViewport drive geometry.
    mobileHandle?.focusDirectKeyboard()
  }

  const toggleDismissKeyboard = () => {
    haptic(6)
    if (isKeyboardOpen || directKbActive) {
      mobileHandle?.blurDirectKeyboard()
      if (document.activeElement instanceof HTMLElement) {
        document.activeElement.blur()
      }
    } else {
      quickTaRef.current?.focus({ preventScroll: true })
    }
  }

  const autoResizeTextarea = (el: HTMLTextAreaElement | null, maxHeightPx: number) => {
    if (!el) return
    el.style.height = 'auto'
    el.style.height = `${Math.min(maxHeightPx, Math.max(36, el.scrollHeight))}px`
  }

  const insertNewline = () => {
    const ta = composeOpen ? drawerTaRef.current : quickTaRef.current
    haptic(5)
    if (!ta) {
      setText((prev) => `${prev}\n`)
      return
    }
    const start = ta.selectionStart ?? text.length
    const end = ta.selectionEnd ?? text.length
    const next = `${text.slice(0, start)}\n${text.slice(end)}`
    setText(next)
    requestAnimationFrame(() => {
      ta.focus({ preventScroll: true })
      const pos = start + 1
      ta.setSelectionRange(pos, pos)
      autoResizeTextarea(ta, composeOpen ? 180 : 88)
    })
  }

  const handleAddFiles = (fileList: FileList | null) => {
    if (!fileList || fileList.length === 0) return
    const incoming = Array.from(fileList)
    setAttachments((prev) => {
      const remaining = Math.max(0, MAX_ATTACHMENTS - prev.length)
      if (remaining === 0) {
        toast.warning(`最多可附加 ${MAX_ATTACHMENTS} 个文件或图片`)
        return prev
      }
      const added = incoming.slice(0, remaining).map((file) => ({
        id: `${file.name}-${file.size}-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`,
        file,
        previewUrl: file.type.startsWith('image/') ? URL.createObjectURL(file) : undefined,
      }))
      if (incoming.length > remaining) {
        toast.warning(`已截断至最多 ${MAX_ATTACHMENTS} 个附件`)
      }
      return [...prev, ...added]
    })
  }

  const removeAttachment = (id: string) => {
    setAttachments((prev) => {
      const target = prev.find((a) => a.id === id)
      if (target?.previewUrl) URL.revokeObjectURL(target.previewUrl)
      return prev.filter((a) => a.id !== id)
    })
  }

  const handleSendText = async () => {
    if (uploading) return
    let prefix = ''
    if (attachments.length > 0 && onUploadFiles) {
      const snapshot = attachments
      setUploading(true)
      try {
        const rawRes = await onUploadFiles(snapshot.map((a) => a.file))
        const res: UploadFilesResult = Array.isArray(rawRes)
          ? {
              escapedPaths: rawRes,
              failedIndices:
                rawRes.length < snapshot.length
                  ? snapshot.map((_, i) => i).slice(rawRes.length)
                  : [],
              errors: rawRes.length < snapshot.length ? ['部分或全部附件上传失败'] : [],
            }
          : rawRes

        if (res.failedIndices.length > 0) {
          const failedSet = new Set(res.failedIndices)
          setAttachments((prev) => {
            const failedIds = new Set(
              snapshot.filter((_, i) => failedSet.has(i)).map((a) => a.id),
            )
            const snapshotIds = new Set(snapshot.map((a) => a.id))
            const next: AttachedFile[] = []
            for (const item of prev) {
              if (!snapshotIds.has(item.id) || failedIds.has(item.id)) {
                next.push(item)
              } else if (item.previewUrl) {
                URL.revokeObjectURL(item.previewUrl)
              }
            }
            return next
          })
          if (res.escapedPaths.length > 0) {
            const joined = res.escapedPaths.join(' ')
            setText((prev) => (prev ? `${joined} ${prev}` : `${joined} `))
          }
          toast.error('附件上传失败，已保留未发送的附件', {
            description: res.errors[0] || '请检查网络后重试或移除失败文件',
          })
          return
        }

        for (const a of snapshot) {
          if (a.previewUrl) URL.revokeObjectURL(a.previewUrl)
        }
        const snapshotIds = new Set(snapshot.map((a) => a.id))
        setAttachments((prev) => prev.filter((a) => !snapshotIds.has(a.id)))
        if (res.escapedPaths.length > 0) {
          prefix = res.escapedPaths.join(' ') + (text.trim() ? ' ' : '')
        }
      } catch (err) {
        toast.error('附件上传失败，已保留未发送的附件', {
          description: err instanceof Error ? err.message : String(err),
        })
        return
      } finally {
        setUploading(false)
      }
    }

    const payload = prefix + text
    if (payload.length === 0) {
      // Tapping send on an empty bar sends a clean Return key
      emitRaw('\r', true)
      haptic(8)
      return
    }

    emitBracketed(payload, true)
    haptic(8)
    setText('')
    if (composeOpen) {
      setComposeOpen(false)
    }

    const keepOpen = termState.keyboardPrefs.keepKeyboardOpen
    requestAnimationFrame(() => {
      autoResizeTextarea(quickTaRef.current, 88)
      autoResizeTextarea(drawerTaRef.current, 180)
      if (keepOpen) {
        quickTaRef.current?.focus({ preventScroll: true })
      } else if (document.activeElement === quickTaRef.current || document.activeElement === drawerTaRef.current) {
        ;(document.activeElement as HTMLElement).blur()
      }
    })
  }

  // Swipe-up on dock handle opens full REX Compose Drawer; swipe-down closes it.
  const onHandleTouchStart = (e: ReactTouchEvent<HTMLDivElement>) => {
    if ((e.target as Element | null)?.closest('textarea, input, button')) {
      swipeOriginRef.current = null
      return
    }
    if (e.touches.length === 1) {
      swipeOriginRef.current = { x: e.touches[0].clientX, y: e.touches[0].clientY }
    } else {
      swipeOriginRef.current = null
    }
  }

  const onHandleTouchEnd = (e: ReactTouchEvent<HTMLDivElement>) => {
    if (!swipeOriginRef.current || e.changedTouches.length === 0) return
    const dx = e.changedTouches[0].clientX - swipeOriginRef.current.x
    const dy = e.changedTouches[0].clientY - swipeOriginRef.current.y
    swipeOriginRef.current = null
    if (Math.abs(dy) < 24 || Math.abs(dy) <= Math.abs(dx) * 1.4) return
    if (dy < -24 && !composeOpen) {
      setMoreOpen(false)
      setComposeOpen(true)
      haptic(8)
    } else if (dy > 24 && composeOpen) {
      setComposeOpen(false)
      haptic(6)
    }
  }

  const updateDisplayMode = (mode: MobileDisplayMode) => {
    haptic(8)
    if (mobileHandle) {
      mobileHandle.setDisplayMode(mode)
    } else {
      saveMobileDisplayMode(mode)
      setFallbackState((prev) => ({ ...prev, displayMode: mode }))
    }
  }

  const updateFontSize = (delta: number) => {
    haptic(6)
    const next = clampMobileFontSize(termState.fontSize + delta)
    if (mobileHandle) {
      mobileHandle.setFontSize(next)
    } else {
      setFallbackState((prev) => ({ ...prev, fontSize: next }))
    }
  }

  const toggleSelectionMode = () => {
    haptic(8)
    const next = !termState.selectionMode
    if (mobileHandle) {
      mobileHandle.setSelectionMode(next)
    } else {
      setFallbackState((prev) => ({ ...prev, selectionMode: next }))
    }
    if (next) {
      setMoreOpen(false)
      toast('已开启选择复制模式，拖动文字即可复制或引用')
    }
  }

  const updateKeyboardPref = (patch: Partial<MobileKeyboardPrefs>) => {
    haptic(6)
    if (mobileHandle) {
      mobileHandle.setKeyboardPrefs(patch)
    } else {
      const next = saveMobileKeyboardPrefs(patch)
      setFallbackState((prev) => ({ ...prev, keyboardPrefs: next }))
    }
  }

  const toggleMic = () => {
    if (micActive || micStarting) {
      micRef.current?.stop()
      setMicActive(false)
      setMicStarting(false)
      setMicSecs(0)
      haptic(8)
      return
    }
    if (!micRef.current) {
      micRef.current = createMicBridge({
        getSubId: () =>
          getAudioSubIdRef.current ? getAudioSubIdRef.current() : audioSubIdRef.current,
        onLevel: () => {},
        onStateChange: (rec) => {
          setMicActive(rec)
          if (!rec) setMicStarting(false)
        },
        onError: (err) => {
          setMicActive(false)
          setMicStarting(false)
          toast.error('麦克风启动失败', { description: err.message })
        },
      })
    }
    setMicStarting(true)
    void micRef.current.start().then((ok) => {
      setMicStarting(false)
      if (ok) {
        setMicSecs(0)
        setMicActive(true)
        haptic(12)
        playNotifySound('tap')
      }
    })
  }

  // Derive contextual 'waiting' status from BOTH live roster session state (Claude/Codex/AGY
  // waiting for tool approval) AND OSC 7501 ActivityStore (`blocked`) when not passed explicitly.
  let resolvedStatus = sessionStatus
  if (!resolvedStatus && nodeIp && name) {
    const liveSession = runtime.roster?.sessions?.find(
      (s) => s.node_ip === nodeIp && s.name === name,
    )
    if (liveSession?.state === 'waiting') {
      resolvedStatus = 'waiting'
    } else {
      const recs = activity.bySession[`${nodeIp}/${name}`]
      if (recs?.some((r) => r.state === 'blocked')) {
        resolvedStatus = 'waiting'
      }
    }
  }
  const showApprovalStrip = resolvedStatus === 'waiting'
  const dimsLabel = useMemo(() => {
    if (termState.remoteCols > 0 && termState.remoteRows > 0) {
      return `${termState.remoteCols}×${termState.remoteRows}`
    }
    return '同步中'
  }, [termState.remoteCols, termState.remoteRows])

  const keyBtnBase =
    'flex h-[38px] min-w-[38px] shrink-0 items-center justify-center rounded-xl border border-border/75 bg-secondary/95 px-2.5 font-mono text-[12.5px] font-semibold text-foreground transition-colors active:scale-[0.97] active:bg-accent dark:border-white/[0.09] dark:bg-[#1e1f26] dark:active:bg-[#2a2b34]'

  return (
    <div
      data-mobile-terminal-dock=""
      className={cn(
        'kore-mobile-glass border-border/80 relative z-20 flex shrink-0 flex-col border-t dark:border-white/[0.09]',
        className,
      )}
      style={{
        paddingBottom: isKeyboardOpen ? '4px' : 'max(8px, env(safe-area-inset-bottom, 0px))',
      }}
    >
      {/* Hidden shared file input for both Quick Input Bar & Compose Drawer */}
      {onUploadFiles && (
        <input
          ref={fileInputRef}
          type="file"
          multiple
          className="hidden"
          onChange={(e) => {
            handleAddFiles(e.target.files)
            e.target.value = ''
          }}
        />
      )}

      {/* Live PCM16k Recording Banner */}
      {(micActive || micStarting) && (
        <div
          aria-live="polite"
          className="border-border/70 flex items-center justify-between gap-2 border-b bg-rose-500/12 px-3 py-1.5 text-[11.5px] text-rose-700 dark:text-rose-200"
        >
          <div className="flex items-center gap-2">
            <span className="inline-block size-2 animate-pulse rounded-full bg-rose-500" />
            <span className="font-medium">
              {micStarting && !micActive
                ? '正在启动远端麦克风…'
                : `正在录音 · ${formatRecDuration(micSecs)}`}
            </span>
          </div>
          <button
            type="button"
            onMouseDown={(e) => e.preventDefault()}
            onClick={toggleMic}
            className="inline-flex h-7 items-center gap-1 rounded-full bg-rose-500 px-2.5 text-[11px] font-medium text-white active:brightness-95"
          >
            <Square className="size-2.5 fill-current" />
            <span>停止</span>
          </button>
        </div>
      )}

      {/* Active Selection Mode Banner */}
      {termState.selectionMode && (
        <div className="border-border/70 bg-info-bg/75 text-info flex items-center justify-between gap-2 border-b px-3 py-1 text-[11.5px]">
          <span className="flex items-center gap-1.5 font-medium">
            <TextSelect className="size-3.5" />
            选择复制模式已开启（拖动终端文本即可复制 / 引用）
          </span>
          <button
            type="button"
            onMouseDown={(e) => e.preventDefault()}
            onClick={toggleSelectionMode}
            className="bg-info rounded-full px-2.5 py-0.5 text-[11px] font-medium text-white"
          >
            完成
          </button>
        </div>
      )}

      {/* Contextual Agent Approval Strip (auto-surfaces when session is `waiting`) */}
      {showApprovalStrip && (
        <div
          role="region"
          aria-label="Agent 快捷审批"
          className="border-border/70 bg-[var(--st-waiting-bg)]/55 flex items-center gap-1.5 overflow-x-auto border-b px-2.5 py-1.5 [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
        >
          <span className="text-[var(--st-waiting)] mr-0.5 shrink-0 text-[11px] font-semibold">
            待确认
          </span>
          {APPROVAL_CHIPS.map((chip) => (
            <button
              key={chip.id}
              type="button"
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => {
                haptic(10)
                emitRaw(chip.seq, true)
              }}
              className={cn(
                'h-[32px] shrink-0 rounded-full border px-3 text-[12px] font-medium transition-colors active:scale-[0.97]',
                chip.accent === 'ok'
                  ? 'border-ok/35 bg-ok-bg/90 text-ok'
                  : chip.accent === 'bad'
                    ? 'border-bad/35 bg-bad-bg/90 text-bad'
                    : 'border-border/80 bg-card/90 text-foreground',
              )}
            >
              {chip.label}
            </button>
          ))}
        </div>
      )}

      {/* [⋯] More / Settings Bottom Sheet */}
      {moreOpen && (
        <div
          role="dialog"
          aria-label="终端更多设置与快捷组"
          className="sheet-slide-up border-border/80 bg-card/98 dark:border-white/[0.1] dark:bg-[#111116]/98 flex max-h-[54vh] flex-col border-b"
        >
          {/* Sheet Tab Header */}
          <div className="border-border/70 flex items-center justify-between gap-2 border-b px-3 py-2 dark:border-white/[0.07]">
            <div className="flex items-center gap-1 overflow-x-auto [scrollbar-width:none] [&::-webkit-scrollbar]:hidden">
              {(
                [
                  { id: 'settings', label: '显示与键盘' },
                  { id: 'ctrl', label: '^A..^Z' },
                  { id: 'slash', label: 'Agent /' },
                  { id: 'symbols', label: '符号与导航' },
                ] as const
              ).map((tab) => (
                <button
                  key={tab.id}
                  type="button"
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => setSheetTab(tab.id)}
                  className={cn(
                    'h-8 shrink-0 rounded-full px-3 text-[12px] font-medium transition-colors',
                    sheetTab === tab.id
                      ? 'bg-foreground text-background'
                      : 'text-muted-foreground hover:text-foreground bg-secondary/75',
                  )}
                >
                  {tab.label}
                </button>
              ))}
            </div>
            <button
              type="button"
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => setMoreOpen(false)}
              aria-label="关闭更多面板"
              className="text-muted-foreground hover:text-foreground flex size-8 shrink-0 items-center justify-center rounded-full"
            >
              <X className="size-4" />
            </button>
          </div>

          {/* Sheet Body */}
          <div className="scrollbar-sleek flex-1 overflow-y-auto px-3 py-2.5">
            {sheetTab === 'settings' && (
              <div className="flex flex-col gap-3">
                {/* Display Sync Mode Switcher + Live Remote Geometry + Font Size */}
                <div className="flex flex-col gap-1.5">
                  <div className="flex items-center justify-between text-[11.5px]">
                    <span className="text-muted-foreground font-medium">多端显示同步模式</span>
                    <span className="bg-secondary text-foreground rounded-md px-2 py-0.5 font-mono text-[11px] tabular-nums">
                      远端 {dimsLabel}
                    </span>
                  </div>
                  <div className="grid grid-cols-3 gap-1.5">
                    {DISPLAY_MODES.map((m) => {
                      const active = termState.displayMode === m.id
                      return (
                        <button
                          key={m.id}
                          type="button"
                          onMouseDown={(e) => e.preventDefault()}
                          onClick={() => updateDisplayMode(m.id)}
                          aria-pressed={active}
                          className={cn(
                            'flex flex-col items-start rounded-xl border px-2.5 py-2 text-left transition-colors',
                            active
                              ? 'border-[var(--claude)]/70 bg-[var(--claude)]/12 text-foreground'
                              : 'border-border/75 bg-secondary/65 text-muted-foreground hover:text-foreground dark:border-white/[0.08]',
                          )}
                        >
                          <span className="text-[11.5px] font-semibold leading-tight">{m.title}</span>
                          <span className="mt-0.5 text-[10px] opacity-75 leading-tight">{m.sub}</span>
                        </button>
                      )
                    })}
                  </div>

                  {/* Font size A- / A+ & Quick Tools Row */}
                  <div className="mt-1 flex flex-wrap items-center gap-1.5">
                    <div className="border-border/75 bg-secondary/75 flex items-center gap-1 rounded-xl border p-0.5 dark:border-white/[0.08]">
                      <button
                        type="button"
                        onMouseDown={(e) => e.preventDefault()}
                        onClick={() => updateFontSize(-1)}
                        aria-label="减小终端字号"
                        className="flex h-8 w-9 items-center justify-center rounded-lg text-xs font-semibold hover:bg-foreground/10"
                      >
                        <Minus className="size-3.5" />
                      </button>
                      <span className="min-w-[44px] text-center font-mono text-[11.5px] font-medium tabular-nums">
                        {termState.fontSize}px
                      </span>
                      <button
                        type="button"
                        onMouseDown={(e) => e.preventDefault()}
                        onClick={() => updateFontSize(1)}
                        aria-label="增大终端字号"
                        className="flex h-8 w-9 items-center justify-center rounded-lg text-xs font-semibold hover:bg-foreground/10"
                      >
                        <Plus className="size-3.5" />
                      </button>
                    </div>

                    <button
                      type="button"
                      onMouseDown={(e) => e.preventDefault()}
                      onClick={toggleSelectionMode}
                      aria-pressed={termState.selectionMode}
                      className={cn(
                        'flex h-9 items-center gap-1.5 rounded-xl border px-3 text-[12px] font-medium transition-colors',
                        termState.selectionMode
                          ? 'border-info bg-info text-white'
                          : 'border-border/75 bg-secondary/75 text-foreground dark:border-white/[0.08]',
                      )}
                    >
                      <TextSelect className="size-3.5" />
                      <span>选择复制模式</span>
                    </button>

                    <button
                      type="button"
                      onMouseDown={(e) => e.preventDefault()}
                      onClick={() => {
                        setMoreOpen(false)
                        window.dispatchEvent(
                          new CustomEvent('kore:term-search-open', { detail: { winId } }),
                        )
                      }}
                      className="border-border/75 bg-secondary/75 text-foreground flex h-9 items-center gap-1.5 rounded-xl border px-3 text-[12px] font-medium dark:border-white/[0.08]"
                    >
                      <Search className="size-3.5" />
                      <span>搜索</span>
                    </button>

                    <button
                      type="button"
                      onMouseDown={(e) => e.preventDefault()}
                      onClick={toggleMic}
                      aria-pressed={micActive}
                      className={cn(
                        'flex h-9 items-center gap-1.5 rounded-xl border px-3 text-[12px] font-medium',
                        micActive
                          ? 'border-rose-500 bg-rose-500 text-white'
                          : 'border-border/75 bg-secondary/75 text-foreground dark:border-white/[0.08]',
                      )}
                    >
                      <Mic className="size-3.5" />
                      <span>{micActive ? '停止语音' : '语音流'}</span>
                    </button>

                    <button
                      type="button"
                      onMouseDown={(e) => e.preventDefault()}
                      onClick={() => {
                        setMoreOpen(false)
                        haptic(10)
                        window.dispatchEvent(new CustomEvent('kore:undo-close-trigger', { detail: {} }))
                      }}
                      className="border-border/75 bg-secondary/75 text-foreground flex h-9 items-center gap-1.5 rounded-xl border px-3 text-[12px] font-medium dark:border-white/[0.08]"
                    >
                      <Undo2 className="size-3.5" />
                      <span>撤销关闭</span>
                    </button>
                  </div>
                </div>

                {/* REX 3 On-Screen Keyboard Toggles */}
                <div className="border-border/70 flex flex-col gap-1.5 border-t pt-2.5 dark:border-white/[0.07]">
                  <span className="text-muted-foreground text-[11.5px] font-medium">
                    键盘行为偏好（REX 模式）
                  </span>
                  <div className="grid grid-cols-1 gap-1.5 sm:grid-cols-3">
                    {(
                      [
                        {
                          key: 'openKeyboardManually' as const,
                          label: '手动唤起键盘',
                          desc: '点击终端滚屏不误弹键盘',
                        },
                        {
                          key: 'autocorrect' as const,
                          label: '输入法自动纠错',
                          desc: '写长英文 Prompt 时按需开启',
                        },
                        {
                          key: 'keepKeyboardOpen' as const,
                          label: '发送后保持键盘',
                          desc: '连续输入命令不收起软键盘',
                        },
                      ] as const
                    ).map((item) => {
                      const on = termState.keyboardPrefs[item.key]
                      return (
                        <button
                          key={item.key}
                          type="button"
                          role="switch"
                          aria-checked={on}
                          onMouseDown={(e) => e.preventDefault()}
                          onClick={() => updateKeyboardPref({ [item.key]: !on })}
                          className="border-border/70 bg-secondary/55 flex items-center justify-between gap-2 rounded-xl border px-3 py-2 text-left dark:border-white/[0.07]"
                        >
                          <div className="min-w-0">
                            <div className="text-foreground text-[12px] font-medium">{item.label}</div>
                            <div className="text-muted-foreground text-[10.5px]">{item.desc}</div>
                          </div>
                          <span
                            className={cn(
                              'relative inline-flex h-5 w-9 shrink-0 items-center rounded-full transition-colors',
                              on ? 'bg-[var(--claude)]' : 'bg-foreground/20',
                            )}
                          >
                            <span
                              className={cn(
                                'inline-block size-4 rounded-full bg-white shadow transition-transform',
                                on ? 'translate-x-4' : 'translate-x-0.5',
                              )}
                            />
                          </span>
                        </button>
                      )
                    })}
                  </div>
                </div>
              </div>
            )}

            {sheetTab === 'ctrl' && (
              <div className="grid grid-cols-6 gap-1.5 sm:grid-cols-9">
                {CTRL_ALPHA_KEYS.map((item) => (
                  <button
                    key={item.label}
                    type="button"
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => {
                      haptic(8)
                      emitRaw(item.seq, true)
                    }}
                    className="border-border/75 bg-secondary/85 text-foreground active:bg-accent flex min-h-[42px] flex-col items-center justify-center rounded-xl border px-1 py-1 font-mono dark:border-white/[0.08]"
                  >
                    <span className="text-[12.5px] font-semibold leading-none">{item.label}</span>
                    {item.hint && (
                      <span className="text-muted-foreground mt-0.5 font-sans text-[9px] leading-none">
                        {item.hint}
                      </span>
                    )}
                  </button>
                ))}
              </div>
            )}

            {sheetTab === 'slash' && (
              <div className="grid grid-cols-2 gap-1.5 sm:grid-cols-3">
                {AGENT_SLASH_COMMANDS.map((item) => (
                  <button
                    key={item.cmd}
                    type="button"
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => {
                      haptic(8)
                      emitBracketed(item.cmd, true)
                      setMoreOpen(false)
                    }}
                    className="border-border/75 bg-secondary/80 text-foreground active:bg-accent flex items-center justify-between rounded-xl border px-3 py-2.5 text-left dark:border-white/[0.08]"
                  >
                    <span className="font-mono text-[12.5px] font-semibold">{item.cmd}</span>
                    <span className="text-muted-foreground text-[11px]">{item.desc}</span>
                  </button>
                ))}
              </div>
            )}

            {sheetTab === 'symbols' && (
              <div className="flex flex-col gap-2.5">
                <div className="flex flex-wrap gap-1.5">
                  {SYMBOL_CHARS.map((sym) => (
                    <button
                      key={sym.label}
                      type="button"
                      title={sym.title}
                      onMouseDown={(e) => e.preventDefault()}
                      onClick={() => {
                        haptic(6)
                        emitWithModifiers(sym.seq)
                      }}
                      className="border-border/75 bg-secondary/85 text-foreground active:bg-accent flex h-10 min-w-[42px] items-center justify-center rounded-xl border px-2.5 font-mono text-[14px] font-semibold dark:border-white/[0.08]"
                    >
                      {sym.label}
                    </button>
                  ))}
                </div>
                <div className="border-border/70 flex flex-wrap items-center gap-1.5 border-t pt-2 dark:border-white/[0.07]">
                  <RepeatKeyButton
                    label="Delete 键"
                    title="Delete（长按连发）"
                    onTrigger={() => emitRaw('\x1b[3~', true)}
                    className={keyBtnBase}
                  >
                    Del
                  </RepeatKeyButton>
                  <RepeatKeyButton
                    label="Page Up"
                    title="PgUp（长按连发）"
                    onTrigger={() => emitRaw('\x1b[5~', true)}
                    className={keyBtnBase}
                  >
                    PgUp
                  </RepeatKeyButton>
                  <RepeatKeyButton
                    label="Page Down"
                    title="PgDn（长按连发）"
                    onTrigger={() => emitRaw('\x1b[6~', true)}
                    className={keyBtnBase}
                  >
                    PgDn
                  </RepeatKeyButton>
                  <button
                    type="button"
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => {
                      haptic(6)
                      emitRaw('\x1b[H', true)
                    }}
                    className={keyBtnBase}
                  >
                    Home
                  </button>
                  <button
                    type="button"
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => {
                      haptic(6)
                      emitRaw('\x1b[F', true)
                    }}
                    className={keyBtnBase}
                  >
                    End
                  </button>
                  <button
                    type="button"
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => {
                      haptic(6)
                      emitRaw('\x1b\r', true)
                    }}
                    title="Shift+Enter 终端换行"
                    className={keyBtnBase}
                  >
                    ⇧↵
                  </button>
                </div>
              </div>
            )}
          </div>
        </div>
      )}

      {/* REX Swipe-Up Expanded Compose Drawer */}
      {composeOpen && (
        <div className="sheet-slide-up border-border/75 bg-card/98 dark:border-white/[0.09] dark:bg-[#111116]/98 flex flex-col gap-2 border-b pt-1.5 pb-2.5 pr-[max(10px,env(safe-area-inset-right,0px))] pl-[max(10px,env(safe-area-inset-left,0px))]">
          <div
            onTouchStart={onHandleTouchStart}
            onTouchEnd={onHandleTouchEnd}
            className="flex items-center justify-between"
          >
            <div className="flex items-center gap-2">
              <span className="bg-muted-foreground/35 inline-block h-1 w-8 rounded-full" />
              <span className="text-muted-foreground text-[11px] font-medium">
                多行 Prompt 编辑器（Bracketed Paste 原子发送）
              </span>
            </div>
            <button
              type="button"
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => setComposeOpen(false)}
              aria-label="收起多行编辑器"
              className="text-muted-foreground hover:text-foreground flex size-7 items-center justify-center rounded-full"
            >
              <Minimize2 className="size-3.5" />
            </button>
          </div>

          {attachments.length > 0 && (
            <div className="flex items-center gap-1.5 overflow-x-auto pb-0.5 [scrollbar-width:none] [&::-webkit-scrollbar]:hidden">
              {attachments.map((att) => (
                <div
                  key={att.id}
                  className="border-border bg-secondary text-foreground flex shrink-0 items-center gap-1.5 rounded-xl border py-1 pr-1 pl-2 text-[11.5px]"
                >
                  {att.previewUrl ? (
                    <img
                      src={att.previewUrl}
                      alt={att.file.name}
                      className="size-7 rounded object-cover"
                    />
                  ) : (
                    <Paperclip className="text-muted-foreground size-3.5" />
                  )}
                  <span className="max-w-[110px] truncate">{att.file.name}</span>
                  <button
                    type="button"
                    onClick={() => removeAttachment(att.id)}
                    aria-label={`移除附件 ${att.file.name}`}
                    className="text-muted-foreground hover:text-foreground flex size-6 items-center justify-center rounded-full"
                  >
                    <X className="size-3.5" />
                  </button>
                </div>
              ))}
              <span className="text-muted-foreground shrink-0 font-mono text-[10.5px]">
                {attachments.length}/{MAX_ATTACHMENTS}
              </span>
            </div>
          )}

          <textarea
            ref={drawerTaRef}
            rows={4}
            value={text}
            aria-label="展开的多行终端输入框"
            onChange={(e) => {
              setText(e.target.value)
              autoResizeTextarea(e.currentTarget, 180)
            }}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && (e.metaKey || e.ctrlKey) && !e.nativeEvent.isComposing) {
                e.preventDefault()
                void handleSendText()
              }
            }}
            enterKeyHint="enter"
            autoCapitalize="none"
            autoComplete="off"
            autoCorrect={termState.keyboardPrefs.autocorrect ? 'on' : 'off'}
            spellCheck={termState.keyboardPrefs.autocorrect}
            placeholder="输入多行指令或中文 / 语音听写… 不会逐行误提交"
            className="border-border/80 bg-secondary/85 text-foreground placeholder:text-muted-foreground focus-visible:ring-ring max-h-[180px] min-h-[88px] w-full resize-none rounded-2xl border px-3 py-2 text-[16px] leading-snug outline-none focus-visible:ring-2 dark:border-white/[0.1]"
          />

          <div className="flex items-center justify-between gap-2">
            <div className="flex items-center gap-1.5">
              {onUploadFiles && (
                <button
                  type="button"
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => fileInputRef.current?.click()}
                  className="border-border/75 bg-secondary text-foreground flex h-9 items-center gap-1.5 rounded-xl border px-3 text-[12px] font-medium"
                >
                  <Paperclip className="size-3.5" />
                  <span>附件{attachments.length > 0 ? ` (${attachments.length})` : ''}</span>
                </button>
              )}
              <button
                type="button"
                onMouseDown={(e) => e.preventDefault()}
                onClick={insertNewline}
                className="border-border/75 bg-secondary text-foreground flex h-9 items-center gap-1 rounded-xl border px-2.5 font-mono text-[12px] font-semibold"
              >
                ⇧↵ 换行
              </button>
            </div>
            <button
              type="button"
              disabled={uploading}
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => void handleSendText()}
              className="flex h-9 items-center gap-1.5 rounded-xl bg-[var(--claude)] px-4 text-[13px] font-semibold text-white active:brightness-95 disabled:opacity-50"
            >
              <SendHorizontal className="size-4" />
              <span>{uploading ? '上传中…' : '原子发送 ↵'}</span>
            </button>
          </div>
        </div>
      )}

      {/* Swipe-up grab handle for REX Compose Drawer */}
      {!composeOpen && (
        <div
          onTouchStart={onHandleTouchStart}
          onTouchEnd={onHandleTouchEnd}
          className="flex h-[10px] w-full items-center justify-center"
          aria-hidden="true"
        >
          <span className="bg-muted-foreground/30 h-[3px] w-8 rounded-full" />
        </div>
      )}

      {/* Tier 1 — Hybrid Quick Input Bar (HAPI + REX + Termius) */}
      {!composeOpen && (
        <div
          onTouchStart={onHandleTouchStart}
          onTouchEnd={onHandleTouchEnd}
          className="flex flex-col gap-1.5 pb-1.5 pr-[max(8px,env(safe-area-inset-right,0px))] pl-[max(8px,env(safe-area-inset-left,0px))]"
        >
          {attachments.length > 0 && (
            <div className="flex items-center gap-1.5 overflow-x-auto [scrollbar-width:none] [&::-webkit-scrollbar]:hidden">
              {attachments.map((att) => (
                <div
                  key={att.id}
                  className="border-border bg-secondary text-foreground flex shrink-0 items-center gap-1 rounded-lg border py-0.5 pr-1 pl-1.5 text-[11px]"
                >
                  {att.previewUrl ? (
                    <img
                      src={att.previewUrl}
                      alt={att.file.name}
                      className="size-5 rounded object-cover"
                    />
                  ) : (
                    <Paperclip className="text-muted-foreground size-3" />
                  )}
                  <span className="max-w-[88px] truncate">{att.file.name}</span>
                  <button
                    type="button"
                    onClick={() => removeAttachment(att.id)}
                    aria-label={`移除附件 ${att.file.name}`}
                    className="text-muted-foreground hover:text-foreground flex size-5 items-center justify-center rounded-full"
                  >
                    <X className="size-3" />
                  </button>
                </div>
              ))}
            </div>
          )}

          <div className="flex items-end gap-1.5">
            {/* [Direct ⌨] REX explicit PTY raw keyboard toggle */}
            <button
              type="button"
              onMouseDown={(e) => e.preventDefault()}
              onClick={toggleDirectKeyboard}
              aria-pressed={directKbActive}
              aria-label={directKbActive ? '关闭直连终端键盘' : '唤起直连终端键盘'}
              title="直连 PTY 键盘（用于 vim / htop / 交互按键）"
              className={cn(
                'flex h-[38px] shrink-0 items-center gap-1 rounded-xl border px-2 text-[11.5px] font-medium transition-all',
                directKbActive
                  ? 'border-[var(--claude)] bg-[var(--claude)] text-white shadow-[0_0_12px_-2px_color-mix(in_srgb,var(--claude)_65%,transparent)]'
                  : 'border-border/75 bg-secondary/90 text-foreground dark:border-white/[0.09] dark:bg-[#1e1f26]',
              )}
            >
              <Keyboard className="size-[16px]" />
              <span className="hidden min-[380px]:inline">直连</span>
            </button>

            {/* [📎] File / Image attach */}
            {onUploadFiles && (
              <button
                type="button"
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => fileInputRef.current?.click()}
                aria-label="添加图片或文件"
                title="附加图片或文件"
                className="border-border/75 bg-secondary/90 text-foreground active:bg-accent relative flex size-[38px] shrink-0 items-center justify-center rounded-xl border dark:border-white/[0.09] dark:bg-[#1e1f26]"
              >
                <Paperclip className="size-[16px]" />
                {attachments.length > 0 && (
                  <span className="bg-[var(--claude)] absolute -top-1 -right-1 flex size-4 items-center justify-center rounded-full text-[9.5px] font-bold text-white">
                    {attachments.length}
                  </span>
                )}
              </button>
            )}

            {/* 16px CJK / Voice-safe auto-growing textarea (1–3 lines) */}
            <div className="border-border/80 bg-secondary/85 focus-within:border-foreground/30 dark:border-white/[0.1] dark:bg-[#17181e] flex min-w-0 flex-1 items-end rounded-xl border pr-1">
              <textarea
                ref={quickTaRef}
                rows={1}
                value={text}
                aria-label="快捷终端输入栏"
                onChange={(e) => {
                  setText(e.target.value)
                  autoResizeTextarea(e.currentTarget, 88)
                }}
                onKeyDown={(e) => {
                  // On touch/mobile, bare Enter inserts newline; Ctrl/Cmd+Enter submits
                  if (e.key === 'Enter' && (e.metaKey || e.ctrlKey) && !e.nativeEvent.isComposing) {
                    e.preventDefault()
                    void handleSendText()
                  }
                }}
                enterKeyHint="enter"
                autoCapitalize="none"
                autoComplete="off"
                autoCorrect={termState.keyboardPrefs.autocorrect ? 'on' : 'off'}
                spellCheck={termState.keyboardPrefs.autocorrect}
                placeholder="输入命令、中文或语音…"
                className="text-foreground placeholder:text-muted-foreground max-h-[88px] min-h-[36px] min-w-0 flex-1 resize-none bg-transparent py-1.5 pr-1 pl-2.5 text-[16px] leading-[1.35] outline-none"
              />
              {text.length > 0 ? (
                <button
                  type="button"
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={insertNewline}
                  aria-label="插入换行"
                  title="插入换行 (⇧↵)"
                  className="text-muted-foreground hover:text-foreground mb-1 flex h-7 shrink-0 items-center justify-center rounded-lg px-1.5 font-mono text-[11px] font-semibold"
                >
                  ⇧↵
                </button>
              ) : (
                <button
                  type="button"
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => {
                    setMoreOpen(false)
                    setComposeOpen(true)
                    haptic(6)
                  }}
                  aria-label="展开多行编辑器"
                  title="上滑或点击展开多行编辑器"
                  className="text-muted-foreground hover:text-foreground mb-1 flex size-7 shrink-0 items-center justify-center rounded-lg"
                >
                  <Maximize2 className="size-3.5" />
                </button>
              )}
            </div>

            {/* [↵] Send button (Bracketed Paste + Return) */}
            <button
              type="button"
              disabled={uploading}
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => void handleSendText()}
              aria-label="发送输入或回车"
              title="发送（Bracketed Paste + 回车）"
              className="flex size-[38px] shrink-0 items-center justify-center rounded-xl bg-[var(--claude)] text-white active:brightness-95 disabled:opacity-50"
            >
              {text.length > 0 || attachments.length > 0 ? (
                <SendHorizontal className="size-[17px]" />
              ) : (
                <CornerDownLeft className="size-[17px]" />
              )}
            </button>
          </div>
        </div>
      )}

      {/* Tier 2 — Compact Thumb Accessory Key Bar (horizontal scroll-safe, priority keys in thumb reach) */}
      <div
        role="toolbar"
        aria-label="终端快捷键栏"
        className="flex items-center gap-1 overflow-x-auto pt-0.5 pr-[max(6px,env(safe-area-inset-right,0px))] pl-[max(6px,env(safe-area-inset-left,0px))] [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
      >
        {/* Single-fire core keys (REX Asymmetric Key Repeat: Esc/Tab/⇧Tab/^C strictly fire ONCE) */}
        <button
          type="button"
          onMouseDown={(e) => e.preventDefault()}
          onClick={() => {
            haptic(6)
            emitRaw('\x1b', true)
          }}
          aria-label="Esc"
          className={keyBtnBase}
        >
          Esc
        </button>

        <button
          type="button"
          onMouseDown={(e) => e.preventDefault()}
          onClick={() => {
            haptic(6)
            emitRaw('\t', true)
          }}
          aria-label="Tab"
          className={keyBtnBase}
        >
          Tab
        </button>

        <button
          type="button"
          onMouseDown={(e) => e.preventDefault()}
          onClick={() => {
            haptic(6)
            emitRaw('\x1b[Z', true)
          }}
          aria-label="Shift+Tab"
          title="Shift+Tab（切换 Agent 模式）"
          className={cn(keyBtnBase, 'gap-0.5')}
        >
          <ArrowBigUp className="size-3.5 shrink-0" />
          <span>Tab</span>
        </button>

        {/* Sticky / Double-Tap Lockable Ctrl */}
        <button
          type="button"
          onMouseDown={(e) => e.preventDefault()}
          onClick={handleCtrlTap}
          aria-pressed={ctrlMode !== 'off'}
          aria-label={
            ctrlMode === 'locked'
              ? 'Ctrl（已锁定，点击取消）'
              : ctrlMode === 'armed'
                ? 'Ctrl（单次激活，双击锁定）'
                : 'Ctrl（单击粘滞，双击锁定）'
          }
          title="单击粘滞 · 双击锁定 Ctrl"
          className={cn(
            keyBtnBase,
            'relative',
            ctrlMode !== 'off' && 'border-[var(--claude)] bg-[var(--claude)] text-white dark:bg-[var(--claude)]',
          )}
        >
          <span>Ctrl</span>
          {ctrlMode === 'locked' && (
            <span
              aria-hidden="true"
              className="absolute right-2 bottom-[4px] left-2 h-[2px] rounded-full bg-white"
            />
          )}
        </button>

        {/* Sticky / Double-Tap Lockable Alt */}
        <button
          type="button"
          onMouseDown={(e) => e.preventDefault()}
          onClick={handleAltTap}
          aria-pressed={altMode !== 'off'}
          aria-label={
            altMode === 'locked'
              ? 'Alt（已锁定，点击取消）'
              : altMode === 'armed'
                ? 'Alt（单次激活，双击锁定）'
                : 'Alt（单击粘滞，双击锁定）'
          }
          title="单击粘滞 · 双击锁定 Alt"
          className={cn(
            keyBtnBase,
            'relative',
            altMode !== 'off' && 'border-[var(--claude)] bg-[var(--claude)] text-white dark:bg-[var(--claude)]',
          )}
        >
          <span>Alt</span>
          {altMode === 'locked' && (
            <span
              aria-hidden="true"
              className="absolute right-2 bottom-[4px] left-2 h-[2px] rounded-full bg-white"
            />
          )}
        </button>

        {/* Single-fire ^C */}
        <button
          type="button"
          onMouseDown={(e) => e.preventDefault()}
          onClick={() => {
            haptic(10)
            emitRaw('\x03', true)
          }}
          aria-label="Ctrl+C 中断"
          title="Ctrl+C 中断"
          className={keyBtnBase}
        >
          ^C
        </button>

        {/* REX Arrow Joystick (36x36 visual / 44x44 hit target) right beside ⌫ & keyboard toggle */}
        <ArrowJoystick onArrow={emitArrow} />

        {/* Hold-repeat Backspace (REX Asymmetric Repeat) */}
        <RepeatKeyButton
          label="退格 Backspace"
          title="退格（支持长按连发）"
          onTrigger={() => emitRaw('\x7f', true)}
          className={cn(keyBtnBase, 'px-2')}
        >
          <Delete className="size-[16px]" />
        </RepeatKeyButton>

        {/* [⌨⌄] Dismiss / Summon Keyboard toggle */}
        <button
          type="button"
          onMouseDown={(e) => e.preventDefault()}
          onClick={toggleDismissKeyboard}
          aria-label={isKeyboardOpen || directKbActive ? '收起键盘' : '唤起键盘'}
          title={isKeyboardOpen || directKbActive ? '收起软键盘' : '唤起键盘'}
          className={cn(keyBtnBase, 'gap-0.5 px-2')}
        >
          <Keyboard className="size-[15px]" />
          <ChevronDown
            className={cn(
              'size-3 transition-transform',
              !(isKeyboardOpen || directKbActive) && 'rotate-180',
            )}
          />
        </button>

        {/* [⋯] More / Settings Bottom Sheet toggle */}
        <button
          type="button"
          onMouseDown={(e) => e.preventDefault()}
          onClick={() => {
            haptic(6)
            setComposeOpen(false)
            setMoreOpen((v) => !v)
          }}
          aria-expanded={moreOpen}
          aria-label="更多终端设置与快捷组"
          title="显示同步 / 键盘偏好 / ^A..^Z / 斜杠命令"
          className={cn(
            keyBtnBase,
            'px-2',
            moreOpen && 'border-foreground/40 bg-foreground text-background dark:bg-foreground dark:text-background',
          )}
        >
          <Ellipsis className="size-[17px]" />
        </button>
      </div>
    </div>
  )
}
