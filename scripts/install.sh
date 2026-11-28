#!/usr/bin/env sh
set -eu

BIN_PATH="/usr/local/bin/ssshh-agent"
CFG_DIR="/etc/ssshh-agent"
CFG_PATH="$CFG_DIR/config.toml"
DATA_DIR="/var/lib/ssshh-agent/data"
SERVICE_PATH="/etc/systemd/system/ssshh-agent.service"

ARCH="$(uname -m)"
case "$ARCH" in
  x86_64|amd64) ARCH_SHORT="x86_64"; ARCH_TARGET="x86_64-unknown-linux-musl" ;;
  aarch64|arm64) ARCH_SHORT="aarch64"; ARCH_TARGET="aarch64-unknown-linux-musl" ;;
  *) echo "Unsupported arch: $ARCH" >&2; exit 1 ;;
esac

echo "Detected arch: $ARCH ($ARCH_TARGET)"

# If a local Cargo project exists beside this script, build from source; otherwise download release binary.
SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
REPO_AGENT_DIR="$(dirname "$SCRIPT_DIR")"
DEFAULT_URL="https://github.com/hhlli/SSSHH-Rust/releases/latest/download/ssshh-agent-${ARCH_SHORT}"

if [ -f "$REPO_AGENT_DIR/Cargo.toml" ] && command -v cargo >/dev/null 2>&1; then
  echo "Building ssshh-agent locally via cargo..."
  (cd "$REPO_AGENT_DIR" && cargo build --release)
  install -m 0755 "$REPO_AGENT_DIR/target/release/ssshh-agent" "$BIN_PATH"
else
  DL_URL="${SSSHH_AGENT_URL:-$DEFAULT_URL}"
  echo "Downloading ssshh-agent from $DL_URL ..."
  curl -fsSL "$DL_URL" -o "${BIN_PATH}.tmp"
  if command -v sha256sum >/dev/null 2>&1; then
    SUM_LINE=$(curl -fsSL "${DL_URL}.sha256" 2>/dev/null || true)
    EXPECTED=$(printf '%s' "$SUM_LINE" | awk '{print $1}')
    if [ "${#EXPECTED}" -eq 64 ]; then
      ACTUAL=$(sha256sum "${BIN_PATH}.tmp" | awk '{print $1}')
      if [ "$ACTUAL" != "$EXPECTED" ]; then
        echo "SHA256 mismatch: $ACTUAL != $EXPECTED" >&2
        rm -f "${BIN_PATH}.tmp"
        exit 1
      fi
    fi
  fi
  chmod 0755 "${BIN_PATH}.tmp"
  mv -f "${BIN_PATH}.tmp" "$BIN_PATH"
fi

mkdir -p "$CFG_DIR" "$DATA_DIR"

if [ ! -f "$CFG_PATH" ]; then
  cat > "$CFG_PATH" <<'EOF'
interval_seconds = 10
retention_days = 15
data_dir = "/var/lib/ssshh-agent/data"
include_docker = true
probe_interval_seconds = 30
EOF
fi

cat > "$SERVICE_PATH" <<EOF
[Unit]
Description=SSSHH Lightweight Telemetry & Probe Agent
After=network-online.target docker.service
Wants=network-online.target

[Service]
Type=simple
ExecStart=$BIN_PATH run --config $CFG_PATH
ExecReload=/bin/kill -HUP \$MAINPID
Restart=always
RestartSec=5
AmbientCapabilities=CAP_NET_RAW

[Install]
WantedBy=multi-user.target
EOF

systemctl daemon-reload
systemctl enable --now ssshh-agent
echo "ssshh-agent installed and running (data preserved at $DATA_DIR)."
