import { describe, expect, it } from 'vitest'
import { entryMenuItems, folderMenuItems, selectionMenuItems } from './entryMenu'
import { forcesDownload } from './mime'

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

describe('selectionMenuItems', () => {
  it('offers only what applies to several items: a zip, copy, move and trash (no Open, Quick look or Rename)', () => {
    expect(selectionMenuItems(free).map((i) => i.label)).toEqual(['Download as zip', 'Copy to…', 'Move to…', 'Move to trash'])
    const items = selectionMenuItems({ download: 'too large', change: 'read-only', copy: null })
    expect(items.map((i) => i.reason)).toEqual(['too large', null, 'read-only', 'read-only'])
    expect(items.at(-1)).toMatchObject({ action: 'trash', danger: true })
  })
})

describe('folderMenuItems', () => {
  it('offers New folder and Upload, and Paste only when something was cut or copied', () => {
    expect(folderMenuItems({ write: null, paste: null }, false).map((i) => i.label)).toEqual(['New folder', 'Upload files…', 'Upload folder…'])
    const items = folderMenuItems({ write: 'read-only', paste: 'read-only' }, true)
    expect(items.map((i) => i.label)).toEqual(['New folder', 'Upload files…', 'Upload folder…', 'Paste'])
    expect(items.every((i) => i.reason === 'read-only')).toBe(true)
  })
})

describe('files the hub only downloads', () => {
  it('forcesDownload follows the hub: script-capable types, any case', () => {
    for (const name of ['a.html', 'A.HTM', 'x.svg', 'feed.rss', 'app.js', 'm.xml']) expect(forcesDownload(name), name).toBe(true)
    for (const name of ['a.txt', 'photo.png', 'doc.pdf', 'html', '.html', 'x.htmlx']) expect(forcesDownload(name), name).toBe(false)
  })

  it('their menu has no Open, but still Quick look and Download', () => {
    expect(entryMenuItems('file', free, 'index.html').map((i) => i.label)).toEqual([
      'Quick look',
      'Download',
      'Select',
      'Rename',
      'Copy to…',
      'Move to…',
      'Move to trash',
    ])
    expect(entryMenuItems('file', free, 'notes.txt')[0]?.label).toBe('Open')
    // A folder called "x.html" is still a folder.
    expect(entryMenuItems('dir', free, 'x.html')[0]?.label).toBe('Open')
  })
})
