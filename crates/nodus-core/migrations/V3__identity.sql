-- Личность (baseline §3): корневой ключ аккаунта и ключ устройства с креденшлом.
-- Ключи лежат в зашифрованной базе; ключ базы — в ключевнице ОС (ADR-009).
CREATE TABLE identity (
    id          INTEGER PRIMARY KEY CHECK (id = 1),  -- один аккаунт на базу
    aid         BLOB NOT NULL UNIQUE,                -- 32 байта
    root_sk     BLOB NOT NULL,                       -- seed Ed25519, 32 байта
    created_at  INTEGER NOT NULL
);

CREATE TABLE devices (
    device_id    BLOB PRIMARY KEY,                   -- 16 байт
    identity_id  INTEGER NOT NULL REFERENCES identity(id),
    device_sk    BLOB NOT NULL,                      -- seed Ed25519, 32 байта
    credential   BLOB NOT NULL,                      -- protobuf DeviceCredential
    created_at   INTEGER NOT NULL
);
