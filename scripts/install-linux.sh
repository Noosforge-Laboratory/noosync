#!/usr/bin/env bash
# Install Noosync for the current user on Linux (no root needed).
#
#   scripts/install-linux.sh [--import-home DIR] [--bin-dir DIR]
#
# * Copies noosyncd, noosync and noosync-desktop to ~/.local/bin.
# * Installs a systemd user service so the agent starts with the graphical
#   session (input sharing, screen, sound and transfers work right after
#   login) and restarts if it stops.
# * Adds "Noosync" to the application menu.
# * --import-home DIR: adopt the identity, pairings and settings of an agent
#   that ran with NOOSYNC_HOME=DIR (refuses to overwrite an existing install).
set -euo pipefail

BIN_SRC="$(cd "$(dirname "$0")/.." && pwd)/target/release"
IMPORT=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --import-home) IMPORT="$2"; shift 2 ;;
    --bin-dir) BIN_SRC="$2"; shift 2 ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
done

BIN="$HOME/.local/bin"
CONF="${XDG_CONFIG_HOME:-$HOME/.config}/noosync"
DATA="${XDG_DATA_HOME:-$HOME/.local/share}/noosync"
UNIT_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
APPS="${XDG_DATA_HOME:-$HOME/.local/share}/applications"

for b in noosyncd noosync noosync-desktop; do
  [[ -x "$BIN_SRC/$b" ]] || { echo "missing $BIN_SRC/$b (run: cargo build --release)" >&2; exit 1; }
done

if [[ -n "$IMPORT" ]]; then
  if [[ -e "$CONF/identity" ]]; then
    echo "an identity already exists in $CONF; not importing over it" >&2
    exit 1
  fi
  mkdir -p "$CONF" "$DATA"
  cp -a "$IMPORT/config/." "$CONF/"
  for f in noosync.sqlite3 noosync.sqlite3-wal noosync.sqlite3-shm remote-desktop.token; do
    [[ -e "$IMPORT/data/$f" ]] && cp -a "$IMPORT/data/$f" "$DATA/"
  done
  # The imported download folder pointed inside the old home.
  sed -i '/^download_dir *=/d' "$CONF/config.toml" 2>/dev/null || true
  chmod 700 "$CONF" "$DATA"
  echo "imported identity and pairings from $IMPORT"
fi

mkdir -p "$BIN" "$UNIT_DIR" "$APPS"
# Replace binaries atomically so a running agent keeps its old file.
for b in noosyncd noosync noosync-desktop; do
  install -m 755 "$BIN_SRC/$b" "$BIN/.$b.new"
  mv -f "$BIN/.$b.new" "$BIN/$b"
done

cat > "$UNIT_DIR/noosyncd.service" <<EOF
[Unit]
Description=Noosync agent (devices, files, input sharing, screen, sound)
PartOf=graphical-session.target
After=graphical-session.target

[Service]
ExecStart=$BIN/noosyncd
Restart=on-failure
RestartSec=3
Environment=RUST_LOG=info

[Install]
WantedBy=graphical-session.target
EOF

cat > "$APPS/noosync.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Noosync
Comment=One workspace across your devices
Exec=$BIN/noosync-desktop
Icon=network-workgroup
Categories=Network;Utility;
StartupNotify=true
EOF

systemctl --user daemon-reload
systemctl --user enable noosyncd.service >/dev/null
systemctl --user restart noosyncd.service
sleep 2
systemctl --user --no-pager --lines=0 status noosyncd.service | head -3
echo "Installed. CLI: $BIN/noosync status   App: Noosync in the app menu."
