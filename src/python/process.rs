//! The script child process and its JSON-lines channel.
//!
//! Protocol (one JSON object per line, UTF-8):
//! - script -> host on stdout: requests `{"id", "op", "line", "args"}` that
//!   expect exactly one reply, and notifications `{"op", "line", ...}` without
//!   an `id` (console output, the final failure report).
//! - host -> script on stdin: replies `{"id", "ok": value}` or
//!   `{"id", "err": message, "type": "ValueError"}`.
//!
//! The bootstrap moves the script's own stdout onto stderr before any user
//! code runs, so prints can never corrupt the channel; stderr lines arrive
//! here as `Incoming::Stderr`.
//!
//! Killing is the abort mechanism: the host never asks a script to stop, it
//! ends the process. On Windows the child is placed in a job object, because
//! a venv's `python.exe` is only a launcher that starts the real interpreter
//! as *its* child — killing the launcher alone would leave the script
//! running. The job also takes the script down if the app itself dies.

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::Duration;

use serde_json::Value;

/// Everything needed to start one script run.
pub struct ScriptLaunch {
    pub python: PathBuf,
    pub bootstrap: PathBuf,
    /// Name the API module is registered under (`import <name>` works).
    pub api_module: String,
    pub api_path: PathBuf,
    pub script: PathBuf,
    pub cwd: PathBuf,
}

pub enum Incoming {
    Message(Value),
    /// A line the script (or Python itself) wrote to stderr.
    Stderr(String),
    /// stdout closed: the process is exiting.
    Closed,
}

pub struct ScriptProcess {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<Incoming>,
    #[cfg(windows)]
    job: Option<job::Job>,
}

impl ScriptProcess {
    pub fn spawn(launch: &ScriptLaunch) -> std::io::Result<Self> {
        let mut child = super::python_command(&launch.python)
            // -I: ignore PYTHON* env vars and the user site; -B: no .pyc
            // next to the script; -u: unbuffered pipes.
            .args(["-I", "-B", "-u", "-X", "utf8"])
            .arg(&launch.bootstrap)
            .arg(&launch.api_module)
            .arg(&launch.api_path)
            .arg(&launch.script)
            .current_dir(&launch.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        #[cfg(windows)]
        let job = job::Job::contain(&child);

        let (tx, rx) = channel();
        if let Some(stdout) = child.stdout.take() {
            let tx = tx.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    let incoming = match serde_json::from_str::<Value>(&line) {
                        Ok(value) if value.is_object() => Incoming::Message(value),
                        _ => Incoming::Stderr(line),
                    };
                    if tx.send(incoming).is_err() {
                        return;
                    }
                }
                let _ = tx.send(Incoming::Closed);
            });
        }
        if let Some(stderr) = child.stderr.take() {
            std::thread::spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    if tx.send(Incoming::Stderr(line)).is_err() {
                        return;
                    }
                }
            });
        }

        Ok(Self {
            stdin: child.stdin.take(),
            child,
            rx,
            #[cfg(windows)]
            job,
        })
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Result<Incoming, RecvTimeoutError> {
        self.rx.recv_timeout(timeout)
    }

    /// Send one reply line.
    pub fn send(&mut self, value: &Value) -> std::io::Result<()> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| std::io::Error::other("script stdin closed"))?;
        let mut line = serde_json::to_vec(value)?;
        line.push(b'\n');
        stdin.write_all(&line)?;
        stdin.flush()
    }

    /// End the script and everything it started. Idempotent.
    pub fn kill(&mut self) {
        self.stdin = None;
        #[cfg(windows)]
        if let Some(job) = &self.job {
            job.terminate();
        }
        let _ = self.child.kill();
    }

    pub fn wait(&mut self) -> Option<ExitStatus> {
        self.stdin = None;
        self.child.wait().ok()
    }
}

impl Drop for ScriptProcess {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            self.kill();
            let _ = self.child.wait();
        }
    }
}

#[cfg(windows)]
mod job {
    use std::os::windows::io::AsRawHandle as _;
    use std::process::Child;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };

    /// Kill-on-close job holding the script process tree.
    pub struct Job(HANDLE);

    // The handle is only used for terminate/close, both thread-safe.
    unsafe impl Send for Job {}

    impl Job {
        pub fn contain(child: &Child) -> Option<Self> {
            // SAFETY: plain Win32 calls on handles we own; failures leave the
            // child unconfined and fall back to Child::kill.
            unsafe {
                let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if handle.is_null() {
                    return None;
                }
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let configured = SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const core::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                if configured == 0
                    || AssignProcessToJobObject(handle, child.as_raw_handle() as HANDLE) == 0
                {
                    CloseHandle(handle);
                    return None;
                }
                Some(Self(handle))
            }
        }

        pub fn terminate(&self) {
            // SAFETY: valid job handle until Drop.
            unsafe {
                TerminateJobObject(self.0, 1);
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: closing our own handle; KILL_ON_JOB_CLOSE ends anything
            // still inside.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}
