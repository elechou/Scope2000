use eframe::egui;

use crate::theme;
use crate::variable::InspectorState;
use crate::wave::pane::{
    AxisRange, DATAFRAME_DEFAULT_FIXED_DECIMALS, DATAFRAME_MAX_COLUMNS,
    DATAFRAME_MAX_FLOAT_DECIMALS, DATAFRAME_MAX_REFRESH_INTERVAL_SECS, DATAFRAME_MAX_WIDTH_RATIO,
    DATAFRAME_MIN_REFRESH_INTERVAL_SECS, DATAFRAME_MIN_WIDTH_RATIO, LegendCorner, PaneKind,
};
use crate::wave::selection::Selection;

use super::ViewportPanelState;

// ---------------------------------------------------------------------------
// Selection panel
// ---------------------------------------------------------------------------

const PROP_LABEL_WIDTH: f32 = 64.0;

/// Fixed-width, left-aligned property label for grid cells.
fn prop_label(ui: &mut egui::Ui, text: &str) {
    let height = ui.spacing().interact_size.y;
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(PROP_LABEL_WIDTH, height), egui::Sense::hover());
    let font = egui::TextStyle::Body.resolve(ui.style());
    ui.painter().text(
        rect.left_center(),
        egui::Align2::LEFT_CENTER,
        text,
        font,
        theme::TEXT_SUBDUED,
    );
}

/// Section heading: separator + bold title (non-collapsible).
fn section_heading(ui: &mut egui::Ui, title: &str) {
    ui.separator();
    ui.label(
        egui::RichText::new(title)
            .color(theme::TEXT_DEFAULT)
            .strong(),
    );
}

pub fn show_selection_panel(
    ui: &mut egui::Ui,
    vp: &mut ViewportPanelState<'_>,
    inspector: &InspectorState,
    can_edit_variable_refs: bool,
) {
    theme::section_header(ui, "Selection");
    ui.add_space(4.0);

    egui::ScrollArea::vertical()
        .id_salt("selection_panel_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| match &vp.selection.clone() {
            Selection::None => {
                ui.weak("Click a view or series to inspect");
            }
            Selection::Pane(tile_id) => {
                let tile_id = *tile_id;
                show_pane_selection(ui, vp, tile_id, inspector, can_edit_variable_refs);
            }
            Selection::Series(tile_id, idx) => {
                let tile_id = *tile_id;
                let idx = *idx;
                show_series_selection(ui, vp, tile_id, idx, inspector);
            }
        });
}

fn show_pane_selection(
    ui: &mut egui::Ui,
    vp: &mut ViewportPanelState<'_>,
    tile_id: egui_tiles::TileId,
    inspector: &InspectorState,
    can_edit_variable_refs: bool,
) {
    let info = vp.tree.tiles.get(tile_id).and_then(|t| {
        if let egui_tiles::Tile::Pane(p) = t {
            Some((p.kind, p.series.clone(), p.properties.clone()))
        } else {
            None
        }
    });
    let Some((kind, series, mut props)) = info else {
        ui.weak("View no longer exists");
        return;
    };

    ui.push_id(("pane_identity", tile_id), |ui| {
        egui::Grid::new("pane_identity_grid")
            .num_columns(2)
            .spacing([8.0, 2.0])
            .show(ui, |ui| {
                prop_label(ui, "Name");
                if let Some(egui_tiles::Tile::Pane(p)) = vp.tree.tiles.get_mut(tile_id) {
                    ui.add(
                        egui::TextEdit::singleline(&mut p.name).desired_width(ui.available_width()),
                    );
                }
                ui.end_row();

                prop_label(ui, "View type");
                ui.strong(kind.label());
                ui.end_row();
            });
    });
    ui.add_space(2.0);

    let mut axis_dirty = false;
    if kind == PaneKind::TimeSeries {
        // ---- Plot background ----
        section_heading(ui, "Plot background");
        ui.add_space(1.0);
        egui::Grid::new("bg_grid")
            .num_columns(2)
            .spacing([8.0, 2.0])
            .show(ui, |ui| {
                prop_label(ui, "Color");
                theme::color_swatch(ui, &mut props.background);
                ui.end_row();

                prop_label(ui, "Show grid");
                ui.checkbox(&mut props.show_grid, "");
                ui.end_row();
            });

        // ---- Plot legend ----
        section_heading(ui, "Plot legend");
        ui.add_space(1.0);
        egui::Grid::new("legend_grid")
            .num_columns(2)
            .spacing([8.0, 2.0])
            .show(ui, |ui| {
                prop_label(ui, "Corner");
                egui::ComboBox::from_id_salt("legend_corner")
                    .selected_text(props.legend_corner.label())
                    .show_ui(ui, |ui| {
                        for &c in LegendCorner::ALL {
                            ui.selectable_value(&mut props.legend_corner, c, c.label());
                        }
                    });
                ui.end_row();

                prop_label(ui, "Visible");
                ui.checkbox(&mut props.legend_visible, "");
                ui.end_row();
            });

        // ---- Trigger ----
        section_heading(ui, "Trigger");
        ui.add_space(1.0);
        egui::Grid::new("trigger_grid")
            .num_columns(2)
            .spacing([8.0, 2.0])
            .show(ui, |ui| {
                prop_label(ui, "Color");
                theme::color_swatch(ui, &mut props.trigger_color);
                ui.end_row();

                prop_label(ui, "Visible");
                ui.checkbox(&mut props.trigger_visible, "");
                ui.end_row();
            });

        // ---- Time axis ----
        section_heading(ui, "Time axis");
        ui.add_space(1.0);
        egui::Grid::new("time_axis_grid")
            .num_columns(2)
            .spacing([8.0, 2.0])
            .show(ui, |ui| {
                prop_label(ui, "Sync");
                ui.checkbox(&mut props.sync_time_axis, "");
                ui.end_row();
            });
        axis_range_row(
            ui,
            "time_axis",
            &mut props.time_axis_range,
            props.last_bounds_x,
            &mut axis_dirty,
        );

        // ---- Scalar axis ----
        section_heading(ui, "Scalar axis");
        ui.add_space(1.0);
        axis_range_row(
            ui,
            "scalar_axis",
            &mut props.scalar_axis_range,
            props.last_bounds_y,
            &mut axis_dirty,
        );

        if axis_dirty {
            props.axis_apply_pending = true;
        }

        // Write properties back
        if let Some(egui_tiles::Tile::Pane(p)) = vp.tree.tiles.get_mut(tile_id) {
            p.properties = props;
        }
    } else if kind == PaneKind::Dataframe {
        props.dataframe.normalize();
        let prev_col_count = props.dataframe.column_count;
        let mut next_col_count = prev_col_count;
        let mut apply_widths = false;
        let mut auto_arrange = false;
        let mut remove_duplicates = false;

        section_heading(ui, "Table");
        ui.add_space(1.0);
        ui.push_id(("dataframe_table_props", tile_id), |ui| {
            egui::Grid::new("dataframe_table_grid")
                .num_columns(2)
                .spacing([8.0, 2.0])
                .show(ui, |ui| {
                    prop_label(ui, "Columns");
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        if ui
                            .add_enabled(next_col_count > 1, egui::Button::new("-"))
                            .clicked()
                        {
                            next_col_count -= 1;
                        }
                        ui.add(
                            egui::DragValue::new(&mut next_col_count)
                                .range(1..=DATAFRAME_MAX_COLUMNS)
                                .speed(0.1),
                        );
                        if ui
                            .add_enabled(
                                next_col_count < DATAFRAME_MAX_COLUMNS,
                                egui::Button::new("+"),
                            )
                            .clicked()
                        {
                            next_col_count += 1;
                        }
                    });
                    ui.end_row();
                });
        });

        section_heading(ui, "Number format");
        ui.add_space(1.0);
        ui.push_id(("dataframe_decimals_props", tile_id), |ui| {
            let last_decimals_id = egui::Id::unique(("dataframe_last_float_decimals", tile_id));
            let mut decimals = props
                .dataframe
                .float_decimals
                .unwrap_or_else(|| {
                    ui.ctx()
                        .data(|d| d.get_temp::<usize>(last_decimals_id))
                        .unwrap_or(DATAFRAME_DEFAULT_FIXED_DECIMALS)
                })
                .min(DATAFRAME_MAX_FLOAT_DECIMALS);
            let mut use_fixed_decimals = props.dataframe.float_decimals.is_some();

            egui::Grid::new("dataframe_decimals_grid")
                .num_columns(2)
                .spacing([8.0, 2.0])
                .show(ui, |ui| {
                    prop_label(ui, "Scientific");
                    ui.checkbox(&mut props.dataframe.float_scientific, "")
                        .on_hover_text("Display floating-point values in scientific notation");
                    ui.end_row();

                    prop_label(ui, "Decimals");
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        ui.checkbox(&mut use_fixed_decimals, "").on_hover_text(
                            "Round floating-point values to a fixed number of decimal places (unchecked = natural)",
                        );
                        ui.add_space(2.0);
                        if ui
                            .add_enabled(
                                use_fixed_decimals && decimals > 0,
                                egui::Button::new("-"),
                            )
                            .clicked()
                        {
                            decimals -= 1;
                        }
                        ui.add_enabled(
                            use_fixed_decimals,
                            egui::DragValue::new(&mut decimals)
                                .range(0..=DATAFRAME_MAX_FLOAT_DECIMALS)
                                .speed(0.1),
                        );
                        if ui
                            .add_enabled(
                                use_fixed_decimals && decimals < DATAFRAME_MAX_FLOAT_DECIMALS,
                                egui::Button::new("+"),
                            )
                            .clicked()
                        {
                            decimals += 1;
                        }
                    });
                    ui.end_row();
                });

            ui.ctx()
                .data_mut(|d| d.insert_temp(last_decimals_id, decimals));
            props.dataframe.float_decimals = use_fixed_decimals.then_some(decimals);
        });

        section_heading(ui, "Refresh");
        ui.add_space(1.0);
        ui.push_id(("dataframe_refresh_props", tile_id), |ui| {
            egui::Grid::new("dataframe_refresh_grid")
                .num_columns(2)
                .spacing([8.0, 2.0])
                .show(ui, |ui| {
                    prop_label(ui, "Auto");
                    ui.checkbox(&mut props.dataframe.auto_refresh, "")
                        .on_hover_text("Keep refreshing this Dataframe at the interval below");
                    ui.end_row();

                    prop_label(ui, "Interval");
                    ui.add(
                        egui::DragValue::new(&mut props.dataframe.refresh_interval_secs)
                            .range(
                                DATAFRAME_MIN_REFRESH_INTERVAL_SECS
                                    ..=DATAFRAME_MAX_REFRESH_INTERVAL_SECS,
                            )
                            .speed(0.1)
                            .max_decimals(2)
                            .suffix(" s"),
                    );
                    ui.end_row();

                    prop_label(ui, "Flash");
                    ui.checkbox(&mut props.dataframe.flash_changes, "")
                        .on_hover_text("Briefly highlight values when they change");
                    ui.end_row();
                });
        });

        section_heading(ui, "Column width");
        ui.add_space(2.0);
        ui.push_id(("dataframe_width_ratio", tile_id), |ui| {
            egui::Grid::new("dataframe_ratio_grid")
                .num_columns(2)
                .spacing([8.0, 2.0])
                .show(ui, |ui| {
                    prop_label(ui, "Ratio");
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        ui.add(
                            egui::DragValue::new(&mut props.dataframe.width_ratio[0])
                                .range(DATAFRAME_MIN_WIDTH_RATIO..=DATAFRAME_MAX_WIDTH_RATIO)
                                .speed(0.05)
                                .max_decimals(2),
                        )
                        .on_hover_text("Variable column width ratio");
                        ui.strong(":");
                        ui.add(
                            egui::DragValue::new(&mut props.dataframe.width_ratio[1])
                                .range(DATAFRAME_MIN_WIDTH_RATIO..=DATAFRAME_MAX_WIDTH_RATIO)
                                .speed(0.05)
                                .max_decimals(2),
                        )
                        .on_hover_text("Value column width ratio");
                    });
                    ui.end_row();
                });

            ui.add_space(4.0);
            show_width_ratio_preview_table(ui, tile_id, &mut props.dataframe.width_ratio);
            ui.add_space(6.0);

            if theme::action_button_response_w(
                ui,
                "Apply Column Widths",
                theme::WIDGET_BG,
                true,
                ui.available_width(),
            )
            .on_hover_text("Apply the Variable : Value width ratio to all columns in this table")
            .clicked()
            {
                apply_widths = true;
            }
        });

        let has_vars = !series.is_empty();
        section_heading(ui, "Auto arrange");
        ui.add_space(2.0);
        ui.push_id(("dataframe_auto_arrange", tile_id), |ui| {
            ui.checkbox(
                &mut props.dataframe.auto_arrange_keep_structs,
                "Keep structs together",
            )
            .on_hover_text("Do not split members of the same struct across columns");
            ui.checkbox(
                &mut props.dataframe.auto_arrange_struct_gaps,
                "Blank lines around structs",
            )
            .on_hover_text("Insert an empty row before and after struct groups");
            ui.add_space(4.0);
            if theme::action_button_response_w(
                ui,
                "Auto Arrange",
                theme::WIDGET_BG,
                has_vars,
                ui.available_width(),
            )
            .on_hover_text("Sort variables by name and distribute evenly across columns")
            .clicked()
            {
                auto_arrange = true;
            }
        });

        ui.add_space(4.0);
        ui.separator();
        ui.add_space(4.0);
        if theme::action_button_response_w(
            ui,
            "Add Variables from Text",
            theme::WIDGET_BG,
            can_edit_variable_refs,
            ui.available_width(),
        )
        .on_hover_text("Paste notes or instructions and add every variable they mention")
        .clicked()
        {
            *vp.text_import_request = Some(tile_id);
            ui.ctx().request_repaint();
        }
        ui.add_space(4.0);
        let has_duplicates = vp.tree.tiles.get(tile_id).is_some_and(
            |t| matches!(t, egui_tiles::Tile::Pane(p) if p.has_dataframe_duplicates()),
        );
        if theme::action_button_response_w(
            ui,
            "Remove Duplicates",
            theme::WIDGET_BG,
            can_edit_variable_refs && has_duplicates,
            ui.available_width(),
        )
        .on_hover_text("Remove duplicate variables in this Dataframe, keeping the first occurrence")
        .clicked()
        {
            remove_duplicates = true;
        }
        ui.add_space(4.0);
        if theme::action_button_w(
            ui,
            "Clear Data",
            theme::RED,
            can_edit_variable_refs && has_vars,
            ui.available_width(),
        ) {
            *vp.pending_clear_dataframe = Some(tile_id);
        }

        // Write Dataframe properties back
        if let Some(egui_tiles::Tile::Pane(p)) = vp.tree.tiles.get_mut(tile_id) {
            p.properties.dataframe.auto_refresh = props.dataframe.auto_refresh;
            p.properties.dataframe.refresh_interval_secs = props.dataframe.refresh_interval_secs;
            p.properties.dataframe.flash_changes = props.dataframe.flash_changes;
            p.properties.dataframe.float_decimals = props.dataframe.float_decimals;
            p.properties.dataframe.float_scientific = props.dataframe.float_scientific;
            p.properties.dataframe.width_ratio = props.dataframe.width_ratio;
            p.properties.dataframe.auto_arrange_keep_structs =
                props.dataframe.auto_arrange_keep_structs;
            p.properties.dataframe.auto_arrange_struct_gaps =
                props.dataframe.auto_arrange_struct_gaps;
            p.properties.dataframe.normalize();
            if next_col_count != prev_col_count {
                p.set_dataframe_column_count(next_col_count);
            }
            if apply_widths {
                p.properties.dataframe.apply_width_ratio();
            }
            if auto_arrange {
                p.auto_arrange_dataframe();
            }
            if remove_duplicates {
                p.remove_dataframe_duplicates();
            }
        }
    }

    // ---- Series list ----
    if kind == PaneKind::TimeSeries && !series.is_empty() {
        section_heading(ui, "Series");
        {
            let mut toggle = None;
            let mut remove = None;
            let mut select = None;
            let mut color_change: Option<(usize, egui::Color32)> = None;
            let mut reset_colors = false;
            for (i, s) in series.iter().enumerate() {
                let is_selected = matches!(
                    &*vp.selection,
                    Selection::Series(tid, sidx) if *tid == tile_id && *sidx == i
                );

                let desired = egui::vec2(ui.available_width(), 20.0);
                let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());

                let swatch_rect = egui::Rect::from_center_size(
                    egui::pos2(rect.left() + 13.0, rect.center().y),
                    egui::Vec2::splat(theme::COLOR_SWATCH_SIZE),
                );
                let swatch_id = resp.id.with(("swatch", i));
                let swatch_resp = ui.interact(swatch_rect, swatch_id, egui::Sense::click());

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
                let over_swatch = pointer_pos.is_some_and(|p| swatch_rect.contains(p));
                let over_eye = pointer_pos.is_some_and(|p| eye_rect.contains(p));
                let over_minus = pointer_pos.is_some_and(|p| minus_rect.contains(p));

                if resp.clicked() && !over_swatch && !over_minus && !over_eye {
                    select = Some(i);
                }
                if can_edit_variable_refs && over_minus && resp.clicked() {
                    remove = Some(i);
                }
                if over_eye && resp.clicked() {
                    toggle = Some(i);
                }

                let mut edited = s.color;
                if theme::color_swatch_popup(&swatch_resp, &mut edited) {
                    color_change = Some((i, edited));
                }

                if ui.is_rect_visible(rect) {
                    let active = is_selected || resp.hovered();
                    if active {
                        let bg = if is_selected {
                            theme::SELECT_BG
                        } else {
                            theme::WIDGET_HOVER
                        };
                        ui.painter().rect_filled(rect, 4.0, bg);
                    }

                    theme::color_swatch_at(ui, swatch_rect, &swatch_resp, s.color);

                    let is_system_variable = inspector.is_system_variable_name(&s.var_name);
                    let text_color = if is_selected {
                        theme::TEXT_STRONG
                    } else if !s.visible {
                        theme::TEXT_SUBDUED
                    } else {
                        theme::TEXT_DEFAULT
                    };
                    let font = egui::TextStyle::Monospace.resolve(ui.style());
                    let mut text_x = 24.0;
                    if is_system_variable {
                        text_x += theme::paint_system_variable_badge(
                            ui,
                            rect.left_center() + egui::vec2(text_x, 0.0),
                            if s.visible { 1.0 } else { 0.6 },
                        );
                    }
                    ui.painter().text(
                        rect.left_center() + egui::vec2(text_x, 0.0),
                        egui::Align2::LEFT_CENTER,
                        s.label(),
                        font,
                        text_color,
                    );

                    if resp.hovered() {
                        let btn_font = egui::TextStyle::Body.resolve(ui.style());

                        let minus_bg = if can_edit_variable_refs && over_minus {
                            theme::WIDGET_HOVER
                        } else {
                            egui::Color32::TRANSPARENT
                        };
                        ui.painter().rect_filled(minus_rect, 3.0, minus_bg);
                        ui.painter().text(
                            minus_rect.center(),
                            egui::Align2::CENTER_CENTER,
                            theme::GLYPH_MINUS,
                            btn_font.clone(),
                            if can_edit_variable_refs && over_minus {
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
                        let eye_glyph = if s.visible {
                            theme::GLYPH_EYE
                        } else {
                            theme::GLYPH_EYE_SLASH
                        };
                        ui.painter().text(
                            eye_rect.center(),
                            egui::Align2::CENTER_CENTER,
                            eye_glyph,
                            btn_font,
                            if over_eye {
                                theme::TEXT_STRONG
                            } else if s.visible {
                                theme::TEXT_DEFAULT
                            } else {
                                theme::TEXT_SUBDUED
                            },
                        );
                    }
                }
            }
            ui.add_space(6.0);
            if theme::action_button_response_w(
                ui,
                "Reset Series Colors",
                theme::WIDGET_BG,
                true,
                ui.available_width(),
            )
            .on_hover_text("Reassign default palette colors to all series in order")
            .clicked()
            {
                reset_colors = true;
            }
            if let Some(egui_tiles::Tile::Pane(p)) = vp.tree.tiles.get_mut(tile_id) {
                if let Some(i) = toggle
                    && let Some(s) = p.series.get_mut(i)
                {
                    s.visible = !s.visible;
                }
                if let Some((i, c)) = color_change
                    && let Some(s) = p.series.get_mut(i)
                {
                    s.color = c;
                }
                if let Some(i) = remove
                    && i < p.series.len()
                {
                    p.series.remove(i);
                    if matches!(
                        &*vp.selection,
                        Selection::Series(tid, sidx) if *tid == tile_id && *sidx == i
                    ) {
                        *vp.selection = Selection::Pane(tile_id);
                    }
                }
                if reset_colors {
                    p.reset_series_colors();
                }
            }
            if let Some(i) = select {
                *vp.selection = Selection::Series(tile_id, i);
            }
        }
    }
}

fn show_series_selection(
    ui: &mut egui::Ui,
    vp: &mut ViewportPanelState<'_>,
    tile_id: egui_tiles::TileId,
    idx: usize,
    inspector: &InspectorState,
) {
    let info = vp.tree.tiles.get(tile_id).and_then(|t| {
        if let egui_tiles::Tile::Pane(p) = t {
            p.series.get(idx).cloned().map(|s| (p.kind, s))
        } else {
            None
        }
    });
    let Some((kind, mut sc)) = info else {
        *vp.selection = Selection::Pane(tile_id);
        return;
    };

    let is_system_variable = inspector.is_system_variable_name(&sc.var_name);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = theme::SYSTEM_VARIABLE_BADGE_GAP;
        if is_system_variable {
            theme::system_variable_badge(ui, 1.0);
        }
        ui.label(
            egui::RichText::new(sc.label())
                .strong()
                .color(theme::TEXT_DEFAULT),
        );
    });

    section_heading(ui, "Visualizer");
    ui.add_space(1.0);
    egui::Grid::new("series_props_grid")
        .num_columns(2)
        .spacing([8.0, 2.0])
        .show(ui, |ui| {
            prop_label(ui, "Name");
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = theme::SYSTEM_VARIABLE_BADGE_GAP;
                if is_system_variable {
                    theme::system_variable_badge(ui, 1.0);
                }
                ui.label(
                    egui::RichText::new(&sc.var_name)
                        .monospace()
                        .color(theme::TEXT_DEFAULT),
                );
            });
            ui.end_row();

            if kind == PaneKind::TimeSeries {
                prop_label(ui, "Color");
                theme::color_swatch(ui, &mut sc.color);
                ui.end_row();

                prop_label(ui, "Width");
                ui.add(
                    egui::DragValue::new(&mut sc.width)
                        .range(0.5..=5.0)
                        .speed(0.1)
                        .fixed_decimals(1),
                );
                ui.end_row();
            }
            prop_label(ui, "Visible");
            ui.checkbox(&mut sc.visible, "");
            ui.end_row();
        });

    // Write changes back
    if let Some(egui_tiles::Tile::Pane(p)) = vp.tree.tiles.get_mut(tile_id)
        && let Some(s) = p.series.get_mut(idx)
    {
        *s = sc;
    }
}

/// Axis range row: Auto checkbox + inline range display/edit.
fn axis_range_row(
    ui: &mut egui::Ui,
    id_salt: &str,
    range: &mut AxisRange,
    last_bounds: (f64, f64),
    dirty: &mut bool,
) {
    let mut is_auto = matches!(range, AxisRange::Auto);
    let prev_auto = is_auto;

    egui::Grid::new(id_salt)
        .num_columns(2)
        .spacing([8.0, 2.0])
        .show(ui, |ui| {
            prop_label(ui, "Auto");
            ui.checkbox(&mut is_auto, "");
            ui.end_row();

            if prev_auto && !is_auto {
                let (lo, hi) = last_bounds;
                *range = AxisRange::Manual {
                    min: (lo * 1000.0).round() / 1000.0,
                    max: (hi * 1000.0).round() / 1000.0,
                };
                *dirty = true;
            } else if !prev_auto && is_auto {
                *range = AxisRange::Auto;
                *dirty = true;
            }

            prop_label(ui, "Range");
            match range {
                AxisRange::Auto => {
                    ui.label(
                        egui::RichText::new(format!(
                            "{:.3}  -  {:.3}",
                            last_bounds.0, last_bounds.1
                        ))
                        .color(theme::TEXT_SUBDUED),
                    );
                }
                AxisRange::Manual { min, max } => {
                    ui.horizontal(|ui| {
                        let min_resp =
                            ui.add(egui::DragValue::new(min).speed(0.01).max_decimals(3));
                        ui.label("-");
                        let max_resp =
                            ui.add(egui::DragValue::new(max).speed(0.01).max_decimals(3));
                        if min_resp.changed() || max_resp.changed() {
                            *dirty = true;
                        }
                    });
                }
            }
            ui.end_row();
        });
}

/// Interactive miniature Variable/Value preview table for adjusting `width_ratio`.
/// Dragging the divider keeps `ratio[0]` fixed and recalculates `ratio[1]`.
fn show_width_ratio_preview_table(
    ui: &mut egui::Ui,
    tile_id: egui_tiles::TileId,
    ratio: &mut [f32; 2],
) {
    const HEADER_H: f32 = 22.0;
    const BODY_H: f32 = 22.0;
    let total_h = HEADER_H + BODY_H;
    let total_w = ui.available_width().max(80.0);

    let (table_rect, _) =
        ui.allocate_exact_size(egui::vec2(total_w, total_h), egui::Sense::hover());
    let header_bottom = table_rect.top() + HEADER_H;
    let var_r = ratio[0].max(DATAFRAME_MIN_WIDTH_RATIO);
    let val_r = ratio[1].max(DATAFRAME_MIN_WIDTH_RATIO);
    let sum = var_r + val_r;
    let min_px = (total_w * 0.1).max(20.0).min(total_w * 0.45);
    let var_px = (total_w * (var_r / sum)).clamp(min_px, total_w - min_px);
    let divider_x = table_rect.left() + var_px;

    let grab_rect = egui::Rect::from_min_max(
        egui::pos2(divider_x, table_rect.top()),
        egui::pos2(divider_x, table_rect.bottom()),
    )
    .expand(ui.style().interaction.resize_grab_radius_side);
    let handle_resp = ui.interact(
        grab_rect,
        ui.scope_id().with(("width_ratio_preview_divider", tile_id)),
        egui::Sense::click_and_drag(),
    );
    if handle_resp.dragged()
        && let Some(pointer) = ui.ctx().pointer_latest_pos()
    {
        let next_var_px = (pointer.x - table_rect.left()).clamp(min_px, total_w - min_px);
        let next_val_px = (total_w - next_var_px).max(1.0);
        let raw_val_r = var_r * (next_val_px / next_var_px);
        ratio[1] = ((raw_val_r * 100.0).round() / 100.0)
            .clamp(DATAFRAME_MIN_WIDTH_RATIO, DATAFRAME_MAX_WIDTH_RATIO);
        ui.ctx().request_repaint();
    }
    if handle_resp.hovered() || handle_resp.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeColumn);
    }

    if !ui.is_rect_visible(table_rect) {
        return;
    }

    // Recompute visual divider after drag for zero-lag feedback on the same frame.
    let draw_var_px =
        (total_w * (ratio[0] / (ratio[0] + ratio[1]).max(1e-6))).clamp(min_px, total_w - min_px);
    let draw_divider_x = table_rect.left() + draw_var_px;

    let header_rect =
        egui::Rect::from_x_y_ranges(table_rect.x_range(), table_rect.top()..=header_bottom);
    let body_rect =
        egui::Rect::from_x_y_ranges(table_rect.x_range(), header_bottom..=table_rect.bottom());

    theme::paint_table_header_bg(ui, header_rect);
    ui.painter().rect_filled(body_rect, 0.0, theme::BG_BODY);

    let paint_cell_text =
        |rect: egui::Rect, text: &str, font: egui::FontId, color: egui::Color32| {
            let pad = 6.0_f32.min(rect.width() * 0.5);
            let clip = rect.shrink2(egui::vec2(pad, 0.0));
            let mut painter = ui.painter().clone();
            painter.set_clip_rect(ui.clip_rect().intersect(clip));
            painter.text(
                rect.left_center() + egui::vec2(6.0, 0.0),
                egui::Align2::LEFT_CENTER,
                text,
                font,
                color,
            );
        };

    let header_font = egui::TextStyle::Body.resolve(ui.style());
    let mono_font = egui::TextStyle::Monospace.resolve(ui.style());

    let var_header_rect = egui::Rect::from_x_y_ranges(
        table_rect.left()..=draw_divider_x,
        table_rect.top()..=header_bottom,
    );
    let val_header_rect = egui::Rect::from_x_y_ranges(
        draw_divider_x..=table_rect.right(),
        table_rect.top()..=header_bottom,
    );
    let var_body_rect = egui::Rect::from_x_y_ranges(
        table_rect.left()..=draw_divider_x,
        header_bottom..=table_rect.bottom(),
    );
    let val_body_rect = egui::Rect::from_x_y_ranges(
        draw_divider_x..=table_rect.right(),
        header_bottom..=table_rect.bottom(),
    );

    paint_cell_text(
        var_header_rect,
        "Variable",
        header_font.clone(),
        theme::TEXT_STRONG,
    );
    paint_cell_text(val_header_rect, "Value", header_font, theme::TEXT_STRONG);
    paint_cell_text(
        var_body_rect,
        "var_name",
        mono_font.clone(),
        theme::TEXT_SUBDUED,
    );
    paint_cell_text(val_body_rect, "0.00", mono_font, theme::TEXT_SUBDUED);

    theme::paint_table_header_bottom(ui, table_rect.x_range(), header_bottom);
    theme::paint_table_column_divider(
        ui,
        draw_divider_x,
        table_rect.top(),
        header_bottom,
        table_rect.bottom(),
        handle_resp.hovered(),
        handle_resp.dragged(),
    );
    ui.painter().rect_stroke(
        table_rect,
        0.0,
        egui::Stroke::new(1.0_f32, theme::TABLE_HEADER_STROKE),
        egui::StrokeKind::Inside,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wave::pane::ViewPane;
    use egui::{Event, pos2, vec2};

    #[test]
    fn dataframe_selection_offers_add_from_text() {
        let ctx = egui::Context::default();
        theme::setup_fonts_and_icons(&ctx);
        theme::apply_theme(&ctx);

        let mut tiles = egui_tiles::Tiles::default();
        let table = tiles.insert_pane(ViewPane::new("Dataframe 1", PaneKind::Dataframe));
        let plot = tiles.insert_pane(ViewPane::new("Time Series 1", PaneKind::TimeSeries));
        let root = tiles.insert_tab_tile(vec![table, plot]);
        let mut tree = egui_tiles::Tree::new(egui::Id::unique("add_text_tree"), root, tiles);
        let mut selection = Selection::Pane(plot);
        let mut text_import_request = None;

        let mut run_frame = |events, selection: &mut Selection, request: &mut Option<_>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(pos2(0., 0.), vec2(260., 700.))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::Panel::right("sel_panel")
                    .exact_size(250.0)
                    .show(ui, |ui| {
                        let mut vp = ViewportPanelState {
                            tree: &mut tree,
                            blueprint_order: &mut Vec::new(),
                            selection,
                            hovered_tile: &mut None,
                            hovered_blueprint_var: &mut None,
                            hovered_plot_var: &mut None,
                            drop_hover_panel: &mut false,
                            drop_action: &mut None,
                            pending_clear_dataframe: &mut None,
                            text_import_request: request,
                        };
                        show_selection_panel(ui, &mut vp, &InspectorState::default(), true);
                    });
            });
            out.textures_delta.clear();
            out
        };
        let button_pos = |out: &egui::FullOutput| {
            out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "Add Variables from Text" => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
        };

        // Not offered for a plot.
        run_frame(vec![], &mut selection, &mut text_import_request);
        let out = run_frame(vec![], &mut selection, &mut text_import_request);
        assert!(button_pos(&out).is_none());

        // Offered for a Dataframe even while it is empty: it is how you fill it.
        selection = Selection::Pane(table);
        run_frame(vec![], &mut selection, &mut text_import_request);
        let out = run_frame(vec![], &mut selection, &mut text_import_request);
        let pos = button_pos(&out).expect("Add Variables from Text button");
        let button = |pressed| Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        run_frame(
            vec![Event::PointerMoved(pos), button(true), button(false)],
            &mut selection,
            &mut text_import_request,
        );
        assert_eq!(text_import_request, Some(table));
    }

    #[test]
    fn width_ratio_preview_keeps_left_fixed_and_applies_only_on_click() {
        let ctx = egui::Context::default();
        theme::setup_fonts_and_icons(&ctx);
        theme::apply_theme(&ctx);

        let mut tiles = egui_tiles::Tiles::default();
        let mut df = ViewPane::new("Dataframe 1", PaneKind::Dataframe);
        df.set_dataframe_column_count(2);
        assert_eq!(df.properties.dataframe.width_ratio, [1.0, 0.5]);
        df.properties.dataframe.width_ratio = [3.0, 2.0];
        let tile_id = tiles.insert_pane(df);
        let root = tiles.insert_tab_tile(vec![tile_id]);
        let mut tree = egui_tiles::Tree::new(egui::Id::unique("sel_test_tree"), root, tiles);
        let mut blueprint_order = vec![tile_id];
        let mut selection = Selection::Pane(tile_id);
        let mut hovered_tile = None;
        let mut hovered_blueprint_var = None;
        let mut hovered_plot_var = None;
        let mut drop_hover_panel = false;
        let mut drop_action = None;
        let mut pending_clear = None;
        let mut text_import_request = None;

        let mut run_frame = |events, tree: &mut egui_tiles::Tree<ViewPane>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(pos2(0., 0.), vec2(260., 600.))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::Panel::right("sel_panel")
                    .exact_size(250.0)
                    .show(ui, |ui| {
                        let mut vp = ViewportPanelState {
                            tree,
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
                        show_selection_panel(ui, &mut vp, &InspectorState::default(), true);
                    });
            });
            out.textures_delta.clear();
            out
        };

        run_frame(vec![], &mut tree);
        let out = run_frame(vec![], &mut tree);

        // Locate the preview table's "Variable" and "Value" header labels to find the divider x.
        let var_rect = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "Variable" => {
                    Some(t.visual_bounding_rect())
                }
                _ => None,
            })
            .expect("preview Variable header");
        let val_rect = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "Value" => {
                    Some(t.visual_bounding_rect())
                }
                _ => None,
            })
            .expect("preview Value header");
        let apply_pos = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "Apply Column Widths" => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
            .expect("Apply Column Widths button");

        // Divider sits 6px left of "Value" text left edge.
        let divider_x = val_rect.left() - 6.0;
        let divider_y = var_rect.center().y;
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };

        // Drag preview divider right by 20px -> ratio[0] stays 3.0, ratio[1] decreases,
        // and actual column_weights remain unchanged until Apply is clicked.
        let from = pos2(divider_x, divider_y);
        let to = pos2(divider_x + 20.0, divider_y);
        for events in [
            vec![Event::PointerMoved(from), button(from, true)],
            vec![Event::PointerMoved(to)],
            vec![button(to, false)],
        ] {
            run_frame(events, &mut tree);
        }

        let (ratio_after_drag, weights_before_apply) = match tree.tiles.get(tile_id) {
            Some(egui_tiles::Tile::Pane(p)) => (
                p.properties.dataframe.width_ratio,
                p.properties.dataframe.column_weights.clone(),
            ),
            _ => panic!("pane missing"),
        };
        assert!(
            (ratio_after_drag[0] - 3.0).abs() < 1e-4,
            "left ratio must stay fixed"
        );
        assert!(
            ratio_after_drag[1] < 2.0,
            "right ratio must shrink when dragging divider right"
        );
        assert_eq!(
            weights_before_apply,
            vec![1.0, 0.5, 1.0, 0.5],
            "actual Dataframe widths must not change before clicking Apply"
        );

        // Now click "Apply Column Widths" -> applies [ratio[0], ratio[1]] to every pair.
        run_frame(
            vec![
                Event::PointerMoved(apply_pos),
                button(apply_pos, true),
                button(apply_pos, false),
            ],
            &mut tree,
        );
        let weights_after_apply = match tree.tiles.get(tile_id) {
            Some(egui_tiles::Tile::Pane(p)) => p.properties.dataframe.column_weights.clone(),
            _ => panic!("pane missing"),
        };
        assert_eq!(
            weights_after_apply,
            vec![
                ratio_after_drag[0],
                ratio_after_drag[1],
                ratio_after_drag[0],
                ratio_after_drag[1],
            ]
        );
    }

    #[test]
    fn dataframe_selection_number_format_and_auto_arrange_sections_work() {
        let ctx = egui::Context::default();
        theme::setup_fonts_and_icons(&ctx);
        theme::apply_theme(&ctx);

        let mut tiles = egui_tiles::Tiles::default();
        let mut df = ViewPane::new("Dataframe 1", PaneKind::Dataframe);
        df.set_dataframe_column_count(2);
        for name in [
            "a", "iref.u", "iref.v", "iref.w", "vref.u", "vref.v", "vref.w", "z",
        ] {
            df.add_series(name.to_owned(), egui::Color32::WHITE);
        }
        let tile_id = tiles.insert_pane(df);
        let root = tiles.insert_tab_tile(vec![tile_id]);
        let mut tree = egui_tiles::Tree::new(egui::Id::unique("df_sections_tree"), root, tiles);
        let mut blueprint_order = vec![tile_id];
        let mut selection = Selection::Pane(tile_id);
        let mut hovered_tile = None;
        let mut hovered_blueprint_var = None;
        let mut hovered_plot_var = None;
        let mut drop_hover_panel = false;
        let mut drop_action = None;
        let mut pending_clear = None;
        let mut text_import_request = None;

        let mut run_frame = |events, tree: &mut egui_tiles::Tree<ViewPane>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(pos2(0., 0.), vec2(260., 800.))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::Panel::right("sel_panel_sections")
                    .exact_size(250.0)
                    .show(ui, |ui| {
                        let mut vp = ViewportPanelState {
                            tree,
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
                        show_selection_panel(ui, &mut vp, &InspectorState::default(), true);
                    });
            });
            out.textures_delta.clear();
            out
        };

        let find_text_rect = |out: &egui::FullOutput, label: &str| {
            out.shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == label => {
                        Some(t.visual_bounding_rect())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing label {label:?}"))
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

        run_frame(vec![], &mut tree);
        let out = run_frame(vec![], &mut tree);

        // Standalone sections exist, and Natural is no longer shown (unchecked = natural/raw).
        let _ = find_text_rect(&out, "Number format");
        let _ = find_text_rect(&out, "Auto arrange");
        assert!(
            !out.shapes
                .iter()
                .any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == "Natural"))
        );

        let pane_decimals = |tree: &egui_tiles::Tree<ViewPane>| match tree.tiles.get(tile_id) {
            Some(egui_tiles::Tile::Pane(p)) => p.properties.dataframe.float_decimals,
            _ => panic!("pane missing"),
        };
        let pane_scientific = |tree: &egui_tiles::Tree<ViewPane>| match tree.tiles.get(tile_id) {
            Some(egui_tiles::Tile::Pane(p)) => p.properties.dataframe.float_scientific,
            _ => panic!("pane missing"),
        };

        // Both Scientific and Decimals default to unchecked (natural/raw display).
        assert_eq!(pane_decimals(&tree), None);
        assert!(!pane_scientific(&tree));

        let decimals_rect = find_text_rect(&out, "Decimals");
        let decimals_cb_pos = pos2(
            decimals_rect.left() + PROP_LABEL_WIDTH + 16.0,
            decimals_rect.center().y,
        );
        let plus_pos = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t)
                    if t.galley.text() == "+"
                        && (t.visual_bounding_rect().center().y - decimals_rect.center().y)
                            .abs()
                            < 12.0 =>
                {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
            .expect("Decimals + button");
        let minus_pos = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t)
                    if t.galley.text() == "-"
                        && (t.visual_bounding_rect().center().y - decimals_rect.center().y)
                            .abs()
                            < 12.0 =>
                {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
            .expect("Decimals - button");

        // While Decimals is unchecked, clicking '+' leaves float_decimals as None.
        run_frame(click(plus_pos), &mut tree);
        assert_eq!(pane_decimals(&tree), None);

        // Check Decimals -> enables fixed decimal rounding with default precision.
        run_frame(click(decimals_cb_pos), &mut tree);
        let out = run_frame(vec![], &mut tree);
        assert_eq!(pane_decimals(&tree), Some(DATAFRAME_DEFAULT_FIXED_DECIMALS));

        run_frame(click(plus_pos), &mut tree);
        assert_eq!(
            pane_decimals(&tree),
            Some(DATAFRAME_DEFAULT_FIXED_DECIMALS + 1)
        );
        run_frame(click(minus_pos), &mut tree);
        assert_eq!(pane_decimals(&tree), Some(DATAFRAME_DEFAULT_FIXED_DECIMALS));

        // Uncheck Decimals -> float_decimals returns to None (natural/raw).
        run_frame(click(decimals_cb_pos), &mut tree);
        assert_eq!(pane_decimals(&tree), None);

        // Toggle Scientific checkbox in Number format.
        let sci_rect = find_text_rect(&out, "Scientific");
        let sci_cb_pos = pos2(
            sci_rect.left() + PROP_LABEL_WIDTH + 16.0,
            sci_rect.center().y,
        );
        run_frame(click(sci_cb_pos), &mut tree);
        assert!(pane_scientific(&tree));

        // Both Auto arrange checkboxes default to checked; clicking Auto Arrange applies them.
        let keep_pos = find_text_rect(&out, "Keep structs together").center();
        let gaps_pos = find_text_rect(&out, "Blank lines around structs").center();
        let arrange_pos = find_text_rect(&out, "Auto Arrange").center();

        run_frame(click(arrange_pos), &mut tree);

        match tree.tiles.get(tile_id) {
            Some(egui_tiles::Tile::Pane(p)) => {
                assert!(p.properties.dataframe.auto_arrange_keep_structs);
                assert!(p.properties.dataframe.auto_arrange_struct_gaps);
                assert_eq!(
                    p.series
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
            _ => panic!("pane missing"),
        }

        // Unchecking both Auto arrange checkboxes updates the properties.
        run_frame(click(keep_pos), &mut tree);
        run_frame(click(gaps_pos), &mut tree);
        match tree.tiles.get(tile_id) {
            Some(egui_tiles::Tile::Pane(p)) => {
                assert!(!p.properties.dataframe.auto_arrange_keep_structs);
                assert!(!p.properties.dataframe.auto_arrange_struct_gaps);
            }
            _ => panic!("pane missing"),
        }
    }

    #[test]
    fn remove_duplicates_button_only_deduplicates_selected_dataframe() {
        let ctx = egui::Context::default();
        theme::setup_fonts_and_icons(&ctx);
        theme::apply_theme(&ctx);

        let mut tiles = egui_tiles::Tiles::default();
        let mut df1 = ViewPane::new("Dataframe 1", PaneKind::Dataframe);
        for name in ["alpha", "beta", "alpha"] {
            df1.add_series(name.to_owned(), egui::Color32::WHITE);
        }
        let mut df2 = ViewPane::new("Dataframe 2", PaneKind::Dataframe);
        for name in ["alpha", "beta", "beta"] {
            df2.add_series(name.to_owned(), egui::Color32::WHITE);
        }
        let id1 = tiles.insert_pane(df1);
        let id2 = tiles.insert_pane(df2);
        let root = tiles.insert_tab_tile(vec![id1, id2]);
        let mut tree = egui_tiles::Tree::new(egui::Id::unique("dedup_sel_tree"), root, tiles);
        let mut blueprint_order = vec![id1, id2];
        let mut selection = Selection::Pane(id1);
        let mut hovered_tile = None;
        let mut hovered_blueprint_var = None;
        let mut hovered_plot_var = None;
        let mut drop_hover_panel = false;
        let mut drop_action = None;
        let mut pending_clear = None;
        let mut text_import_request = None;

        let mut run_frame = |events, tree: &mut egui_tiles::Tree<ViewPane>, sel: &mut Selection| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(pos2(0., 0.), vec2(260., 800.))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::Panel::right("sel_panel_dedup")
                    .exact_size(250.0)
                    .show(ui, |ui| {
                        let mut vp = ViewportPanelState {
                            tree,
                            blueprint_order: &mut blueprint_order,
                            selection: sel,
                            hovered_tile: &mut hovered_tile,
                            hovered_blueprint_var: &mut hovered_blueprint_var,
                            hovered_plot_var: &mut hovered_plot_var,
                            drop_hover_panel: &mut drop_hover_panel,
                            drop_action: &mut drop_action,
                            pending_clear_dataframe: &mut pending_clear,
                            text_import_request: &mut text_import_request,
                        };
                        show_selection_panel(ui, &mut vp, &InspectorState::default(), true);
                    });
            });
            out.textures_delta.clear();
            out
        };

        run_frame(vec![], &mut tree, &mut selection);
        let out = run_frame(vec![], &mut tree, &mut selection);
        let btn_pos = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "Remove Duplicates" => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
            .expect("Remove Duplicates button");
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

        // Clicking Remove Duplicates on Dataframe 1 deduplicates only Dataframe 1;
        // Dataframe 2 retains both its overlapping variables and its own duplicate.
        run_frame(click(btn_pos), &mut tree, &mut selection);
        let names_in = |tree: &egui_tiles::Tree<ViewPane>, id| match tree.tiles.get(id) {
            Some(egui_tiles::Tile::Pane(p)) => p
                .series
                .iter()
                .map(|s| s.var_name.clone())
                .collect::<Vec<_>>(),
            _ => panic!("pane missing"),
        };
        assert_eq!(names_in(&tree, id1), vec!["alpha", "beta"]);
        assert_eq!(names_in(&tree, id2), vec!["alpha", "beta", "beta"]);

        // Clicking Remove Duplicates again on Dataframe 1 (no internal duplicates,
        // even though Dataframe 2 has the same variables) leaves Dataframe 1 intact.
        run_frame(click(btn_pos), &mut tree, &mut selection);
        assert_eq!(names_in(&tree, id1), vec!["alpha", "beta"]);
        assert_eq!(names_in(&tree, id2), vec!["alpha", "beta", "beta"]);
    }

    #[test]
    fn reset_series_colors_reassigns_palette_for_selected_wave_only() {
        use crate::wave::pane::default_color;

        let ctx = egui::Context::default();
        theme::setup_fonts_and_icons(&ctx);
        theme::apply_theme(&ctx);

        let custom = egui::Color32::from_rgb(12, 34, 56);
        let mut wave1 = ViewPane::new("Wave 1", PaneKind::TimeSeries);
        wave1.add_series("a".into(), default_color(3));
        wave1.add_series("b".into(), default_color(3));
        wave1.add_series("c".into(), custom);

        let mut wave2 = ViewPane::new("Wave 2", PaneKind::TimeSeries);
        wave2.add_series("x".into(), custom);

        let empty_wave = ViewPane::new("Wave Empty", PaneKind::TimeSeries);

        let mut tiles = egui_tiles::Tiles::default();
        let id1 = tiles.insert_pane(wave1);
        let id2 = tiles.insert_pane(wave2);
        let id_empty = tiles.insert_pane(empty_wave);
        let root = tiles.insert_tab_tile(vec![id1, id2, id_empty]);
        let mut tree = egui_tiles::Tree::new(egui::Id::unique("sel_reset_colors"), root, tiles);
        let mut blueprint_order = vec![id1, id2, id_empty];
        let mut selection = Selection::Pane(id_empty);
        let mut hovered_tile = None;
        let mut hovered_blueprint_var = None;
        let mut hovered_plot_var = None;
        let mut drop_hover_panel = false;
        let mut drop_action = None;
        let mut pending_clear = None;
        let mut text_import_request = None;

        let mut run_frame = |events, tree: &mut egui_tiles::Tree<ViewPane>, sel: &mut Selection| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(pos2(0., 0.), vec2(260., 900.))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::Panel::right("sel_panel_reset_colors")
                    .exact_size(250.0)
                    .show(ui, |ui| {
                        let mut vp = ViewportPanelState {
                            tree,
                            blueprint_order: &mut blueprint_order,
                            selection: sel,
                            hovered_tile: &mut hovered_tile,
                            hovered_blueprint_var: &mut hovered_blueprint_var,
                            hovered_plot_var: &mut hovered_plot_var,
                            drop_hover_panel: &mut drop_hover_panel,
                            drop_action: &mut drop_action,
                            pending_clear_dataframe: &mut pending_clear,
                            text_import_request: &mut text_import_request,
                        };
                        show_selection_panel(ui, &mut vp, &InspectorState::default(), true);
                    });
            });
            out.textures_delta.clear();
            out
        };

        let find_text_rect = |out: &egui::FullOutput, needle: &str| {
            out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == needle => Some(t.visual_bounding_rect()),
                _ => None,
            })
        };

        // Empty wave hides the Series section and button.
        run_frame(vec![], &mut tree, &mut selection);
        let out = run_frame(vec![], &mut tree, &mut selection);
        assert!(find_text_rect(&out, "Reset Series Colors").is_none());

        // Populated wave shows Reset Series Colors below the last series entry.
        selection = Selection::Pane(id1);
        run_frame(vec![], &mut tree, &mut selection);
        let out = run_frame(vec![], &mut tree, &mut selection);
        let last_series_rect = find_text_rect(&out, "c").expect("last series label");
        let btn_rect =
            find_text_rect(&out, "Reset Series Colors").expect("Reset Series Colors button");
        assert!(btn_rect.top() > last_series_rect.bottom());

        let pos = btn_rect.center();
        let click = vec![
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
        ];
        run_frame(click, &mut tree, &mut selection);

        let colors_in = |tree: &egui_tiles::Tree<ViewPane>, id| match tree.tiles.get(id) {
            Some(egui_tiles::Tile::Pane(p)) => p.series.iter().map(|s| s.color).collect::<Vec<_>>(),
            _ => panic!("pane missing"),
        };
        assert_eq!(
            colors_in(&tree, id1),
            vec![default_color(0), default_color(1), default_color(2)]
        );
        assert_eq!(colors_in(&tree, id2), vec![custom]);
    }
}
