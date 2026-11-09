//! Settings page for the Script Runner's Python: the base interpreter, the
//! app-managed environment and its pip packages.
//!
//! App-agnostic (depends only on `crate::python` and the shared theme), so the
//! page is identical in every application that runs Python scripts.

use eframe::egui;

use crate::python::discovery::{Interpreter, MIN_VERSION};
use crate::python::env::{EnvStatus, PythonConfig, PythonRuntime};
use crate::theme;

const DOWNLOAD_URL: &str = "https://www.python.org/downloads/";
/// One-click mirror for networks where pypi.org is slow.
const TUNA_MIRROR: &str = "https://pypi.tuna.tsinghua.edu.cn/simple";
/// Offered for one-click install; scripts need none of them.
const SUGGESTED_PACKAGES: &[&str] = &["numpy", "scipy", "pandas"];

/// Transient UI input of the page.
#[derive(Default)]
pub struct PythonPageState {
    /// Package name typed into the Install box.
    pub install_input: String,
}

/// Draw the page. Returns true when `config` changed (caller persists it).
/// `run_active` locks every operation that would swap the environment out
/// from under a running script.
pub fn show_python_page(
    ui: &mut egui::Ui,
    runtime: &mut PythonRuntime,
    config: &mut PythonConfig,
    state: &mut PythonPageState,
    run_active: bool,
) -> bool {
    let mut changed = false;
    let busy = runtime.busy();
    let locked = busy || run_active;

    if let Some(label) = &runtime.job_label {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(egui::RichText::new(label).color(theme::TEXT_DEFAULT));
        });
        ui.add_space(4.0);
    } else if run_active {
        note(
            ui,
            "A script is running — environment changes wait until it ends.",
        );
    }

    // ---- Environment ----
    heading(ui, "Python environment");
    environment_status(ui, runtime);
    note(
        ui,
        "Scripts run in a private virtual environment created from the Python \
         you pick below. Your own Python installations are never modified.",
    );
    ui.add_space(10.0);

    // ---- Base interpreter ----
    heading(ui, "Base interpreter");
    if !runtime.scanned && !busy {
        runtime.scan();
    }
    let selected = config.base_interpreter.clone();
    // Rows that end in buttons lay out right to left: the buttons first, then
    // the combo box / text field takes exactly the width that is left. Sizing
    // it as "available width minus a guess" overflows whenever the buttons
    // are wider than the guess (and a long truncated path makes a ComboBox
    // fill the row whatever `width` says), and a resizable window grows to
    // fit the overflow, then overflows again: it widens on every repaint.
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .add_enabled(!busy, egui::Button::new("Browse..."))
                .clicked()
            {
                let mut dialog = rfd::FileDialog::new().set_title("Choose python.exe");
                if cfg!(windows) {
                    dialog = dialog.add_filter("Python", &["exe"]);
                }
                if let Some(path) = dialog.pick_file() {
                    config.base_interpreter = path.to_string_lossy().to_string();
                    changed = true;
                }
            }
            if ui.add_enabled(!busy, egui::Button::new("Rescan")).clicked() {
                runtime.scan();
            }
            let label = if selected.is_empty() {
                "Choose a Python...".to_string()
            } else {
                selected.clone()
            };
            egui::ComboBox::from_id_salt("python_base_interpreter")
                .width(ui.available_width())
                .selected_text(egui::RichText::new(label).monospace())
                .truncate()
                .show_ui(ui, |ui| {
                    for interp in &runtime.candidates {
                        let path = interp.executable.to_string_lossy().to_string();
                        let resp = ui.add_enabled(
                            interp.supported(),
                            egui::Button::selectable(path == selected, candidate_label(interp)),
                        );
                        if resp.clicked() {
                            config.base_interpreter = path;
                            changed = true;
                        }
                    }
                    if runtime.candidates.is_empty() {
                        ui.label(egui::RichText::new("(none found)").color(theme::TEXT_SUBDUED));
                    }
                });
        });
    });
    let supported = runtime.candidates.iter().any(Interpreter::supported);
    if runtime.scanned && !supported && !busy {
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(format!(
                "No Python {}.{} or newer was found on this computer.",
                MIN_VERSION.0, MIN_VERSION.1
            ))
            .color(theme::YELLOW),
        );
        ui.horizontal_wrapped(|ui| {
            ui.hyperlink_to("Download Python from python.org", DOWNLOAD_URL);
            ui.label(
                egui::RichText::new(
                    "— tick \"Add python.exe to PATH\" in the installer, then Rescan.",
                )
                .color(theme::TEXT_SUBDUED),
            );
        });
    }
    ui.add_space(6.0);
    let env_exists = !matches!(runtime.status, EnvStatus::Missing | EnvStatus::Unknown);
    let create_label = if env_exists {
        "Recreate environment"
    } else {
        "Create environment"
    };
    let can_create = !locked && !config.base_interpreter.trim().is_empty();
    let create = theme::action_button_w(ui, create_label, theme::GREEN, can_create, 170.0);
    if create {
        let base = std::path::PathBuf::from(config.base_interpreter.trim());
        runtime.create_env(&base, config);
    }
    if env_exists {
        note(
            ui,
            "Recreate rebuilds the environment from the selected Python and reinstalls \
             the packages you added — use it after upgrading or removing that Python.",
        );
    }
    ui.add_space(10.0);

    // ---- Packages ----
    heading(ui, "Packages");
    note(
        ui,
        "Scripts need no packages. Add libraries such as numpy here to analyse \
         captured data inside a script.",
    );
    let ready = matches!(runtime.status, EnvStatus::Ready(_));
    ui.horizontal(|ui| {
        ui.label("Index URL");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .button("TUNA mirror")
                .on_hover_text(TUNA_MIRROR)
                .clicked()
            {
                config.index_url = TUNA_MIRROR.to_string();
                changed = true;
            }
            if ui.button("Default").clicked() {
                config.index_url.clear();
                changed = true;
            }
            let resp = ui.add(
                egui::TextEdit::singleline(&mut config.index_url)
                    .hint_text("pypi.org (default)")
                    .desired_width(ui.available_width()),
            );
            changed |= resp.changed();
        });
    });
    let mut install: Option<Vec<String>> = None;
    ui.horizontal(|ui| {
        let resp = ui.add(
            egui::TextEdit::singleline(&mut state.install_input)
                .hint_text("package name, e.g. numpy")
                .desired_width(200.0),
        );
        let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let names: Vec<String> = state
            .install_input
            .split_whitespace()
            .map(str::to_string)
            .collect();
        let can_install = ready && !locked && !names.is_empty();
        if (theme::action_button_w(ui, "Install", theme::WIDGET_BG, can_install, 70.0)
            || (enter && can_install))
            && !names.is_empty()
        {
            install = Some(names);
            state.install_input.clear();
        }
        ui.add_space(8.0);
        for name in SUGGESTED_PACKAGES {
            let installed = runtime
                .packages
                .iter()
                .any(|p| p.name.eq_ignore_ascii_case(name));
            if ui
                .add_enabled(ready && !locked && !installed, egui::Button::new(*name))
                .clicked()
            {
                install = Some(vec![name.to_string()]);
            }
        }
    });
    if let Some(names) = install {
        for name in &names {
            if !config.packages.iter().any(|p| p.eq_ignore_ascii_case(name)) {
                config.packages.push(name.clone());
                changed = true;
            }
        }
        runtime.install(&names, config, false);
    }

    if ready {
        ui.add_space(4.0);
        let mut action: Option<(String, bool)> = None;
        egui::Grid::new("python_packages")
            .num_columns(3)
            .striped(true)
            .spacing([16.0, 2.0])
            .show(ui, |ui| {
                for package in &runtime.packages {
                    let added = config
                        .packages
                        .iter()
                        .any(|p| p.eq_ignore_ascii_case(&package.name));
                    let color = if added {
                        theme::TEXT_STRONG
                    } else {
                        theme::TEXT_DEFAULT
                    };
                    ui.label(egui::RichText::new(&package.name).color(color));
                    ui.label(egui::RichText::new(&package.version).color(theme::TEXT_SUBDUED));
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(!locked, egui::Button::new("Upgrade").small())
                            .clicked()
                        {
                            action = Some((package.name.clone(), true));
                        }
                        let removable = !package.name.eq_ignore_ascii_case("pip");
                        if ui
                            .add_enabled(!locked && removable, egui::Button::new("Remove").small())
                            .clicked()
                        {
                            action = Some((package.name.clone(), false));
                        }
                    });
                    ui.end_row();
                }
            });
        match action {
            Some((name, true)) => runtime.install(&[name], config, true),
            Some((name, false)) => {
                config.packages.retain(|p| !p.eq_ignore_ascii_case(&name));
                changed = true;
                runtime.uninstall(&[name]);
            }
            None => {}
        }
    }

    // ---- Output of the last operations ----
    if let Some(err) = &runtime.last_error {
        ui.add_space(6.0);
        ui.label(egui::RichText::new(format!("Last operation failed: {err}")).color(theme::RED));
    }
    if !runtime.log.is_empty() {
        ui.add_space(8.0);
        egui::CollapsingHeader::new("Output")
            .id_salt("python_job_output")
            .default_open(busy)
            .show(ui, |ui| {
                egui::Frame::NONE
                    .fill(theme::BG_BODY)
                    .inner_margin(6.0)
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("python_job_log")
                            .max_height(180.0)
                            .stick_to_bottom(true)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                for line in &runtime.log {
                                    ui.label(
                                        egui::RichText::new(line)
                                            .size(11.0)
                                            .monospace()
                                            .color(theme::TEXT_DEFAULT),
                                    );
                                }
                            });
                    });
            });
    }
    changed
}

fn environment_status(ui: &mut egui::Ui, runtime: &PythonRuntime) {
    let (color, text) = match &runtime.status {
        EnvStatus::Unknown => (theme::TEXT_SUBDUED, "Checking...".to_string()),
        EnvStatus::Missing => (
            theme::YELLOW,
            "Not set up — choose a Python below and create the environment.".to_string(),
        ),
        EnvStatus::Ready(interp) => (
            theme::GREEN,
            format!("Ready — Python {}", interp.version_text()),
        ),
        EnvStatus::Broken(why) => (theme::RED, format!("Broken — {why}")),
    };
    ui.horizontal_wrapped(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
        ui.painter().circle_filled(rect.center(), 4.0, color);
        ui.label(egui::RichText::new(text).color(theme::TEXT_STRONG));
    });
    ui.label(
        egui::RichText::new(runtime.env.dir.display().to_string())
            .size(11.0)
            .monospace()
            .color(theme::TEXT_SUBDUED),
    );
}

fn candidate_label(interp: &Interpreter) -> String {
    let mut label = format!(
        "{}  {}  ({})",
        interp.version_text(),
        interp.executable.display(),
        interp.source
    );
    if interp.is_venv {
        label.push_str(" [venv]");
    }
    if !interp.supported() {
        label.push_str(" — too old");
    }
    label
}

fn heading(ui: &mut egui::Ui, text: &str) {
    ui.label(
        egui::RichText::new(text)
            .strong()
            .size(13.0)
            .color(theme::TEXT_STRONG),
    );
    ui.add_space(2.0);
}

fn note(ui: &mut egui::Ui, text: &str) {
    ui.label(
        egui::RichText::new(text)
            .size(11.0)
            .color(theme::TEXT_SUBDUED),
    );
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use super::*;

    /// The page must fit the width it is given. If a row overflows, a
    /// resizable window grows to fit it, the page gets that width the next
    /// frame and overflows again: the window widens on every repaint.
    #[test]
    fn page_does_not_widen_a_resizable_window() {
        let mut runtime = PythonRuntime::new(PathBuf::from("python-env"), Arc::new(|| {}));
        runtime.scanned = true;
        let mut config = PythonConfig {
            base_interpreter:
                r"C:\Users\someone\AppData\Local\Programs\Python\Python312\python.exe".to_string(),
            ..Default::default()
        };
        let mut state = PythonPageState::default();
        let ctx = egui::Context::default();
        let mut widths = Vec::new();
        for frame in 0..30 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1600.0, 1000.0),
                )),
                events: vec![egui::Event::PointerMoved(egui::pos2(
                    300.0 + frame as f32,
                    300.0,
                ))],
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                let response = egui::Window::new("Settings")
                    .default_size([600.0, 400.0])
                    .resizable(true)
                    .show(ui.ctx(), |ui| {
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                show_python_page(ui, &mut runtime, &mut config, &mut state, false)
                            });
                    });
                if let Some(response) = response {
                    widths.push(response.response.rect.width());
                }
            });
            // No renderer here to upload the font atlas.
            output.textures_delta.clear();
        }
        let settled = widths[5];
        assert!(
            widths[5..].iter().all(|w| (w - settled).abs() < 0.5),
            "window width drifts: {widths:?}"
        );
    }
}
