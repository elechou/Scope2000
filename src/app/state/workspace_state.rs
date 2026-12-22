use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::variable::StateHistory;
use crate::wave::{AcquisitionSettings, WaveControlSettings};

use super::hardware_state::DEFAULT_SERIAL_BAUD;
use super::voltage_protect_state::VoltageProtectConfig;

pub(crate) const WORKSPACE_AUTOSAVE_DEBOUNCE: Duration = Duration::from_secs(2);

#[derive(Debug)]
pub(crate) struct WorkspaceAutosaveState {
    saved_fingerprint: Option<u64>,
    observed_fingerprint: Option<u64>,
    dirty_since: Option<Instant>,
}

impl WorkspaceAutosaveState {
    pub fn new() -> Self {
        Self {
            saved_fingerprint: None,
            observed_fingerprint: None,
            dirty_since: None,
        }
    }

    pub fn reset(&mut self, fingerprint: u64) {
        self.saved_fingerprint = Some(fingerprint);
        self.observed_fingerprint = Some(fingerprint);
        self.dirty_since = None;
    }

    pub fn observe(&mut self, now: Instant, fingerprint: u64) -> bool {
        let Some(saved) = self.saved_fingerprint else {
            self.reset(fingerprint);
            return false;
        };
        if fingerprint == saved {
            self.observed_fingerprint = Some(fingerprint);
            self.dirty_since = None;
            return false;
        }
        if self.observed_fingerprint != Some(fingerprint) {
            self.observed_fingerprint = Some(fingerprint);
            self.dirty_since = Some(now);
            return false;
        }
        self.dirty_since
            .is_some_and(|since| now.duration_since(since) >= WORKSPACE_AUTOSAVE_DEBOUNCE)
    }

    pub fn remaining(&self, now: Instant) -> Option<Duration> {
        self.dirty_since
            .map(|since| WORKSPACE_AUTOSAVE_DEBOUNCE.saturating_sub(now.duration_since(since)))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct AppConfig {
    pub format_version: u32,
    pub port: String,
    pub baud: u32,
    pub last_project_name: Option<String>,
    pub legacy_migration_complete: bool,
    /// Global so the Start interlock never silently changes with the project.
    pub voltage_protect: VoltageProtectConfig,
    /// Script Runner Python: base interpreter, pip mirror, packages.
    pub python: crate::python::env::PythonConfig,
    /// Compatibility field for the pre-project app.toml format.
    #[serde(rename = "workspace", skip_serializing_if = "Option::is_none")]
    pub legacy_workspace: Option<WorkspaceState>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            format_version: 1,
            port: String::new(),
            baud: DEFAULT_SERIAL_BAUD,
            last_project_name: None,
            legacy_migration_complete: false,
            voltage_protect: VoltageProtectConfig::default(),
            python: Default::default(),
            legacy_workspace: None,
        }
    }
}

impl AppConfig {
    pub fn config_dir() -> Option<PathBuf> {
        dirs::config_dir().map(|dir| dir.join("scope2000"))
    }

    pub fn path() -> Option<PathBuf> {
        Self::config_dir().map(|dir| dir.join("app.toml"))
    }

    /// Machine-local data (not roaming): the managed Python environment and
    /// the Script Runner's runtime files.
    pub fn local_data_dir() -> PathBuf {
        dirs::data_local_dir()
            .or_else(dirs::config_dir)
            .unwrap_or_else(std::env::temp_dir)
            .join("scope2000")
    }

    pub fn load() -> Self {
        Self::path()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| toml::from_str(&text).ok())
            .filter(|config: &Self| config.format_version == 1)
            .unwrap_or_default()
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let Some(path) = Self::path() else {
            return Ok(());
        };
        write_toml_atomic(&path, self)
    }
}

pub(crate) fn write_toml_atomic<T: Serialize>(path: &Path, value: &T) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&tmp, toml::to_string_pretty(value)?)?;
    std::fs::rename(tmp, path)?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
#[derive(Default)]
pub(crate) struct WorkspaceState {
    pub acquisition: AcquisitionSettings,
    pub wave_control: WaveControlSettings,
    /// Variable Controller entries.
    pub watch: Vec<WatchRef>,
    pub state_history: StateHistory,
    /// Read only from workspaces saved before the Dataframe table: their
    /// pinned variables move into a Dataframe pane and the list is dropped.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pinned: Vec<WatchRef>,
    pub layout: LayoutState,
    pub csv_export: CsvExportConfig,
    pub script: ScriptWorkspace,
}

/// Script Runner settings kept with the project workspace.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ScriptWorkspace {
    /// Capture/run-log output dir ("" = `<project>/captures`).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub data_dir: String,
}

/// A variable reference by name; addresses always come from the catalog.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct WatchRef {
    pub var_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub row: Option<usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub write_history: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct LayoutState {
    pub tree_json: Option<String>,
    pub blueprint_order: Vec<u64>,
    pub varmap_continuous_refresh: bool,
    pub show_wave_panel: bool,
    pub show_console_panel: bool,
    pub show_selection_panel: bool,
    pub data_panel_width: Option<f32>,
    pub selection_panel_width: Option<f32>,
    pub console_height: Option<f32>,
    pub history_book_width: Option<f32>,
    pub show_script_window: bool,
    /// Outer rect of the Script Runner window (screen points).
    pub script_window_pos: Option<[f32; 2]>,
    pub script_window_size: Option<[f32; 2]>,
}

impl Default for LayoutState {
    fn default() -> Self {
        Self {
            tree_json: None,
            blueprint_order: Vec::new(),
            varmap_continuous_refresh: true,
            show_wave_panel: true,
            show_console_panel: false,
            show_selection_panel: true,
            data_panel_width: None,
            selection_panel_width: None,
            console_height: None,
            history_book_width: None,
            show_script_window: false,
            script_window_pos: None,
            script_window_size: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct CsvExportConfig {
    pub snapshot_dir: String,
    pub filename_template: String,
    pub ultra_fast: bool,
    pub save_with_screenshot: bool,
    pub only_dataframes: bool,
    pub only_wave: bool,
}

impl Default for CsvExportConfig {
    fn default() -> Self {
        Self {
            snapshot_dir: String::new(),
            filename_template: "scope_${DateTime}".to_owned(),
            ultra_fast: false,
            save_with_screenshot: false,
            only_dataframes: false,
            only_wave: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_config_default_uses_viewer2000_native_baud() {
        let config = AppConfig::default();

        assert_eq!(config.baud, DEFAULT_SERIAL_BAUD);
        assert_eq!(config.baud, 3_125_000);
    }

    #[test]
    fn old_global_workspace_deserializes_as_legacy() {
        let old = r#"
port = "/dev/test"
baud = 230400

[workspace]
[[workspace.pinned]]
var_name = "control_ticks"
"#;

        let config: AppConfig = toml::from_str(old).unwrap();

        assert_eq!(config.port, "/dev/test");
        assert_eq!(config.baud, 230_400);
        assert_eq!(config.format_version, 1);
        assert_eq!(
            config.legacy_workspace.unwrap().pinned,
            vec![WatchRef {
                var_name: "control_ticks".to_owned(),
                ..WatchRef::default()
            }]
        );
        assert!(!config.legacy_migration_complete);
    }

    #[test]
    fn migrated_global_config_does_not_serialize_a_workspace() {
        let config = AppConfig {
            legacy_migration_complete: true,
            last_project_name: Some("demo".to_owned()),
            ..AppConfig::default()
        };

        let text = toml::to_string(&config).unwrap();

        assert!(!text.contains("[workspace]"));
        assert!(text.contains("last_project_name = \"demo\""));
    }

    #[test]
    fn app_config_without_voltage_protect_keeps_it_disabled() {
        let config: AppConfig = toml::from_str("port = \"/dev/test\"\n").unwrap();

        assert_eq!(config.voltage_protect, VoltageProtectConfig::default());
        assert!(!config.voltage_protect.enabled);
    }

    #[test]
    fn app_config_round_trips_voltage_protect() {
        let config = AppConfig {
            voltage_protect: VoltageProtectConfig {
                enabled: true,
                min_voltage: 24.5,
                max_voltage: 52.0,
            },
            ..AppConfig::default()
        };

        let text = toml::to_string_pretty(&config).unwrap();
        let restored: AppConfig = toml::from_str(&text).unwrap();

        assert_eq!(restored.voltage_protect, config.voltage_protect);
    }

    #[test]
    fn workspace_layout_defaults_to_continuous_varmap_refresh() {
        let workspace: WorkspaceState = toml::from_str(
            r#"
[layout]
varmap_split = 0.42
"#,
        )
        .unwrap();

        assert!(workspace.layout.varmap_continuous_refresh);
    }

    #[test]
    fn workspace_layout_defaults_to_standard_panel_visibility() {
        let workspace: WorkspaceState = toml::from_str(
            r#"
[layout]
varmap_split = 0.42
"#,
        )
        .unwrap();

        assert!(workspace.layout.show_wave_panel);
        assert!(!workspace.layout.show_console_panel);
        assert!(workspace.layout.show_selection_panel);
    }

    #[test]
    fn workspace_persists_wave_panel_visibility_and_ignores_the_old_system_toggle() {
        let workspace: WorkspaceState =
            toml::from_str("[layout]\nshow_wave_panel = false").unwrap();
        assert!(!workspace.layout.show_wave_panel);
        assert!(
            toml::to_string(&workspace)
                .unwrap()
                .contains("show_wave_panel = false")
        );

        let old: WorkspaceState = toml::from_str("[layout]\nshow_system_panel = false").unwrap();
        assert!(old.layout.show_wave_panel);
    }

    #[test]
    fn old_watch_refs_default_to_empty_write_history() {
        let workspace: WorkspaceState = toml::from_str(
            "[[watch]]\nvar_name = \"speed\"\nwrite_buf = \"12.5\"\nwrite_selected = true",
        )
        .unwrap();
        assert_eq!(workspace.watch[0].var_name, "speed");
        assert_eq!(workspace.watch[0].row, None);
        assert!(workspace.watch[0].write_history.is_empty());
    }

    #[test]
    fn workspace_watch_refs_preserve_rows_and_write_history() {
        let workspace: WorkspaceState = toml::from_str(
            "[[watch]]\nvar_name = \"speed\"\nrow = 5\nwrite_history = [\"12.5\", \"0\"]",
        )
        .unwrap();
        let restored: WorkspaceState =
            toml::from_str(&toml::to_string_pretty(&workspace).unwrap()).unwrap();
        assert_eq!(restored.watch, workspace.watch);
        assert_eq!(restored.watch[0].row, Some(5));
        assert_eq!(restored.watch[0].write_history, ["12.5", "0"]);
    }

    #[test]
    fn csv_export_modes_default_unchecked_and_persist() {
        let old: WorkspaceState =
            toml::from_str("[csv_export]\nsave_with_screenshot = true").unwrap();
        assert!(old.csv_export.save_with_screenshot);
        assert!(!old.csv_export.only_dataframes);
        assert!(!old.csv_export.only_wave);

        let configured: WorkspaceState =
            toml::from_str("[csv_export]\nonly_dataframes = true").unwrap();
        assert!(configured.csv_export.only_dataframes);
        assert!(!configured.csv_export.only_wave);
    }

    #[test]
    fn workspace_wave_control_defaults_follow_system_commands() {
        let workspace: WorkspaceState = toml::from_str(
            r#"
[acquisition]
prescaler = 2
"#,
        )
        .unwrap();

        assert!(workspace.wave_control.capture_on_system_start);
        assert!(workspace.wave_control.stop_on_system_stop);
    }

    #[test]
    fn autosave_waits_for_a_stable_debounce_window() {
        let start = Instant::now();
        let mut state = WorkspaceAutosaveState::new();
        state.reset(1);

        assert!(!state.observe(start, 2));
        assert!(!state.observe(start + Duration::from_secs(1), 2));
        assert!(!state.observe(start + Duration::from_millis(1500), 3));
        assert!(!state.observe(start + Duration::from_secs(3), 3));
        assert!(state.observe(start + Duration::from_millis(3500), 3));

        state.reset(3);
        assert!(!state.observe(start + Duration::from_secs(4), 3));
        assert!(state.remaining(start + Duration::from_secs(4)).is_none());
    }
}
