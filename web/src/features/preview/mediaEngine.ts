/** How a file that the browser can't play as is gets played. */
export type MediaEngine = 'native' | 'hlsjs' | 'progressive'

const OVERRIDE_KEY = 'keepnet:media-engine'
const HLS_MIME = 'application/vnd.apple.mpegurl'
// What the hub's converted streams carry: H.264 and AAC in fragmented MP4 (AAC alone for audio).
const MSE_TYPES = {
  video: 'video/mp4; codecs="avc1.42E01E,mp4a.40.2"',
  audio: 'audio/mp4; codecs="mp4a.40.2"',
} as const

/** The engine forced by `localStorage['keepnet:media-engine']` (`native`, `hlsjs` or `progressive`). */
export function engineOverride(): MediaEngine | null {
  try {
    const value = window.localStorage.getItem(OVERRIDE_KEY)
    return value === 'native' || value === 'hlsjs' || value === 'progressive' ? value : null
  } catch {
    // storage can be blocked
    return null
  }
}

/** Whether the browser plays HLS by itself (Safari, iOS; some Chromium builds). */
export function canPlayNativeHls(kind: 'video' | 'audio'): boolean {
  try {
    return document.createElement(kind).canPlayType(HLS_MIME) !== ''
  } catch {
    return false
  }
}

/** A cheap check that MSE (or Safari's managed MSE) could play the converted format. */
export function canUseMse(kind: 'video' | 'audio' = 'video'): boolean {
  const w = window as unknown as { ManagedMediaSource?: typeof MediaSource; MediaSource?: typeof MediaSource }
  const ctor = w.ManagedMediaSource ?? w.MediaSource
  try {
    return typeof ctor === 'function' && ctor.isTypeSupported(MSE_TYPES[kind])
  } catch {
    return false
  }
}

/** Whether this is Apple's WebKit: Safari on macOS, and every browser on iOS (they all use it). */
export function isAppleWebKit(): boolean {
  try {
    return navigator.vendor.startsWith('Apple')
  } catch {
    return false
  }
}

/**
 * Timeouts for the hub's converted streams. The hub answers a segment only once it is fully
 * encoded, and the first one after a seek can take tens of seconds on a slow host; the playlist
 * waits on an ffprobe. hls.js's defaults would give up on both far too early.
 */
export const HLS_LOAD_POLICIES = {
  fragLoadPolicy: {
    default: {
      maxTimeToFirstByteMs: 60_000,
      maxLoadTimeMs: 120_000,
      timeoutRetry: { maxNumRetry: 1, retryDelayMs: 0, maxRetryDelayMs: 0 },
      errorRetry: { maxNumRetry: 2, retryDelayMs: 1000, maxRetryDelayMs: 8000 },
    },
  },
  playlistLoadPolicy: {
    default: {
      maxTimeToFirstByteMs: 30_000,
      maxLoadTimeMs: 30_000,
      timeoutRetry: { maxNumRetry: 1, retryDelayMs: 0, maxRetryDelayMs: 0 },
      errorRetry: { maxNumRetry: 2, retryDelayMs: 1000, maxRetryDelayMs: 8000 },
    },
  },
}

/**
 * Picks how to play a file that needs the hub's conversion. Apple's WebKit (or a browser with no
 * MediaSource) uses the browser's own HLS, which is the only one that works well there. Everywhere
 * else hls.js is the better-tested path, even where the browser also reports native HLS, as recent
 * Chromium does. Then native if that's all there is, then the progressive stream. The override
 * wins when it is set. hls.js itself says whether it is supported once it has loaded; the viewer
 * falls back from there.
 */
export function pickEngine(kind: 'video' | 'audio'): MediaEngine {
  const forced = engineOverride()
  if (forced) return forced
  const mse = canUseMse(kind)
  const native = canPlayNativeHls(kind)
  if (native && (isAppleWebKit() || !mse)) return 'native'
  if (mse) return 'hlsjs'
  if (native) return 'native'
  return 'progressive'
}
