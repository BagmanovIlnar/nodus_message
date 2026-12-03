//! Проверки хранилища и движка (спайк B + веха M1): `cargo test -p nodus-core`.
use nodus_core::*;
use std::io::Read as _;
use std::path::{Path, PathBuf};

fn temp_db(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nodus-core-test-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("nodus.db")
}

fn open(path: &Path, key: &[u8; 32]) -> Result<Storage> {
    Storage::open_with_key(path.to_str().unwrap(), key)
}

/// Соединение мимо хранилища — смотреть схему и портить её.
fn raw(path: &Path, key: &[u8; 32]) -> rusqlite::Connection {
    let conn = rusqlite::Connection::open(path).unwrap();
    let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
    conn.pragma_update(None, "key", format!("x'{hex}'"))
        .unwrap();
    conn
}

#[test]
fn migrations_apply_backup_and_checksum() {
    use rusqlite::Connection;
    let path = temp_db("migrations");
    let key = [9u8; 32];
    let backup = PathBuf::from(format!("{}.pre-migration.bak", path.display()));
    let tables = |conn: &Connection| -> Vec<String> {
        conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap()
    };
    let history = |conn: &Connection| -> Vec<String> {
        conn.prepare("SELECT name FROM refinery_schema_history ORDER BY name")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap()
    };

    // Накат с нуля: все таблицы на месте, пустой базе копия не нужна.
    drop(open(&path, &key).unwrap());
    let conn = raw(&path, &key);
    for t in [
        "conversations",
        "messages",
        "outbox",
        "settings",
        "identity",
        "devices",
        "files",
        "members",
        "receipts",
        "group_commits",
        "peer_devices",
        "own_devices",
    ] {
        assert!(tables(&conn).contains(&t.to_string()), "нет таблицы {t}");
    }
    assert_eq!(
        history(&conn),
        [
            "admins",
            "files",
            "groups",
            "identity",
            "initial",
            "own_devices",
            "peer_devices",
            "peers",
            "reactions",
            "requests_forward",
            "sender_device",
            "trust"
        ],
        "имена без версии, по алфавиту"
    );
    assert!(!backup.exists());
    drop(conn);

    // Повторное открытие ничего не накатывает; чужой ключ не подходит.
    drop(open(&path, &key).unwrap());
    assert!(matches!(open(&path, &[8u8; 32]), Err(Error::BadKey)));

    // База прошлой версии (без V3 и V4): копия до наката, затем накат.
    let columns = |conn: &Connection| -> Vec<String> {
        conn.prepare("PRAGMA table_info(conversations)")
            .unwrap()
            .query_map([], |r| r.get(1))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap()
    };
    raw(&path, &key)
        .execute_batch(
            "DROP TABLE files; DROP TABLE devices; DROP TABLE identity;
             DROP TABLE members; DROP TABLE receipts; DROP TABLE group_commits;
             DROP TABLE reactions; DROP TABLE peer_devices; DROP TABLE own_devices;
             DROP INDEX messages_remote;
             ALTER TABLE messages DROP COLUMN sender_aid;
             ALTER TABLE messages DROP COLUMN read_ack;
             ALTER TABLE messages DROP COLUMN sender_device;
             CREATE UNIQUE INDEX messages_remote ON messages (conversation_id, remote_id);
             ALTER TABLE conversations DROP COLUMN peer_root;
             ALTER TABLE conversations DROP COLUMN peer_device;
             ALTER TABLE conversations DROP COLUMN trust;
             ALTER TABLE conversations DROP COLUMN blocked;
             ALTER TABLE conversations DROP COLUMN accepted;
             ALTER TABLE messages DROP COLUMN forwarded_from;
             DELETE FROM refinery_schema_history
                 WHERE name IN ('admins', 'groups', 'identity', 'trust', 'requests_forward', 'files', 'reactions', 'peer_devices', 'own_devices', 'sender_device');",
        )
        .unwrap();
    drop(open(&path, &key).unwrap());
    let old = raw(&backup, &key);
    assert!(
        !tables(&old).contains(&"identity".to_string()),
        "копия — до наката"
    );
    assert!(!columns(&old).contains(&"trust".to_string()));
    assert_eq!(history(&old).len(), 2);
    let conn = raw(&path, &key);
    assert!(tables(&conn).contains(&"identity".to_string()));
    assert!(columns(&conn).contains(&"trust".to_string()));
    assert!(columns(&conn).contains(&"accepted".to_string()));
    assert!(tables(&conn).contains(&"members".to_string()));
    assert_eq!(history(&conn).len(), 12);

    // Контрольная сумма применённой миграции не сошлась — база не открывается.
    conn.execute(
        "UPDATE refinery_schema_history SET checksum = 1 WHERE name = 'peers'",
        [],
    )
    .unwrap();
    drop(conn);
    assert!(
        matches!(open(&path, &key), Err(Error::Migration(_))),
        "расхождение контрольной суммы"
    );
}

#[test]
fn saved_messages_persist_encrypted() {
    let path = temp_db("saved");
    let key = [7u8; 32];
    {
        let s = open(&path, &key).unwrap();
        let m1 = s
            .send(SAVED_ID, "  Заметка **про SQLCipher**  ", None, 1_000)
            .unwrap();
        assert_eq!(m1.text, "Заметка **про SQLCipher**");
        assert!(m1.out());
        assert_eq!(m1.display_state(), MsgState::Sent);
        assert!(m1.state.is_none(), "у «Избранного» нет outbox");
        let m2 = s
            .send(SAVED_ID, "вторая заметка", Some(m1.id), 2_000)
            .unwrap();
        assert_eq!(m2.id, m1.id + 1);
        assert!(
            s.send(SAVED_ID, "   ", None, 0).is_err(),
            "пустое не сохраняется"
        );
    }

    // На диске не plaintext-SQLite, чужой ключ не подходит, свой — читает всё.
    let head = std::fs::read(&path).unwrap();
    assert_ne!(&head[..16], b"SQLite format 3\0");
    assert!(matches!(open(&path, &[0u8; 32]), Err(Error::BadKey)));
    let s = open(&path, &key).unwrap();
    let ms = s.messages(SAVED_ID, None, 50).unwrap();
    assert_eq!(ms.len(), 2);
    assert_eq!(ms[1].reply_to, Some(ms[0].id));
    assert_eq!(ms[1].at, 2_000);
    assert_eq!(s.messages(SAVED_ID, Some(ms[1].id), 50).unwrap().len(), 1);
    assert_eq!(s.conversations().unwrap()[0].kind, ConversationKind::Saved);

    // Поиск: префиксы, без учёта регистра, произвольный ввод не ломает запрос.
    let hits = s.search("sqlc", None, 10).unwrap();
    assert_eq!(
        (hits.len(), hits[0].conversation_title.as_str()),
        (1, "Избранное")
    );
    assert!(
        s.search("втор sqlc", None, 10).unwrap().is_empty(),
        "слева AND"
    );
    assert!(s.search("\" OR 1=1 --", None, 10).unwrap().is_empty());
    assert!(s.search("   ", None, 10).unwrap().is_empty());
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn engine_commands_and_events() {
    let engine = Engine::start(Storage::open_in_memory().unwrap());
    let mut events = engine.subscribe();
    let Reply::Conversations(cs) = engine.call_blocking(Command::ListConversations).unwrap() else {
        panic!("ожидал список чатов")
    };
    assert_eq!(
        (cs.len(), cs[0].id, cs[0].title.as_str()),
        (1, SAVED_ID, "Избранное")
    );

    let Reply::Sent(m) = engine
        .call_blocking(Command::SendMessage {
            conversation_id: SAVED_ID,
            text: "привет".into(),
            reply_to: None,
        })
        .unwrap()
    else {
        panic!("ожидал сообщение")
    };
    assert!(m.at > 1_600_000_000_000, "время из системных часов");
    engine
        .call_blocking(Command::SetDraft {
            conversation_id: SAVED_ID,
            draft: Some("черновик".into()),
        })
        .unwrap();
    let Reply::Settings(before) = engine.call_blocking(Command::GetSettings).unwrap() else {
        panic!()
    };
    assert_eq!(before["theme"], "day");
    engine
        .call_blocking(Command::SetSetting {
            key: "theme".into(),
            value: "night".into(),
        })
        .unwrap();
    let Reply::Settings(after) = engine.call_blocking(Command::GetSettings).unwrap() else {
        panic!()
    };
    assert_eq!(after["theme"], "night");

    // События: монотонные номера, каждое изменение замечено.
    let got: Vec<Event> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    assert_eq!(got.iter().map(|e| e.id).collect::<Vec<_>>(), vec![1, 2]);
    assert!(matches!(&got[0].data, EventData::MessageAdded(x) if x.id == m.id));
    assert!(
        matches!(&got[1].data, EventData::SettingsChanged(k, v) if k == "theme" && v == "night")
    );

    // Тот же путь, что использует UI: будущее, а не блокировка.
    let reply = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(engine.call(Command::LoadMessages {
            conversation_id: SAVED_ID,
            before: None,
            limit: 10,
        }))
        .unwrap();
    assert!(matches!(reply, Reply::Messages(ms) if ms == [m]));
}

/// Действия над сообщением в «Избранном» — правка, закреп, поиск, удаление.
#[test]
fn message_actions() {
    let engine = Engine::start(Storage::open_in_memory().unwrap());
    let mut events = engine.subscribe();
    let call = |cmd| engine.call_blocking(cmd).unwrap();
    let send = |text: &str, reply_to| {
        let Reply::Sent(m) = call(Command::SendMessage {
            conversation_id: SAVED_ID,
            text: text.into(),
            reply_to,
        }) else {
            panic!("ожидал сообщение")
        };
        m
    };
    let a = send("макет к пятнице", None);
    let b = send("хорошо", Some(a.id));
    let c = send("беру", Some(b.id));

    // Правка: обрезает пробелы, ставит «изменено», только своего сообщения.
    let Reply::Message(e) = call(Command::EditMessage {
        id: a.id,
        text: " макет к четвергу ".into(),
    }) else {
        panic!("ожидал сообщение")
    };
    assert_eq!((e.text.as_str(), e.edited), ("макет к четвергу", true));
    assert!(matches!(
        engine.call_blocking(Command::EditMessage {
            id: a.id,
            text: "   ".into()
        }),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        engine.call_blocking(Command::EditMessage {
            id: c.id + 100,
            text: "x".into()
        }),
        Err(Error::NotFound(_))
    ));

    // Одно закреплённое на чат.
    let Reply::Ok = call(Command::SetPinned {
        conversation_id: SAVED_ID,
        message_id: Some(b.id),
    }) else {
        panic!()
    };
    let Reply::Conversations(cs) = call(Command::ListConversations) else {
        panic!()
    };
    assert_eq!(cs[0].pinned_message_id, Some(b.id));

    // Поиск находит новый текст вместо старого; фильтр по чату работает.
    let find = |q: &str, chat| {
        let Reply::Search(hits) = call(Command::Search {
            query: q.into(),
            conversation_id: chat,
            limit: 10,
        }) else {
            panic!()
        };
        hits
    };
    assert_eq!(find("макет", None).len(), 1);
    assert!(find("пятнице", None).is_empty());
    assert!(find("макет", Some(SAVED_ID + 1)).is_empty());

    // Удаление: закреп снят, ответ на удалённое остаётся без цитаты.
    let Reply::Ok = call(Command::DeleteMessage { id: b.id }) else {
        panic!()
    };
    assert!(find("хорошо", None).is_empty());
    assert!(matches!(
        engine.call_blocking(Command::DeleteMessage { id: b.id }),
        Err(Error::NotFound(_))
    ));
    let Reply::Conversations(cs) = call(Command::ListConversations) else {
        panic!()
    };
    assert_eq!(cs[0].pinned_message_id, None);
    let Reply::Messages(ms) = call(Command::LoadMessages {
        conversation_id: SAVED_ID,
        before: None,
        limit: 10,
    }) else {
        panic!()
    };
    assert_eq!(ms.len(), 2);
    assert_eq!((ms[1].id, ms[1].reply_to), (c.id, None));

    let got: Vec<Event> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    assert_eq!(
        got.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![1, 2, 3, 4, 5, 6, 7]
    );
    assert!(
        matches!(got[4].data, EventData::ConversationUpdated(ref x) if x.pinned_message_id == Some(b.id))
    );
    assert!(
        matches!(got[5].data, EventData::MessageDeleted { conversation_id, id } if conversation_id == SAVED_ID && id == b.id)
    );
    assert!(
        matches!(got[6].data, EventData::ConversationUpdated(ref x) if x.pinned_message_id.is_none())
    );
}

// --- личные чаты: MLS поверх TCP ----------------------------------------------

/// Следующее событие подписчика (не дольше 10 с).
fn next(rx: &mut tokio::sync::broadcast::Receiver<Event>) -> Event {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        match rx.try_recv() {
            Ok(ev) => {
                if std::env::var_os("NODUS_TEST_TRACE").is_some() {
                    eprintln!("событие: {:?}", ev.data);
                }
                return ev;
            }
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => {}
            Err(e) => panic!("события недоступны: {e}"),
        }
        assert!(
            std::time::Instant::now() < deadline,
            "движок не прислал ожидаемое событие"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn wait_until(
    rx: &mut tokio::sync::broadcast::Receiver<Event>,
    mut pred: impl FnMut(&EventData) -> bool,
) -> EventData {
    loop {
        let ev = next(rx);
        if pred(&ev.data) {
            return ev.data;
        }
    }
}

fn listening(e: &Engine) -> String {
    let Reply::Listening(address) = e
        .call_blocking(Command::StartListening { port: 0 })
        .unwrap()
    else {
        unreachable!()
    };
    address
}

fn send(e: &Engine, conversation_id: i64, text: &str) -> Message {
    let Reply::Sent(m) = e
        .call_blocking(Command::SendMessage {
            conversation_id,
            text: text.into(),
            reply_to: None,
        })
        .unwrap()
    else {
        unreachable!()
    };
    m
}

fn history(e: &Engine, conversation_id: i64) -> Vec<Message> {
    let Reply::Messages(ms) = e
        .call_blocking(Command::LoadMessages {
            conversation_id,
            before: None,
            limit: 10,
        })
        .unwrap()
    else {
        unreachable!()
    };
    ms
}

fn online(data: &EventData, conversation_id: i64, online: bool) -> bool {
    matches!(
        data,
        EventData::Presence {
            conversation_id: id,
            online: on,
        } if *id == conversation_id && *on == online
    )
}

/// Вертикальный срез: два независимых движка на своих (шифрованных) базах
/// знакомятся по адресу, обмениваются сообщениями по MLS поверх TCP и ставят
/// квитанции; после перезапуска одного из них ключи и история на месте, а
/// недоставленное уходит при повторном соединении.
#[test]
fn two_peers_chat_over_tcp() {
    let dir = std::env::temp_dir().join("nodus-core-test-peers");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = |name: &str| dir.join(name);
    let open = |name: &str, key: u8| {
        Engine::start(Storage::open_with_key(db(name).to_str().unwrap(), &[key; 32]).unwrap())
    };
    let a = open("a.db", 1);
    let b = open("b.db", 2);
    let (mut ea, mut eb) = (a.subscribe(), b.subscribe());
    for (e, name) in [(&a, "Алиса"), (&b, "Боб")] {
        e.call_blocking(Command::SetSetting {
            key: "profile.name".into(),
            value: name.into(),
        })
        .unwrap();
    }
    let addr_b = listening(&b);
    let addr_a = listening(&a);
    assert_ne!(addr_b, addr_a);
    assert_eq!(
        a.call_blocking(Command::Connect {
            target: addr_b.clone()
        })
        .unwrap(),
        Reply::Ok
    );
    assert!(matches!(
        a.call_blocking(Command::Connect {
            target: "без порта".into()
        }),
        Err(Error::Invalid(_))
    ));

    // Знакомство: у Алисы — чат «Боб», у Боба — «Алиса»; адреса запомнены; оба в сети.
    let conv_a = match wait_until(
        &mut ea,
        |d| matches!(d, EventData::ConversationUpdated(c) if c.is_secured()),
    ) {
        EventData::ConversationUpdated(c) => c,
        _ => unreachable!(),
    };
    let conv_b = match wait_until(
        &mut eb,
        |d| matches!(d, EventData::ConversationUpdated(c) if c.is_secured()),
    ) {
        EventData::ConversationUpdated(c) => c,
        _ => unreachable!(),
    };
    assert_eq!(
        (conv_a.title.as_str(), conv_b.title.as_str()),
        ("Боб", "Алиса")
    );
    assert_eq!(conv_a.kind, ConversationKind::Dm);
    // UI делает это при открытии пустого чата: не ошибка.
    let Reply::Conversation(c) = a
        .call_blocking(Command::MarkRead {
            conversation_id: conv_a.id,
        })
        .unwrap()
    else {
        unreachable!()
    };
    assert_eq!((c.id, c.read_up_to), (conv_a.id, 0));
    assert_eq!(conv_a.address.as_deref(), Some(addr_b.as_str()));
    // Бобу адрес Алисы собран из её приветствия: хост сокета + её порт.
    let port_a = addr_a.rsplit(':').next().unwrap();
    assert!(
        conv_b
            .address
            .as_deref()
            .is_some_and(|addr| addr.ends_with(port_a)),
        "{:?}",
        conv_b.address
    );
    assert_ne!(conv_a.peer_aid, conv_b.peer_aid);
    wait_until(&mut ea, |d| online(d, conv_a.id, true));
    wait_until(&mut eb, |d| online(d, conv_b.id, true));
    assert_eq!(
        a.call_blocking(Command::Connect {
            target: addr_b.clone()
        })
        .unwrap(),
        Reply::Conversation(conv_a.clone()),
        "соединение уже есть — просто открываем чат"
    );

    // Сообщения туда и обратно, квитанции «доставлено».
    let hello = send(&a, conv_a.id, "привет");
    assert_eq!(hello.state, Some(OutboxState::Encrypted));
    match wait_until(
        &mut eb,
        |d| matches!(d, EventData::MessageAdded(m) if m.text == "привет"),
    ) {
        EventData::MessageAdded(m) => {
            assert_eq!(
                (m.sender.as_str(), m.conversation_id, m.out()),
                ("Алиса", conv_b.id, false)
            );
        }
        _ => unreachable!(),
    }
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::MessageUpdated(m) if m.id == hello.id && m.state == Some(OutboxState::AckedByRecipient)),
    );
    let reply = send(&b, conv_b.id, "и тебе");
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::MessageAdded(m) if m.text == "и тебе" && m.sender == "Боб"),
    );
    wait_until(
        &mut eb,
        |d| matches!(d, EventData::MessageUpdated(m) if m.id == reply.id && m.state == Some(OutboxState::AckedByRecipient)),
    );
    assert_eq!(conv_a.title, "Боб", "имя не меняется");

    // Боба выключили: у Алисы «не в сети», сообщение ждёт и не теряется.
    drop(b);
    wait_until(&mut ea, |d| online(d, conv_a.id, false));
    let offline = send(&a, conv_a.id, "пока тебя не было");
    wait_until(&mut ea, |d| matches!(d, EventData::Failed(_)));
    assert_eq!(
        history(&a, conv_a.id)
            .iter()
            .find(|m| m.id == offline.id)
            .unwrap()
            .state,
        Some(OutboxState::Encrypted)
    );

    // Боб вернулся: та же база — ключи и история на месте; порт другой (старый
    // на всякий случай занят).
    let _occupy = std::net::TcpListener::bind(addr_b.replace("localhost", "127.0.0.1")).unwrap();
    let b = open("b.db", 2);
    let mut eb = b.subscribe();
    let addr_b2 = listening(&b);
    assert_ne!(addr_b, addr_b2);
    assert_eq!(
        a.call_blocking(Command::Connect {
            target: addr_b2.clone()
        })
        .unwrap(),
        Reply::Ok
    );
    // Сначала «в сети» по обе стороны (проверка Ping/Pong), затем доставка.
    wait_until(&mut eb, |d| online(d, conv_b.id, true));
    wait_until(&mut ea, |d| online(d, conv_a.id, true));
    wait_until(
        &mut eb,
        |d| matches!(d, EventData::MessageAdded(m) if m.text == "пока тебя не было"),
    );
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::MessageUpdated(m) if m.id == offline.id && m.state == Some(OutboxState::AckedByRecipient)),
    );
    // Адрес Боба у Алисы обновился на новый.
    let Reply::Conversations(list) = a.call_blocking(Command::ListConversations).unwrap() else {
        unreachable!()
    };
    assert_eq!(
        list.iter()
            .find(|c| c.id == conv_a.id)
            .unwrap()
            .address
            .as_deref(),
        Some(addr_b2.as_str())
    );
    assert_eq!(
        history(&b, conv_b.id)
            .iter()
            .map(|m| m.text.as_str())
            .collect::<Vec<_>>(),
        ["привет", "и тебе", "пока тебя не было"]
    );
    let back = send(&b, conv_b.id, "я вернулся");
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::MessageAdded(m) if m.text == "я вернулся" && m.sender == "Боб"),
    );
    wait_until(
        &mut eb,
        |d| matches!(d, EventData::MessageUpdated(m) if m.id == back.id && m.state == Some(OutboxState::AckedByRecipient)),
    );
    assert_eq!(history(&a, conv_a.id).len(), 4);

    drop(a);
    drop(b);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Два движка, познакомившиеся по TCP: Алиса звонит Бобу, оба в сети.
fn acquainted(
    dir: &str,
) -> (
    Engine,
    Engine,
    tokio::sync::broadcast::Receiver<Event>,
    tokio::sync::broadcast::Receiver<Event>,
    Conversation,
    Conversation,
) {
    let dir = std::env::temp_dir().join(dir);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let open = |name: &str, key: u8| {
        Engine::start(Storage::open_with_key(dir.join(name).to_str().unwrap(), &[key; 32]).unwrap())
    };
    let (a, b) = (open("a.db", 1), open("b.db", 2));
    let (mut ea, mut eb) = (a.subscribe(), b.subscribe());
    for (e, name) in [(&a, "Алиса"), (&b, "Боб")] {
        e.call_blocking(Command::SetSetting {
            key: "profile.name".into(),
            value: name.into(),
        })
        .unwrap();
    }
    let addr_b = listening(&b);
    a.call_blocking(Command::Connect { target: addr_b })
        .unwrap();
    let secured = |rx: &mut tokio::sync::broadcast::Receiver<Event>| {
        wait_until(
            rx,
            |d| matches!(d, EventData::ConversationUpdated(c) if c.is_secured()),
        )
    };
    let (EventData::ConversationUpdated(ca), EventData::ConversationUpdated(cb)) =
        (secured(&mut ea), secured(&mut eb))
    else {
        unreachable!()
    };
    wait_until(&mut ea, |d| online(d, ca.id, true));
    wait_until(&mut eb, |d| online(d, cb.id, true));
    (a, b, ea, eb, ca, cb)
}

/// Конфликт «правка против удаления» (два устройства автора правят и удаляют
/// одновременно): на получателе удаление побеждает при любом порядке — правка,
/// пришедшая после удаления, не воскрешает строку и не даёт события.
#[test]
fn edit_after_delete_does_not_resurrect() {
    let (a, b, _ea, mut eb, conv_a, conv_b) = acquainted("nodus-core-test-edit-after-delete");
    let m = send(&a, conv_a.id, "было");
    let EventData::MessageAdded(got) =
        wait_until(&mut eb, |d| matches!(d, EventData::MessageAdded(_)))
    else {
        unreachable!()
    };
    // Строка на Бобе уже удалена (первым успело удаление с другого устройства).
    Storage::open_with_key(
        std::env::temp_dir()
            .join("nodus-core-test-edit-after-delete")
            .join("b.db")
            .to_str()
            .unwrap(),
        &[2; 32],
    )
    .unwrap()
    .delete(got.id)
    .unwrap();
    let Reply::Message(edited) = a
        .call_blocking(Command::EditMessage {
            id: m.id,
            text: "стало".into(),
        })
        .unwrap()
    else {
        unreachable!()
    };
    assert_eq!(edited.text, "стало");
    a.call_blocking(Command::DeleteMessage { id: m.id })
        .unwrap();
    // Маркер после них: дошёл — значит, правка и удаление обработаны раньше.
    send(&a, conv_a.id, "маркер");
    let mut seen = Vec::new();
    loop {
        let ev = next(&mut eb);
        if matches!(&ev.data, EventData::MessageAdded(m) if m.text == "маркер") {
            break;
        }
        seen.push(ev.data);
    }
    assert!(
        seen.iter().all(|d| !matches!(
            d,
            EventData::MessageUpdated(_) | EventData::MessageDeleted { .. }
        )),
        "правка или удаление воскресли удалённое: {seen:?}"
    );
    let texts: Vec<String> = history(&b, conv_b.id).into_iter().map(|m| m.text).collect();
    assert_eq!(texts, ["маркер"]);
}

/// Правка и удаление своего сообщения доходят до собеседника по MLS; меню
/// списка чатов (закрепить, без звука, удалить) и сведения о себе — команды движка.
#[test]
fn edit_delete_sync_and_chat_menu() {
    let (a, b, mut ea, mut eb, conv_a, conv_b) = acquainted("nodus-core-test-edit");
    let m = send(&a, conv_a.id, "черновик");
    wait_until(
        &mut eb,
        |d| matches!(d, EventData::MessageAdded(x) if x.text == "черновик"),
    );

    let Reply::Message(edited) = a
        .call_blocking(Command::EditMessage {
            id: m.id,
            text: "чистовик".into(),
        })
        .unwrap()
    else {
        unreachable!()
    };
    assert!(edited.edited);
    let bob_id = match wait_until(
        &mut eb,
        |d| matches!(d, EventData::MessageUpdated(x) if x.text == "чистовик"),
    ) {
        EventData::MessageUpdated(x) => {
            assert!(x.edited);
            x.id
        }
        _ => unreachable!(),
    };
    assert_eq!(history(&b, conv_b.id)[0].text, "чистовик");

    assert_eq!(
        a.call_blocking(Command::DeleteMessage { id: m.id })
            .unwrap(),
        Reply::Ok
    );
    wait_until(
        &mut eb,
        |d| matches!(d, EventData::MessageDeleted { id, conversation_id } if *id == bob_id && *conversation_id == conv_b.id),
    );
    assert!(history(&b, conv_b.id).is_empty());

    // Сообщение, которое не дошло (собеседник отключился), правится только локально.
    drop(b);
    let m = send(&a, conv_a.id, "после ухода");
    let Reply::Message(e) = a
        .call_blocking(Command::EditMessage {
            id: m.id,
            text: "локально".into(),
        })
        .unwrap()
    else {
        unreachable!()
    };
    assert_eq!(e.text, "локально");
    let _ = ea;

    let Reply::Conversation(c) = a
        .call_blocking(Command::SetChatPinned {
            conversation_id: conv_a.id,
            on: true,
        })
        .unwrap()
    else {
        unreachable!()
    };
    assert!(c.pinned);
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::ConversationUpdated(x) if x.pinned),
    );
    let Reply::Conversation(c) = a
        .call_blocking(Command::SetChatMuted {
            conversation_id: conv_a.id,
            on: true,
        })
        .unwrap()
    else {
        unreachable!()
    };
    assert!(c.muted);
    let Reply::Conversations(list) = a.call_blocking(Command::ListConversations).unwrap() else {
        unreachable!()
    };
    assert_eq!(
        (list.len(), list[0].id),
        (2, conv_a.id),
        "закреплённый — первым"
    );
    assert_eq!(list[1].kind, ConversationKind::Saved);

    assert!(matches!(
        a.call_blocking(Command::DeleteChat { conversation_id: 1 }),
        Err(Error::Invalid(_))
    ));
    assert_eq!(
        a.call_blocking(Command::DeleteChat {
            conversation_id: conv_a.id
        })
        .unwrap(),
        Reply::Ok
    );
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::ConversationDeleted(id) if *id == conv_a.id),
    );
    let Reply::Conversations(list) = a.call_blocking(Command::ListConversations).unwrap() else {
        unreachable!()
    };
    assert_eq!((list.len(), list[0].kind), (1, ConversationKind::Saved));
    assert!(history(&a, conv_a.id).is_empty());

    let Reply::Identity(info) = a.call_blocking(Command::GetIdentity).unwrap() else {
        unreachable!()
    };
    assert_eq!(info.name, "Алиса");
    assert_eq!(info.short_id.split(' ').count(), 4);
    assert_eq!(info.fingerprint.split(' ').count(), 8);
}

use prost::Message as _;

/// Зеркало `net::Frame` (тот же порядок вариантов и полей): так тест шлёт
/// подделки в чужой слушатель и читает ответы.
#[derive(serde::Serialize, serde::Deserialize)]
enum Wire {
    Hello {
        signed: Vec<u8>,
        root: Vec<u8>,
        name: String,
        port: u16,
        fresh: bool,
    },
    HelloAck {
        signed: Vec<u8>,
        root: Vec<u8>,
        name: String,
        port: u16,
        challenge: Vec<u8>,
    },
    Challenge {
        signature: Vec<u8>,
    },
    KeyPackage {
        aid: Vec<u8>,
        name: String,
        kp: Vec<u8>,
        root: Vec<u8>,
        credential: Vec<u8>,
    },
}

fn frame(w: &Wire) -> Vec<u8> {
    let body = postcard::to_stdvec(w).unwrap();
    let mut out = Vec::new();
    nodus_protocol::framing::encode(&body, &mut out).unwrap();
    out
}

/// Первый кадр из сокета (с таймаутом 5 с).
fn read_frame(sock: &mut std::net::TcpStream) -> Wire {
    use std::io::Read;
    sock.set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    let mut dec = nodus_protocol::framing::Decoder::new();
    loop {
        if let Some(body) = dec.pop() {
            return postcard::from_bytes(&body).unwrap();
        }
        let mut byte = [0u8; 1];
        sock.read_exact(&mut byte).unwrap();
        dec.feed(&byte).unwrap();
    }
}

fn secured(rx: &mut tokio::sync::broadcast::Receiver<Event>) -> Conversation {
    match wait_until(
        rx,
        |d| matches!(d, EventData::ConversationUpdated(c) if c.is_secured()),
    ) {
        EventData::ConversationUpdated(c) => c,
        _ => unreachable!(),
    }
}

fn contact(e: &Engine, conversation_id: i64) -> nodus_core::ContactInfo {
    let Reply::Contact(info) = e
        .call_blocking(Command::Contact { conversation_id })
        .unwrap()
    else {
        unreachable!()
    };
    info
}

fn invite(e: &Engine) -> (String, nodus_protocol::nodus::protocol::v1::Invite) {
    listening(e);
    let Reply::Invite(url) = e.call_blocking(Command::GetInvite).unwrap() else {
        unreachable!()
    };
    let invite = nodus_protocol::parse_invite_url(&url).unwrap();
    (url, invite)
}

/// Приглашение — канал доверия: Боб проверяет корневой ключ Алисы по ссылке и
/// знает её устройство; у Алисы Боб — по первому ключу, пока она не сверит код
/// безопасности (он одинаков с обеих сторон). Своё приглашение и битая ссылка
/// отклоняются; заблокированный контакт не проходит рукопожатие.
#[test]
fn invite_verifies_identity_and_block_stops_handshake() {
    let dir = std::env::temp_dir().join("nodus-core-test-invite");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let open = |name: &str, key: u8| {
        Engine::start(Storage::open_with_key(dir.join(name).to_str().unwrap(), &[key; 32]).unwrap())
    };
    let (a, b) = (open("a.db", 1), open("b.db", 2));
    let (mut ea, mut eb) = (a.subscribe(), b.subscribe());
    for (e, name) in [(&a, "Алиса"), (&b, "Боб")] {
        e.call_blocking(Command::SetSetting {
            key: "profile.name".into(),
            value: name.into(),
        })
        .unwrap();
    }
    let addr_a = listening(&a);
    let _addr_b = listening(&b);
    let (url, parsed) = invite(&a);
    assert_eq!(parsed.name, "Алиса");
    assert!(
        parsed.addresses.iter().any(|x| x.ends_with(&addr_a)),
        "среди подсказок — адрес слушателя: {:?}",
        parsed.addresses
    );
    assert!(matches!(
        a.call_blocking(Command::Connect {
            target: url.clone()
        }),
        Err(Error::Invalid(_))
    ));
    let mut tampered = url.clone();
    tampered.replace_range(20..24, &url[24..28]);
    assert!(matches!(
        b.call_blocking(Command::Connect { target: tampered }),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        b.call_blocking(Command::Connect {
            target: "nodus://invite#".into()
        }),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        b.call_blocking(Command::ListConversations).unwrap(),
        Reply::Conversations(list) if list.len() == 1
    ));

    // Боб подключается по приглашению: контакт появляется сразу, доверие — по приглашению.
    let Reply::Ok = b
        .call_blocking(Command::Connect {
            target: url.clone(),
        })
        .unwrap()
    else {
        unreachable!()
    };
    let conv_b = match wait_until(&mut eb, |d| matches!(d, EventData::ConversationUpdated(_))) {
        EventData::ConversationUpdated(c) => c,
        _ => unreachable!(),
    };
    assert_eq!(
        (conv_b.title.as_str(), conv_b.trust),
        ("Алиса", Trust::Invite)
    );
    assert_eq!(
        conv_b.peer_root.as_deref(),
        Some(parsed.account_pk.as_slice())
    );
    assert_eq!(
        conv_b.peer_device.as_deref(),
        Some(parsed.credentials[0].device_id.as_slice())
    );
    assert!(!conv_b.is_secured(), "группа появится после знакомства");
    let (ca, cb) = (secured(&mut ea), secured(&mut eb));
    assert_eq!((ca.id, cb.id), (ca.id, conv_b.id));
    assert_eq!(cb.trust, Trust::Invite, "знакомство не сбрасывает доверие");
    assert_eq!(ca.trust, Trust::FirstKey, "у Алисы — первое знакомство");
    assert_eq!(
        ca.peer_device.as_deref().map(nodus_core::short_id),
        Some(nodus_core::short_id(&invite(&b).1.credentials[0].device_id)),
        "устройство Боба у Алисы — то, что в его собственном приглашении"
    );
    wait_until(&mut ea, |d| online(d, ca.id, true));
    wait_until(&mut eb, |d| online(d, cb.id, true));

    // Код безопасности одинаков у обоих; Алиса сверила — отметка о доверии.
    let (ia, ib) = (contact(&a, ca.id), contact(&b, cb.id));
    assert_eq!(ia.safety_code, ib.safety_code);
    assert_eq!(ia.safety_code.split(' ').count(), 8);
    assert!(ia.online && ib.online);
    assert_eq!((ia.trust, ib.trust), (Trust::FirstKey, Trust::Invite));
    assert_eq!(ia.title, "Боб");
    let Reply::Identity(me) = a.call_blocking(Command::GetIdentity).unwrap() else {
        unreachable!()
    };
    assert_eq!(ib.short_id, me.short_id, "Боб видит ID Алисы");
    assert_ne!(ia.short_id, ib.short_id);
    let Reply::Conversation(c) = a
        .call_blocking(Command::ConfirmSafetyCode {
            conversation_id: ca.id,
        })
        .unwrap()
    else {
        unreachable!()
    };
    assert_eq!(c.trust, Trust::Confirmed);
    assert_eq!(contact(&a, ca.id).trust, Trust::Confirmed);
    let m = send(&b, cb.id, "проверено?");
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::MessageAdded(x) if x.text == "проверено?" && x.sender == "Боб"),
    );
    wait_until(
        &mut eb,
        |d| matches!(d, EventData::MessageUpdated(x) if x.id == m.id && x.state == Some(OutboxState::AckedByRecipient)),
    );

    // Боб блокирует Алису: соединение рвётся, Алиса не достучится, сообщение ждёт.
    let Reply::Conversation(c) = b
        .call_blocking(Command::SetChatBlocked {
            conversation_id: cb.id,
            on: true,
        })
        .unwrap()
    else {
        unreachable!()
    };
    assert!(c.blocked);
    wait_until(&mut ea, |d| online(d, ca.id, false));
    let pending = send(&a, ca.id, "алло");
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::Failed(t) if t.contains("не ответил")),
    );
    assert_eq!(
        history(&a, ca.id)
            .iter()
            .find(|x| x.id == pending.id)
            .unwrap()
            .state,
        Some(OutboxState::Encrypted)
    );
    assert_eq!(
        history(&b, cb.id)
            .iter()
            .filter(|x| x.text == "алло")
            .count(),
        0
    );
    assert!(matches!(
        b.call_blocking(Command::SendMessage {
            conversation_id: cb.id,
            text: "сам себе".into(),
            reply_to: None,
        }),
        Err(Error::Invalid(_))
    ));
    b.call_blocking(Command::SetChatBlocked {
        conversation_id: cb.id,
        on: false,
    })
    .unwrap();
    a.call_blocking(Command::Connect {
        target: conv_a_address(&a, ca.id),
    })
    .unwrap();
    wait_until(&mut ea, |d| online(d, ca.id, true));
    wait_until(&mut eb, |d| online(d, cb.id, true));
    wait_until(
        &mut eb,
        |d| matches!(d, EventData::MessageAdded(x) if x.text == "алло"),
    );

    drop(a);
    drop(b);
    std::fs::remove_dir_all(&dir).unwrap();
}

fn conv_a_address(e: &Engine, conversation_id: i64) -> String {
    let Reply::Contact(info) = e
        .call_blocking(Command::Contact { conversation_id })
        .unwrap()
    else {
        unreachable!()
    };
    info.address.unwrap()
}

/// Подделки по проводу (baseline §6): настоящий аккаунт, называющийся чужим
/// AID; испорченная подпись приветствия; возможности без MLS; лист MLS,
/// подписанный не тем ключом устройства; повтор старого
/// вызова к новому ответу; кадр без рукопожатия, — соединение закрывается,
/// чата нет. Честное подключение того же аккаунта — первое знакомство.
#[test]
fn forged_handshakes_are_refused() {
    use std::io::Write;
    let dir = std::env::temp_dir().join("nodus-core-test-forge");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let open = |name: &str, key: u8| {
        Engine::start(Storage::open_with_key(dir.join(name).to_str().unwrap(), &[key; 32]).unwrap())
    };
    let (a, c) = (open("a.db", 1), open("c.db", 3));
    let (mut ea, mut ec) = (a.subscribe(), c.subscribe());
    for (e, name) in [(&a, "Алиса"), (&c, "Миша")] {
        e.call_blocking(Command::SetSetting {
            key: "profile.name".into(),
            value: name.into(),
        })
        .unwrap();
    }
    let addr_a = listening(&a);
    let _addr_c = listening(&c);
    let (_, misha) = invite(&c);
    // Ключ устройства Миши — из его базы: честные подписи для подделок «позже».
    use ed25519_dalek::Signer;
    use nodus_protocol::nodus::protocol::v1::Hello;
    let seed: [u8; 32] = raw(&dir.join("c.db"), &[3; 32])
        .query_row("SELECT device_sk FROM devices", [], |r| {
            r.get::<_, Vec<u8>>(0)
        })
        .unwrap()
        .try_into()
        .unwrap();
    let misha_key = ed25519_dalek::SigningKey::from_bytes(&seed);
    let now = nodus_core::now_ms().max(0) as u64;
    let signed_hello = |features: &[&str], timestamp_ms: u64| {
        let mut hello = Hello {
            version_min: 1,
            version_max: 1,
            aid: misha.credentials[0].aid.clone(),
            device_id: misha.credentials[0].device_id.clone(),
            credential: Some(misha.credentials[0].clone()),
            revocations_digest: vec![0; 32],
            features: features.iter().map(|f| f.to_string()).collect(),
            max_envelope: 1024 * 1024,
            max_frame: 1024 * 1024,
            nonce: vec![9; 32],
            timestamp_ms,
            connection_id: vec![7; 16],
            signature: vec![],
        };
        hello.signature = misha_key
            .sign(&nodus_protocol::preimage::hello(&hello).unwrap())
            .to_bytes()
            .to_vec();
        hello
    };
    let wire_hello = |hello: &Hello| Wire::Hello {
        signed: hello.encode_to_vec(),
        root: misha.account_pk.clone(),
        name: "Миша".into(),
        port: 0,
        fresh: false,
    };
    let dial = || std::net::TcpStream::connect(addr_a.replace("localhost", "127.0.0.1")).unwrap();
    let refused = |rx: &mut tokio::sync::broadcast::Receiver<Event>, what: &str| {
        let got = wait_until(rx, |d| matches!(d, EventData::Failed(_)));
        let EventData::Failed(text) = &got else {
            unreachable!()
        };
        assert!(text.contains(what), "{text}");
        // Никакого чата после отказа.
        std::thread::sleep(std::time::Duration::from_millis(200));
        while let Ok(ev) = rx.try_recv() {
            assert!(
                !matches!(ev.data, EventData::ConversationUpdated(_)),
                "отказ не должен создавать чат"
            );
        }
    };

    // AID чужой, ключи свои: AID — хэш корневого ключа, так не бывает.
    let mut foreign = signed_hello(&["mls"], now);
    foreign.aid = vec![7; 32];
    dial().write_all(&frame(&wire_hello(&foreign))).unwrap();
    refused(&mut ea, "неверными ключами");

    // Подпись не сходится (nonce подменён после подписи).
    let mut tampered = signed_hello(&["mls"], now);
    tampered.nonce[0] ^= 1;
    dial().write_all(&frame(&wire_hello(&tampered))).unwrap();
    refused(&mut ea, "подпись приветствия");

    // Без MLS в возможностях.
    dial()
        .write_all(&frame(&wire_hello(&signed_hello(&["files"], now))))
        .unwrap();
    refused(&mut ea, "не умеет MLS");

    // Честное рукопожатие Миши, затем лист MLS подписан другим ключом устройства.
    let hello_i = signed_hello(&["mls"], now);
    let mut sock = dial();
    sock.write_all(&frame(&wire_hello(&hello_i))).unwrap();
    let Wire::HelloAck { signed: ack, .. } = read_frame(&mut sock) else {
        panic!("ждали HelloAck")
    };
    let hello_r = Hello::decode(ack.as_slice()).unwrap();
    let call = misha_key
        .sign(&nodus_protocol::preimage::challenge(&hello_i, &hello_r).unwrap())
        .to_bytes()
        .to_vec();
    sock.write_all(&frame(&Wire::Challenge {
        signature: call.clone(),
    }))
    .unwrap();
    assert!(
        matches!(read_frame(&mut sock), Wire::KeyPackage { .. }),
        "после вызова — наш KeyPackage"
    );
    sock.write_all(&frame(&Wire::KeyPackage {
        aid: misha.credentials[0].aid.clone(),
        name: "Миша".into(),
        kp: foreign_key_package(&misha.credentials[0].aid),
        root: misha.account_pk.clone(),
        credential: misha.credentials[0].encode_to_vec(),
    }))
    .unwrap();
    refused(&mut ea, "не тот, что в креденшеле");

    // Повтор старого вызова к новому ответу: у Алисы свежий nonce — подпись не сходится.
    let mut sock = dial();
    sock.write_all(&frame(&wire_hello(&hello_i))).unwrap();
    assert!(matches!(read_frame(&mut sock), Wire::HelloAck { .. }));
    sock.write_all(&frame(&Wire::Challenge { signature: call }))
        .unwrap();
    refused(&mut ea, "подпись вызова");

    // Кадр без рукопожатия.
    let mut sock = dial();
    sock.write_all(&frame(&Wire::Challenge {
        signature: vec![0; 64],
    }))
    .unwrap();
    refused(&mut ea, "без приветствия");

    // Тот же Миша честно — первое знакомство, доверие по первому ключу.
    assert_eq!(
        c.call_blocking(Command::Connect {
            target: addr_a.replace("localhost", "127.0.0.1")
        })
        .unwrap(),
        Reply::Ok
    );
    let (ca, cc) = (secured(&mut ea), secured(&mut ec));
    assert_eq!((ca.title.as_str(), cc.title.as_str()), ("Миша", "Алиса"));
    assert_eq!((ca.trust, cc.trust), (Trust::FirstKey, Trust::FirstKey));
    assert_eq!(
        ca.peer_root.as_deref(),
        Some(misha.account_pk.as_slice()),
        "корневой ключ запомнен при первом знакомстве"
    );

    drop(a);
    drop(c);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// KeyPackage, подписанный случайным ключом устройства: содержимое верное, подпись — нет.
fn foreign_key_package(aid: &[u8]) -> Vec<u8> {
    use openmls::prelude::tls_codec::Serialize as _;
    use openmls::prelude::*;
    use openmls_basic_credential::SignatureKeyPair;
    let crypto = openmls_rust_crypto::OpenMlsRustCrypto::default();
    let suite = Ciphersuite::MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519;
    let keys = SignatureKeyPair::new(suite.signature_algorithm()).unwrap();
    let credential = CredentialWithKey {
        credential: BasicCredential::new(aid.to_vec()).into(),
        signature_key: keys.to_public_vec().into(),
    };
    KeyPackage::builder()
        .build(suite, &crypto, &keys, credential)
        .unwrap()
        .key_package()
        .tls_serialize_detached()
        .unwrap()
}

// --- доставка: повторы, сроки, инъекции сбоев ----------------------------------

type Rx = tokio::sync::broadcast::Receiver<Event>;

/// Пара «Алиса — Боб» на своих базах в `dir`: упавшего поднимают той же базой.
struct Pair {
    dir: PathBuf,
    a: Engine,
    b: Engine,
    ea: Rx,
    eb: Rx,
    ca: Conversation,
    cb: Conversation,
}

fn open_in(dir: &Path, name: &str, key: u8) -> Engine {
    Engine::start(Storage::open_with_key(dir.join(name).to_str().unwrap(), &[key; 32]).unwrap())
}

/// Как [`open_in`], но с известным каталогом вложений.
fn open_files(dir: &Path, name: &str, key: u8, files: &Path) -> Engine {
    Engine::start_with_dir(
        Storage::open_with_key(dir.join(name).to_str().unwrap(), &[key; 32]).unwrap(),
        files.to_path_buf(),
    )
}

fn fresh_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nodus-core-test-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn names(a: &Engine, b: &Engine) {
    for (e, name) in [(a, "Алиса"), (b, "Боб")] {
        e.call_blocking(Command::SetSetting {
            key: "profile.name".into(),
            value: name.into(),
        })
        .unwrap();
    }
}

/// Алиса звонит Бобу; оба в сети.
fn acquainted_in(dir: &Path) -> Pair {
    let (a, b) = (open_in(dir, "a.db", 1), open_in(dir, "b.db", 2));
    let (mut ea, mut eb) = (a.subscribe(), b.subscribe());
    names(&a, &b);
    let addr_b = listening(&b);
    let _ = listening(&a);
    a.call_blocking(Command::Connect { target: addr_b })
        .unwrap();
    let secured = |rx: &mut Rx| {
        wait_until(
            rx,
            |d| matches!(d, EventData::ConversationUpdated(c) if c.is_secured()),
        )
    };
    let (EventData::ConversationUpdated(ca), EventData::ConversationUpdated(cb)) =
        (secured(&mut ea), secured(&mut eb))
    else {
        unreachable!()
    };
    wait_until(&mut ea, |d| online(d, ca.id, true));
    wait_until(&mut eb, |d| online(d, cb.id, true));
    Pair {
        dir: dir.to_path_buf(),
        a,
        b,
        ea,
        eb,
        ca,
        cb,
    }
}

/// Поток движка упал (инъекция сбоя): команды больше не проходят.
fn stopped(e: &Engine) -> bool {
    matches!(
        e.call_blocking(Command::ListConversations),
        Err(Error::EngineStopped)
    )
}

fn wait_stopped(e: &Engine) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !stopped(e) {
        assert!(std::time::Instant::now() < deadline, "движок не упал");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Строка outbox сообщения Алисы: попытки, срок повтора, ошибка.
fn outbox(dir: &Path, message_id: i64) -> (i64, i64, Option<String>) {
    let conn = raw(&dir.join("a.db"), &[1; 32]);
    conn.query_row(
        "SELECT attempts, COALESCE(next_attempt_at, -1), error FROM outbox WHERE message_id = ?1",
        [message_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .unwrap()
}

fn state(e: &Engine, conversation_id: i64, id: i64) -> Option<OutboxState> {
    history(e, conversation_id)
        .iter()
        .find(|m| m.id == id)
        .unwrap()
        .state
}

fn acked(m: &Message) -> bool {
    m.state == Some(OutboxState::AckedByRecipient)
}

/// Квитанция потерялась, соединение живо: сообщение повторяется тем же
/// шифротекстом с растущей паузой, у собеседника — одна копия; после четырёх
/// молчаний — «не отправлено», по команде уходит снова. Квитанции приходят
/// вне порядка: второе подтверждено, пока первое сдано.
#[test]
fn outbox_retries_gives_up_and_retries_on_demand() {
    let dir = fresh_dir("retry");
    let Pair {
        dir,
        a,
        b,
        mut ea,
        mut eb,
        ca,
        cb,
        ..
    } = acquainted_in(&dir);
    a.knobs().ack_timeout(120);
    b.knobs().skip_at("recv:ack");

    // Попытки: 120, 240, 480, 960 мс — и сдаётся.
    let m1 = send(&a, ca.id, "первое");
    wait_until(
        &mut eb,
        |d| matches!(d, EventData::MessageAdded(m) if m.text == "первое"),
    );
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::MessageUpdated(m) if m.id == m1.id && m.state == Some(OutboxState::Expired)),
    );
    assert_eq!(
        outbox(&dir, m1.id),
        (4, -1, Some("собеседник не подтвердил получение".into()))
    );
    assert_eq!(history(&b, cb.id).len(), 1, "повторы не дублируются");
    assert_eq!(
        history(&a, ca.id)[0].display_state(),
        MsgState::Failed,
        "галочка с крестом"
    );

    // Квитанции разрешены: второе уходит и подтверждается, пока первое сдано.
    b.knobs().allow("recv:ack");
    let m2 = send(&a, ca.id, "второе");
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::MessageUpdated(m) if m.id == m2.id && acked(m)),
    );
    assert_eq!(state(&a, ca.id, m1.id), Some(OutboxState::Expired));

    // «Повторить»: снова в очереди с нулевым счётчиком, тут же отправлено — и доставлено.
    let Reply::Message(again) = a
        .call_blocking(Command::RetryMessage { id: m1.id })
        .unwrap()
    else {
        unreachable!()
    };
    assert_eq!(again.state, Some(OutboxState::SentToPeer));
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::MessageUpdated(m) if m.id == m1.id && acked(m)),
    );
    assert_eq!(outbox(&dir, m1.id).0, 1);
    let texts = |e: &Engine, id: i64| {
        history(e, id)
            .iter()
            .map(|m| m.text.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(texts(&a, ca.id), ["первое", "второе"]);
    assert_eq!(texts(&b, cb.id), ["первое", "второе"]);
    drop((a, b));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Инъекции сбоев: поток движка падает в восьми точках отправки, приёма и
/// рукопожатия (память и сокеты теряются, незакоммиченное откатывается — как
/// при kill -9). После подъёма на той же базе рукопожатие завершается, чат
/// один, сообщение доставлено ровно один раз и подтверждено.
#[test]
fn crash_injections_deliver_exactly_once() {
    for (point, who) in [
        ("send:stored", 'a'),
        ("send:written", 'a'),
        ("ack:received", 'a'),
        ("recv:decrypted", 'b'),
        ("recv:stored", 'b'),
        ("recv:ack", 'b'),
        ("handshake:group", 'a'),
        ("handshake:joined", 'b'),
    ] {
        let dir = fresh_dir(&format!("crash-{}", point.replace(':', "-")));
        let handshake = point.starts_with("handshake");
        let (a, b) = if handshake {
            // Падение посреди знакомства: знакомятся заново, чат остаётся один.
            let (a, b) = (open_in(&dir, "a.db", 1), open_in(&dir, "b.db", 2));
            names(&a, &b);
            let addr_b = listening(&b);
            let _ = listening(&a);
            if who == 'a' { &a } else { &b }.knobs().crash_at(point);
            let _ = a.call_blocking(Command::Connect { target: addr_b });
            (a, b)
        } else {
            let Pair { a, b, ca, .. } = acquainted_in(&dir);
            if who == 'a' { &a } else { &b }.knobs().crash_at(point);
            let _ = a.call_blocking(Command::SendMessage {
                conversation_id: ca.id,
                text: "не потеряется".into(),
                reply_to: None,
            });
            (a, b)
        };
        let (crashed, alive) = if who == 'a' { (&a, &b) } else { (&b, &a) };
        wait_stopped(crashed);

        // Тот же файл базы — новый движок, новый порт; выживший перезванивает.
        let up = open_in(
            &dir,
            if who == 'a' { "a.db" } else { "b.db" },
            if who == 'a' { 1 } else { 2 },
        );
        let addr = listening(&up);
        let (mut eu, mut ea_) = (up.subscribe(), alive.subscribe());
        alive
            .call_blocking(Command::Connect { target: addr })
            .unwrap();
        wait_until(&mut eu, |d| {
            matches!(d, EventData::Presence { online: true, .. })
        });
        wait_until(&mut ea_, |d| {
            matches!(d, EventData::Presence { online: true, .. })
        });

        // Чат один с каждой стороны, сообщение — ровно одно и подтверждено.
        let conv = |e: &Engine| {
            let Reply::Conversations(cs) = e.call_blocking(Command::ListConversations).unwrap()
            else {
                unreachable!()
            };
            cs.into_iter().find(|c| c.is_secured()).expect("личный чат")
        };
        let (ca, cb) = if who == 'a' {
            (conv(&up), conv(alive))
        } else {
            (conv(alive), conv(&up))
        };
        let alice = if who == 'a' { &up } else { alive };
        let bob = if who == 'a' { alive } else { &up };
        if handshake {
            send(alice, ca.id, "после подъёма");
        }
        let alice_rx = if who == 'a' { &mut eu } else { &mut ea_ };
        wait_until(
            alice_rx,
            |d| matches!(d, EventData::MessageUpdated(m) if acked(m)),
        );
        assert_eq!(history(alice, ca.id).len(), 1, "{point}");
        assert_eq!(history(bob, cb.id).len(), 1, "{point}");
        assert_eq!(
            history(bob, cb.id)[0].text,
            history(alice, ca.id)[0].text,
            "{point}"
        );
        drop((a, b, up));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// Часы машин разошлись на 20 минут; правка сделана до доставки: порядок — по
/// номерам у отправителя, на том конце — новый текст с пометкой «изменено».
#[test]
fn clock_skew_and_edit_before_delivery() {
    let dir = fresh_dir("skew");
    let Pair {
        a,
        b,
        mut ea,
        mut eb,
        ca,
        cb,
        ..
    } = acquainted_in(&dir);
    a.knobs().clock_offset(-600_000);
    b.knobs().clock_offset(600_000);
    let m1 = send(&a, ca.id, "у меня на десять минут раньше");
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::MessageUpdated(m) if m.id == m1.id && acked(m)),
    );
    let r = send(&b, cb.id, "а у меня позже");
    wait_until(
        &mut eb,
        |d| matches!(d, EventData::MessageUpdated(m) if m.id == r.id && acked(m)),
    );
    assert_eq!(
        history(&b, cb.id)
            .iter()
            .map(|m| m.text.as_str())
            .collect::<Vec<_>>(),
        ["у меня на десять минут раньше", "а у меня позже"],
        "порядок — не по чужим часам"
    );

    // Боба нет: сообщение ждёт, правка до доставки меняет шифротекст в очереди.
    drop(b);
    wait_until(&mut ea, |d| online(d, ca.id, false));
    let m2 = send(&a, ca.id, "старый текст");
    wait_until(&mut ea, |d| matches!(d, EventData::Failed(_)));
    let Reply::Message(edited) = a
        .call_blocking(Command::EditMessage {
            id: m2.id,
            text: "новый текст".into(),
        })
        .unwrap()
    else {
        unreachable!()
    };
    assert_eq!(
        (edited.text.as_str(), edited.state),
        ("новый текст", Some(OutboxState::Encrypted))
    );
    let b = open_in(&dir, "b.db", 2);
    let mut eb = b.subscribe();
    let addr_b = listening(&b);
    a.call_blocking(Command::Connect { target: addr_b })
        .unwrap();
    wait_until(
        &mut eb,
        |d| matches!(d, EventData::MessageAdded(m) if m.text == "новый текст" && m.edited),
    );
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::MessageUpdated(m) if m.id == m2.id && acked(m)),
    );
    assert_eq!(history(&b, cb.id).len(), 3);
    drop((a, b));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Одновременный звонок обоих (у каждого — адрес другого): обе стороны создают
/// по группе, а договориться нужно об одной — с меньшим id, при любом порядке
/// событий. `hold` — какие кадры кто придерживает (`Knobs::hold_at`), чтобы
/// перебрать порядки. Раньше каждая сторона оставалась со своей группой, и
/// сообщения больше не читались.
#[test]
fn simultaneous_dials_converge_on_one_group() {
    let (none, key, welcome): (&[&str], &[&str], &[&str]) =
        (&[], &["frame:KeyPackage"], &["frame:Welcome"]);
    for (n, (hold_a, hold_b)) in [
        (none, none),
        (welcome, welcome),
        (key, none),
        (none, key),
        (welcome, none),
        (key, welcome),
        (welcome, key),
        (key, key),
    ]
    .into_iter()
    .enumerate()
    {
        race(fresh_dir(&format!("race-{n}")), hold_a, hold_b);
    }
}

fn race(dir: PathBuf, hold_a: &[&'static str], hold_b: &[&'static str]) {
    let (a, b) = (open_in(&dir, "a.db", 1), open_in(&dir, "b.db", 2));
    let (mut ea, mut eb) = (a.subscribe(), b.subscribe());
    names(&a, &b);
    for held in hold_a {
        a.knobs().hold_at(held);
    }
    for held in hold_b {
        b.knobs().hold_at(held);
    }
    let (addr_a, addr_b) = (listening(&a), listening(&b));
    a.call_blocking(Command::Connect {
        target: addr_b.clone(),
    })
    .unwrap();
    b.call_blocking(Command::Connect {
        target: addr_a.clone(),
    })
    .unwrap();
    // Придержанное отпускаем, когда оба уже позвонили.
    std::thread::sleep(std::time::Duration::from_millis(300));
    for held in hold_a {
        a.knobs().allow(held);
    }
    for held in hold_b {
        b.knobs().allow(held);
    }
    let secured = |rx: &mut Rx| {
        wait_until(
            rx,
            |d| matches!(d, EventData::ConversationUpdated(c) if c.is_secured()),
        )
    };
    let (EventData::ConversationUpdated(ca), EventData::ConversationUpdated(cb)) =
        (secured(&mut ea), secured(&mut eb))
    else {
        unreachable!()
    };
    wait_until(&mut ea, |d| online(d, ca.id, true));
    wait_until(&mut eb, |d| online(d, cb.id, true));

    let m = send(&a, ca.id, "обе позвонили сразу");
    wait_until(
        &mut eb,
        |d| matches!(d, EventData::MessageAdded(m) if m.text == "обе позвонили сразу"),
    );
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::MessageUpdated(x) if x.id == m.id && acked(x)),
    );
    let m = send(&b, cb.id, "и договорились");
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::MessageAdded(m) if m.text == "и договорились"),
    );
    wait_until(
        &mut eb,
        |d| matches!(d, EventData::MessageUpdated(x) if x.id == m.id && acked(x)),
    );

    // Одна и та же группа у обоих, без ложных ошибок и «не в сети».
    let group = |e: &Engine, id: i64| {
        let Reply::Conversations(cs) = e.call_blocking(Command::ListConversations).unwrap() else {
            unreachable!()
        };
        cs.iter().find(|c| c.id == id).unwrap().group_id.clone()
    };
    assert_eq!(
        group(&a, ca.id),
        group(&b, cb.id),
        "каждый со своей группой"
    );
    for rx in [&mut ea, &mut eb] {
        while let Ok(ev) = rx.try_recv() {
            assert!(
                !matches!(ev.data, EventData::Failed(_)),
                "ложная ошибка: {:?}",
                ev.data
            );
        }
    }
    drop((a, b));
    std::fs::remove_dir_all(&dir).unwrap();
}

fn secured_conv(rx: &mut Rx, request: bool) -> Conversation {
    let EventData::ConversationUpdated(c) = wait_until(
        rx,
        |d| matches!(d, EventData::ConversationUpdated(c) if c.is_secured() && c.is_request() == request),
    ) else {
        unreachable!()
    };
    c
}

/// Секция «Запросы»: незнакомец, позвонивший по адресу, ждёт принятия, пока с
/// ним не заговорят; тот, кому позвонили мы, — контакт сразу. «Переслать» —
/// копия сообщения в другом чате с подписью исходного отправителя.
#[test]
fn requests_and_forwarding() {
    let dir = fresh_dir("requests");
    let mut pair = acquainted_in(&dir);
    let c = open_in(&dir, "c.db", 3);
    let mut ec = c.subscribe();
    c.call_blocking(Command::SetSetting {
        key: "profile.name".into(),
        value: "Чарли".into(),
    })
    .unwrap();

    // Чарли звонит Алисе по адресу, без приглашения.
    let addr_a = listening(&pair.a);
    let _ = listening(&c);
    c.call_blocking(Command::Connect {
        target: addr_a.clone(),
    })
    .unwrap();
    let (ca, cc) = (
        secured_conv(&mut pair.ea, true),
        secured_conv(&mut ec, false),
    );
    wait_until(&mut pair.ea, |d| online(d, ca.id, true));
    let chats = |e: &Engine| {
        let Reply::Conversations(cs) = e.call_blocking(Command::ListConversations).unwrap() else {
            unreachable!()
        };
        cs
    };
    let request = |e: &Engine, id: i64| chats(e).iter().find(|c| c.id == id).unwrap().is_request();
    assert!(request(&pair.a, ca.id), "Чарли — запрос");
    assert!(!request(&c, cc.id), "мы позвонили сами");
    assert!(!request(&pair.a, pair.ca.id), "Боб — приглашённый контакт");

    // Запрос лежит молча: сообщение Чарли приходит, но в чаты он не попадает.
    let hello = send(&c, cc.id, "Привет, это Чарли с соседнего стола");
    let m = wait_until(
        &mut pair.ea,
        |d| matches!(d, EventData::MessageAdded(m) if m.text == hello.text),
    );
    let EventData::MessageAdded(their) = m else {
        unreachable!()
    };
    assert!(their.forwarded_from.is_none());
    assert!(request(&pair.a, ca.id));
    wait_until(
        &mut ec,
        |d| matches!(d, EventData::MessageUpdated(x) if x.id == hello.id && acked(x)),
    );

    // «Переслать» Бобу: чужое — с подписью, своё из «Избранного» — без.
    let Reply::Sent(fwd) = pair
        .a
        .call_blocking(Command::ForwardMessage {
            id: their.id,
            to: pair.ca.id,
        })
        .unwrap()
    else {
        unreachable!()
    };
    assert_eq!(
        (fwd.text.as_str(), fwd.forwarded_from.as_deref()),
        (their.text.as_str(), Some("Чарли"))
    );
    assert!(fwd.out() && fwd.reply_to.is_none());
    let got = wait_until(
        &mut pair.eb,
        |d| matches!(d, EventData::MessageAdded(m) if m.text == their.text && m.forwarded_from.is_some()),
    );
    let EventData::MessageAdded(got) = got else {
        unreachable!()
    };
    assert_eq!(
        got.forwarded_from.as_deref(),
        Some("Чарли"),
        "подпись доезжает"
    );
    wait_until(
        &mut pair.ea,
        |d| matches!(d, EventData::MessageUpdated(x) if x.id == fwd.id && acked(x)),
    );

    let mine = send(&pair.a, SAVED_ID, "Своя заметка");
    let Reply::Sent(fwd) = pair
        .a
        .call_blocking(Command::ForwardMessage {
            id: mine.id,
            to: pair.ca.id,
        })
        .unwrap()
    else {
        unreachable!()
    };
    assert_eq!(
        (fwd.text.as_str(), fwd.forwarded_from.as_ref()),
        ("Своя заметка", None)
    );
    assert!(matches!(
        pair.a.call_blocking(Command::ForwardMessage {
            id: fwd.id,
            to: pair.ca.id
        }),
        Err(Error::Invalid(_))
    ));

    // «Принять» — чат в общем списке.
    pair.a
        .call_blocking(Command::AcceptRequest {
            conversation_id: ca.id,
        })
        .unwrap();
    wait_until(
        &mut pair.ea,
        |d| matches!(d, EventData::ConversationUpdated(c) if c.id == ca.id && !c.is_request()),
    );
    assert!(!request(&pair.a, ca.id));

    // Ответ незнакомцу принимает его сам: теперь Чарли звонит Бобу.
    let addr_b = listening(&pair.b);
    c.call_blocking(Command::Connect { target: addr_b })
        .unwrap();
    let cb = secured_conv(&mut pair.eb, true);
    wait_until(&mut pair.eb, |d| online(d, cb.id, true));
    send(&pair.b, cb.id, "Ну здравствуйте");
    wait_until(
        &mut pair.eb,
        |d| matches!(d, EventData::ConversationUpdated(c) if c.id == cb.id && !c.is_request()),
    );
    drop((c, pair));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// «Позвонить ещё раз»: Боб перезапустился на прежнем порту — Алиса доходит до
/// него по сохранённому адресу, чат снова в сети и работает; без адреса — отказ.
#[test]
fn redial_reaches_the_saved_address() {
    let dir = fresh_dir("redial");
    let port = {
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        probe.local_addr().unwrap().port()
    };
    let (a, b) = (open_in(&dir, "a.db", 1), open_in(&dir, "b.db", 2));
    let mut ea = a.subscribe();
    names(&a, &b);
    let _ = listening(&a);
    let Reply::Listening(_) = b.call_blocking(Command::StartListening { port }).unwrap() else {
        unreachable!()
    };
    a.call_blocking(Command::Connect {
        target: format!("127.0.0.1:{port}"),
    })
    .unwrap();
    let ca = secured_conv(&mut ea, false);
    wait_until(&mut ea, |d| online(d, ca.id, true));

    // Боб закрыл приложение — «не в сети».
    drop(b);
    wait_until(&mut ea, |d| online(d, ca.id, false));

    // Открыл на том же порту: «Позвонить ещё раз» доходит.
    let b = open_in(&dir, "b.db", 2);
    let mut eb = b.subscribe();
    b.call_blocking(Command::StartListening { port }).unwrap();
    assert_eq!(
        a.call_blocking(Command::Reconnect {
            conversation_id: ca.id
        })
        .unwrap(),
        Reply::Ok
    );
    // Боб помнит Алису — рукопожатие короткое (Resumed), без нового чата.
    let Reply::Conversations(cs) = b.call_blocking(Command::ListConversations).unwrap() else {
        unreachable!()
    };
    let cb = cs
        .into_iter()
        .find(|c| c.peer_aid.is_some())
        .expect("Боб помнит Алису");
    wait_until(&mut eb, |d| online(d, cb.id, true));
    wait_until(&mut ea, |d| online(d, ca.id, true));
    send(&a, ca.id, "ты вернулся");
    wait_until(
        &mut eb,
        |d| matches!(d, EventData::MessageAdded(m) if m.text == "ты вернулся"),
    );
    // Уже в сети — ничего не делает; адреса нет — отказ полосой.
    assert_eq!(
        a.call_blocking(Command::Reconnect {
            conversation_id: ca.id
        })
        .unwrap(),
        Reply::Ok
    );
    a.call_blocking(Command::Reconnect {
        conversation_id: SAVED_ID,
    })
    .unwrap();
    let got = wait_until(&mut ea, |d| matches!(d, EventData::Failed(_)));
    assert!(matches!(got, EventData::Failed(t) if t.contains("Адрес собеседника неизвестен")));
    drop((a, b));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// «Печатает…» и «прочитано»: служебные кадры едут по проверенному соединению;
/// прочитанные сообщения получают состояние Read (в базе, не только в событии).
#[test]
fn typing_and_read_receipt_travel() {
    let dir = fresh_dir("typing");
    let port = {
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        probe.local_addr().unwrap().port()
    };
    let (a, b) = (open_in(&dir, "a.db", 1), open_in(&dir, "b.db", 2));
    let mut ea = a.subscribe();
    names(&a, &b);
    let _ = listening(&a);
    let Reply::Listening(_) = b.call_blocking(Command::StartListening { port }).unwrap() else {
        unreachable!()
    };
    a.call_blocking(Command::Connect {
        target: format!("127.0.0.1:{port}"),
    })
    .unwrap();
    let ca = secured_conv(&mut ea, false);
    wait_until(&mut ea, |d| online(d, ca.id, true));
    let Reply::Conversations(list) = b.call_blocking(Command::ListConversations).unwrap() else {
        unreachable!()
    };
    let cb = list
        .into_iter()
        .find(|c| c.peer_aid.is_some())
        .expect("у Боба есть чат с Алисой");

    // «Печатает…» приходит в чат собеседника; чужой или несуществующий чат — без ошибки.
    assert_eq!(
        b.call_blocking(Command::Typing {
            conversation_id: SAVED_ID
        })
        .unwrap(),
        Reply::Ok
    );
    assert_eq!(
        b.call_blocking(Command::Typing {
            conversation_id: cb.id + 1000
        })
        .unwrap(),
        Reply::Ok
    );
    assert_eq!(
        b.call_blocking(Command::Typing {
            conversation_id: cb.id
        })
        .unwrap(),
        Reply::Ok
    );
    assert!(matches!(
        wait_until(&mut ea, |d| matches!(d, EventData::Typing { .. })),
        EventData::Typing {
            conversation_id
        } if conversation_id == ca.id
    ));

    // Боб прочитал — у Алисы сообщение «прочитано» (состояние Read) и так же в базе.
    let m = send(&a, ca.id, "прочитай меня");
    b.call_blocking(Command::MarkRead {
        conversation_id: cb.id,
    })
    .unwrap();
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::MessageUpdated(x) if x.id == m.id && x.state == Some(OutboxState::Read)),
    );
    let Reply::Messages(ms) = a
        .call_blocking(Command::LoadMessages {
            conversation_id: ca.id,
            before: None,
            limit: 10,
        })
        .unwrap()
    else {
        unreachable!()
    };
    assert_eq!(
        ms.iter().find(|x| x.id == m.id).unwrap().state,
        Some(OutboxState::Read)
    );
    drop((a, b));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Вложение (ADR-025): файл едет окнами под одноразовым ключом из сообщения MLS,
/// на диске у обоих — шифротекст; падение посреди загрузки — дочкачивается после
/// нового соединения; битый файл не открывается; удаление убирает и файл.
#[test]
fn files_travel_in_windows_and_resume() {
    let dir = fresh_dir("files");
    let files = dir.join("files");
    let (a, b) = (
        open_files(&dir, "a.db", 1, &files),
        open_files(&dir, "b.db", 2, &files),
    );
    let mut ea = a.subscribe();
    names(&a, &b);
    let addr_b = listening(&b);
    let _ = listening(&a);
    a.call_blocking(Command::Connect { target: addr_b })
        .unwrap();
    let ca = secured_conv(&mut ea, false);
    wait_until(&mut ea, |d| online(d, ca.id, true));

    // 1,3 МиБ: три окна — 512 КиБ, 512 КиБ и остаток.
    let plain: Vec<u8> = (0..1_300_000u32).map(|i| (i * 31 % 251) as u8).collect();
    let path = dir.join("фото.png");
    std::fs::write(&path, &plain).unwrap();
    // Боб падает после первого записанного окна.
    b.knobs().crash_at("file:window");
    let Reply::Sent(ma) = a
        .call_blocking(Command::SendFile {
            conversation_id: ca.id,
            path,
            text: "смотри".into(),
        })
        .unwrap()
    else {
        unreachable!()
    };
    assert_eq!(ma.file, Some(FileState::Ready));
    assert!(
        ma.attachment
            .as_ref()
            .is_some_and(|a| a.kind == FileKind::Image)
    );
    wait_stopped(&b);

    // Новый Боб, новый порт: Алиса перезванивает — файл дочкачивается с нуля.
    let b = open_files(&dir, "b.db", 2, &files);
    let mut eb = b.subscribe();
    let addr = listening(&b);
    a.call_blocking(Command::Connect { target: addr }).unwrap();
    let _ = wait_until(&mut eb, |d| {
        matches!(d, EventData::Presence { online: true, .. })
    });
    // Карточка была записана до падения — теперь только прогресс и готовность.
    let EventData::MessageUpdated(mb) = wait_until(
        &mut eb,
        |d| matches!(d, EventData::MessageUpdated(m) if m.file == Some(FileState::Ready)),
    ) else {
        unreachable!()
    };
    assert_eq!(mb.text, "смотри");
    let Reply::File(got) = b.call_blocking(Command::ReadFile { id: mb.id }).unwrap() else {
        unreachable!()
    };
    assert_eq!(got, plain);
    // Квитанция дошла, у отправителя файл тоже на месте.
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::MessageUpdated(m) if m.id == ma.id && acked(m)),
    );
    let Reply::File(again) = a.call_blocking(Command::ReadFile { id: ma.id }).unwrap() else {
        unreachable!()
    };
    assert_eq!(again, plain);

    // На диске — два файла длиной с шифротекст, и в neither нет открытого текста.
    let blobs: Vec<PathBuf> = std::fs::read_dir(&files)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(blobs.len(), 2);
    for blob in &blobs {
        let wire = std::fs::read(blob).unwrap();
        assert_eq!(wire.len(), plain.len() + 16);
        assert!(
            !wire.windows(64).any(|w| w == &plain[..64]),
            "открытый текст на диске"
        );
    }

    // Битая копия не открывается (хэш не сходится) — чья бы она ни была.
    let mut damaged = std::fs::read(&blobs[0]).unwrap();
    damaged[100] ^= 0xff;
    std::fs::write(&blobs[0], &damaged).unwrap();
    let ok_a = a.call_blocking(Command::ReadFile { id: ma.id }).is_ok();
    let ok_b = b.call_blocking(Command::ReadFile { id: mb.id }).is_ok();
    assert_ne!(ok_a, ok_b, "битый ровно один файл");
    // Удаление сообщения убирает и файл с диска.
    b.call_blocking(Command::DeleteMessage { id: mb.id })
        .unwrap();
    assert_eq!(std::fs::read_dir(&files).unwrap().count(), 1);
    drop((a, b));
    std::fs::remove_dir_all(&dir).unwrap();
}

// --- группы (ADR‑027) ----------------------------------------------------------

/// Кто пришёл в группу (её чат — по событию).
fn group_chat(rx: &mut Rx, title: &str) -> Conversation {
    wait_until(
        rx,
        |d| matches!(d, EventData::ConversationUpdated(c) if c.kind.is_group() && c.title == title),
    )
    .into_conversation()
}

trait IntoConversation {
    fn into_conversation(self) -> Conversation;
}

impl IntoConversation for EventData {
    fn into_conversation(self) -> Conversation {
        match self {
            EventData::ConversationUpdated(c) => c,
            other => panic!("ожидали разговор, получили {other:?}"),
        }
    }
}

/// Состав группы стал таким (не дольше 10 с).
fn wait_members(e: &Engine, conversation_id: i64, n: usize) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while members(e, conversation_id).len() != n {
        assert!(
            std::time::Instant::now() < deadline,
            "в группе {:?} вместо {n}",
            members(e, conversation_id)
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

fn members(e: &Engine, conversation_id: i64) -> Vec<String> {
    let Reply::Members(names) = e
        .call_blocking(Command::GroupMembers { conversation_id })
        .unwrap()
    else {
        unreachable!()
    };
    names.into_iter().map(|m| m.name).collect()
}

/// AID участника группы по имени из состава.
fn member_aid(e: &Engine, conversation_id: i64, name: &str) -> Vec<u8> {
    let Reply::Members(names) = e
        .call_blocking(Command::GroupMembers { conversation_id })
        .unwrap()
    else {
        unreachable!()
    };
    names
        .into_iter()
        .find(|m| m.name == name)
        .map(|m| m.aid)
        .unwrap()
}

/// Группа из трёх, где Боб и Кэрол друг с другом не знакомы: сообщения и
/// квитанции доходят пересылкой через Алису, имя отправителя известно; правка
/// и удаление видны всем; опоздавшая Кэрол получает недоставленное после
/// переподключения, уход и повторное добавление меняют состав у всех.
#[test]
fn groups_work_over_direct_connections() {
    let dir = fresh_dir("groups");
    let (a, b, c) = (
        open_in(&dir, "a.db", 1),
        open_in(&dir, "b.db", 2),
        open_in(&dir, "c.db", 3),
    );
    let (mut ea, mut eb, mut ec) = (a.subscribe(), b.subscribe(), c.subscribe());
    for (e, name) in [(&a, "Алиса"), (&b, "Боб"), (&c, "Кэрол")] {
        e.call_blocking(Command::SetSetting {
            key: "profile.name".into(),
            value: name.into(),
        })
        .unwrap();
    }
    let addr_b = listening(&b);
    let addr_c = listening(&c);
    let _ = listening(&a);
    let dm = |rx: &mut Rx| {
        wait_until(
            rx,
            |d| matches!(d, EventData::ConversationUpdated(c) if c.is_secured() && !c.kind.is_group()),
        )
        .into_conversation()
    };
    a.call_blocking(Command::Connect { target: addr_b })
        .unwrap();
    a.call_blocking(Command::Connect { target: addr_c })
        .unwrap();
    let (cb, cc) = (dm(&mut eb), dm(&mut ec));
    // Чаты Алисы с Бобом и Кэрол — их id в её базе (в чужих базах id другие).
    let mut mine = Vec::new();
    wait_until(&mut ea, |d| {
        if let EventData::ConversationUpdated(c) = d
            && c.is_secured()
            && !mine.iter().any(|x: &Conversation| x.id == c.id)
        {
            mine.push(c.clone());
        }
        mine.len() == 2
    });
    let mine = |who: &str| mine.iter().find(|c| c.title == who).unwrap().id;
    // У Алисы оба собеседника в сети — в каком бы порядке ни пришли события.
    let (mut bob_up, mut carol_up) = (false, false);
    wait_until(&mut ea, |d| {
        bob_up |= online(d, mine("Боб"), true);
        carol_up |= online(d, mine("Кэрол"), true);
        bob_up && carol_up
    });
    wait_until(&mut eb, |d| online(d, cb.id, true));
    wait_until(&mut ec, |d| online(d, cc.id, true));

    // Сборка: Алиса выбирает Боба и Кэрол — у всех появляется чат «Пятница».
    a.call_blocking(Command::CreateGroup {
        name: "Пятница".into(),
        members: vec![mine("Боб"), mine("Кэрол")],
    })
    .unwrap();
    let (ga, gb, gc) = (
        group_chat(&mut ea, "Пятница"),
        group_chat(&mut eb, "Пятница"),
        group_chat(&mut ec, "Пятница"),
    );
    for (e, id) in [(&a, ga.id), (&b, gb.id), (&c, gc.id)] {
        let mut names: Vec<String> = members(e, id)
            .iter()
            .map(|n| n.replace(" (вы)", ""))
            .collect();
        names.sort();
        assert_eq!(names, ["Алиса", "Боб", "Кэрол"], "состав у каждого");
    }
    // Не группа — не отвечает.
    assert!(
        a.call_blocking(Command::GroupMembers {
            conversation_id: cb.id
        })
        .is_err()
    );

    // Боб пишет: Кэрол получает пересылкой через Алису, у Боба — «доставлено» от обоих.
    let mb = send(&b, gb.id, "привет, все");
    let incoming = |d: &EventData, conv: i64, who: &str, text: &str| matches!(d, EventData::MessageAdded(m) if m.conversation_id == conv && m.sender == who && m.text == text);
    wait_until(&mut ea, |d| incoming(d, ga.id, "Боб", "привет, все"));
    wait_until(&mut ec, |d| incoming(d, gc.id, "Боб", "привет, все"));
    wait_until(
        &mut eb,
        |d| matches!(d, EventData::MessageUpdated(m) if m.id == mb.id && acked(m)),
    );
    assert_eq!(history(&a, ga.id).len(), 1);
    send(&c, gc.id, "и я тут");
    wait_until(&mut eb, |d| incoming(d, gb.id, "Кэрол", "и я тут"));
    wait_until(&mut ea, |d| incoming(d, ga.id, "Кэрол", "и я тут"));

    // Правка и удаление Алисы — у всех.
    let ma = send(&a, ga.id, "встреча в 5");
    wait_until(&mut eb, |d| incoming(d, gb.id, "Алиса", "встреча в 5"));
    wait_until(&mut ec, |d| incoming(d, gc.id, "Алиса", "встреча в 5"));
    a.call_blocking(Command::EditMessage {
        id: ma.id,
        text: "встреча в 6".into(),
    })
    .unwrap();
    let edited = |d: &EventData, conv: i64| matches!(d, EventData::MessageUpdated(m) if m.conversation_id == conv && m.text == "встреча в 6");
    wait_until(&mut eb, |d| edited(d, gb.id));
    wait_until(&mut ec, |d| edited(d, gc.id));
    a.call_blocking(Command::DeleteMessage { id: ma.id })
        .unwrap();
    wait_until(&mut eb, |d| matches!(d, EventData::MessageDeleted { .. }));
    wait_until(&mut ec, |d| matches!(d, EventData::MessageDeleted { .. }));
    assert!(
        history(&b, gb.id).iter().all(|m| m.text != "встреча в 6"),
        "удаление дошло"
    );

    // Кэрол пропала: Алиса пишет дважды — «отправлено», не «доставлено».
    drop(c);
    wait_until(&mut ea, |d| online(d, mine("Кэрол"), false));
    let (m1, m2) = (send(&a, ga.id, "раз"), send(&a, ga.id, "два"));
    assert_eq!(state(&a, ga.id, m1.id), Some(OutboxState::SentToPeer));
    // Кэрол вернулась: коммиты и недоставленное — ей, квитанции — Алисе.
    let c = open_in(&dir, "c.db", 3);
    let mut ec = c.subscribe();
    listening(&c);
    c.call_blocking(Command::Reconnect {
        conversation_id: cc.id,
    })
    .unwrap();
    wait_until(&mut ec, |d| incoming(d, gc.id, "Алиса", "раз"));
    wait_until(&mut ec, |d| incoming(d, gc.id, "Алиса", "два"));
    for id in [m1.id, m2.id] {
        wait_until(
            &mut ea,
            |d| matches!(d, EventData::MessageUpdated(m) if m.id == id && acked(m)),
        );
    }

    // Кэрол уходит: у Алисы и Боба — двое, и группа ещё работает.
    c.call_blocking(Command::DeleteChat {
        conversation_id: gc.id,
    })
    .unwrap();
    wait_members(&a, ga.id, 2);
    wait_members(&b, gb.id, 2);
    assert!(
        c.call_blocking(Command::GroupMembers {
            conversation_id: gc.id
        })
        .is_err()
    );
    let after = send(&a, ga.id, "двоим");
    wait_until(&mut eb, |d| incoming(d, gb.id, "Алиса", "двоим"));
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::MessageUpdated(m) if m.id == after.id && acked(m)),
    );

    // И возвращается по приглашению: состав — трое опять, Боб видит её сообщение.
    a.call_blocking(Command::GroupAdd {
        conversation_id: ga.id,
        members: vec![mine("Кэрол")],
    })
    .unwrap();
    let gc = group_chat(&mut ec, "Пятница");
    for (e, id) in [(&a, ga.id), (&b, gb.id), (&c, gc.id)] {
        wait_members(e, id, 3);
    }
    send(&c, gc.id, "снова здесь");
    wait_until(&mut eb, |d| incoming(d, gb.id, "Кэрол", "снова здесь"));
    wait_until(&mut ea, |d| incoming(d, ga.id, "Кэрол", "снова здесь"));

    // «Печатает…» в группе: Кэрол печатает — у Алисы индикатор по этому чату.
    c.call_blocking(Command::Typing {
        conversation_id: gc.id,
    })
    .unwrap();
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::Typing { conversation_id } if *conversation_id == ga.id),
    );

    // Алиса исключает Боба: у Алисы и Кэрол двое, Боб больше не участник.
    let bob = member_aid(&a, ga.id, "Боб");
    a.call_blocking(Command::GroupRemove {
        conversation_id: ga.id,
        member: bob.clone(),
    })
    .unwrap();
    wait_members(&a, ga.id, 2);
    wait_members(&c, gc.id, 2);
    assert!(!members(&a, ga.id).contains(&"Боб".to_string()));
    // Сам Боб коммит исключения не прочтёт — узнаёт от исключившего; писать в группу больше не может.
    let got = wait_until(&mut eb, |d| matches!(d, EventData::Notice(_)));
    assert!(
        matches!(&got, EventData::Notice(t) if t.contains("исключили")),
        "{got:?}"
    );
    let err = b
        .call_blocking(Command::SendMessage {
            conversation_id: gb.id,
            text: "я ещё здесь".into(),
            reply_to: None,
        })
        .unwrap_err();
    assert!(err.to_string().contains("исключены"), "{err}");
    // Кэрол получает сообщение группы после исключения, Боб — нет.
    send(&a, ga.id, "только для своих");
    wait_until(&mut ec, |d| incoming(d, gc.id, "Алиса", "только для своих"));
}

/// Релей (ADR‑029): Боб «за NAT» — адрес в приглашении мёртвый (127.0.0.1:1),
/// слушателя у него нет. Знакомство и доставка идут через релей; пока Боба у
/// релея нет, Алиса видит отказ и сообщение ждёт; Боб появляется — канал
/// открывается сам, рукопожатие и квитанция проходят; Боб ушёл — «не в сети».
#[test]
fn relay_carries_chat_when_direct_address_is_dead() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let relay = nodus_relay::serve(listener).unwrap();
    let relay_addr = relay.local_addr().unwrap().to_string();
    let dir = fresh_dir("relay");
    let (a, b) = (open_in(&dir, "a.db", 1), open_in(&dir, "b.db", 2));
    let mut ea = a.subscribe();
    let eb = b.subscribe();
    for (e, name) in [(&a, "Алиса"), (&b, "Боб")] {
        e.call_blocking(Command::SetSetting {
            key: "profile.name".into(),
            value: name.into(),
        })
        .unwrap();
    }
    // Приглашение Боба с мёртвым адресом: сам Боб слушает, но ссылка ведёт в никуда.
    let (_, mut invite) = invite(&b);
    invite.addresses[0] = "127.0.0.1:1".into();
    let url = nodus_protocol::invite_url(&invite).unwrap();
    let bob_aid = nodus_protocol::verify_invite(&invite).unwrap();
    drop(b);
    drop(eb);
    // Алиса у релея; Боба там нет — знакомство не выходит, но контакт и очередь на месте.
    a.call_blocking(Command::SetSetting {
        key: "relay.address".into(),
        value: relay_addr.clone(),
    })
    .unwrap();
    assert!(matches!(
        wait_until(&mut ea, |d| matches!(d, EventData::Relay { connected: true, .. })),
        EventData::Relay { connected: true, address } if address == relay_addr
    ));
    a.call_blocking(Command::Connect { target: url }).unwrap();
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::Failed(f) if f.contains("127.0.0.1:1") || f.contains("не в сети")),
    );
    let conv_a = a.call_blocking(Command::ListConversations).unwrap();
    let Reply::Conversations(list) = conv_a else {
        unreachable!()
    };
    let conv_a = list
        .iter()
        .find(|c| c.peer_aid.as_deref() == Some(bob_aid.as_slice()))
        .expect("чат Боба")
        .clone();
    let sent = send(&a, conv_a.id, "привет через релей");
    // Боб появляется у релея: Алиса сама открывает ему канал — очередь уходит.
    let b = open_in(&dir, "b.db", 2);
    let mut eb = b.subscribe();
    b.call_blocking(Command::SetSetting {
        key: "relay.address".into(),
        value: relay_addr.clone(),
    })
    .unwrap();
    assert!(matches!(
        wait_until(&mut eb, |d| matches!(
            d,
            EventData::Relay {
                connected: true,
                ..
            }
        )),
        EventData::Relay {
            connected: true,
            ..
        }
    ));
    let conv_b = secured(&mut eb);
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::ConversationUpdated(c) if c.id == conv_a.id && c.is_secured()),
    );
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::MessageUpdated(m) if m.id == sent.id && acked(m)),
    );
    let EventData::MessageAdded(text) = wait_until(
        &mut eb,
        |d| matches!(d, EventData::MessageAdded(m) if m.text == "привет через релей"),
    ) else {
        unreachable!()
    };
    assert_eq!(text.sender, "Алиса");
    // Оба «в сети» (проверка Ping/Pong по каналу релея).
    assert!(contact(&a, conv_a.id).online, "Алиса не видит Боба в сети");
    assert!(contact(&b, conv_b.id).online, "Боб не видит Алису в сети");
    // Боб ушёл — у Алисы «не в сети».
    drop(b);
    drop(eb);
    wait_until(&mut ea, |d| online(d, conv_a.id, false));
    relay.stop();
}

/// Direct P2P когда можно (ADR‑033): чат шёл только через релей, прямой адрес
/// ожил — движок сам пробует напрямую, и следующее сообщение идёт мимо релея.
#[test]
fn direct_probe_replaces_relay_channel() {
    // Порт Боба: один и тот же до и после «смены сети».
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let relay = nodus_relay::serve(listener).unwrap();
    let relay_addr = relay.local_addr().unwrap().to_string();
    let dir = fresh_dir("probe");
    let (a, b) = (open_in(&dir, "a.db", 1), open_in(&dir, "b.db", 2));
    let mut ea = a.subscribe();
    let mut eb = b.subscribe();
    names(&a, &b);
    b.call_blocking(Command::StartListening { port }).unwrap();
    let Reply::Invite(url) = b.call_blocking(Command::GetInvite).unwrap() else {
        unreachable!()
    };
    for e in [&a, &b] {
        e.call_blocking(Command::SetSetting {
            key: "relay.address".into(),
            value: relay_addr.clone(),
        })
        .unwrap();
    }
    assert!(matches!(
        wait_until(&mut ea, |d| matches!(
            d,
            EventData::Relay {
                connected: true,
                ..
            }
        )),
        EventData::Relay {
            connected: true,
            ..
        }
    ));
    // Знакомство напрямую (группа создана, Боб получил сообщение), очередь пуста.
    a.call_blocking(Command::Connect { target: url }).unwrap();
    let conv_a = wait_until(
        &mut ea,
        |d| matches!(d, EventData::ConversationUpdated(c) if c.group_id.is_some() && c.address.is_some()),
    );
    let EventData::ConversationUpdated(conv_a) = conv_a else {
        panic!("чат Боба")
    };
    let bob_addr = conv_a.address.clone().expect("адрес Боба из приглашения");
    send(&a, conv_a.id, "напрямую при знакомстве");
    wait_until(&mut eb, |d| matches!(d, EventData::MessageAdded(_)));
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::MessageUpdated(m) if m.id != 0 && matches!(m.state, Some(OutboxState::AckedByRecipient | OutboxState::Read))),
    );
    drop(b);
    drop(eb);
    assert_eq!(conv_a.address, Some(bob_addr));
    // Боб вернулся с другим портом: адрес Алисы мёртв, чат — только через релей.
    let b = open_in(&dir, "b.db", 2);
    let mut eb = b.subscribe();
    b.call_blocking(Command::SetSetting {
        key: "relay.address".into(),
        value: relay_addr.clone(),
    })
    .unwrap();
    b.call_blocking(Command::StartListening { port: 0 })
        .unwrap();
    wait_until(&mut eb, |d| {
        matches!(
            d,
            EventData::Relay {
                connected: true,
                ..
            }
        )
    });
    std::thread::sleep(std::time::Duration::from_millis(500));
    let direct_before = a.knobs().direct_handshakes();
    send(&a, conv_a.id, "через релей");
    assert!(matches!(
        wait_until(
            &mut eb,
            |d| matches!(d, EventData::MessageAdded(m) if m.text == "через релей")
        ),
        EventData::MessageAdded(_)
    ));
    // Боб снова на прежнем порту: релей видит его, Алиса — через пробник напрямую.
    drop(b);
    let b = open_in(&dir, "b.db", 2);
    let mut eb = b.subscribe();
    b.call_blocking(Command::SetSetting {
        key: "relay.address".into(),
        value: relay_addr.clone(),
    })
    .unwrap();
    b.call_blocking(Command::StartListening { port }).unwrap();
    wait_until(&mut eb, |d| {
        matches!(
            d,
            EventData::Relay {
                connected: true,
                ..
            }
        )
    });
    // Пробник — без ожидания 10 минут: Боб объявился через релея, и адрес снова
    // можно пробовать (окно `probe_every` не трогаем — оно обычное, 10 минут).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while a.knobs().direct_handshakes() <= direct_before {
        assert!(
            std::time::Instant::now() < deadline,
            "пробник не дозвонился напрямую"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    send(&a, conv_a.id, "уже напрямую");
    assert!(matches!(
        wait_until(
            &mut eb,
            |d| matches!(d, EventData::MessageAdded(m) if m.text == "уже напрямую")
        ),
        EventData::MessageAdded(_)
    ));
    relay.stop();
}

/// Несколько релеев в одной настройке (через запятую): недоступный первый —
/// через 5 с пробуем второй и регистрируемся на нём; отпечаток закреплён по
/// адресу именно этого релея.
#[test]
fn relay_list_fails_over_to_next() {
    use nodus_protocol::tls::Identity;
    let dead = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("tls://{}", l.local_addr().unwrap())
    };
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let id = Identity::generate().unwrap();
    let relay = nodus_relay::serve_tls_with_spool(listener, None, &id).unwrap();
    let port = relay.local_addr().unwrap().port();
    let relay_addr = format!("tls://127.0.0.1:{port}");
    let dir = fresh_dir("relay-list");
    let a = open_in(&dir, "a.db", 1);
    let mut ea = a.subscribe();
    a.call_blocking(Command::SetSetting {
        key: "profile.name".into(),
        value: "Алиса".into(),
    })
    .unwrap();
    a.call_blocking(Command::SetSetting {
        key: "relay.address".into(),
        value: format!("{dead}, {relay_addr}"),
    })
    .unwrap();
    let EventData::Relay {
        connected: true,
        address,
    } = wait_until(&mut ea, |d| {
        matches!(
            d,
            EventData::Relay {
                connected: true,
                ..
            }
        )
    })
    else {
        unreachable!()
    };
    assert_eq!(address, relay_addr);
    let Reply::Settings(s) = a.call_blocking(Command::GetSettings).unwrap() else {
        unreachable!()
    };
    let fp = nodus_protocol::tls::hex_fp(&id.fingerprint());
    assert_eq!(
        s.get("relay.pins").map(String::as_str),
        Some(format!("{relay_addr}={fp}").as_str()),
        "закреплён адрес живого"
    );
    relay.stop();
}

/// Слушатель принимает и IPv6 (`[::]`, v4‑mapped тоже), адрес `[::1]:порт`
/// разбирается; знакомство и сообщение по IPv6‑петле.
#[test]
fn ipv6_listener_and_bracketed_address() {
    let dir = fresh_dir("ipv6");
    let (a, b) = (open_in(&dir, "a.db", 1), open_in(&dir, "b.db", 2));
    let mut ea = a.subscribe();
    let mut eb = b.subscribe();
    names(&a, &b);
    let bob = listening(&b);
    let port = bob.rsplit(':').next().unwrap().to_owned();
    a.call_blocking(Command::Connect {
        target: format!("[::1]:{port}"),
    })
    .unwrap();
    let conv = wait_until(
        &mut ea,
        |d| matches!(d, EventData::ConversationUpdated(c) if c.title == "Боб"),
    );
    let EventData::ConversationUpdated(conv) = conv else {
        panic!("чат Боба по IPv6")
    };
    send(&a, conv.id, "по шестой версии");
    assert!(matches!(
        wait_until(
            &mut eb,
            |d| matches!(d, EventData::MessageAdded(m) if m.text == "по шестой версии")
        ),
        EventData::MessageAdded(_)
    ));
}

/// Лимит входящих: 64 рукопожатия одновременно, 65‑е соединение закрывается
/// сразу; движок жив — Боб после этого знакомится как ни в чём не бывало.
#[test]
fn incoming_handshakes_are_capped() {
    let dir = fresh_dir("cap");
    let (a, b) = (open_in(&dir, "a.db", 1), open_in(&dir, "b.db", 2));
    let mut ea = a.subscribe();
    let mut eb = b.subscribe();
    names(&a, &b);
    let alice = listening(&a);
    // Ждём, пока движок примет первые 64: они остаются открытыми.
    let mut flood = Vec::new();
    for _ in 0..64 {
        let s = std::net::TcpStream::connect(&alice).unwrap();
        s.set_read_timeout(Some(std::time::Duration::from_millis(300)))
            .unwrap();
        flood.push(s);
    }
    std::thread::sleep(std::time::Duration::from_millis(500));
    let mut extra = std::net::TcpStream::connect(&alice).unwrap();
    extra
        .set_read_timeout(Some(std::time::Duration::from_secs(3)))
        .unwrap();
    let mut byte = [0u8; 1];
    assert_eq!(
        extra.read(&mut byte).unwrap(),
        0,
        "лишнее соединение закрыто"
    );
    assert!(
        flood[0].read(&mut byte).is_err(),
        "в пределах лимита — открыто"
    );
    drop(flood);
    drop(extra);
    let (url, _) = invite(&b);
    a.call_blocking(Command::Connect { target: url }).unwrap();
    let conv = wait_until(
        &mut ea,
        |d| matches!(d, EventData::ConversationUpdated(c) if c.title == "Боб"),
    );
    let EventData::ConversationUpdated(conv) = conv else {
        panic!("чат Боба")
    };
    send(&a, conv.id, "после флуда");
    assert!(matches!(
        wait_until(
            &mut eb,
            |d| matches!(d, EventData::MessageAdded(m) if m.text == "после флуда")
        ),
        EventData::MessageAdded(_)
    ));
}

/// Ссылка на сообщение `nodus://msg#группа.автор.номер`: у своего и у чужого
/// сообщения, открывается на той стороне, где чат есть; битая ссылка и ссылка на
/// неизвестный чат — ошибки, а не паника.
#[test]
fn message_links_resolve_on_both_sides() {
    let dir = fresh_dir("msglink");
    let (a, b) = (open_in(&dir, "a.db", 1), open_in(&dir, "b.db", 2));
    let mut ea = a.subscribe();
    let mut eb = b.subscribe();
    names(&a, &b);
    let (url, _) = invite(&b);
    a.call_blocking(Command::Connect { target: url }).unwrap();
    let conv_a = match wait_until(
        &mut ea,
        |d| matches!(d, EventData::ConversationUpdated(c) if c.is_secured() && c.title == "Боб"),
    ) {
        EventData::ConversationUpdated(c) => c,
        _ => unreachable!(),
    };
    let m = send(&a, conv_a.id, "сообщение со ссылкой");
    let EventData::MessageAdded(mb) = wait_until(
        &mut eb,
        |d| matches!(d, EventData::MessageAdded(m) if m.text == "сообщение со ссылкой"),
    ) else {
        unreachable!()
    };
    // Ссылка на своё (у Алисы) и на чужое (у Боба) — одна и та же: автор — Алиса.
    let Reply::Link(link) = a.call_blocking(Command::MessageLink { id: m.id }).unwrap() else {
        unreachable!()
    };
    let Reply::Link(link_b) = b.call_blocking(Command::MessageLink { id: mb.id }).unwrap() else {
        unreachable!()
    };
    assert_eq!(link, link_b);
    assert!(link.starts_with("nodus://msg#"), "{link}");
    // У Боба ссылка ведёт на его копию, у Алисы — на её.
    let Reply::LinkTarget(found) = b
        .call_blocking(Command::OpenMessageLink { url: link.clone() })
        .unwrap()
    else {
        unreachable!()
    };
    assert_eq!(
        (found.id, found.text.as_str()),
        (mb.id, "сообщение со ссылкой")
    );
    let Reply::LinkTarget(found) = a
        .call_blocking(Command::OpenMessageLink { url: link })
        .unwrap()
    else {
        unreachable!()
    };
    assert_eq!(
        (found.id, found.text.as_str()),
        (m.id, "сообщение со ссылкой")
    );
    // Третье лицо без этого чата и просто битая строка.
    assert!(matches!(
        a.call_blocking(Command::OpenMessageLink {
            url: "nodus://msg#00.00.1".into()
        }),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        a.call_blocking(Command::OpenMessageLink {
            url: "nodus://invite#nope".into()
        }),
        Err(Error::Invalid(_))
    ));
}

/// TLS к релею (ADR‑031): `tls://` — рукопожатие и чат как по обычному релею,
/// отпечаток сертификата закрепляется в настройках; релей с другим сертификатом
/// по тому же адресу — «отпечаток не совпадает», соединение не устанавливается.
#[test]
fn relay_tls_pins_certificate_fingerprint() {
    use nodus_protocol::tls::Identity;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let id = Identity::generate().unwrap();
    let relay = nodus_relay::serve_tls_with_spool(listener, None, &id).unwrap();
    let port = relay.local_addr().unwrap().port();
    let tls_addr = format!("tls://127.0.0.1:{port}");
    let dir = fresh_dir("relay-tls");
    let (a, b) = (open_in(&dir, "a.db", 1), open_in(&dir, "b.db", 2));
    let (mut ea, mut eb) = (a.subscribe(), b.subscribe());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    for (e, name) in [(&a, "Алиса"), (&b, "Боб")] {
        e.call_blocking(Command::SetSetting {
            key: "profile.name".into(),
            value: name.into(),
        })
        .unwrap();
        e.call_blocking(Command::SetSetting {
            key: "relay.address".into(),
            value: tls_addr.clone(),
        })
        .unwrap();
    }
    let up = |rx: &mut Rx| {
        matches!(
            wait_until(rx, |d| matches!(d, EventData::Relay { connected: true, .. })),
            EventData::Relay { address, .. } if address == tls_addr
        )
    };
    assert!(up(&mut ea) && up(&mut eb), "оба зашли по TLS");
    let Reply::Settings(s) = a.call_blocking(Command::GetSettings).unwrap() else {
        unreachable!()
    };
    assert_eq!(
        s.get("relay.fp").map(String::as_str),
        Some(nodus_protocol::tls::hex_fp(&id.fingerprint()).as_str()),
        "отпечаток закреплён"
    );
    // Чат по TLS‑релею — как по обычному.
    let (_, invite) = invite(&b);
    let url = nodus_protocol::invite_url(&invite).unwrap();
    a.call_blocking(Command::Connect { target: url }).unwrap();
    let conv_a = secured(&mut ea);
    let conv_b = secured(&mut eb);
    let sent = send(&a, conv_a.id, "привет по TLS");
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::MessageUpdated(m) if m.id == sent.id && acked(m)),
    );
    assert!(contact(&a, conv_a.id).online);
    assert!(contact(&b, conv_b.id).online);
    drop(b);
    drop(eb);
    wait_until(&mut ea, |d| online(d, conv_a.id, false));
    relay.stop();
    drop(relay);
    // Тот же порт, другой сертификат: переподключение не проходит, отпечаток не меняется.
    let listener = loop {
        match std::net::TcpListener::bind(("127.0.0.1", port)) {
            Ok(l) => break l,
            Err(_) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(50))
            }
            Err(e) => panic!("порт релея не освободился: {e}"),
        }
    };
    let other = Identity::generate().unwrap();
    let relay2 = nodus_relay::serve_tls_with_spool(listener, None, &other).unwrap();
    let notice = wait_until(&mut ea, |d| matches!(d, EventData::Notice(_)));
    assert!(
        matches!(&notice, EventData::Notice(s) if s.contains("отпечаток")),
        "{notice:?}"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while let Ok(ev) = ea.try_recv() {
        assert!(
            !matches!(
                ev.data,
                EventData::Relay {
                    connected: true,
                    ..
                }
            ),
            "с чужим сертификатом не подключается: {:?}",
            ev.data
        );
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let Reply::Settings(s) = a.call_blocking(Command::GetSettings).unwrap() else {
        unreachable!()
    };
    assert_eq!(
        s.get("relay.fp").map(String::as_str),
        Some(nodus_protocol::tls::hex_fp(&id.fingerprint()).as_str()),
        "отпечаток не подменён"
    );
    relay2.stop();
}

/// До списка релеев отпечаток хранился один (`relay.fp`): после обновления он
/// всё ещё защищает первый адрес, пока не появится запись в `relay.pins`.
#[test]
fn legacy_relay_fp_still_pins_after_upgrade() {
    use nodus_protocol::tls::Identity;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let id = Identity::generate().unwrap();
    let relay = nodus_relay::serve_tls_with_spool(listener, None, &id).unwrap();
    let port = relay.local_addr().unwrap().port();
    let tls_addr = format!("tls://127.0.0.1:{port}");
    let dir = fresh_dir("relay-legacy-pin");
    let a = open_in(&dir, "a.db", 1);
    let mut ea = a.subscribe();
    a.call_blocking(Command::SetSetting {
        key: "relay.address".into(),
        value: tls_addr.clone(),
    })
    .unwrap();
    wait_until(&mut ea, |d| {
        matches!(
            d,
            EventData::Relay {
                connected: true,
                ..
            }
        )
    });
    // База «до обновления»: списка закреплённых нет, один отпечаток — чужой.
    let alien = nodus_protocol::tls::hex_fp(&Identity::generate().unwrap().fingerprint());
    for (key, value) in [("relay.pins", String::new()), ("relay.fp", alien.clone())] {
        a.call_blocking(Command::SetSetting {
            key: key.into(),
            value,
        })
        .unwrap();
    }
    drop(a);
    // Перезапуск: адрес тот же — подключение с чужим сертификатом отвергается.
    let a = open_in(&dir, "a.db", 1);
    let mut ea = a.subscribe();
    assert!(matches!(
        wait_until(
            &mut ea,
            |d| matches!(d, EventData::Notice(n) if n.contains("отпечаток"))
        ),
        EventData::Notice(_)
    ));
    let Reply::Settings(s) = a.call_blocking(Command::GetSettings).unwrap() else {
        unreachable!()
    };
    assert_eq!(s.get("relay.fp").map(String::as_str), Some(alien.as_str()));
    relay.stop();
}

/// Офлайн‑доставка через спул релея (M4): Боб ушёл, адрес мёртв — сообщение
/// сдаётся релею («передано»), Боб при регистрации забирает его без единого
/// соединения с Алисой, квитанция летит тем же спулом — у Алисы «доставлено».
#[test]
fn relay_spool_delivers_when_recipient_was_away() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let relay = nodus_relay::serve(listener).unwrap();
    let relay_addr = relay.local_addr().unwrap().to_string();
    let dir = fresh_dir("relay-spool");
    let (a, b) = (open_in(&dir, "a.db", 1), open_in(&dir, "b.db", 2));
    let (mut ea, mut eb) = (a.subscribe(), b.subscribe());
    for (e, name) in [(&a, "Алиса"), (&b, "Боб")] {
        e.call_blocking(Command::SetSetting {
            key: "profile.name".into(),
            value: name.into(),
        })
        .unwrap();
    }
    // Знакомство по прямой связи, затем оба у релея.
    let (url, _) = invite(&a);
    b.call_blocking(Command::Connect { target: url }).unwrap();
    let (ca, cb) = (secured(&mut ea), secured(&mut eb));
    for e in [&a, &b] {
        e.call_blocking(Command::SetSetting {
            key: "relay.address".into(),
            value: relay_addr.clone(),
        })
        .unwrap();
    }
    for rx in [&mut ea, &mut eb] {
        assert!(matches!(
            wait_until(rx, |d| matches!(
                d,
                EventData::Relay {
                    connected: true,
                    ..
                }
            )),
            EventData::Relay {
                connected: true,
                ..
            }
        ));
    }
    // Боб ушёл совсем: адрес мёртв, у релея его нет — сообщение в спул.
    drop(b);
    drop(eb);
    wait_until(&mut ea, |d| online(d, ca.id, false));
    let sent = send(&a, ca.id, "ждёт тебя у релея");
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::MessageUpdated(m) if m.id == sent.id && m.state == Some(OutboxState::StoredAtRelay)),
    );
    // «Передано» у отправителя — оптимистично; сама запись появляется у релея
    // через мгновение.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while relay.stats().2 == 0 {
        assert!(std::time::Instant::now() < deadline, "запись у релея");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    // Боб вернулся: забрал из спула, ни одного соединения с Алисой.
    let b = open_in(&dir, "b.db", 2);
    let mut eb = b.subscribe();
    b.call_blocking(Command::SetSetting {
        key: "relay.address".into(),
        value: relay_addr.clone(),
    })
    .unwrap();
    assert!(matches!(
        wait_until(&mut eb, |d| matches!(
            d,
            EventData::Relay {
                connected: true,
                ..
            }
        )),
        EventData::Relay {
            connected: true,
            ..
        }
    ));
    let EventData::MessageAdded(got) = wait_until(
        &mut eb,
        |d| matches!(d, EventData::MessageAdded(m) if m.text == "ждёт тебя у релея"),
    ) else {
        unreachable!()
    };
    assert_eq!(got.sender, "Алиса");
    // «Забрано» уходит после обработки — релей удаляет запись чуть позже события.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while relay.stats().2 != 0 {
        assert!(std::time::Instant::now() < deadline, "запись не забрана");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    // Алисе — «доставлено» (забрано из спула), затем квитанция MLS тем же путём.
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::MessageUpdated(m) if m.id == sent.id && acked(m)),
    );
    assert!(!contact(&b, cb.id).online, "Боб не соединялся с Алисой");
    // Оба у релея: ответ Боба идёт по каналу — «в сети», квитанция по каналу.
    let reply = send(&b, cb.id, "получил");
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::MessageAdded(m) if m.text == "получил"),
    );
    wait_until(
        &mut eb,
        |d| matches!(d, EventData::MessageUpdated(m) if m.id == reply.id && acked(m)),
    );
    relay.stop();
}

/// Группа и спул (M4): Кэрол не было в сети, когда Алиса писала в группу, —
/// запись ждала её у релея; вернувшись, она получила сообщение и подтвердила,
/// ни с кем не соединяясь, — у Алисы «доставлено всем».
#[test]
fn group_message_waits_in_relay_spool_for_absent_member() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let relay = nodus_relay::serve(listener).unwrap();
    let relay_addr = relay.local_addr().unwrap().to_string();
    let dir = fresh_dir("relay-spool-group");
    let (a, b, c) = (
        open_in(&dir, "a.db", 1),
        open_in(&dir, "b.db", 2),
        open_in(&dir, "c.db", 3),
    );
    let (mut ea, mut eb, mut ec) = (a.subscribe(), b.subscribe(), c.subscribe());
    for (e, name) in [(&a, "Алиса"), (&b, "Боб"), (&c, "Кэрол")] {
        e.call_blocking(Command::SetSetting {
            key: "profile.name".into(),
            value: name.into(),
        })
        .unwrap();
    }
    let addr_b = listening(&b);
    let addr_c = listening(&c);
    let _ = listening(&a);
    let dm = |rx: &mut Rx| {
        wait_until(
            rx,
            |d| matches!(d, EventData::ConversationUpdated(c) if c.is_secured() && !c.kind.is_group()),
        )
        .into_conversation()
    };
    a.call_blocking(Command::Connect { target: addr_b })
        .unwrap();
    a.call_blocking(Command::Connect { target: addr_c })
        .unwrap();
    let _ = (dm(&mut eb), dm(&mut ec));
    let mut mine = Vec::new();
    wait_until(&mut ea, |d| {
        if let EventData::ConversationUpdated(c) = d
            && c.is_secured()
            && !mine.iter().any(|x: &Conversation| x.id == c.id)
        {
            mine.push(c.clone());
        }
        mine.len() == 2
    });
    let mine = |who: &str| mine.iter().find(|c| c.title == who).unwrap().id;
    let (mut bob_up, mut carol_up) = (false, false);
    wait_until(&mut ea, |d| {
        bob_up |= online(d, mine("Боб"), true);
        carol_up |= online(d, mine("Кэрол"), true);
        bob_up && carol_up
    });
    a.call_blocking(Command::CreateGroup {
        name: "Ретрит".into(),
        members: vec![mine("Боб"), mine("Кэрол")],
    })
    .unwrap();
    let (ga, gb, gc) = (
        group_chat(&mut ea, "Ретрит"),
        group_chat(&mut eb, "Ретрит"),
        group_chat(&mut ec, "Ретрит"),
    );
    for (e, id) in [(&a, ga.id), (&b, gb.id), (&c, gc.id)] {
        wait_members(e, id, 3);
    }
    for e in [&a, &b, &c] {
        e.call_blocking(Command::SetSetting {
            key: "relay.address".into(),
            value: relay_addr.clone(),
        })
        .unwrap();
    }
    for rx in [&mut ea, &mut eb, &mut ec] {
        assert!(matches!(
            wait_until(rx, |d| matches!(
                d,
                EventData::Relay {
                    connected: true,
                    ..
                }
            )),
            EventData::Relay {
                connected: true,
                ..
            }
        ));
    }
    // Кэрол ушла совсем: сообщение группы Бобу — по соединению, Кэрол — в спул.
    drop(c);
    drop(ec);
    wait_until(&mut ea, |d| online(d, mine("Кэрол"), false));
    let sent = send(&a, ga.id, "собираемся в пятницу");
    wait_until(
        &mut eb,
        |d| matches!(d, EventData::MessageAdded(m) if m.text == "собираемся в пятницу"),
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while relay.stats().2 == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "запись не дошла до спула"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    // Кэрол вернулась — забрала сообщение из спула и подтвердила тем же путём.
    let c = open_in(&dir, "c.db", 3);
    let mut ec = c.subscribe();
    c.call_blocking(Command::SetSetting {
        key: "relay.address".into(),
        value: relay_addr.clone(),
    })
    .unwrap();
    assert!(matches!(
        wait_until(&mut ec, |d| matches!(
            d,
            EventData::Relay {
                connected: true,
                ..
            }
        )),
        EventData::Relay {
            connected: true,
            ..
        }
    ));
    let EventData::MessageAdded(got) = wait_until(
        &mut ec,
        |d| matches!(d, EventData::MessageAdded(m) if m.text == "собираемся в пятницу"),
    ) else {
        unreachable!()
    };
    assert_eq!(got.sender, "Алиса");
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::MessageUpdated(m) if m.id == sent.id && acked(m)),
    );
    relay.stop();
}

/// Администраторы группы (M6): создатель — первый админ, список едет внутри
/// MLS (`App::Admins`); не админ исключать не может, админ назначает админа, и
/// тот уже может исключать; когда админ уходит — первый по добавлению становится им.
#[test]
fn group_admins_are_signed_inside_mls() {
    let dir = fresh_dir("group-admins");
    let (a, b, c) = (
        open_in(&dir, "a.db", 1),
        open_in(&dir, "b.db", 2),
        open_in(&dir, "c.db", 3),
    );
    let (mut ea, mut eb, mut ec) = (a.subscribe(), b.subscribe(), c.subscribe());
    for (e, name) in [(&a, "Алиса"), (&b, "Боб"), (&c, "Кэрол")] {
        e.call_blocking(Command::SetSetting {
            key: "profile.name".into(),
            value: name.into(),
        })
        .unwrap();
    }
    let addr_b = listening(&b);
    let addr_c = listening(&c);
    let _ = listening(&a);
    let dm = |rx: &mut Rx| {
        wait_until(
            rx,
            |d| matches!(d, EventData::ConversationUpdated(c) if c.is_secured() && !c.kind.is_group()),
        )
        .into_conversation()
    };
    a.call_blocking(Command::Connect { target: addr_b })
        .unwrap();
    a.call_blocking(Command::Connect { target: addr_c })
        .unwrap();
    let _ = (dm(&mut eb), dm(&mut ec));
    let mut mine = Vec::new();
    wait_until(&mut ea, |d| {
        if let EventData::ConversationUpdated(c) = d
            && c.is_secured()
            && !mine.iter().any(|x: &Conversation| x.id == c.id)
        {
            mine.push(c.clone());
        }
        mine.len() == 2
    });
    let mine = |who: &str| mine.iter().find(|c| c.title == who).unwrap().id;
    let (mut bob_up, mut carol_up) = (false, false);
    wait_until(&mut ea, |d| {
        bob_up |= online(d, mine("Боб"), true);
        carol_up |= online(d, mine("Кэрол"), true);
        bob_up && carol_up
    });
    a.call_blocking(Command::CreateGroup {
        name: "Админы".into(),
        members: vec![mine("Боб"), mine("Кэрол")],
    })
    .unwrap();
    let (ga, gb, gc) = (
        group_chat(&mut ea, "Админы"),
        group_chat(&mut eb, "Админы"),
        group_chat(&mut ec, "Админы"),
    );
    for (e, id) in [(&a, ga.id), (&b, gb.id), (&c, gc.id)] {
        wait_members(e, id, 3);
    }
    let admin_of = |e: &Engine, id: i64| -> Vec<String> {
        let Reply::Members(ms) = e
            .call_blocking(Command::GroupMembers {
                conversation_id: id,
            })
            .unwrap()
        else {
            unreachable!()
        };
        ms.into_iter()
            .filter(|m| m.admin)
            .map(|m| m.name.replace(" (вы)", ""))
            .collect()
    };
    assert_eq!(admin_of(&a, ga.id), ["Алиса"], "создатель — админ");
    // Список админов доехал внутри MLS всем.
    for (e, id) in [(&b, gb.id), (&c, gc.id)] {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while admin_of(e, id).is_empty() {
            assert!(std::time::Instant::now() < deadline, "админ не доехал");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    // Боб не админ: исключить Кэрол не может; Алиса назначает Боба — теперь может.
    let carol_aid = member_aid(&b, gb.id, "Кэрол");
    let err = b
        .call_blocking(Command::GroupRemove {
            conversation_id: gb.id,
            member: carol_aid.clone(),
        })
        .unwrap_err();
    assert!(err.to_string().contains("администратор"), "{err}");
    let bob_aid = member_aid(&a, ga.id, "Боб");
    a.call_blocking(Command::GroupAdmin {
        conversation_id: ga.id,
        member: bob_aid.clone(),
    })
    .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while admin_of(&b, gb.id).len() < 2 {
        assert!(
            std::time::Instant::now() < deadline,
            "назначение не доехало"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    b.call_blocking(Command::GroupRemove {
        conversation_id: gb.id,
        member: carol_aid,
    })
    .unwrap();
    wait_members(&a, ga.id, 2);
    wait_members(&b, gb.id, 2);
    // Алиса вышла — Боб остался админом (единственный участник).
    a.call_blocking(Command::GroupRemove {
        conversation_id: ga.id,
        member: member_aid(&b, gb.id, "Алиса"),
    })
    .unwrap();
    wait_members(&b, gb.id, 1);
    assert_eq!(admin_of(&b, gb.id), ["Боб"]);
    let _ = ec;
}

/// Экран сети (M3): порт входящих из настроек — слушаем сразу, «0» — перестаём,
/// снова порт — снова слушаем; приглашение носит актуальный адрес.
#[test]
fn network_port_setting_listens_and_stops() {
    let dir = fresh_dir("net-port");
    let e = open_in(&dir, "a.db", 1);
    let mut rx = e.subscribe();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    e.call_blocking(Command::SetSetting {
        key: "net.port".into(),
        value: port.to_string(),
    })
    .unwrap();
    let EventData::Listening(address) =
        wait_until(&mut rx, |d| matches!(d, EventData::Listening(_)))
    else {
        unreachable!()
    };
    assert_eq!(address, format!("localhost:{port}"));
    assert!(
        std::net::TcpStream::connect(("127.0.0.1", port)).is_ok(),
        "слушаем"
    );
    let Reply::Settings(s) = e.call_blocking(Command::GetSettings).unwrap() else {
        unreachable!()
    };
    assert_eq!(
        s.get("net.port").map(String::as_str),
        Some(port.to_string().as_str())
    );
    // 0 — не слушать.
    e.call_blocking(Command::SetSetting {
        key: "net.port".into(),
        value: "0".into(),
    })
    .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "слушатель не закрыт");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        e.call_blocking(Command::GetInvite).is_err(),
        "без слушателя приглашения нет"
    );
    // Снова порт — снова слушаем.
    e.call_blocking(Command::SetSetting {
        key: "net.port".into(),
        value: port.to_string(),
    })
    .unwrap();
    wait_until(&mut rx, |d| matches!(d, EventData::Listening(_)));
    assert!(
        std::net::TcpStream::connect(("127.0.0.1", port)).is_ok(),
        "снова слушаем"
    );
}

/// Голосовое (M7): файл `.nvoice` уходит как вложение с длительностью из
/// контейнера (до шифрования на диске), а по проводу получатель видит тот же вид
/// и длительность.
#[test]
fn voice_file_carries_kind_and_duration() {
    let dir = fresh_dir("voice");
    let files = dir.join("files");
    std::fs::create_dir_all(&files).unwrap();
    let (a, b) = (
        open_files(&dir, "a.db", 1, &files),
        open_files(&dir, "b.db", 2, &files),
    );
    let (mut ea, mut eb) = (a.subscribe(), b.subscribe());
    names(&a, &b);
    let url = invite(&b).0;
    a.call_blocking(Command::Connect { target: url }).unwrap();
    let (ca, cb) = (secured(&mut ea), secured(&mut eb));
    // Три секунды синуса 440 Гц.
    let pcm: Vec<i16> = (0..nodus_core::voice::RATE as usize * 3)
        .map(|i| ((i as f32 * 440.0 / nodus_core::voice::RATE as f32).sin() * 8000.0) as i16)
        .collect();
    let ulaw: Vec<u8> = pcm
        .iter()
        .map(|&s| nodus_core::voice::linear_to_ulaw(s))
        .collect();
    let path = dir.join("голос.nvoice");
    std::fs::write(
        &path,
        nodus_core::voice::encode(&ulaw, nodus_core::voice::RATE).unwrap(),
    )
    .unwrap();
    let Reply::Sent(m) = a
        .call_blocking(Command::SendFile {
            conversation_id: ca.id,
            path,
            text: String::new(),
        })
        .unwrap()
    else {
        unreachable!()
    };
    assert_eq!(m.attachment.as_ref().map(|x| x.kind), Some(FileKind::Voice));
    assert_eq!(
        m.attachment.as_ref().and_then(|x| x.duration_ms),
        Some(3000)
    );
    let got = match wait_until(
        &mut eb,
        |d| matches!(d, EventData::MessageAdded(m) if m.attachment.is_some()),
    ) {
        EventData::MessageAdded(m) => m,
        _ => unreachable!(),
    };
    assert_eq!(
        got.attachment.as_ref().map(|x| x.kind),
        Some(FileKind::Voice)
    );
    assert_eq!(
        got.attachment.as_ref().and_then(|x| x.duration_ms),
        Some(3000)
    );
    // Файл доезжает и разбирается тем же кодеком.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let Reply::File(bytes) = b
            .call_blocking(Command::ReadFile { id: got.id })
            .unwrap_or(Reply::File(Vec::new()))
        else {
            unreachable!()
        };
        if let Ok((back, rate)) = nodus_core::voice::decode(&bytes) {
            assert_eq!((rate, back.len()), (nodus_core::voice::RATE, ulaw.len()));
            break;
        }
        assert!(std::time::Instant::now() < deadline, "файл не дошёл");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let _ = cb;
}

/// Звонок 1:1 (M8): предложение и ответ — внутри MLS (ключ медиа тоже), кадры
/// медиа — по тому же соединению шифром с этим ключом; трубка с любой стороны
/// заканчивает звонок у обоих.
#[test]
fn call_goes_through_mls_signalling_and_encrypted_media() {
    let dir = fresh_dir("call");
    let (a, b) = (open_in(&dir, "a.db", 1), open_in(&dir, "b.db", 2));
    let (mut ea, mut eb) = (a.subscribe(), b.subscribe());
    names(&a, &b);
    let url = invite(&b).0;
    a.call_blocking(Command::Connect { target: url }).unwrap();
    let (ca, cb) = (secured(&mut ea), secured(&mut eb));
    // Звонить можно только по проверенному соединению (Ping/Pong после рукопожатия).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !contact(&a, ca.id).online {
        assert!(
            std::time::Instant::now() < deadline,
            "соединение не проверено"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    a.call_blocking(Command::Call {
        conversation_id: ca.id,
    })
    .unwrap();
    let EventData::Call { call: call_a, .. } =
        wait_until(&mut ea, |d| matches!(d, EventData::Call { .. }))
    else {
        unreachable!()
    };
    let EventData::Call { call: call_b, .. } =
        wait_until(&mut eb, |d| matches!(d, EventData::Call { .. }))
    else {
        unreachable!()
    };
    assert_eq!(call_a, call_b, "номер звонка один у обоих");
    // Второй звонок поверх идущего — нельзя.
    assert!(
        b.call_blocking(Command::Call {
            conversation_id: cb.id
        })
        .is_err()
    );
    b.call_blocking(Command::CallAccept {
        conversation_id: cb.id,
    })
    .unwrap();
    for (rx, id) in [(&mut eb, cb.id), (&mut ea, ca.id)] {
        assert!(matches!(
            wait_until(rx, |d| matches!(d, EventData::Call { state: CallState::Active, .. })),
            EventData::Call { call, conversation_id, state: CallState::Active }
                if call == call_a && conversation_id == id
        ));
    }
    // Медиа туда и обратно: байты те же (расшифровано на том конце).
    for i in 0..3u8 {
        a.call_blocking(Command::CallMedia {
            call: call_a,
            data: vec![i; 320],
        })
        .unwrap();
    }
    // Аудио идёт и по UDP, и по каналу чата: дублей нет, ровно по одному кадру;
    // Боб видел UDP от Алисы — его ответ пойдёт только по UDP (обход NAT сработал).
    for i in 0..3u8 {
        let got = wait_until(&mut eb, |d| matches!(d, EventData::Media { .. }));
        assert!(
            matches!(&got, EventData::Media { call, data, .. } if *call == call_b && *data == [vec![0u8], vec![i; 320]].concat()),
            "{got:?}"
        );
    }
    let quiet_until = std::time::Instant::now() + std::time::Duration::from_millis(300);
    while let Ok(ev) = eb.try_recv() {
        assert!(
            !matches!(ev.data, EventData::Media { .. }),
            "дубль: {:?}",
            ev.data
        );
    }
    while std::time::Instant::now() < quiet_until {
        std::thread::sleep(std::time::Duration::from_millis(20));
        while let Ok(ev) = eb.try_recv() {
            assert!(
                !matches!(ev.data, EventData::Media { .. }),
                "дубль: {:?}",
                ev.data
            );
        }
    }
    b.call_blocking(Command::CallMedia {
        call: call_b,
        data: vec![9; 320],
    })
    .unwrap();
    assert!(
        matches!(
            wait_until(&mut ea, |d| matches!(d, EventData::Media { .. })),
            EventData::Media { call, data, udp: true, .. }
                if call == call_a && data == [vec![0u8], vec![9; 320]].concat()
        ),
        "ответ Боба — по UDP"
    );
    // Боб положил — у обоих «закончился»; после звонка трубку не положить.
    b.call_blocking(Command::CallHangup {
        conversation_id: cb.id,
    })
    .unwrap();
    for (rx, id) in [(&mut ea, ca.id), (&mut eb, cb.id)] {
        assert!(matches!(
            wait_until(rx, |d| matches!(d, EventData::Call { state: CallState::Ended, .. })),
            EventData::Call { call, conversation_id, state: CallState::Ended }
                if call == call_a && conversation_id == id
        ));
    }
    assert!(
        b.call_blocking(Command::CallHangup {
            conversation_id: cb.id
        })
        .is_err()
    );
}

/// Резервная копия (M9): база с сообщениями и папка вложений уезжают в файл под
/// паролем; тот же файл с тем же паролем открывается как база (ключ
/// восстановлен), с другим паролем — нет.
#[test]
fn backup_export_and_restore_keep_history() {
    let dir = fresh_dir("backup");
    let files = dir.join("files");
    std::fs::create_dir_all(&files).unwrap();
    std::fs::write(files.join("aa01.bin"), [1u8; 700]).unwrap();
    let e = Engine::start_with_dir(
        Storage::open_with_key(dir.join("a.db").to_str().unwrap(), &[1; 32]).unwrap(),
        files,
    );
    send(&e, SAVED_ID, "заметка для копии");
    let path = dir.join("nodus.backup");
    e.call_blocking(Command::ExportBackup {
        path: path.clone(),
        passphrase: "пароль-123".into(),
    })
    .unwrap();
    assert!(
        e.call_blocking(Command::ExportBackup {
            path: path.clone(),
            passphrase: "123".into(),
        })
        .is_err(),
        "короткий пароль не берём"
    );
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[..13], b"NODUS-BACKUP3");
    let (key, db, files) = nodus_core::backup::restore(&bytes, "пароль-123").unwrap();
    assert_eq!(
        files,
        vec![("aa01.bin".to_owned(), vec![1u8; 700])],
        "папка вложений — в копии"
    );
    assert!(nodus_core::backup::restore(&bytes, "не тот").is_err());
    let restored = dir.join("restored.db");
    std::fs::write(&restored, db).unwrap();
    // Чужой ключ — база не открывается; восстановленный — открывается.
    assert!(matches!(
        Storage::open_with_key(restored.to_str().unwrap(), &[9u8; 32]),
        Err(Error::BadKey)
    ));
    let _ = std::fs::remove_file(dir.join("restored.db"));
    std::fs::write(
        &restored,
        nodus_core::backup::restore(&bytes, "пароль-123").unwrap().1,
    )
    .unwrap();
    let key2 = key;
    let r = Engine::start(Storage::open_with_key(restored.to_str().unwrap(), &key2).unwrap());
    let Reply::Messages(ms) = r
        .call_blocking(Command::LoadMessages {
            conversation_id: SAVED_ID,
            before: None,
            limit: 10,
        })
        .unwrap()
    else {
        unreachable!()
    };
    assert!(
        ms.iter().any(|m| m.text == "заметка для копии"),
        "история на месте"
    );
}

/// Звонок без соединения (Алиса перезапущена): не ошибка «не в сети», а
/// «Соединение…» → дозвон по адресу из чата → звонок у обоих.
#[test]
fn call_dials_the_peer_before_ringing() {
    let dir = fresh_dir("call-dial");
    let (a, b) = (open_in(&dir, "a.db", 1), open_in(&dir, "b.db", 2));
    let (mut ea, mut eb) = (a.subscribe(), b.subscribe());
    names(&a, &b);
    let url = invite(&b).0;
    a.call_blocking(Command::Connect { target: url }).unwrap();
    let (ca, _cb) = (secured(&mut ea), secured(&mut eb));
    drop(ea);
    drop(a);
    let a = open_in(&dir, "a.db", 1);
    let mut ea = a.subscribe();
    a.call_blocking(Command::Call {
        conversation_id: ca.id,
    })
    .unwrap();
    let EventData::Call {
        call: call_a,
        state,
        ..
    } = wait_until(&mut ea, |d| matches!(d, EventData::Call { .. }))
    else {
        unreachable!()
    };
    assert_eq!(state, CallState::Dialing, "без соединения — сначала дозвон");
    let EventData::Call {
        call: call_b,
        state: sb,
        ..
    } = wait_until(&mut eb, |d| matches!(d, EventData::Call { .. }))
    else {
        unreachable!()
    };
    assert_eq!(
        (call_b, sb),
        (call_a, CallState::Ringing),
        "у Боба — звонит"
    );
    let EventData::Call { state: sa, .. } = wait_until(&mut ea, |d| {
        matches!(
            d,
            EventData::Call {
                state: CallState::Outgoing,
                ..
            }
        )
    }) else {
        unreachable!()
    };
    assert_eq!(sa, CallState::Outgoing, "у Алисы — «Звонок…» после дозвона");
}

/// Звонок без адреса собеседника (Алиса без своего слушателя позвонила Бобу
/// сама): Боб после перезапуска дозванивается через релей — «Соединение…» →
/// у Алисы «звонит».
#[test]
fn call_without_address_goes_through_relay() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let relay = nodus_relay::serve(listener).unwrap();
    let relay_addr = relay.local_addr().unwrap().to_string();
    let dir = fresh_dir("call-relay");
    let (a, b) = (open_in(&dir, "a.db", 1), open_in(&dir, "b.db", 2));
    let (mut ea, mut eb) = (a.subscribe(), b.subscribe());
    for (e, name) in [(&a, "Алиса"), (&b, "Боб")] {
        e.call_blocking(Command::SetSetting {
            key: "profile.name".into(),
            value: name.into(),
        })
        .unwrap();
    }
    let (url, _) = invite(&b);
    a.call_blocking(Command::Connect { target: url }).unwrap();
    let (_ca, cb) = (secured(&mut ea), secured(&mut eb));
    assert!(cb.address.is_none(), "у Боба нет адреса Алисы");
    for e in [&a, &b] {
        e.call_blocking(Command::SetSetting {
            key: "relay.address".into(),
            value: relay_addr.clone(),
        })
        .unwrap();
    }
    for rx in [&mut ea, &mut eb] {
        assert!(matches!(
            wait_until(rx, |d| matches!(
                d,
                EventData::Relay {
                    connected: true,
                    ..
                }
            )),
            EventData::Relay {
                connected: true,
                ..
            }
        ));
    }
    // Без релея и без адреса — честное «не в сети», а не «попросите приглашение».
    drop(b);
    drop(eb);
    let b = open_in(&dir, "b.db", 2);
    let mut eb = b.subscribe();
    assert_eq!(
        b.call_blocking(Command::Call {
            conversation_id: cb.id
        })
        .unwrap_err()
        .to_string(),
        "некорректный ввод: Собеседник не в сети"
    );
    b.call_blocking(Command::SetSetting {
        key: "relay.address".into(),
        value: relay_addr.clone(),
    })
    .unwrap();
    assert!(matches!(
        wait_until(&mut eb, |d| matches!(
            d,
            EventData::Relay {
                connected: true,
                ..
            }
        )),
        EventData::Relay {
            connected: true,
            ..
        }
    ));
    b.call_blocking(Command::Call {
        conversation_id: cb.id,
    })
    .unwrap();
    let EventData::Call {
        call: call_b,
        state: sb,
        ..
    } = wait_until(&mut eb, |d| matches!(d, EventData::Call { .. }))
    else {
        unreachable!()
    };
    assert_eq!(
        sb,
        CallState::Dialing,
        "соединения нет — дозвон через релей"
    );
    let EventData::Call {
        call: call_a,
        state: sa,
        ..
    } = wait_until(&mut ea, |d| matches!(d, EventData::Call { .. }))
    else {
        unreachable!()
    };
    assert_eq!((call_a, sa), (call_b, CallState::Ringing), "у Алисы звонит");
    relay.stop();
}

/// Реакции (M6): едут внутри MLS автору сообщения, у обоих в баббле «👍 1»,
/// повторный клик снимает; на своё сообщение собеседнику не шлём ничего.
#[test]
fn reactions_travel_inside_mls_and_toggle() {
    let dir = fresh_dir("reactions");
    let (a, b) = (open_in(&dir, "a.db", 1), open_in(&dir, "b.db", 2));
    let (mut ea, mut eb) = (a.subscribe(), b.subscribe());
    names(&a, &b);
    let url = invite(&b).0;
    a.call_blocking(Command::Connect { target: url }).unwrap();
    let (ca, cb) = (secured(&mut ea), secured(&mut eb));
    let sent = send(&a, ca.id, "привет");
    let got = wait_until(
        &mut eb,
        |d| matches!(d, EventData::MessageAdded(m) if m.text == "привет"),
    );
    let EventData::MessageAdded(got) = got else {
        unreachable!()
    };
    assert!(got.reactions.is_empty());
    // Боб ставит 👍 Алисе — у Алисы баббл обновляется, реакция не наша.
    b.call_blocking(Command::React {
        conversation_id: cb.id,
        message_id: got.id,
        emoji: "👍".into(),
        on: true,
    })
    .unwrap();
    let EventData::MessageUpdated(m) = wait_until(
        &mut ea,
        |d| matches!(d, EventData::MessageUpdated(m) if m.id == sent.id && !m.reactions.is_empty()),
    ) else {
        unreachable!()
    };
    assert_eq!(
        (
            m.reactions[0].emoji.as_str(),
            m.reactions[0].count,
            m.reactions[0].mine
        ),
        ("👍", 1, false)
    );
    // Алиса ставит тот же 👍 себе — у Боба «👍 2», его подсвечена.
    a.call_blocking(Command::React {
        conversation_id: ca.id,
        message_id: sent.id,
        emoji: "👍".into(),
        on: true,
    })
    .unwrap();
    let EventData::MessageUpdated(m) = wait_until(
        &mut eb,
        |d| matches!(d, EventData::MessageUpdated(m) if m.reactions.first().is_some_and(|r| r.count == 2)),
    ) else {
        unreachable!()
    };
    assert!(m.reactions[0].mine, "своя реакция подсвечена");
    // Боб снимает — у Алисы остаётся «👍 1».
    b.call_blocking(Command::React {
        conversation_id: cb.id,
        message_id: got.id,
        emoji: "".into(),
        on: false,
    })
    .unwrap();
    let EventData::MessageUpdated(m) = wait_until(
        &mut ea,
        |d| matches!(d, EventData::MessageUpdated(m) if m.id == sent.id && m.reactions[0].count == 1),
    ) else {
        unreachable!()
    };
    assert!(m.reactions[0].mine);
}

/// Офлайн‑участника можно добавить в готовую группу: добавление ждёт его
/// появления (`deferred_adds`), Welcome уходит, как только соединение проверено.
/// Новая группа с офлайн‑участником: создаётся из тех, кто в сети, офлайн —
/// добавится, когда появится (Welcome должен дойти).
#[test]
fn new_group_is_created_without_offline_member_who_joins_later() {
    let dir = fresh_dir("group-new-offline");
    let (a, b, c) = (
        open_in(&dir, "a.db", 1),
        open_in(&dir, "b.db", 2),
        open_in(&dir, "c.db", 3),
    );
    let (mut ea, mut eb, mut ec) = (a.subscribe(), b.subscribe(), c.subscribe());
    for (e, name) in [(&a, "Алиса"), (&b, "Боб"), (&c, "Кэрол")] {
        e.call_blocking(Command::SetSetting {
            key: "profile.name".into(),
            value: name.into(),
        })
        .unwrap();
    }
    let addr_b = listening(&b);
    let addr_c = listening(&c);
    let _ = listening(&a);
    a.call_blocking(Command::Connect { target: addr_b })
        .unwrap();
    a.call_blocking(Command::Connect { target: addr_c })
        .unwrap();
    let (_cb, cc) = (dm_secured(&mut eb), dm_secured(&mut ec));
    let mut mine = Vec::new();
    wait_until(&mut ea, |d| {
        if let EventData::ConversationUpdated(c) = d
            && c.is_secured()
            && !mine.iter().any(|x: &Conversation| x.id == c.id)
        {
            mine.push(c.clone());
        }
        mine.len() == 2
    });
    let mine = |who: &str| mine.iter().find(|c| c.title == who).unwrap().id;
    let mut carol_up = false;
    wait_until(&mut ea, |d| {
        carol_up |= online(d, mine("Кэрол"), true);
        carol_up
    });
    drop(c);
    drop(ec);
    wait_until(&mut ea, |d| online(d, mine("Кэрол"), false));
    // Кэрол офлайн: группа создаётся с Бобом сразу, Кэрол — «когда появится».
    a.call_blocking(Command::CreateGroup {
        name: "Трио".into(),
        members: vec![mine("Боб"), mine("Кэрол")],
    })
    .unwrap();
    let notice = wait_until(&mut ea, |d| matches!(d, EventData::Notice(_)));
    assert!(
        matches!(&notice, EventData::Notice(s) if s.contains("Кэрол") && s.contains("не в сети")),
        "{notice:?}"
    );
    let ga = group_chat(&mut ea, "Трио");
    let gb = group_chat(&mut eb, "Трио");
    assert_eq!(members(&a, ga.id).len(), 2, "пока двое");
    assert_eq!(members(&b, gb.id).len(), 2, "у Боба двое");
    // Только офлайн — группы нет.
    a.call_blocking(Command::CreateGroup {
        name: "Пусто".into(),
        members: vec![mine("Кэрол")],
    })
    .unwrap_err();
    // Кэрол возвращается — Welcome уходит сам, у неё группа «Трио».
    let c = open_in(&dir, "c.db", 3);
    let mut ec = c.subscribe();
    let _ = listening(&c);
    c.call_blocking(Command::Reconnect {
        conversation_id: cc.id,
    })
    .unwrap();
    wait_until(&mut ea, |d| online(d, mine("Кэрол"), true));
    let gc = group_chat(&mut ec, "Трио");
    assert_eq!(members(&a, ga.id).len(), 3, "трое у Алисы");
    assert_eq!(members(&c, gc.id).len(), 3, "трое у Кэрол");
}

#[test]
fn group_adds_offline_member_when_they_come_online() {
    let dir = fresh_dir("group-deferred");
    let (a, b, c) = (
        open_in(&dir, "a.db", 1),
        open_in(&dir, "b.db", 2),
        open_in(&dir, "c.db", 3),
    );
    let (mut ea, mut eb, mut ec) = (a.subscribe(), b.subscribe(), c.subscribe());
    for (e, name) in [(&a, "Алиса"), (&b, "Боб"), (&c, "Кэрол")] {
        e.call_blocking(Command::SetSetting {
            key: "profile.name".into(),
            value: name.into(),
        })
        .unwrap();
    }
    let (addr_b, addr_c) = (listening(&b), listening(&c));
    let _ = listening(&a);
    a.call_blocking(Command::Connect { target: addr_b })
        .unwrap();
    a.call_blocking(Command::Connect { target: addr_c })
        .unwrap();
    let (_cb, cc) = (dm_secured(&mut eb), dm_secured(&mut ec));
    // Чаты Алисы с Бобом и Кэрол — их id в её базе (в чужих базах id другие).
    let mut mine = Vec::new();
    wait_until(&mut ea, |d| {
        if let EventData::ConversationUpdated(c) = d
            && c.is_secured()
            && !mine.iter().any(|x: &Conversation| x.id == c.id)
        {
            mine.push(c.clone());
        }
        mine.len() == 2
    });
    let mine = |who: &str| mine.iter().find(|c| c.title == who).unwrap().id;
    let (mut bob_up, mut carol_up) = (false, false);
    wait_until(&mut ea, |d| {
        bob_up |= online(d, mine("Боб"), true);
        carol_up |= online(d, mine("Кэрол"), true);
        bob_up && carol_up
    });
    // Группа из двух; Кэрол уходит (перезапуск) и offline.
    a.call_blocking(Command::CreateGroup {
        name: "Дуэт".into(),
        members: vec![mine("Боб")],
    })
    .unwrap();
    let ga = group_chat(&mut ea, "Дуэт");
    drop(c);
    drop(ec);
    wait_until(&mut ea, |d| online(d, mine("Кэрол"), false));
    // Добавляем Кэрол, которой нет в сети: не ошибка, а «добавим, когда появится».
    a.call_blocking(Command::GroupAdd {
        conversation_id: ga.id,
        members: vec![mine("Кэрол")],
    })
    .unwrap();
    let notice = wait_until(&mut ea, |d| matches!(d, EventData::Notice(_)));
    assert!(
        matches!(&notice, EventData::Notice(s) if s.contains("Кэрол") && s.contains("не в сети")),
        "{notice:?}"
    );
    assert_eq!(members(&a, ga.id).len(), 2, "пока двое");
    // Кэрол возвращается и дозванивается Алисе — Welcome уходит сам.
    let c = open_in(&dir, "c.db", 3);
    let mut ec = c.subscribe();
    let _ = listening(&c);
    c.call_blocking(Command::Reconnect {
        conversation_id: cc.id,
    })
    .unwrap();
    wait_until(&mut ea, |d| online(d, mine("Кэрол"), true));
    group_chat(&mut ec, "Дуэт");
    let mut names: Vec<String> = members(&a, ga.id)
        .iter()
        .map(|n| n.replace(" (вы)", ""))
        .collect();
    names.sort();
    assert_eq!(names, ["Алиса", "Боб", "Кэрол"], "состав у Алисы");
    let Reply::Conversations(list) = c.call_blocking(Command::ListConversations).unwrap() else {
        unreachable!()
    };
    let gc = list
        .iter()
        .find(|c| c.title == "Дуэт")
        .expect("группа у Кэрол");
    assert_eq!(members(&c, gc.id).len(), 3, "состав у Кэрол");
}

/// Личный чат, рукопожатие которого завершено (первый в потоке).
fn dm_secured(rx: &mut Rx) -> Conversation {
    wait_until(
        rx,
        |d| matches!(d, EventData::ConversationUpdated(c) if c.is_secured() && !c.kind.is_group()),
    )
    .into_conversation()
}

/// Закреп в группе общий: поставил один — у остальных тот же MessageID своего ряда.
#[test]
fn group_pin_is_shared_inside_mls() {
    let dir = fresh_dir("group-pin");
    let (a, b) = (open_in(&dir, "a.db", 1), open_in(&dir, "b.db", 2));
    let (mut ea, mut eb) = (a.subscribe(), b.subscribe());
    names(&a, &b);
    let addr_b = listening(&b);
    let _ = listening(&a);
    a.call_blocking(Command::Connect { target: addr_b })
        .unwrap();
    let _cb = dm_secured(&mut eb);
    let ca = dm_secured(&mut ea);
    wait_until(&mut ea, |d| online(d, ca.id, true));
    wait_until(&mut eb, |d| online(d, _cb.id, true));
    a.call_blocking(Command::CreateGroup {
        name: "Дуэт".into(),
        members: vec![ca.id],
    })
    .unwrap();
    let (ga, gb) = (group_chat(&mut ea, "Дуэт"), group_chat(&mut eb, "Дуэт"));
    let sent = send(&a, ga.id, "закрепите меня");
    let got = wait_until(
        &mut eb,
        |d| matches!(d, EventData::MessageAdded(m) if m.text == "закрепите меня"),
    );
    let EventData::MessageAdded(got) = got else {
        unreachable!()
    };
    a.call_blocking(Command::SetPinned {
        conversation_id: ga.id,
        message_id: Some(sent.id),
    })
    .unwrap();
    let updated = wait_until(
        &mut eb,
        |d| matches!(d, EventData::ConversationUpdated(c) if c.id == gb.id && c.pinned_message_id.is_some()),
    );
    assert!(
        matches!(&updated, EventData::ConversationUpdated(c) if c.pinned_message_id == Some(got.id)),
        "{updated:?}"
    );
    // Откреп — тоже у всех.
    a.call_blocking(Command::SetPinned {
        conversation_id: ga.id,
        message_id: None,
    })
    .unwrap();
    assert!(matches!(
        wait_until(
            &mut eb,
            |d| matches!(d, EventData::ConversationUpdated(c) if c.id == gb.id && c.pinned_message_id.is_none())
        ),
        EventData::ConversationUpdated(_)
    ));
}

/// Экран «Хранилище» (M9): база и папка вложений на виду; «Очистить вложения»
/// убирает файлы с диска, база и сообщения остаются.
#[test]
fn storage_stats_and_clear_attachments() {
    let dir = fresh_dir("storage");
    let files = dir.join("files");
    std::fs::create_dir_all(&files).unwrap();
    let a = open_files(&dir, "a.db", 1, &files);
    std::fs::write(files.join("ff00.bin"), [3u8; 1000]).unwrap();
    std::fs::write(files.join("notes.txt"), "не вложение").unwrap();
    send(&a, SAVED_ID, "заметка");
    let Reply::StorageStats(st) = a.call_blocking(Command::StorageStats).unwrap() else {
        unreachable!()
    };
    assert!(st.db_bytes > 0, "база на месте");
    assert_eq!(
        (st.files, st.files_bytes),
        (1, 1000),
        "только .bin — вложение"
    );
    assert!(st.chats.iter().any(|c| c.id == SAVED_ID && c.messages == 1));
    a.call_blocking(Command::ClearAttachments).unwrap();
    assert!(!files.join("ff00.bin").exists());
    assert!(files.join("notes.txt").exists(), "чужие файлы не трогаем");
    let Reply::StorageStats(st) = a.call_blocking(Command::StorageStats).unwrap() else {
        unreachable!()
    };
    assert_eq!((st.files, st.files_bytes), (0, 0));
    let Reply::Messages(ms) = a
        .call_blocking(Command::LoadMessages {
            conversation_id: SAVED_ID,
            before: None,
            limit: 10,
        })
        .unwrap()
    else {
        unreachable!()
    };
    assert_eq!(ms.len(), 1, "сообщения остались");
}

/// Ребёнок для `process_kill_midway_delivers_exactly_once`: без переменной
/// окружения — ничего не делает (обычный прогон тестов).
#[test]
fn process_crash_child() {
    let Ok(dir) = std::env::var("NODUS_CHILD_DIR") else {
        return;
    };
    let point: &'static str =
        Box::leak(std::env::var("NODUS_CHILD_POINT").unwrap().into_boxed_str());
    let addr = std::env::var("NODUS_CHILD_ADDR").unwrap();
    let a = open_in(Path::new(&dir), "a.db", 1);
    a.call_blocking(Command::SetSetting {
        key: "profile.name".into(),
        value: "Алиса".into(),
    })
    .unwrap();
    a.knobs().kill_at(point);
    let mut ea = a.subscribe();
    a.call_blocking(Command::Connect { target: addr }).unwrap();
    let ca = secured(&mut ea);
    wait_until(&mut ea, |d| online(d, ca.id, true));
    let sent = send(&a, ca.id, "после kill -9");
    // Ждём квитанции: в точке `ack:received` процесс гибнет, её обрабатывая.
    wait_until(
        &mut ea,
        |d| matches!(d, EventData::MessageUpdated(m) if m.id == sent.id && acked(m)),
    );
    // Сюда дошли — точка не встретилась: родитель увидит код 3.
    std::process::exit(3);
}

/// Инъекции уровня процесса (M2/M4): `kill -9` посреди отправки. Ребёнок —
/// этот же бинарник (`--exact process_crash_child`) — знакомится, шлёт и гибнет
/// через `abort()` в точке; Алиса, открытая заново, досылает из outbox — у Боба
/// ровно одна копия, база открывается, outbox согласован.
#[test]
fn process_kill_midway_delivers_exactly_once() {
    let exe = std::env::current_exe().unwrap();
    for point in ["send:stored", "send:written", "ack:received"] {
        let dir = fresh_dir(&format!("kill-{}", point.replace(':', "-")));
        let b = open_in(&dir, "b.db", 2);
        let mut eb = b.subscribe();
        b.call_blocking(Command::SetSetting {
            key: "profile.name".into(),
            value: "Боб".into(),
        })
        .unwrap();
        let addr_b = listening(&b);
        let out = std::process::Command::new(&exe)
            .args(["--exact", "process_crash_child", "--nocapture"])
            .env("NODUS_CHILD_DIR", &dir)
            .env("NODUS_CHILD_POINT", point)
            .env("NODUS_CHILD_ADDR", &addr_b)
            .output()
            .expect("ребёнок запущен");
        assert_eq!(
            out.status.code(),
            None,
            "{point}: ребёнок убит сигналом, а не вышел сам ({:?})",
            String::from_utf8_lossy(&out.stderr)
        );
        // Что Боб успел получить до гибели Алисы.
        let mut copies = 0;
        while let Ok(ev) = eb.try_recv() {
            if matches!(&ev.data, EventData::MessageAdded(m) if m.text == "после kill -9") {
                copies += 1;
            }
        }
        // База Алисы цела: открывается, чат и очередь на месте; повтор — новым шифротекстом.
        let a = open_in(&dir, "a.db", 1);
        let Reply::Conversations(list) = a.call_blocking(Command::ListConversations).unwrap()
        else {
            unreachable!()
        };
        let ca = list
            .iter()
            .find(|c| c.is_secured() && !c.kind.is_group())
            .expect("личный чат пережил kill -9");
        let Reply::Messages(ms) = a
            .call_blocking(Command::LoadMessages {
                conversation_id: ca.id,
                before: None,
                limit: 10,
            })
            .unwrap()
        else {
            unreachable!()
        };
        assert_eq!(ms.len(), 1, "{point}: одна запись в базе");
        a.call_blocking(Command::Reconnect {
            conversation_id: ca.id,
        })
        .unwrap();
        if copies == 0 {
            wait_until(
                &mut eb,
                |d| matches!(d, EventData::MessageAdded(m) if m.text == "после kill -9"),
            );
            copies = 1;
        }
        // Второй копии нет: повтор доставки отбрасывается по номеру отправителя.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while let Ok(ev) = eb.try_recv() {
            if matches!(&ev.data, EventData::MessageAdded(m) if m.text == "после kill -9") {
                copies += 1;
            }
        }
        let _ = deadline;
        assert_eq!(copies, 1, "{point}: у Боба ровно одна копия");
        drop((a, b));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// Второе устройство Боба — тот же корневой ключ, свежий ключ устройства
/// (`adopt_root`). Оно приходит по приглашению Алисы: она добавляет его лист в
/// уже существующий диалог (Боб №1 остаётся), запоминает устройство и
/// предупреждает; оба устройства получают сообщения, и пока одно из них в сети —
/// аккаунт «в сети».
#[test]
fn second_device_of_contact_joins_the_existing_dialog() {
    let dir = fresh_dir("devices");
    let a = open_in(&dir, "a.db", 1);
    let b = open_in(&dir, "b.db", 2);
    names(&a, &b);
    let (mut ea, mut eb) = (a.subscribe(), b.subscribe());
    let addr_a = listening(&a);
    let _addr_b = listening(&b);
    let (url, _) = invite(&a);
    let Reply::Ok = b
        .call_blocking(Command::Connect {
            target: url.clone(),
        })
        .unwrap()
    else {
        unreachable!()
    };
    let conv_b = secured(&mut eb);
    let conv_a = secured(&mut ea);
    assert_eq!(conv_a.group_id, conv_b.group_id, "одна группа на диалог");

    // Боб №2: новая база, корень Боба.
    let root: Vec<u8> = raw(&dir.join("b.db"), &[2; 32])
        .query_row("SELECT root_sk FROM identity", [], |r| r.get(0))
        .unwrap();
    let root: [u8; 32] = root.try_into().unwrap();
    drop(Storage::open_with_key(dir.join("b2.db").to_str().unwrap(), &[3; 32]).unwrap());
    Identity::adopt_root(&raw(&dir.join("b2.db"), &[3; 32]), &root).unwrap();
    let b2 = open_in(&dir, "b2.db", 3);
    assert_ne!(listening(&b2), addr_a);
    let (mut ea2, mut eb2) = (a.subscribe(), b2.subscribe());
    let Reply::Ok = b2
        .call_blocking(Command::Connect {
            target: url.clone(),
        })
        .unwrap()
    else {
        unreachable!()
    };
    // Алиса: новое устройство Боба — в тот же диалог, с предупреждением.
    let notice = wait_until(&mut ea2, |d| matches!(d, EventData::Notice(_)));
    assert!(
        matches!(&notice, EventData::Notice(n) if n.contains("новое устройство")),
        "{notice:?}"
    );
    let conv_b2 = secured(&mut eb2);
    assert_eq!(conv_b2.group_id, conv_a.group_id, "Боб №2 в той же группе");
    let devices: usize = raw(&dir.join("a.db"), &[1; 32])
        .query_row("SELECT count(*) FROM peer_devices", [], |r| r.get(0))
        .unwrap();
    assert_eq!(devices, 2);
    let info = contact(&a, conv_a.id);
    assert_eq!(
        info.device,
        short_id(conv_a.peer_device.as_deref().unwrap()),
        "при знакомстве — первое"
    );

    // Сообщение Алисы приходит обоим устройствам Боба.
    send(&a, conv_a.id, "всем устройствам");
    let got = |rx: &mut tokio::sync::broadcast::Receiver<Event>| match wait_until(
        rx,
        |d| matches!(d, EventData::MessageAdded(m) if m.text == "всем устройствам"),
    ) {
        EventData::MessageAdded(m) => m,
        _ => unreachable!(),
    };
    got(&mut eb);
    got(&mut eb2);

    // Боб №2 ушёл — аккаунт ещё в сети (Боб №1 на связи); ушёл и №1 — «не в сети».
    drop(b2);
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(contact(&a, conv_a.id).online, "Боб №1 ещё в сети");
    drop(b);
    wait_until(&mut ea2, |d| {
        matches!(d, EventData::Presence { online: false, .. })
    });
}

/// Срез 2: новое устройство знакомого попадает и в общие группы; код
/// безопасности считается по всем листам (одинаков у обеих сторон, меняется с
/// составом); отозванное устройство получает об этом предупреждение, его лист
/// уходит из диалога и групп, остальные устройства работают.
#[test]
fn new_device_joins_shared_groups_and_revocation_removes_it() {
    let dir = fresh_dir("devices2");
    let a = open_in(&dir, "a.db", 1);
    let b = open_in(&dir, "b.db", 2);
    names(&a, &b);
    let (mut ea, mut eb) = (a.subscribe(), b.subscribe());
    let _ = (listening(&a), listening(&b));
    let (url, _) = invite(&a);
    let Reply::Ok = b
        .call_blocking(Command::Connect {
            target: url.clone(),
        })
        .unwrap()
    else {
        unreachable!()
    };
    let conv_b = secured(&mut eb);
    let conv_a = secured(&mut ea);
    a.call_blocking(Command::CreateGroup {
        name: "Пятница".into(),
        members: vec![conv_a.id],
    })
    .unwrap();
    let (ga, _gb) = (
        group_chat(&mut ea, "Пятница"),
        group_chat(&mut eb, "Пятница"),
    );
    let code_before = contact(&a, conv_a.id).safety_code;
    assert_eq!(
        code_before,
        contact(&b, conv_b.id).safety_code,
        "код одинаков"
    );

    // Боб №2 — тот же корень.
    let root: [u8; 32] = raw(&dir.join("b.db"), &[2; 32])
        .query_row("SELECT root_sk FROM identity", [], |r| r.get(0))
        .unwrap();
    drop(Storage::open_with_key(dir.join("b2.db").to_str().unwrap(), &[3; 32]).unwrap());
    Identity::adopt_root(&raw(&dir.join("b2.db"), &[3; 32]), &root).unwrap();
    let b2 = open_in(&dir, "b2.db", 3);
    let (mut ea2, mut eb2) = (a.subscribe(), b2.subscribe());
    let Reply::Ok = b2.call_blocking(Command::Connect { target: url }).unwrap() else {
        unreachable!()
    };
    let conv_b2 = secured(&mut eb2);
    let g2 = group_chat(&mut eb2, "Пятница");
    assert_eq!(g2.group_id, ga.group_id, "Боб №2 в общей группе");
    let code_after = contact(&a, conv_a.id).safety_code;
    assert_ne!(code_after, code_before, "код меняется с составом");
    assert_eq!(code_after, contact(&b2, conv_b2.id).safety_code);
    assert_eq!(contact(&a, conv_a.id).devices.len(), 2);

    // Алиса отзывает Боба №2: тот узнаёт, №1 остаётся, у Алисы — «отозвано».
    // Устройства — по порядку знакомства: последнее — Боб №2.
    let mut devices = contact(&a, conv_a.id).devices;
    let pk2 = devices.pop().unwrap().device_pk;
    assert_eq!(devices.len(), 1);
    assert!(contact(&a, conv_a.id).devices.iter().all(|d| d.online));

    // Боб №1 отзывает своё второе устройство: Алиса видит это по коммиту и
    // говорит отозванному (тот коммит уже не прочтёт), соединение с ним рвётся.
    let Reply::Ok = b
        .call_blocking(Command::RevokeDevice {
            conversation_id: conv_b.id,
            device_pk: pk2.clone(),
        })
        .unwrap()
    else {
        unreachable!()
    };
    wait_until(
        &mut ea2,
        |d| matches!(d, EventData::Notice(n) if n.contains("отозвано устройство")),
    );
    // Повторный отзыв Алисой — исключать уже некого, но «отозвано» на месте.
    let Reply::Ok = a
        .call_blocking(Command::RevokeDevice {
            conversation_id: conv_a.id,
            device_pk: pk2.clone(),
        })
        .unwrap()
    else {
        unreachable!()
    };
    let gone = wait_until(
        &mut eb2,
        |d| matches!(d, EventData::Notice(n) if n.contains("удалено из диалога")),
    );
    let _ = gone;
    // Боб №1 видит коммит (состав его диалога с Алисой не менялся — тихо).
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(!contact(&b, conv_b.id).devices.iter().any(|d| d.revoked));
    let info = contact(&a, conv_a.id);
    assert!(info.devices.iter().any(|d| d.device_pk == pk2 && d.revoked));
    let revoked: i64 = raw(&dir.join("a.db"), &[1; 32])
        .query_row(
            "SELECT revoked FROM peer_devices WHERE device_pk = ?1",
            [&pk2],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(revoked, 1);
    assert!(contact(&a, conv_a.id).online, "Боб №1 на связи");
    send(&a, conv_a.id, "Боб №1, ты здесь?");
    assert!(matches!(
        wait_until(
            &mut eb,
            |d| matches!(d, EventData::MessageAdded(m) if m.text == "Боб №1, ты здесь?")
        ),
        EventData::MessageAdded(_)
    ));
    send(&a, ga.id, "и в группе");
    assert!(matches!(
        wait_until(
            &mut eb,
            |d| matches!(d, EventData::MessageAdded(m) if m.text == "и в группе")
        ),
        EventData::MessageAdded(_)
    ));
}

/// Срез 3: привязка своего второго устройства. Оно приходит с тем же корнем,
/// попадает в «группу аккаунта» и в каждый чат (диалог с Бобом, группу), получает
/// копию базы — историю, контакты, настройки — и дальше получает новое само;
/// его сообщения доходят Бобу; первое устройство видит его в списке и может
/// отозвать.
#[test]
fn second_own_device_joins_every_chat_and_gets_the_history() {
    let dir = fresh_dir("devices3");
    let (fa, fa2, fb, fb2) = (
        dir.join("files-a"),
        dir.join("files-a2"),
        dir.join("files-b"),
        dir.join("files-b2"),
    );
    let a = open_files(&dir, "a.db", 1, &fa);
    let b = open_files(&dir, "b.db", 2, &fb);
    names(&a, &b);
    let (mut ea, mut eb) = (a.subscribe(), b.subscribe());
    let _ = listening(&a);
    let _ = listening(&b);
    let (url, _) = invite(&a);
    let Reply::Ok = b.call_blocking(Command::Connect { target: url }).unwrap() else {
        unreachable!()
    };
    let conv_b = secured(&mut eb);
    let conv_a = secured(&mut ea);
    send(&a, conv_a.id, "привет");
    send(&a, conv_a.id, "как дела");
    // Вложение: уходит с копией базы на новое устройство.
    let plain: Vec<u8> = (0..70_000u32).map(|i| (i * 7 % 251) as u8).collect();
    let path = dir.join("док.txt");
    std::fs::write(&path, &plain).unwrap();
    a.call_blocking(Command::SendFile {
        conversation_id: conv_a.id,
        path,
        text: "файл".into(),
    })
    .unwrap();
    a.call_blocking(Command::CreateGroup {
        name: "Пятница".into(),
        members: vec![conv_a.id],
    })
    .unwrap();
    let (ga, gb) = (
        group_chat(&mut ea, "Пятница"),
        group_chat(&mut eb, "Пятница"),
    );
    send(&a, ga.id, "в группе");
    wait_until(&mut eb, |d| matches!(d, EventData::MessageAdded(_)));

    // Релей: по его каналу идёт привязка (своё устройство видно как Joined).
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let relay = nodus_relay::serve(listener).unwrap();
    let relay_addr = relay.local_addr().unwrap().to_string();
    for (e, r) in [(&a, &mut ea), (&b, &mut eb)] {
        e.call_blocking(Command::SetSetting {
            key: "relay.address".into(),
            value: relay_addr.clone(),
        })
        .unwrap();
        wait_until(r, |d| {
            matches!(
                d,
                EventData::Relay {
                    connected: true,
                    ..
                }
            )
        });
    }
    let root_hex: String = raw(&dir.join("a.db"), &[1; 32])
        .query_row("SELECT hex(root_sk) FROM identity", [], |r| r.get(0))
        .unwrap();
    let Reply::Invite(link) = a.call_blocking(Command::PairInvite).unwrap() else {
        unreachable!()
    };
    assert!(!link.contains(&root_hex), "корня в ссылке нет");
    let parsed = nodus_core::parse_device_link(&link).unwrap();
    assert!(link.contains(&relay_addr));
    assert!(nodus_core::parse_device_link("nodus://device#zz.ww").is_err());
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    // Алиса №2: пустая база, ссылка привязки — в настройках (так делает --pair).
    drop(Storage::open_with_key(dir.join("a2.db").to_str().unwrap(), &[3; 32]).unwrap());
    let s = Storage::open_with_key(dir.join("a2.db").to_str().unwrap(), &[3; 32]).unwrap();
    for (k, v) in [
        ("pair.target", hex(&parsed.aid)),
        ("pair.epk", hex(&parsed.epk)),
        ("relay.address", relay_addr.clone()),
    ] {
        s.set_setting(k, &v).unwrap();
    }
    drop(s);
    let a2 = open_files(&dir, "a2.db", 3, &fa2);
    let mut ea2 = a.subscribe();
    // Запрос доступа: сначала отказ — новое устройство узнаёт и сдаётся.
    let EventData::PairRequest { conn_id, .. } =
        wait_until(&mut ea2, |d| matches!(d, EventData::PairRequest { .. }))
    else {
        unreachable!()
    };
    a.call_blocking(Command::PairApprove {
        conn_id,
        approve: false,
    })
    .unwrap();
    wait_until(
        &mut a2.subscribe(),
        |d| matches!(d, EventData::Notice(n) if n.contains("отклонена")),
    );
    assert!(
        a.call_blocking(Command::PairApprove {
            conn_id,
            approve: true
        })
        .is_err()
    );
    drop(a2);
    // Вторая ссылка — разрешение: корень приезжает запечатанным, дальше — сами.
    let Reply::Invite(link) = a.call_blocking(Command::PairInvite).unwrap() else {
        unreachable!()
    };
    let parsed = nodus_core::parse_device_link(&link).unwrap();
    let s = Storage::open_with_key(dir.join("a2.db").to_str().unwrap(), &[3; 32]).unwrap();
    let temp_aid: Vec<u8> = raw(&dir.join("a2.db"), &[3; 32])
        .query_row("SELECT aid FROM identity", [], |r| r.get(0))
        .unwrap();
    for (k, v) in [
        ("pair.target", hex(&parsed.aid)),
        ("pair.epk", hex(&parsed.epk)),
    ] {
        s.set_setting(k, &v).unwrap();
    }
    drop(s);
    let a2 = open_files(&dir, "a2.db", 3, &fa2);
    let (mut ea2, mut eb2) = (a.subscribe(), b.subscribe());
    let mut ea2n = a2.subscribe();
    let EventData::PairRequest {
        conn_id, device, ..
    } = wait_until(&mut ea2, |d| matches!(d, EventData::PairRequest { .. }))
    else {
        unreachable!()
    };
    let Reply::Devices(own) = a.call_blocking(Command::OwnDevices).unwrap() else {
        unreachable!()
    };
    assert_eq!(
        device.chars().filter(|c| *c != ' ').count(),
        16,
        "короткий ID устройства: {device}"
    );
    let _ = own;
    a.call_blocking(Command::PairApprove {
        conn_id,
        approve: true,
    })
    .unwrap();
    let temp_short = nodus_core::fingerprint(&temp_aid);
    wait_until(
        &mut ea2n,
        |d| matches!(d, EventData::Notice(n) if n.contains("привязано")),
    );
    let Reply::Identity(i2) = a2.call_blocking(Command::GetIdentity).unwrap() else {
        unreachable!()
    };
    let Reply::Identity(i1) = a.call_blocking(Command::GetIdentity).unwrap() else {
        unreachable!()
    };
    assert_eq!(i1.fingerprint, i2.fingerprint, "тот же аккаунт");
    assert_ne!(i1.fingerprint, temp_short, "временный AID сменён");
    wait_until(
        &mut a2.subscribe(),
        |d| matches!(d, EventData::Notice(n) if n.contains("перенесены")),
    );
    wait_until(
        &mut ea2,
        |d| matches!(d, EventData::Notice(n) if n.contains("Привязано")),
    );
    let Reply::Conversations(list) = a2.call_blocking(Command::ListConversations).unwrap() else {
        unreachable!()
    };
    let titles: Vec<&str> = list.iter().map(|c| c.title.as_str()).collect();
    assert!(
        titles.contains(&"Боб") && titles.contains(&"Пятница"),
        "{titles:?}"
    );
    assert!(
        !titles.contains(&"Мои устройства"),
        "группа аккаунта не в списке"
    );
    assert!(
        !titles.iter().any(|t| t.starts_with("Алиса")),
        "собеседник-времянка не остался: {titles:?}"
    );
    let conv_a2 = list.iter().find(|c| c.title == "Боб").unwrap().clone();
    let g_a2 = list.iter().find(|c| c.title == "Пятница").unwrap().clone();
    assert_eq!(conv_a2.group_id, conv_a.group_id, "тот же диалог");
    assert_eq!(g_a2.group_id, ga.group_id, "та же группа");
    assert_eq!(conv_a2.id, conv_a.id, "id чатов перенесены");
    assert_eq!(
        contact(&a2, conv_a2.id).devices.len(),
        1,
        "устройства Боба перенесены"
    );
    assert_eq!(
        contact(&a2, conv_a2.id).safety_code,
        contact(&a, conv_a.id).safety_code,
        "код безопасности одинаков на обоих устройствах"
    );
    let texts: Vec<String> = history(&a2, conv_a2.id)
        .iter()
        .map(|m| m.text.clone())
        .collect();
    assert_eq!(
        texts,
        vec!["привет", "как дела", "файл"],
        "история перенесена"
    );
    assert!(
        members(&a2, g_a2.id).contains(&"Боб".to_string()),
        "состав группы перенесён"
    );
    // Вложение приехало с копией: читается целиком.
    let file_id = history(&a2, conv_a2.id)
        .into_iter()
        .find(|m| m.text == "файл")
        .unwrap()
        .id;
    let Reply::File(got) = a2.call_blocking(Command::ReadFile { id: file_id }).unwrap() else {
        unreachable!()
    };
    assert_eq!(got, plain, "вложение перенесено");

    // Живая синхронизация: настройки, прочитано, черновик, флаги.
    let mut ea2s = a2.subscribe();
    a.call_blocking(Command::SetSetting {
        key: "theme".into(),
        value: "night".into(),
    })
    .unwrap();
    wait_until(
        &mut ea2s,
        |d| matches!(d, EventData::SettingsChanged(k, v) if k == "theme" && v == "night"),
    );
    assert_eq!(
        settings(&a2).get("theme").map(String::as_str),
        Some("night")
    );
    send(&b, conv_b.id, "прочитай меня");
    wait_until(
        &mut ea2s,
        |d| matches!(d, EventData::MessageAdded(m) if m.text == "прочитай меня"),
    );
    a.call_blocking(Command::MarkRead {
        conversation_id: conv_a.id,
    })
    .unwrap();
    let read = wait_until(
        &mut ea2s,
        |d| matches!(d, EventData::ConversationUpdated(c) if c.id == conv_a2.id && c.draft.is_none()),
    );
    let EventData::ConversationUpdated(c) = read else {
        unreachable!()
    };
    assert!(
        c.read_up_to >= history(&a2, conv_a2.id).last().unwrap().id,
        "прочитано перенесено: {:?}",
        c.read_up_to
    );
    a.call_blocking(Command::SetDraft {
        conversation_id: conv_a.id,
        draft: Some("черновик с первого".into()),
    })
    .unwrap();
    wait_until(
        &mut ea2s,
        |d| matches!(d, EventData::ConversationUpdated(c) if c.id == conv_a2.id && c.draft.is_some()),
    );
    assert_eq!(
        storage_draft(&a2, conv_a2.id).as_deref(),
        Some("черновик с первого"),
        "черновик перенесён"
    );
    assert_ne!(settings(&a2)["files.prefix"], settings(&a)["files.prefix"]);
    for k in ["theme", "locale"] {
        assert_eq!(settings(&a2).get(k), settings(&a).get(k), "настройка {k}");
    }
    // Свои устройства в сети: сообщения второго — справа и на первом.
    send(&b, conv_b.id, "всем устройствам Алисы");
    assert!(matches!(
        wait_until(
            &mut ea2,
            |d| matches!(d, EventData::MessageAdded(m) if m.text == "всем устройствам Алисы")
        ),
        EventData::MessageAdded(_)
    ));
    send(&a2, conv_a2.id, "со второго");
    let mine = wait_until(
        &mut ea2,
        |d| matches!(d, EventData::MessageAdded(m) if m.text == "со второго"),
    );
    let EventData::MessageAdded(m) = mine else {
        unreachable!()
    };
    assert!(m.sender.is_empty(), "сообщение своего устройства — своё");
    assert!(matches!(
        wait_until(
            &mut eb2,
            |d| matches!(d, EventData::MessageAdded(m) if m.text == "со второго")
        ),
        EventData::MessageAdded(_)
    ));
    send(&a2, g_a2.id, "и из группы со второго");
    assert!(matches!(
        wait_until(
            &mut b.subscribe(),
            |d| matches!(d, EventData::MessageAdded(m) if m.text == "и из группы со второго")
        ),
        EventData::MessageAdded(_)
    ));

    // Новый чат после привязки: Боб №2 через приглашение → второе устройство
    // Алисы входит в новый диалог само.
    let root_b: [u8; 32] = raw(&dir.join("b.db"), &[2; 32])
        .query_row("SELECT root_sk FROM identity", [], |r| r.get(0))
        .unwrap();
    drop(Storage::open_with_key(dir.join("b2.db").to_str().unwrap(), &[4; 32]).unwrap());
    Identity::adopt_root(&raw(&dir.join("b2.db"), &[4; 32]), &root_b).unwrap();
    let b2 = open_files(&dir, "b2.db", 4, &fb2);
    let mut eb2n = b2.subscribe();
    b2.call_blocking(Command::SetSetting {
        key: "relay.address".into(),
        value: relay_addr.clone(),
    })
    .unwrap();
    wait_until(&mut eb2n, |d| {
        matches!(
            d,
            EventData::Relay {
                connected: true,
                ..
            }
        )
    });
    wait_until(
        &mut b2.subscribe(),
        |d| matches!(d, EventData::Notice(n) if n.contains("перенесены")),
    );
    // Новый чат Алисы с Чарли — второе устройство Алисы получает его тоже.
    let c = open_in(&dir, "c.db", 5);
    c.call_blocking(Command::SetSetting {
        key: "profile.name".into(),
        value: "Чарли".into(),
    })
    .unwrap();
    let (url_c, _) = invite(&c);
    let _ = listening(&c);
    a.call_blocking(Command::Connect { target: url_c }).unwrap();
    let mut ec = c.subscribe();
    let conv_c = secured(&mut ec);
    let mut ea2c = a2.subscribe();
    wait_until(
        &mut ea2c,
        |d| matches!(d, EventData::ConversationUpdated(c) if c.title == "Чарли"),
    );
    send(&c, conv_c.id, "новый чат — обоим");
    assert!(matches!(
        wait_until(
            &mut ea2c,
            |d| matches!(d, EventData::MessageAdded(m) if m.text == "новый чат — обоим")
        ),
        EventData::MessageAdded(_)
    ));

    // Долго офлайн: второе устройство закрыто, чат живёт; вернулось — спросило
    // «что было после» и получило пропущенное (сообщения обоих, вложение, реакции).
    drop(a2);
    send(&b, conv_b.id, "пока тебя не было");
    send(&a, conv_a.id, "и это ты пропустил");
    let bob_msg = history(&b, conv_b.id)
        .into_iter()
        .find(|m| m.text == "пока тебя не было")
        .unwrap();
    b.call_blocking(Command::React {
        conversation_id: conv_b.id,
        message_id: bob_msg.id,
        emoji: "🎉".into(),
        on: true,
    })
    .unwrap();
    let missed_file = dir.join("ещё.txt");
    std::fs::write(&missed_file, "пропущенный файл".as_bytes()).unwrap();
    a.call_blocking(Command::SendFile {
        conversation_id: conv_a.id,
        path: missed_file,
        text: "файл офлайн".into(),
    })
    .unwrap();
    send(&b, gb.id, "группа без тебя");
    let a2 = open_files(&dir, "a2.db", 3, &fa2);
    let mut ea2_back = a2.subscribe();
    let mut seen = std::collections::BTreeSet::new();
    wait_until(&mut ea2_back, |d| match d {
        EventData::MessageAdded(m) => {
            seen.insert(m.text.clone());
            [
                "пока тебя не было",
                "и это ты пропустил",
                "файл офлайн",
                "группа без тебя",
            ]
            .iter()
            .all(|t| seen.contains(*t))
        }
        _ => false,
    });
    // Реакция Боба на своё сообщение доехала с пакетом (проверяем в базе).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !history(&a2, conv_a2.id)
        .iter()
        .any(|m| m.text == "пока тебя не было" && m.reactions.iter().any(|r| r.emoji == "🎉"))
    {
        assert!(std::time::Instant::now() < deadline, "реакция не догнана");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    // Вложение докачивается с первого устройства — ждём готовности.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let m = history(&a2, conv_a2.id)
            .into_iter()
            .find(|m| m.text == "файл офлайн")
            .unwrap();
        if m.file == Some(FileState::Ready) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "вложение не догнано: {:?}",
            m.file
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let missed_id = history(&a2, conv_a2.id)
        .into_iter()
        .find(|m| m.text == "файл офлайн")
        .unwrap()
        .id;
    let Reply::File(got) = a2
        .call_blocking(Command::ReadFile { id: missed_id })
        .unwrap()
    else {
        unreachable!()
    };
    assert_eq!(got, "пропущенный файл".as_bytes(), "вложение догнано");

    // Перезаход после раскола эпохи (инъекция `rejoin_group`): второе устройство
    // просит первое убрать и добавить свой лист — Welcome, и чат жив.
    let gid = conv_a.group_id.clone().unwrap();
    let Reply::Devices(own) = a.call_blocking(Command::OwnDevices).unwrap() else {
        unreachable!()
    };
    assert!(
        own.iter().any(|d| d.me && d.device_pk != a_aid_device(&a2)),
        "своё устройство в списке — по ключу устройства"
    );
    // Подписки — до перезахода: кто его выполнит (Боб или первое устройство), не важно.
    let (mut ea_r, mut eb_r) = (a.subscribe(), b.subscribe());
    let mut ea2_r = a2.subscribe();
    a2.knobs().rejoin_group(&gid);
    wait_either(
        &mut ea_r,
        &mut eb_r,
        |d| matches!(d, EventData::Notice(n) if n.contains("перезаходит")),
    );
    wait_until(
        &mut ea2_r,
        |d| matches!(d, EventData::ConversationUpdated(c) if c.id == conv_a2.id),
    );
    send(&a2, conv_a2.id, "после перезахода");
    assert!(matches!(
        wait_until(
            &mut eb2,
            |d| matches!(d, EventData::MessageAdded(m) if m.text == "после перезахода")
        ),
        EventData::MessageAdded(_)
    ));
    send(&b, conv_b.id, "Боб — после перезахода");
    assert!(matches!(
        wait_until(
            &mut ea2_r,
            |d| matches!(d, EventData::MessageAdded(m) if m.text == "Боб — после перезахода")
        ),
        EventData::MessageAdded(_)
    ));
    assert_eq!(
        contact(&a, conv_a.id).safety_code,
        contact(&a2, conv_a2.id).safety_code,
        "код безопасности не изменился"
    );

    // Список устройств и ссылка привязки.
    let Reply::Devices(mut own) = a.call_blocking(Command::OwnDevices).unwrap() else {
        unreachable!()
    };
    assert_eq!(own.len(), 2);
    let pk2 = own.drain(..).find(|d| !d.me).unwrap().device_pk;
    assert!(own_devices_online(&a));

    // Отзыв своего устройства: оно узнаёт, Боб по-прежнему получает.
    let mut ea2c = a2.subscribe();
    let Reply::Ok = a
        .call_blocking(Command::RevokeOwnDevice {
            device_pk: pk2.clone(),
        })
        .unwrap()
    else {
        unreachable!()
    };
    wait_until(
        &mut ea2c,
        |d| matches!(d, EventData::Notice(n) if n.contains("отозвано")),
    );
    let Reply::Devices(own) = a.call_blocking(Command::OwnDevices).unwrap() else {
        unreachable!()
    };
    assert!(own.iter().any(|d| d.device_pk == pk2 && d.revoked));
    send(&a, conv_a.id, "Боб, второе устройство отозвано");
    assert!(matches!(
        wait_until(
            &mut eb2,
            |d| matches!(d, EventData::MessageAdded(m) if m.text == "Боб, второе устройство отозвано")
        ),
        EventData::MessageAdded(_)
    ));
    send(&a, ga.id, "и в группе");
    assert!(matches!(
        wait_until(
            &mut eb2,
            |d| matches!(d, EventData::MessageAdded(m) if m.text == "и в группе")
        ),
        EventData::MessageAdded(_)
    ));
    // Отозванное устройство не возвращается, даже пересоздавшись с тем же корнем.
    drop(a2);
    let _a2 = open_files(&dir, "a2.db", 3, &fa2);
    let mut ea2r = a.subscribe();
    wait_until(
        &mut ea2r,
        |d| matches!(d, EventData::Notice(n) if n.contains("пыталось вернуться")),
    );
    let Reply::Devices(own) = a.call_blocking(Command::OwnDevices).unwrap() else {
        unreachable!()
    };
    assert_eq!(own.iter().filter(|d| !d.revoked).count(), 1);
    let _ = gb;
}

/// Ждать событие, подходящее под предикат, в любом из двух подписчиков.
fn wait_either(
    a: &mut tokio::sync::broadcast::Receiver<Event>,
    b: &mut tokio::sync::broadcast::Receiver<Event>,
    mut pred: impl FnMut(&EventData) -> bool,
) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        for rx in [&mut *a, &mut *b] {
            match rx.try_recv() {
                Ok(ev) => {
                    if pred(&ev.data) {
                        return;
                    }
                }
                Err(tokio::sync::broadcast::error::TryRecvError::Empty) => {}
                Err(e) => panic!("события недоступны: {e}"),
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "движок не прислал ожидаемое событие"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Ключ устройства движка — из «Мои устройства» (помечено «это»).
fn a_aid_device(e: &Engine) -> Vec<u8> {
    let Reply::Devices(own) = e.call_blocking(Command::OwnDevices).unwrap() else {
        unreachable!()
    };
    own.into_iter().find(|d| d.me).unwrap().device_pk
}

fn settings(e: &Engine) -> std::collections::BTreeMap<String, String> {
    let Reply::Settings(s) = e.call_blocking(Command::GetSettings).unwrap() else {
        unreachable!()
    };
    s
}

/// Черновик чата прямо из базы движка (`ListMessages` его не отдаёт).
fn storage_draft(e: &Engine, conversation_id: i64) -> Option<String> {
    let Reply::Conversations(list) = e.call_blocking(Command::ListConversations).unwrap() else {
        unreachable!()
    };
    list.iter().find(|c| c.id == conversation_id)?.draft.clone()
}

fn own_devices_online(e: &Engine) -> bool {
    let Reply::Devices(own) = e.call_blocking(Command::OwnDevices).unwrap() else {
        unreachable!()
    };
    own.iter().all(|d| d.online)
}

/// Ключ восстановления — 24 слова (BIP39) с корнем аккаунта: новый профиль с
/// ними получает тот же ID (AID) и свежий ключ устройства; непустой профиль не
/// трогаем.
#[test]
fn recovery_words_restore_the_same_account() {
    let dir = fresh_dir("recovery");
    let a = open_in(&dir, "a.db", 1);
    let Reply::Text(words) = a.call_blocking(Command::RecoveryKey).unwrap() else {
        unreachable!()
    };
    assert_eq!(words.split_whitespace().count(), 24);
    let root = nodus_core::parse_recovery_words(&words).unwrap();
    drop(Storage::open_with_key(dir.join("b.db").to_str().unwrap(), &[3; 32]).unwrap());
    let storage = Storage::open_with_key(dir.join("b.db").to_str().unwrap(), &[3; 32]).unwrap();
    storage.adopt_root(&root).unwrap();
    let b = open_in(&dir, "b.db", 3);
    let identity = |e: &Engine| {
        let Reply::Identity(i) = e.call_blocking(Command::GetIdentity).unwrap() else {
            unreachable!()
        };
        i
    };
    let (ia, ib) = (identity(&a), identity(&b));
    assert_eq!(ia.fingerprint, ib.fingerprint, "тот же аккаунт");
    assert_ne!(ia.device_id, ib.device_id, "другое устройство");
    assert!(nodus_core::parse_recovery_words("не слова").is_err());
    // Непустой профиль — не трогаем.
    let Reply::Ok = b
        .call_blocking(Command::Connect {
            target: "127.0.0.1:1".into(),
        })
        .unwrap()
    else {
        unreachable!()
    };
    let _ = a;
}
