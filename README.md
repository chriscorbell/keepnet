# Keepnet

Keepnet is one web interface for every file on every machine you own. You run a
small agent on each machine and one hub, then browse, preview and download files
across all of them from a browser, including a phone.

Keepnet doesn't store or sync your files. Each file stays on the machine that has
it, as an ordinary file in an ordinary folder.

```text
 Browser ── HTTPS ──▶ Hub ◀── WSS (agent dials out) ── Agent on node-a
 (React UI)           │ Rust: axum + tokio       ◀── Agent on node-b
                      │ SQLite: sessions, nodes,
                      └ audit log
```

- **Agents dial out** to the hub over one TLS WebSocket and listen on no ports, so
  they work behind NAT and host firewalls. File bytes travel in separate streaming
  HTTPS requests the agent opens when the hub asks.
- **Bytes go through the hub**, which is the one place for login, logging and flow
  control.
- **The hub's HTTP API is plain JSON**, independent of the UI.

Keepnet is built for a LAN or a private VPN. It is not meant to face the public
internet.

## Status

Early development. Working today (milestones M0 and M1):

- Agent enrollment with one-time join tokens, rename, revoke and re-enroll
- Owner login (Argon2id, 30-day sliding sessions, sign out everywhere, rate-limited
  logins, CSRF protection)
- Node list with online status, last-seen time and disk usage per volume
- Browsing any folder on an online node, with a virtualized list and grid that
  handle 100,000-entry folders
- Downloads relayed through the hub with full HTTP Range support (video seeking
  works), and folders or multi-selections as zips streamed on the fly
- Drag-out to the desktop in Chrome-family browsers (one file, or a selection as a
  zip), pending hands-on checks on macOS and Windows

Planned: index and search, previews (images incl. HEIC/RAW, video, PDF, Office,
code), file management with trash, verified transfers between nodes, packaging
(service install, container images) and a self-hosting guide.

## Repository layout

```text
Cargo.toml              Rust workspace
crates/keepnet-proto    shared types and the versioned wire protocol; generates the UI's TypeScript types
crates/keepnet-agent    agent binary
crates/keepnet-hub      hub binary (HTTP API, agent connections, file relay)
web/                    React + TypeScript UI (pnpm, Vite), built to static files the hub serves
deploy/                 service templates (container images come later)
docs/                   configuration reference, protocol notes, security model
scripts/                dev.sh (local hub + two agents) and check.sh (every check)
```

## Development

Requirements: Rust (stable), Node.js 22+ and pnpm, plus `ffmpeg` for the sample
videos. Optional: `zig` and `cargo-zigbuild` to cross-build the agent for Windows
and macOS.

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

Run every check (format, lints, Rust and web tests, agent cross builds, the
TypeScript type freshness check, the 300 KB initial-JS budget, and the Playwright
end-to-end proofs):

```sh
scripts/check.sh          # everything
scripts/check.sh --fast   # skip cross builds and Playwright
```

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
machine, then start the agent:

```sh
keepnet-agent join https://hub.example.lan --token kjt_...
keepnet-agent run
```

See [docs/configuration.md](docs/configuration.md) for every setting and
[docs/security.md](docs/security.md) for the security model.
