//! Локальная база: SQLCipher (ключ — в [`crate::key`]), WAL, внешние ключи,
//! миграции refinery (номер + контрольная сумма, каждая в транзакции).

use crate::engine::Error;
use crate::model::*;
use rusqlite::{Connection, OptionalExtension, params};
use std::io::Read;
use std::path::{Path, PathBuf};

mod embedded {
    refinery::embed_migrations!("migrations");
}

/// Лимит текста сообщения — как полезная нагрузка конверта (baseline §14).
pub const MAX_TEXT_BYTES: usize = 1024 * 1024;

/// Страница базы. Новый `-wal` всегда с ней; WAL с другой страницей — не наш.
const PAGE_SIZE: u32 = 4096;

/// Общая часть `SELECT` для сообщений: поля `m`, очередь, файл и счётчики.
macro_rules! msg_head {
    () => {
        "m.id, m.conversation_id, m.sender, m.at, m.text, m.attachment, m.reply_to, m.edited, m.service, o.state, m.forwarded_from, f.len, f.got, (SELECT COUNT(*) FROM receipts r WHERE r.message_id = m.id AND r.read = 1), (SELECT COUNT(*) FROM members x WHERE x.conversation_id = m.conversation_id) - 1,"
    };
}
/// Реакции: «эмодзи ␟ mine ␟ имя» через «␞» (`parse_reactions`). Имя — личный
/// чат с этим AID, участник группы или «Вы».
macro_rules! msg_reactions {
    () => {
        " (SELECT group_concat(emoji || char(31) || (aid = (SELECT aid FROM identity WHERE id = 1)) || char(31) || CASE WHEN aid = (SELECT aid FROM identity WHERE id = 1) THEN 'Вы' ELSE COALESCE((SELECT c.title FROM conversations c WHERE c.peer_aid = x.aid LIMIT 1), (SELECT name FROM members mb WHERE mb.aid = x.aid AND mb.conversation_id = m.conversation_id), '') END, char(30)) FROM reactions x WHERE x.message_id = m.id)"
    };
}
/// `SELECT` с полями сообщения и общими `JOIN` (без `WHERE`).
macro_rules! msg_columns {
    () => {
        concat!(
            "SELECT ",
            msg_head!(),
            msg_reactions!(),
            " FROM messages m LEFT JOIN outbox o ON o.message_id = m.id LEFT JOIN files f ON f.message_id = m.id"
        )
    };
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHit {
    pub conversation_title: String,
    pub message: Message,
}

pub struct Storage {
    conn: Connection,
    /// Ключ, которым открыта база (для резервной копии, M9).
    db_key: Option<[u8; 32]>,
}

impl Storage {
    /// База в памяти со случайным ключом: тесты и `--shot`.
    pub fn open_in_memory() -> Result<Self, Error> {
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(|e| Error::Keychain(e.to_string()))?;
        Self::open_with_key(":memory:", &key)
    }

    /// База пользователя: [`Self::default_db_path`] и ключ из ключевницы.
    pub fn open_default() -> Result<Self, Error> {
        Self::open_profile(None)
    }

    /// База профиля (`--profile`): своя папка и своя запись в ключевнице, чтобы
    /// на одной машине жили два независимых пользователя.
    pub fn open_profile(profile: Option<&str>) -> Result<Self, Error> {
        let key = crate::key::db_key(profile)?;
        Self::open_with_key(
            default_db_path(profile)?
                .to_str()
                .ok_or("путь к базе не в UTF-8")?,
            &key,
        )
    }

    pub fn open_with_key(path: &str, key: &[u8; 32]) -> Result<Self, Error> {
        if path != ":memory:" {
            quarantine_foreign_wal(Path::new(path))?;
        }
        let mut conn = Connection::open(path)?;
        // Сырой ключ: строка вида `x'…'` (64 hex-символа) — SQLCipher узнаёт её
        // сам и не гоняет PBKDF2 при каждом открытии.
        let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
        conn.pragma_update(None, "key", format!("x'{hex}'"))?;
        // Неверный ключ проявляется только при первом обращении к данным.
        // Пустая база: страницу задаём явно, пока не создана первая таблица.
        let objects: i64 = conn
            .query_row("SELECT count(*) FROM sqlite_master", [], |r| {
                r.get::<_, i64>(0)
            })
            .map_err(|e| match &e {
                rusqlite::Error::SqliteFailure(f, _)
                    if f.code == rusqlite::ErrorCode::NotADatabase =>
                {
                    Error::BadKey
                }
                _ => e.into(),
            })?;
        if objects == 0 {
            conn.pragma_update(None, "page_size", PAGE_SIZE)?;
        }
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "busy_timeout", 5_000)?;
        Self::migrate(&mut conn, path, objects == 0)?;
        crate::mls::init_storage(&mut conn)?;
        Ok(Self {
            conn,
            db_key: Some(*key),
        })
    }

    /// Миграции refinery (номер + контрольная сумма). Перед накатом не пустой
    /// базы — копия `<база>.pre-migration.bak`: откат = закрыть приложение и
    /// подставить её. Не сошлась контрольная сумма применённой миграции — база
    /// не трогается (`Error::Migration`).
    fn migrate(conn: &mut Connection, path: &str, fresh: bool) -> Result<(), Error> {
        let runner = embedded::migrations::runner();
        let applied: Vec<String> = runner
            .get_applied_migrations(conn)
            .unwrap_or_default()
            .into_iter()
            .map(|m| m.name().to_owned())
            .collect();
        let pending: Vec<&str> = runner
            .get_migrations()
            .iter()
            .map(|m| m.name())
            .filter(|name| !applied.contains(&name.to_string()))
            .collect();
        if !pending.is_empty() && !fresh && path != ":memory:" {
            conn.pragma_update(None, "wal_checkpoint", "TRUNCATE")?;
            std::fs::copy(path, format!("{path}.pre-migration.bak"))?;
        }
        runner
            .run(conn)
            .map_err(|e| Error::Migration(format!("{}: {e}", pending.join(", "))))?;
        Ok(())
    }

    /// Соединение переходит потоку движка: он обёрнет его в `Rc` для провайдера
    /// MLS — так одна транзакция покрывает и состояние MLS, и строки приложения
    /// (ADR-011). Само соединение по-прежнему живёт в одном потоке.
    pub(crate) fn into_parts(self) -> (Connection, Option<[u8; 32]>) {
        (self.conn, self.db_key)
    }

    #[cfg(test)]
    pub(crate) fn into_conn(self) -> Connection {
        self.conn
    }
}

// --- чтение ---------------------------------------------------------

pub fn conversation(conn: &Connection, id: i64) -> Result<Option<Conversation>, Error> {
    conn.query_row(
        &format!("{CONVERSATION_COLUMNS} WHERE c.id = ?1"),
        [id],
        row_conversation,
    )
    .optional()
    .map_err(Error::from)
}

/// Последние `limit` сообщений, идущие не позже `before` (для подгрузки старых).
pub fn messages(
    conn: &Connection,
    conversation_id: i64,
    before: Option<i64>,
    limit: usize,
) -> Result<Vec<Message>, Error> {
    let mut stmt = conn.prepare_cached(&format!(
        "{} WHERE m.conversation_id = ?1 AND (?2 IS NULL OR m.id < ?2)
         ORDER BY m.id DESC LIMIT ?3",
        msg_columns!()
    ))?;
    let rows = stmt.query_map(params![conversation_id, before, limit as i64], row_message)?;
    let mut list: Vec<Message> = rows
        .map(|r| r.map_err(Error::from))
        .collect::<Result<_, _>>()?;
    list.reverse();
    Ok(list)
}

/// Квитанция «прочитано»: наши сообщения чата до `up_to` (наша нумерация),
/// уже доставленные, получают состояние Read. Возвращает изменённые.
pub(crate) fn mark_read_by_peer(
    conn: &Connection,
    conversation_id: i64,
    up_to: i64,
) -> Result<Vec<Message>, Error> {
    conn.execute(
        "UPDATE outbox SET state = ?3 WHERE state = ?4 AND message_id IN (
             SELECT m.id FROM messages m
             WHERE m.conversation_id = ?1 AND m.id <= ?2 AND m.sender = '')",
        params![
            conversation_id,
            up_to,
            OutboxState::Read as i64,
            OutboxState::AckedByRecipient as i64
        ],
    )?;
    let mut stmt = conn.prepare_cached(&format!(
        "{} WHERE m.conversation_id = ?1 AND m.id <= ?2 AND o.state = ?3 ORDER BY m.id",
        msg_columns!()
    ))?;
    let rows = stmt.query_map(
        params![conversation_id, up_to, OutboxState::Read as i64],
        row_message,
    )?;
    rows.map(|r| r.map_err(Error::from)).collect()
}

pub fn message(conn: &Connection, id: i64) -> Result<Option<Message>, Error> {
    conn.query_row(
        &format!("{} WHERE m.id = ?1", msg_columns!()),
        [id],
        row_message,
    )
    .optional()
    .map_err(Error::from)
}

/// `conversation_id` — искать в одном чате, `None` — по всем.
pub fn search(
    conn: &Connection,
    query: &str,
    conversation_id: Option<i64>,
    limit: usize,
) -> Result<Vec<SearchHit>, Error> {
    let Some(match_expr) = fts_query(query) else {
        return Ok(Vec::new());
    };
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT c.title, {} FROM messages_fts fts JOIN messages m ON m.id = fts.rowid
         JOIN conversations c ON c.id = m.conversation_id
         LEFT JOIN outbox o ON o.message_id = m.id
         LEFT JOIN files f ON f.message_id = m.id
         WHERE messages_fts MATCH ?1 AND (?3 IS NULL OR m.conversation_id = ?3)
         ORDER BY m.id DESC LIMIT ?2",
        concat!(msg_head!(), msg_reactions!())
    ))?;
    let rows = stmt.query_map(params![match_expr, limit as i64, conversation_id], |r| {
        Ok(SearchHit {
            conversation_title: r.get(0)?,
            message: message_at(r, 1)?,
        })
    })?;
    rows.map(|r| r.map_err(Error::from)).collect()
}

// --- запись ---------------------------------------------------------

/// Своё сообщение и, для чатов с сетью, строка outbox (baseline §9).
#[allow(clippy::too_many_arguments)]
pub(crate) fn insert_outgoing(
    conn: &Connection,
    conversation_id: i64,
    text: &str,
    reply_to: Option<i64>,
    forwarded_from: Option<&str>,
    at: i64,
    attachment: Option<&Attachment>,
) -> Result<Message, Error> {
    let text = clean_text(text, attachment.is_none())?;
    let kind: Option<i64> = conn
        .query_row(
            "SELECT kind FROM conversations WHERE id = ?1",
            [conversation_id],
            |r| r.get(0),
        )
        .optional()?;
    let kind = kind.ok_or_else(|| Error::NotFound(format!("чат {conversation_id}")))?;
    let attachment = attachment
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| Error::Invalid(format!("вложение: {e}")))?;
    conn.execute(
    "INSERT INTO messages (conversation_id, sender, at, text, reply_to, forwarded_from, attachment) VALUES (?1, '', ?2, ?3, ?4, ?5, ?6)",
    params![conversation_id, at, text, reply_to, forwarded_from, attachment],
)?;
    let id = conn.last_insert_rowid();
    if kind != ConversationKind::Saved as i64 {
        conn.execute(
            "INSERT INTO outbox (message_id, conversation_id, state) VALUES (?1, ?2, ?3)",
            params![id, conversation_id, OutboxState::QueuedLocal as i64],
        )?;
    }
    load_message(conn, id)?.ok_or_else(|| Error::NotFound(format!("сообщение {id}")))
}

// --- личные чаты: собеседник, группа MLS, входящие и повторы ------------------

pub(crate) fn read_settings(
    conn: &Connection,
) -> Result<std::collections::BTreeMap<String, String>, Error> {
    let mut stmt = conn.prepare_cached("SELECT key, value FROM settings")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    rows.map(|r| r.map_err(Error::from)).collect()
}

pub(crate) fn set_setting(conn: &Connection, key: &str, value: &str) -> Result<(), Error> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
     ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

/// Личный чат с `peer_aid` — создаётся или обновляется (новая группа, имя,
/// адрес). Ключи собеседника запоминаются при первом знакомстве.
#[allow(clippy::too_many_arguments)]
pub(crate) fn upsert_conversation(
    conn: &Connection,
    title: &str,
    peer_aid: &[u8],
    peer_root: &[u8],
    peer_device: &[u8],
    group_id: &[u8],
    address: Option<&str>,
    // Мы сами позвонили — сразу принят; нас позвонили — ждёт в «Запросах».
    accepted: bool,
) -> Result<Conversation, Error> {
    conn.execute(
        "INSERT INTO conversations (kind, title, peer_aid, peer_root, peer_device, group_id, address, accepted, created_at)
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
     ON CONFLICT (peer_aid) DO UPDATE SET
         title = excluded.title,
         group_id = excluded.group_id,
         address = COALESCE(excluded.address, conversations.address),
         peer_root = COALESCE(conversations.peer_root, excluded.peer_root),
         peer_device = COALESCE(conversations.peer_device, excluded.peer_device),
         accepted = MAX(conversations.accepted, excluded.accepted)",
        params![
            ConversationKind::Dm as i64,
            title,
            peer_aid,
            peer_root,
            peer_device,
            group_id,
            address,
            accepted,
            crate::now_ms()
        ],
    )?;
    conversation_where(conn, "c.peer_aid = ?1", peer_aid)?
        .ok_or_else(|| Error::NotFound("личный чат".into()))
}

/// Контакт из приглашения — ещё до знакомства; доверие «по приглашению».
pub(crate) fn add_contact(
    conn: &Connection,
    title: &str,
    aid: &[u8],
    root: &[u8],
    device: &[u8],
    address: Option<&str>,
) -> Result<Conversation, Error> {
    conn.execute(
        "INSERT INTO conversations (kind, title, peer_aid, peer_root, peer_device, address, trust, created_at)
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7)
     ON CONFLICT (peer_aid) DO UPDATE SET
         title = excluded.title,
         address = COALESCE(excluded.address, conversations.address),
         peer_root = excluded.peer_root,
         peer_device = COALESCE(conversations.peer_device, excluded.peer_device),
         trust = MAX(conversations.trust, 1)",
        params![
            ConversationKind::Dm as i64,
            title,
            aid,
            root,
            device,
            address,
            crate::now_ms()
        ],
    )?;
    conversation_where(conn, "c.peer_aid = ?1", aid)?
        .ok_or_else(|| Error::NotFound("контакт".into()))
}

/// Принять запрос: чат переходит из «Запросов» в общий список.
pub(crate) fn accept_request(
    conn: &Connection,
    conversation_id: i64,
) -> Result<Conversation, Error> {
    conn.execute(
        "UPDATE conversations SET accepted = 1 WHERE id = ?1",
        [conversation_id],
    )?;
    conversation(conn, conversation_id)?
        .ok_or_else(|| Error::NotFound(format!("чат {conversation_id}")))
}

pub(crate) fn set_trust(
    conn: &Connection,
    conversation_id: i64,
    trust: Trust,
) -> Result<(), Error> {
    conn.execute(
        "UPDATE conversations SET trust = ?2 WHERE id = ?1",
        params![conversation_id, trust as i64],
    )?;
    Ok(())
}

pub(crate) fn conversation_by_aid(
    conn: &Connection,
    aid: &[u8],
) -> Result<Option<Conversation>, Error> {
    conversation_where(conn, "c.peer_aid = ?1", aid)
}

/// Адрес собеседника изменился (другой порт, другая сеть).
pub(crate) fn set_conversation_address(
    conn: &Connection,
    conversation_id: i64,
    address: &str,
) -> Result<(), Error> {
    conn.execute(
        "UPDATE conversations SET address = ?2 WHERE id = ?1",
        params![conversation_id, address],
    )?;
    Ok(())
}

pub(crate) fn conversation_by_group(
    conn: &Connection,
    group_id: &[u8],
) -> Result<Option<Conversation>, Error> {
    conversation_where(conn, "c.group_id = ?1", group_id)
}

/// Прочитано всё, что пришло на момент вызова.
pub(crate) fn mark_read(conn: &Connection, conversation_id: i64) -> Result<Conversation, Error> {
    conn.execute(
        "UPDATE conversations SET read_up_to = MAX(read_up_to, COALESCE(
            (SELECT MAX(id) FROM messages WHERE conversation_id = ?1 AND sender <> ''), 0))
         WHERE id = ?1",
        [conversation_id],
    )?;
    conversation_where(conn, "c.id = ?1", conversation_id)?
        .ok_or_else(|| Error::NotFound(format!("чат {conversation_id}")))
}

/// Входящее сообщение: новое, правка повтором или повтор доставки.
pub(crate) enum Received {
    Added(Message),
    /// Отправитель заменил текст до того, как мы подтвердили получение.
    Edited(Message),
    Duplicate,
}

/// Входящее сообщение по номеру отправителя. Одна транзакция: сообщения без
/// повтора — после сбоя на любом шаге отправитель пришлёт ещё раз.
// Отправитель и «переслано от» — две подписи баббла, обе нужны.
#[allow(clippy::too_many_arguments)]
pub(crate) fn insert_incoming(
    conn: &Connection,
    conversation_id: i64,
    sender: &str,
    at: i64,
    text: &str,
    remote_id: i64,
    edited: bool,
    forwarded_from: Option<&str>,
    attachment: Option<&Attachment>,
    from: Option<&[u8]>,
    device: Option<&[u8]>,
) -> Result<Received, Error> {
    let tx = conn.unchecked_transaction()?;
    let known: Option<(i64, String)> = tx
        .query_row(
            "SELECT id, text FROM messages
             WHERE conversation_id = ?1 AND remote_id = ?2 AND sender_aid IS ?3 AND sender_device IS ?4",
            params![conversation_id, remote_id, from, device],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let result = match known {
        None => {
            let attachment = attachment
                .map(serde_json::to_string)
                .transpose()
                .map_err(|e| Error::Invalid(format!("вложение: {e}")))?;
            tx.execute(
                "INSERT INTO messages (conversation_id, sender, at, text, remote_id, edited, forwarded_from, attachment, sender_aid, sender_device)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![conversation_id, sender, at, text, remote_id, edited as i64, forwarded_from, attachment, from, device],
            )?;
            let id = tx.last_insert_rowid();
            Received::Added(
                load_message(&tx, id)?.ok_or_else(|| Error::NotFound(format!("сообщение {id}")))?,
            )
        }
        Some((id, old)) if old != text => {
            tx.execute(
                "UPDATE messages SET text = ?2, edited = 1 WHERE id = ?1",
                params![id, text],
            )?;
            Received::Edited(
                load_message(&tx, id)?.ok_or_else(|| Error::NotFound(format!("сообщение {id}")))?,
            )
        }
        Some(_) => Received::Duplicate,
    };
    tx.commit()?;
    Ok(result)
}

/// Записано в сокет: попытка + 1, повтор в `пауза × 2^попытки`. `false` —
/// уже подтверждено или удалено.
pub(crate) fn mark_sent(
    conn: &Connection,
    message_id: i64,
    now: i64,
    timeout_ms: i64,
) -> Result<bool, Error> {
    Ok(conn.execute(
        "UPDATE outbox
         SET state = ?4, attempts = attempts + 1, next_attempt_at = ?2 + (?3 << MIN(attempts, 6)),
             error = NULL
         WHERE message_id = ?1 AND state IN (?5, ?6, ?4, ?7)",
        params![
            message_id,
            now,
            timeout_ms,
            OutboxState::SentToPeer as i64,
            OutboxState::QueuedLocal as i64,
            OutboxState::Encrypted as i64,
            OutboxState::StoredAtRelay as i64
        ],
    )? > 0)
}

/// Чей срок повтора наступил: сообщение, чат, попытки.
pub(crate) fn due_outbox(conn: &Connection, now: i64) -> Result<Vec<(i64, i64, i64)>, Error> {
    let mut stmt = conn.prepare_cached(
        "SELECT message_id, conversation_id, attempts FROM outbox
         WHERE state = ?2 AND next_attempt_at <= ?1 ORDER BY next_attempt_at",
    )?;
    let rows = stmt.query_map(params![now, OutboxState::SentToPeer as i64], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
    })?;
    rows.map(|r| r.map_err(Error::from)).collect()
}

/// Соединение оборвалось: «отправлено» по нему больше не значит ничего.
pub(crate) fn unsend_outbox(
    conn: &Connection,
    conversation_id: i64,
) -> Result<Vec<Message>, Error> {
    let mut stmt = conn.prepare_cached(
        "UPDATE outbox SET state = ?2 WHERE conversation_id = ?1 AND state = ?3 RETURNING message_id",
    )?;
    let ids: Vec<i64> = stmt
        .query_map(
            params![
                conversation_id,
                OutboxState::Encrypted as i64,
                OutboxState::SentToPeer as i64
            ],
            |r| r.get(0),
        )?
        .map(|r| r.map_err(Error::from))
        .collect::<std::result::Result<_, _>>()?;
    let mut out = Vec::new();
    for id in ids {
        if let Some(m) = message(conn, id)? {
            out.push(m);
        }
    }
    Ok(out)
}

/// Сдались: попытки исчерпаны, а собеседник молчит.
pub(crate) fn expire_outbox(conn: &Connection, message_id: i64) -> Result<(), Error> {
    conn.execute(
        "UPDATE outbox SET state = ?2, error = ?3, next_attempt_at = NULL
         WHERE message_id = ?1 AND state IN (?4, ?5)",
        params![
            message_id,
            OutboxState::Expired as i64,
            "собеседник не подтвердил получение",
            OutboxState::SentToPeer as i64,
            OutboxState::Encrypted as i64
        ],
    )?;
    Ok(())
}

/// Снова в очередь: счётчик попыток с нуля; `false` — состояние не подходило.
pub(crate) fn requeue_outbox(conn: &Connection, message_id: i64) -> Result<bool, Error> {
    Ok(conn.execute(
        "UPDATE outbox
         SET state = ?2, attempts = 0, next_attempt_at = NULL, error = NULL
         WHERE message_id = ?1 AND state IN (?2, ?3, ?4)",
        params![
            message_id,
            OutboxState::Encrypted as i64,
            OutboxState::Expired as i64,
            OutboxState::StoredAtRelay as i64
        ],
    )? > 0)
}

/// Сдано в спул релея (из очереди, отправленного или ждущего повтора); `false` —
/// уже подтверждено или строки нет.
pub(crate) fn spool_outbox(conn: &Connection, message_id: i64) -> Result<bool, Error> {
    Ok(conn.execute(
        "UPDATE outbox SET state = ?2 WHERE message_id = ?1 AND state IN (?3, ?4, ?5, ?6)",
        params![
            message_id,
            OutboxState::StoredAtRelay as i64,
            OutboxState::QueuedLocal as i64,
            OutboxState::Encrypted as i64,
            OutboxState::SentToPeer as i64,
            OutboxState::RetryWait as i64,
        ],
    )? > 0)
}

/// Что лежит в спуле релея и ещё не подтверждено — по номерам сообщений.
pub(crate) fn stored_outbox(conn: &Connection, conversation_id: i64) -> Result<Vec<i64>, Error> {
    let mut stmt = conn.prepare_cached(
        "SELECT message_id FROM outbox WHERE conversation_id = ?1 AND state = ?2 ORDER BY message_id",
    )?;
    let rows = stmt.query_map(
        params![conversation_id, OutboxState::StoredAtRelay as i64],
        |r| r.get(0),
    )?;
    rows.map(|r| r.map_err(Error::from)).collect()
}

/// Квитанция получателя: «доставлено», если только что не было прочитано или
/// не провалено; `false` — состояние уже выше или строки нет.
pub(crate) fn ack_outbox(conn: &Connection, message_id: i64) -> Result<bool, Error> {
    Ok(conn.execute(
        "UPDATE outbox SET state = ?2 WHERE message_id = ?1 AND state IN (?3, ?4, ?5, ?6, ?7)",
        params![
            message_id,
            OutboxState::AckedByRecipient as i64,
            OutboxState::QueuedLocal as i64,
            OutboxState::Encrypted as i64,
            OutboxState::Ready as i64,
            OutboxState::SentToPeer as i64,
            OutboxState::StoredAtRelay as i64,
        ],
    )? > 0)
}

/// Возвращает `false`, если строки outbox уже нет (сообщение удалено).
pub(crate) fn set_outbox_state(
    conn: &Connection,
    message_id: i64,
    state: OutboxState,
) -> Result<bool, Error> {
    Ok(conn.execute(
        "UPDATE outbox SET state = ?2 WHERE message_id = ?1",
        params![message_id, state as i64],
    )? > 0)
}

/// Что ещё не подтверждено собеседником — по номерам сообщений.
pub(crate) fn pending_outbox(conn: &Connection, conversation_id: i64) -> Result<Vec<i64>, Error> {
    let mut stmt = conn.prepare_cached(
        "SELECT message_id FROM outbox
         WHERE conversation_id = ?1 AND state <= ?2 ORDER BY message_id",
    )?;
    let rows = stmt.query_map(
        params![conversation_id, OutboxState::SentToPeer as i64],
        |r| r.get(0),
    )?;
    rows.map(|r| r.map_err(Error::from)).collect()
}

// --- Группы (ADR‑027) --------------------------------------------------------

/// Новый групповой чат: строка разговора и состав (`AID`, имя) — включая нас.
pub(crate) fn create_group(
    conn: &Connection,
    title: &str,
    group_id: &[u8],
    members: &[(Vec<u8>, String)],
    now: i64,
) -> Result<Conversation, Error> {
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "INSERT INTO conversations (kind, title, group_id, accepted, created_at)
         VALUES (?1, ?2, ?3, 1, ?4)",
        params![ConversationKind::Group as i64, title, group_id, now],
    )?;
    let id = tx.last_insert_rowid();
    set_members(&tx, id, members)?;
    let conv = conversation_where(&tx, "c.id = ?1", id)?
        .ok_or_else(|| Error::NotFound(format!("чат {id}")))?;
    tx.commit()?;
    Ok(conv)
}

/// Состав группы целиком: прежний заменяется, флаги администраторов остаются.
pub(crate) fn set_members(
    conn: &Connection,
    conversation_id: i64,
    members: &[(Vec<u8>, String)],
) -> Result<(), Error> {
    let admins = admins(conn, conversation_id)?;
    conn.execute(
        "DELETE FROM members WHERE conversation_id = ?1",
        [conversation_id],
    )?;
    let mut stmt = conn.prepare_cached(
        "INSERT INTO members (conversation_id, aid, name, admin) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (conversation_id, aid) DO UPDATE SET name = excluded.name",
    )?;
    for (aid, name) in members {
        stmt.execute(params![conversation_id, aid, name, admins.contains(aid)])?;
    }
    Ok(())
}

/// Администраторы группы по порядку добавления.
pub(crate) fn admins(conn: &Connection, conversation_id: i64) -> Result<Vec<Vec<u8>>, Error> {
    let mut stmt = conn.prepare_cached(
        "SELECT aid FROM members WHERE conversation_id = ?1 AND admin = 1 ORDER BY rowid",
    )?;
    let rows = stmt.query_map([conversation_id], |r| r.get(0))?;
    rows.map(|r| r.map_err(Error::from)).collect()
}

/// Администраторы — ровно `list` (из тех, кто в составе).
pub(crate) fn set_admins(
    conn: &Connection,
    conversation_id: i64,
    list: &[Vec<u8>],
) -> Result<(), Error> {
    conn.execute(
        "UPDATE members SET admin = 0 WHERE conversation_id = ?1",
        [conversation_id],
    )?;
    let mut stmt = conn
        .prepare_cached("UPDATE members SET admin = 1 WHERE conversation_id = ?1 AND aid = ?2")?;
    for aid in list {
        stmt.execute(params![conversation_id, aid])?;
    }
    Ok(())
}

/// Администраторов не осталось (ушёл или исключён) — первый по добавлению
/// становится им; правило одинаковое у всех, поэтому без рассылки.
pub(crate) fn ensure_admin(conn: &Connection, conversation_id: i64) -> Result<(), Error> {
    conn.execute(
        "UPDATE members SET admin = 1 WHERE rowid = (
             SELECT rowid FROM members WHERE conversation_id = ?1 ORDER BY rowid LIMIT 1)
         AND conversation_id = ?1
         AND NOT EXISTS (SELECT 1 FROM members WHERE conversation_id = ?1 AND admin = 1)",
        [conversation_id],
    )?;
    Ok(())
}

pub(crate) fn members(
    conn: &Connection,
    conversation_id: i64,
) -> Result<Vec<(Vec<u8>, String)>, Error> {
    let mut stmt = conn.prepare_cached(
        "SELECT aid, name FROM members WHERE conversation_id = ?1 ORDER BY rowid",
    )?;
    let rows = stmt.query_map([conversation_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    rows.map(|r| r.map_err(Error::from)).collect()
}

/// Имя участника, как его знаем мы; неизвестному — «Участник».
pub(crate) fn member_name(
    conn: &Connection,
    conversation_id: i64,
    aid: &[u8],
) -> Result<String, Error> {
    Ok(conn
        .query_row(
            "SELECT name FROM members WHERE conversation_id = ?1 AND aid = ?2",
            params![conversation_id, aid],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "Участник".to_owned()))
}

/// Квитанция участника на наше сообщение: `(доставили, прочитали, участников)` — без нас.
pub(crate) fn add_receipt(
    conn: &Connection,
    message_id: i64,
    aid: &[u8],
    read: bool,
) -> Result<(usize, usize, usize), Error> {
    conn.execute(
        "INSERT INTO receipts (message_id, aid, read) VALUES (?1, ?2, ?3)
         ON CONFLICT (message_id, aid) DO UPDATE SET read = excluded.read",
        params![message_id, aid, read as i64],
    )?;
    let (delivered, read): (usize, usize) = conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(read), 0) FROM receipts WHERE message_id = ?1",
        [message_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let total: usize = conn.query_row(
        "SELECT COUNT(*) - 1 FROM members
         WHERE conversation_id = (SELECT conversation_id FROM messages WHERE id = ?1)",
        [message_id],
        |r| r.get(0),
    )?;
    Ok((delivered, read, total))
}

/// Кому из участников ещё не доставлено.
pub(crate) fn lacking_receipts(
    conn: &Connection,
    conversation_id: i64,
    message_id: i64,
    me: &[u8],
) -> Result<Vec<Vec<u8>>, Error> {
    let mut stmt = conn.prepare_cached(
        "SELECT aid FROM members
         WHERE conversation_id = ?1 AND aid <> ?2
           AND aid NOT IN (SELECT aid FROM receipts WHERE message_id = ?3)",
    )?;
    let rows = stmt.query_map(params![conversation_id, me, message_id], |r| r.get(0))?;
    rows.map(|r| r.map_err(Error::from)).collect()
}

/// Что в группе ещё не всеми получено: `(сообщение, кому)` — только с непустым «кому».
#[allow(clippy::type_complexity)]
pub(crate) fn pending_group(
    conn: &Connection,
    conversation_id: i64,
    me: &[u8],
) -> Result<Vec<(i64, Vec<Vec<u8>>)>, Error> {
    let mut out = Vec::new();
    for id in pending_outbox(conn, conversation_id)? {
        let lacking = lacking_receipts(conn, conversation_id, id, me)?;
        if !lacking.is_empty() {
            out.push((id, lacking));
        }
    }
    Ok(out)
}

/// Коммит группы (состав, ключи): хранится, чтобы донести опоздавшим.
pub(crate) fn add_commit(
    conn: &Connection,
    conversation_id: i64,
    wire: &[u8],
) -> Result<(), Error> {
    conn.execute(
        "INSERT INTO group_commits (conversation_id, wire) VALUES (?1, ?2)",
        params![conversation_id, wire],
    )?;
    Ok(())
}

pub(crate) fn commits(conn: &Connection, conversation_id: i64) -> Result<Vec<Vec<u8>>, Error> {
    let mut stmt = conn
        .prepare_cached("SELECT wire FROM group_commits WHERE conversation_id = ?1 ORDER BY id")?;
    let rows = stmt.query_map([conversation_id], |r| r.get(0))?;
    rows.map(|r| r.map_err(Error::from)).collect()
}

/// Входящие, прочитанные с прошлого рапорта: `(от кого, его номер)` — для
/// «прочитано» в группе. Рапорт по ним считается отправленным.
pub(crate) fn read_receipts_due(
    conn: &Connection,
    conversation_id: i64,
    read_up_to: i64,
) -> Result<Vec<ReadDue>, Error> {
    let mut stmt = conn.prepare_cached(
        "UPDATE messages SET read_ack = 1
         WHERE conversation_id = ?1 AND id <= ?2 AND sender <> '' AND read_ack = 0 AND sender_aid IS NOT NULL
         RETURNING sender_aid, remote_id, sender_device",
    )?;
    let rows = stmt.query_map(params![conversation_id, read_up_to], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
    })?;
    rows.map(|r| r.map_err(Error::from)).collect()
}

fn conversation_where(
    conn: &Connection,
    condition: &str,
    arg: impl rusqlite::ToSql,
) -> Result<Option<Conversation>, Error> {
    conn.query_row(
        &format!("{CONVERSATION_COLUMNS} WHERE {condition}"),
        params![arg],
        row_conversation,
    )
    .optional()
    .map_err(Error::from)
}

/// Убирает непечатное и ограничивает имя: оно ездит по проводу и в списке чатов.
pub(crate) fn clean_name(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
    let name = name.trim();
    if name.is_empty() {
        "Без имени".to_owned()
    } else {
        name.to_owned()
    }
}

/// Меняет текст только своего сообщения; «изменено» ставится всегда.
pub fn edit(conn: &Connection, id: i64, text: &str) -> Result<Message, Error> {
    let text = clean_text(text, true)?;
    let changed = conn.execute(
        "UPDATE messages SET text = ?2, edited = 1 WHERE id = ?1 AND sender = '' AND service = 0",
        params![id, text],
    )?;
    if changed == 0 {
        return Err(Error::NotFound(format!("своё сообщение {id}")));
    }
    message(conn, id)?.ok_or_else(|| Error::NotFound(format!("сообщение {id}")))
}

/// Удаляет сообщение (вместе с outbox и записью поиска); ответ на него теряет
/// цитату. Возвращает id чата. Закреплённое — открепляется.
pub fn delete(conn: &Connection, id: i64) -> Result<i64, Error> {
    let tx = conn.unchecked_transaction()?;
    let conversation_id: Option<i64> = tx
        .query_row(
            "DELETE FROM messages WHERE id = ?1 RETURNING conversation_id",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    let conversation_id =
        conversation_id.ok_or_else(|| Error::NotFound(format!("сообщение {id}")))?;
    tx.execute(
        "UPDATE conversations SET pinned_message_id = NULL WHERE pinned_message_id = ?1",
        [id],
    )?;
    tx.commit()?;
    Ok(conversation_id)
}

/// Правка собеседником его же сообщения: ищется по его номеру (`remote_id`);
/// в группе — ещё и по отправителю (`from`).
pub(crate) fn edit_remote(
    conn: &Connection,
    conversation_id: i64,
    remote_id: i64,
    text: &str,
    from: Option<&[u8]>,
    device: Option<&[u8]>,
) -> Result<Option<Message>, Error> {
    let text = clean_text(text, true)?;
    let id: Option<i64> = conn
        .query_row(
            "UPDATE messages SET text = ?3, edited = 1
             WHERE conversation_id = ?1 AND remote_id = ?2 AND sender_aid IS ?4 AND sender_device IS ?5
             RETURNING id",
            params![conversation_id, remote_id, text, from, device],
            |r| r.get(0),
        )
        .optional()?;
    id.map(|id| message(conn, id))
        .transpose()
        .map(Option::flatten)
}

/// Удаление собеседником его сообщения; ответ — наш id удалённого.
pub(crate) fn delete_remote(
    conn: &Connection,
    conversation_id: i64,
    remote_id: i64,
    from: Option<&[u8]>,
    device: Option<&[u8]>,
) -> Result<Option<i64>, Error> {
    let id: Option<i64> = conn
        .query_row(
            "SELECT id FROM messages
             WHERE conversation_id = ?1 AND remote_id = ?2 AND sender_aid IS ?3 AND sender_device IS ?4
             LIMIT 1",
            params![conversation_id, remote_id, from, device],
            |r| r.get(0),
        )
        .optional()?;
    match id {
        Some(id) => {
            delete(conn, id)?;
            Ok(Some(id))
        }
        None => Ok(None),
    }
}

/// Реакции из `MSG_COLUMNS`: «эмодзи ␟ 0|1 ␟ имя ␞ …» → по эмодзи, по убыванию.
fn parse_reactions(raw: Option<String>) -> rusqlite::Result<Vec<Reaction>> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let mut out: Vec<Reaction> = Vec::new();
    for one in raw.split('\u{1e}') {
        let (emoji, rest) = one.split_once('\u{1f}').ok_or_else(|| {
            rusqlite::Error::FromSqlConversionFailure(
                15,
                rusqlite::types::Type::Text,
                "реакции".into(),
            )
        })?;
        let (mine, name) = rest.split_once('\u{1f}').unwrap_or((rest, ""));
        let name = name.trim();
        match out.iter_mut().find(|r| r.emoji == emoji) {
            Some(r) => {
                r.count += 1;
                r.mine |= mine == "1";
                if !name.is_empty() && !r.names.iter().any(|n| n == name) {
                    r.names.push(name.to_owned());
                }
            }
            None => out.push(Reaction {
                emoji: emoji.to_owned(),
                count: 1,
                mine: mine == "1",
                names: if name.is_empty() {
                    Vec::new()
                } else {
                    vec![name.to_owned()]
                },
            }),
        }
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.count));
    Ok(out)
}

/// Сообщение для реакции: оно наше, AID автора (`None` — в личном чате, там
/// автор один) и его номер у автора.
type ReactionTarget = (bool, Option<Vec<u8>>, i64, Option<Vec<u8>>);

pub(crate) fn reaction_target(
    conn: &Connection,
    message_id: i64,
) -> Result<Option<ReactionTarget>, Error> {
    Ok(conn
        .query_row(
            "SELECT sender = '', sender_aid, COALESCE(remote_id, id), sender_device
             FROM messages WHERE id = ?1",
            [message_id],
            |r| Ok((r.get::<_, i64>(0)? != 0, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?)
}

/// Наша строка сообщения автора `author` (`id` — его номер у автора): для
/// реакции, закрепа и прочего, что адресует сообщение как «`(автор, номер)`».
pub(crate) fn message_id_of(
    conn: &Connection,
    conversation_id: i64,
    author: &[u8],
    device: Option<&[u8]>,
    id: i64,
) -> Result<Option<i64>, Error> {
    // Сообщение своего устройства — по своему номеру; чужое или копия с
    // другого своего — по `(AID, устройство, номер)`; в личном чате `sender_aid`
    // пуст. У старых строк устройства нет — совпадает любой (тогда оно одно).
    Ok(conn
        .query_row(
            "SELECT id FROM messages WHERE conversation_id = ?1 AND
               ((sender = '' AND sender_device IS NULL AND id = ?2) OR
                (remote_id = ?2 AND (sender_aid IS ?3 OR sender_aid IS NULL)
                 AND (sender_device IS ?4 OR sender_device IS NULL) AND sender_device IS NOT NULL))
             LIMIT 1",
            params![conversation_id, id, author, device],
            |r| r.get(0),
        )
        .optional()?)
}

/// Устройство-отправитель сообщения (для квитанций «прочитано» — нумерация у
/// каждого устройства своя).
pub(crate) fn remote_device(conn: &Connection, message_id: i64) -> Result<Option<Vec<u8>>, Error> {
    let device: Option<Vec<u8>> = conn
        .query_row(
            "SELECT sender_device FROM messages WHERE id = ?1",
            [message_id],
            |r| r.get::<_, Option<Vec<u8>>>(0),
        )
        .optional()?
        .flatten();
    Ok(device)
}

/// Кому слать «прочитано»: `(AID, номер у автора, устройство автора)`.
type ReadDue = (Vec<u8>, i64, Option<Vec<u8>>);

/// Удалить настройку.
pub(crate) fn delete_setting(conn: &Connection, key: &str) -> Result<(), Error> {
    conn.execute("DELETE FROM settings WHERE key = ?1", [key])?;
    Ok(())
}

/// «Прочитано до» с другого своего устройства — только отметка, без квитанций.
pub(crate) fn mark_read_up_to(
    conn: &Connection,
    conversation_id: i64,
    up_to: i64,
) -> Result<Conversation, Error> {
    conn.execute(
        "UPDATE conversations SET read_up_to = MAX(read_up_to, ?2) WHERE id = ?1",
        params![conversation_id, up_to],
    )?;
    conversation(conn, conversation_id)?
        .ok_or_else(|| Error::NotFound(format!("чат {conversation_id}")))
}

/// Копия сообщения своего другого устройства получила квитанцию: зеркалим
/// состояние отправителя строкой очереди с конечным состоянием (повторять её
/// нечего — шлёт устройство-отправитель).
pub(crate) fn mirror_state(
    conn: &Connection,
    conversation_id: i64,
    device: &[u8],
    up_to: i64,
    state: OutboxState,
) -> Result<Vec<Message>, Error> {
    conn.execute(
        "INSERT OR IGNORE INTO outbox (message_id, conversation_id, state)
         SELECT id, conversation_id, ?4 FROM messages
          WHERE conversation_id = ?1 AND sender = '' AND sender_device IS ?2 AND remote_id <= ?3
            AND remote_id IS NOT NULL",
        params![conversation_id, device, up_to, state as i64],
    )?;
    let mut stmt = conn.prepare_cached(&format!(
        "{} WHERE m.conversation_id = ?1 AND m.sender = '' AND m.sender_device IS ?2 AND m.remote_id <= ?3 AND o.state = ?4",
        msg_columns!()
    ))?;
    let rows = stmt.query_map(params![conversation_id, device, up_to, state as i64], |r| {
        row_message(r)
    })?;
    rows.map(|r| r.map_err(Error::from)).collect()
}

/// Моя реакция на сообщение (какой эмодзи), если есть.
pub(crate) fn my_reaction(conn: &Connection, message_id: i64) -> Result<Option<String>, Error> {
    Ok(conn
        .query_row(
            "SELECT emoji FROM reactions WHERE message_id = ?1 AND aid = (SELECT aid FROM identity WHERE id = 1)",
            [message_id],
            |r| r.get(0),
        )
        .optional()?)
}

/// Кто сколько занимает: сообщения и вложения по чатам, по убыванию веса.
pub fn usage(conn: &Connection) -> Result<Vec<ChatUsage>, Error> {
    let mut stmt = conn.prepare_cached(
        "SELECT c.id, c.title, COUNT(DISTINCT m.id), COALESCE(SUM(f.len), 0)
         FROM conversations c
         LEFT JOIN messages m ON m.conversation_id = c.id
         LEFT JOIN files f ON f.message_id = m.id AND f.got >= 0
         GROUP BY c.id ORDER BY 4 DESC, 3 DESC LIMIT 12",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(ChatUsage {
            id: r.get(0)?,
            title: r.get(1)?,
            messages: r.get(2)?,
            bytes: r.get(3)?,
        })
    })?;
    rows.map(|r| r.map_err(Error::from)).collect()
}

/// Вложения очищены с диска: скачанное — снова «не скачано» (перекачает по просьбе).
pub fn reset_files(conn: &Connection) -> Result<usize, Error> {
    Ok(conn.execute("UPDATE files SET got = 0 WHERE got > 0", [])?)
}

/// Поставить/заменить (`Some`) или снять (`None`) реакцию `aid`; ответ — сообщение.
pub(crate) fn set_reaction(
    conn: &Connection,
    message_id: i64,
    aid: &[u8],
    emoji: Option<&str>,
) -> Result<Option<Message>, Error> {
    if let Some(emoji) = emoji.filter(|e| !e.is_empty() && e.chars().count() <= 8) {
        conn.execute(
            "INSERT INTO reactions (message_id, aid, emoji) VALUES (?1, ?2, ?3)
             ON CONFLICT (message_id, aid) DO UPDATE SET emoji = excluded.emoji",
            params![message_id, aid, emoji],
        )?;
    } else {
        conn.execute(
            "DELETE FROM reactions WHERE message_id = ?1 AND aid = ?2",
            params![message_id, aid],
        )?;
    }
    message(conn, message_id)
}

/// Закрепить чат в списке или убрать звук (`pinned`, `muted`).
pub(crate) fn set_chat_flag(
    conn: &Connection,
    column: &'static str,
    conversation_id: i64,
    on: bool,
) -> Result<(), Error> {
    let sql = format!("UPDATE conversations SET {column} = ?2 WHERE id = ?1");
    conn.execute(&sql, params![conversation_id, on])?;
    Ok(())
}

/// Удалить чат вместе с сообщениями и очередью (каскад по внешним ключам).
pub fn delete_conversation(conn: &Connection, conversation_id: i64) -> Result<(), Error> {
    conn.execute("DELETE FROM conversations WHERE id = ?1", [conversation_id])?;
    Ok(())
}

/// Одно закреплённое сообщение на чат (`None` — открепить).
pub fn set_pinned(
    conn: &Connection,
    conversation_id: i64,
    message_id: Option<i64>,
) -> Result<Conversation, Error> {
    conn.execute(
        "UPDATE conversations SET pinned_message_id = ?2 WHERE id = ?1",
        params![conversation_id, message_id],
    )?;
    conversation(conn, conversation_id)?
        .ok_or_else(|| Error::NotFound(format!("чат {conversation_id}")))
}

pub fn set_draft(
    conn: &Connection,
    conversation_id: i64,
    draft: Option<&str>,
) -> Result<(), Error> {
    let draft = draft.map(str::trim);
    conn.execute(
        "UPDATE conversations SET draft = NULLIF(?2, '') WHERE id = ?1",
        params![conversation_id, draft],
    )?;
    Ok(())
}

const CONVERSATION_COLUMNS: &str = "SELECT c.id, c.kind, c.title, c.muted, c.pinned, c.pinned_message_id, c.read_up_to, c.draft, c.created_at, c.peer_aid, c.group_id, c.address, c.peer_root, c.peer_device, c.trust, c.blocked, c.accepted
             FROM conversations c";

/// Список чатов — без «группы аккаунта».
pub fn conversations(conn: &Connection) -> Result<Vec<Conversation>, Error> {
    let mut stmt = conn.prepare_cached(&format!(
        "{CONVERSATION_COLUMNS}
         WHERE c.kind != ?1
         ORDER BY c.pinned DESC,
                  (SELECT MAX(id) FROM messages WHERE conversation_id = c.id) DESC,
                  c.id"
    ))?;
    let rows = stmt.query_map([ConversationKind::Account as i64], row_conversation)?;
    rows.map(|r| r.map_err(Error::from)).collect()
}

impl Storage {
    /// Перенести данные из базы другого устройства того же аккаунта.
    pub fn sync_from(&self, src: &Storage) -> Result<(), Error> {
        sync_conn(&self.conn, &src.conn)
    }
}

/// «Группа аккаунта» (единственная), если уже есть.
pub fn account_conversation(conn: &Connection) -> Result<Option<Conversation>, Error> {
    conversation_where(conn, "c.kind = ?1", ConversationKind::Account as i64)
}

/// Создать «группу аккаунта»: только мы; остальные устройства войдут позже.
pub fn create_account(
    conn: &Connection,
    title: &str,
    group_id: &[u8],
    me: (&[u8], &str),
) -> Result<Conversation, Error> {
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "INSERT INTO conversations (kind, title, group_id, accepted, created_at)
         VALUES (?1, ?2, ?3, 1, 0)",
        params![ConversationKind::Account as i64, title, group_id],
    )?;
    let id = tx.last_insert_rowid();
    set_members(&tx, id, &[(me.0.to_vec(), me.1.to_string())])?;
    let conv = conversation_where(&tx, "c.id = ?1", id)?
        .ok_or_else(|| Error::NotFound(format!("чат {id}")))?;
    tx.commit()?;
    Ok(conv)
}

/// Перенести данные из базы другого устройства того же аккаунта (та же схема):
/// чаты, сообщения, реакции, квитанции, состав групп, настройки. Свои ключи,
/// устройства, MLS-состояние и очередь — не трогаем. Id чатов и сообщений
/// совпадают, поэтому ссылки внутри данных остаются верными.
pub fn sync_from(dst: &Connection, src: &Storage) -> Result<(), Error> {
    sync_conn(dst, &src.conn)
}

fn sync_conn(dst: &Connection, src: &Connection) -> Result<(), Error> {
    // Наша строка чата (создана по Welcome) с той же группой уступает перенесённой —
    // у той id, на которые ссылаются сообщения.
    let groups: Vec<Vec<u8>> = {
        let mut st =
            src.prepare("SELECT group_id FROM conversations WHERE group_id IS NOT NULL")?;
        let rows = st.query_map([], |r| r.get::<_, Vec<u8>>(0))?;
        rows.collect::<Result<_, _>>()?
    };
    // Настройки этого устройства (приставка файлов, релей, порт, привязка) —
    // свои: снимок их не меняет.
    let mine: Vec<(String, String)> = {
        let mut st = dst.prepare_cached(
            "SELECT key, value FROM settings WHERE key LIKE 'relay.%' OR key LIKE 'pair.%'
               OR key IN ('files.prefix', 'net.port')",
        )?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<Result<_, _>>()?
    };
    let tx = dst.unchecked_transaction()?;
    for g in &groups {
        dst.execute("DELETE FROM conversations WHERE group_id = ?1", [g])?;
    }
    for t in [
        "conversations",
        "messages",
        "reactions",
        "receipts",
        "members",
        "files",
        "peer_devices",
        "settings",
    ] {
        let cols: Vec<String> = {
            let mut st = src.prepare(&format!("PRAGMA table_info({t})"))?;
            let rows = st.query_map([], |r| r.get::<_, String>(1))?;
            rows.collect::<Result<_, _>>()?
        };
        let names = cols
            .iter()
            .map(|c| format!("\"{c}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let marks = vec!["?"; cols.len()].join(", ");
        let mut select = src.prepare(&format!("SELECT {names} FROM {t}"))?;
        let n = select.column_count();
        let rows = select.query_map([], |r| {
            (0..n)
                .map(|i| r.get::<_, rusqlite::types::Value>(i))
                .collect::<Result<Vec<_>, _>>()
        })?;
        let count = dst.query_row(
            &format!("SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = '{t}'"),
            [],
            |r| r.get::<_, i64>(0),
        )?;
        if count == 0 {
            continue;
        }
        for row in rows {
            let row = row?;
            let params: Vec<&dyn rusqlite::ToSql> =
                row.iter().map(|v| v as &dyn rusqlite::ToSql).collect();
            dst.execute(
                &format!("INSERT OR REPLACE INTO {t} ({names}) VALUES ({marks})"),
                params.as_slice(),
            )?;
        }
    }
    for (k, v) in &mine {
        dst.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)",
            [k, v],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// Чат, где лежит копия сообщения своего устройства с этим номером (догон
/// вложений: соединение — со своим устройством, не с собеседником).
pub(crate) fn conversation_of_copy(
    conn: &Connection,
    remote_id: i64,
) -> Result<Option<i64>, Error> {
    Ok(conn
        .query_row(
            "SELECT conversation_id FROM messages WHERE remote_id = ?1 AND sender = '' AND sender_device IS NOT NULL LIMIT 1",
            [remote_id],
            |r| r.get(0),
        )
        .optional()?)
}

/// Сколько сообщений в чате.
pub(crate) fn count_messages(conn: &Connection, conversation_id: i64) -> Result<i64, Error> {
    Ok(conn.query_row(
        "SELECT count(*) FROM messages WHERE conversation_id = ?1",
        [conversation_id],
        |r| r.get(0),
    )?)
}

/// Время последнего сообщения чата (0 — пусто): метка «что было после».
pub(crate) fn last_message_at(conn: &Connection, conversation_id: i64) -> Result<i64, Error> {
    Ok(conn.query_row(
        "SELECT COALESCE(MAX(at), 0) FROM messages WHERE conversation_id = ?1",
        [conversation_id],
        |r| r.get(0),
    )?)
}

/// Строка `messages` для догона.
#[allow(clippy::type_complexity)]
type Row = (
    i64,
    String,
    i64,
    String,
    Option<i64>,
    i64,
    Option<String>,
    Option<String>,
    Option<Vec<u8>>,
    Option<Vec<u8>>,
);

/// AID автора в группе (`sender_aid`); в личных и у своих пусто.
pub(crate) fn sender_aid(conn: &Connection, message_id: i64) -> Result<Option<Vec<u8>>, Error> {
    Ok(conn
        .query_row(
            "SELECT sender_aid FROM messages WHERE id = ?1",
            [message_id],
            |r| r.get::<_, Option<Vec<u8>>>(0),
        )
        .optional()
        .map_err(Error::from)?
        .flatten())
}

/// Сообщение по ссылке `nodus://msg#`: группа MLS, автор и его номер. Свои
/// сообщения (`own`) — `sender = ''` и номером служит `id`; в личных чатах
/// `sender_aid` пуст — подходит любое входящее с таким номером (чат один).
pub(crate) fn message_by_ref(
    conn: &Connection,
    group: &[u8],
    sender: &[u8],
    seq: i64,
    own: bool,
) -> Result<Option<crate::model::Message>, Error> {
    let id: Option<i64> = conn
        .query_row(
            "SELECT m.id FROM messages m JOIN conversations c ON c.id = m.conversation_id
             WHERE c.group_id = ?1
               AND (m.remote_id = ?2 OR (?4 AND m.sender = '' AND m.id = ?2))
               AND (m.sender_aid = ?3 OR (?4 AND m.sender = '')
                    OR (NOT ?4 AND (m.sender_aid IS NULL OR length(m.sender_aid) = 0)))",
            params![group, seq, sender, own],
            |r| r.get(0),
        )
        .ok();
    match id {
        Some(id) => Ok(message(conn, id)?),
        None => Ok(None),
    }
}

/// Сколько сообщений в одном пакете догона.
pub(crate) const CATCH_UP: usize = 200;

/// Сообщения чата после `at` (не служебные), с файлами и реакциями — для своего
/// устройства, которое их пропустило. Свои помечены ключом этого устройства.
pub(crate) fn messages_after(
    conn: &Connection,
    conversation_id: i64,
    at: i64,
    me: &[u8],
) -> Result<Vec<crate::mls::CatchUp>, Error> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, sender, at, text, remote_id, edited, forwarded_from, attachment, sender_aid, sender_device
         FROM messages WHERE conversation_id = ?1 AND at > ?2 AND service = 0
         ORDER BY at, id LIMIT ?3",
    )?;
    #[allow(clippy::type_complexity)]
    let rows: Vec<Row> = stmt
        .query_map(params![conversation_id, at, CATCH_UP as i64], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
            ))
        })?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::with_capacity(rows.len());
    for (
        id,
        sender,
        at,
        text,
        remote_id,
        edited,
        forwarded_from,
        attachment,
        sender_aid,
        sender_device,
    ) in rows
    {
        let own = sender.is_empty();
        let file: Option<crate::mls::FileKeys> = conn
            .query_row(
                "SELECT key, nonce, sha256, len FROM files WHERE message_id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let mut st = conn.prepare_cached(
            "SELECT emoji, aid FROM reactions WHERE message_id = ?1 ORDER BY rowid",
        )?;
        let reactions = st
            .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        out.push(crate::mls::CatchUp {
            sender,
            at,
            text,
            remote_id: remote_id.unwrap_or(id),
            edited: edited != 0,
            forwarded_from,
            attachment,
            sender_aid,
            sender_device: if own {
                Some(me.to_vec())
            } else {
                sender_device
            },
            file,
            reactions,
        });
    }
    Ok(out)
}

/// Устройство нашего аккаунта, увиденное в группах (ключ устройства).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnDevice {
    pub device_pk: Vec<u8>,
    pub revoked: bool,
    pub me: bool,
    /// Соединение с ним живо.
    pub online: bool,
}

pub fn own_devices(conn: &Connection, me: &[u8]) -> Result<Vec<OwnDevice>, Error> {
    let mut st = conn.prepare("SELECT device_pk, revoked FROM own_devices ORDER BY first_seen")?;
    let rows = st.query_map([], |r| {
        Ok(OwnDevice {
            device_pk: r.get(0)?,
            revoked: r.get::<_, i64>(1)? != 0,
            me: false,
            online: false,
        })
    })?;
    let mut out = rows.collect::<Result<Vec<_>, _>>()?;
    out.push(OwnDevice {
        device_pk: me.to_vec(),
        revoked: false,
        me: true,
        online: true,
    });
    Ok(out)
}

/// Своё устройство увидено: запомнить или обновить «видели»; `true` — впервые.
pub fn note_own_device(conn: &Connection, device_pk: &[u8], now: i64) -> rusqlite::Result<bool> {
    let known: usize = conn.query_row(
        "SELECT count(*) FROM own_devices WHERE device_pk = ?1",
        [device_pk],
        |r| r.get(0),
    )?;
    conn.execute(
        "INSERT INTO own_devices (device_pk, first_seen, last_seen, revoked) VALUES (?1, ?2, ?2, 0)
         ON CONFLICT (device_pk) DO UPDATE SET last_seen = excluded.last_seen",
        params![device_pk, now],
    )?;
    Ok(known == 0)
}

pub fn revoke_own_device(conn: &Connection, device_pk: &[u8]) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE own_devices SET revoked = 1 WHERE device_pk = ?1",
        [device_pk],
    )?;
    Ok(())
}

// --- те же операции через [`Storage`] (тесты, CLI) ---------------------------

impl Storage {
    pub fn conversations(&self) -> Result<Vec<Conversation>, Error> {
        conversations(&self.conn)
    }

    pub fn conversation(&self, id: i64) -> Result<Option<Conversation>, Error> {
        conversation(&self.conn, id)
    }

    pub fn messages(
        &self,
        conversation_id: i64,
        before: Option<i64>,
        limit: usize,
    ) -> Result<Vec<Message>, Error> {
        messages(&self.conn, conversation_id, before, limit)
    }

    pub fn message(&self, id: i64) -> Result<Option<Message>, Error> {
        message(&self.conn, id)
    }

    pub fn search(
        &self,
        query: &str,
        conversation_id: Option<i64>,
        limit: usize,
    ) -> Result<Vec<SearchHit>, Error> {
        search(&self.conn, query, conversation_id, limit)
    }

    pub fn settings(&self) -> Result<std::collections::BTreeMap<String, String>, Error> {
        read_settings(&self.conn)
    }

    pub fn send(
        &self,
        conversation_id: i64,
        text: &str,
        reply_to: Option<i64>,
        at: i64,
    ) -> Result<Message, Error> {
        let tx = self.conn.unchecked_transaction()?;
        let m = insert_outgoing(&tx, conversation_id, text, reply_to, None, at, None)?;
        tx.commit()?;
        Ok(m)
    }

    pub fn edit(&self, id: i64, text: &str) -> Result<Message, Error> {
        edit(&self.conn, id, text)
    }

    pub fn delete(&self, id: i64) -> Result<i64, Error> {
        delete(&self.conn, id)
    }

    pub fn set_pinned(
        &self,
        conversation_id: i64,
        message_id: Option<i64>,
    ) -> Result<Conversation, Error> {
        set_pinned(&self.conn, conversation_id, message_id)
    }

    pub fn set_draft(&self, conversation_id: i64, draft: Option<&str>) -> Result<(), Error> {
        set_draft(&self.conn, conversation_id, draft)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<(), Error> {
        set_setting(&self.conn, key, value)
    }

    /// Профиль без собеседников и групп: только такой можно привязать к аккаунту
    /// или восстановить ключом («Избранное» и пустые запросы не в счёт).
    pub fn is_fresh(&self) -> Result<bool, Error> {
        Ok(!conversations(&self.conn)?
            .iter()
            .any(|c| c.is_secured() || c.kind.is_group()))
    }

    /// Новый профиль становится устройством аккаунта с этим корнем (привязка,
    /// ключ восстановления). Не пустой профиль не трогаем.
    pub fn adopt_root(&self, root: &[u8; 32]) -> Result<(), Error> {
        // «Избранное» и пустые запросы не в счёт: профиль с собеседниками не трогаем.
        if conversations(&self.conn)?
            .iter()
            .any(|c| c.is_secured() || c.kind.is_group())
        {
            return Err(Error::Invalid(
                "в профиле уже есть собеседники: привязка и восстановление — только для нового профиля (--profile=…)"
                    .into(),
            ));
        }
        crate::identity::Identity::adopt_root(&self.conn, root)
    }
}

/// RUSTSEC‑2026‑0459 (CVE‑2026‑119375): SQLite < 3.54 в нашей сборке SQLCipher
/// отдаёт неинициализированную память, если рядом с базой лежит `-wal` со страницей
/// другой величины. Наш WAL всегда со страницей [`PAGE_SIZE`]; чужой убираем в
/// карантин — SQLite открывает базу без него.
// ponytail: удалить вместе с переходом на libsqlite3-sys с SQLite ≥ 3.54.
fn quarantine_foreign_wal(db: &Path) -> Result<(), Error> {
    let wal = sibling(db, "-wal");
    let Ok(mut file) = std::fs::File::open(&wal) else {
        return Ok(());
    };
    let mut header = [0u8; 12];
    // Пустой или короткий WAL SQLite разбирает сам.
    if file.read_exact(&mut header).is_err()
        || u32::from_be_bytes([header[8], header[9], header[10], header[11]]) == PAGE_SIZE
    {
        return Ok(());
    }
    for path in [wal, sibling(db, "-shm")] {
        if path.exists() {
            let mut quarantine = path.as_os_str().to_owned();
            quarantine.push(".quarantine");
            let quarantine = PathBuf::from(quarantine);
            let _ = std::fs::remove_file(&quarantine);
            std::fs::rename(&path, quarantine)?;
        }
    }
    Ok(())
}

fn sibling(db: &Path, suffix: &str) -> PathBuf {
    let mut path = PathBuf::from(db.as_os_str());
    path.as_mut_os_string().push(suffix);
    path
}

/// `…/Application Support/nodus/nodus.db` на macOS (аналог на других ОС);
/// профиль — `…/nodus/<профиль>/nodus.db`.
pub fn default_db_path(profile: Option<&str>) -> Result<PathBuf, Error> {
    let name = profile.filter(|p| !p.is_empty() && *p != "default");
    let valid = name.is_none_or(|p| {
        p.len() <= 32
            && p.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    });
    if !valid {
        return Err(Error::Invalid(
            "имя профиля: латиница, цифры, «-» и «_», до 32 знаков".into(),
        ));
    }
    let mut dir = dirs::data_local_dir()
        .ok_or_else(|| Error::Invalid("не найден каталог данных ОС".into()))?
        .join("nodus");
    if let Some(name) = name {
        dir = dir.join(name);
    }
    std::fs::create_dir_all(&dir)?;
    Ok(dir.join("nodus.db"))
}

fn load_message(conn: &Connection, id: i64) -> Result<Option<Message>, Error> {
    conn.query_row(
        &format!("{} WHERE m.id = ?1", msg_columns!()),
        [id],
        row_message,
    )
    .optional()
    .map_err(Error::from)
}

fn row_conversation(r: &rusqlite::Row<'_>) -> rusqlite::Result<Conversation> {
    let (kind, muted, pinned) = (
        r.get::<_, i64>(1)?,
        r.get::<_, i64>(3)?,
        r.get::<_, i64>(4)?,
    );
    Ok(Conversation {
        id: r.get(0)?,
        kind: ConversationKind::from_i64(kind).ok_or(rusqlite::Error::InvalidColumnType(
            1,
            "kind".into(),
            rusqlite::types::Type::Null,
        ))?,
        title: r.get(2)?,
        muted: muted != 0,
        pinned: pinned != 0,
        pinned_message_id: r.get(5)?,
        read_up_to: r.get(6)?,
        draft: r.get(7)?,
        created_at: r.get(8)?,
        peer_aid: r.get(9)?,
        group_id: r.get(10)?,
        address: r.get(11)?,
        peer_root: r.get(12)?,
        peer_device: r.get(13)?,
        trust: Trust::from_i64(r.get(14)?).ok_or(rusqlite::Error::InvalidColumnType(
            14,
            "trust".into(),
            rusqlite::types::Type::Null,
        ))?,
        blocked: r.get::<_, i64>(15)? != 0,
        accepted: r.get::<_, i64>(16)? != 0,
    })
}

fn row_message(r: &rusqlite::Row<'_>) -> rusqlite::Result<Message> {
    message_at(r, 0)
}

/// `off` — сдвиг: в поиске перед полями сообщения стоит `c.title`.
fn message_at(r: &rusqlite::Row<'_>, off: usize) -> rusqlite::Result<Message> {
    let col = |i: usize| i + off;
    let (edited, service) = (r.get::<_, i64>(col(7))?, r.get::<_, i64>(col(8))?);
    let state: Option<i64> = r.get(col(9))?;
    let (read_by, read_total): (i64, i64) = (r.get(col(13))?, r.get(col(14))?);
    let reactions = parse_reactions(r.get::<_, Option<String>>(col(15))?)?;
    Ok(Message {
        reactions,
        read: (read_total > 0).then_some((read_by, read_total)),
        id: r.get(col(0))?,
        conversation_id: r.get(col(1))?,
        sender: r.get(col(2))?,
        at: r.get(col(3))?,
        text: r.get(col(4))?,
        attachment: r
            .get::<_, Option<String>>(col(5))?
            .map(|json| serde_json::from_str(&json))
            .transpose()
            .map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    col(5),
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })?,
        reply_to: r.get(col(6))?,
        edited: edited != 0,
        forwarded_from: r.get(col(10))?,
        service: service != 0,
        state: state.and_then(OutboxState::from_i64),
        file: match (
            r.get::<_, Option<i64>>(col(11))?,
            r.get::<_, Option<i64>>(col(12))?,
        ) {
            (Some(len), Some(got)) => Some(if got < 0 {
                FileState::Failed
            } else if got as u64 >= len as u64 + TAG_LEN {
                FileState::Ready
            } else {
                FileState::Loading {
                    got: got as u64,
                    total: len as u64 + TAG_LEN,
                }
            }),
            _ => None,
        },
    })
}

/// Длина добавки ChaCha20‑Poly1305 к шифротексту.
pub(crate) const TAG_LEN: u64 = 16;

/// Ключи и прогресс вложения (из таблицы `files`).
#[derive(Clone)]
pub(crate) struct FileMeta {
    /// Длина открытого файла.
    pub len: u64,
    pub key: Vec<u8>,
    pub nonce: Vec<u8>,
    pub sha256: Vec<u8>,
    pub got: i64,
}

pub(crate) fn insert_file(
    conn: &Connection,
    message_id: i64,
    key: &[u8],
    nonce: &[u8],
    sha256: &[u8],
    len: u64,
    got: i64,
) -> Result<(), Error> {
    conn.execute(
        "INSERT INTO files (message_id, len, key, nonce, sha256, got) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![message_id, len as i64, key, nonce, sha256, got],
    )?;
    Ok(())
}

pub(crate) fn file_meta(conn: &Connection, message_id: i64) -> Result<Option<FileMeta>, Error> {
    conn.query_row(
        "SELECT len, key, nonce, sha256, got FROM files WHERE message_id = ?1",
        [message_id],
        |r| {
            Ok(FileMeta {
                len: r.get::<_, i64>(0)? as u64,
                key: r.get(1)?,
                nonce: r.get(2)?,
                sha256: r.get(3)?,
                got: r.get(4)?,
            })
        },
    )
    .optional()
    .map_err(Error::from)
}

pub(crate) fn set_file_got(conn: &Connection, message_id: i64, got: i64) -> Result<(), Error> {
    conn.execute(
        "UPDATE files SET got = ?2 WHERE message_id = ?1",
        params![message_id, got],
    )?;
    Ok(())
}

/// Входящее сообщение чата по номеру у отправителя.
pub(crate) fn message_by_remote(
    conn: &Connection,
    conversation_id: i64,
    remote_id: i64,
) -> Result<Option<i64>, Error> {
    conn.query_row(
        "SELECT id FROM messages WHERE conversation_id = ?1 AND remote_id = ?2",
        params![conversation_id, remote_id],
        |r| r.get(0),
    )
    .optional()
    .map_err(Error::from)
}

/// Сообщения чата с файлами на диске (перед удалением чата).
pub(crate) fn messages_with_files(
    conn: &Connection,
    conversation_id: i64,
) -> Result<Vec<i64>, Error> {
    let mut stmt = conn.prepare_cached(
        "SELECT f.message_id FROM files f JOIN messages m ON m.id = f.message_id WHERE m.conversation_id = ?1",
    )?;
    let rows = stmt.query_map([conversation_id], |r| r.get(0))?;
    rows.map(|r| r.map_err(Error::from)).collect()
}

/// Номер сообщения у отправителя (у входящих); у своих, отправленных с этого
/// устройства, пусто — номером служит сам `id`.
pub(crate) fn remote_id(conn: &Connection, message_id: i64) -> Result<Option<i64>, Error> {
    Ok(conn
        .query_row(
            "SELECT remote_id FROM messages WHERE id = ?1",
            [message_id],
            |r| r.get::<_, Option<i64>>(0),
        )
        .optional()
        .map_err(Error::from)?
        .flatten())
}

/// «12 Б», «1,2 МБ» — размер в карточке вложения.
pub fn human_len(bytes: u64) -> String {
    const K: f64 = 1024.0;
    let (v, unit) = match bytes as f64 {
        v if v < K => return format!("{bytes} Б"),
        v if v < K * K => (v / K, "КБ"),
        v if v < K * K * K => (v / (K * K), "МБ"),
        v => (v / (K * K * K), "ГБ"),
    };
    let s = format!("{v:.1}");
    let s = s.strip_suffix(".0").unwrap_or(&s).replace('.', ",");
    format!("{s} {unit}")
}

/// Входящие вложения чата, которые ещё не доскачались.
pub(crate) fn pending_files(
    conn: &Connection,
    conversation_id: i64,
    from: Option<&[u8]>,
) -> Result<Vec<Message>, Error> {
    let mut stmt = conn.prepare_cached(&format!(
        // Своё сообщение другого устройства (sender пуст, sender_device задан) —
        // файл тоже нужно скачать, у отправителя.
        "{} WHERE m.conversation_id = ?1 AND (m.sender <> '' OR m.sender_device IS NOT NULL) \
         AND f.message_id IS NOT NULL AND f.got >= 0 AND f.got < f.len + ?2 AND m.sender_aid IS ?3 ORDER BY m.id",
        msg_columns!()
    ))?;
    let rows = stmt.query_map(params![conversation_id, TAG_LEN as i64, from], row_message)?;
    rows.map(|r| r.map_err(Error::from)).collect()
}

/// Обрезает пробелы и проверяет лимиты; текст хранится и ищется уже таким.
/// С вложением текст может быть пустым (файл без подписи).
fn clean_text(text: &str, required: bool) -> Result<&str, Error> {
    let text = text.trim();
    if text.is_empty() && required {
        return Err(Error::Invalid("пустое сообщение".into()));
    }
    if text.len() > MAX_TEXT_BYTES {
        return Err(Error::Invalid("сообщение длиннее 1 МиБ".into()));
    }
    Ok(text)
}

/// Пользовательский текст → выражение MATCH: каждое слово как префикс в кавычках,
/// чтобы нельзя было сломать/расширить запрос синтаксисом FTS5.
fn fts_query(query: &str) -> Option<String> {
    let terms: Vec<String> = query
        .split_whitespace()
        .map(|w| format!("\"{}\"*", w.replace('"', "\"\"")))
        .collect();
    (!terms.is_empty()).then(|| terms.join(" "))
}

/// Видели ли мы уже это устройство собеседника.
pub fn device_known(
    conn: &rusqlite::Connection,
    conversation_id: i64,
    device_id: &[u8],
) -> rusqlite::Result<bool> {
    let n: usize = conn.query_row(
        "SELECT count(*) FROM peer_devices WHERE conversation_id = ?1 AND device_id = ?2",
        rusqlite::params![conversation_id, device_id],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

/// Устройство собеседника увидено: запомнить или обновить «видели».
/// `Some(всего устройств)` — если устройство видимо впервые, `None` — известное.
pub fn note_device(
    conn: &rusqlite::Connection,
    conversation_id: i64,
    credential: &nodus_protocol::nodus::protocol::v1::DeviceCredential,
    now: i64,
) -> rusqlite::Result<Option<usize>> {
    note_device_row(
        conn,
        conversation_id,
        &credential.aid,
        &credential.device_id,
        &credential.device_pk,
        now,
    )
}

/// То же по ключу устройства (id устройства = его ключ): когда видим только
/// лист группы, без креденшела.
pub fn note_device_row(
    conn: &rusqlite::Connection,
    conversation_id: i64,
    aid: &[u8],
    device_id: &[u8],
    device_pk: &[u8],
    now: i64,
) -> rusqlite::Result<Option<usize>> {
    let known: usize = conn.query_row(
        "SELECT count(*) FROM peer_devices WHERE conversation_id = ?1 AND device_id = ?2",
        rusqlite::params![conversation_id, device_id],
        |r| r.get(0),
    )?;
    conn.execute(
        "INSERT INTO peer_devices (conversation_id, aid, device_id, device_pk, first_seen, last_seen)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5)
         ON CONFLICT (conversation_id, device_id)
         DO UPDATE SET last_seen = excluded.last_seen, device_pk = excluded.device_pk",
        rusqlite::params![conversation_id, aid, device_id, device_pk, now],
    )?;
    if known > 0 {
        return Ok(None);
    }
    let total: usize = conn.query_row(
        "SELECT count(*) FROM peer_devices WHERE conversation_id = ?1",
        [conversation_id],
        |r| r.get(0),
    )?;
    Ok(Some(total))
}

/// Устройство контакта, как мы его знаем.
#[derive(Debug, Clone)]
pub struct PeerDevice {
    pub device_pk: Vec<u8>,
    pub revoked: bool,
}

pub fn peer_devices(
    conn: &rusqlite::Connection,
    conversation_id: i64,
) -> Result<Vec<PeerDevice>, Error> {
    let mut st = conn.prepare(
        "SELECT device_pk, revoked FROM peer_devices
         WHERE conversation_id = ?1 ORDER BY first_seen",
    )?;
    let rows = st.query_map([conversation_id], |r| {
        Ok(PeerDevice {
            device_pk: r.get(0)?,
            revoked: r.get::<_, i64>(1)? != 0,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Ключ устройства уже виделся в этом чате.
pub fn device_pk_known(
    conn: &rusqlite::Connection,
    conversation_id: i64,
    device_pk: &[u8],
) -> rusqlite::Result<bool> {
    let n: usize = conn.query_row(
        "SELECT count(*) FROM peer_devices WHERE conversation_id = ?1 AND device_pk = ?2",
        rusqlite::params![conversation_id, device_pk],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

/// Устройство отозвано (исключено из групп).
pub fn revoke_device(
    conn: &rusqlite::Connection,
    conversation_id: i64,
    device_pk: &[u8],
    now: i64,
) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE peer_devices SET revoked = 1, last_seen = ?3 WHERE conversation_id = ?1 AND device_pk = ?2",
        rusqlite::params![conversation_id, device_pk, now],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nodus-storage-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("nodus.db")
    }

    /// RUSTSEC‑2026‑0459: чужой `-wal` убирается в карантин, база открывается
    /// без потерь; свой (страница 4096) не трогается.
    #[test]
    fn foreign_wal_is_quarantined() {
        let path = temp_db("wal");
        let key = [3u8; 32];
        let s = Storage::open_with_key(path.to_str().unwrap(), &key).unwrap();
        let first = s.send(SAVED_ID, "заметка", None, 1).unwrap().id;
        assert_eq!(
            wal_page_size(&path),
            Some(PAGE_SIZE),
            "новая база создаётся со страницей PAGE_SIZE"
        );
        drop(s);

        let mut foreign = vec![0u8; 64];
        foreign[8..12].copy_from_slice(&8192u32.to_be_bytes());
        std::fs::write(sibling(&path, "-wal"), &foreign).unwrap();
        std::fs::write(sibling(&path, "-shm"), [0u8; 32]).unwrap();

        let s = Storage::open_with_key(path.to_str().unwrap(), &key).unwrap();
        // После открытия SQLite заводит новый (наш) WAL — старый лежит в карантине.
        assert_ne!(
            std::fs::read(sibling(&path, "-wal")).unwrap(),
            foreign,
            "чужой WAL убран"
        );
        assert!(sibling(&path, "-shm.quarantine").exists());
        assert_eq!(
            std::fs::read(sibling(&path, "-wal.quarantine")).unwrap(),
            foreign
        );
        assert_eq!(s.messages(SAVED_ID, None, 10).unwrap()[0].id, first);

        std::fs::write(sibling(&path, "-wal"), &foreign[..8]).unwrap();
        let s = Storage::open_with_key(path.to_str().unwrap(), &key).unwrap();
        assert!(
            sibling(&path, "-wal").exists(),
            "короткий WAL — дело SQLite"
        );
        drop(s);
        let mut own = vec![0u8; 64];
        own[8..12].copy_from_slice(&PAGE_SIZE.to_be_bytes());
        std::fs::write(sibling(&path, "-wal"), &own).unwrap();
        let _ = Storage::open_with_key(path.to_str().unwrap(), &key).unwrap();
        assert_eq!(
            std::fs::read(sibling(&path, "-wal")).unwrap(),
            own,
            "свой WAL на месте"
        );
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// Размер страницы в заголовке WAL (`None` — файла нет или он короткий).
    fn wal_page_size(db: &Path) -> Option<u32> {
        let mut header = [0u8; 12];
        std::fs::File::open(sibling(db, "-wal"))
            .ok()?
            .read_exact(&mut header)
            .ok()?;
        Some(u32::from_be_bytes([
            header[8], header[9], header[10], header[11],
        ]))
    }

    /// Спайк B: 10 000 сообщений в «Избранном» — вставка одной транзакцией,
    /// постраничное чтение по 100 и поиск по всем.
    #[test]
    fn ten_thousand_messages() {
        let path = temp_db("10k");
        let s = Storage::open_with_key(path.to_str().unwrap(), &[9u8; 32]).unwrap();
        let started = std::time::Instant::now();
        let tx = s.conn.unchecked_transaction().unwrap();
        for i in 1..=10_000_i64 {
            tx.execute(
                "INSERT INTO messages (conversation_id, sender, at, text) VALUES (?1, '', ?2, ?3)",
                params![SAVED_ID, i, format!("сообщение номер {i} про макет")],
            )
            .unwrap();
        }
        tx.commit().unwrap();
        let insert = started.elapsed();

        let started = std::time::Instant::now();
        let (mut before, mut total, mut pages) = (None, 0_usize, 0_usize);
        while let Ok(page) = s.messages(SAVED_ID, before, 100) {
            if page.is_empty() {
                break;
            }
            assert!(page.windows(2).all(|w| w[0].id < w[1].id), "по возрастанию");
            assert!(page.iter().all(|m| before.is_none_or(|b| m.id < b)));
            before = Some(page[0].id);
            total += page.len();
            pages += 1;
        }
        let paging = started.elapsed();
        assert_eq!((total, pages), (10_000, 100));

        let started = std::time::Instant::now();
        let hits = s.search("макет", None, 50).unwrap();
        let search = started.elapsed();
        assert_eq!(hits.len(), 50);
        assert!(
            hits.windows(2).all(|w| w[0].message.id > w[1].message.id),
            "новые раньше"
        );
        let kb = |d: std::time::Duration| format!("{:.0} мс", d.as_secs_f64() * 1000.0);
        eprintln!(
            "10 000 сообщений: вставка {}, чтение {} страниц {}, поиск {}, база {} КиБ",
            kb(insert),
            pages,
            kb(paging),
            kb(search),
            (std::fs::metadata(&path).unwrap().len()
                + std::fs::metadata(sibling(&path, "-wal")).unwrap().len())
                / 1024
        );
        assert!(
            insert.as_secs() < 20 && paging.as_secs() < 10,
            "слишком медленно"
        );
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
