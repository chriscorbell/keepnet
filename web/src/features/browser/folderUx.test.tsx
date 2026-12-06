import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { DEFAULT_PREFS, getPrefs, resetPrefsForTest } from '../../app/prefs'
import type { FileEntry, NodeSummary } from '../../proto/generated'
import { NodesProvider } from '../nodes/nodes'
import { BrowserPage } from './BrowserPage'
import { NewButton } from './NewMenu'
import { entry, folder } from './testData'

vi.mock('../fileops/useFileOps', async () => ({ useFileOps: (await import('./testDoubles')).useFakeFileOps }))
vi.mock('../fileops/dnd', async (orig) => ({
  ...(await orig<object>()),
  useDropTarget: (await import('./testDoubles')).useIdleDropTarget,
}))
vi.mock('../upload/UploadButton', async () => ({ UploadButton: (await import('./testDoubles')).FakeUploadButton }))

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

const plain: FileEntry[] = [
  entry('beta.txt', { size: 10, category: 'document' }, '/data'),
  entry('alpha.txt', { size: 10, category: 'document' }, '/data'),
  entry('apricot.txt', { size: 10, category: 'document' }, '/data'),
  folder('docs', {}, '/data'),
  entry('.env', { size: 4 }, '/data'),
  entry('flagged.txt', { size: 4, hidden: true }, '/data'),
  folder('.config', {}, '/data'),
]

function mockHub(entries: FileEntry[] = plain, over: Partial<NodeSummary> = {}) {
  vi.stubGlobal(
    'fetch',
    vi.fn(async (url: string) => {
      if (url.startsWith('/api/v1/nodes?') || url === '/api/v1/nodes') return json(200, { nodes: [node(over)] })
      if (url.includes('/list?')) return json(200, { node: 'node-a', path: '/data', entries, cached: false })
      return json(404, { error: { code: 'not_found', message: 'nope' } })
    }),
  )
}

const mount = (extra?: React.ReactNode) =>
  render(
    <NodesProvider>
      {extra}
      <BrowserPage node="node-a" path="/data" />
    </NodesProvider>,
  )

const names = () => screen.queryAllByTestId('file-row').map((r) => r.getAttribute('data-path')!.split('/').pop())
const selected = () =>
  screen
    .queryAllByTestId('file-row')
    .filter((r) => r.getAttribute('aria-selected') === 'true')
    .map((r) => r.getAttribute('data-path')!.split('/').pop())
const press = (key: string, init: KeyboardEventInit = {}) => act(() => void fireEvent.keyDown(document.body, { key, ...init }))

beforeEach(() => {
  window.localStorage.clear()
  window.history.replaceState(null, '', '/n/node-a/data')
  resetPrefsForTest()
})
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
  vi.useRealTimers()
})

describe('hidden files', () => {
  it('are left out by default, counted out and out of select-all', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    expect(names()).toEqual(['docs', 'alpha.txt', 'apricot.txt', 'beta.txt'])
    expect(screen.getByTestId('item-count').textContent).toBe('4 items')
    press('a', { ctrlKey: true })
    expect(selected()).toEqual(['docs', 'alpha.txt', 'apricot.txt', 'beta.txt'])
    expect(screen.getByTestId('item-count').textContent).toBe('4 of 4 selected')
  })

  it('show with the switch in the view options menu, and the choice is saved in the preferences', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    fireEvent.click(screen.getByTestId('view-options'))
    const menu = screen.getByRole('menu', { name: 'View options' })
    const toggle = within(menu).getByRole('menuitemcheckbox', { name: 'Show hidden files' })
    expect(toggle.getAttribute('aria-checked')).toBe('false')
    fireEvent.click(toggle)
    await waitFor(() => expect(names()).toContain('.env'))
    expect(names()).toEqual(['.config', 'docs', '.env', 'alpha.txt', 'apricot.txt', 'beta.txt', 'flagged.txt'])
    expect(getPrefs().show_hidden).toBe(true)
    expect(screen.getByTestId('item-count').textContent).toBe('7 items')
  })

  it('toggle with Ctrl+Shift+. and follow the preferences live (another device)', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('.', { ctrlKey: true, shiftKey: true })
    expect(names()).toHaveLength(7)
    press('>', { ctrlKey: true, shiftKey: true, code: 'Period' })
    expect(names()).toHaveLength(4)
    act(() => resetPrefsForTest({ ...DEFAULT_PREFS, show_hidden: true }))
    expect(names()).toHaveLength(7)
  })

  it('a folder with only hidden items says so and offers to show them', async () => {
    mockHub([entry('.env', { size: 4 }, '/data'), folder('.config', {}, '/data')])
    mount()
    await screen.findByTestId('hidden-only-folder')
    expect(screen.getByText('This folder only has hidden items')).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: 'Show hidden files' }))
    await waitFor(() => expect(names()).toEqual(['.config', '.env']))
  })

  it('an empty folder is still just empty', async () => {
    mockHub([])
    mount()
    await screen.findByTestId('empty-folder')
  })
})

describe('the view of a folder', () => {
  const photos = (n: number) => Array.from({ length: n }, (_, i) => entry(`p${i}.jpg`, { size: 5, category: 'image' }, '/data'))

  it('is a list by default and a grid when most of the folder is pictures', async () => {
    mockHub(plain)
    mount()
    await screen.findByTestId('file-list')
    cleanup()
    mockHub([...photos(5), entry('notes.txt', { category: 'document' }, '/data')])
    mount()
    await screen.findByTestId('file-grid')
  })

  it('goes with the default view, and a view chosen for the folder wins over both', async () => {
    mockHub([...photos(5), entry('notes.txt', { category: 'document' }, '/data')])
    resetPrefsForTest({ ...DEFAULT_PREFS, default_view: 'list' })
    mount()
    await screen.findByTestId('file-list')
    fireEvent.click(screen.getByRole('button', { name: 'Grid view' }))
    await screen.findByTestId('file-grid')
    expect(getPrefs().folder_views).toEqual([{ node_id: 'id-a', path: '/data', view: 'grid' }])
    fireEvent.click(screen.getByRole('button', { name: 'List view' }))
    await screen.findByTestId('file-list')
    cleanup()
    // The remembered list wins over the automatic grid.
    resetPrefsForTest({ ...getPrefs(), default_view: null })
    mount()
    await screen.findByTestId('file-list')
  })

  it('changes with the default view option', async () => {
    mockHub(plain)
    mount()
    await screen.findByTestId('file-list')
    fireEvent.click(screen.getByTestId('view-options'))
    fireEvent.click(screen.getByRole('menuitemradio', { name: 'Grid' }))
    await screen.findByTestId('file-grid')
    expect(getPrefs().default_view).toBe('grid')
  })
})

describe('type to select', () => {
  it('jumps to the first name that starts with the typed letters, and builds a prefix', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('b')
    expect(selected()).toEqual(['beta.txt'])
    press('a')
    press('p')
    expect(selected()).toEqual(['beta.txt']) // "bap" matches nothing: the cursor stays
    vi.useFakeTimers({ toFake: ['Date'] })
    vi.setSystemTime(Date.now() + 5000)
    press('a')
    press('p')
    expect(selected()).toEqual(['apricot.txt'])
  })

  it('steps through the matches when one letter is repeated, and ignores Ctrl and Alt keys', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('a')
    expect(selected()).toEqual(['alpha.txt'])
    press('a')
    expect(selected()).toEqual(['apricot.txt'])
    press('a')
    expect(selected()).toEqual(['alpha.txt'])
    press('d', { altKey: true })
    expect(selected()).toEqual(['alpha.txt'])
  })

  it('leaves Space to quick look until a word is being typed', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('ArrowDown')
    press('ArrowDown') // the first entry is a folder, which Space leaves alone
    press(' ')
    expect(screen.getByTestId('quicklook')).toBeTruthy()
  })
})

describe('the folder menu', () => {
  it('sets and resets the start folder', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    fireEvent.contextMenu(screen.getByTestId('file-list'))
    let menu = await screen.findByRole('menu', { name: 'Actions for this folder' })
    fireEvent.click(within(menu).getByRole('menuitem', { name: 'Set as start folder' }))
    expect(getPrefs().start_folders).toEqual({ 'id-a': '/data' })
    fireEvent.contextMenu(screen.getByTestId('file-list'))
    menu = await screen.findByRole('menu', { name: 'Actions for this folder' })
    fireEvent.click(within(menu).getByRole('menuitem', { name: 'Reset start folder' }))
    expect(getPrefs().start_folders).toEqual({})
  })

  it('has the same two items in the view options menu, for phones that have no right-click', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    fireEvent.click(screen.getByTestId('view-options'))
    fireEvent.click(screen.getByRole('menuitem', { name: 'Set as start folder' }))
    expect(getPrefs().start_folders).toEqual({ 'id-a': '/data' })
    fireEvent.click(screen.getByTestId('view-options'))
    fireEvent.click(screen.getByRole('menuitem', { name: 'Reset start folder' }))
    expect(getPrefs().start_folders).toEqual({})
  })

  it('offers no start folder item where the machine opens already', async () => {
    mockHub(plain, { start_path: '/data' })
    mount()
    await screen.findAllByTestId('file-row')
    fireEvent.contextMenu(screen.getByTestId('file-list'))
    const menu = await screen.findByRole('menu', { name: 'Actions for this folder' })
    expect(within(menu).queryByRole('menuitem', { name: /start folder/ })).toBeNull()
  })
})

describe('the New menu', () => {
  it('says to open a folder first when none is on screen', () => {
    render(<NewButton variant="sidebar" />)
    fireEvent.click(screen.getByTestId('new-button-sidebar'))
    const menu = screen.getByRole('menu', { name: 'New' })
    for (const item of within(menu).getAllByRole('menuitem')) {
      expect(item.getAttribute('aria-disabled')).toBe('true')
      expect(item.getAttribute('aria-description')).toBe('Open a folder first')
    }
  })

  it('from the sidebar acts on the folder on screen: New file asks for a name with the stem selected', async () => {
    mockHub()
    mount(<NewButton variant="sidebar" />)
    await screen.findAllByTestId('file-row')
    fireEvent.click(screen.getByTestId('new-button-sidebar'))
    fireEvent.click(within(screen.getByRole('menu', { name: 'New' })).getByRole('menuitem', { name: 'New file' }))
    const dialog = await screen.findByRole('dialog', { name: 'New file' })
    const input = within(dialog).getByRole<HTMLInputElement>('textbox', { name: 'Name' })
    expect(input.value).toBe('Untitled.txt')
    await waitFor(() => expect([input.selectionStart, input.selectionEnd]).toEqual([0, 8]))
  })

  it('suggests a free name and refuses a taken one', async () => {
    mockHub([entry('Untitled.txt', {}, '/data')])
    mount()
    await screen.findAllByTestId('file-row')
    fireEvent.click(screen.getByTestId('new-button-toolbar'))
    fireEvent.click(screen.getByTestId('new-file'))
    const dialog = await screen.findByRole('dialog', { name: 'New file' })
    const input = within(dialog).getByRole<HTMLInputElement>('textbox', { name: 'Name' })
    expect(input.value).toBe('Untitled 2.txt')
    fireEvent.change(input, { target: { value: 'Untitled.txt' } })
    fireEvent.click(within(dialog).getByRole('button', { name: 'Create' }))
    expect((await within(dialog).findByRole('alert')).textContent).toBe('"Untitled.txt" already exists here.')
    fireEvent.change(input, { target: { value: 'a/b.txt' } })
    fireEvent.click(within(dialog).getByRole('button', { name: 'Create' }))
    expect((await within(dialog).findByRole('alert')).textContent).toContain("can't contain")
  })
})

describe('New file while it is being made', () => {
  it('keeps the dialog (Cancel off, Escape ignored) until the hub answers', async () => {
    let finish: (r: Response) => void = () => undefined
    vi.stubGlobal(
      'fetch',
      vi.fn((url: string) => {
        if (url.startsWith('/api/v1/nodes?') || url === '/api/v1/nodes') return Promise.resolve(json(200, { nodes: [node()] }))
        if (url.includes('/list?')) return Promise.resolve(json(200, { node: 'node-a', path: '/data', entries: plain, cached: false }))
        if (url.includes('upload')) return new Promise<Response>((resolve) => (finish = resolve))
        return Promise.resolve(json(404, { error: { code: 'not_found', message: 'nope' } }))
      }),
    )
    mount()
    await screen.findAllByTestId('file-row')
    fireEvent.click(screen.getByTestId('new-button-toolbar'))
    fireEvent.click(screen.getByTestId('new-file'))
    const dialog = await screen.findByRole('dialog', { name: 'New file' })
    fireEvent.click(within(dialog).getByRole('button', { name: 'Create' }))
    await waitFor(() => expect(within(dialog).getByRole<HTMLButtonElement>('button', { name: 'Cancel' }).disabled).toBe(true))
    fireEvent.keyDown(within(dialog).getByRole('textbox', { name: 'Name' }), { key: 'Escape' })
    expect(screen.getByRole('dialog', { name: 'New file' })).toBeTruthy()
    finish(json(500, { error: { code: 'internal', message: 'boom' } }))
    await waitFor(() => expect(within(dialog).getByRole<HTMLButtonElement>('button', { name: 'Cancel' }).disabled).toBe(false))
  })
})

describe('Go to folder', () => {
  it('opens with Ctrl+Shift+G, starts with the current path selected and navigates on Enter', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    press('G', { ctrlKey: true, shiftKey: true })
    const dialog = await screen.findByRole('dialog', { name: 'Go to folder' })
    const input = within(dialog).getByRole<HTMLInputElement>('combobox')
    expect(input.value).toBe('/data')
    await waitFor(() => expect(input.selectionEnd).toBe(5))
    fireEvent.change(input, { target: { value: '/data/docs/' } })
    fireEvent.keyDown(input, { key: 'Enter' })
    expect(window.location.pathname).toBe('/n/node-a/data/docs')
  })

  it('suggests the subfolders of the folder being typed; Tab accepts one', async () => {
    mockHub()
    mount()
    await screen.findAllByTestId('file-row')
    fireEvent.click(screen.getByTestId('view-options'))
    fireEvent.click(screen.getByTestId('view-option-goto'))
    const dialog = await screen.findByRole('dialog', { name: 'Go to folder' })
    const input = within(dialog).getByRole<HTMLInputElement>('combobox')
    fireEvent.change(input, { target: { value: '/data/d' } })
    const options = await within(dialog).findAllByRole('option')
    expect(options.map((o) => o.textContent)).toEqual(['docs'])
    fireEvent.keyDown(input, { key: 'ArrowDown' })
    expect(options[0]!.getAttribute('aria-selected')).toBe('true')
    fireEvent.keyDown(input, { key: 'Tab' })
    expect(input.value).toBe('/data/docs/')
    // Hidden folders stay out until they are shown or asked for with a dot.
    fireEvent.change(input, { target: { value: '/data/' } })
    expect((await within(dialog).findAllByRole('option')).map((o) => o.textContent)).toEqual(['docs'])
    fireEvent.change(input, { target: { value: '/data/.' } })
    expect((await within(dialog).findAllByRole('option')).map((o) => o.textContent)).toEqual(['.config'])
  })
})
