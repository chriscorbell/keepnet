# Protocol notes

All types are defined in `crates/keepnet-proto`; this is an overview.

## Paths and locations

Every path on the wire is an absolute, `/`-separated *wire path*. Unix paths are
used as-is. Windows paths put the drive first, upper-cased: `C:\Users\me` is
`/C:/Users/me`, the drive root is `/C:`, and UNC paths `\\server\share\x` are
`/UNC/server/share/x`. On a Windows node, `/` is a virtual folder listing the
drives. A *location* is `node:/path`, for example `node-a:/srv/data/a.txt`.

## Enrollment

1. The owner creates a one-time join token in the hub UI (valid for an hour).
2. `keepnet-agent join <hub-url> --token <token>` posts it to
   `POST /api/agent/v1/join` with the machine's hostname, OS and architecture.
3. The hub answers with the node's id, name and a long-lived credential
   (`kac_<node id>.<secret>`). The hub stores only a hash of it. The agent writes
   it to its config file with owner-only permissions.

Re-enrolling (a join token created for an existing node) replaces the credential.
Revoking it disconnects the agent and refuses it until it re-enrolls.

## Control channel

The agent dials `GET /api/agent/v1/connect` (a WebSocket, TLS outside development)
with `Authorization: Bearer <credential>` and keeps it open, reconnecting with
exponential backoff (1 s to 60 s, with jitter). Each text frame is one JSON
message.

1. Agent: `{"type":"hello", "protocol_version":1, "capabilities":["fs.read"], ...}`
2. Hub: `{"type":"welcome", "protocol_version":1, "node_id":..., "node_name":...}`
3. Hub requests: `{"type":"request","id":1,"request":{"op":"list_dir","path":"/srv/data"}}`
4. Agent responses: `{"type":"response","id":1,"more":true,"result":{"ok":{"kind":"dir_chunk","entries":[...]}}}`.
   `more: true` marks a partial chunk; the last frame has `more: false`. Errors are
   `{"err":{"code":"not_found","message":"..."}}`.
5. Hub may cancel: `{"type":"cancel","id":1}`. Before closing deliberately it sends
   `{"type":"goodbye", ...}` (close codes: 4001 revoked, 4002 incompatible
   version, 4003 replaced by a newer connection).
6. Agent events: `{"type":"event","event":"volumes","volumes":[...]}`.

The hub pings every 20 s; 60 s of silence means the connection is dead.

Operations in protocol version 1 (`fs.read` capability): `list_dir`, `stat`,
`volumes`, `read_range`. Agents with the `index` capability also take `index`
requests and send index events (next section).

## File bytes

File bytes never travel over the WebSocket. For `read_range` the agent opens the
file, answers `read_started` with the size, then POSTs exactly the requested bytes
to `/api/agent/v1/transfers/<transfer id>` with its credential. The hub streams
that body straight into the browser's response, so a download is never buffered
in full. Browser Range requests map to `read_range` offsets, which is how video
seeking works through the relay.

## Index (`index` capability)

The agent walks its filesystem, watches it for changes, and sends the results to
the hub, which keeps every node's entries in its own SQLite database
(`index.db`) for search and for browsing nodes that are offline. Types are in
`crates/keepnet-proto/src/agent/index.rs`.

### Change stream

Everything that changes the hub's index arrives as one ordered stream of
`index_batch` events:

```json
{"type":"event","event":"index_batch","epoch":"9f2c...","seq":42,"changes":[
  {"change":"listing","dir":"/srv/data","dir_mtime_ms":1733400000000,"part":0,"last":true,
   "entries":[{"name":"a.txt","kind":"file","size":3,"mtime_ms":1733300000000}]},
  {"change":"upsert","parent":"/srv/data","entry":{"name":"b.txt","kind":"file","size":9}},
  {"change":"remove","path":"/srv/data/old"},
  {"change":"clear","dir":"/mnt/share"}
]}
```

- A **listing** is the complete set of a folder's children (after ignore rules),
  sent in parts of at most 2,000 entries. When the last part is applied, children
  the hub has that the listing didn't name are removed with everything below them,
  and the hub records the folder's mtime as read just before it was listed.
- **upsert** adds or updates one entry, **remove** deletes a path and its subtree,
  **clear** empties a folder the index no longer descends into (an excluded mount
  point) but keeps the folder itself.
- `epoch` is random and new for every agent process; `seq` counts batches within
  it. The hub applies each batch in one transaction, stores `(epoch, seq)` as the
  node's **change cursor** in the same transaction, and answers
  `{"type":"index_ack","seq":42}`. The agent keeps at most 8 batches unacknowledged,
  so a walk runs at the pace the hub can absorb and memory stays bounded on both
  sides. Duplicates (same epoch, `seq` at or below the cursor) are acknowledged and
  skipped.

The agent also pushes `index_status` events (phase, roots, excluded mounts,
network mounts, watched and unwatched folder counts, walk progress, last full scan,
errors such as an exhausted inotify watch limit). The hub keeps the last one per
node and shows it in the admin page.

### Start and reconciliation

Where the state lives: the **hub** owns the change cursor (in `index.db`, updated
atomically with the data), each folder's last-listed mtime, and whether a
reconcile it started is still owed (a flag in `index.db`, set before it asks for
folder stamps and cleared once the agent accepted its last rescan request). The **agent** owns
its epoch, the batches it hasn't seen acknowledged, and a small state file
(`index-state.json` next to its config) with the settings its index was built with,
the roots it last indexed (so a root dropped from the config is removed on the next
full walk) and the time of its last full scan. Neither side keeps a second copy of the tree.

After the welcome, the hub sends
`{"op":"index","index_op":"start","settings":{...},"cursor":{"epoch":"...","seq":42}}`
(`cursor` is omitted when the hub has nothing for the node). The agent answers
`{"kind":"index","index_kind":"started","epoch":"...","mode":"..."}`:

| Mode | When | What happens |
| --- | --- | --- |
| `journal` | Same epoch, and the agent still holds every batch after the cursor (a reconnect without an agent restart, including one in the middle of a full walk); or a full walk is running in a new epoch the hub hasn't applied a batch of yet | The agent resends those batches (from `seq` 1 of its epoch in the second case), then continues where it was. If the hub still owes a reconcile, it runs it now. |
| `full` | The hub has no index for the node, the ignore list or network-mount choices changed, or the daily full scan is due | The agent walks everything; listings replace what the hub has. |
| `reconcile` | The cursor is from another epoch (the agent restarted) or older than what the agent kept (its buffer overflowed while disconnected) | Per-folder mtime comparison, below. |
| `disabled` | Indexing is turned off in the agent config | Nothing; the node is browsable only while online. |

Reconciliation is driven by the hub. It asks for `dir_stamps`: the agent walks the
folders in scope (reading folders only, not stat-ing files) and streams every
folder's current mtime. The hub compares each with the mtime it recorded when it
last applied that folder's listing; folders that differ, or that it has never
listed, are requested with `rescan` (up to 500 per request), and their fresh
listings arrive through the change stream like everything else. A deleted folder
disappears when its parent (whose mtime changed) is listed again. The same walk
re-establishes the agent's change watches. If the connection drops before the hub
has received every stamp, the next start asks for reconciliation again; if it
drops after that but before the agent accepted the last `rescan`, the hub still
has its flag set and reconciles again after a `journal` start (a `full` start
clears it). Changes to file contents don't change a
folder's mtime, so reconciliation can miss them; the daily full rescan catches
those.

### Walking and watching

- The walk runs on one background thread at low priority (nice 19 and the idle I/O
  class on Linux, background QoS on macOS, background mode on Windows), streams
  each folder in chunks, and never follows symlinks (only a configured root may be
  one). While a walk or rescan is running, watcher changes don't go straight into
  the stream, where they could race the walk's listings; the affected folders are
  queued for a rescan behind it.
- Scope: every local filesystem the agent's user can read, minus pseudo and
  temporary filesystems, container overlay layers and network mounts (unless the
  owner opts a mount in), minus the ignore list. `[index] roots` in the agent config
  overrides the starting points. The mount table is re-read before every walk and
  scheduled rescan, at every `start` and settings change, and every five minutes:
  a filesystem mounted inside an indexed folder is cleared from it, and one
  unmounted from it is listed again.
- Changes are watched with the `notify` crate. On Linux each folder gets its own
  inotify watch up to a cap (`max_watches`, and below the kernel's
  `max_user_watches`); folders past it, and opted-in network mounts, are rescanned
  on a schedule instead. When the kernel drops events, the agent rescans the
  closest common folder of what it lost (or every root, if it can't tell), one
  overflow rescan at a time. A full rescan runs daily.

### Settings

Settings live on the hub and are pushed to agents: the ignore list (hub-wide) and
the network mounts each node may index. They travel in `start` and, when changed
while the agent is connected, in `{"op":"index","index_op":"settings",...}`. The
agent caches the last settings it received, so a restarted agent can work before
the hub is reachable. Machine-level knobs (turning indexing off, roots, watch cap,
rescan intervals) are in the agent's config file instead.

## Compatibility

- New fields are optional, and unknown fields are ignored.
- New operations are new `op` values, sent only to agents that advertise the
  matching capability (`index` since M2; `fs.write` and `hash` are reserved for
  later).
- A request an agent can't decode is answered with `unsupported`.
- Breaking changes bump the protocol version; the hub accepts a range of versions.

## Browser API

The hub's JSON API lives under `/api/v1`; route constants are in
`crates/keepnet-proto/src/routes.rs` and request/response types in
`crates/keepnet-proto/src/api`. Every request that changes something must send the
header `x-keepnet-csrf: 1`.

Search: `GET /api/v1/search?q=<terms>&node=<name>&kind=image&min_size=...&max_size=...&modified_after=<ms>&modified_before=<ms>&limit=50`
(`node` and `kind` repeat). Every whitespace-separated term must occur in the
entry's path. Results are ranked exact name, name prefix, substring, then path
match, newest first within each, and include offline nodes marked `online: false`.
Terms shorter than three characters only match at the start of a name.
Index status and settings are under `/api/v1/index/...` (see `routes.rs`).
