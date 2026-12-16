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
  onLevel?: (rms: number) => void
  onError?: (err: Error) => void
}

export interface MicBridgeHandle {
  start(): Promise<boolean>
  stop(): void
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

function notifyServerAudio(enabled: boolean): void {
  try {
    const headers: Record<string, string> = { 'Content-Type': 'application/json' }
    if (TOKEN) headers.Authorization = 'Bearer ' + TOKEN
    void fetch(withBase('/api/kore/audio'), {
      method: 'POST',
      headers,
      body: JSON.stringify({ enabled, codec: 'pcm16k_mono' }),
    }).catch(() => {})
  } catch {
    /* ignore */
  }
}

export function createMicBridge(opts: MicBridgeOptions = {}): MicBridgeHandle {
  let recording = false
  let stream: MediaStream | null = null
  let ctx: AudioContext | null = null
  let source: MediaStreamAudioSourceNode | null = null
  let processor: ScriptProcessorNode | null = null
  let seq = 1
  const subId = opts.subId ?? 0

  const stop = () => {
    const was = recording
    recording = false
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
      for (const track of stream.getTracks()) {
        try {
          track.stop()
        } catch {
          /* ignore */
        }
      }
      stream = null
    }
    if (ctx) {
      void ctx.close().catch(() => {})
      ctx = null
    }
    opts.onLevel?.(0)
    if (was) notifyServerAudio(false)
  }

  return {
    isRecording: () => recording,
    stop,
    async start(): Promise<boolean> {
      if (recording) return true
      if (typeof navigator === 'undefined' || !navigator.mediaDevices?.getUserMedia) {
        opts.onError?.(new Error('当前浏览器不支持麦克风采集'))
        return false
      }
      try {
        stream = await navigator.mediaDevices.getUserMedia({
          audio: {
            channelCount: 1,
            echoCancellation: true,
            noiseSuppression: true,
            autoGainControl: true,
          },
        })
        const Ctor =
          window.AudioContext ||
          (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext
        ctx = new Ctor()
        source = ctx.createMediaStreamSource(stream)
        // ScriptProcessorNode has universal mobile Safari/Chrome support with zero worker URL bundling
        processor = ctx.createScriptProcessor(2048, 1, 1)
        const sampleRate = ctx.sampleRate || 48000
        recording = true
        notifyServerAudio(true)

        processor.onaudioprocess = (ev) => {
          if (!recording) return
          const ch = ev.inputBuffer.getChannelData(0)
          let sumSq = 0
          for (let i = 0; i < ch.length; i++) sumSq += ch[i] * ch[i]
          const rms = Math.min(1, Math.sqrt(sumSq / Math.max(1, ch.length)) * 4)
          opts.onLevel?.(rms)

          const pcm16 = downsampleTo16kInt16(ch, sampleRate)
          const payload = packAudioPcm(AUDIO_CODEC_PCM16K_MONO, AUDIO_DIR_MIC_UP, pcm16)
          kws.sendBinary(FTYPE_AUDIO_PCM, subId, seq++, payload)
        }

        source.connect(processor)
        processor.connect(ctx.destination)
        return true
      } catch (err) {
        stop()
        opts.onError?.(err instanceof Error ? err : new Error(String(err)))
        return false
      }
    },
  }
}
