# Nodus Wire Protocol (NWP) v1.0

**Status:** Engineering draft — not cryptographically audited or frozen.  
**Language:** Russian.  
**Scope:** interoperable wire contract for Nodus peers, identity/device binding, encrypted messaging, receipts, relay, attachments, group operations and device sync.

> Before production use, the security decisions of this protocol need implementation and security review; the ones this draft had left open are resolved by the Engineering Baseline (§0). This document does not endorse custom cryptography.

## 0. Reconciliation with the Engineering Baseline

Reconciled on 2026-11-29. Where this draft and `NODUS_ENGINEERING_SPEC_V1.md` (the engineering baseline) differ, **the baseline is normative**. The table lists every known divergence; the sections below are updated in place.

| Topic | This draft said | Normative (Engineering Spec) |
|---|---|---|
| Identity ID | opaque 32 bytes | `AID = SHA256("NODUS-AID-v1" \|\| account_pk)` (§3) |
| Framing | 4-byte big-endian length | unsigned varint length, at most 5 bytes, frame at most 2 MiB (§5) |
| Envelope signature preimage | `NODUS-NWP-V1-ENVELOPE\0`, provisional | `NODUS-ENVELOPE-SIGN-v1\0` with the field list of §4 (§5.1 below) |
| Message lifecycle | `COMPOSING → PENDING → …` | Outbox `QUEUED_LOCAL → ENCRYPTED → READY → SENT_TO_PEER → ACKED_BY_RECIPIENT → READ` (§9) |
| Connection state machine | `SECURE_CHANNEL → HANDSHAKING → READY` | `TRANSPORT_UP → HANDSHAKING → AUTHENTICATED → ACTIVE` (§19) |
| Attachment chunk | 64 KiB | 256 KiB, at most 400 chunks, AES-256-GCM per chunk (§11) |
| Relay access | any recipient identity | recipient-issued signed mailbox token (§10) |
| MLS transaction | recovery journal if the library is non-transactional | one SQLite transaction over MLS state and application rows (ADR-008, ADR-011 in `docs/adr`) |
| Crate layout | 7 crates (§20) | 6 crates at start (`docs/adr/ADR-010-workspace.md`) |
| Calls | feature `calls_v1` | in v1 scope: milestones M7/M8 (`docs/adr/ADR-017`, `ADR-018`) |
| Invite link | "signed representation" inside the invite, unspecified | Decided in M2: `nodus://invite#` + base64url (no padding) of protobuf `Invite { protocol_version, name ≤ 64, account_pk (32), credentials (1–8 `DeviceCredential`), addresses (1–8 `host:port` hints), created_at_ms }`, at most 4 KiB; no signature of its own — the AID is the hash of `account_pk` and every credential is signed by it; name and addresses are unauthenticated hints (`docs/adr/ADR-021`) |
| Signed nonce challenge (§6) | "challenge domain plus both hello hashes", domain unspecified | Decided in M1: `NODUS-CHALLENGE-v1\0 \|\| SHA256(preimage Hello initiator) \|\| SHA256(preimage Hello responder)`; canonical credential = the credential preimage of Engineering Spec §3; canonical features = sorted, de-duplicated names, each `len_u32 \|\| name` (`crates/nodus-protocol/src/preimage.rs`, golden vectors in its `tests/vectors/`) |

## 1. Normative conventions

The words MUST, MUST NOT, SHOULD, SHOULD NOT and MAY are used as requirements. Unless a section explicitly marks a value as provisional, implementations must follow it. Unknown protobuf fields are ignored; unknown packet types are rejected with a bounded error. No protobuf field number may be reused.

## 2. Identifiers and limits

| Value | Size / limit |
|---|---:|
| Identity ID (AID) | 32 bytes, `SHA256("NODUS-AID-v1" \|\| account_pk)`; Engineering Spec §3 |
| Device, conversation, message, packet, attachment, transfer, group IDs | 16 bytes each |
| Framing prefix | Unsigned varint body length, 1–5 bytes; Engineering Spec §5 |
| Envelope maximum | 1 MiB |
| Control payload maximum | 256 KiB (provisional) |
| Attachment chunk | 256 KiB, at most 400 chunks per file; Engineering Spec §11 |
| Relay TTL | 7 days default, policy adjustable |
| Relay quota | 100 MiB per mailbox, 1 MiB per envelope; Engineering Spec §10 |

IDs are opaque byte strings, not text UUIDs. Timestamp fields are Unix milliseconds UTC and are not security clocks. Receivers validate all lengths before allocation.

## 3. Transport and framing

libp2p is the transport framework. QUIC (TLS 1.3) is preferred; Noise XX over TCP is the fallback. Secure transport authentication does not replace Nodus identity validation. Each NWP frame consists of an unsigned varint body length (at most 5 bytes, Engineering Spec §5) followed by exactly that many bytes of serialized `Envelope`, at most 2 MiB. Varints longer than 5 bytes, overflow, zero length where prohibited, and oversized, truncated and malformed frames are rejected before allocation. Parsing must be bounded and cancellation-safe.

## 4. Identity and devices

Identity is a long-lived signing identity. Each Device has its own key and certificate signed by the identity authority. A certificate binds identity ID, device ID, public key, issuance/expiry, revision and signature. Revocation is a signed identity statement. Implementations MUST reject revoked devices when revocation information is available and apply a documented freshness policy when it is unavailable.

**Resolved by Engineering Spec §3:** Ed25519 root and device keys; the credential preimage `NODUS-DEVICE-CREDENTIAL-v1\0 || …` and the revocation preimage `NODUS-DEVICE-REVOCATION-v1\0 || …` with their fixed field lists. Identity rotation and recovery remain a product question (backup and export, baseline §17).

## 5. Envelope signing contract

Envelope signing is domain-separated and binds version, packet ID, sender identity/device, creation timestamp, packet type and payload bytes. Do not sign a re-serialized protobuf object without an explicit canonicalization rule.

### 5.1 Signing preimage (normative)

`ASCII("NODUS-ENVELOPE-SIGN-v1\0") || protocol_major_u16 || AID_32 || device_id_16 || envelope_id_16 || created_at_u64 || expires_at_u64 || recipient_kind_u8 || recipient_id_len_u32 || recipient_id || payload_kind_u16 || payload_len_u32 || SHA256(payload)`

Integers are unsigned big-endian fixed width; byte and string fields carry a u32 big-endian length; IDs have fixed width. The signature is Ed25519 by the device key and is excluded from the preimage. No trailing bytes are permitted. This encoding is deliberately independent of protobuf wire serialization (Engineering Spec §4).

Test vectors — positive, wrong domain, swapped fields, truncated signature, malformed lengths — are produced in milestone M1 and kept in `nodus-protocol`.

## 6. Handshake

Handshake runs only after a secure transport channel is established:

1. `Hello`: supported version range, identity/device IDs, certificate, random nonce, timestamp, feature list and signature.
2. Peer validates signature, certificate, nonce length, identity/device binding and policy.
3. `HelloAck`: selected version, identity/device, responder nonce, echoed initiator nonce, feature intersection and signature.
4. Both peers verify transcript binding and nonce echo; only then enter READY.

Nonce MUST be generated using a CSPRNG. Nonce size is 32 bytes. `Hello` is signed by the device key over `NODUS-HELLO-v1\0 || AID || device_id || nonce || peer_connection_id || timestamp || SHA256(canonical_credential) || SHA256(canonical_features)` (Engineering Spec §6). A nonce may not be reused within the identity/device context. Unsupported version, invalid binding or signature results in rejection. Replay protection requires transcript binding and nonce tracking within the protocol's defined freshness window. Defaults (Engineering Spec §6): handshake timeout 15 s with 2 retries, idle timeout 90 s, ping every 30 s.

Feature names are stable, lowercase ASCII identifiers. Suggested capabilities: `mls_v1`, `delivery_receipts_v1`, `attachments_v1`, `groups_v1`, `device_sync_v1`, `calls_v1`, `relay_store_forward_v1`, `message_expiration_v1`.

## 7. MLS and credential binding

Group/application cryptography uses a reviewed MLS implementation conforming to RFC 9420. Nodus does not implement MLS primitives itself. A MLS Credential must bind the Nodus identity and device, with certificate validation tied to the identity document and device revocation state.

**Resolved by Engineering Spec §3 and §7 (MLS profile):** the credential carries `AID`, device ID and credential serial; the device signature is verified when a leaf is added and when a Welcome or Commit is processed. Vectors are produced in M2. The suite is `MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519` (0x0001); the implementation is OpenMLS (`docs/adr/ADR-008-mls-openmls.md`).

MLS epoch state must be persisted without losing the ciphertext or operation that advances the state. The MLS storage provider is bound to the application's SQLite connection, and one transaction covers the MLS state and the application rows (`docs/adr/ADR-011-crash-safety.md`); a recovery journal is needed only if the library turns out to keep state outside that transaction. Persist operation intent, resulting ciphertext, new MLS state and outbox linkage so crash recovery can determine whether to replay, finalize or roll back. Never re-encrypt an already committed operation by blindly advancing state again.

Fault-injection tests (process kill, full disk, SQLite busy) are a release gate (Engineering Spec §20, milestone M2).

## 8. Message lifecycle and persistence

The Outbox state names are normative in Engineering Spec §9: `QUEUED_LOCAL → ENCRYPTED → READY → SENT_TO_PEER → ACKED_BY_RECIPIENT → READ`, with `RETRY_WAIT`, `EXPIRED` and `CANCELLED`. The lifecycle below only illustrates the sender workflow.

Sender workflow:
1. Generate logical message ID and persist message intent.
2. Obtain MLS ciphertext using the defined state transaction.
3. Persist ciphertext, packet ID, signed Envelope and Outbox entry.
4. Attempt direct delivery; relay is fallback when enabled and appropriate.
5. Update delivery status from authenticated receipts.

Receiver workflow:
1. Validate frame, Envelope and signature.
2. Validate identity/device and conversation context.
3. Deduplicate packet and logical message IDs.
4. Process MLS ciphertext.
5. Persist message, MLS state and dedup record atomically or with a recoverable journal.
6. Emit receipt after durable acceptance.

Deduplication keys: `(sender_identity_id, sender_device_id, packet_id)` and `(conversation_id, message_id)`. Duplicate packets do not create duplicate history entries; a receipt may be re-emitted.

Suggested retry schedule: exponential backoff `min(2^n * 2 seconds, 30 minutes) + jitter`, bounded by TTL, queue policy and resource limits.

## 9. Delivery semantics

Distinguish these statuses:
- `TRANSPORT_ACCEPTED`: local transport accepted bytes.
- `RELAY_STORED`: relay confirms storage only.
- `FORWARDED`: relay reports forwarding attempt.
- `APP_DELIVERED`: recipient app validated and durably persisted message.
- `READ`: optional user-read state.

Relay storage ACK is not end-to-end delivery. Receipts must be authenticated and identify the packet/message and recipient device. Multi-device aggregation policy is configurable but must be explicit in clients.

## 10. Relay store-and-forward

Relay stores opaque envelopes for a destination identity/device, subject to TTL, quota, rate limits and packet-size checks. Access requires a recipient-issued signed mailbox token binding AID, mailbox ID, quota, expiry and relay policy (Engineering Spec §10); the token does not authorize decryption. Relay does not decrypt message content. It authenticates relay clients, reports quota rejection explicitly and removes expired items. Suggested defaults: 7-day TTL, 100 MiB/identity and 10,000 pending packets/identity; operators may lower limits.

Relay metadata remains a privacy risk: destination identifiers, traffic timing and volume may be visible. The protocol does not claim metadata anonymity.

## 11. Attachments

Attachments are independently encrypted; an encrypted manifest is conveyed in an offer. Chunk size is 256 KiB, at most 400 chunks, file at most 100 MiB. Each chunk is encrypted with AES-256-GCM under a random per-file key; the 12-byte nonce is a random 4-byte prefix followed by the chunk index as u64; AAD is `NODUS-ATTACHMENT-CHUNK-v1\0 || file_id_16 || index_u64 || plaintext_length_u32` (Engineering Spec §11). Never reuse a nonce under the same key. Resume transfers by requesting missing chunk indices/bitmap. Verify full integrity before exposing the completed file.

**Resolved by Engineering Spec §11** (manifest, per-chunk hashes, whole-file SHA-256, resume by chunk bitmap).

## 12. Groups

Group membership and key updates are MLS operations. Application data is accepted only for an authenticated, locally known group epoch. Commit persistence must be crash-safe. Commit conflicts or missing state trigger recovery rather than arbitrary epoch selection. Removed members must not obtain future epoch secrets under MLS security guarantees.

## 13. Multi-device sync

Sync operations have unique operation IDs, source device IDs and monotonically managed sequence numbers. They are authenticated and E2EE. Offline devices are expected. Sync payloads are idempotent and conflict resolution is deterministic and documented. Device enrollment requires an explicit trusted linking flow; private keys must not be copied in plaintext.

## 14. Resource and abuse controls

Implement bounded queues, connection/stream caps, rate limiting, parsing limits, cancellation, disk quotas, transfer concurrency caps and backpressure. Do not log plaintext, private keys, MLS secrets or recovery secrets. Errors must not disclose secrets or facilitate identity enumeration. Relay and peers are treated as untrusted.

## 15. Error taxonomy

| Code | Meaning |
|---|---|
| `UNSPECIFIED` | Generic error |
| `UNSUPPORTED_VERSION` | No compatible protocol version |
| `UNSUPPORTED_PACKET_TYPE` | Unsupported packet type |
| `INVALID_ENVELOPE` | Invalid envelope/frame |
| `INVALID_SIGNATURE` | Signature failure |
| `IDENTITY_REJECTED` | Identity validation failure |
| `DEVICE_REVOKED` | Revoked device |
| `FEATURE_NOT_NEGOTIATED` | Required feature absent |
| `RATE_LIMITED` | Rate limit reached |
| `QUOTA_EXCEEDED` | Storage quota exceeded |
| `PAYLOAD_TOO_LARGE` | Size limit exceeded |
| `MESSAGE_EXPIRED` | Message expired |
| `MLS_EPOCH_MISMATCH` | Epoch mismatch |
| `MLS_PROCESSING_FAILED` | MLS processing failure |
| `ATTACHMENT_INTEGRITY_FAILED` | Attachment validation failure |
| `TEMPORARY_UNAVAILABLE` | Temporary failure |
| `PERMISSION_DENIED` | Operation denied |

Errors include a retryable flag and optional bounded retry-after. Avoid free-form sensitive diagnostics.

## 16. State machines

The normative state machines are in Engineering Spec §19 (Connection, Attachment, Group epoch) and §9 (Outbox); the diagrams below are illustrative.

### Connection

```mermaid
stateDiagram-v2
  [*] --> DISCONNECTED
  DISCONNECTED --> CONNECTING
  CONNECTING --> SECURE_CHANNEL: transport established
  CONNECTING --> DISCONNECTED: timeout/failure
  SECURE_CHANNEL --> HANDSHAKING
  HANDSHAKING --> READY: verified + negotiated
  HANDSHAKING --> REJECTED: invalid binding/version
  HANDSHAKING --> DISCONNECTED: timeout
  READY --> DEGRADED: transport interruption
  DEGRADED --> READY: recovered
  READY --> CLOSING
  DEGRADED --> CLOSING
  CLOSING --> DISCONNECTED
  REJECTED --> DISCONNECTED
```

### Message

```mermaid
stateDiagram-v2
  [*] --> COMPOSING
  COMPOSING --> PENDING: intent persisted
  PENDING --> ENCRYPTED: crypto operation committed
  ENCRYPTED --> QUEUED: packet persisted
  QUEUED --> SENDING
  SENDING --> SENT_TO_PEER: transport accepted
  SENDING --> QUEUED: transient failure
  SENT_TO_PEER --> DELIVERED: app receipt
  SENT_TO_PEER --> QUEUED: retry
  QUEUED --> EXPIRED: TTL
  PENDING --> FAILED: permanent error
  ENCRYPTED --> FAILED: permanent error
  QUEUED --> FAILED: permanent error
  DELIVERED --> [*]
  EXPIRED --> [*]
  FAILED --> [*]
```

### Attachment

```mermaid
stateDiagram-v2
  [*] --> PREPARING
  PREPARING --> ENCRYPTED
  ENCRYPTED --> OFFERED
  OFFERED --> ACCEPTED
  OFFERED --> REJECTED
  ACCEPTED --> TRANSFERRING
  TRANSFERRING --> PAUSED: interruption
  PAUSED --> TRANSFERRING: resume
  TRANSFERRING --> VERIFYING: all chunks
  VERIFYING --> COMPLETED: verified
  VERIFYING --> FAILED: integrity error
  TRANSFERRING --> CANCELLED
```

### Group

```mermaid
stateDiagram-v2
  [*] --> ACTIVE
  ACTIVE --> PENDING_COMMIT
  PENDING_COMMIT --> ACTIVE: commit durable
  PENDING_COMMIT --> RECOVERING: conflict/crash uncertainty
  RECOVERING --> ACTIVE: recovered
  RECOVERING --> ARCHIVED: unrecoverable
  ACTIVE --> ARCHIVED
```

## 17. Protobuf schema files

Schemas in `proto/nodus/protocol/v1/` are part of the artifact. They are draft-compatible proto3 definitions. The envelope signature preimage is not the raw protobuf encoding; see §5.

## 18. Compatibility

Compatible additions use new field numbers and negotiated features. Deleted field numbers and names are reserved. Incompatible wire semantics require a new protocol version. Version selection and feature negotiation are separate mechanisms. A peer must not assume a feature exists solely because the protocol version matches.

## 19. Test and fixture requirements

Fixtures must include deterministic test-only keys and clearly marked non-production secrets. Include:
- canonical signing preimage and signature vectors;
- valid and invalid Envelope vectors;
- handshake transcript and nonce-binding vectors;
- certificate and revocation validation vectors;
- MLS credential binding vectors (once decided);
- delivery/duplicate processing scenarios;
- attachment manifest/chunk integrity vectors (once decided);
- malformed, truncated and over-limit frame samples.

Tests MUST verify byte-for-byte encoding, cross-implementation interoperability, replay rejection, duplicate idempotence, crash recovery at every persistence boundary, fuzzing and bounded resource use.

## 20. Rust crate boundaries

```text
nodus-protocol: protobuf types, framing, version, validation
nodus-identity: identity documents, device certificates, revocation
nodus-crypto: reviewed crypto integrations and MLS facade
nodus-transport: libp2p, secure channels, connection lifecycle
nodus-messaging: inbox/outbox, receipts, deduplication
nodus-attachments: manifests, transfer orchestration
nodus-sync: sync operations and reconciliation
```

Protocol crate must not depend on UI or application database internals. The build starts with 6 crates (`docs/adr/ADR-010-workspace.md`); the modules below live inside `nodus-core` and `nodus-protocol`.

## 21. Decisions required to freeze v1

All six are closed by the Engineering Baseline: ADR-001 → §4, ADR-002 → §3 and §7, ADR-003 → §13 and ADR-011, ADR-004 → §9 (ADR-015), ADR-005 → §11 (ADR-014), ADR-006 → §10. Decisions taken after the baseline are in `docs/adr` (ADR-007 … ADR-018).

## 22. Release gate

Do not label this protocol production-ready until test vectors are published, schemas are frozen, fuzz and fault-injection tests pass, and an independent security review has assessed the protocol and implementation. This document is a concrete engineering draft, not an audited standard.
