# Configuration

## Hub

The hub reads a TOML file (`keepnet-hub serve --config hub.toml`, or the path in
`KEEPNET_CONFIG`). Every key can be overridden with an environment variable.

| Key | Env var | Default | Meaning |
| --- | --- | --- | --- |
| `listen` | `KEEPNET_LISTEN` | `127.0.0.1:7340` | Address and port to listen on. Use `0.0.0.0:7340` in a container. |
| `public_url` | `KEEPNET_PUBLIC_URL` | `http://127.0.0.1:7340` | The URL browsers and agents use to reach the hub. Shown in join commands. |
| `data_dir` | `KEEPNET_DATA_DIR` | `./data` | Holds the SQLite database (`keepnet.db`). |
| `ui_dir` | `KEEPNET_UI_DIR` | `./web/dist` if present | The built web UI. |
| `preview_cache_mb` | `KEEPNET_PREVIEW_CACHE_MB` | `10240` | Preview cache size limit (used once previews exist). |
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

Manage the owner account from the command line:

```sh
keepnet-hub user set-password --config hub.toml            # prompts
printf '%s\n' "$PW" | keepnet-hub user set-password --password-stdin
```

Setting a password signs out every session.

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

Log verbosity follows `RUST_LOG` (default `info`).
