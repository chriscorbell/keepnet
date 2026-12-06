import react from '@vitejs/plugin-react'
import { defineConfig } from 'vitest/config'

const webPort = Number(process.env.KEEPNET_WEB_PORT ?? 47173)
const hubUrl = process.env.KEEPNET_HUB_URL ?? 'http://127.0.0.1:47340'

export default defineConfig({
  plugins: [react()],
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
    chunkSizeWarningLimit: 400,
  },
  test: {
    environment: 'jsdom',
    include: ['src/**/*.test.{ts,tsx}'],
    exclude: ['e2e/**', 'node_modules/**', 'dist/**'],
    restoreMocks: true,
  },
})
