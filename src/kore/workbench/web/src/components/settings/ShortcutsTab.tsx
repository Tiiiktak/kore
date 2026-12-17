import { useEffect, useMemo, useState } from 'react'
import { RotateCcw, Search, X } from 'lucide-react'
import { toast } from 'sonner'
import { Button } from '@/components/ui/button'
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

export function ShortcutsTab({ active = true }: { active?: boolean }) {
  const kb = useKeybindings()
  const [filter, setFilter] = useState('')
  const [recordingId, setRecordingId] = useState<string | null>(null)
  const activeRecordingId = active ? recordingId : null

  const leaderRaw = keybindingsStore.getBindingForCommand('hosts.open')
  const leaderFirstStep = leaderRaw ? leaderRaw.split('>')[0] : ''
  const leaderPrefix = formatChordForDisplay(
    leaderFirstStep || (isMacPlatform() ? 'ctrl+b' : 'ctrl+shift+b'),
  )
  const modEnterHint = formatChordForDisplay('mod+enter')

  // Inline keystroke recorder — capture phase + stopImmediatePropagation prevents Esc from closing SettingsDialog
  useEffect(() => {
    if (!activeRecordingId) return
    const onKey = (e: KeyboardEvent) => {
      e.preventDefault()
      e.stopPropagation()
      e.stopImmediatePropagation()
      if (e.repeat) return
      if (e.key === 'Escape' && !e.metaKey && !e.ctrlKey && !e.altKey) {
        setRecordingId(null)
        return
      }
      if (e.key === 'Backspace' && !e.metaKey && !e.ctrlKey && !e.altKey) {
        keybindingsStore.unbindCommand(activeRecordingId)
        toast('已取消该命令的快捷键绑定')
        setRecordingId(null)
        return
      }
      if (!e.metaKey && !e.ctrlKey && !e.altKey && (e.key === 'Enter' || e.key === ' ')) {
        toast.error('请搭配修饰键（Ctrl / Alt / Cmd）设置全局快捷键')
        return
      }
      const chords = eventToChords(e)
      if (!chords) return
      keybindingsStore.setUserBinding(activeRecordingId, chords.logical)
      toast.success('快捷键已更新', { description: formatChordForDisplay(chords.logical) })
      setRecordingId(null)
    }
    window.addEventListener('keydown', onKey, true)
    return () => window.removeEventListener('keydown', onKey, true)
  }, [activeRecordingId])

  const sections = useMemo(() => {
    void kb.version
    const resolved = keybindingsStore.listResolved()
    const q = filter.trim().toLowerCase()
    const filtered = q
      ? resolved.filter((r) => {
          const display = r.binding ? formatChordForDisplay(r.binding).toLowerCase() : ''
          return `${r.def.label} ${r.def.id} ${r.def.category} ${r.binding} ${display}`
            .toLowerCase()
            .includes(q)
        })
      : resolved
    const map = new Map<string, ResolvedBinding[]>()
    for (const r of filtered) {
      const arr = map.get(r.def.category) || []
      arr.push(r)
      map.set(r.def.category, arr)
    }
    return Array.from(map.entries()).map(([title, rows]) => ({ title, rows }))
  }, [kb.version, filter])

  const customCount = Object.keys(kb.userOverrides).length

  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-start justify-between gap-2">
        <div className="min-w-0 flex-1">
          <div className="text-[13.5px] font-medium text-foreground">交互式快捷键管理</div>
          <p className="mt-0.5 text-xs leading-relaxed text-muted-foreground">
            三层优先级（默认 &lt; 服务端 &lt; 用户自定义）· 点击任意键帽即可原地录键改绑，按{' '}
            <code className="rounded bg-muted px-1 py-0.5 font-mono text-[10.5px]">Backspace</code>{' '}
            清除绑定，或在命令面板中按 {modEnterHint} 快速改键。
          </p>
        </div>
        {customCount > 0 && (
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-7.5 gap-1 rounded-full text-xs"
            onClick={() => {
              keybindingsStore.resetAllUserBindings()
              setRecordingId(null)
              toast('已恢复全部默认快捷键')
            }}
          >
            <RotateCcw className="size-3" />
            <span>恢复全部默认 ({customCount})</span>
          </Button>
        )}
      </div>

      {/* Search bar */}
      <div className="flex h-8.5 items-center gap-2 rounded-xl border border-border/70 bg-foreground/[0.03] px-3 focus-within:ring-2 focus-within:ring-ring">
        <Search className="size-3.5 shrink-0 text-muted-foreground" />
        <input
          value={filter}
          onChange={(e) => setFilter(e.target.value)}
          aria-label="搜索命令或快捷键"
          placeholder="搜索命令名称、分类或键位（如 分屏、命令面板、mod+k）…"
          className="min-w-0 flex-1 bg-transparent text-xs text-foreground placeholder:text-muted-foreground/70 focus-visible:outline-none"
        />
        {filter && (
          <button
            type="button"
            aria-label="清空搜索"
            onClick={() => setFilter('')}
            className="text-muted-foreground hover:text-foreground flex size-5 items-center justify-center rounded-full"
          >
            <X className="size-3" />
          </button>
        )}
      </div>

      {/* Grouped interactive list */}
      {sections.length === 0 ? (
        <div className="rounded-xl border border-dashed border-border/70 px-4 py-6 text-center text-xs text-muted-foreground">
          未找到匹配「{filter}」的快捷键命令
        </div>
      ) : (
        <div className="flex flex-col gap-4">
          {sections.map((section) => (
            <section key={section.title} className="flex flex-col gap-1.5">
              <h3 className="text-[11px] font-semibold tracking-wide text-muted-foreground">
                {section.title}
              </h3>
              <div className="divide-y divide-border/50 rounded-xl border border-border/60 bg-foreground/[0.015] px-3 dark:border-white/[0.07] dark:bg-white/[0.02]">
                {section.rows.map((row) => {
                  const isRec = activeRecordingId === row.def.id
                  return (
                    <div
                      key={row.def.id}
                      className="flex min-h-9 items-center justify-between gap-3 py-1.5"
                    >
                      <div className="min-w-0 flex-1">
                        <div className="flex items-center gap-1.5">
                          <span className="truncate text-xs text-foreground/95">{row.def.label}</span>
                          {row.source !== 'default' && (
                            <span className="shrink-0 rounded-full bg-[var(--claude)]/12 px-1.5 py-0.5 text-[10px] font-medium text-[var(--claude)]">
                              {row.source === 'user' ? '自定义' : '服务端'}
                            </span>
                          )}
                        </div>
                      </div>
                      <div className="flex shrink-0 items-center gap-1">
                        <button
                          type="button"
                          onClick={() => setRecordingId(isRec ? null : row.def.id)}
                          aria-label={`修改「${row.def.label}」快捷键`}
                          title="点击录键改绑（Backspace 清除，Esc 取消）"
                          className={cn(
                            'inline-flex min-h-[28px] items-center gap-1 rounded-md px-1.5 py-0.5 transition-colors hover:bg-foreground/[0.07] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring',
                            isRec && 'bg-[var(--claude)]/12 ring-1 ring-[var(--claude)]',
                          )}
                        >
                          {isRec ? (
                            <span className="px-1 font-mono text-[10.5px] font-medium text-[var(--claude)]">
                              请按键… (Esc 取消)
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
                            onClick={() => {
                              keybindingsStore.resetUserBinding(row.def.id)
                              toast('已恢复默认快捷键', { description: row.def.label })
                            }}
                            aria-label={`恢复「${row.def.label}」默认快捷键`}
                            title="恢复默认"
                            className="text-muted-foreground hover:text-foreground flex size-6 items-center justify-center rounded-md hover:bg-foreground/[0.06] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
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
      )}

      {/* Compact key-mode tips */}
      <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-border/55 bg-foreground/[0.02] px-3 py-2 text-[11px] text-muted-foreground dark:border-white/[0.06]">
        <span>
          按住 <KeyCap>{formatChordForDisplay('alt')}</KeyCap> 浮现工作区 1–9 键帽 · 按{' '}
          <KeyCap>{leaderPrefix}</KeyCap> 呼出 Which-Key 多键和弦
        </span>
      </div>
    </div>
  )
}
