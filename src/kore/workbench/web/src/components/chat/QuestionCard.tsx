import { useState } from 'react'
import { Check, CheckCircle2, HelpCircle, Loader2 } from 'lucide-react'
import type { QuestionEvent } from '@/lib/chat/events'
import { cn } from '@/lib/utils'
import { Button } from '@/components/ui/button'

/**
 * Structured question card (`AskUserQuestion` / `ask_question`).
 * Renders read-only historical receipts cleanly and supports interactive option selection
 * + free-text supplementary input when live answering is available.
 */
export function QuestionCard({
  event,
  onAnswer,
  submitting = false,
}: {
  event: QuestionEvent
  onAnswer?: (answerText: string, answers: Record<string, string>) => void | Promise<unknown>
  submitting?: boolean
}) {
  const questions = event.questions || []
  const [selected, setSelected] = useState<Record<number, string[]>>({})
  const [extraText, setExtraText] = useState('')
  const [localSubmitted, setLocalSubmitted] = useState(false)

  if (questions.length === 0 && !event.answer_text) return null

  const isAnswered = Boolean(event.answered || localSubmitted)
  const isExpired = !isAnswered && event.response_capability === 'not_resumable'
  const interactive = Boolean(!isAnswered && !isExpired && onAnswer)

  const toggleOption = (qIdx: number, label: string, multiSelect?: boolean) => {
    if (!interactive || submitting) return
    setSelected((prev) => {
      const current = prev[qIdx] || []
      if (multiSelect) {
        const exists = current.includes(label)
        return {
          ...prev,
          [qIdx]: exists ? current.filter((item) => item !== label) : [...current, label],
        }
      }
      return {
        ...prev,
        [qIdx]: current.includes(label) ? [] : [label],
      }
    })
  }

  const hasSelection = Object.values(selected).some((arr) => arr.length > 0)
  const canSubmit = (hasSelection || extraText.trim().length > 0) && !submitting

  const handleSubmit = async () => {
    if (!onAnswer || !canSubmit) return
    const lines: string[] = []
    const answers: Record<string, string> = {}
    const extra = extraText.trim()

    if (questions.length === 1) {
      const q = questions[0]
      const qKey = q.question || q.header || 'question_1'
      const picks = selected[0] || []
      if (picks.length > 0) lines.push(picks.join(', '))
      const combined = [picks.join(', '), extra].filter(Boolean).join('\n')
      if (combined) answers[qKey] = combined
    } else {
      questions.forEach((q, idx) => {
        const picks = selected[idx] || []
        if (picks.length > 0) {
          const prefix = q.header || q.question || `问题 ${idx + 1}`
          const val = picks.join(', ')
          lines.push(`${prefix}: ${val}`)
          answers[q.question || q.header || `question_${idx + 1}`] = val
        }
      })
      if (extra) {
        if (Object.keys(answers).length === 0 && questions[0]) {
          answers[questions[0].question || questions[0].header || 'question_1'] = extra
        } else {
          answers.note = extra
        }
      }
    }
    if (extra) {
      lines.push(lines.length > 0 ? `补充说明：${extra}` : extra)
    }
    const payload = lines.join('\n').trim()
    if (!payload) return
    try {
      const res = await onAnswer(payload, answers)
      if (res !== false) setLocalSubmitted(true)
    } catch {
      /* keep interactive so user can retry */
    }
  }

  const handleSkip = async () => {
    if (!onAnswer || submitting) return
    const answers: Record<string, string> = {}
    if (questions[0]) {
      answers[questions[0].question || questions[0].header || 'question_1'] = '跳过'
    }
    try {
      const res = await onAnswer('跳过', answers)
      if (res !== false) setLocalSubmitted(true)
    } catch {
      /* keep interactive so user can retry */
    }
  }

  return (
    <div className="rounded-xl border border-chat-composer-border bg-chat-composer-surface/75 px-3.5 py-3 text-xs text-chat-foreground">
      <div className="flex items-center justify-between gap-2">
        <div className="flex items-center gap-1.5 font-medium text-chat-foreground-strong">
          {isAnswered ? (
            <CheckCircle2 aria-hidden className="size-3.5 shrink-0 text-[var(--ok)]" />
          ) : (
            <HelpCircle aria-hidden className="size-3.5 shrink-0 text-[var(--st-waiting)]" />
          )}
          <span>{isAnswered ? '已回答提问' : '向用户确认'}</span>
        </div>
        <span
          className={cn(
            'rounded-full px-2 py-0.5 text-[10.5px]',
            isAnswered
              ? 'bg-[var(--ok)]/12 text-[var(--ok)]'
              : isExpired
                ? 'bg-muted text-chat-foreground-faint'
                : 'bg-[var(--st-waiting)]/15 text-[var(--st-waiting)]',
          )}
        >
          {isAnswered ? '已完成' : isExpired ? '已过期' : '待回复'}
        </span>
      </div>

      <div className="mt-2.5 space-y-3">
        {questions.map((q, idx) => {
          const picks = selected[idx] || []
          return (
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
                  {q.options.map((opt, oIdx) => {
                    const isPicked = picks.includes(opt.label)
                    if (!interactive) {
                      return (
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
                      )
                    }

                    return (
                      <button
                        key={oIdx}
                        type="button"
                        disabled={submitting}
                        aria-pressed={isPicked}
                        onClick={() => toggleOption(idx, opt.label, q.multi_select)}
                        className={cn(
                          'flex items-start gap-2 rounded-lg border px-2.5 py-1.5 text-left transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50',
                          isPicked
                            ? 'border-foreground/45 bg-accent/80'
                            : 'border-border/70 bg-background/60 hover:border-foreground/25 hover:bg-accent/40',
                        )}
                      >
                        <span
                          aria-hidden
                          className={cn(
                            'mt-0.5 flex size-3.5 shrink-0 items-center justify-center border transition-colors',
                            q.multi_select ? 'rounded-[4px]' : 'rounded-full',
                            isPicked
                              ? 'border-foreground bg-foreground text-background'
                              : 'border-chat-foreground-faint/50 bg-transparent',
                          )}
                        >
                          {isPicked && <Check className="size-2.5 stroke-[3]" />}
                        </span>
                        <span className="min-w-0 flex-1">
                          <span className="block text-[12px] font-medium text-chat-foreground">
                            {opt.label}
                          </span>
                          {opt.description && (
                            <span className="mt-0.5 block line-clamp-2 text-[11px] leading-snug text-chat-foreground-faint">
                              {opt.description}
                            </span>
                          )}
                        </span>
                      </button>
                    )
                  })}
                </div>
              )}
            </div>
          )
        })}
      </div>

      {interactive && (
        <div className="mt-3 space-y-2 border-t border-border/60 pt-2.5">
          <input
            type="text"
            value={extraText}
            disabled={submitting}
            onChange={(e) => setExtraText(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && !e.shiftKey && canSubmit) {
                e.preventDefault()
                void handleSubmit()
              }
            }}
            placeholder="其他补充…"
            aria-label="其他补充"
            className="h-8 w-full rounded-lg border border-chat-composer-border bg-background/80 px-2.5 text-xs text-chat-foreground placeholder:text-chat-foreground-faint outline-none transition-colors focus:border-foreground/30 disabled:opacity-50"
          />
          <div className="flex items-center gap-1.5">
            <Button
              type="button"
              size="sm"
              disabled={!canSubmit}
              onClick={() => void handleSubmit()}
              className="h-7.5 rounded-lg bg-foreground px-3 text-xs text-background hover:bg-foreground/90"
            >
              {submitting && <Loader2 className="mr-1 size-3 animate-spin" />}
              提交回答
            </Button>
            <Button
              type="button"
              size="sm"
              variant="ghost"
              disabled={submitting}
              onClick={() => void handleSkip()}
              className="h-7.5 rounded-lg px-2.5 text-xs text-chat-foreground-faint hover:text-chat-foreground"
            >
              跳过
            </Button>
            {event.response_capability === 'message' && (
              <span className="ml-auto text-[11px] text-chat-foreground-faint">
                将作为后续消息发送
              </span>
            )}
          </div>
        </div>
      )}

      {isExpired && (
        <p className="mt-2.5 border-t border-border/60 pt-2 text-[11px] text-chat-foreground-faint">
          该提问已过期（只读），无法直接恢复响应。
        </p>
      )}

      {event.answered && event.answer_text && (
        <div className="mt-2.5 border-t border-border/60 pt-2 text-[11.5px] text-chat-foreground-faint">
          <span className="font-medium text-chat-foreground">已选/回复：</span>
          <span className="whitespace-pre-wrap break-words">{event.answer_text}</span>
        </div>
      )}
    </div>
  )
}
