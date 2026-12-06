import { describe, expect, it } from 'vitest'
import { entry } from '../browser/testData'
import { entryBlockReason, isReadOnlyPath, readOnlyRoot, writeBlockReason } from './permissions'
import { testNode } from './testNodes'

describe('writeBlockReason', () => {
  it('allows a normal folder on a writable node', () => {
    expect(writeBlockReason(testNode(), '/srv/data')).toBeNull()
  })

  it('explains an unknown, offline or old-agent node in plain sentences', () => {
    expect(writeBlockReason(undefined, '/')).toBe('Unknown node.')
    expect(writeBlockReason(testNode({ online: false, writable: false }), '/srv')).toBe('node-a is offline.')
    expect(writeBlockReason(testNode({ writable: false }), '/srv')).toBe(
      "The agent on node-a can't change files. Update it to use file management.",
    )
  })

  it('asks for a drive at the root of a Windows node, but not of a Unix node', () => {
    expect(writeBlockReason(testNode({ os: 'windows' }), '/')).toBe('Pick a drive first.')
    expect(writeBlockReason(testNode({ os: 'windows' }), '/C:/Users')).toBeNull()
    expect(writeBlockReason(testNode({ os: 'linux' }), '/')).toBeNull()
  })

  it('blocks a read-only path and everything under it', () => {
    const node = testNode({ read_only_paths: ['/srv/data/backup'] })
    const reason = "/srv/data/backup is read-only in node-a's agent config."
    expect(writeBlockReason(node, '/srv/data/backup')).toBe(reason)
    expect(writeBlockReason(node, '/srv/data/backup/2024/jan')).toBe(reason)
  })

  it('matches by whole segments, so siblings and parents stay writable', () => {
    const node = testNode({ read_only_paths: ['/srv/data/backup'] })
    expect(writeBlockReason(node, '/srv/data/backup-old')).toBeNull()
    expect(writeBlockReason(node, '/srv/data')).toBeNull()
    expect(writeBlockReason(node, '/srv')).toBeNull()
  })

  it('ignores case on macOS and Windows, not on Linux', () => {
    const paths = ['/Users/me/Archive']
    expect(isReadOnlyPath(testNode({ os: 'macos', read_only_paths: paths }), '/users/ME/archive/x')).toBe(true)
    expect(isReadOnlyPath(testNode({ os: 'windows', read_only_paths: ['/C:/Data'] }), '/c:/data/x')).toBe(true)
    expect(isReadOnlyPath(testNode({ os: 'linux', read_only_paths: paths }), '/users/me/archive/x')).toBe(false)
  })

  it('treats a root read-only path as covering everything', () => {
    expect(readOnlyRoot(testNode({ read_only_paths: ['/'] }), '/anything/at/all')).toBe('/')
  })
})

describe('entryBlockReason', () => {
  it('applies the node checks and the read-only paths to the entry itself', () => {
    const node = testNode({ read_only_paths: ['/srv/data/backup'] })
    expect(entryBlockReason(node, entry('a.txt', {}, '/srv/data'))).toBeNull()
    expect(entryBlockReason(node, entry('a.txt', {}, '/srv/data/backup'))).toBe(
      "/srv/data/backup is read-only in node-a's agent config.",
    )
    expect(entryBlockReason(testNode({ online: false }), entry('a.txt'))).toBe('node-a is offline.')
  })

  it('refuses a folder that contains a read-only path, by whole segments', () => {
    const node = testNode({ read_only_paths: ['/srv/data/backup/2024'] })
    const reason = "data contains /srv/data/backup/2024, which is read-only in node-a's agent config."
    expect(entryBlockReason(node, entry('data', { kind: 'dir' }, '/srv'))).toBe(reason)
    expect(entryBlockReason(node, entry('backup', { kind: 'dir' }, '/srv/data'))).toContain('contains /srv/data/backup/2024')
    expect(entryBlockReason(node, entry('backup-old', { kind: 'dir' }, '/srv/data'))).toBeNull()
    expect(entryBlockReason(node, entry('other', { kind: 'dir' }, '/srv'))).toBeNull()
    expect(entryBlockReason(node, entry('2024', { kind: 'dir' }, '/srv/data/backup'))).toBe(
      "/srv/data/backup/2024 is read-only in node-a's agent config.",
    )
  })

  it('ignores case in the contained read-only path on macOS and Windows only', () => {
    const paths = ['/Users/me/Archive/old']
    expect(entryBlockReason(testNode({ os: 'macos', read_only_paths: paths }), entry('ARCHIVE', { kind: 'dir' }, '/users/me'))).toContain('contains')
    expect(entryBlockReason(testNode({ os: 'linux', read_only_paths: paths }), entry('ARCHIVE', { kind: 'dir' }, '/users/me'))).toBeNull()
  })

  it("won't rename or move a Windows drive", () => {
    expect(entryBlockReason(testNode({ os: 'windows' }), entry('C:', { kind: 'dir' }, ''))).toBe("A drive can't be changed here.")
  })
})
