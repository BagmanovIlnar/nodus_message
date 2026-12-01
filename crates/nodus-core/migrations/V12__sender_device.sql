-- Несколько устройств (ADR‑032): у сообщений аккаунта — устройство-отправитель:
-- нумерация у каждого устройства своя, поэтому повторы и реакции ищутся по
-- `(AID, устройство, номер)`. Копия сообщения своего другого устройства
-- хранится как своё (`sender` пуст) с `sender_device` автора.
ALTER TABLE messages ADD COLUMN sender_device BLOB;
DROP INDEX messages_remote;
CREATE UNIQUE INDEX messages_remote ON messages (conversation_id, remote_id, COALESCE(sender_aid, x''), COALESCE(sender_device, x''));
