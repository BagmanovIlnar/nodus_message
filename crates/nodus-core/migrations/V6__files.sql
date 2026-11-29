-- Вложение (ADR-025). Сам файл лежит на диске зашифрованным — тем же
-- шифротекстом, что идёт по проводу, -- а ключ и одноразовый nonce хранит база
-- (она под SQLCipher). `got` — сколько байт шифротекста уже на диске:
-- меньше len + 16 — качается, -1 — не получилось (хэш не сошёлся), остальное — готово.
CREATE TABLE files (
    message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
    len         INTEGER NOT NULL,
    key         BLOB NOT NULL,
    nonce       BLOB NOT NULL,
    sha256      BLOB NOT NULL,
    got         INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX files_pending ON files (got);
