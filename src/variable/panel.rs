use std::cell::Cell;
use std::time::Duration;

use eframe::egui;
use egui_extras::{Column, TableBuilder};

use crate::theme;
use crate::wave::dnd::{self, DragSource, DragSurface, DropAction, VarDragPayload};

use super::history::{parse_finite_f64, record_write_history};
use super::{DescriptorEntry, InspectorState, InspectorView, VALUE_FLASH_DURATION, WatchEntry};

mod state_popup;

// Nerd Font glyphs used by the Variable panels.
const ICON_CHECK: &str = "\u{f00c}";
const ICON_TRASH: &str = "\u{f1f8}";
const HISTORY_BOOK_LABEL: &str = "\u{f1da} History Book";
const VARMAP_TRASH_HEIGHT: f32 = 34.0;
const VARMAP_TRASH_MARGIN: f32 = 6.0;
const VARMAP_TRASH_RADIUS: u8 = 6;
/// Gap between the trash glyph and its label.
const VARMAP_TRASH_ICON_GAP: f32 = 6.0;
const VAR_CTRL_MIN_TEXT_COL_W: f32 = 40.0;
const VALUE_SIGNIFICANT_DIGITS: usize = 6;
const VALUE_POPUP_WIDTH: f32 = 220.0;
const VALUE_POPUP_GAP: f32 = 10.0;
const VALUE_POPUP_HISTORY_MAX_HEIGHT: f32 = 140.0;
const VAR_PICKER_MIN_WIDTH: f32 = 260.0;
const VAR_PICKER_MAX_WIDTH: f32 = 420.0;
const VAR_PICKER_MAX_HEIGHT: f32 = 260.0;
const VAR_PICKER_GAP: f32 = 2.0;

/// Empty placeholder rows always rendered below the last populated row.
pub(crate) const TRAILING_EMPTY_ROWS: usize = 2;
/// Minimum number of rows displayed by default in Variable Controller.
const VAR_CTRL_DEFAULT_ROWS: usize = 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum VarPickerOwner {
    VariableController,
    /// A Dataframe pane and its column.
    Dataframe(egui_tiles::TileId, usize),
    /// The "+" button of a pane in the Wave Layout list.
    WaveLayout(egui_tiles::TileId),
}

#[derive(Clone, Debug)]
struct ActiveVarPicker {
    owner: VarPickerOwner,
    row_index: usize,
    filter: String,
    last_height: Option<f32>,
}

fn active_var_picker_id() -> egui::Id {
    egui::Id::unique("active_var_picker_state")
}

pub(crate) fn is_var_picker_open(
    ctx: &egui::Context,
    owner: &VarPickerOwner,
    row_index: usize,
) -> bool {
    ctx.data(|data| {
        data.get_temp::<ActiveVarPicker>(active_var_picker_id())
            .is_some_and(|p| &p.owner == owner && p.row_index == row_index)
    })
}

pub(crate) fn clear_var_picker(ctx: &egui::Context) {
    ctx.data_mut(|data| {
        data.remove::<ActiveVarPicker>(active_var_picker_id());
    });
}

/// Toggle the variable picker dropdown on `(owner, row_index)`.
/// Returns `true` if the picker was just opened, `false` if toggled closed.
pub(crate) fn toggle_var_picker(
    ctx: &egui::Context,
    owner: VarPickerOwner,
    row_index: usize,
) -> bool {
    let already_open = is_var_picker_open(ctx, &owner, row_index);
    if already_open {
        clear_var_picker(ctx);
        false
    } else {
        ctx.data_mut(|data| {
            data.insert_temp(
                active_var_picker_id(),
                ActiveVarPicker {
                    owner,
                    row_index,
                    filter: String::new(),
                    last_height: None,
                },
            );
        });
        true
    }
}

fn text_width(ui: &egui::Ui, text: &str, font_id: &egui::FontId, color: egui::Color32) -> f32 {
    ui.painter()
        .layout_no_wrap(text.to_owned(), font_id.clone(), color)
        .size()
        .x
}

fn truncate_from_start_to_width(
    ui: &egui::Ui,
    text: &str,
    font_id: &egui::FontId,
    color: egui::Color32,
    max_width: f32,
) -> String {
    if max_width <= 0.0 || text.is_empty() {
        return String::new();
    }
    if text_width(ui, text, font_id, color) <= max_width {
        return text.to_owned();
    }

    let mut starts: Vec<usize> = text.char_indices().map(|(index, _)| index).collect();
    starts.push(text.len());
    let count = starts.len().saturating_sub(1);
    let tail_from = |tail_chars: usize| -> &str {
        let start = count.saturating_sub(tail_chars);
        &text[starts[start]..]
    };
    let marker = "...";
    let mut low = 0;
    let mut high = count;
    while low < high {
        let mid = (low + high).div_ceil(2);
        let candidate = format!("{marker}{}", tail_from(mid));
        if text_width(ui, &candidate, font_id, color) <= max_width {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    format!("{marker}{}", tail_from(low))
}

fn paint_left_centered_text(
    painter: &egui::Painter,
    left_center: egui::Pos2,
    text: &str,
    font_id: egui::FontId,
    color: egui::Color32,
    strikethrough: bool,
) {
    if strikethrough {
        let mut job = egui::text::LayoutJob::default();
        job.append(
            text,
            0.0,
            egui::TextFormat {
                font_id,
                color,
                strikethrough: egui::Stroke::new(1.0_f32, color),
                ..Default::default()
            },
        );
        let galley = painter.layout_job(job);
        let pos = egui::pos2(left_center.x, left_center.y - galley.size().y * 0.5);
        painter.galley(pos, galley, color);
    } else {
        painter.text(left_center, egui::Align2::LEFT_CENTER, text, font_id, color);
    }
}

/// How a table Variable cell presents the variable it names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NameKind {
    User,
    System,
    /// Not in the enumerated catalog.
    Missing,
}

impl NameKind {
    pub(crate) fn of(inspector: &InspectorState, descriptor_index: Option<usize>) -> Self {
        match descriptor_index {
            None => Self::Missing,
            Some(index) if inspector.is_system_variable_index(index) => Self::System,
            Some(_) => Self::User,
        }
    }
}

/// Interactive table Variable cell used by both Variable Controller and Dataframe.
/// Invisible at rest (ordinary table cell), highlights on hover / open picker,
/// and supports clicking to open the variable picker dropdown. A cell holding a
/// variable can also be dragged. `editable` is false while the project policy
/// protects the variable references.
pub(crate) fn table_name_cell(
    ui: &mut egui::Ui,
    name: Option<&str>,
    height: f32,
    open: bool,
    editable: bool,
    row_alpha: f32,
    kind: NameKind,
) -> egui::Response {
    let missing = kind == NameKind::Missing;
    let sense = if !editable {
        egui::Sense::hover()
    } else if name.is_some() {
        egui::Sense::click_and_drag()
    } else {
        egui::Sense::click()
    };
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width().max(0.0), height), sense);
    let mut truncated = false;
    if ui.is_rect_visible(rect) {
        let fill = if open {
            Some(theme::SELECT_BG.gamma_multiply(row_alpha))
        } else if response.is_pointer_button_down_on() {
            Some(theme::WIDGET_ACTIVE.gamma_multiply(row_alpha))
        } else if editable && response.hovered() {
            Some(theme::WIDGET_BG.gamma_multiply(row_alpha))
        } else {
            None
        };
        if let Some(fill) = fill {
            ui.painter().rect_filled(rect, 0.0, fill);
        }

        if let Some(name) = name {
            let color = if missing {
                theme::RED
            } else if open || editable && response.hovered() || response.is_pointer_button_down_on()
            {
                theme::TEXT_STRONG
            } else {
                theme::TEXT_DEFAULT
            }
            .gamma_multiply(row_alpha);
            let font_id = egui::TextStyle::Monospace.resolve(ui.style());
            let mut text_x = 8.0;
            if kind == NameKind::System {
                text_x += theme::paint_system_variable_badge(
                    ui,
                    rect.left_center() + egui::vec2(text_x, 0.0),
                    row_alpha,
                );
            }
            let max_text_w = (rect.width() - text_x - 8.0).max(0.0);
            let display = truncate_from_start_to_width(ui, name, &font_id, color, max_text_w);
            truncated = display != name;
            if !display.is_empty() {
                paint_left_centered_text(
                    ui.painter(),
                    rect.left_center() + egui::vec2(text_x, 0.0),
                    &display,
                    font_id,
                    color,
                    missing,
                );
            }
        }
    }
    let response = if editable && response.hovered() && !response.dragged() {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    };
    if let Some(name) = name
        && truncated
    {
        response.on_hover_text(name)
    } else {
        response
    }
}

fn variable_controller_min_text_width(flexible_w: f32) -> f32 {
    VAR_CTRL_MIN_TEXT_COL_W.min(flexible_w * 0.5)
}

fn clamp_variable_controller_name_width(name_w: f32, flexible_w: f32) -> f32 {
    if flexible_w <= 0.0 {
        return 0.0;
    }
    let min = variable_controller_min_text_width(flexible_w);
    let max = (flexible_w - min).max(min);
    name_w.clamp(min, max)
}

fn variable_controller_column_widths(ui: &egui::Ui, flexible_w: f32) -> [f32; 2] {
    let id = ui.scope_id().with("var_ctrl_name_width_v2");
    let default_name_w = flexible_w * 0.58;
    let name_w = ui
        .data_mut(|data| data.get_temp::<f32>(id))
        .unwrap_or(default_name_w);
    let name_w = clamp_variable_controller_name_width(name_w, flexible_w);
    let value_w = (flexible_w - name_w).max(0.0);
    [name_w, value_w]
}

fn show_variable_controller_resize_handle(
    ui: &mut egui::Ui,
    table_left: f32,
    table_top: f32,
    header_bottom: f32,
    table_bottom: f32,
    flexible_w: f32,
    name_w: f32,
) {
    let id = ui.scope_id().with("var_ctrl_name_width_v2");
    let handle_x = table_left + name_w;
    let line_rect = egui::Rect::from_min_max(
        egui::pos2(handle_x, table_top),
        egui::pos2(handle_x, table_bottom),
    )
    .expand(ui.style().interaction.resize_grab_radius_side);
    let response = ui.interact(
        line_rect,
        ui.scope_id().with("var_ctrl_resize_handle"),
        egui::Sense::click_and_drag(),
    );
    if response.dragged()
        && let Some(pointer) = ui.ctx().pointer_latest_pos()
    {
        let next = clamp_variable_controller_name_width(name_w + pointer.x - handle_x, flexible_w);
        ui.data_mut(|data| data.insert_temp(id, next));
        ui.ctx().request_repaint();
    }
    if response.hovered() || response.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeColumn);
    }
    theme::paint_table_column_divider(
        ui,
        handle_x,
        table_top,
        header_bottom,
        table_bottom,
        response.hovered(),
        response.dragged(),
    );
}

fn trim_decimal_zeros(mut text: String) -> String {
    if text.contains('.') {
        while text.ends_with('0') {
            text.pop();
        }
        if text.ends_with('.') {
            text.pop();
        }
    }
    if text == "-0" { "0".to_owned() } else { text }
}

fn trim_float_text(text: String) -> String {
    let Some(exp_pos) = text.find('e').or_else(|| text.find('E')) else {
        return trim_decimal_zeros(text);
    };
    let mantissa = trim_decimal_zeros(text[..exp_pos].to_owned());
    let exponent = text[exp_pos..].trim_start_matches('e');
    format!("{mantissa}e{exponent}")
}

pub(crate) fn format_short_value(value: f64) -> String {
    if value == 0.0 {
        return "0".to_owned();
    }
    if !value.is_finite() {
        return value.to_string();
    }
    let exponent = value.abs().log10().floor() as i32;
    let significant = VALUE_SIGNIFICANT_DIGITS as i32;
    if (-4..significant).contains(&exponent) {
        let decimals = (significant - exponent - 1).max(0) as usize;
        trim_float_text(format!("{value:.decimals$}"))
    } else {
        trim_float_text(format!(
            "{value:.precision$e}",
            precision = VALUE_SIGNIFICANT_DIGITS - 1
        ))
    }
}

pub(crate) fn format_scientific_short(value: f64) -> String {
    if value == 0.0 {
        return "0".to_owned();
    }
    if !value.is_finite() {
        return value.to_string();
    }
    trim_float_text(format!(
        "{value:.precision$e}",
        precision = VALUE_SIGNIFICANT_DIGITS - 1
    ))
}

fn missing_value_cell(ui: &mut egui::Ui, height: f32, row_alpha: f32) -> egui::Response {
    let desired = egui::vec2(ui.available_width().max(0.0), height);
    let (rect, response) = ui.allocate_exact_size(desired, egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        let font_id = egui::TextStyle::Monospace.resolve(ui.style());
        let mut painter = ui.painter().clone();
        let text_clip = rect.shrink2(egui::vec2(8.0_f32.min(rect.width() * 0.5), 0.0));
        painter.set_clip_rect(ui.clip_rect().intersect(text_clip));
        painter.text(
            rect.left_center() + egui::vec2(8.0, 0.0),
            egui::Align2::LEFT_CENTER,
            "-",
            font_id,
            theme::RED.gamma_multiply(row_alpha),
        );
    }
    response
}

/// Highlight behind a value that just changed, fading out with its age.
pub(crate) fn paint_value_flash(ui: &egui::Ui, rect: egui::Rect, age: Duration, row_alpha: f32) {
    let remaining = 1.0 - age.as_secs_f32() / VALUE_FLASH_DURATION.as_secs_f32();
    let alpha = (80.0 * remaining * remaining * row_alpha).round() as u8;
    ui.painter()
        .rect_filled(rect, 0.0, egui::Color32::from_white_alpha(alpha));
    ui.ctx().request_repaint();
}

/// Controller Value cell. Parameters open the write popup on click; every other
/// variable is observable only, so its cell stays inert.
fn value_cell_button(
    ui: &mut egui::Ui,
    text: &str,
    height: f32,
    open: bool,
    writable: bool,
    row_alpha: f32,
    flash_age: Option<Duration>,
) -> egui::Response {
    let desired = egui::vec2(ui.available_width().max(0.0), height);
    // Read-only cells sense clicks too: the row's context menu needs them.
    let (rect, response) = ui.allocate_exact_size(desired, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let fill = if open {
            Some(theme::SELECT_BG.gamma_multiply(row_alpha))
        } else if writable && response.is_pointer_button_down_on() {
            Some(theme::WIDGET_ACTIVE.gamma_multiply(row_alpha))
        } else if writable && response.hovered() {
            Some(theme::WIDGET_BG.gamma_multiply(row_alpha))
        } else {
            None
        };
        if let Some(fill) = fill {
            ui.painter().rect_filled(rect, 0.0, fill);
        }
        if let Some(age) = flash_age {
            paint_value_flash(ui, rect, age, row_alpha);
        }

        let text_color =
            if open || writable && (response.hovered() || response.is_pointer_button_down_on()) {
                theme::TEXT_STRONG
            } else {
                theme::TEXT_DEFAULT
            }
            .gamma_multiply(row_alpha);
        let font_id = egui::TextStyle::Monospace.resolve(ui.style());
        let mut painter = ui.painter().clone();
        let text_clip = rect.shrink2(egui::vec2(8.0_f32.min(rect.width() * 0.5), 0.0));
        painter.set_clip_rect(ui.clip_rect().intersect(text_clip));
        painter.text(
            rect.left_center() + egui::vec2(8.0, 0.0),
            egui::Align2::LEFT_CENTER,
            text,
            font_id,
            text_color,
        );
    }
    if !writable {
        return response.on_hover_text("Read-only variable");
    }
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, text));
    if response.hovered() {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

fn history_value_button(
    ui: &mut egui::Ui,
    text: &str,
    max_width: f32,
    enabled: bool,
    suppress_hover: bool,
) -> egui::Response {
    let font_id = egui::TextStyle::Monospace.resolve(ui.style());
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), font_id.clone(), theme::TEXT_DEFAULT);
    let width = (galley.size().x + 16.0).max(34.0).min(max_width.max(34.0));
    let size = egui::vec2(width, theme::ACTION_BUTTON_HEIGHT);
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    if ui.is_rect_visible(rect) {
        let pressed = enabled && response.is_pointer_button_down_on();
        let hovered = enabled && !suppress_hover && response.hovered();
        let fill = if pressed {
            theme::SELECT_BG
        } else if hovered {
            theme::WIDGET_HOVER
        } else {
            theme::WIDGET_BG
        };
        ui.painter().rect_filled(rect, 4.0, fill);

        let text_color = if !enabled {
            theme::TEXT_SUBDUED
        } else if pressed || hovered {
            theme::TEXT_STRONG
        } else {
            theme::TEXT_DEFAULT
        };
        let mut painter = ui.painter().clone();
        let clip = rect.shrink2(egui::vec2(4.0_f32.min(rect.width() * 0.5), 0.0));
        painter.set_clip_rect(ui.clip_rect().intersect(clip));
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            text,
            font_id,
            text_color,
        );
    }
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, text));
    if enabled && response.hovered() {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

fn value_popup_pos(ui: &egui::Ui, anchor: egui::Rect, width: f32, height_hint: f32) -> egui::Pos2 {
    let content = ui.ctx().content_rect();
    let right_x = anchor.right() + VALUE_POPUP_GAP;
    let left_x = anchor.left() - VALUE_POPUP_GAP - width;
    let popup_x = if right_x + width <= content.right() || left_x < content.left() {
        right_x
    } else {
        left_x
    }
    .clamp(
        content.left(),
        (content.right() - width).max(content.left()),
    );
    let max_y = (content.bottom() - height_hint).max(content.top());
    let popup_y = anchor.top().clamp(content.top(), max_y);
    egui::pos2(popup_x, popup_y)
}

fn value_popup_shadow() -> egui::Shadow {
    egui::Shadow {
        blur: 40,
        offset: [0, 10],
        spread: 0,
        color: egui::Color32::from_black_alpha(192),
    }
}

fn value_popup_clicked_outside(ui: &egui::Ui, popup_rect: egui::Rect, anchor: egui::Rect) -> bool {
    ui.ctx().input(|input| {
        input.pointer.any_pressed()
            && input
                .pointer
                .interact_pos()
                .is_some_and(|pointer| !popup_rect.contains(pointer) && !anchor.contains(pointer))
    })
}

/// `write_block` says why the device takes no writes right now. The popup then
/// still opens to browse the history, but nothing can be submitted, so the
/// history never lists a value the device was not sent.
fn show_value_write_popup(
    ui: &egui::Ui,
    watch: &mut WatchEntry,
    anchor: egui::Rect,
    focus_input: bool,
    write_block: Option<&str>,
    to_write: &mut Vec<(usize, f64)>,
) -> bool {
    let can_write = write_block.is_none();
    let Some(descriptor_index) = watch.descriptor_index else {
        return true;
    };
    let popup_id = egui::Id::unique(("var_value_write_popup", watch.row, &watch.var_name));
    let height_id = popup_id.with("last_height");
    let suppress_hover_id = popup_id.with("suppress_history_hover");
    let hover_pos = ui.ctx().input(|i| i.pointer.hover_pos());
    let mut suppress_hover = false;
    ui.ctx().data_mut(|data| {
        if focus_input {
            data.remove_temp::<egui::Pos2>(suppress_hover_id);
        } else if let Some(click_pos) = data.get_temp::<egui::Pos2>(suppress_hover_id) {
            if hover_pos.is_some_and(|pos| pos.distance(click_pos) <= 3.0) {
                suppress_hover = true;
            } else {
                data.remove_temp::<egui::Pos2>(suppress_hover_id);
            }
        }
    });
    let prev_height = ui
        .ctx()
        .data(|data| data.get_temp::<f32>(height_id))
        .unwrap_or(100.0);
    let pos = value_popup_pos(ui, anchor, VALUE_POPUP_WIDTH, prev_height);

    let resp = egui::Area::new(popup_id)
        .order(egui::Order::Foreground)
        .fixed_pos(pos)
        .pivot(egui::Align2::LEFT_TOP)
        .default_width(VALUE_POPUP_WIDTH)
        .show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style())
                .shadow(value_popup_shadow())
                .show(ui, |ui| {
                    ui.set_width(VALUE_POPUP_WIDTH);

                    // Input box + confirm checkmark button
                    let mut submit_input = false;
                    ui.horizontal(|ui| {
                        let spacing = ui.spacing().item_spacing.x;
                        let check_w = theme::ACTION_BUTTON_HEIGHT + 4.0;
                        let input_w = (ui.available_width() - check_w - spacing).max(40.0);
                        let edit_resp = ui.add_sized(
                            egui::vec2(input_w, theme::ACTION_BUTTON_HEIGHT),
                            egui::TextEdit::singleline(&mut watch.write_buf)
                                .align(egui::Align2::LEFT_CENTER)
                                .hint_text("val"),
                        );
                        if focus_input {
                            edit_resp.request_focus();
                        }
                        if edit_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            submit_input = true;
                        }
                        if theme::action_button_w(
                            ui,
                            ICON_CHECK,
                            theme::SELECT_BG,
                            can_write && parse_finite_f64(&watch.write_buf).is_some(),
                            check_w,
                        ) {
                            submit_input = true;
                        }
                    });
                    if let Some(reason) = write_block {
                        ui.label(egui::RichText::new(reason).small().color(theme::YELLOW));
                    }
                    if submit_input
                        && can_write
                        && let Some(value) = parse_finite_f64(&watch.write_buf)
                    {
                        record_write_history(&mut watch.write_history, &watch.write_buf, value);
                        watch.write_buf.clear();
                        to_write.push((descriptor_index, value));
                        if let Some(pos) = hover_pos {
                            ui.ctx()
                                .data_mut(|data| data.insert_temp(suppress_hover_id, pos));
                        }
                    }

                    // History label + all history input buttons
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        ui.label(egui::RichText::new("History").color(theme::TEXT_DEFAULT));
                        ui.label(
                            egui::RichText::new("(click to apply)")
                                .small()
                                .color(theme::TEXT_SUBDUED),
                        );
                    });
                    ui.add_space(2.0);
                    if watch.write_history.is_empty() {
                        ui.label(egui::RichText::new("No history").color(theme::TEXT_SUBDUED));
                    } else {
                        let mut clicked = None;
                        egui::ScrollArea::vertical()
                            .id_salt(popup_id.with("history_scroll"))
                            .auto_shrink([false, true])
                            .min_scrolled_height(VALUE_POPUP_HISTORY_MAX_HEIGHT)
                            .max_height(VALUE_POPUP_HISTORY_MAX_HEIGHT)
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                                    for entry in &watch.write_history {
                                        if history_value_button(
                                            ui,
                                            entry,
                                            VALUE_POPUP_WIDTH,
                                            can_write,
                                            suppress_hover,
                                        )
                                        .clicked()
                                            && let Some(value) = parse_finite_f64(entry)
                                        {
                                            clicked = Some((entry.clone(), value));
                                        }
                                    }
                                });
                            });
                        if let Some((entry, value)) = clicked {
                            record_write_history(&mut watch.write_history, &entry, value);
                            to_write.push((descriptor_index, value));
                            if let Some(pos) = hover_pos {
                                ui.ctx()
                                    .data_mut(|data| data.insert_temp(suppress_hover_id, pos));
                            }
                            ui.ctx().request_repaint();
                        }
                    }

                    // Clear history button
                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(4.0);
                    let clear_w = ui.available_width();
                    if theme::action_button_w(
                        ui,
                        "Clear History",
                        theme::WIDGET_BG,
                        !watch.write_history.is_empty(),
                        clear_w,
                    ) {
                        watch.write_history.clear();
                    }
                });
        });

    ui.ctx()
        .data_mut(|data| data.insert_temp(height_id, resp.response.rect.height()));

    let escape_pressed = ui.ctx().input(|i| i.key_pressed(egui::Key::Escape));
    !focus_input && (escape_pressed || value_popup_clicked_outside(ui, resp.response.rect, anchor))
}

// ---------------------------------------------------------------------------
// Variable List window
// ---------------------------------------------------------------------------

fn map_item_ui(
    ui: &mut egui::Ui,
    name: &str,
    type_name: Option<&str>,
    is_system_variable: bool,
    missing: bool,
    draggable: bool,
) -> egui::Response {
    let desired = egui::vec2(ui.available_width(), 24.0);
    let sense = if draggable {
        egui::Sense::click_and_drag()
    } else {
        egui::Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(desired, sense);
    let mut name_truncated = false;
    if ui.is_rect_visible(rect) {
        let bg = if ui.rect_contains_pointer(rect) {
            theme::WIDGET_HOVER
        } else {
            egui::Color32::TRANSPARENT
        };
        ui.painter().rect_filled(rect, 4.0, bg);

        let font_mono = egui::TextStyle::Monospace.resolve(ui.style());
        let name_color = if missing {
            theme::RED
        } else {
            theme::TEXT_DEFAULT
        };
        let type_str = type_name.filter(|t| !t.is_empty());
        let reserved_right = if let Some(ty) = type_str {
            let ty_w = text_width(ui, ty, &font_mono, theme::TEXT_SUBDUED);
            ui.painter().text(
                rect.right_center() - egui::vec2(8.0, 0.0),
                egui::Align2::RIGHT_CENTER,
                ty,
                font_mono.clone(),
                theme::TEXT_SUBDUED,
            );
            8.0 + ty_w + 12.0
        } else {
            6.0
        };
        let mut text_x = 6.0;
        if is_system_variable {
            text_x += theme::paint_system_variable_badge(
                ui,
                rect.left_center() + egui::vec2(text_x, 0.0),
                1.0,
            );
        }
        let max_name_w = (rect.width() - text_x - reserved_right).max(0.0);
        let display_name =
            truncate_from_start_to_width(ui, name, &font_mono, name_color, max_name_w);
        name_truncated = display_name != name;
        if !display_name.is_empty() {
            paint_left_centered_text(
                ui.painter(),
                rect.left_center() + egui::vec2(text_x, 0.0),
                &display_name,
                font_mono,
                name_color,
                missing,
            );
        }
    }
    if name_truncated {
        resp.on_hover_text(name)
    } else {
        resp
    }
}

/// Collect deduplicated, naturally sorted variable names referenced in Variable Controller
/// or any visible Dataframe row that are missing from the enumerated catalog.
pub fn collect_dangling_vars(
    inspector: &InspectorState,
    tree: &egui_tiles::Tree<crate::wave::pane::ViewPane>,
) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut dangling = Vec::new();
    let mut consider = |name: &str| {
        if !inspector.has_variable(name) && seen.insert(name.to_owned()) {
            dangling.push(name.to_owned());
        }
    };
    for watch in &inspector.watch_vars {
        consider(&watch.var_name);
    }
    for (_, tile) in tree.tiles.iter() {
        if let egui_tiles::Tile::Pane(pane) = tile
            && pane.kind == crate::wave::pane::PaneKind::Dataframe
        {
            for series in &pane.series {
                if series.visible {
                    consider(&series.var_name);
                }
            }
        }
    }
    dangling.sort_by(|a, b| crate::variable::natural_descriptor_cmp(a, b).then_with(|| a.cmp(b)));
    dangling
}

/// Remove every dangling variable (missing from the enumerated catalog) from
/// both Variable Controller and all Dataframe panes.
pub fn clear_dangling_vars(
    inspector: &mut InspectorState,
    tree: &mut egui_tiles::Tree<crate::wave::pane::ViewPane>,
    selection: &mut crate::wave::selection::Selection,
) -> usize {
    let mut removed = inspector.remove_watches(|watch| watch.descriptor_index.is_none());

    let tile_ids: Vec<_> = tree.tiles.tile_ids().collect();
    for tile_id in tile_ids {
        let Some(egui_tiles::Tile::Pane(pane)) = tree.tiles.get_mut(tile_id) else {
            continue;
        };
        if pane.kind != crate::wave::pane::PaneKind::Dataframe {
            continue;
        }
        let before = pane.series.len();
        if before == 0 {
            continue;
        }
        let mut new_index_of = vec![None; before];
        let mut next = 0usize;
        for (old_idx, s) in pane.series.iter().enumerate() {
            if inspector.has_variable(&s.var_name) {
                new_index_of[old_idx] = Some(next);
                next += 1;
            }
        }
        if next == before {
            continue;
        }
        pane.series.retain(|s| inspector.has_variable(&s.var_name));
        removed += before - pane.series.len();

        if let crate::wave::selection::Selection::Series(sel_tile, sel_idx) = *selection
            && sel_tile == tile_id
        {
            *selection = match new_index_of.get(sel_idx).copied().flatten() {
                Some(remapped) => crate::wave::selection::Selection::Series(tile_id, remapped),
                None => crate::wave::selection::Selection::Pane(tile_id),
            };
        }
    }

    removed
}

/// What the project policy lets the Variable List do.
#[derive(Clone, Copy, Debug)]
pub struct VariableListPermissions {
    /// Variables may be dragged into tables and plots.
    pub edit_refs: bool,
    /// The catalog belongs to this workspace, so what it lacks may be cleared.
    pub clear_dangling: bool,
}

/// Render the Variable List contents. Returns `true` if the user clicked the
/// bottom "Clear Dangling Variables" button.
pub fn show_all_variables(
    ui: &mut egui::Ui,
    inspector: &InspectorState,
    dangling: &[String],
    filter_text: &mut String,
    permissions: VariableListPermissions,
) -> bool {
    ui.horizontal(|ui| {
        ui.add_space(4.0);
        ui.label("Filter:");
        ui.add(
            egui::TextEdit::singleline(filter_text)
                .desired_width(ui.available_width() - 8.0)
                .hint_text("Search Variable Name"),
        );
    });

    let filter = filter_text.to_lowercase();
    let filtered_dangling: Vec<&str> = dangling
        .iter()
        .map(String::as_str)
        .filter(|name| filter.is_empty() || name.to_lowercase().contains(&filter))
        .collect();

    let spacing_y = ui.spacing().item_spacing.y;
    let footer_gap = 6.0;
    let footer_h = footer_gap + spacing_y + theme::ACTION_BUTTON_HEIGHT + 2.0;
    let body_h = (ui.available_height() - footer_h).max(48.0);

    let show_catalog = |ui: &mut egui::Ui| {
        for entry in &inspector.entries {
            show_map_entry(ui, entry, &filter, inspector, permissions.edit_refs);
        }
        system_section(ui, &inspector.system_entries, &filter, |ui| {
            for entry in &inspector.system_entries {
                show_map_entry(ui, entry, &filter, inspector, permissions.edit_refs);
            }
        });
    };
    if filtered_dangling.is_empty() {
        egui::ScrollArea::vertical()
            .id_salt("sources_scroll")
            .max_height(body_h)
            .auto_shrink([false, false])
            .show(ui, show_catalog);
    } else {
        let row_h = 24.0;
        let dangling_content_h = filtered_dangling.len() as f32 * row_h
            + filtered_dangling.len().saturating_sub(1) as f32 * spacing_y;
        let max_dangling_h = (body_h * 0.35).max(row_h * 2.0).min(160.0);
        let dangling_list_h = (dangling_content_h + 2.0).min(max_dangling_h);
        let sep_h = spacing_y * 2.0 + 6.0;
        let main_h = (body_h - dangling_list_h - sep_h).max(48.0);

        egui::ScrollArea::vertical()
            .id_salt("sources_scroll")
            .max_height(main_h)
            .auto_shrink([false, false])
            .show(ui, show_catalog);

        ui.separator();

        egui::ScrollArea::vertical()
            .id_salt("dangling_vars_scroll")
            .max_height(dangling_list_h)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for name in &filtered_dangling {
                    let _ = map_item_ui(ui, name, None, false, true, false);
                }
            });
    }

    ui.add_space(footer_gap);
    let clear_label = if dangling.is_empty() {
        "Clear Dangling Variables".to_owned()
    } else {
        format!("Clear Dangling Variables ({})", dangling.len())
    };
    theme::action_button_w(
        ui,
        &clear_label,
        theme::RED,
        permissions.clear_dangling && !dangling.is_empty(),
        ui.available_width(),
    )
}

pub fn trash_drop(
    ui: &mut egui::Ui,
    map_rect: egui::Rect,
    drop_action: &mut Option<DropAction>,
) -> Option<VarDragPayload> {
    let payload = egui::DragAndDrop::payload::<VarDragPayload>(ui.ctx())?;
    if !payload.source.can_delete() {
        return None;
    }

    let trash_rect = egui::Rect::from_min_max(
        egui::pos2(
            map_rect.left() + VARMAP_TRASH_MARGIN,
            map_rect.bottom() - VARMAP_TRASH_MARGIN - VARMAP_TRASH_HEIGHT,
        ),
        egui::pos2(
            map_rect.right() - VARMAP_TRASH_MARGIN,
            map_rect.bottom() - VARMAP_TRASH_MARGIN,
        ),
    );
    let active = ui.rect_contains_pointer(trash_rect);
    if active {
        *drop_action = Some(DropAction::Delete);
    }

    // `Order::Foreground`, not `Tooltip`: the zone has to float over the
    // variable list, but the drag pill (`Order::Tooltip`) must stay on top of
    // it. Both layers used to sit on `Tooltip`, where neither is registered as
    // an Area — so egui painted them in hash-map order and the pill randomly
    // disappeared behind the zone.
    let layer_id = egui::LayerId::new(
        egui::Order::Foreground,
        ui.scope_id().with("varmap_trash_drop"),
    );
    let painter = ui.ctx().layer_painter(layer_id);
    let radius = egui::CornerRadius::same(VARMAP_TRASH_RADIUS);

    // Soft shadow so the bar reads as floating above the list it covers.
    painter.add(
        egui::Shadow {
            offset: [0, 2],
            blur: 10,
            spread: 0,
            color: egui::Color32::from_black_alpha(90),
        }
        .as_shape(trash_rect, radius),
    );

    // Dark red-tinted surface instead of a solid red block: same drop-target
    // language as the blue pane overlay, just in the destructive hue.
    let fill = theme::mix_color(
        theme::BG_PANEL,
        theme::RED,
        if active { 0.42 } else { 0.16 },
    );
    let stroke = egui::Stroke::new(
        1.0,
        if active {
            theme::RED
        } else {
            theme::RED.gamma_multiply(0.55)
        },
    );
    painter.rect(trash_rect, radius, fill, stroke, egui::StrokeKind::Inside);
    if active {
        // Faint outer ring — the hover cue, without pumping up the fill.
        painter.rect_stroke(
            trash_rect.expand(2.0),
            radius + egui::CornerRadius::same(2),
            egui::Stroke::new(1.0_f32, theme::RED.gamma_multiply(0.30)),
            egui::StrokeKind::Outside,
        );
    }

    // Glyph + label centered as one group (long label first, short if it
    // would not fit the side panel's width).
    let font = egui::TextStyle::Button.resolve(ui.style());
    let content = if active {
        theme::TEXT_STRONG
    } else {
        theme::TEXT_DEFAULT
    };
    let icon = painter.layout_no_wrap(ICON_TRASH.to_owned(), font.clone(), content);
    let icon_size = icon.size();
    let mut label = painter.layout_no_wrap("Drop here to remove".to_owned(), font.clone(), content);
    if icon_size.x + VARMAP_TRASH_ICON_GAP + label.size().x > trash_rect.width() - 16.0 {
        label = painter.layout_no_wrap("Remove".to_owned(), font, content);
    }
    let label_size = label.size();
    let left = trash_rect.center().x - (icon_size.x + VARMAP_TRASH_ICON_GAP + label_size.x) * 0.5;
    let top = |height: f32| trash_rect.center().y - height * 0.5;
    painter.galley(egui::pos2(left, top(icon_size.y)), icon, content);
    painter.galley(
        egui::pos2(
            left + icon_size.x + VARMAP_TRASH_ICON_GAP,
            top(label_size.y),
        ),
        label,
        content,
    );

    if active && ui.ctx().input(|input| input.pointer.any_released()) {
        egui::DragAndDrop::take_payload::<VarDragPayload>(ui.ctx())
            .map(|payload| payload.as_ref().clone())
    } else {
        None
    }
}

fn entry_matches_filter(entry: &DescriptorEntry, filter: &str) -> bool {
    match entry {
        DescriptorEntry::Var { full_name, .. } => full_name.to_lowercase().contains(filter),
        DescriptorEntry::Group {
            full_name, members, ..
        } => {
            full_name.to_lowercase().contains(filter)
                || members
                    .iter()
                    .any(|member| entry_matches_filter(member, filter))
        }
    }
}

/// Collapsible "System Variables" section shared by the Variable List and the
/// variable picker. Closed by default; while a filter is active it opens in a
/// separate id space, so matches show without disturbing the browse state.
fn system_section(
    ui: &mut egui::Ui,
    entries: &[DescriptorEntry],
    filter: &str,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    let filtering = !filter.is_empty();
    if entries.is_empty()
        || filtering
            && !entries
                .iter()
                .any(|entry| entry_matches_filter(entry, filter))
    {
        return;
    }
    egui::CollapsingHeader::new("System Variables")
        .id_salt(("system_variables", filtering))
        .default_open(filtering)
        .show(ui, add_contents);
}

/// Recursively render one catalog entry in the Variable List.
fn show_map_entry(
    ui: &mut egui::Ui,
    entry: &DescriptorEntry,
    filter: &str,
    inspector: &InspectorState,
    draggable: bool,
) {
    match entry {
        DescriptorEntry::Var {
            full_name, index, ..
        } => {
            if !filter.is_empty() && !full_name.to_lowercase().contains(filter) {
                return;
            }
            let type_name = inspector
                .descriptors
                .get(*index)
                .map(|descriptor| descriptor.var.ty.label());
            let response = map_item_ui(
                ui,
                full_name,
                type_name,
                inspector.is_system_variable_index(*index),
                false,
                draggable,
            );
            if draggable && response.drag_started() {
                egui::DragAndDrop::set_payload(
                    ui.ctx(),
                    VarDragPayload {
                        names: vec![full_name.clone()],
                        source: DragSource::VariableMap,
                    },
                );
            }
        }
        DescriptorEntry::Group {
            full_name, members, ..
        } => {
            let filtering = !filter.is_empty();
            let group_matches = filtering && full_name.to_lowercase().contains(filter);
            if filtering && !group_matches && !entry_matches_filter(entry, filter) {
                return;
            }

            // Collapsible group header. Closed by default; while a filter is
            // active, use a separate id space that defaults open so matches
            // are visible without disturbing the normal browse state.
            let header_id = ui.make_persistent_id((full_name, filtering));
            let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(
                ui.ctx(),
                header_id,
                filtering,
            );
            let header_out = ui.horizontal(|ui| {
                let prev_item_spacing = ui.spacing_mut().item_spacing;
                ui.spacing_mut().item_spacing.x = 0.0;
                state.show_toggle_button(ui, theme::collapsing_arrow_icon);
                ui.spacing_mut().item_spacing = prev_item_spacing;

                let desired = egui::vec2(ui.available_width(), 20.0);
                let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click_and_drag());
                let mut truncated = false;
                if ui.is_rect_visible(rect) {
                    let hovered = ui.rect_contains_pointer(rect);
                    if hovered {
                        ui.painter().rect_filled(rect, 4.0, theme::WIDGET_HOVER);
                    }
                    let font_mono = egui::TextStyle::Monospace.resolve(ui.style());
                    let name_color = if hovered {
                        theme::TEXT_STRONG
                    } else {
                        theme::TEXT_DEFAULT
                    };
                    let max_name_w = (rect.width() - 6.0).max(0.0);
                    let display = truncate_from_start_to_width(
                        ui, full_name, &font_mono, name_color, max_name_w,
                    );
                    truncated = display != *full_name;
                    if !display.is_empty() {
                        ui.painter().text(
                            rect.left_center() + egui::vec2(2.0, 0.0),
                            egui::Align2::LEFT_CENTER,
                            &display,
                            font_mono,
                            name_color,
                        );
                    }
                }
                if draggable && resp.drag_started() {
                    let mut names = Vec::new();
                    entry.flatten_names(&mut names);
                    egui::DragAndDrop::set_payload(
                        ui.ctx(),
                        VarDragPayload {
                            names,
                            source: DragSource::VariableMap,
                        },
                    );
                }
                if truncated {
                    resp.on_hover_text(full_name);
                }
            });
            state.show_body_indented(&header_out.response, ui, |ui| {
                // A filter that matches the group name shows all its members.
                let child_filter = if group_matches { "" } else { filter };
                for member in members {
                    show_map_entry(ui, member, child_filter, inspector, draggable);
                }
            });
        }
    }
}

fn var_picker_popup_pos(
    ui: &egui::Ui,
    anchor: egui::Rect,
    width: f32,
    height_hint: f32,
) -> egui::Pos2 {
    let content = ui.ctx().content_rect();
    let popup_x = anchor.left().clamp(
        content.left(),
        (content.right() - width).max(content.left()),
    );
    let below_y = anchor.bottom() + VAR_PICKER_GAP;
    let above_y = anchor.top() - VAR_PICKER_GAP - height_hint;
    let popup_y = if below_y + height_hint <= content.bottom() || above_y < content.top() {
        below_y
    } else {
        above_y
    }
    .clamp(
        content.top(),
        (content.bottom() - height_hint).max(content.top()),
    );
    egui::pos2(popup_x, popup_y)
}

fn count_entry_leaves(entry: &DescriptorEntry) -> usize {
    match entry {
        DescriptorEntry::Var { .. } => 1,
        DescriptorEntry::Group { members, .. } => members.iter().map(count_entry_leaves).sum(),
    }
}

fn show_picker_entry(
    ui: &mut egui::Ui,
    entry: &DescriptorEntry,
    filter: &str,
    selected: &mut Option<Vec<String>>,
) {
    match entry {
        DescriptorEntry::Var { full_name, .. } => {
            if !filter.is_empty() && !full_name.to_lowercase().contains(filter) {
                return;
            }
            let desired = egui::vec2(ui.available_width().max(0.0), 22.0);
            let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
            let mut truncated = false;
            if ui.is_rect_visible(rect) {
                if resp.hovered() || resp.is_pointer_button_down_on() {
                    ui.painter().rect_filled(rect, 4.0, theme::WIDGET_HOVER);
                }
                let font_mono = egui::TextStyle::Monospace.resolve(ui.style());
                let color = if resp.hovered() || resp.is_pointer_button_down_on() {
                    theme::TEXT_STRONG
                } else {
                    theme::TEXT_DEFAULT
                };
                let display = truncate_from_start_to_width(
                    ui,
                    full_name,
                    &font_mono,
                    color,
                    (rect.width() - 12.0).max(0.0),
                );
                truncated = display != *full_name;
                ui.painter().text(
                    rect.left_center() + egui::vec2(6.0, 0.0),
                    egui::Align2::LEFT_CENTER,
                    display,
                    font_mono,
                    color,
                );
            }
            let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
            let resp = if truncated {
                resp.on_hover_text(full_name)
            } else {
                resp
            };
            if resp.clicked() {
                *selected = Some(vec![full_name.clone()]);
            }
        }
        DescriptorEntry::Group {
            full_name, members, ..
        } => {
            let filtering = !filter.is_empty();
            let group_matches = filtering && full_name.to_lowercase().contains(filter);
            if filtering && !group_matches && !entry_matches_filter(entry, filter) {
                return;
            }

            let leaf_count = count_entry_leaves(entry);
            let header_id = ui.make_persistent_id(("var_picker_group", full_name, filtering));
            let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(
                ui.ctx(),
                header_id,
                filtering,
            );
            let header_out = ui.horizontal(|ui| {
                let prev_item_spacing = ui.spacing_mut().item_spacing;
                ui.spacing_mut().item_spacing.x = 0.0;
                state.show_toggle_button(ui, theme::collapsing_arrow_icon);
                ui.spacing_mut().item_spacing = prev_item_spacing;

                let desired = egui::vec2(ui.available_width().max(0.0), 22.0);
                let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
                if ui.is_rect_visible(rect) {
                    if resp.hovered() || resp.is_pointer_button_down_on() {
                        ui.painter().rect_filled(rect, 4.0, theme::WIDGET_HOVER);
                    }
                    let font_mono = egui::TextStyle::Monospace.resolve(ui.style());
                    let name_color = if resp.hovered() || resp.is_pointer_button_down_on() {
                        theme::TEXT_STRONG
                    } else {
                        theme::TEXT_DEFAULT
                    };
                    let badge = format!("{leaf_count}");
                    let badge_w = text_width(ui, &badge, &font_mono, theme::TEXT_SUBDUED);
                    let max_name_w = (rect.width() - badge_w - 14.0).max(0.0);
                    let display = truncate_from_start_to_width(
                        ui, full_name, &font_mono, name_color, max_name_w,
                    );
                    ui.painter().text(
                        rect.left_center() + egui::vec2(2.0, 0.0),
                        egui::Align2::LEFT_CENTER,
                        display,
                        font_mono.clone(),
                        name_color,
                    );
                    if rect.width() > badge_w + 16.0 {
                        ui.painter().text(
                            rect.right_center() - egui::vec2(6.0, 0.0),
                            egui::Align2::RIGHT_CENTER,
                            badge,
                            font_mono,
                            theme::TEXT_SUBDUED,
                        );
                    }
                }
                let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                if resp.clicked() {
                    let mut names = Vec::new();
                    entry.flatten_names(&mut names);
                    if !names.is_empty() {
                        *selected = Some(names);
                    }
                }
            });
            state.show_body_indented(&header_out.response, ui, |ui| {
                let child_filter = if group_matches { "" } else { filter };
                for member in members {
                    show_picker_entry(ui, member, child_filter, selected);
                }
            });
        }
    }
}

/// iOS-style circular `×` button for clearing the picker search box:
/// muted grey when disabled, bright circle with dark `×` when enabled.
fn picker_clear_circle_button(
    ui: &mut egui::Ui,
    enabled: bool,
    size: egui::Vec2,
) -> egui::Response {
    let enabled = enabled && ui.is_enabled();
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(size, sense);

    if ui.is_rect_visible(rect) {
        let y_shift = if enabled && response.is_pointer_button_down_on() {
            0.5
        } else {
            0.0
        };
        let center = rect.center() + egui::vec2(0.0, y_shift);
        let radius = 7.5_f32.min(rect.width().min(rect.height()) * 0.4);
        let (circle_fill, x_color) = if !enabled {
            (theme::WIDGET_BG, theme::TEXT_SUBDUED.gamma_multiply(0.55))
        } else if response.is_pointer_button_down_on() {
            (
                theme::mix_color(theme::TEXT_DEFAULT, theme::BG_BODY, 0.15),
                theme::BG_BODY,
            )
        } else if response.hovered() {
            (theme::TEXT_STRONG, theme::BG_BODY)
        } else {
            (theme::TEXT_DEFAULT, theme::BG_BODY)
        };

        let painter = ui.painter();
        painter.circle_filled(center, radius, circle_fill);
        let d = 3.0;
        let stroke = egui::Stroke::new(1.6_f32, x_color);
        painter.line_segment(
            [center + egui::vec2(-d, -d), center + egui::vec2(d, d)],
            stroke,
        );
        painter.line_segment(
            [center + egui::vec2(d, -d), center + egui::vec2(-d, d)],
            stroke,
        );
    }

    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, "Clear search"));
    response
}

/// Action returned by [`show_var_picker_popup`].
pub(crate) enum VarPickerAction {
    /// User picked a variable or struct (flattened into leaf names) for `row_index`.
    Pick {
        row_index: usize,
        names: Vec<String>,
    },
    /// User clicked the trash button or pressed Delete to clear the cell at `row_index`.
    Clear { row_index: usize },
}

/// Show the shared variable picker dropdown anchored to a clicked Name cell or
/// "+" button.
/// Returns a [`VarPickerAction`] when the user selects a variable/struct or clears the cell.
pub(crate) fn show_var_picker_popup(
    ui: &egui::Ui,
    owner: &VarPickerOwner,
    inspector: &InspectorState,
    anchor: egui::Rect,
    focus_filter: bool,
    cell_occupied: bool,
) -> Option<VarPickerAction> {
    let mut state = ui
        .ctx()
        .data(|data| data.get_temp::<ActiveVarPicker>(active_var_picker_id()))?;
    if &state.owner != owner {
        return None;
    }

    let content = ui.ctx().content_rect();
    let popup_width = anchor
        .width()
        .clamp(VAR_PICKER_MIN_WIDTH, VAR_PICKER_MAX_WIDTH)
        .min(content.width().max(120.0));
    let max_list_height = VAR_PICKER_MAX_HEIGHT.min((content.height() - 80.0).max(64.0));
    let popup_id = egui::Id::unique((
        "var_name_picker_popup",
        format!("{owner:?}"),
        state.row_index,
    ));
    let filter_edit_id = popup_id.with("filter");
    let prev_height = state.last_height.unwrap_or(220.0);
    let pos = var_picker_popup_pos(ui, anchor, popup_width, prev_height);

    let filter_focused = ui.ctx().memory(|m| m.has_focus(filter_edit_id));
    if !focus_filter
        && (state.filter.is_empty() || !filter_focused)
        && ui
            .ctx()
            .input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Delete))
    {
        let row_index = state.row_index;
        clear_var_picker(ui.ctx());
        return cell_occupied.then_some(VarPickerAction::Clear { row_index });
    }

    let mut selected: Option<Vec<String>> = None;
    let mut clear_cell = false;
    let resp = egui::Area::new(popup_id)
        .order(egui::Order::Foreground)
        .fixed_pos(pos)
        .pivot(egui::Align2::LEFT_TOP)
        .default_width(popup_width)
        .show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style())
                .shadow(value_popup_shadow())
                .show(ui, |ui| {
                    ui.set_width(popup_width);

                    let btn_size =
                        egui::vec2(theme::ACTION_BUTTON_HEIGHT, theme::ACTION_BUTTON_HEIGHT);
                    let gap = 4.0;
                    // The Wave Layout list adds variables; it has no cell to clear.
                    let has_cell = !matches!(owner, VarPickerOwner::WaveLayout(_));
                    let buttons = if has_cell { 2.0 } else { 1.0 };
                    let edit_w = (popup_width - (btn_size.x + gap) * buttons).max(80.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        let edit_resp = ui.add_sized(
                            egui::vec2(edit_w, theme::ACTION_BUTTON_HEIGHT),
                            egui::TextEdit::singleline(&mut state.filter)
                                .id(filter_edit_id)
                                .align(egui::Align2::LEFT_CENTER)
                                .hint_text("Search Variable Name"),
                        );
                        if focus_filter {
                            edit_resp.request_focus();
                        }

                        let has_filter = !state.filter.is_empty();
                        if picker_clear_circle_button(ui, has_filter, btn_size)
                            .on_hover_text("Clear search")
                            .clicked()
                        {
                            state.filter.clear();
                            edit_resp.request_focus();
                        }

                        if has_cell
                            && theme::action_button_response_w(
                                ui,
                                ICON_TRASH,
                                theme::RED,
                                cell_occupied,
                                theme::ACTION_BUTTON_HEIGHT,
                            )
                            .on_hover_text("Clear cell")
                            .clicked()
                        {
                            clear_cell = true;
                        }
                    });

                    ui.add_space(4.0);
                    let filter = state.filter.to_lowercase();
                    if inspector.descriptors.is_empty() {
                        ui.label(
                            egui::RichText::new("No variables loaded").color(theme::TEXT_SUBDUED),
                        );
                    } else {
                        egui::ScrollArea::vertical()
                            .id_salt(popup_id.with("scroll"))
                            .auto_shrink([false, true])
                            .min_scrolled_height(max_list_height)
                            .max_height(max_list_height)
                            .show(ui, |ui| {
                                for entry in &inspector.entries {
                                    show_picker_entry(ui, entry, &filter, &mut selected);
                                }
                                system_section(ui, &inspector.system_entries, &filter, |ui| {
                                    for entry in &inspector.system_entries {
                                        show_picker_entry(ui, entry, &filter, &mut selected);
                                    }
                                });
                            });
                    }
                });
        });

    let actual_height = resp.response.rect.height();
    state.last_height = Some(actual_height);
    if (actual_height - prev_height).abs() > 1.0 {
        ui.ctx().request_repaint();
    }

    if clear_cell {
        let row_index = state.row_index;
        clear_var_picker(ui.ctx());
        return Some(VarPickerAction::Clear { row_index });
    }

    if let Some(names) = selected {
        let row_index = state.row_index;
        clear_var_picker(ui.ctx());
        return Some(VarPickerAction::Pick { row_index, names });
    }

    let escape_pressed = ui.ctx().input(|i| i.key_pressed(egui::Key::Escape));
    if !focus_filter
        && (escape_pressed || value_popup_clicked_outside(ui, resp.response.rect, anchor))
    {
        clear_var_picker(ui.ctx());
    } else {
        ui.ctx()
            .data_mut(|data| data.insert_temp(active_var_picker_id(), state));
    }
    None
}

/// Shift any existing watch entries colliding with `start_row .. start_row + count`
/// down by the minimal amount needed so that entire range is free.
fn make_watch_room(watches: &mut [WatchEntry], start_row: usize, count: usize) {
    if count == 0 {
        return;
    }
    if let Some(first_collision) = watches
        .iter()
        .map(|w| w.row)
        .filter(|&row| row >= start_row && row < start_row + count)
        .min()
    {
        let shift = start_row + count - first_collision;
        for w in watches.iter_mut() {
            if w.row >= first_collision {
                w.row += shift;
            }
        }
    }
}

fn apply_watch_pick(
    inspector: &mut InspectorState,
    row_index: usize,
    picked_names: &[String],
) -> bool {
    add_watches(inspector, row_index, picked_names, true)
}

fn insert_watch_names_at_row(
    inspector: &mut InspectorState,
    target_row: usize,
    names: &[String],
) -> bool {
    add_watches(inspector, target_row, names, false)
}

fn add_watches(
    inspector: &mut InspectorState,
    row: usize,
    names: &[String],
    replace: bool,
) -> bool {
    // Reject duplicates before removing the target, including overlapping groups.
    let mut seen: std::collections::HashSet<String> = inspector
        .watch_vars
        .iter()
        .filter(|w| !replace || w.row != row)
        .map(|w| w.var_name.clone())
        .collect();
    let mut additions = Vec::new();
    for name in names {
        if let Some(index) = inspector.index_by_name(name)
            && seen.insert(name.clone())
        {
            additions.push(WatchEntry {
                var_name: name.clone(),
                descriptor_index: Some(index),
                row: row + additions.len(),
                write_buf: String::new(),
                write_history: Vec::new(),
            });
        }
    }
    if additions.is_empty() {
        return false;
    }
    if replace && let Some(pos) = inspector.watch_vars.iter().position(|w| w.row == row) {
        let old = inspector.watch_vars.remove(pos);
        if let Some(entry) = additions.iter_mut().find(|w| w.var_name == old.var_name) {
            entry.write_history = old.write_history;
            entry.write_buf = old.write_buf;
        }
    }
    make_watch_room(&mut inspector.watch_vars, row, additions.len());
    inspector.watch_vars.extend(additions);
    inspector.watch_vars.sort_by_key(|w| w.row);
    true
}

fn move_watch_to_row(inspector: &mut InspectorState, from_row: usize, target_row: usize) -> bool {
    if from_row == target_row {
        return false;
    }
    let Some(idx) = inspector.watch_vars.iter().position(|w| w.row == from_row) else {
        return false;
    };
    let mut item = inspector.watch_vars.remove(idx);
    make_watch_room(&mut inspector.watch_vars, target_row, 1);
    item.row = target_row;
    inspector.watch_vars.push(item);
    inspector.watch_vars.sort_by_key(|w| w.row);
    true
}

// ---------------------------------------------------------------------------
// Variables panel (Variable Controller)
// ---------------------------------------------------------------------------

/// Actions produced by the variables panel that the caller must handle.
pub struct VariablesPanelOutput {
    /// (descriptor index, value) pairs to commit to the device.
    pub to_write: Vec<(usize, f64)>,
    /// Watch list changed (insert/remove/reorder): refresh the values.
    pub watch_changed: bool,
    /// User clicked the "Variable List" button to toggle the catalog window.
    pub toggle_all_variables: bool,
}

/// What the project policy and the device let the Variable Controller do.
#[derive(Clone, Copy, Debug)]
pub struct ControllerPermissions<'a> {
    pub edit_refs: bool,
    /// Why parameters cannot be written right now, if anything.
    pub write_block: Option<&'a str>,
}

pub fn show_variables(
    ui: &mut egui::Ui,
    inspector: &mut InspectorState,
    all_variables_open: bool,
    permissions: ControllerPermissions<'_>,
    drop_hover_panel: &mut bool,
    drop_action: &mut Option<DropAction>,
) -> VariablesPanelOutput {
    let has_catalog = !inspector.descriptors.is_empty();
    let can_edit_refs = permissions.edit_refs;
    theme::section_header(ui, "Variable Controller");
    ui.add_space(4.0);

    let (toggle_all_variables, history_button) = ui
        .horizontal(|ui| {
            let width = (ui.available_width() - ui.spacing().item_spacing.x) * 0.5;
            let mut button = |label: &str, open: bool| {
                let fill = if open && has_catalog {
                    theme::SELECT_BG
                } else {
                    theme::WIDGET_BG
                };
                theme::action_button_response_w(ui, label, fill, has_catalog, width)
            };
            (
                button("Variable List", all_variables_open).clicked(),
                button(HISTORY_BOOK_LABEL, inspector.history_panel.open),
            )
        })
        .inner;
    if history_button.clicked() {
        inspector.history_panel.open = !inspector.history_panel.open;
        inspector.active_write_popup = None;
        clear_var_picker(ui.ctx());
    }
    ui.add_space(4.0);

    let mut watch_changed = false;

    let has_var_payload =
        can_edit_refs && egui::DragAndDrop::has_payload_of_type::<VarDragPayload>(ui.ctx());
    // Row index of the watch row currently being dragged (if any).
    let dragged_row: Option<usize> = egui::DragAndDrop::payload::<VarDragPayload>(ui.ctx())
        .and_then(|p| match p.source {
            DragSource::VariableController { row } => Some(row),
            _ => None,
        });

    let to_remove: Cell<Option<usize>> = Cell::new(None);
    let mut to_write = Vec::new();
    let mut insert_at: Option<(usize, Vec<String>)> = None;
    let mut drop_hover = false;
    let mut reorder: Option<(usize, usize)> = None;
    let mut toggle_popup: Option<(usize, egui::Rect)> = None;
    let mut active_anchor: Option<egui::Rect> = None;
    let mut toggle_picker: Option<(usize, egui::Rect)> = None;
    let mut active_picker_anchor: Option<(usize, egui::Rect)> = None;

    // Mark start of this section so we can scope the drop target rect.
    let section_top = ui.cursor().top();

    let header_h = 24.0;
    let row_h = 24.0;
    let last_occupied = inspector.watch_vars.iter().map(|w| w.row).max();
    let total_rows =
        VAR_CTRL_DEFAULT_ROWS.max(last_occupied.map_or(0, |last| last + 1 + TRAILING_EMPTY_ROWS));

    // Suppress row hover highlight and zero out table item spacing so header,
    // zebra rows, and hairlines align flush with zero horizontal overhang.
    let saved_hover_bg = ui.visuals().widgets.hovered.bg_fill;
    let saved_item_spacing = ui.spacing().item_spacing;
    ui.visuals_mut().widgets.hovered.bg_fill = egui::Color32::TRANSPARENT;
    ui.spacing_mut().item_spacing = egui::Vec2::ZERO;

    let table_left = ui.cursor().left();
    let table_top = ui.cursor().top();
    let table_width = ui.available_width();
    let table_x_range = egui::Rangef::new(table_left, table_left + table_width);
    let header_bottom = table_top + header_h;
    let flexible_w = table_width.max(0.0);
    let [name_w, value_w] = variable_controller_column_widths(ui, flexible_w);

    theme::paint_table_header_bg(
        ui,
        egui::Rect::from_x_y_ranges(table_x_range, table_top..=header_bottom),
    );

    let body_height = (ui.available_height() - header_h - 8.0).max(row_h);
    let table = TableBuilder::new(ui)
        .id_salt("var_ctrl_table_v4")
        .animate_scrolling(false)
        .striped(false)
        .sense(egui::Sense::click_and_drag())
        .auto_shrink([false, false])
        .min_scrolled_height(body_height)
        .max_scroll_height(body_height)
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
        .column(Column::exact(name_w).resizable(false)) // Name
        .column(Column::exact(value_w).resizable(false)); // Value

    let mut visible_rows = Vec::new();
    let table_output = table
        .header(header_h, |mut header| {
            header.col(|ui| {
                ui.add_space(8.0);
                ui.strong("Variable");
            });
            header.col(|ui| {
                ui.add_space(8.0);
                ui.strong("Value");
            });
        })
        .body(|mut body| {
            if inspector.history_panel.open {
                state_popup::forward_scroll(body.ui_mut());
            }
            let body_ctx = body.ui_mut().ctx().clone();
            let body_painter = body.ui_mut().painter().clone();
            body.rows(row_h, total_rows, |mut row| {
                let i = row.index();
                let bg_idx = (i % 2 == 1).then(|| body_painter.add(egui::Shape::Noop));
                let is_picker_open =
                    is_var_picker_open(&body_ctx, &VarPickerOwner::VariableController, i);
                let watch_at_i = inspector.watch_vars.iter().find(|w| w.row == i);

                if let Some(w) = watch_at_i {
                    let is_writable = w
                        .descriptor_index
                        .is_some_and(|index| inspector.is_writable_index(index));
                    let is_popup_open = is_writable && inspector.active_write_popup == Some(i);

                    // Dim row while it's being dragged.
                    let being_dragged = dragged_row == Some(i);
                    let row_alpha: f32 = if being_dragged { 0.4 } else { 1.0 };

                    let mut name_btn_resp = None;
                    let name_cell_resp = row
                        .col(|ui| {
                            name_btn_resp = Some(table_name_cell(
                                ui,
                                Some(&w.var_name),
                                row_h,
                                is_picker_open,
                                can_edit_refs,
                                row_alpha,
                                NameKind::of(inspector, w.descriptor_index),
                            ));
                        })
                        .1;
                    let name_resp = name_btn_resp.unwrap_or(name_cell_resp);
                    if name_resp.clicked() {
                        toggle_picker = Some((i, name_resp.rect));
                    }
                    if is_picker_open {
                        active_picker_anchor = Some((i, name_resp.rect));
                    }

                    let mut value_btn_resp = None;
                    let value_cell_resp = row
                        .col(|ui| {
                            value_btn_resp =
                                Some(if let Some(descriptor_index) = w.descriptor_index {
                                    let view = InspectorView::Controller;
                                    let text = inspector.shown(view, descriptor_index).map_or_else(
                                        || "—".to_owned(),
                                        |reading| format_short_value(reading.value),
                                    );
                                    value_cell_button(
                                        ui,
                                        &text,
                                        row_h,
                                        is_popup_open,
                                        is_writable,
                                        row_alpha,
                                        inspector.flash_age(view, descriptor_index),
                                    )
                                } else {
                                    missing_value_cell(ui, row_h, row_alpha)
                                });
                        })
                        .1;
                    let value_resp = value_btn_resp.unwrap_or(value_cell_resp);
                    if is_writable && value_resp.clicked() {
                        toggle_popup = Some((i, value_resp.rect));
                    }
                    if is_popup_open {
                        active_anchor = Some(value_resp.rect);
                    }

                    // Drag source: armed only from the Name cell.
                    // Uses VarDragPayload so the variable can be dropped onto
                    // viewport panes and blueprint headers, not just reordered.
                    if name_resp.drag_started() {
                        clear_var_picker(&name_resp.ctx);
                        egui::DragAndDrop::set_payload(
                            &name_resp.ctx,
                            VarDragPayload {
                                names: vec![w.var_name.clone()],
                                source: DragSource::VariableController { row: i },
                            },
                        );
                    }

                    // Drop target: the whole row.
                    let row_resp = row.response();
                    if inspector.history_panel.open {
                        visible_rows.push((i, row_resp.rect.y_range()));
                    }
                    if let Some(bg_idx) = bg_idx {
                        body_painter.set(
                            bg_idx,
                            egui::Shape::rect_filled(
                                egui::Rect::from_x_y_ranges(table_x_range, row_resp.rect.y_range()),
                                0.0,
                                theme::BG_PANEL,
                            ),
                        );
                    }
                    theme::paint_table_row_bottom(
                        &body_painter,
                        table_x_range,
                        row_resp.rect.bottom(),
                    );
                    let hover_payload = can_edit_refs
                        .then(|| row_resp.dnd_hover_payload::<VarDragPayload>())
                        .flatten()
                        .filter(|p| {
                            !matches!(p.source, DragSource::VariableController { row } if row == i)
                        });
                    if let Some(payload) = hover_payload.as_ref() {
                        drop_hover = true;
                        *drop_action = Some(dnd::action_for_target(
                            &payload.source,
                            DragSurface::VariableController,
                        ));
                        let rect = row_resp.rect;
                        let pointer_y = row_resp
                            .ctx
                            .input(|input| input.pointer.hover_pos())
                            .map(|p| p.y)
                            .unwrap_or(rect.center().y);
                        let insert_above = pointer_y < rect.center().y;
                        let line_y = if insert_above {
                            rect.top()
                        } else {
                            rect.bottom()
                        };
                        let painter = row_resp.ctx.layer_painter(row_resp.layer_id);
                        painter.hline(
                            rect.x_range(),
                            line_y,
                            egui::Stroke::new(2.0_f32, theme::DROP_TARGET_STROKE),
                        );
                        if let Some(payload) = row_resp.dnd_release_payload::<VarDragPayload>() {
                            let target_row = if insert_above { i } else { i + 1 };
                            if let Some(from_row) = dragged_row {
                                reorder = Some((from_row, target_row));
                            } else {
                                insert_at = Some((target_row, payload.names.clone()));
                            }
                        }
                    }

                    // Right-click anywhere on the row -> Remove
                    let remove_menu = |ui: &mut egui::Ui| {
                        if ui
                            .add_enabled(can_edit_refs, egui::Button::new("Remove"))
                            .clicked()
                        {
                            to_remove.set(Some(i));
                            ui.close();
                        }
                    };
                    name_resp.context_menu(remove_menu);
                    value_resp.context_menu(remove_menu);
                } else {
                    // Empty row (either in between or trailing): Variable cell is clickable,
                    // and the row accepts drops directly into row `i`.
                    let mut name_btn_resp = None;
                    let name_cell_resp = row
                        .col(|ui| {
                            name_btn_resp = Some(table_name_cell(
                                ui,
                                None,
                                row_h,
                                is_picker_open,
                                can_edit_refs,
                                1.0,
                                NameKind::User,
                            ));
                        })
                        .1;
                    let name_resp = name_btn_resp.unwrap_or(name_cell_resp);
                    if name_resp.clicked() {
                        toggle_picker = Some((i, name_resp.rect));
                    }
                    if is_picker_open {
                        active_picker_anchor = Some((i, name_resp.rect));
                    }
                    row.col(|ui| {
                        let _ = ui.allocate_exact_size(
                            egui::vec2(ui.available_width().max(0.0), row_h),
                            egui::Sense::hover(),
                        );
                    });
                    let row_resp = row.response();
                    if inspector.history_panel.open {
                        visible_rows.push((i, row_resp.rect.y_range()));
                    }
                    if let Some(bg_idx) = bg_idx {
                        body_painter.set(
                            bg_idx,
                            egui::Shape::rect_filled(
                                egui::Rect::from_x_y_ranges(table_x_range, row_resp.rect.y_range()),
                                0.0,
                                theme::BG_PANEL,
                            ),
                        );
                    }
                    theme::paint_table_row_bottom(
                        &body_painter,
                        table_x_range,
                        row_resp.rect.bottom(),
                    );
                    if can_edit_refs
                        && let Some(payload) = row_resp.dnd_hover_payload::<VarDragPayload>()
                    {
                        drop_hover = true;
                        *drop_action = Some(dnd::action_for_target(
                            &payload.source,
                            DragSurface::VariableController,
                        ));
                        let painter = row_resp.ctx.layer_painter(row_resp.layer_id);
                        painter.rect_stroke(
                            row_resp.rect,
                            0.0,
                            egui::Stroke::new(2.0_f32, theme::DROP_TARGET_STROKE),
                            egui::StrokeKind::Inside,
                        );
                        if let Some(payload) = row_resp.dnd_release_payload::<VarDragPayload>() {
                            if let Some(from_row) = dragged_row {
                                reorder = Some((from_row, i));
                            } else {
                                insert_at = Some((i, payload.names.clone()));
                            }
                        }
                    }
                }
            });
        });

    // Restore row hover highlight and item spacing.
    ui.visuals_mut().widgets.hovered.bg_fill = saved_hover_bg;
    ui.spacing_mut().item_spacing = saved_item_spacing;
    let table_bottom = ui.cursor().top();
    let divider_bottom = (header_bottom + row_h * total_rows as f32).min(table_bottom);
    theme::paint_table_header_bottom(ui, table_x_range, header_bottom);
    show_variable_controller_resize_handle(
        ui,
        table_left,
        table_top,
        header_bottom,
        divider_bottom,
        flexible_w,
        name_w,
    );

    // ---- Drop anywhere else in the section: append below the last row ----
    let section_rect = egui::Rect::from_x_y_ranges(
        ui.min_rect().x_range(),
        egui::Rangef::new(section_top, ui.cursor().top()),
    );
    if has_var_payload && ui.rect_contains_pointer(section_rect) {
        drop_hover = true;
        if let Some(payload) = egui::DragAndDrop::payload::<VarDragPayload>(ui.ctx()) {
            *drop_action = Some(dnd::action_for_target(
                &payload.source,
                DragSurface::VariableController,
            ));
        }
        let stroke = egui::Stroke::new(2.0_f32, theme::DROP_TARGET_STROKE);
        ui.painter()
            .hline(section_rect.x_range(), section_rect.bottom(), stroke);

        if ui.ctx().input(|i| i.pointer.any_released())
            && let Some(payload) = egui::DragAndDrop::take_payload::<VarDragPayload>(ui.ctx())
        {
            let next_row = inspector
                .watch_vars
                .iter()
                .map(|w| w.row + 1)
                .max()
                .unwrap_or(0);
            insert_at = Some((next_row, payload.names.clone()));
        }
    }

    // Apply reorder (must happen before insertions so row positions stay consistent).
    if let Some((from_row, to_row)) = reorder
        && move_watch_to_row(inspector, from_row, to_row)
    {
        inspector.active_write_popup = None;
        watch_changed = true;
    }

    // Apply insertions
    if let Some((target_row, names)) = insert_at
        && insert_watch_names_at_row(inspector, target_row, &names)
    {
        inspector.active_write_popup = None;
        watch_changed = true;
    }

    if let Some(row_idx) = to_remove.get()
        && let Some(pos) = inspector.watch_vars.iter().position(|w| w.row == row_idx)
    {
        inspector.watch_vars.remove(pos);
        if inspector.active_write_popup == Some(row_idx) {
            inspector.active_write_popup = None;
            active_anchor = None;
        }
        watch_changed = true;
    }

    let mut focus_picker_filter = false;
    if let Some((row_idx, rect)) = toggle_picker {
        inspector.active_write_popup = None;
        active_anchor = None;
        if toggle_var_picker(ui.ctx(), VarPickerOwner::VariableController, row_idx) {
            active_picker_anchor = Some((row_idx, rect));
            focus_picker_filter = true;
        } else {
            active_picker_anchor = None;
        }
    }

    if let Some((picker_row, anchor)) = active_picker_anchor {
        let cell_occupied = inspector.watch_vars.iter().any(|w| w.row == picker_row);
        match show_var_picker_popup(
            ui,
            &VarPickerOwner::VariableController,
            inspector,
            anchor,
            focus_picker_filter,
            cell_occupied,
        ) {
            Some(VarPickerAction::Pick { row_index, names }) => {
                if apply_watch_pick(inspector, row_index, &names) {
                    watch_changed = true;
                }
            }
            Some(VarPickerAction::Clear { row_index }) => {
                if let Some(pos) = inspector.watch_vars.iter().position(|w| w.row == row_index) {
                    inspector.watch_vars.remove(pos);
                    if inspector.active_write_popup == Some(row_index) {
                        inspector.active_write_popup = None;
                    }
                    watch_changed = true;
                }
            }
            None => {}
        }
    }

    let mut focus_popup_input = false;
    if let Some((row_idx, rect)) = toggle_popup {
        clear_var_picker(ui.ctx());
        if inspector.active_write_popup == Some(row_idx) {
            inspector.active_write_popup = None;
            active_anchor = None;
        } else {
            inspector.active_write_popup = Some(row_idx);
            active_anchor = Some(rect);
            focus_popup_input = true;
        }
    }

    if let Some(active_row) = inspector.active_write_popup {
        if let (Some(anchor), Some(watch)) = (
            active_anchor,
            inspector
                .watch_vars
                .iter_mut()
                .find(|w| w.row == active_row),
        ) {
            if show_value_write_popup(
                ui,
                watch,
                anchor,
                focus_popup_input,
                permissions.write_block,
                &mut to_write,
            ) {
                inspector.active_write_popup = None;
            }
        } else {
            inspector.active_write_popup = None;
        }
    }

    // Capture only Value popup submissions, before the book can add Apply writes.
    inspector
        .state_history
        .record(&inspector.descriptors, &to_write);
    if watch_changed {
        inspector.watch_list_changed();
    }
    if inspector.history_panel.open && has_catalog {
        let controller = egui::Rect::from_x_y_ranges(
            table_x_range,
            table_top..=table_output.inner_rect.bottom(),
        );
        if toggle_picker.is_some() || toggle_popup.is_some() || toggle_all_variables {
            inspector.history_panel.open = false;
        } else {
            state_popup::show(
                ui,
                inspector,
                state_popup::TableLayout {
                    controller,
                    body_top: table_output.inner_rect.top(),
                    value_w,
                    rows: &visible_rows,
                    anchor: history_button.rect,
                },
                permissions.write_block,
                &mut to_write,
            );
        }
    }
    // Both popup submissions and book Apply should flash, even for same-value writes.
    if !to_write.is_empty() {
        for &(index, _) in &to_write {
            inspector.flash(InspectorView::Controller, index);
        }
        ui.ctx().request_repaint();
    }
    *drop_hover_panel |= drop_hover;

    VariablesPanelOutput {
        to_write,
        watch_changed,
        toggle_all_variables,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Local;

    use crate::source::{ReadTarget, VarDescriptor, VarType};
    use crate::variable::ViewSchedule;
    use crate::variable::test_support::{param, param_of, read_only, system};

    #[test]
    fn record_write_history_deduplicates_by_numeric_value_and_prepends() {
        let mut history = Vec::new();
        record_write_history(&mut history, "1", 1.0);
        record_write_history(&mut history, "0", 0.0);
        record_write_history(&mut history, "12.5", 12.5);
        assert_eq!(history, vec!["12.5", "0", "1"]);

        record_write_history(&mut history, " 1.0 ", 1.0);
        assert_eq!(history, vec!["1.0", "12.5", "0"]);

        record_write_history(&mut history, "-0", -0.0);
        assert_eq!(history, vec!["-0", "1.0", "12.5"]);

        let mut dirty = vec!["1".into(), "2".into(), "1.0".into(), "2.0".into()];
        record_write_history(&mut dirty, "2", 2.0);
        assert_eq!(dirty, vec!["2", "1"]);
    }

    #[test]
    fn parse_finite_f64_rejects_non_finite_and_invalid_inputs() {
        assert_eq!(parse_finite_f64(" 42.5 "), Some(42.5));
        assert_eq!(parse_finite_f64("NaN"), None);
        assert_eq!(parse_finite_f64("inf"), None);
        assert_eq!(parse_finite_f64("abc"), None);
        assert_eq!(parse_finite_f64(""), None);
    }

    fn click_events(pos: egui::Pos2) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
        ]
    }

    fn find_text_center(output: &egui::FullOutput, text: &str) -> Option<egui::Pos2> {
        output.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(t) if t.galley.text() == text => {
                Some(t.visual_bounding_rect().center())
            }
            _ => None,
        })
    }

    const ALLOW_ALL: VariableListPermissions = VariableListPermissions {
        edit_refs: true,
        clear_dangling: true,
    };

    fn panel_runner(
        ctx: &egui::Context,
    ) -> impl Fn(Vec<egui::Event>, &mut InspectorState) -> (egui::FullOutput, VariablesPanelOutput) + '_
    {
        panel_runner_with(
            ctx,
            ControllerPermissions {
                edit_refs: true,
                write_block: None,
            },
        )
    }

    fn panel_runner_with<'a>(
        ctx: &'a egui::Context,
        permissions: ControllerPermissions<'a>,
    ) -> impl Fn(Vec<egui::Event>, &mut InspectorState) -> (egui::FullOutput, VariablesPanelOutput) + 'a
    {
        let time = Cell::new(0.0);
        move |events: Vec<egui::Event>, inspector: &mut InspectorState| {
            time.set(time.get() + 0.25);
            let input = egui::RawInput {
                time: Some(time.get()),
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(900.0, 600.0),
                )),
                events,
                ..Default::default()
            };
            let mut out = None;
            let mut full = ctx.run_ui(input, |ui| {
                egui::Panel::left("project_panel")
                    .exact_size(310.0)
                    .show(ui, |ui| {
                        out = Some(show_variables(
                            ui,
                            inspector,
                            false,
                            permissions,
                            &mut false,
                            &mut None,
                        ));
                    });
            });
            full.textures_delta.clear();
            (full, out.unwrap())
        }
    }

    #[test]
    fn value_flash_tracks_changed_readbacks_and_fades_out() {
        let ctx = egui::Context::default();
        let run = panel_runner(&ctx);
        let mut state = InspectorState::default();
        let defs = ["a", "b"].map(param);
        state.set_descriptors(defs.to_vec());
        insert_watch_names_at_row(&mut state, 0, &["a".into(), "b".into()]);
        let view = InspectorView::Controller;
        state.set_views(&[ViewSchedule {
            view,
            interval_ms: None,
            vars: vec![0, 1],
        }]);
        let flashed_at = |state: &InspectorState| state.views[&view][&1].flashed_at;
        let initial = vec![1f32.to_bits(), 2f32.to_bits()];
        state.update_values(
            &[0, 1],
            initial.clone(),
            &ReadTarget::AllViews,
            Local::now(),
        );
        state.update_values(&[0, 1], initial, &ReadTarget::AllViews, Local::now());
        assert_eq!(flashed_at(&state), None);
        run(vec![], &mut state);

        state.update_values(
            &[1],
            vec![3f32.to_bits()],
            &ReadTarget::AllViews,
            Local::now(),
        );
        let start = flashed_at(&state).unwrap();
        state.update_values(
            &[1],
            vec![3f32.to_bits()],
            &ReadTarget::AllViews,
            Local::now(),
        );
        assert_eq!(flashed_at(&state), Some(start));
        let set_flash = |state: &mut InspectorState, at| {
            let vars = state.views.get_mut(&view).unwrap();
            vars.get_mut(&1).unwrap().flashed_at = Some(at);
        };
        let white_alpha = |out: &egui::FullOutput, text| {
            let pos = find_text_center(out, text).unwrap();
            out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Rect(r)
                    if r.rect.contains(pos)
                        && r.fill.a() > 0
                        && r.fill == egui::Color32::from_white_alpha(r.fill.a()) =>
                {
                    Some(r.fill.a())
                }
                _ => None,
            })
        };
        let (out, _) = run(vec![], &mut state);
        let bright = white_alpha(&out, "3").unwrap();
        assert_eq!(white_alpha(&out, "1"), None);
        assert_eq!(white_alpha(&out, "b"), None);
        set_flash(&mut state, start - VALUE_FLASH_DURATION / 2);
        let (out, _) = run(vec![], &mut state);
        assert!(white_alpha(&out, "3").unwrap() < bright);
        set_flash(&mut state, start - VALUE_FLASH_DURATION);
        let (out, _) = run(vec![], &mut state);
        assert_eq!(white_alpha(&out, "3"), None);
    }

    #[test]
    fn history_book_previews_invalid_rows_and_edits_column_notes() {
        let ctx = egui::Context::default();
        theme::setup_fonts_and_icons(&ctx);
        theme::apply_theme(&ctx);
        let run = panel_runner(&ctx);
        let mut state = InspectorState::default();
        state.set_descriptors(vec![param("speed")]);
        assert!(insert_watch_names_at_row(&mut state, 0, &["speed".into()]));
        state.history_panel.open = true;
        state.state_history.selected.insert("speed".into());
        state.state_history.edit(0, "speed", "4fd".into());
        run(vec![], &mut state);
        let (out, _) = run(vec![], &mut state);
        let apply = find_text_center(&out, "Apply").unwrap();
        let note = find_text_center(&out, state_popup::ICON_NOTE).unwrap();
        let invalid = find_text_center(&out, "4fd").unwrap();
        let label = find_text_center(&out, "speed").unwrap();
        assert!(apply.y < note.y && note.y < invalid.y);
        let (out, _) = run(vec![egui::Event::PointerMoved(apply)], &mut state);
        let filled = |pos, color| {
            out.shapes.iter().any(|s|
            matches!(&s.shape, egui::Shape::Rect(r) if r.fill == color && r.rect.contains(pos)))
        };
        assert!(filled(label, state_popup::PREVIEW_FILL));
        assert!(filled(
            invalid + egui::vec2(0., 24.),
            state_popup::PREVIEW_FILL
        ));
        assert!(!filled(invalid, theme::SELECT_BG));
        assert!(run(click_events(apply), &mut state).1.to_write.is_empty());
        run(click_events(note), &mut state);
        run(vec![], &mut state);
        let (out, result) = run(vec![egui::Event::Text("低速启动".into())], &mut state);
        assert!(result.to_write.is_empty());
        assert_eq!(state.state_history.note(0), "低速启动");
        let done = find_text_center(&out, "Done").unwrap();
        run(click_events(done), &mut state);
        assert!(state.history_panel.open);
        let (out, _) = run(vec![], &mut state);
        assert!(find_text_center(&out, "Done").is_none());
        run(vec![egui::Event::PointerMoved(note)], &mut state);
        run(vec![], &mut state);
        run(vec![], &mut state);
        let (out, _) = run(vec![], &mut state);
        assert!(find_text_center(&out, "低速启动").is_some());
    }

    #[test]
    fn history_book_right_edge_drags_to_resize() {
        let ctx = egui::Context::default();
        theme::setup_fonts_and_icons(&ctx);
        theme::apply_theme(&ctx);
        let run = panel_runner(&ctx);
        let mut state = InspectorState::default();
        state.set_descriptors(vec![param("speed")]);
        assert!(insert_watch_names_at_row(&mut state, 0, &["speed".into()]));
        state.history_panel.open = true;
        let popup_rect = |out: &egui::FullOutput| {
            out.shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Rect(r)
                        if r.fill == theme::BG_BODY
                            && r.corner_radius == egui::CornerRadius::same(9) =>
                    {
                        Some(r.rect)
                    }
                    _ => None,
                })
                .expect("history book should be open")
        };
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        // Press `grab` points off the edge, drag to `x`, release, and return the new rect.
        let drag_edge = |state: &mut InspectorState, grab: f32, x: f32| {
            run(vec![], state);
            let rect = popup_rect(&run(vec![], state).0);
            let from = egui::pos2(rect.right() + grab, rect.center().y);
            let to = egui::pos2(x, from.y);
            run(vec![egui::Event::PointerMoved(from)], state);
            run(vec![button(from, true)], state);
            run(vec![egui::Event::PointerMoved(to)], state);
            let (_, result) = run(vec![button(to, false)], state);
            assert!(result.to_write.is_empty());
            assert!(state.history_panel.open);
            popup_rect(&run(vec![], state).0)
        };

        run(vec![], &mut state);
        let full = popup_rect(&run(vec![], &mut state).0);
        assert_eq!(full.right(), 896.0); // fills the 900 pt screen by default
        assert_eq!(state.history_panel.width, None);

        let narrow = drag_edge(&mut state, -2.0, 650.0);
        assert_eq!((narrow.left(), narrow.right()), (full.left(), 650.0));
        assert_eq!(narrow.y_range(), full.y_range());

        // The outer half of the handle must resize too, not count as a click outside.
        let wider = drag_edge(&mut state, 3.0, 750.0);
        assert_eq!(wider.right(), 750.0);

        // One whole column always stays visible, and the screen edge is the limit.
        let min = drag_edge(&mut state, -2.0, 5.0);
        assert!(min.width() > 34.0 && min.width() < narrow.width());
        run(vec![], &mut state);
        assert!(find_text_center(&run(vec![], &mut state).0, "Apply").is_some());
        assert_eq!(drag_edge(&mut state, -2.0, 2000.0), full);

        // Reopening keeps the chosen width.
        drag_edge(&mut state, -2.0, 650.0);
        state.history_panel.open = false;
        run(vec![], &mut state);
        state.history_panel.open = true;
        run(vec![], &mut state);
        assert_eq!(popup_rect(&run(vec![], &mut state).0), narrow);
    }

    #[test]
    fn state_popup_edits_previews_and_writes_selected_cells_in_sync() {
        let ctx = egui::Context::default();
        theme::setup_fonts_and_icons(&ctx);
        theme::apply_theme(&ctx);
        let run = panel_runner(&ctx);
        let mut state = InspectorState::default();
        let defs: Vec<_> = ["a", "b", "c"].into_iter().map(param).collect();
        state.set_descriptors(defs.to_vec());
        assert!(insert_watch_names_at_row(
            &mut state,
            2,
            &["a".into(), "b".into(), "a".into()]
        ));
        assert!(insert_watch_names_at_row(
            &mut state,
            32,
            &["a".into(), "c".into()]
        ));
        assert_eq!(state.watch_vars.len(), 3);
        assert!(!apply_watch_pick(&mut state, 2, &["b".into()]));
        state.state_history.record(&defs, &[(0, 123.), (1, 456.)]);
        run(vec![], &mut state);
        let (out, _) = run(vec![], &mut state);
        let toggle = find_text_center(&out, HISTORY_BOOK_LABEL).unwrap();
        let list = find_text_center(&out, "Variable List").unwrap();
        assert!(list.x < toggle.x && (list.y - toggle.y).abs() < 3.0);
        run(click_events(toggle), &mut state);
        let (out, _) = run(vec![], &mut state);
        let switch = find_text_center(&out, "<-").unwrap();
        assert!(
            out.shapes
                .iter()
                .any(|s| matches!(&s.shape, egui::Shape::Rect(r)
            if r.fill == theme::WIDGET_BG && r.rect.contains(switch)
                && r.rect.size() == egui::vec2(34.0, 24.0)
                && r.corner_radius == egui::CornerRadius::ZERO))
        );
        assert!(
            out.shapes
                .iter()
                .any(|s| matches!(&s.shape, egui::Shape::Text(t)
            if t.pos.x > switch.x && t.galley.text() == "Value"))
        );
        let apply = find_text_center(&out, "Apply").unwrap();
        let pin = find_text_center(&out, state_popup::ICON_PIN).unwrap();
        assert!(pin.x > apply.x);
        assert!(find_text_center(&out, "Pin").is_none());
        let first = find_text_center(&out, "123").unwrap();
        let second = find_text_center(&out, "456").unwrap();
        assert!((first.y - find_text_center(&out, "a").unwrap().y).abs() < 3.);
        assert!(run(click_events(apply), &mut state).1.to_write.is_empty());
        run(click_events(switch), &mut state);
        assert!(state.state_history.selected.contains("a"));
        let (out, _) = run(vec![egui::Event::PointerMoved(apply)], &mut state);
        let blue = |pos| {
            out.shapes.iter().any(|s| {
                matches!(&s.shape, egui::Shape::Rect(r)
            if r.fill == theme::SELECT_BG && r.rect.contains(pos))
            })
        };
        let white = |pos| {
            out.shapes.iter().any(|s| {
                matches!(&s.shape, egui::Shape::Rect(r)
                    if r.fill == state_popup::PREVIEW_FILL && r.rect.contains(pos))
            })
        };
        let label = find_text_center(&out, "a").unwrap();
        assert!(white(label));
        assert!(!white(find_text_center(&out, "b").unwrap()));
        assert!(white(second)); // preview column, unselected row
        assert!(white(first + egui::vec2(150., 0.))); // selected row, other column
        assert!(!white(second + egui::vec2(150., 0.)));
        let text_left = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "123" => Some(t.pos.x),
                _ => None,
            })
            .unwrap();
        let cell_left = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.fill == theme::SELECT_BG && r.rect.contains(first) => {
                    Some(r.rect.left())
                }
                _ => None,
            })
            .unwrap();
        assert!((text_left - cell_left - 8.).abs() < 1.5);
        assert!(blue(first));
        assert!(!blue(second));
        run(click_events(pin), &mut state);
        assert_eq!(state.state_history.pin_count(), 1);
        run(vec![], &mut state);
        assert_eq!(
            run(click_events(apply), &mut state).1.to_write,
            vec![(0, 123.)]
        );
        let flashing =
            |state: &InspectorState, i| state.flash_age(InspectorView::Controller, i).is_some();
        assert!(flashing(&state, 0));
        assert!(!flashing(&state, 1));
        assert!(state.state_history.column(1).is_none());
        assert_eq!(state.state_history.column(0).unwrap()["b"], "456");

        // Edit an empty cell without writing, then use its Apply button.
        let third_apply = out
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text() == "Apply" => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
            .nth(2)
            .unwrap();
        let third = egui::pos2(third_apply.x, first.y);
        run(click_events(third), &mut state);
        assert!(
            run(vec![egui::Event::Text("7".into())], &mut state)
                .1
                .to_write
                .is_empty()
        );
        assert_eq!(state.planned_writes(2), vec![(0, 7.)]);
        run(vec![], &mut state); // let the edited column enable its Apply button
        assert_eq!(
            run(click_events(third_apply), &mut state).1.to_write,
            vec![(0, 7.)]
        );

        // Reapplying an unpinned column must not shift it or age the history.
        let before = toml::to_string(&state.state_history).unwrap();
        for _ in 0..11 {
            assert_eq!(
                run(click_events(third_apply), &mut state).1.to_write,
                vec![(0, 7.)]
            );
        }
        assert_eq!(toml::to_string(&state.state_history).unwrap(), before);

        let wheel = egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0., -24.),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Trackpad,
            modifiers: egui::Modifiers::NONE,
        };
        run(vec![egui::Event::PointerMoved(first), wheel], &mut state);
        run(vec![], &mut state); // let the scroll offset settle
        let (out, _) = run(vec![], &mut state);
        let scrolled = find_text_center(&out, "123").unwrap();
        assert!(scrolled.y < first.y);
        assert!((scrolled.y - find_text_center(&out, "a").unwrap().y).abs() < 3.);
        assert!(move_watch_to_row(&mut state, 2, 7));
        assert_eq!(state.planned_writes(0), vec![(0, 123.)]);
        state.watch_vars.retain(|w| w.row != 7);
        state.watch_list_changed();
        assert!(insert_watch_names_at_row(&mut state, 7, &["a".into()]));
        assert!(state.planned_writes(0).is_empty());
        assert_eq!(state.state_history.column(0).unwrap()["a"], "123");
    }

    #[test]
    fn value_button_opens_popup_and_sends_writes_from_confirm_and_history() {
        let ctx = egui::Context::default();
        let mut inspector = InspectorState::default();
        inspector.set_descriptors(vec![param("ctrlModeCmd")]);
        inspector.update_values(
            &[0],
            vec![3f32.to_bits()],
            &ReadTarget::AllViews,
            Local::now(),
        );
        inspector.watch_vars.push(WatchEntry {
            var_name: "ctrlModeCmd".into(),
            descriptor_index: Some(0),
            row: 0,
            write_buf: String::new(),
            write_history: vec!["6".into()],
        });

        let run_frame = panel_runner(&ctx);

        // Initial layout frames
        let _ = run_frame(vec![], &mut inspector);
        let (full, _) = run_frame(vec![], &mut inspector);
        let value_pos = find_text_center(&full, "3").expect("value button should be visible");
        assert!(find_text_center(&full, "Write All").is_none());
        let all_vars_pos = find_text_center(&full, "Variable List")
            .expect("Variable List button should appear in Variable Controller");

        // Click All Variables button -> signals toggle
        let (_, panel_out) = run_frame(click_events(all_vars_pos), &mut inspector);
        assert!(panel_out.toggle_all_variables);

        // Click value button -> opens popup on the right
        let (_, panel_out) = run_frame(click_events(value_pos), &mut inspector);
        assert!(panel_out.to_write.is_empty());
        assert_eq!(inspector.active_write_popup, Some(0));
        // Let the new Area / ScrollArea finish its sizing pass
        let (full, _) = run_frame(vec![], &mut inspector);
        let hist_pos = find_text_center(&full, "6").expect("history button should appear");
        assert!(
            hist_pos.x > value_pos.x,
            "popup should open to the right of the value button"
        );

        // Click history button "6" -> immediately sends write 6.0
        let (_, panel_out) = run_frame(click_events(hist_pos), &mut inspector);
        assert_eq!(panel_out.to_write, vec![(0, 6.0)]);
        assert!(inspector.flash_age(InspectorView::Controller, 0).is_some());
        inspector.views.clear();

        // Type new input and click checkmark button -> immediately sends write and records history
        inspector.watch_vars[0].write_buf = "12.5".into();
        let (full, _) = run_frame(vec![], &mut inspector);
        let check_pos = find_text_center(&full, ICON_CHECK).expect("check button should appear");
        let (_, panel_out) = run_frame(click_events(check_pos), &mut inspector);
        assert_eq!(panel_out.to_write, vec![(0, 12.5)]);
        assert!(inspector.flash_age(InspectorView::Controller, 0).is_some());
        assert_eq!(
            inspector.state_history.column(0).unwrap()["ctrlModeCmd"],
            "12.5"
        );
        assert_eq!(
            inspector.state_history.column(1).unwrap()["ctrlModeCmd"],
            "6"
        );
        assert_eq!(inspector.watch_vars[0].write_history, vec!["12.5", "6"]);
        assert!(inspector.watch_vars[0].write_buf.is_empty());

        // Click non-first history button "6" -> blue highlight while pressed, no lingering highlight after reorder
        let (full, _) = run_frame(vec![], &mut inspector);
        let hist_pos = find_text_center(&full, "6").expect("history button 6 should appear");
        let rect_fill_at = |out: &egui::FullOutput, pos: egui::Pos2| {
            out.shapes.iter().rev().find_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.rect.contains(pos) => Some(r.fill),
                _ => None,
            })
        };
        let (pressed_out, _) = run_frame(
            vec![
                egui::Event::PointerMoved(hist_pos),
                egui::Event::PointerButton {
                    pos: hist_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            &mut inspector,
        );
        assert_eq!(rect_fill_at(&pressed_out, hist_pos), Some(theme::SELECT_BG));
        let (_, panel_out) = run_frame(
            vec![egui::Event::PointerButton {
                pos: hist_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            &mut inspector,
        );
        assert_eq!(panel_out.to_write, vec![(0, 6.0)]);
        assert_eq!(inspector.watch_vars[0].write_history, vec!["6", "12.5"]);
        let (after_out, _) = run_frame(vec![], &mut inspector);
        assert_eq!(rect_fill_at(&after_out, hist_pos), Some(theme::WIDGET_BG));

        // Re-entering a numerically equivalent value promotes it to the front without duplicates
        inspector.watch_vars[0].write_buf = "12.50".into();
        let (full, _) = run_frame(vec![], &mut inspector);
        let check_pos = find_text_center(&full, ICON_CHECK).expect("check button should appear");
        let (_, panel_out) = run_frame(click_events(check_pos), &mut inspector);
        assert_eq!(panel_out.to_write, vec![(0, 12.5)]);
        assert_eq!(inspector.watch_vars[0].write_history, vec!["12.50", "6"]);

        // Click Clear History -> empties history
        let (full, _) = run_frame(vec![], &mut inspector);
        let clear_pos =
            find_text_center(&full, "Clear History").expect("Clear History button should appear");
        let (_, _) = run_frame(click_events(clear_pos), &mut inspector);
        assert!(inspector.watch_vars[0].write_history.is_empty());

        // Click outside popup -> closes popup
        let (_, _) = run_frame(click_events(egui::pos2(800.0, 500.0)), &mut inspector);
        assert!(inspector.active_write_popup.is_none());
    }

    #[test]
    fn name_cell_picker_inserts_single_var_and_expands_struct_rows() {
        let ctx = egui::Context::default();
        let mut inspector = InspectorState::default();
        inspector.set_descriptors(["speed", "uvw.u", "uvw.v", "uvw.w"].map(param).to_vec());

        let run_frame = panel_runner(&ctx);

        // Initial frames: 0 populated rows + trailing empty rows
        let _ = run_frame(vec![], &mut inspector);
        let (full, _) = run_frame(vec![], &mut inspector);
        let name_hdr = find_text_center(&full, "Variable").expect("Variable header");
        // Single-click first empty row right below the Variable header opens picker
        let empty_row_0 = egui::pos2(name_hdr.x, name_hdr.y + 24.0);
        let (_, _) = run_frame(click_events(empty_row_0), &mut inspector);
        let (full, _) = run_frame(vec![], &mut inspector);
        let speed_item = find_text_center(&full, "speed").expect("speed option in picker");
        let (_, panel_out) = run_frame(click_events(speed_item), &mut inspector);
        assert!(panel_out.watch_changed);
        assert_eq!(
            inspector
                .watch_vars
                .iter()
                .map(|w| w.var_name.as_str())
                .collect::<Vec<_>>(),
            vec!["speed"]
        );

        // Let egui update layer hit-testing after the popup closes
        let _ = run_frame(vec![], &mut inspector);

        // Click row 4 (leaving rows 1..4 blank in the middle) and pick struct "uvw"
        // -> inserts 3 rows starting directly at row 4 (rows 4, 5, 6).
        let empty_row_4 = egui::pos2(name_hdr.x, name_hdr.y + 24.0 * 5.0);
        let (_, _) = run_frame(click_events(empty_row_4), &mut inspector);
        let (full, _) = run_frame(vec![], &mut inspector);
        let uvw_item = find_text_center(&full, "uvw").expect("uvw struct in picker");
        let (_, panel_out) = run_frame(click_events(uvw_item), &mut inspector);
        assert!(panel_out.watch_changed);
        assert_eq!(
            inspector
                .watch_vars
                .iter()
                .map(|w| (w.row, w.var_name.as_str()))
                .collect::<Vec<_>>(),
            vec![(0, "speed"), (4, "uvw.u"), (5, "uvw.v"), (6, "uvw.w")]
        );

        // Picking an already-watched variable ("speed") into another row is ignored.
        assert!(!apply_watch_pick(&mut inspector, 2, &["speed".into()]));
        assert_eq!(
            inspector
                .watch_vars
                .iter()
                .map(|w| (w.row, w.var_name.as_str()))
                .collect::<Vec<_>>(),
            vec![(0, "speed"), (4, "uvw.u"), (5, "uvw.v"), (6, "uvw.w")]
        );

        // Open picker on populated row 0 ("speed"), type a filter,
        // clear it with the circular X, then clear the cell with the red trash button.
        let _ = run_frame(vec![], &mut inspector);
        let (_, _) = run_frame(click_events(empty_row_0), &mut inspector);
        let (full, _) = run_frame(vec![egui::Event::Text("uvw".into())], &mut inspector);
        let cur_filter = ctx
            .data(|d| d.get_temp::<ActiveVarPicker>(active_var_picker_id()))
            .map(|p| p.filter)
            .unwrap_or_default();
        assert_eq!(
            cur_filter, "uvw",
            "search input should be focused and receive text"
        );
        // Filter hides "speed" from picker list while keeping "uvw".
        assert!(find_text_center(&full, "uvw").is_some());
        let circles: Vec<_> = full
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Circle(c) => Some((c.center, c.radius, c.fill)),
                _ => None,
            })
            .collect();
        let clear_circle_pos = circles
            .iter()
            .find_map(|&(center, _, fill)| (fill == theme::TEXT_DEFAULT).then_some(center))
            .unwrap_or_else(|| panic!("no bright circular X button; circles={circles:?}"));
        let _ = run_frame(click_events(clear_circle_pos), &mut inspector);
        let (full, _) = run_frame(vec![], &mut inspector);
        // After clicking circular X, filter is cleared (circle turns muted grey) and popup stays open.
        assert!(is_var_picker_open(
            &ctx,
            &VarPickerOwner::VariableController,
            0
        ));
        let filter_after_clear = ctx
            .data(|d| d.get_temp::<ActiveVarPicker>(active_var_picker_id()))
            .map(|p| p.filter)
            .unwrap_or_default();
        assert!(filter_after_clear.is_empty());
        assert!(
            full.shapes
                .iter()
                .any(|s| matches!(&s.shape, egui::Shape::Circle(c) if c.fill == theme::WIDGET_BG)),
            "circular X button should turn grey when search filter is empty"
        );
        assert!(find_text_center(&full, "uvw").is_some());

        let trash_btn = find_text_center(&full, ICON_TRASH).expect("trash button in picker");
        assert!(
            full.shapes.iter().any(|s| matches!(
                &s.shape,
                egui::Shape::Rect(r) if r.fill == theme::RED && r.rect.contains(trash_btn)
            )),
            "trash button should have red background when cell is occupied"
        );
        let (_, panel_out) = run_frame(click_events(trash_btn), &mut inspector);
        assert!(panel_out.watch_changed);
        assert!(!is_var_picker_open(
            &ctx,
            &VarPickerOwner::VariableController,
            0
        ));
        assert_eq!(
            inspector
                .watch_vars
                .iter()
                .map(|w| (w.row, w.var_name.as_str()))
                .collect::<Vec<_>>(),
            vec![(4, "uvw.u"), (5, "uvw.v"), (6, "uvw.w")]
        );
    }

    #[test]
    fn name_cell_picker_delete_key_clears_occupied_cell() {
        let ctx = egui::Context::default();
        let mut inspector = InspectorState::default();
        let vars = vec![param("alpha"), param("beta")];
        inspector.set_descriptors(vars);
        apply_watch_pick(&mut inspector, 0, &["alpha".into()]);
        apply_watch_pick(&mut inspector, 2, &["beta".into()]);

        let key_press = |key| {
            vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]
        };

        let run_frame = panel_runner(&ctx);
        let _ = run_frame(vec![], &mut inspector);
        let (full, _) = run_frame(vec![], &mut inspector);
        let alpha_pos = find_text_center(&full, "alpha").expect("alpha cell");

        // Open picker on row 0 ("alpha") and press Delete -> clears row 0 and closes picker.
        let _ = run_frame(click_events(alpha_pos), &mut inspector);
        assert!(is_var_picker_open(
            &ctx,
            &VarPickerOwner::VariableController,
            0
        ));
        let (_, panel_out) = run_frame(key_press(egui::Key::Delete), &mut inspector);
        assert!(panel_out.watch_changed);
        assert!(!is_var_picker_open(
            &ctx,
            &VarPickerOwner::VariableController,
            0
        ));
        assert_eq!(
            inspector
                .watch_vars
                .iter()
                .map(|w| (w.row, w.var_name.as_str()))
                .collect::<Vec<_>>(),
            vec![(2, "beta")]
        );

        // Open picker on now-empty row 0 and press Delete -> closes picker, other rows untouched.
        let _ = run_frame(vec![], &mut inspector);
        let _ = run_frame(click_events(alpha_pos), &mut inspector);
        assert!(is_var_picker_open(
            &ctx,
            &VarPickerOwner::VariableController,
            0
        ));
        let (_, panel_out) = run_frame(key_press(egui::Key::Delete), &mut inspector);
        assert!(!panel_out.watch_changed);
        assert!(!is_var_picker_open(
            &ctx,
            &VarPickerOwner::VariableController,
            0
        ));
        assert_eq!(
            inspector
                .watch_vars
                .iter()
                .map(|w| (w.row, w.var_name.as_str()))
                .collect::<Vec<_>>(),
            vec![(2, "beta")]
        );

        // Open picker on row 2 ("beta"), type a filter, move left and press Delete:
        // edits the filter text instead of clearing the cell.
        let (full, _) = run_frame(vec![], &mut inspector);
        let beta_pos = find_text_center(&full, "beta").expect("beta cell");
        let _ = run_frame(click_events(beta_pos), &mut inspector);
        let _ = run_frame(vec![egui::Event::Text("ab".into())], &mut inspector);
        let _ = run_frame(key_press(egui::Key::ArrowLeft), &mut inspector);
        let (_, panel_out) = run_frame(key_press(egui::Key::Delete), &mut inspector);
        assert!(!panel_out.watch_changed);
        assert!(is_var_picker_open(
            &ctx,
            &VarPickerOwner::VariableController,
            2
        ));
        let filter = ctx
            .data(|d| d.get_temp::<ActiveVarPicker>(active_var_picker_id()))
            .map(|p| p.filter)
            .unwrap_or_default();
        assert_eq!(filter, "a");

        // Deleting the last character leaves filter empty without clearing the cell;
        // pressing Delete again when filter is empty clears row 2.
        let _ = run_frame(key_press(egui::Key::ArrowLeft), &mut inspector);
        let (_, panel_out) = run_frame(key_press(egui::Key::Delete), &mut inspector);
        assert!(!panel_out.watch_changed);
        assert!(is_var_picker_open(
            &ctx,
            &VarPickerOwner::VariableController,
            2
        ));
        let (_, panel_out) = run_frame(key_press(egui::Key::Delete), &mut inspector);
        assert!(panel_out.watch_changed);
        assert!(!is_var_picker_open(
            &ctx,
            &VarPickerOwner::VariableController,
            2
        ));
        assert!(inspector.watch_vars.is_empty());
    }

    #[test]
    fn name_cell_picker_restores_full_height_after_search_and_reopen() {
        let ctx = egui::Context::default();
        let mut inspector = InspectorState::default();
        let vars: Vec<VarDescriptor> = (0..20).map(|i| param(format!("var_{i:02}"))).collect();
        inspector.set_descriptors(vars);

        let key_press = |key| {
            vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]
        };
        let popup_height = |ctx: &egui::Context, row: usize| {
            let popup_id = egui::Id::unique((
                "var_name_picker_popup",
                format!("{:?}", VarPickerOwner::VariableController),
                row,
            ));
            ctx.memory(|m| m.area_rect(popup_id))
                .expect("picker area should exist")
                .height()
        };

        let run_frame = panel_runner(&ctx);
        let _ = run_frame(vec![], &mut inspector);
        let (full, _) = run_frame(vec![], &mut inspector);
        let name_hdr = find_text_center(&full, "Variable").expect("Variable header");
        let empty_row_0 = egui::pos2(name_hdr.x, name_hdr.y + 24.0);

        // 1. Open cell 0 picker -> should expand up to VAR_PICKER_MAX_HEIGHT + header.
        let _ = run_frame(click_events(empty_row_0), &mut inspector);
        let _ = run_frame(vec![], &mut inspector);
        let initial_height = popup_height(&ctx, 0);
        assert!(
            initial_height >= VAR_PICKER_MAX_HEIGHT,
            "initial picker height {initial_height} should include full scroll list"
        );

        // 2. Search for a single variable -> popup shrinks around the 1 match.
        let _ = run_frame(vec![egui::Event::Text("var_00".into())], &mut inspector);
        let _ = run_frame(vec![], &mut inspector);
        let filtered_height = popup_height(&ctx, 0);
        assert!(
            filtered_height < initial_height - 100.0,
            "filtered picker height {filtered_height} should shrink from {initial_height}"
        );

        // 3. Close picker with Escape and reopen the same cell 0.
        let _ = run_frame(key_press(egui::Key::Escape), &mut inspector);
        assert!(!is_var_picker_open(
            &ctx,
            &VarPickerOwner::VariableController,
            0
        ));
        let _ = run_frame(vec![], &mut inspector);
        let _ = run_frame(click_events(empty_row_0), &mut inspector);
        let _ = run_frame(vec![], &mut inspector);
        assert!(is_var_picker_open(
            &ctx,
            &VarPickerOwner::VariableController,
            0
        ));
        let reopened_height = popup_height(&ctx, 0);
        assert!(
            (reopened_height - initial_height).abs() < 2.0,
            "reopened picker height {reopened_height} should match initial height {initial_height}"
        );

        // 4. Also verify clearing the search while open restores full height.
        let _ = run_frame(vec![egui::Event::Text("zzz_none".into())], &mut inspector);
        let (full, _) = run_frame(vec![], &mut inspector);
        let clear_circle_pos = full
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Circle(c) if c.fill == theme::TEXT_DEFAULT => Some(c.center),
                _ => None,
            })
            .expect("bright circular X button");
        let _ = run_frame(click_events(clear_circle_pos), &mut inspector);
        let _ = run_frame(vec![], &mut inspector);
        let cleared_height = popup_height(&ctx, 0);
        assert!(
            (cleared_height - initial_height).abs() < 2.0,
            "cleared-search picker height {cleared_height} should match initial height {initial_height}"
        );
    }

    #[test]
    fn dangling_controller_row_renders_red_strikethrough_and_red_dash_and_blocks_write_popup() {
        let ctx = egui::Context::default();
        let mut inspector = InspectorState::default();
        let vars = vec![param("live.var")];
        inspector.set_descriptors(vars);
        inspector.update_values(
            &[0],
            vec![7.5f32.to_bits()],
            &ReadTarget::AllViews,
            Local::now(),
        );
        inspector.watch_vars.push(WatchEntry {
            var_name: "live.var".into(),
            descriptor_index: Some(0),
            row: 0,
            write_buf: String::new(),
            write_history: Vec::new(),
        });
        inspector.watch_vars.push(WatchEntry {
            var_name: "gone.var".into(),
            descriptor_index: None,
            row: 1,
            write_buf: String::new(),
            write_history: vec!["42".into()],
        });

        let run_frame = panel_runner(&ctx);
        let _ = run_frame(vec![], &mut inspector);
        let (full, _) = run_frame(vec![], &mut inspector);

        let name_shape = full
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "gone.var" => Some(t),
                _ => None,
            })
            .expect("dangling variable name should still render");
        assert_eq!(name_shape.galley.job.sections[0].format.color, theme::RED);
        assert_eq!(
            name_shape.galley.job.sections[0].format.strikethrough,
            egui::Stroke::new(1.0_f32, theme::RED)
        );

        let dash_shape = full
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "-" => Some(t),
                _ => None,
            })
            .expect("dangling variable value should render '-'");
        assert_eq!(dash_shape.galley.job.sections[0].format.color, theme::RED);

        // Clicking the red '-' value cell must not open the write popup.
        let dash_pos = dash_shape.visual_bounding_rect().center();
        let _ = run_frame(click_events(dash_pos), &mut inspector);
        assert_eq!(inspector.active_write_popup, None);
    }

    #[test]
    fn only_parameters_open_the_write_popup() {
        let ctx = egui::Context::default();
        theme::setup_fonts_and_icons(&ctx);
        theme::apply_theme(&ctx);
        let run = panel_runner(&ctx);
        let mut state = InspectorState::default();
        state.set_descriptors(vec![param("gain"), read_only("speed"), system("sys_state")]);
        assert!(insert_watch_names_at_row(
            &mut state,
            0,
            &["gain".into(), "speed".into(), "sys_state".into()]
        ));
        let values = [1f32, 2f32, 3f32].map(f32::to_bits).to_vec();
        state.update_values(&[0, 1, 2], values, &ReadTarget::AllViews, Local::now());

        run(vec![], &mut state);
        let (out, _) = run(vec![], &mut state);
        assert!(find_text_center(&out, "SYS").is_some());
        for observable in ["2", "3"] {
            let pos = find_text_center(&out, observable).unwrap();
            run(click_events(pos), &mut state);
            assert_eq!(state.active_write_popup, None, "{observable}");
        }
        run(
            click_events(find_text_center(&out, "1").unwrap()),
            &mut state,
        );
        assert_eq!(state.active_write_popup, Some(0));

        // The history book neither offers nor applies read-only rows.
        state.active_write_popup = None;
        state.history_panel.open = true;
        for name in ["gain", "speed"] {
            state.state_history.selected.insert(name.into());
            state.state_history.edit(0, name, "5".into());
        }
        assert_eq!(state.planned_writes(0), vec![(0, 5.0)]);
        run(vec![], &mut state);
        let (out, _) = run(vec![], &mut state);
        let switches = out
            .shapes
            .iter()
            .filter(|shape| matches!(&shape.shape, egui::Shape::Text(t) if t.galley.text() == "<-"))
            .count();
        assert_eq!(switches, 1);
    }

    #[test]
    fn blocked_writes_leave_no_trace_in_any_history() {
        let ctx = egui::Context::default();
        theme::setup_fonts_and_icons(&ctx);
        theme::apply_theme(&ctx);
        let run = panel_runner_with(
            &ctx,
            ControllerPermissions {
                edit_refs: true,
                write_block: Some("Not connected"),
            },
        );
        let mut state = InspectorState::default();
        state.set_descriptors(vec![param("gain")]);
        assert!(insert_watch_names_at_row(&mut state, 0, &["gain".into()]));
        state.update_values(
            &[0],
            vec![1f32.to_bits()],
            &ReadTarget::AllViews,
            Local::now(),
        );
        state.watch_vars[0].write_history = vec!["6".into()];

        run(vec![], &mut state);
        let (out, _) = run(vec![], &mut state);
        run(
            click_events(find_text_center(&out, "1").unwrap()),
            &mut state,
        );
        assert_eq!(state.active_write_popup, Some(0));
        state.watch_vars[0].write_buf = "12.5".into();
        run(vec![], &mut state);
        let (out, _) = run(vec![], &mut state);
        assert!(find_text_center(&out, "Not connected").is_some());
        for target in ["6", ICON_CHECK] {
            let pos = find_text_center(&out, target).unwrap();
            assert!(run(click_events(pos), &mut state).1.to_write.is_empty());
        }

        state.active_write_popup = None;
        state.history_panel.open = true;
        state.state_history.selected.insert("gain".into());
        state.state_history.edit(0, "gain", "5".into());
        run(vec![], &mut state);
        let (out, _) = run(vec![], &mut state);
        let apply = find_text_center(&out, "Apply").unwrap();
        assert!(run(click_events(apply), &mut state).1.to_write.is_empty());

        assert_eq!(state.watch_vars[0].write_history, ["6"]);
        assert!(state.state_history.column(1).is_none());
        assert_eq!(state.flash_age(InspectorView::Controller, 0), None);
    }

    #[test]
    fn protected_variable_references_cannot_be_edited() {
        let ctx = egui::Context::default();
        theme::setup_fonts_and_icons(&ctx);
        theme::apply_theme(&ctx);
        let run = panel_runner_with(
            &ctx,
            ControllerPermissions {
                edit_refs: false,
                write_block: None,
            },
        );
        let mut state = InspectorState::default();
        state.set_descriptors(vec![param("gain")]);
        assert!(insert_watch_names_at_row(&mut state, 0, &["gain".into()]));
        run(vec![], &mut state);
        let (out, _) = run(vec![], &mut state);
        let name = find_text_center(&out, "gain").unwrap();
        run(click_events(name), &mut state);
        for row in 0..2 {
            assert!(!is_var_picker_open(
                &ctx,
                &VarPickerOwner::VariableController,
                row
            ));
        }
        run(click_events(name + egui::vec2(0.0, 24.0)), &mut state);
        assert!(!is_var_picker_open(
            &ctx,
            &VarPickerOwner::VariableController,
            1
        ));
    }

    #[test]
    fn variable_list_shows_right_aligned_types_and_bottom_dangling_section() {
        let ctx = egui::Context::default();
        theme::setup_fonts_and_icons(&ctx);
        theme::apply_theme(&ctx);

        let mut inspector = InspectorState::default();
        let vars = vec![param("motor_speed"), param_of("ctrl_mode", VarType::I32)];
        inspector.set_descriptors(vars);
        inspector.watch_vars.push(WatchEntry {
            var_name: "old.ctrl_var".into(),
            descriptor_index: None,
            row: 0,
            write_buf: String::new(),
            write_history: Vec::new(),
        });

        let mut tiles = egui_tiles::Tiles::default();
        let mut df = crate::wave::pane::ViewPane::new("DF", crate::wave::pane::PaneKind::Dataframe);
        df.add_series("old.df_var".into(), egui::Color32::WHITE);
        df.add_series("old.ctrl_var".into(), egui::Color32::WHITE);
        df.add_series("motor_speed".into(), egui::Color32::WHITE);
        let root = tiles.insert_pane(df);
        let tree = egui_tiles::Tree::new(egui::Id::unique("test_tree"), root, tiles);

        let dangling = collect_dangling_vars(&inspector, &tree);
        assert_eq!(dangling, vec!["old.ctrl_var", "old.df_var"]);

        let mut filter = String::new();
        let run_window = |dangling_list: &[String], filter: &mut String| {
            let mut out = egui::FullOutput::default();
            for _ in 0..2 {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::pos2(0.0, 0.0),
                        egui::vec2(900.0, 600.0),
                    )),
                    ..Default::default()
                };
                out = ctx.run_ui(input, |ui| {
                    egui::Window::new("Variable List")
                        .fixed_pos(egui::pos2(20.0, 20.0))
                        .fixed_size(egui::vec2(680.0, 440.0))
                        .show(ui.ctx(), |ui| {
                            show_all_variables(ui, &inspector, dangling_list, filter, ALLOW_ALL);
                        });
                });
                out.textures_delta.clear();
            }
            out
        };

        let out = run_window(&dangling, &mut filter);
        let find_text = |needle: &str| {
            out.shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == needle => Some(t),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing text {needle:?}"))
        };

        let speed_text = find_text("motor_speed");
        let float_type = find_text("F32");
        let int_type = find_text("I32");
        assert!(
            float_type.visual_bounding_rect().left() > speed_text.visual_bounding_rect().right(),
            "type label should sit right-aligned to the right of the variable name"
        );
        assert!(
            (float_type.visual_bounding_rect().right() - int_type.visual_bounding_rect().right())
                .abs()
                <= 2.0,
            "type labels should be right-aligned to the same edge"
        );

        let dangling_shape = find_text("old.df_var");
        assert_eq!(
            dangling_shape.galley.job.sections[0].format.color,
            theme::RED
        );
        assert_eq!(
            dangling_shape.galley.job.sections[0].format.strikethrough,
            egui::Stroke::new(1.0_f32, theme::RED)
        );
        assert!(
            dangling_shape.visual_bounding_rect().top()
                > speed_text.visual_bounding_rect().bottom(),
            "dangling variables should appear at the bottom below regular entries"
        );
    }

    #[test]
    fn variable_list_bottom_clear_button_stays_visible_and_clears_all_dangling_vars() {
        let ctx = egui::Context::default();
        theme::setup_fonts_and_icons(&ctx);
        theme::apply_theme(&ctx);

        let mut inspector = InspectorState::default();
        let vars: Vec<VarDescriptor> = (0..50).map(|i| param(format!("live_var_{i:02}"))).collect();
        inspector.set_descriptors(vars);

        inspector.watch_vars.push(WatchEntry {
            var_name: "live_var_00".into(),
            descriptor_index: Some(0),
            row: 0,
            write_buf: String::new(),
            write_history: Vec::new(),
        });
        inspector.watch_vars.push(WatchEntry {
            var_name: "gone.ctrl".into(),
            descriptor_index: None,
            row: 1,
            write_buf: String::new(),
            write_history: Vec::new(),
        });

        let mut tiles = egui_tiles::Tiles::default();
        let mut df = crate::wave::pane::ViewPane::new("DF", crate::wave::pane::PaneKind::Dataframe);
        df.add_series("gone.df".into(), egui::Color32::WHITE);
        df.add_series("live_var_01".into(), egui::Color32::WHITE);
        df.add_series("gone.ctrl".into(), egui::Color32::WHITE);
        let df_id = tiles.insert_pane(df);
        let mut tree = egui_tiles::Tree::new(egui::Id::unique("clear_dangling_tree"), df_id, tiles);
        let mut selection = crate::wave::selection::Selection::Series(df_id, 1);

        let mut filter = String::new();
        let run_frame = |events: Vec<egui::Event>,
                         inspector: &InspectorState,
                         tree: &egui_tiles::Tree<crate::wave::pane::ViewPane>,
                         filter: &mut String| {
            let dangling = collect_dangling_vars(inspector, tree);
            let mut clicked = false;
            let mut win_rect = None;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(900.0, 600.0),
                )),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                win_rect = egui::Window::new("Variable List")
                    .fixed_pos(egui::pos2(20.0, 20.0))
                    .fixed_size(egui::vec2(680.0, 440.0))
                    .show(ui.ctx(), |ui| {
                        clicked = show_all_variables(ui, inspector, &dangling, filter, ALLOW_ALL);
                    })
                    .map(|r| r.response.rect);
            });
            out.textures_delta.clear();
            (out, win_rect.expect("Variable List rect"), clicked)
        };

        let _ = run_frame(vec![], &inspector, &tree, &mut filter);
        let (out, win_rect, _) = run_frame(vec![], &inspector, &tree, &mut filter);
        let btn_center = find_text_center(&out, "Clear Dangling Variables (2)")
            .expect("Clear Dangling Variables button should be visible even with 50 variables");
        assert!(
            win_rect.contains(btn_center),
            "Clear button {btn_center:?} should be pinned inside window rect {win_rect:?}"
        );

        let (_, _, clicked) = run_frame(click_events(btn_center), &inspector, &tree, &mut filter);
        assert!(clicked, "clicking Clear Dangling Variables should fire");

        let removed = clear_dangling_vars(&mut inspector, &mut tree, &mut selection);
        assert_eq!(removed, 3); // 1 from Variable Controller + 2 from Dataframe
        assert_eq!(
            inspector
                .watch_vars
                .iter()
                .map(|w| w.var_name.as_str())
                .collect::<Vec<_>>(),
            vec!["live_var_00"]
        );
        let Some(egui_tiles::Tile::Pane(df_pane)) = tree.tiles.get(df_id) else {
            panic!("df pane");
        };
        assert_eq!(
            df_pane
                .series
                .iter()
                .map(|s| s.var_name.as_str())
                .collect::<Vec<_>>(),
            vec!["live_var_01"]
        );
        assert_eq!(
            selection,
            crate::wave::selection::Selection::Series(df_id, 0)
        );
        assert!(collect_dangling_vars(&inspector, &tree).is_empty());

        // After clearing, button remains visible at the bottom (disabled) and clicking does nothing.
        let _ = run_frame(vec![], &inspector, &tree, &mut filter);
        let (out, win_rect, _) = run_frame(vec![], &inspector, &tree, &mut filter);
        let disabled_btn = find_text_center(&out, "Clear Dangling Variables")
            .expect("Clear Dangling Variables button should remain visible when empty");
        assert!(win_rect.contains(disabled_btn));
        assert!(find_text_center(&out, "gone.ctrl").is_none());
        let (_, _, clicked_disabled) =
            run_frame(click_events(disabled_btn), &inspector, &tree, &mut filter);
        assert!(!clicked_disabled);
    }
}
