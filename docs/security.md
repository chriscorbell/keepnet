# Security model

Keepnet is built for a LAN or a private VPN. Its login is hardened, but an
internet-facing deployment isn't a supported setup.

**Whoever controls the hub can read (and, once file management lands, write)
everything the agents' users can.** To limit that:

- Run each agent as an unprivileged OS user, not root or Administrator. The agent
  sees exactly what that user can read.
- Mark irreplaceable paths read-only in the agent config (`read_only_paths`). The
  agent enforces this itself, so even a compromised hub can't write there.
- Keep the hub off the public internet, and serve it over HTTPS.

What the hub does:

- One owner account. Passwords are hashed with Argon2id. Failed logins are
  rate-limited per client and per username with increasing delays.
- Sessions are random tokens stored hashed, in `HttpOnly`, `Secure`,
  `SameSite=Strict` cookies that last 30 days and renew with use. "Sign out
  everywhere" ends all of them.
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
- Logins, enrollment and node changes are recorded in an audit log.
