//! GUI-thread half of the sequencer: services worker requests through the
//! same code paths as manual operation and owns the script-declared abort
//! sequence.
//!
//! Viewer2000 specifics: a script write is a parameter write + commit, under
//! the same project safety policy and capability checks as the Variable
//! Controller, and the script's `write()` returns only once the device has
//! acknowledged the commit. A script read is one fresh `ReadValues` request
//! for all its variables.
//!
//! The acquisition is deliberately *not* owned here. A script capture is a
//! snapshot of the view the operator has set up and started; the sequencer
//! reads it, and only ever edits the two record fields of the Wave panel.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use eframe::egui;

use crate::app::ScopeApp;
use crate::app::state::sequencer_state::PendingRead;
use crate::app::state::{AppConfig, WorkspaceStore};
use crate::console::LogLevel;
use crate::sequencer::runner::{RunParams, spawn_worker};
use crate::sequencer::{SeqRequest, SeqShared, SeqState, WaveConfigReply};
use crate::source::{CAP_CAL, CatalogCommand, ReadTarget, SystemState};
use crate::wave::csv::CsvSnapshot;

/// A read the device has not answered within this time fails.
const READ_GIVE_UP: Duration = Duration::from_secs(10);

impl ScopeApp {
    // ---- Script location ----

    /// Where the active project's script lives, and the folder relative
    /// paths (output dir) resolve against: `.scope2000/script.py` inside the
    /// bound CCS project, else the project's workspace folder in the app
    /// config dir. None without an active project.
    pub(in crate::app) fn script_location(&self) -> Option<(PathBuf, PathBuf)> {
        if let Some(local) = &self.project.local
            && let Some(root) = local.project_file.parent()
        {
            return Some((
                root.join(".scope2000").join("script.py"),
                root.to_path_buf(),
            ));
        }
        let dir = WorkspaceStore::dir(self.project.active_name.as_deref()?)?;
        Some((dir.join("script.py"), dir))
    }

    pub(in crate::app) fn script_project_root(&self) -> Option<PathBuf> {
        self.script_location().map(|(_, root)| root)
    }

    /// Follow project switches: flush the old script, load the new one.
    /// Never while a run is active — the highlight belongs to that script.
    fn sync_script_location(&mut self) {
        if self.sequencer.run_active() {
            return;
        }
        let wanted = self.script_location().map(|(script, _)| script);
        if wanted == self.sequencer.script_path {
            return;
        }
        self.script_save_now();
        self.sequencer.script_path = wanted;
        self.sequencer.script_text.clear();
        self.sequencer.save_pending = false;
        self.sequencer.file_mtime = None;
        self.sequencer.run_armed_at = None;
        self.sequencer.issues.clear();
        self.sequencer.checked_hash = 0;
        if self
            .sequencer
            .script_path
            .as_ref()
            .is_some_and(|p| p.is_file())
        {
            self.script_load_from_disk();
        }
    }

    // ---- Frame service ----

    pub(in crate::app) fn service_sequencer(&mut self, ctx: &egui::Context) {
        // Environment jobs (create, pip) finish in the background. A newly
        // usable interpreter means the buffer can be checked now.
        let had_python = self.python.runtime_python().is_some();
        if self.python.poll() && had_python != self.python.runtime_python().is_some() {
            self.sequencer.checked_hash = 0;
        }

        self.sync_script_location();
        // The script buffer is the workspace: autosave it and pick up edits
        // made on disk, whether or not the Script window is open.
        self.script_file_tick(ctx);

        // Publish live device state for v2k_connected()/v2k_system_running().
        if let Some(shared) = &self.sequencer.shared
            && let Ok(mut st) = shared.status.lock()
        {
            st.board_connected = self.hardware.connected;
            st.system_running = self.system_running();
        }

        // Pump worker requests.
        if let Some(rx) = &self.sequencer.req_rx {
            let requests: Vec<SeqRequest> = rx.try_iter().collect();
            for request in requests {
                self.seq_handle_request(request);
            }
        }
        self.seq_expire_reads();

        // Reap the worker once it reports Finished.
        let finished = self.sequencer.worker.is_some()
            && self
                .sequencer
                .shared
                .as_ref()
                .and_then(|s| s.status.lock().ok().map(|st| st.state))
                .is_some_and(|state| matches!(state, SeqState::Finished { .. }));
        if finished {
            self.seq_cleanup_finished();
        }

        if self.sequencer.run_active() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    fn system_running(&self) -> bool {
        self.hardware
            .status
            .as_ref()
            .is_some_and(|status| status.system_state == SystemState::Running)
    }

    fn seq_aborted(&self) -> bool {
        self.sequencer
            .shared
            .as_ref()
            .is_some_and(|s| s.abort.load(Ordering::Relaxed))
    }

    // ---- Request handling ----

    pub(super) fn seq_handle_request(&mut self, request: SeqRequest) {
        match request {
            SeqRequest::WriteVar { name, value, reply } => {
                // A write queued just before ABORT must not land after the
                // on_abort sequence has already run.
                if self.seq_aborted() {
                    let _ = reply.send(Err("aborted".to_string()));
                    return;
                }
                match self.seq_write(&name, value) {
                    // Answered by the device's commit acknowledgement.
                    Ok(()) => self.sequencer.pending_commits.push(reply),
                    Err(e) => {
                        let _ = reply.send(Err(e));
                    }
                }
            }
            SeqRequest::ReadVars { names, reply } => match self.seq_read(&names) {
                Ok(indexes) if indexes.is_empty() => {
                    let _ = reply.send(Ok(Vec::new()));
                }
                Ok(indexes) => self.sequencer.pending_reads.push(PendingRead {
                    waiting: indexes.clone(),
                    indexes,
                    reply,
                    requested: Instant::now(),
                }),
                Err(e) => {
                    let _ = reply.send(Err(e));
                }
            },
            SeqRequest::Capture { reply } => self.seq_capture_now(reply),
            SeqRequest::SetAbortSequence(sequence) => {
                self.sequencer.abort_sequence = sequence;
            }
            SeqRequest::WaveConfig {
                prescaler,
                points,
                reply,
            } => {
                // Straight into the Wave panel fields: the panel shows what
                // the next capture records, and a running acquisition
                // restarts exactly as it does on a manual edit. Only these
                // two fields — the trigger belongs to the operator.
                if let Some(prescaler) = prescaler {
                    self.wave.settings.prescaler = prescaler;
                }
                if let Some(points) = points {
                    self.wave.settings.record_points = points;
                }
                self.wave.settings.clamp();
                let effective_points = match self.current_scope_record_limit() {
                    Some(limit) => self.wave.settings.record_points.min(limit),
                    None => self.wave.settings.record_points,
                };
                let tick_hz = self
                    .hardware
                    .info
                    .as_ref()
                    .map_or(1, |info| info.tick_hz)
                    .max(1);
                let _ = reply.send(Ok(WaveConfigReply {
                    prescaler: self.wave.settings.prescaler,
                    points: effective_points,
                    sample_period_s: f64::from(self.wave.settings.prescaler) / f64::from(tick_hz),
                }));
            }
            SeqRequest::Confirm { reply } => {
                self.sequencer.confirm_reply = Some(reply);
            }
            SeqRequest::Log { level, message } => self.log.push(level, message),
        }
    }

    /// Why the script cannot touch the device right now, if anything.
    fn seq_device_block(&self) -> Option<&'static str> {
        if !self.hardware.connected {
            Some("not connected")
        } else if !self.descriptor_catalog_ready {
            Some("the descriptor catalog is not loaded")
        } else if !self.has_capability(CAP_CAL) {
            Some("the device does not offer the CAL capability")
        } else {
            None
        }
    }

    /// Stage + commit one parameter, exactly like the Variable Controller.
    fn seq_write(&mut self, name: &str, value: f64) -> Result<(), String> {
        if let Some(why) = self.seq_device_block() {
            return Err(why.into());
        }
        if !self.project_policy().calibration_write {
            return Err("parameter writes are blocked by the project safety state".into());
        }
        let index = self
            .inspector
            .index_by_name(name)
            .ok_or_else(|| format!("unknown variable '{name}'"))?;
        if !self.inspector.descriptors[index].is_parameter() {
            return Err(format!("'{name}' is not a parameter (read-only)"));
        }
        self.write_variables(vec![(index, value)]);
        self.log
            .push(LogLevel::Info, format!("[seq] write {name} = {value}"));
        Ok(())
    }

    /// Send one fresh read of `names`, each variable once; the reply comes
    /// with the matching `Values`. Returns the index of every name, in order.
    fn seq_read(&mut self, names: &[String]) -> Result<Vec<usize>, String> {
        if let Some(why) = self.seq_device_block() {
            return Err(why.into());
        }
        let mut indexes = Vec::with_capacity(names.len());
        let mut unique = Vec::with_capacity(names.len());
        for name in names {
            let index = self
                .inspector
                .index_by_name(name)
                .ok_or_else(|| format!("unknown variable '{name}'"))?;
            if !indexes.contains(&index) {
                unique.push(index);
            }
            indexes.push(index);
        }
        for reads in self.inspector.read_batches(&unique) {
            self.send_catalog(CatalogCommand::ReadValues {
                reads,
                target: ReadTarget::NO_VIEW,
            });
        }
        Ok(indexes)
    }

    // ---- Capture ----

    /// `v2k_capture()` is a snapshot of the wave view as it stands, nothing
    /// more: the same data the operator is looking at, taken the moment the
    /// script asks. No acquisition is started, no setting is touched, nothing
    /// is waited for — *when* to grab is the script's business. An empty view
    /// yields an empty capture.
    fn seq_capture_now(&mut self, reply: std::sync::mpsc::Sender<Result<CsvSnapshot, String>>) {
        let snapshot = self.snapshot_wave_data().unwrap_or(CsvSnapshot {
            dataframe_vars: Vec::new(),
            channel_names: Vec::new(),
            times: Vec::new(),
            values: Vec::new(),
        });
        if snapshot.times.is_empty() {
            self.log.push(
                LogLevel::Warn,
                "[seq] capture: the wave view is empty — is the acquisition running?".into(),
            );
        }
        let _ = reply.send(Ok(snapshot));
    }

    // ---- Device event hooks ----

    /// A `Values` response arrived: answer the reads it contains.
    pub(in crate::app) fn seq_on_values(&mut self, indexes: &[usize]) {
        if self.sequencer.pending_reads.is_empty() {
            return;
        }
        let mut still_pending = Vec::new();
        for mut pending in self.sequencer.pending_reads.drain(..) {
            pending.waiting.retain(|index| !indexes.contains(index));
            if pending.waiting.is_empty() {
                let values = pending
                    .indexes
                    .iter()
                    .map(|&index| self.inspector.measured(index))
                    .collect::<Option<Vec<f64>>>()
                    .ok_or_else(|| "the device returned no decodable value".to_string());
                let _ = pending.reply.send(values);
            } else {
                still_pending.push(pending);
            }
        }
        self.sequencer.pending_reads = still_pending;
    }

    fn seq_expire_reads(&mut self) {
        if self
            .sequencer
            .pending_reads
            .iter()
            .all(|p| p.requested.elapsed() <= READ_GIVE_UP)
        {
            return;
        }
        let (expired, live): (Vec<_>, Vec<_>) = self
            .sequencer
            .pending_reads
            .drain(..)
            .partition(|p| p.requested.elapsed() > READ_GIVE_UP);
        for pending in expired {
            let _ = pending
                .reply
                .send(Err("the device never answered the read".into()));
        }
        self.sequencer.pending_reads = live;
    }

    /// The device acknowledged a parameter commit: the oldest script write
    /// is in effect.
    pub(in crate::app) fn seq_on_params_committed(&mut self) {
        if !self.sequencer.pending_commits.is_empty() {
            let reply = self.sequencer.pending_commits.remove(0);
            let _ = reply.send(Ok(()));
        }
    }

    // ---- Abort / safety ----

    /// ABORT button / disconnect / catalog change / app close.
    pub(in crate::app) fn seq_abort_run(&mut self, reason: &str) {
        if !self.sequencer.run_active() {
            return;
        }
        self.log
            .push(LogLevel::Warn, format!("[seq] abort requested: {reason}"));
        if let Some(shared) = &self.sequencer.shared {
            shared.abort.store(true, Ordering::Relaxed);
            shared.pause.store(false, Ordering::Relaxed);
        }
        if let Some(reply) = self.sequencer.confirm_reply.take() {
            let _ = reply.send(false);
        }
        self.seq_run_abort_sequence();
    }

    /// Execute the script-declared `on_abort` writes once per run: staged in
    /// the declared order and applied in one parameter commit (best effort).
    fn seq_run_abort_sequence(&mut self) {
        if self.sequencer.abort_seq_done {
            return;
        }
        self.sequencer.abort_seq_done = true;
        let sequence = self.sequencer.abort_sequence.clone();
        if sequence.is_empty() {
            self.log.push(
                LogLevel::Warn,
                "[seq] no on_abort sequence declared — variables left as-is".into(),
            );
            return;
        }
        if let Some(why) = self.seq_device_block() {
            self.log.push(
                LogLevel::Warn,
                format!("[seq] on_abort writes skipped — {why} (device-side protection only)"),
            );
            return;
        }
        if !self.project_policy().calibration_write {
            self.log.push(
                LogLevel::Error,
                "[seq] on_abort writes blocked by the project safety state".into(),
            );
            return;
        }
        let mut writes = Vec::new();
        for (name, value) in sequence {
            match self.inspector.index_by_name(&name) {
                Some(index) if self.inspector.descriptors[index].is_parameter() => {
                    writes.push((index, value));
                    self.log
                        .push(LogLevel::Notice, format!("on_abort: {name} = {value}"));
                }
                _ => self.log.push(
                    LogLevel::Error,
                    format!("on_abort: '{name}' is not a writable parameter"),
                ),
            }
        }
        if !writes.is_empty() {
            self.write_variables(writes);
        }
    }

    pub(in crate::app) fn seq_on_disconnected(&mut self) {
        if !self.sequencer.run_active() {
            return;
        }
        self.log.push(
            LogLevel::Error,
            "[seq] device disconnected during run — aborting (cannot send the on_abort writes)"
                .into(),
        );
        if let Some(shared) = &self.sequencer.shared {
            shared.abort.store(true, Ordering::Relaxed);
        }
        self.seq_fail_pending("disconnected");
    }

    fn seq_fail_pending(&mut self, why: &str) {
        for pending in self.sequencer.pending_reads.drain(..) {
            let _ = pending.reply.send(Err(why.into()));
        }
        for reply in self.sequencer.pending_commits.drain(..) {
            let _ = reply.send(Err(why.into()));
        }
        if let Some(reply) = self.sequencer.confirm_reply.take() {
            let _ = reply.send(false);
        }
    }

    // ---- Run lifecycle ----

    pub(in crate::app) fn seq_start_run(&mut self, ctx: &egui::Context) {
        if self.sequencer.run_active() {
            self.log
                .push(LogLevel::Warn, "A script is already running".into());
            return;
        }
        let Some((script_path, root)) = self.script_location() else {
            self.log.push(
                LogLevel::Warn,
                "Open a project before running scripts".into(),
            );
            return;
        };
        if self.sequencer.script_text.trim().is_empty() {
            self.log.push(LogLevel::Warn, "Script is empty".into());
            return;
        }
        let Some(python) = self.python.runtime_python() else {
            self.log.push(
                LogLevel::Warn,
                "Python is not set up — open Settings › Script Runner".into(),
            );
            self.open_script_runner_settings();
            return;
        };
        // What runs is what is on disk in the workspace — save even when the
        // buffer looks clean, so a missing file is created.
        self.sequencer.save_pending = true;
        self.script_save_now();
        if !script_path.is_file() {
            self.log.push(
                LogLevel::Error,
                format!("Cannot run: {} was not saved", script_path.display()),
            );
            return;
        }
        if let Some(why) = self.seq_device_block() {
            self.log.push(LogLevel::Warn, format!("Cannot run: {why}"));
            return;
        }
        let tick_hz = self.hardware.info.as_ref().map_or(1, |info| info.tick_hz);

        // Reset per-run state.
        self.sequencer.abort_sequence.clear();
        self.sequencer.abort_seq_done = false;
        self.sequencer.pending_reads.clear();
        self.sequencer.pending_commits.clear();
        self.sequencer.confirm_reply = None;
        self.sequencer.last_scrolled_line = None;

        let shared = Arc::new(SeqShared::new());
        if let Ok(mut st) = shared.status.lock() {
            st.state = SeqState::Running;
            st.board_connected = self.hardware.connected;
            st.system_running = self.system_running();
        }
        let (req_tx, req_rx) = std::sync::mpsc::channel();
        self.sequencer.shared = Some(Arc::clone(&shared));
        self.sequencer.req_rx = Some(req_rx);

        let data_dir = if self.sequencer.data_dir.trim().is_empty() {
            root.join("captures")
        } else {
            let p = PathBuf::from(self.sequencer.data_dir.trim());
            if p.is_absolute() { p } else { root.join(p) }
        };

        self.sequencer.worker = Some(spawn_worker(RunParams {
            python,
            runtime_dir: AppConfig::local_data_dir().join("script-runtime"),
            script_path: script_path.clone(),
            shared,
            req_tx,
            egui_ctx: ctx.clone(),
            project_root: root,
            data_dir,
            initial_prescaler: self.wave.settings.prescaler,
            initial_points: self.wave.settings.record_points,
            tick_hz,
            variables: self
                .inspector
                .descriptors
                .iter()
                .map(|d| (d.name.clone(), d.is_parameter()))
                .collect(),
        }));
        self.log.push(
            LogLevel::Notice,
            format!("Run started: {}", script_path.display()),
        );
    }

    fn seq_cleanup_finished(&mut self) {
        let Some(handle) = self.sequencer.worker.take() else {
            return;
        };
        let _ = handle.join();
        self.sequencer.req_rx = None;
        self.seq_fail_pending("run ended");

        let outcome = self
            .sequencer
            .shared
            .as_ref()
            .and_then(|s| s.status.lock().ok().map(|st| st.state));
        let ok = matches!(outcome, Some(SeqState::Finished { ok: true }));
        if !ok {
            self.seq_run_abort_sequence();
        }
        // Wave settings are NOT restored: whatever the script set is what the
        // panel shows and what the device is running.
    }
}
