# Deployment files

- `hub/Dockerfile`: the hub's container images (`standard` and `full`; see below).
- `hub/imagemagick-policy.xml`: the ImageMagick security policy installed in the images.
- `compose.example.yaml`: an example Docker Compose file for the hub.
- `systemd/keepnet-agent.service`: a user-level systemd unit for the agent on Linux.
- `systemd/keepnet-hub.service`: a system unit for the hub, running as its own user.

An agent container image, macOS/Windows service templates and
`keepnet-agent install` / `keepnet-agent doctor` come with the packaging milestone.

## Hub container images

Build from the repository root:

```sh
docker build -f deploy/hub/Dockerfile --target standard -t keepnet-hub:dev .
docker build -f deploy/hub/Dockerfile --target full     -t keepnet-hub:dev-full .
```

`standard` is the last stage in the Dockerfile, so a build without `--target`
gives you `standard`; pass `--target` anyway so it's obvious which one you meant.

| Image | Adds | Previews |
| --- | --- | --- |
| `standard` | Alpine 3.23, the hub, the web UI, ffmpeg, libvips (with HEIF), ImageMagick (with libraw), pdfium, VAAPI drivers (x86_64) | images (incl. HEIC, RAW, TIFF, PSD), video, audio, PDF, text, Markdown |
| `full` | `standard` + LibreOffice Writer, Calc and Impress and fonts | everything above, plus Word, Excel, PowerPoint and OpenDocument files |

Image sizes (x86_64, uncompressed): `standard` about 0.7 GB, `full` about 1.7 GB.

Each image runs the hub as a non-root user (uid and gid 10001) with `tini` as
PID 1, keeps its state in the `/data` volume and listens on port 7340. Settings
come from `KEEPNET_*` environment variables (see
[docs/configuration.md](../docs/configuration.md)) or a config file passed with
`--config`. A health check calls `/api/v1/session`.

```sh
docker volume create keepnet-data
docker run --rm -it -v keepnet-data:/data keepnet-hub:dev user set-password --username owner
docker run -d --name keepnet-hub -p 127.0.0.1:7340:7340 \
  -e KEEPNET_PUBLIC_URL=https://hub.example.lan \
  -v keepnet-data:/data keepnet-hub:dev
```

For hardware video encoding, pass the device and the host's render group by
number: `--device /dev/dri --group-add "$(stat -c %g /dev/dri/renderD128)"` (in
Compose: `devices` and `group_add`). The image's own `video` group isn't enough
for the render node. See [docs/previews.md](../docs/previews.md#hardware-video).

Build arguments: `ALPINE_VERSION`, `HW_PACKAGES` (VAAPI drivers; set it to an empty
string for none, or to the Intel drivers alone to save about 200 MB) and `VERSION`
(an image label). `PDFIUM_RELEASE` and the `PDFIUM_SHA256_*` sums next to it pin the
pdfium download; the build checks the archive against the sum before unpacking it,
and `scripts/fetch-pdfium.sh` reads the same lines, so that is the one place to
update. The Rust and web builds use BuildKit cache mounts, so rebuilds after a code
change are fast; without BuildKit the image still builds (the architecture is then
taken from the build machine, so cross-architecture builds need `buildx`).

The Compose example builds the image from a checkout: run it in place, from the
repository root, with `docker compose -f deploy/compose.example.yaml build`
(its `build.context` is the repository root). To use it elsewhere, copy it, build
or pull an image yourself and replace the `build:` section with `image:`.

`scripts/check-previews.sh` builds the `tools-test` target (the tool set plus a
Rust toolchain) to run the tests that need real tools.
