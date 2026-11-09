//! Finding Python interpreters on this machine.
//!
//! Every candidate is *run* once before it is offered: a path that looks like
//! Python is not proof (the Microsoft Store `python.exe` alias only opens the
//! Store when no Python is installed, and a venv whose base interpreter was
//! removed fails at startup). Scanning is blocking — call it from a worker
//! thread.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

/// Oldest Python the Script Runner supports.
pub const MIN_VERSION: (u32, u32) = (3, 10);

/// How long one probe may take before the candidate is dropped.
const PROBE_TIMEOUT: Duration = Duration::from_secs(8);

const PROBE_CODE: &str = "import sys, json; print(json.dumps({'v': list(sys.version_info[:3]), \
     'exe': sys.executable, 'venv': sys.prefix != sys.base_prefix}))";

/// One working interpreter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interpreter {
    /// The interpreter as reported by itself (`sys.executable`).
    pub executable: PathBuf,
    pub version: (u32, u32, u32),
    /// The interpreter belongs to a virtual environment.
    pub is_venv: bool,
    /// Where the scan found it ("PATH", "py launcher", "uv", ...).
    pub source: String,
}

impl Interpreter {
    pub fn version_text(&self) -> String {
        let (major, minor, patch) = self.version;
        format!("{major}.{minor}.{patch}")
    }

    pub fn supported(&self) -> bool {
        (self.version.0, self.version.1) >= MIN_VERSION
    }
}

/// Run `exe` once and ask it who it is.
pub fn probe(exe: &Path, source: &str) -> Result<Interpreter, String> {
    let mut child = super::python_command(exe)
        .args(["-I", "-c", PROBE_CODE])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", exe.display()))?;
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{} did not answer in time", exe.display()));
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    let mut out = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        use std::io::Read as _;
        let _ = stdout.read_to_string(&mut out);
    }
    if !status.success() {
        return Err(format!("{} exited with {status}", exe.display()));
    }
    parse_probe(out.trim(), source)
        .ok_or_else(|| format!("{} is not a usable Python", exe.display()))
}

fn parse_probe(text: &str, source: &str) -> Option<Interpreter> {
    let value: serde_json::Value = serde_json::from_str(text.lines().last()?).ok()?;
    let version = value.get("v")?.as_array()?;
    let part = |i: usize| version.get(i).and_then(|v| v.as_u64()).map(|v| v as u32);
    let executable = PathBuf::from(value.get("exe")?.as_str()?);
    if executable.as_os_str().is_empty() {
        return None;
    }
    Some(Interpreter {
        executable,
        version: (part(0)?, part(1)?, part(2)?),
        is_venv: value.get("venv").and_then(|v| v.as_bool()).unwrap_or(false),
        source: source.to_string(),
    })
}

/// Scan the usual places, probe every candidate in parallel, and return the
/// working interpreters (deduplicated, newest first). Anything inside
/// `exclude` (the app's own managed environment) is skipped.
pub fn discover(exclude: Option<&Path>) -> Vec<Interpreter> {
    let mut seen = HashSet::new();
    let candidates: Vec<(PathBuf, &'static str)> = candidate_paths()
        .into_iter()
        .filter(|(path, _)| path.is_file())
        .filter(|(path, _)| !exclude.is_some_and(|dir| path_key(path).starts_with(&path_key(dir))))
        .filter(|(path, _)| seen.insert(path_key(path)))
        .collect();

    let probed: Vec<Interpreter> = std::thread::scope(|scope| {
        let handles: Vec<_> = candidates
            .iter()
            .map(|(path, source)| scope.spawn(move || probe(path, source).ok()))
            .collect();
        handles
            .into_iter()
            .filter_map(|h| h.join().ok().flatten())
            .collect()
    });

    let mut seen = HashSet::new();
    let mut found: Vec<Interpreter> = probed
        .into_iter()
        .filter(|i| !exclude.is_some_and(|dir| path_key(&i.executable).starts_with(&path_key(dir))))
        .filter(|i| seen.insert(path_key(&i.executable)))
        .collect();
    found.sort_by(|a, b| b.version.cmp(&a.version));
    found
}

/// Case-insensitive, separator-normalised comparison key (Windows paths).
fn path_key(path: &Path) -> String {
    let text = path.to_string_lossy().replace('/', "\\");
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text
    }
}

fn candidate_paths() -> Vec<(PathBuf, &'static str)> {
    let mut out = Vec::new();
    let names: &[&str] = if cfg!(windows) {
        &["python.exe", "python3.exe"]
    } else {
        &["python3", "python"]
    };
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            for name in names {
                out.push((dir.join(name), "PATH"));
            }
        }
    }
    if cfg!(windows) {
        for path in py_launcher_paths() {
            out.push((path, "py launcher"));
        }
        windows_install_dirs(&mut out);
    } else {
        for path in [
            "/usr/bin/python3",
            "/usr/local/bin/python3",
            "/opt/homebrew/bin/python3",
        ] {
            out.push((PathBuf::from(path), "system"));
        }
    }
    out
}

/// `py -0p` lists every interpreter the Windows launcher knows (PEP 514).
fn py_launcher_paths() -> Vec<PathBuf> {
    let Ok(output) = super::python_command(Path::new("py"))
        .arg("-0p")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    parse_py_launcher(&String::from_utf8_lossy(&output.stdout))
}

/// Lines look like ` -V:3.12 *        C:\Program Files\Python312\python.exe`.
fn parse_py_launcher(text: &str) -> Vec<PathBuf> {
    text.lines()
        .filter_map(|line| {
            let drive = line.find(":\\")?.checked_sub(1)?;
            let path = line[drive..].trim();
            path.to_lowercase()
                .ends_with(".exe")
                .then(|| PathBuf::from(path))
        })
        .collect()
}

/// Default install locations of python.org, uv and conda distributions.
fn windows_install_dirs(out: &mut Vec<(PathBuf, &'static str)>) {
    let env_dir = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let local = env_dir("LOCALAPPDATA");
    let roaming = env_dir("APPDATA");
    let home = env_dir("USERPROFILE");

    // python.org: per-user and all-users installers.
    let mut parents: Vec<PathBuf> = Vec::new();
    if let Some(local) = &local {
        parents.push(local.join("Programs").join("Python"));
    }
    for var in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(dir) = env_dir(var) {
            parents.push(dir);
        }
    }
    parents.push(PathBuf::from("C:\\"));
    for parent in &parents {
        for dir in subdirs_with_prefix(parent, "python3") {
            out.push((dir.join("python.exe"), "python.org"));
        }
    }

    // uv-managed interpreters.
    for base in [&roaming, &local].into_iter().flatten() {
        for dir in subdirs_with_prefix(&base.join("uv").join("python"), "cpython-") {
            out.push((dir.join("python.exe"), "uv"));
        }
    }

    // Conda / Miniforge base environments.
    let conda_names = ["miniconda3", "anaconda3", "miniforge3", "mambaforge"];
    let mut conda_parents: Vec<PathBuf> = [&home, &local].into_iter().flatten().cloned().collect();
    conda_parents.push(PathBuf::from("C:\\ProgramData"));
    for parent in conda_parents {
        for name in conda_names {
            out.push((parent.join(name).join("python.exe"), "conda"));
        }
    }
}

fn subdirs_with_prefix(parent: &Path, prefix: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .to_lowercase()
                .starts_with(prefix)
        })
        .map(|e| e.path())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn py_launcher_lines_keep_paths_with_spaces() {
        let text = " -V:3.12 *        C:\\Program Files\\Python312\\python.exe\r\n \
                    -V:3.11          C:\\Users\\me\\AppData\\Local\\Programs\\Python\\Python311\\python.exe\r\n \
                    -V:3.10          (no path)\r\n";
        assert_eq!(
            parse_py_launcher(text),
            vec![
                PathBuf::from("C:\\Program Files\\Python312\\python.exe"),
                PathBuf::from(
                    "C:\\Users\\me\\AppData\\Local\\Programs\\Python\\Python311\\python.exe"
                ),
            ]
        );
    }

    #[test]
    fn probe_output_parses_and_gates_the_version() {
        let i = parse_probe(
            r#"{"v": [3, 9, 18], "exe": "C:\\py39\\python.exe", "venv": false}"#,
            "PATH",
        )
        .unwrap();
        assert_eq!(i.version_text(), "3.9.18");
        assert!(!i.supported());
        let i = parse_probe(
            r#"{"v": [3, 12, 1], "exe": "/usr/bin/python3", "venv": true}"#,
            "x",
        )
        .unwrap();
        assert!(i.supported() && i.is_venv);
        assert!(parse_probe("Python was not found", "PATH").is_none());
    }
}
