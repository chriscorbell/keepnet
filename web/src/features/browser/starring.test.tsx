import { act, cleanup, fireEvent, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { DEFAULT_PREFS, resetPrefsForTest } from '../../app/prefs'
import type { Pin } from '../../proto/generated'
import { resetPins } from '../library/pins'
import { resetCapabilities } from '../preview/capabilities'
import { installLayoutBox, json, mockHub, mount, press } from '../preview/testHub'

vi.mock('../fileops/useFileOps', async () => ({ useFileOps: (await import('./testDoubles')).useFakeFileOps }))
vi.mock('../fileops/dnd', async (orig) => ({ ...(await orig<object>()), useDropTarget: (await import('./testDoubles')).useIdleDropTarget }))
vi.mock('../upload/UploadButton', async () => ({ UploadButton: (await import('./testDoubles')).FakeUploadButton }))
vi.mock('../preview/viewers/pdf/PdfViewer', () => ({ default: () => <div /> }))
vi.mock('../preview/viewers/text/TextViewer', () => ({ default: () => <div data-testid="text-viewer" data-quicklook-content /> }))
vi.mock('../preview/viewers/markdown/MarkdownViewer', () => ({ default: () => <div /> }))

installLayoutBox()

let stars: Pin[]
let nextId: number
let posts: { node: string; path: string; kind?: string }[]
let deletes: string[]

const pinOf = (node: string, path: string, kind: 'dir' | 'file', id = nextId++): Pin => ({
  id,
  node,
  path,
  name: path.split('/').pop()!,
  kind,
  category: kind === 'dir' ? 'folder' : 'other',
  created_at_ms: id,
})

beforeEach(() => {
  window.localStorage.clear()
  window.history.replaceState(null, '', '/n/node-a/data')
  resetCapabilities()
  resetPrefsForTest({ ...DEFAULT_PREFS })
  resetPins()
  stars = []
  nextId = 1
  posts = []
  deletes = []
  mockHub()
  // The star API on top of the shared hub double.
  const base = globalThis.fetch as unknown as (u: string, i?: RequestInit) => Promise<Response>
  vi.stubGlobal(
    'fetch',
    vi.fn(async (u: string, init?: RequestInit) => {
      const method = init?.method ?? 'GET'
      if (u === '/api/v1/pins' && method === 'GET') return json(200, { pins: stars })
      if (u === '/api/v1/pins' && method === 'POST') {
        const body = JSON.parse(String(init!.body)) as { node: string; path: string; kind?: 'dir' | 'file' }
        posts.push(body)
        const made = pinOf(body.node, body.path, body.kind ?? 'dir')
        stars.push(made)
        return json(200, made)
      }
      if (u.startsWith('/api/v1/pins/') && method === 'DELETE') {
        deletes.push(u)
        const id = Number(u.split('/').pop())
        stars = stars.filter((p) => p.id !== id)
        return new Response(null, { status: 204 })
      }
      return base(u, init)
    }),
  )
})
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

const row = (name: string) => screen.getAllByTestId('file-row').find((r) => r.getAttribute('data-path') === `/data/${name}`)!
const badges = (name: string) => within(row(name)).queryAllByTestId('star-badge')
const menuOf = async (name: string) => {
  fireEvent.click(screen.getByRole('button', { name: `Actions for ${name}` }))
  return screen.findByRole('menu', { name: `Actions for ${name}` })
}

describe('the star badge', () => {
  it('follows the name of starred files and folders in this folder only', async () => {
    stars = [pinOf('node-a', '/data/b.txt', 'file'), pinOf('node-a', '/data/docs', 'dir'), pinOf('node-b', '/data/a.png', 'file'), pinOf('node-a', '/elsewhere/c.pdf', 'file')]
    mount()
    await screen.findAllByTestId('file-row')
    await waitFor(() => expect(badges('b.txt')).toHaveLength(1))
    expect(badges('docs')).toHaveLength(1)
    // Same path on another machine, or another folder, isn't this file.
    expect(badges('a.png')).toHaveLength(0)
    expect(badges('c.pdf')).toHaveLength(0)
  })
})

describe('Star in the actions menu', () => {
  it('stars a file (kind file), then offers Remove from Starred', async () => {
    mount()
    await screen.findAllByTestId('file-row')
    let menu = await menuOf('b.txt')
    expect(within(menu).getByRole('menuitem', { name: 'Star' })).toBeTruthy()
    fireEvent.click(within(menu).getByRole('menuitem', { name: 'Star' }))
    await waitFor(() => expect(badges('b.txt')).toHaveLength(1))
    expect(posts).toEqual([{ node: 'node-a', path: '/data/b.txt', kind: 'file' }])
    expect(await screen.findByText('Added “b.txt” to Starred')).toBeTruthy()

    menu = await menuOf('b.txt')
    fireEvent.click(within(menu).getByRole('menuitem', { name: 'Remove from Starred' }))
    await waitFor(() => expect(badges('b.txt')).toHaveLength(0))
    await waitFor(() => expect(deletes).toEqual(['/api/v1/pins/1']))
  })

  it('stars a folder with kind dir', async () => {
    mount()
    await screen.findAllByTestId('file-row')
    fireEvent.click(within(await menuOf('docs')).getByRole('menuitem', { name: 'Star' }))
    await waitFor(() => expect(posts).toEqual([{ node: 'node-a', path: '/data/docs', kind: 'dir' }]))
  })

  it('the viewer’s menu stars the file it shows', async () => {
    mount()
    fireEvent.doubleClick((await screen.findAllByTestId('file-row'))[2]!)
    fireEvent.click(screen.getByTestId('quicklook-menu'))
    fireEvent.click(screen.getByRole('menuitem', { name: 'Star' }))
    await waitFor(() => expect(posts).toEqual([{ node: 'node-a', path: '/data/b.txt', kind: 'file' }]))
    fireEvent.click(screen.getByTestId('quicklook-menu'))
    expect(screen.getByRole('menuitem', { name: 'Remove from Starred' })).toBeTruthy()
  })
})

describe('the S key', () => {
  const click = (name: string, init: MouseEventInit = {}) => fireEvent.click(row(name), init)

  it('stars the selected file, and the next S removes it again', async () => {
    mount()
    await screen.findAllByTestId('file-row')
    click('b.txt')
    press('s')
    await waitFor(() => expect(badges('b.txt')).toHaveLength(1))
    expect(posts).toEqual([{ node: 'node-a', path: '/data/b.txt', kind: 'file' }])
    press('s')
    await waitFor(() => expect(badges('b.txt')).toHaveLength(0))
    expect(await screen.findByText('Removed “b.txt” from Starred')).toBeTruthy()
  })

  it('stars everything selected (files and folders), saying how many', async () => {
    mount()
    await screen.findAllByTestId('file-row')
    click('a.png')
    click('docs', { ctrlKey: true })
    click('c.pdf', { ctrlKey: true })
    press('s')
    await waitFor(() => expect(posts).toHaveLength(3))
    expect(posts.map((p) => `${p.kind}:${p.path}`).sort()).toEqual(['dir:/data/docs', 'file:/data/a.png', 'file:/data/c.pdf'])
    expect(await screen.findByText('Added 3 items to Starred')).toBeTruthy()
  })

  it('with some already starred, S stars the rest; with all starred it removes them all', async () => {
    stars = [pinOf('node-a', '/data/a.png', 'file')]
    mount()
    await screen.findAllByTestId('file-row')
    await waitFor(() => expect(badges('a.png')).toHaveLength(1))
    click('a.png')
    click('b.txt', { ctrlKey: true })
    press('s')
    await waitFor(() => expect(posts).toEqual([{ node: 'node-a', path: '/data/b.txt', kind: 'file' }]))
    await waitFor(() => expect(badges('b.txt')).toHaveLength(1))
    expect(await screen.findByText('Added “b.txt” to Starred')).toBeTruthy()
    press('s')
    await waitFor(() => expect(badges('a.png')).toHaveLength(0))
    expect(badges('b.txt')).toHaveLength(0)
    expect(await screen.findByText('Removed 2 items from Starred')).toBeTruthy()
  })

  it('is ignored while typing in a field', async () => {
    mount()
    await screen.findAllByTestId('file-row')
    click('b.txt')
    const field = document.createElement('input')
    document.body.append(field)
    act(() => void fireEvent.keyDown(field, { key: 's' }))
    field.remove()
    expect(posts).toEqual([])
  })
})

describe('the selection menu', () => {
  it('Add to Starred stars every selected item', async () => {
    mount()
    await screen.findAllByTestId('file-row')
    fireEvent.click(row('a.png'))
    fireEvent.click(row('b.txt'), { ctrlKey: true })
    fireEvent.contextMenu(row('b.txt'))
    const menu = await screen.findByRole('menu', { name: 'Actions for 2 items' })
    fireEvent.click(within(menu).getByRole('menuitem', { name: 'Add to Starred' }))
    await waitFor(() => expect(posts).toHaveLength(2))
  })
})
