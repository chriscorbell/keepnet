import { vi } from 'vitest'
import type { NodeSummary, SearchHit, SearchResponse } from '../../proto/generated'
import { entry } from '../browser/testData'

export const json = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })

export function node(name: string, online = true): NodeSummary {
  return {
    id: `id-${name}`,
    name,
    online,
    last_seen_ms: null,
    os: 'linux',
    arch: 'x86_64',
    hostname: name,
    agent_version: '0.1.0',
    enrolled_at_ms: 0,
    revoked: false,
    volumes: [],
    writable: online,
    read_only_paths: [],
    transfers: true,
    home_path: null,
    start_path: null,
    places: [],
  }
}

export function hit(nodeName: string, name: string, over: Partial<SearchHit> = {}, dir = '/docs'): SearchHit {
  return {
    node: nodeName,
    online: true,
    matched: 'substring',
    entry: entry(name, { size: 2048, mtime_ms: Date.now() - 3600_000, category: 'document' }, dir),
    ...over,
  }
}

export function response(q: string, hits: SearchHit[], over: Partial<SearchResponse> = {}): SearchResponse {
  return { q, hits, truncated: false, took_ms: 3, ...over }
}

export interface Pending {
  url: URL
  signal: AbortSignal | null | undefined
  resolve: (r: SearchResponse) => void
  reject: (status: number, message: string) => void
}

/** Mocks fetch: `/nodes` answers at once, every search waits for the test to answer it. */
export function mockHub(nodes: NodeSummary[] = [node('node-a'), node('node-b')]) {
  const searches: Pending[] = []
  const fetchMock = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
    const url = new URL(String(input), 'http://hub.example.lan')
    if (url.pathname === '/api/v1/nodes') return Promise.resolve(json(200, { nodes }))
    if (url.pathname === '/api/v1/search') {
      return new Promise<Response>((resolve) => {
        searches.push({
          url,
          signal: init?.signal,
          resolve: (r) => resolve(json(200, r)),
          reject: (status, message) => resolve(json(status, { error: { code: 'internal', message } })),
        })
      })
    }
    return Promise.resolve(json(404, { error: { code: 'not_found', message: 'nope' } }))
  })
  vi.stubGlobal('fetch', fetchMock)
  return { fetchMock, searches }
}
