# Noosync protocol v1

Normative schema: [`crates/protocol/proto/noosync.proto`](../../crates/protocol/proto/noosync.proto).

## Transport

* QUIC (RFC 9000) via quinn, UDP port **47820** by default (configurable,
  `0` = ephemeral). One UDP socket is used for both directions.
* TLS 1.3 only, ALPN `noosync/1`, server name `noosync.invalid` (ignored).
* **Mutual authentication**: both peers present a self-signed X.509
  certificate with an Ed25519 key. Verifiers accept any well-formed single
  certificate but require a valid TLS 1.3 handshake signature (proof of key
  possession). Key exchange prefers the hybrid X25519MLKEM768 group
  (rustls `prefer-post-quantum`, aws-lc-rs provider).
* **Identity**: `DeviceId = BLAKE3(cert_der)`, shown as 52-char RFC 4648
  base32 (no padding), often grouped `ABCD-EFGH-…`.
* Transport parameters: idle timeout 30 s, keep-alive 10 s, ≤ 64 concurrent
  bidirectional streams, no unidirectional streams, 8 MiB stream / 32 MiB
  connection receive windows.

## Framing

Every message is an `Envelope`, preceded by its length as a **u32
big-endian**. Limit: 16 MiB. A receiver rejects envelopes whose `version`
≠ 1 or whose `body` is empty.

Every exchange runs on its own **bidirectional stream**; the opener's first
envelope selects the purpose. This keeps control and data paths separate
and lets QUIC flow-control each file independently.

## Pairing

```text
Initiator (A)                                 Responder (B)
  open stream ──── PairRequest{device, nonce[16]} ───►
  code = SAS(nonce)                              code = SAS(nonce)
  show code to user A                            show code to user B (prompt)
        (users compare codes; each decides)
  ◄──────────── PairDecision{accepted, device} ───── (when B decides)
  ──── PairDecision{accepted, device} ─────────────► (when A decides)
  trust stored iff both accepted                 trust stored iff both accepted
```

`SAS(nonce)`: `TLS-Exporter(label="EXPORTER-noosync-pairing-sas-v1",
context=nonce, 8 bytes)` interpreted as a big-endian u64, `mod 10^6`,
displayed as `ddd ddd`. Each side sends exactly one decision as soon as its
user decides and simultaneously waits for the peer's; whichever arrives
first is honoured (a rejection withdraws the other prompt). Decision
timeout: 60 s. Responder limits: 10 requests/min, 3 pending, 1 per device;
excess requests get `Error{RATE_LIMITED}`.

New trust receives the `TRANSFER` capability only.

## Transfer

### Control stream
```text
Sender                                   Receiver
 ── TransferOffer{id, sender, entries[], total} ──►
                                           validate paths, apply receive
                                           policy, check space,
                                           ask user (or auto-accept)
 ◄── TransferAnswer{accepted, code, reason, resume[]} ──
     ... data streams ...
 ── (finish stream)  or  Error{DECLINED "cancelled"} / Error{BUSY "paused"} ──►
 ◄── Error{DECLINED "cancelled by receiver"}  (receiver cancel)
```

* `transfer_id`: 32 lowercase hex chars (128 random bits); used as a
  directory name, so anything else is rejected.
* `entries[]`: `{path, kind (FILE|DIRECTORY), size, modified_unix}`.
  `path` is relative and `/`-separated; see *Path rules*.
* `resume[]`: for every file entry, `{index, offset, complete}` where
  `offset` = bytes already stored in the partial file.
* Re-sending an offer with a known `transfer_id` from the **same peer** is a
  resume request: if the stored entries match exactly, the receiver answers
  without asking the user again.

### Data stream (one per file)
```text
Sender                                       Receiver
 ── FileHeader{id, index, offset} ──►
 ── raw bytes [offset, size) ──►              append to <n>.part, hash
 ── FileTrailer{blake3(whole file)} ──►        compare with hash of
                                               bytes 0..size on disk
 ◄── FileResult{index, ok, code, message} ──
```

The trailer hash always covers the **entire** file. On resume, the sender
re-hashes `[0, offset)` from its source and the receiver re-hashes its
partial file, so data from earlier sessions is verified too. On
`INTEGRITY` failure the receiver deletes the partial file and the sender
retries that file from offset 0 (at most twice).

### Path rules (receiver side)
Rejected: empty paths/components, `.` or `..`, absolute paths, backslashes,
NUL/control characters, components > 255 bytes, paths > 4096 bytes,
depth > 64, the reserved name `.noosync-partial`, duplicates, entries nested
under a *file* entry. On Windows receivers also: `< > : " | ? *`, trailing
dot/space and reserved device names (`CON`, `NUL`, `COM1`…). Directories are
created component by component and refused if any component is a symlink or
a non-directory. Existing names are never overwritten: top-level conflicts
get ` (1)`, ` (2)`… suffixes.

### Status codes
`ErrorCode`: `UNAUTHORIZED`, `BAD_REQUEST`, `UNSUPPORTED_VERSION`,
`RATE_LIMITED`, `INTEGRITY`, `IO`, `DECLINED`, `UNKNOWN_TRANSFER`,
`INSUFFICIENT_SPACE`, `TIMEOUT`, `BUSY`, `INTERNAL`, `POLICY` (13, receiver's size/file-type policy). Senders retry
automatically only after network errors, timeouts, `BUSY` and `INTEGRITY`.

## Ping
`Ping{nonce}` → `Pong{nonce, device}` for RTT measurement (trusted peers only).

## Versioning
* Additive changes: new optional fields / new `oneof` variants. Old peers
  ignore unknown fields; an unknown first message is answered with
  `Error{BAD_REQUEST}`.
* Incompatible changes bump `Envelope.version` *and* the ALPN
  (`noosync/2`), so mismatched peers fail at the handshake with a clear error.

## Local API (agent ↔ desktop/CLI)
Not a network protocol, but versioned (`API_VERSION = 1`): u32-BE-length-
prefixed JSON; first message `Hello{token}`; then `Request{id, request}` ↔
`Response{id, ok|err}`; after `Subscribe`, `Event{…}` messages are pushed.
Types: [`crates/ipc/src/api.rs`](../../crates/ipc/src/api.rs).
