# Troubleshooting

Start with `noosync status` and `noosync devices`; for more detail run the
agent with `RUST_LOG=noosync=debug noosyncd`.

## "The Noosync agent is not running" / CLI says it cannot connect
* Start it: `noosyncd` (or the *Start agent* button, which needs `noosyncd`
  next to `noosync-desktop`).
* "another agent is already running": only one agent per user (per
  `NOOSYNC_HOME`) is allowed. Use `noosync shutdown`, or stop the old process.
* If you set `NOOSYNC_HOME` for the agent, set the same value for the CLI
  and the desktop app.

## The other device does not appear
* Both agents must be on the same network segment: mDNS (UDP 5353,
  multicast) does not cross routers, and many guest/public Wi-Fi networks
  block client-to-client traffic.
* Firewalls must allow UDP 5353 (mDNS) and UDP 47820 (Noosync) on trusted
  networks. On Ubuntu with ufw: `sudo ufw allow 5353/udp` and
  `sudo ufw allow 47820/udp`.
* Discovery is optional: pair by address instead, `noosync pair 192.168.1.20:47820`
  or *Devices → Connect manually*.
* Check `noosync status`: "Discovery: off" means it was started with
  `--no-discovery`.

## A device shows a `172.x` or other unexpected address
Hosts with Docker, VPNs or several network adapters advertise every
address. Noosync tries several addresses in parallel and uses the first one
that authenticates, so this is normally harmless.

## Pairing fails or the codes differ
* **Codes that differ mean the connection is not direct. Do not confirm.**
  Cancel, and check that you selected the right device and network.
* "rate limited": more than 10 pairing requests per minute, or 3 pending
  requests. Wait a minute.
* Each attempt has a new code, and a request expires after 60 s.

## Transfers
| Symptom | Cause / fix |
|---|---|
| "not authorized" | The devices are not paired (or trust was revoked) on the **receiving** side. Pair again. |
| "Waiting for approval" for a long time | The receiver has not accepted yet; offers expire after 5 minutes. Enable *Auto-accept* for devices you trust. |
| "Queued" | More outgoing transfers than `max_active_transfers` (default 3); it starts when one finishes. |
| "Reconnecting" | The connection dropped; Noosync retries with backoff (up to 30 s between attempts) and resumes where it stopped. |
| "refused by receive policy" | The receiver limits file size or file types: see `noosync status` on that device. |
| "not enough disk space" | The receiver needs the remaining size plus a small margin free. |
| "unsafe or invalid path" | A name is not valid on the receiving OS (e.g. `a:b.txt` or `CON` on Windows). Rename it on the sender. |
| A received folder is called `name (1)` | Something named `name` already existed; Noosync never overwrites files. |
| Leftover `.noosync-partial` folder | An interrupted transfer that can still resume. It is removed on completion or cancel; delete it only if you do not want to resume. |
| Slow transfers | Check *Settings → Upload limit*. Wi-Fi and USB disks are common bottlenecks. |

## Desktop app
* Blank window or crash at start on Linux: the app needs OpenGL (Mesa). Try
  `WAYLAND_DISPLAY= noosync-desktop` to force X11/XWayland and report the log.
* The *Send files…* dialog does not open: it uses `xdg-desktop-portal`;
  install `xdg-desktop-portal-gnome` (or `-kde`) or use drag and drop / the CLI.

## Reset
Stop the agent and delete the data directory (see INSTALLATION.md).
Deleting `identity/` creates a new device ID, and every other device must
pair again.
