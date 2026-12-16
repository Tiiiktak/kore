// REX-45: Ask Before Closing Busy Work confirmation card listing busy/blocked/unread
// processes with click-to-jump and undo-close grace note.

import { AlertTriangle, ArrowUpRight } from 'lucide-react'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import type { BusyCloseItem } from '@/lib/activity'
import { formatChordForDisplay, formatCommandShortcut } from '@/lib/keybindings'
import { rexTermSettings } from '@/lib/rex-term-bridge'
import { ProgramIcon } from './ProgramIcon'

const STATE_LABEL_MAP: Record<BusyCloseItem['state'], { text: string; cls: string }> = {
  blocked: { text: '阻塞待确认', cls: 'bg-[var(--st-waiting-bg)] text-[var(--st-waiting)]' },
  error: { text: '运行异常', cls: 'bg-[var(--st-dead-bg)] text-[var(--st-dead)]' },
  working: { text: '正在运行', cls: 'bg-[var(--st-busy-bg)] text-[var(--st-busy)]' },
  done: { text: '刚完成', cls: 'bg-[var(--st-done-bg)] text-[var(--st-done)]' },
  idle: { text: '空闲', cls: 'bg-foreground/[0.06] text-muted-foreground' },
  unread: { text: '未读', cls: 'bg-[var(--st-done-bg)] text-[var(--st-done)]' },
}

export function BusyCloseDialog({
  open,
  title,
  items,
  onCancel,
  onConfirmClose,
  onJumpToItem,
}: {
  open: boolean
  title: string
  items: BusyCloseItem[]
  onCancel: () => void
  onConfirmClose: () => void
  onJumpToItem: (item: BusyCloseItem) => void
}) {
  const graceSecs = rexTermSettings.undoableForSecsGet()
  const undoShortcut = formatCommandShortcut('pane.undo_close') || formatChordForDisplay('mod+shift+t')

  return (
    <Dialog
      open={open}
      onOpenChange={(v) => {
        if (!v) {
          onCancel()
          window.dispatchEvent(new CustomEvent('kore:restore-terminal-focus'))
        }
      }}
    >
      <DialogContent className="z-50 max-w-[calc(100vw-16px)] sm:max-w-[min(440px,calc(100vw-16px))]">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2 text-[15px]">
            <AlertTriangle className="size-4 text-[var(--warn)]" />
            <span>{title}</span>
          </DialogTitle>
          <DialogDescription className="text-xs leading-relaxed">
            以下进程当前处于活跃、阻塞或未读状态。点击条目可直接跳转查看。
            {graceSecs > 0
              ? ` 关闭后进程将在服务端保留 ${graceSecs}s（可按 ${undoShortcut} 撤销关闭）。`
              : ''}
          </DialogDescription>
        </DialogHeader>

        <div className="scrollbar-sleek flex max-h-[240px] flex-col gap-1.5 overflow-y-auto py-1">
          {items.map((item) => {
            const st = STATE_LABEL_MAP[item.state] || STATE_LABEL_MAP.working
            return (
              <button
                key={item.sessionKey}
                type="button"
                onClick={() => onJumpToItem(item)}
                className="group flex items-center gap-2.5 rounded-[11px] border border-border/65 bg-foreground/[0.025] px-3 py-2 text-left transition-colors hover:bg-accent/60"
              >
                <ProgramIcon program={item.app || item.name} size="sm" />
                <div className="min-w-0 flex-1">
                  <div className="flex items-center gap-1.5">
                    <span className="truncate text-[13px] font-medium text-foreground">
                      {item.label}
                    </span>
                    <span className={`shrink-0 rounded-full px-1.5 py-0.5 text-[10px] font-medium ${st.cls}`}>
                      {st.text}
                    </span>
                  </div>
                  {item.summary && (
                    <div className="truncate text-[11px] text-muted-foreground">
                      {item.summary}
                    </div>
                  )}
                </div>
                <ArrowUpRight className="size-3.5 shrink-0 text-muted-foreground/60 transition-transform group-hover:translate-x-0.5 group-hover:-translate-y-0.5 group-hover:text-foreground" />
              </button>
            )
          })}
        </div>

        <DialogFooter>
          <Button variant="ghost" onClick={onCancel}>
            保留打开
          </Button>
          <Button variant="destructive" onClick={onConfirmClose}>
            仍然关闭
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
