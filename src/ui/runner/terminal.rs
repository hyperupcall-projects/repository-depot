use eframe::egui::{
    self, Align2, Color32, Event, FontId, Key, Rect, Sense, Stroke, StrokeKind, pos2, vec2,
};

use crate::jobs::{
    Run,
    terminal::{Session, Size},
};

pub(super) fn show(ui: &mut egui::Ui, tab: u64, run: &Run, terminal: &Session) {
    let status = run.status(0);
    ui.horizontal(|ui| {
        ui.strong(&run.targets[0].name);
        super::tab::status_cell(ui, status);
        if ui
            .add_enabled(!status.is_finished(), egui::Button::new("Cancel"))
            .clicked()
        {
            run.cancel();
        }
    });
    {
        let slot = run.slot(0);
        for line in slot.output.iter() {
            ui.colored_label(ui.visuals().error_fg_color, &line.text);
        }
    }
    let font = FontId::monospace(14.0);
    let cell = ui.fonts_mut(|fonts| vec2(fonts.glyph_width(&font, 'M'), fonts.row_height(&font)));
    let dimensions = ui.available_size().max(cell);
    let padding = vec2(6.0, 5.0);
    let grid = (dimensions - 2.0 * padding).max(cell);
    if !status.is_finished() {
        let scale = ui.ctx().pixels_per_point();
        terminal.resize(Size {
            cols: (grid.x / cell.x).clamp(1.0, 500.0) as u16,
            rows: (grid.y / cell.y).clamp(1.0, 200.0) as u16,
            cell_width: (cell.x * scale).round().max(1.0) as u16,
            cell_height: (cell.y * scale).round().max(1.0) as u16,
        });
    }
    let (rect, _) = ui.allocate_exact_size(dimensions, Sense::hover());
    let id = ui.make_persistent_id(("terminal", tab));
    let response = ui.interact(rect, id, Sense::click());
    if response.clicked() {
        response.request_focus();
    }
    if !status.is_finished() && !ui.data(|data| data.get_temp::<bool>(id).unwrap_or(false)) {
        response.request_focus();
        ui.data_mut(|data| data.insert_temp(id, true));
    }
    if response.has_focus() && !status.is_finished() {
        ui.memory_mut(|memory| {
            memory.set_focus_lock_filter(
                id,
                egui::EventFilter {
                    tab: true,
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    escape: true,
                },
            )
        });
        forward_input(ui, terminal);
    }
    if response.hovered() {
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll.abs() >= 1.0 {
            let lines = (scroll.abs() / cell.y).ceil().copysign(-scroll) as isize;
            terminal.scroll(lines);
        }
    }
    let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    let Some(frame) = terminal.frame() else {
        painter.rect_filled(rect, 4.0, Color32::from_gray(16));
        return;
    };
    painter.rect_filled(rect, 4.0, color(frame.bg));
    let origin = rect.min + padding;
    let position = |x: usize, y: usize| origin + vec2(x as f32 * cell.x, y as f32 * cell.y);
    for (y, row) in frame.rows.iter().enumerate() {
        for (x, contents) in row.iter().enumerate() {
            if let Some(bg) = contents.bg {
                painter.rect_filled(Rect::from_min_size(position(x, y), cell), 0.0, color(bg));
            }
        }
        for (x, contents) in row.iter().enumerate() {
            if !contents.text.is_empty() && contents.text != " " {
                painter.text(
                    position(x, y),
                    Align2::LEFT_TOP,
                    &contents.text,
                    font.clone(),
                    color(contents.fg.unwrap_or(frame.fg)),
                );
            }
        }
    }
    if let Some((x, y)) = frame.cursor.filter(|_| !status.is_finished()) {
        let cursor = Rect::from_min_size(position(x.into(), y.into()), cell);
        if response.has_focus() {
            painter.line_segment(
                [
                    pos2(cursor.left(), cursor.top()),
                    pos2(cursor.left(), cursor.bottom()),
                ],
                Stroke::new(1.5, color(frame.fg)),
            );
        } else {
            painter.rect_stroke(
                cursor,
                0.0,
                Stroke::new(1.0, color(frame.fg)),
                StrokeKind::Inside,
            );
        }
    }
}

fn color([r, g, b]: [u8; 3]) -> Color32 {
    Color32::from_rgb(r, g, b)
}

fn forward_input(ui: &egui::Ui, terminal: &Session) {
    let events = ui.input_mut(|input| {
        input
            .events
            .extract_if(.., |event| {
                matches!(
                    event,
                    Event::Key { pressed: true, .. }
                        | Event::Text(_)
                        | Event::Ime(_)
                        | Event::Paste(_)
                        | Event::Copy
                        | Event::Cut
                )
            })
            .collect::<Vec<_>>()
    });
    let mut skip_alt_text = false;
    for event in events {
        let follows_alt_key = std::mem::take(&mut skip_alt_text);
        match event {
            Event::Text(text) if !follows_alt_key => terminal.text(&text),
            Event::Ime(egui::ImeEvent::Commit(text)) => terminal.text(&text),
            Event::Paste(text) => terminal.paste(&text),
            // egui-winit turns these shortcuts into clipboard events before reporting keys.
            Event::Copy => terminal.text("\x03"),
            Event::Cut => terminal.text("\x18"),
            Event::Key {
                key,
                pressed: true,
                modifiers,
                repeat,
                ..
            } => {
                if let Some((code, codepoint)) = key_code(key, modifiers.ctrl || modifiers.alt) {
                    let mods = u16::from(modifiers.shift)
                        | (u16::from(modifiers.ctrl) << 1)
                        | (u16::from(modifiers.alt) << 2)
                        | (u16::from(modifiers.mac_cmd) << 3);
                    terminal.key(code, codepoint, mods, repeat);
                    skip_alt_text = modifiers.alt && codepoint != 0;
                }
            }
            _ => {}
        }
    }
}

fn key_code(key: Key, modified: bool) -> Option<(i32, u32)> {
    use Key::*;
    // Physical key values from ghostty/vt/key/event.h. Normal printable keys arrive as text.
    let code = match key {
        Backspace => 53,
        Enter => 58,
        Tab => 64,
        Delete => 68,
        End => 69,
        Home => 71,
        Insert => 72,
        PageDown => 73,
        PageUp => 74,
        ArrowDown => 75,
        ArrowLeft => 76,
        ArrowRight => 77,
        ArrowUp => 78,
        Escape => 120,
        key if (F1..=F12).contains(&key) => 121 + key as i32 - F1 as i32,
        key if modified && (A..=Z).contains(&key) => {
            let offset = key as i32 - A as i32;
            return Some((20 + offset, u32::from(b'a') + offset as u32));
        }
        key if modified && (Num0..=Num9).contains(&key) => {
            let offset = key as i32 - Num0 as i32;
            return Some((6 + offset, u32::from(b'0') + offset as u32));
        }
        Space if modified => return Some((63, ' ' as u32)),
        OpenBracket if modified => return Some((3, '[' as u32)),
        CloseBracket if modified => return Some((4, ']' as u32)),
        Backslash if modified => return Some((2, '\\' as u32)),
        Slash if modified => return Some((50, '/' as u32)),
        Minus if modified => return Some((46, '-' as u32)),
        _ => return None,
    };
    Some((code, 0))
}
