// High-visibility non-blocking confirmation modal for v2.1 `client_prompt_requested` events.
// Replies via `client.reply` with `{ accepted, choice? }` and auto-cancels on close or timeout.

import { useEffect, useState } from 'react'
import { Bot, Clock, Layers, ShieldAlert, Terminal } from 'lucide-react'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import type { ClientPromptReply } from '@/lib/term/kws'
import type { V21ClientPromptRequest } from '@/lib/v21-layout-bridge'
import { cn } from '@/lib/utils'

function formatDetails(details: unknown): string {
  if (details === undefined || details === null) return ''
  if (typeof details === 'string') return details.trim()
  try {
    return JSON.stringify(details, null, 2)
  } catch {
    return String(details)
  }
}

export function ClientPromptDialog({
  prompt,
  onResolve,
}: {
  prompt: V21ClientPromptRequest | null
  onResolve: (callId: string, reply: ClientPromptReply) => void
}) {
  const [choiceSelection, setChoiceSelection] = useState<{ callId: string; value: string } | null>(
    null,
  )
  const [countdown, setCountdown] = useState<{ callId: string; remainingSec: number } | null>(null)

  const callId = prompt?.call_id ?? ''
  const timeoutMs = prompt?.timeout_ms
  const deadlineAt = prompt?.deadlineAt
  const options = prompt?.options

  const selectedChoice =
    choiceSelection && choiceSelection.callId === callId
      ? choiceSelection.value
      : options?.[0]?.value

  const hasDeadline = Boolean(
    prompt &&
      ((typeof deadlineAt === 'number' && Number.isFinite(deadlineAt)) ||
        (timeoutMs && timeoutMs > 0)),
  )

  const remainingSec = hasDeadline
    ? countdown && countdown.callId === callId
      ? countdown.remainingSec
      : timeoutMs && timeoutMs > 0
        ? Math.max(1, Math.ceil(timeoutMs / 1000))
        : null
    : null

  // Auto-cancel countdown timer anchored to receipt-time `deadlineAt` so queued prompts never reset their TTL
  useEffect(() => {
    if (!prompt) return
    const promptCallId = prompt.call_id
    const effectiveTimeout =
      typeof prompt.timeout_ms === 'number' && prompt.timeout_ms > 0
        ? prompt.timeout_ms
        : undefined
    const deadline =
      typeof prompt.deadlineAt === 'number' && Number.isFinite(prompt.deadlineAt)
        ? prompt.deadlineAt
        : effectiveTimeout
          ? Date.now() + effectiveTimeout
          : null
    if (deadline === null) return

    const update = () => {
      const left = deadline - Date.now()
      if (left <= 0) {
        setCountdown({ callId: promptCallId, remainingSec: 0 })
        onResolve(promptCallId, { accepted: false })
        return false
      }
      setCountdown({ callId: promptCallId, remainingSec: Math.ceil(left / 1000) })
      return true
    }

    if (!update()) return
    const tick = setInterval(() => {
      if (!update()) clearInterval(tick)
    }, 500)

    return () => clearInterval(tick)
  }, [prompt, onResolve])

  const detailsText = prompt ? formatDetails(prompt.details) : ''
  const hasAffectedMeta = Boolean(
    prompt &&
      (prompt.session_id ||
        (prompt.blocks && prompt.blocks.length > 0) ||
        (prompt.agents && prompt.agents.length > 0)),
  )

  const handleCancel = () => {
    if (!prompt) return
    onResolve(prompt.call_id, { accepted: false })
    window.dispatchEvent(new CustomEvent('kore:restore-terminal-focus'))
  }

  const handleConfirm = (choiceOverride?: string) => {
    if (!prompt) return
    const choice = choiceOverride ?? selectedChoice
    onResolve(prompt.call_id, {
      accepted: true,
      ...(choice !== undefined ? { choice } : {}),
    })
    window.dispatchEvent(new CustomEvent('kore:restore-terminal-focus'))
  }

  return (
    <Dialog
      open={Boolean(prompt)}
      onOpenChange={(open) => {
        if (!open && prompt) {
          handleCancel()
        }
      }}
    >
      <DialogContent
        data-overlay-modal="true"
        className="z-50 max-w-[calc(100vw-16px)] sm:max-w-[min(480px,calc(100vw-16px))]"
      >
        <DialogHeader>
          <DialogTitle className="flex items-center justify-between gap-2 pr-6 text-[15px]">
            <span className="flex min-w-0 items-center gap-2">
              <ShieldAlert className="size-4 shrink-0 text-[var(--warn)]" />
              <span className="truncate">{prompt?.title || '确认操作'}</span>
            </span>
            {remainingSec !== null && (
              <span className="inline-flex shrink-0 items-center gap-1 rounded-full bg-foreground/[0.06] px-2 py-0.5 font-mono text-[11px] font-normal text-muted-foreground tabular-nums">
                <Clock className="size-3" />
                {remainingSec}s
              </span>
            )}
          </DialogTitle>
          {prompt?.message && (
            <DialogDescription className="text-xs leading-relaxed whitespace-pre-wrap">
              {prompt.message}
            </DialogDescription>
          )}
        </DialogHeader>

        {hasAffectedMeta && prompt && (
          <div className="flex flex-col gap-2 rounded-xl border border-border/65 bg-foreground/[0.025] p-3 text-xs">
            {prompt.session_id && (
              <div className="flex items-center gap-2">
                <Layers className="size-3.5 shrink-0 text-muted-foreground" />
                <span className="shrink-0 text-muted-foreground">Session</span>
                <code className="min-w-0 truncate rounded bg-foreground/[0.06] px-1.5 py-0.5 font-mono text-[11px] text-foreground">
                  {prompt.session_id}
                </code>
              </div>
            )}
            {prompt.blocks && prompt.blocks.length > 0 && (
              <div className="flex items-start gap-2">
                <Terminal className="mt-0.5 size-3.5 shrink-0 text-muted-foreground" />
                <span className="shrink-0 text-muted-foreground">窗格 ({prompt.blocks.length})</span>
                <div className="flex min-w-0 flex-wrap gap-1">
                  {prompt.blocks.map((blk) => (
                    <span
                      key={blk}
                      className="rounded-md bg-foreground/[0.06] px-1.5 py-0.5 font-mono text-[11px] text-foreground"
                    >
                      {blk}
                    </span>
                  ))}
                </div>
              </div>
            )}
            {prompt.agents && prompt.agents.length > 0 && (
              <div className="flex items-start gap-2">
                <Bot className="mt-0.5 size-3.5 shrink-0 text-muted-foreground" />
                <span className="shrink-0 text-muted-foreground">Agent ({prompt.agents.length})</span>
                <div className="flex min-w-0 flex-wrap gap-1">
                  {prompt.agents.map((ag) => (
                    <span
                      key={ag}
                      className="rounded-md bg-[var(--st-waiting-bg)] px-1.5 py-0.5 text-[11px] font-medium text-[var(--st-waiting)]"
                    >
                      {ag}
                    </span>
                  ))}
                </div>
              </div>
            )}
          </div>
        )}

        {detailsText && (
          <pre className="scrollbar-sleek max-h-[160px] overflow-auto rounded-xl border border-border/60 bg-muted/40 p-2.5 font-mono text-[11px] leading-relaxed text-muted-foreground whitespace-pre-wrap break-all">
            {detailsText}
          </pre>
        )}

        {options && options.length > 0 && (
          <div className="scrollbar-sleek flex max-h-[180px] flex-col gap-1.5 overflow-y-auto py-0.5">
            {options.map((opt) => {
              const active = selectedChoice === opt.value
              return (
                <button
                  key={opt.value}
                  type="button"
                  onClick={() => setChoiceSelection({ callId, value: opt.value })}
                  onDoubleClick={() => handleConfirm(opt.value)}
                  className={cn(
                    'flex flex-col gap-0.5 rounded-xl border px-3 py-2 text-left transition-colors',
                    active
                      ? 'border-foreground/50 bg-accent/80 text-foreground'
                      : 'border-border/65 bg-foreground/[0.02] text-foreground hover:bg-accent/50',
                  )}
                >
                  <span className="text-[13px] font-medium">{opt.label}</span>
                  {opt.description && (
                    <span className="text-[11px] text-muted-foreground">{opt.description}</span>
                  )}
                </button>
              )
            })}
          </div>
        )}

        <DialogFooter>
          <Button variant="ghost" onClick={handleCancel}>
            取消
          </Button>
          <Button
            variant={prompt?.kind === 'danger' || prompt?.kind === 'destructive' ? 'destructive' : 'default'}
            onClick={() => handleConfirm()}
          >
            确认
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
