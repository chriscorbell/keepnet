/** Hub calls for resumable uploads (`/api/v1/nodes/{node}/uploads`, `/api/v1/uploads/{id}`). */
import { ApiError, request } from '../../api/client'
import {
  CSRF_HEADER,
  CSRF_HEADER_VALUE,
  ROUTES,
  type ApiError as ApiErrorBody,
  type CreateUploadRequest,
  type CreateUploadResponse,
  type FinishUploadRequest,
  type ItemResult,
  type UploadSession,
} from '../../proto/generated'

export interface PutChunkOptions {
  signal?: AbortSignal
  /** Bytes of this chunk sent so far. */
  onProgress?: (loaded: number) => void
}

/** The calls the uploader needs; tests supply a fake. */
export interface UploadApi {
  createUpload(node: string, body: CreateUploadRequest, signal?: AbortSignal): Promise<CreateUploadResponse>
  getUpload(id: string, signal?: AbortSignal): Promise<UploadSession>
  /** Sends `body` as the bytes at `offset`; resolves with the session as the agent now holds it. */
  putChunk(id: string, offset: number, body: Blob, opts?: PutChunkOptions): Promise<UploadSession>
  finishUpload(id: string, body: FinishUploadRequest, signal?: AbortSignal): Promise<ItemResult>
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
export const putChunk: UploadApi['putChunk'] = (id, offset, body, opts = {}) =>
  new Promise<UploadSession>((resolve, reject) => {
    const { signal, onProgress } = opts
    if (signal?.aborted) return reject(abortError())
    const xhr = new XMLHttpRequest()
    const onAbort = () => xhr.abort()
    const done = () => signal?.removeEventListener('abort', onAbort)
    xhr.open('PUT', `${fill(ROUTES.upload, { id })}?offset=${offset}`)
    xhr.withCredentials = true
    xhr.setRequestHeader(CSRF_HEADER, CSRF_HEADER_VALUE)
    xhr.setRequestHeader('Content-Type', 'application/octet-stream')
    xhr.setRequestHeader('Accept', 'application/json')
    xhr.upload.onprogress = (e) => onProgress?.(e.loaded)
    xhr.onload = () => {
      done()
      if (xhr.status >= 200 && xhr.status < 300) {
        try {
          resolve(JSON.parse(xhr.responseText) as UploadSession)
        } catch {
          reject(new ApiError('bad_response', xhr.status, 'The hub sent a response the UI could not read.'))
        }
      } else {
        reject(failure(xhr))
      }
    }
    xhr.onerror = () => {
      done()
      reject(new ApiError('network', 0, 'Could not reach the hub.'))
    }
    xhr.ontimeout = xhr.onerror
    xhr.onabort = () => {
      done()
      reject(abortError())
    }
    signal?.addEventListener('abort', onAbort, { once: true })
    xhr.send(body)
  })

export const httpUploadApi: UploadApi = { createUpload, getUpload, putChunk, finishUpload, abortUpload }
