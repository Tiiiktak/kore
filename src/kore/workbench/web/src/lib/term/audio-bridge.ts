// REX-45 & REX-49: Web Audio synthesized notification sound engine (7 custom sounds listening
// on `kore:notify-sound`) + Push-to-Talk PCM16k microphone bridge streaming AUDIO_PCM (0x08).
import {
  AUDIO_CODEC_PCM16K_MONO,
  AUDIO_DIR_MIC_UP,
  FTYPE_AUDIO_PCM,
  packAudioPcm,
} from './binary-wire'
import { soundVolumeGet } from './settings'
import { kws } from './kws'
import { TOKEN } from '@/lib/api'
import { withBase } from '@/lib/base'

export type NotifySoundName =
  | 'attention'
  | 'warning'
  | 'error'
  | 'success'
  | 'ready'
  | 'loading'
  | 'tap'

const VALID_SOUNDS = new Set<NotifySoundName>([
  'attention',
  'warning',
  'error',
  'success',
  'ready',
  'loading',
  'tap',
])

let sharedCtx: AudioContext | null = null

function getAudioContext(): AudioContext | null {
  if (typeof window === 'undefined') return null
  const Ctor =
    window.AudioContext ||
    (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext
  if (!Ctor) return null
  if (!sharedCtx || sharedCtx.state === 'closed') {
    try {
      sharedCtx = new Ctor()
    } catch {
      return null
    }
  }
  if (sharedCtx.state === 'suspended') {
    void sharedCtx.resume().catch(() => {})
  }
  return sharedCtx
}

interface ToneStep {
  freq: number
  start: number // seconds from now
  dur: number
  type: OscillatorType
  gain: number
  endFreq?: number
}

const SOUND_PATTERNS: Record<NotifySoundName, readonly ToneStep[]> = {
  // Warm ascending fifth chime (C5 -> G5)
  attention: [
    { freq: 523.25, start: 0, dur: 0.11, type: 'triangle', gain: 0.32 },
    { freq: 783.99, start: 0.09, dur: 0.2, type: 'sine', gain: 0.36 },
  ],
  // Two-pulse amber alert (A4 -> F4)
  warning: [
    { freq: 440, start: 0, dur: 0.12, type: 'triangle', gain: 0.3 },
    { freq: 349.23, start: 0.14, dur: 0.18, type: 'triangle', gain: 0.3 },
  ],
  // Low descending double thud (E3 -> C3)
  error: [
    { freq: 220, endFreq: 185, start: 0, dur: 0.13, type: 'sawtooth', gain: 0.2 },
    { freq: 164.81, endFreq: 130.81, start: 0.13, dur: 0.22, type: 'triangle', gain: 0.26 },
  ],
  // Crisp major triad arpeggio (C5 -> E5 -> G5)
  success: [
    { freq: 523.25, start: 0, dur: 0.08, type: 'sine', gain: 0.24 },
    { freq: 659.25, start: 0.07, dur: 0.09, type: 'sine', gain: 0.26 },
    { freq: 783.99, start: 0.14, dur: 0.18, type: 'sine', gain: 0.3 },
  ],
  // Gentle single bell ping (A5)
  ready: [{ freq: 880, start: 0, dur: 0.16, type: 'sine', gain: 0.22 }],
  // Subtle soft low pulse (D5)
  loading: [{ freq: 587.33, endFreq: 659.25, start: 0, dur: 0.1, type: 'sine', gain: 0.12 }],
  // Crisp short mechanical tap click
  tap: [{ freq: 1350, endFreq: 420, start: 0, dur: 0.022, type: 'triangle', gain: 0.18 }],
}

export function playNotifySound(sound: NotifySoundName, volumeOverride?: number): void {
  if (!VALID_SOUNDS.has(sound)) return
  const vol = Math.max(0, Math.min(1, volumeOverride ?? soundVolumeGet()))
  if (vol <= 0.001) return
  const ctx = getAudioContext()
  if (!ctx) return

  const steps = SOUND_PATTERNS[sound]
  const now = ctx.currentTime + 0.005

  for (const step of steps) {
    try {
      const osc = ctx.createOscillator()
      const gain = ctx.createGain()
      osc.type = step.type
      osc.frequency.setValueAtTime(step.freq, now + step.start)
      if (step.endFreq) {
        osc.frequency.exponentialRampToValueAtTime(
          Math.max(20, step.endFreq),
          now + step.start + step.dur,
        )
      }
      const peak = Math.max(0.0001, step.gain * vol)
      gain.gain.setValueAtTime(0.0001, now + step.start)
      gain.gain.linearRampToValueAtTime(peak, now + step.start + Math.min(0.012, step.dur * 0.3))
      gain.gain.exponentialRampToValueAtTime(0.0001, now + step.start + step.dur)
      osc.connect(gain)
      gain.connect(ctx.destination)
      osc.start(now + step.start)
      osc.stop(now + step.start + step.dur + 0.015)
    } catch {
      /* ignore audio scheduling errors */
    }
  }
}

let bridgeInitialized = false

export function initAudioBridge(): void {
  if (bridgeInitialized || typeof window === 'undefined') return
  bridgeInitialized = true
  window.addEventListener('kore:notify-sound', (ev: Event) => {
    const detail = (ev as CustomEvent<{ sound?: NotifySoundName; volume?: number }>).detail
    if (detail?.sound && VALID_SOUNDS.has(detail.sound)) {
      playNotifySound(detail.sound, detail.volume)
    }
  })
}

// --- REX-49: Push-to-Talk PCM 16 kHz Mono Microphone Bridge -------------------------------

export interface MicBridgeOptions {
  subId?: number
  getSubId?: () => number
  onLevel?: (rms: number) => void
  onError?: (err: Error) => void
  onStateChange?: (recording: boolean) => void
}

export interface MicBridgeHandle {
  start(): Promise<boolean>
  stop(): void
  dispose(): void
  isRecording(): boolean
}

function downsampleTo16kInt16(input: Float32Array, inputSampleRate: number): Int16Array {
  const targetRate = 16000
  if (inputSampleRate <= targetRate) {
    const out = new Int16Array(input.length)
    for (let i = 0; i < input.length; i++) {
      const s = Math.max(-1, Math.min(1, input[i]))
      out[i] = s < 0 ? s * 0x8000 : s * 0x7fff
    }
    return out
  }
  const ratio = inputSampleRate / targetRate
  const newLen = Math.max(1, Math.floor(input.length / ratio))
  const out = new Int16Array(newLen)
  let offsetResult = 0
  let offsetBuffer = 0
  while (offsetResult < newLen) {
    const nextOffset = Math.min(input.length, Math.round((offsetResult + 1) * ratio))
    let accum = 0
    let count = 0
    for (let i = offsetBuffer; i < nextOffset; i++) {
      accum += input[i]
      count++
    }
    const sample = count > 0 ? Math.max(-1, Math.min(1, accum / count)) : 0
    out[offsetResult] = sample < 0 ? sample * 0x8000 : sample * 0x7fff
    offsetResult++
    offsetBuffer = nextOffset
  }
  return out
}

function formatMicError(err: unknown): Error {
  if (typeof window !== 'undefined' && window.isSecureContext === false) {
    return new Error('麦克风需要 HTTPS 或 localhost 安全上下文')
  }
  const name = err instanceof Error ? err.name : ''
  if (name === 'NotAllowedError' || name === 'PermissionDeniedError') {
    return new Error('麦克风权限被拒绝，请在浏览器或系统设置中允许访问麦克风')
  }
  if (name === 'NotFoundError' || name === 'DevicesNotFoundError') {
    return new Error('未检测到可用麦克风设备')
  }
  if (name === 'NotReadableError' || name === 'TrackStartError') {
    return new Error('麦克风正被其他应用占用或无法打开')
  }
  if (name === 'OverconstrainedError') {
    return new Error('麦克风音频参数不受当前设备支持')
  }
  return err instanceof Error ? err : new Error(String(err))
}

async function notifyServerAudio(enabled: boolean): Promise<{ ok: boolean; error?: string }> {
  try {
    const headers: Record<string, string> = { 'Content-Type': 'application/json' }
    if (TOKEN) headers.Authorization = 'Bearer ' + TOKEN
    const res = await fetch(withBase('/api/kore/audio'), {
      method: 'POST',
      headers,
      body: JSON.stringify({ enabled, codec: 'pcm16k_mono' }),
    })
    if (!res.ok) {
      const data = await res.json().catch(() => ({}))
      return { ok: false, error: data.error || `服务端拒绝音频流 (HTTP ${res.status})` }
    }
    return { ok: true }
  } catch (err) {
    return { ok: false, error: err instanceof Error ? err.message : '音频信令请求失败' }
  }
}

function stopMediaStream(s: MediaStream | null): void {
  if (!s) return
  for (const track of s.getTracks()) {
    try {
      track.stop()
    } catch {
      /* ignore */
    }
  }
}

export function createMicBridge(opts: MicBridgeOptions = {}): MicBridgeHandle {
  let recording = false
  let starting = false
  let disposed = false
  let generation = 0
  let stream: MediaStream | null = null
  let ctx: AudioContext | null = null
  let source: MediaStreamAudioSourceNode | null = null
  let processor: ScriptProcessorNode | null = null
  let seq = 1
  let consecutiveDrops = 0

  const resolveSubId = () => {
    const dynamic = opts.getSubId?.()
    if (typeof dynamic === 'number' && Number.isFinite(dynamic)) return dynamic
    return opts.subId ?? 0
  }

  const cleanupAudioGraph = () => {
    if (processor) {
      try {
        processor.disconnect()
      } catch {
        /* ignore */
      }
      processor.onaudioprocess = null
      processor = null
    }
    if (source) {
      try {
        source.disconnect()
      } catch {
        /* ignore */
      }
      source = null
    }
    if (stream) {
      stopMediaStream(stream)
      stream = null
    }
    if (ctx) {
      const c = ctx
      ctx = null
      void c.close().catch(() => {})
    }
  }

  const stop = () => {
    const was = recording
    generation += 1
    starting = false
    recording = false
    consecutiveDrops = 0
    cleanupAudioGraph()
    opts.onLevel?.(0)
    if (was) {
      opts.onStateChange?.(false)
      void notifyServerAudio(false)
    }
  }

  const dispose = () => {
    disposed = true
    stop()
  }

  return {
    isRecording: () => recording,
    stop,
    dispose,
    async start(): Promise<boolean> {
      if (disposed) return false
      if (recording) return true
      if (starting) return false

      if (typeof window !== 'undefined' && window.isSecureContext === false) {
        opts.onError?.(new Error('麦克风需要 HTTPS 或 localhost 安全上下文'))
        return false
      }
      if (typeof navigator === 'undefined' || !navigator.mediaDevices?.getUserMedia) {
        opts.onError?.(new Error('当前浏览器不支持麦克风采集'))
        return false
      }
      const Ctor =
        window.AudioContext ||
        (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext
      if (!Ctor) {
        opts.onError?.(new Error('当前浏览器不支持 Web Audio API'))
        return false
      }

      const myGen = ++generation
      starting = true
      consecutiveDrops = 0

      // iOS Safari fix: create & resume() AudioContext synchronously inside the user gesture
      // BEFORE awaiting getUserMedia, otherwise Safari leaves AudioContext permanently suspended.
      let localCtx: AudioContext | null = null
      let resumePromise: Promise<void> = Promise.resolve()
      try {
        localCtx = new Ctor()
        ctx = localCtx
        if (localCtx.state === 'suspended') {
          resumePromise = localCtx.resume().catch(() => {})
        }
      } catch (err) {
        starting = false
        opts.onError?.(formatMicError(err))
        return false
      }

      let localStream: MediaStream | null = null
      try {
        localStream = await navigator.mediaDevices.getUserMedia({
          audio: {
            channelCount: 1,
            echoCancellation: true,
            noiseSuppression: true,
            autoGainControl: true,
          },
        })

        // Guard against double-tap cancellation, release during permission prompt, or component unmount
        if (disposed || !starting || myGen !== generation) {
          stopMediaStream(localStream)
          if (localCtx && localCtx.state !== 'closed') {
            void localCtx.close().catch(() => {})
          }
          return false
        }

        await resumePromise
        if (localCtx.state === 'suspended') {
          await localCtx.resume().catch(() => {})
        }
        if (disposed || !starting || myGen !== generation) {
          stopMediaStream(localStream)
          if (localCtx.state !== 'closed') {
            void localCtx.close().catch(() => {})
          }
          return false
        }

        const serverRes = await notifyServerAudio(true)
        if (disposed || !starting || myGen !== generation) {
          stopMediaStream(localStream)
          if (localCtx.state !== 'closed') {
            void localCtx.close().catch(() => {})
          }
          if (serverRes.ok) void notifyServerAudio(false)
          return false
        }
        if (!serverRes.ok) {
          stopMediaStream(localStream)
          cleanupAudioGraph()
          starting = false
          opts.onError?.(new Error(serverRes.error || '远端未启用音频输入'))
          return false
        }

        stream = localStream
        source = localCtx.createMediaStreamSource(localStream)
        // ScriptProcessorNode has universal mobile Safari/Chrome support with zero worker URL bundling
        processor = localCtx.createScriptProcessor(2048, 1, 1)
        const sampleRate = localCtx.sampleRate || 48000
        starting = false
        recording = true
        opts.onStateChange?.(true)

        processor.onaudioprocess = (ev) => {
          if (!recording || disposed) return
          const ch = ev.inputBuffer.getChannelData(0)
          let sumSq = 0
          for (let i = 0; i < ch.length; i++) sumSq += ch[i] * ch[i]
          const rms = Math.min(1, Math.sqrt(sumSq / Math.max(1, ch.length)) * 4)
          opts.onLevel?.(rms)

          const pcm16 = downsampleTo16kInt16(ch, sampleRate)
          const payload = packAudioPcm(AUDIO_CODEC_PCM16K_MONO, AUDIO_DIR_MIC_UP, pcm16)
          const sent = kws.sendBinary(FTYPE_AUDIO_PCM, resolveSubId(), seq++, payload)
          if (sent) {
            consecutiveDrops = 0
          } else {
            consecutiveDrops += 1
            if (consecutiveDrops >= 20) {
              stop()
              opts.onError?.(new Error('实时连接已断开，麦克风音频流已停止'))
            }
          }
        }

        source.connect(processor)
        processor.connect(localCtx.destination)
        return true
      } catch (err) {
        stopMediaStream(localStream)
        const wasCancelled = disposed || !starting || myGen !== generation
        stop()
        if (!wasCancelled) {
          opts.onError?.(formatMicError(err))
        }
        return false
      }
    },
  }
}
