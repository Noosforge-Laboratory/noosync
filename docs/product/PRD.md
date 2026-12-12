# Product Requirements & Technical Architecture Specification (v0.1.0)

> **Source document.** This is the "Project Nexus" PRD & TAS v0.1.0
> (12 December 2026), added verbatim as the product requirements for this
> repository. "Nexus" was a provisional codename "subject to name
> availability"; the project ships as **Noosync**. Where this document and
> the implementation differ (for example the desktop framework), the
> resolution is recorded in [GAP_ANALYSIS.md](GAP_ANALYSIS.md) and
> [TECHNICAL_DECISIONS.md](../architecture/TECHNICAL_DECISIONS.md).

---

# Project Nexus
## Product Requirements Document & Technical Architecture Specification

**Version:** 0.1.0  
**Date:** 12 December 2026  
**Status:** Initial proposal – Technical validation required  
**Project type:** Open-source cross-platform desktop software  
**Codename:** Project Nexus (subject to name availability)

---

# PART I — PRODUCT REQUIREMENTS DOCUMENT

## 1. Product Vision

Project Nexus is an open-source platform designed to connect multiple computers and operating systems into one unified workspace.

Users should be able to interact with their devices as if they were operating within a single computing environment.

The platform combines:

- Software KVM: keyboard and mouse sharing.
- Display management: virtual workspace arrangement across physical monitors and computers.
- Universal clipboard: cross-device clipboard synchronization.
- File transfer: high-speed file and folder transfer.
- Remote desktop: screen sharing and remote control.
- Workspace management: profiles, device management and automation.
- Extensibility: plugins and developer APIs.

### Core principle

**One Workspace. Every Device.**

The platform should be local-first, secure, configurable and independent of a mandatory cloud account.

## 2. Problem Statement

Current cross-device workflows require multiple independent applications.

| Requirement | Typical solution |
|---|---|
| Keyboard and mouse sharing | Deskflow, Input Leap |
| Clipboard synchronization | Deskflow, Synergy |
| File transfer | LocalSend, SFTP |
| Remote desktop | RustDesk |
| Device management | Separate applications |
| Workspace configuration | Limited integration |

The problem is not that these applications cannot perform their individual tasks.

The problem is the lack of a cohesive experience connecting them.

Project Nexus explores a unified architecture that provides these capabilities through one application and one device-management layer.

## 3. Target Users

**Primary users**

- Developers working across multiple computers.
- Linux and Windows power users.
- Researchers using different computing environments.
- Users with multi-monitor workstations.
- Technical teams managing multiple devices.

**Secondary users**

- Remote workers.
- Small organizations.
- IT administrators.
- Open-source developers.

## 4. Product Objectives

| Objective | Success criteria |
|---|---|
| Cross-device connectivity | Reliable discovery and pairing |
| Seamless interaction | Keyboard and mouse sharing |
| High-speed transfer | Performance close to the available network limit |
| Unified experience | One application for core workflows |
| Customizability | Configurable layouts and profiles |
| Security | Explicit consent and encrypted connections |
| Extensibility | Documented plugin and API interfaces |

## 5. Functional Requirements

### 5.1 Device Management

- Automatically discover devices on the local network.
- Support manual IP-based pairing.
- Display online/offline status.
- Identify operating system and device capabilities.
- Assign friendly device names.
- Manage trusted devices.
- Revoke device access.
- Support multiple workspace profiles.

### 5.2 Display Management

- Detect physical displays on each computer.
- Display monitor dimensions and relative positions.
- Provide a visual layout editor.
- Allow drag-and-drop monitor arrangement.
- Support multiple computers and multiple monitors.
- Save and restore workspace configurations.
- Support different configurations for different working environments.

### 5.3 Input Sharing

- Share a keyboard and mouse between computers.
- Move the pointer between configured screens.
- Switch devices through keyboard shortcuts.
- Support configurable mouse boundaries.
- Support keyboard mapping.
- Prevent accidental input leakage between devices.
- Allow users to pause or disable sharing.

### 5.4 Universal Clipboard

- Synchronize plain text.
- Support images.
- Investigate cross-platform file clipboard formats.
- Prevent clipboard feedback loops.
- Provide configurable synchronization rules.
- Allow individual devices to disable clipboard access.

### 5.5 File Transfer

The file-transfer subsystem is a major product component.

Requirements:

- Drag-and-drop file transfer.
- Folder transfer with recursive directory handling.
- Copy and paste files between devices.
- Transfer queue.
- Transfer progress and throughput monitoring.
- Pause and resume.
- Automatic retry.
- Integrity verification.
- Conflict resolution.
- Configurable download directories.
- Transfer history.
- Support large files.
- Preserve directory structure and supported metadata.

**Important UX distinction:**

There are two different transfer experiences:

1. Drop files onto another device's card in the Nexus workspace interface.
2. Drag files directly across the boundary between two operating-system desktops.

The first should be implemented before the second. Native cross-desktop drag-and-drop requires deeper integration with each operating system's drag-and-drop and clipboard systems.

### 5.6 Remote Desktop

Planned capabilities:

- View remote screens.
- Control remote keyboard and mouse.
- Support multiple monitors.
- Hardware-accelerated video encoding and decoding.
- Adaptive resolution and bitrate.
- Connection quality monitoring.
- Direct peer-to-peer connection where possible.
- Relay support when direct connectivity fails.
- Secure remote sessions.

Remote desktop is not required for the first MVP.

### 5.7 Customization and Automation

- Multiple workspace profiles.
- Custom keyboard shortcuts.
- Configurable device behavior.
- Per-device permissions.
- Theme customization.
- Connection preferences.
- CLI interface.
- Automation hooks.
- Plugin API.

---

# PART II — TECHNICAL ARCHITECTURE SPECIFICATION

## 6. Architectural Principles

Project Nexus follows a modular, service-oriented desktop architecture.

The graphical application should not contain all networking, filesystem and platform-specific logic.

Instead, a background core service manages device connectivity and exposes controlled operations to the desktop application.

Core principles:

1. Modular architecture.
2. Local-first connectivity.
3. Platform abstraction.
4. Secure-by-default networking.
5. Versioned communication protocol.
6. Independent feature modules.
7. Extensible plugin interfaces.

## 7. Proposed Architecture

```text
                   NEXUS DESKTOP
                Tauri + React + TypeScript
                           |
                    Local IPC Layer
                           |
                  NEXUS CORE SERVICE
                           |
       +-------------------+-------------------+
       |                   |                   |
  Device Manager       Workspace Manager    Security
       |                   |                   |
       +-------------------+-------------------+
                           |
                    Feature Modules
                           |
   +----------+----------+----------+-----------+
   |          |          |          |           |
  Input   Clipboard   Transfer   Display     Remote
   |          |          |          |           |
   +----------+----------+----------+-----------+
                           |
                   Transport Layer
                           |
                  QUIC / Future Relay
                           |
                 Platform Adapters
                           |
       +-------------------+-------------------+
       |                   |                   |
     Linux               Windows             macOS
   Wayland / X11       Native APIs        Native APIs
```

## 8. Technology Stack

| Component | Proposed technology |
|---|---|
| Core service | Rust |
| Async runtime | Tokio |
| Desktop framework | Tauri 2 |
| Frontend | React + TypeScript |
| UI styling | Tailwind CSS |
| Networking | QUIC |
| QUIC implementation | Quinn |
| Discovery | mDNS / DNS-SD |
| Serialization | Serde |
| Configuration | TOML |
| Local metadata | SQLite |
| Integrity checking | BLAKE3 |
| Screen capture | Platform-specific APIs |
| Linux integration | XDG Desktop Portal, PipeWire, libei |
| Logging | Tracing |
| Testing | Cargo test + integration tests |

Technology selections are provisional and must be validated through implementation spikes.

## 9. Core Modules

### 9.1 nexus-daemon

Responsible for:

- Background service lifecycle.
- Device connectivity.
- Session management.
- Module initialization.
- Local IPC.
- Configuration loading.
- Logging.

The daemon must operate independently of the GUI.

### 9.2 nexus-discovery

Responsible for:

- LAN device discovery.
- mDNS announcements.
- Device capability advertisement.
- Connection endpoint discovery.
- Device availability monitoring.

Discovery must never establish trust automatically.

### 9.3 nexus-identity

Responsible for:

- Device identity generation.
- Public-key management.
- Device pairing.
- Trusted device registry.
- Authentication.
- Session authorization.

### 9.4 nexus-network

Responsible for:

- QUIC connections.
- Secure handshakes.
- Stream management.
- Reconnection.
- Connection diagnostics.
- Future direct and relay transport support.

### 9.5 nexus-transfer

Responsible for:

- File and directory transfer.
- Chunked streaming.
- Transfer queue.
- Pause and resume.
- Integrity verification.
- Conflict resolution.
- Transfer history.

Proposed transfer pipeline:

```text
Source filesystem
       |
  File scanner
       |
  Transfer manifest
       |
  Chunk generator
       |
  QUIC streams
       |
  Chunk receiver
       |
  Integrity verification
       |
  Temporary destination
       |
  Atomic finalization
```

The initial implementation should use streaming rather than loading an entire file into memory.

Partial transfers should be resumable using validated transfer metadata.

### 9.6 nexus-input

Responsible for:

- Keyboard events.
- Mouse events.
- Pointer transitions.
- Screen boundary detection.
- Input forwarding.
- Keyboard mapping.
- Session termination.

### 9.7 nexus-clipboard

Responsible for:

- Clipboard monitoring.
- Clipboard synchronization.
- Content-format negotiation.
- Loop prevention.
- Permission enforcement.

### 9.8 nexus-display

Responsible for:

- Monitor enumeration.
- Display geometry.
- Workspace layout.
- Relative screen positioning.
- Layout persistence.

### 9.9 nexus-remote

Responsible for future remote desktop capabilities:

- Screen capture.
- Video encoding.
- Video transport.
- Decoding.
- Input forwarding.
- Adaptive streaming.

This module should remain independent from the file-transfer subsystem.

## 10. Platform Integration

Platform-specific functionality must be implemented through separate adapters.

### Linux

Target environments:

- GNOME Wayland.
- KDE Plasma Wayland.
- X11.

Relevant technologies:

- XDG Desktop Portal.
- RemoteDesktop Portal.
- ScreenCast Portal.
- PipeWire.
- libei.
- libportal.

On Wayland, global input capture, remote input, screen capture and clipboard operations are permission-mediated. Their availability depends on portal and desktop-environment support.

We must not assume that an application can freely capture or inject global events as it could under X11.

Initial target: Ubuntu GNOME Wayland.

### Windows

Relevant integration areas:

- Windows input APIs.
- SendInput.
- Raw Input.
- Windows Graphics Capture.
- Desktop Duplication API.
- Windows Clipboard API.
- Native drag-and-drop and file clipboard formats.

Initial target: Windows 11 x64.

### macOS

Relevant integration areas:

- CoreGraphics.
- Accessibility permissions.
- ScreenCaptureKit.
- Screen Recording permissions.
- NSPasteboard.
- Native input and event handling.

macOS implementation is planned after the first two platforms.

## 11. Networking Design

### LAN connectivity

The initial system should prioritize direct LAN connections.

Connection flow:

```text
Device A                Device B
   |                       |
   |---- mDNS discovery -->|
   |<--- Device metadata --|
   |                       |
   |---- Pair request ---->|
   |<--- User approval ----|
   |                       |
   |---- QUIC handshake -->|
   |<--- Authentication --|
   |                       |
   |==== Secure session ===|
```

### Transport architecture

Use QUIC as the first transport implementation.

Reasons:

- Multiple concurrent streams.
- Ordered reliable transfer streams.
- Optional datagrams for suitable low-latency messages.
- TLS 1.3 security.
- Connection migration capabilities.
- Cross-platform implementation availability.

Transport must remain abstracted so future relay or alternative transport implementations do not require rewriting the feature modules.

### Future WAN connectivity

Not included in the first MVP.

Future architecture:

- Direct P2P connection.
- NAT traversal.
- Optional self-hosted rendezvous service.
- Optional encrypted relay.
- No mandatory cloud account.

## 12. Security Architecture

Security is a foundational requirement.

### Identity

Each device receives a unique cryptographic identity.

### Pairing

Proposed pairing methods:

- QR code.
- Short pairing code.
- Verification through a shared authentication value.

### Authorization

Permissions should be independently configurable:

| Permission | Description |
|---|---|
| INPUT | Allow remote input |
| CLIPBOARD | Allow clipboard synchronization |
| TRANSFER | Allow file transfer |
| SCREEN | Allow screen streaming |
| REMOTE | Allow remote desktop control |

A device trusted for file transfer should not automatically receive remote-control permission.

### File-transfer security

- Validate all destination paths.
- Prevent path traversal.
- Handle symbolic links safely.
- Reject unexpected file types according to user policy.
- Apply configurable file-size limits.
- Verify file integrity.
- Never execute received files automatically.
- Require user approval for incoming transfers by default.

### Threat model

The system must consider:

- Unauthorized LAN devices.
- Device impersonation.
- Man-in-the-middle attacks.
- Replay attacks.
- Malicious transfer manifests.
- Filesystem path manipulation.
- Unauthorized remote input.
- Denial-of-service attempts.

All network sessions must be authenticated and encrypted.

---

# PART III — REPOSITORY STRUCTURE

## 13. Proposed Repository

```text
nexus/
│
├── apps/
│   └── desktop/
│       ├── src/
│       ├── src-tauri/
│       └── package.json
│
├── crates/
│   ├── nexus-core/
│   ├── nexus-daemon/
│   ├── nexus-protocol/
│   ├── nexus-network/
│   ├── nexus-discovery/
│   ├── nexus-identity/
│   ├── nexus-transfer/
│   ├── nexus-input/
│   ├── nexus-clipboard/
│   ├── nexus-display/
│   └── nexus-remote/
│
├── platform/
│   ├── linux/
│   │   ├── wayland/
│   │   └── x11/
│   ├── windows/
│   └── macos/
│
├── plugins/
│
├── docs/
│   ├── architecture/
│   ├── protocol/
│   ├── security/
│   ├── product/
│   └── development/
│
├── tests/
│   ├── integration/
│   ├── networking/
│   ├── transfer/
│   └── cross-platform/
│
├── Cargo.toml
├── README.md
├── LICENSE
└── CONTRIBUTING.md
```

The repository should be organized as a Rust workspace.

Modules must have explicit dependency boundaries. Avoid circular dependencies between core services and feature modules.

---

# PART IV — MVP AND DEVELOPMENT ROADMAP

## 14. Development Phases

### Phase 0 — Technical Validation

Objective: prove that the most difficult platform features can work.

Tasks:

- Test Wayland input capture.
- Test remote input permission flows.
- Test clipboard integration.
- Test Windows input injection.
- Test display enumeration.
- Test QUIC throughput.
- Test large-file transfer.
- Evaluate drag-and-drop feasibility.

Deliverable: technical feasibility report and two-device prototype.

**Exit criterion:** the project has demonstrated the major OS integrations required for the first product release.

### Phase 1 — Nexus Core

Tasks:

- Set up Rust workspace.
- Implement daemon.
- Implement local IPC.
- Implement device discovery.
- Implement pairing.
- Implement authentication.
- Implement connection status.
- Build basic Tauri desktop interface.

Deliverable: two computers can discover and establish trusted connections.

### Phase 2 — High-Speed Transfer

Tasks:

- Implement manifest protocol.
- Implement file streaming.
- Implement directory traversal.
- Implement concurrent transfer streams.
- Implement pause and resume.
- Implement checksum verification.
- Implement transfer queue.
- Implement incoming transfer approval.

Deliverable: reliable file and folder transfer between Ubuntu and Windows.

### Phase 3 — Unified Workspace

Tasks:

- Implement display enumeration.
- Implement layout editor.
- Implement workspace profiles.
- Implement input sharing.
- Implement keyboard shortcuts.
- Implement mouse boundary handling.

Deliverable: a functional software KVM with a unified device layout.

### Phase 4 — Universal Clipboard

Tasks:

- Text synchronization.
- Image synchronization.
- Format negotiation.
- Loop prevention.
- Permission management.
- Investigate file clipboard interoperability.

Deliverable: practical cross-device clipboard synchronization.

### Phase 5 — Remote Desktop

Tasks:

- Screen capture.
- Video encoding.
- Video streaming.
- Remote input.
- Adaptive bitrate.
- Multi-monitor streaming.
- Relay architecture.

Deliverable: secure remote desktop integration.

### Phase 6 — Ecosystem

Tasks:

- Plugin API.
- CLI.
- Automation.
- Custom profiles.
- Developer SDK.
- Additional platform adapters.
- Community contribution infrastructure.

Deliverable: extensible open-source platform.

---

# PART V — QUALITY AND ACCEPTANCE CRITERIA

## 15. Performance

Performance requirements are provisional targets, not demonstrated results.

| Metric | Initial target |
|---|---|
| LAN discovery | Under 5 seconds on a healthy network |
| Device pairing | Under 60 seconds |
| Transfer throughput | At least 70% of measured network baseline |
| Resume reliability | Resume interrupted large-file transfers |
| File integrity | 100% successful verification |
| Input latency | P95 below 25 ms under defined LAN test conditions |
| Memory consumption | Target under 150 MB idle for core + GUI |
| Idle CPU utilization | Target under 2% on the reference machine |

Performance tests must document hardware, operating system, network conditions and test methodology.

The transfer-throughput target should be measured against an equivalent network baseline, not an arbitrary advertised network speed.

## 16. Reliability

Required tests:

- Device disconnects during transfer.
- Network interruption.
- Computer sleep and wake.
- Application restart.
- Duplicate device discovery.
- Invalid pairing request.
- Corrupted data chunks.
- Disk-space exhaustion.
- Filename collisions.
- Permission revocation during a session.

## 17. Testing Matrix

Initial matrix:

| Sender | Receiver | Priority |
|---|---|---|
| Ubuntu GNOME Wayland | Windows 11 | P0 |
| Windows 11 | Ubuntu GNOME Wayland | P0 |
| Ubuntu X11 | Windows 11 | P1 |
| Ubuntu Wayland | Ubuntu Wayland | P1 |
| Windows 11 | Windows 11 | P1 |
| macOS | Windows / Linux | P2 |

Testing must be bidirectional.

## 18. Definition of Done

A module is not considered complete merely because it works on the developer's machine.

Each module must have:

- Documented API.
- Unit tests.
- Integration tests where applicable.
- Error handling.
- Logging.
- Security review appropriate to its scope.
- Platform compatibility documentation.
- User-facing documentation.

---

# PART VI — COMPETITIVE POSITIONING

## 19. Existing Projects to Study

| Project | Main area | What Nexus should learn |
|---|---|---|
| Deskflow | Software KVM | Input sharing, clipboard, Wayland integration |
| Synergy 4 Dragon | KVM + file transfer | Workspace layout and integrated experience |
| RustDesk | Remote desktop | P2P, relay and remote session architecture |
| LocalSend | File transfer | Simple device discovery and transfer UX |

Important competitive observation:

Synergy 4 Dragon already provides file transfers through its layout interface, profiles and display visualization. Therefore, basic file transfer plus a visual workspace is not sufficient differentiation.

A more meaningful direction is to pursue:

1. Open-source and local-first product architecture.
2. Reliable, transparent permissions.
3. Strong Linux Wayland integration.
4. True cross-desktop file interactions where platform APIs allow them.
5. An extensible integration layer for developers.

Nexus must compete on reliability, integration, openness and user control rather than simply counting features.

---

# PART VII — PROJECT GOVERNANCE

## 20. Licensing

License selection is still open.

Candidates:

- Apache-2.0: permissive adoption and explicit patent provisions.
- MIT: lightweight and permissive.
- MPL-2.0: file-level copyleft.
- GPL-3.0: stronger copyleft.

Before selecting a license:

- Audit the licenses of third-party dependencies.
- Define contributor ownership and contribution policy.
- Document plugin distribution requirements.
- Review compatibility with any future remote desktop integrations.

No external source code should be copied into the project before its license compatibility has been reviewed.

## 21. Documentation

Required project documentation:

- README.md
- CONTRIBUTING.md
- SECURITY.md
- CODE_OF_CONDUCT.md
- ARCHITECTURE.md
- PROTOCOL.md
- DEVELOPMENT.md
- INSTALLATION.md
- TROUBLESHOOTING.md
- PLATFORM_SUPPORT.md

## 22. Release Strategy

Suggested releases:

| Release | Scope |
|---|---|
| 0.1.0 | Device discovery and pairing |
| 0.2.0 | File and folder transfer |
| 0.3.0 | Workspace layout |
| 0.4.0 | Keyboard and mouse sharing |
| 0.5.0 | Clipboard |
| 0.6.0 | Remote desktop prototype |
| 1.0.0 | Stable integrated platform |

Release numbers represent development milestones, not fixed delivery dates.

---

# PART VIII — INITIAL TECHNICAL DECISIONS

## 23. Decisions for Version 0.1

| Decision | Current proposal |
|---|---|
| Project codename | Nexus |
| Architecture | Modular core + platform adapters |
| Primary language | Rust |
| Desktop framework | Tauri 2 |
| Frontend | React + TypeScript |
| First operating systems | Ubuntu + Windows 11 |
| First networking scope | LAN |
| Primary transport | QUIC |
| Device discovery | mDNS |
| Authentication | Cryptographic device identity |
| File integrity | BLAKE3 |
| Remote desktop | Deferred |
| Cloud dependency | None required |
| Plugin architecture | Planned from the beginning |

## 24. Unresolved Technical Questions

These questions must be investigated rather than assumed:

1. How reliably can native drag-and-drop cross operating-system desktop boundaries on Wayland and Windows?
2. Which Wayland compositor and portal versions should be officially supported?
3. What is the best architecture for seamless input capture and injection across all supported operating systems?
4. How should clipboard file formats and directory references be negotiated across operating systems?
5. What is the most reliable way to handle direct peer-to-peer connectivity beyond a local network?
6. Should remote desktop eventually use an independent implementation or an optional integration with an existing engine?

## 25. Immediate Next Steps

The implementation should begin with a small, independently testable vertical slice.

**First milestone:**

1. Initialize the Rust workspace.
2. Create the Tauri desktop shell.
3. Implement the Nexus daemon.
4. Discover another device using mDNS.
5. Pair two devices securely.
6. Establish a QUIC connection.
7. Transfer a file and a directory.
8. Verify integrity and measure throughput.

Only after this milestone should the project expand into full input sharing and native cross-desktop drag-and-drop.

---

**End of PRD & TAS v0.1.0**

*This document is an initial engineering proposal. Technical feasibility, platform compatibility, security assumptions, licensing and competitive positioning must be validated during implementation.*
