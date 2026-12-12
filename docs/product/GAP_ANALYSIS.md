# Gap analysis: PRD v0.1.0 vs. current implementation

Snapshot of 12 December 2026 (branch `feat/foundation`). Status:
**Done** = implemented and exercised by a test or a recorded manual run ·
**Partial** · **Missing** · **Conflict** = the PRD and the implementation
disagree and a decision is needed.

## Decisions that conflict with the PRD

| Topic | PRD | Implementation | Status |
|---|---|---|---|
| Name | "Nexus" (provisional) | Noosync | Resolved 2026-12-12: keep **Noosync** |
| Desktop framework | Tauri 2 + React + TypeScript + Tailwind | egui/eframe (pure Rust, no JS), per the original project brief | Resolved 2026-12-12: keep **egui** (TD-12) |
| License | open (Apache-2.0 / MIT / MPL / GPL) | MIT OR Apache-2.0 (chosen earlier) | Resolved; dependency license audit still to do |
| Crate names | `nexus-*`, `nexus-daemon` | `noosync-*`, daemon = `noosync-agent` (`noosyncd`) | Naming only |
| Repo layout | `platform/`, `plugins/`, `tests/{integration,…}` | per-crate `tests/`; no platform/plugin code exists yet | Add directories when there is real code in them |

## 5.1 Device management
| Requirement | Status | Evidence / gap |
|---|---|---|
| LAN discovery | Done | mDNS; 0.8 s on one host, 1.7 s across a Docker bridge |
| Manual IP pairing | Done | `noosync pair host:port`, Devices page |
| Online/offline status | Done | discovered/connected/last seen |
| OS and capability identification | Partial | OS and version advertised; feature capabilities not advertised yet |
| Friendly device names | Partial | own name editable; no local alias for peers |
| Trusted devices, revoke | Done | e2e `unpaired_and_revoked_devices_are_refused` |
| Workspace profiles | Missing | |

## 5.2 Display management · 5.3 Input sharing · 5.4 Clipboard · 5.6 Remote desktop
All **Missing**. The capability bits (`INPUT`, `CLIPBOARD`, `SCREEN`,
`REMOTE`) and the permission check exist, but no feature uses them.
Phase 0 spikes ran on GNOME 50 Wayland (12 Dec 2026): display enumeration,
pointer injection, pointer capture and two-way clipboard are feasible via
portals; keyboard not yet verified; Windows not run. See
[PHASE0_FEASIBILITY.md](../platform/PHASE0_FEASIBILITY.md).

## 5.5 File transfer
| Requirement | Status | Evidence / gap |
|---|---|---|
| Drag and drop | Partial | PRD item 1 done: drop onto a paired device's card (highlighted while hovering) or onto the window for the selected device — implemented, **not yet exercised with a real mouse drag**; PRD item 2 (cross-desktop drag) missing |
| Recursive folders | Done | e2e + Docker (202 files, empty dirs) |
| Copy/paste files between devices | Missing | depends on clipboard |
| Transfer queue | Done | `max_active_transfers` (default 3), FIFO (fair semaphore), status `queued`; e2e `outgoing_transfers_queue_beyond_the_limit`. No manual reordering/priority |
| Progress and throughput | Done | live rate + ETA in UI and CLI |
| Pause/resume, automatic retry | Done | e2e `pause_resume_and_cancel`, backoff retry |
| Integrity verification | Done | BLAKE3 per file; corruption unit test |
| Conflict resolution | Partial | automatic ` (n)` rename, never overwrite; no user choice (skip/replace) |
| Configurable download dir | Done | Settings / `noosync set download-dir` |
| History | Done | SQLite, Transfers page |
| Large files | Done | 2 GiB in Docker test, killed sender mid-way, resumed, sha256 matched |
| Structure and metadata | Partial | structure + mtime; no permissions/xattrs (deliberate: no exec bits) |

## 5.7 Customization and automation
Per-device permissions: backend API exists (`SetCapabilities`), **no UI**.
Theme: done. CLI: done. Shortcuts: only Ctrl+1–5 navigation. Profiles,
automation hooks, plugin API: missing.

## 12 Security
| Requirement | Status |
|---|---|
| Device identity, encrypted + authenticated sessions | Done |
| Short pairing code / shared authentication value | Done (SAS from TLS exporter) |
| QR-code pairing | Missing |
| Independent permissions; transfer ≠ remote control | Done (pairing grants `TRANSFER` only) |
| Path validation, traversal, symlinks, never execute, approval by default | Done |
| File-type policy | Done — refused extensions, checked before the prompt; e2e `receive_policy_refuses_before_prompting` |
| Configurable file-size limits | Done — per-file and per-transfer limits (CLI `set max-file-size`, Settings page) |
| Threat model | Done for the current scope (docs/security/THREAT_MODEL.md) |

## 15 Performance targets (measured, Linux only)
| Target | Measured | Status |
|---|---|---|
| Discovery < 5 s | 0.8 s (same host), 1.7 s (Docker bridge) | Met |
| Pairing < 60 s | 0.15 s protocol time, excluding human confirmation | Met |
| Throughput ≥ 70 % of network baseline | loopback: median 77 % of a raw-QUIC baseline with the same transport (3 trials, 70–88 %) | Met on loopback; physical LAN not measured |
| Resume of large transfers | Done (Docker test) | Met |
| 100 % integrity verification | every file verified | Met |
| Input latency P95 < 25 ms | no input feature | N/A |
| Idle memory core + GUI < 150 MB | agent 11 MiB + desktop 70 MiB = 81 MiB | Met |
| Idle CPU < 2 % | agent 0.03–0.07 %, desktop 0.00 % | Met |

## 16 Reliability tests
| Case | Status |
|---|---|
| Disconnect during transfer, application restart | Done (e2e restart, Docker SIGKILL) |
| Network interruption (packet loss, link down) | Partial — process kill only, no link-level fault injection |
| Sleep/wake | Missing |
| Duplicate discovery | Partial — dedup by device ID, no dedicated test |
| Invalid pairing request | Partial — rate limit and stranger refusal tested; malformed-message fuzzing not done |
| Corrupted chunks | Done (unit) |
| Disk-space exhaustion | Partial — pre-check tested; ENOSPC mid-transfer not tested |
| Filename collisions | Done |
| Revocation during an active session | Done — e2e `revocation_stops_a_running_transfer` |

## 17 Testing matrix
Only Ubuntu GNOME Wayland ↔ Ubuntu (same host and Docker containers) has
been run. **Both P0 rows (Ubuntu ↔ Windows 11) are untested.**

## 21 Documentation
Present: README, CONTRIBUTING, SECURITY, ARCHITECTURE, PROTOCOL,
DEVELOPMENT, INSTALLATION, PLATFORM_COMPATIBILITY (= PLATFORM_SUPPORT).
Added: CODE_OF_CONDUCT.md, docs/TROUBLESHOOTING.md. All required documents now exist.

## Plan agreed on 2026-12-12
1. Close the file-transfer gaps above (release 0.2.0 scope).
2. Then Phase 0 feasibility spikes: Wayland input capture/injection via
   portals + libei, clipboard, display enumeration; feasibility report.

## 22 Release mapping
The current code covers PRD releases **0.1.0** (discovery + pairing) and
most of **0.2.0** (file transfer), apart from the gaps marked above and
Windows validation.
