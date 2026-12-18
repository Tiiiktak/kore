import { useEffect, useState } from 'react'
import { Bot, MessageSquare, Share2, Terminal } from 'lucide-react'
import { toast } from 'sonner'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { Hint } from '@/components/Hint'
import { CopyLine } from '@/components/CopyLine'
import { Segmented } from '@/components/Segmented'
import {
  kShareCreate,
  kShareRevoke,
  kSharesList,
  type Share,
  type ShareMode,
  type ShareScope,
  type ShareView,
} from '@/lib/api'
import { cn } from '@/lib/utils'
import { BASE } from '@/lib/base'

const TTLS: Array<{ s: number; label: string }> = [
  { s: 3600, label: '1 小时' },
  { s: 86400, label: '24 小时' },
  { s: 7 * 86400, label: '7 天' },
]

const MODE_LABELS: Record<ShareMode, string> = {
  both: '对话+终端',
  chat: '仅对话',
  terminal: '仅终端',
}

function left(expiresAt: number): string {
  const s = Math.max(0, expiresAt - Date.now() / 1000)
  if (s < 3600) return `${Math.ceil(s / 60)} 分钟`
  if (s < 86400) return `${Math.round(s / 3600)} 小时`
  return `${Math.round(s / 86400)} 天`
}

// Session header control: create a share link for THIS session (chat, terminal, or both;
// read-only or interactive chat), inspect live links, and revoke them.
// Share URLs are Agent-friendly: browsers get the interactive UI, while CLI / Agent HTTP
// clients receive clean Markdown or JSON directly.
export function ShareMenu({
  nodeIp,
  name,
  currentView = 'chat',
}: {
  nodeIp: string
  name: string
  currentView?: ShareView
}) {
  const [open, setOpen] = useState(false)
  const [mode, setMode] = useState<ShareMode>('both')
  const [scope, setScope] = useState<ShareScope>('read')
  const [ttl, setTtl] = useState(86400)
  const [label, setLabel] = useState('')
  const [busy, setBusy] = useState(false)
  const [made, setMade] = useState<Share | null>(null)
  const [list, setList] = useState<Share[]>([])

  const reload = () =>
    kSharesList(nodeIp, name)
      .then((d) => setList(d.shares || []))
      .catch(() => {})

  useEffect(() => {
    if (!open) return
    setMade(null)
    setMode('both')
    setScope('read')
    setTtl(86400)
    setLabel('')
    reload()
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open])

  const create = async () => {
    setBusy(true)
    try {
      const defaultView: ShareView =
        mode === 'chat' ? 'chat' : mode === 'terminal' ? 'terminal' : currentView
      setMade(
        await kShareCreate({
          node_ip: nodeIp,
          name,
          scope,
          mode,
          default_view: defaultView,
          ttl_s: ttl,
          label,
        }),
      )
      reload()
    } catch (e) {
      toast.error('生成失败', { description: (e as Error).message })
    } finally {
      setBusy(false)
    }
  }

  const revoke = async (id: string) => {
    try {
      await kShareRevoke(id)
      if (made?.id === id) setMade(null)
      reload()
      toast('已撤销分享链接')
    } catch (e) {
      toast.error('撤销失败', { description: (e as Error).message })
    }
  }

  const link = made?.token ? `${location.origin}${BASE}/s/${made.token}` : ''
  const api = made?.token ? `${location.origin}${BASE}/api/v2/share/${made.token}` : ''
  const madeMode: ShareMode = made?.mode || 'both'

  return (
    <Popover open={open} onOpenChange={setOpen}>
      <Hint label="分享会话" side="bottom">
        <PopoverTrigger asChild>
          <button
            type="button"
            aria-label="分享这个会话"
            className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground aria-expanded:bg-foreground/[0.08] flex size-7 items-center justify-center rounded-full transition-colors"
          >
            <Share2 className="size-3.5" />
          </button>
        </PopoverTrigger>
      </Hint>
      <PopoverContent align="end" className="w-[420px] max-w-[calc(100vw-24px)]">
        <div className="flex min-w-0 flex-col gap-3">
          <div className="flex items-center justify-between gap-2">
            <div className="text-sm font-medium">分享这个会话</div>
            <span className="inline-flex items-center gap-1 rounded-full bg-foreground/[0.06] px-2 py-0.5 text-[10.5px] text-muted-foreground">
              <Bot className="size-3" />
              Agent 友好
            </span>
          </div>

          {made ? (
            <div className="flex min-w-0 flex-col gap-2.5">
              <CopyLine label="分享链接（浏览器看页面 · Agent 直接 curl 拿 Markdown）" text={link} />
              <CopyLine label="Agent 读取接口（自描述 JSON Schema / 端点清单）" text={`curl -s '${api}'`} />
              {made.scope === 'chat' && (
                <CopyLine
                  label="Agent 发消息（支持多行，等待回复）"
                  text={`curl -s -X POST '${api}/send' -H 'Content-Type: application/json' -d '{"message":"你好"}'`}
                />
              )}
              <p className="text-muted-foreground text-[11px] leading-relaxed">
                {MODE_LABELS[madeMode]} · {made.scope === 'chat' ? '可对话' : '只读'} ·{' '}
                {left(made.expires_at)}后失效。Token 仅展示这一次。
              </p>
              <Button
                variant="outline"
                size="sm"
                className="self-start"
                onClick={() => setMade(null)}
              >
                再生成一个
              </Button>
            </div>
          ) : (
            <div className="flex min-w-0 flex-col gap-2.5">
              <div className="flex items-center justify-between gap-3">
                <span className="text-xs text-muted-foreground">内容</span>
                <Segmented<ShareMode>
                  size="xs"
                  ariaLabel="分享内容"
                  value={mode}
                  onChange={setMode}
                  options={[
                    { value: 'both', label: '对话 + 终端' },
                    {
                      value: 'chat',
                      label: (
                        <span className="inline-flex items-center gap-1">
                          <MessageSquare className="size-3" />
                          仅对话
                        </span>
                      ),
                    },
                    {
                      value: 'terminal',
                      label: (
                        <span className="inline-flex items-center gap-1">
                          <Terminal className="size-3" />
                          仅终端
                        </span>
                      ),
                    },
                  ]}
                />
              </div>

              <div className="flex items-center justify-between gap-3">
                <span className="text-xs text-muted-foreground">权限</span>
                <Segmented<ShareScope>
                  size="xs"
                  ariaLabel="分享权限"
                  value={scope}
                  onChange={setScope}
                  options={[
                    { value: 'read', label: '只读' },
                    { value: 'chat', label: '可对话' },
                  ]}
                />
              </div>

              {scope === 'chat' && (
                <p className="bg-warn-bg text-warn rounded-lg px-2.5 py-1.5 text-[11px] leading-relaxed">
                  对方（人或 Agent）可以向此会话中的 Agent 发送指令。仅分享给信任的协作者。
                </p>
              )}

              <div className="flex items-center justify-between gap-3">
                <span className="text-xs text-muted-foreground">有效期</span>
                <Segmented<number>
                  size="xs"
                  ariaLabel="有效期"
                  value={ttl}
                  onChange={setTtl}
                  options={TTLS.map((t) => ({ value: t.s, label: t.label }))}
                />
              </div>

              <Input
                value={label}
                onChange={(e) => setLabel(e.target.value)}
                placeholder="备注：给谁 / 做什么（可空）"
                maxLength={120}
              />

              <Button size="sm" onClick={create} disabled={busy}>
                {busy ? '生成中…' : '生成分享链接'}
              </Button>
            </div>
          )}

          {list.length > 0 && (
            <div className="flex min-w-0 flex-col gap-1.5 border-t border-border/60 pt-2.5">
              <div className="text-muted-foreground text-[11px]">生效中的分享</div>
              {list.map((s) => {
                const sm: ShareMode = s.mode || 'both'
                return (
                  <div key={s.id} className="flex min-w-0 items-center gap-1.5 text-xs">
                    <span className="shrink-0 rounded-full bg-foreground/[0.06] px-1.5 py-0.5 text-[10px] text-muted-foreground">
                      {MODE_LABELS[sm]}
                    </span>
                    <span
                      className={cn(
                        'shrink-0 rounded-full px-1.5 py-0.5 text-[10px]',
                        s.scope === 'chat'
                          ? 'bg-warn-bg text-warn'
                          : 'bg-muted text-muted-foreground',
                      )}
                    >
                      {s.scope === 'chat' ? '可对话' : '只读'}
                    </span>
                    <span className="min-w-0 flex-1 truncate">
                      {s.label || <span className="text-muted-foreground">（无备注）</span>}
                    </span>
                    <span className="text-muted-foreground shrink-0 text-[11px]">
                      {left(s.expires_at)}
                    </span>
                    <button
                      type="button"
                      onClick={() => revoke(s.id)}
                      className="text-muted-foreground hover:text-bad shrink-0 rounded-md px-1.5 py-0.5 transition-colors hover:bg-[var(--bad-bg)]"
                    >
                      撤销
                    </button>
                  </div>
                )
              })}
            </div>
          )}
        </div>
      </PopoverContent>
    </Popover>
  )
}
