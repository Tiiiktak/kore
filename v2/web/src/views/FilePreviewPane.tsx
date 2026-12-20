import { useState } from 'react'
import { Copy, Download, File as FileIcon, Loader2 } from 'lucide-react'
import { toast } from 'sonner'
import { apiGet } from '@/core/api'
import { useI18n } from '@/core/useI18n'
import { base64ToBytes, copyText, errMsg, formatBytes } from '@/views/viewUtils'

export interface PreviewData {
  path: string
  content: string
  binary: boolean
  truncated: boolean
  size: number
  mtime: number
}

const READB_CHUNK = 256 * 1024

export function FilePreviewPane({
  nodeIp,
  preview,
  loading,
}: {
  nodeIp: string
  preview: PreviewData | null
  loading: boolean
}) {
  const { t } = useI18n()
  const [downloading, setDownloading] = useState(false)
  const qNode = nodeIp ? `node_ip=${encodeURIComponent(nodeIp)}` : ''

  async function handleDownload() {
    if (!preview) return
    setDownloading(true)
    try {
      const chunks: BlobPart[] = []
      let offset = 0
      while (true) {
        const qs = [
          qNode,
          `path=${encodeURIComponent(preview.path)}`,
          `offset=${offset}`,
          `len=${READB_CHUNK}`,
        ]
          .filter(Boolean)
          .join('&')
        const res = await apiGet<{
          ok: boolean
          data?: string
          len?: number
          eof?: boolean
          error?: string
        }>(`/api/v2/fs/readb?${qs}`)
        if (!res.ok) throw new Error(res.error || t('files.downloadError'))
        if (res.data) {
          const bytes = base64ToBytes(res.data)
          chunks.push(
            bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer,
          )
        }
        offset += res.len ?? 0
        if (res.eof || !res.len) break
      }
      const url = URL.createObjectURL(new Blob(chunks, { type: 'application/octet-stream' }))
      const a = document.createElement('a')
      a.href = url
      a.download = preview.path.split('/').pop() || 'download'
      a.click()
      URL.revokeObjectURL(url)
    } catch (e) {
      toast.error(errMsg(e))
    } finally {
      setDownloading(false)
    }
  }

  if (!preview) {
    return (
      <div className="flex h-full flex-col items-center justify-center gap-2 p-6 text-center text-xs text-muted-foreground">
        {loading ? (
          <>
            <Loader2 className="size-5 animate-spin text-foreground" />
            <span>{t('files.loadingFile')}</span>
          </>
        ) : (
          <>
            <FileIcon className="size-7 opacity-35" />
            <span>{t('files.selectFileHint')}</span>
          </>
        )}
      </div>
    )
  }

  return (
    <>
      <div className="flex h-9 shrink-0 items-center gap-1.5 border-b border-border/70 bg-muted/30 px-2.5">
        <FileIcon className="size-3.5 shrink-0 text-muted-foreground" />
        <span className="flex-1 truncate font-mono text-[11.5px] text-foreground" title={preview.path}>
          {preview.path}
        </span>
        <span className="hidden shrink-0 font-mono text-[10.5px] text-muted-foreground @[340px]:inline">
          {formatBytes(preview.size)}
        </span>
        <button
          type="button"
          onClick={() => void copyText(preview.path, t('files.pathCopied'))}
          title={t('files.copyPath')}
          aria-label={t('files.copyPath')}
          className="inline-flex h-6.5 items-center gap-1 rounded-md border border-border bg-card px-2 text-[11px] text-foreground transition-colors hover:bg-accent cursor-pointer"
        >
          <Copy className="size-3" />
          <span className="hidden @[400px]:inline">{t('files.copyPath')}</span>
        </button>
        <button
          type="button"
          disabled={downloading}
          onClick={() => void handleDownload()}
          title={t('files.download')}
          aria-label={t('files.download')}
          className="inline-flex h-6.5 items-center gap-1 rounded-md bg-primary px-2 text-[11px] font-medium text-primary-foreground transition-opacity hover:opacity-90 disabled:opacity-50 cursor-pointer"
        >
          {downloading ? <Loader2 className="size-3 animate-spin" /> : <Download className="size-3" />}
          <span className="hidden @[360px]:inline">{t('files.download')}</span>
        </button>
      </div>

      {preview.truncated && (
        <div className="border-b border-border/70 bg-[var(--warn-bg)] px-3 py-1.5 text-[11px] text-[var(--warn)]">
          {t('files.truncatedNotice')}
        </div>
      )}

      <div className="scrollbar-sleek flex-1 overflow-auto p-3">
        {loading ? (
          <div className="flex h-full items-center justify-center gap-2 text-xs text-muted-foreground">
            <Loader2 className="size-4 animate-spin" />
            <span>{t('files.reading')}</span>
          </div>
        ) : preview.binary ? (
          <div className="flex h-full flex-col items-center justify-center gap-2.5 text-xs text-muted-foreground">
            <span>{t('files.binaryNotice')}</span>
            <button
              type="button"
              onClick={() => void handleDownload()}
              className="rounded-lg bg-primary px-3 py-1.5 font-medium text-primary-foreground transition-opacity hover:opacity-90 cursor-pointer"
            >
              {t('files.downloadWithSize', { size: formatBytes(preview.size) })}
            </button>
          </div>
        ) : (
          <pre className="select-text font-mono text-xs leading-5 whitespace-pre text-foreground">
            {preview.content}
          </pre>
        )}
      </div>
    </>
  )
}
