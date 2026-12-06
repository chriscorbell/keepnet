import { describe, expect, it } from 'vitest'
import { absoluteUrl, listHref, rawHref, zipHref } from './urls'

describe('rawHref', () => {
  it('has no leading slash after raw/ and encodes per segment', () => {
    expect(rawHref('node-a', '/home/me/a b.txt')).toBe('/api/v1/nodes/node-a/raw/home/me/a%20b.txt')
    expect(rawHref('node-a', '/home/me/a.txt', { download: true })).toBe(
      '/api/v1/nodes/node-a/raw/home/me/a.txt?download=1',
    )
  })
  it('keeps Windows drive letters readable', () => {
    expect(rawHref('pc', '/C:/Users/me/x.txt')).toBe('/api/v1/nodes/pc/raw/C:/Users/me/x.txt')
  })
  it('escapes characters that would change the URL', () => {
    expect(rawHref('n', '/a#b/c?d/e%f.txt')).toBe('/api/v1/nodes/n/raw/a%23b/c%3Fd/e%25f.txt')
  })
})

describe('zipHref', () => {
  it('repeats path and appends the name', () => {
    expect(zipHref('node-a', ['/a/b', '/c d/e'], 'x.zip')).toBe(
      '/api/v1/nodes/node-a/zip?path=%2Fa%2Fb&path=%2Fc%20d%2Fe&name=x.zip',
    )
  })
  it('omits name when not given', () => {
    expect(zipHref('n', ['/a'])).toBe('/api/v1/nodes/n/zip?path=%2Fa')
  })
})

describe('listHref', () => {
  it('passes the wire path as a query parameter', () => {
    expect(listHref('node-a', '/C:/Users')).toBe('/api/v1/nodes/node-a/list?path=%2FC%3A%2FUsers')
  })
})

describe('absoluteUrl', () => {
  it('resolves against the given origin', () => {
    expect(absoluteUrl('/api/v1/x?y=1', 'http://127.0.0.1:1234')).toBe('http://127.0.0.1:1234/api/v1/x?y=1')
  })
})
