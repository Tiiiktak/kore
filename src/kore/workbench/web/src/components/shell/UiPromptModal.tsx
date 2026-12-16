// REX-48: Cross-client `ui_prompt` (`input` | `pick` | `confirm`) modal.
// First responder wins; auto-dismisses immediately when `ui_prompt_resolved` arrives.

import { useEffect, useMemo, useRef, useState } from 'react'
import { Check, Clock, MessageSquareCode, Search } from 'lucide-react'
import { toast } from 'sonner'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { kUiPromptReply, type UiPromptFrame } from '@/lib/api'
import { formatChordForDisplay } from '@/lib/keybindings'
import { kwsSendControl } from '@/lib/rex-term-bridge'
import { clientRuntime, useClientRuntime } from '@/lib/runtime/client-runtime'
import { cn } from '@/lib/utils'

export function UiPromptModal() {
  const runtime = useClientRuntime()
  const prompt: UiPromptFrame | null = runtime.uiPrompts[0] ?? null

  const [inputVal, setInputVal] = useState('')
  const [filter, setFilter] = useState('')
  const [selectedIdx, setSelectedIdx] = useState(0)
  const [submitting, setSubmitting] = useState(false)
  const [nowMs, setNowMs] = useState(() => Date.now())
  const listRef = useRef<HTMLDivElement>(null)
  const lastPointerRef = useRef<{ x: number; y: number } | null>(null)
  const keyboardNavRef = useRef(false)

  useEffect(() => {
    if (!prompt) return
    setInputVal(prompt.default_value || '')
    setFilter('')
    setSelectedIdx(0)
    setSubmitting(false)
    setNowMs(Date.now())
    const id = setInterval(() => setNowMs(Date.now()), 1000)
    return () => clearInterval(id)
  }, [prompt?.prompt_id]) // eslint-disable-line react-hooks/exhaustive-deps

  // Notify subtly if another connected device resolved this prompt
  useEffect(() => {
    const onResolved = (e: Event) => {
      const detail = (e as CustomEvent<{ promptId: string; winnerClientId?: string }>).detail
      if (detail?.winnerClientId) {
        toast('远程确认已由其他设备响应', { description: `Prompt ${detail.promptId}` })
      }
    }
    window.addEventListener('kore:ui-prompt-resolved', onResolved)
    return () => window.removeEventListener('kore:ui-prompt-resolved', onResolved)
  }, [])

  const filteredOptions = useMemo(() => {
    const opts = prompt?.options || []
    const q = filter.trim().toLowerCase()
    if (!q) return opts
    return opts.filter((o) =>
      `${o.label} ${o.value} ${o.desc || ''}`.toLowerCase().includes(q),
    )
  }, [prompt?.options, filter])

  const sendReply = async (value: string, cancelled: boolean) => {
    if (!prompt || submitting) return
    setSubmitting(true)
    const sentWs = kwsSendControl({
      t: 'ui_prompt_reply',
      prompt_id: prompt.prompt_id,
      cancelled,
      value,
    })
    try {
      if (!sentWs) {
        await kUiPromptReply(prompt.prompt_id, value, cancelled)
      }
    } catch {
      /* server may have already accepted via WS or another client */
    } finally {
      clientRuntime.dismissUiPrompt(prompt.prompt_id)
      setSubmitting(false)
      window.dispatchEvent(new CustomEvent('kore:restore-terminal-focus'))
    }
  }

  const clampedIdx = Math.min(selectedIdx, Math.max(0, filteredOptions.length - 1))

  useEffect(() => {
    if (!prompt || prompt.mode !== 'pick') return
    const el = listRef.current?.querySelector('[data-sel="1"]') as HTMLElement | null
    el?.scrollIntoView({ block: 'nearest' })
  }, [clampedIdx, prompt?.prompt_id, prompt?.mode]) // eslint-disable-line react-hooks/exhaustive-deps

  if (!prompt) return null

  const effectiveNowMs = Math.max(nowMs, prompt.received_at || 0)
  const remainingSecs =
    prompt.timeout_s && prompt.received_at
      ? Math.max(0, Math.ceil(prompt.timeout_s - (effectiveNowMs - prompt.received_at) / 1000))
      : null

  const ctrlJ = formatChordForDisplay('ctrl+j')
  const ctrlK = formatChordForDisplay('ctrl+k')

  return (
    <Dialog open onOpenChange={(v) => !v && void sendReply('', true)}>
      <DialogContent className="z-50 max-w-[calc(100vw-16px)] sm:max-w-[min(460px,calc(100vw-16px))]">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2 text-[15px]">
            <MessageSquareCode className="size-4 text-[var(--claude)]" />
            <span className="min-w-0 flex-1 truncate">{prompt.title}</span>
            {remainingSecs !== null && (
              <span className="inline-flex shrink-0 items-center gap-1 rounded-full bg-foreground/[0.06] px-2 py-0.5 font-mono text-[11px] font-normal text-muted-foreground tabular-nums">
                <Clock className="size-3" />
                <span>{remainingSecs}s</span>
              </span>
            )}
          </DialogTitle>
          <DialogDescription className="text-xs">
            {prompt.session_key
              ? `来自 ${prompt.session_key} · 跨设备同步抢答（首个提交生效）`
              : '跨设备同步交互请求（首个响应将自动关闭其他设备弹窗）'}
          </DialogDescription>
        </DialogHeader>

        {prompt.mode === 'input' && (
          <form
            onSubmit={(e) => {
              e.preventDefault()
              void sendReply(inputVal, false)
            }}
            className="flex flex-col gap-3"
          >
            <Input
              autoFocus
              value={inputVal}
              onChange={(e) => setInputVal(e.target.value)}
              placeholder={prompt.placeholder || '请输入内容…'}
            />
            <DialogFooter>
              <Button
                type="button"
                variant="ghost"
                disabled={submitting}
                onClick={() => void sendReply('', true)}
              >
                取消
              </Button>
              <Button type="submit" disabled={submitting}>
                提交
              </Button>
            </DialogFooter>
          </form>
        )}

        {prompt.mode === 'confirm' && (
          <DialogFooter className="pt-2">
            <Button
              type="button"
              variant="ghost"
              disabled={submitting}
              onClick={() => void sendReply('false', true)}
            >
              拒绝 / 取消
            </Button>
            <Button
              type="button"
              autoFocus
              disabled={submitting}
              onClick={() => void sendReply('true', false)}
            >
              <Check className="size-3.5" />
              确认继续
            </Button>
          </DialogFooter>
        )}

        {prompt.mode === 'pick' && (
          <div className="flex flex-col gap-2.5">
            <div className="flex h-9 items-center gap-2 rounded-[11px] border border-border/75 bg-foreground/[0.035] px-2.5 focus-within:ring-2 focus-within:ring-ring">
              <Search className="size-3.5 shrink-0 text-muted-foreground" />
              <input
                autoFocus
                aria-label="筛选选项"
                value={filter}
                onChange={(e) => {
                  setFilter(e.target.value)
                  setSelectedIdx(0)
                }}
                onKeyDown={(e) => {
                  if (e.nativeEvent.isComposing) return
                  const isDown =
                    e.key === 'ArrowDown' ||
                    (e.ctrlKey && !e.metaKey && !e.altKey && e.key.toLowerCase() === 'j')
                  const isUp =
                    e.key === 'ArrowUp' ||
                    (e.ctrlKey && !e.metaKey && !e.altKey && e.key.toLowerCase() === 'k')
                  if (isDown) {
                    e.preventDefault()
                    keyboardNavRef.current = true
                    lastPointerRef.current = null
                    setSelectedIdx((i) => (i + 1) % Math.max(1, filteredOptions.length))
                  } else if (isUp) {
                    e.preventDefault()
                    keyboardNavRef.current = true
                    lastPointerRef.current = null
                    setSelectedIdx(
                      (i) => (i - 1 + Math.max(1, filteredOptions.length)) % Math.max(1, filteredOptions.length),
                    )
                  } else if (e.key === 'Enter') {
                    e.preventDefault()
                    const hit = filteredOptions[clampedIdx]
                    if (hit) void sendReply(hit.value, false)
                  }
                }}
                placeholder={prompt.placeholder || `筛选选项（${ctrlJ} / ${ctrlK} 移动，Enter 选中）…`}
                className="min-w-0 flex-1 bg-transparent text-xs outline-none"
              />
            </div>

            <div
              ref={listRef}
              role="listbox"
              aria-label={prompt.title}
              className="scrollbar-sleek flex max-h-[min(260px,45dvh)] flex-col gap-0.5 overflow-y-auto"
            >
              {filteredOptions.length === 0 ? (
                <div className="py-6 text-center text-xs text-muted-foreground">没有匹配选项</div>
              ) : (
                filteredOptions.map((opt, idx) => {
                  const active = idx === clampedIdx
                  return (
                    <button
                      key={opt.value}
                      type="button"
                      role="option"
                      aria-selected={active}
                      data-sel={active ? '1' : undefined}
                      onMouseMove={(e) => {
                        const prev = lastPointerRef.current
                        if (!prev) {
                          lastPointerRef.current = { x: e.clientX, y: e.clientY }
                          if (keyboardNavRef.current) return
                        } else if (
                          Math.abs(e.clientX - prev.x) < 2 &&
                          Math.abs(e.clientY - prev.y) < 2
                        ) {
                          return
                        } else {
                          lastPointerRef.current = { x: e.clientX, y: e.clientY }
                          keyboardNavRef.current = false
                        }
                        setSelectedIdx(idx)
                      }}
                      onClick={() => void sendReply(opt.value, false)}
                      className={cn(
                        'flex flex-col items-start rounded-[10px] px-3 py-2 text-left transition-colors',
                        active
                          ? 'bg-accent text-accent-foreground ring-1 ring-border/75 dark:bg-white/[0.11] dark:ring-white/[0.14]'
                          : 'text-foreground hover:bg-foreground/[0.04]',
                      )}
                    >
                      <span className="text-[13px] font-medium">{opt.label}</span>
                      {opt.desc && (
                        <span className="text-[11px] text-muted-foreground">{opt.desc}</span>
                      )}
                    </button>
                  )
                })
              )}
            </div>

            <DialogFooter>
              <Button
                type="button"
                variant="ghost"
                disabled={submitting}
                onClick={() => void sendReply('', true)}
              >
                取消
              </Button>
              <Button
                type="button"
                disabled={submitting || !filteredOptions[clampedIdx]}
                onClick={() => {
                  const hit = filteredOptions[clampedIdx]
                  if (hit) void sendReply(hit.value, false)
                }}
              >
                <Check className="size-3.5" />
                确认
              </Button>
            </DialogFooter>
          </div>
        )}
      </DialogContent>
    </Dialog>
  )
}
