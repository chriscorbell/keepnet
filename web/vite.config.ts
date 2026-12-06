import react from '@vitejs/plugin-react'
import { existsSync, readdirSync, readFileSync, statSync, writeFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { dirname, join, resolve } from 'node:path'
import { gzipSync } from 'node:zlib'
import type { Plugin } from 'vite'
import { defineConfig } from 'vitest/config'

/**
 * pdf.js decodes JBIG2 and JPEG 2000 images with WebAssembly, which the app's CSP doesn't allow,
 * or with plain-JS fallbacks that its worker imports from `wasmUrl`. Serve those fallbacks (and
 * their licenses) at /pdfjs/wasm/ in dev and emit them there in the build.
 */
function pdfjsFallbacks(): Plugin {
  const dir = join(dirname(createRequire(import.meta.url).resolve('pdfjs-dist/package.json')), 'wasm')
  const files = [
    'jbig2_nowasm_fallback.js',
    'openjpeg_nowasm_fallback.js',
    'LICENSE_JBIG2',
    'LICENSE_OPENJPEG',
    'LICENSE_PDFJS_JBIG2',
    'LICENSE_PDFJS_OPENJPEG',
  ]
  return {
    name: 'keepnet-pdfjs-fallbacks',
    configureServer(server) {
      server.middlewares.use('/pdfjs/wasm/', (req, res, next) => {
        const name = (req.url ?? '').replace(/^\//, '').split('?')[0]
        if (!files.includes(name)) return next()
        res.setHeader('content-type', name.endsWith('.js') ? 'text/javascript' : 'text/plain')
        res.end(readFileSync(join(dir, name)))
      })
    },
    generateBundle() {
      for (const name of files) {
        this.emitFile({ type: 'asset', fileName: `pdfjs/wasm/${name}`, source: readFileSync(join(dir, name)) })
      }
    },
  }
}

/**
 * Writes a gzip copy (`file.js.gz`) next to every text file in the build, so the hub can send it as
 * is instead of compressing the 400 kB entry script on every cold load.
 */
function precompress(): Plugin {
  let outDir = ''
  const walk = (dir: string): string[] =>
    readdirSync(dir).flatMap((name) => {
      const full = join(dir, name)
      return statSync(full).isDirectory() ? walk(full) : [full]
    })
  return {
    name: 'keepnet-precompress',
    apply: 'build',
    configResolved(config) {
      outDir = resolve(config.root, config.build.outDir)
    },
    closeBundle(error) {
      // A failed build has its own error to report (and may have written nothing).
      if (error || !existsSync(outDir)) return
      for (const file of walk(outDir)) {
        if (!/\.(js|mjs|css|html|svg|json|txt|webmanifest)$/.test(file)) continue
        const data = readFileSync(file)
        if (data.length < 1024) continue
        writeFileSync(`${file}.gz`, gzipSync(data, { level: 9 }))
      }
    },
  }
}

const webPort = Number(process.env.KEEPNET_WEB_PORT ?? 47173)
const hubUrl = process.env.KEEPNET_HUB_URL ?? 'http://127.0.0.1:47340'

export default defineConfig({
  plugins: [react(), pdfjsFallbacks(), precompress()],
  server: {
    host: '127.0.0.1',
    port: webPort,
    strictPort: true,
    proxy: { '/api': { target: hubUrl, changeOrigin: false } },
  },
  preview: {
    host: '127.0.0.1',
    port: webPort,
    proxy: { '/api': { target: hubUrl, changeOrigin: false } },
  },
  build: {
    target: 'es2022',
    sourcemap: false,
    // The lazy pdf.js viewer chunk is about 650 kB; the initial JS budget is enforced by scripts/check-size.mjs.
    chunkSizeWarningLimit: 700,
  },
  test: {
    environment: 'jsdom',
    include: ['src/**/*.test.{ts,tsx}'],
    exclude: ['e2e/**', 'node_modules/**', 'dist/**'],
    restoreMocks: true,
  },
})
