# Phase 0 feasibility report — GNOME Wayland (PRD §14)

**Date:** 12 December 2026 · **Machine:** Ubuntu 26.04.1, GNOME Shell 50.1
(Wayland), xdg-desktop-portal 1.21.1, xdg-desktop-portal-gnome 50.0,
libei 1.5.0, two monitors (Samsung 24" on DP-1 at (0,0), built-in eDP-1
at (1920,0), both 1920×1080, scale 1).

Code: [`spikes/phase0`](../../spikes/phase0) (throwaway, outside the
product workspace). Every result below was observed on this machine during
the session; items marked *not verified* were not observed.

## Portal and protocol availability

| Interface | Available | Notes |
|---|---|---|
| `org.freedesktop.portal.RemoteDesktop` | v2, device types keyboard/pointer/touchscreen | input injection |
| `org.freedesktop.portal.InputCapture` | v1, capabilities 15 | input capture for KVM |
| `org.freedesktop.portal.Clipboard` | v1 | clipboard, tied to a RemoteDesktop session |
| `org.freedesktop.portal.ScreenCast` | v5 | screen capture (not tested) |
| `org.gnome.Mutter.DisplayConfig` | yes | monitor layout, no permission needed |
| Wayland `ext_data_control_manager_v1` / `zwlr_data_control_manager_v1` | **not offered** | no background clipboard access through Wayland |
| Wayland `zwlr_virtual_pointer_manager_v1` / `zwp_virtual_keyboard_manager_v1` | **not offered** | no input injection through Wayland |

**Conclusion:** on GNOME, every privileged feature must go through the
portals. Wayland-protocol shortcuts used by wlroots-based tools do not
exist here.

## Results

### 1. Display enumeration — feasible ✅
`org.gnome.Mutter.DisplayConfig.GetCurrentState` returned, in 16 ms and
without a permission prompt: connector, vendor/product, human name,
built-in flag, current mode (1920×1080 @ 60.00/60.03 Hz), logical position,
scale, transform, primary flag, and layout mode (logical pixels). That is
everything the layout editor (PRD §5.2) needs. It is GNOME-specific: KDE
needs its own adapter (KScreen D-Bus or `wl_output` + `xdg_output`, also
offered here as `zxdg_output_manager_v1` v3).

### 2. Input injection (remote input) — feasible ✅
RemoteDesktop portal, pointer device, `NotifyPointerMotion`:
* A GNOME consent dialog appeared; access was granted 4.6 s after the
  request (human time).
* 100 relative motion events moved the real cursor along a 200 px square,
  **confirmed visually by the user**.
* D-Bus call round trip: p50 0.77 ms, p95 2.2 ms, max 7.1 ms.
* *Not tested:* keyboard injection, absolute motion, the libei
  (`ConnectToEIS`) injection path (expected to be lower overhead than one
  D-Bus call per event), persisting consent with a restore token.

### 3. Input capture (software KVM) — feasible ✅ for the pointer
InputCapture portal + libei receiver (`reis` crate):
* Zones reported = both monitors. A pointer barrier on the outer right
  edge (x = 3840, y 0..1079) was accepted; barriers *between* monitors are
  rejected by design.
* Pushing the pointer against the barrier **activated capture** (3 rounds);
  the compositor created "captured relative pointer" and "captured
  keyboard" EI devices; rounds 2–3 delivered **435 and 497 relative
  motion events** (≈ 90 Hz while moving) while the local cursor stayed
  put; `Release` with a cursor position returned control every time.
* **Keyboard capture: not verified** (the device was created; no key
  events were received during the test).
* **Lesson (cost two failed runs):** the EI seat must be bound
  (`bind_capabilities`) as soon as it is announced, **before** activation.
  If EI events are only processed after activation, no capture happens.
  The product must drive the EI connection continuously.
* The consent dialog has no parent window ("Failed to associate portal
  window with parent window") and can end up behind other windows: once it
  sat unanswered for 120 s. The product should pass a parent window
  identifier and tell the user a dialog is waiting.
* Known upstream limitation (ashpd docs, GNOME 46): barriers cannot be
  changed after enabling a session without recreating it. Not re-tested on
  GNOME 50.

### 4. Clipboard without focus — feasible ✅ (through the portal)
Clipboard portal on a RemoteDesktop session:
* **Read:** after the user copied text in another app, the
  `SelectionOwnerChanged` signal arrived and `SelectionRead` returned the
  text (42 bytes) in 1.0 ms. Quirk: the signal's MIME list was **empty** on
  GNOME 50, so the product must request `text/plain;charset=utf-8`
  directly instead of trusting that list.
* **Write:** after `SetSelection`, another application (`wl-paste`)
  received exactly our text in 44 ms. GNOME itself requests the new
  selection immediately (two transfer requests were served), so the
  product must answer *every* `SelectionTransfer`, not just the first.
* Cost: clipboard sync needs a RemoteDesktop session, so users see a
  "remote interaction" consent dialog even if they only want clipboard
  sync. That is a UX problem to solve (wording, restore tokens).
* *Not tested:* images, file lists (`text/uri-list`), loop prevention.

### 5. QUIC throughput, large files — done earlier ✅
See [RESULTS.md](../performance/RESULTS.md): 77 % of a raw-QUIC baseline on
loopback, 2 GiB transfer resumed after SIGKILL.

### 6. Drag and drop across desktops — not evaluated
No cross-desktop drag prototype yet (PRD UX item 2). In-window drop exists.

## Not covered (needs other machines)
* **Windows 11:** `SendInput`, Raw Input / low-level hooks, clipboard API,
  Desktop Duplication / Graphics Capture. No Windows machine was available;
  nothing was run.
* **KDE Plasma, X11 sessions, macOS:** not tested.
* **End-to-end input latency** (capture on A → network → inject on B,
  PRD target P95 < 25 ms): needs two machines. Measured building blocks:
  capture delivers events at the mouse's rate; injection call p95 2.2 ms;
  loopback QUIC RTT ≈ 0.2–0.3 ms.

## Exit criterion (PRD Phase 0)
"The project has demonstrated the major OS integrations required for the
first product release." For **Ubuntu GNOME Wayland**: display enumeration,
pointer injection, pointer capture and two-way clipboard are demonstrated;
keyboard capture and injection still need to be confirmed. For
**Windows 11**: not demonstrated. **Phase 0 is therefore met for the Linux
side only**, pending one keyboard re-test.

## Recommendations for Phase 3–4 design
1. Linux adapter = portals + libei (`ashpd` + `reis`), one long-lived
   RemoteDesktop session per enabled peer plus one InputCapture session.
   Request restore tokens (`PersistMode`) so users approve once.
2. Keep the EI connection serviced by a dedicated task from session start.
3. Edge-to-device mapping comes from the Mutter layout (GNOME) and the
   peer's layout; barriers only on outer edges.
4. Clipboard: serve all transfer requests; request text MIME types
   directly; add loop prevention via content hashing and an origin tag.
5. A safety release for capture (hotkey + timeout on lost connection) is
   mandatory: during capture the local machine has no pointer.
