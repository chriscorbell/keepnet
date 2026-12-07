import { describe, expect, it } from 'vitest'
import { backdropOpacity, canStartSwipe, decideRelease, followOffset, lockAxis, rubberBand, velocity, type ReleaseFacts } from './swipe'

const free = { scrollsX: false, scrollsY: false }
const both = { canPrev: true, canNext: true }

describe('canStartSwipe', () => {
  const ok = { touches: 1, zoomed: false, targetBlocked: false, editorFocused: false }
  it('allows one finger on plain content', () => {
    expect(canStartSwipe(ok)).toBe(true)
  })
  it('never starts with two fingers (a pinch), while the page is zoomed, in blocked content, or with an editor focused', () => {
    expect(canStartSwipe({ ...ok, touches: 2 })).toBe(false)
    expect(canStartSwipe({ ...ok, zoomed: true })).toBe(false)
    expect(canStartSwipe({ ...ok, targetBlocked: true })).toBe(false)
    expect(canStartSwipe({ ...ok, editorFocused: true })).toBe(false)
  })
})

describe('lockAxis', () => {
  it('waits until the finger has moved a little', () => {
    expect(lockAxis(3, 2, free)).toBeNull()
  })
  it('locks horizontal and vertical (down) movement', () => {
    expect(lockAxis(20, 4, free)).toBe('x')
    expect(lockAxis(-20, 4, free)).toBe('x')
    expect(lockAxis(2, 20, free)).toBe('y')
  })
  it('leaves an upward movement to the page', () => {
    expect(lockAxis(2, -20, free)).toBe('none')
  })
  it('leaves sideways movement to content that scrolls sideways, and downward movement to content that scrolls', () => {
    expect(lockAxis(30, 2, { scrollsX: true, scrollsY: false })).toBe('none')
    expect(lockAxis(2, 30, { scrollsX: false, scrollsY: true })).toBe('none')
    // Content that only scrolls down still steps sideways, and one that only scrolls sideways can still close.
    expect(lockAxis(30, 2, { scrollsX: false, scrollsY: true })).toBe('x')
    expect(lockAxis(2, 30, { scrollsX: true, scrollsY: false })).toBe('y')
  })
  it('keeps waiting on a diagonal, then gives up', () => {
    expect(lockAxis(12, 12, free)).toBeNull()
    expect(lockAxis(24, 24, free)).toBe('none')
  })
})

describe('followOffset', () => {
  it('follows the finger toward a file that exists', () => {
    expect(followOffset('x', -80, both)).toBe(-80)
    expect(followOffset('x', 80, both)).toBe(80)
  })
  it('resists toward a file that does not exist (last file going next, first going previous)', () => {
    const last = followOffset('x', -200, { canPrev: true, canNext: false })
    expect(last).toBeLessThan(0)
    expect(Math.abs(last)).toBeLessThan(80)
    expect(Math.abs(followOffset('x', 200, { canPrev: false, canNext: true }))).toBeLessThan(80)
    expect(followOffset('x', 80, { canPrev: true, canNext: false })).toBe(80)
  })
  it('caps the rubber band', () => {
    expect(rubberBand(10_000)).toBe(72)
    expect(rubberBand(-10_000)).toBe(-72)
  })
  it('only moves down when closing', () => {
    expect(followOffset('y', 90, both)).toBe(90)
    expect(followOffset('y', -40, both)).toBe(0)
  })
})

describe('backdropOpacity', () => {
  it('fades as the content goes down, with a floor', () => {
    expect(backdropOpacity(0, 800)).toBe(1)
    expect(backdropOpacity(400, 800)).toBeCloseTo(0.5)
    expect(backdropOpacity(800, 800)).toBe(0.3)
    expect(backdropOpacity(-50, 800)).toBe(1)
  })
})

describe('decideRelease', () => {
  const base: ReleaseFacts = { axis: 'x', dx: 0, dy: 0, vx: 0, vy: 0, width: 400, height: 800, ...both }
  it('steps past a quarter of the width: left is next, right is previous', () => {
    expect(decideRelease({ ...base, dx: -120 })).toBe('next')
    expect(decideRelease({ ...base, dx: 120 })).toBe('prev')
  })
  it('snaps back below the distance with no speed', () => {
    expect(decideRelease({ ...base, dx: -70 })).toBe('snap')
    expect(decideRelease({ ...base, dx: 20 })).toBe('snap')
  })
  it('steps on a short quick flick, but not on a tiny one', () => {
    expect(decideRelease({ ...base, dx: -45, vx: -0.8 })).toBe('next')
    expect(decideRelease({ ...base, dx: 45, vx: 0.8 })).toBe('prev')
    expect(decideRelease({ ...base, dx: -10, vx: -2 })).toBe('snap')
  })
  it('never steps past the first or last file', () => {
    expect(decideRelease({ ...base, dx: -200, canNext: false })).toBe('snap')
    expect(decideRelease({ ...base, dx: 200, canPrev: false })).toBe('snap')
  })
  it('closes on a long or quick swipe down, and snaps back otherwise', () => {
    const down: ReleaseFacts = { ...base, axis: 'y' }
    expect(decideRelease({ ...down, dy: 200 })).toBe('close')
    expect(decideRelease({ ...down, dy: 60, vy: 0.9 })).toBe('close')
    expect(decideRelease({ ...down, dy: 60, vy: 0.1 })).toBe('snap')
    expect(decideRelease({ ...down, dy: 10, vy: 3 })).toBe('snap')
  })
})

describe('velocity', () => {
  it('is distance over time between the last samples', () => {
    const v = velocity([
      { x: 0, y: 0, t: 0 },
      { x: -50, y: 0, t: 50 },
      { x: -100, y: 4, t: 100 },
    ])
    expect(v.vx).toBeCloseTo(-1)
    expect(v.vy).toBeCloseTo(0.08)
  })
  it('is zero after a pause (nothing within the window), and for one sample', () => {
    expect(velocity([{ x: 0, y: 0, t: 0 }])).toEqual({ vx: 0, vy: 0 })
    expect(velocity([])).toEqual({ vx: 0, vy: 0 })
    const v = velocity([
      { x: 0, y: 0, t: 0 },
      { x: 300, y: 0, t: 200 },
      { x: 301, y: 0, t: 300 },
    ])
    expect(v).toEqual({ vx: 0, vy: 0 })
  })
})
