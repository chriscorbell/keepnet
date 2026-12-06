import DOMPurify from 'dompurify'
import { Marked } from 'marked'
import { rawHref } from '../../../../api/urls'
import { parentPath } from '../../../../app/paths'

/** Only the first 2 MiB of a Markdown file is rendered; the rest is available as Source. */
export const MAX_RENDER_BYTES = 2 * 1024 * 1024

export interface RenderContext {
  /** Node the file lives on; relative links and images resolve on the same node. */
  node: string
  /** Wire path of the Markdown file itself. */
  filePath: string
}

const ALLOWED_TAGS = [
  'a', 'abbr', 'b', 'blockquote', 'br', 'caption', 'code', 'dd', 'del', 'details', 'div', 'dl', 'dt',
  'em', 'h1', 'h2', 'h3', 'h4', 'h5', 'h6', 'hr', 'i', 'img', 'ins', 'kbd', 'li', 'mark', 'ol', 'p',
  'pre', 'q', 's', 'samp', 'small', 'span', 'strong', 'sub', 'summary', 'sup', 'table', 'tbody', 'td',
  'tfoot', 'th', 'thead', 'tr', 'u', 'ul',
]
const ALLOWED_ATTR = ['href', 'src', 'alt', 'title', 'align', 'colspan', 'rowspan', 'start', 'open']
const FORBID_TAGS = [
  'script', 'style', 'iframe', 'frame', 'frameset', 'object', 'embed', 'applet', 'form', 'input',
  'button', 'textarea', 'select', 'option', 'svg', 'math', 'link', 'meta', 'base', 'template',
  'audio', 'video', 'source', 'track', 'canvas', 'noscript',
]
const FORBID_ATTR = ['style', 'srcset', 'action', 'formaction', 'xlink:href', 'ping', 'background']
/** Schemes a link may carry. Everything else (javascript:, vbscript:, data:, ...) is dropped. */
const ALLOWED_URI = /^(?:(?:https?|mailto|tel):|[^a-z]|[a-z0-9+.-]+(?:[^a-z0-9+.:-]|$))/i
const DATA_IMAGE = /^data:image\/(?:png|jpe?g|gif|webp|avif|bmp);base64,[a-z0-9+/=\s]*$/i
const HAS_SCHEME = /^[a-z][a-z0-9+.-]*:/i

const marked = new Marked({
  gfm: true,
  breaks: false,
  async: false,
  renderer: {
    // Task-list checkboxes would be <input> elements; show plain glyphs instead.
    checkbox({ checked }) {
      return checked ? '☑ ' : '☐ '
    },
  },
})

const purify = DOMPurify(window)

/** Resolves a link/image path against the Markdown file's folder. Null if it leaves the root. */
export function resolveRelativePath(filePath: string, href: string): string | null {
  const bare = href.split('#')[0]!.split('?')[0]!
  let decoded: string
  try {
    decoded = decodeURIComponent(bare)
  } catch {
    return null
  }
  if (decoded === '') return null
  const base = decoded.startsWith('/') ? [] : parentPath(filePath).split('/').filter(Boolean)
  for (const seg of decoded.split('/')) {
    if (seg === '' || seg === '.') continue
    if (seg === '..') {
      if (base.length === 0) return null
      base.pop()
      continue
    }
    base.push(seg)
  }
  return '/' + base.join('/')
}

function placeholder(doc: Document, label: string, title: string): HTMLElement {
  const span = doc.createElement('span')
  span.className = 'md-img-blocked'
  span.title = title
  span.textContent = label
  return span
}

function hostOf(src: string): string {
  try {
    return new URL(src, 'https://x.invalid').host
  } catch {
    return 'unknown host'
  }
}

function fixImage(img: HTMLImageElement, ctx: RenderContext): void {
  const doc = img.ownerDocument
  const src = (img.getAttribute('src') ?? '').trim()
  const alt = img.getAttribute('alt') ?? ''
  const replace = (label: string, title: string) => img.replaceWith(placeholder(doc, label, title))
  if (src === '') return replace(alt || 'image', 'Image has no source')
  if (/^data:/i.test(src)) {
    if (DATA_IMAGE.test(src)) return
    return replace(alt || 'image', 'This kind of data URL is not shown')
  }
  if (HAS_SCHEME.test(src) || src.startsWith('//')) {
    return replace(
      alt ? `${alt} (remote image)` : 'remote image',
      `Remote images are not loaded (${hostOf(src)})`,
    )
  }
  const resolved = resolveRelativePath(ctx.filePath, src)
  if (!resolved) return replace(alt || 'image', 'This image path points outside the node')
  img.setAttribute('src', rawHref(ctx.node, resolved))
  img.setAttribute('loading', 'lazy')
  img.setAttribute('decoding', 'async')
  img.removeAttribute('srcset')
}

function fixLink(a: HTMLAnchorElement, ctx: RenderContext): void {
  const href = (a.getAttribute('href') ?? '').trim()
  if (href === '' || href.startsWith('#')) {
    a.removeAttribute('href') // an in-page anchor would navigate the app itself
    return
  }
  if (href.startsWith('//')) {
    a.setAttribute('href', `https:${href}`)
  } else if (!HAS_SCHEME.test(href)) {
    const resolved = resolveRelativePath(ctx.filePath, href)
    if (!resolved) {
      a.removeAttribute('href')
      return
    }
    a.setAttribute('href', rawHref(ctx.node, resolved))
  }
  a.setAttribute('target', '_blank')
  a.setAttribute('rel', 'noopener noreferrer')
}

/**
 * Markdown → sanitized DOM. The result is a detached fragment: append it, don't re-parse it.
 * Raw HTML inside the Markdown is allowed only as far as the allowlist above permits.
 */
export function renderMarkdown(source: string, ctx: RenderContext): DocumentFragment {
  const html = marked.parse(source) as string
  const sanitized = purify.sanitize(html, {
    ALLOWED_TAGS,
    ALLOWED_ATTR,
    FORBID_TAGS,
    FORBID_ATTR,
    ALLOWED_URI_REGEXP: ALLOWED_URI,
    ALLOW_DATA_ATTR: false,
    ALLOW_ARIA_ATTR: false,
    ALLOW_UNKNOWN_PROTOCOLS: false,
    SANITIZE_NAMED_PROPS: true,
    RETURN_DOM_FRAGMENT: true,
  })
  const clean = sanitized ?? document.createDocumentFragment()
  // `clean` is already safe; the passes below only tighten attributes or swap in our own nodes.
  for (const img of Array.from(clean.querySelectorAll('img'))) fixImage(img, ctx)
  for (const a of Array.from(clean.querySelectorAll('a'))) fixLink(a, ctx)
  return clean
}

/** Serializes a fragment, for tests. */
export function fragmentToHtml(fragment: DocumentFragment): string {
  const div = fragment.ownerDocument.createElement('div')
  div.append(fragment.cloneNode(true))
  return div.innerHTML
}
