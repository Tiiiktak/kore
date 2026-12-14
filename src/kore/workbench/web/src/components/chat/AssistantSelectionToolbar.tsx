import { useEffect, useState, type RefObject } from 'react'
import { Copy, MessageSquareQuote } from 'lucide-react'
import { toast } from 'sonner'
import { copyText } from '@/lib/clipboard'

interface FloatingSelection {
  text: string
  top: number
  left: number
}

/**
 * Floating glass pill shown above highlighted text inside any assistant reply
 * (`[data-kore-assistant-msg]`), letting the user quote/annotate directly into
 * Composer 2.0 or copy with one click.
 */
export function AssistantSelectionToolbar({
  containerRef,
  onQuote,
  disabled = false,
}: {
  containerRef: RefObject<HTMLDivElement | null>
  onQuote: (excerpt: string) => void
  disabled?: boolean
}) {
  const [sel, setSel] = useState<FloatingSelection | null>(null)

  useEffect(() => {
    if (disabled) {
      setSel(null)
      return
    }
    const update = () => {
      const container = containerRef.current
      if (!container) {
        setSel(null)
        return
      }
      const s = window.getSelection()
      if (!s || s.isCollapsed || s.rangeCount === 0) {
        setSel(null)
        return
      }
      const text = s.toString().trim()
      if (text.length < 2) {
        setSel(null)
        return
      }
      const range = s.getRangeAt(0)
      const anchorEl =
        range.commonAncestorContainer.nodeType === Node.ELEMENT_NODE
          ? (range.commonAncestorContainer as Element)
          : range.commonAncestorContainer.parentElement
      if (!anchorEl || !container.contains(anchorEl)) {
        setSel(null)
        return
      }
      const msgEl = anchorEl.closest('[data-kore-assistant-msg]')
      if (!msgEl) {
        setSel(null)
        return
      }
      const rect = range.getBoundingClientRect()
      const cRect = container.getBoundingClientRect()
      if (rect.width === 0 && rect.height === 0) {
        setSel(null)
        return
      }
      const left = Math.max(
        84,
        Math.min(cRect.width - 84, rect.left - cRect.left + rect.width / 2),
      )
      const top = Math.max(8, rect.top - cRect.top - 42)
      setSel({ text, top, left })
    }

    const onMouseUp = () => requestAnimationFrame(update)
    const onKeyUp = () => requestAnimationFrame(update)
    const onSelectionChange = () => {
      const s = window.getSelection()
      if (!s || s.isCollapsed) setSel(null)
    }

    document.addEventListener('mouseup', onMouseUp)
    document.addEventListener('keyup', onKeyUp)
    document.addEventListener('selectionchange', onSelectionChange)
    return () => {
      document.removeEventListener('mouseup', onMouseUp)
      document.removeEventListener('keyup', onKeyUp)
      document.removeEventListener('selectionchange', onSelectionChange)
    }
  }, [containerRef, disabled])

  if (!sel) return null

  return (
    <div
      style={{ top: `${sel.top}px`, left: `${sel.left}px` }}
      className="pointer-events-auto absolute z-30 flex -translate-x-1/2 items-center gap-0.5 rounded-full border border-border/85 bg-popover/96 p-1 text-xs shadow-[0_12px_30px_-10px_rgba(0,0,0,0.45)] backdrop-blur-md dark:border-white/[0.12]"
    >
      <button
        type="button"
        onMouseDown={(e) => e.preventDefault()}
        onClick={() => {
          onQuote(sel.text)
          window.getSelection()?.removeAllRanges()
          setSel(null)
        }}
        className="inline-flex h-6.5 items-center gap-1.5 rounded-full bg-foreground px-2.5 text-[11.5px] font-medium text-background transition-opacity hover:opacity-90"
      >
        <MessageSquareQuote className="size-3.5" />
        <span>引用批注</span>
      </button>
      <button
        type="button"
        onMouseDown={(e) => e.preventDefault()}
        onClick={() => {
          void copyText(sel.text).then((ok) => {
            if (ok) toast.success('已复制选中内容')
          })
          window.getSelection()?.removeAllRanges()
          setSel(null)
        }}
        className="inline-flex h-6.5 items-center gap-1 rounded-full px-2 text-[11.5px] text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
      >
        <Copy className="size-3" />
        <span>复制</span>
      </button>
    </div>
  )
}
