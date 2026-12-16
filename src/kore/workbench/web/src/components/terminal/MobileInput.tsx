// REX-49: Mobile terminal input — swipe-up multi-line Compose Drawer (up to 10 photo/file
// attachments), customizable shortcut bar, virtual haptic Arrow Joystick with independent X/Y
// repeat speeds, Shake-to-Undo (`kore:undo-close-trigger`), and Push-to-Talk / Tap-to-Toggle PCM16k Mic.
import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type PointerEvent as ReactPointerEvent,
  type TouchEvent as ReactTouchEvent,
} from 'react'
import {
  ArrowBigUp,
  ArrowDown,
  ArrowLeft,
  ArrowRight,
  ArrowUp,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  ChevronUp,
  Gamepad2,
  Keyboard,
  Mic,
  Paperclip,
  SendHorizontal,
  SlidersHorizontal,
  Square,
  Undo2,
  Vibrate,
  X,
} from 'lucide-react'
import type { LucideIcon } from 'lucide-react'
import { toast } from 'sonner'
import { cn } from '@/lib/utils'
import { createMicBridge, playNotifySound, type MicBridgeHandle } from '@/lib/term/audio-bridge'

const CUSTOM_KEYS_STORAGE = 'kore.mobile.shortcuts.v1'
const JOYSTICK_RATES_STORAGE = 'kore.mobile.joystick.rates.v1'
const MAX_ATTACHMENTS = 10
const HOLD_TO_TALK_THRESHOLD_MS = 250

type RepeatSpeed = 'slow' | 'normal' | 'fast'

interface JoystickRates {
  x: RepeatSpeed
  y: RepeatSpeed
}

const SPEED_OPTIONS: readonly { id: RepeatSpeed; label: string; factor: number }[] = [
  { id: 'slow', label: '慢', factor: 1.45 },
  { id: 'normal', label: '中', factor: 1.0 },
  { id: 'fast', label: '快', factor: 0.62 },
]

function speedFactor(speed: RepeatSpeed): number {
  return SPEED_OPTIONS.find((s) => s.id === speed)?.factor ?? 1.0
}

function loadJoystickRates(): JoystickRates {
  try {
    const raw = localStorage.getItem(JOYSTICK_RATES_STORAGE)
    if (raw) {
      const parsed = JSON.parse(raw)
      const valid = new Set<RepeatSpeed>(['slow', 'normal', 'fast'])
      if (parsed && valid.has(parsed.x) && valid.has(parsed.y)) {
        return { x: parsed.x, y: parsed.y }
      }
    }
  } catch {
    /* ignore */
  }
  return { x: 'normal', y: 'normal' }
}

function saveJoystickRates(rates: JoystickRates): void {
  try {
    localStorage.setItem(JOYSTICK_RATES_STORAGE, JSON.stringify(rates))
  } catch {
    /* ignore */
  }
}

interface ShortcutKeyDef {
  k: string
  name: string
  label?: string
  icon?: LucideIcon
  seq?: string
  wide?: boolean
}

const ALL_KEYS: readonly ShortcutKeyDef[] = [
  { k: 'esc', name: 'Esc', label: 'Esc', seq: '\x1b', wide: true },
  { k: 'tab', name: 'Tab', label: 'Tab', seq: '\t', wide: true },
  { k: 'stab', name: 'Shift+Tab', label: 'Tab', icon: ArrowBigUp, seq: '\x1b[Z', wide: true },
  { k: 'ctrl', name: 'Ctrl', label: 'Ctrl', wide: true },
  { k: 'c-c', name: 'Ctrl+C', label: '^C', seq: '\x03' },
  { k: 'c-d', name: 'Ctrl+D', label: '^D', seq: '\x04' },
  { k: 'c-z', name: 'Ctrl+Z', label: '^Z', seq: '\x1a' },
  { k: 'c-l', name: 'Ctrl+L', label: '^L', seq: '\x0c' },
  { k: 'pipe', name: 'Pipe |', label: '|', seq: '|' },
  { k: 'slash', name: 'Slash /', label: '/', seq: '/' },
  { k: 'tilde', name: 'Tilde ~', label: '~', seq: '~' },
  { k: 'left', name: '左', icon: ArrowLeft, seq: '\x1b[D' },
  { k: 'down', name: '下', icon: ArrowDown, seq: '\x1b[B' },
  { k: 'up', name: '上', icon: ArrowUp, seq: '\x1b[A' },
  { k: 'right', name: '右', icon: ArrowRight, seq: '\x1b[C' },
]

const DEFAULT_VISIBLE_KEYS = ['esc', 'tab', 'stab', 'ctrl', 'c-c', 'left', 'down', 'up', 'right']

function loadKeyOrder(): string[] {
  try {
    const raw = localStorage.getItem(CUSTOM_KEYS_STORAGE)
    if (!raw) return DEFAULT_VISIBLE_KEYS
    const parsed = JSON.parse(raw)
    if (Array.isArray(parsed) && parsed.length > 0) {
      const valid = new Set(ALL_KEYS.map((k) => k.k))
      const filtered = parsed.filter((id): id is string => typeof id === 'string' && valid.has(id))
      if (filtered.length > 0) return filtered
    }
  } catch {
    /* ignore */
  }
  return DEFAULT_VISIBLE_KEYS
}

function saveKeyOrder(ids: string[]): void {
  try {
    localStorage.setItem(CUSTOM_KEYS_STORAGE, JSON.stringify(ids))
  } catch {
    /* ignore */
  }
}

function supportsDeviceMotion(): boolean {
  return typeof window !== 'undefined' && 'DeviceMotionEvent' in window
}

function hasCoarsePointer(): boolean {
  try {
    return typeof matchMedia === 'function' && matchMedia('(pointer: coarse)').matches
  } catch {
    return false
  }
}

function getDeviceMotionRequestPermission(): (() => Promise<string>) | null {
  if (typeof window === 'undefined' || typeof DeviceMotionEvent === 'undefined') return null
  const fn = (DeviceMotionEvent as unknown as { requestPermission?: () => Promise<string> })
    .requestPermission
  return typeof fn === 'function' ? fn : null
}

function hapticPulse(ms = 8): void {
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

interface AttachedFile {
  id: string
  file: File
  previewUrl?: string
}

export interface UploadFilesResult {
  escapedPaths: string[]
  failedIndices: number[]
  errors: string[]
}

export interface MobileInputProps {
  send: (data: string) => void
  setCtrl: (on: boolean) => void
  ctrlArmed: boolean
  keyboardUp: boolean
  compose: boolean
  onComposeChange: (open: boolean) => void
  onUploadFiles?: (files: File[]) => Promise<string[] | UploadFilesResult>
  audioSubId?: number
  getAudioSubId?: () => number
}

// Virtual haptic Arrow Joystick with independent X and Y repeat timers, lostpointercapture/blur
// cleanup, directional chevrons, and inline X/Y repeat speed selector.
function ArrowJoystick({
  send,
  rates,
  onRatesChange,
}: {
  send: (seq: string) => void
  rates: JoystickRates
  onRatesChange: (next: JoystickRates) => void
}) {
  const padRef = useRef<HTMLDivElement>(null)
  const [knob, setKnob] = useState({ x: 0, y: 0, active: false })
  const vectorRef = useRef({ nx: 0, ny: 0 })
  const ratesRef = useRef(rates)
  ratesRef.current = rates
  const xTimerRef = useRef<ReturnType<typeof setTimeout> | 0>(0)
  const yTimerRef = useRef<ReturnType<typeof setTimeout> | 0>(0)
  const pointerIdRef = useRef<number | null>(null)
  const RADIUS = 26
  const DEADZONE = 0.28

  const clearTimers = () => {
    if (xTimerRef.current) {
      clearTimeout(xTimerRef.current)
      xTimerRef.current = 0
    }
    if (yTimerRef.current) {
      clearTimeout(yTimerRef.current)
      yTimerRef.current = 0
    }
  }

  const releaseAll = () => {
    pointerIdRef.current = null
    clearTimers()
    vectorRef.current = { nx: 0, ny: 0 }
    setKnob({ x: 0, y: 0, active: false })
  }

  useEffect(() => {
    const onBlur = () => releaseAll()
    const onVis = () => {
      if (document.hidden) releaseAll()
    }
    window.addEventListener('blur', onBlur)
    document.addEventListener('visibilitychange', onVis)
    return () => {
      window.removeEventListener('blur', onBlur)
      document.removeEventListener('visibilitychange', onVis)
      clearTimers()
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  const scheduleAxis = (axis: 'x' | 'y') => {
    const val = axis === 'x' ? vectorRef.current.nx : vectorRef.current.ny
    const mag = Math.abs(val)
    if (mag < DEADZONE) return
    const seq =
      axis === 'x'
        ? val > 0
          ? '\x1b[C'
          : '\x1b[D'
        : val > 0
          ? '\x1b[B'
          : '\x1b[A'
    send(seq)
    hapticPulse(6)
    const factor = speedFactor(axis === 'x' ? ratesRef.current.x : ratesRef.current.y)
    const baseDelay = Math.max(48, Math.min(230, 250 - mag * 200))
    const delay = Math.round(Math.max(32, Math.min(360, baseDelay * factor)))
    const timer = setTimeout(() => scheduleAxis(axis), delay)
    if (axis === 'x') xTimerRef.current = timer
    else yTimerRef.current = timer
  }

  const updatePointer = (clientX: number, clientY: number) => {
    const el = padRef.current
    if (!el) return
    const rect = el.getBoundingClientRect()
    const cx = rect.left + rect.width / 2
    const cy = rect.top + rect.height / 2
    let dx = clientX - cx
    let dy = clientY - cy
    const dist = Math.hypot(dx, dy)
    if (dist > RADIUS) {
      dx = (dx / dist) * RADIUS
      dy = (dy / dist) * RADIUS
    }
    const prevNx = vectorRef.current.nx
    const prevNy = vectorRef.current.ny
    const nx = dx / RADIUS
    const ny = dy / RADIUS
    vectorRef.current = { nx, ny }
    setKnob({ x: dx, y: dy, active: true })

    const xActive = Math.abs(nx) >= DEADZONE
    const xFlipped = xActive && Math.abs(prevNx) >= DEADZONE && Math.sign(nx) !== Math.sign(prevNx)
    if (xFlipped) {
      if (xTimerRef.current) {
        clearTimeout(xTimerRef.current)
        xTimerRef.current = 0
      }
      scheduleAxis('x')
    } else if (xActive && Math.abs(prevNx) < DEADZONE && !xTimerRef.current) {
      scheduleAxis('x')
    } else if (!xActive && xTimerRef.current) {
      clearTimeout(xTimerRef.current)
      xTimerRef.current = 0
    }

    const yActive = Math.abs(ny) >= DEADZONE
    const yFlipped = yActive && Math.abs(prevNy) >= DEADZONE && Math.sign(ny) !== Math.sign(prevNy)
    if (yFlipped) {
      if (yTimerRef.current) {
        clearTimeout(yTimerRef.current)
        yTimerRef.current = 0
      }
      scheduleAxis('y')
    } else if (yActive && Math.abs(prevNy) < DEADZONE && !yTimerRef.current) {
      scheduleAxis('y')
    } else if (!yActive && yTimerRef.current) {
      clearTimeout(yTimerRef.current)
      yTimerRef.current = 0
    }
  }

  const handleDown = (e: ReactPointerEvent<HTMLDivElement>) => {
    e.preventDefault()
    e.stopPropagation()
    pointerIdRef.current = e.pointerId
    try {
      e.currentTarget.setPointerCapture(e.pointerId)
    } catch {
      /* ignore */
    }
    hapticPulse(10)
    updatePointer(e.clientX, e.clientY)
  }

  const handleMove = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (pointerIdRef.current !== e.pointerId) return
    e.preventDefault()
    e.stopPropagation()
    updatePointer(e.clientX, e.clientY)
  }

  const handleUp = (e: ReactPointerEvent<HTMLDivElement>) => {
    e.stopPropagation()
    if (pointerIdRef.current !== e.pointerId) return
    releaseAll()
  }

  const stopTouch = (e: ReactTouchEvent<HTMLDivElement>) => {
    e.stopPropagation()
  }

  return (
    <div
      onTouchStart={stopTouch}
      onTouchMove={stopTouch}
      onTouchEnd={stopTouch}
      onTouchCancel={stopTouch}
      className="border-border/70 bg-background/70 flex items-center justify-between gap-3 border-b px-3 py-2 select-none"
    >
      <div
        ref={padRef}
        role="application"
        aria-label="虚拟方向摇杆"
        style={{ touchAction: 'none' }}
        onPointerDown={handleDown}
        onPointerMove={handleMove}
        onPointerUp={handleUp}
        onPointerCancel={handleUp}
        onLostPointerCapture={releaseAll}
        className="border-border bg-secondary/95 relative flex size-[76px] shrink-0 touch-none items-center justify-center rounded-full border shadow-inner select-none"
      >
        <ChevronUp className="text-muted-foreground/65 pointer-events-none absolute top-1 size-3.5" />
        <ChevronDown className="text-muted-foreground/65 pointer-events-none absolute bottom-1 size-3.5" />
        <ChevronLeft className="text-muted-foreground/65 pointer-events-none absolute left-1 size-3.5" />
        <ChevronRight className="text-muted-foreground/65 pointer-events-none absolute right-1 size-3.5" />
        <div
          className={cn(
            'pointer-events-none absolute flex size-8 items-center justify-center rounded-full shadow-md transition-transform duration-75',
            knob.active
              ? 'scale-105 bg-[var(--claude)] text-white'
              : 'bg-foreground/20 text-foreground/80',
          )}
          style={{ transform: `translate(${knob.x}px, ${knob.y}px)` }}
        >
          <Gamepad2 className="size-3.5" />
        </div>
      </div>

      {/* Independent X / Y axis repeat speed selectors */}
      <div className="flex min-w-0 flex-1 flex-col gap-1.5 text-[11px]">
        <div className="flex items-center justify-between gap-2">
          <span className="text-muted-foreground shrink-0 font-medium">左右 X 重复</span>
          <div className="flex items-center gap-1" role="group" aria-label="摇杆 X 轴重复速度">
            {SPEED_OPTIONS.map((opt) => (
              <button
                key={opt.id}
                type="button"
                onPointerDown={(e) => e.preventDefault()}
                onClick={() => onRatesChange({ ...rates, x: opt.id })}
                aria-pressed={rates.x === opt.id}
                className={cn(
                  'min-h-[32px] min-w-[36px] rounded-lg px-2 font-medium transition-colors',
                  rates.x === opt.id
                    ? 'bg-foreground text-background'
                    : 'bg-secondary text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground',
                )}
              >
                {opt.label}
              </button>
            ))}
          </div>
        </div>
        <div className="flex items-center justify-between gap-2">
          <span className="text-muted-foreground shrink-0 font-medium">上下 Y 重复</span>
          <div className="flex items-center gap-1" role="group" aria-label="摇杆 Y 轴重复速度">
            {SPEED_OPTIONS.map((opt) => (
              <button
                key={opt.id}
                type="button"
                onPointerDown={(e) => e.preventDefault()}
                onClick={() => onRatesChange({ ...rates, y: opt.id })}
                aria-pressed={rates.y === opt.id}
                className={cn(
                  'min-h-[32px] min-w-[36px] rounded-lg px-2 font-medium transition-colors',
                  rates.y === opt.id
                    ? 'bg-foreground text-background'
                    : 'bg-secondary text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground',
                )}
              >
                {opt.label}
              </button>
            ))}
          </div>
        </div>
      </div>
    </div>
  )
}

export function MobileInput({
  send,
  setCtrl,
  ctrlArmed,
  keyboardUp,
  compose,
  onComposeChange,
  onUploadFiles,
  audioSubId = 0,
  getAudioSubId,
}: MobileInputProps) {
  const [value, setValue] = useState('')
  const [attachments, setAttachments] = useState<AttachedFile[]>([])
  const [uploading, setUploading] = useState(false)
  const [showJoystick, setShowJoystick] = useState(false)
  const [joystickRates, setJoystickRates] = useState<JoystickRates>(() => loadJoystickRates())
  const [customizing, setCustomizing] = useState(false)
  const [visibleKeys, setVisibleKeys] = useState<string[]>(() => loadKeyOrder())
  const [micActive, setMicActive] = useState(false)
  const [micStarting, setMicStarting] = useState(false)
  const [micLevel, setMicLevel] = useState(0)
  const [micSecs, setMicSecs] = useState(0)

  const hasMotionSensor = supportsDeviceMotion()
  const isTouchDevice = hasCoarsePointer()
  const needsMotionPermission = getDeviceMotionRequestPermission() !== null
  const showMotionButton = hasMotionSensor && (isTouchDevice || needsMotionPermission)
  const [shakeEnabled, setShakeEnabled] = useState<boolean>(
    () => showMotionButton && !needsMotionPermission,
  )

  const taRef = useRef<HTMLTextAreaElement>(null)
  const fileInputRef = useRef<HTMLInputElement>(null)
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

  // Push-to-Talk vs Tap-to-Toggle pointer state
  const micPressStartRef = useRef<number>(0)
  const micPointerIdRef = useRef<number | null>(null)
  const micWasActiveOnDownRef = useRef<boolean>(false)

  // Toolbar swipe gesture refs (both X & Y to prevent horizontal scroll false triggers)
  const swipeStartRef = useRef<{ x: number; y: number } | null>(null)
  // Shake-to-Undo multi-peak debounce (>=2 peaks within 600ms)
  const shakePeaksRef = useRef<number[]>([])
  const lastShakeRef = useRef<number>(0)

  const visibleKeyDefs = useMemo(() => {
    const map = new Map(ALL_KEYS.map((k) => [k.k, k]))
    return visibleKeys.map((id) => map.get(id)).filter((k): k is ShortcutKeyDef => Boolean(k))
  }, [visibleKeys])

  useEffect(() => {
    if (compose) taRef.current?.focus()
  }, [compose])

  // Track recording elapsed seconds while mic is active
  useEffect(() => {
    if (!micActive) return
    const started = Date.now()
    const t = setInterval(() => {
      setMicSecs(Math.floor((Date.now() - started) / 1000))
    }, 500)
    return () => clearInterval(t)
  }, [micActive])

  // Revoke ALL object URLs and dispose mic bridge cleanly on unmount
  useEffect(() => {
    return () => {
      micRef.current?.dispose()
      micRef.current = null
      for (const att of attachmentsRef.current) {
        if (att.previewUrl) URL.revokeObjectURL(att.previewUrl)
      }
    }
  }, [])

  // REX-49: Shake-to-Undo Close via devicemotion sensor with >=2 peaks within 600ms debounce
  useEffect(() => {
    if (!shakeEnabled || !supportsDeviceMotion()) return
    const onMotion = (ev: DeviceMotionEvent) => {
      const lin = ev.acceleration
      let delta = 0
      if (lin && (lin.x !== null || lin.y !== null || lin.z !== null)) {
        delta = Math.hypot(lin.x ?? 0, lin.y ?? 0, lin.z ?? 0)
      } else if (ev.accelerationIncludingGravity) {
        const g = ev.accelerationIncludingGravity
        const mag = Math.hypot(g.x ?? 0, g.y ?? 0, g.z ?? 0)
        delta = Math.abs(mag - 9.81)
      }
      if (delta < 12.5) return

      const now = Date.now()
      const peaks = shakePeaksRef.current.filter((t) => now - t <= 600)
      const lastPeak = peaks.length > 0 ? peaks[peaks.length - 1] : 0
      if (now - lastPeak >= 100) {
        peaks.push(now)
      }
      shakePeaksRef.current = peaks

      if (peaks.length >= 2 && now - lastShakeRef.current > 2200) {
        shakePeaksRef.current = []
        lastShakeRef.current = now
        hapticPulse(18)
        playNotifySound('tap')
        window.dispatchEvent(new CustomEvent('kore:undo-close-trigger', { detail: {} }))
      }
    }
    window.addEventListener('devicemotion', onMotion)
    return () => window.removeEventListener('devicemotion', onMotion)
  }, [shakeEnabled])

  // iOS 13+ requires DeviceMotionEvent.requestPermission() inside a direct user tap gesture
  const toggleShakeToUndo = async () => {
    if (shakeEnabled) {
      setShakeEnabled(false)
      hapticPulse(6)
      toast('已关闭摇一摇撤销关闭')
      return
    }
    const reqPerm = getDeviceMotionRequestPermission()
    if (reqPerm) {
      try {
        const res = await reqPerm()
        if (res !== 'granted') {
          toast.warning('未授予运动传感器权限，请使用撤销按钮')
          return
        }
      } catch {
        toast.warning('无法请求运动传感器权限')
        return
      }
    }
    setShakeEnabled(true)
    hapticPulse(10)
    playNotifySound('tap')
    toast.success('已启用摇一摇撤销关闭')
  }

  const grow = () => {
    const ta = taRef.current
    if (!ta) return
    ta.style.height = 'auto'
    ta.style.height = Math.min(140, ta.scrollHeight) + 'px'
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
      const next = incoming.slice(0, remaining).map((file) => ({
        id: `${file.name}-${file.size}-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`,
        file,
        previewUrl: file.type.startsWith('image/') ? URL.createObjectURL(file) : undefined,
      }))
      if (incoming.length > remaining) {
        toast.warning(`已截断至最多 ${MAX_ATTACHMENTS} 个附件`)
      }
      return [...prev, ...next]
    })
  }

  const removeAttachment = (id: string) => {
    setAttachments((prev) => {
      const target = prev.find((a) => a.id === id)
      if (target?.previewUrl) URL.revokeObjectURL(target.previewUrl)
      return prev.filter((a) => a.id !== id)
    })
  }

  const sendLine = async () => {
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
          // Preserve all failed attachments; only revoke/remove attachments that actually succeeded.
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
          // If some files succeeded before failure, keep their paths in the text box so user doesn't re-upload them
          if (res.escapedPaths.length > 0) {
            const joined = res.escapedPaths.join(' ')
            setValue((prev) => (prev ? `${joined} ${prev}` : `${joined} `))
          }
          toast.error('附件上传失败，已保留未发送的附件', {
            description: res.errors[0] || '请检查网络后重试或移除失败文件',
          })
          return
        }

        // All attachments succeeded -> revoke preview URLs and clear snapshot
        for (const a of snapshot) {
          if (a.previewUrl) URL.revokeObjectURL(a.previewUrl)
        }
        const snapshotIds = new Set(snapshot.map((a) => a.id))
        setAttachments((prev) => prev.filter((a) => !snapshotIds.has(a.id)))
        if (res.escapedPaths.length > 0) {
          prefix = res.escapedPaths.join(' ') + (value.trim() ? ' ' : '')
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

    const payload = prefix + value
    send(payload + '\r')
    hapticPulse(8)
    setValue('')
    requestAnimationFrame(() => {
      grow()
      taRef.current?.focus()
    })
  }

  const ensureMicBridge = (): MicBridgeHandle => {
    if (!micRef.current) {
      micRef.current = createMicBridge({
        getSubId: () =>
          getAudioSubIdRef.current ? getAudioSubIdRef.current() : audioSubIdRef.current,
        onLevel: (lvl) => setMicLevel(lvl),
        onStateChange: (rec) => {
          setMicActive(rec)
          if (!rec) {
            setMicStarting(false)
            setMicLevel(0)
          }
        },
        onError: (err) => {
          setMicActive(false)
          setMicStarting(false)
          setMicLevel(0)
          toast.error('麦克风启动失败', { description: err.message })
        },
      })
    }
    return micRef.current
  }

  const stopMic = () => {
    micRef.current?.stop()
    setMicActive(false)
    setMicStarting(false)
    setMicLevel(0)
    setMicSecs(0)
    hapticPulse(8)
  }

  // Push-to-Talk (hold >= 250ms -> release stops) AND Tap-to-Toggle (tap < 250ms -> stays on until next tap).
  // Calls mic.start() synchronously inside pointerdown so iOS Safari unlocks AudioContext in the user gesture!
  const onMicPointerDown = (e: ReactPointerEvent<HTMLButtonElement>) => {
    if (e.button !== 0 && e.pointerType === 'mouse') return
    e.preventDefault()
    e.stopPropagation()
    micPointerIdRef.current = e.pointerId
    try {
      e.currentTarget.setPointerCapture(e.pointerId)
    } catch {
      /* ignore */
    }
    if (micActive || micStarting) {
      micWasActiveOnDownRef.current = true
      stopMic()
      return
    }
    micWasActiveOnDownRef.current = false
    micPressStartRef.current = performance.now()
    setMicStarting(true)
    const bridge = ensureMicBridge()
    void bridge.start().then((ok) => {
      setMicStarting(false)
      if (ok) {
        setMicSecs(0)
        setMicActive(true)
        hapticPulse(12)
        playNotifySound('tap')
      }
    })
  }

  const onMicPointerUp = (e: ReactPointerEvent<HTMLButtonElement>) => {
    e.stopPropagation()
    if (micPointerIdRef.current !== e.pointerId) return
    micPointerIdRef.current = null
    if (micWasActiveOnDownRef.current) {
      micWasActiveOnDownRef.current = false
      return
    }
    const heldMs = performance.now() - micPressStartRef.current
    if (heldMs >= HOLD_TO_TALK_THRESHOLD_MS) {
      // Hold-to-Talk release -> stop immediately (even if permission prompt was still pending)
      stopMic()
    }
    // Quick tap (< 250ms) stays latched ON in Tap-to-Toggle mode!
  }

  const onMicPointerCancel = (e: ReactPointerEvent<HTMLButtonElement>) => {
    e.stopPropagation()
    if (micPointerIdRef.current !== e.pointerId) return
    micPointerIdRef.current = null
    if (!micWasActiveOnDownRef.current && (micActive || micStarting)) {
      stopMic()
    }
    micWasActiveOnDownRef.current = false
  }

  const toggleKeyVisibility = (k: string) => {
    setVisibleKeys((prev) => {
      const exists = prev.includes(k)
      const next = exists
        ? prev.length > 1
          ? prev.filter((id) => id !== k)
          : prev
        : [...prev, k]
      saveKeyOrder(next)
      return next
    })
  }

  const moveKey = (k: string, dir: -1 | 1) => {
    setVisibleKeys((prev) => {
      const idx = prev.indexOf(k)
      if (idx < 0) return prev
      const target = idx + dir
      if (target < 0 || target >= prev.length) return prev
      const next = [...prev]
      const tmp = next[idx]
      next[idx] = next[target]
      next[target] = tmp
      saveKeyOrder(next)
      return next
    })
  }

  // Swipe-up on toolbar opens multi-line Compose Drawer; swipe-down closes it.
  // Require strict vertical dominance (|dy| > |dx| * 1.5) so horizontal strip scrolls never trigger Compose.
  const onToolbarTouchStart = (e: ReactTouchEvent<HTMLDivElement>) => {
    if (e.touches.length === 1) {
      swipeStartRef.current = { x: e.touches[0].clientX, y: e.touches[0].clientY }
    } else {
      swipeStartRef.current = null
    }
  }
  const onToolbarTouchEnd = (e: ReactTouchEvent<HTMLDivElement>) => {
    if (!swipeStartRef.current || e.changedTouches.length === 0) return
    const dx = e.changedTouches[0].clientX - swipeStartRef.current.x
    const dy = e.changedTouches[0].clientY - swipeStartRef.current.y
    swipeStartRef.current = null
    if (Math.abs(dy) <= 28 || Math.abs(dy) <= Math.abs(dx) * 1.5) return
    if (dy < -28 && !compose) {
      onComposeChange(true)
      hapticPulse(8)
    } else if (dy > 28 && compose) {
      onComposeChange(false)
    }
  }

  const handleJoystickRatesChange = (next: JoystickRates) => {
    setJoystickRates(next)
    saveJoystickRates(next)
  }

  return (
    <div
      className="bg-card border-border/80 flex shrink-0 flex-col border-t"
      style={{
        paddingBottom: keyboardUp ? '4px' : 'max(8px, env(safe-area-inset-bottom, 0px))',
      }}
    >
      {/* Live Push-to-Talk Recording Indicator Banner */}
      {(micActive || micStarting) && (
        <div
          aria-live="polite"
          className="border-border/70 flex items-center justify-between gap-2 border-b bg-rose-500/10 px-3 py-1.5 text-[11.5px] text-rose-700 dark:text-rose-200"
        >
          <div className="flex items-center gap-2">
            <span className="inline-block size-2 animate-pulse rounded-full bg-rose-500" />
            <span className="font-medium">
              {micStarting && !micActive
                ? '正在启动麦克风…'
                : `正在录音 · ${formatRecDuration(micSecs)}`}
            </span>
          </div>
          <button
            type="button"
            onPointerDown={(e) => e.preventDefault()}
            onClick={stopMic}
            className="inline-flex min-h-[32px] items-center gap-1 rounded-full bg-rose-500 px-2.5 text-[11px] font-medium text-white active:brightness-95"
          >
            <Square className="size-2.5 fill-current" />
            <span>停止</span>
          </button>
        </div>
      )}

      {/* Expanded Virtual Haptic Arrow Joystick + X/Y Repeat Speed Selector */}
      {showJoystick && (
        <ArrowJoystick
          send={send}
          rates={joystickRates}
          onRatesChange={handleJoystickRatesChange}
        />
      )}

      {/* Customizable Shortcut Editor Drawer */}
      {customizing && (
        <div className="border-border/70 bg-background/70 border-b px-3 py-2">
          <div className="text-muted-foreground mb-1.5 flex items-center justify-between text-[11px] font-medium">
            <span>自定义快捷键栏（点击增删 / 排序）</span>
            <button
              type="button"
              onClick={() => setCustomizing(false)}
              className="text-foreground hover:bg-secondary min-h-[32px] rounded-full px-3 text-[12px]"
            >
              完成
            </button>
          </div>
          <div className="flex flex-wrap gap-1.5">
            {ALL_KEYS.map((item) => {
              const active = visibleKeys.includes(item.k)
              return (
                <div
                  key={item.k}
                  className={cn(
                    'flex min-h-[36px] items-center gap-0.5 rounded-full border px-2 text-[11.5px]',
                    active
                      ? 'border-foreground/30 bg-foreground text-background'
                      : 'border-border bg-secondary/70 text-muted-foreground',
                  )}
                >
                  <button
                    type="button"
                    onClick={() => toggleKeyVisibility(item.k)}
                    className="min-h-[32px] px-1"
                  >
                    {item.label || item.name}
                  </button>
                  {active && (
                    <>
                      <button
                        type="button"
                        onClick={() => moveKey(item.k, -1)}
                        aria-label={`左移 ${item.name}`}
                        className="flex min-h-[32px] min-w-[26px] items-center justify-center opacity-80 hover:opacity-100"
                      >
                        ‹
                      </button>
                      <button
                        type="button"
                        onClick={() => moveKey(item.k, 1)}
                        aria-label={`右移 ${item.name}`}
                        className="flex min-h-[32px] min-w-[26px] items-center justify-center opacity-80 hover:opacity-100"
                      >
                        ›
                      </button>
                    </>
                  )}
                </div>
              )
            })}
          </div>
        </div>
      )}

      {/* Multi-line Compose Input Drawer (up to 10 photo/file attachments) */}
      {compose && (
        <div className="flex flex-col gap-2 pt-2 pr-[max(10px,env(safe-area-inset-right,0px))] pl-[max(10px,env(safe-area-inset-left,0px))]">
          {attachments.length > 0 && (
            <div className="flex items-center gap-1.5 overflow-x-auto pb-0.5 [scrollbar-width:none] [&::-webkit-scrollbar]:hidden">
              {attachments.map((att) => (
                <div
                  key={att.id}
                  className="border-border bg-secondary text-foreground relative flex shrink-0 items-center gap-1.5 rounded-xl border py-1 pr-1 pl-2 text-[11.5px]"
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
                  <span className="max-w-[100px] truncate">{att.file.name}</span>
                  <button
                    type="button"
                    onClick={() => removeAttachment(att.id)}
                    aria-label={`移除附件 ${att.file.name}`}
                    className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-8 shrink-0 items-center justify-center rounded-full"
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

          <div className="flex items-end gap-2">
            {onUploadFiles && (
              <>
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
                <button
                  type="button"
                  onPointerDown={(e) => e.preventDefault()}
                  onClick={() => fileInputRef.current?.click()}
                  aria-label="添加图片或文件"
                  title={`附加图片或文件（最多 ${MAX_ATTACHMENTS} 个）`}
                  className="bg-secondary text-foreground active:bg-accent border-border/70 flex size-10 shrink-0 items-center justify-center rounded-xl border"
                >
                  <Paperclip className="size-[17px]" />
                </button>
              </>
            )}
            <textarea
              ref={taRef}
              rows={2}
              value={value}
              aria-label="多行终端输入框"
              onChange={(e) => {
                setValue(e.target.value)
                grow()
              }}
              onKeyDown={(e) => {
                // Bare Enter inserts newline on mobile; Ctrl/Cmd+Enter or Send button submits.
                if (e.key === 'Enter' && (e.metaKey || e.ctrlKey) && !e.nativeEvent.isComposing) {
                  e.preventDefault()
                  void sendLine()
                }
              }}
              enterKeyHint="enter"
              autoCapitalize="off"
              autoComplete="off"
              autoCorrect="off"
              spellCheck={false}
              placeholder="多行输入… 回车换行，点右侧按钮或 Ctrl/⌘+Enter 发送"
              className="bg-secondary text-foreground placeholder:text-muted-foreground border-border/70 focus-visible:ring-ring max-h-[140px] min-w-0 flex-1 resize-none rounded-xl border px-3 py-2 text-[16px] leading-snug outline-none focus-visible:ring-2"
            />
            <button
              type="button"
              disabled={uploading}
              onPointerDown={(e) => e.preventDefault()}
              onClick={() => void sendLine()}
              aria-label="发送"
              title="发送"
              className="flex size-10 shrink-0 items-center justify-center rounded-xl bg-[var(--claude)] text-white active:brightness-95 disabled:opacity-50"
            >
              <SendHorizontal className="size-[18px]" />
            </button>
          </div>
        </div>
      )}

      {/* Shortcut Toolbar + Swipe-up handle + Virtual Haptic Joystick + Push-to-Talk Mic */}
      <div
        onTouchStart={onToolbarTouchStart}
        onTouchEnd={onToolbarTouchEnd}
        className="flex items-center gap-1.5 overflow-x-auto pt-2 pr-[max(8px,env(safe-area-inset-right,0px))] pl-[max(8px,env(safe-area-inset-left,0px))] [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
        role="toolbar"
        aria-label="终端额外按键"
      >
        <button
          type="button"
          onPointerDown={(e) => e.preventDefault()}
          onClick={() => onComposeChange(!compose)}
          aria-pressed={compose}
          aria-label="多行输入框"
          title="上滑或点击切换多行 Compose 输入框"
          className={cn(
            'flex min-h-[40px] shrink-0 items-center justify-center gap-1 rounded-lg px-2.5',
            compose ? 'bg-[var(--claude)] text-white' : 'bg-secondary text-foreground',
          )}
        >
          <Keyboard className="size-[17px]" />
          {compose ? <ChevronDown className="size-3.5" /> : <ChevronUp className="size-3.5" />}
        </button>

        {/* Push-to-Talk (Hold >= 250ms) & Tap-to-Toggle PCM16k Microphone Button */}
        <button
          type="button"
          onPointerDown={onMicPointerDown}
          onPointerUp={onMicPointerUp}
          onPointerCancel={onMicPointerCancel}
          onLostPointerCapture={onMicPointerCancel}
          aria-pressed={micActive}
          aria-label={micActive ? '停止语音麦克风' : '按住说话或轻点开关语音麦克风'}
          title={
            micActive
              ? '点击停止麦克风音频流'
              : '按住说话 (Hold-to-Talk) 或轻点开关 (PCM 16k)'
          }
          style={{
            touchAction: 'none',
            ...(micActive
              ? { boxShadow: `0 0 0 ${Math.round(2 + micLevel * 6)}px rgba(244,63,94,0.35)` }
              : undefined),
          }}
          className={cn(
            'relative flex min-h-[40px] min-w-[40px] shrink-0 touch-none items-center justify-center rounded-lg transition-colors select-none',
            micActive
              ? 'bg-rose-500 text-white'
              : micStarting
                ? 'bg-rose-500/75 text-white animate-pulse'
                : 'bg-secondary text-foreground hover:bg-foreground/[0.08]',
          )}
        >
          <Mic className={cn('size-[17px]', micActive && 'animate-pulse')} />
        </button>

        {/* Virtual Haptic Arrow Joystick toggle */}
        <button
          type="button"
          onPointerDown={(e) => e.preventDefault()}
          onClick={() => {
            setShowJoystick((v) => !v)
            hapticPulse(8)
          }}
          aria-pressed={showJoystick}
          aria-label="方向摇杆"
          title="虚拟触觉方向摇杆"
          className={cn(
            'flex min-h-[40px] min-w-[40px] shrink-0 items-center justify-center rounded-lg',
            showJoystick
              ? 'bg-[var(--claude)] text-white'
              : 'bg-secondary text-foreground hover:bg-foreground/[0.08]',
          )}
        >
          <Gamepad2 className="size-[17px]" />
        </button>

        {/* Accessible iOS permission button placed early when iOS permission has not yet been granted */}
        {showMotionButton && needsMotionPermission && !shakeEnabled && (
          <button
            type="button"
            onPointerDown={(e) => e.preventDefault()}
            onClick={() => void toggleShakeToUndo()}
            aria-pressed={false}
            aria-label="授权并启用摇一摇撤销"
            title="授权运动传感器以启用摇一摇撤销"
            className="bg-secondary text-foreground hover:bg-foreground/[0.08] flex min-h-[40px] shrink-0 items-center gap-1 rounded-lg px-2.5 text-[12px] font-medium"
          >
            <Vibrate className="size-[15px]" />
            <span>摇一摇</span>
          </button>
        )}

        {visibleKeyDefs.map((key) => {
          const isCtrl = key.k === 'ctrl'
          const Icon = key.icon
          return (
            <button
              key={key.k}
              type="button"
              onPointerDown={(e) => e.preventDefault()}
              onClick={() => {
                hapticPulse(6)
                if (isCtrl) setCtrl(!ctrlArmed)
                else if (key.seq) send(key.seq)
              }}
              aria-pressed={isCtrl ? ctrlArmed : undefined}
              aria-label={key.name}
              title={key.name}
              className={cn(
                'flex min-h-[40px] shrink-0 items-center justify-center gap-0.5 rounded-lg font-mono text-[13px] font-semibold',
                key.wide ? 'px-3' : 'min-w-[40px]',
                isCtrl && ctrlArmed
                  ? 'bg-[var(--claude)] text-white'
                  : 'bg-secondary text-foreground active:bg-accent hover:bg-foreground/[0.08]',
              )}
            >
              {Icon && (
                <Icon className={cn('shrink-0', key.k === 'stab' ? 'size-[15px]' : 'size-[18px]')} />
              )}
              {key.label}
            </button>
          )
        })}

        {/* Shake-to-Undo arm/toggle button */}
        {showMotionButton && !(needsMotionPermission && !shakeEnabled) && (
          <button
            type="button"
            onPointerDown={(e) => e.preventDefault()}
            onClick={() => void toggleShakeToUndo()}
            aria-pressed={shakeEnabled}
            aria-label={shakeEnabled ? '关闭摇一摇撤销' : '启用摇一摇撤销'}
            title={
              shakeEnabled
                ? '摇一摇撤销已开启（点击关闭）'
                : '点击开启摇一摇撤销（iOS 需授权运动传感器）'
            }
            className={cn(
              'flex min-h-[40px] min-w-[40px] shrink-0 items-center justify-center rounded-lg transition-colors',
              shakeEnabled
                ? 'bg-[var(--claude)] text-white'
                : 'bg-secondary text-muted-foreground hover:bg-foreground/[0.08]',
            )}
          >
            <Vibrate className="size-[16px]" />
          </button>
        )}

        {/* Accessible Undo Close button (complements Shake-to-Undo) */}
        <button
          type="button"
          onPointerDown={(e) => e.preventDefault()}
          onClick={() => {
            hapticPulse(10)
            window.dispatchEvent(new CustomEvent('kore:undo-close-trigger', { detail: {} }))
          }}
          aria-label="撤销关闭"
          title="撤销关闭（也可摇一摇触发）"
          className="bg-secondary text-foreground active:bg-accent hover:bg-foreground/[0.08] flex min-h-[40px] min-w-[40px] shrink-0 items-center justify-center rounded-lg"
        >
          <Undo2 className="size-[16px]" />
        </button>

        {/* Shortcut Bar Customizer Toggle */}
        <button
          type="button"
          onPointerDown={(e) => e.preventDefault()}
          onClick={() => setCustomizing((v) => !v)}
          aria-pressed={customizing}
          aria-label="自定义按键"
          title="自定义快捷键栏"
          className={cn(
            'flex min-h-[40px] min-w-[40px] shrink-0 items-center justify-center rounded-lg',
            customizing
              ? 'bg-foreground text-background'
              : 'bg-secondary text-muted-foreground hover:bg-foreground/[0.08]',
          )}
        >
          <SlidersHorizontal className="size-[15px]" />
        </button>
      </div>
    </div>
  )
}
