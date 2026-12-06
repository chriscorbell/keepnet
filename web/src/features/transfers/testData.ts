/** Builders for the hub's transfer jobs, shared by the tests. */
import type { TransferItem, TransferJob } from '../../proto/generated'

export function hubItem(over: Partial<TransferItem> = {}): TransferItem {
  return {
    source: '/srv/data/a.txt',
    name: 'a.txt',
    kind: 'file',
    status: 'pending',
    conflict: 'ask',
    bytes_total: 1000,
    bytes_done: 0,
    files_total: 1,
    files_done: 0,
    files_failed: 0,
    left_out: 0,
    ...over,
  }
}

export function hubJob(over: Partial<TransferJob> = {}): TransferJob {
  return {
    id: 'j1',
    kind: 'copy',
    source_node: 'node-a',
    dest_node: 'node-b',
    dest_dir: '/srv/data/photos',
    state: 'running',
    bytes_total: 1000,
    bytes_done: 0,
    files_total: 1,
    files_done: 0,
    items: [hubItem({ status: 'running' })],
    created_at_ms: 1_000,
    updated_at_ms: 1_000,
    ...over,
  }
}
