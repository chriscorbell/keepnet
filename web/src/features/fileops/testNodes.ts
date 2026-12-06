import type { NodeSummary } from '../../proto/generated'

/** A writable, online node for tests. */
export function testNode(extra: Partial<NodeSummary> = {}): NodeSummary {
  return {
    id: 'id-a',
    name: 'node-a',
    online: true,
    last_seen_ms: null,
    os: 'linux',
    arch: 'x86_64',
    hostname: 'node-a',
    agent_version: '0.4.0',
    enrolled_at_ms: 0,
    revoked: false,
    volumes: [],
    writable: true,
    read_only_paths: [],
    transfers: true,
    home_path: null,
    start_path: null,
    places: [],
    ...extra,
  }
}
