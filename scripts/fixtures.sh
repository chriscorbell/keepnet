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
#                          hidden items (a dotfile and a dot folder) for the
#                          hidden-files proofs, and node-a/photos: five small pictures and one text file, so
#                          the folder opens as a grid
#   <dir>/node-a/previews/ preview samples: a copy of the committed test files in
#                          crates/keepnet-hub/tests/fixtures/previews (images,
#                          documents, media; whatever exists), plus generated
#                          text samples in previews/text (Rust, TypeScript,
#                          Python, JSON, YAML, a Markdown README with an XSS
#                          section, HTML and SVG with scripts, an extensionless
#                          text file, a 5 MB log) and a short MKV
#   <dir>/node-b/big-folder/   100,000 empty files (virtualized-list proof)
#   <dir>/node-c/          a few files for the offline-browsing proof
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)

dir=${1:?usage: scripts/fixtures.sh <dir>}
a="$dir/node-a"
b="$dir/node-b"
c="$dir/node-c"
mkdir -p "$a/docs/reports/2024" "$a/empty folder" "$a/photos" "$a/media" "$b" "$c/archive/2023"

if [ ! -f "$c/archive/2023/ledger-2023.csv" ]; then
  printf 'month,total\njan,10\n' > "$c/archive/2023/ledger-2023.csv"
  printf 'cached while offline\n' > "$c/archive/readme-offline.txt"
  printf 'x' > "$c/node-c-marker.txt"
fi

if [ ! -f "$a/docs/about.txt" ]; then
  printf 'Keepnet test fixture.\n' > "$a/docs/about.txt"
  printf 'quarterly numbers\n' > "$a/docs/reports/2024/q1 report.txt"
  printf '# Notes\n\nCafé, naïve, 日本語.\n' > "$a/docs/Café notes.md"
  head -c 1048576 /dev/urandom > "$a/docs/random-1mib.bin"
  for i in $(seq 1 25); do printf 'file %s\n' "$i" > "$a/docs/item-$i.txt"; done
fi

# Hidden items: shown only with "Show hidden files".
if [ ! -f "$a/.hidden-note.txt" ]; then
  printf 'A dotfile for the hidden-files proofs.\n' > "$a/.hidden-note.txt"
fi
if [ ! -f "$a/.config/settings.json" ]; then
  mkdir -p "$a/.config"
  printf '{ "theme": "dark" }\n' > "$a/.config/settings.json"
fi

# A folder of pictures with one text file: most of it is images, so it opens as a grid.
if [ ! -f "$a/photos/captions.txt" ]; then
  for name in sunrise harbor orchard lantern meadow; do
    base64 -d > "$a/photos/$name.png" <<'B64'
iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==
B64
  done
  printf 'Five small pictures.\n' > "$a/photos/captions.txt"
fi

if command -v ffmpeg >/dev/null 2>&1; then
  if [ ! -f "$a/media/test-video.webm" ]; then
    # Noisy, high-bitrate (about 20 MB) so a browser can't buffer it in one
    # go and has to seek with Range requests.
    ffmpeg -loglevel error -y -f lavfi -i "testsrc=duration=30:size=640x360:rate=25,noise=alls=30:allf=t" \
      -f lavfi -i sine=frequency=440:duration=30 \
      -c:v libvpx-vp9 -pix_fmt yuv420p -b:v 5M -minrate 5M -maxrate 5M -deadline realtime -cpu-used 8 -g 25 \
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

# --- Preview samples -------------------------------------------------------
p="$a/previews"
mkdir -p "$p/text/images" "$p/media"

# Committed fixtures from the test suite (the tree may not exist yet or may be
# partial). Copied again on every run, so a changed fixture replaces its old
# copy. (Plain `cp -R`: `cp -u` and `cp -a` differ between GNU and macOS.)
src="$root/crates/keepnet-hub/tests/fixtures/previews"
if [ -d "$src" ]; then
  cp -R "$src"/. "$p"/
else
  echo "fixtures: $src not found; skipping the committed preview fixtures" >&2
fi

t="$p/text"
if [ ! -f "$t/.complete" ]; then
  cat > "$t/sample.rs" <<'RUST'
//! A small Rust sample for the code viewer.
use std::collections::HashMap;

#[derive(Debug, Clone)]
struct Entry {
    name: String,
    size: u64,
}

fn total(entries: &[Entry]) -> u64 {
    entries.iter().map(|e| e.size).sum()
}

fn main() {
    let mut by_name: HashMap<String, Entry> = HashMap::new();
    for (i, name) in ["alpha", "beta", "gamma"].iter().enumerate() {
        by_name.insert(name.to_string(), Entry { name: name.to_string(), size: (i as u64 + 1) * 1024 });
    }
    let entries: Vec<_> = by_name.values().cloned().collect();
    println!("{} entries, {} bytes", entries.len(), total(&entries));
}
RUST
  cat > "$t/sample.ts" <<'TS'
// A small TypeScript sample for the code viewer.
interface Entry {
  name: string;
  size: number;
  modified?: Date;
}

export function formatSize(bytes: number): string {
  const units = ["B", "KiB", "MiB", "GiB"];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${value.toFixed(unit === 0 ? 0 : 1)} ${units[unit]}`;
}

const entries: Entry[] = [
  { name: "alpha.txt", size: 1024 },
  { name: "beta.bin", size: 5 * 1024 * 1024 },
];
for (const e of entries) console.log(`${e.name}: ${formatSize(e.size)}`);
TS
  cat > "$t/sample.py" <<'PY'
"""A small Python sample for the code viewer."""
from dataclasses import dataclass


@dataclass
class Entry:
    name: str
    size: int


def total(entries: list[Entry]) -> int:
    return sum(e.size for e in entries)


if __name__ == "__main__":
    items = [Entry("alpha", 1024), Entry("beta", 2048)]
    print(f"{len(items)} entries, {total(items)} bytes")
PY
  cat > "$t/data.json" <<'JSON'
{
  "name": "keepnet-sample",
  "version": 1,
  "tags": ["preview", "json", "unicode: café 日本語"],
  "nested": { "enabled": true, "ratio": 0.75, "items": [1, 2, 3], "none": null }
}
JSON
  cat > "$t/config.yaml" <<'YAML'
# A small YAML sample for the code viewer.
name: keepnet-sample
listen: 0.0.0.0:7340
previews:
  hw_accel: auto
  max_transcodes: 2
tags:
  - preview
  - yaml
YAML
  # A visible 64x64 PNG for the README's relative image (and a 1x1 fallback).
  if command -v ffmpeg >/dev/null 2>&1; then
    ffmpeg -loglevel error -y -f lavfi -i "testsrc=size=64x64:rate=1:duration=1" -frames:v 1 "$t/images/diagram.png"
  else
    base64 -d > "$t/images/diagram.png" <<'B64'
iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==
B64
  fi
  cat > "$t/README.md" <<'MD'
# Keepnet Markdown sample

A paragraph with **bold**, *italic*, `inline code` and a [relative link](sample.rs).
An [external link](https://example.com/docs) should open in a new tab.

## A table

| Name   | Size  | Kind |
| ------ | ----- | ---- |
| alpha  | 1 KiB | text |
| beta   | 5 MiB | log  |

## Code

```rust
fn main() {
    println!("hello, preview");
}
```

## Lists

- one
- two
  - nested
1. first
2. second

> A block quote.

## A relative image

![A small test pattern](images/diagram.png)

## A remote image (must not load)

![remote](https://example.com/tracker.png)

## Hostile content (must be neutralized, never executed)

<script>document.title = "XSS: script ran"; window.__xss = 1;</script>

<img src="x" onerror="document.title = 'XSS: onerror ran'; window.__xss = 2;">

[click me](javascript:alert('XSS: javascript link'))

<a href="data:text/html,<script>alert(1)</script>">data link</a>

<iframe src="https://example.com"></iframe>

<svg onload="window.__xss = 3"><script>window.__xss = 4</script></svg>

<form action="https://example.com"><input name="x"></form>

End of file.
MD
  cat > "$t/page.html" <<'HTML'
<!doctype html>
<html>
<head><meta charset="utf-8"><title>Hostile page</title></head>
<body>
<h1>An HTML file with a script</h1>
<p>The preview must show this as source text, never render or run it.</p>
<script>document.title = "XSS: page.html ran"; window.__xss = 1;</script>
<img src="x" onerror="window.__xss = 2">
</body>
</html>
HTML
  cat > "$t/drawing.svg" <<'SVG'
<svg xmlns="http://www.w3.org/2000/svg" width="160" height="100" viewBox="0 0 160 100">
  <script>window.__xss = 1; document.title = "XSS: svg ran";</script>
  <rect width="160" height="100" rx="10" fill="#244"/>
  <circle cx="80" cy="50" r="30" fill="#6cc" onload="window.__xss = 2"/>
  <text x="80" y="55" text-anchor="middle" fill="#fff" font-size="14">svg</text>
</svg>
SVG
  # An extensionless text file (recognized by its contents).
  printf 'This file has no extension.\nIt is plain text, so the viewer should open it as text.\nCafé, naïve, 日本語.\n' > "$t/NOTES"
  # A ~5 MB log: past the editing limit, so the viewer opens it read-only and
  # loads it in chunks.
  awk 'BEGIN { for (i = 1; i <= 52000; i++)
    printf "2026-12-06T10:%02d:%02d.%03dZ INFO  worker-%d request %07d handled path=/api/v1/example/%d status=200 bytes=%d\n",
      int(i/3600)%60, int(i/60)%60, i%1000, i%8, i, i*7%9973, 512+i%4096 }' > "$t/server.log"
  touch "$t/.complete"
fi

# A short MKV (Matroska is not directly playable in browsers, so it exercises
# the transcoding path) unless the committed fixtures already include one.
if command -v ffmpeg >/dev/null 2>&1; then
  if [ -z "$(find "$p" -iname '*.mkv' | head -n 1)" ]; then
    ffmpeg -loglevel error -y -f lavfi -i "testsrc=duration=6:size=640x360:rate=25" \
      -f lavfi -i sine=frequency=440:duration=6 \
      -c:v libx264 -preset veryfast -pix_fmt yuv420p -g 25 -c:a aac -b:a 96k \
      "$p/media/sample.mkv"
  fi
fi

big="$b/big-folder"
if [ ! -f "$b/.big-folder-complete" ]; then
  rm -rf "$big"
  mkdir -p "$big"
  (cd "$big" && seq -f 'file-%06g.txt' 1 100000 | xargs touch)
  touch "$b/.big-folder-complete"
fi
