import { useEffect, useRef, useState } from 'react'
import { Terminal } from '@xterm/xterm'
import '@xterm/xterm/css/xterm.css'
import { Bot, Check, Copy, Loader2, SendHorizontal } from 'lucide-react'
import { BrandMark } from '@/components/BrandMark'
import { isSignalState, StatusDot } from '@/components/StatusDot'
import { CopyLine } from '@/components/CopyLine'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import type { ShareMode } from '@/lib/api'
import { copyText } from '@/lib/clipboard'
import { STATE_LABEL } from '@/lib/kore'
import { BASE } from '@/lib/base'
import { cn } from '@/lib/utils'

interface ShareInfo {
  ok: boolean
  schema_version?: number
  session: string
  node: string
  scope: 'read' | 'chat'
  mode?: ShareMode
  label: string
  expires_at: number
  can_chat: boolean
  provider?: string
  runtime?: string
  status?: string
  endpoints?: Record<string, string>
  agent_guide?: string
  error?: string
}

const POLL_MS = 1800

// Native-PTY terminal share page (/s/<token>).
// Never holds a board token: every request goes exclusively through /api/v2/share/<token>.
export function SharePage({ token }: { token: string }) {
  const base = `${BASE}/api/v2/share/${token}`
  const [info, setInfo] = useState<ShareInfo | null>(null)
  const [dead, setDead] = useState('')
  const [termState, setTermState] = useState('')
  const [msg, setMsg] = useState('')
  const [pending, setPending] = useState('')
  const [copiedMd, setCopiedMd] = useState(false)

  const hostRef = useRef<HTMLDivElement>(null)
  const termRef = useRef<Terminal | null>(null)

  useEffect(() => {
    fetch(base, { cache: 'no-store' })
      .then((r) => r.json())
      .then((d: ShareInfo) => {
        if (!d.ok) {
          setDead(d.error || '链接无效或已过期')
          return
        }
        setInfo(d)
      })
      .catch(() => setDead('无法连接到 Kore 看板'))
  }, [base])

  // Read-only xterm.js terminal viewport with live polling
  useEffect(() => {
    if (!info || !hostRef.current) return
    const bg =
      getComputedStyle(document.documentElement).getPropertyValue('--term-bg').trim() || '#0a0a0c'
    const term = new Terminal({
      disableStdin: true,
      cursorBlink: false,
      fontSize: 12.5,
      fontFamily: 'Monaco, Menlo, "Cascadia Mono", Consolas, "DejaVu Sans Mono", monospace',
      scrollback: 5000,
      theme: { background: bg },
    })
    term.open(hostRef.current)
    termRef.current = term
    let alive = true
    let last = ''
    const tick = async () => {
      try {
        const r = await fetch(`${base}/read?lines=400`, { cache: 'no-store' })
        const d = await r.json()
        if (!alive) return
        if (r.status === 404) {
          setDead(d.error || '链接已失效')
          return
        }
        if (!d.ok) return
        setTermState(d.state || '')
        if (d.cols && d.rows && (term.cols !== d.cols || term.rows !== d.rows)) {
          term.resize(d.cols, d.rows)
        }
        const out = String(d.output || '')
        if (out !== last) {
          last = out
          term.reset()
          term.write(out.replace(/\r?\n/g, '\r\n'))
        }
      } catch {
        /* transient */
      }
    }
    void tick()
    const iv = setInterval(() => void tick(), POLL_MS)
    return () => {
      alive = false
      clearInterval(iv)
      term.dispose()
      termRef.current = null
    }
  }, [info, base])

  const copyMarkdown = async () => {
    try {
      const r = await fetch(`${base}/export?format=md`, { cache: 'no-store' })
      if (!r.ok) return
      const text = await r.text()
      const ok = await copyText(text)
      if (ok) {
        setCopiedMd(true)
        setTimeout(() => setCopiedMd(false), 1800)
      }
    } catch {
      /* ignore */
    }
  }

  const send = async () => {
    const text = msg.trim()
    if (!text || pending) return
    setPending('发送中…')
    try {
      const r = await fetch(`${base}/send`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ message: text, wait: false }),
      })
      const d = await r.json()
      if (!r.ok || !d.ok) throw new Error(d.refused || d.error || 'HTTP ' + r.status)
      setMsg('')
      if (d.job_id) {
        setPending('处理中…')
        for (let i = 0; i < 400; i++) {
          await new Promise((res) => setTimeout(res, 1500))
          const j = await (
            await fetch(`${base}/job?id=${encodeURIComponent(d.job_id)}`, { cache: 'no-store' })
          ).json()
          if (j.done) {
            setPending(j.agent_state === 'waiting' ? '正在等待 Owner 确认' : '')
            return
          }
        }
      }
      setPending('')
    } catch (e) {
      setPending('')
      alert('发送失败：' + (e as Error).message)
    }
  }

  if (dead) {
    return (
      <div className="bg-background text-muted-foreground flex h-dvh flex-col items-center justify-center gap-3 p-6 text-sm">
        <BrandMark className="size-8 text-[var(--brand)]" />
        <p>{dead}</p>
      </div>
    )
  }
  if (!info) {
    return (
      <div className="bg-background flex h-dvh items-center justify-center text-muted-foreground">
        <Loader2 className="size-5 animate-spin" />
      </div>
    )
  }

  const liveState = termState || info.status || ''
  const providerLabel = (info.provider || '').toUpperCase()
  const shareUrl = `${location.origin}${BASE}/s/${token}`
  const apiUrl = `${location.origin}${base}`

  return (
    <div
      className="bg-background text-foreground flex h-dvh flex-col overflow-hidden"
      data-kore-share-session={info.session}
      data-kore-share-mode={info.mode || 'terminal'}
      data-kore-share-scope={info.scope}
    >
      <header className="border-border/60 bg-background/90 flex shrink-0 flex-wrap items-center gap-2 border-b px-3.5 py-2 backdrop-blur-md">
        <BrandMark className="size-[18px] shrink-0 text-[var(--brand)]" />
        <span className="truncate text-[13.5px] font-semibold">{info.session}</span>
        <span className="text-muted-foreground hidden rounded-full bg-foreground/[0.05] px-2 py-0.5 text-[11px] sm:inline-flex">
          {info.node}
        </span>
        {providerLabel && providerLabel !== 'SHELL' && (
          <span className="rounded-full bg-foreground/[0.06] px-2 py-0.5 font-mono text-[10.5px] text-muted-foreground">
            {providerLabel}
          </span>
        )}
        {liveState && (
          <span className="flex items-center gap-1 text-[11.5px] text-muted-foreground">
            {isSignalState(liveState) && <StatusDot state={liveState} />}
            {STATE_LABEL[liveState] || liveState}
          </span>
        )}

        <div className="ml-auto flex items-center gap-1.5">
          <button
            type="button"
            onClick={() => void copyMarkdown()}
            className="inline-flex h-7 items-center gap-1.5 rounded-full border border-border/60 bg-foreground/[0.03] px-2.5 text-[11.5px] text-muted-foreground transition-colors hover:bg-foreground/[0.08] hover:text-foreground"
            title="复制终端内容为 Markdown"
          >
            {copiedMd ? (
              <Check className="size-3.5 text-[var(--ok)]" />
            ) : (
              <Copy className="size-3.5" />
            )}
            <span className="hidden sm:inline">{copiedMd ? '已复制 MD' : '复制 MD'}</span>
          </button>

          <Popover>
            <PopoverTrigger asChild>
              <button
                type="button"
                className="inline-flex h-7 items-center gap-1.5 rounded-full border border-border/60 bg-foreground/[0.03] px-2.5 text-[11.5px] text-muted-foreground transition-colors hover:bg-foreground/[0.08] hover:text-foreground"
                title="查看 Agent 可直接调用的接口"
              >
                <Bot className="size-3.5" />
                <span className="hidden sm:inline">Agent 接口</span>
              </button>
            </PopoverTrigger>
            <PopoverContent align="end" className="w-[420px] max-w-[calc(100vw-24px)]">
              <div className="flex min-w-0 flex-col gap-2.5">
                <div className="text-xs font-medium">Agent 友好接口</div>
                <p className="text-[11px] leading-relaxed text-muted-foreground">
                  将分享链接直接发给任意 AI Agent，用 curl 或 HTTP 客户端请求即返回终端输出或 JSON。
                </p>
                <CopyLine label="一键读 Markdown（/s/<token> 自动协商）" text={`curl -s '${shareUrl}'`} />
                <CopyLine label="能力发现 Schema（JSON）" text={`curl -s '${apiUrl}'`} />
                <CopyLine
                  label="纯文本终端画面"
                  text={`curl -s '${apiUrl}/read?ansi=0&format=txt'`}
                />
                {info.can_chat && (
                  <CopyLine
                    label="发送输入到终端"
                    text={`curl -s -X POST '${apiUrl}/send' -H 'Content-Type: application/json' -d '{"message":"请总结当前进展"}'`}
                  />
                )}
              </div>
            </PopoverContent>
          </Popover>

          <span className="text-muted-foreground hidden text-[11px] md:inline">
            {info.can_chat ? '可交互' : '只读'} · 至{' '}
            {new Date(info.expires_at * 1000).toLocaleString()}
          </span>
        </div>
      </header>

      <main className="min-h-0 flex-1 overflow-hidden">
        <div className="h-full overflow-auto bg-[var(--term-bg)] p-2.5">
          <div ref={hostRef} />
        </div>
      </main>

      {info.can_chat && (
        <footer className="border-border/60 bg-background shrink-0 border-t px-3.5 py-2.5">
          <div className="mx-auto flex w-full max-w-[820px] flex-col gap-1.5">
            <div className="flex items-end gap-2">
              <textarea
                rows={1}
                value={msg}
                onChange={(e) => setMsg(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
                    e.preventDefault()
                    void send()
                  }
                }}
                disabled={!!pending}
                placeholder="向此终端发送指令（Enter 发送 · Shift+Enter 换行）"
                className={cn(
                  'bg-secondary/80 max-h-[180px] min-h-[38px] min-w-0 flex-1 resize-y rounded-xl border border-border/60 px-3.5 py-2 text-sm outline-none focus:ring-1 focus:ring-[var(--ring)]',
                )}
              />
              <button
                type="button"
                onClick={() => void send()}
                disabled={!!pending || !msg.trim()}
                aria-label="发送"
                className="flex size-9 shrink-0 items-center justify-center rounded-xl bg-[var(--brand)] text-white transition-opacity disabled:opacity-40"
              >
                {pending ? (
                  <Loader2 className="size-4 animate-spin" />
                ) : (
                  <SendHorizontal className="size-4" />
                )}
              </button>
            </div>
            {pending && <div className="text-muted-foreground text-xs">{pending}</div>}
          </div>
        </footer>
      )}
    </div>
  )
}
