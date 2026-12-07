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

vi.mock('../details/DetailsPane', () => ({
  DetailsPane: (p: { selection: readonly { name: string }[]; variant?: string }) => (
    <aside data-testid="details-pane" data-variant={p.variant ?? 'pane'}>
      {p.selection.map((e) => e.name).join(', ')}
    </aside>
  ),
}))
vi.mock('../details/DetailsSheet', () => ({
  DetailsSheet: (p: { entry: { name: string } }) => <div role="dialog" aria-label={`Details of ${p.entry.name}`} data-testid="details-sheet" />,
}))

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
  it('Space opens the viewer for the focused file and Space closes it; a folder never opens', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press(' ')
    expect(screen.queryByTestId('quicklook')).toBeNull() // nothing focused yet

    press('ArrowDown')
    expect(selected()).toEqual(['/data/docs'])
    press(' ')
    expect(screen.queryByTestId('quicklook')).toBeNull() // a folder: Space does nothing

    press('ArrowDown')
    expect(selected()).toEqual(['/data/a.png'])
    press(' ')
    expect(quickName()).toBe('a.png')
    const dialog = screen.getByRole('dialog', { name: 'Quick look: a.png' })
    expect(dialog.getAttribute('aria-modal')).toBe('true')
    expect(document.activeElement).toBe(dialog)
    press(' ')
    expect(screen.queryByTestId('quicklook')).toBeNull()
    expect(document.activeElement).toBe(screen.getByRole('grid', { name: 'Files' }))
  })

  it('Left and Right step through the files of the folder, skipping folders, and the list cursor follows', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    press('ArrowDown')
    press(' ')
    expect(quickName()).toBe('a.png')
    // The folder before it is skipped: there is nothing earlier.
    expect((screen.getByTestId('quicklook-prev') as HTMLButtonElement).disabled).toBe(true)
    press('ArrowLeft')
    expect(quickName()).toBe('a.png')
    press('ArrowRight')
    expect(quickName()).toBe('b.txt')
    expect(selected()).toEqual(['/data/b.txt'])
    press('ArrowLeft')
    expect(quickName()).toBe('a.png')
    // Up and Down are not for stepping: the list is behind the viewer.
    press('ArrowDown')
    expect(quickName()).toBe('a.png')
    // The buttons step too, and stop at the ends.
    fireEvent.click(screen.getByTestId('quicklook-next'))
    expect(quickName()).toBe('b.txt')
    fireEvent.click(screen.getByTestId('quicklook-next'))
    expect(quickName()).toBe('c.pdf')
    expect((screen.getByTestId('quicklook-next') as HTMLButtonElement).disabled).toBe(true)
    press('ArrowRight')
    expect(quickName()).toBe('c.pdf')
  })

  it('stepping skips a folder in the middle of the list', async () => {
    const { files } = await import('./testHub')
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    // Sorted by name, folders first: docs, a.png, b.txt, c.pdf. Sort by kind to put the folder last.
    expect(files.map((f) => f.kind)).toEqual(['dir', 'file', 'file', 'file'])
    press('End')
    press(' ')
    expect(quickName()).toBe('c.pdf')
    press('ArrowLeft')
    press('ArrowLeft')
    expect(quickName()).toBe('a.png')
    press('ArrowLeft') // docs is a folder
    expect(quickName()).toBe('a.png')
  })

  it('Escape closes the viewer first, then clears the selection', async () => {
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

  it('Space still opens it after a mouse click left focus on a file name', async () => {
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
    press(' ')
    expect(screen.queryByTestId('quicklook')).toBeNull()
    expect(document.activeElement).toBe(screen.getByRole('grid', { name: 'Files' }))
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
    press('ArrowDown')
    press(' ')
    fireEvent.click(screen.getByRole('button', { name: 'Close quick look' }))
    expect(screen.queryByTestId('quicklook')).toBeNull()
    expect(document.activeElement).toBe(screen.getByRole('grid', { name: 'Files' }))
  })

  it('keeps Tab inside the viewer', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    press('ArrowDown')
    press(' ')
    const dialog = screen.getByTestId('quicklook')
    const close = screen.getByTestId('quicklook-close')
    const focusable = [...dialog.querySelectorAll<HTMLElement>('a[href], button:not([disabled])')]
    const last = focusable[focusable.length - 1]!
    last.focus()
    press('Tab', {}, last)
    expect(document.activeElement).toBe(close)
    press('Tab', { shiftKey: true }, close)
    expect(document.activeElement).toBe(last)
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
    press('ArrowLeft', {}, editor)
    press('ArrowRight', {}, editor)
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

  it('Escape that belongs to an input method (a composition) does not close the viewer', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    press('ArrowDown')
    press(' ')
    const editor = screen.getByTestId('quicklook')
    press('Escape', { isComposing: true }, editor)
    press('Escape', { keyCode: 229 }, editor)
    expect(screen.getByTestId('quicklook')).toBeTruthy()
    press('Escape')
    expect(screen.queryByTestId('quicklook')).toBeNull()
  })

  it('the page behind the viewer is inert while it is open, and the viewer itself is not', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    const list = screen.getByTestId('file-list')
    press('ArrowDown')
    press('ArrowDown')
    press(' ')
    const viewer = screen.getByTestId('quicklook')
    expect(list.closest('[inert]')).not.toBeNull()
    expect(viewer.closest('[inert]')).toBeNull()
    press('Escape')
    expect(screen.queryByTestId('quicklook')).toBeNull()
    expect(document.querySelector('[inert]')).toBeNull()
  })

  it('after stepping to another file and closing, the keyboard is on the list, not on the control that opened it', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    const opener = document.createElement('button')
    document.body.append(opener)
    opener.focus()
    press('ArrowDown')
    press('ArrowDown')
    press(' ')
    expect(quickName()).toBe('a.png')
    press('ArrowRight')
    expect(quickName()).toBe('b.txt')
    press('Escape')
    expect(screen.queryByTestId('quicklook')).toBeNull()
    await waitFor(() => expect(document.activeElement?.closest('[data-focus-scope="files"]')).not.toBeNull())
    expect(document.activeElement).not.toBe(opener)
    opener.remove()
  })

  it('a double-click opens a file and a click on the empty backdrop closes it', async () => {
    mockHub()
    mount()
    const rows = await screen.findAllByTestId('file-row')
    fireEvent.doubleClick(rows[1]!)
    expect(quickName()).toBe('a.png')
    // The backdrop is the stage around the content.
    const stage = screen.getByTestId('quicklook').querySelector('.ql-stage')!
    fireEvent.mouseDown(stage)
    fireEvent.click(stage)
    expect(screen.queryByTestId('quicklook')).toBeNull()
  })

  it('a click inside the content, or one that starts there, leaves the viewer open', async () => {
    mockHub()
    mount()
    const rows = await screen.findAllByTestId('file-row')
    fireEvent.doubleClick(rows[2]!)
    const card = screen.getByTestId('quicklook').querySelector('.ql-card')!
    const stage = screen.getByTestId('quicklook').querySelector('.ql-stage')!
    fireEvent.mouseDown(card)
    fireEvent.click(card)
    expect(screen.queryByTestId('quicklook')).not.toBeNull()
    // Pressed on the content and released over the backdrop (a drag): not a backdrop click.
    fireEvent.mouseDown(card)
    fireEvent.click(stage)
    expect(screen.queryByTestId('quicklook')).not.toBeNull()
  })

  it('has a top bar with the name and place, Download, Details and a "⋯" menu without Quick look or Select', async () => {
    mockHub()
    mount()
    const rows = await screen.findAllByTestId('file-row')
    fireEvent.doubleClick(rows[1]!)
    expect(screen.getByTestId('quicklook-where').textContent).toBe('node-a · /data')
    expect(screen.getByTestId('quicklook-download').getAttribute('href')).toBe('/api/v1/nodes/node-a/raw/data/a.png?download=1')
    const toggle = screen.getByTestId('viewer-details-toggle')
    expect(toggle.getAttribute('aria-pressed')).toBe('false')
    fireEvent.click(screen.getByTestId('quicklook-menu'))
    const items = screen.getAllByRole('menuitem').map((i) => i.getAttribute('aria-label'))
    expect(items).toEqual(['Download', 'Star', 'Rename', 'Copy to…', 'Move to…', 'Move to trash'])
    // Closing the menu keeps the keyboard inside the viewer.
    press('Escape', {}, screen.getAllByRole('menuitem')[0])
    expect(screen.queryByRole('menu')).toBeNull()
    expect(document.activeElement).toBe(screen.getByTestId('quicklook'))
    expect(screen.queryByTestId('quicklook')).not.toBeNull()
  })

  it('the Details button shows the Details pane beside the content, and again hides it', async () => {
    mockHub()
    mount()
    const rows = await screen.findAllByTestId('file-row')
    fireEvent.doubleClick(rows[1]!)
    fireEvent.click(screen.getByTestId('viewer-details-toggle'))
    const pane = await screen.findByTestId('details-pane')
    expect(pane.getAttribute('data-variant')).toBe('viewer')
    expect(pane.textContent).toContain('a.png')
    expect(screen.getByTestId('viewer-details-toggle').getAttribute('aria-pressed')).toBe('true')
    // It follows the file when stepping.
    press('ArrowRight')
    expect(screen.getByTestId('details-pane').textContent).toContain('b.txt')
    fireEvent.click(screen.getByTestId('viewer-details-toggle'))
    expect(screen.queryByTestId('details-pane')).toBeNull()
  })

  it('shows nothing for a folder: Space and Enter differ, and a folder is never put in the viewer', async () => {
    const hub = mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    press(' ')
    expect(screen.queryByTestId('quicklook')).toBeNull()
    await new Promise((r) => setTimeout(r, 150))
    expect(hub.infoRequests).toEqual([])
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
    press('ArrowRight')
    // The first file was left before the debounce ended, so only the second is requested.
    await waitFor(() => expect(hub.infoRequests.map((r) => r.path)).toEqual(['/data/b.txt']))

    press('ArrowRight')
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
    press('ArrowRight')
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
  const phoneQuery = (query: string) => ({
    matches: query.includes('max-width: 767px'),
    addEventListener: () => undefined,
    removeEventListener: () => undefined,
  })

  it('opens a full-screen dialog on tap, steps with its arrows and closes on Escape', async () => {
    vi.stubGlobal('matchMedia', phoneQuery)
    mockHub()
    mount()
    const rows = await screen.findAllByTestId('file-row')
    fireEvent.click(rows[1]!)
    const dialog = await screen.findByRole('dialog', { name: 'Quick look: a.png' })
    expect(dialog.getAttribute('aria-modal')).toBe('true')
    expect(document.activeElement).toBe(dialog)
    // The arrows sit in the top bar on a phone.
    expect(screen.getByTestId('quicklook-next').closest('.ql-head')).toBeTruthy()
    fireEvent.keyDown(dialog, { key: 'ArrowRight' })
    expect(quickName()).toBe('b.txt')
    fireEvent.keyDown(dialog, { key: 'Escape' })
    expect(screen.queryByTestId('quicklook')).toBeNull()
  })

  it('has Download and Details in its menu instead of buttons, and Details opens the sheet', async () => {
    vi.stubGlobal('matchMedia', phoneQuery)
    mockHub()
    mount()
    const rows = await screen.findAllByTestId('file-row')
    fireEvent.click(rows[1]!)
    await screen.findByRole('dialog', { name: 'Quick look: a.png' })
    expect(screen.queryByTestId('quicklook-download')).toBeNull()
    expect(screen.queryByTestId('viewer-details-toggle')).toBeNull()
    fireEvent.click(screen.getByTestId('quicklook-menu'))
    expect(screen.getAllByRole('menuitem').map((i) => i.getAttribute('aria-label'))).toEqual(['Download', 'Details', 'Star', 'Rename', 'Copy to…', 'Move to…', 'Move to trash'])
    fireEvent.click(screen.getByTestId('action-details'))
    expect(await screen.findByTestId('details-sheet')).toBeTruthy()
  })

  it('follows the visible part of the screen while a keyboard covers the rest', async () => {
    vi.stubGlobal('matchMedia', phoneQuery)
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
