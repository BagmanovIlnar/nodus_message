-- Устройства нашего аккаунта (multi-device): ключ устройства, увиденный в группах
-- после привязки; `revoked` — исключено нами из всех групп.
CREATE TABLE own_devices (
    device_pk  BLOB PRIMARY KEY,
    first_seen INTEGER NOT NULL,
    last_seen  INTEGER NOT NULL,
    revoked    INTEGER NOT NULL DEFAULT 0
);
