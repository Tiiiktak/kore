import { useCallback, useEffect, useRef, useState } from 'react'
import { Copy, Download, Eye, Loader2, Pause, Play, RefreshCw, ShieldAlert } from 'lucide-react'
import { BrandMark } from '@/components/icons/BrandMark'
import { copyText, formatExpiry, stripAnsi } from '@/views/viewUtils'

interface PublicShare {
  id: string
  node_ip: string
  name: string
  label?: string
  expires_at: number
}

export function ShareView() {
  const token = window.location.pathname.replace(/^\/s\//, '').split('/')[0] || ''
  const [share, setShare] = useState<PublicShare | null>(null)
  const [output, setOutput] = useState('')
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)
  const [live, setLive] = useState(true)
  const [refreshing, setRefreshing] = useState(false)
  const scrollRef = useRef<HTMLPreElement | null>(null)

  const fetchContent = useCallback(
    async (initial = false) => {
      if (!token) {
        setError('无效的分享链接')
        setLoading(false)
        return
      }
      if (!initial) setRefreshing(true)
      try {
        if (initial) {
          const infoRes = await fetch(`/api/v2/share/${encodeURIComponent(token)}`)
          const info = (await infoRes.json()) as { ok?: boolean; share?: PublicShare; error?: string }
          if (!infoRes.ok || !info.ok || !info.share) {
            throw new Error(info.error || '分享链接不存在或已过期')
          }
          setShare(info.share)
        }
        const readRes = await fetch(`/api/v2/share/${encodeURIComponent(token)}/read`)
        const read = (await readRes.json()) as {
          ok?: boolean
          text?: string
          output?: string
          error?: string
        }
        if (!readRes.ok || !read.ok) {
          throw new Error(read.error || '读取终端内容失败')
        }
        setOutput(stripAnsi(read.text ?? read.output ?? ''))
        setError(null)
      } catch (e) {
        setError(e instanceof Error ? e.message : '分享链接不可用')
      } finally {
        setLoading(false)
        setRefreshing(false)
      }
    },
    [token],
  )

  useEffect(() => {
    void fetchContent(true)
  }, [fetchContent])

  useEffect(() => {
    if (!live || error) return
    const id = window.setInterval(() => {
      void fetchContent(false)
    }, 3000)
    return () => window.clearInterval(id)
  }, [live, error, fetchContent])

  useEffect(() => {
    if (live && scrollRef.current) {
      scrollRef.current.scrollTop = scrollRef.current.scrollHeight
    }
  }, [output, live])

  if (loading) {
    return (
      <div className="min-h-dvh w-full bg-[var(--bg-canvas)] text-[var(--text)] flex flex-col items-center justify-center gap-3">
        <BrandMark animate="loop" className="w-8 h-8 text-[var(--brand)]" />
        <div className="text-xs text-[var(--text-muted)] flex items-center gap-1.5">
          <Loader2 className="w-3.5 h-3.5 animate-spin" /> 正在加载只读终端…
        </div>
      </div>
    )
  }

  if (error || !share) {
    return (
      <div className="min-h-dvh w-full bg-[var(--bg-canvas)] text-[var(--text)] flex items-center justify-center p-4">
        <div className="max-w-sm w-full rounded-2xl border border-[var(--border)] bg-[var(--bg-elevated)] p-6 text-center space-y-3">
          <ShieldAlert className="w-8 h-8 text-[var(--bad)] mx-auto" />
          <div className="text-sm font-semibold">无法访问分享链接</div>
          <div className="text-xs text-[var(--text-muted)]">{error || '该链接已失效或被撤销'}</div>
        </div>
      </div>
    )
  }

  return (
    <div className="h-dvh w-full flex flex-col bg-[var(--bg-canvas)] text-[var(--text)]">
      <header className="h-12 px-4 border-b border-[var(--border)] bg-[var(--bg-elevated)] flex items-center gap-3 shrink-0">
        <BrandMark className="w-5 h-5 text-[var(--brand)] shrink-0" />
        <div className="min-w-0 flex-1">
          <div className="text-xs font-semibold truncate flex items-center gap-2">
            <span>{share.label || share.name}</span>
            <span className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded-full text-[10px] bg-[var(--brand)]/15 text-[var(--brand)]">
              <Eye className="w-3 h-3" /> 只读分享
            </span>
          </div>
          <div className="text-[11px] text-[var(--text-muted)] font-mono truncate">
            {share.node_ip} · {formatExpiry(share.expires_at)}
          </div>
        </div>
        <div className="flex items-center gap-1.5 shrink-0">
          <button
            type="button"
            onClick={() => setLive((v) => !v)}
            className="h-7 px-2.5 rounded-lg border border-[var(--border)] hover:bg-[var(--bg-hover)] text-xs flex items-center gap-1 cursor-pointer"
          >
            {live ? <Pause className="w-3 h-3 text-[var(--ok)]" /> : <Play className="w-3 h-3" />}
            <span className="hidden sm:inline">{live ? '实时跟踪' : '已暂停'}</span>
          </button>
          <button
            type="button"
            onClick={() => void fetchContent(false)}
            className="h-7 w-7 rounded-lg border border-[var(--border)] hover:bg-[var(--bg-hover)] flex items-center justify-center cursor-pointer"
            title="立即刷新"
          >
            <RefreshCw className={`w-3.5 h-3.5 ${refreshing ? 'animate-spin' : ''}`} />
          </button>
          <button
            type="button"
            onClick={() => void copyText(output, '终端输出已复制')}
            className="h-7 px-2.5 rounded-lg border border-[var(--border)] hover:bg-[var(--bg-hover)] text-xs flex items-center gap-1 cursor-pointer"
          >
            <Copy className="w-3 h-3" />
            <span className="hidden sm:inline">复制</span>
          </button>
          <a
            href={`/api/v2/share/${encodeURIComponent(token)}/export`}
            download={`${share.name || 'session'}.md`}
            className="h-7 px-2.5 rounded-lg bg-[var(--brand)] text-white text-xs flex items-center gap-1"
          >
            <Download className="w-3 h-3" />
            <span className="hidden sm:inline">导出 MD</span>
          </a>
        </div>
      </header>

      <pre
        ref={scrollRef}
        className="flex-1 overflow-auto p-4 text-xs font-mono leading-5 whitespace-pre-wrap break-all select-text"
      >
        {output || '（终端暂无输出）'}
      </pre>
    </div>
  )
}
