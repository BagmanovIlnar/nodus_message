//! Модель данных, которую ядро отдаёт UI (план 5.9): UI ничего не знает о базе.

use serde::{Deserialize, Serialize};

/// Состояния outbox — ровно как в baseline §9; числа = `outbox.state`.
/// Используются `Encrypted` (ждёт отправки; шифротекст создаётся в момент
/// отправки и в базе не хранится), `SentToPeer`, `AckedByRecipient` и `Expired`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(i64)]
pub enum OutboxState {
    QueuedLocal,
    Encrypted,
    Ready,
    SentToPeer,
    AckedByRecipient,
    Read,
    RetryWait,
    Expired,
    /// Лежит у релея, адресат заберёт, когда появится (ADR‑029, спул).
    /// № 9 в базе: 8 был `Cancelled` (отменённая отправка) — состояние убрано,
    /// «отменить» — это удалить черновик/очередь, строка исчезает целиком.
    StoredAtRelay = 9,
}

impl OutboxState {
    pub fn from_i64(v: i64) -> Option<Self> {
        Some(match v {
            0 => Self::QueuedLocal,
            1 => Self::Encrypted,
            2 => Self::Ready,
            3 => Self::SentToPeer,
            4 => Self::AckedByRecipient,
            5 => Self::Read,
            6 => Self::RetryWait,
            7 => Self::Expired,
            9 => Self::StoredAtRelay,
            _ => return None,
        })
    }
}

/// Что рисуется в баббле: часики, одна или две галочки, ошибка.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MsgState {
    Sending,
    Sent,
    /// Лежит у релея — получатель заберёт, когда появится (серая галочка).
    Stored,
    Delivered,
    Read,
    Failed,
}

impl From<OutboxState> for MsgState {
    fn from(s: OutboxState) -> Self {
        match s {
            OutboxState::QueuedLocal
            | OutboxState::Encrypted
            | OutboxState::Ready
            | OutboxState::RetryWait => Self::Sending,
            OutboxState::SentToPeer => Self::Sent,
            OutboxState::StoredAtRelay => Self::Stored,
            OutboxState::AckedByRecipient => Self::Delivered,
            OutboxState::Read => Self::Read,
            OutboxState::Expired => Self::Failed,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FileKind {
    Doc,
    Image,
    /// Голосовое сообщение (`.nvoice`, M7).
    Voice,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Attachment {
    pub name: String,
    pub size: String,
    pub kind: FileKind,
    /// Длительность голосового, мс.
    #[serde(default)]
    pub duration_ms: Option<u32>,
}

/// Состояние звонка 1:1 (M8).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CallState {
    /// Соединения не было — дозваниваемся (релей, затем напрямую), звонок уйдёт
    /// после рукопожатия.
    Dialing,
    /// Мы позвонили, ждём ответа.
    Outgoing,
    /// Нам звонят.
    Ringing,
    /// Разговор.
    Active,
    /// Закончился (с любой стороны).
    Ended,
}

/// Где вложение: качается по окнам, готово или не получилось.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileState {
    Loading {
        /// Байт шифротекста на диске из `total`.
        got: u64,
        total: u64,
    },
    Ready,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Message {
    pub id: i64,
    pub conversation_id: i64,
    /// `""` — своё сообщение, иначе имя или идентификатор отправителя.
    pub sender: String,
    /// Unix ms.
    pub at: i64,
    pub text: String,
    pub attachment: Option<Attachment>,
    pub reply_to: Option<i64>,
    pub edited: bool,
    /// Переслано из другого чата — от кого (своё пересланное без подписи).
    pub forwarded_from: Option<String>,
    /// В группе: сколько участников прочитали из скольких (без нас).
    pub read: Option<(i64, i64)>,
    /// Реакции на сообщение — по эмодзи, по убыванию числа поставивших.
    pub reactions: Vec<Reaction>,
    pub service: bool,
    /// Состояние вложения, если оно есть.
    pub file: Option<FileState>,
    /// Есть только у исходящих, дошедших до outbox.
    pub state: Option<OutboxState>,
}

/// Экран «Хранилище» (M9): сколько занято и где.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StorageStats {
    pub db_bytes: u64,
    pub files_bytes: u64,
    pub files: usize,
    /// Чаты по убыванию веса вложений (верхние).
    pub chats: Vec<ChatUsage>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatUsage {
    pub id: i64,
    pub title: String,
    pub messages: i64,
    pub bytes: u64,
}

/// Одна реакция на сообщение: эмодзи, сколько поставили, поставили ли мы.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Reaction {
    pub emoji: String,
    pub count: i64,
    pub mine: bool,
    /// Кто поставил (по имени, без повторов) — подсказка над чипом.
    pub names: Vec<String>,
}

impl Message {
    /// Своё и не сервисное — рисуется справа.
    pub fn out(&self) -> bool {
        !self.service && self.sender.is_empty()
    }

    /// Своё без outbox (например, заметка в «Избранном») считается отправленным.
    pub fn display_state(&self) -> MsgState {
        self.state.map_or(MsgState::Sent, MsgState::from)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(i64)]
pub enum ConversationKind {
    Saved,
    Dm,
    Group,
    /// «Группа аккаунта»: только наши устройства; переносит служебное (пароль
    /// копии базы) и в списке чатов не показывается.
    Account,
}

impl ConversationKind {
    pub fn from_i64(v: i64) -> Option<Self> {
        Some(match v {
            0 => Self::Saved,
            1 => Self::Dm,
            2 => Self::Group,
            3 => Self::Account,
            _ => return None,
        })
    }

    pub fn is_group(self) -> bool {
        self == Self::Group
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conversation {
    pub id: i64,
    pub kind: ConversationKind,
    pub title: String,
    pub muted: bool,
    pub pinned: bool,
    pub pinned_message_id: Option<i64>,
    /// Последнее прочитанное входящее.
    pub read_up_to: i64,
    pub draft: Option<String>,
    pub created_at: i64,
    /// AID собеседника, id группы MLS и адрес для повторного подключения —
    /// только у личных чатов с защищённым каналом.
    pub peer_aid: Option<Vec<u8>>,
    pub group_id: Option<Vec<u8>>,
    pub address: Option<String>,
    /// Корневой ключ аккаунта собеседника и устройство, с которым
    /// познакомились; `trust` — откуда они известны.
    pub peer_root: Option<Vec<u8>>,
    pub peer_device: Option<Vec<u8>>,
    pub trust: Trust,
    /// Заблокирован: рукопожатия отклоняются, сообщения не уходят.
    pub blocked: bool,
    /// Незнакомец, позвонивший по адресу без приглашения, ждёт в секции
    /// «Запросы», пока его не примут (`Command::AcceptRequest`).
    pub accepted: bool,
}

/// «Информация о контакте» личного чата.
/// Участник группы для окна «Участники»: имя, AID и `me` — это мы.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub name: String,
    pub aid: Vec<u8>,
    pub me: bool,
    /// Администратор группы (создатель — первый).
    pub admin: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContactInfo {
    pub conversation_id: i64,
    pub title: String,
    pub online: bool,
    pub short_id: String,
    /// Одинаков у обоих собеседников.
    pub safety_code: String,
    pub device: String,
    /// Устройства собеседника, как мы их знаем (отозванные — тоже).
    pub devices: Vec<DeviceInfo>,
    pub address: Option<String>,
    pub trust: Trust,
    pub blocked: bool,
}

/// Устройство собеседника в «Информации о контакте».
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    pub short_id: String,
    pub device_pk: Vec<u8>,
    pub revoked: bool,
    pub online: bool,
}

/// Откуда известны ключи собеседника (baseline §3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(i64)]
pub enum Trust {
    /// Первый ключ, представившийся этим AID (доверие при первом знакомстве).
    FirstKey,
    /// Корневой ключ взят из приглашения.
    Invite,
    /// Код безопасности сверен с собеседником вручную.
    Confirmed,
}

impl Trust {
    pub fn from_i64(v: i64) -> Option<Self> {
        Some(match v {
            0 => Self::FirstKey,
            1 => Self::Invite,
            2 => Self::Confirmed,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::FirstKey => "не проверен",
            Self::Invite => "проверен по приглашению",
            Self::Confirmed => "код безопасности сверен",
        }
    }
}

impl Conversation {
    /// Есть защищённый канал с собеседником.
    pub fn is_secured(&self) -> bool {
        self.group_id.is_some()
    }

    /// Лежит в секции «Запросы», а не в списке чатов.
    pub fn is_request(&self) -> bool {
        !self.accepted
    }
}

/// «Избранное» создаётся первой миграцией с этим id.
pub const SAVED_ID: i64 = 1;
