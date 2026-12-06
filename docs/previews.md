# Previews

Double-click a file (or select it and press Space or Enter) to open it in quick
look, a large viewer over the window, and see thumbnails in the grid. Left and
Right step through the folder's files, and Space or Escape closes it. Its (i)
button shows the file's details beside the content. A single click only selects; to download,
use quick look's download button, the toolbar's Download, the file's actions menu
or Cmd/Ctrl+Enter. The hub makes every preview: it fetches the bytes
from the agent, converts them with external tools where the browser can't show the
file itself, and caches the results.

Every tool is optional. When one is missing, the previews that need it are
turned off, quick look says why, and the file stays one click from a download.
`GET /api/v1/previews/capabilities` (and the startup log) lists what the hub
found and what is disabled.

## On a phone

Quick look fills the screen on a phone (up to 767 px wide) and on a touch screen
turned sideways, and stays above the on-screen keyboard while you edit text. Tap a
file (a tap opens it on any touch screen), or use its actions menu (⋮) and
**Quick look**. Everything the keyboard does
on a desktop has a button: previous, next, close and download in the header, find
in the text tool bar and in the PDF toolbar, and Save and Discard in the editor's
save bar. Pinch zooms a PDF and switches an image between fitting the screen and
its actual size. Every control is at least 44 px.

## What each type needs

| Type | How it's shown | Needs |
| --- | --- | --- |
| JPEG, PNG, GIF, WebP, AVIF | The original file in the browser. Grid thumbnails (320 px WebP) are made by the hub. | libvips for thumbnails |
| BMP | The original file in the browser. Grid thumbnails (320 px WebP) are made by the hub through ImageMagick's BMP reader (libvips has no BMP loader) | ImageMagick for thumbnails |
| ICO | The original file in the browser, as is; no thumbnail | nothing |
| HEIC / HEIF | Converted to WebP (up to 4096 px) | libvips with libheif |
| Camera RAW (CR2, CR3, NEF, ARW, DNG, ORF, RW2, RAF, PEF, SRW and more) | Converted to WebP | ImageMagick with libraw |
| PSD, PSB | Converted to WebP (the flattened image) | ImageMagick |
| TIFF | Converted to WebP | libvips |
| SVG | The original file, shown only as an image (`<img>`), never inline; no thumbnail | nothing |
| Video | The browser's own player when it can play the file, else HLS made on demand (H.264/AAC in fMP4 segments), which Safari and iOS play natively and other browsers play through hls.js. Posters in the grid. | ffmpeg and ffprobe (the browser alone is enough for formats it plays) |
| Audio | The browser's own player, or HLS made on demand (AAC in fMP4 segments); cover art as the thumbnail | ffmpeg and ffprobe |
| PDF | pdf.js in the page with text selection, find and zoom; first-page thumbnails | pdfium for thumbnails only |
| Word, Excel, PowerPoint, OpenDocument | Converted to PDF by LibreOffice (cached), then shown with pdf.js | LibreOffice (`full` image) |
| Text, code, JSON, YAML, logs, Markdown | CodeMirror 6 with syntax highlighting; Markdown rendered and sanitized, with a source toggle. Loaded in 512 KiB chunks. Editable up to 2 MiB (saved only if the file hasn't changed on disk since it was opened); larger files open read-only. | nothing |
| Files with no extension | Opened as text if the first 8 KiB look like text | nothing |
| Anything else | A metadata panel and a download button | nothing |

### Tools

| Tool | Program | Used for |
| --- | --- | --- |
| ffmpeg 8 | `ffmpeg`, `ffprobe` | media details, video posters, audio cover art, transcoding |
| libvips 8.17 | `vips` | thumbnails, HEIC, TIFF; always run with `VIPS_BLOCK_UNTRUSTED=1` |
| ImageMagick 7 | `magick` | camera RAW (libraw), PSD and BMP thumbnails, under a restrictive policy |
| pdfium | `libpdfium.so` | PDF first-page thumbnails, in a separate worker process |
| LibreOffice | `soffice` | Office documents to PDF (`full` image only) |

Override the program names or paths in `[previews]` (see
[configuration.md](configuration.md#previews)). PDF thumbnails use the
`libpdfium.so` named by `pdfium_lib` / `KEEPNET_PDFIUM_LIB`; only when that isn't
set does the hub look in `/usr/lib`, `/usr/local/lib`, `/opt/pdfium/lib` and its own
directory. A configured path that doesn't work disables PDF thumbnails (and says
why) instead of falling back to another copy.

## Container images

| Image | Contains | Size (x86_64) |
| --- | --- | --- |
| `standard` | everything above except LibreOffice | about 0.7 GB |
| `full` | `standard` + LibreOffice Writer, Calc, Impress and fonts | about 1.7 GB |

Build them with `docker build -f deploy/hub/Dockerfile --target standard .` (or
`--target full`; a build without `--target` gives `standard`); see [deploy/README.md](../deploy/README.md) and the Compose
example in [deploy/compose.example.yaml](../deploy/compose.example.yaml). Running
the hub without a container works too: install the tools you want (they are found
on `PATH`) and, for PDF thumbnails, run `scripts/fetch-pdfium.sh` and set
`KEEPNET_PDFIUM_LIB`.

## Hardware video

Transcoding is software (`libx264`) unless the hub finds a working hardware
encoder at startup. In `auto` mode it tries VAAPI (Intel Quick Sync hardware through
the Intel media driver, and AMD GPUs) on the render node (`/dev/dri/renderD*`), then
QSV, each with a one-second test encode, and uses the first that works. Set
`hw_accel = "none"` to force software, or `"vaapi"` / `"qsv"` to try only that one
(if its test encode fails, the hub logs a warning and uses software). The choice
shows up in the capabilities as `hw_accel` and in the startup log. If a hardware
encode fails when a stream starts, the hub retries once in software. For HLS (see
below) a hardware failure fails that request instead, because the player already
holds an init segment from the hardware encoder; the player reloads the playlist,
and new playlists use software until the hardware has gone five minutes without a
failure. Each transcode and each HLS run logs one info line naming the encoder it uses
(for example `h264_vaapi (hardware)` or `libx264 (software)`), and a fallback to software
logs one more.

In a container, hardware video needs two things: the device and the host's render
group. Without both, the hub falls back to software and says so in the log.

```sh
docker run ... --device /dev/dri --group-add "$(stat -c %g /dev/dri/renderD128)" ...
```

In Compose, use `devices: ["/dev/dri:/dev/dri"]` and `group_add: ["<render GID>"]`
with the numeric group ID that owns `/dev/dri/renderD128` on the host (it differs
between distributions, so look it up). The image's own `video` group only covers
`/dev/dri/card*`; the render node belongs to the host's `render` group, which the
image doesn't know by name, so it has to be added by number.

The image's VAAPI drivers are x86_64 only. ffmpeg's own `qsv` mode needs Intel's
VPL runtime (`libvpl` and the oneVPL GPU runtime), which Alpine doesn't package and
the images don't include, so QSV's test encode fails there and `auto` ends up on
VAAPI, which drives the same Quick Sync hardware. `qsv` only works if you build an
image (or install tools on the host) that has a VPL runtime.

## How previews are made and cached

The cache lives in `<data_dir>/previews/` (files sharded by hash) with an index
in the hub's database. An entry is keyed by node, path, size and modification time,
so a changed file gets a new preview and old ones age out. The total size is capped
by `preview_cache_mb` (10 GB by default); when it's exceeded the least recently
used entries are removed down to about 90% of the limit. A failure is remembered
(for up to 24 hours) only when the file itself is the problem: a tool rejected it (it
exited with an error, as for a corrupt image or document), it is over a size limit,
or an audio file has no cover art, so it isn't retried on every scroll. Nothing
else is remembered: a timeout, a missing tool, an offline node, a failed download
or a cancelled request is tried again next time. Remembered failures are also
cleared whenever the hub restarts, so installing a missing codec or raising a limit
takes effect right away. The scratch directory `<data_dir>/previews/tmp` is emptied
at startup. Delete the whole `previews` directory at any time; it's rebuilt on
demand.

Thumbnail URLs carry the file's size and modification time, so browsers cache them
for a year, and a cached thumbnail is served without contacting the agent (it keeps
working when the node is offline). Several requests for the same thumbnail share
one conversion, and a conversion nobody is waiting for any more is cancelled.

Video that the browser can play is streamed straight from the agent with Range
support, so seeking is instant. Anything else is transcoded. The UI tells the
player which to use from a quick `ffprobe` of the file; the rule is conservative
(MP4/MOV/WebM/Ogg/MP3/M4A/WAV/FLAC with H.264, VP8, VP9 or AV1 video and AAC, MP3,
Opus, Vorbis or FLAC audio), so Matroska, AVI, WMV, HEVC and similar are transcoded
even when a particular browser could play them.

### Transcoded video and audio (HLS)

Transcoded files play as HLS: a VOD media playlist at
`GET /api/v1/nodes/{node}/preview/hls/{path}` whose segments are made on demand.

- **Players.** Safari on macOS and every browser on iOS play the playlist with the
  system player (native controls, seeking, Picture in Picture). Other browsers load
  [hls.js](https://github.com/video-dev/hls.js) (the light build, about 115 KB
  gzipped) the first time a transcoded file is opened; it never loads for anything
  else. A browser with neither falls back to the older progressive stream
  (`/preview/stream/{path}?start=`), whose own seek bar restarts the transcode.
- **Segments.** The playlist comes from ffprobe's duration, cut into 6.4-second
  segments (exactly 300 AAC frames at 48 kHz). Segment *n* covers *n* × 6.4 s to
  (*n* + 1) × 6.4 s and starts with a keyframe (`-force_key_frames` at every
  boundary, no B-frames). The first segment request at a position starts one ffmpeg
  run there (input seek), which encodes forward into one fragmented MP4; the hub
  cuts that into the init segment and the media segments and rewrites each
  fragment's decode time (`tfdt`) to the segment's place in the file. So seeking
  anywhere just asks for that segment, and nothing before it is transcoded. Within
  one run the audio is continuous; separate ffmpeg runs per segment would restart
  the AAC encoder at every boundary and leave a click there.
- **Prefetch and cancel.** A run stays at most two segments ahead of the furthest
  segment the player has asked for, then pauses (ffmpeg blocks on its output, using
  no CPU). A request more than a few segments away from the run replaces it. A run
  nobody has asked anything of for 60 seconds is stopped and its transcode slot and
  source connection freed; when every slot is taken, a paused run nobody is waiting
  on gives its slot up early.
- **Cache.** The init segment and the segments go into the preview cache (keyed by
  file version and encoder) with the same LRU eviction as thumbnails, so watching
  something again, or seeking back, costs no encoding and works while its node is
  offline. Evicted segments are made again on request.
- **Auth.** Playlist and segment requests are ordinary `/api/v1` requests,
  authenticated by the session cookie (`SameSite=Strict`, same origin), which both
  Safari's player and hls.js send. No token or secret is ever put in a URL.
- **Limits.** A file longer than 48 hours isn't offered as HLS. The first segment
  after a seek arrives once its 6.4 seconds are encoded, typically one to three
  seconds with software encoding of 1080p on a desktop CPU, faster with hardware.

The progressive stream is cut short when it can't be useful: if the player stops
reading for 3 minutes (a closed or stalled connection) ffmpeg is killed and its
slot freed, and a request to start beyond the end of the file is refused rather
than producing an empty stream.

## Security

The hub opens files that come from other machines, so every converter is treated as
hostile-input-facing:

- **Separate processes.** ffmpeg, vips, ImageMagick and LibreOffice run as child
  processes in their own process group; a timeout or a closed browser tab kills the
  whole group. pdfium is a library, so it runs in a `keepnet-hub preview-worker`
  child process rather than inside the hub. A crashing converter turns into an
  error for that one file.
- **Limits.** Converters run with a wall-clock timeout, a CPU-time limit, a
  maximum output file size (`RLIMIT_FSIZE`), a memory limit and lower priority. The
  memory limit is an address-space limit for libvips, ImageMagick and the pdfium
  worker, and a heap limit (`RLIMIT_DATA`) for ffmpeg and LibreOffice, which map large
  regions they never touch (LibreOffice gets twice `memory_limit_mb`). Every converter also gets `oom_score_adj` 1000, so under
  memory pressure the kernel kills a converter before it kills the hub. Files over
  `max_input_mb` (images, PDFs) or `office_max_input_mb` aren't converted. Only a few
  conversions run at once, and transcodes beyond `max_transcodes` get a "busy, try
  again" answer.
- **No loader surprises.** libvips runs with `VIPS_BLOCK_UNTRUSTED=1`, which blocks
  its ImageMagick, SVG and PDF loaders, so a file with a misleading name can't reach
  them. ImageMagick is always given an explicit format (`dng:file`, `psd:file`,
  `bmp:file`) and runs under `deploy/hub/imagemagick-policy.xml`: only the `dng`
  (every camera RAW format), PSD and BMP readers and the WebP/PNG/JPEG/TIFF writers
  (write-only) are allowed, with no SVG, MSL, MVG, text, URL, PDF or PostScript handling, no
  delegates (external programs), no `@file` indirection, and memory, disk, size and
  time limits. BMP is read this way because libvips can't read it without its
  ImageMagick loader, which stays blocked: a file named `.bmp` that is really
  an SVG, a PNG or anything else fails in the BMP reader as a damaged file and is
  never handed to another coder. SVG is never rasterized.
- **Media from agents stays on loopback.** ffmpeg and ffprobe read the file through
  a loopback-only HTTP URL guarded by a random token that exists only while the
  transcode runs. They are started with `-protocol_whitelist http,tcp` and a list of
  ordinary media demuxers, so a file can't make them open local files or other hosts
  (a playlist such as HLS, DASH or `.m3u8`, an SDP file, or a concat list), and a
  file that turns out to be a playlist or another network source is refused.
- **No active content.** HTML and SVG are never rendered inline: SVG is shown only
  through an `<img>` (which can't run script), HTML is shown as source text. Raw
  files and derived images are served with `X-Content-Type-Options: nosniff` and a
  sandboxing Content-Security-Policy. Markdown is rendered with `marked`, then
  sanitized with DOMPurify: no scripts, styles, frames, forms or event handlers,
  no `javascript:` links, remote images are blocked, and links open in a new tab
  with `rel="noopener noreferrer"`.
- **Writes only through the text editor.** Quick look changes a file only when you save an edit in the text viewer: the hub sends the new text to the node's agent, which replaces the file atomically, and refuses (`412 stale`) if the file changed since it was opened. Every other viewer is read-only.

## Limits and defaults

| What | Value | Setting |
| --- | --- | --- |
| Thumbnail size | 320 px on the long edge (WebP, quality 75) | fixed |
| Converted image size | at most 4096 px (WebP, quality 85) | fixed |
| Largest image or PDF the hub converts | 512 MB | `max_input_mb` |
| Largest Office file converted | 100 MB | `office_max_input_mb` |
| Image and PDF conversion timeout | 60 s | `timeout_secs` |
| Office conversion timeout | 120 s | `office_timeout_secs` |
| Memory limit for image and PDF converters | 2048 MB | `memory_limit_mb` |
| Simultaneous transcodes | 2 | `max_transcodes` |
| Simultaneous thumbnail conversions | half the CPUs, 1 to 4 | `thumbnail_workers` |
| Office conversions at once | 1, and at most 4 more may wait; beyond that the hub answers `429` | fixed |
| Text loaded per request | 512 KiB | fixed |
| Largest text file that is editable (larger ones open read-only) | 2 MiB | fixed |
| Preview cache | 10 GB | `preview_cache_mb` |

## Known limits

- **Transcoded video in odd browsers.** A browser with neither native HLS nor Media
  Source Extensions gets the progressive stream: seeking restarts it through
  Keepnet's own seek bar, and the built-in controls only move within what has been
  received. Where one ffmpeg run's segments meet another's (only around a seek)
  there can be a few tens of milliseconds of overlap, which the player smooths
  over. A transcoded video can't be saved from the player's menu (download the
  original instead).
- **AirPlay** of a transcoded video may not work: the receiving device fetches the
  playlist itself, without Keepnet's session cookie.
- **Transcode quality.** Up to 1080p H.264 and AAC stereo, tuned for a quick start
  rather than size. Audio-only files drop the video track.
- **Animated GIF and WebP** get a thumbnail of the first frame.
- **PSD, PSB and RAW** show the flattened or embedded-processed image, not layers
  or the camera's settings.
- **Office fidelity** depends on LibreOffice and its fonts: unusual fonts are
  replaced and complex layouts can shift. The first preview of a document takes a
  few seconds; later ones come from the cache.
- **Password-protected or damaged files** show an error rather than a preview.
- **Pinch on an image** switches between fit and actual size rather than zooming
  freely; at actual size you pan by scrolling. There's no swipe between files: use
  the previous and next buttons.
- **Files over the limits** above, and files from an offline node that aren't
  cached yet, can't be previewed.
