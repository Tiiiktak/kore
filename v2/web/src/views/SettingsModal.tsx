import { useEffect, useState } from 'react'
import { Cloud, Database, Download, Keyboard, Moon, Sliders, Sun, Terminal, Trash2, Volume2, X } from 'lucide-react'
import { toast } from 'sonner'
import { appStore, useAppStore } from '@/core/store'
import type { BeforeInstallPromptEvent } from '@/views/viewUtils'

const FONT_FAMILIES = [
  { label: 'Geist Mono / System', value: '"Geist Mono", ui-monospace, SFMono-Regular, Menlo, monospace' },
  { label: 'JetBrains Mono', value: '"JetBrains Mono", ui-monospace, SFMono-Regular, monospace' },
  { label: 'SF Mono / Menlo', value: '"SF Mono", Menlo, Monaco, Consolas, monospace' },
  { label: 'Fira Code', value: '"Fira Code", ui-monospace, monospace' },
]

const SHORTCUTS = [
  { keys: '⌘K / Ctrl+K', desc: '命令面板与会话跳转' },
  { keys: '⌘\\', desc: '向右分屏新建终端' },
  { keys: '⌘⇧\\', desc: '向下分屏新建终端' },
  { keys: '⌘F', desc: '当前终端内容搜索' },
  { keys: '⌘B', desc: '展开 / 折叠侧边栏' },
  { keys: 'Alt + ← / →', desc: '工作区历史后退 / 前进' },
]

export function SettingsModal({
  open,
  onClose,
  installPrompt,
  onInstallPwa,
}: {
  open: boolean
  onClose: () => void
  installPrompt: BeforeInstallPromptEvent | null
  onInstallPwa: () => void
}) {
  const { prefs, roster, cloudSyncRev, profiles, activeProfileId, workspaces } = useAppStore()
  const [confirmClear, setConfirmClear] = useState(false)
  const [clearing, setClearing] = useState(false)

  useEffect(() => {
    if (!open) return
    const onKey = (e: KeyboardEvent) => { if (e.key === 'Escape') onClose() }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [open, onClose])

  if (!open) return null
  const nodes = roster?.nodes ?? []
  const activeProfile = profiles.find((p) => p.id === activeProfileId)

  async function handleClearCache() {
    setClearing(true)
    try {
      await appStore.resetLocalCache()
      setConfirmClear(false)
      toast.success('本地 IndexedDB 缓存已清理')
    } finally { setClearing(false) }
  }

  return (
    <div className="fixed inset-0 z-50 bg-black/60 backdrop-blur-xs flex items-center justify-center p-3 sm:p-4" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div className="w-full max-w-xl max-h-[88dvh] rounded-2xl border border-[var(--border)] bg-[var(--bg-elevated)] text-[var(--text)] shadow-2xl flex flex-col overflow-hidden">
        <div className="px-4 py-3 border-b border-[var(--border)] flex items-center justify-between">
          <div className="font-semibold text-sm flex items-center gap-2"><Sliders className="w-4 h-4 text-[var(--brand)]" /> 应用设置</div>
          <button type="button" onClick={onClose} className="p-1.5 rounded-lg text-[var(--text-muted)] hover:text-[var(--text)] hover:bg-[var(--bg-hover)] cursor-pointer"><X className="w-4 h-4" /></button>
        </div>

        <div className="flex-1 overflow-y-auto p-4 space-y-5 text-xs">
          <section className="space-y-2">
            <div className="text-[11px] font-semibold uppercase tracking-wider text-[var(--text-muted)]">外观主题</div>
            <div className="grid grid-cols-2 gap-2.5">
              {([
                { id: 'dark', title: 'Dark Onyx', sub: '深邃黑曜石（默认）', Icon: Moon },
                { id: 'light', title: 'Light Paper', sub: '柔和纸面浅色', Icon: Sun },
              ] as const).map(({ id, title, sub, Icon }) => (
                <button
                  key={id}
                  type="button"
                  onClick={() => appStore.setPrefs({ theme: id })}
                  className={`rounded-xl border p-3 text-left flex items-center gap-2.5 transition cursor-pointer ${
                    prefs.theme === id ? 'border-[var(--brand)] bg-[var(--brand)]/10' : 'border-[var(--border)] bg-[var(--bg-canvas)] hover:bg-[var(--bg-hover)]'
                  }`}
                >
                  <Icon className="w-4 h-4 text-[var(--brand)] shrink-0" />
                  <div>
                    <div className="font-medium">{title}</div>
                    <div className="text-[11px] text-[var(--text-muted)]">{sub}</div>
                  </div>
                </button>
              ))}
            </div>
          </section>

          <section className="space-y-3 rounded-xl border border-[var(--border)] bg-[var(--bg-canvas)] p-3.5">
            <div className="text-[11px] font-semibold uppercase tracking-wider text-[var(--text-muted)] flex items-center gap-1.5">
              <Terminal className="w-3.5 h-3.5 text-[var(--brand)]" /> 终端偏好
            </div>
            <div className="space-y-1">
              <div className="flex justify-between"><span>字体大小</span><span className="font-mono text-[var(--brand)]">{prefs.fontSize}px</span></div>
              <input type="range" min={11} max={20} step={1} value={prefs.fontSize} onChange={(e) => appStore.setPrefs({ fontSize: Number(e.target.value) })} className="w-full accent-[var(--brand)] cursor-pointer" />
            </div>
            <div className="space-y-1">
              <label className="block text-[var(--text-muted)]">终端字体</label>
              <select
                value={FONT_FAMILIES.some((f) => f.value === prefs.fontFamily) ? prefs.fontFamily : FONT_FAMILIES[0].value}
                onChange={(e) => appStore.setPrefs({ fontFamily: e.target.value })}
                className="w-full h-8 rounded-lg border border-[var(--border)] bg-[var(--bg-elevated)] px-2.5 text-xs outline-none focus:border-[var(--brand)]"
              >
                {FONT_FAMILIES.map((f) => <option key={f.label} value={f.value}>{f.label}</option>)}
              </select>
            </div>
            <label className="flex items-center justify-between pt-1 cursor-pointer">
              <div>
                <div className="font-medium">移动端默认自动折行 (Reflow)</div>
                <div className="text-[11px] text-[var(--text-muted)]">窄屏设备自适应列宽，避免横向滚动</div>
              </div>
              <input type="checkbox" checked={prefs.mobileReflow} onChange={(e) => appStore.setPrefs({ mobileReflow: e.target.checked })} className="w-4 h-4 accent-[var(--brand)]" />
            </label>
            <label className="flex items-center justify-between pt-2 border-t border-[var(--border)] cursor-pointer">
              <div className="flex items-center gap-2">
                <Volume2 className="w-3.5 h-3.5 text-[var(--text-muted)]" />
                <div>
                  <div className="font-medium">声音提示</div>
                  <div className="text-[11px] text-[var(--text-muted)]">Agent 等待确认或完成时提示</div>
                </div>
              </div>
              <input type="checkbox" checked={prefs.soundEnabled} onChange={(e) => appStore.setPrefs({ soundEnabled: e.target.checked })} className="w-4 h-4 accent-[var(--brand)]" />
            </label>
          </section>

          <section className="space-y-2 rounded-xl border border-[var(--border)] bg-[var(--bg-canvas)] p-3.5">
            <div className="text-[11px] font-semibold uppercase tracking-wider text-[var(--text-muted)]">新建终端默认值</div>
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
              <div>
                <label className="block text-[11px] text-[var(--text-muted)] mb-1">默认目标主机</label>
                <select value={prefs.defaultNodeIp} onChange={(e) => appStore.setPrefs({ defaultNodeIp: e.target.value })} className="w-full h-8 rounded-lg border border-[var(--border)] bg-[var(--bg-elevated)] px-2 text-xs outline-none">
                  <option value="">自动（主节点）</option>
                  {nodes.map((n) => <option key={n.node_ip} value={n.node_ip}>{appStore.nodeLabel(n.node_ip)} ({n.node_ip})</option>)}
                </select>
              </div>
              <div>
                <label className="block text-[11px] text-[var(--text-muted)] mb-1">默认工作目录</label>
                <input type="text" value={prefs.defaultCwd} onChange={(e) => appStore.setPrefs({ defaultCwd: e.target.value })} placeholder="~" className="w-full h-8 rounded-lg border border-[var(--border)] bg-[var(--bg-elevated)] px-2.5 text-xs font-mono outline-none focus:border-[var(--brand)]" />
              </div>
            </div>
          </section>

          <section className="space-y-2.5 rounded-xl border border-[var(--border)] bg-[var(--bg-canvas)] p-3.5">
            <div className="text-[11px] font-semibold uppercase tracking-wider text-[var(--text-muted)] flex items-center gap-1.5">
              <Cloud className="w-3.5 h-3.5 text-[var(--brand)]" /> 应用状态与云同步
            </div>
            <div className="grid grid-cols-2 gap-2 text-[11px]">
              <div className="rounded-lg border border-[var(--border)] bg-[var(--bg-elevated)] px-2.5 py-2">
                <div className="text-[var(--text-muted)]">云端同步版本</div>
                <div className="font-mono font-semibold text-xs mt-0.5 text-[var(--ok)]">Rev #{cloudSyncRev}</div>
              </div>
              <div className="rounded-lg border border-[var(--border)] bg-[var(--bg-elevated)] px-2.5 py-2">
                <div className="text-[var(--text-muted)] flex items-center gap-1"><Database className="w-3 h-3" /> IndexedDB 缓存</div>
                <div className="font-mono text-xs mt-0.5 truncate">{workspaces.length} 工作区 · {profiles.length} 配置</div>
              </div>
            </div>
            {activeProfile && <div className="text-[11px] text-[var(--text-muted)] font-mono truncate">当前：{activeProfile.name || activeProfile.baseUrl}</div>}
            <div className="flex flex-wrap items-center gap-2 pt-1">
              {installPrompt && (
                <button type="button" onClick={onInstallPwa} className="h-8 px-3 rounded-lg bg-[var(--brand)] text-white text-xs font-medium flex items-center gap-1.5 cursor-pointer">
                  <Download className="w-3.5 h-3.5" /> 安装为桌面 / 移动应用 (PWA)
                </button>
              )}
              {confirmClear ? (
                <div className="flex items-center gap-1.5">
                  <button type="button" disabled={clearing} onClick={() => void handleClearCache()} className="h-8 px-2.5 rounded-lg bg-[var(--bad)] text-white text-xs font-medium cursor-pointer">确认清除缓存</button>
                  <button type="button" onClick={() => setConfirmClear(false)} className="h-8 px-2.5 rounded-lg border border-[var(--border)] text-xs cursor-pointer">取消</button>
                </div>
              ) : (
                <button type="button" onClick={() => setConfirmClear(true)} className="h-8 px-3 rounded-lg border border-[var(--border)] hover:border-[var(--bad)]/50 hover:text-[var(--bad)] text-xs flex items-center gap-1.5 cursor-pointer">
                  <Trash2 className="w-3.5 h-3.5" /> 清除本地缓存
                </button>
              )}
            </div>
          </section>

          <section className="space-y-2">
            <div className="text-[11px] font-semibold uppercase tracking-wider text-[var(--text-muted)] flex items-center gap-1.5">
              <Keyboard className="w-3.5 h-3.5 text-[var(--brand)]" /> 快捷键速查
            </div>
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-1.5">
              {SHORTCUTS.map((s) => (
                <div key={s.keys} className="flex items-center justify-between rounded-lg border border-[var(--border)] bg-[var(--bg-canvas)] px-2.5 py-1.5">
                  <span className="text-[var(--text-muted)]">{s.desc}</span>
                  <kbd className="px-1.5 py-0.5 rounded bg-[var(--bg-elevated)] border border-[var(--border)] font-mono text-[10px]">{s.keys}</kbd>
                </div>
              ))}
            </div>
          </section>
        </div>
      </div>
    </div>
  )
}
