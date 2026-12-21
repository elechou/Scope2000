//! Worker thread that runs one script in a Python child process.
//!
//! The script reaches Scope2000 only through the `v2k` API module: every API
//! call is one JSON request over the process pipes (`python::process`), and
//! this thread services it the way the device demands — hardware effects go
//! to the GUI thread as `SeqRequest`s, every call publishes its script line
//! for the editor highlight, and every blocking wait polls the abort flag.
//!
//! Aborting ends the process. A hard failure (`v2k_abort()`, an unknown
//! variable, a failed save) or the ABORT button raises the abort flag, and
//! this thread kills the child within one 50 ms poll — mid-computation too,
//! and without giving a `try/except` in the script the chance to swallow it.
//! The `on_abort` writes are the GUI thread's job, not the script's.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::console::LogLevel;
use crate::python::process::{Incoming, ScriptLaunch, ScriptProcess};
use crate::sequencer::{OpProgress, SeqRequest, SeqShared, SeqState, StepRecord, WaveConfigReply};
use crate::wave::csv::{CsvSnapshot, write_csv_file};

/// The script API: module name, source, and the spelling every API name shares.
pub const API_MODULE: &str = "v2k";
pub const API_SOURCE: &str = include_str!("v2k.py");
pub const API_PREFIX: &str = "v2k_";
/// The API function whose literal argument is a device-variable name.
pub const VAR_FUNCTION: &str = "v2k_var";
/// API methods whose first argument is a filename.
pub const FILENAME_FUNCTIONS: &[&str] = &["save_csv"];

/// Reply timeout for fast requests (parameter commit, config, wave-view
/// snapshot).
const FAST_REPLY_TIMEOUT: Duration = Duration::from_secs(5);
/// Reply timeout for a fresh value read.
const READ_REPLY_TIMEOUT: Duration = Duration::from_secs(4);
/// Polling interval between reads in `wait_range_ms` (~20 Hz).
const WAIT_RANGE_POLL: Duration = Duration::from_millis(50);
/// Abort latency bound: how long the worker may wait for script traffic.
const POLL: Duration = Duration::from_millis(50);
/// stderr lines kept to explain an unexpected exit.
const STDERR_TAIL: usize = 8;

pub struct RunParams {
    /// Interpreter of the managed environment.
    pub python: PathBuf,
    /// Where the bootstrap and API module are written for this run.
    pub runtime_dir: PathBuf,
    /// The workspace script, already saved to disk.
    pub script_path: PathBuf,
    pub shared: Arc<SeqShared>,
    pub req_tx: Sender<SeqRequest>,
    pub egui_ctx: eframe::egui::Context,
    pub project_root: PathBuf,
    pub data_dir: PathBuf,
    /// Wave settings in effect at script start (what the Wave panel shows).
    pub initial_prescaler: u16,
    pub initial_points: u16,
    /// Control tick of the connected device (sample period = prescaler / tick).
    pub tick_hz: u32,
    /// Descriptor catalog: name -> writable (a parameter).
    pub variables: Vec<(String, bool)>,
}

/// How a request failed.
enum HostError {
    /// Raised in the script as a Python exception of this type (catchable;
    /// uncaught, it fails the run on the calling line).
    Script { kind: &'static str, message: String },
    /// The run is over: the error is recorded, the abort flag is up and the
    /// process is about to be killed. The script gets no reply.
    Fatal,
}

type HostResult<T> = Result<T, HostError>;

struct HostCtx {
    shared: Arc<SeqShared>,
    req_tx: Sender<SeqRequest>,
    egui_ctx: eframe::egui::Context,
    project_root: PathBuf,
    started: Instant,
    data_dir: Mutex<PathBuf>,
    /// Mirrors of the wave settings, kept in sync with what Scope2000
    /// actually applied.
    prescaler: Mutex<u16>,
    record_pts: Mutex<u16>,
    tick_hz: u32,
    /// name -> writable (parameter).
    variables: HashMap<String, bool>,
    /// Captures the script still holds, by id. Python releases an id when
    /// its `Capture` object is garbage-collected.
    captures: Mutex<HashMap<u64, CsvSnapshot>>,
    next_capture: AtomicU64,
    /// 1-based script line of the call in flight (0 = unknown).
    line: AtomicU32,
}

impl HostCtx {
    fn value_err(message: impl Into<String>) -> HostError {
        HostError::Script {
            kind: "ValueError",
            message: message.into(),
        }
    }

    /// Record `msg` as THE run error and raise the abort flag: the worker
    /// kills the process instead of replying.
    fn hard_fail(&self, msg: impl Into<String>) -> HostError {
        let msg = msg.into();
        let line = self.line();
        if let Ok(mut st) = self.shared.status.lock()
            && st.error.is_none()
        {
            st.error = Some(msg);
            st.error_line = line;
        }
        self.shared.abort.store(true, Ordering::Relaxed);
        HostError::Fatal
    }

    /// Publish the script line of the call now executing. The Script window
    /// highlights it in the editor while the call runs.
    fn at(&self, line: Option<u32>) {
        let Some(line) = line.filter(|&l| l > 0) else {
            return;
        };
        self.line.store(line, Ordering::Relaxed);
        if let Ok(mut st) = self.shared.status.lock() {
            st.current_line = Some(line);
        }
        self.repaint();
    }

    fn line(&self) -> Option<u32> {
        match self.line.load(Ordering::Relaxed) {
            0 => None,
            n => Some(n),
        }
    }

    fn elapsed(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    /// Abort check + pause gate. Every operation passes through here first.
    fn gate(&self) -> HostResult<()> {
        loop {
            if self.shared.abort.load(Ordering::Relaxed) {
                return Err(HostError::Fatal);
            }
            if !self.shared.pause.load(Ordering::Relaxed) {
                return Ok(());
            }
            std::thread::sleep(POLL);
        }
    }

    fn repaint(&self) {
        self.egui_ctx.request_repaint();
    }

    fn log(&self, level: LogLevel, message: String) {
        let _ = self.req_tx.send(SeqRequest::Log { level, message });
        self.repaint();
    }

    /// Open a new step, closing the previous one.
    fn begin_step(&self, name: &str) {
        let now = self.elapsed();
        let line = self.line();
        if let Ok(mut st) = self.shared.status.lock() {
            if let Some(prev) = st.steps.last_mut() {
                prev.duration = Some(now - prev.started_at);
            }
            st.steps.push(StepRecord {
                name: name.to_string(),
                started_at: now,
                duration: None,
                ops: 0,
                failed: false,
                line,
            });
            let n = st.steps.len();
            drop(st);
            self.log(LogLevel::Notice, format!("Step {n}: {name}"));
        }
        self.repaint();
    }

    /// Steps are optional; ops before the first step land in "(script)".
    fn ensure_step(&self) {
        let empty = self
            .shared
            .status
            .lock()
            .map(|st| st.steps.is_empty())
            .unwrap_or(false);
        if empty {
            self.begin_step("(script)");
        }
    }

    /// Publish the running operation and count it in the current step.
    fn begin_op(&self, label: String, expected: Option<f64>) {
        self.ensure_step();
        if let Ok(mut st) = self.shared.status.lock() {
            if let Some(step) = st.steps.last_mut() {
                step.ops += 1;
            }
            st.current_op = Some(OpProgress {
                label,
                started: Instant::now(),
                expected,
            });
        }
        self.repaint();
    }

    fn end_op(&self) {
        if let Ok(mut st) = self.shared.status.lock() {
            st.current_op = None;
        }
        self.repaint();
    }

    /// Run `f` as one labelled operation.
    fn op<T>(
        &self,
        label: String,
        expected: Option<f64>,
        f: impl FnOnce() -> HostResult<T>,
    ) -> HostResult<T> {
        self.begin_op(label, expected);
        let result = f();
        self.end_op();
        result
    }

    /// Sleep in abort/pause-aware slices.
    fn sleep_s(&self, secs: f64) -> HostResult<()> {
        let deadline = Instant::now() + Duration::from_secs_f64(secs.max(0.0));
        loop {
            self.gate()?;
            let now = Instant::now();
            if now >= deadline {
                return Ok(());
            }
            std::thread::sleep((deadline - now).min(POLL));
        }
    }

    /// Block on a reply channel while staying abortable.
    fn await_reply<T>(
        &self,
        rx: Receiver<Result<T, String>>,
        timeout: Duration,
        what: &str,
    ) -> HostResult<T> {
        let deadline = Instant::now() + timeout;
        loop {
            if self.shared.abort.load(Ordering::Relaxed) {
                return Err(HostError::Fatal);
            }
            match rx.recv_timeout(POLL) {
                Ok(Ok(v)) => return Ok(v),
                Ok(Err(e)) => return Err(self.hard_fail(format!("{what}: {e}"))),
                Err(RecvTimeoutError::Timeout) => {
                    if Instant::now() >= deadline {
                        return Err(self.hard_fail(format!("{what}: timed out")));
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(self.hard_fail(format!("{what}: Scope2000 dropped the request")));
                }
            }
        }
    }

    /// Whether `name` is writable; an unknown name fails the run.
    fn known_var(&self, name: &str) -> HostResult<bool> {
        match self.variables.get(name) {
            Some(&writable) => Ok(writable),
            None => Err(self.hard_fail(format!(
                "unknown variable '{name}' (not in the device's descriptor catalog)"
            ))),
        }
    }

    fn writable_var(&self, name: &str) -> HostResult<()> {
        if self.known_var(name)? {
            Ok(())
        } else {
            Err(self.hard_fail(format!("'{name}' is not a parameter (read-only)")))
        }
    }

    fn read_vars(&self, names: &[String]) -> HostResult<Vec<f64>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let (tx, rx) = channel();
        let _ = self.req_tx.send(SeqRequest::ReadVars {
            names: names.to_vec(),
            reply: tx,
        });
        self.repaint();
        let values = self.await_reply(rx, READ_REPLY_TIMEOUT, "read")?;
        if values.len() != names.len() {
            return Err(self.hard_fail(format!(
                "read: expected {} values, got {}",
                names.len(),
                values.len()
            )));
        }
        Ok(values)
    }

    fn read_var(&self, name: &str) -> HostResult<f64> {
        let values = self.read_vars(&[name.to_string()])?;
        Ok(values[0])
    }

    fn resolve_data_path(&self, filename: &str) -> HostResult<PathBuf> {
        // The name is final: scripts format with f-strings, and a leftover
        // `${...}` would silently become part of the filename.
        if filename.contains("${") {
            return Err(Self::value_err(format!(
                "'{filename}': ${{...}} is not expanded in scripts — build the name with an f-string"
            )));
        }
        if filename.is_empty()
            || filename.contains("..")
            || filename.contains(':')
            || filename.starts_with('/')
            || filename.starts_with('\\')
        {
            return Err(Self::value_err(format!(
                "invalid capture filename '{filename}' (relative paths only, no '..')"
            )));
        }
        // Decimals are common in names (`htm_1.00A`), so "has an extension"
        // would misread them: anything not ending in .csv gets it appended.
        let name = if filename.to_ascii_lowercase().ends_with(".csv") {
            filename.to_string()
        } else {
            format!("{filename}.csv")
        };
        Ok(self.data_dir.lock().unwrap().join(name))
    }

    /// Record length the current settings produce, in seconds.
    fn record_seconds(&self) -> f64 {
        let prescaler = f64::from(*self.prescaler.lock().unwrap());
        let points = f64::from(*self.record_pts.lock().unwrap());
        points * prescaler / f64::from(self.tick_hz.max(1))
    }

    /// Push one wave setting to Scope2000 and adopt what it settled on.
    fn wave_config(
        &self,
        prescaler: Option<u16>,
        points: Option<u16>,
    ) -> HostResult<WaveConfigReply> {
        let (tx, rx) = channel();
        let _ = self.req_tx.send(SeqRequest::WaveConfig {
            prescaler,
            points,
            reply: tx,
        });
        self.repaint();
        let effective: WaveConfigReply =
            self.await_reply(rx, FAST_REPLY_TIMEOUT, "wave settings")?;
        if let Some(asked) = prescaler.filter(|&p| p != effective.prescaler) {
            self.log(
                LogLevel::Warn,
                format!(
                    "[seq] prescaler clamped to {} (asked {asked})",
                    effective.prescaler
                ),
            );
        }
        if let Some(pts) = points.filter(|&pts| pts != effective.points) {
            self.log(
                LogLevel::Warn,
                format!(
                    "[seq] record length clamped to {} points (asked {pts})",
                    effective.points
                ),
            );
        }
        *self.prescaler.lock().unwrap() = effective.prescaler;
        *self.record_pts.lock().unwrap() = effective.points;
        Ok(effective)
    }

    /// Snapshot the wave view as it stands right now.
    ///
    /// This grabs whatever the operator is looking at — same data, same
    /// moment. It never starts a session, never touches a setting and never
    /// waits: *when* to grab is the script's decision, expressed with
    /// `v2k_wait_ms()`. An empty view gives an empty capture.
    fn capture(&self) -> HostResult<Value> {
        self.gate()?;
        let snapshot = self.op("capture (wave view)".to_string(), None, || {
            let (tx, rx) = channel();
            let _ = self.req_tx.send(SeqRequest::Capture { reply: tx });
            self.repaint();
            self.await_reply(rx, FAST_REPLY_TIMEOUT, "capture")
        })?;
        let reply = summarize(&snapshot);
        let id = self.next_capture.fetch_add(1, Ordering::Relaxed);
        self.captures.lock().unwrap().insert(id, snapshot);
        Ok(json!({
            "id": id,
            "samples": reply.samples,
            "duration": reply.duration,
            "stats": reply.stats,
        }))
    }

    fn capture_data(&self, id: u64, channel: Option<&str>) -> HostResult<Value> {
        let captures = self.captures.lock().unwrap();
        let snapshot = captures
            .get(&id)
            .ok_or_else(|| Self::value_err("capture no longer available"))?;
        let values = match channel {
            None => &snapshot.times,
            Some(name) => snapshot
                .channel_names
                .iter()
                .position(|n| n == name)
                .map(|i| &snapshot.values[i])
                .ok_or_else(|| Self::value_err(format!("'{name}' is not in this capture")))?,
        };
        Ok(json!(values))
    }

    /// Write a held capture to `<data_dir>/<filename>.csv`. Plain synchronous
    /// save on this thread — a failed write fails the run loudly.
    fn save_csv(&self, id: u64, filename: &str) -> HostResult<String> {
        self.gate()?;
        let path = self.resolve_data_path(filename)?;
        let label = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| filename.to_string());
        self.op(format!("save {label}"), None, || {
            let captures = self.captures.lock().unwrap();
            let snapshot = captures
                .get(&id)
                .ok_or_else(|| Self::value_err("capture no longer available"))?;
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| self.hard_fail(format!("create {}: {e}", parent.display())))?;
            }
            write_csv_file(&path, snapshot)
                .map_err(|e| self.hard_fail(format!("save_csv {}: {e}", path.display())))
        })?;
        self.log(
            LogLevel::Notice,
            format!("Capture saved: {}", path.display()),
        );
        if let Ok(mut st) = self.shared.status.lock() {
            st.captures += 1;
        }
        Ok(path.to_string_lossy().to_string())
    }

    fn wait_range(&self, name: &str, lo: f64, hi: f64, timeout_s: f64) -> HostResult<bool> {
        self.gate()?;
        self.known_var(name)?;
        self.op(
            format!("wait {name} in [{}, {}]", fmt_num(lo), fmt_num(hi)),
            Some(timeout_s),
            || {
                let deadline = Instant::now() + Duration::from_secs_f64(timeout_s.max(0.0));
                loop {
                    self.gate()?;
                    let v = self.read_var(name)?;
                    if v >= lo && v <= hi {
                        return Ok(true);
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        return Ok(false);
                    }
                    let wait = (deadline - now).min(WAIT_RANGE_POLL);
                    self.sleep_s(wait.as_secs_f64())?;
                }
            },
        )
    }

    fn confirm(&self, message: &str) -> HostResult<()> {
        self.gate()?;
        let result = self.op(format!("waiting for confirmation: {message}"), None, || {
            let (tx, rx) = channel();
            if let Ok(mut st) = self.shared.status.lock() {
                st.pending_confirm = Some(message.to_string());
            }
            let _ = self.req_tx.send(SeqRequest::Confirm { reply: tx });
            self.repaint();
            // No timeout: the operator decides when to continue.
            loop {
                if self.shared.abort.load(Ordering::Relaxed) {
                    return Err(HostError::Fatal);
                }
                match rx.recv_timeout(POLL) {
                    Ok(true) => return Ok(()),
                    Ok(false) => return Err(self.hard_fail("aborted at v2k_confirm()")),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => {
                        return Err(self.hard_fail("v2k_confirm(): Scope2000 dropped the request"));
                    }
                }
            }
        });
        if let Ok(mut st) = self.shared.status.lock() {
            st.pending_confirm = None;
        }
        result
    }

    /// Service one API request.
    fn dispatch(&self, op: &str, args: &Value) -> HostResult<Value> {
        match op {
            // ---- Flow / progress ----
            "step" => {
                self.begin_step(&arg_str(args, "name")?);
                Ok(Value::Null)
            }
            "wait_ms" => {
                let ms = arg_f64(args, "ms")?;
                self.gate()?;
                self.op(
                    format!("wait {} ms", fmt_num(ms)),
                    Some(ms / 1000.0),
                    || self.sleep_s(ms / 1000.0),
                )?;
                Ok(Value::Null)
            }
            "elapsed_s" => Ok(json!(self.elapsed())),
            "confirm" => self
                .confirm(&arg_str(args, "message")?)
                .map(|()| Value::Null),
            "abort" => Err(self.hard_fail(format!("v2k_abort(): {}", arg_str(args, "message")?))),
            "fail" => Err(self.hard_fail(arg_str(args, "message")?)),
            "on_abort" => {
                self.gate()?;
                let mut sequence = Vec::new();
                for pair in args
                    .get("writes")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let name = pair.get(0).and_then(Value::as_str).unwrap_or_default();
                    let value = pair.get(1).and_then(Value::as_f64).unwrap_or(f64::NAN);
                    self.writable_var(name)?;
                    sequence.push((name.to_string(), value));
                }
                self.op(format!("on_abort: {} writes", sequence.len()), None, || {
                    let _ = self.req_tx.send(SeqRequest::SetAbortSequence(sequence));
                    Ok(())
                })?;
                Ok(Value::Null)
            }

            // ---- Device state ----
            "connected" => Ok(json!(
                self.shared.status.lock().is_ok_and(|st| st.board_connected)
            )),
            "system_running" => Ok(json!(
                self.shared.status.lock().is_ok_and(|st| st.system_running)
            )),

            // ---- Variables ----
            "var" => {
                self.gate()?;
                let writable = self.known_var(&arg_str(args, "name")?)?;
                Ok(json!({ "writable": writable }))
            }
            "write" => {
                let name = arg_str(args, "name")?;
                let value = arg_f64(args, "value")?;
                self.gate()?;
                self.writable_var(&name)?;
                self.op(format!("write {name} = {}", fmt_num(value)), None, || {
                    let (tx, rx) = channel();
                    let _ = self.req_tx.send(SeqRequest::WriteVar {
                        name: name.clone(),
                        value,
                        reply: tx,
                    });
                    self.repaint();
                    self.await_reply(rx, FAST_REPLY_TIMEOUT, "write")
                })?;
                Ok(Value::Null)
            }
            "read" => {
                let name = arg_str(args, "name")?;
                self.gate()?;
                self.known_var(&name)?;
                let v = self.op(format!("read {name}"), None, || self.read_var(&name))?;
                Ok(json!(v))
            }
            "read_many" => {
                let names = arg_str_list(args, "names")?;
                self.gate()?;
                for name in &names {
                    self.known_var(name)?;
                }
                let label = match names.as_slice() {
                    [] => "read 0 vars".to_string(),
                    [only] => format!("read {only}"),
                    many => format!("read {} vars", many.len()),
                };
                let values = self.op(label, None, || self.read_vars(&names))?;
                Ok(json!(values))
            }
            "wait_range_ms" => {
                let name = arg_str(args, "name")?;
                let (lo, hi) = (arg_f64(args, "lo")?, arg_f64(args, "hi")?);
                let timeout_s = arg_f64(args, "timeout_ms")? / 1000.0;
                Ok(json!(self.wait_range(&name, lo, hi, timeout_s)?))
            }

            // ---- Wave capture ----
            "wave_prescaler" => {
                let prescaler = arg_f64(args, "prescaler")?;
                if !(1.0..=10_000.0).contains(&prescaler) {
                    return Err(Self::value_err(
                        "v2k_wave_prescaler: expects 1..=10000 (control ticks per sample)",
                    ));
                }
                self.gate()?;
                let effective =
                    self.op(format!("prescaler {}", fmt_num(prescaler)), None, || {
                        self.wave_config(Some(prescaler as u16), None)
                    })?;
                self.log(
                    LogLevel::Info,
                    format!(
                        "[seq] sample period = {} µs, record = {} s",
                        fmt_num(effective.sample_period_s * 1e6),
                        fmt_num(self.record_seconds())
                    ),
                );
                Ok(Value::Null)
            }
            "wave_record_pts" => {
                let pts = arg_f64(args, "points")?;
                if !(1.0..=65_535.0).contains(&pts) {
                    return Err(Self::value_err(
                        "v2k_wave_record_pts: expects 1..=65535 (samples per record)",
                    ));
                }
                self.gate()?;
                self.op(format!("record length {} pts", fmt_num(pts)), None, || {
                    self.wave_config(None, Some(pts as u16))
                })?;
                self.log(
                    LogLevel::Info,
                    format!("[seq] record = {} s", fmt_num(self.record_seconds())),
                );
                Ok(Value::Null)
            }
            "capture" => self.capture(),
            "capture_data" => self.capture_data(
                arg_u64(args, "id")?,
                args.get("channel").and_then(Value::as_str),
            ),
            "save_csv" => Ok(json!(
                self.save_csv(arg_u64(args, "id")?, &arg_str(args, "name")?)?
            )),

            // ---- Data output ----
            "set_data_dir" => {
                let p = PathBuf::from(arg_str(args, "path")?);
                self.gate()?;
                let resolved = if p.is_absolute() {
                    p
                } else {
                    self.project_root.join(p)
                };
                self.op(format!("data dir → {}", resolved.display()), None, || {
                    *self.data_dir.lock().unwrap() = resolved;
                    Ok(())
                })?;
                Ok(Value::Null)
            }
            "data_dir" => Ok(json!(self.data_dir.lock().unwrap().to_string_lossy())),
            "log_run" => {
                self.gate()?;
                let fields: Vec<(String, String)> = args
                    .get("fields")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .map(|pair| {
                        let key = pair.get(0).and_then(Value::as_str).unwrap_or_default();
                        let text = match pair.get(1) {
                            Some(Value::String(s)) => s.clone(),
                            Some(v) => v.as_f64().map(fmt_num).unwrap_or_else(|| v.to_string()),
                            None => String::new(),
                        };
                        (key.to_string(), text)
                    })
                    .collect();
                let dir = self.data_dir.lock().unwrap().clone();
                let id = self.op(
                    format!("run_log += 1 row ({} fields)", fields.len()),
                    None,
                    || {
                        append_run_log(&dir, &fields)
                            .map_err(|e| self.hard_fail(format!("v2k_log_run: {e}")))
                    },
                )?;
                Ok(json!(id))
            }
            other => Err(HostError::Script {
                kind: "RuntimeError",
                message: format!("unknown Scope2000 operation '{other}'"),
            }),
        }
    }
}

// ---- Request arguments (the API module has already type-checked them) ----

fn bad_arg(key: &str) -> HostError {
    HostError::Script {
        kind: "TypeError",
        message: format!("missing or invalid argument '{key}'"),
    }
}

fn arg_str(args: &Value, key: &str) -> HostResult<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| bad_arg(key))
}

fn arg_str_list(args: &Value, key: &str) -> HostResult<Vec<String>> {
    let items = args
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| bad_arg(key))?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(s) = item.as_str() else {
            return Err(bad_arg(key));
        };
        out.push(s.to_string());
    }
    Ok(out)
}

fn arg_f64(args: &Value, key: &str) -> HostResult<f64> {
    args.get(key)
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .ok_or_else(|| bad_arg(key))
}

fn arg_u64(args: &Value, key: &str) -> HostResult<u64> {
    args.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| bad_arg(key))
}

/// Per-channel statistics of a capture, plus its measured length.
struct CaptureSummary {
    samples: usize,
    duration: f64,
    /// name -> [min, max, mean]; null entries for an empty channel.
    stats: serde_json::Map<String, Value>,
}

fn summarize(snapshot: &CsvSnapshot) -> CaptureSummary {
    let mut stats = serde_json::Map::new();
    for (name, values) in snapshot.channel_names.iter().zip(&snapshot.values) {
        let entry = if values.is_empty() {
            json!([null, null, null])
        } else {
            let (mut min, mut max, mut sum) = (f64::INFINITY, f64::NEG_INFINITY, 0.0);
            for &v in values {
                min = min.min(v);
                max = max.max(v);
                sum += v;
            }
            json!([min, max, sum / values.len() as f64])
        };
        stats.insert(name.clone(), entry);
    }
    let duration = match (snapshot.times.first(), snapshot.times.last()) {
        (Some(first), Some(last)) => last - first,
        _ => 0.0,
    };
    CaptureSummary {
        samples: snapshot.times.len(),
        duration,
        stats,
    }
}

fn fmt_num(v: f64) -> String {
    if v == v.trunc() && v.abs() < 1e12 {
        format!("{}", v as i64)
    } else {
        format!("{v:.6}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string()
    }
}

// ---- Run-log CSV ----

fn csv_escape(field: &str) -> String {
    if field.contains(',') || field.contains('"') || field.contains('\n') {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}

/// Append one row to `<data_dir>/run_log.csv`, creating it (with a header)
/// on first use. Keys must stay consistent across the whole file.
fn append_run_log(dir: &PathBuf, fields: &[(String, String)]) -> Result<usize, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let path = dir.join("run_log.csv");
    let keys: Vec<&str> = fields.iter().map(|(k, _)| k.as_str()).collect();

    let (run_id, existing) = if path.exists() {
        let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let mut lines = text.lines();
        let header = lines.next().unwrap_or("");
        let expected: Vec<&str> = header.split(',').skip(2).collect();
        if expected != keys {
            return Err(format!(
                "run_log.csv columns are {expected:?} but v2k_log_run() got {keys:?} — \
                 keep fields identical for the whole file"
            ));
        }
        (lines.count() + 1, true)
    } else {
        (1, false)
    };

    let mut out = String::new();
    if !existing {
        out.push_str("run_id,time");
        for k in &keys {
            out.push(',');
            out.push_str(&csv_escape(k));
        }
        out.push('\n');
    }
    out.push_str(&format!(
        "{run_id},{}",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
    ));
    for (_, v) in fields {
        out.push(',');
        out.push_str(&csv_escape(v));
    }
    out.push('\n');

    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| e.to_string())?;
    file.write_all(out.as_bytes()).map_err(|e| e.to_string())?;
    Ok(run_id)
}

// ---- Worker ----

/// Spawn the worker thread. The caller must have set
/// `shared.status.state = Running` already (so the UI can't double-start).
pub fn spawn_worker(params: RunParams) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("sequencer".into())
        .spawn(move || run_worker(params))
        .expect("spawn sequencer worker")
}

fn run_worker(params: RunParams) {
    let shared = Arc::clone(&params.shared);
    let egui_ctx = params.egui_ctx.clone();

    let ctx = HostCtx {
        shared: Arc::clone(&params.shared),
        req_tx: params.req_tx.clone(),
        egui_ctx: params.egui_ctx.clone(),
        project_root: params.project_root.clone(),
        started: Instant::now(),
        data_dir: Mutex::new(params.data_dir.clone()),
        prescaler: Mutex::new(params.initial_prescaler.max(1)),
        record_pts: Mutex::new(params.initial_points.max(1)),
        tick_hz: params.tick_hz,
        variables: params.variables.iter().cloned().collect(),
        captures: Mutex::new(HashMap::new()),
        next_capture: AtomicU64::new(1),
        line: AtomicU32::new(0),
    };
    if let Ok(mut st) = shared.status.lock() {
        st.started = Some(ctx.started);
    }

    let error = run_process(&ctx, &params).err();

    let total = ctx.elapsed();
    let mut final_error: Option<String> = None;
    if let Ok(mut st) = shared.status.lock() {
        if let Some(step) = st.steps.last_mut()
            && step.duration.is_none()
        {
            step.duration = Some(total - step.started_at);
        }
        st.current_op = None;
        st.pending_confirm = None;
        st.current_line = None;
        st.total = Some(total);
        // The first recorded error is the cause; later ones are fallout.
        let msg = st.error.clone().or(error);
        if let Some(msg) = msg {
            st.error = Some(msg.clone());
            if st.error_line.is_none() {
                st.error_line = ctx.line();
            }
            if let Some(step) = st.steps.last_mut() {
                step.failed = true;
            }
            st.state = SeqState::Finished { ok: false };
            final_error = Some(msg);
        } else {
            st.state = SeqState::Finished { ok: true };
        }
    }

    match final_error {
        Some(msg) => ctx.log(LogLevel::Error, format!("Run failed: {msg}")),
        None => ctx.log(
            LogLevel::Notice,
            format!("Run finished in {}", fmt_duration(total)),
        ),
    }
    egui_ctx.request_repaint();
}

/// Start the script and service it until it exits or the run aborts.
/// `Err` carries a failure that was not recorded through `hard_fail`.
fn run_process(ctx: &HostCtx, params: &RunParams) -> Result<(), String> {
    let files = crate::python::write_runtime_files(
        &params.runtime_dir,
        &[
            ("bootstrap.py", crate::python::BOOTSTRAP_PY),
            ("v2k.py", API_SOURCE),
        ],
    )
    .map_err(|e| format!("cannot write {}: {e}", params.runtime_dir.display()))?;
    let launch = ScriptLaunch {
        python: params.python.clone(),
        bootstrap: files[0].clone(),
        api_module: API_MODULE.to_string(),
        api_path: files[1].clone(),
        script: params.script_path.clone(),
        cwd: params.project_root.clone(),
    };
    let mut process = ScriptProcess::spawn(&launch)
        .map_err(|e| format!("cannot start Python ({}): {e}", params.python.display()))?;

    let mut stderr_tail: Vec<String> = Vec::new();
    loop {
        if ctx.shared.abort.load(Ordering::Relaxed) {
            break;
        }
        let incoming = match process.recv_timeout(POLL) {
            Ok(incoming) => incoming,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        match incoming {
            Incoming::Message(msg) => {
                if !service_message(ctx, &mut process, &msg) {
                    break;
                }
            }
            Incoming::Stderr(line) => {
                ctx.log(LogLevel::Warn, format!("[python] {line}"));
                stderr_tail.push(line);
                if stderr_tail.len() > STDERR_TAIL {
                    stderr_tail.remove(0);
                }
            }
            Incoming::Closed => break,
        }
    }

    if ctx.shared.abort.load(Ordering::Relaxed) {
        process.kill();
        process.wait();
        return Err("aborted".into());
    }
    let status = process.wait();
    // Late stderr (a crash report) arrives after stdout closed.
    while let Ok(incoming) = process.recv_timeout(Duration::from_millis(100)) {
        if let Incoming::Stderr(line) = incoming {
            ctx.log(LogLevel::Warn, format!("[python] {line}"));
            stderr_tail.push(line);
        }
    }
    match status {
        Some(status) if status.success() => Ok(()),
        Some(status) => {
            let detail = stderr_tail
                .last()
                .map(|l| format!(": {l}"))
                .unwrap_or_default();
            Err(format!("Python exited with {status}{detail}"))
        }
        None => Err("lost the Python process".into()),
    }
}

/// Handle one message from the script. Returns false when the run is over.
fn service_message(ctx: &HostCtx, process: &mut ScriptProcess, msg: &Value) -> bool {
    let op = msg.get("op").and_then(Value::as_str).unwrap_or_default();
    let line = msg.get("line").and_then(Value::as_u64).map(|l| l as u32);

    let Some(id) = msg.get("id").cloned() else {
        // Notifications: console output and the final failure report.
        match op {
            "log" => {
                ctx.at(line);
                let text = msg.get("text").and_then(Value::as_str).unwrap_or_default();
                let level = match msg.get("level").and_then(Value::as_str) {
                    Some("notice") => LogLevel::Notice,
                    Some("warn") => LogLevel::Warn,
                    _ => LogLevel::Info,
                };
                ctx.log(level, format!("[script] {text}"));
            }
            "fail" => {
                let message = msg
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("script failed");
                if let Ok(mut st) = ctx.shared.status.lock()
                    && st.error.is_none()
                {
                    st.error = Some(message.to_string());
                    st.error_line = line.or(ctx.line());
                }
                if let Some(trace) = msg.get("trace").and_then(Value::as_str) {
                    for text in trace.lines().filter(|l| !l.trim().is_empty()) {
                        ctx.log(LogLevel::Error, format!("[script] {text}"));
                    }
                }
            }
            _ => {}
        }
        return true;
    };

    if let Some(released) = msg.get("release").and_then(Value::as_array) {
        let mut captures = ctx.captures.lock().unwrap();
        for handle in released.iter().filter_map(Value::as_u64) {
            captures.remove(&handle);
        }
    }
    ctx.at(line);
    let args = msg.get("args").cloned().unwrap_or(Value::Null);
    let reply = match ctx.dispatch(op, &args) {
        Ok(value) => json!({ "id": id, "ok": value }),
        Err(HostError::Script { kind, message }) => {
            json!({ "id": id, "err": message, "type": kind })
        }
        Err(HostError::Fatal) => return false,
    };
    process.send(&reply).is_ok()
}

pub fn fmt_duration(secs: f64) -> String {
    let s = secs.max(0.0);
    let m = (s / 60.0).floor() as u64;
    if m == 0 {
        format!("{s:.1} s")
    } else {
        format!("{m}:{:04.1}", s - (m as f64) * 60.0)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;
    use std::sync::atomic::AtomicUsize;

    use super::*;

    /// An interpreter for the tests: `SCRIPT_RUNNER_TEST_PYTHON`, else the
    /// newest supported one on this machine. None skips the Python tests.
    fn test_python() -> Option<PathBuf> {
        static PYTHON: OnceLock<Option<PathBuf>> = OnceLock::new();
        PYTHON
            .get_or_init(|| {
                if let Some(path) = std::env::var_os("SCRIPT_RUNNER_TEST_PYTHON") {
                    return Some(PathBuf::from(path));
                }
                crate::python::discovery::discover(None)
                    .into_iter()
                    .find(|i| i.supported())
                    .map(|i| i.executable)
            })
            .clone()
    }

    const TEST_TICK_HZ: u32 = 10_000;

    /// Minimal stand-in for the GUI request pump: answers reads with 1.0,
    /// captures with a two-sample snapshot of `iq_ref`, and acks everything
    /// else. Console lines and written values are collected for assertions.
    fn spawn_pump(
        rx: Receiver<SeqRequest>,
        logs: Arc<Mutex<Vec<String>>>,
        writes: Arc<Mutex<Vec<(String, f64)>>>,
    ) {
        std::thread::spawn(move || {
            let (mut prescaler, mut points) = (1u16, 1000u16);
            while let Ok(req) = rx.recv() {
                match req {
                    SeqRequest::ReadVars { names, reply } => {
                        let _ = reply.send(Ok(vec![1.0; names.len()]));
                    }
                    SeqRequest::WriteVar { name, value, reply } => {
                        writes.lock().unwrap().push((name, value));
                        let _ = reply.send(Ok(()));
                    }
                    SeqRequest::WaveConfig {
                        prescaler: p,
                        points: pts,
                        reply,
                    } => {
                        prescaler = p.unwrap_or(prescaler);
                        points = pts.unwrap_or(points);
                        let _ = reply.send(Ok(WaveConfigReply {
                            prescaler,
                            points,
                            sample_period_s: f64::from(prescaler) / f64::from(TEST_TICK_HZ),
                        }));
                    }
                    SeqRequest::Capture { reply } => {
                        let _ = reply.send(Ok(CsvSnapshot {
                            dataframe_vars: Vec::new(),
                            channel_names: vec!["iq_ref".into()],
                            times: vec![0.0, 0.001],
                            values: vec![vec![0.5, 1.5]],
                        }));
                    }
                    SeqRequest::Confirm { reply } => {
                        let _ = reply.send(true);
                    }
                    SeqRequest::Log { message, .. } => logs.lock().unwrap().push(message),
                    SeqRequest::SetAbortSequence(_) => {}
                }
            }
        });
    }

    struct TestRun {
        shared: Arc<SeqShared>,
        logs: Arc<Mutex<Vec<String>>>,
        writes: Arc<Mutex<Vec<(String, f64)>>>,
        dir: PathBuf,
    }

    impl TestRun {
        fn state(&self) -> SeqState {
            self.shared.status.lock().unwrap().state
        }

        /// Console lines reach the pump thread asynchronously; give the last
        /// ones a moment to arrive.
        fn logged(&self, pred: impl Fn(&str) -> bool) -> bool {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                if self.logs.lock().unwrap().iter().any(|l| pred(l)) {
                    return true;
                }
                if Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        fn error(&self) -> String {
            self.shared
                .status
                .lock()
                .unwrap()
                .error
                .clone()
                .unwrap_or_default()
        }
    }

    /// Start `script`; None when no Python is available (test skipped).
    fn start(script: &str) -> Option<(TestRun, std::thread::JoinHandle<()>)> {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let Some(python) = test_python() else {
            eprintln!(
                "no Python {}.{}+ found — skipping",
                crate::python::discovery::MIN_VERSION.0,
                crate::python::discovery::MIN_VERSION.1
            );
            return None;
        };
        let shared = Arc::new(SeqShared::new());
        shared.status.lock().unwrap().state = SeqState::Running;
        let (req_tx, req_rx) = channel();
        let logs = Arc::new(Mutex::new(Vec::new()));
        let writes = Arc::new(Mutex::new(Vec::new()));
        spawn_pump(req_rx, Arc::clone(&logs), Arc::clone(&writes));
        // Own directory per run: captures and run_log must not collide.
        let dir = std::env::temp_dir().join(format!(
            "scope2000_seq_test_{}_{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let script_path = dir.join("script.py");
        std::fs::write(&script_path, script).unwrap();
        let handle = spawn_worker(RunParams {
            python,
            runtime_dir: dir.join("runtime"),
            script_path,
            shared: Arc::clone(&shared),
            req_tx,
            egui_ctx: eframe::egui::Context::default(),
            project_root: dir.clone(),
            data_dir: dir.join("captures"),
            initial_prescaler: 1,
            initial_points: 1000,
            tick_hz: TEST_TICK_HZ,
            variables: vec![
                ("iq_ref".into(), true),
                ("mode".into(), true),
                ("v2k_adc.voltage.vt1".into(), false),
            ],
        });
        Some((
            TestRun {
                shared,
                logs,
                writes,
                dir,
            },
            handle,
        ))
    }

    fn run(script: &str) -> Option<TestRun> {
        let (run, handle) = start(script)?;
        handle.join().unwrap();
        Some(run)
    }

    #[test]
    fn steps_are_timed_and_captures_counted() {
        let script = r#"
iq = v2k_var("iq_ref")
v2k_step("settle")
iq.write(0.5)
v2k_wait_ms(50)
v2k_step("record")
v2k_wave_prescaler(10)
v2k_wave_record_pts(2000)
c = v2k_capture()
if c[iq].max() <= 1.0:
    v2k_abort("gate")
c.save_csv("unit_capture")
"#;
        let Some(run) = run(script) else { return };
        assert_eq!(
            run.state(),
            SeqState::Finished { ok: true },
            "{}",
            run.error()
        );
        let st = run.shared.status.lock().unwrap();
        assert_eq!(st.steps.len(), 2);
        assert_eq!(st.steps[0].name, "settle");
        assert!(st.steps[0].duration.unwrap() >= 0.05);
        assert_eq!(st.captures, 1);
        assert!(run.dir.join("captures").join("unit_capture.csv").is_file());
        drop(st);
        // 10 ticks at 10 kHz = 1 ms per sample; 2000 points = 2 s.
        assert!(
            run.logged(|l| l == "[seq] record = 2 s"),
            "{:?}",
            run.logs.lock().unwrap()
        );
    }

    /// Filenames are plain Python strings: f-strings format script values,
    /// and a leftover `${...}` template is refused instead of being written
    /// into the filename.
    #[test]
    fn save_csv_takes_f_strings_and_refuses_templates() {
        let script = r#"
iq = v2k_var("iq_ref")
c = v2k_capture()
r = 3
p = c.save_csv(f"ladder_{iq.read():.2f}A_r{r}")
if not p.endswith("ladder_1.00A_r3.csv"):
    v2k_abort("f-string name wrong: " + p)
try:
    c.save_csv("ladder_${iq_ref:.1f}")
except ValueError as e:
    print("refused:", e)
else:
    v2k_abort("template accepted")
"#;
        let Some(run) = run(script) else { return };
        assert_eq!(
            run.state(),
            SeqState::Finished { ok: true },
            "{}",
            run.error()
        );
        assert_eq!(run.shared.status.lock().unwrap().captures, 1);
        assert!(run.logged(|l| l.contains("refused:")));
    }

    #[test]
    fn on_abort_takes_writable_handles_only() {
        let Some(ok) = run(r#"v2k_on_abort([(v2k_var("iq_ref"), 0.0)])"#) else {
            return;
        };
        assert_eq!(
            ok.state(),
            SeqState::Finished { ok: true },
            "{}",
            ok.error()
        );

        let Some(bad) = run(r#"v2k_on_abort([("iq_ref", 0.0)])"#) else {
            return;
        };
        assert_eq!(bad.state(), SeqState::Finished { ok: false });
        assert!(bad.error().contains("v2k_var"), "{}", bad.error());

        let Some(ro) = run(r#"v2k_on_abort([(v2k_var("v2k_adc.voltage.vt1"), 0.0)])"#) else {
            return;
        };
        assert_eq!(ro.state(), SeqState::Finished { ok: false });
        assert!(ro.error().contains("read-only"), "{}", ro.error());
    }

    /// Only parameters are writable; writing anything else fails the run on
    /// that line and never reaches the device.
    #[test]
    fn writing_a_read_only_variable_fails_the_run() {
        let script = "vt = v2k_var(\"v2k_adc.voltage.vt1\")\nif vt.writable:\n    v2k_abort(\"flag\")\nvt.write(1.0)\n";
        let Some(run) = run(script) else { return };
        assert_eq!(run.state(), SeqState::Finished { ok: false });
        assert!(run.error().contains("not a parameter"), "{}", run.error());
        assert_eq!(run.shared.status.lock().unwrap().error_line, Some(4));
        assert!(run.writes.lock().unwrap().is_empty());
    }

    /// The editor highlight needs a line for the running step and for the
    /// failure, taken from the calling line in the script.
    #[test]
    fn steps_and_failures_carry_script_lines() {
        let script =
            "v2k_step(\"one\")\nv2k_var(\"iq_ref\").write(0.0)\nv2k_abort(\"stop here\")\n";
        let Some(run) = run(script) else { return };
        let st = run.shared.status.lock().unwrap();
        assert_eq!(st.steps[0].line, Some(1));
        assert_eq!(st.error_line, Some(3));
        assert!(st.error.as_deref().unwrap().contains("stop here"));
        assert!(st.current_line.is_none(), "cleared when the run ends");
    }

    /// An unknown name fails on the v2k_var() line, before anything is written.
    #[test]
    fn run_rejects_unknown_variables() {
        let Some(run) = run("x = 1\nv2k_var(\"nope\").write(0.0)\n") else {
            return;
        };
        assert_eq!(run.state(), SeqState::Finished { ok: false });
        assert!(run.error().contains("unknown variable"));
        assert_eq!(run.shared.status.lock().unwrap().error_line, Some(2));
        assert!(run.writes.lock().unwrap().is_empty());
    }

    #[test]
    fn uncaught_exceptions_fail_on_their_line() {
        let Some(run) = run("x = 1\n\ny = x / 0\n") else {
            return;
        };
        assert_eq!(run.state(), SeqState::Finished { ok: false });
        assert!(run.error().contains("ZeroDivisionError"), "{}", run.error());
        assert_eq!(run.shared.status.lock().unwrap().error_line, Some(3));
    }

    #[test]
    fn print_reaches_the_console() {
        let Some(run) = run("print('hello', 42)\nv2k_notice('done')\n") else {
            return;
        };
        assert_eq!(
            run.state(),
            SeqState::Finished { ok: true },
            "{}",
            run.error()
        );
        assert!(
            run.logged(|l| l == "[script] hello 42"),
            "{:?}",
            run.logs.lock().unwrap()
        );
        assert!(
            run.logged(|l| l == "[script] done"),
            "{:?}",
            run.logs.lock().unwrap()
        );
    }

    #[test]
    fn abort_interrupts_a_wait_quickly() {
        let Some((run, handle)) = start("v2k_wait_ms(60000)") else {
            return;
        };
        let started = Instant::now();
        std::thread::sleep(Duration::from_millis(800));
        run.shared.abort.store(true, Ordering::Relaxed);
        handle.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(run.state(), SeqState::Finished { ok: false });
    }

    /// No API call, no cooperation: the process is ended from outside.
    #[test]
    fn abort_interrupts_a_pure_python_loop() {
        let Some((run, handle)) = start("while True:\n    pass\n") else {
            return;
        };
        std::thread::sleep(Duration::from_millis(800));
        let started = Instant::now();
        run.shared.abort.store(true, Ordering::Relaxed);
        handle.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(run.state(), SeqState::Finished { ok: false });
    }

    #[test]
    fn abort_is_not_catchable_by_the_script() {
        // Even a bare except around v2k_abort() must not keep the run alive.
        let script = r#"
try:
    v2k_abort("gate")
except:
    pass
v2k_wait_ms(100)
print("still running")
"#;
        let Some(run) = run(script) else { return };
        assert_eq!(run.state(), SeqState::Finished { ok: false });
        assert!(run.error().contains("gate"));
        assert!(!run.logged(|l| l.contains("still running")));
    }

    /// Stats are read polars-style off the returned Capture; asking for a
    /// variable that was not captured aborts the run.
    #[test]
    fn capture_stats_answer_polars_style_and_validate_channels() {
        let script = r#"
iq = v2k_var("iq_ref")
c = v2k_capture()
if c[iq].min() != 0.5: v2k_abort("min wrong")
if c[iq].max() != 1.5: v2k_abort("max wrong")
if c[iq].mean() != 1.0: v2k_abort("mean wrong")
if c.samples != 2: v2k_abort("samples wrong")
if c[iq].values() != [0.5, 1.5]: v2k_abort("values wrong")
if c.times() != [0.0, 0.001]: v2k_abort("times wrong")
c[v2k_var("mode")].max()
"#;
        let Some(run) = run(script) else { return };
        assert_eq!(run.state(), SeqState::Finished { ok: false });
        assert!(
            run.error().contains("not a capture channel"),
            "{}",
            run.error()
        );
    }

    #[test]
    fn log_run_appends_rows_with_a_fixed_header() {
        let script = r#"
for r in range(2):
    v2k_log_run(level=7, mode="ladder", iq=0.25)
"#;
        let Some(run) = run(script) else { return };
        assert_eq!(
            run.state(),
            SeqState::Finished { ok: true },
            "{}",
            run.error()
        );
        let text = std::fs::read_to_string(run.dir.join("captures").join("run_log.csv")).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "run_id,time,level,mode,iq");
        assert!(lines[2].starts_with("2,") && lines[2].ends_with(",7,ladder,0.25"));
    }

    // ---- Static check (python::check with this API) ----

    fn check(source: &str, names: &[&str]) -> Option<Vec<crate::python::check::ScriptIssue>> {
        let python = test_python()?;
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "scope2000_check_test_{}_{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let files =
            crate::python::write_runtime_files(&dir, &[("checker.py", crate::python::CHECKER_PY)])
                .unwrap();
        let spec = crate::python::check::CheckSpec {
            api_source: API_SOURCE,
            prefix: API_PREFIX,
            var_function: VAR_FUNCTION,
            filename_functions: FILENAME_FUNCTIONS,
        };
        let names: Vec<String> = names.iter().map(|s| s.to_string()).collect();
        Some(
            crate::python::check::check_script(&python, &files[0], &spec, source, Some(&names))
                .unwrap(),
        )
    }

    /// The shipped template must stay valid against the names it documents.
    #[test]
    fn shipped_example_script_checks_clean() {
        let names = [
            "iq_ref",
            "id_ref",
            "iq_fb",
            "speed_fb",
            "v2k_adc.voltage.vt1",
        ];
        let script = include_str!("../../scripts/example_iq_ladder.py");
        let Some(issues) = check(script, &names) else {
            return;
        };
        assert_eq!(issues, Vec::new());
    }

    #[test]
    fn check_reports_names_typos_templates_and_sleep() {
        use crate::python::check::Severity;
        let script = r#"import time
iq = v2k_var("iq_ref")
bad = v2k_var("iq_refX")
v2k_wiat_ms(10)
c = v2k_capture()
c.save_csv("x_${iq_ref:.2f}")
level = 7
c.save_csv(f"x_${level}A")
time.sleep(1)
name = "computed"
v2k_var(name)
"#;
        let Some(issues) = check(script, &["iq_ref"]) else {
            return;
        };
        let at = |line: u32| {
            issues
                .iter()
                .find(|i| i.line == line)
                .map(|i| (i.severity, i.message.as_str()))
        };
        assert!(
            matches!(at(3), Some((Severity::Error, m)) if m.contains("unknown variable 'iq_refX'")),
            "{issues:?}"
        );
        assert!(
            matches!(at(4), Some((Severity::Error, m)) if m.contains("unknown function 'v2k_wiat_ms'")),
            "{issues:?}"
        );
        assert!(
            matches!(at(6), Some((Severity::Error, m)) if m.contains("f-string")),
            "{issues:?}"
        );
        assert!(
            matches!(at(8), Some((Severity::Error, m)) if m.contains("'$'")),
            "{issues:?}"
        );
        assert!(
            matches!(at(9), Some((Severity::Warning, m)) if m.contains("v2k_wait_ms")),
            "{issues:?}"
        );
        // Computed names are never reported.
        assert_eq!(issues.len(), 5, "{issues:?}");
    }

    #[test]
    fn v2k_read_batches_handles_in_one_request_and_supports_sequences_and_dicts() {
        let Some(python) = test_python() else {
            return;
        };
        let shared = Arc::new(SeqShared::new());
        shared.status.lock().unwrap().state = SeqState::Running;
        let (req_tx, req_rx) = channel();
        let batches: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(Vec::new()));
        let batches_pump = Arc::clone(&batches);
        std::thread::spawn(move || {
            while let Ok(req) = req_rx.recv() {
                match req {
                    SeqRequest::ReadVars { names, reply } => {
                        batches_pump.lock().unwrap().push(names.clone());
                        let values = names
                            .iter()
                            .map(|n| match n.as_str() {
                                "iq_ref" => 1.5,
                                "mode" => 2.0,
                                "speed_fb" => 50.0,
                                _ => 0.0,
                            })
                            .collect();
                        let _ = reply.send(Ok(values));
                    }
                    SeqRequest::WriteVar { reply, .. } => {
                        let _ = reply.send(Ok(()));
                    }
                    SeqRequest::Log { .. } | SeqRequest::SetAbortSequence(_) => {}
                    SeqRequest::Capture { reply } => {
                        let _ = reply.send(Err("unused".into()));
                    }
                    SeqRequest::WaveConfig { reply, .. } => {
                        let _ = reply.send(Err("unused".into()));
                    }
                    SeqRequest::Confirm { reply } => {
                        let _ = reply.send(true);
                    }
                }
            }
        });

        let dir = std::env::temp_dir().join(format!("scope2000_seq_batch_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let script_path = dir.join("script.py");
        let script = r#"
a = v2k_var("iq_ref")
m = v2k_var("mode")
f = v2k_var("speed_fb")

assert v2k_read([a, m, f, a]) == [1.5, 2.0, 50.0, 1.5]
assert v2k_read(f, a) == [50.0, 1.5]
assert v2k_read(x for x in (m, f)) == [2.0, 50.0]
assert v2k_read(a) == [1.5]
assert v2k_read({"iq": a, "speed": f}) == {"iq": 1.5, "speed": 50.0}
assert v2k_read([]) == []
assert v2k_read({}) == {}
assert a.read() == 1.5

for bad in (lambda: v2k_read(), lambda: v2k_read("iq_ref"), lambda: v2k_read(["iq_ref"]), lambda: v2k_read({"a": "iq_ref"})):
    try:
        bad()
        raise AssertionError("expected TypeError")
    except TypeError:
        pass
"#;
        std::fs::write(&script_path, script).unwrap();
        let handle = spawn_worker(RunParams {
            python,
            runtime_dir: dir.join("runtime"),
            script_path,
            shared: Arc::clone(&shared),
            req_tx,
            egui_ctx: eframe::egui::Context::default(),
            project_root: dir.clone(),
            data_dir: dir.join("captures"),
            initial_prescaler: 1,
            initial_points: 200,
            tick_hz: 20_000,
            variables: vec![
                ("iq_ref".into(), true),
                ("mode".into(), true),
                ("speed_fb".into(), false),
            ],
        });
        handle.join().unwrap();

        let st = shared.status.lock().unwrap();
        assert_eq!(st.state, SeqState::Finished { ok: true }, "{:?}", st.error);
        let recorded = batches.lock().unwrap();
        assert_eq!(
            *recorded,
            vec![
                vec![
                    "iq_ref".to_string(),
                    "mode".to_string(),
                    "speed_fb".to_string(),
                    "iq_ref".to_string()
                ],
                vec!["speed_fb".to_string(), "iq_ref".to_string()],
                vec!["mode".to_string(), "speed_fb".to_string()],
                vec!["iq_ref".to_string()],
                vec!["iq_ref".to_string(), "speed_fb".to_string()],
                vec!["iq_ref".to_string()],
            ]
        );

        // Static checker accepts v2k_read without errors.
        let issues = check(script, &["iq_ref", "mode", "speed_fb"]).unwrap();
        assert_eq!(issues, Vec::new());
    }
}
