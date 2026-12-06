/** Hub calls for resumable uploads (`/api/v1/nodes/{node}/uploads`, `/api/v1/uploads/{id}`). */
import { ApiError, notifySessionLost, request } from '../../api/client'
import { createLimiter } from './limiter'
import {
  CSRF_HEADER,
  CSRF_HEADER_VALUE,
  ROUTES,
  type ApiError as ApiErrorBody,
  type CreateUploadRequest,
  type CreateUploadResponse,
  type FileEntry,
  type FinishUploadRequest,
  type ItemResult,
  type StatResponse,
  type UploadSession,
} from '../../proto/generated'

export interface PutChunkOptions {
  signal?: AbortSignal
  /** Bytes of this chunk sent so far. */
  onProgress?: (loaded: number) => void
  /** Abort (as a `timeout` error, which the uploader retries) after this long without progress. Default `STALL_MS`. */
  stallMs?: number
}

/** A chunk that sends no byte for this long is given up on. */
export const STALL_MS = 60_000
/** Once the bytes are out, the agent still writes and syncs them before it answers. */
const RESPONSE_MS = 180_000
/** Chunk requests in flight across every upload job, so other requests aren't starved of connections. */
export const MAX_CHUNK_REQUESTS = 3
const chunkSlots = createLimiter(MAX_CHUNK_REQUESTS)

/** The calls the uploader needs; tests supply a fake. */
export interface UploadApi {
  createUpload(node: string, body: CreateUploadRequest, signal?: AbortSignal): Promise<CreateUploadResponse>
  getUpload(id: string, signal?: AbortSignal): Promise<UploadSession>
  /** Sends `body` as the bytes at `offset`; resolves with the session as the agent now holds it. */
  putChunk(id: string, offset: number, body: Blob, opts?: PutChunkOptions): Promise<UploadSession>
  finishUpload(id: string, body: FinishUploadRequest, signal?: AbortSignal): Promise<ItemResult>
  /** The entry at `path` on the node, to see whether a finished upload really landed. */
  statEntry(node: string, path: string, signal?: AbortSignal): Promise<FileEntry>
  /** Deletes an open upload and its partial file. */
  abortUpload(id: string): Promise<void>
}

const fill = (template: string, params: Record<string, string>) =>
  Object.entries(params).reduce((out, [k, v]) => out.replace(`{${k}}`, () => encodeURIComponent(v)), template)

export const createUpload: UploadApi['createUpload'] = (node, body, signal) =>
  request<CreateUploadResponse>(fill(ROUTES.nodeUploads, { node }), { method: 'POST', json: body, signal })

export const getUpload: UploadApi['getUpload'] = (id, signal) =>
  request<UploadSession>(fill(ROUTES.upload, { id }), { signal })

export const finishUpload: UploadApi['finishUpload'] = (id, body, signal) =>
  request<ItemResult>(fill(ROUTES.uploadFinish, { id }), { method: 'POST', json: body, signal })

export const statEntry: UploadApi['statEntry'] = async (node, path, signal) =>
  (await request<StatResponse>(`${fill(ROUTES.nodeStat, { node })}?path=${encodeURIComponent(path)}`, { signal })).entry

export const abortUpload: UploadApi['abortUpload'] = (id) =>
  request<void>(fill(ROUTES.upload, { id }), { method: 'DELETE' })

const abortError = () => new DOMException('Upload aborted', 'AbortError')

function failure(xhr: XMLHttpRequest): ApiError {
  try {
    const err = (JSON.parse(xhr.responseText) as Partial<ApiErrorBody> | null)?.error
    if (err && typeof err.code === 'string') return new ApiError(err.code, xhr.status, err.message || xhr.statusText, err.retry_after_ms)
  } catch {
    // Not JSON (a proxy's error page, say): fall back to the status.
  }
  const code =
    xhr.status === 416 ? 'range_not_satisfiable' : xhr.status === 507 ? 'no_space' : xhr.status === 503 ? 'node_offline' : xhr.status >= 500 ? 'internal' : 'bad_response'
  return new ApiError(code, xhr.status, xhr.statusText || `HTTP ${xhr.status}`)
}

/**
 * `PUT /api/v1/uploads/{id}?offset=n` with a slice of the file as the body. XMLHttpRequest, not
 * fetch, because only it reports upload progress; the Blob is streamed by the browser, never read
 * into memory here.
 */
export const putChunk: UploadApi['putChunk'] = async (id, offset, body, opts = {}) => {
  const { signal } = opts
  // Wait for one of the shared slots; the stall clock starts only when the request does.
  const release = await chunkSlots.acquire(signal)
  try {
    return await sendChunk(id, offset, body, opts)
  } finally {
    release()
  }
}

function sendChunk(id: string, offset: number, body: Blob, opts: PutChunkOptions): Promise<UploadSession> {
  return new Promise<UploadSession>((resolve, reject) => {
    const { signal, onProgress, stallMs = STALL_MS } = opts
    if (signal?.aborted) return reject(abortError())
    const xhr = new XMLHttpRequest()
    let stalled = false
    let timer: ReturnType<typeof setTimeout> | null = null
    const arm = (ms: number) => {
      if (timer !== null) clearTimeout(timer)
      timer = setTimeout(() => {
        stalled = true
        xhr.abort()
      }, ms)
    }
    const onAbort = () => xhr.abort()
    const done = () => {
      if (timer !== null) clearTimeout(timer)
      timer = null
      signal?.removeEventListener('abort', onAbort)
    }
    xhr.open('PUT', `${fill(ROUTES.upload, { id })}?offset=${offset}`)
    xhr.withCredentials = true
    xhr.setRequestHeader(CSRF_HEADER, CSRF_HEADER_VALUE)
    xhr.setRequestHeader('Content-Type', 'application/octet-stream')
    xhr.setRequestHeader('Accept', 'application/json')
    xhr.upload.onprogress = (e) => {
      arm(stallMs)
      onProgress?.(e.loaded)
    }
    xhr.upload.onload = () => arm(Math.max(stallMs, RESPONSE_MS))
    xhr.onload = () => {
      done()
      if (xhr.status >= 200 && xhr.status < 300) {
        try {
          resolve(JSON.parse(xhr.responseText) as UploadSession)
        } catch {
          reject(new ApiError('bad_response', xhr.status, 'The hub sent a response the UI could not read.'))
        }
      } else {
        // A chunk can be the first request to find out the session ended.
        if (xhr.status === 401 || xhr.status === 428) notifySessionLost()
        reject(failure(xhr))
      }
    }
    xhr.onerror = () => {
      done()
      reject(new ApiError('network', 0, 'Could not reach the hub.'))
    }
    xhr.ontimeout = xhr.onerror
    xhr.onabort = () => {
      const wasStall = stalled
      done()
      reject(wasStall ? new ApiError('timeout', 0, 'The upload stopped making progress.') : abortError())
    }
    signal?.addEventListener('abort', onAbort, { once: true })
    arm(stallMs)
    xhr.send(body)
  })
}

export const httpUploadApi: UploadApi = { createUpload, getUpload, putChunk, finishUpload, statEntry, abortUpload }
