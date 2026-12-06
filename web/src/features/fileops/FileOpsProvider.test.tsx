import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import { useEffect } from 'react'
import { afterEach, describe, expect, it } from 'vitest'
import { entry } from '../browser/testData'
import type { ConflictChoice, ConflictInfo, ConflictResolver } from './conflictTypes'
import { FileOpsProvider, useConflictResolver } from './FileOpsProvider'

afterEach(cleanup)

const info = (name: string): ConflictInfo => ({
  operation: 'copy',
  node: 'node-a',
  destDir: '/srv/data',
  name,
  existing: entry(name, {}, '/srv/data'),
  incoming: { name, kind: 'file' },
  remaining: 0,
})

let resolver!: ConflictResolver
function Grab() {
  const current = useConflictResolver()
  useEffect(() => {
    resolver = current
  }, [current])
  return null
}

function mount() {
  render(
    <FileOpsProvider>
      <Grab />
    </FileOpsProvider>,
  )
}

describe('FileOpsProvider conflict questions', () => {
  it('takes a question off the screen when its job is cancelled, and answers cancel', async () => {
    mount()
    const ac = new AbortController()
    let answer: ConflictChoice | null = null
    act(() => void resolver(info('a.txt'), ac.signal).then((c) => (answer = c)))
    expect(await screen.findByRole('dialog', { name: '“a.txt” already exists in data' })).toBeTruthy()
    act(() => ac.abort())
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(answer).toEqual({ mode: 'cancel' })
  })

  it('drops a waiting question without disturbing the one on screen', async () => {
    mount()
    const ac = new AbortController()
    let first: ConflictChoice | null = null
    let second: ConflictChoice | null = null
    act(() => {
      void resolver(info('a.txt')).then((c) => (first = c))
      void resolver(info('b.txt'), ac.signal).then((c) => (second = c))
    })
    await screen.findByRole('dialog', { name: '“a.txt” already exists in data' })
    act(() => ac.abort())
    await waitFor(() => expect(second).toEqual({ mode: 'cancel' }))
    expect(first).toBeNull()
    expect(screen.getByRole('dialog', { name: '“a.txt” already exists in data' })).toBeTruthy()
  })

  it('answers cancel right away for a job that is already cancelled', async () => {
    mount()
    const ac = new AbortController()
    ac.abort()
    await expect(resolver(info('a.txt'), ac.signal)).resolves.toEqual({ mode: 'cancel' })
    expect(screen.queryByRole('dialog')).toBeNull()
  })
})
