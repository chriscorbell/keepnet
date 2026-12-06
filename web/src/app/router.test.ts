import { describe, expect, it } from 'vitest'
import { browseHref, decodePath, encodePath } from '../api/urls'
import { formatRoute, parseRoute } from './router'

describe('parseRoute', () => {
  it('parses fixed routes', () => {
    expect(parseRoute('/')).toEqual({ name: 'home' })
    expect(parseRoute('')).toEqual({ name: 'home' })
    expect(parseRoute('/admin')).toEqual({ name: 'admin' })
    expect(parseRoute('/admin/')).toEqual({ name: 'admin' })
    expect(parseRoute('/dev/upload-probe')).toEqual({ name: 'notFound', pathname: '/dev/upload-probe' })
    expect(parseRoute('/pinned')).toEqual({ name: 'starred' })
    expect(parseRoute('/starred')).toEqual({ name: 'starred' })
    expect(parseRoute('/storage')).toEqual({ name: 'storage' })
    expect(parseRoute('/recent')).toEqual({ name: 'recent' })
    expect(parseRoute('/trash')).toEqual({ name: 'trash' })
    expect(parseRoute('/audit')).toEqual({ name: 'audit' })
    expect(parseRoute('/audit/')).toEqual({ name: 'audit' })
  })

  it('parses browse routes with and without a path', () => {
    expect(parseRoute('/n/node-a')).toEqual({ name: 'browse', node: 'node-a', path: '/' })
    expect(parseRoute('/n/node-a/')).toEqual({ name: 'browse', node: 'node-a', path: '/' })
    expect(parseRoute('/n/node-a/home/me/docs')).toEqual({
      name: 'browse',
      node: 'node-a',
      path: '/home/me/docs',
    })
    expect(parseRoute('/n/node-a/home/me/docs/')).toEqual({
      name: 'browse',
      node: 'node-a',
      path: '/home/me/docs',
    })
  })

  it('keeps Windows drive paths readable', () => {
    expect(parseRoute('/n/pc/C:/Users/me')).toEqual({ name: 'browse', node: 'pc', path: '/C:/Users/me' })
    expect(parseRoute('/n/pc/C%3A/Users/me')).toEqual({ name: 'browse', node: 'pc', path: '/C:/Users/me' })
    expect(parseRoute('/n/pc/C:')).toEqual({ name: 'browse', node: 'pc', path: '/C:' })
  })

  it('decodes percent-encoding per segment', () => {
    expect(parseRoute('/n/n1/a%20b/caf%C3%A9')).toEqual({ name: 'browse', node: 'n1', path: '/a b/café' })
    // An encoded slash stays inside its segment's name rather than splitting the path.
    expect(parseRoute('/n/n1/a%3Fb%23c')).toEqual({ name: 'browse', node: 'n1', path: '/a?b#c' })
  })

  it('survives malformed escapes and dot segments', () => {
    expect(parseRoute('/n/n1/100%')).toEqual({ name: 'browse', node: 'n1', path: '/100%' })
    expect(parseRoute('/n/n1/a/../b/./c')).toEqual({ name: 'browse', node: 'n1', path: '/b/c' })
    expect(parseRoute('/n/n1/..')).toEqual({ name: 'browse', node: 'n1', path: '/' })
  })

  it('falls back to notFound', () => {
    expect(parseRoute('/n')).toEqual({ name: 'notFound', pathname: '/n' })
    expect(parseRoute('/nope')).toEqual({ name: 'notFound', pathname: '/nope' })
    expect(parseRoute('/admin/x')).toEqual({ name: 'notFound', pathname: '/admin/x' })
    expect(parseRoute('/dev/other')).toEqual({ name: 'notFound', pathname: '/dev/other' })
    expect(parseRoute('/trash/x')).toEqual({ name: 'notFound', pathname: '/trash/x' })
    expect(parseRoute('/audit/x')).toEqual({ name: 'notFound', pathname: '/audit/x' })
  })
})

describe('formatRoute', () => {
  it('is the inverse of parseRoute for browse routes', () => {
    const paths = ['/', '/home/me', '/C:/Users/me', '/a b/café/100%', "/it's/(x)/a&b=c;d,e+f", '/a?b#c', '/ünï/日本語']
    for (const path of paths) {
      const url = formatRoute({ name: 'browse', node: 'node-a', path })
      expect(parseRoute(url)).toEqual({ name: 'browse', node: 'node-a', path })
    }
  })

  it('formats the fixed routes', () => {
    expect(formatRoute({ name: 'home' })).toBe('/')
    expect(formatRoute({ name: 'admin' })).toBe('/admin')
    expect(formatRoute({ name: 'trash' })).toBe('/trash')
    expect(formatRoute({ name: 'starred' })).toBe('/starred')
    expect(formatRoute({ name: 'storage' })).toBe('/storage')
    expect(formatRoute({ name: 'recent' })).toBe('/recent')
    expect(formatRoute({ name: 'audit' })).toBe('/audit')
  })

  it('reads naturally', () => {
    expect(browseHref('pc', '/C:/Users/me')).toBe('/n/pc/C:/Users/me')
    expect(browseHref('node-a', '/')).toBe('/n/node-a/')
    expect(browseHref('node-a', '/a b/c')).toBe('/n/node-a/a%20b/c')
    expect(browseHref('n', '/a@b/c$d/e&f=g,h;i+j')).toBe('/n/n/a@b/c$d/e&f=g,h;i+j')
    expect(browseHref('n', '/100%/a?b#c')).toBe('/n/n/100%25/a%3Fb%23c')
  })
})

describe('encodePath / decodePath', () => {
  it('round-trips', () => {
    for (const p of ['/', '/x', '/C:', '/a/b c/d%e', '/日本/語']) {
      expect(decodePath(encodePath(p))).toBe(p)
    }
  })
  it('collapses repeated slashes', () => {
    expect(decodePath('//a///b/')).toBe('/a/b')
  })
})
