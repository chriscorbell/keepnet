import { useEffect, useRef, type RefObject } from 'react'
import { backdropOpacity, canStartSwipe, decideRelease, followOffset, lockAxis, velocity, type Axis, type Sample, type ScrollFacts, type SwipeOutcome } from './swipe'

/** What handles drags itself, so a swipe never starts there (fields and editors, a player's controls, buttons, an image at actual size). */
const BLOCKED =
  'input, textarea, select, button, a[href], summary, video, audio, [contenteditable=""], [contenteditable="true"], ' +
  '.mv-bar, .pdf-bar, .text-viewer.is-editable, .imgview.is-actual, [data-no-swipe]'

const OUT_MS = 130
const IN_MS = 190
const SNAP_MS = 200

interface Options {
  /** The viewer's root: touches are watched here, and its opacity is the backdrop while closing. */
  root: RefObject<HTMLElement | null>
  /** The content that follows the finger. */
  card: RefObject<HTMLElement | null>
  canPrev: boolean
  canNext: boolean
  /** Steps through the unsaved-edit guard; resolves false when the guard said no. */
  step: (delta: -1 | 1) => Promise<boolean>
  /** Closes through the guard; resolves false when the guard said no. */
  close: () => Promise<boolean>
}

function reducedMotion(): boolean {
  return typeof window.matchMedia === 'function' && window.matchMedia('(prefers-reduced-motion: reduce)').matches
}

function pageZoomed(): boolean {
  const vv = window.visualViewport
  return !!vv && vv.scale > 1.01
}

function editorFocused(root: Element): boolean {
  const a = document.activeElement
  if (!(a instanceof HTMLElement) || !root.contains(a)) return false
  return a.isContentEditable || a.tagName === 'INPUT' || a.tagName === 'TEXTAREA' || a.tagName === 'SELECT'
}

/** Whether anything between the touched element and the viewer scrolls sideways or up and down. */
function scrollFacts(target: Element, root: Element): ScrollFacts {
  let scrollsX = false
  let scrollsY = false
  for (let el: Element | null = target; el && el !== root; el = el.parentElement) {
    if (!(el instanceof HTMLElement)) continue
    const style = getComputedStyle(el)
    if (/(auto|scroll)/.test(style.overflowX) && el.scrollWidth > el.clientWidth + 1) scrollsX = true
    if (/(auto|scroll)/.test(style.overflowY) && el.scrollHeight > el.clientHeight + 1) scrollsY = true
  }
  return { scrollsX, scrollsY }
}

interface Gesture {
  id: number
  x0: number
  y0: number
  scroll: ScrollFacts
  axis: Axis | null
  dx: number
  dy: number
  samples: Sample[]
  /** Stops listening on the element the touch began on. */
  detach: () => void
}

const wait = (ms: number) => new Promise<void>((resolve) => window.setTimeout(resolve, ms))

/**
 * Touch swipes in the viewer: left and right step to the next and previous file, down closes. The
 * content follows the finger (horizontally to step, vertically to close, with the backdrop fading)
 * and snaps back when the swipe is short; at the first or last file it resists instead. Never with
 * two fingers, while the page is zoomed, in an editor or a player's controls, on a picture shown at
 * actual size, or sideways where the content scrolls sideways. Vertical scrolling is never taken:
 * a long text or a PDF scrolls, and only content that doesn't scroll can be swiped down to close.
 * With reduced motion nothing follows or animates; the swipe just does its thing.
 *
 * Touch events rather than pointer events: the first move is still cancelable, so a swipe that is
 * ours can stop the browser's own panning before it starts, and nothing else is ever stopped.
 */
export function useSwipe(options: Options): void {
  const latest = useRef(options)
  useEffect(() => {
    latest.current = options
  })

  useEffect(() => {
    const root = latest.current.root.current
    if (!root) return
    let g: Gesture | null = null
    let ignoreUntilLift = false
    let busy = false
    let alive = true

    const card = () => latest.current.card.current

    // Bumped by every write of the follow or exit styles. A snap-back clears its styles when it is
    // done, but only if nothing wrote styles since: a swipe that began during it owns them now.
    let generation = 0

    const style = (transform: string, opacity: number, ms: number, rootOpacity?: number) => {
      generation++
      const el = card()
      if (el) {
        el.style.transition = ms > 0 ? `transform ${ms}ms var(--ease), opacity ${ms}ms var(--ease)` : 'none'
        el.style.transform = transform
        el.style.opacity = String(opacity)
        el.style.willChange = 'transform'
      }
      if (rootOpacity !== undefined) {
        root.style.transition = ms > 0 ? `opacity ${ms}ms var(--ease)` : 'none'
        root.style.opacity = String(rootOpacity)
      }
    }
    const clear = () => {
      const el = card()
      if (el) {
        el.style.removeProperty('transition')
        el.style.removeProperty('transform')
        el.style.removeProperty('opacity')
        el.style.removeProperty('will-change')
      }
      root.style.removeProperty('transition')
      root.style.removeProperty('opacity')
    }
    const settle = async () => {
      style('translate3d(0,0,0)', 1, SNAP_MS, 1)
      const mine = generation
      await wait(SNAP_MS)
      if (alive && generation === mine) clear()
    }

    const run = async (outcome: Exclude<SwipeOutcome, 'snap'>) => {
      busy = true
      const { width, height } = root.getBoundingClientRect()
      const reduced = reducedMotion()
      try {
        if (outcome === 'close') {
          if (!reduced) {
            style(`translate3d(0,${height}px,0)`, 0.4, OUT_MS, 0)
            await wait(OUT_MS)
          }
          const ran = await latest.current.close()
          if (!ran && alive) await settle()
          return
        }
        const delta = outcome === 'next' ? 1 : -1
        if (!reduced) {
          style(`translate3d(${-delta * width * 0.3}px,0,0)`, 0, OUT_MS)
          await wait(OUT_MS)
        }
        const ran = await latest.current.step(delta)
        if (!alive) return
        if (!ran) {
          await settle()
          return
        }
        if (reduced) {
          clear()
          return
        }
        // The next file arrives from the side the swipe was heading to.
        style(`translate3d(${delta * width * 0.18}px,0,0)`, 0, 0)
        void card()?.getBoundingClientRect()
        style('translate3d(0,0,0)', 1, IN_MS)
        await wait(IN_MS)
        if (alive) clear()
      } finally {
        busy = false
      }
    }

    const abandon = () => {
      const was = g
      g = null
      was?.detach()
      if (was?.axis && !busy) void settle()
    }

    const onStart = (e: TouchEvent) => {
      if (e.touches.length > 1) {
        ignoreUntilLift = true
        abandon()
        return
      }
      ignoreUntilLift = false
      abandon()
      if (busy) return
      const touch = e.touches[0]
      const target = e.target instanceof Element ? e.target : null
      if (!touch || !target) return
      const ok = canStartSwipe({
        touches: e.touches.length,
        zoomed: pageZoomed(),
        targetBlocked: target.closest(BLOCKED) !== null,
        editorFocused: editorFocused(root),
      })
      // A dialog or sheet opened from the viewer lives in its own layer: its touches aren't ours.
      if (!ok || target.closest('[role="dialog"], [role="menu"]') !== root.closest('[role="dialog"]')) return
      // The rest of the touch is heard on the element it began on, which keeps receiving it even if
      // the content is swapped out underneath the finger (a viewer finishing its load).
      target.addEventListener('touchmove', onMove as EventListener, { passive: false })
      target.addEventListener('touchend', onEnd as EventListener, { passive: true })
      target.addEventListener('touchcancel', onCancel, { passive: true })
      g = {
        id: touch.identifier,
        x0: touch.clientX,
        y0: touch.clientY,
        scroll: scrollFacts(target, root),
        axis: null,
        dx: 0,
        dy: 0,
        samples: [{ x: touch.clientX, y: touch.clientY, t: e.timeStamp }],
        detach: () => {
          target.removeEventListener('touchmove', onMove as EventListener)
          target.removeEventListener('touchend', onEnd as EventListener)
          target.removeEventListener('touchcancel', onCancel)
        },
      }
    }

    const onMove = (e: TouchEvent) => {
      if (!g || ignoreUntilLift) return
      if (e.touches.length > 1 || pageZoomed()) {
        ignoreUntilLift = true
        abandon()
        return
      }
      const touch = Array.from(e.touches).find((t) => t.identifier === g!.id)
      if (!touch) return
      g.dx = touch.clientX - g.x0
      g.dy = touch.clientY - g.y0
      g.samples.push({ x: touch.clientX, y: touch.clientY, t: e.timeStamp })
      if (g.samples.length > 12) g.samples.shift()
      if (g.axis === null) {
        const axis = lockAxis(g.dx, g.dy, g.scroll)
        if (axis === null) return
        if (axis === 'none') {
          abandon()
          return
        }
        g.axis = axis
      }
      // The swipe is ours: the page must not pan underneath it.
      if (e.cancelable) e.preventDefault()
      if (reducedMotion()) return
      const { canPrev, canNext } = latest.current
      const { height } = root.getBoundingClientRect()
      if (g.axis === 'x') {
        style(`translate3d(${followOffset('x', g.dx, { canPrev, canNext })}px,0,0)`, 1, 0)
      } else {
        const off = followOffset('y', g.dy, { canPrev, canNext })
        style(`translate3d(0,${off}px,0)`, 1, 0, backdropOpacity(off, height))
      }
    }

    const onEnd = (e: TouchEvent) => {
      if (e.touches.length === 0) ignoreUntilLift = false
      const done = g
      g = null
      done?.detach()
      if (!done || !done.axis) return
      const { width, height } = root.getBoundingClientRect()
      const { vx, vy } = velocity(done.samples)
      const { canPrev, canNext } = latest.current
      const outcome = decideRelease({ axis: done.axis, dx: done.dx, dy: done.dy, vx, vy, width, height, canPrev, canNext })
      if (outcome === 'snap') void settle()
      else void run(outcome)
    }
    const onCancel = () => {
      ignoreUntilLift = false
      abandon()
    }

    root.addEventListener('touchstart', onStart, { passive: true })
    return () => {
      alive = false
      root.removeEventListener('touchstart', onStart)
      g?.detach()
      g = null
      clear()
    }
  }, [])
}
