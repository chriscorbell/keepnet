import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { navigate } from './location'
import { registerUnsavedEdit, setDiscardAsker } from './unsaved'

const nextTick = () => new Promise((r) => setTimeout(r, 20))

let off: Array<() => void> = []
beforeEach(() => {
  window.history.replaceState({ keepnetIdx: 0 }, '', '/')
})
afterEach(() => {
  for (const f of off) f()
  off = []
})

describe('navigate', () => {
  it('pushes and replaces without asking when nothing is unsaved', () => {
    const ask = vi.fn(async () => false)
    off.push(setDiscardAsker(ask))
    navigate('/a')
    navigate('/b', { replace: true })
    expect(window.location.pathname).toBe('/b')
    expect(ask).not.toHaveBeenCalled()
  })

  it('asks while an edit is unsaved, and only goes when allowed', async () => {
    off.push(registerUnsavedEdit({ node: 'n', path: '/x', name: 'x' }))
    const ask = vi.fn(async () => false)
    off.push(setDiscardAsker(ask))
    navigate('/a')
    await nextTick()
    expect(ask).toHaveBeenCalledTimes(1)
    expect(window.location.pathname).toBe('/')
    ask.mockResolvedValue(true)
    navigate('/a')
    await vi.waitFor(() => expect(window.location.pathname).toBe('/a'))
  })
})

describe('the back button', () => {
  it('is undone when the user keeps the edit, and goes through when they discard it', async () => {
    navigate('/one')
    navigate('/two')
    expect(window.location.pathname).toBe('/two')
    const heard = vi.fn()
    window.addEventListener('popstate', heard)
    off.push(() => window.removeEventListener('popstate', heard))
    off.push(registerUnsavedEdit({ node: 'n', path: '/x', name: 'x' }))
    const ask = vi.fn(async () => false)
    off.push(setDiscardAsker(ask))

    window.history.back()
    await vi.waitFor(() => expect(ask).toHaveBeenCalledTimes(1))
    await vi.waitFor(() => expect(window.location.pathname).toBe('/two'))
    expect(heard).not.toHaveBeenCalled() // the app never saw the trip

    ask.mockResolvedValue(true)
    window.history.back()
    await vi.waitFor(() => expect(window.location.pathname).toBe('/one'))
    expect(heard).toHaveBeenCalled()
  })
})
