import { act, fireEvent, render, screen } from '@testing-library/react'
import { beforeAll, vi } from 'vitest'
import type { FileEntry, NodeSummary, PreviewCapabilities, PreviewInfo } from '../../proto/generated'
import { BrowserPage } from '../browser/BrowserPage'
import { entry, folder } from '../browser/testData'
import { FileOpsProvider } from '../fileops/FileOpsProvider'
import { NodesProvider } from '../nodes/nodes'
import { TransferProvider } from '../transfers/TransferProvider'

/** Shared setup for the quick look tests: a mocked hub serving one folder of four entries. */

/** jsdom has no layout: give every element a box so the virtualizer has a viewport. */
export function installLayoutBox() {
  beforeAll(() => {
    for (const [prop, value] of [
      ['clientHeight', 600],
      ['clientWidth', 800],
      ['offsetHeight', 600],
      ['offsetWidth', 800],
    ] as const) {
      Object.defineProperty(HTMLElement.prototype, prop, { configurable: true, get: () => value })
    }
  })
}

export const json = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })

const node: NodeSummary = {
  id: 'id-a',
  name: 'node-a',
  online: true,
  last_seen_ms: Date.now(),
  os: 'linux',
  arch: 'x86_64',
  hostname: 'host',
  agent_version: '0.1.0',
  enrolled_at_ms: 0,
  revoked: false,
  volumes: [],
  writable: true,
  read_only_paths: [],
  transfers: true,
  home_path: null,
  start_path: null,
  places: [],
}

export const caps: PreviewCapabilities = {
  tools: [],
  enabled: ['image_thumbnails'],
  disabled: [],
  hw_accel: 'none',
  thumbnail_extensions: ['png'],
  thumbnail_px: 320,
  text_chunk_bytes: 524288,
  text_edit_max_bytes: 2097152,
}

export const files: FileEntry[] = [
  folder('docs', {}, '/data'),
  entry('a.png', { size: 10, category: 'image', mtime_ms: 5 }, '/data'),
  entry('b.txt', { size: 2048, category: 'document' }, '/data'),
  entry('c.pdf', { size: 4096, category: 'document' }, '/data'),
]

const KINDS: Record<string, PreviewInfo['kind']> = { 'a.png': 'image', 'b.txt': 'text', 'c.pdf': 'pdf' }

export interface Hub {
  infoRequests: { path: string; signal: AbortSignal | undefined }[]
  other: string[]
}

export function mockHub(over: (path: string) => Partial<PreviewInfo> | null = () => ({})): Hub {
  const hub: Hub = { infoRequests: [], other: [] }
  vi.stubGlobal(
    'fetch',
    vi.fn(async (url: string, init?: RequestInit) => {
      const u = String(url)
      if (u.startsWith('/api/v1/nodes?') || u === '/api/v1/nodes') return json(200, { nodes: [node] })
      if (u.includes('/list?')) return json(200, { node: 'node-a', path: '/data', entries: files, cached: false })
      if (u === '/api/v1/previews/capabilities') return json(200, caps)
      if (u === '/api/v1/recent') return new Response(null, { status: 204 })
      if (u === '/api/v1/pins') return json(200, { pins: [] })
      if (u === '/api/v1/transfers') return json(200, { jobs: [] })
      if (u.includes('/preview/info?')) {
        const path = decodeURIComponent(u.split('path=')[1]!)
        hub.infoRequests.push({ path, signal: init?.signal ?? undefined })
        const entryOf = files.find((f) => f.path === path)!
        const extra = over(path)
        if (extra === null) return json(404, { error: { code: 'not_found', message: 'gone' } })
        return json(200, { node: 'node-a', entry: entryOf, kind: KINDS[entryOf.name] ?? 'none', thumbnail: false, ...extra })
      }
      hub.other.push(u)
      return json(404, { error: { code: 'not_found', message: 'nope' } })
    }),
  )
  return hub
}

export const mount = () =>
  render(
    <NodesProvider>
      <TransferProvider>
        <FileOpsProvider>
          <BrowserPage node="node-a" path="/data" />
        </FileOpsProvider>
      </TransferProvider>
    </NodesProvider>,
  )

export const press = (key: string, init: KeyboardEventInit = {}, target: Element = document.body) =>
  act(() => void fireEvent.keyDown(target, { key, ...init }))
export const selected = () =>
  screen
    .getAllByTestId('file-row')
    .filter((r) => r.getAttribute('aria-selected') === 'true')
    .map((r) => r.getAttribute('data-path'))
export const quickName = () => screen.queryByTestId('quicklook-name')?.textContent ?? null

