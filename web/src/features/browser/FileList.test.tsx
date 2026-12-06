import { cleanup, render, screen } from '@testing-library/react'
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest'
import { FileList } from './FileList'
import { FileGrid } from './FileGrid'
import { entry } from './testData'
import type { EntryViewProps } from './viewTypes'

vi.mock('../fileops/useFileOps', async () => ({ useFileOps: (await import('./testDoubles')).useFakeFileOps }))
vi.mock('../fileops/dnd', async (orig) => ({
  ...(await orig<object>()),
  useDropTarget: (await import('./testDoubles')).useIdleDropTarget,
}))
vi.mock('../upload/UploadButton', async () => ({ UploadButton: (await import('./testDoubles')).FakeUploadButton }))

// jsdom has no layout: give every element a 600 x 800 box so the virtualizer has a viewport.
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
afterEach(cleanup)

const many = (n: number) =>
  Array.from({ length: n }, (_, i) =>
    entry(`file-${String(i + 1).padStart(6, '0')}.txt`, { size: i, mtime_ms: 1_700_000_000_000 }, '/big'),
  )

const common = (entries: ReturnType<typeof many>): EntryViewProps => ({
  node: 'node-a',
  entries,
  selected: new Set<string>(),
  focusPath: null,
  disabled: false,
  onEntryClick: vi.fn(),
  onEntryOpen: vi.fn(),
  onEntryDragStart: vi.fn(),
})

describe('virtualization', () => {
  it('renders a window of a 100,000-entry list, not every row', () => {
    const entries = many(100_000)
    render(
      <FileList
        {...common(entries)}
        focusIndex={-1}
        sort={{ key: 'name', dir: 'asc' }}
        onSort={vi.fn()}
        rowHeight={36}
      />,
    )
    const rows = screen.getAllByTestId('file-row')
    expect(rows.length).toBeGreaterThan(10)
    expect(rows.length).toBeLessThan(100)
    expect(rows[0]?.getAttribute('data-path')).toBe('/big/file-000001.txt')
    expect(rows[0]?.getAttribute('data-kind')).toBe('file')
    expect(screen.getByTestId('file-list')).toBeTruthy()
    // The scroll area is as tall as 100,000 rows would be.
    const space = screen.getByTestId('file-list').firstElementChild as HTMLElement
    expect(space.style.height).toBe(`${100_000 * 36}px`)
  })

  it('marks selected rows with aria-selected and makes names real download links', () => {
    const entries = many(3)
    render(
      <FileList
        {...common(entries)}
        selected={new Set(['/big/file-000002.txt'])}
        focusIndex={1}
        sort={{ key: 'name', dir: 'asc' }}
        onSort={vi.fn()}
        rowHeight={36}
      />,
    )
    const rows = screen.getAllByTestId('file-row')
    expect(rows.map((r) => r.getAttribute('aria-selected'))).toEqual(['false', 'true', 'false'])
    const link = rows[1]?.querySelector('a')
    expect(link?.getAttribute('href')).toBe('/api/v1/nodes/node-a/raw/big/file-000002.txt?download=1')
    expect(link?.hasAttribute('download')).toBe(true)
  })

  it('disables download links when the node is offline', () => {
    render(
      <FileList
        {...common(many(1))}
        disabled
        focusIndex={-1}
        sort={{ key: 'name', dir: 'asc' }}
        onSort={vi.fn()}
        rowHeight={36}
      />,
    )
    const link = screen.getByTestId('file-row').querySelector('a')
    expect(link?.hasAttribute('href')).toBe(false)
    expect(link?.getAttribute('aria-disabled')).toBe('true')
    expect(link?.getAttribute('title')).toMatch(/offline/)
  })

  it('virtualizes the grid by rows', () => {
    render(<FileGrid {...common(many(100_000))} onColumns={vi.fn()} />)
    const tiles = screen.getAllByTestId('file-tile')
    expect(tiles.length).toBeGreaterThan(5)
    expect(tiles.length).toBeLessThan(400)
    expect(screen.getByTestId('file-grid')).toBeTruthy()
  })
})
