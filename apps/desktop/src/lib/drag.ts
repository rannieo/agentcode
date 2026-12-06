/** Pointer drag on a resize handle: `move` on every pointer move, `done` on release. */
export function drag(e: PointerEvent, move: (m: PointerEvent) => void, done: () => void) {
  const handle = e.currentTarget as HTMLElement
  handle.setPointerCapture(e.pointerId)
  const up = () => {
    done()
    handle.removeEventListener('pointermove', move)
    handle.removeEventListener('pointerup', up)
  }
  handle.addEventListener('pointermove', move)
  handle.addEventListener('pointerup', up)
}

export const clamp = (v: number, lo: number, hi: number) => Math.min(Math.max(v, lo), hi)
