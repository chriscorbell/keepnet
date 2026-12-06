import { act, cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { MediaInfo, PreviewCapabilities, PreviewInfo } from '../../../proto/generated'
import { entry } from '../../browser/testData'
import { loadHls } from '../hls'
import type { ViewerProps } from '../types'
import { ImageViewer } from './ImageViewer'
import { MediaViewer, formatClock } from './MediaViewer'
import { MetadataPanel } from './MetadataPanel'

// jsdom doesn't implement media playback; releasing an element calls these.
beforeEach(() => {
  vi.spyOn(HTMLMediaElement.prototype, 'pause').mockImplementation(() => undefined)
  vi.spyOn(HTMLMediaElement.prototype, 'load').mockImplementation(() => undefined)
})
afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
  window.localStorage.clear()
})

// The hls.js chunk is loaded through this function; tests hand the viewer a fake instead.
vi.mock('../hls', () => ({ loadHls: vi.fn() }))

const caps: PreviewCapabilities = {
  tools: [],
  enabled: [],
  disabled: [],
  hw_accel: 'none',
  thumbnail_extensions: [],
  thumbnail_px: 320,
  text_chunk_bytes: 1024,
  text_edit_max_bytes: 4096,
}

function props(name: string, kind: PreviewInfo['kind'], media?: Partial<MediaInfo>, src?: string): ViewerProps {
  const file = entry(name, { size: 100, mtime_ms: 7 }, '/m')
  return {
    node: 'node-a',
    entry: file,
    info: {
      node: 'node-a',
      entry: file,
      kind,
      thumbnail: kind === 'video',
      media: media ? { direct_play: true, transcode: true, ...media } : undefined,
    },
    capabilities: caps,
    src: src ?? `/api/v1/nodes/node-a/raw/m/${name}`,
  }
}

describe('ImageViewer', () => {
  it('shows the image through <img> and toggles actual size', () => {
    render(<ImageViewer {...props('logo.svg', 'image')} />)
    const img = screen.getByTestId('preview-image') as HTMLImageElement
    expect(img.tagName).toBe('IMG')
    expect(img.getAttribute('src')).toBe('/api/v1/nodes/node-a/raw/m/logo.svg')
    expect(screen.getByTestId('image-viewer').className).not.toContain('is-actual')
    fireEvent.click(screen.getByTestId('image-zoom'))
    expect(screen.getByTestId('image-viewer').className).toContain('is-actual')
    expect(screen.getByTestId('image-zoom').getAttribute('aria-label')).toBe('Fit to window')
    fireEvent.click(img)
    expect(screen.getByTestId('image-viewer').className).not.toContain('is-actual')
  })

  it('says so when the image can’t be shown, and keeps the download', () => {
    render(<ImageViewer {...props('bad.heic', 'converted_image', undefined, '/api/v1/nodes/node-a/preview/image/m/bad.heic?v=100-7')} />)
    fireEvent.error(screen.getByTestId('preview-image'))
    expect(screen.getByTestId('preview-message').textContent).toContain('couldn’t convert')
    expect(screen.getByTestId('preview-download-button')).toBeTruthy()
  })
})

describe('MediaViewer', () => {
  it('plays a direct-play file from the raw endpoint with native controls and a thumbnail poster', () => {
    render(<MediaViewer {...props('clip.mp4', 'video', { direct_play: true, duration_ms: 60_000 })} />)
    const video = screen.getByTestId('preview-video') as HTMLVideoElement
    expect(video.getAttribute('src')).toBe('/api/v1/nodes/node-a/raw/m/clip.mp4')
    expect(video.controls).toBe(true)
    expect(video.getAttribute('poster')).toBe('/api/v1/nodes/node-a/thumb/m/clip.mp4?v=100-7')
    expect(screen.queryByTestId('mv-seek')).toBeNull()
  })

  it('starts on the transcode stream when the browser can’t play the original', () => {
    render(<MediaViewer {...props('movie.mkv', 'video', { direct_play: false, transcode: true, duration_ms: 90_000 })} />)
    const video = screen.getByTestId('preview-video') as HTMLVideoElement
    expect(video.getAttribute('src')).toBe('/api/v1/nodes/node-a/preview/stream/m/movie.mkv?start=0')
    expect(video.controls).toBe(false)
    expect(screen.getByTestId('media-viewer').getAttribute('data-mode')).toBe('progressive')
    expect(screen.getByTestId('mv-note')).toBeTruthy()
  })

  it('falls back to the transcode stream when the player errors on a direct-play file', () => {
    render(<MediaViewer {...props('odd.mp4', 'video', { direct_play: true, transcode: true, duration_ms: 10_000 })} />)
    fireEvent.error(screen.getByTestId('preview-video'))
    expect((screen.getByTestId('preview-video') as HTMLVideoElement).getAttribute('src')).toBe(
      '/api/v1/nodes/node-a/preview/stream/m/odd.mp4?start=0',
    )
  })

  it('has nothing to fall back to when the hub can’t transcode', () => {
    render(<MediaViewer {...props('odd.mp4', 'video', { direct_play: true, transcode: false })} />)
    fireEvent.error(screen.getByTestId('preview-video'))
    expect(screen.getByTestId('preview-message').textContent).toMatch(/can’t play this file/)
    expect(screen.queryByTestId('preview-video')).toBeNull()
  })

  it('seeking a transcoded stream restarts it at the new time and shows absolute time', () => {
    render(<MediaViewer {...props('movie.mkv', 'video', { direct_play: false, transcode: true, duration_ms: 120_000 })} />)
    const seek = screen.getByTestId('mv-seek') as HTMLInputElement
    expect(seek.max).toBe('120')
    fireEvent.change(seek, { target: { value: '75' } })
    // Dragging only moves the thumb; the stream restarts when the user lets go.
    expect((screen.getByTestId('preview-video') as HTMLVideoElement).getAttribute('src')).toContain('start=0')
    expect(screen.getByTestId('mv-time').textContent).toBe('1:15')
    fireEvent.pointerUp(seek)
    const video = screen.getByTestId('preview-video') as HTMLVideoElement
    expect(video.getAttribute('src')).toBe('/api/v1/nodes/node-a/preview/stream/m/movie.mkv?start=75')
    expect(video.autoplay).toBe(true)

    // The new element starts at 0; the display adds the offset back.
    act(() => {
      Object.defineProperty(video, 'currentTime', { configurable: true, value: 5 })
      fireEvent.timeUpdate(video)
    })
    expect(screen.getByTestId('mv-time').textContent).toBe('1:20')
  })

  it('shows audio with an audio element and a cover, not a video', () => {
    render(<MediaViewer {...props('song.flac', 'audio', { direct_play: true })} />)
    expect(screen.getByTestId('preview-audio').tagName).toBe('AUDIO')
    expect(screen.queryByTestId('preview-video')).toBeNull()
  })

  it('marks itself as owning the keyboard', () => {
    render(<MediaViewer {...props('clip.mp4', 'video', { direct_play: true })} />)
    expect(screen.getByTestId('media-viewer').hasAttribute('data-quicklook-content')).toBe(true)
  })

  it('formats clock times', () => {
    expect(formatClock(0)).toBe('0:00')
    expect(formatClock(75)).toBe('1:15')
    expect(formatClock(3725)).toBe('1:02:05')
    expect(formatClock(Number.NaN)).toBe('0:00')
  })
})

describe('MediaViewer connections', () => {
  let paused: HTMLMediaElement[]
  let loaded: HTMLMediaElement[]
  beforeEach(() => {
    paused = []
    loaded = []
    vi.spyOn(HTMLMediaElement.prototype, 'pause').mockImplementation(function (this: HTMLMediaElement) {
      paused.push(this)
    })
    vi.spyOn(HTMLMediaElement.prototype, 'load').mockImplementation(function (this: HTMLMediaElement) {
      loaded.push(this)
    })
  })

  it('stops the stream when the viewer goes away (quick look closed, another file picked)', () => {
    const { unmount } = render(<MediaViewer {...props('movie.mkv', 'video', { direct_play: false, transcode: true, duration_ms: 90_000 })} />)
    const video = screen.getByTestId('preview-video') as HTMLVideoElement
    expect(video.hasAttribute('src')).toBe(true)
    unmount()
    // An element emptied like this makes the browser abort the request, which ends the hub's ffmpeg.
    expect(video.hasAttribute('src')).toBe(false)
    expect(paused).toContain(video)
    expect(loaded).toContain(video)
  })

  it('releases a direct-play file too', () => {
    const { unmount } = render(<MediaViewer {...props('song.flac', 'audio', { direct_play: true })} />)
    const audio = screen.getByTestId('preview-audio') as HTMLAudioElement
    unmount()
    expect(audio.hasAttribute('src')).toBe(false)
    expect(loaded).toContain(audio)
  })

  it('doesn’t touch the element on ordinary re-renders', () => {
    const p = props('movie.mkv', 'video', { direct_play: false, transcode: true, duration_ms: 90_000 })
    const { rerender } = render(<MediaViewer {...p} />)
    const video = screen.getByTestId('preview-video') as HTMLVideoElement
    fireEvent.play(video)
    fireEvent.timeUpdate(video)
    rerender(<MediaViewer {...p} />)
    expect(screen.getByTestId('preview-video')).toBe(video)
    expect(video.hasAttribute('src')).toBe(true)
    expect(loaded).toEqual([])
  })

  it('doesn’t start a transcode just by opening the file', () => {
    render(<MediaViewer {...props('movie.mkv', 'video', { direct_play: false, transcode: true, duration_ms: 90_000 })} />)
    const video = screen.getByTestId('preview-video') as HTMLVideoElement
    expect(video.getAttribute('preload')).toBe('none')
    expect(video.autoplay).toBe(false)
    expect(video.getAttribute('poster')).toBe('/api/v1/nodes/node-a/thumb/m/movie.mkv?v=100-7')
  })

  it('keeps metadata preloading for direct play', () => {
    render(<MediaViewer {...props('clip.mp4', 'video', { direct_play: true })} />)
    expect(screen.getByTestId('preview-video').getAttribute('preload')).toBe('metadata')
  })

  it('seeking to the position the stream already starts at still starts it over', () => {
    render(<MediaViewer {...props('movie.mkv', 'video', { direct_play: false, transcode: true, duration_ms: 120_000 })} />)
    const first = screen.getByTestId('preview-video') as HTMLVideoElement
    const seek = screen.getByTestId('mv-seek') as HTMLInputElement
    fireEvent.change(seek, { target: { value: '30' } })
    fireEvent.change(seek, { target: { value: '0' } })
    fireEvent.pointerUp(seek)
    const second = screen.getByTestId('preview-video') as HTMLVideoElement
    expect(second.getAttribute('src')).toContain('start=0')
    expect(second).not.toBe(first)
    expect(second.autoplay).toBe(true)
    expect(first.hasAttribute('src')).toBe(false)
  })

  it('carries on playing after the fallback only if the user had pressed play', () => {
    const p = props('odd.mp4', 'video', { direct_play: true, transcode: true, duration_ms: 10_000 })
    const { unmount } = render(<MediaViewer {...p} />)
    fireEvent.error(screen.getByTestId('preview-video'))
    expect((screen.getByTestId('preview-video') as HTMLVideoElement).autoplay).toBe(false)
    unmount()

    render(<MediaViewer {...p} />)
    fireEvent.play(screen.getByTestId('preview-video'))
    fireEvent.error(screen.getByTestId('preview-video'))
    expect(screen.getByTestId('media-viewer').getAttribute('data-mode')).toBe('progressive')
    expect((screen.getByTestId('preview-video') as HTMLVideoElement).autoplay).toBe(true)
  })

  it('doesn’t autoplay the fallback after the user paused', () => {
    render(<MediaViewer {...props('odd.mp4', 'video', { direct_play: true, transcode: true, duration_ms: 10_000 })} />)
    const video = screen.getByTestId('preview-video')
    fireEvent.play(video)
    fireEvent.pause(video)
    fireEvent.error(video)
    expect((screen.getByTestId('preview-video') as HTMLVideoElement).autoplay).toBe(false)
  })
})

describe('MetadataPanel', () => {
  it('lists the facts and downloads a file', () => {
    render(
      <MetadataPanel
        node="node-a"
        entry={entry('link.txt', { size: 2048, mtime_ms: 1_700_000_000_000, is_symlink: true, link_target: '/etc/hosts' }, '/m')}
        message="No preview for this type."
      />,
    )
    const panel = screen.getByTestId('preview-metadata')
    expect(panel.textContent).toContain('2 KB')
    expect(panel.textContent).toContain('/m/link.txt')
    expect(panel.textContent).toContain('/etc/hosts')
    expect(panel.textContent).toContain('node-a')
    expect(screen.getByTestId('preview-download-button').getAttribute('href')).toBe('/api/v1/nodes/node-a/raw/m/link.txt?download=1')
  })

  it('downloads a folder as a zip, and offers nothing while the node is offline', () => {
    const { rerender } = render(<MetadataPanel node="node-a" entry={entry('pics', { kind: 'dir', category: 'folder' }, '/m')} />)
    expect(screen.getByTestId('preview-download-button').getAttribute('href')).toContain('/zip?path=%2Fm%2Fpics')
    rerender(<MetadataPanel node="node-a" entry={entry('pics', { kind: 'dir', category: 'folder' }, '/m')} offline />)
    expect(screen.queryByTestId('preview-download-button')).toBeNull()
  })
})

type Handler = (event: string, data: unknown) => void

/** Just enough of hls.js for the viewer: records what it was asked and lets a test fire events. */
class FakeHls {
  static instances: FakeHls[] = []
  static supported = true
  static isSupported() {
    return FakeHls.supported
  }
  static Events = { MANIFEST_PARSED: 'hlsManifestParsed', ERROR: 'hlsError' }
  handlers = new Map<string, Handler>()
  attachMedia = vi.fn()
  loadSource = vi.fn()
  startLoad = vi.fn()
  destroy = vi.fn()
  constructor(public config: Record<string, unknown>) {
    FakeHls.instances.push(this)
  }
  on(event: string, handler: Handler) {
    this.handlers.set(event, handler)
  }
  emit(event: string, data?: unknown) {
    act(() => this.handlers.get(event)?.(event, data))
  }
}

const MKV = { direct_play: false, transcode: true, duration_ms: 90_000 }
const PLAYLIST = '/api/v1/nodes/node-a/preview/hls/m/movie.mkv?v=100-7'
const modeOf = () => screen.getByTestId('media-viewer').getAttribute('data-mode')

function stubNativeHls() {
  vi.spyOn(HTMLMediaElement.prototype, 'canPlayType').mockImplementation((type) =>
    type === 'application/vnd.apple.mpegurl' ? 'maybe' : '',
  )
}
function stubMse(isTypeSupported: (type: string) => boolean = () => true) {
  vi.stubGlobal('MediaSource', Object.assign(function MediaSource() {}, { isTypeSupported }))
}
function stubVendor(vendor: string) {
  vi.spyOn(window.navigator, 'vendor', 'get').mockReturnValue(vendor)
}
async function hlsInstance(index = 0): Promise<FakeHls> {
  await vi.waitFor(() => expect(FakeHls.instances.length).toBeGreaterThan(index))
  const instance = FakeHls.instances[index]
  if (!instance) throw new Error('no hls.js instance')
  return instance
}

describe('MediaViewer HLS engines', () => {
  beforeEach(() => {
    FakeHls.instances = []
    FakeHls.supported = true
    vi.mocked(loadHls).mockResolvedValue(FakeHls as unknown as Awaited<ReturnType<typeof loadHls>>)
  })

  it('plays natively on Apple WebKit: the playlist as the source, the browser’s own controls', () => {
    stubNativeHls()
    stubVendor('Apple Computer, Inc.')
    render(<MediaViewer {...props('movie.mkv', 'video', MKV)} />)
    const video = screen.getByTestId('preview-video') as HTMLVideoElement
    expect(modeOf()).toBe('hls-native')
    expect(video.getAttribute('src')).toBe(PLAYLIST)
    expect(video.controls).toBe(true)
    // Not 'metadata': Safari would fetch the init and first segment on open, and start a conversion.
    expect(video.getAttribute('preload')).toBe('none')
    expect(video.autoplay).toBe(false)
    expect(video.getAttribute('poster')).toBe('/api/v1/nodes/node-a/thumb/m/movie.mkv?v=100-7')
    // No custom seek bar: the browser seeks natively, and nothing is restarted with ?start=.
    expect(screen.queryByTestId('mv-seek')).toBeNull()
    expect(screen.getByTestId('mv-note').textContent).toBe(
      'Playing a converted stream because this browser can’t play the original.',
    )
    expect(loadHls).not.toHaveBeenCalled()
  })

  it('uses an audio element for converted audio', () => {
    stubNativeHls()
    stubVendor('Apple Computer, Inc.')
    render(<MediaViewer {...props('song.wma', 'audio', MKV)} />)
    const audio = screen.getByTestId('preview-audio') as HTMLAudioElement
    expect(audio.getAttribute('src')).toBe('/api/v1/nodes/node-a/preview/hls/m/song.wma?v=100-7')
    expect(audio.controls).toBe(true)
  })

  it('uses hls.js where MediaSource works, loads it on open, and starts downloading segments on play', async () => {
    stubMse()
    render(<MediaViewer {...props('movie.mkv', 'video', MKV)} />)
    const video = screen.getByTestId('preview-video') as HTMLVideoElement
    expect(modeOf()).toBe('hls-js')
    expect(video.hasAttribute('src')).toBe(false)
    expect(video.controls).toBe(true)
    const hls = await hlsInstance()
    expect(hls.attachMedia).toHaveBeenCalledWith(video)
    expect(hls.loadSource).toHaveBeenCalledWith(PLAYLIST)
    expect(hls.config).toMatchObject({ autoStartLoad: false, enableWorker: false })
    // The hub answers a segment only when it's encoded, so the fragment timeouts are generous.
    expect(hls.config).toMatchObject({
      fragLoadPolicy: { default: { maxTimeToFirstByteMs: 60_000, maxLoadTimeMs: 120_000 } },
      playlistLoadPolicy: { default: { maxTimeToFirstByteMs: 30_000 } },
    })
    // Opening the file loads the playlist only (the hub probes the file for it); no segment, and so
    // no conversion, before play.
    hls.emit('hlsManifestParsed')
    expect(hls.startLoad).not.toHaveBeenCalled()
    fireEvent.play(video)
    expect(hls.startLoad).toHaveBeenCalledTimes(1)
    fireEvent(video, new Event('seeking'))
    expect(hls.startLoad).toHaveBeenCalledTimes(1)
  })

  it('starts loading on a seek made before play, and waits for the playlist to parse', async () => {
    stubMse()
    render(<MediaViewer {...props('movie.mkv', 'video', MKV)} />)
    const video = screen.getByTestId('preview-video') as HTMLVideoElement
    const hls = await hlsInstance()
    Object.defineProperty(video, 'currentTime', { configurable: true, value: 21 })
    fireEvent(video, new Event('seeking'))
    expect(hls.startLoad).not.toHaveBeenCalled()
    hls.emit('hlsManifestParsed')
    expect(hls.startLoad).toHaveBeenCalledWith(21)
  })

  it('doesn’t load hls.js for a file the browser plays directly', () => {
    stubMse()
    render(<MediaViewer {...props('clip.mp4', 'video', { direct_play: true })} />)
    expect(modeOf()).toBe('direct')
    expect(loadHls).not.toHaveBeenCalled()
  })

  it('prefers the browser’s own HLS over hls.js only on Apple WebKit', () => {
    stubNativeHls()
    stubMse()
    stubVendor('Apple Computer, Inc.')
    render(<MediaViewer {...props('movie.mkv', 'video', MKV)} />)
    expect(modeOf()).toBe('hls-native')
  })

  it('prefers hls.js in Chromium even though it reports native HLS', () => {
    stubNativeHls()
    stubMse()
    stubVendor('Google Inc.')
    render(<MediaViewer {...props('movie.mkv', 'video', MKV)} />)
    expect(modeOf()).toBe('hls-js')
  })

  it('uses native HLS in a browser that has no MediaSource, whoever made it', () => {
    stubNativeHls()
    stubVendor('')
    render(<MediaViewer {...props('movie.mkv', 'video', MKV)} />)
    expect(modeOf()).toBe('hls-native')
  })

  it('checks the audio codec, not H.264, for audio files', async () => {
    const asked: string[] = []
    stubMse((type) => {
      asked.push(type)
      return type.startsWith('audio/mp4')
    })
    render(<MediaViewer {...props('song.wma', 'audio', MKV)} />)
    expect(modeOf()).toBe('hls-js')
    expect(asked).toEqual(['audio/mp4; codecs="mp4a.40.2"'])
    await hlsInstance()
  })

  it('starts loading when play was pressed before the hls.js chunk arrived', async () => {
    stubMse()
    let resolve: (hls: unknown) => void = () => undefined
    vi.mocked(loadHls).mockReturnValue(new Promise((r) => (resolve = r as typeof resolve)) as ReturnType<typeof loadHls>)
    render(<MediaViewer {...props('movie.mkv', 'video', MKV)} />)
    const video = screen.getByTestId('preview-video') as HTMLVideoElement
    // Nothing listens yet, so this `play` event is the only one the viewer will ever see.
    fireEvent.play(video)
    resolve(FakeHls)
    const hls = await hlsInstance()
    expect(hls.startLoad).not.toHaveBeenCalled()
    hls.emit('hlsManifestParsed')
    expect(hls.startLoad).toHaveBeenCalledTimes(1)
  })

  it('replaces the element when the file changes on disk', async () => {
    stubMse()
    const p = props('movie.mkv', 'video', MKV)
    const { rerender } = render(<MediaViewer {...p} />)
    const first = await hlsInstance()
    const video = screen.getByTestId('preview-video')
    rerender(<MediaViewer {...p} entry={{ ...p.entry, size: p.entry.size + 1 }} />)
    const second = await hlsInstance(1)
    expect(screen.getByTestId('preview-video')).not.toBe(video)
    expect(first.destroy).toHaveBeenCalled()
    expect(second.loadSource).toHaveBeenCalledWith(expect.stringContaining('?v=101-'))
  })

  it('destroys hls.js and lets go of the element when the viewer goes away', async () => {
    stubMse()
    const { unmount } = render(<MediaViewer {...props('movie.mkv', 'video', MKV)} />)
    const video = screen.getByTestId('preview-video') as HTMLVideoElement
    const hls = await hlsInstance()
    const load = vi.mocked(HTMLMediaElement.prototype.load)
    unmount()
    expect(hls.destroy).toHaveBeenCalledTimes(1)
    expect(load.mock.contexts).toContain(video)
    expect(video.hasAttribute('src')).toBe(false)
  })

  it('doesn’t attach hls.js to an element that went away while the chunk loaded', async () => {
    stubMse()
    let resolve: (hls: unknown) => void = () => undefined
    vi.mocked(loadHls).mockReturnValue(new Promise((r) => (resolve = r as typeof resolve)) as ReturnType<typeof loadHls>)
    const { unmount } = render(<MediaViewer {...props('movie.mkv', 'video', MKV)} />)
    unmount()
    resolve(FakeHls)
    await new Promise((r) => setTimeout(r, 0))
    expect(FakeHls.instances).toEqual([])
  })

  it('reloads the playlist once after a fatal hls.js error, then falls back to the progressive stream', async () => {
    stubMse()
    render(<MediaViewer {...props('movie.mkv', 'video', MKV)} />)
    const first = await hlsInstance()
    // A non-fatal error is hls.js's own business.
    first.emit('hlsError', { fatal: false })
    expect(FakeHls.instances).toHaveLength(1)

    const video = screen.getByTestId('preview-video') as HTMLVideoElement
    fireEvent.play(video)
    Object.defineProperty(video, 'currentTime', { configurable: true, value: 12.5 })
    first.emit('hlsError', { fatal: true })
    const second = await hlsInstance(1)
    expect(first.destroy).toHaveBeenCalled()
    expect(modeOf()).toBe('hls-js')
    expect(second.loadSource).toHaveBeenCalledWith(PLAYLIST)
    // It carries on from where it stopped, and keeps playing because the user had pressed play.
    expect(second.config).toMatchObject({ startPosition: 12.5 })
    expect((screen.getByTestId('preview-video') as HTMLVideoElement).autoplay).toBe(true)

    second.emit('hlsError', { fatal: true })
    expect(modeOf()).toBe('progressive')
    expect(screen.getByTestId('preview-video').getAttribute('src')).toBe(
      '/api/v1/nodes/node-a/preview/stream/m/movie.mkv?start=12.5',
    )
    expect(screen.getByTestId('mv-seek')).toBeTruthy()
    expect(second.destroy).toHaveBeenCalled()

    // And if that fails too, the usual failure panel.
    fireEvent.error(screen.getByTestId('preview-video'))
    expect(screen.getByTestId('preview-message').textContent).toMatch(/couldn’t start the converted stream/)
  })

  it('counts one failure once when hls.js and the element both report it', async () => {
    stubMse()
    render(<MediaViewer {...props('movie.mkv', 'video', MKV)} />)
    const first = await hlsInstance()
    const video = screen.getByTestId('preview-video')
    // Both land before React replaces the element, as they can in a browser.
    act(() => {
      first.handlers.get('hlsError')?.('hlsError', { fatal: true })
      fireEvent.error(video)
    })
    await hlsInstance(1)
    expect(modeOf()).toBe('hls-js')
  })

  it('ignores an error from an hls.js instance whose element is already gone', async () => {
    stubMse()
    render(<MediaViewer {...props('movie.mkv', 'video', MKV)} />)
    const first = await hlsInstance()
    first.emit('hlsError', { fatal: true })
    const second = await hlsInstance(1)
    // Releasing the old element detaches its MediaSource, which hls.js reports as a fatal error.
    first.emit('hlsError', { fatal: true })
    expect(modeOf()).toBe('hls-js')
    expect(FakeHls.instances).toHaveLength(2)
    expect(second.destroy).not.toHaveBeenCalled()
  })

  it('reloads a native HLS stream once after an element error, then falls back', () => {
    stubNativeHls()
    render(<MediaViewer {...props('movie.mkv', 'video', MKV)} />)
    const first = screen.getByTestId('preview-video')
    fireEvent.error(first)
    const second = screen.getByTestId('preview-video')
    expect(second).not.toBe(first)
    expect(modeOf()).toBe('hls-native')
    expect(second.getAttribute('src')).toBe(PLAYLIST)
    fireEvent.error(second)
    expect(modeOf()).toBe('progressive')
    expect(screen.getByTestId('preview-video').getAttribute('src')).toContain('/preview/stream/m/movie.mkv')
  })

  it('resumes a reloaded native stream where it stopped', () => {
    stubNativeHls()
    render(<MediaViewer {...props('movie.mkv', 'video', MKV)} />)
    const first = screen.getByTestId('preview-video') as HTMLVideoElement
    Object.defineProperty(first, 'currentTime', { configurable: true, value: 40 })
    fireEvent.error(first)
    const second = screen.getByTestId('preview-video') as HTMLVideoElement
    let time = 0
    Object.defineProperty(second, 'currentTime', { configurable: true, get: () => time, set: (v: number) => (time = v) })
    fireEvent.loadedMetadata(second)
    expect(time).toBe(40)
  })

  it('falls straight back to the progressive stream when hls.js can’t run here', async () => {
    stubMse()
    FakeHls.supported = false
    render(<MediaViewer {...props('movie.mkv', 'video', MKV)} />)
    await vi.waitFor(() => expect(modeOf()).toBe('progressive'))
    expect(FakeHls.instances).toEqual([])
  })

  it('falls back to the progressive stream when the hls.js chunk can’t be loaded', async () => {
    stubMse()
    vi.mocked(loadHls).mockRejectedValue(new Error('offline'))
    render(<MediaViewer {...props('movie.mkv', 'video', MKV)} />)
    await vi.waitFor(() => expect(modeOf()).toBe('progressive'))
  })

  it('uses HLS, not the progressive stream, when a direct-play file errors', () => {
    stubNativeHls()
    render(<MediaViewer {...props('odd.mp4', 'video', { direct_play: true, transcode: true, duration_ms: 10_000 })} />)
    expect(modeOf()).toBe('direct')
    fireEvent.error(screen.getByTestId('preview-video'))
    expect(modeOf()).toBe('hls-native')
    expect(screen.getByTestId('preview-video').getAttribute('src')).toBe(
      '/api/v1/nodes/node-a/preview/hls/m/odd.mp4?v=100-7',
    )
  })

  describe('the keepnet:media-engine override', () => {
    it('forces the progressive stream even where HLS would work', () => {
      stubNativeHls()
      stubMse()
      window.localStorage.setItem('keepnet:media-engine', 'progressive')
      render(<MediaViewer {...props('movie.mkv', 'video', MKV)} />)
      expect(modeOf()).toBe('progressive')
    })

    it('forces hls.js over the browser’s own HLS', async () => {
      stubNativeHls()
      stubMse()
      window.localStorage.setItem('keepnet:media-engine', 'hlsjs')
      render(<MediaViewer {...props('movie.mkv', 'video', MKV)} />)
      expect(modeOf()).toBe('hls-js')
      await hlsInstance()
    })

    it('forces native HLS even when the browser doesn’t claim support', () => {
      window.localStorage.setItem('keepnet:media-engine', 'native')
      render(<MediaViewer {...props('movie.mkv', 'video', MKV)} />)
      expect(modeOf()).toBe('hls-native')
    })

    it('ignores a value it doesn’t know', () => {
      window.localStorage.setItem('keepnet:media-engine', 'flash')
      render(<MediaViewer {...props('movie.mkv', 'video', MKV)} />)
      expect(modeOf()).toBe('progressive')
    })

    it('still plays when storage is blocked', () => {
      vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => {
        throw new Error('blocked')
      })
      stubNativeHls()
      render(<MediaViewer {...props('movie.mkv', 'video', MKV)} />)
      expect(modeOf()).toBe('hls-native')
    })
  })
})
