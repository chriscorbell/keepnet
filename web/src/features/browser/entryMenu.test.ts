import { describe, expect, it } from 'vitest'
import { entryMenuItems, folderMenuItems, newMenuItems, NO_FOLDER_REASON, selectionMenuItems, viewerMenuItems, viewOptionsItems } from './entryMenu'
import { forcesDownload } from './mime'

const free = { download: null, change: null, copy: null }
const labels = (kind: Parameters<typeof entryMenuItems>[0], reasons = free) => entryMenuItems(kind, reasons).map((i) => i.label)

describe('entryMenuItems', () => {
  it('a file offers every action the contract names', () => {
    expect(labels('file')).toEqual(['Open', 'Quick look', 'Download', 'Select', 'Star', 'Rename', 'Copy to…', 'Move to…', 'Move to trash'])
  })

  it('a folder has no quick look', () => {
    expect(labels('dir')).toEqual(['Open', 'Download', 'Select', 'Star', 'Rename', 'Copy to…', 'Move to…', 'Move to trash'])
  })

  it('a phone adds Details right after Download, files and folders alike', () => {
    const l = (kind: Parameters<typeof entryMenuItems>[0]) => entryMenuItems(kind, free, 'a.txt', { details: true }).map((i) => i.label)
    expect(l('file')).toEqual(['Open', 'Quick look', 'Download', 'Details', 'Select', 'Star', 'Rename', 'Copy to…', 'Move to…', 'Move to trash'])
    expect(l('dir')).toEqual(['Open', 'Download', 'Details', 'Select', 'Star', 'Rename', 'Copy to…', 'Move to…', 'Move to trash'])
    expect(entryMenuItems('file', free, 'a.txt', { details: true }).find((i) => i.action === 'details')?.testId).toBe('action-details')
  })

  it('the viewer menu is the file menu without Open, Quick look and Select', () => {
    expect(viewerMenuItems(free, 'a.txt').map((i) => i.label)).toEqual(['Download', 'Star', 'Rename', 'Copy to…', 'Move to…', 'Move to trash'])
    const offline = viewerMenuItems({ download: 'node-a is offline.', change: 'read-only', copy: null }, 'a.txt')
    expect(offline.map((i) => i.reason)).toEqual(['node-a is offline.', null, 'read-only', null, 'read-only', 'read-only'])
  })

  it('the star item says Star, or Remove from Starred for an item that is starred', () => {
    const starLabel = (kind: Parameters<typeof entryMenuItems>[0], starred: boolean) =>
      entryMenuItems(kind, free, 'a.txt', { starred }).find((i) => i.action === 'star')?.label
    expect(starLabel('file', false)).toBe('Star')
    expect(starLabel('file', true)).toBe('Remove from Starred')
    expect(starLabel('dir', false)).toBe('Star')
    expect(starLabel('dir', true)).toBe('Remove from Starred')
    expect(viewerMenuItems(free, 'a.txt', true).find((i) => i.action === 'star')?.label).toBe('Remove from Starred')
    expect(entryMenuItems('file', free).find((i) => i.action === 'star')?.reason).toBeNull()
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
    expect(selectionMenuItems(free).map((i) => i.label)).toEqual(['Download as zip', 'Add to Starred', 'Copy to…', 'Move to…', 'Move to trash'])
    const items = selectionMenuItems({ download: 'too large', change: 'read-only', copy: null })
    expect(items.map((i) => i.reason)).toEqual(['too large', null, null, 'read-only', 'read-only'])
    expect(items.at(-1)).toMatchObject({ action: 'trash', danger: true })
  })

  it('the star item removes when everything selected is starred, and is off when nothing can be starred', () => {
    expect(selectionMenuItems(free, { starrable: true, allStarred: true }).find((i) => i.action === 'star')?.label).toBe('Remove from Starred')
    expect(selectionMenuItems(free, { starrable: false, allStarred: false }).find((i) => i.action === 'star')?.reason).toMatch(/can't be starred/)
  })
})

describe('folderMenuItems', () => {
  it('offers New folder, New file and Upload, and Paste only when something was cut or copied', () => {
    expect(folderMenuItems({ write: null, paste: null }, false).map((i) => i.label)).toEqual([
      'New folder',
      'New file',
      'Upload files…',
      'Upload folder…',
    ])
    const items = folderMenuItems({ write: 'read-only', paste: 'read-only' }, true)
    expect(items.map((i) => i.label)).toEqual(['New folder', 'New file', 'Upload files…', 'Upload folder…', 'Paste'])
    expect(items.every((i) => i.reason === 'read-only')).toBe(true)
  })

  it('ends with Set as start folder, or Reset start folder when this is the start folder already', () => {
    const none = { write: null, paste: null }
    expect(folderMenuItems(none, false, 'set').at(-1)).toMatchObject({ action: 'setStartFolder', label: 'Set as start folder', reason: null })
    expect(folderMenuItems(none, false, 'reset').at(-1)).toMatchObject({ action: 'resetStartFolder', label: 'Reset start folder', reason: null })
    expect(folderMenuItems(none, true, 'set').map((i) => i.action)).toEqual(['newFolder', 'newFile', 'uploadFiles', 'uploadFolder', 'paste', 'setStartFolder'])
  })
})

describe('newMenuItems', () => {
  it('has the four creations, all off with the same reason', () => {
    expect(newMenuItems(null).map((i) => i.label)).toEqual(['New folder', 'New file', 'Upload files…', 'Upload folder…'])
    expect(newMenuItems(null).every((i) => i.reason === null)).toBe(true)
    expect(newMenuItems(NO_FOLDER_REASON).every((i) => i.reason === 'Open a folder first')).toBe(true)
    expect(newMenuItems(null)[0]?.testId).toBe('new-folder')
  })
})

describe('viewOptionsItems', () => {
  const base = { showHidden: false, defaultView: 'auto' as const, hiddenShortcut: 'Ctrl+Shift+.', goToShortcut: 'Ctrl+Shift+G', startFolder: null }
  it('has the hidden-files switch, the default view radios and Go to folder', () => {
    const items = viewOptionsItems(base)
    expect(items.map((i) => i.label)).toEqual(['Show hidden files', 'Automatic', 'List', 'Grid', 'Go to folder…'])
    expect(items[0]).toMatchObject({ role: 'checkbox', checked: false, shortcut: 'Ctrl+Shift+.' })
    expect(items.filter((i) => i.role === 'radio').map((i) => i.checked)).toEqual([true, false, false])
    expect(items[1]?.heading).toBe('Default view')
  })

  it('reflects the settings and offers the start folder', () => {
    const items = viewOptionsItems({ ...base, showHidden: true, defaultView: 'grid', startFolder: 'reset' })
    expect(items[0]?.checked).toBe(true)
    expect(items.filter((i) => i.role === 'radio').map((i) => i.checked)).toEqual([false, false, true])
    expect(items.at(-1)).toMatchObject({ action: 'resetStartFolder' })
    expect(viewOptionsItems({ ...base, startFolder: 'set' }).at(-1)).toMatchObject({ action: 'setStartFolder' })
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
      'Star',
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
