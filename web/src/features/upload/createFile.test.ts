import { describe, expect, it, vi } from 'vitest'
import { isApiError } from '../../api/client'
import type { UploadApi } from './api'
import { createEmptyFile } from './createFile'

const session = { id: 'u1', node: 'node-a', path: '/data/Untitled.txt', size: 0, offset: 0 }
const entry = { name: 'Untitled.txt', path: '/data/Untitled.txt', kind: 'file', category: 'document', size: 0 } as const

function fakeApi(over: Partial<UploadApi> = {}): UploadApi {
  return {
    createUpload: vi.fn(async () => ({ status: 'ready' as const, session })),
    getUpload: vi.fn(),
    putChunk: vi.fn(),
    finishUpload: vi.fn(async () => ({ source: session.path, status: 'done' as const, entry })),
    statEntry: vi.fn(),
    abortUpload: vi.fn(async () => undefined),
    ...over,
  }
}

describe('createEmptyFile', () => {
  it('opens a 0-byte session that refuses an existing name, then finishes it without sending any bytes', async () => {
    const api = fakeApi()
    await expect(createEmptyFile('node-a', '/data', 'Untitled.txt', api)).resolves.toEqual(entry)
    expect(api.createUpload).toHaveBeenCalledWith('node-a', { dir: '/data', relative_path: 'Untitled.txt', size: 0, conflict: 'ask' })
    expect(api.finishUpload).toHaveBeenCalledWith('u1', {})
    expect(api.putChunk).not.toHaveBeenCalled()
  })

  it('throws a conflict error when the name is taken', async () => {
    const api = fakeApi({ createUpload: vi.fn(async () => ({ status: 'conflict' as const, existing: entry })) })
    const err = await createEmptyFile('node-a', '/data', 'Untitled.txt', api).catch((e: unknown) => e)
    expect(isApiError(err) && err.code).toBe('conflict')
    expect((err as Error).message).toBe('“Untitled.txt” already exists here.')
    expect(api.finishUpload).not.toHaveBeenCalled()
  })

  it('drops the session and reports a conflict that appears while finishing', async () => {
    const api = fakeApi({ finishUpload: vi.fn(async () => ({ source: session.path, status: 'conflict' as const, existing: entry })) })
    await expect(createEmptyFile('node-a', '/data', 'Untitled.txt', api)).rejects.toMatchObject({ code: 'conflict' })
    expect(api.abortUpload).toHaveBeenCalledWith('u1')
  })

  it('reports a failed finish with the agent\'s reason', async () => {
    const api = fakeApi({
      finishUpload: vi.fn(async () => ({ source: session.path, status: 'failed' as const, error: { code: 'permission_denied' as const, message: 'no' } })),
    })
    await expect(createEmptyFile('node-a', '/data', 'a', api)).rejects.toMatchObject({ code: 'permission_denied' })
  })
})
