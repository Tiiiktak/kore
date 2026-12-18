import { useCallback, useEffect, useRef, useState } from 'react'
import { Copy, Download, Eye, Loader2, Pause, Play, RefreshCw, ShieldAlert } from 'lucide-react'
import { BrandMark } from '@/components/icons/BrandMark'
import { cn } from '@/core/utils'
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
          const info = (await infoRes.json()) as {
            ok?: boolean
            share?: PublicShare
            error?: string
          }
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
      <div className="flex min-h-dvh w-full flex-col items-center justify-center gap-3 bg-[var(--app-canvas)] text-foreground">
        <BrandMark animate="loop" className="size-8 text-[var(--claude)]" />
        <div className="flex items-center gap-1.5 text-xs text-muted-foreground">
          <Loader2 className="size-3.5 animate-spin" />
          <span>正在加载只读终端…</span>
        </div>
      </div>
    )
  }

  if (error || !share) {
    return (
      <div className="flex min-h-dvh w-full items-center justify-center bg-[var(--app-canvas)] p-4 text-foreground">
        <div className="w-full max-w-sm space-y-3 rounded-[20px] border border-border bg-popover p-6 text-center text-popover-foreground shadow-2xl">
          <ShieldAlert className="mx-auto size-8 text-[var(--bad)]" />
          <div className="text-sm font-semibold text-foreground">无法访问分享链接</div>
          <div className="text-xs text-muted-foreground">{error || '该链接已失效或被撤销'}</div>
        </div>
      </div>
    )
  }

  return (
    <div className="flex h-dvh w-full flex-col bg-[var(--app-canvas)] text-foreground">
      <header className="flex h-12 shrink-0 items-center gap-3 border-b border-border/70 bg-card/85 px-4">
        <BrandMark className="size-5 shrink-0 text-[var(--claude)]" />
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-2 truncate text-xs font-semibold text-foreground">
            <span className="truncate">{share.label || share.name}</span>
            <span className="inline-flex shrink-0 items-center gap-1 rounded-full bg-[var(--info-bg)] px-2 py-0.5 text-[10px] font-medium text-[var(--info)]">
              <Eye className="size-3" />
              <span>只读分享</span>
            </span>
          </div>
          <div className="truncate font-mono text-[11px] text-muted-foreground">
            {share.node_ip} · {formatExpiry(share.expires_at)}
          </div>
        </div>
        <div className="flex shrink-0 items-center gap-1.5">
          <button
            type="button"
            onClick={() => setLive((v) => !v)}
            className="inline-flex h-7 items-center gap-1 rounded-lg border border-border bg-card px-2.5 text-xs text-foreground transition-colors hover:bg-accent cursor-pointer"
          >
            {live ? <Pause className="size-3 text-[var(--ok)]" /> : <Play className="size-3" />}
            <span className="hidden sm:inline">{live ? '实时跟踪' : '已暂停'}</span>
          </button>
          <button
            type="button"
            onClick={() => void fetchContent(false)}
            className="flex size-7 items-center justify-center rounded-lg border border-border bg-card text-muted-foreground transition-colors hover:bg-accent hover:text-foreground cursor-pointer"
            title="立即刷新"
          >
            <RefreshCw className={cn('size-3.5', refreshing && 'animate-spin')} />
          </button>
          <button
            type="button"
            onClick={() => void copyText(output, '终端输出已复制')}
            className="inline-flex h-7 items-center gap-1 rounded-lg border border-border bg-card px-2.5 text-xs text-foreground transition-colors hover:bg-accent cursor-pointer"
          >
            <Copy className="size-3" />
            <span className="hidden sm:inline">复制</span>
          </button>
          <a
            href={`/api/v2/share/${encodeURIComponent(token)}/export`}
            download={`${share.name || 'session'}.md`}
            className="inline-flex h-7 items-center gap-1 rounded-lg bg-primary px-2.5 text-xs font-medium text-primary-foreground transition-opacity hover:opacity-90"
          >
            <Download className="size-3" />
            <span className="hidden sm:inline">导出 MD</span>
          </a>
        </div>
      </header>

      <pre
        ref={scrollRef}
        className="scrollbar-sleek flex-1 select-text overflow-auto bg-card p-4 font-mono text-xs leading-5 break-all whitespace-pre-wrap text-foreground"
      >
        {output || '（终端暂无输出）'}
      </pre>
    </div>
  )
}
