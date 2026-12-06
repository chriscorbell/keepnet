/** Hub calls for file management. Each one resolves with the hub's typed answer or rejects with an ApiError. */
import { request } from '../../api/client'
import type {
  BatchResponse,
  CopyMoveRequest,
  MkdirRequest,
  PathsRequest,
  RenameEntryRequest,
  StatResponse,
} from '../../proto/generated'
import { ROUTES } from '../../proto/generated'

/** Most items the hub takes in one batch request (`MAX_BATCH_ITEMS` in the proto crate). */
export const MAX_BATCH_ITEMS = 1000

function nodeUrl(template: string, node: string): string {
  return template.replace('{node}', () => encodeURIComponent(node))
}

function post<T>(template: string, node: string, json: unknown, signal?: AbortSignal): Promise<T> {
  return request<T>(nodeUrl(template, node), { method: 'POST', json, signal })
}

/** Creates the folder at `body.path` (its parent must exist). 409 `conflict` when the name is taken. */
export const mkdir = (node: string, body: MkdirRequest, signal?: AbortSignal) =>
  post<StatResponse>(ROUTES.nodeMkdir, node, body, signal)

/** Renames in place. 409 `conflict` when `new_name` is taken. */
export const rename = (node: string, body: RenameEntryRequest, signal?: AbortSignal) =>
  post<StatResponse>(ROUTES.nodeRename, node, body, signal)

export const copy = (node: string, body: CopyMoveRequest, signal?: AbortSignal) =>
  post<BatchResponse>(ROUTES.nodeCopy, node, body, signal)

export const move = (node: string, body: CopyMoveRequest, signal?: AbortSignal) =>
  post<BatchResponse>(ROUTES.nodeMove, node, body, signal)

/** Sends items to the node's trash. Items with no trash on their drive fail with `cannot_trash`. */
export const trash = (node: string, body: PathsRequest, signal?: AbortSignal) =>
  post<BatchResponse>(ROUTES.nodeTrash, node, body, signal)

/** Deletes items for good. Only after the user said yes. */
export const deletePermanently = (node: string, body: PathsRequest, signal?: AbortSignal) =>
  post<BatchResponse>(ROUTES.nodeDelete, node, body, signal)
