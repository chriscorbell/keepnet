import type {
  AuditList,
  CreateJoinTokenRequest,
  JoinTokenResponse,
  ListResponse,
  LoginRequest,
  NodeList,
  NodeSummary,
  PreviewCapabilities,
  PreviewInfo,
  SessionInfo,
  SetupRequest,
  UploadProbeResponse,
} from '../proto/generated'
import { ROUTES } from '../proto/generated'
import { request } from './client'
import { listHref, previewInfoHref } from './urls'

export const getSession = (signal?: AbortSignal) =>
  request<SessionInfo>(ROUTES.session, { anonymous: true, signal })

export const setup = (body: SetupRequest) =>
  request<SessionInfo>(ROUTES.setup, { method: 'POST', json: body, anonymous: true })

export const login = (body: LoginRequest) =>
  request<SessionInfo>(ROUTES.login, { method: 'POST', json: body, anonymous: true })

export const logout = () => request<void>(ROUTES.logout, { method: 'POST', anonymous: true })

export const logoutAll = () => request<void>(ROUTES.logoutAll, { method: 'POST', anonymous: true })

export const listNodes = (signal?: AbortSignal) => request<NodeList>(ROUTES.nodes, { signal })

export const listDir = (node: string, path: string, signal?: AbortSignal) =>
  request<ListResponse>(listHref(node, path), { signal })

export const createJoinToken = (body: CreateJoinTokenRequest) =>
  request<JoinTokenResponse>(ROUTES.adminJoinTokens, { method: 'POST', json: body })

const adminNode = (id: string) => ROUTES.adminNode.replace('{id}', encodeURIComponent(id))

export const renameNode = (id: string, name: string) =>
  request<NodeSummary>(adminNode(id), { method: 'PATCH', json: { name } })

export const revokeNode = (id: string) =>
  request<NodeSummary>(ROUTES.adminNodeRevoke.replace('{id}', encodeURIComponent(id)), { method: 'POST' })

export const deleteNode = (id: string) => request<void>(adminNode(id), { method: 'DELETE' })

export const listAudit = (opts: { limit?: number; before?: number } = {}) => {
  const q = new URLSearchParams()
  if (opts.limit) q.set('limit', String(opts.limit))
  if (opts.before !== undefined) q.set('before', String(opts.before))
  const qs = q.toString()
  return request<AuditList>(qs ? `${ROUTES.adminAudit}?${qs}` : ROUTES.adminAudit)
}

export const uploadProbe = (form: FormData, signal?: AbortSignal) =>
  request<UploadProbeResponse>(ROUTES.devUploadProbe, { method: 'POST', form, signal })

export const getPreviewCapabilities = (signal?: AbortSignal) =>
  request<PreviewCapabilities>(ROUTES.previewCapabilities, { signal })

export const getPreviewInfo = (node: string, path: string, signal?: AbortSignal) =>
  request<PreviewInfo>(previewInfoHref(node, path), { signal })
