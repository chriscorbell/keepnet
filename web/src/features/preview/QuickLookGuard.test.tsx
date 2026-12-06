import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { useEffect } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { navigate } from '../../app/location'
import { currentUnsavedEdit } from '../../app/unsaved'
import type { FileEntry } from '../../proto/generated'
import { FileOpsProvider } from '../fileops/FileOpsProvider'
import { NodesProvider } from '../nodes/nodes'
import { resetCapabilities } from './capabilities'
import { QuickLook } from './QuickLook'
import type { ViewerProps } from './types'
import { files, installLayoutBox, mockHub } from './testHub'

let seen: ViewerProps | null = null
let mounts = 0
vi.mock('./viewers/text/TextViewer', () => ({
  default: function FakeText(p: ViewerProps) {
    seen = p
    useEffect(() => {
      mounts++
    }, [])
    return (
      <div data-testid="text-viewer" data-quicklook-content>
        <button type="button" onClick={() => p.onDirtyChange?.(true)}>
          make dirty
        </button>
        <button type="button" onClick={() => p.onDirtyChange?.(false)}>
          make clean
        </button>
      </div>
    )
  },
}))
vi.mock('./viewers/pdf/PdfViewer', () => ({ default: () => <div /> }))
vi.mock('./viewers/markdown/MarkdownViewer', () => ({ default: () => <div /> }))

installLayoutBox()

const textFile = files.find((f) => f.name === 'b.txt')!

function ui(entry: FileEntry, disabled = false) {
  return (
    <NodesProvider>
      <FileOpsProvider>
        <QuickLook node="node-a" entry={entry} disabled={disabled} canPrev={false} canNext={false} onStep={() => undefined} onClose={() => undefined} />
      </FileOpsProvider>
    </NodesProvider>
  )
}

beforeEach(() => {
  seen = null
  mounts = 0
  window.history.replaceState(null, '', '/n/node-a/data')
  resetCapabilities()
  mockHub()
})
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

async function openDirty(entry = textFile) {
  const view = render(ui(entry))
  await screen.findByTestId('text-viewer')
  fireEvent.click(screen.getByText('make dirty'))
  await waitFor(() => expect(currentUnsavedEdit()).toMatchObject({ node: 'node-a', path: '/data/b.txt', name: 'b.txt' }))
  return view
}

describe('quick look keeps unsaved edits', () => {
  it('stays mounted when the node drops, and turns Save off with the reason', async () => {
    const view = await openDirty()
    view.rerender(ui(textFile, true))
    expect(screen.getByTestId('text-viewer')).toBeTruthy()
    expect(mounts).toBe(1)
    expect(seen?.onSave).toBeTypeOf('function')
    expect(seen?.saveBlockedReason).toMatch(/offline/i)
  })

  it('shows the offline panel when nothing is unsaved', async () => {
    const view = render(ui(textFile))
    await screen.findByTestId('text-viewer')
    view.rerender(ui(textFile, true))
    expect(screen.queryByTestId('text-viewer')).toBeNull()
  })

  it('does not remount the editor when a reload changes the file size or time', async () => {
    const view = await openDirty()
    view.rerender(ui({ ...textFile, size: textFile.size + 5, mtime_ms: 12345 }))
    expect(screen.getByTestId('text-viewer')).toBeTruthy()
    expect(mounts).toBe(1)
    // The viewer still holds the file as it was opened, so a save is checked against that.
    expect(seen?.entry.size).toBe(textFile.size)
  })

  it('remounts for a changed file once nothing is unsaved', async () => {
    const view = await openDirty()
    fireEvent.click(screen.getByText('make clean'))
    view.rerender(ui({ ...textFile, size: textFile.size + 5, mtime_ms: 12345 }))
    await waitFor(() => expect(mounts).toBe(2))
  })

  it('registers the edit only while it is unsaved', async () => {
    await openDirty()
    fireEvent.click(screen.getByText('make clean'))
    await waitFor(() => expect(currentUnsavedEdit()).toBeNull())
  })
})

describe('leaving with unsaved edits', () => {
  it('asks before an in-app navigation, and stays when the answer is no', async () => {
    await openDirty()
    act(() => navigate('/n/node-a/other'))
    expect(await screen.findByText('Discard unsaved changes?')).toBeTruthy()
    expect(window.location.pathname).toBe('/n/node-a/data')
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }))
    await waitFor(() => expect(screen.queryByText('Discard unsaved changes?')).toBeNull())
    expect(window.location.pathname).toBe('/n/node-a/data')
  })

  it('goes on after the answer yes', async () => {
    await openDirty()
    act(() => navigate('/n/node-a/other'))
    fireEvent.click(await screen.findByRole('button', { name: 'Discard changes' }))
    await waitFor(() => expect(window.location.pathname).toBe('/n/node-a/other'))
  })

  it('navigates without asking when nothing is unsaved', async () => {
    render(ui(textFile))
    await screen.findByTestId('text-viewer')
    act(() => navigate('/n/node-a/other'))
    expect(window.location.pathname).toBe('/n/node-a/other')
  })
})
