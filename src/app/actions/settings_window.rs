//! The Settings window: application settings in one place, one page per
//! topic (Connection, Voltage Protect, Script Runner). Opened from the
//! Settings menu — each entry jumps to its page — and from the status bar's
//! connection entry.

use eframe::egui;

use crate::app::ScopeApp;
use crate::app::state::{SettingsPage, VOLTAGE_PROTECT_LIMIT_MAX};
use crate::console::LogLevel;
use crate::source::v2k::transport;
use crate::theme;

const BAUD_RATES: [u32; 6] = [115_200, 230_400, 460_800, 921_600, 1_500_000, 3_125_000];

impl ScopeApp {
    pub(in crate::app) fn show_settings_window(&mut self, ctx: &egui::Context) {
        if !self.ui.show_settings_window {
            self.ui.voltage_protect_draft = None;
            return;
        }
        let mut open = true;
        let frame = egui::Frame::window(&ctx.global_style()).fill(theme::BG_PANEL);
        egui::Window::new("Settings")
            .id(egui::Id::unique("settings_window"))
            .open(&mut open)
            .frame(frame)
            .default_size([760.0, 540.0])
            .min_size([560.0, 360.0])
            .resizable(true)
            .collapsible(false)
            .show(ctx, |ui| {
                ui.horizontal_top(|ui| {
                    ui.vertical(|ui| {
                        ui.set_width(140.0);
                        for page in SettingsPage::ALL {
                            let selected = self.ui.settings_page == page;
                            if ui
                                .add_sized(
                                    [140.0, 24.0],
                                    egui::Button::selectable(selected, page.label()),
                                )
                                .clicked()
                            {
                                self.ui.settings_page = page;
                            }
                        }
                    });
                    ui.separator();
                    ui.vertical(|ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("settings_page_scroll")
                            .auto_shrink([false, false])
                            .show(ui, |ui| match self.ui.settings_page {
                                SettingsPage::Connection => self.settings_connection_page(ui),
                                SettingsPage::VoltageProtect => {
                                    self.settings_voltage_protect_page(ui)
                                }
                                SettingsPage::ScriptRunner => self.settings_script_runner_page(ui),
                            });
                    });
                });
            });
        if !open {
            self.ui.show_settings_window = false;
        }
    }

    /// Jump to Settings › Script Runner (from the Script Runner window when
    /// Python is not set up).
    pub(in crate::app) fn open_script_runner_settings(&mut self) {
        self.ui.open_settings(SettingsPage::ScriptRunner);
    }

    fn settings_connection_page(&mut self, ui: &mut egui::Ui) {
        heading(ui, "Serial connection");
        let editable = self.hardware.can_configure_connection();
        ui.horizontal(|ui| {
            ui.label("Transport");
            ui.label(egui::RichText::new("Serial").color(theme::TEXT_SUBDUED));
            if ui
                .add_enabled(editable, egui::Button::new("Refresh ports"))
                .clicked()
            {
                self.hardware.serial_ports = transport::available_serial_ports();
                if !self.hardware.port.is_empty()
                    && !self.hardware.serial_ports.contains(&self.hardware.port)
                {
                    self.hardware
                        .serial_ports
                        .insert(0, self.hardware.port.clone());
                }
            }
        });
        ui.add_space(4.0);
        ui.add_enabled_ui(editable, |ui| {
            egui::Grid::new("settings_connection_grid")
                .num_columns(2)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Port");
                    egui::ComboBox::from_id_salt("settings_serial_port")
                        .width(220.0)
                        .selected_text(if self.hardware.port.is_empty() {
                            "Select serial port"
                        } else {
                            &self.hardware.port
                        })
                        .show_ui(ui, |ui| {
                            for port in self.hardware.serial_ports.clone() {
                                ui.selectable_value(&mut self.hardware.port, port.clone(), port);
                            }
                        });
                    ui.end_row();
                    ui.label("Baud rate");
                    egui::ComboBox::from_id_salt("settings_baud")
                        .width(220.0)
                        .selected_text(self.hardware.baud.to_string())
                        .show_ui(ui, |ui| {
                            for baud in BAUD_RATES {
                                ui.selectable_value(
                                    &mut self.hardware.baud,
                                    baud,
                                    baud.to_string(),
                                );
                            }
                        });
                    ui.end_row();
                });
        });
        ui.add_space(8.0);
        let can_connect = editable && !self.hardware.port.is_empty();
        if theme::action_button_w(ui, "Connect", theme::GREEN, can_connect, 110.0) {
            self.connect();
        }
        let note = if editable {
            "The port and baud rate are remembered for the next start."
        } else {
            "Disconnect to change the connection."
        };
        ui.label(
            egui::RichText::new(note)
                .size(11.0)
                .color(theme::TEXT_SUBDUED),
        );
    }

    fn settings_voltage_protect_page(&mut self, ui: &mut egui::Ui) {
        heading(ui, "Voltage Protect");
        ui.label(
            egui::RichText::new(
                "User system Start is available only while DC 1 and DC 2 both read \
                 between the min and max voltage.",
            )
            .color(theme::TEXT_SUBDUED),
        );
        ui.add_space(8.0);

        let applied = self.config.voltage_protect;
        let dc_voltage = self.dc_voltage_snapshot();
        let draft = self.ui.voltage_protect_draft.get_or_insert(applied);
        ui.checkbox(&mut draft.enabled, "Enable Voltage Protect");
        ui.add_space(6.0);
        ui.add_enabled_ui(draft.enabled, |ui| {
            egui::Grid::new("voltage_protect_limits")
                .num_columns(2)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Min voltage");
                    ui.add(voltage_limit_drag(&mut draft.min_voltage));
                    ui.end_row();
                    ui.label("Max voltage");
                    ui.add(voltage_limit_drag(&mut draft.max_voltage));
                    ui.end_row();
                });
        });
        let range_error = draft.range_error();
        if let Some(error) = range_error {
            ui.colored_label(theme::RED, error);
        }

        ui.add_space(8.0);
        ui.label(egui::RichText::new("Measured").strong());
        for (label, voltage) in dc_voltage.channels() {
            let (text, color) = match voltage {
                None => (format!("{label}: unavailable"), theme::TEXT_SUBDUED),
                Some(voltage) if range_error.is_some() => {
                    (format!("{label}: {voltage:.2} V"), theme::TEXT_SUBDUED)
                }
                Some(voltage) if draft.contains(voltage) => {
                    (format!("{label}: {voltage:.2} V (in range)"), theme::GREEN)
                }
                Some(voltage) => (
                    format!("{label}: {voltage:.2} V (out of range)"),
                    theme::RED,
                ),
            };
            ui.colored_label(color, text);
        }

        ui.add_space(12.0);
        let dirty = *draft != applied;
        let draft = *draft;
        let mut apply = false;
        ui.horizontal(|ui| {
            apply = theme::action_button_w(
                ui,
                "Apply",
                theme::GREEN,
                dirty && range_error.is_none(),
                90.0,
            );
            if theme::action_button_w(ui, "Revert", theme::WIDGET_BG, dirty, 90.0) {
                self.ui.voltage_protect_draft = Some(applied);
            }
            if dirty {
                ui.label(egui::RichText::new("Not applied yet").color(theme::YELLOW));
            }
        });
        if apply {
            self.apply_voltage_protect(draft);
        }
    }

    fn settings_script_runner_page(&mut self, ui: &mut egui::Ui) {
        let run_active = self.sequencer.run_active();
        let changed = crate::ui::python_settings::show_python_page(
            ui,
            &mut self.python,
            &mut self.config.python,
            &mut self.ui.python_page,
            run_active,
        );
        if changed && let Err(e) = self.config.save() {
            self.log
                .push(LogLevel::Warn, format!("Failed to save settings: {e}"));
        }
    }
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

fn voltage_limit_drag(value: &mut f64) -> egui::DragValue<'_> {
    egui::DragValue::new(value)
        .speed(0.1)
        .range(0.0..=VOLTAGE_PROTECT_LIMIT_MAX)
        .fixed_decimals(1)
        .suffix(" V")
}
