-- Минимальные таблицы из baseline §13 для вех M1–M2; остальные добавляются
-- следующими миграциями. Типы чатов: 0 — «Избранное», 1 — личный, 2 — группа.
CREATE TABLE conversations (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    kind             INTEGER NOT NULL,
    title            TEXT NOT NULL,
    peer_aid         BLOB,
    group_id         BLOB,
    muted            INTEGER NOT NULL DEFAULT 0,
    pinned           INTEGER NOT NULL DEFAULT 0,
    pinned_message_id INTEGER,
    read_up_to       INTEGER NOT NULL DEFAULT 0,
    draft            TEXT,
    created_at       INTEGER NOT NULL
);
INSERT INTO conversations (id, kind, title, created_at)
VALUES (1, 0, 'Избранное', CAST(strftime('%s', 'now') AS INTEGER) * 1000);

CREATE TABLE messages (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    conversation_id INTEGER NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
    sender          TEXT NOT NULL DEFAULT '',
    at              INTEGER NOT NULL,
    text            TEXT NOT NULL DEFAULT '',
    attachment      TEXT,
    reply_to        INTEGER REFERENCES messages(id) ON DELETE SET NULL,
    edited          INTEGER NOT NULL DEFAULT 0,
    service         INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX messages_conversation ON messages (conversation_id, id);

-- Поиск по тексту (baseline §15): внешний индекс, обновляется триггерами.
CREATE VIRTUAL TABLE messages_fts USING fts5(
    text, content = 'messages', content_rowid = 'id',
    tokenize = 'unicode61 remove_diacritics 2'
);
CREATE TRIGGER messages_ai AFTER INSERT ON messages BEGIN
    INSERT INTO messages_fts (rowid, text) VALUES (new.id, new.text);
END;
CREATE TRIGGER messages_ad AFTER DELETE ON messages BEGIN
    INSERT INTO messages_fts (messages_fts, rowid, text) VALUES ('delete', old.id, old.text);
END;
CREATE TRIGGER messages_au AFTER UPDATE OF text ON messages BEGIN
    INSERT INTO messages_fts (messages_fts, rowid, text) VALUES ('delete', old.id, old.text);
    INSERT INTO messages_fts (rowid, text) VALUES (new.id, new.text);
END;

-- Состояния outbox — из baseline §9 (значения = OutboxState в model.rs).
CREATE TABLE outbox (
    message_id     INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
    conversation_id INTEGER NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
    state          INTEGER NOT NULL,
    attempts       INTEGER NOT NULL DEFAULT 0,
    next_attempt_at INTEGER,
    error          TEXT
);

CREATE TABLE settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
INSERT INTO settings (key, value) VALUES ('theme', 'day'), ('locale', 'ru');
