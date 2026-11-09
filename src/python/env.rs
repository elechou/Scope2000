//! The app-managed virtual environment and its pip packages.
//!
//! The user picks a base interpreter once; the app creates a private venv
//! from it in its local data directory. Scripts run in that venv and pip
//! installs go there — the user's own Python installations are never written
//! to. If the base interpreter is upgraded or removed the venv breaks; the
//! status says so and "Recreate" rebuilds it with the remembered packages.
//!
//! Every slow operation (venv creation, pip, probing) runs as a background
//! `Job` whose output streams line by line into `PythonRuntime::log`.

use std::io::{BufRead as _, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use serde::{Deserialize, Serialize};

use super::discovery::{self, Interpreter};

/// Persisted in the application config.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PythonConfig {
    /// Base interpreter the managed environment is (re)created from.
    pub base_interpreter: String,
    /// pip index URL (a mirror); empty = pip's default index.
    pub index_url: String,
    /// Packages installed through Settings, reinstalled on Recreate.
    pub packages: Vec<String>,
}

/// One installed distribution, as reported by `pip list`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Package {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvStatus {
    /// Not probed yet.
    Unknown,
    /// No environment has been created.
    Missing,
    Ready(Interpreter),
    /// The environment exists but does not run (base Python removed, ...).
    Broken(String),
}

/// Where the managed environment lives.
#[derive(Debug, Clone)]
pub struct ManagedEnv {
    pub dir: PathBuf,
}

impl ManagedEnv {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// The environment's interpreter, if the venv layout is on disk.
    /// (`Scripts\` on Windows; `bin/` for POSIX and MSYS2 builds.)
    pub fn python(&self) -> Option<PathBuf> {
        [
            self.dir.join("Scripts").join("python.exe"),
            self.dir.join("bin").join("python.exe"),
            self.dir.join("bin").join("python3"),
            self.dir.join("bin").join("python"),
        ]
        .into_iter()
        .find(|p| p.is_file())
    }

    /// `home = ...` from pyvenv.cfg: the base installation the venv uses.
    pub fn base_home(&self) -> Option<PathBuf> {
        let text = std::fs::read_to_string(self.dir.join("pyvenv.cfg")).ok()?;
        parse_pyvenv_home(&text)
    }

    /// Blocking: probe the environment's interpreter.
    pub fn probe_status(&self) -> EnvStatus {
        if !self.dir.join("pyvenv.cfg").is_file() {
            return EnvStatus::Missing;
        }
        let Some(python) = self.python() else {
            return EnvStatus::Broken("the environment has no interpreter".into());
        };
        match discovery::probe(&python, "managed environment") {
            Ok(interp) if interp.supported() => EnvStatus::Ready(interp),
            Ok(interp) => EnvStatus::Broken(format!(
                "Python {} is too old (needs {}.{}+)",
                interp.version_text(),
                discovery::MIN_VERSION.0,
                discovery::MIN_VERSION.1
            )),
            Err(e) => {
                let base = self
                    .base_home()
                    .map(|h| format!(" — base Python at {} may have been removed", h.display()))
                    .unwrap_or_default();
                EnvStatus::Broken(format!("{e}{base}"))
            }
        }
    }
}

fn parse_pyvenv_home(text: &str) -> Option<PathBuf> {
    text.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.trim() == "home").then(|| PathBuf::from(value.trim()))
    })
}

/// Blocking: the packages installed in the environment.
pub fn list_packages(python: &Path) -> Result<Vec<Package>, String> {
    let output = super::python_command(python)
        .args([
            "-m",
            "pip",
            "list",
            "--format=json",
            "--disable-pip-version-check",
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    let mut packages: Vec<Package> =
        serde_json::from_slice(&output.stdout).map_err(|e| format!("pip list: {e}"))?;
    packages.sort_by_key(|p| p.name.to_lowercase());
    Ok(packages)
}

// ---- Background jobs ----

enum JobEvent {
    Line(String),
    Status(EnvStatus, Vec<Package>),
    Scanned(Vec<Interpreter>),
    Done(Result<(), String>),
}

/// What a job runs, in order. A step failing stops the job.
enum Step {
    Run {
        exe: PathBuf,
        args: Vec<String>,
    },
    /// Probe the environment and list its packages.
    Refresh,
    /// Look for base interpreters.
    Scan,
}

/// The runtime manager behind the Settings page and the Script Runner.
/// UI-agnostic: call `poll()` every frame and render the public fields.
pub struct PythonRuntime {
    pub env: ManagedEnv,
    pub status: EnvStatus,
    pub packages: Vec<Package>,
    /// Base interpreters found by the last scan.
    pub candidates: Vec<Interpreter>,
    pub scanned: bool,
    /// Output of venv/pip operations, newest last.
    pub log: Vec<String>,
    /// Label of the job in flight (None = idle).
    pub job_label: Option<String>,
    /// Result of the last finished job.
    pub last_error: Option<String>,
    job: Option<Receiver<JobEvent>>,
    repaint: Arc<dyn Fn() + Send + Sync>,
}

const LOG_LINES: usize = 400;

impl PythonRuntime {
    pub fn new(env_dir: PathBuf, repaint: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self {
            env: ManagedEnv::new(env_dir),
            status: EnvStatus::Unknown,
            packages: Vec::new(),
            candidates: Vec::new(),
            scanned: false,
            log: Vec::new(),
            job_label: None,
            last_error: None,
            job: None,
            repaint,
        }
    }

    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    /// The interpreter scripts and checks run with — only a ready environment.
    pub fn runtime_python(&self) -> Option<PathBuf> {
        match &self.status {
            EnvStatus::Ready(_) => self.env.python(),
            _ => None,
        }
    }

    /// Drain job events. Returns true when something changed.
    pub fn poll(&mut self) -> bool {
        let Some(rx) = &self.job else {
            return false;
        };
        let mut changed = false;
        let mut finished = false;
        for event in rx.try_iter() {
            changed = true;
            match event {
                JobEvent::Line(line) => {
                    self.log.push(line);
                    if self.log.len() > LOG_LINES {
                        let excess = self.log.len() - LOG_LINES;
                        self.log.drain(..excess);
                    }
                }
                JobEvent::Status(status, packages) => {
                    self.status = status;
                    self.packages = packages;
                }
                JobEvent::Scanned(found) => {
                    self.candidates = found;
                    self.scanned = true;
                }
                JobEvent::Done(result) => {
                    self.last_error = result.err();
                    finished = true;
                }
            }
        }
        if finished {
            self.job = None;
            self.job_label = None;
        }
        changed
    }

    /// Probe the environment and list its packages (quiet: no log lines).
    pub fn refresh(&mut self) {
        self.start("Checking environment", vec![Step::Refresh], false);
    }

    pub fn scan(&mut self) {
        self.start("Scanning for Python", vec![Step::Scan], false);
    }

    /// Create (or rebuild) the environment from `base`, then reinstall the
    /// remembered packages.
    pub fn create_env(&mut self, base: &Path, config: &PythonConfig) {
        let mut steps = vec![Step::Run {
            exe: base.to_path_buf(),
            args: vec![
                "-m".into(),
                "venv".into(),
                "--clear".into(),
                self.env.dir.to_string_lossy().into(),
            ],
        }];
        if !config.packages.is_empty() {
            let python = venv_python_path(&self.env.dir);
            steps.push(pip_install(&python, &config.packages, config, false));
        }
        steps.push(Step::Refresh);
        self.start("Creating environment", steps, true);
    }

    pub fn install(&mut self, packages: &[String], config: &PythonConfig, upgrade: bool) {
        let Some(python) = self.env.python() else {
            return;
        };
        let label = if upgrade { "Upgrading" } else { "Installing" };
        self.start(
            &format!("{label} {}", packages.join(" ")),
            vec![
                pip_install(&python, packages, config, upgrade),
                Step::Refresh,
            ],
            true,
        );
    }

    pub fn uninstall(&mut self, packages: &[String]) {
        let Some(python) = self.env.python() else {
            return;
        };
        let mut args: Vec<String> = ["-m", "pip", "uninstall", "-y"]
            .into_iter()
            .map(String::from)
            .collect();
        args.extend(packages.iter().cloned());
        self.start(
            &format!("Uninstalling {}", packages.join(" ")),
            vec![Step::Run { exe: python, args }, Step::Refresh],
            true,
        );
    }

    fn start(&mut self, label: &str, steps: Vec<Step>, verbose: bool) {
        if self.job.is_some() {
            return;
        }
        let (tx, rx) = channel();
        self.job = Some(rx);
        self.job_label = Some(label.to_string());
        self.last_error = None;
        let env = self.env.clone();
        let repaint = Arc::clone(&self.repaint);
        std::thread::Builder::new()
            .name("python-job".into())
            .spawn(move || {
                let result = run_steps(&env, steps, verbose, &tx, &*repaint);
                let _ = tx.send(JobEvent::Done(result));
                repaint();
            })
            .expect("spawn python job");
    }
}

/// Where `python -m venv` puts the interpreter, before it exists.
fn venv_python_path(dir: &Path) -> PathBuf {
    if cfg!(windows) {
        dir.join("Scripts").join("python.exe")
    } else {
        dir.join("bin").join("python")
    }
}

fn pip_install(python: &Path, packages: &[String], config: &PythonConfig, upgrade: bool) -> Step {
    let mut args: Vec<String> = [
        "-m",
        "pip",
        "install",
        "--disable-pip-version-check",
        "--progress-bar",
        "off",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    if upgrade {
        args.push("--upgrade".into());
    }
    let index = config.index_url.trim();
    if !index.is_empty() {
        args.push("--index-url".into());
        args.push(index.to_string());
    }
    args.extend(packages.iter().cloned());
    Step::Run {
        exe: python.to_path_buf(),
        args,
    }
}

fn run_steps(
    env: &ManagedEnv,
    steps: Vec<Step>,
    verbose: bool,
    tx: &Sender<JobEvent>,
    repaint: &(dyn Fn() + Send + Sync),
) -> Result<(), String> {
    let line = |text: String| {
        let _ = tx.send(JobEvent::Line(text));
        repaint();
    };
    for step in steps {
        match step {
            Step::Run { exe, args } => {
                line(format!("> {} {}", exe.display(), args.join(" ")));
                run_streaming(&exe, &args, &line)?;
            }
            Step::Refresh => {
                let status = env.probe_status();
                let packages = match (&status, env.python()) {
                    (EnvStatus::Ready(_), Some(python)) => match list_packages(&python) {
                        Ok(list) => list,
                        Err(e) => {
                            if verbose {
                                line(format!("pip list failed: {e}"));
                            }
                            Vec::new()
                        }
                    },
                    _ => Vec::new(),
                };
                if verbose {
                    match &status {
                        EnvStatus::Ready(i) => {
                            line(format!("Environment ready: Python {}", i.version_text()))
                        }
                        EnvStatus::Broken(why) => line(format!("Environment broken: {why}")),
                        _ => {}
                    }
                }
                let _ = tx.send(JobEvent::Status(status, packages));
            }
            Step::Scan => {
                let found = discovery::discover(Some(&env.dir));
                let _ = tx.send(JobEvent::Scanned(found));
            }
        }
    }
    Ok(())
}

/// Run a command to completion, streaming stdout and stderr line by line.
fn run_streaming(exe: &Path, args: &[String], line: &dyn Fn(String)) -> Result<(), String> {
    let mut child = super::python_command(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            let msg = format!("cannot start {}: {e}", exe.display());
            line(msg.clone());
            msg
        })?;
    let (tx, rx) = channel::<String>();
    let readers: Vec<_> = [
        child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn std::io::Read + Send>),
        child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn std::io::Read + Send>),
    ]
    .into_iter()
    .flatten()
    .map(|stream| {
        let tx = tx.clone();
        std::thread::spawn(move || {
            for text in BufReader::new(stream).lines().map_while(Result::ok) {
                let _ = tx.send(text);
            }
        })
    })
    .collect();
    drop(tx);
    for text in rx {
        line(text);
    }
    for reader in readers {
        let _ = reader.join();
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        let msg = format!("failed ({status})");
        line(msg.clone());
        Err(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pyvenv_home_is_read() {
        let cfg =
            "home = C:\\Python312\r\ninclude-system-site-packages = false\r\nversion = 3.12.1\r\n";
        assert_eq!(parse_pyvenv_home(cfg), Some(PathBuf::from("C:\\Python312")));
        assert_eq!(parse_pyvenv_home("version = 3.12\n"), None);
    }

    #[test]
    fn pip_install_passes_the_mirror() {
        let config = PythonConfig {
            index_url: " https://pypi.tuna.tsinghua.edu.cn/simple ".into(),
            ..Default::default()
        };
        let Step::Run { args, .. } =
            pip_install(Path::new("python"), &["numpy".into()], &config, true)
        else {
            panic!("expected a run step");
        };
        let joined = args.join(" ");
        assert!(joined.contains("--upgrade"));
        assert!(joined.contains("--index-url https://pypi.tuna.tsinghua.edu.cn/simple numpy"));
    }

    /// Real venv + pip round trip with this machine's Python. Slow and needs
    /// a Python 3.10+: `cargo test -- --ignored managed_env_round_trip`.
    #[test]
    #[ignore]
    fn managed_env_round_trip() {
        let base = discovery::discover(None)
            .into_iter()
            .find(Interpreter::supported)
            .expect("a Python 3.10+ on this machine");
        let dir = std::env::temp_dir().join(format!("python_env_test_{}", std::process::id()));
        let mut runtime = PythonRuntime::new(dir.clone(), Arc::new(|| {}));
        runtime.create_env(&base.executable, &PythonConfig::default());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
        while runtime.busy() {
            runtime.poll();
            assert!(std::time::Instant::now() < deadline, "venv creation hung");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(runtime.last_error, None, "{:#?}", runtime.log);
        assert!(
            matches!(runtime.status, EnvStatus::Ready(_)),
            "{:?}",
            runtime.status
        );
        assert!(
            runtime.packages.iter().any(|p| p.name == "pip"),
            "{:?}",
            runtime.packages
        );
        assert!(runtime.runtime_python().is_some());
        let _ = std::fs::remove_dir_all(dir);
    }
}
