//! Движок: поток-владелец [`Storage`], ключей MLS и соединений. Команды — через
//! канал, ответ — будущим (для iced) или блокирующе (для тестов и CLI); события —
//! широковещательно. Входящие кадры и обрывы соединений приходят в тот же поток,
//! поэтому состояние MLS и базы никем не разделяется.

use chacha20poly1305::aead::generic_array::GenericArray;
use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

use crate::mls::{App, Mls};
use crate::model::{
    Attachment, CallState, ContactInfo, Conversation, ConversationKind, DeviceInfo, FileKind,
    FileState, Member, Message, OutboxState, StorageStats, Trust,
};
use crate::net::Stream;
use crate::net::{self, Frame, PeerId};
use crate::now_ms;
use crate::storage::{self, SearchHit, Storage, insert_outgoing};
use crate::testing::Knobs;
use nodus_protocol::RelayFrame;
use nodus_protocol::nodus::protocol::v1::{DeviceCredential, Hello};
use nodus_protocol::preimage;
use openmls::prelude::tls_codec::Deserialize;
use openmls::prelude::{GroupId, MlsMessageBodyIn, MlsMessageIn};
use prost::Message as _;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, oneshot};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("база данных: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("миграция: {0}")]
    Migration(String),
    #[error("ключевница: {0}")]
    Keychain(String),
    #[error("база не открывается этим ключом")]
    BadKey,
    #[error("не найдено: {0}")]
    NotFound(String),
    #[error("файловая система: {0}")]
    Io(#[from] std::io::Error),
    #[error("некорректный ввод: {0}")]
    Invalid(String),
    #[error("защищённый канал: {0}")]
    Mls(String),
    #[error("идентичность: {0}")]
    Identity(String),
    #[error("сеть: {0}")]
    Net(String),
    #[error("ядро остановлено")]
    EngineStopped,
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

impl From<&str> for Error {
    fn from(s: &str) -> Self {
        Self::Invalid(s.into())
    }
}

fn net_err(e: impl std::fmt::Display) -> Error {
    Error::Net(e.to_string())
}

/// Ход рукопожатия и доставки в stderr при `NODUS_TRACE=1`.
pub(crate) fn trace(s: impl std::fmt::Display) {
    if std::env::var_os("NODUS_TRACE").is_some() {
        eprintln!("nodus: {s}");
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    ListConversations,
    /// Новая группа из личных чатов `members` — все в сети: состав и ключи по MLS,
    /// Welcome каждому по его соединению. Чат появляется событием; не вышло —
    /// ошибка в ответе.
    CreateGroup {
        name: String,
        members: Vec<i64>,
    },
    /// Добавить в группу личные чаты `members` (все в сети).
    GroupAdd {
        conversation_id: i64,
        members: Vec<i64>,
    },
    /// Состав группы: имена, AID и отметка «это мы».
    GroupMembers {
        conversation_id: i64,
    },
    /// Исключить участника из группы (коммит MLS от нас; только администратор).
    GroupRemove {
        conversation_id: i64,
        member: Vec<u8>,
    },
    /// Назначить участника администратором (только администратор).
    GroupAdmin {
        conversation_id: i64,
        member: Vec<u8>,
    },
    /// `before` — id, с которого начинаются более старые (подгрузка при прокрутке).
    LoadMessages {
        conversation_id: i64,
        before: Option<i64>,
        limit: usize,
    },
    SendMessage {
        conversation_id: i64,
        text: String,
        reply_to: Option<i64>,
    },
    /// Принять чат из секции «Запросы» (или заблокировать его — `SetChatBlocked`).
    /// Ответ сам по себе тоже принимает.
    AcceptRequest {
        conversation_id: i64,
    },
    /// Переслать сообщение в другой чат: своя копия с подписью, от кого.
    ForwardMessage {
        id: i64,
        to: i64,
    },
    SetDraft {
        conversation_id: i64,
        draft: Option<String>,
    },
    SetPinned {
        conversation_id: i64,
        /// `None` — открепить.
        message_id: Option<i64>,
    },
    EditMessage {
        id: i64,
        text: String,
    },
    DeleteMessage {
        id: i64,
    },
    /// Закрепить чат в списке (`SetChatPinned`) или выключить у него звук.
    SetChatPinned {
        conversation_id: i64,
        on: bool,
    },
    SetChatMuted {
        conversation_id: i64,
        on: bool,
    },
    /// Удалить чат вместе с историей; «Избранное» не удаляется.
    DeleteChat {
        conversation_id: i64,
    },
    /// Имя, короткий ID, отпечаток и устройство — для окна настроек.
    GetIdentity,
    /// Сколько занято (база, вложения, по чатам) — экран «Хранилище».
    StorageStats,
    /// Удалить скачанные вложения с диска (сообщения остаются).
    ClearAttachments,
    /// Ссылка приглашения `nodus://invite#…` от нашего имени.
    GetInvite,
    /// Привязать новое устройство: ссылка `nodus://device#…` с корневым ключом
    /// (показывать только своему новому устройству — QR).
    PairInvite,
    /// Устройства нашего аккаунта.
    OwnDevices,
    /// Ключ восстановления (24 слова): новый аккаунт с тем же корнем.
    RecoveryKey,
    /// Ссылка на сообщение `nodus://msg#…` — для «Скопировать ссылку».
    MessageLink {
        id: i64,
    },
    /// Сообщение по ссылке: найдено — `Reply::LinkTarget` для перехода к нему.
    OpenMessageLink {
        url: String,
    },
    /// Отозвать своё устройство: лист уходит из всех групп, соединение рвётся.
    /// Другое своё устройство в сети — попросим его (наименьший ключ), чтобы
    /// два одновременных отзыва не раскололи эпоху MLS.
    RevokeOwnDevice {
        device_pk: Vec<u8>,
    },
    /// Ответ на запрос нового устройства о привязке (`EventData::PairRequest`).
    PairApprove {
        conn_id: u64,
        approve: bool,
    },
    /// «Информация о контакте»: ID, код безопасности, устройства, доверие.
    Contact {
        conversation_id: i64,
    },
    /// Отозвать устройство собеседника: исключить его из диалога и общих групп.
    RevokeDevice {
        conversation_id: i64,
        device_pk: Vec<u8>,
    },
    /// Код безопасности сверен с собеседником (вручную, по другому каналу).
    ConfirmSafetyCode {
        conversation_id: i64,
    },
    /// Заблокировать контакт: соединение рвётся, новые рукопожатия отклоняются.
    SetChatBlocked {
        conversation_id: i64,
        on: bool,
    },
    GetSettings,
    SetSetting {
        key: String,
        value: String,
    },
    /// `conversation_id` — искать в одном чате, `None` — по всем.
    Search {
        query: String,
        conversation_id: Option<i64>,
        limit: usize,
    },
    /// Принимать соединения; порт `0` — любой свободный. Ответ — [`Reply::Listening`].
    StartListening {
        port: u16,
    },
    /// Подключиться по адресу (`адрес:порт`) или по ссылке приглашения
    /// (`nodus://invite#…`). Чат появляется событием [`EventData::ConversationUpdated`].
    Connect {
        target: String,
    },
    MarkRead {
        conversation_id: i64,
    },
    /// Отправить ещё раз сообщение, с которым движок сдался («не отправлено»).
    RetryMessage {
        id: i64,
    },
    /// «Позвонить ещё раз»: собеседник не в сети, а его адрес мы помним.
    Reconnect {
        conversation_id: i64,
    },
    /// Отправить файл с подписью (может быть пустой). На диске он лежит
    /// зашифрованным тем же шифротекстом, что уйдёт по проводу.
    SendFile {
        conversation_id: i64,
        path: PathBuf,
        text: String,
    },
    /// Открытое содержимое вложения (для показа и «Сохранить как…»).
    ReadFile {
        id: i64,
    },
    /// Вложение не скачалось — начать заново.
    RetryFile {
        id: i64,
    },
    /// Мы печатаем — собеседнику показать «печатает…».
    Typing {
        conversation_id: i64,
    },
    /// Реакция на сообщение: поставить/заменить эмодзи (`on`) или снять.
    React {
        conversation_id: i64,
        message_id: i64,
        emoji: String,
        on: bool,
    },
    /// Позвонить 1:1 (M8): собеседник должен быть в сети.
    Call {
        conversation_id: i64,
    },
    CallAccept {
        conversation_id: i64,
    },
    /// Положить трубку или отклонить.
    CallHangup {
        conversation_id: i64,
    },
    /// Кадр медиа звонка (µ-law, 20 мс) — собеседнику.
    CallMedia {
        call: i64,
        data: Vec<u8>,
    },
    /// Кадр видео звонка (JPEG) — по каналу чата.
    CallVideo {
        call: i64,
        data: Vec<u8>,
    },
    /// Кадр аудио Opus (20 мс моно 16 кГц) — как аудио: UDP и канал чата.
    CallOpus {
        call: i64,
        data: Vec<u8>,
    },
    /// Резервная копия профиля (M9) в `path` под `passphrase`.
    ExportBackup {
        path: PathBuf,
        passphrase: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    Conversations(Vec<crate::model::Conversation>),
    Messages(Vec<Message>),
    Sent(Message),
    Message(Message),
    Draft,
    Ok,
    Settings(BTreeMap<String, String>),
    Setting,
    Search(Vec<SearchHit>),
    Conversation(Conversation),
    Listening(String),
    Identity(crate::identity::IdentityInfo),
    /// Устройства нашего аккаунта (последнее — это устройство).
    Devices(Vec<crate::storage::OwnDevice>),
    /// Строка для показа (ключ восстановления).
    Text(String),
    StorageStats(StorageStats),
    Invite(String),
    /// Ссылка на сообщение `nodus://msg#…`.
    Link(String),
    /// Сообщение по ссылке — UI переходит к нему.
    LinkTarget(Box<Message>),
    Contact(ContactInfo),
    Members(Vec<Member>),
    File(Vec<u8>),
}

/// Событие с монотонным локальным номером (baseline §16).
#[derive(Clone, Debug)]
pub struct Event {
    pub id: u64,
    pub data: EventData,
}

#[derive(Clone, Debug)]
pub enum EventData {
    ConversationUpdated(crate::model::Conversation),
    MessageAdded(Message),
    MessageUpdated(Message),
    MessageDeleted {
        conversation_id: i64,
        id: i64,
    },
    ConversationDeleted(i64),
    SettingsChanged(String, String),
    /// Собеседник подключился или отключился.
    Presence {
        conversation_id: i64,
        online: bool,
    },
    /// Не получилось: подключение, отправка, чужой формат. Текст — для пользователя.
    Failed(String),
    /// Достойное внимания, но не ошибка (у контакта другое устройство).
    Notice(String),
    /// Новое устройство просит доступ к аккаунту (привязка по нашей ссылке):
    /// показать «Разрешить / Отклонить» — `Command::PairApprove`.
    PairRequest {
        conn_id: u64,
        name: String,
        device: String,
    },
    /// Собеседник печатает в чате; гаснет через несколько секунд самих событий.
    Typing {
        conversation_id: i64,
    },
    /// Релей (ADR‑029): подключились к `address` или потеряли его; переподключение — само.
    Relay {
        connected: bool,
        address: String,
    },
    /// Звонок 1:1 (M8): состояние звонка в чате.
    Call {
        /// Номер звонка — для `CallMedia`.
        call: i64,
        conversation_id: i64,
        state: CallState,
    },
    /// Медиа звонка от собеседника (расшифровано) — интерфейсу на воспроизведение;
    /// `udp` — пришло по UDP (обход NAT удался), иначе по каналу чата.
    Media {
        call: i64,
        data: Vec<u8>,
        udp: bool,
    },
    /// Слушаем входящие по `address` (порт из настроек или `StartListening`).
    Listening(String),
}

/// То, что попадает в поток движка.
pub(crate) enum Input {
    Request(Request),
    Accepted(TcpStream),
    Dialed {
        address: String,
        result: io::Result<TcpStream>,
        /// Фоновый прямой пробник: неудача — без окна «не удалось подключиться».
        quiet: bool,
    },
    Frame(u64, Frame),
    Closed(u64),
    /// Слушатель входящих умер (не оживает 20 с) — прямые адреса нас больше не найдут.
    ListenerDead(String),
    Shutdown,
    /// Релей (ADR‑029): потоки соединения запущены (`generation` — поколение).
    RelayUp {
        generation: u64,
        link: crate::relay::Link,
    },
    /// Релей недоступен или соединение оборвалось; `generation` устаревшего игнорируется.
    RelayDown {
        generation: u64,
        reason: Option<String>,
    },
    /// Кадр медиа по UDP звонка `call` (шифротекст с заголовком «номер ‖ seq»).
    UdpMedia {
        call: i64,
        from: std::net::SocketAddr,
        data: Vec<u8>,
    },
    /// STUN ответил: наш внешний адрес для звонка `call`.
    UdpStun {
        call: i64,
        addr: std::net::SocketAddr,
    },
    /// Релей вызывает: подписать `relay_proof` ключом устройства.
    RelayChallenge {
        generation: u64,
        nonce: [u8; 32],
    },
    /// Регистрация прошла, `online` — кто у релея в сети.
    RelayReady {
        generation: u64,
        online: Vec<Vec<u8>>,
    },
    RelayJoined {
        generation: u64,
        aid: Vec<u8>,
        /// Ключ устройства аккаунта, которое подключилось.
        device: Vec<u8>,
    },
    RelayLeft {
        generation: u64,
        aid: Vec<u8>,
    },
    /// Наш `Open` (`tag`) исполнен — канал `pipe`.
    RelayOpened {
        generation: u64,
        tag: u64,
        pipe: u64,
    },
    /// Адресат `Open` не в сети.
    RelayOffline {
        generation: u64,
        tag: u64,
    },
    /// К нам открыли канал `pipe`; байты — из `rx`.
    RelayIncoming {
        generation: u64,
        pipe: u64,
        from: Vec<u8>,
        rx: mpsc::Receiver<Vec<u8>>,
    },
    /// Релей принял запись в спул (`message` — номер нашего сообщения).
    RelayStored {
        generation: u64,
        message: u64,
    },
    /// Релей отказал (квота, размер).
    RelayRejected {
        generation: u64,
        message: u64,
    },
    /// Релей отдал наш спул.
    RelaySpooled {
        generation: u64,
        items: Vec<nodus_protocol::relay::SpoolItem>,
    },
    /// Адресат забрал наши сообщения из спула.
    RelayDelivered {
        generation: u64,
        to: Vec<u8>,
        messages: Vec<u64>,
    },
}

enum ReplyTo {
    Sync(mpsc::Sender<Result<Reply>>),
    Async(oneshot::Sender<Result<Reply>>),
}

impl ReplyTo {
    fn send(self, reply: Result<Reply>) {
        match self {
            Self::Sync(tx) => {
                let _ = tx.send(reply);
            }
            Self::Async(tx) => {
                let _ = tx.send(reply);
            }
        }
    }
}

pub(crate) struct Request {
    cmd: Command,
    reply: ReplyTo,
}

struct Handle {
    tx: mpsc::Sender<Input>,
    events: broadcast::Sender<Event>,
    knobs: Arc<Knobs>,
}

/// Лимит одного вложения и окно, которым оно качается по проводу.
const MAX_FILE: u64 = 100 * 1024 * 1024;
const FILE_WINDOW: u64 = 512 * 1024;

/// Сколько раз подряд собеседник может промолчать после отправки, прежде чем
/// сообщение признают недоставленным: 10 + 20 + 40 + 80 с.
const MAX_ATTEMPTS: i64 = 4;
/// Как часто движок смотрит, не настал ли срок повтора.
const RETRY_POLL: Duration = Duration::from_millis(500);
/// Простой соединения дольше этого — Ping внутри MLS (как релей), нет Pong
/// дольше `KEEPALIVE_DEAD` — считаем соединение мёртвым (сон, смена сети).
const KEEPALIVE_EVERY: Duration = Duration::from_secs(30);
const KEEPALIVE_DEAD: Duration = Duration::from_secs(90);
/// Входящих соединений: не больше `MAX_HANDSHAKES` рукопожатий одновременно
/// (каждое — 15 с и поток) и `MAX_CONNS` всего; лишние закрываются сразу.
/// Свои звонки и каналы релея не считаются.
const MAX_HANDSHAKES: usize = 64;
const MAX_CONNS: usize = 256;

/// Последний дескриптор закрыт — движок останавливается, соединения рвутся.
impl Drop for Handle {
    fn drop(&mut self) {
        let _ = self.tx.send(Input::Shutdown);
    }
}

#[derive(Clone)]
pub struct Engine(Arc<Handle>);

impl Engine {
    pub fn start(storage: Storage) -> Self {
        // ponytail: общая корзина во временном каталоге; профиль передаёт свою.
        Self::start_with_dir(storage, std::env::temp_dir().join("nodus-files"))
    }

    /// Вложения лежат в `files` зашифрованными; имена — с приставкой из базы
    /// (одна на профиль), чтобы движки с разными базами не мешали друг другу.
    pub fn start_with_dir(storage: Storage, files: PathBuf) -> Self {
        std::fs::create_dir_all(&files).expect("nodus: не создан каталог для вложений");
        let (tx, rx) = mpsc::channel();
        let (events, _) = broadcast::channel(1024);
        let knobs = Arc::new(Knobs::new());
        std::thread::Builder::new()
            .name("nodus-engine".into())
            .spawn({
                let events = events.clone();
                let tx = tx.clone();
                let knobs = knobs.clone();
                move || run(storage, tx, rx, &events, knobs, files)
            })
            .expect("не удалось запустить поток ядра");
        Self(Arc::new(Handle { tx, events, knobs }))
    }

    /// Ручки для проверок на сбои.
    #[doc(hidden)]
    pub fn knobs(&self) -> Arc<Knobs> {
        self.0.knobs.clone()
    }

    /// Выполнить команду, не блокируя поток UI.
    pub fn call(&self, cmd: Command) -> impl Future<Output = Result<Reply>> + Send + 'static {
        let (tx, rx) = oneshot::channel();
        let sent = self.0.tx.send(Input::Request(Request {
            cmd,
            reply: ReplyTo::Async(tx),
        }));
        async move {
            sent.map_err(|_| Error::EngineStopped)?;
            rx.await.map_err(|_| Error::EngineStopped)?
        }
    }

    pub fn call_blocking(&self, cmd: Command) -> Result<Reply> {
        let (tx, rx) = mpsc::channel();
        self.0
            .tx
            .send(Input::Request(Request {
                cmd,
                reply: ReplyTo::Sync(tx),
            }))
            .map_err(|_| Error::EngineStopped)?;
        rx.recv().map_err(|_| Error::EngineStopped)?
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.0.events.subscribe()
    }
}

/// Следующее событие подписчика; `None` — движок остановлен. Подписчик, не
/// успевший за потоком, просто пропускает лишнее.
pub async fn next_event(rx: &mut broadcast::Receiver<Event>) -> Option<Event> {
    loop {
        match rx.recv().await {
            Ok(event) => return Some(event),
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(broadcast::error::RecvError::Closed) => return None,
        }
    }
}

fn run(
    storage: Storage,
    tx: mpsc::Sender<Input>,
    rx: mpsc::Receiver<Input>,
    events: &broadcast::Sender<Event>,
    knobs: Arc<Knobs>,
    files: PathBuf,
) {
    // Ключ не читается или база битая — честно останавливаемся, а не молча теряем историю.
    let (conn, db_key) = storage.into_parts();
    let conn = Rc::new(conn);
    let file_prefix = file_prefix(&conn);
    gc_files(&conn, &files, &file_prefix);
    let mls = Mls::new(conn.clone()).expect("nodus: защищённый канал не запущен");
    let mut core = Core {
        conn,
        mls,
        tx,
        knobs,
        conns: HashMap::new(),
        next_conn: 1,
        groups: HashMap::new(),
        port: 0,
        stop: None,
        listener: None,
        accept_thread: None,
        files,
        file_prefix,
        pulling: HashSet::new(),
        pending_group: None,
        deferred_adds: Vec::new(),
        device_adds: Vec::new(),
        sync_pending: Vec::new(),
        sync_chunks: Vec::new(),
        sync_pass: None,
        materialized: None,
        seen: HashSet::new(),
        seen_order: Default::default(),
        relay_addr: None,
        relays: Vec::new(),
        relay_next: 0,
        relay: None,
        relay_gen: 0,
        db_key,
        calls: HashMap::new(),
        relay_dialing: false,
        relay_retry: None,
        relay_fails: 0,
        relay_since: None,
        pairing: None,
        pair_request: None,
        pairing_new: None,
        backup_pending: HashSet::new(),
        last_commit: HashMap::new(),
        rejoin_at: HashMap::new(),
        rejoin_waiting: HashSet::new(),
        dialing: HashSet::new(),
        probed: HashMap::new(),
        local_ip: None,
    };
    // Привязка по ссылке (`--pair`): просим доступ, как только релей готов.
    if let Ok(settings) = storage::read_settings(&core.conn)
        && let (Some(target), Some(epk)) = (
            settings.get("pair.target").cloned(),
            settings.get("pair.epk").cloned(),
        )
        && let (Ok(target), Ok(epk)) = (
            crate::identity::unhex32(&target),
            crate::identity::unhex32(&epk),
        )
    {
        let nsk: [u8; 32] = random::<32>()
            .map_err(|e| eprintln!("nodus: {e}"))
            .unwrap_or_default()
            .try_into()
            .expect("32 байта");
        core.pairing_new = Some(NewPairing {
            target,
            epk_theirs: epk,
            npk: x25519_public(&nsk),
            nsk,
            next_try: Instant::now(),
        });
    }
    // Релей из настроек — подключаемся сразу, переподключение — само.
    if let Some(addr) = storage::read_settings(&core.conn)
        .ok()
        .and_then(|s| s.get("relay.address").cloned())
    {
        core.relays = Core::relay_list(&addr);
        if let Some(first) = core.relays.first().cloned() {
            core.relay_addr = Some(first);
            core.relay_connect();
        }
    }
    let mut next_event_id = 1u64;
    let mut emit = |data: EventData| {
        // Нет подписчиков — не ошибка.
        let _ = events.send(Event {
            id: next_event_id,
            data,
        });
        next_event_id += 1;
    };
    loop {
        // Простой — повод посмотреть сроки повторов (запрос один и короткий).
        let input = match rx.recv_timeout(RETRY_POLL) {
            Ok(input) => input,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Err(e) = core.retry_due(&mut emit) {
                    eprintln!("nodus: {e}");
                    emit(EventData::Failed(e.to_string()));
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        let failed = match input {
            Input::Shutdown => break,
            Input::Request(req) => {
                let reply = handle(&mut core, req.cmd, &mut emit);
                req.reply.send(reply);
                None
            }
            Input::Accepted(stream) => {
                core.tcp_conn(stream, None);
                None
            }
            Input::Dialed {
                address,
                result,
                quiet,
            } => core.dialed(&address, result, quiet, &mut emit).err(),
            Input::ListenerDead(reason) => {
                core.unlisten();
                emit(EventData::Failed(format!(
                    "Входящие соединения остановлены: {reason} — перезапустите Nodus"
                )));
                None
            }
            Input::Frame(conn_id, frame) => core.frame(conn_id, frame, &mut emit).err(),
            Input::Closed(conn_id) => {
                core.closed(conn_id, &mut emit);
                None
            }
            Input::RelayUp { generation, link } => {
                core.relay_up(generation, link, &mut emit);
                None
            }
            Input::RelayDown { generation, reason } => {
                core.relay_down(generation, reason, &mut emit);
                None
            }
            Input::UdpMedia { call, from, data } => {
                core.call_udp_frame(call, from, data, &mut emit);
                None
            }
            Input::UdpStun { call, addr } => {
                core.call_stun(call, addr);
                None
            }
            Input::RelayChallenge { generation, nonce } => {
                core.relay_challenge(generation, nonce).err()
            }
            Input::RelayReady { generation, online } => {
                core.relay_ready(generation, online, &mut emit);
                None
            }
            Input::RelayJoined {
                generation,
                aid,
                device,
            } => {
                core.relay_joined(generation, aid, device, &mut emit);
                None
            }
            Input::RelayLeft { generation, aid } => {
                if core.relay_current(generation)
                    && let Some(r) = core.relay.as_mut()
                {
                    r.online.remove(&aid);
                    r.online_devices.remove(&aid);
                }
                None
            }
            Input::RelayOpened {
                generation,
                tag,
                pipe,
            } => core.relay_opened(generation, tag, pipe, &mut emit).err(),
            Input::RelayOffline { generation, tag } => {
                core.relay_offline(generation, tag, &mut emit);
                None
            }
            Input::RelayStored {
                generation,
                message,
            } => {
                core.relay_stored(generation, message);
                None
            }
            Input::RelayRejected {
                generation,
                message,
            } => core.relay_rejected(generation, message, &mut emit).err(),
            Input::RelaySpooled { generation, items } => {
                core.relay_spooled(generation, items, &mut emit).err()
            }
            Input::RelayDelivered {
                generation,
                to,
                messages,
            } => core
                .relay_delivered(generation, to, messages, &mut emit)
                .err(),
            Input::RelayIncoming {
                generation,
                pipe,
                from,
                rx,
            } => core
                .relay_incoming(generation, pipe, from, rx, &mut emit)
                .err(),
        };
        if let Some(e) = failed {
            eprintln!("nodus: {e}");
            emit(EventData::Failed(e.to_string()));
        }
    }
}

fn handle(c: &mut Core, cmd: Command, emit: &mut impl FnMut(EventData)) -> Result<Reply> {
    let conn = c.conn.clone();
    Ok(match cmd {
        Command::ListConversations => Reply::Conversations(storage::conversations(&conn)?),
        Command::LoadMessages {
            conversation_id,
            before,
            limit,
        } => Reply::Messages(storage::messages(&conn, conversation_id, before, limit)?),
        Command::SendMessage {
            conversation_id,
            text,
            reply_to,
        } => {
            return c
                .send_message(conversation_id, &text, reply_to, None, emit)
                .map(Reply::Sent);
        }
        Command::AcceptRequest { conversation_id } => {
            storage::accept_request(&conn, conversation_id)?;
            c.touch(conversation_id, emit)?
        }
        Command::ForwardMessage { id, to } => {
            let m = storage::message(&conn, id)?
                .ok_or_else(|| Error::NotFound(format!("сообщение {id}")))?;
            if to == m.conversation_id {
                return Err(Error::Invalid("Сообщение уже в этом чате".into()));
            }
            // Своё пересылается без подписи; пересланное — с подписью исходного отправителя.
            let from = m
                .forwarded_from
                .clone()
                .or((!m.out() && !m.service).then(|| m.sender.clone()));
            // Вложение пересылается тем же файлом (должно быть скачано).
            let file = match &m.file {
                None => None,
                Some(FileState::Ready) => {
                    let a = m.attachment.clone().expect("у вложения есть карточка");
                    let meta = storage::file_meta(&conn, id)?.expect("строка files есть");
                    Some((a.name, c.open_file(id, &meta)?))
                }
                Some(_) => {
                    return Err(Error::Invalid(
                        "Файл еще не скачан — дождитесь и переслите снова".into(),
                    ));
                }
            };
            return match file {
                Some((name, bytes)) => c.send_file(to, name, bytes, &m.text, emit),
                None => c.send_message(to, &m.text, None, from.as_deref(), emit),
            }
            .map(Reply::Sent);
        }
        Command::SetDraft {
            conversation_id,
            draft,
        } => {
            storage::set_draft(&conn, conversation_id, draft.as_deref())?;
            c.send_to_own(
                &App::SyncDraft {
                    conv: conversation_id,
                    text: draft.clone(),
                },
                emit,
            )?;
            Reply::Draft
        }
        Command::EditMessage { id, text } => {
            let m = storage::edit(&c.conn, id, &text)?;
            emit(EventData::MessageUpdated(m.clone()));
            // Ещё не доставлено (или сдано): собеседник получит уже новый текст;
            // доставленное — правка уходит ему же по живому соединению.
            if matches!(m.state, Some(OutboxState::Encrypted | OutboxState::Expired)) {
                c.requeue(&m, emit)?;
            } else {
                c.sync_change(&m, true, emit)?;
            }
            Reply::Message(m)
        }
        Command::SendFile {
            conversation_id,
            path,
            text,
        } => {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|n| !n.is_empty())
                .ok_or_else(|| Error::Invalid("у файла нет имени".into()))?;
            let plain =
                std::fs::read(&path).map_err(|e| net_err(format!("{}: {e}", path.display())))?;
            return c
                .send_file(conversation_id, name, plain, &text, emit)
                .map(Reply::Sent);
        }
        Command::ReadFile { id } => {
            let meta = storage::file_meta(&conn, id)?
                .ok_or_else(|| Error::NotFound(format!("у сообщения {id} нет файла")))?;
            Reply::File(c.open_file(id, &meta)?)
        }
        Command::RetryFile { id } => {
            c.pulling.remove(&id);
            let _ = std::fs::remove_file(c.file_path(id));
            storage::set_file_got(&conn, id, 0)?;
            let m = storage::message(&conn, id)?
                .ok_or_else(|| Error::NotFound(format!("сообщение {id}")))?;
            if let Some(conv) = storage::conversation(&conn, m.conversation_id)?
                && let Some(conn_id) = conv.peer_aid.as_ref().and_then(|aid| c.conn_for(aid))
            {
                c.pull_files(&conv, conn_id, None)?;
            }
            emit(EventData::MessageUpdated(
                storage::message(&conn, id)?.unwrap_or(m),
            ));
            Reply::Ok
        }
        Command::DeleteMessage { id } => {
            let m = storage::message(&c.conn, id)?;
            let conversation_id = storage::delete(&c.conn, id)?;
            c.forget_file(id);
            emit(EventData::MessageDeleted {
                conversation_id,
                id,
            });
            if let Some(c) = storage::conversation(&c.conn, conversation_id)? {
                emit(EventData::ConversationUpdated(c));
            }
            if let Some(m) = m {
                c.sync_change(&m, false, emit)?;
            }
            Reply::Ok
        }
        Command::SetChatPinned {
            conversation_id,
            on,
        } => {
            storage::set_chat_flag(&conn, "pinned", conversation_id, on)?;
            c.sync_flag(conversation_id, 0, on, emit);
            c.touch(conversation_id, emit)?
        }
        Command::SetChatMuted {
            conversation_id,
            on,
        } => {
            storage::set_chat_flag(&conn, "muted", conversation_id, on)?;
            c.sync_flag(conversation_id, 1, on, emit);
            c.touch(conversation_id, emit)?
        }
        Command::DeleteChat { conversation_id } => {
            if conversation_id <= 1 {
                return Err(Error::Invalid("«Избранное» не удаляется".into()));
            }
            // Группу покидаем: коммит остальным, состояние группы стирается.
            if let Some(g) = storage::conversation(&conn, conversation_id)?
                .filter(|g| g.kind.is_group() && g.is_secured())
                && let Err(e) = c.leave_group(&g, emit)
            {
                trace(format!("покинуть группу не вышло: {e}"));
            }
            // ponytail: состояние MLS группы собеседника остаётся в базе до
            // чистки M2; новое знакомство создаёт новую группу.
            for id in storage::messages_with_files(&conn, conversation_id)? {
                c.forget_file(id);
            }
            storage::delete_conversation(&conn, conversation_id)?;
            emit(EventData::ConversationDeleted(conversation_id));
            c.send_to_own(
                &App::SyncDelete {
                    conv: conversation_id,
                },
                emit,
            )?;
            Reply::Ok
        }
        Command::GetIdentity => Reply::Identity(crate::identity::info(&conn)?),
        Command::StorageStats => {
            let files = crate::backup::read_files(&c.files);
            Reply::StorageStats(StorageStats {
                db_bytes: conn
                    .path()
                    .and_then(|p| std::fs::metadata(p).ok())
                    .map_or(0, |m| m.len()),
                files_bytes: files.iter().map(|(_, b)| b.len() as u64).sum(),
                files: files.len(),
                chats: storage::usage(&conn)?,
            })
        }
        Command::ClearAttachments => {
            let n = c.clear_attachments()?;
            emit(EventData::Notice(format!(
                "Вложения удалены ({n}); сообщения и миниатюры на месте — по клику скачаются снова"
            )));
            Reply::Ok
        }
        Command::GetInvite => {
            if c.port == 0 {
                return Err(Error::Invalid(
                    "приглашение содержит адрес, а мы не слушаем порт".into(),
                ));
            }
            let port = c.port;
            // ponytail: адрес в локальной сети — по маршруту «наружу» без
            // перечисления интерфейсов; если не вышло — только localhost.
            let mut addresses = Vec::new();
            if let Some(ip) = lan_ip() {
                let host = if ip.is_ipv6() {
                    format!("[{ip}]")
                } else {
                    ip.to_string()
                };
                addresses.push(format!("{host}:{port}"));
            }
            addresses.push(format!("localhost:{port}"));
            Reply::Invite(crate::identity::invite_link(&conn, &c.name(), &addresses)?)
        }
        Command::Contact { conversation_id } => Reply::Contact(c.contact(conversation_id)?),
        Command::PairInvite => {
            let relay = c.relay_addr.clone();
            let (link, pairing) = crate::identity::start_pairing(&conn, relay.as_deref())?;
            c.pairing = Some(pairing);
            Reply::Invite(link)
        }
        Command::OwnDevices => Reply::Devices(c.own_devices()),
        Command::RecoveryKey => Reply::Text(crate::identity::recovery_words(&conn)?),
        Command::MessageLink { id } => {
            let m = storage::message(&conn, id)?
                .ok_or_else(|| Error::NotFound(format!("сообщение {id}")))?;
            let conv = storage::conversation(&conn, m.conversation_id)?
                .ok_or_else(|| Error::NotFound(format!("чат {}", m.conversation_id)))?;
            // Своё, отправленное здесь: номер у автора — сам `id`.
            let seq = storage::remote_id(&conn, id)?.unwrap_or(m.id);
            let Some(group) = conv.group_id else {
                return Err(Error::Invalid("у этого сообщения нет ссылки".into()));
            };
            // Кто автор: своё — мы, в группе — AID из строки, в личном — собеседник.
            let sender = if m.sender.is_empty() {
                c.mls.aid.clone()
            } else {
                storage::sender_aid(&conn, id)?
                    .or(conv.peer_aid)
                    .unwrap_or_default()
            };
            Reply::Link(nodus_protocol::message_url(&group, &sender, seq))
        }
        Command::OpenMessageLink { url } => {
            let (group, sender, seq) = nodus_protocol::parse_message_url(&url)
                .ok_or_else(|| Error::Invalid("это не ссылка на сообщение".into()))?;
            let m = storage::message_by_ref(&conn, &group, &sender, seq, sender == c.mls.aid)?
            .ok_or_else(|| {
                Error::Invalid(
                    "Этого сообщения нет на устройстве: возможно, чат удалён или устройство привязано позже"
                        .into(),
                )
            })?;
            Reply::LinkTarget(Box::new(m))
        }
        Command::RevokeOwnDevice { device_pk } => {
            // Кто выполняет: наименьший ключ среди своих устройств в сети
            // (включая это) — одинаковый на взгляд всех, кто видит друг друга.
            let me = c.mls.aid.clone();
            let mut online: Vec<Vec<u8>> = c
                .conns_of(&me)
                .into_iter()
                .filter(|id| c.conns[id].verified)
                .filter_map(|id| c.conns[&id].device.clone())
                .filter(|pk| pk != &device_pk)
                .collect();
            online.push(c.mls.device().device_pk.clone());
            let by = online.into_iter().min().unwrap_or_default();
            if by == c.mls.device().device_pk {
                c.revoke_own_device(&device_pk, emit)?;
            } else {
                c.send_to_own(
                    &App::RevokeOwn {
                        target: device_pk,
                        by: by.clone(),
                    },
                    emit,
                )?;
                emit(EventData::Notice(format!(
                    "Отзыв выполнит устройство {}",
                    crate::identity::short_id(&by)
                )));
            }
            Reply::Ok
        }
        Command::PairApprove { conn_id, approve } => {
            c.pair_approve(conn_id, approve, emit)?;
            Reply::Ok
        }
        Command::RevokeDevice {
            conversation_id,
            device_pk,
        } => {
            c.revoke_device(conversation_id, &device_pk, emit)?;
            Reply::Ok
        }
        Command::GroupMembers { conversation_id } => {
            if !storage::conversation(&conn, conversation_id)?.is_some_and(|g| g.kind.is_group()) {
                return Err(Error::Invalid("это не группа".into()));
            }
            let me = c.mls.aid.clone();
            let admins = storage::admins(&conn, conversation_id)?;
            Reply::Members(
                storage::members(&conn, conversation_id)?
                    .into_iter()
                    .map(|(aid, name)| {
                        let me = aid == me;
                        Member {
                            name: if me {
                                format!("{} (вы)", c.name())
                            } else {
                                name
                            },
                            admin: admins.contains(&aid),
                            aid,
                            me,
                        }
                    })
                    .collect(),
            )
        }
        Command::GroupRemove {
            conversation_id,
            member,
        } => {
            let conv = storage::conversation(&conn, conversation_id)?
                .filter(|g| g.kind.is_group())
                .ok_or_else(|| Error::Invalid("это не группа".into()))?;
            if member == c.mls.aid {
                c.leave_group(&conv, emit)?;
            } else {
                if !storage::admins(&conn, conversation_id)?.contains(&c.mls.aid) {
                    return Err(Error::Invalid(
                        "Исключать участников может только администратор".into(),
                    ));
                }
                let group = GroupId::from_slice(conv.group_id.as_deref().unwrap_or_default());
                c.issue_removal(&conv, &group, &member, emit)?;
            }
            Reply::Ok
        }
        Command::GroupAdmin {
            conversation_id,
            member,
        } => {
            let conv = storage::conversation(&conn, conversation_id)?
                .filter(|g| g.kind.is_group())
                .ok_or_else(|| Error::Invalid("это не группа".into()))?;
            let mut list = storage::admins(&conn, conversation_id)?;
            if !list.contains(&c.mls.aid) {
                return Err(Error::Invalid(
                    "Назначать администраторов может только администратор".into(),
                ));
            }
            if !list.contains(&member)
                && storage::members(&conn, conversation_id)?
                    .iter()
                    .any(|(a, _)| *a == member)
            {
                list.push(member);
            }
            storage::set_admins(&conn, conversation_id, &list)?;
            let group = GroupId::from_slice(conv.group_id.as_deref().unwrap_or_default());
            let wire = c.mls.encrypt(&group, &App::Admins(list))?;
            c.forward(&conv, &wire, None, emit);
            emit(EventData::ConversationUpdated(conv));
            Reply::Ok
        }
        Command::CreateGroup { name, members } => {
            let name = name.trim();
            if name.is_empty() || name.chars().count() > 64 {
                return Err(Error::Invalid("название группы — от 1 до 64 знаков".into()));
            }
            c.collect_key_packages(name.to_owned(), None, members, emit)?;
            Reply::Ok
        }
        Command::GroupAdd {
            conversation_id,
            members,
        } => {
            let g = storage::conversation(&conn, conversation_id)?
                .filter(|g| g.kind.is_group() && g.is_secured())
                .ok_or_else(|| Error::NotFound(format!("группа {conversation_id}")))?;
            c.collect_key_packages(g.title, Some(g.id), members, emit)?;
            Reply::Ok
        }
        Command::ConfirmSafetyCode { conversation_id } => {
            storage::set_trust(&conn, conversation_id, Trust::Confirmed)?;
            c.sync_flag(conversation_id, 3, true, emit);
            c.touch(conversation_id, emit)?
        }
        Command::SetChatBlocked {
            conversation_id,
            on,
        } => {
            storage::set_chat_flag(&conn, "blocked", conversation_id, on)?;
            c.sync_flag(conversation_id, 2, on, emit);
            let peer = storage::conversation(&conn, conversation_id)?
                .and_then(|conv| conv.peer_aid)
                .and_then(|aid| c.conn_for(&aid));
            if let Some(conn_id) = peer {
                c.closed(conn_id, emit);
            }
            c.touch(conversation_id, emit)?
        }
        Command::SetPinned {
            conversation_id,
            message_id,
        } => {
            let conv = storage::set_pinned(&conn, conversation_id, message_id)?;
            emit(EventData::ConversationUpdated(conv.clone()));
            c.pin_in_group(&conv, message_id, emit)?;
            Reply::Ok
        }
        Command::GetSettings => Reply::Settings(storage::read_settings(&conn)?),
        Command::SetSetting { key, value } => {
            storage::set_setting(&conn, &key, &value)?;
            if key == "relay.address" {
                c.set_relay(&value, emit);
            }
            if key == "net.port" {
                // Порт входящих из настроек (M3): 0 — не слушать, иначе — слушать.
                let port: u16 = value.trim().parse().unwrap_or(0);
                if port != c.port {
                    c.unlisten();
                    if port > 0
                        && let Ok(address) = c.listen(port)
                    {
                        emit(EventData::Listening(address));
                    }
                }
            }
            // Настройки аккаунта (не сети — адрес релея у устройства свой) — своим.
            if SYNC_SETTINGS.contains(&key.as_str()) {
                c.send_to_own(
                    &App::SyncSetting {
                        key: key.clone(),
                        value: value.clone(),
                    },
                    emit,
                )?;
            }
            emit(EventData::SettingsChanged(key, value));
            Reply::Setting
        }
        Command::Search {
            query,
            conversation_id,
            limit,
        } => Reply::Search(storage::search(&conn, &query, conversation_id, limit)?),
        Command::StartListening { port } => Reply::Listening(c.listen(port)?),
        Command::Connect { target } => c.connect(&target, emit)?,
        Command::Reconnect { conversation_id } => {
            c.reconnect(conversation_id, emit)?;
            Reply::Ok
        }
        Command::Call { conversation_id } => {
            c.call(conversation_id, emit)?;
            Reply::Ok
        }
        Command::CallAccept { conversation_id } => {
            c.call_accept(conversation_id, emit)?;
            Reply::Ok
        }
        Command::CallHangup { conversation_id } => {
            c.call_hangup(conversation_id, emit)?;
            Reply::Ok
        }
        Command::CallMedia { call, data } => {
            c.call_media(call, data, MEDIA_AUDIO);
            Reply::Ok
        }
        Command::CallVideo { call, data } => {
            c.call_media(call, data, MEDIA_VIDEO);
            Reply::Ok
        }
        Command::CallOpus { call, data } => {
            c.call_media(call, data, MEDIA_OPUS);
            Reply::Ok
        }
        Command::ExportBackup { path, passphrase } => {
            if passphrase.chars().count() < 4 {
                return Err(Error::Invalid("пароль копии — от 4 знаков".into()));
            }
            let db_path = conn
                .path()
                .map(std::path::PathBuf::from)
                .ok_or_else(|| Error::Invalid("база в памяти — копии нет".into()))?;
            conn.pragma_update(None, "wal_checkpoint", "TRUNCATE")
                .map_err(|e| Error::Invalid(format!("контрольная точка: {e}")))?;
            let db_bytes = std::fs::read(&db_path).map_err(|e| Error::Invalid(e.to_string()))?;
            let key = c
                .db_key
                .ok_or_else(|| Error::Invalid("ключ базы неизвестен".into()))?;
            let files = crate::backup::read_files(&c.files);
            let bytes = crate::backup::export(&key, &db_bytes, &files, &passphrase)
                .map_err(Error::Invalid)?;
            std::fs::write(&path, bytes).map_err(|e| Error::Invalid(e.to_string()))?;
            Reply::Ok
        }
        Command::MarkRead { conversation_id } => {
            let conv = storage::mark_read(&conn, conversation_id)?;
            if conv.kind.is_group() {
                // В группе «прочитано» — каждому отправителю внутри MLS.
                c.group_read_receipts(&conv, emit)?;
            } else if let Some(up_to) = storage::remote_id(&conn, conv.read_up_to)? {
                // Квитанция «прочитано»: номер его последнего прочитанного
                // сообщения у него — у того устройства, что его прислало.
                let device = storage::remote_device(&conn, conv.read_up_to)?;
                c.send_to(&conv, Frame::Read { device, up_to })?;
            }
            // Своим — «прочитано» (квитанцию собеседнику шлёт только читавшее).
            c.send_to_own(
                &App::SyncRead {
                    conv: conv.id,
                    up_to: conv.read_up_to,
                },
                emit,
            )?;
            emit(EventData::ConversationUpdated(conv.clone()));
            Reply::Conversation(conv)
        }
        Command::React {
            conversation_id,
            message_id,
            emoji,
            on,
        } => c.react(conversation_id, message_id, &emoji, on, emit)?,
        Command::Typing { conversation_id } => {
            if let Some(conv) = storage::conversation(&conn, conversation_id)? {
                if conv.kind.is_group() {
                    // В группе — всем, с кем соединены, как сообщения.
                    let group = conv.group_id.clone().unwrap_or_default();
                    c.fan_out(&conv, Frame::GroupTyping { group }, None, emit);
                } else {
                    c.send_to(&conv, Frame::Typing)?;
                }
            }
            Reply::Ok
        }
        Command::RetryMessage { id } => {
            let m = storage::message(&conn, id)?
                .ok_or_else(|| Error::NotFound(format!("сообщение {id}")))?;
            if !matches!(
                m.state,
                Some(OutboxState::AckedByRecipient | OutboxState::Read) | None
            ) {
                c.requeue(&m, emit)?;
            }
            Reply::Message(
                storage::message(&conn, id)?
                    .ok_or_else(|| Error::NotFound(format!("сообщение {id}")))?,
            )
        }
    })
}

/// Одно соединение с собеседником. Пишет только поток движка, читает свой поток.
/// Ждём от релея `Opened` по `tag`: аккаунт, устройство (None — любое) и его поток.
type PendingOpen = (Vec<u8>, Option<Vec<u8>>, mpsc::Receiver<Vec<u8>>);

struct Conn {
    writer: Box<dyn Stream>,
    /// Рукопожатие baseline §6 в разгаре: наше и чужое приветствия.
    pending: Option<Pending>,
    /// Рукопожатие завершено: чужой доказал владение ключом устройства.
    ready: bool,
    /// С момента открытия: не завершилось за 15 секунд — закрываем.
    since: Instant,
    /// Адрес, по которому дозвонились мы (`None` — входящее).
    dialed: Option<String>,
    /// Хост собеседника со стороны сокета.
    remote: String,
    /// Куда звонить в ответ: хост сокета + порт слушателя из приветствия.
    call_back: Option<String>,
    peer: Option<Vec<u8>>,
    /// Ключ устройства собеседника, доказанный в рукопожатии: «тот же собеседник»
    /// для дубля соединения — тот же аккаунт и то же устройство.
    device: Option<Vec<u8>>,
    /// Приветствие от того, кому мы выдали KeyPackage и ждём Welcome.
    hello: Option<HelloPeer>,
    fresh_asked: bool,
    /// Собеседник доказал владение ключами группы (ответил на Ping) — только
    /// тогда ему уходят сообщения и «в сети».
    verified: bool,
    ping: Option<i64>,
    /// Последний кадр в любую сторону и момент отправки Ping.
    last: Instant,
    ping_at: Option<Instant>,
    /// Мы выдали KeyPackage тому, с кем у нас ещё не было группы; если он тоже
    /// нам позвонил, у каждой стороны выйдет своя — победит меньший id.
    duel: bool,
    /// Закрыто нами молча: вместо него работает другое соединение с ним же.
    superseded: bool,
    /// По этому соединению новое устройство ждёт решения о привязке.
    pairing: bool,
}

impl Conn {
    /// AID собеседника, если он уже известен по этому соединению.
    fn aid(&self) -> Option<&[u8]> {
        self.peer
            .as_deref()
            .or_else(|| self.hello.as_ref().map(|h| h.aid.as_slice()))
    }

    fn owns(&self, aid: &[u8]) -> bool {
        self.aid() == Some(aid)
    }

    /// То же устройство (неизвестное на любой стороне считаем тем же —
    /// перестраховка: лучше закрыть лишнее соединение, чем держать два).
    fn same_device(&self, device: Option<&[u8]>) -> bool {
        match (self.device.as_deref(), device) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        }
    }
}

/// Кто представился по соединению: AID, имя, корневой ключ и креденшел
/// устройства (проверены: подпись корневым ключом, AID = его хэш).
#[derive(Clone)]
struct HelloPeer {
    aid: Vec<u8>,
    name: String,
    root: Vec<u8>,
    credential: DeviceCredential,
}

/// Рукопожатие baseline §6 в разгаре: наше подписанное приветствие, чужое
/// (у звонившего его пока нет) и его неподписанные подсказки.
/// Чат, в который новое устройство вошло по `SyncWelcome`, ждёт строки в базе.
struct SyncPending {
    group: GroupId,
    kind: u8,
    /// id чата у добавившего — своё устройство ставит тот же id (снимок и дельты
    /// между своими адресуются по id).
    conv: i64,
    title: String,
    peer: Option<PeerId>,
    devices: Vec<Vec<u8>>,
    members: Vec<(Vec<u8>, String)>,
    admins: Vec<Vec<u8>>,
}

#[derive(Clone)]
struct Pending {
    mine: Hello,
    theirs: Option<Hello>,
    peer: Option<HelloPeer>,
    port: u16,
    fresh: bool,
}

struct Core {
    /// Соединение базы — общее с провайдером MLS.
    conn: Rc<rusqlite::Connection>,
    mls: Mls,
    tx: mpsc::Sender<Input>,
    knobs: Arc<Knobs>,
    conns: HashMap<u64, Conn>,
    next_conn: u64,
    /// Группа MLS → чат.
    groups: HashMap<GroupId, i64>,
    /// Порт своего слушателя (`0` — не слушаем).
    port: u16,
    /// Остановлен — поток accept закрывает слушатель.
    stop: Option<Arc<AtomicBool>>,
    /// Адрес своего слушателя.
    listener: Option<SocketAddr>,
    /// Поток accept: при остановке дожидаемся, когда он закроет слушатель.
    accept_thread: Option<std::thread::JoinHandle<()>>,
    /// Каталог зашифрованных вложений и приставка имён наших файлов.
    files: PathBuf,
    file_prefix: String,
    /// Вложения, по которым уже отправлен запрос окна (один в полёте на файл).
    pulling: HashSet<i64>,
    /// Группа, по которой собираются KeyPackage участников.
    pending_group: Option<PendingGroup>,
    /// Добавить в группу `(группа, личный чат, AID)`, когда участник появится в сети:
    /// KeyPackage берётся только по проверенному соединению.
    deferred_adds: Vec<(i64, i64, Vec<u8>)>,
    /// Новое устройство знакомого ждёт свой KeyPackage, чтобы войти в общую
    /// группу: `(его соединение, чат группы)`; спрашиваем по одному за раз.
    device_adds: Vec<(u64, i64)>,
    /// Новое устройство аккаунта: вошло в группы по Welcome, но строк чатов ещё
    /// нет — они придут с копией базы; без копии создадим сами.
    sync_pending: Vec<SyncPending>,
    /// Куски копии базы от другого устройства и пароль к ней (`App::SyncKey`).
    sync_chunks: Vec<u8>,
    sync_pass: Option<String>,
    /// Чат, созданный при разборе кадра (событие — после, без лишних заимствований).
    materialized: Option<Conversation>,
    /// Шифротексты групп, уже разобранные: копии, пришедшие пересылкой по другим
    /// путям, отбрасываются до расшифровки (OpenMLS не прощает повтора).
    seen: HashSet<[u8; 32]>,
    seen_order: std::collections::VecDeque<[u8; 32]>,
    /// Релей (ADR‑029): текущий адрес из настроек, живое соединение и его поколение.
    relay_addr: Option<String>,
    /// Релеи из настроек по порядку: недоступный — пробуем следующий.
    relays: Vec<String>,
    relay_next: usize,
    relay: Option<RelayState>,
    relay_gen: u64,
    /// Ключ базы — для резервной копии (M9).
    db_key: Option<[u8; 32]>,
    /// Звонки 1:1 (M8): номер → состояние; медиа — по соединению чата.
    calls: HashMap<i64, Call>,
    /// Подключение в полёте — повторно не звоним.
    relay_dialing: bool,
    /// Не вышло подключиться — следующая попытка не раньше; счётчик — для паузы.
    relay_retry: Option<Instant>,
    relay_fails: u32,
    /// Регистрация не завершилась за 15 с — соединение закрываем и заново.
    relay_since: Option<Instant>,
    /// Ссылка привязки, которую мы показали (одноразовая), и запрос, пришедший
    /// по ней.
    pairing: Option<crate::identity::Pairing>,
    pair_request: Option<(u64, Vec<u8>, String)>,
    /// Это устройство ждёт решения старого по ссылке привязки.
    pairing_new: Option<NewPairing>,
    /// Копию базы этому соединению — после входа во все чаты (только новое
    /// устройство; своим, входящим в новый чат, копия не нужна).
    backup_pending: HashSet<u64>,
    /// Кто делал последний применённый коммит в группе (ключ устройства).
    last_commit: HashMap<GroupId, Vec<u8>>,
    /// Повтор «перезахода» в группу после раскола — не чаще раза в 10 с.
    rejoin_at: HashMap<GroupId, Instant>,
    /// Перезаход отложен: нет проверенного соединения с членом группы —
    /// повторить, когда появится (`verified`).
    rejoin_waiting: HashSet<GroupId>,
    /// Адреса, по которым прямо сейчас звоним (`dial`), и когда в последний раз
    /// пробовали напрямую (`PROBE_EVERY`).
    dialing: HashSet<String>,
    probed: HashMap<String, Instant>,
    /// Адрес маршрута по умолчанию при прошлой проверке (`None` — маршрута нет).
    local_ip: Option<Option<IpAddr>>,
}

/// Привязка этого (нового) устройства: AID старого, его одноразовый ключ из
/// ссылки и наш одноразовый ключ; повтор запроса — раз в 30 с, пока не ответят.
struct NewPairing {
    target: [u8; 32],
    epk_theirs: [u8; 32],
    nsk: [u8; 32],
    npk: [u8; 32],
    next_try: Instant,
}

/// Настройки, общие для всех устройств аккаунта.
const SYNC_SETTINGS: [&str; 5] = [
    "theme",
    "ui.lang",
    "profile.name",
    "notifications.dnd",
    "ui.scale",
];

/// Живой релей и то, что по нему ждёт ответа.
struct RelayState {
    generation: u64,
    link: crate::relay::Link,
    /// Приветствие, отправленное релею: вызов подписывается по нему же.
    hello: Hello,
    /// Релей принял регистрацию.
    ready: bool,
    /// AID у релея в сети.
    online: HashSet<Vec<u8>>,
    /// Устройства (ключи) аккаунтов, которые сейчас у релея в сети.
    online_devices: HashMap<Vec<u8>, Vec<Vec<u8>>>,
    /// Наши `Open` без ответа: `tag → (кому, приёмник байтов)`.
    /// Ждём `Opened` по `tag`: к какому аккаунту и устройству.
    pending: HashMap<u64, PendingOpen>,
    next_tag: u64,
    /// Сообщения, которые этот релей в спул не взял.
    rejected: HashSet<i64>,
}

/// Вид файла с провода (`App::File.kind`).
fn file_kind(kind: u8) -> FileKind {
    match kind {
        1 => FileKind::Image,
        2 => FileKind::Voice,
        _ => FileKind::Doc,
    }
}

/// Звонок 1:1 (M8): ключ медиа из `CallOffer` внутри MLS, исходящий ли, с какого
/// момента и следующий номер кадра.
struct Call {
    conv: i64,
    peer: Vec<u8>,
    key: [u8; 32],
    state: CallState,
    since: Instant,
    seq: u32,
    /// Медиа по UDP (ADR‑031): наш сокет, поток читает и шлёт события движку.
    udp: Option<Arc<std::net::UdpSocket>>,
    /// Кандидаты собеседника («адрес:порт») и подтверждённый — откуда пришёл пакет.
    cands: Vec<std::net::SocketAddr>,
    remote: Option<std::net::SocketAddr>,
    /// Последний принятый номер кадра (TCP и UDP дублируют друг друга).
    last_in: Option<u32>,
    /// Когда по UDP пришёл действительный кадр: пока свежо — аудио только по UDP.
    last_udp_at: Option<Instant>,
    /// Читающему потоку — остановиться.
    stop: Arc<AtomicBool>,
}

/// Вид медиа: первый байт кадра.
const MEDIA_AUDIO: u8 = 0;
const MEDIA_VIDEO: u8 = 1;
const MEDIA_OPUS: u8 = 2;

/// UDP‑сокет звонка: кандидаты «ip:порт» с точки зрения `targets` (для
/// localhost — 127.0.0.1), поток чтения медиа; `stun` — адрес релея: поток сам
/// спросит его об нашем внешнем адресе и пришлёт `UdpStun`.
fn open_udp(
    call: i64,
    targets: &[String],
    stun: Option<std::net::SocketAddr>,
    tx: mpsc::Sender<Input>,
) -> (Arc<UdpSocket>, Vec<String>, Arc<AtomicBool>) {
    let stop = Arc::new(AtomicBool::new(false));
    let fallback = || {
        (
            Arc::new(UdpSocket::bind("127.0.0.1:0").expect("udp")),
            Vec::new(),
            stop.clone(),
        )
    };
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else {
        return fallback();
    };
    let _ = sock.set_read_timeout(Some(Duration::from_millis(300)));
    let port = sock.local_addr().map(|a| a.port()).unwrap_or(0);
    let mut ips: Vec<std::net::IpAddr> = Vec::new();
    for t in targets {
        let Ok(probe) = UdpSocket::bind("0.0.0.0:0") else {
            continue;
        };
        // Адрес со схемой (`tls://`) — только хост и порт.
        let addr = t.rsplit_once("://").map_or(t.as_str(), |(_, rest)| rest);
        if probe.connect(addr).is_ok()
            && let Ok(local) = probe.local_addr()
            && !ips.contains(&local.ip())
        {
            ips.push(local.ip());
        }
    }
    if ips.is_empty() {
        ips.push(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
    }
    let cands: Vec<String> = ips.iter().map(|ip| format!("{ip}:{port}")).collect();
    let sock = Arc::new(sock);
    let (reader, flag) = (sock.clone(), stop.clone());
    std::thread::Builder::new()
        .name("nodus-call-udp".into())
        .spawn(move || {
            let mut buf = [0u8; 1500];
            // STUN: до трёх попыток по 400 мс, ответ — по совпадению транзакции.
            let stun_req = stun.map(|_| nodus_protocol::stun::binding_request());
            let mut tries = 0u8;
            let mut next_try = std::time::Instant::now();
            while !flag.load(Ordering::Relaxed) {
                if let (Some(server), Some(req)) = (stun, stun_req.as_ref())
                    && tries < 3
                    && std::time::Instant::now() >= next_try
                {
                    tries += 1;
                    next_try = std::time::Instant::now() + Duration::from_millis(400);
                    let _ = reader.send_to(req, server);
                }
                match reader.recv_from(&mut buf) {
                    Ok((n, from)) => {
                        if n > 12 && buf[..8] == call.to_be_bytes() {
                            if tx
                                .send(Input::UdpMedia {
                                    call,
                                    from,
                                    data: buf[..n].to_vec(),
                                })
                                .is_err()
                            {
                                break;
                            }
                        } else if let Some(req) = &stun_req
                            && let Some(ext) = nodus_protocol::stun::mapped_address(&buf[..n], req)
                            && tx.send(Input::UdpStun { call, addr: ext }).is_err()
                        {
                            break;
                        }
                    }
                    Err(e)
                        if e.kind() == io::ErrorKind::WouldBlock
                            || e.kind() == io::ErrorKind::TimedOut => {}
                    Err(_) => break,
                }
            }
        })
        .ok();
    (sock, cands, stop)
}

/// Звонок без ответа дольше этого — кладём трубку.
const CALL_RING_TIMEOUT: Duration = Duration::from_secs(60);
/// Соединения не было: столько ждём рукопожатия, потом «не дозвонились».
const CALL_DIAL_TIMEOUT: Duration = Duration::from_secs(20);

impl Core {
    /// Позвонить: ключ медиа — внутри MLS; кадры медиа — по соединению чата.
    fn call(&mut self, conversation_id: i64, emit: &mut impl FnMut(EventData)) -> Result<()> {
        let conv = storage::conversation(&self.conn, conversation_id)?
            .filter(|c| c.is_secured() && !c.kind.is_group())
            .ok_or_else(|| Error::Invalid("Звонить можно в личном защищённом чате".into()))?;
        if self.calls.values().any(|c| c.state != CallState::Ended) {
            return Err(Error::Invalid("Разговор уже идёт".into()));
        }
        let peer = conv
            .peer_aid
            .clone()
            .ok_or_else(|| Error::Invalid("нет собеседника".into()))?;
        // Соединения нет — сначала дозвон (релей, затем напрямую); звонок уйдёт
        // после рукопожатия (`call_dialing`). Как в TD: трубка сама соединяет.
        let online = self.conn_for(&peer).is_some();
        if !online {
            let address = conv.address.as_deref().filter(|a| !a.is_empty());
            // Без адреса (у собеседника нет своего слушателя) — только через релей.
            let at_relay = self
                .relay
                .as_ref()
                .is_some_and(|r| r.ready && r.online.contains(&peer));
            if address.is_none() && !at_relay {
                return Err(Error::Invalid("Собеседник не в сети".into()));
            }
            self.reach(&peer, address, emit);
        }
        let id = self.now();
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(|e| Error::Invalid(e.to_string()))?;
        let (udp, cands, stop) = self.open_udp(id, Some(&conv));
        if online {
            let group = GroupId::from_slice(conv.group_id.as_deref().unwrap_or_default());
            let offer = self.mls.encrypt(
                &group,
                &App::CallOffer {
                    id,
                    key: key.to_vec(),
                    cands,
                },
            )?;
            self.send_to_aid(&peer, Frame::Mls(offer))?;
        }
        let state = if online {
            CallState::Outgoing
        } else {
            CallState::Dialing
        };
        self.calls.insert(
            id,
            Call {
                conv: conversation_id,
                peer,
                key,
                state,
                since: Instant::now(),
                seq: 0,
                udp: Some(udp),
                cands: Vec::new(),
                remote: None,
                last_in: None,
                last_udp_at: None,
                stop,
            },
        );
        emit(EventData::Call {
            call: id,
            conversation_id,
            state,
        });
        Ok(())
    }

    /// Удалить файлы вложений из папки профиля; записи `files` — снова «не скачано».
    fn clear_attachments(&mut self) -> Result<usize> {
        let mut n = 0;
        let Ok(entries) = std::fs::read_dir(&self.files) else {
            return Ok(0);
        };
        for e in entries.flatten() {
            if e.path().extension().is_some_and(|x| x == "bin")
                && std::fs::remove_file(e.path()).is_ok()
            {
                n += 1;
            }
        }
        storage::reset_files(&self.conn)?;
        Ok(n)
    }

    /// Закреп в группе едет остальным внутри MLS: `(автор, номер)` или откреп.
    fn pin_in_group(
        &mut self,
        conv: &Conversation,
        message_id: Option<i64>,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        if !conv.kind.is_group() || !conv.is_secured() {
            return Ok(());
        }
        let (to, dev, id) = match message_id {
            Some(mid) => {
                let (own, author, id, dev) = storage::reaction_target(&self.conn, mid)?
                    .ok_or_else(|| Error::NotFound(format!("сообщение {mid}")))?;
                (
                    if own {
                        self.mls.aid.clone()
                    } else {
                        author.unwrap_or_default()
                    },
                    // Своё сообщение отправлено этим устройством.
                    own.then(|| self.mls.device().device_pk.clone()).or(dev),
                    id,
                )
            }
            None => (Vec::new(), None, 0),
        };
        let group = GroupId::from_slice(conv.group_id.as_deref().unwrap_or_default());
        let wire = self.mls.encrypt(&group, &App::Pin { to, dev, id })?;
        self.forward(conv, &wire, None, emit);
        Ok(())
    }

    /// Реакция (M6): ставится/снимается у нас и едет внутри MLS автору сообщения
    /// (`to` — его AID, `id` — его номер); в группе — всем, как сообщения.
    fn react(
        &mut self,
        conversation_id: i64,
        message_id: i64,
        emoji: &str,
        on: bool,
        emit: &mut impl FnMut(EventData),
    ) -> Result<Reply> {
        let conv = storage::conversation(&self.conn, conversation_id)?
            .ok_or_else(|| Error::NotFound(format!("чат {conversation_id}")))?;
        conv.group_id
            .as_deref()
            .ok_or_else(|| Error::Invalid("Реакции — только в защищённом чате".into()))?;
        let (own, author, id, dev) = storage::reaction_target(&self.conn, message_id)?
            .ok_or_else(|| Error::NotFound(format!("сообщение {message_id}")))?;
        // Своё сообщение отправлено этим устройством.
        let dev = own.then(|| self.mls.device().device_pk.clone()).or(dev);
        let to = if own {
            self.mls.aid.clone()
        } else {
            author.or_else(|| conv.peer_aid.clone()).unwrap_or_default()
        };
        let mine = storage::my_reaction(&self.conn, message_id)?;
        if !on && mine.is_none() {
            return Ok(Reply::Ok);
        }
        let emoji = on.then(|| emoji.to_owned());
        let group = GroupId::from_slice(conv.group_id.as_deref().unwrap_or_default());
        let wire = self.mls.encrypt(
            &group,
            &App::React {
                to,
                dev,
                id,
                emoji: emoji.clone(),
            },
        )?;
        if conv.kind.is_group() {
            self.forward(&conv, &wire, None, emit);
        } else if let Some(aid) = conv.peer_aid.as_deref() {
            self.send_to_aid(aid, Frame::Mls(wire))?;
        }
        if let Some(m) =
            storage::set_reaction(&self.conn, message_id, &self.mls.aid, emoji.as_deref())?
        {
            emit(EventData::MessageUpdated(m));
        }
        Ok(Reply::Ok)
    }

    /// Соединение с собеседником проверено — звонок, ждавший его, начинает звонить.
    fn call_dialing(&mut self, aid: &[u8], emit: &mut impl FnMut(EventData)) -> Result<()> {
        let ids: Vec<i64> = self
            .calls
            .iter()
            .filter(|(_, c)| c.state == CallState::Dialing && c.peer == aid)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            let (conv, key) = {
                let c = self.calls.get(&id).expect("есть");
                (c.conv, c.key)
            };
            let conv = storage::conversation(&self.conn, conv)?
                .ok_or_else(|| Error::NotFound(format!("чат {conv}")))?;
            let group = GroupId::from_slice(conv.group_id.as_deref().unwrap_or_default());
            let cands = self.my_cands(&id, &conv);
            let offer = self.mls.encrypt(
                &group,
                &App::CallOffer {
                    id,
                    key: key.to_vec(),
                    cands,
                },
            )?;
            self.send_to_aid(aid, Frame::Mls(offer))?;
            let c = self.calls.get_mut(&id).expect("есть");
            (c.state, c.since) = (CallState::Outgoing, Instant::now());
            emit(EventData::Call {
                call: id,
                conversation_id: conv.id,
                state: CallState::Outgoing,
            });
        }
        Ok(())
    }

    fn call_accept(
        &mut self,
        conversation_id: i64,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        let id = self.call_id(conversation_id, CallState::Ringing)?;
        let conv = storage::conversation(&self.conn, conversation_id)?
            .ok_or_else(|| Error::NotFound(format!("чат {conversation_id}")))?;
        let group = GroupId::from_slice(conv.group_id.as_deref().unwrap_or_default());
        let cands = self.my_cands(&id, &conv);
        let answer = self.mls.encrypt(&group, &App::CallAnswer { id, cands })?;
        self.send_to_aid(&self.calls[&id].peer.clone(), Frame::Mls(answer))?;
        let call = self.calls.get_mut(&id).expect("есть");
        (call.state, call.since, call.seq) = (CallState::Active, Instant::now(), 0);
        emit(EventData::Call {
            call: id,
            conversation_id,
            state: CallState::Active,
        });
        Ok(())
    }

    fn call_hangup(
        &mut self,
        conversation_id: i64,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        let id = self
            .calls
            .iter()
            .find(|(_, c)| c.conv == conversation_id && c.state != CallState::Ended)
            .map(|(id, _)| *id)
            .ok_or_else(|| Error::Invalid("звонка нет".into()))?;
        self.call_end(id, true, emit);
        Ok(())
    }

    /// Наши кандидаты для звонка: по сокету, что уже открыт («ip:порт»).
    fn my_cands(&self, call: &i64, conv: &Conversation) -> Vec<String> {
        let port = self
            .calls
            .get(call)
            .and_then(|c| c.udp.as_ref())
            .and_then(|u| u.local_addr().ok())
            .map(|a| a.port())
            .unwrap_or(0);
        let mut ips: Vec<std::net::IpAddr> = self
            .listener
            .filter(|a| !a.ip().is_unspecified())
            .map(|a| a.ip())
            .into_iter()
            .collect();
        for t in [self.relay_addr.clone(), conv.address.clone()]
            .into_iter()
            .flatten()
        {
            let addr = t.rsplit_once("://").map_or(t.as_str(), |(_, rest)| rest);
            let Ok(probe) = UdpSocket::bind("0.0.0.0:0") else {
                continue;
            };
            if probe.connect(addr).is_ok()
                && let Ok(local) = probe.local_addr()
                && !ips.contains(&local.ip())
            {
                ips.push(local.ip());
            }
        }
        if ips.is_empty() {
            ips.push(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
        }
        ips.iter().map(|ip| format!("{ip}:{port}")).collect()
    }

    /// Сокет звонка и поток чтения; `cands` — «ip:порт» с точки зрения адреса
    /// собеседника и релея; STUN — через релей, если он есть.
    fn open_udp(
        &self,
        call: i64,
        conv: Option<&Conversation>,
    ) -> (Arc<UdpSocket>, Vec<String>, Arc<AtomicBool>) {
        let targets: Vec<String> = [
            self.relay_addr.clone(),
            conv.and_then(|c| c.address.clone()),
        ]
        .into_iter()
        .flatten()
        .collect();
        let stun = self.relay_addr.as_deref().and_then(|r| {
            r.rsplit_once("://")
                .map_or(r, |(_, rest)| rest)
                .to_socket_addrs()
                .ok()?
                .next()
        });
        open_udp(call, &targets, stun, self.tx.clone())
    }

    /// Кадр медиа собеседнику: первый байт — вид, дальше шифр ключом звонка,
    /// nonce = номер ‖ seq. Аудио дублируется по UDP (кандидаты собеседника),
    /// пока не подтверждён адрес; видео — только по каналу чата.
    fn call_media(&mut self, call: i64, data: Vec<u8>, kind: u8) {
        let Some(c) = self
            .calls
            .get_mut(&call)
            .filter(|c| c.state == CallState::Active)
        else {
            return;
        };
        let seq = c.seq;
        c.seq = c.seq.wrapping_add(1);
        // UDP подтверждён свежим кадром оттуда — аудио идёт только по UDP;
        // иначе — по обоим путям сразу (дырокол и страховка).
        let udp_live = kind != MEDIA_VIDEO
            && c.remote.is_some()
            && c.last_udp_at
                .is_some_and(|t| t.elapsed() < Duration::from_secs(3));
        let (key, peer, udp, targets) = (
            c.key,
            c.peer.clone(),
            c.udp.clone(),
            match c.remote {
                Some(r) => vec![r],
                None => c.cands.clone(),
            },
        );
        let mut nonce = [0u8; 12];
        nonce[..8].copy_from_slice(&call.to_be_bytes());
        nonce[8..].copy_from_slice(&seq.to_be_bytes());
        let mut body = vec![kind];
        body.extend_from_slice(&data);
        let tag = match ChaCha20Poly1305::new(Key::from_slice(&key)).encrypt_in_place_detached(
            Nonce::from_slice(&nonce),
            b"",
            &mut body,
        ) {
            Ok(t) => t,
            Err(_) => return,
        };
        body.extend_from_slice(&tag);
        let mut packet = Vec::with_capacity(12 + body.len());
        if kind != MEDIA_VIDEO
            && !targets.is_empty()
            && let Some(sock) = &udp
        {
            packet.extend_from_slice(&call.to_be_bytes());
            packet.extend_from_slice(&seq.to_be_bytes());
            packet.extend_from_slice(&body);
            for t in &targets {
                let _ = sock.send_to(&packet, t);
            }
        }
        if udp_live {
            return;
        }
        let _ = self.send_to_aid(
            &peer,
            Frame::Media {
                call,
                seq,
                data: body,
            },
        );
    }

    /// Звонок чата в нужном состоянии.
    fn call_id(&self, conversation_id: i64, state: CallState) -> Result<i64> {
        self.calls
            .iter()
            .find(|(_, c)| c.conv == conversation_id && c.state == state)
            .map(|(id, _)| *id)
            .ok_or_else(|| Error::Invalid("звонка нет".into()))
    }

    /// Конец звонка: `tell` — отправить `CallEnd` собеседнику (мы положили).
    fn call_end(&mut self, id: i64, tell: bool, emit: &mut impl FnMut(EventData)) {
        let Some(c) = self.calls.get_mut(&id) else {
            return;
        };
        let (conv, peer) = (c.conv, c.peer.clone());
        c.state = CallState::Ended;
        if tell && let Ok(Some(conversation)) = storage::conversation(&self.conn, conv) {
            let group = GroupId::from_slice(conversation.group_id.as_deref().unwrap_or_default());
            if let Ok(end) = self.mls.encrypt(&group, &App::CallEnd { id }) {
                let _ = self.send_to_aid(&peer, Frame::Mls(end));
            }
        }
        if let Some(c) = self.calls.remove(&id) {
            c.stop.store(true, Ordering::Relaxed);
        }
        emit(EventData::Call {
            call: id,
            conversation_id: conv,
            state: CallState::Ended,
        });
    }

    /// `CallOffer` от собеседника: заняты — отказ, иначе звоним.
    fn call_offered(
        &mut self,
        id: i64,
        key: Vec<u8>,
        cands: Vec<String>,
        conv: &Conversation,
        from: &[u8],
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        let busy = self.calls.values().any(|c| c.state != CallState::Ended);
        let key: [u8; 32] = key
            .as_slice()
            .try_into()
            .map_err(|_| Error::Invalid("ключ звонка не 32 байта".into()))?;
        if busy || !conv.peer_aid.as_deref().is_some_and(|a| a == from) {
            let group = GroupId::from_slice(conv.group_id.as_deref().unwrap_or_default());
            let end = self.mls.encrypt(&group, &App::CallEnd { id })?;
            self.send_to_aid(from, Frame::Mls(end))?;
            return Ok(());
        }
        let (udp, _, stop) = self.open_udp(id, Some(conv));
        self.calls.insert(
            id,
            Call {
                conv: conv.id,
                peer: from.to_vec(),
                key,
                state: CallState::Ringing,
                since: Instant::now(),
                seq: 0,
                udp: Some(udp),
                cands: parse_cands(&cands),
                remote: None,
                last_in: None,
                last_udp_at: None,
                stop,
            },
        );
        emit(EventData::Call {
            call: id,
            conversation_id: conv.id,
            state: CallState::Ringing,
        });
        Ok(())
    }

    /// Кадр медиа от собеседника по каналу чата.
    fn call_frame(
        &mut self,
        call: i64,
        seq: u32,
        data: Vec<u8>,
        from: &[u8],
        emit: &mut impl FnMut(EventData),
    ) {
        if !self
            .calls
            .get(&call)
            .is_some_and(|c| c.state == CallState::Active && c.peer == from)
        {
            return;
        }
        self.call_decrypt(call, seq, data, false, emit);
    }

    /// Кадр по UDP: заголовок «номер ‖ seq ‖ шифротекст»; подлинность — самим
    /// ключом звонка (есть только у собеседника). Первый действительный пакет
    /// закрепляет адрес — дальше шлём туда.
    fn call_udp_frame(
        &mut self,
        call: i64,
        from: std::net::SocketAddr,
        packet: Vec<u8>,
        emit: &mut impl FnMut(EventData),
    ) {
        if packet.len() < 12 + 17 || packet[..8] != call.to_be_bytes() {
            return;
        }
        let seq = u32::from_be_bytes(packet[8..12].try_into().expect("4 байта"));
        let first = self.calls.get(&call).is_some_and(|c| c.remote.is_none());
        if first {
            trace(format!("звонок {call}: медиа по UDP с {from}"));
        }
        if let Some(c) = self.calls.get_mut(&call) {
            c.remote = Some(from);
        }
        if self.call_decrypt(call, seq, packet[12..].to_vec(), true, emit)
            && let Some(c) = self.calls.get_mut(&call)
        {
            c.last_udp_at = Some(Instant::now());
        }
    }

    /// Общее для обоих путей: повтор (TCP и UDP дублируют) — мимо; расшифровали
    /// — интерфейсу. `true` — кадр действительный (даже если повтор).
    fn call_decrypt(
        &mut self,
        call: i64,
        seq: u32,
        data: Vec<u8>,
        udp: bool,
        emit: &mut impl FnMut(EventData),
    ) -> bool {
        let Some(c) = self
            .calls
            .get_mut(&call)
            .filter(|c| c.state == CallState::Active)
        else {
            return false;
        };
        let key = c.key;
        let mut nonce = [0u8; 12];
        nonce[..8].copy_from_slice(&call.to_be_bytes());
        nonce[8..].copy_from_slice(&seq.to_be_bytes());
        let mut body = data;
        let tag = body.split_off(body.len().saturating_sub(16));
        if ChaCha20Poly1305::new(Key::from_slice(&key))
            .decrypt_in_place_detached(
                Nonce::from_slice(&nonce),
                b"",
                &mut body,
                GenericArray::from_slice(&tag),
            )
            .is_err()
        {
            trace("звонок: кадр медиа не разобран");
            return false;
        }
        // Повтор по другому пути: уже приняли этот или более поздний кадр.
        let dup = self
            .calls
            .get(&call)
            .and_then(|c| c.last_in)
            .is_some_and(|l| seq <= l);
        if let Some(c) = self.calls.get_mut(&call) {
            c.last_in = Some(c.last_in.map_or(seq, |l: u32| l.max(seq)));
        }
        if !dup {
            emit(EventData::Media {
                call,
                data: body,
                udp,
            });
        }
        true
    }

    /// Поздний кандидат: `CallCand` внутри MLS или ответ STUN по нашему сокету.
    fn call_stun(&mut self, call: i64, addr: std::net::SocketAddr) {
        let Some(conv) = self.calls.get(&call).map(|c| c.conv) else {
            return;
        };
        let Ok(Some(conv)) = storage::conversation(&self.conn, conv) else {
            return;
        };
        let group = GroupId::from_slice(conv.group_id.as_deref().unwrap_or_default());
        if let Ok(wire) = self.mls.encrypt(
            &group,
            &App::CallCand {
                id: call,
                cand: addr.to_string(),
            },
        ) {
            let _ = self.send_to_aid(&self.calls[&call].peer.clone(), Frame::Mls(wire));
        }
    }
}

/// «ip:порт» → адреса; мусор — мимо.
fn parse_cands(cands: &[String]) -> Vec<std::net::SocketAddr> {
    cands.iter().filter_map(|c| c.parse().ok()).collect()
}

/// Офлайн‑участник новой группы: в `deferred_adds` с группой 0 — после создания
/// группы `finish_group` подставит её id.
const GROUP_BEING_CREATED: i64 = 0;

/// Собираем KeyPackage для состава: новая группа или добавление в `group`.
struct PendingGroup {
    name: String,
    group: Option<i64>,
    /// Личные чаты участников: `(чат, его AID)`.
    members: Vec<(i64, Vec<u8>)>,
    /// Что уже пришло: `(AID, KeyPackage, креденшел)`.
    kps: Vec<(Vec<u8>, Vec<u8>, Vec<u8>)>,
}

/// Движок останавливается — соединения закрываются целиком (и со стороны
/// читающих потоков), иначе собеседник не узнает об этом до своего таймаута.
impl Drop for Core {
    fn drop(&mut self) {
        if let Some(stop) = &self.stop {
            stop.store(true, Ordering::Relaxed);
        }
        // Будим поток accept: он увидит остановку и закроет слушатель сразу,
        // а не при следующем опросе.
        if let Some(addr) = self.listener {
            let _ = TcpStream::connect_timeout(&addr, Duration::from_millis(200));
        }
        if let Some(thread) = self.accept_thread.take() {
            let _ = thread.join();
        }
        for conn in self.conns.values() {
            let _ = conn.writer.shutdown();
        }
        // Релею — тоже: иначе регистрация висит до его таймаута простоя, и нас
        // считают «в сети».
        self.drop_relay();
    }
}

impl Core {
    fn listen(&mut self, port: u16) -> Result<String> {
        if self.port != 0 {
            return Ok(self.my_address());
        }
        // Все интерфейсы, IPv4 и IPv6 (`[::]` принимает и v4‑mapped): так работает
        // и локальная сеть. Без IPv6 на машине — только IPv4.
        let listener = TcpListener::bind(std::net::SocketAddr::from(([0u16; 8], port)))
            .or_else(|_| TcpListener::bind(("0.0.0.0", port)))
            .map_err(net_err)?;
        let local = listener.local_addr().map_err(net_err)?;
        self.port = local.port();
        self.listener = Some(local);
        trace(format!("слушаем порт {}", self.port));
        let tx = self.tx.clone();
        let stop = Arc::new(AtomicBool::new(false));
        self.stop = Some(stop.clone());
        // Неблокирующий accept: с остановкой движка слушатель закрывается сам,
        // а не остаётся принимать «в никуда» до конца процесса.
        listener.set_nonblocking(true).map_err(net_err)?;
        self.accept_thread = Some(
            std::thread::Builder::new()
                .name("nodus-accept".into())
                .spawn(move || {
                    // Подряд неудачных accept (исчерпание дескрипторов, обрыв
                    // до принятия) — переживаем; мёртв слушатель, только если не
                    // оживает 20 с — тогда говорим двигателю.
                    let mut failures = 0u32;
                    loop {
                        match listener.accept() {
                            Ok((stream, _)) => {
                                failures = 0;
                                let _ = stream.set_nonblocking(false);
                                if tx.send(Input::Accepted(stream)).is_err() {
                                    break;
                                }
                            }
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                                if stop.load(Ordering::Relaxed) {
                                    break;
                                }
                                std::thread::sleep(Duration::from_millis(50));
                            }
                            Err(e) => {
                                failures += 1;
                                if failures >= 100 {
                                    let _ = tx.send(Input::ListenerDead(e.to_string()));
                                    break;
                                }
                                std::thread::sleep(Duration::from_millis(200));
                            }
                        }
                    }
                })
                .map_err(net_err)?,
        );

        Ok(self.my_address())
    }

    /// Закрыть слушатель (порт в настройках сменили или обнулили).
    fn unlisten(&mut self) {
        if let Some(stop) = self.stop.take() {
            stop.store(true, Ordering::Relaxed);
        }
        if let Some(addr) = self.listener.take() {
            let _ = TcpStream::connect_timeout(&addr, Duration::from_millis(200));
        }
        if let Some(thread) = self.accept_thread.take() {
            let _ = thread.join();
        }
        self.port = 0;
    }

    fn my_address(&self) -> String {
        format!("localhost:{}", self.port)
    }

    fn name(&self) -> String {
        crate::mls::display_name(&self.conn)
    }

    /// Входящий или исходящий TCP: писатель — клон сокета, читатель — сокет.
    fn tcp_conn(&mut self, stream: TcpStream, dialed: Option<String>) -> Option<u64> {
        let _ = stream.set_nodelay(true);
        // ponytail: запись в сокет — из потока движка, таймаут 5 с; зависший
        // собеседник на это время задержит ответы на команды UI.
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
        // IPv6 — в скобках: `remote` идёт в `call_back` («адрес:порт») и в лог.
        let remote = stream
            .peer_addr()
            .map(|a| match a.ip().to_canonical() {
                ip if ip.is_ipv6() => format!("[{ip}]"),
                ip => ip.to_string(),
            })
            .unwrap_or_default();
        let writer = stream.try_clone().ok()?;
        self.add_conn(Box::new(writer), Box::new(stream), dialed, remote)
    }

    /// Любой поток: `remote` — кто с той стороны (IP сокета или «релей»).
    fn add_conn(
        &mut self,
        writer: Box<dyn Stream>,
        reader: Box<dyn Stream>,
        dialed: Option<String>,
        remote: String,
    ) -> Option<u64> {
        // Лимит — только для входящих по TCP (`dialed == None`): свои звонки и
        // каналы релея не подводят. Лишнее закрывается вместе с сокетом.
        if dialed.is_none()
            && (self.conns.len() >= MAX_CONNS
                || self.conns.values().filter(|c| !c.ready).count() >= MAX_HANDSHAKES)
        {
            trace(format!("входящее от {remote} отказано: лимит соединений"));
            return None;
        }
        let id = self.next_conn;
        self.next_conn += 1;
        trace(format!(
            "соединение {id}: {} → {}",
            self.my_address(),
            remote
        ));
        net::spawn_reader(reader, id, self.tx.clone());
        self.conns.insert(
            id,
            Conn {
                writer,
                pending: None,
                ready: false,
                since: Instant::now(),
                dialed,
                remote,
                call_back: None,
                peer: None,
                hello: None,
                fresh_asked: false,
                verified: false,
                device: None,
                ping: None,
                last: Instant::now(),
                ping_at: None,
                duel: false,
                superseded: false,
                pairing: false,
            },
        );
        Some(id)
    }

    /// Другое живое соединение с этим собеседником.
    fn rival(&self, conn_id: u64, aid: &[u8], device: Option<&[u8]>) -> bool {
        self.conns
            .iter()
            .any(|(&id, c)| id != conn_id && !c.superseded && c.owns(aid) && c.same_device(device))
    }

    /// Рукопожатие на `conn_id` завершено: остальные соединения с тем же
    /// устройством не нужны (другие устройства аккаунта живут рядом).
    fn keep_one(&mut self, conn_id: u64, aid: &[u8], device: Option<&[u8]>) {
        for (id, c) in self.conns.iter_mut() {
            if *id != conn_id && !c.superseded && c.owns(aid) && c.same_device(device) {
                c.superseded = true;
                let _ = c.writer.shutdown();
            }
        }
    }

    /// Закрыть соединение молча: вместо него работает другое с тем же собеседником.
    fn supersede(&mut self, conn_id: u64) {
        if let Some(c) = self.conns.get_mut(&conn_id) {
            c.superseded = true;
            let _ = c.writer.shutdown();
        }
    }

    /// Подключиться по адресу или по приглашению (или открыть уже существующий
    /// чат с ним).
    fn connect(&mut self, target: &str, emit: &mut impl FnMut(EventData)) -> Result<Reply> {
        if target
            .trim_start()
            .starts_with(nodus_protocol::INVITE_PREFIX)
        {
            return self.connect_invite(target, emit);
        }
        let address = target.trim();
        if address.is_empty() || !address.contains(':') {
            return Err(Error::Invalid(
                "нужен адрес вида «адрес:порт», например 127.0.0.1:4881".into(),
            ));
        }
        let connected = self
            .conns
            .values()
            .find(|c| {
                c.verified
                    && (c.dialed.as_deref() == Some(address)
                        || c.call_back.as_deref() == Some(address))
            })
            .and_then(|c| c.peer.clone());
        if let Some(peer) = connected
            && let Some(conv) = storage::conversation_by_aid(&self.conn, &peer)?
        {
            emit(EventData::ConversationUpdated(conv.clone()));
            return Ok(Reply::Conversation(conv));
        }
        self.dial(address);
        Ok(Reply::Ok)
    }

    /// По ссылке приглашения: ключи проверяются, контакт запоминается с
    /// доверием «по приглашению» и мы звоним по первой подсказке адреса.
    fn connect_invite(&mut self, url: &str, emit: &mut impl FnMut(EventData)) -> Result<Reply> {
        let invite =
            nodus_protocol::parse_invite_url(url).map_err(|e| Error::Invalid(e.to_string()))?;
        let aid = nodus_protocol::verify_invite(&invite)
            .map_err(|e| Error::Invalid(format!("приглашение не проходит проверку: {e}")))?;
        if aid.as_slice() == self.mls.aid {
            return Err(Error::Invalid(
                "это ссылка вашего собственного приглашения".into(),
            ));
        }
        let credential = &invite.credentials[0];
        let conv = storage::add_contact(
            &self.conn,
            &storage::clean_name(&invite.name),
            &aid,
            &invite.account_pk,
            &credential.device_id,
            Some(&invite.addresses[0]),
        )?;
        emit(EventData::ConversationUpdated(conv));
        self.reach(&aid, Some(invite.addresses[0].as_str()), emit);
        Ok(Reply::Ok)
    }

    /// Кадр нашего приветствия: кто мы (корневый ключ и креденшел устройства).
    fn my_hello(&self) -> Result<Hello> {
        let credential = self.mls.device().clone();
        let mut hello = Hello {
            version_min: PROTOCOL_VERSION,
            version_max: PROTOCOL_VERSION,
            aid: self.mls.aid.clone(),
            device_id: credential.device_id.clone(),
            credential: Some(credential),
            revocations_digest: Sha256::digest(b"").to_vec(),
            features: FEATURES.iter().map(|f| f.to_string()).collect(),
            max_envelope: MAX_ENVELOPE,
            max_frame: MAX_ENVELOPE,
            nonce: random::<32>()?,
            timestamp_ms: self.now().max(0) as u64,
            connection_id: random::<16>()?,
            signature: Vec::new(),
        };
        hello.signature = self
            .mls
            .sign_device(&preimage::hello(&hello).map_err(preimage_err)?)?;
        Ok(hello)
    }

    /// Подпись вызова по обоим приветствиям — ключом устройства.
    fn challenge_sig(&self, initiator: &Hello, responder: &Hello) -> Result<Vec<u8>> {
        self.mls
            .sign_device(&preimage::challenge(initiator, responder).map_err(preimage_err)?)
    }

    /// Наш кадр приветствия с неподписанными подсказками и само приветствие.
    fn hello_frame(&self, fresh: bool) -> Result<(Frame, Hello)> {
        let hello = self.my_hello()?;
        Ok((
            Frame::Hello {
                signed: hello.encode_to_vec(),
                root: self.mls.root().to_vec(),
                name: self.name(),
                port: self.port,
                fresh,
            },
            hello,
        ))
    }

    /// «Позвонить ещё раз» по сохранённому адресу; адреса нет — так и сказать.
    fn reconnect(&mut self, conversation_id: i64, emit: &mut impl FnMut(EventData)) -> Result<()> {
        let conv = storage::conversation(&self.conn, conversation_id)?
            .ok_or_else(|| Error::NotFound(format!("чат {conversation_id}")))?;
        let connected = conv
            .peer_aid
            .as_ref()
            .is_some_and(|aid| self.conn_for(aid).is_some());
        match (connected, conv.address.as_deref()) {
            (false, address) if conv.peer_aid.is_some() => {
                self.reach(conv.peer_aid.as_deref().unwrap_or_default(), address, emit)
            }
            (false, None) => emit(EventData::Failed(
                "Адрес собеседника неизвестен — попросите у него новое приглашение".into(),
            )),
            _ => {}
        }
        Ok(())
    }

    // ── релей (ADR‑029) ──────────────────────────────────────────────────────

    /// Релей из настроек: пусто — выключить, иной — переподключиться.
    /// Список релеев из одной настройки: через запятую, точку с запятой или пробел.
    fn relay_list(address: &str) -> Vec<String> {
        address
            .split([',', ';'])
            .flat_map(str::split_whitespace)
            .map(str::to_owned)
            .collect()
    }

    fn set_relay(&mut self, address: &str, emit: &mut impl FnMut(EventData)) {
        let list = Self::relay_list(address);
        if list.is_empty() {
            let had = self.relay.is_some() || self.relay_dialing;
            self.relays.clear();
            self.relay_addr = None;
            self.drop_relay();
            if !had {
                emit(EventData::Relay {
                    connected: false,
                    address: String::new(),
                });
            }
            return;
        }
        if let Some(bad) = list.iter().find(|a| !a.contains(':')) {
            emit(EventData::Failed(format!(
                "Релей {bad}: нужен адрес вида «адрес:порт», например 203.0.113.7:7100"
            )));
            return;
        }
        if list == self.relays && (self.relay.is_some() || self.relay_dialing) {
            return; // уже эти
        }
        self.relays = list;
        self.relay_next = 0;
        self.relay_addr = Some(self.relays[0].clone());
        self.drop_relay();
        // Отпечаток нового релея закрепится при подключении — старый не показываем.
        if storage::set_setting(&self.conn, "relay.fp", "").is_ok() {
            emit(EventData::SettingsChanged("relay.fp".into(), String::new()));
        }
        self.relay_connect();
    }

    /// Релеев несколько: следующий по списку — пауза не растёт.
    fn relay_rotate(&mut self) {
        if self.relays.len() > 1 {
            self.relay_next = (self.relay_next + 1) % self.relays.len();
            self.relay_addr = Some(self.relays[self.relay_next].clone());
        }
    }

    /// Закреплённые отпечатки по адресам: «адрес=отпечаток;…».
    fn relay_pins(&self) -> Vec<(String, String)> {
        storage::read_settings(&self.conn)
            .ok()
            .and_then(|s| s.get("relay.pins").cloned())
            .map(|pins| {
                pins.split(';')
                    .filter_map(|p| p.split_once('='))
                    .map(|(a, f)| (a.to_owned(), f.to_owned()))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn drop_relay(&mut self) {
        if let Some(r) = self.relay.take() {
            let _ = r.link.control.shutdown(std::net::Shutdown::Both);
        }
    }

    fn relay_connect(&mut self) {
        let Some(addr) = self.relay_addr.clone() else {
            return;
        };
        self.relay_gen += 1;
        self.relay_dialing = true;
        self.relay_retry = None;
        // Закреплённый отпечаток сертификата TLS‑релея (TOFU при первом подключении).
        let pin = self
            .relay_pins()
            .into_iter()
            .find(|(a, _)| *a == addr)
            .map(|(_, hex)| hex)
            .or_else(|| {
                // До списка релеев отпечаток хранился один (relay.fp) — это был
                // первый адрес списка; защищаем и его, пока нет записи в relay.pins.
                let fp = storage::read_settings(&self.conn)
                    .ok()?
                    .get("relay.fp")?
                    .clone();
                (!fp.is_empty()).then_some(fp)
            })
            .and_then(|hex| nodus_protocol::tls::parse_fp(&hex));
        crate::relay::connect(addr, self.relay_gen, pin, self.tx.clone());
    }

    /// Событие относится к текущему подключению.
    fn relay_current(&self, generation: u64) -> bool {
        self.relay_gen == generation
    }

    fn relay_up(
        &mut self,
        generation: u64,
        link: crate::relay::Link,
        emit: &mut impl FnMut(EventData),
    ) {
        self.relay_dialing = false;
        if !self.relay_current(generation) {
            let _ = link.control.shutdown(std::net::Shutdown::Both);
            return;
        }
        // Отпечаток сертификата TLS‑релея: при первом подключении закрепили —
        // показываем в настройках; другой отпечаток сюда бы не дошёл.
        if let Some(fp) = link.fingerprint {
            let hex = nodus_protocol::tls::hex_fp(&fp);
            // Отпечаток этого релея — в список закреплённых, в настройках — его.
            if let Some(addr) = self.relay_addr.clone() {
                let mut pins: Vec<_> = self
                    .relay_pins()
                    .into_iter()
                    .filter(|(a, _)| *a != addr)
                    .map(|(a, f)| format!("{a}={f}"))
                    .collect();
                pins.push(format!("{addr}={hex}"));
                let _ = storage::set_setting(&self.conn, "relay.pins", &pins.join(";"));
            }
            if storage::set_setting(&self.conn, "relay.fp", &hex).is_ok() {
                emit(EventData::SettingsChanged("relay.fp".into(), hex));
            }
        }
        let (frame, hello) = match self.hello_frame(false) {
            Ok(x) => x,
            Err(e) => {
                emit(EventData::Failed(format!("Релей: {}", e)));
                return;
            }
        };
        let Frame::Hello { signed, .. } = &frame else {
            unreachable!("hello_frame возвращает Hello");
        };
        let root = self.mls.root().to_vec();
        if !link.out.send(&RelayFrame::Hello {
            signed: signed.clone(),
            root,
        }) {
            return;
        }
        self.relay_since = Some(Instant::now());
        trace("релей: подключились, регистрируемся");
        self.relay = Some(RelayState {
            generation,
            link,
            hello,
            ready: false,
            online: HashSet::new(),
            pending: HashMap::new(),
            online_devices: HashMap::new(),
            next_tag: 1,
            rejected: HashSet::new(),
        });
    }

    fn relay_challenge(&mut self, generation: u64, nonce: [u8; 32]) -> Result<()> {
        let r = self
            .relay
            .as_mut()
            .filter(|r| r.generation == generation)
            .ok_or_else(|| Error::Net("релей отключён".into()))?;
        let sig = self
            .mls
            .sign_device(&nodus_protocol::relay_proof(&r.hello, &nonce).map_err(preimage_err)?)?;
        r.link
            .out
            .send(&RelayFrame::Proof { signature: sig })
            .then_some(())
            .ok_or_else(|| Error::Net("релей недоступен".into()))
    }

    fn relay_ready(
        &mut self,
        generation: u64,
        online: Vec<Vec<u8>>,
        emit: &mut impl FnMut(EventData),
    ) {
        let Some(r) = self.relay.as_mut().filter(|r| r.generation == generation) else {
            return;
        };
        r.ready = true;
        r.online = online.iter().cloned().collect();
        self.relay_since = None;
        self.relay_fails = 0;
        let n = online.len();
        trace(format!("релей: зарегистрированы, в сети {n}"));
        emit(EventData::Relay {
            connected: true,
            address: self.relay_addr.clone().unwrap_or_default(),
        });
        self.pairing_dial(emit);
        self.relay_due(emit);
    }

    fn relay_joined(
        &mut self,
        generation: u64,
        aid: Vec<u8>,
        device: Vec<u8>,
        emit: &mut impl FnMut(EventData),
    ) {
        if !self.relay_current(generation) {
            return;
        }
        if aid == self.mls.aid {
            // Своё другое устройство: канал к нему, дальше — рукопожатие и привязка.
            if device != self.mls.device().device_pk {
                let _ = self.relay_open(&aid, Some(&device));
            }
            return;
        }
        let fresh = self.relay.as_ref().is_none_or(|r| !r.online.contains(&aid));
        if fresh {
            self.unprobe(&aid);
        }
        if let Some(r) = self.relay.as_mut() {
            r.online.insert(aid.clone());
            let devices = r.online_devices.entry(aid.clone()).or_default();
            if !devices.contains(&device) {
                devices.push(device);
            }
        }
        self.relay_due_for(&aid, emit);
    }

    /// Всем, кто у релея в сети и кому есть что отправить, — канал.
    fn relay_due(&mut self, emit: &mut impl FnMut(EventData)) {
        let online: Vec<Vec<u8>> = self
            .relay
            .as_ref()
            .map(|r| r.online.iter().cloned().collect())
            .unwrap_or_default();
        for aid in online {
            self.relay_due_for(&aid, emit);
        }
    }

    fn relay_due_for(&mut self, aid: &[u8], _emit: &mut impl FnMut(EventData)) {
        if aid == self.mls.aid || self.conn_for(aid).is_some() {
            return;
        }
        let Ok(Some(conv)) = storage::conversation_by_aid(&self.conn, aid) else {
            return;
        };
        if conv.kind.is_group() {
            return;
        }
        // Неподтверждённое (ещё не отправлено или ждёт повтора) — повод позвонить.
        let pending = storage::pending_outbox(&self.conn, conv.id)
            .map(|rows| !rows.is_empty())
            .unwrap_or(false);
        if pending {
            let _ = self.relay_open_all(aid);
        }
    }

    /// Открыть канал к `aid`: рукопожатие пойдёт по нему, как по сокету.
    /// Канал к аккаунту `aid` — к устройству `device` (None — любое в сети).
    fn relay_open(&mut self, aid: &[u8], device: Option<&[u8]>) -> Result<()> {
        let r = self
            .relay
            .as_mut()
            .ok_or_else(|| Error::Net("релей не подключён".into()))?;
        let tag = r.next_tag;
        r.next_tag += 1;
        let (tx, rx) = mpsc::channel();
        r.link.pending.lock().unwrap().insert(tag, tx);
        r.link
            .out
            .send(&RelayFrame::Open {
                tag,
                to: aid.to_vec(),
                device: device.map(|d| d.to_vec()),
            })
            .then_some(())
            .ok_or_else(|| Error::Net("релей недоступен".into()))?;
        r.pending
            .insert(tag, (aid.to_vec(), device.map(|d| d.to_vec()), rx));
        Ok(())
    }

    /// Достучаться до аккаунта: канал к каждому устройству, что у релея в сети
    /// (неизвестны — к любому).
    fn relay_open_all(&mut self, aid: &[u8]) -> Result<()> {
        let devices: Vec<Vec<u8>> = self
            .relay
            .as_ref()
            .and_then(|r| r.online_devices.get(aid).cloned())
            .unwrap_or_default();
        if devices.is_empty() {
            return self.relay_open(aid, None);
        }
        for d in &devices {
            self.relay_open(aid, Some(d))?;
        }
        Ok(())
    }

    fn relay_opened(
        &mut self,
        generation: u64,
        tag: u64,
        pipe: u64,
        _emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        let Some(r) = self.relay.as_mut().filter(|r| r.generation == generation) else {
            return Ok(());
        };
        let Some((aid, _device, rx)) = r.pending.remove(&tag) else {
            return Ok(());
        };
        let out = r.link.out.clone();
        let (reader, writer) = crate::relay::PipeStream::pair(pipe, rx, out);
        let address = format!("релей:{}", crate::identity::short_id(&aid));
        let id = self
            .add_conn(writer, reader, Some(address), "релей".to_owned())
            .ok_or_else(|| Error::Net("не удалось открыть канал релея".into()))?;
        let (frame, hello) = self.hello_frame(false)?;
        self.send(id, frame)?;
        let conn = self.conns.get_mut(&id).expect("только что добавили");
        conn.pending = Some(Pending {
            mine: hello,
            theirs: None,
            peer: None,
            port: 0,
            fresh: false,
        });
        Ok(())
    }

    /// Релей не нашёл адресата — напрямую по адресу, если он известен.
    fn relay_offline(&mut self, generation: u64, tag: u64, emit: &mut impl FnMut(EventData)) {
        let pending = self
            .relay
            .as_mut()
            .filter(|r| r.generation == generation)
            .and_then(|r| r.pending.remove(&tag));
        let Some((aid, _, _)) = pending else {
            return;
        };
        // У аккаунта есть другие устройства, к которым каналы ещё открываются, —
        // «не в сети» дождётся их ответа.
        if self
            .relay
            .as_ref()
            .is_some_and(|r| r.pending.values().any(|(a, _, _)| a == &aid))
        {
            return;
        }
        if let Ok(Some(conv)) = storage::conversation_by_aid(&self.conn, &aid) {
            let _ = self.spool_pending(&conv, emit);
            match conv.address.as_deref() {
                Some(address) => self.dial(address),
                None => emit(EventData::Notice(
                    "Собеседник не в сети — сообщение уйдёт, как только он появится".into(),
                )),
            }
        }
    }

    fn relay_incoming(
        &mut self,
        generation: u64,
        pipe: u64,
        _from: Vec<u8>,
        rx: mpsc::Receiver<Vec<u8>>,
        _emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        let Some(r) = self.relay.as_ref().filter(|r| r.generation == generation) else {
            return Ok(()); // канал умершего соединения
        };
        let out = r.link.out.clone();
        let (reader, writer) = crate::relay::PipeStream::pair(pipe, rx, out);
        self.add_conn(writer, reader, None, "релей".to_owned());
        Ok(())
    }

    fn relay_down(
        &mut self,
        generation: u64,
        reason: Option<String>,
        emit: &mut impl FnMut(EventData),
    ) {
        self.relay_dialing = false;
        if !self.relay_current(generation) {
            return;
        }
        if let Some(r) = &reason {
            trace(format!("релей: {r}"));
            if r.contains("отпечаток") {
                // Подменённый релей: переподключения бессмысленны — говорим прямо.
                emit(EventData::Notice(format!(
                    "Релей не подключён: {r}. Если релей точно ваш — сохраните адрес в настройках заново"
                )));
            }
        }
        self.drop_relay();
        self.relay_since = None;
        let Some(addr) = self.relay_addr.clone() else {
            return; // выключили — событие уже было в set_relay
        };
        emit(EventData::Relay {
            connected: false,
            address: addr,
        });
        // Релеев несколько: следующий по списку через те же 5 с — пауза не растёт.
        self.relay_rotate();
        let wait = if self.relays.len() > 1 {
            5
        } else {
            self.relay_fails = self.relay_fails.saturating_add(1).min(4);
            [5u64, 15, 30, 60][(self.relay_fails - 1) as usize]
        };
        self.relay_retry = Some(Instant::now() + Duration::from_secs(wait));
    }

    /// Достучаться до `aid`: через релей, если он есть (нет у релея — напрямую),
    /// иначе по `address`.
    fn reach(&mut self, aid: &[u8], address: Option<&str>, emit: &mut impl FnMut(EventData)) {
        if self.relay.is_some() && self.relay_open_all(aid).is_ok() {
            return;
        }
        match address {
            Some(a) => self.dial(a),
            None => emit(EventData::Failed(
                "Адрес собеседника неизвестен — попросите у него новое приглашение".into(),
            )),
        }
    }

    fn dial(&mut self, address: &str) {
        self.dial_quiet(address, false)
    }

    /// `quiet` — фоновый пробник: неудача только в лог, без окна.
    fn dial_quiet(&mut self, address: &str, quiet: bool) {
        let tx = self.tx.clone();
        let address = address.to_owned();
        self.dialing.insert(address.clone());
        std::thread::Builder::new()
            .name("nodus-dial".into())
            .spawn(move || {
                let result = dial(&address);
                let _ = tx.send(Input::Dialed {
                    address,
                    result,
                    quiet,
                });
            })
            .expect("не удалось запустить поток подключения");
    }

    /// Direct P2P когда можно (ADR‑033): собеседник онлайн у релея или говорит
    /// с нами только через релей, а прямой адрес известен — раз в `PROBE_EVERY`
    /// звоним напрямую; удачный пробник заменяет канал релея.
    /// Собеседник объявился через релея — разрешаем прямой пробник сразу,
    /// не ждём, пока истечёт 10 минут с прошлой неудачи.
    fn unprobe(&mut self, aid: &[u8]) {
        let Ok(convs) = storage::conversations(&self.conn) else {
            return;
        };
        for c in convs {
            if c.peer_aid.as_deref() == Some(aid)
                && let Some(address) = c.address.as_deref()
            {
                self.probed.remove(address);
            }
        }
    }

    /// Локальный адрес маршрута по умолчанию: `connect` у UDP ничего не шлёт,
    /// только выбирает маршрут в ядре.
    fn default_route_ip() -> Option<IpAddr> {
        let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
        s.connect("1.1.1.1:53").ok()?;
        s.local_addr().ok().map(|a| a.ip())
    }

    /// Смена сети (Wi‑Fi → мобильная): адрес маршрута изменился — все сокеты
    /// мертвы, рвём сразу, а не ждём 90 с keepalive.
    /// ponytail: два равных маршрута будут дёргать каждые тик — тогда дебаунс.
    fn network_changed(&mut self) -> bool {
        let ip = Self::default_route_ip();
        let changed = self.local_ip.is_some_and(|prev| prev != ip);
        self.local_ip = Some(ip);
        changed
    }

    fn probe_direct(&mut self, emit: &mut impl FnMut(EventData)) -> Result<()> {
        let every = self.knobs.probe_every_dur();
        let mut targets: Vec<String> = Vec::new();
        for conv in storage::conversations(&self.conn)? {
            if conv.kind != ConversationKind::Dm {
                continue;
            }
            let Some(aid) = conv.peer_aid.as_deref() else {
                continue;
            };
            // «релей:…» — не адрес, а пометка «знакомы через релея».
            let Some(address) = conv.address.as_deref().filter(|a| !a.starts_with("релей:"))
            else {
                continue;
            };
            let conns = self.conns_of(aid);
            let online =
                !conns.is_empty() || self.relay.as_ref().is_some_and(|r| r.online.contains(aid));
            let relay_only = conns.iter().all(|id| self.conns[id].remote == "релей");
            if online
                && relay_only
                && !self.dialing.contains(address)
                && self.probed.get(address).is_none_or(|t| t.elapsed() > every)
            {
                targets.push(address.to_owned());
            }
        }
        for address in targets {
            trace(format!("пробуем напрямую: {address}"));
            self.probed.insert(address.clone(), Instant::now());
            self.dial_quiet(&address, true);
        }
        let _ = emit;
        Ok(())
    }

    fn dialed(
        &mut self,
        address: &str,
        result: io::Result<TcpStream>,
        quiet: bool,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        self.dialing.remove(address);
        let stream = match result {
            Ok(stream) => stream,
            Err(e) => {
                trace(format!("не удалось подключиться к {address}: {e}"));
                if quiet {
                    return Ok(());
                }
                emit(EventData::Failed(format!(
                    "Не удалось подключиться к {address}: {}",
                    human_io(&e)
                )));
                return Ok(());
            }
        };
        let id = self
            .tcp_conn(stream, Some(address.to_owned()))
            .ok_or_else(|| Error::Net("не удалось открыть соединение".into()))?;
        let (frame, hello) = self.hello_frame(false)?;
        self.send(id, frame)?;
        let conn = self.conns.get_mut(&id).expect("только что добавили");
        conn.pending = Some(Pending {
            mine: hello,
            theirs: None,
            peer: None,
            port: 0,
            fresh: false,
        });
        Ok(())
    }

    /// Шифротекст MLS — с соединения `conn_id` или из спула релея (`conn_id == 0`):
    /// отправителя и группу называет сам MLS, слову релея веры нет.
    fn frame_mls(
        &mut self,
        wire: Vec<u8>,
        conn_id: u64,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        // Не разобралось — не повод рвать соединение: в группе это
        // уже применённый коммит или опоздавшее сообщение прошлой эпохи
        // (отправитель повторит его в текущей), в личном чате — мусор.
        let decoded = match self.mls.decrypt(&wire) {
            Ok(decoded) => decoded,
            Err(e) => {
                self.t(format!("сообщение MLS не разобрано: {e}"));
                self.fork_check(&wire, emit);
                return Ok(());
            }
        };
        let (group, from, from_dev, app, commit) = decoded;
        let Some(conv) = storage::conversation_by_group(&self.conn, group.as_slice())? else {
            trace("сообщение из неизвестной группы");
            return Ok(());
        };
        if commit {
            self.last_commit
                .insert(group.clone(), from_dev.clone().unwrap_or_default());
        }
        // «Группа аккаунта» — тоже группа: отправник обязан быть участником.
        let group_chat = conv.kind.is_group() || conv.kind == ConversationKind::Account;
        let sender_aid = group_chat.then_some(from.as_slice());
        // Сообщение своего другого устройства в личном чате — своё (справа).
        let own_copy = !group_chat && from == self.mls.aid;
        if !group_chat {
            // Собеседник прислал по одному соединению — остальным нашим устройствам
            // пересылаем (у каждого свой лист). Копия от своего устройства, которую
            // мы уже видели напрямую, — мимо.
            let from_sibling = self
                .conns
                .get(&conn_id)
                .is_some_and(|c| c.peer.as_deref() == Some(self.mls.aid.as_slice()));
            let hash: [u8; 32] = Sha256::digest(&wire).into();
            if from_sibling {
                if !self.remember(hash) {
                    return Ok(());
                }
            } else if !own_copy {
                let me = self.mls.aid.clone();
                for c in self.conns_of(&me) {
                    if c != conn_id && self.send(c, Frame::Mls(wire.clone())).is_err() {
                        self.closed(c, emit);
                    }
                }
            }
        }
        if group_chat {
            // Каждый участник пересылает остальным: копии по другим путям
            // отбрасываем до расшифровки.
            if !self.remember(Sha256::digest(&wire).into()) {
                return Ok(());
            }
            if !storage::members(&self.conn, conv.id)?
                .iter()
                .any(|(a, _)| a == &from)
            {
                trace("сообщение группы не от участника");
                return Ok(());
            }
            if commit {
                // Коммит дошёл: состав по MLS, коммит — для опоздавших.
                storage::add_commit(&self.conn, conv.id, &wire)?;
                self.sync_members(&conv, &group)?;
                emit(EventData::ConversationUpdated(conv.clone()));
            }
            self.forward(&conv, &wire, Some(conn_id), emit);
        } else if !own_copy && conv.peer_aid.as_deref() != Some(from.as_slice()) {
            self.t(format!(
                "сообщение не от собеседника чата «{}» (от {})",
                conv.title,
                crate::identity::short_id(&from)
            ));
            return Ok(());
        } else if commit {
            // У собеседника появилось или ушло устройство.
            self.membership_changed(&conv, &group, emit)?;
        }
        let Some(app) = app else {
            return Ok(());
        };
        let sender = if own_copy {
            String::new()
        } else if group_chat {
            storage::member_name(&self.conn, conv.id, &from)?
        } else {
            conv.title.clone()
        };
        match app {
            App::Text {
                id,
                text,
                edited,
                forwarded_from,
            } => {
                self.hit("recv:decrypted");
                let m = storage::insert_incoming(
                    &self.conn,
                    conv.id,
                    &sender,
                    self.now(),
                    &text,
                    id,
                    edited,
                    forwarded_from.as_deref(),
                    None,
                    sender_aid,
                    from_dev.as_deref(),
                )?;
                self.hit("recv:stored");
                // Квитанция нужна и на повтор: без неё отправитель не остановится.
                if !self.hit("recv:ack") {
                    self.ack_frame(&conv, &from, from_dev.as_deref(), id, false, emit)?;
                }
                match m {
                    storage::Received::Added(m) => emit(EventData::MessageAdded(m)),
                    storage::Received::Edited(m) => emit(EventData::MessageUpdated(m)),
                    storage::Received::Duplicate => {}
                }
            }
            App::Edit { id, text } => {
                if let Some(m) = storage::edit_remote(
                    &self.conn,
                    conv.id,
                    id,
                    &text,
                    sender_aid,
                    from_dev.as_deref(),
                )? {
                    emit(EventData::MessageUpdated(m));
                }
            }
            App::Pin { .. } if !group_chat => {
                // В личном чате закреп локальный.
            }
            App::Pin { to, dev, id } => {
                // Закреп общий для группы: у всех такой же, какой поставил последний.
                let mid = if to.is_empty() {
                    None
                } else {
                    storage::message_id_of(&self.conn, conv.id, &to, dev.as_deref(), id)?
                };
                let conv = storage::set_pinned(&self.conn, conv.id, mid)?;
                emit(EventData::ConversationUpdated(conv));
            }
            App::React { to, dev, id, emoji } => {
                // Реакция на наше сообщение (`to` — мы) или на чужое в группе.
                if let Some(mid) =
                    storage::message_id_of(&self.conn, conv.id, &to, dev.as_deref(), id)?
                    && let Some(m) =
                        storage::set_reaction(&self.conn, mid, &from, emoji.as_deref())?
                {
                    emit(EventData::MessageUpdated(m));
                }
            }
            App::File {
                id,
                text,
                name,
                kind,
                duration_ms,
                len,
                key,
                nonce,
                sha256,
            } => {
                self.hit("recv:decrypted");
                let attachment = Attachment {
                    name,
                    size: storage::human_len(len),
                    kind: file_kind(kind),
                    duration_ms: (kind == 2).then_some(duration_ms),
                };
                let received = storage::insert_incoming(
                    &self.conn,
                    conv.id,
                    &sender,
                    self.now(),
                    &text,
                    id,
                    false,
                    None,
                    Some(&attachment),
                    sender_aid,
                    from_dev.as_deref(),
                )?;
                self.hit("recv:stored");
                // Квитанция нужна и на повтор: без неё отправитель не остановится.
                if !self.hit("recv:ack") {
                    self.ack_frame(&conv, &from, from_dev.as_deref(), id, false, emit)?;
                }
                match received {
                    storage::Received::Added(m) => {
                        storage::insert_file(&self.conn, m.id, &key, &nonce, &sha256, len, 0)?;
                        let m = storage::message(&self.conn, m.id)?
                            .ok_or_else(|| Error::NotFound(format!("сообщение {}", m.id)))?;
                        emit(EventData::MessageAdded(m));
                    }
                    storage::Received::Edited(m) => emit(EventData::MessageUpdated(m)),
                    storage::Received::Duplicate => {}
                }
                // Карточка уже у нас — качаем сам файл у отправителя (или дочитываем).
                if let Some(c) = self.conn_for(&from) {
                    self.pull_files(&conv, c, sender_aid)?;
                }
            }
            App::Delete { id } => {
                if let Some(mid) = storage::delete_remote(
                    &self.conn,
                    conv.id,
                    id,
                    sender_aid,
                    from_dev.as_deref(),
                )? {
                    self.forget_file(mid);
                    emit(EventData::MessageDeleted {
                        conversation_id: conv.id,
                        id: mid,
                    });
                    emit(EventData::ConversationUpdated(conv.clone()));
                }
            }
            App::CallOffer { id, key, cands } => {
                // Звонки — только личные (в группе предложения игнорируем).
                if !group_chat {
                    self.call_offered(id, key, cands, &conv, &from, emit)?;
                }
            }
            App::CallAnswer { id, cands } => {
                if !group_chat
                    && let Some(c) = self
                        .calls
                        .get_mut(&id)
                        .filter(|c| c.state == CallState::Outgoing)
                {
                    c.cands = parse_cands(&cands);
                    (c.state, c.since, c.seq) = (CallState::Active, Instant::now(), 0);
                    emit(EventData::Call {
                        call: id,
                        conversation_id: conv.id,
                        state: CallState::Active,
                    });
                }
            }
            App::CallCand { id, cand } => {
                if let Some(c) = self.calls.get_mut(&id)
                    && let Ok(a) = cand.parse::<std::net::SocketAddr>()
                    && !c.cands.contains(&a)
                {
                    c.cands.push(a);
                }
            }
            App::CallEnd { id } => {
                if !group_chat && self.calls.contains_key(&id) {
                    self.call_end(id, false, emit);
                }
            }
            App::Ack { id } => {
                if !group_chat && !self.hit("ack:received") {
                    self.acked(id, emit)?;
                }
            }
            App::GroupAck { to, dev, id, read } => {
                if to == self.mls.aid {
                    let mine = dev
                        .as_deref()
                        .is_none_or(|d| d == self.mls.device().device_pk.as_slice());
                    if mine {
                        self.receipt(id, &from, read, emit)?;
                    } else {
                        // Сообщение отправило другое наше устройство: квитанцию — ему.
                        self.send_to_own(
                            &App::SyncReceipt {
                                conv: conv.id,
                                up_to: id,
                                read,
                                from: Some(from.clone()),
                            },
                            emit,
                        )?;
                    }
                }
            }
            App::Leave => self.remove_member(&conv, &group, &from, emit)?,
            App::Admins(list) => {
                storage::set_admins(&self.conn, conv.id, &list)?;
                emit(EventData::ConversationUpdated(conv.clone()));
            }
            App::Roster(names) => {
                // Имена — только для тех, кто уже в составе; пустые не трогаем.
                let mut all = storage::members(&self.conn, conv.id)?;
                for (aid, name) in names {
                    if let Some((_, known)) = all.iter_mut().find(|(a, _)| *a == aid)
                        && !name.is_empty()
                    {
                        *known = name;
                    }
                }
                storage::set_members(&self.conn, conv.id, &all)?;
            }
            App::Ping { n } => {
                // Из спула проверка соединения не имеет смысла (и соединения нет).
                if conn_id == 0 {
                    return Ok(());
                }
                // Расшифровал — значит, в группе. Ответ — первым: по нему звонивший
                // пометит соединение проверенным и станет раздавать окна файлов,
                // которые мы попросим здесь же (в verified).
                let pong = self.mls.encrypt(&group, &App::Pong { n })?;
                self.send(conn_id, Frame::Mls(pong))?;
                self.verified(conn_id, &conv, emit)?;
            }
            App::SyncKey(pass) => {
                self.sync_pass = Some(pass);
                self.sync_chunks.clear();
            }
            App::Pong { n } => {
                if conn_id == 0 {
                    return Ok(());
                }
                let conn = self.conns.get_mut(&conn_id).expect("проверили выше");
                if conn.ping == Some(n) {
                    conn.ping = None;
                    conn.ping_at = None;
                    self.verified(conn_id, &conv, emit)?;
                }
            }
            // --- Свои устройства: только из «группы аккаунта», только свои ---
            app if conv.kind == ConversationKind::Account
                && from == self.mls.aid
                && matches!(
                    app,
                    App::SyncSetting { .. }
                        | App::SyncRead { .. }
                        | App::SyncDelete { .. }
                        | App::SyncReceipt { .. }
                        | App::SyncDraft { .. }
                        | App::SyncFlag { .. }
                        | App::SyncState { .. }
                        | App::RevokeOwn { .. }
                        | App::SyncNeed { .. }
                        | App::SyncMessages { .. }
                ) =>
            {
                self.sync_apply(app, from_dev.as_deref(), conn_id, emit)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Изменение с другого своего устройства — применить у себя и не рассылать
    /// обратно (рассылает тот, кто менял).
    #[allow(clippy::too_many_lines)]
    fn sync_apply(
        &mut self,
        app: App,
        from_dev: Option<&[u8]>,
        conn_id: u64,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        match app {
            App::SyncSetting { key, value } => {
                storage::set_setting(&self.conn, &key, &value)?;
                emit(EventData::SettingsChanged(key, value));
            }
            App::SyncRead { conv, up_to } => {
                let c = storage::mark_read_up_to(&self.conn, conv, up_to)?;
                emit(EventData::ConversationUpdated(c));
            }
            App::SyncDelete { conv } => {
                if conv <= 1 {
                    return Ok(());
                }
                if let Some(g) = storage::conversation(&self.conn, conv)?
                    .filter(|g| g.kind.is_group() && g.is_secured())
                    && let Err(e) = self.leave_group(&g, emit)
                {
                    trace(format!("покинуть группу не вышло: {e}"));
                }
                for id in storage::messages_with_files(&self.conn, conv)? {
                    self.forget_file(id);
                }
                storage::delete_conversation(&self.conn, conv)?;
                emit(EventData::ConversationDeleted(conv));
            }
            App::SyncReceipt {
                conv,
                up_to,
                read,
                from,
            } => {
                if let Some(from) = from {
                    self.receipt(up_to, &from, read, emit)?;
                } else {
                    let touched = storage::mark_read_by_peer(&self.conn, conv, up_to)?;
                    for m in &touched {
                        if let Some(state) = m.state {
                            self.send_to_own(
                                &App::SyncState {
                                    conv,
                                    id: m.id,
                                    state: state as i64,
                                },
                                emit,
                            )?;
                        }
                    }
                    for m in touched {
                        emit(EventData::MessageUpdated(m));
                    }
                }
            }
            App::SyncDraft { conv, text } => {
                storage::set_draft(&self.conn, conv, text.as_deref())?;
                if let Some(c) = storage::conversation(&self.conn, conv)? {
                    emit(EventData::ConversationUpdated(c));
                }
            }
            App::SyncFlag { conv, flag, on } => {
                let Some(c) = storage::conversation(&self.conn, conv)? else {
                    return Ok(());
                };
                match flag {
                    0 => storage::set_chat_flag(&self.conn, "pinned", conv, on)?,
                    1 => storage::set_chat_flag(&self.conn, "muted", conv, on)?,
                    2 => {
                        storage::set_chat_flag(&self.conn, "blocked", conv, on)?;
                        if on && let Some(peer) = c.peer_aid.as_deref() {
                            for id in self.conns_of(peer) {
                                self.closed(id, emit);
                            }
                        }
                    }
                    _ => storage::set_trust(&self.conn, conv, Trust::Confirmed)?,
                }
                emit(EventData::ConversationUpdated(
                    storage::conversation(&self.conn, conv)?.unwrap_or(c),
                ));
            }
            App::SyncState { conv, id, state } => {
                let Some(state) = OutboxState::from_i64(state) else {
                    return Ok(());
                };
                let Some(dev) = from_dev else {
                    return Ok(());
                };
                for m in storage::mirror_state(&self.conn, conv, dev, id, state)? {
                    emit(EventData::MessageUpdated(m));
                }
            }
            App::RevokeOwn { target, by } => {
                if by == self.mls.device().device_pk {
                    self.revoke_own_device(&target, emit)?;
                }
            }
            // Своё устройство спрашивает, что было после его меток: отвечаем
            // сообщениями новее (по чатам), не более пакета на чат.
            App::SyncNeed { marks } => {
                let Some(to) = from_dev.map(|d| d.to_vec()) else {
                    return Ok(());
                };
                let me = self.mls.device().device_pk.clone();
                for (conv, at) in marks {
                    if let Ok(items) = storage::messages_after(&self.conn, conv, at, &me)
                        && !items.is_empty()
                    {
                        self.send_to_own(
                            &App::SyncMessages {
                                to: to.clone(),
                                conv,
                                items,
                            },
                            emit,
                        )?;
                    }
                }
            }
            App::SyncMessages { to, conv, items } => {
                if to != self.mls.device().device_pk {
                    return Ok(());
                }
                let full = items.len() >= storage::CATCH_UP;
                for item in items {
                    let attachment = item
                        .attachment
                        .as_deref()
                        .map(serde_json::from_str::<Attachment>)
                        .transpose()
                        .map_err(|e| Error::Invalid(format!("вложение: {e}")))?;
                    let received = storage::insert_incoming(
                        &self.conn,
                        conv,
                        &item.sender,
                        item.at,
                        &item.text,
                        item.remote_id,
                        item.edited,
                        item.forwarded_from.as_deref(),
                        attachment.as_ref(),
                        item.sender_aid.as_deref(),
                        item.sender_device.as_deref(),
                    )?;
                    let id = match received {
                        storage::Received::Added(m) => {
                            emit(EventData::MessageAdded(m.clone()));
                            Some(m.id)
                        }
                        storage::Received::Edited(m) => {
                            emit(EventData::MessageUpdated(m));
                            None
                        }
                        storage::Received::Duplicate => None,
                    };
                    if let (Some(id), Some((key, nonce, sha256, len))) = (id, item.file) {
                        storage::insert_file(&self.conn, id, &key, &nonce, &sha256, len, 0)?;
                    }
                    if let Some(id) = id
                        && let Some(m) = storage::message(&self.conn, id)?
                    {
                        emit(EventData::MessageUpdated(m));
                    }
                    if let Some(id) = id {
                        for (emoji, aid) in &item.reactions {
                            if let Some(m) =
                                storage::set_reaction(&self.conn, id, aid, Some(emoji))?
                            {
                                emit(EventData::MessageUpdated(m));
                            }
                        }
                    }
                }
                if let Some(c) = storage::conversation(&self.conn, conv)? {
                    emit(EventData::ConversationUpdated(c.clone()));
                    // Вложения — с соединения того своего устройства, что прислало пакет.
                    if self.conns.contains_key(&conn_id) {
                        self.pull_files(&c, conn_id, None)?;
                    }
                }
                if full {
                    self.send_to_own(
                        &App::SyncNeed {
                            marks: self.marks()?,
                        },
                        emit,
                    )?;
                }
            }
            _ => unreachable!("только синхронизирующие"),
        }
        Ok(())
    }

    /// Метки «что было после»: время последнего сообщения каждого чата.
    fn marks(&self) -> Result<Vec<(i64, i64)>> {
        storage::conversations(&self.conn)?
            .into_iter()
            .chain(storage::account_conversation(&self.conn)?)
            .map(|c| Ok((c.id, storage::last_message_at(&self.conn, c.id)?)))
            .collect()
    }

    /// Кадр MLS не разобрался. Публичный кадр — коммит: если он из эпохи
    /// старше нашей, отправитель отстал (сам перезайдёт); если из нашей —
    /// одновременно два коммита на одну эпоху, раскол: перезаходит устройство с
    /// большим ключом из пары «наш последний коммит — этот»; если из эпохи
    /// новее нашей (любой кадр) — отстали мы. Перезаход: `GroupRejoin` члену
    /// группы по проверенному соединению — он убирает наш лист и добавляет
    /// заново (`rejoin_leaf`), мы принимаем Welcome.
    fn fork_check(&mut self, wire: &[u8], emit: &mut impl FnMut(EventData)) {
        let Ok(Some((group, epoch, pk))) = self.mls.suspect(wire) else {
            return;
        };
        let Ok(ours) = self.mls.epoch(&group) else {
            return;
        };
        let target = fork_target(ours, epoch, pk, self.last_commit.get(&group));
        let Some(target) = target else {
            return;
        };
        if self
            .rejoin_at
            .get(&group)
            .is_some_and(|t| t.elapsed() < Duration::from_secs(10))
        {
            return;
        }
        self.rejoin_at.insert(group.clone(), Instant::now());
        trace(format!(
            "группа {}: раскол (эпоха кадра {epoch}, наша {ours}) — перезаходим",
            crate::identity::short_id(group.as_slice())
        ));
        if let Err(e) = self.try_rejoin(&group, Some(target), emit) {
            trace(format!("перезаход отложен: {e}"));
        }
    }

    /// Тестовая инъекция: попросить перезаход в группу (как после раскола).
    fn rejoin_requested(&mut self, emit: &mut impl FnMut(EventData)) {
        let Some(g) = self.knobs.take_rejoin() else {
            return;
        };
        if let Some(conv) = storage::conversation_by_group(&self.conn, &g)
            .ok()
            .flatten()
        {
            let group = GroupId::from_slice(conv.group_id.as_deref().unwrap_or_default());
            let r = self.try_rejoin(&group, None, emit);
            trace(format!("перезаход по инъекции: {r:?}"));
        }
    }

    /// Перезайти в группу: `GroupRejoin` устройству `target` (или любому члену
    /// с проверенным соединением); нет соединения — открыть через релей и
    /// повторить после проверки (`verified`).
    fn try_rejoin(
        &mut self,
        group: &GroupId,
        target: Option<Vec<u8>>,
        _emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        let Some(conv) = storage::conversation_by_group(&self.conn, group.as_slice())? else {
            return Ok(());
        };
        let candidates: Vec<(Vec<u8>, Option<Vec<u8>>)> = match &target {
            Some(pk) => vec![(self.owner_of_device(pk, &conv)?, Some(pk.clone()))],
            None => {
                let mut v: Vec<Vec<u8>> = storage::members(&self.conn, conv.id)?
                    .into_iter()
                    .map(|(a, _)| a)
                    .collect();
                if let Some(peer) = &conv.peer_aid {
                    v.push(peer.clone());
                }
                v.push(self.mls.aid.clone());
                v.into_iter().map(|a| (a, None)).collect()
            }
        };
        for (aid, pk) in candidates {
            let conn = self.conns_of(&aid).into_iter().find(|c| {
                self.conns[c].verified
                    && pk
                        .as_ref()
                        .is_none_or(|p| self.conns[c].device.as_deref() == Some(p))
            });
            if let Some(conn) = conn {
                self.send(
                    conn,
                    Frame::GroupRejoin {
                        group: group.as_slice().to_vec(),
                    },
                )?;
                self.rejoin_waiting.remove(group);
                return Ok(());
            }
            if let Some(pk) = pk.as_deref()
                && self.relay.is_some()
            {
                self.relay_open(&aid, Some(pk))?;
            }
        }
        self.rejoin_waiting.insert(group.clone());
        Ok(())
    }

    /// Чьё устройство с таким ключом: знакомого (диалог) или наше.
    fn owner_of_device(&self, pk: &[u8], conv: &Conversation) -> Result<Vec<u8>> {
        if conv.peer_aid.as_deref().is_some_and(|p| {
            self.conns_of(p)
                .iter()
                .any(|c| self.conns[c].device.as_deref() == Some(pk))
        }) {
            return Ok(conv.peer_aid.clone().unwrap_or_default());
        }
        Ok(self.mls.aid.clone())
    }

    /// Участник группы (проверенное соединение) сообщил, что его группа
    /// разошлась: убираем его лист (коммит остальным) и добавляем заново —
    /// свежий KeyPackage спросим через очередь, как новому устройству.
    fn rejoin_leaf(
        &mut self,
        conn_id: u64,
        group: GroupId,
        pk: Vec<u8>,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        let Some(conv) = storage::conversation_by_group(&self.conn, group.as_slice())? else {
            return Ok(());
        };
        if !self.mls.leaf_devices(&group)?.iter().any(|(_, p)| p == &pk)
            || self
                .device_adds
                .iter()
                .any(|(c, g)| *c == conn_id && *g == conv.id)
        {
            return Ok(());
        }
        emit(EventData::Notice(format!(
            "Группа «{}»: устройство {} перезаходит после раскола",
            conv.title,
            crate::identity::short_id(&pk)
        )));
        let commit = self.mls.remove_device(&group, &pk)?;
        if conv.kind.is_group() {
            storage::add_commit(&self.conn, conv.id, &commit)?;
            self.sync_members(&conv, &group)?;
        }
        self.own_group(&group, &conv);
        if conv.kind.is_group() {
            self.forward(&conv, &commit, Some(conn_id), emit);
        } else if let Some(peer) = conv
            .peer_aid
            .as_deref()
            .filter(|p| *p != self.mls.aid.as_slice())
        {
            for c in self.conns_of(peer) {
                if self.send(c, Frame::Mls(commit.clone())).is_err() {
                    self.closed(c, emit);
                }
            }
        }
        for c in self.conns_of(&self.mls.aid) {
            if c != conn_id && self.send(c, Frame::Mls(commit.clone())).is_err() {
                self.closed(c, emit);
            }
        }
        self.device_adds.push((conn_id, conv.id));
        self.run_device_adds(emit);
        Ok(())
    }

    /// Кадр от соединения `conn_id`. Ошибка обработки — соединение закрывается:
    /// дальше по нему всё равно договариваться не о чем.
    fn frame(
        &mut self,
        conn_id: u64,
        frame: Frame,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        if let Some(conn) = self.conns.get_mut(&conn_id) {
            conn.last = Instant::now();
        }
        let result = self.frame_inner(conn_id, frame, emit);
        if let Err(e) = &result {
            trace(format!("соединение {conn_id}: кадр не обработан: {e}"));
            self.closed(conn_id, emit);
        }
        result
    }

    fn frame_inner(
        &mut self,
        conn_id: u64,
        frame: Frame,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        if !self.conns.contains_key(&conn_id) {
            return Err(Error::Net("кадр из закрытого соединения".into()));
        }
        if self.conns[&conn_id].superseded {
            return Ok(());
        }
        let handshake = matches!(
            frame,
            Frame::Hello { .. } | Frame::HelloAck { .. } | Frame::Challenge { .. }
        );
        let ready = self.conns[&conn_id].ready;
        if !handshake && !ready {
            return Err(Error::Net("кадр без рукопожатия".into()));
        }
        if ready && matches!(frame, Frame::HelloAck { .. } | Frame::Challenge { .. }) {
            return Err(Error::Net("повторное рукопожатие".into()));
        }
        let (kind, fresh) = match &frame {
            Frame::Hello { fresh, .. } => ("frame:Hello", format!(" (fresh = {fresh})")),
            Frame::HelloAck { .. } => ("frame:HelloAck", String::new()),
            Frame::Challenge { .. } => ("frame:Challenge", String::new()),
            Frame::KeyPackage { .. } => ("frame:KeyPackage", String::new()),
            Frame::Resumed { .. } => ("frame:Resumed", String::new()),
            Frame::Welcome(_) => ("frame:Welcome", String::new()),
            Frame::Mls(_) => ("frame:Mls", String::new()),
            Frame::Media { .. } => ("frame:Media", String::new()),
            Frame::FileAsk { offset, .. } => ("frame:FileAsk", format!(" (offset = {offset})")),
            Frame::FileData {
                id: _,
                offset,
                data,
            } => (
                "frame:FileData",
                format!(" (offset = {offset}, {} Б)", data.len()),
            ),
            Frame::Typing => ("frame:Typing", String::new()),
            Frame::Read { up_to, .. } => ("frame:Read", format!(" (до {up_to})")),
            Frame::GroupTyping { .. } => ("frame:GroupTyping", String::new()),
            Frame::GroupRemoved { .. } => ("frame:GroupRemoved", String::new()),
            Frame::GroupKeyPackageAsk => ("frame:GroupKeyPackageAsk", String::new()),
            Frame::GroupKeyPackage { .. } => ("frame:GroupKeyPackage", String::new()),
            Frame::GroupWelcome { name, .. } => ("frame:GroupWelcome", format!(" («{name}»)")),
            Frame::SyncWelcome { title, .. } => ("frame:SyncWelcome", format!(" («{title}»)")),
            Frame::SyncBackup { data, last } => (
                "frame:SyncBackup",
                format!(
                    " ({} Б{})",
                    data.len(),
                    if *last { ", последний" } else { "" }
                ),
            ),
            Frame::PairRequest { name, .. } => ("frame:PairRequest", format!(" («{name}»)")),
            Frame::PairAccept { .. } => ("frame:PairAccept", String::new()),
            Frame::PairDeny => ("frame:PairDeny", String::new()),
            Frame::GroupRejoin { .. } => ("frame:GroupRejoin", String::new()),
        };
        self.t(format!(
            "соединение {conn_id}: кадр {}{fresh}",
            kind.trim_start_matches("frame:")
        ));
        self.knobs.wait_held(kind);
        match frame {
            Frame::Hello {
                signed,
                root,
                name,
                port,
                fresh,
            } => {
                let hello = decode_hello(&signed)?;
                if self.conns[&conn_id].ready {
                    // Проверенный собеседник потерял базу и просит свежий KeyPackage.
                    return self.fresh_key_package(conn_id, &hello, &root, &name);
                }
                let credential = self.check_hello(&hello, &root)?;
                let aid = hello.aid.clone();
                let (mine, my_root) = (self.my_hello()?, self.mls.root().to_vec());
                let challenge = self.challenge_sig(&hello, &mine)?;
                self.send(
                    conn_id,
                    Frame::HelloAck {
                        signed: mine.encode_to_vec(),
                        root: my_root,
                        name: self.name(),
                        port: self.port,
                        challenge,
                    },
                )?;
                let conn = self.conns.get_mut(&conn_id).expect("проверили выше");
                conn.pending = Some(Pending {
                    mine,
                    theirs: Some(hello),
                    peer: Some(HelloPeer {
                        aid,
                        name: storage::clean_name(&name),
                        root,
                        credential,
                    }),
                    port,
                    fresh,
                });
            }
            Frame::Challenge { signature } => {
                let pending = self
                    .conns
                    .get(&conn_id)
                    .and_then(|c| c.pending.clone())
                    .ok_or_else(|| Error::Net("вызов без приветствия".into()))?;
                let (theirs, peer) = (
                    pending.theirs.as_ref().expect("у ответчика есть оба"),
                    pending.peer.as_ref().expect("у ответчика есть оба"),
                );
                let device_pk: [u8; 32] = peer
                    .credential
                    .device_pk
                    .clone()
                    .try_into()
                    .map_err(|_| keys_reject("ключ устройства не 32 байта"))?;
                nodus_protocol::verify_challenge(&signature, theirs, &pending.mine, &device_pk)
                    .map_err(|e| keys_reject(&format!("подпись вызова: {e}")))?;
                trace(format!("соединение {conn_id}: рукопожатие завершено"));
                self.responder_ready(conn_id, pending, emit)?;
            }
            Frame::HelloAck {
                signed,
                root,
                name,
                port,
                challenge,
            } => {
                let pending = self
                    .conns
                    .get(&conn_id)
                    .and_then(|c| c.pending.clone())
                    .ok_or_else(|| Error::Net("ответ без приветствия".into()))?;
                let theirs = decode_hello(&signed)?;
                let credential = self.check_hello(&theirs, &root)?;
                let device_pk: [u8; 32] = credential
                    .device_pk
                    .clone()
                    .try_into()
                    .map_err(|_| keys_reject("ключ устройства не 32 байта"))?;
                nodus_protocol::verify_challenge(&challenge, &pending.mine, &theirs, &device_pk)
                    .map_err(|e| keys_reject(&format!("подпись вызова: {e}")))?;
                let signature = self.challenge_sig(&pending.mine, &theirs)?;
                self.send(conn_id, Frame::Challenge { signature })?;
                let remote = self.conns[&conn_id].remote.clone();
                let conn = self.conns.get_mut(&conn_id).expect("проверили выше");
                conn.ready = true;
                conn.pending = None;
                conn.device = Some(credential.device_pk.clone());
                conn.call_back =
                    (port > 0 && remote != "релей").then(|| format!("{remote}:{port}"));
                // Как у ответчика: кто нам ответил — пригодится для Welcome и
                // «добавьте меня» (новое устройство знакомого).
                conn.hello = Some(HelloPeer {
                    aid: theirs.aid.clone(),
                    name,
                    root,
                    credential,
                });
                trace(format!("соединение {conn_id}: рукопожатие завершено"));
                // Привязка: старое устройство ответило — просим доступ.
                if let Some(p) = self
                    .pairing_new
                    .as_ref()
                    .filter(|p| theirs.aid.as_slice() == p.target)
                {
                    let (npk, name) = (p.npk.to_vec(), storage::clean_name(&self.name()));
                    self.conns
                        .get_mut(&conn_id)
                        .expect("проверили выше")
                        .pairing = true;
                    self.send(conn_id, Frame::PairRequest { epk: npk, name })?;
                }
                // Позвонили своему устройству: мы — новое, просим добавить наш лист.
                if theirs.aid == self.mls.aid {
                    let call_back = self.conns[&conn_id].call_back.clone();
                    self.send_key_package(
                        conn_id,
                        self.mls.aid.clone(),
                        storage::clean_name(&self.name()),
                        self.mls.root().to_vec(),
                        self.mls.device().clone(),
                        call_back,
                        false,
                    )?;
                }
            }
            Frame::KeyPackage {
                aid,
                name,
                kp,
                root,
                credential,
            } => {
                // Привязка: старое устройство ответило как незнакомцу — нас
                // интересует только решение о доступе.
                if self.conns[&conn_id].pairing {
                    return Ok(());
                }
                let name = storage::clean_name(&name);
                let address = self.conns[&conn_id]
                    .dialed
                    .clone()
                    .filter(|a| !a.starts_with("релей:"));
                // Звонившему AID и ключи собеседника говорит сам этот кадр.
                let credential = self.check_peer(&aid, &root, &credential)?;
                self.set_device(conn_id, &credential.device_pk);
                if aid == self.mls.aid {
                    return self.add_sibling(conn_id, name, kp, credential, emit);
                }
                // Новое устройство знакомого (другой device_id, тот же корень):
                // лист — в существующую группу диалога, а не новый диалог.
                if let Some(old) = storage::conversation_by_aid(&self.conn, &aid)?
                    && old.is_secured()
                    && old.peer_device.as_deref() != Some(credential.device_id.as_slice())
                    && !storage::device_known(&self.conn, old.id, &credential.device_id)?
                {
                    return self.add_device(conn_id, old, kp, credential, address, emit);
                }
                let (group, peer, welcome) = self.mls.create_group(&kp, &credential)?;
                // Одновременный звонок обоих: у каждой стороны своя группа, а Welcome
                // собеседника мы, возможно, уже приняли по другому соединению. Побеждает
                // меньший id — он сравнивает те же два.
                if let Some(old) = storage::conversation_by_aid(&self.conn, &peer)?
                    && old.is_secured()
                    && old.group_id.as_deref() != Some(group.as_slice())
                    && self.rival(conn_id, &peer, Some(&credential.device_pk))
                    && group.as_slice() >= old.group_id.as_deref().unwrap_or_default()
                {
                    trace("двое позвонили друг другу: их группа меньше — работаем по ней");
                    self.mls.forget(&group)?;
                    self.bind(conn_id, &old);
                    self.keep_one(conn_id, &peer, Some(&credential.device_pk));
                    return self.challenge(conn_id, &old);
                }
                let tx = self.conn.unchecked_transaction()?;
                let conv = storage::upsert_conversation(
                    &tx,
                    &name,
                    &peer,
                    &root,
                    &credential.device_id,
                    group.as_slice(),
                    address.as_deref(),
                    true,
                )?;
                tx.commit()?;
                self.hit("handshake:group");
                self.send(conn_id, Frame::Welcome(welcome))?;
                self.own_group(&group, &conv);
                self.bind(conn_id, &conv);
                self.note_device(&conv, &credential, emit);
                emit(EventData::ConversationUpdated(conv.clone()));
                self.challenge(conn_id, &conv)?;
                // Другое соединение с ним не трогаем: по нему может идти Welcome
                // с его группой — его разберёт обработчик Welcome (и решит,
                // чья группа меньше).
            }
            Frame::Welcome(wire) => {
                let hello = self
                    .conns
                    .get(&conn_id)
                    .and_then(|c| c.hello.clone())
                    .ok_or_else(|| Error::Net("Welcome без приветствия".into()))?;
                let address = self.conns[&conn_id].call_back.clone();
                let incoming = MlsMessageIn::tls_deserialize(&mut &wire[..])
                    .map_err(|e| Error::Net(format!("чужой Welcome: {e}")))?;
                let MlsMessageBodyIn::Welcome(welcome) = incoming.extract() else {
                    return Err(Error::Net("ожидался Welcome".into()));
                };
                let duel = self.conns.get(&conn_id).map(|c| c.duel).unwrap_or(false);
                let tx = self.conn.unchecked_transaction()?;
                let group = self.mls.join(&welcome, &hello.credential)?;
                let peer = self.mls.peer_of(&group)?;
                if peer != hello.aid {
                    return Err(Error::Net("Welcome от другого собеседника".into()));
                }
                // Одновременный звонок обоих: своя группа уже есть с другого
                // соединения. Побеждает меньший id — он сравнивает те же два.
                if duel
                    && let Some(old) = storage::conversation_by_aid(&self.conn, &peer)?
                    && old.is_secured()
                    && old.group_id.as_deref() != Some(group.as_slice())
                    && self.rival(conn_id, &peer, Some(&hello.credential.device_pk))
                    && group.as_slice() >= old.group_id.as_deref().unwrap_or_default()
                {
                    // KeyPackage израсходован, повтор этого Welcome ничего не даст.
                    tx.commit()?;
                    trace("двое позвонили друг другу: наша группа меньше — этот Welcome не нужен");
                    self.mls.forget(&group)?;
                    self.supersede(conn_id);
                    return Ok(());
                }
                let conv = storage::upsert_conversation(
                    &tx,
                    &hello.name,
                    &peer,
                    &hello.root,
                    &hello.credential.device_id,
                    group.as_slice(),
                    address.as_deref(),
                    // Незнакомец позвонил сам: ждёт принятия в «Запросах».
                    false,
                )?;
                tx.commit()?;
                self.hit("handshake:joined");
                self.note_device(&conv, &hello.credential, emit);
                self.membership_changed(&conv, &group, emit)?;
                self.own_group(&group, &conv);
                self.bind(conn_id, &conv);
                emit(EventData::ConversationUpdated(conv.clone()));
                // Нас знает тот, кто позвонил; ждём его Ping. Проигравшее
                // соединение закрывает та сторона, что его создала.
            }
            Frame::Resumed { aid } => {
                // Адрес собеседника — только с прямого звонка: «релей:…» — пометка
                // канала, адресом она не становится (иначе прямой пробник не найдёт адрес).
                let address = self.conns[&conn_id]
                    .dialed
                    .clone()
                    .filter(|a| !a.starts_with("релей:"));
                let hello = self.conns[&conn_id].hello.clone();
                match storage::conversation_by_aid(&self.conn, &aid)? {
                    Some(mut conv) => {
                        if let Some(hello) = &hello {
                            self.set_device(conn_id, &hello.credential.device_pk);
                        }
                        if let Some(address) =
                            address.filter(|a| conv.address.as_deref() != Some(a.as_str()))
                        {
                            storage::set_conversation_address(&self.conn, conv.id, &address)?;
                            conv.address = Some(address);
                            emit(EventData::ConversationUpdated(conv.clone()));
                        }
                        if conv.is_secured() {
                            self.bind(conn_id, &conv);
                            if let Some(hello) = &hello {
                                self.note_device(&conv, &hello.credential, emit);
                            }
                            self.challenge(conn_id, &conv)?;
                        } else {
                            // Нас помнят, а группы у нас нет: мы — новое устройство
                            // аккаунта. Просим добавить наш лист (свежий KeyPackage).
                            let call_back = self.conns[&conn_id].call_back.clone();
                            let HelloPeer {
                                aid,
                                name,
                                root,
                                credential,
                            } = hello
                                .ok_or_else(|| Error::Net("Resumed без приветствия".into()))?;
                            self.send_key_package(
                                conn_id, aid, name, root, credential, call_back, true,
                            )?;
                        }
                    }
                    // Собеседник нас помнит, а мы его — нет (потеряли базу): просим новый KeyPackage.
                    None if !self.conns[&conn_id].fresh_asked => {
                        self.conns
                            .get_mut(&conn_id)
                            .expect("проверили выше")
                            .fresh_asked = true;
                        let (hello, _) = self.hello_frame(true)?;
                        self.send(conn_id, hello)?;
                    }
                    None => return Err(Error::Net("собеседник не найден по адресу".into())),
                }
            }
            Frame::Mls(wire) => return self.frame_mls(wire, conn_id, emit),
            // Проверенное соединение: свежий KeyPackage для состава группы.
            Frame::GroupKeyPackageAsk => {
                if self.conv_of(conn_id)?.is_some() || self.conns[&conn_id].verified {
                    let (kp, credential) = (self.mls.key_package()?, self.mls.credential_bytes());
                    self.send(conn_id, Frame::GroupKeyPackage { kp, credential })?;
                }
            }
            Frame::GroupKeyPackage { kp, credential } => {
                // Сначала — устройство, ждущее входа в общую группу.
                if let Some(i) = self.device_adds.iter().position(|(c, _)| *c == conn_id) {
                    let (_, g) = self.device_adds.remove(i);
                    let r = self.finish_device_add(conn_id, g, &kp, &credential, emit);
                    if let Err(e) = r {
                        trace(format!("устройство не добавлено в группу: {e}"));
                    }
                    self.run_device_adds(emit);
                    // Новое своё устройство вошло везде — отдаём копию базы.
                    if self.backup_pending.contains(&conn_id)
                        && !self.device_adds.iter().any(|(c, _)| *c == conn_id)
                    {
                        self.backup_pending.remove(&conn_id);
                        if let Err(e) = self.send_backup(conn_id, emit) {
                            emit(EventData::Failed(format!("Копия не отправлена: {e}")));
                        }
                    }
                    return Ok(());
                }
                let Some(aid) = self.conv_of(conn_id)?.and_then(|c| c.peer_aid) else {
                    return Ok(());
                };
                let Some(mut p) = self.pending_group.take() else {
                    return Ok(());
                };
                if p.members.iter().any(|(_, a)| a == &aid) && p.kps.iter().all(|(a, ..)| a != &aid)
                {
                    p.kps.push((aid, kp, credential));
                }
                if p.kps.len() == p.members.len() {
                    if let Err(e) = self.finish_group(p, emit) {
                        self.deferred_adds
                            .retain(|(g, ..)| *g != GROUP_BEING_CREATED);
                        emit(EventData::Failed(format!("Группа не собралась: {e}")));
                    }
                } else {
                    self.pending_group = Some(p);
                }
            }
            // Нас добавили в группу. Позвавший — собеседник этого соединения;
            // его лист в группе обязан быть подписан его ключом устройства.
            Frame::GroupWelcome {
                group: _,
                name,
                welcome: welcome_wire,
                mut members,
                credential,
            } => {
                let Some(dm) = self.conv_of(conn_id)? else {
                    return Ok(());
                };
                let peer = dm
                    .peer_aid
                    .clone()
                    .ok_or_else(|| Error::Net("корневой ключ позвавшего неизвестен".into()))?;
                let root = dm
                    .peer_root
                    .clone()
                    .ok_or_else(|| Error::Net("корневой ключ позвавшего неизвестен".into()))?;
                let credential = self.check_peer(&peer, &root, &credential)?;
                let incoming = MlsMessageIn::tls_deserialize(&mut &welcome_wire[..])
                    .map_err(|e| Error::Net(format!("чужой Welcome: {e}")))?;
                let MlsMessageBodyIn::Welcome(welcome) = incoming.extract() else {
                    return Err(Error::Net("ожидался Welcome".into()));
                };
                let group = self.mls.join(&welcome, &credential)?;
                let roster = self.mls.aids(&group)?;
                if !roster.iter().any(|a| a == &peer) {
                    self.mls.forget(&group)?;
                    return Err(Error::Net("в группе нет позвавшего".into()));
                }
                members.push((self.mls.aid.clone(), self.name()));
                // Участники MLS, которых позвавший не назвал, — без имени.
                for a in &roster {
                    if !members.iter().any(|(x, _)| x == a) {
                        members.push((a.clone(), String::new()));
                    }
                }
                let name = storage::clean_name(&name);
                let conv = storage::create_group(
                    &self.conn,
                    &name,
                    group.as_slice(),
                    &members,
                    self.now(),
                )?;
                self.hit("handshake:group");
                self.own_group(&group, &conv);
                emit(EventData::ConversationUpdated(conv));
            }
            // Просьба прислать окно нашего файла и само окно — без MLS: ключ уже внутри.
            Frame::FileAsk { id, offset } => self.file_window_out(conn_id, id, offset)?,
            Frame::FileData { id, offset, data } => {
                self.file_window(conn_id, id, offset, &data, emit)?
            }
            // «Печатает…» и «прочитано»: служебные кадры, только от проверенного соединения.
            Frame::Typing => {
                if let Some(conv) = self.conv_of(conn_id)? {
                    emit(EventData::Typing {
                        conversation_id: conv.id,
                    });
                }
            }
            Frame::Read { device, up_to } => {
                if let Some(conv) = self.conv_of(conn_id)? {
                    let mine = device
                        .as_deref()
                        .is_none_or(|d| d == self.mls.device().device_pk.as_slice());
                    if !mine {
                        // Прочитано сообщение нашего другого устройства: квитанция — ему.
                        self.send_to_own(
                            &App::SyncReceipt {
                                conv: conv.id,
                                up_to,
                                read: true,
                                from: None,
                            },
                            emit,
                        )?;
                        return Ok(());
                    }
                    for m in storage::mark_read_by_peer(&self.conn, conv.id, up_to)? {
                        if let Some(state) = m.state {
                            self.send_to_own(
                                &App::SyncState {
                                    conv: conv.id,
                                    id: m.id,
                                    state: state as i64,
                                },
                                emit,
                            )?;
                        }
                        emit(EventData::MessageUpdated(m));
                    }
                }
            }
            Frame::PairRequest { epk, name } => {
                // Новое устройство по нашей ссылке: показываем пользователю.
                let Some(_p) = self.pairing.clone() else {
                    self.send(conn_id, Frame::PairDeny)?;
                    self.closed(conn_id, emit);
                    return Ok(());
                };
                let device = self.conns[&conn_id]
                    .device
                    .clone()
                    .ok_or_else(|| Error::Net("ключ устройства неизвестен".into()))?;
                self.pair_request = Some((conn_id, epk.clone(), name.clone()));
                if let Some(c) = self.conns.get_mut(&conn_id) {
                    c.pairing = true;
                }
                emit(EventData::PairRequest {
                    conn_id,
                    name: storage::clean_name(&name),
                    device: crate::identity::short_id(&device),
                });
            }
            Frame::PairAccept { epk, sealed } => {
                let Some(p) = self
                    .pairing_new
                    .as_ref()
                    .filter(|_| self.conns[&conn_id].pairing)
                else {
                    self.closed(conn_id, emit);
                    return Ok(());
                };
                let epk: [u8; 32] = epk
                    .as_slice()
                    .try_into()
                    .map_err(|_| keys_reject("одноразочный ключ не 32 байта"))?;
                // Ответил именно тот одноразовый ключ, что был в ссылке (иначе
                // подменят корень своим).
                if epk != p.epk_theirs {
                    self.closed(conn_id, emit);
                    return Ok(());
                }
                let key = crate::identity::pair_key(&p.nsk, &p.npk, &epk, &p.target);
                let plain = crate::identity::unseal(
                    &key,
                    &crate::identity::pair_nonce(&p.npk, &epk),
                    &sealed,
                )?;
                let root: [u8; 32] = plain
                    .as_slice()
                    .try_into()
                    .map_err(|_| Error::Net("корень не 32 байта".into()))?;
                if nodus_protocol::aid(
                    &ed25519_dalek::SigningKey::from_bytes(&root)
                        .verifying_key()
                        .to_bytes(),
                ) != p.target
                {
                    return Err(Error::Net("корень не того аккаунта".into()));
                }
                let me = p.target;
                // Этот профиль — устройство аккаунта: тот же ключ устройства,
                // новый корень; настройка привязки и чужие строки — прочь.
                crate::identity::Identity::adopt_root(&self.conn, &root)?;
                self.mls = Mls::new(self.conn.clone())?;
                for k in ["pair.target", "pair.epk"] {
                    storage::delete_setting(&self.conn, k)?;
                }
                self.pairing_new = None;
                self.rejoin_at.clear();
                self.closed(conn_id, emit);
                // Релей знает нас под старым (временным) AID — регистрируемся заново.
                self.drop_relay();
                self.relay_connect();
                emit(EventData::Notice(format!(
                    "Устройство привязано: аккаунт {}",
                    crate::identity::short_id(&me)
                )));
                if let Some(c) = storage::account_conversation(&self.conn)? {
                    emit(EventData::ConversationUpdated(c));
                }
            }
            Frame::PairDeny => {
                if self.pairing_new.is_some() {
                    for k in ["pair.target", "pair.epk"] {
                        storage::delete_setting(&self.conn, k)?;
                    }
                    self.pairing_new = None;
                    emit(EventData::Notice(
                        "Привязка отклонена на старом устройстве".into(),
                    ));
                }
                self.closed(conn_id, emit);
                return Ok(());
            }
            Frame::GroupRejoin { group } => {
                // Только участник группы по проверенному соединению.
                let Some(device) = self
                    .conns
                    .get(&conn_id)
                    .filter(|c| c.verified)
                    .and_then(|c| c.device.clone())
                else {
                    return Err(Error::Net("перезаход без проверенного соединения".into()));
                };
                let group = GroupId::from_slice(&group);
                if !self
                    .mls
                    .leaf_devices(&group)?
                    .iter()
                    .any(|(_, pk)| pk == &device)
                {
                    return Err(Error::Net("перезаход не от участника группы".into()));
                }
                self.rejoin_leaf(conn_id, group, device, emit)?;
            }
            Frame::GroupRemoved { group } => {
                let sender = self
                    .conns
                    .get(&conn_id)
                    .filter(|c| c.verified)
                    .and_then(|c| c.peer.clone());
                let Some(conv) = storage::conversation_by_group(&self.conn, &group)? else {
                    return Ok(());
                };
                // В группе — участник, в диалоге — сам собеседник (отзыв устройства).
                let from_member = match conv.kind {
                    ConversationKind::Group => sender.as_ref().is_some_and(|s| {
                        storage::members(&self.conn, conv.id)
                            .map(|m| m.iter().any(|(a, _)| a == s))
                            .unwrap_or(false)
                    }),
                    // Из «группы аккаунта» — только своё устройство.
                    ConversationKind::Account => sender.as_ref() == Some(&self.mls.aid),
                    // Из диалога — собеседник или своё другое устройство.
                    _ => {
                        sender.as_ref() == conv.peer_aid.as_ref()
                            || sender.as_ref() == Some(&self.mls.aid)
                    }
                };
                if !from_member {
                    return Err(Error::Net("исключение не от участника группы".into()));
                }
                self.mls.forget(&GroupId::from_slice(&group))?;
                emit(EventData::Notice(match conv.kind {
                    ConversationKind::Group => format!("Вас исключили из группы «{}»", conv.title),
                    ConversationKind::Account => {
                        "Это устройство отозвано: аккаунт больше не синхронизируется с ним"
                            .to_string()
                    }
                    _ => format!("Это устройство удалено из диалога с «{}»", conv.title),
                }));
            }
            Frame::SyncWelcome {
                conv,
                kind,
                title,
                welcome: welcome_wire,
                peer,
                devices,
                members,
                admins,
                credential,
                ..
            } => self.sync_welcome(
                conn_id,
                conv,
                kind,
                &title,
                &welcome_wire,
                peer,
                devices,
                members,
                admins,
                &credential,
                emit,
            )?,
            Frame::SyncBackup { data, last } => {
                self.sync_chunks.extend(data);
                if last {
                    let pass = self
                        .sync_pass
                        .take()
                        .ok_or_else(|| Error::Net("копия без пароля".into()))?;
                    let r = self.apply_backup(&pass);
                    self.sync_chunks.clear();
                    r?;
                    self.hit("sync:restored");
                    emit(EventData::Notice(
                        "Данные перенесены с другого устройства".into(),
                    ));
                    for c in storage::conversations(&self.conn)? {
                        emit(EventData::ConversationUpdated(c));
                    }
                }
            }
            Frame::Media { call, seq, data } => {
                if let Some(peer) = self.conns[&conn_id].peer.clone() {
                    self.call_frame(call, seq, data, &peer, emit);
                }
            }
            Frame::GroupTyping { group } => {
                // «Печатает…» в группе: от участника по его проверенному соединению.
                let sender = self
                    .conns
                    .get(&conn_id)
                    .filter(|c| c.verified)
                    .and_then(|c| c.peer.clone());
                if let (Some(sender), Some(conv)) =
                    (sender, storage::conversation_by_group(&self.conn, &group)?)
                    && storage::members(&self.conn, conv.id)?
                        .iter()
                        .any(|(aid, _)| *aid == sender)
                {
                    emit(EventData::Typing {
                        conversation_id: conv.id,
                    });
                }
            }
        }
        Ok(())
    }

    /// Собеседник просит окно нашего файла: только свой файл этого чата и только
    /// проверенному соединению. Одноразовый ключ он уже получил внутри MLS.
    /// ponytail: окно пишется в сокет синхронно из потока движка (0,5 МиБ — доли
    /// секунды в локальной сети); отдельный поток записи, если появится медленный
    /// собеседник, тормозящий остальные события.
    fn file_window_out(&mut self, conn_id: u64, id: i64, offset: u64) -> Result<()> {
        let Some(peer) = self
            .conns
            .get(&conn_id)
            .filter(|c| c.verified)
            .and_then(|c| c.peer.clone())
        else {
            return Ok(());
        };
        // Своё устройство спрашивает без чата — файл его сообщения любого чата.
        let own = peer == self.mls.aid;
        let conv = if own {
            None
        } else {
            storage::conversation_by_aid(&self.conn, &peer)?
        };
        let (Some(m), Some(f)) = (
            storage::message(&self.conn, id)?,
            storage::file_meta(&self.conn, id)?,
        ) else {
            // Уже удалён — молчим: собеседник перестанет спрашивать после отказа.
            return Ok(());
        };
        let total = f.len + storage::TAG_LEN;
        // Своё сообщение — этого чата или общей группы (участник группы просит
        // у отправителя файл, карточка которого приехала по группе); своё
        // устройство — копия сообщения из любого чата, не только своего.
        let shared_group = storage::members(&self.conn, m.conversation_id)?
            .iter()
            .any(|(a, _)| a == &peer);
        let allowed = own
            || conv
                .as_ref()
                .is_some_and(|c| m.conversation_id == c.id || shared_group);
        if !allowed || (!m.out() && !own) || offset >= total {
            return Ok(());
        }
        let mut data = vec![0u8; FILE_WINDOW.min(total - offset) as usize];
        let mut file = std::fs::File::open(self.file_path(id))?;
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(&mut data)?;
        self.send(conn_id, Frame::FileData { id, offset, data })
    }

    /// Окно шифротекста от собеседника: дописывается в локальную копию, затем
    /// запрос следующего; в конце — расшифровка и сверка хэша открытого файла.
    fn file_window(
        &mut self,
        conn_id: u64,
        remote_id: i64,
        offset: u64,
        data: &[u8],
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        let Some(peer) = self.conns.get(&conn_id).and_then(|c| c.peer.clone()) else {
            return Ok(());
        };
        // От своего устройства — копия его сообщения (догон): чат ищем по сообщению.
        let conv = if peer == self.mls.aid {
            storage::conversation_of_copy(&self.conn, remote_id)?
                .and_then(|id| storage::conversation(&self.conn, id).ok().flatten())
        } else {
            storage::conversation_by_aid(&self.conn, &peer)?
        };
        let Some(conv) = conv else {
            return Ok(());
        };
        let Some(mid) = storage::message_by_remote(&self.conn, conv.id, remote_id)? else {
            return Ok(());
        };
        self.pulling.remove(&mid);
        let Some(f) = storage::file_meta(&self.conn, mid)? else {
            return Ok(());
        };
        let total = f.len + storage::TAG_LEN;
        // Не наше окно (повтор, сбой) — молча: правильный запрос уйдёт снова.
        if f.got < 0
            || offset != f.got as u64
            || data.is_empty()
            || offset + data.len() as u64 > total
        {
            return Ok(());
        }
        // Обрыв мог оставить на диске больше, чем записано в базе, — лишнее отрезаем.
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(self.file_path(mid))?;
        if file.metadata()?.len() != offset {
            file.set_len(offset)?;
        }
        file.write_all(data)?;
        let got = offset + data.len() as u64;
        self.hit("file:window");
        if got < total {
            storage::set_file_got(&self.conn, mid, got as i64)?;
            self.emit_file(mid, emit);
            return self.send(
                conn_id,
                Frame::FileAsk {
                    id: remote_id,
                    offset: got,
                },
            );
        }
        let ready = match self.open_file(mid, &f) {
            Ok(_) => true,
            Err(e) => {
                eprintln!("nodus: файл не прошёл проверку: {e}");
                false
            }
        };
        storage::set_file_got(&self.conn, mid, if ready { got as i64 } else { -1 })?;
        self.emit_file(mid, emit);
        Ok(())
    }

    fn file_path(&self, message_id: i64) -> PathBuf {
        self.files
            .join(format!("{}{message_id}.bin", self.file_prefix))
    }

    fn forget_file(&self, message_id: i64) {
        let _ = std::fs::remove_file(self.file_path(message_id));
    }

    fn emit_file(&self, message_id: i64, emit: &mut impl FnMut(EventData)) {
        if let Ok(Some(m)) = storage::message(&self.conn, message_id) {
            emit(EventData::MessageUpdated(m));
        }
    }

    /// Расшифровать локальную копию и сверить хэш: чужой или битый файл не покажем.
    fn open_file(&self, message_id: i64, f: &storage::FileMeta) -> Result<Vec<u8>> {
        // Расшифровка на месте: 100 МиБ — это 100 МиБ, а не дважды.
        let mut wire = std::fs::read(self.file_path(message_id))?;
        if wire.len() as u64 != f.len + storage::TAG_LEN {
            return Err(Error::Invalid("файл скачан не полностью".into()));
        }
        let (body, tag) = wire.split_at_mut(f.len as usize);
        let tag = GenericArray::clone_from_slice(tag);
        ChaCha20Poly1305::new(Key::from_slice(&f.key))
            .decrypt_in_place_detached(Nonce::from_slice(&f.nonce), b"", body, &tag)
            .map_err(|_| Error::Invalid("ключ файла не подошёл".into()))?;
        wire.truncate(f.len as usize);
        if Sha256::digest(&wire).as_slice() != f.sha256.as_slice() {
            return Err(Error::Invalid("хэш файла не сошёлся".into()));
        }
        Ok(wire)
    }

    /// Незаконченные вложения чата: по одному окну в полёте на файл.
    fn pull_files(&mut self, conv: &Conversation, conn_id: u64, from: Option<&[u8]>) -> Result<()> {
        for m in storage::pending_files(&self.conn, conv.id, from)? {
            if self.pulling.contains(&m.id) {
                continue;
            }
            let (Some(remote), Some(f)) = (
                storage::remote_id(&self.conn, m.id)?,
                storage::file_meta(&self.conn, m.id)?,
            ) else {
                continue;
            };
            self.pulling.insert(m.id);
            self.send(
                conn_id,
                Frame::FileAsk {
                    id: remote,
                    offset: f.got as u64,
                },
            )?;
        }
        Ok(())
    }

    fn closed(&mut self, conn_id: u64, emit: &mut impl FnMut(EventData)) {
        let Some(conn) = self.conns.remove(&conn_id) else {
            return;
        };
        // Запросы окон уходили по этому соединению — их придётся повторить.
        self.pulling.clear();
        // Другое соединение с ним живо: ошибки и «не в сети» — не про это.
        let any_other = conn
            .aid()
            .is_some_and(|aid| self.conns.values().any(|c| !c.superseded && c.owns(aid)));
        // Звонили сами, а рукопожатия не вышло — пользователь должен узнать.
        if !conn.verified
            && !conn.superseded
            && !any_other
            && let Some(address) = &conn.dialed
        {
            emit(EventData::Failed(format!(
                "Собеседник по адресу {address} не ответил"
            )));
        }
        trace(format!(
            "соединение {conn_id}: закрыто (проверен = {})",
            conn.verified
        ));
        let _ = conn.writer.shutdown();
        if let Some(peer) = &conn.peer
            && let Ok(Some(conv)) = storage::conversation_by_aid(&self.conn, peer)
        {
            // «Отправлено» означало живое соединение — его нет: снова ждут отправки.
            if conn.verified
                && let Ok(unsent) = storage::unsend_outbox(&self.conn, conv.id)
            {
                for m in unsent {
                    emit(EventData::MessageUpdated(m));
                }
            }
            // «В сети» остаётся, пока живо другое проверенное соединение с ним.
            let online = conn.aid().is_some_and(|aid| {
                self.conns
                    .values()
                    .any(|c| !c.superseded && c.verified && c.owns(aid))
            });
            if !online {
                self.online(&conv, false, emit);
                // Звонок по этому соединению — тоже конец (M8): медиа идти некуда.
                let peer = conn.peer.clone().unwrap_or_default();
                // Ждущий дозвона (`Dialing`) к соединению не привязан — не трогаем.
                let lost: Vec<i64> = self
                    .calls
                    .iter()
                    .filter(|(_, c)| c.peer == peer && c.state != CallState::Dialing)
                    .map(|(id, _)| *id)
                    .collect();
                for id in lost {
                    self.call_end(id, false, emit);
                }
            }
        }
    }

    /// Ключи собеседника из его кадра: креденшел читается и подписан корневым
    /// ключом из того же кадра, AID — хэш этого ключа и совпадает с тем, под
    /// которым он представился; сохранённый корневой ключ контакта — тот же.
    /// Отказ — соединение закрывается (`frame`).
    fn check_peer(
        &mut self,
        aid: &[u8],
        root: &[u8],
        credential: &[u8],
    ) -> Result<DeviceCredential> {
        let reject = |what: &str| {
            Error::Net(format!(
                "собеседник представился с неверными ключами: {what}"
            ))
        };
        let credential =
            DeviceCredential::decode(credential).map_err(|_| reject("креденшел не читается"))?;
        let root: [u8; 32] = root
            .try_into()
            .map_err(|_| reject("корневой ключ не 32 байта"))?;
        nodus_protocol::verify_credential(&credential, &root)
            .map_err(|e| reject(&e.to_string()))?;
        if credential.aid != aid {
            return Err(reject("AID не тот, что в креденшле"));
        }
        if let Some(conv) = storage::conversation_by_aid(&self.conn, aid)?
            && conv.peer_root.as_deref() != Some(root.as_slice())
        {
            return Err(reject("другой корневой ключ, чем сохранённый"));
        }
        Ok(credential)
    }

    /// Чужое подписанное приветствие (baseline §6): ключи — цепочкой до
    /// корневого (AID — его хэш, корневой — как сохранён), срок креденшела
    /// (±10 минут на часы), версия протокола, MLS в возможностях и подпись
    /// ключом устройства из креденшела. Повторы отсекаются nonce в вызове, а не
    /// временем: часы сторон могут расходиться сколь угодно.
    fn check_hello(&mut self, hello: &Hello, root: &[u8]) -> Result<DeviceCredential> {
        let credential = hello
            .credential
            .as_ref()
            .ok_or_else(|| keys_reject("нет креденшела"))?;
        let credential = self.check_peer(&hello.aid, root, &credential.encode_to_vec())?;
        if !(hello.version_min <= PROTOCOL_VERSION && hello.version_max >= PROTOCOL_VERSION) {
            return Err(Error::Net(format!(
                "собеседник говорит протоколом версии {}–{}, мы — {PROTOCOL_VERSION}",
                hello.version_min, hello.version_max
            )));
        }
        let now = self.now().max(0) as u64;
        if credential.expiry_s != 0
            && credential.expiry_s.saturating_mul(1000) + CLOCK_TOLERANCE_MS < now
        {
            return Err(keys_reject("креденшел устройства просрочен"));
        }
        if !hello.features.iter().any(|f| f == FEATURE_MLS) {
            return Err(Error::Net("собеседник не умеет MLS".into()));
        }
        let device_pk: [u8; 32] = credential
            .device_pk
            .clone()
            .try_into()
            .map_err(|_| keys_reject("ключ устройства не 32 байта"))?;
        nodus_protocol::verify_hello(hello, &device_pk)
            .map_err(|e| keys_reject(&format!("подпись приветствия: {e}")))?;
        Ok(credential)
    }

    /// Рукопожатие завершено на стороне ответчика: заблокирован — закрываем,
    /// знакомы — Resumed (владение ключами группы докажет Ping/Pong в MLS),
    /// иначе — свежий KeyPackage.
    fn responder_ready(
        &mut self,
        conn_id: u64,
        pending: Pending,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        let Pending {
            theirs: Some(_),
            peer: Some(peer),
            port,
            fresh,
            ..
        } = pending
        else {
            unreachable!("у ответчика есть оба приветствия")
        };
        let HelloPeer {
            aid,
            name,
            root,
            credential,
        } = peer;
        let remote = self.conns[&conn_id].remote.clone();
        let conn = self.conns.get_mut(&conn_id).expect("проверили выше");
        conn.ready = true;
        conn.pending = None;
        conn.device = Some(credential.device_pk.clone());
        // Звонивший без слушателя (порт 0) не сможет принять ответный звонок.
        let call_back = (port > 0).then(|| format!("{remote}:{port}"));
        let known = storage::conversation_by_aid(&self.conn, &aid)?;
        let secured = known.as_ref().is_some_and(|c| c.is_secured());
        if let Some(conv) = known.clone().filter(|c| c.blocked) {
            // Заблокированным — ни рукопожатия, ни объяснения.
            self.bind(conn_id, &conv);
            self.closed(conn_id, emit);
            return Ok(());
        }
        // Устройство запоминается, когда оно доказало членство (Welcome, Ping) —
        // новое устройство знакомого сначала попросит добавить его лист.
        match known.filter(|c| !fresh && c.is_secured()) {
            Some(conv) => {
                self.send(
                    conn_id,
                    Frame::Resumed {
                        aid: self.mls.aid.clone(),
                    },
                )?;
                self.bind(conn_id, &conv);
            }
            None => {
                self.send_key_package(conn_id, aid, name, root, credential, call_back, secured)?;
            }
        }
        Ok(())
    }

    /// Новое устройство знакомого добавлено в группу диалога: ему — Welcome,
    /// остальным его устройствам — коммит. Для собеседника это событие
    /// безопасности — он увидит «новое устройство».
    fn add_device(
        &mut self,
        conn_id: u64,
        mut conv: Conversation,
        kp: Vec<u8>,
        credential: DeviceCredential,
        address: Option<String>,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        let group = GroupId::from_slice(conv.group_id.as_deref().unwrap_or_default());
        let (commit, welcome) = self.mls.add(&group, &[(kp.clone(), credential.clone())])?;
        self.send(conn_id, Frame::Welcome(welcome))?;
        if let Some(address) = address.filter(|a| conv.address.as_deref() != Some(a.as_str())) {
            storage::set_conversation_address(&self.conn, conv.id, &address)?;
            conv.address = Some(address);
        }
        self.own_group(&group, &conv);
        self.bind(conn_id, &conv);
        self.note_device(&conv, &credential, emit);
        let peer = conv.peer_aid.clone().unwrap_or_default();
        for c in self.conns_of(&peer) {
            if c != conn_id && self.send(c, Frame::Mls(commit.clone())).is_err() {
                self.closed(c, emit);
            }
        }
        self.challenge(conn_id, &conv)?;
        // Общие группы с ним — туда же; KeyPackage одноразовый, на каждую группу
        // спрашиваем свой.
        for g in storage::conversations(&self.conn)?
            .into_iter()
            .filter(|c| c.kind.is_group() && c.is_secured())
        {
            let gid = GroupId::from_slice(g.group_id.as_deref().unwrap_or_default());
            if self.mls.aids(&gid).is_ok_and(|a| a.contains(&peer)) {
                self.device_adds.push((conn_id, g.id));
            }
        }
        self.run_device_adds(emit);
        Ok(())
    }

    /// Спросить свежий KeyPackage у устройства, ждущего первой в очереди группы.
    fn run_device_adds(&mut self, emit: &mut impl FnMut(EventData)) {
        while let Some((conn_id, _)) = self.device_adds.first().copied() {
            if !self.conns.contains_key(&conn_id) {
                self.device_adds.remove(0);
                continue;
            }
            if self.send(conn_id, Frame::GroupKeyPackageAsk).is_err() {
                self.closed(conn_id, emit);
                self.device_adds.retain(|(c, _)| *c != conn_id);
                continue;
            }
            break;
        }
    }

    /// Устройство прислало KeyPackage для общей группы: лист в группу, Welcome
    /// ему, коммит остальным.
    fn finish_device_add(
        &mut self,
        conn_id: u64,
        group_conv: i64,
        kp: &[u8],
        credential: &[u8],
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        let g = storage::conversation(&self.conn, group_conv)?
            .ok_or_else(|| Error::NotFound(format!("группа {group_conv}")))?;
        let device = self.conns[&conn_id]
            .device
            .clone()
            .ok_or_else(|| Error::Net("ключ устройства неизвестен".into()))?;
        // Кому принадлежит устройство: знакомому (ключи из его диалога) или нам.
        let owner = match self.conv_of(conn_id)? {
            Some(dm) => (dm.peer_aid.clone(), dm.peer_root.clone()),
            None => (Some(self.mls.aid.clone()), Some(self.mls.root().to_vec())),
        };
        let (owner, owner_root) = (
            owner
                .0
                .ok_or_else(|| Error::Net("собеседник неизвестен".into()))?,
            owner
                .1
                .ok_or_else(|| Error::Net("корневой ключ собеседника неизвестен".into()))?,
        );
        let credential = self.check_peer(&owner, &owner_root, credential)?;
        if credential.device_pk != device {
            return Err(Error::Net("KeyPackage другого устройства".into()));
        }
        let gid = GroupId::from_slice(g.group_id.as_deref().unwrap_or_default());
        let (commit, welcome) = self.mls.add(&gid, &[(kp.to_vec(), credential)])?;
        let group = g.kind.is_group();
        // Собеседник добавляемого устройства с его точки зрения: для своего —
        // контакт (наш собеседник), для устройства знакомого — мы сами.
        let own_receiver = owner == self.mls.aid;
        let peer_aid = if own_receiver {
            g.peer_aid.clone().unwrap_or_default()
        } else {
            self.mls.aid.clone()
        };
        let peer_info = (!group).then(|| {
            if own_receiver {
                (
                    peer_aid.clone(),
                    g.peer_root.clone().unwrap_or_default(),
                    g.peer_device.clone().unwrap_or_default(),
                    g.address.clone(),
                )
            } else {
                (
                    peer_aid.clone(),
                    self.mls.root().to_vec(),
                    self.mls.device().device_id.clone(),
                    Some(self.my_address()),
                )
            }
        });
        let devices = if group {
            Vec::new()
        } else {
            self.mls
                .leaf_devices(&gid)?
                .into_iter()
                .filter(|(a, _)| a == &peer_aid)
                .map(|(_, pk)| pk)
                .collect()
        };
        self.send(
            conn_id,
            Frame::SyncWelcome {
                conv: g.id,
                kind: u8::from(group),
                title: g.title.clone(),
                welcome,
                peer: peer_info,
                devices,
                members: if group {
                    storage::members(&self.conn, g.id)?
                } else {
                    Vec::new()
                },
                admins: if group {
                    storage::admins(&self.conn, g.id)?
                } else {
                    Vec::new()
                },
                credential: self.mls.credential_bytes(),
            },
        )?;
        storage::add_commit(&self.conn, g.id, &commit)?;
        self.own_group(&gid, &g);
        if group {
            self.forward(&g, &commit, Some(conn_id), emit);
        } else if let Some(contact) = g.peer_aid.as_deref() {
            // Устройствам собеседника диалога — новый лист (наш или его устройства).
            for c in self.conns_of(contact) {
                if self.send(c, Frame::Mls(commit.clone())).is_err() {
                    self.closed(c, emit);
                }
            }
        }
        // Остальным своим устройствам — тоже (fan_out их пропускает: AID наш).
        for c in self.conns_of(&self.mls.aid) {
            if c != conn_id && self.send(c, Frame::Mls(commit.clone())).is_err() {
                self.closed(c, emit);
            }
        }
        Ok(())
    }

    /// KeyPackage от другого устройства нашего аккаунта (привязка по QR): оно
    /// входит в «группу аккаунта», затем — в каждый наш чат; когда всё разошлось
    /// (`GroupKeyPackage`), ему уходит копия базы. Пустое устройство само
    /// ничего не раздаёт.
    fn add_sibling(
        &mut self,
        conn_id: u64,
        name: String,
        kp: Vec<u8>,
        credential: DeviceCredential,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        // Новое (пустое) устройство само ничего не раздаёт: у него нет чатов с группами.
        if !storage::conversations(&self.conn)?
            .iter()
            .any(|c| c.is_secured())
        {
            return Ok(());
        }
        let (me, my_name) = (self.mls.aid.clone(), self.name());
        // Отозванное устройство с тем же корнем не возвращается.
        if storage::own_devices(&self.conn, &self.mls.device().device_pk)?
            .iter()
            .any(|d| d.revoked && d.device_pk == credential.device_pk)
        {
            let _ = self.send(
                conn_id,
                Frame::GroupRemoved {
                    group: storage::account_conversation(&self.conn)?
                        .map(|a| a.group_id.unwrap_or_default())
                        .unwrap_or_default(),
                },
            );
            emit(EventData::Notice(format!(
                "Отозванное устройство ({name}) пыталось вернуться — отказано"
            )));
            return Err(Error::Net("отозванное устройство".into()));
        }
        let (account, welcome, fresh) = match storage::account_conversation(&self.conn)? {
            Some(a) => {
                let gid = GroupId::from_slice(a.group_id.as_deref().unwrap_or_default());
                // Уже лист (привязанное устройство переподключилось) — только проверка.
                if self
                    .mls
                    .leaf_devices(&gid)?
                    .iter()
                    .any(|(_, pk)| pk == &credential.device_pk)
                {
                    self.own_group(&gid, &a);
                    self.bind(conn_id, &a);
                    self.challenge(conn_id, &a)?;
                    let missing = self.chats_missing_device(&credential.device_pk)?;
                    for c in missing {
                        self.device_adds.push((conn_id, c));
                    }
                    self.run_device_adds(emit);
                    return Ok(());
                }
                let (commit, welcome) = self.mls.add(&gid, &[(kp, credential.clone())])?;
                self.own_group(&gid, &a);
                for c in self.conns_of(&me) {
                    if c != conn_id && self.send(c, Frame::Mls(commit.clone())).is_err() {
                        self.closed(c, emit);
                    }
                }
                (a, welcome, true)
            }
            None => {
                let (gid, _, welcome) = self.mls.create_group(&kp, &credential)?;
                (
                    storage::create_account(
                        &self.conn,
                        "Мои устройства",
                        gid.as_slice(),
                        (&me, &my_name),
                    )?,
                    welcome,
                    true,
                )
            }
        };
        let gid = GroupId::from_slice(account.group_id.as_deref().unwrap_or_default());
        self.own_group(&gid, &account);
        self.bind(conn_id, &account);
        let first = storage::note_own_device(&self.conn, &credential.device_pk, self.now())?;
        if first && fresh {
            emit(EventData::Notice(format!(
                "Привязано новое устройство ({name})"
            )));
        }
        if fresh {
            self.send(
                conn_id,
                Frame::SyncWelcome {
                    conv: account.id,
                    kind: 2,
                    title: account.title.clone(),
                    welcome,
                    peer: None,
                    devices: Vec::new(),
                    members: Vec::new(),
                    admins: Vec::new(),
                    credential: self.mls.credential_bytes(),
                },
            )?;
            self.challenge(conn_id, &account)?;
            // Копия базы — новому устройству, когда войдёт во все чаты.
            self.backup_pending.insert(conn_id);
        }
        for c in storage::conversations(&self.conn)?
            .into_iter()
            .filter(|c| c.is_secured())
        {
            self.device_adds.push((conn_id, c.id));
        }
        self.run_device_adds(emit);
        Ok(())
    }

    /// Чаты, где листа этого своего устройства ещё нет.
    fn chats_missing_device(&mut self, pk: &[u8]) -> Result<Vec<i64>> {
        let mut out = Vec::new();
        for c in storage::conversations(&self.conn)?
            .into_iter()
            .chain(storage::account_conversation(&self.conn)?)
            .filter(|c| c.is_secured())
        {
            let g = GroupId::from_slice(c.group_id.as_deref().unwrap_or_default());
            if !self.mls.leaf_devices(&g)?.iter().any(|(_, p)| p == pk) {
                out.push(c.id);
            }
        }
        Ok(out)
    }

    /// Соединение проверено: свои устройства в сети, которых нет в группе
    /// этого чата (чат заведён, когда их не было в сети), — добавить.
    fn sync_own_leaves(
        &mut self,
        conv: &Conversation,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        let group = GroupId::from_slice(conv.group_id.as_deref().unwrap_or_default());
        let leaves = self.mls.leaf_devices(&group)?;
        let me = self.mls.aid.clone();
        for c in self.conns_of(&me) {
            let Some(pk) = self.conns[&c].device.clone() else {
                continue;
            };
            if !self.conns[&c].verified
                || leaves.iter().any(|(_, p)| p == &pk)
                || self
                    .device_adds
                    .iter()
                    .any(|(conn, g)| *conn == c && *g == conv.id)
            {
                continue;
            }
            self.device_adds.push((c, conv.id));
        }
        self.run_device_adds(emit);
        Ok(())
    }

    /// Сообщение в «группу аккаунта» — своим устройствам (и в спул релея: свои
    /// заберут, когда появятся; себе вернётся — применится повторно, это безопасно).
    fn send_to_own(&mut self, app: &App, emit: &mut impl FnMut(EventData)) -> Result<()> {
        let Some(account) = storage::account_conversation(&self.conn)? else {
            return Ok(());
        };
        let gid = GroupId::from_slice(account.group_id.as_deref().unwrap_or_default());
        let wire = self.mls.encrypt(&gid, app)?;
        let me = self.mls.aid.clone();
        for c in self.conns_of(&me) {
            if self.send(c, Frame::Mls(wire.clone())).is_err() {
                self.closed(c, emit);
            }
        }
        if self.conns_of(&me).is_empty() {
            self.spool_to(&me, 0, &wire);
        }
        Ok(())
    }

    fn sync_flag(
        &mut self,
        conversation_id: i64,
        flag: u8,
        on: bool,
        emit: &mut impl FnMut(EventData),
    ) {
        if let Err(e) = self.send_to_own(
            &App::SyncFlag {
                conv: conversation_id,
                flag,
                on,
            },
            emit,
        ) {
            trace(format!("флаг не разослан своим: {e}"));
        }
    }

    /// Решение по запросу привязки: разрешить — корень запечатанным ключом
    /// канала (ECDH одноразовых ключей) уходит новому устройству, ссылка
    /// использована; отказ — `PairDeny`. Соединение закрываем: новое устройство
    /// перерегистрируется на релее под общим AID и позвонит само.
    fn pair_approve(
        &mut self,
        conn_id: u64,
        approve: bool,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        let Some((_c, npk, _)) = self.pair_request.take().filter(|(c, _, _)| *c == conn_id) else {
            return Err(Error::NotFound("запрос привязки уже снят".into()));
        };
        let pairing = self.pairing.take();
        let device = self
            .conns
            .get(&conn_id)
            .and_then(|c| c.device.as_ref())
            .map(|d| crate::identity::short_id(d))
            .unwrap_or_default();
        let result = match (approve, pairing) {
            (true, Some(p)) => {
                let npk: [u8; 32] = npk
                    .as_slice()
                    .try_into()
                    .map_err(|_| keys_reject("одноразовый ключ не 32 байта"))?;
                let key = crate::identity::pair_key(&p.esk, &p.epk, &npk, &p.aid);
                let sealed = crate::identity::seal(
                    &key,
                    &crate::identity::pair_nonce(&p.epk, &npk),
                    &crate::identity::root_secret(&self.conn)?,
                )?;
                self.send(
                    conn_id,
                    Frame::PairAccept {
                        epk: p.epk.to_vec(),
                        sealed,
                    },
                )
            }
            (false, _) => self.send(conn_id, Frame::PairDeny),
            (true, None) => self.send(conn_id, Frame::PairDeny),
        };
        if let Err(e) = result {
            trace(format!("ответ на привязку не ушёл: {e}"));
        }
        self.closed(conn_id, emit);
        emit(EventData::Notice(if approve {
            format!("Доступ разрешён устройству {device}")
        } else {
            format!("В доступе устройству {device} отказано")
        }));
        Ok(())
    }

    /// Новое устройство: дозвониться до старого и попросить доступ (раз в 30 с,
    /// пока не ответят; ссылка жива, пока старое показывает QR — 10 минут).
    fn pairing_dial(&mut self, emit: &mut impl FnMut(EventData)) {
        let Some(p) = self.pairing_new.as_mut() else {
            return;
        };
        let waiting = self.conns.values().any(|c| c.pairing && !c.superseded);
        let due = Instant::now() >= p.next_try;
        p.next_try = Instant::now() + Duration::from_secs(30);
        let target = p.target;
        if waiting || !due {
            return;
        }
        emit(EventData::Notice(
            "Ждём подтверждения привязки на старом устройстве…".into(),
        ));
        let _ = self.relay_open(&target, None);
    }

    /// Копия базы новому устройству: пароль — внутри MLS (группа аккаунта),
    /// сама копия (`NODUS-BACKUP3`, с вложениями) — кусками по соединению.
    fn send_backup(&mut self, conn_id: u64, emit: &mut impl FnMut(EventData)) -> Result<()> {
        let key = self
            .db_key
            .ok_or_else(|| Error::Invalid("ключ базы неизвестен".into()))?;
        let db_path = self
            .conn
            .path()
            .map(std::path::PathBuf::from)
            .ok_or_else(|| Error::Invalid("база в памяти — копии нет".into()))?;
        self.conn
            .pragma_update(None, "wal_checkpoint", "TRUNCATE")
            .map_err(|e| Error::Invalid(format!("контрольная точка: {e}")))?;
        let db_bytes = std::fs::read(&db_path).map_err(|e| Error::Invalid(e.to_string()))?;
        let mut raw = [0u8; 16];
        getrandom::fill(&mut raw).map_err(|e| Error::Invalid(e.to_string()))?;
        let pass: String = raw.iter().map(|b| format!("{b:02x}")).collect();
        let files = crate::backup::read_files(&self.files);
        let blob = crate::backup::export(&key, &db_bytes, &files, &pass).map_err(Error::Invalid)?;
        let account = storage::account_conversation(&self.conn)?
            .ok_or_else(|| Error::Invalid("группа аккаунта отсутствует".into()))?;
        let gid = GroupId::from_slice(account.group_id.as_deref().unwrap_or_default());
        let wire = self.mls.encrypt(&gid, &App::SyncKey(pass))?;
        self.send(conn_id, Frame::Mls(wire))?;
        // Кусок меньше лимита кадра (1 МиБ) с запасом на framing.
        let chunks: Vec<&[u8]> = blob.chunks(1024 * 1024 - 4096).collect();
        let n = chunks.len();
        for (i, data) in chunks.into_iter().enumerate() {
            self.send(
                conn_id,
                Frame::SyncBackup {
                    data: data.to_vec(),
                    last: i + 1 == n,
                },
            )?;
        }
        self.hit("sync:sent");
        emit(EventData::Notice(
            "Копия данных отправлена на новое устройство".into(),
        ));
        Ok(())
    }

    /// Нас добавили в группу как новое устройство: Welcome проверяем ключом
    /// аккаунта (или знакомого), группу принимаем; строку чата ждём из копии
    /// базы (иначе создадим после неё). «Группа аккаунта» — сразу.
    #[allow(clippy::too_many_arguments)]
    fn sync_welcome(
        &mut self,
        conn_id: u64,
        conv_id: i64,
        kind: u8,
        title: &str,
        welcome_wire: &[u8],
        peer: Option<PeerId>,
        devices: Vec<Vec<u8>>,
        members: Vec<(Vec<u8>, String)>,
        admins: Vec<Vec<u8>>,
        credential: &[u8],
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        self.materialized = None;
        let me = self.mls.aid.clone();
        // Чей лист позвавшего сверяем: знакомого — из его диалога (привязанного
        // к соединению или из приветствия), своё устройство — нашим корнем.
        let dm = self
            .conv_of(conn_id)?
            .filter(|c| c.peer_aid.as_ref() != Some(&me));
        let (aid, root) = match dm.map(|c| (c.peer_aid, c.peer_root)).or_else(|| {
            self.conns
                .get(&conn_id)
                .and_then(|c| c.hello.as_ref())
                .map(|h| (Some(h.aid.clone()), Some(h.root.clone())))
        }) {
            Some((Some(a), Some(r))) => (a, r),
            _ => (me.clone(), self.mls.root().to_vec()),
        };
        let credential = self.check_peer(&aid, &root, credential)?;
        let incoming = MlsMessageIn::tls_deserialize(&mut &welcome_wire[..])
            .map_err(|e| Error::Net(format!("чужой Welcome: {e}")))?;
        let MlsMessageBodyIn::Welcome(welcome) = incoming.extract() else {
            return Err(Error::Net("ожидался Welcome".into()));
        };
        let group = self.mls.join(&welcome, &credential)?;
        if kind == 2 {
            let account = match storage::account_conversation(&self.conn)? {
                Some(a) => a,
                None => storage::create_account(
                    &self.conn,
                    &storage::clean_name(title),
                    group.as_slice(),
                    (&me, &self.name()),
                )?,
            };
            self.own_group(&group, &account);
            self.bind(conn_id, &account);
            return Ok(());
        }
        let known = storage::conversation_by_group(&self.conn, group.as_slice())?.is_some();
        let pending_group = group.clone();
        let pending = SyncPending {
            group,
            kind,
            conv: conv_id,
            title: storage::clean_name(title),
            peer,
            devices,
            members,
            admins,
        };
        // Строки чата ещё нет — создаём сразу (знакомый добавил нас в общую
        // группу или своё устройство завело новый чат). При первой привязке
        // копия базы затем заменит её строкой с тем же id, что у отправителя.
        if aid != me || !known {
            self.materialized = self.materialize(pending)?;
        } else {
            // Чат уже есть (перезаход или повтор): строку обновим — состав мог измениться.
            self.sync_pending.push(pending);
            self.materialized = if known {
                storage::conversation_by_group(&self.conn, pending_group.as_slice())?
            } else {
                None
            };
        }
        if let Some(c) = self.materialized.take() {
            emit(EventData::ConversationUpdated(c));
        }
        Ok(())
    }

    /// Строка чата по данным Welcome (диалог или группа); для своего устройства —
    /// с id добавившего, если он свободен (тогда снимок и дельты адресуются сразу).
    fn materialize(&mut self, p: SyncPending) -> Result<Option<Conversation>> {
        let (conv_id, group) = (p.conv, p.group.clone());
        let conv = self.materialize_as(p)?;
        if conv.id != conv_id
            && conv_id > 1
            && storage::conversation(&self.conn, conv_id)?.is_none()
            && storage::count_messages(&self.conn, conv.id)? == 0
        {
            let mut with_id = conv.clone();
            with_id.id = conv_id;
            // Ссылки на чат меняются вместе с id: внешние ключи — отложенные до коммита.
            let tx = self.conn.unchecked_transaction()?;
            tx.pragma_update(None, "defer_foreign_keys", "ON")
                .map_err(|e| Error::Invalid(e.to_string()))?;
            for t in ["peer_devices", "members", "group_commits", "outbox"] {
                tx.execute(
                    &format!("UPDATE {t} SET conversation_id = ?1 WHERE conversation_id = ?2"),
                    [conv_id, conv.id],
                )
                .map_err(|e| Error::Invalid(e.to_string()))?;
            }
            tx.execute(
                "UPDATE conversations SET id = ?1 WHERE id = ?2",
                [conv_id, conv.id],
            )
            .map_err(|e| Error::Invalid(e.to_string()))?;
            tx.commit()?;
            self.groups.remove(&group);
            self.own_group(
                &GroupId::from_slice(with_id.group_id.as_deref().unwrap_or_default()),
                &with_id,
            );
            return Ok(Some(with_id));
        }
        Ok(Some(conv))
    }

    fn materialize_as(&mut self, p: SyncPending) -> Result<Conversation> {
        let me = self.mls.aid.clone();
        let conv = if p.kind == 1 {
            let mut members = p.members;
            members.push((me, self.name()));
            let conv = storage::create_group(
                &self.conn,
                &p.title,
                p.group.as_slice(),
                &members,
                self.now(),
            )?;
            storage::set_admins(&self.conn, conv.id, &p.admins)?;
            conv
        } else if let Some((aid, root, device, address)) = p.peer {
            let conv = storage::upsert_conversation(
                &self.conn,
                &p.title,
                &aid,
                &root,
                &device,
                p.group.as_slice(),
                address.as_deref(),
                true,
            )?;
            for pk in &p.devices {
                storage::note_device_row(&self.conn, conv.id, &aid, pk, pk, self.now())?;
            }
            conv
        } else {
            return Err(Error::Net("Welcome без собеседника".into()));
        };
        self.own_group(&p.group, &conv);
        Ok(conv)
    }

    /// Копия базы от своего устройства пришла целиком: свернуть в базу, чаты
    /// без строки создать по данным Welcome.
    fn apply_backup(&mut self, pass: &str) -> Result<()> {
        let (key, db, files) =
            crate::backup::restore(&self.sync_chunks, pass).map_err(Error::Invalid)?;
        let mut raw = [0u8; 8];
        getrandom::fill(&mut raw).map_err(|e| Error::Invalid(e.to_string()))?;
        let tmp = std::env::temp_dir().join(format!("nodus-sync-{}.db", u64::from_le_bytes(raw)));
        std::fs::write(&tmp, &db).map_err(|e| Error::Invalid(e.to_string()))?;
        let src = Storage::open_with_key(tmp.to_str().unwrap_or_default(), &key)?;
        storage::sync_from(&self.conn, &src)?;
        // Поисковый индекс — из таблицы сообщений (внешний индекс после
        // заменённых строк пересобирается, иначе fts5 «malformed»).
        self.conn
            .execute_batch("INSERT INTO messages_fts(messages_fts) VALUES ('rebuild')")?;
        drop(src);
        let _ = std::fs::remove_file(&tmp);
        // Вложения — в наш каталог под нашей приставкой (имя = приставка
        // отправителя + id сообщения; id те же).
        if !files.is_empty() {
            let _ = std::fs::create_dir_all(&self.files);
            for (name, bytes) in files {
                let id: i64 = name
                    .get(12..)
                    .unwrap_or_default()
                    .trim_end_matches(".bin")
                    .parse()
                    .unwrap_or(0);
                let _ = std::fs::write(self.file_path(id), bytes);
            }
        }
        let pending = std::mem::take(&mut self.sync_pending);
        for p in pending {
            match storage::conversation_by_group(&self.conn, p.group.as_slice())? {
                None => {
                    self.materialize(p)?;
                }
                // Чат перенесён, а устройств собеседника в базе нет — из Welcome.
                Some(conv) if p.kind == 0 => {
                    if let Some((aid, ..)) = &p.peer {
                        for pk in &p.devices {
                            storage::note_device_row(&self.conn, conv.id, aid, pk, pk, self.now())?;
                        }
                    }
                }
                Some(_) => {}
            }
        }
        let convs = storage::conversations(&self.conn)?;
        for c in &convs {
            if let Some(g) = c.group_id.as_deref() {
                self.own_group(&GroupId::from_slice(g), c);
            }
        }
        Ok(())
    }

    /// Свои устройства: это и привязанные, с признаком «в сети».
    fn own_devices(&self) -> Vec<storage::OwnDevice> {
        let me = self.mls.aid.clone();
        let out: Vec<storage::OwnDevice> =
            storage::own_devices(&self.conn, &self.mls.device().device_pk)
                .unwrap_or_default()
                .into_iter()
                .map(|d| storage::OwnDevice {
                    online: d.me
                        || self.conns_of(&me).iter().any(|c| {
                            self.conns[c].device.as_deref() == Some(d.device_pk.as_slice())
                        }),
                    ..d
                })
                .collect();
        out
    }

    /// Отозвать своё устройство: его лист уходит из всех групп (коммит
    /// остальным: контактам и своим), ему — `GroupRemoved`, соединение рвётся.
    fn revoke_own_device(
        &mut self,
        device_pk: &[u8],
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        if device_pk == self.mls.device().device_pk {
            return Err(Error::Invalid("это устройство — текущее".into()));
        }
        let (me, mut revoked_conn) = (self.mls.aid.clone(), None);
        for c in storage::conversations(&self.conn)?
            .into_iter()
            .chain(storage::account_conversation(&self.conn)?)
            .filter(|c| c.is_secured())
        {
            let group = GroupId::from_slice(c.group_id.as_deref().unwrap_or_default());
            if !self
                .mls
                .leaf_devices(&group)?
                .iter()
                .any(|(_, pk)| pk == device_pk)
            {
                continue;
            }
            let commit = self.mls.remove_device(&group, device_pk)?;
            if c.kind.is_group() {
                storage::add_commit(&self.conn, c.id, &commit)?;
                self.sync_members(&c, &group)?;
            }
            self.own_group(&group, &c);
            if c.kind.is_group() {
                self.forward(&c, &commit, None, emit);
            } else if let Some(peer) = c.peer_aid.as_deref() {
                for conn in self.conns_of(peer) {
                    if self.send(conn, Frame::Mls(commit.clone())).is_err() {
                        self.closed(conn, emit);
                    }
                }
            }
            for conn in self.conns_of(&me) {
                if self.conns[&conn].device.as_deref() == Some(device_pk) {
                    // Исключённый коммит не прочтёт — говорим сами (из каждой группы).
                    let _ = self.send(
                        conn,
                        Frame::GroupRemoved {
                            group: group.as_slice().to_vec(),
                        },
                    );
                    revoked_conn = Some(conn);
                } else if self.send(conn, Frame::Mls(commit.clone())).is_err() {
                    self.closed(conn, emit);
                }
            }
        }
        // Соединение — после всех извещений.
        if let Some(conn) = revoked_conn {
            self.closed(conn, emit);
        }
        storage::revoke_own_device(&self.conn, device_pk)?;
        emit(EventData::Notice(format!(
            "Устройство {} отозвано",
            crate::identity::short_id(device_pk)
        )));
        Ok(())
    }

    /// Ответ на приветствие знакомого, потерявшего базу: свежий KeyPackage.
    /// Отозвать устройство собеседника: лист с его ключом уходит из диалога и
    /// из всех общих групп (коммит остальным устройствам), соединение с ним
    /// рвётся, в базе — «отозвано».
    fn revoke_device(
        &mut self,
        conversation_id: i64,
        device_pk: &[u8],
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        let conv = storage::conversation(&self.conn, conversation_id)?
            .ok_or_else(|| Error::NotFound(format!("чат {conversation_id}")))?;
        let (peer, mut revoked_conn) = (
            conv.peer_aid
                .clone()
                .ok_or_else(|| Error::Invalid("это не личный чат".into()))?,
            None,
        );
        // Уже отозвано его же аккаунтом (видели коммит) — ничего не исключаем.
        // ponytail: одновременный отзыв с двух сторон раскалывает группу MLS (у
        // OpenMLS нет отката эпохи); окно закрыто флагом «отозвано», при
        // симметричном NAT/таймауте — пересоздание диалога по приглашению.
        if storage::peer_devices(&self.conn, conversation_id)?
            .iter()
            .any(|d| d.revoked && d.device_pk == device_pk)
        {
            return Ok(());
        }
        for c in storage::conversations(&self.conn)?
            .into_iter()
            .filter(|c| c.is_secured() && (c.id == conv.id || c.kind.is_group()))
        {
            let group = GroupId::from_slice(c.group_id.as_deref().unwrap_or_default());
            if !self
                .mls
                .leaf_devices(&group)?
                .iter()
                .any(|(_, pk)| pk == device_pk)
            {
                continue;
            }
            let commit = self.mls.remove_device(&group, device_pk)?;
            if c.kind.is_group() {
                storage::add_commit(&self.conn, c.id, &commit)?;
                self.sync_members(&c, &group)?;
            }
            self.own_group(&group, &c);
            for conn in self.conns_of(&peer) {
                if self.conns[&conn].device.as_deref() == Some(device_pk) {
                    // Исключённый коммит не прочтёт — говорим сами (из каждой группы).
                    let _ = self.send(
                        conn,
                        Frame::GroupRemoved {
                            group: group.as_slice().to_vec(),
                        },
                    );
                    revoked_conn = Some(conn);
                } else if self.send(conn, Frame::Mls(commit.clone())).is_err() {
                    self.closed(conn, emit);
                }
            }
        }
        if let Some(conn) = revoked_conn {
            self.closed(conn, emit);
        }
        storage::revoke_device(&self.conn, conversation_id, device_pk, self.now())?;
        emit(EventData::Notice(format!(
            "У «{}» отозвано устройство {}",
            conv.title,
            crate::identity::short_id(device_pk)
        )));
        emit(EventData::ConversationUpdated(conv));
        Ok(())
    }

    /// Состав диалога изменился (коммит или Welcome с уже несколькими листами):
    /// новые устройства собеседника запоминаем, пропавшие — «отозваны».
    fn membership_changed(
        &mut self,
        conv: &Conversation,
        group: &GroupId,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        let Some(peer) = conv.peer_aid.as_deref() else {
            return Ok(());
        };
        let now = self.now();
        let leaves = self.mls.leaf_devices(group)?;
        for (aid, pk) in leaves.iter().filter(|(a, _)| a.as_slice() == peer) {
            if storage::device_pk_known(&self.conn, conv.id, pk)? {
                continue;
            }
            if let Some(n) = storage::note_device_row(&self.conn, conv.id, aid, pk, pk, now)?
                && n > 1
            {
                emit(EventData::Notice(format!(
                    "У «{}» новое устройство (всего {n})",
                    conv.title
                )));
            }
        }
        for d in storage::peer_devices(&self.conn, conv.id)? {
            if d.revoked || leaves.iter().any(|(_, pk)| pk == &d.device_pk) {
                continue;
            }
            storage::revoke_device(&self.conn, conv.id, &d.device_pk, now)?;
            for c in self.conns_of(peer) {
                if self.conns[&c].device.as_deref() == Some(d.device_pk.as_slice()) {
                    // Само оно коммит не прочтёт: говорим ему и рвём.
                    let g = conv.group_id.clone().unwrap_or_default();
                    let _ = self.send(c, Frame::GroupRemoved { group: g });
                    self.closed(c, emit);
                }
            }
            emit(EventData::Notice(format!(
                "У «{}» отозвано устройство {}",
                conv.title,
                crate::identity::short_id(&d.device_pk)
            )));
        }
        Ok(())
    }

    /// Ответ на приветствие знакомого, потерявшего базу: свежий KeyPackage.
    fn fresh_key_package(
        &mut self,
        conn_id: u64,
        hello: &Hello,
        root: &[u8],
        name: &str,
    ) -> Result<()> {
        let credential = self.check_hello(hello, root)?;
        let bound = self.conns[&conn_id]
            .peer
            .clone()
            .ok_or_else(|| Error::Net("второе приветствие до рукопожатия".into()))?;
        if bound != hello.aid {
            return Err(Error::Net("другой собеседник на соединении".into()));
        }
        let call_back = self.conns[&conn_id].call_back.clone();
        self.send_key_package(
            conn_id,
            hello.aid.clone(),
            storage::clean_name(name),
            root.to_vec(),
            credential,
            call_back,
            false,
        )
    }

    /// Отдать звонившему наш KeyPackage (лист подписан ключом устройства из
    /// `credential`) и запомнить, кому; ждём Welcome.
    #[allow(clippy::too_many_arguments)]
    fn send_key_package(
        &mut self,
        conn_id: u64,
        aid: Vec<u8>,
        name: String,
        root: Vec<u8>,
        credential: DeviceCredential,
        call_back: Option<String>,
        secured: bool,
    ) -> Result<()> {
        let kp = self.mls.key_package()?;
        let (my_root, my_credential) = (self.mls.root().to_vec(), self.mls.credential_bytes());
        self.send(
            conn_id,
            Frame::KeyPackage {
                aid: self.mls.aid.clone(),
                name: self.name(),
                kp,
                root: my_root,
                credential: my_credential,
            },
        )?;
        let conn = self.conns.get_mut(&conn_id).expect("проверили выше");
        conn.hello = Some(HelloPeer {
            aid,
            name,
            root,
            credential,
        });
        conn.call_back = call_back;
        conn.duel = !secured;
        Ok(())
    }

    /// У контакта другое устройство, чем при знакомстве: ключи верные (креденшел
    /// подписан тем же корневым ключом), но пользователю стоит знать.
    /// Ключ устройства собеседника, доказанный по этому соединению.
    fn set_device(&mut self, conn_id: u64, device_pk: &[u8]) {
        if let Some(c) = self.conns.get_mut(&conn_id) {
            c.device = Some(device_pk.to_vec());
        }
    }

    /// Устройство собеседника увидено: запомнить; новое — сказать пользователю
    /// (это событие безопасности: у знакомого появился новый ключ устройства).
    fn note_device(
        &self,
        conv: &Conversation,
        credential: &DeviceCredential,
        emit: &mut impl FnMut(EventData),
    ) {
        match storage::note_device(&self.conn, conv.id, credential, self.now()) {
            // Первое устройство — знакомство, а не событие; о втором и дальше — говорим.
            Ok(Some(n)) if n > 1 => emit(EventData::Notice(format!(
                "У «{}» новое устройство (всего {n})",
                conv.title
            ))),
            Ok(_) => {}
            Err(e) => trace(format!("устройство не записано: {e}")),
        }
    }

    /// «Информация о контакте».
    fn contact(&mut self, conversation_id: i64) -> Result<ContactInfo> {
        let conv = storage::conversation(&self.conn, conversation_id)?
            .ok_or_else(|| Error::NotFound(format!("чат {conversation_id}")))?;
        let peer_aid = conv.peer_aid.as_deref().unwrap_or_default();
        // Код безопасности — по всем листам диалога, пока диалог есть.
        let safety_code = match conv.group_id.as_deref() {
            Some(g) => self.mls.safety_code(&GroupId::from_slice(g))?,
            None => crate::identity::safety_code(&self.mls.aid, peer_aid),
        };
        let devices = storage::peer_devices(&self.conn, conversation_id)?
            .into_iter()
            .map(|d| {
                let online = self
                    .conns_of(peer_aid)
                    .iter()
                    .any(|c| self.conns[c].device.as_deref() == Some(d.device_pk.as_slice()));
                DeviceInfo {
                    short_id: crate::identity::short_id(&d.device_pk),
                    device_pk: d.device_pk,
                    revoked: d.revoked,
                    online,
                }
            })
            .collect();
        Ok(ContactInfo {
            devices,
            safety_code,
            conversation_id,
            title: conv.title,
            online: conv
                .peer_aid
                .as_ref()
                .is_some_and(|aid| self.conn_for(aid).is_some()),
            short_id: crate::identity::short_id(peer_aid),
            device: conv
                .peer_device
                .as_deref()
                .map(crate::identity::short_id)
                .unwrap_or_default(),
            address: conv.address,
            trust: conv.trust,
            blocked: conv.blocked,
        })
    }

    fn send(&mut self, conn_id: u64, frame: Frame) -> Result<()> {
        let conn = self
            .conns
            .get_mut(&conn_id)
            .ok_or_else(|| Error::Net("соединение закрыто".into()))?;
        conn.last = Instant::now();
        net::write(&mut conn.writer, &frame).map_err(net_err)
    }

    /// Проверенное соединение с собеседником.
    fn conn_for(&self, aid: &[u8]) -> Option<u64> {
        self.conns
            .iter()
            .find(|(_, c)| c.verified && !c.superseded && c.peer.as_deref() == Some(aid))
            .map(|(id, _)| *id)
    }

    /// Все проверенные соединения с аккаунтом — по одному на устройство.
    fn conns_of(&self, aid: &[u8]) -> Vec<u64> {
        self.conns
            .iter()
            .filter(|(_, c)| c.verified && !c.superseded && c.peer.as_deref() == Some(aid))
            .map(|(id, _)| *id)
            .collect()
    }

    /// Служебный кадр собеседнику чата — по проверенным соединениям, каждому
    /// устройству аккаунта (прочитано и «печатает» — общие для аккаунта).
    fn send_to(&mut self, conv: &Conversation, frame: Frame) -> Result<()> {
        let Some(aid) = conv.peer_aid.as_deref() else {
            return Ok(());
        };
        let mut last = Ok(());
        for conn_id in self.conns_of(aid) {
            last = self.send(conn_id, frame.clone());
        }
        last
    }

    /// Чат проверенного соединения.
    fn conv_of(&self, conn_id: u64) -> Result<Option<Conversation>> {
        let Some(peer) = self
            .conns
            .get(&conn_id)
            .filter(|c| c.verified)
            .and_then(|c| c.peer.clone())
        else {
            return Ok(None);
        };
        storage::conversation_by_aid(&self.conn, &peer)
    }

    /// Соединение есть, но рукопожатие ещё не дошло до проверки.
    fn conn_pending(&self, aid: &[u8]) -> bool {
        self.conns
            .values()
            .any(|c| !c.superseded && c.peer.as_deref() == Some(aid))
    }

    /// Ping звонящего: ответ доказывает, что собеседник владеет ключами группы.
    fn challenge(&mut self, conn_id: u64, conv: &Conversation) -> Result<()> {
        let group = GroupId::from_slice(conv.group_id.as_deref().unwrap_or_default());
        let n = self.now();
        let ping = self.mls.encrypt(&group, &App::Ping { n })?;
        let conn = self.conns.get_mut(&conn_id).expect("соединение есть");
        conn.ping = Some(n);
        conn.ping_at = Some(Instant::now());
        self.send(conn_id, Frame::Mls(ping))
    }

    fn verified(
        &mut self,
        conn_id: u64,
        conv: &Conversation,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        let conn = self.conns.get_mut(&conn_id).expect("соединение есть");
        let first = !conn.verified;
        conn.verified = true;
        // Direct P2P когда можно (ADR‑033): проверенный прямой канал заменяет
        // канал релея тому же устройству; канал релея при живом прямом — лишний.
        let (direct, peer, device) = (
            conn.remote != "релей",
            conn.peer.clone(),
            conn.device.clone(),
        );
        if first && direct {
            self.knobs
                .direct_handshakes
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let mut redundant = Vec::new();
        for (&id, c) in self.conns.iter() {
            if id == conn_id
                || c.superseded
                || !c.verified
                || c.peer != peer
                || !c.same_device(device.as_deref())
            {
                continue;
            }
            // Прямой проверен — релейный и второй прямой лишние; релейный
            // проверен, а прямой уже есть — лишний он сам.
            if direct || c.remote == "релей" {
                redundant.push(id);
            } else {
                redundant.push(conn_id);
                break;
            }
        }
        for id in redundant {
            trace(format!(
                "соединение {id}: лишнее — тем же устройством есть прямое"
            ));
            self.supersede(id);
        }
        {
            // Свои устройства в сети, но не в этой группе (чат создан без них) —
            // добавляем; ждавший проверенного соединения перезаход — тоже.
            self.sync_own_leaves(conv, emit)?;
            // «Группа аккаунта» проверена (в т.ч. после долгого офлайна) —
            // спрашиваем свои, что было после наших последних сообщений.
            if conv.kind == ConversationKind::Account
                && let Err(e) = self.send_to_own(
                    &App::SyncNeed {
                        marks: self.marks()?,
                    },
                    emit,
                )
            {
                trace(format!("запрос догона не ушёл: {e}"));
            }
            let group = GroupId::from_slice(conv.group_id.as_deref().unwrap_or_default());
            if self.rejoin_waiting.contains(&group) {
                let r = self.try_rejoin(&group, None, emit);
                trace(format!("перезаход после проверки соединения: {r:?}"));
            }
        }
        if first && let Some(peer) = conv.peer_aid.clone() {
            self.online(conv, true, emit);
            self.flush(conv, emit)?;
            // Звонок, который ждал соединения, — теперь звонит.
            self.call_dialing(&peer, emit)?;
            // Ждал добавления в группу — добавляем.
            self.run_deferred_adds(Some(&peer), emit);
            // Дочитать вложения, оборванные прошлым соединением.
            self.pull_files(conv, conn_id, None)?;
            // Общие группы: коммиты и недоставленное — опоздавшему.
            self.flush_shared_groups(&peer, conn_id, emit)?;
        }
        Ok(())
    }

    /// Соединение принадлежит собеседнику этого чата.
    fn bind(&mut self, conn_id: u64, conv: &Conversation) {
        self.own_group(
            &GroupId::from_slice(conv.group_id.as_deref().unwrap_or_default()),
            conv,
        );
        if let Some(conn) = self.conns.get_mut(&conn_id) {
            // Для «группы аккаунта» собеседник — сам аккаунт: свои устройства.
            conn.peer = conv
                .peer_aid
                .clone()
                .or_else(|| (conv.kind == ConversationKind::Account).then(|| self.mls.aid.clone()));
            conn.hello = None;
        }
    }

    /// Старая группа того же чата больше не нужна.
    fn own_group(&mut self, group: &GroupId, conv: &Conversation) {
        self.groups.retain(|_, id| *id != conv.id);
        self.groups.insert(group.clone(), conv.id);
    }

    fn online(&self, conv: &Conversation, online: bool, emit: &mut impl FnMut(EventData)) {
        emit(EventData::Presence {
            conversation_id: conv.id,
            online,
        });
    }

    /// Своё сообщение: строка в базе и место в очереди — в одной транзакции, затем
    /// по проводу. Не ушло — останется в очереди и уйдёт при следующем соединении.
    fn send_message(
        &mut self,
        conversation_id: i64,
        text: &str,
        reply_to: Option<i64>,
        forwarded_from: Option<&str>,
        emit: &mut impl FnMut(EventData),
    ) -> Result<Message> {
        let mut conv = storage::conversation(&self.conn, conversation_id)?
            .ok_or_else(|| Error::NotFound(format!("чат {conversation_id}")))?;
        if conv.blocked {
            return Err(Error::Invalid(format!(
                "«{}» заблокирован — разблокируйте, чтобы писать",
                conv.title
            )));
        }
        // Ответить незнакомцу — значит принять его.
        if !conv.accepted {
            conv = storage::accept_request(&self.conn, conv.id)?;
            emit(EventData::ConversationUpdated(conv.clone()));
        }
        if !conv.is_secured() {
            let m = insert_outgoing(
                &self.conn,
                conversation_id,
                text,
                reply_to,
                forwarded_from,
                self.now(),
                None,
            )?;
            emit(EventData::MessageAdded(m.clone()));
            return Ok(m);
        }
        let tx = self.conn.unchecked_transaction()?;
        let m = insert_outgoing(
            &tx,
            conversation_id,
            text,
            reply_to,
            forwarded_from,
            self.now(),
            None,
        )?;
        storage::set_outbox_state(&tx, m.id, OutboxState::Encrypted)?;
        tx.commit()?;
        let m = storage::message(&self.conn, m.id)?
            .ok_or_else(|| Error::NotFound(format!("сообщение {}", m.id)))?;
        emit(EventData::MessageAdded(m.clone()));
        self.hit("send:stored");
        self.dispatch(&conv, &m, emit)?;
        Ok(m)
    }

    /// Вложение: открытый файл шифруется одноразовым ключом и ложится на диск тем
    /// же шифротекстом, что по проводу; ключ приезжает собеседнику внутри MLS, а
    /// сам файл он качает окнами. Дальше — как текст: сообщение в очереди.
    fn send_file(
        &mut self,
        conversation_id: i64,
        name: String,
        mut plain: Vec<u8>,
        text: &str,
        emit: &mut impl FnMut(EventData),
    ) -> Result<Message> {
        if plain.is_empty() {
            return Err(Error::Invalid("файл пуст".into()));
        }
        if plain.len() as u64 > MAX_FILE {
            return Err(Error::Invalid(format!(
                "файл больше {} МиБ",
                MAX_FILE / (1024 * 1024)
            )));
        }
        let mut conv = storage::conversation(&self.conn, conversation_id)?
            .ok_or_else(|| Error::NotFound(format!("чат {conversation_id}")))?;
        if conv.blocked {
            return Err(Error::Invalid(format!(
                "«{}» заблокирован — разблокируйте, чтобы писать",
                conv.title
            )));
        }
        if !conv.accepted {
            conv = storage::accept_request(&self.conn, conv.id)?;
            emit(EventData::ConversationUpdated(conv.clone()));
        }
        let (mut key, mut nonce) = ([0u8; 32], [0u8; 12]);
        getrandom::fill(&mut key).map_err(|e| Error::Invalid(format!("ключ файла: {e}")))?;
        getrandom::fill(&mut nonce).map_err(|e| Error::Invalid(format!("nonce файла: {e}")))?;
        // Фото пересобирается в JPEG, если большое; не вышло — уходит как есть.
        let mut name = name;
        match crate::photo::compress(&name, &plain) {
            Ok(Some((rebuilt_name, rebuilt))) => {
                name = rebuilt_name;
                plain = rebuilt;
            }
            Ok(None) => {}
            Err(e) => trace(format!("фото не сжато: {e}")),
        }
        // Шифруется на месте в том же буфере: 100 МиБ — это 100 МиБ, а не дважды.
        let len = plain.len() as u64;
        let sha256 = Sha256::digest(&plain).to_vec();
        // Длительность голосового — из открытого содержимого (потом оно шифруется).
        let lower = name.to_lowercase();
        let voice_ms = crate::voice::is_voice(&lower)
            .then(|| crate::voice::decode(&plain).ok())
            .flatten()
            .map(|(ulaw, rate)| crate::voice::duration_ms(ulaw.len(), rate));
        let tag = ChaCha20Poly1305::new(Key::from_slice(&key))
            .encrypt_in_place_detached(Nonce::from_slice(&nonce), b"", &mut plain)
            .map_err(|e| Error::Invalid(format!("шифрование файла: {e}")))?;
        plain.extend_from_slice(&tag);

        let kind = if crate::voice::is_voice(&lower) {
            FileKind::Voice
        } else if ["png", "jpg", "jpeg", "gif", "webp", "bmp"]
            .iter()
            .any(|ext| lower.ends_with(&format!(".{ext}")))
        {
            FileKind::Image
        } else {
            FileKind::Doc
        };
        let duration_ms = match kind {
            FileKind::Voice => voice_ms,
            _ => None,
        };
        let attachment = Attachment {
            name,
            size: storage::human_len(len),
            kind,
            duration_ms,
        };
        let tx = self.conn.unchecked_transaction()?;
        let m = insert_outgoing(
            &tx,
            conversation_id,
            text,
            None,
            None,
            self.now(),
            Some(&attachment),
        )?;
        storage::insert_file(
            &tx,
            m.id,
            &key,
            &nonce,
            &sha256,
            len,
            // Своё вложение целиком на диске — как шифротекст.
            (len + storage::TAG_LEN) as i64,
        )?;
        if conv.is_secured() {
            storage::set_outbox_state(&tx, m.id, OutboxState::Encrypted)?;
        }
        tx.commit()?;
        let path = self.file_path(m.id);
        if let Err(e) = std::fs::write(&path, &plain) {
            let _ = storage::delete(&self.conn, m.id);
            return Err(e.into());
        }
        plain.fill(0);
        let m = storage::message(&self.conn, m.id)?
            .ok_or_else(|| Error::NotFound(format!("сообщение {}", m.id)))?;
        emit(EventData::MessageAdded(m.clone()));
        self.hit("send:stored");
        if conv.is_secured() {
            self.dispatch(&conv, &m, emit)?;
        }
        Ok(m)
    }

    /// Сообщение записано: по соединению, когда рукопожатие дошло до проверки;
    /// звонком по адресу — когда собеседник не в сети. В группе — всем, с кем
    /// соединены (остальные получат пересылкой или при подключении).
    fn dispatch(
        &mut self,
        conv: &Conversation,
        m: &Message,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        if conv.kind.is_group() {
            let wire = self.ciphertext(conv, m)?;
            self.forward(conv, &wire, None, emit);
            // Кому не доставили по соединению — заберут из спула релея.
            self.spool_group(conv, m.id, &wire);
            self.hit("send:written");
            return self.sent(m.id, emit);
        }
        // Каждому устройству собеседника — у каждого свой лист; достаточно, если
        // ушло хотя бы по одному соединению (остальным — по их появлении).
        let conns = conv
            .peer_aid
            .as_deref()
            .map(|aid| self.conns_of(aid))
            .unwrap_or_default();
        if !conns.is_empty() {
            let wire = self.ciphertext(conv, m)?;
            let mut gone = false;
            for conn_id in conns {
                match self.send(conn_id, Frame::Mls(wire.clone())) {
                    Ok(()) => gone = true,
                    Err(e) => {
                        eprintln!("nodus: сообщение не ушло: {e}");
                        self.closed(conn_id, emit);
                    }
                }
            }
            // Своим другим устройствам — копию (их история живёт).
            self.send_siblings(&wire, emit);
            if gone {
                self.hit("send:written");
                self.sent(m.id, emit)?;
            }
        } else if conv
            .peer_aid
            .as_ref()
            .is_some_and(|aid| self.conn_pending(aid))
        {
            // Рукопожатие идёт: сообщение уйдёт, как только собеседник проверен.
        } else {
            // Соединения нет: через релей (нет у релея — в спул и по адресу), иначе по адресу.
            let (aid, address) = (conv.peer_aid.clone(), conv.address.clone());
            self.reach(aid.as_deref().unwrap_or_default(), address.as_deref(), emit);
        }
        Ok(())
    }

    /// Шифротекст сообщения для чата: тот же текст — тот же смысл на том конце;
    /// у вложения вместо текста — имя, размер и одноразовый ключ файла.
    fn ciphertext(&mut self, conv: &Conversation, m: &Message) -> Result<Vec<u8>> {
        let group = GroupId::from_slice(conv.group_id.as_deref().unwrap_or_default());
        if conv.kind.is_group() && self.mls.aids(&group).is_err() {
            return Err(Error::Invalid(
                "Вы исключены из этой группы — попросите участников добавить вас снова".into(),
            ));
        }
        let app = match storage::file_meta(&self.conn, m.id)? {
            Some(f) => App::File {
                id: m.id,
                text: m.text.clone(),
                name: m
                    .attachment
                    .as_ref()
                    .map_or("", |a| a.name.as_str())
                    .to_owned(),
                kind: m.attachment.as_ref().map_or(0, |a| match a.kind {
                    FileKind::Doc => 0,
                    FileKind::Image => 1,
                    FileKind::Voice => 2,
                }),
                duration_ms: m
                    .attachment
                    .as_ref()
                    .and_then(|a| a.duration_ms)
                    .unwrap_or(0),
                len: f.len,
                key: f.key,
                nonce: f.nonce,
                sha256: f.sha256,
            },
            None => App::Text {
                id: m.id,
                text: m.text.clone(),
                edited: m.edited,
                forwarded_from: m.forwarded_from.clone(),
            },
        };
        self.mls.encrypt(&group, &app)
    }

    /// Сообщение ещё не доставлено (или сдано): снова в очереди, счётчик
    /// попыток с нуля; уходит при первом же соединении.
    fn requeue(&mut self, m: &Message, emit: &mut impl FnMut(EventData)) -> Result<()> {
        let Some(conv) = storage::conversation(&self.conn, m.conversation_id)? else {
            return Ok(());
        };
        if !conv.is_secured() {
            return Ok(());
        }
        storage::requeue_outbox(&self.conn, m.id)?;
        if let Some(m) = storage::message(&self.conn, m.id)? {
            emit(EventData::MessageUpdated(m));
        }
        if conv.kind.is_group() {
            let m = storage::message(&self.conn, m.id)?
                .ok_or_else(|| Error::NotFound(format!("сообщение {}", m.id)))?;
            return self.retry_group(&conv, &m, emit);
        }
        self.flush(&conv, emit)
    }

    /// Всё, что ещё не подтверждено, — по соединению; повторы собеседник
    /// отбрасывает по номеру сообщения и подтверждает снова.
    fn flush(&mut self, conv: &Conversation, emit: &mut impl FnMut(EventData)) -> Result<()> {
        let Some(aid) = &conv.peer_aid else {
            return Ok(());
        };
        let conns = self.conns_of(aid);
        if conns.is_empty() {
            return Ok(());
        }
        let mut ids = storage::pending_outbox(&self.conn, conv.id)?;
        // Лежащее в спуле релея — тоже: по соединению быстрее, повторы отбрасываются.
        ids.extend(storage::stored_outbox(&self.conn, conv.id)?);
        for id in ids {
            let Some(m) = storage::message(&self.conn, id)? else {
                continue;
            };
            for c in &conns {
                self.transmit(conv, &m, *c, emit)?;
            }
            self.hit("send:written");
            self.sent(id, emit)?;
        }
        Ok(())
    }

    /// Наступил срок повтора: по живому соединению — ещё раз новым шифротекстом
    /// (квитанция могла потеряться), после MAX_ATTEMPTS — «не отправлено».
    fn retry_due(&mut self, emit: &mut impl FnMut(EventData)) -> Result<()> {
        if self.network_changed() {
            trace("сеть изменилась: переподключаемся");
            let ids: Vec<u64> = self.conns.keys().copied().collect();
            for id in ids {
                self.closed(id, emit);
            }
            self.drop_relay();
            self.relay_retry = Some(Instant::now());
        }
        // Ссылка привязки живёт, пока показан QR: 10 минут.
        if self
            .pairing
            .as_ref()
            .is_some_and(|p| p.at.elapsed() > Duration::from_secs(600))
        {
            self.pairing = None;
            if let Some((conn, _, _)) = self.pair_request.take() {
                let _ = self.send(conn, Frame::PairDeny);
                self.closed(conn, emit);
            }
        }
        // Новое устройство: повторяем запрос, пока старое не ответило.
        self.pairing_dial(emit);
        self.rejoin_requested(emit);
        // Рукопожатие не завершилось за 15 секунд (baseline §6) — закрываем.
        let stale: Vec<u64> = self
            .conns
            .iter()
            .filter(|(_, c)| !c.ready && c.since.elapsed() > HANDSHAKE_TIMEOUT)
            .map(|(id, _)| *id)
            .collect();
        for id in stale {
            trace(format!(
                "соединение {id}: рукопожатие не завершилось за 15 с"
            ));
            self.closed(id, emit);
        }
        // Звонок без ответа дольше минуты — кладём трубку.
        let unanswered: Vec<i64> = self
            .calls
            .iter()
            .filter(|(_, c)| {
                matches!(c.state, CallState::Outgoing | CallState::Ringing)
                    && c.since.elapsed() > CALL_RING_TIMEOUT
            })
            .map(|(id, _)| *id)
            .collect();
        for id in unanswered {
            self.call_end(id, true, emit);
        }
        // Дозвон не сложился за 20 с — «не дозвонились», собеседнику говорить нечего.
        let unreachable: Vec<i64> = self
            .calls
            .iter()
            .filter(|(_, c)| c.state == CallState::Dialing && c.since.elapsed() > CALL_DIAL_TIMEOUT)
            .map(|(id, _)| *id)
            .collect();
        for id in unreachable {
            emit(EventData::Notice(
                "Не дозвонились: собеседник не в сети — попробуйте позже".into(),
            ));
            self.call_end(id, false, emit);
        }
        self.probe_direct(emit)?;
        // Прямые соединения без кадров дольше 30 с — Ping внутри MLS; без Pong 90 с — мертво.
        let (mut probe, mut dead) = (Vec::new(), Vec::new());
        for (id, c) in self.conns.iter() {
            if !c.verified || c.superseded {
                continue;
            }
            if c.ping.is_none() && c.last.elapsed() > KEEPALIVE_EVERY {
                probe.push(*id);
            } else if c.ping.is_some() && c.ping_at.is_some_and(|t| t.elapsed() > KEEPALIVE_DEAD) {
                dead.push(*id);
            }
        }
        for id in probe {
            if let Some(conv) = self.conv_of(id)? {
                let _ = self.challenge(id, &conv);
            }
        }
        for id in dead {
            trace(format!("соединение {id}: нет ответа 90 с — закрываем"));
            self.closed(id, emit);
        }
        // Релей: регистрация не завершилась — заново; пропало — переподключение по таймеру.
        if self.relay_addr.is_some() {
            let stale = self.relay.as_ref().is_some_and(|r| {
                !r.ready
                    && self
                        .relay_since
                        .is_some_and(|t| t.elapsed() > HANDSHAKE_TIMEOUT)
            });
            if stale {
                trace("релей: регистрация не завершилась за 15 с — заново");
                self.drop_relay();
                self.relay_rotate();
                self.relay_retry = Some(Instant::now() + Duration::from_secs(5));
            }
            if !self.relay_dialing
                && self.relay.is_none()
                && self.relay_retry.is_none_or(|t| t <= Instant::now())
            {
                self.relay_connect();
            }
        }
        if !self.conns.values().any(|c| c.verified) {
            return Ok(());
        }
        for (id, conversation_id, attempts) in storage::due_outbox(&self.conn, self.now())? {
            let conv = storage::conversation(&self.conn, conversation_id)?;
            // Группа не сдаётся: кому не доставлено и кто в сети — тем fresh шифротекст.
            if let Some(g) = conv.as_ref().filter(|g| g.kind.is_group()) {
                if let Some(m) = storage::message(&self.conn, id)? {
                    self.retry_group(g, &m, emit)?;
                }
                continue;
            }
            let Some(conn_id) = conv
                .as_ref()
                .and_then(|c| c.peer_aid.as_ref())
                .and_then(|aid| self.conn_for(aid))
            else {
                continue;
            };
            let Some(m) = storage::message(&self.conn, id)? else {
                continue;
            };
            if attempts >= MAX_ATTEMPTS {
                storage::expire_outbox(&self.conn, id)?;
                emit(EventData::MessageUpdated(
                    storage::message(&self.conn, id)?.unwrap_or(m),
                ));
                continue;
            }
            if self
                .transmit(conv.as_ref().expect("чат есть"), &m, conn_id, emit)
                .is_err()
            {
                self.closed(conn_id, emit);
                return Ok(());
            }
            self.sent(id, emit)?;
        }
        Ok(())
    }

    /// Шифротекст сообщения — всегда свежий: OpenMLS не расшифровывает повтор
    /// того же (секрет поколения удаляется при использовании), поэтому
    /// шифротекст в базе не хранится, а при повторе создаётся заново.
    fn transmit(
        &mut self,
        conv: &Conversation,
        m: &Message,
        conn_id: u64,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        let wire = self.ciphertext(conv, m)?;
        // Первая отправка (не повтор) — копия своим устройствам.
        if m.state != Some(OutboxState::SentToPeer) {
            self.send_siblings(&wire, emit);
        }
        self.send(conn_id, Frame::Mls(wire))
    }

    /// Шифротекст личного чата — своим другим устройствам (по проверенным
    /// соединениям с ними).
    fn send_siblings(&mut self, wire: &[u8], emit: &mut impl FnMut(EventData)) {
        let me = self.mls.aid.clone();
        for c in self.conns_of(&me) {
            if self.send(c, Frame::Mls(wire.to_vec())).is_err() {
                self.closed(c, emit);
            }
        }
    }

    /// Трассировка с именем устройства (в тестах несколько движков пишут в один stderr).
    fn t(&self, msg: impl std::fmt::Display) {
        if std::env::var_os("NODUS_TRACE").is_some() {
            eprintln!(
                "nodus[{}]: {msg}",
                crate::identity::short_id(&self.mls.device().device_pk)
            );
        }
    }

    fn now(&self) -> i64 {
        now_ms()
            + self
                .knobs
                .clock_offset_ms
                .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Точка сбоя: паника, если назначена; `false` — шаг в ней пропускают.
    fn hit(&self, point: &str) -> bool {
        self.knobs.hit(point)
    }

    /// Чат изменился — обновлённая строка в ответ и событием.
    fn touch(&mut self, conversation_id: i64, emit: &mut impl FnMut(EventData)) -> Result<Reply> {
        let conv = storage::conversation(&self.conn, conversation_id)?
            .ok_or_else(|| Error::NotFound(format!("чат {conversation_id}")))?;
        emit(EventData::ConversationUpdated(conv.clone()));
        Ok(Reply::Conversation(conv))
    }

    /// Правка (`edit`) или удаление своего сообщения, которое уже у собеседника,
    /// уходит ему же внутрь MLS.
    /// ponytail: только при живом проверенном соединении; офлайн правка остаётся
    /// локальной, пока не появится стойкая очередь (M4).
    fn sync_change(
        &mut self,
        m: &Message,
        edit: bool,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        let Some(conv) = storage::conversation(&self.conn, m.conversation_id)? else {
            return Ok(());
        };
        // Правка недоставленного уже вернула сообщение в очередь (requeue);
        // удаление уходит всегда — на том конце сообщения может не быть.
        if !conv.is_secured()
            || (edit
                && !matches!(
                    m.state,
                    Some(OutboxState::SentToPeer | OutboxState::AckedByRecipient)
                ))
        {
            return Ok(());
        }
        let group = GroupId::from_slice(conv.group_id.as_deref().unwrap_or_default());
        let app = if edit {
            App::Edit {
                id: m.id,
                text: m.text.clone(),
            }
        } else {
            App::Delete { id: m.id }
        };
        let wire = self.mls.encrypt(&group, &app)?;
        if conv.kind.is_group() {
            self.forward(&conv, &wire, None, emit);
            return Ok(());
        }
        // Каждому устройству собеседника — у каждого свой лист.
        for conn_id in conv
            .peer_aid
            .as_deref()
            .map(|aid| self.conns_of(aid))
            .unwrap_or_default()
        {
            if self.send(conn_id, Frame::Mls(wire.clone())).is_err() {
                self.closed(conn_id, emit);
            }
        }
        Ok(())
    }

    // --- Группы (ADR‑027) --------------------------------------------------------

    /// Спросить свежие KeyPackage у участников; по ответам всех — группа.
    fn collect_key_packages(
        &mut self,
        name: String,
        group: Option<i64>,
        members: Vec<i64>,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        let mut list = Vec::new();
        for id in members {
            let conv = storage::conversation(&self.conn, id)?
                .ok_or_else(|| Error::NotFound(format!("чат {id}")))?;
            let aid = conv
                .peer_aid
                .clone()
                .filter(|_| conv.is_secured())
                .ok_or_else(|| {
                    Error::Invalid(format!("«{}» — ещё не защищённый чат", conv.title))
                })?;
            if list.iter().any(|(_, a)| a == &aid) {
                continue;
            }
            let Some(conn_id) = self.conn_for(&aid) else {
                // Офлайн‑участник — добавим, когда появится (`run_deferred_adds`);
                // новую группу при этом создаём без него (группа 0 до её создания).
                let group = group.unwrap_or(GROUP_BEING_CREATED);
                if !self
                    .deferred_adds
                    .iter()
                    .any(|(g, _, a)| *g == group && *a == aid)
                {
                    self.deferred_adds.push((group, id, aid.clone()));
                }
                emit(EventData::Notice(format!(
                    "«{}» не в сети — добавим в группу, когда появится",
                    conv.title
                )));
                continue;
            };
            self.send(conn_id, Frame::GroupKeyPackageAsk)?;
            list.push((id, aid));
        }
        if list.is_empty() {
            // Все выбранные — офлайн: в готовую группу им место найдётся позже,
            // новую же создать не из кого — откладывать нечего.
            self.deferred_adds
                .retain(|(g, ..)| *g != GROUP_BEING_CREATED);
            if !self.deferred_adds.is_empty() && group.is_some() {
                return Ok(());
            }
            return Err(Error::Invalid(
                "все выбранные не в сети: группа собирается из тех, кто в сети сейчас".into(),
            ));
        }
        self.pending_group = Some(PendingGroup {
            name,
            group,
            members: list,
            kps: Vec::new(),
        });
        Ok(())
    }

    /// Все KeyPackage на руках: группа создана или пополнена, Welcome — новым.
    fn finish_group(&mut self, p: PendingGroup, emit: &mut impl FnMut(EventData)) -> Result<()> {
        let me = self.mls.aid.clone();
        // `(AID, KeyPackage, проверенный креденшел)` — MLS нужны последние два.
        let mut kps: Vec<(Vec<u8>, Vec<u8>, DeviceCredential)> = Vec::new();
        let mut names = vec![(me, self.name())];
        for (aid, kp, credential) in &p.kps {
            let Some(dm) = storage::conversation_by_aid(&self.conn, aid)? else {
                continue;
            };
            let root = dm
                .peer_root
                .clone()
                .ok_or_else(|| Error::Net("корневой ключ собеседника неизвестен".into()))?;
            let credential = self.check_peer(aid, &root, credential)?;
            kps.push((aid.clone(), kp.clone(), credential));
            names.push((aid.clone(), dm.title.clone()));
        }
        if kps.is_empty() {
            return Err(Error::Invalid("некого добавлять".into()));
        }
        let leaves = || {
            kps.iter()
                .map(|(_, kp, c)| (kp.clone(), c.clone()))
                .collect::<Vec<_>>()
        };
        // MLS работает с той же базой и своими транзакциями — до нашей, не внутри.
        let (conv, group, welcome, members, commit) = match p.group {
            None => {
                let (group, welcome) = self.mls.create_with(&leaves())?;
                let conv = storage::create_group(
                    &self.conn,
                    &p.name,
                    group.as_slice(),
                    &names,
                    self.now(),
                )?;
                // Создатель — первый администратор.
                storage::set_admins(&self.conn, conv.id, std::slice::from_ref(&self.mls.aid))?;
                (conv, group, welcome, names, None)
            }
            Some(id) => {
                let conv = storage::conversation(&self.conn, id)?
                    .ok_or_else(|| Error::NotFound(format!("группа {id}")))?;
                let group = GroupId::from_slice(conv.group_id.as_deref().unwrap_or_default());
                let (commit, welcome) = self.mls.add(&group, &leaves())?;
                let tx = self.conn.unchecked_transaction()?;
                storage::add_commit(&tx, id, &commit)?;
                let mut all = storage::members(&tx, id)?;
                for (aid, name) in &names {
                    if !all.iter().any(|(a, _)| a == aid) {
                        all.push((aid.clone(), name.clone()));
                    }
                }
                storage::set_members(&tx, id, &all)?;
                tx.commit()?;
                (conv, group, welcome, all, Some(commit))
            }
        };
        self.own_group(&group, &conv);
        // Офлайн‑участники, отложенные при создании, — теперь в эту группу.
        for g in self.deferred_adds.iter_mut() {
            if g.0 == GROUP_BEING_CREATED {
                g.0 = conv.id;
            }
        }
        let credential = self.mls.credential_bytes();
        for (aid, ..) in &kps {
            let _ = self.send_to_aid(
                aid,
                Frame::GroupWelcome {
                    group: group.as_slice().to_vec(),
                    name: conv.title.clone(),
                    welcome: welcome.clone(),
                    members: members.clone(),
                    credential: credential.clone(),
                },
            );
        }
        if let Some(commit) = commit {
            self.forward(&conv, &commit, None, emit);
            // Новичок получил имена с Welcome; остальным — состав с именами.
            let wire = self.mls.encrypt(&group, &App::Roster(members.clone()))?;
            self.forward(&conv, &wire, None, emit);
        }
        // Кто администратор — внутри MLS: новичок узнаёт после Welcome.
        let admins: Vec<Vec<u8>> = storage::admins(&self.conn, conv.id)?
            .into_iter()
            .filter(|a| *a != self.mls.aid)
            .chain(std::iter::once(self.mls.aid.clone()))
            .collect();
        let wire = self.mls.encrypt(&group, &App::Admins(admins))?;
        self.forward(&conv, &wire, None, emit);
        emit(EventData::ConversationUpdated(conv));
        // Следующий офлайн‑участник, что уже в сети.
        self.run_deferred_adds(None, emit);
        Ok(())
    }

    /// Офлайн‑участники, что уже в сети, — в очередь на добавление (по одному за раз:
    /// `pending_group` один). `only` — после проверки конкретного соединения.
    fn run_deferred_adds(&mut self, only: Option<&[u8]>, emit: &mut impl FnMut(EventData)) {
        let mut i = 0;
        while i < self.deferred_adds.len() {
            let (group, dm, aid) = self.deferred_adds[i].clone();
            let ready = only.is_none_or(|a| a == aid) && self.conn_for(&aid).is_some();
            if !ready {
                i += 1;
                continue;
            }
            if self.pending_group.is_some() {
                return;
            }
            self.deferred_adds.remove(i);
            let name = storage::conversation(&self.conn, group)
                .ok()
                .flatten()
                .map(|g| g.title)
                .unwrap_or_default();
            if let Err(e) = self.collect_key_packages(name, Some(group), vec![dm], emit) {
                emit(EventData::Failed(format!(
                    "Не удалось добавить в группу: {e}"
                )));
            }
        }
    }

    /// Кадр участнику по его проверленному соединению (если оно есть).
    fn send_to_aid(&mut self, aid: &[u8], frame: Frame) -> Result<()> {
        let conns = self.conns_of(aid);
        if !conns.is_empty() {
            let mut last = Ok(());
            for conn_id in conns {
                last = self.send(conn_id, frame.clone());
            }
            return last;
        }
        // Адресат офлайн: MLS‑кадр — в спул релея, остальное — некуда.
        match frame {
            Frame::Mls(wire) => {
                self.spool_to(aid, 0, &wire);
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Сообщение группы — всем участникам, с кем мы соединены (кроме `except`):
    /// так группа работает и без прямой связи каждой пары — остальные
    /// пересылают, а повторы отбрасываются по хэшу шифротекста.
    fn forward(
        &mut self,
        conv: &Conversation,
        wire: &[u8],
        except: Option<u64>,
        emit: &mut impl FnMut(EventData),
    ) {
        self.fan_out(conv, Frame::Mls(wire.to_vec()), except, emit)
    }

    /// Любой кадр — всем участникам, с кем мы соединены (кроме `except`).
    fn fan_out(
        &mut self,
        conv: &Conversation,
        frame: Frame,
        except: Option<u64>,
        emit: &mut impl FnMut(EventData),
    ) {
        let Ok(members) = storage::members(&self.conn, conv.id) else {
            return;
        };
        let me = self.mls.aid.clone();
        let mut targets: Vec<Vec<u8>> = members.into_iter().map(|(aid, _)| aid).collect();
        // Своим устройствам — тоже: каждое — лист MLS (ADR‑032).
        targets.push(me);
        for aid in targets {
            // Каждому устройству участника — у каждого свой лист MLS.
            for c in self.conns_of(&aid) {
                if Some(c) != except && self.send(c, frame.clone()).is_err() {
                    self.closed(c, emit);
                }
            }
        }
    }

    /// Новый шифротекст (`true`) или уже виденный (`false`).
    fn remember(&mut self, hash: [u8; 32]) -> bool {
        if self.seen.contains(&hash) {
            return false;
        }
        self.seen.insert(hash);
        self.seen_order.push_back(hash);
        while self.seen_order.len() > 2048 {
            if let Some(old) = self.seen_order.pop_front() {
                self.seen.remove(&old);
            }
        }
        true
    }

    /// Состав группы по MLS: новые AID — «Участник», ушедшие — убрать.
    fn sync_members(&mut self, conv: &Conversation, group: &GroupId) -> Result<()> {
        let known = storage::members(&self.conn, conv.id)?;
        let roster = self.mls.aids(group)?;
        let names = roster
            .into_iter()
            .map(|a| {
                let name = if a == self.mls.aid {
                    self.name()
                } else {
                    known
                        .iter()
                        .find(|(x, _)| x == &a)
                        .map_or_else(|| "Участник".to_owned(), |(_, n)| n.clone())
                };
                (a, name)
            })
            .collect::<Vec<_>>();
        storage::set_members(&self.conn, conv.id, &names)?;
        storage::ensure_admin(&self.conn, conv.id)
    }

    /// Квитанция на сообщение: в группе — внутри MLS всем (`GroupAck`, дойдёт
    /// пересылкой), в личном чате — тому же соединению.
    fn ack_frame(
        &mut self,
        conv: &Conversation,
        to: &[u8],
        dev: Option<&[u8]>,
        id: i64,
        read: bool,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        let group = GroupId::from_slice(conv.group_id.as_deref().unwrap_or_default());
        if conv.kind.is_group() {
            let wire = self.mls.encrypt(
                &group,
                &App::GroupAck {
                    to: to.to_vec(),
                    dev: dev.map(|d| d.to_vec()),
                    id,
                    read,
                },
            )?;
            self.forward(conv, &wire, None, emit);
            // Отправитель без соединения (получил через спул) — квитанция ему туда же.
            if self.conn_for(to).is_none() {
                self.spool_to(to, 0, &wire);
            }
            return Ok(());
        }
        let ack = self.mls.encrypt(&group, &App::Ack { id })?;
        self.send_to_aid(to, Frame::Mls(ack))
    }

    /// Запись в спул релея для `aid` (ADR‑029, M4): заберет при регистрации.
    /// `message` — номер нашего сообщения (для `Delivered`) или 0 у квитанций.
    fn spool_to(&self, aid: &[u8], message: i64, wire: &[u8]) -> bool {
        let Ok(bytes) = net::encode(&Frame::Mls(wire.to_vec())) else {
            return false;
        };
        if bytes.len() > nodus_protocol::RELAY_CHUNK {
            return false;
        }
        self.relay
            .as_ref()
            .filter(|r| r.ready)
            .is_some_and(|r| r.link.store(aid, message, bytes).is_ok())
    }

    /// Неподтверждённое чата — в спул: адресата у релея нет сейчас, заберет позже.
    fn spool_pending(
        &mut self,
        conv: &Conversation,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        let Some(aid) = conv.peer_aid.clone().filter(|_| !conv.kind.is_group()) else {
            return Ok(());
        };
        if !self.relay.as_ref().is_some_and(|r| r.ready) {
            return Ok(());
        }
        for id in storage::pending_outbox(&self.conn, conv.id)? {
            if self
                .relay
                .as_ref()
                .is_some_and(|r| r.rejected.contains(&id))
            {
                continue;
            }
            let Some(m) = storage::message(&self.conn, id)? else {
                continue;
            };
            let wire = self.ciphertext(conv, &m)?;
            if self.spool_to(&aid, id, &wire)
                && storage::spool_outbox(&self.conn, id)?
                && let Some(m) = storage::message(&self.conn, id)?
            {
                trace(format!("сообщение {id} сдано в спул релея"));
                emit(EventData::MessageUpdated(m));
            }
        }
        Ok(())
    }

    /// Группа: кому не доставили по соединению — тот же шифротекст в спул.
    fn spool_group(&mut self, conv: &Conversation, message: i64, wire: &[u8]) {
        let Ok(members) = storage::members(&self.conn, conv.id) else {
            return;
        };
        for (aid, _) in members {
            // Своё устройство без соединения — тоже (заберёт из спула; себе
            // вернётся — отбросится по хэшу или применится повторно).
            if self.conn_for(&aid).is_none() {
                self.spool_to(&aid, message, wire);
            }
        }
    }

    /// Релей принял нашу запись в спул.
    fn relay_stored(&mut self, generation: u64, message: u64) {
        if self.relay_current(generation) {
            trace(format!("релей: сообщение {message} лежит в спуле"));
        }
    }

    /// Релей отказал (квота, размер): снова в очередь — уйдёт по соединению;
    /// этому релею запись больше не предлагаем.
    fn relay_rejected(
        &mut self,
        generation: u64,
        message: u64,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        let Some(r) = self.relay.as_mut().filter(|r| r.generation == generation) else {
            return Ok(());
        };
        let id = message as i64;
        r.rejected.insert(id);
        trace(format!("релей: спул отказал сообщению {id}"));
        if storage::requeue_outbox(&self.conn, id)?
            && let Some(m) = storage::message(&self.conn, id)?
        {
            emit(EventData::MessageUpdated(m));
        }
        Ok(())
    }

    /// Наш спул у релея: каждый кадр `Mls` — как с соединения, затем «забрано».
    fn relay_spooled(
        &mut self,
        generation: u64,
        items: Vec<nodus_protocol::relay::SpoolItem>,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        if !self.relay_current(generation) {
            return Ok(());
        }
        let mut dec = nodus_protocol::framing::Decoder::new();
        let mut ids = Vec::with_capacity(items.len());
        for item in items {
            ids.push(item.id);
            if dec.feed(&item.bytes).is_err() {
                trace("спул: кадр не разобран");
                continue;
            }
            match dec
                .pop()
                .and_then(|body| postcard::from_bytes::<Frame>(&body).ok())
            {
                Some(Frame::Mls(wire)) => {
                    if let Err(e) = self.frame_mls(wire, 0, emit) {
                        trace(format!("спул: {e}"));
                    }
                }
                _ => trace("спул: не MLS-кадр — игнорируем"),
            }
        }
        if !ids.is_empty()
            && let Some(r) = self.relay.as_ref().filter(|r| r.generation == generation)
        {
            trace(format!("спул: получено {} записей", ids.len()));
            r.link.spool_ack(ids);
        }
        Ok(())
    }

    /// Адресат забрал записи из спула: «доставлено», пока не придёт квитанция MLS.
    fn relay_delivered(
        &mut self,
        generation: u64,
        to: Vec<u8>,
        messages: Vec<u64>,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        if !self.relay_current(generation) {
            return Ok(());
        }
        for id in messages.into_iter().map(|m| m as i64).filter(|m| *m > 0) {
            let Ok(Some(m)) = storage::message(&self.conn, id) else {
                continue;
            };
            // Релей может и ошибиться: сообщение — точно из чата с этим адресатом.
            let peer = storage::conversation(&self.conn, m.conversation_id)?
                .filter(|c| !c.kind.is_group())
                .and_then(|c| c.peer_aid);
            if peer.as_deref() != Some(to.as_slice()) {
                continue;
            }
            if storage::ack_outbox(&self.conn, id)?
                && let Some(m) = storage::message(&self.conn, id)?
            {
                trace(format!("релей: сообщение {id} забрано из спула"));
                emit(EventData::MessageUpdated(m));
            }
        }
        Ok(())
    }

    /// «Прочитано» в группе: каждому отправителю — внутри MLS, по его номерам.
    fn group_read_receipts(
        &mut self,
        conv: &Conversation,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        for (aid, id, dev) in storage::read_receipts_due(&self.conn, conv.id, conv.read_up_to)? {
            self.ack_frame(conv, &aid, dev.as_deref(), id, true, emit)?;
        }
        Ok(())
    }

    /// Квитанция участника на наше сообщение: все получили — «доставлено»,
    /// все прочитали — «прочитано».
    fn receipt(
        &mut self,
        id: i64,
        from: &[u8],
        read: bool,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        // Квитанция для сообщения, которого у нас нет (оно с другого нашего
        // устройства, id там свои) — мимо: ponytail: живой синхронизации id между
        // устройствами нет, база переносится снимком на момент привязки.
        if storage::message(&self.conn, id)?.is_none() {
            return Ok(());
        }
        let (delivered, read_by, total) = storage::add_receipt(&self.conn, id, from, read)?;
        let state = if total > 0 && read_by >= total {
            Some(OutboxState::Read)
        } else if total > 0 && delivered >= total {
            Some(OutboxState::AckedByRecipient)
        } else {
            None
        };
        if let Some(state) = state
            && storage::set_outbox_state(&self.conn, id, state)?
            && let Some(m) = storage::message(&self.conn, id)?
        {
            emit(EventData::MessageUpdated(m.clone()));
            self.send_to_own(
                &App::SyncState {
                    conv: m.conversation_id,
                    id: m.id,
                    state: state as i64,
                },
                emit,
            )?;
        }
        Ok(())
    }

    /// Срок повтора в группе: кому не доставлено и кто в сети — тем.
    fn retry_group(
        &mut self,
        conv: &Conversation,
        m: &Message,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        let me = self.mls.aid.clone();
        let Ok(pending) = storage::pending_group(&self.conn, conv.id, &me) else {
            return Ok(());
        };
        if let Some((_, lacking)) = pending.iter().find(|(id, _)| *id == m.id) {
            for aid in lacking {
                if let Some(c) = self.conn_for(aid)
                    && self.transmit(conv, m, c, emit).is_err()
                {
                    self.closed(c, emit);
                }
            }
        }
        self.sent(m.id, emit)
    }

    /// Участник группы подключился (или проверен): коммиты группы — чтобы
    /// догнать эпоху, затем недоставленное ему и его файлы нам.
    fn flush_shared_groups(
        &mut self,
        peer: &[u8],
        conn_id: u64,
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        let me = self.mls.aid.clone();
        for conv in storage::conversations(&self.conn)?
            .into_iter()
            .filter(|c| c.kind.is_group() && c.is_secured())
        {
            if !storage::members(&self.conn, conv.id)?
                .iter()
                .any(|(a, _)| a == peer)
            {
                continue;
            }
            for wire in storage::commits(&self.conn, conv.id)? {
                self.send(conn_id, Frame::Mls(wire))?;
            }
            for (id, lacking) in storage::pending_group(&self.conn, conv.id, &me)? {
                if !lacking.iter().any(|a| a == peer) {
                    continue;
                }
                if let Some(m) = storage::message(&self.conn, id)? {
                    self.transmit(&conv, &m, conn_id, emit)?;
                    self.hit("send:written");
                    self.sent(id, emit)?;
                }
            }
            self.pull_files(&conv, conn_id, Some(peer))?;
        }
        Ok(())
    }

    /// Покинуть группу: «ухожу» — всем внутри MLS, состояние группы стирается.
    /// Удаляет ушедшего тот из оставшихся, у кого наименьший AID.
    fn leave_group(&mut self, conv: &Conversation, emit: &mut impl FnMut(EventData)) -> Result<()> {
        let group = GroupId::from_slice(conv.group_id.as_deref().unwrap_or_default());
        let wire = self.mls.encrypt(&group, &App::Leave)?;
        self.forward(conv, &wire, None, emit);
        self.mls.forget(&group)
    }

    /// Участник ушёл: MLS не даёт исключить себя коммитом, поэтому удаляет его
    /// тот из оставшихся, у кого наименьший AID; он же рассылает коммит,
    /// остальные применят коммит и поправят состав.
    fn remove_member(
        &mut self,
        conv: &Conversation,
        group: &GroupId,
        leaver: &[u8],
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        let roster = self.mls.aids(group)?;
        if !roster.iter().any(|a| a == leaver) {
            return Ok(());
        }
        let mut remaining: Vec<Vec<u8>> = roster.into_iter().filter(|a| a != leaver).collect();
        remaining.sort();
        if remaining.first().is_some_and(|a| a == &self.mls.aid) {
            self.issue_removal(conv, group, leaver, emit)?;
        }
        Ok(())
    }

    /// Коммит об исключении от нас: состав, рассылка, событие.
    fn issue_removal(
        &mut self,
        conv: &Conversation,
        group: &GroupId,
        member: &[u8],
        emit: &mut impl FnMut(EventData),
    ) -> Result<()> {
        let commit = self.mls.remove(group, member)?;
        storage::add_commit(&self.conn, conv.id, &commit)?;
        self.sync_members(conv, group)?;
        self.forward(conv, &commit, None, emit);
        // Исключённый новый epochs-ключ не получит — скажем ему сами.
        self.send_to_aid(
            member,
            Frame::GroupRemoved {
                group: group.as_slice().to_vec(),
            },
        )?;
        emit(EventData::ConversationUpdated(conv.clone()));
        Ok(())
    }

    /// Записано в сокет: ждёт квитанции до «пауза × 2^попытки», затем повтор.
    fn sent(&mut self, id: i64, emit: &mut impl FnMut(EventData)) -> Result<()> {
        let timeout = self
            .knobs
            .ack_timeout_ms
            .load(std::sync::atomic::Ordering::Relaxed);
        if storage::mark_sent(&self.conn, id, self.now(), timeout)?
            && let Some(m) = storage::message(&self.conn, id)?
        {
            emit(EventData::MessageUpdated(m));
        }
        Ok(())
    }

    fn acked(&mut self, id: i64, emit: &mut impl FnMut(EventData)) -> Result<()> {
        if storage::ack_outbox(&self.conn, id)?
            && let Some(m) = storage::message(&self.conn, id)?
        {
            emit(EventData::MessageUpdated(m.clone()));
            self.send_to_own(
                &App::SyncState {
                    conv: m.conversation_id,
                    id: m.id,
                    state: OutboxState::AckedByRecipient as i64,
                },
                emit,
            )?;
        }
        Ok(())
    }
}

/// Приставка имён файлов профиля — случайная, живёт в базе: после падения
/// недокачанный файл лежит под тем же именем и дописывается, а не плодит сироту.
fn file_prefix(conn: &rusqlite::Connection) -> String {
    let known = storage::read_settings(conn)
        .ok()
        .and_then(|s| s.get("files.prefix").cloned());
    if let Some(prefix) = known.filter(|p| p.len() == 12) {
        return prefix;
    }
    let mut b = [0u8; 6];
    let _ = getrandom::fill(&mut b);
    let prefix: String = b.iter().map(|x| format!("{x:02x}")).collect();
    if let Err(e) = storage::set_setting(conn, "files.prefix", &prefix) {
        eprintln!("nodus: приставка файлов не сохранена: {e}");
    }
    prefix
}

/// Убрать наши файлы, на которые больше нет сообщения (удалено, а файл остался
/// из-за падения).
fn gc_files(conn: &rusqlite::Connection, dir: &std::path::Path, prefix: &str) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(id) = name
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(".bin"))
            .and_then(|id| id.parse::<i64>().ok())
        else {
            continue;
        };
        if !matches!(storage::file_meta(conn, id), Ok(Some(_))) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Адрес в локальной сети: маршрут «наружу» без отправки пакетов (UDP
/// `connect` только выбирает интерфейс).
const PROTOCOL_VERSION: u32 = 1;
const FEATURE_MLS: &str = "mls";
/// Возможности, которые называем в приветствии; договорённость — пересечение.
const FEATURES: [&str; 4] = ["mls", "files", "groups", "typing"];
/// Срок креденшела проверяем с запасом на часы сторон (baseline §6).
const CLOCK_TOLERANCE_MS: u64 = 10 * 60 * 1000;
/// Рукопожатие не завершилось — соединение закрывается (baseline §6).
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
/// Лимит конверта и кадра, который называем в приветствии.
const MAX_ENVELOPE: u32 = 1024 * 1024;

fn keys_reject(what: &str) -> Error {
    Error::Net(format!(
        "собеседник представился с неверными ключами: {what}"
    ))
}

fn decode_hello(bytes: &[u8]) -> Result<Hello> {
    Hello::decode(bytes).map_err(|_| Error::Net("приветствие не читается".into()))
}

/// Куда перезаходить после неразобравшегося кадра группы: `Some(устройство)`,
/// если отстали мы или наш последний коммит проиграл столкновение; `None` —
/// отстал отправитель (перезайдёт он сам) или кадров не хватает.
pub(crate) fn fork_target(
    ours: u64,
    epoch: u64,
    pk: Option<Vec<u8>>,
    last: Option<&Vec<u8>>,
) -> Option<Vec<u8>> {
    if epoch > ours {
        // Отстали мы: через автора коммита, а для личного кадра — любой член.
        return pk;
    }
    if epoch + 1 != ours {
        return None;
    }
    // Два коммита на одну эпоху: перезаходит больший ключ из пары.
    let (pk, last) = (pk?, last.filter(|l| !l.is_empty())?);
    (pk < *last).then_some(pk)
}

fn x25519_public(sk: &[u8; 32]) -> [u8; 32] {
    x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(*sk)).to_bytes()
}

fn random<const N: usize>() -> Result<Vec<u8>> {
    let mut b = vec![0u8; N];
    getrandom::fill(&mut b).map_err(|e| Error::Invalid(format!("случайность: {e}")))?;
    Ok(b)
}

fn preimage_err(e: nodus_protocol::PreimageError) -> Error {
    Error::Invalid(format!("preimage: {} ({})", e.0, e.1))
}

fn lan_ip() -> Option<std::net::IpAddr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("10.255.255.255:9").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    // Петлевые и link-local (у них зона `%en0`) в ссылку не пишем.
    let link_local = matches!(ip, std::net::IpAddr::V6(v6) if v6.segments()[0] & 0xffc0 == 0xfe80);
    (!ip.is_loopback() && !link_local).then_some(ip)
}

/// `host:port`; без хоста — этот же компьютер. Таймаут — 3 с на адрес.
pub(crate) fn dial(address: &str) -> io::Result<TcpStream> {
    let bad = |msg: &str| io::Error::new(io::ErrorKind::InvalidInput, msg);
    let address = address.trim();
    // IPv6 — в скобках: `[::1]:4881`; иначе последний «:» — перед портом.
    let (host, port) = match address.strip_prefix('[') {
        Some(rest) => rest
            .split_once("]:")
            .ok_or_else(|| bad("нужно «[адрес]:порт»"))?,
        None => address
            .rsplit_once(':')
            .ok_or_else(|| bad("нужно «адрес:порт», например 127.0.0.1:4881"))?,
    };
    let port: u16 = port.trim().parse().map_err(|_| bad("порт — число"))?;
    let host = host.trim();
    let host = if host.is_empty() { "127.0.0.1" } else { host };
    let mut last = None;
    // Литерал адреса — без DNS; имя — через резолвер (все адреса, IPv6 тоже).
    let literal = host
        .parse::<std::net::IpAddr>()
        .ok()
        .map(|ip| SocketAddr::new(ip, port));
    let addrs: Vec<SocketAddr> = match literal {
        Some(a) => vec![a],
        None => (host, port)
            .to_socket_addrs()?
            .filter(|a| !a.ip().is_unspecified())
            .collect(),
    };
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, Duration::from_secs(3)) {
            Ok(stream) => return Ok(stream),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| bad("адрес не разрешается")))
}

/// Ошибка сокета словами, понятными пользователю.
pub(crate) fn human_io(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::ConnectionRefused => "никто не отвечает (порт закрыт?)".to_owned(),
        io::ErrorKind::TimedOut => "время ожидания истекло".to_owned(),
        io::ErrorKind::InvalidInput => e.to_string(),
        _ => e.to_string(),
    }
}
