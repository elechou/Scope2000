use super::voltage_protect_state::VoltageProtectConfig;

pub(crate) struct UiState {
    /// The Variable List window and its filter text.
    pub show_all_variables: bool,
    pub source_filter: String,
    pub stop_warning_action: Option<&'static str>,
    pub show_project_switch_warning: bool,
    pub show_system_panel: bool,
    pub show_console_panel: bool,
    pub show_selection_panel: bool,
    pub show_device_info_window: bool,
    pub show_current_sensor_calibration: bool,
    pub show_about_window: bool,
    /// The Settings window and the page it shows.
    pub show_settings_window: bool,
    pub settings_page: SettingsPage,
    /// Draft edited on the Settings › Voltage Protect page; `None` until the
    /// page is shown (then seeded from the applied configuration).
    pub voltage_protect_draft: Option<VoltageProtectConfig>,
    /// Input state of the Settings › Script Runner page.
    pub python_page: crate::ui::python_settings::PythonPageState,
    /// Script Runner popup window (floating, shadow-free).
    pub show_script_window: bool,
    /// Outer rect of the Script Runner window, recorded whenever it is shown
    /// expanded. Persisted per project like the panel sizes below.
    pub script_window_rect: Option<eframe::egui::Rect>,
    /// One-shot: force `script_window_rect` onto the window on its next show
    /// (set when a project's workspace is restored).
    pub apply_script_window_rect: bool,
    /// Keep refreshing Dataframe rows at their configured intervals.
    pub varmap_continuous_refresh: bool,
    /// When Some, the "Clear Dataframe" confirmation modal is open for this pane.
    pub pending_clear_dataframe: Option<egui_tiles::TileId>,
    /// Set by a Dataframe's "Add Variables from Text" button; opens the window
    /// below for that pane at the start of the next frame.
    pub text_import_request: Option<egui_tiles::TileId>,
    /// The "Add Variables from Text" window (floating, shadow-free).
    pub text_import: crate::ui::text_import::TextImportState,
    pub data_panel_width: Option<f32>,
    pub selection_panel_width: Option<f32>,
    pub console_height: Option<f32>,
    pub apply_panel_sizes: bool,
}

/// Pages of the Settings window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SettingsPage {
    Connection,
    VoltageProtect,
    ScriptRunner,
}

impl SettingsPage {
    pub const ALL: [SettingsPage; 3] = [
        SettingsPage::Connection,
        SettingsPage::VoltageProtect,
        SettingsPage::ScriptRunner,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SettingsPage::Connection => "Connection",
            SettingsPage::VoltageProtect => "Voltage Protect",
            SettingsPage::ScriptRunner => "Script Runner",
        }
    }
}

impl UiState {
    /// Show the Settings window on `page`.
    pub fn open_settings(&mut self, page: SettingsPage) {
        self.settings_page = page;
        self.show_settings_window = true;
    }
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            show_all_variables: false,
            source_filter: String::new(),
            stop_warning_action: None,
            show_project_switch_warning: false,
            show_system_panel: true,
            show_console_panel: false,
            show_selection_panel: true,
            show_device_info_window: false,
            show_current_sensor_calibration: false,
            show_about_window: false,
            show_settings_window: false,
            settings_page: SettingsPage::Connection,
            voltage_protect_draft: None,
            python_page: Default::default(),
            show_script_window: false,
            script_window_rect: None,
            apply_script_window_rect: false,
            varmap_continuous_refresh: true,
            pending_clear_dataframe: None,
            text_import_request: None,
            text_import: Default::default(),
            data_panel_width: None,
            selection_panel_width: None,
            console_height: None,
            apply_panel_sizes: false,
        }
    }
}
