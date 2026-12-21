use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Instant, SystemTime};

use crate::python::check::ScriptIssue;
use crate::sequencer::{SeqRequest, SeqShared};

/// Idle time after the last keystroke before the script buffer is written to
/// the workspace file. There is no Save button: the buffer IS the workspace.
pub(crate) const SCRIPT_AUTOSAVE_DELAY_S: f64 = 0.7;
/// Idle time before the static check runs — half-typed text is always broken,
/// and flashing red lines on every keystroke would be noise.
pub(crate) const SCRIPT_CHECK_DELAY_S: f64 = 0.5;

/// A finished static check: (hash of the checked buffer, issues or why the
/// check could not run).
pub(crate) type CheckResult = (u64, Result<Vec<ScriptIssue>, String>);

/// A worker read request waiting for the `Values` responses that contain its
/// variables.
pub(crate) struct PendingRead {
    /// Descriptor index per requested name, in the caller's order.
    pub indexes: Vec<usize>,
    /// Indexes no response has covered yet.
    pub waiting: Vec<usize>,
    pub reply: Sender<Result<Vec<f64>, String>>,
    pub requested: Instant,
}

/// GUI-side sequencer state: the script buffer, the worker handle for the
/// current run, and every per-run effect the GUI thread services on behalf of
/// the script (reads, captures, guards, confirm prompts).
pub(crate) struct SequencerState {
    // ---- Script buffer (auto-saved into the project workspace) ----
    pub script_text: String,
    /// The active project's `script.py` (see `ScopeApp::script_location`);
    /// None until a project is active.
    pub script_path: Option<PathBuf>,
    pub file_mtime: Option<SystemTime>,
    /// Edits not yet written to disk (flushed by the autosave timer).
    pub save_pending: bool,
    pub save_timer: f64,
    pub mtime_timer: f64,

    // ---- Current / last run ----
    pub shared: Option<Arc<SeqShared>>,
    pub req_rx: Option<Receiver<SeqRequest>>,
    pub worker: Option<std::thread::JoinHandle<()>>,
    /// Script-declared `on_abort` writes, executed in order when a live run
    /// aborts.
    pub abort_sequence: Vec<(String, f64)>,
    /// The abort sequence already ran for this run (avoid double execution).
    pub abort_seq_done: bool,

    // ---- Per-run effects serviced by the GUI thread ----
    pub pending_reads: Vec<PendingRead>,
    /// Script writes waiting for the device's parameter commit, oldest first.
    pub pending_commits: Vec<Sender<Result<(), String>>>,
    pub confirm_reply: Option<Sender<bool>>,

    // ---- Static checks (syntax + names, run while typing) ----
    pub issues: Vec<ScriptIssue>,
    /// Hash of the buffer the issues were computed from.
    pub checked_hash: u64,
    pub check_timer: f64,
    /// Check running in the environment's Python.
    pub check_rx: Option<Receiver<CheckResult>>,
    /// Why the last check could not run (no Python, checker crashed).
    pub check_error: Option<String>,

    // ---- Window chrome ----
    /// Two-click live-run confirmation: Some(t) while Run is armed.
    pub run_armed_at: Option<Instant>,
    /// Capture/run-log output dir ("" = `<project>/captures`). Persisted.
    pub data_dir: String,
    /// Last executing line the editor auto-scrolled to.
    pub last_scrolled_line: Option<u32>,
}

impl Default for SequencerState {
    fn default() -> Self {
        Self {
            script_text: String::new(),
            script_path: None,
            file_mtime: None,
            save_pending: false,
            save_timer: 0.0,
            mtime_timer: 0.0,
            shared: None,
            req_rx: None,
            worker: None,
            abort_sequence: Vec::new(),
            abort_seq_done: false,
            pending_reads: Vec::new(),
            pending_commits: Vec::new(),
            confirm_reply: None,
            issues: Vec::new(),
            checked_hash: 0,
            check_timer: 0.0,
            check_rx: None,
            check_error: None,
            run_armed_at: None,
            data_dir: String::new(),
            last_scrolled_line: None,
        }
    }
}

impl SequencerState {
    /// A worker thread exists and has not been reaped yet.
    pub fn run_active(&self) -> bool {
        self.worker.is_some()
    }

    /// Buffer fingerprint, so the static check only re-runs on real edits.
    pub fn script_hash(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.script_text.hash(&mut hasher);
        hasher.finish()
    }
}
