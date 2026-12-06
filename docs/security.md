# Security model

Keepnet is built for a LAN or a private VPN. Its login is hardened, but an
internet-facing deployment isn't a supported setup.

**Whoever controls the hub can read and write everything the agents' users can.**
To limit that, run agents as unprivileged users, mark irreplaceable paths
read-only in the agent config, and keep the hub off the public internet.

## Limiting what the hub can reach

- **Run each agent as an unprivileged OS user,** not root or Administrator. The
  agent sees exactly what that user can read and writes only where that user can
  write. `keepnet-agent install` sets up a user-level service by default (a
  systemd user unit, a LaunchAgent, a per-user startup task); a Linux system unit
  needs `--user <name>` and runs as that user; and `install` refuses to set up an
  agent that would run as root or Administrator unless you pass `--allow-root`.
  `keepnet-agent doctor` flags an agent running as root or Administrator
  (check `user`; on Linux it looks at the running agent's own process). On
  Windows service mode, use a dedicated account that has access only to the
  folders you want to share. `install --service` hands the config's folder to that
  account (full control for it and the Administrators group, and removes the
  installing account's own entry), so the credential stays private to it; put the binary somewhere every account can
  read but only administrators can write, such as `C:\Program Files\keepnet\`,
  so a less-trusted account can't swap it. For the same reason, a Linux system
  unit's binary belongs in `/usr/local/bin`, not in a home folder.
- **Mark irreplaceable paths read-only** with `read_only_paths` in the agent
  config. The agent enforces this itself: it refuses to write, rename, move or
  delete anything under those paths, so even a compromised hub can't change them.
  `KEEPNET_READ_ONLY_PATHS` adds more paths (a `PATH`-style list: `:` on Linux
  and macOS, `;` on Windows). The variable is combined with the file's list, so
  the environment can only add protection, never remove it. `doctor` checks the
  paths (check `read_only_paths`).
- **In a container, the container is the boundary.** The agent image sees only
  the folders you mount into it, as the uid and groups you choose with `user:` and
  `group_add` (or your appliance's user and group settings). Mount folders with
  `:ro` for protection the operating system enforces, in addition to
  `KEEPNET_READ_ONLY_PATHS`. Don't run the container as root.
- **Keep the hub off the public internet.** Run it on a LAN or a private VPN.

## HTTPS

Serve the hub over HTTPS, either from a reverse proxy or a VPN that provides
certificates, or from the hub itself with `[tls]` (a certificate and key you
supply, reloaded without a restart; see [configuration.md](configuration.md#https)).
With TLS on, the hub insists on an `https://` `public_url`, and session cookies
carry `Secure`. [self-hosting.md](self-hosting.md#https) covers the options.

## The hub's command line and data folder

Anyone who can run `keepnet-hub` against the hub's configuration, or who can read
or write its data folder, controls the hub without signing in. The `user
set-password` command resets the owner's password and `node join-token` makes
tokens that enroll new nodes. A copy of the data folder holds the password hash,
session and credential hashes, the index of every node's files and the audit log.
Protect shell access to the hub's machine or container (`docker exec`, `sudo -u
keepnet`, SSH) and the data folder, including its backups, the same way you
protect the hub itself. Commands run this way are recorded in the audit log as
`cli`; someone with the data folder can also change that log.

## What the hub does

- One owner account. Passwords are hashed with Argon2id. Failed logins are
  rate-limited per client and per username: the first three failures cost nothing,
  then each attempt must wait twice as long as the one before (1 s, 2 s, 4 s, up
  to 60 s), and the count resets after 15 minutes without a failure.
- Sessions are random tokens stored hashed, in `HttpOnly`, `Secure`,
  `SameSite=Strict` cookies that last 30 days and renew with use. "Sign out
  everywhere" ends all of them.
- `trust_forwarded_for` is off by default. Turn it on only when a reverse proxy
  you control is the only way to reach the hub: otherwise a client can send its own
  `X-Forwarded-For` and pick the address the login rate limiter and audit log see.
  Don't set it when the hub serves its own TLS.
- Every request that changes something needs a custom header, which browsers won't
  send cross-site without a CORS preflight the hub never grants.
- Each agent has its own credential, stored hashed on the hub, which can be revoked
  and rotated from the admin page. Agents connect only to the hub URL they enrolled
  with and verify its TLS certificate against the system trust store (or a CA
  certificate given at enrollment). Plain HTTP is allowed only to a loopback hub
  for development.
- Files are served with a sandboxing Content-Security-Policy, and types that could
  run script in the hub's origin (HTML, SVG, XML, JavaScript) are always downloaded,
  never rendered inline.
- Logins, enrollment, node changes and every file change (upload, edit, new
  folder, rename, copy, move, trash, restore, permanent delete, emptying the
  trash, copies and moves between nodes), including refused attempts, are recorded in an audit log, viewable and
  filterable on the Activity page.
- The hub image runs as a non-root user (uid 10001). The Compose example also drops
  all capabilities, sets `no-new-privileges` and uses a read-only root filesystem.

## What the agent protects

- **The credential.** It lives in the agent's config file, which is created
  owner-only: mode 0600 in a 0700 folder on Linux and macOS, and on Windows an
  access list that grants only the owner's account. The status file
  (`agent-status.json`) is private the same way. `keepnet-agent doctor` checks the
  permissions (`config_permissions`; it checks the config's folder too when that
  folder is named `keepnet`) and prints the exact command to fix them. If
  you suspect a credential leaked, revoke the node in the admin page and enroll
  it again.
- **`doctor` doesn't disturb a running agent.** Its credential check asks the hub
  to verify the credential without opening a second agent connection, so the
  running agent isn't replaced or disconnected.
- **No listening ports.** Agents dial out. There is nothing to reach on a machine
  running only an agent.
- **Enrollment is single-use.** A join token is valid for an hour and works once.
  In a container, `KEEPNET_JOIN_TOKEN` is used only when there's no config file;
  once the agent is enrolled the variable is ignored, and you should remove it. The
  agent checks that it can write its config folder before it spends the token, so a
  folder with the wrong owner fails without using it up.

## What the agent enforces

The agent treats the hub as untrusted input for writes:

- **Read-only paths.** Before creating, changing or removing anything (including
  the source of a move, rename or trash) the agent checks `read_only_paths` against
  the path as sent and against the path with symlinks in its parent folders
  resolved, and read-only paths that are themselves symlinks protect their target
  too (as does one that doesn't exist yet, through its existing parents). Matching
  is by whole path segments, and case-insensitive on macOS and Windows. On Linux
  and macOS the agent also compares file identity (device and inode), so another
  spelling of a read-only folder (a case-insensitive mount, Unicode normalization),
  a bind mount of it, or a hard link to a read-only file is refused as well. On
  Windows it relies on case-insensitive spelling plus the system's resolved name for
  an existing final component (short 8.3 names). Refusals are the error
  `read_only_path`.
- **Paths.** `..` and `.` segments, empty segments, the filesystem root and drive
  roots are refused. Names the agent creates (new folders, uploads and the folders
  they need, quick edits that create a file) are checked for the node's OS (no `/`,
  control characters, Windows-reserved characters or device names); names of items
  that already exist are never judged.
- **Nothing is overwritten silently.** Creating a name that exists is a conflict
  unless the request says to keep both or to replace, and "replace" moves the old
  item to the trash just before the new one is put in its place (so a failed copy
  or upload never costs the old item). Uploads and edits are written to a partial
  file, fsynced and renamed into place, so a crash or a dropped connection never
  leaves a truncated file under the real name. Uploads and copies are renamed into
  place without overwriting; a quick edit replaces its file only if the file still
  matches what the editor opened (unless the owner chooses to overwrite).
- **Keepnet's own names** (`.keepnet-trash`, `.keepnet-partial*`) can't be created,
  renamed to or targeted, and never show up in listings or the index.
- **Stale partials are cleaned up without trusting the hub.** The agent deletes
  only partials it journaled itself, with the exact name and shape it recorded,
  never through a link, never under a read-only path, and never within 6 hours of
  their last use, whatever list the hub sends. A hostile hub could at most have the
  agent delete its own unfinished partials. Partials from agents older than this
  feature are never swept; delete them by hand if you find any.
- **Interrupted moves give your item back.** A move that replaces an existing item
  on the same drive briefly parks your item under a hidden `.keepnet-partial-*`
  name next to the destination. The agent journals that before the rename and never
  deletes such an item. If the agent dies mid-move, the next start returns it to
  where it came from if that spot is free, otherwise to the destination if that is
  free, otherwise next to the original as `name (recovered)`. It never overwrites
  anything and never writes into a read-only path. A journal line from a newer
  agent is kept as is, and a journal that can't be read is left untouched.
- **Bytes** for uploads, edits and incoming copies are fetched from the hub by the
  agent with its own credential, by a one-time transfer id bound to that node.
- **Copies between nodes are verified.** The source agent and the destination
  agent each compute a BLAKE3 hash of the file (the destination over what it
  wrote, re-reading the part it already had after every resume), and the hub
  accepts the copy only when both match; a mismatch discards the bad copy and is
  reported as `hash_mismatch`. A copy is built in a hidden partial file or folder
  next to its target and renamed into place without overwriting, so nothing
  appears under the real name until every file in it is verified. The
  destination's read-only paths apply to incoming copies like to any write.
- **Moves between nodes never delete.** The source goes to its node's trash, and
  only after the copy is verified and the source is confirmed unchanged since it
  was copied. When the source can't be trashed (a read-only path, no trash on its
  drive) or something in it wasn't copied (links and special files aren't copied
  between nodes), the source stays where it was and the job says why. Each copy
  and move, with its result, is in the audit log.

Limits worth knowing: the agent acts with its OS user's permissions, so anything
that user can write outside `read_only_paths` is writable through Keepnet. A
symlink swapped in by another local process between the check and the write
(a race on the node itself) isn't defended against; the threat model is a
compromised hub, not a hostile local user.
