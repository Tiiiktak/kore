import { useEffect, useState } from 'react'

/**
 * Pixels of the layout viewport currently covered by the on-screen keyboard.
 *
 * Android Chrome (with `interactive-widget=resizes-content`) resizes the layout
 * viewport itself, so the inset stays 0. iOS Safari and default Android keep the
 * layout viewport and only shrink the visual viewport, so callers shrink their
 * content by this inset instead of letting the terminal hide behind the keyboard.
 * Also mirrors the state onto `<html data-kb-open="1">` for CSS.
 */
export function useKeyboardInset(): number {
  const [inset, setInset] = useState(0)

  useEffect(() => {
    const vv = window.visualViewport
    if (!vv) return
    const sync = () => {
      const px = Math.max(0, Math.round(window.innerHeight - (vv.height + vv.offsetTop)))
      const next = px > 40 ? px : 0
      setInset((prev) => (prev === next ? prev : next))
    }
    sync()
    vv.addEventListener('resize', sync)
    vv.addEventListener('scroll', sync)
    return () => {
      vv.removeEventListener('resize', sync)
      vv.removeEventListener('scroll', sync)
    }
  }, [])

  useEffect(() => {
    const root = document.documentElement
    if (inset > 0) root.dataset.kbOpen = '1'
    else delete root.dataset.kbOpen
    return () => {
      delete root.dataset.kbOpen
    }
  }, [inset])

  return inset
}
