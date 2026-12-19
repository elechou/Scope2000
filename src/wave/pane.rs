use eframe::egui;
use serde::{Deserialize, Serialize};

/// The type of view a pane displays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PaneKind {
    TimeSeries,
    Dataframe,
}

impl PaneKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::TimeSeries => "Time Series",
            Self::Dataframe => "Dataframe",
        }
    }

    /// SVG icon URI (for egui::Image contexts).
    pub fn icon_uri(&self) -> &'static str {
        match self {
            Self::TimeSeries => crate::theme::ICON_TIMESERIES,
            Self::Dataframe => crate::theme::ICON_DATAFRAME,
        }
    }
}

/// Legend position corner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum LegendCorner {
    LeftTop,
    #[default]
    RightTop,
    LeftBottom,
    RightBottom,
}

impl LegendCorner {
    pub const ALL: &[Self] = &[
        Self::LeftTop,
        Self::RightTop,
        Self::LeftBottom,
        Self::RightBottom,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            Self::LeftTop => "Left Top",
            Self::RightTop => "Right Top",
            Self::LeftBottom => "Left Bottom",
            Self::RightBottom => "Right Bottom",
        }
    }
}

/// Axis range: auto-fit or manually specified bounds.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub enum AxisRange {
    #[default]
    Auto,
    Manual {
        min: f64,
        max: f64,
    },
}

/// Serde adapter for egui::Color32 — serializes as "#RRGGBB".
mod color32_serde {
    use eframe::egui;
    use serde::{self, Deserialize, Deserializer, Serializer};

    pub fn serialize<S>(color: &egui::Color32, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let [r, g, b, _] = color.to_array();
        serializer.serialize_str(&format!("#{r:02X}{g:02X}{b:02X}"))
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<egui::Color32, D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        let s = s.trim_start_matches('#');
        if s.len() < 6 {
            return Err(serde::de::Error::custom("color string too short"));
        }
        let r = u8::from_str_radix(&s[0..2], 16).map_err(serde::de::Error::custom)?;
        let g = u8::from_str_radix(&s[2..4], 16).map_err(serde::de::Error::custom)?;
        let b = u8::from_str_radix(&s[4..6], 16).map_err(serde::de::Error::custom)?;
        Ok(egui::Color32::from_rgb(r, g, b))
    }
}

/// Configuration for a single series in a time-series plot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeriesConfig {
    pub var_name: String,
    #[serde(with = "color32_serde")]
    pub color: egui::Color32,
    pub visible: bool,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default = "default_line_width")]
    pub width: f32,
    /// Display row index in a Dataframe table (allows blank rows in between).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table_row: Option<usize>,
    /// Display data-column-pair index in a multi-column Dataframe table (0-based).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table_col: Option<usize>,
}

fn default_line_width() -> f32 {
    1.5
}

impl SeriesConfig {
    pub fn new(var_name: String, color: egui::Color32) -> Self {
        Self {
            var_name,
            color,
            visible: true,
            display_name: None,
            width: 1.5,
            table_row: None,
            table_col: None,
        }
    }

    /// Returns the display name, falling back to var_name.
    pub fn label(&self) -> &str {
        self.display_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.var_name)
    }
}

/// Persisted configuration for a Dataframe pane.
pub const DATAFRAME_MAX_COLUMNS: usize = 8;
pub const DATAFRAME_MAX_FLOAT_DECIMALS: usize = 8;
pub const DATAFRAME_MIN_WIDTH_RATIO: f32 = 0.01;
pub const DATAFRAME_MAX_WIDTH_RATIO: f32 = 999.0;
pub const DATAFRAME_DEFAULT_REFRESH_INTERVAL_SECS: f32 = 1.0;
pub const DATAFRAME_MIN_REFRESH_INTERVAL_SECS: f32 = 0.1;
pub const DATAFRAME_MAX_REFRESH_INTERVAL_SECS: f32 = 3600.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DataframeProperties {
    /// Number of (Variable, Value) data column pairs (1..=DATAFRAME_MAX_COLUMNS).
    pub column_count: usize,
    /// Relative width weight for each individual table column (len == 2 * column_count).
    /// All columns start with equal weight (1.0).
    pub column_weights: Vec<f32>,
    /// Draft Variable:Value width ratio in Selection, applied on demand.
    pub width_ratio: [f32; 2],
    /// Auto-refresh polling interval in seconds.
    pub refresh_interval_secs: f32,
    /// Fixed decimal places for floating-point values (`None` = automatic).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub float_decimals: Option<usize>,
}

impl Default for DataframeProperties {
    fn default() -> Self {
        Self {
            column_count: 1,
            column_weights: vec![1.0, 1.0],
            width_ratio: [1.0, 1.0],
            refresh_interval_secs: DATAFRAME_DEFAULT_REFRESH_INTERVAL_SECS,
            float_decimals: None,
        }
    }
}

impl DataframeProperties {
    /// Clamp values and synchronize per-column weights to `2 * column_count`.
    pub fn normalize(&mut self) {
        self.column_count = self.column_count.clamp(1, DATAFRAME_MAX_COLUMNS);

        if !self.refresh_interval_secs.is_finite() {
            self.refresh_interval_secs = DATAFRAME_DEFAULT_REFRESH_INTERVAL_SECS;
        }
        self.refresh_interval_secs = self.refresh_interval_secs.clamp(
            DATAFRAME_MIN_REFRESH_INTERVAL_SECS,
            DATAFRAME_MAX_REFRESH_INTERVAL_SECS,
        );

        if let Some(d) = self.float_decimals {
            self.float_decimals = Some(d.min(DATAFRAME_MAX_FLOAT_DECIMALS));
        }

        for r in &mut self.width_ratio {
            if !r.is_finite() || *r <= 0.0 {
                *r = 1.0;
            }
            *r = r.clamp(DATAFRAME_MIN_WIDTH_RATIO, DATAFRAME_MAX_WIDTH_RATIO);
        }

        let total_cols = self.column_count * 2;
        for w in &mut self.column_weights {
            if !w.is_finite() || *w <= 0.0 {
                *w = 1.0;
            }
        }
        if self.column_weights.len() > total_cols {
            self.column_weights.truncate(total_cols);
        } else if self.column_weights.len() < total_cols {
            let avg = if self.column_weights.is_empty() {
                1.0
            } else {
                self.column_weights.iter().sum::<f32>() / self.column_weights.len() as f32
            };
            self.column_weights.resize(total_cols, avg);
        }
    }

    /// Apply `width_ratio` uniformly to every `(Variable, Value)` column pair.
    pub fn apply_width_ratio(&mut self) {
        self.normalize();
        let [var_r, val_r] = self.width_ratio;
        self.column_weights.clear();
        self.column_weights.reserve(self.column_count * 2);
        for _ in 0..self.column_count {
            self.column_weights.push(var_r);
            self.column_weights.push(val_r);
        }
    }

    pub fn refresh_interval_ms(&self) -> u64 {
        let secs = if self.refresh_interval_secs.is_finite() {
            self.refresh_interval_secs.clamp(
                DATAFRAME_MIN_REFRESH_INTERVAL_SECS,
                DATAFRAME_MAX_REFRESH_INTERVAL_SECS,
            )
        } else {
            DATAFRAME_DEFAULT_REFRESH_INTERVAL_SECS
        };
        (secs * 1000.0).round().max(100.0) as u64
    }
}

/// View-level properties for a pane (TimeSeries or Dataframe).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewProperties {
    #[serde(with = "color32_serde")]
    pub background: egui::Color32,
    pub show_grid: bool,
    pub legend_visible: bool,
    pub trigger_visible: bool,
    pub legend_corner: LegendCorner,
    pub sync_time_axis: bool,
    pub time_axis_range: AxisRange,
    pub scalar_axis_range: AxisRange,
    /// Dataframe-specific persisted layout and refresh settings.
    pub dataframe: DataframeProperties,
    /// Last known auto-fit bounds from the plot (updated every frame, not persisted).
    #[serde(skip)]
    pub last_bounds_x: (f64, f64),
    #[serde(skip)]
    pub last_bounds_y: (f64, f64),
    /// One-shot flag: push our `AxisRange` state into egui_plot's PlotMemory on
    /// the next frame. Set by Selection-panel edits, and defaults to `true` so
    /// freshly created or deserialized panes apply their saved Manual bounds
    /// on the first frame. Otherwise the plot's own interaction (drag/zoom/
    /// double-click) drives state, which we mirror back into the AxisRange.
    #[serde(skip)]
    pub axis_apply_pending: bool,
}

impl Default for ViewProperties {
    fn default() -> Self {
        Self {
            background: egui::Color32::from_rgb(0, 0, 0),
            show_grid: true,
            legend_visible: true,
            trigger_visible: true,
            legend_corner: LegendCorner::default(),
            sync_time_axis: true,
            time_axis_range: AxisRange::Auto,
            scalar_axis_range: AxisRange::Auto,
            dataframe: DataframeProperties::default(),
            last_bounds_x: (0.0, 1.0),
            last_bounds_y: (0.0, 1.0),
            axis_apply_pending: true,
        }
    }
}

/// A view pane that lives inside egui_tiles.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ViewPane {
    pub name: String,
    pub kind: PaneKind,
    /// Series configurations (used by TimeSeries panes).
    pub series: Vec<SeriesConfig>,
    #[serde(default)]
    pub properties: ViewProperties,
}

impl ViewPane {
    pub fn new(name: impl Into<String>, kind: PaneKind) -> Self {
        Self {
            name: name.into(),
            kind,
            series: Vec::new(),
            properties: ViewProperties::default(),
        }
    }

    pub fn add_series(&mut self, var_name: String, color: egui::Color32) {
        self.series.push(SeriesConfig::new(var_name, color));
    }

    /// Update the Dataframe column-pair count, folding any overflow-column
    /// entries into the last remaining column so no variables are lost.
    pub fn set_dataframe_column_count(&mut self, count: usize) {
        self.properties.dataframe.column_count = count.clamp(1, DATAFRAME_MAX_COLUMNS);
        self.properties.dataframe.normalize();
        let max_col = self.properties.dataframe.column_count - 1;

        let mut next_row = self
            .series
            .iter()
            .filter(|s| s.table_col.unwrap_or(0) == max_col)
            .filter_map(|s| s.table_row)
            .max()
            .map_or(0, |last| last + 1);

        let mut overflow_indices: Vec<(usize, usize, usize)> = self
            .series
            .iter()
            .enumerate()
            .filter_map(|(idx, s)| {
                let col = s.table_col.unwrap_or(0);
                (col > max_col).then_some((col, s.table_row.unwrap_or(usize::MAX), idx))
            })
            .collect();
        overflow_indices.sort_unstable();

        for (_, _, idx) in overflow_indices {
            if let Some(s) = self.series.get_mut(idx) {
                s.table_col = Some(max_col);
                s.table_row = Some(next_row);
                next_row += 1;
            }
        }
        self.series
            .sort_by_key(|s| (s.table_col.unwrap_or(0), s.table_row.unwrap_or(usize::MAX)));
    }

    /// Sort all Dataframe variables naturally by name and distribute them
    /// evenly across the current number of data columns.
    pub fn auto_arrange_dataframe(&mut self) {
        self.properties.dataframe.normalize();
        let num_cols = self.properties.dataframe.column_count;

        let mut visible_indices: Vec<usize> = self
            .series
            .iter()
            .enumerate()
            .filter_map(|(idx, s)| s.visible.then_some(idx))
            .collect();
        visible_indices.sort_by(|&a, &b| {
            crate::variable::natural_descriptor_cmp(
                &self.series[a].var_name,
                &self.series[b].var_name,
            )
        });

        let total = visible_indices.len();
        let base = total / num_cols;
        let rem = total % num_cols;
        let mut cursor = 0usize;
        while cursor < visible_indices.len() {
            let prefix = struct_prefix(&self.series[visible_indices[cursor]].var_name);
            let mut end = cursor + 1;
            if let Some(p) = prefix {
                while end < visible_indices.len()
                    && struct_prefix(&self.series[visible_indices[end]].var_name) == Some(p)
                {
                    end += 1;
                }
            }

            let is_struct_group = prefix.is_some() && end - cursor >= 2;
            let group_id = if is_struct_group {
                let id = next_group_id;
                next_group_id += 1;
                Some(id)
            } else {
                None
            };

            if is_struct_group && keep_structs {
                units.push(ArrangeUnit {
                    indices: visible_indices[cursor..end].to_vec(),
                    struct_group: group_id,
                });
            } else {
                for &idx in &visible_indices[cursor..end] {
                    units.push(ArrangeUnit {
                        indices: vec![idx],
                        struct_group: group_id,
                    });
                }
            }
            cursor = end;
        }

        let m = units.len();
        let mut item_prefix = vec![0usize; m + 1];
        let mut gap_prefix = vec![0usize; m + 1];
        for i in 0..m {
            item_prefix[i + 1] = item_prefix[i] + units[i].indices.len();
            let has_gap =
                i > 0 && struct_gaps && units[i - 1].struct_group != units[i].struct_group;
            gap_prefix[i + 1] = gap_prefix[i] + usize::from(has_gap);
        }
        let range_height = |start: usize, end: usize| -> usize {
            if start >= end {
                0
            } else {
                (item_prefix[end] - item_prefix[start]) + (gap_prefix[end] - gap_prefix[start + 1])
            }
        };

        // Partition `units[0..m]` into `num_cols` contiguous columns minimizing
        // `(max_col_height, sum_of_squared_heights)`, preferring fuller earlier
        // columns on ties.
        let mut dp = vec![vec![(usize::MAX, u128::MAX); m + 1]; num_cols + 1];
        let mut split = vec![vec![m; m + 1]; num_cols + 1];
        for i in 0..=m {
            let h = range_height(i, m);
            dp[1][i] = (h, (h as u128) * (h as u128));
            split[1][i] = m;
        }
        for c in 2..=num_cols {
            for i in 0..=m {
                let mut best = (usize::MAX, u128::MAX);
                let mut best_j = m;
                for (j, &(rest_max, rest_sq)) in dp[c - 1].iter().enumerate().skip(i) {
                    let h = range_height(i, j);
                    if h > best.0 {
                        break;
                    }
                    let cand = (h.max(rest_max), (h as u128) * (h as u128) + rest_sq);
                    if cand <= best {
                        best = cand;
                        best_j = j;
                    }
                }
                dp[c][i] = best;
                split[c][i] = best_j;
            }
        }

        let mut start = 0usize;
        let mut max_col_height = 0usize;
        for col in 0..num_cols {
            let col_len = base + usize::from(col < rem);
            for row in 0..col_len {
                let idx = visible_indices[cursor];
                self.series[idx].table_col = Some(col);
                self.series[idx].table_row = Some(row);
                cursor += 1;
            }
        }

        // Keep hidden entries out of the visible grid without colliding.
        let mut hidden_row = base + usize::from(rem > 0);
        for s in &mut self.series {
            if !s.visible {
                s.table_col = Some(num_cols - 1);
                s.table_row = Some(hidden_row);
                hidden_row += 1;
            }
        }

        self.series
            .sort_by_key(|s| (s.table_col.unwrap_or(0), s.table_row.unwrap_or(usize::MAX)));
    }
}

/// Immediate parent struct prefix of a dotted variable name (`"iref.u"` -> `Some("iref")`).
fn struct_prefix(name: &str) -> Option<&str> {
    // Array elements (`offset[0]`) group under the array like struct members.
    name.rfind(['.', '['])
        .map(|end| &name[..end])
        .filter(|prefix| !prefix.is_empty())
}

/// Default color palette for plot series.
const COLORS: &[egui::Color32] = &[
    egui::Color32::from_rgb(255, 107, 107), // red
    egui::Color32::from_rgb(78, 205, 196),  // teal
    egui::Color32::from_rgb(255, 230, 109), // yellow
    egui::Color32::from_rgb(107, 185, 240), // blue
    egui::Color32::from_rgb(200, 150, 255), // purple
    egui::Color32::from_rgb(255, 180, 107), // orange
    egui::Color32::from_rgb(150, 255, 150), // green
    egui::Color32::from_rgb(255, 150, 200), // pink
];

pub fn default_color(index: usize) -> egui::Color32 {
    COLORS[index % COLORS.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_time_series_pane_syncs_time_axis() {
        let pane = ViewPane::new("Time Series 1", PaneKind::TimeSeries);

        assert!(pane.properties.sync_time_axis);
    }

    #[test]
    fn missing_time_axis_sync_property_defaults_to_enabled() {
        let props: ViewProperties = serde_json::from_str("{}").expect("properties");

        assert!(props.sync_time_axis);
    }

    #[test]
    fn missing_trigger_visibility_defaults_to_visible() {
        let props: ViewProperties = serde_json::from_str("{}").expect("properties");

        assert!(props.trigger_visible);
    }
}
