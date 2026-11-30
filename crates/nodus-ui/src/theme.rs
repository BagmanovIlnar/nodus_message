//! Токены тем — значения из официальных тем Telegram Desktop
//! (`day-custom-base.tdesktop-theme`, `night.tdesktop-theme`), см. план, 5.3.
//! Суффикс из двух hex-цифр в оригинале — альфа.

use iced::widget::{button, container, scrollable};
use iced::{Background, Border, Color, Font, Shadow, Theme, Vector, font, theme};

pub const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color::from_rgb8(r, g, b)
}

pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
    Color::from_rgba8(r, g, b, a as f32 / 255.0)
}

/// Цвета одной темы. Все виджеты красятся только через эти поля.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub night: bool,
    pub window_bg: Color,
    pub window_bg_over: Color,
    pub window_bg_ripple: Color,
    pub window_fg: Color,
    pub window_bold_fg: Color,
    pub window_sub_fg: Color,
    pub accent: Color,
    pub accent_bg: Color,
    pub on_accent: Color,
    pub msg_in_bg: Color,
    pub msg_out_bg: Color,
    pub msg_in_date: Color,
    pub msg_out_date: Color,
    pub msg_in_shadow: Color,
    pub msg_out_shadow: Color,
    pub reply_in: Color,
    pub reply_out: Color,
    pub out_icon: Color,
    pub sent_icon: Color,
    pub row_active: Color,
    pub row_over: Color,
    pub unread_bg: Color,
    pub unread_fg: Color,
    pub row_text: Color,
    pub row_date: Color,
    pub draft_fg: Color,
    pub link_fg: Color,
    pub scrollbar: Color,
}

pub const DAY: Palette = Palette {
    night: false,
    window_bg: rgb(0xff, 0xff, 0xff),
    window_bg_over: rgb(0xf1, 0xf1, 0xf1),
    window_bg_ripple: rgb(0xe5, 0xe5, 0xe5),
    window_fg: rgb(0x00, 0x00, 0x00),
    window_bold_fg: rgb(0x22, 0x22, 0x22),
    window_sub_fg: rgb(0x99, 0x99, 0x99),
    accent: rgb(0x16, 0x8a, 0xcd),
    accent_bg: rgb(0x40, 0xa7, 0xe3),
    on_accent: rgb(0xff, 0xff, 0xff),
    msg_in_bg: rgb(0xff, 0xff, 0xff),
    msg_out_bg: rgb(0xef, 0xfd, 0xde),
    msg_in_date: rgb(0xa0, 0xac, 0xb6),
    msg_out_date: rgb(0x6f, 0xab, 0x69),
    msg_in_shadow: rgba(0x74, 0x8e, 0xa2, 0x29),
    msg_out_shadow: rgba(0x3a, 0xc3, 0x46, 0x1d),
    reply_in: rgb(0x37, 0xa1, 0xde),
    reply_out: rgb(0x64, 0xb0, 0x5c),
    out_icon: rgb(0x5a, 0xb5, 0x4e),
    sent_icon: rgb(0x5d, 0xc4, 0x52),
    row_active: rgb(0x41, 0x9f, 0xd9),
    row_over: rgb(0xf1, 0xf1, 0xf1),
    unread_bg: rgb(0x40, 0xa7, 0xe3),
    unread_fg: rgb(0xff, 0xff, 0xff),
    row_text: rgb(0x99, 0x99, 0x99),
    row_date: rgb(0x99, 0x99, 0x99),
    draft_fg: rgb(0xdd, 0x4b, 0x39),
    link_fg: rgb(0x16, 0x8a, 0xcd),
    scrollbar: rgba(0x51, 0x7c, 0x41, 0x7a),
};

pub const NIGHT: Palette = Palette {
    night: true,
    window_bg: rgb(0x17, 0x21, 0x2b),
    window_bg_over: rgb(0x23, 0x2e, 0x3c),
    window_bg_ripple: rgb(0x24, 0x30, 0x3d),
    window_fg: rgb(0xf5, 0xf5, 0xf5),
    window_bold_fg: rgb(0xe9, 0xe8, 0xe8),
    window_sub_fg: rgb(0x70, 0x84, 0x99),
    accent: rgb(0x6a, 0xb3, 0xf3),
    accent_bg: rgb(0x52, 0x88, 0xc1),
    on_accent: rgb(0xff, 0xff, 0xff),
    msg_in_bg: rgb(0x18, 0x25, 0x33),
    msg_out_bg: rgb(0x2b, 0x52, 0x78),
    msg_in_date: rgb(0x6d, 0x7f, 0x8f),
    msg_out_date: rgb(0x7d, 0xa8, 0xd3),
    msg_in_shadow: rgba(0x74, 0x8e, 0xa2, 0x00),
    msg_out_shadow: rgb(0x00, 0x00, 0x00),
    reply_in: rgb(0x42, 0x9b, 0xdb),
    reply_out: rgb(0x65, 0xb9, 0xf4),
    out_icon: rgb(0x6b, 0xbf, 0xff),
    sent_icon: rgb(0x72, 0xbc, 0xfd),
    row_active: rgb(0x2b, 0x52, 0x78),
    row_over: rgb(0x20, 0x2b, 0x36),
    unread_bg: rgb(0x40, 0x82, 0xbc),
    unread_fg: rgb(0xff, 0xff, 0xff),
    row_text: rgb(0x7f, 0x91, 0xa4),
    row_date: rgb(0x86, 0x96, 0xa8),
    draft_fg: rgb(0xff, 0x52, 0x5d),
    link_fg: rgb(0x6a, 0xb2, 0xf2),
    scrollbar: rgba(0x7f, 0x84, 0x89, 0x7a),
};

/// Цвета аватаров и имён в группах — палитра TD, выбор по хэшу идентификатора.
pub const AVATAR_COLORS: [Color; 6] = [
    rgb(0xe1, 0x70, 0x76),
    rgb(0xfa, 0xa7, 0x74),
    rgb(0x9b, 0x86, 0xee),
    rgb(0x65, 0xa9, 0xa3),
    rgb(0x6f, 0xb3, 0xe0),
    rgb(0xee, 0x7a, 0xae),
];

pub const REGULAR: Font = Font {
    family: font::Family::Name("Open Sans"),
    weight: font::Weight::Normal,
    stretch: font::Stretch::Normal,
    style: font::Style::Normal,
};
pub const SEMIBOLD: Font = Font {
    weight: font::Weight::Semibold,
    ..REGULAR
};
pub const BOLD: Font = Font {
    weight: font::Weight::Bold,
    ..REGULAR
};
pub const ITALIC: Font = Font {
    style: font::Style::Italic,
    ..REGULAR
};
/// Моноширинный системный: ID, отпечатки.
pub const MONO: Font = Font {
    family: font::Family::Monospace,
    ..REGULAR
};

impl Palette {
    /// Тема для стандартных виджетов iced, которые не красим вручную.
    pub fn iced_theme(self) -> Theme {
        Theme::custom(
            "nodus",
            theme::Palette {
                background: self.window_bg,
                text: self.window_fg,
                primary: self.accent_bg,
                success: self.out_icon,
                warning: self.draft_fg,
                danger: self.draft_fg,
            },
        )
    }

    /// Цвет аватара по любому стабильному ключу (id чата, имя отправителя).
    pub fn avatar_color(self, key: u32) -> Color {
        AVATAR_COLORS[(key % AVATAR_COLORS.len() as u32) as usize]
    }
}

// --- Стили виджетов -------------------------------------------------------

fn style_of(background: Option<Color>, border: Border, shadow: Shadow) -> container::Style {
    container::Style {
        text_color: None,
        background: background.map(Background::Color),
        border,
        shadow,
        snap: false,
    }
}

/// Залитая скруглённая поверхность.
pub fn surface(background: Color, radius: f32) -> container::Style {
    style_of(
        Some(background),
        Border::default().rounded(radius),
        Shadow::default(),
    )
}

pub fn transparent() -> container::Style {
    style_of(None, Border::default(), Shadow::default())
}

/// Баббл сообщения: заливка, радиусы из `border`, лёгкая тень снизу.
pub fn bubble(background: Color, shadow: Color, border: Border) -> container::Style {
    style_of(
        Some(background),
        border,
        Shadow {
            color: shadow,
            offset: Vector::new(0.0, 1.0),
            blur_radius: 2.0,
        },
    )
}

/// Круглая кнопка-иконка 40×40: без фона, при наведении `windowBgOver`.
pub fn icon_button(p: Palette) -> impl Fn(&Theme, button::Status) -> button::Style + 'static {
    move |_, status| {
        let background = match status {
            button::Status::Hovered => Some(p.window_bg_over),
            button::Status::Pressed => Some(p.window_bg_ripple),
            _ => None,
        };
        button::Style {
            background: background.map(Background::Color),
            text_color: p.window_fg,
            border: Border::default().rounded(20.0),
            shadow: Shadow::default(),
            snap: false,
        }
    }
}

/// Круглая кнопка на цвете (играть у голосового).
pub fn round_button(p: Palette) -> impl Fn(&Theme, button::Status) -> button::Style + 'static {
    move |_, status| {
        let scale = match status {
            button::Status::Hovered => 0.9,
            button::Status::Pressed => 0.8,
            _ => 1.0,
        };
        button::Style {
            background: Some(Background::Color(p.accent.scale_alpha(scale))),
            text_color: p.window_bold_fg,
            border: Border::default().rounded(22.0),
            shadow: Shadow::default(),
            snap: false,
        }
    }
}

/// Кнопка-строка (пункт меню, найденное сообщение): фон окна, при наведении
/// и нажатии — подсветка, скругление 6.
pub fn flat_button(p: Palette) -> impl Fn(&Theme, button::Status) -> button::Style + 'static {
    move |_, status| {
        let background = match status {
            button::Status::Hovered => p.window_bg_over,
            button::Status::Pressed => p.window_bg_ripple,
            _ => p.window_bg,
        };
        button::Style {
            background: Some(Background::Color(background)),
            text_color: p.window_fg,
            border: Border::default().rounded(6.0),
            shadow: Shadow::default(),
            snap: false,
        }
    }
}

pub fn scrollable_style(
    p: Palette,
) -> impl Fn(&Theme, scrollable::Status) -> scrollable::Style + 'static {
    move |_, _| {
        let rail = scrollable::Rail {
            background: None,
            border: Border::default(),
            scroller: scrollable::Scroller {
                background: Background::Color(p.scrollbar),
                border: Border::default().rounded(3.0),
            },
        };
        scrollable::Style {
            container: transparent(),
            vertical_rail: rail,
            horizontal_rail: rail,
            gap: None,
            auto_scroll: scrollable::AutoScroll {
                background: Background::Color(p.window_bg_over),
                border: Border::default(),
                shadow: Shadow::default(),
                icon: p.window_fg,
            },
        }
    }
}
