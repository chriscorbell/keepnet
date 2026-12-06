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
`volumes`, `read_range`.

## File bytes

File bytes never travel over the WebSocket. For `read_range` the agent opens the
file, answers `read_started` with the size, then POSTs exactly the requested bytes
to `/api/agent/v1/transfers/<transfer id>` with its credential. The hub streams
that body straight into the browser's response, so a download is never buffered
in full. Browser Range requests map to `read_range` offsets, which is how video
seeking works through the relay.

## Compatibility

- New fields are optional, and unknown fields are ignored.
- New operations are new `op` values, sent only to agents that advertise the
  matching capability (`fs.write`, `index` and `hash` are reserved for later).
- A request an agent can't decode is answered with `unsupported`.
- Breaking changes bump the protocol version; the hub accepts a range of versions.

## Browser API

The hub's JSON API lives under `/api/v1`; route constants are in
`crates/keepnet-proto/src/routes.rs` and request/response types in
`crates/keepnet-proto/src/api`. Every request that changes something must send the
header `x-keepnet-csrf: 1`.
