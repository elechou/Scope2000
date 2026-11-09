#[path = "calibration_state.rs"]
mod calibration_state;
#[path = "hardware_state.rs"]
mod hardware_state;
#[path = "project_state.rs"]
mod project_state;
#[path = "sequencer_state.rs"]
pub(in crate::app) mod sequencer_state;
#[path = "status_snapshot_state.rs"]
mod status_snapshot_state;
#[path = "ui_state.rs"]
mod ui_state;
#[path = "update_state.rs"]
mod update_state;
#[path = "viewport_state.rs"]
mod viewport_state;
#[path = "voltage_protect_state.rs"]
mod voltage_protect_state;
#[path = "workspace_state.rs"]
mod workspace_state;

pub(crate) use self::{
    calibration_state::{
        CALIBRATION_READ_NAMES, CALIBRATION_READ_PERIOD, CALIBRATION_STATUS_READ_NAMES,
        CALIBRATION_STATUS_READ_PERIOD, CalibrationCommandResult, CalibrationGate,
        CalibrationGateInput, CalibrationHealthLevel, CalibrationSnapshot, CalibrationState,
        applied_source_label, cal_result_label, cal_state_label, calibration_gate,
        store_result_label,
    },
    hardware_state::HardwareState,
    project_state::{
        LocalBuildScan, LocalProject, MutationPolicy, PROJECT_MANAGER_SPLIT_DEFAULT,
        ProjectBinding, ProjectCandidate, ProjectContext, ProjectStatus, UNTITLED_PROJECT,
        UnresolvedRefs, WorkspaceStore, refresh_local_build, scan_project_directory,
    },
    sequencer_state::SequencerState,
    status_snapshot_state::DcVoltageSnapshot,
    ui_state::{SettingsPage, UiState, VARMAP_SPLIT_DEFAULT},
    update_state::{ReleaseUpdate, UpdateCheckState, UpdateCheckStatus},
    viewport_state::ViewportState,
    voltage_protect_state::{VOLTAGE_PROTECT_LIMIT_MAX, VoltageProtectConfig},
    workspace_state::{
        AppConfig, CsvExportConfig, WORKSPACE_AUTOSAVE_DEBOUNCE, WatchRef, WorkspaceAutosaveState,
        WorkspaceState,
    },
};
