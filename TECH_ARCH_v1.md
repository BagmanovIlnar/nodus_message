# Nodus Messenger — Technical Architecture v1.0

**Status:** Draft architecture baseline  
**Language:** Rust  
**Architecture:** P2P-first, E2EE, local-first, bounded resources  
**Purpose:** Technical specification to guide implementation and future protocol/security review.

> This document establishes engineering decisions and candidate schemas. Cryptographic and protocol details must undergo review and implementation validation before being treated as a production security guarantee.

## 1. Architectural principles

- P2P-first; direct connection preferred over relay.
- End-to-end encryption by default.
- User-controlled local history.
- Store-and-forward delivery for offline recipients.
- Resource budgets for RAM, CPU, disk, connections and traffic.
- Modular Rust workspace with explicit boundaries.
- Versioned protocol and migration support.
- Use audited cryptographic implementations; never invent primitives.

## 2. Proposed technology stack

| Subsystem | Candidate |
|---|---|
| Language | Rust stable |
| Async runtime | Tokio |
| P2P transport | libp2p |
| Transport security | Noise |
| Multiplexing | Yamux |
| Discovery | Kademlia DHT, rendezvous, LAN discovery |
| NAT traversal | AutoNAT, DCUtR, hole punching, relay fallback |
| Reliable transport | QUIC |
| Crypto primitives | Audited Rust implementations / libsodium where appropriate |
| 1:1 messaging | X3DH-like authenticated setup + Double Ratchet (review required) |
| Group messaging | MLS implementation |
| Local DB | SQLite; evaluate SQLCipher or equivalent vetted DB encryption |
| Serialization | Protobuf for control-plane structures; canonical signed encoding defined separately |
| Attachments | Chunked encrypted blob format |
| Search | Local SQLite FTS5 |
| Desktop | Tauri |
| Mobile | Native bridge and OS integrations |
| Audio/video | WebRTC |
| Logging | tracing, with secret-safe fields |
| Metrics | Local diagnostics; opt-in telemetry |

Version selection, compatibility, audits and platform support must be checked before locking dependencies.

## 3. System architecture

```mermaid
flowchart TB
    UI[UI Layer] --> API[Application API]
    API --> CORE[Core Engine]
    CORE --> ID[Identity]
    CORE --> MSG[Messaging]
    CORE --> GROUP[Groups]
    CORE --> DB[Storage]
    CORE --> ATT[Attachments]
    MSG --> CRYPTO[Crypto Engine]
    MSG --> NET[Network Engine]
    GROUP --> CRYPTO
    NET --> DISC[Discovery]
    NET --> TRANS[Transport]
    NET --> RELAY[Relay / Delivery]
    DB --> SQLITE[(SQLite)]
    ATT --> FILES[(Encrypted Blob Store)]
```

Layers:
1. Presentation — UI and view state.
2. Application — use cases and orchestration.
3. Domain — entities, policies and state machines.
4. Infrastructure — database, networking, crypto, filesystem.
5. Platform — OS integration, permissions, notifications.

UI must not access SQLite, libp2p or secret keys directly.

## 4. Rust workspace

```text
nodus/
├── Cargo.toml
├── crates/
│   ├── nodus-core/
│   ├── nodus-api/
│   ├── nodus-protocol/
│   ├── nodus-identity/
│   ├── nodus-crypto/
│   ├── nodus-messaging/
│   ├── nodus-groups/
│   ├── nodus-network/
│   ├── nodus-transport/
│   ├── nodus-discovery/
│   ├── nodus-relay/
│   ├── nodus-storage/
│   ├── nodus-attachments/
│   ├── nodus-search/
│   ├── nodus-calls/
│   ├── nodus-sync/
│   ├── nodus-settings/
│   ├── nodus-events/
│   └── nodus-common/
├── apps/
│   ├── desktop/
│   ├── mobile/
│   └── cli/
├── proto/
├── docs/
│   ├── PRODUCT_SPEC.md
│   ├── TECH_ARCH.md
│   ├── PROTOCOL.md
│   ├── SECURITY.md
│   └── ADR/
└── tests/
    ├── integration/
    ├── protocol/
    └── fuzz/
```

| Crate | Responsibility |
|---|---|
| nodus-core | Lifecycle, orchestration, shutdown |
| nodus-api | UI-facing commands and queries |
| nodus-protocol | Types, schemas, serialization |
| nodus-identity | Identity, device certificates |
| nodus-crypto | Crypto abstractions and integration |
| nodus-messaging | Conversations and message state |
| nodus-groups | Group membership and MLS lifecycle |
| nodus-network | Peer orchestration |
| nodus-transport | QUIC and stream lifecycle |
| nodus-discovery | DHT, rendezvous, discovery |
| nodus-relay | Relay and temporary delivery |
| nodus-storage | SQLite and migrations |
| nodus-attachments | Encrypted blobs and chunking |
| nodus-search | Local search |
| nodus-calls | WebRTC orchestration |
| nodus-sync | Device synchronization |
| nodus-settings | Configuration and resource policies |
| nodus-events | Typed event bus |
| nodus-common | Shared non-domain utilities |

## 5. Identity and devices

Identity is a long-term user identity, not tied to one device or server.

```text
Identity
├── identity_id
├── signing_public_key
├── signing_secret_key (protected)
├── identity_metadata
├── created_at
└── identity_version

User Identity
├── Device A (device signing key, encryption key, certificate)
├── Device B (device signing key, encryption key, certificate)
└── Device C (...)
```

Candidate primitives:
- Ed25519 for signatures.
- X25519 for DH.
- HKDF-SHA-256 for derivation.
- SHA-256 for hashing/fingerprints.
- ChaCha20-Poly1305 or AES-256-GCM for AEAD.
- OS CSPRNG for randomness.
- Double Ratchet for session evolution.
- MLS for groups.

These are candidate selections subject to suite compatibility and review. Do not implement cryptographic primitives from scratch.

Identity ID should be based on a deterministic canonical identity document, not unstable serialization. Device certificates should be bound to identity authorization and include versioning, expiry/revocation semantics and validation rules.

Contacts include identity document, fingerprint, display name, optional avatar reference, verification state, trust state and local metadata. Verification supports manual fingerprint comparison and QR-based exchange.

## 6. Cryptographic lifecycle

### 6.1 1:1 session setup (conceptual)

1. Obtain identity document and verify it.
2. Validate device authorization/certificate.
3. Exchange prekey bundles.
4. Perform authenticated initial key agreement.
5. Establish session.
6. Derive session state.
7. Create message encryption context.
8. Ratchet on send/receive.
9. Recovery procedure for mismatched or lost state.

```mermaid
sequenceDiagram
    participant A as Alice
    participant D as Discovery
    participant B as Bob
    A->>D: Resolve identity
    D-->>A: Identity and device bundle
    A->>B: Authenticated encrypted setup
    B->>A: Setup response
    A->>A: Validate session state
    B->>B: Validate session state
    A->>B: Encrypted message
```

### 6.2 Session state (logical)

```text
Session
├── session_id
├── peer_identity
├── peer_device
├── root_key (protected)
├── send_chain (protected)
├── receive_chain (protected)
├── ratchet_state (protected)
├── skipped_key_store (bounded)
├── session_status
├── created_at
└── last_activity
```

Session state must be encrypted at rest, excluded from logs, inaccessible through UI APIs, bounded, and persisted atomically.

### 6.3 Message encryption

```text
Plaintext -> Serialize -> Session encryption -> Encrypted payload
          -> Protocol envelope -> Network
```

Require AEAD, nonce uniqueness, context binding, versioning, sender/session context and replay protection. Transport security is not a replacement for E2EE.

## 7. Network

### 7.1 Modes

- Direct P2P connection.
- Relay fallback.
- Discovery.
- Local network discovery.
- User-configured bootstrap/discovery nodes.

Bootstrap nodes assist discovery; they are not custodians of message contents or identity authority.

### 7.2 Candidate transport

QUIC via libp2p for multiplexed reliable streams and transport security. Validate platform support, interoperability and operational characteristics before final lock-in.

### 7.3 Peer state

```text
PeerState
├── peer_identity
├── peer_address_set
├── connection_state
├── last_seen
├── discovery_source
├── reliability_score
├── trust_state
├── resource_usage
└── capabilities
```

### 7.4 Lifecycle

```mermaid
stateDiagram-v2
    Unknown --> Discovered
    Discovered --> Connecting
    Connecting --> Connected
    Connecting --> Failed
    Connected --> Idle
    Idle --> Connected
    Connected --> Disconnected
    Failed --> Discovered
    Disconnected --> Discovered
```

### 7.5 Limits

Configurable caps for concurrent/pending connections, streams per peer, discovery rate, inbound packet size, relay payload, buffered bytes, timeout and reconnect backoff.

## 8. Protocol envelope and framing

Logical Protobuf schema:

```protobuf
message Envelope {
  uint32 protocol_version = 1;
  bytes packet_id = 2;
  bytes sender_identity = 3;
  bytes sender_device = 4;
  uint64 created_at = 5;
  uint32 packet_type = 6;
  bytes payload = 7;
  bytes signature = 8;
}
```

| Field | Purpose |
|---|---|
| protocol_version | Version |
| packet_id | Unique packet identifier |
| sender_identity | Identity reference |
| sender_device | Device reference |
| created_at | Timestamp |
| packet_type | Packet classification |
| payload | Payload |
| signature | Authentication/integrity as defined per packet type |

This is a logical schema, not a finalized signing contract. Define signed fields, canonical encoding, size limits, mandatory fields and version compatibility. Different packet types may use distinct authentication requirements.

Packet classes: IDENTITY, PREKEY, SESSION_INIT, MESSAGE, MESSAGE_ACK, MESSAGE_STATUS, SYNC, GROUP, ATTACHMENT, ATTACHMENT_CHUNK, DISCOVERY, PING, PONG, CAPABILITIES, RELAY, CALL_SIGNAL, CONTROL.

Stream framing: fixed-width length prefix followed by serialized envelope. Bound length; reject invalid sizes; tolerate partial reads; avoid unbounded allocation; establish explicit stream context.

## 9. Message model

```text
Message
├── message_id
├── conversation_id
├── sender_identity
├── sender_device
├── local_sequence
├── remote_sequence
├── message_type
├── encrypted_payload
├── content_hash
├── sent_at
├── received_at
├── edited_at
├── expires_at
├── delivery_state
├── flags
└── parent_message_id
```

Message types include text, reply, attachment, image, video, audio, voice note, sticker, location, contact card, system event, poll, reaction, edit, delete and forward reference.

Delivery state (conceptual):

```mermaid
stateDiagram-v2
    Draft --> Queued
    Queued --> Encrypting
    Encrypting --> Ready
    Ready --> Sending
    Sending --> Sent
    Sending --> Retry
    Retry --> Sending
    Sent --> Delivered
    Delivered --> Read
    Queued --> Failed
    Sending --> Failed
    Failed --> Retry
```

Delivery status is local interpretation; acknowledgements must be authenticated and bound to message/device context.

Message IDs: 128-bit random identifier, generated before enqueue, stable across retry and not derived from plaintext. Idempotency key is conversation ID + message ID, with authenticated sender/device validation.

## 10. SQLite storage

### 10.1 Tables

| Table | Purpose |
|---|---|
| identities | Identity metadata |
| devices | Local/remote devices |
| contacts | Contacts |
| contact_addresses | Address hints |
| conversations | Conversation metadata |
| messages | Message records |
| message_revisions | Edit history |
| message_receipts | Delivery/read states |
| reactions | Reactions |
| sessions | Crypto session state |
| prekeys | Prekey lifecycle |
| groups | Group metadata |
| group_members | Membership |
| group_crypto_state | MLS state |
| attachments | Attachment metadata |
| attachment_chunks | Chunk metadata |
| transfer_jobs | Transfer queue |
| outbox | Outgoing packets |
| inbox | Incoming processing |
| peer_cache | Discovery cache |
| peer_connections | Connection history |
| sync_state | Device sync state |
| bookmarks | Saved messages |
| settings | Settings |
| events | Persisted event state/cursor |
| schema_migrations | Migration tracking |

### 10.2 Core SQL schema (illustrative)

```sql
PRAGMA foreign_keys = ON;

CREATE TABLE identities (
    identity_id BLOB PRIMARY KEY,
    public_document BLOB NOT NULL,
    created_at INTEGER NOT NULL,
    identity_version INTEGER NOT NULL
);

CREATE TABLE devices (
    device_id BLOB PRIMARY KEY,
    identity_id BLOB NOT NULL,
    certificate BLOB NOT NULL,
    status INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    last_seen_at INTEGER,
    FOREIGN KEY(identity_id) REFERENCES identities(identity_id)
);

CREATE TABLE contacts (
    contact_id BLOB PRIMARY KEY,
    identity_id BLOB NOT NULL UNIQUE,
    display_name TEXT NOT NULL,
    trust_state INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE conversations (
    conversation_id BLOB PRIMARY KEY,
    conversation_type INTEGER NOT NULL,
    title TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    archived INTEGER NOT NULL DEFAULT 0,
    muted INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE messages (
    message_id BLOB PRIMARY KEY,
    conversation_id BLOB NOT NULL,
    sender_identity BLOB NOT NULL,
    sender_device BLOB,
    local_sequence INTEGER,
    message_type INTEGER NOT NULL,
    encrypted_payload BLOB,
    content_hash BLOB,
    sent_at INTEGER,
    received_at INTEGER,
    edited_at INTEGER,
    expires_at INTEGER,
    delivery_state INTEGER NOT NULL,
    flags INTEGER NOT NULL DEFAULT 0,
    parent_message_id BLOB,
    FOREIGN KEY(conversation_id)
        REFERENCES conversations(conversation_id)
);

CREATE INDEX idx_messages_conversation
ON messages(conversation_id, received_at);

CREATE INDEX idx_messages_expiry
ON messages(expires_at);

CREATE TABLE outbox (
    outbox_id INTEGER PRIMARY KEY AUTOINCREMENT,
    message_id BLOB NOT NULL,
    destination BLOB NOT NULL,
    packet BLOB NOT NULL,
    state INTEGER NOT NULL,
    retry_count INTEGER NOT NULL DEFAULT 0,
    next_attempt_at INTEGER,
    created_at INTEGER NOT NULL
);

CREATE TABLE transfer_jobs (
    job_id BLOB PRIMARY KEY,
    attachment_id BLOB NOT NULL,
    direction INTEGER NOT NULL,
    state INTEGER NOT NULL,
    bytes_total INTEGER,
    bytes_transferred INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL
);
```

This is a baseline schema. Production design must add constraints, indexes, migrations, secret handling, blob references, WAL/checkpoint policy, retention and integrity validation.

### 10.3 Storage policy

- SQLite WAL mode.
- Prepared statements.
- Transactional state transitions.
- Background checkpoints.
- Batched writes.
- Explicit migration versions.
- Integrity checks.
- Bounded FTS index.
- Separate blob storage.
- Periodic cleanup.
- Avoid frequent VACUUM.

### 10.4 Storage tiers

- **Hot:** active chats, recent messages, session state, immediate queues.
- **Warm:** older searchable history, optionally compressed.
- **Cold:** archived data and attachments that may be offloaded.

## 11. Attachments

Large attachments are not stored as SQLite BLOBs.

```text
storage/
├── nodus.db
├── blobs/
│   ├── 00/
│   ├── 01/
│   └── ...
├── temp/
├── cache/
└── backups/
```

Metadata:

```text
Attachment
├── attachment_id
├── message_id
├── filename
├── mime_type
├── size
├── plaintext_hash
├── encrypted_blob_reference
├── encryption_metadata
├── chunk_size
├── chunk_count
├── created_at
└── attachment_state
```

Filename, size and MIME can leak metadata; protect or minimize disclosure where practical.

Each chunk should be bounded, independently encrypted, integrity checked, retransmittable, resumable and locally indexed. Define concurrency, chunk size, attachment size, pending transfer count, temporary disk quota, retry count and bandwidth limits.

Transfer state:

```mermaid
stateDiagram-v2
    Pending --> Preparing
    Preparing --> Ready
    Ready --> Transferring
    Transferring --> Paused
    Paused --> Transferring
    Transferring --> Verifying
    Verifying --> Complete
    Verifying --> Failed
    Failed --> Transferring
    Complete --> Stored
```

## 12. Groups — MLS

Use an MLS implementation, not a homegrown group key protocol.

```text
Group
├── group_id
├── group_name
├── group_version
├── group_state
├── membership_state
├── mls_group_id
├── created_at
└── updated_at
```

Operations: create, add/remove member, role changes, key update, metadata update, leave, rejoin, verification and recovery.

Membership changes must update cryptographic state according to MLS. Removing a participant should prevent decrypting future messages, subject to protocol correctness and previously obtained data.

Application roles: Owner, Admin, Member, Restricted. Application authorization and MLS cryptographic membership are distinct concerns.

## 13. Multi-device sync

Sync is an encrypted exchange between authorized devices, potentially routed via relays; it is not a central server dependency.

Sync objects: identity metadata, contact changes, conversation metadata, message references/content as authorized, read state, settings, saved messages, group state, attachment metadata and device authorization state.

Strategies: event-based sync, versioned state, explicit conflict resolution, tombstones, idempotent replay and bounded event history.

| Object | Resolution |
|---|---|
| Contact name | Last-write-wins, timestamped |
| Message | Immutable original |
| Edit | Revision history |
| Delete | Tombstone |
| Settings | Last-write-wins |
| Group | MLS-defined |
| Device revoke | Security-priority operation |
| Read state | Merge monotonic state where possible |

## 14. API and event system

Typed commands and queries form the UI API.

Commands:
- CreateIdentity, ImportIdentity
- AddContact, RemoveContact
- CreateConversation, SendMessage
- EditMessage, DeleteMessage, ReactToMessage, MarkRead
- CreateGroup, UpdateGroup, AddGroupMember, RemoveGroupMember
- UploadAttachment, DownloadAttachment
- StartCall, JoinCall, LeaveCall
- SearchMessages, ArchiveConversation
- ExportBackup, RestoreBackup
- RevokeDevice, UpdateSettings

Events:
- IdentityCreated, IdentityImported
- ContactAdded, ContactUpdated, ContactRemoved
- ConversationCreated, ConversationUpdated, ConversationArchived
- MessageReceived, MessageQueued, MessageSent, MessageDelivered, MessageRead, MessageEdited, MessageDeleted, MessageFailed
- AttachmentTransferStarted, AttachmentTransferProgress, AttachmentTransferPaused, AttachmentTransferCompleted, AttachmentTransferFailed
- PeerDiscovered, PeerConnected, PeerDisconnected
- GroupCreated, GroupUpdated, GroupMemberAdded, GroupMemberRemoved
- SyncStarted, SyncProgress, SyncCompleted, SyncFailed
- CallIncoming, CallOutgoing, CallConnected, CallEnded
- StorageWarning, ResourceLimitReached, SecurityWarning

Event envelope:

```text
ApplicationEvent
├── event_id
├── event_type
├── occurred_at
├── entity_id
├── correlation_id
└── payload
```

Use bounded typed channels. Critical events should be persisted or guaranteed handled. UI events may coalesce; progress events may be dropped; durable state transitions must not be lost. Shutdown must be orderly.

## 15. Resource manager

Profiles:
- **Eco:** minimal connections, slower discovery, small queues and reduced background activity.
- **Balanced:** default; balanced discovery and transfers.
- **Performance:** higher concurrency and faster sync/transfer.

Controls: RAM cache and queue limits, CPU scheduling/backoff, disk quotas and retention, network rate limits, connection caps, transfer concurrency, search index budget, background activity and relay storage.

Memory requirements: bounded buffers, bounded peer lists, bounded event queues, chunked transfer, lazy history, pagination, cache eviction, allocation limits and no duplicated decoded payloads when avoidable.

Initial idle RAM targets (hypotheses, not measured):
| Profile | Target | Connection behavior |
|---|---:|---|
| Eco | 50–100 MB | Low |
| Balanced | 100–200 MB | Moderate |
| Performance | 200–350 MB | Higher |

Benchmark and revise these targets on real Windows, Linux, macOS and mobile devices.

## 16. Search

Local search uses SQLite FTS5, incremental indexing, bounded index size, index rebuild support, excluded conversations and optional attachment metadata indexing.

```text
SearchQuery
├── text
├── conversation_filter
├── sender_filter
├── date_range
├── attachment_filter
├── result_limit
└── cursor
```

Result includes message ID, conversation, sender, timestamp, snippet and matched fields. No server-side content index.

## 17. Relay and offline delivery

Relay is not message owner. It may temporarily hold encrypted packets, delivery tokens, expiry metadata, routing information and bounded queues.

It must not receive plaintext message bodies, plaintext attachment contents, private keys or session keys.

```mermaid
sequenceDiagram
    participant A as Sender
    participant R as Relay
    participant B as Receiver
    A->>R: Encrypted packet
    R->>R: Temporary storage
    B->>R: Fetch pending
    R->>B: Encrypted packet
    B->>B: Validate and decrypt
    B->>R: ACK
    R->>R: Cleanup
```

Relay storage must be quota-bounded, expiring, authenticated, rate-limited and abuse-resistant. Relay expiration does not imply local history expiration.

## 18. Calls

WebRTC-based calls with P2P connectivity and relay fallback. Signaling is carried through the Nodus network and authenticated. Define call state machine, permission lifecycle, audio/video device handling, congestion control, NAT traversal, call participant policy, UI privacy indicators and call resource limits. Calls may require external media infrastructure in some topologies; this is a design dependency to evaluate.

## 19. Privacy and security

Threat model:
- malicious network peers;
- malicious or compromised relay;
- network metadata exposure;
- local device compromise;
- backup leakage;
- spam and resource-exhaustion attacks;
- malicious payloads and malformed protocol data;
- identity impersonation attempts;
- compromised authorized device.

Controls:
- E2EE and authenticated protocol messages;
- identity/device verification and revocation;
- encrypted local storage and protected secret storage;
- minimized metadata;
- bounded parsing and allocation;
- rate limiting;
- fuzz testing;
- secure defaults;
- privacy-safe logs;
- backup encryption;
- dependency audits;
- protocol downgrade resistance;
- recovery and incident procedures.

Security review must define precisely which metadata remains visible to peers, relays, DHT operators and local observers.

## 20. Backup and recovery

Encrypted backup should include configurable identity, authorized device metadata, contacts, conversation data, message history, settings, attachment references and relevant cryptographic state where safe and supported.

Requirements:
- strong backup encryption;
- recovery key or passphrase flow;
- versioned format;
- integrity validation;
- restore preview;
- recovery testing;
- optional selective backup;
- no plaintext cloud backup by default.

## 21. Ephemeral messages and retention

Expiry is a local and protocol-level feature with clear semantics. Define whether expiry starts on send, delivery or read, and what each device/relay can enforce.

Use deletion scheduling, tombstones where required for synchronization, blob cleanup and index cleanup. Explain that deletion cannot guarantee removal of copies already saved by recipients or backups.

## 22. Notifications and background execution

- OS-specific background task handling.
- Minimal wakeups.
- Prioritized queues.
- Notification privacy controls.
- No message plaintext in notifications unless explicitly enabled.
- Retry with exponential backoff.
- Background resource budget.
- Platform-specific delivery constraints documented.

## 23. Moderation and abuse controls

- Block and mute.
- Contact request policy.
- Group permissions.
- Spam throttling.
- Rate limits.
- Report workflow with explicit user consent.
- Local abuse heuristics.
- Relay abuse policies.
- No centralized content scanning of E2EE messages.

## 24. Test and quality strategy

- Unit tests for domain and state machines.
- Protocol compatibility tests.
- Integration tests with simulated peers.
- Network partition/reconnect tests.
- Property-based tests.
- Fuzzing of framing, serialization and protocol parsing.
- Database migration tests.
- Crash/recovery tests.
- Storage quota tests.
- Resource benchmark suite.
- Crypto review and interoperability tests.
- UI accessibility tests.
- Multi-platform CI.

## 25. Proposed implementation roadmap

1. Workspace, API contracts, CI, logging, settings, lifecycle.
2. Identity, device model, secure secret storage, identity verification.
3. SQLite, migrations, core entities, local messaging.
4. Crypto session integration and protocol envelope.
5. P2P transport, discovery, connection lifecycle.
6. Reliable message delivery, ACK, retry, outbox/inbox.
7. Relay and offline delivery.
8. Attachments, chunking and resumable transfer.
9. Groups and MLS integration.
10. Multi-device sync and backup.
11. Search, retention, ephemeral messages.
12. Calls, notification/background integration.
13. Moderation, hardening, fuzzing and release readiness.

Each phase has exit criteria, test coverage, security review and benchmark checkpoints. Timeline should be estimated only after implementation scope, staffing and platform constraints are decided.

## 26. Decisions still requiring ADRs

- Identity document canonical encoding and signature format.
- Exact 1:1 cryptographic protocol and library.
- MLS library and interoperability target.
- Database encryption approach and OS key integration.
- Signed protocol envelope and authentication per packet type.
- DHT privacy and discovery strategy.
- Relay protocol, storage quotas and abuse model.
- Multi-device synchronization model.
- Backup and recovery design.
- Call infrastructure and topology.
- Mobile background limitations.
- Attachment encryption and chunk format.
- Protocol compatibility, downgrade and migration policy.
- Memory/CPU/disk benchmark targets per platform.

## 27. Definition of architectural success

Nodus architecture is ready to move into implementation when:
- Rust module boundaries and dependency direction are approved.
- Protocol schemas and framing are reviewed.
- Crypto choices and key lifecycle are reviewed.
- DB schema and migration strategy are approved.
- Resource budgets and benchmark plan are established.
- Threat model and security acceptance criteria are documented.
- CI, integration tests and fuzzing harness are in place.
- ADRs exist for unresolved high-impact decisions.

---
**Nodus Messenger — Technical Architecture v1.0 — Draft baseline.**
