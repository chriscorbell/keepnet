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
6. Agent events: `{"type":"event","event":"volumes","volumes":[...]}`, and
   `{"type":"event","event":"places", ...}` ([below](#places-event)).

The hub pings every 20 s; 60 s of silence means the connection is dead.

Operations in protocol version 1 (`fs.read` capability): `list_dir`, `stat`,
`volumes`, `read_range`. Agents with the `index` capability also take `index`
requests and send index events, agents with `fs.write` take `write` requests
(sections below), and agents with `fs.details` take `details` requests
([Details](#details-fsdetails-capability)). The hello also lists the agent's `read_only_paths`, so the UI can
disable writes there up front; the agent enforces them either way.

The hello may also carry where the UI should send people on that machine, all
optional (an agent that predates them sends none):

- `home_path`: wire path of the agent user's home folder.
- `start_path`: wire path of the folder the machine opens at (the agent config's
  `start_path`).
- `places`: shortcuts for the sidebar, `[{"name":"Documents","path":"/home/alice/Documents","kind":"documents"}]`.
  `kind` is `home`, `desktop`, `documents`, `downloads`, `pictures`, `music`,
  `videos` or `custom` (it picks the icon).

The hub normalizes every path (as for any wire path) and drops what is invalid: a
bad `home_path` or `start_path` is forgotten, a place with a bad path or a blank
name is left out. Names are trimmed and cut to 100 characters, and only the first 64
places are kept. Each hello replaces what the node had stored, so an agent that
sends none clears the old values. They are kept while the node is offline.

### Places event

The hello is built once, so the agent sends the same three fields again in a
`places` event when they change while it is connected:

```json
{"type":"event","event":"places","home_path":"/home/alice","places":[{"name":"Home","path":"/home/alice","kind":"home"}]}
```

`home_path`, `start_path` and `places` mean what they do in the hello, and each
is optional (left out means none). The event carries the complete set: it
replaces what the hello, or an earlier `places` event, said, so a field it
leaves out clears the stored value. The hub checks and cuts it exactly like a
hello's places and stores it for `GET /api/v1/nodes`; no other field of the node
changes.

The agent sends one when a fresh look at its places differs from the last it
sent on this connection (the hello counts as the first), and never otherwise.
It looks again when macOS Full Disk Access is granted or taken away (the agent
leaves Desktop, Documents, Downloads and other protected folders out until
then) and when the set of mounted volumes changes; both are noticed within a
minute or two. A look that takes longer than 2 s is skipped and tried again at
the next check.

There is no protocol version bump. A hub from before this event ignores it as
an event it doesn't understand (the node keeps the places from its hello until
the agent reconnects), and an agent from before it never sends one.

## File bytes

File bytes never travel over the WebSocket. For `read_range` the agent opens the
file, answers `read_started` with the size, then POSTs exactly the requested bytes
to `/api/agent/v1/transfers/<transfer id>` with its credential. The hub streams
that body straight into the browser's response, so a download is never buffered
in full. Browser Range requests map to `read_range` offsets, which is how video
seeking works through the relay.

Bytes going the other way (uploads and quick edits) are pulled by the agent. The
hub registers a request body under a transfer id and sends a `write` request naming
it; the agent fetches exactly `length` bytes with
`GET /api/agent/v1/pull/<transfer id>` and its credential, streaming them to disk.
A transfer id can be claimed once, only by the node it was offered to, and expires
if nobody claims it.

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

When the owner asks for a full rescan of a node (`POST /api/v1/index/nodes/{id}/rescan`),
the hub sends `{"op":"index","index_op":"full_rescan"}`; the agent acknowledges
at once and starts a full walk.

## File management (`fs.write` capability)

Requests are `{"op":"write","write_op":...}`, answered with
`{"kind":"write","write_kind":...}`. Types are in
`crates/keepnet-proto/src/agent/write.rs`.

| `write_op` | What it does | Answer |
| --- | --- | --- |
| `upload_open` | Creates missing parent folders and the partial file `.keepnet-partial-<upload id>` next to the target (or reopens it to resume). | `upload_state` (bytes so far), or `conflict` / `skipped` |
| `upload_chunk` | Pulls `length` bytes and appends them at `offset`, which must equal the partial's length (`range_not_satisfiable` otherwise), then fsyncs. Bytes that arrived before a failure stay. | `upload_state` |
| `upload_status` | The partial's length. | `upload_state` or `not_found` |
| `upload_finish` | Checks the size, applies the conflict mode, sets the mtime, fsyncs and renames the partial into place without overwriting anything. | `done`, `conflict` or `skipped` |
| `upload_abort` | Removes the partial. | `ack` |
| `write_file` | Replaces a whole file (quick text edits) through a partial file and an atomic rename, keeping its permissions. With `expect` (size and mtime the edit started from), a file that changed meanwhile is refused with `stale`, checked again just before the rename. A file with other hard links is refused, since the swap would separate them. | `done` |
| `mkdir`, `rename` | One folder; rename in place (a case-only rename is fine). A taken name is a `conflict` error. | `done` |
| `transfer` | Copy or move within the node (`transfer_op`). Copies clone (reflink, `clonefile`, block cloning) when the filesystem can and copy plainly otherwise, through a partial name, keeping modification times and permission bits. A move is a rename on the same filesystem. Across filesystems it is a copy, fsynced, then the source is deleted; a folder holding special files (sockets, pipes, devices) or Keepnet's own folders is refused rather than moved in part. Extended attributes, ACLs and ownership aren't carried across filesystems. | `done`, `conflict` or `skipped` |
| `trash`, `delete` | Move to the trash on the item's own filesystem (`cannot_trash` if there's none), or delete permanently. | `trashed`, `ack` |
| `trash_list`, `restore`, `purge`, `purge_expired`, `empty_trash` | Manage trashed items. Restoring onto a taken name picks `name (1).ext`. `purge_expired` takes an age (`max_age_ms`) that the agent compares with its own clock, the one that stamped the items. | `trash_items`, `done`, `ack`, `purged` |

**Conflicts.** Nothing is overwritten implicitly. Operations that create a name take
a `conflict` mode: `ask` answers `conflict` with the existing entry and changes
nothing, `skip` answers `skipped`, `keep_both` uses the first free numbered name
(`report (1).pdf`, `photos (2)`, `backup (1).tar.gz`), and `replace` moves the
existing item to the trash just before the new one takes its place, once the new
one is complete (and fails with `cannot_trash`, changing nothing, if it can't).

**Long requests.** While a request runs the agent sends
`{"write_kind":"progress","bytes_done":...}` frames with `more: true` at least every
5 seconds, so the hub's 30-second per-frame timeout only fires for an agent that
stopped answering. A `cancel` from the hub stops the work and removes partial
results.

**Safety.** The hub isn't trusted. For every path the agent creates, changes or
removes (including the source of a move, rename or trash) it checks
`read_only_paths` against both the path as given and the path with symlinks in its
parent folders resolved, using the OS's case rules, and on Linux and macOS also by
file identity (device and inode), so another spelling, a bind mount or a hard link
of a read-only item is refused too. It refuses with `read_only_path`, also for a
folder that contains a read-only path (deleting, moving or trashing it). `..` segments, the root, drive roots, and Keepnet's own names
(`.keepnet-trash`, `.keepnet-partial*`) are refused too. Those internal names never
appear in listings or the index.

**Trash.** Each filesystem keeps its own `.keepnet-trash` folder (owner-only): at
the volume root if the agent can write there, otherwise in the agent user's home
folder when that is on the same filesystem, otherwise the item can't be trashed and
the UI offers a permanent delete instead. An agent can also be given explicit
`trash_roots`. Each trashed item is a folder `<deleted ms>-<random>/` holding
`keepnet-trash.json` (original path, name, time, kind, size) and the item under its
original name, so the trash survives losing the hub's database. The hub asks every
agent to purge items older than `trash_days` once an hour.

**Index.** After a successful write the agent refreshes the affected folders in its
index right away instead of waiting for the file watcher, so search reflects the
change within about a second.

## Copies between nodes (`hash` capability)

An agent with `hash` computes BLAKE3 digests (lowercase hex) and serves the source
side of copies between nodes; with `fs.write` as well it can receive them. Types
are in `crates/keepnet-proto/src/agent/hash.rs` and `write.rs`.

| Request | What it does | Answer |
| --- | --- | --- |
| `{"op":"hash","hash_op":"file",...}` | BLAKE3 of a file or its first `length` bytes, streamed from disk and cancelable. With `expect` (size and mtime), a file that differs before or after is refused with `stale`. | `digest` |
| `{"op":"hash","hash_op":"read",...}` | The source side of a copy: hashes the first `offset` bytes from disk, answers `started` (size, length, mtime, Unix permission bits), POSTs bytes `offset..size` to `/api/agent/v1/transfers/<id>` while hashing them, and once the hub took them all answers `digest` over the whole file. A file that changed meanwhile (`expect`) fails with `stale`. | `started`, then `digest` |
| `{"op":"tree","path":...}` | Everything below a folder, pre-order, with sizes, mtimes and permission bits, in chunks of up to 2,000 entries. Symlinks are reported, never followed (links aren't copied between nodes). Keepnet's own names (`.keepnet-trash`, `.keepnet-partial*`) are reported as `other`, so that they count as left out and a move keeps its source. | `tree` chunks |

The destination builds each copied item in a hidden *stage*,
`.keepnet-partial-<receive id>` next to the target (a file, or a folder for a folder
item), with `write` requests:

| `write_op` | What it does | Answer |
| --- | --- | --- |
| `receive_open` | Checks the target name for `ask`/`skip`, creates missing parents and the stage (or reuses it, to resume). | `receive_state` (bytes the file stage holds), `conflict` or `skipped` |
| `receive_mkdir` | A folder inside a folder stage (`rel` is the path below the item). | `ack` |
| `receive_chunk` | Hashes the first `offset` bytes of a file in the stage from disk, then pulls `length` bytes from `/api/agent/v1/pull/<id>`, appending and hashing them, and fsyncs. `offset` must be the file's current length. Bytes that arrived before a failure stay. A file that was given a read-only mode by `receive_meta` can still be hashed and resumed. | `receive_hashed` (new length and the digest of the whole file) |
| `receive_status` | A stage file's length. | `receive_state` or `not_found` |
| `receive_meta` | Sets the mtime and (Unix) permission bits of an entry in the stage. | `ack` |
| `receive_discard` | Removes a stage file that failed verification. | `ack` |
| `receive_finish` | Like `upload_finish`: applies the conflict mode, sets the item's mtime and permissions, and renames the stage into place without overwriting. Repeating it is safe while the agent keeps running: when it renames a stage into place the agent remembers a receipt for the `receive_id` (the final path and the identity of the file or folder: device and inode on Unix), and if the stage is gone a repeated finish is answered `done` with that copy, but only if the receipt is for the same target and the entry at its path is still that very file or folder (not replaced, not a link). The agent never guesses from names, sizes or times, so an unrelated item with the same name is never claimed, in any conflict mode. Receipts are kept in memory for a day (at most a few thousand, oldest dropped) and dropped by `receive_abort` and by a new `receive_open` under the same id; an agent restart forgets them. Without a matching receipt the answer is `not_found`, naming the stage. | `done`, `conflict` or `skipped` |
| `receive_abort` | Removes the stage. | `ack` |

How the hub copies one file: it asks the source for a hashed `read` from the
destination's current length and, at the same time, the destination for a
`receive_chunk` from that offset whose pull body is fed straight from the source's
POST through a small bounded buffer. A slow destination therefore slows the source,
and the hub never holds a file. The file is accepted only if the two digests are
equal; otherwise the destination discards it and the item fails with
`hash_mismatch`. Because both sides rehash what they already have whenever a copy
resumes, the digests always cover the whole file, however often it was
interrupted; nothing needs to remember hash state across restarts. The cost of a
resume is one local read of the part already copied, on each side. Both sides
rehash at the same time, and the destination's pull only gets its first byte once
the source is done and has started sending, so on a very large file the first byte
may take a long time. The destination therefore waits for it for up to six hours
(the hub ends the pull at once if the source fails, and a lost hub connection
cancels the request), while the usual 60 seconds apply between pieces of the body.
The hub allows the destination a claim deadline of ten minutes plus the time to read
the part it already has at 20 MiB/s.

Folders are walked with `tree` first and copied file by file into the stage; the
folder appears under its real name only when every file in it is verified.
Modification times are kept for files and folders, and Unix permission bits when
both nodes are Unix-like (Linux, macOS). Symlinks and special files inside a folder
are left out and counted. A move trashes the source item on its node after the copy
is in place, and only if the source is unchanged since it was copied and nothing
in it was left out; otherwise the source stays and the job says why.

The hub saves a job's progress as it goes, and one fact before it matters: before
sending `receive_finish` it records that the item is *finishing*, and it records the
answer (the final `dest`, the stage gone) in a single write right after. After a
crash, a lost reply, a pause or a restart, an item that is finishing asks again (the
agent answers a repeated finish from the receipt it kept, as above), and an item with a recorded
`dest` is never reopened: it goes straight to its last step (a move trashing its
source). A stage the hub finds missing or empty where files were already verified
is copied again from the start. So is an item whose finish the agent no
longer remembers (it answers `not_found`, for instance after an agent restart): the
hub never assumes a copy it cannot confirm, and the item fails with a retry hint
rather than trashing a move's source.

An item's audit row is written in the same database write that saves the item as
ended, so a finish replayed after a crash never logs it twice. If the hub went
down while a move was trashing its source and finds the source gone when it comes
back, it looks in the source node's trash (`trash_list`) for an entry from that path
deleted since the job began: found, the move counts as done ("source moved to the
trash"); not found, the source is reported as kept with `not_found` ("no longer on
node-a, nothing to move to the trash"), never as changed. When the hub shuts down it
starts no new item or file, lets an item that is finishing (the destination's
finish, trashing the source, the audit row) complete within `shutdown_grace_secs`,
and resumes the rest when it starts again.

## Stale partials (`partials` capability)

Uploads and incoming copies stage into `.keepnet-partial-<id>` next to their
target and survive an agent restart so they can resume. To find the ones no job
will ever come back for, the agent journals every partial it creates in
`partials.journal` (JSON lines, owner-only, beside its config file): the path, who
owns it (an upload id, a receive id, `local` for its own scratch work such as quick
edits and copies within the node, or `held` for a user's item parked during a
replacing move), its shape and the time it was last touched. The entry is written
and fsynced before the partial exists, and removed once the partial is renamed
into place or deleted.

- At startup the agent first gives back `held` items (to where they came from,
  else to the move's destination, else as `name (recovered)` next to the
  original; never overwriting, never under a read-only path), then removes the
  `local` partials of the process before it: nobody can resume those.
- On connect, and hourly while connected, the hub sends the complete list of ids
  that are still live for the node: `{"op":"partials","partials_op":"sweep","live_uploads":[...],"live_receives":[...]}`.
  Live uploads are the node's upload sessions; live receives are the stages of
  every job with this node as destination that isn't `done` or `cancelled`
  (paused, waiting and failed jobs keep theirs), plus stages queued for cleanup.
  The hub sends nothing when the list would exceed 20,000 ids, so the agent never
  works from a partial list.
- The agent removes a journaled upload or receive partial only when its id isn't
  in the list, it was last touched at least 6 hours ago (the agent's own
  constant; the hub can't shorten it), no request holds it, its name is exactly
  `.keepnet-partial-<id>` with the recorded shape, and it isn't read-only. Removal
  never follows links. While it works it sends `{"partials_kind":"progress"}` frames
  every 5 s, then answers `{"kind":"partials","partials_kind":"swept","removed_uploads":n,"removed_receives":n,"forgotten":n,"kept":n}`.
- Partials the journal doesn't know (made by an agent older than this, or by
  hand) are never touched.

## Compatibility

- New fields are optional, and unknown fields are ignored.
- New operations are new `op` values, sent only to agents that advertise the
  matching capability (`index` since M2, `fs.write` since M4, `hash` since M5,
  `partials` since M6). An agent never sweeps by id without a list from the hub.
  Older agents keep working read-only, and agents without `hash` can't take part
  in copies between nodes (the UI says to update them).
- A request an agent can't decode is answered with `unsupported`.
- Breaking changes bump the protocol version; the hub accepts a range of versions.

## Browser API

The hub's JSON API lives under `/api/v1`; route constants are in
`crates/keepnet-proto/src/routes.rs` and request/response types in
`crates/keepnet-proto/src/api`. Every route except `GET /session`, `POST /setup` and
`POST /login` needs the session cookie (`401 unauthorized` without it). Every request
that changes something (`POST`, `PUT`, `PATCH`, `DELETE`) must send the header
`x-keepnet-csrf: 1` (`403 csrf_required` without it). `{node}` is a node's name,
`{id}` an id, and `{*path}` a wire path without its leading `/`, each segment
percent-encoded. A `path` query parameter holds a full wire path.

Errors are JSON, `{"code":"not_found","message":"...","retry_after_ms":...}`
(`retry_after_ms` only for `rate_limited`), with the HTTP status the code maps to
([error codes](#error-codes)). The tables below name the statuses a route is known
for, besides the general ones: `400 invalid_request` for a bad parameter or body,
`401`, and `404 node_not_found` for an unknown `{node}`.

### Session

| Route | Purpose |
| --- | --- |
| `GET /api/v1/session` | Works signed out: `{setup_required, user, version, dev_mode, source_url?}`. `source_url` is where to get the hub's source code (the `source_url` setting, else the URL built in); it is left out when neither is set. |
| `POST /api/v1/setup` | First run only: `{username, password}` (at least 10 characters) creates the owner and signs in. `409 already_set_up` afterwards. |
| `POST /api/v1/login` | `{username, password}`. `428 setup_required` before setup, `401 unauthorized` for a wrong pair, `429 rate_limited` with `retry_after_ms` after repeated failures. |
| `POST /api/v1/logout`, `/logout-all` | End this session, or every session of the owner. `204`. |

### Details (`fs.details` capability)

`{"op":"details","path":"/home/alice/report.txt"}` answers
`{"kind":"details","entry":{...},"details":{...}}`: `entry` is exactly what `stat`
reports for the path (links followed, the same path checks, errors and timeout as
`stat`), and `details` is what the Details pane shows beyond it. Every field of
`details` is optional and left out when the OS or filesystem doesn't say:

| Field | Meaning |
| --- | --- |
| `created_ms` | Creation (birth) time in Unix milliseconds, where the filesystem keeps one. |
| `owner`, `group` | Unix: the names for the uid and gid, or the number as a string when it has no name, when the lookup takes more than about 1 second, or when too many earlier lookups are still stuck (see below). Not set on Windows. |
| `mode` | Unix permission bits (`mode & 0o7777`, so `0o644` is `420`). Not set on Windows. |
| `read_only` | Windows: the read-only attribute. Unix: no write bit for anyone. |
| `item_count` | Folders only: the entries directly inside, hidden ones included, counted without looking at each entry (Keepnet's own `.keepnet-trash` and partial files and names that aren't UTF-8 are left out, as in a listing). Left out when the agent may not open the folder, when counting takes more than about 2 seconds, or when too many earlier counts are still stuck (see below). |
| `width`, `height` | Images only: the pixel size, read from the file's header without decoding it (the agent reads only the first bytes of the file; the size is the stored one, before any rotation). Left out for other files, for a format it doesn't recognize, and when the header can't be read. |

For a link, `details` describes the target, like `entry`. A path macOS privacy
protection keeps the agent out of (no Full Disk Access) fails the way `stat` and
`list_dir` do, with `permission_denied`, and a protected folder is never opened to
count it.

A read that hangs in the kernel (a dead network mount, a directory service that
doesn't answer) can't be interrupted, so its thread stays stuck after the request
has been answered. The agent therefore limits how many threads Details work may
hold: 16 for the stat, 4 for name lookups and 4 for counting, each slot given back
only when its thread actually returns. When no slot is free, a count is left out
and names stay numeric (the rest of the answer is unchanged); when every stat slot
is stuck the request fails at once with `timeout` instead of queueing behind them.
Other requests are not affected.

### Nodes and bytes

| Route | Purpose |
| --- | --- |
| `GET /api/v1/nodes` | Every node with its online state, last-seen time, operating system, agent version, revoked flag and volumes. Also, from the agent's last hello and kept while it is offline: `home_path` (or `null`), `start_path` (or `null`) and `places` (`[{name, path, kind}]`, empty when there are none). The UI opens a node at the owner's start folder for it ([preferences](#preferences)), else `start_path`, else `home_path`, else `/`. |
| `GET /api/v1/nodes/{node}/list?path=` | A folder's entries. While the node is offline the listing comes from the index with `cached: true`; a folder the index doesn't hold is `503 node_offline`. At most 2,000,000 entries. |
| `GET /api/v1/nodes/{node}/stat?path=` | One entry. `404 not_found` if it doesn't exist. |
| `GET /api/v1/nodes/{node}/details?path=` | `{node, entry, details, cached}` for the Details pane: the entry as `stat` gives it and the agent's [details](#details-fsdetails-capability). Online with an agent that has `fs.details`: `details` is filled, `cached` is `false`. Online with an older agent: the entry from `stat` and `details: null`. Offline: the entry from the index, `details: null` and `cached: true`; a path the index doesn't hold is `503 node_offline`. Errors are `stat`'s (`404 not_found`, `400 invalid_request`, `404 node_not_found`). |
| `GET /api/v1/nodes/{node}/raw/{*path}` | The file's bytes, with `Range` support (`206`, or `416 range_not_satisfiable`). Served inline; `?download=1` forces `Content-Disposition: attachment`, and types that could run script are always attachments. A folder is `400 is_a_directory`. |
| `GET /api/v1/nodes/{node}/zip?path=<p>&path=<p>&name=<zip name>` | Files and folders (recursive) as a zip streamed on the fly. At most 10,000 `path` values. Files that couldn't be added are listed in a `KEEPNET-ERRORS.txt` entry. |

### Previews

Details, limits and caching are in [previews.md](previews.md#how-previews-are-made-and-cached);
HLS is in [previews.md](previews.md#transcoded-video-and-audio-hls). `v` is
`<size>-<mtime_ms>` from the listing.

| Route | Purpose |
| --- | --- |
| `GET /api/v1/previews/capabilities` | The tools the hub found, what they enable, what is disabled and why, and limits such as `text_chunk_bytes` and `text_edit_max_bytes`. |
| `GET /api/v1/nodes/{node}/preview/info?path=` | The file's entry, how to show it (`kind`), and for video and audio what ffprobe found. |
| `GET /api/v1/nodes/{node}/thumb/{*path}?v=` | A thumbnail (`image/webp` or `image/jpeg`), cacheable for a year. `501 unsupported` for a type the hub can't thumbnail. |
| `GET /api/v1/nodes/{node}/preview/image/{*path}?v=` | HEIC, RAW, TIFF and PSD converted to WebP. |
| `GET /api/v1/nodes/{node}/preview/pdf/{*path}?v=` | An Office or OpenDocument file converted to PDF, with `Range` support. `429 rate_limited` when too many conversions are waiting. |
| `GET /api/v1/nodes/{node}/preview/stream/{*path}?start=<seconds>` | Video or audio transcoded to fragmented MP4 from `start`. Not seekable. `429 rate_limited` at the transcode limit. |
| `GET /api/v1/nodes/{node}/preview/hls/{*path}` | Video or audio as HLS: the playlist, or with `?v=&p=sw\|vaapi\|qsv\|audio&part=init\|<n>` the init or a media segment. `409 conflict` if the file changed (reload the playlist), `429 rate_limited` when the hub is busy. |

### Search and index

Search: `GET /api/v1/search?q=<terms>&node=<name>&kind=image&min_size=...&max_size=...&modified_after=<ms>&modified_before=<ms>&limit=50`
(`node` and `kind` repeat; `kind` is a file category such as `image`, `video`,
`document`). `limit` is 1 to 200 (default 50) and `q` at most 256 characters. An
empty `q` is allowed when at least one filter is set; results are then the most
recently modified matches. Every whitespace-separated term must occur in the
entry's path. Results are ranked exact name, name prefix, substring, then path
match, newest first within each, and include offline nodes marked `online: false`.
Terms shorter than three characters only match at the start of a name.
`exclude_hidden=true` leaves out entries with the hidden flag, entries whose name
starts with `.`, and everything inside a folder whose name starts with `.` below
the node's index root (an index rooted inside a dot folder, such as `/srv/.data`,
still finds its files). It is
applied before the limit, so a query still returns up to `limit` visible results.
It is not a filter by itself: an empty `q` still needs another one.

| Route | Purpose |
| --- | --- |
| `GET /api/v1/index/status` | Each node's last `index_status` (phase, walk progress, errors). |
| `GET /api/v1/index/settings` | The ignore list (and the defaults, for "restore defaults") and each node's network-mount choices. |
| `PUT /api/v1/index/settings/ignore` | `{ignore: [pattern, ...]}` replaces the list (at most 500 patterns of 1,024 bytes; `400 invalid_request` names a bad one) and pushes it to the agents. Answers with the settings. |
| `PUT /api/v1/index/nodes/{id}/network-mounts` | `{enabled: [mount path, ...]}`: the network mounts this node indexes. Answers with the settings. |
| `POST /api/v1/index/nodes/{id}/rescan` | Ask the node's agent for a full rescan. `204`; `503 node_offline`; `501 unsupported` for an agent without `index`. |

### Storage

`GET /api/v1/storage/largest?node=<name>&limit=50&cursor=<opaque>&exclude_hidden=true`
lists the largest **files** (never folders or other entries) from the hub's index,
biggest first, across every node or one. It is the Storage page's list, and it works
for offline nodes from the index too. Volume usage (used and free space per mount)
comes from the node summaries, not from here.

| Query | Meaning |
| --- | --- |
| `node` | A node name; every node when left out. An unknown name is `404 node_not_found`. Rows of nodes that have been removed never appear. |
| `limit` | 1 to 200, default 50. Values outside the range are clamped (a non-number is `400 invalid_request`). |
| `cursor` | The `next_cursor` of the previous page; the first page when left out. A value this endpoint didn't produce is `400 invalid_request`. |
| `exclude_hidden` | Leaves out exactly what [search's `exclude_hidden`](#search-and-index) leaves out: the hidden flag, names starting with `.`, and everything inside a dot folder below the node's index root. Applied before the limit and the cursor. |

The answer is `{items: [{node, online, entry}], next_cursor?}`. `entry` is an ordinary
file entry (`kind` is always `file`) with its absolute `path`; `online` says whether the
node is connected now (a row of an offline node can't be downloaded or trashed until it
is back). `next_cursor` is left out on the last page. **A page can hold fewer than `limit` files,
even none, while `next_cursor` is set**: with `exclude_hidden` the hub reads past hidden
files for at most about 1.5 seconds per request, and when that runs out it returns what it
found and a cursor just past the last file it looked at. Keep following `next_cursor`
until it is gone (or you have enough files). Without `exclude_hidden` a page is short only
on the last one.

Order and paging: size descending, ties in descending order of the index row (stable
while the index doesn't change, so every file is on exactly one page). The cursor is the
sort key of the last item returned, or of the last file looked at when a page ended early
(an opaque string; don't build or parse it), so a page
is as cheap deep into the list as at the top, and files that appear or vanish between two
requests never repeat or shift the rest (a file resized between two requests can be
skipped or listed twice, as it crosses the cursor). A new file bigger than the cursor shows up only
when you start again from the first page. The query reads the index only (the partial
index `entries_largest`, see [performance](performance.md#7-the-largest-files-storage-page)),
so its freshness is the index's.

### File management

All `POST` with JSON unless noted. Every one needs the node online with an agent
that supports `fs.write` (`503 node_offline`, `501 unsupported`) and is recorded in
the audit log. Batches take up to 1,000 paths and answer per item with `done`,
`conflict`, `skipped` or `failed`.

| Route | Purpose |
| --- | --- |
| `/api/v1/nodes/<node>/mkdir`, `/rename` | New folder, rename in place. `409 conflict` for a taken name. |
| `/api/v1/nodes/<node>/copy`, `/move` | `{sources, dest_dir, conflict}` within one node. |
| `/api/v1/nodes/<node>/trash`, `/delete` | `{paths}`: to the trash, or permanently. An item whose filesystem has no trash fails with `cannot_trash`. |
| `GET /api/v1/trash` | Every node's trash (offline nodes listed without items). |
| `/api/v1/nodes/<node>/trash/restore`, `/trash/purge`, `/trash/empty` | Restore or purge `{ids}`, or empty the node's trash. |
| `POST /api/v1/nodes/<node>/uploads` | Start an upload: `{dir, relative_path, size, mtime_ms, conflict}`. `relative_path` may contain folders, which are created. Answers `{status, session, existing}` (below); the id for the other routes is `session.id`. |
| `PUT /api/v1/uploads/<id>?offset=<n>` | One chunk (the body, with `Content-Length`; the UI sends 8 MiB). Answers the session with its new `offset`. A wrong offset is `416`. |
| `GET` / `DELETE /api/v1/uploads/<id>` | The session with the confirmed offset (to resume after an error), or cancel (`204`). |
| `POST /api/v1/uploads/<id>/finish` | Finish, optionally with a new conflict mode: `{conflict}`. Answers one batch item, `{source, status, entry, existing, error}`, whose `source` is the session's `path`. `conflict` (mode `ask`, and the name was taken since the upload started) leaves the session open, so the client can ask and finish again with a mode; `done` and `skipped` close it. |
| `PUT /api/v1/nodes/<node>/text?path=..&base_size=..&base_mtime_ms=..` | Save a quick text edit (the body is the new text, at most 2 MiB). `base_size` and `base_mtime_ms` are required unless `force=true`; a file that changed since it was opened is refused with `412 stale`. |

The start answer's `status` is `ready` (with `session`: send the bytes),
`conflict` (the name is taken and the mode was `ask`; `existing` is the entry
there, and nothing was created) or `skipped` (the name is taken and the mode was
`skip`). A session is:

```json
{
  "status": "ready",
  "session": {
    "id": "<upload id>",
    "node": "<node id>",
    "path": "/srv/data/photos/2024/a.jpg",
    "size": 52428800,
    "offset": 0
  }
}
```

`path` is the wire path the file will have (before any `keep_both` renaming at
finish), and `offset` is how many bytes the agent holds (fsynced). The chunk,
status and finish routes take `session.id`.

Upload sessions are kept for 7 days without activity, so an interrupted upload
resumes from the last confirmed byte instead of starting over.

### Library and audit

| Route | Purpose |
| --- | --- |
| `GET` / `POST /api/v1/pins` | Starred folders and files, stored on the hub (the API keeps the name "pins"; the UI says Starred). `GET` lists them oldest first as `{pins: [{id, node, path, name, kind, category, created_at_ms}]}`: `kind` is `dir` or `file`, and `category` is the file category of `name` (`folder` for a folder). `POST {node, path, kind?}` stars one: `kind` is `dir` (the default, so older clients keep working) or `file`; `other` and anything else is `400 invalid_request`, as is a file at `/`. Starring something already starred returns the existing star unchanged (the first request's kind stays). A star follows its path through renames and moves made in Keepnet (folders take the stars below them along) and goes away when the item is trashed or deleted. |
| `DELETE /api/v1/pins/{id}` | Unstar (`204`; `404 not_found`). |
| `GET /api/v1/recent?limit=` | Recent files, newest first; `limit` 1 to 200, default 50. |
| `POST /api/v1/recent` | Record one: `{node, path, action}` with `opened`, `previewed` or `downloaded` (`204`). |
| `DELETE /api/v1/recent` | Clear the list (`204`). |
| `GET /api/v1/audit?action=file.&node=..&result=error&q=..&limit=..&before=..` | The audit log, newest first, with filters (`result` is `ok` or `error`). `limit` is 1 to 500 (default 100); `before` is an entry id, for the next page. The Activity page uses this one. `target=node:/wire/path` (the Details pane's Activity tab) keeps the rows about one location: those whose `target` is that path or anything inside it, plus the rows whose `dest` is that path or inside it. `dest` is where a successful rename, move, copy or transfer put the item (`node:/wire/path`, the item's new path; no other row has one, and failed attempts have none); rows from before it existed were filled in when the hub was upgraded (from the `to ...` detail, and for transfers from the job records that still existed; a row whose job was dismissed has none). Both columns are indexed, so the match is a few range lookups, not a scan. Paths are normalized like other endpoints' (`400 invalid_request` when it doesn't look like `node:/path`) and matched exactly as recorded: byte for byte, so case matters (`/C:/Users` and `/c:/users` are different locations on Windows, as paths are recorded the way they were sent), `%`, `_` and `/a/b` versus `/a/bc` are literal. Copies and moves made as transfer jobs (`transfer.copy`, `transfer.move`) have a `target` of `node-a:/src -> node-b:/dir`; they are found at their source (the source path itself, or any folder around it, since the filter also matches `target`s that start with `node:/path -> `) and at their destination (the item's final path in `dest`, so a renamed `a (2)` is found under that name, and so is the destination folder). It combines with the other filters and with `limit` and `before`. |

### Preferences

The owner's view settings, stored on the hub so they follow them from device to
device and survive signing out. Types are in `crates/keepnet-proto/src/api/prefs.rs`.
Changes aren't audited.

| Route | Purpose |
| --- | --- |
| `GET /api/v1/prefs` | `{prefs, updated_at_ms}` for the signed-in user. A user who never changed anything gets the defaults and `updated_at_ms: 0`. |
| `PATCH /api/v1/prefs` | Changes some of them and answers like `GET`. `400 invalid_request` for a bad body or value; nothing is stored then. |

`prefs` holds:

- `show_hidden` (bool, default `false`): show dotfiles and hidden entries.
- `theme` (`"dark"` or `"light"`, or `null` for the default, dark).
- `sort` (`{key: "name" | "size" | "mtime" | "kind", dir: "asc" | "desc"}`, or `null` for name ascending).
- `default_view` (`"list"` or `"grid"`, or `null` to choose by the folder's contents).
- `folder_views`: `[{node_id, path, view}]`, the view chosen for single folders, the most recently chosen last.
- `start_folders`: `{node_id: path}`, the folder each node opens at.

A `PATCH` body has the same fields, all optional. A field that is present replaces
the stored value, a list or map as a whole; a field that is absent keeps it; `theme`,
`sort` and `default_view` sent as `null` go back to their defaults. The hub reads,
merges and writes in one transaction, so two devices changing different settings at
once keep both.

Checks and limits: paths must be valid wire paths and are stored normalized; a node
id is 1 to 64 characters. `folder_views` is deduplicated by `(node_id, path)`, the
last entry for a folder winning, and only the newest 500 are kept (the oldest, at
the front, are dropped). More than 1,000 `start_folders` is `400 invalid_request`.
Like any JSON body, a request over 2 MiB is refused with `400 invalid_request`.

### Admin

| Route | Purpose |
| --- | --- |
| `POST /api/v1/admin/join-tokens` | `{node_name?, reenroll_node_id?}` answers `{token, expires_at_ms, join_command}`. With `reenroll_node_id`, joining replaces that node's credential. |
| `PATCH /api/v1/admin/nodes/{id}` | `{name}` renames a node. `409 conflict` if the name is taken. |
| `POST /api/v1/admin/nodes/{id}/revoke` | Revoke the agent's credential and disconnect it. |
| `DELETE /api/v1/admin/nodes/{id}` | Remove the node and its index (`204`). The admin page offers it for revoked nodes. |
| `GET /api/v1/admin/audit?limit=&before=` | The audit log without filters, same paging as `/audit`. The admin page's audit table uses this one. |

### Error codes

| `code` | HTTP | When |
| --- | --- | --- |
| `invalid_request`, `not_a_directory`, `is_a_directory` | 400 | A malformed request, or the wrong kind of path. |
| `unauthorized`, `invalid_token` | 401 | Not signed in, or a join token that is unknown, used or expired. |
| `forbidden`, `csrf_required`, `permission_denied`, `read_only_path` | 403 | Not allowed: missing CSRF header, the OS refused, or the path is read-only on the agent. |
| `not_found`, `node_not_found` | 404 | The file, folder or node doesn't exist. |
| `conflict`, `already_set_up`, `cannot_trash` | 409 | Name taken, a job in the wrong state, setup already done, or no trash on that filesystem. |
| `stale` | 412 | The file changed since the editor loaded it. |
| `range_not_satisfiable` | 416 | A bad `Range`, or an upload chunk at the wrong offset. |
| `setup_required` | 428 | Sign in before the owner exists. |
| `rate_limited` | 429 | Too many attempts or too much work at once; see `retry_after_ms`. |
| `cancelled` | 499 | The request was cancelled. |
| `io`, `internal`, `hash_mismatch` | 500 | Another I/O error, a bug, or a copy that failed verification. |
| `unsupported` | 501 | The agent or hub can't do this. |
| `node_offline` | 503 | The node's agent isn't connected. |
| `timeout` | 504 | The agent didn't answer in time. |
| `no_space` | 507 | The disk is full. |

### Transfers between nodes

Copies and moves between nodes are hub-side jobs (types in
`crates/keepnet-proto/src/api/transfers.rs`). Poll `GET /api/v1/transfers` for live
progress, about once a second while anything is unfinished.

| Route | Purpose |
| --- | --- |
| `GET /api/v1/transfers` | Every unfinished job, every failed job (it still holds its partial copy until it is retried, cancelled or removed) and the newest 100 done or cancelled ones, newest first. The hub keeps at most 200 finished jobs; beyond that the oldest are forgotten, and a failed one first has its partial copy removed from the destination. |
| `POST /api/v1/transfers` | Start one: `{kind: "copy" \| "move", source_node, sources, dest_node, dest_dir, conflict}` (201 with the job). Both nodes must be online (503 `node_offline`) and support transfers (501 `unsupported`); within one node use `/nodes/<node>/copy` and `/move`. Every path must be listed once and none may be inside another listed path (400 `invalid_request`). |
| `GET` / `DELETE /api/v1/transfers/<id>` | One job; forget a finished one (409 while unfinished). |
| `POST /api/v1/transfers/<id>/cancel`, `/pause`, `/resume`, `/retry` | Cancel (removes partial data), pause and resume (from the last confirmed byte), retry what failed. Each answers 409 when the job's state doesn't allow it, including a job that finished while it was being stopped. |
| `POST /api/v1/transfers/<id>/resolve` | Answer conflicts: `{answers: [{source, conflict}]}` with `replace`, `keep_both` or `skip`. |
| `POST /api/v1/transfers/clear` | Forget every finished job. |

A job is `queued`, `running`, `paused`, `waiting_node` (a node it needs is offline;
`waiting_for` names it), `needs_answer` (only items with name conflicts are left),
`done`, `failed` or `cancelled`. While running, `phase` says whether it is scanning
folders, `checking` what was already copied (resuming), copying, verifying,
finishing or moving the source to the trash. Each source path is an item with its
own status, byte and file counts, the final `dest` path, and for a move whose
source stayed in place, `source_kept` with the reason. A folder item lists at most 20 of its
files that failed. Every item's result is in
the audit log as `transfer.copy` or `transfer.move`.
