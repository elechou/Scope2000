#[path = "csv_export.rs"]
pub(crate) mod csv_export;
#[path = "events.rs"]
mod events;
#[path = "panes.rs"]
mod panes;
#[path = "project.rs"]
mod project;
#[path = "sequencer.rs"]
mod sequencer;
#[path = "sequencer_window.rs"]
mod sequencer_window;
#[path = "settings_window.rs"]
mod settings_window;
#[path = "source_commands.rs"]
pub(in crate::app) mod source_commands;
#[path = "update.rs"]
mod update;
#[path = "workspace.rs"]
mod workspace;
