# Nodus — Engineering Specification v1.0 (Implementation Baseline)

**Status:** implementation baseline / pre-audit. **Language:** Russian project documentation may be translated; identifiers and wire definitions remain English. This document fixes v1 decisions. It is not a security audit and does not claim cryptographic correctness beyond using established standards and constrained profiles.

## 0. Product boundary and non-goals

Nodus is a private, asynchronous, P2P-first messenger. The client owns its keys and local history. Network peers and relays are untrusted. v1 supports 1:1 messaging, MLS groups, delivery receipts, encrypted attachments, multi-device accounts, offline relay store-and-forward, contact discovery by explicit invitation, and local search. v1 does **not** implement public username lookup, phone-number discovery, federation of public profiles, payments, bots, message content moderation, voice/video calls, anonymous routing, or server-side history. These are later extensions.

Privacy model: message content, attachment content, group state, contact labels and search are local/E2EE. Network observers can still learn IP addresses, traffic timing/volume and peer relationships. Relays see sender/recipient routing identifiers, expiry, envelope size and opaque payload. v1 does not promise metadata anonymity.

## 1. Normative language and compatibility

MUST/SHOULD/MAY are normative. Protocol major version is `1`; minor extensions use protobuf fields, never reuse field numbers, and unknown fields are ignored only where the enclosing type explicitly permits it. Unknown critical feature IDs cause negotiation failure. Every persisted/network object has explicit version and bounded size. No implementation may rely on protobuf field order or map ordering for signature verification.

## 2. Concrete implementation stack

- Rust stable, workspace; pin compiler/toolchain in `rust-toolchain.toml` and lock dependencies.
- Async: Tokio. Serialization: prost/protobuf for transport structs; custom canonical signing preimages (never sign raw protobuf bytes).
- P2P: libp2p Rust, QUIC transport (TLS 1.3 transport security as provided by QUIC), Noise XX over TCP as fallback, identify, ping, autonat, DCUtR where supported, circuit relay v2, Kademlia only for peer/provider discovery. Do not treat DHT records as trusted identity claims.
- MLS: RustCrypto MLS implementation conforming to RFC 9420 and RFC  MLS extensions; use a vetted implementation and pin exact crate/revision in a dependency ADR. The app does not invent a group key schedule.
- Crypto primitives: Ed25519 for account/device signatures; SHA-256; HKDF-SHA-256; X25519 only where explicitly required by the selected standards; AES-128-GCM via MLS cipher suite. Use audited libraries; no handwritten crypto.
- Storage: SQLite (WAL, foreign keys, busy timeout, synchronous=FULL for security-state transaction boundaries); SQLCipher or platform encrypted database layer recommended, plus encrypted blobs. OS secure storage for key wrapping keys.
- API: internal Rust interfaces; IPC/UI APIs are local and versioned. No web backend required.

**MLS profile:** MLS 1.0, cipher suite `MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519` (suite identifier 0x0001), application messages only through MLS ciphertext. Use RFC 9420 serialization and standard credential/signature rules. Do not fork MLS. Required extensions: ratchet tree, required capabilities, application-defined credential extension for Nodus binding, and external sender only if implementation and policy explicitly enable it (v1 policy: disabled).

## 3. Account and device identity

An account is a locally generated root signing key (`account_sk`, Ed25519); root public key (`account_pk`) is the account identifier `AID = SHA256("NODUS-AID-v1" || account_pk)` (32 bytes). Account private key never leaves secure local storage except encrypted export/backup.

Each installation/device has a device signing key (`device_sk`, Ed25519), random 128-bit `device_id`, and device credential signed by account root. Credential fields: protocol version, AID, device ID, device public key, issued-at, optional expiry, credential serial, capabilities, and signature. Signature preimage is canonical field encoding described in §4. Root key authorizes devices; device keys sign envelopes and device-specific operations. A device is revoked by a root-signed revocation statement; peers treat revocation as effective once received, but cannot know about an offline revocation.

AID is not a human-readable username. Contacts are added by exchanging invitation QR/link containing AID, device credential(s), and signed introduction; introductions are verified and accepted explicitly. No contact auto-add based on DHT.

### Device credential wire data

Credential data uses protobuf but signing preimage is fixed-width/length-prefixed: domain string `NODUS-DEVICE-CREDENTIAL-v1\0`, protocol major (u16 BE), AID (32), device ID (16), Ed25519 device public key (32), issued-at seconds (u64 BE), expiry seconds (u64 BE; 0 means no expiry), serial (16), capability bitset (u64 BE). Root signature Ed25519 over this exact byte sequence. No optional field omission is allowed in the preimage.

Revocation: `NODUS-DEVICE-REVOCATION-v1\0 || AID || device_id || serial || revoked_at_u64 || reason_code_u16`; signed by root key. Clients persist highest observed root-signed serial/revocation per device. Revocation reason is informational. A revoked device may not be accepted for newly signed operations after the revocation statement is known.

## 4. Canonical encoding and signature rules

Protobuf is the transport representation; signature inputs are independent of protobuf encoding. All signature preimages use a binary encoding: ASCII domain label followed by NUL, then fields in listed order. Integers are unsigned big-endian fixed width; byte/string fields are prefixed with u32 big-endian length; hashes are raw 32 bytes; IDs have fixed width. Reject out-of-range values before verification. Do not concatenate ambiguous variable-width values.

Envelope signature preimage:
`NODUS-ENVELOPE-SIGN-v1\0 || protocol_major_u16 || AID_32 || device_id_16 || envelope_id_16 || created_at_u64 || expires_at_u64 || recipient_kind_u8 || recipient_id_len_u32 || recipient_id || payload_kind_u16 || payload_len_u32 || SHA256(payload)`.
Signature: Ed25519 by device key. The payload is opaque bytes (MLS ciphertext for message/group app content; a typed control payload only where explicitly allowed). Signature does not substitute for MLS authentication. Payload max 1 MiB for ordinary envelopes; attachment chunks use separate limits.

Signed intro and credential signatures use their own domain labels and field lists. Every signature test includes positive vector, wrong domain, swapped fields, truncated signature and malformed lengths. Do not sign JSON or default protobuf output.

## 5. Wire transport framing

libp2p streams carry protobuf messages framed by unsigned varint length, max frame 2 MiB, then protobuf bytes. Reject varints longer than 5 bytes for frame lengths, overflow, length zero where prohibited, and frames above limit before allocation. Streams are negotiated by protocol IDs, e.g. `/nodus/handshake/1`, `/nodus/relay/1`, `/nodus/sync/1`; major version in protocol ID.

Envelope types: `Envelope` contains header, opaque payload, device signature. Header fields are protocol version, envelope ID (random 16 bytes), AID, device ID, created-at, expiry, recipient kind (direct AID or MLS group ID), recipient identifier, payload type, payload length, payload hash, and flags. Header values must match signed preimage. IDs are random; idempotency is envelope ID plus sender device.

## 6. Peer handshake

1. QUIC/TLS or Noise establishes transport channel. This protects the transport session, not app identity.
2. Exchange bounded `Hello`: supported protocol versions, AID, device credential, device revocation set digest (advisory), feature IDs, max envelope/frame, nonce (32 bytes), timestamp, peer connection ID (random 16 bytes).
3. Each side validates credential root signature, credential expiry (clock tolerance ±10 min), capability/version bounds and known revocation state. Hello is additionally signed by device key over `NODUS-HELLO-v1\0 || AID || device_id || nonce || peer_connection_id || timestamp || SHA256(canonical_credential) || SHA256(canonical_features)`.
4. Exchange signed nonce challenge; each side signs challenge domain plus both hello hashes, proving possession of device key and binding the transcript.
5. Negotiated features are intersection. If no compatible protocol major, close. Persist peer observations only after validation.
6. Handshake state timeout 15 s, total retries 2; connection idle timeout 90 s, ping every 30 s. These are defaults configurable, bounded.

Peer identity is AID/device credential, not libp2p PeerId. PeerId is a transport locator and may be rotated; store association as observed and not authoritative.

## 7. Direct message model (1:1)

v1 direct messages use a **pairwise MLS group with exactly two account members**, with one MLS leaf/device per participating device. This avoids a bespoke ratchet. The client creates or reuses a pairwise MLS group, adds verified recipient devices, and removes revoked/removed devices. Each application message is an MLS Application message. The MLS group identifier is opaque and stored locally; peer-facing recipient routing uses recipient AID and recipient devices.

For a newly added device, the sender's pairwise MLS group must be updated before sending to it. Do not copy old decrypted history into a new device by default; history transfer is a separately encrypted, user-approved local export/import process in v1. Device additions/removals are MLS proposals/commits as appropriate, and commit acceptance is persisted atomically.

## 8. Groups (MLS)

All user groups use MLS. Group creator creates MLS group, publishes signed group invitation package to each intended member through authenticated direct channels, and each member explicitly accepts. Group metadata includes local title/avatar (not MLS public metadata). MLS group ID, epoch, tree state, pending proposals and message state are persisted. Group membership changes produce MLS Commit; all members update epoch. Group message send is rejected if the local state is stale or has unresolved pending commit. Concurrent commits are handled by MLS implementation's supported rules; unsupported conflict cases fail closed and request re-sync/rejoin, never guess.

Group administrator/owner is an app-level role, not a cryptographic privilege unless expressed through authenticated MLS extensions. v1 has no server-controlled group owner; member removal requires a valid MLS commit by an authorized member under app policy. Policy: creator is initial admin; admin list is app metadata signed and bound inside MLS; admins can propose changes, but a valid MLS member commit remains required. If policy conflicts, reject and display explicit conflict.

## 9. Message delivery and lifecycle

Outbox states: `QUEUED_LOCAL -> ENCRYPTED -> READY -> SENT_TO_PEER -> ACKED_BY_RECIPIENT -> READ` (READ is optional and user/privacy setting). Failed attempts transition to `RETRY_WAIT`; expiry transitions to `EXPIRED`; user cancellation before network transmission -> `CANCELLED`. States are not strictly monotonic when receipt information arrives out of order: persist events and derive display state using precedence and timestamps; ACK never implies read.

- `QUEUED_LOCAL`: user action committed to local DB, not yet encrypted.
- `ENCRYPTED`: MLS ciphertext and envelope exist, crypto state transaction committed.
- `READY`: envelope queued for peer/relay.
- `SENT_TO_PEER`: peer transport accepted envelope; not proof of device receipt.
- `ACKED_BY_RECIPIENT`: recipient device validated, stored and returned receipt.
- `READ`: recipient explicitly sent read event; disabled by default and only sent if user enables.

Incoming flow: verify envelope signature/credential -> verify recipient and expiry/size -> dedup -> decrypt MLS -> commit MLS state + message + receipt eligibility atomically -> emit receipt only after commit -> notify. Duplicate envelopes are idempotent and do not decrypt again unless recovery requires MLS processing; envelope ID and sender device indexed uniquely.

Receipts are signed device-level envelopes and contain message envelope ID, recipient AID/device ID, receipt kind, timestamp, and receipt signature. Receipt aggregation across recipient devices: ACK when any authorized recipient device ACKs; READ when any device reports read, only if setting enabled. UI can show per-device detail optionally. Receipts never reveal content.

Retry: exponential backoff 2s, 4s, 8s, 16s, 32s, 60s then capped at 5 min, with ±20% jitter; max retry horizon 7 days or message expiry, whichever earlier. Persist retry schedule. No unbounded retries. Delivery via direct path first; relay path if configured/available; do not broadcast content through DHT.

## 10. Relay store-and-forward

Relay is an untrusted mailbox, not a content decryptor. Relay acceptance is conditional on a recipient-issued signed mailbox token (token identifies mailbox, quota and expiry; signed by recipient device/account). Token binds AID, mailbox random ID, quota bytes, expiry and relay policy. Token does not authorize decrypting messages.

Envelope relay upload: relay validates token, size, expiry, token quota and duplicate envelope ID, stores opaque envelope until expiry/quota, then returns relay receipt. Recipient polls mailbox over authenticated connection; relay returns opaque envelopes and cursor. Recipient verifies end-to-end envelope and MLS. Relay deletion after recipient acknowledgement is best effort; retention limit default 7 days, max 30 days, per mailbox 100 MiB and per envelope 1 MiB (chunk streams separately). Quota can be adjusted. Relay MUST reject invalid token, expired items, excessive size, rate limit. Relays may log metadata; privacy notice must state it.

Relay token revocation: rotate mailbox ID/token and stop polling old mailbox. Since relay is malicious, deletion cannot be guaranteed. v1 permits community/self-hosted relay, no central relay required.

## 11. Attachments

Attachments are encrypted separately from message content, then attachment manifest and key material are sent inside MLS message. v1 file size max 100 MiB; image preview max 10 MiB; chunk size 256 KiB; total chunks capped at 400. Content is encrypted with random 32-byte file key using AES-256-GCM per chunk; nonce per chunk is derived deterministically from random 16-byte nonce prefix and chunk index encoded u64 (12-byte nonce format: 4-byte prefix + 8-byte index), unique per file key; file key never reused across files. AAD is `NODUS-ATTACHMENT-CHUNK-v1\0 || file_id_16 || index_u64 || plaintext_length_u32`. Store ciphertext and 16-byte tag.

Manifest (inside MLS message) contains file ID, chunk size, chunk count, plaintext total length, SHA-256 of plaintext file, encrypted file name/type (not exposed to relay), nonce prefix, key, per-chunk ciphertext hashes and chunk locations/tokens. Manifest is encrypted in MLS; relay sees chunk identifiers and ciphertext only. The receiver verifies chunk hash, AEAD, total length and whole-file hash. Hash mismatch or AEAD failure -> abort and quarantine; no partial file exposed to user.

Resumable upload/download: chunks immutable and indexed; request missing chunks; bounded parallelism 4, retry max 5 with backoff; resume metadata stored locally. Temporary files in app-managed directory; final file move is atomic after verification. Virus scanning is local/platform dependent and not a protocol guarantee. MIME type is untrusted; file extension is not security. Do not auto-open attachments.

## 12. Multi-device synchronization

Every account device is independently authenticated by root credential. v1 sync covers contact state, local preferences selectively, message delivery metadata, and user-approved history transfer; MLS group state is **not** replicated by copying raw state without MLS library support. Device onboarding: QR invitation authenticated by account root; new device gets root-approved credential and fresh MLS joins for groups/pairwise sessions. New device does not silently receive history; optional encrypted history package generated on existing device, user approves, transferred peer-to-peer or via file.

For concurrent account-level preferences, use last-writer-wins with `(logical_timestamp, device_id)` tie-breaker, timestamp logical clock not wall-clock only. Contacts/labels are local-only by default and sync only when explicitly selected. Message IDs and event IDs are unique. Sync is authenticated, end-to-end encrypted and chunked, with cursor and duplicate detection.

## 13. Storage schema and transactional rules

Minimum tables: accounts, devices, contacts, conversations, conversation_devices, messages, message_events, outbox, inbox, receipts, mls_groups, mls_state, mls_pending, attachment_manifests, attachment_chunks, relay_tokens, relay_cursors, sync_events, revocations, settings, migration_state. All foreign keys enabled. Unique constraints on `(sender_device_id, envelope_id)` and message event IDs.

**Critical crash-safe rule:** MLS library state update and corresponding inbox/outbox message transaction MUST be coordinated. Implement a write-ahead application journal:
1. Persist `crypto_operation` record with operation ID, input envelope/message ID, state=`PREPARED`, old MLS state version, and encrypted operation input.
2. Run MLS operation using a copy/transactional state store, producing new state and output.
3. In one SQLite transaction write new encrypted MLS state snapshot, message/outbox/inbox record, operation outputs, and mark operation=`COMMITTED`.
4. If crash before transaction commit, discard staged state and retry operation from old state. If crash after commit, operation is committed and replay is idempotent. Never advance MLS state without durable matching application record.
5. Startup recovery scans PREPARED records, rolls back/discards staging and retries or marks aborted. Do not process new MLS messages for the group until recovery is complete.

If MLS library cannot support transactional state snapshots or staging, isolate its storage behind a transactional adapter and do not ship until crash-injection tests prove recovery. This is a release blocker.

Database migrations: numbered, checksum stored; backup before migration; migration in transaction where possible; failed migration leaves original usable. WAL checkpoint and backup procedure tested.

## 14. Resource, abuse and privacy limits

- Frame 2 MiB; envelope payload 1 MiB; attachment 100 MiB; chunk 256 KiB.
- Incoming untrusted data rate: per-peer token bucket default 20 envelopes/minute plus burst 30; transport bytes 2 MiB/minute plus burst 4 MiB; configurable and adaptive. Relay mailbox and attachment upload quotas.
- Maximum 1000 contacts, 500 active conversations, 1000 group members (MLS limits may be lower; enforce implementation-supported max), 100 pending group proposals, 5000 queued envelopes per device; soft limits are user-configurable, hard limits must remain finite.
- Expired messages are deleted locally per configured retention; default no auto-delete for local history. Relay expiry default 7 days. Temporary attachment staging deleted after 24 hours inactive.
- Logs must not contain plaintext, keys, decrypted group metadata, or attachment names. Logging of AID is pseudonymous personal data; configurable redaction. Crash dumps exclude keys and decrypted buffers as far as practical.
- Block list is local; blocked peers cannot initiate invitations or deliver content, but network traffic can still reach transport layer. Disconnect and rate-limit.

## 15. Search and local history

SQLite FTS5 index of plaintext message text only locally; index encrypted database at rest where supported. Search is not synchronized and not exposed to relay. Delete/update message also updates index in same DB transaction. FTS snippets are not logged. v1 search does not index attachment contents.

## 16. API/event boundary for UI

Rust core exposes command API (create account, invite/contact accept, send text, send attachment, mark read, block, add/remove device, create group, add/remove member, export backup, import backup, search, configure relay) and event stream (connection state, message state, receipt, group epoch update, attachment progress, security alert, error). Every command has request ID and result; events carry monotonic local event ID. UI is a replaceable frontend; core remains headless-testable.

## 17. Backup and recovery

Account backup is a user-encrypted archive: account root private key, device credentials (optional), contacts and selected local history, and MLS state only if export is supported safely by the MLS implementation. Archive encryption: Argon2id (memory 64 MiB, iterations 3, parallelism 1; parameters stored and bounded) derives key from user passphrase and random 16-byte salt; AES-256-GCM encrypts archive with random nonce and metadata AAD. Users are warned that weak passphrases weaken backup. Recovery key alternative: random 256-bit secret, never server-stored. No password recovery service in v1.

Backup export is opt-in and includes explicit preview of contents. Restore does not automatically rejoin peers or trust unknown devices; credential/revocation state must be reconciled. If MLS state import is unsupported, restored account can recover identity and local archive but rejoin groups via invite; do not fake continuity.

## 18. Error model

Stable error codes: INVALID_FRAME, UNSUPPORTED_VERSION, INVALID_CREDENTIAL, REVOKED_DEVICE, SIGNATURE_FAILED, EXPIRED_ENVELOPE, WRONG_RECIPIENT, DUPLICATE, MLS_DECRYPT_FAILED, MLS_STATE_CONFLICT, STORAGE_FAILURE, QUOTA_EXCEEDED, RATE_LIMITED, RELAY_UNAVAILABLE, ATTACHMENT_INTEGRITY_FAILED, ATTACHMENT_UNSUPPORTED, USER_BLOCKED, CANCELLED, INTERNAL. User-facing messages are localized; diagnostic detail goes to redacted logs. Security failures are fail-closed and not silently retried indefinitely.

## 19. State machines

### Connection
`DISCONNECTED -> CONNECTING -> TRANSPORT_UP -> HANDSHAKING -> AUTHENTICATED -> ACTIVE`; any state -> `CLOSING -> DISCONNECTED`; failures -> `BACKOFF -> CONNECTING`. `AUTHENTICATED` requires transcript signature validation and credential validation. `ACTIVE` requires feature negotiation complete.

### Attachment
`LOCAL_READY -> ENCRYPTING -> MANIFEST_SENT -> UPLOADING -> AVAILABLE -> DOWNLOADING -> VERIFYING -> COMPLETE`; errors -> `RETRY_WAIT` or `FAILED`; cancel -> `CANCELLED`. Complete only after hash/AEAD verification.

### Group epoch
`STABLE -> PROPOSALS_PENDING -> COMMITTING -> STABLE`; failure -> `RECOVERY_REQUIRED`. No app message send while `COMMITTING` or `RECOVERY_REQUIRED`.

## 20. Test and release criteria

Every protocol module has unit, integration and fuzz tests. Required test suites:
- Signature vectors and canonical preimage tests; credential/revocation and handshake transcript tests.
- Protobuf fuzz, framing varint fuzz, bounded allocation tests, malformed payload tests.
- MLS integration with 2, 3 and 10 members, concurrent commits, add/remove devices, stale epoch, key update and rejoin.
- Message idempotency, out-of-order receipts, duplicate envelopes, expiry, clock skew.
- Relay malicious behavior: replay, quota abuse, expired token, duplicate delivery, wrong mailbox.
- Attachment chunk truncation, reordering, duplication, bit flip, wrong key, wrong index, incomplete resume, full-file hash failure, maximum size.
- Crash injection at every transaction step in §13, process kill, disk-full, SQLite busy, recovery determinism.
- Resource tests: bounded memory under malformed streams, rate limits and max queue.
- Privacy tests: assert logs contain no plaintext/key/attachment filename; telemetry disabled by default.
- Compatibility tests: two independently built clients using same protocol fixture.

Release blocker: independent crypto/protocol review; audited MLS library selected and pinned; no unresolved critical/high findings; all crash tests pass; golden vectors cross-language; migration/backup restore tested. Until then label release alpha and do not claim production-grade security.

## 21. Crate layout

`nodus-core` (domain and state machines), `nodus-identity` (credentials, signatures, invitation), `nodus-crypto` (crypto wrappers only), `nodus-mls` (MLS adapter and transactional store), `nodus-protocol` (protobuf + canonical signing preimages), `nodus-network` (libp2p transports), `nodus-relay` (client mailbox logic), `nodus-storage` (SQLite/migrations/journal), `nodus-attachments` (chunking/encryption/verification), `nodus-sync`, `nodus-search`, `nodus-api` (commands/events), `nodus-cli` (debug/testing). Dependencies point inward: network/storage/UI must not own business rules; core orchestrates interfaces.

## 22. Implementation order

1. Protocol encoding + fixture vectors + limits (no network).
2. Identity root/device credentials, invitations, revocation.
3. SQLite schema/migrations and journal/crash recovery tests.
4. MLS adapter and pairwise messaging in local two-client integration.
5. P2P handshake and direct transport.
6. Outbox/inbox, receipts, idempotency, retries.
7. Relay client and mailbox-token policy.
8. Attachments, chunk integrity/resume.
9. Groups and member/device lifecycle.
10. Multi-device onboarding/sync and optional encrypted history package.
11. CLI/headless test harness, then UI.
12. Audit, fuzz, hardening, release.

## 23. Fixed decisions and remaining implementation-specific choices

This baseline fixes architecture and safety rules. Remaining choices are intentionally implementation-level, not protocol gaps: exact MLS crate/revision after conformance tests; platform secure storage backend; GUI framework; relay deployment; UI copy. These choices must be recorded in ADRs and dependency lockfiles. Do not alter cryptographic profile, signature preimages, limits, MLS transactional guarantees or relay semantics without a protocol version/ADR and fixture updates.
