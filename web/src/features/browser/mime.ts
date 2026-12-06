const TYPES = new Map<string, string>(Object.entries({
  txt: 'text/plain',
  md: 'text/markdown',
  csv: 'text/csv',
  json: 'application/json',
  pdf: 'application/pdf',
  zip: 'application/zip',
  gz: 'application/gzip',
  tar: 'application/x-tar',
  '7z': 'application/x-7z-compressed',
  doc: 'application/msword',
  docx: 'application/vnd.openxmlformats-officedocument.wordprocessingml.document',
  xls: 'application/vnd.ms-excel',
  xlsx: 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet',
  ppt: 'application/vnd.ms-powerpoint',
  pptx: 'application/vnd.openxmlformats-officedocument.presentationml.presentation',
  png: 'image/png',
  jpg: 'image/jpeg',
  jpeg: 'image/jpeg',
  gif: 'image/gif',
  webp: 'image/webp',
  avif: 'image/avif',
  svg: 'image/svg+xml',
  heic: 'image/heic',
  mp3: 'audio/mpeg',
  m4a: 'audio/mp4',
  flac: 'audio/flac',
  wav: 'audio/wav',
  ogg: 'audio/ogg',
  mp4: 'video/mp4',
  m4v: 'video/mp4',
  mkv: 'video/x-matroska',
  webm: 'video/webm',
  mov: 'video/quicktime',
  avi: 'video/x-msvideo',
}))

/** A MIME type from the file name's extension, or `application/octet-stream`. */
export function mimeFromName(name: string): string {
  const dot = name.lastIndexOf('.')
  if (dot <= 0) return 'application/octet-stream'
  return TYPES.get(name.slice(dot + 1).toLowerCase()) ?? 'application/octet-stream'
}

/**
 * Extensions of types the hub always serves as a download, never inline: the ones that can carry
 * script when a browser renders them (HTML, XML flavors, SVG, JavaScript). This mirrors
 * `is_script_capable` in the hub's download route; anything missing here only costs an Open that
 * saves the file instead of showing it.
 */
const SCRIPT_CAPABLE = new Set([
  'html', 'htm', 'xhtml', 'xht', 'shtml', 'xml', 'xsl', 'xslt', 'xsd', 'svg', 'svgz', 'js', 'mjs', 'cjs',
  'rss', 'atom', 'rdf', 'mathml', 'kml', 'gpx', 'dtd',
])

/** True when opening this file in a tab would only download it. */
export function forcesDownload(name: string): boolean {
  const dot = name.lastIndexOf('.')
  return dot > 0 && SCRIPT_CAPABLE.has(name.slice(dot + 1).toLowerCase())
}
