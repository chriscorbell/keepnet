#!/bin/sh
# Regenerates the small committed video, audio and document fixtures in
# crates/keepnet-hub/tests/fixtures/previews/{media,docs}.
#
#   scripts/preview-fixtures/media-docs.sh
#
# Needs ffmpeg (with libx264, libx265, libvpx-vp9, libmp3lame, libopus) and
# LibreOffice. Without them on this machine, it re-runs itself inside the
# keepnet-hub-tools-test image (built from deploy/hub/Dockerfile, target
# tools-test, when it isn't there yet). Only the fixtures folder is writable in
# the container.
set -eu

root=$(cd "$(dirname "$0")/../.." && pwd)
out="$root/crates/keepnet-hub/tests/fixtures/previews"
# The tools image is tagged per checkout, like scripts/check-previews.sh does.
# shellcheck source=scripts/lib/checkout.sh
. "$root/scripts/lib/checkout.sh"
image=keepnet-hub-tools-test:$(checkout_key "$root")

if { ! command -v ffmpeg >/dev/null 2>&1 || ! command -v soffice >/dev/null 2>&1; } \
  && [ -z "${KEEPNET_FIXTURES_IN_DOCKER:-}" ]; then
  echo "media-docs: ffmpeg or soffice is missing here; running in the $image image" >&2
  if ! command -v docker >/dev/null 2>&1; then
    echo "media-docs: docker isn't installed either; install ffmpeg and LibreOffice, or docker" >&2
    exit 1
  fi
  if ! docker image inspect "$image" >/dev/null 2>&1; then
    echo "media-docs: building $image (the first build downloads about 1 GB)" >&2
    docker build -f "$root/deploy/hub/Dockerfile" --target tools-test \
      --label "org.keepnet.checkout=$(cd "$root" && pwd -P)" -t "$image" "$root"
  fi
  mkdir -p "$out"
  docker run --rm -u "$(id -u):$(id -g)" \
    -v "$root":/src:ro \
    -v "$out":/src/crates/keepnet-hub/tests/fixtures/previews \
    -w /src -e KEEPNET_FIXTURES_IN_DOCKER=1 \
    "$image" sh scripts/preview-fixtures/media-docs.sh
  exit 0
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export HOME="$work/home"
mkdir -p "$HOME" "$out/media" "$out/docs"

ff() { ffmpeg -hide_banner -loglevel error -y "$@"; }

# --- media ---------------------------------------------------------------

video="testsrc=size=192x108:rate=15"
tone="sine=frequency=440:sample_rate=44100"

# MKV with H.264 and AAC: needs a transcode (6 s, so seeks are measurable).
ff -f lavfi -i "$video:duration=6" -f lavfi -i "$tone:duration=6" \
  -c:v libx264 -preset veryfast -crf 34 -pix_fmt yuv420p -g 15 \
  -c:a aac -b:a 48k -shortest "$out/media/clip.mkv"

# MP4 with H.264 and AAC: plays directly.
ff -f lavfi -i "$video:duration=3" -f lavfi -i "$tone:duration=3" \
  -c:v libx264 -preset veryfast -crf 34 -pix_fmt yuv420p -g 15 \
  -c:a aac -b:a 48k -shortest -movflags +faststart "$out/media/clip.mp4"

# AVI with MPEG-4 part 2 and MP3: needs a transcode.
ff -f lavfi -i "testsrc=size=160x120:rate=15:duration=3" -f lavfi -i "$tone:duration=3" \
  -c:v mpeg4 -q:v 12 -c:a libmp3lame -b:a 48k -shortest "$out/media/legacy.avi"

# HEVC in MP4: needs a transcode in most browsers.
ff -f lavfi -i "testsrc=size=160x96:rate=15:duration=2" -f lavfi -i "$tone:duration=2" \
  -c:v libx265 -preset ultrafast -crf 34 -pix_fmt yuv420p -x265-params log-level=error \
  -c:a aac -b:a 48k -shortest -tag:v hvc1 "$out/media/hevc.mp4"

# WebM with VP9 and Opus: plays directly.
ff -f lavfi -i "testsrc=size=160x96:rate=15:duration=2" -f lavfi -i "$tone:duration=2" \
  -c:v libvpx-vp9 -pix_fmt yuv420p -b:v 0 -crf 45 -deadline realtime -cpu-used 8 \
  -c:a libopus -b:a 24k -shortest "$out/media/clip.webm"

# MP3 with a cover picture.
ff -f lavfi -i "color=c=0x3060c0:size=240x240:rate=1:duration=1" -frames:v 1 "$work/cover.jpg"
ff -f lavfi -i "$tone:duration=3" -i "$work/cover.jpg" \
  -map 0:a -map 1:v -c:a libmp3lame -b:a 48k -c:v copy -id3v2_version 3 \
  -metadata:s:v title=Cover -metadata:s:v comment="Cover (front)" "$out/media/song.mp3"

# FLAC without a cover.
ff -f lavfi -i "$tone:duration=2" -c:a flac -compression_level 8 "$out/media/tone.flac"

# Not a video at all.
printf 'this is not really a video\n' > "$out/media/broken.mp4"

# --- documents -----------------------------------------------------------

ns='xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
 xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"
 xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0"
 xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0"
 xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0"
 xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0"
 xmlns:svg="urn:oasis:names:tc:opendocument:xmlns:svg-compatible:1.0"
 office:version="1.3"'

cat > "$work/report.fodt" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<office:document $ns office:mimetype="application/vnd.oasis.opendocument.text">
 <office:automatic-styles>
  <style:style style:name="Break" style:family="paragraph">
   <style:paragraph-properties fo:break-before="page"/>
  </style:style>
 </office:automatic-styles>
 <office:body><office:text>
  <text:h text:outline-level="1">Keepnet preview fixture</text:h>
  <text:p>This is the first page of a small test document.</text:p>
  <text:p text:style-name="Break">This is the second page.</text:p>
 </office:text></office:body>
</office:document>
EOF

cat > "$work/sheet.fods" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<office:document $ns office:mimetype="application/vnd.oasis.opendocument.spreadsheet">
 <office:body><office:spreadsheet>
  <table:table table:name="Sheet1">
   <table:table-row>
    <table:table-cell office:value-type="string"><text:p>Item</text:p></table:table-cell>
    <table:table-cell office:value-type="string"><text:p>Count</text:p></table:table-cell>
   </table:table-row>
   <table:table-row>
    <table:table-cell office:value-type="string"><text:p>Apples</text:p></table:table-cell>
    <table:table-cell office:value-type="float" office:value="3"><text:p>3</text:p></table:table-cell>
   </table:table-row>
   <table:table-row>
    <table:table-cell office:value-type="string"><text:p>Pears</text:p></table:table-cell>
    <table:table-cell office:value-type="float" office:value="5"><text:p>5</text:p></table:table-cell>
   </table:table-row>
  </table:table>
 </office:spreadsheet></office:body>
</office:document>
EOF

cat > "$work/deck.fodp" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<office:document $ns office:mimetype="application/vnd.oasis.opendocument.presentation">
 <office:body><office:presentation>
  <draw:page draw:name="Slide 1">
   <draw:frame svg:x="2cm" svg:y="2cm" svg:width="20cm" svg:height="4cm">
    <draw:text-box><text:p>Keepnet preview fixture</text:p></draw:text-box>
   </draw:frame>
  </draw:page>
 </office:presentation></office:body>
</office:document>
EOF

convert() { # <format> <input> <outdir>
  if ! soffice --headless --norestore --nolockcheck \
    "-env:UserInstallation=file://$work/profile" \
    --convert-to "$1" --outdir "$3" "$2" >"$work/soffice.log" 2>&1; then
    echo "media-docs: soffice failed converting $2 to $1:" >&2
    cat "$work/soffice.log" >&2
    exit 1
  fi
}

mkdir -p "$work/out"
convert odt "$work/report.fodt" "$work/out"
convert docx "$work/report.fodt" "$work/out"
convert pdf "$work/report.fodt" "$work/out"
convert xlsx "$work/sheet.fods" "$work/out"
convert pptx "$work/deck.fodp" "$work/out"

cp "$work/out/report.odt" "$work/out/report.docx" "$work/out/sheet.xlsx" \
   "$work/out/deck.pptx" "$out/docs/"
cp "$work/out/report.pdf" "$out/docs/two-pages.pdf"

# A Word file whose zip is cut off after its first bytes (a plain text file
# with this name would just open as text).
printf 'PK\003\004\024\000\000\000\010\000not really a Word file' > "$out/docs/broken.docx"

echo "media-docs: wrote fixtures in $out/media and $out/docs"
ls -l "$out/media" "$out/docs"
