import { act, cleanup, render, screen } from '@testing-library/react'
import { useEffect } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { TransferProvider, useTransfers } from '../transfers/TransferProvider'
import type { TransferStore } from '../transfers/types'
import { setFileHover, useFileDragOnTarget } from '../fileops/dnd'
import { UploadDropZone, type UploadTarget } from './UploadDropZone'

let store!: TransferStore
function Grab() {
  const current = useTransfers().store
  useEffect(() => {
    store = current
  }, [current])
  return null
}

const target: UploadTarget = { node: 'node-a', dir: '/srv/data/photos', disabledReason: null }

function mount(t: UploadTarget | null) {
  return render(
    <TransferProvider>
      <Grab />
      <UploadDropZone target={t} />
    </TransferProvider>,
  )
}

function drag(type: string, types: string[], extra: Record<string, unknown> = {}) {
  const event = new Event(type, { bubbles: true, cancelable: true })
  Object.defineProperty(event, 'dataTransfer', { value: { types, dropEffect: 'none', ...extra } })
  act(() => {
    window.dispatchEvent(event)
  })
  return event
}

beforeEach(() => {
  // A hub that never answers: enough to see that a job was created.
  vi.stubGlobal('fetch', () => new Promise(() => undefined))
})
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

describe('UploadDropZone', () => {
  it('shows an overlay while files are dragged over the window, and hides it after leaving', () => {
    mount(target)
    expect(screen.queryByTestId('drop-overlay')).toBeNull()
    const enter = drag('dragenter', ['Files'])
    expect(enter.defaultPrevented).toBe(true)
    expect(screen.getByTestId('drop-overlay').textContent).toBe('Drop to upload to photos on node-a')
    drag('dragenter', ['Files']) // Moving into a child element.
    drag('dragleave', ['Files'])
    expect(screen.getByTestId('drop-overlay')).toBeTruthy()
    drag('dragleave', ['Files'])
    expect(screen.queryByTestId('drop-overlay')).toBeNull()
  })

  it('hides the overlay under a hovered target, and forgets that hover when the drag leaves the page without the target hearing', () => {
    const hovering = vi.fn()
    function Probe() {
      const on = useFileDragOnTarget()
      useEffect(() => hovering(on), [on])
      return null
    }
    render(
      <TransferProvider>
        <Grab />
        <UploadDropZone target={target} />
        <Probe />
      </TransferProvider>,
    )
    const owner = {}
    drag('dragenter', ['Files'])
    // A folder row takes the hover (it would also be highlighted) and hides the page overlay.
    act(() => setFileHover(owner, true))
    expect(screen.queryByTestId('drop-overlay')).toBeNull()
    expect(hovering).toHaveBeenLastCalledWith(true)
    // Escape during the drag: the window sees the last leave, the row never does.
    drag('dragleave', ['Files'])
    expect(hovering).toHaveBeenLastCalledWith(false)
    // The next drag shows the page overlay again.
    drag('dragenter', ['Files'])
    expect(screen.getByTestId('drop-overlay')).toBeTruthy()
  })

  it('ends the drag, and starts no upload, when a drop target inside the page takes the drop', () => {
    mount(target)
    drag('dragenter', ['Files'])
    expect(screen.getByTestId('drop-overlay')).toBeTruthy()
    // A folder row handles the drop and stops it before it bubbles to the window.
    const row = document.createElement('div')
    row.addEventListener('drop', (e) => e.stopPropagation())
    document.body.append(row)
    const drop = new Event('drop', { bubbles: true, cancelable: true })
    Object.defineProperty(drop, 'dataTransfer', { value: { types: ['Files'], dropEffect: 'none', items: [], files: [] } })
    act(() => {
      row.dispatchEvent(drop)
    })
    row.remove()
    expect(screen.queryByTestId('drop-overlay')).toBeNull()
    expect(store.getSnapshot()).toHaveLength(0)
  })

  it('allows the drop with a copy cursor', () => {
    mount(target)
    const dt = { types: ['Files'], dropEffect: 'none' }
    const over = new Event('dragover', { bubbles: true, cancelable: true })
    Object.defineProperty(over, 'dataTransfer', { value: dt })
    window.dispatchEvent(over)
    expect(over.defaultPrevented).toBe(true)
    expect(dt.dropEffect).toBe('copy')
  })

  it('ignores drags of text and of Keepnet’s own items', () => {
    mount(target)
    drag('dragenter', ['text/plain'])
    drag('dragenter', ['Files', 'application/x-keepnet-items'])
    expect(screen.queryByTestId('drop-overlay')).toBeNull()
  })

  it('does nothing without a target', () => {
    mount(null)
    const e = drag('dragenter', ['Files'])
    expect(e.defaultPrevented).toBe(false)
    expect(screen.queryByTestId('drop-overlay')).toBeNull()
  })

  it('on a page with nothing to drop on, still stops the browser from opening the file', () => {
    mount(null)
    const dt = { types: ['Files'], dropEffect: 'copy' }
    const over = new Event('dragover', { bubbles: true, cancelable: true })
    Object.defineProperty(over, 'dataTransfer', { value: dt })
    window.dispatchEvent(over)
    expect(over.defaultPrevented).toBe(true)
    expect(dt.dropEffect).toBe('none')
    const drop = drag('drop', ['Files'], { items: [], files: [new File(['x'], 'a.txt')] })
    expect(drop.defaultPrevented).toBe(true)
    expect(store.getSnapshot()).toHaveLength(0)
    expect(screen.queryByTestId('drop-overlay')).toBeNull()
  })

  it('shows a no-drop cursor where drops are refused', () => {
    mount({ ...target, disabledReason: 'This node is read-only.' })
    const dt = { types: ['Files'], dropEffect: 'copy' }
    const over = new Event('dragover', { bubbles: true, cancelable: true })
    Object.defineProperty(over, 'dataTransfer', { value: dt })
    window.dispatchEvent(over)
    expect(dt.dropEffect).toBe('none')
  })

  it('leaves drags of text alone on pages without a target', () => {
    mount(null)
    expect(drag('drop', ['text/plain']).defaultPrevented).toBe(false)
  })

  it('uploads the readable files and says what it could not read', async () => {
    mount(target)
    drag('dragenter', ['Files'])
    const bad = { isFile: true, isDirectory: false, name: 'locked.bin', file: (_ok: unknown, fail?: (e: unknown) => void) => fail?.(new Error('denied')) }
    const good = { isFile: true, isDirectory: false, name: 'ok.txt', file: (ok: (f: File) => void) => ok(new File(['x'], 'ok.txt')) }
    const items = [bad, good].map((entry) => ({ kind: 'file', getAsFile: () => null, webkitGetAsEntry: () => entry }))
    drag('drop', ['Files'], { items, files: [] })
    await vi.waitFor(() => expect(store.getSnapshot()).toHaveLength(1))
    expect(store.getSnapshot()[0]).toMatchObject({ title: 'Uploading ok.txt to photos', itemsTotal: 1 })
  })

  it('explains why a drop is refused, and starts nothing', () => {
    mount({ ...target, disabledReason: 'This node is read-only.' })
    drag('dragenter', ['Files'])
    expect(screen.getByTestId('drop-overlay').textContent).toBe('This node is read-only.')
    const drop = drag('drop', ['Files'], { items: [], files: [new File(['x'], 'a.txt')] })
    expect(drop.defaultPrevented).toBe(true) // The browser must not open the file.
    expect(screen.queryByTestId('drop-overlay')).toBeNull()
    expect(store.getSnapshot()).toHaveLength(0)
  })

  it('uploads dropped files as one job', async () => {
    mount(target)
    drag('dragenter', ['Files'])
    const drop = drag('drop', ['Files'], { items: [], files: [new File(['x'], 'a.txt'), new File(['y'], 'b.txt')] })
    expect(drop.defaultPrevented).toBe(true)
    await vi.waitFor(() => expect(store.getSnapshot()).toHaveLength(1))
    expect(store.getSnapshot()[0]).toMatchObject({ kind: 'upload', title: 'Uploading 2 files to photos', itemsTotal: 2, bytesTotal: 2 })
  })
})
