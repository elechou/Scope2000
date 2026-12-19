//! "Add Variables from Text": paste notes or an AI-written checklist, press
//! Match, and every variable the text mentions lights up in the theme blue.
//! Click a highlighted name (in the text or in the list under it) to leave it
//! out, then add the rest to the end of the Dataframe in one go.
//!
//! A floating, shadow-free window like the Script Runner, so the table it
//! fills stays visible behind it. Opened from a Dataframe's Selection panel.

use std::collections::HashSet;
use std::ops::Range;

use eframe::egui;
use egui_tiles::TileId;

use crate::theme;
use crate::variable::InspectorState;
use crate::variable::text_match::{Mention, NameIndex, TextMatches};
use crate::wave::pane::{PaneKind, ViewPane};

const GAP: f32 = 6.0;
const CHIP_PADDING: egui::Vec2 = egui::vec2(7.0, 3.0);
const CHIP_SPACING: f32 = 4.0;
/// The matched-variable list grows with its content up to this height, then
/// scrolls, so a long checklist cannot squeeze the text out of the window.
const CHIPS_MAX_HEIGHT: f32 = 96.0;
/// Longest pane name shown in full on the Add button.
const TARGET_NAME_CHARS: usize = 24;
/// Members listed in a struct mention's tooltip before "+N more".
const TOOLTIP_NAMES: usize = 8;

/// What the Add button will do with a matched name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    /// Will be added (theme blue).
    Included,
    /// Matched, but left out by the operator.
    Excluded,
    /// Already a row of the target table; nothing to add.
    Present,
}

/// The outcome of the last Match, valid only for the exact text it ran on.
struct Review {
    /// Snapshot of the matched text. Mention ranges index into it, so they
    /// are only used while the editor still holds the same text.
    text: String,
    found: TextMatches,
    /// Parallel to `found.vars`.
    included: Vec<bool>,
}

impl Review {
    fn mention_mark(&self, mention: &Mention, present: &[bool]) -> Mark {
        let mut addable = mention.vars.iter().filter(|&&var| !present[var]).peekable();
        if addable.peek().is_none() {
            Mark::Present
        } else if addable.any(|&var| self.included[var]) {
            Mark::Included
        } else {
            Mark::Excluded
        }
    }

    fn var_mark(&self, var: usize, present: &[bool]) -> Mark {
        if present[var] {
            Mark::Present
        } else if self.included[var] {
            Mark::Included
        } else {
            Mark::Excluded
        }
    }

    /// Clicking a mention flips everything it stands for at once.
    fn toggle_mention(&mut self, mention: usize, present: &[bool]) {
        let include = self.mention_mark(&self.found.mentions[mention], present) != Mark::Included;
        for &var in &self.found.mentions[mention].vars {
            if !present[var] {
                self.included[var] = include;
            }
        }
    }

    fn mention_at_char(&self, char_index: usize) -> Option<usize> {
        let after = self
            .found
            .mentions
            .partition_point(|m| m.chars.start <= char_index);
        let candidate = after.checked_sub(1)?;
        self.found.mentions[candidate]
            .chars
            .contains(&char_index)
            .then_some(candidate)
    }
}

/// Reported to the caller when the operator pressed Add.
pub struct Imported {
    pub pane_name: String,
    pub added: usize,
}

#[derive(Default)]
pub struct TextImportState {
    /// Dataframe the window adds to; `None` while the window is closed.
    target: Option<TileId>,
    /// Kept across close/reopen so a half-reviewed paste is not lost.
    text: String,
    review: Option<Review>,
    /// Content height of the matched-variable list, measured last frame.
    chips_height: f32,
    /// One-shot: put the caret in the editor and raise the window.
    just_opened: bool,
    /// One-shot: Match was pressed; run it before the next frame lays out.
    match_requested: bool,
}

impl TextImportState {
    /// Open the window for `tile_id` (or retarget and raise it if it is
    /// already open).
    pub fn open_for(&mut self, tile_id: TileId) {
        self.target = Some(tile_id);
        self.just_opened = true;
    }

    /// Close the window. The pasted text stays for the next time it opens;
    /// the match does not, since it describes one catalog's variables.
    pub fn close(&mut self) {
        self.target = None;
        self.review = None;
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        tree: &mut egui_tiles::Tree<ViewPane>,
        inspector: &InspectorState,
    ) -> Option<Imported> {
        let tile_id = self.target?;
        let Some(egui_tiles::Tile::Pane(pane)) = tree.tiles.get_mut(tile_id) else {
            // The table was closed while the window was open.
            self.target = None;
            return None;
        };
        if pane.kind != PaneKind::Dataframe {
            self.target = None;
            return None;
        }

        let window_id = egui::Id::unique("text_import_window");
        if self.just_opened {
            ctx.move_to_top(egui::LayerId::new(egui::Order::Middle, window_id));
        }
        let default_size = egui::vec2(560.0, 440.0);
        let screen = ctx.content_rect();
        let frame = egui::Frame::window(&ctx.global_style())
            .fill(theme::BG_PANEL)
            // No drop shadow: the table being filled sits right behind.
            .shadow(egui::epaint::Shadow::NONE);
        let mut open = true;
        let mut imported = None;
        egui::Window::new("Add Variables from Text")
            .id(window_id)
            .open(&mut open)
            .frame(frame)
            .default_pos(screen.center() - default_size * 0.5)
            .default_size(default_size)
            .min_size([400.0, 240.0])
            .resizable(true)
            .collapsible(false)
            .show(ctx, |ui| {
                imported = self.contents(ui, pane, inspector);
            });
        self.just_opened = false;

        if imported.is_some() {
            // Done: the next paste starts from a clean window.
            self.text.clear();
            self.review = None;
            self.target = None;
        } else if !open {
            self.target = None;
        }
        imported
    }

    fn contents(
        &mut self,
        ui: &mut egui::Ui,
        pane: &mut ViewPane,
        inspector: &InspectorState,
    ) -> Option<Imported> {
        if std::mem::take(&mut self.match_requested) {
            let found = NameIndex::new(&inspector.descriptors).find(&self.text);
            let included = found.vars.iter().map(|var| var.confident).collect();
            self.review = Some(Review {
                text: self.text.clone(),
                found,
                included,
            });
        }
        // A review of other text says nothing about this one (the editor is
        // the only writer, but stay correct if that ever changes).
        if self.review.as_ref().is_some_and(|r| r.text != self.text) {
            self.review = None;
        }

        let in_table: HashSet<&str> = pane.series.iter().map(|s| s.var_name.as_str()).collect();
        let present: Vec<bool> = self.review.as_ref().map_or_else(Vec::new, |review| {
            review
                .found
                .vars
                .iter()
                .map(|var| in_table.contains(var.name.as_str()))
                .collect()
        });
        drop(in_table);
        let has_vars = !present.is_empty();

        // Partition the window by exact rects (editor / matched list /
        // footer) and claim precisely that space: content that asks for more
        // than it is given makes a resizable window creep taller every frame.
        let avail = ui.available_rect_before_wrap();
        let footer_rect = egui::Rect::from_min_max(
            egui::pos2(avail.min.x, avail.max.y - theme::ACTION_BUTTON_HEIGHT),
            avail.max,
        );
        let chips_bottom = footer_rect.min.y - GAP;
        let chips_height = if has_vars {
            self.chips_height.clamp(chip_height(ui), CHIPS_MAX_HEIGHT)
        } else {
            0.0
        };
        let chips_rect = egui::Rect::from_min_max(
            egui::pos2(avail.min.x, chips_bottom - chips_height),
            egui::pos2(avail.max.x, chips_bottom),
        );
        let editor_bottom = if has_vars {
            chips_rect.min.y - GAP
        } else {
            chips_bottom
        };
        let editor_rect = egui::Rect::from_min_max(
            avail.min,
            egui::pos2(avail.max.x, editor_bottom.max(avail.min.y + 40.0)),
        );

        let mut editor_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(editor_rect)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        editor_ui.set_clip_rect(editor_rect.intersect(ui.clip_rect()));
        self.editor(&mut editor_ui, &present);

        if has_vars {
            let mut chips_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(chips_rect)
                    .layout(egui::Layout::top_down(egui::Align::Min)),
            );
            chips_ui.set_clip_rect(chips_rect.intersect(ui.clip_rect()));
            self.chips(&mut chips_ui, &present);
        }

        let mut footer_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(footer_rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        let imported = self.footer(&mut footer_ui, pane, inspector, &present);
        ui.advance_cursor_after_rect(avail);
        imported
    }

    fn editor(&mut self, ui: &mut egui::Ui, present: &[bool]) {
        let rect = ui.max_rect();
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(4), theme::BG_BODY);

        let Self {
            text,
            review,
            just_opened,
            ..
        } = self;
        let font_id = egui::TextStyle::Body.resolve(ui.style());
        let row_height = ui.text_style_height(&egui::TextStyle::Body);
        let margin = egui::Margin::symmetric(8, 6);
        // Fill the surface so a click anywhere on it lands in the editor.
        let margin_y = f32::from(margin.top) + f32::from(margin.bottom);
        let desired_rows = (((rect.height() - margin_y) / row_height).floor() as usize).max(2);

        // (byte range, mark) per mention, for the layouter.
        let marks: Vec<(Range<usize>, Mark)> = review.as_ref().map_or_else(Vec::new, |review| {
            review
                .found
                .mentions
                .iter()
                .map(|m| (m.bytes.clone(), review.mention_mark(m, present)))
                .collect()
        });
        let reviewed_text = review.as_ref().map(|r| r.text.as_str());
        let mut layouter = |ui: &egui::Ui, buf: &dyn egui::TextBuffer, wrap_width: f32| {
            // An edit reaches the layouter before the stale review is
            // dropped; its byte ranges must not be applied to other text.
            let marks: &[(Range<usize>, Mark)] = if reviewed_text == Some(buf.as_str()) {
                &marks
            } else {
                &[]
            };
            let job = highlight_job(buf.as_str(), marks, &font_id, wrap_width);
            ui.fonts_mut(|fonts| fonts.layout_job(job))
        };

        let output = egui::ScrollArea::vertical()
            .id_salt("text_import_editor_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::TextEdit::multiline(text)
                    .id(egui::Id::unique("text_import_editor"))
                    // The painted surface above is the editor background.
                    .frame(egui::Frame::new().inner_margin(margin))
                    .desired_width(f32::INFINITY)
                    .desired_rows(desired_rows)
                    .hint_text(
                        "Paste notes or instructions that mention variable names, \
                         then press Match.",
                    )
                    .layouter(&mut layouter)
                    .show(ui)
            })
            .inner;

        if *just_opened {
            output.response.request_focus();
        }
        if output.response.changed() {
            *review = None;
            return;
        }
        let Some(review) = review else {
            return;
        };

        // Highlighted names are click targets inside an ordinary text editor.
        let hovered = output
            .response
            .hover_pos()
            .and_then(|pos| char_at(&output.galley, pos - output.galley_pos))
            .and_then(|char_index| review.mention_at_char(char_index));
        let Some(mention) = hovered else {
            return;
        };
        let mark = review.mention_mark(&review.found.mentions[mention], present);
        if mark != Mark::Present {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            if output.response.clicked() {
                review.toggle_mention(mention, present);
                return;
            }
        }
        let vars = &review.found.mentions[mention].vars;
        output
            .response
            .response
            .clone()
            .on_hover_ui_at_pointer(|ui| {
                for &var in vars.iter().take(TOOLTIP_NAMES) {
                    ui.label(egui::RichText::new(&review.found.vars[var].name).monospace());
                }
                if vars.len() > TOOLTIP_NAMES {
                    ui.weak(format!("+{} more", vars.len() - TOOLTIP_NAMES));
                }
                ui.weak(match mark {
                    Mark::Included => "Click to leave out",
                    Mark::Excluded => "Click to include",
                    Mark::Present => "Already in this table",
                });
            });
    }

    fn chips(&mut self, ui: &mut egui::Ui, present: &[bool]) {
        let Some(review) = &mut self.review else {
            return;
        };
        let content_height = egui::ScrollArea::vertical()
            .id_salt("text_import_chips_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::Vec2::splat(CHIP_SPACING);
                    for var in 0..review.found.vars.len() {
                        let mark = review.var_mark(var, present);
                        if chip(ui, &review.found.vars[var].name, mark).clicked() {
                            review.included[var] = !review.included[var];
                        }
                    }
                })
                .response
                .rect
                .height()
            })
            .inner;
        if (content_height - self.chips_height).abs() > 0.5 {
            // The list's slot is sized from last frame's measurement.
            self.chips_height = content_height;
            ui.ctx().request_repaint();
        }
    }

    fn footer(
        &mut self,
        ui: &mut egui::Ui,
        pane: &mut ViewPane,
        inspector: &InspectorState,
        present: &[bool],
    ) -> Option<Imported> {
        let has_catalog = !inspector.descriptors.is_empty();
        let can_match = has_catalog && !self.text.trim().is_empty();
        if theme::action_button(ui, "Match", theme::WIDGET_BG, can_match) {
            // Applied at the top of the next frame, so everything laid out
            // in this one keeps describing the review it was built from.
            self.match_requested = true;
            ui.ctx().request_repaint();
        }

        let to_add: Vec<String> = self.review.as_ref().map_or_else(Vec::new, |review| {
            review
                .found
                .vars
                .iter()
                .enumerate()
                .filter(|&(var, _)| review.var_mark(var, present) == Mark::Included)
                .map(|(_, var)| var.name.clone())
                // The catalog may have been replaced since the match.
                .filter(|name| inspector.has_variable(name))
                .collect()
        });

        let target = shorten(&pane.name, TARGET_NAME_CHARS);
        let add_label = if to_add.is_empty() {
            format!("Add to {target}")
        } else {
            format!("Add {} to {target}", to_add.len())
        };
        let add_width = button_width(ui, &add_label);
        let status_width =
            (ui.available_width() - add_width - ui.spacing().item_spacing.x).max(0.0);
        let (status, status_hint) = self.status(has_catalog, present);
        ui.allocate_ui_with_layout(
            egui::vec2(status_width, ui.available_height()),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.set_min_width(status_width);
                let label = ui.add(
                    egui::Label::new(egui::RichText::new(status).color(theme::TEXT_SUBDUED))
                        .truncate(),
                );
                if let Some(hint) = status_hint {
                    label.on_hover_text(hint);
                }
            },
        );

        let can_add = !to_add.is_empty();
        let color = if can_add {
            theme::GREEN
        } else {
            theme::WIDGET_BG
        };
        if theme::action_button(ui, &add_label, color, can_add) {
            let added = crate::wave::tiles::append_dataframe_vars(pane, &to_add);
            return Some(Imported {
                pane_name: pane.name.clone(),
                added,
            });
        }
        None
    }

    /// Footer summary and, when there is more to say, its hover text.
    fn status(&self, has_catalog: bool, present: &[bool]) -> (String, Option<String>) {
        if !has_catalog {
            return ("No variables loaded".to_owned(), None);
        }
        let Some(review) = &self.review else {
            return (String::new(), None);
        };
        let found = review.found.vars.len();
        let ambiguous = &review.found.ambiguous;
        let mut parts = Vec::new();
        let mut hint = None;
        if found == 0 {
            parts.push("No variable names found".to_owned());
        } else {
            let in_table = present.iter().filter(|&&p| p).count();
            let selected = (0..found)
                .filter(|&var| review.var_mark(var, present) == Mark::Included)
                .count();
            parts.push(format!("{found} found"));
            parts.push(format!("{selected} selected"));
            if in_table > 0 {
                parts.push(format!("{in_table} already in table"));
            }
        }
        if !ambiguous.is_empty() {
            parts.push(format!("{} ambiguous", ambiguous.len()));
            hint = Some(format!(
                "Fits more than one variable, so left unmatched: {}",
                ambiguous.join(", ")
            ));
        }
        (parts.join(" · "), hint)
    }
}

/// The editor text with every mention coloured by what Add will do with it.
fn highlight_job(
    text: &str,
    marks: &[(Range<usize>, Mark)],
    font_id: &egui::FontId,
    wrap_width: f32,
) -> egui::text::LayoutJob {
    let format = |mark: Option<Mark>| {
        let mut format = egui::TextFormat {
            font_id: font_id.clone(),
            color: theme::TEXT_DEFAULT,
            ..Default::default()
        };
        match mark {
            Some(Mark::Included) => {
                format.background = theme::SELECT_BG;
                format.color = theme::TEXT_STRONG;
            }
            Some(Mark::Excluded) => {
                format.background = theme::WIDGET_HOVER;
                format.color = theme::TEXT_SUBDUED;
            }
            Some(Mark::Present) => {
                format.underline = egui::Stroke::new(1.0_f32, theme::TEXT_SUBDUED);
            }
            None => {}
        }
        format
    };

    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = wrap_width;
    let mut at = 0;
    for (range, mark) in marks {
        if range.start > at {
            job.append(&text[at..range.start], 0.0, format(None));
        }
        job.append(&text[range.clone()], 0.0, format(Some(*mark)));
        at = range.end;
    }
    if at < text.len() {
        job.append(&text[at..], 0.0, format(None));
    }
    job
}

/// Index of the char painted under `pos` (galley coordinates), if any.
/// Unlike `Galley::cursor_from_pos` this does not snap to the nearest
/// character: empty space beside or below the text is not a hit.
fn char_at(galley: &egui::Galley, pos: egui::Vec2) -> Option<usize> {
    let mut row_start = 0;
    for row in &galley.rows {
        let rect = row.rect();
        if rect.y_range().contains(pos.y) {
            let x = pos.x - row.pos.x;
            return row
                .glyphs
                .iter()
                .position(|glyph| glyph.pos.x <= x && x < glyph.pos.x + glyph.advance_width)
                .map(|column| row_start + column);
        }
        row_start += row.glyphs.len() + usize::from(row.ends_with_newline);
    }
    None
}

fn chip_height(ui: &egui::Ui) -> f32 {
    ui.text_style_height(&egui::TextStyle::Monospace) + CHIP_PADDING.y * 2.0
}

/// One matched variable in the list under the text. Click toggles it, except
/// for names the table already has.
fn chip(ui: &mut egui::Ui, name: &str, mark: Mark) -> egui::Response {
    let font_id = egui::TextStyle::Monospace.resolve(ui.style());
    let galley = ui
        .painter()
        .layout_no_wrap(name.to_owned(), font_id, egui::Color32::PLACEHOLDER);
    let size = egui::vec2(galley.size().x + CHIP_PADDING.x * 2.0, chip_height(ui));
    let sense = if mark == Mark::Present {
        egui::Sense::hover()
    } else {
        egui::Sense::click()
    };
    let (rect, response) = ui.allocate_exact_size(size, sense);

    if ui.is_rect_visible(rect) {
        let hovered = response.hovered();
        let radius = egui::CornerRadius::same(4);
        let text_color = match mark {
            Mark::Included => {
                let fill = if hovered {
                    theme::mix_color(theme::SELECT_BG, egui::Color32::WHITE, 0.12)
                } else {
                    theme::SELECT_BG
                };
                ui.painter().rect_filled(rect, radius, fill);
                theme::TEXT_STRONG
            }
            Mark::Excluded => {
                let fill = if hovered {
                    theme::WIDGET_HOVER
                } else {
                    theme::WIDGET_BG
                };
                ui.painter().rect_filled(rect, radius, fill);
                if hovered {
                    theme::TEXT_DEFAULT
                } else {
                    theme::TEXT_SUBDUED
                }
            }
            Mark::Present => {
                ui.painter().rect_stroke(
                    rect,
                    radius,
                    egui::Stroke::new(1.0_f32, theme::SEPARATOR),
                    egui::StrokeKind::Inside,
                );
                theme::TEXT_SUBDUED
            }
        };
        let text_pos = egui::pos2(
            rect.left() + CHIP_PADDING.x,
            rect.center().y - galley.size().y * 0.5,
        );
        ui.painter().galley(text_pos, galley, text_color);
    }

    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::Role::CheckBox,
            mark != Mark::Present,
            mark == Mark::Included,
            name,
        )
    });
    match mark {
        Mark::Present => response.on_hover_text("Already in this table"),
        _ => response.on_hover_cursor(egui::CursorIcon::PointingHand),
    }
}

/// Width `theme::action_button` gives a label.
fn button_width(ui: &egui::Ui, label: &str) -> f32 {
    let font_id = egui::TextStyle::Button.resolve(ui.style());
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font_id, egui::Color32::PLACEHOLDER);
    galley.size().x + ui.spacing().button_padding.x * 2.0
}

fn shorten(name: &str, max_chars: usize) -> String {
    if name.chars().count() <= max_chars {
        return name.to_owned();
    }
    let head: String = name.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{head}…")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::VarDescriptor;
    use crate::variable::test_support::param;
    use crate::wave::pane;
    use egui::{Event, pos2, vec2};

    const SCREEN: egui::Vec2 = vec2(1000.0, 700.0);

    const PROJECT: &[&str] = &[
        "rotor_position_abz",
        "refCurrent_uvw.u",
        "refCurrent_uvw.v",
        "refCurrent_uvw.w",
        "satActive",
        "satExcessU",
        "satExcessV",
        "satExcessW",
        "switchDuty.dutyU",
        "dutyLimitCmd",
        "thetaAdvCounts",
    ];

    const NOTES: &str = "1-2\trotor_position_abz, refCurrent_uvw\n\
        6\tsatActive\t0/1\n\
        7-9\tsatExcessU, satExcessV, satExcessW\n\
        10\tswitchDuty.dutyU, compare with dutyLimitCmd\n\
        11\tthetaAdvCounts and speedFiltered";

    struct Bench {
        ctx: egui::Context,
        tree: egui_tiles::Tree<ViewPane>,
        tile_id: TileId,
        inspector: InspectorState,
        state: TextImportState,
        imported: Option<Imported>,
        /// Frame clock, so hover delays can be waited out.
        time: f64,
    }

    impl Bench {
        fn new() -> Self {
            let ctx = egui::Context::default();
            theme::setup_fonts_and_icons(&ctx);
            theme::apply_theme(&ctx);

            let vars: Vec<VarDescriptor> = PROJECT.iter().map(|name| param(*name)).collect();
            let mut inspector = InspectorState::default();
            inspector.set_descriptors(vars.to_vec());

            let mut tiles = egui_tiles::Tiles::default();
            let mut table = ViewPane::new("Dataframe 1", PaneKind::Dataframe);
            table.add_series("satActive".into(), pane::default_color(0));
            let tile_id = tiles.insert_pane(table);
            let root = tiles.insert_tab_tile(vec![tile_id]);
            let tree = egui_tiles::Tree::new(egui::Id::unique("text_import_test"), root, tiles);

            Self {
                ctx,
                tree,
                tile_id,
                inspector,
                state: TextImportState::default(),
                imported: None,
                time: 0.0,
            }
        }

        fn frame(&mut self, events: Vec<Event>) -> egui::FullOutput {
            self.time += 1.0 / 60.0;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(pos2(0.0, 0.0), SCREEN)),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let Self {
                ctx,
                tree,
                inspector,
                state,
                imported,
                ..
            } = self;
            let mut out = ctx.run_ui(input, |ui| {
                if let Some(done) = state.show(ui.ctx(), tree, inspector) {
                    *imported = Some(done);
                }
            });
            out.textures_delta.clear();
            out
        }

        /// Let layout that depends on last frame's measurements settle.
        fn settle(&mut self) -> egui::FullOutput {
            self.frame(vec![]);
            self.frame(vec![]);
            self.frame(vec![])
        }

        fn click(&mut self, pos: egui::Pos2) {
            let button = |pressed| Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            self.frame(vec![Event::PointerMoved(pos)]);
            self.frame(vec![button(true)]);
            self.frame(vec![button(false)]);
        }

        fn series(&self) -> Vec<&str> {
            let Some(egui_tiles::Tile::Pane(pane)) = self.tree.tiles.get(self.tile_id) else {
                panic!("pane missing");
            };
            pane.series.iter().map(|s| s.var_name.as_str()).collect()
        }

        fn included(&self) -> Vec<&str> {
            let review = self.state.review.as_ref().expect("matched");
            review
                .found
                .vars
                .iter()
                .zip(&review.included)
                .filter(|&(_, &on)| on)
                .map(|(var, _)| var.name.as_str())
                .collect()
        }
    }

    /// Centre of the first text shape whose whole text is `label`.
    fn find_text(out: &egui::FullOutput, label: &str) -> Option<egui::Pos2> {
        out.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == label => {
                Some(t.visual_bounding_rect().center())
            }
            _ => None,
        })
    }

    /// Screen position of the middle of `needle` inside the editor text.
    fn find_in_editor(out: &egui::FullOutput, text: &str, needle: &str) -> egui::Pos2 {
        let byte = text.find(needle).expect("needle in text");
        let target = text[..byte].chars().count() + needle.chars().count() / 2;
        out.shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == text => {
                    let mut row_start = 0;
                    for row in &t.galley.rows {
                        if target < row_start + row.glyphs.len() {
                            let glyph = &row.glyphs[target - row_start];
                            return Some(
                                t.pos
                                    + row.pos.to_vec2()
                                    + vec2(
                                        glyph.pos.x + glyph.advance_width * 0.5,
                                        row.size.y * 0.5,
                                    ),
                            );
                        }
                        row_start += row.glyphs.len() + usize::from(row.ends_with_newline);
                    }
                    None
                }
                _ => None,
            })
            .expect("editor galley")
    }

    #[test]
    fn paste_match_deselect_and_add() {
        let mut bench = Bench::new();
        bench.state.open_for(bench.tile_id);
        bench.settle();

        // The editor takes focus on open, so a paste lands in it.
        bench.frame(vec![Event::Paste(NOTES.to_owned())]);
        assert_eq!(bench.state.text, NOTES);
        let out = bench.settle();
        assert!(bench.state.review.is_none(), "nothing matched before Match");

        bench.click(find_text(&out, "Match").expect("Match button"));
        let out = bench.settle();
        assert_eq!(
            bench.included(),
            [
                "rotor_position_abz",
                "refCurrent_uvw.u",
                "refCurrent_uvw.v",
                "refCurrent_uvw.w",
                "satActive",
                "satExcessU",
                "satExcessV",
                "satExcessW",
                "switchDuty.dutyU",
                "dutyLimitCmd",
                "thetaAdvCounts",
            ]
        );
        // satActive is already a row, so ten remain to add.
        assert!(find_text(&out, "Add 10 to Dataframe 1").is_some());
        assert!(find_text(&out, "11 found · 10 selected · 1 already in table").is_some());

        // Click a highlighted name in the text: it is left out.
        bench.click(find_in_editor(&out, NOTES, "dutyLimitCmd"));
        assert!(!bench.included().contains(&"dutyLimitCmd"));
        assert_eq!(
            bench.state.text, NOTES,
            "clicking a name must not edit the text"
        );

        // A struct mention toggles all its members; clicking again restores.
        bench.click(find_in_editor(&out, NOTES, "refCurrent_uvw"));
        assert!(!bench.included().iter().any(|n| n.starts_with("refCurrent")));
        bench.click(find_in_editor(&out, NOTES, "refCurrent_uvw"));
        assert_eq!(
            bench
                .included()
                .iter()
                .filter(|n| n.starts_with("refCurrent"))
                .count(),
            3
        );

        // Plain text between names is not a click target.
        bench.click(find_in_editor(&out, NOTES, "compare"));
        assert_eq!(bench.included().len(), 10);

        // Click a chip in the list: same effect for a single variable.
        let out = bench.settle();
        bench.click(find_text(&out, "refCurrent_uvw.w").expect("chip"));
        assert!(!bench.included().contains(&"refCurrent_uvw.w"));

        // A name the table already has cannot be toggled.
        bench.click(find_in_editor(&out, NOTES, "satActive"));
        bench.click(find_text(&out, "satActive").expect("chip"));
        assert!(bench.included().contains(&"satActive"));

        let out = bench.settle();
        bench.click(find_text(&out, "Add 8 to Dataframe 1").expect("Add button"));
        assert_eq!(
            bench.series(),
            [
                "satActive",
                "rotor_position_abz",
                "refCurrent_uvw.u",
                "refCurrent_uvw.v",
                "satExcessU",
                "satExcessV",
                "satExcessW",
                "switchDuty.dutyU",
                "thetaAdvCounts",
            ]
        );
        let imported = bench.imported.take().expect("import reported");
        assert_eq!(
            (imported.added, imported.pane_name.as_str()),
            (8, "Dataframe 1")
        );

        // The window closes and is empty the next time it opens.
        assert!(bench.state.target.is_none());
        assert!(bench.state.text.is_empty());
        let out = bench.settle();
        assert!(find_text(&out, "Match").is_none());
    }

    #[test]
    fn resting_on_a_name_explains_what_it_stands_for() {
        let mut bench = Bench::new();
        bench.state.open_for(bench.tile_id);
        bench.settle();
        bench.frame(vec![Event::Paste(NOTES.to_owned())]);
        let out = bench.settle();
        bench.click(find_text(&out, "Match").expect("Match button"));
        let out = bench.settle();

        let rest_on = |bench: &mut Bench, needle: &str| {
            // Long enough after the last click that egui no longer treats
            // the pointer as resting where it just clicked.
            bench.time += 1.0;
            bench.frame(vec![Event::PointerMoved(pos2(1.0, 1.0))]);
            bench.frame(vec![Event::PointerMoved(find_in_editor(
                &out, NOTES, needle,
            ))]);
            bench.time += 2.0;
            bench.settle()
        };

        // The text says `refCurrent_uvw`; the tooltip lists what gets added.
        let tip = rest_on(&mut bench, "refCurrent_uvw");
        for line in ["refCurrent_uvw.u", "refCurrent_uvw.v", "refCurrent_uvw.w"] {
            // Once as a chip, once in the tooltip.
            let shown = tip
                .shapes
                .iter()
                .filter(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == line))
                .count();
            assert_eq!(shown, 2, "{line}");
        }
        assert!(find_text(&tip, "Click to leave out").is_some());

        let tip = rest_on(&mut bench, "satActive");
        assert!(find_text(&tip, "Already in this table").is_some());

        let tip = rest_on(&mut bench, "compare");
        assert!(find_text(&tip, "Click to leave out").is_none());
        assert!(find_text(&tip, "Already in this table").is_none());
    }

    #[test]
    fn editing_after_match_drops_the_highlights() {
        let mut bench = Bench::new();
        bench.state.open_for(bench.tile_id);
        bench.settle();
        bench.frame(vec![Event::Paste("satExcessU".to_owned())]);
        let out = bench.settle();
        bench.click(find_text(&out, "Match").expect("Match button"));
        let out = bench.settle();
        assert_eq!(bench.included(), ["satExcessU"]);

        // Back into the editor (empty space under the text puts the caret at
        // the end) and keep typing: the identifier is now a different one,
        // so the old match no longer applies.
        bench.click(find_in_editor(&out, "satExcessU", "U") + vec2(120.0, 60.0));
        assert_eq!(
            bench.included(),
            ["satExcessU"],
            "empty space is not a name"
        );
        bench.frame(vec![Event::Text("x".to_owned())]);
        assert_eq!(bench.state.text, "satExcessUx");
        assert!(bench.state.review.is_none());
        let out = bench.settle();
        assert!(find_text(&out, "Add to Dataframe 1").is_some());
    }

    #[test]
    fn window_keeps_its_size_and_closes_with_its_table() {
        let mut bench = Bench::new();
        bench.state.open_for(bench.tile_id);
        let window_rect = |bench: &Bench| {
            bench
                .ctx
                .memory(|m| m.area_rect(egui::Id::unique("text_import_window")))
                .expect("window")
        };
        bench.settle();
        let before = window_rect(&bench);

        bench.frame(vec![Event::Paste(NOTES.to_owned())]);
        let out = bench.settle();
        bench.click(find_text(&out, "Match").expect("Match button"));
        for _ in 0..20 {
            bench.frame(vec![]);
        }
        assert_eq!(window_rect(&bench), before, "window must not creep");

        // Closing the table closes the window; the pasted text survives.
        bench.tree.tiles.remove(bench.tile_id);
        bench.frame(vec![]);
        assert!(bench.state.target.is_none());
        assert_eq!(bench.state.text, NOTES);
    }
}
