import { GlobalWorkerOptions } from 'pdfjs-dist'
import workerUrl from 'pdfjs-dist/build/pdf.worker.min.mjs?url'

/**
 * pdf.js setup that works under the app's CSP (`default-src 'self'`, no `unsafe-eval`, no
 * `wasm-unsafe-eval`):
 *
 * - the worker is a same-origin asset emitted by Vite;
 * - character maps and the standard fonts are emitted as hashed assets too, and fetched
 *   on the main thread through {@link BinaryDataFactory} (so no directory URL is needed);
 * - WebAssembly stays off (`useWasm: false`), and pdf.js falls back to its JS decoders.
 */
export function configurePdfJs(): void {
  GlobalWorkerOptions.workerSrc = workerUrl
}

const cmapLoaders = import.meta.glob('/node_modules/pdfjs-dist/cmaps/*.bcmap', {
  query: '?url&no-inline',
  import: 'default',
}) as Record<string, () => Promise<string>>

const fontLoaders = import.meta.glob('/node_modules/pdfjs-dist/standard_fonts/*.{pfb,ttf}', {
  query: '?url&no-inline',
  import: 'default',
}) as Record<string, () => Promise<string>>

type Kind = 'cMapUrl' | 'standardFontDataUrl' | 'wasmUrl'

/** Serves pdf.js's cmaps and standard fonts from bundled assets. Passed as `BinaryDataFactory`. */
export class BinaryDataFactory {
  async fetch({ kind, filename }: { kind: Kind; filename: string }): Promise<Uint8Array> {
    const dir = kind === 'cMapUrl' ? 'cmaps' : kind === 'standardFontDataUrl' ? 'standard_fonts' : null
    const table = kind === 'cMapUrl' ? cmapLoaders : fontLoaders
    const load = dir ? table[`/node_modules/pdfjs-dist/${dir}/${filename}`] : undefined
    if (!load) throw new Error(`pdf.js asked for ${kind} data "${filename}", which isn't bundled`)
    const res = await window.fetch(await load(), { credentials: 'same-origin' })
    if (!res.ok) throw new Error(`Couldn't load ${filename} (${res.status})`)
    return new Uint8Array(await res.arrayBuffer())
  }
}

/**
 * Directory the JS fallbacks for the JBIG2 and JPEG 2000 decoders load from. They are
 * `import()`ed by the worker, so they need a real script URL (blob: scripts are blocked).
 */
export const PDFJS_FALLBACK_URL = new URL('/pdfjs/wasm/', window.location.href).href
