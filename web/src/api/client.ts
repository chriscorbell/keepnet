import { CSRF_HEADER, CSRF_HEADER_VALUE, type ApiError as ApiErrorBody, type ErrorCode } from '../proto/generated'

export type ClientErrorCode = ErrorCode | 'network' | 'bad_response'

export class ApiError extends Error {
  readonly code: ClientErrorCode
  readonly status: number
  readonly retryAfterMs: number | undefined

  constructor(code: ClientErrorCode, status: number, message: string, retryAfterMs?: number) {
    super(message)
    this.name = 'ApiError'
    this.code = code
    this.status = status
    this.retryAfterMs = retryAfterMs
  }
}

export function isApiError(e: unknown): e is ApiError {
  return e instanceof ApiError
}

let sessionLostHandler: (() => void) | null = null

/** Called when a signed-in request gets 401 (session ended) or 428 (hub needs setup). */
export function setSessionLostHandler(handler: (() => void) | null): void {
  sessionLostHandler = handler
}

/** Tells the app the session ended (for requests made outside `request`, such as XHR uploads). */
export function notifySessionLost(): void {
  sessionLostHandler?.()
}

function codeFromStatus(status: number): ClientErrorCode {
  switch (status) {
    case 400:
      return 'invalid_request'
    case 401:
      return 'unauthorized'
    case 403:
      return 'forbidden'
    case 404:
      return 'not_found'
    case 409:
      return 'conflict'
    case 412:
      return 'stale'
    case 416:
      return 'range_not_satisfiable'
    case 507:
      return 'no_space'
    case 428:
      return 'setup_required'
    case 429:
      return 'rate_limited'
    case 503:
      return 'node_offline'
    default:
      return status >= 500 ? 'internal' : 'bad_response'
  }
}

async function toApiError(res: Response): Promise<ApiError> {
  try {
    const body = (await res.json()) as Partial<ApiErrorBody> | null
    const err = body?.error
    if (err && typeof err.code === 'string') {
      return new ApiError(err.code, res.status, err.message || res.statusText, err.retry_after_ms)
    }
  } catch {
    // Not JSON (a proxy error page, say): fall through to the status.
  }
  return new ApiError(codeFromStatus(res.status), res.status, res.statusText || `HTTP ${res.status}`)
}

export interface RequestOptions {
  method?: 'GET' | 'POST' | 'PATCH' | 'PUT' | 'DELETE'
  /** JSON body. */
  json?: unknown
  form?: FormData
  /** A raw body (for example text sent as-is) with its Content-Type. */
  raw?: { body: BodyInit; contentType: string }
  signal?: AbortSignal
  /** Don't treat 401/428 as "session lost" (login, setup and the session probe). */
  anonymous?: boolean
}

/** Fetch wrapper: JSON in and out, CSRF header on mutations, typed errors. */
export async function request<T>(url: string, opts: RequestOptions = {}): Promise<T> {
  const method = opts.method ?? 'GET'
  const headers: Record<string, string> = { Accept: 'application/json' }
  let body: BodyInit | undefined
  if (method !== 'GET') headers[CSRF_HEADER] = CSRF_HEADER_VALUE
  if (opts.form) {
    body = opts.form
  } else if (opts.raw) {
    body = opts.raw.body
    headers['Content-Type'] = opts.raw.contentType
  } else if (opts.json !== undefined) {
    headers['Content-Type'] = 'application/json'
    body = JSON.stringify(opts.json)
  }

  let res: Response
  try {
    res = await fetch(url, { method, headers, body, signal: opts.signal, credentials: 'same-origin' })
  } catch (e) {
    if (e instanceof DOMException && e.name === 'AbortError') throw e
    throw new ApiError('network', 0, 'Could not reach the hub.')
  }

  if (!res.ok) {
    const err = await toApiError(res)
    if (!opts.anonymous && (err.status === 401 || err.status === 428)) notifySessionLost()
    throw err
  }
  if (res.status === 204) return undefined as T
  try {
    return (await res.json()) as T
  } catch {
    throw new ApiError('bad_response', res.status, 'The hub sent a response the UI could not read.')
  }
}

/** A short, plain explanation for the user. */
export function describeError(e: unknown): string {
  if (!isApiError(e)) return e instanceof Error ? e.message : 'Something went wrong.'
  switch (e.code) {
    case 'permission_denied':
      return "Permission denied. The agent's user can't read this."
    case 'not_found':
      return 'Not found. It may have been moved or deleted.'
    case 'node_offline':
      return 'That node is offline.'
    case 'node_not_found':
      return 'There is no node with that name.'
    case 'not_a_directory':
      return 'That is a file, not a folder.'
    case 'is_a_directory':
      return 'That is a folder, not a file.'
    case 'timeout':
      return 'The node took too long to answer.'
    case 'network':
      return "Can't reach the hub. Check your connection."
    case 'rate_limited':
      return e.retryAfterMs
        ? `Too many attempts. Try again in ${Math.max(1, Math.ceil(e.retryAfterMs / 1000))} s.`
        : 'Too many attempts. Try again shortly.'
    case 'no_space':
      return 'The disk is full.'
    case 'read_only_path':
      return "That place is read-only in the node's agent config."
    case 'conflict':
      return e.message || 'Something with that name already exists.'
    case 'stale':
      return 'The file changed on disk after you opened it.'
    case 'cannot_trash':
      return "This can't go to the trash on its drive, so deleting it would be permanent."
    case 'unsupported':
      return e.message || "The node's agent doesn't support that. Update the agent."
    case 'cancelled':
      return 'Cancelled.'
    default:
      return e.message || 'Something went wrong.'
  }
}
