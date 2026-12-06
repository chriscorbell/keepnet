import { request } from '../../api/client'
import type { DetailsResponse } from '../../proto/generated'
import { ROUTES } from '../../proto/generated'

/** Hub URL of one entry's details. */
export function detailsHref(node: string, wirePath: string): string {
  return `${ROUTES.nodeDetails.replace('{node}', () => encodeURIComponent(node))}?path=${encodeURIComponent(wirePath)}`
}

export const getDetails = (node: string, wirePath: string, signal?: AbortSignal) =>
  request<DetailsResponse>(detailsHref(node, wirePath), { signal })
