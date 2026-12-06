import { describe, expect, it } from 'vitest'
import {
  collectFromDataTransfer,
  collectFromFileList,
  gatherFromDataTransfer,
  readAllEntries,
  walkEntry,
  walkHandle,
  type EntryLike,
  type HandleLike,
} from './traverse'

const file = (name: string) => new File(['x'], name)

function fakeFile(name: string): EntryLike {
  return { isFile: true, isDirectory: false, name, file: (ok) => ok(file(name)) }
}

/** A fake directory whose reader hands out at most `batch` entries per call, like Chrome. */
function fakeDir(name: string, children: EntryLike[], batch = 100, stats = { calls: 0 }): EntryLike {
  return {
    isFile: false,
    isDirectory: true,
    name,
    createReader() {
      let offset = 0
      return {
        readEntries(ok) {
          stats.calls++
          const slice = children.slice(offset, offset + batch)
          offset += slice.length
          queueMicrotask(() => ok(slice))
        },
      }
    },
  }
}

const paths = (items: { relativePath: string }[]) => items.map((i) => i.relativePath)

describe('walkEntry', () => {
  it('keeps nested folder structure', async () => {
    const tree = fakeDir('photos', [
      fakeFile('cover.jpg'),
      fakeDir('2024', [fakeFile('a.jpg'), fakeDir('raw', [fakeFile('b.cr3')])]),
      fakeDir('empty', []),
    ])
    expect(paths(await walkEntry(tree))).toEqual(['photos/cover.jpg', 'photos/2024/a.jpg', 'photos/2024/raw/b.cr3'])
  })

  it('returns a lone file under its own name', async () => {
    const items = await walkEntry(fakeFile('a.txt'))
    expect(paths(items)).toEqual(['a.txt'])
    expect(items[0]?.file.name).toBe('a.txt')
  })

  it('reads a folder of more than 100 entries with repeated readEntries calls', async () => {
    const stats = { calls: 0 }
    const children = Array.from({ length: 250 }, (_, i) => fakeFile(`f${String(i).padStart(3, '0')}.txt`))
    const items = await walkEntry(fakeDir('big', children, 100, stats))
    expect(items).toHaveLength(250)
    expect(paths(items)[0]).toBe('big/f000.txt')
    expect(paths(items)[249]).toBe('big/f249.txt')
    // 100 + 100 + 50, then one empty read to finish.
    expect(stats.calls).toBe(4)
  })

  it('handles a folder whose size is an exact multiple of the batch', async () => {
    const children = Array.from({ length: 200 }, (_, i) => fakeFile(`f${i}`))
    expect(await walkEntry(fakeDir('d', children))).toHaveLength(200)
  })

  it('walks many siblings without losing order', async () => {
    const children = Array.from({ length: 500 }, (_, i) => fakeFile(`f${i}`))
    const items = await walkEntry(fakeDir('d', children, 100))
    expect(paths(items)).toEqual(children.map((c) => `d/${c.name}`))
  })

  it('rejects when a file cannot be read', async () => {
    const bad: EntryLike = { isFile: true, isDirectory: false, name: 'x', file: (_ok, fail) => fail?.(new Error('nope')) }
    await expect(walkEntry(bad)).rejects.toThrow('nope')
  })
})

describe('readAllEntries', () => {
  it('stops at the first empty batch', async () => {
    const dir = fakeDir('d', [fakeFile('a'), fakeFile('b')], 1)
    expect((await readAllEntries(dir)).map((e) => e.name)).toEqual(['a', 'b'])
  })
})

describe('walkHandle', () => {
  const fileHandle = (name: string): HandleLike => ({ kind: 'file', name, getFile: async () => file(name) })
  const dirHandle = (name: string, children: HandleLike[]): HandleLike => ({
    kind: 'directory',
    name,
    async *values() {
      for (const c of children) yield c
    },
  })

  it('walks File System Access handles', async () => {
    const tree = dirHandle('docs', [fileHandle('a.txt'), dirHandle('sub', [fileHandle('b.txt')])])
    expect(paths(await walkHandle(tree))).toEqual(['docs/a.txt', 'docs/sub/b.txt'])
  })
})

describe('collectFromFileList', () => {
  it('uses webkitRelativePath when present', () => {
    const f = file('a.jpg')
    Object.defineProperty(f, 'webkitRelativePath', { value: 'photos/2024/a.jpg' })
    expect(paths(collectFromFileList([f, file('plain.txt')]))).toEqual(['photos/2024/a.jpg', 'plain.txt'])
  })
})

describe('collectFromDataTransfer', () => {
  function item(opts: { entry?: EntryLike | null; handle?: HandleLike | null; file?: File | null; kind?: string }) {
    return {
      kind: opts.kind ?? 'file',
      getAsFile: () => opts.file ?? null,
      webkitGetAsEntry: () => opts.entry ?? null,
      getAsFileSystemHandle: opts.handle ? async () => opts.handle! : undefined,
    }
  }
  const dt = (items: unknown[], files: File[] = []) => ({ items, files }) as unknown as DataTransfer

  it('walks dropped folders and files together', async () => {
    const result = await collectFromDataTransfer(
      dt([
        item({ entry: fakeDir('photos', [fakeFile('a.jpg'), fakeDir('x', [fakeFile('b.jpg')])]) }),
        item({ entry: fakeFile('loose.txt'), file: file('loose.txt') }),
        item({ kind: 'string' }),
      ]),
    )
    expect(paths(result)).toEqual(['photos/a.jpg', 'photos/x/b.jpg', 'loose.txt'])
  })

  it('reads every item synchronously, before the first await', async () => {
    let touched = 0
    const mk = () => ({
      kind: 'file',
      getAsFile: () => null,
      webkitGetAsEntry: () => {
        touched++
        return fakeFile('a')
      },
    })
    const promise = collectFromDataTransfer(dt([mk(), mk(), mk()]))
    expect(touched).toBe(3) // already read, though the promise hasn't settled
    await promise
  })

  it('falls back to a file system handle, then to the plain file', async () => {
    const handle: HandleLike = { kind: 'file', name: 'h.txt', getFile: async () => file('h.txt') }
    const result = await collectFromDataTransfer(
      dt([item({ handle }), item({ file: file('plain.txt') })]),
    )
    expect(paths(result)).toEqual(['h.txt', 'plain.txt'])
  })

  it('uses dataTransfer.files when there are no items', async () => {
    expect(paths(await collectFromDataTransfer(dt([], [file('a.txt')])))).toEqual(['a.txt'])
  })
})

describe('gatherFromDataTransfer', () => {
  const dt = (entries: EntryLike[]) =>
    ({
      items: entries.map((entry) => ({ kind: 'file', getAsFile: () => null, webkitGetAsEntry: () => entry })),
      files: [],
    }) as unknown as DataTransfer
  const badFile = (name: string): EntryLike => ({ isFile: true, isDirectory: false, name, file: (_ok, fail) => fail?.(new Error('denied')) })
  const badDir = (name: string): EntryLike => ({
    isFile: false,
    isDirectory: true,
    name,
    createReader: () => ({ readEntries: (_ok, fail) => fail?.(new Error('denied')) }),
  })

  it('skips what cannot be read, names it, and keeps the rest in order', async () => {
    const got = await gatherFromDataTransfer(
      dt([fakeDir('photos', [fakeFile('a.jpg'), badFile('locked.jpg'), fakeDir('x', [fakeFile('b.jpg')])]), badDir('private'), fakeFile('loose.txt')]),
    )
    expect(paths(got.items)).toEqual(['photos/a.jpg', 'photos/x/b.jpg', 'loose.txt'])
    expect(got.skipped).toEqual(['photos/locked.jpg', 'private'])
  })

  it('lists folders that have nothing in them', async () => {
    const got = await gatherFromDataTransfer(dt([fakeDir('photos', [fakeFile('a.jpg'), fakeDir('empty', []), fakeDir('x', [fakeDir('deep', [])])]), fakeDir('alone', [])]))
    expect(paths(got.items)).toEqual(['photos/a.jpg'])
    expect(got.emptyDirs).toEqual(['photos/empty', 'photos/x/deep', 'alone'])
    expect(got.skipped).toEqual([])
  })

  it('skips a handle that fails to read', async () => {
    const handle: HandleLike = { kind: 'file', name: 'h.txt', getFile: async () => Promise.reject(new Error('gone')) }
    const item = { kind: 'file', getAsFile: () => null, webkitGetAsEntry: () => null, getAsFileSystemHandle: async () => handle }
    const got = await gatherFromDataTransfer({ items: [item], files: [] } as unknown as DataTransfer)
    expect(got).toEqual({ items: [], emptyDirs: [], skipped: ['h.txt'] })
  })
})
