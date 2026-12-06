# Configuration

## Hub

The hub reads a TOML file (`keepnet-hub serve --config hub.toml`, or the path in
`KEEPNET_CONFIG`). Every key can be overridden with an environment variable.

| Key | Env var | Default | Meaning |
| --- | --- | --- | --- |
| `listen` | `KEEPNET_LISTEN` | `127.0.0.1:7340` | Address and port to listen on. Use `0.0.0.0:7340` in a container. |
| `public_url` | `KEEPNET_PUBLIC_URL` | `http://127.0.0.1:7340` | The URL browsers and agents use to reach the hub. Shown in join commands. |
| `data_dir` | `KEEPNET_DATA_DIR` | `./data` | Holds the SQLite databases, `keepnet.db` (accounts, nodes, settings, audit log) and `index.db` (the file index), and the preview cache (`previews/`). |
| `ui_dir` | `KEEPNET_UI_DIR` | `./web/dist` if present | The built web UI. |
| `preview_cache_mb` | `KEEPNET_PREVIEW_CACHE_MB` | `10240` | Preview cache size limit in MB. The least recently used previews are removed when it's exceeded. |
| `trash_days` | `KEEPNET_TRASH_DAYS` | `30` | Days trash is kept (used once trash exists). |
| `dev_mode` | `KEEPNET_DEV_MODE` | `false` | Enables development-only endpoints. Never enable it in a real deployment. |
| `insecure_cookies` | `KEEPNET_INSECURE_COOKIES` | `false` | Drops the `Secure` cookie flag. Happens automatically when `public_url` is plain HTTP on a loopback address. |
| `trust_forwarded_for` | `KEEPNET_TRUST_FORWARDED_FOR` | `false` | Use `X-Forwarded-For` for the client IP (login rate limiting, audit log) when behind a reverse proxy. |

Example:

```toml
listen = "0.0.0.0:7340"
public_url = "https://hub.example.lan"
data_dir = "/var/lib/keepnet"
```

### Previews

The `[previews]` table configures the tools the hub uses for thumbnails and
previews and how much work it does at once. Every tool is optional: one that isn't
found turns off the previews that need it. The container images have all of them
on `PATH`. See [previews.md](previews.md) for what each one does.

| Key | Env var | Default | Meaning |
| --- | --- | --- | --- |
| `ffmpeg` | `KEEPNET_FFMPEG` | `ffmpeg` | ffmpeg program: video posters, audio cover art, transcoding. |
| `ffprobe` | `KEEPNET_FFPROBE` | `ffprobe` | ffprobe program: media details. |
| `vips` | `KEEPNET_VIPS` | `vips` | libvips' `vips` command: image thumbnails, HEIC/HEIF, TIFF. |
| `magick` | `KEEPNET_MAGICK` | `magick` | ImageMagick 7's `magick` command: camera RAW and PSD. |
| `soffice` | `KEEPNET_SOFFICE` | `soffice` | LibreOffice: Word, Excel, PowerPoint and OpenDocument files. |
| `pdfium_lib` | `KEEPNET_PDFIUM_LIB` | searched | Path to `libpdfium.so` for PDF thumbnails. When set, only that file is tried (if it doesn't work, PDF thumbnails are off and the reason is shown). Unset: looks in `/usr/lib`, `/usr/local/lib`, `/opt/pdfium/lib` and next to the hub binary. The container images set it. |
| `hw_accel` | `KEEPNET_HW_ACCEL` | `auto` | Hardware video encoding: `auto` (try VAAPI, then QSV, at startup), `vaapi` or `qsv` (try only that one), or `none` (software only). A hardware encoder that doesn't work falls back to software. The container images have VAAPI drivers but no QSV (VPL) runtime, so on Intel they use VAAPI. In a container the render node also needs `--device /dev/dri` and the host's render group ID, see [previews.md](previews.md#hardware-video). |
| `vaapi_device` | `KEEPNET_VAAPI_DEVICE` | first `/dev/dri/renderD*` | The VAAPI render node. |
| `max_transcodes` | `KEEPNET_MAX_TRANSCODES` | `2` | Video transcodes that may run at once. More requests wait briefly, then get a "busy" answer. |
| `thumbnail_workers` | | `0` | Thumbnails made at once. `0`: half the CPUs, between 1 and 4. |
| `max_input_mb` | | `512` | Largest image or PDF the hub downloads to convert or thumbnail. |
| `office_max_input_mb` | | `100` | Largest Office file the hub converts. |
| `timeout_secs` | | `60` | Time limit for one image or PDF conversion. |
| `office_timeout_secs` | | `120` | Time limit for one Office conversion. |
| `memory_limit_mb` | | `2048` | Memory limit for converter processes: an address-space limit for libvips, ImageMagick and the pdfium worker, and a heap limit for ffmpeg and LibreOffice. |

Example:

```toml
preview_cache_mb = 20480

[previews]
hw_accel = "vaapi"
max_transcodes = 3
soffice = "/opt/libreoffice/program/soffice"
```

Manage the owner account from the command line:

```sh
keepnet-hub user set-password --config hub.toml            # prompts
printf '%s\n' "$PW" | keepnet-hub user set-password --password-stdin
```

Setting a password signs out every session.

### The index

`index.db` holds every node's file entries for search and offline browsing. It is
derived data: delete it (with the hub stopped) and agents send everything again
on their next connect. Plan for roughly 300 to 500 bytes of disk per indexed
entry.

Index settings are edited in the web UI (**Admin → Indexing**) and pushed to
agents:

- **Ignore list** (all nodes): names and paths left out of the index and search.
  Browsing ignored folders still works. One pattern per line: `node_modules/`
  (a trailing `/` matches folders only), `*.tmp` (a name anywhere), `/srv/data/scratch`
  (a full path), `~/Library/Caches` (under the agent user's home folder). `*` and
  `?` match within one path segment. Lines starting with `#` are comments.
  Matching ignores case on Windows and macOS agents.
- **Network mounts** (per node): NFS, SMB and other network filesystems are left
  out by default, so a share mounted on several machines isn't indexed several
  times. Turn a mount on for the one node that should index it. Network mounts
  are rescanned on a schedule rather than watched.

**Serve the UI over HTTPS.** Session cookies are `Secure`, so login only works over
HTTPS (or plain HTTP on `localhost`/`127.0.0.1` for development). Put the hub
behind a reverse proxy or a VPN that provides TLS.

## Agent

`keepnet-agent join <hub-url> --token <token>` writes the agent's config file with
owner-only permissions. Default location:

| OS | Path |
| --- | --- |
| Linux | `~/.config/keepnet/agent.toml` |
| macOS | `~/Library/Application Support/keepnet/agent.toml` |
| Windows | `%APPDATA%\keepnet\agent.toml` |

Override it with `--config <path>` or `KEEPNET_AGENT_CONFIG`.

| Key | Meaning |
| --- | --- |
| `hub_url` | The hub the agent enrolled with. It connects only there. |
| `node_id`, `node_name` | Set at enrollment. |
| `credential` | The agent's secret. Keep the file private; revoke it from the hub's admin page if it leaks. |
| `allow_insecure_http` | Allow `http://`/`ws://` to the hub. Only honored for loopback hub URLs (development). |
| `ca_cert` | Extra CA certificate (PEM) to trust for the hub, e.g. a private CA. Set with `join --ca-cert`. |
| `read_only_paths` | Paths the agent refuses to write under, enforced by the agent itself. |
| `[index]` | Indexing knobs for this machine (below). `join` keeps this table when it rewrites the file. |

```toml
[index]
enabled = true              # false turns indexing off; the node is browsable only while online
roots = ["/srv/data"]       # index only these folders instead of every local filesystem
max_watches = 65536         # Linux: most per-folder change watches; the rest are rescanned on a schedule
rescan_interval_mins = 60   # how often unwatched folders and opted-in network mounts are rescanned
full_scan_hours = 24        # full rescan interval, to catch anything the watcher missed
```

By default the agent indexes every local filesystem its user can read, minus
pseudo and temporary filesystems (proc, sysfs, tmpfs, cgroup, ...), container
overlay layers, network mounts that weren't opted in, and the ignore list. It
keeps a small `index-state.json` next to its config file.

On Linux, each watched folder uses one inotify watch. If the kernel limit
(`/proc/sys/fs/inotify/max_user_watches`) is reached, the admin page says so and
the remaining folders are rescanned on a schedule; raise the limit with
`sysctl fs.inotify.max_user_watches=524288` (and persist it in `/etc/sysctl.d/`)
for real-time updates everywhere.

Log verbosity follows `RUST_LOG` (default `info`).
