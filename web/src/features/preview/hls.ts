import type Hls from 'hls.js'

/**
 * Loads the light build of hls.js (no subtitles, alternate audio, DRM or ads: the hub's playlists
 * need none of them) the first time a converted file is opened. It's a separate chunk, so the
 * initial bundle never carries it, and it stays a function of its own so tests can replace it.
 */
export async function loadHls(): Promise<typeof Hls> {
  return (await import('hls.js/light')).default
}
