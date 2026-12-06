# Deployment files

| File | What it is |
| --- | --- |
| `hub/Dockerfile` | The hub's container images (`standard` and `full`; see below). |
| `hub/imagemagick-policy.xml` | The ImageMagick security policy installed in the hub images. |
| `agent/Dockerfile` | The agent's container image: a static binary on `scratch`. |
| `compose.example.yaml` | Docker Compose example for the hub. |
| `compose.agent.example.yaml` | Docker Compose example for an agent on a storage appliance or a server. |
| `systemd/keepnet-hub.service` | System unit for the hub, running as its own user. |
| `systemd/keepnet-agent.service` | Reference copy of the agent's systemd user unit. |
| `launchd/keepnet.agent.plist` | Reference copy of the agent's macOS LaunchAgent. |
| `windows/keepnet-agent-task.xml` | Reference copy of the agent's Windows startup task. |

The agent's service files are generated for you: `keepnet-agent install` writes
the right one for the machine it runs on (and `--dry-run` shows what it would
do). The copies here are references, with placeholder user names and paths.
`keepnet-agent doctor` checks the result.

Every release also ships these files as `keepnet-deploy-<version>.tar.gz` (the
folder inside is `deploy/`), for setups without a checkout of the repository: the
non-Docker hub setup below needs `systemd/keepnet-hub.service`, and the Compose
examples need an `image:` line in place of their `build:` section.

Run `scripts/release.sh` for the release binaries, `scripts/check-containers.sh`
to build both images and run them against each other (a hub with its own HTTPS
and an agent that enrolls from environment variables), and
`scripts/check-previews.sh` for the preview tests that need real tools.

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
`--config`.

```sh
docker volume create keepnet-data
docker run --rm -it -v keepnet-data:/data keepnet-hub:dev user set-password --username owner
docker run -d --name keepnet-hub -p 127.0.0.1:7340:7340 \
  -e KEEPNET_PUBLIC_URL=https://hub.example.lan \
  -v keepnet-data:/data keepnet-hub:dev
```

**Data volume.** `/data` holds the database (`keepnet.db`, with the owner account, nodes and sessions), the file index (`index.db`) and the preview cache.
A named volume gets the right owner automatically; for a bind mount, make the
folder belong to uid and gid 10001 first (`chown 10001:10001 /srv/keepnet/hub`).
Back up `keepnet.db*` with the hub stopped; `index.db` and the previews rebuild on their own (see [docs/self-hosting.md](../docs/self-hosting.md#backups)).

**HTTPS.** Either put a reverse proxy in front (the hub then speaks plain HTTP
to it; set `KEEPNET_PUBLIC_URL` to the proxy's `https://` address) or give the
hub its own certificate: mount a certificate chain and key read-only and set
`KEEPNET_TLS_CERT` and `KEEPNET_TLS_KEY` (both PEM; the container user must be
able to read them). The hub picks up a renewed certificate on its own, or on
`SIGHUP`. `KEEPNET_PUBLIC_URL` must then start with `https://`. Agents on other
machines then reach the hub on the published port directly, for example
`-p 7340:7340`. Without HTTPS, only a hub on loopback works (browsers won't keep
the Secure session cookie otherwise).

**Health check.** `keepnet-hub healthcheck` (the image's `HEALTHCHECK`) calls the
hub's own session endpoint on the loopback address, over HTTPS when the hub's
TLS is on (it doesn't verify the certificate: it only asks whether the hub is
up). `docker ps` shows `(healthy)`.

**Hardware video.** Pass the device and the host's render group by number:
`--device /dev/dri --group-add "$(stat -c %g /dev/dri/renderD128)"` (in Compose:
`devices` and `group_add`). The image's own `video` group isn't enough for the
render node. See [docs/previews.md](../docs/previews.md#hardware-video).

**Stopping.** The hub shuts down gracefully on `SIGTERM` (what `docker stop` sends);
`tini` passes it on. It stops taking requests, then waits up to `shutdown_grace_secs`
(30 s by default) for file changes already running, so a stop can take about 35 s.
Docker's default stop timeout is 10 s: use `--stop-timeout 40` (Compose:
`stop_grace_period: 40s`, as in `compose.example.yaml`).

Build arguments: `ALPINE_VERSION`, `RUST_VERSION`, `NODE_VERSION` and
`PNPM_VERSION` (the base image and the toolchains the build uses),
`TOOL_PACKAGES` (the preview tools, as Alpine packages), `OFFICE_PACKAGES`
(what the `full` image adds), `HW_PACKAGES` (VAAPI drivers; set it to an empty
string for none, or to the Intel drivers alone to save about 200 MB), `VERSION`
(the version the binaries report, such as `0.1.0-rc2`, and the image label) and
`SOURCE` (the source link and image label). `PDFIUM_RELEASE` and the `PDFIUM_SHA256_*` sums next
to it pin the pdfium download; the build checks the archive against the sum before
unpacking it, and `scripts/fetch-pdfium.sh` reads the same lines, so that is the one
place to update. The Rust and web builds use BuildKit cache mounts, so rebuilds
after a code change are fast; without BuildKit the image still builds (the
architecture is then taken from the build machine, so cross-architecture builds
need `buildx`).

The Compose example builds the image from a checkout: run it in place, from the
repository root, with `docker compose -f deploy/compose.example.yaml build`
(its `build.context` is the repository root). To use it elsewhere, copy it, build
or pull an image yourself and replace the `build:` section with `image:`.

`scripts/check-previews.sh` builds the `tools-test` target (the tool set plus a
Rust toolchain) to run the tests that need real tools.

## Agent container image

For machines where you'd rather not install a service (a storage appliance that
runs apps as containers, a server you manage with Compose), the agent runs as a
container:

```sh
docker build -f deploy/agent/Dockerfile -t keepnet-agent:dev .
```

The image is the static musl binary on `scratch` plus the CA bundle: about 11 MB
(x86_64; an arm64 build is about the same). There's no shell in it.

- It runs as uid and gid 10001 unless you say otherwise. **Run it as the user
  that owns the data** (`--user 1000:1000`, or `user:` in Compose), and add
  supplementary groups by number with `--group-add` / `group_add` for data
  shared through a group. The agent can read what that user can read.
- `/config` is a volume holding the config file and the agent's credential. The
  directory is world-writable in the image (mode 1777), so a named volume works
  for any uid; the agent creates `/config/keepnet` itself, private to its user.
  For a bind mount, `chown` the host folder to the uid first.
- Mount the folders to serve under `/data` (`-v /srv/data/photos:/data/photos`),
  with `:ro` where you want a hard guarantee that nothing can change them.
- **Enrollment** happens on first start from the environment: set
  `KEEPNET_HUB_URL` and `KEEPNET_JOIN_TOKEN` (a token from the hub) and the agent
  enrolls itself, then saves its credential in `/config`. On later starts the
  token is ignored (the log says so); remove it from your Compose file whenever
  you like.
- Other settings: `KEEPNET_CA_CERT` (path of a mounted PEM, when the hub's
  certificate comes from your own CA), `KEEPNET_READ_ONLY_PATHS` (folders the agent
  must never write to; added to the config file's list, separated by `:`),
  `KEEPNET_INDEX_ROOTS` (folders the search index covers, separated by `:`),
  `KEEPNET_ALLOW_INSECURE_HTTP` (plain HTTP to a hub on loopback only) and
  `RUST_LOG`.
- The health check (`keepnet-agent healthcheck`) is healthy while the agent is
  connected to the hub or reconnecting; it turns unhealthy if the hub rejects
  the credential or the agent hangs. To check from outside, run
  `docker exec <container> /keepnet-agent doctor`.

```sh
docker run -d --name keepnet-agent --restart unless-stopped \
  --user 1000:1000 --group-add 1001 \
  -e KEEPNET_HUB_URL=https://hub.example.lan -e KEEPNET_JOIN_TOKEN=kjt_replace_me \
  -v keepnet-agent-config:/config \
  -v /srv/data/photos:/data/photos -v /srv/data/backups:/data/backups:ro \
  -e KEEPNET_READ_ONLY_PATHS=/data/backups -e KEEPNET_INDEX_ROOTS=/data \
  --read-only --cap-drop ALL --security-opt no-new-privileges:true \
  keepnet-agent:dev
```

`compose.agent.example.yaml` is the same with comments.

The images for both architectures are built natively on GitHub's x86_64 and arm64
runners when a release is tagged (`.github/workflows/release.yml`) and published
as one multi-architecture tag each: `<registry>/<owner>/<repo>/hub` (with `-full`
tags for the Office-capable hub) and `.../agent`.

## Third-party software in the images

Keepnet itself is AGPL-3.0-only; the image carries the text at
`/usr/share/licenses/keepnet/LICENSE`. The hub image also installs other
software, which runs as separate programs or shared libraries under its own
license. Licenses are as declared by Alpine 3.23's packages and each project:

- ffmpeg: GPL-2.0-or-later and LGPL-2.1-or-later (Alpine builds it with GPL
  components, so treat it as GPL-2.0-or-later)
- libvips: LGPL-2.1-or-later
- ImageMagick: the ImageMagick License (Apache-2.0 style)
- pdfium (a prebuilt library from the pdfium-binaries project): BSD-3-Clause
  and Apache-2.0
- LibreOffice, in the `full` image only: MPL-2.0
- the Alpine base system, tini, fonts and the other libraries those packages
  pull in, each under its own license

Where a package ships its license texts, they are under `/usr/share/licenses`
in the image; the rest are in Alpine's package metadata. The agent image holds
only the Keepnet agent, the CA bundle and the license text.

The Rust and web dependencies are all under permissive or weak-copyleft
licenses that work with the AGPL: MIT, Apache-2.0, BSD, ISC, Zlib, MPL-2.0,
Unicode-3.0, CDLA-Permissive-2.0 (the webpki root data) and IJG (the JPEG code).

## Running without containers

- **Agent:** download the binary from a release, then `keepnet-agent join <hub-url>
  --token <token>` and `keepnet-agent install` (systemd user unit on Linux, a
  LaunchAgent on macOS, a startup task or a Windows service on Windows). The
  unit, plist and task files above are what `install` writes.
- **Hub:** `systemd/keepnet-hub.service` (in the release's
  `keepnet-deploy-<version>.tar.gz`, or this repository) is a system unit with the
  setup steps in its header: a `keepnet` user, the binary, the web bundle from
  the release, a config file. The glibc binary loads pdfium and finds ffmpeg and friends on
  `PATH`, so install the tools you want previews from.
