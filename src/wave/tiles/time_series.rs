use std::borrow::Cow;
use std::ops::RangeInclusive;

use eframe::egui;
use egui::Vec2;
use egui_plot::{
    Axis, ClosestElem, ItemId, Legend, Line, LineStyle, PlotBounds, PlotGeometry, PlotItem,
    PlotItemBase, PlotPoint, PlotTransform, VLine,
};
use egui_tiles::TileId;

use super::MyTilesDelegate;
use crate::theme;
use crate::wave::data::TimeSeries;
use crate::wave::dnd::{self, VarDragPayload};
use crate::wave::pane::{AxisRange, LegendCorner};
use crate::wave::selection::Selection;

const GRID_SPACING_MIN_PX: f64 = 8.0;
const Y_AXIS_SIDE_MARGIN: f32 = 4.0;
const MIN_X_AXIS_THICKNESS: f32 = 18.0;
const MIN_Y_AXIS_THICKNESS: f32 = 36.0;
const TRIGGER_ITEM_LABEL: &str = "Trigger";
const TRIGGER_ITEM_ID_SALT: &str = "scope2000_trigger_marker";

/// What the trigger marker's plot `ItemId` hashes from. Hand this, not a
/// finished `ItemId`, to `.id()`: `.id()` hashes its argument, so an `ItemId`
/// would be hashed twice and never match the legend's hidden set.
fn trigger_item_key(tile_id: TileId) -> (&'static str, u64) {
    (TRIGGER_ITEM_ID_SALT, tile_id.0)
}

/// egui_plot calls initialize after applying linked axes, pan and zoom.
/// Defer M4 until then so the columns match this frame's time range.
struct WaveLine<'a> {
    base: PlotItemBase,
    series: &'a TimeSeries,
    columns: usize,
    stroke: egui::Stroke,
    points: Cow<'a, [PlotPoint]>,
}

impl<'a> WaveLine<'a> {
    fn new(name: &str, series: &'a TimeSeries, columns: usize, stroke: egui::Stroke) -> Self {
        Self {
            base: PlotItemBase::new(name.to_owned()),
            series,
            columns,
            stroke,
            points: Cow::Borrowed(&[]),
        }
    }

    fn line(&self) -> Line<'_> {
        // The band would aggregate M4 again and can overshoot at sharp joins.
        Line::new("", self.points.as_ref())
            .allow_band(false)
            .stroke(self.stroke)
            .highlight(self.highlighted())
    }
}

impl PlotItem for WaveLine<'_> {
    fn initialize(&mut self, x_range: RangeInclusive<f64>) {
        self.points = self.series.render_points(x_range, self.columns);
    }

    fn shapes(&self, ui: &egui::Ui, transform: &PlotTransform, shapes: &mut Vec<egui::Shape>) {
        self.line().shapes(ui, transform, shapes);
    }

    fn find_closest(&self, point: egui::Pos2, transform: &PlotTransform) -> Option<ClosestElem> {
        self.line().find_closest(point, transform)
    }

    fn geometry(&self) -> PlotGeometry<'_> {
        PlotGeometry::Points(&self.points)
    }

    fn bounds(&self) -> PlotBounds {
        self.series.bounds().map_or(PlotBounds::NOTHING, |b| {
            PlotBounds::from_min_max([b.x_min, b.y_min], [b.x_max, b.y_max])
        })
    }

    fn color(&self) -> egui::Color32 {
        self.stroke.color
    }
    fn base(&self) -> &PlotItemBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut PlotItemBase {
        &mut self.base
    }
}

fn axis_bounds_for_layout(
    axis_range: &AxisRange,
    auto_bounds: (f64, f64),
    last_bounds: (f64, f64),
) -> (f64, f64) {
    let valid = |(min, max): (f64, f64)| min.is_finite() && max.is_finite() && max > min;

    match axis_range {
        AxisRange::Manual { min, max } if valid((*min, *max)) => (*min, *max),
        AxisRange::Auto if valid(auto_bounds) => auto_bounds,
        _ if valid(last_bounds) => last_bounds,
        _ => (0.0, 1.0),
    }
}

fn default_axis_tick_label(mark: egui_plot::GridMark) -> String {
    let num_decimals = (-mark.step_size.log10().round()).max(0.0) as usize;
    egui::emath::format_with_decimals_in_range(mark.value, num_decimals..=num_decimals)
}

fn estimate_axis_tick_thickness(
    ui: &egui::Ui,
    axis: Axis,
    bounds: (f64, f64),
    axis_pixels: f32,
) -> f32 {
    let (min, max) = bounds;
    let range = max - min;
    if !min.is_finite() || !max.is_finite() || range <= 0.0 || axis_pixels <= 1.0 {
        return 0.0;
    }

    let base_step_size = range.abs() / axis_pixels as f64 * GRID_SPACING_MIN_PX;
    if !base_step_size.is_finite() || base_step_size <= f64::EPSILON {
        return 0.0;
    }

    let steps = egui_plot::log_grid_spacer(10)(egui_plot::GridInput {
        bounds: (min, max),
        base_step_size,
    });

    let label_spacing = match axis {
        Axis::X => egui::Rangef::new(60.0, 80.0),
        Axis::Y => egui::Rangef::new(20.0, 30.0),
    };
    let font_id = egui::TextStyle::Body.resolve(ui.style());
    let painter = ui.painter();
    let pixels_per_value = axis_pixels as f64 / range.abs();
    let mut thickness: f32 = 0.0;

    for step in steps {
        let spacing_in_points = (pixels_per_value * step.step_size).abs() as f32;
        if spacing_in_points <= label_spacing.min {
            continue;
        }

        let galley = painter.layout_no_wrap(
            default_axis_tick_label(step),
            font_id.clone(),
            ui.visuals().text_color(),
        );
        let galley_size = match axis {
            Axis::X => galley.size(),
            Axis::Y => galley.size() + 2.0 * Y_AXIS_SIDE_MARGIN * Vec2::X,
        };
        let axis_extent = match axis {
            Axis::X => galley_size.x,
            Axis::Y => galley_size.y,
        };

        if spacing_in_points < axis_extent {
            continue;
        }

        thickness = thickness.max(match axis {
            Axis::X => galley_size.y,
            Axis::Y => galley_size.x,
        });
    }

    thickness
}

impl<'a> MyTilesDelegate<'a> {
    pub(super) fn time_series_ui(
        &mut self,
        ui: &mut egui::Ui,
        tile_id: TileId,
        pane: &mut crate::wave::pane::ViewPane,
    ) -> egui_tiles::UiResponse {
        let plot_id = egui::Id::unique(("scope2000_plot", tile_id));
        let trigger_item_id = ItemId::new(trigger_item_key(tile_id));

        let had_plot_memory = if let Some(mut mem) = egui_plot::PlotMemory::load(ui.ctx(), plot_id)
        {
            mem.hidden_items.clear();
            if !pane.properties.trigger_visible {
                mem.hidden_items.insert(trigger_item_id);
            }
            for s in pane.series.iter().filter(|s| !s.visible) {
                mem.hidden_items.insert(ItemId::new(s.label()));
            }
            mem.store(ui.ctx(), plot_id);
            true
        } else {
            false
        };

        let trigger_x = self.data.trigger_time;
        let props = &pane.properties;
        let highlight_var = self.highlight_var;
        ui.style_mut().visuals.extreme_bg_color = props.background;

        let show_grid = props.show_grid;
        let legend_visible = props.legend_visible;
        let legend_corner = props.legend_corner;
        let sync_time_axis = props.sync_time_axis;
        let time_range = props.time_axis_range.clone();
        let scalar_range = props.scalar_axis_range.clone();
        let time_is_auto = matches!(time_range, AxisRange::Auto);
        let scalar_is_auto = matches!(scalar_range, AxisRange::Auto);
        let series_data: Vec<_> = pane
            .series
            .iter()
            .filter_map(|s| {
                let ts = self.data.series.get(&s.var_name)?;
                (!ts.points.is_empty()).then_some((s, ts))
            })
            .collect();

        let has_time_axis_data = !series_data.is_empty();
        let apply_pending = std::mem::take(&mut pane.properties.axis_apply_pending);

        let (padded_x, padded_y) = {
            let mut x_min = f64::INFINITY;
            let mut x_max = f64::NEG_INFINITY;
            let mut y_min = f64::INFINITY;
            let mut y_max = f64::NEG_INFINITY;
            for (_, ts) in &series_data {
                if let Some(bounds) = ts.bounds() {
                    x_min = x_min.min(bounds.x_min);
                    x_max = x_max.max(bounds.x_max);
                    y_min = y_min.min(bounds.y_min);
                    y_max = y_max.max(bounds.y_max);
                }
            }
            let pad = |lo: f64, hi: f64| -> (f64, f64) {
                if !lo.is_finite() || !hi.is_finite() {
                    return (0.0, 1.0);
                }
                let range = hi - lo;
                if !range.is_finite() || range <= 0.0 {
                    return (lo - 1.0, hi + 1.0);
                }
                let m = range * 0.05 / 2.0;
                (lo - m, hi + m)
            };
            (pad(x_min, x_max), pad(y_min, y_max))
        };

        let (inner_resp, payload) =
            ui.dnd_drop_zone::<VarDragPayload, _>(egui::Frame::default(), |ui| {
                ui.painter().rect_filled(ui.max_rect(), 0.0, theme::BG_BODY);

                let complete_size = ui.available_size_before_wrap();
                let x_bounds =
                    axis_bounds_for_layout(&time_range, padded_x, pane.properties.last_bounds_x);
                let y_bounds =
                    axis_bounds_for_layout(&scalar_range, padded_y, pane.properties.last_bounds_y);
                let mut reserved_x = MIN_X_AXIS_THICKNESS;
                let mut reserved_y = MIN_Y_AXIS_THICKNESS;
                for _ in 0..2 {
                    let plot_height = (complete_size.y - reserved_x).max(1.0);
                    reserved_y = reserved_y.max(estimate_axis_tick_thickness(
                        ui,
                        Axis::Y,
                        y_bounds,
                        plot_height,
                    ));
                    let plot_width = (complete_size.x - reserved_y).max(1.0);
                    reserved_x = reserved_x.max(estimate_axis_tick_thickness(
                        ui,
                        Axis::X,
                        x_bounds,
                        plot_width,
                    ));
                }

                let mut plot = egui_plot::Plot::new(tile_id)
                    .id(plot_id)
                    .height(ui.available_height())
                    .allow_drag(true)
                    .allow_zoom(true)
                    .allow_scroll(true)
                    .auto_bounds(egui::Vec2b::new(time_is_auto, scalar_is_auto))
                    .set_margin_fraction(egui::Vec2::ZERO)
                    .y_axis_min_width(reserved_y)
                    .custom_x_axes(vec![
                        egui_plot::AxisHints::new_x().min_thickness(reserved_x),
                    ])
                    .show_grid(show_grid);

                if sync_time_axis
                    && has_time_axis_data
                    && let Some(group_id) = self.time_axis_sync_group
                {
                    plot = plot.link_axis(group_id, egui::Vec2b::new(true, false));
                }

                if time_is_auto {
                    plot = plot.include_x(padded_x.0).include_x(padded_x.1);
                }
                if scalar_is_auto {
                    plot = plot.include_y(padded_y.0).include_y(padded_y.1);
                }

                if legend_visible {
                    let corner = match legend_corner {
                        LegendCorner::LeftTop => egui_plot::Corner::LeftTop,
                        LegendCorner::RightTop => egui_plot::Corner::RightTop,
                        LegendCorner::LeftBottom => egui_plot::Corner::LeftBottom,
                        LegendCorner::RightBottom => egui_plot::Corner::RightBottom,
                    };
                    plot = plot.legend(
                        Legend::default()
                            .position(corner)
                            .follow_insertion_order(true),
                    );
                }

                let plot_resp = plot.show(ui, |plot_ui| {
                    if apply_pending {
                        plot_ui.set_auto_bounds(egui::Vec2b::new(time_is_auto, scalar_is_auto));
                        if let AxisRange::Manual { min, max } = &time_range {
                            plot_ui.set_plot_bounds_x(*min..=*max);
                        }
                        if let AxisRange::Manual { min, max } = &scalar_range {
                            plot_ui.set_plot_bounds_y(*min..=*max);
                        }
                    }

                    if let Some(x) = trigger_x {
                        plot_ui.vline(
                            VLine::new(TRIGGER_ITEM_LABEL, x)
                                .id(trigger_item_key(tile_id))
                                .color(theme::YELLOW)
                                .style(LineStyle::dashed_dense())
                                .width(1.0_f32)
                                .allow_hover(false),
                        );
                    }

                    let columns = (plot_ui.response().rect.width()
                        * plot_ui.ctx().pixels_per_point())
                    .round() as usize;
                    for (config, ts) in &series_data {
                        let stroke = egui::Stroke::new(config.width, config.color);
                        let mut line = WaveLine::new(config.label(), ts, columns, stroke);
                        if highlight_var == Some((tile_id, line.id())) {
                            line.highlight();
                        }
                        plot_ui.add(line);
                    }
                });

                let bounds = plot_resp.transform.bounds();
                let bounds_x = (bounds.min()[0], bounds.max()[0]);
                let bounds_y = (bounds.min()[1], bounds.max()[1]);

                let plot_clicked = plot_resp.response.clicked();

                (
                    plot_resp.hovered_plot_item,
                    bounds_x,
                    bounds_y,
                    plot_clicked,
                )
            });

        let (hovered_item, bounds_x, bounds_y, plot_clicked) = inner_resp.inner;
        pane.properties.last_bounds_x = bounds_x;
        pane.properties.last_bounds_y = bounds_y;

        let mem_auto = egui_plot::PlotMemory::load(ui.ctx(), plot_id)
            .map(|m| m.auto_bounds)
            .unwrap_or(egui::Vec2b::TRUE);
        pane.properties.time_axis_range = if mem_auto.x {
            AxisRange::Auto
        } else {
            AxisRange::Manual {
                min: bounds_x.0,
                max: bounds_x.1,
            }
        };
        pane.properties.scalar_axis_range = if mem_auto.y {
            AxisRange::Auto
        } else {
            AxisRange::Manual {
                min: bounds_y.0,
                max: bounds_y.1,
            }
        };

        if had_plot_memory && let Some(mem) = egui_plot::PlotMemory::load(ui.ctx(), plot_id) {
            if trigger_x.is_some() {
                pane.properties.trigger_visible = !mem.hidden_items.contains(&trigger_item_id);
            }
            for s in pane.series.iter_mut() {
                let id = ItemId::new(s.label());
                s.visible = !mem.hidden_items.contains(&id);
            }
        }

        if let Some(id) = hovered_item {
            self.hovered_plot_var = Some((tile_id, id));
        }

        if self.can_edit_variable_refs
            && inner_resp.response.contains_pointer()
            && egui::DragAndDrop::payload::<VarDragPayload>(ui.ctx())
                .is_some_and(|payload| dnd::can_drop_on_wave_body(&payload.source, tile_id))
        {
            self.drop_hover_tile = Some(tile_id);
        }

        if self.can_edit_variable_refs
            && let Some(dropped) = payload
            && let Some(fb) = self.apply_drop(ui.ctx(), tile_id, pane, &dropped)
        {
            self.drop_feedback = Some(fb);
        }

        if plot_clicked && !super::is_pane_selected(self.selection, tile_id) {
            *self.selection = Selection::Pane(tile_id);
        }

        egui_tiles::UiResponse::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Visibility sync and hover highlight key plot items by these ids.
    #[test]
    fn plot_item_ids_match_their_keys() {
        let tile_id = TileId::from_u64(7);
        let marker = VLine::new(TRIGGER_ITEM_LABEL, 0.0).id(trigger_item_key(tile_id));
        assert_eq!(
            PlotItem::id(&marker),
            ItemId::new(trigger_item_key(tile_id))
        );

        let data = TimeSeries::new(0);
        let series = WaveLine::new("v_dc", &data, 1, egui::Stroke::NONE);
        assert_eq!(PlotItem::id(&series), ItemId::new("v_dc"));
    }

    #[test]
    fn dense_sawtooth_stays_within_stroke_of_sample_extrema() {
        let mut data = crate::wave::data::PlotData::new(100_000);
        let times: Vec<_> = (0..100_000).map(|i| f64::from(i) * 0.00005).collect();
        let values: Vec<_> = (0..100_000)
            .map(|i| f64::from(i % 301) * 1024.0 / 300.0)
            .collect();
        data.append_channel_samples(
            &[crate::variable::test_support::param("abz")],
            &times,
            &[values],
        )
        .unwrap();
        let frame = egui::Rect::from_min_size(egui::pos2(50.0, 100.0), egui::vec2(1024.0, 160.0));
        let bounds = PlotBounds::from_min_max([0.0, 0.0], [5.0, 1024.0]);
        let transform = PlotTransform::new(frame, bounds, false);

        egui::__run_test_ui(|ui| {
            for highlight in [false, true] {
                let mut line = WaveLine::new(
                    "abz",
                    &data.series["abz"],
                    1024,
                    egui::Stroke::new(1.5_f32, egui::Color32::RED),
                );
                if highlight {
                    line.highlight();
                }
                line.initialize(bounds.range_x());
                let mut shapes = Vec::new();
                line.shapes(ui, &transform, &mut shapes);
                let mut mesh = egui::Mesh::default();
                let mut tess =
                    egui::epaint::Tessellator::new(1.0, Default::default(), [1, 1], vec![]);
                for shape in shapes {
                    tess.tessellate_shape(shape, &mut mesh);
                }
                let drawn = mesh.calc_bounds();
                // Allow for stroke width (doubled on highlight) and antialiasing.
                assert!(
                    (drawn.top() - frame.top()).abs() < 3.0
                        && (drawn.bottom() - frame.bottom()).abs() < 3.0,
                    "highlight={highlight}, frame={frame:?}, drawn={drawn:?}"
                );
            }
        });
    }
}
