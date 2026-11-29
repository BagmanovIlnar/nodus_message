-- Личные чаты по защищённому каналу (ADR-008): адрес собеседника, шифротекст
-- в outbox (повторяется как есть, чтобы не ломать порядок поколений MLS) и
-- номер сообщения у отправителя (квитанции и защита от повторов доставки).
ALTER TABLE conversations ADD COLUMN address TEXT;
ALTER TABLE outbox ADD COLUMN wire BLOB;
ALTER TABLE messages ADD COLUMN remote_id INTEGER;

CREATE UNIQUE INDEX conversations_peer ON conversations (peer_aid);
CREATE UNIQUE INDEX messages_remote ON messages (conversation_id, remote_id);

-- Настоящие чаты получают id после заглушек демо (2–7 и 1000+): они никогда не
-- пересекаются в списке чатов UI.
UPDATE sqlite_sequence SET seq = MAX(seq, 100000) WHERE name = 'conversations';
