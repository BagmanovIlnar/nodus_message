//! Спайк A (план, M0): состояние MLS (OpenMLS) и данные приложения — в одной
//! транзакции SQLite. Проверка ADR-011: откат стирает и группу, и строку outbox,
//! и «съеденный» KeyPackage; коммит сохраняет всё.
//!
//! Группа из N участников (N = 2, 3, 10): одно добавление, Welcome в транзакции,
//! обмен сообщениями, добавление нового и удаление участника (удалённый больше не
//! расшифровывает), одинаковый экспортный секрет у всех (из него — ключи звонков,
//! ADR-018), «перезапуск» из файлов и время коммитов.
//!
//! Запуск из этого каталога: `cargo run --release` (N = 2, 3, 10) или `cargo run --release -- 10`.

use openmls::prelude::tls_codec::{Deserialize, Serialize};
use openmls::prelude::*;
use openmls_basic_credential::SignatureKeyPair;
use openmls_rust_crypto::RustCrypto;
use openmls_sqlite_storage::{Codec, Connection, SqliteStorageProvider};
use openmls_traits::OpenMlsProvider;
use openmls_traits::storage::{CURRENT_VERSION, StorageProvider};
use rusqlite::params;
use std::iter::once;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Набор из ADR-008.
const SUITE: Ciphersuite = Ciphersuite::MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519;

/// Таблицы приложения — те же, что в плане (4.5), минимальный набор.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS messages (
    id INTEGER PRIMARY KEY,
    group_id BLOB NOT NULL,
    sender TEXT NOT NULL,
    body TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS outbox (
    id INTEGER PRIMARY KEY,
    group_id BLOB NOT NULL,
    body TEXT NOT NULL,
    state TEXT NOT NULL
);";

/// JSON-кодек для blob'ов провайдера (как в тестах openmls_sqlite_storage).
#[derive(Default)]
struct JsonCodec;

impl Codec for JsonCodec {
    type Error = serde_json::Error;

    fn to_vec<T: serde::Serialize>(value: &T) -> Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(value)
    }

    fn from_slice<T: serde::de::DeserializeOwned>(slice: &[u8]) -> Result<T, Self::Error> {
        serde_json::from_slice(slice)
    }
}

type Storage = SqliteStorageProvider<JsonCodec, Rc<Connection>>;

/// `OpenMlsRustCrypto` умеет только MemoryStorage — собираем свой провайдер.
struct Provider<S> {
    crypto: RustCrypto,
    storage: S,
}

impl<S: StorageProvider<CURRENT_VERSION>> OpenMlsProvider for Provider<S> {
    type CryptoProvider = RustCrypto;
    type RandProvider = RustCrypto;
    type StorageProvider = S;

    fn storage(&self) -> &S {
        &self.storage
    }

    fn crypto(&self) -> &RustCrypto {
        &self.crypto
    }

    fn rand(&self) -> &RustCrypto {
        &self.crypto
    }
}

struct Identity {
    credential: CredentialWithKey,
    keys: SignatureKeyPair,
}

/// Один участник: своя база, свой провайдер и (после Welcome) своя группа.
struct Peer {
    conn: Rc<Connection>,
    provider: Provider<Storage>,
    group: Option<MlsGroup>,
}

fn connect(path: &Path) -> Peer {
    let mut conn = Connection::open(path).unwrap();
    SqliteStorageProvider::<JsonCodec, _>::new(&mut conn)
        .run_migrations()
        .unwrap();
    conn.pragma_update(None, "journal_mode", "WAL").unwrap();
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    conn.execute_batch(SCHEMA).unwrap();
    let conn = Rc::new(conn);
    // `Rc` даёт провайдеру и транзакции приложения одну и ту же connection.
    Peer {
        provider: Provider {
            crypto: RustCrypto::default(),
            storage: SqliteStorageProvider::new(conn.clone()),
        },
        conn,
        group: None,
    }
}

fn identity(name: &str, p: &Provider<Storage>) -> Identity {
    let keys = SignatureKeyPair::new(SUITE.signature_algorithm()).unwrap();
    keys.store(p.storage()).unwrap();
    Identity {
        credential: CredentialWithKey {
            credential: BasicCredential::new(name.as_bytes().to_vec()).into(),
            signature_key: keys.to_public_vec().into(),
        },
        keys,
    }
}

fn key_package(p: &Provider<Storage>, id: &Identity) -> KeyPackage {
    KeyPackage::builder()
        .build(SUITE, p, &id.keys, id.credential.clone())
        .unwrap()
        .key_package()
        .clone()
}

fn join_config() -> MlsGroupJoinConfig {
    MlsGroupJoinConfig::builder()
        .use_ratchet_tree_extension(true)
        .build()
}

/// Принять Welcome (много записей состояния MLS) и записать строку в outbox
/// приложения в одной транзакции. `commit = false` — сбой до коммита.
fn join_and_enqueue(
    peer: &Peer,
    welcome: &Welcome,
    group_id: &GroupId,
    note: &str,
    commit: bool,
) -> MlsGroup {
    let tx = peer.conn.unchecked_transaction().unwrap();
    let group =
        StagedWelcome::new_from_welcome(&peer.provider, &join_config(), welcome.clone(), None)
            .and_then(|staged| staged.into_group(&peer.provider))
            .unwrap_or_else(|e| panic!("welcome: {e:?}"));
    assert_eq!(group.group_id(), group_id);
    tx.execute(
        "INSERT INTO outbox (group_id, body, state) VALUES (?1, ?2, 'QUEUED_LOCAL')",
        params![group_id.as_slice(), note.as_bytes()],
    )
    .unwrap();
    if commit {
        tx.commit().unwrap();
    } else {
        tx.rollback().unwrap();
    }
    group
}

/// Число строк в каждой таблице — снимок состояния базы целиком.
fn snapshot(conn: &Connection) -> Vec<String> {
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    tables
        .iter()
        .map(|t| {
            let n: i64 = conn
                .query_row(&format!("SELECT COUNT(*) FROM \"{t}\""), [], |r| r.get(0))
                .unwrap();
            format!("{t}={n}")
        })
        .collect()
}

fn wire(msg: &MlsMessageOut) -> Vec<u8> {
    msg.tls_serialize_detached().unwrap()
}

fn welcome_of(msg: MlsMessageOut) -> Welcome {
    let incoming: MlsMessageIn = msg.into();
    let MlsMessageBodyIn::Welcome(welcome) = incoming.extract() else {
        panic!("ожидали Welcome");
    };
    welcome
}

fn send(alice: &mut Peer, id: &Identity, text: &[u8]) -> Vec<u8> {
    wire(
        &alice
            .group
            .as_mut()
            .unwrap()
            .create_message(&alice.provider, &id.keys, text)
            .unwrap(),
    )
}

/// `None` — сообщение не расшифровано (например, участник удалён из группы).
fn app_bytes(peer: &mut Peer, wire: &[u8]) -> Option<Vec<u8>> {
    let incoming = MlsMessageIn::tls_deserialize(&mut &wire[..]).unwrap();
    let msg = incoming.try_into_protocol_message().ok()?;
    let Ok(msg) = peer
        .group
        .as_mut()
        .unwrap()
        .process_message(&peer.provider, msg)
    else {
        return None;
    };
    match msg.into_content() {
        ProcessedMessageContent::ApplicationMessage(app) => Some(app.into_bytes()),
        _ => None,
    }
}

/// Обработать коммит и перейти в новую эпоху.
fn commit(peer: &mut Peer, wire: &[u8]) {
    let incoming = MlsMessageIn::tls_deserialize(&mut &wire[..]).unwrap();
    let msg = incoming.try_into_protocol_message().unwrap();
    let msg = peer
        .group
        .as_mut()
        .unwrap()
        .process_message(&peer.provider, msg)
        .unwrap_or_else(|e| panic!("участник не принял коммит: {e:?}"));
    let ProcessedMessageContent::StagedCommitMessage(staged) = msg.into_content() else {
        panic!("ожидали коммит");
    };
    peer.group
        .as_mut()
        .unwrap()
        .merge_staged_commit(&peer.provider, *staged)
        .unwrap();
}

/// Экспортный секрет эпохи — из него будут ключи звонков (ADR-018).
fn call_key(peer: &Peer) -> Vec<u8> {
    peer.group
        .as_ref()
        .unwrap()
        .export_secret(&peer.provider.crypto, "nodus-call-v1", &[], 32)
        .unwrap()
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn scenario(n: usize) {
    let dir = std::env::temp_dir().join(format!("nodus-spike-a-{n}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let files: Vec<PathBuf> = (0..=n).map(|i| dir.join(format!("m{i}.db"))).collect();
    let mut ids = Vec::new();
    let mut peers = Vec::new();
    for (i, file) in files.iter().enumerate() {
        let peer = connect(file);
        let name = match i {
            0 => "Алиса".to_owned(),
            i if i == n => "Новый".to_owned(),
            i => format!("Участник {i}"),
        };
        ids.push(identity(&name, &peer.provider));
        peers.push(peer);
    }
    // «Новый» присоединится позже, «Участник 1» будет удалён.
    let newbie_kp = key_package(&peers[n].provider, &ids[n]);
    let group_id;

    {
        // 1. Алиса создаёт группу и одним коммитом добавляет остальных.
        let kps: Vec<KeyPackage> = (1..n)
            .map(|i| key_package(&peers[i].provider, &ids[i]))
            .collect();
        let config = MlsGroupCreateConfig::builder()
            .ciphersuite(SUITE)
            .use_ratchet_tree_extension(true)
            .build();
        let mut group = MlsGroup::new(
            &peers[0].provider,
            &ids[0].keys,
            &config,
            ids[0].credential.clone(),
        )
        .unwrap();
        let started = Instant::now();
        let (add_commit, welcome, _info) = group
            .add_members(&peers[0].provider, &ids[0].keys, &kps)
            .unwrap();
        group.merge_pending_commit(&peers[0].provider).unwrap();
        let add_time = started.elapsed();
        let add_len = wire(&add_commit).len();
        peers[0].group = Some(group);
        group_id = peers[0].group.as_ref().unwrap().group_id().clone();
        let welcome = welcome_of(welcome);
        let welcome_len = welcome.tls_serialize_detached().unwrap().len();

        // 2. Welcome: сначала сбой до коммита (база как была, группы нет, KeyPackage
        //    цел), затем коммит. Замеряем обработку Welcome у каждого.
        let mut join_time = Duration::ZERO;
        for peer in &mut peers[1..n] {
            let before = snapshot(&peer.conn);
            let note = "привет";
            join_and_enqueue(peer, &welcome, &group_id, note, false);
            assert_eq!(
                snapshot(&peer.conn),
                before,
                "откат должен вернуть всё как было"
            );
            assert!(
                MlsGroup::load(peer.provider.storage(), &group_id)
                    .unwrap()
                    .is_none()
            );
            let started = Instant::now();
            peer.group = Some(join_and_enqueue(peer, &welcome, &group_id, note, true));
            join_time = join_time.max(started.elapsed());
        }

        // `others[j]` — участник с файлом m(j+1): остальные, удалённый и «Новый».
        let (alice, others) = peers.split_at_mut(1);
        let alice = &mut alice[0];
        assert_eq!(alice.group.as_ref().unwrap().members().count(), n);

        // 3. Сообщение приложения расшифровывают все.
        let text = format!("привет группе из {n}");
        let msg_wire = send(alice, &ids[0], text.as_bytes());
        for p in &mut others[..n - 1] {
            assert_eq!(app_bytes(p, &msg_wire), Some(text.clone().into_bytes()));
        }

        // 4. Добавление нового и удаление участника: коммиты доходят до всех.
        let group = alice.group.as_mut().unwrap();
        let started = Instant::now();
        let (add, welcome, _info) = group
            .add_members(&alice.provider, &ids[0].keys, &[newbie_kp])
            .unwrap();
        group.merge_pending_commit(&alice.provider).unwrap();
        let readd_time = started.elapsed();
        let add = wire(&add);
        for p in &mut others[..n - 1] {
            commit(p, &add);
        }
        let newbie = &mut others[n - 1];
        newbie.group = Some(join_and_enqueue(
            newbie,
            &welcome_of(welcome),
            &group_id,
            "привет",
            true,
        ));

        let group = alice.group.as_mut().unwrap();
        let leaf = group
            .member_leaf_index(&ids[1].credential.credential)
            .unwrap();
        let started = Instant::now();
        let (remove, _welcome, _info) = group
            .remove_members(&alice.provider, &ids[0].keys, &[leaf])
            .unwrap();
        group.merge_pending_commit(&alice.provider).unwrap();
        let remove_time = started.elapsed();
        let remove = wire(&remove);
        for p in &mut others[1..] {
            commit(p, &remove);
        }
        for p in once(&*alice).chain(others[1..].iter()) {
            assert_eq!(p.group.as_ref().unwrap().members().count(), n);
        }

        // 5. После удаления все читают, удалённый — нет.
        let (removed, rest) = others.split_at_mut(1);
        let text = "после удаления".to_owned();
        let after_wire = send(alice, &ids[0], text.as_bytes());
        for p in &mut *rest {
            assert_eq!(app_bytes(p, &after_wire), Some(text.clone().into_bytes()));
        }
        assert!(
            app_bytes(&mut removed[0], &after_wire).is_none(),
            "удалённый не должен расшифровывать"
        );

        // 6. Экспортный секрет одинаков у всех оставшихся.
        let key = call_key(alice);
        for p in rest {
            assert_eq!(call_key(p), key);
        }

        println!(
            "N = {n}: коммит добавления {} участников — {:.1} мс ({} байт), Welcome — {:.1} мс на участника ({} байт); добавление нового — {:.1} мс, удаление — {:.1} мс; сообщения {} и {} байт; после удаления {} участников, удалённый не читает, секрет звонка одинаков",
            n - 1,
            ms(add_time),
            add_len,
            ms(join_time),
            welcome_len,
            ms(readd_time),
            ms(remove_time),
            msg_wire.len(),
            after_wire.len(),
            n
        );
    }

    // 7. «Перезапуск»: новые подключения к тем же файлам — группы и секреты эпох
    //    читаются из базы, сообщение расшифровывается (удалённый его по-прежнему
    //    не читает: его локальная группа осталась в старой эпохе).
    drop(peers);
    let mut again: Vec<Peer> = files.iter().map(|f| connect(f)).collect();
    for p in again.iter_mut() {
        p.group = MlsGroup::load(p.provider.storage(), &group_id).unwrap();
        assert!(p.group.is_some(), "группа должна быть в базе");
    }
    let text = "после перезапуска".to_owned();
    let restart_wire = send(&mut again[0], &ids[0], text.as_bytes());
    for p in again.iter_mut().skip(2) {
        assert_eq!(app_bytes(p, &restart_wire), Some(text.clone().into_bytes()));
    }
    assert!(app_bytes(&mut again[1], &restart_wire).is_none());
    println!(
        "N = {n}: перезапуск — {} групп загружено из файлов, сообщение {} байт расшифровано",
        again.len(),
        restart_wire.len()
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

fn main() {
    let sizes: Vec<usize> = std::env::args()
        .skip(1)
        .map(|a| a.parse().expect("N — число участников"))
        .collect();
    for n in sizes.is_empty().then_some(vec![2, 3, 10]).unwrap_or(sizes) {
        scenario(n);
    }
}
