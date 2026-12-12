# Contributing to Noosync

Thanks for your interest! Noosync is early-stage; issues, testing on
Windows/macOS and focused pull requests are all very welcome.

1. Read [ARCHITECTURE.md](docs/architecture/ARCHITECTURE.md) and
   [DEVELOPMENT.md](docs/development/DEVELOPMENT.md).
2. For larger changes, open an issue first to agree on the design.
3. Keep pull requests focused; include tests for new behaviour.
4. Before submitting:
   ```sh
   cargo fmt --all --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   ```
5. Describe how you tested, including the OS. Never mark a platform as
   supported without having run it.
6. Security issues: **do not** open a public issue; see [SECURITY.md](SECURITY.md).

By contributing you agree that your contributions are dual-licensed under
MIT OR Apache-2.0, as described in the README.
