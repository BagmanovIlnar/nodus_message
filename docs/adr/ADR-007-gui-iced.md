# ADR‑007. GUI: iced 0.14

**Статус:** принято (28.11.2026). **Тема:** каким фреймворком делаем окно.

## Контекст
Baseline (§23) оставил GUI открытым; NODUS_PLAN предлагал Tauri. Ядро — Rust, вторая работа (M1) — «выглядит как Telegram Desktop» на трёх ОС.

## Решение
**iced 0.14.0** (`iced_widget` 0.14.2), features `svg`, `image`, `lazy`, `qr_code`. Каркас — `iced::application`; несколько окон (настройки) — через `iced::daemon`.

- Прокрутка чата: `scrollable().anchor_bottom()`, кнопка «↓ N» и переход к сообщению — `operation::{snap_to_end, snap_to}`.
- Контекстное меню — `stack` + `mouse_area::on_right_press`, позиция курсора — `window::Event::CursorMoved` через `iced::event::listen_raw`.
- Enter/Shift+Enter — `text_editor::key_binding` (`Binding::Enter`, `Binding::Custom`).
- Цвета и метрики — токены Telegram Desktop (план, 5.3–5.4), Day/Night.

## Альтернативы
Tauri/Web — второй язык и IPC ради уже готового ядра; egui/slint — сложнее повторить вид TD и его клавиатурные привычки.

## Последствия
- Нет трея, accessibility и мобильных целей — вне v1 (план, раздел 3).
- Цепочка зависимостей iced тянет предупреждения `cargo audit` (RUSTSEC‑2026‑0253 `lru 0.16`; неподдерживаемые `rustybuzz`, `ttf-parser`, `paste`, `zbus*`) — чинятся обновлением iced, не нами. Пересматривать с каждой версией iced.
- Скриншоты для сравнения с TD: `nodus --demo --seed --shot=<png> --size=1100x700 [--night]`.
