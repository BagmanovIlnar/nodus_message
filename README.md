# Nodus

Децентрализованный мессенджер P2P со сквозным шифрованием (Rust, MLS), интерфейс на iced 0.14 «как в Telegram Desktop». До независимого аудита криптографии — alpha.

**Текущий выпуск — [0.1.0](CHANGELOG.md)** (30.11.2026): сборки Windows / Linux / macOS — на странице [Releases](https://github.com/BagmanovIlnar/nodus_message/releases).

**Состояние (30.11.2026):** v1 alpha по объёму — закрыты M0–M7 и минимум M8/M9: E2EE 1:1 и группы (MLS, OpenMLS) по прямой сети и через релей, приглашения по ссылке и QR, код безопасности, «Запросы», очередь с повторами и офлайн‑доставкой (спул релея, в памяти или на диске), вложения до 100 МиБ (альбомы, просмотрщик, докачка), голосовые сообщения, звонок 1:1 (сигнал в MLS, аудио Opus по UDP с обходом NAT, видео с камеры на macOS, дозвон без соединения), реакции и общий закреп, резервная копия с вложениями, экран «Хранилище», уведомления и «Не беспокоить», ru/en, инъекции сбоев вплоть до `kill -9`. **Не сделано (после v1):** настоящие несколько устройств на аккаунт, эхоподавление, видео на Linux/Windows. Сделано сверх того (30.11.2026, ночь): TLS к релею с закреплением отпечатка (`tls://`), UDP‑медиа с обходом NAT (STUN на релее), видео в звонках (камера macOS), Opus, Argon2id, «кто отреагировал», новая группа с офлайн‑участником. Подробно — `NODUS_IMPLEMENTATION_PLAN.md`, `docs/adr/ADR-031-finishing-v1.md`, `docs/THREAT_MODEL.md`, руководство — `docs/USER_GUIDE.md`.

## Запуск

```sh
cargo run --release -- --demo          # проба: база в памяти, без ключевницы и файла
cargo run --release                    # рабочая база: SQLCipher-файл, ключ в ключевнице ОС
cargo run --release -- --demo --seed --shot=shot.png --size=1100x700 [--night]   # снимок для сравнения с Telegram Desktop
```

Инструмент — `rust-toolchain.toml` (1.100.0, rustfmt, clippy); `protoc` не нужен; нужны `cmake` (libopus для звонков) и `perl` (OpenSSL для SQLCipher — собирается из исходников и линкуется статически, поэтому бинарник самодостаточен на всех ОС).
## Два собеседника на одной машине

По приглашению — так ключи собеседника проверяются, а не берутся на веру. У Алисы: шестерёнка → «Копировать» у приглашения (ссылка `nodus://invite#…`, внутри её адрес и ключи). У Боба: ⌘N / Ctrl+N → вставить ссылку → «Подключиться». У Боба в шапке будет «проверен по приглашению», у Алисы Боб — «не проверен», пока она не сверит код безопасности: клик по шапке чата → «Информация о контакте».

Быстро (база в памяти, без запросов ключевницы; после закрытия окна история пропадает):

```sh
target/release/nodus --demo --name=Алиса --port=4880 &
target/release/nodus --demo --name=Боб --port=4881 &
```

Надолго (своя зашифрованная база на профиль; macOS спросит доступ к ключевнице — «Всегда разрешать»):

```sh
target/release/nodus --name=Алиса &
target/release/nodus --profile=bob --name=Боб --port=4881 &
```

Без приглашения — по адресу (доверие первому ключу): ⌘N → `127.0.0.1:4881` → «Подключиться». Появится чат; сообщения уходят сразу, у собеседника — «в сети», у отправителя — «доставлено». Собеседник пропал — часики, повтор через 10–20–40–80 с, затем красный крест «не отправлено»: клик по сообщению или «Повторить отправку» в меню. В локальной сети вместо `127.0.0.1` — IP собеседника. Ctrl+Tab / Ctrl+Shift+Tab листают чаты. Без кликов: `nodus --demo --connect=<ссылка или адрес>`; `NODUS_PRINT_INVITE=1 nodus --demo …` печатает свою ссылку приглашения в stdout.

Правка и удаление своего сообщения подтягиваются у собеседника; правый клик по чату в списке — закрепить, без звука, заблокировать, удалить. Шестерёнка — настройки: имя, тема, свой ID, отпечаток и приглашение (копируются).

Границы этого среза — в `docs/adr/ADR-019-transport-slice.md`: доверие собеседнику по первому ключу, без сверки отпечатка; только прямое соединение.

## Релей

Без прямого соединения (NAT, разные сети) — `nodus-relay`: тупой переносчик
байтов, содержимого не видит. Оба указывают его адрес в настройках (или
`--relay=адрес:порт`); офлайн‑сообщения копятся в спуле — в памяти, а с
`--spool-dir=каталог` переживают перезапуск релея. С `tls://адрес:порт` клиент
ходит по TLS и закрепляет отпечаток самоподписанного сертификата релея при
первом подключении (ADR‑031); релей печатает отпечаток при старте.

```sh
target/release/nodus-relay --listen=0.0.0.0:7100 --spool-dir=/var/lib/nodus-relay   # TLS; --no-tls — без
target/release/nodus --relay=tls://203.0.113.7:7100
```

## Проверки

```sh
cargo fmt --check && cargo clippy --locked --all-targets -- -D warnings && cargo test --locked
cargo run --locked --release --manifest-path tools/spikes/mls-openmls/Cargo.toml   # спайк A: MLS + одна транзакция, 2/3/10 участников
cd crates/nodus-protocol && cargo +nightly fuzz run framing -- -max_total_time=300   # fuzz (нужен cargo install cargo-fuzz)
cargo deny check && cargo audit          # зависимости; исключения — только с причиной в deny.toml
```

То же делает CI (`.github/workflows/ci.yml`) на macOS, Linux и Windows.

## Документы

| Файл | Роль |
|---|---|
| `NODUS_ENGINEERING_SPEC_V1.md` | engineering baseline — главный источник решений |
| `NEW_NODUS_PROTOCOL_SPEC_V1.md` | wire-протокол (приведён к baseline, раздел 0) |
| `TECH_ARCH_v1.md` | техническая архитектура |
| `NODUS_PLAN.md` | продуктовая спецификация |
| `NODUS_IMPLEMENTATION_PLAN.md` | план реализации, вехи M0–M9, ход работ |
| `docs/adr/` | решения ADR-007…031 |
| `docs/THREAT_MODEL.md` | модель угроз: что защищено, от кого, что нет |
| `docs/USER_GUIDE.md` | руководство пользователя |
| `docs/RELAY_PRIVACY.md` | что видит и хранит релей (для операторов) |
| `CHANGELOG.md` | журнал версий; 0.1.0 — что внутри, известные границы |
| `packaging/` | DMG‑скрипт (macOS), `.desktop`, иконка; deb/rpm — `cargo deb` / `cargo generate-rpm` |

## Сборка

| Крейт | Что делает |
|---|---|
| `crates/nodus-protocol` | protobuf-схема провода, canonical preimage подписей, varint-кадрирование, протокол релея, золотые векторы, fuzz |
| `crates/nodus-relay` | релей: подписанная регистрация, каналы между AID как перенос байтов, присутствие (ADR‑029) |
| `crates/nodus-core` | личность, зашифрованная база, MLS-ключи и группы, сетевой движок (команды и события) |
| `crates/nodus-ui` (бинарник `nodus`) | окно на iced |
| `tools/spikes/mls-openmls` | спайк: OpenMLS в одной транзакции SQLite (вне workspace) |

## Релизы

`.github/workflows/release.yml`: пуш тега `v*` (или «Run workflow») собирает под три ОС
и выкладывает в GitHub Release / артефакты:

| ОС | Файлы |
|---|---|
| Windows | `nodus-<вер>-windows-x86_64.zip` — `nodus.exe`, `nodus-relay.exe` |
| Linux | `nodus_<вер>-1_amd64.deb`, `nodus-<вер>-1.x86_64.rpm`, `nodus-<вер>-linux-x86_64.tar.gz` |
| macOS | `nodus-<вер>.dmg` (Nodus.app), `nodus-<вер>-macos-arm64.zip` |

Вручную: `packaging/build-dmg.sh` (macOS), `cargo deb` и `cd crates/nodus-ui && cargo generate-rpm`
(Linux, метаданные в `crates/nodus-ui/Cargo.toml`). На Linux нужны `libasound2-dev` и `cmake`
(libopus из исходников).
