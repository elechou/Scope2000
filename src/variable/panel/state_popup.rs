use eframe::egui::{self, Rangef, Rect, Ui, UiBuilder, pos2, vec2};

use super::{InspectorState, VALUE_POPUP_GAP, parse_finite_f64, value_popup_shadow};
use crate::{source::CAL_WRITE_MAX, theme, variable::history::LIMIT};

const ARROW_WIDTH: f32 = 34.0;
const APPLY_HEIGHT: f32 = 44.0;
const PIN_ACCENT: egui::Color32 = egui::Color32::from_rgb(121, 181, 255);
const NOTE_ACCENT: egui::Color32 = egui::Color32::from_rgb(245, 196, 104);
pub(super) const ICON_NOTE: &str = "\u{f249}";
pub(super) const ICON_PIN: &str = "\u{f08d}";
pub(super) const PREVIEW_FILL: egui::Color32 =
    egui::Color32::from_rgba_premultiplied(28, 28, 28, 28);

fn popup() -> egui::Area {
    egui::Area::new(egui::Id::unique("controller_state_history"))
        .order(egui::Order::Foreground)
        .movable(false)
}

/// Both views use the controller's one vertical scroll area. Wheel input over
/// the floating area has to be forwarded while building the controller body.
pub(super) fn forward_scroll(ui: &Ui) {
    let (pos, dy) = ui.input(|i| (i.pointer.hover_pos(), i.smooth_scroll_delta().y));
    if dy != 0.0 && pos.and_then(|p| ui.ctx().layer_id_at(p)) == Some(popup().layer()) {
        ui.scroll_with_delta_animation(vec2(0.0, dy), egui::style::ScrollAnimation::none());
    }
}

fn row_button(ui: &Ui, id: egui::Id, rect: Rect, selected: bool) -> egui::Response {
    let response = ui.interact(rect, id, egui::Sense::click());
    let fill = if selected {
        theme::SELECT_BG
    } else {
        theme::WIDGET_BG
    };
    theme::paint_action_button(ui, rect, &response, "<-", fill, ui.is_enabled(), 0);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), "<-"));
    response
}

fn apply_button(ui: &Ui, col: usize, rect: Rect, enabled: bool) -> egui::Response {
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let response = ui.interact(rect, ui.scope_id().with(("apply", col)), sense);
    let (fill, stroke, text) = if !enabled {
        (theme::BG_PANEL, theme::SEPARATOR, theme::TEXT_SUBDUED)
    } else if response.hovered() || response.is_pointer_button_down_on() {
        (theme::SELECT_BG, PIN_ACCENT, theme::TEXT_STRONG)
    } else {
        (theme::WIDGET_BG, theme::WIDGET_HOVER, theme::TEXT_STRONG)
    };
    ui.painter()
        .rect(rect, 12, fill, (1.0_f32, stroke), egui::StrokeKind::Inside);
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        if rect.width() < 48.0 {
            super::ICON_CHECK
        } else {
            "Apply"
        },
        egui::TextStyle::Button.resolve(ui.style()),
        text,
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, "Apply"));
    response
}

fn header_icon(
    ui: &Ui,
    col: usize,
    rect: Rect,
    glyph: &str,
    active: bool,
    enabled: bool,
) -> egui::Response {
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let response = ui.interact(rect, ui.scope_id().with((glyph, col)), sense);
    let accent = if glyph == ICON_NOTE {
        NOTE_ACCENT
    } else {
        PIN_ACCENT
    };
    let color = if active {
        accent
    } else if !enabled {
        theme::WIDGET_ACTIVE
    } else if response.hovered() {
        theme::TEXT_STRONG
    } else {
        theme::TEXT_SUBDUED
    };
    if enabled && response.hovered() {
        ui.painter()
            .rect_filled(rect.shrink(2.0), 5, theme::WIDGET_HOVER);
    }
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        glyph,
        egui::FontId::proportional(13.0),
        color,
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Button,
            enabled,
            if glyph == ICON_NOTE {
                "Note"
            } else if active {
                "Unpin"
            } else {
                "Pin"
            },
        )
    });
    response
}

pub(super) struct TableLayout<'a> {
    pub controller: Rect,
    pub body_top: f32,
    pub value_w: f32,
    pub rows: &'a [(usize, Rangef)],
    pub anchor: Rect,
}

pub(super) fn show(
    ui: &Ui,
    inspector: &mut InspectorState,
    layout: TableLayout<'_>,
    write_block: Option<&str>,
    writes: &mut Vec<(usize, f64)>,
) {
    let TableLayout {
        controller,
        body_top,
        value_w,
        rows,
        anchor,
    } = layout;
    if value_w <= 0.0 {
        return;
    }
    let screen = ui.ctx().content_rect();
    let left = controller.right() + VALUE_POPUP_GAP;
    // Dragging the right edge shows fewer or more columns; it never leaves the
    // screen, grows past the last column, or hides the first one.
    let columns = inspector.state_history.pin_count() + LIMIT;
    let max_width = (ARROW_WIDTH + columns as f32 * value_w)
        .min((screen.right() - left - 4.0).max(ARROW_WIDTH + 40.0));
    let min_width = (ARROW_WIDTH + value_w).min(max_width);
    let width = inspector
        .history_panel
        .width
        .unwrap_or(ARROW_WIDTH + LIMIT as f32 * value_w)
        .clamp(min_width, max_width);
    // Extend upward so the controller and history still share exact row positions.
    let rect = Rect::from_min_max(
        pos2(left, controller.top() - APPLY_HEIGHT),
        pos2(left + width, controller.bottom()),
    );
    let body = Rect::from_x_y_ranges(rect.x_range(), body_top..=rect.bottom());
    let controller_painter =
        ui.painter_at(Rect::from_x_y_ranges(controller.x_range(), body.y_range()));
    let mut pin = None;
    let mut note_popup = None;
    let resize = popup()
        .fixed_pos(rect.min)
        .default_size(rect.size())
        .constrain(false)
        .show(ui.ctx(), |ui| {
            ui.set_min_size(rect.size());
            ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
            ui.style_mut().always_scroll_the_only_direction = false;
            ui.painter().add(value_popup_shadow().as_shape(rect, 9));
            ui.painter().rect_filled(rect, 9, theme::BG_BODY);
            theme::paint_table_header_bg(
                ui,
                Rect::from_x_y_ranges(rect.x_range(), controller.top()..=body_top),
            );
            theme::paint_table_header_bottom(ui, rect.x_range(), body_top);

            // Keep the switches stationary as the history columns scroll horizontally.
            let split = left + ARROW_WIDTH;
            let visible = row_switches(ui, inspector, body, rows);
            let popup_painter = ui.painter().clone();

            let grid = Rect::from_x_y_ranges(split..=rect.right(), rect.y_range());
            let mut grid_ui = ui.new_child(UiBuilder::new().id_salt("history_grid").max_rect(grid));
            grid_ui.shrink_clip_rect(grid);
            let pins = inspector.state_history.pin_count();
            let column_x = |col: usize| col as f32 * value_w;
            let mut scroll = egui::ScrollArea::horizontal()
                .id_salt("state_columns")
                .auto_shrink([false, false])
                .min_scrolled_width(0.0);
            if let Some(target) = inspector.history_panel.reveal_column.take() {
                // Keep the column we just moved visible even with many pins.
                let offset = (column_x(target) + value_w - grid.width())
                    .max(0.0)
                    .min(column_x(target));
                scroll = scroll.horizontal_scroll_offset(offset);
            }
            scroll.show_viewport(&mut grid_ui, |ui, viewport| {
                let count = pins + LIMIT;
                let origin = ui.cursor().left();
                ui.set_min_size(vec2(column_x(count), grid.height()));
                let start = (viewport.left() / value_w).floor() as usize;
                let end = (viewport.right() / value_w).ceil() as usize;
                let columns = start..end.min(count);
                let column_range = |col: usize| {
                    let x = origin + column_x(col);
                    Rangef::new(x, x + value_w)
                };

                // Resolve the header first so a hovered column can light up rows
                // on both sides of it before any values are drawn.
                let mut preview = None;
                for col in columns.clone() {
                    let x_range = column_range(col);
                    let header = Rect::from_x_y_ranges(x_range, controller.top()..=body_top);
                    let apply_rect = Rect::from_center_size(
                        pos2(header.center().x, rect.top() + APPLY_HEIGHT * 0.5),
                        vec2((value_w - 8.0).clamp(1.0, 76.0), 24.0),
                    );
                    let pinned = col < pins;
                    if !pinned {
                        ui.painter()
                            .rect_filled(header, 0.0, PIN_ACCENT.gamma_multiply(0.10));
                        ui.painter().rect_filled(
                            Rect::from_x_y_ranges(x_range, body.y_range()),
                            0.0,
                            PIN_ACCENT.gamma_multiply(0.035),
                        );
                    }
                    let plan = inspector.planned_writes(col);
                    // Apply is one parameter commit, all or nothing, so a plan
                    // the device cannot take whole is not offered at all.
                    let oversized = plan.len() > CAL_WRITE_MAX;
                    let can_apply = write_block.is_none() && !plan.is_empty() && !oversized;
                    let apply = apply_button(ui, col, apply_rect, can_apply);
                    if let Some(reason) = write_block {
                        apply.clone().on_hover_text(reason);
                    } else if oversized {
                        apply.clone().on_hover_text(format!(
                            "One parameter commit carries at most {CAL_WRITE_MAX} writes"
                        ));
                    }
                    if apply.clicked() && can_apply {
                        inspector
                            .state_history
                            .update_current(&inspector.descriptors, &plan);
                        writes.extend_from_slice(&plan);
                    }
                    // Not `contains_pointer`: the resize handle may cover a cut-off button.
                    if apply.hovered() {
                        ui.painter().rect_filled(
                            Rect::from_x_y_ranges(x_range, body.y_range()),
                            0.0,
                            PREVIEW_FILL,
                        );
                        // Keep the count in the corner so a tooltip never hides the first row.
                        popup_painter.text(
                            pos2(left + ARROW_WIDTH * 0.5, apply_rect.center().y),
                            egui::Align2::CENTER_CENTER,
                            plan.len().to_string(),
                            egui::TextStyle::Button.resolve(ui.style()),
                            theme::TEXT_STRONG,
                        );
                        preview = Some((col, plan));
                    }

                    let (note_rect, pin_rect) = header_layout(ui, header);
                    if let Some(rect) =
                        note_button(ui, &mut inspector.state_history, col, note_rect)
                    {
                        note_popup = Some(rect);
                    }
                    let can_pin = pinned || inspector.state_history.can_pin(col);
                    if header_icon(ui, col, pin_rect, ICON_PIN, pinned, can_pin)
                        .on_hover_text(if pinned { "Unpin" } else { "Pin column" })
                        .clicked()
                    {
                        pin = Some(col);
                    }
                }

                let row_painter = popup_painter.with_clip_rect(body);
                if preview.is_some() {
                    for &(i, y) in &visible {
                        if inspector.watch_vars[i]
                            .descriptor_index
                            .is_some_and(|index| inspector.is_writable_index(index))
                            && inspector
                                .state_history
                                .selected
                                .contains(&inspector.watch_vars[i].var_name)
                        {
                            for (painter, range) in [
                                (&controller_painter, controller.x_range()),
                                (&row_painter, body.x_range()),
                            ] {
                                painter.rect_filled(
                                    Rect::from_x_y_ranges(range, y),
                                    0.0,
                                    PREVIEW_FILL,
                                );
                            }
                        }
                    }
                }

                for col in columns {
                    let x_range = column_range(col);
                    let mut cells = ui.new_child(UiBuilder::new().max_rect(body));
                    cells.shrink_clip_rect(body);
                    for &(i, y) in &visible {
                        let watch = &inspector.watch_vars[i];
                        let cell = Rect::from_x_y_ranges(x_range, y);
                        let highlight = preview.as_ref().is_some_and(|(c, plan)| {
                            *c == col
                                && watch
                                    .descriptor_index
                                    .is_some_and(|w_idx| plan.iter().any(|&(idx, _)| idx == w_idx))
                        });
                        edit_cell(
                            &mut cells,
                            &mut inspector.state_history,
                            col,
                            &watch.var_name,
                            cell,
                            highlight,
                        );
                    }
                    ui.painter().vline(
                        x_range.min,
                        controller.top()..=rect.bottom(),
                        (1.0_f32, theme::TABLE_CELL_STROKE),
                    );
                }
            });
            ui.painter().rect_stroke(
                rect,
                9,
                (1.0_f32, theme::SEPARATOR),
                egui::StrokeKind::Inside,
            );

            // Last, so the handle stays above the cells at the right edge.
            let resize = resize_handle(ui, rect);
            if resize.dragged()
                && let Some(pointer) = ui.ctx().pointer_latest_pos()
            {
                inspector.history_panel.width =
                    Some((pointer.x - left).clamp(min_width, max_width));
                ui.ctx().request_repaint();
            }
            resize
        })
        .inner;

    if let Some(index) = pin {
        inspector.history_panel.reveal_column = inspector.state_history.toggle_pin(index);
        ui.ctx().request_repaint();
    }
    if ui.input(|i| {
        (note_popup.is_none() && i.key_pressed(egui::Key::Escape))
            || i.pointer.any_pressed()
                && i.pointer.interact_pos().is_some_and(|p| {
                    !rect.contains(p)
                        && !resize.is_pointer_button_down_on()
                        && !controller.contains(p)
                        && !anchor.contains(p)
                        && !note_popup.is_some_and(|r| r.contains(p))
                })
    }) {
        inspector.history_panel.open = false;
    }
}

fn resize_handle(ui: &Ui, popup: Rect) -> egui::Response {
    let grab = ui.style().interaction.resize_grab_radius_side;
    let response = ui.interact(
        Rect::from_x_y_ranges(popup.right() - grab..=popup.right() + grab, popup.y_range()),
        ui.scope_id().with("history_resize_handle"),
        egui::Sense::click_and_drag(),
    );
    if response.hovered() || response.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    if let Some(stroke) =
        theme::table_column_interaction_stroke(response.hovered(), response.dragged())
    {
        // Stop short of the rounded corners.
        ui.painter().vline(
            popup.right() - theme::TABLE_SEPARATOR_OFFSET,
            popup.top() + 9.0..=popup.bottom() - 9.0,
            stroke,
        );
    }
    response
}

fn header_layout(ui: &Ui, header: Rect) -> (Rect, Rect) {
    let pin_w = 25.0_f32.min(header.width() * 0.5);
    let note_w = pin_w;
    let (rest, pin) = header.split_left_right_at_x(header.right() - pin_w);
    let (label, note) = rest.split_left_right_at_x(rest.right() - note_w);
    if label.width() >= 30.0 {
        ui.painter_at(label).text(
            label.left_center() + vec2(8.0, 0.0),
            egui::Align2::LEFT_CENTER,
            if label.width() >= 41.0 {
                "Value"
            } else {
                "Val"
            },
            egui::FontId::proportional(12.0),
            theme::TEXT_DEFAULT,
        );
    }
    (note, pin)
}

fn note_button(
    ui: &mut Ui,
    history: &mut crate::variable::StateHistory,
    col: usize,
    rect: Rect,
) -> Option<Rect> {
    let note = history.note(col);
    let has_note = !note.trim().is_empty();
    let response = header_icon(ui, col, rect, ICON_NOTE, has_note, true);
    let popup = egui::Popup::from_toggle_button_response(&response)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .width(260.0)
        .gap(4.0);
    if !popup.is_open() && response.hovered() {
        response
            .clone()
            .on_hover_text(if has_note { note } else { "Add note" });
    }
    popup
        .show(|ui| {
            ui.set_width(260.0);
            ui.label("Note");
            ui.add_space(4.0);
            let mut text = history.note(col).to_owned();
            egui::ScrollArea::vertical()
                .max_height(160.0)
                .show(ui, |ui| {
                    let edit = ui.add(
                        egui::TextEdit::multiline(&mut text)
                            .desired_width(f32::INFINITY)
                            .desired_rows(4)
                            .hint_text("Add a note…"),
                    );
                    if response.clicked() {
                        edit.request_focus();
                    }
                    if edit.changed() {
                        history.set_note(col, text);
                    }
                });
            ui.add_space(6.0);
            if theme::action_button_w(ui, "Done", theme::SELECT_BG, true, ui.available_width()) {
                ui.close();
            }
        })
        .map(|r| r.response.rect)
}

fn edit_cell(
    ui: &mut Ui,
    history: &mut crate::variable::StateHistory,
    col: usize,
    name: &str,
    cell: Rect,
    highlight: bool,
) {
    if highlight || ui.rect_contains_pointer(cell) {
        let fill = if highlight {
            theme::SELECT_BG
        } else {
            theme::WIDGET_BG
        };
        ui.painter().rect_filled(cell.shrink(0.5), 0.0, fill);
    }

    let mut text = history
        .column(col)
        .and_then(|c| c.get(name))
        .cloned()
        .unwrap_or_default();
    let invalid = !text.is_empty() && parse_finite_f64(&text).is_none();
    let color = if invalid {
        theme::RED
    } else if highlight {
        theme::TEXT_STRONG
    } else {
        theme::TEXT_DEFAULT
    };
    let edit = egui::TextEdit::singleline(&mut text)
        .id(ui.scope_id().with(("history_value", col, name)))
        .font(egui::TextStyle::Monospace)
        .text_color(color)
        .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(8, 2)))
        .align(egui::Align2::LEFT_CENTER)
        .min_size(cell.size())
        .desired_width(cell.width());
    let response = ui.place(cell, edit);
    if response.changed() {
        history.edit(col, name, text);
        ui.ctx().request_repaint();
    } else if invalid {
        response.on_hover_text("Invalid number - skipped by Apply");
    } else if response.hovered() && !text.is_empty() && !response.has_focus() {
        response.on_hover_text(text);
    }
}

fn row_switches(
    ui: &mut Ui,
    inspector: &mut InspectorState,
    body: Rect,
    rows: &[(usize, Rangef)],
) -> Vec<(usize, Rangef)> {
    let mut arrows = ui.new_child(UiBuilder::new().max_rect(body));
    arrows.shrink_clip_rect(body);
    let mut visible = Vec::new();
    for &(row, y) in rows {
        let stripe = Rect::from_x_y_ranges(body.x_range(), y);
        if !stripe.intersects(body) {
            continue;
        }
        if row % 2 == 1 {
            arrows.painter().rect_filled(stripe, 0.0, theme::BG_PANEL);
        }
        // Read-only variables have no state to apply; their rows stay blank.
        if let Ok(i) = inspector.watch_vars.binary_search_by_key(&row, |w| w.row)
            && inspector.watch_vars[i]
                .descriptor_index
                .is_none_or(|index| inspector.is_writable_index(index))
        {
            let name = &inspector.watch_vars[i].var_name;
            let selected = &mut inspector.state_history.selected;
            let switch = Rect::from_x_y_ranges(body.left()..=body.left() + ARROW_WIDTH, y);
            if row_button(
                &arrows,
                ui.scope_id().with(("include", name)),
                switch,
                selected.contains(name),
            )
            .on_hover_text(format!("Include {name} in Apply"))
            .clicked()
                && !selected.remove(name)
            {
                selected.insert(name.clone());
            }
            visible.push((i, y));
        }
        theme::paint_table_row_bottom(arrows.painter(), body.x_range(), stripe.bottom());
    }

    visible
}
