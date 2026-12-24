use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use eframe::egui;

use crate::app::ScopeApp;
use crate::console::LogLevel;
use crate::theme;
use crate::variable::InspectorView;
use crate::wave::csv::{
    CsvExport, CsvSnapshot, ExportPaths, OverwritePending, TemplateValue, VarRow,
    template_var_names, write_csv_file, write_vars_csv,
};
use crate::wave::pane::PaneKind;

/// The table name of the wave's line in a `.vars.csv`.
const WAVE_TABLE: &str = "Wave";

/// One table of a `.vars.csv`.
struct CsvTable<'a> {
    name: &'a str,
    /// `None` for variables no table shows.
    view: Option<InspectorView>,
    /// Descriptor indexes, each once, in display order.
    vars: Vec<usize>,
}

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

    /// The tables that have something to save: the Dataframes in Wave Layout
    /// order, then the Variable Controller. Filename variables that no table
    /// shows follow as `Filename`.
    fn csv_tables(&self) -> Vec<CsvTable<'_>> {
        let mut dataframes: Vec<_> = self
            .viewport
            .tree
            .tiles
            .iter()
            .filter_map(|(&id, tile)| match tile {
                egui_tiles::Tile::Pane(pane) if pane.kind == PaneKind::Dataframe => {
                    Some((id, pane))
                }
                _ => None,
            })
            .collect();
        let order = &self.viewport.blueprint_order;
        dataframes.sort_by_key(|(id, _)| {
            let position = order.iter().position(|other| other == id);
            (position.unwrap_or(usize::MAX), id.0)
        });

        let mut tables: Vec<CsvTable<'_>> = dataframes
            .into_iter()
            .map(|(id, pane)| CsvTable {
                name: &pane.name,
                view: Some(InspectorView::Dataframe(id)),
                vars: pane
                    .series
                    .iter()
                    .filter_map(|series| self.inspector.index_by_name(&series.var_name))
                    .collect(),
            })
            .collect();
        tables.push(CsvTable {
            name: "Variable Controller",
            view: Some(InspectorView::Controller),
            vars: self
                .inspector
                .watch_vars
                .iter()
                .filter_map(|watch| watch.descriptor_index)
                .collect(),
        });
        let mut filename_only = self.csv_template_var_indexes();
        filename_only.retain(|index| !tables.iter().any(|table| table.vars.contains(index)));
        tables.push(CsvTable {
            name: "Filename",
            view: None,
            vars: filename_only,
        });

        for table in &mut tables {
            let mut seen = HashSet::new();
            table.vars.retain(|&index| seen.insert(index));
        }
        tables.retain(|table| !table.vars.is_empty());
        tables
    }

    /// What every table shows right now. A variable shown by several tables is
    /// in each of them, with the value and time that table has.
    fn snapshot_tables(&self) -> Vec<VarRow> {
        let mut rows = Vec::new();
        // Panes can be renamed freely, but one name must stay one table.
        let mut used_names = HashSet::from([WAVE_TABLE.to_owned()]);
        for CsvTable { name, view, vars } in self.csv_tables() {
            let mut table = name.to_owned();
            let mut n = 2;
            while !used_names.insert(table.clone()) {
                table = format!("{name} ({n})");
                n += 1;
            }
            for index in vars {
                let reading = match view {
                    Some(view) => self.inspector.shown(view, index),
                    None => self.inspector.measured(index),
                };
                rows.push(VarRow {
                    table: table.clone(),
                    read_at: reading.map(|reading| reading.read_at),
                    variable: self.inspector.descriptors[index].name.clone(),
                    value: reading.map(|reading| reading.value),
                });
            }
        }
        rows
    }

    pub(in crate::app) fn has_dataframe_csv_data(&self) -> bool {
        !self.csv_tables().is_empty()
    }

    /// Freeze what a save writes, according to the CSV settings.
    fn snapshot_for_csv_export(&self) -> Result<CsvExport, String> {
        if self.csv.only_dataframes {
            let vars = self.snapshot_tables();
            if vars.is_empty() {
                return Err("No Dataframe data to save".to_owned());
            }
            return Ok(CsvExport { wave: None, vars });
        }
        let wave = self
            .snapshot_wave_data()
            .ok_or_else(|| "No wave data to save".to_owned())?;
        let mut vars = Vec::new();
        if !self.csv.only_wave {
            vars = self.snapshot_tables();
        }
        if !vars.is_empty() {
            // The wave has a time axis of its own. This line places it on the
            // clock the tables are stamped with.
            let received = VarRow {
                table: WAVE_TABLE.to_owned(),
                read_at: self.wave.frame_received_at,
                variable: String::new(),
                value: None,
            };
            vars.insert(0, received);
        }
        Ok(CsvExport {
            wave: Some(wave),
            vars,
        })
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
            .ok_or_else(|| format!("'{name}' waiting for value"))?
            .value;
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
                Ok(paths) => {
                    let mut message = String::from("CSV saved: ");
                    for (i, path) in paths.iter().enumerate() {
                        if i == 0 {
                            message += &path.display().to_string();
                        } else if let Some(name) = path.file_name() {
                            message += &format!(" + {}", name.to_string_lossy());
                        }
                    }
                    self.log.push(LogLevel::Notice, message);
                }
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
        let export = match self.snapshot_for_csv_export() {
            Ok(export) => export,
            Err(message) => {
                self.log.push(LogLevel::Warn, message);
                return;
            }
        };

        let dialog_dir = resolve_snapshot_dir(&self.csv.snapshot_dir);
        let dialog = rfd::FileDialog::new()
            .add_filter("CSV", &["csv"])
            .set_file_name(if self.csv.only_dataframes {
                "dataframes.vars.csv"
            } else {
                "scope2000.csv"
            })
            .set_directory(dialog_dir);

        if let Some(path) = dialog.save_file() {
            // The dialog has asked about replacing `path` itself, but knows
            // nothing about the files next to it.
            let confirmed = path.exists();
            let paths = ExportPaths::new(path, &export, self.csv.save_with_screenshot);
            self.export_or_confirm(ctx, paths, export, confirmed);
        }
    }

    pub(in crate::app) fn quick_snapshot(&mut self, ctx: &egui::Context) {
        let export = match self.snapshot_for_csv_export() {
            Ok(export) => export,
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
        let extension = if export.wave.is_some() {
            "csv"
        } else {
            "vars.csv"
        };
        let path =
            resolve_snapshot_dir(&self.csv.snapshot_dir).join(format!("{filename}.{extension}"));
        let paths = ExportPaths::new(path, &export, self.csv.save_with_screenshot);
        self.export_or_confirm(ctx, paths, export, false);
    }

    /// Save, unless that would overwrite files and nobody `confirmed` it yet.
    fn export_or_confirm(
        &mut self,
        ctx: &egui::Context,
        paths: ExportPaths,
        export: CsvExport,
        confirmed: bool,
    ) {
        if confirmed || paths.existing().is_empty() {
            self.begin_csv_export(ctx, paths, export);
        } else {
            self.csv.overwrite_pending = Some(OverwritePending { paths, export });
        }
    }

    fn begin_csv_export(&mut self, ctx: &egui::Context, paths: ExportPaths, export: CsvExport) {
        if let Some(path) = paths.screenshot.clone() {
            self.csv.screenshot_save_rx = Some(request_screenshot_write(ctx, path));
        }
        self.csv.save_rx = Some(spawn_csv_write(paths, export));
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
                    for path in pending.paths.existing() {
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
                self.begin_csv_export(ui.ctx(), pending.paths, pending.export);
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

/// Write the CSV files on a background thread. The receiver yields the files
/// written once that is done.
fn spawn_csv_write(
    paths: ExportPaths,
    export: CsvExport,
) -> mpsc::Receiver<Result<Vec<PathBuf>, String>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let write = || -> Result<Vec<PathBuf>, String> {
            let mut written = Vec::new();
            if let (Some(path), Some(wave)) = (paths.wave, &export.wave) {
                write_csv_file(&path, wave).map_err(|e| format!("{}: {e}", path.display()))?;
                written.push(path);
            }
            if let Some(path) = paths.vars {
                write_vars_csv(&path, &export.vars)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                written.push(path);
            }
            Ok(written)
        };
        let _ = tx.send(write());
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::{ReadTarget, VarType};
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

    fn at(seconds: i64) -> chrono::DateTime<chrono::Local> {
        chrono::DateTime::from_timestamp(seconds, 0).unwrap().into()
    }

    fn harness() -> ScopeApp {
        crate::app::test_support::test_harness(None).app
    }

    #[test]
    fn tables_are_saved_as_they_are_shown_each_with_its_own_time() {
        use crate::wave::pane::ViewPane;

        let mut app = harness();
        app.inspector
            .set_descriptors(["rpm", "vdc", "cold", "amp"].map(param).to_vec());
        let mut tiles = egui_tiles::Tiles::default();
        let ids = [&["rpm", "vdc", "rpm"][..], &["rpm", "cold", "gone"]].map(|vars| {
            let mut pane = ViewPane::new("Live", PaneKind::Dataframe);
            for var in vars {
                pane.add_series((*var).into(), egui::Color32::WHITE);
            }
            tiles.insert_pane(pane)
        });
        let root = tiles.insert_vertical_tile(ids.to_vec());
        app.viewport.tree = egui_tiles::Tree::new(egui::Id::unique("save_test"), root, tiles);
        // The Wave Layout list was reordered: the second table comes first.
        app.viewport.blueprint_order = vec![ids[1], ids[0]];
        app.inspector.watch_vars.push(WatchEntry {
            var_name: "vdc".into(),
            descriptor_index: Some(1),
            row: 0,
            write_buf: String::new(),
            write_history: Vec::new(),
        });
        app.csv.filename_template = "run_${rpm}_${amp}".to_owned();
        app.poll_watch_reads();

        let mut read = |indexes: &[usize], value: f32, target, seconds| {
            let values = vec![value.to_bits(); indexes.len()];
            app.inspector
                .update_values(indexes, values, &target, at(seconds));
        };
        read(&[0, 1, 3], 1.0, ReadTarget::AllViews, 100);
        let first = InspectorView::Dataframe(ids[0]);
        read(&[0, 1], 2.5, ReadTarget::Views(vec![first]), 200);

        let row = |table: &str, variable: &str, reading: Option<(f64, i64)>| VarRow {
            table: table.into(),
            read_at: reading.map(|(_, seconds)| at(seconds)),
            variable: variable.into(),
            value: reading.map(|(value, _)| value),
        };
        let tables = vec![
            row("Live", "rpm", Some((1.0, 100))),
            row("Live", "cold", None),
            row("Live (2)", "rpm", Some((2.5, 200))),
            row("Live (2)", "vdc", Some((2.5, 200))),
            row("Variable Controller", "vdc", Some((1.0, 100))),
            row("Filename", "amp", Some((1.0, 100))),
        ];

        // Without a wave there is only something to save as "Only Dataframes".
        assert!(app.snapshot_for_csv_export().is_err());
        app.csv.only_dataframes = true;
        let export = app.snapshot_for_csv_export().expect("tables only");
        assert!(export.wave.is_none());
        assert_eq!(export.vars, tables);

        app.csv.only_dataframes = false;
        app.plot_data.push("ch_a", 0.0, 0.1);
        app.plot_data.push("ch_a", 0.001, 0.2);
        app.wave.frame_received_at = Some(at(300));
        let export = app.snapshot_for_csv_export().expect("both");
        let wave = export.wave.expect("wave");
        assert_eq!(wave.channel_names, ["ch_a"]);
        assert_eq!(wave.times.len(), 2);
        assert_eq!(export.vars[0].table, WAVE_TABLE);
        assert_eq!(export.vars[0].read_at, Some(at(300)));
        assert_eq!(export.vars[1..], tables);

        app.csv.only_wave = true;
        let export = app.snapshot_for_csv_export().expect("wave only");
        assert!(export.wave.is_some());
        assert!(export.vars.is_empty());
    }

    #[test]
    fn quick_snapshot_writes_both_files_and_asks_before_replacing_either() {
        let mut app = harness();
        let dir = std::env::temp_dir().join(format!("scope2000_save_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        app.inspector.set_descriptors(vec![param("rpm")]);
        app.inspector.set_latest(&[Some(1500.0)]);
        app.csv.snapshot_dir = dir.to_string_lossy().into_owned();
        app.csv.filename_template = "run_${rpm:.1f}".into();
        app.plot_data.push("ch_a", 0.0, 0.5);

        let ctx = egui::Context::default();
        app.quick_snapshot(&ctx);
        let rx = app.csv.save_rx.take().expect("saving");
        let wait = std::time::Duration::from_secs(5);
        let written = rx.recv_timeout(wait).unwrap().expect("written");
        let files = ["run_1500.0.csv", "run_1500.0.vars.csv"].map(|name| dir.join(name));
        assert_eq!(written, files);
        let text = files
            .each_ref()
            .map(|f| std::fs::read_to_string(f).unwrap());
        assert!(text[0].starts_with("trigger_time_s,ch_a"));
        assert!(text[1].starts_with("table,read_at,variable,value"));
        assert!(text[1].contains("Filename,") && text[1].contains(",rpm,1500"));

        // Only the tables' file is left: replacing it still needs a yes.
        std::fs::remove_file(&files[0]).unwrap();
        app.quick_snapshot(&ctx);
        assert!(app.csv.save_rx.is_none());
        let pending = app.csv.overwrite_pending.take().expect("confirmation");
        assert_eq!(pending.paths.existing(), vec![files[1].as_path()]);
        let _ = std::fs::remove_dir_all(&dir);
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
        app.inspector
            .set_latest(&[Some(3.0), Some(-42.0), Some(0.0), Some(12.5), None]);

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
