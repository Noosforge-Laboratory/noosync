# Gap analysis: PRD v0.1.0 vs. current implementation

Snapshot of **13 December 2026**, branch `feat/foundation`. The previous
snapshot (12 December) is in git history.

Status values:

- **Done**: implemented and exercised, either by an automated test or by a
  recorded run on the real machines (Ubuntu GNOME 50 Wayland laptop ↔
  Windows 11 PC; see [RESULTS.md](../performance/RESULTS.md)).
- **Partial**
- **Missing**
- **Untested**: written, but not yet exercised.

## Decisions that differ from the PRD (resolved)

| Topic | PRD | Implementation |
|---|---|---|
| Name | "Nexus" | Noosync (decided 2026-12-12) |
| Desktop framework | Tauri 2 + React | egui/eframe, pure Rust (TD-12) |
| License | open | MIT OR Apache-2.0; dependency licences checked by `cargo deny` (`deny.toml`) |
| Crate names | `nexus-*` | `noosync-*`, daemon `noosyncd` |

## 5.1 Device management

| Requirement | Status | Evidence / gap |
|---|---|---|
| LAN discovery | Done | mDNS; 0.8 s on one host, 1.7 s across Docker |
| Manual IP pairing | Done | `noosync pair host:port`, Devices page; also over Tailscale |
| Online/offline status | Done | connected / online / offline + last seen; stale old copies flagged |
| OS and capability identification | Partial | OS and version shown; feature capabilities not advertised to peers |
| Friendly device names | Done | own name, and a local alias for each peer (`noosync alias`, "Rename…" in the app); unit test `alias_replaces_the_shown_name_and_survives_repairing` |
| Trusted devices, revoke | Done | e2e tests |
| Workspace profiles | Missing | |

## 5.2 Display management

| Requirement | Status | Evidence / gap |
|---|---|---|
| Detect displays on each computer | Done | both laptop monitors and the PC's monitor reported |
| Dimensions and positions | Done | layout editor shows real sizes |
| Visual layout editor, drag to arrange | Done | Workspace page; devices on any edge, part of an edge |
| Several computers and monitors | Done | several devices on one edge; e2e `two_devices_can_drive_one_from_both_sides` |
| Save/restore, per-environment configurations | Partial | layout saved in `config.toml`; no named profiles |

## 5.3 Input sharing

| Requirement | Status | Evidence / gap |
|---|---|---|
| Share keyboard and mouse | Done | both directions between the real machines; input RTT p50 3.0 ms |
| Move between configured screens | Done | edge zones, return edge |
| Switch by keyboard shortcut | Missing | |
| Configurable boundaries | Done | zone per edge (start..end) |
| Keyboard mapping | Partial | key codes translated Windows ↔ Linux; no user remapping |
| Prevent input leakage | Done | keys released per session (`PressedTracker`); a device without `INPUT` cannot drive |
| Pause/disable | Done | Workspace toggle, `noosync kvm off`; can be locked by policy |

## 5.4 Universal clipboard

| Requirement | Status |
|---|---|
| Plain text | Done (Vietnamese text tested both ways) |
| Images | Done (picture + text) |
| File clipboard | Done (copy in Explorer/Nautilus, paste on the other side; a scripted test passed) |
| Feedback-loop prevention | Done (content hash) |
| Configurable rules, per-device disable | Done (`CLIPBOARD` per device; size limits; policy can deny it) |

## 5.5 File transfer

| Requirement | Status | Evidence / gap |
|---|---|---|
| Drag and drop onto a device | Done | device card and dock |
| Drag across desktops | Partial | Explorer → laptop across the edge was tested with a scripted mouse; laptop → PC goes through the dock (GNOME Wayland does not expose an in-progress drag) |
| Folders, queue, progress, pause/resume, retry, BLAKE3, history, large files | Done | e2e + Docker (2 GiB with SIGKILL and resume) |
| Copy/paste files | Done | see 5.4 |
| Conflict resolution | Partial | automatic ` (n)` rename, never overwrite; no skip/replace choice |
| Metadata | Partial | structure + mtime; never exec bits (deliberate) |

## 5.6 Remote desktop

| Requirement | Status |
|---|---|
| View, control, several monitors | Done (PC ↔ laptop, both monitors composed) |
| Hardware-accelerated encoding | Partial: DXGI capture on Windows; H.264 with OpenH264 in software |
| Adaptive resolution/bitrate | Partial: caps set by the user; no automatic adaptation |
| Connection quality | Done: fps, latency and bitrate in the viewer |
| Direct P2P | Done on LAN and VPN |
| Relay | Missing |
| Secure sessions | Done: `SCREEN`/`REMOTE` permissions, ask by default, audit |

## 5.7 Customization and automation

| Requirement | Status |
|---|---|
| Per-device permissions (UI + CLI) | Done |
| Theme | Done |
| CLI | Done |
| Configurable device behaviour | Done (own-device mark, auto-accept, link auto-open) |
| Profiles, custom shortcuts, automation hooks, plugin API | Missing |

## 12 Security

| Requirement | Status |
|---|---|
| Identity, encrypted + authenticated sessions | Done |
| Short code, shared authentication value | Done |
| QR-code pairing | Missing |
| Independent permissions; transfer ≠ control | Done |
| Path validation, never execute, approval by default | Done |
| File-type policy, size limits | Done |
| **Organisation policy** (admin-only file: deny capabilities, allowed devices, forced approval, locked settings) | Done: e2e `organisation_policy_is_enforced`, unit tests; [ENTERPRISE.md](../admin/ENTERPRISE.md) |
| **Audit export** | Done: `noosync audit --csv` (formula-safe), UTC times |
| Threat model | Done for transfer scope; policy and remote need a review pass |

## Operations (added for organisations)

| Item | Status |
|---|---|
| Size-rotated log file (10 MiB × 6, owner-only) | Done (unit tests; seen working with a scratch agent) |
| No unbounded log on Windows | Done in code (stderr skipped when redirected); **untested** on the PC until the next install |
| Diagnostics report `noosync diag` (no keys, no file contents) | Done (run with a scratch agent; token not in the report) |
| Sleep/wake and network-change recovery | Done in code with unit tests; **untested** with a real sleep |
| CI (fmt, clippy, tests, Windows cross build, Windows unit tests, cargo-deny) | Written; **untested**: the workflow has not run on GitHub |
| Dependency licences and advisories | Done: `cargo deny check` passes (time and zbus_xml updated for 3 advisories) |
| Signed installers, MSI/ADMX, central management, auto-update | Missing |

## 15 Performance targets

See [RESULTS.md](../performance/RESULTS.md). All transfer, discovery,
pairing, memory and CPU targets were met on Linux. On the real LAN, the
transfer with BBR reached 11.7 MiB/s against an `scp` baseline of
10.1 MiB/s.

Input latency P95 < 25 ms: network RTT p95 5.3 ms. End-to-end pointer
latency on screen has not been measured.

## 16 Reliability tests

| Case | Status |
|---|---|
| Disconnect during transfer, restart | Done |
| Network interruption | Partial: process kill and reconnect; the network-change handler is untested on hardware |
| Sleep/wake | Partial: detection and recovery written with unit tests; no real sleep run |
| Duplicate discovery | Partial: dedup by ID; stale copies flagged in the UI |
| Invalid pairing | Partial: rate limit, stranger refusal, policy refusal tested; no fuzzing |
| Corrupted chunks, collisions, revocation during a session | Done |
| Disk full mid-transfer | Partial: pre-check only |

## 17 Testing matrix

| Pair | Status |
|---|---|
| Ubuntu GNOME Wayland ↔ Windows 11 (P0, both directions) | Done for pairing, transfer, clipboard, KVM, remote view, drag/dock |
| Ubuntu X11 ↔ Windows 11 (P1) | Not run |
| Ubuntu ↔ Ubuntu (P1) | Same host and Docker only |
| Windows ↔ Windows (P1) | Not run |
| macOS (P2) | No macOS code |

## 22 Release mapping

The code covers PRD releases 0.1 to 0.6 (discovery, transfer, layout,
KVM, clipboard, remote desktop prototype), except the items marked
Missing above. 1.0 ("stable integrated platform") still needs the
untested rows above to be run, workspace profiles, keyboard-shortcut
switching, signed installers and a security review of the remote and
policy code.
