# Security policy

Noosync moves files between machines and, in future, will control input and
screens, so security reports are taken seriously.

## Supported versions
Only the latest commit on `main` is supported while the project is at v0.x.

## Reporting a vulnerability
Please report privately via GitHub's *Report a vulnerability* (security
advisories) on the repository, rather than opening a public issue. Include
the affected version/commit, impact, and steps to reproduce. We aim to
acknowledge reports within 7 days.

## Scope and design
See the [threat model](docs/security/THREAT_MODEL.md). In particular, v0.1
is designed for trusted LANs; exposing the agent's UDP port to the internet
is not supported.
