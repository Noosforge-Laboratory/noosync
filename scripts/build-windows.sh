#!/usr/bin/env bash
# Cross-compile the Windows binaries (x86_64-pc-windows-gnu) in Docker.
#   scripts/build-windows.sh            -> dist/windows/*.exe
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
IMG=noosync-windows-cross:local
docker image inspect "$IMG" >/dev/null 2>&1 || \
  docker build -t "$IMG" -f "$ROOT/deploy/docker/Dockerfile.windows-cross" "$ROOT/deploy/docker"
mkdir -p "$ROOT/.noosync-dev/cargo-home" "$HOME/.cargo/registry" "$ROOT/dist/windows"
docker run --rm --user "$(id -u):$(id -g)" \
  -v "$ROOT:/src" -w /src \
  -v "$ROOT/.noosync-dev/cargo-home:/cargo" \
  -v "$HOME/.cargo/registry:/cargo/registry" \
  -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/src/target-windows \
  -e CXXSTDLIB_x86_64_pc_windows_gnu= \
  -e CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-3}" \
  "$IMG" sh -c "${WINDOWS_CMD:-cargo build --release --locked --target x86_64-pc-windows-gnu -p noosync-agent -p noosync-cli -p noosync-desktop}"
[ -n "${WINDOWS_CMD:-}" ] && exit 0
for b in noosyncd noosync noosync-desktop; do
  cp "$ROOT/target-windows/x86_64-pc-windows-gnu/release/$b.exe" "$ROOT/dist/windows/"
done
ls -la "$ROOT/dist/windows"
