-- Реакции (M6): одна реакция на участника на сообщение; едут внутри MLS автору
-- сообщения, остальные видят по соединению или пересылке.
CREATE TABLE reactions (
    message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    aid        BLOB NOT NULL,
    emoji      TEXT NOT NULL,
    PRIMARY KEY (message_id, aid)
);
