-- Доверие к собеседнику (baseline §3): откуда известны его ключи и не
-- заблокирован ли он. AID — хэш корневого ключа, поэтому корневой ключ
-- сохраняется один раз и больше не меняется; устройство — первое, с которым
-- познакомились.
ALTER TABLE conversations ADD COLUMN peer_root BLOB;      -- 32 байта
ALTER TABLE conversations ADD COLUMN peer_device BLOB;    -- 16 байт
ALTER TABLE conversations ADD COLUMN trust INTEGER NOT NULL DEFAULT 0;  -- 0 первый ключ, 1 приглашение, 2 код сверен
ALTER TABLE conversations ADD COLUMN blocked INTEGER NOT NULL DEFAULT 0;
