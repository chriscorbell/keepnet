/**
 * Stand-ins for the file-management hooks, for tests that render the folder view without the
 * app's providers (transfers, file operations). Use from a test file with:
 *
 *   vi.mock('../fileops/useFileOps', async () => ({ useFileOps: (await import('../browser/testDoubles')).useFakeFileOps }))
 *   vi.mock('../fileops/dnd', async (orig) => ({ ...(await orig<object>()), useDropTarget: (await import('../browser/testDoubles')).useIdleDropTarget }))
 *   vi.mock('../upload/UploadButton', async () => ({ UploadButton: (await import('../browser/testDoubles')).FakeUploadButton }))
 */
const reject = () => Promise.reject(new Error('file operations are not available in this test'))
const fakeOps = { paste: reject, transfer: reject, trash: reject, mkdir: reject, rename: reject }
export const useFakeFileOps = () => fakeOps

const noop = () => undefined
const idle = {
  handlers: { onDragEnter: noop, onDragOver: noop, onDragLeave: noop, onDrop: noop },
  state: 'idle' as const,
  reason: null,
}
export const useIdleDropTarget = () => idle

export const FakeUploadButton = () => null

/** Pinned folders without the network request that loads them. */
const idlePins = {
  pins: [],
  status: 'ready' as const,
  pin: async () => undefined,
  unpin: async () => undefined,
  toggle: async () => undefined,
  findPin: () => undefined,
}
export const useIdlePins = () => idlePins
