//! Выделение текста мышью в баббле — как в TD. `rich_text` сам не выделяет, поэтому
//! текст оборачивается в [`Selectable`]: протаскивание мыши переводится в смещения
//! по символам (по своей копии абзаца — те же спаны, размер и границы, что у
//! `rich_text`) и уходит наверх; подсветку рисует сам `rich_text` — выделенные
//! куски спанов получают `highlight`.
use crate::Message;
use iced::advanced::renderer;
use iced::advanced::text::{
    self, Highlight, LineHeight, Paragraph as _, Renderer as _, Shaping, Text, Wrapping,
};
use iced::advanced::widget::operation::Operation;
use iced::advanced::widget::{Tree, Widget, tree};
use iced::advanced::{Clipboard, Shell, layout};
use iced::alignment::Vertical;
use iced::mouse;
use iced::widget::text::Span;
use iced::{
    Background, Border, Color, Element, Event, Font, Length, Point, Rectangle, Renderer, Size,
    Theme,
};

/// Абзац рендерера — тот же тип, что внутри `rich_text`.
type Paragraph = <Renderer as text::Renderer>::Paragraph;
pub type Spans<'a> = Vec<Span<'a, String, Font>>;
type OnChange<'a> = Box<dyn Fn(i64, Option<(usize, usize)>) -> Message + 'a>;

/// Текст с выделением: `range` — выделенные символы этого сообщения (или `None`).
pub struct Selectable<'a> {
    rich: Element<'a, Message>,
    spans: Spans<'a>,
    id: i64,
    range: Option<(usize, usize)>,
    size: f32,
    on_change: OnChange<'a>,
}

/// `rich_text` + выделение мышью; ссылки кликабельны как раньше.
pub fn selectable<'a>(
    spans: Spans<'a>,
    size: f32,
    color: Color,
    id: i64,
    range: Option<(usize, usize)>,
    on_change: impl Fn(i64, Option<(usize, usize)>) -> Message + 'a,
) -> Selectable<'a> {
    Selectable {
        rich: iced::widget::rich_text(spans.clone())
            .size(size)
            .color(color)
            .on_link_click(Message::OpenLink)
            .into(),
        spans,
        id,
        range,
        size,
        on_change: Box::new(on_change),
    }
}

/// Спаны с подсветкой выделенного диапазона (в символах общего текста): спан,
/// в который попадает граница, режется на части.
pub fn highlight(
    mut spans: Spans<'static>,
    range: Option<(usize, usize)>,
    color: Color,
) -> Spans<'static> {
    let Some((s, e)) = range.filter(|(s, e)| s < e) else {
        return spans;
    };
    let mut out = Vec::new();
    let mut off = 0;
    for sp in spans.drain(..) {
        let (a, b) = (off, off + sp.text.chars().count());
        let mut piece = |from: usize, to: usize, hl: bool| {
            if from < to {
                let mut part = sp.clone();
                part.text = std::borrow::Cow::Owned(
                    sp.text.chars().skip(from - a).take(to - from).collect(),
                );
                if hl {
                    part.highlight = Some(Highlight {
                        background: Background::Color(color),
                        border: Border::default(),
                    });
                }
                out.push(part);
            }
        };
        piece(a, s.clamp(a, b), false);
        piece(s.clamp(a, b), e.clamp(a, b), true);
        piece(e.clamp(a, b), b, false);
        off = b;
    }
    out
}

struct State {
    paragraph: Paragraph,
    spans: Spans<'static>,
    /// Общий текст абзаца: смещения в символах — по нему.
    plain: String,
    /// Смещение начала каждой строки буфера (в символах `plain`).
    line_starts: Vec<usize>,
    /// Где началось протаскивание (символ); `None` — кнопка не нажата.
    anchor: Option<usize>,
    /// Дошёл ли протаскивание до другого символа.
    head: Option<usize>,
}

impl State {
    fn new() -> Self {
        Self {
            paragraph: Paragraph::default(),
            spans: Vec::new(),
            plain: String::new(),
            line_starts: Vec::new(),
            anchor: None,
            head: None,
        }
    }

    /// Абзац — как в `rich_text`: те же спаны, размер и границы (`limits.max()`).
    fn ensure(
        &mut self,
        spans: &[Span<'_, String, Font>],
        bounds: Size,
        size: f32,
        renderer: &Renderer,
    ) {
        let font = renderer.default_font();
        let (size, line_height, shaping, wrapping) = (
            iced::Pixels(size),
            LineHeight::default(),
            Shaping::Advanced,
            Wrapping::default(),
        );
        let (align_x, align_y) = (text::Alignment::Left, Vertical::Top);
        let text_with_spans = || Text {
            content: spans,
            bounds,
            size,
            line_height,
            font,
            align_x,
            align_y,
            shaping,
            wrapping,
        };
        if self.spans != spans {
            self.paragraph = Paragraph::with_spans(text_with_spans());
            self.spans = spans.iter().cloned().map(Span::to_static).collect();
            self.plain = spans.iter().map(|s| s.text.as_ref()).collect();
            self.line_starts = self.starts();
        } else {
            match self.paragraph.compare(Text {
                content: (),
                bounds,
                size,
                line_height,
                font,
                align_x,
                align_y,
                shaping,
                wrapping,
            }) {
                text::Difference::None => {}
                text::Difference::Bounds => self.paragraph.resize(bounds),
                text::Difference::Shape => {
                    self.paragraph = Paragraph::with_spans(text_with_spans())
                }
            }
        }
    }

    /// Начала строк буфера в `plain`: строки буфера — куски `plain` без `\n`.
    fn starts(&self) -> Vec<usize> {
        let mut starts = Vec::new();
        let (mut off, mut rest) = (0usize, self.plain.as_str());
        for line in &self.paragraph.buffer().lines {
            starts.push(off);
            if let Some(r) = rest.strip_prefix(line.text()) {
                off += line.text().chars().count();
                rest = r;
            }
            if let Some(r) = rest.strip_prefix('\n') {
                off += 1;
                rest = r;
            }
        }
        starts
    }

    /// Символ под точкой (в координатах абзаца); выше текста — 0, ниже — конец.
    fn offset(&self, p: Point) -> Option<usize> {
        if p.y < 0.0 {
            return Some(0);
        }
        if p.y > self.paragraph.min_bounds().height {
            return Some(self.plain.chars().count());
        }
        let buffer = self.paragraph.buffer();
        let cursor = buffer.hit(p.x, p.y)?;
        let text = buffer.lines.get(cursor.line)?.text();
        let line = self.line_starts.get(cursor.line).copied()?;
        Some(line + text[..cursor.index.min(text.len())].chars().count())
    }
}

impl<'a> Widget<Message, Theme, Renderer> for Selectable<'a> {
    fn size(&self) -> Size<Length> {
        self.rich.as_widget().size()
    }

    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::new())
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.rich)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.rich));
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        tree.state
            .downcast_mut::<State>()
            .ensure(&self.spans, limits.max(), self.size, renderer);
        let node = self
            .rich
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits);
        layout::Node::with_children(node.size(), vec![node])
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: layout::Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let inner = layout.children().next().expect("один ребёнок");
        let bounds = layout.bounds();
        let at = |p: Point| Point::new(p.x - bounds.x, p.y - bounds.y);
        {
            let state = tree.state.downcast_mut::<State>();
            match event {
                Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                    state.head = None;
                    state.anchor = cursor
                        .position()
                        .filter(|p| bounds.contains(*p))
                        .and_then(|p| state.offset(at(p)));
                    // Клик мимо этого текста — снять выделение, если оно было здесь.
                    if state.anchor.is_none() && self.range.is_some() {
                        shell.publish((self.on_change)(self.id, None));
                    }
                }
                Event::Mouse(mouse::Event::CursorMoved { .. }) if state.anchor.is_some() => {
                    if let Some((a, h)) = cursor
                        .position()
                        .and_then(|p| state.offset(at(p)))
                        .zip(state.anchor)
                    {
                        state.head = Some(h);
                        if a != h {
                            shell.publish((self.on_change)(self.id, Some((a.min(h), a.max(h)))));
                        }
                    }
                }
                Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                    // Клик без протаскивания — снять выделение.
                    if state.anchor.is_some() && state.head.is_none() && self.range.is_some() {
                        shell.publish((self.on_change)(self.id, None));
                    }
                    state.anchor = None;
                }
                _ => {}
            }
        }
        self.rich.as_widget_mut().update(
            &mut tree.children[0],
            event,
            inner,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: layout::Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        let inner = layout.children().next().expect("один ребёнок");
        let link = self.rich.as_widget().mouse_interaction(
            &tree.children[0],
            inner,
            cursor,
            viewport,
            renderer,
        );
        if link != mouse::Interaction::None {
            return link;
        }
        if cursor.is_over(layout.bounds()) {
            mouse::Interaction::Text
        } else {
            mouse::Interaction::None
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: layout::Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.rich.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout.children().next().expect("один ребёнок"),
            cursor,
            viewport,
        );
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: layout::Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        self.rich.as_widget_mut().operate(
            &mut tree.children[0],
            layout.children().next().expect("один ребёнок"),
            renderer,
            operation,
        );
    }
}

impl<'a> From<Selectable<'a>> for Element<'a, Message> {
    fn from(w: Selectable<'a>) -> Self {
        Self::new(w)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Разрезание спанов по диапазону: текст тот же, подсветка — только у среднего,
    /// ссылка остаётся у кусков своего спана.
    #[test]
    fn highlight_splits_spans_at_range() {
        let spans: Spans<'static> = vec![
            iced::widget::span("при").link("a".to_owned()),
            iced::widget::span("вет мир"),
        ];
        let out = highlight(spans, Some((3, 7)), Color::BLACK);
        let text: String = out.iter().map(|s| s.text.as_ref()).collect();
        assert_eq!(text, "привет мир");
        assert_eq!(
            out.iter()
                .map(|s| s.highlight.is_some())
                .collect::<Vec<_>>(),
            [false, true, false]
        );
        assert_eq!(
            out.iter().map(|s| s.link.is_some()).collect::<Vec<_>>(),
            [true, false, false]
        );
        // Диапазон целиком внутри одного спана и пустой диапазон.
        let one: Spans<'static> = vec![iced::widget::span("abc")];
        assert_eq!(highlight(one.clone(), Some((1, 2)), Color::BLACK).len(), 3);
        assert_eq!(highlight(one, Some((2, 2)), Color::BLACK).len(), 1);
    }

    /// Точка → символ: верхний левый угол — 0, правый край строки — её конец,
    /// вторая строка начинается со своего смещения, ниже текста — конец.
    #[test]
    fn offset_maps_points_to_chars() {
        let spans: Spans<'static> = vec![iced::widget::span("привет"), iced::widget::span("\nмир")];
        let mut state = State::new();
        state.paragraph = Paragraph::with_spans(Text {
            content: &spans,
            bounds: Size::new(300.0, 1000.0),
            size: iced::Pixels(13.0),
            line_height: LineHeight::default(),
            font: Font::default(),
            align_x: text::Alignment::Left,
            align_y: Vertical::Top,
            shaping: Shaping::Advanced,
            wrapping: Wrapping::default(),
        });
        state.plain = spans.iter().map(|s| s.text.as_ref()).collect();
        state.line_starts = state.starts();
        assert_eq!(state.line_starts, [0, 7]);
        assert_eq!(state.offset(Point::new(0.0, 0.0)), Some(0));
        assert_eq!(state.offset(Point::new(299.0, 1.0)), Some(6));
        assert_eq!(state.offset(Point::new(0.0, 20.0)), Some(7));
        assert_eq!(state.offset(Point::new(299.0, 20.0)), Some(10));
        assert_eq!(state.offset(Point::new(0.0, 999.0)), Some(10));
        assert_eq!(state.offset(Point::new(0.0, -5.0)), Some(0));
    }
}
