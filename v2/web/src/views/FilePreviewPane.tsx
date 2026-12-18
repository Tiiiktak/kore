import { useState } from 'react'
import { Copy, Download, File as FileIcon, Loader2 } from 'lucide-react'
import { toast } from 'sonner'
import { apiGet } from '@/core/api'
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
        if (!res.ok) throw new Error(res.error || '下载失败')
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
      <div className="flex h-full flex-col items-center justify-center gap-2 p-6 text-xs text-muted-foreground">
        {loading ? (
          <>
            <Loader2 className="size-5 animate-spin text-foreground" />
            <span>正在加载文件…</span>
          </>
        ) : (
          <>
            <FileIcon className="size-7 opacity-35" />
            <span>选择左侧文件以预览或下载</span>
          </>
        )}
      </div>
    )
  }

  return (
    <>
      <div className="flex h-10 shrink-0 items-center gap-2 border-b border-border/70 bg-muted/30 px-3">
        <FileIcon className="size-3.5 shrink-0 text-muted-foreground" />
        <span className="flex-1 truncate font-mono text-xs text-foreground" title={preview.path}>
          {preview.path}
        </span>
        <span className="shrink-0 font-mono text-[11px] text-muted-foreground">
          {formatBytes(preview.size)}
        </span>
        <button
          type="button"
          onClick={() => void copyText(preview.path, '路径已复制')}
          className="inline-flex h-7 items-center gap-1 rounded-lg border border-border bg-card px-2 text-xs text-foreground transition-colors hover:bg-accent cursor-pointer"
        >
          <Copy className="size-3" />
          <span className="hidden sm:inline">复制路径</span>
        </button>
        <button
          type="button"
          disabled={downloading}
          onClick={() => void handleDownload()}
          className="inline-flex h-7 items-center gap-1 rounded-lg bg-primary px-2.5 text-xs font-medium text-primary-foreground transition-opacity hover:opacity-90 disabled:opacity-50 cursor-pointer"
        >
          {downloading ? <Loader2 className="size-3 animate-spin" /> : <Download className="size-3" />}
          <span className="hidden sm:inline">下载</span>
        </button>
      </div>

      {preview.truncated && (
        <div className="border-b border-border/70 bg-[var(--warn-bg)] px-3 py-1.5 text-[11px] text-[var(--warn)]">
          文件较大，当前仅预览部分内容；请点击「下载」获取完整文件。
        </div>
      )}

      <div className="scrollbar-sleek flex-1 overflow-auto p-3.5">
        {loading ? (
          <div className="flex h-full items-center justify-center gap-2 text-xs text-muted-foreground">
            <Loader2 className="size-4 animate-spin" />
            <span>正在读取…</span>
          </div>
        ) : preview.binary ? (
          <div className="flex h-full flex-col items-center justify-center gap-2.5 text-xs text-muted-foreground">
            <span>二进制文件暂不支持文本预览</span>
            <button
              type="button"
              onClick={() => void handleDownload()}
              className="rounded-lg bg-primary px-3 py-1.5 font-medium text-primary-foreground transition-opacity hover:opacity-90 cursor-pointer"
            >
              下载文件 ({formatBytes(preview.size)})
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
