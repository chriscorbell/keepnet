import { request } from '../../api/client'
import type { IndexSettingsView, IndexStatusList, UpdateIgnoreRequest, UpdateNetworkMountsRequest } from '../../proto/generated'
import { ROUTES } from '../../proto/generated'

const nodeUrl = (template: string, id: string) => template.replace('{id}', encodeURIComponent(id))

export const getIndexStatus = (signal?: AbortSignal) => request<IndexStatusList>(ROUTES.indexStatus, { signal })

export const getIndexSettings = (signal?: AbortSignal) => request<IndexSettingsView>(ROUTES.indexSettings, { signal })

export const putIgnore = (ignore: string[]) =>
  request<IndexSettingsView>(ROUTES.indexIgnore, { method: 'PUT', json: { ignore } satisfies UpdateIgnoreRequest })

/** `enabled` is the full set of opted-in mount points for the node. */
export const putNetworkMounts = (nodeId: string, enabled: string[]) =>
  request<IndexSettingsView>(nodeUrl(ROUTES.indexNodeNetworkMounts, nodeId), {
    method: 'PUT',
    json: { enabled } satisfies UpdateNetworkMountsRequest,
  })

export const rescanNode = (nodeId: string) => request<void>(nodeUrl(ROUTES.indexNodeRescan, nodeId), { method: 'POST' })
