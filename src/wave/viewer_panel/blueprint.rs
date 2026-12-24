use eframe::egui;

use crate::theme::{self, GLYPH_EYE, GLYPH_EYE_SLASH, GLYPH_MINUS, GLYPH_PLUS};
use crate::variable::InspectorState;
use crate::variable::panel::{
    VarPickerAction, VarPickerOwner, is_var_picker_open, show_var_picker_popup, toggle_var_picker,
};
use crate::wave::dnd::{self, DragSource, VarDragPayload};
use crate::wave::pane::{PaneKind, ViewPane};
use crate::wave::selection::Selection;

use super::ViewportPanelState;

// ---------------------------------------------------------------------------
// Blueprint panel
// ---------------------------------------------------------------------------

/// Blueprint view info -- just the panes, no container noise.
struct ViewInfo {
    id: egui_tiles::TileId,
    name: String,
    pane_kind: PaneKind,
    /// (var_name, visible, color)
    series: Vec<(String, bool, egui::Color32)>,
}

enum BlueprintAction {
    SelectPane(egui_tiles::TileId),
    SelectSeries(egui_tiles::TileId, usize),
    RemovePane(egui_tiles::TileId),
    AddPane(PaneKind),
    HoverPane(egui_tiles::TileId),
    AddVarsToPane(egui_tiles::TileId, Vec<String>),
    InsertVarsInPane(egui_tiles::TileId, usize, Vec<String>),
    RemoveSeries(egui_tiles::TileId, usize),
    ToggleSeriesVisible(egui_tiles::TileId, usize),
    SetSeriesColor(egui_tiles::TileId, usize, egui::Color32),
    ReorderSeries(egui_tiles::TileId, usize, usize),
    /// Move a series across panes.
    MoveSeriesAcross {
        from_tile: egui_tiles::TileId,
        from_idx: usize,
        to_tile: egui_tiles::TileId,
        to_idx: usize,
    },
    ReorderPane(usize, usize),
}

/// DnD payload for reordering panes in the Wave Layout list.
#[derive(Clone, Copy)]
struct PaneDragPayload {
    from: usize,
}

/// Sync `blueprint_order` with the current set of pane tiles.
fn sync_blueprint_order(
    tree: &egui_tiles::Tree<ViewPane>,
    blueprint_order: &mut Vec<egui_tiles::TileId>,
) {
    use std::collections::HashSet;
    let mut existing: HashSet<egui_tiles::TileId> = HashSet::new();
    for id in tree.tiles.tile_ids() {
        if let Some(egui_tiles::Tile::Pane(_)) = tree.tiles.get(id) {
            existing.insert(id);
        }
    }
    blueprint_order.retain(|id| existing.remove(id));
    let mut new_ids: Vec<_> = existing.into_iter().collect();
    new_ids.sort_by_key(|id| format!("{id:?}"));
    blueprint_order.extend(new_ids);
}

/// Collect all panes from the tile tree in `blueprint_order`.
fn collect_views(
    tree: &egui_tiles::Tree<ViewPane>,
    blueprint_order: &[egui_tiles::TileId],
) -> Vec<ViewInfo> {
    let mut views = Vec::new();
    for &id in blueprint_order {
        if let Some(egui_tiles::Tile::Pane(p)) = tree.tiles.get(id) {
            views.push(ViewInfo {
                id,
                name: p.name.clone(),
                pane_kind: p.kind,
                series: p
                    .series
                    .iter()
                    .map(|s| (s.var_name.clone(), s.visible, s.color))
                    .collect(),
            });
        }
    }
    views
}

fn pane_add_context(
    tree: &egui_tiles::Tree<ViewPane>,
    tile_id: egui_tiles::TileId,
    var_name: &str,
) -> Option<(String, bool)> {
    let Some(egui_tiles::Tile::Pane(pane)) = tree.tiles.get(tile_id) else {
        return None;
    };
    Some((
        pane.name.clone(),
        // A Dataframe may list the same variable more than once.
        pane.kind != PaneKind::Dataframe
            && pane.series.iter().any(|series| series.var_name == var_name),
    ))
}

fn scope_channel_limit_feedback(
    tree: &egui_tiles::Tree<ViewPane>,
    inspector: &InspectorState,
    limit: usize,
    tile_id: egui_tiles::TileId,
    var_name: &str,
) -> Option<dnd::DropFeedback> {
    if limit == 0 {
        return None;
    }
    let Some(egui_tiles::Tile::Pane(pane)) = tree.tiles.get(tile_id) else {
        return None;
    };
    if pane.kind != PaneKind::TimeSeries {
        return None;
    }
    if !inspector
        .descriptor_by_name(var_name)
        .is_some_and(|descriptor| descriptor.is_scope())
    {
        return None;
    }
    let current = crate::wave::collect_time_series_vars(&tree.tiles)
        .into_iter()
        .filter(|name| {
            inspector
                .descriptor_by_name(name)
                .is_some_and(|descriptor| descriptor.is_scope())
        })
        .collect::<std::collections::HashSet<_>>();
    if current.contains(var_name) {
        return None;
    }
    (current.len() + 1 > limit).then(|| dnd::DropFeedback::ScopeChannelLimit {
        var_name: var_name.to_owned(),
        limit,
    })
}

/// Render the blueprint panel. Returns `Some(kind)` if the user clicked
/// a pane creation button and the caller should create a new pane.
/// Returns (add_pane_request, drop_feedback).
pub fn show_blueprint(
    ui: &mut egui::Ui,
    vp: &mut ViewportPanelState<'_>,
    inspector: &InspectorState,
    scope_channel_limit: usize,
    can_edit_variable_refs: bool,
) -> (Option<PaneKind>, Option<dnd::DropFeedback>) {
    let mut wants_add_pane: Option<PaneKind> = None;
    let mut blueprint_feedback: Option<dnd::DropFeedback> = None;

    theme::section_header(ui, "Wave Layout");

    *vp.hovered_tile = None;
    *vp.hovered_blueprint_var = None;
    sync_blueprint_order(vp.tree, vp.blueprint_order);
    let views = collect_views(vp.tree, vp.blueprint_order);
    let mut actions = Vec::new();

    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let w = (ui.available_width() - ui.spacing().item_spacing.x) / 2.0;
        if theme::icon_button(ui, theme::ICON_TIMESERIES, "+ Time Series", w).clicked() {
            actions.push(BlueprintAction::AddPane(PaneKind::TimeSeries));
        }
        if theme::icon_button(ui, theme::ICON_DATAFRAME, "+ Dataframe", w).clicked() {
            actions.push(BlueprintAction::AddPane(PaneKind::Dataframe));
        }
    });
    ui.add_space(4.0);

    let drag_in_flight = egui::DragAndDrop::has_any_payload(ui.ctx());

    egui::ScrollArea::vertical()
        .id_salt("blueprint_scroll")
        .show(ui, |ui| {
            for (view_idx, v) in views.iter().enumerate() {
                let is_sel = matches!(vp.selection, Selection::Pane(s) if *s == v.id);
                let title = v.name.clone();
                let id = v.id;
                let series = &v.series;

                // Custom header bar
                let desired = egui::vec2(ui.available_width(), 24.0);
                let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click_and_drag());
                // Same column as the eye button of the variable rows below.
                let plus_size = egui::vec2(20.0, rect.height());
                let plus_rect = egui::Rect::from_min_size(
                    egui::pos2(rect.right() - 4.0 - plus_size.x, rect.top()),
                    plus_size,
                );
                let plus_resp = can_edit_variable_refs.then(|| {
                    ui.interact(
                        plus_rect,
                        resp.id.with("add_variable"),
                        egui::Sense::click(),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text("Add variables")
                });

                let show_children = v.pane_kind != PaneKind::Dataframe;
                let collapse_id = ui.make_persistent_id(("bp_open", id));
                let mut open =
                    show_children && ui.data(|d| d.get_temp::<bool>(collapse_id).unwrap_or(true));

                if show_children && resp.double_clicked() {
                    open = !open;
                    ui.data_mut(|d| d.insert_temp(collapse_id, open));
                }
                if resp.clicked() {
                    actions.push(BlueprintAction::SelectPane(id));
                }

                let picker = VarPickerOwner::WaveLayout(id);
                let just_opened = plus_resp.as_ref().is_some_and(|resp| resp.clicked())
                    && toggle_var_picker(ui.ctx(), picker.clone(), 0);
                if let Some(VarPickerAction::Pick { names, .. }) =
                    show_var_picker_popup(ui, &picker, inspector, plus_rect, just_opened, false)
                {
                    actions.push(BlueprintAction::AddVarsToPane(id, names));
                    ui.data_mut(|d| d.insert_temp(collapse_id, true));
                }

                if resp.hovered() && !drag_in_flight {
                    actions.push(BlueprintAction::HoverPane(id));
                }

                // Drag source: pane reorder.
                if resp.drag_started() {
                    egui::DragAndDrop::set_payload(ui.ctx(), PaneDragPayload { from: view_idx });
                }
                let being_dragged_pane = egui::DragAndDrop::payload::<PaneDragPayload>(ui.ctx())
                    .is_some_and(|p| p.from == view_idx);

                // Drop target for pane reorder.
                let pane_hover_payload = resp
                    .dnd_hover_payload::<PaneDragPayload>()
                    .filter(|p| p.from != view_idx);
                if pane_hover_payload.is_some()
                    && let Some(payload) = resp.dnd_release_payload::<PaneDragPayload>()
                {
                    let interact_y = ui
                        .input(|i| i.pointer.interact_pos())
                        .map(|p| p.y)
                        .unwrap_or(rect.center().y);
                    let insert_above = interact_y < rect.center().y;
                    let mut to = if insert_above { view_idx } else { view_idx + 1 };
                    if payload.from < to {
                        to -= 1;
                    }
                    if to != payload.from {
                        actions.push(BlueprintAction::ReorderPane(payload.from, to));
                    }
                }

                // Drop target: accept VarDragPayload
                let var_hover_on_header = resp.dnd_hover_payload::<VarDragPayload>().filter(|p| {
                    !matches!(
                        p.source,
                        DragSource::WaveLayout { tile_id, .. }
                            if tile_id == id
                    )
                });
                let has_drop_hover = var_hover_on_header.is_some();
                if let Some(payload) = var_hover_on_header.as_ref() {
                    *vp.drop_hover_panel = true;
                    *vp.drop_action = Some(dnd::action_for_target(
                        &payload.source,
                        dnd::DragSurface::WaveLayout,
                    ));
                    if let Some(payload) = resp.dnd_release_payload::<VarDragPayload>() {
                        let action =
                            dnd::action_for_target(&payload.source, dnd::DragSurface::WaveLayout);
                        match (&payload.source, action) {
                            (_, dnd::DropAction::Add) => {
                                actions.push(BlueprintAction::AddVarsToPane(
                                    id,
                                    payload.names.clone(),
                                ));
                            }
                            (
                                DragSource::WaveLayout {
                                    tile_id: from_tile,
                                    index: from_idx,
                                },
                                dnd::DropAction::Move,
                            ) => {
                                if *from_tile != id {
                                    let to_idx = vp
                                        .tree
                                        .tiles
                                        .get(id)
                                        .and_then(|t| {
                                            if let egui_tiles::Tile::Pane(p) = t {
                                                Some(p.series.len())
                                            } else {
                                                None
                                            }
                                        })
                                        .unwrap_or(0);
                                    actions.push(BlueprintAction::MoveSeriesAcross {
                                        from_tile: *from_tile,
                                        from_idx: *from_idx,
                                        to_tile: id,
                                        to_idx,
                                    });
                                }
                            }
                            _ => {}
                        }
                    }
                }

                if ui.is_rect_visible(rect) {
                    let row_alpha: f32 = if being_dragged_pane { 0.4 } else { 1.0 };
                    let pane_drop_active = pane_hover_payload.is_some();
                    let bg = if has_drop_hover || pane_drop_active {
                        theme::DROP_TARGET_STROKE.gamma_multiply(0.3)
                    } else if is_sel {
                        theme::SELECT_BG
                    } else if resp.hovered() && !drag_in_flight {
                        theme::WIDGET_HOVER
                    } else {
                        egui::Color32::TRANSPARENT
                    };
                    ui.painter()
                        .rect_filled(rect, 4.0, bg.gamma_multiply(row_alpha));

                    let font = egui::TextStyle::Body.resolve(ui.style());
                    let text_color = if is_sel {
                        theme::TEXT_STRONG
                    } else {
                        theme::TEXT_DEFAULT
                    };
                    let text_color = text_color.gamma_multiply(row_alpha);
                    let picker_open = is_var_picker_open(ui.ctx(), &picker, 0);
                    let over_plus =
                        plus_resp.as_ref().is_some_and(|resp| resp.hovered()) && !drag_in_flight;
                    // Like the row buttons below: only drawn while the bar is
                    // hovered. It also stays while its picker is open.
                    let show_plus = picker_open || over_plus || (resp.hovered() && !drag_in_flight);
                    if picker_open || over_plus {
                        ui.painter().rect_filled(
                            plus_rect.shrink2(egui::vec2(0.0, 2.0)),
                            3.0,
                            theme::WIDGET_ACTIVE,
                        );
                    }
                    if show_plus {
                        ui.painter().text(
                            plus_rect.center(),
                            egui::Align2::CENTER_CENTER,
                            GLYPH_PLUS,
                            egui::FontId::proportional(11.0),
                            if plus_resp.is_some() {
                                text_color
                            } else {
                                text_color.gamma_multiply(0.4)
                            },
                        );
                    }
                    let icon_pos = egui::pos2(
                        rect.left() + 6.0,
                        rect.center().y - theme::ICON_SIZE.y / 2.0,
                    );
                    let icon_rect = egui::Rect::from_min_size(icon_pos, theme::ICON_SIZE);
                    ui.put(
                        icon_rect,
                        egui::Image::new(v.pane_kind.icon_uri())
                            .fit_to_exact_size(theme::ICON_SIZE)
                            .tint(text_color),
                    );
                    // A long title stops at the button instead of running under it.
                    let title_clip = if show_plus {
                        rect.with_max_x(plus_rect.left())
                    } else {
                        rect
                    };
                    let title_painter = ui
                        .painter()
                        .with_clip_rect(ui.clip_rect().intersect(title_clip));
                    title_painter.text(
                        egui::pos2(icon_rect.right() + 4.0, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        &title,
                        font,
                        text_color,
                    );

                    if pane_hover_payload.is_some() {
                        let pointer_y = ui
                            .input(|i| i.pointer.hover_pos())
                            .map(|p| p.y)
                            .unwrap_or(rect.center().y);
                        let insert_above = pointer_y < rect.center().y;
                        let line_y = if insert_above {
                            rect.top()
                        } else {
                            rect.bottom()
                        };
                        ui.painter().hline(
                            rect.x_range(),
                            line_y,
                            egui::Stroke::new(2.0_f32, theme::DROP_TARGET_STROKE),
                        );
                    }
                }

                resp.context_menu(|ui| {
                    if ui.button("Remove").clicked() {
                        actions.push(BlueprintAction::RemovePane(id));
                        ui.close();
                    }
                });

                if open {
                    ui.indent(collapse_id, |ui| {
                        for (idx, (var, visible, color)) in series.iter().enumerate() {
                            let var_id = egui_plot::ItemId::new(var.as_str());
                            let visible = *visible;
                            let color = *color;
                            let show_dot = v.pane_kind == PaneKind::TimeSeries;

                            let is_highlighted = matches!(
                                vp.hovered_plot_var,
                                Some((tid, vid)) if *tid == id && *vid == var_id
                            );

                            let is_series_selected = matches!(
                                vp.selection,
                                Selection::Series(tid, sidx) if *tid == id && *sidx == idx
                            );

                            let desired = egui::vec2(ui.available_width(), 20.0);
                            let (rect, resp) =
                                ui.allocate_exact_size(desired, egui::Sense::click_and_drag());

                            let swatch_rect = egui::Rect::from_center_size(
                                egui::pos2(rect.left() + 13.0, rect.center().y),
                                egui::Vec2::splat(theme::COLOR_SWATCH_SIZE),
                            );
                            let swatch_resp = if show_dot {
                                Some(ui.interact(
                                    swatch_rect,
                                    resp.id.with("swatch"),
                                    egui::Sense::click(),
                                ))
                            } else {
                                None
                            };

                            let btn_size = egui::vec2(20.0, rect.height());
                            let eye_rect = egui::Rect::from_min_size(
                                egui::pos2(rect.right() - 4.0 - btn_size.x, rect.top()),
                                btn_size,
                            );
                            let minus_rect = egui::Rect::from_min_size(
                                egui::pos2(eye_rect.left() - btn_size.x, rect.top()),
                                btn_size,
                            );

                            let pointer_pos = ui.input(|i| i.pointer.hover_pos());
                            let over_swatch =
                                show_dot && pointer_pos.is_some_and(|p| swatch_rect.contains(p));
                            let over_eye = pointer_pos.is_some_and(|p| eye_rect.contains(p));
                            let over_minus = pointer_pos.is_some_and(|p| minus_rect.contains(p));
                            let over_button = over_eye || over_minus || over_swatch;

                            if resp.drag_started() && !over_button {
                                egui::DragAndDrop::set_payload(
                                    ui.ctx(),
                                    VarDragPayload {
                                        names: vec![var.clone()],
                                        source: DragSource::WaveLayout {
                                            tile_id: id,
                                            index: idx,
                                        },
                                    },
                                );
                            }

                            let being_dragged = egui::DragAndDrop::payload::<VarDragPayload>(
                                ui.ctx(),
                            )
                            .is_some_and(|p| match p.source {
                                DragSource::WaveLayout { tile_id, index } => {
                                    tile_id == id && index == idx
                                }
                                _ => false,
                            });

                            let var_hover_payload =
                                resp.dnd_hover_payload::<VarDragPayload>().filter(|p| {
                                    !matches!(
                                        p.source,
                                        DragSource::WaveLayout { tile_id, index }
                                            if tile_id == id && index == idx
                                    )
                                });
                            if let Some(payload) = var_hover_payload.as_ref() {
                                *vp.drop_hover_panel = true;
                                *vp.drop_action = Some(dnd::action_for_target(
                                    &payload.source,
                                    dnd::DragSurface::WaveLayout,
                                ));
                                if let Some(payload) = resp.dnd_release_payload::<VarDragPayload>()
                                {
                                    let interact_y = ui
                                        .input(|i| i.pointer.interact_pos())
                                        .map(|p| p.y)
                                        .unwrap_or(rect.center().y);
                                    let insert_above = interact_y < rect.center().y;
                                    let insert_at = if insert_above { idx } else { idx + 1 };
                                    let action = dnd::action_for_target(
                                        &payload.source,
                                        dnd::DragSurface::WaveLayout,
                                    );
                                    match (&payload.source, action) {
                                        (_, dnd::DropAction::Add) => {
                                            actions.push(BlueprintAction::InsertVarsInPane(
                                                id,
                                                insert_at,
                                                payload.names.clone(),
                                            ));
                                        }
                                        (
                                            DragSource::WaveLayout {
                                                tile_id: from_tile,
                                                index: from_idx,
                                            },
                                            dnd::DropAction::Move,
                                        ) => {
                                            if *from_tile == id {
                                                let mut to = insert_at;
                                                if *from_idx < to {
                                                    to -= 1;
                                                }
                                                if to != *from_idx {
                                                    actions.push(BlueprintAction::ReorderSeries(
                                                        id, *from_idx, to,
                                                    ));
                                                }
                                            } else {
                                                actions.push(BlueprintAction::MoveSeriesAcross {
                                                    from_tile: *from_tile,
                                                    from_idx: *from_idx,
                                                    to_tile: id,
                                                    to_idx: insert_at,
                                                });
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }

                            let series_drop_active = var_hover_payload.is_some();
                            let can_hover_link = resp.hovered()
                                && !being_dragged
                                && (!drag_in_flight || series_drop_active);
                            if can_hover_link {
                                *vp.hovered_blueprint_var = Some((id, var_id));
                            }

                            if resp.clicked() {
                                if over_swatch {
                                    // handled by swatch's own popup
                                } else if over_minus {
                                    actions.push(BlueprintAction::RemoveSeries(id, idx));
                                } else if over_eye {
                                    actions.push(BlueprintAction::ToggleSeriesVisible(id, idx));
                                } else {
                                    actions.push(BlueprintAction::SelectSeries(id, idx));
                                }
                            }

                            if let Some(sr) = swatch_resp.as_ref() {
                                let mut edited = color;
                                if theme::color_swatch_popup(sr, &mut edited) {
                                    actions.push(BlueprintAction::SetSeriesColor(id, idx, edited));
                                }
                            }

                            if ui.is_rect_visible(rect) {
                                let hover_for_bg =
                                    resp.hovered() && (!drag_in_flight || series_drop_active);
                                let active = is_highlighted || hover_for_bg || is_series_selected;

                                let row_alpha: f32 = if being_dragged { 0.4 } else { 1.0 };

                                if active {
                                    let bg = if is_series_selected {
                                        theme::SELECT_BG
                                    } else {
                                        theme::WIDGET_HOVER
                                    };
                                    ui.painter().rect_filled(
                                        rect,
                                        4.0,
                                        bg.gamma_multiply(row_alpha),
                                    );
                                }
                                let font = egui::TextStyle::Monospace.resolve(ui.style());
                                let is_system_variable = inspector.is_system_variable_name(var);
                                let text_color = if active {
                                    theme::TEXT_STRONG
                                } else if !visible {
                                    theme::TEXT_SUBDUED
                                } else {
                                    theme::TEXT_DEFAULT
                                };
                                let text_color = text_color.gamma_multiply(row_alpha);
                                let mut text_x = if show_dot {
                                    let swatch_color = if visible {
                                        color.gamma_multiply(row_alpha)
                                    } else {
                                        theme::TEXT_SUBDUED.gamma_multiply(row_alpha)
                                    };
                                    if let Some(sr) = swatch_resp.as_ref() {
                                        theme::color_swatch_at(ui, swatch_rect, sr, swatch_color);
                                    }
                                    24.0
                                } else {
                                    6.0
                                };
                                if is_system_variable {
                                    let badge_alpha = row_alpha * if visible { 1.0 } else { 0.6 };
                                    text_x += theme::paint_system_variable_badge(
                                        ui,
                                        rect.left_center() + egui::vec2(text_x, 0.0),
                                        badge_alpha,
                                    );
                                }
                                ui.painter().text(
                                    rect.left_center() + egui::vec2(text_x, 0.0),
                                    egui::Align2::LEFT_CENTER,
                                    var,
                                    font.clone(),
                                    text_color,
                                );

                                let drag_in_flight = egui::DragAndDrop::has_any_payload(ui.ctx());
                                if resp.hovered() && !drag_in_flight {
                                    let btn_font = egui::TextStyle::Body.resolve(ui.style());

                                    let minus_bg = if over_minus {
                                        theme::WIDGET_HOVER
                                    } else {
                                        egui::Color32::TRANSPARENT
                                    };
                                    ui.painter().rect_filled(minus_rect, 3.0, minus_bg);
                                    ui.painter().text(
                                        minus_rect.center(),
                                        egui::Align2::CENTER_CENTER,
                                        GLYPH_MINUS,
                                        btn_font.clone(),
                                        if over_minus {
                                            theme::TEXT_STRONG
                                        } else {
                                            theme::TEXT_SUBDUED
                                        },
                                    );

                                    let eye_bg = if over_eye {
                                        theme::WIDGET_HOVER
                                    } else {
                                        egui::Color32::TRANSPARENT
                                    };
                                    ui.painter().rect_filled(eye_rect, 3.0, eye_bg);
                                    let eye_glyph =
                                        if visible { GLYPH_EYE } else { GLYPH_EYE_SLASH };
                                    ui.painter().text(
                                        eye_rect.center(),
                                        egui::Align2::CENTER_CENTER,
                                        eye_glyph,
                                        btn_font,
                                        if over_eye {
                                            theme::TEXT_STRONG
                                        } else if visible {
                                            theme::TEXT_DEFAULT
                                        } else {
                                            theme::TEXT_SUBDUED
                                        },
                                    );
                                }

                                if var_hover_payload.is_some() {
                                    let pointer_y =
                                        pointer_pos.map(|p| p.y).unwrap_or(rect.center().y);
                                    let insert_above = pointer_y < rect.center().y;
                                    let line_y = if insert_above {
                                        rect.top()
                                    } else {
                                        rect.bottom()
                                    };
                                    ui.painter().hline(
                                        rect.x_range(),
                                        line_y,
                                        egui::Stroke::new(2.0_f32, theme::DROP_TARGET_STROKE),
                                    );
                                }
                            }
                        }
                        if series.is_empty() {
                            ui.weak("(drag variables here)");
                        }
                    });
                }
            }
        });

    for action in actions {
        match action {
            BlueprintAction::SelectPane(id) => *vp.selection = Selection::Pane(id),
            BlueprintAction::SelectSeries(tile_id, idx) => {
                *vp.selection = Selection::Series(tile_id, idx);
            }
            BlueprintAction::RemovePane(id) => {
                if matches!(vp.selection, Selection::Pane(sid) if *sid == id)
                    || matches!(vp.selection, Selection::Series(sid, _) if *sid == id)
                {
                    *vp.selection = Selection::None;
                }
                if let Some(pid) = vp.tree.tiles.parent_of(id)
                    && let Some(egui_tiles::Tile::Container(c)) = vp.tree.tiles.get_mut(pid)
                {
                    c.remove_child(id);
                }
                vp.tree.tiles.remove(id);
                vp.blueprint_order.retain(|tid| *tid != id);
            }
            BlueprintAction::AddPane(kind) => {
                wants_add_pane = Some(kind);
            }
            BlueprintAction::HoverPane(id) => *vp.hovered_tile = Some(id),
            BlueprintAction::AddVarsToPane(id, names) => {
                if !can_edit_variable_refs {
                    continue;
                }
                for name in &names {
                    let Some((pane_name, duplicate)) = pane_add_context(vp.tree, id, name) else {
                        continue;
                    };
                    if duplicate {
                        blueprint_feedback = Some(dnd::DropFeedback::Duplicate {
                            var_name: name.clone(),
                            pane_name,
                        });
                        continue;
                    }
                    if let Some(feedback) = scope_channel_limit_feedback(
                        vp.tree,
                        inspector,
                        scope_channel_limit,
                        id,
                        name,
                    ) {
                        blueprint_feedback = Some(feedback);
                        continue;
                    }
                    if let Some(egui_tiles::Tile::Pane(p)) = vp.tree.tiles.get_mut(id) {
                        let idx = p.series.len();
                        p.add_series(name.clone(), crate::wave::pane::default_color(idx));
                    }
                }
            }
            BlueprintAction::InsertVarsInPane(id, insert_at, names) => {
                if !can_edit_variable_refs {
                    continue;
                }
                let mut cursor = insert_at;
                for name in &names {
                    let Some((pane_name, duplicate)) = pane_add_context(vp.tree, id, name) else {
                        continue;
                    };
                    if duplicate {
                        blueprint_feedback = Some(dnd::DropFeedback::Duplicate {
                            var_name: name.clone(),
                            pane_name,
                        });
                        continue;
                    }
                    if let Some(feedback) = scope_channel_limit_feedback(
                        vp.tree,
                        inspector,
                        scope_channel_limit,
                        id,
                        name,
                    ) {
                        blueprint_feedback = Some(feedback);
                        continue;
                    }
                    if let Some(egui_tiles::Tile::Pane(p)) = vp.tree.tiles.get_mut(id) {
                        let color_idx = p.series.len();
                        let insert_at = cursor.min(p.series.len());
                        p.series.insert(
                            insert_at,
                            crate::wave::pane::SeriesConfig::new(
                                name.clone(),
                                crate::wave::pane::default_color(color_idx),
                            ),
                        );
                        cursor = insert_at + 1;
                    }
                }
            }
            BlueprintAction::RemoveSeries(tile_id, idx) => {
                if !can_edit_variable_refs {
                    continue;
                }
                if let Some(egui_tiles::Tile::Pane(p)) = vp.tree.tiles.get_mut(tile_id)
                    && idx < p.series.len()
                {
                    p.series.remove(idx);
                    *vp.selection = match &*vp.selection {
                        Selection::Series(tid, sidx) if *tid == tile_id => {
                            if *sidx == idx {
                                Selection::Pane(tile_id)
                            } else if *sidx > idx {
                                Selection::Series(tile_id, *sidx - 1)
                            } else {
                                vp.selection.clone()
                            }
                        }
                        _ => vp.selection.clone(),
                    };
                }
            }
            BlueprintAction::ToggleSeriesVisible(tile_id, idx) => {
                if let Some(egui_tiles::Tile::Pane(p)) = vp.tree.tiles.get_mut(tile_id)
                    && let Some(s) = p.series.get_mut(idx)
                {
                    s.visible = !s.visible;
                }
            }
            BlueprintAction::SetSeriesColor(tile_id, idx, color) => {
                if let Some(egui_tiles::Tile::Pane(p)) = vp.tree.tiles.get_mut(tile_id)
                    && let Some(s) = p.series.get_mut(idx)
                {
                    s.color = color;
                }
            }
            BlueprintAction::MoveSeriesAcross {
                from_tile,
                from_idx,
                to_tile,
                to_idx,
            } => {
                if from_tile == to_tile {
                    continue;
                }
                // Get the variable name from source to check for duplicates FIRST
                let var_name = vp.tree.tiles.get(from_tile).and_then(|t| match t {
                    egui_tiles::Tile::Pane(p) => p.series.get(from_idx).map(|s| s.var_name.clone()),
                    _ => None,
                });
                let Some(var_name) = var_name else { continue };

                // Check destination for duplicate BEFORE removing from source
                // (Dataframes allow duplicate variables).
                let is_dup = vp.tree.tiles.get(to_tile).is_some_and(|t| match t {
                    egui_tiles::Tile::Pane(p) => {
                        p.kind != PaneKind::Dataframe
                            && p.series.iter().any(|s| s.var_name == var_name)
                    }
                    _ => false,
                });
                if is_dup {
                    let pane_name = vp
                        .tree
                        .tiles
                        .get(to_tile)
                        .map(|t| match t {
                            egui_tiles::Tile::Pane(p) => p.name.clone(),
                            _ => String::new(),
                        })
                        .unwrap_or_default();
                    blueprint_feedback = Some(dnd::DropFeedback::Duplicate {
                        var_name,
                        pane_name,
                    });
                    continue; // Don't remove from source — kick back
                }
                if let Some(feedback) = scope_channel_limit_feedback(
                    vp.tree,
                    inspector,
                    scope_channel_limit,
                    to_tile,
                    &var_name,
                ) {
                    blueprint_feedback = Some(feedback);
                    continue;
                }

                // Safe to move: remove from source, insert into destination
                let moved =
                    if let Some(egui_tiles::Tile::Pane(src)) = vp.tree.tiles.get_mut(from_tile) {
                        if from_idx < src.series.len() {
                            Some(src.series.remove(from_idx))
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                if let Some(series_cfg) = moved {
                    if let Selection::Series(tid, sidx) = &*vp.selection {
                        if *tid == from_tile && *sidx == from_idx {
                            *vp.selection = Selection::None;
                        } else if *tid == from_tile && *sidx > from_idx {
                            *vp.selection = Selection::Series(*tid, *sidx - 1);
                        }
                    }
                    if let Some(egui_tiles::Tile::Pane(dst)) = vp.tree.tiles.get_mut(to_tile) {
                        let mut series_cfg = series_cfg;
                        if dst.kind == PaneKind::Dataframe {
                            series_cfg.table_col = None;
                            series_cfg.table_row = None;
                        }
                        let at = to_idx.min(dst.series.len());
                        dst.series.insert(at, series_cfg);
                    }
                }
            }
            BlueprintAction::ReorderPane(from, to) => {
                if from < vp.blueprint_order.len() && from != to {
                    let id = vp.blueprint_order.remove(from);
                    let insert_at = to.min(vp.blueprint_order.len());
                    vp.blueprint_order.insert(insert_at, id);
                }
            }
            BlueprintAction::ReorderSeries(tile_id, from, to) => {
                if let Some(egui_tiles::Tile::Pane(p)) = vp.tree.tiles.get_mut(tile_id)
                    && from < p.series.len()
                    && to <= p.series.len()
                    && from != to
                {
                    let item = p.series.remove(from);
                    let insert_at = to.min(p.series.len());
                    p.series.insert(insert_at, item);
                    if let Selection::Series(tid, sidx) = &*vp.selection
                        && *tid == tile_id
                    {
                        let new_sel = if *sidx == from {
                            insert_at
                        } else if from < *sidx && *sidx <= insert_at {
                            *sidx - 1
                        } else if insert_at <= *sidx && *sidx < from {
                            *sidx + 1
                        } else {
                            *sidx
                        };
                        *vp.selection = Selection::Series(tile_id, new_sel);
                    }
                }
            }
        }
    }

    (wants_add_pane, blueprint_feedback)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wave::pane::ViewPane;
    use egui::{pos2, vec2};

    #[test]
    fn wave_layout_hides_dataframe_variables_but_shows_timeseries_variables() {
        let ctx = egui::Context::default();
        theme::setup_fonts_and_icons(&ctx);
        theme::apply_theme(&ctx);

        let mut tiles = egui_tiles::Tiles::default();
        let mut ts = ViewPane::new("Time Series 1", PaneKind::TimeSeries);
        ts.add_series("ts_only_var".to_owned(), egui::Color32::WHITE);
        let mut df = ViewPane::new("Dataframe 1", PaneKind::Dataframe);
        df.add_series("df_hidden_var".to_owned(), egui::Color32::WHITE);

        let ts_id = tiles.insert_pane(ts);
        let df_id = tiles.insert_pane(df);
        let root = tiles.insert_tab_tile(vec![ts_id, df_id]);
        let mut tree = egui_tiles::Tree::new(egui::Id::unique("bp_hide_df_vars"), root, tiles);
        let mut blueprint_order = vec![ts_id, df_id];
        let mut selection = Selection::None;
        let mut hovered_tile = None;
        let mut hovered_blueprint_var = None;
        let mut hovered_plot_var = None;
        let mut drop_hover_panel = false;
        let mut drop_action = None;
        let mut pending_clear = None;
        let mut text_import_request = None;

        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(pos2(0., 0.), vec2(260., 600.))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            egui::Panel::left("bp_panel")
                .exact_size(240.0)
                .show(ui, |ui| {
                    let mut vp = ViewportPanelState {
                        tree: &mut tree,
                        blueprint_order: &mut blueprint_order,
                        selection: &mut selection,
                        hovered_tile: &mut hovered_tile,
                        hovered_blueprint_var: &mut hovered_blueprint_var,
                        hovered_plot_var: &mut hovered_plot_var,
                        drop_hover_panel: &mut drop_hover_panel,
                        drop_action: &mut drop_action,
                        pending_clear_dataframe: &mut pending_clear,
                        text_import_request: &mut text_import_request,
                    };
                    show_blueprint(ui, &mut vp, &InspectorState::default(), 32, true);
                });
        });
        out.textures_delta.clear();

        let has_text = |needle: &str| {
            out.shapes
                .iter()
                .any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == needle))
        };
        assert!(has_text("Time Series 1"));
        assert!(has_text("ts_only_var"));
        assert!(has_text("Dataframe 1"));
        assert!(
            !has_text("df_hidden_var"),
            "Dataframe variables must not appear under Dataframe in Wave Layout"
        );
    }

    #[test]
    fn plus_button_adds_picked_variables_to_the_pane() {
        let ctx = egui::Context::default();
        theme::setup_fonts_and_icons(&ctx);
        theme::apply_theme(&ctx);
        let mut inspector = InspectorState::default();
        inspector.set_descriptors(vec![crate::variable::test_support::param("speed")]);

        let mut tiles = egui_tiles::Tiles::default();
        let wave = tiles.insert_pane(ViewPane::new("Time Series 1", PaneKind::TimeSeries));
        let root = tiles.insert_vertical_tile(vec![wave]);
        let mut tree = egui_tiles::Tree::new(egui::Id::unique("bp_plus"), root, tiles);
        let mut selection = Selection::None;
        let mut frame = |events, can_edit, selection: &mut Selection| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(pos2(0., 0.), vec2(400., 600.))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                let mut vp = ViewportPanelState {
                    tree: &mut tree,
                    blueprint_order: &mut vec![wave],
                    selection,
                    hovered_tile: &mut None,
                    hovered_blueprint_var: &mut None,
                    hovered_plot_var: &mut None,
                    drop_hover_panel: &mut false,
                    drop_action: &mut None,
                    pending_clear_dataframe: &mut None,
                    text_import_request: &mut None,
                };
                show_blueprint(ui, &mut vp, &inspector, 32, can_edit);
            });
            out.textures_delta.clear();
            out
        };
        let find = |out: &egui::FullOutput, needle: &str| {
            out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == needle => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
        };
        let click = |pos| {
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            vec![egui::Event::PointerMoved(pos), button(true), button(false)]
        };

        frame(vec![], true, &mut selection);
        let out = frame(vec![], true, &mut selection);
        let title = find(&out, "Time Series 1").expect("title");
        assert_eq!(find(&out, GLYPH_PLUS), None, "hidden until hovered");
        let hover = |pos| vec![egui::Event::PointerMoved(pos)];
        frame(hover(title), true, &mut selection);
        let out = frame(vec![], true, &mut selection);
        let plus = find(&out, GLYPH_PLUS).expect("plus button on hover");
        assert!(plus.x > title.x);
        frame(hover(plus), true, &mut selection);
        let out = frame(vec![], true, &mut selection);
        assert!(find(&out, GLYPH_PLUS).is_some(), "stays under the pointer");
        assert_eq!(find(&out, "speed"), None);
        // Without permission to edit the layout it is part of the title bar.
        let picker = VarPickerOwner::WaveLayout(wave);
        let mut blocked = Selection::None;
        frame(vec![], false, &mut blocked);
        frame(click(plus), false, &mut blocked);
        assert_eq!(blocked, Selection::Pane(wave));
        assert!(!is_var_picker_open(&ctx, &picker, 0));

        frame(vec![], true, &mut selection);
        frame(click(plus), true, &mut selection);
        let away = pos2(390., 590.);
        frame(hover(away), true, &mut selection);
        let out = frame(vec![], true, &mut selection);
        assert!(
            find(&out, GLYPH_PLUS).is_some(),
            "stays while the picker is open"
        );
        let speed = find(&out, "speed").expect("variable in the picker");
        frame(click(speed), true, &mut selection);
        frame(hover(away), true, &mut selection);
        let out = frame(vec![], true, &mut selection);
        assert_eq!(find(&out, GLYPH_PLUS), None, "hidden again");

        assert_eq!(
            selection,
            Selection::None,
            "the button is not the title bar"
        );

        let pane = tree.tiles.get_pane(&wave).expect("pane");
        assert_eq!(pane.series.len(), 1);
        assert_eq!(pane.series[0].var_name, "speed");
        assert!(!is_var_picker_open(&ctx, &picker, 0));
    }
}
