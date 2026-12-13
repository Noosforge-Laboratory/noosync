# Running Noosync in an organisation

This guide is for administrators who install Noosync on computers they
manage. It covers the organisation policy, logs, diagnostics, the audit
trail, the network, and what is not available yet.

Status markers: **Tested** means it was run on real machines or in the
automated test suite. **Untested** means it is written but not run yet.

## 1. Install

| Platform | How | Notes |
|---|---|---|
| Ubuntu (GNOME, Wayland or X11) | `cargo build --release -p noosync-agent -p noosync-desktop -p noosync-cli`, then `scripts/install-linux.sh` | Per-user systemd service `noosyncd.service`. Tested on Ubuntu with GNOME 50 Wayland. |
| Windows 11 | `scripts/build-windows.sh` (cross build), copy `dist/windows/` to the PC, run `install-windows.ps1` | The agent starts at logon in the user's session, at normal (not elevated) level. Tested on one Windows 11 PC. |

The agent runs **per user** because input sharing, screen capture and sound
need the user's desktop session. There is no system service, MSI package or
signed installer yet (see section 8).

## 2. Organisation policy

An administrator can restrict what Noosync may do on a computer with a
policy file. Users cannot change or bypass it from Noosync: the agent applies
it every time it reads settings or checks a permission.

| Platform | Location |
|---|---|
| Linux | `/etc/noosync/policy.toml` |
| Windows | `%ProgramData%\Noosync\policy.toml` (usually `C:\ProgramData\Noosync\policy.toml`) |

The policy can only **take freedom away**. Nothing in it grants a permission.
The user's own settings are kept, and they come back if the policy is removed.

### Rules

```toml
# Shown to users next to locked settings.
organization = "Example Ltd IT"

# Capabilities no device may hold here, even if the user granted them:
# INPUT (control this mouse and keyboard), CLIPBOARD, TRANSFER, FILESYSTEM,
# SCREEN (view this screen), REMOTE (control it while viewing), AUDIO.
deny_capabilities = ["REMOTE", "AUDIO"]

# If not empty, only these device IDs may pair or connect
# (`noosync status` prints a computer's ID).
allowed_devices = [
  "CSGMJFZZH7V7DM2LTJ6OY3ZME4HVIJDFSMSOGHFISS4MUZ5WXDEQ",
]

require_transfer_approval = true   # no auto-accept: every incoming transfer is confirmed
forbid_own_device = true           # the "my device: allow everything, never ask" mark is unavailable
require_remote_approval = true     # remote sessions hosted here always ask the local user
disable_kvm = false                # true: this computer may not drive other devices
disable_link_auto_open = true      # links from other devices are never opened automatically
disable_discovery = false          # true: no mDNS; devices are added by address only

max_file_size = 2147483648         # bytes, 0 = no policy limit (the stricter of user and policy wins)
max_transfer_size = 0
blocked_extensions = ["exe", "msi", "bat", "cmd", "ps1", "vbs", "scr"]   # added to the user's list
download_dir = "D:\\Noosync"       # received files always go here
```

Behaviour (each item is covered by an automated test unless marked):

- **A denied capability** disappears from every device. The app shows its
  checkbox greyed out with "Locked by your organisation's policy". Requests
  that need it are refused.
- **A device outside `allowed_devices`** is refused before the user is even
  asked to pair, and its existing connections are refused. The attempt is
  written to the audit log (`pairing_refused_by_policy`).
- **Locked settings** (download folder, input sharing, clipboard sync,
  "ask before remote sessions") are greyed out in the app. Changing them
  from the CLI gives an error that names the organisation.
- **Misspelt or invalid file:** the agent **does not start**, and the
  error names the file and the problem. It never runs unrestricted when a
  policy was meant to apply. Check a file before you deploy it:

  ```
  noosync policy check policy.toml
  ```

- **Policy changes** take effect when the agent restarts: log off and on, or
  restart `noosyncd.service` on Linux.
- **Seeing the policy:** `noosync policy` and `noosync status` show the
  rules in force. The app shows a "Managed by …" banner on the Overview,
  Workspace and Settings pages.

### Protect the file

Only administrators may be able to write the policy file.

Linux:

```
sudo install -d -m 755 /etc/noosync
sudo install -m 644 policy.toml /etc/noosync/policy.toml
```

Windows (elevated PowerShell). By default users can create files under
`C:\ProgramData`, so set the folder's permissions explicitly:

```
New-Item -ItemType Directory -Force C:\ProgramData\Noosync | Out-Null
Copy-Item policy.toml C:\ProgramData\Noosync\policy.toml
icacls C:\ProgramData\Noosync /inheritance:r /grant:r "SYSTEM:(OI)(CI)F" "Administrators:(OI)(CI)F" "Users:(OI)(CI)RX"
```

*Untested:* the `icacls` line has not been run on the test PC yet.

## 3. Logs

The agent writes its log to a file. When the file reaches 10 MiB it is
rotated, and 5 older files are kept, so it never uses more than about 60 MiB.

| Platform | Folder |
|---|---|
| Linux | `~/.local/share/noosync/logs/` (`noosyncd.log`, `noosyncd.log.1` … `.5`); the systemd journal also has everything: `journalctl --user -u noosyncd` |
| Windows | `%LOCALAPPDATA%\Noosync\noosync\data\logs\` |

The log files can be read only by their user on Linux (mode 600). The level
can be changed with the `RUST_LOG` environment variable (for example
`RUST_LOG=debug`).

## 4. Diagnostics for support

```
noosync diag            # writes noosync-diag-<time>.txt in the current folder
noosync diag --out D:\support
```

The report contains:

- versions and OS;
- folders;
- the policy;
- `config.toml`;
- agent status;
- devices (IDs, names, permissions, addresses);
- input sharing, remote desktop and sound state;
- the last 20 transfers (file names and sizes);
- the last 100 audit events;
- the last 400 log lines.

It never contains the device's private key, the local API token or file
contents. It is **not sent anywhere**: the user looks at it and passes it on
themselves. `diag` works even when the agent is not running.

## 5. Audit trail

Security-relevant events are stored in the local database. They include:

- pairing, pairing refused or failed;
- revoke;
- permission changes;
- the own-device mark and auto-accept;
- remote sessions;
- name changes.

```
noosync audit --limit 500            # newest first, UTC times
noosync audit --limit 5000 --csv > audit.csv
noosync audit --json
```

The CSV export quotes fields as needed. It also prefixes values that start
with `=`, `+`, `-` or `@`, so a spreadsheet does not run a device name as a
formula.

## 6. Network

| Port | Use |
|---|---|
| UDP 47820 | Noosync (QUIC, TLS 1.3, mutual device authentication) |
| UDP 5353 | mDNS discovery (optional; turn it off with `disable_discovery`) |

- Noosync has no cloud service and no account, and makes no outgoing
  connection except to paired devices.
- Every connection is encrypted and authenticated with each device's key.
- A device found on the network is never trusted until both users confirm
  the same pairing code.
- It works over VPNs such as Tailscale: each agent reports all its
  addresses, VPN ones included.
- **After sleep or a network change** the agent notices within about
  3 seconds. It drops connections that went dead, announces its new
  addresses and reconnects input sharing at once. Transfers resume where
  they stopped. *Untested on real hardware:* the detection logic has unit
  tests, but a real sleep/wake cycle has not been run yet.

## 7. Checking dependencies

`cargo deny check` checks the licences of every dependency against an
allow-list (permissive licences, plus MPL-2.0 for one unmodified crate). It
also checks RustSec security advisories, banned or duplicate crates, and
crate sources. The configuration is `deny.toml`.

On 13 December 2026 the check passed with no advisories, after updating
`time` (RUSTSEC-2026-0009) and `zbus_xml`, which removed the vulnerable
`quick-xml` 0.38 (RUSTSEC-2026-0194 and RUSTSEC-2026-0195). CI runs the
check on every push (`.github/workflows/ci.yml`; *untested:* the workflow
has not run on GitHub yet).

## 8. Not available yet

Do not plan around these:

- central management (pushing policy or seeing devices from a server);
- MSI / Group Policy (ADMX) / Intune packages;
- code-signed binaries;
- a system service mode;
- single sign-on;
- automatic updates;
- macOS;
- a relay for devices that cannot reach each other directly.

The H.264 encoder (OpenH264) is compiled from source. Check the patent
licensing position for your country before distributing builds in a
commercial setting.
