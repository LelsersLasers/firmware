//! Scope rendering uses one shared X window with independently configured plot lanes.
use super::*;
use eframe::egui::{self, Color32};
use ui::scope_settings::{AxisSide, Destination, ScopeConfig, TraceMode};

struct AxisView {
    index: usize,
    right: bool,
    label: String,
    tick_unit: String,
    color: Option<Color32>,
}

/// Scale trace stroke thickness as a function of plot dimensions (`plot_width`, `plot_height`)
/// and active time window zoom (`window_s`).
///
/// - Small multi-tile plots (`~450x220`) zoomed out (`>= 120 s`) stay at `base_width` (`1.5 px`).
/// - Large/full-workspace plots (`~1150x700`) and zoomed-in windows (`< 120 s`) smoothly scale up
///   so lines have more visual weight on large canvases and high-zoom views.
pub(super) fn adaptive_trace_width(
    base_width: f32,
    plot_width: f32,
    plot_height: f32,
    window_s: f64,
) -> f32 {
    let geom_dim = (plot_width.max(1.0) * plot_height.max(1.0)).sqrt();
    let size_t = ((geom_dim - 300.0) / 650.0).clamp(0.0, 1.0);
    let size_scale = 1.0 + 0.45 * size_t;

    let clamped_s = window_s.clamp(2.0, 120.0);
    let zoom_t = ((120.0_f64.ln() - clamped_s.ln()) / (120.0_f64.ln() - 2.0_f64.ln()))
        .clamp(0.0, 1.0) as f32;
    let zoom_scale = 1.0 + 0.45 * zoom_t;

    (base_width * size_scale * zoom_scale).clamp(base_width, 4.5)
}

fn axis_label(quantity: Option<&str>, unit: &str, custom_label: &str) -> String {
    let unit = if unit.trim().is_empty() {
        "unit unknown"
    } else {
        unit
    };
    let name = if custom_label.is_empty() {
        quantity
    } else {
        Some(custom_label)
    };
    match name {
        None => unit.to_owned(),
        Some(name)
            if name == unit
                || name.ends_with(&format!("({unit})"))
                || name.ends_with(&format!("[{unit}]")) =>
        {
            name.to_owned()
        }
        Some(name) => format!("{name} ({unit})"),
    }
}

fn axes(
    cached: &CachedScopeData,
    config: &ScopeConfig,
    channels: &[ScopeChannel],
) -> Vec<AxisView> {
    let sides = config.resolved_axis_sides(channels);
    cached
        .unit_groups
        .iter()
        .enumerate()
        .filter_map(|(index, key)| {
            let side = sides.get(key)?;
            let mut members = channels.iter().filter(|channel| {
                !config.style(&channel.signal_id).discrete && config.axis_key(channel) == *key
            });
            let first = members.next()?;
            let mut quantity = ui::scope_settings::axis_quantity(&first.signal_id);
            let mut unit = first.unit.as_str();
            for member in members {
                if ui::scope_settings::axis_quantity(&member.signal_id) != quantity {
                    quantity = None;
                }
                if member.unit != unit {
                    unit = "mixed units";
                }
            }
            let config = config.axis_config(key);
            let custom_label = config.map_or("", |axis| axis.label.as_str());
            let color = config
                .and_then(|axis| axis.color)
                .map(|[r, g, b]| Color32::from_rgb(r, g, b));
            Some(AxisView {
                index,
                right: *side == AxisSide::Right,
                label: axis_label(quantity, unit, custom_label),
                tick_unit: if unit == "mixed units" {
                    String::new()
                } else {
                    unit.trim().to_owned()
                },
                color,
            })
        })
        .collect()
}

fn hints(
    cached: &CachedScopeData,
    axes: &[AxisView],
    slots: (usize, usize),
    compact_y: bool,
) -> Vec<egui_plot::AxisHints<'static>> {
    let min_thick = 14.0;
    let mut result = Vec::new();
    for (right, count) in [(false, slots.0), (true, slots.1)] {
        let selected: Vec<_> = axes.iter().filter(|axis| axis.right == right).collect();
        for slot in 0..count {
            let placement = if right {
                egui_plot::HPlacement::Right
            } else {
                egui_plot::HPlacement::Left
            };
            let hint = egui_plot::AxisHints::new_y()
                .placement(placement)
                .min_thickness(min_thick);
            result.push(if let Some(axis) = selected.get(slot) {
                let tf = cached.unit_transforms[axis.index];
                let unit = axis.tick_unit.clone();
                let hint = if compact_y {
                    hint.label_spacing(16.0..=26.0)
                } else if unit.is_empty() {
                    hint
                } else {
                    hint.label_spacing(28.0..=40.0)
                };
                hint.formatter(move |mark, _| {
                    let value = tf.plot_to_phys(mark.value);
                    let step = (mark.step_size / tf.scale.abs().max(1e-9)).max(1e-6);
                    let decimals = (-step.log10().floor() as isize).clamp(0, 3) as usize;
                    let number =
                        egui::emath::format_with_decimals_in_range(value, decimals..=decimals);
                    if unit.is_empty() {
                        number
                    } else if compact_y {
                        if matches!(unit.as_str(), "%" | "s" | "g") {
                            format!("{number}{unit}")
                        } else {
                            format!("{number} {unit}")
                        }
                    } else {
                        format!("{number}\n{unit}")
                    }
                })
            } else {
                hint.formatter(|_, _| String::new())
            });
        }
    }
    result
}

fn focus_opacity(focused: Option<usize>, channel_index: usize) -> f32 {
    if focused.is_some_and(|index| index != channel_index) {
        0.22
    } else {
        1.0
    }
}

impl Scope {
    fn channel_is_visible(&self, channel: &ScopeChannel) -> bool {
        self.solo_channel.as_ref().map_or_else(
            || !self.hidden_channels.contains(&channel.signal_id),
            |solo| solo == &channel.signal_id,
        )
    }

    pub(super) fn build_legend_entries(
        &self,
        view: &workspace_view::WorkspaceDataView<'_>,
        comparison: &[daqcore::storage::Annotation],
        channel_stats: &[Option<ChannelStats>],
    ) -> Vec<ui::scope_legend::Entry> {
        let Some(cached) = self.cached_data.as_ref() else {
            return Vec::new();
        };
        let is_comparison = comparison.len() >= 2;
        let x_mode = self.x_axis_mode;
        let start_ms = view.timeline.start_utc_ms();
        let reference_ms = if is_comparison {
            comparison[0].start_utc_ms
        } else {
            start_ms
        };
        let max_x = cached.max_x_bound;
        let to_x = |time: i64| match x_mode {
            ScopeXAxisMode::TrackDistance => {
                if is_comparison
                    && let Some((_, _, timestamps, distances)) = cached
                        .comparison_distance_lookups
                        .iter()
                        .find(|(s, e, ts, _)| !ts.is_empty() && time >= *s && time <= *e)
                {
                    return interpolate_distance_at_ms(timestamps, distances, time);
                }
                cached
                    .primary_distance_lookup
                    .as_ref()
                    .and_then(|(_, timestamps, distances)| {
                        interpolate_distance_at_ms(timestamps, distances, time)
                    })
            }
            _ => {
                if is_comparison
                    && let Some(ann) = comparison.iter().find(|ann| {
                        let end = ann.end_utc_ms.unwrap_or(ann.start_utc_ms + 30_000);
                        time >= ann.start_utc_ms && time <= end
                    })
                {
                    return Some((time - ann.start_utc_ms) as f64 / 1000.0);
                }
                Some((time - reference_ms) as f64 / 1000.0)
            }
        };
        let active_cursor_x = if x_mode == ScopeXAxisMode::TrackDistance {
            view.hover_distance_m()
                .or_else(|| view.hover_utc_ms().and_then(&to_x))
                .or_else(|| to_x(view.timeline.setpoint_utc_ms()))
        } else {
            view.hover_utc_ms()
                .and_then(&to_x)
                .or_else(|| to_x(view.timeline.setpoint_utc_ms()))
        };
        let traces_per_channel = if is_comparison { comparison.len() } else { 1 };
        let measurement_pair = |index: usize| -> Option<(f64, f64)> {
            if !self.measurements.enabled {
                return None;
            }
            let [Some(a), Some(b)] = self.measurements.pins else {
                return None;
            };
            let (ax, bx) = (to_x(a)?, to_x(b)?);
            if ax < 0.0 || ax > max_x || bx < 0.0 || bx > max_x {
                return None;
            }
            let trace = cached.mapped_traces.get(index)?;
            let channel = self.channels.get(index / traces_per_channel)?;
            let step = self.config.style(&channel.signal_id).mode == TraceMode::Steps;
            let tf = cached.unit_transforms[trace.unit_idx];
            Some((
                tf.plot_to_phys(ui::scope_interaction::sample(&trace.mean_points, ax, step)?),
                tf.plot_to_phys(ui::scope_interaction::sample(&trace.mean_points, bx, step)?),
            ))
        };
        cached
            .mapped_traces
            .iter()
            .enumerate()
            .filter_map(|(index, trace)| {
                let channel_index = index / traces_per_channel;
                let channel = self.channels.get(channel_index)?;
                let stats = channel_stats.get(channel_index).copied().flatten();
                let style = self.config.style(&channel.signal_id);
                if style.discrete {
                    return None;
                }
                let pair = measurement_pair(index);
                let short = ui::scope_legend::short_label(channel);
                let unique_label = if self.channels.iter().any(|other| {
                    other.signal_id != channel.signal_id
                        && ui::scope_legend::short_label(other) == short
                }) {
                    channel.signal_id.clone()
                } else {
                    short.to_owned()
                };
                let label = if is_comparison {
                    format!(
                        "{unique_label} · {}",
                        crate::workspace::compact_lap_name(
                            &comparison[index % traces_per_channel].name
                        )
                    )
                } else if channel.is_derived {
                    format!("ƒ {unique_label}")
                } else {
                    unique_label
                };
                let value = if let Some((a, b)) = pair {
                    Some(format!("Δ ({:.3} {})", b - a, channel.unit))
                } else if self.measurements.enabled
                    && self.measurements.pins.iter().all(Option::is_some)
                {
                    Some("No measurement".to_owned())
                } else if !is_comparison {
                    Some(
                        stats
                            .and_then(|stats| stats.cursor)
                            .map(|value| format!("{value:.2} {}", channel.unit))
                            .unwrap_or_else(|| "No data".to_owned()),
                    )
                } else {
                    let step = style.mode == TraceMode::Steps;
                    let tf = cached.unit_transforms[trace.unit_idx];
                    active_cursor_x
                        .and_then(|cx| ui::scope_interaction::sample(&trace.mean_points, cx, step))
                        .map(|y_plot| format!("{:.2} {}", tf.plot_to_phys(y_plot), channel.unit))
                };
                Some(ui::scope_legend::Entry {
                    channel_index,
                    label,
                    signal_id: channel.signal_id.clone(),
                    value,
                    color: trace.color,
                    style: style.mode.line_style(trace.style),
                    stats: if is_comparison { None } else { stats },
                    visible: self.channel_is_visible(channel),
                    destination: None,
                    axis_label: String::new(),
                    axis_color: None,
                    measurements: pair,
                    drag: Some(ui::scope_legend::SignalDrag::new(
                        self.instance_num,
                        channel,
                        &self.config,
                    )),
                })
            })
            .collect()
    }

    pub(super) fn apply_legend_action(&mut self, action: ui::scope_legend::Action) {
        match action {
            ui::scope_legend::Action::Remove(index) => self.remove_channel(index),
            ui::scope_legend::Action::Toggle(index) => {
                self.solo_channel = None;
                self.toggle_channel_visibility(index);
            }
            ui::scope_legend::Action::Solo(index) => {
                if let Some(channel) = self.channels.get(index) {
                    let signal = &channel.signal_id;
                    self.solo_channel =
                        (self.solo_channel.as_ref() != Some(signal)).then(|| signal.clone());
                }
            }
            ui::scope_legend::Action::Inspect(index, tab) => {
                if let Some(channel) = self.channels.get(index) {
                    self.inspector = Some((channel.signal_id.clone(), tab));
                }
            }
        }
    }

    pub(super) fn enrich_legend_entries(
        &self,
        entries: Vec<ui::scope_legend::Entry>,
    ) -> Vec<ui::scope_legend::Entry> {
        let Some(cached) = self.cached_data.as_ref() else {
            return entries;
        };
        let axis_views = axes(cached, &self.config, &self.channels);
        entries
            .into_iter()
            .map(|mut entry| {
                if let Some(channel) = self.channels.get(entry.channel_index) {
                    let key = self.config.axis_key(channel);
                    if let Some(axis) = axis_views
                        .iter()
                        .find(|axis| cached.unit_groups[axis.index] == key)
                    {
                        entry.destination = Some(if axis.right {
                            Destination::Right
                        } else {
                            Destination::Left
                        });
                        entry.axis_label = axis.label.clone();
                        entry.axis_color = axis.color;
                    }
                }
                entry
            })
            .collect()
    }

    pub(super) fn render_plots(
        &mut self,
        ui: &mut egui::Ui,
        view: &workspace_view::WorkspaceDataView<'_>,
        comparison: &[daqcore::storage::Annotation],
        entries: &[ui::scope_legend::Entry],
    ) -> egui_tiles::UiResponse {
        let Some(cached) = self.cached_data.as_ref() else {
            return egui_tiles::UiResponse::None;
        };
        let visible: Vec<_> = self
            .channels
            .iter()
            .map(|ch| self.channel_is_visible(ch))
            .collect();
        let is_comparison = comparison.len() >= 2;
        let x_mode = self.x_axis_mode;
        let start_ms = view.timeline.start_utc_ms();
        let end_ms = view.timeline.end_utc_ms();
        let reference_ms = if is_comparison {
            comparison[0].start_utc_ms
        } else {
            start_ms
        };
        let max_x = cached.max_x_bound;
        let to_ms =
            |x: f64| match x_mode {
                ScopeXAxisMode::TrackDistance => cached.primary_distance_lookup.as_ref().and_then(
                    |(_, timestamps, distances)| {
                        interpolate_ms_at_distance(timestamps, distances, x)
                    },
                ),
                _ => Some(reference_ms.saturating_add((x * 1000.0).round() as i64)),
            };
        let to_x = |time: i64| match x_mode {
            ScopeXAxisMode::TrackDistance => {
                if is_comparison
                    && let Some((_, _, timestamps, distances)) = cached
                        .comparison_distance_lookups
                        .iter()
                        .find(|(s, e, ts, _)| !ts.is_empty() && time >= *s && time <= *e)
                {
                    return interpolate_distance_at_ms(timestamps, distances, time);
                }
                cached
                    .primary_distance_lookup
                    .as_ref()
                    .and_then(|(_, timestamps, distances)| {
                        interpolate_distance_at_ms(timestamps, distances, time)
                    })
            }
            _ => {
                if is_comparison
                    && let Some(ann) = comparison.iter().find(|ann| {
                        let end = ann.end_utc_ms.unwrap_or(ann.start_utc_ms + 30_000);
                        time >= ann.start_utc_ms && time <= end
                    })
                {
                    return Some((time - ann.start_utc_ms) as f64 / 1000.0);
                }
                Some((time - reference_ms) as f64 / 1000.0)
            }
        };
        let traces_per_channel = if is_comparison { comparison.len() } else { 1 };
        let lane = 0usize;
        let axis_views = axes(cached, &self.config, &self.channels);
        let slots = (
            axis_views.iter().filter(|axis| !axis.right).count(),
            axis_views.iter().filter(|axis| axis.right).count(),
        );
        let slots = if slots == (0, 0) { (1, 0) } else { slots };
        let height = ui.available_height().max(48.0);
        let mut actions = Vec::new();
        let mut move_signal = None;
        let mut external_signal = None;
        let mut scope_signal = None;
        self.plot_frames.clear();
        let legend_instance = self.instance_num;
        let focused = ui::scope_legend::hovered_channel(ui.ctx(), legend_instance);
        let plot_id = (
            "scope_plot_v3",
            self.instance_num,
            lane,
            is_comparison,
            x_mode as u8,
        );
        let (active_min, active_max) = self
            .y_bounds_override
            .unwrap_or((cached.primary_min, cached.primary_max));
        let mut next_y_override = self.y_bounds_override;
        let discrete_count = self
            .channels
            .iter()
            .filter(|ch| self.config.style(&ch.signal_id).discrete)
            .count();
        let plot_width = ui.available_width().max(1.0);
        let plot_height = (height - discrete_count as f32 * 36.0).max(48.0);
        let compact_y = plot_height < 180.0;
        let plot = egui_plot::Plot::new(plot_id)
            .custom_y_axes(hints(cached, &axis_views, slots, compact_y))
            .width(plot_width)
            .height(plot_height)
            .min_size(egui::vec2(1.0, 1.0))
            .show_axes([true, true])
            .allow_zoom(false)
            .allow_drag(false)
            .allow_scroll(false)
            .allow_boxed_zoom(false)
            .allow_double_click_reset(false)
            .x_axis_formatter(move |mark, _| match (is_comparison, x_mode) {
                (_, ScopeXAxisMode::TrackDistance) => format!("{:.0} m", mark.value),
                (true, _) | (_, ScopeXAxisMode::ElapsedTime) => {
                    format!("{:.1}s", mark.value)
                }
                _ => daqcore::time::Time::from_unix_millis(reference_ms)
                    .offset((mark.value * 1000.0).round() as i64)
                    .label(),
            });
        let is_dist_compare = is_comparison && x_mode == ScopeXAxisMode::TrackDistance;
        let (view_min_x, view_max_x) = if is_dist_compare {
            view.comparison_distance_window_m()
                .map(|(lo, hi)| {
                    let a = lo.clamp(0.0, max_x);
                    let b = hi.clamp(0.0, max_x);
                    if (b - a).abs() >= 2.0 {
                        (a.min(b), a.max(b))
                    } else {
                        (0.0, max_x)
                    }
                })
                .unwrap_or((0.0, max_x))
        } else {
            (0.0, max_x)
        };
        let window_s = ((end_ms - start_ms).max(1) as f64) / 1000.0;
        // egui_plot derives grid strokes from the UI text color. Keep the
        // grid and axis annotations subdued without dimming explicit trace colors.
        let previous_text_color = ui.visuals().override_text_color;
        let grid_color = ui.visuals().text_color().gamma_multiply(0.25);
        ui.visuals_mut().override_text_color = Some(grid_color);
        let response = plot.show(ui, |plot| {
            plot.set_plot_bounds_x(view_min_x..=view_max_x);
            plot.set_plot_bounds_y(active_min..=active_max);
            for (index, trace) in cached.mapped_traces.iter().enumerate() {
                let channel_index = index / traces_per_channel;
                let Some(channel) = self.channels.get(channel_index) else {
                    continue;
                };
                if self.config.lane(&channel.signal_id) != lane
                    || self.config.style(&channel.signal_id).discrete
                    || !visible[channel_index]
                {
                    continue;
                }
                let style = self.config.style(&channel.signal_id);
                let effective_width =
                    adaptive_trace_width(style.width, plot_width, plot_height, window_s);
                let color = trace
                    .color
                    .gamma_multiply(style.opacity * focus_opacity(focused, channel_index));
                if style.mode != TraceMode::Points {
                    let points = if style.mode == TraceMode::Steps {
                        ui::scope_settings::steps(&trace.mean_points)
                    } else {
                        trace.mean_points.clone()
                    };
                    plot.line(
                        egui_plot::Line::new(trace.name.clone(), points)
                            .color(color)
                            .width(effective_width)
                            .style(style.mode.line_style(trace.style)),
                    );
                }
                if style.points || style.mode == TraceMode::Points {
                    let points: Vec<_> = trace
                        .mean_points
                        .iter()
                        .copied()
                        .filter(|point| point[0].is_finite() && point[1].is_finite())
                        .collect();
                    plot.points(
                        egui_plot::Points::new(trace.name.clone(), points)
                            .color(color)
                            .radius(effective_width + 1.0),
                    );
                } else {
                    // Isolated finite points (surrounded by NaN gap breaks or trace bounds) cannot
                    // form a line segment and would otherwise render 0 pixels in Line/Steps mode.
                    let isolated = isolated_finite_points(&trace.mean_points);
                    if !isolated.is_empty() {
                        plot.points(
                            egui_plot::Points::new(trace.name.clone(), isolated)
                                .color(color)
                                .radius((effective_width + 1.0).max(2.5)),
                        );
                    }
                }
            }
            let theme = ui::theme::get_theme(plot.ctx());
            if let Some((sel_start_ms, sel_end_ms)) = self.measurements.selection
                && sel_end_ms > sel_start_ms
                && let (Some(raw_a), Some(raw_b)) = (to_x(sel_start_ms), to_x(sel_end_ms))
            {
                let (a, b) = (raw_a.min(raw_b).max(0.0), raw_a.max(raw_b).min(max_x));
                if b > a {
                    let bounds = plot.plot_bounds();
                    let sel_color = Color32::from_rgb(245, 158, 11);
                    plot.polygon(
                        egui_plot::Polygon::new(
                            "",
                            vec![
                                [a, bounds.min()[1]],
                                [a, bounds.max()[1]],
                                [b, bounds.max()[1]],
                                [b, bounds.min()[1]],
                            ],
                        )
                        .fill_color(Color32::from_rgba_unmultiplied(245, 158, 11, 28))
                        .stroke(egui::Stroke::new(1.2_f32, sel_color))
                        .allow_hover(false),
                    );
                }
            }
            // Horizontal engineering reference / derating limit lines (e.g. 80 kW, 60 C, 115 C, 50%)
            for ref_line in &self.config.reference_lines {
                if !ref_line.value.is_finite() {
                    continue;
                }
                let unit_idx = if ref_line.unit.trim().is_empty() {
                    0
                } else {
                    cached
                        .unit_groups
                        .iter()
                        .position(|g| {
                            g.ends_with(&format!("|{}", ref_line.unit.trim()))
                                || g.ends_with(&format!(":{}", ref_line.unit.trim()))
                        })
                        .unwrap_or(0)
                };
                if let Some(tf) = cached.unit_transforms.get(unit_idx) {
                    let y_plot = tf.phys_to_plot(ref_line.value);
                    let [r, g, b] = ref_line.color_rgb;
                    let line_color = Color32::from_rgba_unmultiplied(r, g, b, 195);
                    plot.hline(
                        egui_plot::HLine::new(ref_line.label.clone(), y_plot)
                            .color(line_color)
                            .style(egui_plot::LineStyle::dashed_loose())
                            .width(1.25_f32),
                    );
                }
            }
            let playhead_x = to_x(view.timeline.setpoint_utc_ms()).map(|x| x.clamp(0.0, max_x));
            if let Some(x) = playhead_x {
                plot.vline(
                    egui_plot::VLine::new("", x)
                        .color(theme.playhead_color())
                        .width(2.8_f32),
                );
            }
            let hover_x = if x_mode == ScopeXAxisMode::TrackDistance {
                view.hover_distance_m()
                    .or_else(|| view.hover_utc_ms().and_then(&to_x))
            } else {
                view.hover_utc_ms().and_then(&to_x)
            };
            if let Some(x) = hover_x
                && x >= 0.0
                && x <= max_x
            {
                plot.vline(
                    egui_plot::VLine::new("", x)
                        .color(theme.hover_cursor_color())
                        .style(egui_plot::LineStyle::dashed_dense()),
                );
            }
            let frame = *plot.transform().frame();
            let legend_interaction = self.show_legend
                && ui::scope_legend::bounds(plot.ctx(), frame, entries, self.show_inline_stats)
                    .is_some_and(|rect| {
                        plot.ctx().input(|input| {
                            input
                                .pointer
                                .hover_pos()
                                .is_some_and(|pos| rect.contains(pos))
                                || input
                                    .pointer
                                    .press_origin()
                                    .is_some_and(|pos| rect.contains(pos))
                        })
                    });
            let scrolling = plot
                .ctx()
                .input(|input| input.smooth_scroll_delta != egui::Vec2::ZERO);
            let scroll_id = egui::Id::new(("scope_legend_scroll_capture", self.instance_num));
            let captured = plot.ctx().data_mut(|data| {
                let captured = scrolling
                    && (legend_interaction || data.get_temp::<bool>(scroll_id).unwrap_or(false));
                data.insert_temp(scroll_id, captured);
                captured
            });
            let dragging_signal = egui::DragAndDrop::has_any_payload(plot.ctx());
            let blocked =
                egui::Popup::is_any_open(plot.ctx()) || legend_interaction || dragging_signal;
            let mut pointer_time = None;
            let mut pointer_x = None;
            let mut pointer_y = None;
            if !blocked
                && plot.response().hovered()
                && let Some(point) = plot.pointer_coordinate()
            {
                pointer_x = Some(point.x);
                pointer_y = Some(point.y);
                if let Some(time) = to_ms(point.x.clamp(0.0, max_x)) {
                    view.set_hover_utc_ms(Some(time));
                    pointer_time = Some(time);
                    if x_mode == ScopeXAxisMode::TrackDistance {
                        view.set_hover_distance_m(Some(point.x.clamp(0.0, max_x)));
                    }
                }
            }
            if !blocked && !self.measurements.enabled && plot.response().double_clicked() {
                next_y_override = None;
                plot.set_plot_bounds_y(cached.primary_min..=cached.primary_max);
                if is_dist_compare {
                    view.request_comparison_distance_window(None);
                }
            }
            if !blocked && plot.response().hovered() && !captured {
                let (scroll, zoom, shift) = plot.ctx().input(|input| {
                    (
                        input.smooth_scroll_delta,
                        input.zoom_delta(),
                        input.modifiers.shift,
                    )
                });
                let anchor = pointer_time.unwrap_or(view.timeline.setpoint_utc_ms());
                if shift && scroll.y != 0.0 {
                    let span = ((active_max - active_min) * ui::scroll_zoom_factor(scroll.y))
                        .clamp(1e-4, 1e9);
                    let y = pointer_y
                        .unwrap_or((active_min + active_max) * 0.5)
                        .clamp(active_min, active_max);
                    let fraction = (y - active_min) / (active_max - active_min).max(1e-9);
                    let lo = y - fraction * span;
                    next_y_override = Some((lo, lo + span));
                } else if is_dist_compare {
                    let zoom_factor = if (zoom - 1.0).abs() > 1e-3 {
                        Some((1.0 / f64::from(zoom)).clamp(0.25, 4.0))
                    } else if scroll.y != 0.0 {
                        Some(ui::scroll_zoom_factor(scroll.y))
                    } else {
                        None
                    };
                    let cur_span = (view_max_x - view_min_x).max(1.0);
                    if let Some(factor) = zoom_factor {
                        let new_span = (cur_span * factor).clamp(5.0, max_x.max(5.0));
                        if new_span >= max_x * 0.985 {
                            view.request_comparison_distance_window(None);
                        } else {
                            let ax = pointer_x
                                .or(playhead_x)
                                .unwrap_or(0.5 * (view_min_x + view_max_x))
                                .clamp(view_min_x, view_max_x);
                            let frac = ((ax - view_min_x) / cur_span).clamp(0.0, 1.0);
                            let lo = (ax - frac * new_span).clamp(0.0, (max_x - new_span).max(0.0));
                            let hi = (lo + new_span).min(max_x);
                            view.request_comparison_distance_window(Some((lo, hi)));
                        }
                    } else if scroll.x.abs() > 0.5 && cur_span < max_x * 0.99 {
                        let dx = -(scroll.x as f64) / frame.width().max(1.0) as f64 * cur_span;
                        let lo = (view_min_x + dx).clamp(0.0, (max_x - cur_span).max(0.0));
                        let hi = (lo + cur_span).min(max_x);
                        view.request_comparison_distance_window(Some((lo, hi)));
                    }
                } else if (zoom - 1.0).abs() > 1e-3 {
                    view.request_zoom_around_ms(anchor, (1.0 / f64::from(zoom)).clamp(0.25, 4.0));
                } else if scroll.y != 0.0 {
                    view.request_zoom_around_ms(anchor, ui::scroll_zoom_factor(scroll.y));
                }
                if !is_dist_compare && scroll.x.abs() > 0.5 {
                    view.request_pan_delta_ms(
                        (-(scroll.x as f64) / frame.width().max(1.0) as f64
                            * (end_ms - start_ms) as f64)
                            .round() as i64,
                    );
                }
            }
            ui::scope_interaction::handle(
                plot,
                view,
                &mut self.gesture,
                &mut self.measurements,
                lane,
                &to_ms,
                &to_x,
                max_x,
                is_dist_compare.then_some((view_min_x, view_max_x)),
                blocked || !plot.response().contains_pointer(),
            );
        });
        ui.visuals_mut().override_text_color = previous_text_color;
        self.plot_frames.push(*response.transform.frame());
        {
            let mut envelope_mesh = egui::Mesh::default();
            let transform = &response.transform;
            for (index, trace) in cached.mapped_traces.iter().enumerate() {
                let channel_index = index / traces_per_channel;
                let Some(channel) = self.channels.get(channel_index) else {
                    continue;
                };
                if self.config.lane(&channel.signal_id) != lane || !visible[channel_index] {
                    continue;
                }
                let style = self.config.style(&channel.signal_id);
                if style.discrete
                    || !style.envelope
                    || style.mode == TraceMode::Points
                    || trace.envelope_bands.is_empty()
                {
                    continue;
                }
                let fill_color = trace
                    .color
                    .gamma_multiply(style.opacity * 0.22 * focus_opacity(focused, channel_index));
                for quad in &trace.envelope_bands {
                    let base = envelope_mesh.vertices.len() as u32;
                    for pt in quad {
                        let pos =
                            transform.position_from_point(&egui_plot::PlotPoint::new(pt[0], pt[1]));
                        envelope_mesh.vertices.push(egui::epaint::Vertex {
                            pos,
                            uv: egui::epaint::WHITE_UV,
                            color: fill_color,
                        });
                    }
                    envelope_mesh.indices.extend_from_slice(&[
                        base,
                        base + 1,
                        base + 2,
                        base,
                        base + 2,
                        base + 3,
                    ]);
                }
            }
            if !envelope_mesh.is_empty() {
                ui.painter_at(*transform.frame())
                    .add(egui::Shape::mesh(envelope_mesh));
            }
        }
        if let Some((sel_start_ms, sel_end_ms)) = self.measurements.selection
            && sel_end_ms > sel_start_ms
        {
            Self::draw_selection_stats_overlay(
                (&self.channels, &self.config, &visible),
                ui,
                *response.transform.frame(),
                cached,
                lane,
                traces_per_channel,
                sel_start_ms,
                sel_end_ms,
                &to_x,
            );
        }
        let frame = *response.transform.frame();
        if is_dist_compare {
            let mut variance_mesh = egui::Mesh::default();
            let transform = &response.transform;
            for (index, trace) in cached.mapped_traces.iter().enumerate() {
                let channel_index = index / traces_per_channel;
                let lap_idx = index % traces_per_channel;
                if lap_idx != 1 {
                    continue;
                }
                let Some(channel) = self.channels.get(channel_index) else {
                    continue;
                };
                if channel.signal_id.trim() != LAP_TIME_DELTA_SIGNAL
                    || self.config.lane(&channel.signal_id) != lane
                    || !visible[channel_index]
                    || trace.mean_points.len() < 2
                {
                    continue;
                }
                let tf = cached.unit_transforms[trace.unit_idx];
                let y_zero_plot = tf.phys_to_plot(0.0);
                for win in trace.mean_points.windows(2) {
                    let [x0, y0] = win[0];
                    let [x1, y1] = win[1];
                    if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
                        continue;
                    }
                    if x1 < view_min_x || x0 > view_max_x {
                        continue;
                    }
                    let mid_phys = 0.5 * (tf.plot_to_phys(y0) + tf.plot_to_phys(y1));
                    let fill_col = if mid_phys >= 0.0 {
                        Color32::from_rgba_unmultiplied(239, 68, 68, 42)
                    } else {
                        Color32::from_rgba_unmultiplied(34, 197, 94, 42)
                    };
                    let p0 = transform.position_from_point(&egui_plot::PlotPoint::new(x0, y0));
                    let p1 = transform.position_from_point(&egui_plot::PlotPoint::new(x1, y1));
                    let z1 =
                        transform.position_from_point(&egui_plot::PlotPoint::new(x1, y_zero_plot));
                    let z0 =
                        transform.position_from_point(&egui_plot::PlotPoint::new(x0, y_zero_plot));
                    let base = variance_mesh.vertices.len() as u32;
                    for pos in [p0, p1, z1, z0] {
                        variance_mesh.vertices.push(egui::epaint::Vertex {
                            pos,
                            uv: egui::epaint::WHITE_UV,
                            color: fill_col,
                        });
                    }
                    variance_mesh.indices.extend_from_slice(&[
                        base,
                        base + 1,
                        base + 2,
                        base,
                        base + 2,
                        base + 3,
                    ]);
                }
            }
            if !variance_mesh.is_empty() {
                ui.painter_at(frame).add(egui::Shape::mesh(variance_mesh));
            }
        }
        {
            let painter = ui.painter_at(frame);
            let theme = ui::theme::get_theme(ui.ctx());
            let playhead_x = to_x(view.timeline.setpoint_utc_ms())
                .map(|x| x.clamp(0.0, max_x))
                .filter(|&x| x >= view_min_x && x <= view_max_x);
            let hover_x = if x_mode == ScopeXAxisMode::TrackDistance {
                view.hover_distance_m()
                    .or_else(|| view.hover_utc_ms().and_then(&to_x))
            } else {
                view.hover_utc_ms().and_then(&to_x)
            }
            .filter(|&x| x >= view_min_x && x <= view_max_x);

            // Draw trace intersection markers at playhead and hover cursor so points are easy to match
            for (cursor_x, ring_color, radius) in [
                (hover_x, theme.hover_cursor_color(), 3.6_f32),
                (playhead_x, theme.playhead_color(), 4.2_f32),
            ] {
                let Some(cx) = cursor_x else {
                    continue;
                };
                for (index, trace) in cached.mapped_traces.iter().enumerate() {
                    let channel_index = index / traces_per_channel;
                    let Some(channel) = self.channels.get(channel_index) else {
                        continue;
                    };
                    if self.config.lane(&channel.signal_id) != lane
                        || self.config.style(&channel.signal_id).discrete
                        || !visible[channel_index]
                    {
                        continue;
                    }
                    let step = self.config.style(&channel.signal_id).mode == TraceMode::Steps;
                    if let Some(y_plot) =
                        ui::scope_interaction::sample(&trace.mean_points, cx, step)
                    {
                        let pos = response
                            .transform
                            .position_from_point(&egui_plot::PlotPoint::new(cx, y_plot));
                        if frame.expand(2.0).contains(pos) {
                            painter.circle_filled(pos, radius, trace.color);
                            painter.circle_stroke(
                                pos,
                                radius + 0.6,
                                egui::Stroke::new(1.5_f32, ring_color),
                            );
                        }
                    }
                }
            }

            // Draw top playhead triangle handle (and edge line safeguard when playhead sits at x=0 or x=max_x)
            if let Some(px_val) = playhead_x {
                let screen_x = response
                    .transform
                    .position_from_point(&egui_plot::PlotPoint::new(px_val, 0.0))
                    .x
                    .clamp(frame.left() + 1.5, frame.right() - 1.5);
                if screen_x <= frame.left() + 4.0 || screen_x >= frame.right() - 4.0 {
                    painter.line_segment(
                        [
                            egui::pos2(screen_x, frame.top()),
                            egui::pos2(screen_x, frame.bottom()),
                        ],
                        egui::Stroke::new(2.6_f32, theme.playhead_color()),
                    );
                }
                let tri = vec![
                    egui::pos2(screen_x - 5.5, frame.top()),
                    egui::pos2(screen_x + 5.5, frame.top()),
                    egui::pos2(screen_x, frame.top() + 7.5),
                ];
                painter.add(egui::Shape::convex_polygon(
                    tri,
                    theme.playhead_color(),
                    egui::Stroke::new(1.0_f32, Color32::from_black_alpha(170)),
                ));
            }
        }
        if !self.config.reference_lines.is_empty() {
            let painter = ui.painter_at(frame);
            let font = egui::FontId::monospace(9.5);
            for ref_line in &self.config.reference_lines {
                if !ref_line.value.is_finite() || ref_line.label.trim().is_empty() {
                    continue;
                }
                let unit_idx = if ref_line.unit.trim().is_empty() {
                    0
                } else {
                    cached
                        .unit_groups
                        .iter()
                        .position(|g| {
                            g.ends_with(&format!("|{}", ref_line.unit.trim()))
                                || g.ends_with(&format!(":{}", ref_line.unit.trim()))
                        })
                        .unwrap_or(0)
                };
                if let Some(tf) = cached.unit_transforms.get(unit_idx) {
                    let y_plot = tf.phys_to_plot(ref_line.value);
                    let screen_pos = response
                        .transform
                        .position_from_point(&egui_plot::PlotPoint::new(0.0, y_plot));
                    if screen_pos.y >= frame.top() + 8.0 && screen_pos.y <= frame.bottom() - 8.0 {
                        let [r, g, b] = ref_line.color_rgb;
                        let color = Color32::from_rgb(r, g, b);
                        painter.text(
                            egui::pos2(frame.right() - 6.0, screen_pos.y - 2.0),
                            egui::Align2::RIGHT_BOTTOM,
                            &ref_line.label,
                            font.clone(),
                            color,
                        );
                    }
                }
            }
        }
        let has_lap_delta = self
            .channels
            .iter()
            .any(|c| is_lap_delta_signal(&c.signal_id));
        if has_lap_delta && (!is_comparison || x_mode != ScopeXAxisMode::TrackDistance) {
            let hint = if !is_comparison {
                "Check 2+ individual laps in Lap Summary above (or click 'Compare Best 2') to view Time & Energy Delta"
            } else {
                "Switch X-axis to Dist (m) in the ... menu to display lap delta vs track distance"
            };
            let painter = ui.painter_at(frame);
            painter.text(
                egui::pos2(frame.center().x, frame.top() + 14.0),
                egui::Align2::CENTER_TOP,
                hint,
                egui::FontId::proportional(11.0),
                ui.visuals().weak_text_color(),
            );
        }
        let discrete_rect = ui::scope::channel_selector::state_strips(
            ui,
            view,
            &self.channels,
            &self.config,
            lane,
            self.instance_num,
            frame,
            &to_x,
            &to_ms,
            max_x,
            is_comparison,
        );
        let plot_rect = response.response.rect;
        let left_drop =
            egui::Rect::from_min_max(plot_rect.min, egui::pos2(frame.center().x, frame.bottom()));
        let right_drop = egui::Rect::from_min_max(
            egui::pos2(frame.center().x, plot_rect.top()),
            egui::pos2(plot_rect.right(), frame.bottom()),
        );
        let bottom_drop = egui::Rect::from_min_max(
            egui::pos2(frame.left(), frame.bottom() - 24.0),
            discrete_rect.right_bottom(),
        );
        let zones = [
            (left_drop, Destination::Left),
            (right_drop, Destination::Right),
            (bottom_drop, Destination::Discrete),
        ];
        let destination = ui.input(|input| input.pointer.hover_pos()).and_then(|pos| {
            zones
                .iter()
                .rev()
                .find(|(rect, _)| rect.contains(pos) && ui.rect_contains_pointer(*rect))
                .map(|(_, dest)| *dest)
        });
        let browser_payload =
            egui::DragAndDrop::payload::<ui::signal_browser::DraggedSignal>(ui.ctx());
        let legend_payload = egui::DragAndDrop::payload::<ui::scope_legend::SignalDrag>(ui.ctx());
        if browser_payload.is_some() || legend_payload.is_some() {
            for (rect, dest) in zones {
                let active = destination == Some(dest);
                ui.painter().rect_filled(
                    rect,
                    2.0,
                    Color32::LIGHT_BLUE.gamma_multiply(if active { 0.18 } else { 0.06 }),
                );
                let label = match dest {
                    Destination::Left => "Left axis",
                    Destination::Right => "Right axis",
                    Destination::Discrete => "Discrete",
                };
                ui.painter().text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    label,
                    egui::FontId::proportional(12.0),
                    Color32::LIGHT_BLUE,
                );
            }
            if let Some(destination) = destination
                && ui.input(|input| input.pointer.any_released())
            {
                if let Some(payload) = browser_payload {
                    external_signal = Some(((*payload).clone(), lane, destination));
                    egui::DragAndDrop::take_payload::<ui::signal_browser::DraggedSignal>(ui.ctx());
                } else if let Some(payload) = legend_payload {
                    scope_signal = Some(((*payload).clone(), lane, destination));
                    egui::DragAndDrop::take_payload::<ui::scope_legend::SignalDrag>(ui.ctx());
                }
            }
        }
        self.y_bounds_override = next_y_override;
        if self.show_legend
            && let Some(rect) = ui::scope_legend::bounds(
                ui.ctx(),
                *response.transform.frame(),
                entries,
                self.show_inline_stats,
            )
            && let Some(action) =
                ui::scope_legend::show(ui, rect, legend_instance, entries, self.show_inline_stats)
        {
            actions.push(action);
        }
        if let Some((payload, lane, destination)) = external_signal {
            let signal = payload.signal_id();
            self.apply_dragged_signal(payload);
            move_signal = Some((signal, lane, destination));
        }
        if let Some((signal, lane, destination)) = move_signal {
            if let Some(channel) = self
                .channels
                .iter()
                .find(|channel| channel.signal_id == signal)
            {
                self.config.assign(channel, lane, destination);
            }
            self.cached_data = None;
        }
        if let Some((payload, lane, destination)) = scope_signal {
            self.accept_scope_signal(ui.ctx(), payload, lane, destination);
        }
        for action in actions {
            self.apply_legend_action(action);
        }
        self.show_inspector(ui.ctx());
        egui_tiles::UiResponse::None
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_selection_stats_overlay(
        (channels, config, visible): (&[ScopeChannel], &ui::scope_settings::ScopeConfig, &[bool]),
        ui: &mut egui::Ui,
        frame: egui::Rect,
        cached: &CachedScopeData,
        lane: usize,
        traces_per_channel: usize,
        sel_start_ms: i64,
        sel_end_ms: i64,
        to_x: &impl Fn(i64) -> Option<f64>,
    ) {
        let mut rows: Vec<(String, Color32, String, SectionStats)> = Vec::new();
        let (x0, x1) = match (to_x(sel_start_ms), to_x(sel_end_ms)) {
            (Some(a), Some(b)) => (a.min(b), a.max(b)),
            _ => (0.0, 0.0),
        };

        for (ch_idx, channel) in channels.iter().enumerate() {
            if config.lane(&channel.signal_id) != lane || !visible[ch_idx] {
                continue;
            }
            let stats = cached
                .channel_cursor_lookups
                .get(ch_idx)
                .and_then(|lookup| lookup.section_stats(sel_start_ms, sel_end_ms))
                .or_else(|| {
                    let trace = cached.mapped_traces.get(ch_idx * traces_per_channel)?;
                    let step = config.style(&channel.signal_id).mode == TraceMode::Steps;
                    let tf = cached.unit_transforms[trace.unit_idx];
                    let v0 = tf.plot_to_phys(ui::scope_interaction::sample(
                        &trace.mean_points,
                        x0,
                        step,
                    )?);
                    let v1 = tf.plot_to_phys(ui::scope_interaction::sample(
                        &trace.mean_points,
                        x1,
                        step,
                    )?);
                    compute_section_stats(&[sel_start_ms, sel_end_ms], &[v0, v1])
                });
            if let Some(st) = stats {
                rows.push((
                    ui::scope_legend::short_label(channel).to_owned(),
                    channel.color,
                    channel.unit.clone(),
                    st,
                ));
            }
        }

        if rows.is_empty() {
            return;
        }

        let theme = ui::theme::get_theme(ui.ctx());
        let dt_s = (sel_end_ms - sel_start_ms) as f64 / 1000.0;
        let font = egui::FontId::monospace(10.5);
        let painter = ui.painter_at(frame);

        let header_text = format!("Selection Δt = {dt_s:.3} s  (Esc to clear)");
        let header_galley =
            painter.layout_no_wrap(header_text, font.clone(), ui.visuals().strong_text_color());
        let mut max_w = header_galley.size().x;
        let row_h = 15.0_f32;
        let mut formatted_rows: Vec<(Color32, std::sync::Arc<egui::Galley>)> =
            Vec::with_capacity(rows.len());

        for (label, color, unit, st) in rows {
            let unit_suffix = if unit.is_empty() {
                String::new()
            } else {
                format!(" {unit}")
            };
            let line = format!(
                "{label}: min {:.2} | max {:.2} | avg {:.2} | rms {:.2} | std {:.2} | sum {:.2} | Δ {:+.2}{unit_suffix}",
                st.min, st.max, st.avg, st.rms, st.std_dev, st.sum, st.delta
            );
            let galley = painter.layout_no_wrap(line, font.clone(), color);
            max_w = max_w.max(galley.size().x);
            formatted_rows.push((color, galley));
        }

        let pad = egui::vec2(8.0, 6.0);
        let box_w = (max_w + pad.x * 2.0).min((frame.width() - 16.0).max(80.0));
        let box_h = (formatted_rows.len() as f32 + 1.0) * row_h + pad.y * 2.0;
        let box_rect = egui::Rect::from_min_size(
            egui::pos2(frame.left() + 8.0, frame.top() + 8.0),
            egui::vec2(box_w, box_h),
        );

        let bg = theme.panel_color().gamma_multiply(0.92);
        painter.rect(
            box_rect,
            4.0,
            bg,
            egui::Stroke::new(1.0_f32, Color32::from_rgb(245, 158, 11)),
            egui::StrokeKind::Inside,
        );

        let clipped = ui.painter_at(box_rect.shrink2(egui::vec2(4.0, 2.0)).intersect(frame));
        let mut y = box_rect.top() + pad.y;
        clipped.galley(
            egui::pos2(box_rect.left() + pad.x, y),
            header_galley,
            ui.visuals().strong_text_color(),
        );
        y += row_h;

        for (color, galley) in formatted_rows {
            clipped.galley(egui::pos2(box_rect.left() + pad.x, y), galley, color);
            y += row_h;
        }
    }

    fn show_inspector(&mut self, ctx: &egui::Context) {
        let Some((signal, mut tab)) = self.inspector.clone() else {
            return;
        };
        let Some(index) = self
            .channels
            .iter()
            .position(|channel| channel.signal_id == signal)
        else {
            self.inspector = None;
            return;
        };
        let key = self.config.axis_key(&self.channels[index]);
        let auto_range = self
            .cached_data
            .as_ref()
            .and_then(|cached| {
                let index = cached.unit_groups.iter().position(|group| group == &key)?;
                let tf = cached.unit_transforms[index];
                Some((
                    tf.plot_to_phys(cached.primary_min),
                    tf.plot_to_phys(cached.primary_max),
                ))
            })
            .unwrap_or((-1.0, 1.0));
        let mut open = true;
        let (update, axis) = ui::scope_settings::inspector(
            ctx,
            self.instance_num,
            index,
            &self.channels,
            &self.config,
            &mut tab,
            &mut open,
            auto_range,
        );
        self.inspector = open.then_some((signal, tab));
        if let Some(update) = update
            && let Some(channel) = self.channels.get_mut(update.index)
        {
            channel.color = Color32::from_rgb(update.color[0], update.color[1], update.color[2]);
            self.config
                .channels
                .insert(channel.signal_id.clone(), update.style);
            self.config.sanitize();
            self.cached_data = None;
        }
        if let Some((key, axis)) = axis {
            self.config.axes.insert(key, axis);
            self.y_bounds_override = None;
            self.cached_data = None;
        }
    }
}

/// Extract finite `[x, y]` points that have no adjacent finite neighbor (preceded by start/`NaN`
/// AND followed by end/`NaN`). In `TraceMode::Line` / `TraceMode::Steps`, `egui_plot::Line`
/// draws zero pixels for single-point runs, so rendering these as markers ensures real logged
/// samples never silently disappear across dropouts.
fn isolated_finite_points(points: &[[f64; 2]]) -> Vec<[f64; 2]> {
    let is_finite = |pt: &[f64; 2]| pt[0].is_finite() && pt[1].is_finite();
    let mut isolated = Vec::new();
    for (idx, pt) in points.iter().enumerate() {
        if !is_finite(pt) {
            continue;
        }
        let prev_finite = idx > 0 && is_finite(&points[idx - 1]);
        let next_finite = idx + 1 < points.len() && is_finite(&points[idx + 1]);
        if !prev_finite && !next_finite {
            isolated.push(*pt);
        }
    }
    isolated
}

#[cfg(test)]
mod tests {
    use super::isolated_finite_points;

    #[test]
    fn isolated_finite_points_detects_singletons_and_skips_connected_segments() {
        assert!(isolated_finite_points(&[]).is_empty());

        // Single finite sample in the whole window
        assert_eq!(isolated_finite_points(&[[1.5, 42.0]]), vec![[1.5, 42.0]]);

        // Connected two-point segment -> no isolated points
        assert!(isolated_finite_points(&[[0.0, 10.0], [1.0, 11.0]]).is_empty());

        // Mixed: isolated at start, connected middle segment, isolated between NaNs, isolated at end
        let pts = [
            [0.0, 50.0],
            [2.0, f64::NAN],
            [4.0, 51.0],
            [4.5, 51.5],
            [7.0, f64::NAN],
            [9.0, 52.0],
            [11.0, f64::NAN],
            [13.0, 53.0],
        ];
        assert_eq!(
            isolated_finite_points(&pts),
            vec![[0.0, 50.0], [9.0, 52.0], [13.0, 53.0]]
        );
    }
}
