import { act, cleanup, fireEvent, screen, waitFor } from '@testing-library/react'
import { useEffect } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { DEFAULT_PREFS, resetPrefsForTest } from '../../app/prefs'
import { currentUnsavedEdit } from '../../app/unsaved'
import { notifyFolderChanged } from '../fileops/changes'
import { resetCapabilities } from '../preview/capabilities'
import { installLayoutBox, json, mockHub, mount, press, quickName } from '../preview/testHub'
import type { ViewerProps } from '../preview/types'

vi.mock('../fileops/useFileOps', async () => ({ useFileOps: (await import('./testDoubles')).useFakeFileOps }))
vi.mock('../fileops/dnd', async (orig) => ({ ...(await orig<object>()), useDropTarget: (await import('./testDoubles')).useIdleDropTarget }))
vi.mock('../upload/UploadButton', async () => ({ UploadButton: (await import('./testDoubles')).FakeUploadButton }))
vi.mock('../preview/viewers/pdf/PdfViewer', () => ({ default: () => <div /> }))
vi.mock('../preview/viewers/markdown/MarkdownViewer', () => ({ default: () => <div /> }))
vi.mock('../preview/viewers/text/TextViewer', () => ({
  default: function FakeText(p: ViewerProps) {
    useEffect(() => undefined, [])
    return (
      <div data-testid="text-viewer" data-quicklook-content>
        <button type="button" onClick={() => p.onDirtyChange?.(true)}>
          make dirty
        </button>
      </div>
    )
  },
}))
vi.mock('../details/DetailsPane', () => ({ DetailsPane: () => <aside /> }))
vi.mock('../details/DetailsSheet', () => ({ DetailsSheet: () => <div /> }))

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

/** The folder's listing comes back empty from now on. */
function emptyTheFolderLater(): { empty: () => void } {
  mockHub()
  const real = globalThis.fetch
  let emptied = false
  vi.stubGlobal('fetch', (url: string, init?: RequestInit) =>
    emptied && String(url).includes('/list?') ? Promise.resolve(json(200, { node: 'node-a', path: '/data', entries: [], cached: false })) : real(url, init),
  )
  return { empty: () => void (emptied = true) }
}

async function openText() {
  mount()
  await screen.findAllByTestId('file-row')
  press('ArrowDown')
  press('ArrowDown')
  press('ArrowDown')
  press(' ')
  expect(quickName()).toBe('b.txt')
  await screen.findByTestId('text-viewer')
}

describe('the folder empties while the viewer is open', () => {
  it('closes the viewer when nothing is unsaved', async () => {
    const hub = emptyTheFolderLater()
    await openText()
    hub.empty()
    act(() => notifyFolderChanged('node-a', '/data'))
    await waitFor(() => expect(screen.getByTestId('empty-folder')).toBeTruthy())
    await waitFor(() => expect(screen.queryByTestId('quicklook')).toBeNull())
  })

  it('keeps the viewer, and what was typed, when there are unsaved edits', async () => {
    const hub = emptyTheFolderLater()
    await openText()
    fireEvent.click(screen.getByText('make dirty'))
    await waitFor(() => expect(currentUnsavedEdit()).toMatchObject({ path: '/data/b.txt' }))
    hub.empty()
    act(() => notifyFolderChanged('node-a', '/data'))
    await waitFor(() => expect(screen.getByTestId('empty-folder')).toBeTruthy())
    expect(screen.getByTestId('quicklook')).toBeTruthy()
    expect(screen.getByTestId('text-viewer')).toBeTruthy()
    expect(quickName()).toBe('b.txt')
  })
})
