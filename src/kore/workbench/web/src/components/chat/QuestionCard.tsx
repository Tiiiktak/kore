import { CheckCircle2, HelpCircle } from 'lucide-react'
import type { QuestionEvent } from '@/lib/chat/events'
import { cn } from '@/lib/utils'

/**
 * Orca-style structured question card (`AskUserQuestion` / `ask_question`).
 * Renders headers, multi-choice options with descriptions, and answered receipts cleanly.
 */
export function QuestionCard({ event }: { event: QuestionEvent }) {
  const questions = event.questions || []
  if (questions.length === 0 && !event.answer_text) return null

  return (
    <div className="rounded-xl border border-chat-composer-border bg-chat-composer-surface/75 px-3.5 py-3 text-xs text-chat-foreground">
      <div className="flex items-center justify-between gap-2">
        <div className="flex items-center gap-1.5 font-medium text-chat-foreground-strong">
          {event.answered ? (
            <CheckCircle2 aria-hidden className="size-3.5 shrink-0 text-[var(--ok)]" />
          ) : (
            <HelpCircle aria-hidden className="size-3.5 shrink-0 text-[var(--st-waiting)]" />
          )}
          <span>{event.answered ? '已回答提问' : '向用户确认'}</span>
        </div>
        <span
          className={cn(
            'rounded-full px-2 py-0.5 text-[10.5px]',
            event.answered
              ? 'bg-[var(--ok)]/12 text-[var(--ok)]'
              : 'bg-[var(--st-waiting)]/15 text-[var(--st-waiting)]',
          )}
        >
          {event.answered ? '已完成' : '待回复'}
        </span>
      </div>

      <div className="mt-2.5 space-y-3">
        {questions.map((q, idx) => (
          <div key={idx} className="space-y-1.5">
            <div className="flex flex-wrap items-baseline gap-1.5">
              {q.header && (
                <span className="rounded bg-muted px-1.5 py-0.5 text-[10.5px] font-medium text-chat-foreground-faint">
                  {q.header}
                </span>
              )}
              <span className="text-[13px] font-medium text-chat-foreground-strong">
                {q.question}
              </span>
              {q.multi_select && (
                <span className="text-[10.5px] text-chat-foreground-faint">(可多选)</span>
              )}
            </div>

            {q.options && q.options.length > 0 && (
              <div className="grid gap-1.5 sm:grid-cols-2">
                {q.options.map((opt, oIdx) => (
                  <div
                    key={oIdx}
                    className="rounded-lg border border-border/70 bg-background/60 px-2.5 py-1.5"
                  >
                    <div className="text-[12px] font-medium text-chat-foreground">
                      {opt.label}
                    </div>
                    {opt.description && (
                      <p className="mt-0.5 line-clamp-2 text-[11px] leading-snug text-chat-foreground-faint">
                        {opt.description}
                      </p>
                    )}
                  </div>
                ))}
              </div>
            )}
          </div>
        ))}
      </div>

      {event.answered && event.answer_text && (
        <div className="mt-2.5 border-t border-border/60 pt-2 text-[11.5px] text-chat-foreground-faint">
          <span className="font-medium text-chat-foreground">已选/回复：</span>
          <span className="whitespace-pre-wrap break-words">{event.answer_text}</span>
        </div>
      )}
    </div>
  )
}
