//! Состояние приложения и его обновление. UI держит только view-модель (план, 5.9):
//! база, ключи и сеть — в `nodus-core`; сюда приходят ответы на команды и события.

mod audio;
mod camera;
mod demo;
mod i18n;
mod selectable;
mod theme;
mod view;

use crate::demo::Chat;
use iced::futures::{SinkExt, Stream};
use iced::keyboard::key::Named;
use iced::widget::{Id, text_editor};
use iced::{Point, Size, Subscription, Task, keyboard, window};
use nodus_core::CallState;
use nodus_core::{
    Attachment, Command, Engine, Event, EventData, FileKind, FileState, Message as CoreMessage,
    OutboxState, Reply, SAVED_ID, SearchHit,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

pub const MESSAGES: Id = Id::new("messages");
pub const EDITOR: Id = Id::new("editor");
pub const FIND: Id = Id::new("find");
pub const DIALOG_TARGET: Id = Id::new("dialog-target");

/// Через сколько кадров после старта делать `--shot`.
const SHOT_FRAME: u32 = 12;

/// Сколько сообщений искать за раз.
const SEARCH_LIMIT: usize = 50;

/// Порт слушателя по умолчанию (второй экземпляр на той же машине — `--port`).
const DEFAULT_PORT: u16 = 4880;

static ENGINE: OnceLock<Engine> = OnceLock::new();

#[derive(Clone, Debug)]
pub enum Message {
    SelectChat(usize),
    Send,
    EditorAction(text_editor::Action),
    /// Правый клик по сообщению: меню открывается под курсором.
    OpenMenu(i64),
    CloseMenu,
    /// «Не отправлено» — послать ещё раз (клик по бабблу или пункт меню).
    Retry(i64),
    /// Пункты меню сообщения; «править» и «удалять» — только свои.
    Reply(CoreMessage),
    Edit(CoreMessage),
    Copy(String),
    Pin(CoreMessage, bool),
    /// Быстрая реакция на сообщение (M6): эмодзи; повторный клик — снять.
    React(CoreMessage, String, bool),
    Delete(i64),
    /// «Переслать…» в меню сообщения и выбор чата в открывшемся списке.
    Forward(CoreMessage),
    ForwardTo(usize),
    /// Секция «Запросы»: свернуть/развернуть, «Принять».
    RequestsToggle,
    /// Группы (ADR‑027): окно «Новая группа»/«Добавить», список участников.
    GroupNew,
    GroupAdd(i64),
    GroupName(String),
    GroupToggle(i64),
    GroupCreate,
    GroupInfo(i64),
    GroupMembers(i64, std::result::Result<Vec<nodus_core::Member>, String>),
    /// Исключить участника группы.
    GroupRemove(i64, Vec<u8>),
    GroupAdmin(i64, Vec<u8>),
    RequestAccept(i64),
    /// Файл с приглашением (ссылка в тексте или QR на картинке): кнопка в окне
    /// «Новый чат» и перетаскивание файла на окно.
    InvitePick,
    InviteFile(PathBuf),
    InviteFileDone(Result<String, String>),
    /// «Скрепка»: выбрать файл и отправить в текущий чат (текст поля — подпись).
    AttachPick,
    AttachFile(PathBuf),
    /// Миниатюра картинки-вложения готова (\`None\` — не разобралась).
    Thumb(i64, Option<iced::widget::image::Handle>),
    /// «Сохранить как…» для вложения.
    FileSave(i64),
    FileSaveTo(i64, Option<PathBuf>),
    FileSaved(Result<(), String>),
    /// Открыть вложение: картинку — в просмотрщике, остальное — системной программой.
    FileOpen(i64),
    FileOpened(i64, Opened),
    ViewerClose,
    /// Увеличить/уменьшить картинку в просмотрщике (множитель).
    ViewerZoom(f32),
    /// Вернуть «вписать в окно».
    ViewerFit,
    /// Резервная копия (M9): выбрать файл, ввести пароль, сохранить.
    BackupPick,
    BackupPicked(Option<PathBuf>),
    BackupPassphrase(String),
    BackupSave,
    BackupDone(Result<PathBuf, String>),
    /// Вложения очищены — пересчитать хранилище и перечитать чат `id`.
    StorageCleared(i64),
    /// Экран «Хранилище»: удалить скачанные вложения.
    StorageClear,
    /// Микрофон: начать запись; повторное нажатие — остановить и отправить.
    VoiceRecord,
    VoiceCancel,
    /// Таймер записи и воспроизведения (пока они идут).
    VoiceTick,
    /// Играть/пауза голосового сообщения.
    VoicePlay(i64),
    VoiceLoaded(i64, LoadedVoice),
    /// Звонок 1:1 (M8): позвонить, ответить, положить, микрофон.
    Call,
    CallAccept,
    CallHangup,
    CallToggleMute,
    /// Включить/выключить камеру в разговоре (видео собеседнику, M8).
    CallCamera,
    /// Кусок медиа с микрофона — движку (`CallMedia`).
    CallMediaOut(Vec<u8>),
    /// Вложение не скачалось — начать заново.
    FileRetry(i64),
    /// «×» у полосы ответа или правки, а также Esc.
    CancelComposer,
    /// Лупа в шапке чата: показать/скрыть поиск по чату.
    FindToggle,
    FindInput(String),
    FindClose,
    /// Переход к найденному сообщению.
    JumpTo(SearchHit),
    /// Переход к сообщению этого чата: цитата ответа, ссылка `nodus://msg#`.
    JumpToMessage(i64),
    /// «Скопировать ссылку» на сообщение.
    CopyLink(i64),
    /// Выделение мышью: нажатие в тексте (якорь), текущий диапазон, отпускание.
    TextPress(i64, usize),
    TextSelect(Selection),
    TextRelease,
    /// Ctrl/Cmd+C — скопировать выделенный фрагмент; клик левой кнопкой — снять выделение.
    CopySelection,
    ClickAnywhere,
    /// Мультивыбор: начать с сообщения, отменить, переключить сообщение, действия.
    SelectStart(i64),
    SelectCancel,
    ToggleSelect(i64),
    SelectedCopy,
    SelectedForward,
    SelectedDelete,
    /// Клик по ссылке в тексте: `nodus://msg#` — переход, остальное — браузер.
    OpenLink(String),
    /// Строка «Поиск» в списке чатов: фильтр чатов и поиск по всем сообщениям.
    Search(String),
    SearchDone {
        query: String,
        conversation_id: Option<i64>,
        result: Result<Vec<SearchHit>, String>,
    },
    Scrolled(iced::widget::scrollable::Viewport),
    ScrollToEnd,
    ToggleTheme,
    /// «Не беспокоить»: без тостов и обращения внимания ОС.
    ToggleDnd,
    /// Язык интерфейса: `true` — английский.
    SetLang(bool),
    /// Кнопки «День» / «Ночь» в настройках.
    SetTheme(bool),
    /// Положение курсора в окне — меню сообщения открывается под ним.
    CursorMoved(Point),
    /// Esc: закрыть меню или отменить ответ/правку.
    Escape,
    Window(window::Event),
    Back,
    Tick(Instant),
    WindowResized(Size),
    Frame(Instant),
    ShotTaken(window::Screenshot),
    /// Ответ ядра на команду.
    Core(Result<Reply, String>),
    Event(Event),
    /// Кнопки, которые пока ничего не делают.
    Todo,
    /// Ctrl+Tab: следующий (`true`) или предыдущий чат — по кругу.
    NextChat(bool),
    /// «Новый чат»: адрес собеседника, своё имя и свой адрес.
    NewChat,
    DialogClose,
    DialogTarget(String),
    DialogName(String),
    Connect,
    CopyAddress,
    BannerClose,
    /// Окно настроек: имя, тема, свой ID, отпечаток и адрес.
    OpenSettings,
    SettingsClose,
    SettingsName(String),
    SettingsRelay(String),
    /// Адрес релея сохраняется по Enter: подключаться на каждую букву нельзя.
    SettingsRelaySave,
    SettingsPort(String),
    /// Порт — по Enter.
    SettingsPortSave,
    SettingsCopy(String),
    /// Правый клик по чату в списке: закрепить, без звука, удалить.
    ChatMenu(i64),
    ChatPin(i64, bool),
    ChatMute(i64, bool),
    ChatDelete(i64),
    ChatBlock(i64, bool),
    /// «Позвонить ещё раз» в меню чата.
    ChatRedial(i64),
    /// «Информация о контакте» — клик по шапке личного чата.
    OpenContact,
    ContactClose,
    ContactConfirm(i64),
    ContactBlock(i64, bool),
    ContactDelete(i64),
    /// Отозвать устройство собеседника.
    RevokeDevice(i64, Vec<u8>),
    CopyInvite(String),
    /// «Мои устройства»: список, привязка нового (QR), ключ восстановления.
    DevicesOpen,
    DevicesClose,
    DevicesPair,
    DevicesRecovery,
    /// Решение по запросу привязки: `true` — разрешить.
    PairApprove(bool),
    /// Снимок: показать окно запроса привязки с примером.
    PairRequestShown,
    RevokeOwnDevice(Vec<u8>),
    DevicesCopied(String),
    /// Фокус в поле ввода — следующим шагом, после перерисовки (сразу после
    /// закрытия окна «Новый чат» фокус полю не отдаётся).
    FocusComposer,
    /// Сообщения чата из базы.
    Loaded {
        conversation_id: i64,
        result: Result<Vec<CoreMessage>, String>,
    },
}

/// Открытое окно «Новый чат».
#[derive(Clone, Debug, PartialEq)]
pub struct Dialog {
    /// Ссылка приглашения `nodus://invite#…` или адрес «адрес:порт».
    pub target: String,
    pub name: String,
    /// Почему «Добавить» не сработало — показывается под полем.
    pub error: Option<String>,
}

/// Окно «Новая группа» (или «Добавить в группу`add_to`»): название и кого берём.
#[derive(Default)]
pub struct GroupDialog {
    pub name: String,
    pub add_to: Option<i64>,
    /// Личные чаты, чьи собеседники отмечены.
    pub picked: std::collections::BTreeSet<i64>,
}

/// «3 участника», «1 участник», «5 участников», «21 участник».
fn participants(n: usize) -> String {
    let word = match n % 100 {
        11..=14 => "участников",
        _ => match n % 10 {
            1 => "участник",
            2..=4 => "участника",
            _ => "участников",
        },
    };
    format!("{n} {word}")
}

/// Поле «Новый чат»: ссылка приглашения проверяется целиком (ключи в ней
/// подписаны), адрес — по форме.
fn check_target(target: &str) -> Result<String, String> {
    let target = target.trim();
    if target.starts_with(nodus_protocol::INVITE_PREFIX) {
        let invite = nodus_protocol::parse_invite_url(target)
            .map_err(|e| format!("Это не ссылка приглашения: {e}"))?;
        nodus_protocol::verify_invite(&invite)
            .map_err(|e| format!("Приглашение не проходит проверку: {e}"))?;
        return Ok(target.to_owned());
    }
    check_address(target)
}

/// Адрес вида «хост:порт» — минимальная проверка до отправки в ядро.
fn check_address(address: &str) -> Result<String, String> {
    let address = address.trim();
    let Some((host, port)) = address.rsplit_once(':') else {
        return Err("Введите адрес вида «адрес:порт», например 127.0.0.1:4881".into());
    };
    if port.trim().parse::<u16>().is_err() {
        return Err("После «:» — номер порта, например 4881".into());
    }
    if host.trim().contains(['/', ' ']) {
        return Err("В адресе не должно быть пробелов и «/»".into());
    }
    Ok(address.to_owned())
}

/// Открытое окно настроек.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub name: String,
    /// Адрес релея (ADR‑029), «[tls://]адрес:порт»; пусто — выключен.
    pub relay: String,
    /// Закреплённый отпечаток сертификата TLS‑релея (ADR‑031).
    pub relay_fp: String,
    /// Порт входящих соединений («0» — не слушать).
    pub port: String,
    /// Приходит из ядра ответом на `GetIdentity`.
    pub identity: Option<nodus_core::IdentityInfo>,
    /// Приходит из ядра ответом на `StorageStats`.
    pub storage: Option<nodus_core::StorageStats>,
}

/// Открытое меню сообщения или чата (для чата `id` — номер чата).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Menu {
    pub id: i64,
    /// Положение курсора в окне на момент клика.
    pub at: Point,
}

/// Поиск в открытом чате.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Search {
    pub query: String,
    pub hits: Vec<SearchHit>,
}

/// Ссылка приглашения из файла: текст, где она есть, или картинка с QR.
fn invite_from_file(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("Не удалось прочитать файл: {e}"))?;
    if let Ok(text) = std::str::from_utf8(&bytes)
        && let Some(url) = text
            .lines()
            .map(str::trim)
            .find(|l| l.starts_with(nodus_protocol::INVITE_PREFIX))
    {
        return Ok(url.to_owned());
    }
    let image = image::load_from_memory(&bytes)
        .map_err(|_| "В файле нет ссылки приглашения, и это не картинка".to_string())?
        .to_luma8();
    let mut prepared = rqrr::PreparedImage::prepare(image);
    prepared
        .detect_grids()
        .iter()
        .find_map(|g| g.decode().ok().map(|(_, text)| text.trim().to_owned()))
        .filter(|s| s.starts_with(nodus_protocol::INVITE_PREFIX))
        .ok_or_else(|| "QR на картинке не найден или это не приглашение".to_string())
}

/// Файл читается вне потока интерфейса; ссылка встаёт в поле окна «Новый чат».
fn load_invite(path: PathBuf) -> Task<Message> {
    Task::future(async move { Message::InviteFileDone(invite_from_file(&path)) })
}

fn pick_invite_file() -> Task<Message> {
    Task::future(async {
        let picked = rfd::AsyncFileDialog::new()
            .set_title("Файл с приглашением или картинка с QR")
            .pick_file()
            .await;
        picked.map_or(Message::Todo, |h| {
            Message::InviteFile(h.path().to_path_buf())
        })
    })
}

/// Изменение, которое делает пользователь: «Избранное» — командой ядра,
/// чаты-заглушки — сразу в памяти.
#[derive(Clone, Debug, PartialEq)]
enum Change {
    Send {
        text: String,
        reply_to: Option<i64>,
    },
    Attach {
        path: PathBuf,
        text: String,
        reply_to: Option<i64>,
    },
    Edit {
        id: i64,
        text: String,
    },
    Delete(i64),
    Pin {
        id: i64,
        on: bool,
    },
    React {
        id: i64,
        emoji: String,
        on: bool,
    },
}

/// Поставить/заменить (`on`) или снять нашу реакцию у сообщения в списке.
fn toggle_reaction(m: &mut CoreMessage, emoji: &str, on: bool) {
    let mine = m.reactions.iter().position(|r| r.mine);
    if let Some(i) = mine {
        m.reactions[i].count -= 1;
        let gone = m.reactions[i].count == 0;
        if gone {
            m.reactions.remove(i);
        }
    }
    if on {
        match m.reactions.iter_mut().find(|r| r.emoji == emoji) {
            Some(r) => {
                r.count += 1;
                r.mine = true;
            }
            None => m.reactions.push(nodus_core::Reaction {
                emoji: emoji.to_owned(),
                count: 1,
                mine: true,
                names: vec!["Вы".into()],
            }),
        }
    }
    m.reactions.sort_by_key(|a| std::cmp::Reverse(a.count));
}

/// Команда ядра для изменения; `None` — чат-заглушка.
fn command(conv: i64, core: bool, c: &Change) -> Option<Command> {
    core.then(|| match c {
        Change::Send { text, reply_to } => Command::SendMessage {
            conversation_id: conv,
            text: text.clone(),
            reply_to: *reply_to,
        },
        Change::Attach { path, text, .. } => Command::SendFile {
            conversation_id: conv,
            path: path.clone(),
            text: text.clone(),
        },
        Change::Edit { id, text } => Command::EditMessage {
            id: *id,
            text: text.clone(),
        },
        Change::Delete(id) => Command::DeleteMessage { id: *id },
        Change::Pin { id, on } => Command::SetPinned {
            conversation_id: conv,
            message_id: on.then_some(*id),
        },
        Change::React { id, emoji, on } => Command::React {
            conversation_id: conv,
            message_id: *id,
            emoji: emoji.clone(),
            on: *on,
        },
    })
}

/// Запрос привязки, пришедший по нашей ссылке (`EventData::PairRequest`).
#[derive(Clone, Debug)]
pub struct PairRequest {
    pub conn_id: u64,
    pub name: String,
    pub device: String,
}

/// Лист «Мои устройства»: список своих устройств и QR привязки.
#[derive(Clone, Debug, Default)]
pub struct DevicesSheet {
    pub devices: Vec<nodus_core::OwnDevice>,
    pub pair: Option<String>,
    pub recovery: Option<String>,
    pub copied: Option<String>,
}

pub struct App {
    pub night: bool,
    /// Английский интерфейс (`ui.lang = en`); словарь — `i18n`.
    pub lang_en: bool,
    /// Язык задан `--lang` или переключён в окне — настройку из базы не применять.
    pub lang_forced: bool,
    /// Тему задаёт `--night`, а не настройка из базы.
    pub theme_forced: bool,
    pub chats: Vec<Chat>,
    pub selected: usize,
    pub query: String,
    pub width: f32,
    pub height: f32,
    /// В узком окне показан чат, а не список.
    pub show_chat: bool,
    /// Приклеен ли список сообщений к нижнему краю.
    pub at_bottom: bool,
    /// Сообщения, пришедшие, пока пользователь прокручен вверх (кнопка «↓ N»).
    pub pending: Vec<CoreMessage>,
    pub editor: text_editor::Content,
    drafts: HashMap<i64, text_editor::Content>,
    /// Демо-доставка в чатах-заглушках: когда сообщение было «отправлено».
    sending: Vec<(i64, Instant)>,
    next_id: i64,
    pub cursor: Point,
    pub menu: Option<Menu>,
    /// Сообщение, на которое будет отправлен ответ.
    pub reply_to: Option<i64>,
    /// Своё сообщение, которое правится: Enter отправляет правку.
    pub editing: Option<i64>,
    /// Черновик, вытесненный текстом правки.
    stash: Option<text_editor::Content>,
    /// Поиск в открытом чате (`None` — строка поиска закрыта).
    pub find: Option<Search>,
    /// Найденное по строке «Поиск» в списке чатов.
    pub global: Vec<SearchHit>,
    /// Сообщение, к которому перешли из поиска.
    pub highlight: Option<i64>,
    /// Переход к сообщению, которого нет на подгруженной странице: дочитываем и скроллим.
    pub jump_to: Option<i64>,
    /// Выделенный мышью фрагмент — от якоря до указателя, может идти через несколько сообщений.
    pub selection: Option<Selection>,
    /// Идёт протаскивание: якорь `(сообщение, символ)`.
    pub drag: Option<(i64, usize)>,
    /// Режим мультивыбора и отмеченные сообщения.
    pub selecting: Option<Vec<i64>>,
    pub dialog: Option<Dialog>,
    /// QR нашего приглашения для окна «Новый чат».
    pub qr: Option<iced::widget::qr_code::Data>,
    /// Открыт список «Переслать…» для этих сообщений.
    pub forward: Option<Vec<CoreMessage>>,
    /// Секция «Запросы» развёрнута.
    pub requests_open: bool,
    /// Миниатюры картинок-вложений по номеру сообщения.
    pub thumbs: HashMap<i64, Thumb>,
    /// Файлы `--attach` с `--wait-chat`: уйдут первому подключившемуся.
    attach_later: Vec<PathBuf>,
    pub settings: Option<Settings>,
    /// Открытая «Информация о контакте».
    pub contact: Option<nodus_core::ContactInfo>,
    /// «Мои устройства» (привязка, отзыв).
    pub devices: Option<DevicesSheet>,
    /// Запрос нового устройства о привязке — окно «Разрешить / Отклонить».
    pub pair_request: Option<PairRequest>,
    pub chat_menu: Option<Menu>,
    /// Наш адрес «localhost:порт».
    pub my_address: String,
    /// Релей: подключён ли и адрес (`None` — не задан).
    pub relay: Option<(bool, String)>,
    /// Закреплённый отпечаток TLS‑релея (ADR‑031).
    pub relay_fp: String,
    /// `--connect` при заданном `--relay`: ждёт регистрации у релея, чтобы звонок пошёл через него.
    pub connect_after_relay: Option<String>,
    /// Наша ссылка приглашения (приходит после `StartListening`).
    pub invite: Option<String>,
    /// Своё имя (`--name` или настройка) — в заголовке окна.
    pub who: String,
    /// Ошибка подключения или отправки — над сообщениями, пока не закроют.
    pub banner: Option<String>,
    /// Окно в фокусе (иначе новые сообщения — тостом и значком в доке).
    pub focused: bool,
    /// «Не беспокоить» (настройка `notifications.dnd`).
    pub dnd: bool,
    /// Чат, который появится после подключения, открыть сразу.
    open_new: bool,
    shot: Option<Shot>,
    /// Просмотрщик картинки поверх окна.
    pub viewer: Option<Viewer>,
    /// Масштаб просмотрщика (1.0 — вписать в окно).
    pub viewer_zoom: f32,
    /// Идущая запись голосового (M7).
    recording: Option<Recording>,
    /// Играющее голосовое — одно на всё окно.
    playing: Option<Playing>,
    /// Идущий звонок 1:1 (M8).
    call: Option<CallUi>,
    /// Резервная копия: лист с паролем (M9).
    backup: Option<BackupSheet>,
    pub group_dialog: Option<GroupDialog>,
    /// Открытый список участников (чат группы).
    pub group_info: Option<i64>,
    /// Состав групп по чатам — как его знает ядро.
    pub members: std::collections::HashMap<i64, Vec<nodus_core::Member>>,
    /// Кто печатает: чат → момент последнего сигнала «печатает…».
    typing: HashMap<i64, Instant>,
    /// Когда последний раз сигналили «печатает…» — не чаще TYPING_EVERY.
    typed_at: Option<Instant>,
    engine: Engine,
}

struct Shot {
    path: PathBuf,
    frames: u32,
    /// Ждать «Информацию о контакте» (снимок с `--contact`).
    wait_contact: bool,
    /// Снимок «Мои устройства» (с `--devices`): ждать QR и ключ восстановления.
    wait_devices: bool,
    /// Ждать первого настоящего контакта (снимок с `--wait-chat`).
    wait_chat: bool,
    /// Открыть просмотрщик последней картинки (снимок с `--viewer`).
    viewer: bool,
}

#[derive(Default)]
struct Args {
    stress: usize,
    night: bool,
    chat: usize,
    shot: Option<PathBuf>,
    size: Option<Size>,
    /// Демо-режим: база в памяти, без ключевницы и файла.
    demo: bool,
    /// Несколько сообщений в «Избранное» (только с `--shot`).
    seed: bool,
    /// Открыть меню сообщения / полосу ответа с этим id (для снимков).
    menu: Option<i64>,
    reply: Option<i64>,
    /// Строка «Поиск» в списке чатов (для снимков).
    query: Option<String>,
    /// Открыть поиск по чату с этим запросом (для снимка).
    find: Option<String>,
    /// Порт слушателя; `0` — не слушать (снимки).
    port: u16,
    /// Имя, которое видят собеседники.
    name: Option<String>,
    /// Профиль: своя база и ключ (`nodus --profile=bob --port=4881`).
    profile: Option<String>,
    /// Открыть окно «Новый чат» (для снимка).
    dialog: bool,
    /// Снять окно с открытым просмотрщиком последней картинки.
    viewer: bool,
    /// Открыть список «Переслать…» для сообщения с этим id (для снимка).
    forward: Option<i64>,
    /// Отправить файл в открытый чат сразу после запуска (проверка без диалога).
    pub attach: Vec<PathBuf>,
    /// Открыть окно настроек (для снимка).
    settings: bool,
    /// Снимок: открыть окно «Новая группа».
    group: bool,
    /// Снимок «Информации о контакте» первого собеседника, с которым установлено соединение.
    contact: bool,
    /// Ждать первого настоящего контакта (например, запроса) и снять окно.
    wait_chat: bool,
    /// Подключиться к адресу сразу после запуска (проверка без кликов).
    connect: Option<String>,
    /// Адрес релея сразу после запуска (проверка без кликов).
    relay: Option<String>,
    /// Восстановить профиль из копии (с `--passphrase`) и выйти.
    restore: Option<PathBuf>,
    /// Снимок «Мои устройства».
    devices: bool,
    /// Снимок окна запроса привязки.
    pair_request: bool,
    /// Привязка нового устройства: ссылка `nodus://device#…` с экрана старого.
    pair: Option<String>,
    /// Восстановление аккаунта ключом восстановления (24 слова).
    recover: Option<String>,
    passphrase: Option<String>,
    /// Язык интерфейса на этот запуск (`ru`/`en`), иначе — настройка `ui.lang`.
    lang: Option<String>,
}

fn parse_args() -> Args {
    let mut args = Args {
        port: DEFAULT_PORT,
        ..Args::default()
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        // `--key=value` или `--key value`
        let (key, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(k, v)| (k, Some(v.to_owned())));
        let mut value = || inline.clone().or_else(|| it.next());
        match key {
            "--stress" => args.stress = value().and_then(|v| v.parse().ok()).unwrap_or(0),
            "--night" => args.night = true,
            "--lang" => args.lang = value(),
            "--demo" => args.demo = true,
            "--port" => args.port = value().and_then(|v| v.parse().ok()).unwrap_or(0),
            "--name" => args.name = value(),
            "--profile" => args.profile = value(),
            "--dialog" => args.dialog = true,
            "--viewer" => args.viewer = true,
            "--settings" => args.settings = true,
            "--group" => args.group = true,
            "--contact" => args.contact = true,
            "--devices" => args.devices = true,
            "--pair-request" => args.pair_request = true,
            "--wait-chat" => args.wait_chat = true,
            "--connect" => args.connect = value(),
            "--relay" => args.relay = value(),
            "--restore" => args.restore = value().map(PathBuf::from),
            "--pair" => args.pair = value(),
            "--recover" => args.recover = value(),
            "--passphrase" => args.passphrase = value(),
            "--chat" => args.chat = value().and_then(|v| v.parse().ok()).unwrap_or(0),
            "--shot" => args.shot = value().map(PathBuf::from),
            "--seed" => args.seed = true,
            "--menu" => args.menu = value().and_then(|v| v.parse().ok()),
            "--reply" => args.reply = value().and_then(|v| v.parse().ok()),
            "--forward" => args.forward = value().and_then(|v| v.parse().ok()),
            "--attach" => args.attach.push(PathBuf::from(value().unwrap_or_default())),
            "--query" => args.query = value(),
            "--find" => args.find = value(),
            "--size" => {
                if let Some((w, h)) = value().and_then(|v| {
                    v.split_once('x')
                        .map(|(a, b)| (a.parse().unwrap_or(800.0), b.parse().unwrap_or(600.0)))
                }) {
                    args.size = Some(Size::new(w, h));
                }
            }
            _ => {}
        }
    }
    args
}

impl App {
    fn new(args: &Args, engine: Engine) -> Self {
        // Заглушки — только на снимках: и обычный запуск, и `--demo` показывают
        // настоящие чаты (у `--demo` база в памяти).
        let chats = if args.shot.is_some() {
            demo::demo(args.stress)
        } else {
            vec![demo::saved()]
        };
        // Заглушки нумеруются после демо-сообщений, чтобы не подменять их.
        let next_id = chats
            .iter()
            .flat_map(|c| c.messages.iter().map(|m| m.id))
            .max()
            .unwrap_or(0)
            + 1;
        let (width, height) = args.size.map_or((800.0, 600.0), |s| (s.width, s.height));
        Self {
            night: args.night,
            lang_en: args.lang.as_deref() == Some("en"),
            lang_forced: args.lang.is_some(),
            theme_forced: args.night,
            selected: args.chat.min(chats.len() - 1),
            show_chat: args.chat > 0,
            chats,
            query: args.query.clone().unwrap_or_default(),
            width,
            height,
            at_bottom: true,
            pending: Vec::new(),
            editor: text_editor::Content::with_text(""),
            drafts: HashMap::new(),
            sending: Vec::new(),
            next_id,
            cursor: Point::ORIGIN,
            menu: args.menu.map(|id| Menu {
                id,
                at: Point::new(width * 0.56, height * 0.30),
            }),
            reply_to: args.reply,
            editing: None,
            stash: None,
            find: args.find.clone().map(|query| Search {
                query,
                hits: Vec::new(),
            }),
            global: Vec::new(),
            highlight: None,
            jump_to: None,
            selection: None,
            drag: None,
            selecting: None,
            contact: None,
            devices: None,
            pair_request: None,
            qr: None,
            forward: None,
            viewer: None,
            viewer_zoom: 1.0,
            recording: None,
            playing: None,
            call: None,
            backup: None,
            group_dialog: args.group.then(GroupDialog::default),
            group_info: None,
            members: Default::default(),
            typing: HashMap::new(),
            typed_at: None,
            requests_open: true,
            thumbs: HashMap::new(),
            attach_later: if args.wait_chat {
                args.attach.clone()
            } else {
                Vec::new()
            },
            invite: None,
            dialog: args.dialog.then(|| Dialog {
                target: String::new(),
                name: String::new(),
                error: None,
            }),
            settings: args.settings.then(|| Settings {
                name: String::new(),
                relay: String::new(),
                relay_fp: String::new(),
                port: String::new(),
                identity: None,
                storage: None,
            }),
            chat_menu: None,
            my_address: String::new(),
            relay: None,
            relay_fp: String::new(),
            connect_after_relay: args.relay.as_ref().and(args.connect.as_ref()).cloned(),
            who: String::new(),
            banner: None,
            focused: true,
            dnd: false,
            open_new: args.connect.is_some(),
            shot: args.shot.clone().map(|path| Shot {
                path,
                frames: 0,
                wait_contact: args.contact,
                wait_devices: args.devices,
                wait_chat: args.wait_chat,
                viewer: args.viewer,
            }),
            engine,
        }
    }

    /// Чат из базы в списке: новый — сразу после «Избранного».
    fn upsert_conversation(&mut self, c: &nodus_core::Conversation) -> bool {
        if let Some(chat) = self.chats.iter_mut().find(|x| x.id == c.id) {
            let reorder = chat.pinned != c.pinned;
            chat.apply(c);
            if reorder {
                self.sort_chats();
            }
            return false;
        }
        let at = self
            .chats
            .iter()
            .position(|x| x.id != SAVED_ID)
            .unwrap_or(self.chats.len());
        self.chats.insert(at, Chat::from_conversation(c));
        if self.selected >= at {
            self.selected += 1;
        }
        true
    }

    /// «Избранное» — первым, дальше закреплённые выше остальных; порядок внутри
    /// устойчив. Открытый чат остаётся открытым.
    pub fn sort_chats(&mut self) {
        let selected = self.chats[self.selected].id;
        self.chats.sort_by_key(|c| {
            if c.id == SAVED_ID {
                0
            } else if c.pinned {
                1
            } else {
                2
            }
        });
        self.selected = self.chat_index(selected).unwrap_or(0);
    }

    /// Чат удалён в ядре: убрать из списка; если он был открыт — соседний.
    fn remove_chat(&mut self, id: i64) {
        let Some(i) = self.chat_index(id) else {
            return;
        };
        let was_selected = i == self.selected;
        self.chats.remove(i);
        self.drafts.remove(&id);
        if self
            .contact
            .as_ref()
            .is_some_and(|c| c.conversation_id == id)
        {
            self.contact = None;
        }
        if i < self.selected {
            self.selected -= 1;
        }
        if was_selected {
            self.reply_to = None;
            self.editing = None;
            self.stash = None;
            self.pending.clear();
            self.editor = text_editor::Content::with_text(
                self.chats[self.selected].draft.as_deref().unwrap_or(""),
            );
        }
    }

    pub fn palette(&self) -> theme::Palette {
        if self.night { theme::NIGHT } else { theme::DAY }
    }

    fn chat_mut(&mut self) -> &mut Chat {
        &mut self.chats[self.selected]
    }

    fn chat_index(&self, id: i64) -> Option<usize> {
        self.chats.iter().position(|c| c.id == id)
    }

    /// Сообщение открытого чата.
    /// Собеседник в этом чате сейчас печатает (сигнал не старше TYPING_TTL).
    fn typing_now(&self, conversation_id: i64) -> bool {
        self.typing
            .get(&conversation_id)
            .is_some_and(|at| at.elapsed() < TYPING_TTL)
    }

    fn message(&self, id: i64) -> Option<CoreMessage> {
        self.chats[self.selected]
            .messages
            .iter()
            .find(|m| m.id == id)
            .cloned()
    }

    fn send(&mut self) -> Task<Message> {
        let text = self.editor.text().trim().to_owned();
        if text.is_empty() {
            return Task::none();
        }
        let change = if let Some(id) = self.editing.take() {
            // Текст не менялся — правки нет.
            if self.message(id).is_some_and(|m| m.text == text) {
                return Task::none();
            }
            self.stash = None;
            Change::Edit { id, text }
        } else {
            self.chat_mut().draft = None;
            Change::Send {
                text,
                reply_to: self.reply_to.take(),
            }
        };
        self.editor = text_editor::Content::with_text("");
        self.apply(change)
    }

    /// Файл в текущий чат; текст поля — подпись (как в Telegram). Во время правки
    /// файл уходит отдельным сообщением, а правка остаётся в поле.
    fn attach(&mut self, path: PathBuf) -> Task<Message> {
        let editing = self.editing.is_some();
        let text = if editing {
            String::new()
        } else {
            self.chat_mut().draft = None;
            self.editor.text().trim().to_owned()
        };
        if !editing {
            self.editor = text_editor::Content::with_text("");
        }
        let reply_to = if editing { None } else { self.reply_to.take() };
        self.apply(Change::Attach {
            path,
            text,
            reply_to,
        })
    }

    /// Картинка-вложение на месте — приготовить миниатюру (не в потоке интерфейса).
    fn thumb_for(&mut self, m: &CoreMessage) -> Task<Message> {
        if m.file != Some(FileState::Ready)
            || !m
                .attachment
                .as_ref()
                .is_some_and(|a| a.kind == FileKind::Image)
            || self.thumbs.contains_key(&m.id)
        {
            return Task::none();
        }
        self.thumbs.insert(m.id, Thumb::Loading);
        Task::future(load_thumb(self.engine.clone(), m.id))
    }

    fn apply(&mut self, c: Change) -> Task<Message> {
        let chat = &self.chats[self.selected];
        match command(chat.id, chat.core, &c) {
            Some(cmd) => call(&self.engine, cmd),
            None => {
                self.apply_local(c);
                Task::none()
            }
        }
    }

    fn apply_local(&mut self, c: Change) {
        let i = self.selected;
        match c {
            Change::Send { text, reply_to } => {
                let m = CoreMessage {
                    id: self.next_id,
                    conversation_id: self.chats[i].id,
                    sender: String::new(),
                    at: demo::now_ms(),
                    text,
                    attachment: None,
                    reply_to,
                    edited: false,
                    forwarded_from: None,
                    read: None,

                    reactions: Vec::new(),

                    service: false,
                    file: None,
                    state: Some(OutboxState::QueuedLocal),
                };
                self.next_id += 1;
                self.sending.push((m.id, Instant::now()));
                let _ = self.arrive(m);
            }
            // Заглушкам файл не нужен — только карточка: имя, размер, вид.
            Change::Attach {
                path,
                text,
                reply_to,
            } => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let lower = name.to_lowercase();
                let kind = if ["png", "jpg", "jpeg", "gif", "webp", "bmp"]
                    .iter()
                    .any(|ext| lower.ends_with(&format!(".{ext}")))
                {
                    FileKind::Image
                } else {
                    FileKind::Doc
                };
                let size = std::fs::metadata(&path)
                    .map(|m| nodus_core::human_len(m.len()))
                    .unwrap_or_default();
                let m = CoreMessage {
                    id: self.next_id,
                    conversation_id: self.chats[i].id,
                    sender: String::new(),
                    at: demo::now_ms(),
                    text,
                    attachment: Some(Attachment {
                        name,
                        size,
                        kind,
                        duration_ms: None,
                    }),
                    reply_to,
                    edited: false,
                    forwarded_from: None,
                    read: None,

                    reactions: Vec::new(),

                    service: false,
                    file: None,
                    state: Some(OutboxState::QueuedLocal),
                };
                self.next_id += 1;
                self.sending.push((m.id, Instant::now()));
                let _ = self.arrive(m);
            }
            Change::Edit { id, text } => {
                if let Some(m) = self.chats[i].messages.iter_mut().find(|m| m.id == id) {
                    m.text = text;
                    m.edited = true;
                }
            }
            Change::Delete(id) => {
                let conv = self.chats[i].id;
                self.remove(conv, id);
            }
            Change::Pin { id, on } => self.chats[i].pinned_message_id = on.then_some(id),
            Change::React { id, emoji, on } => {
                if let Some(m) = self.chats[i].messages.iter_mut().find(|m| m.id == id) {
                    toggle_reaction(m, &emoji, on);
                }
            }
        }
    }

    /// Новое или изменённое сообщение в чат `conversation_id`. Якорь снизу сам
    /// держит список у последнего сообщения, отдельная прокрутка не нужна.
    /// Открытый чат с видимым входящим сообщением считается прочитанным.
    fn arrive(&mut self, m: CoreMessage) -> Task<Message> {
        let Some(i) = self.chat_index(m.conversation_id) else {
            return Task::none();
        };
        let known = self.chats[i].messages.iter().any(|x| x.id == m.id)
            || self.pending.iter().any(|x| x.id == m.id);
        if known {
            // Изменившееся сообщение (правка, состояние доставки, прогресс файла).
            let thumb = self.thumb_for(&m);
            let i = self.chat_index(m.conversation_id).expect("индекс выше");
            if let Some(old) = self.chats[i].messages.iter_mut().find(|x| x.id == m.id) {
                *old = m;
            } else if let Some(old) = self.pending.iter_mut().find(|x| x.id == m.id) {
                *old = m;
            }
            return thumb;
        }
        let visible = i == self.selected && self.at_bottom;
        if i == self.selected && !self.at_bottom {
            self.pending.push(m.clone());
        } else {
            self.chats[i].messages.push(m.clone());
        }
        let thumb = self.thumb_for(&m);
        let chat = &mut self.chats[i];
        let mark = visible && chat.core && chat.loaded && !m.out();
        if mark {
            chat.read_up_to = m.id;
        }
        // Чужое сообщение не на виду: тост в приложении и значок в доке/на панели
        // (`request_user_attention`) — если чат не без звука и не «не беспокоить».
        let notify = !m.out()
            && !mark
            && !chat.muted
            && !self.dnd
            && chat.id != SAVED_ID
            && !m.text.is_empty();
        let title = chat.title.clone();
        let conversation_id = chat.id;
        if notify {
            self.banner = Some(format!(
                "Новое сообщение · {title}: {}",
                m.text
                    .lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(60)
                    .collect::<String>()
            ));
        }
        let read = if mark {
            call(&self.engine, Command::MarkRead { conversation_id })
        } else {
            Task::none()
        };
        let attention = if notify && !self.focused {
            iced::window::latest().and_then(|id| {
                iced::window::request_user_attention(
                    id,
                    Some(iced::window::UserAttention::Informational),
                )
            })
        } else {
            Task::none()
        };
        Task::batch([thumb, read, attention])
    }

    /// Сообщение удалено — в чате, в «ожидающих», в закрепе и в режимах композера.
    fn remove(&mut self, conversation_id: i64, id: i64) {
        if let Some(i) = self.chat_index(conversation_id) {
            let chat = &mut self.chats[i];
            chat.messages.retain(|m| m.id != id);
            if chat.pinned_message_id == Some(id) {
                chat.pinned_message_id = None;
            }
        }
        self.pending.retain(|m| m.id != id);
        self.thumbs.remove(&id);
        if self.reply_to == Some(id) {
            self.reply_to = None;
        }
        if self.highlight == Some(id) {
            self.highlight = None;
        }
        if self.editing == Some(id) {
            cancel_composer(self);
        }
    }

    /// Черновик чата `i` — в память, а «Избранного» — и в базу, если он изменился.
    fn store_draft(&mut self, i: usize) -> Task<Message> {
        let text = self.editor.text().trim().to_owned();
        let chat = &mut self.chats[i];
        let draft = (!text.is_empty()).then_some(text);
        if chat.draft == draft {
            return Task::none();
        }
        chat.draft = draft.clone();
        if !chat.core {
            return Task::none();
        }
        call(
            &self.engine,
            Command::SetDraft {
                conversation_id: chat.id,
                draft,
            },
        )
    }

    /// Синхронно, перед выходом: черновик чата из базы не теряется с окном.
    fn persist_draft_now(&mut self) {
        let chat = &self.chats[self.selected];
        if !chat.core {
            return;
        }
        let text = self.editor.text().trim().to_owned();
        let draft = (!text.is_empty()).then_some(text);
        if chat.draft != draft
            && let Err(e) = self.engine.call_blocking(Command::SetDraft {
                conversation_id: chat.id,
                draft,
            })
        {
            eprintln!("nodus: черновик не сохранён: {e}");
        }
    }

    fn flush_pending(&mut self) {
        let pending = std::mem::take(&mut self.pending);
        self.chat_mut().messages.extend(pending);
    }
}

fn cancel_composer(app: &mut App) {
    app.reply_to = None;
    if app.editing.take().is_some() {
        // Текст правки не становится черновиком: возвращаем то, что набивали.
        if let Some(stash) = app.stash.take() {
            app.editor = stash;
        }
    }
}

/// Переключить чат: черновик старого — в базу, черновик нового — в редактор.
fn select(app: &mut App, i: usize) -> Task<Message> {
    if i >= app.chats.len() || i == app.selected {
        return Task::none();
    }
    let old = app.selected;
    let draft = std::mem::replace(&mut app.editor, text_editor::Content::with_text(""));
    app.drafts.insert(app.chats[old].id, draft);
    let saved = app.store_draft(old);
    let new = app.chats[i].id;
    app.editor = app.drafts.remove(&new).unwrap_or_else(|| {
        text_editor::Content::with_text(app.chats[i].draft.as_deref().unwrap_or(""))
    });
    app.selected = i;
    app.pending.clear();
    app.at_bottom = true;
    app.show_chat = true;
    app.menu = None;
    app.chat_menu = None;
    app.reply_to = None;
    app.editing = None;
    app.stash = None;
    app.find = None;
    app.highlight = None;
    // Чат из базы читается при первом открытии; открытым — считается прочитанным.
    let chat = &app.chats[i];
    let mut tasks = vec![
        saved,
        iced::widget::operation::snap_to_end(MESSAGES.clone()),
        iced::widget::operation::focus(EDITOR.clone()),
    ];
    if chat.core {
        if !chat.loaded {
            tasks.push(load(&app.engine, chat.id, None));
        }
        tasks.push(call(
            &app.engine,
            Command::MarkRead {
                conversation_id: chat.id,
            },
        ));
    }
    Task::batch(tasks)
}

/// Страница сообщений чата из базы (последние 100 или 100 до `before`).
fn load(engine: &Engine, conversation_id: i64, before: Option<i64>) -> Task<Message> {
    Task::future(engine.call(Command::LoadMessages {
        conversation_id,
        before,
        limit: 100,
    }))
    .map(move |result| Message::Loaded {
        conversation_id,
        result: result
            .map_err(|e| e.to_string())
            .and_then(|reply| match reply {
                Reply::Messages(ms) => Ok(ms),
                other => Err(format!("ожидал сообщения, получил {other:?}")),
            }),
    })
}

/// Переход к найденному: открыть чат, показать сообщение (его самого, если
/// соседи ещё не подгружены) и подсветить.
/// Выделение мышью: от `anchor` до `head` — `(сообщение, символ)`; между ними
/// сообщения выделены целиком, как в TD.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Selection {
    pub anchor: (i64, usize),
    pub head: (i64, usize),
}

impl Selection {
    /// Диапазон в символах для сообщения `id` (`usize::MAX` — до конца); `None` — не задето.
    pub fn range_in(&self, msgs: &[CoreMessage], id: i64) -> Option<(usize, usize)> {
        let pos = |x: i64| msgs.iter().position(|m| m.id == x);
        let (ia, ih, i) = (pos(self.anchor.0)?, pos(self.head.0)?, pos(id)?);
        let (a, h) = (self.anchor.1, self.head.1);
        Some(match (i == ia, i == ih) {
            (true, true) => (a.min(h), a.max(h)),
            (true, false) if ia < ih => (a, usize::MAX),
            (true, false) => (0, a),
            (false, true) if ih > ia => (0, h),
            (false, true) => (h, usize::MAX),
            _ if i > ia.min(ih) && i < ia.max(ih) => (0, usize::MAX),
            _ => return None,
        })
    }
}

/// Выделенный фрагмент (все задетые сообщения через строку, без разметки) — для буфера.
fn selected_text(app: &App) -> Option<String> {
    let sel = app.selection?;
    let msgs = &app.chats[app.selected].messages;
    let parts: Vec<String> = msgs
        .iter()
        .filter_map(|m| {
            let (s, e) = sel.range_in(msgs, m.id)?;
            let plain: String = view::markup(&m.text).into_iter().map(|(t, _)| t).collect();
            Some(plain.chars().skip(s).take(e.saturating_sub(s)).collect())
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}

/// Отмеченные в режиме мультивыбора сообщения — в порядке чата.
fn selected_messages(app: &App) -> Vec<&CoreMessage> {
    let Some(ids) = &app.selecting else {
        return Vec::new();
    };
    app.chats[app.selected]
        .messages
        .iter()
        .filter(|m| ids.contains(&m.id))
        .collect()
}

/// Сообщение этого чата — на виду (цитата ответа, ссылка на сообщение).
/// Старше подгруженной страницы — дочитываем 100 сообщений до него.
fn jump_to_message(app: &mut App, id: i64) -> Task<Message> {
    app.highlight = Some(id);
    let chat = &app.chats[app.selected];
    if chat.messages.iter().any(|m| m.id == id) {
        return snap_to_message(id);
    }
    let conversation_id = chat.id;
    app.jump_to = Some(id);
    load(&app.engine, conversation_id, Some(id + 1))
}

fn snap_to_message(id: i64) -> Task<Message> {
    iced::widget::operation::snap_to(
        Id::from(format!("msg-{id}")),
        iced::widget::scrollable::RelativeOffset {
            x: None,
            y: Some(0.2),
        },
    )
}

/// Отдать ссылку системе: браузер или приложение по схеме.
fn open_url(url: &str) {
    let cmd = match std::env::consts::OS {
        "macos" => ("open", vec![url]),
        "windows" => ("cmd", vec!["/c", "start", "", url]),
        _ => ("xdg-open", vec![url]),
    };
    let _ = std::process::Command::new(cmd.0).args(cmd.1).spawn();
}

fn jump_to(app: &mut App, hit: SearchHit) -> Task<Message> {
    let m = hit.message;
    let Some(i) = app.chat_index(m.conversation_id) else {
        return Task::none();
    };
    let task = select(app, i);
    let chat = &mut app.chats[i];
    if let Err(pos) = chat.messages.binary_search_by_key(&m.id, |x| x.id) {
        // ponytail: вокруг найденного подгружаются соседние, когда сообщений
        // в чате станет больше страницы (сейчас 100).
        chat.messages.insert(pos, m.clone());
    }
    app.highlight = Some(m.id);
    Task::batch([
        task,
        // Найденное — на 20% ниже верхнего края, чтобы видеть и предыдущее.
        iced::widget::operation::snap_to(
            Id::from(format!("msg-{}", m.id)),
            iced::widget::scrollable::RelativeOffset {
                x: None,
                y: Some(0.2),
            },
        ),
    ])
}

fn apply_conversation(app: &mut App, c: &nodus_core::Conversation) -> Task<Message> {
    let created = app.upsert_conversation(c);
    if created && app.open_new {
        app.open_new = false;
        app.banner = None;
        let i = app.chat_index(c.id).unwrap_or(0);
        return Task::batch([select(app, i), Task::done(Message::FocusComposer)]);
    }
    Task::none()
}

/// Меню чата: закрепить (`pin`) или без звука; заглушки — в памяти.
fn chat_flag(app: &mut App, id: i64, on: bool, pin: bool) -> Task<Message> {
    app.chat_menu = None;
    let Some(i) = app.chat_index(id) else {
        return Task::none();
    };
    if !app.chats[i].core {
        if pin {
            app.chats[i].pinned = on;
            app.sort_chats();
        } else {
            app.chats[i].muted = on;
        }
        return Task::none();
    }
    call(
        &app.engine,
        if pin {
            Command::SetChatPinned {
                conversation_id: id,
                on,
            }
        } else {
            Command::SetChatMuted {
                conversation_id: id,
                on,
            }
        },
    )
}

/// Ход работы UI в stderr при `NODUS_TRACE=1` (как в ядре).
fn trace(s: impl std::fmt::Display) {
    if std::env::var_os("NODUS_TRACE").is_some() {
        eprintln!("nodus: ui: {s}");
    }
}

/// Команда ядру; ответ придёт сообщением `Message::Core`.
/// Состав группы: подпись чата и список участников.
fn group_members(engine: &Engine, conversation_id: i64) -> Task<Message> {
    Task::future(engine.call(Command::GroupMembers { conversation_id })).map(move |r| {
        let names = r.and_then(|r| match r {
            Reply::Members(names) => Ok(names),
            _ => Err("ожидали состав группы".into()),
        });
        Message::GroupMembers(conversation_id, names.map_err(|e| e.to_string()))
    })
}

fn call(engine: &Engine, cmd: Command) -> Task<Message> {
    Task::future(engine.call(cmd)).map(|r| Message::Core(r.map_err(|e| e.to_string())))
}

/// Поиск; ответ помечен запросом, чтобы устаревший результат не попал в поле.
fn search(engine: &Engine, query: String, conversation_id: Option<i64>) -> Task<Message> {
    let asked = query.clone();
    Task::future(engine.call(Command::Search {
        query,
        conversation_id,
        limit: SEARCH_LIMIT,
    }))
    .map(move |result| Message::SearchDone {
        query: asked.clone(),
        conversation_id,
        result: result
            .map_err(|e| e.to_string())
            .and_then(|reply| match reply {
                Reply::Search(hits) => Ok(hits),
                other => Err(format!("ожидал результаты поиска, получил {other:?}")),
            }),
    })
}

/// Демо-доставка: «отправка» → «доставлено» → «прочитано».
fn demo_state_after(elapsed_ms: i64) -> Option<OutboxState> {
    Some(if elapsed_ms >= 1400 {
        OutboxState::Read
    } else if elapsed_ms >= 700 {
        OutboxState::AckedByRecipient
    } else {
        return None;
    })
}

fn update(app: &mut App, message: Message) -> Task<Message> {
    match message {
        Message::SelectChat(i) => return select(app, i),
        Message::NextChat(forward) => {
            let n = app.chats.len();
            if n > 1 {
                let i = if forward {
                    (app.selected + 1) % n
                } else {
                    (app.selected + n - 1) % n
                };
                return select(app, i);
            }
        }
        Message::Send => {
            trace("отправить");
            return app.send();
        }
        Message::EditorAction(action) => {
            let typing = matches!(action, text_editor::Action::Edit(_));
            app.editor.perform(action);
            if app.editor.text().trim().is_empty() {
                app.typed_at = None;
            }
            // «Печатает…» — не чаще раза в TYPING_EVERY, пока в поле что-то есть.
            let chat = &app.chats[app.selected];
            if typing
                && chat.core
                && (chat.trust.is_some() || chat.group)
                && !app.editor.text().trim().is_empty()
                && app.typed_at.is_none_or(|at| at.elapsed() > TYPING_EVERY)
            {
                app.typed_at = Some(Instant::now());
                return call(
                    &app.engine,
                    Command::Typing {
                        conversation_id: chat.id,
                    },
                );
            }
        }
        Message::OpenMenu(id) => app.menu = Some(Menu { id, at: app.cursor }),
        Message::CloseMenu => app.menu = None,
        Message::Retry(id) => {
            app.menu = None;
            return call(&app.engine, Command::RetryMessage { id });
        }
        Message::Escape => {
            if app.viewer.take().is_some() {
                return Task::none();
            }
            if app.forward.take().is_some() {
                return Task::none();
            }
            if app.selecting.take().is_some() {
                return Task::none();
            }
            if app.menu.take().is_some()
                || app.chat_menu.take().is_some()
                || app.settings.take().is_some()
                || app.dialog.take().is_some()
                || app.contact.take().is_some()
                || app.group_info.take().is_some()
                || app.group_dialog.take().is_some()
            {
                return Task::none();
            }
            cancel_composer(app)
        }
        Message::Reply(m) => {
            app.menu = None;
            app.editing = None;
            app.stash = None;
            app.reply_to = Some(m.id);
            return iced::widget::operation::focus(EDITOR.clone());
        }
        Message::Edit(m) => {
            app.menu = None;
            app.reply_to = None;
            app.editing = Some(m.id);
            app.stash = Some(app.editor.clone());
            app.editor = text_editor::Content::with_text(&m.text);
            return iced::widget::operation::focus(EDITOR.clone());
        }
        Message::Copy(text) => {
            app.menu = None;
            return iced::clipboard::write(text);
        }
        Message::Pin(m, on) => {
            app.menu = None;
            return app.apply(Change::Pin { id: m.id, on });
        }
        Message::React(m, emoji, _) => {
            app.menu = None;
            let on = !m.reactions.iter().any(|r| r.emoji == emoji && r.mine);
            return app.apply(Change::React {
                id: m.id,
                emoji,
                on,
            });
        }
        Message::Delete(id) => {
            app.menu = None;
            return app.apply(Change::Delete(id));
        }
        Message::CancelComposer => cancel_composer(app),
        Message::FindToggle => {
            if app.find.take().is_some() {
                app.highlight = None;
            } else {
                app.find = Some(Search::default());
                return iced::widget::operation::focus(FIND.clone());
            }
        }
        Message::FindInput(q) => {
            let conv = app.chats[app.selected].id;
            let s = app.find.get_or_insert_with(Search::default);
            s.query = q.clone();
            s.hits.clear();
            return search(&app.engine, q, Some(conv));
        }
        Message::FindClose => {
            app.find = None;
            app.highlight = None;
            return iced::widget::operation::focus(EDITOR.clone());
        }
        Message::JumpTo(hit) => return jump_to(app, hit),
        Message::JumpToMessage(id) => return jump_to_message(app, id),
        Message::CopyLink(id) => {
            app.menu = None;
            return call(&app.engine, Command::MessageLink { id });
        }
        Message::TextPress(id, at) => {
            app.drag = Some((id, at));
            return Task::none();
        }
        Message::TextSelect(sel) => {
            app.selection = Some(sel);
            return Task::none();
        }
        Message::TextRelease => {
            app.drag = None;
            return Task::none();
        }
        Message::ClickAnywhere => {
            app.selection = None;
            return Task::none();
        }
        Message::CopySelection => {
            return match selected_text(app) {
                Some(text) => iced::clipboard::write(text),
                None => Task::none(),
            };
        }
        Message::SelectStart(id) => {
            app.menu = None;
            app.selection = None;
            app.selecting = Some(vec![id]);
            return Task::none();
        }
        Message::SelectCancel => {
            app.selecting = None;
            return Task::none();
        }
        Message::ToggleSelect(id) => {
            if let Some(ids) = &mut app.selecting {
                if ids.contains(&id) {
                    ids.retain(|x| *x != id);
                } else {
                    ids.push(id);
                }
            }
            return Task::none();
        }
        Message::SelectedCopy => {
            let texts: Vec<String> = selected_messages(app)
                .iter()
                .map(|m| view::preview_text(m))
                .collect();
            app.selecting = None;
            return iced::clipboard::write(texts.join("\n"));
        }
        Message::SelectedForward => {
            let ms: Vec<CoreMessage> = selected_messages(app).into_iter().cloned().collect();
            app.selecting = None;
            app.forward = (!ms.is_empty()).then_some(ms);
            return Task::none();
        }
        Message::SelectedDelete => {
            // Свои удаляются у всех, чужие — только у себя (так делает движок).
            let ids: Vec<i64> = selected_messages(app).iter().map(|m| m.id).collect();
            app.selecting = None;
            return Task::batch(ids.into_iter().map(|id| app.apply(Change::Delete(id))));
        }
        Message::OpenLink(url) => {
            app.menu = None;
            if url.starts_with(nodus_protocol::MSG_PREFIX) {
                return call(&app.engine, Command::OpenMessageLink { url });
            }
            open_url(&url);
            return Task::none();
        }
        Message::Search(q) => {
            app.query = q.clone();
            app.global.clear();
            return if q.trim().is_empty() {
                Task::none()
            } else {
                search(&app.engine, q, None)
            };
        }
        Message::SearchDone {
            query,
            conversation_id,
            result,
        } => {
            let hits = result.unwrap_or_else(|e| {
                eprintln!("nodus: поиск не выполнен: {e}");
                Vec::new()
            });
            match conversation_id {
                Some(_) => {
                    if let Some(s) = app.find.as_mut().filter(|s| s.query == query) {
                        s.hits = hits;
                    }
                }
                None => {
                    if app.query == query {
                        app.global = hits;
                    }
                }
            }
        }
        Message::Scrolled(viewport) => {
            // Якорь снизу: absolute_offset — это расстояние от нижнего края контента.
            app.at_bottom = viewport.absolute_offset().y <= 1.0;
            if app.at_bottom {
                app.flush_pending();
            }
        }
        Message::ScrollToEnd => {
            app.flush_pending();
            app.at_bottom = true;
            return iced::widget::operation::snap_to_end(MESSAGES.clone());
        }
        Message::ToggleTheme => {
            return update(app, Message::SetTheme(!app.night));
        }
        Message::SetLang(en) => {
            app.lang_en = en;
            app.lang_forced = true;
            i18n::set_en(en);
            return call(
                &app.engine,
                Command::SetSetting {
                    key: "ui.lang".into(),
                    value: if en { "en" } else { "ru" }.into(),
                },
            );
        }
        Message::ToggleDnd => {
            app.dnd = !app.dnd;
            return call(
                &app.engine,
                Command::SetSetting {
                    key: "notifications.dnd".into(),
                    value: if app.dnd { "1" } else { "0" }.into(),
                },
            );
        }
        Message::SetTheme(night) => {
            app.night = night;
            app.theme_forced = true;
            return call(
                &app.engine,
                Command::SetSetting {
                    key: "theme".into(),
                    value: if app.night { "night" } else { "day" }.into(),
                },
            );
        }
        Message::Window(event) => match event {
            window::Event::Focused => app.focused = true,
            window::Event::Unfocused => {
                app.focused = false;
                let i = app.selected;
                return app.store_draft(i);
            }
            window::Event::CloseRequested => {
                app.persist_draft_now();
                return iced::exit();
            }
            // Файл с приглашением, брошенный на окно «Новый чат».
            window::Event::FileDropped(path) if app.dialog.is_some() => {
                return load_invite(path);
            }
            // Файл, брошенный на окно чата, — вложение в этот чат.
            window::Event::FileDropped(path) => return app.attach(path),
            _ => {}
        },
        Message::CursorMoved(position) => app.cursor = position,
        Message::Tick(_) => {
            app.typing.retain(|_, at| at.elapsed() < TYPING_TTL);
            app.sending.retain(|(id, at)| {
                let Some(state) = demo_state_after(at.elapsed().as_millis() as i64) else {
                    return true;
                };
                let chat = &mut app.chats[app.selected];
                chat.messages
                    .iter_mut()
                    .chain(app.pending.iter_mut())
                    .filter(|m| m.id == *id)
                    .for_each(|m| m.state = Some(state));
                state != OutboxState::Read
            });
        }
        Message::WindowResized(size) => {
            app.width = size.width;
            app.height = size.height;
        }
        Message::Back => app.show_chat = false,
        Message::Frame(_) => {
            if let Some(shot) = app.shot.as_mut() {
                if shot.wait_contact && app.contact.is_none() {
                    return Task::none();
                }
                if shot.wait_devices
                    && app
                        .devices
                        .as_ref()
                        .is_none_or(|d| d.pair.is_none() || d.recovery.is_none())
                {
                    return Task::none();
                }
                if shot.wait_chat && app.chats.iter().all(|c| !c.core || c.trust.is_none()) {
                    return Task::none();
                }
                // Миниатюры картинок должны успеть приготовиться.
                if app.thumbs.values().any(|t| matches!(t, Thumb::Loading)) {
                    return Task::none();
                }
                if shot.viewer && app.viewer.is_none() {
                    return Task::none();
                }
                shot.frames += 1;
                if shot.frames == SHOT_FRAME {
                    return window::latest()
                        .and_then(window::screenshot)
                        .map(Message::ShotTaken);
                }
            }
        }
        Message::ShotTaken(screen) => {
            if let Some(shot) = app.shot.take() {
                save_png(&screen, &shot.path);
            }
            return iced::exit();
        }
        Message::Core(Ok(reply)) => match reply {
            Reply::Conversations(list) => {
                // Новый чат, появившийся, пока окно не следило, не открываем.
                app.open_new = false;
                for c in list {
                    let _ = apply_conversation(app, &c);
                }
            }
            Reply::Messages(ms) => {
                let conversation_id = ms.first().map_or(SAVED_ID, |m| m.conversation_id);
                return loaded(app, conversation_id, ms);
            }
            Reply::Settings(s) => {
                if !app.theme_forced {
                    app.night = s.get("theme").is_some_and(|v| v == "night");
                }
                app.dnd = s.get("notifications.dnd").is_some_and(|v| v == "1");
                if !app.lang_forced {
                    app.lang_en = s.get("ui.lang").is_some_and(|v| v == "en");
                    i18n::set_en(app.lang_en);
                }
                app.who = s.get("profile.name").cloned().unwrap_or_default();
                if let Some(d) = app.dialog.as_mut()
                    && d.name.is_empty()
                {
                    d.name = app.who.clone();
                }
                app.relay_fp = s.get("relay.fp").cloned().unwrap_or_default();
                if let Some(set) = app.settings.as_mut() {
                    set.relay_fp = app.relay_fp.clone();
                }
                if let Some(addr) = s.get("relay.address").filter(|a| !a.trim().is_empty())
                    && app.relay.as_ref().is_none_or(|(_, a)| a != addr)
                {
                    app.relay = Some((app.relay.as_ref().is_some_and(|(c, _)| *c), addr.clone()));
                }
                // Порт входящих из настроек — слушать с самого старта (M3).
                if app.my_address.is_empty()
                    && let Some(port) = s
                        .get("net.port")
                        .and_then(|v| v.trim().parse::<u16>().ok())
                        .filter(|p| *p > 0)
                {
                    return call(&app.engine, Command::StartListening { port });
                }
            }
            Reply::Listening(address) => {
                trace(format!("мой адрес {address}"));
                app.my_address = address;
                return call(&app.engine, Command::GetInvite);
            }
            Reply::Invite(url) => {
                // Скриптам-demo: ссылка в stdout (`NODUS_PRINT_INVITE=1`).
                if std::env::var_os("NODUS_PRINT_INVITE").is_some() {
                    // В файл stdout буферизуется — сливаем, чтобы скрипты не ждали.
                    println!("{url}");
                    let _ = std::io::Write::flush(&mut std::io::stdout());
                }
                app.qr = iced::widget::qr_code::Data::new(url.as_bytes()).ok();
                if url.starts_with("nodus://device#") {
                    // Привязка устройства — в лист «Мои устройства».
                    if let Some(d) = app.devices.as_mut() {
                        d.pair = Some(url);
                    }
                } else {
                    app.invite = Some(url);
                }
            }
            // Состав группы приходит отдельным сообщением (GroupMembers).
            Reply::Members(_) => {}
            Reply::Contact(info) => app.contact = Some(info),
            Reply::Devices(devices) => {
                if let Some(d) = app.devices.as_mut() {
                    d.devices = devices;
                }
            }
            Reply::Text(words) => {
                if let Some(d) = app.devices.as_mut() {
                    d.recovery = Some(words);
                }
            }
            Reply::Link(url) => return iced::clipboard::write(url),
            Reply::LinkTarget(m) => return jump_to_message(app, m.id),
            Reply::Conversation(c) => {
                let refresh = app.contact.is_some();
                let _ = app.upsert_conversation(&c);
                if let Some(i) = app.chat_index(c.id) {
                    let task = select(app, i);
                    return if refresh {
                        Task::batch([
                            task,
                            call(
                                &app.engine,
                                Command::Contact {
                                    conversation_id: c.id,
                                },
                            ),
                        ])
                    } else {
                        task
                    };
                }
                if refresh {
                    app.contact = None;
                }
            }
            Reply::Identity(info) => {
                app.who = info.name.clone();
                if let Some(s) = app.settings.as_mut() {
                    s.identity = Some(info);
                }
            }
            Reply::StorageStats(stats) => {
                if let Some(s) = app.settings.as_mut() {
                    s.storage = Some(stats);
                }
            }
            // Состояние приносят события; поиск приходит как `SearchDone`.
            Reply::Sent(_)
            | Reply::Message(_)
            | Reply::Ok
            | Reply::Draft
            | Reply::Setting
            | Reply::Search(_)
            | Reply::File(_) => {}
        },
        Message::Core(Err(e)) => {
            eprintln!("nodus: команда не выполнена: {e}");
            app.banner = Some(e.clone());
        }
        Message::Event(ev) => match ev.data {
            EventData::MessageAdded(m) | EventData::MessageUpdated(m) => return app.arrive(m),
            EventData::MessageDeleted {
                conversation_id,
                id,
            } => app.remove(conversation_id, id),
            EventData::ConversationUpdated(c) => {
                let task = apply_conversation(app, &c);
                if c.kind.is_group() {
                    // Состав мог измениться — подпись «N участников» обновляем.
                    let id = c.id;
                    return Task::batch([task, group_members(&app.engine, id)]);
                }
                return task;
            }
            EventData::ConversationDeleted(id) => app.remove_chat(id),
            EventData::SettingsChanged(key, value) => {
                // Имя уезжает в ссылку приглашения — пересобираем её.
                if key == "profile.name" && !app.my_address.is_empty() {
                    return call(&app.engine, Command::GetInvite);
                }
                if key == "relay.fp" {
                    app.relay_fp = value;
                    if let Some(s) = app.settings.as_mut() {
                        s.relay_fp = app.relay_fp.clone();
                    }
                }
            }
            EventData::Typing { conversation_id } => {
                app.typing.insert(conversation_id, Instant::now());
            }
            EventData::Presence {
                conversation_id,
                online,
            } => {
                if let Some(chat) = app.chats.iter_mut().find(|c| c.id == conversation_id)
                    && !chat.blocked
                {
                    chat.status = if online {
                        "в сети"
                    } else {
                        "не в сети"
                    }
                    .into();
                }
                if online && app.shot.as_ref().is_some_and(|s| s.wait_contact) {
                    return call(&app.engine, Command::Contact { conversation_id });
                }
                // Снимок с `--wait-chat`: открыть чат подключившегося.
                if online
                    && app.shot.as_ref().is_some_and(|s| s.wait_chat)
                    && let Some(i) = app
                        .chats
                        .iter()
                        .position(|c| c.id == conversation_id && c.core && c.trust.is_some())
                {
                    app.selected = i;
                    app.show_chat = true;
                }
                // `--attach` с `--wait-chat`: файлы уходят первому подключившемуся.
                if online
                    && !app.attach_later.is_empty()
                    && let Some(i) = app
                        .chats
                        .iter()
                        .position(|c| c.id == conversation_id && c.core && !c.blocked)
                {
                    app.selected = i;
                    let paths = std::mem::take(&mut app.attach_later);
                    return Task::batch(paths.into_iter().map(|path| app.attach(path)));
                }
            }
            EventData::Failed(text) | EventData::Notice(text) => app.banner = Some(text),
            EventData::PairRequest {
                conn_id,
                name,
                device,
            } => {
                app.pair_request = Some(PairRequest {
                    conn_id,
                    name,
                    device,
                })
            }
            EventData::Listening(address) => {
                trace(format!("мой адрес {address}"));
                app.my_address = address;
                if let Some(s) = app.settings.as_mut() {
                    s.port = app
                        .my_address
                        .rsplit(':')
                        .next()
                        .unwrap_or_default()
                        .to_owned();
                }
                return call(&app.engine, Command::GetInvite);
            }
            EventData::Call {
                call,
                conversation_id,
                state,
            } => {
                trace(format!("звонок {call}: {state:?}"));
                if state == CallState::Ended {
                    app.call = None;
                } else {
                    let since = app
                        .call
                        .as_ref()
                        .filter(|c| c.call == call && c.state == state)
                        .map_or(Instant::now(), |c| c.since);
                    let player = if state == CallState::Active {
                        Some(audio::StreamPlayer::new().unwrap_or_else(|e| panic!("динамик: {e}")))
                    } else {
                        None
                    };
                    app.call = Some(CallUi {
                        call,
                        conversation_id,
                        state,
                        since,
                        muted: false,
                        player,
                        video: None,
                        camera: None,
                    });
                }
            }
            EventData::Media { call, data, .. } => {
                if let Some(c) = app
                    .call
                    .as_mut()
                    .filter(|c| c.call == call && c.state == CallState::Active)
                {
                    match data.first() {
                        // Видео: JPEG → RGBA в окно (320×240, 10 кадров/с — успеваем).
                        Some(1) => {
                            if let Ok(img) = image::load_from_memory(&data[1..]) {
                                let rgba = img.to_rgba8();
                                let (w, h) = (rgba.width(), rgba.height());
                                c.video = Some(iced::widget::image::Handle::from_rgba(
                                    w,
                                    h,
                                    rgba.into_raw(),
                                ));
                            }
                        }
                        // Аудио: Opus (2) или µ-law (0) — в плеер.
                        Some(2) => {
                            if let Some(player) = &c.player {
                                player.push(&data[1..]);
                            }
                        }
                        _ => {
                            if let Some(player) = &c.player {
                                player.push_ulaw(&data[1..]);
                            }
                        }
                    }
                }
            }
            EventData::Relay { connected, address } => {
                trace(format!("релей: {connected} {address}"));
                app.relay = (!address.is_empty()).then_some((connected, address));
                // Отложенный `--connect`: у релея — через него, не вышло — напрямую.
                if let Some(target) = app.connect_after_relay.take() {
                    return call(&app.engine, Command::Connect { target });
                }
            }
        },
        Message::Todo => {}
        Message::NewChat => {
            trace("новый чат");
            if app.dialog.take().is_none() {
                app.dialog = Some(Dialog {
                    target: String::new(),
                    name: app.who.clone(),
                    error: None,
                });
                // Имя — из настроек; придёт с `Reply::Settings`.
                return Task::batch([
                    iced::widget::operation::focus(DIALOG_TARGET.clone()),
                    call(&app.engine, Command::GetSettings),
                ]);
            }
        }
        Message::GroupNew => {
            app.chat_menu = None;
            app.group_dialog = Some(GroupDialog::default());
        }
        Message::GroupAdd(id) => {
            app.chat_menu = None;
            app.group_info = None;
            app.group_dialog = Some(GroupDialog {
                add_to: Some(id),
                ..Default::default()
            });
        }
        Message::GroupName(name) => {
            if let Some(d) = app.group_dialog.as_mut() {
                d.name = name;
            }
        }
        Message::GroupToggle(id) => {
            if let Some(d) = app.group_dialog.as_mut()
                && !d.picked.insert(id)
            {
                d.picked.remove(&id);
            }
        }
        Message::GroupCreate => {
            let Some(d) = app.group_dialog.take() else {
                return Task::none();
            };
            let members: Vec<i64> = d.picked.into_iter().collect();
            let name = d.name.trim().to_owned();
            let cmd = match d.add_to {
                Some(conversation_id) => Command::GroupAdd {
                    conversation_id,
                    members,
                },
                None => Command::CreateGroup {
                    name: if name.is_empty() {
                        "Группа".into()
                    } else {
                        name
                    },
                    members,
                },
            };
            return call(&app.engine, cmd);
        }
        Message::GroupInfo(id) => {
            app.chat_menu = None;
            app.group_info = Some(id);
            return group_members(&app.engine, id);
        }
        Message::GroupMembers(id, Ok(names)) => {
            let status = participants(names.len());
            app.members.insert(id, names);
            if let Some(chat) = app.chats.iter_mut().find(|c| c.id == id) {
                chat.status = status;
            }
        }
        Message::GroupMembers(_, Err(e)) => app.banner = Some(e),
        Message::GroupRemove(id, member) => {
            let engine = app.engine.clone();
            return call(
                &app.engine,
                Command::GroupRemove {
                    conversation_id: id,
                    member,
                },
            )
            .then(move |_| group_members(&engine, id));
        }
        Message::GroupAdmin(id, member) => {
            let engine = app.engine.clone();
            return call(
                &app.engine,
                Command::GroupAdmin {
                    conversation_id: id,
                    member,
                },
            )
            .then(move |_| group_members(&engine, id));
        }
        Message::DialogClose => app.dialog = None,
        Message::DialogTarget(target) => {
            trace(format!("адрес или приглашение: {target:?}"));
            if let Some(d) = app.dialog.as_mut() {
                d.target = target;
                d.error = None;
            }
        }
        Message::DialogName(name) => {
            if let Some(d) = app.dialog.as_mut() {
                d.name = name.clone();
            }
            return call(
                &app.engine,
                Command::SetSetting {
                    key: "profile.name".into(),
                    value: name,
                },
            );
        }
        Message::Connect => {
            trace("добавить");
            let checked = app
                .dialog
                .as_ref()
                .map(|d| check_target(&d.target))
                .unwrap_or_else(|| Err(String::new()));
            let target = match checked {
                Ok(target) => target,
                Err(error) => {
                    if let Some(d) = app.dialog.as_mut() {
                        d.error = Some(error);
                    }
                    return iced::widget::operation::focus(DIALOG_TARGET.clone());
                }
            };
            app.open_new = true;
            app.dialog = None;
            return call(&app.engine, Command::Connect { target });
        }
        Message::CopyAddress => return iced::clipboard::write(app.my_address.clone()),
        Message::SettingsCopy(text) => return iced::clipboard::write(text),
        Message::OpenSettings => {
            if app.settings.take().is_none() {
                app.settings = Some(Settings {
                    name: app.who.clone(),
                    relay: app
                        .relay
                        .as_ref()
                        .map_or_else(String::new, |(_, a)| a.clone()),
                    relay_fp: app.relay_fp.clone(),
                    port: if app.my_address.is_empty() {
                        String::new()
                    } else {
                        app.my_address
                            .rsplit(':')
                            .next()
                            .unwrap_or_default()
                            .to_owned()
                    },
                    identity: None,
                    storage: None,
                });
                return Task::batch([
                    call(&app.engine, Command::GetIdentity),
                    call(&app.engine, Command::StorageStats),
                ]);
            }
        }
        Message::SettingsClose => {
            app.settings = None;
            return Task::done(Message::FocusComposer);
        }
        Message::SettingsName(name) => {
            if let Some(s) = app.settings.as_mut() {
                s.name = name.clone();
            }
            return call(
                &app.engine,
                Command::SetSetting {
                    key: "profile.name".into(),
                    value: name,
                },
            );
        }
        Message::SettingsRelay(addr) => {
            if let Some(s) = app.settings.as_mut() {
                s.relay = addr;
            }
        }
        Message::SettingsRelaySave => {
            let addr = app
                .settings
                .as_ref()
                .map_or_else(String::new, |s| s.relay.trim().to_owned());
            if let Some(s) = app.settings.as_mut() {
                s.relay = addr.clone();
            }
            return call(
                &app.engine,
                Command::SetSetting {
                    key: "relay.address".into(),
                    value: addr,
                },
            );
        }
        Message::SettingsPort(port) => {
            if let Some(s) = app.settings.as_mut() {
                s.port = port
                    .chars()
                    .filter(|c| c.is_ascii_digit())
                    .take(5)
                    .collect();
            }
        }
        Message::SettingsPortSave => {
            let port = app
                .settings
                .as_ref()
                .map_or_else(String::new, |s| s.port.trim().to_owned());
            return call(
                &app.engine,
                Command::SetSetting {
                    key: "net.port".into(),
                    value: port,
                },
            );
        }
        Message::ChatMenu(id) => {
            app.menu = None;
            app.chat_menu = Some(Menu { id, at: app.cursor });
        }
        Message::ChatPin(id, on) => return chat_flag(app, id, on, true),
        Message::ChatMute(id, on) => return chat_flag(app, id, on, false),
        Message::ChatRedial(id) => {
            app.chat_menu = None;
            return call(
                &app.engine,
                Command::Reconnect {
                    conversation_id: id,
                },
            );
        }
        Message::ChatBlock(id, on) => {
            app.chat_menu = None;
            return call(
                &app.engine,
                Command::SetChatBlocked {
                    conversation_id: id,
                    on,
                },
            );
        }
        Message::OpenContact => {
            let chat = &app.chats[app.selected];
            if chat.core && chat.id != SAVED_ID && !chat.group {
                return call(
                    &app.engine,
                    Command::Contact {
                        conversation_id: chat.id,
                    },
                );
            }
        }
        Message::ContactClose => app.contact = None,
        Message::RevokeDevice(id, pk) => {
            return call(
                &app.engine,
                Command::RevokeDevice {
                    conversation_id: id,
                    device_pk: pk,
                },
            );
        }
        Message::DevicesOpen => {
            app.devices = Some(DevicesSheet::default());
            return call(&app.engine, Command::OwnDevices);
        }
        Message::DevicesClose => app.devices = None,
        Message::PairRequestShown => {
            app.pair_request = Some(PairRequest {
                conn_id: 0,
                name: "Nodus — MacBook".into(),
                device: "0410 ffa4 44c2 86d3".into(),
            })
        }
        Message::PairApprove(approve) => {
            let Some(r) = app.pair_request.take() else {
                return Task::none();
            };
            return call(
                &app.engine,
                Command::PairApprove {
                    conn_id: r.conn_id,
                    approve,
                },
            );
        }
        Message::DevicesPair => return call(&app.engine, Command::PairInvite),
        Message::DevicesRecovery => return call(&app.engine, Command::RecoveryKey),
        Message::RevokeOwnDevice(pk) => {
            let task = call(&app.engine, Command::RevokeOwnDevice { device_pk: pk });
            return Task::batch([task, call(&app.engine, Command::OwnDevices)]);
        }
        Message::DevicesCopied(s) => {
            if let Some(d) = app.devices.as_mut() {
                d.copied = Some(s.clone());
            }
            return iced::clipboard::write(s);
        }
        Message::ContactConfirm(id) => {
            return call(
                &app.engine,
                Command::ConfirmSafetyCode {
                    conversation_id: id,
                },
            );
        }
        Message::ContactBlock(id, on) => {
            app.contact = None;
            return call(
                &app.engine,
                Command::SetChatBlocked {
                    conversation_id: id,
                    on,
                },
            );
        }
        Message::CopyInvite(url) => return iced::clipboard::write(url),
        Message::RequestsToggle => app.requests_open = !app.requests_open,
        Message::RequestAccept(id) => {
            return call(
                &app.engine,
                Command::AcceptRequest {
                    conversation_id: id,
                },
            );
        }
        Message::Forward(m) => {
            app.menu = None;
            app.forward = Some(vec![m]);
        }
        Message::ForwardTo(i) => {
            let Some(ms) = app.forward.take() else {
                return Task::none();
            };
            let Some(chat) = app.chats.get(i) else {
                return Task::none();
            };
            // Заглушка — сразу в память, как обычная отправка в неё.
            if !chat.core {
                return Task::batch(std::iter::once(select(app, i)).chain(ms.into_iter().map(
                    |m| {
                        app.apply(Change::Send {
                            text: m.text,
                            reply_to: None,
                        })
                    },
                )));
            }
            return Task::batch(ms.into_iter().map(|m| {
                call(
                    &app.engine,
                    Command::ForwardMessage {
                        id: m.id,
                        to: chat.id,
                    },
                )
            }));
        }
        Message::AttachPick => {
            return Task::future(async {
                rfd::AsyncFileDialog::new()
                    .set_title("Отправить файл")
                    .pick_file()
                    .await
                    .map_or(Message::Todo, |h| {
                        Message::AttachFile(h.path().to_path_buf())
                    })
            });
        }
        Message::AttachFile(path) => return app.attach(path),
        Message::Thumb(id, thumb) => {
            app.thumbs
                .insert(id, thumb.map_or(Thumb::Broken, Thumb::Image));
            // Снимок с `--viewer`: картинка готова — открыть её просмотрщиком.
            if matches!(app.thumbs.get(&id), Some(Thumb::Image(_)))
                && app.shot.as_ref().is_some_and(|s| s.viewer)
                && app.viewer.is_none()
                && let Some(m) = app.message(id)
            {
                return Task::future(open_attachment(app.engine.clone(), m));
            }
        }
        Message::FileSave(id) => {
            let name = app
                .message(id)
                .and_then(|m| m.attachment.map(|a| a.name))
                .unwrap_or_else(|| "nodus-file".into());
            return Task::future(async move {
                let picked = rfd::AsyncFileDialog::new()
                    .set_title("Сохранить файл")
                    .set_file_name(name)
                    .save_file()
                    .await;
                Message::FileSaveTo(id, picked.map(|h| h.path().to_path_buf()))
            });
        }
        Message::FileSaveTo(id, Some(path)) => {
            let engine = app.engine.clone();
            return Task::future(async move {
                let saved = match engine.call(Command::ReadFile { id }).await {
                    Ok(Reply::File(bytes)) => {
                        std::fs::write(&path, bytes).map_err(|e| format!("{}: {e}", path.display()))
                    }
                    Ok(_) => Err("у этого сообщения нет файла".into()),
                    Err(e) => Err(e.to_string()),
                };
                Message::FileSaved(saved)
            });
        }
        Message::FileSaveTo(_, None) | Message::FileSaved(Ok(())) => return Task::none(),
        Message::FileSaved(Err(error)) => {
            app.banner = Some(format!("Не удалось сохранить: {error}"));
            return Task::none();
        }
        Message::FileOpen(id) => {
            let Some(m) = app.message(id) else {
                return Task::none();
            };
            return Task::future(open_attachment(app.engine.clone(), m));
        }
        Message::ViewerClose => {
            app.viewer = None;
            app.viewer_zoom = 1.0;
        }
        Message::ViewerZoom(k) => {
            if app.viewer.is_some() {
                app.viewer_zoom = (app.viewer_zoom * k).clamp(0.2, 8.0);
            }
        }
        Message::ViewerFit => app.viewer_zoom = 1.0,
        Message::VoiceRecord => {
            if let Some(rec) = app.recording.take() {
                return voice_send(app, rec);
            }
            match audio::Capture::start() {
                Ok(capture) => {
                    app.recording = Some(Recording {
                        started: Instant::now(),
                        capture,
                    })
                }
                Err(e) => app.banner = Some(e),
            }
        }
        Message::VoiceCancel => {
            if let Some(rec) = app.recording.take() {
                let _ = rec.capture.finish();
            }
        }
        Message::VoiceTick => {
            let limit = Duration::from_millis(nodus_core::voice::MAX_MS as u64);
            if app
                .recording
                .as_ref()
                .is_some_and(|r| r.started.elapsed() >= limit)
            {
                let rec = app.recording.take().expect("проверили");
                return voice_send(app, rec);
            }
            if app.playing.as_ref().is_some_and(|p| p.handle.done()) {
                app.playing = None;
            }
        }
        Message::VoicePlay(id) => {
            if let Some(p) = app.playing.as_ref().filter(|p| p.id == id) {
                p.handle.toggle();
                return Task::none();
            }
            app.playing = None;
            let engine = app.engine.clone();
            return Task::future(async move {
                let bytes = match engine.call(Command::ReadFile { id }).await {
                    Ok(Reply::File(b)) => Ok(b),
                    Ok(_) => Err("файла у сообщения нет".into()),
                    Err(e) => Err(e.to_string()),
                };
                Message::VoiceLoaded(id, bytes)
            });
        }
        Message::Call => {
            let conversation_id = app.chats[app.selected].id;
            return call(&app.engine, Command::Call { conversation_id });
        }
        Message::CallAccept => {
            let Some(c) = &app.call else {
                return Task::none();
            };
            let conversation_id = c.conversation_id;
            return call(&app.engine, Command::CallAccept { conversation_id });
        }
        Message::CallHangup => {
            let Some(c) = &app.call else {
                return Task::none();
            };
            let conversation_id = c.conversation_id;
            return call(&app.engine, Command::CallHangup { conversation_id });
        }
        Message::CallToggleMute => {
            if let Some(c) = app.call.as_mut() {
                c.muted = !c.muted;
            }
        }
        Message::CallCamera => {
            if let Some(c) = app.call.as_mut().filter(|c| c.state == CallState::Active) {
                if c.camera.take().is_some() {
                    // Выключили: поток кадров кончится сам (отправитель умер).
                } else {
                    match camera::Camera::start() {
                        Ok((cam, rx)) => {
                            // Кадры — прямо движку, минуя окно (10 кадров/с JPEG).
                            let (engine, call) = (app.engine.clone(), c.call);
                            std::thread::Builder::new()
                                .name("nodus-call-video".into())
                                .spawn(move || {
                                    for frame in rx {
                                        let _ = engine.call_blocking(Command::CallVideo {
                                            call,
                                            data: frame,
                                        });
                                    }
                                })
                                .expect("поток видео");
                            c.camera = Some(cam);
                        }
                        Err(e) => app.banner = Some(e),
                    }
                }
            }
        }
        Message::CallMediaOut(chunk) => {
            if let Some(c) = &app.call
                && !c.muted
            {
                let call_id = c.call;
                return call(
                    &app.engine,
                    Command::CallOpus {
                        call: call_id,
                        data: chunk,
                    },
                );
            }
        }
        Message::BackupPick => {
            return Task::future(async {
                let picked = rfd::AsyncFileDialog::new()
                    .set_title("Резервная копия")
                    .set_file_name("nodus.backup")
                    .save_file()
                    .await;
                Message::BackupPicked(picked.map(|h| h.path().to_path_buf()))
            });
        }
        Message::BackupPicked(path) => {
            app.backup = path.map(|path| BackupSheet {
                path,
                passphrase: String::new(),
            });
        }
        Message::BackupPassphrase(pw) => {
            if let Some(b) = app.backup.as_mut() {
                b.passphrase = pw;
            }
        }
        Message::BackupSave => {
            let Some(b) = app.backup.take() else {
                return Task::none();
            };
            if b.passphrase.chars().count() < 4 {
                app.banner = Some("Пароль копии — от 4 знаков".into());
                return Task::none();
            }
            let engine = app.engine.clone();
            return Task::future(async move {
                let done = engine
                    .call(Command::ExportBackup {
                        path: b.path.clone(),
                        passphrase: b.passphrase,
                    })
                    .await
                    .map(|_| b.path.clone())
                    .map_err(|e| e.to_string());
                Message::BackupDone(done)
            });
        }
        Message::StorageClear => {
            // Удалить, пересчитать и перечитать открытый чат (состояния файлов).
            let engine = app.engine.clone();
            let conv = app.chats[app.selected].id;
            return Task::future(async move {
                let _ = engine.call(Command::ClearAttachments).await;
                Message::StorageCleared(conv)
            });
        }
        Message::StorageCleared(conv) => {
            return Task::batch([
                call(&app.engine, Command::StorageStats),
                load(&app.engine, conv, None),
            ]);
        }
        Message::BackupDone(result) => {
            app.banner = Some(match result {
                Ok(path) => format!("Резервная копия сохранена: {}", path.display()),
                Err(e) => format!("Копия не сохранилась: {e}"),
            });
        }
        Message::VoiceLoaded(id, result) => match result.and_then(|b| audio::Playing::start(&b)) {
            Ok(handle) => app.playing = Some(Playing { id, handle }),
            Err(e) => app.banner = Some(format!("Голосовое не воспроизводится: {e}")),
        },
        Message::FileOpened(_, Opened::System) => {}
        Message::FileOpened(_, Opened::Viewer(viewer)) => {
            app.viewer = Some(viewer);
            app.viewer_zoom = 1.0;
        }
        Message::FileOpened(_, Opened::Failed(error)) => {
            app.banner = Some(format!("Не удалось открыть: {error}"));
        }
        Message::FileRetry(id) => return call(&app.engine, Command::RetryFile { id }),
        Message::InvitePick => return pick_invite_file(),
        Message::InviteFile(path) => return load_invite(path),
        Message::InviteFileDone(result) => {
            if app.dialog.is_none() {
                app.dialog = Some(Dialog {
                    target: String::new(),
                    name: String::new(),
                    error: None,
                });
            }
            let d = app.dialog.as_mut().expect("окно открыто");
            match result {
                Ok(target) => {
                    d.target = target;
                    d.error = None;
                }
                Err(error) => d.error = Some(error),
            }
        }
        Message::ContactDelete(id) => {
            app.contact = None;
            return update(app, Message::ChatDelete(id));
        }
        Message::ChatDelete(id) => {
            app.chat_menu = None;
            app.group_info = None;
            if app.chat_index(id).is_some_and(|i| !app.chats[i].core) {
                app.remove_chat(id);
                return Task::none();
            }
            return call(
                &app.engine,
                Command::DeleteChat {
                    conversation_id: id,
                },
            );
        }
        Message::BannerClose => app.banner = None,
        Message::FocusComposer => {
            return iced::widget::operation::focus(EDITOR.clone());
        }
        Message::Loaded {
            conversation_id,
            result,
        } => {
            let ms = result.unwrap_or_else(|e| {
                app.banner = Some(format!("Не удалось прочитать сообщения: {e}"));
                Vec::new()
            });
            return loaded(app, conversation_id, ms);
        }
    }
    Task::none()
}

/// Страница сообщений из базы — в чат; пришедшее событиями позже страницы
/// (послать можно только из открытого чата) не теряется.
fn loaded(app: &mut App, conversation_id: i64, ms: Vec<CoreMessage>) -> Task<Message> {
    let Some(i) = app.chat_index(conversation_id) else {
        return Task::none();
    };
    // Дождались сообщения, к которому шли: скроллим к нему, а не вниз.
    let jump = app
        .jump_to
        .take()
        .filter(|id| ms.iter().any(|m| m.id == *id));
    let chat = &mut app.chats[i];
    let last = ms.last().map_or(0, |m| m.id);
    let mut later: Vec<CoreMessage> = chat
        .messages
        .iter()
        .filter(|m| m.id > last)
        .cloned()
        .collect();
    chat.messages = ms;
    chat.messages.append(&mut later);
    chat.loaded = true;
    let thumbs: Vec<_> = chat
        .messages
        .iter()
        .filter(|m| m.file.is_some())
        .cloned()
        .collect();
    let thumbs: Vec<_> = thumbs.iter().map(|m| app.thumb_for(m)).collect();
    if i == app.selected {
        app.at_bottom = true;
        let mut tasks = thumbs;
        if let Some(id) = jump {
            tasks.push(snap_to_message(id));
        } else {
            tasks.push(iced::widget::operation::snap_to_end(MESSAGES.clone()));
        }
        return Task::batch(tasks);
    }
    Task::batch(thumbs)
}

/// Прочитать вложение и приготовить миниатюру; декодирование — не в потоке
/// интерфейса.
async fn load_thumb(engine: Engine, id: i64) -> Message {
    let thumb = match engine.call(Command::ReadFile { id }).await {
        Ok(Reply::File(bytes)) => {
            let (tx, rx) = iced::futures::channel::oneshot::channel();
            std::thread::spawn(move || {
                let _ = tx.send(thumbnail(&bytes));
            });
            rx.await.ok().flatten()
        }
        _ => None,
    };
    Message::Thumb(id, thumb)
}

const TYPING_EVERY: Duration = Duration::from_millis(2500);
const TYPING_TTL: Duration = Duration::from_secs(5);

/// Чем закончилось «открыть вложение».
#[derive(Clone, Debug)]
pub enum Opened {
    /// Картинка — в просмотрщике поверх окна.
    Viewer(Viewer),
    /// Открыто системной программой (копия во временной папке).
    System,
    Failed(String),
}

/// Просмотрщик картинки: полный размер в памяти, без записи на диск.
#[derive(Clone, Debug)]
pub struct Viewer {
    pub id: i64,
    pub handle: iced::widget::image::Handle,
    pub caption: String,
}

/// Идущая резервная копия: куда и под каким паролем.
struct BackupSheet {
    path: PathBuf,
    passphrase: String,
}

/// Байты голосового файла или ошибка.
type LoadedVoice = Result<Vec<u8>, String>;

/// Идущая запись голосового: с какого момента и захват микрофона.
struct Recording {
    started: Instant,
    capture: audio::Capture,
}

/// Играющее голосовое сообщение.
struct Playing {
    id: i64,
    handle: audio::Playing,
}

/// Звонок 1:1 (M8): состояние, с какого момента, микрофон и воспроизведение.
struct CallUi {
    call: i64,
    conversation_id: i64,
    state: CallState,
    since: Instant,
    muted: bool,
    player: Option<audio::StreamPlayer>,
    /// Последний кадр видео собеседника и наша включённая камера (M8).
    video: Option<iced::widget::image::Handle>,
    camera: Option<camera::Camera>,
}

/// Запись закончена: короче полсекунды — не сообщение; иначе файл `.nvoice`
/// во временную папку и как вложение в открытый чат.
fn voice_send(app: &mut App, rec: Recording) -> Task<Message> {
    const MIN_SAMPLES: usize = nodus_core::voice::RATE as usize / 2;
    match rec.capture.finish() {
        Ok(pcm) if pcm.len() < MIN_SAMPLES => {
            app.banner = Some("Запись короче полсекунды — не отправлена".into());
            Task::none()
        }
        Ok(pcm) => match audio::encode(&pcm) {
            Ok(bytes) => {
                let nanos = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.subsec_nanos());
                let path = std::env::temp_dir().join(format!(
                    "nodus-voice-{}-{nanos}.{}",
                    std::process::id(),
                    nodus_core::voice::EXT
                ));
                if let Err(e) = std::fs::write(&path, bytes) {
                    app.banner = Some(format!("Запись не сохранена: {e}"));
                    return Task::none();
                }
                app.attach(path)
            }
            Err(e) => {
                app.banner = Some(format!("Запись не закодирована: {e}"));
                Task::none()
            }
        },
        Err(e) => {
            app.banner = Some(e);
            Task::none()
        }
    }
}

/// «Открыть вложение»: картинка — в просмотрщик (полный размер в памяти),
/// остальное — системной программой из временной папки.
async fn open_attachment(engine: Engine, m: CoreMessage) -> Message {
    let id = m.id;
    let bytes = match engine.call(Command::ReadFile { id }).await {
        Ok(Reply::File(bytes)) => bytes,
        Ok(_) => return Message::FileOpened(id, Opened::Failed("файла у сообщения нет".into())),
        Err(e) => return Message::FileOpened(id, Opened::Failed(e.to_string())),
    };
    if m.attachment
        .as_ref()
        .is_some_and(|a| a.kind == FileKind::Image)
    {
        let caption = m.text.clone();
        // Декодирование полного размера — не в потоке интерфейса.
        let (tx, rx) = iced::futures::channel::oneshot::channel();
        std::thread::spawn(move || {
            let _ = tx.send(
                image::load_from_memory(&bytes)
                    .ok()
                    .map(|img| img.to_rgba8())
                    .map(|rgba| Viewer {
                        id,
                        handle: iced::widget::image::Handle::from_rgba(
                            rgba.width(),
                            rgba.height(),
                            rgba.into_raw(),
                        ),
                        caption,
                    }),
            );
        });
        return match rx.await.ok().flatten() {
            Some(viewer) => Message::FileOpened(id, Opened::Viewer(viewer)),
            None => Message::FileOpened(id, Opened::Failed("картинка не разбирается".into())),
        };
    }
    Message::FileOpened(id, open_with_system(&m, &bytes))
}

/// Открыть документ той программой, что система выбрала для таких файлов.
/// Единственное место, где открытый файл попадает на диск (временная папка).
fn open_with_system(m: &CoreMessage, bytes: &[u8]) -> Opened {
    let path = open_path(
        m.attachment
            .as_ref()
            .map_or("nodus-file", |a| a.name.as_str()),
    );
    let mut cmd = std::process::Command::new(if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(target_os = "windows") {
        "explorer"
    } else {
        "xdg-open"
    });
    let opened = std::fs::create_dir_all(path.parent().unwrap_or(std::path::Path::new(".")))
        .and_then(|()| std::fs::write(&path, bytes))
        .and_then(|()| cmd.arg(&path).status())
        .map(|status| status.success());
    match opened {
        Ok(true) => Opened::System,
        Ok(false) => Opened::Failed(format!("{}: система не открыла", path.display())),
        Err(e) => Opened::Failed(format!("{}: {e}", path.display())),
    }
}

/// Куда положить копию для системной программы. Имя прислал собеседник: ни
/// разделителей, ни управляющих символов, ни скрытых имён.
fn open_path(name: &str) -> std::path::PathBuf {
    let clean: String = name
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '/' | '\\' | ':'))
        .collect();
    let name = if clean.is_empty() || clean.starts_with('.') {
        "nodus-file"
    } else {
        &clean
    };
    std::env::temp_dir().join("nodus-open").join(name)
}

/// Состояние миниатюры картинки-вложения.
#[derive(Clone)]
pub enum Thumb {
    Loading,
    Image(iced::widget::image::Handle),
    /// Файл на месте, но картинка не разобралась — покажем карточкой.
    Broken,
}

/// Уменьшенная копия для баббла: до 640 px по большей стороне, на экране — вдвое
/// меньше (чётко на Retina).
fn thumbnail(bytes: &[u8]) -> Option<iced::widget::image::Handle> {
    let full = image::load_from_memory(bytes).ok()?;
    // `resize` бережёт пропорции (в отличие от `thumbnail`).
    let small = full
        .resize(640, 640, image::imageops::FilterType::Triangle)
        .to_rgba8();
    Some(iced::widget::image::Handle::from_rgba(
        small.width(),
        small.height(),
        small.into_raw(),
    ))
}

fn save_png(screen: &window::Screenshot, path: &Path) {
    let image =
        image::RgbaImage::from_raw(screen.size.width, screen.size.height, screen.rgba.to_vec());
    match image {
        Some(image) => {
            if let Err(e) = image.save(path) {
                eprintln!("nodus: не удалось сохранить {path:?}: {e}");
            }
        }
        None => eprintln!("nodus: пустой снимок окна"),
    }
}

/// События ядра → сообщения приложения.
fn events() -> impl Stream<Item = Message> {
    let engine = ENGINE.get().expect("движок запущен до подписки").clone();
    iced::stream::channel(
        64,
        |mut output: iced::futures::channel::mpsc::Sender<Message>| async move {
            let mut events = engine.subscribe();
            while let Some(ev) = nodus_core::next_event(&mut events).await {
                if output.send(Message::Event(ev)).await.is_err() {
                    break;
                }
            }
        },
    )
}

fn subscription(app: &App) -> Subscription<Message> {
    let mut subs = vec![
        window::resize_events().map(|(_, size)| Message::WindowResized(size)),
        // Курсор — для меню под ним; потеря фокуса и закрытие — чтобы сохранить черновик.
        window::events().map(|(_, event)| Message::Window(event)),
        // События мыши и клавиатуры — все, даже перехваченные виджетами: курсор —
        // для меню под ним, Esc — закрыть меню или отменить ответ/правку.
        iced::event::listen_raw(|event, _status, _window| match event {
            iced::Event::Mouse(iced::mouse::Event::CursorMoved { position }) => {
                Some(Message::CursorMoved(position))
            }
            iced::Event::Keyboard(keyboard::Event::KeyPressed {
                key: keyboard::Key::Named(Named::Escape),
                ..
            }) => Some(Message::Escape),
            // ⌘N / Ctrl+N — новый чат, как в Telegram Desktop. Физическая клавиша:
            // раскладка (в русской на этой клавише «т») не должна мешать.
            iced::Event::Keyboard(keyboard::Event::KeyPressed {
                physical_key: keyboard::key::Physical::Code(keyboard::key::Code::KeyN),
                modifiers,
                ..
            }) if modifiers.command() || modifiers.control() => Some(Message::NewChat),
            // Ctrl+Tab / Ctrl+Shift+Tab — следующий / предыдущий чат, как в TD.
            iced::Event::Keyboard(keyboard::Event::KeyPressed {
                physical_key: keyboard::key::Physical::Code(keyboard::key::Code::Tab),
                modifiers,
                ..
            }) if modifiers.control() => Some(Message::NextChat(!modifiers.shift())),
            // Ctrl/Cmd+C — выделенный фрагмент сообщения (виджеты видят то же
            // событие раньше, поэтому пишем в буфер после них).
            iced::Event::Keyboard(keyboard::Event::KeyPressed {
                key: keyboard::Key::Character(c),
                modifiers,
                ..
            }) if c == "c" && modifiers.command() => Some(Message::CopySelection),
            iced::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left)) => {
                Some(Message::ClickAnywhere)
            }
            _ => None,
        }),
        iced::time::every(Duration::from_millis(700)).map(Message::Tick),
        Subscription::run(events),
    ];
    if app.shot.is_some() {
        subs.push(window::frames().map(Message::Frame));
    }
    // Запись и воспроизведение голосовых — таймер чаще (M7).
    if app.recording.is_some() || app.playing.is_some() {
        subs.push(iced::time::every(Duration::from_millis(250)).map(|_| Message::VoiceTick));
    }
    // Разговор идёт и микрофон включён — поток с микрофона движку (M8).
    if app
        .call
        .as_ref()
        .is_some_and(|c| c.state == CallState::Active && !c.muted)
    {
        subs.push(
            Subscription::run_with("nodus-call-mic", |_: &&str| audio::mic_chunks())
                .map(Message::CallMediaOut),
        );
    }
    Subscription::batch(subs)
}

/// Несколько сообщений в «Избранное» для снимков: ответ, правка, закреп.
fn seed(engine: &Engine) {
    let send = |text: &str, reply_to| {
        let Reply::Sent(m) = engine
            .call_blocking(Command::SendMessage {
                conversation_id: SAVED_ID,
                text: text.into(),
                reply_to,
            })
            .unwrap()
        else {
            unreachable!()
        };
        m
    };
    let a = send(
        "План на неделю: ревью протокола, спайк relay, мокапы настроек",
        None,
    );
    let b = send("Скинь, пожалуйста, макет к пятнице", Some(a.id));
    engine
        .call_blocking(Command::EditMessage {
            id: b.id,
            text: "Скинь, пожалуйста, макет к четвергу".into(),
        })
        .unwrap();
    let c = send(
        "Ссылка: https://github.com/libp2p/specs/blob/master/relay/README.md",
        None,
    );
    send(
        "Заметка: **спайк relay** до четверга, __черновик__ приложу. Проверка: `cargo test --locked` — и спросить @ян про отпуск",
        None,
    );
    engine
        .call_blocking(Command::SetPinned {
            conversation_id: SAVED_ID,
            message_id: Some(c.id),
        })
        .unwrap();
}

fn main() -> iced::Result {
    let args = parse_args();
    if args.seed && args.shot.is_none() && !args.demo {
        eprintln!("nodus: --seed работает только с --shot или --demo (база в памяти)");
        std::process::exit(2);
    }
    // Снимки, тесты и `--demo` — база в памяти; обычный запуск — зашифрованный
    // файл профиля, ключ в ключевнице. Не открылась — честно выходим, а не молча
    // теряем данные.
    // `--restore=<копия> --passphrase=<пароль>`: база и ключ на место — и выйти.
    if let Some(file) = &args.restore {
        let done = nodus_core::backup::restore_file(
            file,
            args.passphrase.as_deref().unwrap_or_default(),
            args.profile.as_deref(),
        );
        match done {
            Ok(ref path) => eprintln!("nodus: профиль восстановлен в {}", path.display()),
            Err(ref e) => eprintln!("nodus: восстановить не вышло: {e}"),
        }
        std::process::exit(if done.is_ok() { 0 } else { 1 });
    }
    let storage = if args.shot.is_some() || args.demo {
        nodus_core::Storage::open_in_memory()
    } else {
        nodus_core::Storage::open_profile(args.profile.as_deref())
    }
    .unwrap_or_else(|e| {
        eprintln!("nodus: не удалось открыть базу: {e}");
        std::process::exit(1);
    });
    // `--recover=<слова>`: этот профиль — устройство аккаунта с тем же корнем.
    // `--pair=<ссылка>`: корень придёт от старого устройства после подтверждения
    // (запрос уйдёт через релей, ссылка хранится в настройках до решения).
    let setup = if let Some(words) = &args.recover {
        nodus_core::parse_recovery_words(words)
            .and_then(|root| storage.adopt_root(&root))
            .map_err(|e| e.to_string())
    } else if let Some(link) = &args.pair {
        nodus_core::parse_device_link(link)
            .map_err(|e| e.to_string())
            .and_then(|l| {
                if !storage.is_fresh().map_err(|e| e.to_string())? {
                    return Err("профиль уже с собеседниками: привязка — только для нового (--profile=…)".into());
                }
                let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
                storage
                    .set_setting("pair.target", &hex(&l.aid))
                    .and_then(|_| storage.set_setting("pair.epk", &hex(&l.epk)))
                    .map_err(|e| e.to_string())?;
                if let Some(relay) = l.relay.filter(|r| !r.is_empty()) {
                    storage.set_setting("relay.address", &relay).map_err(|e| e.to_string())?;
                }
                eprintln!("nodus: ждём подтверждения привязки на старом устройстве (оно должно быть в сети)");
                Ok(())
            })
    } else {
        Ok(())
    };
    if let Err(e) = setup {
        eprintln!("nodus: привязка не удалась: {e}");
        std::process::exit(1);
    }
    // Вложения лежат рядом с базой профиля (в демо — во временном каталоге запуска).
    let files_dir = if args.shot.is_some() || args.demo {
        std::env::temp_dir().join(format!("nodus-demo-{}", std::process::id()))
    } else {
        nodus_core::default_db_path(args.profile.as_deref())
            .unwrap_or_else(|e| {
                eprintln!("nodus: не найден каталог профиля: {e}");
                std::process::exit(1);
            })
            .parent()
            .expect("у пути базы есть каталог")
            .join("files")
    };
    let engine = ENGINE.get_or_init(|| Engine::start_with_dir(storage, files_dir));
    if let Some(name) = &args.name
        && let Err(e) = engine.call_blocking(Command::SetSetting {
            key: "profile.name".into(),
            value: name.clone(),
        })
    {
        eprintln!("nodus: имя не сохранено: {e}");
    }
    if args.seed {
        seed(engine);
    }

    let settings = iced::Settings {
        fonts: vec![
            include_bytes!("../assets/fonts/OpenSans-Regular.ttf")
                .as_slice()
                .into(),
            include_bytes!("../assets/fonts/OpenSans-Italic.ttf")
                .as_slice()
                .into(),
            include_bytes!("../assets/fonts/OpenSans-SemiBold.ttf")
                .as_slice()
                .into(),
            include_bytes!("../assets/fonts/OpenSans-Bold.ttf")
                .as_slice()
                .into(),
        ],
        default_font: theme::REGULAR,
        default_text_size: 13.0.into(),
        ..iced::Settings::default()
    };
    let window = window::Settings {
        size: args.size.unwrap_or(Size::new(800.0, 600.0)),
        min_size: Some(Size::new(380.0, 480.0)),
        ..window::Settings::default()
    };
    let find_query = args.find.clone();
    let list_query = args.query.clone().filter(|q| !q.trim().is_empty());

    iced::application(
        move || {
            let mut app = App::new(&args, engine.clone());
            i18n::set_en(app.lang_en);
            // `--attach=<файл>` (можно несколько — альбом): в открытый чат сразу.
            let attach = Task::batch(
                args.attach
                    .clone()
                    .into_iter()
                    .filter(|_| !args.wait_chat)
                    .map(|path| app.attach(path)),
            );
            // `--forward=<id>`: список «Переслать…» для снимка.
            if let Some(id) = args.forward
                && let Some(m) = app.chats[app.selected].messages.iter().find(|m| m.id == id)
            {
                app.forward = Some(vec![m.clone()]);
            }
            (
                app,
                Task::batch([
                    window::latest()
                        .and_then(window::size)
                        .map(Message::WindowResized),
                    // Чаты, «Избранное» и настройки — из базы; снимки без сети.
                    call(engine, Command::ListConversations),
                    if args.port > 0 {
                        call(engine, Command::StartListening { port: args.port })
                    } else {
                        Task::none()
                    },
                    args.relay.as_ref().map_or_else(Task::none, |addr| {
                        call(
                            engine,
                            Command::SetSetting {
                                key: "relay.address".into(),
                                value: addr.clone(),
                            },
                        )
                    }),
                    if args.relay.is_some() && args.connect.is_some() {
                        Task::none()
                    } else {
                        args.connect.as_ref().map_or_else(Task::none, |target| {
                            call(
                                engine,
                                Command::Connect {
                                    target: target.clone(),
                                },
                            )
                        })
                    },
                    call(
                        engine,
                        Command::LoadMessages {
                            conversation_id: SAVED_ID,
                            before: None,
                            limit: 100,
                        },
                    ),
                    call(engine, Command::GetSettings),
                    if args.settings {
                        Task::batch([
                            call(engine, Command::GetIdentity),
                            call(engine, Command::StorageStats),
                        ])
                    } else {
                        Task::none()
                    },
                    if args.devices {
                        Task::batch([
                            Task::done(Message::DevicesOpen),
                            Task::done(Message::DevicesPair),
                            Task::done(Message::DevicesRecovery),
                        ])
                    } else {
                        Task::none()
                    },
                    if args.pair_request {
                        Task::done(Message::PairRequestShown)
                    } else {
                        Task::none()
                    },
                    find_query
                        .clone()
                        .map_or_else(Task::none, |q| search(engine, q, Some(SAVED_ID))),
                    list_query
                        .clone()
                        .map_or_else(Task::none, |q| search(engine, q, None)),
                    attach,
                ]),
            )
        },
        update,
        view::view,
    )
    .title(view::title)
    .subscription(subscription)
    .theme(|app: &App| app.palette().iced_theme())
    .window(window)
    .settings(settings)
    // Закрытие окна обрабатываем сами: сначала черновик — в базу.
    .exit_on_close_request(false)
    .run()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// «Избранное» с тремя сообщениями из настоящей базы (в памяти).
    /// Режим снимка: в списке есть заглушки (`--shot`; в tests окно не снимается).
    fn demo_args() -> Args {
        Args {
            shot: Some(std::path::PathBuf::new()),
            ..Args::default()
        }
    }

    fn saved_app() -> (Engine, App, Vec<CoreMessage>) {
        let engine = Engine::start(nodus_core::Storage::open_in_memory().unwrap());
        let ms: Vec<CoreMessage> = ["раз", "два", "три"]
            .into_iter()
            .map(|text| {
                let Reply::Sent(m) = engine
                    .call_blocking(Command::SendMessage {
                        conversation_id: SAVED_ID,
                        text: text.into(),
                        reply_to: None,
                    })
                    .unwrap()
                else {
                    unreachable!()
                };
                m
            })
            .collect();
        let mut app = App::new(&demo_args(), engine.clone());
        let _ = update(&mut app, Message::Core(Ok(Reply::Messages(ms.clone()))));
        (engine, app, ms)
    }

    /// Переход к сообщению вне подгруженной страницы: дочитываем до него и
    /// скроллим к нему (флаг снят), сообщение на странице — без дочитывания.
    #[test]
    fn jump_to_message_outside_page_loads_around_it() {
        let (_engine, mut app, ms) = saved_app();
        app.chats[app.selected]
            .messages
            .retain(|m| m.id != ms[0].id);
        let _ = update(&mut app, Message::JumpToMessage(ms[0].id));
        assert_eq!(
            (app.jump_to, app.highlight),
            (Some(ms[0].id), Some(ms[0].id))
        );
        let _ = update(&mut app, Message::Core(Ok(Reply::Messages(ms.clone()))));
        assert_eq!(app.jump_to, None);
        assert_eq!(app.chats[app.selected].messages.len(), 3);
        let _ = update(&mut app, Message::JumpToMessage(ms[1].id));
        assert_eq!(app.jump_to, None);
    }

    /// «Скрепка» в «Избранном»: файл уходит в ядро, приходит карточкой с
    /// состоянием «готово», миниатюра картинки готовится отдельно и попадает в кэш.
    #[test]
    fn file_attachment_gets_card_and_thumbnail() {
        let engine = Engine::start(nodus_core::Storage::open_in_memory().unwrap());
        let mut app = App::new(&demo_args(), engine.clone());
        let _ = update(&mut app, Message::Core(Ok(Reply::Messages(Vec::new()))));
        let mut events = engine.subscribe();
        let dir = std::env::temp_dir().join(format!("nodus-ui-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("картинка.png");
        image::RgbaImage::from_pixel(100, 60, image::Rgba([30, 144, 255, 255]))
            .save(&path)
            .unwrap();

        // Текст поля — подпись к файлу; команда уходит в ядро сразу.
        app.editor = text_editor::Content::with_text("смотри");
        let _ = update(&mut app, Message::AttachFile(path));
        assert!(app.editor.is_empty());
        let event = iced::futures::executor::block_on(nodus_core::next_event(&mut events)).unwrap();
        let EventData::MessageAdded(sent) = event.data.clone() else {
            panic!("ожидал новое сообщение, пришло {:?}", event.data)
        };
        assert_eq!(sent.text, "смотри");
        let _ = update(&mut app, Message::Event(event));
        let m = &app.chats[0].messages[0];
        let a = m.attachment.as_ref().expect("карточка");
        assert_eq!((a.name.as_str(), a.kind), ("картинка.png", FileKind::Image));
        assert_eq!(m.file, Some(FileState::Ready));
        assert!(matches!(app.thumbs.get(&m.id), Some(Thumb::Loading)));
        let id = m.id;

        let Message::Thumb(id, Some(handle)) =
            iced::futures::executor::block_on(load_thumb(engine.clone(), id))
        else {
            panic!("ожидал готовую миниатюру")
        };
        let _ = update(&mut app, Message::Thumb(id, Some(handle)));
        assert!(matches!(app.thumbs.get(&id), Some(Thumb::Image(_))));
        // То же сообщение снова (квитанция, прогресс) — миниатюра не готовится заново.
        let _ = update(
            &mut app,
            Message::Event(Event {
                id: 2,
                data: EventData::MessageUpdated(sent),
            }),
        );
        assert!(matches!(app.thumbs.get(&id), Some(Thumb::Image(_))));
        // Окно «сохранить» отменили — ничего не происходит; ошибка — полосой.
        let _ = update(&mut app, Message::FileSaveTo(id, None));
        let _ = update(&mut app, Message::FileSaved(Err("диск полный".into())));
        assert_eq!(
            app.banner.as_deref(),
            Some("Не удалось сохранить: диск полный")
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// «Печатает…»: сигнал собеседника зажигает индикатор, гаснет через TYPING_TTL;
    /// в пустом поле и в демо-чате сигнал не шлём.
    #[test]
    fn typing_indicator_lights_and_expires() {
        let engine = Engine::start(nodus_core::Storage::open_in_memory().unwrap());
        let mut app = App::new(&demo_args(), engine);
        let id = app.chats[0].id;
        let _ = update(
            &mut app,
            Message::EditorAction(text_editor::Action::Edit(text_editor::Edit::Insert('п'))),
        );
        assert!(app.typed_at.is_none(), "демо-чат — не сигналит");
        app.chats[0].core = true;
        app.chats[0].trust = Some(nodus_core::Trust::Confirmed);
        app.editor = text_editor::Content::new();
        let _ = update(
            &mut app,
            Message::EditorAction(text_editor::Action::Edit(text_editor::Edit::Insert('п'))),
        );
        assert!(app.typed_at.is_some());
        app.typed_at = None;
        let _ = update(
            &mut app,
            Message::Event(Event {
                id: 1,
                data: EventData::Typing {
                    conversation_id: id,
                },
            }),
        );
        assert!(app.typing_now(id));
        // Сигнал старше TYPING_TTL — очередной тик его гасит.
        app.typing.insert(id, Instant::now() - TYPING_TTL);
        let _ = update(&mut app, Message::Tick(Instant::now()));
        assert!(!app.typing_now(id));
    }

    /// «Открыть»: картинка — просмотрщиком (полный размер, без записи на диск),
    /// Esc закрывает; имя чужого документа не выведет путь за временную папку.
    #[test]
    fn image_opens_in_viewer_and_docs_get_a_safe_name() {
        let engine = Engine::start(nodus_core::Storage::open_in_memory().unwrap());
        let mut app = App::new(&demo_args(), engine.clone());
        let _ = update(&mut app, Message::Core(Ok(Reply::Messages(Vec::new()))));
        let mut events = engine.subscribe();
        let dir = std::env::temp_dir().join(format!("nodus-ui-view-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("вид.png");
        image::RgbaImage::from_pixel(400, 300, image::Rgba([30, 144, 255, 255]))
            .save(&path)
            .unwrap();
        let _ = update(&mut app, Message::AttachFile(path));
        let event = iced::futures::executor::block_on(nodus_core::next_event(&mut events)).unwrap();
        let EventData::MessageAdded(sent) = event.data.clone() else {
            panic!("ожидал новое сообщение, пришло {:?}", event.data)
        };
        let _ = update(&mut app, Message::Event(event));
        let m = app.chats[0].messages[0].clone();
        let Message::FileOpened(id, Opened::Viewer(viewer)) =
            iced::futures::executor::block_on(open_attachment(engine, m))
        else {
            panic!("картинка открывается просмотрщиком")
        };
        assert_eq!(id, sent.id);
        assert!(matches!(
            viewer.handle,
            iced::widget::image::Handle::Rgba {
                width: 400,
                height: 300,
                ..
            }
        ));
        assert_eq!(viewer.caption, sent.text);
        let _ = update(&mut app, Message::FileOpened(id, Opened::Viewer(viewer)));
        assert!(app.viewer.is_some());
        let _ = update(&mut app, Message::Escape);
        assert!(app.viewer.is_none());
        let name = |s: &str| {
            open_path(s)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        };
        assert_eq!(name("отчёт.pdf"), "отчёт.pdf");
        assert_eq!(name("../../etc/passwd"), "nodus-file");
        assert_eq!(name("C:\\Windows\\evil.exe"), "CWindowsevil.exe");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Миниатюра — не больше 640 px по большей стороне, пропорции сохранены.
    #[test]
    fn thumbnail_fits_640px() {
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::new(1600, 800))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let handle = thumbnail(png.get_ref()).expect("png разбирается");
        let iced::widget::image::Handle::Rgba { width, height, .. } = handle else {
            panic!("миниатюра — растр")
        };
        assert_eq!((width, height), (640, 320));
        assert!(thumbnail("не картинка".as_bytes()).is_none());
    }

    /// События и ответы ядра доходят до «Избранного» без дубликатов.
    #[test]
    fn core_messages_reach_saved_chat() {
        let engine = Engine::start(nodus_core::Storage::open_in_memory().unwrap());
        let mut app = App::new(&demo_args(), engine.clone());
        let _ = update(&mut app, Message::Core(Ok(Reply::Messages(Vec::new()))));
        assert!(app.chats[0].messages.is_empty());

        // Подписка — до команды: broadcast не хранит события для будущих подписчиков.
        let mut events = engine.subscribe();
        let sent = iced::futures::executor::block_on(engine.call(Command::SendMessage {
            conversation_id: SAVED_ID,
            text: "заметка".into(),
            reply_to: None,
        }))
        .unwrap();
        let Reply::Sent(sent) = sent else {
            panic!("ожидал сообщение")
        };
        let event = iced::futures::executor::block_on(nodus_core::next_event(&mut events)).unwrap();
        assert_eq!(event.id, 1);
        let _ = update(&mut app, Message::Event(event));
        assert_eq!(app.chats[0].messages, vec![sent.clone()]);

        // Повтор того же события не дублирует; прокручен вверх — ждёт в pending.
        let again = |id, m| {
            Message::Event(Event {
                id,
                data: EventData::MessageAdded(m),
            })
        };
        let _ = update(&mut app, again(2, sent.clone()));
        assert_eq!(app.chats[0].messages.len(), 1);
        app.at_bottom = false;
        let next = CoreMessage {
            id: sent.id + 1,
            ..sent.clone()
        };
        let _ = update(&mut app, again(3, next));
        assert_eq!((app.pending.len(), app.chats[0].messages.len()), (1, 1));
        let _ = update(&mut app, Message::ScrollToEnd);
        assert_eq!(app.chats[0].messages.len(), 2);
        assert!(app.pending.is_empty());
    }

    /// Команда ядра уходит из `update` сразу (ответ — будущим), поэтому в тесте
    /// после действия ждём её выполнения пустой командой и раздаём события.
    fn settle(
        engine: &Engine,
        events: &mut tokio::sync::broadcast::Receiver<Event>,
        app: &mut App,
    ) {
        engine.call_blocking(Command::GetSettings).unwrap();
        drain(events, app);
    }

    /// Выделение: якорь и указатель в одном сообщении и в разных (средние —
    /// целиком, оба направления), копируются символы без разметки, клик мимо —
    /// снимает, копирование не снимает.
    #[test]
    fn text_selection_copy_and_clear() {
        let (_engine, mut app, ms) = saved_app();
        let same = Selection {
            anchor: (ms[0].id, 1),
            head: (ms[0].id, 3),
        };
        let _ = update(&mut app, Message::TextSelect(same));
        assert_eq!(app.selection, Some(same));
        let _ = update(&mut app, Message::ClickAnywhere);
        assert_eq!(app.selection, None);
        // Через три сообщения: «раз», «два», «три» → «з», «два», «т».
        let across = Selection {
            anchor: (ms[0].id, 2),
            head: (ms[2].id, 1),
        };
        let _ = update(&mut app, Message::TextSelect(across));
        let _ = update(&mut app, Message::CopySelection);
        assert_eq!(app.selection, Some(across), "копирование не снимает");
        assert_eq!(selected_text(&app).as_deref(), Some("з\nдва\nт"));
        let back = Selection {
            anchor: (ms[2].id, 1),
            head: (ms[0].id, 2),
        };
        let _ = update(&mut app, Message::TextSelect(back));
        assert_eq!(selected_text(&app).as_deref(), Some("з\nдва\nт"));
        let m = CoreMessage {
            text: "**жирный** текст".into(),
            ..ms[0].clone()
        };
        let one = [m.clone()];
        assert_eq!(
            Selection {
                anchor: (m.id, 0),
                head: (m.id, 7)
            }
            .range_in(&one, m.id),
            Some((0, 7)),
            "символы — без учёта разметки"
        );
    }

    /// Мультивыбор: «Выбрать сообщения» включает режим с текущим сообщением,
    /// клик переключает отметку, «Удалить» убирает выбранные, Esc выходит из режима;
    /// «Переслать» открывает список для нескольких сообщений сразу.
    #[test]
    fn multi_select_delete_forward_and_cancel() {
        let (engine, mut app, ms) = saved_app();
        let mut events = engine.subscribe();
        let _ = update(&mut app, Message::SelectStart(ms[0].id));
        assert_eq!(app.selecting, Some(vec![ms[0].id]));
        assert!(app.menu.is_none());
        let _ = update(&mut app, Message::ToggleSelect(ms[2].id));
        let _ = update(&mut app, Message::ToggleSelect(ms[0].id));
        assert_eq!(app.selecting, Some(vec![ms[2].id]));
        let _ = update(&mut app, Message::SelectedForward);
        assert_eq!(
            app.forward
                .as_ref()
                .map(|v| v.iter().map(|m| m.id).collect::<Vec<_>>()),
            Some(vec![ms[2].id])
        );
        let _ = update(&mut app, Message::Escape);
        assert!(app.forward.is_none() && app.selecting.is_none());
        // Два выбранных — удалены из базы, третье осталось.
        let _ = update(&mut app, Message::SelectStart(ms[0].id));
        let _ = update(&mut app, Message::ToggleSelect(ms[1].id));
        let _ = update(&mut app, Message::SelectedDelete);
        assert!(app.selecting.is_none());
        settle(&engine, &mut events, &mut app);
        assert_eq!(
            app.chats[0]
                .messages
                .iter()
                .map(|m| m.id)
                .collect::<Vec<_>>(),
            [ms[2].id]
        );
        // Клик по сообщению в режиме — переключает; Esc — выходит.
        let _ = update(&mut app, Message::SelectStart(ms[2].id));
        let _ = update(&mut app, Message::ToggleSelect(ms[2].id));
        assert_eq!(app.selecting, Some(vec![]));
        let _ = update(&mut app, Message::Escape);
        assert!(app.selecting.is_none());
    }

    /// Меню сообщения в «Избранном»: каждое действие доходит до базы и обратно событием.
    #[test]
    fn menu_actions_in_saved_chat() {
        let (engine, mut app, ms) = saved_app();
        let mut events = engine.subscribe();
        assert_eq!(
            command(SAVED_ID, true, &Change::Delete(5)),
            Some(Command::DeleteMessage { id: 5 })
        );
        assert_eq!(command(2, false, &Change::Delete(5)), None);

        // Меню открывается под курсором, Esc закрывает его, а потом — композер.
        app.cursor = Point::new(300.0, 200.0);
        let _ = update(&mut app, Message::OpenMenu(ms[1].id));
        assert_eq!(
            app.menu,
            Some(Menu {
                id: ms[1].id,
                at: Point::new(300.0, 200.0)
            })
        );
        let _ = update(&mut app, Message::Escape);
        assert!(app.menu.is_none());

        // Ответ: следующая отправка уходит с цитатой, полоса исчезает.
        let _ = update(&mut app, Message::Reply(ms[0].clone()));
        assert_eq!(app.reply_to, Some(ms[0].id));
        app.editor = text_editor::Content::with_text("  ответ  ");
        let _ = update(&mut app, Message::Send);
        assert!(app.reply_to.is_none() && app.editor.text().is_empty());
        settle(&engine, &mut events, &mut app);
        let answer = app.chats[0].messages.last().unwrap().clone();
        assert_eq!(
            (answer.text.as_str(), answer.reply_to),
            ("ответ", Some(ms[0].id))
        );

        // Правка: текст сообщения — в редактор, черновик — в сторону; Esc возвращает черновик.
        app.editor = text_editor::Content::with_text("черновик");
        let _ = update(&mut app, Message::Edit(ms[1].clone()));
        assert_eq!((app.editing, app.reply_to), (Some(ms[1].id), None));
        assert!(app.editor.text().contains("два"));
        let _ = update(&mut app, Message::Escape);
        assert_eq!(
            (app.editing, app.editor.text()),
            (None, "черновик".to_owned())
        );
        let _ = update(&mut app, Message::Edit(ms[1].clone()));
        app.editor = text_editor::Content::with_text("два (правка)");
        let _ = update(&mut app, Message::Send);
        assert!(app.editing.is_none());
        settle(&engine, &mut events, &mut app);
        let edited = app.chats[0].messages[1].clone();
        assert_eq!(
            (edited.text.as_str(), edited.edited),
            ("два (правка)", true)
        );
        // Тот же текст — без правки, редактор не очищается.
        let _ = update(&mut app, Message::Edit(edited.clone()));
        let _ = update(&mut app, Message::Send);
        assert_eq!(app.editor.text(), "два (правка)");
        let _ = update(&mut app, Message::CancelComposer);
        settle(&engine, &mut events, &mut app);
        assert_eq!(app.chats[0].messages[1], edited);

        // Закреп и удаление: удаление закреплённого снимает закреп.
        let _ = update(&mut app, Message::Pin(ms[2].clone(), true));
        settle(&engine, &mut events, &mut app);
        assert_eq!(app.chats[0].pinned_message_id, Some(ms[2].id));
        let _ = update(&mut app, Message::Delete(ms[2].id));
        settle(&engine, &mut events, &mut app);
        assert_eq!(app.chats[0].pinned_message_id, None);
        assert_eq!(app.chats[0].messages.len(), 3, "раз, два, ответ");
        let Reply::Messages(rest) = engine
            .call_blocking(Command::LoadMessages {
                conversation_id: SAVED_ID,
                before: None,
                limit: 10,
            })
            .unwrap()
        else {
            unreachable!()
        };
        assert_eq!(rest.len(), 3);
    }

    /// Те же действия в чате-заглушке меняют только память.
    #[test]
    fn menu_actions_in_stub_chat() {
        let engine = Engine::start(nodus_core::Storage::open_in_memory().unwrap());
        let mut app = App::new(&demo_args(), engine.clone());
        let _ = update(&mut app, Message::SelectChat(1));
        assert_eq!(app.selected, 1);
        let pinned = app.chats[1].pinned_message_id.unwrap();
        let m = app.chats[1].messages[0].clone();
        let n = app.chats[1].messages.len();

        let _ = update(&mut app, Message::Delete(pinned));
        assert_eq!(
            (app.chats[1].pinned_message_id, app.chats[1].messages.len()),
            (None, n - 1)
        );
        let _ = update(&mut app, Message::Edit(m.clone()));
        app.editor = text_editor::Content::with_text("новый текст");
        let _ = update(&mut app, Message::Send);
        assert_eq!(
            (
                app.chats[1].messages[0].text.as_str(),
                app.chats[1].messages[0].edited
            ),
            ("новый текст", true)
        );
        let _ = update(&mut app, Message::Reply(m.clone()));
        app.editor = text_editor::Content::with_text("ответ");
        let _ = update(&mut app, Message::Send);
        assert_eq!(app.chats[1].messages.last().unwrap().reply_to, Some(m.id));
        assert_eq!(
            app.chats[1].messages.len(),
            n,
            "удалили одно, добавили одно"
        );
        let _ = update(&mut app, Message::Pin(m.clone(), true));
        assert_eq!(app.chats[1].pinned_message_id, Some(m.id));
        // База не тронута: в «Избранном» пусто.
        let Reply::Messages(saved) = engine
            .call_blocking(Command::LoadMessages {
                conversation_id: SAVED_ID,
                before: None,
                limit: 10,
            })
            .unwrap()
        else {
            unreachable!()
        };
        assert!(saved.is_empty());
    }

    /// Окно настроек показывает сведения о себе из ядра; меню чата закрепляет,
    /// выключает звук и удаляет (заглушки — в памяти), «Избранное» не удаляется.
    #[test]
    fn settings_and_chat_menu() {
        let (engine, mut app, _) = saved_app();
        let _ = update(&mut app, Message::OpenSettings);
        assert!(app.settings.is_some());
        let Reply::Identity(info) = engine.call_blocking(Command::GetIdentity).unwrap() else {
            unreachable!()
        };
        let _ = update(&mut app, Message::Core(Ok(Reply::Identity(info.clone()))));
        assert_eq!(
            app.settings.as_ref().and_then(|s| s.identity.as_ref()),
            Some(&info)
        );
        assert_eq!(app.who, info.name);
        let _ = update(&mut app, Message::SetTheme(true));
        assert!(app.night);
        let _ = update(&mut app, Message::Escape);
        assert!(app.settings.is_none());

        let id = app.chats[2].id;
        let selected = app.chats[app.selected].id;
        let _ = update(&mut app, Message::ChatMenu(id));
        assert_eq!(
            app.chat_menu,
            Some(Menu {
                id,
                at: Point::ORIGIN
            })
        );
        let _ = update(&mut app, Message::ChatPin(id, true));
        assert!(app.chat_menu.is_none());
        assert_eq!(
            app.chats[1].id, id,
            "закреплённый — сразу после «Избранного»"
        );
        assert_eq!(app.chats[app.selected].id, selected);
        let _ = update(&mut app, Message::ChatMute(id, true));
        assert!(app.chats[1].muted);
        let _ = update(&mut app, Message::ChatDelete(id));
        assert!(app.chat_index(id).is_none());
        assert_eq!(app.chats[app.selected].id, selected);
        assert_eq!(app.chats[0].id, SAVED_ID);
        // Удаление открытого чата-заглушки открывает соседний; из ядра — событием.
        let _ = update(&mut app, Message::SelectChat(1));
        let open = app.chats[app.selected].id;
        assert!(!app.chats[app.selected].core);
        let _ = update(&mut app, Message::ChatDelete(open));
        assert!(app.chat_index(open).is_none());
        assert_ne!(app.chats[app.selected].id, open);
        let (before, neighbour) = (app.chats.len(), app.chats[1].id);
        let _ = update(
            &mut app,
            Message::Event(Event {
                id: 0,
                data: EventData::ConversationDeleted(neighbour),
            }),
        );
        assert_eq!(app.chats.len(), before - 1);
        assert!(app.chat_index(neighbour).is_none());
    }

    /// Ctrl+Tab и Ctrl+Shift+Tab листают чаты по кругу, как в TD.
    #[test]
    fn next_chat_wraps_around() {
        let (_, mut app, _) = saved_app();
        assert!(app.chats.len() > 1, "в демо есть заглушки");
        let n = app.chats.len();
        let _ = update(&mut app, Message::NextChat(true));
        assert_eq!(app.selected, 1);
        let _ = update(&mut app, Message::NextChat(false));
        assert_eq!(app.selected, 0);
        let _ = update(&mut app, Message::NextChat(false));
        assert_eq!(app.selected, n - 1);
    }

    /// Переход к найденному открывает чат, вставляет сообщение и подсвечивает.
    #[test]
    fn jump_to_hit() {
        let (_, mut app, ms) = saved_app();
        let _ = update(
            &mut app,
            Message::Core(Ok(Reply::Messages(vec![ms[0].clone(), ms[2].clone()]))),
        );
        let _ = update(&mut app, Message::SelectChat(2));
        assert_eq!(app.selected, 2);
        let _ = update(
            &mut app,
            Message::JumpTo(SearchHit {
                conversation_title: "Избранное".into(),
                message: ms[1].clone(),
            }),
        );
        assert_eq!((app.selected, app.highlight), (0, Some(ms[1].id)));
        assert_eq!(app.chats[0].messages, ms);
        // Повторный переход ничего не дублирует.
        let _ = update(
            &mut app,
            Message::JumpTo(SearchHit {
                conversation_title: String::new(),
                message: ms[1].clone(),
            }),
        );
        assert_eq!(app.chats[0].messages, ms);
    }

    /// Результат поиска попадает только в ту строку, для которой его попросили.
    #[test]
    fn search_results_match_query() {
        let (_, mut app, ms) = saved_app();
        let hit = |m: &CoreMessage| SearchHit {
            conversation_title: "Избранное".into(),
            message: m.clone(),
        };
        let _ = update(&mut app, Message::Search("раз".into()));
        let done =
            |query: &str, conversation_id: Option<i64>, hits: Vec<SearchHit>| Message::SearchDone {
                query: query.into(),
                conversation_id,
                result: Ok(hits),
            };
        let _ = update(&mut app, done("старый", None, vec![hit(&ms[1])]));
        assert!(app.global.is_empty(), "устаревший запрос");
        let _ = update(&mut app, done("раз", None, vec![hit(&ms[0])]));
        assert_eq!(app.global.len(), 1);
        let _ = update(&mut app, Message::Search("  ".into()));
        assert!(app.global.is_empty());

        let _ = update(&mut app, Message::FindToggle);
        assert_eq!(app.find.as_ref(), Some(&Search::default()));
        let _ = update(&mut app, Message::FindInput("два".into()));
        assert!(app.find.as_ref().unwrap().hits.is_empty());
        let _ = update(&mut app, done("два", Some(SAVED_ID), vec![hit(&ms[1])]));
        assert_eq!(app.find.as_ref().unwrap().hits.len(), 1);
        let _ = update(&mut app, Message::FindClose);
        assert!(app.find.is_none());
    }

    /// Все события, накопленные к этому моменту, доходят до приложения.
    fn drain(events: &mut tokio::sync::broadcast::Receiver<Event>, app: &mut App) {
        while let Ok(ev) = events.try_recv() {
            let _ = update(app, Message::Event(ev));
        }
    }

    /// Ссылка приглашения проверяется в окне «Новый чат» (битая не пускает),
    /// контакт по ней получает доверие «по приглашению»; «Информация о
    /// контакте» открывается по шапке, показывает код безопасности; подтверждение
    /// кода, блокировка и удаление уходят в ядро и возвращаются в список.
    #[test]
    fn invite_dialog_and_contact_sheet() {
        let peer = Engine::start(nodus_core::Storage::open_in_memory().unwrap());
        let Reply::Listening(_) = peer
            .call_blocking(Command::StartListening { port: 0 })
            .unwrap()
        else {
            unreachable!()
        };
        let Reply::Invite(url) = peer.call_blocking(Command::GetInvite).unwrap() else {
            unreachable!()
        };

        let (engine, mut app, _) = saved_app();
        let _ = update(&mut app, Message::Core(Ok(Reply::Invite(url.clone()))));
        assert_eq!(app.invite.as_deref(), Some(url.as_str()));
        let _ = update(&mut app, Message::NewChat);
        app.dialog.as_mut().unwrap().target = "nodus://invite#abc".into();
        let _ = update(&mut app, Message::Connect);
        assert!(
            app.dialog.as_ref().is_some_and(|d| d
                .error
                .as_deref()
                .is_some_and(|e| e.contains("приглашения"))),
            "битая ссылка — ошибка под полем"
        );
        let mut other = url.clone();
        other.replace_range(24..28, &url[28..32]);
        app.dialog.as_mut().unwrap().target = other;
        let _ = update(&mut app, Message::Connect);
        assert!(
            app.dialog.as_ref().is_some_and(|d| d.error.is_some()),
            "переставленные байты ссылки — не та подпись"
        );
        app.dialog.as_mut().unwrap().target = url.clone();
        let _ = update(&mut app, Message::Connect);
        assert!(app.dialog.is_none() && app.open_new);
        assert_eq!(
            engine
                .call_blocking(Command::Connect { target: url })
                .unwrap(),
            Reply::Ok
        );
        let mut events = engine.subscribe();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let chat = loop {
            drain(&mut events, &mut app);
            if let Some(i) = app
                .chats
                .iter()
                .position(|c| c.trust.is_some() && c.status == "в сети")
            {
                break app.chats[i].clone();
            }
            assert!(std::time::Instant::now() < deadline, "движок не отозвался");
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert_eq!(chat.trust, Some(nodus_core::Trust::Invite));
        assert_eq!(app.chats[app.selected].id, chat.id, "новый чат открыт");
        let id = chat.id;

        let _ = update(&mut app, Message::OpenContact);
        let Reply::Contact(info) = engine
            .call_blocking(Command::Contact {
                conversation_id: id,
            })
            .unwrap()
        else {
            unreachable!()
        };
        assert!(info.online);
        assert_eq!(info.trust, nodus_core::Trust::Invite);
        assert_eq!(info.safety_code.split(' ').count(), 8);
        let _ = update(&mut app, Message::Core(Ok(Reply::Contact(info))));
        assert!(app.contact.is_some());
        let _ = update(&mut app, Message::ContactConfirm(id));
        let Reply::Conversation(c) = engine
            .call_blocking(Command::ConfirmSafetyCode {
                conversation_id: id,
            })
            .unwrap()
        else {
            unreachable!()
        };
        let _ = update(&mut app, Message::Core(Ok(Reply::Conversation(c))));
        assert_eq!(
            app.chats.iter().find(|c| c.id == id).unwrap().trust,
            Some(nodus_core::Trust::Confirmed)
        );
        assert!(app.contact.is_some(), "окно контакта остаётся открытым");
        let _ = update(&mut app, Message::Escape);
        assert!(app.contact.is_none());

        let _ = update(&mut app, Message::ChatMenu(id));
        let _ = update(&mut app, Message::ChatBlock(id, true));
        assert!(app.chat_menu.is_none());
        let Reply::Conversation(c) = engine
            .call_blocking(Command::SetChatBlocked {
                conversation_id: id,
                on: true,
            })
            .unwrap()
        else {
            unreachable!()
        };
        let _ = update(&mut app, Message::Core(Ok(Reply::Conversation(c))));
        drain(&mut events, &mut app);
        let chat = app.chats.iter().find(|c| c.id == id).unwrap();
        assert!(chat.blocked);
        assert_eq!(
            chat.status, "заблокирован",
            "статус заблокированного не перебивается присутствием"
        );

        let _ = update(&mut app, Message::ContactDelete(id));
        assert!(app.contact.is_none());
        assert_eq!(
            engine
                .call_blocking(Command::DeleteChat {
                    conversation_id: id
                })
                .unwrap(),
            Reply::Ok
        );
        drain(&mut events, &mut app);
        assert!(app.chat_index(id).is_none());
    }

    #[test]
    fn delivery_demo_states() {
        assert_eq!(demo_state_after(0), None);
        assert_eq!(demo_state_after(699), None);
        assert_eq!(demo_state_after(700), Some(OutboxState::AckedByRecipient));
        assert_eq!(demo_state_after(1399), Some(OutboxState::AckedByRecipient));
        assert_eq!(demo_state_after(1400), Some(OutboxState::Read));
    }

    /// Обычный запуск: в списке только «Избранное»; личный чат появляется из
    /// ядра, открывается после «Добавить», читается из базы и живёт событиями.
    #[test]
    fn real_chat_from_engine_events() {
        let engine = Engine::start(nodus_core::Storage::open_in_memory().unwrap());
        let mut app = App::new(&Args::default(), engine.clone());
        assert_eq!(app.chats.len(), 1, "заглушек без --demo нет");
        let _ = update(
            &mut app,
            Message::Core(Ok(Reply::Listening("localhost:4880".into()))),
        );
        assert_eq!(app.my_address, "localhost:4880");

        // Окно «Новый чат»: пустой адрес не подключает, адрес уходит в ядро.
        let _ = update(&mut app, Message::NewChat);
        assert!(app.dialog.is_some());
        app.dialog.as_mut().unwrap().target = "  ".into();
        let _ = update(&mut app, Message::Connect);
        assert!(app.dialog.is_some() && !app.open_new);
        // Неправильный адрес — ошибка в окне, в ядро не уходит.
        app.dialog.as_mut().unwrap().target = "127.0.0.1".into();
        let _ = update(&mut app, Message::Connect);
        assert!(app.dialog.as_ref().is_some_and(|d| d.error.is_some()));
        // Порт, на котором точно никого нет.
        let closed = {
            let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            probe.local_addr().unwrap()
        };
        app.dialog.as_mut().unwrap().target = format!(" {closed} ");
        let _ = update(&mut app, Message::Connect);
        assert!(app.dialog.is_none() && app.open_new);
        // Задачи iced в тестах не исполняются — команду ядра выполняем сами, как
        // это сделала бы программа.
        assert_eq!(
            engine
                .call_blocking(Command::Connect {
                    target: closed.to_string()
                })
                .unwrap(),
            Reply::Ok
        );
        let mut events = engine.subscribe();
        // Движок звонит: на этом порту никого — придёт ошибка (полосой в окне).
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.banner.is_none() {
            assert!(std::time::Instant::now() < deadline, "движок не отозвался");
            std::thread::sleep(std::time::Duration::from_millis(10));
            drain(&mut events, &mut app);
        }
        assert!(
            app.banner
                .as_deref()
                .unwrap()
                .contains(&format!("Не удалось подключиться к {closed}"))
        );
        app.banner = None;
        let _ = update(&mut app, Message::NewChat);
        let _ = update(&mut app, Message::NewChat);
        assert!(app.dialog.is_none(), "повторный клик закрывает");

        // Ядро создало чат: он открывается, сообщения читаются при открытии.
        let conv = nodus_core::Conversation {
            id: 100_001,
            kind: nodus_core::ConversationKind::Dm,
            title: "Боб".into(),
            muted: false,
            pinned: false,
            pinned_message_id: None,
            read_up_to: 0,
            draft: None,
            created_at: 1,
            peer_aid: Some(vec![1; 32]),
            group_id: Some(vec![2; 16]),
            address: Some("127.0.0.1:4881".into()),
            peer_root: Some(vec![3; 32]),
            peer_device: Some(vec![4; 16]),
            trust: nodus_core::Trust::FirstKey,
            blocked: false,
            accepted: true,
        };
        let _ = update(
            &mut app,
            Message::Event(Event {
                id: 1,
                data: EventData::ConversationUpdated(conv.clone()),
            }),
        );
        assert_eq!((app.chats.len(), app.selected), (2, 1));
        assert!(app.chats[1].core && !app.chats[1].loaded);
        assert_eq!(app.chats[1].title, "Боб");
        let _ = update(
            &mut app,
            Message::Event(Event {
                id: 2,
                data: EventData::Presence {
                    conversation_id: conv.id,
                    online: true,
                },
            }),
        );
        assert_eq!(app.chats[1].status, "в сети");
        // Новый чат, пока окно не следило (перезапуск), не перехватывает выбор.
        let mut other = conv.clone();
        other.id += 1;
        other.title = "Кэрол".into();
        let _ = update(
            &mut app,
            Message::Event(Event {
                id: 3,
                data: EventData::ConversationUpdated(other),
            }),
        );
        // Новые — выше в списке; выбранный чат остаётся выбранным.
        assert_eq!(
            (app.chats.len(), app.selected, app.chats[1].title.as_str()),
            (3, 2, "Кэрол")
        );
        let bob = app.chat_index(conv.id).unwrap();

        // Страница из базы + пришедшее до неё событием сообщение.
        let m = CoreMessage {
            id: 7,
            conversation_id: conv.id,
            sender: "Боб".into(),
            at: 1,
            text: "привет".into(),
            attachment: None,
            reply_to: None,
            edited: false,
            forwarded_from: None,
            read: None,

            reactions: Vec::new(),

            service: false,
            file: None,
            state: None,
        };
        let _ = update(
            &mut app,
            Message::Loaded {
                conversation_id: conv.id,
                result: Ok(vec![m.clone()]),
            },
        );
        assert!(app.chats[bob].loaded);
        assert_eq!(app.chats[bob].messages, vec![m.clone()]);
        let _ = update(
            &mut app,
            Message::Loaded {
                conversation_id: conv.id,
                result: Ok(vec![]),
            },
        );
        assert_eq!(
            app.chats[bob].messages,
            vec![m.clone()],
            "моложе страницы — остаётся"
        );

        // Входящее в открытом чате — прочитано (команда ядра), ошибка — полосой.
        let mut later = m.clone();
        later.id = 8;
        let _ = update(
            &mut app,
            Message::Event(Event {
                id: 4,
                data: EventData::MessageAdded(later.clone()),
            }),
        );
        assert_eq!(app.chats[bob].read_up_to, 8);
        let _ = update(
            &mut app,
            Message::Event(Event {
                id: 5,
                data: EventData::Failed("Не удалось подключиться".into()),
            }),
        );
        assert_eq!(app.banner.as_deref(), Some("Не удалось подключиться"));
        let _ = update(&mut app, Message::BannerClose);
        assert!(app.banner.is_none());

        // Ответить Бобу — командой ядра, «Избранное» остаётся на месте.
        assert_eq!(
            command(conv.id, app.chats[bob].core, &Change::Delete(7)),
            Some(Command::DeleteMessage { id: 7 })
        );
        let _ = update(&mut app, Message::SelectChat(0));
        assert_eq!((app.selected, app.chats[0].id), (0, SAVED_ID));
    }

    /// Незнакомец, позвонивший без приглашения, лежит в секции «Запросы», а не
    /// в списке; открытый запрос показывает «Принять / Заблокировать»; после
    /// принятия чат из базы переходит в общий список.
    #[test]
    fn request_stays_in_its_section_until_accepted() {
        let engine = Engine::start(nodus_core::Storage::open_in_memory().unwrap());
        let mut app = App::new(&Args::default(), engine.clone());
        let conv = nodus_core::Conversation {
            id: 100_001,
            kind: nodus_core::ConversationKind::Dm,
            title: "Чарли".into(),
            muted: false,
            pinned: false,
            pinned_message_id: None,
            read_up_to: 0,
            draft: None,
            created_at: 1,
            peer_aid: Some(vec![1; 32]),
            group_id: Some(vec![2; 16]),
            address: Some("127.0.0.1:4882".into()),
            peer_root: Some(vec![3; 32]),
            peer_device: Some(vec![4; 16]),
            trust: nodus_core::Trust::FirstKey,
            blocked: false,
            accepted: false,
        };
        let say = |app: &mut App, id: u64, c: nodus_core::Conversation| {
            let _ = update(
                app,
                Message::Event(Event {
                    id,
                    data: EventData::ConversationUpdated(c),
                }),
            );
        };
        say(&mut app, 1, conv.clone());
        let i = app.chat_index(conv.id).unwrap();
        assert!(app.chats[i].request && app.chats[i].trust == Some(nodus_core::Trust::FirstKey));
        let _ = view::view(&app);
        app.requests_open = false;
        let _ = view::view(&app);
        let _ = update(&mut app, Message::RequestsToggle);
        assert!(app.requests_open);
        let _ = update(&mut app, Message::SelectChat(i));
        let _ = view::view(&app);
        assert_eq!(app.selected, i);
        let mut accepted = conv.clone();
        accepted.accepted = true;
        say(&mut app, 2, accepted);
        assert!(!app.chats[i].request);
        let _ = view::view(&app);
    }

    /// «Переслать» из меню: список чатов без текущего; выбор заглушки копирует
    /// текст сразу в память и открывает тот чат; Esc закрывает список.
    #[test]
    fn forward_copies_message_to_chosen_chat() {
        let (_engine, mut app, ms) = saved_app();
        let _ = update(&mut app, Message::Forward(ms[0].clone()));
        assert!(app.forward.is_some());
        let _ = view::view(&app);
        let stub = (0..app.chats.len())
            .find(|&i| !app.chats[i].core && !app.chats[i].group)
            .unwrap();
        let before = app.chats[stub].messages.len();
        let _ = update(&mut app, Message::ForwardTo(stub));
        assert!(app.forward.is_none());
        assert_eq!(app.selected, stub);
        let chat = &app.chats[stub];
        assert_eq!(chat.messages.len(), before + 1);
        let last = chat.messages.last().unwrap();
        assert_eq!(
            (last.text.as_str(), last.out(), last.forwarded_from.as_ref()),
            (ms[0].text.as_str(), true, None)
        );

        // Из заглушки — в «Избранное»: команда ядра (задачи в тестах не исполняются).
        let m = app.chats[stub].messages[0].clone();
        let _ = update(&mut app, Message::Forward(m.clone()));
        let _ = update(&mut app, Message::ForwardTo(0));
        assert!(app.forward.is_none());
        assert_eq!(app.selected, stub, "отправка не переключает");
    }

    /// Файл с приглашением: ссылка в тексте находится среди прочих строк;
    /// непрочитываемый файл и картинка без QR — ошибки для окна «Новый чат».
    #[test]
    fn invite_is_read_from_a_file() {
        let path = std::env::temp_dir().join("nodus-invite-test.txt");
        std::fs::write(&path, "Привет!\nМоё приглашение:\nnodus://invite#abc123 \n").unwrap();
        assert_eq!(invite_from_file(&path), Ok("nodus://invite#abc123".into()));
        std::fs::write(&path, [0xff, 0x00, 0x01]).unwrap();
        assert!(invite_from_file(&path).unwrap_err().contains("не картинка"));
        assert!(
            invite_from_file(std::path::Path::new("nodus-no-such-file"))
                .unwrap_err()
                .contains("Не удалось прочитать")
        );

        // Результат чтения встаёт в поле окна «Новый чат», ошибка — под полем.
        std::fs::write(&path, "nodus://invite#abc123\n").unwrap();
        let engine = Engine::start(nodus_core::Storage::open_in_memory().unwrap());
        let mut app = App::new(&Args::default(), engine);
        let _ = update(&mut app, Message::InviteFileDone(invite_from_file(&path)));
        assert_eq!(app.dialog.as_ref().unwrap().target, "nodus://invite#abc123");
        let _ = update(
            &mut app,
            Message::InviteFileDone(Err("QR не найден".into())),
        );
        assert_eq!(
            app.dialog.as_ref().unwrap().error.as_deref(),
            Some("QR не найден")
        );
    }

    /// Круговой обход QR: снимок окна с кодом (вырезка) читается обратно в ссылку.
    /// Вручную: `NODUS_QR_PNG=/tmp/qr.png cargo test -p nodus-ui qr_ -- --ignored`.
    #[test]
    #[ignore]
    fn qr_screenshot_decodes_back() {
        let path = std::env::var("NODUS_QR_PNG").expect("путь к вырезке с QR");
        let url = invite_from_file(std::path::Path::new(&path)).unwrap();
        assert!(url.starts_with(nodus_protocol::INVITE_PREFIX), "{url}");
        // С `NODUS_QR_URL` — ссылка, которую напечатал тот же запуск приложения.
        if let Ok(expected) = std::env::var("NODUS_QR_URL") {
            assert_eq!(url, expected, "ссылка из QR совпала с исходной");
        }
    }

    /// Группы: окно собирает отмеченные личные чаты, ядро отвечает составом —
    /// подпись «N участников» и список для окна.
    #[test]
    fn group_dialog_and_members() {
        assert_eq!(participants(1), "1 участник");
        assert_eq!(participants(2), "2 участника");
        assert_eq!(participants(5), "5 участников");
        assert_eq!(participants(21), "21 участник");
        assert_eq!(participants(11), "11 участников");
        let engine = Engine::start(nodus_core::Storage::open_in_memory().unwrap());
        let mut app = App::new(&demo_args(), engine);
        let group = nodus_core::Conversation {
            id: 100_002,
            kind: nodus_core::ConversationKind::Group,
            title: "Пятница".into(),
            muted: false,
            pinned: false,
            pinned_message_id: None,
            read_up_to: 0,
            draft: None,
            created_at: 1,
            peer_aid: None,
            group_id: Some(vec![9; 16]),
            address: None,
            peer_root: None,
            peer_device: None,
            trust: nodus_core::Trust::FirstKey,
            blocked: false,
            accepted: true,
        };
        let _ = update(
            &mut app,
            Message::Event(nodus_core::Event {
                id: 1,
                data: EventData::ConversationUpdated(group),
            }),
        );
        let i = app.chat_index(100_002).expect("группа в списке");
        assert!(app.chats[i].group && app.chats[i].core);
        assert_eq!(app.chats[i].status, "", "состав ещё не известен");
        let _ = update(
            &mut app,
            Message::GroupMembers(
                100_002,
                Ok(vec![
                    nodus_core::Member {
                        admin: false,
                        name: "Алиса (вы)".into(),
                        aid: vec![1],
                        me: true,
                    },
                    nodus_core::Member {
                        admin: false,
                        name: "Боб".into(),
                        aid: vec![2],
                        me: false,
                    },
                    nodus_core::Member {
                        admin: false,
                        name: "Кэрол".into(),
                        aid: vec![3],
                        me: false,
                    },
                ]),
            ),
        );
        assert_eq!(app.chats[i].status, "3 участника");
        assert_eq!(app.members[&100_002].len(), 3);

        // Окно новой группы: отметка ставится и снимается, «Создать» уходит ядру.
        let _ = update(&mut app, Message::GroupNew);
        assert!(app.group_dialog.is_some());
        let _ = update(&mut app, Message::GroupName("  Пятница ".into()));
        let _ = update(&mut app, Message::GroupToggle(100_001));
        let _ = update(&mut app, Message::GroupToggle(3));
        let _ = update(&mut app, Message::GroupToggle(3));
        assert_eq!(app.group_dialog.as_ref().unwrap().picked.len(), 1);
        let task = update(&mut app, Message::GroupCreate);
        assert!(app.group_dialog.is_none(), "окно закрыто");
        drop(task);
        let _ = update(&mut app, Message::GroupAdd(100_002));
        assert_eq!(app.group_dialog.as_ref().unwrap().add_to, Some(100_002));
        let _ = update(&mut app, Message::Escape);
        assert!(app.group_dialog.is_none(), "Esc закрывает");
        let _ = update(&mut app, Message::GroupInfo(100_002));
        assert_eq!(app.group_info, Some(100_002));
        let _ = update(&mut app, Message::Escape);
        assert!(app.group_info.is_none());
    }
}
