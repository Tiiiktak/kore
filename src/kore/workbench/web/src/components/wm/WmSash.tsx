import { useRef } from 'react'
import { wmStore } from '@/lib/wm/store'
import { WM_GAP, WM_MIN_H, WM_MIN_W, regionOfSplit, type Sash } from '@/lib/wm/tree'
import { cn } from '@/lib/utils'

// Orca-style pane divider: sits transparently inside the 6px --pane-card-gap between floating
// PaneCards with a generous invisible grab area (--divider-grab-reach). Reveals a crisp centered
// pill indicator on hover/drag; double-click resets the split evenly to 50/50.
export function WmSash({ sash, box }: { sash: Sash; box: { w: number; h: number } }) {
  const ref = useRef<HTMLDivElement>(null)
  const horiz = sash.dir === 'row'

  const onPointerDown = (e: React.PointerEvent) => {
    if (e.button !== 0) return
    e.preventDefault()
    const el = ref.current!
    el.setPointerCapture(e.pointerId)
    el.dataset.on = '1'
    let raf = 0
    let lastX = 0
    let lastY = 0
    const apply = () => {
      raf = 0
      const ws = wmStore.active()
      if (!ws) return
      const reg = regionOfSplit(ws.root, box, sash.id, WM_GAP)
      if (!reg) return
      const span = horiz ? reg.w : reg.h
      const start = horiz ? reg.x : reg.y
      const pos = horiz ? lastX : lastY
      const minPx = Math.min(horiz ? WM_MIN_W : WM_MIN_H, Math.max(60, (span - WM_GAP) / 2))
      let r = (pos - start) / span
      r = Math.max(minPx / span, Math.min(1 - minPx / span, r))
      if (Number.isFinite(r)) wmStore.setRatio(sash.id, r)
    }
    const stageRect = el.parentElement!.getBoundingClientRect()
    const move = (ev: PointerEvent) => {
      lastX = ev.clientX - stageRect.left
      lastY = ev.clientY - stageRect.top
      if (!raf) raf = requestAnimationFrame(apply)
    }
    const up = () => {
      if (raf) cancelAnimationFrame(raf)
      delete el.dataset.on
      el.removeEventListener('pointermove', move)
      el.removeEventListener('pointerup', up)
      el.removeEventListener('pointercancel', up)
      el.removeEventListener('lostpointercapture', up)
    }
    el.addEventListener('pointermove', move)
    el.addEventListener('pointerup', up)
    el.addEventListener('pointercancel', up)
    el.addEventListener('lostpointercapture', up)
  }

  return (
    <div
      ref={ref}
      onPointerDown={onPointerDown}
      onDoubleClick={() => wmStore.setRatio(sash.id, 0.5)}
      title="拖拽调整分屏比例 · 双击均分"
      className={cn(
        'pane-divider absolute touch-none select-none',
        horiz ? 'is-vertical' : 'is-horizontal',
      )}
      style={{ left: sash.x, top: sash.y, width: sash.w, height: sash.h }}
      role="separator"
      aria-orientation={horiz ? 'vertical' : 'horizontal'}
    >
      <span className="pane-divider__pill" aria-hidden="true" />
    </div>
  )
}
