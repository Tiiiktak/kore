import { useEffect, useRef, type KeyboardEvent } from 'react'
import { Loader2, Lock, SendHorizontal, Square, Terminal } from 'lucide-react'
import { cn } from '@/lib/utils'

export interface ChatComposerProps {
  draft: string
  onDraftChange: (text: string) => void
  onSend: (text: string) => void
  onCancel?: () => void
  onSwitchToTerminal?: () => void
  writable: boolean
  busy: boolean
  sending: boolean
  cancelling?: boolean
  placeholder?: string
  className?: string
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
  sending,
  cancelling = false,
  placeholder = '输入消息… Enter 发送，Shift+Enter 换行',
  className,
}: ChatComposerProps) {
  const taRef = useRef<HTMLTextAreaElement>(null)
  const composingRef = useRef(false)

  useEffect(() => {
    const el = taRef.current
    if (!el) return
    el.style.height = 'auto'
    el.style.height = `${Math.min(MAX_TEXTAREA_HEIGHT, Math.max(40, el.scrollHeight))}px`
  }, [draft])

  const submit = () => {
    const trimmed = draft.trim()
    if (!trimmed || !writable || sending) return
    onSend(trimmed)
  }

  const handleKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    if (e.key === 'Enter' && !e.shiftKey) {
      // Guard IME composition across Safari/Chrome/Firefox
      if (composingRef.current || e.nativeEvent.isComposing || e.keyCode === 229) {
        return
      }
      e.preventDefault()
      submit()
    }
  }

  if (!writable) {
    return (
      <div
        className={cn(
          'border-t border-border bg-card px-3 py-2.5',
          className,
        )}
        style={{ paddingBottom: 'max(10px, env(safe-area-inset-bottom, 0px))' }}
      >
        <div className="bg-muted/70 text-muted-foreground mx-auto flex max-w-3xl items-center justify-between gap-2 rounded-xl px-3.5 py-2 text-xs">
          <span className="flex items-center gap-2">
            <Lock className="size-3.5 shrink-0" />
            <span>当前会话为只读模式，无法发送消息</span>
          </span>
          {onSwitchToTerminal && (
            <button
              type="button"
              onClick={onSwitchToTerminal}
              className="text-foreground hover:bg-background inline-flex shrink-0 items-center gap-1 rounded-md px-2 py-1 text-[11px] font-medium transition-colors"
            >
              <Terminal className="size-3" />
              <span>查看终端</span>
            </button>
          )}
        </div>
      </div>
    )
  }

  const canSend = draft.trim().length > 0 && !sending

  return (
    <div
      className={cn('border-t border-border bg-card px-3 pt-2.5', className)}
      style={{ paddingBottom: 'max(10px, env(safe-area-inset-bottom, 0px))' }}
    >
      <div className="bg-secondary/75 focus-within:ring-ring/40 mx-auto flex max-w-3xl items-end gap-2 rounded-2xl border border-border p-1.5 pl-3 transition-shadow focus-within:ring-2">
        <textarea
          ref={taRef}
          rows={1}
          value={draft}
          onChange={(e) => onDraftChange(e.target.value)}
          onKeyDown={handleKeyDown}
          onCompositionStart={() => {
            composingRef.current = true
          }}
          onCompositionEnd={() => {
            composingRef.current = false
          }}
          enterKeyHint="send"
          placeholder={placeholder}
          aria-label="对话输入框"
          className="text-foreground placeholder:text-muted-foreground max-h-40 min-h-[40px] min-w-0 flex-1 resize-none bg-transparent py-2 text-[16px] leading-snug outline-none sm:text-[14px]"
        />

        <div className="flex shrink-0 items-center gap-1.5 pb-0.5">
          {busy && onCancel && (
            <button
              type="button"
              onClick={onCancel}
              disabled={cancelling}
              aria-label="停止当前轮次"
              title="停止当前轮次"
              className="bg-[var(--bad-bg)] text-[var(--bad)] hover:brightness-95 flex size-9 items-center justify-center rounded-xl transition-all disabled:opacity-50"
            >
              {cancelling ? (
                <Loader2 className="size-4 animate-spin" />
              ) : (
                <Square className="size-3.5 fill-current" />
              )}
            </button>
          )}
          <button
            type="button"
            onClick={submit}
            disabled={!canSend}
            aria-label="发送消息"
            title="发送 (Enter)"
            className="flex size-9 items-center justify-center rounded-xl bg-[var(--claude)] text-white transition-all hover:brightness-95 active:scale-[0.97] disabled:cursor-not-allowed disabled:opacity-40"
          >
            {sending ? (
              <Loader2 className="size-4 animate-spin" />
            ) : (
              <SendHorizontal className="size-4" />
            )}
          </button>
        </div>
      </div>
    </div>
  )
}
