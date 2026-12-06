import { parentPath } from '../app/paths'
import { ROUTES } from '../proto/generated'

/** Sub-delimiters that are safe (and much easier to read) unescaped inside a path segment. */
const READABLE = /%(3A|40|24|26|2B|2C|3B|3D)/gi

/** Percent-encodes one path segment, leaving `: @ $ & + , ; =` readable. */
export function encodeSegment(segment: string): string {
  return encodeURIComponent(segment).replace(READABLE, (_, hex: string) =>
    String.fromCharCode(Number.parseInt(hex, 16)),
  )
}

function decodeSegment(segment: string): string {
  try {
    return decodeURIComponent(segment)
  } catch {
    return segment
  }
}

/** Encodes a wire path (`/home/me/a b`) for use in a URL path. The root stays `/`. */
export function encodePath(wirePath: string): string {
  const segments = wirePath.split('/').filter(Boolean)
  return segments.length === 0 ? '/' : '/' + segments.map(encodeSegment).join('/')
}

/**
 * Turns the (still percent-encoded) path part of a URL back into a canonical wire
 * path. Empty and `.` segments are dropped and `..` pops one level.
 */
export function decodePath(urlPath: string): string {
  const out: string[] = []
  for (const raw of urlPath.split('/')) {
    if (raw === '') continue
    const segment = decodeSegment(raw)
    if (segment === '.') continue
    if (segment === '..') {
      out.pop()
      continue
    }
    out.push(segment)
  }
  return '/' + out.join('/')
}

/** App URL for browsing a folder: `/n/<node>/<path>`. */
export function browseHref(node: string, wirePath: string): string {
  return `/n/${encodeURIComponent(node)}${encodePath(wirePath)}`
}

/** A file's folder, with the hint (`?open=<path>`) that has the folder view select it and open it in the viewer. */
export function openFileHref(node: string, filePath: string): string {
  return `${browseHref(node, parentPath(filePath))}?open=${encodeURIComponent(filePath)}`
}

function fill(template: string, params: Record<string, string>): string {
  let out = template
  for (const [key, value] of Object.entries(params)) {
    // Function replacers: a string replacement would interpret `$$`, `$&`, `$'` in values.
    out = out.replace(`{${key}}`, () => value).replace(`{*${key}}`, () => value)
  }
  return out
}

/** Hub URL (relative) of a file's bytes. */
export function rawHref(node: string, wirePath: string, opts: { download?: boolean } = {}): string {
  const base = fill(ROUTES.nodeRaw, {
    node: encodeURIComponent(node),
    path: encodePath(wirePath).replace(/^\//, ''),
  })
  return opts.download ? `${base}?download=1` : base
}

/** Cache-busting version for converted and thumbnail URLs: changes when the file does. */
export function versionParam(entry: { size: number; mtime_ms?: number }): string {
  return `${entry.size}-${entry.mtime_ms ?? 0}`
}

function pathRoute(template: string, node: string, wirePath: string): string {
  return fill(template, { node: encodeURIComponent(node), path: encodePath(wirePath).replace(/^\//, '') })
}

/** Hub URL of a file's thumbnail. The `v` value lets the hub and the browser cache it for good. */
export function thumbHref(node: string, entry: { path: string; size: number; mtime_ms?: number }): string {
  return `${pathRoute(ROUTES.nodeThumb, node, entry.path)}?v=${versionParam(entry)}`
}

/** Hub URL of the converted WebP of a HEIC, RAW, TIFF or PSD image. */
export function previewImageHref(node: string, entry: { path: string; size: number; mtime_ms?: number }): string {
  return `${pathRoute(ROUTES.nodePreviewImage, node, entry.path)}?v=${versionParam(entry)}`
}

/** Hub URL of the PDF a Word, Excel or PowerPoint file converts to. */
export function previewPdfHref(node: string, entry: { path: string; size: number; mtime_ms?: number }): string {
  return `${pathRoute(ROUTES.nodePreviewPdf, node, entry.path)}?v=${versionParam(entry)}`
}

/** Hub URL of a video or audio transcode that starts `startSeconds` into the file. */
export function previewStreamHref(node: string, wirePath: string, startSeconds = 0): string {
  const base = pathRoute(ROUTES.nodePreviewStream, node, wirePath)
  return startSeconds > 0 ? `${base}?start=${Number(startSeconds.toFixed(3))}` : `${base}?start=0`
}

/** Hub URL of the HLS playlist for a video or audio file; its segments are relative to it. */
export function previewHlsHref(node: string, wirePath: string, entry: { size: number; mtime_ms?: number }): string {
  return `${pathRoute(ROUTES.nodePreviewHls, node, wirePath)}?v=${versionParam(entry)}`
}

/** Hub URL of a file's preview info. */
export function previewInfoHref(node: string, wirePath: string): string {
  return `${fill(ROUTES.nodePreviewInfo, { node: encodeURIComponent(node) })}?path=${encodeURIComponent(wirePath)}`
}

/** Hub URL (relative) of a streamed zip of the given files and folders. */
export function zipHref(node: string, wirePaths: readonly string[], name?: string): string {
  const base = fill(ROUTES.nodeZip, { node: encodeURIComponent(node) })
  const query = wirePaths.map((p) => `path=${encodeURIComponent(p)}`)
  if (name) query.push(`name=${encodeURIComponent(name)}`)
  return `${base}?${query.join('&')}`
}

export function listHref(node: string, wirePath: string): string {
  return `${fill(ROUTES.nodeList, { node: encodeURIComponent(node) })}?path=${encodeURIComponent(wirePath)}`
}

/** Resolves a relative URL against an origin (default: the current page's). */
export function absoluteUrl(href: string, origin: string = window.location.origin): string {
  return new URL(href, origin).href
}
