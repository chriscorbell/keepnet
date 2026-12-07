import { cleanup, fireEvent, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { DEFAULT_PREFS, resetPrefsForTest } from '../../app/prefs'
import { currentUnsavedEdit } from '../../app/unsaved'
import { resetCapabilities } from '../preview/capabilities'
import { installLayoutBox, mockHub, mount } from '../preview/testHub'

const ops = vi.hoisted(() => ({
  transfer: vi.fn(async () => undefined),
  paste: vi.fn(),
  trash: vi.fn(async () => undefined),
  mkdir: vi.fn(),
  rename: vi.fn(),
}))

vi.mock('../fileops/useFileOps', () => ({ useFileOps: () => ops }))
vi.mock('../fileops/dnd', async (orig) => ({ ...(await orig<object>()), useDropTarget: (await import('./testDoubles')).useIdleDropTarget }))
vi.mock('../upload/UploadButton', async () => ({ UploadButton: (await import('./testDoubles')).FakeUploadButton }))
vi.mock('../preview/viewers/pdf/PdfViewer', () => ({ default: () => <div /> }))
vi.mock('../preview/viewers/markdown/MarkdownViewer', () => ({ default: () => <div /> }))
vi.mock('../preview/viewers/text/TextViewer', () => ({
  default: (p: { onDirtyChange?: (dirty: boolean) => void }) => (
    <div data-testid="text-viewer" data-quicklook-content>
      <button type="button" onClick={() => p.onDirtyChange?.(true)}>
        make dirty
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
  ops.transfer.mockClear()
  mockHub()
})
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

/** Opens b.txt in the viewer, types into it (the text editor reports unsaved edits), and picks Move to… from the viewer's menu. */
async function openDirtyAndChooseMove(op: 'Move to…' | 'Copy to…' = 'Move to…') {
  mount()
  const rows = await screen.findAllByTestId('file-row')
  fireEvent.doubleClick(rows[2]!)
  fireEvent.click(await screen.findByText('make dirty'))
  await waitFor(() => expect(currentUnsavedEdit()?.path).toBe('/data/b.txt'))
  fireEvent.click(screen.getByTestId('quicklook-menu'))
  fireEvent.click(screen.getByRole('menuitem', { name: op }))
  return screen.findByRole('dialog', { name: /^(move|copy) to$/i })
}

/** In the picker: into the docs folder (the file's own folder is refused), then the confirm button. */
async function goToDocs(picker: HTMLElement, verb: 'Move' | 'Copy') {
  fireEvent.click(within(picker).getByRole('button', { name: /docs/ }))
  const confirm = await within(picker).findByRole('button', { name: `${verb} here` })
  await waitFor(() => expect((confirm as HTMLButtonElement).disabled).toBe(false))
  return confirm
}

const discardDialog = () => screen.queryByRole('dialog', { name: 'Discard unsaved changes?' })

describe('Move to… from the viewer with unsaved edits', () => {
  it('opens the picker without asking, and cancelling it keeps the edits and the viewer', async () => {
    const picker = await openDirtyAndChooseMove()
    expect(discardDialog()).toBeNull()
    expect(screen.getByTestId('quicklook')).toBeTruthy()
    fireEvent.click(within(picker).getByRole('button', { name: 'Cancel' }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: /move to/i })).toBeNull())
    expect(screen.getByTestId('quicklook')).toBeTruthy()
    expect(currentUnsavedEdit()?.path).toBe('/data/b.txt')
    expect(discardDialog()).toBeNull()
    expect(ops.transfer).not.toHaveBeenCalled()
  })

  it('asks only when a destination is confirmed; declining keeps the edits, the viewer and the picker', async () => {
    const picker = await openDirtyAndChooseMove()
    fireEvent.click(await goToDocs(picker, 'Move'))
    const question = await screen.findByRole('dialog', { name: 'Discard unsaved changes?' })
    fireEvent.click(within(question).getByRole('button', { name: 'Cancel' }))
    await waitFor(() => expect(discardDialog()).toBeNull())
    expect(screen.getByTestId('quicklook')).toBeTruthy()
    expect(currentUnsavedEdit()?.path).toBe('/data/b.txt')
    expect(screen.getByRole('dialog', { name: /move to/i })).toBeTruthy()
    expect(ops.transfer).not.toHaveBeenCalled()
  })

  it('discarding closes the viewer and then starts the move, once', async () => {
    const picker = await openDirtyAndChooseMove()
    fireEvent.click(await goToDocs(picker, 'Move'))
    const question = await screen.findByRole('dialog', { name: 'Discard unsaved changes?' })
    fireEvent.click(within(question).getByRole('button', { name: 'Discard changes' }))
    await waitFor(() => expect(ops.transfer).toHaveBeenCalledTimes(1))
    expect(ops.transfer).toHaveBeenCalledWith('move', 'node-a', [expect.objectContaining({ path: '/data/b.txt' })], '/data/docs', 'node-a')
    expect(screen.queryByTestId('quicklook')).toBeNull()
    expect(currentUnsavedEdit()).toBeNull()
    expect(screen.queryByRole('dialog', { name: /move to/i })).toBeNull()
    // The viewer and the picker are both gone: the keyboard is on the file list, not lost on the page.
    await waitFor(() => expect(document.activeElement).toBe(document.querySelector('[data-focus-scope="files"]')))
  })


  it('Copy to… never discards anything: it neither asks nor closes the viewer', async () => {
    const picker = await openDirtyAndChooseMove('Copy to…')
    fireEvent.click(await goToDocs(picker, 'Copy'))
    await waitFor(() => expect(ops.transfer).toHaveBeenCalledTimes(1))
    expect(ops.transfer).toHaveBeenCalledWith('copy', 'node-a', [expect.objectContaining({ path: '/data/b.txt' })], '/data/docs', 'node-a')
    expect(discardDialog()).toBeNull()
    expect(screen.getByTestId('quicklook')).toBeTruthy()
    expect(currentUnsavedEdit()?.path).toBe('/data/b.txt')
  })
})
