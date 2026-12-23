import { useEffect, useState } from 'react'
import { CheckCircle2, ChevronRight, RefreshCw } from 'lucide-react'
import { toast } from 'sonner'
import { BrandMark } from '@/components/BrandMark'
import { SettingRow } from '@/components/settings/SettingRow'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Switch } from '@/components/ui/switch'
import { kConfigGet, kConfigSet, kHostInfo, type HostStatusResp } from '@/lib/api'
import { useRosterCtx } from '@/lib/roster-context'
import { cn } from '@/lib/utils'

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
  const { roster, refresh } = useRosterCtx()
  const current = roster?.version
  const totalNodes = (roster?.nodes || []).length
  const offlineNodes = (roster?.unreachable_nodes || []).length
  const onlineNodes = Math.max(0, totalNodes - offlineNodes)
  const [hostInfo, setHostInfo] = useState<HostStatusResp | null>(null)
  const [checking, setChecking] = useState(false)

  const check = async () => {
    setChecking(true)
    try {
      setHostInfo(await kHostInfo())
      refresh()
    } catch (e) {
      toast.error('刷新状态失败', { description: (e as Error).message })
    } finally {
      setChecking(false)
    }
  }

  useEffect(() => {
    let alive = true
    kHostInfo()
      .then((info) => {
        if (alive) setHostInfo(info)
      })
      .catch(() => {})
    return () => {
      alive = false
    }
  }, [])

  const displayVersion = hostInfo?.version || current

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
                {displayVersion ? `v${displayVersion.replace(/^v/, '')}` : '—'}
              </span>
            </div>
            <div className="mt-0.5 text-[11.5px] text-muted-foreground">
              {totalNodes > 0 ? `${onlineNodes}/${totalNodes} 台机器在线` : '本机工作台服务'} · Rust + libghostty-vt 底座
            </div>
          </div>
        </div>
        <Button variant="outline" size="sm" onClick={check} disabled={checking} className="shrink-0">
          <RefreshCw className={cn('size-3.5', checking && 'animate-spin')} />
          {checking ? '刷新中…' : '刷新状态'}
        </Button>
      </div>

      {hostInfo?.ok && (
        <div className="flex items-center gap-2 rounded-xl border border-border/55 bg-foreground/[0.02] px-3 py-2 text-xs text-muted-foreground dark:border-white/[0.06]">
          <CheckCircle2 className="size-3.5 shrink-0 text-[var(--ok)]" />
          <span>
            主机 <span className="font-mono text-foreground">{hostInfo.label || hostInfo.host_id}</span> · 活跃终端{' '}
            <span className="font-mono text-foreground">{hostInfo.blocks ?? 0}</span> · 运行正常
          </span>
        </div>
      )}
    </div>
  )
}

function AdvancedSection() {
  const [open, setOpen] = useState(false)
  const [proxy, setProxy] = useState('')
  const [savingProxy, setSavingProxy] = useState(false)

  useEffect(() => {
    if (!open) return
    kConfigGet()
      .then((r) => setProxy(r.config?.upgrade_proxy || ''))
      .catch(() => {})
  }, [open])

  const saveProxy = async () => {
    setSavingProxy(true)
    try {
      await kConfigSet({ upgrade_proxy: proxy.trim() })
      toast('已保存代理配置')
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
        <span>代理配置</span>
        <ChevronRight className={cn('size-3.5 transition-transform duration-150', open && 'rotate-90')} />
      </button>
      {open && (
        <div className="flex flex-col gap-3 border-t border-border/50 px-3.5 py-3 dark:border-white/[0.06]">
          <div className="flex items-center gap-2">
            <Input
              value={proxy}
              onChange={(e) => setProxy(e.target.value)}
              placeholder="HTTP(S) 代理地址（可选）"
              className="h-8 flex-1 font-mono text-xs"
            />
            <Button size="sm" variant="outline" disabled={savingProxy} onClick={() => void saveProxy()}>
              {savingProxy ? '保存中…' : '保存'}
            </Button>
          </div>
        </div>
      )}
    </div>
  )
}
