import { FileAudio, Maximize, Pause, Play, RotateCcw, Volume2, VolumeX } from 'lucide-react'
import { useCallback, useRef, useState, type SyntheticEvent } from 'react'
import { previewStreamHref, thumbHref } from '../../../api/urls'
import { Button } from '../../../ui/Button'
import { disabledReason } from '../capabilities'
import type { ViewerProps } from '../types'
import { MetadataPanel } from './MetadataPanel'

/** `75` -> `1:15`, `3725` -> `1:02:05`. */
export function formatClock(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds < 0) return '0:00'
  const total = Math.floor(seconds)
  const h = Math.floor(total / 3600)
  const m = Math.floor((total % 3600) / 60)
  const s = total % 60
  const ss = String(s).padStart(2, '0')
  return h > 0 ? `${h}:${String(m).padStart(2, '0')}:${ss}` : `${m}:${ss}`
}

type Mode = 'direct' | 'transcode'

/**
 * Lets go of a media element's connection. Removing the element from the page doesn't stop a
 * download or a transcode in every browser, so empty it first: the request is aborted, which
 * ends the hub's ffmpeg.
 */
export function releaseMedia(media: HTMLMediaElement): void {
  try {
    media.pause()
    media.removeAttribute('src')
    media.load()
  } catch {
    // an element that is already torn down has nothing left to release
  }
}

/**
 * Plays video and audio. Formats the browser can play come straight from the raw endpoint (native
 * controls, native seeking). Anything else, or a file the player rejects, plays from the hub's
 * transcode stream. That stream has no seekable timeline, so it gets its own controls: seeking
 * restarts it at the new position with `?start=`.
 */
export function MediaViewer({ node, entry, info, capabilities, src }: ViewerProps) {
  const media = info.media
  const isVideo = info.kind === 'video'
  const canTranscode = media?.transcode === true
  // The viewer is keyed by file, so this state resets when the cursor moves.
  const [mode, setMode] = useState<Mode>(media && !media.direct_play && canTranscode ? 'transcode' : 'direct')
  const [start, setStart] = useState(0)
  const [attempt, setAttempt] = useState(0)
  const [autoPlay, setAutoPlay] = useState(false)
  const [failed, setFailed] = useState<string | null>(null)
  const [current, setCurrent] = useState(0)
  // A fragmented stream reports no duration of its own, so the probe's value is the timeline.
  const duration = media?.duration_ms ? media.duration_ms / 1000 : 0
  const [playing, setPlaying] = useState(false)
  const [muted, setMuted] = useState(false)
  const [scrub, setScrub] = useState<number | null>(null)
  const el = useRef<HTMLMediaElement | null>(null)
  const scrubRef = useRef<number | null>(null)
  // Whether the user pressed play on the original, so a fallback to the converted stream carries on.
  const wantsPlay = useRef(false)
  // A stable ref callback: its cleanup runs when the element unmounts or its key changes (a seek,
  // another file, closing quick look), and only then.
  const attach = useCallback((node: HTMLMediaElement | null) => {
    el.current = node
    return () => {
      if (node) releaseMedia(node)
      if (el.current === node) el.current = null
    }
  }, [])

  const streamSrc = previewStreamHref(node, entry.path, start)
  const activeSrc = mode === 'direct' ? src : streamSrc
  const poster = isVideo && info.thumbnail ? thumbHref(node, entry) : undefined

  const onError = () => {
    if (mode === 'direct' && canTranscode) {
      setMode('transcode')
      setStart(0)
      setAutoPlay(wantsPlay.current)
      return
    }
    setFailed(
      mode === 'transcode'
        ? 'The hub couldn’t start the converted stream. It may be busy with other conversions.'
        : (disabledReason(capabilities, 'video_transcode') ??
            'This browser can’t play this file, and the hub can’t convert it.'),
    )
  }

  const restartAt = (seconds: number) => {
    const max = duration > 0 ? duration - 0.5 : seconds
    setStart(Math.max(0, Math.min(seconds, max)))
    setCurrent(0)
    setAutoPlay(true)
    // Seeking to where the stream already starts (0 on a fresh stream) must still start it over.
    setAttempt((n) => n + 1)
    setScrub(null)
    scrubRef.current = null
  }
  const commitScrub = () => {
    if (scrubRef.current !== null) restartAt(scrubRef.current)
  }

  if (failed !== null) {
    return (
      <div className="mv-failed">
        <MetadataPanel node={node} entry={entry} tone="error" message={failed} />
        {mode === 'transcode' && (
          <Button
            onClick={() => {
              setFailed(null)
              setAttempt((n) => n + 1)
            }}
          >
            <RotateCcw size={15} aria-hidden="true" />
            Try again
          </Button>
        )}
      </div>
    )
  }

  // A new element for every source, so a restart never inherits the old one's state.
  const elementKey = `${mode}-${start}-${attempt}`
  const shared = {
    src: activeSrc,
    // A transcode costs the hub an ffmpeg, so it starts on play, not when the player mounts.
    preload: mode === 'transcode' ? ('none' as const) : ('metadata' as const),
    autoPlay,
    onError,
    onPlay: () => {
      wantsPlay.current = true
      setPlaying(true)
    },
    onPause: () => {
      wantsPlay.current = false
      setPlaying(false)
    },
    ref: attach,
  }
  const transcodeHandlers = {
    onTimeUpdate: (e: SyntheticEvent<HTMLMediaElement>) => setCurrent(e.currentTarget.currentTime),
    onEnded: () => setPlaying(false),
    muted,
  }
  const controls = mode === 'direct'
  const absolute = start + current
  const shown = scrub ?? absolute

  const player = isVideo ? (
    <video
      key={elementKey}
      {...shared}
      className="mv-video"
      poster={poster}
      controls={controls}
      playsInline
      {...(controls ? {} : transcodeHandlers)}
      onClick={controls ? undefined : () => toggle(el.current)}
      data-testid="preview-video"
    />
  ) : (
    <audio key={elementKey} {...shared} controls={controls} {...(controls ? {} : transcodeHandlers)} data-testid="preview-audio" />
  )

  return (
    <div className={`mv${isVideo ? ' is-video' : ' is-audio'}`} data-quicklook-content data-testid="media-viewer" data-mode={mode}>
      {!isVideo && (
        <div className="mv-cover">
          <FileAudio size={64} strokeWidth={1.1} aria-hidden="true" />
          <div className="mv-title">{entry.name}</div>
        </div>
      )}
      {player}
      {mode === 'transcode' && (
        <div className="mv-bar" role="group" aria-label="Playback controls">
          <button
            type="button"
            className="icon-btn"
            aria-label={playing ? 'Pause' : 'Play'}
            onClick={() => toggle(el.current)}
            data-testid="mv-play"
          >
            {playing ? <Pause size={16} aria-hidden="true" /> : <Play size={16} aria-hidden="true" />}
          </button>
          <span className="mv-time" data-testid="mv-time">
            {formatClock(shown)}
          </span>
          <input
            type="range"
            className="mv-seek"
            aria-label="Seek"
            min={0}
            max={duration > 0 ? duration : 1}
            step={0.5}
            value={Math.min(shown, duration > 0 ? duration : 1)}
            disabled={duration <= 0}
            onChange={(e) => {
              const v = Number(e.target.value)
              scrubRef.current = v
              setScrub(v)
            }}
            onPointerUp={commitScrub}
            onKeyUp={commitScrub}
            data-testid="mv-seek"
          />
          <span className="mv-time">{duration > 0 ? formatClock(duration) : '--:--'}</span>
          <button
            type="button"
            className="icon-btn"
            aria-label={muted ? 'Unmute' : 'Mute'}
            onClick={() => setMuted((m) => !m)}
          >
            {muted ? <VolumeX size={16} aria-hidden="true" /> : <Volume2 size={16} aria-hidden="true" />}
          </button>
          {isVideo && (
            <button
              type="button"
              className="icon-btn"
              aria-label="Full screen"
              onClick={() => void el.current?.requestFullscreen?.()}
            >
              <Maximize size={16} aria-hidden="true" />
            </button>
          )}
        </div>
      )}
      {mode === 'transcode' && (
        <p className="mv-note" data-testid="mv-note">
          Playing a converted stream because this browser can’t play the original. Seeking restarts it.
        </p>
      )}
    </div>
  )
}

function toggle(media: HTMLMediaElement | null) {
  if (!media) return
  if (media.paused) void media.play().catch(() => undefined)
  else media.pause()
}
