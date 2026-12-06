import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { DetailsSheet } from './DetailsSheet'
import { file, installHub, node } from './testHelpers'

afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

function Harness({ onClose }: { onClose: () => void }) {
  return (
    <>
      <button type="button">Actions</button>
      <DetailsSheet node={node} entry={file('report.pdf', { category: 'document' })} onClose={onClose} />
    </>
  )
}

describe('DetailsSheet', () => {
  it('is a modal dialog named for the item, with its details', async () => {
    installHub()
    render(<Harness onClose={() => undefined} />)
    const dialog = screen.getByRole('dialog', { name: 'Details of report.pdf' })
    expect(dialog.getAttribute('aria-modal')).toBe('true')
    expect(await screen.findByText('alice (group staff)')).toBeTruthy()
    expect(screen.getByTestId('details-name').textContent).toBe('report.pdf')
    expect(screen.getAllByRole('tab')).toHaveLength(2)
  })

  it('closes when its Location link is followed', async () => {
    installHub()
    const onClose = vi.fn()
    render(<Harness onClose={onClose} />)
    fireEvent.click(await screen.findByTestId('details-location').then((dd) => dd.querySelector('a')!))
    expect(onClose).toHaveBeenCalled()
  })

  it('moves focus into the sheet and gives it back', () => {
    installHub()
    const opener = document.createElement('button')
    document.body.append(opener)
    opener.focus()
    const { unmount } = render(<Harness onClose={() => undefined} />)
    expect(screen.getByRole('dialog').contains(document.activeElement)).toBe(true)
    unmount()
    expect(document.activeElement).toBe(opener)
    opener.remove()
  })

  it('keeps Tab inside the sheet', () => {
    installHub()
    render(<Harness onClose={() => undefined} />)
    const dialog = screen.getByRole('dialog')
    const close = screen.getByRole('button', { name: 'Close details' })
    const focusable = [...dialog.querySelectorAll<HTMLElement>('a[href], button:not([disabled]), [tabindex]:not([tabindex="-1"])')]
    const last = focusable[focusable.length - 1]!
    const first = focusable[0]!
    expect(first).toBe(close)
    last.focus()
    fireEvent.keyDown(last, { key: 'Tab' })
    expect(document.activeElement).toBe(first)
    fireEvent.keyDown(first, { key: 'Tab', shiftKey: true })
    expect(document.activeElement).toBe(last)
  })

  it('closes on Escape, the X and the backdrop, but not on a tap inside', () => {
    installHub()
    const onClose = vi.fn()
    render(<Harness onClose={onClose} />)
    fireEvent.mouseDown(screen.getByRole('dialog'))
    expect(onClose).not.toHaveBeenCalled()
    fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' })
    expect(onClose).toHaveBeenCalledTimes(1)
    fireEvent.click(screen.getByRole('button', { name: 'Close details' }))
    expect(onClose).toHaveBeenCalledTimes(2)
    fireEvent.mouseDown(screen.getByTestId('details-sheet-backdrop'))
    expect(onClose).toHaveBeenCalledTimes(3)
  })
})
