// REX-49: Mobile terminal input — swipe-up multi-line Compose Drawer (up to 10 photo/file
// attachments), customizable shortcut bar, virtual haptic Arrow Joystick with independent X/Y
// repeat rates, Shake-to-Undo (`kore:undo-close-trigger`), and Push-to-Talk PCM16k Mic button.
import { useEffect, useMemo, useRef, useState, type PointerEvent as ReactPointerEvent, type TouchEvent as ReactTouchEvent } from 'react'
import {
  ArrowBigUp,
  ArrowDown,
  ArrowLeft,
  ArrowRight,
  ArrowUp,
  ChevronDown,
  ChevronUp,
  Gamepad2,
  Keyboard,
  Mic,
  MicOff,
  Paperclip,
  SendHorizontal,
  SlidersHorizontal,
  Undo2,
  Vibrate,
  X,
} from 'lucide-react'
import type { LucideIcon } from 'lucide-react'
import { toast } from 'sonner'
import { cn } from '@/lib/utils'
import { createMicBridge, playNotifySound, type MicBridgeHandle } from '@/lib/term/audio-bridge'

const CUSTOM_KEYS_STORAGE = 'kore.mobile.shortcuts.v1'
const MAX_ATTACHMENTS = 10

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

interface AttachedFile {
  id: string
  file: File
  previewUrl?: string
}

export interface MobileInputProps {
  send: (data: string) => void
  setCtrl: (on: boolean) => void
  ctrlArmed: boolean
  keyboardUp: boolean
  compose: boolean
  onComposeChange: (open: boolean) => void
  onUploadFiles?: (files: File[]) => Promise<string[]>
  audioSubId?: number
}

// Virtual haptic Arrow Joystick with independent X and Y repeat timers
function ArrowJoystick({ send }: { send: (seq: string) => void }) {
  const padRef = useRef<HTMLDivElement>(null)
  const [knob, setKnob] = useState({ x: 0, y: 0, active: false })
  const vectorRef = useRef({ nx: 0, ny: 0 })
  const xTimerRef = useRef<ReturnType<typeof setTimeout> | 0>(0)
  const yTimerRef = useRef<ReturnType<typeof setTimeout> | 0>(0)
  const pointerIdRef = useRef<number | null>(null)
  const RADIUS = 22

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

  useEffect(() => clearTimers, [])

  const scheduleAxis = (axis: 'x' | 'y') => {
    const val = axis === 'x' ? vectorRef.current.nx : vectorRef.current.ny
    const mag = Math.abs(val)
    if (mag < 0.28) return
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
    // Independent axis repeat rate: faster as thumb pushes further out (48ms .. 230ms)
    const delay = Math.round(Math.max(48, Math.min(230, 250 - mag * 200)))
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

    if (Math.abs(nx) >= 0.28 && Math.abs(prevNx) < 0.28 && !xTimerRef.current) {
      scheduleAxis('x')
    } else if (Math.abs(nx) < 0.28 && xTimerRef.current) {
      clearTimeout(xTimerRef.current)
      xTimerRef.current = 0
    }

    if (Math.abs(ny) >= 0.28 && Math.abs(prevNy) < 0.28 && !yTimerRef.current) {
      scheduleAxis('y')
    } else if (Math.abs(ny) < 0.28 && yTimerRef.current) {
      clearTimeout(yTimerRef.current)
      yTimerRef.current = 0
    }
  }

  const handleDown = (e: ReactPointerEvent<HTMLDivElement>) => {
    e.preventDefault()
    pointerIdRef.current = e.pointerId
    e.currentTarget.setPointerCapture(e.pointerId)
    hapticPulse(10)
    updatePointer(e.clientX, e.clientY)
  }

  const handleMove = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (pointerIdRef.current !== e.pointerId) return
    e.preventDefault()
    updatePointer(e.clientX, e.clientY)
  }

  const handleUp = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (pointerIdRef.current !== e.pointerId) return
    pointerIdRef.current = null
    clearTimers()
    vectorRef.current = { nx: 0, ny: 0 }
    setKnob({ x: 0, y: 0, active: false })
  }

  return (
    <div
      ref={padRef}
      role="application"
      aria-label="虚拟方向摇杆"
      onPointerDown={handleDown}
      onPointerMove={handleMove}
      onPointerUp={handleUp}
      onPointerCancel={handleUp}
      className="relative flex size-12 shrink-0 touch-none items-center justify-center rounded-full border border-white/[0.12] bg-secondary/90 select-none"
    >
      <Gamepad2 className="pointer-events-none size-3.5 text-muted-foreground/45" />
      <div
        className={cn(
          'pointer-events-none absolute size-6 rounded-full shadow transition-transform duration-75',
          knob.active ? 'bg-[var(--claude)] scale-105' : 'bg-foreground/20',
        )}
        style={{ transform: `translate(${knob.x}px, ${knob.y}px)` }}
      />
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
}: MobileInputProps) {
  const [value, setValue] = useState('')
  const [attachments, setAttachments] = useState<AttachedFile[]>([])
  const [uploading, setUploading] = useState(false)
  const [showJoystick, setShowJoystick] = useState(false)
  const [customizing, setCustomizing] = useState(false)
  const [visibleKeys, setVisibleKeys] = useState<string[]>(() => loadKeyOrder())
  const [micActive, setMicActive] = useState(false)
  const [micLevel, setMicLevel] = useState(0)
  const hasMotionSensor = supportsDeviceMotion()
  const needsMotionPermission = getDeviceMotionRequestPermission() !== null
  const [shakeEnabled, setShakeEnabled] = useState<boolean>(
    () => hasMotionSensor && !needsMotionPermission,
  )

  const taRef = useRef<HTMLTextAreaElement>(null)
  const fileInputRef = useRef<HTMLInputElement>(null)
  const micRef = useRef<MicBridgeHandle | null>(null)
  const swipeStartYRef = useRef<number | null>(null)
  const lastShakeRef = useRef<number>(0)

  const visibleKeyDefs = useMemo(() => {
    const map = new Map(ALL_KEYS.map((k) => [k.k, k]))
    return visibleKeys.map((id) => map.get(id)).filter((k): k is ShortcutKeyDef => Boolean(k))
  }, [visibleKeys])

  useEffect(() => {
    if (compose) taRef.current?.focus()
  }, [compose])

  // Revoke object URLs on unmount
  useEffect(() => {
    return () => {
      micRef.current?.stop()
    }
  }, [])

  // REX-49: Shake-to-Undo Close via devicemotion sensor -> dispatches `kore:undo-close-trigger`
  useEffect(() => {
    if (!shakeEnabled || !supportsDeviceMotion()) return
    const onMotion = (ev: DeviceMotionEvent) => {
      const acc = ev.accelerationIncludingGravity ?? ev.acceleration
      if (!acc) return
      const mag = Math.hypot(acc.x ?? 0, acc.y ?? 0, acc.z ?? 0)
      if (mag > 22) {
        const now = Date.now()
        if (now - lastShakeRef.current > 2200) {
          lastShakeRef.current = now
          hapticPulse(18)
          playNotifySound('tap')
          window.dispatchEvent(new CustomEvent('kore:undo-close-trigger', { detail: {} }))
        }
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
      setUploading(true)
      try {
        const escapedPaths = await onUploadFiles(attachments.map((a) => a.file))
        for (const a of attachments) {
          if (a.previewUrl) URL.revokeObjectURL(a.previewUrl)
        }
        setAttachments([])
        if (escapedPaths.length > 0) {
          prefix = escapedPaths.join(' ') + (value.trim() ? ' ' : '')
        }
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

  const toggleMic = async () => {
    if (micActive) {
      micRef.current?.stop()
      setMicActive(false)
      setMicLevel(0)
      hapticPulse(8)
      return
    }
    if (!micRef.current) {
      micRef.current = createMicBridge({
        subId: audioSubId,
        onLevel: (lvl) => setMicLevel(lvl),
        onError: (err) => {
          setMicActive(false)
          toast.error('麦克风启动失败', { description: err.message })
        },
      })
    }
    const ok = await micRef.current.start()
    if (ok) {
      setMicActive(true)
      hapticPulse(12)
      playNotifySound('tap')
    }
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
  const onToolbarTouchStart = (e: ReactTouchEvent<HTMLDivElement>) => {
    if (e.touches.length === 1) swipeStartYRef.current = e.touches[0].clientY
  }
  const onToolbarTouchEnd = (e: ReactTouchEvent<HTMLDivElement>) => {
    if (swipeStartYRef.current === null || e.changedTouches.length === 0) return
    const dy = e.changedTouches[0].clientY - swipeStartYRef.current
    swipeStartYRef.current = null
    if (dy < -28 && !compose) {
      onComposeChange(true)
      hapticPulse(8)
    } else if (dy > 28 && compose) {
      onComposeChange(false)
    }
  }

  return (
    <div
      className="bg-card flex shrink-0 flex-col border-t border-white/[0.06]"
      style={{ paddingBottom: keyboardUp ? 0 : 'max(8px, env(safe-area-inset-bottom, 0px))' }}
    >
      {/* Customizable Shortcut Editor Drawer */}
      {customizing && (
        <div className="border-b border-white/[0.06] bg-background/60 px-3 py-2">
          <div className="mb-1.5 flex items-center justify-between text-[11px] font-medium text-muted-foreground">
            <span>自定义快捷键栏（点击增删 / 排序）</span>
            <button
              type="button"
              onClick={() => setCustomizing(false)}
              className="rounded-full px-2 py-0.5 text-foreground hover:bg-secondary"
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
                    'flex items-center gap-0.5 rounded-full border px-2 py-0.5 text-[11px]',
                    active
                      ? 'border-foreground/30 bg-foreground text-background'
                      : 'border-white/[0.08] bg-secondary/70 text-muted-foreground',
                  )}
                >
                  <button type="button" onClick={() => toggleKeyVisibility(item.k)}>
                    {item.label || item.name}
                  </button>
                  {active && (
                    <>
                      <button
                        type="button"
                        onClick={() => moveKey(item.k, -1)}
                        aria-label="左移"
                        className="ml-0.5 opacity-75 hover:opacity-100"
                      >
                        ‹
                      </button>
                      <button
                        type="button"
                        onClick={() => moveKey(item.k, 1)}
                        aria-label="右移"
                        className="opacity-75 hover:opacity-100"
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
        <div className="flex flex-col gap-2 px-[max(10px,env(safe-area-inset-left,0px))] pt-2 pr-[max(10px,env(safe-area-inset-right,0px))]">
          {attachments.length > 0 && (
            <div className="flex items-center gap-1.5 overflow-x-auto pb-0.5 [scrollbar-width:none]">
              {attachments.map((att) => (
                <div
                  key={att.id}
                  className="relative flex shrink-0 items-center gap-1.5 rounded-xl border border-white/[0.1] bg-secondary px-2 py-1 text-[11px] text-foreground"
                >
                  {att.previewUrl ? (
                    <img
                      src={att.previewUrl}
                      alt={att.file.name}
                      className="size-6 rounded object-cover"
                    />
                  ) : (
                    <Paperclip className="size-3.5 text-muted-foreground" />
                  )}
                  <span className="max-w-[96px] truncate">{att.file.name}</span>
                  <button
                    type="button"
                    onClick={() => removeAttachment(att.id)}
                    aria-label="移除附件"
                    className="rounded-full p-0.5 text-muted-foreground hover:bg-white/[0.1] hover:text-foreground"
                  >
                    <X className="size-3" />
                  </button>
                </div>
              ))}
              <span className="shrink-0 font-mono text-[10px] text-muted-foreground">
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
                  accept="image/*,*/*"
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
                  className="flex size-10 shrink-0 items-center justify-center rounded-xl bg-secondary text-foreground active:bg-accent"
                >
                  <Paperclip className="size-[17px]" />
                </button>
              </>
            )}
            <textarea
              ref={taRef}
              rows={2}
              value={value}
              onChange={(e) => {
                setValue(e.target.value)
                grow()
              }}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
                  e.preventDefault()
                  void sendLine()
                }
              }}
              enterKeyHint="send"
              autoCapitalize="off"
              autoComplete="off"
              autoCorrect="off"
              spellCheck={false}
              placeholder="多行输入或语音… 回车发送（Shift+Enter 换行）"
              className="bg-secondary text-foreground placeholder:text-muted-foreground max-h-[140px] min-w-0 flex-1 resize-none rounded-xl px-3 py-2 text-[16px] leading-snug outline-none focus:ring-2 focus:ring-[var(--border)]"
            />
            <button
              type="button"
              disabled={uploading}
              onPointerDown={(e) => e.preventDefault()}
              onClick={() => void sendLine()}
              aria-label="发送"
              title="发送（回车）"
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
        className="flex items-center gap-1.5 overflow-x-auto px-[max(8px,env(safe-area-inset-left,0px))] pt-2 pr-[max(8px,env(safe-area-inset-right,0px))] [scrollbar-width:none]"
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
            'flex h-9 shrink-0 items-center justify-center gap-1 rounded-lg px-2.5',
            compose ? 'bg-[var(--claude)] text-white' : 'bg-secondary text-foreground',
          )}
        >
          <Keyboard className="size-[17px]" />
          {compose ? <ChevronDown className="size-3.5" /> : <ChevronUp className="size-3.5" />}
        </button>

        {/* Push-to-Talk PCM16k Microphone Button */}
        <button
          type="button"
          onPointerDown={(e) => e.preventDefault()}
          onClick={() => void toggleMic()}
          aria-pressed={micActive}
          aria-label="语音麦克风"
          title={micActive ? '停止麦克风音频流' : 'Push-to-Talk 远端麦克风 (PCM 16k)'}
          className={cn(
            'relative flex size-9 shrink-0 items-center justify-center rounded-lg transition-colors',
            micActive ? 'bg-rose-500 text-white' : 'bg-secondary text-foreground',
          )}
          style={
            micActive
              ? { boxShadow: `0 0 0 ${Math.round(2 + micLevel * 6)}px rgba(244,63,94,0.35)` }
              : undefined
          }
        >
          {micActive ? <Mic className="size-[17px]" /> : <MicOff className="size-[16px]" />}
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
            'flex size-9 shrink-0 items-center justify-center rounded-lg',
            showJoystick ? 'bg-[var(--claude)] text-white' : 'bg-secondary text-foreground',
          )}
        >
          <Gamepad2 className="size-[17px]" />
        </button>

        {showJoystick && <ArrowJoystick send={send} />}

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
                'flex h-9 shrink-0 items-center justify-center gap-0.5 rounded-lg font-mono text-[13px] font-semibold',
                key.wide ? 'px-3' : 'w-9',
                isCtrl && ctrlArmed
                  ? 'bg-[var(--claude)] text-white'
                  : 'bg-secondary text-foreground active:bg-accent',
              )}
            >
              {Icon && (
                <Icon className={cn('shrink-0', key.k === 'stab' ? 'size-[15px]' : 'size-[18px]')} />
              )}
              {key.label}
            </button>
          )
        })}

        {/* Shake-to-Undo arm/toggle button (requests iOS 13+ DeviceMotionEvent permission inside user tap gesture) */}
        {hasMotionSensor && (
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
              'flex size-9 shrink-0 items-center justify-center rounded-lg transition-colors',
              shakeEnabled ? 'bg-[var(--claude)] text-white' : 'bg-secondary text-muted-foreground',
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
          className="flex size-9 shrink-0 items-center justify-center rounded-lg bg-secondary text-foreground active:bg-accent"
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
            'flex size-9 shrink-0 items-center justify-center rounded-lg',
            customizing ? 'bg-foreground text-background' : 'bg-secondary text-muted-foreground',
          )}
        >
          <SlidersHorizontal className="size-[15px]" />
        </button>
      </div>
    </div>
  )
}
