# Noosync

**English** · [Tiếng Việt](README.vi.md)

**One Workspace. Every Device.**

Noosync is an open-source, Rust-native workspace for your own computers:
find your devices on the local network, pair them securely, and move files
and folders between them quickly and safely. Input sharing, clipboard sync
and remote desktop are planned on the same identity, permission and
networking foundation.

> **Status: v0.1, early development.** Implemented and tested on Linux:
> device discovery, pairing, encrypted sessions, file/folder transfer with
> resume, a desktop app and a CLI. Windows and macOS builds are **untested**.
> See [platform compatibility](docs/platform/PLATFORM_COMPATIBILITY.md).

![Noosync desktop app](docs/assets/overview.png)

| Devices | Transfers |
|---|---|
| ![Devices](docs/assets/devices-light.png) | ![Transfers](docs/assets/transfers.png) |

## What works today
* **Discovery** of other Noosync devices on the LAN (mDNS) or by `host:port`.
* **Pairing** with a 6-digit code that both people compare — nothing on the
  network is ever trusted automatically.
* **End-to-end encryption and mutual authentication** (QUIC + TLS 1.3, pinned
  device identities, post-quantum hybrid key exchange preferred).
* **File and folder transfer** with consent prompts, BLAKE3 integrity
  verification, automatic reconnect and resume (even across restarts),
  pause/resume/cancel, a transfer queue, no overwriting, safe path handling,
  rate limiting, and receive limits (file size, refused file types).
* **Permissions**: pairing grants file transfer only; every request is
  authorized; trust can be revoked at any time; security events are audited.
* **Desktop app** (egui) and **CLI** — both are clients of a small background
  agent, so transfers continue when the window is closed.

## Quick start (Linux)
```sh
cargo build --release
./target/release/noosyncd &            # background agent
./target/release/noosync-desktop       # desktop app
# or with the CLI:
./target/release/noosync devices
./target/release/noosync pair <device>
./target/release/noosync send <device> ~/Pictures/holiday
```
See [INSTALLATION.md](docs/INSTALLATION.md) for details.

## Documentation
* [Architecture](docs/architecture/ARCHITECTURE.md) · [Modules](docs/architecture/MODULES.md) · [Technical decisions](docs/architecture/TECHNICAL_DECISIONS.md)
* [Protocol](docs/protocol/PROTOCOL.md) · [Threat model](docs/security/THREAT_MODEL.md)
* [Platform compatibility](docs/platform/PLATFORM_COMPATIBILITY.md) · [Windows test procedure](docs/platform/WINDOWS_TEST_PROCEDURE.md)
* [Performance results](docs/performance/RESULTS.md)
* [Running Noosync in an organisation](docs/admin/ENTERPRISE.md) (policy, logs, diagnostics, audit export)
* [Product requirements](docs/product/PRD.md) · [Gap analysis](docs/product/GAP_ANALYSIS.md) · [Troubleshooting](docs/TROUBLESHOOTING.md)
* [Development](docs/development/DEVELOPMENT.md) · [Contributing](CONTRIBUTING.md) · [Code of conduct](CODE_OF_CONDUCT.md) · [Security policy](SECURITY.md) · [Changelog](CHANGELOG.md)

## License
Licensed under either of [Apache License 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option. Unless you explicitly state
otherwise, any contribution intentionally submitted for inclusion in this
work shall be dual licensed as above, without any additional terms.
