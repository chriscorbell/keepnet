# Keepnet

Keepnet is one web interface for every file on every machine you own. You run a
small agent on each machine and one hub, then browse, preview and download files
across all of them from a browser, including a phone.

Keepnet doesn't store or sync your files. Each file stays on the machine that has
it, as an ordinary file in an ordinary folder.

```text
 Browser ── HTTPS ──▶ Hub ◀── WSS (agent dials out) ── Agent on node-a
 (React UI)           │ Rust: axum + tokio       ◀── Agent on node-b
                      │ SQLite: sessions, nodes, transfer
                      └ jobs, audit log, file index
```

- **Agents dial out** to the hub over one TLS WebSocket and listen on no ports, so
  they work behind NAT and host firewalls. File bytes travel in separate streaming
  HTTPS requests the agent opens when the hub asks.
- **Bytes go through the hub**, which is the one place for login, logging and flow
  control.
- **The hub's HTTP API is plain JSON**, independent of the UI.

Keepnet is built for a LAN or a private VPN. It is not meant to face the public
internet.

**To set it up, start with the [self-hosting guide](docs/self-hosting.md):** run the
hub, put HTTPS in front of it, enroll agents on Linux, macOS, Windows and storage
appliances, and keep your data safe.

## Status

Feature-complete for v1 (milestones M0 through M6), pending hands-on checks on real
phones, Macs and Windows machines. Working today:

- Agent enrollment with one-time join tokens, rename, revoke and re-enroll
- Owner login (Argon2id, 30-day sliding sessions, sign out everywhere, rate-limited
  logins, CSRF protection)
- Node list with online status, last-seen time and disk usage per volume
- Browsing any folder on an online node, with a virtualized list and grid that
  handle 100,000-entry folders. Clicks work like Google Drive: a click selects
  (Cmd/Ctrl-click and Shift-click add to it), a double-click or Enter opens a folder
  or shows a file in quick look, and Cmd/Ctrl+Enter, the toolbar's Download or the
  actions menu downloads. A right-click (or the menu key, or Shift+F10) opens the
  actions menu for the item or the whole selection, or on empty space the folder's
  menu (new folder, upload, paste); Shift+right-click keeps the browser's own menu
- Downloads relayed through the hub with full HTTP Range support (video seeking
  works), and folders or multi-selections as zips streamed on the fly
- Drag-out to the desktop in Chrome-family browsers (one file, or a selection as a
  zip), pending hands-on checks on macOS and Windows
- Indexing: agents walk their filesystems at low priority, watch for changes and
  send batched updates; reconnects reconcile from a change cursor or per-folder
  mtimes; an editable ignore list and per-mount opt-in for network filesystems
- Search across every node (Cmd/Ctrl+K), ranked by exact name, prefix, substring
  and path, with node, kind, size and date filters
- Browsing offline nodes from the index, clearly marked as cached
- Previews (double-click a file, or press Space): thumbnails in the grid (BMP
  included); images including HEIC, camera RAW, TIFF and PSD; video and audio,
  played directly when the browser can and otherwise transcoded on demand to HLS
  (with hardware encoding where available), which plays and seeks in Safari and
  on iPhone as well; PDF with find and zoom; Word, Excel, PowerPoint and
  OpenDocument files (through LibreOffice); and text, code and sanitized Markdown.
  See [docs/previews.md](docs/previews.md)
- File management: upload files or whole folders by dropping them anywhere on the
  window or with the Upload button (resumable, with a transfer panel showing
  progress, speed and time left); new folder, inline rename (F2), cut, copy and
  paste (Cmd/Ctrl+C/X/V) and drag to move within a node; drop files from the
  desktop onto a folder, or a machine or place in the sidebar, to upload them
  there; a conflict dialog
  (replace, keep both, skip) with apply-to-all; quick edits to text files with
  protection against overwriting a file that changed on disk
- Trash on each node, on the item's own filesystem, so it survives losing the hub:
  a Trash page for every node with restore, delete forever and empty trash, and
  automatic purging after `trash_days`
- Read-only paths enforced by the agent itself, an Activity page listing every
  file change, and starred folders and files and recent files in the sidebar
- Hub container images (`standard` and `full`) with the preview tools included, see
  [deploy/README.md](deploy/README.md)
- Packaging and self-hosting (M6a): `keepnet-agent install` and `uninstall` for
  systemd, launchd and Windows, `keepnet-agent doctor` to diagnose a setup, an agent
  container image for storage appliances that run apps as containers, the hub's own
  TLS with a certificate you supply, release builds for Linux, macOS and Windows, and
  a [self-hosting guide](docs/self-hosting.md)

- Copies and moves between nodes (M5): drag across nodes (a copy; hold ⌘ on
  macOS or Shift elsewhere to move) or cut, copy and paste. The bytes stream
  through the hub, every file is verified with BLAKE3 on both nodes, moves send
  the source to the trash only after the copy is verified, and jobs run on the hub:
  they survive closing the tab, wait for offline nodes and resume after an
  interruption, with progress, speed, pause and resume in the transfer panel

- Phones (M6): under 768 px wide the layout is one column with a sidebar drawer,
  full-screen search and quick look, bottom-sheet dialogs and transfer panel, 44 px
  touch targets and room for the notch and home indicator. Everything the desktop
  does with the keyboard, hover or drag has a touch path: a tap opens a folder or
  shows a file in quick look (on any touch screen, not only phones), an actions
  menu on every file and folder (open, quick look, download, rename, copy or move
  to any node, move to the trash), a select mode for several items, and Upload
  opens the phone's picker
- Robustness (M6): hidden partial files that no upload or copy will come back for
  are cleaned up safely (the agent only removes partials it journaled itself, after
  a grace period, and gives back an item a crash left parked mid-move); the hub
  finishes file changes already running before it shuts down; a move between nodes
  is audited exactly once even when replayed after a crash
- Performance (M6): every target in the spec is measured by a script, with the
  method and numbers in [docs/performance.md](docs/performance.md). A 10,000-entry
  folder lists in about 20 ms through the hub, the UI is ready in about 100 ms on a
  cold load with 128 KiB of gzipped JavaScript, and the agent idles at about 11 MB
- A Drive-like Home: recent files from every machine (a click selects, a
  double-click opens quick look, Show in folder jumps to it), starred items, and
  a card per machine with its status, last-seen time, disk use and a link to its
  start folder
- Start folders and places: each machine opens at the folder you set with **Set
  as start folder**, else the agent's `start_path`, else its user's home folder.
  In the sidebar a machine expands to its places: home, the standard user folders
  that exist, your `[[places]]`, and its volumes and network shares. See
  [docs/configuration.md](docs/configuration.md#start-folder-and-places)
- Preferences kept on the hub, so they follow you between browsers and survive
  signing out: show hidden files, theme, sort, default view and the view chosen
  for each folder. Hidden files (dotfiles and system-hidden ones) stay out of
  listings and search until you show them (Cmd/Ctrl+Shift+.), and a folder that
  is mostly pictures and videos opens as a grid unless you chose a view for it
- Undo for about 8 seconds after moving to the trash, moving within a machine or
  renaming; undo never overwrites anything
- A search field in the desktop header with live results as you type (Cmd/Ctrl+K
  focuses it; Enter shows the full results with filters)
- **+ New**: new folder, new file (opened in the editor, Cmd/Ctrl+S saves),
  upload files and upload a folder; type-to-select in the file list; and **Go to
  folder…** (Cmd/Ctrl+Shift+G) with completion
- Quick look is a large viewer over the window, like Drive's: the file's name,
  machine and folder on top with Download, Details and the actions menu; Left and
  Right (or the side arrows) step through the folder's files; Space or Escape
  closes it. Files opened from Home, Recent, search or **New file** open in it
- A Details pane beside the list (the toolbar's (i) button, remembered on the
  hub): a thumbnail, type, size, duration and codec, location, modified and
  created times, owner and permissions, a folder's item count, and an Activity tab
  with the audit log for that item. Several selected items show their count and
  total size; with nothing selected it describes the folder. On a phone, Details
  is in the actions menu. Images show their width and height, read by the agent
  from the file's header
- Starred, as in Drive: star folders and files from the actions menu, the Details
  pane, the folder toolbar or with S; starred items have a small star in the list
  and are on Home, in the sidebar and on the Starred page, where files open in the
  viewer and folders open
- A Storage page: every machine's disks with used and free space (last known for
  offline machines), and the largest files across all machines from the index,
  filterable by machine, with the same row actions as anywhere else
- A keyboard shortcuts help (? or Cmd/Ctrl+/, or the account menu), and on phones
  swipe left and right in the viewer to step through files and down to close it
- Agents cap the work each mount may hold at once, so a network share that stops
  answering fails fast instead of piling up threads and slowing other folders

## Known limits

- One owner account, and every byte goes through the hub, so a transfer runs at
  most at the hub's link speed.
- A folder listing is capped at 2,000,000 entries, and one zip download takes at
  most 10,000 paths.
- Copies between nodes skip symlinks and special files (sockets, pipes, devices)
  and count them in the job.
- Drag-out to the desktop works only in Chrome-family browsers.
- The phone layout has been tested in emulation only, not on real phones yet.

[docs/previews.md](docs/previews.md#known-limits) lists the limits of the
previews.

## Repository layout

```text
Cargo.toml              Rust workspace
crates/keepnet-proto    shared types and the versioned wire protocol; generates the UI's TypeScript types
crates/keepnet-agent    agent binary
crates/keepnet-hub      hub binary (HTTP API, agent connections, file relay)
web/                    React + TypeScript UI (pnpm, Vite), built to static files the hub serves
deploy/                 hub and agent container images, Compose examples, service templates
docs/                   self-hosting guide, configuration reference, previews, protocol notes, security model
scripts/                dev.sh (local hub + two agents), check.sh (every check), check-previews.sh (tool tests in a container),
                        check-containers.sh (container smoke test), release.sh (release builds), bench-*.sh and
                        measure-agent-walk.sh (performance), fetch-pdfium.sh (pdfium for PDF thumbnails),
                        fixtures.sh (sample files), lib/ (shared shell helpers)
```

## Development

Requirements: Rust (stable), Node.js 22+ and pnpm, plus `ffmpeg` for the sample
videos. Optional: `zig` and `cargo-zigbuild` to cross-build the agent for Windows
and macOS; Docker for the preview tool tests and the hub images.

The hub finds the preview tools on `PATH`; a tool you don't have just turns off the
previews that need it, and `scripts/dev.sh` prints which ones it found. The tools
are `ffmpeg`/`ffprobe`, `vips` (libvips, with libheif for HEIC), `magick`
(ImageMagick 7 with libraw) and `soffice` (LibreOffice). For PDF thumbnails run
`scripts/fetch-pdfium.sh` once; it downloads pdfium to `.dev/tools/pdfium`, which
`scripts/dev.sh` picks up. The tests that need real tools run in a container that has
all of them, so you don't need to install anything:

```sh
scripts/check-previews.sh                                  # builds the tool image, runs the tool-dependent tests
scripts/check-previews.sh -- thumbnails_                   # only tests with "thumbnails_" in their name
scripts/check-previews.sh -- --test previews thumbnails_   # one test file, filtered
scripts/check-previews.sh -- -- --nocapture                # options for the test harness
```

Anything the script doesn't recognize before the first `--` is an error; what comes
after it goes to `cargo test`.

Without Docker the script says so and exits cleanly, and the tool-dependent tests
skip themselves in a plain `cargo test`.

```sh
pnpm -C web install
scripts/dev.sh
```

`scripts/dev.sh` builds the hub and agent, generates sample files in `.dev/files`,
starts a hub on `127.0.0.1:47340` in dev mode, enrolls and starts two agents named
`node-a` and `node-b`, and runs the Vite dev server with hot reload. Open
<http://127.0.0.1:47173> and sign in as `dev` / `keepnet-dev-password`. Both agents
run as your user and can see what you can see; the sample files give you known
places to look, including a 100,000-file folder at `.dev/files/node-b/big-folder`.
Use `--no-vite` to have the hub serve the built UI instead, and `--reset` to start
from an empty database. Ctrl+C stops everything.

The dev agents index only their own sample folders (`[index] roots` in their
generated configs), so the search palette (Cmd/Ctrl+K) finds the fixtures rather
than your home folder.

Run every check (format, lints, Rust and web tests, the preview tool tests in a
container, the container smoke test, agent cross builds, the TypeScript type
freshness check, the 300 KiB initial-JS budget, and the Playwright end-to-end
proofs):

```sh
scripts/check.sh          # everything
scripts/check.sh --fast   # skip the container tests, cross builds and Playwright
```

The Playwright run starts its own hub on port 47440; set `KEEPNET_E2E_PORT` to use
another one, for example when two checkouts run their checks at the same time.
Every step has a time limit, and a step that hangs is stopped and reported as
failed (`KEEPNET_CHECK_STEP_TIMEOUT=<seconds>` overrides the limits).

`scripts/check-containers.sh` is the container smoke test that `check.sh` runs when
Docker is available (without Docker it skips cleanly). It builds the hub and agent
images, runs them against each other on a private network with the hub serving its
own TLS from a throwaway certificate, enrolls the agent from environment variables,
checks that the node comes online and a mounted folder lists, and removes everything
it created. Run it on its own when you change anything under `deploy/`.

`scripts/release.sh` builds the release binaries into `dist/` with a `SHA256SUMS`
file: the agent for Linux (x86_64 and aarch64) and Windows, the hub for Linux, the
built web UI and the `deploy/` folder as a tarball. It needs `zig`,
`cargo-zigbuild` and pnpm, and leaves the macOS binaries and the container images to
CI. `scripts/release.sh --version 0.2.0` names the files for another version.

The performance measurements are kept out of the checks because they take minutes,
gigabytes and a quiet machine; [docs/performance.md](docs/performance.md) has the
method and the latest numbers for each:

```sh
scripts/bench-list.sh              # 10,000-entry listing through the hub with a real agent
scripts/bench-web.sh               # cold load and first rows of big folders (Playwright)
scripts/bench-search.sh 5000000    # search timings on a synthetic 5M-entry index
scripts/bench-agent.sh             # agent idle memory and CPU, walk rate, indexing throttle
scripts/measure-agent-walk.sh      # agent walk throughput and memory on 100k files
```

The search benchmark databases go to `target/bench/` (about 0.85 GB per million
entries); delete them when you're done.

The UI's API types are generated from `crates/keepnet-proto`. After changing a type
there, regenerate them:

```sh
KEEPNET_UPDATE_TS=1 cargo test -p keepnet-proto --test ts_bindings
```

## Running it by hand

```sh
cargo build --release
./target/release/keepnet-hub user set-password --username owner
./target/release/keepnet-hub serve --config hub.toml
```

Open the hub, go to **Admin**, add a node, and run the join command it shows on that
machine. Then start the agent, or install it as a service that starts at login or
boot, and check the setup:

```sh
keepnet-agent join https://hub.example.lan --token kjt_...
keepnet-agent run                  # or: keepnet-agent install
keepnet-agent doctor
```

The [self-hosting guide](docs/self-hosting.md) covers each OS in detail.

## Running it in a container

```sh
docker build -f deploy/hub/Dockerfile --target standard -t keepnet-hub .
docker volume create keepnet-data
docker run --rm -it -v keepnet-data:/data keepnet-hub user set-password --username owner
docker run -d -p 127.0.0.1:7340:7340 -e KEEPNET_PUBLIC_URL=https://hub.example.lan \
  -v keepnet-data:/data keepnet-hub
```

Use `--target full` for an image that adds LibreOffice for Office previews.
[deploy/README.md](deploy/README.md) has the details and a Compose example, and
[docs/previews.md](docs/previews.md) covers hardware video encoding (it needs
`--device /dev/dri` plus the host's render group ID).

For a complete walkthrough (hub, HTTPS, agents on every OS, backups and
troubleshooting) see [docs/self-hosting.md](docs/self-hosting.md). The agent also
ships as a container image for storage appliances; see the guide and
[deploy/README.md](deploy/README.md).

See [docs/configuration.md](docs/configuration.md) for every setting,
[docs/previews.md](docs/previews.md) for how previews work and what they need,
[docs/security.md](docs/security.md) for the security model,
[docs/protocol.md](docs/protocol.md) for the agent protocol and the HTTP API, and
[docs/performance.md](docs/performance.md) for the performance targets and how they're
measured.

## License

Keepnet is licensed under the [GNU Affero General Public License, version 3 only](LICENSE)
(`AGPL-3.0-only`). If you run a modified hub for other people, you must offer those
users the source of your version. The hub's web UI shows a source link for this,
set by `source_url` (see [docs/configuration.md](docs/configuration.md)).
