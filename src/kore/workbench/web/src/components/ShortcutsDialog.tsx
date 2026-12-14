import { Keyboard } from 'lucide-react'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'

interface ShortcutRow {
  label: string
  keys: string[][]
}

interface ShortcutSection {
  title: string
  rows: ShortcutRow[]
}

function isMacPlatform(): boolean {
  if (typeof navigator === 'undefined') return true
  return /Mac|iPhone|iPad|iPod/i.test(navigator.platform || navigator.userAgent)
}

function KeyCap({ children }: { children: string }) {
  return (
    <kbd className="inline-flex h-5.5 min-w-5.5 items-center justify-center rounded-md border border-border/75 bg-foreground/[0.05] px-1.5 font-mono text-[10.5px] font-medium leading-none text-foreground/90 dark:border-white/[0.1] dark:bg-white/[0.08]">
      {children}
    </kbd>
  )
}

function KeyCombo({ combo }: { combo: string[] }) {
  return (
    <span className="inline-flex items-center gap-0.5">
      {combo.map((k, idx) => (
        <KeyCap key={`${k}-${idx}`}>{k}</KeyCap>
      ))}
    </span>
  )
}

export function ShortcutsDialog({
  open,
  onOpenChange,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
}) {
  const mod = isMacPlatform() ? '⌘' : 'Ctrl'
  const shift = isMacPlatform() ? '⇧' : 'Shift'

  const sections: ShortcutSection[] = [
    {
      title: '工作台与面板',
      rows: [
        { label: '命令面板', keys: [[mod, 'K']] },
        { label: '快捷键说明', keys: [[mod, '/'], ['?']] },
        { label: '切换左侧会话栏', keys: [[mod, 'B']] },
      ],
    },
    {
      title: '工作区与面板',
      rows: [
        { label: '切换到第 1–9 个工作区', keys: [['Alt', '1–9']] },
        { label: '上一个 / 下一个工作区', keys: [[mod, shift, '['], [mod, shift, ']']] },
        { label: '关闭当前面板', keys: [['Alt', 'W']] },
        { label: '切换对话 / 终端视图', keys: [[mod, shift, 'M']] },
      ],
    },
    {
      title: '对话输入与导航',
      rows: [
        { label: '发送消息（运行中则加入队列）', keys: [['Enter']] },
        { label: '运行中立即插话发送 (Steer)', keys: [[mod, 'Enter']] },
        { label: '换行', keys: [[shift, 'Enter']] },
        { label: '引用工作区文件', keys: [['@']] },
        { label: '在本会话中搜索', keys: [[mod, 'F']] },
        { label: '回溯最近发送的历史消息', keys: [['↑'], ['↓']] },
        { label: '取消弹层 / 关闭弹窗', keys: [['Esc']] },
      ],
    },
  ]

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="gap-0 overflow-hidden p-0 sm:max-w-[560px]">
        <DialogHeader className="border-b px-5 py-4">
          <DialogTitle className="flex items-center gap-2 text-[15px]">
            <Keyboard className="size-4 text-muted-foreground" />
            <span>快捷键说明</span>
          </DialogTitle>
          <DialogDescription className="text-xs">
            键盘优先的工作台导航与会话操作（在终端或输入框内会自动保护输入焦点）
          </DialogDescription>
        </DialogHeader>

        <div className="scrollbar-sleek grid max-h-[66vh] grid-cols-1 gap-x-6 gap-y-5 overflow-y-auto px-5 py-4 sm:grid-cols-2">
          {sections.map((section) => (
            <section
              key={section.title}
              className={section.title === '对话输入与导航' ? 'sm:col-span-2' : undefined}
            >
              <h3 className="mb-2 text-[11px] font-medium tracking-wide text-muted-foreground">
                {section.title}
              </h3>
              <div className="flex flex-col divide-y divide-border/50">
                {section.rows.map((row) => (
                  <div
                    key={row.label}
                    className="flex min-h-8 items-center justify-between gap-3 py-1.5"
                  >
                    <span className="text-xs text-foreground/90">{row.label}</span>
                    <span className="flex shrink-0 items-center gap-1.5">
                      {row.keys.map((combo, idx) => (
                        <span key={idx} className="inline-flex items-center gap-1.5">
                          {idx > 0 && (
                            <span className="text-[10px] text-muted-foreground/70">/</span>
                          )}
                          <KeyCombo combo={combo} />
                        </span>
                      ))}
                    </span>
                  </div>
                ))}
              </div>
            </section>
          ))}
        </div>

        <div className="flex items-center justify-between border-t border-border/60 bg-foreground/[0.02] px-5 py-2.5 text-[11px] text-muted-foreground dark:border-white/[0.07] dark:bg-white/[0.02]">
          <span>在非输入区域按 ? 或 {mod}/ 可随时呼出</span>
          <span className="inline-flex items-center gap-1">
            <KeyCap>Esc</KeyCap>
            <span>关闭</span>
          </span>
        </div>
      </DialogContent>
    </Dialog>
  )
}
