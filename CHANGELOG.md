# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
uses [Semantic Versioning](https://semver.org/).

## [0.1.0] - 2026-12-29

### Added
- Organisation policy file (`/etc/noosync/policy.toml`,
  `%ProgramData%\Noosync\policy.toml`): denied capabilities, allowed
  devices, forced approvals, locked settings; `noosync policy [check]`;
  "Managed by" banner and locked controls in the app.
- Size-rotated agent log file; `noosync diag` report; `noosync audit --csv`.
- Local aliases for paired devices (`noosync alias`, Rename in the app).
- Recovery after sleep and network changes.
- CI workflow and `cargo deny` dependency checks.
- Device identity (Ed25519 certificate, BLAKE3 device ID).
- mDNS discovery and manual `host:port` connections.
- Pairing with a 6-digit code derived from the TLS session; both users must
  confirm.
- QUIC transport with mutual TLS 1.3 and pinned identities.
- Capability-based permissions, trust store and audit log.
- File and folder transfer: consent prompts, auto-accept per device,
  BLAKE3 verification, resume across reconnects and restarts,
  pause/resume/cancel, rate limit, safe paths, no overwrite.
- Background agent `noosyncd` with an authenticated local API.
- `noosync` CLI and `noosync-desktop` egui app.
- Receive policy: per-file and per-transfer size limits and refused file
  extensions, checked before the user is asked (new error code `POLICY`).
- Outgoing transfer queue (`max_active_transfers`, status `queued`).
- Drop files onto a paired device's card in the desktop app.
- QUIC network-baseline tool and throughput benchmark scripts.
- Product requirements (docs/product/PRD.md) and gap analysis.
- Documentation: troubleshooting, code of conduct, architecture, protocol, threat model, platform
  compatibility, Windows test procedure, benchmarks.
