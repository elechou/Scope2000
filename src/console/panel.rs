use eframe::egui;
use egui::text::{CCursor, CCursorRange, LayoutJob, TextFormat};

use crate::console::{LogBuffer, LogLevel};
use crate::theme;

/// The console shows the newest entries up to this many, so that a flood of
/// warnings cannot slow down the frame. The level filter reaches older ones.
const MAX_SHOWN_ENTRIES: usize = 1000;

/// Show the console log panel. `panel_resizing`: the user is dragging the
/// panel's resize handle.
pub fn show(ui: &mut egui::Ui, log: &mut LogBuffer, panel_resizing: bool) {
    theme::section_header(ui, "Console");
    ui.add_space(2.0);

    // Header row: level filter, entry count, clear button
    let mut clear_clicked = false;
    let visible = ui
        .horizontal(|ui| {
            show_level_filter(ui, log, panel_resizing);

            let visible = log.visible_entry_count(log.log_min_level);
            ui.weak(if visible > MAX_SHOWN_ENTRIES {
                format!("{visible} entries (latest {MAX_SHOWN_ENTRIES} shown)")
            } else {
                format!("{visible} entries")
            });

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(!log.logs.is_empty(), egui::Button::new("Clear"))
                    .clicked()
                {
                    clear_clicked = true;
                }
            });
            visible
        })
        .inner;
    if clear_clicked {
        log.clear();
    }
    let visible = if clear_clicked { 0 } else { visible };

    egui::ScrollArea::vertical()
        .id_salt("console_scroll")
        .stick_to_bottom(true)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if visible == 0 {
                ui.weak("No log entries yet");
            } else {
                show_entries(ui, log, visible);
            }
        });
}

/// Show the entries as one read-only text: long lines wrap, and a selection can
/// span entries and be copied.
fn show_entries(ui: &mut egui::Ui, log: &LogBuffer, visible: usize) {
    let text = ConsoleText::new(ui, log, visible);
    let id = ui.make_persistent_id("console_text");
    text.restore_selection(ui.ctx(), id);
    let mut layouter = |ui: &egui::Ui, _: &dyn egui::TextBuffer, wrap_width: f32| {
        let mut job = text.job.clone();
        job.wrap.max_width = wrap_width;
        ui.fonts_mut(|fonts| fonts.layout_job(job))
    };
    let output = egui::TextEdit::multiline(&mut text.job.text.as_str())
        .id(id)
        .frame(egui::Frame::NONE)
        .desired_width(f32::INFINITY)
        .desired_rows(1)
        .layouter(&mut layouter)
        .show(ui);
    text.save_selection(ui.ctx(), id, output.state.cursor.char_range());
}

struct ConsoleText {
    job: LayoutJob,
    /// `(entry id, index of its first character)`, both ascending.
    entries: Vec<(u64, usize)>,
}

/// A character as `(entry id, offset within that entry)`. Unlike a plain index
/// it survives older entries being dropped and a change of the level filter.
type TextAnchor = (u64, usize);

impl ConsoleText {
    fn new(ui: &egui::Ui, log: &LogBuffer, visible: usize) -> Self {
        let format = |color| TextFormat {
            font_id: egui::TextStyle::Body.resolve(ui.style()),
            color,
            line_height: Some(console_row_height(ui)),
            ..Default::default()
        };
        let mut job = LayoutJob::default();
        let mut entries = Vec::new();
        let mut chars = 0;
        let mut append = |text: &str, color| {
            job.append(text, 0.0, format(color));
            chars += text.chars().count();
            chars
        };
        let mut start = 0;
        for entry in log
            .visible_entries(log.log_min_level)
            .skip(visible.saturating_sub(MAX_SHOWN_ENTRIES))
        {
            let color = match entry.level {
                LogLevel::Error => theme::RED,
                LogLevel::Warn => theme::YELLOW,
                LogLevel::Notice => theme::GREEN,
                LogLevel::Debug => theme::TEXT_SUBDUED,
                LogLevel::Info => theme::TEXT_DEFAULT,
            };
            if !entries.is_empty() {
                start = append("\n", color);
            }
            entries.push((entry.id, start));
            append(&format!("[{}] ", entry.time), theme::TEXT_SUBDUED);
            append(&format!("{} {}", entry.level.label(), entry.message), color);
        }
        Self { job, entries }
    }

    fn anchor(&self, index: usize) -> Option<TextAnchor> {
        let next = self.entries.partition_point(|&(_, start)| start <= index);
        let (id, start) = self.entries[next.checked_sub(1)?];
        Some((id, index - start))
    }

    fn index(&self, (id, offset): TextAnchor) -> Option<usize> {
        let at = self.entries.binary_search_by_key(&id, |e| e.0).ok()?;
        Some(self.entries[at].1 + offset)
    }

    fn save_selection(&self, ctx: &egui::Context, id: egui::Id, range: Option<CCursorRange>) {
        let anchors = range.and_then(|range| {
            Some([
                self.anchor(range.primary.index.0)?,
                self.anchor(range.secondary.index.0)?,
            ])
        });
        ctx.data_mut(|data| data.insert_temp(id.with("anchors"), anchors));
    }

    /// Move the selection to where its text is now.
    fn restore_selection(&self, ctx: &egui::Context, id: egui::Id) {
        let anchors: Option<[TextAnchor; 2]> =
            ctx.data(|data| data.get_temp(id.with("anchors"))).flatten();
        if let Some([primary, secondary]) = anchors
            && let Some(mut state) = egui::text_edit::TextEditState::load(ctx, id)
        {
            let range =
                self.index(primary)
                    .zip(self.index(secondary))
                    .map(|(primary, secondary)| CCursorRange {
                        primary: CCursor::new(primary),
                        secondary: CCursor::new(secondary),
                        h_pos: None,
                    });
            let ends = |range: Option<CCursorRange>| range.map(|r| (r.primary, r.secondary));
            if ends(range) != ends(state.cursor.char_range()) {
                state.cursor.set_char_range(range);
                state.store(ctx, id);
            }
        }
    }
}

fn console_row_height(ui: &egui::Ui) -> f32 {
    ceil_to_pixels(
        ui,
        ui.text_style_height(&egui::TextStyle::Body) + ui.spacing().item_spacing.y,
    )
}

const LOG_LEVEL_FILTER_WIDTH: f32 = 64.0;
const LOG_LEVEL_ROW_HEIGHT: f32 = 20.0;
const LOG_LEVEL_MENU_GAP: f32 = 2.0;
const LOG_LEVELS: [LogLevel; 5] = [
    LogLevel::Debug,
    LogLevel::Info,
    LogLevel::Notice,
    LogLevel::Warn,
    LogLevel::Error,
];

fn show_level_filter(ui: &mut egui::Ui, log: &mut LogBuffer, panel_resizing: bool) {
    let button_id = ui.make_persistent_id("log_level_filter");
    let popup_id = button_id.with("popup");
    if panel_resizing {
        egui::Popup::close_id(ui.ctx(), popup_id);
    }

    let size = egui::vec2(LOG_LEVEL_FILTER_WIDTH, ui.spacing().interact_size.y);
    let (_, rect) = ui.allocate_space(size);
    let response = ui.interact(rect, button_id, egui::Sense::click());
    let is_open = egui::Popup::is_id_open(ui.ctx(), popup_id);

    paint_level_filter_button(ui, rect, &response, is_open, log.log_min_level.label());

    let menu_pos = level_menu_position(ui, &response);
    egui::Popup::menu(&response)
        .id(popup_id)
        .anchor(menu_pos)
        .align(egui::RectAlign::BOTTOM_START)
        .align_alternatives(&[])
        .gap(0.0)
        .frame(egui::Frame::popup(ui.style()).inner_margin(egui::Margin::same(0)))
        .width(LOG_LEVEL_FILTER_WIDTH)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
        .show(|ui| {
            ui.set_min_size(egui::vec2(LOG_LEVEL_FILTER_WIDTH, level_menu_height()));
            ui.spacing_mut().item_spacing.y = 0.0;
            for lvl in LOG_LEVELS {
                show_level_menu_row(ui, popup_id, log, lvl);
            }
        });
}

fn paint_level_filter_button(
    ui: &egui::Ui,
    rect: egui::Rect,
    response: &egui::Response,
    is_open: bool,
    text: &str,
) {
    let visuals = if is_open {
        &ui.visuals().widgets.open
    } else {
        ui.style().interact(response)
    };
    let rect = rect.expand(visuals.expansion);
    ui.painter().rect(
        rect,
        visuals.corner_radius,
        visuals.weak_bg_fill,
        visuals.bg_stroke,
        egui::StrokeKind::Inside,
    );

    let margin = ui.spacing().button_padding;
    let inner = rect.shrink2(margin);
    let icon_size = egui::Vec2::splat(ui.spacing().icon_width);
    let icon_rect = egui::Align2::RIGHT_CENTER.align_size_within_rect(icon_size, inner);
    let text_right = icon_rect.left() - ui.spacing().icon_spacing;
    let text_clip = egui::Rect::from_min_max(
        egui::pos2(inner.left(), rect.top()),
        egui::pos2(text_right, rect.bottom()),
    );

    let font_id = egui::TextStyle::Button.resolve(ui.style());
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), font_id, visuals.text_color());
    let text_pos = egui::pos2(inner.left(), rect.center().y - galley.size().y * 0.5);
    let mut clipped = ui.painter().clone();
    clipped.set_clip_rect(text_clip);
    clipped.galley(text_pos, galley, visuals.text_color());

    let triangle = egui::Rect::from_center_size(
        icon_rect.center(),
        egui::vec2(icon_rect.width() * 0.7, icon_rect.height() * 0.45),
    );
    ui.painter().add(egui::Shape::convex_polygon(
        vec![
            triangle.left_top(),
            triangle.right_top(),
            triangle.center_bottom(),
        ],
        visuals.fg_stroke.color,
        egui::Stroke::NONE,
    ));
}

fn show_level_menu_row(
    ui: &mut egui::Ui,
    popup_id: egui::Id,
    log: &mut LogBuffer,
    level: LogLevel,
) {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(LOG_LEVEL_FILTER_WIDTH, LOG_LEVEL_ROW_HEIGHT),
        egui::Sense::click(),
    );
    if response.clicked() {
        log.log_min_level = level;
        egui::Popup::close_id(ui.ctx(), popup_id);
    }

    if !ui.is_rect_visible(rect) {
        return;
    }

    let selected = log.log_min_level == level;
    let fill = if selected {
        theme::SELECT_BG
    } else if response.hovered() {
        theme::WIDGET_HOVER
    } else {
        egui::Color32::TRANSPARENT
    };
    if fill != egui::Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, 0.0, fill);
    }

    let text_color = if selected || response.hovered() {
        theme::TEXT_STRONG
    } else {
        theme::TEXT_DEFAULT
    };
    let font_id = egui::TextStyle::Button.resolve(ui.style());
    let galley = ui
        .painter()
        .layout_no_wrap(level.label().to_owned(), font_id, text_color);
    let text_pos = snap_pos_to_pixels(
        ui,
        egui::pos2(rect.left() + 8.0, rect.center().y - galley.size().y * 0.5),
    );
    ui.painter().galley(text_pos, galley, text_color);
}

fn level_menu_position(ui: &egui::Ui, response: &egui::Response) -> egui::Pos2 {
    let mut button_rect = response.interact_rect;
    if let Some(to_global) = response.ctx.layer_transform_to_global(response.layer_id) {
        button_rect = to_global * button_rect;
    }

    let content = ui.ctx().content_rect();
    snap_pos_to_pixels(
        ui,
        egui::pos2(
            button_rect.left(),
            (button_rect.top() - LOG_LEVEL_MENU_GAP - level_menu_height()).max(content.top()),
        ),
    )
}

fn level_menu_height() -> f32 {
    LOG_LEVEL_ROW_HEIGHT * LOG_LEVELS.len() as f32
}

fn snap_pos_to_pixels(ui: &egui::Ui, pos: egui::Pos2) -> egui::Pos2 {
    let pixels_per_point = ui.ctx().pixels_per_point();
    egui::pos2(
        (pos.x * pixels_per_point).round() / pixels_per_point,
        (pos.y * pixels_per_point).round() / pixels_per_point,
    )
}

fn ceil_to_pixels(ui: &egui::Ui, value: f32) -> f32 {
    let pixels_per_point = ui.ctx().pixels_per_point();
    (value * pixels_per_point).ceil() / pixels_per_point
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, pos2, vec2};

    const WIDTH: f32 = 400.0;

    struct Console {
        ctx: egui::Context,
        log: LogBuffer,
        time: f64,
    }

    impl Console {
        fn new() -> Self {
            let ctx = egui::Context::default();
            theme::setup_fonts_and_icons(&ctx);
            theme::apply_theme(&ctx);
            let log = LogBuffer::default();
            Self { ctx, log, time: 0. }
        }

        fn frame(&mut self, events: Vec<Event>) -> egui::FullOutput {
            self.time += 1.0;
            let input = egui::RawInput {
                time: Some(self.time),
                screen_rect: Some(egui::Rect::from_min_size(pos2(0., 0.), vec2(WIDTH, 300.))),
                events,
                ..Default::default()
            };
            let mut out = self.ctx.run_ui(input, |ui| show(ui, &mut self.log, false));
            out.textures_delta.clear();
            out
        }

        fn copy(&mut self) -> Option<String> {
            let out = self.frame(vec![Event::Copy]);
            out.platform_output
                .commands
                .into_iter()
                .find_map(|c| match c {
                    egui::OutputCommand::CopyText(text) => Some(text),
                    _ => None,
                })
        }
    }

    fn log_text(out: &egui::FullOutput) -> egui::epaint::TextShape {
        let find = |s: &egui::epaint::ClippedShape| match &s.shape {
            egui::Shape::Text(t) if t.galley.text().starts_with("[") => Some(t.clone()),
            _ => None,
        };
        out.shapes.iter().find_map(find).expect("log text")
    }

    #[test]
    fn long_entries_wrap_inside_the_panel() {
        let mut console = Console::new();
        console.log.push(LogLevel::Info, "word ".repeat(60));
        console.log.push(LogLevel::Error, "x".repeat(300));
        console.frame(vec![]);
        let text = log_text(&console.frame(vec![]));
        assert!(text.galley.rows.len() > 6);
        assert!(text.visual_bounding_rect().right() <= WIDTH);
    }

    #[test]
    fn selection_spans_entries_and_stays_on_its_text() {
        let mut console = Console::new();
        for word in ["first", "second", "third"] {
            console.log.push(LogLevel::Info, word.into());
        }
        console.frame(vec![]);
        let text = log_text(&console.frame(vec![]));
        let at = |word: &str| {
            let index = text.galley.text().find(word).unwrap();
            let rect = text.galley.pos_from_cursor(CCursor::new(index));
            rect.center() + text.pos.to_vec2()
        };
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        let (from, to) = (at("second"), at("third"));
        console.frame(vec![Event::PointerMoved(from), button(from, true)]);
        console.frame(vec![Event::PointerMoved(to)]);
        console.frame(vec![button(to, false)]);
        let copied = console.copy().expect("copied text");
        assert!(copied.starts_with("second\n["), "{copied:?}");
        assert!(copied.ends_with("INF "), "{copied:?}");

        // New entries, and an older one being dropped, leave it where it was.
        console.log.push(LogLevel::Info, "fourth".into());
        console.log.logs.pop_front();
        assert_eq!(console.copy(), Some(copied));

        // Its own entry is gone: nothing is left to copy.
        console.log.logs.pop_front();
        assert_eq!(console.copy(), None);
    }
}
