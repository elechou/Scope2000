mod actions;
pub(crate) mod state;

use std::sync::mpsc;
use std::time::{Duration, Instant};

use eframe::egui;

use crate::console::{LogBuffer, LogLevel};
use crate::source::v2k::{V2kSource, transport};
use crate::source::{
    CAP_CAL, CAP_SYSTEM_CMD, DataSource, ScopeMode, SourceHandle, SystemCommand, SystemState,
    fault_status_text,
};
use crate::theme;
use crate::variable::InspectorState;
use crate::variable::panel::{ControllerPermissions, VariableListPermissions};
use crate::wave::csv::CsvState;
use crate::wave::data::PlotData;
use crate::wave::viewer_panel::ViewportPanelState;
use crate::wave::{PLOT_MAX_POINTS, WaveState, pane::PaneKind};

use self::actions::source_commands::WatchReads;
use self::state::{
    AppConfig, CalibrationState, HardwareState, ProjectCandidate, ProjectContext, SequencerState,
    UiState, UpdateCheckState, UpdateCheckStatus, ViewportState, WorkspaceAutosaveState,
    WorkspaceState, WorkspaceStore,
};

const DC_VOLTAGE_READ_PERIOD: Duration = Duration::from_secs(1);
/// How often the bound CCS project is re-scanned for a fresh build so a
/// recompile is noticed live, without blocking the UI on a directory walk.
pub(in crate::app) const LOCAL_METADATA_REFRESH_PERIOD: Duration = Duration::from_secs(2);
/// Longest nap of a connected but idle UI: the host-side polling timers are
/// only looked at when a frame runs.
const CONNECTED_WAKE_PERIOD: Duration = Duration::from_millis(250);

const SYSTEM_PANEL_WIDTH: f32 = 300.0;
const DATA_PANEL_DEFAULT_WIDTH: f32 = 310.0;
const DATA_PANEL_MIN_WIDTH: f32 = 250.0;
const SELECTION_PANEL_MIN_WIDTH: f32 = 250.0;

pub struct ScopeApp {
    hardware: HardwareState,
    calibration: CalibrationState,
    source: SourceHandle,
    inspector: InspectorState,
    viewport: ViewportState,
    wave: WaveState,
    plot_data: PlotData,
    csv: CsvState,
    log: LogBuffer,
    ui: UiState,
    system_header_gpu_ready: bool,
    config: AppConfig,
    workspace: WorkspaceState,
    project: ProjectContext,
    project_scan: Option<mpsc::Receiver<Vec<ProjectCandidate>>>,
    project_metadata_scan: Option<mpsc::Receiver<Result<state::LocalBuildScan, String>>>,
    local_report_path: Option<std::path::PathBuf>,
    project_candidates: Vec<ProjectCandidate>,
    project_index_target: Option<String>,
    pending_rebind: Option<state::LocalProject>,
    pending_delete_project: Option<String>,
    update_check: UpdateCheckState,
    update_check_rx: Option<mpsc::Receiver<UpdateCheckStatus>>,
    watch_reads: WatchReads,
    next_dc_voltage_read: Instant,
    next_metadata_refresh: Instant,
    workspace_watch_restored: bool,
    descriptor_catalog_ready: bool,
    workspace_autosave: WorkspaceAutosaveState,
    /// Script Runner: script buffer + worker handle + per-run effects.
    sequencer: SequencerState,
    /// Script Runner Python: managed environment, packages, background jobs.
    python: crate::python::env::PythonRuntime,
}

impl ScopeApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::setup_fonts_and_icons(&cc.egui_ctx);
        theme::apply_theme(&cc.egui_ctx);
        let system_header_gpu_ready = theme::init_system_header_renderer(cc);

        let config = AppConfig::load();
        let legacy_backup_error = config
            .legacy_workspace
            .as_ref()
            .and_then(|legacy| WorkspaceStore::save_legacy(legacy).err());
        let project = ProjectContext::load(&config);
        let mut workspace = project
            .active_name
            .as_deref()
            .map(WorkspaceStore::load)
            .unwrap_or_default();
        workspace.acquisition.clamp();

        let mut hardware = HardwareState {
            port: config.port.clone(),
            baud: config.baud,
            serial_ports: transport::available_serial_ports(),
            ..HardwareState::default()
        };
        if !hardware.port.is_empty() && !hardware.serial_ports.contains(&hardware.port) {
            hardware.serial_ports.insert(0, hardware.port.clone());
        }

        let repaint_ctx = cc.egui_ctx.clone();
        let mut python = crate::python::env::PythonRuntime::new(
            AppConfig::local_data_dir().join("python-env"),
            std::sync::Arc::new(move || repaint_ctx.request_repaint()),
        );
        python.refresh();

        let mut app = Self {
            hardware,
            calibration: CalibrationState::new(),
            source: Box::new(V2kSource::with_repaint_context(cc.egui_ctx.clone())).spawn(),
            inspector: InspectorState::default(),
            viewport: ViewportState::new(),
            wave: WaveState {
                settings: workspace.acquisition.clone(),
                settings_snapshot: workspace.acquisition.clone(),
                control: workspace.wave_control,
                ..WaveState::default()
            },
            plot_data: PlotData::new(PLOT_MAX_POINTS),
            csv: CsvState {
                snapshot_dir: workspace.csv_export.snapshot_dir.clone(),
                filename_template: workspace.csv_export.filename_template.clone(),
                ultra_fast: workspace.csv_export.ultra_fast,
                save_with_screenshot: workspace.csv_export.save_with_screenshot,
                ..CsvState::default()
            },
            log: LogBuffer::default(),
            ui: UiState::default(),
            system_header_gpu_ready,
            config,
            workspace,
            project,
            project_scan: None,
            project_metadata_scan: None,
            local_report_path: None,
            project_candidates: Vec::new(),
            project_index_target: None,
            pending_rebind: None,
            pending_delete_project: None,
            update_check: UpdateCheckState::default(),
            update_check_rx: None,
            watch_reads: WatchReads::default(),
            next_dc_voltage_read: Instant::now(),
            next_metadata_refresh: Instant::now(),
            workspace_watch_restored: false,
            descriptor_catalog_ready: false,
            workspace_autosave: WorkspaceAutosaveState::new(),
            sequencer: SequencerState::default(),
            python,
        };
        app.restore_workspace_layout();
        app.reset_workspace_autosave_baseline();
        app.begin_local_project_metadata_refresh();
        if let Some(error) = legacy_backup_error {
            app.log.push(
                LogLevel::Warn,
                format!("Failed to back up the legacy workspace: {error}"),
            );
        }
        app.auto_connect_on_startup();
        app
    }

    fn auto_connect_on_startup(&mut self) {
        if self.hardware.port.is_empty() {
            let Some(port) = self.hardware.serial_ports.first().cloned() else {
                return;
            };
            self.hardware.port = port;
        }
        self.log.push(
            LogLevel::Info,
            format!("Auto-connecting to {}", self.hardware.endpoint_label()),
        );
        self.connect();
    }

    fn has_capability(&self, capability: u32) -> bool {
        self.hardware
            .info
            .as_ref()
            .is_some_and(|info| info.has(capability))
    }

    fn system_panel(&mut self, ui: &mut egui::Ui) {
        let system_state = self
            .hardware
            .status
            .as_ref()
            .map(|status| status.system_state);
        let header_status = match system_state {
            Some(SystemState::Running) => theme::SystemHeaderStatus::Running,
            Some(SystemState::Fault) => theme::SystemHeaderStatus::Fault,
            _ => theme::SystemHeaderStatus::Idle,
        };
        theme::system_section_header(ui, "System", header_status, self.system_header_gpu_ready);
        ui.add_space(4.0);
        let system_command_pending = self.hardware.pending_system_command.is_some();
        let can_send_system_command = self.hardware.connected
            && self.has_capability(CAP_SYSTEM_CMD)
            && !system_command_pending;
        let voltage_protect_block_reason = self.voltage_protect_start_block_reason();
        let can_start = can_send_system_command
            && self.project_policy().system_start
            && matches!(system_state, Some(SystemState::Idle))
            && self.current_zeroing_start_ready()
            && voltage_protect_block_reason.is_none();
        let can_stop =
            can_send_system_command && matches!(system_state, Some(SystemState::Running));

        if matches!(system_state, Some(SystemState::Fault)) {
            let clear_w = ui.available_width();
            if theme::action_button_w(
                ui,
                "Clear Fault",
                theme::RED,
                can_send_system_command,
                clear_w,
            ) {
                self.send_system_command(SystemCommand::ClearFault);
            }
        } else {
            let button_gap = ui.spacing().item_spacing.x;
            let button_w = ((ui.available_width() - button_gap) / 2.0).max(0.0);
            ui.horizontal(|ui| {
                if theme::action_button_w(ui, "Start", theme::GREEN, can_start, button_w) {
                    self.start_system();
                }
                if theme::action_button_w(ui, "Stop", theme::RED, can_stop, button_w) {
                    self.send_system_command(SystemCommand::Stop);
                }
            });
        }

        let (state_label, state_color) =
            user_system_state_label(system_state, self.hardware.connected);
        ui.colored_label(state_color, format!("User system: {state_label}"));
        if let Some(text) = self.hardware.pending_system_command_text() {
            ui.colored_label(theme::YELLOW, text);
        }
        if let Some(text) = self.hardware.last_system_command_text() {
            ui.colored_label(theme::TEXT_SUBDUED, text);
        }
        if let Some(reason) = self.current_zeroing_start_block_reason()
            && can_send_system_command
            && matches!(system_state, Some(SystemState::Idle))
        {
            ui.colored_label(theme::YELLOW, reason);
        }
        if let Some(reason) = voltage_protect_block_reason
            && can_send_system_command
            && matches!(system_state, Some(SystemState::Idle))
        {
            ui.colored_label(theme::YELLOW, reason);
        }
        if let Some(status) = &self.hardware.status
            && status.fault_code != 0
        {
            ui.colored_label(theme::RED, fault_status_text(status.fault_code));
        }
        self.performance_panel(ui);
    }

    fn performance_panel(&self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        ui.label(egui::RichText::new("Control Cycle Budget").strong());
        ui.add_space(2.0);

        let sample = self.hardware.performance.sample();
        let width = ui.available_width();
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(width, LOAD_BAR_HEIGHT), egui::Sense::hover());
        let hover = response.hover_pos();
        let painter = ui.painter();

        if let Some(sample) = sample {
            let segments = [
                (theme::LOAD_ADC, sample.adc_at_peak() as f32),
                (theme::LOAD_CONTROL, sample.control_at_peak as f32),
                (theme::LOAD_SCOPE, sample.scope_at_peak as f32),
                (theme::LOAD_RUNTIME, sample.runtime_at_peak() as f32),
                (theme::LOAD_HEADROOM, sample.headroom_at_peak() as f32),
            ];
            paint_load_bar(painter, rect, &segments, sample.cycle_budget as f32, hover);

            response.on_hover_ui(|ui| {
                ui.set_min_width(LOAD_TOOLTIP_WIDTH);
                ui.colored_label(
                    theme::LOAD_ADC,
                    format!("ADC/EOC: {} cycles", sample.adc_at_peak()),
                );
                ui.colored_label(
                    theme::LOAD_CONTROL,
                    format!("Control: {} cycles", sample.control_at_peak),
                );
                ui.colored_label(
                    theme::LOAD_SCOPE,
                    format!("Scope: {} cycles", sample.scope_at_peak),
                );
                ui.colored_label(
                    theme::LOAD_RUNTIME,
                    format!("Runtime: {} cycles", sample.runtime_at_peak()),
                );
                ui.colored_label(
                    theme::TEXT_SUBDUED,
                    format!("Headroom: {} cycles", sample.headroom_at_peak()),
                );
                ui.label(format!("Budget: {} cycles", sample.cycle_budget));
                ui.label(format!("ISR overflows: {}", sample.overflows));
            });

            let text = format!(
                "Peak {:.0}% · Avg {:.0}% · Violations {}",
                sample.peak_percent(),
                sample.average_percent(),
                sample.violations
            );
            ui.label(
                egui::RichText::new(text)
                    .small()
                    .color(if sample.has_violation() {
                        theme::RED
                    } else {
                        theme::TEXT_SUBDUED
                    }),
            );
        } else {
            paint_load_bar(painter, rect, &[(theme::LOAD_HEADROOM, 1.0)], 1.0, None);
            let text = if self.hardware.connected && self.hardware.performance.is_available() {
                "Collecting performance data…"
            } else {
                "Performance data unavailable"
            };
            ui.label(egui::RichText::new(text).small().color(theme::TEXT_SUBDUED));
        }
    }

    fn render_viewport(&mut self, ui: &mut egui::Ui) {
        if self.inspector.descriptors.is_empty() {
            crate::ui::welcome::show(ui);
            return;
        }

        let can_edit_variable_refs = self.project_policy().edit_variable_refs;
        let mut refresh = crate::wave::tiles::DataframeRefresh {
            enabled: self.hardware.connected
                && self.descriptor_catalog_ready
                && self.has_capability(CAP_CAL),
            continuous: self.ui.varmap_continuous_refresh,
            requested: false,
        };
        let mut vp = ViewportPanelState {
            tree: &mut self.viewport.tree,
            blueprint_order: &mut self.viewport.blueprint_order,
            selection: &mut self.viewport.selection,
            hovered_tile: &mut self.viewport.hovered_tile,
            hovered_blueprint_var: &mut self.viewport.hovered_blueprint_var,
            hovered_plot_var: &mut self.viewport.hovered_plot_var,
            drop_hover_panel: &mut self.viewport.drop_hover_panel,
            drop_action: &mut self.viewport.drop_action,
            pending_clear_dataframe: &mut self.ui.pending_clear_dataframe,
            text_import_request: &mut self.ui.text_import_request,
        };
        if let Some(feedback) = crate::wave::viewer_panel::show_viewport(
            ui,
            &mut vp,
            &self.plot_data,
            &self.inspector,
            &mut refresh,
            crate::wave::scope_channel_limit(self.hardware.info.as_ref()),
            can_edit_variable_refs,
        ) {
            self.log.push(LogLevel::Warn, feedback.message());
        }

        let resumed = refresh.continuous && !self.ui.varmap_continuous_refresh;
        self.ui.varmap_continuous_refresh = refresh.continuous;
        if self.sync_dataframe_pins() || refresh.requested || resumed {
            self.request_watch_read();
        }
    }

    fn apply_var_drag_delete(&mut self, payload: crate::wave::dnd::VarDragPayload) -> bool {
        use crate::wave::dnd::DragSource;
        use crate::wave::selection::Selection;

        match payload.source {
            DragSource::VariableMap => false,
            DragSource::VariableController { row } => {
                self.inspector.remove_watches(|watch| watch.row == row) > 0
            }
            DragSource::DataframeRow { tile_id, index }
            | DragSource::WaveLayout { tile_id, index } => {
                let Some(egui_tiles::Tile::Pane(pane)) = self.viewport.tree.tiles.get_mut(tile_id)
                else {
                    return false;
                };
                if index >= pane.series.len() {
                    return false;
                }
                pane.series.remove(index);
                self.viewport.selection = match &self.viewport.selection {
                    Selection::Series(tid, sidx) if *tid == tile_id => {
                        if *sidx == index {
                            Selection::Pane(tile_id)
                        } else if *sidx > index {
                            Selection::Series(tile_id, *sidx - 1)
                        } else {
                            self.viewport.selection.clone()
                        }
                    }
                    _ => self.viewport.selection.clone(),
                };
                false
            }
        }
    }

    fn handle_menu_action(&mut self, action: crate::ui::menu_bar::MenuAction) {
        match action {
            crate::ui::menu_bar::MenuAction::OpenProject => self.begin_project_index(),
            crate::ui::menu_bar::MenuAction::OpenRecentProject(name) => {
                self.open_recent_project(&name)
            }
            crate::ui::menu_bar::MenuAction::ManageProjects => {
                self.project.show_project_manager = true;
            }
            crate::ui::menu_bar::MenuAction::ImportConfiguration => {
                self.import_workspace_configuration_with_dialog()
            }
            crate::ui::menu_bar::MenuAction::ExportConfiguration => {
                self.export_workspace_configuration_with_dialog()
            }
            crate::ui::menu_bar::MenuAction::SaveWorkspace => self.save_workspace_with_log(),
            crate::ui::menu_bar::MenuAction::ResetLayout => {
                self.reset_layout();
                self.log.push(LogLevel::Info, "Layout reset".to_owned());
            }
        }
    }
}

const LOAD_BAR_HEIGHT: f32 = 8.0;
const LOAD_SEG_GAP: f32 = 2.0;
const LOAD_SEG_ROUND: f32 = 2.0;
/// Floor width for any non-empty block, so sub-1% slivers stay visible and read
/// at a uniform height instead of collapsing into sub-pixel fuzz. Set to 0.0
/// for strictly proportional widths.
const LOAD_SEG_MIN_W: f32 = 2.0;
const LOAD_TOOLTIP_WIDTH: f32 = 220.0;

/// Paint the cycle-budget bar as discrete blocks separated by a uniform gap.
/// Each `(color, cycles)` block is sized proportionally to `total`. Gaps are
/// reserved up front (not carved out of the blocks) so they stay constant, and
/// the corner radius is clamped to each block's own width so thin slivers keep
/// full height instead of rounding down to a dot. The block under the pointer
/// (if any) is brightened.
fn paint_load_bar(
    painter: &egui::Painter,
    rect: egui::Rect,
    segments: &[(egui::Color32, f32)],
    total: f32,
    hover: Option<egui::Pos2>,
) {
    if total <= 0.0 {
        return;
    }
    let visible = segments.iter().filter(|(_, cycles)| *cycles > 0.0).count();
    if visible == 0 {
        return;
    }

    // Reserve the gaps before distributing pixels to fills, so every gap is
    // exactly LOAD_SEG_GAP regardless of how thin its neighbours are.
    let fill_budget = (rect.width() - LOAD_SEG_GAP * (visible - 1) as f32).max(0.0);
    let half_height = rect.height() * 0.5;
    let right = rect.right();

    let mut x = rect.left();
    for (color, cycles) in segments {
        if *cycles <= 0.0 || x >= right {
            continue;
        }
        let w = (fill_budget * cycles / total).max(LOAD_SEG_MIN_W);
        let seg_right = (x + w).min(right);
        if seg_right > x {
            // Radius never exceeds half the block's own width (or height), so a
            // 2px sliver stays a full-height bar rather than a rounded pill.
            let radius = LOAD_SEG_ROUND
                .min((seg_right - x) * 0.5)
                .min(half_height)
                .round() as u8;
            let seg = egui::Rect::from_min_max(
                egui::pos2(x, rect.top()),
                egui::pos2(seg_right, rect.bottom()),
            );
            let hot = hover.is_some_and(|p| seg.contains(p));
            let fill = if hot {
                color.gamma_multiply(1.15)
            } else {
                *color
            };
            painter.rect_filled(seg, egui::CornerRadius::same(radius), fill);
        }
        x = seg_right + LOAD_SEG_GAP;
    }
}

fn user_system_state_label(state: Option<SystemState>, connected: bool) -> (String, egui::Color32) {
    match state {
        Some(SystemState::Idle) => ("IDLE".to_owned(), theme::TEXT_SUBDUED),
        Some(SystemState::Running) => ("RUNNING".to_owned(), theme::GREEN),
        Some(SystemState::Fault) => ("FAULT".to_owned(), theme::RED),
        Some(SystemState::Init) => ("INIT".to_owned(), theme::YELLOW),
        Some(SystemState::Unknown(value)) => (format!("STATE {value}"), theme::TEXT_SUBDUED),
        None if connected => ("UNKNOWN".to_owned(), theme::TEXT_SUBDUED),
        None => ("DISCONNECTED".to_owned(), theme::TEXT_SUBDUED),
    }
}

impl eframe::App for ScopeApp {
    fn on_exit(&mut self) {
        // A live script must not keep driving the device after the window
        // closes: abort it (the on_abort commit is queued before shutdown).
        if self.sequencer.run_active() {
            self.seq_abort_run("application closing");
            if let Some(handle) = self.sequencer.worker.take() {
                let _ = handle.join();
            }
        }
        // Also flushes the script buffer.
        self.script_save_now();
        self.save_workspace();
        self.source.shutdown();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.render_ui(ui);
    }
}

impl ScopeApp {
    fn render_ui(&mut self, ui: &mut egui::Ui) {
        self.poll_events();
        self.service_sequencer(ui.ctx());
        let next_watch_read = self.poll_watch_reads();
        self.poll_dc_voltage_reads();
        self.poll_current_sensor_calibration_reads();
        if self.hardware.connected {
            // Hardware events wake egui immediately. This low-frequency wake
            // only services the fastest host-side polling timer while idle;
            // the running-header animation schedules its own 16 ms repaint.
            ui.ctx()
                .request_repaint_after(next_watch_read.map_or(CONNECTED_WAKE_PERIOD, |wait| {
                    wait.min(CONNECTED_WAKE_PERIOD)
                }));
        }

        if std::mem::take(&mut self.ui.apply_panel_sizes) {
            self.apply_saved_panel_sizes(ui);
        }

        crate::ui::modals::handle_close_guard(ui, &self.hardware, &mut self.ui);
        crate::ui::modals::show_stop_warning(ui, &mut self.ui);
        self.poll_update_check(ui.ctx());
        if self.ui.show_about_window {
            self.begin_update_check_if_needed(ui.ctx());
        }
        crate::ui::modals::show_about_window(ui, &mut self.ui, &self.update_check.status);
        self.poll_project_scan();
        self.poll_local_project_metadata();
        self.maybe_refresh_local_project_metadata();
        if self.project_metadata_scan.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        } else if self.project.local.is_some() {
            // Keep the timer ticking while idle so a CCS recompile is detected
            // even when no firmware is driving 16 ms repaints.
            ui.ctx()
                .request_repaint_after(LOCAL_METADATA_REFRESH_PERIOD);
        }
        self.refresh_unresolved_refs();
        self.show_project_modals(ui);
        crate::ui::modals::show_clear_dataframe_modal(
            ui,
            &mut self.ui,
            &mut self.viewport.tree,
            &mut self.viewport.selection,
        );
        self.show_text_import_window(ui.ctx());

        let recent_projects: Vec<String> = self
            .project
            .registry
            .recent_names()
            .map(str::to_owned)
            .collect();
        if let Some(action) = crate::ui::menu_bar::show(ui, &mut self.ui, &recent_projects) {
            self.handle_menu_action(action);
        }
        self.show_script_window(ui.ctx());
        self.show_settings_window(ui.ctx());
        let calibration_snapshot = self.current_sensor_calibration_snapshot();
        let dc_voltage_snapshot = self.dc_voltage_snapshot();
        if let Some(action) = crate::ui::status_bar::show(
            ui,
            &mut self.hardware,
            &mut self.ui,
            &mut self.log,
            dc_voltage_snapshot,
            calibration_snapshot,
        ) {
            use crate::ui::status_bar::StatusBarAction;
            match action {
                StatusBarAction::Connect => self.connect(),
                StatusBarAction::CancelConnect => self.hardware.connecting = false,
                StatusBarAction::Disconnect => self.disconnect_or_warn(),
            }
        }
        crate::ui::modals::show_device_info_window(
            ui,
            &self.hardware,
            self.inspector.descriptors.len(),
            calibration_snapshot,
            &mut self.ui,
        );
        let calibration_gate = self.current_sensor_calibration_gate();
        if let Some(action) = crate::ui::current_sensor_calibration::show(
            ui,
            &mut self.ui,
            &mut self.calibration,
            calibration_gate,
            calibration_snapshot,
            &self.inspector,
        ) {
            use crate::ui::current_sensor_calibration::CurrentSensorCalibrationAction;
            match action {
                CurrentSensorCalibrationAction::MeasureZero => {
                    self.send_calibration_command(crate::source::CalibrationCommand::MeasureZero);
                }
                CurrentSensorCalibrationAction::CommitToFlash => {
                    self.send_calibration_command(crate::source::CalibrationCommand::CommitToFlash);
                }
            }
        }

        theme::pretick_panel_animation(ui, "console_panel", self.ui.show_console_panel);
        let mut show_console = self.ui.show_console_panel;
        let console_resizing = theme::panel_resize_dragged(ui, "console_panel");
        egui::Panel::bottom("console_panel")
            .resizable(true)
            .default_size(250.0)
            .min_size(80.0)
            .frame(theme::side_panel_frame())
            .show_collapsible(ui, &mut show_console, |ui| {
                crate::console::panel::show(ui, &mut self.log, console_resizing);
            });
        self.ui.show_console_panel = show_console;

        self.viewport.drop_hover_panel = false;
        self.viewport.drop_action = None;
        self.show_system_side_panel(ui);
        self.show_variable_list_window(ui.ctx());
        self.poll_csv_save();
        self.show_data_side_panel(ui);
        self.sync_csv_template_vars();
        self.show_overwrite_modal(ui);
        self.show_selection_side_panel(ui);

        egui::CentralPanel::default()
            .frame(egui::Frame::default().fill(theme::BG_BODY))
            .show(ui, |ui| self.render_viewport(ui));

        self.record_panel_sizes(ui);
        self.poll_workspace_autosave(ui.ctx());
    }
}

/// Side panels, left to right.
impl ScopeApp {
    /// Project, system state and Variable Controller. Always visible.
    fn show_system_side_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("system_panel")
            .resizable(false)
            .exact_size(SYSTEM_PANEL_WIDTH)
            .show_separator_line(true)
            .frame(theme::side_panel_frame())
            .show(ui, |ui| {
                self.project_panel(ui);
                ui.separator();
                self.system_panel(ui);
                ui.add_space(4.0);

                let can_edit_refs = self.project_policy().edit_variable_refs;
                if can_edit_refs
                    && let Some(payload) = crate::variable::panel::trash_drop(
                        ui,
                        ui.max_rect(),
                        &mut self.viewport.drop_action,
                    )
                    && self.apply_var_drag_delete(payload)
                {
                    self.request_watch_read();
                }

                let write_block = self.parameter_write_block();
                let var_out = crate::variable::panel::show_variables(
                    ui,
                    &mut self.inspector,
                    self.ui.show_all_variables,
                    ControllerPermissions {
                        edit_refs: can_edit_refs,
                        write_block,
                    },
                    &mut self.viewport.drop_hover_panel,
                    &mut self.viewport.drop_action,
                );
                if var_out.toggle_all_variables {
                    self.ui.show_all_variables = !self.ui.show_all_variables;
                }
                if !var_out.to_write.is_empty() {
                    self.write_variables(var_out.to_write);
                }
                if var_out.watch_changed {
                    self.request_watch_read();
                }
            });
    }

    fn show_variable_list_window(&mut self, ctx: &egui::Context) {
        if !self.ui.show_all_variables || self.inspector.descriptors.is_empty() {
            return;
        }
        let edit_refs = self.project_policy().edit_variable_refs;
        let dangling =
            crate::variable::panel::collect_dangling_vars(&self.inspector, &self.viewport.tree);
        let (_, clear_dangling) = variable_list_window(
            ctx,
            &mut self.ui.show_all_variables,
            &self.inspector,
            &dangling,
            &mut self.ui.source_filter,
            VariableListPermissions {
                edit_refs,
                // With another project's catalog loaded, every variable of
                // this workspace would look dangling.
                clear_dangling: edit_refs && self.workspace_watch_restored,
            },
        );
        if clear_dangling {
            crate::variable::panel::clear_dangling_vars(
                &mut self.inspector,
                &mut self.viewport.tree,
                &mut self.viewport.selection,
            );
            crate::variable::panel::clear_var_picker(ctx);
            ctx.request_repaint();
        }
    }

    /// Wave controls, CSV export and Wave Layout.
    fn show_data_side_panel(&mut self, ui: &mut egui::Ui) {
        theme::pretick_panel_animation(ui, "data_panel", self.ui.show_wave_panel);
        let collapse_guard = theme::SidePanelCollapseGuard::begin(
            ui,
            "data_panel",
            theme::SidePanelEdge::Left,
            self.ui.show_wave_panel,
        );
        let mut show_wave = self.ui.show_wave_panel;
        egui::Panel::left("data_panel")
            .resizable(true)
            .default_size(DATA_PANEL_DEFAULT_WIDTH)
            .min_size(DATA_PANEL_MIN_WIDTH)
            .show_separator_line(false)
            .frame(theme::side_panel_frame())
            .show_collapsible(ui, &mut show_wave, |ui| self.data_panel(ui));
        collapse_guard.finish(&mut show_wave, DATA_PANEL_MIN_WIDTH * 0.5);
        self.ui.show_wave_panel = show_wave;
    }

    fn data_panel(&mut self, ui: &mut egui::Ui) {
        let project_policy = self.project_policy();
        let record_limit = self.current_scope_record_limit();
        if let Some(action) = crate::wave::panel::show_wave_section(
            ui,
            &mut self.wave,
            self.hardware.connected,
            self.hardware.info.as_ref().map(|info| info.tick_hz),
            &self.viewport.tree.tiles,
            &self.inspector,
            record_limit,
            crate::wave::panel::WavePermissions {
                can_start: project_policy.wave_start,
                can_edit_variable_refs: project_policy.edit_variable_refs,
            },
        ) {
            use crate::wave::panel::WaveAction;
            match action {
                WaveAction::ArmCapture => {
                    self.start_acquisition(ScopeMode::CaptureArmed);
                }
                WaveAction::Stop => self.stop_acquisition(),
                WaveAction::Restart(mode) => self.restart_acquisition(mode),
            }
        }

        let has_csv_data = if self.csv.only_dataframes {
            self.has_dataframe_csv_data()
        } else {
            !self.plot_data.series.is_empty()
        };
        let csv_preview = if self.csv.ultra_fast {
            let lookup = |name: &str| self.var_lookup(name);
            Some(
                crate::app::actions::csv_export::evaluate_template(
                    &self.csv.filename_template,
                    &lookup,
                )
                .unwrap_or_else(|error| format!("<{error}>")),
            )
        } else {
            None
        };
        if let Some(action) = crate::wave::panel::show_csv_export(
            ui,
            &mut self.csv,
            has_csv_data,
            csv_preview.as_deref(),
            &mut self.viewport.drop_action,
        ) {
            use crate::wave::panel::CsvAction;
            match action {
                CsvAction::QuickSnapshot => self.quick_snapshot(ui.ctx()),
                CsvAction::SaveWithDialog => self.save_csv_with_dialog(ui.ctx()),
            }
        }

        let (add_pane, feedback) = {
            let mut vp = ViewportPanelState {
                tree: &mut self.viewport.tree,
                blueprint_order: &mut self.viewport.blueprint_order,
                selection: &mut self.viewport.selection,
                hovered_tile: &mut self.viewport.hovered_tile,
                hovered_blueprint_var: &mut self.viewport.hovered_blueprint_var,
                hovered_plot_var: &mut self.viewport.hovered_plot_var,
                drop_hover_panel: &mut self.viewport.drop_hover_panel,
                drop_action: &mut self.viewport.drop_action,
                pending_clear_dataframe: &mut self.ui.pending_clear_dataframe,
                text_import_request: &mut self.ui.text_import_request,
            };
            crate::wave::viewer_panel::show_blueprint(
                ui,
                &mut vp,
                &self.inspector,
                crate::wave::scope_channel_limit(self.hardware.info.as_ref()),
                project_policy.edit_variable_refs,
            )
        };
        if let Some(feedback) = feedback {
            self.log.push(LogLevel::Warn, feedback.message());
        }
        if let Some(kind) = add_pane {
            self.add_pane(kind);
        }
    }

    fn show_selection_side_panel(&mut self, ui: &mut egui::Ui) {
        theme::pretick_panel_animation(ui, "selection_panel", self.ui.show_selection_panel);
        let collapse_guard = theme::SidePanelCollapseGuard::begin(
            ui,
            "selection_panel",
            theme::SidePanelEdge::Right,
            self.ui.show_selection_panel,
        );
        let mut show_selection = self.ui.show_selection_panel;
        egui::Panel::right("selection_panel")
            .resizable(true)
            .default_size(SELECTION_PANEL_MIN_WIDTH)
            .min_size(SELECTION_PANEL_MIN_WIDTH)
            .show_separator_line(false)
            .frame(theme::side_panel_frame())
            .show_collapsible(ui, &mut show_selection, |ui| {
                let can_edit_variable_refs = self.project_policy().edit_variable_refs;
                let mut vp = ViewportPanelState {
                    tree: &mut self.viewport.tree,
                    blueprint_order: &mut self.viewport.blueprint_order,
                    selection: &mut self.viewport.selection,
                    hovered_tile: &mut self.viewport.hovered_tile,
                    hovered_blueprint_var: &mut self.viewport.hovered_blueprint_var,
                    hovered_plot_var: &mut self.viewport.hovered_plot_var,
                    drop_hover_panel: &mut self.viewport.drop_hover_panel,
                    drop_action: &mut self.viewport.drop_action,
                    pending_clear_dataframe: &mut self.ui.pending_clear_dataframe,
                    text_import_request: &mut self.ui.text_import_request,
                };
                crate::wave::viewer_panel::show_selection_panel(
                    ui,
                    &mut vp,
                    &self.inspector,
                    can_edit_variable_refs,
                );
            });
        collapse_guard.finish(&mut show_selection, SELECTION_PANEL_MIN_WIDTH * 0.5);
        self.ui.show_selection_panel = show_selection;
    }
}

/// The floating Variable List. Returns its rect while shown, and whether
/// "Clear Dangling Variables" was clicked.
fn variable_list_window(
    ctx: &egui::Context,
    open: &mut bool,
    inspector: &InspectorState,
    dangling: &[String],
    source_filter: &mut String,
    permissions: VariableListPermissions,
) -> (Option<egui::Rect>, bool) {
    let default_size = egui::vec2(500.0, 440.0);
    let screen = ctx.content_rect();
    let mut clear_dangling = false;
    let rect = egui::Window::new("Variable List")
        .open(open)
        .default_pos(screen.center() - default_size * 0.5)
        .default_size(default_size)
        .min_size([220.0, 140.0])
        .show(ctx, |ui| {
            clear_dangling = crate::variable::panel::show_all_variables(
                ui,
                inspector,
                dangling,
                source_filter,
                permissions,
            );
        })
        .map(|shown| shown.response.rect);
    (rect, clear_dangling)
}

impl ScopeApp {
    pub(in crate::app) fn next_pane_number(
        tiles: &egui_tiles::Tiles<crate::wave::pane::ViewPane>,
        kind: PaneKind,
    ) -> u32 {
        let prefix = kind.label();
        let mut used = Vec::new();
        for id in tiles.tile_ids() {
            if let Some(egui_tiles::Tile::Pane(pane)) = tiles.get(id)
                && pane.kind == kind
                && let Some(suffix) = pane.name.strip_prefix(prefix)
                && let Ok(number) = suffix.trim().parse::<u32>()
            {
                used.push(number);
            }
        }
        let mut number = 1;
        while used.contains(&number) {
            number += 1;
        }
        number
    }
}

#[cfg(test)]
pub(in crate::app) mod test_support {
    use std::thread;

    use super::state::{PROJECT_MANAGER_SPLIT_DEFAULT, UNTITLED_PROJECT, UnresolvedRefs};
    use super::*;
    use crate::source::{
        CAP_CAPTURE_FORCE, CAP_NATIVE_BLOCK, CAP_PRE_TRIGGER, CAP_SCOPE_CAPTURE, DeviceInfo,
        MCU_MODEL_F28379D, SourceCommand, SourceEvent, VarDescriptor, VarRef, VarType,
    };
    use crate::wave::AcquisitionSettings;

    pub struct TestHarness {
        pub app: ScopeApp,
        pub commands: mpsc::Receiver<SourceCommand>,
        pub events: mpsc::Sender<SourceEvent>,
    }

    pub fn descriptor(name: &str) -> VarDescriptor {
        VarDescriptor {
            name: name.to_owned(),
            var: VarRef {
                addr: 0x1000,
                ty: VarType::F32,
            },
            kind: 0x0002,
            prescaler: 1,
        }
    }

    fn device_info() -> DeviceInfo {
        DeviceInfo {
            protocol_version: 11,
            contract_version: 20,
            build_hash: 0x1234_5678,
            descriptor_count: 1,
            firmware_name: "viewer2000-test".to_owned(),
            tick_hz: 20_000,
            capabilities: CAP_CAL
                | CAP_SCOPE_CAPTURE
                | CAP_PRE_TRIGGER
                | CAP_NATIVE_BLOCK
                | CAP_CAPTURE_FORCE,
            project_name: UNTITLED_PROJECT.to_owned(),
            build_time_utc: 0,
            mcu_model: MCU_MODEL_F28379D,
            scope_max_ch: 32,
            scope_block_ticks: 7,
            scope_ring_words: 0xF838,
        }
    }

    /// An app connected to a Viewer2000 device that never answers by itself.
    pub fn test_harness(trigger_source: Option<&str>) -> TestHarness {
        let (command_tx, commands) = mpsc::channel();
        let (events, event_rx) = mpsc::channel();
        let source = SourceHandle::new(command_tx, event_rx, thread::spawn(|| {}));
        let mut inspector = InspectorState::default();
        inspector.set_descriptors(vec![descriptor("signal")]);

        let mut viewport = crate::app::state::ViewportState::new();
        let tile_ids: Vec<_> = viewport.tree.tiles.tile_ids().collect();
        for tile_id in tile_ids {
            let Some(egui_tiles::Tile::Pane(pane)) = viewport.tree.tiles.get_mut(tile_id) else {
                continue;
            };
            if pane.kind == PaneKind::TimeSeries {
                pane.add_series("signal".to_owned(), egui::Color32::WHITE);
                break;
            }
        }

        let settings = AcquisitionSettings {
            trigger_source: trigger_source.map(str::to_owned),
            ..AcquisitionSettings::default()
        };
        let now = Instant::now();
        let app = ScopeApp {
            hardware: crate::app::state::HardwareState {
                connected: true,
                info: Some(device_info()),
                ..crate::app::state::HardwareState::default()
            },
            calibration: CalibrationState::new(),
            source,
            inspector,
            viewport,
            wave: WaveState {
                settings: settings.clone(),
                settings_snapshot: settings,
                ..WaveState::default()
            },
            plot_data: PlotData::new(PLOT_MAX_POINTS),
            csv: CsvState::default(),
            log: Default::default(),
            ui: UiState::default(),
            system_header_gpu_ready: false,
            config: AppConfig::default(),
            workspace: WorkspaceState::default(),
            project: ProjectContext {
                registry: Default::default(),
                active_name: None,
                local: None,
                unresolved: UnresolvedRefs::default(),
                show_missing: false,
                show_migration: false,
                show_project_manager: false,
                project_search: String::new(),
                project_manager_split: PROJECT_MANAGER_SPLIT_DEFAULT,
            },
            project_scan: None,
            project_metadata_scan: None,
            local_report_path: None,
            project_candidates: Vec::new(),
            project_index_target: None,
            pending_rebind: None,
            pending_delete_project: None,
            update_check: UpdateCheckState::default(),
            update_check_rx: None,
            watch_reads: WatchReads::default(),
            next_dc_voltage_read: now,
            next_metadata_refresh: now,
            workspace_watch_restored: false,
            descriptor_catalog_ready: true,
            workspace_autosave: WorkspaceAutosaveState::new(),
            sequencer: Default::default(),
            python: crate::python::env::PythonRuntime::new(
                std::env::temp_dir().join("scope2000_test_python_env"),
                std::sync::Arc::new(|| {}),
            ),
        };

        TestHarness {
            app,
            commands,
            events,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variable_list_opens_centered() {
        let ctx = egui::Context::default();
        theme::setup_fonts_and_icons(&ctx);
        theme::apply_theme(&ctx);
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1280.0, 800.0));
        let inspector = InspectorState::default();
        let mut open = true;
        let mut filter = String::new();
        let mut rect = None;

        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                rect = variable_list_window(
                    ui.ctx(),
                    &mut open,
                    &inspector,
                    &[],
                    &mut filter,
                    VariableListPermissions {
                        edit_refs: true,
                        clear_dangling: true,
                    },
                )
                .0;
            });
            out.textures_delta.clear();
        }

        let rect = rect.expect("Variable List window rect");
        assert!(
            (rect.width() - 500.0).abs() <= 2.0,
            "expected Variable List default width ~500.0, got {}",
            rect.width()
        );
        let delta = rect.center() - screen.center();
        assert!(
            delta.x.abs() <= 1.0 && delta.y.abs() <= 1.0,
            "expected centered near {:?}, got rect {:?} (center {:?})",
            screen.center(),
            rect,
            rect.center()
        );
    }

    #[test]
    fn system_panel_is_fixed_and_left_toggle_collapses_wave_panel() {
        let mut app = test_support::test_harness(None).app;

        let ctx = egui::Context::default();
        theme::setup_fonts_and_icons(&ctx);
        theme::apply_theme(&ctx);
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1600.0, 900.0));
        let mut time = 0.0;

        let mut run_frame = |app: &mut ScopeApp, dt: f64, events: Vec<egui::Event>| {
            time += dt;
            let input = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut system_panel_id = None;
            let mut data_panel_id = None;
            let mut out = ctx.run_ui(input, |ui| {
                system_panel_id = Some(theme::panel_id(ui, "system_panel"));
                data_panel_id = Some(theme::panel_id(ui, "data_panel"));
                app.render_ui(ui);
            });
            out.textures_delta.clear();
            (out, system_panel_id.unwrap(), data_panel_id.unwrap())
        };

        // Initial settled frames: Project panel is 300px wide, Wave panel is expanded.
        let (mut out, mut project_id, mut data_id) = run_frame(&mut app, 0.5, vec![]);
        for _ in 0..3 {
            let res = run_frame(&mut app, 0.5, vec![]);
            out = res.0;
            project_id = res.1;
            data_id = res.2;
        }

        let project_state = egui::containers::panel::PanelState::load(&ctx, project_id)
            .expect("project_panel state");
        assert!(
            (project_state.outer_rect.width() - 300.0).abs() <= 0.5,
            "expected project_panel width 300.0, got {}",
            project_state.outer_rect.width()
        );
        let data_state =
            egui::containers::panel::PanelState::load(&ctx, data_id).expect("data_panel state");
        assert!(
            data_state.outer_rect.width() >= 250.0,
            "expected expanded data_panel width >= 250, got {}",
            data_state.outer_rect.width()
        );
        assert!(app.ui.show_wave_panel);

        // Locate the leftmost dock toggle button ("\u{F10AA}") in the top-right menu bar.
        let toggle_center = out
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) if text.galley.text() == "\u{F10AA}" => {
                    Some(clipped.shape.visual_bounding_rect().center())
                }
                _ => None,
            })
            .next()
            .expect("Wave panel dock toggle glyph in menu bar");

        // Click the toggle button with short frame steps so we exercise mid-slide frames.
        let _ = run_frame(
            &mut app,
            0.01,
            vec![
                egui::Event::PointerMoved(toggle_center),
                egui::Event::PointerButton {
                    pos: toggle_center,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        let _ = run_frame(
            &mut app,
            0.01,
            vec![
                egui::Event::PointerMoved(toggle_center),
                egui::Event::PointerButton {
                    pos: toggle_center,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );

        assert!(
            !app.ui.show_wave_panel,
            "clicking left dock toggle should hide Wave panel"
        );

        // Step through the collapse animation: Wave section headers must never
        // have a clip rect extending over the Project panel (x < 300).
        let wave_headers = ["Wave", "CSV Export", "Wave Layout"];
        let mut saw_mid_slide = false;
        for _ in 0..8 {
            let (frame_out, _, _) = run_frame(&mut app, 0.01, vec![]);
            for clipped in &frame_out.shapes {
                if let egui::Shape::Text(text) = &clipped.shape
                    && wave_headers.contains(&text.galley.text())
                {
                    if clipped.shape.visual_bounding_rect().min.x < 300.0 {
                        saw_mid_slide = true;
                    }
                    assert!(
                        clipped.clip_rect.min.x >= 299.5,
                        "section header {:?} leaked into project_panel: clip_rect={:?}, text_rect={:?}",
                        text.galley.text(),
                        clipped.clip_rect,
                        clipped.shape.visual_bounding_rect(),
                    );
                }
            }
        }
        assert!(
            saw_mid_slide,
            "test should exercise at least one mid-slide animation frame"
        );

        // Advance past the collapse animation and verify Project stays 300px while Wave text is gone.
        let mut collapsed_out = None;
        for _ in 0..4 {
            let (frame_out, _, _) = run_frame(&mut app, 0.5, vec![]);
            collapsed_out = Some(frame_out);
        }
        let collapsed_out = collapsed_out.unwrap();

        let project_state_after = egui::containers::panel::PanelState::load(&ctx, project_id)
            .expect("project_panel state after toggle");
        assert!(
            (project_state_after.outer_rect.width() - 300.0).abs() <= 0.5,
            "project_panel should stay fixed at 300.0, got {}",
            project_state_after.outer_rect.width()
        );
        let has_wave_header = collapsed_out.shapes.iter().any(|clipped| {
            matches!(&clipped.shape, egui::Shape::Text(text) if text.galley.text() == "Wave")
        });
        assert!(
            !has_wave_header,
            "Wave panel contents should be hidden after collapsing"
        );
        let has_controller_header = collapsed_out.shapes.iter().any(|clipped| {
            matches!(&clipped.shape, egui::Shape::Text(text) if text.galley.text() == "Variable Controller")
        });
        assert!(
            has_controller_header,
            "System panel should remain visible after collapsing Wave panel"
        );
    }

    #[test]
    fn side_panel_drag_to_collapse_requires_half_min_width_and_uses_slower_animation() {
        let mut app = test_support::test_harness(None).app;

        let ctx = egui::Context::default();
        theme::setup_fonts_and_icons(&ctx);
        theme::apply_theme(&ctx);
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1600.0, 900.0));
        let mut time = 0.0;

        let mut run_frame = |app: &mut ScopeApp, dt: f64, events: Vec<egui::Event>| {
            time += dt;
            let input = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut data_panel_id = None;
            let mut selection_panel_id = None;
            let mut out = ctx.run_ui(input, |ui| {
                data_panel_id = Some(theme::panel_id(ui, "data_panel"));
                selection_panel_id = Some(theme::panel_id(ui, "selection_panel"));
                app.render_ui(ui);
            });
            out.textures_delta.clear();
            (out, data_panel_id.unwrap(), selection_panel_id.unwrap())
        };

        let (_, mut data_id, mut selection_id) = run_frame(&mut app, 0.5, vec![]);
        for _ in 0..3 {
            let res = run_frame(&mut app, 0.5, vec![]);
            data_id = res.1;
            selection_id = res.2;
        }

        type Frame<'a> = &'a mut dyn FnMut(
            &mut ScopeApp,
            f64,
            Vec<egui::Event>,
        ) -> (egui::FullOutput, egui::Id, egui::Id);
        let drag_edge = |app: &mut ScopeApp, run: Frame<'_>, start: egui::Pos2, end: egui::Pos2| {
            let _ = run(app, 0.016, vec![egui::Event::PointerMoved(start)]);
            let _ = run(
                app,
                0.016,
                vec![
                    egui::Event::PointerMoved(start),
                    egui::Event::PointerButton {
                        pos: start,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
            for _ in 0..3 {
                let _ = run(app, 0.016, vec![egui::Event::PointerMoved(end)]);
            }
            let _ = run(
                app,
                0.016,
                vec![
                    egui::Event::PointerMoved(end),
                    egui::Event::PointerButton {
                        pos: end,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
            // Extra idle frames to catch any 1-frame-delayed collapse after release.
            for _ in 0..3 {
                let _ = run(app, 0.016, vec![]);
            }
        };

        // 1. Wave (left) panel: fixed edge x=300, min_width=250 -> threshold=125 (x=425).
        let data_rect = egui::containers::panel::PanelState::load(&ctx, data_id)
            .unwrap()
            .outer_rect;
        let data_edge = egui::pos2(data_rect.right() - 2.0, 400.0);
        // Dragging to raw width 160 (x=460, past min_width 250 but above 125) must NOT collapse.
        drag_edge(
            &mut app,
            &mut run_frame,
            data_edge,
            egui::pos2(460.0, 400.0),
        );
        assert!(
            app.ui.show_wave_panel,
            "Wave panel should stay open when dragged to width 160 (>= 125)"
        );

        // Dragging past half (raw width 110, x=410 < 425) MUST collapse.
        let data_rect = egui::containers::panel::PanelState::load(&ctx, data_id)
            .unwrap()
            .outer_rect;
        let data_edge = egui::pos2(data_rect.right() - 2.0, 400.0);
        drag_edge(
            &mut app,
            &mut run_frame,
            data_edge,
            egui::pos2(410.0, 400.0),
        );
        assert!(
            !app.ui.show_wave_panel,
            "Wave panel should collapse when dragged to width 110 (< 125)"
        );

        // 2. Selection (right) panel: fixed edge x=1600, min_width=250 -> threshold=125 (x=1475).
        let sel_rect = egui::containers::panel::PanelState::load(&ctx, selection_id)
            .unwrap()
            .outer_rect;
        let sel_edge = egui::pos2(sel_rect.left() + 2.0, 400.0);
        // Dragging to raw width 160 (x=1440) must NOT collapse.
        drag_edge(
            &mut app,
            &mut run_frame,
            sel_edge,
            egui::pos2(1440.0, 400.0),
        );
        assert!(
            app.ui.show_selection_panel,
            "Selection panel should stay open when dragged to width 160 (>= 125)"
        );

        // Dragging past half (raw width 110, x=1490 > 1475) MUST collapse.
        let sel_rect = egui::containers::panel::PanelState::load(&ctx, selection_id)
            .unwrap()
            .outer_rect;
        let sel_edge = egui::pos2(sel_rect.left() + 2.0, 400.0);
        drag_edge(
            &mut app,
            &mut run_frame,
            sel_edge,
            egui::pos2(1490.0, 400.0),
        );
        assert!(
            !app.ui.show_selection_panel,
            "Selection panel should collapse when dragged to width 110 (< 125)"
        );

        // 3. Verify 1.5x animation duration (0.075s): still animating at 0.055s, done past 0.075s.
        assert!((theme::PANEL_ANIMATION_TIME - 0.075).abs() < 1e-6);
        for _ in 0..4 {
            let _ = run_frame(&mut app, 0.5, vec![]);
        }
        app.ui.show_wave_panel = true;
        // First frame seeds transition; advance 0.055s in small steps (< 0.075s).
        let _ = run_frame(&mut app, 0.005, vec![]);
        let _ = run_frame(&mut app, 0.025, vec![]);
        let _ = run_frame(&mut app, 0.025, vec![]);
        let mid_anim = ctx.animate_bool_with_time(
            data_id.with("animation"),
            true,
            theme::PANEL_ANIMATION_TIME,
        );
        assert!(
            mid_anim > 0.0 && mid_anim < 1.0,
            "expected animation still in progress at 0.055s (duration 0.075s), got {mid_anim}"
        );
    }
}
