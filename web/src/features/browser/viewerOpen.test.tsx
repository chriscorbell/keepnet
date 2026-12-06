import { cleanup, fireEvent, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { getPrefs, resetPrefsForTest, DEFAULT_PREFS } from '../../app/prefs'
import { registerUnsavedEdit, setDiscardAsker } from '../../app/unsaved'
import { resetCapabilities } from '../preview/capabilities'
import { installLayoutBox, mockHub, mount, press, quickName, selected } from '../preview/testHub'

vi.mock('../fileops/useFileOps', async () => ({ useFileOps: (await import('./testDoubles')).useFakeFileOps }))
vi.mock('../fileops/dnd', async (orig) => ({ ...(await orig<object>()), useDropTarget: (await import('./testDoubles')).useIdleDropTarget }))
vi.mock('../upload/UploadButton', async () => ({ UploadButton: (await import('./testDoubles')).FakeUploadButton }))
vi.mock('../preview/viewers/pdf/PdfViewer', () => ({ default: () => <div data-testid="pdf-viewer" data-quicklook-content /> }))
vi.mock('../preview/viewers/text/TextViewer', () => ({ default: () => <div data-testid="text-viewer" data-quicklook-content /> }))
vi.mock('../preview/viewers/markdown/MarkdownViewer', () => ({ default: () => <div /> }))
vi.mock('../details/DetailsPane', () => ({
  DetailsPane: (p: { selection: readonly { name: string }[]; folder: string; variant?: string; revision?: string; onClose: () => void }) => (
    <aside data-testid="details-pane" data-variant={p.variant ?? 'pane'} data-folder={p.folder} data-revision={p.revision}>
      {p.selection.length === 0 ? 'this folder' : p.selection.map((e) => e.name).join(', ')}
      <button type="button" onClick={p.onClose}>
        Close details
      </button>
    </aside>
  ),
}))
vi.mock('../details/DetailsSheet', () => ({
  DetailsSheet: (p: { entry: { name: string }; onClose: () => void }) => (
    <div role="dialog" aria-label={`Details of ${p.entry.name}`} data-testid="details-sheet">
      <button type="button" onClick={p.onClose}>
        Close
      </button>
    </div>
  ),
}))

installLayoutBox()

beforeEach(() => {
  window.localStorage.clear()
  window.history.replaceState(null, '', '/n/node-a/data')
  resetCapabilities()
  resetPrefsForTest({ ...DEFAULT_PREFS })
})
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

describe('opening a file from a link (?open=)', () => {
  it('selects the file and opens it in the viewer, then takes the hint out of the address', async () => {
    window.history.replaceState(null, '', '/n/node-a/data?open=%2Fdata%2Fb.txt')
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    await waitFor(() => expect(quickName()).toBe('b.txt'))
    expect(selected()).toEqual(['/data/b.txt'])
    expect(window.location.search).toBe('')
    expect(window.location.pathname).toBe('/n/node-a/data')
  })

  it('does nothing for a path that is not a file in this folder, but still clears the hint', async () => {
    window.history.replaceState(null, '', '/n/node-a/data?open=%2Fdata%2Fdocs')
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    await waitFor(() => expect(window.location.search).toBe(''))
    expect(screen.queryByTestId('quicklook')).toBeNull()
    expect(selected()).toEqual([])
  })

  it('says so when the file is not in the folder (and for a folder), and still clears the hint', async () => {
    window.history.replaceState(null, '', '/n/node-a/data?open=%2Fdata%2Fgone.txt')
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    expect(await screen.findByText("gone.txt wasn't found in this folder.")).toBeTruthy()
    expect(window.location.search).toBe('')
    expect(screen.queryByTestId('quicklook')).toBeNull()
  })

  it('takes the hint out without the unsaved-edits question, so a declined question is not asked again', async () => {
    const ask = vi.fn(async () => false)
    const removeAsker = setDiscardAsker(ask)
    const removeEdit = registerUnsavedEdit({ node: 'node-a', path: '/data/other.txt', name: 'other.txt' })
    try {
      window.history.replaceState(null, '', '/n/node-a/data?open=%2Fdata%2Fb.txt')
      mockHub()
      mount()
      await screen.findAllByTestId('file-row')
      await waitFor(() => expect(quickName()).toBe('b.txt'))
      expect(window.location.search).toBe('')
      expect(ask).not.toHaveBeenCalled()
    } finally {
      removeEdit()
      removeAsker()
    }
  })

  it('keeps other parts of the query', async () => {
    window.history.replaceState(null, '', '/n/node-a/data?x=1&open=%2Fdata%2Fa.png')
    mockHub()
    mount()
    await waitFor(() => expect(quickName()).toBe('a.png'))
    expect(window.location.search).toBe('?x=1')
  })
})

describe('the Details toggle in the toolbar', () => {
  it('shows and hides the Details pane beside the list, and keeps the choice in the preferences', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    const toggle = screen.getByTestId('details-toggle')
    expect(toggle.getAttribute('aria-label')).toBe('Details')
    expect(toggle.getAttribute('aria-pressed')).toBe('false')
    expect(screen.queryByTestId('details-pane')).toBeNull()

    fireEvent.click(toggle)
    expect(getPrefs().details_open).toBe(true)
    const pane = await screen.findByTestId('details-pane')
    expect(pane.getAttribute('data-variant')).toBe('pane')
    expect(pane.getAttribute('data-folder')).toBe('/data')
    // The folder's listing (4 entries, newest modified time 5) is its revision, so the pane asks again when it changes.
    expect(pane.getAttribute('data-revision')).toBe('4-5')
    expect(pane.textContent).toContain('this folder')
    expect(screen.getByTestId('details-toggle').getAttribute('aria-pressed')).toBe('true')

    // It describes the selection.
    fireEvent.click(screen.getAllByTestId('file-row')[2]!)
    expect(screen.getByTestId('details-pane').textContent).toContain('b.txt')

    fireEvent.click(screen.getByRole('button', { name: 'Close details' }))
    expect(getPrefs().details_open).toBe(false)
    expect(screen.queryByTestId('details-pane')).toBeNull()
  })

  it('is open when the preferences say so, and a double-click still opens a pop-over, not the pane', async () => {
    resetPrefsForTest({ ...DEFAULT_PREFS, details_open: true })
    mockHub()
    mount()
    const rows = await screen.findAllByTestId('file-row')
    expect(await screen.findByTestId('details-pane')).toBeTruthy()
    fireEvent.doubleClick(rows[1]!)
    const dialog = screen.getByRole('dialog', { name: 'Quick look: a.png' })
    // The viewer is its own layer, not a child of the folder's pane area.
    expect(dialog.closest('.folder-body')).toBeNull()
    expect(screen.getByTestId('details-pane').closest('.folder-details')).toBeTruthy()
  })
})

describe('a file that leaves the list', () => {
  it('closes the viewer on its own when nothing is unsaved', async () => {
    mockHub()
    mount()
    const rows = await screen.findAllByTestId('file-row')
    fireEvent.doubleClick(rows[1]!)
    expect(quickName()).toBe('a.png')
    // The listing reloads without it (trashed, moved).
    const base = globalThis.fetch as unknown as (u: string, i?: RequestInit) => Promise<Response>
    vi.stubGlobal(
      'fetch',
      vi.fn(async (u: string, i?: RequestInit) => {
        const res = await base(u, i)
        if (!u.includes('/list?')) return res
        const body = (await res.json()) as { entries: { name: string }[] }
        return new Response(JSON.stringify({ ...body, entries: body.entries.filter((e) => e.name !== 'a.png') }), { status: 200, headers: { 'content-type': 'application/json' } })
      }),
    )
    const { notifyFolderChanged } = await import('../fileops/changes')
    const { act } = await import('@testing-library/react')
    act(() => notifyFolderChanged('node-a', '/data'))
    await waitFor(() => expect(screen.queryByTestId('quicklook')).toBeNull())
  })
})

describe('the viewer menu actions', () => {
  it('Rename leaves the viewer and starts renaming in the list', async () => {
    mockHub()
    mount()
    const rows = await screen.findAllByTestId('file-row')
    fireEvent.doubleClick(rows[1]!)
    fireEvent.click(screen.getByTestId('quicklook-menu'))
    fireEvent.click(screen.getByRole('menuitem', { name: 'Rename' }))
    await waitFor(() => expect(screen.queryByTestId('quicklook')).toBeNull())
    expect(await screen.findByRole('textbox', { name: /name/i })).toBeTruthy()
  })

  it('Move to… opens the destination picker above the viewer', async () => {
    mockHub()
    mount()
    const rows = await screen.findAllByTestId('file-row')
    fireEvent.doubleClick(rows[1]!)
    fireEvent.click(screen.getByTestId('quicklook-menu'))
    fireEvent.click(screen.getByRole('menuitem', { name: 'Move to…' }))
    expect(await screen.findByRole('dialog', { name: /move/i })).toBeTruthy()
    // Escape in the picker is the picker's, not the viewer's.
    press('Escape', {}, screen.getByRole('dialog', { name: /move/i }))
    expect(screen.getByTestId('quicklook')).toBeTruthy()
  })
})
