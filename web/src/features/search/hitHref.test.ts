import { describe, expect, it } from 'vitest'
import { hitHref } from './hitHref'
import { hit } from './testing'

describe('hitHref', () => {
  it('a folder opens itself', () => {
    expect(hitHref(hit('node-a', 'reports', { entry: { name: 'reports', path: '/docs/reports', kind: 'dir', category: 'folder', size: 0 } }))).toBe('/n/node-a/docs/reports')
  })

  it('a file opens the folder that holds it, with a hint to open the file in the viewer', () => {
    expect(hitHref(hit('node-a', 'plan v2.txt'))).toBe('/n/node-a/docs?open=%2Fdocs%2Fplan%20v2.txt')
  })

  it('other kinds of entry only open the folder', () => {
    expect(hitHref(hit('node-a', 'sock', { entry: { name: 'sock', path: '/docs/sock', kind: 'other', category: 'other', size: 0 } }))).toBe('/n/node-a/docs')
  })
})
