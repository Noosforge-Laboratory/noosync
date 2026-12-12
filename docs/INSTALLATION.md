# Installation

There are no packaged releases yet; build from source.

## Requirements
* A recent stable Rust (edition 2024; developed and tested with 1.100.0; older versions not checked) — <https://rustup.rs>
* A C compiler and CMake (for `aws-lc-sys` and bundled SQLite).
  * Debian/Ubuntu: `sudo apt install build-essential cmake`
  * Fedora: `sudo dnf install gcc cmake`
  * Windows: Visual Studio Build Tools (C++), CMake, NASM *(untested)*
  * macOS: Xcode command line tools, CMake *(untested)*
* Desktop app on Linux: a Wayland or X11 session with OpenGL (Mesa). For the
  file picker, `xdg-desktop-portal` (installed by default on GNOME/KDE).
* No `protoc` needed.

## Build
```sh
git clone <repo-url> noosync && cd noosync
cargo build --release
```
Binaries in `target/release/`:

| Binary | Purpose |
|--------|---------|
| `noosyncd` | background agent (networking, transfers) |
| `noosync` | command-line client |
| `noosync-desktop` | desktop app |

Keep them in the same directory: the desktop app's *Start agent* button
launches `noosyncd` from next to itself.

## Run
```sh
noosyncd                 # options: --port, --name, --no-discovery, --home
noosync-desktop
```
The agent listens on **UDP 47820** (QUIC) and uses mDNS (UDP 5353). Allow
both on trusted networks only. Do not expose the port to the internet: v0.1
is designed for LANs.

### Start the agent at login (Linux, systemd user unit)
```ini
# ~/.config/systemd/user/noosyncd.service
[Unit]
Description=Noosync agent

[Service]
ExecStart=%h/.local/bin/noosyncd
Restart=on-failure

[Install]
WantedBy=default.target
```
`systemctl --user enable --now noosyncd`

## Where data is stored (Linux)
| What | Path |
|------|------|
| Config | `~/.config/noosync/config.toml` |
| Identity, database | `~/.local/share/noosync/` |
| IPC socket and token | `$XDG_RUNTIME_DIR/noosync/` |
| Received files | `~/Downloads/Noosync/` (configurable) |

Set `NOOSYNC_HOME=/some/dir` to keep everything under one directory (useful
for running several agents on one machine).

## Uninstall
Stop the agent, delete the binaries and the directories above. Deleting the
identity directory gives the device a new ID; other devices then need to pair
again.
