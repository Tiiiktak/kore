import { useEffect, useState } from 'react'
import { AlertCircle, CheckCircle2, ChevronRight, Download, RefreshCw, Sparkles } from 'lucide-react'
import { toast } from 'sonner'
import { BrandMark } from '@/components/BrandMark'
import { ConfirmPopover } from '@/components/ConfirmPopover'
import { SettingRow } from '@/components/settings/SettingRow'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Switch } from '@/components/ui/switch'
import { kConfigGet, kConfigSet, kLatest, kNode, type LatestResp } from '@/lib/api'
import { useRosterCtx } from '@/lib/roster-context'
import { cn } from '@/lib/utils'

const SEMVER = /^v?\d+\.\d+\.\d+$/

/**
 * Version, upgrade check, rollback, upgrade proxy, and GPU metrics controls.
 * Embedded directly inside Settings → 系统 (no redundant standalone modal).
 */
export function SystemUpgradeSection({ open = true }: { open?: boolean }) {
  return (
    <div className="flex flex-col gap-3.5">
      <VersionSection />
      <AdvancedSection />
      <div className="rounded-2xl border border-border/55 bg-foreground/[0.015] px-3.5 py-3 dark:border-white/[0.07] dark:bg-white/[0.02]">
        <GpuMetricsSetting open={open} />
      </div>
    </div>
  )
}

export function GpuMetricsSetting({ open }: { open: boolean }) {
  const [on, setOn] = useState<boolean | null>(null)

  useEffect(() => {
    if (!open) return
    let alive = true
    kConfigGet()
      .then((r) => {
        if (alive) setOn(r.config?.sysinfo_gpu === '1')
      })
      .catch(() => {})
    return () => {
      alive = false
    }
  }, [open])

  const flip = async (v: boolean) => {
    setOn(v)
    try {
      await kConfigSet({ sysinfo_gpu: v ? '1' : '' })
    } catch (e) {
      setOn(!v)
      toast.error('保存失败', { description: (e as Error).message })
    }
  }

  return (
    <SettingRow
      label="GPU 指标采集"
      desc="在各机器上轮询 nvidia-smi；驱动异常的机器可能卡顿。此设置对所有设备生效。"
    >
      <Switch
        checked={!!on}
        disabled={on === null}
        onCheckedChange={flip}
        ariaLabel="GPU 指标采集"
      />
    </SettingRow>
  )
}

function VersionSection() {
  const { roster } = useRosterCtx()
  const current = roster?.version
  const totalNodes = (roster?.nodes || []).length
  const offlineNodes = (roster?.unreachable_nodes || []).length
  const onlineNodes = Math.max(0, totalNodes - offlineNodes)
  const [latest, setLatest] = useState<LatestResp | null>(null)
  const [checking, setChecking] = useState(false)

  const check = async () => {
    setChecking(true)
    try {
      setLatest(await kLatest(true))
    } catch (e) {
      toast.error('检查更新失败', { description: (e as Error).message })
    } finally {
      setChecking(false)
    }
  }
  const upgrade = async () => {
    await kNode('server', 'upgrade')
    toast('正在升级并重启板子', { description: '完成后会自动重连，版本号随后自动刷新' })
  }

  return (
    <div className="flex flex-col gap-2.5">
      {/* Hero version card */}
      <div className="flex items-center justify-between gap-3 rounded-2xl border border-border/65 bg-foreground/[0.025] p-3.5 dark:border-white/[0.08] dark:bg-white/[0.035]">
        <div className="flex min-w-0 items-center gap-3">
          <div className="flex size-10 shrink-0 items-center justify-center rounded-xl border border-border/60 bg-background/80 shadow-2xs dark:border-white/[0.08] dark:bg-black/40">
            <BrandMark className="size-5 text-foreground" />
          </div>
          <div className="min-w-0">
            <div className="flex items-center gap-2">
              <span className="text-[13.5px] font-semibold tracking-tight text-foreground">Kore</span>
              <span className="rounded-full border border-border/60 bg-foreground/[0.06] px-2 py-0.5 font-mono text-[11px] font-medium tabular-nums text-foreground/90 dark:border-white/[0.08] dark:bg-white/[0.08]">
                {current ? `v${current.replace(/^v/, '')}` : '—'}
              </span>
            </div>
            <div className="mt-0.5 text-[11.5px] text-muted-foreground">
              {totalNodes > 0 ? `${onlineNodes}/${totalNodes} 台机器在线` : '本机工作台服务'} · 升级不影响会话进程
            </div>
          </div>
        </div>
        <Button variant="outline" size="sm" onClick={check} disabled={checking} className="shrink-0">
          <RefreshCw className={cn('size-3.5', checking && 'animate-spin')} />
          {checking ? '检查中…' : '检查更新'}
        </Button>
      </div>

      {/* Latest status banner */}
      {latest &&
        (latest.ok ? (
          latest.outdated ? (
            <div className="flex items-center justify-between gap-3 rounded-xl border border-[var(--claude)]/30 bg-[var(--claude)]/[0.07] px-3.5 py-2.5">
              <div className="flex min-w-0 items-center gap-2 text-xs">
                <Sparkles className="size-3.5 shrink-0 text-[var(--claude)]" />
                <span className="truncate">
                  新版本 <span className="font-mono font-semibold text-[var(--claude)]">{latest.latest}</span> 可用
                </span>
              </div>
              <ConfirmPopover
                title={`升级到 ${latest.latest} 并重启？`}
                desc="拉取新版本并重启本机看板。页面会短暂断开并自动重连，会话进程不受影响。"
                confirmLabel="升级并重启"
                destructive={false}
                run={upgrade}
              >
                <Button size="sm" className="shrink-0">
                  <Download className="size-3.5" />
                  升级并重启
                </Button>
              </ConfirmPopover>
            </div>
          ) : (
            <div className="flex items-center gap-2 rounded-xl border border-border/55 bg-foreground/[0.02] px-3 py-2 text-xs text-muted-foreground dark:border-white/[0.06]">
              <CheckCircle2 className="size-3.5 shrink-0 text-[var(--ok)]" />
              <span>当前已是最新版本（{latest.latest}）</span>
            </div>
          )
        ) : (
          <div className="flex min-w-0 items-start gap-2 rounded-xl border border-[var(--bad)]/25 bg-[var(--bad)]/[0.06] px-3 py-2 text-xs text-[var(--bad)]">
            <AlertCircle className="mt-0.5 size-3.5 shrink-0" />
            <span className="min-w-0 flex-1 break-words [overflow-wrap:anywhere]">检查失败：{latest.error}</span>
          </div>
        ))}
    </div>
  )
}

function AdvancedSection() {
  const [open, setOpen] = useState(false)
  const [pin, setPin] = useState('')
  const [proxy, setProxy] = useState('')
  const [savingProxy, setSavingProxy] = useState(false)

  useEffect(() => {
    if (!open) return
    kConfigGet()
      .then((r) => setProxy(r.config?.upgrade_proxy || ''))
      .catch(() => {})
  }, [open])

  const install = async () => {
    const v = pin.trim()
    await kNode('server', 'upgrade', { version: v })
    toast(`正在安装 ${v} 并重启`, { description: '完成后会自动重连' })
  }
  const saveProxy = async () => {
    setSavingProxy(true)
    try {
      await kConfigSet({ upgrade_proxy: proxy.trim() })
      toast('已保存升级代理')
    } catch (e) {
      toast.error('保存失败', { description: (e as Error).message })
    } finally {
      setSavingProxy(false)
    }
  }

  return (
    <div className="rounded-2xl border border-border/55 bg-foreground/[0.015] dark:border-white/[0.07] dark:bg-white/[0.02]">
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        className="flex w-full items-center justify-between px-3.5 py-2.5 text-xs font-medium text-muted-foreground transition-colors hover:text-foreground"
      >
        <span>版本回滚与升级代理</span>
        <ChevronRight className={cn('size-3.5 transition-transform duration-150', open && 'rotate-90')} />
      </button>
      {open && (
        <div className="flex flex-col gap-3 border-t border-border/50 px-3.5 py-3 dark:border-white/[0.06]">
          <div className="flex flex-col gap-1.5">
            <span className="text-[11.5px] font-medium text-muted-foreground">指定版本安装 / 回滚</span>
            <div className="flex items-center gap-2">
              <Input
                value={pin}
                onChange={(e) => setPin(e.target.value)}
                placeholder="如 v0.7.1"
                spellCheck={false}
                className="h-8 flex-1 font-mono text-xs"
              />
              <ConfirmPopover
                title={`安装 ${pin.trim()} 并重启？`}
                desc="安装指定版本（可填写旧版本以回滚）并重启本机看板，页面会自动重连。"
                confirmLabel="安装并重启"
                run={install}
              >
                <Button variant="outline" size="sm" className="shrink-0" disabled={!SEMVER.test(pin.trim())}>
                  安装
                </Button>
              </ConfirmPopover>
            </div>
          </div>
          <div className="flex flex-col gap-1.5">
            <span className="text-[11.5px] font-medium text-muted-foreground">升级代理（访问 GitHub，留空为直连）</span>
            <div className="flex items-center gap-2">
              <Input
                value={proxy}
                onChange={(e) => setProxy(e.target.value)}
                placeholder="http://user:pass@host:port"
                spellCheck={false}
                autoComplete="off"
                className="h-8 flex-1 font-mono text-xs"
              />
              <Button variant="outline" size="sm" className="shrink-0" onClick={saveProxy} disabled={savingProxy}>
                {savingProxy ? '保存中…' : '保存'}
              </Button>
            </div>
          </div>
        </div>
      )}
    </div>
  )
}
