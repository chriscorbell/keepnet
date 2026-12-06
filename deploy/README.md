# Deployment files

- `systemd/keepnet-agent.service`: a user-level systemd unit for the agent on Linux.
- `systemd/keepnet-hub.service`: a system unit for the hub, running as its own user.

Container images for the hub and agent, a Compose example, and macOS/Windows
service templates come with the packaging milestone, along with
`keepnet-agent install` and `keepnet-agent doctor`.
