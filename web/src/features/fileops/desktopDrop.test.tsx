import { act, cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { TransferProvider } from '../transfers/TransferProvider'
import { FileOpsProvider } from './FileOpsProvider'
import { INTERNAL_DRAG_MIME, resetFileHover, useDropTarget, useFileDragOnTarget, type DropTarget } from './dnd'
import { testNode } from './testNodes'

const h = vi.hoisted(() => ({ upload: vi.fn(), nodes: [] as unknown[] }))
vi.mock('../upload/dropFiles', () => ({ uploadDropped: h.upload }))
vi.mock('../nodes/nodes', () => ({
  useNodes: () => ({ nodes: h.nodes, status: 'ready', error: null, refresh: () => undefined }),
  useNodeList: () => h.nodes,
  getKnownNodes: () => h.nodes,
}))

function Target({ target, id }: { target: DropTarget | null; id: string }) {
  const drop = useDropTarget(target)
  return (
    <div data-testid={id} className={drop.state === 'valid' ? 'is-drop-valid' : drop.state === 'invalid' ? 'is-drop-invalid' : ''} title={drop.reason ?? undefined} {...drop.handlers}>
      <span data-testid={`${id}-child`}>child</span>
    </div>
  )
}
function Hovering() {
  return <output data-testid="hovering">{String(useFileDragOnTarget())}</output>
}

function mount(target: DropTarget | null) {
  return render(
    <TransferProvider>
      <FileOpsProvider>
        <Target target={target} id="row" />
        <Hovering />
      </FileOpsProvider>
    </TransferProvider>,
  )
}

const files = { types: ['Files'], dropEffect: 'none', files: [] as File[] }

beforeEach(() => {
  h.upload.mockReset()
  h.nodes = [testNode()]
})
afterEach(() => {
  resetFileHover()
  cleanup()
})

describe('useDropTarget with files from the desktop', () => {
  it('highlights a writable folder and shows the "Upload to" chip while files hover', () => {
    mount({ node: 'node-a', dir: '/srv/data/photos' })
    const dataTransfer = { ...files }
    fireEvent.dragEnter(screen.getByTestId('row'), { dataTransfer })
    expect(screen.getByTestId('row').className).toContain('is-drop-valid')
    expect(screen.getByTestId('hovering').textContent).toBe('true')
    const over = fireEvent.dragOver(screen.getByTestId('row'), { dataTransfer })
    expect(over).toBe(false) // preventDefault: the drop is allowed
    expect(dataTransfer.dropEffect).toBe('copy')
  })

  it('stops dragover so the page-wide upload zone leaves the cursor to the target', () => {
    mount({ node: 'node-a', dir: '/srv/data/photos' })
    const seen = vi.fn()
    window.addEventListener('dragover', seen)
    fireEvent.dragOver(screen.getByTestId('row'), { dataTransfer: { ...files } })
    window.removeEventListener('dragover', seen)
    expect(seen).not.toHaveBeenCalled()
  })

  it('uploads a drop into that folder and keeps the drop from reaching the window', () => {
    mount({ node: 'node-a', dir: '/srv/data/photos' })
    const dropped = vi.fn()
    window.addEventListener('drop', dropped)
    const dataTransfer = { ...files }
    fireEvent.drop(screen.getByTestId('row-child'), { dataTransfer })
    window.removeEventListener('drop', dropped)
    expect(h.upload).toHaveBeenCalledTimes(1)
    expect(h.upload.mock.calls[0]![0]).toBe(dataTransfer)
    expect(h.upload.mock.calls[0]![1]).toEqual({ node: 'node-a', dir: '/srv/data/photos' })
    expect(dropped).not.toHaveBeenCalled()
    expect(screen.getByTestId('row').className).not.toContain('is-drop')
    expect(screen.getByTestId('hovering').textContent).toBe('false')
  })

  it('refuses a read-only folder or an offline machine with the reason, and uploads nothing', () => {
    h.nodes = [testNode({ online: false })]
    mount({ node: 'node-a', dir: '/srv/data' })
    const dataTransfer = { ...files }
    const over = fireEvent.dragOver(screen.getByTestId('row'), { dataTransfer })
    expect(over).toBe(false) // still cancelled, or the browser would open the file
    expect(dataTransfer.dropEffect).toBe('none')
    expect(screen.getByTestId('row').className).toContain('is-drop-invalid')
    expect(screen.getByTestId('row').title).toBe('node-a is offline.')
    fireEvent.drop(screen.getByTestId('row'), { dataTransfer })
    expect(h.upload).not.toHaveBeenCalled()
  })

  it('clears the highlight when the drag leaves', () => {
    mount({ node: 'node-a', dir: '/srv/data' })
    fireEvent.dragOver(screen.getByTestId('row'), { dataTransfer: { ...files } })
    expect(screen.getByTestId('row').className).toContain('is-drop-valid')
    fireEvent.dragLeave(screen.getByTestId('row'), { dataTransfer: { ...files } })
    expect(screen.getByTestId('row').className).not.toContain('is-drop')
    expect(screen.getByTestId('hovering').textContent).toBe('false')
  })

  it('keeps the highlight steady while the pointer moves between children, whatever relatedTarget says', () => {
    mount({ node: 'node-a', dir: '/srv/data' })
    const row = screen.getByTestId('row')
    const child = screen.getByTestId('row-child')
    const dataTransfer = { ...files }
    fireEvent.dragEnter(row, { dataTransfer })
    // Into the child, then out of the row element with no relatedTarget (as some browsers report it).
    fireEvent.dragEnter(child, { dataTransfer })
    fireEvent.dragLeave(row, { dataTransfer, relatedTarget: null })
    expect(row.className).toContain('is-drop-valid')
    expect(screen.getByTestId('hovering').textContent).toBe('true')
    // Out of the child and the row for real: the last leave clears it.
    fireEvent.dragLeave(child, { dataTransfer, relatedTarget: null })
    expect(row.className).not.toContain('is-drop')
    expect(screen.getByTestId('hovering').textContent).toBe('false')
  })

  it('clears at once when a leave names a target outside the row', () => {
    mount({ node: 'node-a', dir: '/srv/data' })
    const row = screen.getByTestId('row')
    const dataTransfer = { ...files }
    fireEvent.dragEnter(row, { dataTransfer })
    fireEvent.dragEnter(screen.getByTestId('row-child'), { dataTransfer })
    const leave = new Event('dragleave', { bubbles: true, cancelable: true })
    Object.defineProperty(leave, 'dataTransfer', { value: dataTransfer })
    Object.defineProperty(leave, 'relatedTarget', { value: document.body })
    act(() => void row.dispatchEvent(leave))
    expect(row.className).not.toContain('is-drop')
  })

  it('forgets every hovered target, and what they show, when the drag ends without a leave', () => {
    mount({ node: 'node-a', dir: '/srv/data' })
    fireEvent.dragEnter(screen.getByTestId('row'), { dataTransfer: { ...files } })
    expect(screen.getByTestId('hovering').textContent).toBe('true')
    act(() => resetFileHover())
    expect(screen.getByTestId('hovering').textContent).toBe('false')
    expect(screen.getByTestId('row').className).not.toContain('is-drop')
  })

  it('does nothing for text drags, and leaves Keepnet items to the move and copy rules', () => {
    mount({ node: 'node-a', dir: '/srv/data' })
    fireEvent.dragOver(screen.getByTestId('row'), { dataTransfer: { types: ['text/plain'], dropEffect: 'none' } })
    expect(screen.getByTestId('row').className).not.toContain('is-drop')
    // Keepnet's own drag with no drag in progress: no opinion either.
    fireEvent.dragOver(screen.getByTestId('row'), { dataTransfer: { types: [INTERNAL_DRAG_MIME, 'Files'], dropEffect: 'none' } })
    expect(screen.getByTestId('row').className).not.toContain('is-drop')
    expect(h.upload).not.toHaveBeenCalled()
  })

  it('has no opinion without a target', () => {
    mount(null)
    const over = fireEvent.dragOver(screen.getByTestId('row'), { dataTransfer: { ...files } })
    expect(over).toBe(true)
    act(() => undefined)
    expect(screen.getByTestId('hovering').textContent).toBe('false')
  })
})
