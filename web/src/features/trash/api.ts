import { request } from '../../api/client'
import type { BatchResponse, PurgeResponse, TrashIdsRequest, TrashList } from '../../proto/generated'
import { ROUTES } from '../../proto/generated'

const nodeRoute = (template: string, node: string) => template.replace('{node}', encodeURIComponent(node))

export const listTrash = (signal?: AbortSignal) => request<TrashList>(ROUTES.trash, { signal })

export const restoreTrash = (node: string, ids: readonly string[]) => {
  const body: TrashIdsRequest = { ids: [...ids] }
  return request<BatchResponse>(nodeRoute(ROUTES.nodeTrashRestore, node), { method: 'POST', json: body })
}

export const purgeTrash = (node: string, ids: readonly string[]) => {
  const body: TrashIdsRequest = { ids: [...ids] }
  return request<BatchResponse>(nodeRoute(ROUTES.nodeTrashPurge, node), { method: 'POST', json: body })
}

export const emptyTrash = (node: string) =>
  request<PurgeResponse>(nodeRoute(ROUTES.nodeTrashEmpty, node), { method: 'POST' })
