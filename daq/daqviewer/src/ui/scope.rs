use crate::{ui, workspace_view};

#[path = "scope_plot.rs"]
mod plot;

#[path = "scope_channels.rs"]
mod channel_selector;
#[cfg(test)]
#[path = "scope_workflows.rs"]
mod workflows;

pub const CHANNEL_PALETTE: [eframe::egui::Color32; 8] = [
    eframe::egui::Color32::from_rgb(80, 190, 255), // Sky Blue
    eframe::egui::Color32::from_rgb(255, 160, 60), // Amber Orange
    eframe::egui::Color32::from_rgb(100, 230, 140), // Mint Green
    eframe::egui::Color32::from_rgb(235, 110, 245), // Orchid Purple
    eframe::egui::Color32::from_rgb(255, 95, 105), // Coral Red
    eframe::egui::Color32::from_rgb(70, 225, 220), // Teal Cyan
    eframe::egui::Color32::from_rgb(250, 220, 80), // Warm Yellow
    eframe::egui::Color32::from_rgb(165, 140, 255), // Periwinkle
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeXAxisMode {
    #[default]
    #[serde(alias = "utc", alias = "time")]
    UtcTime,
    #[serde(alias = "elapsed")]
    ElapsedTime,
    #[serde(alias = "distance")]
    TrackDistance,
}

impl ScopeXAxisMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::UtcTime => "UTC Time",
            Self::ElapsedTime => "Elapsed (s)",
            Self::TrackDistance => "Distance (m)",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScopeChannel {
    pub signal_id: String,
    pub label: String,
    pub unit: String,
    pub color: eframe::egui::Color32,
    pub key: Option<daqcore::superdbc::message::MessageKey>,
    pub is_derived: bool,
}

impl ScopeChannel {
    fn title_label(&self) -> &str {
        let _ = self.key;
        &self.signal_id
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ChannelStats {
    pub min: f64,
    pub max: f64,
    pub mean: f64,
    pub cursor: Option<f64>,
}

#[derive(Debug, Clone, Copy)]
pub struct SectionStats {
    pub min: f64,
    pub max: f64,
    pub avg: f64,
    pub rms: f64,
    pub std_dev: f64,
    pub sum: f64,
    pub delta: f64,
    pub integral: f64,
    pub count: usize,
}

pub const LAP_TIME_DELTA_SIGNAL: &str = "lap.time_delta_s";
pub const LAP_VEL_DELTA_SIGNAL: &str = "lap.vel_delta_mps";
pub const LAP_ENERGY_DELTA_SIGNAL: &str = "lap.energy_delta_wh";

pub fn is_lap_delta_signal(signal_id: &str) -> bool {
    matches!(
        signal_id.trim(),
        LAP_TIME_DELTA_SIGNAL | LAP_VEL_DELTA_SIGNAL | LAP_ENERGY_DELTA_SIGNAL
    )
}

pub fn lap_delta_unit(signal_id: &str) -> Option<&'static str> {
    match signal_id.trim() {
        "lap.time_delta_s" => Some("s"),
        "lap.vel_delta_mps" => Some("m/s"),
        "lap.energy_delta_wh" => Some("Wh"),
        _ => None,
    }
}

pub(super) fn compute_section_stats(timestamps_ms: &[i64], values: &[f64]) -> Option<SectionStats> {
    let n = timestamps_ms.len().min(values.len());
    let mut min_v = f64::INFINITY;
    let mut max_v = f64::NEG_INFINITY;
    let mut sum_v = 0.0;
    let mut sum_sq = 0.0;
    let mut count = 0usize;
    let mut first_v = None;
    let mut last_v = 0.0;
    let mut prev_pt: Option<(i64, f64)> = None;
    let mut integral = 0.0;

    for i in 0..n {
        let v = values[i];
        let t = timestamps_ms[i];
        if v.is_finite() {
            min_v = min_v.min(v);
            max_v = max_v.max(v);
            sum_v += v;
            sum_sq += v * v;
            count += 1;
            if first_v.is_none() {
                first_v = Some(v);
            }
            last_v = v;
            if let Some((pt_t, pt_v)) = prev_pt
                && t > pt_t
            {
                let dt_s = (t - pt_t) as f64 / 1000.0;
                integral += 0.5 * (pt_v + v) * dt_s;
            }
            prev_pt = Some((t, v));
        }
    }

    let first = first_v?;
    let avg = sum_v / (count as f64);
    let rms = (sum_sq / (count as f64)).max(0.0).sqrt();
    let var = ((sum_sq / (count as f64)) - avg * avg).max(0.0);
    let std_dev = var.sqrt();
    Some(SectionStats {
        min: min_v,
        max: max_v,
        avg,
        rms,
        std_dev,
        sum: sum_v,
        delta: last_v - first,
        integral,
        count,
    })
}

/// Affine mapping between a secondary unit group's physical Y values and the primary Y-axis plot space.
#[derive(Debug, Clone, Copy)]
pub struct UnitAxisTransform {
    pub scale: f64,
    pub offset: f64,
}

impl UnitAxisTransform {
    pub const IDENTITY: Self = Self {
        scale: 1.0,
        offset: 0.0,
    };

    pub fn from_ranges(primary_min: f64, primary_max: f64, sec_min: f64, sec_max: f64) -> Self {
        let p_span = (primary_max - primary_min).abs();
        let s_span = (sec_max - sec_min).abs();
        if p_span < 1e-9 || s_span < 1e-9 || !p_span.is_finite() || !s_span.is_finite() {
            return Self::IDENTITY;
        }
        let scale = p_span / s_span;
        let offset = primary_min - sec_min * scale;
        Self { scale, offset }
    }

    #[inline]
    pub fn phys_to_plot(self, y_phys: f64) -> f64 {
        if !y_phys.is_finite() {
            return f64::NAN;
        }
        self.offset + self.scale * y_phys
    }

    #[inline]
    pub fn plot_to_phys(self, y_plot: f64) -> f64 {
        if self.scale.abs() < 1e-12 {
            y_plot
        } else {
            (y_plot - self.offset) / self.scale
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ScopePickerTarget {
    Channels(usize, ui::scope_settings::Destination),
    SpeedSignal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ScopeCacheKey {
    start_ms: i64,
    end_ms: i64,
    pixels: usize,
    resolution: daqcore::router::Resolution,
    x_axis_mode: ScopeXAxisMode,
    speed_signal_id: String,
    comparison_ids: Vec<String>,
    channel_specs: Vec<(String, String, String, eframe::egui::Color32)>,
    data_revision: u64,
    configuration: String,
}

enum ChannelCursorLookup {
    Series(daqcore::router::SignalSeries),
    Distance(Vec<i64>, Vec<f64>),
    Fallback,
}

impl ChannelCursorLookup {
    fn value_at(&self, target_ms: i64) -> Option<f64> {
        match self {
            Self::Series(series) => series.latest_at_or_before(target_ms).map(|(_, v)| v),
            Self::Distance(ts, vals) => {
                if ts.is_empty() || vals.is_empty() {
                    return None;
                }
                let pos = ts.partition_point(|&t| t <= target_ms);
                if pos == 0 {
                    return None;
                }
                let idx = (pos - 1).min(vals.len() - 1);
                let v = vals[idx];
                v.is_finite().then_some(v)
            }
            Self::Fallback => None,
        }
    }

    pub(super) fn section_stats(&self, start_ms: i64, end_ms: i64) -> Option<SectionStats> {
        let (lo_ms, hi_ms) = (start_ms.min(end_ms), start_ms.max(end_ms));
        match self {
            Self::Series(series) => {
                let sliced = series.slice_range(lo_ms..=hi_ms);
                let (ts, vals) = daqcore::analysis::series_to_timestamp_values(&sliced);
                compute_section_stats(&ts, &vals)
            }
            Self::Distance(ts, vals) => {
                if ts.is_empty() || vals.is_empty() {
                    return None;
                }
                let lo = ts.partition_point(|&t| t < lo_ms).min(ts.len());
                let hi = ts.partition_point(|&t| t <= hi_ms).min(vals.len()).max(lo);
                compute_section_stats(&ts[lo..hi], &vals[lo..hi])
            }
            Self::Fallback => None,
        }
    }
}

struct CachedScopeData {
    key: ScopeCacheKey,
    unit_groups: Vec<String>,
    unit_transforms: Vec<UnitAxisTransform>,
    primary_min: f64,
    primary_max: f64,
    max_x_bound: f64,
    primary_distance_lookup: Option<(i64, Vec<i64>, Vec<f64>)>,
    comparison_distance_lookups: Vec<(i64, i64, Vec<i64>, Vec<f64>)>,
    channel_minmax_mean: Vec<Option<(f64, f64, f64)>>,
    channel_cursor_lookups: Vec<ChannelCursorLookup>,
    mapped_traces: Vec<PreparedTrace>,
}

pub struct Scope {
    pub title: String,
    instance_num: usize,
    custom_title: bool,
    channels: Vec<ScopeChannel>,
    picker_target: Option<ScopePickerTarget>,
    search_query: String,
    pub x_axis_mode: ScopeXAxisMode,
    pub speed_signal_id: String,
    pub show_inline_stats: bool,
    pub show_legend: bool,
    pub config: ui::scope_settings::ScopeConfig,
    inspector: Option<(String, ui::scope_settings::InspectorTab)>,
    gesture: Option<ui::scope_interaction::Gesture>,
    measurements: ui::scope_interaction::Measurements,
    plot_frames: Vec<eframe::egui::Rect>,
    hidden_channels: std::collections::HashSet<String>,
    solo_channel: Option<String>,
    y_bounds_override: Option<(f64, f64)>,
    cached_data: Option<CachedScopeData>,
}

impl Scope {
    pub fn new(
        instance_num: usize,
        key: daqcore::superdbc::message::MessageKey,
        msg_name: String,
        signal_name: String,
    ) -> Self {
        let signal_id = daqcore::storage::format_signal_id(&msg_name, &signal_name);
        let channel = ScopeChannel {
            signal_id: signal_id.clone(),
            label: signal_id.clone(),
            unit: String::new(),
            color: CHANNEL_PALETTE[0],
            key: Some(key),
            is_derived: false,
        };
        Self {
            title: format!("YT Plot: {signal_id}"),
            instance_num,
            custom_title: false,
            channels: vec![channel],
            picker_target: None,
            search_query: String::new(),
            x_axis_mode: ScopeXAxisMode::UtcTime,
            speed_signal_id: "gps_speed_heading.gps_speed".to_owned(),
            show_inline_stats: false,
            show_legend: false,
            hidden_channels: std::collections::HashSet::new(),
            solo_channel: None,
            config: ui::scope_settings::ScopeConfig::default(),
            inspector: None,
            gesture: None,
            measurements: ui::scope_interaction::Measurements::default(),
            plot_frames: Vec::new(),
            y_bounds_override: None,
            cached_data: None,
        }
    }

    pub fn new_empty(instance_num: usize) -> Self {
        Self {
            title: format!("YT Plot #{instance_num}"),
            instance_num,
            custom_title: false,
            channels: Vec::new(),
            picker_target: None,
            search_query: String::new(),
            x_axis_mode: ScopeXAxisMode::UtcTime,
            speed_signal_id: "gps_speed_heading.gps_speed".to_owned(),
            show_inline_stats: false,
            show_legend: false,
            hidden_channels: std::collections::HashSet::new(),
            solo_channel: None,
            config: ui::scope_settings::ScopeConfig::default(),
            inspector: None,
            gesture: None,
            measurements: ui::scope_interaction::Measurements::default(),
            plot_frames: Vec::new(),
            y_bounds_override: None,
            cached_data: None,
        }
    }

    pub fn new_channel(
        instance_num: usize,
        signal_id: String,
        label: String,
        unit: String,
    ) -> Self {
        let is_derived = !signal_id.contains('.');
        let channel = ScopeChannel {
            signal_id: signal_id.clone(),
            label,
            unit,
            color: CHANNEL_PALETTE[0],
            key: None,
            is_derived,
        };
        Self {
            title: format!("YT Plot: {signal_id}"),
            instance_num,
            custom_title: false,
            channels: vec![channel],
            picker_target: None,
            search_query: String::new(),
            x_axis_mode: ScopeXAxisMode::UtcTime,
            speed_signal_id: "gps_speed_heading.gps_speed".to_owned(),
            show_inline_stats: false,
            show_legend: false,
            hidden_channels: std::collections::HashSet::new(),
            solo_channel: None,
            config: ui::scope_settings::ScopeConfig::default(),
            inspector: None,
            gesture: None,
            measurements: ui::scope_interaction::Measurements::default(),
            plot_frames: Vec::new(),
            y_bounds_override: None,
            cached_data: None,
        }
    }

    pub fn new_multi(
        instance_num: usize,
        title: impl Into<String>,
        signals: Vec<(String, String, String)>,
    ) -> Self {
        let mut channels = Vec::with_capacity(signals.len());
        for (idx, (signal_id, label, unit)) in signals.into_iter().enumerate() {
            channels.push(ScopeChannel {
                signal_id,
                label,
                unit,
                color: CHANNEL_PALETTE[idx % CHANNEL_PALETTE.len()],
                key: None,
                is_derived: false,
            });
        }
        Self {
            title: title.into(),
            instance_num,
            custom_title: true,
            channels,
            picker_target: None,
            search_query: String::new(),
            x_axis_mode: ScopeXAxisMode::UtcTime,
            speed_signal_id: "gps_speed_heading.gps_speed".to_owned(),
            show_inline_stats: false,
            show_legend: false,
            hidden_channels: std::collections::HashSet::new(),
            solo_channel: None,
            config: ui::scope_settings::ScopeConfig::default(),
            inspector: None,
            gesture: None,
            measurements: ui::scope_interaction::Measurements::default(),
            plot_frames: Vec::new(),
            y_bounds_override: None,
            cached_data: None,
        }
    }

    pub fn new_configured(
        instance_num: usize,
        title: String,
        custom_title: bool,
        channels: Vec<ScopeChannel>,
        x_axis_mode: ScopeXAxisMode,
        speed_signal_id: String,
        y_bounds_override: Option<(f64, f64)>,
    ) -> Self {
        let mut s = Self {
            title,
            instance_num,
            custom_title,
            channels,
            picker_target: None,
            search_query: String::new(),
            x_axis_mode,
            speed_signal_id,
            show_inline_stats: false,
            show_legend: false,
            hidden_channels: std::collections::HashSet::new(),
            solo_channel: None,
            config: ui::scope_settings::ScopeConfig::default(),
            inspector: None,
            gesture: None,
            measurements: ui::scope_interaction::Measurements::default(),
            plot_frames: Vec::new(),
            y_bounds_override,
            cached_data: None,
        };
        if !custom_title {
            s.refresh_title();
        }
        s
    }

    pub fn channels(&self) -> &[ScopeChannel] {
        &self.channels
    }

    pub fn is_custom_title(&self) -> bool {
        self.custom_title
    }

    pub fn set_title(&mut self, new_title: String) {
        self.title = new_title;
        self.custom_title = !self.title.trim().is_empty();
    }

    pub fn reset_auto_title(&mut self) {
        self.custom_title = false;
        self.refresh_title();
    }

    pub fn y_bounds_override(&self) -> Option<(f64, f64)> {
        self.y_bounds_override
    }

    pub(crate) fn hidden_channels(&self) -> &std::collections::HashSet<String> {
        &self.hidden_channels
    }

    pub(crate) fn set_hidden_channels(&mut self, hidden: std::collections::HashSet<String>) {
        self.hidden_channels = hidden;
    }

    pub(crate) fn has_pending_signal_moves(ctx: &eframe::egui::Context) -> bool {
        channel_selector::has_pending_signal_moves(ctx)
    }

    pub fn add_channel(
        &mut self,
        signal_id: String,
        label: String,
        unit: String,
        key: Option<daqcore::superdbc::message::MessageKey>,
        is_derived: bool,
    ) {
        if self.channels.iter().any(|c| c.signal_id == signal_id) {
            self.picker_target = None;
            return;
        }
        let color = CHANNEL_PALETTE
            .iter()
            .copied()
            .find(|color| !self.channels.iter().any(|channel| channel.color == *color))
            .unwrap_or(CHANNEL_PALETTE[self.channels.len() % CHANNEL_PALETTE.len()]);
        self.channels.push(ScopeChannel {
            signal_id,
            label,
            unit,
            color,
            key,
            is_derived,
        });
        self.picker_target = None;
        self.refresh_title();
    }

    fn toggle_channel_visibility(&mut self, index: usize) {
        if let Some(channel) = self.channels.get(index)
            && !self.hidden_channels.remove(&channel.signal_id)
        {
            self.hidden_channels.insert(channel.signal_id.clone());
        }
    }

    pub fn remove_channel(&mut self, index: usize) {
        if index < self.channels.len() {
            let removed = self.channels.remove(index);
            self.hidden_channels.remove(&removed.signal_id);
            if self.solo_channel.as_ref() == Some(&removed.signal_id) {
                self.solo_channel = None;
            }
            self.config.channels.remove(&removed.signal_id);
            if self.channels.is_empty() {
                self.custom_title = false;
                self.picker_target = None;
            }
            self.refresh_title();
        }
    }

    fn refresh_title(&mut self) {
        if self.custom_title && !self.channels.is_empty() {
            return;
        }
        match self.channels.as_slice() {
            [] => {
                self.title = format!("YT Plot #{}", self.instance_num);
            }
            [only] => {
                self.title = format!("YT Plot: {}", only.title_label());
            }
            [first, rest @ ..] => {
                self.title = format!("YT Plot: {} +{}", first.title_label(), rest.len());
            }
        }
    }

    pub fn apply_dragged_signal(&mut self, dragged: ui::signal_browser::DraggedSignal) {
        match dragged {
            ui::signal_browser::DraggedSignal::Raw {
                key,
                msg_name,
                signal_name,
                unit,
            } => {
                let signal_id = daqcore::storage::format_signal_id(&msg_name, &signal_name);
                self.add_channel(signal_id.clone(), signal_id, unit, key, false);
            }
            ui::signal_browser::DraggedSignal::Derived {
                signal_id,
                label: _,
                unit,
            } => {
                self.add_channel(signal_id.clone(), signal_id, unit, None, true);
            }
        }
    }

    pub fn show(
        &mut self,
        ui: &mut eframe::egui::Ui,
        view: &workspace_view::WorkspaceDataView<'_>,
    ) -> egui_tiles::UiResponse {
        self.process_signal_moves(ui.ctx());
        self.config.sanitize();

        // Resolve engineering units directly from each channel's `signal_id`.
        for ch in &mut self.channels {
            let resolved = view.resolve_signal_unit(&ch.signal_id);
            if !resolved.is_empty() {
                ch.unit = resolved;
            }
        }

        let comparison_annotations: Vec<daqcore::storage::Annotation> =
            if view.timeline.is_comparison_mode() {
                let selected_ids = view.timeline.selected_annotation_ids();
                let all_anns = view.router.all_annotations_cached().unwrap_or_default();
                selected_ids
                    .iter()
                    .filter_map(|id| all_anns.iter().find(|ann| &ann.id == id).cloned())
                    .collect()
            } else {
                Vec::new()
            };
        let is_comparison = comparison_annotations.len() >= 2;
        ui.spacing_mut().item_spacing = eframe::egui::vec2(4.0, 2.0);

        let width_px = ui.available_width().max(1.0);
        let pixels = width_px as usize;
        let resolution = view.timeline.resolution_for_width(width_px);
        let base_staleness_ms = view.router.formula_engine().max_staleness_ms();
        let max_gap_ms = resolution
            .bucket_width_ms()
            .map_or(base_staleness_ms, |bw| base_staleness_ms.max(bw * 3));

        let start = view.timeline.start();
        let start_ms = start.unix_millis();
        let end_ms = view.timeline.end_utc_ms();
        let duration_s = view.timeline.end().secs(start).max(0.001);

        let comparison_ids: Vec<String> = comparison_annotations
            .iter()
            .map(|a| format!("{}:{}:{:?}", a.id, a.start_utc_ms, a.end_utc_ms))
            .collect();
        let channel_specs: Vec<(String, String, String, eframe::egui::Color32)> = self
            .channels
            .iter()
            .map(|c| {
                (
                    c.signal_id.clone(),
                    c.label.clone(),
                    c.unit.clone(),
                    c.color,
                )
            })
            .collect();
        let cache_key = ScopeCacheKey {
            start_ms,
            end_ms,
            pixels,
            resolution,
            x_axis_mode: self.x_axis_mode,
            speed_signal_id: self.speed_signal_id.clone(),
            comparison_ids,
            channel_specs,
            data_revision: view.data_revision(),
            configuration: serde_json::to_string(&self.config).unwrap_or_default(),
        };

        if self.cached_data.as_ref().is_none_or(|c| c.key != cache_key) {
            // Build unit groups in order of appearance so each unique unit gets its own Y-axis.
            let mut unit_groups: Vec<String> = Vec::new();
            let mut channel_unit_group: Vec<usize> = Vec::with_capacity(self.channels.len());
            for ch in &self.channels {
                let axis_key = self.config.axis_key(ch);
                let pos = unit_groups
                    .iter()
                    .position(|u| u == &axis_key)
                    .unwrap_or_else(|| {
                        unit_groups.push(axis_key.clone());
                        unit_groups.len() - 1
                    });
                channel_unit_group.push(pos);
            }

            // Query data and compute per-channel statistics & unit bounds.
            let mut channel_minmax_mean: Vec<Option<(f64, f64, f64)>> =
                vec![None; self.channels.len()];
            let mut channel_cursor_lookups: Vec<ChannelCursorLookup> =
                Vec::with_capacity(self.channels.len());
            let mut unit_bounds: Vec<(f64, f64)> =
                vec![(f64::INFINITY, f64::NEG_INFINITY); unit_groups.len()];

            // Prepared traces to plot (before unit affine normalization):
            let mut raw_traces: Vec<PreparedTrace> = Vec::new();
            let mut max_x_bound = duration_s;
            let mut primary_distance_lookup: Option<(i64, Vec<i64>, Vec<f64>)> = None;
            let mut comparison_distance_lookups: Vec<(i64, i64, Vec<i64>, Vec<f64>)> = Vec::new();

            // Resolve missing units for virtual lap delta channels (`lap.time_delta_s`, etc.)
            for ch in &mut self.channels {
                if ch.unit.is_empty()
                    && let Some(u) = lap_delta_unit(&ch.signal_id)
                {
                    ch.unit = u.to_owned();
                }
            }

            if is_comparison {
                max_x_bound = 0.001;
                let line_styles = [
                    egui_plot::LineStyle::Solid,
                    egui_plot::LineStyle::dashed_dense(),
                    egui_plot::LineStyle::dotted_dense(),
                    egui_plot::LineStyle::dashed_loose(),
                ];

                if self.x_axis_mode == ScopeXAxisMode::TrackDistance {
                    for ann in &comparison_annotations {
                        let ann_start_ms = ann.start_utc_ms;
                        let ann_end_ms = ann
                            .end_utc_ms
                            .unwrap_or(ann.start_utc_ms + 30_000)
                            .max(ann.start_utc_ms + 1_000);
                        let ann_res = daqcore::router::Resolution::for_window_ms(
                            (ann_end_ms - ann_start_ms).max(1),
                            width_px,
                        );
                        let spd_dist = view.query_signal_vs_distance(
                            &self.speed_signal_id,
                            &self.speed_signal_id,
                            ann_start_ms..=ann_end_ms,
                            ann_res,
                        );
                        if !spd_dist.distances_m.is_empty() {
                            max_x_bound = max_x_bound.max(spd_dist.total_distance_m().max(1.0));
                            if primary_distance_lookup.is_none() {
                                primary_distance_lookup = Some((
                                    ann_start_ms,
                                    spd_dist.timestamps_ms.clone(),
                                    spd_dist.distances_m.clone(),
                                ));
                            }
                            comparison_distance_lookups.push((
                                ann_start_ms,
                                ann_end_ms,
                                spd_dist.timestamps_ms,
                                spd_dist.distances_m,
                            ));
                        }
                    }
                }

                // Precompute reference speed/power once if any channel requests a virtual `lap.*` delta
                let has_lap_delta = self
                    .channels
                    .iter()
                    .any(|ch| is_lap_delta_signal(&ch.signal_id));
                let ref_ann = &comparison_annotations[0];
                let ref_start_ms = ref_ann.start_utc_ms;
                let ref_end_ms = ref_ann
                    .end_utc_ms
                    .unwrap_or(ref_ann.start_utc_ms + 30_000)
                    .max(ref_ann.start_utc_ms + 1_000);
                let ref_res = daqcore::router::Resolution::for_window_ms(
                    (ref_end_ms - ref_start_ms).max(1),
                    width_px,
                );
                let ref_speed_series = has_lap_delta.then(|| {
                    view.query_signal_range(
                        &self.speed_signal_id,
                        ref_start_ms..=ref_end_ms,
                        ref_res,
                    )
                });
                let ref_power_series = has_lap_delta.then(|| {
                    view.query_signal_range("battery.power_kw", ref_start_ms..=ref_end_ms, ref_res)
                });

                for (ch_idx, ch) in self.channels.iter().enumerate() {
                    let unit_idx = channel_unit_group[ch_idx];
                    let mut ch_min = f64::INFINITY;
                    let mut ch_max = f64::NEG_INFINITY;
                    let mut ch_sum = 0.0;
                    let mut ch_cnt = 0usize;

                    for (lap_idx, ann) in comparison_annotations.iter().enumerate() {
                        let ann_start_ms = ann.start_utc_ms;
                        let ann_end_ms = ann
                            .end_utc_ms
                            .unwrap_or(ann.start_utc_ms + 30_000)
                            .max(ann.start_utc_ms + 1_000);
                        let ann_res = daqcore::router::Resolution::for_window_ms(
                            (ann_end_ms - ann_start_ms).max(1),
                            width_px,
                        );
                        let color_by_lap = self.channels.len() == 1;
                        let style = if color_by_lap {
                            egui_plot::LineStyle::Solid
                        } else {
                            line_styles[lap_idx % line_styles.len()]
                        };
                        let trace_color = if color_by_lap {
                            crate::workspace::lap_compare_color(lap_idx)
                        } else {
                            ch.color
                        };

                        if is_lap_delta_signal(&ch.signal_id)
                            && self.x_axis_mode == ScopeXAxisMode::TrackDistance
                        {
                            let mut pts: Vec<[f64; 2]> = Vec::new();
                            let mut lap_dist_m = 1.0_f64;
                            if let Some(ref_spd) = ref_speed_series.as_ref() {
                                if lap_idx == 0 {
                                    let d = daqcore::analysis::compute_distance_axis(
                                        ref_spd,
                                        ref_start_ms..=ref_end_ms,
                                    );
                                    lap_dist_m = d.last().copied().unwrap_or(1.0).max(1.0);
                                    pts.push([0.0, 0.0]);
                                    pts.push([lap_dist_m, 0.0]);
                                } else {
                                    let cmp_spd = view.query_signal_range(
                                        &self.speed_signal_id,
                                        ann_start_ms..=ann_end_ms,
                                        ann_res,
                                    );
                                    let cmp_pwr = view.query_signal_range(
                                        "battery.power_kw",
                                        ann_start_ms..=ann_end_ms,
                                        ann_res,
                                    );
                                    let delta = daqcore::analysis::compute_lap_delta(
                                        ref_spd,
                                        ref_power_series.as_ref(),
                                        ref_start_ms..=ref_end_ms,
                                        &cmp_spd,
                                        Some(&cmp_pwr),
                                        ann_start_ms..=ann_end_ms,
                                        2.0,
                                    );
                                    lap_dist_m =
                                        delta.distances_m.last().copied().unwrap_or(1.0).max(1.0);
                                    let y_vals: &[f64] = match ch.signal_id.as_str() {
                                        "lap.time_delta_s" => &delta.time_delta_s,
                                        "lap.vel_delta_mps" => &delta.vel_delta_mps,
                                        _ => &delta.energy_delta_wh,
                                    };
                                    for (&d, &v) in delta.distances_m.iter().zip(y_vals.iter()) {
                                        if v.is_finite() {
                                            ch_min = ch_min.min(v);
                                            ch_max = ch_max.max(v);
                                            ch_sum += v;
                                            ch_cnt += 1;
                                            pts.push([d, v]);
                                        }
                                    }
                                }
                            }
                            max_x_bound = max_x_bound.max(lap_dist_m);
                            let decimated = workspace_view::decimate(&pts, pixels);
                            raw_traces.push(PreparedTrace {
                                name: format!(
                                    "{} — {} ({:.0}m)",
                                    ch.signal_id, ann.name, lap_dist_m
                                ),
                                unit_idx,
                                color: trace_color,
                                style,
                                mean_points: decimated,
                                envelope_bands: Vec::new(),
                            });
                            continue;
                        }

                        if self.x_axis_mode == ScopeXAxisMode::TrackDistance {
                            let dist_series = view.query_signal_vs_distance(
                                &ch.signal_id,
                                &self.speed_signal_id,
                                ann_start_ms..=ann_end_ms,
                                ann_res,
                            );
                            let lap_dist_m = dist_series.total_distance_m().max(1.0);
                            max_x_bound = max_x_bound.max(lap_dist_m);
                            for &v in &dist_series.values {
                                if v.is_finite() {
                                    ch_min = ch_min.min(v);
                                    ch_max = ch_max.max(v);
                                    ch_sum += v;
                                    ch_cnt += 1;
                                }
                            }
                            if primary_distance_lookup.is_none()
                                && !dist_series.distances_m.is_empty()
                            {
                                primary_distance_lookup = Some((
                                    ann_start_ms,
                                    dist_series.timestamps_ms.clone(),
                                    dist_series.distances_m.clone(),
                                ));
                            }
                            let pts: Vec<[f64; 2]> = dist_series
                                .distances_m
                                .into_iter()
                                .zip(dist_series.values)
                                .map(|(d, v)| [d, v])
                                .collect();
                            let decimated = workspace_view::decimate(&pts, pixels);
                            raw_traces.push(PreparedTrace {
                                name: format!(
                                    "{} — {} ({:.0}m)",
                                    ch.signal_id, ann.name, lap_dist_m
                                ),
                                unit_idx,
                                color: trace_color,
                                style,
                                mean_points: decimated,
                                envelope_bands: Vec::new(),
                            });
                        } else {
                            let ann_dur_s =
                                ((ann_end_ms - ann_start_ms) as f64 / 1000.0).max(0.001);
                            max_x_bound = max_x_bound.max(ann_dur_s);
                            let ch_max_gap_ms =
                                channel_max_gap_ms(view.router, &ch.signal_id, max_gap_ms);
                            let series = view.query_signal_range(
                                &ch.signal_id,
                                ann_start_ms..=ann_end_ms,
                                ann_res,
                            );
                            if let Some((s_min, s_max, s_mean)) = series_window_stats(&series) {
                                ch_min = ch_min.min(s_min);
                                ch_max = ch_max.max(s_max);
                                ch_sum += s_mean;
                                ch_cnt += 1;
                            }
                            let (pts, env_bands) = series_to_points_and_bands(
                                &series,
                                ann_start_ms,
                                ch_max_gap_ms,
                                pixels,
                            );
                            raw_traces.push(PreparedTrace {
                                name: format!(
                                    "{} — {} ({:.1}s)",
                                    ch.signal_id, ann.name, ann_dur_s
                                ),
                                unit_idx,
                                color: trace_color,
                                style,
                                mean_points: pts,
                                envelope_bands: env_bands,
                            });
                        }
                    }

                    if ch_cnt > 0 && ch_min.is_finite() && ch_max.is_finite() {
                        unit_bounds[unit_idx].0 = unit_bounds[unit_idx].0.min(ch_min);
                        unit_bounds[unit_idx].1 = unit_bounds[unit_idx].1.max(ch_max);
                        channel_minmax_mean[ch_idx] =
                            Some((ch_min, ch_max, ch_sum / (ch_cnt as f64)));
                    }
                    channel_cursor_lookups.push(ChannelCursorLookup::Fallback);
                }
            } else if self.x_axis_mode == ScopeXAxisMode::TrackDistance {
                max_x_bound = 1.0;
                for (ch_idx, ch) in self.channels.iter().enumerate() {
                    let unit_idx = channel_unit_group[ch_idx];
                    let dist_series = view.query_signal_vs_distance(
                        &ch.signal_id,
                        &self.speed_signal_id,
                        start_ms..=end_ms,
                        resolution,
                    );
                    max_x_bound = max_x_bound.max(dist_series.total_distance_m().max(1.0));
                    let mut ch_min = f64::INFINITY;
                    let mut ch_max = f64::NEG_INFINITY;
                    let mut ch_sum = 0.0;
                    let mut ch_cnt = 0usize;
                    for &v in &dist_series.values {
                        if v.is_finite() {
                            ch_min = ch_min.min(v);
                            ch_max = ch_max.max(v);
                            ch_sum += v;
                            ch_cnt += 1;
                        }
                    }
                    if ch_cnt > 0 {
                        unit_bounds[unit_idx].0 = unit_bounds[unit_idx].0.min(ch_min);
                        unit_bounds[unit_idx].1 = unit_bounds[unit_idx].1.max(ch_max);
                        channel_minmax_mean[ch_idx] =
                            Some((ch_min, ch_max, ch_sum / (ch_cnt as f64)));
                    }
                    if primary_distance_lookup.is_none() && !dist_series.distances_m.is_empty() {
                        primary_distance_lookup = Some((
                            start_ms,
                            dist_series.timestamps_ms.clone(),
                            dist_series.distances_m.clone(),
                        ));
                    }
                    channel_cursor_lookups.push(ChannelCursorLookup::Distance(
                        dist_series.timestamps_ms.clone(),
                        dist_series.values.clone(),
                    ));
                    let pts: Vec<[f64; 2]> = dist_series
                        .distances_m
                        .into_iter()
                        .zip(dist_series.values)
                        .map(|(d, v)| [d, v])
                        .collect();
                    let decimated = workspace_view::decimate(&pts, pixels);
                    raw_traces.push(PreparedTrace {
                        name: ch.signal_id.clone(),
                        unit_idx,
                        color: ch.color,
                        style: egui_plot::LineStyle::Solid,
                        mean_points: decimated,
                        envelope_bands: Vec::new(),
                    });
                }
                if primary_distance_lookup.is_none() {
                    let spd_dist = view.query_signal_vs_distance(
                        &self.speed_signal_id,
                        &self.speed_signal_id,
                        start_ms..=end_ms,
                        resolution,
                    );
                    if !spd_dist.distances_m.is_empty() {
                        max_x_bound = max_x_bound.max(spd_dist.total_distance_m().max(1.0));
                        primary_distance_lookup =
                            Some((start_ms, spd_dist.timestamps_ms, spd_dist.distances_m));
                    }
                }
            } else {
                for (ch_idx, ch) in self.channels.iter().enumerate() {
                    let unit_idx = channel_unit_group[ch_idx];
                    let ch_max_gap_ms = channel_max_gap_ms(view.router, &ch.signal_id, max_gap_ms);
                    let query_pad_ms = ch_max_gap_ms.max(6_000);
                    let padded_range =
                        start_ms.saturating_sub(query_pad_ms)..=end_ms.saturating_add(query_pad_ms);
                    let series = view.query_signal_range(&ch.signal_id, padded_range, resolution);
                    let in_window = series.slice_range(start_ms..=end_ms);
                    if let Some((s_min, s_max, s_mean)) =
                        series_window_stats(&in_window).or_else(|| series_window_stats(&series))
                    {
                        unit_bounds[unit_idx].0 = unit_bounds[unit_idx].0.min(s_min);
                        unit_bounds[unit_idx].1 = unit_bounds[unit_idx].1.max(s_max);
                        channel_minmax_mean[ch_idx] = Some((s_min, s_max, s_mean));
                    }
                    let (pts, env_bands) =
                        series_to_points_and_bands(&series, start_ms, ch_max_gap_ms, pixels);
                    channel_cursor_lookups.push(ChannelCursorLookup::Series(series));
                    raw_traces.push(PreparedTrace {
                        name: ch.signal_id.clone(),
                        unit_idx,
                        color: ch.color,
                        style: egui_plot::LineStyle::Solid,
                        mean_points: pts,
                        envelope_bands: env_bands,
                    });
                }
            }

            // Normalize unit bounds and build multi-unit Y transforms.
            let normalized_bounds: Vec<(f64, f64)> = unit_bounds
                .iter()
                .enumerate()
                .map(|(index, &(lo, hi))| {
                    if let Some(range) = self
                        .config
                        .axis_config(&unit_groups[index])
                        .and_then(|axis| axis.valid_range())
                    {
                        range
                    } else if !lo.is_finite() || !hi.is_finite() {
                        (-1.0, 1.0)
                    } else if (hi - lo).abs() < 1e-6 {
                        let pad = (lo.abs() * 0.05).max(1.0);
                        (lo - pad, hi + pad)
                    } else {
                        let pad = (hi - lo) * 0.05;
                        (lo - pad, hi + pad)
                    }
                })
                .collect();

            let (primary_min, primary_max) =
                normalized_bounds.first().copied().unwrap_or((-1.0, 1.0));
            let unit_transforms: Vec<UnitAxisTransform> = normalized_bounds
                .iter()
                .enumerate()
                .map(|(idx, &(lo, hi))| {
                    if idx == 0 {
                        UnitAxisTransform::IDENTITY
                    } else {
                        UnitAxisTransform::from_ranges(primary_min, primary_max, lo, hi)
                    }
                })
                .collect();

            let mapped_traces: Vec<PreparedTrace> = raw_traces
                .into_iter()
                .map(|trace| {
                    let tf = unit_transforms[trace.unit_idx];
                    let envelope_bands = trace
                        .envelope_bands
                        .into_iter()
                        .map(|quad| {
                            [
                                [quad[0][0], tf.phys_to_plot(quad[0][1])],
                                [quad[1][0], tf.phys_to_plot(quad[1][1])],
                                [quad[2][0], tf.phys_to_plot(quad[2][1])],
                                [quad[3][0], tf.phys_to_plot(quad[3][1])],
                            ]
                        })
                        .collect();
                    let mean_points = trace
                        .mean_points
                        .into_iter()
                        .map(|[x, y]| [x, tf.phys_to_plot(y)])
                        .collect();
                    PreparedTrace {
                        name: trace.name,
                        unit_idx: trace.unit_idx,
                        color: trace.color,
                        style: trace.style,
                        mean_points,
                        envelope_bands,
                    }
                })
                .collect();

            self.cached_data = Some(CachedScopeData {
                key: cache_key,
                unit_groups,
                unit_transforms,
                primary_min,
                primary_max,
                max_x_bound,
                primary_distance_lookup,
                comparison_distance_lookups,
                channel_minmax_mean,
                channel_cursor_lookups,
                mapped_traces,
            });
        }

        // Compute fast cursor values from cached series (falling back to router only when needed).
        let cursor_ms = view.active_cursor_utc_ms();
        let mut channel_stats: Vec<Option<ChannelStats>> = vec![None; self.channels.len()];
        if let Some(cached) = &self.cached_data {
            for (idx, ch) in self.channels.iter().enumerate() {
                if let Some((min, max, mean)) =
                    cached.channel_minmax_mean.get(idx).copied().flatten()
                {
                    let cursor = cached
                        .channel_cursor_lookups
                        .get(idx)
                        .and_then(|lookup| lookup.value_at(cursor_ms))
                        .or_else(|| {
                            view.latest_signal_value_at_cursor(&ch.signal_id)
                                .map(|(_, v)| v)
                        });
                    channel_stats[idx] = Some(ChannelStats {
                        min,
                        max,
                        mean,
                        cursor,
                    });
                }
            }
        }

        // Each plot uses its inline toolbar legend or the optional floating overlay.
        let entries = self.enrich_legend_entries(self.build_legend_entries(
            view,
            &comparison_annotations,
            &channel_stats,
        ));
        let mut open_picker: Option<ScopePickerTarget> = None;
        let mut clear_all = false;
        let mut export_csv = false;
        let mut toolbar_legend_action = None;

        eframe::egui::Frame::group(ui.style())
            .inner_margin(eframe::egui::Margin::symmetric(4, 3))
            .corner_radius(5.0)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    // Fixed left-anchored icon controls (never shift on hover, zoom, or compare)
                    if ui::scope_legend::toggle_button(ui, self.show_legend).clicked() {
                        self.show_legend = !self.show_legend;
                    }
                    if ui::scope_icons::measurements_button(ui, self.measurements.enabled).clicked()
                    {
                        self.measurements.enabled = !self.measurements.enabled;
                        self.gesture = None;
                    }
                    if ui
                        .add(ui::scope_icons::toolbar_button("ƒ"))
                        .on_hover_text("Channels")
                        .clicked()
                    {
                        open_picker = Some(ScopePickerTarget::Channels(
                            0,
                            ui::scope_settings::Destination::Left,
                        ));
                        self.search_query.clear();
                    }

                    eframe::egui::containers::menu::MenuButton::from_button(
                        ui::scope_icons::toolbar_button("…"),
                    )
                    .config(
                        eframe::egui::containers::menu::MenuConfig::new()
                            .close_behavior(eframe::egui::PopupCloseBehavior::CloseOnClickOutside),
                    )
                    .ui(ui, |ui| {
                        ui.set_min_width(195.0);
                        ui.label(eframe::egui::RichText::new("Tab Title").weak().small());
                        ui.horizontal(|ui| {
                            let resp = ui.add(
                                eframe::egui::TextEdit::singleline(&mut self.title)
                                    .desired_width(140.0)
                                    .hint_text("Tab title…"),
                            );
                            if resp.changed() {
                                self.custom_title = !self.title.trim().is_empty();
                            }
                            if resp.lost_focus() {
                                if self.title.trim().is_empty() {
                                    self.custom_title = false;
                                    self.refresh_title();
                                }
                                if ui.input(|i| i.key_pressed(eframe::egui::Key::Enter)) {
                                    ui.close();
                                }
                            }
                            if self.custom_title
                                && ui
                                    .small_button("Auto")
                                    .on_hover_text("Reset to automatic channel title")
                                    .clicked()
                            {
                                self.custom_title = false;
                                self.refresh_title();
                            }
                        });
                        ui.separator();
                        ui.label(eframe::egui::RichText::new("X-Axis Mode").weak().small());
                        for mode in [
                            ScopeXAxisMode::UtcTime,
                            ScopeXAxisMode::ElapsedTime,
                            ScopeXAxisMode::TrackDistance,
                        ] {
                            if ui
                                .selectable_label(self.x_axis_mode == mode, mode.label())
                                .clicked()
                            {
                                self.x_axis_mode = mode;
                                if mode == ScopeXAxisMode::TrackDistance
                                    && self.speed_signal_id.is_empty()
                                {
                                    self.speed_signal_id = view.resolve_default_speed_signal();
                                }
                                ui.close();
                            }
                        }
                        if self.x_axis_mode == ScopeXAxisMode::TrackDistance
                            && ui
                                .button(format!("Speed Signal: {}…", self.speed_signal_id))
                                .on_hover_text(&self.speed_signal_id)
                                .clicked()
                        {
                            open_picker = Some(ScopePickerTarget::SpeedSignal);
                            ui.close();
                        }
                        ui.separator();
                        ui.menu_button("Lap Delta Channels", |ui| {
                            for (sig_id, label) in [
                                (LAP_TIME_DELTA_SIGNAL, "Time Delta (s)"),
                                (LAP_VEL_DELTA_SIGNAL, "Velocity Delta (m/s)"),
                                (LAP_ENERGY_DELTA_SIGNAL, "Energy Delta (Wh)"),
                            ] {
                                if ui.button(label).clicked() {
                                    if !self.channels.iter().any(|c| c.signal_id == sig_id) {
                                        let color = CHANNEL_PALETTE
                                            [self.channels.len() % CHANNEL_PALETTE.len()];
                                        let unit = lap_delta_unit(sig_id).unwrap_or("").to_owned();
                                        self.channels.push(ScopeChannel {
                                            signal_id: sig_id.to_owned(),
                                            label: label.to_owned(),
                                            unit,
                                            color,
                                            key: None,
                                            is_derived: true,
                                        });
                                        self.refresh_title();
                                    }
                                    self.x_axis_mode = ScopeXAxisMode::TrackDistance;
                                    if self.speed_signal_id.is_empty() {
                                        self.speed_signal_id = view.resolve_default_speed_signal();
                                    }
                                    self.cached_data = None;
                                    ui.close();
                                }
                            }
                        });
                        ui.menu_button("Reference Lines", |ui| {
                            const PRESET_LINES: [(&str, f64, &str, [u8; 3]); 6] = [
                                ("80 kW FSAE Limit", 80.0, "kW", [239, 68, 68]),
                                ("75 kW VCU Soft Limit", 75.0, "kW", [245, 158, 11]),
                                ("60 C Pack Limit", 60.0, "C", [239, 68, 68]),
                                ("115 C IGBT Derate", 115.0, "C", [245, 158, 11]),
                                ("50% Overload Derate", 50.0, "%", [245, 158, 11]),
                                ("0.0 Zero Line", 0.0, "", [148, 163, 184]),
                            ];
                            for (label, value, unit, color_rgb) in PRESET_LINES {
                                let exists =
                                    self.config.reference_lines.iter().any(|r| {
                                        r.label == label && (r.value - value).abs() < 1e-6
                                    });
                                if ui.selectable_label(exists, label).clicked() {
                                    if exists {
                                        self.config.reference_lines.retain(|r| {
                                            !(r.label == label && (r.value - value).abs() < 1e-6)
                                        });
                                    } else {
                                        self.config.reference_lines.push(
                                            ui::scope_settings::ReferenceLineSpec {
                                                value,
                                                label: label.to_owned(),
                                                color_rgb,
                                                unit: unit.to_owned(),
                                            },
                                        );
                                    }
                                    ui.close();
                                }
                            }
                            if !self.config.reference_lines.is_empty() {
                                ui.separator();
                                if ui.button("Clear All Reference Lines").clicked() {
                                    self.config.reference_lines.clear();
                                    ui.close();
                                }
                            }
                        });
                        ui.checkbox(&mut self.show_inline_stats, "Show values & statistics");
                        ui.menu_button("Cursors", |ui| {
                            for (slot, label) in [(0, "Set A"), (1, "Set B")] {
                                if ui.button(label).clicked() {
                                    self.measurements.enabled = true;
                                    self.measurements.next = slot;
                                    ui.close();
                                }
                            }
                            if ui.button("Clear cursors").clicked() {
                                self.measurements.pins = [None, None];
                                ui.close();
                            }
                        });
                        if self.y_bounds_override.is_some()
                            && ui.button("Reset Y-Axis Zoom").clicked()
                        {
                            self.y_bounds_override = None;
                            ui.close();
                        }
                        if ui.button("Copy SVG Snapshot").clicked() {
                            if let Some(svg) = self.export_svg() {
                                ui.ctx().copy_text(svg);
                            }
                            ui.close();
                        }
                        if ui.button("Export CSV…").clicked() {
                            export_csv = true;
                            ui.close();
                        }
                        if self.channels.len() > 1 && ui.button("Clear All Channels").clicked() {
                            clear_all = true;
                            ui.close();
                        }
                    });

                    if self.solo_channel.is_some()
                        && ui
                            .add(ui::scope_icons::toolbar_button("Exit solo"))
                            .clicked()
                    {
                        self.solo_channel = None;
                    }

                    // Inline channel chips:
                    // - Single-channel comparison scopes rely on the right-aligned colored R/C/Δ
                    //   readout instead of repeating `signal (Lap X)` pills on every strip.
                    // - Multi-channel comparison scopes deduplicate to 1 compact chip per channel.
                    if !self.show_legend {
                        let toolbar_entries: Option<Vec<ui::scope_legend::Entry>> =
                            if is_comparison {
                                if self.channels.len() <= 1 {
                                    Some(Vec::new())
                                } else {
                                    let mut seen = std::collections::BTreeSet::new();
                                    let deduped = entries
                                        .iter()
                                        .filter(|e| seen.insert(e.channel_index))
                                        .map(|e| {
                                            let mut compact = e.clone();
                                            if let Some(ch) = self.channels.get(e.channel_index) {
                                                compact.label =
                                                    ui::scope_legend::short_label(ch).to_owned();
                                            }
                                            compact
                                        })
                                        .collect();
                                    Some(deduped)
                                }
                            } else {
                                None
                            };
                        let chip_slice = toolbar_entries.as_deref().unwrap_or(&entries);
                        if !chip_slice.is_empty()
                            && let Some(action) = ui::scope_legend::show_toolbar_strip(
                                ui,
                                self.instance_num,
                                chip_slice,
                                self.show_inline_stats,
                            )
                        {
                            toolbar_legend_action = Some(action);
                        }
                    }

                    // Right-aligned dynamic readout & corner-zoom badge (width changes never shift left controls)
                    if is_comparison {
                        ui.with_layout(
                            eframe::egui::Layout::right_to_left(eframe::egui::Align::Center),
                            |ui| {
                                if let Some((d0, d1)) = view.comparison_distance_window_m()
                                    && self.x_axis_mode == ScopeXAxisMode::TrackDistance
                                    && ui
                                        .add(ui::scope_icons::toolbar_button(&format!(
                                            "{d0:.0}-{d1:.0}m ×"
                                        )))
                                        .on_hover_text(
                                            "Reset corner distance zoom to full lap (or double-click plot)",
                                        )
                                        .clicked()
                                {
                                    view.request_comparison_distance_window(None);
                                }
                                if self.channels.len() == 1 && entries.len() >= 2 {
                                    let ch = &self.channels[0];
                                    if is_lap_delta_signal(&ch.signal_id) {
                                        if let Some(val_str) = entries[1].value.as_deref() {
                                            let num = val_str
                                                .split_whitespace()
                                                .next()
                                                .and_then(|s| s.parse::<f64>().ok());
                                            let delta_col = if num.is_some_and(|v| v > 0.005) {
                                                eframe::egui::Color32::from_rgb(239, 68, 68)
                                            } else if num.is_some_and(|v| v < -0.005) {
                                                eframe::egui::Color32::from_rgb(34, 197, 94)
                                            } else {
                                                ui.visuals().weak_text_color()
                                            };
                                            ui.label(
                                                eframe::egui::RichText::new(format!(
                                                    "Δ {val_str}"
                                                ))
                                                .monospace()
                                                .strong()
                                                .size(10.5)
                                                .color(delta_col),
                                            );
                                        }
                                    } else {
                                        let ref_v = entries[0].value.as_deref().unwrap_or("--");
                                        let cmp_v = entries[1].value.as_deref().unwrap_or("--");
                                        if let (Some(r_num), Some(c_num)) = (
                                            ref_v
                                                .split_whitespace()
                                                .next()
                                                .and_then(|s| s.parse::<f64>().ok()),
                                            cmp_v
                                                .split_whitespace()
                                                .next()
                                                .and_then(|s| s.parse::<f64>().ok()),
                                        ) {
                                            let diff = c_num - r_num;
                                            ui.label(
                                                eframe::egui::RichText::new(format!(
                                                    "Δ {diff:+.2}"
                                                ))
                                                .monospace()
                                                .size(10.5)
                                                .color(ui.visuals().weak_text_color()),
                                            );
                                        }
                                        ui.label(
                                            eframe::egui::RichText::new(format!("C {cmp_v}"))
                                                .monospace()
                                                .size(10.5)
                                                .color(entries[1].color),
                                        );
                                        ui.label(
                                            eframe::egui::RichText::new(format!("R {ref_v}"))
                                                .monospace()
                                                .size(10.5)
                                                .color(entries[0].color),
                                        );
                                    }
                                }
                            },
                        );
                    }
                });
            });

        if export_csv {
            view.request_open_export_modal();
        }

        if let Some(target) = open_picker {
            self.picker_target = Some(target);
        }
        if clear_all {
            self.channels.clear();
            self.hidden_channels.clear();
            self.solo_channel = None;
            self.config.channels.clear();
            self.config.axes.clear();
            self.cached_data = None;
            self.custom_title = false;
            self.refresh_title();
            self.picker_target = None;
            return egui_tiles::UiResponse::None;
        }

        let response = self.render_plots(ui, view, &comparison_annotations, &entries);
        if let Some(action) = toolbar_legend_action {
            self.apply_legend_action(action);
        }
        self.show_channel_selector(ui.ctx(), view);
        response
    }

    /// Export the currently plotted scope traces and reference lines as a standalone SVG string
    /// (suitable for pasting directly into Design Finals reports, docs, or slide decks).
    pub fn export_svg(&self) -> Option<String> {
        let cached = self.cached_data.as_ref()?;
        if cached.mapped_traces.is_empty() {
            return None;
        }
        let width = 960.0_f64;
        let height = 420.0_f64;
        let pad_l = 64.0_f64;
        let pad_r = 24.0_f64;
        let pad_t = 36.0_f64;
        let pad_b = 48.0_f64;
        let plot_w = width - pad_l - pad_r;
        let plot_h = height - pad_t - pad_b;

        let x_max = cached.max_x_bound.max(1e-6);
        let (y_min, y_max) = self
            .y_bounds_override
            .unwrap_or((cached.primary_min, cached.primary_max));
        let y_span = (y_max - y_min).abs().max(1e-6);

        let sx = |x: f64| pad_l + (x / x_max).clamp(0.0, 1.0) * plot_w;
        let sy = |y: f64| pad_t + (1.0 - (y - y_min) / y_span).clamp(0.0, 1.0) * plot_h;

        let mut svg = String::with_capacity(8192);
        svg.push_str(&format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {width} {height}\" width=\"{width}\" height=\"{height}\" font-family=\"ui-monospace, SFMono-Regular, Menlo, monospace\">\n"
        ));
        svg.push_str(&format!(
            "  <rect width=\"{width}\" height=\"{height}\" fill=\"#ffffff\"/>\n"
        ));
        svg.push_str(&format!(
            "  <text x=\"{pad_l}\" y=\"22\" font-size=\"13\" font-weight=\"600\" fill=\"#0f172a\">{}</text>\n",
            escape_svg_text(&self.title)
        ));
        svg.push_str(&format!(
            "  <rect x=\"{pad_l}\" y=\"{pad_t}\" width=\"{plot_w}\" height=\"{plot_h}\" fill=\"#f8fafc\" stroke=\"#cbd5e1\" stroke-width=\"1\"/>\n"
        ));
        for i in 1..5 {
            let frac = i as f64 / 5.0;
            let gx = pad_l + frac * plot_w;
            let gy = pad_t + frac * plot_h;
            svg.push_str(&format!(
                "  <line x1=\"{gx:.1}\" y1=\"{pad_t}\" x2=\"{gx:.1}\" y2=\"{:.1}\" stroke=\"#e2e8f0\" stroke-width=\"1\"/>\n",
                pad_t + plot_h
            ));
            svg.push_str(&format!(
                "  <line x1=\"{pad_l}\" y1=\"{gy:.1}\" x2=\"{:.1}\" y2=\"{gy:.1}\" stroke=\"#e2e8f0\" stroke-width=\"1\"/>\n",
                pad_l + plot_w
            ));
        }

        // Reference limit lines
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
                let y_px = sy(tf.phys_to_plot(ref_line.value));
                let [r, g, b] = ref_line.color_rgb;
                svg.push_str(&format!(
                    "  <line x1=\"{pad_l}\" y1=\"{y_px:.1}\" x2=\"{:.1}\" y2=\"{y_px:.1}\" stroke=\"rgb({r},{g},{b})\" stroke-width=\"1.2\" stroke-dasharray=\"6,4\"/>\n",
                    pad_l + plot_w
                ));
                if !ref_line.label.trim().is_empty() {
                    svg.push_str(&format!(
                        "  <text x=\"{:.1}\" y=\"{:.1}\" font-size=\"10\" text-anchor=\"end\" fill=\"rgb({r},{g},{b})\">{}</text>\n",
                        pad_l + plot_w - 4.0,
                        (y_px - 3.0).max(pad_t + 10.0),
                        escape_svg_text(&ref_line.label)
                    ));
                }
            }
        }

        // Traces (splitting on NaN gap breaks)
        for trace in &cached.mapped_traces {
            let [r, g, b, _] = trace.color.to_array();
            let mut seg = String::new();
            let flush = |svg: &mut String, seg: &mut String| {
                if !seg.is_empty() {
                    svg.push_str(&format!(
                        "  <polyline fill=\"none\" stroke=\"rgb({r},{g},{b})\" stroke-width=\"1.6\" points=\"{seg}\"/>\n"
                    ));
                    seg.clear();
                }
            };
            for &[x, y] in &trace.mean_points {
                if x.is_finite() && y.is_finite() {
                    if !seg.is_empty() {
                        seg.push(' ');
                    }
                    seg.push_str(&format!("{:.1},{:.1}", sx(x), sy(y)));
                } else {
                    flush(&mut svg, &mut seg);
                }
            }
            flush(&mut svg, &mut seg);
        }

        // Axis labels & compact legend
        let x_label = self.x_axis_mode.label();
        svg.push_str(&format!(
            "  <text x=\"{:.1}\" y=\"{:.1}\" font-size=\"11\" text-anchor=\"middle\" fill=\"#334155\">{x_label} (0 .. {x_max:.1})</text>\n",
            pad_l + plot_w * 0.5,
            height - 12.0
        ));
        let mut lx = pad_l;
        for trace in cached.mapped_traces.iter().take(6) {
            let [r, g, b, _] = trace.color.to_array();
            svg.push_str(&format!(
                "  <rect x=\"{lx:.1}\" y=\"{:.1}\" width=\"10\" height=\"3\" fill=\"rgb({r},{g},{b})\"/>\n",
                height - 30.0
            ));
            svg.push_str(&format!(
                "  <text x=\"{:.1}\" y=\"{:.1}\" font-size=\"10\" fill=\"#0f172a\">{}</text>\n",
                lx + 14.0,
                height - 26.0,
                escape_svg_text(&trace.name)
            ));
            lx += (trace.name.len() as f64 * 6.4 + 28.0).min(180.0);
        }
        svg.push_str("</svg>\n");
        Some(svg)
    }
}

fn escape_svg_text(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[derive(Clone)]
struct PreparedTrace {
    name: String,
    unit_idx: usize,
    color: eframe::egui::Color32,
    style: egui_plot::LineStyle,
    mean_points: Vec<[f64; 2]>,
    envelope_bands: Vec<[[f64; 2]; 4]>,
}

fn series_window_stats(series: &daqcore::router::SignalSeries) -> Option<(f64, f64, f64)> {
    match series {
        daqcore::router::SignalSeries::Exact { values, .. } => {
            let mut min_v = f64::INFINITY;
            let mut max_v = f64::NEG_INFINITY;
            let mut sum_v = 0.0;
            let mut count = 0usize;
            for &v in values {
                if v.is_finite() {
                    min_v = min_v.min(v);
                    max_v = max_v.max(v);
                    sum_v += v;
                    count += 1;
                }
            }
            (count > 0).then(|| (min_v, max_v, sum_v / (count as f64)))
        }
        daqcore::router::SignalSeries::Envelope(buckets) => {
            let mut min_v = f64::INFINITY;
            let mut max_v = f64::NEG_INFINITY;
            let mut sum_v = 0.0;
            let mut count = 0usize;
            for b in buckets {
                if b.min.is_finite() && b.max.is_finite() && b.mean.is_finite() {
                    min_v = min_v.min(b.min);
                    max_v = max_v.max(b.max);
                    sum_v += b.mean;
                    count += 1;
                }
            }
            (count > 0).then(|| (min_v, max_v, sum_v / (count as f64)))
        }
    }
}

/// Compute the gap-break threshold in milliseconds for `signal_id`, scaling up from
/// `base_max_gap_ms` for low-rate signals (e.g. 2 Hz -> `nominal_period_ms = 500` -> `1500 ms`)
/// so zooming into `Overview10Hz` or `FullRes` does not insert `NaN` breaks between every sample.
fn channel_max_gap_ms(
    router: &daqcore::router::VirtualTimelineRouter,
    signal_id: &str,
    base_max_gap_ms: i64,
) -> i64 {
    let clean_id = signal_id
        .trim()
        .strip_prefix('-')
        .unwrap_or(signal_id)
        .trim();
    let mut max_period_ms = router
        .signal_meta(clean_id)
        .and_then(|m| m.nominal_period_ms)
        .map(i64::from)
        .unwrap_or(0);

    if let Some(compiled) = router.formula_engine().get(clean_id) {
        for dep in &compiled.dependencies {
            if let Some(period) = router
                .signal_meta(dep)
                .and_then(|m| m.nominal_period_ms)
                .map(i64::from)
            {
                max_period_ms = max_period_ms.max(period);
            }
        }
    }

    base_max_gap_ms.max(max_period_ms.saturating_mul(3))
}

/// Convert a [`daqcore::router::SignalSeries`] into decimated mean line points AND convex
/// trapezoid `[min, max]` polygon quads for shaded envelope rendering.
pub fn series_to_points_and_bands(
    series: &daqcore::router::SignalSeries,
    start_ms: i64,
    max_gap_ms: i64,
    pixels: usize,
) -> (Vec<[f64; 2]>, Vec<[[f64; 2]; 4]>) {
    let effective_gap_ms = daqcore::analysis::infer_signal_series_staleness_ms(series, max_gap_ms);
    match series {
        daqcore::router::SignalSeries::Exact {
            timestamps_ms,
            values,
        } => {
            let pts = workspace_view::points_with_gap_breaks(
                timestamps_ms.iter().copied().zip(values.iter().copied()),
                start_ms,
                effective_gap_ms,
            );
            (workspace_view::decimate(&pts, pixels), Vec::new())
        }
        daqcore::router::SignalSeries::Envelope(buckets) => {
            let mean_pts = workspace_view::points_with_gap_breaks(
                buckets.iter().map(|b| (b.utc_ms, b.mean)),
                start_ms,
                effective_gap_ms,
            );
            let decimated_mean = workspace_view::decimate(&mean_pts, pixels);
            let quads = build_envelope_quads(buckets, start_ms, effective_gap_ms, pixels);
            (decimated_mean, quads)
        }
    }
}

/// Build convex trapezoid quads `[[t0, min0], [t1, min1], [t1, max1], [t0, max0]]` from
/// overview `EnvelopePoint` buckets, breaking across unlogged gaps `> max_gap_ms`.
///
/// The total quad count is strictly bounded by `target_quads = (pixels / 3).clamp(64, 240)`
/// even on multi-day / heavily gapped signals so rendering stays O(pixels) rather than O(gaps).
pub fn build_envelope_quads(
    buckets: &[daqcore::router::EnvelopePoint],
    start_ms: i64,
    max_gap_ms: i64,
    pixels: usize,
) -> Vec<[[f64; 2]; 4]> {
    if buckets.len() < 2 {
        return Vec::new();
    }
    let has_spread = buckets.iter().any(|b| (b.max - b.min).abs() > 1e-9);
    if !has_spread {
        return Vec::new();
    }

    let target_quads = (pixels / 3).clamp(64, 240);

    // Collect contiguous finite runs separated by gaps > max_gap_ms.
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut first_ts = i64::MAX;
    let mut last_ts = i64::MIN;
    let mut run_start = 0usize;
    while run_start < buckets.len() {
        if !buckets[run_start].min.is_finite() || !buckets[run_start].max.is_finite() {
            run_start += 1;
            continue;
        }
        let mut run_end = run_start + 1;
        while run_end < buckets.len() {
            let prev = &buckets[run_end - 1];
            let curr = &buckets[run_end];
            if !curr.min.is_finite()
                || !curr.max.is_finite()
                || curr.utc_ms <= prev.utc_ms
                || curr.utc_ms - prev.utc_ms > max_gap_ms
            {
                break;
            }
            run_end += 1;
        }
        first_ts = first_ts.min(buckets[run_start].utc_ms);
        last_ts = last_ts.max(buckets[run_end - 1].utc_ms);
        if run_end - run_start >= 2 {
            runs.push((run_start, run_end));
        }
        run_start = run_end;
    }

    if runs.is_empty() || last_ts <= first_ts {
        return Vec::new();
    }

    let span_ms = (last_ts - first_ts).max(1) as f64;
    let bin_width_ms = (span_ms / target_quads as f64).max(1.0);

    // When there are many fragmented runs (e.g., hundreds of gaps across multi-day spans),
    // aggregate into uniform screen-column bins so total quads never exceed `target_quads`.
    if runs.len() > target_quads / 2 {
        #[derive(Clone, Copy)]
        struct ColBin {
            first_ts: i64,
            last_ts: i64,
            min: f64,
            max: f64,
        }
        let mut cols: Vec<Option<ColBin>> = vec![None; target_quads];
        for &(r_start, r_end) in &runs {
            for b in &buckets[r_start..r_end] {
                let idx = (((b.utc_ms - first_ts) as f64) / bin_width_ms)
                    .floor()
                    .clamp(0.0, (target_quads - 1) as f64) as usize;
                match &mut cols[idx] {
                    Some(c) => {
                        c.first_ts = c.first_ts.min(b.utc_ms);
                        c.last_ts = c.last_ts.max(b.utc_ms);
                        c.min = c.min.min(b.min);
                        c.max = c.max.max(b.max);
                    }
                    None => {
                        cols[idx] = Some(ColBin {
                            first_ts: b.utc_ms,
                            last_ts: b.utc_ms,
                            min: b.min,
                            max: b.max,
                        });
                    }
                }
            }
        }

        let bridge_gap_ms = max_gap_ms.max((bin_width_ms * 2.0) as i64);
        let mut quads = Vec::with_capacity(target_quads);
        let mut prev_col: Option<ColBin> = None;
        for col_opt in cols {
            let Some(col) = col_opt else {
                prev_col = None;
                continue;
            };
            if let Some(prev) = prev_col
                && col.first_ts - prev.last_ts <= bridge_gap_ms
            {
                let ts0 = prev.last_ts;
                let ts1 = col.last_ts.max(col.first_ts);
                if ts1 > ts0
                    && ((prev.max - prev.min).abs() > 1e-9 || (col.max - col.min).abs() > 1e-9)
                {
                    let t0 = ((ts0 - start_ms) as f64) / 1000.0;
                    let t1 = ((ts1 - start_ms) as f64) / 1000.0;
                    quads.push([[t0, prev.min], [t1, col.min], [t1, col.max], [t0, prev.max]]);
                }
            } else if col.last_ts > col.first_ts && (col.max - col.min).abs() > 1e-9 {
                let t0 = ((col.first_ts - start_ms) as f64) / 1000.0;
                let t1 = ((col.last_ts - start_ms) as f64) / 1000.0;
                quads.push([[t0, col.min], [t1, col.min], [t1, col.max], [t0, col.max]]);
            }
            prev_col = Some(col);
        }
        return quads;
    }

    let step = buckets.len().div_ceil(target_quads).max(1);
    let mut quads = Vec::with_capacity(target_quads.min(buckets.len().saturating_sub(1)));
    for (r_start, r_end) in runs {
        let run = &buckets[r_start..r_end];
        let mut aggregated: Vec<(i64, f64, f64)> = Vec::with_capacity(run.len().div_ceil(step) + 1);
        for chunk in run.chunks(step) {
            let mut c_min = f64::INFINITY;
            let mut c_max = f64::NEG_INFINITY;
            for b in chunk {
                c_min = c_min.min(b.min);
                c_max = c_max.max(b.max);
            }
            aggregated.push((chunk[0].utc_ms, c_min, c_max));
        }
        if let Some(last) = run.last()
            && aggregated
                .last()
                .is_none_or(|&(ts, _, _)| ts != last.utc_ms)
        {
            aggregated.push((last.utc_ms, last.min, last.max));
        }

        for pair in aggregated.windows(2) {
            let (ts0, min0, max0) = pair[0];
            let (ts1, min1, max1) = pair[1];
            if ts1 <= ts0 {
                continue;
            }
            if (max0 - min0).abs() <= 1e-9 && (max1 - min1).abs() <= 1e-9 {
                continue;
            }
            let t0 = ((ts0 - start_ms) as f64) / 1000.0;
            let t1 = ((ts1 - start_ms) as f64) / 1000.0;
            quads.push([[t0, min0], [t1, min1], [t1, max1], [t0, max0]]);
        }
    }
    quads
}

fn interpolate_distance_at_ms(
    timestamps_ms: &[i64],
    distances_m: &[f64],
    target_ms: i64,
) -> Option<f64> {
    if timestamps_ms.is_empty() || timestamps_ms.len() != distances_m.len() {
        return None;
    }
    let idx = timestamps_ms.partition_point(|&t| t <= target_ms);
    if idx == 0 {
        return distances_m.first().copied();
    }
    if idx >= timestamps_ms.len() {
        return distances_m.last().copied();
    }
    let t0 = timestamps_ms[idx - 1];
    let t1 = timestamps_ms[idx];
    let d0 = distances_m[idx - 1];
    let d1 = distances_m[idx];
    if t1 <= t0 {
        return Some(d1);
    }
    let alpha = ((target_ms - t0) as f64) / ((t1 - t0) as f64);
    Some(d0 + alpha.clamp(0.0, 1.0) * (d1 - d0))
}

fn interpolate_ms_at_distance(
    timestamps_ms: &[i64],
    distances_m: &[f64],
    target_d: f64,
) -> Option<i64> {
    if timestamps_ms.is_empty() || timestamps_ms.len() != distances_m.len() {
        return None;
    }
    let idx = distances_m.partition_point(|&d| d <= target_d);
    if idx == 0 {
        return timestamps_ms.first().copied();
    }
    if idx >= distances_m.len() {
        return timestamps_ms.last().copied();
    }
    let d0 = distances_m[idx - 1];
    let d1 = distances_m[idx];
    let t0 = timestamps_ms[idx - 1];
    let t1 = timestamps_ms[idx];
    if (d1 - d0).abs() < 1e-9 {
        return Some(t1);
    }
    let alpha = ((target_d - d0) / (d1 - d0)).clamp(0.0, 1.0);
    Some(t0 + (((t1 - t0) as f64) * alpha).round() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floating_legend_toggle_and_interactions_stay_out_of_plot_navigation() {
        use eframe::egui::{self, Event, Modifiers, PointerButton};

        fn frame(
            ctx: &egui::Context,
            scope: &mut Scope,
            router: &daqcore::router::VirtualTimelineRouter,
            events: Vec<Event>,
        ) -> egui::FullOutput {
            let view = workspace_view::WorkspaceDataView::new(router);
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900.0, 500.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let _ = scope.show(ui, &view);
                    });
                },
            );
            assert_eq!(
                view.requested_setpoint_utc_ms(),
                None,
                "Legend clicks cannot scrub"
            );
            assert_eq!(
                view.requested_pan_delta_ms(),
                None,
                "Legend drags cannot pan"
            );
            assert_eq!(view.requested_zoom(), None, "Legend scrolling cannot zoom");
            output
        }
        fn find(output: &egui::FullOutput, label: &str) -> Option<egui::Pos2> {
            output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == label => {
                    let center = text.pos + text.galley.size() * 0.5;
                    shape.clip_rect.contains(center).then_some(center)
                }
                _ => None,
            })
        }
        fn click(
            ctx: &egui::Context,
            scope: &mut Scope,
            router: &daqcore::router::VirtualTimelineRouter,
            pos: egui::Pos2,
        ) -> egui::FullOutput {
            frame(ctx, scope, router, vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                frame(
                    ctx,
                    scope,
                    router,
                    vec![Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    }],
                );
            }
            frame(ctx, scope, router, vec![])
        }

        let ctx = egui::Context::default();
        ui::theme::store_theme(&ctx, ui::theme::ThemeSelection::default().get_colors());
        let router = daqcore::router::VirtualTimelineRouter::live(
            daqcore::time::Time::from_unix_millis(100_000),
            30.0,
        )
        .unwrap();
        let mut scope = Scope::new_multi(
            1,
            "Legend test",
            (0..20)
                .map(|index| {
                    (
                        format!("message.signal_{index}"),
                        format!("Channel {index}"),
                        "V".to_owned(),
                    )
                })
                .collect(),
        );
        assert!(
            !scope.show_legend,
            "Floating legend is off by default so keys live in the top toolbar strip"
        );
        let initial = frame(&ctx, &mut scope, &router, vec![]);
        let first_key = find(&initial, "Channel 0").expect("First toolbar key");
        let last_visible_key = find(&initial, "Channel 6").expect("Later toolbar key");
        assert_eq!(
            first_key.y, last_visible_key.y,
            "Toolbar keys stay on one row"
        );
        assert!(
            find(&initial, "Channel 19").is_none(),
            "Overflow is summarized"
        );
        let toggle = egui::pos2(20.0, 17.0);
        // Click toggle to open the floating legend overlay
        let output = click(&ctx, &mut scope, &router, toggle);
        assert!(scope.show_legend);
        assert!(find(&output, "Legend").is_none(), "The toggle is icon only");
        let entry = find(&output, "Channel 0").expect("Floating legend is visible");
        assert!(
            entry.x < 450.0 && entry.y > 250.0,
            "Floating legend belongs at the bottom left"
        );
        let panel = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect)
                    if rect.rect.width() >= 150.0
                        && rect.rect.width() <= 330.0
                        && rect.rect.height() <= 190.0
                        && rect.rect.contains(entry) =>
                {
                    Some(rect.rect)
                }
                _ => None,
            })
            .expect("Legend panel");
        let eye = egui::pos2(panel.right() - 15.0, entry.y);
        let key = scope.cached_data.as_ref().unwrap().key.clone();
        let colors: Vec<_> = scope.channels.iter().map(|channel| channel.color).collect();
        click(&ctx, &mut scope, &router, eye);
        assert!(scope.hidden_channels.contains("message.signal_0"));
        assert_eq!(
            scope.channels.len(),
            20,
            "Hiding does not remove the signal"
        );
        assert!(
            !egui::Popup::is_any_open(&ctx),
            "The eye does not open channel details"
        );
        click(&ctx, &mut scope, &router, eye);
        assert!(!scope.hidden_channels.contains("message.signal_0"));
        assert_eq!(scope.cached_data.as_ref().unwrap().key, key);
        assert_eq!(
            scope
                .channels
                .iter()
                .map(|channel| channel.color)
                .collect::<Vec<_>>(),
            colors
        );
        assert!(
            find(&output, "Channel 19").is_none(),
            "Long legends scroll instead of growing"
        );
        frame(
            &ctx,
            &mut scope,
            &router,
            vec![
                Event::PointerMoved(entry),
                Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, -20.0),
                    modifiers: Modifiers::NONE,
                },
            ],
        );
        frame(
            &ctx,
            &mut scope,
            &router,
            vec![Event::PointerButton {
                pos: entry,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            }],
        );
        let dragged = entry - egui::vec2(60.0, 0.0);
        frame(
            &ctx,
            &mut scope,
            &router,
            vec![Event::PointerMoved(dragged)],
        );
        frame(
            &ctx,
            &mut scope,
            &router,
            vec![Event::PointerButton {
                pos: dragged,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            }],
        );
        // Toggling the overlay switches back to the inline toolbar strip and back to floating without losing scroll position.
        let _output = click(&ctx, &mut scope, &router, toggle);
        assert!(!scope.show_legend);
        let output = click(&ctx, &mut scope, &router, toggle);
        assert!(scope.show_legend);
        let entry = find(&output, "Channel 0")
            .or_else(|| find(&output, "message.signal_1"))
            .expect("Visible legend row");
        frame(&ctx, &mut scope, &router, vec![Event::PointerMoved(entry)]);
        for pressed in [true, false] {
            frame(
                &ctx,
                &mut scope,
                &router,
                vec![Event::PointerButton {
                    pos: entry,
                    button: PointerButton::Secondary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }],
            );
        }
        let output = frame(&ctx, &mut scope, &router, vec![]);
        let remove = find(&output, "Remove signal").expect("Channel details popup");
        click(&ctx, &mut scope, &router, remove);
        assert_eq!(scope.channels.len(), 19);
    }

    #[test]
    fn unit_axis_transform_roundtrips_physical_values() {
        let tf = UnitAxisTransform::from_ranges(200.0, 400.0, -50.0, 150.0);
        assert!((tf.phys_to_plot(-50.0) - 200.0).abs() < 1e-9);
        assert!((tf.phys_to_plot(150.0) - 400.0).abs() < 1e-9);
        assert!((tf.plot_to_phys(300.0) - 50.0).abs() < 1e-9);
    }

    #[test]
    fn build_envelope_quads_splits_across_gaps_and_preserves_convex_bounds() {
        let buckets = vec![
            daqcore::router::EnvelopePoint {
                utc_ms: 1_000,
                min: 10.0,
                max: 14.0,
                mean: 12.0,
            },
            daqcore::router::EnvelopePoint {
                utc_ms: 1_100,
                min: 11.0,
                max: 15.0,
                mean: 13.0,
            },
            // Large gap > 500 ms
            daqcore::router::EnvelopePoint {
                utc_ms: 5_000,
                min: 8.0,
                max: 12.0,
                mean: 10.0,
            },
            daqcore::router::EnvelopePoint {
                utc_ms: 5_100,
                min: 9.0,
                max: 13.0,
                mean: 11.0,
            },
        ];
        let quads = build_envelope_quads(&buckets, 1_000, 500, 800);
        assert_eq!(quads.len(), 2);
        assert_eq!(quads[0][0], [0.0, 10.0]);
        assert_eq!(quads[0][2], [0.1, 15.0]);
        assert_eq!(quads[1][0], [4.0, 8.0]);
        assert_eq!(quads[1][2], [4.1, 13.0]);
    }

    #[test]
    fn build_envelope_quads_bounds_count_across_many_gaps() {
        // Simulate 1,500 short runs separated by 10-second gaps (like multi-day gapped signals).
        let mut buckets = Vec::with_capacity(3_000);
        for run in 0..1_500_i64 {
            let base = run * 10_000;
            buckets.push(daqcore::router::EnvelopePoint {
                utc_ms: base,
                min: 20.0,
                max: 35.0,
                mean: 27.5,
            });
            buckets.push(daqcore::router::EnvelopePoint {
                utc_ms: base + 1_000,
                min: 21.0,
                max: 36.0,
                mean: 28.5,
            });
        }
        let quads = build_envelope_quads(&buckets, 0, 3_000, 800);
        assert!(
            quads.len() <= 240,
            "expected quads strictly bounded by target_quads (<= 240), got {}",
            quads.len()
        );
        assert!(!quads.is_empty());
    }

    #[test]
    fn multi_channel_scope_renders_multi_unit_axes_and_distance_modes() {
        let t0 = daqcore::time::Time::from_unix_millis(1_794_500_000_000);
        let router = daqcore::router::VirtualTimelineRouter::live(t0, 30.0).expect("live router");
        let mut scope = Scope::new_multi(
            1,
            "Scope: Battery Overview",
            vec![
                (
                    "pack_stats.pack_voltage".to_owned(),
                    "Pack Voltage".to_owned(),
                    "V".to_owned(),
                ),
                (
                    "pack_stats.pack_current".to_owned(),
                    "Pack Current".to_owned(),
                    "A".to_owned(),
                ),
                (
                    "battery.power_kw".to_owned(),
                    "Pack Power".to_owned(),
                    "kW".to_owned(),
                ),
            ],
        );
        assert_eq!(scope.channels().len(), 3);

        let ctx = eframe::egui::Context::default();
        ui::theme::store_theme(&ctx, ui::theme::ThemeSelection::default().get_colors());

        for mode in [
            ScopeXAxisMode::UtcTime,
            ScopeXAxisMode::ElapsedTime,
            ScopeXAxisMode::TrackDistance,
        ] {
            scope.x_axis_mode = mode;
            let view = workspace_view::WorkspaceDataView::with_hover(
                &router,
                Some(t0.unix_millis() - 5_000),
                Some(50.0),
            );
            let raw_input = eframe::egui::RawInput {
                screen_rect: Some(eframe::egui::Rect::from_min_size(
                    eframe::egui::Pos2::ZERO,
                    eframe::egui::vec2(900.0, 500.0),
                )),
                ..Default::default()
            };
            let _ = ctx.run(raw_input, |ctx| {
                eframe::egui::CentralPanel::default().show(ctx, |ui| {
                    let _ = scope.show(ui, &view);
                });
            });
        }
    }

    #[test]
    fn low_rate_2hz_signal_does_not_break_when_zoomed_in() {
        use daqcore::frame::{FrameKind, ParsedFrame};
        use daqcore::superdbc::database::Database;

        let db_json = r#"{
          "content_hash": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
          "versions": { "schema_version": "1.1", "hash": "test_2hz" },
          "buses": {
            "VCAN": {
              "bus_id": 0,
              "baud_rate": 500000,
              "nodes": [],
              "messages": [
                {
                  "id": 513,
                  "is_extended_id": false,
                  "message_name": "INVA_INFO",
                  "transmitter": "INVERTER_A",
                  "receivers": ["MAIN_MODULE"],
                  "length_bytes": 4,
                  "nominal_period_ms": 500,
                  "priority": 2,
                  "description": "",
                  "signals": [
                    {
                      "signal_name": "AMK_DCBusVoltage",
                      "description": "",
                      "data_type": "unsigned",
                      "raw_type": "unsigned",
                      "start_bit": 0,
                      "bit_length": 16,
                      "byte_order": "little_endian",
                      "scale": 0.1,
                      "offset": 0.0,
                      "limits": null,
                      "unit": "V",
                      "choices": null,
                      "display_format": null
                    }
                  ]
                }
              ]
            }
          }
        }"#;
        let db = Database::from_json(db_json).expect("parse test db");

        let base_ms = 1_788_719_789_000;
        let mut router = daqcore::router::VirtualTimelineRouter::live(
            daqcore::time::Time::from_unix_millis(base_ms + 5_000),
            5.0,
        )
        .expect("live router");

        // Push a 2 Hz signal (500 ms nominal period) for 10 seconds
        for i in 0..=20 {
            let ts = base_ms + i * 500;
            let payload = db
                .encode(0, 513, &[("AMK_DCBusVoltage", 520.0 + (i as f64) * 0.5)])
                .expect("encode frame");
            let decoded = db.decode(0, 513, &payload).ok();
            router.ingest_frame(ParsedFrame {
                timestamp: daqcore::time::Time::from_unix_millis(ts),
                bus_id: 0,
                kind: FrameKind::Data,
                dlc: payload.len() as u8,
                identity: 513,
                raw_bytes: payload,
                decoded,
            });
        }

        let base_staleness = router.formula_engine().max_staleness_ms();
        let ch_gap = channel_max_gap_ms(&router, "INVA_INFO.AMK_DCBusVoltage", base_staleness);
        assert_eq!(ch_gap, 1_500);

        let full_res = router.query_signal(
            "INVA_INFO.AMK_DCBusVoltage",
            base_ms..=(base_ms + 5_000),
            daqcore::router::Resolution::FullRes,
        );
        let (pts, _) = series_to_points_and_bands(&full_res, base_ms, ch_gap, 800);
        // Must have NO NaN gap breaks between consecutive 500 ms samples!
        assert!(pts.len() >= 10);
        assert!(
            pts.iter().all(|p| p[0].is_finite() && p[1].is_finite()),
            "2 Hz signal must not have NaN breaks at FullRes: {pts:?}"
        );

        // Verify that an Overview1Hz (1,000 ms bucket) fallback series passed with a
        // `< 900s` window `max_gap_ms = 500 ms` ALSO adapts and does not break into NaNs
        let fallback_1hz = daqcore::router::SignalSeries::Envelope(
            (0..10)
                .map(|i| daqcore::router::EnvelopePoint {
                    utc_ms: base_ms + i * 1_000,
                    min: 500.0,
                    max: 540.0,
                    mean: 520.0 + i as f64,
                })
                .collect(),
        );
        let (fb_pts, fb_quads) = series_to_points_and_bands(&fallback_1hz, base_ms, 500, 800);
        assert_eq!(fb_pts.len(), 10);
        assert!(
            fb_pts.iter().all(|p| p[0].is_finite() && p[1].is_finite()),
            "1 Hz fallback envelope must not have NaN breaks when window < 900s: {fb_pts:?}"
        );
        assert_eq!(fb_quads.len(), 9);
    }

    #[test]
    fn bursty_thermal_and_slow_oil_temp_series_connect_while_real_outages_break() {
        let base_ms = 1_778_454_117_000_i64;
        // Bursty 2 Hz thermal signal (500 ms bursts with 4.0–4.5 s gaps) plus a real 20 s outage
        let bursty = daqcore::router::SignalSeries::Exact {
            timestamps_ms: vec![
                base_ms,
                base_ms + 500,
                base_ms + 4_500,
                base_ms + 5_000,
                base_ms + 9_500,
                base_ms + 10_000,
                base_ms + 30_000,
                base_ms + 30_500,
            ],
            values: vec![49.0, 49.2, 50.0, 50.2, 51.0, 51.2, 55.0, 55.1],
        };
        let (pts, _) = series_to_points_and_bands(&bursty, base_ms, 1_500, 800);
        // Exactly one NaN break should exist — across the 20 s outage, NOT the 4.0–4.5 s bursts
        let nan_count = pts.iter().filter(|p| !p[1].is_finite()).count();
        assert_eq!(
            nan_count, 1,
            "expected exactly 1 NaN break across the 20 s outage, got {nan_count}: {pts:?}"
        );

        // Clean 0.25 Hz oil temperature signal (4,000 ms cadence) with FullRes base_gap = 250 ms
        let oil = daqcore::router::SignalSeries::Exact {
            timestamps_ms: (0..6).map(|i| base_ms + i * 4_000).collect(),
            values: vec![60.0, 60.5, 61.0, 61.5, 62.0, 62.5],
        };
        let (oil_pts, _) = series_to_points_and_bands(&oil, base_ms, 250, 800);
        assert_eq!(oil_pts.len(), 6);
        assert!(
            oil_pts.iter().all(|p| p[0].is_finite() && p[1].is_finite()),
            "0.25 Hz oil temp trace must not break into NaNs: {oil_pts:?}"
        );
    }

    #[test]
    fn section_stats_computes_rms_std_dev_and_delta_accurately() {
        // Values [-2, 0, 2, 4]: mean = 1.0, sum_sq = 4+0+4+16 = 24 -> rms = sqrt(6)
        // variance = ((9+1+1+9)/4) = 5.0 -> std_dev = sqrt(5)
        let ts = [0, 100, 200, 300];
        let vals = [-2.0, 0.0, 2.0, 4.0];
        let st = compute_section_stats(&ts, &vals).expect("stats");
        assert_eq!(st.count, 4);
        assert!((st.avg - 1.0).abs() < 1e-9);
        assert!((st.rms - 6.0_f64.sqrt()).abs() < 1e-9);
        assert!((st.std_dev - 5.0_f64.sqrt()).abs() < 1e-9);
        assert!((st.delta - 6.0).abs() < 1e-9);
        assert!((st.sum - 4.0).abs() < 1e-9);
    }

    #[test]
    fn lap_delta_helpers_and_reference_line_serde_roundtrip() {
        assert!(is_lap_delta_signal(LAP_TIME_DELTA_SIGNAL));
        assert!(is_lap_delta_signal(LAP_VEL_DELTA_SIGNAL));
        assert!(is_lap_delta_signal(LAP_ENERGY_DELTA_SIGNAL));
        assert!(!is_lap_delta_signal("battery.power_kw"));
        assert_eq!(lap_delta_unit(LAP_TIME_DELTA_SIGNAL), Some("s"));
        assert_eq!(lap_delta_unit(LAP_VEL_DELTA_SIGNAL), Some("m/s"));
        assert_eq!(lap_delta_unit(LAP_ENERGY_DELTA_SIGNAL), Some("Wh"));

        let mut cfg = ui::scope_settings::ScopeConfig::default();
        cfg.reference_lines
            .push(ui::scope_settings::ReferenceLineSpec {
                value: 80.0,
                label: "80 kW Limit".to_owned(),
                color_rgb: [239, 68, 68],
                unit: "kW".to_owned(),
            });
        let json = serde_json::to_string(&cfg).expect("serialize");
        let parsed: ui::scope_settings::ScopeConfig =
            serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed.reference_lines.len(), 1);
        assert_eq!(parsed.reference_lines[0].label, "80 kW Limit");
        assert!((parsed.reference_lines[0].value - 80.0).abs() < 1e-9);
    }

    #[test]
    fn track_distance_comparison_mode_populates_lookups_and_scrubs_playhead() {
        use daqcore::{
            frame::{FrameKind, ParsedFrame},
            superdbc::database::Database,
        };
        use eframe::egui::{self, Event, Modifiers, PointerButton};

        let db_json = r#"{
          "content_hash": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
          "versions": { "schema_version": "1.1", "hash": "test_dist_cmp" },
          "buses": {
            "VCAN": {
              "bus_id": 0,
              "baud_rate": 500000,
              "nodes": [],
              "messages": [
                {
                  "id": 256,
                  "is_extended_id": false,
                  "message_name": "gps_speed_heading",
                  "transmitter": "GPS",
                  "receivers": ["MAIN_MODULE"],
                  "length_bytes": 4,
                  "nominal_period_ms": 100,
                  "priority": 2,
                  "description": "",
                  "signals": [
                    {
                      "signal_name": "gps_speed",
                      "description": "",
                      "data_type": "unsigned",
                      "raw_type": "unsigned",
                      "start_bit": 0,
                      "bit_length": 16,
                      "byte_order": "little_endian",
                      "scale": 0.1,
                      "offset": 0.0,
                      "limits": null,
                      "unit": "m/s",
                      "choices": null,
                      "display_format": null
                    }
                  ]
                }
              ]
            }
          }
        }"#;
        let db = Database::from_json(db_json).expect("parse test db");
        let base_ms = 1_788_719_700_000;
        let mut router = daqcore::router::VirtualTimelineRouter::live(
            daqcore::time::Time::from_unix_millis(base_ms + 30_000),
            30.0,
        )
        .expect("live router");

        // Ingest 30 seconds of 10 m/s speed samples
        for i in 0..=300 {
            let ts = base_ms + i * 100;
            let payload = db
                .encode(0, 256, &[("gps_speed", 10.0)])
                .expect("encode speed");
            let decoded = db.decode(0, 256, &payload).ok();
            router.ingest_frame(ParsedFrame {
                timestamp: daqcore::time::Time::from_unix_millis(ts),
                bus_id: 0,
                kind: FrameKind::Data,
                dlc: payload.len() as u8,
                identity: 256,
                raw_bytes: payload,
                decoded,
            });
        }

        // Add two 10s lap annotations and enable comparison mode
        let lap1 = daqcore::storage::Annotation {
            id: "auto_lap_1".to_owned(),
            track_day_id: "day".to_owned(),
            start_utc_ms: base_ms,
            end_utc_ms: Some(base_ms + 10_000),
            name: "Lap 1".to_owned(),
            category: "lap".to_owned(),
            notes: String::new(),
            color: "#0ea5e9".to_owned(),
            author: "test".to_owned(),
            source: "auto".to_owned(),
            updated_at_ms: base_ms,
            deleted: false,
        };
        let lap2 = daqcore::storage::Annotation {
            id: "auto_lap_2".to_owned(),
            track_day_id: "day".to_owned(),
            start_utc_ms: base_ms + 12_000,
            end_utc_ms: Some(base_ms + 22_000),
            name: "Lap 2".to_owned(),
            category: "lap".to_owned(),
            notes: String::new(),
            color: "#10b981".to_owned(),
            author: "test".to_owned(),
            source: "auto".to_owned(),
            updated_at_ms: base_ms,
            deleted: false,
        };
        let _ = router.upsert_annotation(&lap1);
        let _ = router.upsert_annotation(&lap2);
        router.timeline_mut().toggle_comparison_annotation(
            lap1.id.clone(),
            lap1.start_utc_ms,
            lap1.end_utc_ms,
        );
        router.timeline_mut().toggle_comparison_annotation(
            lap2.id.clone(),
            lap2.start_utc_ms,
            lap2.end_utc_ms,
        );
        router
            .timeline_mut()
            .set_setpoint(daqcore::time::Time::from_unix_millis(base_ms + 4_000));

        // Even a virtual lap-delta-only scope must populate `primary_distance_lookup`
        // and `comparison_distance_lookups` and allow click-to-scrub in TrackDistance mode.
        let mut delta_scope = Scope::new_multi(
            1,
            "Lap Time Delta vs Distance",
            vec![(
                "lap.time_delta_s".to_owned(),
                "time_delta_s".to_owned(),
                "s".to_owned(),
            )],
        );
        delta_scope.x_axis_mode = ScopeXAxisMode::TrackDistance;
        delta_scope.speed_signal_id = "gps_speed_heading.gps_speed".to_owned();

        let ctx = egui::Context::default();
        ui::theme::store_theme(&ctx, ui::theme::ThemeSelection::default().get_colors());

        let view = workspace_view::WorkspaceDataView::new(&router);
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 300.0),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let _ = delta_scope.show(ui, &view);
                });
            },
        );

        let cached = delta_scope.cached_data.as_ref().expect("cached scope data");
        assert!(
            cached.primary_distance_lookup.is_some(),
            "Lap delta scope must populate primary_distance_lookup in TrackDistance compare mode"
        );
        assert_eq!(cached.comparison_distance_lookups.len(), 2);
        // Single-channel comparison scope uses unified Color-by-Lap palette
        assert_eq!(cached.mapped_traces.len(), 2);
        assert_eq!(
            cached.mapped_traces[0].color,
            crate::workspace::lap_compare_color(0)
        );
        assert_eq!(
            cached.mapped_traces[1].color,
            crate::workspace::lap_compare_color(1)
        );

        let frame = delta_scope.plot_frames[0];
        let click_pos = frame.center();
        let mut scrubbed_ms = None;
        for events in [
            vec![Event::PointerMoved(click_pos)],
            vec![Event::PointerButton {
                pos: click_pos,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            }],
            vec![Event::PointerButton {
                pos: click_pos,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            }],
        ] {
            let step_view = workspace_view::WorkspaceDataView::new(&router);
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800.0, 300.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let _ = delta_scope.show(ui, &step_view);
                    });
                },
            );
            if let Some(req) = step_view.requested_setpoint_utc_ms() {
                scrubbed_ms = Some(req);
            }
        }
        let target_ms = scrubbed_ms.expect("clicking distance comparison scope scrubs playhead");
        assert!(
            target_ms >= base_ms + 3_000 && target_ms <= base_ms + 7_000,
            "expected scrubbed timestamp near mid-lap, got {target_ms} (base={base_ms})"
        );

        // Right-click box-zoom in TrackDistance comparison mode requests shared corner distance window
        let p_lo = egui::pos2(frame.left() + frame.width() * 0.25, frame.center().y);
        let p_hi = egui::pos2(frame.left() + frame.width() * 0.75, frame.center().y);
        let mut zoomed_win = None;
        for events in [
            vec![Event::PointerMoved(p_lo)],
            vec![Event::PointerButton {
                pos: p_lo,
                button: PointerButton::Secondary,
                pressed: true,
                modifiers: Modifiers::NONE,
            }],
            vec![Event::PointerMoved(p_hi)],
            vec![Event::PointerButton {
                pos: p_hi,
                button: PointerButton::Secondary,
                pressed: false,
                modifiers: Modifiers::NONE,
            }],
        ] {
            let step_view = workspace_view::WorkspaceDataView::new(&router);
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800.0, 300.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let _ = delta_scope.show(ui, &step_view);
                    });
                },
            );
            if let Some(req) = step_view.requested_comparison_distance_window() {
                zoomed_win = req;
            }
        }
        let (d_lo, d_hi) = zoomed_win.expect("right-drag zooms shared comparison distance window");
        assert!(
            (15.0..=35.0).contains(&d_lo) && (65.0..=85.0).contains(&d_hi),
            "expected zoomed distance window near (25..75m), got ({d_lo:.1}..{d_hi:.1}m)"
        );
    }
}
