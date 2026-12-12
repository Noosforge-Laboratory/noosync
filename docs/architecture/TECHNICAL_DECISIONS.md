# Technical decisions

Each entry: decision, alternatives considered, reason, and how it was
validated. "Validated" means exercised by code in this repository.

## TD-1 GUI: egui + eframe with the `glow` renderer
* **Alternatives:** Tauri/Electron (excluded by project rules), Slint, iced,
  GTK-rs, eframe with `wgpu`.
* **Reason:** pure Rust, immediate mode fits a small state-mirroring client,
  single code base for Linux/Windows/macOS, AccessKit integration.
  `glow` (OpenGL) instead of `wgpu`: much smaller dependency tree and build
  memory, and sufficient for a 2D control UI. Features enabled:
  `default_fonts, glow, wayland, x11, accesskit`.
* **Validated:** the app runs natively on GNOME Wayland (Ubuntu 26.04) in
  dark and light themes against live agents; screenshots were captured with
  egui's own screenshot path (`NOOSYNC_DESKTOP_CAPTURE`).
* **Notes:** the default font has no arrow glyphs, so the UI uses words.
  File dialogs use `rfd` with the `xdg-portal` backend (no GTK dependency).

## TD-2 Agent/UI split with a local authenticated API
* The agent owns networking, keys and storage; UI and CLI are clients.
  Closing the window does not stop transfers, and the UI cannot bypass
  permission checks.
* Transport: Unix domain socket (0600, in a 0700 runtime dir, peer-UID
  check) or a Windows named pipe (`reject_remote_clients`), plus a 256-bit
  token file regenerated on each agent start. JSON framing keeps the API easy
  to inspect and to script.
* **Validated:** IPC unit tests (bad token rejected, socket mode, single
  instance), CLI and desktop app against real agents. The Windows pipe path
  **compiles only under `cfg(windows)` and has not been built or run.**

## TD-3 Transport: QUIC (quinn) with mutual TLS 1.3 (rustls + aws-lc-rs)
* **Alternatives:** TCP+TLS (head-of-line blocking across files, no
  multiplexing), custom Noise protocol (more custom security surface).
* **Reason:** encrypted and authenticated by default, stream multiplexing
  for parallel files and control messages, connection migration, built-in
  congestion control, one UDP port.
* **Crypto provider:** aws-lc-rs. rustls 0.23.48+ deprecates the `ring`
  default provider because it lacks post-quantum key exchange; aws-lc-rs
  enables `X25519MLKEM768` (feature `prefer-post-quantum`). Cost: aws-lc-sys
  needs a C compiler and CMake at build time.
* **Validated:** network unit tests (mutual auth both directions, peer
  pinning, timeout) and all agent e2e tests.

## TD-4 Device identity: self-signed Ed25519 cert, ID = BLAKE3(cert DER)
* Similar to Syncthing. No CA and no accounts; the ID is self-certifying.
  52-char base32 for display. Key file mode 0600.
* Trade-off: rotating the certificate changes the ID (re-pairing needed).
  Hashing the SPKI instead would survive cert renewal; the cert is
  long-lived and never renewed today, so the simpler choice was kept and the
  ID algorithm is versioned implicitly by protocol v1.

## TD-5 Pairing: SAS from the TLS exporter
* **Alternatives:** PIN typed on the other device (PAKE, e.g. SPAKE2/CPace;
  needs an extra protocol and crate), QR codes (needs a camera on desktops).
* **Reason:** the TLS session already authenticates both certificates; a
  6-digit code from `export_keying_material` is bound to that session, so a
  man-in-the-middle produces different codes on each side. This reuses
  audited TLS machinery and adds no custom cryptography. A per-attempt nonce
  in `PairRequest` (used as exporter context) gives each attempt on the same
  connection a fresh code.
* **Validated:** unit test (same code on both ends of a session, different
  across sessions/nonces); e2e tests (both must accept; rejection withdraws
  the other prompt; retry gets a new code); manual CLI pairing between two
  agents.

## TD-6 Discovery: mDNS/DNS-SD via `mdns-sd`
* Pure Rust, no Avahi/Bonjour dependency, works alongside a running
  avahi-daemon. Service `_noosync._udp.local.`, TXT `id,name,ver,os`.
* Multi-homed hosts announce every interface address, including container
  bridges (e.g. `172.17.0.1`). The agent filters link-local/unspecified
  addresses, prefers non-loopback IPv4, and dials up to 8 candidates in
  parallel; the first authenticated connection wins.
* **Validated:** real multicast discovery test (`--ignored`), agent-to-agent
  discovery on one host in ~0.9 s including startup.

## TD-7 Wire format: Protobuf (prost) compiled with `protox`
* Schema evolution with stable field numbers; compact binary; good
  cross-language tooling for future mobile clients.
* `protox` is a pure-Rust protobuf compiler, so contributors do not need
  `protoc` installed.

## TD-8 File transfer design
* One QUIC stream per file (bounded parallelism, default 4), 256 KiB chunks,
  BLAKE3 of the whole file verified before an atomic rename, partial files
  in `.noosync-partial/<transfer-id>/` for resume, re-hash of the resumed
  prefix on both sides, no overwrite (suffix ` (n)`), symlinks skipped,
  strict path validation (Windows rules on Windows), disk-space check,
  consent prompt unless the device is set to auto-accept.
* Resume state lives in SQLite so it survives agent restarts.
* **Validated:** 21 transfer unit tests and 4 transfer e2e tests, including
  resume after the sender agent is restarted mid-transfer.

## TD-9 Storage: SQLite (rusqlite, bundled) + TOML config
* Bundled SQLite avoids a system dependency and version skew; WAL mode.
  Config stays human-editable TOML.

## TD-10 Async runtime: Tokio, two worker threads in the agent
* quinn requires an async runtime; two workers are enough for LAN-speed
  transfers and keep idle footprint low. Blocking FS walks use
  `spawn_blocking`.

## TD-11 Build constraints
* Rust edition 2024, stable toolchain (tested with 1.100.0).
* `unsafe_code = "deny"` workspace-wide; `clippy::unwrap_used` and
  `expect_used` warn outside tests and CI runs clippy with `-D warnings`.
* Release profile: thin LTO, one codegen unit, stripped debug info.

## TD-12 Alignment with the PRD (docs/product/PRD.md)
* The PRD proposes Tauri 2 + React + TypeScript for the desktop app and the
  codename "Nexus"; it marks both as provisional and subject to validation.
* **Decision (2026-12-12, project owner):** keep the egui desktop app and
  the Noosync name. Reasons: the original brief excludes JS/web UI stacks;
  the egui app already works on GNOME Wayland with a small footprint and
  needs neither Node nor WebKitGTK; the agent/IPC split means the UI layer
  can still be replaced later without touching networking or transfer code.
* Everything else in the PRD's technology table (Rust, Tokio, Quinn/QUIC,
  mDNS, Serde, TOML, SQLite, BLAKE3, tracing, portals/PipeWire/libei for
  Linux) matches the implementation or the plan.

## Research for planned modules (not implemented)

Findings that shape future work; none of this is exercised by code yet.

| Area | Linux Wayland | Linux X11 | Windows | macOS |
|------|---------------|-----------|---------|-------|
| Input injection | `libei` via the RemoteDesktop portal (GNOME 45+/KDE 6.1+); user consent dialog; `uinput` needs root/udev rules | XTest | `SendInput`; cannot inject into elevated windows from a non-elevated process (UIPI); secure desktop (UAC/login) not reachable | `CGEventPost`, needs Accessibility permission |
| Global input capture (KVM-style) | InputCapture portal (GNOME 45+, KDE 6.1+) | XInput2 grabs | Low-level hooks (`WH_KEYBOARD_LL`/`WH_MOUSE_LL`) or Raw Input | `CGEventTap`, needs Input Monitoring permission |
| Clipboard | `wl-clipboard` protocols / data-control protocol (not on GNOME); focus-bound access otherwise | X11 selections | Win32 clipboard API + `AddClipboardFormatListener` | `NSPasteboard` polling of `changeCount` |
| Screen capture | ScreenCast portal + PipeWire | XShm/XComposite | Windows.Graphics.Capture / DXGI Desktop Duplication | ScreenCaptureKit, needs Screen Recording permission |

On this test machine `libei` and `libpipewire-0.3` are present, so the
portal route is the intended Wayland path.
