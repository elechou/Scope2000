use eframe::egui;

use crate::app::state::{
    CalibrationHealthLevel, CalibrationSnapshot, HardwareState, UiState, UpdateCheckStatus,
    applied_source_label, cal_result_label, cal_state_label, store_result_label,
};
use crate::source::{command_result_text, fault_code_text, fault_source};
use crate::theme;
use crate::wave::pane::{PaneKind, ViewPane};
use crate::wave::selection::Selection;

/// Cancel a close request while the board is Running and surface the stop warning.
pub fn handle_close_guard(ui: &egui::Ui, hardware: &HardwareState, ui_state: &mut UiState) {
    if ui.ctx().input(|i| i.viewport().close_requested()) && hardware.is_running() {
        ui.ctx()
            .send_viewport_cmd(egui::ViewportCommand::CancelClose);
        ui_state.stop_warning_action = Some("Close");
    }
}

/// Modal: "Board is still running -- stop it before doing X" warning.
pub fn show_stop_warning(ui: &egui::Ui, ui_state: &mut UiState) {
    if let Some(action) = ui_state.stop_warning_action {
        egui::Modal::new(egui::Id::unique("stop_warning_modal")).show(ui.ctx(), |ui| {
            ui.set_width(280.0);
            ui.vertical_centered(|ui| {
                ui.add_space(8.0);
                theme::modal_title(ui, "Board is still running");
                ui.add_space(4.0);
                ui.label(format!(
                    "Please stop the board before performing \"{action}\"."
                ));
                ui.add_space(12.0);
                if theme::modal_button(ui, "OK", theme::WIDGET_BG) {
                    ui_state.stop_warning_action = None;
                }
                ui.add_space(4.0);
            });
        });
    }
}

pub fn show_device_info_window(
    ui: &egui::Ui,
    hardware: &HardwareState,
    descriptor_count: usize,
    calibration: CalibrationSnapshot,
    ui_state: &mut UiState,
) {
    if !ui_state.show_device_info_window {
        return;
    }

    const WINDOW_MARGIN: f32 = 8.0;
    // The top and bottom panels have already been allocated, so this bottom
    // edge sits above the status bar and automatically tracks its height.
    let content_rect = ui.available_rect_before_wrap();
    let default_pos = egui::pos2(
        content_rect.right() - WINDOW_MARGIN,
        content_rect.bottom() - WINDOW_MARGIN,
    );

    egui::Window::new("Device Information")
        .id(egui::Id::unique("device_info_window"))
        .open(&mut ui_state.show_device_info_window)
        .pivot(egui::Align2::RIGHT_BOTTOM)
        .default_pos(default_pos)
        .collapsible(false)
        .resizable(false)
        .movable(true)
        .show(ui.ctx(), |ui| {
            ui.set_min_width(380.0);
            if let Some(info) = &hardware.info {
                ui.monospace(format!("project {}", info.project_display_name()));
                ui.monospace(info.build_time_display_text());
                ui.monospace(format!("firmware {}", info.firmware_name));
                ui.monospace(format!("mcu {}", info.mcu_model_label()));
                ui.monospace(format!(
                    "wire {} contract {}",
                    info.protocol_version, info.contract_version
                ));
                ui.monospace(format!("build 0x{:08X}", info.build_hash));
                ui.monospace(format!("tick {} Hz", info.tick_hz));
                ui.monospace(format!(
                    "descriptors {descriptor_count}/{}",
                    info.descriptor_count
                ));
                ui.monospace(format!("capabilities 0x{:08X}", info.capabilities));
            } else {
                ui.monospace("No Viewer2000 session");
            }

            ui.separator();
            show_current_sensor_status(ui, calibration);

            if let Some(status) = &hardware.status {
                ui.separator();
                ui.monospace(format!(
                    "state={}({}) fault={}:{}({}) flags=0x{:04X}",
                    status.system_state,
                    status.system_state.wire_value(),
                    fault_source(status.fault_code).label(),
                    fault_code_text(status.fault_code),
                    status.fault_code,
                    status.status_flags
                ));
                ui.monospace(format!("tick={}", status.tick));
                ui.monospace(format!(
                    "hb={}/{}",
                    status.cpu1_heartbeat, status.cpu2_heartbeat
                ));
                ui.monospace(format!(
                    "cal seq={} result={} fail={}",
                    status.applied_seq, status.calibration_result, status.calibration_fail_index
                ));
                ui.monospace(format!(
                    "scope={} flags=0x{:02X}",
                    hardware.scope_mode_label(),
                    status.scope_flags,
                ));
                ui.monospace(format!(
                    "cmd ack={} result={}({})",
                    status.command_ack_seq.unwrap_or_default(),
                    command_result_text(status.command_result.unwrap_or_default()),
                    status.command_result.unwrap_or_default()
                ));
                if let Some(text) = hardware.pending_system_command_text() {
                    ui.monospace(text);
                }
                if let Some(text) = hardware.last_system_command_text() {
                    ui.monospace(text);
                }
            }
        });
}

fn show_current_sensor_status(ui: &mut egui::Ui, calibration: CalibrationSnapshot) {
    let health = calibration.health();
    let color = match health.level {
        CalibrationHealthLevel::Normal => theme::TEXT_SUBDUED,
        CalibrationHealthLevel::Warning => theme::YELLOW,
        CalibrationHealthLevel::Error => theme::RED,
    };
    let heading = if health.level == CalibrationHealthLevel::Normal {
        "Current Zeroing"
    } else {
        "⚠ Current Zeroing"
    };

    ui.label(egui::RichText::new(heading).strong().color(color));
    ui.monospace(egui::RichText::new(format!("status {}", health.label)).color(color));
    ui.monospace(format!(
        "measurement {} / {}",
        cal_state_label(calibration.state),
        cal_result_label(calibration.result)
    ));
    ui.monospace(format!(
        "active offset {}",
        applied_source_label(calibration.applied_source)
    ));
    let golden = match calibration.store_valid {
        Some(1) => format!(
            "valid seq {}",
            calibration
                .store_sequence
                .map_or("-".to_owned(), |sequence| sequence.to_string())
        ),
        Some(0) => "none".to_owned(),
        Some(value) => format!("valid={value}"),
        None => "unknown".to_owned(),
    };
    ui.monospace(format!("Golden record {golden}"));
    ui.monospace(format!(
        "flash result {}",
        store_result_label(calibration.store_result)
    ));
    ui.label(egui::RichText::new(health.detail).color(color));
}

/// "About Scope2000" modal (triggered from the menu bar).
pub fn show_about_window(ui: &egui::Ui, ui_state: &mut UiState, update_status: &UpdateCheckStatus) {
    if ui_state.show_about_window {
        egui::Modal::new(egui::Id::unique("about_modal")).show(ui.ctx(), |ui| {
            ui.set_width(300.0);
            ui.vertical_centered(|ui| {
                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new("Scope2000")
                        .strong()
                        .size(18.0)
                        .color(theme::TEXT_STRONG),
                );
                ui.label(
                    egui::RichText::new(format!("Version {}", env!("CARGO_PKG_VERSION")))
                        .color(theme::TEXT_SUBDUED),
                );
                ui.add_space(8.0);
                ui.label("Native host UI for Viewer2000.");
                ui.label("Author: Shou Qiu");
                ui.add_space(8.0);
                ui.label(egui::RichText::new("GitHub").color(theme::TEXT_SUBDUED));
                ui.hyperlink_to("elechou/Scope2000", "https://github.com/elechou/Scope2000");
                ui.hyperlink_to(
                    "elechou/Viewer2000",
                    "https://github.com/elechou/Viewer2000",
                );
                show_update_status(ui, update_status);
                ui.add_space(12.0);
                if theme::modal_button(ui, "OK", theme::WIDGET_BG) {
                    ui_state.show_about_window = false;
                }
                ui.add_space(4.0);
            });
        });
    }
}

fn show_update_status(ui: &mut egui::Ui, status: &UpdateCheckStatus) {
    match status {
        UpdateCheckStatus::Idle | UpdateCheckStatus::UpToDate | UpdateCheckStatus::Failed => {}
        UpdateCheckStatus::Checking => {
            ui.add_space(8.0);
            ui.label(egui::RichText::new("Checking for updates...").color(theme::TEXT_SUBDUED));
        }
        UpdateCheckStatus::UpdateAvailable(update) => {
            ui.add_space(8.0);
            ui.colored_label(
                theme::YELLOW,
                format!("Scope2000 {} is available.", update.version),
            );
            if update.title != update.version {
                ui.label(egui::RichText::new(&update.title).color(theme::TEXT_SUBDUED));
            }
            ui.hyperlink_to("Download from GitHub Releases", &update.url);
        }
    }
}

/// Two-step confirmation modal for clearing all variables from a Dataframe pane.
pub fn show_clear_dataframe_modal(
    ui: &egui::Ui,
    ui_state: &mut UiState,
    tree: &mut egui_tiles::Tree<ViewPane>,
    selection: &mut Selection,
) {
    let Some(tile_id) = ui_state.pending_clear_dataframe else {
        return;
    };
    let info = tree.tiles.get(tile_id).and_then(|tile| {
        if let egui_tiles::Tile::Pane(p) = tile
            && p.kind == PaneKind::Dataframe
            && !p.series.is_empty()
        {
            Some((p.name.clone(), p.series.len()))
        } else {
            None
        }
    });
    let Some((pane_name, count)) = info else {
        ui_state.pending_clear_dataframe = None;
        return;
    };

    let mut action: Option<bool> = None;
    let modal = egui::Modal::new(egui::Id::unique("clear_dataframe_modal")).show(ui.ctx(), |ui| {
        ui.set_width(300.0);
        ui.vertical_centered(|ui| {
            ui.add_space(8.0);
            theme::modal_title(ui, "Clear Dataframe");
            ui.add_space(4.0);
            let noun = if count == 1 { "variable" } else { "variables" };
            ui.label(format!("Clear all {count} {noun} from \"{pane_name}\"?"));
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let spacing = ui.spacing().item_spacing.x;
                let btn_total = 60.0 * 2.0 + spacing;
                ui.add_space(((ui.available_width() - btn_total) / 2.0).max(0.0));
                if theme::modal_button(ui, "Clear", theme::RED) {
                    action = Some(true);
                }
                if theme::modal_button(ui, "Cancel", theme::WIDGET_BG) {
                    action = Some(false);
                }
            });
            ui.add_space(4.0);
        });
    });

    if modal.should_close() && action.is_none() {
        action = Some(false);
    }

    match action {
        Some(true) => {
            if let Some(egui_tiles::Tile::Pane(p)) = tree.tiles.get_mut(tile_id) {
                p.series.clear();
            }
            crate::variable::panel::clear_var_picker(ui.ctx());
            if matches!(selection, Selection::Series(tid, _) if *tid == tile_id) {
                *selection = Selection::Pane(tile_id);
            }
            ui_state.pending_clear_dataframe = None;
        }
        Some(false) => {
            ui_state.pending_clear_dataframe = None;
        }
        None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wave::pane;
    use egui::{Event, pos2, vec2};

    #[test]
    fn clear_dataframe_modal_requires_confirmation() {
        let ctx = egui::Context::default();
        theme::setup_fonts_and_icons(&ctx);
        theme::apply_theme(&ctx);

        let mut tiles = egui_tiles::Tiles::default();
        let mut df = ViewPane::new("Dataframe 1", PaneKind::Dataframe);
        df.add_series("speed".into(), pane::default_color(0));
        df.add_series("torque".into(), pane::default_color(1));
        let tile_id = tiles.insert_pane(df);
        let root = tiles.insert_tab_tile(vec![tile_id]);
        let mut tree = egui_tiles::Tree::new(egui::Id::unique("test_tree"), root, tiles);
        let mut selection = Selection::Pane(tile_id);
        let mut ui_state = UiState {
            pending_clear_dataframe: Some(tile_id),
            ..UiState::default()
        };

        let run_frame = |events,
                         ui_state: &mut UiState,
                         tree: &mut egui_tiles::Tree<ViewPane>,
                         selection: &mut Selection| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(pos2(0., 0.), vec2(600., 400.))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                show_clear_dataframe_modal(ui, ui_state, tree, selection);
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

        // Render modal and find Cancel / Clear buttons
        run_frame(vec![], &mut ui_state, &mut tree, &mut selection);
        let out = run_frame(vec![], &mut ui_state, &mut tree, &mut selection);
        let find_btn = |out: &egui::FullOutput, label: &str| {
            out.shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == label => {
                        Some(t.visual_bounding_rect().center())
                    }
                    _ => None,
                })
                .expect(label)
        };

        // 1. Clicking Cancel dismisses modal and preserves all series
        let cancel_pos = find_btn(&out, "Cancel");
        run_frame(click(cancel_pos), &mut ui_state, &mut tree, &mut selection);
        assert_eq!(ui_state.pending_clear_dataframe, None);
        let Some(egui_tiles::Tile::Pane(p)) = tree.tiles.get(tile_id) else {
            panic!("pane missing");
        };
        assert_eq!(p.series.len(), 2);

        // 2. Re-open modal and click Clear -> clears all series
        ui_state.pending_clear_dataframe = Some(tile_id);
        run_frame(vec![], &mut ui_state, &mut tree, &mut selection);
        let out = run_frame(vec![], &mut ui_state, &mut tree, &mut selection);
        let clear_pos = find_btn(&out, "Clear");
        run_frame(click(clear_pos), &mut ui_state, &mut tree, &mut selection);
        assert_eq!(ui_state.pending_clear_dataframe, None);
        let Some(egui_tiles::Tile::Pane(p)) = tree.tiles.get(tile_id) else {
            panic!("pane missing");
        };
        assert!(p.series.is_empty());
    }
}
