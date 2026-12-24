use std::collections::HashMap;
use std::time::Duration;

use eframe::egui;
use egui_extras::{Column, TableBuilder};
use egui_tiles::TileId;

use super::MyTilesDelegate;
use crate::source::VarType;
use crate::theme;
use crate::variable::InspectorView;
use crate::variable::panel::{
    NameKind, TRAILING_EMPTY_ROWS, VarPickerAction, VarPickerOwner, clear_var_picker,
    format_scientific_short, format_short_value, is_var_picker_open, paint_value_flash,
    show_var_picker_popup, table_name_cell, toggle_var_picker,
};
use crate::wave::dnd::{self, DragSource, DragSurface, DropAction, DropFeedback, VarDragPayload};
use crate::wave::pane::{self, DataframeProperties, SeriesConfig, ViewPane};
use crate::wave::selection::Selection;

const DATAFRAME_MIN_COL_W: f32 = 36.0;
const DATAFRAME_HEADER_H: f32 = 26.0;
const DATAFRAME_ROW_H: f32 = 24.0;

/// Compute `[name_w, value_w]` for every `(Variable, Value)` column pair using
/// uniform per-column weights (`props.column_weights`, len == 2 * column_count).
fn compute_dataframe_column_widths(
    props: &mut DataframeProperties,
    flexible_w: f32,
) -> Vec<[f32; 2]> {
    props.normalize();
    let num_cols = props.column_count;
    let total_cols = num_cols * 2;
    if flexible_w <= 0.0 {
        return vec![[0.0, 0.0]; num_cols];
    }
    let weight_sum: f32 = props.column_weights.iter().sum::<f32>().max(1e-6);
    let mut flat = Vec::with_capacity(total_cols);
    let mut used = 0.0_f32;
    for i in 0..total_cols {
        let w = if i + 1 == total_cols {
            (flexible_w - used).max(0.0)
        } else {
            (flexible_w * (props.column_weights[i] / weight_sum)).max(0.0)
        };
        used += w;
        flat.push(w);
    }
    flat.as_chunks().0.to_vec()
}

/// Apply a horizontal drag on divider `divider_idx` (between column `divider_idx`
/// and `divider_idx + 1`), cascading cleanly across subsequent columns if the
/// immediate neighbor reaches `DATAFRAME_MIN_COL_W`.
fn apply_column_divider_drag(
    props: &mut DataframeProperties,
    flat_widths: &[f32],
    divider_idx: usize,
    delta: f32,
    flexible_w: f32,
) {
    let total_cols = flat_widths.len();
    if total_cols < 2 || divider_idx + 1 >= total_cols || flexible_w <= 0.0 || delta == 0.0 {
        return;
    }
    let min_w = DATAFRAME_MIN_COL_W.min(flexible_w / total_cols as f32 * 0.5);
    let mut widths = flat_widths.to_vec();

    if delta > 0.0 {
        let slack: f32 = widths[divider_idx + 1..]
            .iter()
            .map(|&w| (w - min_w).max(0.0))
            .sum();
        let mut take = delta.min(slack);
        if take <= 0.0 {
            return;
        }
        widths[divider_idx] += take;
        for w in &mut widths[divider_idx + 1..] {
            let give = (*w - min_w).max(0.0).min(take);
            *w -= give;
            take -= give;
            if take <= 0.0 {
                break;
            }
        }
    } else {
        let slack: f32 = widths[..=divider_idx]
            .iter()
            .map(|&w| (w - min_w).max(0.0))
            .sum();
        let mut take = (-delta).min(slack);
        if take <= 0.0 {
            return;
        }
        widths[divider_idx + 1] += take;
        for w in widths[..=divider_idx].iter_mut().rev() {
            let give = (*w - min_w).max(0.0).min(take);
            *w -= give;
            take -= give;
            if take <= 0.0 {
                break;
            }
        }
    }

    let scale = total_cols as f32 / flexible_w;
    for (slot, &w) in props.column_weights.iter_mut().zip(&widths) {
        *slot = (w * scale).max(1e-4);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_dataframe_divider(
    ui: &egui::Ui,
    x: f32,
    table_top: f32,
    header_bottom: f32,
    table_bottom: f32,
    is_pair_boundary: bool,
    hovered: bool,
    dragged: bool,
) {
    if !is_pair_boundary {
        theme::paint_table_column_divider(
            ui,
            x,
            table_top,
            header_bottom,
            table_bottom,
            hovered,
            dragged,
        );
        return;
    }

    let x = x.round() - theme::TABLE_SEPARATOR_OFFSET;
    let painter = ui.painter();
    if let Some(stroke) = theme::table_column_interaction_stroke(hovered, dragged) {
        painter.vline(x, table_top..=table_bottom, stroke);
    } else {
        painter.vline(
            x,
            table_top..=table_bottom,
            egui::Stroke::new(2.0_f32, theme::TABLE_HEADER_STROKE),
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn show_dataframe_resize_handles(
    ui: &mut egui::Ui,
    tile_id: TileId,
    props: &mut DataframeProperties,
    pair_widths: &[[f32; 2]],
    table_left: f32,
    table_top: f32,
    header_bottom: f32,
    table_bottom: f32,
    flexible_w: f32,
) {
    let num_cols = pair_widths.len();
    if flexible_w <= 0.0 || table_bottom <= table_top || num_cols == 0 {
        return;
    }

    let flat_widths: Vec<f32> = pair_widths
        .iter()
        .flat_map(|&[name_w, value_w]| [name_w, value_w])
        .collect();
    let total_cols = flat_widths.len();

    let mut x = table_left;
    for d in 0..total_cols.saturating_sub(1) {
        x += flat_widths[d];
        let is_pair_boundary = d % 2 == 1;
        let line_rect =
            egui::Rect::from_min_max(egui::pos2(x, table_top), egui::pos2(x, table_bottom))
                .expand(ui.style().interaction.resize_grab_radius_side);
        let response = ui.interact(
            line_rect,
            ui.scope_id().with(("dataframe_resize_divider", tile_id, d)),
            egui::Sense::click_and_drag(),
        );
        if response.dragged()
            && let Some(pointer) = ui.ctx().pointer_latest_pos()
        {
            apply_column_divider_drag(props, &flat_widths, d, pointer.x - x, flexible_w);
            ui.ctx().request_repaint();
        }
        if response.hovered() || response.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeColumn);
        }
        paint_dataframe_divider(
            ui,
            x,
            table_top,
            header_bottom,
            table_bottom,
            is_pair_boundary,
            response.hovered(),
            response.dragged(),
        );
    }
}

fn format_dataframe_value(
    value: f64,
    ty: VarType,
    float_decimals: Option<usize>,
    float_scientific: bool,
) -> String {
    if !value.is_finite() {
        return value.to_string();
    }
    if ty.is_float() {
        let v = if value == 0.0 { 0.0 } else { value };
        if float_scientific {
            return match float_decimals {
                Some(decimals) => {
                    let decimals = decimals.min(pane::DATAFRAME_MAX_FLOAT_DECIMALS);
                    let formatted = format!("{v:.decimals$e}");
                    if let Some(exp_pos) = formatted.find('e')
                        && formatted.starts_with('-')
                        && formatted[1..exp_pos]
                            .bytes()
                            .all(|b| b == b'0' || b == b'.')
                    {
                        return formatted[1..].to_owned();
                    }
                    formatted
                }
                None => format_scientific_short(v),
            };
        }
        if let Some(decimals) = float_decimals {
            let decimals = decimals.min(pane::DATAFRAME_MAX_FLOAT_DECIMALS);
            let formatted = format!("{v:.decimals$}");
            if formatted.starts_with('-') && formatted[1..].bytes().all(|b| b == b'0' || b == b'.')
            {
                return formatted[1..].to_owned();
            }
            return formatted;
        }
    }
    format_short_value(value)
}

/// Floating top-right refresh toolbar rendered in a sublayer above the table,
/// visually separated from the table underneath by a shadow and rounded bottom-left corner.
fn show_dataframe_refresh_overlay(
    ui: &mut egui::Ui,
    tile_id: TileId,
    pane_rect: egui::Rect,
    props: &mut DataframeProperties,
    refresh: &mut super::DataframeRefresh,
) {
    if pane_rect.width() <= 0.0 || pane_rect.height() <= 0.0 {
        return;
    }

    let overlay_layer = egui::LayerId::new(
        ui.layer_id().order,
        ui.scope_id().with(("dataframe_refresh_overlay", tile_id)),
    );
    ui.ctx().set_sublayer(ui.layer_id(), overlay_layer);

    let mut overlay_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(pane_rect)
            .layer_id(overlay_layer)
            .layout(egui::Layout::right_to_left(egui::Align::Min)),
    );
    overlay_ui.set_clip_rect(ui.clip_rect().intersect(pane_rect));

    let bg_rect_id = egui::Id::unique(("dataframe_refresh_overlay_rect", tile_id));
    if let Some(prev_rect) = ui.ctx().data(|d| d.get_temp::<egui::Rect>(bg_rect_id)) {
        overlay_ui.interact(
            prev_rect.intersect(pane_rect),
            overlay_ui
                .scope_id()
                .with(("dataframe_refresh_overlay_bg", tile_id)),
            egui::Sense::click_and_drag(),
        );
    }

    let frame = egui::Frame::new()
        .fill(theme::TAB_BAR)
        .stroke(egui::Stroke::new(1.0_f32, theme::TABLE_HEADER_STROKE))
        .corner_radius(egui::CornerRadius {
            nw: 0,
            ne: 0,
            sw: 8,
            se: 0,
        })
        .shadow(egui::Shadow {
            offset: [-2, 3],
            blur: 10,
            spread: 0,
            color: egui::Color32::from_black_alpha(110),
        })
        .inner_margin(egui::Margin {
            left: 8,
            right: 6,
            top: 3,
            bottom: 4,
        });

    let frame_resp = frame.show(&mut overlay_ui, |ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.add_enabled_ui(refresh.enabled, |ui| {
            let interval_text = format_interval_secs(props.refresh_interval_secs);
            ui.toggle_value(&mut props.auto_refresh, format!("{interval_text}s"))
                .on_hover_text(format!(
                    "Auto-refresh this Dataframe every {interval_text} s"
                ));
            if ui
                .button("\u{f021}")
                .on_hover_text("Refresh this Dataframe now")
                .clicked()
            {
                refresh.requested = Some(tile_id);
            }
        });
    });

    ui.ctx()
        .data_mut(|d| d.insert_temp(bg_rect_id, frame_resp.response.rect));
}

fn format_interval_secs(secs: f32) -> String {
    let text = format!("{secs:.2}");
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        text
    }
}

fn sort_dataframe_series(pane: &mut ViewPane) {
    pane.series
        .sort_by_key(|s| (s.table_col.unwrap_or(0), s.table_row.unwrap_or(usize::MAX)));
}

fn next_free_row_in_col(pane: &ViewPane, col: usize) -> usize {
    pane.series
        .iter()
        .filter(|s| s.table_col.unwrap_or(0) == col)
        .filter_map(|s| s.table_row)
        .max()
        .map_or(0, |last| last + 1)
}

/// Append variables below the table's last occupied cell, in the order
/// given. Names the table already holds are skipped. Returns how many were
/// added.
///
/// "Last" follows reading order: the bottom of the rightmost column that has
/// rows, so a multi-column table keeps growing where it currently ends.
pub(crate) fn append_dataframe_vars(pane: &mut ViewPane, names: &[String]) -> usize {
    ensure_dataframe_cells(pane);
    let col = pane
        .series
        .iter()
        .filter(|s| s.visible)
        .filter_map(|s| s.table_col)
        .max()
        .unwrap_or(0);
    let mut row = next_free_row_in_col(pane, col);
    let mut added = 0;
    for name in names {
        if pane.series.iter().any(|s| &s.var_name == name) {
            continue;
        }
        let mut entry = SeriesConfig::new(name.clone(), pane::default_color(pane.series.len()));
        entry.table_col = Some(col);
        entry.table_row = Some(row);
        pane.series.push(entry);
        row += 1;
        added += 1;
    }
    if added > 0 {
        sort_dataframe_series(pane);
    }
    added
}

fn ensure_dataframe_cells(pane: &mut ViewPane) {
    pane.properties.dataframe.normalize();
    let max_col = pane.properties.dataframe.column_count - 1;

    // Fold any out-of-range column entries into the last valid column.
    let has_overflow = pane
        .series
        .iter()
        .any(|s| s.table_col.unwrap_or(0) > max_col);
    if has_overflow {
        let count = pane.properties.dataframe.column_count;
        pane.set_dataframe_column_count(count);
    }

    // Track next free row per column for any entries missing `table_row`.
    let mut next_rows = vec![0usize; pane.properties.dataframe.column_count];
    for s in &pane.series {
        let col = s.table_col.unwrap_or(0).min(max_col);
        if let Some(row) = s.table_row {
            next_rows[col] = next_rows[col].max(row + 1);
        }
    }
    for s in &mut pane.series {
        let col = s.table_col.unwrap_or(0).min(max_col);
        if s.table_col.is_none() {
            s.table_col = Some(col);
        }
        if s.table_row.is_none() {
            s.table_row = Some(next_rows[col]);
            next_rows[col] += 1;
        }
    }
}

fn make_dataframe_room(pane: &mut ViewPane, col: usize, start_row: usize, count: usize) {
    if count == 0 {
        return;
    }
    if let Some(first_collision) = pane
        .series
        .iter()
        .filter(|s| s.visible && s.table_col.unwrap_or(0) == col)
        .filter_map(|s| s.table_row)
        .filter(|&row| row >= start_row && row < start_row + count)
        .min()
    {
        let shift = start_row + count - first_collision;
        for s in &mut pane.series {
            if s.table_col.unwrap_or(0) == col
                && let Some(row) = &mut s.table_row
                && *row >= first_collision
            {
                *row += shift;
            }
        }
    }
}

fn apply_dataframe_pick(
    pane: &mut ViewPane,
    col_index: usize,
    row_index: usize,
    picked_names: &[String],
) -> bool {
    ensure_dataframe_cells(pane);
    let col_index = col_index.min(pane.properties.dataframe.column_count - 1);

    let mut unique_names = Vec::new();
    for name in picked_names {
        if !unique_names.iter().any(|n| n == name) {
            unique_names.push(name.clone());
        }
    }
    if unique_names.is_empty() {
        return false;
    }

    let existing_idx = pane.series.iter().position(|s| {
        s.visible && s.table_col.unwrap_or(0) == col_index && s.table_row == Some(row_index)
    });

    let old = existing_idx.map(|idx| pane.series.remove(idx));
    make_dataframe_room(pane, col_index, row_index, unique_names.len());

    for (offset, name) in unique_names.into_iter().enumerate() {
        let row = row_index + offset;
        let mut entry = if let Some(prev) = old.as_ref().filter(|prev| prev.var_name == name) {
            prev.clone()
        } else {
            let color = pane::default_color(pane.series.len());
            SeriesConfig::new(name, color)
        };
        entry.table_col = Some(col_index);
        entry.table_row = Some(row);
        pane.series.push(entry);
    }
    sort_dataframe_series(pane);
    true
}

fn move_dataframe_series(
    pane: &mut ViewPane,
    series_index: usize,
    target_col: usize,
    target_row: usize,
) -> bool {
    ensure_dataframe_cells(pane);
    let target_col = target_col.min(pane.properties.dataframe.column_count - 1);
    let Some(entry) = pane.series.get(series_index) else {
        return false;
    };
    let current_col = entry.table_col.unwrap_or(0);
    let Some(current_row) = entry.table_row else {
        return false;
    };
    if current_col == target_col && current_row == target_row {
        return false;
    }
    let mut item = pane.series.remove(series_index);
    make_dataframe_room(pane, target_col, target_row, 1);
    item.table_col = Some(target_col);
    item.table_row = Some(target_row);
    pane.series.push(item);
    sort_dataframe_series(pane);
    true
}

fn column_for_pointer_x(pointer_x: f32, table_left: f32, pair_widths: &[[f32; 2]]) -> usize {
    let mut x = table_left;
    for (c, &[name_w, value_w]) in pair_widths.iter().enumerate() {
        x += name_w + value_w;
        if pointer_x < x || c + 1 == pair_widths.len() {
            return c;
        }
    }
    0
}

fn paint_value_cell(
    ui: &mut egui::Ui,
    text: Option<&str>,
    height: f32,
    draggable: bool,
    text_color: egui::Color32,
    flash_age: Option<Duration>,
) -> egui::Response {
    let sense = if draggable {
        egui::Sense::click_and_drag()
    } else {
        egui::Sense::hover()
    };
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width().max(0.0), height), sense);
    if let Some(age) = flash_age
        && ui.is_rect_visible(rect)
    {
        paint_value_flash(ui, rect, age, 1.0);
    }
    if let Some(text) = text
        && ui.is_rect_visible(rect)
    {
        let font_id = egui::TextStyle::Monospace.resolve(ui.style());
        let mut painter = ui.painter().clone();
        let pad = 8.0_f32.min(rect.width() * 0.5);
        let text_clip = rect.shrink2(egui::vec2(pad, 0.0));
        painter.set_clip_rect(ui.clip_rect().intersect(text_clip));
        painter.text(
            rect.left_center() + egui::vec2(8.0, 0.0),
            egui::Align2::LEFT_CENTER,
            text,
            font_id,
            text_color,
        );
    }
    response
}

impl<'a> MyTilesDelegate<'a> {
    fn apply_dataframe_drop_at(
        &mut self,
        tile_id: TileId,
        pane: &mut ViewPane,
        payload: &VarDragPayload,
        target_col: usize,
        target_row: usize,
    ) -> Option<DropFeedback> {
        if !self.can_edit_variable_refs || payload.names.is_empty() {
            return None;
        }
        ensure_dataframe_cells(pane);
        let target_col = target_col.min(pane.properties.dataframe.column_count - 1);

        // A series dragged out of Wave Layout moves here; everything else is
        // copied. A table may list the same variable more than once.
        let moved_from = match dnd::action_for_target(&payload.source, DragSurface::WaveLayout) {
            DropAction::Move => match payload.source {
                DragSource::WaveLayout {
                    tile_id: from_tile, ..
                } if from_tile == tile_id => return None,
                DragSource::WaveLayout {
                    tile_id: from_tile,
                    index,
                } => Some((from_tile, index)),
                _ => None,
            },
            DropAction::Add | DropAction::Delete => None,
        };
        let names = if moved_from.is_some() {
            &payload.names[..1]
        } else {
            &payload.names[..]
        };
        make_dataframe_room(pane, target_col, target_row, names.len());
        for (offset, var_name) in names.iter().enumerate() {
            let color = pane::default_color(pane.series.len());
            let mut entry = SeriesConfig::new(var_name.clone(), color);
            entry.table_col = Some(target_col);
            entry.table_row = Some(target_row + offset);
            pane.series.push(entry);
        }
        sort_dataframe_series(pane);
        if let Some((from_tile, index)) = moved_from {
            self.pending_cross_pane_move = Some((from_tile, index, tile_id, names[0].clone()));
        }
        Some(DropFeedback::Added {
            var_names: names.to_vec(),
            pane_name: pane.name.clone(),
        })
    }

    pub(super) fn dataframe_ui(
        &mut self,
        ui: &mut egui::Ui,
        tile_id: TileId,
        pane: &mut ViewPane,
    ) -> egui_tiles::UiResponse {
        ensure_dataframe_cells(pane);
        let num_cols = pane.properties.dataframe.column_count;
        let float_decimals = pane.properties.dataframe.float_decimals;
        let float_scientific = pane.properties.dataframe.float_scientific;
        let flash_changes = pane.properties.dataframe.flash_changes;
        let view = InspectorView::Dataframe(tile_id);
        let can_edit_refs = self.can_edit_variable_refs;

        let mut cells: HashMap<(usize, usize), usize> = HashMap::new();
        for (idx, s) in pane.series.iter().enumerate() {
            if s.visible {
                let col = s.table_col.unwrap_or(0).min(num_cols - 1);
                let row = s.table_row.unwrap_or(idx);
                cells.insert((col, row), idx);
            }
        }
        let last_occupied = cells.keys().map(|&(_, row)| row).max();
        let total_rows =
            last_occupied.map_or(TRAILING_EMPTY_ROWS, |last| last + 1 + TRAILING_EMPTY_ROWS);

        let mut remove = None;
        let mut reorder: Option<(usize, usize, usize)> = None;
        let mut cell_drop: Option<(VarDragPayload, usize, usize)> = None;
        let mut toggle_picker: Option<(usize, usize, egui::Rect)> = None;
        let mut active_picker: Option<(usize, usize, egui::Rect)> = None;
        let mut saved_pane_rect = egui::Rect::NOTHING;
        let mut saved_table_left = 0.0_f32;
        let mut saved_pair_widths: Vec<[f32; 2]> = Vec::new();

        let (inner_resp, payload) =
            ui.dnd_drop_zone::<VarDragPayload, _>(egui::Frame::default(), |ui| {
                ui.painter().rect_filled(ui.max_rect(), 0.0, theme::BG_BODY);
                ui.set_min_size(ui.available_size());
                let rect = ui.available_rect_before_wrap();
                saved_pane_rect = rect;
                let table_left = rect.left();
                let table_top = rect.top();
                let table_x_range = rect.x_range();
                let header_bottom = table_top + DATAFRAME_HEADER_H;
                let flexible_w = rect.width().max(0.0);
                let pair_widths =
                    compute_dataframe_column_widths(&mut pane.properties.dataframe, flexible_w);
                saved_table_left = table_left;
                saved_pair_widths = pair_widths.clone();

                let saved_hover_bg = ui.visuals().widgets.hovered.bg_fill;
                let saved_item_spacing = ui.spacing().item_spacing;
                ui.visuals_mut().widgets.hovered.bg_fill = egui::Color32::TRANSPARENT;
                ui.spacing_mut().item_spacing = egui::Vec2::ZERO;

                theme::paint_table_header_bg(
                    ui,
                    egui::Rect::from_x_y_ranges(table_x_range, table_top..=header_bottom),
                );

                let body_height = (rect.height() - DATAFRAME_HEADER_H).max(DATAFRAME_ROW_H);
                let mut builder = TableBuilder::new(ui)
                    .id_salt(("dataframe_table_v4", tile_id, num_cols))
                    .striped(false)
                    .sense(egui::Sense::click())
                    .auto_shrink([false, false])
                    .min_scrolled_height(body_height)
                    .max_scroll_height(body_height)
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center));
                for &[name_w, value_w] in &pair_widths {
                    builder = builder
                        .column(Column::exact(name_w).clip(true).resizable(false))
                        .column(Column::exact(value_w).clip(true).resizable(false));
                }

                builder
                    .header(DATAFRAME_HEADER_H, |mut header| {
                        for _ in 0..num_cols {
                            header.col(|ui| {
                                ui.add_space(8.0);
                                ui.strong("Variable");
                            });
                            header.col(|ui| {
                                ui.add_space(8.0);
                                ui.strong("Value");
                            });
                        }
                    })
                    .body(|mut body| {
                        let body_ctx = body.ui_mut().ctx().clone();
                        let body_painter = body.ui_mut().painter().clone();
                        body.rows(DATAFRAME_ROW_H, total_rows, |mut row| {
                            let row_idx = row.index();
                            let bg_idx =
                                (row_idx % 2 == 1).then(|| body_painter.add(egui::Shape::Noop));

                            for col_idx in 0..num_cols {
                                let picker_owner = VarPickerOwner::Dataframe(tile_id, col_idx);
                                let is_picker_open =
                                    is_var_picker_open(&body_ctx, &picker_owner, row_idx);
                                let series_at_cell = cells.get(&(col_idx, row_idx)).copied();
                                let descriptor_index = series_at_cell.and_then(|i| {
                                    self.inspector.index_by_name(&pane.series[i].var_name)
                                });
                                let is_missing =
                                    series_at_cell.is_some() && descriptor_index.is_none();

                                let mut name_btn_resp = None;
                                let name_cell_resp = row
                                    .col(|ui| {
                                        let name_opt = series_at_cell
                                            .map(|i| pane.series[i].var_name.as_str());
                                        name_btn_resp = Some(table_name_cell(
                                            ui,
                                            name_opt,
                                            DATAFRAME_ROW_H,
                                            is_picker_open,
                                            can_edit_refs,
                                            1.0,
                                            NameKind::of(self.inspector, descriptor_index),
                                        ));
                                    })
                                    .1;
                                let name_resp = name_btn_resp.unwrap_or(name_cell_resp);
                                if name_resp.clicked() {
                                    toggle_picker = Some((col_idx, row_idx, name_resp.rect));
                                }
                                if is_picker_open {
                                    active_picker = Some((col_idx, row_idx, name_resp.rect));
                                }

                                let value_text = series_at_cell.map(|_| {
                                    if let Some(index) = descriptor_index {
                                        self.inspector
                                            .shown(view, index)
                                            .map(|reading| {
                                                format_dataframe_value(
                                                    reading.value,
                                                    self.inspector.descriptors[index].var.ty,
                                                    float_decimals,
                                                    float_scientific,
                                                )
                                            })
                                            .unwrap_or_else(|| "—".into())
                                    } else {
                                        "-".into()
                                    }
                                });
                                let value_color = if is_missing {
                                    theme::RED
                                } else {
                                    theme::TEXT_DEFAULT
                                };
                                let flash_age = descriptor_index
                                    .filter(|_| flash_changes)
                                    .and_then(|i| self.inspector.flash_age(view, i));
                                let mut value_btn_resp = None;
                                let value_cell_resp = row
                                    .col(|ui| {
                                        value_btn_resp = Some(paint_value_cell(
                                            ui,
                                            value_text.as_deref(),
                                            DATAFRAME_ROW_H,
                                            can_edit_refs && series_at_cell.is_some(),
                                            value_color,
                                            flash_age,
                                        ));
                                    })
                                    .1;
                                let value_resp = value_btn_resp.unwrap_or(value_cell_resp);
                                let pair_rect = name_resp.rect.union(value_resp.rect);

                                if let Some(index) = series_at_cell {
                                    let name = pane.series[index].var_name.clone();
                                    if name_resp.drag_started() || value_resp.drag_started() {
                                        clear_var_picker(&body_ctx);
                                        egui::DragAndDrop::set_payload(
                                            &body_ctx,
                                            VarDragPayload {
                                                names: vec![name],
                                                source: DragSource::DataframeRow { tile_id, index },
                                            },
                                        );
                                    }

                                    let mut cell_menu = |ui: &mut egui::Ui| {
                                        if ui
                                            .add_enabled(can_edit_refs, egui::Button::new("Remove"))
                                            .clicked()
                                        {
                                            remove = Some(index);
                                            ui.close();
                                        }
                                    };
                                    name_resp.context_menu(&mut cell_menu);
                                    value_resp.context_menu(&mut cell_menu);
                                }

                                // Cell-level drop target: handles both internal reorder /
                                // cross-column transfer and external variable drops.
                                let pair_hover = name_resp
                                    .dnd_hover_payload::<VarDragPayload>()
                                    .or_else(|| value_resp.dnd_hover_payload::<VarDragPayload>());
                                if can_edit_refs && let Some(drag) = pair_hover {
                                    let internal_old = match drag.source {
                                        DragSource::DataframeRow {
                                            tile_id: from,
                                            index: old,
                                        } if from == tile_id => Some(old),
                                        _ => None,
                                    };
                                    let hovering_self =
                                        internal_old.is_some() && series_at_cell == internal_old;
                                    if !hovering_self {
                                        let overlay_painter =
                                            body_ctx.layer_painter(name_resp.layer_id);
                                        if series_at_cell.is_some() {
                                            let pointer_y = body_ctx
                                                .input(|input| {
                                                    input
                                                        .pointer
                                                        .hover_pos()
                                                        .or_else(|| input.pointer.interact_pos())
                                                })
                                                .map(|p| p.y)
                                                .unwrap_or(pair_rect.center().y);
                                            let insert_above = pointer_y < pair_rect.center().y;
                                            let y = if insert_above {
                                                pair_rect.top()
                                            } else {
                                                pair_rect.bottom()
                                            };
                                            overlay_painter.hline(
                                                pair_rect.x_range(),
                                                y,
                                                egui::Stroke::new(
                                                    2.0_f32,
                                                    theme::DROP_TARGET_STROKE,
                                                ),
                                            );
                                            let target_row =
                                                if insert_above { row_idx } else { row_idx + 1 };
                                            let release = name_resp
                                                .dnd_release_payload::<VarDragPayload>()
                                                .or_else(|| {
                                                    value_resp
                                                        .dnd_release_payload::<VarDragPayload>()
                                                });
                                            if let Some(dropped) = release {
                                                if let Some(old) = internal_old {
                                                    reorder = Some((old, col_idx, target_row));
                                                } else {
                                                    cell_drop = Some((
                                                        (*dropped).clone(),
                                                        col_idx,
                                                        target_row,
                                                    ));
                                                }
                                            }
                                        } else {
                                            overlay_painter.rect_stroke(
                                                pair_rect,
                                                0.0,
                                                egui::Stroke::new(
                                                    2.0_f32,
                                                    theme::DROP_TARGET_STROKE,
                                                ),
                                                egui::StrokeKind::Inside,
                                            );
                                            let release = name_resp
                                                .dnd_release_payload::<VarDragPayload>()
                                                .or_else(|| {
                                                    value_resp
                                                        .dnd_release_payload::<VarDragPayload>()
                                                });
                                            if let Some(dropped) = release {
                                                if let Some(old) = internal_old {
                                                    reorder = Some((old, col_idx, row_idx));
                                                } else {
                                                    cell_drop = Some((
                                                        (*dropped).clone(),
                                                        col_idx,
                                                        row_idx,
                                                    ));
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            let resp = row.response();
                            if let Some(bg_idx) = bg_idx {
                                body_painter.set(
                                    bg_idx,
                                    egui::Shape::rect_filled(
                                        egui::Rect::from_x_y_ranges(
                                            table_x_range,
                                            resp.rect.y_range(),
                                        ),
                                        0.0,
                                        theme::BG_PANEL,
                                    ),
                                );
                            }
                            theme::paint_table_row_bottom(
                                &body_painter,
                                table_x_range,
                                resp.rect.bottom(),
                            );
                        });
                    });

                ui.visuals_mut().widgets.hovered.bg_fill = saved_hover_bg;
                ui.spacing_mut().item_spacing = saved_item_spacing;

                let divider_bottom =
                    (header_bottom + DATAFRAME_ROW_H * total_rows as f32).min(rect.bottom());
                theme::paint_table_header_bottom(ui, table_x_range, header_bottom);
                show_dataframe_resize_handles(
                    ui,
                    tile_id,
                    &mut pane.properties.dataframe,
                    &pair_widths,
                    table_left,
                    table_top,
                    header_bottom,
                    divider_bottom,
                    flexible_w,
                );
                if cells.is_empty() {
                    let empty_rows_bottom =
                        header_bottom + DATAFRAME_ROW_H * TRAILING_EMPTY_ROWS as f32;
                    if rect.bottom() - empty_rows_bottom > 24.0 {
                        let hint = if pane.series.is_empty() {
                            "Drag variables here or click a cell to add"
                        } else {
                            "All rows hidden"
                        };
                        ui.painter().text(
                            egui::pos2(rect.center().x, (empty_rows_bottom + rect.bottom()) * 0.5),
                            egui::Align2::CENTER_CENTER,
                            hint,
                            egui::TextStyle::Body.resolve(ui.style()),
                            ui.visuals().weak_text_color(),
                        );
                    }
                }
            });

        show_dataframe_refresh_overlay(
            ui,
            tile_id,
            saved_pane_rect,
            &mut pane.properties.dataframe,
            self.refresh,
        );

        let mut focus_picker_filter = false;
        if let Some((col_idx, row_idx, rect)) = toggle_picker {
            let owner = VarPickerOwner::Dataframe(tile_id, col_idx);
            if toggle_var_picker(ui.ctx(), owner, row_idx) {
                active_picker = Some((col_idx, row_idx, rect));
                focus_picker_filter = true;
            } else {
                active_picker = None;
            }
        }

        let mut picked = None;
        let mut clear_cell = None;
        if let Some((col_idx, picker_row, anchor)) = active_picker {
            let owner = VarPickerOwner::Dataframe(tile_id, col_idx);
            let cell_occupied = cells.contains_key(&(col_idx, picker_row));
            match show_var_picker_popup(
                ui,
                &owner,
                self.inspector,
                anchor,
                focus_picker_filter,
                cell_occupied,
            ) {
                Some(VarPickerAction::Pick { row_index, names }) => {
                    picked = Some((col_idx, row_index, names));
                }
                Some(VarPickerAction::Clear { row_index }) => {
                    clear_cell = Some((col_idx, row_index));
                }
                None => {}
            }
        }

        if let Some((col_idx, row_idx, picked_names)) = picked {
            if apply_dataframe_pick(pane, col_idx, row_idx, &picked_names) {
                *self.selection = Selection::Pane(tile_id);
            }
        } else if let Some((col_idx, row_idx)) = clear_cell {
            if let Some(pos) = pane.series.iter().position(|s| {
                s.visible && s.table_col.unwrap_or(0) == col_idx && s.table_row == Some(row_idx)
            }) {
                pane.series.remove(pos);
                *self.selection = Selection::Pane(tile_id);
            }
        } else if let Some(i) = remove {
            pane.series.remove(i);
            *self.selection = Selection::Pane(tile_id);
        } else if let Some((series_idx, target_col, target_row)) = reorder
            && move_dataframe_series(pane, series_idx, target_col, target_row)
        {
            *self.selection = Selection::Pane(tile_id);
        } else if let Some((dropped, target_col, target_row)) = cell_drop {
            if let Some(fb) =
                self.apply_dataframe_drop_at(tile_id, pane, &dropped, target_col, target_row)
            {
                self.drop_feedback = Some(fb);
            }
            *self.selection = Selection::Pane(tile_id);
        }

        if can_edit_refs
            && inner_resp.response.contains_pointer()
            && let Some(active_drag) = egui::DragAndDrop::payload::<VarDragPayload>(ui.ctx())
            && dnd::can_drop_on_wave_body(&active_drag.source, tile_id)
        {
            self.drop_hover_tile = Some(tile_id);
            self.drop_hover_is_internal_move = matches!(
                active_drag.source,
                DragSource::DataframeRow { tile_id: from, .. } if from == tile_id
            );
        }

        if can_edit_refs && let Some(dropped) = payload {
            let pointer_x = ui
                .ctx()
                .input(|i| i.pointer.interact_pos().or_else(|| i.pointer.hover_pos()))
                .map(|p| p.x)
                .unwrap_or(saved_table_left);
            let target_col = column_for_pointer_x(pointer_x, saved_table_left, &saved_pair_widths);
            if let DragSource::DataframeRow {
                tile_id: from,
                index: old,
            } = dropped.source
                && from == tile_id
            {
                let current_col = pane.series.get(old).and_then(|s| s.table_col).unwrap_or(0);
                if target_col != current_col {
                    let target_row = next_free_row_in_col(pane, target_col);
                    if move_dataframe_series(pane, old, target_col, target_row) {
                        *self.selection = Selection::Pane(tile_id);
                    }
                }
            } else {
                let target_row = next_free_row_in_col(pane, target_col);
                if let Some(fb) =
                    self.apply_dataframe_drop_at(tile_id, pane, &dropped, target_col, target_row)
                {
                    self.drop_feedback = Some(fb);
                }
            }
        }

        let clicked_in_body =
            inner_resp.response.contains_pointer() && ui.input(|i| i.pointer.primary_clicked());
        if clicked_in_body && !super::is_pane_selected(self.selection, tile_id) {
            *self.selection = Selection::Pane(tile_id);
        }

        egui_tiles::UiResponse::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::variable::test_support::param;
    use crate::variable::{InspectorState, panel};
    use crate::wave::{data::PlotData, pane::PaneKind, tiles::DataframeRefresh};
    use egui::{Event, pos2, vec2};
    use egui_tiles::Behavior;

    #[test]
    fn drag_from_floating_catalog_into_controller_and_panes() {
        let ctx = egui::Context::default();
        theme::setup_fonts_and_icons(&ctx);
        theme::apply_theme(&ctx);
        let mut inspector = InspectorState::default();
        let var = param("motor_speed");
        inspector.set_descriptors(vec![var]);
        let mut pane = ViewPane::new("Live", PaneKind::Dataframe);
        let data = PlotData::new(10);
        let mut refresh = DataframeRefresh {
            enabled: true,
            requested: None,
        };
        let mut frame = |events, pane: &mut ViewPane, inspector: &mut InspectorState| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(pos2(0., 0.), vec2(1100., 600.))),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                egui::Panel::left("controller")
                    .exact_size(310.)
                    .show(ui, |ui| {
                        panel::show_variables(
                            ui,
                            inspector,
                            false,
                            panel::ControllerPermissions {
                                edit_refs: true,
                                write_block: None,
                            },
                            &mut false,
                            &mut None,
                        );
                    });
                egui::Window::new("Variable List")
                    .fixed_pos(pos2(350., 50.))
                    .default_size([260., 300.])
                    .show(ui.ctx(), |ui| {
                        panel::show_all_variables(
                            ui,
                            inspector,
                            &[],
                            &mut String::new(),
                            panel::VariableListPermissions {
                                edit_refs: true,
                                clear_dangling: true,
                            },
                        );
                    });
                let mut delegate = MyTilesDelegate {
                    data: &data,
                    inspector,
                    refresh: &mut refresh,
                    selection: &mut Selection::None,
                    drop_hover_tile: None,
                    drop_hover_is_internal_move: false,
                    highlight_var: None,
                    hovered_plot_var: None,
                    pending_cross_pane_move: None,
                    drop_feedback: None,
                    time_axis_sync_group: None,
                    scope_channel_limit: 32,
                    scope_channel_names: Default::default(),
                    can_edit_variable_refs: true,
                };
                let _ = delegate.pane_ui(ui, TileId::from_u64(1), pane);
            });
            output.textures_delta.clear();
            output
        };
        frame(vec![], &mut pane, &mut inspector);
        let output = frame(vec![], &mut pane, &mut inspector);
        let source = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text() == "motor_speed" => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
            .expect("catalog row");
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        for target in [pos2(120., 150.), pos2(850., 300.), pos2(850., 300.)] {
            for events in [
                vec![Event::PointerMoved(source), button(source, true)],
                vec![Event::PointerMoved(source + vec2(18., 0.))],
                vec![Event::PointerMoved(target)],
                vec![button(target, false)],
            ] {
                frame(events, &mut pane, &mut inspector);
            }
            assert_eq!(inspector.watch_vars.len(), 1);
            if target.x > 310. {
                assert_eq!(pane.series.len(), 1, "{:?}", pane.kind);
                assert_eq!(pane.series[0].var_name, "motor_speed");
                if pane.kind == PaneKind::Dataframe {
                    inspector.update_values(
                        &[0],
                        vec![1.2345f32.to_bits()],
                        &crate::source::ReadTarget::AllViews,
                        chrono::Local::now(),
                    );
                    let output = frame(vec![], &mut pane, &mut inspector);
                    assert!(output.shapes.iter().any(|shape| matches!(
                        &shape.shape, egui::Shape::Text(t) if t.galley.text() == "1.2345"
                    )));
                }
                pane = ViewPane::new("Wave", PaneKind::TimeSeries);
            }
        }
    }

    #[test]
    fn append_adds_below_the_last_row_and_skips_names_already_present() {
        let cells = |pane: &ViewPane| -> Vec<(usize, usize, String)> {
            pane.series
                .iter()
                .map(|s| {
                    (
                        s.table_col.unwrap(),
                        s.table_row.unwrap(),
                        s.var_name.clone(),
                    )
                })
                .collect()
        };
        let names = |list: &[&str]| -> Vec<String> { list.iter().map(|s| s.to_string()).collect() };

        // Empty table: starts at the top of the first column.
        let mut pane = ViewPane::new("Live", PaneKind::Dataframe);
        assert_eq!(append_dataframe_vars(&mut pane, &names(&["b", "a"])), 2);
        assert_eq!(cells(&pane), [(0, 0, "b".into()), (0, 1, "a".into())]);

        // A blank row left by the operator stays; new rows go after the last one.
        assert!(move_dataframe_series(&mut pane, 1, 0, 3));
        assert_eq!(
            append_dataframe_vars(&mut pane, &names(&["a", "c", "c"])),
            1
        );
        assert_eq!(
            cells(&pane),
            [(0, 0, "b".into()), (0, 3, "a".into()), (0, 4, "c".into())]
        );

        // Two columns in use: the table ends at the bottom of the second.
        pane.set_dataframe_column_count(3);
        assert!(move_dataframe_series(&mut pane, 2, 1, 0));
        assert_eq!(append_dataframe_vars(&mut pane, &names(&["d"])), 1);
        assert_eq!(
            cells(&pane),
            [
                (0, 0, "b".into()),
                (0, 3, "a".into()),
                (1, 0, "c".into()),
                (1, 1, "d".into())
            ]
        );
    }

    #[test]
    fn dataframe_picker_inserts_single_var_and_expands_struct_rows() {
        let mut pane = ViewPane::new("Live", PaneKind::Dataframe);

        // Pick single variable on row 2 (leaving rows 0..2 blank)
        assert!(apply_dataframe_pick(&mut pane, 0, 2, &["speed".into()]));
        assert_eq!(
            pane.series
                .iter()
                .map(|s| (s.table_row, s.var_name.as_str()))
                .collect::<Vec<_>>(),
            vec![(Some(2), "speed")]
        );

        // Pick 3-field struct on row 5 (leaving rows 3..5 blank in the middle)
        assert!(apply_dataframe_pick(
            &mut pane,
            0,
            5,
            &["uvw.u".into(), "uvw.v".into(), "uvw.w".into()]
        ));
        assert_eq!(
            pane.series
                .iter()
                .map(|s| (s.table_row, s.var_name.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (Some(2), "speed"),
                (Some(5), "uvw.u"),
                (Some(6), "uvw.v"),
                (Some(7), "uvw.w"),
            ]
        );

        // Pick 2-field struct on existing row 2 -> replaces row 2 with rows 2 and 3 (gap at row 4 stays intact)
        assert!(apply_dataframe_pick(
            &mut pane,
            0,
            2,
            &["dq.d".into(), "dq.q".into()]
        ));
        assert_eq!(
            pane.series
                .iter()
                .map(|s| (s.table_row, s.var_name.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (Some(2), "dq.d"),
                (Some(3), "dq.q"),
                (Some(5), "uvw.u"),
                (Some(6), "uvw.v"),
                (Some(7), "uvw.w"),
            ]
        );

        // Pick 3-field struct on row 3 -> collides with row 5, so rows 5.. shift down minimally to 6..
        assert!(apply_dataframe_pick(
            &mut pane,
            0,
            3,
            &["abc.a".into(), "abc.b".into(), "abc.c".into()]
        ));
        assert_eq!(
            pane.series
                .iter()
                .map(|s| (s.table_row, s.var_name.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (Some(2), "dq.d"),
                (Some(3), "abc.a"),
                (Some(4), "abc.b"),
                (Some(5), "abc.c"),
                (Some(6), "uvw.u"),
                (Some(7), "uvw.v"),
                (Some(8), "uvw.w"),
            ]
        );
    }

    #[test]
    fn multi_column_insert_move_transfer_and_column_shrink() {
        let mut pane = ViewPane::new("Live", PaneKind::Dataframe);
        pane.set_dataframe_column_count(3);

        // Populate col 0 and col 1 independently
        assert!(apply_dataframe_pick(
            &mut pane,
            0,
            0,
            &["a".into(), "b".into()]
        ));
        assert!(apply_dataframe_pick(&mut pane, 1, 0, &["x".into()]));
        assert!(apply_dataframe_pick(&mut pane, 2, 1, &["z".into()]));

        // Horizontal transfer: move "a" (col 0, row 0) to col 1, row 0 -> shifts "x" down to (1, 1)
        let idx_a = pane.series.iter().position(|s| s.var_name == "a").unwrap();
        assert!(move_dataframe_series(&mut pane, idx_a, 1, 0));
        assert_eq!(
            pane.series
                .iter()
                .map(|s| (s.table_col, s.table_row, s.var_name.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (Some(0), Some(1), "b"),
                (Some(1), Some(0), "a"),
                (Some(1), Some(1), "x"),
                (Some(2), Some(1), "z"),
            ]
        );

        // Shrink columns from 3 -> 2: "z" from col 2 folds into col 1 after row 1 -> (1, 2)
        pane.set_dataframe_column_count(2);
        assert_eq!(pane.properties.dataframe.column_count, 2);
        assert_eq!(
            pane.series
                .iter()
                .map(|s| (s.table_col, s.table_row, s.var_name.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (Some(0), Some(1), "b"),
                (Some(1), Some(0), "a"),
                (Some(1), Some(1), "x"),
                (Some(1), Some(2), "z"),
            ]
        );
    }

    #[test]
    fn dataframe_column_weights_default_to_one_to_half_and_persist() {
        let mut pane = ViewPane::new("Live", PaneKind::Dataframe);
        assert_eq!(pane.properties.dataframe.width_ratio, [1.0, 0.5]);
        assert!(pane.properties.dataframe.auto_arrange_keep_structs);
        assert!(pane.properties.dataframe.auto_arrange_struct_gaps);

        pane.set_dataframe_column_count(2);
        assert_eq!(
            pane.properties.dataframe.column_weights,
            vec![1.0, 0.5, 1.0, 0.5]
        );

        pane.properties.dataframe.column_weights = vec![1.5, 0.5, 1.2, 0.8];
        pane.properties.dataframe.refresh_interval_secs = 0.5;
        pane.properties.dataframe.float_decimals = Some(10);
        pane.properties.dataframe.auto_arrange_keep_structs = false;
        pane.properties.dataframe.auto_arrange_struct_gaps = false;

        let json = serde_json::to_string(&pane).expect("serialize pane");
        let restored: ViewPane = serde_json::from_str(&json).expect("deserialize pane");
        assert_eq!(restored.properties.dataframe, pane.properties.dataframe);

        // Legacy saved DataframeProperties without the auto-arrange fields default to checked.
        let legacy: DataframeProperties =
            serde_json::from_str("{}").expect("deserialize legacy props");
        assert!(legacy.auto_arrange_keep_structs);
        assert!(legacy.auto_arrange_struct_gaps);

        let mut props = restored.properties.dataframe.clone();
        let widths = compute_dataframe_column_widths(&mut props, 800.0);
        assert!((widths[0][0] - 300.0).abs() < 0.01);
        assert!((widths[0][1] - 100.0).abs() < 0.01);
        assert!((widths[1][0] - 240.0).abs() < 0.01);
        assert!((widths[1][1] - 160.0).abs() < 0.01);
    }

    #[test]
    fn column_divider_drag_cascades_across_neighbors_without_sticking() {
        let mut props = DataframeProperties {
            column_count: 2,
            column_weights: vec![1.0, 1.0, 1.0, 1.0],
            ..Default::default()
        };
        let flat = vec![100.0, 100.0, 100.0, 100.0];
        // Drag divider 0 right by +120px: col 1 can give 64px (100->36),
        // remaining 56px cascades into col 2 (100->44), col 3 stays 100.
        apply_column_divider_drag(&mut props, &flat, 0, 120.0, 400.0);
        let widths = compute_dataframe_column_widths(&mut props, 400.0);
        assert!((widths[0][0] - 220.0).abs() < 0.1);
        assert!((widths[0][1] - 36.0).abs() < 0.1);
        assert!((widths[1][0] - 44.0).abs() < 0.1);
        assert!((widths[1][1] - 100.0).abs() < 0.1);
    }

    #[test]
    fn auto_arrange_sorts_naturally_and_distributes_evenly_across_columns() {
        let mut pane = ViewPane::new("Live", PaneKind::Dataframe);
        pane.set_dataframe_column_count(3);
        for (i, name) in ["v10", "v2", "v1", "a", "z", "b", "c", "d", "e", "f"]
            .into_iter()
            .enumerate()
        {
            apply_dataframe_pick(&mut pane, 0, i * 2, &[name.into()]);
        }

        pane.auto_arrange_dataframe();

        // 10 items / 3 cols -> 4 in col 0, 3 in col 1, 3 in col 2, natural order
        assert_eq!(
            pane.series
                .iter()
                .map(|s| (s.table_col, s.table_row, s.var_name.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (Some(0), Some(0), "a"),
                (Some(0), Some(1), "b"),
                (Some(0), Some(2), "c"),
                (Some(0), Some(3), "d"),
                (Some(1), Some(0), "e"),
                (Some(1), Some(1), "f"),
                (Some(1), Some(2), "v1"),
                (Some(2), Some(0), "v2"),
                (Some(2), Some(1), "v10"),
                (Some(2), Some(2), "z"),
            ]
        );
    }

    #[test]
    fn auto_arrange_keep_structs_together_prevents_splitting_across_columns() {
        let mut pane = ViewPane::new("Live", PaneKind::Dataframe);
        pane.set_dataframe_column_count(2);
        pane.properties.dataframe.auto_arrange_keep_structs = true;
        pane.properties.dataframe.auto_arrange_struct_gaps = false;
        for (i, name) in [
            "a", "b", "iref.u", "iref.v", "iref.w", "vref.u", "vref.v", "vref.w",
        ]
        .into_iter()
        .enumerate()
        {
            apply_dataframe_pick(&mut pane, 0, i, &[name.into()]);
        }

        pane.auto_arrange_dataframe();

        // Without keep_structs, iref would be split across col 0 and col 1.
        // With keep_structs, col 0 takes [a, b, iref.{u,v,w}] (5) and col 1 takes [vref.{u,v,w}] (3).
        assert_eq!(
            pane.series
                .iter()
                .map(|s| (s.table_col, s.table_row, s.var_name.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (Some(0), Some(0), "a"),
                (Some(0), Some(1), "b"),
                (Some(0), Some(2), "iref.u"),
                (Some(0), Some(3), "iref.v"),
                (Some(0), Some(4), "iref.w"),
                (Some(1), Some(0), "vref.u"),
                (Some(1), Some(1), "vref.v"),
                (Some(1), Some(2), "vref.w"),
            ]
        );
    }

    #[test]
    fn auto_arrange_struct_gaps_inserts_blank_rows_before_and_after_structs() {
        let mut pane = ViewPane::new("Live", PaneKind::Dataframe);
        pane.set_dataframe_column_count(1);
        pane.properties.dataframe.auto_arrange_struct_gaps = true;
        for (i, name) in [
            "a", "b", "iref.u", "iref.v", "iref.w", "lone.x", "vref.u", "vref.v", "z",
        ]
        .into_iter()
        .enumerate()
        {
            apply_dataframe_pick(&mut pane, 0, i, &[name.into()]);
        }

        pane.auto_arrange_dataframe();

        // Multi-member structs (iref, vref) get a single blank row before & after;
        // lone dotted variable (lone.x) does not trigger spurious gaps.
        assert_eq!(
            pane.series
                .iter()
                .map(|s| (s.table_col, s.table_row, s.var_name.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (Some(0), Some(0), "a"),
                (Some(0), Some(1), "b"),
                // row 2 blank before iref
                (Some(0), Some(3), "iref.u"),
                (Some(0), Some(4), "iref.v"),
                (Some(0), Some(5), "iref.w"),
                // row 6 blank after iref
                (Some(0), Some(7), "lone.x"),
                // row 8 blank before vref
                (Some(0), Some(9), "vref.u"),
                (Some(0), Some(10), "vref.v"),
                // row 11 blank after vref
                (Some(0), Some(12), "z"),
            ]
        );
    }

    #[test]
    fn auto_arrange_keep_structs_and_gaps_balances_visual_height_across_columns() {
        let mut pane = ViewPane::new("Live", PaneKind::Dataframe);
        pane.set_dataframe_column_count(2);
        pane.properties.dataframe.auto_arrange_keep_structs = true;
        pane.properties.dataframe.auto_arrange_struct_gaps = true;
        for (i, name) in [
            "a", "iref.u", "iref.v", "iref.w", "vref.u", "vref.v", "vref.w", "z",
        ]
        .into_iter()
        .enumerate()
        {
            apply_dataframe_pick(&mut pane, 0, i, &[name.into()]);
        }

        pane.auto_arrange_dataframe();

        // Col 0: a (0), blank (1), iref.{u,v,w} (2,3,4) -> height 5
        // Col 1: vref.{u,v,w} (0,1,2), blank (3), z (4) -> height 5
        // Neither column starts with a blank row at row 0, and neither struct is split.
        assert_eq!(
            pane.series
                .iter()
                .map(|s| (s.table_col, s.table_row, s.var_name.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (Some(0), Some(0), "a"),
                (Some(0), Some(2), "iref.u"),
                (Some(0), Some(3), "iref.v"),
                (Some(0), Some(4), "iref.w"),
                (Some(1), Some(0), "vref.u"),
                (Some(1), Some(1), "vref.v"),
                (Some(1), Some(2), "vref.w"),
                (Some(1), Some(4), "z"),
            ]
        );
    }

    #[test]
    fn auto_arrange_struct_gaps_without_keep_structs_allows_splitting_struct() {
        let mut pane = ViewPane::new("Live", PaneKind::Dataframe);
        pane.set_dataframe_column_count(2);
        pane.properties.dataframe.auto_arrange_keep_structs = false;
        pane.properties.dataframe.auto_arrange_struct_gaps = true;
        for (i, name) in ["a", "s.1", "s.2", "s.3", "s.4", "s.5", "s.6", "z"]
            .into_iter()
            .enumerate()
        {
            apply_dataframe_pick(&mut pane, 0, i, &[name.into()]);
        }

        pane.auto_arrange_dataframe();

        // Struct s can split across columns (3 in col 0, 3 in col 1) while keeping
        // blank rows between a/s and s/z.
        assert_eq!(
            pane.series
                .iter()
                .map(|s| (s.table_col, s.table_row, s.var_name.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (Some(0), Some(0), "a"),
                (Some(0), Some(2), "s.1"),
                (Some(0), Some(3), "s.2"),
                (Some(0), Some(4), "s.3"),
                (Some(1), Some(0), "s.4"),
                (Some(1), Some(1), "s.5"),
                (Some(1), Some(2), "s.6"),
                (Some(1), Some(4), "z"),
            ]
        );
    }

    #[test]
    fn float_decimals_and_scientific_format_only_floats_and_preserve_integers() {
        assert_eq!(
            format_dataframe_value(1.23456, VarType::F32, None, false),
            "1.23456"
        );
        assert_eq!(
            format_dataframe_value(1.23456, VarType::F32, Some(2), false),
            "1.23"
        );
        assert_eq!(
            format_dataframe_value(1.2, VarType::F32, Some(3), false),
            "1.200"
        );
        assert_eq!(
            format_dataframe_value(1.2, VarType::F32, Some(10), false),
            "1.2000000000"
        );
        assert_eq!(
            format_dataframe_value(1.6, VarType::F32, Some(0), false),
            "2"
        );
        assert_eq!(
            format_dataframe_value(-0.0001, VarType::F32, Some(2), false),
            "0.00"
        );
        assert_eq!(
            format_dataframe_value(42.0, VarType::I32, Some(3), false),
            "42"
        );
        assert_eq!(
            format_dataframe_value(-7.0, VarType::I32, Some(2), false),
            "-7"
        );

        // Scientific notation: natural significant digits and fixed fractional digits.
        assert_eq!(
            format_dataframe_value(1234.5, VarType::F32, None, true),
            "1.2345e3"
        );
        assert_eq!(format_dataframe_value(0.0, VarType::F32, None, true), "0");
        assert_eq!(
            format_dataframe_value(1234.5, VarType::F32, Some(2), true),
            "1.23e3"
        );
        assert_eq!(
            format_dataframe_value(0.00123, VarType::F32, Some(3), true),
            "1.230e-3"
        );
        assert_eq!(
            format_dataframe_value(-0.0, VarType::F32, Some(2), true),
            "0.00e0"
        );
        assert_eq!(format_dataframe_value(42.0, VarType::I32, None, true), "42");
        assert_eq!(
            format_dataframe_value(42.0, VarType::I32, Some(2), true),
            "42"
        );
        assert_eq!(TRAILING_EMPTY_ROWS, 2);
    }

    #[test]
    fn ui_horizontal_drag_transfers_between_columns_and_resizes_persist() {
        let ctx = egui::Context::default();
        theme::setup_fonts_and_icons(&ctx);
        theme::apply_theme(&ctx);
        let mut inspector = InspectorState::default();
        inspector.set_descriptors(vec![param("alpha"), param("beta")]);
        let mut pane = ViewPane::new("Live", PaneKind::Dataframe);
        pane.set_dataframe_column_count(2);
        apply_dataframe_pick(&mut pane, 0, 0, &["alpha".into()]);
        apply_dataframe_pick(&mut pane, 1, 0, &["beta".into()]);

        let data = PlotData::new(10);
        let mut refresh = DataframeRefresh {
            enabled: true,
            requested: None,
        };
        let mut selection = Selection::None;
        let mut frame = |events, pane: &mut ViewPane| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(pos2(0., 0.), vec2(800., 400.))),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                let mut delegate = MyTilesDelegate {
                    data: &data,
                    inspector: &inspector,
                    refresh: &mut refresh,
                    selection: &mut selection,
                    drop_hover_tile: None,
                    drop_hover_is_internal_move: false,
                    highlight_var: None,
                    hovered_plot_var: None,
                    pending_cross_pane_move: None,
                    drop_feedback: None,
                    time_axis_sync_group: None,
                    scope_channel_limit: 32,
                    scope_channel_names: Default::default(),
                    can_edit_variable_refs: true,
                };
                let _ = delegate.pane_ui(ui, TileId::from_u64(1), pane);
            });
            output.textures_delta.clear();
            output
        };

        frame(vec![], &mut pane);
        let output = frame(vec![], &mut pane);
        let alpha_pos = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text() == "alpha" => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
            .expect("alpha cell");
        let beta_rect = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text() == "beta" => Some(t.visual_bounding_rect()),
                _ => None,
            })
            .expect("beta cell");

        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };

        // Drag "alpha" horizontally to empty row 1 of column 1 (below "beta").
        let col1_row1 = pos2(beta_rect.center().x, beta_rect.center().y + DATAFRAME_ROW_H);
        for events in [
            vec![Event::PointerMoved(alpha_pos), button(alpha_pos, true)],
            vec![Event::PointerMoved(alpha_pos + vec2(20., 0.))],
            vec![Event::PointerMoved(col1_row1)],
            vec![button(col1_row1, false)],
        ] {
            frame(events, &mut pane);
        }
        assert_eq!(
            pane.series
                .iter()
                .map(|s| (s.table_col, s.table_row, s.var_name.as_str()))
                .collect::<Vec<_>>(),
            vec![(Some(1), Some(0), "beta"), (Some(1), Some(1), "alpha")]
        );

        // Drag the intra-pair divider (divider 0 at x ~= 267 for default 1:0.5 ratio)
        // right by 60px and verify persistence.
        let orig_w0 = pane.properties.dataframe.column_weights[0];
        let orig_w1 = pane.properties.dataframe.column_weights[1];
        let divider0_x = 800.0 * (orig_w0 / (orig_w0 + orig_w1) * 0.5);
        for events in [
            vec![
                Event::PointerMoved(pos2(divider0_x, 50.)),
                button(pos2(divider0_x, 50.), true),
            ],
            vec![Event::PointerMoved(pos2(divider0_x + 60., 50.))],
            vec![button(pos2(divider0_x + 60., 50.), false)],
        ] {
            frame(events, &mut pane);
        }
        assert!(
            pane.properties.dataframe.column_weights[0] > orig_w0,
            "col 0 weight should grow after dragging divider 0 right"
        );
        assert!(
            pane.properties.dataframe.column_weights[1] < orig_w1,
            "col 1 weight should shrink after dragging divider 0 right"
        );

        // Right-click a cell in a multi-column table: context menu has Remove,
        // and no Move Left / Move Right entries.
        let alpha_pos = frame(vec![], &mut pane)
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text() == "alpha" => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
            .expect("alpha cell after move");
        let rclick = |pressed| Event::PointerButton {
            pos: alpha_pos,
            button: egui::PointerButton::Secondary,
            pressed,
            modifiers: Default::default(),
        };
        frame(
            vec![Event::PointerMoved(alpha_pos), rclick(true), rclick(false)],
            &mut pane,
        );
        let menu_out = frame(vec![], &mut pane);
        let has_text = |needle: &str| {
            menu_out
                .shapes
                .iter()
                .any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == needle))
        };
        assert!(has_text("Remove"), "context menu should still show Remove");
        assert!(
            !has_text("Move Left"),
            "Move Left must be removed from context menu"
        );
        assert!(
            !has_text("Move Right"),
            "Move Right must be removed from context menu"
        );
    }

    #[test]
    fn dataframe_allows_duplicate_variables_and_removes_duplicates_in_reading_order() {
        let mut pane = ViewPane::new("Live", PaneKind::Dataframe);
        pane.set_dataframe_column_count(2);

        // Picker allows inserting the same variable multiple times across columns/rows.
        assert!(apply_dataframe_pick(&mut pane, 0, 0, &["speed".into()]));
        assert!(apply_dataframe_pick(&mut pane, 0, 2, &["iref.u".into()]));
        assert!(apply_dataframe_pick(&mut pane, 0, 3, &["speed".into()]));
        assert!(apply_dataframe_pick(&mut pane, 1, 0, &["iref.u".into()]));
        assert!(apply_dataframe_pick(&mut pane, 1, 1, &["vdc".into()]));
        assert!(pane.has_dataframe_duplicates());
        assert_eq!(pane.series.len(), 5);

        // Removing duplicates keeps the first occurrence in (col, row) reading order.
        assert_eq!(pane.remove_dataframe_duplicates(), 2);
        assert!(!pane.has_dataframe_duplicates());
        assert_eq!(
            pane.series
                .iter()
                .map(|s| (s.table_col, s.table_row, s.var_name.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (Some(0), Some(0), "speed"),
                (Some(0), Some(2), "iref.u"),
                (Some(1), Some(1), "vdc"),
            ]
        );
    }

    #[test]
    fn refresh_overlay_floats_at_top_right_and_handles_clicks() {
        let ctx = egui::Context::default();
        theme::setup_fonts_and_icons(&ctx);
        theme::apply_theme(&ctx);

        let inspector = InspectorState::default();
        let mut pane = ViewPane::new("Live", PaneKind::Dataframe);
        pane.set_dataframe_column_count(3);
        let data = PlotData::new(10);
        let mut refresh = DataframeRefresh {
            enabled: true,
            requested: None,
        };
        let mut selection = Selection::None;

        let mut run_frame = |events, refresh: &mut DataframeRefresh| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(pos2(0., 0.), vec2(800., 400.))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                let mut delegate = MyTilesDelegate {
                    data: &data,
                    inspector: &inspector,
                    refresh,
                    selection: &mut selection,
                    drop_hover_tile: None,
                    drop_hover_is_internal_move: false,
                    highlight_var: None,
                    hovered_plot_var: None,
                    pending_cross_pane_move: None,
                    drop_feedback: None,
                    time_axis_sync_group: None,
                    scope_channel_limit: 32,
                    scope_channel_names: Default::default(),
                    can_edit_variable_refs: true,
                };
                let _ = delegate.pane_ui(ui, TileId::from_u64(42), &mut pane);
            });
            out.textures_delta.clear();
            out
        };

        run_frame(vec![], &mut refresh);
        let out = run_frame(vec![], &mut refresh);

        let find_text_rect = |needle: &str| {
            out.shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == needle => {
                        Some(t.visual_bounding_rect())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing text {needle:?}"))
        };

        let refresh_rect = find_text_rect("\u{f021}");
        let toggle_rect = find_text_rect("1s");
        // Floating toolbar sits at the top-right corner with Refresh on the left of the interval toggle.
        assert!(refresh_rect.right() < toggle_rect.left());
        assert!(toggle_rect.right() > 750.0);
        assert!(toggle_rect.top() < 20.0);

        let click = |pos| {
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                },
                Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Default::default(),
                },
            ]
        };

        run_frame(click(refresh_rect.center()), &mut refresh);
        assert_eq!(refresh.requested, Some(TileId::from_u64(42)));
        run_frame(click(toggle_rect.center()), &mut refresh);
        assert!(!pane.properties.dataframe.auto_refresh);
    }

    #[test]
    fn changed_values_flash_only_when_enabled() {
        let ctx = egui::Context::default();
        theme::setup_fonts_and_icons(&ctx);
        theme::apply_theme(&ctx);
        let tile_id = TileId::from_u64(5);
        let all = crate::source::ReadTarget::AllViews;
        let now = chrono::Local::now();
        let mut inspector = InspectorState::default();
        inspector.set_descriptors(vec![param("alpha")]);
        inspector.set_views(&[crate::variable::ViewSchedule {
            view: InspectorView::Dataframe(tile_id),
            interval_ms: None,
            vars: vec![0],
        }]);
        inspector.update_values(&[0], vec![1f32.to_bits()], &all, now);
        inspector.update_values(&[0], vec![2f32.to_bits()], &all, now);

        let mut pane = ViewPane::new("Live", PaneKind::Dataframe);
        apply_dataframe_pick(&mut pane, 0, 0, &["alpha".into()]);
        let data = PlotData::new(10);
        let value_is_highlighted = |pane: &mut ViewPane| {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let mut delegate = MyTilesDelegate {
                    data: &data,
                    inspector: &inspector,
                    refresh: &mut DataframeRefresh {
                        enabled: true,
                        requested: None,
                    },
                    selection: &mut Selection::None,
                    drop_hover_tile: None,
                    drop_hover_is_internal_move: false,
                    highlight_var: None,
                    hovered_plot_var: None,
                    pending_cross_pane_move: None,
                    drop_feedback: None,
                    time_axis_sync_group: None,
                    scope_channel_limit: 32,
                    scope_channel_names: Default::default(),
                    can_edit_variable_refs: true,
                };
                let _ = delegate.pane_ui(ui, tile_id, pane);
            });
            out.textures_delta.clear();
            let value = out
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == "2" => {
                        Some(t.visual_bounding_rect().center())
                    }
                    _ => None,
                })
                .expect("value cell");
            out.shapes.iter().any(|s| {
                matches!(&s.shape, egui::Shape::Rect(r)
                    if r.rect.contains(value)
                        && r.fill.a() > 0
                        && r.fill == egui::Color32::from_white_alpha(r.fill.a()))
            })
        };
        assert!(!value_is_highlighted(&mut pane));
        pane.properties.dataframe.flash_changes = true;
        assert!(value_is_highlighted(&mut pane));
    }

    #[test]
    fn dataframe_picker_trash_clears_cell_to_empty() {
        let ctx = egui::Context::default();
        theme::setup_fonts_and_icons(&ctx);
        theme::apply_theme(&ctx);

        let mut inspector = InspectorState::default();
        let vars = vec![param("alpha"), param("beta")];
        inspector.set_descriptors(vars);

        let mut pane = ViewPane::new("Live", PaneKind::Dataframe);
        apply_dataframe_pick(&mut pane, 0, 0, &["alpha".into()]);
        apply_dataframe_pick(&mut pane, 0, 2, &["beta".into()]);

        let data = PlotData::new(10);
        let mut refresh = DataframeRefresh {
            enabled: true,
            requested: None,
        };
        let mut selection = Selection::None;
        let tile_id = TileId::from_u64(77);

        let mut run_frame = |events, pane: &mut ViewPane| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(pos2(0., 0.), vec2(600., 400.))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                let mut delegate = MyTilesDelegate {
                    data: &data,
                    inspector: &inspector,
                    refresh: &mut refresh,
                    selection: &mut selection,
                    drop_hover_tile: None,
                    drop_hover_is_internal_move: false,
                    highlight_var: None,
                    hovered_plot_var: None,
                    pending_cross_pane_move: None,
                    drop_feedback: None,
                    time_axis_sync_group: None,
                    scope_channel_limit: 32,
                    scope_channel_names: Default::default(),
                    can_edit_variable_refs: true,
                };
                let _ = delegate.pane_ui(ui, tile_id, pane);
            });
            out.textures_delta.clear();
            out
        };

        let click = |pos| {
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                },
                Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Default::default(),
                },
            ]
        };

        run_frame(vec![], &mut pane);
        let out = run_frame(vec![], &mut pane);
        let alpha_pos = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "alpha" => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
            .expect("alpha cell");

        // Click opens picker on "alpha" cell (row 0), then click trash to clear it to empty.
        run_frame(click(alpha_pos), &mut pane);
        let popup_out = run_frame(vec![], &mut pane);
        let trash_pos = popup_out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "\u{f1f8}" => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
            .expect("trash button in dataframe picker");
        run_frame(click(trash_pos), &mut pane);

        assert_eq!(
            pane.series
                .iter()
                .map(|s| (s.table_col, s.table_row, s.var_name.as_str()))
                .collect::<Vec<_>>(),
            vec![(Some(0), Some(2), "beta")]
        );
    }

    #[test]
    fn dataframe_picker_delete_key_clears_cell_to_empty() {
        let ctx = egui::Context::default();
        theme::setup_fonts_and_icons(&ctx);
        theme::apply_theme(&ctx);

        let mut inspector = InspectorState::default();
        let vars = vec![param("alpha"), param("beta")];
        inspector.set_descriptors(vars);

        let mut pane = ViewPane::new("Live", PaneKind::Dataframe);
        apply_dataframe_pick(&mut pane, 0, 0, &["alpha".into()]);
        apply_dataframe_pick(&mut pane, 0, 2, &["beta".into()]);

        let data = PlotData::new(10);
        let mut refresh = DataframeRefresh {
            enabled: true,
            requested: None,
        };
        let mut selection = Selection::None;
        let tile_id = TileId::from_u64(78);

        let mut run_frame = |events, pane: &mut ViewPane| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(pos2(0., 0.), vec2(600., 400.))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                let mut delegate = MyTilesDelegate {
                    data: &data,
                    inspector: &inspector,
                    refresh: &mut refresh,
                    selection: &mut selection,
                    drop_hover_tile: None,
                    drop_hover_is_internal_move: false,
                    highlight_var: None,
                    hovered_plot_var: None,
                    pending_cross_pane_move: None,
                    drop_feedback: None,
                    time_axis_sync_group: None,
                    scope_channel_limit: 32,
                    scope_channel_names: Default::default(),
                    can_edit_variable_refs: true,
                };
                let _ = delegate.pane_ui(ui, tile_id, pane);
            });
            out.textures_delta.clear();
            out
        };

        let click = |pos| {
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                },
                Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Default::default(),
                },
            ]
        };
        let delete_key = || {
            vec![Event::Key {
                key: egui::Key::Delete,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }]
        };

        run_frame(vec![], &mut pane);
        let out = run_frame(vec![], &mut pane);
        let alpha_pos = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "alpha" => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
            .expect("alpha cell");

        // Click opens picker on "alpha" cell (row 0), then Delete clears it to empty.
        run_frame(click(alpha_pos), &mut pane);
        assert!(is_var_picker_open(
            &ctx,
            &VarPickerOwner::Dataframe(tile_id, 0),
            0
        ));
        run_frame(delete_key(), &mut pane);
        assert!(!is_var_picker_open(
            &ctx,
            &VarPickerOwner::Dataframe(tile_id, 0),
            0
        ));
        assert_eq!(
            pane.series
                .iter()
                .map(|s| (s.table_col, s.table_row, s.var_name.as_str()))
                .collect::<Vec<_>>(),
            vec![(Some(0), Some(2), "beta")]
        );

        // Opening picker on now-empty row 0 and pressing Delete closes picker and leaves rows intact.
        run_frame(vec![], &mut pane);
        run_frame(click(alpha_pos), &mut pane);
        assert!(is_var_picker_open(
            &ctx,
            &VarPickerOwner::Dataframe(tile_id, 0),
            0
        ));
        run_frame(delete_key(), &mut pane);
        assert!(!is_var_picker_open(
            &ctx,
            &VarPickerOwner::Dataframe(tile_id, 0),
            0
        ));
        assert_eq!(
            pane.series
                .iter()
                .map(|s| (s.table_col, s.table_row, s.var_name.as_str()))
                .collect::<Vec<_>>(),
            vec![(Some(0), Some(2), "beta")]
        );
    }

    #[test]
    fn dangling_dataframe_row_renders_red_strikethrough_and_red_dash() {
        let ctx = egui::Context::default();
        theme::setup_fonts_and_icons(&ctx);
        theme::apply_theme(&ctx);

        let mut inspector = InspectorState::default();
        let vars = vec![param("alpha")];
        inspector.set_descriptors(vars);

        let mut pane = ViewPane::new("Live", PaneKind::Dataframe);
        apply_dataframe_pick(&mut pane, 0, 0, &["alpha".into()]);
        apply_dataframe_pick(&mut pane, 0, 1, &["removed.var".into()]);
        pane.set_dataframe_column_count(1); // wide enough for the full name

        let data = PlotData::new(10);
        let mut refresh = DataframeRefresh {
            enabled: true,
            requested: None,
        };
        let mut selection = Selection::None;
        let tile_id = TileId::from_u64(88);

        let mut out = egui::FullOutput::default();
        for _ in 0..2 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(pos2(0., 0.), vec2(600., 400.))),
                ..Default::default()
            };
            out = ctx.run_ui(input, |ui| {
                let mut delegate = MyTilesDelegate {
                    data: &data,
                    inspector: &inspector,
                    refresh: &mut refresh,
                    selection: &mut selection,
                    drop_hover_tile: None,
                    drop_hover_is_internal_move: false,
                    highlight_var: None,
                    hovered_plot_var: None,
                    pending_cross_pane_move: None,
                    drop_feedback: None,
                    time_axis_sync_group: None,
                    scope_channel_limit: 32,
                    scope_channel_names: Default::default(),
                    can_edit_variable_refs: true,
                };
                let _ = delegate.pane_ui(ui, tile_id, &mut pane);
            });
            out.textures_delta.clear();
        }

        let removed_name = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "removed.var" => Some(t),
                _ => None,
            })
            .expect("dangling variable should remain in Dataframe");
        assert_eq!(removed_name.galley.job.sections[0].format.color, theme::RED);
        assert_eq!(
            removed_name.galley.job.sections[0].format.strikethrough,
            egui::Stroke::new(1.0_f32, theme::RED)
        );

        let removed_val = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "-" => Some(t),
                _ => None,
            })
            .expect("dangling Dataframe value should render '-'");
        assert_eq!(removed_val.galley.job.sections[0].format.color, theme::RED);

        // Valid but unmeasured variable keeps default-color em-dash.
        let unmeasured_val = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "—" => Some(t),
                _ => None,
            })
            .expect("valid unmeasured variable should render '—'");
        assert_eq!(
            unmeasured_val.galley.job.sections[0].format.color,
            theme::TEXT_DEFAULT
        );
    }
}
