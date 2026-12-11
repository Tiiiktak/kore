import { useState, type ReactNode } from 'react'
import { Check, Copy, Link2, ShieldCheck, ShieldQuestion } from 'lucide-react'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { copyText } from '@/lib/clipboard'
import { cn } from '@/lib/utils'

const SOURCE_META: Record<string, { short: string; label: string; desc: string }> = {
  proc_session_file: {
    short: 'PID 真源',
    label: '实时进程会话文件',
    desc: '直接从 live tmux pane 进程树的 ~/.claude/sessions/<pid>.json 精确绑定，严格隔离主/子 Agent。',
  },
  proc_cmdline: {
    short: '进程参数',
    label: '进程 --resume 参数',
    desc: '从终端进程启动命令行中的显式会话 ID 绑定。',
  },
  proc_fd: {
    short: 'FD 真源',
    label: '进程打开文件描述符',
    desc: '从进程实时打开的对话数据库 / transcript 描述符精确识别，并排除子 Agent 会话。',
  },
  hook_pane: {
    short: 'Hook 校验',
    label: 'Pane 一致性 Hook',
    desc: '经由当前 pane ID 与 provider 一致性校验的实时 Hook 元数据绑定。',
  },
  screen_verified_cwd: {
    short: '屏幕校验',
    label: '屏幕指纹校验',
    desc: '按当前工作目录候选与终端屏幕非噪声指纹唯一匹配。',
  },
  single_cwd_candidate: {
    short: '目录唯一',
    label: '目录唯一候选',
    desc: '当前工作目录下仅存在一份未被占用的活跃对话记录。',
  },
  structured: {
    short: '原生对话',
    label: '结构化运行时',
    desc: '由 Kore 直接托管的结构化对话进程（ACP / stream-json）。',
  },
  proc_shell: {
    short: 'Shell',
    label: '纯 Shell 终端',
    desc: '当前终端未运行 AI Agent 进程。',
  },
  unbound: {
    short: '未绑定',
    label: '尚未绑定会话',
    desc: '暂未匹配到确定的主 Agent 会话记录。',
  },
}

export interface BindingBadgeProps {
  provider?: string
  runtime?: string
  providerSessionId?: string
  bindingSource?: string
  bindingVerified?: boolean | null
  paneId?: string
  sessionTitle?: string
  subagentCount?: number
  side?: 'top' | 'bottom'
  align?: 'start' | 'end'
  trigger?: ReactNode
}

/**
 * Inspectable binding provenance chip for the ChatComposer toolbar.
 * Lets the user verify at a glance which exact live main-agent session is bound.
 */
export function BindingBadge({
  provider = '',
  runtime = '',
  providerSessionId = '',
  bindingSource = '',
  bindingVerified = null,
  paneId = '',
  sessionTitle = '',
  subagentCount = 0,
  side = 'bottom',
  align = 'start',
  trigger,
}: BindingBadgeProps) {
  const [copied, setCopied] = useState(false)
  if (!bindingSource) return trigger ? <>{trigger}</> : null
  const meta = SOURCE_META[bindingSource] || SOURCE_META.unbound
  const shortSid = providerSessionId ? providerSessionId.slice(0, 8) : ''

  const verified = bindingVerified === true
  const onCopySid = async () => {
    if (!providerSessionId) return
    const ok = await copyText(providerSessionId)
    if (ok) {
      setCopied(true)
      setTimeout(() => setCopied(false), 1400)
    }
  }

  return (
    <Popover>
      <PopoverTrigger asChild>
        {trigger ? (
          trigger
        ) : (
          <button
            type="button"
            data-chat-binding-badge=""
            aria-label={`会话绑定来源：${meta.label}`}
            className={cn(
              'hidden h-7 max-w-[190px] items-center gap-1.5 rounded-lg px-2 font-mono text-xs transition-colors hover:bg-accent hover:text-chat-foreground sm:inline-flex',
              verified ? 'text-chat-foreground-faint' : 'text-[var(--warn)]',
            )}
          >
            {verified ? (
              <ShieldCheck aria-hidden className="size-3.5 shrink-0 text-[var(--ok)]" />
            ) : (
              <ShieldQuestion aria-hidden className="size-3.5 shrink-0" />
            )}
            <span className="truncate">{meta.short}</span>
            {shortSid && <span className="shrink-0 opacity-70">· {shortSid}</span>}
          </button>
        )}
      </PopoverTrigger>
      <PopoverContent side={side} align={align} sideOffset={8} className="w-72 p-3 text-xs">
        <div className="flex items-center justify-between gap-2">
          <span className="inline-flex items-center gap-1.5 font-medium text-foreground">
            <Link2 className="size-3.5 text-muted-foreground" />
            <span>主会话绑定校验</span>
          </span>
          <span
            className={cn(
              'rounded-full px-1.5 py-0.5 text-[10px] font-medium',
              verified
                ? 'bg-[var(--ok)]/15 text-[var(--ok)]'
                : 'bg-[var(--warn)]/15 text-[var(--warn)]',
            )}
          >
            {verified ? '已验证主会话' : '启发式 / 未绑定'}
          </span>
        </div>

        <p className="mt-1.5 text-[11px] leading-relaxed text-muted-foreground">{meta.desc}</p>

        <dl className="mt-2.5 space-y-1.5 border-t border-border pt-2 text-[11.5px]">
          <div className="flex items-baseline justify-between gap-3">
            <dt className="shrink-0 text-muted-foreground">探测方式</dt>
            <dd className="min-w-0 truncate font-medium text-foreground">{meta.label}</dd>
          </div>
          {provider && (
            <div className="flex items-baseline justify-between gap-3">
              <dt className="shrink-0 text-muted-foreground">Agent / 运行时</dt>
              <dd className="min-w-0 truncate font-mono text-foreground">
                {provider}
                {runtime ? ` · ${runtime}` : ''}
              </dd>
            </div>
          )}
          {paneId && (
            <div className="flex items-baseline justify-between gap-3">
              <dt className="shrink-0 text-muted-foreground">绑定 Pane</dt>
              <dd className="font-mono text-foreground">{paneId}</dd>
            </div>
          )}
          {sessionTitle && (
            <div className="flex items-baseline justify-between gap-3">
              <dt className="shrink-0 text-muted-foreground">会话名称</dt>
              <dd className="min-w-0 truncate text-foreground" title={sessionTitle}>
                {sessionTitle}
              </dd>
            </div>
          )}
          {providerSessionId && (
            <div className="flex items-center justify-between gap-2">
              <dt className="shrink-0 text-muted-foreground">Session ID</dt>
              <dd className="flex min-w-0 items-center gap-1">
                <span className="truncate font-mono text-[10.5px] text-foreground" title={providerSessionId}>
                  {providerSessionId}
                </span>
                <button
                  type="button"
                  onClick={onCopySid}
                  aria-label="复制 Session ID"
                  className="flex size-5 shrink-0 items-center justify-center rounded text-muted-foreground hover:bg-accent hover:text-foreground"
                >
                  {copied ? <Check className="size-3 text-[var(--ok)]" /> : <Copy className="size-3" />}
                </button>
              </dd>
            </div>
          )}
          {subagentCount > 0 && (
            <div className="flex items-baseline justify-between gap-3">
              <dt className="shrink-0 text-muted-foreground">独立子 Agent</dt>
              <dd className="tabular-nums text-foreground">{subagentCount} 个（已与主会话隔离）</dd>
            </div>
          )}
        </dl>
      </PopoverContent>
    </Popover>
  )
}
