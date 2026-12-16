// REX-44: Interactive 3-Layer Shortcuts Dialog (Default < Server < User Override)
// with inline keystroke recorder, Key Sequences & Key Modes reference, and one-click reset.

import { useEffect, useMemo, useState } from 'react'
import { Keyboard, RotateCcw, Search } from 'lucide-react'
import { toast } from 'sonner'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import {
  eventToChords,
  formatChordForDisplay,
  isMacPlatform,
  keybindingsStore,
  useKeybindings,
  type ResolvedBinding,
} from '@/lib/keybindings'
import { cn } from '@/lib/utils'

function KeyCap({ children }: { children: string }) {
  return (
    <kbd className="inline-flex h-5.5 min-w-5.5 items-center justify-center rounded-md border border-border/75 bg-foreground/[0.05] px-1.5 font-mono text-[10.5px] font-medium leading-none text-foreground/90 dark:border-white/[0.1] dark:bg-white/[0.08]">
      {children}
    </kbd>
  )
}

export function ShortcutsDialog({
  open,
  onOpenChange,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
}) {
  const kb = useKeybindings()
  const [filter, setFilter] = useState('')
  const [recordingId, setRecordingId] = useState<string | null>(null)
  const modEnterHint = formatChordForDisplay('mod+enter')
  const leaderRaw = keybindingsStore.getBindingForCommand('hosts.open')
  const leaderFirstStep = leaderRaw ? leaderRaw.split('>')[0] : ''
  const leaderPrefix = formatChordForDisplay(
    leaderFirstStep || (isMacPlatform() ? 'ctrl+b' : 'ctrl+shift+b'),
  )

  useEffect(() => {
    if (!open) {
      setRecordingId(null)
      setFilter('')
    }
  }, [open])

  // Inline keystroke recorder for rebinding any command
  useEffect(() => {
    if (!recordingId) return
    const onKey = (e: KeyboardEvent) => {
      e.preventDefault()
      e.stopPropagation()
      if (e.repeat) return
      if (e.key === 'Escape' && !e.metaKey && !e.ctrlKey && !e.altKey) {
        setRecordingId(null)
        return
      }
      if (e.key === 'Backspace' && !e.metaKey && !e.ctrlKey && !e.altKey) {
        keybindingsStore.unbindCommand(recordingId)
        toast('已取消绑定')
        setRecordingId(null)
        return
      }
      if (!e.metaKey && !e.ctrlKey && !e.altKey && (e.key === 'Enter' || e.key === ' ')) {
        toast.error('请搭配修饰键（Ctrl / Alt / Cmd）设置全局快捷键')
        return
      }
      const chords = eventToChords(e)
      if (!chords) return
      keybindingsStore.setUserBinding(recordingId, chords.logical)
      toast.success('快捷键已更新', { description: formatChordForDisplay(chords.logical) })
      setRecordingId(null)
    }
    window.addEventListener('keydown', onKey, true)
    return () => window.removeEventListener('keydown', onKey, true)
  }, [recordingId])

  const sections = useMemo(() => {
    const resolved = keybindingsStore.listResolved()
    const q = filter.trim().toLowerCase()
    const filtered = q
      ? resolved.filter((r) =>
          `${r.def.label} ${r.def.id} ${r.def.category} ${r.binding}`.toLowerCase().includes(q),
        )
      : resolved
    const map = new Map<string, ResolvedBinding[]>()
    for (const r of filtered) {
      const arr = map.get(r.def.category) || []
      arr.push(r)
      map.set(r.def.category, arr)
    }
    return Array.from(map.entries()).map(([title, rows]) => ({ title, rows }))
  }, [kb.version, filter])

  const hasCustom = Object.keys(kb.userOverrides).length > 0

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="flex max-h-[90dvh] max-w-[calc(100vw-16px)] flex-col gap-0 overflow-hidden p-0 sm:max-w-[min(660px,calc(100vw-2rem))]">
        <DialogHeader className="shrink-0 border-b px-5 py-3.5 pr-11">
          <DialogTitle className="flex flex-wrap items-center justify-between gap-2 text-[15px]">
            <span className="flex items-center gap-2">
              <Keyboard className="size-4 text-muted-foreground" />
              <span>快捷键与按键模式</span>
            </span>
            {hasCustom && (
              <Button
                size="sm"
                variant="ghost"
                className="h-7 rounded-full text-xs text-muted-foreground"
                onClick={() => {
                  keybindingsStore.resetAllUserBindings()
                  toast('已恢复全部默认快捷键')
                }}
              >
                <RotateCcw className="size-3" />
                <span>恢复默认</span>
              </Button>
            )}
          </DialogTitle>
          <DialogDescription className="text-xs">
            三层优先级（默认 &lt; 服务端 &lt; 用户自定义）· 点击任意快捷键即可原地录键改绑，或在命令面板中按{' '}
            {modEnterHint} 改键
          </DialogDescription>
        </DialogHeader>

        <div className="shrink-0 border-b border-border/50 px-5 py-2">
          <div className="flex h-8 items-center gap-2 rounded-full bg-foreground/[0.04] px-3 focus-within:ring-2 focus-within:ring-ring">
            <Search className="size-3.5 shrink-0 text-muted-foreground" />
            <input
              value={filter}
              onChange={(e) => setFilter(e.target.value)}
              aria-label="搜索命令或快捷键"
              placeholder="搜索命令或快捷键…"
              className="min-w-0 flex-1 bg-transparent text-xs focus-visible:outline-none"
            />
          </div>
        </div>

        <div className="scrollbar-sleek grid min-h-0 flex-1 grid-cols-1 gap-x-6 gap-y-5 overflow-y-auto px-5 py-4 sm:grid-cols-2">
          {sections.map((section) => (
            <section key={section.title}>
              <h3 className="mb-2 text-[11px] font-medium tracking-wide text-muted-foreground">
                {section.title}
              </h3>
              <div className="flex flex-col divide-y divide-border/50">
                {section.rows.map((row) => {
                  const isRec = recordingId === row.def.id
                  return (
                    <div
                      key={row.def.id}
                      className="flex min-h-8.5 items-center justify-between gap-2 py-1.5"
                    >
                      <div className="min-w-0 flex-1">
                        <span className="block truncate text-xs text-foreground/90">
                          {row.def.label}
                        </span>
                        {row.source !== 'default' && (
                          <span className="text-[10px] text-[var(--claude)]">
                            {row.source === 'user' ? '自定义' : '服务端'}
                          </span>
                        )}
                      </div>
                      <div className="flex shrink-0 items-center gap-1">
                        <button
                          type="button"
                          onClick={() => setRecordingId(isRec ? null : row.def.id)}
                          aria-label={`修改「${row.def.label}」快捷键`}
                          title="点击录键改绑（Backspace 清除，Esc 取消）"
                          className={cn(
                            'inline-flex min-h-[28px] items-center gap-1 rounded-md px-1 py-0.5 transition-colors hover:bg-foreground/[0.07] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring',
                            isRec && 'ring-1 ring-[var(--claude)] bg-[var(--claude)]/10',
                          )}
                        >
                          {isRec ? (
                            <span className="px-1 font-mono text-[10.5px] font-medium text-[var(--claude)]">
                              请按键…
                            </span>
                          ) : row.binding ? (
                            <KeyCap>{formatChordForDisplay(row.binding)}</KeyCap>
                          ) : (
                            <span className="px-1 text-[10.5px] text-muted-foreground">未绑定</span>
                          )}
                        </button>
                        {row.source === 'user' && (
                          <button
                            type="button"
                            onClick={() => keybindingsStore.resetUserBinding(row.def.id)}
                            aria-label={`恢复「${row.def.label}」默认快捷键`}
                            title="恢复默认"
                            className="text-muted-foreground hover:text-foreground flex size-6 items-center justify-center rounded-md focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                          >
                            <RotateCcw className="size-3" />
                          </button>
                        )}
                      </div>
                    </div>
                  )
                })}
              </div>
            </section>
          ))}
        </div>

        <div className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-t border-border/60 bg-foreground/[0.02] px-5 py-2.5 text-[11px] text-muted-foreground dark:border-white/[0.07] dark:bg-white/[0.02]">
          <span>
            按住 <KeyCap>{formatChordForDisplay('alt')}</KeyCap> 浮现工作区 1–9 键帽 · 按{' '}
            <KeyCap>{leaderPrefix}</KeyCap> 呼出 Which-Key 多键和弦
          </span>
          <span className="inline-flex items-center gap-1">
            <KeyCap>Esc</KeyCap>
            <span>关闭</span>
          </span>
        </div>
      </DialogContent>
    </Dialog>
  )
}
