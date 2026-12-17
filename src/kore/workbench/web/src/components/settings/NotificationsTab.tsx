import { useEffect, useState } from 'react'
import { AlertCircle, Bell, BellOff, Play, Volume2 } from 'lucide-react'
import { toast } from 'sonner'
import { ServerNotifySettings } from '@/components/ServerNotifySettings'
import { SettingRow, SettingSection } from '@/components/settings/SettingRow'
import { Button } from '@/components/ui/button'
import { Switch } from '@/components/ui/switch'
import { useIsMobile } from '@/hooks/useIsMobile'
import {
  activityStore,
  ALL_NOTIFY_SOUNDS,
  triggerActivitySound,
  useActivityStore,
  type NotifiableState,
  type NotifySoundName,
  type ToastAnchor,
} from '@/lib/activity'
import {
  soundVolumeGet,
  soundVolumeSet,
  subscribeTermSettings,
} from '@/lib/term/settings'
import { cn } from '@/lib/utils'

const TOAST_ANCHORS: Array<{ id: ToastAnchor; label: string }> = [
  { id: 'top-left', label: '左上' },
  { id: 'top-center', label: '顶部居中' },
  { id: 'top-right', label: '右上' },
  { id: 'bottom-left', label: '左下' },
  { id: 'bottom-center', label: '底部居中' },
  { id: 'bottom-right', label: '右下' },
]

const MATRIX_STATES: Array<{ id: NotifiableState; label: string; desc: string }> = [
  { id: 'blocked', label: 'Blocked 阻塞', desc: '权限审批、提问或认证等待' },
  { id: 'error', label: 'Error 失败', desc: '进程异常退出或错误上报' },
  { id: 'done', label: 'Done 完成', desc: '任务或 Agent 回合结束' },
  { id: 'working', label: 'Working 运行', desc: '长任务执行中与进度更新' },
]

type BrowserPermState = NotificationPermission | 'insecure' | 'unsupported'

function readBrowserNotificationPerm(): BrowserPermState {
  if (typeof window === 'undefined' || !('Notification' in window)) return 'unsupported'
  if (!window.isSecureContext) return 'insecure'
  return Notification.permission
}

export function NotificationsTab() {
  const act = useActivityStore()
  const mobile = useIsMobile()
  const [vol, setVol] = useState(soundVolumeGet)
  const [perm, setPerm] = useState<BrowserPermState>(readBrowserNotificationPerm)
  const [requestingPerm, setRequestingPerm] = useState(false)

  useEffect(() => subscribeTermSettings(() => setVol(soundVolumeGet())), [])

  const canUseWebNotify = perm === 'granted' || perm === 'default'

  const requestPermission = async (): Promise<boolean> => {
    if (typeof window === 'undefined' || !('Notification' in window) || !window.isSecureContext) {
      setPerm(readBrowserNotificationPerm())
      return false
    }
    if (Notification.permission === 'granted') {
      setPerm('granted')
      return true
    }
    setRequestingPerm(true)
    try {
      const next = await Notification.requestPermission()
      setPerm(next)
      if (next === 'granted') {
        toast.success('已开启浏览器桌面通知权限')
        return true
      }
      if (next === 'denied') {
        toast.error('浏览器通知权限已被拒绝', { description: '请在浏览器站点设置中重新允许通知' })
      }
      return false
    } catch {
      return false
    } finally {
      setRequestingPerm(false)
    }
  }

  return (
    <div className="flex flex-col gap-5">
      {/* Single Master Browser Notification Permission Banner (only when not granted) */}
      {perm !== 'granted' && (
        <div
          className={cn(
            'flex flex-wrap items-center justify-between gap-3 rounded-2xl border px-3.5 py-2.5 text-xs',
            perm === 'default'
              ? 'border-[var(--claude)]/30 bg-[var(--claude)]/[0.06] text-foreground'
              : 'border-border/70 bg-foreground/[0.025] text-muted-foreground',
          )}
        >
          <div className="flex min-w-0 flex-1 items-start gap-2.5">
            {perm === 'default' ? (
              <Bell className="mt-0.5 size-4 shrink-0 text-[var(--claude)]" />
            ) : perm === 'denied' ? (
              <BellOff className="mt-0.5 size-4 shrink-0 text-[var(--bad)]" />
            ) : (
              <AlertCircle className="mt-0.5 size-4 shrink-0 text-muted-foreground" />
            )}
            <div className="min-w-0">
              <div className="font-medium text-foreground">
                {perm === 'default'
                  ? '尚未授权浏览器桌面通知'
                  : perm === 'denied'
                    ? '浏览器桌面通知已被禁用'
                    : perm === 'insecure'
                      ? '当前连接非安全上下文，桌面通知不可用'
                      : '当前浏览器不支持桌面通知 API'}
              </div>
              <p className="mt-0.5 text-[11.5px] leading-relaxed text-muted-foreground">
                {perm === 'default'
                  ? '授权后，下方矩阵中勾选「桌面」的状态会在页面后台时弹出系统通知，点击直达对应会话。'
                  : perm === 'denied'
                    ? '请在浏览器地址栏左侧的站点权限设置中将通知改为「允许」，然后刷新页面。'
                    : perm === 'insecure'
                      ? '请通过 HTTPS 或 127.0.0.1 / localhost 访问以启用系统通知；标签角标与提示音仍可正常使用。'
                      : '可使用下方标签角标、提示音及服务端离线强提醒渠道。'}
              </p>
            </div>
          </div>
          {perm === 'default' && (
            <Button
              type="button"
              size="sm"
              disabled={requestingPerm}
              onClick={() => void requestPermission()}
              className="h-7.5 shrink-0 rounded-full px-3 text-xs"
            >
              授权桌面通知
            </Button>
          )}
        </div>
      )}

      {/* Unified 4×4 Status Notification & Sound Matrix */}
      <div className="flex flex-col gap-2.5">
        <div>
          <div className="text-[13.5px] font-medium text-foreground">
            4×4 状态通知与音效矩阵
          </div>
          <p className="mt-0.5 text-xs text-muted-foreground">
            统一管理所有 Agent 与终端的 Blocked / Error / Done / Working 标签角标、系统桌面通知、Favicon 计数与 7 种定制音效。
          </p>
        </div>

        <div className="overflow-x-auto rounded-2xl border border-border/65">
          <table className="w-full text-left text-xs">
            <thead className="border-b border-border/60 bg-foreground/[0.025] text-[11px] text-muted-foreground">
              <tr>
                <th className="px-3 py-2 font-medium">状态</th>
                <th className="px-2 py-2 text-center font-medium">标签</th>
                <th className="px-2 py-2 text-center font-medium">桌面</th>
                <th className="px-2 py-2 text-center font-medium">角标</th>
                <th className="px-2.5 py-2 font-medium">提示音</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-border/50">
              {MATRIX_STATES.map((st) => {
                const row = act.matrix[st.id]
                return (
                  <tr key={st.id} className="hover:bg-foreground/[0.02]">
                    <td className="px-3 py-2">
                      <div className="font-medium text-foreground">{st.label}</div>
                      <div className="text-[10.5px] text-muted-foreground">{st.desc}</div>
                    </td>
                    <td className="px-2 py-2 text-center">
                      <input
                        type="checkbox"
                        aria-label={`${st.label} 标签角标`}
                        checked={row.tabBadge}
                        onChange={(e) =>
                          activityStore.updateStateChannel(st.id, { tabBadge: e.target.checked })
                        }
                        className="accent-[var(--claude)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                      />
                    </td>
                    <td className="px-2 py-2 text-center">
                      <input
                        type="checkbox"
                        aria-label={`${st.label} 桌面通知`}
                        checked={row.webNotify && perm !== 'insecure' && perm !== 'unsupported'}
                        disabled={!canUseWebNotify}
                        onChange={(e) => {
                          const want = e.target.checked
                          if (want && perm === 'default') {
                            void requestPermission().then((ok) => {
                              if (ok) activityStore.updateStateChannel(st.id, { webNotify: true })
                            })
                            return
                          }
                          activityStore.updateStateChannel(st.id, { webNotify: want })
                        }}
                        className="accent-[var(--claude)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                      />
                    </td>
                    <td className="px-2 py-2 text-center">
                      <input
                        type="checkbox"
                        aria-label={`${st.label} Favicon 角标`}
                        checked={row.faviconBadge}
                        onChange={(e) =>
                          activityStore.updateStateChannel(st.id, {
                            faviconBadge: e.target.checked,
                          })
                        }
                        className="accent-[var(--claude)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                      />
                    </td>
                    <td className="px-2.5 py-2">
                      <div className="flex items-center gap-1">
                        <select
                          aria-label={`${st.label} 提示音`}
                          value={row.sound}
                          onChange={(e) => {
                            const next = e.target.value as NotifySoundName
                            activityStore.updateStateChannel(st.id, { sound: next })
                            if (next !== 'none') triggerActivitySound(next, vol)
                          }}
                          className="h-7 rounded-md border border-border/70 bg-background px-1.5 text-[11px] text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                        >
                          {ALL_NOTIFY_SOUNDS.map((snd) => (
                            <option key={snd.id} value={snd.id}>
                              {snd.label}
                            </option>
                          ))}
                        </select>
                        {row.sound !== 'none' && (
                          <button
                            type="button"
                            onClick={() => triggerActivitySound(row.sound, vol)}
                            aria-label={`试听 ${st.label} 提示音`}
                            title="试听音效"
                            className="text-muted-foreground hover:text-foreground flex size-6 items-center justify-center rounded-full hover:bg-foreground/[0.08] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                          >
                            <Play className="size-3" />
                          </button>
                        )}
                      </div>
                    </td>
                  </tr>
                )
              })}
            </tbody>
          </table>
        </div>
      </div>

      {/* Sound Volume, Blocked Tab Animation, Desktop-Only Toast Anchor */}
      <SettingSection title="音效与界面提示">
        <SettingRow label="全局提示音音量" desc="控制 7 种定制 Web Audio 合成音效的播放音量。">
          <div className="flex items-center gap-2">
            <Volume2 className="size-3.5 text-muted-foreground" />
            <input
              type="range"
              aria-label="全局提示音音量"
              min={0}
              max={100}
              value={Math.round(vol * 100)}
              onChange={(e) => {
                const next = Number(e.target.value) / 100
                setVol(soundVolumeSet(next))
              }}
              className="w-24 accent-[var(--claude)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            />
            <span className="w-9 text-right font-mono text-xs tabular-nums">
              {Math.round(vol * 100)}%
            </span>
          </div>
        </SettingRow>

        <SettingRow
          label="阻塞 / 失败图标弹跳动效"
          desc="在 Activity Mode 中用轻柔弹跳提示阻塞项（系统启用减少动效时自动关闭）。"
        >
          <Switch
            ariaLabel="阻塞/失败图标弹跳动效"
            checked={act.matrix.animateBlockedTabs}
            onCheckedChange={(v) => activityStore.updateMatrix({ animateBlockedTabs: v })}
          />
        </SettingRow>

        {!mobile && (
          <SettingRow
            label="桌面 Toast 停靠方位"
            desc="选择操作反馈与远程 URL 提示的弹出位置。"
          >
            <div className="grid grid-cols-3 gap-1">
              {TOAST_ANCHORS.map((a) => (
                <button
                  key={a.id}
                  type="button"
                  onClick={() => {
                    activityStore.updateMatrix({ toastAnchor: a.id })
                    toast('Toast 停靠方位已更新', { description: a.label })
                  }}
                  className={cn(
                    'rounded-md border px-2 py-1 text-[10.5px] transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring',
                    act.matrix.toastAnchor === a.id
                      ? 'border-foreground/40 bg-foreground font-medium text-background'
                      : 'border-border/60 text-muted-foreground hover:text-foreground',
                  )}
                >
                  {a.label}
                </button>
              ))}
            </div>
          </SettingRow>
        )}
      </SettingSection>

      {/* Server Push Channels (Infoflow / Bark / Feishu / DingTalk / ntfy / Webhook) */}
      <ServerNotifySettings />
    </div>
  )
}
