# Self-hosting guide

This guide takes you from nothing to a working Keepnet: one hub, served over
HTTPS, and an agent on each machine whose files you want to reach. It assumes
you're comfortable with a terminal and with Docker or systemd. Every host name
below (`hub.example.lan`, `node-a`, `node-b`) and path (`/srv/data`) is a
placeholder; use your own.

- [What you're setting up](#what-youre-setting-up)
- [Requirements](#requirements)
- [Run the hub with Docker Compose](#run-the-hub-with-docker-compose)
- [Run the hub without Docker](#run-the-hub-without-docker)
- [HTTPS](#https)
- [First-run setup](#first-run-setup)
- [Enroll agents](#enroll-agents)
- [Protecting your data](#protecting-your-data)
- [Backups, upgrades and uninstalling](#backups-upgrades-and-uninstalling)
- [Troubleshooting](#troubleshooting)

## What you're setting up

Keepnet has two parts:

- The **hub** is a server. It serves the web UI, handles login, keeps the file
  index and makes previews. You run one.
- An **agent** runs on each machine you want to reach. It serves that machine's
  files to the hub, with the permissions of the OS user it runs as.

Agents dial out to the hub over one TLS WebSocket and listen on no ports, so a
machine behind NAT or a host firewall works as long as it can reach the hub's
URL. File bytes pass through the hub when you download, upload or copy.

Keepnet doesn't store or sync your files. Each file stays where it is, as an
ordinary file in an ordinary folder, and uninstalling Keepnet changes nothing on
disk apart from `.keepnet-trash` folders.

Keepnet is built for a LAN or a private VPN. Don't put the hub on the public
internet. See [Protecting your data](#protecting-your-data) for what that means
for the threat model.

## Requirements

**For the hub:**

- A machine that is on whenever you want to reach your files, with Docker (and
  the Compose plugin), or the hub binary and a way to run it as a service.
- Disk for the data directory: the account database (small), the file index
  (roughly 1 KB per indexed file, so about 1 GB for a million files and 5 to 8 GB
  for five to eight million; deeper and longer paths cost more, see
  [performance.md](performance.md#how-big-the-index-is)) and the preview cache (10 GB by default; see `preview_cache_mb` in
  [configuration.md](configuration.md)).
- A name for the hub that your browser and every agent can resolve, for example
  `hub.example.lan`, and a TLS certificate for it (see [HTTPS](#https)).

**For agents** (one binary each, no runtime dependencies):

| Machine | Build |
| --- | --- |
| Linux x86_64 | `linux-x86_64` (static) |
| Linux aarch64, including a Raspberry Pi on 64-bit Raspberry Pi OS and ARM VPS machines | `linux-aarch64` (static) |
| macOS on Apple silicon or Intel | `macos-aarch64`, `macos-x86_64` |
| Windows 10/11 and Server, x86_64 | `windows-x86_64.exe` |
| A storage appliance that runs apps as containers (TrueNAS SCALE, Unraid, Synology Container Manager and similar) | the agent container image |

A 32-bit operating system isn't supported.

**Network:** every agent must reach the hub's HTTPS URL (the `public_url`), and
browsers must reach it too. Nothing else needs to be open: agents accept no
connections. The hub listens on `127.0.0.1:7340` by default (plain HTTP), which
a reverse proxy or the VPN's TLS front end forwards to. If you use the hub's own
TLS you'll pick the port yourself, for example 7340 or 443.

## Run the hub with Docker Compose

The repository's [`deploy/compose.example.yaml`](../deploy/compose.example.yaml)
is the starting point. Copy it, then change what the comments in it point out. If
you don't have a checkout, each release has the same files in
`keepnet-deploy-<version>.tar.gz` (unpack it and look in the `deploy/` folder).

**Pick an image.** Each release publishes two hub images to the GitHub container
registry, for x86_64 and aarch64 (the repository's own path, in lowercase, comes
after `ghcr.io/`). You can also build them from a checkout (see
[deploy/README.md](../deploy/README.md)):

| Image | Previews |
| --- | --- |
| `standard`: `ghcr.io/<owner>/<repo>/hub:<version>` | images (including HEIC, camera RAW, TIFF and PSD), video and audio, PDF, text, code and Markdown |
| `full`: `ghcr.io/<owner>/<repo>/hub:<version>-full` | everything in `standard`, plus Word, Excel, PowerPoint and OpenDocument files through LibreOffice (about 1 GB larger) |

If a preview tool is missing, that preview type is turned off and the UI says
so. [previews.md](previews.md) lists what each type needs.

**Set the settings.** Compose passes settings as `KEEPNET_*` environment
variables. The ones you'll almost always set:

```yaml
services:
  keepnet-hub:
    image: ghcr.io/<owner>/<repo>/hub:<version>   # or an image you built; see deploy/README.md
    restart: unless-stopped
    stop_grace_period: 40s   # see Stopping the hub
    environment:
      KEEPNET_PUBLIC_URL: https://hub.example.lan
      # KEEPNET_TRUST_FORWARDED_FOR: "true"   # only behind a reverse proxy (see HTTPS)
    ports:
      - "127.0.0.1:7340:7340"
    volumes:
      - keepnet-data:/data
volumes:
  keepnet-data:
```

`KEEPNET_PUBLIC_URL` is the address people and agents type to reach the hub. Agents
get it in their join command, so it has to work from every machine. The full list
of settings is in [configuration.md](configuration.md).

**The data volume.** `/data` holds `keepnet.db`, `index.db` and the `previews/`
folder. The container runs as uid and gid 10001. A named volume gets the right
owner on its own; for a bind mount, change the owner of the host folder first:
`chown 10001:10001 /srv/keepnet/hub`.

**Create the owner account.** You can do this in the browser on first visit (see
[First-run setup](#first-run-setup)), or from the command line before you start
the hub:

```sh
docker compose run --rm keepnet-hub user set-password --username alice
```

**Hardware video encoding** (optional). Without it, the hub transcodes video in
software. To use an Intel or AMD GPU, pass the render device and the host's
render group by number, because the image doesn't know the group by name:

```yaml
    devices:
      - /dev/dri:/dev/dri
    group_add:
      - "105"        # output of: stat -c %g /dev/dri/renderD128
```

[previews.md](previews.md#hardware-video) has the details.

**Start it:**

```sh
docker compose up -d
docker compose logs -f keepnet-hub
```

**Upgrade** by changing the image tag (or building a new image) and recreating the
container: `docker compose pull && docker compose up -d`. The data volume carries
over and the hub migrates its database on start. Take a backup first
([Backups](#backups)).

## Run the hub without Docker

Each release has `keepnet-hub-<version>-linux-x86_64` and `-linux-aarch64`
binaries and a `keepnet-web-<version>.tar.gz` with the built web UI. The hub
binary is dynamically linked against glibc 2.28 or newer (so it can load
pdfium). Preview tools (`ffmpeg`, `vips`, `magick`, `soffice`)
are found on `PATH`; whichever you don't install just turns off the previews that
need it.

The systemd unit and the Compose files aren't separate downloads: they're in the
release's `keepnet-deploy-<version>.tar.gz`, which unpacks to a `deploy/` folder
(a repository checkout has the same folder). The commands below run from the folder
that holds both that `deploy/` folder and the downloaded files.

```sh
tar -xzf keepnet-deploy-<version>.tar.gz                                 # creates deploy/
sudo useradd --system --home-dir /var/lib/keepnet --shell /usr/sbin/nologin keepnet
sudo install -m 0755 keepnet-hub-<version>-linux-x86_64 /usr/local/bin/keepnet-hub
sudo mkdir -p /usr/local/share/keepnet /etc/keepnet
sudo tar -xzf keepnet-web-<version>.tar.gz -C /usr/local/share/keepnet   # creates .../keepnet/web
sudo tee /etc/keepnet/hub.toml >/dev/null <<'EOF'
listen = "127.0.0.1:7340"
public_url = "https://hub.example.lan"
data_dir = "/var/lib/keepnet"
ui_dir = "/usr/local/share/keepnet/web"
# trust_forwarded_for = true   # only when a reverse proxy is in front (see HTTPS)
EOF
sudo install -m 0644 deploy/systemd/keepnet-hub.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now keepnet-hub
```

The unit file,
[`deploy/systemd/keepnet-hub.service`](../deploy/systemd/keepnet-hub.service),
runs the hub as the `keepnet` user with a read-only view of the rest of the
system, keeps its state in `/var/lib/keepnet` and has comments on the setup. If a
hub in a unit like this uses hardware video encoding, add the `render` group to
the unit's `SupplementaryGroups=`. To create the owner from the command line instead of the
browser, once the service has started (so the data folder exists):

```sh
sudo -u keepnet keepnet-hub user set-password --config /etc/keepnet/hub.toml --username alice
```

## HTTPS

**Serve the UI over HTTPS.** Session cookies are `Secure`, so login doesn't work
over plain HTTP (the one exception is `http://localhost` or `http://127.0.0.1`,
for development). Clipboard access and installing the UI as a home-screen app
need HTTPS too. Agents check the hub's certificate, so a certificate your agents
trust matters as much as the one your browser trusts.

Pick one of three ways. Whichever you choose, `public_url` must be the
`https://` address that browsers and agents use.

### Option A: a reverse proxy

Run Caddy, nginx or similar on the hub machine. It holds the certificate and
forwards to the hub on `127.0.0.1:7340`. In every case:

- **WebSocket upgrade.** Agents hold a WebSocket open to
  `/api/agent/v1/connect`. If the proxy doesn't pass the upgrade, agents are
  rejected or connect and drop at once.
- **No buffering, long timeouts.** Downloads, uploads and copies stream through
  the proxy. Buffering a file to disk or timing out a slow transfer breaks them.
- **No request size limit.** Uploads can be as large as your files.
- **Client addresses.** Set `KEEPNET_TRUST_FORWARDED_FOR=true` (or
  `trust_forwarded_for = true`) so the hub's login rate limiter and audit log see
  the real client address instead of the proxy's. It is off by default, and
  should stay off without a proxy. The hub uses the last
  `X-Forwarded-For` entry, which is the one your proxy appends, so only enable
  this when the proxy is the only way to reach the hub, and bind the hub to
  loopback as the examples do.

**Caddy.** Caddy handles WebSocket upgrades and the forwarding headers on its
own. With a public domain name it fetches certificates by itself; for a private
name, `tls internal` uses Caddy's own CA (you then need to trust that CA on your
browsers and give it to agents, see
[a private CA](#a-private-ca)). Or point `tls` at your own certificate files.

```caddyfile
hub.example.lan {
    tls internal
    # or: tls /etc/caddy/hub.pem /etc/caddy/hub.key

    reverse_proxy 127.0.0.1:7340 {
        flush_interval -1        # stream bytes as they arrive
    }
}
```

**nginx.**

```nginx
map $http_upgrade $connection_upgrade {
    default upgrade;
    ''      close;
}

server {
    listen 443 ssl;
    http2 on;
    server_name hub.example.lan;

    ssl_certificate     /etc/ssl/keepnet/fullchain.pem;
    ssl_certificate_key /etc/ssl/keepnet/hub.key;

    client_max_body_size 0;          # no limit on uploads

    location / {
        proxy_pass http://127.0.0.1:7340;
        proxy_http_version 1.1;

        proxy_set_header Host              $host;
        proxy_set_header X-Forwarded-For   $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;

        # WebSocket (agents)
        proxy_set_header Upgrade    $http_upgrade;
        proxy_set_header Connection $connection_upgrade;

        # Streaming downloads and uploads
        proxy_buffering         off;
        proxy_request_buffering off;
        proxy_read_timeout      1h;
        proxy_send_timeout      1h;
    }
}
```

If the proxy runs in another container or on another machine, publish the hub on
an address the proxy can reach and keep that address private.

### Option B: a VPN or overlay network that provides certificates

Some VPNs and overlay networks give each machine a name that resolves inside the
network and issue a real TLS certificate for it, and can proxy HTTPS on that
name to a local port. If yours does, point it at `http://127.0.0.1:7340` on the hub
machine, set `public_url` to the HTTPS name it gives you, and enable
`trust_forwarded_for` only if the proxy sets `X-Forwarded-For` (check that it
does, and that the hub's port isn't reachable any other way). Agents trust a
public certificate through the system trust store, so you don't need
`--ca-cert`. Make sure the proxy passes WebSockets and doesn't buffer or time out
long transfers; the points in Option A apply.

Agents on machines outside your LAN can reach the hub the same way, as long as
they're on the VPN.

### Option C: the hub's own TLS

If you have a certificate for the hub's name and no proxy, the hub can serve
HTTPS itself. Give it a PEM certificate chain (leaf first) and a PEM private key
(PKCS#8, PKCS#1 or SEC1):

```toml
listen = "0.0.0.0:7340"
public_url = "https://hub.example.lan:7340"

[tls]
cert = "/etc/keepnet/hub.pem"
key  = "/etc/keepnet/hub.key"
```

or the environment variables `KEEPNET_TLS_CERT` and `KEEPNET_TLS_KEY`. Set both
or neither. With TLS on, `public_url` must start with `https://` or the hub
refuses to start. Use a standard port such as 443 if you want addresses without a
port number (binding a port below 1024 needs extra privileges; in Docker, publish
`443:7340` instead).

In Compose, mount the files read-only and set the variables:

```yaml
    environment:
      KEEPNET_PUBLIC_URL: https://hub.example.lan:7340
      KEEPNET_TLS_CERT: /certs/hub.pem
      KEEPNET_TLS_KEY: /certs/hub.key
    ports:
      - "7340:7340"
    volumes:
      - keepnet-data:/data
      - /srv/keepnet/certs:/certs:ro
```

The certificate and key must be readable by the container user (uid 10001).

Leave `trust_forwarded_for` / `KEEPNET_TRUST_FORWARDED_FOR` **off** here. With
no proxy in front, nothing trustworthy sets `X-Forwarded-For`, so turning it on
would let any client claim any address and dodge the login rate limiter and
skew the audit log.

**Renewing.** The hub reloads the certificate and key without restarting when it
receives `SIGHUP` and also notices on its own when either file changes (it checks
every 30 seconds). To send the signal:

- Under Compose: `docker compose kill -s HUP keepnet-hub` (the example has no
  `container_name`, so name the service, not a container).
- For a container you started with `docker run --name keepnet-hub`:
  `docker kill -s HUP keepnet-hub`.
- With the systemd unit from the release's `deploy/` folder:
  `systemctl reload keepnet-hub`.

A failed reload keeps the old certificate and logs an error, so a half-written
renewal can't take the hub down. Connections already open keep the certificate
they started with.

The container image's health check, and `keepnet-hub healthcheck` when you run
it yourself, work with TLS on: they connect on loopback and don't verify the
certificate.

### A private CA

If your hub's certificate comes from a CA your machines don't already trust (a
home-lab CA, `tls internal` in Caddy, a self-made one), you have two jobs:

1. **Browsers.** Install the CA certificate in the operating system's or the
   browser's trust store on each device you browse from.
2. **Agents.** Give the CA certificate (PEM) to each agent when it joins, with
   `keepnet-agent join ... --ca-cert /path/to/ca.pem`. The agent keeps the
   absolute path in its config and reads the file each time it connects, so keep
   the file where it is. In an agent container, mount it and set
   `KEEPNET_CA_CERT`.

You can make a small CA and a certificate for the hub with `openssl`, or use a
tool built for the job such as `mkcert` or `step-ca`. With `openssl`:

```sh
# the CA (keep ca.key private)
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 3650 \
  -keyout ca.key -out ca.pem -subj "/CN=Example Keepnet CA" \
  -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign"

# a key and request for the hub, then the certificate signed by the CA
openssl req -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
  -keyout hub.key -out hub.csr -subj "/CN=hub.example.lan"
printf 'subjectAltName=DNS:hub.example.lan\nextendedKeyUsage=serverAuth\n' > hub.ext
openssl x509 -req -in hub.csr -CA ca.pem -CAkey ca.key -CAcreateserial \
  -days 825 -extfile hub.ext -out hub.pem
```

`hub.pem` and `hub.key` are the certificate and key for the hub (`[tls]`, or a
reverse proxy); `ca.pem` is what browsers and agents trust. The certificate must
list the exact name in `public_url` (here `hub.example.lan`) as a
`subjectAltName`, or both browsers and agents refuse it. To reach the hub by IP
address, use `IP:192.0.2.10` in place of `DNS:...`, though a name is easier to
live with.

## First-run setup

1. Open the hub's `public_url` in a browser. Until an owner exists, you'll see a
   **Welcome to Keepnet** screen: choose a username and a password (at least 10
   characters). Alternatively, create the owner from the command line with
   `keepnet-hub user set-password` (shown above) and sign in.
2. Go to **Admin**, find **Add a node**, optionally type a node name, and choose
   **Create join command**. It shows a `keepnet-agent join ...` command with a
   one-time token that is good for an hour. Run it on the machine you're adding
   ([Enroll agents](#enroll-agents)).

To set a new password later, run `keepnet-hub user set-password` again. It signs
out every session. To do all of this, and enroll agents, without a browser, see
[Headless enrollment](#headless-enrollment).

## Headless enrollment

You can set the hub up and enroll every agent from a shell, without opening the
web UI. This suits scripts, provisioning tools and machines you only reach over
SSH.

1. **Create the owner** from the command line, once. Read the password from
   standard input so it doesn't show up in the process list or your shell history:

   ```sh
   printf '%s\n' "$OWNER_PASSWORD" | keepnet-hub user set-password --username alice --password-stdin
   ```

   (With Compose, use `docker compose run --rm -T keepnet-hub user set-password
   --username alice --password-stdin` before the first start, or `docker compose
   exec -T keepnet-hub keepnet-hub user set-password ...` on a running hub. The
   password has to be at least 10 characters.)
2. **Make one join token per agent.** Each token works once, so make a new one for
   each machine. Give it the node's name, or leave `--name` out to name the node
   after the machine's hostname:

   ```sh
   # With Docker Compose, in the folder with your compose file:
   docker compose exec keepnet-hub keepnet-hub node join-token --name node-a

   # Without Docker, as the hub's own user, with the hub's config:
   sudo -u keepnet keepnet-hub node join-token --config /etc/keepnet/hub.toml --name node-a
   ```

   The token, `kjt_...`, is the only thing printed to standard output, so a script
   can capture it (`TOKEN=$(...)`); messages go to standard error. It's valid for
   an hour unless you pass `--expires-in` (`30m`, `2h`, `1d`, up to `7d`). Use
   `--reenroll <node-id>` instead of `--name` to give an existing node a new
   credential (find its id with `node list`).
3. **Join on the machine** with that token, as in [Enroll agents](#enroll-agents):

   ```sh
   keepnet-agent join https://hub.example.lan --token "$TOKEN"
   keepnet-agent install
   ```

   Treat the token like a password until it's used: anyone who gets it first can
   enroll their machine as that node.
4. **Check it:**

   ```sh
   docker compose exec keepnet-hub keepnet-hub node list
   sudo -u keepnet keepnet-hub node list --config /etc/keepnet/hub.toml --json
   ```

   Each node shows `online` once its agent has connected. The status comes from
   the hub's database (seen in the last 150 seconds), so it also works while the
   hub is stopped.

Run these commands as the user the hub runs as (`docker compose exec` already
does; without Docker, use `sudo -u keepnet` as above). They open the same
database files as the hub, and running them as root would leave root-owned files
in the data folder that the hub then can't write. The commands work whether or
not the hub is running. Everything they do shows up on the Activity page as done
by `cli`.

## Enroll agents

For each machine:

1. **Download the agent binary** for its platform from the release page, along
   with `SHA256SUMS`, and check it:

   ```sh
   sha256sum -c SHA256SUMS --ignore-missing      # Linux
   shasum -a 256 -c SHA256SUMS --ignore-missing  # macOS
   ```

   On Windows, `Get-FileHash .\keepnet-agent-<version>-windows-x86_64.exe` and
   compare it with the line in `SHA256SUMS`. Put the binary somewhere permanent,
   rename it to `keepnet-agent` (`keepnet-agent.exe` on Windows) and make it
   executable on Unix (`chmod +x`). Good places:

   | Install | Put the binary in |
   | --- | --- |
   | Linux or macOS, as your own user | `~/.local/bin/keepnet-agent` (`mkdir -p ~/.local/bin` first) |
   | Linux system unit running as another user | `/usr/local/bin/keepnet-agent` |
   | Windows startup task | `%LOCALAPPDATA%\keepnet\keepnet-agent.exe` |
   | Windows service | `C:\Program Files\keepnet\keepnet-agent.exe` |

   The service you install in step 3 runs the binary from where it is, so the
   account the agent runs as must be able to read it: a service account can't
   read the profile folder of the administrator who installed it, and a Linux
   system unit's `--user` can't read a binary in someone else's home folder.
   That's why those two rows are folders every account can read. `install`
   warns if the binary sits in a temporary-looking place such as `/tmp` or a
   Downloads folder. The names of the files for each platform are in
   [Requirements](#requirements).
2. **Join the hub** with the command from the admin page:

   ```sh
   keepnet-agent join https://hub.example.lan --token kjt_...
   ```

   Add `--ca-cert /path/to/ca.pem` if the hub uses a private CA. This writes the
   agent's config file with owner-only permissions (the default locations are in
   [configuration.md](configuration.md#agent)).
3. **Install it as a service** so it starts on its own:

   ```sh
   keepnet-agent install
   ```

   It needs the config file from step 2, so join first. Add `--dry-run` to see
   exactly which files it would write and which commands it would run, without
   changing anything. If you used `--config <path>` (or `KEEPNET_AGENT_CONFIG`) to
   put the config somewhere else, pass the same to `install`. It's safe to run
   again: it stops the running agent, rewrites the service definition and starts
   the agent again. To move to a new version, use `keepnet-agent upgrade`
   instead ([Upgrading](#upgrading)). The sections below say what `install` does
   on each OS.
4. **Check it:**

   ```sh
   keepnet-agent doctor
   ```

   It checks the config, file permissions, the hub connection and certificate,
   whether the agent is running and connected, and the OS-specific traps, and
   prints a fix for each problem ([Troubleshooting](#troubleshooting)). The node
   should show as online in the web UI within a few seconds.

To try the agent without installing anything, run `keepnet-agent run` in a
terminal.

### Linux desktops and servers

`keepnet-agent install` sets up a **systemd user unit**
(`~/.config/systemd/user/keepnet-agent.service`) for the current user, runs
`systemctl --user enable` and then `restart` on it (so running `install` again
after an upgrade restarts the agent on the new binary). A user unit runs only
while that user is logged in unless
*lingering* is on, so on a machine you don't log in to (a server, a Raspberry
Pi), enable it once:

```sh
sudo loginctl enable-linger alice
```

Alternatively, install a **system unit**
(`/etc/systemd/system/keepnet-agent.service`) that starts at boot and runs as an
unprivileged user. Run it as root and name the user:

```sh
sudo keepnet-agent install --system --user alice
```

Enroll as that user first (run `join` as `alice`), because the unit uses
`alice`'s config. If you leave `--user` out, it runs as the user who ran `sudo`.
`install` refuses a config file owned by anyone other than that user (the file is
private to its owner, so the service couldn't read it); the fix is to run `join`
as that user, or to `chown -R alice` the config folder, as the message says. The
binary must be readable by that user too, so install it in `/usr/local/bin`
rather than in another user's home folder. Like the user unit, a system unit is
enabled and then restarted, so running `install` again picks up a new binary.
Uninstall with `keepnet-agent uninstall` for a user unit and
`sudo keepnet-agent uninstall --system --user alice` for a system unit. Both keep
the config file.

`install` refuses to set up an agent that runs as root unless you pass
`--allow-root`; see [Protecting your data](#protecting-your-data) for why you
shouldn't. A unit installed by `install` runs
`keepnet-agent run --config <your config>` with `Restart=always`.

**Watch limits.** On Linux each watched folder uses one inotify watch, and the
kernel default can be low for big trees. `doctor` reports the limit. If it (or the
admin page) says the kernel's limit was reached, raise it:

```sh
echo 'fs.inotify.max_user_watches = 524288' | sudo tee /etc/sysctl.d/90-keepnet.conf
sudo sysctl --system
```

`doctor` prints this command with a value sized for your folders, always higher
than the current limit, and only when the kernel limit is what was hit. When the
agent's own cap was hit instead, it tells you to raise `max_watches` under
`[index]` in the agent's config. Folders that can't be watched are rescanned on a
schedule, so nothing is lost, only delayed.

**Raspberry Pi and other aarch64 machines.** Use the `linux-aarch64` build, which is
the same static binary family as x86_64, on 64-bit Raspberry Pi OS or any
64-bit ARM Linux. Everything above applies. Check with `uname -m` (it prints
`aarch64`). A hosted VPS or a machine in another location works the same way as
long as it can reach the hub's HTTPS URL, which in practice means joining it to
the same VPN. Make sure `public_url` is a name that resolves on that VPN, and
that the agent trusts its certificate.

### macOS

`keepnet-agent install` writes a **LaunchAgent**
(`~/Library/LaunchAgents/keepnet.agent.plist`, label `keepnet.agent`) and loads
it, so the agent starts at login and restarts if it stops. Run it as your normal
user, not with `sudo`: the agent has to run in your login session to use your
Full Disk Access grant. Its log is `~/Library/Logs/keepnet-agent.log`.
`keepnet-agent uninstall` unloads and removes it, and the launcher below.

**The launcher.** The LaunchAgent doesn't run `keepnet-agent` directly. `install`
copies the binary once to
`~/Library/Application Support/keepnet/keepnet-agent-launcher`, and the
LaunchAgent runs that copy, which starts the real agent as its child and passes
on stop signals. macOS ties a Full Disk Access grant to the exact program it was
given to, and it counts what a child process opens against the program that
launchd started. So the grant belongs to the launcher, and replacing
`keepnet-agent` on an upgrade keeps it. `install` and `upgrade` replace the
launcher only when a new release changes the launcher itself (it has its own
version number), and only then does Full Disk Access have to be granted again.
They say so when they do, and `doctor` warns when the installed launcher is
older than the one the agent ships.

**Where the binary lives.** The steps below use `~/.local/bin/keepnet-agent`,
a place your user can write to without `sudo`, so use the same path throughout
(Gatekeeper, `install`):

```sh
mkdir -p ~/.local/bin
mv ~/Downloads/keepnet-agent-<version>-macos-aarch64 ~/.local/bin/keepnet-agent
chmod +x ~/.local/bin/keepnet-agent
```

`~/.local/bin` isn't on macOS's default `PATH`, so run it as
`~/.local/bin/keepnet-agent ...` (or add the folder to your `PATH`). The
LaunchAgent records the full path, so it doesn't depend on `PATH`.

**Gatekeeper.** A binary you downloaded in a browser carries a quarantine flag
that makes macOS refuse to run it. Clear it before the first run:

```sh
xattr -d com.apple.quarantine ~/.local/bin/keepnet-agent
```

(A binary downloaded with `curl` has no flag.)

**Full Disk Access.** macOS asks the person at the screen before a program may
open Desktop, Documents, Downloads, iCloud Drive, file-provider folders (Dropbox,
OneDrive and the like), other apps' data (`~/Library/Containers`, Mail, Messages,
Safari, ...), and network or removable volumes under `/Volumes`. The agent runs in the background with nobody
to answer, so **until Full Disk Access is granted it doesn't open those places at
all**: it never makes macOS pop up a question. They are left out of the index
(you still see the folders themselves in a listing of your home folder), and
opening one in Keepnet fails with a message that says to grant the access. To
grant it:

1. Open **System Settings → Privacy & Security → Full Disk Access** (from a
   terminal:
   `open "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles"`).
2. Click **+**, press Cmd+Shift+G in the file picker, paste the launcher's path,
   `~/Library/Application Support/keepnet/keepnet-agent-launcher`
   (`keepnet-agent install` prints it), and click **Open**.
3. Make sure the switch next to `keepnet-agent-launcher` is on.

You don't need to restart the agent: it looks again every minute, and once the
grant is there it indexes those folders and opens them on request. (If it still
hasn't noticed after a few minutes, `launchctl kickstart -k gui/$(id -u)/keepnet.agent`
restarts it.) Taking the grant away again works the same way: within a minute
the agent stops touching those places and clears them from the index.
`install` never opens System Settings itself, since it often runs over SSH; it
only prints these steps.

Grant it to the launcher, not to `~/.local/bin/keepnet-agent`: upgrades replace
the agent binary but keep the launcher, so the grant stays. An install from
before the launcher existed ran the agent directly and lost the grant at every
upgrade. Moving it to the launcher takes one more grant: run
`keepnet-agent upgrade` (or `install`), grant Full Disk Access to the launcher
as above, and remove the old `keepnet-agent` entry from the list.
`keepnet-agent doctor` reports the old setup as `fda_holder`.

Signing with a Developer ID certificate and notarizing the binary would make the
grant follow the publisher instead of the file, with no launcher. That needs a
paid Apple Developer account, so the releases don't do it yet.

`keepnet-agent doctor` reports Full Disk Access as `full_disk_access`. The
running agent checks every minute by trying to open a few places that only Full
Disk Access can open (the system privacy database, `~/Library/Safari`,
`~/Library/Mail`, `~/Library/Messages`; macOS refuses those silently and never
asks) and writes the answer where `doctor` reads it, because a `doctor` run from
Terminal would otherwise report Terminal's own grant instead of the agent's.
`fda_holder` checks that the grant holder and the running agent line up: the
LaunchAgent runs the launcher, the launcher is current, and the running agent is
the launcher's child.

### Windows

`keepnet-agent install`, run in a normal (non-elevated) PowerShell or Command
Prompt, registers a **startup task** named "Keepnet Agent" that starts the agent
when you sign in and restarts it if it stops. The task has no console window and
runs with standard (non-elevated) rights even if you ran `install` as
Administrator. The agent's log is `%LOCALAPPDATA%\keepnet\agent.log` (it's
rotated to `agent.log.old` when it passes 10 MB at a start). `install` writes the
task definition to `%LOCALAPPDATA%\keepnet\keepnet-agent-task.xml`, and
`keepnet-agent uninstall` removes both the task and that file.

The config file is `%APPDATA%\keepnet\agent.toml`. It and its folder are created
with an access list that grants only your account, so other users on the machine
can't read the credential, and `doctor` flags it if that changes.

**Service mode.** For a machine where nobody logs in, install a Windows service
instead. You need:

- a dedicated, unprivileged local account (a normal user; call it `keepnet-agent`
  here) that has read access, and write access if you want changes, to the
  folders you want to share. `install` refuses LocalSystem and administrator
  accounts unless you pass `--allow-root`.
- the binary in a folder every account can read, such as
  `C:\Program Files\keepnet\keepnet-agent.exe`. Don't leave it in an
  administrator's `%LOCALAPPDATA%` or Downloads folder: the service account can't
  read another user's profile, so the service would fail to start.
- the config file's full path, in a folder named `keepnet` that holds only the
  agent's files. `install` can't pick the path for you; outside any user profile
  is simplest, for example `C:\ProgramData\keepnet\agent.toml`.

Enroll first so the config file exists. Run `join` from an Administrator prompt
(or as the service account) with the same `--config` path:

```powershell
keepnet-agent --config C:\ProgramData\keepnet\agent.toml join https://hub.example.lan --token kjt_...
```

Then, from an **Administrator** prompt:

```powershell
& "C:\Program Files\keepnet\keepnet-agent.exe" --config C:\ProgramData\keepnet\agent.toml install --service --service-account .\keepnet-agent
```

`join` leaves the config folder private to whoever ran it, so `install` hands the
whole folder (call it *C*) to the service account. With `A` for the service
account and `I` for the account running `install`, it runs, in this order:

1. `sc.exe stop keepnet-agent`, only when the service already exists (a failure
   is ignored).
2. `icacls.exe C /grant:r "A:(OI)(CI)F" "*S-1-5-32-544:(OI)(CI)F" /T`: full
   control for `A` and for the Administrators group (so a later `install` from an
   Administrator prompt can still reach the folder).
3. `icacls.exe C /remove:g I /T`, only when `A` and `I` differ: `I` loses its
   own access entry, so the credential stays private to `A` (and administrators).
4. `sc.exe create keepnet-agent binPath= "<binary> service --config <config> --log-file C\agent.log" start= auto obj= A DisplayName= "Keepnet Agent"`.
   If the service already exists, `sc.exe config` with the same arguments
   instead.
5. `sc.exe description ...` and
   `sc.exe failure keepnet-agent reset= 86400 actions= restart/5000/restart/5000/restart/60000`
   (restart after 5 seconds, twice, then after 60 seconds).

Add `--dry-run` to see the exact commands first.

Because the folder is handed over whole, `install` refuses a config whose folder
isn't named `keepnet` (a profile folder, a drive or share root, or any other
shared folder would otherwise be handed over too).

The service, named `keepnet-agent` (display name "Keepnet Agent"), starts
automatically at boot and restarts on failure, but `install` doesn't start it:
Windows needs the account's password, and `install` never takes one on a command
line. Open `services.msc`, double-click **Keepnet Agent**, go to the **Log On**
tab, enter the account's password and apply it (that also grants the account the
right to log on as a service), then start the service from there or with
`sc.exe start keepnet-agent`. The log is `agent.log` in the config file's folder.

To upgrade, run the new binary with `upgrade --service` from an Administrator
prompt (see [Upgrading](#upgrading)): it stops the service, waits for the agent
to exit, puts the new binary in place of the one the service runs and starts the
service again. It doesn't reconfigure the service, so the stored password stays.
(Running `install --service` again also works, but reconfiguring clears the
password, so you'd enter it again in **Log On**.) Remove the service with
`keepnet-agent uninstall --service` (from an Administrator prompt).

Run `keepnet-agent doctor` as the service account, not as yourself: once `install`
has run, only that account (and administrators) can read the config. For example:

```powershell
runas /user:.\keepnet-agent "\"C:\Program Files\keepnet\keepnet-agent.exe\" doctor --config \"C:\ProgramData\keepnet\agent.toml\""
```

If Windows SmartScreen warns about a downloaded binary, choose **More info → Run
anyway**, or unblock it first with `Unblock-File .\keepnet-agent.exe`.

### Storage appliances and other container hosts

TrueNAS SCALE (custom apps), Unraid, Synology Container Manager and most similar
systems run containers but don't let you install a service on the host. For
those, use the **agent image**, a tiny static image that contains only the agent.
It sees only the folders you mount into it.

The settings, in the order you'll want to think about them:

- **Image and command.** The image's entrypoint is `/keepnet-agent` and its
  default command is `run`. Each release publishes it as
  `ghcr.io/<owner>/<repo>/agent:<version>` (x86_64 and aarch64), or you can build
  it from a checkout with
  `docker build -f deploy/agent/Dockerfile -t keepnet-agent .`.
- **Which user.** The agent sees files as the user the container runs as, so
  pick the uid and gid that own (or can read) the data, and add any supplementary
  groups that grant access. In Docker and Compose that's `user: "1000:1000"` and
  `group_add: ["545"]` (numbers, not names: the image has no `/etc/passwd` or
  `/etc/group` to translate them). Look
  the ids up on the host with `id <username>` and `getent group <name>`. Prefer a
  normal user over `0:0`. Most platforms have a "user and group" setting for an
  app, plus a field for extra groups; if yours can't add supplementary groups, put
  the data behind a group that the container's main group already has.
- **Which folders.** Mount only what you want to reach, under `/data/<name>`:
  `/mnt/pool/photos:/data/photos`. Add `:ro` to a mount to make it read-only at the
  operating system level, the strongest form of protection. To have the agent
  itself refuse writes under a path (also useful where you can't set `:ro`), list
  it in `KEEPNET_READ_ONLY_PATHS`, with `:` between paths: `/data/backup`.
- **What gets indexed.** By default the agent indexes everything it can see, which
  includes the container's own folders. Set `KEEPNET_INDEX_ROOTS=/data` (the same
  list syntax) so the index covers only your mounts.
- **The config volume.** Mount a volume or a host folder at `/config`. The agent
  keeps its config, with its credential, and its status file in
  `/config/keepnet/`. It makes that folder private to the container user. A named
  volume works for any uid; for a host folder (a bind mount, or an app's
  "storage" or "host path" entry) the folder must be owned by the uid the
  container runs as. If you lose this volume the agent has to be enrolled again.
- **Enrollment on first start.** Set `KEEPNET_HUB_URL` (for example
  `https://hub.example.lan`) and `KEEPNET_JOIN_TOKEN` (the token from **Admin →
  Add a node**). If there is no config yet, the agent enrolls itself at start,
  writes `/config/keepnet/agent.toml` and carries on. Once the config exists,
  these two variables are ignored (the log says so) and the agent never enrolls
  again by itself, so remove `KEEPNET_JOIN_TOKEN` after the first start; the
  token is single-use and expires in an hour anyway. If you
  need to re-enroll, delete the config file and start the container with a fresh
  token.
- **Private CA.** Mount the CA certificate (for example `/certs/ca.pem`) and set
  `KEEPNET_CA_CERT=/certs/ca.pem`. It's passed to enrollment and kept in the
  agent's config, so the file must stay mounted.
- **Logs and health.** `docker logs <container>` shows the log. The image has a
  health check (`keepnet-agent healthcheck`) that reads the agent's status file:
  the container is healthy while the agent is connected or reconnecting, and
  unhealthy if it has stopped, was rejected by the hub, or has been unable to
  connect for more than five minutes. The image has no shell; to run `doctor`
  inside it, use `docker exec <container> /keepnet-agent doctor`.

A Compose example, [`deploy/compose.agent.example.yaml`](../deploy/compose.agent.example.yaml),
puts it together, including a read-only root filesystem, dropped capabilities and
`no-new-privileges`; the essentials:

```yaml
services:
  keepnet-agent:
    image: ghcr.io/<owner>/<repo>/agent:<version>   # or an image you built
    restart: unless-stopped
    user: "1000:1000"                  # the uid:gid that owns the data
    group_add: ["545"]                 # supplementary groups that grant access
    environment:
      KEEPNET_HUB_URL: https://hub.example.lan
      KEEPNET_JOIN_TOKEN: kjt_...      # first start only; remove after it has enrolled
      KEEPNET_INDEX_ROOTS: /data
      KEEPNET_READ_ONLY_PATHS: /data/backup
      # KEEPNET_CA_CERT: /certs/ca.pem
    volumes:
      - keepnet-agent-config:/config
      - /srv/data/photos:/data/photos
      - /srv/data/backup:/data/backup:ro
      # - /srv/keepnet/certs/ca.pem:/certs/ca.pem:ro
volumes:
  keepnet-agent-config:
```

**Setting this up in an appliance's own UI.** Every platform labels things a
little differently, so look for these:

- *The image:* a "custom app", "container" or "image" field that takes the
  registry path and a tag.
- *The user:* a "run as user" and group (or "user ID" and "group ID") field, in
  the container or security settings. Supplementary groups may be a separate
  field, often called "additional groups". If the platform runs the container as
  root by default, change it.
- *Environment variables:* a list of name and value pairs, in the container or
  environment settings. Enter each `KEEPNET_*` variable there.
- *Folders:* a "storage", "volume" or "host path" section. Each entry maps a
  folder on the appliance (host path) to a path in the container
  (`/data/<name>`), usually with a read-only checkbox. Add one entry for `/config`
  too.
- *Network:* the container needs ordinary outgoing access to the hub, no
  published ports, and it doesn't need host networking.

Whatever the platform, the result must match the Compose file: the image, one
user, the environment variables, the `/config` storage and one `/data/<name>`
storage per folder.

**If the first start fails on the config folder.** Before the agent spends the
join token it checks that it can use `/config/keepnet`, and it stops with a
message instead of enrolling when it can't:

- `cannot write to the config folder /config/keepnet: ... Nothing was enrolled and
  the join token is unused.` The folder isn't writable by the container's uid
  (typically a host folder owned by someone else). Your token is still good, so
  fix the owner and start again: `chown -R 1000:1000 /srv/keepnet/agent-config`
  (use the uid and gid from `user:`; a named volume needs nothing).
- `cannot look for the config file /config/keepnet/agent.toml: ... The config
  folder belongs to another user.` The folder holds a config that this uid can't
  even look at, so the agent can't tell "already enrolled" from "not enrolled
  yet", and doesn't guess (that could spend a token on a node that's already
  enrolled). Run the container as the uid that owns the folder, or `chown` the
  folder or volume to that uid.

Neither message means the credential or the token is bad.

## Protecting your data

**Whoever controls the hub can read and write everything the agents' users can.
To limit that, run agents as unprivileged users, mark irreplaceable paths
read-only in the agent config, and keep the hub off the public internet.**

In practice:

- **Run each agent as an ordinary user,** not root or Administrator. Keepnet
  shows exactly what that user can see. A personal laptop's agent running as you
  sees your files; one running as a dedicated account sees only what you give
  that account. `install` refuses to set up an agent that would run as root or
  Administrator (without `--allow-root`), and `doctor` warns about one.
- **Mark irreplaceable data read-only** with `read_only_paths` in the agent's
  config file, or `KEEPNET_READ_ONLY_PATHS` (a list separated like `PATH`: `:`
  on Linux and macOS, `;` on Windows; the two are combined, and the variable can
  only add protection):

  ```toml
  read_only_paths = ["/srv/data/backup", "/srv/data/photos/originals"]
  ```

  The agent refuses to write, rename, move or delete anything under those paths
  itself, so a compromised hub can't change them. For containers, a `:ro` mount
  adds an operating-system guarantee on top.
- **Keep the hub private.** Run it on a LAN or a VPN. The login is hardened
  (Argon2id, rate limiting, `Secure` and `SameSite=Strict` cookies, CSRF
  protection) but an internet-facing deployment isn't a supported setup.
- **Protect the hub's data and each agent's config file.** An agent's credential
  lets whoever has it connect as that node. Config files are created owner-only;
  `doctor` checks that they still are. Revoke a leaked credential in **Admin**.

[security.md](security.md) describes the model in more detail.

## Backups, upgrades and uninstalling

### Backups

Keepnet has no files of its own to protect: your files stay where they are, so
back them up the way you do now. What's worth backing up is the hub's data
directory:

| Path | What | Back up? |
| --- | --- | --- |
| `keepnet.db` | the owner account, nodes and their credentials, settings, audit log | **yes** |
| `index.db` | the file index (search and offline browsing) | no; agents send it again |
| `previews/` | the preview cache | no; rebuilt on demand |

`keepnet.db` is a SQLite database in WAL mode, so next to it there may be
`keepnet.db-wal` and `keepnet.db-shm` files that hold recent changes. Copying
just `keepnet.db` while the hub runs, or without those files, can lose recent
changes or give you an inconsistent copy. The safe way is to **stop the hub, copy
`keepnet.db*` (every file whose name starts with `keepnet.db`, whichever of
`-wal` and `-shm` exist), and start it again.**

For a binary install with the data directory at `/var/lib/keepnet`:

```sh
sudo systemctl stop keepnet-hub
sudo sh -c 'cp -p /var/lib/keepnet/keepnet.db* /backups/'
sudo systemctl start keepnet-hub
```

For Docker Compose with a named volume, stop the hub, tar the files out through
a throwaway container, and start it again. Compose prefixes the volume's name
with the project's, so ask Docker for the real name instead of guessing it:

```sh
docker compose stop keepnet-hub
vol=$(docker inspect -f '{{range .Mounts}}{{if eq .Destination "/data"}}{{.Name}}{{end}}{{end}}' \
  "$(docker compose ps -aq keepnet-hub)")
docker run --rm -v "$vol":/data:ro -v "$PWD":/backup alpine \
  sh -c 'cd /data && tar czf /backup/keepnet-data.tgz keepnet.db*'
docker compose start keepnet-hub
```

The `keepnet.db*` pattern matches `keepnet.db` and its `-wal` and `-shm` files
if they exist, and leaves out `index.db` and `previews/`. For a bind mount, stop
the hub and copy `keepnet.db*` from the host folder. To restore, stop the hub,
put the files back in an empty data folder, make them owned by uid 10001 for the
container (or by the `keepnet` user for the unit), and start it. (`sqlite3`
isn't in the hub image. If you have it on the host of a binary install, `sqlite3
/var/lib/keepnet/keepnet.db ".backup '/backups/keepnet.db'"` also makes a consistent copy
while the hub runs.)

Each agent's config file (`agent.toml`) holds its credential. You don't need to
back it up (an agent that lost its config enrolls again from a new join command),
but if you copy configs around, keep them private.

### Stopping the hub

On `SIGTERM` or Ctrl+C the hub stops taking requests, lets the file changes that are
already running finish (trash, restore, delete forever, uploads, and the last steps
of a copy or move between nodes), then closes the node connections. It waits at most
`shutdown_grace_secs` (30 s by default) for that, so a stop can take about 35 s.
Copies and moves between nodes that are only part way through stop at a file
boundary and resume when the hub is back.

systemd waits 90 s by default, which is enough. Docker waits only 10 s before it
kills the container, so set `stop_grace_period: 40s` in Compose (as in the example
above) or `docker stop --time 40`.

### Upgrading

- **The hub:** pull or build the new image and recreate the container, or replace
  the binary and restart the service. The hub upgrades its database itself
  and logs each change it makes at startup (`applied database migration
  0007_audit_dest (schema version 6 -> 7)`, with how long it took), or one
  line saying `database schema is current` when there is nothing to do.
- **Agents:** download the new binary and run its `upgrade` command. It finds
  the existing install, puts itself in place of the installed binary and
  restarts the agent on it. (On Windows, which can't replace a running program,
  it stops the agent and waits for it to exit first.) The config
  file stays as it is. Add `--dry-run` to see each step first.

  - **Linux:** `chmod +x keepnet-agent-<version>-linux-x86_64 && ./keepnet-agent-<version>-linux-x86_64 upgrade`
    (for a system unit, `sudo ./keepnet-agent-<version>-linux-x86_64 upgrade`; it keeps
    the user the unit runs as).
  - **macOS:** `chmod +x ~/Downloads/keepnet-agent-<version>-macos-aarch64`, then
    `xattr -d com.apple.quarantine ~/Downloads/keepnet-agent-<version>-macos-aarch64`
    if you downloaded it in a browser, then
    `~/Downloads/keepnet-agent-<version>-macos-aarch64 upgrade`. Full Disk Access
    stays granted (it belongs to the [launcher](#macos)); if a release changes
    the launcher, `upgrade` says so and you grant it once more.
  - **Windows (startup task):** in a normal PowerShell,
    `.\keepnet-agent-<version>-windows-x86_64.exe upgrade`. Windows can't
    overwrite a running program, so it ends the task, stops every agent the task
    started, moves the old binary aside to `keepnet-agent.exe.old` (deleted on
    the next upgrade) and puts the new one in its place.
  - **Windows (service):** the same from an Administrator prompt with
    `upgrade --service`. The service keeps its stored password.

  The binary you run can stay in your downloads folder: the installed copy is
  what keeps running. Restarting without a new binary is
  `systemctl --user restart keepnet-agent` (`systemctl restart keepnet-agent` for
  a system unit), `launchctl kickstart -k gui/$(id -u)/keepnet.agent`, or
  `keepnet-agent install` again. For a container, pull the new image and
  recreate it.
- **Compatibility:** the hub accepts agents whose protocol version is between its
  minimum supported version and its own. An agent outside that range is refused
  and its status says *incompatible* (`doctor` reports it as `agent_status`);
  update the older side. Upgrade the hub first, then the agents.
  `keepnet-agent version` prints the agent's version and protocol version.

### Uninstalling

On each machine, `keepnet-agent uninstall` stops the agent and removes its
startup entry (`--system --user <name>` for a Linux system unit, `--service` for a
Windows service; add `--dry-run` to see what it would do). It leaves the agent's
config folder alone, so delete that too: the whole folder, not just `agent.toml`,
which also holds `index-state.json` and `agent-status.json`. The default folders
are in [configuration.md](configuration.md#agent) (`~/.config/keepnet` on Linux,
`~/Library/Application Support/keepnet` on macOS, `%APPDATA%\keepnet` on Windows;
for a Windows service, the folder you gave with `--config`, which also holds
`agent.log`). Logs live elsewhere in two cases: `~/Library/Logs/keepnet-agent.log`
on macOS and `%LOCALAPPDATA%\keepnet\agent.log` for a Windows startup task.
Then delete the binary. In a container, remove the container and its `/config`
volume. Delete the node in **Admin** if you don't want it listed.

Nothing on your disks changes apart from `.keepnet-trash` folders, which hold
deleted items until they're purged. Delete them yourself if you want the space
back.

To remove the hub, stop and remove the container and delete its volume
(`docker compose down -v`), or stop the service and delete its data directory.

## Troubleshooting

Start on the machine with the problem:

```sh
keepnet-agent doctor
```

It prints one line per check, tagged `[ ok ]`, `[warn]`, `[FAIL]` or `[skip]`,
with a `Fix:` line under anything wrong that gives the exact command or setting.
`--json` prints the same report as JSON, and `--timeout <secs>` changes the time
limit for each network step (10 by default). It exits with 1 if any check
failed; warnings don't change the exit code. The network checks run in order
(`hub_dns`, `hub_tcp`, `hub_tls`, `hub_auth`) and each builds on the one before,
so after a failure the rest are skipped: fix the first one first. The check ids
are stable:

| Check | What it looks at | Common fixes |
| --- | --- | --- |
| `config` | the config file exists and parses | run `keepnet-agent join` (or pass `--config` to name the file) |
| `config_permissions` | the config file is readable only by its owner, and so is its folder when the folder is named `keepnet` (the default layout and the container's) | run the `chmod`, `chown` or `icacls` command it prints |
| `user` | the agent isn't running as root or Administrator (a warning if it is). It looks at the running agent's own process (its uid on Linux and macOS, its process token on Windows: the user, the integrity level and whether it is elevated), so running `doctor` from an elevated terminal doesn't matter while the agent itself is an ordinary user. When no agent is running, or it can't be queried (for example a service under another account and `doctor` not elevated), it says so and describes `doctor`'s own user instead | install and run it as an ordinary user |
| `read_only_paths` | the read-only paths in the config exist | correct a typo, since a path that doesn't exist protects nothing |
| `hub_dns` | the hub's name resolves | fix DNS or the VPN, or the URL in the config |
| `hub_tcp` | a connection to the hub's port opens | firewall, wrong port, hub down, VPN not up |
| `hub_tls` | the hub's certificate is trusted and covers the name | install the hub's CA or re-join with `--ca-cert`; check the certificate's name and dates, and this machine's clock |
| `hub_auth` | the hub accepts the agent's credential, over a real WebSocket upgrade | re-enroll if the node was revoked; a 404 or a missing upgrade means a reverse proxy isn't forwarding `/api/agent/v1/connect` or isn't passing WebSockets |
| `agent_status` | the running agent is connected (it reads the status file). An agent that shut down on purpose, or whose status file has gone stale, reads as not running | start or restart it and read its log; *rejected* means re-enroll (Admin → Add a node, then `keepnet-agent join` again); *incompatible* means update the agent or the hub |
| `inotify` (Linux) | whether every folder the agent needs has a live watch | when the kernel's limit was hit, raise `fs.inotify.max_user_watches` (to the higher value it prints); when the agent's own cap was hit, raise `max_watches` under `[index]`; otherwise it points at network mounts and file systems that can't report changes. Folders the agent's user may not read (such as `/root`) have nothing to watch and are not counted |
| `full_disk_access` (macOS) | whether the running agent has Full Disk Access. Without it the agent skips protected folders (Desktop, Documents, Downloads, iCloud Drive, other apps' data, network volumes) without asking, and browsing one says to grant it | grant Full Disk Access to the launcher (`~/Library/Application Support/keepnet/keepnet-agent-launcher`); the running agent notices within about a minute, with no restart needed |
| `fda_holder` (macOS) | the Full Disk Access holder and the running agent line up: the LaunchAgent runs the [launcher](#macos), the launcher is the version this agent ships, and the running agent is the launcher's child | run `keepnet-agent install` (or `upgrade`) to move an older install to the launcher, then grant Full Disk Access to the launcher once; restart the agent if it still runs outside the launcher |
| `startup` | the agent starts by itself: the systemd unit is enabled and active (Linux, user or system unit), the LaunchAgent is loaded, enabled and running (macOS), or the startup task or the service is installed (Windows). A Linux user unit without lingering gets a warning, since it stops when you log out. Skipped in a container and on Linux without systemd | run `keepnet-agent install`, or the `systemctl` or `launchctl` command it prints |

The credential check opens the same WebSocket the agent does and closes it
without sending the agent's greeting, so the hub never registers a second
connection, and running `doctor` doesn't disconnect a running agent. Certificate
validation is always on.

### Logs

| Where | How to read it |
| --- | --- |
| Linux user unit | `journalctl --user -u keepnet-agent -f` |
| Linux system unit | `journalctl -u keepnet-agent -f` |
| macOS | `tail -f ~/Library/Logs/keepnet-agent.log` |
| Windows | `Get-Content $env:LOCALAPPDATA\keepnet\agent.log -Wait` |
| Container (agent or hub) | `docker logs -f <container>` |
| Hub on systemd | `journalctl -u keepnet-hub -f` |

Set `RUST_LOG=debug` in the service's or container's environment for more
detail; the default is `info`.

### Common problems

- **Login works, then you're sent back to the login page.** The browser isn't
  keeping the `Secure` session cookie because you're on plain HTTP. Open the hub
  over HTTPS (see [HTTPS](#https)) and make sure `public_url` is the same
  `https://` address.
- **The hub refuses to start with a TLS message.** With `[tls]` set,
  `public_url` must start with `https://`, and both `cert` and `key` must exist
  and be readable by the hub's user.
- **The node never comes online, or `doctor` says the credential was rejected.**
  The node was deleted or its credential revoked. Create a new join command for
  it in **Admin** and run `keepnet-agent join` again, then restart the agent.
- **The agent connects and drops every few seconds behind a reverse proxy.** The
  proxy isn't passing WebSocket upgrades or has a short idle timeout. Add the
  upgrade headers and long timeouts from [Option A](#option-a-a-reverse-proxy).
- **Uploads or downloads stop partway.** The proxy is buffering or has a body size
  or timeout limit. Turn off buffering and raise the limits as shown above.
- **Everyone appears to be one client, or you're rate-limited as a group.** The hub
  sees the proxy's address. Set `trust_forwarded_for` and have the proxy send
  `X-Forwarded-For`. (Only with a proxy in front; with the hub's own TLS leave it
  off.)
- **`certificate verify failed` or `unknown issuer`.** The certificate comes from a
  CA this machine doesn't trust. Install the CA certificate in the machine's trust
  store, or re-join with `--ca-cert`. Check the certificate also lists the exact
  name from `public_url` and hasn't expired.
- **Some folders aren't live-updating (Linux).** The inotify watch limit; see
  [Linux](#linux-desktops-and-servers).
- **Desktop, Documents, Downloads, iCloud Drive or a network volume are missing
  from the index, or opening one says "Full Disk Access isn't granted" (macOS).**
  Full Disk Access isn't granted to the launcher the LaunchAgent runs, so the
  agent keeps away from those places on purpose. Grant it (see [macOS](#macos));
  the agent notices within a minute and no restart is needed.
- **Two agents replace each other's connection every few seconds (Windows).**
  An agent from before an upgrade is still running. Versions before `upgrade`
  existed ended only the task's console host, not the agent. Run
  `keepnet-agent upgrade` (or `install`) again: it stops every agent the task
  runs before starting the new one.
- **The agent doesn't start after you log out (Linux).** A user unit stops with
  the last session unless lingering is on: `sudo loginctl enable-linger <user>`.
- **Nothing starts on Windows.** Check `%LOCALAPPDATA%\keepnet\agent.log`
  (`agent.log` in the config's folder for a service), then run
  `keepnet-agent doctor`. For a service, make sure its Log On password is set
  (reinstalling clears it) and that the account can read the binary, the config
  folder and the folders you want to share; run `doctor` as that account.
- **A Linux system unit fails to start, or `install` refuses the config.** The
  unit's `--user` can't read the config (it must be owned by that user) or the
  binary (keep it in `/usr/local/bin`, not in another user's home folder).
- **A container's agent can't see or write a folder.** The container's uid and
  groups don't have access on the host. Compare `id` for the user you chose with
  the folder's owner and mode, and add a supplementary group if needed. Remember
  that `:ro` and `KEEPNET_READ_ONLY_PATHS` deliberately refuse writes.
- **A new container exits at first start with `cannot write to the config folder`
  or `cannot look for the config file`.** The `/config` folder isn't owned by the
  container's uid. The join token wasn't spent; see
  [the fix](#storage-appliances-and-other-container-hosts) under *If the first
  start fails on the config folder*.
