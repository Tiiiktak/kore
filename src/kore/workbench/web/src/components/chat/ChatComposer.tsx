import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react'
import {
  ArrowRightLeft,
  ArrowUp,
  Brain,
  ChevronUp,
  GitFork,
  Loader2,
  Lock,
  MessageSquare,
  PencilLine,
  Plus,
  RotateCw,
  SendHorizontal,
  ShieldAlert,
  SlidersHorizontal,
  Square,
  Terminal,
  Trash2,
  Wrench,
} from 'lucide-react'
import type {
  BackgroundTaskEvent,
  ChatPromptScreen,
  SubagentSummary,
  TaskListEvent,
} from '@/lib/chat/events'
import type { ChatUsageSummary } from '@/lib/chat/store'
import { cn } from '@/lib/utils'
import { Button } from '@/components/ui/button'
import { Hint } from '@/components/Hint'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { ContextUsageRing } from './ContextUsageRing'
import { BindingBadge } from './BindingBadge'
import { TaskListCard } from './TaskListCard'
import { SubagentDock } from './SubagentDock'

const SLASH_COMMANDS: Array<{ cmd: string; desc: string; instant?: boolean }> = [
  { cmd: '/compact', desc: '压缩当前对话上下文', instant: true },
  { cmd: '/clear', desc: '清空对话上下文', instant: true },
  { cmd: '/status', desc: '查看会话与模型状态', instant: true },
  { cmd: '/model', desc: '查看或切换当前模型', instant: false },
  { cmd: '/cost', desc: '查看 Token 与费用消耗', instant: true },
  { cmd: '/help', desc: '查看可用斜杠命令', instant: true },
]

export interface ChatComposerProps {
  draft: string
  onDraftChange: (text: string) => void
  onSend: (text: string) => void
  onCancel?: () => void
  onSwitchToTerminal?: () => void
  writable: boolean
  busy: boolean
  waiting?: boolean
  sending: boolean
  cancelling?: boolean
  placeholder?: string
  className?: string
  // Session & runtime metadata for bottom toolbar
  provider?: string
  providerLabel?: string
  runtime?: string
  runtimeLabel?: string
  permissionMode?: string
  awayCmd?: string
  providerSessionId?: string
  bindingSource?: string
  bindingVerified?: boolean | null
  paneId?: string
  sessionTitle?: string
  // Docked runtime strips
  subagents?: SubagentSummary[]
  activeBackgroundTasks?: BackgroundTaskEvent[]
  latestTaskList?: TaskListEvent | null
  onOpenSubagent?: (agentId: string) => void
  // Usage ring
  contextPct?: number | null
  usage?: ChatUsageSummary
  // Handoff
  handoffing?: boolean
  onHandoff?: (targetRuntime: 'structured' | 'tmux', mode: 'resume' | 'fork') => void
  // Display preferences & refresh
  showThinking?: boolean
  autoExpandTools?: boolean
  onToggleShowThinking?: (v: boolean) => void
  onToggleAutoExpandTools?: (v: boolean) => void
  loading?: boolean
  hasMore?: boolean
  loadingMore?: boolean
  onRefresh?: () => void
  onLoadOlder?: () => void
  // Docked promptScreen (tmux interactive options)
  promptScreen?: ChatPromptScreen | null
  promptSubmitting?: boolean
  onPromptOption?: (decision: string, optionId: string) => void
  // Docked terminalDraft (unsent tmux input)
  terminalDraft?: string
  draftActionBusy?: 'send' | 'pull' | 'clear' | null
  onSendTerminalDraft?: () => void
  onPullTerminalDraft?: () => void
  onClearTerminalDraft?: () => void
}

const MAX_TEXTAREA_HEIGHT = 160

export function ChatComposer({
  draft,
  onDraftChange,
  onSend,
  onCancel,
  onSwitchToTerminal,
  writable,
  busy,
  waiting = false,
  sending,
  cancelling = false,
  placeholder,
  className,
  provider = '',
  providerLabel,
  runtime = 'tmux',
  runtimeLabel,
  permissionMode,
  awayCmd,
  providerSessionId = '',
  bindingSource = '',
  bindingVerified = null,
  paneId = '',
  sessionTitle = '',
  subagents = [],
  activeBackgroundTasks = [],
  latestTaskList = null,
  onOpenSubagent,
  contextPct = null,
  usage,
  handoffing = false,
  onHandoff,
  showThinking = false,
  autoExpandTools = false,
  onToggleShowThinking,
  onToggleAutoExpandTools,
  loading = false,
  hasMore = false,
  loadingMore = false,
  onRefresh,
  onLoadOlder,
  promptScreen,
  promptSubmitting = false,
  onPromptOption,
  terminalDraft,
  draftActionBusy = null,
  onSendTerminalDraft,
  onPullTerminalDraft,
  onClearTerminalDraft,
}: ChatComposerProps) {
  const taRef = useRef<HTMLTextAreaElement>(null)
  const composingRef = useRef(false)
  const [slashPopoverOpen, setSlashPopoverOpen] = useState(false)
  const [slashIndex, setSlashIndex] = useState(0)

  useEffect(() => {
    const el = taRef.current
    if (!el) return
    el.style.height = 'auto'
    el.style.height = `${Math.min(MAX_TEXTAREA_HEIGHT, Math.max(46, el.scrollHeight))}px`
  }, [draft])

  // Inline slash completion when typing `/` at start of draft (single token, no newline)
  const inlineSlashQuery = useMemo(() => {
    if (!draft.startsWith('/') || draft.includes('\n') || draft.includes(' ')) return null
    return draft.toLowerCase()
  }, [draft])

  const filteredSlashCommands = useMemo(() => {
    if (!inlineSlashQuery) return SLASH_COMMANDS
    return SLASH_COMMANDS.filter((c) => c.cmd.startsWith(inlineSlashQuery))
  }, [inlineSlashQuery])

  const inlineSlashOpen =
    writable && inlineSlashQuery !== null && filteredSlashCommands.length > 0

  const clampedSlashIdx =
    filteredSlashCommands.length > 0 ? Math.min(slashIndex, filteredSlashCommands.length - 1) : 0

  const applySlashCommand = (cmd: string, runImmediately = false) => {
    setSlashPopoverOpen(false)
    setSlashIndex(0)
    if (runImmediately && writable && !sending) {
      onSend(cmd)
      return
    }
    onDraftChange(cmd + (cmd === '/model' ? ' ' : ''))
    requestAnimationFrame(() => {
      const el = taRef.current
      if (el) {
        el.focus()
        el.setSelectionRange(el.value.length, el.value.length)
      }
    })
  }

  const submit = () => {
    const trimmed = draft.trim()
    if (!trimmed || !writable || sending) return
    setSlashPopoverOpen(false)
    onSend(trimmed)
  }

  const handleKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    if (composingRef.current || e.nativeEvent.isComposing || e.keyCode === 229) {
      return
    }

    if (inlineSlashOpen) {
      if (e.key === 'ArrowDown') {
        e.preventDefault()
        setSlashIndex((i) => (i + 1) % filteredSlashCommands.length)
        return
      }
      if (e.key === 'ArrowUp') {
        e.preventDefault()
        setSlashIndex((i) => (i - 1 + filteredSlashCommands.length) % filteredSlashCommands.length)
        return
      }
      if (e.key === 'Tab') {
        e.preventDefault()
        const picked = filteredSlashCommands[clampedSlashIdx]
        if (picked) applySlashCommand(picked.cmd, false)
        return
      }
      if (e.key === 'Enter' && !e.shiftKey) {
        const picked = filteredSlashCommands[clampedSlashIdx]
        if (picked && draft.trim().toLowerCase() !== picked.cmd) {
          e.preventDefault()
          applySlashCommand(picked.cmd, false)
          return
        }
      }
      if (e.key === 'Escape') {
        e.preventDefault()
        onDraftChange('')
        return
      }
    }

    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault()
      submit()
    }
  }

  const effectivePlaceholder = useMemo(() => {
    if (placeholder) return placeholder
    if (busy) return '运行中… 可输入补充消息，或点击停止'
    if (waiting) return '等待交互确认…'
    if (providerLabel) return `向 ${providerLabel} 发送消息… 输入 / 查看命令`
    return '输入消息… Enter 发送，Shift+Enter 换行'
  }, [placeholder, busy, waiting, providerLabel])

  const structuredSupported = provider === 'claude' || provider === 'agy'
  const canShowHandoff = writable && !!onHandoff && (structuredSupported || provider === 'codex')
  const hasSessionId = Boolean(providerSessionId)
  const canResumeStructured = structuredSupported && runtime !== 'structured' && hasSessionId
  const canForkStructured = structuredSupported && hasSessionId
  const canHandoffToTmux = runtime === 'structured' && hasSessionId

  const hasTmuxPrompt = Boolean(
    promptScreen && ((promptScreen.opts && promptScreen.opts.length > 0) || promptScreen.setup),
  )

  const trimmedTerminalDraft = (terminalDraft || '').trim()
  const showTerminalDraft = trimmedTerminalDraft.length > 0 && !busy
  const terminalDraftPreview = useMemo(() => {
    const singleLine = trimmedTerminalDraft.replace(/\s+/g, ' ')
    return singleLine.length > 64 ? `${singleLine.slice(0, 64)}…` : singleLine
  }, [trimmedTerminalDraft])

  const pillText = [providerLabel, runtimeLabel].filter(Boolean).join(' · ')
  const canSend = draft.trim().length > 0 && !sending

  const displayOptionsMenu = (
    <DropdownMenu>
      <Hint label="显示与刷新">
        <DropdownMenuTrigger asChild>
          <button
            type="button"
            aria-label="显示与刷新"
            className="flex size-8 shrink-0 items-center justify-center rounded-lg text-chat-foreground-faint transition-colors hover:bg-accent hover:text-chat-foreground"
          >
            <SlidersHorizontal className="size-4" />
          </button>
        </DropdownMenuTrigger>
      </Hint>
      <DropdownMenuContent side="top" align="start" sideOffset={6} className="w-44">
        <DropdownMenuLabel>显示选项</DropdownMenuLabel>
        <DropdownMenuSeparator />
        {onToggleShowThinking && (
          <DropdownMenuCheckboxItem
            checked={showThinking}
            onCheckedChange={(v) => onToggleShowThinking(!!v)}
          >
            <Brain className="size-3.5" />
            <span>默认展开思考</span>
          </DropdownMenuCheckboxItem>
        )}
        {onToggleAutoExpandTools && (
          <DropdownMenuCheckboxItem
            checked={autoExpandTools}
            onCheckedChange={(v) => onToggleAutoExpandTools(!!v)}
          >
            <Wrench className="size-3.5" />
            <span>自动展开工具</span>
          </DropdownMenuCheckboxItem>
        )}
        {(onRefresh || (hasMore && onLoadOlder)) && <DropdownMenuSeparator />}
        {hasMore && onLoadOlder && (
          <DropdownMenuItem disabled={loadingMore} onSelect={onLoadOlder}>
            {loadingMore ? (
              <Loader2 className="size-3.5 animate-spin" />
            ) : (
              <ChevronUp className="size-3.5" />
            )}
            <span>加载更早消息</span>
          </DropdownMenuItem>
        )}
        {onRefresh && (
          <DropdownMenuItem onSelect={onRefresh}>
            <RotateCw className={cn('size-3.5', loading && 'animate-spin')} />
            <span>刷新对话</span>
          </DropdownMenuItem>
        )}
      </DropdownMenuContent>
    </DropdownMenu>
  )

  return (
    <div
      className={cn(
        'relative shrink-0 bg-gradient-to-t from-chat-canvas via-chat-canvas/95 to-transparent px-3 pt-2 sm:px-6',
        className,
      )}
      style={{ paddingBottom: 'max(14px, env(safe-area-inset-bottom, 0px))' }}
    >
      <div className="@container mx-auto flex w-full max-w-[46rem] flex-col gap-2">
        {/* Docked Subagents / Workers & Task Checklist strips */}
        {onOpenSubagent && (subagents.length > 0 || activeBackgroundTasks.length > 0) && (
          <SubagentDock
            subagents={subagents}
            activeBackgroundTasks={activeBackgroundTasks}
            onOpenSubagent={onOpenSubagent}
          />
        )}
        {latestTaskList && latestTaskList.tasks.length > 0 && (
          <TaskListCard event={latestTaskList} presentation="composer" />
        )}

        {/* Docked live tmux interactive prompt */}
        {hasTmuxPrompt && promptScreen && onPromptOption && (
          <div className="rounded-xl border border-[var(--warn)]/30 bg-[var(--warn-bg)]/50 px-3.5 py-2.5">
            <div className="flex items-start gap-2">
              <ShieldAlert className="mt-0.5 size-4 shrink-0 text-[var(--warn)]" />
              <div className="min-w-0 flex-1">
                <div className="text-[13px] font-medium text-chat-foreground-strong">
                  {promptScreen.question ||
                    (promptScreen.setup ? '终端需要交互确认' : '终端等待选择')}
                </div>
                {promptScreen.detail && (
                  <pre className="scrollbar-sleek mt-1.5 max-h-36 overflow-auto rounded-lg border border-chat-code-border bg-chat-code-surface px-2.5 py-2 font-mono text-[11.5px] leading-[1.5] whitespace-pre-wrap break-words text-chat-foreground">
                    {promptScreen.detail}
                  </pre>
                )}
                <div className="mt-2 flex flex-wrap items-center gap-1.5">
                  {promptScreen.opts?.map((opt, idx) => (
                    <Button
                      key={`${opt.n}:${opt.label}`}
                      type="button"
                      size="sm"
                      variant={idx === 0 ? 'default' : 'outline'}
                      disabled={!writable || promptSubmitting}
                      onClick={() => onPromptOption('allow', opt.n)}
                      className={cn(
                        'h-7 gap-1.5 rounded-lg text-xs',
                        idx === 0 && 'bg-foreground text-background hover:bg-foreground/90',
                      )}
                    >
                      {promptSubmitting && <Loader2 className="size-3 animate-spin" />}
                      <span className="font-mono opacity-75">{opt.n}</span>
                      <span>{opt.label}</span>
                    </Button>
                  ))}
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    disabled={!writable || promptSubmitting}
                    onClick={() => onPromptOption('deny', 'Escape')}
                    className="h-7 rounded-lg font-mono text-xs"
                  >
                    Esc
                  </Button>
                  {onSwitchToTerminal && (
                    <Button
                      type="button"
                      size="sm"
                      variant="ghost"
                      onClick={onSwitchToTerminal}
                      className="ml-auto h-7 gap-1 rounded-lg px-2 text-xs text-chat-foreground-faint hover:text-chat-foreground"
                    >
                      <Terminal className="size-3.5" />
                      切到终端
                    </Button>
                  )}
                </div>
                {!writable && (
                  <p className="mt-1.5 text-[11px] text-chat-foreground-faint">
                    当前会话为只读模式，无法直接操作终端选项。
                  </p>
                )}
              </div>
            </div>
          </div>
        )}

        {/* Docked single-row terminal draft pill strip */}
        {showTerminalDraft && (
          <div className="flex items-center gap-2 rounded-xl border border-chat-composer-border bg-chat-composer-surface/85 px-3 py-1.5 text-xs">
            <span className="min-w-0 flex-1 truncate text-chat-foreground-faint">
              <span>终端未发送: </span>
              <span className="font-mono text-chat-foreground" title={trimmedTerminalDraft}>
                {terminalDraftPreview}
              </span>
            </span>
            <div className="flex shrink-0 items-center gap-1">
              {onSendTerminalDraft && (
                <button
                  type="button"
                  disabled={!writable || draftActionBusy !== null}
                  onClick={onSendTerminalDraft}
                  className="inline-flex h-6 items-center gap-1 rounded-md bg-foreground px-2 text-[11px] font-medium text-background transition-opacity hover:opacity-90 disabled:opacity-45"
                >
                  {draftActionBusy === 'send' ? (
                    <Loader2 className="size-3 animate-spin" />
                  ) : (
                    <SendHorizontal className="size-3" />
                  )}
                  发送
                </button>
              )}
              {onPullTerminalDraft && (
                <button
                  type="button"
                  disabled={!writable || draftActionBusy !== null}
                  onClick={onPullTerminalDraft}
                  className="inline-flex h-6 items-center gap-1 rounded-md px-2 text-[11px] text-chat-foreground-faint transition-colors hover:bg-accent hover:text-chat-foreground disabled:opacity-45"
                >
                  {draftActionBusy === 'pull' ? (
                    <Loader2 className="size-3 animate-spin" />
                  ) : (
                    <PencilLine className="size-3" />
                  )}
                  拿回
                </button>
              )}
              {onClearTerminalDraft && (
                <button
                  type="button"
                  disabled={!writable || draftActionBusy !== null}
                  onClick={onClearTerminalDraft}
                  aria-label="清空终端草稿"
                  title="清空终端草稿"
                  className="flex size-6 items-center justify-center rounded-md text-chat-foreground-faint transition-colors hover:bg-accent hover:text-destructive disabled:opacity-45"
                >
                  {draftActionBusy === 'clear' ? (
                    <Loader2 className="size-3 animate-spin" />
                  ) : (
                    <Trash2 className="size-3" />
                  )}
                </button>
              )}
            </div>
          </div>
        )}

        {/* Floating composer card (or read-only bar) */}
        {!writable ? (
          <div className="flex items-center justify-between gap-2 rounded-2xl border border-chat-composer-border bg-chat-composer-surface px-4 py-2.5 text-[13px] text-chat-foreground-faint shadow-xs">
            <div className="flex min-w-0 items-center gap-2">
              <Lock className="size-4 shrink-0" />
              <span className="truncate">当前会话为只读模式</span>
              {pillText && (
                <span className="hidden truncate text-xs opacity-75 @[420px]:inline">· {pillText}</span>
              )}
            </div>
            <div className="flex shrink-0 items-center gap-1">
              {usage && <ContextUsageRing contextPct={contextPct} usage={usage} />}
              {displayOptionsMenu}
              {onSwitchToTerminal && (
                <button
                  type="button"
                  onClick={onSwitchToTerminal}
                  className="inline-flex h-8 items-center gap-1.5 rounded-lg px-2.5 text-[13px] font-medium text-chat-foreground transition-colors hover:bg-accent"
                >
                  <Terminal className="size-4" />
                  <span>查看终端</span>
                </button>
              )}
            </div>
          </div>
        ) : (
          <div className="relative">
            {/* Inline `/` autocomplete menu */}
            {inlineSlashOpen && (
              <div className="absolute right-0 bottom-full left-0 z-20 mb-1.5 overflow-hidden rounded-xl border border-border bg-popover p-1 shadow-md">
                {filteredSlashCommands.map((item, idx) => (
                  <div
                    key={item.cmd}
                    className={cn(
                      'flex items-center justify-between gap-2 rounded-lg px-2.5 py-1.5 text-xs transition-colors',
                      idx === clampedSlashIdx
                        ? 'bg-accent text-accent-foreground'
                        : 'text-popover-foreground hover:bg-accent/60',
                    )}
                  >
                    <button
                      type="button"
                      onMouseDown={(e) => e.preventDefault()}
                      onClick={() => applySlashCommand(item.cmd, false)}
                      className="flex min-w-0 flex-1 items-center gap-2 text-left"
                    >
                      <span className="font-mono font-medium text-foreground">{item.cmd}</span>
                      <span className="truncate text-muted-foreground">{item.desc}</span>
                    </button>
                    {item.instant && (
                      <button
                        type="button"
                        onMouseDown={(e) => e.preventDefault()}
                        onClick={() => applySlashCommand(item.cmd, true)}
                        className="shrink-0 rounded px-1.5 py-0.5 text-[11px] text-muted-foreground transition-colors hover:bg-background hover:text-foreground"
                      >
                        运行
                      </button>
                    )}
                  </div>
                ))}
              </div>
            )}

            <div className="rounded-[24px] border border-chat-composer-border bg-chat-composer-surface shadow-[0_2px_16px_-4px_rgba(0,0,0,0.08)] dark:shadow-[0_6px_28px_-6px_rgba(0,0,0,0.65)] transition-[border-color,box-shadow] duration-150 focus-within:border-foreground/25 dark:focus-within:border-white/20">
              <textarea
                ref={taRef}
                rows={1}
                value={draft}
                onChange={(e) => {
                  onDraftChange(e.target.value)
                  setSlashIndex(0)
                }}
                onKeyDown={handleKeyDown}
                onCompositionStart={() => {
                  composingRef.current = true
                }}
                onCompositionEnd={() => {
                  composingRef.current = false
                }}
                enterKeyHint="send"
                placeholder={effectivePlaceholder}
                aria-label="对话输入框"
                className="scrollbar-sleek block max-h-40 min-h-[48px] w-full resize-none bg-transparent px-4 pt-3.5 pb-1.5 text-[16px] leading-relaxed text-chat-foreground-strong placeholder:text-chat-foreground-faint/80 outline-none sm:text-[14.5px]"
              />

              {/* Bottom toolbar inside composer */}
              <div className="flex items-center justify-between gap-2 px-3 pb-2.5 pt-1">
                <div className="flex min-w-0 items-center gap-1">
                  {/* Quiet Provider & runtime pill — clicking opens BindingBadge provenance popover */}
                  {pillText && (
                    <BindingBadge
                      provider={provider}
                      runtime={runtime}
                      providerSessionId={providerSessionId}
                      bindingSource={bindingSource}
                      bindingVerified={bindingVerified}
                      paneId={paneId}
                      sessionTitle={sessionTitle}
                      subagentCount={subagents.length}
                      trigger={
                        <button
                          type="button"
                          data-chat-binding-badge=""
                          className="inline-flex h-8 max-w-[180px] items-center gap-2 rounded-lg px-2 text-[12.5px] text-chat-foreground-faint transition-colors hover:bg-accent hover:text-chat-foreground select-none"
                          title={bindingSource ? `${pillText} · 点击查看会话绑定详情` : pillText}
                        >
                          <span
                            className={cn(
                              'relative inline-block size-2 shrink-0 rounded-full',
                              busy && 'bg-[var(--st-busy)] text-[var(--st-busy)] kore-pulse',
                              !busy && waiting && 'bg-[var(--st-waiting)] kore-blink',
                              !busy && !waiting && 'bg-[var(--st-idle)]/70',
                            )}
                          />
                          <span className="truncate">{pillText}</span>
                        </button>
                      }
                    />
                  )}

                  {/* Permission mode chip */}
                  {permissionMode && (
                    <span
                      className="hidden max-w-32 shrink-0 truncate rounded-md bg-muted/70 px-2 py-0.5 text-xs text-chat-foreground-faint @[580px]:inline-block"
                      title={`权限模式: ${permissionMode}`}
                    >
                      {permissionMode}
                    </span>
                  )}

                  {/* Foreground non-agent process indicator */}
                  {awayCmd && (
                    <span
                      className="hidden max-w-28 shrink-0 truncate rounded-md bg-[var(--warn-bg)] px-2 py-0.5 font-mono text-xs text-[var(--warn)] @[640px]:inline-block"
                      title={`终端前台运行: ${awayCmd}`}
                    >
                      {awayCmd}
                    </span>
                  )}

                  {/* Slash command menu */}
                  <Popover open={slashPopoverOpen} onOpenChange={setSlashPopoverOpen}>
                    <Hint label="斜杠命令">
                      <PopoverTrigger asChild>
                        <button
                          type="button"
                          aria-label="斜杠命令"
                          className="flex size-8 shrink-0 items-center justify-center rounded-full text-chat-foreground-faint transition-colors hover:bg-accent hover:text-chat-foreground"
                        >
                          <Plus className="size-4" />
                        </button>
                      </PopoverTrigger>
                    </Hint>
                    <PopoverContent side="top" align="start" sideOffset={8} className="w-64 p-1.5">
                      <div className="px-2 py-1 text-[11px] font-medium text-muted-foreground">
                        快捷命令
                      </div>
                      <div className="flex flex-col gap-0.5">
                        {SLASH_COMMANDS.map((item) => (
                          <div
                            key={item.cmd}
                            className="flex items-center justify-between gap-2 rounded-md px-2 py-1.5 text-xs transition-colors hover:bg-accent"
                          >
                            <button
                              type="button"
                              onClick={() => applySlashCommand(item.cmd, false)}
                              className="flex min-w-0 flex-1 flex-col text-left"
                            >
                              <span className="font-mono font-medium text-foreground">{item.cmd}</span>
                              <span className="truncate text-[11px] text-muted-foreground">
                                {item.desc}
                              </span>
                            </button>
                            {item.instant && (
                              <button
                                type="button"
                                onClick={() => applySlashCommand(item.cmd, true)}
                                className="shrink-0 rounded-md px-2 py-1 text-[11px] font-medium text-muted-foreground transition-colors hover:bg-background hover:text-foreground"
                              >
                                运行
                              </button>
                            )}
                          </div>
                        ))}
                      </div>
                    </PopoverContent>
                  </Popover>

                  {/* Compact Handoff dropdown */}
                  {canShowHandoff && (
                    <DropdownMenu>
                      <Hint
                        label={
                          hasSessionId
                            ? '运行时交接'
                            : '需绑定 provider_session_id 后才可交接'
                        }
                      >
                        <DropdownMenuTrigger asChild>
                          <button
                            type="button"
                            disabled={handoffing}
                            aria-label="运行时交接"
                            className={cn(
                              'flex size-8 shrink-0 items-center justify-center rounded-lg text-chat-foreground-faint transition-colors hover:bg-accent hover:text-chat-foreground disabled:opacity-50',
                              !hasSessionId && 'opacity-55',
                            )}
                          >
                            {handoffing ? (
                              <Loader2 className="size-4 animate-spin" />
                            ) : (
                              <ArrowRightLeft className="size-4" />
                            )}
                          </button>
                        </DropdownMenuTrigger>
                      </Hint>
                      <DropdownMenuContent side="top" align="start" sideOffset={6} className="w-56">
                        <DropdownMenuLabel>运行时交接</DropdownMenuLabel>
                        {!hasSessionId && (
                          <p className="px-2 pb-1.5 text-[11px] leading-snug text-muted-foreground">
                            当前会话尚未绑定 provider_session_id，完成一轮对话后即可交接。
                          </p>
                        )}
                        <DropdownMenuSeparator />
                        {runtime !== 'structured' && (
                          <DropdownMenuItem
                            disabled={!canResumeStructured}
                            onSelect={() => onHandoff?.('structured', 'resume')}
                          >
                            <MessageSquare className="size-3.5" />
                            <span>继续为原生对话</span>
                          </DropdownMenuItem>
                        )}
                        {structuredSupported && (
                          <DropdownMenuItem
                            disabled={!canForkStructured}
                            onSelect={() => onHandoff?.('structured', 'fork')}
                          >
                            <GitFork className="size-3.5" />
                            <span>Fork 原生对话</span>
                          </DropdownMenuItem>
                        )}
                        {runtime === 'structured' && (
                          <DropdownMenuItem
                            disabled={!canHandoffToTmux}
                            onSelect={() => onHandoff?.('tmux', 'resume')}
                          >
                            <Terminal className="size-3.5" />
                            <span>交接到终端</span>
                          </DropdownMenuItem>
                        )}
                      </DropdownMenuContent>
                    </DropdownMenu>
                  )}

                  {/* Display preferences & refresh */}
                  {displayOptionsMenu}
                </div>

                {/* Right controls: ContextUsageRing + primary circular Send/Stop */}
                <div className="flex shrink-0 items-center gap-1.5">
                  {usage && <ContextUsageRing contextPct={contextPct} usage={usage} />}

                  {busy && onCancel && !canSend ? (
                    <Hint label="停止当前轮次">
                      <button
                        type="button"
                        onClick={onCancel}
                        disabled={cancelling}
                        aria-label="停止当前轮次"
                        className="flex size-8 items-center justify-center rounded-full bg-foreground text-background transition-all hover:opacity-85 active:scale-[0.96] disabled:opacity-50"
                      >
                        {cancelling ? (
                          <Loader2 className="size-4 animate-spin" />
                        ) : (
                          <Square className="size-3 fill-current" />
                        )}
                      </button>
                    </Hint>
                  ) : (
                    <>
                      {busy && onCancel && (
                        <Hint label="停止当前轮次">
                          <button
                            type="button"
                            onClick={onCancel}
                            disabled={cancelling}
                            aria-label="停止当前轮次"
                            className="flex size-8 items-center justify-center rounded-full border border-border text-chat-foreground transition-colors hover:bg-accent disabled:opacity-50"
                          >
                            {cancelling ? (
                              <Loader2 className="size-3.5 animate-spin" />
                            ) : (
                              <Square className="size-3 fill-current" />
                            )}
                          </button>
                        </Hint>
                      )}
                      <button
                        type="button"
                        onClick={submit}
                        disabled={!canSend}
                        aria-label="发送消息"
                        title="发送 (Enter)"
                        className="flex size-8 items-center justify-center rounded-full bg-foreground text-background transition-all hover:opacity-90 active:scale-[0.96] disabled:cursor-not-allowed disabled:opacity-25"
                      >
                        {sending ? (
                          <Loader2 className="size-4 animate-spin" />
                        ) : (
                          <ArrowUp className="size-4.5" strokeWidth={2.25} />
                        )}
                      </button>
                    </>
                  )}
                </div>
              </div>
            </div>
          </div>
        )}
      </div>
    </div>
  )
}
