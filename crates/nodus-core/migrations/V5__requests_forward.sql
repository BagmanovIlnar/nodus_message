-- Секция «Запросы»: кто позвонил нам по адресу без приглашения, ждёт
-- принятия (baseline §3: доверие при первом знакомстве не молчит). Уже имеющиеся
-- чаты считаются принятыми.
ALTER TABLE conversations ADD COLUMN accepted INTEGER NOT NULL DEFAULT 1;

-- «Переслано от»: имя отправителя исходного сообщения.
ALTER TABLE messages ADD COLUMN forwarded_from TEXT;
