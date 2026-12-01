use crate::{ui, workspace_view};
use std::{cell::Cell, rc::Rc};

const DEFAULT_CENTER_LAT: f64 = 40.4344;
const DEFAULT_CENTER_LON: f64 = -86.9183;
const EARTH_RADIUS_METERS: f64 = 6_371_008.8;
const DEFAULT_MAX_DISTANCE_METERS: f64 = 500.0;
const MAX_OVERVIEW_BUCKET_SPAN_DEG: f64 = 0.01;
const MAX_GPS_STEP_SPEED_MPS: f64 = 80.0;
const MAX_CONTIGUOUS_GAP_MS: i64 = 2_500;
const MAX_CONTIGUOUS_STEP_METERS: f64 = 50.0;
const GPS_FULL_RES_THRESHOLD_MS: i64 = 5 * 60 * 1_000;
const GPS_OVERVIEW_10HZ_THRESHOLD_MS: i64 = 30 * 60 * 1_000;
const MAX_TRAIL_POINTS: usize = 2_048;
const TRAIL_COLOR_BINS: usize = 16;
const TRAIL_AGE_BINS: usize = 8;

const QUICK_COLOR_CHANNELS: &[(&str, &str, &str)] = &[
    ("Speed", "gps_speed_heading.gps_speed", "m/s"),
    ("Long G", "IMU_acceleration.X_axis", "g"),
    ("Lat G", "IMU_acceleration.Y_axis", "g"),
    ("Comb G", "vd.total_accel_g", "g"),
    ("Yaw Rate", "IMU_angular_rate.Z_axis", "deg/s"),
    ("Understeer", "vd.understeer_deg", "deg"),
    ("Throttle", "pedals.throttle", "%"),
    ("Brake", "brakes.pressure_psi", "psi"),
    ("Pack kW", "battery.power_kw", "kW"),
    ("Eff %", "powertrain.efficiency_pct", "%"),
];

// Satellite imagery tile source
// <https://www.arcgis.com/home/item.html?id=10df2279f9684e4a9f6a7f08febac2a9>
struct EsriWorldImagery;

impl walkers::sources::TileSource for EsriWorldImagery {
    fn tile_url(&self, tile_id: walkers::TileId) -> String {
        format!(
            "https://server.arcgisonline.com/ArcGIS/rest/services/World_Imagery/MapServer/tile/{}/{}/{}",
            tile_id.zoom, tile_id.y, tile_id.x
        )
    }

    fn attribution(&self) -> walkers::sources::Attribution {
        walkers::sources::Attribution {
            text: "Esri, Maxar, Earthstar Geographics, and the GIS User Community",
            url: "https://www.esri.com/en-us/legal/copyright-trademarks",
            logo_light: None,
            logo_dark: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GpsCacheKey {
    start_ms: i64,
    end_ms: i64,
    resolution: daqcore::router::Resolution,
    staleness_ms: i64,
    max_distance_meters_bits: u64,
    overlay_signal: Option<String>,
    comparison_keys: Vec<(i64, i64, String)>,
    data_revision: u64,
}

#[derive(Clone, Copy)]
struct BaseTrailPoint {
    utc_ms: i64,
    distance_m: f64,
    position: walkers::Position,
    norm_val: Option<f32>,
    gap_before: bool,
}

#[derive(Clone)]
struct ComparedLapTrail {
    color: eframe::egui::Color32,
    points: Rc<[(walkers::Position, f64, bool)]>, // (pos, distance_m, gap_before)
}

struct CachedGpsData {
    key: GpsCacheKey,
    gps_points: Vec<(i64, f64, f64)>,
    gps_distances_m: Vec<f64>,
    track_center: Option<walkers::Position>,
    overlay_samples: Vec<(i64, f64)>,
    overlay_min_max: Option<(f64, f64)>,
    base_trail: Rc<[BaseTrailPoint]>,
    comparison_trails: Vec<ComparedLapTrail>,
}

pub struct GpsPlot {
    pub title: String,
    instance_num: usize,
    tiles: Option<walkers::HttpTiles>,
    map_memory: walkers::MapMemory,
    overlay_signal: Option<(String, String)>,
    color_by_lap: bool,
    max_distance_meters: f64,
    start_finish_gate: Option<daqcore::analysis::StartFinishGate>,
    show_picker: bool,
    search_query: String,
    cached_data: Option<CachedGpsData>,
}

impl GpsPlot {
    pub fn new(instance: usize) -> Self {
        Self {
            title: format!("GPS Plot #{instance}"),
            instance_num: instance,
            tiles: None,
            map_memory: walkers::MapMemory::default(),
            overlay_signal: Some(("gps_speed_heading.gps_speed".to_owned(), "m/s".to_owned())),
            color_by_lap: false,
            max_distance_meters: DEFAULT_MAX_DISTANCE_METERS,
            start_finish_gate: None,
            show_picker: false,
            search_query: String::new(),
            cached_data: None,
        }
    }

    pub fn set_overlay_signal(&mut self, signal_id: String, unit: String) {
        self.overlay_signal = Some((signal_id, unit));
        self.show_picker = false;
    }

    pub fn clear_overlay_signal(&mut self) {
        self.overlay_signal = None;
        self.show_picker = false;
    }

    pub fn overlay_signal(&self) -> Option<&(String, String)> {
        self.overlay_signal.as_ref()
    }

    pub fn max_distance_meters(&self) -> f64 {
        self.max_distance_meters
    }

    pub fn set_max_distance_meters(&mut self, meters: f64) {
        if meters.is_finite() && meters >= 10.0 {
            self.max_distance_meters = meters;
        }
    }

    pub fn default_title(&self) -> String {
        format!("GPS Plot #{}", self.instance_num)
    }

    pub fn is_custom_title(&self) -> bool {
        self.title != self.default_title()
    }

    pub fn set_title(&mut self, new_title: String) {
        self.title = new_title;
    }

    pub fn reset_auto_title(&mut self) {
        self.title = self.default_title();
    }

    pub fn show(
        &mut self,
        ui: &mut eframe::egui::Ui,
        view: &workspace_view::WorkspaceDataView<'_>,
        action_queue: &mut Vec<crate::action::AppAction>,
    ) -> egui_tiles::UiResponse {
        let pane_rect = ui.max_rect();
        if let Some(payload) =
            eframe::egui::DragAndDrop::payload::<ui::signal_browser::DraggedSignal>(ui.ctx())
            && ui.rect_contains_pointer(pane_rect)
        {
            ui.painter().rect_stroke(
                pane_rect.shrink(1.0),
                4.0,
                eframe::egui::Stroke::new(2.0_f32, eframe::egui::Color32::from_rgb(80, 190, 255)),
                eframe::egui::StrokeKind::Inside,
            );
            if ui.input(|i| i.pointer.any_released()) {
                self.set_overlay_signal(payload.signal_id(), payload.unit().to_owned());
                let _ = eframe::egui::DragAndDrop::take_payload::<ui::signal_browser::DraggedSignal>(
                    ui.ctx(),
                );
            }
        }

        ui.spacing_mut().item_spacing = eframe::egui::vec2(4.0, 2.0);
        if self.show_picker {
            ui.horizontal_wrapped(|ui| {
                if ui.small_button("⬅ Map").clicked() {
                    self.show_picker = false;
                }
                ui.label(eframe::egui::RichText::new("Quick:").weak().small());
                for &(short_lbl, sig_id, unit) in QUICK_COLOR_CHANNELS {
                    let is_sel = self
                        .overlay_signal
                        .as_ref()
                        .is_some_and(|(id, _)| id == sig_id);
                    if ui
                        .selectable_label(is_sel, sig_id)
                        .on_hover_text(format!("{short_lbl} ({sig_id} [{unit}])"))
                        .clicked()
                    {
                        self.set_overlay_signal(sig_id.to_owned(), unit.to_owned());
                    }
                }
                if ui
                    .selectable_label(self.overlay_signal.is_none(), "Solid (None)")
                    .clicked()
                {
                    self.overlay_signal = None;
                    self.show_picker = false;
                }
            });
            match ui::message_picker::show_signal_picker(
                ui,
                ("gps_signal_picker", self.instance_num),
                "Select color signal:",
                true,
                false,
                &mut self.search_query,
                view,
            ) {
                ui::message_picker::SignalPickerAction::None => {}
                ui::message_picker::SignalPickerAction::Cancelled => {
                    self.show_picker = false;
                }
                ui::message_picker::SignalPickerAction::Picked(picked) => {
                    self.set_overlay_signal(picked.signal_id, picked.unit);
                }
            }
            return egui_tiles::UiResponse::None;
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
        let (start_ms, end_ms) = if comparison_annotations.len() >= 2
            && let Some(ref_end) = comparison_annotations[0].end_utc_ms
            && ref_end > comparison_annotations[0].start_utc_ms
        {
            (comparison_annotations[0].start_utc_ms, ref_end)
        } else {
            (view.timeline.start_utc_ms(), view.timeline.end_utc_ms())
        };
        let window_ms = end_ms.saturating_sub(start_ms);
        let res = gps_resolution_for_span(window_ms);
        let staleness_ms = view.router.formula_engine().max_staleness_ms().max(1_000);
        let comparison_keys: Vec<(i64, i64, String)> = comparison_annotations
            .iter()
            .map(|a| {
                (
                    a.start_utc_ms,
                    a.end_utc_ms.unwrap_or(a.start_utc_ms + 1_000),
                    a.id.clone(),
                )
            })
            .collect();

        let cache_key = GpsCacheKey {
            start_ms,
            end_ms,
            resolution: res,
            staleness_ms,
            max_distance_meters_bits: self.max_distance_meters.to_bits(),
            overlay_signal: self.overlay_signal.as_ref().map(|(id, _)| id.clone()),
            comparison_keys,
            data_revision: view.data_revision(),
        };

        if self.cached_data.as_ref().is_none_or(|c| c.key != cache_key) {
            let lat_series =
                view.query_signal_range("gps_coordinates.latitude", start_ms..=end_ms, res);
            let lon_series =
                view.query_signal_range("gps_coordinates.longitude", start_ms..=end_ms, res);
            let gps_points = filter_and_align_gps_points(
                &lat_series,
                &lon_series,
                staleness_ms,
                Some(self.max_distance_meters),
            );

            let overlay_samples: Vec<(i64, f64)> = if let Some((sig_id, _)) = &self.overlay_signal {
                match view.query_signal_range(sig_id, start_ms..=end_ms, res) {
                    daqcore::router::SignalSeries::Exact {
                        timestamps_ms,
                        values,
                    } => timestamps_ms
                        .into_iter()
                        .zip(values)
                        .filter(|(_, v)| v.is_finite())
                        .collect(),
                    daqcore::router::SignalSeries::Envelope(buckets) => buckets
                        .into_iter()
                        .filter(|b| b.mean.is_finite())
                        .map(|b| (b.utc_ms, b.mean))
                        .collect(),
                }
            } else {
                Vec::new()
            };

            let overlay_min_max = if overlay_samples.is_empty() {
                None
            } else {
                let mut min_v = f64::INFINITY;
                let mut max_v = f64::NEG_INFINITY;
                for &(_, v) in &overlay_samples {
                    min_v = min_v.min(v);
                    max_v = max_v.max(v);
                }
                (min_v.is_finite() && max_v.is_finite()).then_some((min_v, max_v))
            };

            let mut spd_dist = view.query_signal_vs_distance(
                "vd.speed_mps",
                "vd.speed_mps",
                start_ms..=end_ms,
                res,
            );
            if spd_dist.distances_m.is_empty() {
                spd_dist = view.query_signal_vs_distance(
                    "gps_speed_heading.gps_speed",
                    "gps_speed_heading.gps_speed",
                    start_ms..=end_ms,
                    res,
                );
            }
            let mut gps_distances_m: Vec<f64> = Vec::with_capacity(gps_points.len());
            let mut cum_gps_m = 0.0_f64;
            for (i, &(t_ms, lat, lon)) in gps_points.iter().enumerate() {
                if i > 0 {
                    let (_, plat, plon) = gps_points[i - 1];
                    let step = equirectangular_distance_m(plat, plon, lat, lon);
                    if step.is_finite() && step <= MAX_CONTIGUOUS_STEP_METERS {
                        cum_gps_m += step;
                    }
                }
                let d_m = interpolate_distance_at_ms_gps(
                    &spd_dist.timestamps_ms,
                    &spd_dist.distances_m,
                    t_ms,
                )
                .unwrap_or(cum_gps_m);
                gps_distances_m.push(d_m);
            }

            let track_center = if gps_points.is_empty() {
                None
            } else {
                let med_lat = median_f64(gps_points.iter().map(|&(_, lat, _)| lat).collect());
                let med_lon = median_f64(gps_points.iter().map(|&(_, _, lon)| lon).collect());
                med_lat
                    .zip(med_lon)
                    .map(|(lat, lon)| walkers::lon_lat(lon, lat))
            };

            let stride = gps_points.len().div_ceil(MAX_TRAIL_POINTS).max(1);
            let mut base_trail: Vec<BaseTrailPoint> =
                Vec::with_capacity(gps_points.len() / stride + 2);
            let mut prev_trail_fix: Option<(i64, f64, f64)> = None;
            for (idx, &(t_ms, lat, lon)) in gps_points.iter().enumerate().step_by(stride) {
                let d_m = gps_distances_m.get(idx).copied().unwrap_or(0.0);
                let norm_val = overlay_min_max.and_then(|(min_v, max_v)| {
                    let s_idx = overlay_samples
                        .partition_point(|(ts, _)| *ts <= t_ms)
                        .saturating_sub(1);
                    let (_, val) = *overlay_samples.get(s_idx)?;
                    let denom = (max_v - min_v).abs().max(1e-6);
                    Some(((val - min_v) / denom).clamp(0.0, 1.0) as f32)
                });
                let gap_before = prev_trail_fix.is_some_and(|(pt, plat, plon)| {
                    let dt_ms = t_ms.saturating_sub(pt);
                    let step_m = equirectangular_distance_m(plat, plon, lat, lon);
                    dt_ms > MAX_CONTIGUOUS_GAP_MS * (stride as i64)
                        || step_m > MAX_CONTIGUOUS_STEP_METERS * (stride as f64)
                });
                prev_trail_fix = Some((t_ms, lat, lon));
                base_trail.push(BaseTrailPoint {
                    utc_ms: t_ms,
                    distance_m: d_m,
                    position: walkers::lon_lat(lon, lat),
                    norm_val,
                    gap_before,
                });
            }

            if let Some(&(last_t, last_lat, last_lon)) = gps_points.last()
                && base_trail.last().is_none_or(|tp| tp.utc_ms != last_t)
            {
                let last_d = gps_distances_m.last().copied().unwrap_or(0.0);
                let norm_val = base_trail.last().and_then(|tp| tp.norm_val);
                let gap_before = prev_trail_fix.is_some_and(|(pt, plat, plon)| {
                    let dt_ms = last_t.saturating_sub(pt);
                    let step_m = equirectangular_distance_m(plat, plon, last_lat, last_lon);
                    dt_ms > MAX_CONTIGUOUS_GAP_MS || step_m > MAX_CONTIGUOUS_STEP_METERS
                });
                base_trail.push(BaseTrailPoint {
                    utc_ms: last_t,
                    distance_m: last_d,
                    position: walkers::lon_lat(last_lon, last_lat),
                    norm_val,
                    gap_before,
                });
            }

            let mut comparison_trails: Vec<ComparedLapTrail> = Vec::new();
            if comparison_annotations.len() >= 2 {
                for (lap_idx, ann) in comparison_annotations.iter().enumerate() {
                    let ann_start = ann.start_utc_ms;
                    let ann_end = ann
                        .end_utc_ms
                        .unwrap_or(ann.start_utc_ms + 30_000)
                        .max(ann.start_utc_ms + 1_000);
                    let ann_res = gps_resolution_for_span(ann_end - ann_start);
                    let c_lat = view.query_signal_range(
                        "gps_coordinates.latitude",
                        ann_start..=ann_end,
                        ann_res,
                    );
                    let c_lon = view.query_signal_range(
                        "gps_coordinates.longitude",
                        ann_start..=ann_end,
                        ann_res,
                    );
                    let c_pts = filter_and_align_gps_points(
                        &c_lat,
                        &c_lon,
                        staleness_ms,
                        Some(self.max_distance_meters),
                    );
                    if c_pts.is_empty() {
                        continue;
                    }
                    let mut c_spd = view.query_signal_vs_distance(
                        "vd.speed_mps",
                        "vd.speed_mps",
                        ann_start..=ann_end,
                        ann_res,
                    );
                    if c_spd.distances_m.is_empty() {
                        c_spd = view.query_signal_vs_distance(
                            "gps_speed_heading.gps_speed",
                            "gps_speed_heading.gps_speed",
                            ann_start..=ann_end,
                            ann_res,
                        );
                    }
                    let c_stride = c_pts.len().div_ceil(MAX_TRAIL_POINTS / 2).max(1);
                    let mut trail_pts = Vec::with_capacity(c_pts.len() / c_stride + 2);
                    let mut cum_m = 0.0_f64;
                    let mut prev_fix: Option<(i64, f64, f64)> = None;
                    for (i, &(t_ms, lat, lon)) in c_pts.iter().enumerate() {
                        if i > 0 {
                            let (_, plat, plon) = c_pts[i - 1];
                            let step = equirectangular_distance_m(plat, plon, lat, lon);
                            if step.is_finite() && step <= MAX_CONTIGUOUS_STEP_METERS {
                                cum_m += step;
                            }
                        }
                        if i % c_stride != 0 && i + 1 != c_pts.len() {
                            continue;
                        }
                        let d_m = interpolate_distance_at_ms_gps(
                            &c_spd.timestamps_ms,
                            &c_spd.distances_m,
                            t_ms,
                        )
                        .unwrap_or(cum_m);
                        let gap_before = prev_fix.is_some_and(|(pt, plat, plon)| {
                            let dt_ms = t_ms.saturating_sub(pt);
                            let step_m = equirectangular_distance_m(plat, plon, lat, lon);
                            dt_ms > MAX_CONTIGUOUS_GAP_MS * (c_stride as i64)
                                || step_m > MAX_CONTIGUOUS_STEP_METERS * (c_stride as f64)
                        });
                        prev_fix = Some((t_ms, lat, lon));
                        trail_pts.push((walkers::lon_lat(lon, lat), d_m, gap_before));
                    }
                    comparison_trails.push(ComparedLapTrail {
                        color: crate::workspace::lap_compare_color(lap_idx),
                        points: Rc::from(trail_pts),
                    });
                }
            }

            self.cached_data = Some(CachedGpsData {
                key: cache_key,
                gps_points,
                gps_distances_m,
                track_center,
                overlay_samples,
                overlay_min_max,
                base_trail: Rc::from(base_trail),
                comparison_trails,
            });
        }

        let cached = self.cached_data.as_ref().expect("gps cache initialized");
        let gps_points = &cached.gps_points;
        let gps_distances_m = &cached.gps_distances_m;
        let track_center = cached.track_center;
        let overlay_samples = &cached.overlay_samples;
        let overlay_min_max = cached.overlay_min_max;
        let base_trail = Rc::clone(&cached.base_trail);
        let comparison_trails = cached.comparison_trails.clone();
        let has_compare_trails = comparison_trails.len() >= 2;

        let setpoint_ms = view.timeline.setpoint_utc_ms();
        let hover_ms = view.hover_utc_ms();
        let hover_dist_m = view.hover_distance_m();
        let cursor_ms = view.active_cursor_utc_ms();

        let (playhead_fix, playhead_distance_m) =
            find_gps_and_distance_at_or_before(gps_points, gps_distances_m, setpoint_ms)
                .unwrap_or_else(|| (gps_points.last().copied(), gps_distances_m.last().copied()));
        let hover_fix = hover_dist_m
            .and_then(|d| find_gps_at_distance(gps_points, gps_distances_m, d))
            .or_else(|| hover_ms.and_then(|h_ms| find_gps_at_or_before(gps_points, h_ms)));
        let cursor_overlay_val = (!overlay_samples.is_empty()).then(|| {
            let idx = overlay_samples
                .partition_point(|(ts, _)| *ts <= cursor_ms)
                .saturating_sub(1)
                .min(overlay_samples.len() - 1);
            overlay_samples[idx].1
        });

        let fix_summary = if let Some((t_ms, lat, lon)) = hover_fix.or(playhead_fix) {
            format!(
                "Fix: {lat:.6}, {lon:.6} @ {}",
                daqcore::time::Time::from_unix_millis(t_ms).label()
            )
        } else {
            "No GPS fix in active window".to_owned()
        };

        // Single fixed-height non-wrapping header strip: fixed left controls + right-aligned color key
        let mut clear_color = false;
        let mut set_gate_at_playhead = false;
        let mut clear_gate = false;
        let mut detect_laps_clicked = false;
        ui.allocate_ui_with_layout(
            eframe::egui::vec2(ui.available_width(), 22.0),
            eframe::egui::Layout::left_to_right(eframe::egui::Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.style_mut().wrap_mode = Some(eframe::egui::TextWrapMode::Extend);

                let (color_badge, color_tip) = if let Some((sig_id, unit)) = &mut self.overlay_signal
                {
                    let resolved = view.resolve_signal_unit(sig_id);
                    if !resolved.is_empty() {
                        *unit = resolved;
                    }
                    let u_str = if unit.is_empty() {
                        String::new()
                    } else {
                        format!(" {unit}")
                    };
                    let val_line = cursor_overlay_val
                        .map(|v| format!("\nCursor: {v:.2}{u_str}"))
                        .unwrap_or_default();
                    (
                        crate::workspace::short_signal_name(sig_id).to_owned(),
                        format!(
                            "Trajectory Color: {sig_id}{val_line}\n{fix_summary}\nClick to change or drag signal here"
                        ),
                    )
                } else {
                    (
                        "Solid".to_owned(),
                        format!("{fix_summary}\nClick to choose a trajectory color signal"),
                    )
                };

                if ui
                    .selectable_label(
                        self.show_picker,
                        eframe::egui::RichText::new(color_badge).size(10.5),
                    )
                    .on_hover_text(color_tip)
                    .clicked()
                {
                    self.show_picker = !self.show_picker;
                }

                if ui
                    .add_enabled(
                        has_compare_trails,
                        eframe::egui::Button::selectable(
                            has_compare_trails && self.color_by_lap,
                            eframe::egui::RichText::new("By Lap").size(10.5),
                        ),
                    )
                    .on_hover_text(
                        "Color each compared lap's racing line by its lap color vs signal gradient",
                    )
                    .clicked()
                {
                    self.color_by_lap = !self.color_by_lap;
                }

                if ui
                    .add_enabled(
                        self.map_memory.detached().is_some(),
                        eframe::egui::Button::new("Fit").small(),
                    )
                    .on_hover_text("Recenter map camera on vehicle position")
                    .clicked()
                {
                    self.map_memory.follow_my_position();
                }

                eframe::egui::containers::menu::MenuButton::new("…")
                    .config(
                        eframe::egui::containers::menu::MenuConfig::new()
                            .close_behavior(eframe::egui::PopupCloseBehavior::CloseOnClickOutside),
                    )
                    .ui(ui, |ui| {
                        ui.set_min_width(195.0);
                        let default_title = self.default_title();
                        ui.label(eframe::egui::RichText::new("Tab Title").weak().small());
                        ui.horizontal(|ui| {
                            let resp = ui.add(
                                eframe::egui::TextEdit::singleline(&mut self.title)
                                    .desired_width(140.0)
                                    .hint_text("Tab title…"),
                            );
                            if resp.lost_focus() {
                                if self.title.trim().is_empty() {
                                    self.title = default_title.clone();
                                }
                                if ui.input(|i| i.key_pressed(eframe::egui::Key::Enter)) {
                                    ui.close();
                                }
                            }
                            if self.title != default_title
                                && ui
                                    .small_button("Auto")
                                    .on_hover_text("Reset to default GPS title")
                                    .clicked()
                            {
                                self.title = default_title;
                            }
                        });
                        ui.separator();
                        ui.label(eframe::egui::RichText::new(&fix_summary).monospace().small());
                        ui.separator();
                        ui.horizontal(|ui| {
                            ui.label("Outlier Radius:");
                            ui.add(
                                eframe::egui::DragValue::new(&mut self.max_distance_meters)
                                    .range(50.0..=50_000.0)
                                    .speed(10.0)
                                    .suffix(" m"),
                            );
                        });
                        if self.overlay_signal.is_some()
                            && ui.button("Clear Trajectory Color").clicked()
                        {
                            clear_color = true;
                            ui.close();
                        }
                        ui.separator();
                        ui.label(
                            eframe::egui::RichText::new("GPS Lap Detection")
                                .weak()
                                .small(),
                        );
                        if ui
                            .button("Set S/F Gate at Playhead")
                            .on_hover_text("Place a 30m Start/Finish timing line perpendicular to car heading at the playhead")
                            .clicked()
                        {
                            set_gate_at_playhead = true;
                            ui.close();
                        }
                        if ui
                            .button("Detect Laps in Window")
                            .on_hover_text("Detect closed-loop laps using the S/F gate (or auto-infer a gate) and add lap annotations")
                            .clicked()
                        {
                            detect_laps_clicked = true;
                            ui.close();
                        }
                        if self.start_finish_gate.is_some() && ui.button("Clear S/F Gate").clicked()
                        {
                            clear_gate = true;
                            ui.close();
                        }
                    });

                // Right-aligned color scale / lap key (only when space permits so `…` is never overlapped)
                let showing_by_lap = has_compare_trails && self.color_by_lap;
                let min_legend_w = if showing_by_lap { 74.0 } else { 96.0 };
                if ui.available_width() >= min_legend_w {
                    ui.with_layout(
                        eframe::egui::Layout::right_to_left(eframe::egui::Align::Center),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            if showing_by_lap {
                                ui.colored_label(
                                    crate::workspace::lap_compare_color(1),
                                    eframe::egui::RichText::new("■ CMP").small(),
                                );
                                ui.colored_label(
                                    crate::workspace::lap_compare_color(0),
                                    eframe::egui::RichText::new("■ REF").small(),
                                );
                            } else if let (Some((_, unit)), Some((min_v, max_v))) =
                                (&self.overlay_signal, overlay_min_max)
                            {
                                let u_str = unit.as_str();
                                ui.colored_label(
                                    ui::xy_scatter::scalar_to_color(1.0),
                                    eframe::egui::RichText::new(format!("■ {max_v:.1}{u_str}"))
                                        .small(),
                                );
                                ui.colored_label(
                                    ui::xy_scatter::scalar_to_color(0.0),
                                    eframe::egui::RichText::new(format!("■ {min_v:.1}{u_str}"))
                                        .small(),
                                );
                            }
                        },
                    );
                }
            },
        );

        if clear_color {
            self.overlay_signal = None;
            self.show_picker = false;
        }
        if clear_gate {
            self.start_finish_gate = None;
        }
        if set_gate_at_playhead {
            let pts = self
                .cached_data
                .as_ref()
                .map(|c| c.gps_points.as_slice())
                .unwrap_or(&[]);
            self.start_finish_gate = build_gate_at_timestamp(pts, setpoint_ms, 15.0)
                .or_else(|| daqcore::analysis::infer_start_finish_gate(pts, 15.0));
        }
        if detect_laps_clicked {
            if self.start_finish_gate.is_none() {
                let pts = self
                    .cached_data
                    .as_ref()
                    .map(|c| c.gps_points.as_slice())
                    .unwrap_or(&[]);
                self.start_finish_gate = daqcore::analysis::infer_start_finish_gate(pts, 15.0);
            }
            action_queue.push(crate::action::AppAction::DetectLaps {
                gate: self.start_finish_gate,
                range_ms: None,
                auto_compare_best_two: true,
            });
        }

        let center_pos = if view.timeline.is_live() {
            playhead_fix.map(|(_, lat, lon)| walkers::lon_lat(lon, lat))
        } else {
            track_center.or_else(|| playhead_fix.map(|(_, lat, lon)| walkers::lon_lat(lon, lat)))
        }
        .unwrap_or_else(|| walkers::lon_lat(DEFAULT_CENTER_LON, DEFAULT_CENTER_LAT));
        if (playhead_fix.is_some() || track_center.is_some())
            && self.map_memory.detached().is_none()
        {
            self.map_memory.center_at(center_pos);
        }

        let hovered_out = Rc::new(Cell::new(None));
        let clicked_out = Rc::new(Cell::new(None));

        let zoom_distance_window_m = view.comparison_distance_window_m();
        let comparison_playhead_markers: Vec<(walkers::Position, eframe::egui::Color32)> =
            if has_compare_trails && let Some(d_play) = playhead_distance_m {
                comparison_trails
                    .iter()
                    .filter_map(|ct| {
                        let pts = &ct.points;
                        if pts.is_empty() {
                            return None;
                        }
                        let idx = pts
                            .partition_point(|&(_, d, _)| d <= d_play)
                            .saturating_sub(1)
                            .min(pts.len() - 1);
                        Some((pts[idx].0, ct.color))
                    })
                    .collect()
            } else {
                Vec::new()
            };

        let tiles = self
            .tiles
            .get_or_insert_with(|| walkers::HttpTiles::new(EsriWorldImagery, ui.ctx().clone()));
        let _ = self.instance_num;
        ui.add(
            walkers::Map::new(Some(tiles), &mut self.map_memory, center_pos).with_plugin(
                CarTrajectoryPlugin {
                    trail: base_trail,
                    comparison_trails: if has_compare_trails && self.color_by_lap {
                        comparison_trails
                    } else {
                        Vec::new()
                    },
                    comparison_playhead_markers,
                    zoom_distance_window_m,
                    start_ms,
                    setpoint_ms,
                    playhead_pos: playhead_fix.map(|(_, lat, lon)| walkers::lon_lat(lon, lat)),
                    playhead_distance_m,
                    hover_pos: hover_fix.map(|(_, lat, lon)| walkers::lon_lat(lon, lat)),
                    start_finish_gate: self.start_finish_gate,
                    hovered_point: Rc::clone(&hovered_out),
                    clicked_utc_ms: Rc::clone(&clicked_out),
                },
            ),
        );

        if let Some((h_ms, h_dist_m)) = hovered_out.get() {
            view.set_hover_utc_ms(Some(h_ms));
            view.set_hover_distance_m(Some(h_dist_m));
        }
        if let Some(c_ms) = clicked_out.get() {
            view.request_setpoint_utc_ms(c_ms);
        }

        egui_tiles::UiResponse::None
    }
}

/// Choose GPS query resolution from the viewport time span alone (ignoring pane pixel width,
/// since a 2D map's width does not correspond to time).
fn gps_resolution_for_span(span_ms: i64) -> daqcore::router::Resolution {
    let span_ms = span_ms.max(0);
    if span_ms <= GPS_FULL_RES_THRESHOLD_MS {
        daqcore::router::Resolution::FullRes
    } else if span_ms <= GPS_OVERVIEW_10HZ_THRESHOLD_MS {
        daqcore::router::Resolution::Overview10Hz
    } else {
        daqcore::router::Resolution::Overview1Hz
    }
}

/// Sanitize a single GPS coordinate series (`latitude` or `longitude`) BEFORE temporal
/// alignment/interpolation so `(0.0, 0.0)` unlocked fixes and overview buckets spanning
/// lock transitions never pollute adjacent valid fixes via linear interpolation or bucket averaging.
fn sanitize_gps_coordinate_series(
    series: &daqcore::router::SignalSeries,
    max_abs_deg: f64,
) -> daqcore::router::SignalSeries {
    match series {
        daqcore::router::SignalSeries::Exact {
            timestamps_ms,
            values,
        } => {
            let mut clean_ts = Vec::with_capacity(timestamps_ms.len());
            let mut clean_vals = Vec::with_capacity(values.len());
            for (&t, &v) in timestamps_ms.iter().zip(values.iter()) {
                if v.is_finite() && v.abs() > 1e-4 && v.abs() <= max_abs_deg {
                    clean_ts.push(t);
                    clean_vals.push(v);
                }
            }
            daqcore::router::SignalSeries::Exact {
                timestamps_ms: clean_ts,
                values: clean_vals,
            }
        }
        daqcore::router::SignalSeries::Envelope(buckets) => {
            let mut clean_ts = Vec::with_capacity(buckets.len());
            let mut clean_vals = Vec::with_capacity(buckets.len());
            for b in buckets {
                if b.mean.is_finite()
                    && b.min.is_finite()
                    && b.max.is_finite()
                    && b.min.abs() > 1e-4
                    && b.max.abs() > 1e-4
                    && b.mean.abs() > 1e-4
                    && b.max.abs() <= max_abs_deg
                    && b.min.abs() <= max_abs_deg
                    && (b.max - b.min).abs() <= MAX_OVERVIEW_BUCKET_SPAN_DEG
                {
                    clean_ts.push(b.utc_ms);
                    clean_vals.push(b.mean);
                }
            }
            daqcore::router::SignalSeries::Exact {
                timestamps_ms: clean_ts,
                values: clean_vals,
            }
        }
    }
}

fn median_f64(mut values: Vec<f64>) -> Option<f64> {
    values.retain(|v| v.is_finite());
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        Some(values[mid])
    } else {
        Some(0.5 * (values[mid - 1] + values[mid]))
    }
}

fn equirectangular_distance_m(lat0: f64, lon0: f64, lat1: f64, lon1: f64) -> f64 {
    let mean_lat_rad = (0.5 * (lat0 + lat1)).to_radians();
    let lon_scale = (std::f64::consts::PI / 180.0) * EARTH_RADIUS_METERS * mean_lat_rad.cos();
    let lat_scale = (std::f64::consts::PI / 180.0) * EARTH_RADIUS_METERS;
    let east_m = (lon1 - lon0) * lon_scale;
    let north_m = (lat1 - lat0) * lat_scale;
    east_m.hypot(north_m)
}

/// Filter and align `(utc_ms, latitude, longitude)` fixes using `plot_factory`'s coordinate
/// validation and median-origin local tangent plane (`east_m`, `north_m`) radius filter,
/// plus pre-interpolation zero/bucket sanitization and single-sample spike rejection.
pub fn filter_and_align_gps_points(
    lat_series: &daqcore::router::SignalSeries,
    lon_series: &daqcore::router::SignalSeries,
    staleness_ms: i64,
    max_distance_meters: Option<f64>,
) -> Vec<(i64, f64, f64)> {
    let clean_lat = sanitize_gps_coordinate_series(lat_series, 90.0);
    let clean_lon = sanitize_gps_coordinate_series(lon_series, 180.0);
    let aligned_gps = daqcore::analysis::align_xy_pairs(&clean_lat, &clean_lon, staleness_ms);

    let mut candidates: Vec<(i64, f64, f64)> = Vec::with_capacity(aligned_gps.timestamps_ms.len());
    for ((t_ms, lat), lon) in aligned_gps
        .timestamps_ms
        .into_iter()
        .zip(aligned_gps.x_values)
        .zip(aligned_gps.y_values)
    {
        if lat.is_finite()
            && lon.is_finite()
            && (-90.0..=90.0).contains(&lat)
            && (-180.0..=180.0).contains(&lon)
            && lat.abs() > 1e-4
            && lon.abs() > 1e-4
        {
            candidates.push((t_ms, lat, lon));
        }
    }

    if candidates.is_empty() {
        return Vec::new();
    }

    let Some(latitude_origin) = median_f64(candidates.iter().map(|&(_, lat, _)| lat).collect())
    else {
        return Vec::new();
    };
    let Some(longitude_origin) = median_f64(candidates.iter().map(|&(_, _, lon)| lon).collect())
    else {
        return Vec::new();
    };

    let longitude_scale =
        (std::f64::consts::PI / 180.0) * EARTH_RADIUS_METERS * latitude_origin.to_radians().cos();
    let latitude_scale = (std::f64::consts::PI / 180.0) * EARTH_RADIUS_METERS;

    let mut out: Vec<(i64, f64, f64)> = Vec::with_capacity(candidates.len());
    for (t_ms, lat, lon) in candidates {
        if let Some(max_dist_m) = max_distance_meters {
            let east_m = (lon - longitude_origin) * longitude_scale;
            let north_m = (lat - latitude_origin) * latitude_scale;
            if east_m.hypot(north_m) > max_dist_m {
                continue;
            }
        }

        // Reject impossible single-step teleport glitches within a short time interval
        if let Some(&(prev_t, prev_lat, prev_lon)) = out.last() {
            let dt_ms = t_ms.saturating_sub(prev_t);
            if dt_ms > 0 && dt_ms <= MAX_CONTIGUOUS_GAP_MS {
                let step_m = equirectangular_distance_m(prev_lat, prev_lon, lat, lon);
                let dt_s = (dt_ms as f64 / 1000.0).max(0.02);
                if step_m / dt_s > MAX_GPS_STEP_SPEED_MPS {
                    continue;
                }
            }
        }

        out.push((t_ms, lat, lon));
    }

    out
}

fn interpolate_distance_at_ms_gps(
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
    let alpha = ((target_ms - t0) as f64 / (t1 - t0) as f64).clamp(0.0, 1.0);
    Some(d0 + alpha * (d1 - d0))
}

fn find_gps_at_or_before(points: &[(i64, f64, f64)], target_ms: i64) -> Option<(i64, f64, f64)> {
    if points.is_empty() {
        return None;
    }
    let idx = points
        .partition_point(|&(t, _, _)| t <= target_ms)
        .saturating_sub(1)
        .min(points.len() - 1);
    Some(points[idx])
}

#[allow(clippy::type_complexity)]
fn find_gps_and_distance_at_or_before(
    points: &[(i64, f64, f64)],
    distances_m: &[f64],
    target_ms: i64,
) -> Option<(Option<(i64, f64, f64)>, Option<f64>)> {
    if points.is_empty() {
        return None;
    }
    let idx = points
        .partition_point(|&(t, _, _)| t <= target_ms)
        .saturating_sub(1)
        .min(points.len() - 1);
    Some((Some(points[idx]), distances_m.get(idx).copied()))
}

fn find_gps_at_distance(
    points: &[(i64, f64, f64)],
    distances_m: &[f64],
    target_d: f64,
) -> Option<(i64, f64, f64)> {
    if points.is_empty() || distances_m.len() != points.len() {
        return None;
    }
    let idx = distances_m
        .partition_point(|&d| d <= target_d)
        .saturating_sub(1)
        .min(points.len() - 1);
    Some(points[idx])
}

struct CarTrajectoryPlugin {
    trail: Rc<[BaseTrailPoint]>,
    comparison_trails: Vec<ComparedLapTrail>,
    comparison_playhead_markers: Vec<(walkers::Position, eframe::egui::Color32)>,
    zoom_distance_window_m: Option<(f64, f64)>,
    start_ms: i64,
    setpoint_ms: i64,
    playhead_pos: Option<walkers::Position>,
    playhead_distance_m: Option<f64>,
    hover_pos: Option<walkers::Position>,
    start_finish_gate: Option<daqcore::analysis::StartFinishGate>,
    hovered_point: Rc<Cell<Option<(i64, f64)>>>,
    clicked_utc_ms: Rc<Cell<Option<i64>>>,
}

fn build_gate_at_timestamp(
    gps_points: &[(i64, f64, f64)],
    target_ms: i64,
    half_width_m: f64,
) -> Option<daqcore::analysis::StartFinishGate> {
    if gps_points.len() < 2 {
        return None;
    }
    let idx = gps_points
        .partition_point(|&(t, _, _)| t <= target_ms)
        .saturating_sub(1)
        .min(gps_points.len().saturating_sub(2));
    let (_, lat0, lon0) = gps_points[idx];
    let (_, lat1, lon1) = gps_points[idx + 1];
    let cos_lat = lat0.to_radians().cos().max(1e-6);
    let de = (lon1 - lon0).to_radians() * EARTH_RADIUS_METERS * cos_lat;
    let dn = (lat1 - lat0).to_radians() * EARTH_RADIUS_METERS;
    daqcore::analysis::StartFinishGate::from_center_and_heading(lat0, lon0, de, dn, half_width_m)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct TrailStyleKey {
    color_bin: u8,
    age_bin: u8,
    before_setpoint: bool,
}

fn trail_style_for(
    tp: BaseTrailPoint,
    start_ms: i64,
    setpoint_ms: i64,
    span_ms: f64,
) -> (TrailStyleKey, eframe::egui::Stroke) {
    let before_setpoint = tp.utc_ms <= setpoint_ms;
    let age_bin = if before_setpoint {
        let age_fraction = ((tp.utc_ms - start_ms) as f64 / span_ms).clamp(0.0, 1.0) as f32;
        ((age_fraction * (TRAIL_AGE_BINS - 1) as f32).round() as usize).min(TRAIL_AGE_BINS - 1)
            as u8
    } else {
        0
    };
    let color_bin = match tp.norm_val {
        Some(v) => ((v.clamp(0.0, 1.0) * (TRAIL_COLOR_BINS - 1) as f32).round() as usize)
            .min(TRAIL_COLOR_BINS - 1) as u8,
        None => u8::MAX,
    };

    let q_age = if before_setpoint {
        f32::from(age_bin) / (TRAIL_AGE_BINS - 1) as f32
    } else {
        0.22
    };
    let alpha = if before_setpoint {
        0.35 + 0.65 * q_age
    } else {
        0.28
    };
    let width = if before_setpoint {
        1.6 + 2.0 * q_age
    } else {
        1.3
    };
    let base_color = if color_bin == u8::MAX {
        eframe::egui::Color32::from_rgb(80, 190, 255)
    } else {
        ui::xy_scatter::scalar_to_color(f32::from(color_bin) / (TRAIL_COLOR_BINS - 1) as f32)
    };
    (
        TrailStyleKey {
            color_bin,
            age_bin,
            before_setpoint,
        },
        eframe::egui::Stroke::new(width, base_color.gamma_multiply(alpha)),
    )
}

impl walkers::Plugin for CarTrajectoryPlugin {
    fn run(
        self: Box<Self>,
        ui: &mut eframe::egui::Ui,
        response: &eframe::egui::Response,
        projector: &walkers::Projector,
        _map_memory: &walkers::MapMemory,
    ) {
        if self.trail.is_empty() {
            return;
        }

        let painter = ui.painter_at(response.rect);
        let screen_points: Vec<eframe::egui::Pos2> = self
            .trail
            .iter()
            .map(|tp| projector.project(tp.position).to_pos2())
            .collect();

        if !self.comparison_trails.is_empty() {
            // Multi-lap racing-line overlay colored by unified LAP_COMPARE_PALETTE
            for ct in self.comparison_trails.iter().rev() {
                let pts: Vec<(eframe::egui::Pos2, f64, bool)> = ct
                    .points
                    .iter()
                    .map(|&(pos, d_m, gap)| (projector.project(pos).to_pos2(), d_m, gap))
                    .collect();
                for i in 1..pts.len() {
                    if pts[i].2 {
                        continue;
                    }
                    let (p0, _, _) = pts[i - 1];
                    let (p1, d1, _) = pts[i];
                    if p0.distance_sq(p1) < 1.0 {
                        continue;
                    }
                    let in_corner = self
                        .zoom_distance_window_m
                        .is_none_or(|(d0, dhi)| d1 >= d0 && d1 <= dhi);
                    let stroke = if in_corner {
                        eframe::egui::Stroke::new(2.6_f32, ct.color.gamma_multiply(0.92))
                    } else {
                        eframe::egui::Stroke::new(1.3_f32, ct.color.gamma_multiply(0.24))
                    };
                    painter.line_segment([p0, p1], stroke);
                }
            }
        } else {
            let span_ms = (self.setpoint_ms - self.start_ms).max(1) as f64;
            let mut batch: Vec<eframe::egui::Pos2> = Vec::with_capacity(64);
            let mut active_style: Option<(TrailStyleKey, eframe::egui::Stroke)> = None;

            let flush_batch =
                |batch: &mut Vec<eframe::egui::Pos2>,
                 style: &mut Option<(TrailStyleKey, eframe::egui::Stroke)>| {
                    if batch.len() >= 2
                        && let Some((_, stroke)) = *style
                    {
                        painter.add(eframe::egui::Shape::line(std::mem::take(batch), stroke));
                    } else {
                        batch.clear();
                    }
                    *style = None;
                };

            for i in 1..screen_points.len() {
                let tp = self.trail[i];
                if tp.gap_before {
                    flush_batch(&mut batch, &mut active_style);
                    continue;
                }
                let p0 = screen_points[i - 1];
                let p1 = screen_points[i];
                if p0.distance_sq(p1) < 1.0 {
                    continue;
                }
                let (style_key, mut stroke) =
                    trail_style_for(tp, self.start_ms, self.setpoint_ms, span_ms);
                if let Some((d0, dhi)) = self.zoom_distance_window_m {
                    if tp.distance_m >= d0 && tp.distance_m <= dhi {
                        stroke.width = stroke.width.max(2.8_f32);
                    } else {
                        stroke.width = 1.2_f32;
                        stroke.color = stroke.color.gamma_multiply(0.22);
                    }
                }
                match active_style {
                    Some((cur_key, _))
                        if self.zoom_distance_window_m.is_none()
                            && cur_key == style_key
                            && batch.last() == Some(&p0) =>
                    {
                        batch.push(p1);
                    }
                    _ => {
                        flush_batch(&mut batch, &mut active_style);
                        batch.push(p0);
                        batch.push(p1);
                        active_style = Some((style_key, stroke));
                    }
                }
            }
            flush_batch(&mut batch, &mut active_style);
        }

        let theme = ui::theme::get_theme(ui.ctx());

        // Zoomed corner badge on map
        if let Some((d0, d1)) = self.zoom_distance_window_m {
            let label = format!("Corner: {d0:.0}-{d1:.0} m");
            let font = eframe::egui::FontId::monospace(10.0);
            let galley = painter.layout_no_wrap(label, font, eframe::egui::Color32::WHITE);
            let pad = eframe::egui::vec2(5.0, 2.5);
            let rect = eframe::egui::Rect::from_min_size(
                response.rect.min + eframe::egui::vec2(6.0, 6.0),
                galley.size() + pad * 2.0,
            );
            painter.rect(
                rect,
                3.0,
                eframe::egui::Color32::from_black_alpha(180),
                eframe::egui::Stroke::new(1.0_f32, theme.accent_color()),
                eframe::egui::StrokeKind::Inside,
            );
            painter.galley(rect.min + pad, galley, eframe::egui::Color32::WHITE);
        }

        // Start/Finish timing gate overlay
        if let Some(gate) = self.start_finish_gate {
            let p1 = projector
                .project(walkers::lon_lat(gate.lon1, gate.lat1))
                .to_pos2();
            let p2 = projector
                .project(walkers::lon_lat(gate.lon2, gate.lat2))
                .to_pos2();
            painter.line_segment(
                [p1, p2],
                eframe::egui::Stroke::new(4.5_f32, eframe::egui::Color32::BLACK),
            );
            painter.line_segment(
                [p1, p2],
                eframe::egui::Stroke::new(2.2_f32, eframe::egui::Color32::WHITE),
            );
            let mid = p1.lerp(p2, 0.5);
            painter.text(
                mid - eframe::egui::vec2(0.0, 10.0),
                eframe::egui::Align2::CENTER_BOTTOM,
                "S/F",
                eframe::egui::FontId::monospace(11.0),
                eframe::egui::Color32::WHITE,
            );
        }

        // Secondary compared-lap synchronized vehicle markers at playhead distance
        for &(pos, col) in self.comparison_playhead_markers.iter().skip(1) {
            let screen_pt = projector.project(pos).to_pos2();
            painter.circle_filled(screen_pt, 5.4, col);
            painter.circle_stroke(
                screen_pt,
                6.2,
                eframe::egui::Stroke::new(1.8_f32, theme.playhead_color()),
            );
            painter.circle_stroke(
                screen_pt,
                7.4,
                eframe::egui::Stroke::new(1.2_f32, eframe::egui::Color32::BLACK),
            );
        }

        // Playhead (`setpoint`) vehicle marker
        if let Some(play_pos) = self.playhead_pos {
            let screen_pt = projector.project(play_pos).to_pos2();
            painter.circle_filled(screen_pt, 6.2, theme.playhead_color());
            painter.circle_stroke(
                screen_pt,
                6.2,
                eframe::egui::Stroke::new(2.0_f32, eframe::egui::Color32::BLACK),
            );
            painter.circle_stroke(
                screen_pt,
                7.6,
                eframe::egui::Stroke::new(1.3_f32, eframe::egui::Color32::WHITE),
            );
            if let Some(d_m) = self.playhead_distance_m
                && d_m.is_finite()
                && d_m >= 0.0
            {
                let label = format!("{d_m:.0} m");
                let font = eframe::egui::FontId::monospace(10.0);
                let galley = painter.layout_no_wrap(label, font, eframe::egui::Color32::WHITE);
                let pad = eframe::egui::vec2(4.0, 2.0);
                let pill_rect = eframe::egui::Rect::from_min_size(
                    eframe::egui::pos2(
                        screen_pt.x + 10.0,
                        screen_pt.y - galley.size().y * 0.5 - pad.y,
                    ),
                    galley.size() + pad * 2.0,
                );
                painter.rect(
                    pill_rect,
                    3.0,
                    eframe::egui::Color32::from_black_alpha(185),
                    eframe::egui::Stroke::new(1.0_f32, theme.playhead_color()),
                    eframe::egui::StrokeKind::Inside,
                );
                painter.galley(pill_rect.min + pad, galley, eframe::egui::Color32::WHITE);
            }
        }

        // Synchronized Hover Crosshair vehicle marker
        if let Some(h_pos) = self.hover_pos {
            let screen_pt = projector.project(h_pos).to_pos2();
            painter.circle_filled(screen_pt, 5.2, theme.hover_cursor_color());
            painter.circle_stroke(
                screen_pt,
                6.6,
                eframe::egui::Stroke::new(1.7_f32, eframe::egui::Color32::WHITE),
            );
        }

        // Hover & click along the GPS trajectory to drive linked cursor & setpoint
        if let Some(ptr) = response.hover_pos()
            && !response.dragged()
        {
            let mut best_idx = 0usize;
            let mut best_d2 = f32::INFINITY;
            for (idx, &sp) in screen_points.iter().enumerate() {
                let d2 = sp.distance_sq(ptr);
                if d2 < best_d2 {
                    best_d2 = d2;
                    best_idx = idx;
                }
            }
            if best_d2 <= 28.0 * 28.0 {
                let tp = self.trail[best_idx];
                self.hovered_point.set(Some((tp.utc_ms, tp.distance_m)));
                if response.clicked() {
                    self.clicked_utc_ms.set(Some(tp.utc_ms));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gps_plot_colors_trajectory_by_signal_and_renders_linked_cursor() {
        let t0 = daqcore::time::Time::from_unix_millis(1_794_500_000_000);
        let router = daqcore::router::VirtualTimelineRouter::live(t0, 30.0).expect("live router");
        let mut gps = GpsPlot::new(1);
        assert_eq!(
            gps.overlay_signal().map(|(s, _)| s.as_str()),
            Some("gps_speed_heading.gps_speed")
        );
        gps.set_overlay_signal("front_Sabre.front_right_temp".to_owned(), "C".to_owned());
        assert_eq!(
            gps.overlay_signal(),
            Some(&("front_Sabre.front_right_temp".to_owned(), "C".to_owned()))
        );

        let ctx = eframe::egui::Context::default();
        ui::theme::store_theme(&ctx, ui::theme::ThemeSelection::default().get_colors());
        let view = workspace_view::WorkspaceDataView::with_hover(
            &router,
            Some(t0.unix_millis() - 3_000),
            None,
        );
        let raw_input = eframe::egui::RawInput {
            screen_rect: Some(eframe::egui::Rect::from_min_size(
                eframe::egui::Pos2::ZERO,
                eframe::egui::vec2(720.0, 520.0),
            )),
            ..Default::default()
        };
        let mut actions = Vec::new();
        let _ = ctx.run(raw_input.clone(), |ctx| {
            eframe::egui::CentralPanel::default().show(ctx, |ui| {
                let _ = gps.show(ui, &view, &mut actions);
            });
        });

        gps.show_picker = true;
        let _ = ctx.run(raw_input, |ctx| {
            eframe::egui::CentralPanel::default().show(ctx, |ui| {
                let _ = gps.show(ui, &view, &mut actions);
            });
        });
    }

    #[test]
    fn gps_filtering_rejects_zeros_corrupted_buckets_distant_outliers_and_spikes() {
        // 1. Exact series with pre-lock 0.0, single-axis 0.0, a >500m outlier, a 100ms teleport spike, and valid track points
        let lat_series = daqcore::router::SignalSeries::Exact {
            timestamps_ms: vec![
                1_000, // (0.0, 0.0) pre-lock
                1_050, // (40.43440, 0.0) single-axis zero
                1_100, // valid 1
                1_200, // valid 2
                1_300, // valid 3
                1_400, // >500m distant outlier (41.0, -86.9183)
                1_500, // valid 4
                1_550, // 300m jump in 50ms (6000 m/s teleport glitch inside 500m radius)
                1_600, // valid 5
            ],
            values: vec![
                0.0, 40.43440, 40.43440, 40.43442, 40.43444, 41.00000, 40.43446, 40.43700, 40.43448,
            ],
        };
        let lon_series = daqcore::router::SignalSeries::Exact {
            timestamps_ms: vec![
                1_000, 1_050, 1_100, 1_200, 1_300, 1_400, 1_500, 1_550, 1_600,
            ],
            values: vec![
                0.0, 0.0, -86.91830, -86.91828, -86.91826, -86.91830, -86.91824, -86.91824,
                -86.91822,
            ],
        };

        let cleaned = filter_and_align_gps_points(&lat_series, &lon_series, 1_000, Some(500.0));
        let cleaned_ts: Vec<i64> = cleaned.iter().map(|&(t, _, _)| t).collect();
        assert_eq!(cleaned_ts, vec![1_100, 1_200, 1_300, 1_500, 1_600]);
        for &(_, lat, lon) in &cleaned {
            assert!((lat - 40.4344).abs() < 0.001, "unexpected lat {lat}");
            assert!((lon - (-86.9183)).abs() < 0.001, "unexpected lon {lon}");
        }

        // 2. Envelope buckets where bucket 0 blends 0.0 and 40.4344 (mean = 20.2172)
        let env_lat = daqcore::router::SignalSeries::Envelope(vec![
            daqcore::router::EnvelopePoint {
                utc_ms: 1_000,
                min: 0.0,
                max: 40.43440,
                mean: 20.21720,
            },
            daqcore::router::EnvelopePoint {
                utc_ms: 2_000,
                min: 40.43440,
                max: 40.43445,
                mean: 40.43442,
            },
            daqcore::router::EnvelopePoint {
                utc_ms: 3_000,
                min: 40.43445,
                max: 40.43450,
                mean: 40.43448,
            },
        ]);
        let env_lon = daqcore::router::SignalSeries::Envelope(vec![
            daqcore::router::EnvelopePoint {
                utc_ms: 1_000,
                min: -86.91830,
                max: 0.0,
                mean: -43.45915,
            },
            daqcore::router::EnvelopePoint {
                utc_ms: 2_000,
                min: -86.91830,
                max: -86.91825,
                mean: -86.91828,
            },
            daqcore::router::EnvelopePoint {
                utc_ms: 3_000,
                min: -86.91825,
                max: -86.91820,
                mean: -86.91822,
            },
        ]);
        let env_cleaned = filter_and_align_gps_points(&env_lat, &env_lon, 1_500, Some(500.0));
        let env_ts: Vec<i64> = env_cleaned.iter().map(|&(t, _, _)| t).collect();
        assert_eq!(
            env_ts,
            vec![2_000, 3_000],
            "Mixed-lock overview bucket at 1000ms must be rejected"
        );
    }

    #[test]
    fn gps_resolution_uses_custom_span_thresholds() {
        use daqcore::router::Resolution;

        assert_eq!(gps_resolution_for_span(-100), Resolution::FullRes);
        assert_eq!(gps_resolution_for_span(0), Resolution::FullRes);
        assert_eq!(gps_resolution_for_span(5 * 60 * 1_000), Resolution::FullRes);

        assert_eq!(
            gps_resolution_for_span(5 * 60 * 1_000 + 1),
            Resolution::Overview10Hz
        );
        assert_eq!(
            gps_resolution_for_span(30 * 60 * 1_000),
            Resolution::Overview10Hz
        );

        assert_eq!(
            gps_resolution_for_span(30 * 60 * 1_000 + 1),
            Resolution::Overview1Hz
        );
    }
}
