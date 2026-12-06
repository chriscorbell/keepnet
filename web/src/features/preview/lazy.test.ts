/// <reference types="node" />
import { existsSync, readFileSync } from 'node:fs'
import { dirname, join, relative, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { describe, expect, it } from 'vitest'

// The app's entry chunk must not carry the heavy viewers. Two checks: the static import graph from
// the entry point (always runs), and, when `pnpm build` has run, the built entry chunk itself.

const web = resolve(dirname(fileURLToPath(import.meta.url)), '../../..')
const src = join(web, 'src')
const HEAVY_PACKAGES = /^(pdfjs-dist|@codemirror\/|@lezer\/|marked$|dompurify$)/
const HEAVY_MODULES = /[\\/]features[\\/]preview[\\/]viewers[\\/](pdf|text|markdown)[\\/]/

/** Static imports and re-exports (not `import()` and not type-only imports). */
function staticSpecifiers(code: string): string[] {
  const out: string[] = []
  const stripped = code.replace(/\/\*[\s\S]*?\*\//g, '').replace(/^\s*\/\/.*$/gm, '')
  const re = /(?:^|[\n;])\s*(?:import|export)\s+(?!type\b)(?:[^'"`;]*?\sfrom\s+)?['"]([^'"]+)['"]/g
  for (let m = re.exec(stripped); m; m = re.exec(stripped)) out.push(m[1]!)
  return out
}

function resolveLocal(from: string, spec: string): string | null {
  const base = resolve(dirname(from), spec)
  for (const candidate of [base, `${base}.ts`, `${base}.tsx`, join(base, 'index.ts'), join(base, 'index.tsx')]) {
    if (/\.(ts|tsx)$/.test(candidate) && existsSync(candidate)) return candidate
  }
  return null
}

function entryGraph(): { files: Set<string>; packages: Set<string> } {
  const files = new Set<string>()
  const packages = new Set<string>()
  const queue = [join(src, 'main.tsx')]
  while (queue.length > 0) {
    const file = queue.pop()!
    if (files.has(file)) continue
    files.add(file)
    for (const spec of staticSpecifiers(readFileSync(file, 'utf8'))) {
      if (spec.startsWith('.')) {
        const local = resolveLocal(file, spec)
        if (local) queue.push(local)
      } else {
        packages.add(spec)
      }
    }
  }
  return { files, packages }
}

describe('heavy viewers stay out of the initial bundle', () => {
  it('the static import graph from main.tsx never reaches a heavy viewer or its libraries', () => {
    const { files, packages } = entryGraph()
    expect(files.size).toBeGreaterThan(20) // the walk really covered the app
    const heavyFiles = [...files].filter((f) => HEAVY_MODULES.test(f)).map((f) => relative(src, f))
    const heavyPackages = [...packages].filter((p) => HEAVY_PACKAGES.test(p))
    expect(heavyFiles).toEqual([])
    expect(heavyPackages).toEqual([])
    // Quick look itself is in the graph (it ships in the entry chunk) and the viewers are reached only lazily.
    expect([...files].some((f) => f.endsWith(join('preview', 'QuickLook.tsx')))).toBe(true)
    expect([...files].some((f) => f.endsWith(join('preview', 'lazyViewers.ts')))).toBe(true)
  })

  it('every heavy viewer is loaded with import(), in lazyViewers.ts only', () => {
    const lazy = readFileSync(join(src, 'features/preview/lazyViewers.ts'), 'utf8')
    for (const name of ['pdf/PdfViewer', 'text/TextViewer', 'markdown/MarkdownViewer']) {
      expect(lazy).toContain(`import('./viewers/${name}')`)
    }
  })

  const dist = join(web, 'dist')
  const built = existsSync(join(dist, 'index.html'))
  it.skipIf(!built)('the built entry chunk and its preloads contain none of the heavy libraries', () => {
    const html = readFileSync(join(dist, 'index.html'), 'utf8')
    const files = new Set<string>()
    for (const tag of html.match(/<(script|link)\b[^>]*>/gi) ?? []) {
      const isScript = /^<script\b/i.test(tag) && /type\s*=\s*["']?module/i.test(tag)
      const isPreload = /^<link\b/i.test(tag) && /rel\s*=\s*["']?modulepreload/i.test(tag)
      if (!isScript && !isPreload) continue
      const m = tag.match(new RegExp(`${isScript ? 'src' : 'href'}\\s*=\\s*["']([^"']+)["']`, 'i'))
      if (m?.[1]) files.add(m[1].replace(/^\//, ''))
    }
    expect(files.size).toBeGreaterThan(0)
    // Strings only these libraries contain (checked against the lazy chunks after a build).
    const markers = ['DOMPurify', 'markedjs', 'cm-editor', 'PDFWorker', 'getDocument']
    for (const file of files) {
      const code = readFileSync(join(dist, file), 'utf8')
      for (const marker of markers) expect(code.includes(marker), `${file} contains ${marker}`).toBe(false)
    }
  })
})
