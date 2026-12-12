# Windows test procedure

> **Status: NOT YET EXECUTED.** No Windows build or test has been run. Do
> not mark any Windows item as tested until this procedure has been carried
> out and the results recorded at the bottom.

## Setup
1. Windows 10 22H2 or Windows 11, x86_64. Install Rust via `rustup`
   (MSVC toolchain), *Visual Studio Build Tools* (C++ workload), CMake and
   NASM (needed by `aws-lc-sys`).
2. `git clone` the repository, then:
   ```powershell
   cargo build --release -p noosync-agent -p noosync-cli -p noosync-desktop
   cargo test --workspace
   ```
   Record the result of every test (the Unix-socket test in `crates/ipc` is
   `cfg(unix)` only; the named pipe is used instead).
3. A Linux machine on the same LAN running `noosyncd` (release build).

## Checks

| # | Step | Expected |
|---|------|----------|
| W1 | Run `target\release\noosyncd.exe` | Starts; prints device ID and port; Windows Firewall asks to allow access — allow on *private* networks |
| W2 | `noosync status` in another terminal | Shows device info (named pipe `\\.\pipe\noosync-agent-…` works) |
| W3 | Run a second `noosyncd.exe` | Refuses to start: another agent is running |
| W4 | `noosync devices` on both machines | Each sees the other within a few seconds (mDNS) |
| W5 | `noosync pair <linux device>` | Same 6-digit code on both; confirm on both; both list each other as *paired* |
| W6 | Send a folder Windows → Linux with nested dirs, an empty dir, a 0-byte file, a >2 GiB file | Completes; `sha256sum` matches on Linux |
| W7 | Send Linux → Windows a folder containing names invalid on Windows (`a:b.txt`, `CON.txt`, `name.`) | Transfer rejected before any write with a clear error |
| W8 | Send Linux → Windows a valid folder whose name already exists in Downloads | Saved as `name (1)`; original untouched |
| W9 | During a large transfer, disable Wi-Fi for 20 s, then re-enable | Transfer shows *Reconnecting*, then resumes and completes; hash matches |
| W10 | Kill `noosyncd.exe` (Task Manager) during a transfer, restart it | Transfer resumes from the partial file |
| W11 | Launch `noosync-desktop.exe` | Window opens; devices and transfers match the CLI; theme switch works |
| W12 | Drag a file from Explorer onto the window with a paired device selected | Transfer starts |
| W13 | Revoke the Linux device on Windows, then send from Linux | Linux reports *not authorized* |
| W14 | Check `%APPDATA%\Noosync\noosync\config` and `%LOCALAPPDATA%\Noosync\noosync\data` | Config, identity, SQLite DB present; no plaintext secrets beyond the device key |
| W15 | Idle resource use (Task Manager, 5 min) | Record CPU % and memory of `noosyncd.exe` and `noosync-desktop.exe` |

## Results
_Not run._ Record: date, Windows version/build, hardware, each check's
pass/fail with notes, and the `cargo test` summary.
