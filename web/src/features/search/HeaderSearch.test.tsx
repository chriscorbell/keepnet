import { cleanup, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { DEFAULT_PREFS, resetPrefsForTest } from '../../app/prefs'
import { NodesProvider } from '../nodes/nodes'
import { DROPDOWN_ROWS, HeaderSearch } from './HeaderSearch'
import { SearchButton, SearchProvider } from './SearchProvider'
import { hit, mockHub, response } from './testing'

function renderApp() {
  return render(
    <NodesProvider>
      <SearchProvider>
        <button type="button">Elsewhere</button>
        <HeaderSearch />
        <SearchButton className="search-btn" />
      </SearchProvider>
    </NodesProvider>,
  )
}

type Hub = ReturnType<typeof mockHub>
const field = () => screen.getByRole('combobox', { name: 'Search files' })
const lastSearch = (hub: Hub) => hub.searches[hub.searches.length - 1]!

const answer = () =>
  response('item', [
    hit('node-a', 'item-1.txt', {}, '/docs'),
    hit('node-b', 'item-2.txt', {}, '/other/deep'),
    hit('node-a', 'items', { entry: { ...hit('node-a', 'items', {}, '/docs').entry, kind: 'dir', category: 'folder', size: 0 } }, '/docs'),
  ])

/** Types into the header field and answers the search it triggers. */
async function searchFor(user: ReturnType<typeof userEvent.setup>, hub: Hub, text: string, res = answer()) {
  const before = hub.searches.length
  await user.click(field())
  await user.type(field(), text)
  await waitFor(() => expect(hub.searches.length).toBeGreaterThan(before))
  lastSearch(hub).resolve(res)
  await screen.findAllByRole('option')
}

beforeEach(() => {
  window.history.replaceState(null, '', '/')
  resetPrefsForTest()
  // jsdom has no layout: say the field has a box, as it does on a desktop.
  vi.spyOn(HTMLElement.prototype, 'getClientRects').mockReturnValue([{}] as unknown as DOMRectList)
})
afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
})

describe('the field', () => {
  it('shows a placeholder and the shortcut hint, and hides the hint on focus', async () => {
    mockHub()
    const user = userEvent.setup()
    renderApp()
    expect(field().getAttribute('placeholder')).toBe('Search files')
    const hint = document.querySelector('.header-search-kbd')
    expect(hint?.textContent).toMatch(/Ctrl K|⌘K/)
    await user.click(field())
    expect(document.querySelector('.header-search-kbd')).toBeNull()
  })

  it('has a clear button while it has text, and clearing keeps focus in the field', async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    renderApp()
    expect(screen.queryByTestId('header-search-clear')).toBeNull()
    await searchFor(user, hub, 'item')
    await user.click(screen.getByTestId('header-search-clear'))
    expect((field() as HTMLInputElement).value).toBe('')
    expect(document.activeElement).toBe(field())
    expect(screen.queryByTestId('header-search-pop')).toBeNull()
  })
})

describe('live results', () => {
  it('shows ranked results under the field as you type, with combobox ARIA', async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    renderApp()
    expect(field().getAttribute('aria-expanded')).toBe('false')
    await searchFor(user, hub, 'item')
    expect(lastSearch(hub).url.searchParams.get('q')).toBe('item')
    expect(screen.getAllByRole('option')).toHaveLength(3)
    expect(screen.getByRole('listbox', { name: 'Results' }).id).toBe(field().getAttribute('aria-controls'))
    expect(field().getAttribute('aria-expanded')).toBe('true')
    expect(screen.getByTestId('header-search-status').textContent).toBe('3 results')
  })

  it('shows at most eight rows and points to the full results', async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    renderApp()
    const many = Array.from({ length: 12 }, (_, i) => hit('node-a', `item-${i}.txt`))
    await searchFor(user, hub, 'item', response('item', many))
    expect(screen.getAllByRole('option')).toHaveLength(DROPDOWN_ROWS)
    expect(screen.getByTestId('header-search-all').textContent).toContain('See all results')
  })

  it('says "No results" and shows errors', async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    renderApp()
    await user.click(field())
    await user.type(field(), 'zzz')
    await waitFor(() => expect(hub.searches).toHaveLength(1))
    hub.searches[0]!.resolve(response('zzz', []))
    expect((await screen.findByTestId('header-search-empty')).textContent).toContain('No results')

    await user.type(field(), 'q')
    await waitFor(() => expect(hub.searches).toHaveLength(2))
    hub.searches[1]!.reject(500, 'The index is rebuilding.')
    expect((await screen.findByRole('alert')).textContent).toContain('The index is rebuilding.')
  })

  it('keeps the old rows (dimmed) while the next search runs, with no "Searching" flash', async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    renderApp()
    await searchFor(user, hub, 'item')
    await user.type(field(), 's')
    const list = screen.getByRole('listbox', { name: 'Results' })
    expect(list.classList.contains('is-loading')).toBe(true)
    expect(screen.getAllByRole('option')).toHaveLength(3)
    expect(screen.queryByTestId('header-search-loading')).toBeNull()
  })

  it('leaves hidden entries out of the search, unless hidden files are on or the query names a dotfile', async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    renderApp()
    await searchFor(user, hub, 'item')
    expect(lastSearch(hub).url.searchParams.get('exclude_hidden')).toBe('true')

    await user.clear(field())
    await searchFor(user, hub, '.env', response('.env', [hit('node-a', '.env')]))
    expect(lastSearch(hub).url.searchParams.has('exclude_hidden')).toBe(false)

    await user.clear(field())
    resetPrefsForTest({ ...DEFAULT_PREFS, show_hidden: true })
    await searchFor(user, hub, 'item')
    expect(lastSearch(hub).url.searchParams.has('exclude_hidden')).toBe(false)
  })
})

describe('keyboard', () => {
  it('starts with nothing highlighted, moves with the arrows (wrapping) and tracks aria-activedescendant', async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    renderApp()
    await searchFor(user, hub, 'item')
    const options = screen.getAllByRole('option')
    expect(options.every((o) => o.getAttribute('aria-selected') === 'false')).toBe(true)
    expect(field().getAttribute('aria-activedescendant')).toBeNull()

    await user.keyboard('{ArrowDown}')
    expect(options[0]?.getAttribute('aria-selected')).toBe('true')
    expect(field().getAttribute('aria-activedescendant')).toBe(options[0]?.id)
    await user.keyboard('{ArrowDown}')
    expect(field().getAttribute('aria-activedescendant')).toBe(options[1]?.id)
    await user.keyboard('{ArrowUp}{ArrowUp}')
    expect(field().getAttribute('aria-activedescendant')).toBe(options[2]?.id)
    await user.keyboard('{ArrowDown}')
    expect(field().getAttribute('aria-activedescendant')).toBe(options[0]?.id)
  })

  it("Enter on a highlighted file opens the folder that holds it and clears the field", async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    renderApp()
    await searchFor(user, hub, 'item')
    await user.keyboard('{ArrowDown}{ArrowDown}{Enter}')
    expect(window.location.pathname).toBe('/n/node-b/other/deep')
    expect((field() as HTMLInputElement).value).toBe('')
    expect(document.activeElement).not.toBe(field())
    expect(screen.queryByRole('dialog')).toBeNull()
  })

  it('Enter on a highlighted folder opens the folder itself', async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    renderApp()
    await searchFor(user, hub, 'item')
    await user.keyboard('{ArrowUp}{Enter}')
    expect(window.location.pathname).toBe('/n/node-a/docs/items')
  })

  it('Cmd/Ctrl+Enter downloads the highlighted online file', async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    const clicks: { href: string; download: string }[] = []
    vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(function (this: HTMLAnchorElement) {
      clicks.push({ href: this.getAttribute('href') ?? '', download: this.download })
    })
    renderApp()
    await searchFor(user, hub, 'item')
    await user.keyboard('{ArrowDown}{Control>}{Enter}{/Control}')
    expect(clicks).toEqual([{ href: '/api/v1/nodes/node-a/raw/docs/item-1.txt?download=1', download: 'item-1.txt' }])
    expect(window.location.pathname).toBe('/')
  })

  it('Enter with nothing highlighted opens the full palette with the text', async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    renderApp()
    await searchFor(user, hub, 'item')
    await user.keyboard('{Enter}')
    const dialog = await screen.findByRole('dialog', { name: 'Search' })
    const input = screen.getByRole('combobox', { name: 'Search files and folders' }) as HTMLInputElement
    expect(dialog).toBeTruthy()
    expect(input.value).toBe('item')
    expect(document.activeElement).toBe(input)
    expect((field() as HTMLInputElement).value).toBe('')
    await waitFor(() => expect(lastSearch(hub).url.searchParams.get('q')).toBe('item'))
  })

  it('Enter while the search is still running opens the palette rather than a stale row', async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    renderApp()
    await searchFor(user, hub, 'item')
    await user.keyboard('{ArrowDown}')
    await user.type(field(), 's{Enter}')
    expect(await screen.findByRole('dialog', { name: 'Search' })).toBeTruthy()
    expect((screen.getByRole('combobox', { name: 'Search files and folders' }) as HTMLInputElement).value).toBe('items')
    expect(window.location.pathname).toBe('/')
  })

  it('closing the palette puts focus back in the header field', async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    renderApp()
    await searchFor(user, hub, 'item')
    await user.keyboard('{Enter}')
    await screen.findByRole('dialog', { name: 'Search' })
    await user.keyboard('{Escape}')
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(document.activeElement).toBe(field())
    expect(screen.queryByTestId('header-search-pop')).toBeNull()
  })

  it('ignores keys an IME is still composing (keyCode 229)', async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    renderApp()
    await searchFor(user, hub, 'item')
    field().dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', keyCode: 229, bubbles: true }))
    expect(screen.queryByRole('dialog')).toBeNull()
    expect(screen.getByTestId('header-search-pop')).toBeTruthy()
  })

  it('the "see all results" row opens the palette too', async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    renderApp()
    await searchFor(user, hub, 'item')
    await user.click(screen.getByTestId('header-search-all'))
    expect((await screen.findByRole('combobox', { name: 'Search files and folders' }) as HTMLInputElement).value).toBe('item')
  })

  it('Escape closes the dropdown first, then leaves the field', async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    renderApp()
    await searchFor(user, hub, 'item')
    await user.keyboard('{Escape}')
    expect(screen.queryByTestId('header-search-pop')).toBeNull()
    expect(field().getAttribute('aria-expanded')).toBe('false')
    expect(document.activeElement).toBe(field())
    expect((field() as HTMLInputElement).value).toBe('item')

    await user.keyboard('{Escape}')
    expect(document.activeElement).not.toBe(field())
  })

  it('typing again after Escape brings the dropdown back', async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    renderApp()
    await searchFor(user, hub, 'item')
    await user.keyboard('{Escape}')
    await user.keyboard('s')
    expect(screen.getByTestId('header-search-pop')).toBeTruthy()
  })

  it('a click outside closes the dropdown, and focusing the field again reopens it', async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    renderApp()
    await searchFor(user, hub, 'item')
    await user.click(screen.getByRole('button', { name: 'Elsewhere' }))
    expect(screen.queryByTestId('header-search-pop')).toBeNull()
    await user.click(field())
    expect(screen.getByTestId('header-search-pop')).toBeTruthy()
  })

  it('clicking a row opens its folder', async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    renderApp()
    await searchFor(user, hub, 'item')
    await user.click(screen.getAllByTestId('search-result')[1]!)
    expect(window.location.pathname).toBe('/n/node-b/other/deep')
  })
})

describe('Cmd/Ctrl+K', () => {
  it('focuses and selects the header field on a desktop, without opening the palette', async () => {
    mockHub()
    const user = userEvent.setup()
    renderApp()
    await user.click(screen.getByRole('button', { name: 'Elsewhere' }))
    await user.keyboard('{Control>}k{/Control}')
    expect(document.activeElement).toBe(field())
    expect(screen.queryByRole('dialog')).toBeNull()

    await user.type(field(), 'abc')
    await user.keyboard('{Meta>}k{/Meta}')
    const input = field() as HTMLInputElement
    expect(input.selectionStart).toBe(0)
    expect(input.selectionEnd).toBe(3)
  })

  it('brings back a dropdown that Escape dismissed', async () => {
    const hub = mockHub()
    const user = userEvent.setup()
    renderApp()
    await searchFor(user, hub, 'item')
    await user.keyboard('{Escape}')
    expect(screen.queryByTestId('header-search-pop')).toBeNull()
    await user.keyboard('{Control>}k{/Control}')
    expect(screen.getByTestId('header-search-pop')).toBeTruthy()
  })

  it('does nothing while another dialog is open', async () => {
    mockHub()
    const user = userEvent.setup()
    renderApp()
    const modal = document.createElement('div')
    modal.setAttribute('role', 'dialog')
    modal.setAttribute('aria-modal', 'true')
    const inside = document.createElement('button')
    modal.append(inside)
    document.body.append(modal)
    inside.focus()
    await user.keyboard('{Control>}k{/Control}')
    expect(document.activeElement).toBe(inside)
    expect(screen.queryByRole('dialog', { name: 'Search' })).toBeNull()
    modal.remove()
  })

  it('opens the palette on a phone, even when the header field exists', async () => {
    mockHub()
    vi.stubGlobal('matchMedia', (query: string) => ({ matches: query.includes('max-width: 767px'), addEventListener() {}, removeEventListener() {} }))
    const user = userEvent.setup()
    renderApp()
    await user.keyboard('{Control>}k{/Control}')
    expect(await screen.findByRole('dialog', { name: 'Search' })).toBeTruthy()
  })

  it('opens the palette when the field is hidden (no boxes)', async () => {
    mockHub()
    vi.spyOn(HTMLElement.prototype, 'getClientRects').mockReturnValue([] as unknown as DOMRectList)
    const user = userEvent.setup()
    renderApp()
    await user.keyboard('{Control>}k{/Control}')
    expect(await screen.findByRole('dialog', { name: 'Search' })).toBeTruthy()
  })

  it('opens the palette when no header field is mounted', async () => {
    mockHub()
    const user = userEvent.setup()
    const view = renderApp()
    view.unmount()
    render(
      <NodesProvider>
        <SearchProvider>
          <SearchButton className="search-btn" />
        </SearchProvider>
      </NodesProvider>,
    )
    await user.keyboard('{Control>}k{/Control}')
    expect(await screen.findByRole('dialog', { name: 'Search' })).toBeTruthy()
  })

  it('the Search button still opens an empty palette', async () => {
    mockHub()
    const user = userEvent.setup()
    renderApp()
    await user.click(screen.getByRole('button', { name: /^Search/ }))
    expect((await screen.findByRole('combobox', { name: 'Search files and folders' }) as HTMLInputElement).value).toBe('')
  })
})
