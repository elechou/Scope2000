use std::path::{Path, PathBuf};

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

/// Frozen copy of wave and/or scalar data, ready for CSV writing.
pub struct CsvSnapshot {
    /// Optional scalar rows inserted at the start of the CSV
    /// (row 1: sorted unique variable names, row 2: raw natural values).
    pub dataframe_vars: Vec<(String, Option<f64>)>,
    /// Column headers sorted alphabetically by variable name.
    pub channel_names: Vec<String>,
    /// Shared trigger-relative time axis in seconds.
    pub times: Vec<f64>,
    /// `values[channel_index][sample_index]` — parallel to `times`.
    pub values: Vec<Vec<f64>>,
}

/// Write a `CsvSnapshot` to disk: optional 2-row scalar block followed by
/// `trigger_time_s` + one column per wave channel. Shared by the CSV export
/// and the Script Runner's `save_csv()`.
pub(crate) fn write_csv_file(path: &Path, snapshot: &CsvSnapshot) -> Result<(), String> {
    let mut wtr = csv::WriterBuilder::new()
        .flexible(true)
        .from_path(path)
        .map_err(|e| e.to_string())?;

    if !snapshot.dataframe_vars.is_empty() {
        let names: Vec<&str> = snapshot
            .dataframe_vars
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        wtr.write_record(&names).map_err(|e| e.to_string())?;

        let values: Vec<String> = snapshot
            .dataframe_vars
            .iter()
            .map(|(_, val)| val.map(|v| format!("{v}")).unwrap_or_default())
            .collect();
        wtr.write_record(&values).map_err(|e| e.to_string())?;
    }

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

/// Pending overwrite confirmation for Quick Snapshot.
pub struct OverwritePending {
    pub csv_path: PathBuf,
    pub screenshot_path: Option<PathBuf>,
    pub snapshot: CsvSnapshot,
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
    /// When true, export only the 2-row scalar variable block (no wave rows).
    pub only_dataframes: bool,
    /// When true, export only the wave table (no 2-row scalar block).
    pub only_wave: bool,

    /// Variables the filename template named last frame (descriptor indexes).
    pub watched_template_vars: Vec<usize>,
    /// Whether the settings window is open.
    pub show_settings: bool,
    /// Receiver for the background CSV write thread's result.
    pub save_rx: Option<std::sync::mpsc::Receiver<Result<PathBuf, String>>>,
    /// Receiver for the background PNG write.
    pub screenshot_save_rx: Option<std::sync::mpsc::Receiver<Result<PathBuf, String>>>,
    /// Set when a Quick Snapshot would overwrite an existing file.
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

    #[test]
    fn write_csv_file_prepends_scalar_rows_and_supports_all_modes() {
        let dir = std::env::temp_dir();
        let pid = std::process::id();

        // Both mode: 3 scalar columns followed by 2 wave columns (time + 1ch)
        let both_path = dir.join(format!("scope2000_csv_both_{pid}.csv"));
        let both = CsvSnapshot {
            dataframe_vars: vec![
                ("a".into(), Some(1.25)),
                ("b".into(), None),
                ("c".into(), Some(1500.0)),
            ],
            channel_names: vec!["ch1".into()],
            times: vec![0.0, 0.001],
            values: vec![vec![0.5, -0.5]],
        };
        write_csv_file(&both_path, &both).expect("write both csv");
        let both_text = std::fs::read_to_string(&both_path).unwrap();
        let _ = std::fs::remove_file(&both_path);
        assert_eq!(
            both_text.replace("\r\n", "\n"),
            "a,b,c\n1.25,,1500\ntrigger_time_s,ch1\n0,0.5\n0.001,-0.5\n"
        );

        // Only Dataframes mode: 2 rows, no wave section
        let df_path = dir.join(format!("scope2000_csv_df_{pid}.csv"));
        let df_only = CsvSnapshot {
            dataframe_vars: vec![("rpm".into(), Some(1499.75))],
            channel_names: Vec::new(),
            times: Vec::new(),
            values: Vec::new(),
        };
        write_csv_file(&df_path, &df_only).expect("write df-only csv");
        let df_text = std::fs::read_to_string(&df_path).unwrap();
        let _ = std::fs::remove_file(&df_path);
        assert_eq!(df_text.replace("\r\n", "\n"), "rpm\n1499.75\n");

        // Only Wave mode: no scalar rows
        let wave_path = dir.join(format!("scope2000_csv_wave_{pid}.csv"));
        let wave_only = CsvSnapshot {
            dataframe_vars: Vec::new(),
            channel_names: vec!["ch1".into()],
            times: vec![0.0],
            values: vec![vec![3.25]],
        };
        write_csv_file(&wave_path, &wave_only).expect("write wave-only csv");
        let wave_text = std::fs::read_to_string(&wave_path).unwrap();
        let _ = std::fs::remove_file(&wave_path);
        assert_eq!(
            wave_text.replace("\r\n", "\n"),
            "trigger_time_s,ch1\n0,3.25\n"
        );
    }
}
