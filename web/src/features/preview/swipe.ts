/**
 * The decisions behind swiping in the viewer on a touch screen, kept pure so they can be tested
 * without a DOM: whether a touch may start a swipe at all, which way it is going, how far the
 * content follows the finger, and what lifting the finger does.
 */

/** Movement (px) before the gesture picks a direction. */
export const LOCK_DISTANCE = 8
/** Past this much movement with no clear direction (a diagonal), the gesture is left alone. */
export const GIVE_UP_DISTANCE = 28
/** One direction must beat the other by this factor. */
export const AXIS_RATIO = 1.2
/** A horizontal swipe commits past this fraction of the width (or the minimum, whichever is more)... */
export const STEP_FRACTION = 0.25
export const STEP_MIN = 60
/** ...or with this speed (px/ms) once it has moved at least `FLICK_MIN` px. */
export const STEP_VELOCITY = 0.45
export const FLICK_MIN = 32
/** Swiping down closes past this fraction of the height (or the minimum)... */
export const CLOSE_FRACTION = 0.2
export const CLOSE_MIN = 80
/** ...or with this speed once it has moved at least `FLICK_MIN` px. */
export const CLOSE_VELOCITY = 0.5

export interface StartFacts {
  /** Fingers on the screen, this one included. */
  touches: number
  /** The page is pinch-zoomed (`visualViewport.scale` above 1). */
  zoomed: boolean
  /** The touch began in something that handles drags itself: an editor, a field, a player's controls, a button, a zoomed image. */
  targetBlocked: boolean
  /** A text field or editor holds the keyboard focus. */
  editorFocused: boolean
}

/** Whether a touch may start a swipe. Two fingers are a pinch; zoomed content pans instead; editors keep their gestures. */
export function canStartSwipe(f: StartFacts): boolean {
  return f.touches === 1 && !f.zoomed && !f.targetBlocked && !f.editorFocused
}

export interface ScrollFacts {
  /** Something under the finger (up to the viewer) scrolls sideways, e.g. a zoomed PDF or a wide code block. */
  scrollsX: boolean
  /** Something under the finger scrolls up and down (a long text, a PDF). */
  scrollsY: boolean
}

export type Axis = 'x' | 'y'

/**
 * Which way the gesture goes once it has moved: `x` (stepping), `y` (closing: only downward, and only
 * where nothing scrolls vertically), `none` (leave it to the page: a vertical scroll, a diagonal, a
 * sideways pan inside scrolling content) or null while it is still too short to tell.
 */
export function lockAxis(dx: number, dy: number, scroll: ScrollFacts): Axis | 'none' | null {
  const ax = Math.abs(dx)
  const ay = Math.abs(dy)
  const moved = Math.hypot(dx, dy)
  if (moved < LOCK_DISTANCE) return null
  if (ax > ay * AXIS_RATIO) return scroll.scrollsX ? 'none' : 'x'
  if (ay > ax * AXIS_RATIO) return dy > 0 && !scroll.scrollsY ? 'y' : 'none'
  return moved >= GIVE_UP_DISTANCE ? 'none' : null
}

/** What the viewer's step has to give. */
export interface StepFacts {
  canPrev: boolean
  canNext: boolean
}

/** Dragging past the first or last file pulls with a rubber band: a fraction of the movement, capped. */
export function rubberBand(delta: number, max = 72): number {
  const sign = Math.sign(delta)
  const d = Math.abs(delta)
  return sign * Math.min(max, d * 0.35)
}

/**
 * How far the content is offset while the finger is at `delta` (horizontal for stepping, vertical for closing).
 * Dragging toward a file that doesn't exist (left on the last, right on the first) resists; closing only goes down.
 */
export function followOffset(axis: Axis, delta: number, steps: StepFacts): number {
  if (axis === 'y') return Math.max(0, delta)
  if ((delta < 0 && !steps.canNext) || (delta > 0 && !steps.canPrev)) return rubberBand(delta)
  return delta
}

/** How much of the backdrop is left while closing: 1 at rest, down to a floor as the content reaches the bottom. */
export function backdropOpacity(dy: number, height: number): number {
  if (height <= 0) return 1
  return Math.max(0.3, 1 - Math.max(0, dy) / height)
}

export type SwipeOutcome = 'next' | 'prev' | 'close' | 'snap'

export interface ReleaseFacts extends StepFacts {
  axis: Axis
  dx: number
  dy: number
  /** Speed at the end, px/ms, signed like dx and dy. */
  vx: number
  vy: number
  width: number
  height: number
}

/** What lifting the finger does: left goes to the next file, right to the previous, down closes; anything short snaps back. */
export function decideRelease(f: ReleaseFacts): SwipeOutcome {
  if (f.axis === 'y') {
    const far = f.dy >= Math.max(CLOSE_MIN, f.height * CLOSE_FRACTION)
    const quick = f.vy >= CLOSE_VELOCITY && f.dy >= FLICK_MIN
    return far || quick ? 'close' : 'snap'
  }
  const far = Math.abs(f.dx) >= Math.max(STEP_MIN, f.width * STEP_FRACTION)
  const quick = Math.abs(f.vx) >= STEP_VELOCITY && Math.abs(f.dx) >= FLICK_MIN
  if (!far && !quick) return 'snap'
  // Which way: a flick that reversed at the end counts by its last direction.
  const toNext = (quick && !far ? f.vx : f.dx) < 0
  if (toNext) return f.canNext ? 'next' : 'snap'
  return f.canPrev ? 'prev' : 'snap'
}

export interface Sample {
  x: number
  y: number
  t: number
}

/** Speed (px/ms) from the last samples within `windowMs` of the final one; 0 with fewer than two. */
export function velocity(samples: readonly Sample[], windowMs = 90): { vx: number; vy: number } {
  const last = samples.at(-1)
  if (!last) return { vx: 0, vy: 0 }
  const first = samples.find((s) => last.t - s.t <= windowMs && s !== last)
  if (!first || last.t === first.t) return { vx: 0, vy: 0 }
  const dt = last.t - first.t
  return { vx: (last.x - first.x) / dt, vy: (last.y - first.y) / dt }
}
