//! The Script Runner window: a floating, shadow-free popup so the plots and panels
//! behind it stay fully visible while a script runs.
//!
//! One view, IDE-debugger style: the editor IS the progress display. The line
//! the script is executing right now is highlighted and marked in the gutter,
//! the current `step()` line keeps a dimmer highlight, and a failed run leaves
//! the offending line marked in red. A single status bar under the editor
//! carries the step counter, the running operation and the output folder.
//!
//! The buffer is the workspace: edits are auto-saved into the active
//! project's `script.py` (`.scope2000/script.py` in the bound CCS project,
//! else the project's workspace folder) — no Open/Save/Reload, no dirty flag.
//! The editor adds the Python keys a plain text box lacks (indent with
//! spaces, keep indentation on Enter).

use std::sync::LazyLock;
use std::sync::mpsc::TryRecvError;
use std::time::Instant;

use eframe::egui;

use crate::app::ScopeApp;
use crate::app::state::AppConfig;
use crate::app::state::sequencer_state::{SCRIPT_AUTOSAVE_DELAY_S, SCRIPT_CHECK_DELAY_S};
use crate::console::LogLevel;
use crate::python::check::{CheckSpec, ScriptIssue, Severity};
use crate::sequencer::runner::{
    API_PREFIX, API_SOURCE, FILENAME_FUNCTIONS, VAR_FUNCTION, fmt_duration,
};
use crate::sequencer::{OpProgress, SeqState, SeqStatus, StepRecord};
use crate::theme;

/// Seconds the armed RUN button stays armed before reverting.
const RUN_ARM_WINDOW_S: f64 = 3.0;

/// Row backgrounds for the debug decorations (painted over `BG_BODY`).
const LINE_CURRENT_BG: egui::Color32 = egui::Color32::from_rgb(28, 45, 72);
const LINE_STEP_BG: egui::Color32 = egui::Color32::from_rgb(23, 30, 33);
const LINE_ERROR_BG: egui::Color32 = egui::Color32::from_rgb(63, 24, 28);
const LINE_WARNING_BG: egui::Color32 = egui::Color32::from_rgb(52, 45, 20);

/// Python indentation unit inserted by Tab / auto-indent.
const INDENT: &str = "    ";

/// Syntect settings with the Eighties palette mapped over the default dark
/// theme key — same editor look as PlotRedox. Scripts use syntect's Python
/// grammar ("py").
static EDITOR_SYNTECT: LazyLock<egui_extras::syntax_highlighting::SyntectSettings> =
    LazyLock::new(|| {
        let ps = syntect::parsing::SyntaxSet::load_defaults_newlines();
        let mut ts = syntect::highlighting::ThemeSet::load_defaults();
        if let Some(eighties) = ts.themes.get("base16-eighties.dark").cloned() {
            ts.themes.insert("base16-mocha.dark".to_string(), eighties);
        }
        egui_extras::syntax_highlighting::SyntectSettings { ps, ts }
    });

/// Snapshot of the shared status, cloned under the lock once per frame.
struct StatusView {
    state: SeqState,
    steps: Vec<StepRecord>,
    current_op: Option<OpProgress>,
    pending_confirm: Option<String>,
    started: Option<Instant>,
    total: Option<f64>,
    error: Option<String>,
    current_line: Option<u32>,
    error_line: Option<u32>,
    captures: usize,
}

impl StatusView {
    fn take(status: &SeqStatus) -> Self {
        Self {
            state: status.state,
            steps: status.steps.clone(),
            current_op: status.current_op.clone(),
            pending_confirm: status.pending_confirm.clone(),
            started: status.started,
            total: status.total,
            error: status.error.clone(),
            current_line: status.current_line,
            error_line: status.error_line,
            captures: status.captures,
        }
    }

    fn elapsed(&self) -> f64 {
        match self.state {
            SeqState::Running => self
                .started
                .map(|t| t.elapsed().as_secs_f64())
                .unwrap_or(0.0),
            _ => self.total.unwrap_or(0.0),
        }
    }

    fn running(&self) -> bool {
        self.state == SeqState::Running
    }
}

/// Which script lines carry a decoration this frame: the debug marks from a
/// run, plus the static check's findings while idle.
#[derive(Default)]
struct Decorations {
    /// Host call executing right now.
    current: Option<u32>,
    /// `step()` call that opened the running step.
    step: Option<u32>,
    /// Line the run failed on.
    error: Option<u32>,
    /// Lines with a static-check error (red) or warning (yellow).
    issues: Vec<u32>,
    warnings: Vec<u32>,
}

impl Decorations {
    fn of(view: Option<&StatusView>, found: &[ScriptIssue]) -> Self {
        let lines = |severity: Severity| -> Vec<u32> {
            found
                .iter()
                .filter(|i| i.severity == severity)
                .map(|i| i.line)
                .collect()
        };
        let (issue_lines, warnings) = (lines(Severity::Error), lines(Severity::Warning));
        let Some(view) = view else {
            return Self {
                issues: issue_lines,
                warnings,
                ..Default::default()
            };
        };
        let step = view.steps.last().and_then(|s| s.line);
        match view.state {
            SeqState::Running => Self {
                current: view.current_line,
                step,
                error: None,
                issues: issue_lines,
                warnings,
            },
            SeqState::Finished { ok: false } => Self {
                current: None,
                step,
                error: view.error_line.or(view.current_line),
                issues: issue_lines,
                warnings,
            },
            // A clean run leaves the editor undecorated.
            _ => Self {
                issues: issue_lines,
                warnings,
                ..Default::default()
            },
        }
    }

    /// Every decorated line, in paint order (later wins where they overlap).
    fn lines(&self) -> Vec<u32> {
        let mut lines = self.warnings.clone();
        lines.extend(&self.issues);
        lines.extend([self.step, self.current, self.error].into_iter().flatten());
        lines
    }

    fn row_color(&self, line: u32) -> Option<egui::Color32> {
        if self.error == Some(line) || self.issues.contains(&line) {
            Some(LINE_ERROR_BG)
        } else if self.current == Some(line) {
            Some(LINE_CURRENT_BG)
        } else if self.warnings.contains(&line) {
            Some(LINE_WARNING_BG)
        } else if self.step == Some(line) {
            Some(LINE_STEP_BG)
        } else {
            None
        }
    }

    fn gutter_color(&self, line: u32) -> egui::Color32 {
        if self.error == Some(line) || self.issues.contains(&line) {
            theme::RED
        } else if self.current == Some(line) {
            theme::SELECT_STROKE
        } else if self.warnings.contains(&line) {
            theme::YELLOW
        } else if self.step == Some(line) {
            theme::TEXT_DEFAULT
        } else {
            theme::TEXT_SUBDUED
        }
    }

    fn accent(&self, line: u32) -> Option<egui::Color32> {
        if self.error == Some(line) || self.issues.contains(&line) {
            Some(theme::RED)
        } else if self.current == Some(line) {
            Some(theme::SELECT_STROKE)
        } else if self.warnings.contains(&line) {
            Some(theme::YELLOW)
        } else if self.step == Some(line) {
            Some(theme::TEXT_SUBDUED)
        } else {
            None
        }
    }
}

impl ScopeApp {
    pub(in crate::app) fn show_script_window(&mut self, ctx: &egui::Context) {
        if !self.ui.show_script_window {
            return;
        }

        let mut open = true;
        let frame = egui::Frame::window(&ctx.global_style())
            .fill(theme::BG_PANEL)
            // No drop shadow: the operator watches the plots behind this
            // window while a script runs.
            .shadow(egui::epaint::Shadow::NONE);
        // Include project identity in the egui ID. Without this, a new or
        // legacy workspace with no saved rect inherits the previous project's
        // in-memory window position before it can establish its own.
        let window_id = self
            .script_project_root()
            .map(|root| egui::Id::unique(("script_sequencer_window", root)))
            .unwrap_or_else(|| egui::Id::unique("script_sequencer_window"));
        let mut window = egui::Window::new("Script Runner")
            .id(window_id)
            .open(&mut open)
            .frame(frame)
            .default_size([640.0, 540.0])
            .min_size([480.0, 320.0])
            .resizable(true)
            .collapsible(true);
        // Workspace-restored geometry: one frame of fixed_rect overrides
        // whatever egui remembers (also on mid-session project switches);
        // afterwards the user moves/resizes freely and we just record it.
        // egui clamps the rect to the current screen, so a rect saved on a
        // larger monitor still lands visible.
        if std::mem::take(&mut self.ui.apply_script_window_rect)
            && let Some(rect) = self.ui.script_window_rect
        {
            window = window.fixed_rect(rect);
        }
        let response = window.show(ctx, |ui| {
            self.script_window_contents(ui, ctx);
        });
        // Record the outer rect for the workspace. A collapsed window reports
        // only its title bar (inner is None) — keep the last expanded rect.
        if let Some(res) = response
            && res.inner.is_some()
        {
            self.ui.script_window_rect = Some(res.response.rect);
        }
        if !open {
            self.ui.show_script_window = false;
        }
    }

    fn script_window_contents(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let view = self
            .sequencer
            .shared
            .as_ref()
            .and_then(|s| s.status.lock().ok().map(|st| StatusView::take(&st)));
        let running = self.sequencer.run_active();

        self.script_exec_bar(ui, ctx, view.as_ref(), running);
        if let Some(msg) = view.as_ref().and_then(|v| v.pending_confirm.clone()) {
            self.script_confirm_banner(ui, &msg);
        }
        ui.add_space(2.0);

        // Partition the remaining space into editor / separator / status bar
        // by exact rects, then claim precisely that space. Any mismatch
        // between claimed and painted height makes an auto-sized window creep
        // taller every frame.
        let avail = ui.available_rect_before_wrap();
        let bar_h = 18.0;
        let sep_y = (avail.max.y - bar_h - 6.0).max(avail.min.y + 40.0);
        let body_rect = egui::Rect::from_min_max(avail.min, egui::pos2(avail.max.x, sep_y - 4.0));
        let bar_rect = egui::Rect::from_min_max(egui::pos2(avail.min.x, sep_y + 2.0), avail.max);

        let mut body_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(body_rect)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        body_ui.set_clip_rect(body_rect.intersect(ui.clip_rect()));
        self.script_editor(&mut body_ui, view.as_ref(), running);

        ui.painter().hline(
            avail.x_range(),
            sep_y,
            ui.visuals().widgets.noninteractive.bg_stroke,
        );
        let mut bar_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(bar_rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        self.script_status_bar(&mut bar_ui, view.as_ref());
        ui.advance_cursor_after_rect(avail);
    }

    // ---- Execution bar ----

    fn script_exec_bar(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        view: Option<&StatusView>,
        running: bool,
    ) {
        if let Some(armed_at) = self.sequencer.run_armed_at
            && armed_at.elapsed().as_secs_f64() > RUN_ARM_WINDOW_S
        {
            self.sequencer.run_armed_at = None;
        }

        ui.horizontal(|ui| {
            let idle = !running;
            let project = self.sequencer.script_path.is_some();
            let python = self.python.runtime_python().is_some();
            let can_run = idle && project && python && self.hardware.connected;
            if self.sequencer.run_armed_at.is_some() {
                if theme::action_button(ui, "CONFIRM RUN", theme::RED, can_run) {
                    self.sequencer.run_armed_at = None;
                    self.seq_start_run(ctx);
                }
            } else if theme::action_button(ui, "▶ Run", theme::GREEN, can_run) {
                self.sequencer.run_armed_at = Some(Instant::now());
            }

            if running {
                // A run started through another path must never leave the next
                // idle run pre-armed.
                self.sequencer.run_armed_at = None;
            }

            let paused = self
                .sequencer
                .shared
                .as_ref()
                .is_some_and(|s| s.pause.load(std::sync::atomic::Ordering::Relaxed));
            // Same transport language as Run / ABORT: play to resume, bars to pause.
            let pause_label = if paused {
                "▶ Resume".to_string()
            } else {
                format!("{} Pause", theme::GLYPH_PAUSE)
            };
            if theme::action_button(ui, &pause_label, theme::WIDGET_BG, running)
                && let Some(shared) = &self.sequencer.shared
            {
                shared
                    .pause
                    .store(!paused, std::sync::atomic::Ordering::Relaxed);
                self.log.push(
                    LogLevel::Notice,
                    if paused {
                        "[seq] resumed".into()
                    } else {
                        "[seq] pause requested (takes effect before the next operation)".into()
                    },
                );
            }
            if theme::action_button(ui, "■ ABORT", theme::RED, running) {
                self.seq_abort_run("operator abort");
            }
            if !python && idle && theme::action_button(ui, "Set up Python", theme::WIDGET_BG, true)
            {
                self.open_script_runner_settings();
            }

            // State chip + timing, right-aligned.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (text, color) = match view.map(|v| v.state) {
                    None | Some(SeqState::Idle) => ("IDLE".to_string(), theme::TEXT_SUBDUED),
                    Some(SeqState::Running) => {
                        let paused_txt = if paused { " · PAUSED" } else { "" };
                        let confirm = view
                            .and_then(|v| v.pending_confirm.as_ref())
                            .map(|_| " · WAITING")
                            .unwrap_or("");
                        (format!("RUN{paused_txt}{confirm}"), theme::GREEN)
                    }
                    Some(SeqState::Finished { ok: true }) => ("DONE".to_string(), theme::GREEN),
                    Some(SeqState::Finished { ok: false }) => ("FAILED".to_string(), theme::RED),
                };
                if let Some(v) = view {
                    ui.label(
                        egui::RichText::new(fmt_duration(v.elapsed()))
                            .size(12.0)
                            .color(theme::TEXT_DEFAULT)
                            .monospace(),
                    );
                }
                ui.label(egui::RichText::new(text).size(12.0).strong().color(color));
            });
        });
    }

    /// confirm() prompt: the script is blocked until the operator answers, so
    /// this sits between the toolbar and the editor where it cannot be missed.
    fn script_confirm_banner(&mut self, ui: &mut egui::Ui, message: &str) {
        ui.add_space(2.0);
        egui::Frame::new()
            .fill(theme::WIDGET_BG)
            .stroke(egui::Stroke::new(1.0, theme::YELLOW))
            .corner_radius(4.0)
            .inner_margin(6.0)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new("Script paused:")
                            .strong()
                            .color(theme::YELLOW),
                    );
                    ui.label(egui::RichText::new(message).color(theme::TEXT_STRONG));
                });
                ui.horizontal(|ui| {
                    if theme::action_button(ui, "Continue", theme::GREEN, true)
                        && let Some(reply) = self.sequencer.confirm_reply.take()
                    {
                        let _ = reply.send(true);
                    }
                    if theme::action_button(ui, "Abort run", theme::RED, true) {
                        self.seq_abort_run("rejected at confirm()");
                    }
                });
            });
    }

    // ---- Editor ----

    fn script_editor(&mut self, ui: &mut egui::Ui, view: Option<&StatusView>, running: bool) {
        let decor = Decorations::of(view, &self.sequencer.issues);
        let editor_id = egui::Id::unique("script_editor");
        let mut changed =
            !running && python_editing_keys(ui, editor_id, &mut self.sequencer.script_text);
        let editor_rect = ui.available_rect_before_wrap();
        let full_height = editor_rect.height();

        // True monospace for THIS subtree only (code + gutter): remap the
        // Monospace text style locally so the syntect theme, the row metrics
        // and the TextEdit all inherit it, while the rest of the app keeps
        // the theme font for `.monospace()` text. One size up from the app's
        // monospace — code is the primary content of this window.
        let mono_size = egui::TextStyle::Monospace.resolve(ui.style()).size + 1.0;
        ui.style_mut().text_styles.insert(
            egui::TextStyle::Monospace,
            egui::FontId::new(mono_size, theme::code_font_family()),
        );

        let code_theme = egui_extras::syntax_highlighting::CodeTheme::from_style(ui.style());
        let mut layouter = |ui: &egui::Ui, buf: &dyn egui::TextBuffer, _wrap: f32| {
            let mut job = egui_extras::syntax_highlighting::highlight_with(
                ui.ctx(),
                ui.style(),
                &code_theme,
                buf.as_str(),
                "py",
                &EDITOR_SYNTECT,
            );
            job.wrap.max_width = f32::INFINITY;
            ui.fonts_mut(|f| f.layout_job(job))
        };

        let font_id = egui::TextStyle::Monospace.resolve(ui.style());
        let row_height = ui.text_style_height(&egui::TextStyle::Monospace);
        // Fill the viewport exactly: one row too many adds a phantom scrollbar.
        let desired_rows = (((full_height - 8.0) / row_height).floor() as usize).max(8);
        let line_count = self.sequencer.script_text.split('\n').count().max(1);
        let digits = line_count.to_string().len().max(2);
        let mut scroll_target: Option<egui::Rect> = None;

        // One surface, one scroll region: the frame paints the editor
        // background, the TextEdit paints none of its own.
        egui::Frame::NONE.fill(theme::BG_BODY).show(ui, |ui| {
            ui.set_min_size(egui::vec2(ui.available_width(), full_height));
            egui::ScrollArea::both()
                .id_salt("script_editor_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    // Row highlights go underneath both the gutter and the
                    // code, so reserve their slot before anything paints.
                    let decor_idx = ui.painter().add(egui::Shape::Noop);
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;

                        // Line-number gutter, row-aligned with the TextEdit
                        // (wrap is off, so one text line == one visual row).
                        let mut gutter = egui::text::LayoutJob::default();
                        for n in 1..=line_count {
                            let newline = if n == line_count { "" } else { "\n" };
                            gutter.append(
                                &format!("{n:>digits$}{newline}"),
                                0.0,
                                egui::TextFormat {
                                    font_id: font_id.clone(),
                                    color: decor.gutter_color(n as u32),
                                    ..Default::default()
                                },
                            );
                        }
                        gutter.wrap.max_width = f32::INFINITY;
                        // Match the TextEdit's default 4/2 inner margin so
                        // the rows line up.
                        egui::Frame::NONE
                            .inner_margin(egui::Margin {
                                left: 10,
                                right: 8,
                                top: 2,
                                bottom: 2,
                            })
                            .show(ui, |ui| {
                                ui.add(egui::Label::new(gutter).selectable(false));
                            });

                        let output = egui::TextEdit::multiline(&mut self.sequencer.script_text)
                            .id(editor_id)
                            .font(egui::TextStyle::Monospace)
                            .code_editor()
                            // Transparent frame: the surrounding Frame
                            // is the editor surface, so the TextEdit
                            // must not draw a second one inside it.
                            .frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(4, 2)))
                            .desired_rows(desired_rows)
                            .lock_focus(true)
                            .desired_width(f32::INFINITY)
                            // Editing during a run would desync the
                            // highlighted lines from the running script.
                            .interactive(!running)
                            .layouter(&mut layouter)
                            .show(ui);
                        changed |= output.response.changed();

                        // Paint the decorations now that the galley says
                        // where each line ended up.
                        let mut shapes = Vec::new();
                        let x_range = ui.clip_rect().x_range();
                        for line in decor.lines() {
                            let Some(row) = output.galley.rows.get(line as usize - 1) else {
                                continue;
                            };
                            let y = row.rect().translate(output.galley_pos.to_vec2()).y_range();
                            let rect = egui::Rect::from_x_y_ranges(x_range, y);
                            if let Some(color) = decor.row_color(line) {
                                shapes.push(egui::Shape::rect_filled(rect, 0.0, color));
                            }
                            if let Some(accent) = decor.accent(line) {
                                let bar = egui::Rect::from_min_size(
                                    rect.min,
                                    egui::vec2(3.0, rect.height()),
                                );
                                shapes.push(egui::Shape::rect_filled(bar, 0.0, accent));
                            }
                            if decor.current == Some(line) || decor.error == Some(line) {
                                scroll_target = Some(rect);
                            }
                        }
                        ui.painter().set(decor_idx, egui::Shape::Vec(shapes));
                    });

                    // Follow execution, but only when it moves — otherwise
                    // the operator could never scroll away.
                    let follow = decor.current.or(decor.error);
                    if let (Some(rect), true) =
                        (scroll_target, follow != self.sequencer.last_scrolled_line)
                    {
                        self.sequencer.last_scrolled_line = follow;
                        ui.scroll_to_rect(rect, Some(egui::Align::Center));
                    }
                });
        });

        // Operation progress as a thin line along the bottom of the editor
        // (no extra bar competing with the status bar).
        if running
            && let Some(expected) = view.and_then(|v| v.current_op.as_ref()).and_then(|op| {
                op.expected
                    .map(|e| (op.started.elapsed().as_secs_f64() / e.max(0.001)) as f32)
            })
        {
            let track = egui::Rect::from_min_max(
                egui::pos2(editor_rect.min.x, editor_rect.max.y - 3.0),
                editor_rect.max,
            );
            let painter = ui.painter();
            painter.rect_filled(track, 0.0, theme::SEPARATOR);
            let mut fill = track;
            fill.set_right(track.min.x + track.width() * expected.clamp(0.0, 1.0));
            painter.rect_filled(fill, 0.0, theme::GREEN);
        }

        if changed {
            self.sequencer.save_pending = true;
            self.sequencer.save_timer = 0.0;
        }
    }

    // ---- Status bar (the only bar under the editor) ----

    fn script_status_bar(&mut self, ui: &mut egui::Ui, view: Option<&StatusView>) {
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // Output folder, chosen through the OS folder dialog.
                if !self.sequencer.data_dir.trim().is_empty()
                    && theme::action_button(ui, "Default", theme::WIDGET_BG, true)
                {
                    self.sequencer.data_dir.clear();
                }
                let effective = self.script_output_dir_display();
                if ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new(truncate_path(&effective, 44))
                                .size(11.0)
                                .monospace(),
                        )
                        .fill(theme::WIDGET_BG),
                    )
                    .on_hover_text(format!(
                        "{effective}\nCapture CSVs and run_log.csv are written here. \
                         Click to choose a folder."
                    ))
                    .clicked()
                {
                    let mut dialog = rfd::FileDialog::new();
                    let start = std::path::PathBuf::from(&effective);
                    if start.is_dir() {
                        dialog = dialog.set_directory(start);
                    } else if let Some(root) = self.script_project_root() {
                        dialog = dialog.set_directory(root);
                    }
                    if let Some(dir) = dialog.pick_folder() {
                        self.sequencer.data_dir = dir.to_string_lossy().to_string();
                    }
                }
                ui.label(
                    egui::RichText::new("Output")
                        .size(11.0)
                        .color(theme::TEXT_SUBDUED),
                );

                // Run state, filling whatever is left. The full step list —
                // done, running and planned — hangs off its tooltip.
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let (dot, text) = self.script_status_text(view);
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                    ui.painter().circle_filled(rect.center(), 3.5, dot);
                    let label = ui.add(
                        egui::Label::new(
                            egui::RichText::new(text)
                                .size(11.0)
                                .monospace()
                                .color(theme::TEXT_DEFAULT),
                        )
                        .truncate(),
                    );
                    let overview = self.script_step_overview(view);
                    if !overview.is_empty() {
                        label.on_hover_text(overview);
                    }
                });
            });
        });
    }

    fn script_status_text(&self, view: Option<&StatusView>) -> (egui::Color32, String) {
        let idle = !matches!(view.map(|v| v.state), Some(SeqState::Running));
        if idle {
            // The static check speaks first: a script that cannot run is more
            // interesting than the previous run's outcome.
            // Errors outrank warnings.
            let issues = &self.sequencer.issues;
            if let Some(issue) = issues
                .iter()
                .find(|i| i.severity == Severity::Error)
                .or(issues.first())
            {
                let more = match issues.len() {
                    1 => String::new(),
                    n => format!(" (+{} more)", n - 1),
                };
                let color = match issue.severity {
                    Severity::Error => theme::RED,
                    Severity::Warning => theme::YELLOW,
                };
                return (
                    color,
                    format!("line {}: {}{more}", issue.line, issue.message),
                );
            }
            if self.sequencer.script_path.is_none() {
                // Nothing owns the buffer yet, so nothing is being saved.
                return (
                    theme::YELLOW,
                    "open a project to store this script in its workspace".to_string(),
                );
            }
            if self.python.runtime_python().is_none() {
                return (
                    theme::YELLOW,
                    "Python is not set up — Settings › Script Runner".to_string(),
                );
            }
            if let Some(err) = &self.sequencer.check_error {
                return (theme::YELLOW, err.clone());
            }
        }
        // Idle shows where the script lives: that is the file agents edit.
        let idle = || match &self.sequencer.script_path {
            Some(path) => format!("idle — {}", path.display()),
            None => "idle".to_string(),
        };
        let Some(view) = view else {
            return (theme::TEXT_SUBDUED, idle());
        };
        match view.state {
            SeqState::Idle => (theme::TEXT_SUBDUED, idle()),
            SeqState::Running => {
                let step = view
                    .steps
                    .last()
                    .map(|s| format!("[{}] {}", view.steps.len(), s.name))
                    .unwrap_or_else(|| "starting".to_string());
                let op = view
                    .current_op
                    .as_ref()
                    .map(|o| format!(" — {}{}", o.label, time_left(o)))
                    .or_else(|| {
                        view.pending_confirm
                            .as_ref()
                            .map(|m| format!(" — CONFIRM: {m}"))
                    })
                    .unwrap_or_default();
                (theme::GREEN, format!("{step}{op}"))
            }
            SeqState::Finished { ok: true } => (
                theme::GREEN,
                format!(
                    "completed in {} — {} steps, {} captures",
                    fmt_duration(view.total.unwrap_or(0.0)),
                    view.steps.len(),
                    view.captures
                ),
            ),
            SeqState::Finished { ok: false } => {
                let where_ = view
                    .error_line
                    .map(|l| format!("line {l}: "))
                    .unwrap_or_default();
                (
                    theme::RED,
                    format!("{where_}{}", view.error.as_deref().unwrap_or("failed")),
                )
            }
        }
    }

    /// Step list for the status-bar tooltip: what ran, and how long it took.
    fn script_step_overview(&self, view: Option<&StatusView>) -> String {
        let mut out = String::new();
        for issue in &self.sequencer.issues {
            let mark = match issue.severity {
                Severity::Error => "✗",
                Severity::Warning => "!",
            };
            out.push_str(&format!("{mark} line {}: {}\n", issue.line, issue.message));
        }
        if let Some(view) = view {
            let elapsed = view.elapsed();
            for (i, step) in view.steps.iter().enumerate() {
                let current = view.running() && i + 1 == view.steps.len();
                let mark = if step.failed {
                    "✗"
                } else if current {
                    "▶"
                } else {
                    "✓"
                };
                let duration = step
                    .duration
                    .unwrap_or_else(|| (elapsed - step.started_at).max(0.0));
                out.push_str(&format!(
                    "{mark} {}. {} — {}\n",
                    i + 1,
                    step.name,
                    fmt_duration(duration)
                ));
            }
        }
        out.trim_end().to_string()
    }

    /// The directory captures actually land in, for display.
    fn script_output_dir_display(&self) -> String {
        let configured = self.sequencer.data_dir.trim();
        if !configured.is_empty() {
            let p = std::path::PathBuf::from(configured);
            if p.is_absolute() {
                return configured.to_string();
            }
            if let Some(root) = self.script_project_root() {
                return root.join(p).display().to_string();
            }
            return configured.to_string();
        }
        match self.script_project_root() {
            Some(root) => root.join("captures").display().to_string(),
            None => "captures (open a project first)".to_string(),
        }
    }

    // ---- Workspace-backed script file ----

    /// Load the workspace script into the buffer (called when a project opens
    /// and whenever the file changes on disk under us).
    pub(in crate::app) fn script_load_from_disk(&mut self) {
        let Some(path) = self.sequencer.script_path.clone() else {
            return;
        };
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                self.sequencer.script_text = text;
                self.sequencer.save_pending = false;
                self.sequencer.file_mtime = self.script_disk_mtime();
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => self.log.push(
                LogLevel::Error,
                format!("Failed to read {}: {e}", path.display()),
            ),
        }
    }

    /// Write the buffer to the workspace script now (autosave flush, run
    /// start, workspace save, app exit).
    pub(in crate::app) fn script_save_now(&mut self) {
        if !self.sequencer.save_pending {
            return;
        }
        self.sequencer.save_timer = 0.0;
        let Some(path) = self.sequencer.script_path.clone() else {
            return; // No project open: nothing owns this buffer yet.
        };
        // One failed write must not retry every frame.
        self.sequencer.save_pending = false;
        if let Some(parent) = path.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            self.log.push(
                LogLevel::Error,
                format!("Failed to create {}: {e}", parent.display()),
            );
            return;
        }
        match std::fs::write(&path, &self.sequencer.script_text) {
            Ok(()) => {
                self.sequencer.file_mtime = self.script_disk_mtime();
                self.script_write_editor_stub();
            }
            Err(e) => self.log.push(
                LogLevel::Error,
                format!("Failed to save {}: {e}", path.display()),
            ),
        }
    }

    /// Static check of the buffer (syntax, names), debounced, recomputed only
    /// when the text changed, and run in the environment's Python on a worker
    /// thread. This is what replaced dry runs.
    fn script_check(&mut self, dt: f64) {
        if let Some(rx) = &self.sequencer.check_rx {
            match rx.try_recv() {
                Ok((hash, result)) => {
                    self.sequencer.check_rx = None;
                    // A result for text that has changed since is stale; the
                    // newer text gets its own check below.
                    if hash == self.sequencer.script_hash() {
                        match result {
                            Ok(issues) => {
                                self.sequencer.issues = issues;
                                self.sequencer.check_error = None;
                            }
                            Err(e) => {
                                self.sequencer.issues.clear();
                                self.sequencer.check_error = Some(e);
                            }
                        }
                    }
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => self.sequencer.check_rx = None,
            }
        }
        let hash = self.sequencer.script_hash();
        if hash == self.sequencer.checked_hash {
            self.sequencer.check_timer = 0.0;
            return;
        }
        self.sequencer.check_timer += dt;
        if self.sequencer.check_timer < SCRIPT_CHECK_DELAY_S {
            return;
        }
        self.sequencer.check_timer = 0.0;
        self.sequencer.checked_hash = hash;
        let Some(python) = self.python.runtime_python() else {
            self.sequencer.issues.clear();
            self.sequencer.check_error = None;
            return;
        };
        let source = self.sequencer.script_text.clone();
        let names: Vec<String> = self
            .inspector
            .descriptors
            .iter()
            .map(|d| d.name.clone())
            .collect();
        let runtime_dir = AppConfig::local_data_dir().join("script-runtime");
        let (tx, rx) = std::sync::mpsc::channel();
        self.sequencer.check_rx = Some(rx);
        std::thread::spawn(move || {
            let spec = CheckSpec {
                api_source: API_SOURCE,
                prefix: API_PREFIX,
                var_function: VAR_FUNCTION,
                filename_functions: FILENAME_FUNCTIONS,
            };
            let result = crate::python::write_runtime_files(
                &runtime_dir,
                &[("checker.py", crate::python::CHECKER_PY)],
            )
            .map_err(|e| format!("static check: {e}"))
            .and_then(|files| {
                let names = (!names.is_empty()).then_some(names.as_slice());
                crate::python::check::check_script(&python, &files[0], &spec, &source, names)
            });
            let _ = tx.send((hash, result));
        });
    }

    /// Keep a copy of the API module next to the workspace script, so an
    /// editor opening the script can resolve `from v2k import *`.
    fn script_write_editor_stub(&mut self) {
        let Some(dir) = self.sequencer.script_path.as_ref().and_then(|p| p.parent()) else {
            return;
        };
        if let Err(e) = crate::python::write_runtime_files(dir, &[("v2k.py", API_SOURCE)]) {
            self.log.push(
                LogLevel::Warn,
                format!("Failed to write {}: {e}", dir.join("v2k.py").display()),
            );
        }
    }

    /// Static check + autosave + external-change polling, run every frame from
    /// `service_sequencer` so the script persists even with the window closed.
    pub(in crate::app) fn script_file_tick(&mut self, ctx: &egui::Context) {
        let dt = ctx.input(|i| i.unstable_dt) as f64;
        self.script_check(dt);
        // Pending work needs frames to happen: an idle egui would otherwise
        // never advance these timers.
        if self.sequencer.save_pending
            || self.sequencer.checked_hash != self.sequencer.script_hash()
        {
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
        }
        if self.sequencer.script_path.is_none() {
            return;
        }

        if self.sequencer.save_pending {
            self.sequencer.save_timer += dt;
            if self.sequencer.save_timer >= SCRIPT_AUTOSAVE_DELAY_S {
                self.script_save_now();
            }
            return; // Local edits win until they are on disk.
        }

        // Poll for edits made outside the viewer (an agent writing the file).
        self.sequencer.mtime_timer += dt;
        if self.sequencer.mtime_timer < 1.0 {
            return;
        }
        self.sequencer.mtime_timer = 0.0;
        if self.sequencer.run_active() {
            return; // Never swap the script under a running highlight.
        }
        let disk = self.script_disk_mtime();
        if disk.is_none() || disk == self.sequencer.file_mtime {
            return;
        }
        self.script_load_from_disk();
        self.log
            .push(LogLevel::Notice, "Script reloaded (changed on disk)".into());
        ctx.request_repaint();
    }

    fn script_disk_mtime(&self) -> Option<std::time::SystemTime> {
        self.sequencer
            .script_path
            .as_ref()
            .and_then(|p| std::fs::metadata(p).ok())
            .and_then(|m| m.modified().ok())
    }
}

/// Remaining time of a timed operation, for the status bar countdown.
fn time_left(op: &OpProgress) -> String {
    match op.expected {
        Some(expected) => {
            let left = (expected - op.started.elapsed().as_secs_f64()).max(0.0);
            format!(" · {} left", fmt_duration(left))
        }
        None => String::new(),
    }
}

/// Python editing keys a plain `TextEdit` lacks. Tab / Shift+Tab indent and
/// dedent by four spaces (every selected line when the selection spans
/// lines), Enter keeps the line's indentation (one level deeper after a
/// trailing colon), and Backspace inside leading spaces removes one level.
/// Returns true when the text changed.
fn python_editing_keys(ui: &egui::Ui, id: egui::Id, text: &mut String) -> bool {
    if !ui.memory(|m| m.has_focus(id)) {
        return false;
    }
    let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), id) else {
        return false;
    };
    let Some(range) = state.cursor.char_range() else {
        return false;
    };
    let mut chars: Vec<char> = text.chars().collect();
    let sorted = range.as_sorted_char_range();
    let start = sorted.start.0.min(chars.len());
    let end = sorted.end.0.min(chars.len());
    let edit = ui.input_mut(|i| python_edit_for_keys(i, &chars, start, end));
    let Some(edit) = edit else {
        return false;
    };
    let (new_start, new_end) = apply_python_edit(&mut chars, start, end, edit);
    *text = chars.into_iter().collect();
    let range = if new_start == new_end {
        egui::text::CCursorRange::one(egui::text::CCursor::new(new_start))
    } else {
        egui::text::CCursorRange::two(
            egui::text::CCursor::new(new_start),
            egui::text::CCursor::new(new_end),
        )
    };
    state.cursor.set_char_range(Some(range));
    state.store(ui.ctx(), id);
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PyEdit {
    Indent,
    Dedent,
    Newline,
    Backspace,
}

/// Consume the key this frame's edit is made of, if any.
fn python_edit_for_keys(
    input: &mut egui::InputState,
    chars: &[char],
    start: usize,
    end: usize,
) -> Option<PyEdit> {
    let ls = line_start(chars, start);
    let in_leading_spaces =
        start == end && start > ls && chars[ls..start].iter().all(|&c| c == ' ');
    // Shift+Tab first: consume_key ignores extra Shift for the plain pattern.
    if input.consume_key(egui::Modifiers::SHIFT, egui::Key::Tab) {
        Some(PyEdit::Dedent)
    } else if input.consume_key(egui::Modifiers::NONE, egui::Key::Tab) {
        Some(PyEdit::Indent)
    } else if input.consume_key(egui::Modifiers::NONE, egui::Key::Enter) {
        Some(PyEdit::Newline)
    } else if in_leading_spaces && input.consume_key(egui::Modifiers::NONE, egui::Key::Backspace) {
        Some(PyEdit::Backspace)
    } else {
        None
    }
}

fn line_start(chars: &[char], pos: usize) -> usize {
    chars[..pos]
        .iter()
        .rposition(|&c| c == '\n')
        .map_or(0, |p| p + 1)
}

/// Apply `edit` to the selection `start..end` (char indices). Returns the new
/// selection.
fn apply_python_edit(
    chars: &mut Vec<char>,
    start: usize,
    end: usize,
    edit: PyEdit,
) -> (usize, usize) {
    let width = INDENT.len();
    let ls = line_start(chars, start);
    // Lines a block indent/dedent applies to; a selection that ends right
    // after a newline does not include the line it ends on.
    let block_lines = |chars: &[char]| -> Vec<usize> {
        let last = if end > start && chars[end - 1] == '\n' {
            end - 1
        } else {
            end
        };
        let mut starts = vec![ls];
        for (i, &c) in chars.iter().enumerate().take(last).skip(ls) {
            if c == '\n' {
                starts.push(i + 1);
            }
        }
        starts
    };
    match edit {
        PyEdit::Indent if chars[start..end].contains(&'\n') => {
            let starts = block_lines(chars);
            for &line in starts.iter().rev() {
                chars.splice(line..line, INDENT.chars());
            }
            (start + width, end + width * starts.len())
        }
        PyEdit::Indent => {
            let n = width - (start - ls) % width;
            chars.splice(start..end, std::iter::repeat_n(' ', n));
            (start + n, start + n)
        }
        PyEdit::Dedent => {
            let (mut new_start, mut new_end) = (start, end);
            for &line in block_lines(chars).iter().rev() {
                let n = if chars.get(line) == Some(&'\t') {
                    1
                } else {
                    chars[line..]
                        .iter()
                        .take(width)
                        .take_while(|&&c| c == ' ')
                        .count()
                };
                chars.drain(line..line + n);
                new_end -= n.min(new_end.saturating_sub(line));
                if line == ls {
                    new_start -= n.min(start - line);
                }
            }
            (new_start, new_end.max(new_start))
        }
        PyEdit::Newline => {
            let indent: String = chars[ls..start]
                .iter()
                .take_while(|c| **c == ' ' || **c == '\t')
                .collect();
            let before: String = chars[ls..start].iter().collect();
            let code = before.split('#').next().unwrap_or("").trim_end();
            let deeper = if code.ends_with(':') { INDENT } else { "" };
            let insert: Vec<char> = format!("\n{indent}{deeper}").chars().collect();
            let n = insert.len();
            chars.splice(start..end, insert);
            (start + n, start + n)
        }
        PyEdit::Backspace => {
            let n = (start - ls - 1) % width + 1;
            chars.drain(start - n..start);
            (start - n, start - n)
        }
    }
}

/// Front-truncate long paths for the output button ("…\tail\of\path").
fn truncate_path(path: &str, max_chars: usize) -> String {
    let count = path.chars().count();
    if count <= max_chars {
        return path.to_string();
    }
    let tail: String = path.chars().skip(count + 1 - max_chars).collect();
    format!("…{tail}")
}

#[cfg(test)]
mod python_editing_tests {
    use super::*;

    fn edit(text: &str, start: usize, end: usize, e: PyEdit) -> (String, usize, usize) {
        let mut chars: Vec<char> = text.chars().collect();
        let (s, e) = apply_python_edit(&mut chars, start, end, e);
        (chars.into_iter().collect(), s, e)
    }

    #[test]
    fn enter_keeps_indent_and_deepens_after_colon() {
        assert_eq!(
            edit("for r in x:", 11, 11, PyEdit::Newline),
            ("for r in x:\n    ".into(), 16, 16)
        );
        assert_eq!(
            edit("    a = 1", 9, 9, PyEdit::Newline),
            ("    a = 1\n    ".into(), 14, 14)
        );
        // A colon inside a trailing comment does not open a block.
        assert_eq!(
            edit("a = 1  # note:", 14, 14, PyEdit::Newline).0,
            "a = 1  # note:\n"
        );
    }

    #[test]
    fn tab_inserts_spaces_to_the_next_stop() {
        assert_eq!(edit("ab", 2, 2, PyEdit::Indent), ("ab  ".into(), 4, 4));
        assert_eq!(edit("", 0, 0, PyEdit::Indent), ("    ".into(), 4, 4));
    }

    #[test]
    fn block_indent_and_dedent_cover_selected_lines() {
        let (text, s, e) = edit("a\nb\nc", 0, 3, PyEdit::Indent);
        assert_eq!(text, "    a\n    b\nc");
        assert_eq!((s, e), (4, 11));
        let (text, s, e) = edit(&text, s, e, PyEdit::Dedent);
        assert_eq!(text, "a\nb\nc");
        assert_eq!((s, e), (0, 3));
    }

    #[test]
    fn backspace_in_leading_spaces_removes_one_level() {
        assert_eq!(
            edit("        x", 8, 8, PyEdit::Backspace),
            ("    x".into(), 4, 4)
        );
        assert_eq!(
            edit("      x", 6, 6, PyEdit::Backspace),
            ("    x".into(), 4, 4)
        );
    }
}
