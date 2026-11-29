# Nodus — полная спецификация продукта и план разработки

> Рабочее название. Децентрализованный P2P-мессенджер на Rust с E2EE, локально контролируемой историей, временным распределённым хранением, multi-device и низким потреблением ресурсов.  
> Статус документа: Product Specification v1.0 — исходная концепция, подлежащая технической проверке и security review.

## Принципы

- **Decentralized-first:** отсутствие обязательного центрального сервера.
- **Privacy-first:** сквозное шифрование, минимизация метаданных.
- **Resource-efficient:** ограниченное RAM, диск, CPU, сеть и фоновые задачи.
- **User-controlled:** контроль истории, устройств, ключей, backup и хранения.
- **Open protocol:** документированные форматы, возможность независимых реализаций.

## Целевые платформы

- [ ] Windows
- [ ] Linux
- [ ] macOS
- [ ] Android
- [ ] iOS
- [ ] Web (низкий приоритет; сложности фонового P2P, хранения ключей и сетевых ограничений)

---

## 1. Идентичность пользователя

### 1.1 Создание идентичности
- [ ] Генерация криптографической идентичности.
- [ ] Генерация ключей устройств/сессий.
- [ ] Локальный ID.
- [ ] Короткий ID для обмена.
- [ ] QR-код.
- [ ] Fingerprint.
- [ ] Backup / recovery flow.

### 1.2 Профиль
- [ ] Username.
- [ ] Display name.
- [ ] Avatar.
- [ ] Описание.
- [ ] Статус.
- [ ] Online/idle/offline — опционально.
- [ ] Публичные контакты — опционально.
- [ ] Настройки видимости.

### 1.3 Управление идентичностью
- [ ] Несколько идентичностей.
- [ ] Переключение идентичностей.
- [ ] Удаление.
- [ ] Изменение профиля.
- [ ] Смена псевдонима.
- [ ] Ротация ключей.
- [ ] Просмотр fingerprint.
- [ ] QR-верификация.
- [ ] Проверка fingerprint контакта.
- [ ] История изменений ключей.
- [ ] Приостановка идентичности.
- [ ] Восстановление из backup.

## 2. Контакты

### 2.1 Добавление
- [ ] По ID.
- [ ] QR.
- [ ] Ссылка-приглашение.
- [ ] Файл контакта.
- [ ] P2P discovery, если разрешено.
- [ ] Прямой обмен ID.
- [ ] Добавление участника группы в контакты с разрешением.

### 2.2 Управление
- [ ] Список контактов.
- [ ] Избранное.
- [ ] Группировка.
- [ ] Локальное переименование.
- [ ] Локальные заметки.
- [ ] Удаление.
- [ ] Блокировка.
- [ ] Игнорирование.
- [ ] Мьют.
- [ ] Настройки приватности для каждого контакта.
- [ ] Статус доверия.
- [ ] Статус доставки.

### 2.3 Запросы на общение
- [ ] Ограничение сообщений незнакомцев.
- [ ] Приглашение.
- [ ] Принятие / отклонение.
- [ ] Ограничение запросов.
- [ ] Фильтр подозрительных запросов.
- [ ] Скрытие онлайн-статуса от незнакомцев.

## 3. Личные чаты

### 3.1 Основные возможности
- [ ] Текстовые сообщения.
- [ ] Редактирование.
- [ ] Удаление локально.
- [ ] Удаление у обоих (best-effort, с явными ограничениями).
- [ ] Ответ.
- [ ] Цитирование.
- [ ] Пересылка.
- [ ] Реакции.
- [ ] Emoji.
- [ ] Ограниченное безопасное форматирование / Markdown.
- [ ] Ссылки и previews — с privacy controls.
- [ ] Saved messages.
- [ ] Закладки.
- [ ] Пины.
- [ ] Поиск.
- [ ] Выделение нескольких сообщений.
- [ ] Копирование.
- [ ] Экспорт.
- [ ] Вложения.
- [ ] Временные сообщения.
- [ ] Черновики.
- [ ] Системные события.

### 3.2 Статусы
- [ ] Draft.
- [ ] Queued.
- [ ] Sent (сетевой механизм принял).
- [ ] Delivered (подтверждение устройства).
- [ ] Read (опционально).
- [ ] Failed.
- [ ] Expired.

### 3.3 Взаимодействия
- [ ] Reply.
- [ ] Reaction.
- [ ] Mention.
- [ ] Forward.
- [ ] Pin.
- [ ] Quote.
- [ ] Cancel send / revoke, если протокол и получатели поддерживают.
- [ ] Draft autosave.

### 3.4 Редактирование и удаление
- [ ] Версионирование события.
- [ ] Edit event.
- [ ] Delete event.
- [ ] Sync изменений.
- [ ] Обработка конфликтов.
- [ ] Явное предупреждение: удаление не гарантирует удаление копий, скриншотов, экспортов или офлайн-устройств.

## 4. Группы

### 4.1 Создание
- [ ] Создание группы без централизованного сервера.
- [ ] Название.
- [ ] Описание.
- [ ] Аватар.
- [ ] Group ID.
- [ ] Добавление участников.
- [ ] Приглашения.
- [ ] QR.
- [ ] Invite link.
- [ ] Expiration / revocation invite.
- [ ] Настройки приватности.
- [ ] Закрытые группы.
- [ ] Ограниченный доступ.

### 4.2 Управление участниками
- [ ] Добавление.
- [ ] Удаление.
- [ ] Выход.
- [ ] Повторное приглашение.
- [ ] Блокировка.
- [ ] Ограничение сообщений.
- [ ] Администраторы.
- [ ] Передача прав.
- [ ] Просмотр участников.
- [ ] Проверка идентичностей.

### 4.3 Роли
- [ ] Owner.
- [ ] Admin.
- [ ] Moderator.
- [ ] Member.
- [ ] Restricted.

### 4.4 Функции
- [ ] Сообщения.
- [ ] Реакции.
- [ ] Ответы.
- [ ] Упоминания.
- [ ] Edit / delete.
- [ ] Pin.
- [ ] Вложения.
- [ ] Голосовые.
- [ ] Поиск.
- [ ] История.
- [ ] Мьют.
- [ ] Permissions.
- [ ] Управление участниками.

### 4.5 Техническая модель
- [ ] Group ID.
- [ ] Event model.
- [ ] Signed events.
- [ ] Versioned group state.
- [ ] Key rotation.
- [ ] Key update on member removal.
- [ ] Distributed event sync.
- [ ] Conflict resolution.
- [ ] Bounded history.
- [ ] State snapshots.
- [ ] Evaluate MLS for group cryptography; avoid custom crypto.

## 5. Голос, звонки и видео

### 5.1 Voice messages
- [ ] Record.
- [ ] Pause.
- [ ] Resume.
- [ ] Preview.
- [ ] Cancel.
- [ ] Send.
- [ ] Compression.
- [ ] Playback.
- [ ] Playback speed.
- [ ] Progress.
- [ ] Auto-download.
- [ ] Storage policy.
- [ ] Duration limit.

### 5.2 Audio calls
- [ ] P2P audio.
- [ ] E2EE.
- [ ] Mute.
- [ ] Device selection.
- [ ] Accept.
- [ ] Reject.
- [ ] End.
- [ ] Retry.
- [ ] Incoming call.
- [ ] Connection state.
- [ ] Relay fallback.

### 5.3 Video calls
- [ ] P2P video.
- [ ] One-to-one.
- [ ] Group calls.
- [ ] Camera switching.
- [ ] Video disable.
- [ ] Mute.
- [ ] Device selection.
- [ ] Adaptive quality.
- [ ] Relay.
- [ ] E2EE.

### 5.4 Screen sharing
- [ ] Share screen.
- [ ] Share window.
- [ ] Share monitor.
- [ ] Stop sharing.
- [ ] System audio where supported.

## 6. Вложения и файлы

### 6.1 Типы
- [ ] Images.
- [ ] Video.
- [ ] Audio.
- [ ] PDF.
- [ ] Text files.
- [ ] Archives.
- [ ] Arbitrary files.

### 6.2 Функции
- [ ] Send / receive.
- [ ] Preview.
- [ ] Size limits.
- [ ] Cancel.
- [ ] Pause.
- [ ] Resume.
- [ ] Streaming transfer.
- [ ] Progress.
- [ ] Integrity / hash check.
- [ ] Auto-download.
- [ ] Manual download.
- [ ] Per-contact / per-group rules.
- [ ] Local storage path.
- [ ] Cleanup.
- [ ] Cache.
- [ ] Image compression.
- [ ] Thumbnails.
- [ ] Quotas.

### 6.3 Storage design
- [ ] Files outside SQLite payload table.
- [ ] Encryption.
- [ ] Chunk/block transfer.
- [ ] Streaming encryption/decryption.
- [ ] Temp-file limits.
- [ ] Cache quota.
- [ ] Thumbnail quota.
- [ ] Aggregate storage quota.
- [ ] TTL for temporary files.

Suggested layout:

```text
data/
├── database/
│   └── messages.db
├── attachments/
│   ├── encrypted/
│   ├── thumbnails/
│   └── temporary/
├── identity/
├── cache/
└── backups/
```

## 7. P2P сеть

### 7.1 Roles
- [ ] Client peer.
- [ ] Peer.
- [ ] Relay.
- [ ] Storage peer.
- [ ] Bootstrap peer.
- [ ] Discovery peer.
- [ ] Role opt-in / configurable.

### 7.2 Discovery
- [ ] DHT.
- [ ] Bootstrap nodes.
- [ ] Peer discovery.
- [ ] LAN discovery.
- [ ] QR invitation.
- [ ] Direct connections.
- [ ] Known-peer address cache.
- [ ] Reconnection.
- [ ] Discovery limits.
- [ ] Flood protection.

### 7.3 Transport
- [ ] QUIC.
- [ ] Transport security via vetted implementation.
- [ ] TCP fallback where appropriate.
- [ ] Relay transport.
- [ ] Connection caps.
- [ ] Connection timeout.
- [ ] Idle timeout.
- [ ] Reconnect logic.
- [ ] Traffic priority.
- [ ] Rate limits.

### 7.4 NAT traversal
- [ ] Hole punching.
- [ ] NAT traversal support.
- [ ] Relay fallback.
- [ ] Direct/relay transition.
- [ ] Relay preference controls.

### 7.5 Restricted networks
- [ ] Relay support.
- [ ] Bandwidth throttling.
- [ ] Optional transport proxy support, subject to platform and protocol design.
- [ ] Network diagnostics.
- [ ] Manual peer endpoint.
- [ ] Transport toggles.

### 7.6 Network safety
- [ ] Rate limits.
- [ ] Replay protection.
- [ ] Flood protection.
- [ ] Packet size limits.
- [ ] Queue caps.
- [ ] Discovery query caps.
- [ ] Connection caps.
- [ ] Relay abuse controls.
- [ ] Isolation of network tasks.

## 8. Message delivery

### 8.1 Delivery flow
- [ ] Create message.
- [ ] Encrypt and sign.
- [ ] Persist locally.
- [ ] Direct delivery when possible.
- [ ] Relay / temporary storage when offline.
- [ ] Receiver verifies and persists.
- [ ] Ack.
- [ ] Deduplication.
- [ ] Cleanup according to retention policy.

### 8.2 Queues
- [ ] Outgoing queue.
- [ ] Incoming queue.
- [ ] Delayed messages.
- [ ] Retry.
- [ ] Priority.
- [ ] TTL.
- [ ] Error handling.
- [ ] Deduplication.
- [ ] Acknowledgements.
- [ ] Cleanup.
- [ ] Durable queue.
- [ ] Queue-size limits.

### 8.3 Offline delivery
- [ ] Persist sender's queue.
- [ ] Find relay/storage peer.
- [ ] Store encrypted message under quota.
- [ ] Deliver when recipient reconnects.
- [ ] Receiver ack.
- [ ] Retention/expiry cleanup.

### 8.4 Relay storage policy
- [ ] TTL.
- [ ] Message size limit.
- [ ] User quota.
- [ ] Peer quota.
- [ ] Replication policy.
- [ ] Delete/expiry rules.
- [ ] Ack semantics.
- [ ] Abuse mitigation.
- [ ] Storage opt-in.

## 9. Multi-device

### 9.1 Devices
- [ ] Add device.
- [ ] QR authorization.
- [ ] Identity association.
- [ ] Device-specific keys.
- [ ] Trusted devices list.
- [ ] Remove device.
- [ ] Revoke keys.
- [ ] Sync contacts.
- [ ] Sync settings.
- [ ] Sync chats.
- [ ] Sync history.
- [ ] Optional draft sync.
- [ ] Sync bookmarks.

### 9.2 Device model
- [ ] Device cryptographic identity.
- [ ] Device authorization proof.
- [ ] Revocation.
- [ ] Key rotation.
- [ ] Session/device audit.
- [ ] Independent device keys.

### 9.3 History sync
- [ ] New messages only.
- [ ] Sync history by time window.
- [ ] Sync selected chats.
- [ ] On-demand sync.
- [ ] Encrypted archive transfer.
- [ ] Sync via storage peers, where applicable.

## 10. History and storage

### 10.1 Policies
- [ ] Unlimited history (user-selected).
- [ ] Size-based limit.
- [ ] Time-based limit.
- [ ] Message-count limit.
- [ ] Clear individual chat.
- [ ] Clear all.
- [ ] Category cleanup.
- [ ] Attachment-only cleanup.
- [ ] Auto-cleanup.
- [ ] Manual cleanup.
- [ ] Export.
- [ ] Import.
- [ ] Archive.

### 10.2 Settings
- [ ] History quota.
- [ ] Attachment quota.
- [ ] Temporary-message TTL.
- [ ] Relay-storage TTL.
- [ ] Cache quota.
- [ ] Thumbnail quota.
- [ ] Cleanup policy.

### 10.3 Memory
- [ ] Paginated history reads.
- [ ] Lazy loading.
- [ ] Virtualized UI list.
- [ ] Bounded cache.
- [ ] Attachment cache limits.
- [ ] Cache pressure cleanup.
- [ ] Core memory budgets.
- [ ] Background task limits.
- [ ] Streaming.
- [ ] Queue limits.
- [ ] Avoid whole-file buffering.

### 10.4 Design principle
- Disk is the durable source for local history.
- RAM is a bounded working set.
- Queues and caches are limited and observable.

## 11. Search

### 11.1 Message search
- [ ] Text.
- [ ] Sender.
- [ ] Date.
- [ ] Date range.
- [ ] Attachments.
- [ ] Type.
- [ ] Chat.
- [ ] Pins.
- [ ] Bookmarks.
- [ ] Reactions.
- [ ] Keywords.
- [ ] Links.

### 11.2 Group search
- [ ] Member.
- [ ] Messages.
- [ ] Events.
- [ ] Dates.
- [ ] Attachments.
- [ ] Mentions.

### 11.3 Contact search
- [ ] Username.
- [ ] Local name.
- [ ] ID.
- [ ] Notes.
- [ ] Contact groups.

### 11.4 Search index
- [ ] Local-only.
- [ ] On-demand or opt-in.
- [ ] Disable.
- [ ] Delete.
- [ ] Size limit.
- [ ] Partial indexing.
- [ ] Consider encrypted database/index protection.
- [ ] Evaluate SQLite FTS5.

## 12. Security and privacy

### 12.1 Crypto and protocol
- [ ] E2EE personal chats.
- [ ] E2EE groups.
- [ ] Authenticated messages.
- [ ] Critical event signatures.
- [ ] Replay protection.
- [ ] Key rotation.
- [ ] Forward secrecy.
- [ ] Post-compromise security, as supported by vetted protocol.
- [ ] Fingerprint verification.
- [ ] Device key verification.
- [ ] Backup protection.
- [ ] Local storage protection.

### 12.2 Candidate protocol choices
- [ ] Evaluate Signal Protocol / Double Ratchet or a vetted compatible implementation for private sessions.
- [ ] Evaluate MLS for groups.
- [ ] Use vetted cryptographic libraries.
- [ ] Use BLAKE3 only in suitable contexts.
- [ ] Evaluate Ed25519 signatures.
- [ ] Evaluate X25519 key exchange.
- [ ] OS key store integration.
- [ ] Avoid custom cryptographic protocol design.

### 12.3 User privacy
- [ ] No mandatory phone.
- [ ] No mandatory email.
- [ ] No mandatory account server.
- [ ] Optional online status.
- [ ] Optional read receipts.
- [ ] Optional delivery receipts.
- [ ] Optional typing indicators.
- [ ] Hide activity.
- [ ] Avatar privacy.
- [ ] Description privacy.
- [ ] Profile access controls.
- [ ] Block contacts.
- [ ] Unknown-sender controls.
- [ ] Metadata minimization.

### 12.4 Device security
- [ ] Local database encryption.
- [ ] App lock.
- [ ] PIN.
- [ ] Password.
- [ ] Biometrics, where supported.
- [ ] Auto-lock.
- [ ] Key protection.
- [ ] Key deletion on identity removal.
- [ ] Backup protection.
- [ ] Warn about plaintext exports.
- [ ] Avoid content in logs.
- [ ] Notification privacy.

### 12.5 Abuse/security controls
- [ ] Anti-spam.
- [ ] Rate limiting.
- [ ] Request limits.
- [ ] Attachment limits.
- [ ] Relay quotas.
- [ ] Flood protection.
- [ ] Malformed packet protection.
- [ ] Replay protection.
- [ ] Signature validation.
- [ ] Identity/key-change alerts.
- [ ] Conflict detection.
- [ ] Block lists.
- [ ] Local/contextual reputation, optional.
- [ ] Network consumption caps.

## 13. Ephemeral messages

- [ ] Timer after send.
- [ ] Timer after read.
- [ ] Timer after delivery.
- [ ] Per-chat timer.
- [ ] Group timer.
- [ ] Defaults.
- [ ] Per-contact policy.
- [ ] Local copy cleanup.
- [ ] Relay copy cleanup.
- [ ] Attachment cleanup.
- [ ] Deletion event sync.
- [ ] Timer options: 30s, 1m, 5m, 1h, 24h, 7d, 30d, custom.
- [ ] Explain limitations: recipients can save/capture/export and offline copies may remain.

## 14. Notifications and background

### 14.1 Events
- [ ] Message.
- [ ] Contact message.
- [ ] Contact request.
- [ ] Mention.
- [ ] Reaction.
- [ ] Incoming call.
- [ ] Group invite.
- [ ] Group change.
- [ ] Key verification.
- [ ] Key change.
- [ ] Delivery error.
- [ ] File transfer completion.

### 14.2 Controls
- [ ] Global settings.
- [ ] Per-contact.
- [ ] Per-group.
- [ ] Mute.
- [ ] Do not disturb.
- [ ] Schedule.
- [ ] Hide content.
- [ ] Sound.
- [ ] Vibration.
- [ ] Per-event controls.
- [ ] Typing indicator toggle.

### 14.3 Background
- [ ] Low power.
- [ ] Background connection limits.
- [ ] Periodic updates.
- [ ] Network events.
- [ ] Durable queues.
- [ ] Crash restart.
- [ ] Platform limitations documentation.
- [ ] Optional push integration; document metadata trade-offs.

## 15. Moderation and abuse management

- [ ] Block.
- [ ] Local report.
- [ ] Group admin report.
- [ ] Remove member.
- [ ] Mute.
- [ ] Restrict messages.
- [ ] Disable attachments.
- [ ] Invite limits.
- [ ] Block list.
- [ ] Unknown-user filters.
- [ ] Link filters.
- [ ] File filters.
- [ ] Rate limits.
- [ ] Contact request limits.
- [ ] Group privacy controls.

### Admin tools
- [ ] Delete messages.
- [ ] Mute members.
- [ ] Restrict posting.
- [ ] Remove member.
- [ ] Block invites.
- [ ] Role changes.
- [ ] Invite management.
- [ ] Admin event history.

## 16. Backup and recovery

### 16.1 Backup contents
- [ ] Identity backup.
- [ ] Keys backup.
- [ ] Contacts backup.
- [ ] History backup.
- [ ] Settings backup.
- [ ] Group state backup.
- [ ] Metadata backup.

### 16.2 Formats
- [ ] Encrypted archive.
- [ ] Backup file.
- [ ] Password-based protection.
- [ ] QR transfer for limited data.
- [ ] Device transfer.

### 16.3 Recovery
- [ ] Identity restore.
- [ ] Contacts restore.
- [ ] History restore.
- [ ] Settings restore.
- [ ] Key restore.
- [ ] Integrity verification.
- [ ] Version checks.
- [ ] Format migration.

### 16.4 Policy
- [ ] Manual backup.
- [ ] Automatic backup.
- [ ] Backup reminders.
- [ ] Rotation.
- [ ] Copy count.
- [ ] Location choice.
- [ ] Local backup.
- [ ] External storage.
- [ ] User-selected cloud provider, optional.

## 17. UI / UX

### 17.1 Main navigation
- [ ] Chats.
- [ ] Contacts.
- [ ] Groups.
- [ ] Calls.
- [ ] Saved messages.
- [ ] Downloads.
- [ ] Settings.

### 17.2 Chat screen
- [ ] Header.
- [ ] Avatar.
- [ ] Status.
- [ ] Search.
- [ ] Call.
- [ ] Video call.
- [ ] Menu.
- [ ] History.
- [ ] Composer.
- [ ] Attachments.
- [ ] Emoji.
- [ ] Voice recording.

### 17.3 Settings screens
- [ ] Profile.
- [ ] Identity.
- [ ] Devices.
- [ ] Privacy.
- [ ] Security.
- [ ] Network.
- [ ] Storage.
- [ ] Notifications.
- [ ] Calls.
- [ ] UI.
- [ ] Backup.
- [ ] About.
- [ ] Diagnostics.

### 17.4 UI features
- [ ] Dark.
- [ ] Light.
- [ ] System theme.
- [ ] Accent colors.
- [ ] Font size.
- [ ] UI scale.
- [ ] Hotkeys.
- [ ] Personalization.
- [ ] Reduced motion.
- [ ] Accessibility.
- [ ] Localization.
- [ ] RTL support, if needed.

## 18. Resource manager

### 18.1 Controls
- [ ] Cache limit.
- [ ] History limit.
- [ ] Attachment limit.
- [ ] Relay storage limit.
- [ ] RAM budget (soft limits and best-effort enforcement).
- [ ] Bandwidth limit.
- [ ] Connection limit.
- [ ] Concurrent transfer limit.
- [ ] Background activity limit.
- [ ] Battery mode.
- [ ] Eco mode.
- [ ] Cache cleanup.

### 18.2 Profiles
- [ ] Eco: minimal network activity, bounded cache, slower sync.
- [ ] Balanced: normal operation.
- [ ] Performance: faster sync, larger working set.
- [ ] Custom: user-defined limits.

## 19. Saved messages and channels

### 19.1 Saved messages
- [ ] Personal notes.
- [ ] Saved messages.
- [ ] Saved files.
- [ ] Saved links.
- [ ] Bookmarks.
- [ ] Search.

### 19.2 Channels (separate subsystem)
- [ ] Public channels.
- [ ] Private channels.
- [ ] Subscribe.
- [ ] Admins.
- [ ] Posts.
- [ ] Attachments.
- [ ] Pins.
- [ ] Search.
- [ ] Invite links.
- [ ] Distribution model.
- [ ] Availability model.
- [ ] Subscriber management.
- [ ] Moderation model.

## 20. Automation and integrations

- [ ] Auto-cleanup.
- [ ] Rule-based blocking.
- [ ] Download management.
- [ ] Transport switching.
- [ ] Relay switching.
- [ ] Sync scheduling.
- [ ] Notification rules.
- [ ] Local API.
- [ ] CLI.
- [ ] Plugin API (future).
- [ ] Interoperability.
- [ ] Import / export.
- [ ] Open protocol.

## 21. Rust architecture

### 21.1 Workspace
- [ ] `nodus-core` — orchestration.
- [ ] `nodus-identity` — identity and devices.
- [ ] `nodus-crypto` — cryptographic operations.
- [ ] `nodus-network` — P2P, transport, discovery.
- [ ] `nodus-protocol` — message formats.
- [ ] `nodus-messaging` — personal messages.
- [ ] `nodus-groups` — groups and state.
- [ ] `nodus-storage` — database and local files.
- [ ] `nodus-sync` — multi-device sync.
- [ ] `nodus-media` — file/media.
- [ ] `nodus-calls` — calls.
- [ ] `nodus-search` — local search.
- [ ] `nodus-backup` — export/restore.
- [ ] `nodus-notifications` — notifications.
- [ ] `nodus-moderation` — block and limits.
- [ ] `nodus-settings` — configuration.
- [ ] `nodus-api` — UI API.

### 21.2 Candidate technology stack (subject to review)
- [ ] Rust.
- [ ] Tokio.
- [ ] libp2p.
- [ ] QUIC.
- [ ] SQLite.
- [ ] Evaluate SQLCipher or another vetted local database encryption strategy.
- [ ] Serde.
- [ ] Postcard.
- [ ] BLAKE3 in suitable contexts.
- [ ] MLS.
- [ ] Tauri for desktop, if web-based UI is chosen.
- [ ] Flutter or native mobile strategy.

### 21.3 Suggested repo layout
```text
nodus/
├── Cargo.toml
├── crates/
│   ├── nodus-core/
│   ├── nodus-identity/
│   ├── nodus-crypto/
│   ├── nodus-network/
│   ├── nodus-protocol/
│   ├── nodus-messaging/
│   ├── nodus-groups/
│   ├── nodus-storage/
│   ├── nodus-sync/
│   ├── nodus-media/
│   ├── nodus-calls/
│   ├── nodus-search/
│   ├── nodus-backup/
│   ├── nodus-notifications/
│   ├── nodus-moderation/
│   ├── nodus-settings/
│   └── nodus-api/
├── apps/
│   ├── desktop/
│   ├── mobile/
│   └── cli/
├── tools/
│   ├── network-test/
│   └── protocol-test/
├── docs/
│   ├── architecture/
│   ├── protocol/
│   └── security/
└── tests/
```

## 22. Non-negotiable product requirements

- [ ] No mandatory central server.
- [ ] End-to-end encryption.
- [ ] User-controlled identity.
- [ ] Local history.
- [ ] RAM bounds and monitoring.
- [ ] Disk quotas.
- [ ] Offline delivery, best-effort.
- [ ] P2P discovery.
- [ ] Relay fallback.
- [ ] Multi-device.
- [ ] Groups.
- [ ] Attachments.
- [ ] Calls.
- [ ] Resource manager.
- [ ] Transparent limitations and threat model.

## 23. Development roadmap

### Phase 1 — Foundation
- [ ] Protocol specification.
- [ ] Threat model.
- [ ] Identity model.
- [ ] Key management design.
- [ ] Workspace.
- [ ] Core API.
- [ ] Storage schema.
- [ ] Resource management.

### Phase 2 — Network
- [ ] P2P.
- [ ] Discovery.
- [ ] DHT.
- [ ] Transport.
- [ ] Relay.
- [ ] NAT traversal.
- [ ] Connection management.
- [ ] Network limits.

### Phase 3 — Security and delivery
- [ ] E2EE.
- [ ] Key management.
- [ ] Session management.
- [ ] Delivery queue.
- [ ] Offline delivery.
- [ ] Deduplication.
- [ ] Receipts.
- [ ] Spam protection.

### Phase 4 — Messaging
- [ ] Personal chats.
- [ ] Groups.
- [ ] Reactions.
- [ ] Edit.
- [ ] Delete.
- [ ] Reply.
- [ ] Forward.
- [ ] Bookmarks.
- [ ] Saved messages.

### Phase 5 — Storage and sync
- [ ] SQLite.
- [ ] Storage encryption.
- [ ] Search.
- [ ] Sync.
- [ ] Multi-device.
- [ ] Backup.
- [ ] Restore.
- [ ] Quotas.

### Phase 6 — Media
- [ ] Files.
- [ ] Images.
- [ ] Video.
- [ ] Voice messages.
- [ ] Streaming transfers.
- [ ] Cache.
- [ ] Size limits.

### Phase 7 — Clients
- [ ] Desktop UI.
- [ ] Settings.
- [ ] Accessibility.
- [ ] CLI.
- [ ] Mobile.

### Phase 8 — Calls and extensions
- [ ] Audio.
- [ ] Video.
- [ ] Screen sharing.
- [ ] Channels.
- [ ] Plugin API.

### Phase 9 — Reliability
- [ ] Test suite.
- [ ] Crypto audit.
- [ ] Protocol audit.
- [ ] Fuzz testing.
- [ ] Stress testing.
- [ ] Benchmarking.
- [ ] Crash recovery.
- [ ] Documentation.
- [ ] Release pipeline.

## 24. Images and diagrams

![Nodus architecture](images/architecture.svg)

![P2P network](images/p2p_network.svg)

![Delivery flow](images/delivery_flow.svg)

![Storage layers](images/storage_layers.svg)

![Identity and trust](images/identity_security.svg)

![Roadmap](images/roadmap.svg)

## 25. Design summary

Nodus should make the user's device the primary owner of identity and history. The network helps discover peers, deliver and optionally store encrypted data temporarily. Storage and resource consumption remain bounded and configurable. Cryptographic design should use vetted protocols and implementations rather than custom algorithms.

## 26. Open design questions (resolve before implementation)

- [ ] Identity recovery model and consequences of key loss.
- [ ] Whether to use Signal-style sessions, MLS, or another vetted protocol and how to compose them.
- [ ] Exact libp2p protocols and version compatibility.
- [ ] Relay and storage peer incentive/abuse model.
- [ ] Offline delivery privacy and metadata leakage.
- [ ] Group state and event conflict resolution.
- [ ] Mobile background strategy and push trade-offs.
- [ ] UI technology and platform-specific implementation.
- [ ] Storage encryption strategy, threat model and key derivation.
- [ ] Protocol versioning, migration and compatibility.
- [ ] Independent security audit requirements.
