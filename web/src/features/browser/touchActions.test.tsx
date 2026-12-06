import { useEffect } from 'react'
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import type { FileEntry, NodeSummary } from '../../proto/generated'
import { testNode } from '../fileops/testNodes'
import { NodesProvider } from '../nodes/nodes'
import { BrowserPage } from './BrowserPage'
import { entry, folder } from './testData'

// The touch paths: the "Actions for …" menu, select mode with its bar, and the Copy to / Move to picker.
const h = vi.hoisted(() => ({
  ops: { paste: vi.fn(), transfer: vi.fn(), trash: vi.fn(), mkdir: vi.fn(), rename: vi.fn() },
  notices: { error: vi.fn(), info: vi.fn() },
  recordRecent: vi.fn(),
  /** What the quick look mock installs as its "discard unsaved edits?" guard. */
  guard: vi.fn(),
}))

vi.mock('../fileops/useFileOps', () => ({ useFileOps: () => h.ops }))
vi.mock('../fileops/FileOpsProvider', () => ({
  useNotices: () => h.notices,
  useConfirm: () => async () => false,
  useConflictResolver: () => async () => ({ mode: 'cancel' }),
  FileOpsProvider: ({ children }: { children: React.ReactNode }) => children,
}))
vi.mock('../fileops/dnd', () => ({
  INTERNAL_DRAG_MIME: 'application/x-keepnet-items',
  startInternalDrag: vi.fn(),
  endInternalDrag: vi.fn(),
  isInternalDrag: () => false,
  useDropTarget: () => {
    const noop = () => undefined
    return { handlers: { onDragEnter: noop, onDragOver: noop, onDragLeave: noop, onDrop: noop }, state: 'idle', reason: null }
  },
}))
vi.mock('../library/api', () => ({ recordRecent: h.recordRecent }))
vi.mock('../library/pins', () => ({ usePins: () => ({ pins: [], status: 'ready', findPin: () => undefined, pin: vi.fn(), unpin: vi.fn() }) }))
vi.mock('../upload/UploadButton', () => ({ UploadButton: () => null }))
vi.mock('../preview/QuickLook', () => ({
  QuickLook: ({ entry: e, guardRef }: { entry: FileEntry | null; guardRef: { current: ((action: () => void) => void) | null } }) => {
    useEffect(() => {
      guardRef.current = h.guard
      return () => {
        guardRef.current = null
      }
    }, [guardRef])
    return <div role="dialog" aria-label="Quick look">{e?.name}</div>
  },
}))

const json = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })

const nodeA = testNode({ name: 'node-a' })
const nodeB = testNode({ name: 'node-b', id: 'id-b' })
const nodeC = testNode({ name: 'node-c', id: 'id-c', online: false })

const base = (): FileEntry[] => [
  entry('b.txt', { size: 2048, category: 'document' }, '/data'),
  folder('docs', {}, '/data'),
  entry('a.png', { size: 10, category: 'image' }, '/data'),
]

/** What each folder lists, by "node path". Unknown folders list empty. */
let folders: Record<string, FileEntry[]>
let nodes: NodeSummary[]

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

function setPhone(phone: boolean) {
  vi.stubGlobal(
    'matchMedia',
    (query: string) => ({
      matches: phone && (query.includes('max-width: 767px') || query.includes('pointer: coarse')),
      media: query,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
    }),
  )
}

beforeEach(() => {
  window.localStorage.clear()
  window.history.replaceState(null, '', '/n/node-a/data')
  nodes = [nodeA, nodeB, nodeC]
  folders = {
    'node-a /data': base(),
    'node-b /': [folder('inbox', {}, ''), folder('archive', {}, ''), entry('readme.txt', {}, '')],
    'node-b /inbox': [folder('2026', {}, '/inbox')],
  }
  vi.stubGlobal(
    'fetch',
    vi.fn(async (url: string) => {
      if (url.startsWith('/api/v1/nodes?') || url === '/api/v1/nodes') return json(200, { nodes })
      const m = /\/nodes\/([^/]+)\/list\?path=(.*)$/.exec(url)
      if (m) {
        const key = `${decodeURIComponent(m[1]!)} ${decodeURIComponent(m[2]!)}`
        return json(200, { node: m[1], path: decodeURIComponent(m[2]!), entries: folders[key] ?? [], cached: false })
      }
      return json(404, { error: { code: 'not_found', message: 'nope' } })
    }),
  )
  h.guard.mockImplementation((action: () => void) => action())
  h.ops.trash.mockResolvedValue(undefined)
  h.ops.transfer.mockResolvedValue(undefined)
  h.ops.rename.mockImplementation(async (_n: string, e: FileEntry, name: string) => ({ ...e, name, path: `/data/${name}` }))
  h.ops.mkdir.mockImplementation(async (_n: string, dir: string, name: string) => folder(name, {}, dir === '/' ? '' : dir))
})
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
  vi.clearAllMocks()
})

const mount = () =>
  render(
    <NodesProvider>
      <BrowserPage node="node-a" path="/data" />
    </NodesProvider>,
  )

const openMenu = async (name: string) => {
  fireEvent.click(await screen.findByRole('button', { name: `Actions for ${name}` }))
  return screen.findByRole('menu', { name: `Actions for ${name}` })
}
const item = (menu: HTMLElement, name: string) => within(menu).getByRole('menuitem', { name })

describe('the actions menu', () => {
  it('every row has an actions button, and a file offers the contract items', async () => {
    mount()
    await screen.findAllByTestId('file-row')
    for (const n of ['docs', 'a.png', 'b.txt']) expect(screen.getByRole('button', { name: `Actions for ${n}` })).toBeTruthy()
    const menu = await openMenu('b.txt')
    expect(within(menu).getAllByRole('menuitem').map((i) => i.textContent)).toEqual([
      'Open',
      'Quick look',
      'Download',
      'Select',
      'Rename',
      'Copy to…',
      'Move to…',
      'Move to trash',
    ])
  })

  it('a folder has no quick look', async () => {
    mount()
    const menu = await openMenu('docs')
    expect(within(menu).queryByRole('menuitem', { name: 'Quick look' })).toBeNull()
    expect(within(menu).getByRole('menuitem', { name: 'Open' })).toBeTruthy()
  })

  const filesScope = () => document.querySelector('[data-focus-scope="files"]')

  it('focus moves into the menu when it opens', async () => {
    mount()
    const menu = await openMenu('b.txt')
    expect(document.activeElement).toBe(within(menu).getByRole('menuitem', { name: 'Open' }))
    // The panel itself can hold focus too, so a click on its padding keeps the keys inside the menu.
    expect(menu.parentElement?.getAttribute('tabindex')).toBe('-1')
  })

  it('Escape closes it and gives focus to the file list, not the Actions button', async () => {
    mount()
    await openMenu('b.txt')
    fireEvent.keyDown(screen.getByRole('menuitem', { name: 'Open' }), { key: 'Escape' })
    expect(screen.queryByRole('menu')).toBeNull()
    expect(document.activeElement).toBe(filesScope())
  })

  it('Tab, the backdrop and choosing an item also hand focus to the file list', async () => {
    mount()
    await openMenu('b.txt')
    fireEvent.keyDown(screen.getByRole('menuitem', { name: 'Open' }), { key: 'Tab' })
    expect(screen.queryByRole('menu')).toBeNull()
    expect(document.activeElement).toBe(filesScope())

    await openMenu('b.txt')
    fireEvent.click(screen.getByRole('menu').parentElement!.parentElement!)
    expect(screen.queryByRole('menu')).toBeNull()
    expect(document.activeElement).toBe(filesScope())

    const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {})
    fireEvent.click(item(await openMenu('b.txt'), 'Download'))
    expect(document.activeElement).toBe(filesScope())
    click.mockRestore()
  })

  it('after the menu closes, Space is the list\'s Space (quick look), not the Actions button\'s', async () => {
    mount()
    await screen.findAllByTestId('file-row')
    fireEvent.click(screen.getAllByTestId('file-row').find((r) => r.getAttribute('data-path') === '/data/b.txt')!.querySelector('.cell-size')!)
    await openMenu('b.txt')
    fireEvent.keyDown(screen.getByRole('menuitem', { name: 'Open' }), { key: 'Escape' })
    fireEvent.keyDown(document.activeElement!, { key: ' ' })
    expect((await screen.findByRole('dialog', { name: 'Quick look' })).textContent).toBe('b.txt')
    expect(screen.queryByRole('menu')).toBeNull()
  })

  it('while it is open the list keys do nothing, and Escape closes it even when focus left it', async () => {
    mount()
    await screen.findAllByTestId('file-row')
    fireEvent.click(screen.getByRole('button', { name: 'Select' }))
    fireEvent.click(screen.getAllByTestId('file-row')[0]!.querySelector('.cell-size')!)
    await openMenu('b.txt')
    ;(document.activeElement as HTMLElement).blur()
    fireEvent.keyDown(document.body, { key: 'a', ctrlKey: true })
    expect(screen.getByTestId('selection-count').textContent).toBe('1 selected')
    fireEvent.keyDown(document.body, { key: 'Escape' })
    expect(screen.queryByRole('menu')).toBeNull()
    // The Escape went to the menu; select mode and the selection are still there.
    expect(screen.getByRole('button', { name: 'Select' }).getAttribute('aria-pressed')).toBe('true')
    expect(screen.getByTestId('selection-count').textContent).toBe('1 selected')
    expect(document.activeElement).toBe(filesScope())
  })

  it('a file the hub only ever downloads has no Open in its menu', async () => {
    folders['node-a /data'] = [entry('page.html', {}, '/data'), entry('plain.txt', {}, '/data')]
    mount()
    const html = await openMenu('page.html')
    expect(within(html).queryByRole('menuitem', { name: 'Open' })).toBeNull()
    expect(within(html).getByRole('menuitem', { name: 'Download' })).toBeTruthy()
    fireEvent.keyDown(html, { key: 'Escape' })
    expect(within(await openMenu('plain.txt')).getByRole('menuitem', { name: 'Open' })).toBeTruthy()
  })

  it('Rename opens the inline field for that row', async () => {
    mount()
    const menu = await openMenu('b.txt')
    fireEvent.click(item(menu, 'Rename'))
    const input = (await screen.findByRole('textbox', { name: 'New name for b.txt' })) as HTMLInputElement
    expect(input.value).toBe('b.txt')
    fireEvent.change(input, { target: { value: 'c.txt' } })
    fireEvent.keyDown(input, { key: 'Enter' })
    await waitFor(() => expect(h.ops.rename).toHaveBeenCalledWith('node-a', expect.objectContaining({ path: '/data/b.txt' }), 'c.txt'))
  })

  it('Move to trash trashes just that entry', async () => {
    mount()
    const menu = await openMenu('a.png')
    fireEvent.click(item(menu, 'Move to trash'))
    await waitFor(() => expect(h.ops.trash).toHaveBeenCalledWith('node-a', [expect.objectContaining({ path: '/data/a.png' })]))
    expect(screen.queryByRole('menu')).toBeNull()
  })

  it('Download starts a download of the file and of a folder as a zip', async () => {
    const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {})
    mount()
    fireEvent.click(item(await openMenu('b.txt'), 'Download'))
    expect(click).toHaveBeenCalledTimes(1)
    expect(h.recordRecent).toHaveBeenCalledWith('node-a', '/data/b.txt', 'downloaded')
    fireEvent.click(item(await openMenu('docs'), 'Download'))
    expect(click).toHaveBeenCalledTimes(2)
    click.mockRestore()
  })

  it('Quick look opens the preview on that file', async () => {
    mount()
    fireEvent.click(item(await openMenu('b.txt'), 'Quick look'))
    expect((await screen.findByRole('dialog', { name: 'Quick look' })).textContent).toBe('b.txt')
  })

  it('on an offline node, downloads say why they are off and changes too', async () => {
    nodes = [{ ...nodeA, online: false }, nodeB]
    mount()
    const menu = await openMenu('b.txt')
    expect(item(menu, 'Download').getAttribute('aria-disabled')).toBe('true')
    expect(item(menu, 'Move to trash').getAttribute('aria-disabled')).toBe('true')
    expect(item(menu, 'Quick look').getAttribute('aria-disabled')).toBeNull()
    fireEvent.click(item(menu, 'Move to trash'))
    expect(h.ops.trash).not.toHaveBeenCalled()
  })

  it('"Select" turns select mode on with that entry picked', async () => {
    mount()
    fireEvent.click(item(await openMenu('a.png'), 'Select'))
    expect(screen.getByRole('button', { name: 'Select', pressed: true })).toBeTruthy()
    expect(screen.getByTestId('selection-count').textContent).toBe('1 selected')
  })
})

describe('unsaved edits in quick look', () => {
  it('menu "Select" on another row asks first, and does nothing when the edits are kept', async () => {
    mount()
    fireEvent.click(item(await openMenu('b.txt'), 'Quick look'))
    await screen.findByRole('dialog', { name: 'Quick look' })
    // The previewer is editing b.txt and refuses to leave it until the user decides.
    let proceed: (() => void) | undefined
    h.guard.mockImplementation((action: () => void) => {
      proceed = action
    })
    fireEvent.click(item(await openMenu('a.png'), 'Select'))
    expect(h.guard).toHaveBeenCalledTimes(1)
    expect(screen.getByRole('button', { name: 'Select', pressed: false })).toBeTruthy()
    expect(screen.queryByTestId('selection-bar')).toBeNull()
    expect(screen.getByRole('dialog', { name: 'Quick look' }).textContent).toBe('b.txt')

    // Discarding the edits lets it through.
    act(() => proceed!())
    expect(screen.getByTestId('selection-count').textContent).toBe('1 selected')
    expect(screen.getByRole('dialog', { name: 'Quick look' }).textContent).toBe('a.png')
  })
})

describe('select mode', () => {
  const rowFor = (name: string) => screen.getAllByTestId('file-row').find((r) => r.getAttribute('data-path') === `/data/${name}`)!

  it('the Select button toggles it; taps toggle rows and checkboxes show', async () => {
    mount()
    await screen.findAllByTestId('file-row')
    const toggle = screen.getByRole('button', { name: 'Select' })
    expect(toggle.getAttribute('aria-pressed')).toBe('false')
    expect(screen.queryByTestId('selection-bar')).toBeNull()
    fireEvent.click(toggle)
    expect(toggle.getAttribute('aria-pressed')).toBe('true')
    expect(screen.getByTestId('selection-count').textContent).toBe('Nothing selected')
    expect(screen.getAllByTestId('select-check')).toHaveLength(3)

    fireEvent.click(rowFor('a.png').querySelector('.cell-size')!)
    fireEvent.click(rowFor('b.txt').querySelector('.cell-size')!)
    expect(screen.getByTestId('selection-count').textContent).toBe('2 selected')
    expect(rowFor('a.png').getAttribute('aria-selected')).toBe('true')
    // Tapping again deselects.
    fireEvent.click(rowFor('a.png').querySelector('.cell-size')!)
    expect(screen.getByTestId('selection-count').textContent).toBe('1 selected')
  })

  it('Select all and Cancel', async () => {
    mount()
    await screen.findAllByTestId('file-row')
    fireEvent.click(screen.getByRole('button', { name: 'Select' }))
    fireEvent.click(screen.getByRole('button', { name: 'Select all' }))
    expect(screen.getByTestId('selection-count').textContent).toBe('3 selected')
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }))
    expect(screen.queryByTestId('selection-bar')).toBeNull()
    expect(screen.getByRole('button', { name: 'Select' }).getAttribute('aria-pressed')).toBe('false')
    expect(screen.getAllByTestId('file-row').filter((r) => r.getAttribute('aria-selected') === 'true')).toHaveLength(0)
  })

  it('the bar trashes the selection', async () => {
    mount()
    await screen.findAllByTestId('file-row')
    fireEvent.click(screen.getByRole('button', { name: 'Select' }))
    fireEvent.click(rowFor('a.png').querySelector('.cell-size')!)
    fireEvent.click(rowFor('b.txt').querySelector('.cell-size')!)
    fireEvent.click(within(screen.getByTestId('selection-bar')).getByRole('button', { name: 'Move to trash' }))
    await waitFor(() => expect(h.ops.trash).toHaveBeenCalledTimes(1))
    expect((h.ops.trash.mock.calls[0]![1] as FileEntry[]).map((e) => e.path).sort()).toEqual(['/data/a.png', '/data/b.txt'])
  })

  it('the bar is off with nothing selected', async () => {
    mount()
    await screen.findAllByTestId('file-row')
    fireEvent.click(screen.getByRole('button', { name: 'Select' }))
    const bar = screen.getByTestId('selection-bar')
    for (const name of ['Download', 'Copy to…', 'Move to…', 'Move to trash']) {
      expect(within(bar).getByRole('button', { name }).getAttribute('aria-disabled')).toBe('true')
    }
  })

  it('a double click does not open anything in select mode, but still does outside it', async () => {
    const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {})
    mount()
    await screen.findAllByTestId('file-row')
    fireEvent.doubleClick(rowFor('b.txt').querySelector('.cell-size')!)
    expect(click).toHaveBeenCalledTimes(1)
    fireEvent.click(screen.getByRole('button', { name: 'Select' }))
    fireEvent.doubleClick(rowFor('b.txt').querySelector('.cell-size')!)
    expect(click).toHaveBeenCalledTimes(1)
    click.mockRestore()
  })

  it('the same in the grid', async () => {
    window.localStorage.setItem('keepnet:view:node-a:/data', 'grid')
    const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {})
    mount()
    const tiles = await screen.findAllByTestId('file-tile')
    const tile = tiles.find((t) => t.getAttribute('data-path') === '/data/b.txt')!
    fireEvent.click(screen.getByRole('button', { name: 'Select' }))
    fireEvent.doubleClick(tile.querySelector('.tile-meta')!)
    expect(click).not.toHaveBeenCalled()
    click.mockRestore()
  })

  it("the bar's Download is off for a lone item that is neither a file nor a folder", async () => {
    folders['node-a /data'] = [...base(), entry('pipe', { kind: 'other' }, '/data')]
    mount()
    await screen.findAllByTestId('file-row')
    fireEvent.click(screen.getByRole('button', { name: 'Select' }))
    fireEvent.click(rowFor('pipe').querySelector('.cell-size')!)
    const download = within(screen.getByTestId('selection-bar')).getByRole('button', { name: 'Download' })
    expect(download.getAttribute('aria-disabled')).toBe('true')
    expect(download.getAttribute('aria-description')).toMatch(/can't be downloaded/)
    fireEvent.click(rowFor('b.txt').querySelector('.cell-size')!)
    expect(within(screen.getByTestId('selection-bar')).getByRole('button', { name: 'Download' }).getAttribute('aria-disabled')).toBeNull()
  })

  it('Escape leaves select mode', async () => {
    mount()
    await screen.findAllByTestId('file-row')
    fireEvent.click(screen.getByRole('button', { name: 'Select' }))
    act(() => void fireEvent.keyDown(document.body, { key: 'Escape' }))
    expect(screen.queryByTestId('selection-bar')).toBeNull()
  })

  it('on a phone, tapping a file previews it, but in select mode it only toggles', async () => {
    setPhone(true)
    mount()
    await screen.findAllByTestId('file-row')
    fireEvent.click(rowFor('b.txt'))
    expect((await screen.findByRole('dialog', { name: 'Quick look' })).textContent).toBe('b.txt')
    fireEvent.keyDown(document.body, { key: 'Escape' })
    await waitFor(() => expect(screen.queryByRole('dialog', { name: 'Quick look' })).toBeNull())
    fireEvent.click(screen.getByRole('button', { name: 'Select' }))
    fireEvent.click(rowFor('a.png'))
    expect(screen.queryByRole('dialog', { name: 'Quick look' })).toBeNull()
    expect(screen.getByTestId('selection-count').textContent).toBe('2 selected')
  })
})

describe('select mode on a phone with quick look open', () => {
  it('the selection bar steps out of the way of the full-screen preview and comes back', async () => {
    setPhone(true)
    mount()
    await screen.findAllByTestId('file-row')
    fireEvent.click(screen.getByRole('button', { name: 'Select' }))
    expect(screen.getByTestId('selection-bar')).toBeTruthy()
    fireEvent.click(item(await openMenu('b.txt'), 'Quick look'))
    await screen.findByRole('dialog', { name: 'Quick look' })
    expect(screen.queryByTestId('selection-bar')).toBeNull()
    fireEvent.keyDown(document.body, { key: 'Escape' })
    await waitFor(() => expect(screen.queryByRole('dialog', { name: 'Quick look' })).toBeNull())
    expect(screen.getByTestId('selection-bar')).toBeTruthy()
  })
})

describe('Copy to and Move to', () => {
  const dialog = (name: string) => screen.findByRole('dialog', { name })

  it('copies within the node into a folder picked in the dialog', async () => {
    folders['node-a /data'] = base()
    folders['node-a /'] = [folder('data', {}, ''), folder('backup', {}, '')]
    mount()
    fireEvent.click(item(await openMenu('b.txt'), 'Copy to…'))
    const d = await dialog('Copy to')
    expect(within(d).getByRole('combobox', { name: 'Destination node' })).toBeTruthy()
    // Starts in the current folder; go up and into backup.
    fireEvent.click(await within(d).findByRole('button', { name: 'Up one level' }))
    fireEvent.click(await within(d).findByRole('button', { name: 'backup' }))
    fireEvent.click(within(d).getByRole('button', { name: 'Copy here' }))
    await waitFor(() =>
      expect(h.ops.transfer).toHaveBeenCalledWith('copy', 'node-a', [expect.objectContaining({ path: '/data/b.txt' })], '/backup', 'node-a'),
    )
    expect(screen.queryByRole('dialog', { name: 'Copy to' })).toBeNull()
  })

  it('copies to another node: offline nodes cannot be chosen', async () => {
    mount()
    fireEvent.click(item(await openMenu('b.txt'), 'Copy to…'))
    const d = await dialog('Copy to')
    const select = within(d).getByRole('combobox', { name: 'Destination node' }) as HTMLSelectElement
    const optionC = within(select).getByRole('option', { name: /node-c/ }) as HTMLOptionElement
    expect(optionC.disabled).toBe(true)
    expect(optionC.textContent).toMatch(/offline/)
    fireEvent.change(select, { target: { value: 'node-b' } })
    fireEvent.click(await within(d).findByRole('button', { name: 'inbox' }))
    await within(d).findByRole('button', { name: '2026' })
    fireEvent.click(within(d).getByRole('button', { name: 'Copy here' }))
    await waitFor(() =>
      expect(h.ops.transfer).toHaveBeenCalledWith('copy', 'node-a', [expect.objectContaining({ path: '/data/b.txt' })], '/inbox', 'node-b'),
    )
  })

  it('"Move here" from the selection bar moves everything selected and leaves select mode', async () => {
    mount()
    await screen.findAllByTestId('file-row')
    fireEvent.click(screen.getByRole('button', { name: 'Select' }))
    fireEvent.click(screen.getByRole('button', { name: 'Select all' }))
    fireEvent.click(within(screen.getByTestId('selection-bar')).getByRole('button', { name: 'Move to…' }))
    const d = await dialog('Move to')
    // The same folder: moving into where they already are does nothing.
    expect((within(d).getByRole('button', { name: 'Move here' }) as HTMLButtonElement).disabled).toBe(true)
    expect(within(d).getByRole('status').textContent).toMatch(/already in this folder/)
    fireEvent.change(within(d).getByRole('combobox', { name: 'Destination node' }), { target: { value: 'node-b' } })
    await within(d).findByRole('button', { name: 'archive' })
    fireEvent.click(within(d).getByRole('button', { name: 'Move here' }))
    await waitFor(() => expect(h.ops.transfer).toHaveBeenCalledTimes(1))
    const [op, node, items, dir, destNode] = h.ops.transfer.mock.calls[0]!
    expect([op, node, dir, destNode]).toEqual(['move', 'node-a', '/', 'node-b'])
    expect((items as FileEntry[]).map((e) => e.name).sort()).toEqual(['a.png', 'b.txt', 'docs'])
    await waitFor(() => expect(screen.queryByTestId('selection-bar')).toBeNull())
  })

  it("won't copy a folder into itself", async () => {
    folders['node-a /data/docs'] = []
    mount()
    fireEvent.click(item(await openMenu('docs'), 'Copy to…'))
    const d = await dialog('Copy to')
    fireEvent.click(await within(d).findByRole('button', { name: 'docs' }))
    await waitFor(() => expect(within(d).getByRole('status').textContent).toMatch(/inside itself/))
    expect((within(d).getByRole('button', { name: 'Copy here' }) as HTMLButtonElement).disabled).toBe(true)
  })

  it('a read-only destination folder turns the confirm button off and says why', async () => {
    nodes = [{ ...nodeA, read_only_paths: ['/data/docs'] }, nodeB]
    folders['node-a /data/docs'] = []
    mount()
    fireEvent.click(item(await openMenu('b.txt'), 'Copy to…'))
    const d = await dialog('Copy to')
    fireEvent.click(await within(d).findByRole('button', { name: 'docs' }))
    await waitFor(() => expect(within(d).getByRole('status').textContent).toMatch(/read-only/))
    expect((within(d).getByRole('button', { name: 'Copy here' }) as HTMLButtonElement).disabled).toBe(true)
  })

  it('makes a new folder and goes into it', async () => {
    folders['node-b /'] = []
    mount()
    fireEvent.click(item(await openMenu('b.txt'), 'Copy to…'))
    const d = await dialog('Copy to')
    fireEvent.change(within(d).getByRole('combobox', { name: 'Destination node' }), { target: { value: 'node-b' } })
    await within(d).findByText('No folders here.')
    fireEvent.click(within(d).getByRole('button', { name: 'New folder' }))
    const input = within(d).getByRole('textbox', { name: 'New folder name' }) as HTMLInputElement
    expect(input.value).toBe('New folder')
    fireEvent.change(input, { target: { value: 'Fresh' } })
    fireEvent.click(within(d).getByRole('button', { name: 'Create' }))
    await waitFor(() => expect(h.ops.mkdir).toHaveBeenCalledWith('node-b', '/', 'Fresh'))
    fireEvent.click(await within(d).findByRole('button', { name: 'Copy here' }))
    await waitFor(() => expect(h.ops.transfer).toHaveBeenCalledWith('copy', 'node-a', expect.anything(), '/Fresh', 'node-b'))
  })

  it('Cancel closes without starting anything', async () => {
    mount()
    fireEvent.click(item(await openMenu('b.txt'), 'Move to…'))
    const d = await dialog('Move to')
    fireEvent.click(within(d).getByRole('button', { name: 'Cancel' }))
    expect(screen.queryByRole('dialog', { name: 'Move to' })).toBeNull()
    expect(h.ops.transfer).not.toHaveBeenCalled()
  })
})
