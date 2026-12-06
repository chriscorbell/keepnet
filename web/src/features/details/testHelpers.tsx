import { vi } from 'vitest'
import type { AuditEntry, DetailsResponse, EntryDetails, FileEntry, NodeSummary, PreviewInfo } from '../../proto/generated'

export const json = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })

export const node: NodeSummary = {
  id: 'id-a',
  name: 'node-a',
  online: true,
  last_seen_ms: 0,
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

export const file = (name: string, over: Partial<FileEntry> = {}, dir = '/srv/data'): FileEntry => ({
  name,
  path: `${dir}/${name}`,
  kind: 'file',
  category: 'document',
  size: 2048,
  mtime_ms: 1_700_000_000_000,
  ...over,
})

export const dir = (name: string, over: Partial<FileEntry> = {}, parent = '/srv/data'): FileEntry =>
  file(name, { kind: 'dir', category: 'folder', size: 0, ...over }, parent)

export const auditRow = (id: number, over: Partial<AuditEntry> = {}): AuditEntry => ({
  id,
  at_ms: 1_700_000_000_000 + id * 1000,
  actor: 'owner',
  action: 'file.rename',
  target: 'node-a:/srv/data/report.txt',
  result: 'ok',
  detail: '',
  ...over,
})

export interface Hub {
  /** Every URL fetched, in order. */
  urls: string[]
  signals: Map<string, AbortSignal | undefined>
  details: (path: string) => DetailsResponse | Response | Promise<DetailsResponse | Response>
  audit: (url: URL) => { entries: AuditEntry[] } | Response | Promise<Response>
  info: (path: string) => PreviewInfo | Response
}

/** A mocked hub: details, audit, preview info and preview capabilities. */
export function installHub(overrides: Partial<Hub> = {}): Hub {
  const hub: Hub = {
    urls: [],
    signals: new Map(),
    details: (path) => ({
      node: 'node-a',
      entry: file(path.split('/').pop()!, { path }),
      details: { owner: 'alice', group: 'staff', mode: 0o644, created_ms: 1_690_000_000_000 } satisfies EntryDetails,
      cached: false,
    }),
    audit: () => ({ entries: [] }),
    info: (path) => ({ node: 'node-a', entry: file('x', { path }), kind: 'none', thumbnail: false }),
    ...overrides,
  }
  vi.stubGlobal(
    'fetch',
    vi.fn(async (input: string, init?: RequestInit) => {
      const url = String(input)
      hub.urls.push(url)
      hub.signals.set(url, init?.signal ?? undefined)
      const u = new URL(url, 'http://hub.test')
      const wrap = (v: unknown) => (v instanceof Response ? v : json(200, v))
      if (u.pathname.endsWith('/details')) return wrap(await hub.details(u.searchParams.get('path')!))
      if (u.pathname === '/api/v1/audit') return wrap(await hub.audit(u))
      if (u.pathname.endsWith('/preview/info')) return wrap(hub.info(u.searchParams.get('path')!))
      if (u.pathname === '/api/v1/previews/capabilities') {
        return json(200, { tools: [], enabled: [], disabled: [], hw_accel: 'none', thumbnail_extensions: [], thumbnail_px: 320, text_chunk_bytes: 1, text_edit_max_bytes: 1 })
      }
      return json(404, { error: { code: 'not_found', message: 'no' } })
    }),
  )
  return hub
}

export const detailsUrls = (hub: Hub) => hub.urls.filter((u) => u.includes('/details'))
