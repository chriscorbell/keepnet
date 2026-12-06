import { cleanup, fireEvent, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { resetCapabilities } from './capabilities'
import { mockHub, mount, press, quickName, selected, installLayoutBox } from './testHub'
import { thumbQueue } from './thumbQueue'

vi.mock('../fileops/useFileOps', async () => ({ useFileOps: (await import('../browser/testDoubles')).useFakeFileOps }))
vi.mock('../fileops/dnd', async (orig) => ({
  ...(await orig<object>()),
  useDropTarget: (await import('../browser/testDoubles')).useIdleDropTarget,
}))
vi.mock('../upload/UploadButton', async () => ({ UploadButton: (await import('../browser/testDoubles')).FakeUploadButton }))

vi.mock('./viewers/pdf/PdfViewer', () => ({ default: () => <div data-testid="pdf-viewer" data-quicklook-content /> }))
vi.mock('./viewers/text/TextViewer', () => ({
  default: () => <input data-testid="text-viewer" data-quicklook-content aria-label="Fake editor" />,
}))
vi.mock('./viewers/markdown/MarkdownViewer', () => ({ default: () => <div data-testid="markdown-viewer" /> }))

installLayoutBox()

beforeEach(() => {
  window.localStorage.clear()
  window.history.replaceState(null, '', '/n/node-a/data')
  resetCapabilities()
  thumbQueue.clear()
})
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

describe('quick look keyboard', () => {
  it('Space opens the panel for the focused file and Space closes it', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press(' ')
    expect(screen.queryByTestId('quicklook')).toBeNull() // nothing focused yet

    press('ArrowDown')
    press('ArrowDown')
    expect(selected()).toEqual(['/data/a.png'])
    press(' ')
    expect(quickName()).toBe('a.png')
    expect(screen.getByRole('complementary', { name: 'Quick look: a.png' })).toBeTruthy()
    press(' ')
    expect(screen.queryByTestId('quicklook')).toBeNull()
  })

  it('arrows keep moving the cursor and the panel follows it; Left and Right step in the list', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    press('ArrowDown')
    press(' ')
    expect(quickName()).toBe('a.png')
    press('ArrowDown')
    expect(selected()).toEqual(['/data/b.txt'])
    expect(quickName()).toBe('b.txt')
    press('ArrowUp')
    expect(quickName()).toBe('a.png')
    press('ArrowRight')
    expect(quickName()).toBe('b.txt')
    press('ArrowLeft')
    expect(quickName()).toBe('a.png')
    // The header buttons step too, and stop at the ends.
    fireEvent.click(screen.getByTestId('quicklook-next'))
    expect(quickName()).toBe('b.txt')
    press('ArrowDown')
    expect((screen.getByTestId('quicklook-next') as HTMLButtonElement).disabled).toBe(true)
  })

  it('Escape closes quick look first, then clears the selection', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    press('ArrowDown')
    press(' ')
    press('Escape')
    expect(screen.queryByTestId('quicklook')).toBeNull()
    expect(selected()).toEqual(['/data/a.png'])
    press('Escape')
    expect(selected()).toEqual([])
  })

  it('Space still toggles it after a mouse click left focus on a file name', async () => {
    mockHub()
    mount()
    const rows = await screen.findAllByTestId('file-row')
    const row = rows[1]!
    fireEvent.click(row)
    const link = row.querySelector('a')!
    expect(link).toBeTruthy()
    link.focus()
    expect(document.activeElement).toBe(link)
    press(' ', {}, link)
    expect(quickName()).toBe('a.png')
    expect(document.activeElement).toBe(screen.getByRole('grid', { name: 'Files' }))
    press(' ', {}, link)
    expect(screen.queryByTestId('quicklook')).toBeNull()
  })

  it('Space on a button is the button’s own', async () => {
    mockHub()
    mount()
    const rows = await screen.findAllByTestId('file-row')
    fireEvent.click(rows[1]!)
    const button = screen.getAllByRole('button')[0]!
    press(' ', {}, button)
    expect(screen.queryByTestId('quicklook')).toBeNull()
  })

  it('the close button closes it and puts focus back on the list', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    press(' ')
    fireEvent.click(screen.getByRole('button', { name: 'Close quick look' }))
    expect(screen.queryByTestId('quicklook')).toBeNull()
    expect(document.activeElement).toBe(screen.getByRole('grid', { name: 'Files' }))
  })

  it('leaves arrows and Space to a viewer that has focus, but Escape still closes', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    press('ArrowDown')
    press('ArrowDown')
    press(' ')
    expect(quickName()).toBe('b.txt')
    const editor = await screen.findByTestId('text-viewer')
    press('ArrowDown', {}, editor)
    press('ArrowUp', {}, editor)
    press(' ', {}, editor)
    expect(selected()).toEqual(['/data/b.txt'])
    expect(quickName()).toBe('b.txt')
    press('Escape', {}, editor)
    expect(screen.queryByTestId('quicklook')).toBeNull()
  })

  it('does not close when a viewer handled Escape itself', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    press('ArrowDown')
    press('ArrowDown')
    press(' ')
    const editor = await screen.findByTestId('text-viewer')
    editor.addEventListener('keydown', (e) => e.preventDefault())
    press('Escape', {}, editor)
    expect(screen.getByTestId('quicklook')).toBeTruthy()
  })

  it('shows folders as metadata without asking the hub for a preview', async () => {
    const hub = mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    press(' ')
    expect(quickName()).toBe('docs')
    expect(await screen.findByTestId('preview-metadata')).toBeTruthy()
    await new Promise((r) => setTimeout(r, 150))
    expect(hub.infoRequests).toEqual([])
    expect(screen.getByTestId('quicklook-download').getAttribute('href')).toContain('/zip?path=%2Fdata%2Fdocs')
  })
})

describe('preview info', () => {
  it('asks once the cursor settles and aborts the request for a file it left', async () => {
    const hub = mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    press('ArrowDown')
    press(' ')
    press('ArrowDown')
    // The first file was left before the debounce ended, so only the second is requested.
    await waitFor(() => expect(hub.infoRequests.map((r) => r.path)).toEqual(['/data/b.txt']))

    press('ArrowDown')
    await waitFor(() => expect(hub.infoRequests).toHaveLength(2))
    expect(hub.infoRequests.map((r) => r.path)).toEqual(['/data/b.txt', '/data/c.pdf'])
  })

  it('shows the hub’s reason when a preview is unavailable', async () => {
    mockHub((path) => (path.endsWith('c.pdf') ? { kind: 'office', unavailable: 'Office previews need LibreOffice, which this hub doesn’t have.' } : {}))
    mount()
    await screen.findAllByTestId('file-row')
    press('End')
    press(' ')
    const message = await screen.findByTestId('preview-message')
    expect(message.textContent).toContain('need LibreOffice')
    expect(screen.getByTestId('preview-download-button')).toBeTruthy()
  })

  it('explains a failed lookup and still offers the download', async () => {
    mockHub(() => null)
    mount()
    await screen.findAllByTestId('file-row')
    press('End')
    press(' ')
    const message = await screen.findByTestId('preview-message')
    expect(message.textContent).toMatch(/not found/i)
    expect(screen.getByTestId('preview-download-button').getAttribute('href')).toBe('/api/v1/nodes/node-a/raw/data/c.pdf?download=1')
  })

  it('offers a raw link only for kinds the browser shows itself', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    press('ArrowDown')
    press(' ')
    const link = await screen.findByTestId('quicklook-open-raw')
    expect(link.getAttribute('href')).toBe('/api/v1/nodes/node-a/raw/data/a.png')
    expect(link.getAttribute('target')).toBe('_blank')
    expect(link.getAttribute('rel')).toContain('noopener')
    press('ArrowDown')
    await screen.findByTestId('text-viewer')
    expect(screen.queryByTestId('quicklook-open-raw')).toBeNull()
  })

  it('doesn’t offer a raw link for a PDF (raw responses are sandboxed, so the browser won’t render it)', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('End')
    press(' ')
    await screen.findByTestId('pdf-viewer')
    expect(screen.queryByTestId('quicklook-open-raw')).toBeNull()
    expect(screen.getByTestId('quicklook-download')).toBeTruthy()
  })
})

describe('phone layout', () => {
  it('opens a full-screen dialog on tap, and Escape inside it closes it', async () => {
    vi.stubGlobal('matchMedia', (query: string) => ({
      matches: query.includes('max-width: 767px'),
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
    }))
    mockHub()
    mount()
    const rows = await screen.findAllByTestId('file-row')
    fireEvent.click(rows[1]!)
    const dialog = await screen.findByRole('dialog', { name: 'Quick look: a.png' })
    expect(dialog.getAttribute('aria-modal')).toBe('true')
    expect(document.activeElement).toBe(dialog)
    fireEvent.keyDown(dialog, { key: 'ArrowDown' })
    expect(quickName()).toBe('b.txt')
    fireEvent.keyDown(dialog, { key: 'Escape' })
    expect(screen.queryByTestId('quicklook')).toBeNull()
  })

  it('a short touch screen (a phone on its side) gets the full-screen layout too', async () => {
    vi.stubGlobal('matchMedia', (query: string) => ({
      matches: query.includes('(pointer: coarse) and (max-height: 500px)'),
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
    }))
    mockHub()
    mount()
    const rows = await screen.findAllByTestId('file-row')
    fireEvent.click(rows[1]!)
    fireEvent.keyDown(screen.getAllByTestId('file-list')[0]!, { key: ' ' })
    expect(await screen.findByRole('dialog', { name: 'Quick look: a.png' })).toBeTruthy()
  })

  it('follows the visible part of the screen while a keyboard covers the rest', async () => {
    vi.stubGlobal('matchMedia', (query: string) => ({
      matches: query.includes('max-width: 767px'),
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
    }))
    const target = new EventTarget()
    const vv = Object.assign(target, { height: 800, offsetTop: 0, scale: 1 })
    vi.stubGlobal('visualViewport', vv)
    vi.stubGlobal('innerHeight', 800)
    mockHub()
    mount()
    const rows = await screen.findAllByTestId('file-row')
    fireEvent.click(rows[1]!)
    const dialog = await screen.findByRole('dialog', { name: 'Quick look: a.png' })
    expect(dialog.style.getPropertyValue('--ql-height')).toBe('')
    vv.height = 480
    vv.offsetTop = 12
    vv.dispatchEvent(new Event('resize'))
    expect(dialog.style.getPropertyValue('--ql-height')).toBe('480px')
    expect(dialog.style.getPropertyValue('--ql-top')).toBe('12px')
    vv.height = 800
    vv.dispatchEvent(new Event('resize'))
    expect(dialog.style.getPropertyValue('--ql-height')).toBe('')
  })
})
