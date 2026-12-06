import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { AgentIndexStatus, IndexSettingsView, IndexStatusList, NodeIndexStatus } from '../../proto/generated'
import { IndexingSection } from './IndexingSection'
import { parsePatterns } from './IgnoreEditor'
import { formatSpan, formatWhen } from './time'

const NOW = Date.UTC(2026, 5, 1, 12, 0, 0)

const json = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })

const agent = (over: Partial<AgentIndexStatus> = {}): AgentIndexStatus => ({
  phase: 'watching',
  roots: ['/'],
  excluded: [],
  network_mounts: [],
  watched_dirs: 1200,
  unwatched_dirs: 0,
  errors: [],
  ...over,
})

const nodeStatus = (name: string, over: Partial<NodeIndexStatus> = {}): NodeIndexStatus => ({
  node_id: `id-${name}`,
  node: name,
  online: true,
  supported: true,
  entries: 4321,
  last_update_ms: NOW - 120_000,
  agent: agent(),
  ...over,
})

const DEFAULTS = ['node_modules/', '.git/', '.DS_Store']

interface Hub {
  status: IndexStatusList
  settings: IndexSettingsView
  calls: { method: string; url: string; body?: unknown; csrf: string | null }[]
  /** Answers the next PUT/POST with this response instead of the default. */
  reply?: (url: string, method: string) => Response | undefined
}

function mockHub(over: Partial<Hub> = {}): Hub {
  const hub: Hub = {
    status: { nodes: [nodeStatus('node-a'), nodeStatus('node-b')] },
    settings: {
      ignore: ['node_modules/', '# scratch', '/srv/scratch'],
      default_ignore: DEFAULTS,
      nodes: [
        { node_id: 'id-node-a', node: 'node-a', network_mounts: [] },
        { node_id: 'id-node-b', node: 'node-b', network_mounts: [] },
      ],
    },
    calls: [],
    ...over,
  }
  vi.stubGlobal(
    'fetch',
    vi.fn(async (url: string, init?: RequestInit) => {
      const method = init?.method ?? 'GET'
      const headers = (init?.headers ?? {}) as Record<string, string>
      const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as unknown) : undefined
      hub.calls.push({ method, url, body, csrf: headers['x-keepnet-csrf'] ?? null })
      const custom = hub.reply?.(url, method)
      if (custom) return custom
      if (method === 'GET' && url === '/api/v1/index/status') return json(200, hub.status)
      if (method === 'GET' && url === '/api/v1/index/settings') return json(200, hub.settings)
      if (method === 'PUT' && url === '/api/v1/index/settings/ignore') {
        hub.settings = { ...hub.settings, ignore: (body as { ignore: string[] }).ignore }
        return json(200, hub.settings)
      }
      const mounts = /^\/api\/v1\/index\/nodes\/([^/]+)\/network-mounts$/.exec(url)
      if (method === 'PUT' && mounts) {
        const enabled = (body as { enabled: string[] }).enabled
        hub.settings = {
          ...hub.settings,
          nodes: hub.settings.nodes.map((n) =>
            n.node_id === decodeURIComponent(mounts[1]!)
              ? { ...n, network_mounts: n.network_mounts.map((m) => ({ ...m, enabled: enabled.includes(m.mount_point) })) }
              : n,
          ),
        }
        return json(200, hub.settings)
      }
      if (method === 'POST' && /^\/api\/v1\/index\/nodes\/[^/]+\/rescan$/.test(url)) return new Response(null, { status: 204 })
      return json(404, { error: { code: 'not_found', message: 'nope' } })
    }),
  )
  return hub
}

const puts = (hub: Hub) => hub.calls.filter((c) => c.method !== 'GET')
const card = (name: string) => {
  const el = document.querySelector<HTMLElement>(`[data-testid="index-node"][data-node="${name}"]`)
  if (!el) throw new Error(`no card for ${name}`)
  return el
}
const poll = () => act(() => void document.dispatchEvent(new Event('visibilitychange')))

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date'], now: NOW })
})
afterEach(() => {
  cleanup()
  vi.useRealTimers()
  vi.unstubAllGlobals()
})

async function mount(hub = mockHub()) {
  render(<IndexingSection />)
  await screen.findAllByTestId('index-node')
  return hub
}

describe('indexing status', () => {
  it('shows a watching node with counts and times', async () => {
    await mount(
      mockHub({
        status: {
          nodes: [
            nodeStatus('node-a', {
              agent: agent({
                watched_dirs: 1200,
                unwatched_dirs: 30,
                last_full_scan_ms: NOW - 3 * 3_600_000,
                next_rescan_ms: NOW + 20 * 60_000,
                roots: ['/srv/data'],
                excluded: [{ mount_point: '/mnt/share', fs_type: 'nfs4', reason: 'network' }],
              }),
            }),
          ],
        },
      }),
    )
    const a = card('node-a')
    expect(within(a).getByTestId('index-phase').textContent).toBe('Watching')
    expect(within(a).getByTestId('index-entries').textContent).toBe('4,321')
    expect(a.textContent).toContain('1,200')
    expect(a.textContent).toContain('3 h ago')
    expect(a.textContent).toContain('in 20 min')
    expect(a.textContent).toContain('2 min ago')
    expect(a.textContent).toContain('/srv/data')
    // Excluded mounts sit in a collapsed <details>.
    const details = a.querySelector('details')!
    expect(details.open).toBe(false)
    expect(details.textContent).toContain('/mnt/share')
    expect(details.textContent).toContain('network mount, not opted in')
  })

  it('shows walk progress with the elapsed time', async () => {
    await mount(
      mockHub({
        status: {
          nodes: [
            nodeStatus('node-a', {
              entries: 1500,
              agent: agent({ phase: 'walking', walk: { dirs: 320, entries: 12_345, started_ms: NOW - 150_000 } }),
            }),
          ],
        },
      }),
    )
    const a = card('node-a')
    expect(within(a).getByTestId('index-phase').textContent).toBe('Walking')
    const walk = within(a).getByTestId('index-walk')
    expect(walk.textContent).toContain('320 folders, 12,345 entries')
    expect(walk.textContent).toContain('3 min so far')
    expect(within(a).getByRole('progressbar')).toBeTruthy()
  })

  it('puts errors up front', async () => {
    await mount(
      mockHub({
        status: {
          nodes: [
            nodeStatus('node-a', {
              agent: agent({
                unwatched_dirs: 1200,
                errors: ['inotify watch limit reached (max_user_watches = 8192): 1,200 folders use scheduled rescans'],
              }),
            }),
          ],
        },
      }),
    )
    const errors = within(card('node-a')).getByTestId('index-errors')
    expect(errors.getAttribute('role')).toBe('alert')
    expect(errors.textContent).toContain('inotify watch limit reached')
  })

  it('says when an agent does not support indexing, and offers no rescan', async () => {
    await mount(mockHub({ status: { nodes: [nodeStatus('old-box', { supported: false, entries: 0, agent: undefined })] } }))
    const a = card('old-box')
    expect(within(a).getByTestId('index-phase').textContent).toBe('Not supported')
    expect(a.textContent).toContain('too old to index')
    expect(within(a).queryByRole('button', { name: /Rescan/ })).toBeNull()
  })

  it('shows an offline node dimmed, with its last known status and a disabled rescan', async () => {
    await mount(
      mockHub({
        status: {
          nodes: [
            nodeStatus('node-c', {
              online: false,
              agent: agent({ phase: 'walking', walk: { dirs: 5, entries: 50, started_ms: NOW - 600_000 } }),
            }),
          ],
        },
      }),
    )
    const c = card('node-c')
    expect(c.classList.contains('is-offline')).toBe(true)
    expect(c.textContent).toContain('Offline: showing the last known status.')
    expect(within(c).getByTestId('index-phase').textContent).toBe('Walking')
    // No ticking elapsed time for a node that isn't reporting.
    expect(within(c).getByTestId('index-walk').textContent).not.toContain('so far')
    const rescan = within(c).getByRole('button', { name: 'Rescan node-c now' }) as HTMLButtonElement
    expect(rescan.disabled).toBe(true)
    expect(rescan.title).toBe('node-c is offline. A rescan needs the node online.')
  })

  it('shows an indexing-off node', async () => {
    await mount(mockHub({ status: { nodes: [nodeStatus('node-a', { agent: agent({ phase: 'disabled' }) })] } }))
    const a = card('node-a')
    expect(within(a).getByTestId('index-phase').textContent).toBe('Off')
    expect(a.textContent).toContain('turned off in this agent’s config')
    expect(within(a).queryByRole('button', { name: /Rescan/ })).toBeNull()
  })

  it('explains that settings live on the hub', async () => {
    await mount()
    expect(screen.getByTestId('indexing-section').textContent).toContain('Settings live on the hub and are pushed to the agents.')
  })
})

describe('rescan', () => {
  it('asks the hub to rescan one node, with the CSRF header', async () => {
    const hub = await mount()
    fireEvent.click(within(card('node-b')).getByRole('button', { name: 'Rescan node-b now' }))
    await screen.findByText('Rescan requested.')
    expect(puts(hub)).toEqual([{ method: 'POST', url: '/api/v1/index/nodes/id-node-b/rescan', body: undefined, csrf: '1' }])
  })

  it('shows the hub’s reason when a rescan fails', async () => {
    const hub = await mount()
    hub.reply = (_url, method) =>
      method === 'POST' ? json(503, { error: { code: 'node_offline', message: 'node-a is not connected' } }) : undefined
    fireEvent.click(within(card('node-a')).getByRole('button', { name: 'Rescan node-a now' }))
    expect((await within(card('node-a')).findByRole('alert')).textContent).toBe('That node is offline.')
  })

  it('disables rescan while the node is already walking', async () => {
    await mount(mockHub({ status: { nodes: [nodeStatus('node-a', { agent: agent({ phase: 'walking' }) })] } }))
    expect((within(card('node-a')).getByRole('button', { name: 'Rescan node-a now' }) as HTMLButtonElement).disabled).toBe(true)
  })
})

describe('ignore list', () => {
  const textarea = () => screen.getByLabelText('Ignore patterns, one per line') as HTMLTextAreaElement

  it('shows the list, one pattern per line, with the syntax help and the scope note', async () => {
    await mount()
    expect(textarea().value).toBe('node_modules/\n# scratch\n/srv/scratch')
    expect(screen.getByTestId('ignore-state').textContent).toBe('2 patterns')
    const text = screen.getByTestId('indexing-section').textContent!
    expect(text).toContain('This affects indexing and search only')
    expect(text).toContain('you can still browse an ignored folder')
    expect(text).toContain('Pattern syntax')
  })

  it('tracks unsaved changes and saves the new list', async () => {
    const hub = await mount()
    const save = screen.getByRole('button', { name: 'Save' }) as HTMLButtonElement
    expect(save.disabled).toBe(true)
    fireEvent.change(textarea(), { target: { value: 'node_modules/\n*.tmp\n\n' } })
    expect(screen.getByTestId('ignore-state').textContent).toBe('Unsaved changes')
    expect(save.disabled).toBe(false)
    fireEvent.click(save)
    await waitFor(() => expect(screen.getByTestId('ignore-state').textContent).toContain('Saved.'))
    expect(puts(hub)).toEqual([
      { method: 'PUT', url: '/api/v1/index/settings/ignore', body: { ignore: ['node_modules/', '*.tmp'] }, csrf: '1' },
    ])
    expect(textarea().value).toBe('node_modules/\n*.tmp')
  })

  it('shows a validation error inline and keeps the edit', async () => {
    const hub = await mount()
    hub.reply = (_url, method) =>
      method === 'PUT' ? json(400, { error: { code: 'invalid_request', message: '"a/**/b": ** is not supported' } }) : undefined
    fireEvent.change(textarea(), { target: { value: 'a/**/b' } })
    fireEvent.click(screen.getByRole('button', { name: 'Save' }))
    const alert = await screen.findByTestId('ignore-error')
    expect(alert.textContent).toBe('"a/**/b": ** is not supported')
    expect(textarea().getAttribute('aria-invalid')).toBe('true')
    expect(textarea().value).toBe('a/**/b')
    expect(screen.getByTestId('ignore-state').textContent).toBe('Unsaved changes')
  })

  it('keeps unsaved edits when a poll brings new settings', async () => {
    const hub = await mount()
    fireEvent.change(textarea(), { target: { value: 'my-edit/' } })
    hub.settings = { ...hub.settings, ignore: ['changed-elsewhere/'] }
    poll()
    await waitFor(() => expect(hub.calls.filter((c) => c.url === '/api/v1/index/settings').length).toBeGreaterThan(1))
    await act(async () => {})
    expect(textarea().value).toBe('my-edit/')
    // With no edits, the editor follows the hub.
    fireEvent.click(screen.getByRole('button', { name: 'Discard changes' }))
    expect(textarea().value).toBe('changed-elsewhere/')
  })

  it('resets to the defaults only after confirming', async () => {
    const hub = await mount()
    fireEvent.click(screen.getByRole('button', { name: 'Reset to defaults' }))
    const dialog = screen.getByRole('dialog')
    expect(dialog.textContent).toContain('replaces your list with the 3 default patterns')
    expect(puts(hub)).toEqual([])
    fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }))
    expect(screen.queryByRole('dialog')).toBeNull()
    expect(puts(hub)).toEqual([])

    fireEvent.click(screen.getByRole('button', { name: 'Reset to defaults' }))
    fireEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Reset to defaults' }))
    await waitFor(() => expect(textarea().value).toBe(DEFAULTS.join('\n')))
    expect(puts(hub)).toEqual([{ method: 'PUT', url: '/api/v1/index/settings/ignore', body: { ignore: DEFAULTS }, csrf: '1' }])
    expect((screen.getByRole('button', { name: 'Reset to defaults' }) as HTMLButtonElement).disabled).toBe(true)
  })
})

describe('network mounts', () => {
  const withMounts = () =>
    mockHub({
      settings: {
        ignore: [],
        default_ignore: DEFAULTS,
        nodes: [
          {
            node_id: 'id-node-a',
            node: 'node-a',
            network_mounts: [
              { mount_point: '/mnt/share', fs_type: 'nfs4', enabled: true },
              { mount_point: '/mnt/media', fs_type: 'cifs', enabled: false },
            ],
          },
          { node_id: 'id-node-b', node: 'node-b', network_mounts: [] },
        ],
      },
    })

  it('lists the reported mounts with their opt-in state and the explanation', async () => {
    await mount(withMounts())
    const a = card('node-a')
    const share = within(a).getByRole('switch', { name: 'Index /mnt/share on node-a' }) as HTMLInputElement
    const media = within(a).getByRole('switch', { name: 'Index /mnt/media on node-a' }) as HTMLInputElement
    expect(share.checked).toBe(true)
    expect(media.checked).toBe(false)
    expect(a.textContent).toContain('off by default')
    expect(a.textContent).toContain('rescanned on a schedule')
    expect(within(card('node-b')).queryAllByRole('switch')).toHaveLength(0)
    expect(card('node-b').textContent).toContain('None reported by node-b.')
  })

  it('sends the full opted-in set when one is switched on', async () => {
    const hub = await mount(withMounts())
    fireEvent.click(within(card('node-a')).getByRole('switch', { name: 'Index /mnt/media on node-a' }))
    await waitFor(() =>
      expect((within(card('node-a')).getByRole('switch', { name: 'Index /mnt/media on node-a' }) as HTMLInputElement).checked).toBe(true),
    )
    expect(puts(hub)).toEqual([
      {
        method: 'PUT',
        url: '/api/v1/index/nodes/id-node-a/network-mounts',
        body: { enabled: ['/mnt/share', '/mnt/media'] },
        csrf: '1',
      },
    ])
  })

  it('sends the remaining set when one is switched off', async () => {
    const hub = await mount(withMounts())
    fireEvent.click(within(card('node-a')).getByRole('switch', { name: 'Index /mnt/share on node-a' }))
    await waitFor(() => expect(puts(hub)).toHaveLength(1))
    expect(puts(hub)[0]!.body).toEqual({ enabled: [] })
  })
})

describe('helpers', () => {
  it('parses patterns, keeping comments and dropping trailing blanks', () => {
    expect(parsePatterns('a/\r\n# c\n\nb\n\n \n')).toEqual(['a/', '# c', '', 'b'])
    expect(parsePatterns('')).toEqual([])
  })

  it('formats spans and relative times in both directions', () => {
    expect(formatSpan(30_000)).toBe('30 s')
    expect(formatSpan(150_000)).toBe('3 min')
    expect(formatSpan(3 * 3_600_000 + 5 * 60_000)).toBe('3 h 5 min')
    expect(formatSpan(2 * 86_400_000)).toBe('2 d')
    expect(formatWhen(NOW - 5 * 60_000, NOW)).toBe('5 min ago')
    expect(formatWhen(NOW + 90 * 60_000, NOW)).toBe('in 1 h 30 min')
    expect(formatWhen(NOW - 1000, NOW)).toBe('just now')
    expect(formatWhen(undefined, NOW)).toBe('—')
  })
})
