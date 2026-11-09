//! Static check of a script buffer, run while the user types.
//!
//! The check runs `checker.py` with the environment's own interpreter, so
//! "valid syntax" means exactly what the runtime will accept. It is a short
//! child process (tens of milliseconds) and blocking — call it from a worker
//! thread, debounced.

use std::io::{Read as _, Write as _};
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde::Deserialize;

const CHECK_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// The script cannot run as written (red line).
    Error,
    /// The script runs, but probably not the way it was meant (yellow line).
    Warning,
}

/// One problem found in the script buffer, anchored to a 1-based line.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ScriptIssue {
    pub line: u32,
    pub severity: Severity,
    pub message: String,
}

/// What the checker needs to know about the app's script API.
pub struct CheckSpec<'a> {
    /// Source of the API module (its `__all__` lists the real names).
    pub api_source: &'a str,
    /// Every API function starts with this (e.g. `"v2k_"`).
    pub prefix: &'a str,
    /// The function whose literal first argument is a board-variable name.
    pub var_function: &'a str,
    /// Functions/methods whose first argument is a filename.
    pub filename_functions: &'a [&'a str],
}

/// Check `source`. `var_names: None` skips the variable-name check (no
/// project or no variable list loaded).
pub fn check_script(
    python: &Path,
    checker: &Path,
    spec: &CheckSpec,
    source: &str,
    var_names: Option<&[String]>,
) -> Result<Vec<ScriptIssue>, String> {
    if source.trim().is_empty() {
        return Ok(Vec::new());
    }
    let request = serde_json::json!({
        "source": source,
        "filename": "script.py",
        "api_source": spec.api_source,
        "prefix": spec.prefix,
        "var_function": spec.var_function,
        "filename_functions": spec.filename_functions,
        "var_names": var_names,
    });
    let mut child = super::python_command(python)
        .args(["-I", "-B", "-X", "utf8"])
        .arg(checker)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start Python: {e}"))?;

    // Feed stdin from a thread: a large buffer must not deadlock against a
    // child that is already writing its answer.
    let mut stdin = child.stdin.take().ok_or("no stdin")?;
    let payload = serde_json::to_vec(&request).map_err(|e| e.to_string())?;
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&payload);
    });
    let mut stdout = child.stdout.take().ok_or("no stdout")?;
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.read_to_end(&mut out);
        out
    });

    let deadline = Instant::now() + CHECK_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("static check timed out".into());
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    let _ = writer.join();
    let out = reader.join().unwrap_or_default();
    if !status.success() {
        let mut err = String::new();
        if let Some(mut stderr) = child.stderr.take() {
            let _ = stderr.read_to_string(&mut err);
        }
        let last = err.lines().last().unwrap_or("").trim().to_string();
        return Err(format!("static check failed: {last}"));
    }
    serde_json::from_slice(&out).map_err(|e| format!("static check: {e}"))
}
