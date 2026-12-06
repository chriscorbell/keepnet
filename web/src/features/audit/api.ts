import { request } from '../../api/client'
import type { AuditList, AuditQuery } from '../../proto/generated'
import { ROUTES } from '../../proto/generated'

export const listActivity = (query: AuditQuery, signal?: AbortSignal) => {
  const q = new URLSearchParams()
  for (const [key, value] of Object.entries(query)) {
    if (value !== undefined && value !== '') q.set(key, String(value))
  }
  const qs = q.toString()
  return request<AuditList>(qs ? `${ROUTES.audit}?${qs}` : ROUTES.audit, { signal })
}
