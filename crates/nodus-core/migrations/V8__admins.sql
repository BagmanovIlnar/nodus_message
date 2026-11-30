-- Администраторы группы (M6): создатель — первый админ; список рассылается
-- внутри MLS (App::Admins), исключать и назначать могут только админы.
ALTER TABLE members ADD COLUMN admin INTEGER NOT NULL DEFAULT 0;
