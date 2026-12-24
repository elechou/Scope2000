use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};

/// Resolved variable value for filename template expansion.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum TemplateValue {
    Float(f64),
    Int(i64),
}

impl TemplateValue {
    fn as_f64(self) -> f64 {
        match self {
            Self::Float(v) => v,
            Self::Int(n) => n as f64,
        }
    }
}

/// Evaluate an Ultra Fast Snapshot filename template, replacing `${...}`
/// tokens. Scripts format their filenames themselves and never expand these.
///
/// Tokens:
/// - `${Date}`          → YYYYMMDD
/// - `${Time}`          → HHMMSS
/// - `${DateTime}`      → YYYYMMDD_HHMMSS
/// - `${var_name}`      → last read value (integer without decimal point, or 6 decimal places for float)
/// - `${var_name:.Nf}`  → last read value rounded to N decimal places
///
/// Line breaks, allowed while editing a long template, become `_`.
/// `var_lookup` returns the reason it failed, so a variable that exists but has
/// never been read reports that instead of "unknown variable".
pub(crate) fn evaluate_template(
    template: &str,
    var_lookup: &dyn Fn(&str) -> Result<TemplateValue, String>,
) -> Result<String, String> {
    let now = chrono::Local::now();
    let chars: Vec<char> = template.chars().collect();
    let len = chars.len();
    let mut result = String::with_capacity(template.len());
    let mut i = 0;

    while i < len {
        if i + 1 < len && chars[i] == '$' && chars[i + 1] == '{' {
            let Some(close) = token_end(&chars, i) else {
                // No closing brace — treat as literal
                result.push(chars[i]);
                i += 1;
                continue;
            };
            let token: String = chars[(i + 2)..close].iter().collect();
            result.push_str(&resolve_token(&token, &now, var_lookup)?);
            i = close + 1;
        } else if chars[i] == '\r' {
            result.push('_');
            i += if i + 1 < len && chars[i + 1] == '\n' {
                2
            } else {
                1
            };
        } else if chars[i] == '\n' {
            result.push('_');
            i += 1;
        } else {
            result.push(chars[i]);
            i += 1;
        }
    }

    Ok(result)
}

/// Index of the `}` closing the `${` token that starts at `start`.
fn token_end(chars: &[char], start: usize) -> Option<usize> {
    chars[start..]
        .iter()
        .position(|&c| c == '}')
        .map(|offset| start + offset)
}

fn resolve_token(
    token: &str,
    now: &chrono::DateTime<chrono::Local>,
    var_lookup: &dyn Fn(&str) -> Result<TemplateValue, String>,
) -> Result<String, String> {
    match token {
        "Date" => Ok(now.format("%Y%m%d").to_string()),
        "Time" => Ok(now.format("%H%M%S").to_string()),
        "DateTime" => Ok(now.format("%Y%m%d_%H%M%S").to_string()),
        _ => {
            // Check for format spec: "var_name:.Nf"
            if let Some((name, fmt)) = token.split_once(':') {
                let val = var_lookup(name)?;
                let precision = parse_precision(fmt)?;
                Ok(format!("{:.prec$}", val.as_f64(), prec = precision))
            } else {
                match var_lookup(token)? {
                    TemplateValue::Int(n) => Ok(n.to_string()),
                    TemplateValue::Float(val) => Ok(format!("{val:.6}")),
                }
            }
        }
    }
}

/// Parse `.Nf` or `Nf` into precision N.
fn parse_precision(fmt: &str) -> Result<usize, String> {
    let s = fmt.strip_prefix('.').unwrap_or(fmt);
    let s = s.strip_suffix('f').unwrap_or(s);
    s.parse::<usize>()
        .map_err(|_| format!("Invalid format spec: {fmt}"))
}

/// Extract unique variable names referenced by `${var}` or `${var:.Nf}` tokens
/// in a filename template, excluding built-in date/time tokens.
pub(crate) fn template_var_names(template: &str) -> Vec<String> {
    let chars: Vec<char> = template.chars().collect();
    let len = chars.len();
    let mut vars = Vec::new();
    let mut i = 0;

    while i < len {
        if i + 1 < len && chars[i] == '$' && chars[i + 1] == '{' {
            let Some(close) = token_end(&chars, i) else {
                i += 1;
                continue;
            };
            let token: String = chars[(i + 2)..close].iter().collect();
            if !matches!(token.as_str(), "Date" | "Time" | "DateTime") {
                let name = token.split_once(':').map_or(token.as_str(), |(n, _)| n);
                if !name.is_empty() && !vars.iter().any(|existing| existing == name) {
                    vars.push(name.to_owned());
                }
            }
            i = close + 1;
        } else {
            i += 1;
        }
    }

    vars
}

/// Frozen copy of the wave view, ready for CSV writing.
pub struct CsvSnapshot {
    /// Column headers sorted alphabetically by variable name.
    pub channel_names: Vec<String>,
    /// Shared trigger-relative time axis in seconds.
    pub times: Vec<f64>,
    /// `values[channel_index][sample_index]` — parallel to `times`.
    pub values: Vec<Vec<f64>>,
}

/// One line of a `.vars.csv`: what a table showed for a variable.
#[derive(Debug, Clone, PartialEq)]
pub struct VarRow {
    pub table: String,
    /// When the value arrived from the device; `None` if it never did.
    pub read_at: Option<DateTime<Local>>,
    pub variable: String,
    pub value: Option<f64>,
}

/// What one save writes. The wave and the tables have different shapes, so
/// each gets a file that a CSV reader can load as it is.
pub struct CsvExport {
    pub wave: Option<CsvSnapshot>,
    pub vars: Vec<VarRow>,
}

/// Write the wave: `trigger_time_s` + one column per channel. Used by the GUI
/// export (background thread) and by sequencer captures (synchronously on the
/// script worker), so both files have the same format.
pub(crate) fn write_csv_file(path: &Path, snapshot: &CsvSnapshot) -> Result<(), String> {
    let mut wtr = csv::Writer::from_path(path).map_err(|e| e.to_string())?;
    if !snapshot.channel_names.is_empty() && !snapshot.times.is_empty() {
        let mut header: Vec<&str> = Vec::with_capacity(1 + snapshot.channel_names.len());
        header.push("trigger_time_s");
        for name in &snapshot.channel_names {
            header.push(name.as_str());
        }
        wtr.write_record(&header).map_err(|e| e.to_string())?;

        let num_samples = snapshot.times.len();
        for s in 0..num_samples {
            let mut row: Vec<String> = Vec::with_capacity(1 + snapshot.values.len());
            row.push(format!("{}", snapshot.times[s]));
            for ch in &snapshot.values {
                let v = ch.get(s).copied().unwrap_or(f64::NAN);
                row.push(format!("{v}"));
            }
            wtr.write_record(&row).map_err(|e| e.to_string())?;
        }
    }

    wtr.flush().map_err(|e| e.to_string())?;
    Ok(())
}

/// Write the tables, one line per variable.
pub(crate) fn write_vars_csv(path: &Path, rows: &[VarRow]) -> Result<(), String> {
    let mut wtr = csv::Writer::from_path(path).map_err(|e| e.to_string())?;
    wtr.write_record(["table", "read_at", "variable", "value"])
        .map_err(|e| e.to_string())?;
    for row in rows {
        let read_at = row
            .read_at
            .map(|t| t.format("%Y-%m-%d %H:%M:%S%.3f").to_string());
        let value = row.value.map(|v| v.to_string());
        wtr.write_record([
            row.table.as_str(),
            read_at.as_deref().unwrap_or_default(),
            row.variable.as_str(),
            value.as_deref().unwrap_or_default(),
        ])
        .map_err(|e| e.to_string())?;
    }
    wtr.flush().map_err(|e| e.to_string())
}

/// The files of one save. They share their name and differ in extension.
#[derive(Debug, Default, PartialEq)]
pub struct ExportPaths {
    pub wave: Option<PathBuf>,
    pub vars: Option<PathBuf>,
    pub screenshot: Option<PathBuf>,
}

impl ExportPaths {
    /// `chosen` names the wave file, or the tables' file when there is no wave.
    pub fn new(chosen: PathBuf, export: &CsvExport, with_screenshot: bool) -> Self {
        let mut paths = Self::default();
        if export.wave.is_some() {
            paths.vars = (!export.vars.is_empty()).then(|| chosen.with_extension("vars.csv"));
            paths.screenshot = with_screenshot.then(|| chosen.with_extension("png"));
            paths.wave = Some(chosen);
        } else {
            let stem = chosen.with_extension("");
            let base = if stem.extension().is_some_and(|e| e == "vars") {
                &stem
            } else {
                &chosen
            };
            paths.screenshot = with_screenshot.then(|| base.with_extension("png"));
            paths.vars = Some(chosen);
        }
        paths
    }

    /// The files that are already there and would be overwritten.
    pub fn existing(&self) -> Vec<&Path> {
        [&self.wave, &self.vars, &self.screenshot]
            .into_iter()
            .flatten()
            .map(PathBuf::as_path)
            .filter(|path| path.exists())
            .collect()
    }
}

/// A save waiting for confirmation, because it would overwrite files.
pub struct OverwritePending {
    pub paths: ExportPaths,
    pub export: CsvExport,
}

/// CSV export state: Quick Snapshot config + transient save status.
pub struct CsvState {
    /// Quick Snapshot output directory (persisted in workspace.toml).
    pub snapshot_dir: String,
    /// Filename template, e.g. `"wave_${DateTime}"` (persisted).
    pub filename_template: String,
    /// When true, "Save Data" uses ultra-fast snapshot instead of file dialog.
    pub ultra_fast: bool,
    /// When true, saving CSV also saves a PNG screenshot beside it.
    pub save_with_screenshot: bool,
    /// When true, save only the tables (`.vars.csv`), no wave.
    pub only_dataframes: bool,
    /// When true, save only the wave, no `.vars.csv`.
    pub only_wave: bool,

    /// Variables the filename template named last frame (descriptor indexes).
    pub watched_template_vars: Vec<usize>,
    /// Whether the settings window is open.
    pub show_settings: bool,
    /// Receiver for the background CSV write thread's result: the files written.
    pub save_rx: Option<std::sync::mpsc::Receiver<Result<Vec<PathBuf>, String>>>,
    /// Receiver for the background PNG write.
    pub screenshot_save_rx: Option<std::sync::mpsc::Receiver<Result<PathBuf, String>>>,
    /// Set when a save would overwrite existing files.
    pub overwrite_pending: Option<OverwritePending>,
}

impl Default for CsvState {
    fn default() -> Self {
        Self {
            snapshot_dir: String::new(),
            filename_template: "wave_${DateTime}".to_string(),
            ultra_fast: false,
            save_with_screenshot: false,
            only_dataframes: false,
            only_wave: false,
            watched_template_vars: Vec::new(),
            show_settings: false,
            save_rx: None,
            screenshot_save_rx: None,
            overwrite_pending: None,
        }
    }
}

#[cfg(test)]
mod template_tests {
    use super::*;

    fn lookup(name: &str) -> Result<TemplateValue, String> {
        match name {
            "injFreqHz" => Ok(TemplateValue::Float(27.0)),
            "injAmp" => Ok(TemplateValue::Float(1.25)),
            "mode" => Ok(TemplateValue::Int(3)),
            "offset" => Ok(TemplateValue::Int(-12)),
            "zeroInt" => Ok(TemplateValue::Int(0)),
            "coldVar" => Err("'coldVar' has no measured value yet".into()),
            _ => Err(format!("Unknown variable: {name}")),
        }
    }

    #[test]
    fn tokens_expand_variables_and_precision() {
        let out = evaluate_template("htm_${injFreqHz:.0f}Hz_amp${injAmp:.2f}", &lookup).unwrap();
        assert_eq!(out, "htm_27Hz_amp1.25");
    }

    #[test]
    fn integer_var_token_expands_without_decimal_point() {
        let out = evaluate_template("m${mode}_o${offset}_z${zeroInt}_f${injAmp}", &lookup).unwrap();
        assert_eq!(out, "m3_o-12_z0_f1.250000");

        // Explicit format spec still applies when requested.
        let explicit = evaluate_template("m${mode:.2f}", &lookup).unwrap();
        assert_eq!(explicit, "m3.00");
    }

    #[test]
    fn brace_dollar_is_not_a_token() {
        // `{$var}` was an accepted spelling once; it is now literal text, so a
        // stale template fails loudly instead of silently changing meaning.
        let out = evaluate_template("htm_{$injFreqHz}Hz", &lookup).unwrap();
        assert_eq!(out, "htm_{$injFreqHz}Hz");
    }

    #[test]
    fn datetime_token_expands() {
        let out = evaluate_template("wave_${DateTime}", &lookup).unwrap();
        assert!(out.starts_with("wave_"));
        assert_eq!(out.len(), "wave_YYYYMMDD_HHMMSS".len());
    }

    #[test]
    fn unknown_variable_is_an_error() {
        assert!(evaluate_template("${nope}", &lookup).is_err());
    }

    /// A variable that exists but was never read must not silently become 0.0 —
    /// the name would lie about the run.
    #[test]
    fn a_variable_without_a_measured_value_fails_with_its_own_reason() {
        let err = evaluate_template("htm_${coldVar:.2f}", &lookup).unwrap_err();
        assert!(err.contains("no measured value"), "got: {err}");
    }

    #[test]
    fn text_without_tokens_passes_through() {
        assert_eq!(
            evaluate_template("plain_name", &lookup).unwrap(),
            "plain_name"
        );
    }

    #[test]
    fn newlines_in_template_decode_to_underscores() {
        let out =
            evaluate_template("htm\n${injFreqHz:.0f}Hz\r\namp${injAmp:.2f}\rend", &lookup).unwrap();
        assert_eq!(out, "htm_27Hz_amp1.25_end");
    }

    #[test]
    fn template_var_names_extracts_unique_variables_and_ignores_date_tokens() {
        let vars = template_var_names(
            "run_${Date}_${Time}_${DateTime}_${rotateValue.rpm:.0f}_${injAmp}_${rotateValue.rpm:.2f}_${}_${:.2f}_${unclosed",
        );
        assert_eq!(vars, vec!["rotateValue.rpm", "injAmp"]);
    }

    fn wave() -> CsvSnapshot {
        CsvSnapshot {
            channel_names: vec!["ch1".into()],
            times: vec![0.0, 0.001],
            values: vec![vec![0.5, -0.5]],
        }
    }

    fn var_row() -> VarRow {
        use chrono::TimeZone;
        let read_at = Local.with_ymd_and_hms(2026, 12, 24, 15, 8, 38).unwrap();
        VarRow {
            table: "Dataframe 1".into(),
            read_at: Some(read_at + chrono::Duration::milliseconds(412)),
            variable: "vdc".into(),
            value: Some(310.5),
        }
    }

    #[test]
    fn wave_and_tables_are_plain_single_table_files() {
        let path = std::env::temp_dir().join(format!("scope2000_csv_{}.csv", std::process::id()));
        let read_back = || {
            let text = std::fs::read_to_string(&path).unwrap();
            let _ = std::fs::remove_file(&path);
            text.replace("\r\n", "\n")
        };
        write_csv_file(&path, &wave()).expect("write wave");
        assert_eq!(read_back(), "trigger_time_s,ch1\n0,0.5\n0.001,-0.5\n");

        let unread = VarRow {
            read_at: None,
            variable: "cold".into(),
            value: None,
            ..var_row()
        };
        write_vars_csv(&path, &[var_row(), unread]).expect("write tables");
        assert_eq!(
            read_back(),
            "table,read_at,variable,value\n\
             Dataframe 1,2026-12-24 15:08:38.412,vdc,310.5\n\
             Dataframe 1,,cold,\n"
        );
    }

    #[test]
    fn files_of_one_save_share_their_name() {
        let path = |name: &str| Some(PathBuf::from(name));
        let both = CsvExport {
            wave: Some(wave()),
            vars: vec![var_row()],
        };
        // A dot in the name is not an extension.
        assert_eq!(
            ExportPaths::new("run_1.25A.csv".into(), &both, true),
            ExportPaths {
                wave: path("run_1.25A.csv"),
                vars: path("run_1.25A.vars.csv"),
                screenshot: path("run_1.25A.png"),
            }
        );
        let only_wave = CsvExport {
            wave: Some(wave()),
            vars: Vec::new(),
        };
        assert_eq!(
            ExportPaths::new("run.csv".into(), &only_wave, false),
            ExportPaths {
                wave: path("run.csv"),
                ..Default::default()
            }
        );
        let only_tables = CsvExport {
            wave: None,
            vars: vec![var_row()],
        };
        for (chosen, screenshot) in [("run.vars.csv", "run.png"), ("run_1.2.csv", "run_1.2.png")] {
            assert_eq!(
                ExportPaths::new(chosen.into(), &only_tables, true),
                ExportPaths {
                    wave: None,
                    vars: path(chosen),
                    screenshot: path(screenshot),
                }
            );
        }
    }
}
