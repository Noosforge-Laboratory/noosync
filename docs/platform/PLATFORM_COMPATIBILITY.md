# Platform compatibility

**Legend:** ✅ tested on real hardware/OS in this repository's validation ·
🧪 covered by automated tests on Linux only · ⚠️ implemented, never built or
run on that platform · ❌ not implemented · ↔ independent of the display server (same code and binary as the tested Linux column).

Linux has been tested on real hardware. On 13 December 2026 Windows 11 was tried with one PC; see
[RESULTS.md](../performance/RESULTS.md). The Windows column below is older than that test. macOS has not been built.

| Capability | Linux (Wayland, GNOME) | Linux (X11) | Windows 10/11 | macOS |
|------------|-----------------------|-------------|---------------|-------|
| Agent (`noosyncd`) runs | ✅ Ubuntu 26.04, kernel 7.0 | ↔ no display dependency; not run in an X11 session | ⚠️ | ⚠️ |
| Agent in containers | ✅ Docker (debian:trixie-slim), see performance/RESULTS.md | — | — | — |
| CLI | ✅ | ↔ | ⚠️ | ⚠️ |
| Desktop app | ✅ GNOME Wayland, dark + light | ⚠️ X11 backend compiled in, not run | ⚠️ | ⚠️ |
| Local IPC | ✅ Unix socket | ↔ | ⚠️ named pipe code, never compiled for Windows | ⚠️ Unix socket |
| mDNS discovery | ✅ | ↔ | ⚠️ (firewall prompt expected) | ⚠️ (local network permission on macOS 15+) |
| Pairing / QUIC sessions | ✅ | ↔ | ⚠️ | ⚠️ |
| File/folder transfer, resume | ✅ | ↔ | ⚠️ Windows path rules are unit-tested on Linux 🧪 | ⚠️ |
| File drag and drop into the window | ⚠️ implemented via winit; not exercised by an automated test | ⚠️ | ⚠️ | ⚠️ |
| Input sharing, clipboard, remote desktop (product) | ❌ | ❌ | ❌ | ❌ |
| Phase 0 spikes: display enumeration, pointer injection, pointer capture, clipboard read/write | ✅ GNOME 50 (see [PHASE0_FEASIBILITY.md](PHASE0_FEASIBILITY.md)); keyboard not verified | — | — | — |

## Known platform notes
* **Windows:** cross-compilation needs `mingw-w64` (not installed on the
  build machine at the time of writing), or build natively with MSVC.
  Windows Defender Firewall will ask to allow UDP 47820 and mDNS (UDP 5353)
  on first start. See [WINDOWS_TEST_PROCEDURE.md](WINDOWS_TEST_PROCEDURE.md).
* **macOS:** the app must be granted "Local Network" access for mDNS
  (macOS 15+). Not built yet.
* **Wayland:** no special permissions are needed for discovery and
  transfer. Future input/screen features will need portals (see
  TECHNICAL_DECISIONS.md).
* **Multi-homed hosts / Docker:** discovery advertises bridge addresses too;
  dialing tries several in parallel, so the device list may show a
  `172.x` address first even when the LAN address is used.
