#!/usr/bin/env bash
# Generates sample files for local testing and the end-to-end proofs.
#
#   scripts/fixtures.sh <dir>
#
# Creates (once; existing pieces are kept):
#   <dir>/node-a/          a small tree: nested folders, an empty folder, text
#                          files, names with spaces and non-ASCII characters,
#                          a 30 s test video (WebM/VP9 and MP4/H.264) when
#                          ffmpeg is available
#   <dir>/node-b/big-folder/   100,000 empty files (virtualized-list proof)
set -euo pipefail

dir=${1:?usage: scripts/fixtures.sh <dir>}
a="$dir/node-a"
b="$dir/node-b"
mkdir -p "$a/docs/reports/2024" "$a/empty folder" "$a/photos" "$a/media" "$b"

if [ ! -f "$a/docs/about.txt" ]; then
  printf 'Keepnet test fixture.\n' > "$a/docs/about.txt"
  printf 'quarterly numbers\n' > "$a/docs/reports/2024/q1 report.txt"
  printf '# Notes\n\nCafé, naïve, 日本語.\n' > "$a/docs/Café notes.md"
  head -c 1048576 /dev/urandom > "$a/docs/random-1mib.bin"
  for i in $(seq 1 25); do printf 'file %s\n' "$i" > "$a/docs/item-$i.txt"; done
fi

if command -v ffmpeg >/dev/null 2>&1; then
  if [ ! -f "$a/media/test-video.webm" ]; then
    # Noisy, high-bitrate (about 20 MB) so a browser can't buffer it in one
    # go and has to seek with Range requests.
    ffmpeg -loglevel error -y -f lavfi -i "testsrc=duration=30:size=640x360:rate=25,noise=alls=30:allf=t" \
      -f lavfi -i sine=frequency=440:duration=30 \
      -c:v libvpx-vp9 -b:v 5M -minrate 5M -maxrate 5M -deadline realtime -cpu-used 8 -g 25 \
      -c:a libopus -b:a 48k "$a/media/test-video.webm"
  fi
  if [ ! -f "$a/media/test-video.mp4" ]; then
    ffmpeg -loglevel error -y -f lavfi -i testsrc=duration=30:size=320x240:rate=25 \
      -c:v libx264 -preset veryfast -pix_fmt yuv420p -g 25 -movflags +faststart \
      "$a/media/test-video.mp4"
  fi
else
  echo "fixtures: ffmpeg not found; skipping test videos" >&2
fi

big="$b/big-folder"
if [ ! -f "$b/.big-folder-complete" ]; then
  rm -rf "$big"
  mkdir -p "$big"
  (cd "$big" && seq -f 'file-%06g.txt' 1 100000 | xargs touch)
  touch "$b/.big-folder-complete"
fi
