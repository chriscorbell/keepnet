/** Creates an empty file through the upload API: a 0-byte session that refuses an existing name, then finished. */
import { ApiError } from '../../api/client'
import type { FileEntry } from '../../proto/generated'
import { httpUploadApi, type UploadApi } from './api'

/** What "that name is taken" says, for the New file dialog. */
export const nameTakenMessage = (name: string) => `“${name}” already exists here.`

/**
 * Makes `name` (one name, no slashes) in `dir` on `node`. Never replaces anything: when the name
 * is taken, before or while the file is made, it throws an `ApiError` with code `conflict`. The
 * hub treats a 0-byte upload like any other: opened with `ask` (a taken name answers `conflict`
 * instead of overwriting) and finished without a single chunk.
 */
export async function createEmptyFile(node: string, dir: string, name: string, api: UploadApi = httpUploadApi): Promise<FileEntry> {
  const opened = await api.createUpload(node, { dir, relative_path: name, size: 0, conflict: 'ask' })
  if (opened.status === 'conflict') throw new ApiError('conflict', 409, nameTakenMessage(name))
  if (opened.status !== 'ready' || !opened.session) throw new ApiError('bad_response', 0, 'The hub sent a response the UI could not read.')
  const id = opened.session.id
  let done
  try {
    done = await api.finishUpload(id, {})
  } catch (e) {
    void api.abortUpload(id).catch(() => undefined)
    throw e
  }
  if (done.status === 'conflict') {
    // Someone made the same name between the two calls.
    void api.abortUpload(id).catch(() => undefined)
    throw new ApiError('conflict', 409, nameTakenMessage(name))
  }
  if (done.status === 'failed') throw new ApiError(done.error?.code ?? 'internal', 0, done.error?.message ?? 'The file could not be created.')
  if (done.status !== 'done' || !done.entry) throw new ApiError('bad_response', 0, 'The hub sent a response the UI could not read.')
  return done.entry
}
