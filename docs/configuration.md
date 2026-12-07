# Configuration

## Hub

The hub reads a TOML file (`keepnet-hub serve --config hub.toml`, or the path in
`KEEPNET_CONFIG`). Most keys can be overridden with an environment variable; the
exceptions are the six `[previews]` keys with no variable in the table below. A
variable that is empty or only spaces counts as unset. Boolean variables take
`1`, `true`, `yes` or `on`, and `0`, `false`, `no` or `off`; anything else stops
the hub at startup. The hub also refuses a config file with a key it doesn't
know, in any table.

| Key | Env var | Default | Meaning |
| --- | --- | --- | --- |
| `listen` | `KEEPNET_LISTEN` | `127.0.0.1:7340` | Address and port to listen on, as an IP address and port (not a host name). Use `0.0.0.0:7340` in a container. |
| `public_url` | `KEEPNET_PUBLIC_URL` | `http://127.0.0.1:7340` | The URL browsers and agents use to reach the hub. Shown in join commands. Must start with `http://` or `https://`. |
| `data_dir` | `KEEPNET_DATA_DIR` | `./data` | Holds the SQLite databases, `keepnet.db` (accounts, nodes, settings, audit log) and `index.db` (the file index), and the preview cache (`previews/`). |
| `ui_dir` | `KEEPNET_UI_DIR` | `./web/dist` if present | The built web UI. |
| `preview_cache_mb` | `KEEPNET_PREVIEW_CACHE_MB` | `10240` | Preview cache size limit in MB. The least recently used previews are removed when it's exceeded. |
| `trash_days` | `KEEPNET_TRASH_DAYS` | `30` | Days trashed items are kept. Once an hour the hub asks every online node to delete older ones. `0` keeps them until you empty the trash. |
| `shutdown_grace_secs` | `KEEPNET_SHUTDOWN_GRACE_SECS` | `30` | How long a shutdown waits for file changes already running (trash, restore, purge, uploads, the last steps of a transfer item) before it closes the node connections. A change cut off at the limit can be repeated; the Activity page shows what completed. Give your service manager or container runtime a longer stop timeout (see [Stopping](self-hosting.md#stopping-the-hub)). |
| `dev_mode` | `KEEPNET_DEV_MODE` | `false` | Reports `dev_mode: true` in the session info and logs a warning at startup. Used by `scripts/dev.sh`. Never enable it in a real deployment. |
| `insecure_cookies` | `KEEPNET_INSECURE_COOKIES` | `false` | Drops the `Secure` cookie flag. Happens automatically when `public_url` is plain HTTP on a loopback address. |
| `trust_forwarded_for` | `KEEPNET_TRUST_FORWARDED_FOR` | `false` | Use `X-Forwarded-For` for the client IP (login rate limiting, audit log) when behind a reverse proxy. The hub uses the last entry, the one your proxy appends. Leave it off without a proxy (including with the hub's own `[tls]`), or clients can spoof their address. |
| `source_url` | `KEEPNET_SOURCE_URL` | unset (the address baked in at build time, if any) | Where this hub's source code is published. The web UI shows it as a **Source** link, which is how the hub meets section 13 of the AGPL: a modified hub has to offer its users the source of the version they are using. Must start with `http://` or `https://` (anything else stops the hub at startup, so the link can't be a `javascript:` address). Unset or blank: the address given when the hub was built (the release images are built with the project's own repository address), and if there is none, no link. If you run a modified hub, set this to where you publish your changes. |
| `[tls]` `cert` | `KEEPNET_TLS_CERT` | unset | PEM certificate chain (leaf first). Set with `key` to make the hub serve HTTPS itself. See [HTTPS](#https). |
| `[tls]` `key` | `KEEPNET_TLS_KEY` | unset | PEM private key (PKCS#8, PKCS#1 or SEC1) for `cert`. |
| `[transfers]` `max_active` | `KEEPNET_TRANSFERS_MAX_ACTIVE` | `4` | Files copied between nodes at the same time, across every job. At least 1. |
| `[transfers]` `per_node` | `KEEPNET_TRANSFERS_PER_NODE` | `2` | Files copied at the same time that involve any one node, as source or destination. At least 1. |
| `[transfers]` `max_bytes_per_sec` | `KEEPNET_TRANSFERS_MAX_BYTES_PER_SEC` | `0` | Bandwidth limit for all copies between nodes together, in bytes per second. `0` is unlimited. |

Log verbosity follows `RUST_LOG` (`info` by default; `debug` for more).

Example:

```toml
listen = "0.0.0.0:7340"
public_url = "https://hub.example.lan"
data_dir = "/var/lib/keepnet"
```

### HTTPS

The hub speaks plain HTTP unless you give it a certificate. Either put a reverse
proxy in front of it, or set `[tls]`:

```toml
public_url = "https://hub.example.lan:7340"

[tls]
cert = "/etc/keepnet/hub.pem"
key  = "/etc/keepnet/hub.key"
```

- `cert` and `key` go together: set both or neither (the same goes for
  `KEEPNET_TLS_CERT` and `KEEPNET_TLS_KEY`, which override the file). A missing or
  unreadable file, or a key that doesn't match the certificate, stops the hub at
  startup with a message.
- With TLS on, `public_url` must start with `https://`, or the hub refuses to
  start and tells you to set `KEEPNET_PUBLIC_URL`. Session cookies carry `Secure`.
- The hub reloads the certificate and key when it receives `SIGHUP` (Unix) and
  when either file's modification time changes (checked every 30 seconds). If a
  reload fails, the hub keeps serving the old certificate and logs an error. New
  connections get the new certificate; open ones keep the old one.
- The TLS handshake has a 10-second limit, and a slow or failing client can't
  hold up others. The hub offers HTTP/1.1 only, which is what WebSockets need.
- Don't set `trust_forwarded_for` for a hub serving TLS itself: with no proxy,
  `X-Forwarded-For` comes from the client and would let it pick its own address.
- Agents trust the system's certificate store plus the CA certificate given with
  `keepnet-agent join --ca-cert`, so a certificate from a private CA needs that
  option (see [self-hosting.md](self-hosting.md#a-private-ca)).

`keepnet-hub healthcheck` loads the config like `serve` does, connects to the
hub's listen port on the local machine (using TLS when `[tls]` is set, without
verifying the certificate, and sending no secrets), requests `/api/v1/session`
and exits 0 when it gets an HTTP 200. Otherwise it prints why and exits 1. It gives
up after 5 seconds. The container images use it as their health check.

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
| `hw_accel` | `KEEPNET_HW_ACCEL` | `auto` | Hardware video encoding: `auto` (try VAAPI, then QSV, at startup), `vaapi` or `qsv` (try only that one), or `none` (software only); any other value stops the hub at startup. A hardware encoder that doesn't work falls back to software. The container images have VAAPI drivers but no QSV (VPL) runtime, so on Intel they use VAAPI. In a container the render node also needs `--device /dev/dri` and the host's render group ID, see [previews.md](previews.md#hardware-video). |
| `vaapi_device` | `KEEPNET_VAAPI_DEVICE` | first `/dev/dri/renderD*` | The VAAPI render node. |
| `max_transcodes` | `KEEPNET_MAX_TRANSCODES` | `2` | Video transcodes that may run at once. At least 1. More requests wait briefly, then get a "busy" answer. |
| `thumbnail_workers` | | `0` | Thumbnails made at once. `0`: half the CPUs, between 1 and 4. |
| `max_input_mb` | | `512` | Largest image or PDF the hub downloads to convert or thumbnail. |
| `office_max_input_mb` | | `100` | Largest Office file the hub converts. |
| `timeout_secs` | | `60` | Time limit for one image or PDF conversion. |
| `office_timeout_secs` | | `120` | Time limit for one Office conversion. |
| `memory_limit_mb` | | `2048` | Memory limit for converter processes: an address-space limit for libvips, ImageMagick and the pdfium worker, and a heap limit for ffmpeg. LibreOffice's heap limit is twice this value (4096 MB by default). |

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

Enroll and inspect nodes without the web UI:

```sh
keepnet-hub node join-token [--name node-a] [--reenroll <node-id>] [--expires-in 1h]
keepnet-hub node list [--json]
```

`node join-token` prints one token, `kjt_...`, alone on one line of standard
output; everything else it says goes to standard error, so `TOKEN=$(keepnet-hub
node join-token)` captures just the token. The token works once. `--name` fixes
the new node's name (lowercase letters, digits and dashes; it must be free),
`--reenroll` replaces the credential of an existing node and keeps its name and
data, and the two can't be combined. `--expires-in` takes `90s`, `30m`, `2h`,
`1d` or a plain number of seconds, from `1m` to `7d`; the default is `1h`, the
same as the web UI. The Activity page records it as done by `cli`.

`node list` prints a table of name, id, status, OS and agent version, or with
`--json` an array of objects with `id`, `name`, `online`, `revoked`,
`last_seen_ms` (null if the node never connected), `os`, `arch`, `hostname`,
`agent_version`, `enrolled_at_ms`, and what the agent last reported for the
sidebar: `home_path` and `start_path` (wire paths, or null) and `places` (a list
of `{name, path, kind}`). A node is `online` when it isn't revoked
and the hub saw it in the last 150 seconds (a connected agent is recorded every
60 seconds), so this comes from the database: it works with the hub stopped, and
a node that just disconnected can still show as online for a couple of minutes.

Both commands read the same configuration as `serve` (`--config`,
`KEEPNET_CONFIG`, `KEEPNET_DATA_DIR` and the rest). They work whether or not the
hub is running, and create the database if it doesn't exist yet. Run them as the
user the hub runs as, so the database files keep their owner. See
[Headless enrollment](self-hosting.md#headless-enrollment).

### Transfers between nodes

Copies and moves between nodes are jobs on the hub, stored in `keepnet.db`: they
keep running when the browser tab closes, wait while a node they need is offline,
and pick up from the last byte the destination confirmed after a dropped
connection, an agent restart or a hub restart. Every byte goes through the hub,
so a copy between two fast machines runs at most at the hub's own link speed.
The hub holds less than 1 MiB per file in transit: a slow
destination slows the source down instead of filling the hub's memory.

Within a job, files are copied one at a time; several jobs run side by side up to
the `[transfers]` limits above. Lower `per_node` if a node with slow disks or a
slow link gets overwhelmed, and set `max_bytes_per_sec` to keep transfers from
saturating your network.

```toml
[transfers]
max_active = 4
per_node = 2
max_bytes_per_sec = 50_000_000   # about 400 Mbit/s
```

Unfinished data on the destination lives in a hidden `.keepnet-partial-*` file or
folder next to the target until the copy is verified and renamed into place.
Cancelling a job removes it; a failed job keeps it so that retrying resumes.

### The index

`index.db` holds every node's file entries for search and offline browsing. It is
derived data: delete it (with the hub stopped) and agents send everything again
on their next connect. Plan for roughly 1 KB of disk per indexed entry: about
800 bytes for typical paths of around 110 characters, and more for deep or long
ones (about 55 bytes plus 7 bytes per character of the full path). Most of it is
the substring-search index, which covers every entry's folder path. A few million
entries take a few gigabytes; see
[performance.md](performance.md#how-big-the-index-is).

Index settings are edited in the web UI (**Admin → Indexing**) and pushed to
agents:

- **Ignore list** (all nodes): names and paths left out of the index and search.
  Browsing ignored folders still works. One pattern per line: `node_modules/`
  (a trailing `/` matches folders only), `*.tmp` (a name anywhere), `/srv/data/scratch`
  (a full path), `~/Library/Caches` (under the agent user's home folder). `*` and
  `?` match within one path segment. Lines starting with `#` are comments.
  Matching ignores case on Windows and macOS agents. A list holds at most 500
  patterns of 1,024 bytes each.
  A new hub starts with these patterns:
  - Build output, caches and clutter, anywhere: `node_modules/`, `.git/`, `.hg/`,
    `.svn/`, `target/`, `__pycache__/`, `.cache/`, `.pytest_cache/`, `.mypy_cache/`,
    `.tox/`, `.gradle/`, `.next/`, `.venv/`, `.Trash-*/`, `.keepnet-trash/`,
    `.keepnet-partial*`, `~/Library/Caches`, `$Recycle.Bin/`,
    `System Volume Information/`, `lost+found/`, `.DS_Store`, `Thumbs.db`, and the
    macOS volume metadata folders `.Spotlight-V100/`, `.fseventsd/`,
    `.DocumentRevisions-V100/`, `.TemporaryItems/` and `.Trashes/`.
  - **Operating system and installed software**, so a node that indexes its whole
    filesystem doesn't fill the index with files nobody searches for. Linux:
    `/usr`, `/bin`, `/sbin`, `/lib`, `/lib32`, `/lib64`, `/libx32`, `/boot`,
    `/proc`, `/sys`, `/dev`, `/snap`, `/var/cache`, the package databases
    (`/var/lib/dpkg`, `/var/lib/apt`, `/var/lib/rpm`, `/var/lib/pacman`), Snap and
    Flatpak storage, `/nix/store`, Homebrew on Linux and the swap files
    `/swapfile` and `/swap.img`. Container images and layers: the Docker storage
    folders under `/var/lib/docker` (`overlay2`, `image`, `containers`, `buildkit`
    and the other storage drivers), `/var/lib/containerd`, and the Podman layers
    under `/var/lib/containers/storage` and `~/.local/share/containers/storage`.
    macOS: `/System`, `/private/var`, `/Library/Caches`, `/Library/Developer`,
    `/Library/Frameworks`, `/Library/Java`, `/Library/Apple`, `/opt/homebrew`,
    Xcode's `DerivedData` and `CoreSimulator` in the home folder's `Library`, and
    the inside of every application bundle in `/Applications` (also one folder
    down) and `~/Applications`: the `.app` itself stays searchable, what is in it
    doesn't. Windows, on every drive: `Windows`, `Windows.old`, `Program Files`,
    `Program Files (x86)`, `Program Files (Arm)`, `ProgramData`, `Recovery`, the
    setup and recovery folders (`$WinREAgent`, `$Windows.~*`, `$SysReset`,
    `$GetCurrent`, `Config.Msi`), `pagefile.sys`, `hiberfil.sys` and `swapfile.sys`,
    and each user's `AppData\Local` and `AppData\LocalLow`, which hold per-user
    program installs, browser profiles and caches. `AppData\Roaming` stays indexed.

  **Browsing is not affected**: these folders are still listed, opened and
  downloaded as usual; they just don't show up in search. Folders where people keep their own files stay indexed: `/home`,
  `/srv`, `/mnt`, `/media`, `/opt`, `/data`, `/run/media`, Docker volumes,
  `/Users` and the like.

  To index one of these folders after all, delete its line from the list.
  A path pattern matches only that exact folder, and an index root is never
  ignored itself, so a node whose index root is below one (say `/usr/local/data`)
  indexes everything under that root. **Restore defaults** puts the whole
  built-in list back.

  **On upgrade** a hub that saved its own list earlier gets the new built-in
  patterns appended to it once, at its first start on the new version; nothing
  in your list changes or is reordered. The hub remembers which built-in
  patterns it has offered, so one you deleted from your list stays deleted, and a
  pattern added in a later release is appended once as well. (A hub that never
  saved a list simply follows the built-in defaults.) The agents then rescan with
  the new list, and the entries of the newly ignored folders leave the index as
  that scan reaches them. The change is recorded in the audit log
  (`index.settings_changed`, actor `system`).

  The database file doesn't get smaller by itself: SQLite keeps the freed pages
  for new entries. If `index.db` is far larger than it needs to be after the
  rescans finish, stop the hub and delete `index.db` (agents send everything
  again on their next connect, so you get a fresh, compact file), or run
  `sqlite3 index.db VACUUM` with the hub stopped and enough free disk for a
  second copy of the file.
- **Network mounts** (per node): NFS, SMB and other network filesystems are left
  out by default, so a share mounted on several machines isn't indexed several
  times. Turn a mount on for the one node that should index it. Network mounts
  are rescanned on a schedule rather than watched.

**Serve the UI over HTTPS.** Session cookies are `Secure`, so login only works over
HTTPS (or plain HTTP on `localhost`/`127.0.0.1` for development). Put the hub
behind a reverse proxy or a VPN that provides TLS, or give it a certificate
with `[tls]`. [self-hosting.md](self-hosting.md#https) walks through each.

## Agent

The agent is one binary, `keepnet-agent`. Its commands:

| Command | What it does |
| --- | --- |
| `join <hub-url> --token <token>` | Enroll this machine and write the config file. Flags: `--ca-cert <pem>` (trust this CA for the hub), `--allow-insecure-http` (plain `http://` to a loopback hub, for development). The token can also come from `KEEPNET_JOIN_TOKEN`. |
| `run` | Connect to the hub and serve files until stopped. `--log-file <path>` appends the log to a file instead of standard error (the file is rotated to `<path>.old` at start when it's over 10 MB). Without a config file, and with `KEEPNET_HUB_URL` and `KEEPNET_JOIN_TOKEN` set, it enrolls first (see [Containers](#containers)). |
| `install` | Set the agent up to start at login or boot: a systemd unit on Linux (enabled, then restarted, so running it again after an upgrade restarts the agent), a LaunchAgent that runs the agent through a launcher on macOS (the launcher holds the Full Disk Access grant, so upgrades keep it), a startup task on Windows. Running it again restarts the agent; on Windows it first stops every process running the task's (or service's) binary and waits for them to exit, since ending the task alone leaves the agent running. The service account or `--user` must be able to read the binary (use `/usr/local/bin` or `C:\Program Files\keepnet\` for those installs). A Linux system unit refuses a config owned by someone other than `--user`. The Windows service mode hands the config's folder to the service account with `icacls` and leaves the service stopped until you set its password; see [self-hosting.md](self-hosting.md#windows). Flags: `--dry-run`, `--system` and `--user <name>` (Linux system unit), `--service` and `--service-account <account>` (Windows service), `--allow-root`, `--binary <path>`, `--no-start`. |
| `upgrade` | Run from a new binary: find the existing install, stop the agent, copy this binary over the installed one and start the agent again. The config stays, and so does a macOS Full Disk Access grant. A Windows service is stopped and started, not reconfigured, so its password stays. See [self-hosting.md](self-hosting.md#upgrading). Flags: `--dry-run`, `--system` and `--user <name>` (Linux system unit), `--service` (Windows service), `--no-start`. |
| `uninstall` | Stop the agent and remove what `install` set up; the config folder (config, `index-state.json`, `agent-status.json`, `partials.journal`) stays, so delete it yourself for a full cleanup. Flags: `--dry-run`, `--system`, `--user <name>`, `--service`. |
| `doctor` | Check the setup and say how to fix each problem. `--json` prints the report as JSON; `--timeout <secs>` is the limit for each network step (default 10). Exits 1 if a check failed. For a Windows service, run it as the service account. See [Troubleshooting](self-hosting.md#troubleshooting) for the checks. |
| `healthcheck` | Exit 0 when the running agent is connected or reconnecting, 1 otherwise. Reads the status file (below). Used by the container health check. |
| `version` | Print the agent and protocol versions. |

`--config <path>` (or `KEEPNET_AGENT_CONFIG`) works with every command and
chooses the config file. [self-hosting.md](self-hosting.md#enroll-agents) shows the
commands in use.

`keepnet-agent join` writes the agent's config file with owner-only permissions.
Default location:

| OS | Path |
| --- | --- |
| Linux | `~/.config/keepnet/agent.toml` |
| macOS | `~/Library/Application Support/keepnet/agent.toml` |
| Windows | `%APPDATA%\keepnet\agent.toml` |
| Container image | `/config/keepnet/agent.toml` |

On Windows the file, and its folder when the agent creates it, get an
owner-only access list that grants just your account, so other users on the
machine can't read the credential. `doctor` checks that the file is still private
(it accepts access for the system and for Administrators too), and checks the
folder as well when it's named `keepnet`, as in the default locations and the
container image.

| Key | Meaning |
| --- | --- |
| `hub_url` | The hub the agent enrolled with. It connects only there. |
| `node_id`, `node_name` | Set at enrollment. |
| `credential` | The agent's secret. Keep the file private; revoke it from the hub's admin page if it leaks. |
| `allow_insecure_http` | Allow `http://`/`ws://` to the hub. Only honored for loopback hub URLs (development). |
| `ca_cert` | Extra CA certificate (PEM) to trust for the hub, e.g. a private CA. Set with `join --ca-cert`. The agent stores the file's absolute path and reads it each time it connects, so keep the file where it is. |
| `read_only_paths` | Folders (or files) the agent refuses to change: no uploads, edits, renames, moves out, trash or deletes at or below them, and no deleting, moving or trashing a folder that contains one. Enforced by the agent itself, also through symlinks, regardless of letter case on macOS and Windows, and on Linux and macOS by file identity (another spelling on a case-insensitive drive, a bind mount or a hard link is still read-only). |
| `trash_roots` | Extra folders that can hold a `.keepnet-trash`, used first for items on the same filesystem. Optional. |
| `trash_roots_only` | `true` uses only `trash_roots` (no trash at volume roots or in the home folder). Meant for tests and development. |
| `start_path` | The folder the UI opens this machine at: an absolute native path (`/srv/data`, `D:\Data`). See [Start folder and places](#start-folder-and-places). Optional. |
| `places` | Extra sidebar shortcuts, one `[[places]]` table each with a `name` (1 to 64 characters) and an absolute native `path`. At most 56. Optional. |
| `default_places` | `false` leaves Home and the well-known user folders out of the machine's places. Default `true`. |
| `[index]` | Indexing knobs for this machine (below). `join` keeps this table, and `start_path`, `places` and `default_places`, when it rewrites the file. |

### Environment variables

| Variable | Meaning |
| --- | --- |
| `KEEPNET_AGENT_CONFIG` | Path of the config file (same as `--config`). |
| `KEEPNET_HUB_URL` | With `KEEPNET_JOIN_TOKEN`: the hub to enroll with when `run` starts without a config file. |
| `KEEPNET_JOIN_TOKEN` | The join token. Also read by `join` as a fallback for `--token`. Ignored by `run` once the config file exists, so remove it after the first start. |
| `KEEPNET_CA_CERT` | Path of a PEM file with the CA certificate for the hub, used for that first-start enrollment (and kept in the config, like `--ca-cert`). |
| `KEEPNET_ALLOW_INSECURE_HTTP` | `true` to allow a plain-HTTP, loopback hub for that first-start enrollment (development only). |
| `KEEPNET_READ_ONLY_PATHS` | Extra read-only paths, as a list separated like `PATH` (`:` on Linux and macOS, `;` on Windows). They are added to `read_only_paths` from the file, so the variable can only add protection. Never written to the file. |
| `KEEPNET_INDEX_ROOTS` | A list in the same syntax. When set and not empty it replaces `[index] roots`. Never written to the file. |
| `KEEPNET_START_PATH` | One absolute path (not a list). When set and not empty it replaces `start_path`. Never written to the file. |
| `RUST_LOG` | Log verbosity (`info` by default; `debug` for more). |

An empty variable counts as unset. If only one of `KEEPNET_HUB_URL` and
`KEEPNET_JOIN_TOKEN` is set and there's no config file, `run` stops and names
the missing one.

### Start folder and places

Each machine in the web UI has a sidebar entry and opens at one folder. The agent
tells the hub about the folders it knows when it connects (the hub keeps them
while the agent is offline), so a change to `start_path`, `places` or
`default_places` shows up after the agent restarts.

**Which folder a machine opens at**, first match wins:

1. The folder you chose with **Set as start folder** in the folder's menu (kept
   with your other preferences on the hub, so it follows you between browsers).
   **Reset start folder** goes back to the rest of this list.
2. The agent's `start_path`.
3. The home folder of the user the agent runs as.
4. `/`.

**Places** are the shortcuts under a machine in the sidebar, in this order:

1. **Home**, then the folders **Desktop**, **Documents**, **Downloads**,
   **Pictures**, **Music** and **Videos**, each only if it exists. On Linux these
   come from the user's XDG folders (`user-dirs.dirs`; a folder turned off there
   stays off), or `~/Desktop` and so on when there is no such file; on macOS and
   Windows they are the system's standard folders (on macOS, Videos is
   `~/Movies`). There is no home folder, and so none of these, for a service
   account or a container whose `HOME` is `/`.
2. Your `[[places]]` entries, in file order. These are listed even if the folder
   is missing right now (an unmounted share, an unplugged drive), because the
   agent reports them once per connection. A place whose path is already listed
   is left out.

Mounted volumes and network shares are not places here: the UI lists them
itself from the volumes the agent reports.

On macOS the agent never reads the contents of Desktop, Documents, Downloads or
any other protected folder to build places. Until the agent has Full Disk Access
it leaves those folders out of its places altogether (it won't open them yet, so
a shortcut would only lead to an error), along with any `[[places]]` entry or
`start_path` inside one or under `/Volumes`, without even checking that they
exist. With the grant, the other folders are checked with a single `stat` on
their path, which doesn't make macOS ask for permission, so connecting never
triggers a privacy prompt. Places are reported when the agent connects, so after
you grant Full Disk Access the protected folders appear the next time it
reconnects (restart the agent to see them at once).

`start_path` and `path` must be absolute, without `.` or `..` parts; the agent
refuses to start on a config that breaks this, and names the key. Put these keys
above the `[index]` table in the file; `[[places]]` goes after it or anywhere
else after the plain keys.

A container that serves data mounted under `/data` has a home folder (`/config`)
nobody wants to browse, so it turns the defaults off and lists its own folders:

```toml
start_path = "/data"
default_places = false

[[places]]
name = "Photos"
path = "/data/photos"

[[places]]
name = "Backups"
path = "/data/backups"
```

Or, without editing the file, `KEEPNET_START_PATH=/data` in the container's
environment sets just the start folder.

### Containers

The agent image runs `keepnet-agent run` as uid and gid 10001 unless you set
another user. It sets `KEEPNET_AGENT_CONFIG=/config/keepnet/agent.toml` and
`HOME=/config`; `/config` is a volume, and the agent creates `/config/keepnet`
as a private folder. Mount the folders to serve under `/data/<name>`. On first
start, `KEEPNET_HUB_URL` and `KEEPNET_JOIN_TOKEN` enroll the agent; after that
the config in `/config` is used and the token is ignored. Before it uses the
token, the agent checks that its uid can write `/config/keepnet`; if not (or if
an existing config can't be looked at), it stops with a message and the token is
unspent. Fix it by running the container as the folder's owner or changing the
host folder or volume's owner to the container's uid. The image's health
check runs `keepnet-agent healthcheck`. See
[self-hosting.md](self-hosting.md#storage-appliances-and-other-container-hosts)
for a full walkthrough.

### The status file

While it runs, the agent writes `agent-status.json` next to its config file (so
`/config/keepnet/agent-status.json` in the image). It holds the connection state
(`starting`, `connected`, `disconnected`, `rejected`, `incompatible` or `stopped`, the last word of an agent that shut down on purpose), when that
state began, the last error, the agent's version and process ID, an indexing
summary, and, on macOS, whether Full Disk Access was granted. It's rewritten on
every change and once a minute. `keepnet-agent healthcheck` and `doctor` read it:
a file that hasn't been updated for three minutes means the agent has stopped or
hung, and an agent that has been disconnected or starting for over five minutes,
or that was rejected, is incompatible or has stopped, is unhealthy. The file is owner-only
and is safe to delete; the agent writes a new one.

### Indexing and watching

```toml
[index]
enabled = true              # false turns indexing off; the node is browsable only while online
roots = ["/srv/data"]       # index only these folders instead of every local filesystem
max_watches = 65536         # Linux: most per-folder change watches; the rest are rescanned on a schedule
rescan_interval_mins = 60   # how often unwatched folders and opted-in network mounts are rescanned
full_scan_hours = 24        # full rescan interval, to catch anything the watcher missed
```

`max_watches`, `rescan_interval_mins` and `full_scan_hours` must each be at least
1, and every entry in `roots` must be an absolute path; the agent refuses to start
otherwise.

By default the agent indexes every local filesystem its user can read, minus
pseudo and temporary filesystems (proc, sysfs, tmpfs, cgroup, ...), container
overlay layers, network mounts that weren't opted in, and the ignore list. It
keeps a small `index-state.json` next to its config file, and `partials.journal`
(owner-only), its record of the hidden partial files it has made, so that ones no
job will resume can be cleaned up (see [protocol.md](protocol.md#stale-partials-partials-capability)).

On Linux, each watched folder uses one inotify watch. If the kernel limit
(`/proc/sys/fs/inotify/max_user_watches`) is reached, the admin page says so and
the remaining folders are rescanned on a schedule; raise the limit with
`sysctl fs.inotify.max_user_watches=524288` (and persist it in `/etc/sysctl.d/`)
for real-time updates everywhere. If the agent's own `max_watches` cap was what
ran out, raise that instead. `keepnet-agent doctor` shows the current limit, and
suggests a higher kernel limit only when the kernel's was the one hit, and a
higher `max_watches` when the agent's cap was.

### Trash

Trash stays on each node, on the same filesystem as the item, so trashing is a
rename and never copies data. For each item the agent uses the first of:

1. a `trash_roots` folder on the same filesystem,
2. `.keepnet-trash` at the root of the item's filesystem (volume), if the agent's
   user can create it there,
3. `.keepnet-trash` in the agent user's home folder, if that is on the same
   filesystem.

If none works (say, a USB drive the agent can't write the root of), the item can't
be trashed and the UI offers to delete it permanently instead. Trashed items are
deleted after the hub's `trash_days`. To give such a drive a trash, create a folder
on it that the agent's user owns and list it in `trash_roots`:

```toml
read_only_paths = ["/srv/data/archive"]
trash_roots = ["/srv/data"]
```

