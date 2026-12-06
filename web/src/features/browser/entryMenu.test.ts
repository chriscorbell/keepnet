import { describe, expect, it } from 'vitest'
import { entryMenuItems } from './entryMenu'

const free = { download: null, change: null, copy: null }
const labels = (kind: Parameters<typeof entryMenuItems>[0], reasons = free) => entryMenuItems(kind, reasons).map((i) => i.label)

describe('entryMenuItems', () => {
  it('a file offers every action the contract names', () => {
    expect(labels('file')).toEqual(['Open', 'Quick look', 'Download', 'Select', 'Rename', 'Copy to…', 'Move to…', 'Move to trash'])
  })

  it('a folder has no quick look', () => {
    expect(labels('dir')).toEqual(['Open', 'Download', 'Select', 'Rename', 'Copy to…', 'Move to…', 'Move to trash'])
  })

  it('anything else can only be renamed or trashed (and selected)', () => {
    expect(labels('other')).toEqual(['Select', 'Rename', 'Move to trash'])
  })

  it('moving to the trash is the danger item, last', () => {
    const items = entryMenuItems('file', free)
    expect(items.at(-1)).toMatchObject({ action: 'trash', danger: true })
    expect(items.filter((i) => i.danger)).toHaveLength(1)
  })

  it('an offline node turns downloads off but not browsing, previewing or copying', () => {
    const items = entryMenuItems('file', { download: 'node-a is offline.', change: 'node-a is offline.', copy: null })
    const reason = (label: string) => items.find((i) => i.label === label)?.reason
    expect(reason('Download')).toBe('node-a is offline.')
    expect(reason('Open')).toBe('node-a is offline.')
    expect(reason('Quick look')).toBeNull()
    expect(reason('Copy to…')).toBeNull()
    expect(reason('Rename')).toBe('node-a is offline.')
    expect(entryMenuItems('dir', { download: 'x', change: 'x', copy: null })[0]?.reason).toBeNull()
  })
})
