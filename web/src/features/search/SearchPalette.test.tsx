import { cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { NodesProvider } from '../nodes/nodes'
import { SearchButton, SearchProvider } from './SearchProvider'
import { hit, mockHub, node, response } from './testing'

function renderApp() {
  return render(
    <NodesProvider>
      <SearchProvider>
        <input aria-label="Elsewhere" />
        <SearchButton className="search-btn" />
      </SearchProvider>
    </NodesProvider>,
  )
}

type Hub = ReturnType<typeof mockHub>
const lastSearch = (hub: Hub) => hub.searches[hub.searches.length - 1]!

/** Types into the open palette and answers the search it triggers. */
async function searchFor(user: ReturnType<typeof userEvent.setup>, hub: Hub, text: string, answer: ReturnType<typeof response>) {
  const before = hub.searches.length
  await user.type(await screen.findByRole('combobox'), text)
  await waitFor(() => expect(hub.searches.length).toBeGreaterThan(before))
  lastSearch(hub).resolve(answer)
  await screen.findAllByRole('option')
}

beforeEach(() => {
  window.history.replaceState(null, '', '/')
})
afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
})

describe('opening and closing', () => {
  it('opens with Ctrl+K or Cmd+K from inside a text field and Escape returns focus', async () => {
    mockHub()
    const user = userEvent.setup()
    renderApp()
    const field = screen.getByLabelText('Elsewhere')
    await user.click(field)

    await user.keyboard('{Control>}k{/Control}')
    const input = await screen.findByRole('combobox')
    expect(screen.getByRole('dialog', { name: 'Search' })).toBeTruthy()
    expect(document.activeElement).toBe(input)

    await user.keyboard('{Escape}')
    expect(screen.queryByRole('dialog')).toBeNull()
    expect(document.activeElement).toBe(field)

    await user.keyboard('{Meta>}k{/Meta}')
    expect(await screen.findByRole('dialog', { name: 'Search' })).toBeTruthy()
  })

  it("cancels the browser's own Ctrl+K", async () => {
    mockHub()
    renderApp()
    const event = new KeyboardEvent('keydown', { key: 'k', ctrlKey: true, bubbles: true, cancelable: true })
    document.body.dispatchEvent(event)
    expect(event.defaultPrevented).toBe(true)
    await screen.findByRole('dialog')
    const plain = new KeyboardEvent('keydown', { key: 'k', bubbles: true, cancelable: true })
    document.body.dispatchEvent(plain)
    expect(plain.defaultPrevented).toBe(false)
  })

  it('opens from the visible Search button and closes on a backdrop click', async () => {
    mockHub()
    const user = userEvent.setup()
    renderApp()
    const button = screen.getByRole('button', { name: /Search/ })
    expect(button.textContent).toMatch(/Ctrl K|⌘K/)
    await user.click(button)
    const dialog = await screen.findByRole('dialog', { name: 'Search' })
    await user.click(dialog.parentElement!)
    // userEvent's click sends mousedown on the backdrop itself.
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
  })

  it('has a close button for screens without an Escape key, outside the tab order', async () => {
    mockHub()
    const user = userEvent.setup()
    renderApp()
    await user.click(screen.getByRole('button', { name: /Search/ }))
    await screen.findByRole('dialog', { name: 'Search' })
    const close = screen.getByRole('button', { name: 'Close search' })
    expect(close.getAttribute('tabindex')).toBe('-1')
    await user.click(close)
    expect(screen.queryByRole('dialog')).toBeNull()
  })
})

describe('results', () => {
  it('shows ranked hits with highlight, path, node, size and an offline badge', async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    renderApp()
    await user.keyboard('{Control>}k{/Control}')
    await searchFor(
      user,
      hub,
      'q1 report',
      response('q1 report', [
        hit('node-a', 'q1 report.txt', { matched: 'prefix' }, '/docs/2024'),
        hit('node-c', 'Q1 Report old.txt', { online: false }, '/archive'),
      ]),
    )
    expect(lastSearch(hub).url.searchParams.get('q')).toBe('q1 report')

    const rows = screen.getAllByTestId('search-result')
    expect(rows).toHaveLength(2)
    expect(rows[0]?.getAttribute('data-node')).toBe('node-a')
    expect([...rows[0]!.querySelectorAll('mark')].map((m) => m.textContent)).toEqual(['q1', 'report'])
    expect(rows[0]?.textContent).toContain('/docs/2024')
    expect(rows[0]?.textContent).toContain('2 KB')
    expect(within(rows[0]!).queryByTestId('offline-badge')).toBeNull()
    expect(within(rows[1]!).getByTestId('offline-badge').textContent).toMatch(/offline/)
    expect(screen.getByTestId('search-status').textContent).toBe('2 results')
  })

  it('shows the hub note, an empty state and errors', async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    renderApp()
    await user.keyboard('{Control>}k{/Control}')
    expect(screen.getByTestId('search-hint')).toBeTruthy()

    const input = await screen.findByRole('combobox')
    await user.type(input, 'ab')
    await waitFor(() => expect(hub.searches).toHaveLength(1))
    hub.searches[0]!.resolve(response('ab', [], { note: 'Short words only match the start of a name.' }))
    expect((await screen.findByTestId('search-note')).textContent).toContain('start of a name')
    expect((await screen.findByTestId('search-empty')).textContent).toContain('No results for “ab”')

    await user.type(input, 'c')
    await waitFor(() => expect(hub.searches).toHaveLength(2))
    hub.searches[1]!.reject(500, 'The index is rebuilding.')
    expect((await screen.findByRole('alert')).textContent).toContain('The index is rebuilding.')
  })

  it('dims the old results while the next search loads', async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    renderApp()
    await user.keyboard('{Control>}k{/Control}')
    await searchFor(user, hub, 'rep', response('rep', [hit('node-a', 'report.txt')]))
    const list = screen.getByTestId('search-results')
    expect(list.classList.contains('is-loading')).toBe(false)

    await user.type(screen.getByRole('combobox'), 'o')
    expect(list.classList.contains('is-loading')).toBe(true)
    expect(screen.getAllByTestId('search-result')).toHaveLength(1)
    await waitFor(() => expect(hub.searches).toHaveLength(2))
    hub.searches[1]!.resolve(response('repo', [hit('node-a', 'report.txt'), hit('node-b', 'repo.md')]))
    await waitFor(() => expect(screen.getAllByTestId('search-result')).toHaveLength(2))
    expect(list.classList.contains('is-loading')).toBe(false)
  })
})

describe('keyboard', () => {
  const answer = () =>
    response('item', [
      hit('node-a', 'item-1.txt', {}, '/docs'),
      hit('node-b', 'item-2.txt', {}, '/other/deep'),
      hit('node-a', 'items', { entry: { ...hit('node-a', 'items', {}, '/docs').entry, kind: 'dir', category: 'folder', size: 0 } }, '/docs'),
    ])

  it('moves with the arrow keys (wrapping) and tracks aria-activedescendant', async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    renderApp()
    await user.keyboard('{Control>}k{/Control}')
    await searchFor(user, hub, 'item', answer())
    const input = screen.getByRole('combobox')
    const options = screen.getAllByRole('option')
    expect(options[0]?.getAttribute('aria-selected')).toBe('true')
    expect(input.getAttribute('aria-activedescendant')).toBe(options[0]?.id)

    await user.keyboard('{ArrowDown}')
    expect(options[1]?.getAttribute('aria-selected')).toBe('true')
    expect(input.getAttribute('aria-activedescendant')).toBe(options[1]?.id)
    await user.keyboard('{ArrowUp}{ArrowUp}')
    expect(options[2]?.getAttribute('aria-selected')).toBe('true')
    await user.keyboard('{ArrowDown}')
    expect(options[0]?.getAttribute('aria-selected')).toBe('true')
  })

  it("Enter opens a file's folder and closes the palette", async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    renderApp()
    await user.keyboard('{Control>}k{/Control}')
    await searchFor(user, hub, 'item', answer())
    await user.keyboard('{ArrowDown}{Enter}')
    expect(window.location.pathname).toBe('/n/node-b/other/deep')
    expect(screen.queryByRole('dialog')).toBeNull()
  })

  it('Enter on a folder result opens the folder itself', async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    renderApp()
    await user.keyboard('{Control>}k{/Control}')
    await searchFor(user, hub, 'item', answer())
    await user.keyboard('{ArrowUp}{Enter}')
    expect(window.location.pathname).toBe('/n/node-a/docs/items')
  })

  it('clicking a row opens its folder', async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    renderApp()
    await user.keyboard('{Control>}k{/Control}')
    await searchFor(user, hub, 'item', answer())
    await user.click(screen.getAllByTestId('search-result')[1]!)
    expect(window.location.pathname).toBe('/n/node-b/other/deep')
  })

  it('Cmd/Ctrl+Enter and Shift+Enter download an online file', async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    const clicks: { href: string; download: string }[] = []
    vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(function (this: HTMLAnchorElement) {
      clicks.push({ href: this.getAttribute('href') ?? '', download: this.download })
    })
    renderApp()
    await user.keyboard('{Control>}k{/Control}')
    await searchFor(user, hub, 'item', answer())
    await user.keyboard('{Control>}{Enter}{/Control}')
    expect(clicks).toEqual([{ href: '/api/v1/nodes/node-a/raw/docs/item-1.txt?download=1', download: 'item-1.txt' }])
    expect(window.location.pathname).toBe('/') // downloading doesn't navigate
    expect(screen.queryByRole('dialog')).toBeNull()

    await user.keyboard('{Control>}k{/Control}')
    await searchFor(user, hub, 'item', answer())
    await user.keyboard('{Shift>}{Enter}{/Shift}')
    expect(clicks).toHaveLength(2)
  })

  it('the download button works, and is disabled with a reason for an offline node', async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    const clicks: string[] = []
    vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(function (this: HTMLAnchorElement) {
      clicks.push(this.getAttribute('href') ?? '')
    })
    renderApp()
    await user.keyboard('{Control>}k{/Control}')
    await searchFor(
      user,
      hub,
      'ledger',
      response('ledger', [hit('node-c', 'ledger-2023.csv', { online: false }, '/archive/2023'), hit('node-a', 'ledger.txt')]),
    )
    const [offlineRow, onlineRow] = screen.getAllByTestId('search-result')
    const off = within(offlineRow!).getByTestId('search-download')
    expect(off.getAttribute('aria-disabled')).toBe('true')
    expect(off.getAttribute('title')).toMatch(/node-c is offline/)

    await user.click(off)
    await user.keyboard('{Control>}{Enter}{/Control}') // the active row is the offline one
    expect(clicks).toEqual([])
    expect(screen.getByRole('dialog')).toBeTruthy()

    await user.click(within(onlineRow!).getByTestId('search-download'))
    expect(clicks).toEqual(['/api/v1/nodes/node-a/raw/docs/ledger.txt?download=1'])
  })
})

describe('filters', () => {
  it('sends node, kind, size and modified filters, and an empty query with a filter is valid', async () => {
    const hub = mockHub([node('node-a'), node('node-b'), node('node-c', false)])
    const user = userEvent.setup()
    renderApp()
    await user.keyboard('{Control>}k{/Control}')
    await screen.findByRole('combobox')
    await waitFor(() => expect(screen.getByTestId('filter-nodes')).toBeTruthy())

    expect(hub.searches).toHaveLength(0)
    await user.click(screen.getByTestId('filter-kind'))
    await user.click(screen.getByRole('checkbox', { name: 'Image' }))
    await user.click(screen.getByRole('checkbox', { name: 'Folder' }))
    await waitFor(() => expect(hub.searches.length).toBeGreaterThan(0))
    let params = lastSearch(hub).url.searchParams
    expect(params.has('q')).toBe(false)
    expect(params.getAll('kind').sort()).toEqual(['folder', 'image'])
    lastSearch(hub).resolve(response('', [hit('node-a', 'a.png')]))

    await user.click(screen.getByTestId('filter-nodes'))
    await user.click(await screen.findByRole('checkbox', { name: /node-b/ }))
    await user.click(screen.getByRole('checkbox', { name: /node-c/ }))
    await user.click(screen.getByTestId('filter-size'))
    await user.click(screen.getByRole('radio', { name: 'Over 100 MB' }))
    await user.click(screen.getByTestId('filter-modified'))
    await user.click(screen.getByRole('radio', { name: 'Past 7 days' }))
    await waitFor(() => {
      const p = lastSearch(hub).url.searchParams
      expect(p.getAll('node')).toEqual(['node-b', 'node-c'])
      expect(p.get('min_size')).toBe(String(100 * 1024 ** 2))
      expect(p.has('modified_after')).toBe(true)
    })
    params = lastSearch(hub).url.searchParams
    expect(Number(params.get('modified_after'))).toBeGreaterThan(Date.now() - 8 * 24 * 3600_000)
    expect(screen.getByTestId('filter-nodes').textContent).toContain('2 nodes')

    await user.click(screen.getByTestId('filter-clear'))
    expect(screen.queryByTestId('filter-clear')).toBeNull()
    expect(screen.getByTestId('search-hint')).toBeTruthy()
  })

  it('Escape closes an open filter menu first, then the palette', async () => {
    mockHub()
    const user = userEvent.setup()
    renderApp()
    await user.keyboard('{Control>}k{/Control}')
    await screen.findByRole('combobox')
    await user.click(screen.getByTestId('filter-kind'))
    expect(screen.getByRole('group', { name: 'kind filter' })).toBeTruthy()
    await user.keyboard('{Escape}')
    expect(screen.queryByRole('group', { name: 'kind filter' })).toBeNull()
    expect(screen.getByRole('dialog')).toBeTruthy()
    await user.keyboard('{Escape}')
    expect(screen.queryByRole('dialog')).toBeNull()
  })

  it('custom size range sends min and max in bytes', async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    renderApp()
    await user.keyboard('{Control>}k{/Control}')
    await screen.findByRole('combobox')
    await user.click(screen.getByTestId('filter-size'))
    await user.click(screen.getByRole('radio', { name: 'Custom range' }))
    await user.type(screen.getByTestId('size-min'), '2')
    await user.type(screen.getByTestId('size-max'), '5')
    await waitFor(() => {
      const p = lastSearch(hub).url.searchParams
      expect(p.get('min_size')).toBe(String(2 * 1024 ** 2))
      expect(p.get('max_size')).toBe(String(5 * 1024 ** 2))
    })
  })
})
