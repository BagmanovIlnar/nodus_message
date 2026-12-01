-- Устройства собеседника (multi-device): аккаунт = AID, устройств у него много;
-- каждое представлено креденшлом, подписанным корневым ключом аккаунта.
-- `conversations.peer_device` остаётся устройством «при знакомстве».
CREATE TABLE peer_devices (
    conversation_id INTEGER NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
    aid             BLOB NOT NULL,
    device_id       BLOB NOT NULL,
    device_pk       BLOB NOT NULL,
    first_seen      INTEGER NOT NULL,
    last_seen       INTEGER NOT NULL,
    revoked         INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (conversation_id, device_id)
);
