//! Релей сырыми клиентами: регистрация с доказательством свежести, каналы между
//! двумя AID, «не в сети», уход и повторное подключение.

use ed25519_dalek::{Signer, SigningKey};
use nodus_protocol::RelayFrame;
use nodus_protocol::nodus::protocol::v1::Hello;
use prost::Message;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

struct Client {
    stream: TcpStream,
    dec: nodus_protocol::framing::Decoder,
    aid: Vec<u8>,
    device: [u8; 32],
}

fn identity(root: u8, device: u8) -> (Hello, SigningKey, Vec<u8>) {
    let (root, device) = (
        SigningKey::from_bytes(&[root; 32]),
        SigningKey::from_bytes(&[device; 32]),
    );
    let mut c = nodus_protocol::nodus::protocol::v1::DeviceCredential {
        protocol_version: nodus_protocol::PROTOCOL_VERSION,
        aid: nodus_protocol::aid(&root.verifying_key().to_bytes()).to_vec(),
        device_id: vec![7; 16],
        device_pk: device.verifying_key().to_bytes().to_vec(),
        issued_at_s: 1,
        expiry_s: 0,
        serial: vec![9; 16],
        capabilities: 0,
        signature: vec![],
    };
    c.signature = root
        .sign(&nodus_protocol::device_credential(&c).unwrap())
        .to_bytes()
        .to_vec();
    let mut h = Hello {
        version_min: 1,
        version_max: 1,
        aid: c.aid.clone(),
        device_id: c.device_id.clone(),
        credential: Some(c),
        revocations_digest: [0u8; 32].to_vec(),
        features: vec!["mls".into()],
        max_envelope: 1,
        max_frame: 1,
        nonce: vec![3; 32],
        timestamp_ms: 1,
        connection_id: vec![4; 16],
        signature: vec![],
    };
    h.signature = device
        .sign(&nodus_protocol::hello(&h).unwrap())
        .to_bytes()
        .to_vec();
    (h, device, root.verifying_key().to_bytes().to_vec())
}

fn send(c: &mut Client, f: &RelayFrame) {
    let mut wire = Vec::new();
    nodus_protocol::relay::encode(f, &mut wire).unwrap();
    c.stream.write_all(&wire).unwrap();
}

fn recv(c: &mut Client) -> RelayFrame {
    let mut buf = [0u8; 16 * 1024];
    loop {
        if let Some(body) = c.dec.pop() {
            return postcard::from_bytes(&body).unwrap();
        }
        let n = c.stream.read(&mut buf).unwrap();
        assert!(n > 0, "релей закрыл соединение");
        c.dec.feed(&buf[..n]).unwrap();
    }
}

/// Что релей рассылает остальным о подключившемся клиенте.
fn joined(c: &Client) -> RelayFrame {
    RelayFrame::Joined {
        aid: c.aid.clone(),
        device: c.device.to_vec(),
    }
}

fn register(addr: std::net::SocketAddr, root: u8, device: u8) -> Client {
    let mut stream = TcpStream::connect(addr).unwrap();
    let (hello, device, root_pk) = identity(root, device);
    let mut wire = Vec::new();
    nodus_protocol::relay::encode(
        &RelayFrame::Hello {
            signed: hello.encode_to_vec(),
            root: root_pk,
        },
        &mut wire,
    )
    .unwrap();
    stream.write_all(&wire).unwrap();
    let mut c = Client {
        stream,
        dec: nodus_protocol::framing::Decoder::new(),
        aid: hello.aid.clone(),
        device: device.verifying_key().to_bytes(),
    };
    let RelayFrame::Challenge { nonce } = recv(&mut c) else {
        panic!("ждали Challenge")
    };
    let sig = device
        .sign(&nodus_protocol::relay_proof(&hello, &nonce).unwrap())
        .to_bytes()
        .to_vec();
    send(&mut c, &RelayFrame::Proof { signature: sig });
    c
}

fn spool() -> (nodus_relay::Relay, std::net::SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    (nodus_relay::serve(listener).unwrap(), addr)
}

#[test]
fn clients_meet_through_pipes() {
    let (_relay, addr) = spool();
    let mut a = register(addr, 1, 2);
    assert_eq!(recv(&mut a), RelayFrame::Welcome { online: vec![] });
    let mut b = register(addr, 3, 4);
    assert_eq!(
        recv(&mut b),
        RelayFrame::Welcome {
            online: vec![a.aid.clone()]
        }
    );
    assert_eq!(recv(&mut a), joined(&b));

    // А → Б: обе стороны получают номер канала, байты ходят туда и обратно.
    send(
        &mut a,
        &RelayFrame::Open {
            tag: 7,
            to: b.aid.clone(),
            device: None,
        },
    );
    assert_eq!(recv(&mut a), RelayFrame::Opened { tag: 7, pipe: 1 });
    assert_eq!(
        recv(&mut b),
        RelayFrame::Incoming {
            pipe: 1,
            from: a.aid.clone()
        }
    );
    send(
        &mut a,
        &RelayFrame::Data {
            pipe: 1,
            bytes: vec![1, 2, 3],
        },
    );
    assert_eq!(
        recv(&mut b),
        RelayFrame::Data {
            pipe: 1,
            bytes: vec![1, 2, 3]
        }
    );
    send(
        &mut b,
        &RelayFrame::Data {
            pipe: 1,
            bytes: vec![9],
        },
    );
    assert_eq!(
        recv(&mut a),
        RelayFrame::Data {
            pipe: 1,
            bytes: vec![9]
        }
    );
    send(&mut a, &RelayFrame::Ping);
    assert_eq!(recv(&mut a), RelayFrame::Pong);

    // Неизвестный адресат и сам себе — «не в сети».
    send(
        &mut a,
        &RelayFrame::Open {
            tag: 8,
            to: vec![5; 32],
            device: None,
        },
    );
    assert_eq!(recv(&mut a), RelayFrame::Offline { tag: 8 });
    let me = a.aid.clone();
    send(
        &mut a,
        &RelayFrame::Open {
            tag: 9,
            to: me,
            device: None,
        },
    );
    assert_eq!(recv(&mut a), RelayFrame::Offline { tag: 9 });

    // Б закрыл канал — А получает Close; данные в закрытый канал — Close в ответ.
    send(&mut b, &RelayFrame::Close { pipe: 1 });
    assert_eq!(recv(&mut a), RelayFrame::Close { pipe: 1 });
    send(
        &mut a,
        &RelayFrame::Data {
            pipe: 1,
            bytes: vec![1],
        },
    );
    assert_eq!(recv(&mut a), RelayFrame::Close { pipe: 1 });

    // Б ушёл — А видит Left и Close по живому каналу; повторное подключение Б заменяет старое.
    send(
        &mut a,
        &RelayFrame::Open {
            tag: 10,
            to: b.aid.clone(),
            device: None,
        },
    );
    assert_eq!(recv(&mut a), RelayFrame::Opened { tag: 10, pipe: 2 });
    assert!(
        matches!(recv(&mut b), RelayFrame::Incoming { pipe: 2, .. }),
        "Б не получил канал"
    );
    drop(b);
    assert_eq!(recv(&mut a), RelayFrame::Close { pipe: 2 });
    assert_eq!(recv(&mut a), RelayFrame::Left(b_aid(addr, 3)));
    let mut b2 = register(addr, 3, 4);
    assert_eq!(
        recv(&mut b2),
        RelayFrame::Welcome {
            online: vec![a.aid.clone()]
        }
    );
    assert_eq!(recv(&mut a), joined(&b2));
}

fn b_aid(_addr: std::net::SocketAddr, root: u8) -> Vec<u8> {
    identity(root, 4).0.aid
}

/// Каналы — не без меры: 129‑й к тому же клиенту получает «не в сети», релей жив.
#[test]
fn pipes_are_capped_per_client() {
    let (_relay, addr) = spool();
    let mut a = register(addr, 1, 2);
    assert_eq!(recv(&mut a), RelayFrame::Welcome { online: vec![] });
    let mut b = register(addr, 3, 4);
    recv(&mut b);
    recv(&mut a);
    for tag in 0..128u64 {
        send(
            &mut a,
            &RelayFrame::Open {
                tag,
                to: b.aid.clone(),
                device: None,
            },
        );
        assert_eq!(recv(&mut a), RelayFrame::Opened { tag, pipe: tag + 1 });
        assert!(matches!(recv(&mut b), RelayFrame::Incoming { pipe, .. } if pipe == tag + 1));
    }
    send(
        &mut a,
        &RelayFrame::Open {
            tag: 128,
            to: b.aid.clone(),
            device: None,
        },
    );
    assert_eq!(recv(&mut a), RelayFrame::Offline { tag: 128 });
    // Каналы закрываются — квота освобождается.
    for pipe in 1..=128u64 {
        send(&mut a, &RelayFrame::Close { pipe });
    }
    send(
        &mut a,
        &RelayFrame::Open {
            tag: 200,
            to: b.aid.clone(),
            device: None,
        },
    );
    assert!(matches!(recv(&mut a), RelayFrame::Opened { tag: 200, .. }));
}

/// Флуд подключений с одного адреса: 60 в минуту проходит, 61‑е закрывается
/// не читая; обычные регистрации в пределах лимита работают как раньше.
#[test]
fn connections_are_rate_limited_per_ip() {
    let (_relay, addr) = spool();
    let mut c = register(addr, 1, 1);
    assert_eq!(recv(&mut c), RelayFrame::Welcome { online: vec![] });
    let streams: Vec<_> = (1..60).map(|_| TcpStream::connect(addr).unwrap()).collect();
    let mut extra = TcpStream::connect(addr).unwrap();
    let _ = extra.set_read_timeout(Some(Duration::from_secs(5)));
    assert_eq!(
        extra.read(&mut [0u8; 1]).unwrap(),
        0,
        "61‑е подключение с адреса закрыто сразу"
    );
    drop(streams);
}

#[test]
fn registration_requires_fresh_valid_proof() {
    let (_relay, addr) = spool();
    // Чужой корневой ключ: креденшел не сходится.
    let mut stream = TcpStream::connect(addr).unwrap();
    let (hello, _, _) = identity(1, 2);
    let mut wire = Vec::new();
    nodus_protocol::relay::encode(
        &RelayFrame::Hello {
            signed: hello.encode_to_vec(),
            root: vec![9; 32],
        },
        &mut wire,
    )
    .unwrap();
    stream.write_all(&wire).unwrap();
    assert_eq!(
        stream.read(&mut [0u8; 1]).unwrap(),
        0,
        "с чужим корнем закрывают"
    );

    // Повтор чужого Proof с другим nonce не проходит: подпись не сходится.
    let mut stream = TcpStream::connect(addr).unwrap();
    let (hello, device, root_pk) = identity(1, 2);
    let mut wire = Vec::new();
    nodus_protocol::relay::encode(
        &RelayFrame::Hello {
            signed: hello.encode_to_vec(),
            root: root_pk,
        },
        &mut wire,
    )
    .unwrap();
    stream.write_all(&wire).unwrap();
    let dec = nodus_protocol::framing::Decoder::new();
    let mut c = Client {
        stream,
        dec,
        aid: hello.aid.clone(),
        device: device.verifying_key().to_bytes(),
    };
    let RelayFrame::Challenge { nonce } = recv(&mut c) else {
        panic!("ждали Challenge")
    };
    let (_, other_device, _) = identity(1, 8); // не тот ключ устройства
    let sig = other_device
        .sign(&nodus_protocol::relay_proof(&hello, &nonce).unwrap())
        .to_bytes()
        .to_vec();
    send(&mut c, &RelayFrame::Proof { signature: sig });
    c.stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    assert_eq!(
        c.stream.read(&mut [0u8; 1]).unwrap_or(0),
        0,
        "с чужой подписью закрывают"
    );
}

#[test]
fn spool_keeps_items_until_recipient_takes_them() {
    let (relay, addr) = spool();
    let mut a = register(addr, 1, 2);
    assert_eq!(recv(&mut a), RelayFrame::Welcome { online: vec![] });
    let b_aid = identity(3, 4).0.aid;
    // Бота нет — запись принята на хранение; повтор не дублируется; себе и сверх
    // размера — отказ.
    send(
        &mut a,
        &RelayFrame::Store {
            to: b_aid.clone(),
            message: 11,
            bytes: vec![1, 2, 3],
        },
    );
    assert_eq!(recv(&mut a), RelayFrame::Stored { message: 11 });
    send(
        &mut a,
        &RelayFrame::Store {
            to: b_aid.clone(),
            message: 11,
            bytes: vec![1, 2, 3],
        },
    );
    assert_eq!(recv(&mut a), RelayFrame::Stored { message: 11 });
    let me = a.aid.clone();
    send(
        &mut a,
        &RelayFrame::Store {
            to: me,
            message: 12,
            bytes: vec![0],
        },
    );
    assert_eq!(recv(&mut a), RelayFrame::Rejected { message: 12 });
    send(
        &mut a,
        &RelayFrame::Store {
            to: b_aid.clone(),
            message: 13,
            bytes: vec![0; nodus_protocol::RELAY_CHUNK + 1],
        },
    );
    assert_eq!(recv(&mut a), RelayFrame::Rejected { message: 13 });
    assert_eq!(relay.stats().2, 1, "в спуле одна запись");
    // Б появляется — спул отдают при регистрации; А — «забрано».
    let mut b = register(addr, 3, 4);
    assert_eq!(
        recv(&mut b),
        RelayFrame::Welcome {
            online: vec![a.aid.clone()]
        }
    );
    let RelayFrame::Spooled { items } = recv(&mut b) else {
        panic!("ждали Spooled")
    };
    assert_eq!(items.len(), 1);
    assert_eq!(
        (
            items[0].from.clone(),
            items[0].message,
            items[0].bytes.clone()
        ),
        (a.aid.clone(), 11, vec![1, 2, 3])
    );
    send(
        &mut b,
        &RelayFrame::SpoolAck {
            ids: vec![items[0].id],
        },
    );
    assert_eq!(recv(&mut a), joined(&b));
    assert_eq!(
        recv(&mut a),
        RelayFrame::Delivered {
            to: b.aid.clone(),
            messages: vec![11]
        }
    );
    assert_eq!(relay.stats().2, 0, "запись удалена");
    // Б в сети — новая запись отдаётся сразу, повторно не отдаётся.
    send(
        &mut a,
        &RelayFrame::Store {
            to: b.aid.clone(),
            message: 14,
            bytes: vec![4],
        },
    );
    assert_eq!(recv(&mut a), RelayFrame::Stored { message: 14 });
    let RelayFrame::Spooled { items } = recv(&mut b) else {
        panic!("ждали Spooled")
    };
    assert_eq!((items[0].message, items[0].bytes.clone()), (14, vec![4]));
    send(
        &mut b,
        &RelayFrame::SpoolAck {
            ids: vec![items[0].id],
        },
    );
    assert_eq!(
        recv(&mut a),
        RelayFrame::Delivered {
            to: b.aid.clone(),
            messages: vec![14]
        }
    );
    // Квота: больше SPOOL_MAX_ITEMS записей одному адресату не берём.
    let c_aid = identity(5, 6).0.aid;
    let mut accepted = 0;
    let mut rejected = 0;
    for i in 0..250u64 {
        send(
            &mut a,
            &RelayFrame::Store {
                to: c_aid.clone(),
                message: 1000 + i,
                bytes: vec![7],
            },
        );
        match recv(&mut a) {
            RelayFrame::Stored { .. } => accepted += 1,
            RelayFrame::Rejected { .. } => rejected += 1,
            f => panic!("ждали Stored/Rejected, получили {f:?}"),
        }
    }
    assert_eq!((accepted, rejected), (200, 50), "квота спула");
    relay.stop();
}

/// Спул на диске (`--spool-dir`): релей перезапущен — запись на месте и уходит
/// адресату при регистрации; после `SpoolAck` в журнале её нет.
#[test]
fn spool_survives_relay_restart() {
    let dir = std::env::temp_dir().join(format!("nodus-relay-spool-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (relay, addr) = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        (
            nodus_relay::serve_with_spool(listener, Some(dir.clone())).unwrap(),
            addr,
        )
    };
    let mut a = register(addr, 1, 2);
    assert_eq!(recv(&mut a), RelayFrame::Welcome { online: vec![] });
    let b_aid = identity(3, 4).0.aid;
    send(
        &mut a,
        &RelayFrame::Store {
            to: b_aid.clone(),
            message: 21,
            bytes: vec![7, 8, 9],
        },
    );
    assert_eq!(recv(&mut a), RelayFrame::Stored { message: 21 });
    relay.stop();
    assert!(dir.join("spool.bin").is_file(), "журнал на диске");
    // Новый релей на другом порту, тот же каталог.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let relay = nodus_relay::serve_with_spool(listener, Some(dir.clone())).unwrap();
    assert_eq!(relay.stats().2, 1, "запись восстановлена из журнала");
    let mut b = register(addr, 3, 4);
    assert_eq!(recv(&mut b), RelayFrame::Welcome { online: vec![] });
    let RelayFrame::Spooled { items } = recv(&mut b) else {
        panic!("ждём спул");
    };
    assert_eq!(
        (items.len(), items[0].message, items[0].bytes.as_slice()),
        (1, 21, &[7, 8, 9][..])
    );
    send(
        &mut b,
        &RelayFrame::SpoolAck {
            ids: vec![items[0].id],
        },
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while relay.stats().2 != 0 {
        assert!(std::time::Instant::now() < deadline, "запись не снята");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        std::fs::read(dir.join("spool.bin")).unwrap(),
        Vec::<u8>::new(),
        "журнал пуст"
    );
    relay.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Два устройства одного аккаунта — две сессии: канал открывается к конкретному
/// устройству, «без устройства» — к первому; AID «ушёл», только когда ушли все.
#[test]
fn two_devices_of_one_account_are_two_sessions() {
    let (_relay, addr) = spool();
    let mut a = register(addr, 1, 2);
    assert_eq!(recv(&mut a), RelayFrame::Welcome { online: vec![] });
    let mut b1 = register(addr, 3, 4);
    assert_eq!(
        recv(&mut b1),
        RelayFrame::Welcome {
            online: vec![a.aid.clone()]
        }
    );
    let mut b2 = register(addr, 3, 5);
    assert_eq!(recv(&mut b1), joined(&b2));
    let RelayFrame::Welcome { online } = recv(&mut b2) else {
        panic!("ждали Welcome")
    };
    assert_eq!(online.len(), 2, "a и b1 в сети");
    assert_eq!(recv(&mut a), joined(&b1));
    assert_eq!(recv(&mut a), joined(&b2));

    // Без устройства — первое устройство аккаунта (b1).
    send(
        &mut a,
        &RelayFrame::Open {
            tag: 1,
            to: b1.aid.clone(),
            device: None,
        },
    );
    assert_eq!(recv(&mut a), RelayFrame::Opened { tag: 1, pipe: 1 });
    assert!(matches!(
        recv(&mut b1),
        RelayFrame::Incoming { pipe: 1, .. }
    ));
    // Конкретное устройство (b2); b1 об этом не слышит.
    send(
        &mut a,
        &RelayFrame::Open {
            tag: 2,
            to: b1.aid.clone(),
            device: Some(b2.device.to_vec()),
        },
    );
    assert_eq!(recv(&mut a), RelayFrame::Opened { tag: 2, pipe: 2 });
    assert!(matches!(
        recv(&mut b2),
        RelayFrame::Incoming { pipe: 2, .. }
    ));
    // Неизвестное устройство аккаунта — «не в сети».
    send(
        &mut a,
        &RelayFrame::Open {
            tag: 3,
            to: b1.aid.clone(),
            device: Some(vec![0; 32]),
        },
    );
    assert_eq!(recv(&mut a), RelayFrame::Offline { tag: 3 });

    // b1 ушёл: канал с ним закрыт, но аккаунт ещё в сети (b2) — Left нет.
    let aid = b1.aid.clone();
    drop(b1);
    assert_eq!(recv(&mut a), RelayFrame::Close { pipe: 1 });
    drop(b2);
    assert_eq!(recv(&mut a), RelayFrame::Close { pipe: 2 });
    assert_eq!(recv(&mut a), RelayFrame::Left(aid));
}
