import { act, cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'
import { openShortcutsHelp, ShortcutsHelp } from './ShortcutsHelp'

afterEach(cleanup)

const press = (target: Element | Window, init: KeyboardEventInit) => fireEvent.keyDown(target, init)

describe('ShortcutsHelp', () => {
  it('opens on ? and lists every group', async () => {
    render(<ShortcutsHelp />)
    expect(screen.queryByTestId('shortcuts-dialog')).toBeNull()
    act(() => void press(document.body, { key: '?', shiftKey: true }))
    expect(await screen.findByTestId('shortcuts-dialog')).toBeTruthy()
    expect(screen.getByRole('dialog', { name: 'Keyboard shortcuts' })).toBeTruthy()
    for (const title of ['Navigation', 'Selection', 'File actions', 'Viewer', 'Search']) {
      expect(screen.getByRole('heading', { name: title })).toBeTruthy()
    }
    expect(screen.getAllByText('Rename').length).toBeGreaterThan(0)
  })

  it('opens on Ctrl+/ and on Cmd+/', async () => {
    render(<ShortcutsHelp />)
    act(() => void press(document.body, { key: '/', ctrlKey: true }))
    expect(await screen.findByTestId('shortcuts-dialog')).toBeTruthy()
    cleanup()
    render(<ShortcutsHelp />)
    act(() => void press(document.body, { key: '/', metaKey: true }))
    expect(await screen.findByTestId('shortcuts-dialog')).toBeTruthy()
  })

  it('closes on Escape', async () => {
    render(<ShortcutsHelp />)
    act(() => void press(document.body, { key: '?' }))
    const dialog = await screen.findByRole('dialog', { name: 'Keyboard shortcuts' })
    fireEvent.keyDown(dialog, { key: 'Escape' })
    expect(screen.queryByTestId('shortcuts-dialog')).toBeNull()
  })

  it('does not open while typing in a field, an editor or a contenteditable', () => {
    render(
      <>
        <ShortcutsHelp />
        <input aria-label="name" />
        <textarea aria-label="notes" />
        <div contentEditable suppressContentEditableWarning aria-label="rich" />
        <div className="cm-editor">
          <div className="cm-content" contentEditable suppressContentEditableWarning data-testid="cm" />
        </div>
      </>,
    )
    for (const el of [screen.getByLabelText('name'), screen.getByLabelText('notes'), screen.getByLabelText('rich'), screen.getByTestId('cm')]) {
      act(() => void press(el, { key: '?', shiftKey: true }))
      act(() => void press(el, { key: '/', ctrlKey: true }))
    }
    expect(screen.queryByTestId('shortcuts-dialog')).toBeNull()
  })

  it('does not open over another dialog', () => {
    render(
      <>
        <ShortcutsHelp />
        <div role="dialog" aria-modal="true" aria-label="Other" />
      </>,
    )
    act(() => void press(document.body, { key: '?' }))
    expect(screen.queryByTestId('shortcuts-dialog')).toBeNull()
  })

  it('opens on Ctrl+Shift+/ (layouts where / needs Shift)', async () => {
    render(<ShortcutsHelp />)
    act(() => void press(document.body, { key: '/', ctrlKey: true, shiftKey: true }))
    expect(await screen.findByTestId('shortcuts-dialog')).toBeTruthy()
  })

  it('wins over a bubbling handler that took the key first, whatever order they were added in', async () => {
    // A stand-in for the folder view's type-to-select: it registers before the help does, takes
    // every printable key, and stands down only for a key somebody already handled.
    const taken: string[] = []
    const typeToSelect = (e: KeyboardEvent) => {
      if (e.defaultPrevented) return
      taken.push(e.key)
      e.preventDefault()
    }
    window.addEventListener('keydown', typeToSelect)
    try {
      render(<ShortcutsHelp />)
      act(() => void press(document.body, { key: '?', shiftKey: true }))
      expect(await screen.findByTestId('shortcuts-dialog')).toBeTruthy()
      expect(taken).toEqual([])
    } finally {
      window.removeEventListener('keydown', typeToSelect)
    }
  })

  it('leaves the key to the other handler while typing, and for ordinary letters', () => {
    const taken: string[] = []
    const typeToSelect = (e: KeyboardEvent) => {
      if (!e.defaultPrevented) taken.push(e.key)
    }
    window.addEventListener('keydown', typeToSelect)
    try {
      render(
        <>
          <ShortcutsHelp />
          <input aria-label="name" />
        </>,
      )
      act(() => void press(screen.getByLabelText('name'), { key: '?', shiftKey: true }))
      act(() => void press(document.body, { key: 'a' }))
      expect(screen.queryByTestId('shortcuts-dialog')).toBeNull()
      expect(taken).toEqual(['?', 'a'])
    } finally {
      window.removeEventListener('keydown', typeToSelect)
    }
  })

  it('opens from openShortcutsHelp()', async () => {
    render(<ShortcutsHelp />)
    act(() => openShortcutsHelp())
    expect(await screen.findByTestId('shortcuts-dialog')).toBeTruthy()
  })
})
