<a id="top"></a>

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/Noosforge-Laboratory/.github/main/profile/assets/logo-dark.png">
  <img src="https://raw.githubusercontent.com/Noosforge-Laboratory/.github/main/profile/assets/logo-light.png" alt="Noosforge" width="96">
</picture>

<h1>Noosync</h1>

<p><b>One workspace. Every device.</b></p>

<p>Move files, share one mouse, keyboard and clipboard, and see another screen,<br>directly between your own computers on the local network.</p>

<p>
<img src="https://img.shields.io/badge/Rust-1.89+-000000?style=flat-square&logo=rust&logoColor=white" alt="Rust 1.89+">
<img src="https://img.shields.io/badge/QUIC-TLS_1.3-3423A6?style=flat-square" alt="QUIC TLS 1.3">
<img src="https://img.shields.io/badge/egui-desktop_app-30302f?style=flat-square" alt="egui desktop app">
<img src="https://img.shields.io/badge/SQLite-trust_store-003B57?style=flat-square&logo=sqlite&logoColor=white" alt="SQLite trust store">
<img src="https://img.shields.io/badge/Linux_and_Windows-tried-FCC624?style=flat-square&logo=linux&logoColor=black" alt="Linux and Windows tried">
<a href="LICENSE-APACHE"><img src="https://img.shields.io/badge/license-MIT_or_Apache--2.0-2EAD33?style=flat-square" alt="license MIT or Apache-2.0"></a>
</p>

<p>
<a href="#install"><b>Install</b></a> · <a href="#usage"><b>Usage</b></a> · <a href="#architecture"><b>Architecture</b></a> · <a href="#security"><b>Security</b></a> · <a href="#documentation"><b>Documentation</b></a> · <a href="README.vi.md"><b>Tiếng Việt</b></a>
</p>

</div>

---

> **Status:** v0.1, early development. Used on Linux (Ubuntu, GNOME Wayland) and tried with one real Windows 11 PC on the same Wi-Fi. macOS is **untested**. The [measured results](docs/performance/RESULTS.md) say what was tried and what was not.

> **Author:** Nguyễn Huỳnh Đăng Nhựt ([@nhdnhut](https://github.com/nhdnhut))

> **Why we built it**
>
> Moving files between your own computers should not need a cloud account or a USB stick, and two computers on one desk should not need two keyboards. Noosync connects them directly, and never trusts anything on the network until two people compare a code.

![A paired device and its permissions in the Noosync desktop app](docs/assets/devices-light.png)

![A finished file transfer](docs/assets/transfers.png)

Screenshots are from the real app, with two test devices on one computer.

## Features

| Part | What it does |
|---|---|
| **Discovery** | Finds other Noosync devices on the LAN (mDNS) or by `host:port` |
| **Pairing** | A 6-digit code that both people compare. Nothing on the network is trusted automatically |
| **Encryption** | End-to-end, with mutual authentication: QUIC and TLS 1.3, pinned device identities, post-quantum hybrid key exchange preferred |
| **Transfer** | Files and folders with consent prompts, BLAKE3 integrity checks, resume after a lost connection or a restart, pause, cancel, a queue, a rate limit and receive limits. Nothing is overwritten |
| **Mouse and keyboard** | Push the pointer over the edge of the screen to use the next computer. `Ctrl+Alt+Shift+Esc` takes control back |
| **Clipboard** | Copied text follows you between computers that allow it |
| **Remote desktop and sound** | Watch or control another screen, and hear its sound, after it gives permission |
| **Permissions** | Pairing grants file transfer only. Mouse, clipboard, screen, control and sound each need their own permission. Every request is authorized, trust can be revoked at any time, and security events are audited |
| **Desktop app and CLI** | Both use one background agent, so transfers continue when the window is closed |

## Architecture

```mermaid
flowchart LR
  desk["noosync-desktop"] -- "local IPC" --> agent["noosyncd<br/>background agent"]
  cli["noosync CLI"] -- "local IPC" --> agent
  agent --> db[("SQLite<br/>trust, audit log")]
  agent -- "mDNS" --> lan["local network"]
  agent -- "QUIC · TLS 1.3" --> peer["Another device"]
```

| Layer | Implementation |
|---|---|
| Desktop app | egui and eframe |
| CLI | clap |
| Agent | Rust and Tokio. The only part that uses the network |
| Local IPC | Unix socket with a token; named pipe on Windows |
| Network | QUIC (quinn), mutual TLS 1.3 |
| Storage | SQLite |

More in [ARCHITECTURE.md](docs/architecture/ARCHITECTURE.md).

## Install

There are no packaged releases yet; build from source. You need a recent stable Rust, a C compiler and CMake. On Debian or Ubuntu: `sudo apt install build-essential cmake`.

```sh
git clone https://github.com/Noosforge-Laboratory/noosync.git
cd noosync
cargo build --release
```

See [INSTALLATION.md](docs/INSTALLATION.md) for other systems and for starting the agent at login.

## Usage

```sh
./target/release/noosyncd &            # background agent
./target/release/noosync-desktop       # desktop app
# or with the CLI:
./target/release/noosync devices
./target/release/noosync pair <device>
./target/release/noosync send <device> ~/Pictures/holiday
```

## Limits

- Tried on two computers only: one Ubuntu laptop and one Windows 11 PC. Linux with X11 has not been run, and macOS has not been built.
- Speed over Ethernet, and waking from sleep during a transfer, have not been measured.
- Made for local networks. Do not expose its port (UDP 47820) to the Internet.

## Documentation

* [Architecture](docs/architecture/ARCHITECTURE.md) · [Modules](docs/architecture/MODULES.md) · [Technical decisions](docs/architecture/TECHNICAL_DECISIONS.md)
* [Protocol](docs/protocol/PROTOCOL.md) · [Threat model](docs/security/THREAT_MODEL.md)
* [Platform compatibility](docs/platform/PLATFORM_COMPATIBILITY.md) · [Windows test procedure](docs/platform/WINDOWS_TEST_PROCEDURE.md)
* [Performance results](docs/performance/RESULTS.md)
* [Running Noosync in an organisation](docs/admin/ENTERPRISE.md) (policy, logs, diagnostics, audit export)
* [Product requirements](docs/product/PRD.md) · [Gap analysis](docs/product/GAP_ANALYSIS.md) · [Troubleshooting](docs/TROUBLESHOOTING.md)
* [Development](docs/development/DEVELOPMENT.md) · [Contributing](CONTRIBUTING.md) · [Code of conduct](CODE_OF_CONDUCT.md) · [Security policy](SECURITY.md) · [Changelog](CHANGELOG.md)

## Contributing

Read [CONTRIBUTING.md](CONTRIBUTING.md) and the [code of conduct](CODE_OF_CONDUCT.md).

## Security

Please do not open a public issue for a security problem. Follow [SECURITY.md](SECURITY.md).

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option. Unless you explicitly state
otherwise, any contribution intentionally submitted for inclusion in this
work shall be dual licensed as above, without any additional terms.

---

<p align="center"><sub>Built by <b><a href="https://github.com/Noosforge-Laboratory">Noosforge</a></b> · <a href="#top">Back to top ↑</a></sub></p>
