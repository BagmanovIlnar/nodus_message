//! Вид: раскладка «как в Telegram Desktop» (план, раздел 5).

use crate::CallUi;
use crate::Thumb;
use crate::demo::{self, Chat, groups_with};
use crate::i18n::tr;
use crate::selectable::{self, Spans};
use crate::theme::{self, Palette};
use crate::{App, DIALOG_TARGET, EDITOR, FIND, MESSAGES, Menu, Message, Search};
use iced::alignment::Vertical;
use iced::keyboard::key::Named;
use iced::widget::progress_bar;
use iced::widget::text::Span;
use iced::widget::{
    Column, Id, Stack, button, checkbox, column, container, image, lazy, mouse_area, qr_code,
    rich_text, row, scrollable, space, span, stack, svg, text_editor,
};
use iced::widget::{text as iced_text, text_input as iced_text_input};

/// Текст с переводом: статические надписи интерфейса идут через словарь `i18n`.
fn text<'a>(s: impl Into<String>) -> iced::widget::Text<'a> {
    iced_text(tr(&s.into()))
}

/// Поле ввода с переведённым подсказкой‑заполнителем.
fn text_input<'a>(
    placeholder: &str,
    value: &str,
) -> iced::widget::TextInput<'a, Message, iced::Theme, iced::Renderer> {
    iced_text_input(&tr(placeholder), value)
}
use iced::{
    Alignment, Background, Border, Color, ContentFit, Element, Length, Padding, Shadow, Vector,
    keyboard,
};
use nodus_core::CallState;
use nodus_core::Trust;
use nodus_core::voice;
use nodus_core::{Attachment, FileKind, FileState, Message as Msg, MsgState, SAVED_ID, SearchHit};
use std::time::Instant;

type El<'a> = Element<'a, Message>;

macro_rules! icons {
    ($($name:ident => $file:literal),+ $(,)?) => {
        $( const $name: &[u8] = include_bytes!(concat!("../assets/icons/", $file)); )+
    };
}

icons!(
    ARROW_DOWN => "arrow-down.svg",
    ARROW_LEFT => "arrow-left.svg",
    BELL_OFF => "bell-off.svg",
    BOOKMARK => "bookmark.svg",
    CHECK => "check.svg",
    CHECK_CHECK => "check-check.svg",
    CLOCK => "clock.svg",
    ELLIPSIS => "ellipsis-vertical.svg",
    FILE => "file.svg",
    IMAGE => "image.svg",
    MENU => "menu.svg",
    MICROPHONE => "microphone.svg",
    PHONE => "phone.svg",
    MOON => "moon.svg",
    PAUSE => "player-pause.svg",
    PLAY => "player-play.svg",
    PAPERCLIP => "paperclip.svg",
    PENCIL => "pencil.svg",
    PIN => "pin.svg",
    SEARCH => "search.svg",
    SEND => "send.svg",
    SETTINGS => "settings.svg",
    SMILE => "smile.svg",
    SUN => "sun.svg",
    USERS => "users.svg",
    X => "x.svg",
);

/// Размер пункта меню сообщения.
const MENU_ITEM: f32 = 34.0;
const MENU_WIDTH: f32 = 210.0;

pub fn title(app: &App) -> String {
    if app.who.is_empty() {
        format!("Nodus — {}", app.chats[app.selected].title)
    } else {
        // Два окна на одной машине различаются по имени.
        format!("Nodus ({}) — {}", app.who, app.chats[app.selected].title)
    }
}

// --- Каркас ----------------------------------------------------------------

pub fn view(app: &App) -> El<'_> {
    let p = app.palette();
    let body: El<'_> = if app.width < 720.0 {
        if app.show_chat {
            chat_column(app, true)
        } else {
            list_column(app, true, Length::Fill)
        }
    } else if app.width < 1100.0 {
        row![
            list_column(app, true, Length::Fixed(320.0)),
            chat_column(app, false),
        ]
        .into()
    } else {
        row![
            rail(p),
            list_column(app, false, Length::Fixed(320.0)),
            chat_column(app, false),
        ]
        .into()
    };
    let body: El<'_> = container(body)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| theme::surface(p.window_bg, 0.0))
        .into();
    // Слои поверх окна: меню, затем окна «Новый чат», настроек и контакта.
    let overlay = match (app.menu, app.chat_menu) {
        // Запрос привязки — модально поверх всего.
        _ if app.pair_request.is_some() => pair_overlay(app),
        (Some(menu), _) => menu_overlay(app, menu),
        (None, Some(menu)) => chat_menu_overlay(app, menu),
        (None, None) if app.viewer.is_some() => viewer_overlay(app),
        (None, None) if app.forward.is_some() => forward_overlay(app),
        (None, None) if app.group_dialog.is_some() => group_dialog_overlay(app),
        (None, None) if app.group_info.is_some() => group_info_overlay(app),
        (None, None) if app.dialog.is_some() => dialog_overlay(app),
        (None, None) if app.settings.is_some() => settings_overlay(app),
        (None, None) if app.contact.is_some() => contact_overlay(app),
        (None, None) if app.devices.is_some() => devices_overlay(app),
        (None, None) => return body,
    };
    Stack::with_children(vec![body, overlay]).into()
}

/// Слой на всё окно: клик мимо закрывает то, что открыто; `dim` — притушить
/// фон под окном, как у модальных окон TD (меню фон не трогают).
fn veil<'a>(on_press: Message, dim: bool) -> El<'a> {
    let back: El<'a> = if dim {
        container(space::Space::new().width(Length::Fill).height(Length::Fill))
            .style(|_: &iced::Theme| container::Style {
                background: Some(Background::Color(Color {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.4,
                })),
                ..container::Style::default()
            })
            .into()
    } else {
        space::Space::new()
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    };
    mouse_area(back)
        .on_press(on_press.clone())
        .on_right_press(on_press)
        .into()
}

/// Карточка меню под курсором; любой клик мимо закрывает её, за края окна
/// карточка не выходит.
fn menu_card<'a>(app: &'a App, at: iced::Point, items: Vec<El<'a>>) -> El<'a> {
    let p = app.palette();
    let rows = items.len();
    let card = container(
        Column::with_children(items)
            .width(Length::Fixed(MENU_WIDTH))
            .spacing(2.0),
    )
    .padding(4.0)
    .style(move |_| container::Style {
        shadow: Shadow {
            color: Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.3,
            },
            offset: Vector::new(0.0, 4.0),
            blur_radius: 16.0,
        },
        ..theme::surface(p.window_bg, 8.0)
    });
    let x = (at.x).clamp(0.0, (app.width - MENU_WIDTH - 16.0).max(0.0));
    let y = (at.y).clamp(0.0, (app.height - MENU_ITEM * rows as f32 - 16.0).max(0.0));
    let card: El<'a> = container(card)
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(pad(y, 0.0, 0.0, x))
        .into();
    Stack::with_children(vec![veil(Message::CloseMenu, false), card]).into()
}

/// Меню сообщения: пункты для своего и чужого сообщения различаются.
fn menu_overlay<'a>(app: &'a App, menu: Menu) -> El<'a> {
    let p = app.palette();
    let m = app.chats[app.selected]
        .messages
        .iter()
        .rev()
        .find(|m| m.id == menu.id);
    let Some(m) = m else {
        return veil(Message::CloseMenu, false);
    };
    let pinned = app.chats[app.selected].pinned_message_id == Some(m.id);
    let mut items: Vec<El<'a>> = Vec::new();
    if !m.service {
        items.push(quick_reactions(m, p));
    }
    // Копируем выделение целиком, если оно задевает это сообщение, иначе весь текст.
    let copy = app
        .selection
        .filter(|sel| {
            sel.range_in(&app.chats[app.selected].messages, m.id)
                .is_some()
        })
        .and_then(|_| crate::selected_text(app))
        .unwrap_or_else(|| preview_text(m));
    items.extend([
        menu_item("Ответить", p, Message::Reply(m.clone())),
        menu_item("Копировать", p, Message::Copy(copy)),
    ]);
    items.push(menu_item(
        "Выбрать сообщения",
        p,
        Message::SelectStart(m.id),
    ));
    if !m.service {
        items.push(menu_item("Скопировать ссылку", p, Message::CopyLink(m.id)));
    }
    if !m.service {
        items.push(menu_item("Переслать", p, Message::Forward(m.clone())));
    }
    if m.out() && m.display_state() == MsgState::Failed {
        items.push(menu_item("Повторить отправку", p, Message::Retry(m.id)));
    }
    if m.out() {
        items.push(menu_item("Изменить", p, Message::Edit(m.clone())));
    }
    items.push(menu_item(
        if pinned {
            "Открепить"
        } else {
            "Закрепить"
        },
        p,
        Message::Pin(m.clone(), !pinned),
    ));
    if m.out() {
        items.push(menu_item("Удалить", p, Message::Delete(m.id)));
    }
    menu_card(app, menu.at, items)
}

/// Быстрые реакции над меню сообщения — как в TD; наша подсвечена.
fn quick_reactions<'a>(m: &Msg, p: Palette) -> El<'a> {
    let mut row = row![].spacing(4.0).padding([0.0, 6.0]);
    for emoji in QUICK_REACTIONS {
        let mine = m.reactions.iter().any(|r| r.emoji == *emoji && r.mine);
        row = row.push(reaction_chip(
            emoji,
            None,
            mine,
            p,
            Message::React(m.clone(), emoji.to_owned(), !mine),
        ));
    }
    container(row)
        .width(Length::Fill)
        .height(MENU_ITEM)
        .center_y(Length::Shrink)
        .into()
}

/// Эмодзи быстрой реакции из меню (как в TD).
const QUICK_REACTIONS: [&str; 5] = ["👍", "❤", "😂", "😢", "🙏"];

/// Эмодзи реакции кнопкой; `count` — сколько поставили (в меню его нет).
fn reaction_chip(
    emoji: &str,
    count: Option<i64>,
    mine: bool,
    p: Palette,
    on_press: Message,
) -> El<'static> {
    let label = match count {
        Some(n) => format!("{emoji} {n}"),
        None => emoji.to_owned(),
    };
    button(text(label).size(13.0))
        .padding([3.0, 8.0])
        .style(move |_, _| button::Style {
            text_color: p.window_fg,
            background: Some(Background::Color(if mine {
                p.accent.scale_alpha(0.25)
            } else {
                p.window_bg_over
            })),
            border: Border::default().rounded(12.0),
            shadow: Shadow::default(),
            snap: false,
        })
        .on_press(on_press)
        .into()
}

/// Реакции под бабблом; клик — поставить/снять свою, наведение — кто поставил.
fn reactions_row(m: &Msg, p: Palette) -> El<'static> {
    let mut row = row![].spacing(4.0);
    for r in &m.reactions {
        let chip = reaction_chip(
            &r.emoji,
            Some(r.count),
            r.mine,
            p,
            Message::React(m.clone(), r.emoji.clone(), !r.mine),
        );
        row = row.push(if r.names.is_empty() {
            chip
        } else {
            iced::widget::tooltip(
                chip,
                container(text(r.names.join(", ")).size(13.0).color(p.window_bg))
                    .padding([6.0, 10.0])
                    .style(move |t: &iced::Theme| container::Style {
                        background: Some(p.window_fg.into()),
                        ..container::rounded_box(t)
                    }),
                iced::widget::tooltip::Position::Top,
            )
            .into()
        });
    }
    row.into()
}

/// Меню чата в списке: закрепить, без звука, удалить («Избранное» не удаляется).
fn chat_menu_overlay<'a>(app: &'a App, menu: Menu) -> El<'a> {
    let p = app.palette();
    let Some(chat) = app.chats.iter().find(|c| c.id == menu.id) else {
        return veil(Message::CloseMenu, false);
    };
    let mut items = vec![
        menu_item(
            if chat.pinned {
                "Открепить"
            } else {
                "Закрепить"
            },
            p,
            Message::ChatPin(chat.id, !chat.pinned),
        ),
        menu_item(
            if chat.muted {
                "Включить уведомления"
            } else {
                "Отключить уведомления"
            },
            p,
            Message::ChatMute(chat.id, !chat.muted),
        ),
    ];
    if chat.core && chat.id != SAVED_ID && !chat.group {
        items.push(menu_item(
            if chat.blocked {
                "Разблокировать"
            } else {
                "Заблокировать"
            },
            p,
            Message::ChatBlock(chat.id, !chat.blocked),
        ));
    }
    // Не в сети, но адрес помним — позвонить ещё раз (иначе — новое приглашение).
    if chat.core && chat.trust.is_some() && chat.status != "в сети" && !chat.blocked {
        items.push(menu_item(
            "Позвонить ещё раз",
            p,
            Message::ChatRedial(chat.id),
        ));
    }
    if chat.core && chat.group {
        items.push(menu_item("Участники", p, Message::GroupInfo(chat.id)));
        items.push(menu_item(
            "Добавить участников",
            p,
            Message::GroupAdd(chat.id),
        ));
    } else if chat.core && chat.trust.is_some() && chat.id != SAVED_ID {
        items.push(menu_item("Создать группу", p, Message::GroupNew));
    }
    if chat.id != SAVED_ID {
        items.push(menu_item(
            if chat.group {
                "Покинуть группу"
            } else {
                "Удалить чат"
            },
            p,
            Message::ChatDelete(chat.id),
        ));
    }
    menu_card(app, menu.at, items)
}

/// Подпись и кнопка окна (диалога, настроек).
fn sheet_label(s: &'static str, p: Palette) -> El<'static> {
    text(s).size(12.0).color(p.window_sub_fg).into()
}

fn sheet_button(s: &'static str, p: Palette, on_press: Message) -> El<'static> {
    sheet_button_colored(s, p, p.window_fg, on_press)
}

/// Кнопка окна; `color` — цвет подписи (активная «День»/«Ночь» — акцентом).
fn sheet_button_colored(
    s: &'static str,
    p: Palette,
    color: Color,
    on_press: Message,
) -> El<'static> {
    button(text(s).size(13.0).color(color))
        .padding([8.0, 14.0])
        .style(theme::flat_button(p))
        .on_press(on_press)
        .into()
}

/// Поле ввода в окне.
fn field_style(
    p: Palette,
) -> impl Fn(iced::widget::text_input::Status) -> iced::widget::text_input::Style {
    move |status: iced::widget::text_input::Status| iced::widget::text_input::Style {
        background: p.window_bg_over.into(),
        border: Border::default()
            .rounded(6.0)
            .width(
                if matches!(status, iced::widget::text_input::Status::Focused { .. }) {
                    1.5
                } else {
                    0.0
                },
            )
            .color(p.accent),
        icon: p.window_sub_fg,
        placeholder: p.window_sub_fg,
        value: p.window_fg,
        selection: p.accent_bg.scale_alpha(0.4),
    }
}

/// «Значение + Копировать»: короткое — в строку, длинное (отпечаток) — кнопкой
/// под текстом.
fn copy_row<'a>(p: Palette, value: String, copy: Message) -> El<'a> {
    let long = value.len() > 40;
    let value_text = text(value)
        .font(if long { theme::MONO } else { theme::REGULAR })
        .size(13.0)
        .color(p.window_fg);
    let button = sheet_button("Копировать", p, copy);
    if long {
        column![value_text, button]
            .spacing(6.0)
            .width(Length::Fill)
            .into()
    } else {
        row![value_text.width(Length::Fill), button]
            .spacing(6.0)
            .align_y(Alignment::Center)
            .into()
    }
}

/// Начало и конец ссылки: целиком она в несколько строк и не читается —
/// её копируют, а не набирают.
fn invite_preview(url: &str) -> String {
    let head = url.floor_char_boundary(24);
    let tail = url.ceil_char_boundary(url.len().saturating_sub(6));
    format!("{}…{}", &url[..head], &url[tail..])
}

/// Наша ссылка приглашения: начало ссылки и «Копировать»; без сети — почему её нет.
fn invite_row<'a>(app: &'a App, p: Palette) -> El<'a> {
    let Some(url) = app.invite.as_ref() else {
        return text("Сеть не запущена — приглашения нет")
            .size(13.0)
            .color(p.window_sub_fg)
            .into();
    };
    column![
        row![
            text(invite_preview(url))
                .font(theme::MONO)
                .size(13.0)
                .color(p.window_fg)
                .width(Length::Fill),
            sheet_button("Копировать", p, Message::CopyInvite(url.clone())),
        ]
        .spacing(6.0)
        .align_y(Alignment::Center),
        text("Внутри — ваш адрес и ключи: собеседник проверит их по ссылке")
            .size(12.0)
            .color(p.window_sub_fg),
    ]
    .spacing(4.0)
    .width(Length::Fill)
    .into()
}

/// Строка списка устройств (свои или собеседника).
#[derive(Clone)]
struct DeviceRow {
    short_id: String,
    device_pk: Vec<u8>,
    revoked: bool,
    me: bool,
    online: bool,
}

impl From<&nodus_core::OwnDevice> for DeviceRow {
    fn from(d: &nodus_core::OwnDevice) -> Self {
        Self {
            short_id: nodus_core::short_id(&d.device_pk),
            device_pk: d.device_pk.clone(),
            revoked: d.revoked,
            me: d.me,
            online: d.online,
        }
    }
}

impl From<&nodus_core::DeviceInfo> for DeviceRow {
    fn from(d: &nodus_core::DeviceInfo) -> Self {
        Self {
            short_id: d.short_id.clone(),
            device_pk: d.device_pk.clone(),
            revoked: d.revoked,
            me: false,
            online: d.online,
        }
    }
}

/// Список устройств (своих или собеседника): короткий ID, состояние, отзыв.
fn devices_list<'a>(
    p: Palette,
    devices: &[DeviceRow],
    revoke: impl Fn(Vec<u8>) -> Message,
) -> El<'a> {
    let rows: Vec<El<'a>> = devices
        .iter()
        .map(|d| {
            let status = if d.revoked {
                "отозвано"
            } else if d.me {
                "это устройство"
            } else if d.online {
                "в сети"
            } else {
                "не в сети"
            };
            let color = if d.revoked {
                p.window_sub_fg
            } else if d.me || d.online {
                p.accent
            } else {
                p.window_sub_fg
            };
            let mut row = row![
                text(d.short_id.as_str())
                    .font(theme::MONO)
                    .size(13.0)
                    .color(if d.revoked {
                        p.window_sub_fg
                    } else {
                        p.window_fg
                    }),
                text(status).size(12.0).color(color),
            ]
            .spacing(8.0)
            .align_y(Alignment::Center);
            if !d.me && !d.revoked {
                row = row.push(sheet_button("Отозвать", p, revoke(d.device_pk.clone())));
            }
            row.into()
        })
        .collect();
    if rows.is_empty() {
        return text("одно устройство — при знакомстве")
            .size(12.0)
            .color(p.window_sub_fg)
            .into();
    }
    column(rows).spacing(4.0).into()
}

/// «Мои устройства»: список с отзывом, привязка нового по QR, ключ восстановления.
fn devices_overlay<'a>(app: &'a App) -> El<'a> {
    let p = app.palette();
    let d = app.devices.as_ref().expect("лист открыт");
    let pair: El<'a> = match &d.pair {
        None => sheet_button("Привязать новое устройство…", p, Message::DevicesPair),
        Some(url) => column![
            sheet_label("Покажите QR своему новому устройству (nodus --profile=<новый> --pair=<ссылка>): оно попросит доступ — подтвердите здесь в течение 10 минут. Корень аккаунта в ссылке не передаётся.", p),
            row![
                qr_row(app, p),
                sheet_button("Копировать ссылку", p, Message::DevicesCopied(url.clone())),
            ]
            .spacing(10.0)
            .align_y(Alignment::Center),
        ]
        .spacing(6.0)
        .into(),
    };
    let recovery: El<'a> = match &d.recovery {
        None => sheet_button("Показать ключ восстановления", p, Message::DevicesRecovery),
        Some(words) => column![
            sheet_label("Ключ восстановления — 24 слова: аккаунт с тем же ID на новой машине (nodus --recover=…). Запишите и храните вне устройства.", p),
            text(words.as_str())
                .font(theme::MONO)
                .size(13.0)
                .color(p.window_fg),
            sheet_button("Копировать ключ", p, Message::DevicesCopied(words.clone())),
        ]
        .spacing(6.0)
        .into(),
    };
    let card = container(
        column![
            text("Мои устройства")
                .font(theme::SEMIBOLD)
                .size(16.0)
                .color(p.window_bold_fg),
            sheet_label(
                "Все устройства аккаунта получают всё; отозванное теряет ключи",
                p
            ),
            devices_list(
                p,
                &d.devices.iter().map(DeviceRow::from).collect::<Vec<_>>(),
                Message::RevokeOwnDevice,
            ),
            space::vertical().height(12.0),
            pair,
            match &d.copied {
                Some(_) => text("Скопировано").size(12.0).color(p.accent),
                None => text("").size(12.0),
            },
            space::vertical().height(12.0),
            recovery,
            space::vertical().height(12.0),
            sheet_button("Закрыть", p, Message::DevicesClose),
        ]
        .width(460.0)
        .spacing(6.0),
    )
    .padding(16.0)
    .style(move |_| theme::surface(p.window_bg, 8.0));
    let card: El<'a> = container(card)
        .width(Length::Fill)
        .height(Length::Fill)
        .center(Length::Fill)
        .align_x(Alignment::Center)
        .into();
    Stack::with_children(vec![veil(Message::DevicesClose, true), card]).into()
}

/// Запрос нового устройства о привязке: имя и короткий ID устройства (сверить
/// на его экране), «Разрешить» — устройство получит все чаты и ключи аккаунта.
fn pair_overlay<'a>(app: &'a App) -> El<'a> {
    let p = app.palette();
    let r = app.pair_request.as_ref().expect("запрос есть");
    let card = container(
        column![
            text("Новое устройство")
                .font(theme::SEMIBOLD)
                .size(16.0)
                .color(p.window_bold_fg),
            text(format!(
                "«{}» ({}) запрашивает доступ к аккаунту по ссылке привязки. Сверьте ID с экраном нового устройства.",
                r.name, r.device
            ))
            .size(12.0)
            .color(p.window_sub_fg),
            row![
                sheet_button("Отклонить", p, Message::PairApprove(false)),
                sheet_button("Разрешить", p, Message::PairApprove(true)),
            ]
            .spacing(10.0),
        ]
        .width(420.0)
        .spacing(10.0),
    )
    .padding(16.0)
    .style(move |_| theme::surface(p.window_bg, 8.0));
    let card: El<'a> = container(card)
        .width(Length::Fill)
        .height(Length::Fill)
        .center(Length::Fill)
        .align_x(Alignment::Center)
        .into();
    Stack::with_children(vec![veil(Message::PairApprove(false), true), card]).into()
}

/// QR нашего приглашения: показать с экрана — собеседник считает камерой.
fn qr_row<'a>(app: &'a App, p: Palette) -> El<'a> {
    match &app.qr {
        Some(data) => {
            container(
                qr_code::QRCode::new(data)
                    .total_size(176.0)
                    .style(|_| qr_code::Style {
                        cell: Color::BLACK,
                        background: Color::WHITE,
                    }),
            )
            .padding(8.0)
            .style(move |_| theme::surface(Color::WHITE, 6.0))
            .into()
        }
        None => text("Для QR ссылка слишком длинная")
            .size(12.0)
            .color(p.window_sub_fg)
            .into(),
    }
}

/// Настройки поверх всего: имя, тема, свой ID, отпечаток, устройство и
/// приглашение.
/// Состояние релея словами.
fn relay_status(app: &App) -> String {
    match app.relay.as_ref().map(|(c, a)| (*c, a.as_str())) {
        None => "не задан — собеседники из другой сети не дозвонятся; Enter — сохранить".into(),
        Some((true, a)) => format!("подключён: {a}"),
        Some((false, "")) => "выключен".into(),
        Some((false, a)) => {
            format!("не подключён ({a}) — переподключаемся сами; Enter — сохранить")
        }
    }
}

fn settings_overlay<'a>(app: &'a App) -> El<'a> {
    let p = app.palette();
    let s = app.settings.as_ref().expect("настройки открыты");
    let identity = s
        .identity
        .clone()
        .unwrap_or_else(|| nodus_core::IdentityInfo {
            name: String::new(),
            short_id: "…".into(),
            fingerprint: String::new(),
            device_id: "…".into(),
        });
    let active = move |night: bool| {
        if night == app.night {
            p.accent
        } else {
            p.window_fg
        }
    };
    let active_lang = |en: bool, app: &App| {
        if en == app.lang_en {
            p.accent
        } else {
            p.window_fg
        }
    };
    // Окно выше экрана не растёт: лист прокручивается.
    let card = container(scrollable(
        column![
            text("Настройки")
                .font(theme::SEMIBOLD)
                .size(16.0)
                .color(p.window_bold_fg),
            sheet_label("Ваше имя (видят собеседники)", p),
            text_input("Имя", &s.name)
                .on_input(Message::SettingsName)
                .size(13.0)
                .padding(pad(8.0, 10.0, 8.0, 10.0))
                .style(move |_, status| field_style(p)(status)),
            sheet_label("Тема", p),
            row![
                sheet_button_colored("День", p, active(false), Message::SetTheme(false)),
                sheet_button_colored("Ночь", p, active(true), Message::SetTheme(true)),
                space::horizontal(),
                sheet_button_colored(
                    "Русский",
                    p,
                    active_lang(false, app),
                    Message::SetLang(false)
                ),
                sheet_button_colored("English", p, active_lang(true, app), Message::SetLang(true)),
                sheet_button_colored(
                    if app.dnd {
                        "Не беспокоить: вкл"
                    } else {
                        "Не беспокоить: выкл"
                    },
                    p,
                    active(app.dnd),
                    Message::ToggleDnd,
                ),
            ]
            .spacing(6.0),
            space::vertical().height(12.0),
            sheet_label(
                "Релей — для связи не из одной сети (tls://адрес:порт; несколько через запятую)",
                p
            ),
            text_input("tls://203.0.113.7:7100", &s.relay)
                .on_input(Message::SettingsRelay)
                .on_submit(Message::SettingsRelaySave)
                .size(13.0)
                .padding(pad(8.0, 10.0, 8.0, 10.0))
                .style(move |_, status| field_style(p)(status)),
            text(relay_status(app)).size(12.0).color(p.window_fg),
            if s.relay_fp.is_empty() {
                El::from(space::vertical().height(0.0))
            } else {
                text(format!("Отпечаток TLS релея: {}", s.relay_fp))
                    .size(12.0)
                    .color(p.window_sub_fg)
                    .into()
            },
            sheet_label(
                "Порт для входящих (0 — не слушать; для прямой связи в сети)",
                p
            ),
            text_input("4881", &s.port)
                .on_input(Message::SettingsPort)
                .on_submit(Message::SettingsPortSave)
                .size(13.0)
                .padding(pad(8.0, 10.0, 8.0, 10.0))
                .style(move |_, status| field_style(p)(status)),
            text(if app.my_address.is_empty() {
                "Входящие не принимаются: собеседники звонят только через релей".to_owned()
            } else {
                format!("Сейчас слушаем {}", app.my_address)
            })
            .size(12.0)
            .color(p.window_fg),
            sheet_label("Ваш ID — как вас найти", p),
            copy_row(
                p,
                identity.short_id.clone(),
                Message::SettingsCopy(identity.short_id.clone()),
            ),
            sheet_label("Отпечаток — для сверки с собеседником", p),
            copy_row(
                p,
                identity.fingerprint.clone(),
                Message::SettingsCopy(identity.fingerprint.clone()),
            ),
            sheet_label("Устройство", p),
            text(identity.device_id)
                .font(theme::MONO)
                .size(13.0)
                .color(p.window_fg),
            space::vertical().height(12.0),
            space::vertical().height(12.0),
            sheet_label("Ваше приглашение — отправьте его собеседнику", p),
            invite_row(app, p),
            space::vertical().height(12.0),
            sheet_label(
                "Резервная копия — база, ключ и вложения под паролем (для другой машины)",
                p
            ),
            match &app.backup {
                None => sheet_button("Сохранить копию…", p, Message::BackupPick),
                Some(_) => row![
                    text_input(
                        "Пароль копии (от 4 знаков)",
                        app.backup.as_ref().map_or("", |b| b.passphrase.as_str()),
                    )
                    .on_input(Message::BackupPassphrase)
                    .on_submit(Message::BackupSave)
                    .size(13.0)
                    .padding(pad(8.0, 10.0, 8.0, 10.0))
                    .style(move |_, status| field_style(p)(status)),
                    sheet_button("Сохранить", p, Message::BackupSave),
                ]
                .spacing(6.0)
                .align_y(Alignment::Center)
                .into(),
            },
            space::vertical().height(12.0),
            sheet_button(
                "Мои устройства — привязка нового, ключ восстановления",
                p,
                Message::DevicesOpen
            ),
            space::vertical().height(6.0),
            sheet_label("Хранилище — база, вложения и кто их сколько занимает", p),
            match &s.storage {
                None => text("…").size(13.0).color(p.window_sub_fg),
                Some(st) => text(format!(
                    "База {} · вложения {} ({} файлов){}",
                    nodus_core::human_len(st.db_bytes),
                    nodus_core::human_len(st.files_bytes),
                    st.files,
                    st.chats
                        .iter()
                        .filter(|c| c.bytes > 0)
                        .take(5)
                        .map(|c| format!("\n{} · {}", c.title, nodus_core::human_len(c.bytes)))
                        .collect::<String>()
                ))
                .size(13.0)
                .color(p.window_fg),
            },
            match s.storage.as_ref().filter(|st| st.files > 0) {
                Some(_) => sheet_button("Очистить вложения", p, Message::StorageClear),
                None => space::Space::new().height(0.0).into(),
            },
            space::vertical().height(12.0),
            sheet_button("Закрыть", p, Message::SettingsClose),
        ]
        .width(440.0)
        .spacing(6.0),
    ))
    .max_height((app.height - 24.0).max(240.0))
    .padding(16.0)
    .style(move |_| theme::surface(p.window_bg, 8.0));
    let card: El<'a> = container(card)
        .width(Length::Fill)
        .height(Length::Fill)
        .center(Length::Fill)
        .align_x(Alignment::Center)
        .into();
    Stack::with_children(vec![veil(Message::SettingsClose, true), card]).into()
}

/// «Новый чат» поверх всего: ссылка приглашения (или адрес) собеседника, своё
/// имя и своё приглашение.
fn dialog_overlay<'a>(app: &'a App) -> El<'a> {
    let p = app.palette();
    let d = app.dialog.as_ref().expect("окно открыто");
    let veil = veil(Message::DialogClose, true);
    // Ошибка адреса — под полем; пустая строка того же типа держит место.
    let error_line: El<'a> = match &d.error {
        Some(error) => text(error.as_str()).size(12.0).color(p.accent).into(),
        None => space::vertical().height(0.0).into(),
    };
    let card = container(
        column![
            text("Новый чат")
                .font(theme::SEMIBOLD)
                .size(16.0)
                .color(p.window_bold_fg),
            sheet_label("Ссылка приглашения собеседника — или адрес (адрес:порт)", p),
            text_input("nodus://invite#…  или  127.0.0.1:4881", &d.target)
                .id(DIALOG_TARGET.clone())
                .on_input(Message::DialogTarget)
                .on_submit(Message::Connect)
                .size(13.0)
                .padding(pad(8.0, 10.0, 8.0, 10.0))
                .style(move |_, status| field_style(p)(status)),
            error_line,
            row![
                sheet_button("Подключиться", p, Message::Connect),
                sheet_button("Закрыть", p, Message::DialogClose),
                space::horizontal().width(Length::Fill),
                sheet_button("Открыть файл…", p, Message::InvitePick),
            ]
            .spacing(6.0)
            .align_y(Alignment::Center),
            space::vertical().height(12.0),
            sheet_label("Ваше имя (видят собеседники)", p),
            text_input("Имя", &d.name)
                .on_input(Message::DialogName)
                .size(13.0)
                .padding(pad(8.0, 10.0, 8.0, 10.0))
                .style(move |_, status| field_style(p)(status)),
            space::vertical().height(12.0),
            row![
                qr_row(app, p),
                column![
                    sheet_label("Ваше приглашение — отправьте его собеседнику", p),
                    invite_row(app, p),
                    space::vertical().height(12.0),
                    sheet_label(
                        "Резервная копия — база, ключ и вложения под паролем (для другой машины)",
                        p
                    ),
                    match &app.backup {
                        None => sheet_button("Сохранить копию…", p, Message::BackupPick),
                        Some(_) => row![
                            text_input(
                                "Пароль копии (от 4 знаков)",
                                app.backup.as_ref().map_or("", |b| b.passphrase.as_str()),
                            )
                            .on_input(Message::BackupPassphrase)
                            .on_submit(Message::BackupSave)
                            .size(13.0)
                            .padding(pad(8.0, 10.0, 8.0, 10.0))
                            .style(move |_, status| field_style(p)(status)),
                            sheet_button("Сохранить", p, Message::BackupSave),
                        ]
                        .spacing(6.0)
                        .align_y(Alignment::Center)
                        .into(),
                    },
                ]
                .width(Length::Fill)
                .spacing(4.0),
            ]
            .spacing(12.0)
            .align_y(Alignment::Start),
            space::vertical().height(12.0),
            sheet_label("Ваш адрес — если собеседник подключается по адресу", p),
            copy_row(p, app.my_address.clone(), Message::CopyAddress),
        ]
        .width(460.0)
        .spacing(6.0),
    )
    .padding(16.0)
    .style(move |_| theme::surface(p.window_bg, 8.0));
    let card: El<'a> = container(card)
        .width(Length::Fill)
        .height(Length::Fill)
        .center(Length::Fill)
        .align_x(Alignment::Center)
        .into();
    Stack::with_children(vec![veil, card]).into()
}

/// Чекбокс мультивыбора — круглый, акцент с белой галочкой, как в TD.
fn check_style(status: checkbox::Status, p: Palette) -> checkbox::Style {
    let on = matches!(
        status,
        checkbox::Status::Active { is_checked: true }
            | checkbox::Status::Hovered { is_checked: true }
    );
    checkbox::Style {
        background: if on {
            p.accent.into()
        } else {
            Color::TRANSPARENT.into()
        },
        icon_color: p.on_accent,
        border: Border {
            radius: 10.0.into(),
            width: 1.5,
            color: if on { p.accent } else { p.window_sub_fg },
        },
        text_color: None,
    }
}

/// Режим мультивыбора: вместо композера — счётчик и действия, как в TD.
fn selection_bar<'a>(n: usize, p: Palette) -> El<'a> {
    row![
        icon_button(X, p, Message::SelectCancel),
        text(format!("{}: {n}", tr("Выбрано")))
            .size(13.0)
            .color(p.window_fg)
            .width(Length::Fill),
        sheet_button("Копировать", p, Message::SelectedCopy),
        sheet_button("Переслать", p, Message::SelectedForward),
        sheet_button_colored("Удалить", p, p.draft_fg, Message::SelectedDelete),
    ]
    .spacing(4.0)
    .padding([8.0, 8.0])
    .into()
}

/// «Переслать…»: в какой чат. Открытый чат (откуда) и «Запросы» не предлагаются.
fn forward_overlay<'a>(app: &'a App) -> El<'a> {
    let p = app.palette();
    let ms = app.forward.as_ref().expect("список открыт");
    let rows: Vec<El<'a>> = app
        .chats
        .iter()
        .enumerate()
        .filter(|(i, c)| *i != app.selected && !c.request)
        .map(|(i, c)| {
            button(
                row![
                    avatar(c.id as u32, &c.title, p, 34.0),
                    text(c.title.as_str()).size(13.0).color(p.window_fg),
                ]
                .spacing(10.0)
                .align_y(Alignment::Center)
                .width(Length::Fill),
            )
            .width(Length::Fill)
            .padding([6.0, 10.0])
            .style(theme::flat_button(p))
            .on_press(Message::ForwardTo(i))
            .into()
        })
        .collect();
    let card = container(
        column![
            text("Переслать…")
                .font(theme::SEMIBOLD)
                .size(16.0)
                .color(p.window_bold_fg),
            text(if ms.len() == 1 {
                preview_text(&ms[0])
            } else {
                format!("Сообщений: {}", ms.len())
            })
            .size(12.0)
            .color(p.window_sub_fg),
            container(scrollable(Column::with_children(rows).spacing(2.0)).height(280.0))
                .style(move |_| theme::surface(p.window_bg_over, 6.0)),
            row![sheet_button("Отмена", p, Message::Escape)],
        ]
        .width(300.0)
        .spacing(8.0),
    )
    .padding(16.0)
    .style(move |_| theme::surface(p.window_bg, 8.0));
    let card: El<'a> = container(card)
        .width(Length::Fill)
        .height(Length::Fill)
        .center(Length::Fill)
        .align_x(Alignment::Center)
        .into();
    Stack::with_children(vec![veil(Message::Escape, true), card]).into()
}

/// «Новая группа» / «Добавить в группу»: название и кого берём — личные чаты
/// с установленным доверием; ядро требует, чтобы все были в сети.
fn group_dialog_overlay<'a>(app: &'a App) -> El<'a> {
    let p = app.palette();
    let d = app.group_dialog.as_ref().expect("окно открыто");
    let adding = d.add_to.is_some();
    let mut rows: Vec<El<'a>> = app
        .chats
        .iter()
        .filter(|c| c.core && !c.group && c.trust.is_some() && !c.request && Some(c.id) != d.add_to)
        .map(|c| {
            let on = d.picked.contains(&c.id);
            let mark = text(if on { "✓" } else { "○" }).size(14.0).color(if on {
                p.accent
            } else {
                p.window_sub_fg
            });
            let status = if c.status == "в сети" {
                "в сети"
            } else {
                "не в сети"
            };
            button(
                row![
                    mark,
                    avatar(c.id as u32, &c.title, p, 30.0),
                    text(c.title.as_str()).size(13.0).color(p.window_fg),
                    space::horizontal(),
                    text(status).size(11.0).color(p.window_sub_fg),
                ]
                .spacing(10.0)
                .align_y(Alignment::Center)
                .width(Length::Fill),
            )
            .width(Length::Fill)
            .padding([5.0, 8.0])
            .style(theme::flat_button(p))
            .on_press(Message::GroupToggle(c.id))
            .into()
        })
        .collect();
    if rows.is_empty() {
        rows.push(
            text("Нет личных чатов с установленным доверием — сначала обменяйтесь приглашениями")
                .size(13.0)
                .color(p.window_sub_fg)
                .into(),
        );
    }
    let title = text(if adding {
        "Добавить в группу"
    } else {
        "Новая группа"
    })
    .font(theme::SEMIBOLD)
    .size(16.0)
    .color(p.window_bold_fg);
    let mut list = column![].spacing(8.0);
    list = list.push(title);
    if !adding {
        list = list.push(
            text_input("Название группы", &d.name)
                .on_input(Message::GroupName)
                .size(13.0)
                .padding(pad(8.0, 10.0, 8.0, 10.0))
                .style(move |_, status| field_style(p)(status)),
        );
    }
    list = list
        .push(sheet_label("Кого добавить — те, кто сейчас в сети", p))
        .push(
            container(
                scrollable(Column::with_children(rows).spacing(2.0))
                    .height(260.0)
                    .width(Length::Fill),
            )
            .style(move |_| theme::surface(p.window_bg_over, 6.0)),
        )
        .push(row![
            sheet_button(
                if adding {
                    "Добавить"
                } else {
                    "Создать"
                },
                p,
                Message::GroupCreate
            ),
            sheet_button("Отмена", p, Message::Escape),
        ]);
    let card = container(list.width(320.0))
        .padding(16.0)
        .style(move |_| theme::surface(p.window_bg, 8.0));
    let card: El<'a> = container(card)
        .width(Length::Fill)
        .height(Length::Fill)
        .center(Length::Fill)
        .align_x(Alignment::Center)
        .into();
    Stack::with_children(vec![veil(Message::Escape, true), card]).into()
}

/// «Участники»: кто в группе по MLS, добавить, покинуть.
fn group_info_overlay<'a>(app: &'a App) -> El<'a> {
    let p = app.palette();
    let id = app.group_info.expect("открыто");
    let rows: Vec<El<'a>> = app
        .members
        .get(&id)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|m| {
            let i_admin = app
                .members
                .get(&id)
                .is_some_and(|ms| ms.iter().any(|x| x.me && x.admin));
            let button: El<'a> = if m.me {
                text("").size(13.0).into()
            } else if i_admin {
                row![
                    if m.admin {
                        text("").size(13.0).into()
                    } else {
                        sheet_button("Админ", p, Message::GroupAdmin(id, m.aid.clone()))
                    },
                    sheet_button("Исключить", p, Message::GroupRemove(id, m.aid.clone())),
                ]
                .spacing(6.0)
                .into()
            } else {
                text("").size(13.0).into()
            };
            row![
                text(m.name).size(13.0).color(p.window_fg),
                if m.admin {
                    text("· админ").size(12.0).color(p.accent)
                } else {
                    text("").size(12.0)
                },
                space::horizontal(),
                button,
            ]
            .align_y(Alignment::Center)
            .spacing(6.0)
            .into()
        })
        .collect();
    let list = column![
        text("Участники")
            .font(theme::SEMIBOLD)
            .size(16.0)
            .color(p.window_bold_fg),
        container(
            scrollable(Column::with_children(rows).spacing(8.0))
                .height(240.0)
                .width(Length::Fill),
        )
        .padding(10.0)
        .style(move |_| theme::surface(p.window_bg_over, 6.0)),
        row![
            sheet_button("Добавить участников", p, Message::GroupAdd(id)),
            sheet_button("Покинуть группу", p, Message::ChatDelete(id)),
            sheet_button("Закрыть", p, Message::Escape),
        ]
        .spacing(6.0),
    ]
    .width(320.0)
    .spacing(8.0);
    let card = container(list)
        .padding(16.0)
        .style(move |_| theme::surface(p.window_bg, 8.0));
    let card: El<'a> = container(card)
        .width(Length::Fill)
        .height(Length::Fill)
        .center(Length::Fill)
        .align_x(Alignment::Center)
        .into();
    Stack::with_children(vec![veil(Message::Escape, true), card]).into()
}

/// «Информация о контакте» поверх всего: кто это, код безопасности, доверие,
/// блокировка, удаление (baseline: «проверка ключа» — сравнением кода).
/// Просмотрщик картинки: тёмный фон на всё окно, клик по картинке или Esc
/// закрывают, внизу подпись и «Сохранить как…».
fn viewer_overlay<'a>(app: &'a App) -> El<'a> {
    let p = app.palette();
    let v = app.viewer.as_ref().expect("просмотрщик открыт");
    let caption = if v.caption.trim().is_empty() {
        "Картинка".to_owned()
    } else {
        v.caption.clone()
    };
    let zoom = app.viewer_zoom;
    let zoom_button = |label: &'static str, msg: Message| {
        button(text(label).size(13.0).color(p.window_bold_fg))
            .padding([4.0, 8.0])
            .style(theme::flat_button(p))
            .on_press(msg)
    };
    let bar: El<'a> = row![
        text(caption).size(14.0).color(Color::WHITE),
        space::horizontal(),
        // Увеличение (M5): «+»/«−», «Вписать» — как было; увеличенное листается.
        zoom_button("−", Message::ViewerZoom(1.0 / 1.25)),
        text(format!("{}%", (zoom * 100.0).round() as i32))
            .size(13.0)
            .color(Color::WHITE),
        zoom_button("+", Message::ViewerZoom(1.25)),
        zoom_button("Вписать", Message::ViewerFit),
        button(text("Сохранить как…").size(13.0).color(p.window_bold_fg))
            .padding([4.0, 10.0])
            .style(theme::flat_button(p))
            .on_press(Message::FileSave(v.id)),
    ]
    .spacing(8.0)
    .align_y(Alignment::Center)
    .into();
    // Картинка вписывается в окно и умножается на масштаб; увеличенная — в прокрутке.
    let (iw, ih) = match &v.handle {
        iced::widget::image::Handle::Rgba { width, height, .. } => (*width as f32, *height as f32),
        _ => (1.0, 1.0),
    };
    let fit = ((app.width - 32.0) / iw).min((app.height - 90.0) / ih);
    let (w, h) = (iw * fit * zoom, ih * fit * zoom);
    let picture = image(v.handle.clone())
        .content_fit(ContentFit::None)
        .width(Length::Fixed(w))
        .height(Length::Fixed(h));
    let stage: El<'a> = if zoom > 1.0 {
        scrollable(container(picture).padding(8.0))
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    } else {
        container(picture)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Vertical::Center)
            .into()
    };
    let content: El<'a> = column![stage, bar]
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(16.0)
        .into();
    let back: El<'a> = container(space::Space::new().width(Length::Fill).height(Length::Fill))
        .style(|_: &iced::Theme| container::Style {
            background: Some(Background::Color(Color {
                r: 0.05,
                g: 0.05,
                b: 0.06,
                a: 1.0,
            })),
            ..container::Style::default()
        })
        .into();
    let back = mouse_area(back)
        .on_press(Message::ViewerClose)
        .on_right_press(Message::ViewerClose);
    Stack::with_children(vec![back.into(), content]).into()
}

fn contact_overlay<'a>(app: &'a App) -> El<'a> {
    let p = app.palette();
    let info = app.contact.as_ref().expect("контакт открыт");
    let status = if info.blocked {
        "заблокирован"
    } else if info.online {
        "в сети"
    } else {
        "не в сети"
    };
    let status_color = if info.blocked {
        p.window_sub_fg
    } else if info.online {
        p.accent
    } else {
        p.window_sub_fg
    };
    let (trust, trust_color) = match info.trust {
        Trust::FirstKey => (Trust::FirstKey.label(), p.window_sub_fg),
        Trust::Invite => (Trust::Invite.label(), p.accent),
        Trust::Confirmed => (Trust::Confirmed.label(), p.accent),
    };
    let id = info.conversation_id;
    let confirmed: El<'a> = if info.trust == Trust::Confirmed {
        row![
            icon(CHECK, p.accent, 16.0),
            text("Код безопасности сверен").size(13.0).color(p.accent)
        ]
        .spacing(8.0)
        .align_y(Alignment::Center)
        .into()
    } else {
        sheet_button("Код безопасности сверен", p, Message::ContactConfirm(id))
    };
    let address: El<'a> = match &info.address {
        Some(address) => copy_row(p, address.clone(), Message::SettingsCopy(address.clone())),
        None => text("неизвестен").size(13.0).color(p.window_sub_fg).into(),
    };
    // Как у Signal: код читают вслух группами — по четыре в строке.
    let groups: Vec<&str> = info.safety_code.split(' ').collect();
    let card = container(
        column![
            text("Контакт")
                .font(theme::SEMIBOLD)
                .size(16.0)
                .color(p.window_bold_fg),
            row![
                avatar(id as u32, &info.title, p, 48.0),
                column![
                    text(info.title.as_str())
                        .font(theme::SEMIBOLD)
                        .size(15.0)
                        .color(p.window_bold_fg),
                    row![
                        dot(status_color),
                        text(status).size(13.0).color(status_color),
                        text("·").size(13.0).color(p.window_sub_fg),
                        text(trust).size(13.0).color(trust_color),
                    ]
                    .spacing(6.0)
                    .align_y(Alignment::Center),
                ]
                .spacing(2.0),
            ]
            .spacing(12.0)
            .align_y(Alignment::Center),
            space::vertical().height(12.0),
            sheet_label("ID", p),
            copy_row(p, info.short_id.clone(), Message::SettingsCopy(info.short_id.clone())),
            space::vertical().height(6.0),
            sheet_label("Код безопасности — сверьте с собеседником по другому каналу: он одинаков у вас обоих", p),
            text(groups[..4].join("    "))
                .font(theme::MONO)
                .size(15.0)
                .color(p.window_fg),
            text(groups[4..].join("    "))
                .font(theme::MONO)
                .size(15.0)
                .color(p.window_fg),
            confirmed,
            space::vertical().height(6.0),
            sheet_label("Устройства — код безопасности считается по всем", p),
            devices_list(
                p,
                &info.devices.iter().map(DeviceRow::from).collect::<Vec<_>>(),
                |pk| Message::RevokeDevice(id, pk),
            ),
            sheet_label("Адрес", p),
            address,
            space::vertical().height(12.0),
            row![
                sheet_button(
                    if info.blocked {
                        "Разблокировать"
                    } else {
                        "Заблокировать"
                    },
                    p,
                    Message::ContactBlock(id, !info.blocked),
                ),
                sheet_button("Удалить чат", p, Message::ContactDelete(id)),
                sheet_button("Закрыть", p, Message::ContactClose),
            ]
            .spacing(6.0),
        ]
        .width(460.0)
        .spacing(6.0),
    )
    .padding(16.0)
    .style(move |_| theme::surface(p.window_bg, 8.0));
    let card: El<'a> = container(card)
        .width(Length::Fill)
        .height(Length::Fill)
        .center(Length::Fill)
        .align_x(Alignment::Center)
        .into();
    Stack::with_children(vec![veil(Message::ContactClose, true), card]).into()
}

/// Клавиши поля ввода: Enter — отправить, Shift+Enter — новая строка, как в TD;
/// остальное — стандартные привязки. Своя функция заменяет их целиком: при `None`
/// буквы перестают вставляться.
fn composer_binding(press: text_editor::KeyPress) -> Option<text_editor::Binding<Message>> {
    if matches!(&press.key, keyboard::Key::Named(Named::Enter)) && !press.modifiers.shift() {
        Some(text_editor::Binding::Custom(Message::Send))
    } else {
        text_editor::Binding::from_key_press(press)
    }
}

/// Ошибка подключения или отправки — полосой под шапкой, «×» убирает.
fn banner<'a>(message: &'a str, p: Palette) -> El<'a> {
    container(
        row![
            text(message.to_owned())
                .size(13.0)
                .color(p.window_fg)
                .width(Length::Fill),
            icon_button(X, p, Message::BannerClose),
        ]
        .align_y(Alignment::Center),
    )
    .width(Length::Fill)
    .padding([0.0, 10.0])
    .style(move |_| theme::surface(p.accent_bg, 0.0))
    .into()
}

fn menu_item(label: &'static str, p: Palette, on_press: Message) -> El<'static> {
    button(container(text(label).size(13.0)).width(Length::Fill))
        .width(Length::Fill)
        .height(MENU_ITEM)
        .padding([0.0, 10.0])
        .style(theme::flat_button(p))
        .on_press(on_press)
        .into()
}

/// Узкая колонка иконок слева (в трёхколоночной раскладке).
fn rail(p: Palette) -> El<'static> {
    let (theme_icon, theme_color) = if p.night {
        (SUN, p.accent)
    } else {
        (MOON, p.window_fg)
    };
    let theme_button: El<'static> = button(icon(theme_icon, theme_color, 20.0))
        .width(40.0)
        .height(40.0)
        .style(theme::icon_button(p))
        .on_press(Message::ToggleTheme)
        .into();
    column![
        icon_button(MENU, p, Message::Todo),
        icon_button(SEARCH, p, Message::Todo),
        icon_button(USERS, p, Message::NewChat),
        icon_button(SETTINGS, p, Message::OpenSettings),
        space::vertical().height(Length::Fill),
        theme_button,
    ]
    .width(52.0)
    .padding([6.0, 6.0])
    .spacing(2.0)
    .align_x(Alignment::Center)
    .into()
}

// --- Список чатов ----------------------------------------------------------

fn list_column<'a>(app: &'a App, with_menu: bool, width: Length) -> El<'a> {
    let p = app.palette();
    let query = app.query.trim().to_lowercase();
    let matches = |c: &Chat| query.is_empty() || c.title.to_lowercase().contains(&query);
    // Незнакомцы, ждущие принятия, — отдельной секцией над остальными чатами.
    let requests: Vec<usize> = app
        .chats
        .iter()
        .enumerate()
        .filter(|(_, c)| c.request && matches(c))
        .map(|(i, _)| i)
        .collect();
    let mut rows: Vec<El<'a>> = Vec::new();
    if !requests.is_empty() {
        rows.push(requests_header(app, &requests, p));
        if app.requests_open {
            rows.extend(requests.iter().map(|&i| chat_row(app, i, &app.chats[i])));
        }
    }
    rows.extend(
        app.chats
            .iter()
            .enumerate()
            .filter(|(_, c)| !c.request && matches(c))
            .map(|(i, c)| chat_row(app, i, c)),
    );
    let list = scrollable(
        Column::with_children(rows)
            .width(Length::Fill)
            .padding([4.0, 0.0]),
    )
    .height(Length::Fill)
    .style(theme::scrollable_style(p));

    let mut c = column![list_header(p, with_menu), search_field(app), tabs(p)];
    // Строка «Поиск» — это и фильтр чатов, и поиск по всем сообщениям.
    if !app.query.trim().is_empty() {
        c = c.push(section_label("Сообщения", p));
        let rows: Vec<El<'a>> = app
            .global
            .iter()
            .map(|hit| {
                hit_row(
                    p,
                    &hit.conversation_title,
                    &hit.message,
                    Message::JumpTo(hit.clone()),
                )
            })
            .collect();
        c = c.push(
            container(scrollable(Column::with_children(rows).width(Length::Fill)))
                .max_height(280.0),
        );
    }
    let list: El<'a> = list.into();
    c.push(divider(p))
        .push(list)
        .width(width)
        .height(Length::Fill)
        .into()
}

/// Заголовок секции «Запросы»: сколько непрочитанного; клик сворачивает.
fn requests_header<'a>(app: &'a App, requests: &[usize], p: Palette) -> El<'a> {
    let unread: usize = requests.iter().map(|&i| app.chats[i].unread()).sum();
    let mut head = row![
        avatar(7, "Запросы", p, 40.0),
        text(if app.requests_open {
            "Запросы"
        } else {
            "Запросы (свёрнуто)"
        })
        .font(theme::SEMIBOLD)
        .size(13.0)
        .color(p.window_bold_fg)
        .width(Length::Fill),
    ]
    .align_y(Alignment::Center)
    .spacing(10.0);
    if unread > 0 {
        head = head.push(unread_badge(unread, false, p));
    }
    button(head)
        .width(Length::Fill)
        .height(48.0)
        .padding(pad(0.0, 16.0, 0.0, 10.0))
        .style(theme::flat_button(p))
        .on_press(Message::RequestsToggle)
        .into()
}

fn section_label(label: &'static str, p: Palette) -> El<'static> {
    container(
        text(label)
            .font(theme::SEMIBOLD)
            .size(13.0)
            .color(p.window_sub_fg),
    )
    .width(Length::Fill)
    .padding(pad(8.0, 16.0, 4.0, 16.0))
    .into()
}

/// Найденное сообщение: от кого и текст; клик — перейти к нему.
fn hit_row<'a>(p: Palette, title: &str, m: &Msg, on_press: Message) -> El<'a> {
    button(
        column![
            text(title.to_owned())
                .font(theme::SEMIBOLD)
                .size(13.0)
                .color(p.window_fg),
            text(preview_text(m)).size(13.0).color(p.window_sub_fg),
        ]
        .width(Length::Fill)
        .spacing(2.0),
    )
    .width(Length::Fill)
    .padding([6.0, 16.0])
    .style(theme::flat_button(p))
    .on_press(on_press)
    .into()
}

fn list_header(p: Palette, with_menu: bool) -> El<'static> {
    let left: El<'static> = if with_menu {
        icon_button(SETTINGS, p, Message::OpenSettings)
    } else {
        space::horizontal().width(10.0).into()
    };
    row![
        left,
        text("Чаты")
            .font(theme::SEMIBOLD)
            .size(15.0)
            .color(p.window_bold_fg),
        space::horizontal().width(Length::Fill),
        icon_button(USERS, p, Message::GroupNew),
        icon_button(PENCIL, p, Message::NewChat),
    ]
    .height(52.0)
    .padding([0.0, if with_menu { 6.0 } else { 16.0 }])
    .align_y(Alignment::Center)
    .into()
}

fn search_field(app: &App) -> El<'_> {
    let p = app.palette();
    let field = text_input("Поиск", &app.query)
        .on_input(Message::Search)
        .size(13.0)
        .padding(pad(8.0, 34.0, 8.0, 34.0))
        .style(move |_, _| iced::widget::text_input::Style {
            background: p.window_bg_over.into(),
            border: Border::default().rounded(18.0),
            icon: p.window_sub_fg,
            placeholder: p.window_sub_fg,
            value: p.window_fg,
            selection: p.accent_bg.scale_alpha(0.4),
        });
    let lens: El<'static> = container(icon(SEARCH, p.window_sub_fg, 18.0))
        .padding(13.0)
        .into();
    container(stack![field, lens])
        .width(Length::Fill)
        .padding([6.0, 12.0])
        .into()
}

fn tabs(p: Palette) -> El<'static> {
    fn tab(label: &'static str, active: bool, p: Palette) -> El<'static> {
        let underline = container(space::vertical().height(2.0))
            .width(Length::Fill)
            .style(move |_| {
                if active {
                    theme::surface(p.accent, 0.0)
                } else {
                    theme::transparent()
                }
            });
        column![
            text(label)
                .font(if active {
                    theme::SEMIBOLD
                } else {
                    theme::REGULAR
                })
                .size(13.0)
                .color(if active { p.accent } else { p.window_sub_fg }),
            underline,
        ]
        .spacing(5.0)
        .into()
    }
    row![
        tab("Все", true, p),
        tab("Личные", false, p),
        tab("Группы", false, p)
    ]
    .spacing(20.0)
    .padding(pad(8.0, 16.0, 0.0, 16.0))
    .into()
}

fn divider(p: Palette) -> El<'static> {
    container(space::vertical().height(1.0))
        .width(Length::Fill)
        .style(move |_| theme::surface(p.window_bg_over, 0.0))
        .into()
}

/// Строка списка: аватар, имя и время, превью, иконки mute/pin, бейдж непрочитанных.
/// Компактная кнопка в строке списка («Принять» у запроса).
fn row_button(s: &'static str, p: Palette, color: Color, on_press: Message) -> El<'static> {
    button(text(s).size(12.0).color(color))
        .padding([4.0, 8.0])
        .style(theme::flat_button(p))
        .on_press(on_press)
        .into()
}

fn chat_row<'a>(app: &'a App, i: usize, chat: &'a Chat) -> El<'a> {
    let p = app.palette();
    let selected = app.selected == i;
    let unread = chat.unread();
    let last = chat.messages.last();
    let on = |c: Color| if selected { p.on_accent } else { c };
    let name_color = if selected || unread > 0 {
        on(p.window_fg)
    } else {
        on(p.window_bold_fg)
    };
    let time_color = if selected {
        p.on_accent
    } else if unread > 0 && !chat.muted {
        p.accent
    } else {
        on(p.row_date)
    };
    let preview_color = if app.typing_now(chat.id) {
        p.accent
    } else if chat.draft.is_some() {
        on(p.draft_fg)
    } else {
        on(p.window_sub_fg)
    };

    let mut title_row = row![
        text(chat.title.as_str())
            .font(theme::SEMIBOLD)
            .size(13.0)
            .color(name_color)
            .width(Length::Fill),
    ]
    .align_y(Alignment::Center)
    .spacing(6.0);
    if let Some(m) = last.filter(|m| m.out()) {
        title_row = title_row.push(tick_icon(m.display_state(), on(p.sent_icon), 15.0));
    }
    if let Some(m) = last {
        title_row = title_row.push(text(demo::hhmm(m.at)).size(12.0).color(time_color));
    }

    // У запроса вместо превью — действия, как в TD при наведении.
    let mut preview_row = row![
        text(if chat.request {
            String::new()
        } else if app.typing_now(chat.id) {
            "печатает…".to_owned()
        } else {
            chat.preview()
        })
        .size(13.0)
        .color(preview_color)
        .width(Length::Fill)
    ]
    .align_y(Alignment::Center)
    .spacing(6.0);
    if chat.muted {
        preview_row = preview_row.push(icon(BELL_OFF, on(p.window_sub_fg), 16.0));
    }
    if chat.pinned {
        preview_row = preview_row.push(icon(PIN, on(p.window_sub_fg), 16.0));
    }
    if unread > 0 && !chat.request {
        preview_row = preview_row.push(unread_badge(unread, chat.muted, p));
    }
    if chat.request {
        // Как в TD: действия прямо в строке, не открывая чат (счётчик — у секции).
        preview_row = preview_row
            .push(row_button(
                "Принять",
                p,
                p.link_fg,
                Message::RequestAccept(chat.id),
            ))
            .push(row_button(
                "Заблокировать",
                p,
                p.draft_fg,
                Message::ChatBlock(chat.id, true),
            ));
    }

    let content = row![
        avatar(chat.id as u32, &chat.title, p, 40.0),
        column![title_row, preview_row]
            .width(Length::Fill)
            .spacing(3.0),
    ]
    .width(Length::Fill)
    .align_y(Alignment::Center)
    .spacing(10.0);

    let row: El<'a> = button(content)
        .width(Length::Fill)
        .height(62.0)
        .style(move |_, status| {
            let background = match status {
                button::Status::Pressed => Some(p.window_bg_ripple),
                button::Status::Hovered if !selected => Some(p.row_over),
                _ if selected => Some(p.row_active),
                _ => None,
            };
            button::Style {
                background: background.map(Background::Color),
                text_color: p.window_fg,
                border: Border::default(),
                shadow: Shadow::default(),
                snap: false,
            }
        })
        .on_press(Message::SelectChat(i))
        .into();
    // Правый клик — меню чата; левый проходит кнопке под слоем.
    mouse_area(row)
        .on_right_press(Message::ChatMenu(chat.id))
        .into()
}

/// Круг с инициалами; у «Избранного» — закладка, как в TD.
fn avatar(key: u32, title: &str, p: Palette, size: f32) -> El<'static> {
    let saved = key == nodus_core::SAVED_ID as u32;
    let background = if saved {
        p.accent_bg
    } else {
        p.avatar_color(key)
    };
    let inner: El<'static> = if saved {
        icon(BOOKMARK, p.on_accent, size * 0.5)
    } else {
        text(initials(title))
            .font(theme::SEMIBOLD)
            .size((size * 0.4).max(13.0))
            .color(p.on_accent)
            .into()
    };
    container(inner)
        .width(size)
        .height(size)
        .align_x(Alignment::Center)
        .align_y(Vertical::Center)
        .style(move |_| theme::surface(background, size / 2.0))
        .into()
}

fn initials(title: &str) -> String {
    title
        .split_whitespace()
        .take(2)
        .filter_map(|w| w.chars().next())
        .collect::<String>()
        .to_uppercase()
}

fn unread_badge(n: usize, muted: bool, p: Palette) -> El<'static> {
    let background = if muted { p.row_text } else { p.unread_bg };
    container(
        text(n.to_string())
            .font(theme::BOLD)
            .size(12.0)
            .color(p.unread_fg),
    )
    .height(19.0)
    .padding([0.0, 5.0])
    .align_x(Alignment::Center)
    .align_y(Vertical::Center)
    .style(move |_| theme::surface(background, 9.5))
    .into()
}

fn tick_icon(state: MsgState, color: Color, size: f32) -> El<'static> {
    let glyph = match state {
        MsgState::Sending => CLOCK,
        MsgState::Failed => X,
        MsgState::Sent | MsgState::Stored => CHECK,
        MsgState::Delivered | MsgState::Read => CHECK_CHECK,
    };
    icon(glyph, color, size)
}

// --- Чат -------------------------------------------------------------------

fn chat_column<'a>(app: &'a App, narrow: bool) -> El<'a> {
    let p = app.palette();
    let mut c = column![].width(Length::Fill).height(Length::Fill);
    c = c.push(chat_header(app, narrow)).push(divider(p));
    if let Some(call) = &app.call {
        c = c.push(call_bar(call, p)).push(divider(p));
    }
    if let Some(text) = &app.banner {
        c = c.push(banner(text, p)).push(divider(p));
    }
    if app.chats[app.selected].request {
        c = c.push(request_bar(app, p)).push(divider(p));
    }
    if let Some(s) = &app.find {
        c = c.push(find_bar(app, s)).push(divider(p));
    }
    if let Some(bar) = pinned_bar(app) {
        c = c.push(bar).push(divider(p));
    }
    c = c
        .push(messages_area(app))
        .push(divider(p))
        .push(composer(app));
    c.into()
}

fn chat_header<'a>(app: &'a App, narrow: bool) -> El<'a> {
    let p = app.palette();
    let chat = &app.chats[app.selected];
    let online = chat.status == "в сети";
    let typing = app.typing_now(chat.id);
    let status_color = if online || typing {
        p.accent
    } else {
        p.window_sub_fg
    };
    let status = if typing {
        "печатает…".to_owned()
    } else {
        chat.status.clone()
    };
    // Личный чат из базы: в статусе — откуда известны ключи собеседника.
    let trust = chat
        .trust
        .filter(|_| chat.core && !chat.group && chat.id != SAVED_ID);
    let trust_color = if trust == Some(Trust::FirstKey) {
        p.window_sub_fg
    } else {
        p.accent
    };
    let status_row: Option<El<'a>> =
        (online || !chat.status.is_empty() || trust.is_some()).then(|| -> El<'a> {
            let mut status = row![text(status).size(13.0).color(status_color)]
                .spacing(6.0)
                .align_y(Alignment::Center);
            if let Some(trust) = trust {
                status = status.push(text("·").size(13.0).color(p.window_sub_fg));
                status = status.push(text(trust.label()).size(13.0).color(trust_color));
            }
            if online {
                status = status.push(dot(status_color));
            }
            status.into()
        });

    let left: El<'static> = if narrow {
        icon_button(ARROW_LEFT, p, Message::Back)
    } else {
        space::horizontal().width(10.0).into()
    };
    let mut name = column![
        text(chat.title.as_str())
            .font(theme::SEMIBOLD)
            .size(14.0)
            .color(p.window_bold_fg)
    ]
    .width(Length::Fill)
    .spacing(1.0);
    if let Some(status_row) = status_row {
        name = name.push(status_row);
    }

    let contact = chat.core && !chat.group && chat.id != SAVED_ID;
    let who: El<'a> = row![avatar(chat.id as u32, &chat.title, p, 40.0), name]
        .spacing(10.0)
        .align_y(Alignment::Center)
        .into();
    let who: El<'a> = if contact {
        button(who)
            .style(theme::flat_button(p))
            .on_press(Message::OpenContact)
            .into()
    } else {
        container(who).padding([0.0, 4.0]).into()
    };
    row![
        left,
        who,
        // Звонок 1:1 (M8) — только в личном защищённом чате.
        if contact {
            icon_button(PHONE, p, Message::Call)
        } else {
            text("").size(13.0).into()
        },
        icon_button(SEARCH, p, Message::FindToggle),
        icon_button(ELLIPSIS, p, Message::OpenContact),
    ]
    .height(52.0)
    .padding(pad(0.0, 10.0, 0.0, if narrow { 6.0 } else { 10.0 }))
    .align_y(Alignment::Center)
    .spacing(10.0)
    .into()
}

fn dot(color: Color) -> El<'static> {
    container(space::horizontal().width(7.0).height(7.0))
        .style(move |_| theme::surface(color, 3.5))
        .into()
}

/// Полоса звонка (M8): входящий — «Принять»/«Отклонить», исходящий — таймер и
/// «Завершить», разговор — таймер, микрофон, «Завершить».
fn call_bar(call: &CallUi, p: Palette) -> El<'static> {
    let elapsed = voice::clock(call.since.elapsed().as_millis() as u32);
    let title = match call.state {
        CallState::Dialing => "Соединение…",
        CallState::Ringing => "Входящий звонок",
        CallState::Outgoing => "Звонок…",
        CallState::Active => "Разговор",
        CallState::Ended => "",
    };
    let label: El<'static> = row![
        icon(PHONE, p.window_bold_fg, 18.0),
        text(title)
            .font(theme::SEMIBOLD)
            .size(13.0)
            .color(p.window_bold_fg),
        text(elapsed).size(13.0).color(p.window_bold_fg),
    ]
    .spacing(8.0)
    .align_y(Alignment::Center)
    .into();
    let action = |label: &'static str, msg| {
        button(text(label).size(13.0).color(p.window_bold_fg))
            .padding([6.0, 10.0])
            .style(move |_, _| button::Style {
                text_color: p.window_bold_fg,
                background: Some(Background::Color(p.accent.scale_alpha(0.25))),
                border: Border::default().rounded(8.0),
                shadow: Shadow::default(),
                snap: false,
            })
            .on_press(msg)
    };
    let buttons: El<'static> = match call.state {
        CallState::Ringing => row![
            action("Принять", Message::CallAccept),
            action("Отклонить", Message::CallHangup),
        ]
        .spacing(6.0)
        .into(),
        CallState::Active => row![
            action(
                if call.muted {
                    "Вкл. микрофон"
                } else {
                    "Выкл. микрофон"
                },
                Message::CallToggleMute,
            ),
            action(
                if call.camera.is_some() {
                    "Выкл. камеру"
                } else {
                    "Вкл. камеру"
                },
                Message::CallCamera,
            ),
            action("Завершить", Message::CallHangup),
        ]
        .spacing(6.0)
        .into(),
        _ => action("Завершить", Message::CallHangup).into(),
    };
    // Видео собеседника — над полосой звонка, 160 px по ширине.
    let video: El<'static> = match &call.video {
        Some(handle) => container(iced::widget::image(handle).width(Length::Fixed(160.0)))
            .padding(pad(8.0, 12.0, 0.0, 14.0))
            .into(),
        None => space::vertical().height(0.0).into(),
    };
    container(column![
        video,
        row![label, space::horizontal(), buttons].align_y(Alignment::Center)
    ])
    .padding(pad(8.0, 12.0, 8.0, 0.0))
    .width(Length::Fill)
    .style(move |_| theme::surface(p.accent_bg, 0.0))
    .into()
}

/// Полоса закреплённого сообщения под шапкой: клик — перейти, «×» — открепить.
fn pinned_bar<'a>(app: &'a App) -> Option<El<'a>> {
    let chat = &app.chats[app.selected];
    let m = chat
        .pinned_message_id
        .and_then(|id| chat.messages.iter().rev().find(|x| x.id == id))?;
    let p = app.palette();
    let label: El<'a> = row![icon(PIN, p.accent, 16.0), text(preview_text(m)).size(13.0)]
        .spacing(8.0)
        .align_y(Alignment::Center)
        .into();
    let jump = Message::JumpTo(SearchHit {
        conversation_title: chat.title.clone(),
        message: m.clone(),
    });
    Some(
        row![
            button(label)
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(pad(4.0, 6.0, 4.0, 12.0))
                .style(theme::flat_button(p))
                .on_press(jump),
            icon_button(X, p, Message::Pin(m.clone(), false)),
        ]
        .height(36.0)
        .padding(pad(0.0, 6.0, 0.0, 4.0))
        .align_y(Alignment::Center)
        .into(),
    )
}

/// Поиск в открытом чате: строка ввода и найденное под ней.
fn find_bar<'a>(app: &'a App, s: &'a Search) -> El<'a> {
    let p = app.palette();
    let field = text_input("Поиск в чате", &s.query)
        .id(FIND.clone())
        .on_input(Message::FindInput)
        .size(13.0)
        .padding(pad(8.0, 34.0, 8.0, 34.0))
        .style(move |_, _| iced::widget::text_input::Style {
            background: p.window_bg_over.into(),
            border: Border::default().rounded(18.0),
            icon: p.window_sub_fg,
            placeholder: p.window_sub_fg,
            value: p.window_fg,
            selection: p.accent_bg.scale_alpha(0.4),
        });
    let lens: El<'static> = container(icon(SEARCH, p.window_sub_fg, 18.0))
        .padding(13.0)
        .into();
    let mut c = column![
        row![
            container(stack![field, lens])
                .width(Length::Fill)
                .padding(pad(6.0, 4.0, 6.0, 12.0)),
            icon_button(X, p, Message::FindClose),
        ]
        .align_y(Alignment::Center),
    ]
    .width(Length::Fill);
    let asked = !s.query.trim().is_empty();
    if asked && s.hits.is_empty() {
        c = c.push(
            container(text("Ничего не найдено").size(13.0).color(p.window_sub_fg))
                .padding(pad(6.0, 16.0, 8.0, 16.0)),
        );
    } else if !s.hits.is_empty() {
        let rows: Vec<El<'a>> = s
            .hits
            .iter()
            .map(|hit| {
                hit_row(
                    p,
                    &chat_name(app, hit),
                    &hit.message,
                    Message::JumpTo(hit.clone()),
                )
            })
            .collect();
        c = c.push(
            container(scrollable(Column::with_children(rows).width(Length::Fill)))
                .max_height(240.0),
        );
    }
    c.into()
}

/// В личном чате и «Избранном» найденное подписываем отправителем, в группе — чатом.
fn chat_name(app: &App, hit: &SearchHit) -> String {
    let group = app
        .chats
        .iter()
        .find(|c| c.id == hit.message.conversation_id)
        .is_some_and(|c| c.group);
    if group {
        hit.conversation_title.clone()
    } else if hit.message.out() {
        "Вы".to_owned()
    } else {
        hit.message.sender.clone()
    }
}

fn messages_area<'a>(app: &'a App) -> El<'a> {
    let p = app.palette();
    let list = message_list(app);
    if app.at_bottom && app.pending.is_empty() {
        return list;
    }
    let unread = app.pending.len();
    let mut label = row![icon(ARROW_DOWN, p.link_fg, 18.0)]
        .align_y(Alignment::Center)
        .spacing(2.0);
    if unread > 0 {
        label = label.push(
            text(unread.to_string())
                .font(theme::BOLD)
                .size(13.0)
                .color(p.link_fg),
        );
    }
    let down = button(label)
        .padding([8.0, 10.0])
        .style(move |_, status| button::Style {
            background: Some(Background::Color(if status == button::Status::Hovered {
                p.window_bg_over
            } else {
                p.window_bg
            })),
            text_color: p.window_fg,
            border: Border::default().rounded(18.0),
            shadow: Shadow {
                color: Color {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.25,
                },
                offset: Vector::new(0.0, 1.0),
                blur_radius: 4.0,
            },
            snap: false,
        })
        .on_press(Message::ScrollToEnd);
    let floating = container(down)
        .width(Length::Fill)
        .align_x(Alignment::Center)
        .align_y(Vertical::Bottom)
        .padding(pad(0.0, 0.0, 16.0, 0.0));
    stack![list, floating].into()
}

/// Список сообщений с якорем снизу: новые сообщения прилипают к низу,
/// подгрузка старых в начало не дёргает вид (план, 5.10, риск R‑3).
fn message_list<'a>(app: &'a App) -> El<'a> {
    let p = app.palette();
    let chat = &app.chats[app.selected];
    let msgs = &chat.messages;
    let mut list = column![]
        .width(Length::Fill)
        .padding(pad(8.0, 0.0, 8.0, 0.0));
    if msgs.is_empty() {
        list = list.push(
            container(empty_hint(chat, p))
                .width(Length::Fill)
                .padding(pad(40.0, 24.0, 0.0, 24.0)),
        );
    }
    // Альбом (M5): подряд идущие картинки без подписи от одного отправителя
    // (до десяти, разница не больше 5 минут) — одной сеткой.
    let albumable = |m: &Msg| {
        !m.service
            && m.text.trim().is_empty()
            && m.attachment
                .as_ref()
                .is_some_and(|a| a.kind == FileKind::Image)
            && app
                .thumbs
                .get(&m.id)
                .is_some_and(|t| matches!(t, Thumb::Image(_)))
    };
    let mut albums: std::collections::HashMap<i64, (usize, Vec<(i64, ThumbKey)>)> =
        std::collections::HashMap::new();
    let mut i = 0;
    while i < msgs.len() {
        if !albumable(&msgs[i]) {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < msgs.len()
            && j - i < 10
            && albumable(&msgs[j])
            && msgs[j].out() == msgs[i].out()
            && msgs[j].sender == msgs[i].sender
            && msgs[j].at - msgs[j - 1].at < 5 * 60_000
        {
            j += 1;
        }
        if j - i >= 2 {
            let items: Vec<(i64, ThumbKey)> = msgs[i..j]
                .iter()
                .filter_map(|m| {
                    app.thumbs.get(&m.id).and_then(|t| match t {
                        Thumb::Image(h) => Some((m.id, ThumbKey(h.clone()))),
                        _ => None,
                    })
                })
                .collect();
            for (k, m) in msgs[i..j].iter().enumerate() {
                albums.insert(m.id, (k, items.clone()));
            }
        }
        i = j;
    }
    for (i, m) in msgs.iter().enumerate() {
        let prev = i.checked_sub(1).and_then(|i| msgs.get(i));
        let next = msgs.get(i + 1);
        if prev.is_none_or(|x| demo::day(x.at) != demo::day(m.at)) {
            list = list.push(date_pill(p, &demo::date_label(m.at)));
        }
        if m.service {
            list = list.push(pill(
                p,
                &m.text.replace("**", ""),
                13.0,
                pad(4.0, 0.0, 6.0, 0.0),
            ));
            continue;
        }
        let highlight = app.highlight == Some(m.id);
        let select = app.selection.and_then(|s| s.range_in(msgs, m.id));
        let row = lazy(
            RowKey {
                m: m.clone(),
                night: p.night,
                group: chat.group,
                first: !prev.is_some_and(|x| groups_with(x, m)),
                last: !next.is_some_and(|x| groups_with(m, x)),
                highlight,
                select,
                drag: app.drag,
                selecting: app.selecting.is_some(),
                selected: app
                    .selecting
                    .as_ref()
                    .is_some_and(|ids| ids.contains(&m.id)),
                thumb: app.thumbs.get(&m.id).and_then(|t| match t {
                    Thumb::Image(handle) => Some(ThumbKey(handle.clone())),
                    _ => None,
                }),
                album: albums.get(&m.id).cloned(),
                voice: app
                    .playing
                    .as_ref()
                    .filter(|p| p.id == m.id)
                    .map(|p| (p.handle.position_ms(), p.handle.paused())),
                reply: m
                    .reply_to
                    .and_then(|id| msgs.iter().rev().find(|x| x.id == id))
                    .map(|q| {
                        (
                            q.id,
                            if q.out() {
                                "Вы".to_owned()
                            } else {
                                q.sender.clone()
                            },
                            preview_text(q),
                        )
                    }),
            },
            message_row,
        );
        // `msg-<id>` — цель перехода из поиска. Ширина — на всю колонку: иначе
        // распорка перед своей бабблой схлопывается и всё прижимается влево.
        list = list.push(
            container(row)
                .width(Length::Fill)
                .id(Id::from(format!("msg-{}", m.id))),
        );
    }
    scrollable(
        container(list)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_y(Vertical::Bottom),
    )
    .id(MESSAGES.clone())
    .height(Length::Fill)
    .anchor_bottom()
    .on_scroll(Message::Scrolled)
    .style(theme::scrollable_style(p))
    .into()
}

/// Всё, что нужно перерисовать строку; `lazy` пересобирает её только при изменении ключа.
#[derive(Hash)]
struct RowKey {
    m: Msg,
    night: bool,
    group: bool,
    first: bool,
    last: bool,
    /// Подсветка сообщения, к которому перешли из поиска.
    highlight: bool,
    /// Выделенный мышью фрагмент текста `(начало, конец)` в символах.
    select: Option<(usize, usize)>,
    /// Якорь идущего протаскивания: строка перестраивается, когда оно началось или кончилось.
    drag: Option<(i64, usize)>,
    /// Режим мультивыбора и отмечено ли это сообщение.
    selecting: bool,
    selected: bool,
    /// (id, имя, цитата) отвеченного сообщения — клик по цитате переходит к нему.
    reply: Option<(i64, String, String)>,
    /// Миниатюра картинки-вложения, когда готова.
    thumb: Option<ThumbKey>,
    /// Альбом: номер сообщения в нём и все картинки (`(id, миниатюра)`).
    album: Option<(usize, Vec<(i64, ThumbKey)>)>,
    /// Играет ли это голосовое: `(позиция мс, на паузе)`.
    voice: Option<(u32, bool)>,
}

/// Миниатюра для ключа строки: меняется — строка перерисовывается.
#[derive(Clone)]
struct ThumbKey(iced::widget::image::Handle);

impl std::hash::Hash for ThumbKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.id().hash(state);
    }
}

fn message_row(row: &RowKey) -> El<'static> {
    let m = row.m.clone();
    let p = if row.night { theme::NIGHT } else { theme::DAY };
    let sender_key = demo::stable_hash(&m.sender);
    // Остальные картинки альбома рисует его первая строка — тут пусто.
    if row.album.as_ref().is_some_and(|(k, _)| *k > 0) {
        return space::Space::new().width(Length::Fill).height(0.0).into();
    }

    let mut bubble_col = column![].spacing(2.0);
    if !m.out() && row.group && row.first {
        bubble_col = bubble_col.push(
            text(m.sender.clone())
                .font(theme::SEMIBOLD)
                .size(13.0)
                .color(p.avatar_color(sender_key)),
        );
    }
    if !m.reactions.is_empty() {
        bubble_col = bubble_col.push(reactions_row(&m, p));
    }
    bubble_col = bubble_col.push(match &row.album {
        Some((_, items)) => album_bubble(&m, items, row.highlight, p),
        None => bubble(
            &m,
            p,
            row.first,
            row.last,
            row.highlight,
            row.select,
            row.drag,
            row.selecting,
            row.reply.clone(),
            row.thumb.as_ref().map(|t| t.0.clone()),
            row.voice,
        ),
    });

    let mut line = row![]
        .width(Length::Fill)
        .spacing(8.0)
        .align_y(Vertical::Bottom)
        .padding(pad(if row.first { 6.0 } else { 1.0 }, 16.0, 0.0, 16.0));
    // Мультивыбор, как в TD: чекбокс слева у каждого сообщения.
    if row.selecting {
        line = line.push(
            checkbox(row.selected)
                .size(20.0)
                .style(move |_, s| check_style(s, p))
                .on_toggle(move |_| Message::ToggleSelect(m.id)),
        );
    }
    // Своё — справа, как в TD; в «Избранном» — слева, как заметки себе.
    let mine = m.out() && m.conversation_id != nodus_core::SAVED_ID;
    if mine {
        line = line
            .push(space::horizontal().width(Length::Fill))
            .push(bubble_col);
    } else if row.group {
        let slot: El<'static> = if row.last {
            avatar(sender_key, &m.sender, p, 33.0)
        } else {
            space::horizontal().width(33.0).height(33.0).into()
        };
        line = line.push(slot).push(bubble_col);
    } else {
        line = line.push(bubble_col);
    }
    // Правый клик (на трекпаде — Ctrl+клик или клик двумя пальцами) — меню сообщения;
    // клик по «не отправлено» — послать ещё раз.
    let area = mouse_area(line).on_right_press(Message::OpenMenu(m.id));
    if row.selecting {
        area.on_press(Message::ToggleSelect(m.id)).into()
    } else if m.out() && m.display_state() == MsgState::Failed {
        area.on_press(Message::Retry(m.id)).into()
    } else {
        area.into()
    }
}

/// Что писать в цитате ответа и превью: текст или «Файл»/«Фото».
pub(crate) fn preview_text(m: &Msg) -> String {
    match &m.attachment {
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
    }
}

/// Подсказка в пустом чате — как в TD для «Избранного».
fn empty_hint(chat: &Chat, p: Palette) -> El<'static> {
    let hint = if chat.id == nodus_core::SAVED_ID {
        "Это чат с самим собой: заметки, ссылки и файлы, которые хочется сохранить под рукой."
    } else {
        "Сообщений нет."
    };
    text(hint).size(13.0).color(p.window_sub_fg).into()
}

// Миниатюра и голосовое — состояние вложений строки; дальше не разложить.
#[allow(clippy::too_many_arguments)]
fn bubble(
    m: &Msg,
    p: Palette,
    first: bool,
    last: bool,
    highlight: bool,
    select: Option<(usize, usize)>,
    drag: Option<(i64, usize)>,
    selecting: bool,
    reply: Option<(i64, String, String)>,
    thumb: Option<iced::widget::image::Handle>,
    voice: Option<(u32, bool)>,
) -> El<'static> {
    // «Не отправлено» — как в TD: баббл тревожного цвета, крест вместо галочек.
    let failed = m.out() && m.display_state() == MsgState::Failed;
    let (background, shadow) = if failed {
        (p.draft_fg.scale_alpha(0.12), p.msg_out_shadow)
    } else if m.out() {
        (p.msg_out_bg, p.msg_out_shadow)
    } else {
        (p.msg_in_bg, p.msg_in_shadow)
    };
    // У первого и последнего сообщения блока «свой» уголок меньше — как в TD.
    let mut border = Border::default().rounded(12.0);
    if highlight {
        border.color = p.accent;
        border.width = 1.0;
    }
    // одиночное сообщение блока остаётся полностью скруглённым
    if first && !last {
        if m.out() {
            border.radius.top_right = 4.0;
        } else {
            border.radius.top_left = 4.0;
        }
    }
    if last && !first {
        if m.out() {
            border.radius.bottom_right = 4.0;
        } else {
            border.radius.bottom_left = 4.0;
        }
    }
    let date_color = if m.out() {
        p.msg_out_date
    } else {
        p.msg_in_date
    };

    let mut content = column![].spacing(3.0);
    if let Some((id, name, quote)) = &reply {
        let bar = if m.out() { p.reply_out } else { p.reply_in };
        let jump = Message::JumpToMessage(*id);
        let name = name.clone();
        let quote = quote.clone();
        content = content.push(
            button(
                row![
                    container(space::horizontal().width(2.0).height(36.0))
                        .style(move |_| theme::surface(bar, 2.0)),
                    column![
                        text(name).font(theme::SEMIBOLD).size(13.0).color(bar),
                        text(quote).size(13.0).color(p.window_sub_fg),
                    ]
                    .spacing(1.0),
                ]
                .spacing(10.0)
                .align_y(Alignment::Center),
            )
            .padding(0)
            .style(theme::flat_button(p))
            .on_press(jump),
        );
    }
    if let Some(from) = &m.forwarded_from {
        content = content.push(
            text(format!("Переслано от {from}"))
                .font(theme::SEMIBOLD)
                .size(13.0)
                .color(p.link_fg),
        );
    }
    if m.attachment.is_some() {
        content = content.push(attachment(m, thumb, voice, p));
    }
    content = content.push(
        row![
            // максимум оставляет место часам и галочкам справа снизу
            container(formatted(m, p, select, drag, selecting)).max_width(340.0),
            time_block(m, date_color, p)
        ]
        .spacing(6.0)
        .align_y(Vertical::Bottom),
    );
    container(content)
        .padding([8.0, 11.0])
        .max_width(460.0)
        .style(move |_| theme::bubble(background, shadow, border))
        .into()
}

/// Альбом: сетка картинок по две в ряд (клик — просмотрщик), часы первой.
fn album_bubble(m: &Msg, items: &[(i64, ThumbKey)], highlight: bool, p: Palette) -> El<'static> {
    const CELL: f32 = 200.0;
    let mut lines: Vec<Vec<El<'static>>> = vec![Vec::new()];
    for (id, thumb) in items {
        if lines.last().expect("есть ряд").len() == 2 {
            lines.push(Vec::new());
        }
        lines.last_mut().expect("есть ряд").push(
            button(
                image(thumb.0.clone())
                    .content_fit(ContentFit::Cover)
                    .width(Length::Fixed(CELL))
                    .height(Length::Fixed(CELL)),
            )
            .padding(0.0)
            .style(theme::flat_button(p))
            .on_press(Message::FileOpen(*id))
            .into(),
        );
    }
    let mut grid = column![].spacing(3.0).max_width(CELL * 2.0 + 3.0);
    for line in lines {
        grid = grid.push(row(line).spacing(3.0));
    }
    let date_color = if m.out() {
        p.msg_out_date
    } else {
        p.msg_in_date
    };
    let content = column![grid, time_block(m, date_color, p)]
        .spacing(4.0)
        .align_x(Alignment::End);
    let (background, shadow) = if m.out() {
        (p.msg_out_bg, p.msg_out_shadow)
    } else {
        (p.msg_in_bg, p.msg_in_shadow)
    };
    let mut border = Border::default().rounded(12.0);
    if highlight {
        border.color = p.accent;
        border.width = 1.0;
    }
    container(content)
        .padding(pad(6.0, 6.0, 8.0, 6.0))
        .max_width(460.0)
        .style(move |_| theme::bubble(background, shadow, border))
        .into()
}

fn time_block(m: &Msg, color: Color, p: Palette) -> El<'static> {
    let mut r = row![].align_y(Alignment::Center).spacing(3.0);
    if m.edited {
        r = r.push(text("изменено").size(11.0).color(color));
    }
    r = r.push(text(demo::hhmm(m.at)).size(11.0).color(color));
    // В «Избранном» галочек нет — как в TD: некому доставлять.
    if m.out() && m.conversation_id != nodus_core::SAVED_ID {
        let state = m.display_state();
        let tick_color = match state {
            MsgState::Read => p.accent,
            MsgState::Failed => p.draft_fg,
            // Серая галочка — «передано на релей, ждёт получателя».
            MsgState::Stored => p.row_text,
            _ => p.out_icon,
        };
        r = r.push(tick_icon(state, tick_color, 15.0));
        // В группе — кто ещё не прочитал (все прочитали — галочки синеют).
        if let Some((n, total)) = m.read
            && n < total
        {
            r = r.push(text(format!("Прочитано {n}")).size(11.0).color(color));
        }
    }
    r.into()
}

/// Ширина карточки файла в баббле.
const CARD_WIDTH: f32 = 300.0;

/// Вложение в баббле: картинка — миниатюрой (клик — «Сохранить как…»), иначе
/// карточка файла: с прогрессом, пока качается, и «Повторить», если не вышло.
/// В чатах-заглушках файла нет — карточка только показывает имя и размер.
fn attachment(
    m: &Msg,
    thumb: Option<iced::widget::image::Handle>,
    voice: Option<(u32, bool)>,
    p: Palette,
) -> El<'static> {
    if m.attachment
        .as_ref()
        .is_some_and(|a| a.kind == FileKind::Voice)
    {
        return voice_bubble(m, voice, p);
    }
    if let (
        Some(Attachment {
            kind: FileKind::Image,
            ..
        }),
        Some(handle),
    ) = (&m.attachment, &thumb)
    {
        // Миниатюра до 640 px; на экране вдвое меньше — чётко на Retina.
        let Some((width, height)) = (match handle {
            iced::widget::image::Handle::Rgba { width, height, .. } => Some((*width, *height)),
            _ => None,
        }) else {
            return file_card(m, p);
        };
        let (w, h) = (width as f32 / 2.0, height as f32 / 2.0);
        return button(
            image(handle.clone())
                .content_fit(ContentFit::Contain)
                .width(Length::Fixed(w))
                .height(Length::Fixed(h)),
        )
        .padding(0.0)
        .style(theme::flat_button(p))
        .on_press(Message::FileOpen(m.id))
        .into();
    }
    file_card(m, p)
}

/// Голосовое сообщение (M7): играть/пауза, прогресс, длительность; пока файл
/// качается — прогресс загрузки, не получилось — «Повторить».
fn voice_bubble(m: &Msg, voice: Option<(u32, bool)>, p: Palette) -> El<'static> {
    let duration = m
        .attachment
        .as_ref()
        .and_then(|a| a.duration_ms)
        .unwrap_or(0);
    let secondary: El<'static> = match m.file {
        Some(FileState::Loading { got, total }) => text(format!(
            "Скачивается… {}%",
            (got * 100).checked_div(total).unwrap_or(100)
        ))
        .size(12.0)
        .color(p.window_sub_fg)
        .into(),
        Some(FileState::Failed) => button(text("Повторить").size(12.0).color(p.link_fg))
            .padding([2.0, 6.0])
            .style(theme::flat_button(p))
            .on_press(Message::FileRetry(m.id))
            .into(),
        _ => text("").size(12.0).into(),
    };
    let (playing, paused) = voice.map_or((false, false), |(_, paused)| (true, paused));
    let glyph = if playing && !paused { PAUSE } else { PLAY };
    let play = button(icon(glyph, p.window_bold_fg, 22.0))
        .width(44.0)
        .height(44.0)
        .style(theme::round_button(p))
        .on_press(Message::VoicePlay(m.id));
    let (pos, label) = voice.map_or((0.0, duration), |(pos, _)| (pos as f32, pos));
    let track: El<'static> = if playing {
        container(
            progress_bar(0.0..=duration.max(1) as f32, pos).style(move |_theme| {
                progress_bar::Style {
                    background: p.accent_bg.scale_alpha(0.35).into(),
                    bar: p.accent.into(),
                    border: Border::default().rounded(4.0),
                }
            }),
        )
        .width(220.0)
        .into()
    } else {
        container(space::Space::new().width(Length::Fill).height(6.0))
            .width(220.0)
            .style(move |_| theme::surface(p.accent_bg.scale_alpha(0.35), 4.0))
            .into()
    };
    let controls = column![
        track,
        text(if playing {
            voice::clock(label)
        } else {
            format!("Голосовое сообщение · {}", voice::clock(duration))
        })
        .size(12.0)
        .color(p.window_sub_fg),
    ]
    .spacing(6.0);
    row![play, controls, secondary]
        .spacing(10.0)
        .align_y(Alignment::Center)
        .into()
}

fn file_card(m: &Msg, p: Palette) -> El<'static> {
    let a = m.attachment.as_ref().expect("вложение есть");
    let glyph = match a.kind {
        FileKind::Doc => FILE,
        FileKind::Image => IMAGE,
        FileKind::Voice => MICROPHONE,
    };
    let tint = p.accent_bg.scale_alpha(0.18);
    // Вторая строка и действие: у заглушек и своих файлов — размер и «скачать».
    let (second, action): (El<'static>, El<'static>) = match m.file {
        Some(FileState::Loading { got, total }) => (
            text(format!(
                "Скачивается… {}%",
                (got * 100).checked_div(total).unwrap_or(100)
            ))
            .size(12.0)
            .color(p.window_sub_fg)
            .into(),
            icon(ARROW_DOWN, p.window_sub_fg, 18.0),
        ),
        Some(FileState::Failed) => (
            text("Не получилось получить файл")
                .size(12.0)
                .color(p.draft_fg)
                .into(),
            button(text("Повторить").size(12.0).color(p.link_fg))
                .padding([2.0, 6.0])
                .style(theme::flat_button(p))
                .on_press(Message::FileRetry(m.id))
                .into(),
        ),
        _ => (
            text(a.size.clone())
                .size(12.0)
                .color(p.window_sub_fg)
                .into(),
            m.file.map(|_| Message::FileSave(m.id)).map_or_else(
                || icon(ARROW_DOWN, p.link_fg, 18.0),
                |on_press| {
                    button(icon(ARROW_DOWN, p.link_fg, 18.0))
                        .style(theme::icon_button(p))
                        .on_press(on_press)
                        .into()
                },
            ),
        ),
    };
    row![
        container(icon(glyph, p.link_fg, 22.0))
            .width(44.0)
            .height(44.0)
            .align_x(Alignment::Center)
            .align_y(Vertical::Center)
            .style(move |_| theme::surface(tint, 22.0)),
        column![
            button(text(a.name.clone()).size(13.0).color(p.link_fg))
                .padding(0)
                .style(theme::flat_button(p))
                .on_press(Message::FileOpen(m.id)),
            second
        ]
        .spacing(1.0),
        space::horizontal().width(Length::Fill),
        action,
    ]
    // Фиксированная ширина: баббл сжимается под содержимое, и `Fill` внутри
    // него схлопывается в ноль.
    .width(Length::Fixed(CARD_WIDTH))
    .spacing(10.0)
    .align_y(Alignment::Center)
    .into()
}

fn date_pill(p: Palette, label: &str) -> El<'static> {
    pill(p, label, 12.0, pad(10.0, 0.0, 6.0, 0.0))
}

/// Дата или сервисная строка по центру на «пилюле».
fn pill(p: Palette, label: &str, size: f32, margins: Padding) -> El<'static> {
    let label = container(
        text(label.to_owned())
            .font(theme::SEMIBOLD)
            .size(size)
            .color(p.window_sub_fg),
    )
    .padding([3.0, 12.0])
    .style(move |_| theme::surface(p.window_bg_over, 12.0));
    container(label)
        .width(Length::Fill)
        .align_x(Alignment::Center)
        .padding(margins)
        .into()
}

/// Текст сообщения: ссылки синим, `**жирный**` — полужирным (план, 5.8).
/// Разметка текста, как в Telegram: `**жирный**`, `__курсив__`, `~~зачёркнуто~~`,
/// `` `код` `` (в нём разметка не действует), ссылки и `@упоминания`. Незакрытая
/// разметка действует до конца текста.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Mark {
    bold: bool,
    italic: bool,
    strike: bool,
    code: bool,
    link: bool,
    mention: bool,
}

pub(crate) fn markup(s: &str) -> Vec<(String, Mark)> {
    let mut out: Vec<(String, Mark)> = Vec::new();
    let mut buf = String::new();
    let mut m = Mark::default();
    fn flush(out: &mut Vec<(String, Mark)>, buf: &mut String, m: Mark) {
        if !buf.is_empty() {
            out.push((std::mem::take(buf), m));
        }
    }
    let mut i = 0;
    while i < s.len() {
        let rest = &s[i..];
        let c = rest.chars().next().expect("граница символа");
        let mark = if m.code {
            None
        } else {
            ["**", "__", "~~"].iter().find(|k| rest.starts_with(**k))
        };
        if let Some(k) = mark {
            flush(&mut out, &mut buf, m);
            match *k {
                "**" => m.bold = !m.bold,
                "__" => m.italic = !m.italic,
                _ => m.strike = !m.strike,
            }
            i += 2;
        } else if c == '`' {
            flush(&mut out, &mut buf, m);
            m.code = !m.code;
            i += 1;
        } else if !m.code
            && (rest.starts_with("http://")
                || rest.starts_with("https://")
                || rest.starts_with("nodus://"))
        {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            flush(&mut out, &mut buf, m);
            out.push((rest[..end].to_owned(), Mark { link: true, ..m }));
            i += end;
        } else if !m.code && c == '@' && (i == 0 || s[..i].ends_with(char::is_whitespace)) {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            flush(&mut out, &mut buf, m);
            out.push((rest[..end].to_owned(), Mark { mention: true, ..m }));
            i += end;
        } else {
            buf.push(c);
            i += c.len_utf8();
        }
    }
    flush(&mut out, &mut buf, m);
    out
}

fn formatted(
    m: &Msg,
    p: Palette,
    select: Option<(usize, usize)>,
    drag: Option<(i64, usize)>,
    selecting: bool,
) -> El<'static> {
    let s = &m.text;
    let mut spans: Vec<Span<'static, String>> = markup(s)
        .into_iter()
        .map(|(text, m)| {
            let font = match m {
                Mark { code: true, .. } => theme::MONO,
                Mark { bold: true, .. } => theme::SEMIBOLD,
                Mark { italic: true, .. } => theme::ITALIC,
                _ => theme::REGULAR,
            };
            let link = m.link.then(|| text.clone());
            let highlight = m.link || m.mention;
            let sp = span(text)
                .font(font)
                .color_maybe(highlight.then_some(p.link_fg))
                .underline(m.link)
                .link_maybe(link)
                .strikethrough(m.strike);
            if m.code {
                sp.background(Background::Color(p.window_bg.scale_alpha(0.35)))
                    .padding(pad(1.0, 4.0, 1.0, 4.0))
            } else {
                sp
            }
        })
        .collect();
    if spans.is_empty() {
        spans.push(span(String::new()));
    }
    let spans: Spans<'static> = spans;
    // В мультивыборе клик по строке отмечает сообщение — выделение текста ни к чему.
    if selecting {
        return rich_text(spans)
            .size(13.0)
            .color(p.window_fg)
            .on_link_click(Message::OpenLink)
            .into();
    }
    let hl = p.accent.scale_alpha(0.35);
    selectable::selectable(
        selectable::highlight(spans, select, hl),
        13.0,
        p.window_fg,
        m.id,
        drag,
    )
    .into()
}

// --- Композер --------------------------------------------------------------

/// Открыт чат из «Запросов»: незнакомец, пока его не приняли. Ответ тоже принимает.
fn request_bar<'a>(app: &'a App, p: Palette) -> El<'a> {
    let chat = &app.chats[app.selected];
    row![
        text(format!("{} не из ваших контактов", chat.title))
            .size(13.0)
            .color(p.window_sub_fg)
            .width(Length::Fill),
        sheet_button("Принять", p, Message::RequestAccept(chat.id)),
        sheet_button_colored(
            "Заблокировать",
            p,
            p.draft_fg,
            Message::ChatBlock(chat.id, true),
        ),
    ]
    .spacing(8.0)
    .align_y(Alignment::Center)
    .padding(pad(8.0, 12.0, 8.0, 16.0))
    .into()
}

/// Полоса над композером: на что отвечаем или что правим.
fn quote_bar<'a>(p: Palette, title: &'static str, m: &Msg, on_close: Message) -> El<'a> {
    let bar = if m.out() { p.reply_out } else { p.reply_in };
    row![
        container(space::horizontal().width(2.0).height(34.0))
            .style(move |_| theme::surface(bar, 2.0)),
        column![
            text(title).size(13.0).color(p.link_fg),
            text(preview_text(m)).size(12.0).color(p.window_sub_fg),
        ]
        .width(Length::Fill)
        .spacing(1.0),
        icon_button(X, p, on_close),
    ]
    .spacing(10.0)
    .align_y(Alignment::Center)
    .padding(pad(2.0, 8.0, 0.0, 14.0))
    .into()
}

fn composer<'a>(app: &'a App) -> El<'a> {
    let p = app.palette();
    if let Some(rec) = &app.recording {
        return recording_bar(rec.started, p);
    }
    if let Some(ids) = &app.selecting {
        return selection_bar(ids.len(), p);
    }
    let has_text = !app.editor.is_empty();
    let send_color = if has_text { p.link_fg } else { p.window_sub_fg };
    let chat = &app.chats[app.selected];
    let editing = app
        .editing
        .and_then(|id| chat.messages.iter().rev().find(|x| x.id == id));

    let mut bar = row![]
        .align_y(Vertical::Bottom)
        .spacing(4.0)
        .padding([8.0, 8.0]);
    bar = bar
        .push(icon_button(PAPERCLIP, p, Message::AttachPick))
        .push(icon_button(SMILE, p, Message::Todo))
        .push(
            text_editor(&app.editor)
                .id(EDITOR.clone())
                .placeholder(if editing.is_some() {
                    "Изменить сообщение"
                } else {
                    "Сообщение"
                })
                .font(theme::REGULAR)
                .size(13.0)
                .padding([9.0, 10.0])
                .min_height(38.0)
                .max_height(180.0)
                .key_binding(composer_binding)
                .on_action(Message::EditorAction)
                .style(move |_, _| text_editor::Style {
                    background: p.window_bg_over.into(),
                    border: Border::default().rounded(19.0),
                    placeholder: p.window_sub_fg,
                    value: p.window_fg,
                    selection: p.accent_bg.scale_alpha(0.35),
                }),
        )
        // Пустая строка — микрофон вместо отправки, как в TD (M7).
        .push(if has_text {
            button(icon(SEND, send_color, 22.0))
                .width(40.0)
                .height(40.0)
                .style(theme::icon_button(p))
                .on_press(Message::Send)
                .into()
        } else {
            icon_button(MICROPHONE, p, Message::VoiceRecord)
        });
    let mut c = column![].width(Length::Fill);
    let quoted = app
        .reply_to
        .and_then(|id| chat.messages.iter().rev().find(|x| x.id == id));
    if let Some((title, m)) = quoted
        .map(|m| ("Ответ на сообщение", m))
        .or(editing.map(|m| ("Изменение сообщения", m)))
    {
        c = c.push(quote_bar(p, title, m, Message::CancelComposer));
    }
    container(c.push(bar))
        .width(Length::Fill)
        .style(move |_| theme::surface(p.window_bg, 0.0))
        .into()
}

/// Идёт запись: красная точка, таймер, «Отменить», отправить.
fn recording_bar(started: Instant, p: Palette) -> El<'static> {
    let elapsed = voice::clock(started.elapsed().as_millis() as u32);
    let bar = row![
        container(space::Space::new().width(12.0).height(12.0))
            .style(move |_| theme::surface(p.draft_fg, 6.0)),
        text(elapsed)
            .font(theme::SEMIBOLD)
            .size(14.0)
            .color(p.window_fg),
        text("запись голосового").size(13.0).color(p.window_sub_fg),
        space::horizontal(),
        button(text("Отменить").size(13.0).color(p.window_sub_fg))
            .padding([8.0, 10.0])
            .style(theme::flat_button(p))
            .on_press(Message::VoiceCancel),
        button(icon(SEND, p.link_fg, 22.0))
            .width(40.0)
            .height(40.0)
            .style(theme::icon_button(p))
            .on_press(Message::VoiceRecord),
    ]
    .align_y(Alignment::Center)
    .spacing(8.0)
    .padding(pad(8.0, 8.0, 8.0, 16.0));
    container(bar)
        .width(Length::Fill)
        .style(move |_| theme::surface(p.window_bg, 0.0))
        .into()
}

// --- Мелочи ---------------------------------------------------------------

/// Отступы [сверху, справа, снизу, слева], как в CSS.
fn pad(top: f32, right: f32, bottom: f32, left: f32) -> Padding {
    Padding {
        top,
        right,
        bottom,
        left,
    }
}

fn icon(bytes: &'static [u8], color: Color, size: f32) -> El<'static> {
    svg(svg::Handle::from_memory(bytes))
        .style(move |_, _| svg::Style { color: Some(color) })
        .width(size)
        .height(size)
        .into()
}

fn icon_button(glyph: &'static [u8], p: Palette, on_press: Message) -> El<'static> {
    button(icon(glyph, p.window_fg, 20.0))
        .width(40.0)
        .height(40.0)
        .style(theme::icon_button(p))
        .on_press(on_press)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(
        key: keyboard::Key,
        code: keyboard::key::Code,
        modifiers: keyboard::Modifiers,
    ) -> text_editor::KeyPress {
        text_editor::KeyPress {
            key: key.clone(),
            modified_key: key,
            physical_key: keyboard::key::Physical::Code(code),
            modifiers,
            text: None,
            status: text_editor::Status::Focused { is_hovered: false },
        }
    }

    /// Enter отправляет, Shift+Enter — новая строка, буквы и Ctrl+A остаются
    /// стандартными (своя привязка заменяет их целиком — буквы могли пропасть).
    #[test]
    fn composer_key_binding() {
        let (none, shift, ctrl) = (
            keyboard::Modifiers::default(),
            keyboard::Modifiers::SHIFT,
            keyboard::Modifiers::COMMAND,
        );
        let enter = |m| {
            press(
                keyboard::Key::Named(Named::Enter),
                keyboard::key::Code::Enter,
                m,
            )
        };
        // Буква приходит вместе с текстом — иначе вставлять нечего.
        let letter = |c: &'static str, m| {
            let mut p = press(
                keyboard::Key::Character(c.into()),
                keyboard::key::Code::KeyA,
                m,
            );
            p.text = Some(c.into());
            p
        };
        assert!(matches!(
            composer_binding(enter(none)),
            Some(text_editor::Binding::Custom(Message::Send))
        ));
        assert!(matches!(
            composer_binding(enter(shift)),
            Some(text_editor::Binding::Enter)
        ));
        assert!(matches!(
            composer_binding(letter("ф", none)),
            Some(text_editor::Binding::Insert('ф'))
        ));
        assert!(matches!(
            composer_binding(letter("a", ctrl)),
            Some(text_editor::Binding::SelectAll)
        ));
    }

    /// Разметка: жирный, курсив, зачёркнутое, код (в нём разметка не действует),
    /// ссылка и упоминание — с пустым «хвостом» между ними.
    #[test]
    fn markup_splits_marks() {
        let m = |bold, italic, strike, code, link, mention| Mark {
            bold,
            italic,
            strike,
            code,
            link,
            mention,
        };
        let s = |t: &str| t.to_owned();
        assert_eq!(
            markup("**жирный** и __курсив__"),
            vec![
                (s("жирный"), m(true, false, false, false, false, false)),
                (s(" и "), Mark::default()),
                (s("курсив"), m(false, true, false, false, false, false)),
            ]
        );
        assert_eq!(
            markup("`**не жирный**` хвост"),
            vec![
                (
                    s("**не жирный**"),
                    m(false, false, false, true, false, false)
                ),
                (s(" хвост"), Mark::default()),
            ]
        );
        assert_eq!(
            markup("смотри https://x.y/z @ян и ~~старое~~"),
            vec![
                (s("смотри "), Mark::default()),
                (
                    s("https://x.y/z"),
                    m(false, false, false, false, true, false)
                ),
                (s(" "), Mark::default()),
                (s("@ян"), m(false, false, false, false, false, true)),
                (s(" и "), Mark::default()),
                (s("старое"), m(false, false, true, false, false, false)),
            ]
        );
        // Ссылка на сообщение — тоже ссылка: клик ведёт к сообщению, не в браузер.
        assert_eq!(
            markup("см nodus://msg#aa.bb.7 тут"),
            vec![
                (s("см "), Mark::default()),
                (
                    s("nodus://msg#aa.bb.7"),
                    m(false, false, false, false, true, false)
                ),
                (s(" тут"), Mark::default()),
            ]
        );
        assert_eq!(markup(""), Vec::new());
        assert_eq!(
            markup("@ян в начале"),
            vec![
                (s("@ян"), m(false, false, false, false, false, true)),
                (s(" в начале"), Mark::default()),
            ]
        );
    }
}
