use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use crate::app::ScopeApp;
use crate::app::state::{
    CALIBRATION_READ_NAMES, CALIBRATION_READ_PERIOD, CALIBRATION_STATUS_READ_NAMES,
    CALIBRATION_STATUS_READ_PERIOD, CalibrationGate, CalibrationGateInput, CalibrationSnapshot,
    DcVoltageSnapshot, VoltageProtectConfig, calibration_gate,
};
use crate::console::LogLevel;
use crate::source::{
    CAL_READ_MAX, CAL_WRITE_MAX, CAP_CAL, CAP_CAPTURE_FORCE, CAP_CT_ZERO_CAL, CAP_NATIVE_BLOCK,
    CAP_PRE_TRIGGER, CAP_SCOPE_CAPTURE, CAP_SCOPE_STREAM, CAP_SYSTEM_CMD, CalibrationCommand,
    CatalogCommand, DAQ_FLAG_TRIGGER_DISABLED, NO_CAPTURE_ACK, ParamWrite, ReadTarget, ScopeConfig,
    ScopeMode, SourceCommand, SystemCommand, TriggerEdge, ValueRead, VarDescriptor,
};
use crate::variable::{InspectorView, ViewSchedule};
use crate::wave::pane::PaneKind;
use crate::wave::{max_record_points_for_binding, scope_channel_limit};

/// Refresh interval of everything that is not a Dataframe row.
const DEFAULT_READ_INTERVAL_MS: u64 = 1000;
/// A periodic read unanswered for this long no longer holds back the next one.
const WATCH_READ_TIMEOUT: Duration = Duration::from_secs(2);

/// One periodic read: the variables of every view that shares an interval.
#[derive(Debug, Default, PartialEq, Eq)]
struct PeriodicRead {
    vars: BTreeSet<usize>,
    views: Vec<InspectorView>,
}

/// Group the schedules into one periodic read per interval.
///
/// A variable shown by views with different intervals is part of each of their
/// reads. Reading it only at the fastest one would make the slower views
/// follow that pace as well.
fn periodic_reads(
    schedules: &[ViewSchedule],
    template_vars: &[usize],
) -> BTreeMap<u64, PeriodicRead> {
    let mut reads: BTreeMap<u64, PeriodicRead> = BTreeMap::new();
    for schedule in schedules {
        if let Some(interval_ms) = schedule.interval_ms
            && !schedule.vars.is_empty()
        {
            let read = reads.entry(interval_ms).or_default();
            read.views.push(schedule.view);
            read.vars.extend(&schedule.vars);
        }
    }
    // Filename variables have no view. They only need a value that is at most
    // a second old, so any read that is fast enough covers them.
    for &index in template_vars {
        let covered = reads
            .range(..=DEFAULT_READ_INTERVAL_MS)
            .any(|(_, read)| read.vars.contains(&index));
        if !covered {
            let read = reads.entry(DEFAULT_READ_INTERVAL_MS).or_default();
            read.vars.insert(index);
        }
    }
    reads
}

/// Whether a table has to be read without waiting for its interval: it is new,
/// gained variables or was just switched to auto-refresh.
fn needs_read_now(old: Option<&ViewSchedule>, new: &ViewSchedule) -> bool {
    old.is_none_or(|old| {
        new.vars.iter().any(|index| !old.vars.contains(index))
            || (old.interval_ms.is_none() && new.interval_ms.is_some())
    })
}

/// When the watched values are read next.
#[derive(Default)]
pub(in crate::app) struct WatchReads {
    /// An explicit refresh of everything watched is wanted.
    all_requested: bool,
    /// The Dataframes whose refresh button was clicked.
    requested: Vec<InspectorView>,
    /// The tables as of the last poll, to notice edits to them.
    schedules: Vec<ViewSchedule>,
    /// Next read per polling interval.
    due: BTreeMap<u64, Instant>,
    /// Requests the device has not answered yet. The transport serves one
    /// command at a time, so a link slower than the shortest interval skips
    /// refreshes instead of queueing them up.
    in_flight: Vec<(Vec<usize>, Instant)>,
}

impl ScopeApp {
    pub(in crate::app) fn send(&self, command: SourceCommand) {
        let _ = self.source.commands.send(command);
    }

    pub(in crate::app) fn send_catalog(&self, command: CatalogCommand) {
        let Some(info) = &self.hardware.info else {
            return;
        };
        self.send(SourceCommand::Catalog {
            build_hash: info.build_hash,
            command,
        });
    }

    pub(in crate::app) fn send_system_command(&mut self, command: SystemCommand) {
        if self.hardware.pending_system_command.is_some() {
            self.log.push(
                LogLevel::Warn,
                "A system command is already pending".to_owned(),
            );
            return;
        }
        if !self.hardware.connected {
            self.log.push(LogLevel::Warn, "Not connected".to_owned());
            return;
        }
        if !self.has_capability(CAP_SYSTEM_CMD) {
            self.log.push(
                LogLevel::Warn,
                "SYSTEM_CMD capability is not available".to_owned(),
            );
            return;
        }
        self.hardware.begin_system_command(command, Instant::now());
        self.send(SourceCommand::SystemCommand(command));
    }

    pub(in crate::app) fn current_sensor_calibration_gate(&self) -> CalibrationGate {
        calibration_gate(CalibrationGateInput {
            connected: self.hardware.connected,
            catalog_ready: self.descriptor_catalog_ready,
            has_cal: self.has_capability(CAP_CAL),
            has_ct_zero_cal: self.has_capability(CAP_CT_ZERO_CAL),
            can_write_calibration: self.project_policy().calibration_write,
            system_state: self
                .hardware
                .status
                .as_ref()
                .map(|status| status.system_state),
            system_command_pending: self.hardware.pending_system_command.is_some(),
            calibration_command_pending: self.calibration.pending.is_some(),
            measurement_done_ok: self.calibration_measurement_done_ok(),
        })
    }

    pub(in crate::app) fn send_calibration_command(&mut self, command: CalibrationCommand) {
        let gate = self.current_sensor_calibration_gate();
        let allowed = match command {
            CalibrationCommand::MeasureZero => gate.can_measure,
            CalibrationCommand::CommitToFlash => gate.can_commit,
        };
        if !allowed {
            let reason = gate
                .reason
                .unwrap_or("No passing measurement available to commit");
            self.log.push(LogLevel::Warn, reason.to_owned());
            return;
        }
        self.calibration.begin(command);
        self.send(SourceCommand::CalibrationCommand(command));
        self.log.push(
            LogLevel::Info,
            format!("Calibration command {} sent", command.label()),
        );
    }

    pub(in crate::app) fn connect(&mut self) {
        let Some(endpoint) = self.hardware.endpoint() else {
            self.log
                .push(LogLevel::Warn, "Select a serial port first".to_owned());
            return;
        };
        self.hardware.connecting = true;
        self.workspace = self.snapshot_workspace();
        self.workspace_watch_restored = false;
        self.descriptor_catalog_ready = false;
        self.hardware.info = None;
        self.hardware.status = None;
        self.hardware.performance.clear();
        self.hardware.clear_system_command_state();
        self.next_dc_voltage_read = Instant::now();
        self.send(SourceCommand::Connect(endpoint));
    }

    pub(in crate::app) fn disconnect_or_warn(&mut self) {
        if self.hardware.is_running() {
            self.ui.stop_warning_action = Some("Disconnect");
        } else {
            self.send(SourceCommand::Disconnect);
        }
    }

    /// Refresh everything watched on the next poll.
    pub(in crate::app) fn request_watch_read(&mut self) {
        self.watch_reads.all_requested = true;
    }

    /// Refresh one Dataframe on the next poll.
    pub(in crate::app) fn request_dataframe_read(&mut self, tile_id: egui_tiles::TileId) {
        self.watch_reads
            .requested
            .push(InspectorView::Dataframe(tile_id));
    }

    /// What every table shows and how often it refreshes.
    fn view_schedules(&self) -> Vec<ViewSchedule> {
        let mut schedules: Vec<ViewSchedule> = self
            .viewport
            .tree
            .tiles
            .iter()
            .filter_map(|(&tile_id, tile)| match tile {
                egui_tiles::Tile::Pane(pane) if pane.kind == PaneKind::Dataframe => {
                    let props = &pane.properties.dataframe;
                    Some(ViewSchedule {
                        view: InspectorView::Dataframe(tile_id),
                        interval_ms: props.auto_refresh.then(|| props.refresh_interval_ms()),
                        vars: pane
                            .series
                            .iter()
                            .filter_map(|series| self.inspector.index_by_name(&series.var_name))
                            .collect(),
                    })
                }
                _ => None,
            })
            .collect();
        // The tile map has no stable order.
        schedules.sort_by_key(|schedule| match schedule.view {
            InspectorView::Controller => 0,
            InspectorView::Dataframe(tile_id) => tile_id.0,
        });
        schedules.push(ViewSchedule {
            view: InspectorView::Controller,
            interval_ms: Some(DEFAULT_READ_INTERVAL_MS),
            vars: self
                .inspector
                .watch_vars
                .iter()
                .filter_map(|watch| watch.descriptor_index)
                .collect(),
        });
        for schedule in &mut schedules {
            schedule.vars.sort_unstable();
            schedule.vars.dedup();
        }
        schedules
    }

    /// Send the value reads that are due. Returns how long until the next
    /// periodic one, so an idle UI wakes up for it.
    ///
    /// The Variable Controller and the filename variables refresh every second,
    /// each Dataframe at its own interval while its auto-refresh is on. Reads
    /// due at the same time go out together; a variable then still only
    /// changes in the tables that were due.
    pub(in crate::app) fn poll_watch_reads(&mut self) -> Option<Duration> {
        if !self.hardware.connected || !self.has_capability(CAP_CAL) {
            self.watch_reads.in_flight.clear();
            return None;
        }
        let now = Instant::now();
        self.watch_reads
            .in_flight
            .retain(|(_, sent)| now.duration_since(*sent) < WATCH_READ_TIMEOUT);

        let schedules = self.view_schedules();
        self.inspector.set_views(&schedules);
        let template_vars = self.csv_template_var_indexes();
        let periodic = periodic_reads(&schedules, &template_vars);

        let all = std::mem::take(&mut self.watch_reads.all_requested);
        let requested = std::mem::take(&mut self.watch_reads.requested);
        let previous = &self.watch_reads.schedules;
        let mut indexes: BTreeSet<usize> = BTreeSet::new();
        let mut views = Vec::new();
        for schedule in &schedules {
            let old = previous.iter().find(|old| old.view == schedule.view);
            if all || requested.contains(&schedule.view) || needs_read_now(old, schedule) {
                indexes.extend(&schedule.vars);
                views.push(schedule.view);
            }
        }
        if all {
            indexes.extend(&template_vars);
        }
        self.watch_reads.schedules = schedules;

        let can_poll = self.watch_reads.in_flight.is_empty();
        let due = &mut self.watch_reads.due;
        due.retain(|interval_ms, _| periodic.contains_key(interval_ms));
        for (&interval_ms, read) in &periodic {
            let interval = Duration::from_millis(interval_ms);
            let next = due.entry(interval_ms).or_insert(now + interval);
            if all || can_poll && now >= *next {
                indexes.extend(&read.vars);
                views.extend(&read.views);
                *next = now + interval;
            }
        }
        let next_due = due.values().min().copied();

        let target = if all {
            ReadTarget::AllViews
        } else {
            ReadTarget::Views(views)
        };
        let indexes: Vec<usize> = indexes.into_iter().collect();
        for reads in self.inspector.read_batches(&indexes) {
            let batch = reads.iter().map(|read| read.descriptor_index).collect();
            self.watch_reads.in_flight.push((batch, now));
            self.send_catalog(CatalogCommand::ReadValues {
                reads,
                target: target.clone(),
            });
        }
        next_due.map(|due| due.saturating_duration_since(now))
    }

    /// A `Values` response arrived; the read it answers is no longer pending.
    pub(in crate::app) fn watch_read_answered(&mut self, indexes: &[usize]) {
        if let Some(position) = self
            .watch_reads
            .in_flight
            .iter()
            .position(|(batch, _)| batch == indexes)
        {
            self.watch_reads.in_flight.remove(position);
        }
    }

    /// Why parameters cannot be written right now, if anything.
    pub(in crate::app) fn parameter_write_block(&self) -> Option<&'static str> {
        if !self.hardware.connected {
            Some("Not connected")
        } else if !self.descriptor_catalog_ready {
            Some("The descriptor catalog is not loaded")
        } else if !self.has_capability(CAP_CAL) {
            Some("CAL capability is not available")
        } else if !self.project_policy().calibration_write {
            Some("Writes are blocked by the project safety state")
        } else {
            None
        }
    }

    pub(in crate::app) fn poll_dc_voltage_reads(&mut self) {
        if !self.hardware.connected
            || !self.descriptor_catalog_ready
            || !self.has_capability(CAP_CAL)
        {
            return;
        }
        let now = Instant::now();
        if now < self.next_dc_voltage_read {
            return;
        }

        let reads = self.dc_voltage_reads();
        if !reads.is_empty() {
            self.send_catalog(CatalogCommand::ReadValues {
                reads,
                target: ReadTarget::NO_VIEW,
            });
        }
        self.next_dc_voltage_read = now + super::super::DC_VOLTAGE_READ_PERIOD;
    }

    pub(in crate::app) fn poll_current_sensor_calibration_reads(&mut self) {
        if !self.hardware.connected
            || !self.descriptor_catalog_ready
            || !self.has_capability(CAP_CAL)
            || !self.has_capability(CAP_CT_ZERO_CAL)
        {
            return;
        }
        let now = Instant::now();
        if now < self.calibration.next_read {
            return;
        }

        let names = if self.ui.show_current_sensor_calibration {
            CALIBRATION_READ_NAMES
        } else {
            CALIBRATION_STATUS_READ_NAMES
        };
        let reads: Vec<ValueRead> = names
            .iter()
            .filter_map(|name| {
                let descriptor_index = self.inspector.index_by_name(name)?;
                let descriptor = self.inspector.descriptors.get(descriptor_index)?;
                Some(ValueRead {
                    descriptor_index,
                    var: descriptor.var,
                })
            })
            .collect();
        if !reads.is_empty() {
            self.send_catalog(CatalogCommand::ReadValues {
                reads,
                target: ReadTarget::NO_VIEW,
            });
        }
        let period = if self.ui.show_current_sensor_calibration {
            CALIBRATION_READ_PERIOD
        } else {
            CALIBRATION_STATUS_READ_PERIOD
        };
        self.calibration.next_read = now + period;
    }

    pub(in crate::app) fn current_sensor_calibration_snapshot(&self) -> CalibrationSnapshot {
        CalibrationSnapshot {
            state: self.catalog_value_u16("v2k_cal.state"),
            result: self.catalog_value_u16("v2k_cal.result"),
            applied_source: self.catalog_value_u16("v2k_cal.applied_src"),
            store_valid: self.catalog_value_u16("v2k_cal.store_valid"),
            store_result: self.catalog_value_u16("v2k_cal.store_result"),
            store_sequence: self.catalog_value_u32("v2k_cal.store_seq"),
        }
    }

    pub(in crate::app) fn dc_voltage_snapshot(&self) -> DcVoltageSnapshot {
        DcVoltageSnapshot {
            dc1: self.catalog_value_dc_voltage(1),
            dc2: self.catalog_value_dc_voltage(2),
        }
    }

    pub(in crate::app) fn current_zeroing_start_ready(&self) -> bool {
        if !self.has_capability(CAP_CAL) || !self.has_capability(CAP_CT_ZERO_CAL) {
            return true;
        }
        self.current_sensor_calibration_snapshot().start_ready()
    }

    pub(in crate::app) fn current_zeroing_start_block_reason(&self) -> Option<&'static str> {
        if self.current_zeroing_start_ready() {
            None
        } else {
            Some("Start requires Current Zeroing ready")
        }
    }

    pub(in crate::app) fn voltage_protect_start_block_reason(&self) -> Option<String> {
        self.config
            .voltage_protect
            .start_block_reason(self.dc_voltage_snapshot())
    }

    pub(in crate::app) fn apply_voltage_protect(&mut self, config: VoltageProtectConfig) {
        self.config.voltage_protect = config;
        let message = if config.enabled {
            format!(
                "Voltage Protect enabled: {:.1}–{:.1} V",
                config.min_voltage, config.max_voltage
            )
        } else {
            "Voltage Protect disabled".to_owned()
        };
        self.log.push(LogLevel::Notice, message);
        if let Err(error) = self.config.save() {
            self.log.push(
                LogLevel::Warn,
                format!("Failed to save application settings: {error}"),
            );
        }
    }

    pub(in crate::app) fn write_variables(&mut self, writes: Vec<(usize, f64)>) {
        if !self.project_policy().calibration_write {
            self.log.push(
                LogLevel::Warn,
                "Variable write blocked by project safety state".to_owned(),
            );
            return;
        }
        if !self.hardware.connected || !self.has_capability(CAP_CAL) {
            self.log
                .push(LogLevel::Warn, "CAL capability is not available".to_owned());
            return;
        }
        let read_values: Vec<ValueRead> = writes
            .iter()
            .filter_map(|(index, _)| {
                self.inspector
                    .descriptors
                    .get(*index)
                    .map(|descriptor| ValueRead {
                        descriptor_index: *index,
                        var: descriptor.var,
                    })
            })
            .collect();
        let param_writes: Vec<ParamWrite> = writes
            .iter()
            .filter_map(|(index, value)| self.inspector.param_write_for(*index, *value))
            .collect();
        if param_writes.is_empty() {
            return;
        }
        if param_writes.len() > CAL_WRITE_MAX {
            self.log.push(
                LogLevel::Error,
                format!(
                    "Parameter commit rejected: {} writes exceed the native batch limit of {CAL_WRITE_MAX}",
                    param_writes.len()
                ),
            );
            return;
        }
        self.send_catalog(CatalogCommand::WriteParams(param_writes));
        self.send_catalog(CatalogCommand::CommitParams);
        for reads in read_values.chunks(CAL_READ_MAX) {
            self.send_catalog(CatalogCommand::ReadValues {
                reads: reads.to_vec(),
                target: ReadTarget::AllViews,
            });
        }
    }

    pub(in crate::app) fn start_acquisition(&mut self, mode: ScopeMode) {
        if !self.project_policy().wave_start {
            self.log.push(
                LogLevel::Warn,
                "Wave start blocked by project safety state".to_owned(),
            );
            return;
        }
        if !self.hardware.connected {
            self.log.push(LogLevel::Warn, "Not connected".to_owned());
            return;
        }
        if !self.has_capability(CAP_NATIVE_BLOCK) {
            self.log.push(
                LogLevel::Warn,
                "NATIVE_BLOCK capability is not available".to_owned(),
            );
            return;
        }
        if mode == ScopeMode::Stream && !self.has_capability(CAP_SCOPE_STREAM) {
            self.log.push(
                LogLevel::Warn,
                "SCOPE_STREAM capability is not available".to_owned(),
            );
            return;
        }
        if mode == ScopeMode::CaptureArmed && !self.has_capability(CAP_SCOPE_CAPTURE) {
            self.log.push(
                LogLevel::Warn,
                "SCOPE_CAPTURE capability is not available".to_owned(),
            );
            return;
        }
        if mode == ScopeMode::CaptureArmed && !self.has_capability(CAP_PRE_TRIGGER) {
            self.log.push(
                LogLevel::Warn,
                "Device does not declare PRE_TRIGGER capability".to_owned(),
            );
        }
        if mode == ScopeMode::CaptureArmed
            && self.wave.settings.trigger_source.is_none()
            && !self.has_capability(CAP_CAPTURE_FORCE)
        {
            self.log.push(
                LogLevel::Warn,
                "CAPTURE_FORCE capability is not available".to_owned(),
            );
            return;
        }

        self.wave.settings.clamp();
        let pane_vars = self.collect_time_series_vars();
        let binding = self.resolve_scope_binding(&pane_vars);
        if binding.is_empty() {
            self.log.push(
                LogLevel::Warn,
                "Add scope-capable variables to a Time Series pane first".to_owned(),
            );
            return;
        }
        let channel_limit = scope_channel_limit(self.hardware.info.as_ref());
        if channel_limit != 0 && binding.len() > channel_limit {
            self.log.push(
                LogLevel::Warn,
                format!(
                    "Wave start rejected: {} scope channel(s) exceed the Viewer2000 limit of {channel_limit}",
                    binding.len()
                ),
            );
            return;
        }
        if let Some(trigger_source) = &self.wave.settings.trigger_source
            && !binding
                .iter()
                .any(|descriptor| &descriptor.name == trigger_source)
        {
            self.log.push(
                LogLevel::Warn,
                format!("Trigger source is not in the active scope binding: {trigger_source}"),
            );
            return;
        }
        let settings_snapshot = self.scope_effective_settings(&binding);
        if mode == ScopeMode::CaptureArmed
            && settings_snapshot.record_points != self.wave.settings.record_points
        {
            self.log.push(
                LogLevel::Warn,
                format!(
                    "Wave record fallback: requested {} pts, using {} pts for {} channel(s)",
                    self.wave.settings.record_points,
                    settings_snapshot.record_points,
                    binding.len()
                ),
            );
        }

        let start_config = self.scope_config(mode, &binding);
        self.plot_data.clear();
        self.wave.pending_binding = binding.clone();
        self.wave.settings_snapshot = settings_snapshot;
        self.wave.pane_vars_snapshot = pane_vars;

        self.send_catalog(CatalogCommand::ConfigureScope(ScopeConfig {
            mode: ScopeMode::Off,
            trigger_slot: 0,
            trigger_level: 0.0,
            trigger_hysteresis: 0.0,
            trigger_edge: TriggerEdge::Rise,
            pre_trigger_percent: 0,
            prescaler: self.wave.settings.prescaler,
            record_points: 0,
            ack_capture_id: NO_CAPTURE_ACK,
            flags: 0,
        }));
        self.send_catalog(CatalogCommand::BindChannels {
            channels: binding.iter().map(|descriptor| descriptor.var).collect(),
        });
        self.send_catalog(CatalogCommand::ConfigureScope(start_config));
        self.log.push(
            LogLevel::Info,
            format!(
                "Wave start: {}, {} channel(s)",
                mode_name(mode),
                binding.len()
            ),
        );
    }

    pub(in crate::app) fn stop_acquisition(&mut self) {
        self.send_catalog(CatalogCommand::ConfigureScope(ScopeConfig {
            mode: ScopeMode::Off,
            trigger_slot: 0,
            trigger_level: 0.0,
            trigger_hysteresis: 0.0,
            trigger_edge: TriggerEdge::Rise,
            pre_trigger_percent: 0,
            prescaler: self.wave.settings.prescaler,
            record_points: 0,
            ack_capture_id: NO_CAPTURE_ACK,
            flags: 0,
        }));
        self.wave.active = false;
        self.wave.restart_pending = None;
    }

    pub(in crate::app) fn restart_acquisition(&mut self, mode: ScopeMode) {
        if !self.project_policy().wave_start {
            self.log.push(
                LogLevel::Warn,
                "Wave restart blocked by project safety state".to_owned(),
            );
            return;
        }
        self.stop_acquisition();
        self.wave.restart_pending = Some(mode);
    }

    pub(in crate::app) fn rearm_capture(&mut self, capture_id: u16) {
        if !self.project_policy().wave_start
            || !self.hardware.connected
            || !self.wave.active
            || self.wave.restart_pending.is_some()
            || self.wave.binding.is_empty()
        {
            return;
        }
        self.wave.settings_snapshot = self.scope_effective_settings(&self.wave.binding);
        let mut config = self.scope_config(ScopeMode::CaptureArmed, &self.wave.binding);
        config.ack_capture_id = capture_id;
        self.send_catalog(CatalogCommand::ConfigureScope(config));
        self.log
            .push(LogLevel::Debug, "Capture re-armed".to_owned());
    }

    fn scope_config(&self, mode: ScopeMode, binding: &[VarDescriptor]) -> ScopeConfig {
        let settings = self.scope_effective_settings(binding);
        let trigger_slot = self
            .wave
            .settings
            .trigger_source
            .as_ref()
            .and_then(|name| {
                binding
                    .iter()
                    .position(|descriptor| &descriptor.name == name)
                    .map(|index| index as u16)
            })
            .unwrap_or(0);
        let auto_capture =
            mode == ScopeMode::CaptureArmed && self.wave.settings.trigger_source.is_none();
        ScopeConfig {
            mode,
            trigger_slot,
            trigger_level: settings.trigger_level,
            trigger_hysteresis: settings.trigger_hysteresis,
            trigger_edge: settings.trigger_edge,
            pre_trigger_percent: settings.pre_trigger_percent,
            prescaler: settings.prescaler,
            record_points: if mode == ScopeMode::CaptureArmed {
                settings.record_points
            } else {
                0
            },
            ack_capture_id: NO_CAPTURE_ACK,
            flags: if auto_capture {
                DAQ_FLAG_TRIGGER_DISABLED
            } else {
                0
            },
        }
    }

    fn scope_effective_settings(
        &self,
        binding: &[VarDescriptor],
    ) -> crate::wave::AcquisitionSettings {
        self.wave
            .settings
            .with_record_point_fallback(self.max_record_points_for_scope_binding(binding))
    }

    pub(in crate::app) fn current_scope_record_limit(&self) -> Option<u16> {
        let pane_vars = self.collect_time_series_vars();
        let binding = self.resolve_scope_binding(&pane_vars);
        let channel_limit = scope_channel_limit(self.hardware.info.as_ref());
        if channel_limit != 0 && binding.len() > channel_limit {
            return None;
        }
        self.max_record_points_for_scope_binding(&binding)
    }

    fn collect_time_series_vars(&self) -> Vec<String> {
        crate::wave::collect_time_series_vars(&self.viewport.tree.tiles)
    }

    fn resolve_scope_binding(&self, names: &[String]) -> Vec<VarDescriptor> {
        names
            .iter()
            .filter_map(|name| self.inspector.descriptor_by_name(name))
            .filter(|descriptor| descriptor.is_scope())
            .cloned()
            .collect()
    }

    fn max_record_points_for_scope_binding(&self, binding: &[VarDescriptor]) -> Option<u16> {
        self.hardware
            .info
            .as_ref()
            .and_then(|info| max_record_points_for_binding(binding, info))
    }

    fn calibration_measurement_done_ok(&self) -> bool {
        let state = self
            .inspector
            .value_by_name("v2k_cal.state")
            .map(|value| value as u16);
        let result = self
            .inspector
            .value_by_name("v2k_cal.result")
            .map(|value| value as u16);
        state == Some(2) && result == Some(1)
    }

    fn catalog_value_dc_voltage(&self, channel: u8) -> Option<f64> {
        let index = self.dc_voltage_descriptor_index(channel)?;
        self.inspector
            .measured(index)
            .map(|reading| reading.value)
            .filter(|value| value.is_finite())
    }

    fn dc_voltage_reads(&self) -> Vec<ValueRead> {
        let mut indexes = Vec::new();
        for channel in [1, 2] {
            if let Some(index) = self.dc_voltage_descriptor_index(channel)
                && !indexes.contains(&index)
            {
                indexes.push(index);
            }
        }

        indexes
            .into_iter()
            .filter_map(|descriptor_index| {
                self.inspector
                    .descriptors
                    .get(descriptor_index)
                    .map(|descriptor| ValueRead {
                        descriptor_index,
                        var: descriptor.var,
                    })
            })
            .collect()
    }

    fn dc_voltage_descriptor_index(&self, channel: u8) -> Option<usize> {
        for name in dc_voltage_candidate_names(channel) {
            if let Some(index) = self.inspector.index_by_name(name) {
                return Some(index);
            }
        }

        None
    }

    fn catalog_value_u16(&self, name: &str) -> Option<u16> {
        self.inspector
            .value_by_name(name)
            .filter(|value| value.is_finite() && *value >= 0.0)
            .map(|value| value as u16)
    }

    fn catalog_value_u32(&self, name: &str) -> Option<u32> {
        self.inspector
            .value_by_name(name)
            .filter(|value| value.is_finite() && *value >= 0.0)
            .map(|value| value as u32)
    }
}

fn mode_name(mode: ScopeMode) -> &'static str {
    match mode {
        ScopeMode::Off => "off",
        ScopeMode::Stream => "stream",
        ScopeMode::CaptureArmed => "capture",
        ScopeMode::CapturePost => "capture post",
        ScopeMode::CaptureFrozen => "capture frozen",
        ScopeMode::Unknown(_) => "unknown",
    }
}

const DC1_VOLTAGE_NAMES: &[&str] = &["v2k_adc.voltage.vt1"];

const DC2_VOLTAGE_NAMES: &[&str] = &["v2k_adc.voltage.vt2"];

fn dc_voltage_candidate_names(channel: u8) -> &'static [&'static str] {
    match channel {
        1 => DC1_VOLTAGE_NAMES,
        2 => DC2_VOLTAGE_NAMES,
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use eframe::egui;

    use super::*;
    use crate::app::test_support::{TestHarness, descriptor, test_harness};
    use crate::source::{SourceCommand, SourceEvent};

    fn drain_catalog_commands(commands: &mpsc::Receiver<SourceCommand>) -> Vec<CatalogCommand> {
        commands
            .try_iter()
            .filter_map(|command| match command {
                SourceCommand::Catalog { command, .. } => Some(command),
                SourceCommand::Shutdown => None,
                other => panic!("unexpected command: {other:?}"),
            })
            .collect()
    }

    fn set_time_series_vars(app: &mut ScopeApp, names: &[String]) {
        let mut names = Some(names);
        for (_, tile) in app.viewport.tree.tiles.iter_mut() {
            if let egui_tiles::Tile::Pane(pane) = tile
                && pane.kind == PaneKind::TimeSeries
            {
                pane.series.clear();
                for name in names.take().into_iter().flatten() {
                    pane.add_series(name.clone(), egui::Color32::WHITE);
                }
            }
        }
    }

    #[test]
    fn start_system_requires_current_zeroing_ready() {
        let mut harness = test_harness(None);
        harness.app.hardware.info.as_mut().unwrap().capabilities |=
            CAP_SYSTEM_CMD | CAP_CT_ZERO_CAL;
        harness.app.inspector.set_descriptors(vec![
            descriptor("v2k_cal.state"),
            descriptor("v2k_cal.result"),
            descriptor("v2k_cal.applied_src"),
        ]);
        let set_latest = |app: &mut ScopeApp, values: &[f64]| {
            let values: Vec<_> = values.iter().copied().map(Some).collect();
            app.inspector.set_latest(&values);
        };
        set_latest(&mut harness.app, &[2.0, 1.0, 2.0]);

        assert!(harness.app.current_zeroing_start_ready());
        assert_eq!(harness.app.current_zeroing_start_block_reason(), None);
        harness.app.start_system();
        assert!(matches!(
            harness.commands.try_recv().unwrap(),
            SourceCommand::SystemCommand(SystemCommand::Start)
        ));

        harness.app.hardware.clear_system_command_state();
        set_latest(&mut harness.app, &[2.0, 0.0, 2.0]);
        assert!(!harness.app.current_zeroing_start_ready());
        assert_eq!(
            harness.app.current_zeroing_start_block_reason(),
            Some("Start requires Current Zeroing ready")
        );
        harness.app.start_system();
        assert!(harness.commands.try_recv().is_err());
    }

    #[test]
    fn start_system_requires_dc_voltages_inside_voltage_protect_range() {
        let mut harness = test_harness(None);
        harness.app.hardware.info.as_mut().unwrap().capabilities |= CAP_SYSTEM_CMD;
        harness.app.inspector.set_descriptors(vec![
            descriptor("v2k_adc.voltage.vt1"),
            descriptor("v2k_adc.voltage.vt2"),
        ]);
        harness.app.inspector.set_latest(&[Some(48.0), Some(48.0)]);
        harness.app.config.voltage_protect = VoltageProtectConfig {
            enabled: true,
            min_voltage: 20.0,
            max_voltage: 60.0,
        };

        assert_eq!(harness.app.voltage_protect_start_block_reason(), None);
        harness.app.start_system();
        assert!(matches!(
            harness.commands.try_recv().unwrap(),
            SourceCommand::SystemCommand(SystemCommand::Start)
        ));

        harness.app.hardware.clear_system_command_state();
        harness.app.inspector.set_latest(&[Some(48.0), Some(65.0)]);
        assert!(harness.app.voltage_protect_start_block_reason().is_some());
        harness.app.start_system();
        assert!(harness.commands.try_recv().is_err());

        harness.app.inspector.set_latest(&[Some(48.0), None]);
        assert!(harness.app.voltage_protect_start_block_reason().is_some());
        harness.app.start_system();
        assert!(harness.commands.try_recv().is_err());

        harness.app.config.voltage_protect.enabled = false;
        assert_eq!(harness.app.voltage_protect_start_block_reason(), None);
        harness.app.start_system();
        assert!(matches!(
            harness.commands.try_recv().unwrap(),
            SourceCommand::SystemCommand(SystemCommand::Start)
        ));
    }

    #[test]
    fn dc_voltage_poll_reads_voltage_descriptors_once_per_period() {
        let mut harness = test_harness(None);
        harness.app.inspector.set_descriptors(vec![
            descriptor("signal"),
            descriptor("v2k_adc.voltage.vt1"),
            descriptor("v2k_adc.voltage.vt2"),
        ]);
        harness.app.next_dc_voltage_read = Instant::now() - Duration::from_secs(1);

        harness.app.poll_dc_voltage_reads();
        let commands = drain_catalog_commands(&harness.commands);
        assert_eq!(commands.len(), 1);
        assert!(matches!(
            &commands[0],
            CatalogCommand::ReadValues { reads, target }
                if reads.iter().map(|read| read.descriptor_index).collect::<Vec<_>>() == vec![1, 2]
                    && *target == ReadTarget::NO_VIEW
        ));

        harness.app.poll_dc_voltage_reads();
        assert!(drain_catalog_commands(&harness.commands).is_empty());
    }

    fn table(id: u64) -> InspectorView {
        InspectorView::Dataframe(egui_tiles::TileId::from_u64(id))
    }

    fn schedule(view: InspectorView, interval_ms: Option<u64>, vars: &[usize]) -> ViewSchedule {
        ViewSchedule {
            view,
            interval_ms,
            vars: vars.to_vec(),
        }
    }

    fn periodic(interval_ms: u64, vars: &[usize], views: &[InspectorView]) -> (u64, PeriodicRead) {
        let read = PeriodicRead {
            vars: vars.iter().copied().collect(),
            views: views.to_vec(),
        };
        (interval_ms, read)
    }

    #[test]
    fn views_are_polled_at_their_own_interval_even_when_they_share_variables() {
        let controller = InspectorView::Controller;
        let reads = periodic_reads(
            &[
                schedule(table(1), Some(500), &[10, 11]),
                schedule(table(2), Some(2500), &[10, 20]),
                schedule(table(3), None, &[10, 30]),
                schedule(table(4), Some(1000), &[2, 40]),
                schedule(controller, Some(1000), &[2, 10]),
            ],
            &[],
        );
        assert_eq!(
            reads,
            BTreeMap::from([
                periodic(500, &[10, 11], &[table(1)]),
                periodic(1000, &[2, 10, 40], &[table(4), controller]),
                periodic(2500, &[10, 20], &[table(2)]),
            ])
        );
    }

    #[test]
    fn filename_variables_join_the_1s_read_unless_a_faster_one_has_them() {
        let schedules = [
            schedule(table(1), Some(500), &[10]),
            schedule(table(2), Some(2500), &[20]),
            schedule(table(3), None, &[30]),
        ];
        assert_eq!(
            periodic_reads(&schedules, &[10, 20, 30]),
            BTreeMap::from([
                periodic(500, &[10], &[table(1)]),
                periodic(1000, &[20, 30], &[]),
                periodic(2500, &[20], &[table(2)]),
            ])
        );
    }

    fn read_indexes(commands: &[CatalogCommand]) -> Vec<Vec<usize>> {
        commands
            .iter()
            .map(|command| match command {
                CatalogCommand::ReadValues { reads, .. } => {
                    reads.iter().map(|read| read.descriptor_index).collect()
                }
                other => panic!("unexpected command: {other:?}"),
            })
            .collect()
    }

    fn watch(name: &str, row: usize, descriptor_index: usize) -> crate::variable::WatchEntry {
        crate::variable::WatchEntry {
            var_name: name.to_owned(),
            descriptor_index: Some(descriptor_index),
            row,
            write_buf: String::new(),
            write_history: Vec::new(),
        }
    }

    /// Let every periodic read come due.
    fn expire(app: &mut ScopeApp) {
        for due in app.watch_reads.due.values_mut() {
            *due = Instant::now() - Duration::from_millis(1);
        }
    }

    /// Poll and return the reads sent, as `(descriptor indexes, target)`.
    fn poll(harness: &mut TestHarness) -> Vec<(Vec<usize>, ReadTarget)> {
        harness.app.poll_watch_reads();
        drain_catalog_commands(&harness.commands)
            .into_iter()
            .map(|command| match command {
                CatalogCommand::ReadValues { reads, target } => {
                    let indexes = reads.iter().map(|read| read.descriptor_index).collect();
                    (indexes, target)
                }
                other => panic!("unexpected command: {other:?}"),
            })
            .collect()
    }

    /// The device answers a read with `value` for every variable.
    fn answer(harness: &mut TestHarness, (indexes, target): (Vec<usize>, ReadTarget), value: f32) {
        harness
            .events
            .send(SourceEvent::Values {
                read_sequence: 1,
                values: vec![value.to_bits(); indexes.len()],
                indexes,
                target,
                received_at: chrono::Local::now(),
            })
            .unwrap();
        harness.app.poll_events();
    }

    fn shown(app: &ScopeApp, view: InspectorView, index: usize) -> Option<f64> {
        Some(app.inspector.shown(view, index)?.value)
    }

    fn measured(app: &ScopeApp, index: usize) -> Option<f64> {
        Some(app.inspector.measured(index)?.value)
    }

    #[test]
    fn requested_read_covers_everything_watched_once() {
        let mut harness = test_harness(None);
        let app = &mut harness.app;
        app.inspector.set_descriptors(vec![
            descriptor("a"),
            descriptor("b"),
            descriptor("c"),
            descriptor("d"),
        ]);
        app.inspector.watch_vars.push(watch("d", 0, 3));
        app.csv.filename_template = "run_${a:.1f}".to_owned();
        app.show_in_dataframe(&["b".to_owned(), "d".to_owned()]);

        app.request_watch_read();
        assert_eq!(
            poll(&mut harness),
            vec![(vec![0, 1, 3], ReadTarget::AllViews)]
        );

        // Nothing is due again until an interval has passed.
        assert!(poll(&mut harness).is_empty());
    }

    #[test]
    fn periodic_reads_wait_for_the_previous_answer() {
        let mut harness = test_harness(None);
        harness.app.inspector.watch_vars.push(watch("signal", 0, 0));

        // A new row is read at once.
        let first = poll(&mut harness);
        assert_eq!(first.len(), 1);

        // Due, but the device has not answered: skip, do not queue.
        expire(&mut harness.app);
        assert!(poll(&mut harness).is_empty());

        answer(&mut harness, first[0].clone(), 1.5);
        assert_eq!(poll(&mut harness).len(), 1);
        assert_eq!(measured(&harness.app, 0), Some(1.5));
    }

    #[test]
    fn each_dataframe_refreshes_on_its_own_settings() {
        use crate::wave::pane::ViewPane;

        fn pane(app: &mut ScopeApp, id: egui_tiles::TileId) -> &mut ViewPane {
            match app.viewport.tree.tiles.get_mut(id) {
                Some(egui_tiles::Tile::Pane(pane)) => pane,
                _ => unreachable!(),
            }
        }

        let mut harness = test_harness(None);
        let app = &mut harness.app;
        app.inspector
            .set_descriptors(vec![descriptor("a"), descriptor("b")]);
        app.viewport.tree = egui_tiles::Tree::empty(egui::Id::unique("refresh_test"));
        let [fast, slow] = [&["a"][..], &["a", "b"]].map(|vars| {
            let id = app.add_pane(PaneKind::Dataframe);
            for var in vars {
                pane(app, id).add_series((*var).into(), egui::Color32::WHITE);
            }
            id
        });
        pane(app, fast).properties.dataframe.refresh_interval_secs = 0.1;
        let [fast_view, slow_view] = [fast, slow].map(InspectorView::Dataframe);
        let targeted = |view| ReadTarget::Views(vec![view]);

        // New tables are read once. Unchanged: nothing is sent.
        let first = poll(&mut harness);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].0, vec![0, 1]);
        answer(&mut harness, first[0].clone(), 1.0);
        assert!(poll(&mut harness).is_empty());

        // A reading for one table leaves the other's copy of the variable alone.
        let due = &mut harness.app.watch_reads.due;
        *due.get_mut(&100).unwrap() = Instant::now() - Duration::from_millis(1);
        let reads = poll(&mut harness);
        assert_eq!(reads, vec![(vec![0], targeted(fast_view))]);
        answer(&mut harness, reads[0].clone(), 2.0);
        assert_eq!(shown(&harness.app, fast_view, 0), Some(2.0));
        assert_eq!(shown(&harness.app, slow_view, 0), Some(1.0));
        assert_eq!(measured(&harness.app, 0), Some(2.0));

        // The refresh button reads its own table only.
        harness.app.request_dataframe_read(slow);
        let reads = poll(&mut harness);
        assert_eq!(reads, vec![(vec![0, 1], targeted(slow_view))]);
        answer(&mut harness, reads[0].clone(), 3.0);
        assert_eq!(shown(&harness.app, fast_view, 0), Some(2.0));

        // Pausing one table keeps the other polling.
        pane(&mut harness.app, slow)
            .properties
            .dataframe
            .auto_refresh = false;
        assert!(poll(&mut harness).is_empty());
        expire(&mut harness.app);
        let reads = poll(&mut harness);
        assert_eq!(reads, vec![(vec![0], targeted(fast_view))]);
        answer(&mut harness, reads[0].clone(), 4.0);
        assert_eq!(shown(&harness.app, slow_view, 0), Some(3.0));

        // Switching it back on, or adding a variable another table already
        // has, reads that table right away.
        pane(&mut harness.app, slow)
            .properties
            .dataframe
            .auto_refresh = true;
        let reads = poll(&mut harness);
        assert_eq!(reads, vec![(vec![0, 1], targeted(slow_view))]);
        answer(&mut harness, reads[0].clone(), 5.0);
        pane(&mut harness.app, fast).add_series("b".into(), egui::Color32::WHITE);
        let reads = poll(&mut harness);
        assert_eq!(reads, vec![(vec![0, 1], targeted(fast_view))]);
    }

    #[test]
    fn views_sharing_a_variable_are_polled_at_their_own_pace() {
        use crate::variable::test_support::param;

        let mut harness = test_harness(None);
        let app = &mut harness.app;
        app.inspector.set_descriptors(vec![param("a"), param("b")]);
        app.viewport.tree = egui_tiles::Tree::empty(egui::Id::unique("pace_test"));
        let [fast, slow] = [(&["a"][..], 0.1), (&["a", "b"], 0.4)].map(|(vars, interval)| {
            let id = app.add_pane(PaneKind::Dataframe);
            let Some(egui_tiles::Tile::Pane(pane)) = app.viewport.tree.tiles.get_mut(id) else {
                unreachable!()
            };
            for var in vars {
                pane.add_series((*var).into(), egui::Color32::WHITE);
            }
            pane.properties.dataframe.refresh_interval_secs = interval;
            InspectorView::Dataframe(id)
        });
        let first = poll(&mut harness).remove(0);
        answer(&mut harness, first, 0.0);

        // One second in steps of 50 ms, with a device that answers every read.
        let (mut fast_reads, mut slow_reads) = (0, 0);
        for _ in 0..20 {
            for due in harness.app.watch_reads.due.values_mut() {
                *due -= Duration::from_millis(50);
            }
            for (indexes, target) in poll(&mut harness) {
                let ReadTarget::Views(views) = &target else {
                    panic!("nothing asked for a full refresh");
                };
                fast_reads += usize::from(views.contains(&fast));
                slow_reads += usize::from(views.contains(&slow));
                // `b` is only read for the table that shows it.
                assert_eq!(indexes.contains(&1), views.contains(&slow));
                answer(&mut harness, (indexes, target), 1.0);
            }
        }
        assert_eq!(slow_reads, 2);
        assert!((10..=12).contains(&fast_reads), "{fast_reads} fast reads");

        // The readback after a write is for everyone. An untitled demo firmware
        // accepts none.
        harness.app.hardware.info.as_mut().unwrap().project_name = "pace".to_owned();
        harness.app.write_variables(vec![(0, 2.0)]);
        let readback = drain_catalog_commands(&harness.commands)
            .into_iter()
            .find_map(|command| match command {
                CatalogCommand::ReadValues { target, .. } => Some(target),
                _ => None,
            });
        assert_eq!(readback, Some(ReadTarget::AllViews));
    }

    #[test]
    fn a_new_catalog_does_not_mix_up_what_the_tables_show() {
        let mut harness = test_harness(None);
        harness.app.inspector.watch_vars.push(watch("signal", 0, 0));
        let read = poll(&mut harness).remove(0);
        answer(&mut harness, read, 1.0);

        // Same tables, same indexes, but every value has to be read again.
        harness
            .app
            .inspector
            .set_descriptors(vec![descriptor("signal")]);
        let view = InspectorView::Controller;
        assert_eq!(shown(&harness.app, view, 0), None);
        harness.app.request_watch_read();
        let read = poll(&mut harness).remove(0);
        answer(&mut harness, read, 2.0);
        harness.app.inspector.update_values(
            &[0],
            vec![9f32.to_bits()],
            &ReadTarget::NO_VIEW,
            chrono::Local::now(),
        );
        assert_eq!(shown(&harness.app, view, 0), Some(2.0));
    }

    #[test]
    fn shared_refresh_switch_of_old_workspaces_moves_into_each_dataframe() {
        let mut harness = test_harness(None);
        let app = &mut harness.app;
        let paused = |app: &ScopeApp| -> Vec<bool> {
            app.view_schedules()
                .iter()
                .filter(|schedule| schedule.view != InspectorView::Controller)
                .map(|schedule| schedule.interval_ms.is_none())
                .collect()
        };
        for (layout, expected) in [
            ("[layout]", false),
            ("[layout]\nvarmap_continuous_refresh = false", true),
        ] {
            app.viewport.tree = crate::wave::tiles::create_default_tree();
            app.add_pane(PaneKind::Dataframe);
            app.add_pane(PaneKind::Dataframe);
            let tree = app.snapshot_workspace().layout.tree_json;
            app.workspace = toml::from_str(layout).expect("old workspace");
            app.workspace.layout.tree_json = tree;
            app.restore_workspace_layout();
            assert!(paused(app).len() >= 2);
            assert!(paused(app).iter().all(|&paused| paused == expected));
        }

        // The switch is gone from what is saved next.
        let saved = toml::to_string(&app.snapshot_workspace()).unwrap();
        assert!(!saved.contains("varmap_continuous_refresh"));
        assert!(paused(app).iter().all(|&paused| paused));
    }

    #[test]
    fn script_read_batches_unique_variables_and_answers_in_caller_order() {
        use crate::sequencer::SeqRequest;

        let mut harness = test_harness(None);
        let names: Vec<String> = (0..40).map(|index| format!("v{index}")).collect();
        harness
            .app
            .inspector
            .set_descriptors(names.iter().map(|name| descriptor(name)).collect());

        // 40 distinct variables, one of them asked for twice.
        let mut wanted: Vec<String> = names.iter().rev().cloned().collect();
        wanted.push("v39".to_owned());
        let (reply, answer) = mpsc::channel();
        harness.app.seq_handle_request(SeqRequest::ReadVars {
            names: wanted,
            reply,
        });
        let batches = read_indexes(&drain_catalog_commands(&harness.commands));
        assert_eq!(batches.iter().map(Vec::len).collect::<Vec<_>>(), [32, 8]);

        for (position, indexes) in batches.into_iter().enumerate() {
            assert!(
                answer.try_recv().is_err(),
                "answered before batch {position}"
            );
            harness
                .events
                .send(SourceEvent::Values {
                    read_sequence: position as u32,
                    target: ReadTarget::NO_VIEW,
                    received_at: chrono::Local::now(),
                    values: indexes
                        .iter()
                        .map(|&index| (index as f32).to_bits())
                        .collect(),
                    indexes,
                })
                .unwrap();
            harness.app.poll_events();
        }
        let values = answer.try_recv().unwrap().unwrap();
        assert_eq!(values.len(), 41);
        assert_eq!((values[0], values[39], values[40]), (39.0, 0.0, 39.0));

        let (reply, answer) = mpsc::channel();
        harness.app.seq_handle_request(SeqRequest::ReadVars {
            names: vec!["nope".to_owned()],
            reply,
        });
        assert!(answer.try_recv().unwrap().is_err());
        assert!(drain_catalog_commands(&harness.commands).is_empty());
    }

    #[test]
    fn old_pinned_variables_move_into_a_dataframe_once() {
        let mut harness = test_harness(None);
        let app = &mut harness.app;
        app.workspace.pinned = ["signal", "gone"]
            .map(|name| crate::app::state::WatchRef {
                var_name: name.to_owned(),
                ..Default::default()
            })
            .to_vec();
        let dataframe_rows = |app: &ScopeApp| -> Vec<Vec<String>> {
            app.viewport
                .tree
                .tiles
                .iter()
                .filter_map(|(_, tile)| match tile {
                    egui_tiles::Tile::Pane(pane) if pane.kind == PaneKind::Dataframe => {
                        Some(pane.series.iter().map(|s| s.var_name.clone()).collect())
                    }
                    _ => None,
                })
                .collect()
        };

        app.restore_workspace_layout();
        // A variable the catalog lacks is kept too: it shows as dangling.
        assert_eq!(dataframe_rows(app), vec![vec!["gone", "signal"]]);

        let saved = app.snapshot_workspace();
        assert!(saved.pinned.is_empty());
        app.workspace = saved;
        app.restore_workspace_layout();
        assert_eq!(dataframe_rows(app).len(), 1);

        // Resetting the layout keeps the table's variables.
        app.reset_layout();
        assert_eq!(dataframe_rows(app), vec![vec!["gone", "signal"]]);
    }

    #[test]
    fn layout_reset_gives_the_new_project_layout_and_keeps_dataframe_variables() {
        let mut harness = test_harness(None);
        let app = &mut harness.app;
        let names = |app: &ScopeApp| -> Vec<String> {
            let tiles = &app.viewport.tree.tiles;
            let root = app.viewport.tree.root.and_then(|id| tiles.get(id));
            let Some(egui_tiles::Tile::Container(egui_tiles::Container::Linear(root))) = root
            else {
                panic!("expected a linear root");
            };
            assert_eq!(root.dir, egui_tiles::LinearDir::Vertical);
            root.children
                .iter()
                .map(|&id| tiles.get_pane(&id).expect("pane").name.clone())
                .collect()
        };
        let new_project = [
            "Dataframe 1",
            "Time Series 1",
            "Time Series 2",
            "Time Series 3",
        ];
        assert_eq!(names(app), new_project);

        app.show_in_dataframe(&["a".to_owned()]);
        app.show_in_dataframe(&["b".to_owned()]);
        assert_eq!(names(app).len(), 5);
        app.reset_layout();
        assert_eq!(names(app), new_project);
        let mut shown = Vec::new();
        for (_, tile) in app.viewport.tree.tiles.iter() {
            if let egui_tiles::Tile::Pane(pane) = tile
                && pane.kind == PaneKind::Dataframe
            {
                shown.extend(pane.series.iter().map(|series| series.var_name.clone()));
            }
        }
        assert_eq!(shown, ["a", "b"]);
    }

    #[test]
    fn dc_voltage_poll_is_silent_when_disconnected() {
        let mut harness = test_harness(None);
        harness.app.hardware.connected = false;
        harness.app.inspector.set_descriptors(vec![
            descriptor("v2k_adc.voltage.vt1"),
            descriptor("v2k_adc.voltage.vt2"),
        ]);
        harness.app.next_dc_voltage_read = Instant::now() - Duration::from_secs(1);

        harness.app.poll_dc_voltage_reads();

        assert!(drain_catalog_commands(&harness.commands).is_empty());
    }

    #[test]
    fn wave_start_rejects_scope_bindings_over_device_channel_limit() {
        let mut harness = test_harness(None);
        let names = (0..33)
            .map(|index| format!("signal_{index}"))
            .collect::<Vec<_>>();
        harness
            .app
            .inspector
            .set_descriptors(names.iter().map(|name| descriptor(name)).collect());
        set_time_series_vars(&mut harness.app, &names);

        harness.app.start_acquisition(ScopeMode::CaptureArmed);

        assert!(drain_catalog_commands(&harness.commands).is_empty());
        assert!(harness.app.wave.pending_binding.is_empty());
        assert!(harness.app.log.logs.iter().any(|entry| {
            entry.level == LogLevel::Warn
                && entry
                    .message
                    .contains("33 scope channel(s) exceed the Viewer2000 limit of 32")
        }));
    }

    #[test]
    fn auto_capture_start_does_not_read_current_value_and_forces_each_armed_generation() {
        let mut harness = test_harness(None);
        harness.app.start_acquisition(ScopeMode::CaptureArmed);

        let commands = drain_catalog_commands(&harness.commands);
        assert_eq!(commands.len(), 3);
        assert!(
            commands
                .iter()
                .all(|command| { !matches!(command, CatalogCommand::ReadValues { .. }) })
        );
        assert!(matches!(
            &commands[0],
            CatalogCommand::ConfigureScope(config)
                if config.mode == ScopeMode::Off && config.flags == 0
        ));
        assert!(
            matches!(&commands[1], CatalogCommand::BindChannels { channels } if channels.len() == 1)
        );
        assert!(matches!(
            &commands[2],
            CatalogCommand::ConfigureScope(config)
                if config.mode == ScopeMode::CaptureArmed
                    && config.flags == DAQ_FLAG_TRIGGER_DISABLED
        ));

        harness
            .events
            .send(SourceEvent::ChannelsBound { bind_sequence: 1 })
            .unwrap();
        harness
            .events
            .send(SourceEvent::ScopeConfigured {
                mode: ScopeMode::CaptureArmed,
            })
            .unwrap();
        harness.app.poll_events();
        let commands = drain_catalog_commands(&harness.commands);
        assert_eq!(commands.len(), 1);
        assert!(matches!(&commands[0], CatalogCommand::ForceCapture));

        harness.app.rearm_capture(42);
        let commands = drain_catalog_commands(&harness.commands);
        assert_eq!(commands.len(), 1);
        assert!(matches!(
            &commands[0],
            CatalogCommand::ConfigureScope(config)
                if config.mode == ScopeMode::CaptureArmed
                    && config.ack_capture_id == 42
                    && config.flags == DAQ_FLAG_TRIGGER_DISABLED
        ));

        harness
            .events
            .send(SourceEvent::ScopeConfigured {
                mode: ScopeMode::CaptureArmed,
            })
            .unwrap();
        harness.app.poll_events();
        let commands = drain_catalog_commands(&harness.commands);
        assert_eq!(commands.len(), 1);
        assert!(matches!(&commands[0], CatalogCommand::ForceCapture));
    }

    #[test]
    fn explicit_trigger_capture_keeps_threshold_controls_and_does_not_force() {
        let mut harness = test_harness(Some("signal"));
        harness.app.start_acquisition(ScopeMode::CaptureArmed);

        let commands = drain_catalog_commands(&harness.commands);
        assert_eq!(commands.len(), 3);
        assert!(matches!(
            &commands[2],
            CatalogCommand::ConfigureScope(config)
                if config.mode == ScopeMode::CaptureArmed
                    && config.trigger_slot == 0
                    && config.flags == 0
        ));

        harness
            .events
            .send(SourceEvent::ScopeConfigured {
                mode: ScopeMode::CaptureArmed,
            })
            .unwrap();
        harness.app.poll_events();
        assert!(drain_catalog_commands(&harness.commands).is_empty());
    }
}
