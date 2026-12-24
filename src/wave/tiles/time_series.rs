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
use crate::wave::pane::{AxisRange, LegendCorner, SeriesConfig};
use crate::wave::selection::Selection;

const GRID_SPACING_MIN_PX: f64 = 8.0;
const Y_AXIS_SIDE_MARGIN: f32 = 4.0;
const MIN_X_AXIS_THICKNESS: f32 = 18.0;
const MIN_Y_AXIS_THICKNESS: f32 = 36.0;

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

/// Padded `(x, y)` ranges for auto-fit. Hidden curves don't count, unless all
/// of them are hidden: then the axes stay where the data is.
fn auto_fit_ranges(series: &[(&SeriesConfig, &TimeSeries)]) -> ((f64, f64), (f64, f64)) {
    let any_visible = series.iter().any(|(config, _)| config.visible);
    let mut x = (f64::INFINITY, f64::NEG_INFINITY);
    let mut y = (f64::INFINITY, f64::NEG_INFINITY);
    for (config, ts) in series {
        if (config.visible || !any_visible)
            && let Some(bounds) = ts.bounds()
        {
            x = (x.0.min(bounds.x_min), x.1.max(bounds.x_max));
            y = (y.0.min(bounds.y_min), y.1.max(bounds.y_max));
        }
    }
    let pad = |(lo, hi): (f64, f64)| -> (f64, f64) {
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
    (pad(x), pad(y))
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

        let had_plot_memory = if let Some(mut mem) = egui_plot::PlotMemory::load(ui.ctx(), plot_id)
        {
            mem.hidden_items.clear();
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
        let trigger_color = props.trigger_visible.then_some(props.trigger_color);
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

        let (padded_x, padded_y) = auto_fit_ranges(&series_data);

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

                    if let Some(x) = trigger_x
                        && let Some(color) = trigger_color
                    {
                        plot_ui.vline(
                            // Without a name it stays out of the legend.
                            VLine::new("", x)
                                .color(color)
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
    use crate::wave::pane::{PaneKind, ViewPane};

    /// Visibility sync and hover highlight key plot items by these ids.
    #[test]
    fn plot_item_ids_match_their_keys() {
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

    struct Plot {
        ctx: egui::Context,
        data: crate::wave::data::PlotData,
        pane: ViewPane,
        time: f64,
    }

    impl Plot {
        /// `small` spans 0..1 and `big` 0..100, over the same second.
        fn new() -> Self {
            let ctx = egui::Context::default();
            theme::setup_fonts_and_icons(&ctx);
            theme::apply_theme(&ctx);
            let mut data = crate::wave::data::PlotData::new(100);
            for (name, max) in [("small", 1.0), ("big", 100.0)] {
                for i in 0..100 {
                    data.push(name, f64::from(i - 50) * 0.01, f64::from(i) * max / 99.0);
                }
            }
            data.set_trigger_tick(0);
            let mut pane = ViewPane::new("Time Series 1", PaneKind::TimeSeries);
            for name in ["small", "big"] {
                pane.add_series(name.into(), egui::Color32::WHITE);
            }
            Self {
                ctx,
                data,
                pane,
                time: 0.0,
            }
        }

        fn frame(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
            self.time += 0.05;
            let input = egui::RawInput {
                time: Some(self.time),
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 400.0),
                )),
                events,
                ..Default::default()
            };
            let inspector = crate::variable::InspectorState::default();
            let mut out = self.ctx.run_ui(input, |ui| {
                let mut delegate = MyTilesDelegate {
                    data: &self.data,
                    inspector: &inspector,
                    refresh: &mut crate::wave::tiles::DataframeRefresh {
                        enabled: false,
                        requested: None,
                    },
                    selection: &mut Selection::None,
                    drop_hover_tile: None,
                    drop_hover_is_internal_move: false,
                    highlight_var: None,
                    hovered_plot_var: None,
                    pending_cross_pane_move: None,
                    drop_feedback: None,
                    time_axis_sync_group: None,
                    scope_channel_limit: 32,
                    scope_channel_names: Default::default(),
                    can_edit_variable_refs: true,
                };
                let _ = delegate.time_series_ui(ui, TileId::from_u64(7), &mut self.pane);
            });
            out.textures_delta.clear();
            out
        }
    }

    #[test]
    fn double_click_fits_the_visible_curves_only() {
        let mut plot = Plot::new();
        plot.frame(vec![]);
        plot.frame(vec![]);
        assert!(plot.pane.properties.last_bounds_y.1 > 100.0);

        // Zoomed in by hand, `big` hidden: double-click fits `small`.
        plot.pane.series[1].visible = false;
        plot.pane.properties.scalar_axis_range = AxisRange::Manual { min: 0.2, max: 0.3 };
        plot.pane.properties.axis_apply_pending = true;
        plot.frame(vec![]);
        assert_eq!(plot.pane.properties.last_bounds_y, (0.2, 0.3));
        let pos = egui::pos2(300.0, 200.0);
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        plot.frame(vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false, true, false] {
            plot.frame(vec![button(pressed)]);
        }
        plot.frame(vec![]);
        let props = &plot.pane.properties;
        assert!(matches!(props.scalar_axis_range, AxisRange::Auto));
        assert!((props.last_bounds_y.0 + 0.025).abs() < 1e-6);
        assert!((props.last_bounds_y.1 - 1.025).abs() < 1e-6);

        // Nothing visible: the axes stay on the data.
        plot.pane.series[0].visible = false;
        plot.frame(vec![]);
        assert!(plot.pane.properties.last_bounds_y.1 > 100.0);
    }

    #[test]
    fn trigger_marker_follows_its_settings_and_stays_out_of_the_legend() {
        let mut plot = Plot::new();
        plot.frame(vec![]);
        let marker_color = |out: &egui::FullOutput, color: egui::Color32| {
            out.shapes.iter().any(|s| {
                matches!(&s.shape, egui::Shape::LineSegment { stroke, .. } if stroke.color == color)
            })
        };
        let out = plot.frame(vec![]);
        assert!(marker_color(&out, theme::YELLOW));
        let texts: Vec<&str> = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.text()),
                _ => None,
            })
            .collect();
        assert!(texts.contains(&"small"), "legend: {texts:?}");
        assert!(!texts.contains(&"Trigger"));

        plot.pane.properties.trigger_color = egui::Color32::LIGHT_BLUE;
        let out = plot.frame(vec![]);
        assert!(marker_color(&out, egui::Color32::LIGHT_BLUE));
        assert!(!marker_color(&out, theme::YELLOW));

        plot.pane.properties.trigger_visible = false;
        assert!(!marker_color(
            &plot.frame(vec![]),
            egui::Color32::LIGHT_BLUE
        ));

        // A stream has no trigger instant to mark.
        plot.pane.properties.trigger_visible = true;
        plot.data.trigger_time = None;
        assert!(!marker_color(
            &plot.frame(vec![]),
            egui::Color32::LIGHT_BLUE
        ));
    }
}
