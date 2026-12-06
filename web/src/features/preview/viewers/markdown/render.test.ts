import { describe, expect, it } from 'vitest'
import { fragmentToHtml, renderMarkdown, resolveRelativePath } from './render'

const ctx = { node: 'node-a', filePath: '/srv/docs/notes/readme.md' }
const html = (md: string) => fragmentToHtml(renderMarkdown(md, ctx))

describe('renderMarkdown sanitization', () => {
  it('renders ordinary Markdown', () => {
    const out = html('# Title\n\nSome **bold** and `code`.\n\n| a | b |\n|---|---|\n| 1 | 2 |')
    expect(out).toContain('<h1>Title</h1>')
    expect(out).toContain('<strong>bold</strong>')
    expect(out).toContain('<code>code</code>')
    expect(out).toContain('<table>')
  })

  it('drops script tags and their content', () => {
    const out = html('hello\n\n<script>alert(1)</script>\n\nworld')
    expect(out).not.toMatch(/script/i)
    expect(out).not.toContain('alert')
  })

  it('drops event handler attributes', () => {
    const out = html('<img src="x.png" onerror="alert(1)">\n\n<p onclick="alert(2)">hi</p>')
    expect(out).not.toMatch(/onerror|onclick|alert/i)
    expect(out).toContain('hi')
  })

  it.each(['javascript:alert(1)', 'JaVaScRiPt:alert(1)', ' javascript:alert(1)', 'vbscript:msgbox(1)', 'data:text/html;base64,PHNjcmlwdD4=', 'java\tscript:alert(1)'])(
    'removes %s links',
    (href) => {
      const out = html(`<a href="${href}">x</a>`)
      expect(out).not.toMatch(/javascript|vbscript|data:|href=/i)
    },
  )

  it('removes javascript: links written in Markdown syntax', () => {
    const out = html('[click](javascript:alert(1)) and [ok](https://example.com)')
    expect(out).not.toMatch(/javascript/i)
    expect(out).toContain('href="https://example.com"')
  })

  it.each([
    '<iframe src="https://example.com"></iframe>',
    '<object data="x.swf"></object>',
    '<embed src="x.swf">',
    '<svg onload="alert(1)"><script>alert(2)</script><circle r="5"/></svg>',
    '<math><mi xlink:href="javascript:alert(1)">x</mi></math>',
    '<style>body{display:none}</style>',
    '<form action="/x"><input name="a"><button>go</button></form>',
    '<link rel="stylesheet" href="https://example.com/x.css">',
    '<meta http-equiv="refresh" content="0;url=https://example.com">',
    '<base href="https://example.com/">',
    '<video src="x.mp4" controls></video>',
  ])('strips %s', (raw) => {
    const out = html(`before\n\n${raw}\n\nafter`)
    expect(out).not.toMatch(/<(iframe|object|embed|svg|math|style|form|input|button|link|meta|base|video|script|circle)/i)
    expect(out).not.toMatch(/alert|onload|display:none/)
    expect(out).toContain('before')
    expect(out).toContain('after')
  })

  it('removes style attributes and id/name', () => {
    const out = html('<p style="position:fixed;inset:0" id="x" name="y" class="z">hi</p>')
    expect(out).not.toMatch(/style=|id=|name=|class=/)
  })

  it('turns task-list checkboxes into plain glyphs', () => {
    const out = html('- [x] done\n- [ ] todo')
    expect(out).not.toContain('<input')
    expect(out).toContain('☑')
    expect(out).toContain('☐')
  })

  it('keeps data:image URLs but blocks other data URLs on images', () => {
    const ok = html('<img src="data:image/png;base64,iVBORw0KGgo=" alt="dot">')
    expect(ok).toContain('src="data:image/png;base64,iVBORw0KGgo="')
    const svg = html('<img src="data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=" alt="s">')
    expect(svg).not.toContain('data:')
    expect(svg).toContain('md-img-blocked')
    const evil = html('<img src="data:text/html;base64,PHNjcmlwdD5hbGVydCgxKTwvc2NyaXB0Pg==" alt="h">')
    expect(evil).not.toContain('data:')
    expect(evil).toContain('md-img-blocked')
  })
})

describe('renderMarkdown links', () => {
  it('opens external links in a new tab without opener', () => {
    const out = html('[site](https://example.com/a?b=1)')
    expect(out).toContain('href="https://example.com/a?b=1"')
    expect(out).toContain('target="_blank"')
    expect(out).toContain('rel="noopener noreferrer"')
  })

  it('upgrades protocol-relative links and keeps mailto', () => {
    expect(html('<a href="//example.com/x">x</a>')).toContain('href="https://example.com/x"')
    expect(html('[m](mailto:a@example.com)')).toContain('href="mailto:a@example.com"')
  })

  it('drops in-page anchors so they cannot navigate the app', () => {
    const out = html('[top](#top)')
    expect(out).not.toContain('href')
    expect(out).toContain('top')
  })

  it('points relative links at the raw file on the same node', () => {
    const out = html('[other](other%20file.md) [up](../sibling/a.txt?x=1#h)')
    expect(out).toContain('href="/api/v1/nodes/node-a/raw/srv/docs/notes/other%20file.md"')
    expect(out).toContain('href="/api/v1/nodes/node-a/raw/srv/docs/sibling/a.txt"')
  })

  it('does not link relative paths that escape the root', () => {
    const out = html('[x](../../../../../etc/passwd)')
    expect(out).not.toContain('href')
  })
})

describe('renderMarkdown images', () => {
  it('rewrites relative image paths to the raw URL on the same node', () => {
    const out = html('![pic](images/a%20b.png)')
    expect(out).toContain('src="/api/v1/nodes/node-a/raw/srv/docs/notes/images/a%20b.png"')
    expect(out).toContain('alt="pic"')
  })

  it('resolves .. and root-relative paths', () => {
    expect(html('![](../img/x.png)')).toContain('/raw/srv/docs/img/x.png')
    expect(html('![](/srv/other/y.png)')).toContain('/raw/srv/other/y.png')
  })

  it('replaces remote images with a placeholder and never emits their URL as src', () => {
    for (const src of ['https://example.com/x.png', 'http://example.com/x.png', '//example.com/x.png']) {
      const out = html(`![logo](${src})`)
      expect(out).not.toContain('<img')
      expect(out).not.toContain('src=')
      expect(out).toContain('md-img-blocked')
      expect(out).toContain('logo')
    }
  })

  it('blocks images that escape the node root', () => {
    const out = html('![x](../../../../../etc/passwd)')
    expect(out).not.toContain('<img')
    expect(out).toContain('md-img-blocked')
  })
})

describe('resolveRelativePath', () => {
  it('resolves against the file folder', () => {
    expect(resolveRelativePath('/a/b/c.md', 'd.png')).toBe('/a/b/d.png')
    expect(resolveRelativePath('/a/b/c.md', './x/../d.png')).toBe('/a/b/d.png')
    expect(resolveRelativePath('/a/b/c.md', '../d.png')).toBe('/a/d.png')
    expect(resolveRelativePath('/c.md', 'd.png')).toBe('/d.png')
  })
  it('refuses to leave the root and bad escapes', () => {
    expect(resolveRelativePath('/a/c.md', '../../x')).toBeNull()
    expect(resolveRelativePath('/a/c.md', '%E0%A4%A')).toBeNull()
    expect(resolveRelativePath('/a/c.md', '#frag')).toBeNull()
  })
})
