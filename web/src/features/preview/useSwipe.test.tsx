import { act, cleanup, render } from '@testing-library/react'
import { useRef } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { useSwipe } from './useSwipe'

const step = vi.fn(async () => true)
const close = vi.fn(async () => true)

function Viewer() {
  const root = useRef<HTMLDivElement>(null)
  const card = useRef<HTMLDivElement>(null)
  useSwipe({ root, card, canPrev: true, canNext: true, step, close })
  return (
    <div ref={root} data-testid="root">
      <div ref={card} data-testid="card">
        <span data-testid="content">content</span>
      </div>
    </div>
  )
}

let clock = 0
function touch(target: Element, type: 'touchstart' | 'touchmove' | 'touchend', x: number, y = 100) {
  clock += 16
  const e = new Event(type, { bubbles: true, cancelable: true })
  const list = type === 'touchend' ? [] : [{ identifier: 1, clientX: x, clientY: y }]
  Object.defineProperty(e, 'touches', { value: list })
  Object.defineProperty(e, 'timeStamp', { value: clock })
  act(() => {
    target.dispatchEvent(e)
  })
}

const tick = (ms: number) =>
  act(async () => {
    await vi.advanceTimersByTimeAsync(ms)
  })

/** A short horizontal drag that is released before it commits: the content snaps back. */
function shortDrag(target: Element) {
  touch(target, 'touchstart', 100)
  touch(target, 'touchmove', 120)
  touch(target, 'touchmove', 130)
  touch(target, 'touchend', 130)
}

beforeEach(() => {
  vi.useFakeTimers()
  step.mockClear()
  close.mockClear()
  // Not the reduced-motion case: the content follows the finger.
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener: () => undefined, removeEventListener: () => undefined }))
})
afterEach(() => {
  cleanup()
  vi.useRealTimers()
  vi.unstubAllGlobals()
})

describe('useSwipe', () => {
  it('follows the finger and clears its styles after the snap-back', async () => {
    const { getByTestId } = render(<Viewer />)
    const card = getByTestId('card')
    shortDrag(getByTestId('content'))
    expect(card.style.transform).toBe('translate3d(0px, 0px, 0px)')
    await tick(200)
    expect(card.style.transform).toBe('')
    expect(card.style.opacity).toBe('')
    expect(step).not.toHaveBeenCalled()
  })

  it('a swipe begun during a snap-back keeps its follow transform when the snap-back ends', async () => {
    const { getByTestId } = render(<Viewer />)
    const card = getByTestId('card')
    const content = getByTestId('content')
    shortDrag(content)
    await tick(100)
    // The next gesture starts half-way through the snap-back and is still going when it ends.
    touch(content, 'touchstart', 100)
    touch(content, 'touchmove', 115)
    clock += 200 // Slow, so lifting the finger isn't a flick.
    touch(content, 'touchmove', 140)
    expect(card.style.transform).toBe('translate3d(40px, 0px, 0px)')
    await tick(150)
    expect(card.style.transform).toBe('translate3d(40px, 0px, 0px)')
    // Letting go short of the threshold snaps it back and clears as usual.
    touch(content, 'touchend', 140)
    await tick(200)
    expect(card.style.transform).toBe('')
  })
})
