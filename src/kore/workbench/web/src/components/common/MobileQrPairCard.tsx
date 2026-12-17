import { useState } from 'react'
import { Check, Copy, Loader2, QrCode, RefreshCw } from 'lucide-react'
import { toast } from 'sonner'
import { QrCodeSvg } from '@/components/QrCodeSvg'
import { Button } from '@/components/ui/button'
import { kRemotePair, type RemotePairResp } from '@/lib/api'
import { copyText } from '@/lib/clipboard'
import { cn } from '@/lib/utils'

export interface MobileQrPairCardProps {
  /** Controlled pairing response; if omitted alongside `onGenerate`, card self-manages `kRemotePair`. */
  pair?: RemotePairResp | null
  busy?: boolean
  onGenerate?: () => void | Promise<void>
  onDismiss?: () => void
  /** `'card'` shows an inline QR result card (e.g. inside RemoteAccessSettings); `'section'` includes header & trigger button (e.g. inside HostManagerModal). */
  variant?: 'card' | 'section'
  qrSize?: number
  ttlSecs?: number
  title?: string
  description?: string
  className?: string
}

export function MobileQrPairCard({
  pair: controlledPair,
  busy: controlledBusy,
  onGenerate,
  onDismiss,
  variant = 'card',
  qrSize = 132,
  ttlSecs = 300,
  title,
  description,
  className,
}: MobileQrPairCardProps) {
  const [internalPair, setInternalPair] = useState<RemotePairResp | null>(null)
  const [internalBusy, setInternalBusy] = useState(false)
  const [copiedUrl, setCopiedUrl] = useState(false)

  const isControlled = controlledPair !== undefined || onGenerate !== undefined
  const pair = isControlled ? (controlledPair ?? null) : internalPair
  const busy = controlledBusy ?? internalBusy

  const handleGenerate = async () => {
    if (onGenerate) {
      await onGenerate()
      return
    }
    setInternalBusy(true)
    try {
      const res = await kRemotePair(ttlSecs)
      setInternalPair(res)
    } catch (err) {
      toast.error('生成配对二维码失败', { description: (err as Error).message })
    } finally {
      setInternalBusy(false)
    }
  }

  const handleDismiss = () => {
    if (onDismiss) onDismiss()
    else setInternalPair(null)
  }

  const pairUrl = pair ? pair.pair_url || pair.lan_pair_url : ''

  const handleCopy = () => {
    if (!pairUrl) return
    void copyText(pairUrl).then((ok) => {
      if (ok) {
        setCopiedUrl(true)
        toast.success('已复制配对链接')
        setTimeout(() => setCopiedUrl(false), 1500)
      }
    })
  }

  if (variant === 'section') {
    return (
      <section
        className={cn(
          'flex flex-col gap-3 rounded-[14px] border border-border/65 bg-foreground/[0.02] p-3.5 sm:flex-row sm:items-center sm:justify-between',
          className,
        )}
      >
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-1.5 text-xs font-semibold text-foreground">
            <QrCode className="size-3.5 text-[var(--info)]" />
            <span>{title || '移动端 / 零 VPN 扫码配对'}</span>
          </div>
          <p className="mt-1 text-[11.5px] leading-relaxed text-muted-foreground">
            {description ||
              '生成 5 分钟一次性安全配对码与二维码，手机或平板扫码即可自动注入令牌并直连当前工作台。'}
          </p>
          <div className="mt-2.5 flex flex-wrap items-center gap-2">
            <Button
              type="button"
              size="sm"
              variant="outline"
              disabled={busy}
              onClick={() => void handleGenerate()}
              className="h-7.5 rounded-full text-xs"
            >
              {busy ? (
                <Loader2 className="size-3 animate-spin" />
              ) : pair ? (
                <RefreshCw className="size-3" />
              ) : (
                <QrCode className="size-3" />
              )}
              <span>{pair ? '重新生成配对码' : '生成配对二维码'}</span>
            </Button>
            {pair?.code && (
              <span className="rounded-md bg-foreground/[0.08] px-2 py-0.5 font-mono text-xs font-semibold tracking-widest text-foreground">
                {pair.code}
              </span>
            )}
            {pairUrl && (
              <Button
                type="button"
                size="sm"
                variant="ghost"
                onClick={handleCopy}
                className="h-7.5 gap-1 rounded-full px-2.5 text-[11px] text-muted-foreground hover:text-foreground"
              >
                {copiedUrl ? (
                  <Check className="size-3 text-[var(--ok)]" />
                ) : (
                  <Copy className="size-3" />
                )}
                <span>复制链接</span>
              </Button>
            )}
          </div>
        </div>
        {pair && pairUrl && (
          <QrCodeSvg value={pairUrl} size={qrSize} className="shrink-0 self-center rounded-xl shadow-xs" />
        )}
      </section>
    )
  }

  if (!pair || !pairUrl) return null

  return (
    <div
      className={cn(
        'flex flex-col items-center gap-3.5 rounded-xl border border-border/70 bg-background/85 p-3.5 sm:flex-row sm:items-start',
        className,
      )}
    >
      <QrCodeSvg value={pairUrl} size={qrSize} className="shrink-0 rounded-xl shadow-xs" />
      <div className="min-w-0 flex-1 text-center sm:text-left">
        <div className="flex flex-wrap items-center justify-center gap-2 sm:justify-start">
          <span className="text-[13px] font-medium text-foreground">
            {title || '手机扫码自动登录 Kore'}
          </span>
          {pair.code && (
            <span className="rounded-md bg-foreground/[0.07] px-2 py-0.5 font-mono text-[11px] font-semibold tracking-widest text-foreground">
              {pair.code}
            </span>
          )}
        </div>
        <p className="mt-1 text-[11.5px] leading-relaxed text-muted-foreground">
          {description ||
            '一次性配对链接，5 分钟内有效，扫码后自动注入令牌并失效，无需手工复制 Token。'}
        </p>
        <div className="mt-2.5 flex flex-wrap items-center justify-center gap-1.5 sm:justify-start">
          <Button
            type="button"
            size="sm"
            variant="outline"
            onClick={handleCopy}
            className="h-7 gap-1 rounded-lg text-[11px]"
          >
            {copiedUrl ? (
              <Check className="size-3 text-[var(--ok)]" />
            ) : (
              <Copy className="size-3" />
            )}
            <span>{copiedUrl ? '已复制' : '复制配对链接'}</span>
          </Button>
          {onGenerate && (
            <Button
              type="button"
              size="sm"
              variant="ghost"
              disabled={busy}
              onClick={() => void handleGenerate()}
              className="h-7 gap-1 rounded-lg text-[11px] text-muted-foreground"
            >
              {busy ? <Loader2 className="size-3 animate-spin" /> : <RefreshCw className="size-3" />}
              <span>刷新</span>
            </Button>
          )}
          {onDismiss && (
            <Button
              type="button"
              size="sm"
              variant="ghost"
              onClick={handleDismiss}
              className="h-7 rounded-lg text-[11px] text-muted-foreground"
            >
              收起
            </Button>
          )}
        </div>
      </div>
    </div>
  )
}
