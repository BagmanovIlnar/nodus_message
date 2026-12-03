//! Локализация интерфейса (M9): русский — исходник, английский — словарь.
//! `tr()` вызывается обёрткой `text()` в `view`, так что переводятся статические
//! надписи интерфейса; строки движка (ошибки, уведомления) и динамические
//! (`format!`) остаются на русском. ponytail: без библиотеки i18n — словарь
//! из 80 строк дешевле; если языков станет больше — fluent/rust-i18n.
use std::sync::atomic::{AtomicBool, Ordering};

static EN: AtomicBool = AtomicBool::new(false);

pub fn set_en(on: bool) {
    EN.store(on, Ordering::Relaxed);
}

pub fn is_en() -> bool {
    EN.load(Ordering::Relaxed)
}

/// Перевести надпись; неизвестная — как есть.
pub fn tr(s: &str) -> String {
    if !is_en() {
        return s.to_owned();
    }
    let en = match s {
        // Каркас и список чатов.
        "Чаты" => "Chats",
        "Все" => "All",
        "Личные" => "Personal",
        "Группы" => "Groups",
        "Поиск" => "Search",
        "Запросы" => "Requests",
        "Избранное" => "Saved Messages",
        "Принять" => "Accept",
        "Заблокировать" => "Block",
        "Разблокировать" => "Unblock",
        "Чарли не из ваших контактов" => "Charlie is not in your contacts",
        // Меню чата.
        "Закрепить" => "Pin",
        "Открепить" => "Unpin",
        "Отключить уведомления" => "Mute notifications",
        "Включить уведомления" => "Unmute notifications",
        "Позвонить ещё раз" => "Call again",
        "Участники" => "Members",
        "Добавить участников" => "Add members",
        "Создать группу" => "Create group",
        "Покинуть группу" => "Leave group",
        "Удалить чат" => "Delete chat",
        // Меню сообщения.
        "Ответить" => "Reply",
        "Копировать" => "Copy",
        "Выбрать сообщения" => "Select messages",
        "Выбрано" => "Selected",
        "Переслать" => "Forward",
        "Повторить отправку" => "Resend",
        "Изменить" => "Edit",
        "Удалить" => "Delete",
        // Композер и шапка.
        "Сообщение" => "Message",
        "Поиск в чате" => "Search in chat",
        "Сообщений нет." => "No messages yet.",
        "Это чат с самим собой: заметки, ссылки и файлы, которые хочется сохранить под рукой." => {
            "This is your own chat: notes, links and files you want to keep at hand."
        }
        "Код безопасности сверен" => "Safety code verified",
        "Админ" => "Admin",
        "в сети" => "online",
        "не в сети" => "offline",
        "печатает…" => "typing…",
        "Команда Nodus" => "Nodus Team",
        "Дизайн-чат" => "Design chat",
        "Вы" => "You",
        "Отмена" => "Cancel",
        // Звонок.
        "Входящий звонок" => "Incoming call",
        "Звонок…" => "Calling…",
        "Соединение…" => "Connecting…",
        "Разговор" => "In call",
        "Отклонить" => "Decline",
        "Завершить" => "End call",
        "Выкл. микрофон" => "Mute microphone",
        "Вкл. микрофон" => "Unmute microphone",
        // «Новый чат».
        "Новый чат" => "New chat",
        "Ссылка приглашения собеседника — или адрес (адрес:порт)" => {
            "Invite link — or address (host:port)"
        }
        "Подключиться" => "Connect",
        "Открыть файл…" => "Open file…",
        "Ваше имя (видят собеседники)" => "Your name (visible to contacts)",
        "Имя" => "Name",
        "Ваше приглашение — отправьте его собеседнику" => {
            "Your invite link — send it to a contact"
        }
        "Внутри — ваш адрес и ключи: собеседник проверит их по ссылке" => {
            "It carries your address and keys: the contact verifies them by the link"
        }
        "Сеть не запущена — приглашения нет" => {
            "Network is off — no invite link"
        }
        "Для QR ссылка слишком длинная" => "Link too long for a QR code",
        "Ваш адрес — если собеседник подключается по адресу" => {
            "Your address — if a contact connects directly"
        }
        "Входящие не принимаются: собеседники звонят только через релей" => {
            "Incoming connections are off: contacts reach you only via relay"
        }
        // Настройки.
        "Настройки" => "Settings",
        "Тема" => "Theme",
        "День" => "Day",
        "Ночь" => "Night",
        "Не беспокоить: вкл" => "Do not disturb: on",
        "Не беспокоить: выкл" => "Do not disturb: off",
        "Релей — для связи не из одной сети (адрес:порт)" => {
            "Relay — for contacts outside your network (host:port)"
        }
        "не задан — собеседники из другой сети не дозвонятся; Enter — сохранить" => {
            "not set — contacts outside your network can't reach you; Enter to save"
        }
        "Порт для входящих (0 — не слушать; для прямой связи в сети)" => {
            "Incoming port (0 — don't listen; for direct connections)"
        }
        "Ваш ID — как вас найти" => "Your ID — how others find you",
        "Отпечаток — для сверки с собеседником" => {
            "Fingerprint — to verify with a contact"
        }
        "Устройство" => "Device",
        "Код безопасности — сверьте с собеседником по другому каналу: он одинаков у вас обоих" => {
            "Safety code — compare it with the contact over another channel: it is the same for both of you"
        }
        "Резервная копия — база, ключ и вложения под паролем (для другой машины)" => {
            "Backup — database, key and files under a password (for another machine)"
        }
        "Сохранить копию…" => "Save backup…",
        "Пароль копии (от 4 знаков)" => "Backup password (4+ characters)",
        "Сохранить" => "Save",
        "Хранилище — база, вложения и кто их сколько занимает" => {
            "Storage — database, files and who uses how much"
        }
        "Очистить вложения" => "Clear files",
        "Закрыть" => "Close",
        "Информация о контакте" => "Contact info",
        "Название группы" => "Group name",
        "Кого добавить — те, кто сейчас в сети" => {
            "Who to add — those who are online now"
        }
        "Добавить" => "Add",
        "Создать" => "Create",
        "Нет личных чатов с установленным доверием — сначала обменяйтесь приглашениями" => {
            "No trusted personal chats yet — exchange invites first"
        }
        "Участники группы" => "Group members",
        "Исключить" => "Remove",
        "Назначить админом" => "Make admin",
        "Переслать в…" => "Forward to…",
        "Файл" => "File",
        "Фото" => "Photo",
        "Голосовое сообщение" => "Voice message",
        "изменено" => "edited",
        "Сегодня" => "Today",
        _ => return s.to_owned(),
    };
    en.to_owned()
}
