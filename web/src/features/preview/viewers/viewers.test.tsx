import { act, cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { MediaInfo, PreviewCapabilities, PreviewInfo } from '../../../proto/generated'
import { entry } from '../../browser/testData'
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
})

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
    expect(screen.getByTestId('image-zoom').getAttribute('aria-label')).toBe('Fit to panel')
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
    expect(screen.getByTestId('media-viewer').getAttribute('data-mode')).toBe('transcode')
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
    expect(screen.getByTestId('media-viewer').getAttribute('data-mode')).toBe('transcode')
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
