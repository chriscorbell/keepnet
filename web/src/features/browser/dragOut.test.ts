import { describe, expect, it } from 'vitest'
import { applyDragPayload, buildDragPayload, dragItems, safeDragName } from './dragOut'
import { mimeFromName } from './mime'
import { entry, folder } from './testData'

const origin = 'http://hub.example.lan:7340'
const file = entry('report.pdf', { path: '/home/me/report.pdf' })
const other = entry('notes.txt', { path: '/home/me/notes.txt' })
const dir = folder('Photos 2024', { path: '/home/me/Photos 2024' })

describe('buildDragPayload', () => {
  it('drags a single file out as DownloadURL <mime>:<name>:<absolute raw url>', () => {
    const p = buildDragPayload({ origin, node: 'node-a', dragged: file, selected: [] })
    expect(p.kind).toBe('file')
    expect(p.downloadUrl).toBe(
      'application/pdf:report.pdf:http://hub.example.lan:7340/api/v1/nodes/node-a/raw/home/me/report.pdf?download=1',
    )
  })

  it('uses octet-stream for unknown types', () => {
    const p = buildDragPayload({
      origin,
      node: 'n',
      dragged: entry('blob.xyz', { path: '/blob.xyz' }),
      selected: [],
    })
    expect(p.downloadUrl.startsWith('application/octet-stream:blob.xyz:')).toBe(true)
  })

  it('drags a folder as a zip named after it', () => {
    const p = buildDragPayload({ origin, node: 'node-a', dragged: dir, selected: [dir] })
    expect(p.kind).toBe('zip')
    expect(p.fileName).toBe('Photos 2024.zip')
    expect(p.downloadUrl).toBe(
      'application/zip:Photos 2024.zip:http://hub.example.lan:7340/api/v1/nodes/node-a/zip?path=%2Fhome%2Fme%2FPhotos%202024&name=Photos%202024.zip',
    )
  })

  it('drags a multi-selection that includes the dragged row as one zip', () => {
    const p = buildDragPayload({ origin, node: 'node-a', dragged: file, selected: [file, other] })
    expect(p.kind).toBe('zip')
    expect(p.fileName).toBe('node-a-files.zip')
    expect(p.url).toBe(
      'http://hub.example.lan:7340/api/v1/nodes/node-a/zip?path=%2Fhome%2Fme%2Freport.pdf&path=%2Fhome%2Fme%2Fnotes.txt&name=node-a-files.zip',
    )
    expect(p.downloadUrl).toBe(`application/zip:node-a-files.zip:${p.url}`)
  })

  it('drags only the row when it is not part of the selection', () => {
    const third = entry('c.txt', { path: '/home/me/c.txt' })
    const p = buildDragPayload({ origin, node: 'n', dragged: third, selected: [file, other] })
    expect(p.kind).toBe('file')
    expect(p.fileName).toBe('c.txt')
  })

  it('a single-item selection is just that file', () => {
    const p = buildDragPayload({ origin, node: 'n', dragged: file, selected: [file] })
    expect(p.kind).toBe('file')
  })

  it('keeps Windows paths readable in the URL', () => {
    const win = entry('a.txt', { path: '/C:/Users/me/a.txt' })
    const p = buildDragPayload({ origin, node: 'pc', dragged: win, selected: [] })
    expect(p.url).toBe('http://hub.example.lan:7340/api/v1/nodes/pc/raw/C:/Users/me/a.txt?download=1')
  })

  it('never lets a colon in the name break the format', () => {
    const odd = entry('a:b.txt', { path: '/x/a:b.txt' })
    const p = buildDragPayload({ origin, node: 'n', dragged: odd, selected: [] })
    expect(p.fileName).toBe('a_b.txt')
    const [mime, name, ...rest] = p.downloadUrl.split(':')
    expect(mime).toBe('text/plain')
    expect(name).toBe('a_b.txt')
    expect(rest.join(':')).toBe(p.url)
  })
})

describe('dragItems', () => {
  it('returns the selection only for a multi-selection containing the dragged row', () => {
    expect(dragItems(file, [file, other])).toEqual([file, other])
    expect(dragItems(file, [other])).toEqual([file])
    expect(dragItems(file, [])).toEqual([file])
  })
})

describe('safeDragName', () => {
  it('replaces separators and control characters', () => {
    expect(safeDragName('a/b\\c:d')).toBe('a_b_c_d')
    expect(safeDragName('  ')).toBe('download')
  })
})

describe('applyDragPayload', () => {
  it('sets DownloadURL, text/uri-list and text/plain', () => {
    const data = new Map<string, string>()
    const dt = { setData: (k: string, v: string) => data.set(k, v) } as unknown as DataTransfer
    const p = buildDragPayload({ origin, node: 'n', dragged: file, selected: [] })
    applyDragPayload(dt, p)
    expect(data.get('DownloadURL')).toBe(p.downloadUrl)
    expect(data.get('text/uri-list')).toBe(p.url)
    expect(data.get('text/plain')).toBe(p.url)
  })
})

describe('mimeFromName', () => {
  it('maps by extension, case-insensitively', () => {
    expect(mimeFromName('a.PNG')).toBe('image/png')
    expect(mimeFromName('a.tar.gz')).toBe('application/gzip')
    expect(mimeFromName('.bashrc')).toBe('application/octet-stream')
    expect(mimeFromName('README')).toBe('application/octet-stream')
  })
})

describe('mimeFromName with prototype-chain names', () => {
  it.each(['a.constructor', 'a.__proto__', 'a.toString', 'a.hasOwnProperty', 'a.valueOf'])('%s is octet-stream', (name) => {
    expect(mimeFromName(name)).toBe('application/octet-stream')
  })
})

describe('buildDragPayload with a whole folder or a huge selection', () => {
  const many = Array.from({ length: 3000 }, (_, i) => entry(`file-${i}.txt`, { path: `/home/me/big/file-${i}.txt` }))
  const folder = { path: '/home/me/big', total: many.length }

  it('zips the folder itself when every entry is selected', () => {
    const p = buildDragPayload({ origin, node: 'n', dragged: many[0]!, selected: many, folder })
    expect(p.tooLarge).toBeUndefined()
    expect(p.fileName).toBe('big.zip')
    expect(p.url).toBe('http://hub.example.lan:7340/api/v1/nodes/n/zip?path=%2Fhome%2Fme%2Fbig&name=big.zip')
  })

  it('refuses a zip URL that would be too long', () => {
    const p = buildDragPayload({ origin, node: 'n', dragged: many[0]!, selected: many.slice(0, 2000), folder })
    expect(p.tooLarge).toBe(true)
    expect(p.url).toBe('')
    expect(p.downloadUrl).toBe('')
  })
})
