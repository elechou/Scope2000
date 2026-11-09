//! Experiment sequencer: runs user automation scripts (Python) against the
//! Viewer2000 device.
//!
//! Safety model (see SCRIPTING.md):
//! - The script NEVER touches the transport through the API. Every hardware
//!   effect is a request serviced by the GUI thread, which re-uses the exact
//!   same code paths as manual operation (parameter writes and commits, value
//!   reads, the Wave panel settings) under the same project safety policy.
//!   Python itself is not sandboxed: keeping scripts off the device link is a
//!   review rule, not something Scope2000 can enforce.
//! - Abort ends the script process (`runner`), so the ABORT button interrupts
//!   a script even mid-wait or mid-computation, and `try/except` cannot keep
//!   it alive. Any abort runs the script-declared `on_abort` write sequence
//!   on the GUI thread.
//! - There is deliberately NO host-side background monitor: a ~1 Hz "guard"
//!   reads as real-time protection it cannot be. Fast protection belongs to
//!   the firmware; slow gates belong in the script as explicit checks.
//!
//! Threading: the script runs in a Python child process of the app-managed
//! environment (`crate::python`); a worker thread (`runner::spawn_worker`)
//! services its API calls. Progress is published into `SeqShared.status`
//! for the Script window to render; requests flow worker -> GUI through an
//! mpsc channel and are answered through per-request reply channels.
//!
//! There is exactly one run mode: the real one. Syntax and variable names are
//! validated statically while typing (`crate::python::check`), which is
//! everything a dry run could reliably catch without pretending to have data.

pub mod runner;

use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Sender;
use std::time::Instant;

use crate::console::LogLevel;
use crate::wave::csv::CsvSnapshot;

// ---- Worker -> GUI requests ----

/// Wave settings actually in effect after Scope2000 clamped them.
#[derive(Debug, Clone, Copy)]
pub struct WaveConfigReply {
    pub prescaler: u16,
    pub points: u16,
    /// Seconds per sample at the device's control tick.
    pub sample_period_s: f64,
}

pub enum SeqRequest {
    /// Parameter write; answered once the device has committed it.
    WriteVar {
        name: String,
        value: f64,
        reply: Sender<Result<(), String>>,
    },
    /// Read a variable: one fresh read request, answered with the next value
    /// response that contains it — "the value on the device now", never a
    /// cached value that may predate the script's own write.
    ReadVar {
        name: String,
        reply: Sender<Result<f64, String>>,
    },
    /// Snapshot of the wave view as it stands (`v2k_capture()` is a screen
    /// grab). The worker keeps the raw record so `Capture.save_csv()` can
    /// write it synchronously (programmatic save, like MATLAB's writematrix).
    Capture {
        reply: Sender<Result<CsvSnapshot, String>>,
    },
    /// Declare the writes executed (in order) when the run aborts.
    SetAbortSequence(Vec<(String, f64)>),
    /// Set the wave settings used by subsequent captures. `None` fields keep
    /// their current value; the reply carries what the viewer settled on.
    WaveConfig {
        prescaler: Option<u16>,
        points: Option<u16>,
        reply: Sender<Result<WaveConfigReply, String>>,
    },
    /// Block the script until the user clicks Continue (true) or Abort (false).
    /// The prompt text is published via `SeqStatus::pending_confirm`.
    Confirm { reply: Sender<bool> },
    /// Console output.
    Log { level: LogLevel, message: String },
}

// ---- Shared progress state (worker writes, GUI reads) ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeqState {
    Idle,
    Running,
    /// Kept on screen after the worker exits so the run can be reviewed.
    Finished {
        ok: bool,
    },
}

/// One `step("...")` block of the script.
#[derive(Debug, Clone)]
pub struct StepRecord {
    pub name: String,
    /// Seconds since script start.
    pub started_at: f64,
    /// Set when the step ends (next step begins or script finishes).
    pub duration: Option<f64>,
    /// Host operations executed inside this step.
    pub ops: usize,
    /// The step during which the script failed.
    pub failed: bool,
    /// 1-based script line of the `step()` call (editor highlight).
    pub line: Option<u32>,
}

/// The host operation currently executing, for the progress line.
#[derive(Debug, Clone)]
pub struct OpProgress {
    pub label: String,
    pub started: Instant,
    /// Expected duration in seconds for timed ops (wait/capture) -> progress bar.
    pub expected: Option<f64>,
}

#[derive(Debug)]
pub struct SeqStatus {
    pub state: SeqState,
    pub steps: Vec<StepRecord>,
    pub current_op: Option<OpProgress>,
    /// Some => the script is blocked on confirm(); GUI shows Continue/Abort.
    pub pending_confirm: Option<String>,
    /// Wall-clock start of the run.
    pub started: Option<Instant>,
    /// Total runtime in seconds once finished.
    pub total: Option<f64>,
    /// Error message when state == Finished { ok: false }.
    pub error: Option<String>,
    /// 1-based script line of the host call executing right now — the Script
    /// window highlights it in the editor, IDE-debugger style.
    pub current_line: Option<u32>,
    /// Script line the run failed on (stays after the run for review).
    pub error_line: Option<u32>,
    /// Live board state published by the GUI each frame for host fns.
    pub board_connected: bool,
    pub system_running: bool,
    /// Capture files written during this run (for the summary).
    pub captures: usize,
}

impl Default for SeqStatus {
    fn default() -> Self {
        Self {
            state: SeqState::Idle,
            steps: Vec::new(),
            current_op: None,
            pending_confirm: None,
            started: None,
            total: None,
            error: None,
            current_line: None,
            error_line: None,
            board_connected: false,
            system_running: false,
            captures: 0,
        }
    }
}

/// State shared between the worker thread and the GUI thread.
pub struct SeqShared {
    /// Set by GUI (ABORT button, disconnect) or by the worker itself
    /// (v2k_abort(), host errors). The worker kills the script when it rises.
    pub abort: AtomicBool,
    /// Set by the GUI Pause button; API calls block until cleared.
    pub pause: AtomicBool,
    pub status: Mutex<SeqStatus>,
}

impl SeqShared {
    pub fn new() -> Self {
        Self {
            abort: AtomicBool::new(false),
            pause: AtomicBool::new(false),
            status: Mutex::new(SeqStatus::default()),
        }
    }
}
