import { useState } from 'react'
import {
  ArrowDown,
  ArrowUp,
  Check,
  ListOrdered,
  Loader2,
  Pencil,
  Trash2,
  X,
  Zap,
} from 'lucide-react'
import type { QueuedMessageItem } from '@/lib/chat/events'
import { Hint } from '@/components/Hint'
import { cn } from '@/lib/utils'

export interface QueuedRunsDockProps {
  items: QueuedMessageItem[]
  writable: boolean
  busyActionId?: string | null
  onSteerItem: (itemId: string) => void
  onEditItem: (itemId: string, nextText: string) => void
  onMoveItem: (itemId: string, dir: 'up' | 'down') => void
  onDeleteItem: (itemId: string) => void
  onClearAll: () => void
}

export function QueuedRunsDock({
  items,
  writable,
  busyActionId = null,
  onSteerItem,
  onEditItem,
  onMoveItem,
  onDeleteItem,
  onClearAll,
}: QueuedRunsDockProps) {
  const [editingId, setEditingId] = useState<string | null>(null)
  const [editDraft, setEditDraft] = useState('')

  if (items.length === 0) return null

  const startEdit = (item: QueuedMessageItem) => {
    setEditingId(item.id)
    setEditDraft(item.text)
  }

  const commitEdit = (itemId: string) => {
    const clean = editDraft.trim()
    if (!clean) return
    onEditItem(itemId, clean)
    setEditingId(null)
    setEditDraft('')
  }

  return (
    <div className="rounded-2xl border border-chat-composer-border bg-chat-composer-surface/90 px-3 py-2 shadow-xs backdrop-blur-sm">
      <div className="mb-1.5 flex items-center justify-between gap-2 px-0.5">
        <div className="flex items-center gap-1.5 text-[11.5px] font-medium text-chat-foreground">
          <ListOrdered className="size-3.5 text-muted-foreground" />
          <span>待发送队列</span>
          <span className="rounded-full bg-foreground/[0.07] px-1.5 py-0.5 font-mono text-[10px] tabular-nums text-muted-foreground">
            {items.length}
          </span>
          <span className="hidden text-[11px] font-normal text-muted-foreground sm:inline">
            · 当前轮次完成后自动依次发出
          </span>
        </div>
        {writable && items.length > 1 && (
          <button
            type="button"
            onClick={onClearAll}
            className="rounded-full px-2 py-0.5 text-[11px] text-muted-foreground transition-colors hover:bg-accent hover:text-destructive"
          >
            清空
          </button>
        )}
      </div>

      <div className="flex flex-col gap-1">
        {items.map((item, idx) => {
          const isEditing = editingId === item.id
          const isDispatching = item.status === 'dispatching' || busyActionId === item.id
          const preview = item.text.replace(/\s+/g, ' ').trim()

          return (
            <div
              key={item.id}
              className={cn(
                'group/qrow flex items-start gap-2 rounded-xl border border-border/55 bg-background/55 px-2.5 py-1.5 text-xs transition-colors dark:border-white/[0.07] dark:bg-white/[0.03]',
                isDispatching && 'opacity-70',
              )}
            >
              <span className="mt-0.5 shrink-0 font-mono text-[10.5px] tabular-nums text-muted-foreground/80">
                #{idx + 1}
              </span>

              {isEditing ? (
                <div className="flex min-w-0 flex-1 items-center gap-1.5">
                  <input
                    value={editDraft}
                    onChange={(e) => setEditDraft(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' && !e.shiftKey) {
                        e.preventDefault()
                        commitEdit(item.id)
                      } else if (e.key === 'Escape') {
                        setEditingId(null)
                      }
                    }}
                    autoFocus
                    className="h-6.5 min-w-0 flex-1 rounded-lg border border-border/80 bg-background px-2 text-xs text-foreground outline-none focus:border-foreground/40"
                  />
                  <button
                    type="button"
                    onClick={() => commitEdit(item.id)}
                    aria-label="保存修改"
                    className="flex size-6 items-center justify-center rounded-full bg-foreground text-background hover:opacity-90"
                  >
                    <Check className="size-3" />
                  </button>
                  <button
                    type="button"
                    onClick={() => setEditingId(null)}
                    aria-label="取消编辑"
                    className="flex size-6 items-center justify-center rounded-full text-muted-foreground hover:bg-accent hover:text-foreground"
                  >
                    <X className="size-3" />
                  </button>
                </div>
              ) : (
                <>
                  <div
                    className="min-w-0 flex-1 truncate pt-0.5 text-chat-foreground"
                    title={item.text}
                  >
                    {preview}
                  </div>

                  {writable && (
                    <div className="flex shrink-0 items-center gap-0.5">
                      {isDispatching ? (
                        <Loader2 className="mx-1 size-3.5 animate-spin text-muted-foreground" />
                      ) : (
                        <>
                          <Hint label="立即插话发送">
                            <button
                              type="button"
                              onClick={() => onSteerItem(item.id)}
                              aria-label="立即发送"
                              className="inline-flex h-6 items-center gap-1 rounded-full bg-foreground/[0.08] px-2 text-[11px] font-medium text-foreground transition-colors hover:bg-foreground hover:text-background"
                            >
                              <Zap className="size-3" />
                              <span className="hidden sm:inline">立即发</span>
                            </button>
                          </Hint>
                          <Hint label="编辑">
                            <button
                              type="button"
                              onClick={() => startEdit(item)}
                              aria-label="编辑排队消息"
                              className="flex size-6 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
                            >
                              <Pencil className="size-3" />
                            </button>
                          </Hint>
                          {items.length > 1 && idx > 0 && (
                            <Hint label="上移">
                              <button
                                type="button"
                                onClick={() => onMoveItem(item.id, 'up')}
                                aria-label="上移"
                                className="flex size-6 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
                              >
                                <ArrowUp className="size-3" />
                              </button>
                            </Hint>
                          )}
                          {items.length > 1 && idx < items.length - 1 && (
                            <Hint label="下移">
                              <button
                                type="button"
                                onClick={() => onMoveItem(item.id, 'down')}
                                aria-label="下移"
                                className="flex size-6 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
                              >
                                <ArrowDown className="size-3" />
                              </button>
                            </Hint>
                          )}
                          <Hint label="移除">
                            <button
                              type="button"
                              onClick={() => onDeleteItem(item.id)}
                              aria-label="删除排队消息"
                              className="flex size-6 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-accent hover:text-destructive"
                            >
                              <Trash2 className="size-3" />
                            </button>
                          </Hint>
                        </>
                      )}
                    </div>
                  )}
                </>
              )}
            </div>
          )
        })}
      </div>
    </div>
  )
}
