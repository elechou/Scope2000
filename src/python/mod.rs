//! Local Python runtime for the Script Runner.
//!
//! The application never ships a Python. It borrows one installed on the
//! user's machine, builds a private virtual environment from it (pip packages
//! for scripts live there and nowhere else), and runs each script in a child
//! process of that environment.
//!
//! This module is app-agnostic on purpose: it knows nothing about the board,
//! the GUI or the script API. The app supplies the API module source and
//! services the requests the script process sends. Keep it that way so the
//! same files can be shared between applications.
//!
//! - `discovery` — find and probe Python interpreters on this machine.
//! - `env` — the app-managed virtual environment and pip package jobs.
//! - `process` — the script child process and its JSON-lines channel.
//! - `check` — static check of a script buffer (syntax, names), run by the
//!   environment's own interpreter so it agrees with the runtime.

pub mod check;
pub mod discovery;
pub mod env;
pub mod process;

use std::path::{Path, PathBuf};
use std::process::Command;

/// Shared by every script process: protocol pipes, stdout capture, script
/// execution and error reporting.
pub const BOOTSTRAP_PY: &str = include_str!("bootstrap.py");
/// Static checker run by `check::check_script`.
pub const CHECKER_PY: &str = include_str!("checker.py");

/// A `Command` for a Python child: no console window flashing up behind the
/// GUI, and UTF-8 on every stream regardless of the Windows code page.
pub fn python_command(exe: &Path) -> Command {
    let mut cmd = Command::new(exe);
    cmd.env("PYTHONUTF8", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env_remove("PYTHONHOME")
        .env_remove("PYTHONPATH");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Write the runtime files (bootstrap, checker, API module) into `dir`,
/// touching only files whose content changed. Returns the path of each file
/// in the order given.
pub fn write_runtime_files(dir: &Path, files: &[(&str, &str)]) -> std::io::Result<Vec<PathBuf>> {
    std::fs::create_dir_all(dir)?;
    let mut paths = Vec::with_capacity(files.len());
    for (name, contents) in files {
        let path = dir.join(name);
        let current = std::fs::read_to_string(&path).ok();
        if current.as_deref() != Some(*contents) {
            std::fs::write(&path, contents)?;
        }
        paths.push(path);
    }
    Ok(paths)
}
