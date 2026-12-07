import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { useSyncExternalStore } from 'react'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '../../api/client'
import { resetPrefsForTest } from '../../app/prefs'
import type { FileEntry, NodeSummary } from '../../proto/generated'
import type { ClipboardState } from '../fileops/clipboard'
import { notifyFolderChanged } from '../fileops/changes'
import { NodesProvider } from '../nodes/nodes'
import { BrowserPage } from './BrowserPage'
import { entry, folder } from './testData'

// The fileops, library and upload features are built separately: mock their hooks here.
const h = vi.hoisted(() => {
  const clipStore = {
    clip: null as unknown,
    listeners: new Set<() => void>(),
    set(next: unknown) {
      this.clip = next
      for (const l of this.listeners) l()
    },
  }
  return {
    clipStore,
    ops: {
      paste: vi.fn(),
      transfer: vi.fn(),
      trash: vi.fn(),
      mkdir: vi.fn(),
      rename: vi.fn(),
    },
    notices: { error: vi.fn(), info: vi.fn() },
    startInternalDrag: vi.fn(),
    endInternalDrag: vi.fn(),
    drop: { state: 'idle' as 'idle' | 'valid' | 'invalid', reason: null as string | null },
    dropTargets: [] as unknown[],
    recordRecent: vi.fn(),
    pins: { findPin: vi.fn(), pin: vi.fn(), unpin: vi.fn(), toggle: vi.fn() },
    uploadProps: [] as { node: string; dir: string; disabledReason: string | null }[],
  }
})

vi.mock('../fileops/useFileOps', () => ({ useFileOps: () => h.ops }))
vi.mock('../fileops/FileOpsProvider', () => ({
  useNotices: () => h.notices,
  useConfirm: () => async () => false,
  useConflictResolver: () => async () => ({ mode: 'cancel' }),
  FileOpsProvider: ({ children }: { children: React.ReactNode }) => children,
}))
const blockReason = (node: NodeSummary | undefined, path: string) => {
  if (!node) return 'Unknown node.'
  if (!node.online) return `${node.name} is offline.`
  if (node.read_only_paths.some((r) => path === r || path.startsWith(`${r}/`))) return `${path} is read-only.`
  return null
}
vi.mock('../fileops/permissions', () => ({
  writeBlockReason: (node: NodeSummary | undefined, path: string) => blockReason(node, path),
  entryBlockReason: (node: NodeSummary | undefined, entry: { path: string }) => blockReason(node, entry.path),
}))
vi.mock('../fileops/clipboard', () => ({
  pasteDecision: (clip: ClipboardState | null, target: { node: string; dir: string }) =>
    !clip
      ? { ok: false, reason: 'Nothing to paste.' }
      : clip.sourceDir === target.dir
        ? { ok: false, reason: 'Those items are already in this folder.' }
        : { ok: true, op: clip.mode === 'cut' ? 'move' : 'copy' },
  useClipboard: () => {
    const clip = useSyncExternalStore(
      (cb) => {
        h.clipStore.listeners.add(cb)
        return () => h.clipStore.listeners.delete(cb)
      },
      () => h.clipStore.clip as ClipboardState | null,
    )
    return {
      clip,
      copy: (node: string, sourceDir: string, items: readonly FileEntry[]) =>
        h.clipStore.set({ mode: 'copy', node, sourceDir, items }),
      cut: (node: string, sourceDir: string, items: readonly FileEntry[]) =>
        h.clipStore.set({ mode: 'cut', node, sourceDir, items }),
      clear: () => h.clipStore.set(null),
    }
  },
}))
vi.mock('../fileops/dnd', () => ({
  INTERNAL_DRAG_MIME: 'application/x-keepnet-items',
  startInternalDrag: h.startInternalDrag,
  endInternalDrag: h.endInternalDrag,
  isInternalDrag: () => false,
  useDropTarget: (target: unknown) => {
    h.dropTargets.push(target)
    const noop = () => undefined
    return {
      handlers: { onDragEnter: noop, onDragOver: noop, onDragLeave: noop, onDrop: noop },
      state: target ? h.drop.state : 'idle',
      reason: target ? h.drop.reason : null,
    }
  },
}))
vi.mock('../library/api', () => ({ recordRecent: h.recordRecent }))
vi.mock('../library/pins', () => ({ usePins: () => ({ pins: [], status: 'ready', ...h.pins }) }))
vi.mock('../upload/UploadButton', () => ({
  UploadButton: (p: { node: string; dir: string; disabledReason: string | null }) => {
    h.uploadProps.push(p)
    return (
      <button type="button" data-testid="upload" aria-disabled={p.disabledReason ? true : undefined} title={p.disabledReason ?? 'Upload'}>
        Upload
      </button>
    )
  },
}))

beforeAll(() => {
  for (const [prop, value] of [
    ['clientHeight', 600],
    ['clientWidth', 800],
    ['offsetHeight', 600],
    ['offsetWidth', 800],
  ] as const) {
    Object.defineProperty(HTMLElement.prototype, prop, { configurable: true, get: () => value })
  }
})

const json = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })

const node = (over: Partial<NodeSummary> = {}): NodeSummary => ({
  id: 'id-a',
  name: 'node-a',
  online: true,
  last_seen_ms: Date.now(),
  os: 'linux',
  arch: 'x86_64',
  hostname: 'host',
  agent_version: '0.1.0',
  enrolled_at_ms: 0,
  revoked: false,
  volumes: [],
  writable: true,
  read_only_paths: [],
  transfers: true,
  home_path: null,
  start_path: null,
  places: [],
  ...over,
})

const base = (): FileEntry[] => [
  entry('b.txt', { size: 2048, category: 'document' }, '/data'),
  folder('docs', {}, '/data'),
  entry('a.png', { size: 10, category: 'image' }, '/data'),
]

function mockHub(opts: { node?: NodeSummary; entries?: FileEntry[]; cached?: boolean } = {}) {
  const state = { node: opts.node ?? node(), entries: opts.entries ?? base(), cached: opts.cached ?? false }
  vi.stubGlobal(
    'fetch',
    vi.fn(async (url: string) => {
      if (url.startsWith('/api/v1/nodes?') || url === '/api/v1/nodes') return json(200, { nodes: [state.node] })
      if (url.includes('/list?')) return json(200, { node: 'node-a', path: '/data', entries: state.entries, cached: state.cached })
      return json(404, { error: { code: 'not_found', message: 'nope' } })
    }),
  )
  return state
}

const mount = () =>
  render(
    <NodesProvider>
      <BrowserPage node="node-a" path="/data" />
    </NodesProvider>,
  )

const press = (key: string, init: KeyboardEventInit = {}) => act(() => void fireEvent.keyDown(document.body, { key, ...init }))
const rows = () => screen.getAllByTestId('file-row')
const rowPaths = () => rows().map((r) => r.getAttribute('data-path'))
/** Opens the toolbar's New menu and returns one of its items. */
const newMenuItem = (testId: string) => {
  if (!screen.queryByRole('menu', { name: 'New' })) fireEvent.click(screen.getByTestId('new-button-toolbar'))
  return screen.getByTestId(testId)
}
const closeNewMenu = () => {
  const menu = screen.queryByRole('menu', { name: 'New' })
  if (menu) fireEvent.keyDown(menu, { key: 'Escape' })
}

const renameInput = () => screen.queryByRole('textbox', { name: /New name for/ }) as HTMLInputElement | null

beforeEach(() => {
  window.localStorage.clear()
  resetPrefsForTest()
  window.history.replaceState(null, '', '/n/node-a/data')
  h.clipStore.set(null)
  h.uploadProps.length = 0
  h.dropTargets.length = 0
  h.drop.state = 'idle'
  h.drop.reason = null
  h.ops.trash.mockResolvedValue(undefined)
  h.ops.paste.mockResolvedValue(undefined)
  h.ops.rename.mockImplementation(async (_n: string, e: FileEntry, name: string) => ({ ...e, name, path: `/data/${name}` }))
  h.ops.mkdir.mockImplementation(async (_n: string, dir: string, name: string) => folder(name, {}, dir))
  h.pins.findPin.mockReturnValue(undefined)
  h.pins.pin.mockResolvedValue(undefined)
  h.pins.unpin.mockResolvedValue(undefined)
  h.pins.toggle.mockResolvedValue(undefined)
})
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
  vi.clearAllMocks()
})

describe('inline rename', () => {
  it('F2 opens the field with the stem selected; Enter renames and the new name is selected after the reload', async () => {
    const hub = mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    press('ArrowDown')
    press('ArrowDown') // b.txt
    press('F2')
    const input = renameInput()!
    expect(input.value).toBe('b.txt')
    expect(document.activeElement).toBe(input)
    expect([input.selectionStart, input.selectionEnd]).toEqual([0, 1])

    // The hub will list the renamed file when the folder reloads.
    hub.entries = base().map((e) => (e.name === 'b.txt' ? entry('c.txt', { size: 2048, category: 'document' }, '/data') : e))
    ;(h.ops.rename as ReturnType<typeof vi.fn>).mockImplementationOnce(async (_n: string, e: FileEntry, name: string) => {
      const renamed = { ...e, name, path: `/data/${name}` }
      notifyFolderChanged('node-a', '/data')
      return renamed
    })
    fireEvent.change(input, { target: { value: 'c.txt' } })
    fireEvent.keyDown(input, { key: 'Enter' })
    await waitFor(() => expect(h.ops.rename).toHaveBeenCalledTimes(1))
    expect(h.ops.rename).toHaveBeenCalledWith('node-a', expect.objectContaining({ path: '/data/b.txt' }), 'c.txt')
    await waitFor(() => expect(renameInput()).toBeNull())
    await waitFor(() => expect(rowPaths()).toContain('/data/c.txt'))
    const selected = rows().filter((r) => r.getAttribute('aria-selected') === 'true')
    expect(selected.map((r) => r.getAttribute('data-path'))).toEqual(['/data/c.txt'])
  })

  it('selects a folder name whole', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown') // docs
    press('F2')
    const input = renameInput()!
    expect([input.selectionStart, input.selectionEnd]).toEqual([0, 4])
  })

  it('Escape cancels without renaming and returns focus to the list', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    press('F2')
    fireEvent.keyDown(renameInput()!, { key: 'Escape' })
    expect(renameInput()).toBeNull()
    expect(h.ops.rename).not.toHaveBeenCalled()
    await waitFor(() => expect(document.activeElement).toBe(screen.getByRole('grid', { name: 'Files' })))
  })

  it('leaving the field untouched cancels', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    press('F2')
    fireEvent.blur(renameInput()!)
    expect(renameInput()).toBeNull()
    expect(h.ops.rename).not.toHaveBeenCalled()
  })

  it('keeps the field open with the error when the hub refuses', async () => {
    mockHub()
    h.ops.rename.mockRejectedValueOnce(new ApiError('conflict', 409, 'exists'))
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    press('F2')
    const input = renameInput()!
    fireEvent.change(input, { target: { value: 'taken' } })
    fireEvent.keyDown(input, { key: 'Enter' })
    const alert = await screen.findByRole('alert')
    expect(alert.textContent).toMatch(/\S/)
    expect(renameInput()).toBe(input)
    expect(input.getAttribute('aria-invalid')).toBe('true')
  })

  it('refuses empty and duplicate names before asking the hub', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    press('F2')
    const input = renameInput()!
    fireEvent.change(input, { target: { value: '   ' } })
    fireEvent.keyDown(input, { key: 'Enter' })
    expect((await screen.findByRole('alert')).textContent).toMatch(/empty/)
    fireEvent.change(input, { target: { value: 'a.png' } })
    fireEvent.keyDown(input, { key: 'Enter' })
    await waitFor(() => expect(screen.getByRole('alert').textContent).toMatch(/already exists/))
    expect(h.ops.rename).not.toHaveBeenCalled()
  })

  it('keys typed in the field do not reach the list', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    press('F2')
    const input = renameInput()!
    fireEvent.keyDown(input, { key: 'Delete' })
    fireEvent.keyDown(input, { key: 'a', ctrlKey: true })
    expect(h.ops.trash).not.toHaveBeenCalled()
    expect(rows().filter((r) => r.getAttribute('aria-selected') === 'true')).toHaveLength(1)
  })

  it('works on a grid tile too', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    fireEvent.click(screen.getByRole('button', { name: 'Grid view' }))
    const tiles = await screen.findAllByTestId('file-tile')
    fireEvent.click(tiles[2]!) // b.txt
    press('F2')
    const input = renameInput()!
    expect(within(tiles[2]!).getByRole('textbox')).toBe(input)
    fireEvent.change(input, { target: { value: 'z.txt' } })
    fireEvent.keyDown(input, { key: 'Enter' })
    await waitFor(() => expect(h.ops.rename).toHaveBeenCalledWith('node-a', expect.objectContaining({ path: '/data/b.txt' }), 'z.txt'))
  })

  it('does not open a file when double-clicking inside the field', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    press('ArrowDown') // a.png
    press('F2')
    const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {})
    fireEvent.doubleClick(renameInput()!)
    expect(click).not.toHaveBeenCalled()
    expect(h.recordRecent).not.toHaveBeenCalled()
    click.mockRestore()
  })
})

describe('keyboard shortcuts', () => {
  it('Delete sends the whole selection to the trash', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('a', { ctrlKey: true })
    press('Delete')
    expect(h.ops.trash).toHaveBeenCalledTimes(1)
    const [n, entries] = h.ops.trash.mock.calls[0] as [string, FileEntry[]]
    expect(n).toBe('node-a')
    expect(entries.map((e) => e.path)).toEqual(['/data/docs', '/data/a.png', '/data/b.txt'])
  })

  it('ignores a held-down Delete: only the first press acts', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('a', { ctrlKey: true })
    press('Delete', { repeat: true })
    expect(h.ops.trash).not.toHaveBeenCalled()
    press('Delete')
    press('Delete', { repeat: true })
    expect(h.ops.trash).toHaveBeenCalledTimes(1)
  })

  it('does not start a second trash or paste while the first is still running', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    let finish: () => void = () => undefined
    h.ops.trash.mockImplementation(() => new Promise<void>((resolve) => (finish = resolve)))
    press('a', { ctrlKey: true })
    press('Delete')
    press('Delete')
    fireEvent.click(screen.getByTestId('trash'))
    expect(h.ops.trash).toHaveBeenCalledTimes(1)
    await act(async () => finish())
    press('Delete')
    expect(h.ops.trash).toHaveBeenCalledTimes(2)
    finish()
  })

  it('Delete with nothing selected does nothing', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('Delete')
    expect(h.ops.trash).not.toHaveBeenCalled()
    expect(h.notices.error).not.toHaveBeenCalled()
  })

  it('Ctrl+C then Ctrl+V in another folder pastes', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    press('ArrowDown', { shiftKey: true }) // docs + a.png
    press('c', { ctrlKey: true })
    expect((h.clipStore.clip as ClipboardState).mode).toBe('copy')
    expect((h.clipStore.clip as ClipboardState).items.map((e) => e.path)).toEqual(['/data/docs', '/data/a.png'])
    expect((h.clipStore.clip as ClipboardState).sourceDir).toBe('/data')

    // Same folder: the decision says no, and the user is told why.
    press('v', { ctrlKey: true })
    expect(h.ops.paste).not.toHaveBeenCalled()
    expect(h.notices.error).toHaveBeenCalledWith('Those items are already in this folder.')

    // From a different folder it goes through.
    act(() => h.clipStore.set({ mode: 'copy', node: 'node-a', sourceDir: '/other', items: [entry('x', {}, '/other')] }))
    press('v', { metaKey: true })
    expect(h.ops.paste).toHaveBeenCalledWith({ node: 'node-a', dir: '/data' })
  })

  it('Ctrl+X puts a cut on the clipboard', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    press('x', { ctrlKey: true })
    expect((h.clipStore.clip as ClipboardState).mode).toBe('cut')
  })

  it('Ctrl+V with an empty clipboard says so', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('v', { ctrlKey: true })
    expect(h.ops.paste).not.toHaveBeenCalled()
    expect(h.notices.info).toHaveBeenCalledWith('Nothing to paste.')
  })

  it('leaves copy to the browser while text is selected on the page', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    const spy = vi.spyOn(window, 'getSelection').mockReturnValue({ toString: () => 'some text' } as Selection)
    press('c', { ctrlKey: true })
    spy.mockRestore()
    expect(h.clipStore.clip).toBeNull()
  })

  it('does not act while typing in an input', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('a', { ctrlKey: true })
    const input = document.createElement('input')
    document.body.appendChild(input)
    input.focus()
    for (const init of [{ key: 'Delete' }, { key: 'F2' }, { key: 'v', ctrlKey: true }, { key: 'n', ctrlKey: true, shiftKey: true }]) {
      fireEvent.keyDown(input, init)
    }
    input.remove()
    expect(h.ops.trash).not.toHaveBeenCalled()
    expect(h.ops.paste).not.toHaveBeenCalled()
    expect(h.ops.mkdir).not.toHaveBeenCalled()
    expect(renameInput()).toBeNull()
  })

  it('does not act inside a dialog or menu', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('a', { ctrlKey: true })
    const dialog = document.createElement('div')
    dialog.setAttribute('role', 'dialog')
    const btn = document.createElement('button')
    dialog.appendChild(btn)
    document.body.appendChild(dialog)
    fireEvent.keyDown(btn, { key: 'Delete' })
    dialog.remove()
    expect(h.ops.trash).not.toHaveBeenCalled()
  })

  it('does not trash from toolbar buttons that hold focus', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('a', { ctrlKey: true })
    fireEvent.keyDown(screen.getByRole('button', { name: 'Refresh' }), { key: 'Delete' })
    expect(h.ops.trash).not.toHaveBeenCalled()
  })
})

describe('blocked writes', () => {
  it('shortcuts show the reason instead of acting when the node is offline', async () => {
    mockHub({ node: node({ online: false }), cached: true })
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    for (const init of [
      { key: 'F2' },
      { key: 'Delete' },
      { key: 'x', ctrlKey: true },
      { key: 'c', ctrlKey: true },
      { key: 'v', ctrlKey: true },
      { key: 'N', ctrlKey: true, shiftKey: true },
    ]) {
      press(init.key, init)
    }
    expect(h.ops.trash).not.toHaveBeenCalled()
    expect(h.ops.mkdir).not.toHaveBeenCalled()
    expect(h.ops.paste).not.toHaveBeenCalled()
    expect(h.clipStore.clip).toBeNull()
    expect(renameInput()).toBeNull()
    expect(h.notices.error).toHaveBeenCalledTimes(6)
    expect(h.notices.error).toHaveBeenCalledWith('node-a is offline.')
    expect(h.notices.error).toHaveBeenCalledWith('node-a is offline. Changes need the node online.')
  })

  it('read-only paths block changes but not copying', async () => {
    mockHub({ node: node({ read_only_paths: ['/data'] }) })
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    press('Delete')
    press('x', { ctrlKey: true })
    press('F2')
    press('N', { ctrlKey: true, shiftKey: true })
    expect(h.ops.trash).not.toHaveBeenCalled()
    expect(h.ops.mkdir).not.toHaveBeenCalled()
    expect(h.clipStore.clip).toBeNull()
    expect(h.notices.error).toHaveBeenCalledTimes(4)
    expect(h.notices.error).toHaveBeenCalledWith('/data/docs is read-only.')
    expect(h.notices.error).toHaveBeenCalledWith('/data is read-only.')

    press('c', { ctrlKey: true })
    expect((h.clipStore.clip as ClipboardState).mode).toBe('copy')
  })
})

describe('toolbar', () => {
  it('has upload, the New menu and star with nothing selected, and gives upload the write reason', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    expect(screen.getByTestId('upload')).toBeTruthy()
    expect(screen.queryByTestId('new-folder')).toBeNull()
    for (const id of ['new-folder', 'new-file', 'new-upload-files', 'new-upload-folder']) {
      expect(newMenuItem(id).getAttribute('aria-disabled')).toBeNull()
    }
    closeNewMenu()
    expect(screen.getByTestId('star-folder')).toBeTruthy()
    expect(screen.queryByTestId('rename')).toBeNull()
    expect(screen.queryByTestId('trash')).toBeNull()
    expect(screen.queryByTestId('paste')).toBeNull()
    expect(h.uploadProps.at(-1)).toMatchObject({ node: 'node-a', dir: '/data', disabledReason: null })
  })

  it('shows selection actions: rename for one item only, and they act', async () => {
    mockHub()
    mount()
    const list = await screen.findAllByTestId('file-row')
    fireEvent.click(list[2]!)
    expect(screen.getByTestId('rename')).toBeTruthy()
    fireEvent.click(screen.getByTestId('rename'))
    expect(renameInput()?.value).toBe('b.txt')
    fireEvent.keyDown(renameInput()!, { key: 'Escape' })

    fireEvent.click(list[1]!, { ctrlKey: true })
    expect(screen.queryByTestId('rename')).toBeNull()
    fireEvent.click(screen.getByTestId('copy'))
    expect((h.clipStore.clip as ClipboardState).items).toHaveLength(2)
    fireEvent.click(screen.getByTestId('cut'))
    expect((h.clipStore.clip as ClipboardState).mode).toBe('cut')
    fireEvent.click(screen.getByTestId('trash'))
    expect(h.ops.trash).toHaveBeenCalledWith('node-a', expect.arrayContaining([expect.objectContaining({ path: '/data/b.txt' }), expect.objectContaining({ path: '/data/a.png' })]))
  })

  it('shows Paste once the clipboard has something, enabled per the decision', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    act(() => h.clipStore.set({ mode: 'cut', node: 'node-a', sourceDir: '/data', items: [entry('x', {}, '/data')] }))
    const paste = screen.getByTestId('paste')
    expect(paste.getAttribute('aria-disabled')).toBe('true')
    expect(paste.getAttribute('title')).toBe('Those items are already in this folder.')
    expect(paste.getAttribute('aria-description')).toBe('Those items are already in this folder.')
    fireEvent.click(paste)
    expect(h.ops.paste).not.toHaveBeenCalled()

    act(() => h.clipStore.set({ mode: 'cut', node: 'node-a', sourceDir: '/other', items: [entry('x', {}, '/other')] }))
    expect(screen.getByTestId('paste').getAttribute('aria-disabled')).toBeNull()
    fireEvent.click(screen.getByTestId('paste'))
    expect(h.ops.paste).toHaveBeenCalledWith({ node: 'node-a', dir: '/data' })
  })

  it('disables everything that writes, each with its reason, when the node is offline', async () => {
    mockHub({ node: node({ online: false }), cached: true })
    mount()
    const list = await screen.findAllByTestId('file-row')
    fireEvent.click(list[2]!)
    act(() => h.clipStore.set({ mode: 'copy', node: 'node-a', sourceDir: '/other', items: [entry('x', {}, '/other')] }))
    const writeReason = 'node-a is offline.'
    const paste = screen.getByTestId('paste')
    expect(paste.getAttribute('aria-disabled')).toBe('true')
    expect(paste.getAttribute('title')).toBe(writeReason)
    expect(paste.getAttribute('aria-description')).toBe(writeReason)
    for (const id of ['new-folder', 'new-file', 'new-upload-files', 'new-upload-folder']) {
      const el = newMenuItem(id)
      expect(el.getAttribute('aria-disabled')).toBe('true')
      expect(el.getAttribute('aria-description')).toBe(writeReason)
    }
    fireEvent.click(newMenuItem('new-folder'))
    closeNewMenu()
    for (const id of ['rename', 'cut', 'trash']) {
      expect(screen.getByTestId(id).getAttribute('aria-disabled')).toBe('true')
      expect(screen.getByTestId(id).getAttribute('title')).toBe(writeReason)
    }
    expect(screen.getByTestId('copy').getAttribute('title')).toBe('node-a is offline. Changes need the node online.')
    expect(h.uploadProps.at(-1)?.disabledReason).toBe(writeReason)
    fireEvent.click(screen.getByTestId('trash'))
    expect(h.ops.trash).not.toHaveBeenCalled()
    expect(h.ops.mkdir).not.toHaveBeenCalled()
  })

  it('names the read-only path that blocks the selection', async () => {
    mockHub({ node: node({ read_only_paths: ['/data/docs'] }) })
    mount()
    const list = await screen.findAllByTestId('file-row')
    // The folder itself is writable, so new folder is on; the read-only entry can't be trashed.
    expect(newMenuItem('new-folder').getAttribute('aria-disabled')).toBeNull()
    closeNewMenu()
    fireEvent.click(list[0]!) // docs
    expect(screen.getByTestId('trash').getAttribute('title')).toBe('/data/docs is read-only.')
    fireEvent.click(list[1]!) // a.png
    expect(screen.getByTestId('trash').getAttribute('aria-disabled')).toBeNull()
  })

  it('stars and unstars the current folder', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    expect(screen.getByTestId('star-folder').getAttribute('aria-label')).toBe('Star folder')
    fireEvent.click(screen.getByTestId('star-folder'))
    expect(h.pins.toggle).toHaveBeenCalledWith('node-a', '/data', 'dir')
    cleanup()
    h.pins.findPin.mockReturnValue({ id: 7, node: 'node-a', path: '/data' })
    mount()
    await screen.findAllByTestId('file-row')
    expect(screen.getByTestId('star-folder').getAttribute('aria-pressed')).toBe('true')
    expect(screen.getByTestId('star-folder').getAttribute('aria-label')).toBe('Remove from Starred')
    fireEvent.click(screen.getByTestId('star-folder'))
    expect(h.pins.toggle).toHaveBeenCalledTimes(2)
  })
})

describe('new folder', () => {
  it('picks the first free name, creates it, and renames it once it is listed', async () => {
    const hub = mockHub({ entries: [...base(), folder('New folder', {}, '/data')] })
    mount()
    await screen.findAllByTestId('file-row')
    h.ops.mkdir.mockImplementationOnce(async (_n: string, dir: string, name: string) => {
      const made = folder(name, {}, dir)
      hub.entries = [...hub.entries, made]
      notifyFolderChanged('node-a', dir)
      return made
    })
    press('N', { ctrlKey: true, shiftKey: true })
    await waitFor(() => expect(h.ops.mkdir).toHaveBeenCalledWith('node-a', '/data', 'New folder (2)'))
    const input = await waitFor(() => {
      const el = renameInput()
      expect(el).not.toBeNull()
      return el!
    })
    expect(input.value).toBe('New folder (2)')
    expect(input.closest('[data-testid="file-row"]')?.getAttribute('data-path')).toBe('/data/New folder (2)')
    expect(rows().filter((r) => r.getAttribute('aria-selected') === 'true').map((r) => r.getAttribute('data-path'))).toEqual([
      '/data/New folder (2)',
    ])
  })

  it('the New menu in the toolbar does the same', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    fireEvent.click(newMenuItem('new-folder'))
    await waitFor(() => expect(h.ops.mkdir).toHaveBeenCalledWith('node-a', '/data', 'New folder'))
  })

  it('reports a failed mkdir as a notice and starts no rename', async () => {
    mockHub()
    h.ops.mkdir.mockRejectedValueOnce(new ApiError('permission_denied', 403, 'no'))
    mount()
    await screen.findAllByTestId('file-row')
    fireEvent.click(newMenuItem('new-folder'))
    await waitFor(() => expect(h.notices.error).toHaveBeenCalledWith(expect.stringMatching(/Permission denied/)))
    expect(renameInput()).toBeNull()
  })
})

describe('reload', () => {
  it('refetches the folder when something under it changes, keeping the selection', async () => {
    const hub = mockHub()
    mount()
    const list = await screen.findAllByTestId('file-row')
    fireEvent.click(list[1]!) // a.png
    hub.entries = [...base(), entry('new.txt', {}, '/data')]
    act(() => notifyFolderChanged('node-a', '/data'))
    await waitFor(() => expect(screen.getByTestId('item-count').textContent).toBe('1 of 4 selected'))
    expect(rows().filter((r) => r.getAttribute('aria-selected') === 'true').map((r) => r.getAttribute('data-path'))).toEqual(['/data/a.png'])
    // A change elsewhere is ignored.
    const calls = (fetch as unknown as ReturnType<typeof vi.fn>).mock.calls.length
    act(() => notifyFolderChanged('node-a', '/elsewhere'))
    expect((fetch as unknown as ReturnType<typeof vi.fn>).mock.calls.length).toBe(calls)
  })
})

describe('drag and drop', () => {
  const dt = () => ({ setData: vi.fn(), types: [] as string[], effectAllowed: '' })

  it('starts an internal drag with the whole selection when the dragged row is selected', async () => {
    mockHub()
    mount()
    const list = await screen.findAllByTestId('file-row')
    fireEvent.click(list[1]!)
    fireEvent.click(list[2]!, { ctrlKey: true })
    const data = dt()
    fireEvent.dragStart(list[1]!, { dataTransfer: data })
    expect(data.setData).toHaveBeenCalledWith('DownloadURL', expect.any(String))
    expect(h.startInternalDrag).toHaveBeenCalledTimes(1)
    const [dataTransfer, n, dir, items] = h.startInternalDrag.mock.calls[0] as [unknown, string, string, FileEntry[]]
    expect(dataTransfer).toBe(data)
    expect([n, dir]).toEqual(['node-a', '/data'])
    expect(items.map((e) => e.path)).toEqual(['/data/a.png', '/data/b.txt'])
    fireEvent.dragEnd(list[1]!)
    expect(h.endInternalDrag).toHaveBeenCalled()
  })

  it('drags just the row when it is not part of the selection', async () => {
    mockHub()
    mount()
    const list = await screen.findAllByTestId('file-row')
    fireEvent.click(list[1]!)
    fireEvent.dragStart(list[2]!, { dataTransfer: dt() })
    const items = h.startInternalDrag.mock.calls[0]![3] as FileEntry[]
    expect(items.map((e) => e.path)).toEqual(['/data/b.txt'])
  })

  it('does not start an internal drag while the node is offline', async () => {
    mockHub({ node: node({ online: false }), cached: true })
    mount()
    const list = await screen.findAllByTestId('file-row')
    fireEvent.dragStart(list[2]!, { dataTransfer: dt() })
    expect(h.startInternalDrag).not.toHaveBeenCalled()
  })

  it('makes only folders and breadcrumb segments above the current folder drop targets', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    const targets = h.dropTargets.filter(Boolean) as { node: string; dir: string }[]
    expect(targets.map((t) => t.dir)).toEqual(expect.arrayContaining(['/data/docs', '/']))
    expect(targets.some((t) => t.dir === '/data/a.png')).toBe(false)
    // "data" is the current folder, so it isn't a target.
    expect(targets.some((t) => t.dir === '/data')).toBe(false)
  })

  it('highlights a valid folder and marks an invalid one with the reason', async () => {
    h.drop.state = 'valid'
    mockHub()
    mount()
    const list = await screen.findAllByTestId('file-row')
    expect(list[0]!.className).toContain('is-drop-valid')
    expect(list[1]!.className).not.toContain('is-drop-valid')
    cleanup()
    h.drop.state = 'invalid'
    h.drop.reason = 'Other nodes arrive in a later version.'
    mockHub()
    mount()
    const again = await screen.findAllByTestId('file-row')
    expect(again[0]!.className).toContain('is-drop-invalid')
    expect(again[0]!.getAttribute('title')).toBe('Other nodes arrive in a later version.')
    expect(again[1]!.getAttribute('title')).toBeNull()
    const crumb = screen.getByRole('navigation', { name: 'Breadcrumb' }).querySelector('a')!
    expect(crumb.className).toContain('is-drop-invalid')
    expect(crumb.getAttribute('title')).toBe('Other nodes arrive in a later version.')
  })
})

describe('recents', () => {
  it('records a download started from the folder view (Ctrl/Cmd+Enter)', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {})
    press('ArrowDown')
    press('ArrowDown') // a.png
    press('Enter', { ctrlKey: true })
    expect(h.recordRecent).toHaveBeenCalledWith('node-a', '/data/a.png', 'downloaded')
    click.mockRestore()
  })

  it('records the toolbar download, but not a click on a file name (that only selects)', async () => {
    mockHub()
    mount()
    const list = await screen.findAllByTestId('file-row')
    fireEvent.click(list[2]!)
    fireEvent.click(screen.getByTestId('download-file'))
    expect(h.recordRecent).toHaveBeenCalledWith('node-a', '/data/b.txt', 'downloaded')
    h.recordRecent.mockClear()
    fireEvent.click(list[2]!.querySelector('a')!)
    expect(h.recordRecent).not.toHaveBeenCalled()
  })

  it('does not record folders', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    press('Enter')
    expect(h.recordRecent).not.toHaveBeenCalled()
  })
})
