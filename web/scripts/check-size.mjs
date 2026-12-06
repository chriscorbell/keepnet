// Sums the gzip size of the JavaScript that dist/index.html loads up front
// (the entry module script plus modulepreload links) and fails above the limit.
import { existsSync, readFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { gzipSync } from 'node:zlib'

const LIMIT_BYTES = 300 * 1024
const dist = join(dirname(fileURLToPath(import.meta.url)), '..', 'dist')

let html
try {
  html = readFileSync(join(dist, 'index.html'), 'utf8')
} catch {
  console.error('dist/index.html not found. Run `pnpm build` first.')
  process.exit(1)
}

const files = new Set()
const tags = html.match(/<(script|link)\b[^>]*>/gi) ?? []
for (const tag of tags) {
  const isModuleScript = /^<script\b/i.test(tag) && /\btype\s*=\s*["']?module/i.test(tag)
  const isPreload = /^<link\b/i.test(tag) && /\brel\s*=\s*["']?modulepreload/i.test(tag)
  if (!isModuleScript && !isPreload) continue
  const attr = isModuleScript ? 'src' : 'href'
  const m = tag.match(new RegExp(`\\b${attr}\\s*=\\s*["']([^"']+)["']`, 'i'))
  if (m?.[1]) files.add(m[1])
}

if (files.size === 0) {
  console.error('No initial scripts found in dist/index.html')
  process.exit(1)
}

let total = 0
const unpacked = []
for (const file of [...files].sort()) {
  const rel = file.replace(/^\//, '')
  const gz = gzipSync(readFileSync(join(dist, rel)), { level: 9 }).length
  total += gz
  // The build writes <file>.gz next to each script (see vite.config.ts) and the hub sends it as is.
  if (!existsSync(join(dist, `${rel}.gz`))) unpacked.push(rel)
  console.log(`${(gz / 1024).toFixed(1).padStart(7)} KiB  ${rel}`)
}
console.log(`${(total / 1024).toFixed(1).padStart(7)} KiB  initial JS total (gzip), limit ${LIMIT_BYTES / 1024} KiB`)
if (unpacked.length > 0) {
  console.error(`No precompressed .gz next to: ${unpacked.join(', ')} (the precompress plugin in vite.config.ts).`)
  process.exit(1)
}
if (total > LIMIT_BYTES) {
  console.error('Initial JS is over the size limit.')
  process.exit(1)
}
