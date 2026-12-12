# Input sharing (KVM) and remote desktop

Both features are built into the agent. They use the same trusted QUIC
connections as file transfer, but each one needs its **own permission**,
which the user of the controlled machine grants per device. Pairing does
not grant any of them. Measured results are in
[RESULTS.md](../performance/RESULTS.md); platform status is in
[PLATFORM_COMPATIBILITY.md](../platform/PLATFORM_COMPATIBILITY.md).

| Permission  | Lets the other device…                                  | Checked                             |
|-------------|---------------------------------------------------------|-------------------------------------|
| `INPUT`     | drive this mouse and keyboard when its pointer crosses an edge (KVM) | at `InputOpen`, and live          |
| `CLIPBOARD` | exchange copied text over a KVM link                    | on every clipboard message          |
| `SCREEN`    | watch this screen                                       | at `RemoteOpen`, and live           |
| `REMOTE`    | use this mouse and keyboard *while watching*            | at `RemoteOpen`, and live           |

"Live" means that removing the permission, or revoking the device, ends a
running session at once. Any keys or buttons the peer still holds down are
released.

## Input sharing (Input Leap–style)

- **Crate `noosync-input`.** Platform-neutral events are used throughout: keys are USB HID usages and buttons are evdev codes. The crate also holds the edge and layout logic (`VirtualCursor`) and the backends:
  - **Linux:** the XDG InputCapture portal plus libei for capture; the RemoteDesktop portal for injection and the clipboard.
  - **Windows:** low-level hooks for capture, `SendInput` for injection, and a clipboard listener.
- **Controlling side.** When the pointer hits an edge that has a configured neighbour, capture activates. A virtual cursor then tracks the pointer in the neighbour's coordinates. Pushing past the edge you came from hands control back.
- **Controlled side.** Only one controller at a time. A `PressedTracker` releases everything on leave, on disconnect, after 1.5 s without a keepalive, and when the permission is removed.
- **Emergency release.** `Ctrl+Alt+Shift+Esc` on the controlling machine.

## Remote desktop (RustDesk/TeamViewer–style)

```
host (shares its screen)                          viewer
 capture thread ─latest frame─▶ encoder thread       desktop app window
  (GDI / test pattern;           (BGRA→I420 SIMD,      ▲ decode H.264 (OpenH264)
   PipeWire planned)              OpenH264 H.264)      │ newest picture → texture
                     │ 1 packet slot                   │
                     ▼                               local attached socket
               video writer ── QUIC bi-stream ──▶ agent relay (allow-list)
 input injector ◀── control loop ◀───────────────── input, acks, key-frame req.
```

**Flow control without queues.** The host encodes a new frame only when the network writer has taken the previous packet. While the link is slow, the capture source keeps overwriting the "latest frame" slot, so frames are skipped and never queued, and latency stays bounded by about one frame in flight. A frame is never dropped *after* encoding, because H.264 P-frames depend on their predecessors; dropping one would corrupt the picture until the next key frame. This design is why video uses a reliable stream rather than QUIC datagrams: on LAN and Tailscale, head-of-line blocking costs less than the corruption and repair machinery that unreliable video would need.

**Sessions:**
1. The viewer app opens a dedicated local connection to its own agent (`ClientMessage::Attach`, with the same token check as every API call).
2. The agent connects to the host and sends `RemoteOpen`.
3. The host requires `SCREEN`. By default it also asks its user (`remote.ask = true`), and the request is declined after 60 s without an answer.
4. Control is granted only with `REMOTE` and only if the shared input injector is free. Otherwise the session is view-only and the viewer is told why.
5. While a session runs, the host app shows a banner with **Disconnect**. Every start and end goes to the audit log.

**Viewer input.**
- Pointer positions are mapped from the scaled picture into the host's desktop coordinates. Backends position the pointer absolutely when they can (Windows) and use the deltas otherwise.
- Keys are sent by physical position, as HID usages.
- Modifiers are tracked from state changes. Copy, cut and paste shortcuts, which egui consumes, are re-synthesised.
- Losing focus or closing the window releases everything held down.
- Shortcuts the viewer's OS handles itself (Alt+Tab, the Windows key) stay on the viewer.

**Settings** (`[remote]` in `config.toml`, `noosync remote …`, app): `ask`, `ask_timeout_secs`, `max_fps` (default 30), `bitrate_kbps` (default 8000), `keyframe_secs` (default 10). A viewer can ask for less (`RemoteQuality`) but never for more than the host allows.

### Current limits (honest list)
- **Linux host capture is not implemented yet.** It needs the ScreenCast portal plus PipeWire, and building that requires `libpipewire-0.3-dev`, `pkg-config` and `clang`. Linux can already *view* and *control* other machines.
- **Windows capture uses GDI `BitBlt`**, which works everywhere. DXGI Desktop Duplication (GPU copy, dirty regions) is the planned faster path.
- **The secure desktop cannot be captured or controlled** by a user-level process (UAC prompts, lock screen); the agent would need to run as a service for that.
- **No audio, file drag-and-drop into the viewer, multi-monitor selection, or hardware encoders yet.**
- **The latency shown is measured on the host**: capture → decoded on the viewer → acknowledgement received back at the host. It is an upper bound on the true end-to-end latency, because it includes one extra network trip back.
