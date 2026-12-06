import { describe, expect, it } from 'vitest'
import { testNode } from '../fileops/testNodes'
import { entry, folder } from './testData'
import { folderRows, nodeChoiceReason, pickerBlockReason, pickerCrumbs, pickerParent } from './picker'

const a = testNode({ name: 'node-a' })
const b = testNode({ name: 'node-b', id: 'id-b' })

describe('folderRows', () => {
  it('keeps only folders, sorted by name with numbers in order', () => {
    const rows = folderRows([entry('z.txt'), folder('b10'), folder('B2'), folder('a')])
    expect(rows.map((r) => r.name)).toEqual(['a', 'B2', 'b10'])
  })
})

describe('path helpers', () => {
  it('walks up one level and stops at the root', () => {
    expect(pickerParent('/srv/data/x')).toBe('/srv/data')
    expect(pickerParent('/srv')).toBe('/')
    expect(pickerParent('/')).toBeNull()
  })

  it('lists crumbs from the node root', () => {
    expect(pickerCrumbs('node-a', '/srv/data')).toEqual([
      { label: 'node-a', path: '/' },
      { label: 'srv', path: '/srv' },
      { label: 'data', path: '/srv/data' },
    ])
    expect(pickerCrumbs('node-a', '/')).toEqual([{ label: 'node-a', path: '/' }])
  })
})

describe('nodeChoiceReason', () => {
  it('offline nodes and agents that cannot write are out', () => {
    expect(nodeChoiceReason(a, testNode({ name: 'node-c', online: false }))).toBe('offline')
    expect(nodeChoiceReason(a, testNode({ name: 'node-c', writable: false }))).toBe("its agent can't change files")
  })

  it('another node needs agents that can copy between nodes', () => {
    expect(nodeChoiceReason(a, testNode({ name: 'node-c', transfers: false }))).toBe("its agent can't copy between nodes")
    expect(nodeChoiceReason(a, b)).toBeNull()
    expect(nodeChoiceReason(a, a)).toBeNull()
  })
})

describe('pickerBlockReason', () => {
  const file = entry('a.txt', {}, '/src')
  const dir = folder('proj', {}, '/src')
  const facts = { op: 'copy' as const, source: a, sourceDir: '/src', entries: [file], dest: a, destDir: '/dst' }

  it('allows an ordinary copy or move', () => {
    expect(pickerBlockReason(facts)).toBeNull()
    expect(pickerBlockReason({ ...facts, op: 'move' })).toBeNull()
  })

  it('refuses a read-only destination', () => {
    const ro = testNode({ name: 'node-a', read_only_paths: ['/dst'] })
    expect(pickerBlockReason({ ...facts, dest: ro, source: ro })).toContain('read-only')
    expect(pickerBlockReason({ ...facts, dest: ro, source: ro, destDir: '/dst/sub' })).toContain('read-only')
  })

  it('a move out of a read-only folder is refused, a copy is not', () => {
    const ro = testNode({ name: 'node-a', read_only_paths: ['/src'] })
    expect(pickerBlockReason({ ...facts, op: 'move', source: ro, dest: ro })).toContain('read-only')
    expect(pickerBlockReason({ ...facts, op: 'copy', source: ro, dest: ro })).toBeNull()
  })

  it("a folder can't go into itself or below itself", () => {
    expect(pickerBlockReason({ ...facts, entries: [dir], destDir: '/src/proj' })).toMatch(/inside itself/)
    expect(pickerBlockReason({ ...facts, entries: [dir], destDir: '/src/proj/deeper' })).toMatch(/inside itself/)
    expect(pickerBlockReason({ ...facts, entries: [dir], destDir: '/src/projects' })).toBeNull()
  })

  it('moving into the folder the items are in does nothing, copying makes copies', () => {
    expect(pickerBlockReason({ ...facts, op: 'move', destDir: '/src' })).toMatch(/already/)
    expect(pickerBlockReason({ ...facts, op: 'copy', destDir: '/src' })).toBeNull()
  })

  it('between nodes the destination must be online and able to take part', () => {
    const cross = { ...facts, dest: b }
    expect(pickerBlockReason(cross)).toBeNull()
    expect(pickerBlockReason({ ...cross, dest: testNode({ name: 'node-b', online: false }) })).toBe('node-b is offline.')
    expect(pickerBlockReason({ ...cross, dest: testNode({ name: 'node-b', transfers: false }) })).toMatch(/can't copy between nodes/)
    expect(pickerBlockReason({ ...cross, dest: testNode({ name: 'node-b', read_only_paths: ['/dst'] }) })).toContain('read-only')
  })

  it('a move to another node also needs the source to be changeable', () => {
    const roSource = testNode({ name: 'node-a', read_only_paths: ['/src'] })
    expect(pickerBlockReason({ ...facts, op: 'move', source: roSource, dest: b })).toContain('read-only')
    expect(pickerBlockReason({ ...facts, op: 'copy', source: roSource, dest: b })).toBeNull()
  })

  it('an unknown destination is refused', () => {
    expect(pickerBlockReason({ ...facts, dest: undefined })).toBe('Unknown node.')
  })
})
