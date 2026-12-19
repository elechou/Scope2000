use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use eframe::egui;

use crate::app::ScopeApp;
use crate::console::LogLevel;
use crate::theme;
use crate::variable::natural_descriptor_cmp;
use crate::wave::csv::{
    CsvSnapshot, OverwritePending, TemplateValue, template_var_names, write_csv_file,
};
use crate::wave::pane::PaneKind;

impl ScopeApp {
    /// Variables the filename template names, as far as the catalog has them.
    pub(in crate::app) fn csv_template_var_indexes(&self) -> Vec<usize> {
        template_var_names(&self.csv.filename_template)
            .iter()
            .filter_map(|name| self.inspector.index_by_name(name))
            .collect()
    }

    /// Filename variables are read in the background without being listed
    /// anywhere. Fetch a newly named one at once.
    pub(in crate::app) fn sync_csv_template_vars(&mut self) {
        let indexes = self.csv_template_var_indexes();
        if indexes
            .iter()
            .any(|index| !self.csv.watched_template_vars.contains(index))
        {
            self.request_watch_read();
        }
        self.csv.watched_template_vars = indexes;
    }

    /// Descriptor indexes of the scalar export: filename variables, Variable
    /// Controller rows and all Dataframe rows.
    fn csv_scalar_indexes(&self) -> BTreeSet<usize> {
        let mut indexes: BTreeSet<usize> = self.csv_template_var_indexes().into_iter().collect();
        indexes.extend(
            self.inspector
                .watch_vars
                .iter()
                .filter_map(|watch| watch.descriptor_index),
        );
        for (_, tile) in self.viewport.tree.tiles.iter() {
            if let egui_tiles::Tile::Pane(pane) = tile
                && pane.kind == PaneKind::Dataframe
            {
                indexes.extend(
                    pane.series
                        .iter()
                        .filter_map(|series| self.inspector.index_by_name(&series.var_name)),
                );
            }
        }
        indexes
    }

    /// The scalar export, each variable once, sorted by name.
    pub(in crate::app) fn snapshot_dataframe_vars(&self) -> Vec<(String, Option<f64>)> {
        let mut vars: Vec<(String, Option<f64>)> = self
            .csv_scalar_indexes()
            .into_iter()
            .filter_map(|index| {
                let descriptor = self.inspector.descriptors.get(index)?;
                Some((descriptor.name.clone(), self.inspector.measured(index)))
            })
            .collect();
        vars.sort_by(|a, b| natural_descriptor_cmp(&a.0, &b.0).then_with(|| a.0.cmp(&b.0)));
        vars
    }

    pub(in crate::app) fn has_dataframe_csv_data(&self) -> bool {
        !self.csv_scalar_indexes().is_empty()
    }

    /// Build the export the CSV settings ask for.
    pub(in crate::app) fn snapshot_for_csv_export(&self) -> Result<CsvSnapshot, String> {
        if self.csv.only_dataframes {
            let dataframe_vars = self.snapshot_dataframe_vars();
            if dataframe_vars.is_empty() {
                return Err("No Dataframe data to save".to_owned());
            }
            return Ok(CsvSnapshot {
                dataframe_vars,
                channel_names: Vec::new(),
                times: Vec::new(),
                values: Vec::new(),
            });
        }
        let mut snapshot = self
            .snapshot_wave_data()
            .ok_or_else(|| "No wave data to save".to_owned())?;
        if !self.csv.only_wave {
            snapshot.dataframe_vars = self.snapshot_dataframe_vars();
        }
        Ok(snapshot)
    }

    /// Resolve a `${var}` filename token. A variable that was never read is an
    /// error, not 0: a file named `amp0.00` when the amplitude was 1.5 is
    /// worse than a failed save.
    pub(in crate::app) fn var_lookup(&self, name: &str) -> Result<TemplateValue, String> {
        let index = self
            .inspector
            .index_by_name(name)
            .ok_or_else(|| format!("Unknown variable: {name}"))?;
        let value = self
            .inspector
            .measured(index)
            .ok_or_else(|| format!("'{name}' waiting for value"))?;
        Ok(if self.inspector.descriptors[index].var.ty.is_float() {
            TemplateValue::Float(value)
        } else {
            TemplateValue::Int(value as i64)
        })
    }

    pub(in crate::app) fn snapshot_wave_data(&self) -> Option<CsvSnapshot> {
        let mut names: Vec<String> = self.plot_data.series.keys().cloned().collect();
        names.sort();

        let mut times = None;
        let mut values = Vec::new();
        let mut channel_names = Vec::new();
        for name in names {
            let Some(series) = self.plot_data.series.get(&name) else {
                continue;
            };
            if series.points.is_empty() {
                continue;
            }
            if times.is_none() {
                times = Some(series.points.iter().map(|point| point.x).collect());
            }
            values.push(series.points.iter().map(|point| point.y).collect());
            channel_names.push(name);
        }

        let times = times?;
        (!channel_names.is_empty()).then_some(CsvSnapshot {
            dataframe_vars: Vec::new(),
            channel_names,
            times,
            values,
        })
    }

    pub(in crate::app) fn poll_csv_save(&mut self) {
        let result = self.csv.save_rx.as_ref().and_then(|rx| rx.try_recv().ok());
        if let Some(result) = result {
            self.csv.save_rx = None;
            match result {
                Ok(path) => self
                    .log
                    .push(LogLevel::Notice, format!("CSV saved: {}", path.display())),
                Err(error) => self
                    .log
                    .push(LogLevel::Error, format!("CSV save failed: {error}")),
            }
        }

        let result = self
            .csv
            .screenshot_save_rx
            .as_ref()
            .and_then(|rx| match rx.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Empty) => None,
                // egui dropped the request without capturing a frame.
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err("no frame was captured".to_owned()))
                }
            });
        if let Some(result) = result {
            self.csv.screenshot_save_rx = None;
            match result {
                Ok(path) => self.log.push(
                    LogLevel::Notice,
                    format!("Screenshot saved: {}", path.display()),
                ),
                Err(error) => self
                    .log
                    .push(LogLevel::Error, format!("Screenshot save failed: {error}")),
            }
        }
    }

    pub(in crate::app) fn save_csv_with_dialog(&mut self, ctx: &egui::Context) {
        let snapshot = match self.snapshot_for_csv_export() {
            Ok(snapshot) => snapshot,
            Err(message) => {
                self.log.push(LogLevel::Warn, message);
                return;
            }
        };

        let dialog_dir = resolve_snapshot_dir(&self.csv.snapshot_dir);
        let dialog = rfd::FileDialog::new()
            .add_filter("CSV", &["csv"])
            .set_file_name(if self.csv.only_dataframes {
                "dataframes.csv"
            } else {
                "scope2000.csv"
            })
            .set_directory(dialog_dir);

        if let Some(path) = dialog.save_file() {
            let screenshot_path = screenshot_path_for_csv(&path, self.csv.save_with_screenshot);
            self.begin_csv_export(ctx, path, snapshot, screenshot_path);
        }
    }

    pub(in crate::app) fn quick_snapshot(&mut self, ctx: &egui::Context) {
        let snapshot = match self.snapshot_for_csv_export() {
            Ok(snapshot) => snapshot,
            Err(message) => {
                self.log.push(LogLevel::Warn, message);
                return;
            }
        };

        let lookup = |name: &str| self.var_lookup(name);
        let filename = match evaluate_template(&self.csv.filename_template, &lookup) {
            Ok(filename) => filename,
            Err(error) => {
                self.log
                    .push(LogLevel::Error, format!("Template error: {error}"));
                return;
            }
        };
        let csv_path = resolve_snapshot_dir(&self.csv.snapshot_dir).join(format!("{filename}.csv"));
        let screenshot_path = screenshot_path_for_csv(&csv_path, self.csv.save_with_screenshot);
        if csv_path.exists() || screenshot_path.as_ref().is_some_and(|path| path.exists()) {
            self.csv.overwrite_pending = Some(OverwritePending {
                csv_path,
                screenshot_path,
                snapshot,
            });
        } else {
            self.begin_csv_export(ctx, csv_path, snapshot, screenshot_path);
        }
    }

    fn begin_csv_export(
        &mut self,
        ctx: &egui::Context,
        csv_path: PathBuf,
        snapshot: CsvSnapshot,
        screenshot_path: Option<PathBuf>,
    ) {
        self.csv.save_rx = Some(spawn_csv_write(csv_path, snapshot));
        if let Some(path) = screenshot_path {
            self.csv.screenshot_save_rx = Some(request_screenshot_write(ctx, path));
        }
    }

    pub(in crate::app) fn show_overwrite_modal(&mut self, ui: &egui::Ui) {
        if self.csv.overwrite_pending.is_none() {
            return;
        }

        let mut action = None;
        egui::Modal::new(egui::Id::unique("csv_overwrite_modal")).show(ui.ctx(), |ui| {
            ui.set_width(400.0);
            ui.vertical_centered(|ui| {
                ui.add_space(8.0);
                theme::modal_title(ui, "File already exists");
                ui.add_space(4.0);
                if let Some(ref pending) = self.csv.overwrite_pending {
                    if pending.csv_path.exists() {
                        ui.label(pending.csv_path.display().to_string());
                    }
                    if let Some(path) = pending
                        .screenshot_path
                        .as_ref()
                        .filter(|path| path.exists())
                    {
                        ui.label(path.display().to_string());
                    }
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    let spacing = ui.spacing().item_spacing.x;
                    let btn_total = 60.0 * 2.0 + spacing;
                    ui.add_space(((ui.available_width() - btn_total) / 2.0).max(0.0));
                    if theme::modal_button(ui, "Overwrite", theme::RED) {
                        action = Some(true);
                    }
                    if theme::modal_button(ui, "Cancel", theme::WIDGET_BG) {
                        action = Some(false);
                    }
                });
                ui.add_space(4.0);
            });
        });

        match action {
            Some(true) => {
                let pending = self
                    .csv
                    .overwrite_pending
                    .take()
                    .expect("pending overwrite");
                self.begin_csv_export(
                    ui.ctx(),
                    pending.csv_path,
                    pending.snapshot,
                    pending.screenshot_path,
                );
            }
            Some(false) => {
                self.csv.overwrite_pending = None;
            }
            None => {}
        }
    }
}

fn resolve_snapshot_dir(configured_dir: &str) -> PathBuf {
    let configured_dir = configured_dir.trim();
    if !configured_dir.is_empty() {
        return PathBuf::from(configured_dir);
    }

    dirs::download_dir()
        .or_else(dirs::home_dir)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."))
}

fn screenshot_path_for_csv(csv_path: &Path, enabled: bool) -> Option<PathBuf> {
    enabled.then(|| csv_path.with_extension("png"))
}

fn write_screenshot_png(path: &Path, image: &egui::ColorImage) -> Result<(), String> {
    let width = u32::try_from(image.size[0])
        .map_err(|_| format!("Screenshot width is too large: {}", image.size[0]))?;
    let height = u32::try_from(image.size[1])
        .map_err(|_| format!("Screenshot height is too large: {}", image.size[1]))?;
    let mut rgba = Vec::with_capacity(image.pixels.len() * 4);
    for pixel in &image.pixels {
        rgba.extend_from_slice(&pixel.to_srgba_unmultiplied());
    }

    image::save_buffer_with_format(
        path,
        &rgba,
        width,
        height,
        image::ColorType::Rgba8,
        image::ImageFormat::Png,
    )
    .map_err(|error| error.to_string())
}

/// Screenshot the next frame and write it to `path` off the UI thread.
fn request_screenshot_write(
    ctx: &egui::Context,
    path: PathBuf,
) -> mpsc::Receiver<Result<PathBuf, String>> {
    let (tx, rx) = mpsc::channel();
    let repaint = ctx.clone();
    ctx.request_screenshot(move |image| {
        std::thread::spawn(move || {
            let result = write_screenshot_png(&path, &image).map(|()| path);
            let _ = tx.send(result);
            repaint.request_repaint();
        });
    });
    rx
}

/// The filename template language lives in `wave::csv`.
pub(in crate::app) use crate::wave::csv::evaluate_template;

fn spawn_csv_write(
    path: PathBuf,
    snapshot: CsvSnapshot,
) -> mpsc::Receiver<Result<PathBuf, String>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let result = write_csv_file(&path, &snapshot).map(|()| path);
        let _ = tx.send(result);
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::VarType;
    use crate::variable::WatchEntry;
    use crate::variable::test_support::{param, param_of};

    #[test]
    fn snapshot_dir_keeps_non_empty_config() {
        let path = if cfg!(windows) {
            r"C:\scope2000\captures"
        } else {
            "/tmp/scope2000/captures"
        };

        assert_eq!(resolve_snapshot_dir(path), PathBuf::from(path));
        assert_eq!(
            resolve_snapshot_dir(&format!("  {path}  ")),
            PathBuf::from(path)
        );
    }

    #[test]
    fn empty_snapshot_dir_uses_platform_default() {
        let expected = dirs::download_dir()
            .or_else(dirs::home_dir)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));

        assert_eq!(resolve_snapshot_dir(""), expected);
        assert_eq!(resolve_snapshot_dir(" \t"), expected);
    }

    #[test]
    fn screenshot_path_uses_csv_stem_when_enabled() {
        let csv_path = PathBuf::from("scope_20260708_120000.csv");

        assert_eq!(
            screenshot_path_for_csv(&csv_path, true),
            Some(PathBuf::from("scope_20260708_120000.png"))
        );
        assert_eq!(screenshot_path_for_csv(&csv_path, false), None);
    }

    fn harness() -> ScopeApp {
        crate::app::test_support::test_harness(None).app
    }

    #[test]
    fn scalar_export_unions_deduplicates_and_sorts_every_shown_variable() {
        let mut app = harness();
        app.inspector.set_descriptors(vec![
            param("rotor.rpm"),
            param("ctrl_v10"),
            param("ctrl_v2"),
            param("df_alpha"),
            param("never_read"),
        ]);
        app.inspector.values = vec![Some(1500.123456), Some(10.5), Some(2.25), Some(-3.5), None];

        // Filename variables, Variable Controller and Dataframes overlap.
        app.csv.filename_template = "run_${rotor.rpm:.0f}_${ctrl_v2:.1f}".to_owned();
        for (row, name) in ["ctrl_v10", "ctrl_v2", "never_read"]
            .into_iter()
            .enumerate()
        {
            app.inspector.watch_vars.push(WatchEntry {
                var_name: name.to_owned(),
                descriptor_index: app.inspector.index_by_name(name),
                row,
                write_buf: String::new(),
                write_history: Vec::new(),
            });
        }
        app.add_dataframe_with(&["df_alpha".to_owned(), "ctrl_v10".to_owned()]);

        let scalars = app.snapshot_dataframe_vars();
        assert_eq!(
            scalars,
            vec![
                ("ctrl_v2".to_owned(), Some(2.25)),
                ("ctrl_v10".to_owned(), Some(10.5)),
                ("df_alpha".to_owned(), Some(-3.5)),
                ("never_read".to_owned(), None),
                ("rotor.rpm".to_owned(), Some(1500.123456)),
            ]
        );

        // Without wave data only the scalar-only mode has something to save.
        assert!(app.snapshot_for_csv_export().is_err());
        app.csv.only_dataframes = true;
        let snapshot = app.snapshot_for_csv_export().expect("scalars only");
        assert_eq!(snapshot.dataframe_vars, scalars);
        assert!(snapshot.channel_names.is_empty() && snapshot.times.is_empty());

        app.plot_data.push("ch_a", 0.0, 0.1);
        app.plot_data.push("ch_a", 0.001, 0.2);
        app.csv.only_dataframes = false;
        let snapshot = app.snapshot_for_csv_export().expect("both");
        assert_eq!(snapshot.dataframe_vars, scalars);
        assert_eq!(snapshot.channel_names, ["ch_a"]);
        assert_eq!(snapshot.times.len(), 2);

        app.csv.only_wave = true;
        let snapshot = app.snapshot_for_csv_export().expect("wave only");
        assert!(snapshot.dataframe_vars.is_empty());
        assert_eq!(snapshot.channel_names, ["ch_a"]);
    }

    #[test]
    fn filename_variables_read_as_their_native_type_or_say_why_not() {
        let mut app = harness();
        app.inspector.set_descriptors(vec![
            param_of("mode", VarType::I16),
            param_of("steps", VarType::I32),
            param_of("count", VarType::U32),
            param("vdc"),
            param("cold"),
        ]);
        app.inspector.values = vec![Some(3.0), Some(-42.0), Some(0.0), Some(12.5), None];

        let lookup = |name: &str| app.var_lookup(name);
        assert_eq!(
            evaluate_template(
                "run\n${mode}\n${steps}\n${count}\n${vdc}\n${vdc:.1f}",
                &lookup
            )
            .unwrap(),
            "run_3_-42_0_12.500000_12.5"
        );
        assert_eq!(
            app.var_lookup("cold").unwrap_err(),
            "'cold' waiting for value"
        );
        assert_eq!(
            app.var_lookup("nope").unwrap_err(),
            "Unknown variable: nope"
        );
    }
}
