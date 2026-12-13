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
- **Controlled side.** Several devices may drive this one at once: a neighbour on each side, plus a remote viewer with control. They share one OS injector (started on first use; a second device waits for the same OS dialog instead of opening another one). Each session has its own `PressedTracker`, which releases only that session's keys and buttons: on leave, on disconnect, after 1.5 s without a keepalive, and when the permission is removed. Before this, the first neighbour's background link held the injector for as long as it was up, so a second device, or a remote-control session from the same device, was refused as "busy". Test: `two_devices_can_drive_one_from_both_sides` (mock OS).
- **Emergency release.** `Ctrl+Alt+Shift+Esc` on the controlling machine.
- **Layout.** Each neighbour sits on an edge *zone*: `edge` plus `start..end` (fractions of the desktop's extent along it), so two devices can share one side. On Linux only the zone gets a pointer barrier; on Windows the hook only fires there. Entering maps the zone onto the whole facing edge of the other device, and returning maps back. The Workspace screen draws this computer's real monitors and each neighbour's (learned from its input link); devices are dragged from a tray onto any edge, snapping to corners and halves, and dropped on the tray to remove. CLI: `noosync kvm place <device> left --from 50 --to 100`.
- **Pointer settings** for other devices: speed and scroll multipliers (0.1–10×) and reversed ("natural") scrolling. CLI: `noosync kvm pointer --speed 1.5 --scroll 2 --invert on`.
- **Clipboard text** syncs both ways while an input link is up and both sides granted `CLIPBOARD`; granting it on a live link starts sync at once.

## Workspace page

The Workspace page shows one row per paired device:
- its position around this screen;
- whether this computer can drive it now (`ready`, `driving now`, or why not);
- whether it may drive this one (the `INPUT` permission, toggled in place) and whether its link is up;
- whether the clipboard syncs with it (the `CLIPBOARD` permission and a link that is up).

Under the table it shows the last clipboard activity: what was sent or received (type and size, never the content), from or to which device, and how long ago. The clipboard travels on the mouse and keyboard links, so the page warns when clipboard sync is on but no link is up. The agent reports this as `clipboard_peers` and `clipboard_last` in `KvmInfo`.

## Links ("send this tab")
`noosync link <device> <url>`, or "Send link…" on a device in the app. The receiver needs to have granted `TRANSFER`. Only `http(s)` URLs without whitespace or control characters, at most 4 KiB, are accepted. The receiver **only shows** the link (app banner with Open / Copy / Dismiss; `noosync links`). Nothing is opened automatically. The newest 50 are kept in memory, and sending and receiving are audited.

## Windows screen capture: DXGI first, GDI as fallback
- **The Windows host now captures with DXGI Desktop Duplication** (`crates/screen/src/win_dxgi.rs`).
  - Every monitor of the primary GPU is duplicated. A monitor's picture is copied only when the GPU reports a new one.
  - The cursor is still drawn with GDI on top, from a clean copy, so pointer-only moves also send a frame.
- **GDI `BitBlt` stays as the fallback.** It is used when:
  - duplication fails (secure desktop/UAC, display mode change): DXGI is retried every 0.5–2 s;
  - a monitor is rotated;
  - the monitors span more than one GPU.
- **A 1 ms system timer (`timeBeginPeriod(1)`) is held while capturing.** Windows' default 15.6 ms sleep step had turned a 60 fps gap (16.7 ms) into 31 ms, which capped the GDI path at 30 fps.
- **Defaults are now 60 fps and 20 Mbit/s** for sessions hosted here; both machines are set to that.
- **Choosing screens again:** on Linux, `noosync remote reset-screens` (or the Settings button "Choose shared screens again…") forgets the portal's choice, so the next session asks which monitors to share.
- **Viewer:** F11 or the "Full screen" button. F11 is not forwarded to the host.

Measured, the laptop viewing the PC (`noosync view NHUT-NGUYEN --fps 60`, 1920×1080, 13 Dec 2026):

| Capture | Screen | Result |
|---|---|---|
| GDI (before) | idle | 30.4 fps, encode ≈ 8.5 ms, capture→decoded→ack p50 14.3 ms / p95 16.1 ms |
| GDI + 1 ms timer | idle | 30.2 fps: still 30, so GDI itself was the limit |
| DXGI | idle | 8 frames in 10 s: frames are sent only on change, as intended |
| DXGI | test window repainting every 10 ms | **52.4 fps** (55–57 fps in most seconds), 0.94 Mbit/s, encode 11–24 ms, capture→decoded→ack p50 26.5 ms / p95 29.4 ms |

The GDI fallback after a UAC prompt was not exercised.

## Dock and moving a browser tab
- **Dock:** the app's sidebar has a "Dock" button (or start the app with `noosync-desktop --dock`). It opens a small always-on-top window with one tile per paired device.
  - Dropping files on a tile sends them to that device; own devices accept without a prompt.
  - GNOME Wayland may ignore "always on top".
- **Moving a tab:**
  1. In the browser, press Ctrl+L then Ctrl+C to copy the page address.
  2. Click "Send copied link" on the device's tile, or run `noosync tab <device>`.
  3. The page opens on that device straight away (own devices), and is not left in its list of offered links.
  - The address comes from the text clipboard that clipboard sync watches, and only http(s) addresses are accepted.
- **Measured:** the laptop copied `https://example.com/?noosync-tab-test` with `wl-copy`, then ran `noosync tab NHUT-NGUYEN`. Chrome processes started on the PC within 4 s, and the PC's link list showed the link from may-chinh.
- **Not yet checked by hand:** the dock window itself (look, dropping onto it). Its drop sends through the same request as the main window's drop area.

## Dragging files, links and tabs between the machines
- **PC → laptop, across the screen edge.**
  - Drag a file from Explorer, a link, or a browser tab's address-bar icon to the edge where the laptop is.
  - While the left button is held the pointer does not cross. Instead a small "Drop here" window appears at the edge under the pointer (OLE `IDropTarget`, `crates/input/src/win_catcher.rs`).
  - Dropping there sends it on:
    - files as a normal transfer (own devices accept without a prompt);
    - a web address opens in the laptop's browser;
    - other text lands on the laptop's clipboard.
  - The window disappears when the button is released elsewhere.
  - A browser tab dragged by its strip cannot be caught by any program (the browser handles that itself). Drag the icon left of the address, or any link.
- **Laptop → PC: the dock.**
  - GNOME Wayland gives no program the contents of a drag that leaves its windows, so the edge trick is impossible in this direction.
  - The dock is a small X11 window, running through XWayland (`apps/desktop/src/dock_x11.rs`). It speaks XDND itself and asks to stay above other windows.
  - Drop files, links or a tab's address-bar icon on a device's tile. Clicking a tile sends the copied link.
  - The toolkit's own window could not do this: winit has no drag and drop on Wayland, and on X11 it only takes local files.
- **The dock on Windows** registers its own OLE drop target, so it also takes links and text, not only files.
- **Measured (13 Dec 2026):**
  - **XDND drop on the laptop dock:** the test tool `apps/desktop/examples/xdnd_source.rs` acted as a drag source and dropped `https://example.com/?noosync-dock-drop-test` on the tile. The dock accepted it, the PC logged `link_received`, and Chrome started on the PC.
  - **OLE drag to the PC's left edge, link:** a WinForms `DoDragDrop` source was driven by synthetic mouse input to the laptop's zone (left edge, 90–100%). The catcher took the drop (`effect: Copy`), and the laptop logged `link_received`.
  - **OLE drag to the PC's left edge, file:** the same drive with a 3 MB file; it arrived in the laptop's Downloads/Noosync with identical SHA-256.
  - **Not yet tried by hand:** dragging from Wayland-native apps (Nautilus, Chrome) onto the X11 dock. That relies on Mutter passing Wayland drags to XWayland windows.

## Copy and paste: picture plus text
- **Problem:** copying from Office, LibreOffice or OneNote puts both a picture and text on the clipboard. Before, only the picture went across, so pasting into a text field on the other machine gave nothing.
- **Fix:** the picture and its text now travel together (`ClipboardImage.text`), and the receiver offers both.
- **Linux text format:** now taken from whichever type the copying app offers (`text/plain;charset=utf-8`, `text/plain`, `UTF8_STRING`, `STRING`), not only the first.
- **Logging:** each clipboard change sent or applied is logged with its kind and size, never its content, so a failed copy can be traced.

## Copy and paste of files and images
Clipboard sync carries text, **images** and **files** between devices that allow `CLIPBOARD`.

- **Images** travel as PNG in a `ClipboardImage` message on the input link (default limit 12 MiB).
  - **Windows** reads the registered `PNG` format, or else converts `CF_DIB` (24/32-bit) to PNG. It writes both `PNG` and a 32-bit `CF_DIB`.
  - **Linux** uses the portal's `image/png`.
- **Files** copied in Explorer (`CF_HDROP`) or Nautilus (`x-special/gnome-copied-files`, `text/uri-list`) are sent ahead at once, as a transfer with purpose `clipboard`.
  - The sender also needs `TRANSFER`. The receiver accepts it without a prompt, because `CLIPBOARD` covers it.
  - The files go to the receiver's private cache (`<data>/clipboard/<id>/`, cleaned after 24 h), not to Downloads.
  - When the transfer completes, the receiver's clipboard holds those files, so Paste in the file manager gives them:
    - Windows: `CF_HDROP` plus `Preferred DropEffect` = copy.
    - Linux: GNOME's copied-files format and a uri-list.
  - Total size limit per copy: 2 GiB (`kvm.clipboard_files_max_bytes`).
  - On Linux only local absolute `file://` paths are accepted; `..`, other hosts and NUL are refused.
- **No echo.** The fingerprint of the last applied content (files compare by name and size) stops the receiver's own clipboard change from bouncing back.

Measured on the real pair (13 Dec 2026):

| Direction | Content | Result |
|---|---|---|
| Windows → laptop | 2 files (a text file and 3 MB random data), copied with `Set-Clipboard -Path` | The laptop clipboard offered both as GNOME copied files within 6 s; SHA-256 of the 3 MB file identical |
| Laptop → Windows | 2 files (5 MB random data and a file with a Vietnamese name) | `Get-Clipboard -Format FileDropList` on Windows listed both; SHA-256 identical |
| Windows → laptop | 320×200 image from `Clipboard.SetImage` | Arrived as 320×200 RGBA PNG; colours and orientation checked by eye |
| Laptop → Windows | 240×160 PNG via `wl-copy` | `Clipboard.GetImage()` returned 240×160 with exact pixel colours on both halves |

Paste in Nautilus and Explorer by hand has not been tried yet; the clipboard contents were checked with `wl-paste` and PowerShell.

## Sound ("play its sound here")
`noosync audio listen <device>`, or "Play its sound here" on a device in the app. The source device must grant `AUDIO` ("Hear my sound"). The source captures its own speaker output: on Linux, a PipeWire stream with `stream.capture.sink` (the default output's monitor); on Windows, WASAPI loopback through `cpal`. It sends 48 kHz stereo 16-bit PCM in 10 ms chunks (~1.5 Mbit/s, no compression yet). The listener plays it through a jitter buffer that starts at 40 ms and trims above 150 ms. While the source is silent it sends empty keepalive chunks. Two devices never play each other's sound at the same time, to prevent an echo loop. Listening is saved and resumed at start, and a dropped link is retried every 3 s. Revoking `AUDIO` ends the session within 1 s.

Measured (13 Dec 2026):
- **Windows → laptop:** a 440 Hz test tone played on Windows was captured from the laptop's own output monitor (peak 0.129), with 39 ms buffered on the laptop.
- **Laptop → Windows:** a test tone played on the laptop showed up in Windows' output loopback at peak 0.143, against 0.000 with nothing playing, with 90 ms buffered on Windows.

## Reaching devices from anywhere
Each agent reports every LAN and VPN address it has, including Tailscale `100.64.0.0/10`, in `DeviceInfo.addresses`. Peers learn these on every connection and store them. When connecting, the agent dials the address that worked last, the addresses it discovered on the LAN, and every reported address, all in parallel. So a paired device is reached over Tailscale from another network without any setup.

## Installing
- **Linux:** `scripts/install-linux.sh` installs to `~/.local/bin`, adds a systemd user service tied to the graphical session, and adds an app-menu entry.
- **Windows:** `scripts/install-windows.ps1` copies the programs to `C:\noosync`, starts the agent hidden at logon (per-user Run key), and adds a Start menu shortcut.

## Files
Files dropped on a paired device's card go to that device; files dropped on a remote-desktop window go to the device shown in it. Transfers always go through the normal transfer path (permission, consent, hashing, resume). Received files are never opened or run.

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
- **Linux host capture** uses the ScreenCast portal (one monitor, cursor drawn in) and PipeWire shared-memory buffers. The first session shows the system's "share screen" dialog. The portal's restore token is kept in the data directory (`screencast.token`, mode 0600), so later sessions start without asking until the user revokes it. The capture session exists only while someone is viewing. The host reports the captured monitor's rectangle, so the viewer maps the pointer onto that monitor. Pointer control on Linux moves by deltas: at the start of a session the host pushes the pointer to the desktop's top-left corner, then moves it to the viewer's pointer, so the two stay in step. Measured (13 Dec 2026), Windows viewing the laptop (`noosync view may-chinh`): 1920x1080, started without a dialog after the first approval, encode 39–48 ms on the laptop, decode p50 7.2 ms on Windows, capture→decoded→ack p50 46 ms / p95 84 ms. The laptop screen was idle, and GNOME sends frames only when something changes, so only 4 frames arrived in 15 s. Second run, with the user active on the laptop: 106 frames in 15 s (7.1 fps on average, up to 25 fps while things moved), encode about 10 ms, decode p50 3.3 ms, capture→decoded→ack p50 17.7 ms / p95 22.5 ms. Pointer control from Windows has not been measured yet.

**Several monitors.** The portal is asked for several monitors (`multiple = true`). Each selected monitor is its own PipeWire stream. They are composed into one picture by their desktop positions; a monitor whose pixel size differs from its logical size is scaled nearest-neighbour. The host reports every shown monitor. The viewer can then show **All screens** or zoom to **Screen N**, and it maps the pointer onto the monitor shown. The selection is remembered in `screencast-all.token`; delete that file to choose again. Built and unit-tested. In the real run the user selected only one monitor, so composing two monitors has not been seen on the real machine yet.
- **Windows capture uses GDI `BitBlt`**, which works everywhere. DXGI Desktop Duplication (GPU copy, dirty regions) is the planned faster path.
- **The secure desktop cannot be captured or controlled** by a user-level process (UAC prompts, lock screen); the agent would need to run as a service for that.
- **No audio, multi-monitor selection, or hardware encoders yet.**
- **The latency shown is measured on the host**: capture → decoded on the viewer → acknowledgement received back at the host. It is an upper bound on the true end-to-end latency, because it includes one extra network trip back.

## Not built yet (requested, with what it would take)
- **Pen tablets (Wacom).** Pressure and tilt need pen injection: `InjectSyntheticPointerInput` (`PT_PEN`) on Windows. libei has no tablet support yet, so a Linux receiver would need a uinput device, which requires root. Today a tablet works like a mouse.
- **Bluetooth.** Devices are found on the LAN (mDNS) and over Tailscale. Neither Bluetooth discovery nor Bluetooth transport is implemented.
- **Dragging a file across the screen edge** (as in Synergy on Windows and macOS). This needs OS drag-and-drop source and target integration on both sides (OLE `IDropTarget` and Wayland `wl_data_device`). Today, files are sent by dropping them on the app or on a viewer window.
- **Copying files through the clipboard** (copy in Explorer, paste in Files). This needs `CF_HDROP` and `text/uri-list` support plus a transfer that starts on paste.
