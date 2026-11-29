-- Группы (ADR‑027): кто прислал сообщение в группе, состав чата, квитанции
-- по каждому участнику и коммиты MLS — их доносят опоздавшим.
ALTER TABLE messages ADD COLUMN sender_aid BLOB;                     -- от кого в группе; в личных пусто
ALTER TABLE messages ADD COLUMN read_ack INTEGER NOT NULL DEFAULT 0; -- «прочитано» уже отправлено
DROP INDEX messages_remote;
CREATE UNIQUE INDEX messages_remote ON messages (conversation_id, remote_id, COALESCE(sender_aid, x''));
CREATE TABLE members (
    conversation_id INTEGER NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
    aid             BLOB NOT NULL,
    name            TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (conversation_id, aid)
);
CREATE TABLE receipts (
    message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    aid        BLOB NOT NULL,
    read       INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (message_id, aid)
);
CREATE TABLE group_commits (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    conversation_id  INTEGER NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
    wire             BLOB NOT NULL
);
