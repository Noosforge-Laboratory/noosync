# Threat model (v0.1)

## Assets
1. Files on each device (confidentiality, integrity, and not being written
   outside the chosen download folder).
2. Device private keys and the trust store.
3. Control of the agent (the local API can send files and change trust).
4. Availability of the agent.

## Trust boundaries
* **LAN ↔ agent** (QUIC/UDP, mDNS): untrusted.
* **Paired device ↔ agent**: authenticated, authorized per capability, but
  its *content* (paths, names, sizes) is still untrusted.
* **Local user ↔ agent** (IPC): trusted only for the same OS user.
* **Agent ↔ filesystem**: the agent writes only below the download folder
  and its own state directories.

## Adversaries and mitigations

| # | Threat | Mitigation (implemented) | Residual risk |
|---|--------|--------------------------|---------------|
| T1 | Passive eavesdropper on the LAN | TLS 1.3 over QUIC for all peer traffic; hybrid PQ key exchange preferred | mDNS announcements (name, device ID, OS, version, port) are public by design |
| T2 | Active MITM during pairing | SAS from the TLS exporter is bound to the session transcript incl. both certificates; a relay creates two sessions → different codes; both users must confirm | Users who confirm without comparing; 10⁻⁶ chance per attempt of a matching code (rate-limited to 10/min) |
| T3 | Impersonating a paired device | Trust is pinned to `BLAKE3(cert)`; TLS proves key possession; discovery records are hints only and connections verify the expected ID | Theft of a device's key file (0600) gives its identity until revoked |
| T4 | Spoofed/malicious mDNS records | Records never grant trust; instance name must equal TXT id; connection verifies identity; addresses filtered | Discovery list can be polluted (DoS of the UI list) |
| T5 | Unpaired device sends files | Every non-pairing stream calls `authorize(peer, TRANSFER)`; unauthorized requests are audited | — |
| T6 | Paired device writes outside the download folder (path traversal, symlinks, device names) | Strict path validation; symlink-refusing directory creation; final names chosen locally; no overwrite | Hard-link/race attacks by *local* users with write access to the download folder |
| T7 | Paired device sends malware | No automatic opening/execution; files keep data only (no permission bits are transferred); consent prompt by default | User opens the file |
| T8 | Disk exhaustion | Free-space check (+1 %/16 MiB margin) before accepting; consent prompt | Space consumed by other processes during the transfer; very large manifests (capped at 200 000 entries / 16 MiB) |
| T9 | Corrupted or truncated data | BLAKE3 over the whole file, verified before the file appears; atomic rename | — |
| T10 | Resource exhaustion by unpaired peers | ≤ 8 unpaired connections, rate-limited pairing, 15 s first-message timeout, 64 streams/connection, 16 MiB message cap | Determined UDP flooding is out of scope |
| T11 | Other local users controlling the agent | Socket in a 0700 runtime dir, socket 0600, peer UID check, 256-bit token in a 0600 file, constant-time comparison; Windows: named pipe rejects remote clients + token | Same-user malware can use the API (same as any desktop app) |
| T12 | Revoked device keeps access | Authorization on every stream; revocation closes live connections | In-flight file stream finishes its current write |
| T13 | Downgrade / protocol confusion | TLS 1.3 only; ALPN check; envelope version check | — |

## Out of scope for v0.1
WAN exposure (no relay/NAT traversal yet: do not port-forward the agent),
compromised OS, physical access, side channels, malicious *local* user with
the same UID.

## Cryptography inventory
No custom cryptography. rustls 0.23 (aws-lc-rs provider) for TLS 1.3;
rcgen for Ed25519 certificate generation; BLAKE3 for device IDs and file
integrity; OS RNG via `getrandom`/aws-lc-rs.

## Audit events
`paired`, `pairing_requested`, `pairing_failed`, `pairing_rate_limited`,
`revoked`, `capabilities_changed`, `auto_accept`, `denied`,
`transfer_accepted`, `transfer_declined`, `transfer_rejected`,
`transfer_completed` — visible with `noosync audit` and in the Security
page of the desktop app.
