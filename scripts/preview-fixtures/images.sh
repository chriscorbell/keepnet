#!/usr/bin/env bash
# Regenerates the image fixtures for the preview tests in
# crates/keepnet-hub/tests/fixtures/previews/images/.
#
#   scripts/preview-fixtures/images.sh
#
# Runs inside the `tools-test` image from deploy/hub/Dockerfile (built if
# needed), so the files come from the same libvips, libheif and ImageMagick
# the tests run against. Needs docker and network access (it installs python3
# in the throwaway container to write the DNG). The files are small and
# committed; run this only when a fixture needs to change.
#
# Fixtures (all show the same picture: a gradient with a white square and a
# yellow disc, wider than tall, so a rotation is easy to see):
#   photo.jpg        1200x600 JPEG
#   orient6.jpg      the same, with EXIF Orientation=6 (displayed 600x1200)
#   sample.png       240x120 PNG
#   anim.gif         240x120, two frames
#   sample.webp      240x120 WebP
#   sample.avif      240x120 AVIF
#   sample.heic      240x120 HEIC
#   sample.tif       240x120 TIFF
#   orient6.tif      the same, with TIFF Orientation=6 (displayed 120x240)
#   wide4200.tif     4200x100 TIFF (to check the 4096 px cap)
#   sample.psd       120x60 PSD
#   sample24.bmp     120x60 BMP, 24-bit
#   sample8.bmp      120x60 BMP, 8-bit palette
#   sample32.bmp     120x60 BMP, 32-bit with alpha
#   wide640.bmp      640x40 BMP, 8-bit palette (to check the 320 px cap)
#   sample.dng       96x64 camera RAW (an uncompressed Bayer DNG)
#   broken.heic      bytes that are not a HEIC file
#   not-an-image.jpg a text file named like a JPEG
#   svg-as.bmp       SVG text named like a BMP
#   png-as.bmp       a PNG named like a BMP
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
out="$root/crates/keepnet-hub/tests/fixtures/previews/images"
# The tools image is tagged per checkout, like scripts/check-previews.sh does.
# shellcheck source=scripts/lib/checkout.sh
. "$root/scripts/lib/checkout.sh"
image=keepnet-hub-tools-test:$(checkout_key "$root")

if ! command -v docker >/dev/null 2>&1 || ! docker info >/dev/null 2>&1; then
  echo "images.sh: docker is not available" >&2
  exit 1
fi

mkdir -p "$out"
docker build -q -f "$root/deploy/hub/Dockerfile" --target tools-test \
  --label "org.keepnet.checkout=$(cd "$root" && pwd -P)" -t "$image" "$root" >/dev/null

docker run --rm -i -e OWNER="$(id -u):$(id -g)" -v "$out":/out "$image" sh -s <<'CONTAINER'
set -eu
# Generating fixtures needs ImageMagick's built-in generators and PSD/TIFF
# writers, which the hub's restrictive policy forbids. This container is
# thrown away.
echo '<policymap></policymap>' > /etc/ImageMagick-7/policy.xml
apk add --no-cache python3 >/dev/null
mkdir /w && cd /w

magick -size 1200x600 gradient:'#c8323c-#3246c8' \
  -fill white -draw 'rectangle 60,60,360,260' \
  -fill '#f2d024' -draw 'circle 900,300 900,480' big.png
magick big.png -resize 240x120 base.png

# JPEG, and the same with EXIF Orientation=6 (a hand-made APP1 segment
# inserted after the SOI marker).
magick big.png -quality 60 photo.jpg
printf '\377\330\377\341\000\042Exif\000\000II*\000\010\000\000\000\001\000\022\001\003\000\001\000\000\000\006\000\000\000\000\000\000\000' > exif.bin
{ cat exif.bin; tail -c +3 photo.jpg; } > orient6.jpg
test "$(magick identify -format %[orientation] orient6.jpg)" = RightTop

magick base.png sample.png
magick base.png \( base.png -negate \) -set delay 20 -loop 0 -colors 64 anim.gif
magick base.png -quality 70 sample.webp
vips copy base.png sample.avif[Q=40]
vips copy base.png sample.heic[Q=40]
magick base.png -compress Zip sample.tif
magick base.png -orient RightTop -compress Zip orient6.tif
test "$(magick identify -format %[orientation] orient6.tif)" = RightTop
magick -size 4200x100 gradient:'#c8323c-#3246c8' -compress Zip wide4200.tif
magick base.png -resize 120x60 -compress RLE sample.psd

# BMP: 24-bit, 8-bit palette, and 32-bit with an alpha channel.
magick base.png -resize 120x60 -type TrueColor -define bmp:format=bmp3 BMP3:sample24.bmp
magick base.png -resize 120x60 -colors 32 -type Palette -define bmp:format=bmp3 BMP3:sample8.bmp
magick base.png -resize 120x60 -alpha set -channel A -evaluate set 80% +channel \
  -define bmp:format=bmp4 BMP:sample32.bmp
magick -size 640x40 gradient:'#c8323c-#3246c8' -colors 200 -type Palette BMP3:wide640.bmp
test "$(head -c 2 sample24.bmp)" = BM
# Bits per pixel are the 16-bit value at offset 28 of the file.
bpp() { od -An -tu2 -j28 -N2 "$1" | tr -d ' '; }
test "$(bpp sample24.bmp)" = 24
test "$(bpp sample8.bmp)" = 8
test "$(bpp wide640.bmp)" = 8
test "$(bpp sample32.bmp)" = 32
test "$(wc -c < sample8.bmp)" -lt 12000

# A tiny Bayer (RGGB) DNG: uncompressed 16-bit, 96x64.
python3 -I - sample.dng <<'PY'
import struct, sys
W, H = 96, 64
data = bytearray()
for y in range(H):
    for x in range(W):
        r = 65535 * x // (W - 1)
        g = 65535 * y // (H - 1)
        b = 65535 - r
        v = (r if x % 2 == 0 else g) if y % 2 == 0 else (g if x % 2 == 0 else b)
        data += struct.pack('<H', v)

def short(v): return (3, len(v), struct.pack('<%dH' % len(v), *v))
def long_(v): return (4, len(v), struct.pack('<%dI' % len(v), *v))
def byte(v): return (1, len(v), bytes(v))
def text(s): b = s.encode() + b'\0'; return (2, len(b), b)
def rational(v): return (5, len(v), b''.join(struct.pack('<II', n, d) for n, d in v))
def srational(v): return (10, len(v), b''.join(struct.pack('<ii', n, d) for n, d in v))

identity = [(10000, 10000) if i % 4 == 0 else (0, 10000) for i in range(9)]
tags = {
    254: long_([0]), 256: long_([W]), 257: long_([H]), 258: short([16]), 259: short([1]),
    262: short([32803]),                     # CFA
    271: text('Keepnet'), 272: text('Test Camera'),
    273: long_([0]),                         # strip offset, patched below
    274: short([1]), 277: short([1]), 278: long_([H]), 279: long_([len(data)]),
    284: short([1]),
    33421: short([2, 2]), 33422: byte([0, 1, 1, 2]),   # RGGB
    50706: byte([1, 4, 0, 0]), 50707: byte([1, 1, 0, 0]),
    50708: text('Keepnet Test Camera'), 50710: byte([0, 1, 2]), 50711: short([1]),
    50717: long_([65535]), 50721: srational(identity),
    50728: rational([(1, 1)] * 3), 50778: short([21]),
}
order = sorted(tags)
ifd_off = 8
extra_off = ifd_off + 2 + 12 * len(order) + 4

def build():
    extra = bytearray()
    entries = bytearray()
    for tag in order:
        typ, cnt, val = tags[tag]
        if len(val) <= 4:
            v = val.ljust(4, b'\0')
        else:
            v = struct.pack('<I', extra_off + len(extra))
            extra += val + (b'\0' if len(val) % 2 else b'')
        entries += struct.pack('<HHI', tag, typ, cnt) + v
    return entries, extra

_, extra = build()
tags[273] = long_([extra_off + len(extra)])
entries, extra = build()
blob = (b'II*\0' + struct.pack('<I', ifd_off) + struct.pack('<H', len(order))
        + bytes(entries) + struct.pack('<I', 0) + bytes(extra) + bytes(data))
open(sys.argv[1], 'wb').write(blob)
PY
magick identify dng:sample.dng >/dev/null

# Files that are not what their names say.
head -c 2048 /dev/urandom > broken.heic
printf 'This is plain text, not a JPEG.\n' > not-an-image.jpg
printf '<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="20" height="10" fill="red"/></svg>\n' > svg-as.bmp
cp sample.png png-as.bmp

for f in photo.jpg orient6.jpg sample.png anim.gif sample.webp sample.avif sample.heic \
  sample.tif orient6.tif wide4200.tif sample.psd sample.dng broken.heic not-an-image.jpg \
  sample24.bmp sample8.bmp sample32.bmp wide640.bmp svg-as.bmp png-as.bmp; do
  size=$(wc -c < "$f")
  [ "$size" -lt 200000 ] || { echo "$f is too big ($size bytes)" >&2; exit 1; }
  cp "$f" /out/"$f"
done
chmod 644 /out/*
chown "$OWNER" /out/*
ls -l /out
CONTAINER

echo "wrote fixtures to $out"
