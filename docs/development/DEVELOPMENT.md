# Development

## Layout
See [MODULES.md](../architecture/MODULES.md). Library crates live in
`crates/`, binaries in `apps/` (plus `noosyncd` in `crates/agent`).

## Everyday commands
```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p noosync-discovery -- --ignored   # real mDNS on this host
```
On machines with little RAM, limit parallel jobs: `CARGO_BUILD_JOBS=4`.

## Running several agents on one machine
```sh
NOOSYNC_HOME=/tmp/n/a cargo run -p noosync-agent -- --port 0 --name alpha &
NOOSYNC_HOME=/tmp/n/b cargo run -p noosync-agent -- --port 0 --name bravo &
NOOSYNC_HOME=/tmp/n/a cargo run -p noosync-cli -- devices
NOOSYNC_HOME=/tmp/n/a cargo run -p noosync-desktop
```
`RUST_LOG=noosync=debug` increases log detail.

## Desktop screenshots
`NOOSYNC_DESKTOP_CAPTURE=out.ppm NOOSYNC_DESKTOP_SCREEN=devices
NOOSYNC_DESKTOP_THEME=light noosync-desktop` renders for ~4 s, writes a PPM
screenshot and exits (useful on Wayland where screenshot tools need portals).

## Rules
* No `unsafe` (denied workspace-wide). No `unwrap`/`expect` outside tests;
  return errors instead.
* Every peer request must pass `TrustStore::authorize` with the right
  capability before doing work.
* Peer-supplied paths only through `noosync_transfer::path`.
* Bounded channels and explicit limits for anything a peer can grow.
* Protobuf: never renumber or reuse fields; add new ones.
* Do not claim platform support without running it; update
  `docs/platform/PLATFORM_COMPATIBILITY.md` with evidence.

## Benchmarks
See `docs/performance/` for the scripts and recorded results.
