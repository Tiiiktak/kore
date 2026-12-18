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
          chunks.push(bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer)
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
      <div className="h-full flex flex-col items-center justify-center text-xs text-[var(--text-muted)] gap-2 p-6">
        {loading ? (
          <>
            <Loader2 className="w-5 h-5 animate-spin text-[var(--brand)]" />
            <span>正在加载文件…</span>
          </>
        ) : (
          <>
            <FileIcon className="w-7 h-7 opacity-35" />
            <span>选择左侧文件以预览或下载</span>
          </>
        )}
      </div>
    )
  }

  return (
    <>
      <div className="h-10 px-3 border-b border-[var(--border)] bg-[var(--bg-elevated)] flex items-center gap-2 shrink-0">
        <FileIcon className="w-3.5 h-3.5 text-[var(--brand)] shrink-0" />
        <span className="text-xs font-mono truncate flex-1" title={preview.path}>
          {preview.path}
        </span>
        <span className="text-[11px] text-[var(--text-muted)] font-mono shrink-0">
          {formatBytes(preview.size)}
        </span>
        <button
          type="button"
          onClick={() => void copyText(preview.path, '路径已复制')}
          className="h-7 px-2 rounded-md border border-[var(--border)] hover:bg-[var(--bg-hover)] text-xs flex items-center gap-1 cursor-pointer"
        >
          <Copy className="w-3 h-3" />
          <span className="hidden sm:inline">复制路径</span>
        </button>
        <button
          type="button"
          disabled={downloading}
          onClick={() => void handleDownload()}
          className="h-7 px-2 rounded-md bg-[var(--brand)] text-white text-xs flex items-center gap-1 disabled:opacity-60 cursor-pointer"
        >
          {downloading ? <Loader2 className="w-3 h-3 animate-spin" /> : <Download className="w-3 h-3" />}
          <span className="hidden sm:inline">下载</span>
        </button>
      </div>

      {preview.truncated && (
        <div className="px-3 py-1.5 text-[11px] bg-[var(--warn)]/10 text-[var(--warn)] border-b border-[var(--border)]">
          文件较大，当前仅预览部分内容；请点击「下载」获取完整文件。
        </div>
      )}

      <div className="flex-1 overflow-auto p-3">
        {loading ? (
          <div className="h-full flex items-center justify-center text-xs text-[var(--text-muted)] gap-2">
            <Loader2 className="w-4 h-4 animate-spin" />
            <span>正在读取…</span>
          </div>
        ) : preview.binary ? (
          <div className="h-full flex flex-col items-center justify-center gap-2 text-xs text-[var(--text-muted)]">
            <span>二进制文件暂不支持文本预览</span>
            <button
              type="button"
              onClick={() => void handleDownload()}
              className="px-3 py-1.5 rounded-lg bg-[var(--brand)] text-white cursor-pointer"
            >
              下载文件 ({formatBytes(preview.size)})
            </button>
          </div>
        ) : (
          <pre className="text-xs font-mono leading-5 whitespace-pre select-text">{preview.content}</pre>
        )}
      </div>
    </>
  )
}
