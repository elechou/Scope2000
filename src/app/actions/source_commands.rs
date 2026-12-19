use std::collections::{BTreeMap, BTreeSet, HashMap};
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
    CatalogCommand, DAQ_FLAG_TRIGGER_DISABLED, NO_CAPTURE_ACK, ParamWrite, ScopeConfig, ScopeMode,
    SourceCommand, SystemCommand, TriggerEdge, ValueRead, VarDescriptor,
};
use crate::wave::pane::PaneKind;
use crate::wave::{max_record_points_for_binding, scope_channel_limit};

/// Refresh interval of everything that is not a Dataframe row.
const DEFAULT_READ_INTERVAL_MS: u64 = 1000;
/// A periodic read unanswered for this long no longer holds back the next one.
const WATCH_READ_TIMEOUT: Duration = Duration::from_secs(2);

/// Group the periodically refreshed variables by polling interval, each only
/// in the fastest group that needs it. Dataframe rows follow their pane's
/// interval while `continuous` is on; `always` (Variable Controller rows and
/// CSV filename variables) refresh every second regardless.
fn periodic_read_groups(
    dataframes: &[(u64, Vec<usize>)],
    always: &[usize],
    continuous: bool,
) -> BTreeMap<u64, Vec<usize>> {
    let mut fastest: HashMap<usize, u64> = HashMap::new();
    let mut need = |index: usize, interval_ms: u64| {
        fastest
            .entry(index)
            .and_modify(|current| *current = (*current).min(interval_ms))
            .or_insert(interval_ms);
    };
    if continuous {
        for (interval_ms, indexes) in dataframes {
            for &index in indexes {
                need(index, *interval_ms);
            }
        }
    }
    for &index in always {
        need(index, DEFAULT_READ_INTERVAL_MS);
    }

    let mut groups: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
    for (index, interval_ms) in fastest {
        groups.entry(interval_ms).or_default().push(index);
    }
    for indexes in groups.values_mut() {
        indexes.sort_unstable();
    }
    groups
}

/// When the watched values are read next.
#[derive(Default)]
pub(in crate::app) struct WatchReads {
    /// An explicit refresh of everything watched is wanted.
    requested: bool,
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
        self.watch_reads.requested = true;
    }

    /// Every variable shown outside a Dataframe: Variable Controller rows and
    /// the ones the CSV filename template names.
    fn always_watched_indexes(&self) -> Vec<usize> {
        self.inspector
            .watch_vars
            .iter()
            .filter_map(|watch| watch.descriptor_index)
            .chain(self.csv_template_var_indexes())
            .collect()
    }

    fn dataframe_read_groups(&self) -> Vec<(u64, Vec<usize>)> {
        self.viewport
            .tree
            .tiles
            .iter()
            .filter_map(|(_, tile)| match tile {
                egui_tiles::Tile::Pane(pane) if pane.kind == PaneKind::Dataframe => Some((
                    pane.properties.dataframe.refresh_interval_ms(),
                    pane.series
                        .iter()
                        .filter_map(|series| self.inspector.index_by_name(&series.var_name))
                        .collect(),
                )),
                _ => None,
            })
            .collect()
    }

    /// Send the value reads that are due. Returns how long until the next
    /// periodic one, so an idle UI wakes up for it.
    pub(in crate::app) fn poll_watch_reads(&mut self) -> Option<Duration> {
        if !self.hardware.connected || !self.has_capability(CAP_CAL) {
            self.watch_reads.in_flight.clear();
            return None;
        }
        let now = Instant::now();
        self.watch_reads
            .in_flight
            .retain(|(_, sent)| now.duration_since(*sent) < WATCH_READ_TIMEOUT);

        let always = self.always_watched_indexes();
        let groups = periodic_read_groups(
            &self.dataframe_read_groups(),
            &always,
            self.ui.varmap_continuous_refresh,
        );
        let requested = std::mem::take(&mut self.watch_reads.requested);
        let can_poll = requested || self.watch_reads.in_flight.is_empty();

        let mut indexes: BTreeSet<usize> = BTreeSet::new();
        if requested {
            indexes.extend(always);
            indexes.extend(&self.inspector.pinned);
        }
        let due = &mut self.watch_reads.due;
        due.retain(|interval_ms, _| groups.contains_key(interval_ms));
        for (&interval_ms, group) in &groups {
            let interval = Duration::from_millis(interval_ms);
            let next = due.entry(interval_ms).or_insert(now + interval);
            if requested || can_poll && now >= *next {
                indexes.extend(group);
                *next = now + interval;
            }
        }
        let next_due = due.values().min().copied();

        let indexes: Vec<usize> = indexes.into_iter().collect();
        for reads in self.inspector.read_batches(&indexes) {
            let batch = reads.iter().map(|read| read.descriptor_index).collect();
            self.watch_reads.in_flight.push((batch, now));
            self.send_catalog(CatalogCommand::ReadValues(reads));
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
            self.send_catalog(CatalogCommand::ReadValues(reads));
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
            self.send_catalog(CatalogCommand::ReadValues(reads));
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
            self.send_catalog(CatalogCommand::ReadValues(reads.to_vec()));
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
            .values
            .get(index)
            .copied()
            .flatten()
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
    use std::{
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };

    use eframe::egui;

    use super::*;
    use crate::app::ScopeApp;
    use crate::app::state::{
        AppConfig, CalibrationState, PROJECT_MANAGER_SPLIT_DEFAULT, ProjectContext,
        UNTITLED_PROJECT, UiState, UnresolvedRefs, UpdateCheckState, WorkspaceAutosaveState,
        WorkspaceState,
    };
    use crate::source::{
        CAP_CAL, CAP_NATIVE_BLOCK, CAP_PRE_TRIGGER, CAP_SCOPE_CAPTURE, DeviceInfo,
        MCU_MODEL_F28379D, SourceCommand, SourceEvent, SourceHandle, VarRef, VarType,
    };
    use crate::variable::InspectorState;
    use crate::wave::csv::CsvState;
    use crate::wave::data::PlotData;
    use crate::wave::pane::PaneKind;
    use crate::wave::{AcquisitionSettings, PLOT_MAX_POINTS, WaveState};

    struct TestHarness {
        app: ScopeApp,
        commands: mpsc::Receiver<SourceCommand>,
        events: mpsc::Sender<SourceEvent>,
    }

    fn descriptor(name: &str) -> VarDescriptor {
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

    fn test_harness(trigger_source: Option<&str>) -> TestHarness {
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
            next_watch_read: now,
            next_dc_voltage_read: now,
            watch_read_pending: false,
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
        let tile_ids: Vec<_> = app.viewport.tree.tiles.tile_ids().collect();
        for tile_id in tile_ids {
            let Some(egui_tiles::Tile::Pane(pane)) = app.viewport.tree.tiles.get_mut(tile_id)
            else {
                continue;
            };
            if pane.kind == PaneKind::TimeSeries {
                pane.series.clear();
                for name in names {
                    pane.add_series(name.clone(), egui::Color32::WHITE);
                }
                return;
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
        harness.app.inspector.values = vec![Some(2.0), Some(1.0), Some(2.0)];

        assert!(harness.app.current_zeroing_start_ready());
        assert_eq!(harness.app.current_zeroing_start_block_reason(), None);
        harness.app.start_system();
        assert!(matches!(
            harness.commands.try_recv().unwrap(),
            SourceCommand::SystemCommand(SystemCommand::Start)
        ));

        harness.app.hardware.clear_system_command_state();
        harness.app.inspector.values[1] = Some(0.0);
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
        harness.app.inspector.values = vec![Some(48.0), Some(48.0)];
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
        harness.app.inspector.values[1] = Some(65.0);
        assert!(harness.app.voltage_protect_start_block_reason().is_some());
        harness.app.start_system();
        assert!(harness.commands.try_recv().is_err());

        harness.app.inspector.values[1] = None;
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
            CatalogCommand::ReadValues(reads)
                if reads.iter().map(|read| read.descriptor_index).collect::<Vec<_>>() == vec![1, 2]
        ));

        harness.app.poll_dc_voltage_reads();
        assert!(drain_catalog_commands(&harness.commands).is_empty());
    }

    #[test]
    fn controller_and_template_variables_refresh_with_dataframes_paused() {
        let groups = periodic_read_groups(&[(500, vec![10, 11]), (2500, vec![20])], &[2], false);
        assert_eq!(groups, BTreeMap::from([(1000, vec![2])]));
    }

    #[test]
    fn each_variable_is_read_only_at_its_fastest_interval() {
        // 10 stays with its 500 ms pane; 20 moves up from 2500 ms because the
        // Variable Controller wants it every second.
        let groups = periodic_read_groups(
            &[(500, vec![10, 11]), (2500, vec![20, 30])],
            &[2, 10, 20],
            true,
        );
        assert_eq!(
            groups,
            BTreeMap::from([(500, vec![10, 11]), (1000, vec![2, 20]), (2500, vec![30])])
        );
    }

    fn read_indexes(commands: &[CatalogCommand]) -> Vec<Vec<usize>> {
        commands
            .iter()
            .map(|command| match command {
                CatalogCommand::ReadValues(reads) => {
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
        app.ui.varmap_continuous_refresh = false;
        app.inspector.watch_vars.push(watch("d", 0, 3));
        app.csv.filename_template = "run_${a:.1f}".to_owned();
        app.add_dataframe_with(&["b".to_owned(), "d".to_owned()]);
        assert!(app.sync_dataframe_pins());
        assert!(!app.sync_dataframe_pins());

        app.request_watch_read();
        app.poll_watch_reads();
        let commands = drain_catalog_commands(&harness.commands);
        assert_eq!(read_indexes(&commands), vec![vec![0, 1, 3]]);

        // Nothing is due again until an interval has passed.
        harness.app.poll_watch_reads();
        assert!(drain_catalog_commands(&harness.commands).is_empty());
    }

    #[test]
    fn periodic_reads_wait_for_the_previous_answer() {
        let mut harness = test_harness(None);
        harness.app.inspector.watch_vars.push(watch("signal", 0, 0));
        let expire = |app: &mut ScopeApp| {
            for due in app.watch_reads.due.values_mut() {
                *due = Instant::now() - Duration::from_millis(1);
            }
        };

        harness.app.poll_watch_reads();
        assert!(drain_catalog_commands(&harness.commands).is_empty());
        expire(&mut harness.app);
        harness.app.poll_watch_reads();
        assert_eq!(drain_catalog_commands(&harness.commands).len(), 1);

        // Due again, but the device has not answered: skip, do not queue.
        expire(&mut harness.app);
        harness.app.poll_watch_reads();
        assert!(drain_catalog_commands(&harness.commands).is_empty());

        harness
            .events
            .send(SourceEvent::Values {
                read_sequence: 1,
                indexes: vec![0],
                values: vec![1.5_f32.to_bits()],
            })
            .unwrap();
        harness.app.poll_events();
        harness.app.poll_watch_reads();
        assert_eq!(drain_catalog_commands(&harness.commands).len(), 1);
        assert_eq!(harness.app.inspector.measured(0), Some(1.5));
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
        assert_eq!(dataframe_rows(app), vec![vec!["signal", "gone"]]);
        app.sync_dataframe_pins();
        assert_eq!(app.inspector.pinned, vec![0]);

        let saved = app.snapshot_workspace();
        assert!(saved.pinned.is_empty());
        app.workspace = saved;
        app.restore_workspace_layout();
        assert_eq!(dataframe_rows(app).len(), 1);

        // Resetting the layout keeps the table's variables.
        app.reset_layout();
        assert_eq!(dataframe_rows(app), vec![vec!["signal", "gone"]]);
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
                .all(|command| { !matches!(command, CatalogCommand::ReadValues(_)) })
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
