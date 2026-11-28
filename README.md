# SSSHH-Rust (`ssshh-agent`)

Lightweight, single-binary Linux telemetry & network latency probe daemon written in Rust for the SSSHH iOS SSH client.

## Design Goals
- **Static & Zero C Dependencies (`musl`)**: ~2–4 MB single binary, ~3.6 MB RSS memory, zero runtime dependencies across Debian, Ubuntu, Alpine, Rocky, etc.
- **No Listening Ports / Read-Only Over SSH**: Does not open any HTTP/TCP port; SSSHH pulls incremental compressed shards (`deflate-b64`) over your existing SSH connection. Multi-device safe.
- **Direct Kernel & Docker Socket Reads**: Reads `/proc` + `/sys` + optional `/var/run/docker.sock` directly without spawning heavy `docker` subprocesses.
- **Optional Latency Probes (`ICMP` / `TCP` / `HTTP` / `DNS`)**: Disabled by default (`probes = []`, zero outbound packets). Enabled only when configured in `/etc/ssshh-agent/config.toml`.
- **15-Day Append-Only History**: Writes daily NDJSON shards under `/var/lib/ssshh-agent/data/YYYY-MM-DD.ndjson`. Reloading (`SIGHUP`) or updating configuration never deletes existing historical data.

## Quick Install (via GitHub Releases)

```bash
ARCH=$(uname -m)
case "$ARCH" in
  x86_64|amd64) ARCH="x86_64" ;;
  aarch64|arm64) ARCH="aarch64" ;;
  *) echo "Unsupported arch: $ARCH" >&2; exit 1 ;;
esac

curl -fsSL "https://github.com/hhlli/SSSHH-Rust/releases/latest/download/ssshh-agent-${ARCH}" -o /usr/local/bin/ssshh-agent
chmod 0755 /usr/local/bin/ssshh-agent
```

Or use the built-in **Rust 部署与下发** flow inside SSSHH to push `/etc/ssshh-agent/config.toml` and automatically install/start the systemd service across one or multiple servers.

## CLI Subcommands
- `ssshh-agent version` — Print version.
- `ssshh-agent check [--config /etc/ssshh-agent/config.toml]` — Validate TOML configuration.
- `ssshh-agent run [--config /etc/ssshh-agent/config.toml]` — Run collector & optional probe loop (`SIGHUP` hot-reloads config).
- `ssshh-agent dump --since <unix_ts> --max-points 1500 --format deflate-b64` — Output compressed historical records for incremental mobile sync.

## Build Static Musl Binaries Locally

```bash
rustup target add x86_64-unknown-linux-musl aarch64-unknown-linux-musl
cargo zigbuild --release --target x86_64-unknown-linux-musl
cargo zigbuild --release --target aarch64-unknown-linux-musl
```

## License
[MIT](./LICENSE)
