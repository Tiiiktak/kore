import { toast } from 'sonner'

export function errMsg(e: unknown): string {
  if (e instanceof Error) return e.message
  if (typeof e === 'string') return e
  if (e && typeof e === 'object' && 'error' in e && typeof (e as { error?: unknown }).error === 'string') {
    return (e as { error: string }).error
  }
  return '请求失败'
}

export function formatBytes(bytes?: number): string {
  if (!bytes || !Number.isFinite(bytes) || bytes <= 0) return '0 B'
  const units = ['B', 'KB', 'MB', 'GB', 'TB']
  let val = bytes
  let idx = 0
  while (val >= 1024 && idx < units.length - 1) {
    val /= 1024
    idx += 1
  }
  return `${val >= 100 || idx === 0 ? Math.round(val) : val.toFixed(1)} ${units[idx]}`
}

export function formatGbFromKb(kb?: number): string {
  if (!kb || !Number.isFinite(kb) || kb <= 0) return '0'
  return (kb / (1024 * 1024)).toFixed(1)
}

export function formatRelTime(epochSec?: number): string {
  if (!epochSec) return '—'
  const diff = Math.max(0, Math.floor(Date.now() / 1000) - epochSec)
  if (diff < 60) return '刚刚'
  if (diff < 3600) return `${Math.floor(diff / 60)}m 前`
  if (diff < 86400) return `${Math.floor(diff / 3600)}h 前`
  return `${Math.floor(diff / 86400)}d 前`
}

export function formatExpiry(expiresAt?: number): string {
  if (!expiresAt) return '—'
  const left = expiresAt - Math.floor(Date.now() / 1000)
  if (left <= 0) return '已过期'
  if (left < 3600) return `${Math.ceil(left / 60)} 分钟后过期`
  if (left < 86400) return `${Math.ceil(left / 3600)} 小时后过期`
  return `${Math.ceil(left / 86400)} 天后过期`
}

export async function copyText(text: string, label = '已复制到剪贴板'): Promise<boolean> {
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text)
    } else {
      const ta = document.createElement('textarea')
      ta.value = text
      ta.style.position = 'fixed'
      ta.style.opacity = '0'
      document.body.appendChild(ta)
      ta.select()
      document.execCommand('copy')
      document.body.removeChild(ta)
    }
    toast.success(label)
    return true
  } catch {
    toast.error('复制失败，请手动复制')
    return false
  }
}

export function bytesToBase64(bytes: Uint8Array): string {
  let bin = ''
  const step = 0x8000
  for (let i = 0; i < bytes.length; i += step) {
    bin += String.fromCharCode(...bytes.subarray(i, i + step))
  }
  return btoa(bin)
}

export function base64ToBytes(b64: string): Uint8Array {
  const bin = atob(b64)
  const out = new Uint8Array(bin.length)
  for (let i = 0; i < bin.length; i += 1) {
    out[i] = bin.charCodeAt(i)
  }
  return out
}

export function strToBase64UrlNoPad(input: string): string {
  const bytes = new TextEncoder().encode(input)
  return bytesToBase64(bytes).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/g, '')
}

export function joinRemotePath(dir: string, name: string): string {
  const cleanDir = dir.replace(/\/+$/, '')
  const cleanName = name.replace(/^\/+/, '')
  if (!cleanDir) return `/${cleanName}`
  return `${cleanDir}/${cleanName}`
}

export function stripAnsi(input: string): string {
  // Strip CSI, OSC, and single-char ESC sequences cleanly for plain-text viewers.
  return input
    .replace(/\u001b\][^\u0007\u001b]*(?:\u0007|\u001b\\)/g, '')
    .replace(/\u001b\[[0-?]*[ -/]*[@-~]/g, '')
    .replace(/\u001b[@-Z\\-_]/g, '')
}

export interface BeforeInstallPromptEvent extends Event {
  prompt: () => Promise<void>
  userChoice: Promise<{ outcome: 'accepted' | 'dismissed'; platform: string }>
}
