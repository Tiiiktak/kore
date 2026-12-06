import { useEffect, useMemo, useState } from 'react'
import { ChevronLeft, ChevronRight, FileText, Image as ImageIcon, X } from 'lucide-react'
import type { MediaAttachment } from '@/lib/chat/events'
import { cn } from '@/lib/utils'

interface ResolvedMediaItem {
  raw: MediaAttachment
  src: string | null
  isImage: boolean
  label: string
  mime: string
}

const SAFE_IMAGE_PREFIXES = ['data:image/', 'http://', 'https://', 'blob:', '/']

function isSafeImageSrc(src: string): boolean {
  const trimmed = src.trim()
  if (!trimmed || trimmed.startsWith('//')) return false
  const lower = trimmed.toLowerCase()
  return SAFE_IMAGE_PREFIXES.some((prefix) => lower.startsWith(prefix))
}

function basename(path: string): string {
  const cleaned = path.replace(/\\/g, '/').replace(/\/+$/, '')
  const idx = cleaned.lastIndexOf('/')
  return idx >= 0 ? cleaned.slice(idx + 1) : cleaned
}

function resolveMedia(items: MediaAttachment[]): ResolvedMediaItem[] {
  return items.map((item, idx) => {
    const ext = item as MediaAttachment & { url?: string }
    const candidate = item.data_url || ext.url || item.uri || ''
    const mime = (item.mime_type || '').trim()
    const isImage =
      mime.toLowerCase().startsWith('image/') ||
      candidate.toLowerCase().startsWith('data:image/') ||
      /\.(png|jpe?g|gif|webp|svg|bmp|avif)(\?.*)?$/i.test(candidate || item.path || '')
    const src = candidate && isImage && isSafeImageSrc(candidate) ? candidate : null
    const label =
      item.label?.trim() ||
      (item.path ? basename(item.path) : '') ||
      (isImage ? `图片 ${idx + 1}` : `附件 ${idx + 1}`)
    return { raw: item, src, isImage, label, mime }
  })
}

/**
 * Calm inline thumbnail strip + click-to-enlarge lightbox for chat media attachments.
 * Renderable image URLs/data URLs use fixed-aspect containers for zero layout shift;
 * local path-only items render as compact metadata pills.
 */
export function MediaGallery({
  media,
  className,
}: {
  media?: MediaAttachment[]
  className?: string
}) {
  const resolved = useMemo(() => resolveMedia(media || []), [media])
  const previewable = useMemo(() => resolved.filter((r) => r.src !== null), [resolved])
  const pillOnly = useMemo(() => resolved.filter((r) => r.src === null), [resolved])

  const [lightboxIdx, setLightboxIdx] = useState<number | null>(null)
  const activeItem =
    lightboxIdx !== null && lightboxIdx >= 0 && lightboxIdx < previewable.length
      ? previewable[lightboxIdx]
      : null

  useEffect(() => {
    if (lightboxIdx === null) return
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault()
        setLightboxIdx(null)
      } else if (e.key === 'ArrowRight' && previewable.length > 1) {
        e.preventDefault()
        setLightboxIdx((i) => (i === null ? null : (i + 1) % previewable.length))
      } else if (e.key === 'ArrowLeft' && previewable.length > 1) {
        e.preventDefault()
        setLightboxIdx((i) =>
          i === null ? null : (i - 1 + previewable.length) % previewable.length,
        )
      }
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [lightboxIdx, previewable.length])

  if (resolved.length === 0) return null

  return (
    <div className={cn('flex flex-col gap-2', className)}>
      {previewable.length > 0 && (
        <div className="flex flex-wrap items-center gap-2">
          {previewable.map((item, idx) => (
            <button
              key={`${item.label}:${idx}`}
              type="button"
              onClick={() => setLightboxIdx(idx)}
              title={`查看大图：${item.label}`}
              aria-label={`查看大图：${item.label}`}
              className="group/thumb relative h-20 w-24 shrink-0 overflow-hidden rounded-lg border border-chat-code-border bg-chat-code-surface text-left transition-colors hover:border-foreground/30 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            >
              <img
                src={item.src!}
                alt={item.label}
                loading="lazy"
                className="h-full w-full object-cover transition-transform duration-150 group-hover/thumb:scale-[1.03]"
              />
              {item.label && (
                <span className="pointer-events-none absolute inset-x-0 bottom-0 truncate bg-gradient-to-t from-black/65 to-transparent px-1.5 py-0.5 text-[10px] text-white/95 opacity-0 transition-opacity group-hover/thumb:opacity-100">
                  {item.label}
                </span>
              )}
            </button>
          ))}
        </div>
      )}

      {pillOnly.length > 0 && (
        <div className="flex flex-wrap items-center gap-1.5">
          {pillOnly.map((item, idx) => (
            <span
              key={`${item.raw.path || item.label}:${idx}`}
              title={item.raw.path || item.label}
              className="inline-flex max-w-full items-center gap-1.5 rounded-md border border-chat-inline-code-border bg-chat-inline-code-surface px-2 py-0.5 text-[11px] text-chat-foreground-faint"
            >
              {item.isImage ? (
                <ImageIcon aria-hidden className="size-3 shrink-0" />
              ) : (
                <FileText aria-hidden className="size-3 shrink-0" />
              )}
              <span className="truncate font-mono text-chat-foreground">{item.label}</span>
              {item.mime && (
                <span className="shrink-0 text-[10px] opacity-75">{item.mime}</span>
              )}
            </span>
          ))}
        </div>
      )}

      {activeItem && activeItem.src && (
        <div
          role="dialog"
          aria-modal="true"
          aria-label={`图片预览：${activeItem.label}`}
          onClick={() => setLightboxIdx(null)}
          className="fixed inset-0 z-50 flex flex-col items-center justify-center bg-black/80 p-4 backdrop-blur-xs"
        >
          <div
            onClick={(e) => e.stopPropagation()}
            className="relative flex max-h-[90vh] max-w-[92vw] flex-col items-center gap-3"
          >
            <div className="flex w-full items-center justify-between gap-4 text-xs text-white/85">
              <div className="min-w-0 truncate font-medium">
                {activeItem.label}
                {activeItem.mime && (
                  <span className="ml-2 font-mono text-[11px] text-white/60">
                    {activeItem.mime}
                  </span>
                )}
              </div>
              <div className="flex shrink-0 items-center gap-2">
                {previewable.length > 1 && lightboxIdx !== null && (
                  <span className="font-mono text-[11px] tabular-nums text-white/70">
                    {lightboxIdx + 1} / {previewable.length}
                  </span>
                )}
                <button
                  type="button"
                  onClick={() => setLightboxIdx(null)}
                  aria-label="关闭图片预览"
                  title="关闭 (Esc)"
                  className="flex size-7 items-center justify-center rounded-md bg-white/10 text-white transition-colors hover:bg-white/20"
                >
                  <X className="size-4" />
                </button>
              </div>
            </div>

            <div className="relative flex items-center justify-center">
              {previewable.length > 1 && (
                <button
                  type="button"
                  onClick={() =>
                    setLightboxIdx((i) =>
                      i === null ? null : (i - 1 + previewable.length) % previewable.length,
                    )
                  }
                  aria-label="上一张"
                  className="mr-2 flex size-8 shrink-0 items-center justify-center rounded-full bg-white/10 text-white transition-colors hover:bg-white/20"
                >
                  <ChevronLeft className="size-4" />
                </button>
              )}

              <img
                src={activeItem.src}
                alt={activeItem.label}
                className="max-h-[80vh] max-w-[82vw] rounded-xl border border-white/15 bg-black/40 object-contain shadow-2xl"
              />

              {previewable.length > 1 && (
                <button
                  type="button"
                  onClick={() =>
                    setLightboxIdx((i) =>
                      i === null ? null : (i + 1) % previewable.length,
                    )
                  }
                  aria-label="下一张"
                  className="ml-2 flex size-8 shrink-0 items-center justify-center rounded-full bg-white/10 text-white transition-colors hover:bg-white/20"
                >
                  <ChevronRight className="size-4" />
                </button>
              )}
            </div>
          </div>
        </div>
      )}
    </div>
  )
}
