import { cleanup, render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { entry, folder } from '../browser/testData'
import { ConflictDialog } from './ConflictDialog'
import type { ConflictInfo } from './conflictTypes'

afterEach(cleanup)

const base = (extra: Partial<ConflictInfo> = {}): ConflictInfo => ({
  operation: 'copy',
  node: 'node-a',
  destDir: '/srv/data/photos',
  name: 'a.txt',
  existing: entry('a.txt', { size: 2048, mtime_ms: 1_700_000_000_000 }, '/srv/data/photos'),
  incoming: { name: 'a.txt', kind: 'file', size: 1024, mtime_ms: 1_710_000_000_000 },
  remaining: 0,
  ...extra,
})

describe('ConflictDialog', () => {
  it('names the item and the folder and shows both sides', () => {
    render(<ConflictDialog info={base()} onChoose={vi.fn()} />)
    expect(screen.getByRole('dialog', { name: '“a.txt” already exists in photos' })).toBeTruthy()
    expect(screen.getByText('Already there')).toBeTruthy()
    expect(screen.getByText('Copying')).toBeTruthy()
    expect(screen.getByText(/2 KB/)).toBeTruthy()
    expect(screen.getByText(/1 KB/)).toBeTruthy()
  })

  it('offers Replace, Keep both, Skip and Cancel, and says Replace uses the trash', async () => {
    const onChoose = vi.fn()
    render(<ConflictDialog info={base()} onChoose={onChoose} />)
    expect(screen.getByText(/in the trash first/)).toBeTruthy()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: 'Replace' }))
    await user.click(screen.getByRole('button', { name: 'Keep both' }))
    await user.click(screen.getByRole('button', { name: 'Skip' }))
    await user.click(screen.getByRole('button', { name: 'Cancel' }))
    expect(onChoose.mock.calls.map((c) => c[0])).toEqual([
      { mode: 'replace', applyToAll: false },
      { mode: 'keep_both', applyToAll: false },
      { mode: 'skip', applyToAll: false },
      { mode: 'cancel' },
    ])
  })

  it('has no apply-to-all box when nothing else conflicts', () => {
    render(<ConflictDialog info={base({ remaining: 0 })} onChoose={vi.fn()} />)
    expect(screen.queryByRole('checkbox')).toBeNull()
  })

  it('offers apply to all for the remaining conflicts and passes it on', async () => {
    const onChoose = vi.fn()
    render(<ConflictDialog info={base({ remaining: 3 })} onChoose={onChoose} />)
    const user = userEvent.setup()
    await user.click(screen.getByRole('checkbox', { name: 'Do this for the 3 other conflicts' }))
    await user.click(screen.getByRole('button', { name: 'Skip' }))
    expect(onChoose).toHaveBeenCalledWith({ mode: 'skip', applyToAll: true })
  })

  it('uses the singular for one other conflict', () => {
    render(<ConflictDialog info={base({ remaining: 1 })} onChoose={vi.fn()} />)
    expect(screen.getByRole('checkbox', { name: 'Do this for the 1 other conflict' })).toBeTruthy()
  })

  it('treats Escape as Cancel', async () => {
    const onChoose = vi.fn()
    render(<ConflictDialog info={base()} onChoose={onChoose} />)
    await userEvent.setup().keyboard('{Escape}')
    expect(onChoose).toHaveBeenCalledWith({ mode: 'cancel' })
  })

  it('talks about folders when a folder is in the way', () => {
    render(
      <ConflictDialog
        info={base({ name: 'docs', existing: folder('docs', {}, '/srv/data/photos'), incoming: { name: 'docs', kind: 'dir' }, operation: 'move' })}
        onChoose={vi.fn()}
      />,
    )
    expect(screen.getByText('Moving')).toBeTruthy()
    expect(screen.getAllByText('Folder')).toHaveLength(2)
    expect(screen.getByText(/the folder that’s there in the trash/)).toBeTruthy()
  })

  it('words the apply-to-all box for an upload without a number that is not a conflict count', () => {
    render(<ConflictDialog info={base({ operation: 'upload', remaining: 40 })} onChoose={vi.fn()} />)
    expect(screen.getByRole('checkbox', { name: 'Do this for the rest of this upload' })).toBeTruthy()
  })

  it('hides Replace when the item in the way is the source itself', () => {
    const existing = entry('a.txt', { size: 2048 }, '/srv/data/photos')
    render(
      <ConflictDialog
        info={base({ existing, incoming: { name: 'a.txt', kind: 'file', node: 'node-a', path: existing.path } })}
        onChoose={vi.fn()}
      />,
    )
    expect(screen.queryByRole('button', { name: 'Replace' })).toBeNull()
    expect(screen.queryByText(/in the trash first/)).toBeNull()
    expect(screen.getByRole('button', { name: 'Keep both' })).toBeTruthy()
  })

  it('keeps Replace for a different item with the same name', () => {
    render(
      <ConflictDialog info={base({ incoming: { name: 'a.txt', kind: 'file', node: 'node-a', path: '/srv/data/other/a.txt' } })} onChoose={vi.fn()} />,
    )
    expect(screen.getByRole('button', { name: 'Replace' })).toBeTruthy()
  })
})
