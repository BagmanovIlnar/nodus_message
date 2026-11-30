//! Данные прототипа UI. «Избранное» и личные чаты — настоящие: их сообщения
//! приходят из `nodus-core`; заглушки (только `--demo` и снимки) показывают вид
//! чатов, которых в базе ещё нет. Здесь же время: ядро хранит unix ms, а подписи
//! («Сегодня», «12:41») — дело UI.

use jiff::civil::Date;
use jiff::{Timestamp, ZonedDateTime, tz::TimeZone};
use nodus_core::{Attachment, Conversation, FileKind, Message, OutboxState, SAVED_ID, Trust};
use std::sync::OnceLock;

/// Сообщения одного отправителя ближе этих миллисекунд группируются в один блок.
pub const GROUP_WINDOW: i64 = 10 * 60 * 1000;

const MONTHS: [&str; 12] = [
    "января",
    "февраля",
    "марта",
    "апреля",
    "мая",
    "июня",
    "июля",
    "августа",
    "сентября",
    "октября",
    "ноября",
    "декабря",
];

/// Чат, каким его видят список и шапка; сообщения — модель ядра.
#[derive(Clone, Debug)]
pub struct Chat {
    pub id: i64,
    pub title: String,
    pub group: bool,
    pub muted: bool,
    pub pinned: bool,
    pub status: String,
    pub draft: Option<String>,
    /// Одно закреплённое сообщение на чат.
    pub pinned_message_id: Option<i64>,
    /// Последнее прочитанное входящее.
    pub read_up_to: i64,
    pub messages: Vec<Message>,
    /// В базе: команды идут в ядро, а не в память.
    pub core: bool,
    /// Откуда известны ключи собеседника (личные чаты из базы).
    pub trust: Option<Trust>,
    /// Заблокирован: рукопожатия отклоняются, сообщения не уходят.
    pub blocked: bool,
    /// Секция «Запросы»: незнакомец, позвонивший без приглашения, ждёт принятия.
    pub request: bool,
    /// Сообщения прочитаны из базы (иначе читаются при первом открытии).
    pub loaded: bool,
}

/// «Избранное» — единственный чат, который есть всегда.
pub fn saved() -> Chat {
    Chat {
        id: SAVED_ID,
        title: "Избранное".into(),
        group: false,
        muted: false,
        pinned: true,
        status: String::new(),
        draft: None,
        pinned_message_id: None,
        read_up_to: i64::MAX,
        messages: Vec::new(),
        core: true,
        trust: None,
        blocked: false,
        request: false,
        loaded: false,
    }
}

impl Chat {
    pub fn from_conversation(c: &Conversation) -> Chat {
        Chat {
            id: c.id,
            title: c.title.clone(),
            group: c.kind.is_group(),
            muted: c.muted,
            pinned: c.pinned,
            status: String::new(),
            draft: c.draft.clone(),
            pinned_message_id: c.pinned_message_id,
            read_up_to: c.read_up_to,
            messages: Vec::new(),
            core: true,
            trust: c.peer_aid.as_ref().map(|_| c.trust),
            blocked: c.blocked,
            request: c.is_request(),
            loaded: false,
        }
    }

    /// Меняется ли вид чата в списке при обновлении разговора из базы.
    pub fn apply(&mut self, c: &Conversation) {
        self.title = c.title.clone();
        self.muted = c.muted;
        self.pinned = c.pinned;
        self.trust = c.peer_aid.as_ref().map(|_| c.trust);
        if c.blocked && self.status != "заблокирован" {
            self.status = "заблокирован".into();
        } else if !c.blocked && self.status == "заблокирован" {
            self.status = "не в сети".into();
        }
        self.blocked = c.blocked;
        self.request = c.is_request();
        self.pinned_message_id = c.pinned_message_id;
        self.read_up_to = c.read_up_to;
        self.draft = c.draft.clone();
    }
}

/// Локальная зона процесса: читается один раз.
fn zone() -> &'static TimeZone {
    static ZONE: OnceLock<TimeZone> = OnceLock::new();
    ZONE.get_or_init(TimeZone::system)
}

fn local(at: i64) -> Option<ZonedDateTime> {
    Some(
        Timestamp::from_millisecond(at)
            .ok()?
            .to_zoned_datetime(zone().clone()),
    )
}

pub fn now_ms() -> i64 {
    nodus_core::now_ms()
}

/// Календарный день — для таблеток-дат между сообщениями.
pub fn day(at: i64) -> Option<Date> {
    local(at).map(|t| t.date())
}

pub fn hhmm(at: i64) -> String {
    local(at).map_or(String::new(), |t| t.strftime("%H:%M").to_string())
}

pub fn date_label(at: i64) -> String {
    let Some(day) = day(at) else {
        return String::new();
    };
    let today = ZonedDateTime::now().date();
    let month = MONTHS[day.month() as usize - 1];
    if day == today {
        "Сегодня".to_owned()
    } else if day.tomorrow().ok() == Some(today) {
        "Вчера".to_owned()
    } else if day.year() == today.year() {
        format!("{} {month}", day.day())
    } else {
        format!("{} {month} {}", day.day(), day.year())
    }
}

pub fn stable_hash(s: &str) -> u32 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish() as u32
}

/// Принадлежат ли соседние сообщения одному визуальному блоку.
pub fn groups_with(a: &Message, b: &Message) -> bool {
    !a.service
        && !b.service
        && a.out() == b.out()
        && a.sender == b.sender
        && (a.at - b.at).abs() <= GROUP_WINDOW
}

impl Chat {
    pub fn unread(&self) -> usize {
        self.messages
            .iter()
            .filter(|m| !m.out() && m.id > self.read_up_to)
            .count()
    }

    pub fn name_of<'a>(&self, m: &'a Message) -> &'a str {
        if m.out() { "Вы" } else { m.sender.as_str() }
    }

    /// Последняя строка в списке чатов.
    pub fn preview(&self) -> String {
        if let Some(d) = &self.draft {
            return format!("Черновик: {d}");
        }
        let Some(m) = self.messages.last() else {
            return String::new();
        };
        if m.service {
            return m.text.replace("**", "");
        }
        let what = match &m.attachment {
            Some(Attachment {
                kind: FileKind::Doc,
                ..
            }) => "Файл".to_owned(),
            Some(Attachment {
                kind: FileKind::Voice,
                ..
            }) => "Голосовое сообщение".to_owned(),
            Some(_) => "Фото".to_owned(),
            None => m.text.replace("**", ""),
        };
        if self.id == SAVED_ID {
            what
        } else {
            format!("{}: {what}", self.name_of(m))
        }
    }
}

// --- Сборка демо-чатов ------------------------------------------------------

struct Builder {
    id: i64,
    messages: Vec<Message>,
}

impl Builder {
    /// Заглушки нумеруются с 1000, чтобы не пересекаться с настоящими id из базы.
    fn new() -> Self {
        Self {
            id: 1000,
            messages: Vec::new(),
        }
    }

    fn add(&mut self, sender: &str, at: i64, text: &str) -> &mut Self {
        self.messages.push(Message {
            id: self.id,
            conversation_id: 0,
            sender: sender.to_owned(),
            at,
            text: text.to_owned(),
            attachment: None,
            reply_to: None,
            edited: false,
            forwarded_from: None,
            read: None,

            reactions: Vec::new(),

            service: false,
            file: None,
            // У своих сообщений «прочитано», у входящих галочек не бывает.
            state: sender.is_empty().then_some(OutboxState::Read),
        });
        self.id += 1;
        self
    }

    fn out(&mut self, at: i64, text: &str) -> &mut Self {
        self.add("", at, text)
    }

    fn inp(&mut self, sender: &str, at: i64, text: &str) -> &mut Self {
        self.add(sender, at, text)
    }

    fn svc(&mut self, at: i64, text: &str) -> &mut Self {
        self.add("", at, text);
        self.messages.last_mut().unwrap().service = true;
        self
    }

    /// Последнее сообщение отвечает на предпоследнее.
    fn reply_to_previous(&mut self) -> &mut Self {
        let n = self.messages.len();
        self.messages[n - 1].reply_to = Some(self.messages[n - 2].id);
        self
    }

    fn last(&mut self) -> &mut Message {
        self.messages.last_mut().unwrap()
    }

    fn id_of(&self, index: usize) -> i64 {
        self.messages[index].id
    }

    fn take(&mut self) -> Vec<Message> {
        std::mem::take(&mut self.messages)
    }
}

const MIN: i64 = 60_000;
#[cfg(test)]
const HOUR: i64 = 60 * MIN;

pub fn demo(stress: usize) -> Vec<Chat> {
    let now = now_ms();
    let ago = |mins: i64| now - mins * MIN;
    let mut b = Builder::new();
    let mut chats = Vec::new();

    // Настоящий чат: сообщения придёт из ядра после запуска.
    chats.push(saved());

    b.out(ago(3), "Привет! Собрали план по Nodus, шлю тебе")
        .inp("Алиса", ago(2), "О, отлично! А что с **офлайн-доставкой**?");
    b.out(ago(2), "Через relay: **mailbox** с токеном и TTL 7 дней");
    b.last().edited = true;
    b.reply_to_previous();
    b.out(ago(1), "").last().attachment = Some(Attachment {
        name: "nodus-plan.pdf".into(),
        size: "2,4 МиБ".into(),
        kind: FileKind::Doc,
        duration_ms: None,
    });
    b.last().state = Some(OutboxState::AckedByRecipient);
    let read_up_to = b.id_of(3);
    b.inp("Алиса", ago(1), "Спасибо, гляну вечером 👀");
    b.last().reactions = vec![
        nodus_core::Reaction {
            emoji: "👍".into(),
            count: 2,
            mine: true,
            names: vec!["Вы".into(), "Боб".into()],
        },
        nodus_core::Reaction {
            emoji: "❤".into(),
            count: 1,
            mine: false,
            names: vec!["Боб".into()],
        },
    ];
    chats.push(Chat {
        id: 2,
        title: "Алиса".into(),
        group: false,
        muted: false,
        pinned: false,
        status: "в сети".into(),
        draft: None,
        pinned_message_id: Some(b.id_of(2)),
        read_up_to,
        messages: b.take(),
        core: false,
        trust: None,
        blocked: false,
        request: false,
        loaded: true,
    });

    b.inp("Боб", ago(16 * 60 + 41), "Коллеги, встреча в 15:00")
        .svc(ago(15 * 60 + 41), "Дмитрий присоединился к группе")
        .inp("Алиса", ago(2 * 60 + 39), "Мокапы списка чатов готовы");
    b.last().attachment = Some(Attachment {
        name: "chats-mockup.png".into(),
        size: "1,8 МиБ".into(),
        kind: FileKind::Image,
        duration_ms: None,
    });
    b.inp(
        "Боб",
        ago(21),
        "@илнар скинь макет к пятнице, **край — четверг**",
    )
    .inp("Дмитрий", ago(16), "Могу помочь с relay")
    .inp("Боб", ago(11), "Договорились")
    .inp("Алиса", ago(6), "Тогда я беру темы и иконки");
    // Голосовое (M7): без текста, с длительностью.
    b.inp("Алиса", ago(4), "");
    b.last().attachment = Some(Attachment {
        name: "голос.nvoice".into(),
        size: "0,2 МиБ".into(),
        kind: FileKind::Voice,
        duration_ms: Some(23_000),
    });
    let read_up_to = b.id_of(3);
    chats.push(Chat {
        id: 3,
        title: "Команда Nodus".into(),
        group: true,
        muted: true,
        pinned: true,
        status: "5 участников".into(),
        draft: None,
        pinned_message_id: None,
        read_up_to,
        messages: b.take(),
        core: false,
        trust: None,
        blocked: false,
        request: false,
        loaded: true,
    });

    b.inp("Боб", ago(111), "Привет! Как продвигается макет?")
        .out(ago(99), "Макет будет завтра");
    b.last().state = Some(OutboxState::AckedByRecipient);
    // Боба нет в сети, движок сдался после четырёх молчаний — клик повторяет.
    b.out(ago(30), "Черновик готов, отправляю");
    b.last().state = Some(OutboxState::Expired);
    let read_up_to = b.id_of(0);
    chats.push(Chat {
        id: 4,
        title: "Боб".into(),
        group: false,
        muted: false,
        pinned: false,
        status: "был(а) недавно".into(),
        draft: Some("Скинь макет к пятнице".into()),
        pinned_message_id: None,
        read_up_to,
        messages: b.take(),
        core: false,
        trust: None,
        blocked: false,
        request: false,
        loaded: true,
    });

    b.inp("Ева", ago(61), "Обновила палитру Night: #17212b / #2b5278")
        .out(ago(56), "Красота, беру в тему");
    let read_up_to = b.id_of(0);
    chats.push(Chat {
        id: 5,
        title: "Дизайн-чат".into(),
        group: true,
        muted: false,
        pinned: false,
        status: "5 участников, 2 online".into(),
        draft: None,
        pinned_message_id: None,
        read_up_to,
        messages: b.take(),
        core: false,
        trust: None,
        blocked: false,
        request: false,
        loaded: true,
    });

    b.inp("Ева", ago(161), "Тогда созвонимся после обеда")
        .out(ago(131), "Отлично, до встречи");
    let read_up_to = b.id_of(0);
    chats.push(Chat {
        id: 6,
        title: "Ева".into(),
        group: false,
        muted: false,
        pinned: false,
        status: "была в сети 2 часа назад".into(),
        draft: None,
        pinned_message_id: None,
        read_up_to,
        messages: b.take(),
        core: false,
        trust: None,
        blocked: false,
        request: false,
        loaded: true,
    });

    // Секция «Запросы»: незнакомец, позвонивший по адресу без приглашения.
    b.inp(
        "Чарли",
        ago(48),
        "Привет! Мы вчера виделись на встрече в коворкинге",
    )
    .inp(
        "Чарли",
        ago(46),
        "Хотел спросить про вашу команду — есть вакансии?",
    );
    chats.push(Chat {
        id: 9,
        title: "Чарли".into(),
        group: false,
        muted: false,
        pinned: false,
        status: "не в сети".into(),
        draft: None,
        pinned_message_id: None,
        read_up_to: 0,
        messages: b.take(),
        core: false,
        trust: Some(Trust::FirstKey),
        blocked: false,
        request: true,
        loaded: true,
    });

    if stress > 0 {
        let senders = ["Боб", "Алиса", "Дмитрий"];
        for k in (0..stress as i64).rev() {
            let at = now - (k + 1) * MIN;
            let text = if k % 7 == 0 {
                "Сообщение {k}: длинная строка, чтобы проверить перенос текста в баббле, максимум 440 px и то, как время и галочки стоят в правом нижнем углу.".replace("{k}", &k.to_string())
            } else {
                format!("Сообщение {k}")
            };
            if k % 3 == 0 {
                b.out(at, &text);
            } else {
                b.inp(senders[k as usize % 3], at, &text);
            }
        }
        chats.push(Chat {
            id: 7,
            title: format!("Стресс-тест ({stress})"),
            group: true,
            muted: false,
            pinned: false,
            status: "3 участника".into(),
            draft: None,
            pinned_message_id: None,
            read_up_to: i64::MAX,
            messages: b.take(),
            core: false,
            trust: None,
            blocked: false,
            request: false,
            loaded: true,
        });
    }

    chats
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::ToSpan;

    #[test]
    fn demo_is_consistent() {
        let chats = demo(0);
        let team = &chats[2];
        assert_eq!(team.unread(), 4);
        assert_eq!(team.preview(), "Алиса: Голосовое сообщение");
        assert_eq!(chats[3].preview(), "Черновик: Скинь макет к пятнице");
        assert_eq!(chats[0].preview(), "", "«Избранное» заполняет ядро");
        assert_eq!(chats[1].preview(), "Алиса: Спасибо, гляну вечером 👀");
        assert_eq!(chats[1].unread(), 1);
        assert!(chats[1].messages[2].edited);
        assert_eq!(chats[1].messages[2].reply_to, Some(chats[1].messages[1].id));
    }

    #[test]
    fn time_labels() {
        // Время дня — в локальной зоне.
        let now = ZonedDateTime::now();
        let today = now.date();
        let at = |h, m| {
            now.with()
                .hour(h)
                .minute(m)
                .second(0)
                .millisecond(0)
                .build()
                .unwrap()
                .timestamp()
                .as_millisecond()
        };
        assert_eq!(hhmm(at(12, 41)), "12:41");
        assert_eq!(date_label(at(0, 0)), "Сегодня");
        assert_eq!(date_label(at(0, 0) - 1), "Вчера");
        // 100 дней назад: «<день> <месяц>», с годом, если год был другой.
        let past = today - 100.days();
        let month = MONTHS[past.month() as usize - 1];
        let expected = if past.year() == today.year() {
            format!("{} {month}", past.day())
        } else {
            format!("{} {month} {}", past.day(), past.year())
        };
        assert_eq!(date_label(at(12, 0) - 100 * 24 * HOUR), expected);
        assert_eq!(day(at(23, 59)), day(at(0, 0)));
    }

    #[test]
    fn grouping() {
        let mut a = demo(0)[1].messages[1].clone();
        let mut c = a.clone();
        c.at += GROUP_WINDOW;
        assert!(groups_with(&a, &c));
        c.at += 1;
        assert!(!groups_with(&a, &c));
        c.at = a.at;
        c.sender.push('x');
        assert!(!groups_with(&a, &c));
        a.service = true;
        assert!(!groups_with(&a, &a.clone()));
    }
}
