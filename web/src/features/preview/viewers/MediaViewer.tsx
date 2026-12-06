import { FileAudio, Maximize, Pause, Play, RotateCcw, Volume2, VolumeX } from 'lucide-react'
import { useCallback, useEffect, useEffectEvent, useRef, useState, type SyntheticEvent } from 'react'
import { previewHlsHref, previewStreamHref, thumbHref } from '../../../api/urls'
import { Button } from '../../../ui/Button'
import { disabledReason } from '../capabilities'
import { loadHls } from '../hls'
import { HLS_LOAD_POLICIES, pickEngine } from '../mediaEngine'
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

type Engine = 'direct' | 'native' | 'hlsjs' | 'progressive'

const MODE_NAMES: Record<Engine, string> = {
  direct: 'direct',
  native: 'hls-native',
  hlsjs: 'hls-js',
  progressive: 'progressive',
}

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
 * HLS playlist: natively where the browser has HLS (Safari, iOS), through hls.js (loaded on
 * demand) where it has MediaSource, with the browser's own controls and seeking either way. The
 * old progressive transcode stream is the last resort: it has no seekable timeline, so it gets
 * its own controls, and seeking restarts it at the new position with `?start=`.
 */
export function MediaViewer({ node, entry, info, capabilities, src }: ViewerProps) {
  const media = info.media
  const isVideo = info.kind === 'video'
  const canTranscode = media?.transcode === true
  // The viewer is keyed by file, so this state resets when the cursor moves.
  const [engine, setEngine] = useState<Engine>(() =>
    media && !media.direct_play && canTranscode ? pickEngine(isVideo ? 'video' : 'audio') : 'direct',
  )
  // Where a converted stream starts: `?start=` for the progressive one, the resume point for HLS.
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
  // How many times the playlist has been reloaded after an error, and the element that failure was
  // already handled for (an hls.js error and the element's own `error` can both fire).
  const hlsReloads = useRef(0)
  const handled = useRef<string | null>(null)
  // A stable ref callback: its cleanup runs when the element unmounts or its key changes (a seek,
  // another file, closing quick look), and only then.
  const attach = useCallback((node: HTMLMediaElement | null) => {
    el.current = node
    return () => {
      if (node) releaseMedia(node)
      if (el.current === node) el.current = null
    }
  }, [])

  const hls = engine === 'native' || engine === 'hlsjs'
  const hlsSrc = hls ? previewHlsHref(node, entry.path, entry) : ''
  const activeSrc = engine === 'direct' ? src : engine === 'progressive' ? previewStreamHref(node, entry.path, start) : hlsSrc
  const poster = isVideo && info.thumbnail ? thumbHref(node, entry) : undefined
  // A new element for every source, so a restart never inherits the old one's state. The file's
  // version is part of it: a file that changed on disk is a different stream, not a seek.
  const elementKey = `${engine}-${start}-${attempt}-${entry.size}-${entry.mtime_ms ?? 0}`

  // Something went wrong with an HLS stream: reload the playlist once where it stopped; if that
  // fails too (or hls.js can't run here), use the progressive stream from the same spot.
  const hlsFailed = (cannotRun: boolean) => {
    if (handled.current === elementKey) return
    handled.current = elementKey
    const at = el.current && el.current.currentTime > 0 ? el.current.currentTime : start
    setAutoPlay(wantsPlay.current)
    setStart(at)
    if (!cannotRun && hlsReloads.current < 1) {
      hlsReloads.current += 1
      setAttempt((n) => n + 1)
      return
    }
    setEngine('progressive')
    setCurrent(0)
  }
  // The same, for the hls.js callbacks that outlive a render.
  const hlsFailedFromEffect = useEffectEvent((cannotRun: boolean) => hlsFailed(cannotRun))

  // hls.js: the chunk is loaded when the file opens, attached to the element, and destroyed with
  // it. Opening a file fetches the playlist (the hub probes the file for it) but no segment:
  // startLoad waits for play or a seek, so browsing past a video never starts a conversion.
  useEffect(() => {
    if (engine !== 'hlsjs') return
    const video = el.current
    if (!video) return
    let cancelled = false
    let instance: InstanceType<Awaited<ReturnType<typeof loadHls>>> | null = null
    let detach = () => undefined
    loadHls()
      .then((Hls) => {
        if (cancelled) return
        if (!Hls.isSupported()) {
          hlsFailedFromEffect(true)
          return
        }
        // No worker: the app's CSP doesn't allow blob workers, and these streams need no remuxing.
        const hlsJs = new Hls({
          ...HLS_LOAD_POLICIES,
          autoStartLoad: false,
          enableWorker: false,
          startPosition: start > 0 ? start : -1,
        })
        instance = hlsJs
        let wanted = false
        let parsed = false
        let started = false
        const begin = () => {
          if (started || !wanted || !parsed) return
          started = true
          hlsJs.startLoad(video.currentTime > 0 ? video.currentTime : start > 0 ? start : -1)
        }
        const want = () => {
          wanted = true
          begin()
        }
        hlsJs.on(Hls.Events.MANIFEST_PARSED, () => {
          parsed = true
          begin()
        })
        hlsJs.on(Hls.Events.ERROR, (_event, data) => {
          // Letting go of the element (a reload, another file) detaches its MediaSource, which hls.js
          // reports as an error before it is destroyed: only the element on screen counts.
          if (data.fatal && el.current === video) hlsFailedFromEffect(false)
        })
        video.addEventListener('play', want)
        video.addEventListener('seeking', want)
        detach = () => {
          video.removeEventListener('play', want)
          video.removeEventListener('seeking', want)
        }
        hlsJs.attachMedia(video)
        hlsJs.loadSource(hlsSrc)
        // The user may have pressed play before this chunk arrived, when nothing was listening.
        if (autoPlay || wantsPlay.current || !video.paused) want()
      })
      .catch(() => {
        if (!cancelled) hlsFailedFromEffect(true)
      })
    return () => {
      cancelled = true
      detach()
      instance?.destroy()
    }
    // The element is new for every elementKey, so this runs once per element.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [elementKey, hlsSrc])

  const onError = () => {
    if (engine === 'direct' && canTranscode) {
      setEngine(pickEngine(isVideo ? 'video' : 'audio'))
      setStart(0)
      setAutoPlay(wantsPlay.current)
      return
    }
    if (hls) {
      hlsFailed(false)
      return
    }
    setFailed(
      engine === 'progressive'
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
        {engine === 'progressive' && (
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

  const shared = {
    src: engine === 'hlsjs' ? undefined : activeSrc,
    // A converted stream costs the hub an ffmpeg, so it starts on play, not when the player mounts.
    // Native HLS with `metadata` would fetch the init and first segment on open in Safari; the
    // poster still shows. (hls.js has no source until it attaches, and loads nothing until play.)
    preload: engine === 'progressive' || engine === 'native' ? ('none' as const) : ('metadata' as const),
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
    // Native HLS starts at the beginning; carry on from where a reload stopped.
    onLoadedMetadata: (e: SyntheticEvent<HTMLMediaElement>) => {
      if (engine === 'native' && start > 0 && e.currentTarget.currentTime < 0.5) e.currentTarget.currentTime = start
    },
    ref: attach,
  }
  const transcodeHandlers = {
    onTimeUpdate: (e: SyntheticEvent<HTMLMediaElement>) => setCurrent(e.currentTarget.currentTime),
    onEnded: () => setPlaying(false),
    muted,
  }
  const controls = engine !== 'progressive'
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
    <div className={`mv${isVideo ? ' is-video' : ' is-audio'}`} data-quicklook-content data-testid="media-viewer" data-mode={MODE_NAMES[engine]}>
      {!isVideo && (
        <div className="mv-cover">
          <FileAudio size={64} strokeWidth={1.1} aria-hidden="true" />
          <div className="mv-title">{entry.name}</div>
        </div>
      )}
      {player}
      {engine === 'progressive' && (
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
      {engine !== 'direct' && (
        <p className="mv-note" data-testid="mv-note">
          Playing a converted stream because this browser can’t play the original.
          {engine === 'progressive' && ' Seeking restarts it.'}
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
