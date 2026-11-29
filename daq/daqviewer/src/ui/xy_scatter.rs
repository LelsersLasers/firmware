use crate::{ui, workspace_view};
use std::f64::consts::TAU;

const COMET_TRAIL_MS: i64 = 2_500;
const GRADIENT_BINS: usize = 16;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScatterFitMode {
    #[default]
    None,
    Linear,
    Quadratic,
}

impl ScatterFitMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Linear => "Linear (y = mx + b)",
            Self::Quadratic => "Quadratic (ax^2 + bx + c)",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScatterFitResult {
    pub mode: ScatterFitMode,
    pub coeffs: Vec<f64>,
    pub r_squared: f64,
    pub label: String,
    pub curve_points: Vec<[f64; 2]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScatterAxisSlot {
    X,
    Y,
    ZColor,
}

impl ScatterAxisSlot {
    pub fn label(self) -> &'static str {
        match self {
            Self::X => "X Axis",
            Self::Y => "Y Axis",
            Self::ZColor => "Color (Z)",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::X => Self::Y,
            Self::Y => Self::ZColor,
            Self::ZColor => Self::X,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ScatterCacheKey {
    start_ms: i64,
    end_ms: i64,
    resolution: daqcore::router::Resolution,
    staleness_ms: i64,
    x_signal: String,
    y_signal: String,
    z_color_signal: Option<String>,
    fit_mode: ScatterFitMode,
    filter_expr: Option<String>,
    color_by_run: bool,
    comparison_keys: Vec<(i64, i64, String)>,
    data_revision: u64,
}

#[derive(Clone, Debug)]
struct ScatterRunSlice {
    start_idx: usize,
    end_idx: usize,
    start_utc_ms: i64,
    end_utc_ms: i64,
    color: eframe::egui::Color32,
}

struct CachedScatterData {
    key: ScatterCacheKey,
    x_unit: String,
    y_unit: String,
    z_unit: String,
    timestamps_ms: Vec<i64>,
    distances_m: Vec<f64>,
    x_vals: Vec<f64>,
    y_vals: Vec<f64>,
    z_vals: Option<Vec<f64>>,
    x_bounds: (f64, f64),
    y_bounds: (f64, f64),
    z_range: Option<(f64, f64)>,
    color_bins: Vec<(eframe::egui::Color32, Vec<[f64; 2]>)>,
    run_legend: Vec<(String, eframe::egui::Color32, usize)>,
    run_slices: Vec<ScatterRunSlice>,
    ref_distance_lookup: Option<(Vec<i64>, Vec<f64>)>,
    fit_result: Option<ScatterFitResult>,
    filter_error: Option<String>,
}

pub struct XYScatter {
    pub title: String,
    instance_num: usize,
    custom_title: bool,
    pub x_signal: String,
    pub y_signal: String,
    pub z_color_signal: Option<String>,
    pub equal_aspect: bool,
    pub show_g_rings: bool,
    pub fit_mode: ScatterFitMode,
    pub filter_expr: Option<String>,
    pub color_by_run: bool,
    pub show_unity_line: bool,
    pub power_limit_kw: Option<f64>,
    filter_draft: String,
    bounds_override: Option<([f64; 2], [f64; 2])>,
    active_drop_slot: ScatterAxisSlot,
    picker_slot: Option<ScatterAxisSlot>,
    search_query: String,
    ring_points: Vec<(String, Vec<[f64; 2]>)>,
    cached_data: Option<CachedScatterData>,
}

impl XYScatter {
    pub fn new(instance_num: usize) -> Self {
        Self::preset_gg_diagram(instance_num)
    }

    pub fn new_configured(
        instance_num: usize,
        title: impl Into<String>,
        x_signal: impl Into<String>,
        y_signal: impl Into<String>,
        z_color_signal: Option<String>,
        equal_aspect: bool,
        show_g_rings: bool,
    ) -> Self {
        Self {
            title: title.into(),
            instance_num,
            custom_title: true,
            x_signal: x_signal.into(),
            y_signal: y_signal.into(),
            z_color_signal,
            equal_aspect,
            show_g_rings,
            fit_mode: ScatterFitMode::None,
            filter_expr: None,
            color_by_run: false,
            show_unity_line: false,
            power_limit_kw: None,
            filter_draft: String::new(),
            bounds_override: None,
            active_drop_slot: ScatterAxisSlot::X,
            picker_slot: None,
            search_query: String::new(),
            ring_points: build_g_rings(),
            cached_data: None,
        }
    }

    pub fn set_filter_expr(&mut self, expr: Option<String>) {
        let normalized = expr.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        self.filter_draft = normalized.clone().unwrap_or_default();
        self.filter_expr = normalized;
        self.cached_data = None;
    }

    pub fn preset_gg_diagram(instance_num: usize) -> Self {
        Self::new_configured(
            instance_num,
            format!("XY Scatter: G-G Diagram #{instance_num}"),
            "-IMU_acceleration.Y_axis",
            "IMU_acceleration.X_axis",
            Some("gps_speed_heading.gps_speed".to_owned()),
            true,
            true,
        )
    }

    pub fn preset_understeer(instance_num: usize) -> Self {
        Self::new_configured(
            instance_num,
            format!("XY Scatter: Handling Understeer #{instance_num}"),
            "IMU_acceleration.Y_axis",
            "IMU_angular_rate.Z_axis",
            Some("gps_speed_heading.gps_speed".to_owned()),
            false,
            false,
        )
    }

    pub fn preset_battery_scatter(instance_num: usize) -> Self {
        Self::new_configured(
            instance_num,
            format!("XY Scatter: Pack Temp vs Voltage #{instance_num}"),
            "pack_stats.max_temp",
            "pack_stats.pack_voltage",
            Some("battery.power_kw".to_owned()),
            false,
            false,
        )
    }

    pub fn is_custom_title(&self) -> bool {
        self.custom_title
    }

    pub fn set_custom_title(&mut self, custom_title: bool) {
        self.custom_title = custom_title;
    }

    pub fn set_title(&mut self, new_title: String) {
        self.title = new_title;
        self.custom_title = !self.title.trim().is_empty();
    }

    pub fn reset_auto_title(&mut self) {
        self.custom_title = false;
        self.refresh_title();
    }

    pub fn set_axis_signal(&mut self, slot: ScatterAxisSlot, signal_id: String) {
        match slot {
            ScatterAxisSlot::X => self.x_signal = signal_id,
            ScatterAxisSlot::Y => self.y_signal = signal_id,
            ScatterAxisSlot::ZColor => self.z_color_signal = Some(signal_id),
        }
        if matches!(slot, ScatterAxisSlot::X | ScatterAxisSlot::Y) {
            let both_imu_accel =
                is_imu_accel_signal(&self.x_signal) && is_imu_accel_signal(&self.y_signal);
            self.equal_aspect = both_imu_accel;
            self.show_g_rings = both_imu_accel;
            self.bounds_override = None;
        }
        self.custom_title = false;
        self.refresh_title();
    }

    fn refresh_title(&mut self) {
        if self.custom_title {
            return;
        }
        self.title = format!("XY: {} vs {}", self.x_signal, self.y_signal);
    }

    pub fn apply_dragged_signal(&mut self, dragged: ui::signal_browser::DraggedSignal) {
        let sig_id = dragged.signal_id();
        let target_slot = self.picker_slot.unwrap_or(self.active_drop_slot);
        self.set_axis_signal(target_slot, sig_id);
        self.picker_slot = None;
        self.active_drop_slot = target_slot.next();
    }

    pub fn show(
        &mut self,
        ui: &mut eframe::egui::Ui,
        view: &workspace_view::WorkspaceDataView<'_>,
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
                self.apply_dragged_signal((*payload).clone());
                let _ = eframe::egui::DragAndDrop::take_payload::<ui::signal_browser::DraggedSignal>(
                    ui.ctx(),
                );
            }
        }

        ui.spacing_mut().item_spacing = eframe::egui::vec2(4.0, 2.0);

        let comparison_annotations: Vec<daqcore::storage::Annotation> =
            if self.color_by_run && view.timeline.is_comparison_mode() {
                let selected_ids = view.timeline.selected_annotation_ids();
                let all_anns = view.router.all_annotations_cached().unwrap_or_default();
                selected_ids
                    .iter()
                    .filter_map(|id| all_anns.iter().find(|ann| &ann.id == id).cloned())
                    .collect()
            } else {
                Vec::new()
            };
        let comparison_keys: Vec<(i64, i64, String)> = comparison_annotations
            .iter()
            .map(|a| {
                (
                    a.start_utc_ms,
                    a.end_utc_ms.unwrap_or(a.start_utc_ms + 1_000),
                    a.name.clone(),
                )
            })
            .collect();

        let width_px = ui.available_width().max(60.0);
        let resolution = view.timeline.resolution_for_width(width_px);
        let staleness_ms = view.router.formula_engine().max_staleness_ms();
        let range_ms = view.timeline.range_ms();
        let cache_key = ScatterCacheKey {
            start_ms: *range_ms.start(),
            end_ms: *range_ms.end(),
            resolution,
            staleness_ms,
            x_signal: self.x_signal.clone(),
            y_signal: self.y_signal.clone(),
            z_color_signal: self.z_color_signal.clone(),
            fit_mode: self.fit_mode,
            filter_expr: self.filter_expr.clone(),
            color_by_run: self.color_by_run,
            comparison_keys,
            data_revision: view.data_revision(),
        };

        if self.cached_data.as_ref().is_none_or(|c| c.key != cache_key) {
            let x_unit = view.resolve_signal_unit(&self.x_signal);
            let y_unit = view.resolve_signal_unit(&self.y_signal);
            let z_unit = self
                .z_color_signal
                .as_deref()
                .map(|z| view.resolve_signal_unit(z))
                .unwrap_or_default();

            let (parsed_filter, filter_error) = match self.filter_expr.as_deref() {
                Some(src) if !src.trim().is_empty() => match daqcore::analysis::Expr::parse(src) {
                    Ok(ast) => (Some(ast), None),
                    Err(e) => (None, Some(e.to_string())),
                },
                _ => (None, None),
            };

            let mut timestamps_ms: Vec<i64> = Vec::new();
            let mut distances_m: Vec<f64> = Vec::new();
            let mut x_vals: Vec<f64> = Vec::new();
            let mut y_vals: Vec<f64> = Vec::new();
            let mut z_vals: Option<Vec<f64>> = None;
            let mut color_bins: Vec<(eframe::egui::Color32, Vec<[f64; 2]>)> = Vec::new();
            let mut run_legend: Vec<(String, eframe::egui::Color32, usize)> = Vec::new();
            let mut run_slices: Vec<ScatterRunSlice> = Vec::new();
            let mut ref_distance_lookup: Option<(Vec<i64>, Vec<f64>)> = None;

            if self.color_by_run && comparison_annotations.len() >= 2 {
                let per_run_cap = (4_000usize / comparison_annotations.len()).max(400);
                for (run_idx, ann) in comparison_annotations.iter().enumerate() {
                    let ann_end_ms = ann.end_utc_ms.unwrap_or(ann.start_utc_ms + 1_000);
                    let ann_res = daqcore::router::Resolution::for_window_ms(
                        (ann_end_ms - ann.start_utc_ms).max(1),
                        width_px,
                    );
                    let (rts, rx, ry, _) = query_filtered_xy_range(
                        view,
                        &self.x_signal,
                        &self.y_signal,
                        None,
                        parsed_filter.as_ref(),
                        ann.start_utc_ms..=ann_end_ms,
                        ann_res,
                        staleness_ms,
                        per_run_cap,
                    );
                    let (lookup_ts, lookup_ds, rdists) = compute_scatter_distances(
                        view,
                        ann.start_utc_ms..=ann_end_ms,
                        ann_res,
                        &rts,
                    );
                    if ref_distance_lookup.is_none() && !lookup_ts.is_empty() {
                        ref_distance_lookup = Some((lookup_ts, lookup_ds));
                    }
                    let color = crate::workspace::lap_compare_color(run_idx).gamma_multiply(0.88);
                    let pts: Vec<[f64; 2]> = rx
                        .iter()
                        .copied()
                        .zip(ry.iter().copied())
                        .map(|(x, y)| [x, y])
                        .collect();
                    let label = if ann.name.trim().is_empty() {
                        format!("Run {}", run_idx + 1)
                    } else {
                        ann.name.clone()
                    };
                    run_legend.push((label, color, pts.len()));
                    if !pts.is_empty() {
                        color_bins.push((color, pts));
                    }
                    let start_idx = timestamps_ms.len();
                    timestamps_ms.extend(rts);
                    distances_m.extend(rdists);
                    x_vals.extend(rx);
                    y_vals.extend(ry);
                    run_slices.push(ScatterRunSlice {
                        start_idx,
                        end_idx: timestamps_ms.len(),
                        start_utc_ms: ann.start_utc_ms,
                        end_utc_ms: ann_end_ms,
                        color,
                    });
                }
            } else {
                let (ts, xv, yv, zv) = query_filtered_xy_range(
                    view,
                    &self.x_signal,
                    &self.y_signal,
                    self.z_color_signal.as_deref(),
                    parsed_filter.as_ref(),
                    range_ms.clone(),
                    resolution,
                    staleness_ms,
                    4_000,
                );
                let (lookup_ts, lookup_ds, dists) =
                    compute_scatter_distances(view, range_ms.clone(), resolution, &ts);
                if !lookup_ts.is_empty() {
                    ref_distance_lookup = Some((lookup_ts, lookup_ds));
                }
                timestamps_ms = ts;
                distances_m = dists;
                x_vals = xv;
                y_vals = yv;
                z_vals = zv;
            }

            let x_bounds = compute_axis_bounds(&x_vals);
            let y_bounds = compute_axis_bounds(&y_vals);

            let z_range = z_vals.as_ref().and_then(|zv| {
                let mut lo = f64::INFINITY;
                let mut hi = f64::NEG_INFINITY;
                for &v in zv {
                    if v.is_finite() {
                        lo = lo.min(v);
                        hi = hi.max(v);
                    }
                }
                (lo.is_finite() && hi.is_finite()).then_some((lo, hi))
            });

            if !(self.color_by_run && comparison_annotations.len() >= 2) {
                if let (Some(zv), Some((z_min, z_max))) = (&z_vals, z_range) {
                    let z_span = (z_max - z_min).abs().max(1e-9);
                    let mut bins: Vec<Vec<[f64; 2]>> = vec![Vec::new(); GRADIENT_BINS];
                    for i in 0..timestamps_ms.len() {
                        if !zv[i].is_finite() {
                            continue;
                        }
                        let norm = ((zv[i] - z_min) / z_span).clamp(0.0, 1.0);
                        let bin = ((norm * ((GRADIENT_BINS - 1) as f64)).round() as usize)
                            .min(GRADIENT_BINS - 1);
                        bins[bin].push([x_vals[i], y_vals[i]]);
                    }
                    for (bin_idx, pts) in bins.into_iter().enumerate() {
                        if pts.is_empty() {
                            continue;
                        }
                        let t = (bin_idx as f32) / ((GRADIENT_BINS - 1) as f32);
                        let color = scalar_to_color(t).gamma_multiply(0.78);
                        color_bins.push((color, pts));
                    }
                } else if !timestamps_ms.is_empty() {
                    let all_pts: Vec<[f64; 2]> = x_vals
                        .iter()
                        .copied()
                        .zip(y_vals.iter().copied())
                        .map(|(x, y)| [x, y])
                        .collect();
                    color_bins.push((
                        eframe::egui::Color32::from_rgba_unmultiplied(80, 190, 255, 150),
                        all_pts,
                    ));
                }
            }

            let fit_result = fit_scatter_curve(&x_vals, &y_vals, self.fit_mode);

            self.cached_data = Some(CachedScatterData {
                key: cache_key,
                x_unit,
                y_unit,
                z_unit,
                timestamps_ms,
                distances_m,
                x_vals,
                y_vals,
                z_vals,
                x_bounds,
                y_bounds,
                z_range,
                color_bins,
                run_legend,
                run_slices,
                ref_distance_lookup,
                fit_result,
                filter_error,
            });
        }

        // Single compact Nominal-style header strip:
        // Clickable X / Y / Z pills + `…` menu for Presets, 1:1 Aspect, and G-Rings.
        let mut clear_z = false;
        let mut preset_choice: Option<u8> = None;

        let (x_pill, y_pill, z_pill, x_tip, y_tip, z_tip, x_axis_lbl, y_axis_lbl) = {
            let Some(cached) = self.cached_data.as_ref() else {
                return egui_tiles::UiResponse::None;
            };

            let comparing_by_run = self.color_by_run && comparison_annotations.len() >= 2;
            let (z_p, z_t) = if comparing_by_run {
                (
                    "Z: By Lap".to_owned(),
                    "Coloring by compared lap (click to pick a Z gradient signal or toggle in …)"
                        .to_owned(),
                )
            } else if let Some(z_sig) = &self.z_color_signal {
                let z_u = if cached.z_unit.is_empty() {
                    String::new()
                } else {
                    format!(" {}", cached.z_unit)
                };
                let range_str = cached
                    .z_range
                    .map(|(lo, hi)| format!("\nRange: {lo:.2}{z_u} .. {hi:.2}{z_u}"))
                    .unwrap_or_default();
                (
                    format!("Z: {}", crate::workspace::short_signal_name(z_sig)),
                    format!("Color (Z): {z_sig}{range_str}\nClick to change or drag signal here"),
                )
            } else {
                (
                    "Z: None".to_owned(),
                    "Click to choose a Color (Z) gradient signal".to_owned(),
                )
            };

            let x_axis_l = if cached.x_unit.is_empty() {
                self.x_signal.clone()
            } else {
                format!("{} [{}]", self.x_signal, cached.x_unit)
            };
            let y_axis_l = if cached.y_unit.is_empty() {
                self.y_signal.clone()
            } else {
                format!("{} [{}]", self.y_signal, cached.y_unit)
            };

            (
                format!("X: {}", crate::workspace::short_signal_name(&self.x_signal)),
                format!("Y: {}", crate::workspace::short_signal_name(&self.y_signal)),
                z_p,
                format!(
                    "X Axis: {}\nClick to change or drag signal here",
                    self.x_signal
                ),
                format!(
                    "Y Axis: {}\nClick to change or drag signal here",
                    self.y_signal
                ),
                z_t,
                x_axis_l,
                y_axis_l,
            )
        };

        ui.allocate_ui_with_layout(
            eframe::egui::vec2(ui.available_width(), 22.0),
            eframe::egui::Layout::left_to_right(eframe::egui::Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.style_mut().wrap_mode = Some(eframe::egui::TextWrapMode::Extend);

                for (slot, pill_text, tip_text) in [
                    (ScatterAxisSlot::X, x_pill.as_str(), x_tip.as_str()),
                    (ScatterAxisSlot::Y, y_pill.as_str(), y_tip.as_str()),
                    (ScatterAxisSlot::ZColor, z_pill.as_str(), z_tip.as_str()),
                ] {
                    let is_picking = self.picker_slot == Some(slot);
                    let is_drop = self.active_drop_slot == slot;
                    if ui
                        .selectable_label(
                            is_picking || is_drop,
                            eframe::egui::RichText::new(pill_text).size(10.5),
                        )
                        .on_hover_text(tip_text)
                        .clicked()
                    {
                        self.active_drop_slot = slot;
                        self.picker_slot = if is_picking { None } else { Some(slot) };
                    }
                }

                eframe::egui::containers::menu::MenuButton::new("…")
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
                                    .on_hover_text("Reset to automatic XY title")
                                    .clicked()
                            {
                                self.custom_title = false;
                                self.refresh_title();
                            }
                        });
                        ui.separator();
                    ui.label(
                        eframe::egui::RichText::new("Scatter Presets")
                            .weak()
                            .small(),
                    );
                    if ui.button("G-G Diagram").clicked() {
                        preset_choice = Some(0);
                        ui.close();
                    }
                    if ui.button("Understeer Diagram").clicked() {
                        preset_choice = Some(1);
                        ui.close();
                    }
                    if ui.button("Pack Temp / Voltage").clicked() {
                        preset_choice = Some(2);
                        ui.close();
                    }
                    ui.separator();
                    ui.label(eframe::egui::RichText::new("Trendline Fit").weak().small());
                    for mode in [
                        ScatterFitMode::None,
                        ScatterFitMode::Linear,
                        ScatterFitMode::Quadratic,
                    ] {
                        if ui
                            .selectable_label(self.fit_mode == mode, mode.label())
                            .clicked()
                        {
                            self.fit_mode = mode;
                            self.cached_data = None;
                        }
                    }
                    ui.separator();
                    ui.label(
                        eframe::egui::RichText::new("Condition Filter (expr > 0)")
                            .weak()
                            .small(),
                    );
                    ui.horizontal(|ui| {
                        let resp = ui.add(
                            eframe::egui::TextEdit::singleline(&mut self.filter_draft)
                                .desired_width(170.0)
                                .hint_text("e.g. brakes.pressure_psi > 5"),
                        );
                        if resp.lost_focus() && ui.input(|i| i.key_pressed(eframe::egui::Key::Enter))
                        {
                            let next = self.filter_draft.clone();
                            self.set_filter_expr(Some(next));
                        }
                        if ui.small_button("Apply").clicked() {
                            let next = self.filter_draft.clone();
                            self.set_filter_expr(Some(next));
                        }
                        if self.filter_expr.is_some() && ui.small_button("Clear").clicked() {
                            self.set_filter_expr(None);
                        }
                    });
                    if let Some(err) = self
                        .cached_data
                        .as_ref()
                        .and_then(|c| c.filter_error.as_deref())
                    {
                        ui.label(
                            eframe::egui::RichText::new(format!("Filter error: {err}"))
                                .small()
                                .color(eframe::egui::Color32::from_rgb(239, 68, 68)),
                        );
                    }
                    ui.menu_button("Quick Filters", |ui| {
                        for (name, expr) in [
                            (
                                "Straight Coast (Aero)",
                                "abs(LWS_Standard.LWS_ANGLE) < 5 && brakes.pressure_psi < 3 && vd.speed_mps > 5",
                            ),
                            ("Braking Only", "brakes.pressure_psi > 5"),
                            ("Moving (v > 5 m/s)", "vd.speed_mps > 5"),
                            ("High Throttle (> 50%)", "pedals.throttle > 50"),
                            ("Cornering (|Ay| > 0.3g)", "abs(IMU_acceleration.Y_axis) > 0.3"),
                        ] {
                            if ui.button(name).clicked() {
                                self.set_filter_expr(Some(expr.to_owned()));
                                ui.close();
                            }
                        }
                    });
                    ui.separator();
                    if ui
                        .checkbox(&mut self.equal_aspect, "1:1 Aspect Ratio")
                        .changed()
                    {
                        self.bounds_override = None;
                    }
                    if ui
                        .checkbox(&mut self.show_g_rings, "Show G-Rings")
                        .changed()
                    {
                        self.bounds_override = None;
                    }
                    ui.checkbox(&mut self.show_unity_line, "Show y = x Unity Line");
                    let mut pwr_limit_enabled = self.power_limit_kw.is_some();
                    if ui
                        .checkbox(&mut pwr_limit_enabled, "80 kW Power Hyperbola (F = P/v)")
                        .changed()
                    {
                        self.power_limit_kw = pwr_limit_enabled.then_some(80.0);
                    }
                    if ui
                        .checkbox(&mut self.color_by_run, "Color by Compared Run")
                        .changed()
                    {
                        self.cached_data = None;
                    }
                    if self.bounds_override.is_some() && ui.button("Reset Axis Zoom").clicked() {
                        self.bounds_override = None;
                        ui.close();
                    }
                    if self.z_color_signal.is_some() && ui.button("Clear Color (Z)").clicked() {
                        clear_z = true;
                        ui.close();
                    }
                    ui.separator();
                    if ui.button("Copy SVG Snapshot").clicked() {
                        if let Some(svg) = self.export_svg() {
                            ui.ctx().copy_text(svg);
                        }
                        ui.close();
                    }
                });
        });

        match preset_choice {
            Some(0) => {
                *self = Self::preset_gg_diagram(self.instance_num);
                return egui_tiles::UiResponse::None;
            }
            Some(1) => {
                *self = Self::preset_understeer(self.instance_num);
                return egui_tiles::UiResponse::None;
            }
            Some(2) => {
                *self = Self::preset_battery_scatter(self.instance_num);
                return egui_tiles::UiResponse::None;
            }
            _ => {}
        }

        if clear_z {
            self.z_color_signal = None;
            if self.picker_slot == Some(ScatterAxisSlot::ZColor) {
                self.picker_slot = None;
            }
            self.cached_data = None;
            return egui_tiles::UiResponse::None;
        }

        if let Some(slot) = self.picker_slot {
            self.show_signal_picker(ui, slot, view);
            return egui_tiles::UiResponse::None;
        }

        let Some(cached) = self.cached_data.as_ref() else {
            return egui_tiles::UiResponse::None;
        };
        let timestamps_ms = &cached.timestamps_ms;
        let x_vals = &cached.x_vals;
        let y_vals = &cached.y_vals;
        let z_vals = &cached.z_vals;
        let z_range = cached.z_range;

        let setpoint_ms = view.timeline.setpoint_utc_ms();
        let hover_ms = view.hover_utc_ms();

        let text_color = ui.visuals().text_color();
        let plot_width = ui.available_width().max(60.0);
        let plot_height = ui.available_height().max(60.0);

        let (mut default_x_min, mut default_x_max) = cached.x_bounds;
        let (mut default_y_min, mut default_y_max) = cached.y_bounds;
        if self.show_g_rings {
            default_x_min = default_x_min.min(-1.65);
            default_x_max = default_x_max.max(1.65);
            default_y_min = default_y_min.min(-1.65);
            default_y_max = default_y_max.max(1.65);
        }
        if self.equal_aspect {
            let x_span = (default_x_max - default_x_min).abs().max(1e-6);
            let y_span = (default_y_max - default_y_min).abs().max(1e-6);
            let aspect = f64::from(plot_width) / f64::from(plot_height.max(1.0));
            if x_span / y_span < aspect {
                let target_x_span = y_span * aspect;
                let x_mid = 0.5 * (default_x_min + default_x_max);
                default_x_min = x_mid - 0.5 * target_x_span;
                default_x_max = x_mid + 0.5 * target_x_span;
            } else {
                let target_y_span = x_span / aspect;
                let y_mid = 0.5 * (default_y_min + default_y_max);
                default_y_min = y_mid - 0.5 * target_y_span;
                default_y_max = y_mid + 0.5 * target_y_span;
            }
        }
        let ([active_x_min, active_x_max], [active_y_min, active_y_max]) =
            self.bounds_override.unwrap_or((
                [default_x_min, default_x_max],
                [default_y_min, default_y_max],
            ));
        let mut next_bounds_override = self.bounds_override;

        let plot = egui_plot::Plot::new(("xy_scatter_plot_v2", self.instance_num))
            .width(plot_width)
            .height(plot_height)
            .x_axis_label(x_axis_lbl)
            .y_axis_label(y_axis_lbl)
            .allow_zoom(false)
            .allow_drag(false)
            .allow_boxed_zoom(false)
            .allow_scroll(false)
            .allow_double_click_reset(false);

        let has_z = z_vals.is_some() && z_range.is_some();
        let radius = if has_z { 2.4_f32 } else { 2.3_f32 };

        let plot_resp = plot.show(ui, |plot_ui| {
            plot_ui.set_plot_bounds_x(active_x_min..=active_x_max);
            plot_ui.set_plot_bounds_y(active_y_min..=active_y_max);

            if self.show_g_rings {
                for (label, ring) in &self.ring_points {
                    plot_ui.line(
                        egui_plot::Line::new(
                            label.clone(),
                            egui_plot::PlotPoints::from(ring.clone()),
                        )
                        .color(text_color.linear_multiply(0.18))
                        .allow_hover(false),
                    );
                }
            }

            if self.show_unity_line {
                let lo = active_x_min.min(active_y_min);
                let hi = active_x_max.max(active_y_max);
                plot_ui.line(
                    egui_plot::Line::new(
                        "y = x",
                        egui_plot::PlotPoints::from(vec![[lo, lo], [hi, hi]]),
                    )
                    .color(text_color.linear_multiply(0.45))
                    .style(egui_plot::LineStyle::dashed_loose())
                    .width(1.25_f32)
                    .allow_hover(false),
                );
            }

            if let Some(p_kw) = self.power_limit_kw
                && p_kw.is_finite()
                && p_kw > 0.0
            {
                let x_lo = active_x_min.max(0.5);
                let x_hi = active_x_max.max(x_lo + 1.0);
                let p_watts = p_kw * 1_000.0;
                let n = 80usize;
                let curve: Vec<[f64; 2]> = (0..=n)
                    .filter_map(|i| {
                        let x = x_lo + (x_hi - x_lo) * (i as f64 / n as f64);
                        let y = p_watts / x;
                        (y.is_finite() && y <= active_y_max * 2.0).then_some([x, y])
                    })
                    .collect();
                if curve.len() >= 2 {
                    plot_ui.line(
                        egui_plot::Line::new(
                            format!("{p_kw:.0} kW limit"),
                            egui_plot::PlotPoints::from(curve),
                        )
                        .color(eframe::egui::Color32::from_rgba_unmultiplied(
                            239, 68, 68, 210,
                        ))
                        .style(egui_plot::LineStyle::dashed_loose())
                        .width(1.6_f32)
                        .allow_hover(false),
                    );
                }
            }

            if let Some(fit) = &cached.fit_result
                && fit.curve_points.len() >= 2
            {
                plot_ui.line(
                    egui_plot::Line::new(
                        fit.label.clone(),
                        egui_plot::PlotPoints::from(fit.curve_points.clone()),
                    )
                    .color(eframe::egui::Color32::from_rgb(245, 158, 11))
                    .width(2.0_f32)
                    .allow_hover(false),
                );
            }

            let popup_open = eframe::egui::Popup::is_any_open(plot_ui.ctx());
            if !popup_open && plot_ui.response().double_clicked() {
                next_bounds_override = None;
            }

            let x_span = (active_x_max - active_x_min).abs().max(1e-9);
            let y_span = (active_y_max - active_y_min).abs().max(1e-9);

            if !popup_open && plot_ui.response().hovered() {
                let (scroll_y, zoom_delta) = plot_ui
                    .ctx()
                    .input(|i| (i.smooth_scroll_delta.y, i.zoom_delta()));
                let zoom_factor = if (zoom_delta - 1.0).abs() > 1e-3 {
                    Some((1.0 / f64::from(zoom_delta)).clamp(0.25, 4.0))
                } else if scroll_y.abs() > 0.5 {
                    Some(if scroll_y > 0.0 { 0.8 } else { 1.25 })
                } else {
                    None
                };
                if let Some(factor) = zoom_factor {
                    let anchor = plot_ui.pointer_coordinate().unwrap_or_else(|| {
                        egui_plot::PlotPoint::new(
                            0.5 * (active_x_min + active_x_max),
                            0.5 * (active_y_min + active_y_max),
                        )
                    });
                    let new_x_span = (x_span * factor).clamp(1e-6, 1e9);
                    let new_y_span = (y_span * factor).clamp(1e-6, 1e9);
                    let rx = ((anchor.x - active_x_min) / x_span).clamp(0.0, 1.0);
                    let ry = ((anchor.y - active_y_min) / y_span).clamp(0.0, 1.0);
                    let nx_min = anchor.x - rx * new_x_span;
                    let ny_min = anchor.y - ry * new_y_span;
                    next_bounds_override =
                        Some(([nx_min, nx_min + new_x_span], [ny_min, ny_min + new_y_span]));
                }
            }

            if !popup_open
                && plot_ui
                    .response()
                    .dragged_by(eframe::egui::PointerButton::Primary)
            {
                let delta = plot_ui.response().drag_delta();
                if delta.x.abs() > 0.0 || delta.y.abs() > 0.0 {
                    let dx = -f64::from(delta.x) / f64::from(plot_width.max(1.0)) * x_span;
                    let dy = f64::from(delta.y) / f64::from(plot_height.max(1.0)) * y_span;
                    next_bounds_override = Some((
                        [active_x_min + dx, active_x_max + dx],
                        [active_y_min + dy, active_y_max + dy],
                    ));
                }
            }

            // Interactive hover & click-to-setpoint on nearest point (normalized by independent X/Y spans)
            if plot_ui.response().hovered()
                && let Some(coord) = plot_ui.pointer_coordinate()
                && !timestamps_ms.is_empty()
            {
                let mut best_idx = 0usize;
                let mut best_d2 = f64::INFINITY;
                for i in 0..timestamps_ms.len() {
                    let dx = (x_vals[i] - coord.x) / x_span;
                    let dy = (y_vals[i] - coord.y) / y_span;
                    let d2 = dx * dx + dy * dy;
                    if d2 < best_d2 {
                        best_d2 = d2;
                        best_idx = i;
                    }
                }
                let raw_ms = timestamps_ms[best_idx];
                let dist_m = cached.distances_m.get(best_idx).copied();
                let target_ms = if !cached.run_slices.is_empty()
                    && let (Some(d), Some((ref_ts, ref_ds))) =
                        (dist_m, cached.ref_distance_lookup.as_ref())
                {
                    interpolate_ms_at_distance_xy(ref_ts, ref_ds, d).unwrap_or(raw_ms)
                } else {
                    raw_ms
                };
                view.set_hover_utc_ms(Some(target_ms));
                if let Some(d) = dist_m {
                    view.set_hover_distance_m(Some(d));
                }
                if plot_ui.response().clicked() {
                    view.request_setpoint_utc_ms(target_ms);
                }
            }
        });

        // Paint scatter points as a single direct egui::Mesh of instanced anti-aliased circle
        // sprites (2 triangles/point, zero CPU circle tessellation), followed by comet & cursor overlays.
        {
            let transform = &plot_resp.transform;
            let frame = *transform.frame();
            let circle_tex_id = scatter_circle_texture_id(ui.ctx());
            let quad_r = radius * (16.0_f32 / 13.5_f32);
            let expanded_frame = frame.expand(quad_r + 1.0);
            let painter = ui.painter_at(frame);

            let corner_win = view.comparison_distance_window_m();
            let total_pts: usize = if corner_win.is_some() && !cached.run_slices.is_empty() {
                timestamps_ms.len()
            } else {
                cached.color_bins.iter().map(|(_, pts)| pts.len()).sum()
            };
            let mut mesh = eframe::egui::Mesh::with_texture(circle_tex_id);
            mesh.vertices.reserve(total_pts * 4);
            mesh.indices.reserve(total_pts * 6);
            if let Some((d0, d1)) = corner_win
                && !cached.run_slices.is_empty()
            {
                // Draw dimmed out-of-corner points first, then vibrant in-corner points on top
                for pass_in_corner in [false, true] {
                    for slice in &cached.run_slices {
                        let col = if pass_in_corner {
                            slice.color
                        } else {
                            slice.color.gamma_multiply(0.16)
                        };
                        for i in slice.start_idx..slice.end_idx {
                            let d = cached.distances_m.get(i).copied().unwrap_or(0.0);
                            let in_corner = d >= d0 && d <= d1;
                            if in_corner != pass_in_corner {
                                continue;
                            }
                            let center = transform.position_from_point(&egui_plot::PlotPoint::new(
                                x_vals[i], y_vals[i],
                            ));
                            if !expanded_frame.contains(center) {
                                continue;
                            }
                            let base = mesh.vertices.len() as u32;
                            mesh.vertices.push(eframe::egui::epaint::Vertex {
                                pos: eframe::egui::pos2(center.x - quad_r, center.y - quad_r),
                                uv: eframe::egui::pos2(0.0, 0.0),
                                color: col,
                            });
                            mesh.vertices.push(eframe::egui::epaint::Vertex {
                                pos: eframe::egui::pos2(center.x + quad_r, center.y - quad_r),
                                uv: eframe::egui::pos2(1.0, 0.0),
                                color: col,
                            });
                            mesh.vertices.push(eframe::egui::epaint::Vertex {
                                pos: eframe::egui::pos2(center.x + quad_r, center.y + quad_r),
                                uv: eframe::egui::pos2(1.0, 1.0),
                                color: col,
                            });
                            mesh.vertices.push(eframe::egui::epaint::Vertex {
                                pos: eframe::egui::pos2(center.x - quad_r, center.y + quad_r),
                                uv: eframe::egui::pos2(0.0, 1.0),
                                color: col,
                            });
                            mesh.indices.extend_from_slice(&[
                                base,
                                base + 1,
                                base + 2,
                                base,
                                base + 2,
                                base + 3,
                            ]);
                        }
                    }
                }
            } else {
                for (color, pts) in &cached.color_bins {
                    let col = *color;
                    for pt in pts {
                        let center =
                            transform.position_from_point(&egui_plot::PlotPoint::new(pt[0], pt[1]));
                        if !expanded_frame.contains(center) {
                            continue;
                        }
                        let base = mesh.vertices.len() as u32;
                        mesh.vertices.push(eframe::egui::epaint::Vertex {
                            pos: eframe::egui::pos2(center.x - quad_r, center.y - quad_r),
                            uv: eframe::egui::pos2(0.0, 0.0),
                            color: col,
                        });
                        mesh.vertices.push(eframe::egui::epaint::Vertex {
                            pos: eframe::egui::pos2(center.x + quad_r, center.y - quad_r),
                            uv: eframe::egui::pos2(1.0, 0.0),
                            color: col,
                        });
                        mesh.vertices.push(eframe::egui::epaint::Vertex {
                            pos: eframe::egui::pos2(center.x + quad_r, center.y + quad_r),
                            uv: eframe::egui::pos2(1.0, 1.0),
                            color: col,
                        });
                        mesh.vertices.push(eframe::egui::epaint::Vertex {
                            pos: eframe::egui::pos2(center.x - quad_r, center.y + quad_r),
                            uv: eframe::egui::pos2(0.0, 1.0),
                            color: col,
                        });
                        mesh.indices.extend_from_slice(&[
                            base,
                            base + 1,
                            base + 2,
                            base,
                            base + 2,
                            base + 3,
                        ]);
                    }
                }
            }
            if !mesh.is_empty() {
                painter.add(eframe::egui::Shape::mesh(mesh));
            }

            let theme = ui::theme::get_theme(ui.ctx());
            let playhead_col = theme.playhead_color();
            let hover_col = theme.hover_cursor_color();

            if !cached.run_slices.is_empty() {
                // Multi-run comparison mode: resolve playhead track distance and highlight matching
                // points & comet trails across every compared run simultaneously.
                let playhead_dist_m = cached
                    .run_slices
                    .iter()
                    .find(|s| {
                        s.start_idx < s.end_idx
                            && setpoint_ms >= s.start_utc_ms
                            && setpoint_ms <= s.end_utc_ms
                    })
                    .and_then(|s| {
                        let ts = &timestamps_ms[s.start_idx..s.end_idx];
                        let ds = &cached.distances_m[s.start_idx..s.end_idx];
                        interpolate_distance_at_ms_xy(ts, ds, setpoint_ms)
                    })
                    .or_else(|| {
                        cached
                            .ref_distance_lookup
                            .as_ref()
                            .and_then(|(ts, ds)| interpolate_distance_at_ms_xy(ts, ds, setpoint_ms))
                    });

                for slice in &cached.run_slices {
                    if slice.start_idx >= slice.end_idx {
                        continue;
                    }
                    let slice_ts = &timestamps_ms[slice.start_idx..slice.end_idx];
                    let slice_ds = &cached.distances_m[slice.start_idx..slice.end_idx];
                    let local_play_idx = if let Some(d_target) = playhead_dist_m {
                        slice_ds
                            .partition_point(|&d| d <= d_target)
                            .saturating_sub(1)
                            .min(slice_ds.len() - 1)
                    } else {
                        slice_ts
                            .partition_point(|&t| t <= setpoint_ms)
                            .saturating_sub(1)
                            .min(slice_ts.len() - 1)
                    };
                    let play_idx = slice.start_idx + local_play_idx;
                    let play_t = timestamps_ms[play_idx];
                    let trail_start = play_t.saturating_sub(COMET_TRAIL_MS);
                    let local_lo = slice_ts.partition_point(|&t| t < trail_start);
                    let lo = slice.start_idx + local_lo;
                    let hi = (play_idx + 1).min(slice.end_idx);
                    if lo < hi {
                        let comet_screen: Vec<eframe::egui::Pos2> = (lo..hi)
                            .map(|i| {
                                transform.position_from_point(&egui_plot::PlotPoint::new(
                                    x_vals[i], y_vals[i],
                                ))
                            })
                            .collect();
                        if comet_screen.len() >= 2 {
                            painter.add(eframe::egui::Shape::line(
                                comet_screen.clone(),
                                eframe::egui::Stroke::new(
                                    1.8_f32,
                                    slice.color.gamma_multiply(0.85),
                                ),
                            ));
                        }
                        for pos in comet_screen {
                            painter.circle_filled(pos, 3.0_f32, slice.color);
                        }
                    }

                    let pos = transform.position_from_point(&egui_plot::PlotPoint::new(
                        x_vals[play_idx],
                        y_vals[play_idx],
                    ));
                    painter.circle_filled(pos, 5.2_f32, slice.color);
                    painter.circle_stroke(
                        pos,
                        6.4_f32,
                        eframe::egui::Stroke::new(2.2_f32, playhead_col),
                    );
                    painter.circle_stroke(
                        pos,
                        7.8_f32,
                        eframe::egui::Stroke::new(1.3_f32, eframe::egui::Color32::BLACK),
                    );
                }

                // Synchronized Hover marker across compared runs
                let hover_dist_m = view.hover_distance_m().or_else(|| {
                    let h_ms = hover_ms?;
                    cached
                        .run_slices
                        .iter()
                        .find(|s| {
                            s.start_idx < s.end_idx
                                && h_ms >= s.start_utc_ms
                                && h_ms <= s.end_utc_ms
                        })
                        .and_then(|s| {
                            let ts = &timestamps_ms[s.start_idx..s.end_idx];
                            let ds = &cached.distances_m[s.start_idx..s.end_idx];
                            interpolate_distance_at_ms_xy(ts, ds, h_ms)
                        })
                        .or_else(|| {
                            cached
                                .ref_distance_lookup
                                .as_ref()
                                .and_then(|(ts, ds)| interpolate_distance_at_ms_xy(ts, ds, h_ms))
                        })
                });
                if let Some(d_hover) = hover_dist_m {
                    for slice in &cached.run_slices {
                        if slice.start_idx >= slice.end_idx {
                            continue;
                        }
                        let slice_ds = &cached.distances_m[slice.start_idx..slice.end_idx];
                        let local_h_idx = slice_ds
                            .partition_point(|&d| d <= d_hover)
                            .saturating_sub(1)
                            .min(slice_ds.len() - 1);
                        let h_idx = slice.start_idx + local_h_idx;
                        let pos = transform.position_from_point(&egui_plot::PlotPoint::new(
                            x_vals[h_idx],
                            y_vals[h_idx],
                        ));
                        painter.circle_filled(pos, 4.8_f32, slice.color);
                        painter.circle_stroke(
                            pos,
                            6.0_f32,
                            eframe::egui::Stroke::new(2.0_f32, hover_col),
                        );
                        painter.circle_stroke(
                            pos,
                            7.2_f32,
                            eframe::egui::Stroke::new(1.2_f32, eframe::egui::Color32::WHITE),
                        );
                    }
                }
            } else if !timestamps_ms.is_empty() {
                // Single-run comet trail & high-contrast Playhead bullseye
                let hi = timestamps_ms.partition_point(|&t| t <= setpoint_ms);
                let play_idx = hi.saturating_sub(1).min(timestamps_ms.len() - 1);
                let play_t = timestamps_ms[play_idx];
                let trail_start = play_t.saturating_sub(COMET_TRAIL_MS);
                let lo = timestamps_ms.partition_point(|&t| t < trail_start);
                let trail_hi = (play_idx + 1).min(timestamps_ms.len());
                if lo < trail_hi {
                    let comet_screen: Vec<eframe::egui::Pos2> = (lo..trail_hi)
                        .map(|i| {
                            transform.position_from_point(&egui_plot::PlotPoint::new(
                                x_vals[i], y_vals[i],
                            ))
                        })
                        .collect();
                    if comet_screen.len() >= 2 {
                        painter.add(eframe::egui::Shape::line(
                            comet_screen.clone(),
                            eframe::egui::Stroke::new(1.8_f32, playhead_col.gamma_multiply(0.72)),
                        ));
                    }
                    let comet_dot_col = playhead_col.gamma_multiply(0.9);
                    for pos in comet_screen {
                        painter.circle_filled(pos, 3.4_f32, comet_dot_col);
                    }
                }

                let pos = transform.position_from_point(&egui_plot::PlotPoint::new(
                    x_vals[play_idx],
                    y_vals[play_idx],
                ));
                painter.circle_filled(pos, 5.8_f32, playhead_col);
                painter.circle_stroke(
                    pos,
                    5.8_f32,
                    eframe::egui::Stroke::new(1.8_f32, eframe::egui::Color32::BLACK),
                );
                painter.circle_stroke(
                    pos,
                    7.2_f32,
                    eframe::egui::Stroke::new(1.3_f32, eframe::egui::Color32::WHITE),
                );

                // Synchronized Hover Crosshair marker
                let h_idx_opt = if let Some(d_hover) = view.hover_distance_m()
                    && !cached.distances_m.is_empty()
                {
                    Some(
                        cached
                            .distances_m
                            .partition_point(|&d| d <= d_hover)
                            .saturating_sub(1)
                            .min(cached.distances_m.len() - 1),
                    )
                } else {
                    hover_ms.map(|h_ms| {
                        timestamps_ms
                            .partition_point(|&t| t <= h_ms)
                            .saturating_sub(1)
                            .min(timestamps_ms.len() - 1)
                    })
                };
                if let Some(h_idx) = h_idx_opt {
                    let pos = transform.position_from_point(&egui_plot::PlotPoint::new(
                        x_vals[h_idx],
                        y_vals[h_idx],
                    ));
                    painter.circle_filled(pos, 5.6_f32, hover_col);
                    painter.circle_stroke(
                        pos,
                        6.8_f32,
                        eframe::egui::Stroke::new(1.5_f32, eframe::egui::Color32::WHITE),
                    );
                }
            }

            // Top-right badge for trendline fit equation / R^2 and active filter
            let is_dark = ui.visuals().dark_mode;
            let fit_text_col = if is_dark {
                eframe::egui::Color32::from_rgb(245, 158, 11)
            } else {
                eframe::egui::Color32::from_rgb(180, 83, 9)
            };
            let filter_text_col = if is_dark {
                eframe::egui::Color32::from_rgb(56, 189, 248)
            } else {
                eframe::egui::Color32::from_rgb(3, 105, 161)
            };
            let mut top_right_lines: Vec<(String, eframe::egui::Color32)> = Vec::new();
            if let Some((d0, d1)) = corner_win
                && !cached.run_slices.is_empty()
            {
                top_right_lines.push((format!("Corner: {d0:.0}-{d1:.0} m"), filter_text_col));
            }
            if let Some(fit) = &cached.fit_result {
                top_right_lines.push((fit.label.clone(), fit_text_col));
            }
            if let Some(f_expr) = self.filter_expr.as_deref() {
                let short = if f_expr.len() > 42 {
                    format!("Filter: {}...", &f_expr[..39])
                } else {
                    format!("Filter: {f_expr}")
                };
                top_right_lines.push((
                    format!("{short} (n={})", timestamps_ms.len()),
                    filter_text_col,
                ));
            }
            if !top_right_lines.is_empty() {
                let font = eframe::egui::FontId::monospace(10.5);
                let mut galleys = Vec::with_capacity(top_right_lines.len());
                let mut max_w = 0.0_f32;
                for (text, color) in top_right_lines {
                    let g = painter.layout_no_wrap(text, font.clone(), color);
                    max_w = max_w.max(g.size().x);
                    galleys.push((color, g));
                }
                let pad = eframe::egui::vec2(7.0, 5.0);
                let row_h = 14.5_f32;
                let box_w = (max_w + pad.x * 2.0).min((frame.width() - 16.0).max(80.0));
                let box_h = galleys.len() as f32 * row_h + pad.y * 2.0;
                let rect = eframe::egui::Rect::from_min_size(
                    eframe::egui::pos2(frame.right() - box_w - 8.0, frame.top() + 8.0),
                    eframe::egui::vec2(box_w, box_h),
                );
                painter.rect(
                    rect,
                    4.0,
                    theme.panel_color().gamma_multiply(0.90),
                    eframe::egui::Stroke::new(1.0_f32, text_color.linear_multiply(0.25)),
                    eframe::egui::StrokeKind::Inside,
                );
                let mut y = rect.top() + pad.y;
                for (color, g) in galleys {
                    painter.galley(eframe::egui::pos2(rect.left() + pad.x, y), g, color);
                    y += row_h;
                }
            }

            // Bottom-left compared-run legend when color_by_run is active with 2+ runs
            if !cached.run_legend.is_empty() {
                let font = eframe::egui::FontId::monospace(10.0);
                let mut galleys = Vec::with_capacity(cached.run_legend.len());
                let mut max_w = 0.0_f32;
                for (name, color, _count) in &cached.run_legend {
                    let text = crate::workspace::compact_lap_name(name).to_owned();
                    let g = painter.layout_no_wrap(text, font.clone(), *color);
                    max_w = max_w.max(g.size().x);
                    galleys.push((*color, g));
                }
                let pad = eframe::egui::vec2(7.0, 5.0);
                let row_h = 14.0_f32;
                let box_w = (max_w + pad.x * 2.0 + 12.0).min((frame.width() - 16.0).max(80.0));
                let box_h = galleys.len() as f32 * row_h + pad.y * 2.0;
                let rect = eframe::egui::Rect::from_min_size(
                    eframe::egui::pos2(frame.left() + 8.0, frame.bottom() - box_h - 8.0),
                    eframe::egui::vec2(box_w, box_h),
                );
                painter.rect(
                    rect,
                    4.0,
                    theme.panel_color().gamma_multiply(0.90),
                    eframe::egui::Stroke::new(1.0_f32, text_color.linear_multiply(0.25)),
                    eframe::egui::StrokeKind::Inside,
                );
                let mut y = rect.top() + pad.y;
                for (color, g) in galleys {
                    painter.circle_filled(
                        eframe::egui::pos2(rect.left() + pad.x + 3.0, y + 6.0),
                        3.5_f32,
                        color,
                    );
                    painter.galley(eframe::egui::pos2(rect.left() + pad.x + 11.0, y), g, color);
                    y += row_h;
                }
            }
        }
        self.bounds_override = next_bounds_override;

        egui_tiles::UiResponse::None
    }

    /// Export the currently plotted scatter points, fit curve, and reference overlays as a
    /// standalone SVG string for Design Finals documentation and slides.
    pub fn export_svg(&self) -> Option<String> {
        let cached = self.cached_data.as_ref()?;
        let width = 720.0_f64;
        let height = 520.0_f64;
        let pad_l = 64.0_f64;
        let pad_r = 24.0_f64;
        let pad_t = 36.0_f64;
        let pad_b = 48.0_f64;
        let plot_w = width - pad_l - pad_r;
        let plot_h = height - pad_t - pad_b;

        let ([x_min, x_max], [y_min, y_max]) = self.bounds_override.unwrap_or((
            [cached.x_bounds.0, cached.x_bounds.1],
            [cached.y_bounds.0, cached.y_bounds.1],
        ));
        let x_span = (x_max - x_min).abs().max(1e-6);
        let y_span = (y_max - y_min).abs().max(1e-6);
        let sx = |x: f64| pad_l + ((x - x_min) / x_span).clamp(0.0, 1.0) * plot_w;
        let sy = |y: f64| pad_t + (1.0 - (y - y_min) / y_span).clamp(0.0, 1.0) * plot_h;

        let mut svg = String::with_capacity(16384);
        svg.push_str(&format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {width} {height}\" width=\"{width}\" height=\"{height}\" font-family=\"ui-monospace, SFMono-Regular, Menlo, monospace\">\n"
        ));
        svg.push_str(&format!(
            "  <rect width=\"{width}\" height=\"{height}\" fill=\"#ffffff\"/>\n"
        ));
        svg.push_str(&format!(
            "  <text x=\"{pad_l}\" y=\"22\" font-size=\"13\" font-weight=\"600\" fill=\"#0f172a\">{}</text>\n",
            escape_svg(&self.title)
        ));
        svg.push_str(&format!(
            "  <rect x=\"{pad_l}\" y=\"{pad_t}\" width=\"{plot_w}\" height=\"{plot_h}\" fill=\"#f8fafc\" stroke=\"#cbd5e1\" stroke-width=\"1\"/>\n"
        ));

        for (color, pts) in &cached.color_bins {
            let [r, g, b, _] = color.to_array();
            for &[x, y] in pts.iter().take(2000) {
                if x >= x_min && x <= x_max && y >= y_min && y <= y_max {
                    svg.push_str(&format!(
                        "  <circle cx=\"{:.1}\" cy=\"{:.1}\" r=\"2.0\" fill=\"rgb({r},{g},{b})\" fill-opacity=\"0.7\"/>\n",
                        sx(x),
                        sy(y)
                    ));
                }
            }
        }

        if let Some(fit) = &cached.fit_result
            && fit.curve_points.len() >= 2
        {
            let pts_str: String = fit
                .curve_points
                .iter()
                .map(|&[x, y]| format!("{:.1},{:.1}", sx(x), sy(y)))
                .collect::<Vec<_>>()
                .join(" ");
            svg.push_str(&format!(
                "  <polyline fill=\"none\" stroke=\"#d97706\" stroke-width=\"2\" points=\"{pts_str}\"/>\n"
            ));
            svg.push_str(&format!(
                "  <text x=\"{:.1}\" y=\"{:.1}\" font-size=\"10\" text-anchor=\"end\" fill=\"#b45309\">{}</text>\n",
                pad_l + plot_w - 6.0,
                pad_t + 14.0,
                escape_svg(&fit.label)
            ));
        }

        svg.push_str(&format!(
            "  <text x=\"{:.1}\" y=\"{:.1}\" font-size=\"11\" text-anchor=\"middle\" fill=\"#334155\">{} ({x_min:.2} .. {x_max:.2})</text>\n",
            pad_l + plot_w * 0.5,
            height - 14.0,
            escape_svg(&self.x_signal)
        ));
        svg.push_str(&format!(
            "  <text x=\"18\" y=\"{:.1}\" font-size=\"11\" text-anchor=\"middle\" fill=\"#334155\" transform=\"rotate(-90 18 {:.1})\">{} ({y_min:.2} .. {y_max:.2})</text>\n",
            pad_t + plot_h * 0.5,
            pad_t + plot_h * 0.5,
            escape_svg(&self.y_signal)
        ));
        svg.push_str("</svg>\n");
        Some(svg)
    }

    fn show_signal_picker(
        &mut self,
        ui: &mut eframe::egui::Ui,
        slot: ScatterAxisSlot,
        view: &workspace_view::WorkspaceDataView<'_>,
    ) {
        let prompt = format!("Select signal for {}:", slot.label());
        match ui::message_picker::show_signal_picker(
            ui,
            ("xy_scatter_picker", self.instance_num),
            &prompt,
            true,
            false,
            &mut self.search_query,
            view,
        ) {
            ui::message_picker::SignalPickerAction::None => {}
            ui::message_picker::SignalPickerAction::Cancelled => {
                self.picker_slot = None;
            }
            ui::message_picker::SignalPickerAction::Picked(picked) => {
                self.set_axis_signal(slot, picked.signal_id);
                self.picker_slot = None;
            }
        }
    }
}

fn is_imu_accel_signal(sig_id: &str) -> bool {
    sig_id
        .trim_start_matches('-')
        .starts_with("IMU_acceleration.")
}

fn compute_axis_bounds(vals: &[f64]) -> (f64, f64) {
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for &v in vals {
        if v.is_finite() {
            lo = lo.min(v);
            hi = hi.max(v);
        }
    }
    if !lo.is_finite() || !hi.is_finite() {
        return (-1.0, 1.0);
    }
    let span = (hi - lo).abs();
    let pad = if span < 1e-6 {
        (lo.abs() * 0.05).max(1.0)
    } else {
        span * 0.06
    };
    (lo - pad, hi + pad)
}

/// Lazily build and cache a tiny 32×32 white anti-aliased circle sprite texture on the `egui::Context`
/// so all scatter plots can draw smooth circular markers at 2 triangles per point.
fn scatter_circle_texture_id(ctx: &eframe::egui::Context) -> eframe::egui::TextureId {
    let cache_id = eframe::egui::Id::new("xy_scatter_circle_sprite_v1");
    if let Some(handle) = ctx.data(|d| d.get_temp::<eframe::egui::TextureHandle>(cache_id)) {
        return handle.id();
    }

    const SIZE: usize = 32;
    let center = (SIZE as f32 - 1.0) * 0.5;
    let inner_r = 12.2_f32;
    let outer_r = 14.8_f32;
    let mut rgba = vec![0u8; SIZE * SIZE * 4];
    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();
            let alpha = if dist <= inner_r {
                1.0_f32
            } else if dist >= outer_r {
                0.0_f32
            } else {
                let t = (dist - inner_r) / (outer_r - inner_r);
                // Smoothstep falloff for crisp anti-aliased disc edges
                1.0 - t * t * (3.0 - 2.0 * t)
            };
            let idx = (y * SIZE + x) * 4;
            rgba[idx] = 255;
            rgba[idx + 1] = 255;
            rgba[idx + 2] = 255;
            rgba[idx + 3] = (alpha * 255.0).round() as u8;
        }
    }

    let image = eframe::egui::ColorImage::from_rgba_unmultiplied([SIZE, SIZE], &rgba);
    let handle = ctx.load_texture(
        "xy_scatter_circle_sprite",
        image,
        eframe::egui::TextureOptions::LINEAR,
    );
    let id = handle.id();
    ctx.data_mut(|d| d.insert_temp(cache_id, handle));
    id
}

fn build_g_rings() -> Vec<(String, Vec<[f64; 2]>)> {
    [0.5, 1.0, 1.5]
        .into_iter()
        .map(|radius: f64| {
            let n = 64usize;
            let pts = (0..=n)
                .map(|i| {
                    let theta = (i as f64) * TAU / (n as f64);
                    [radius * theta.cos(), radius * theta.sin()]
                })
                .collect();
            (format!("{radius:.1}g"), pts)
        })
        .collect()
}

/// Smooth Blue -> Cyan -> Green -> Yellow -> Red gradient for `t in [0.0, 1.0]`.
pub fn scalar_to_color(t: f32) -> eframe::egui::Color32 {
    let t = t.clamp(0.0, 1.0);
    let (r, g, b) = if t < 0.25 {
        let u = t / 0.25;
        (40.0 * (1.0 - u), 110.0 + 130.0 * u, 245.0)
    } else if t < 0.5 {
        let u = (t - 0.25) / 0.25;
        (40.0 * u, 240.0, 245.0 * (1.0 - u) + 80.0 * u)
    } else if t < 0.75 {
        let u = (t - 0.5) / 0.25;
        (40.0 + 215.0 * u, 240.0 - 25.0 * u, 80.0 * (1.0 - u))
    } else {
        let u = (t - 0.75) / 0.25;
        (255.0, 215.0 * (1.0 - u) + 55.0 * u, 50.0 * u)
    };
    eframe::egui::Color32::from_rgb(r as u8, g as u8, b as u8)
}

fn interpolate_distance_at_ms_xy(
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

fn interpolate_ms_at_distance_xy(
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

fn compute_scatter_distances(
    view: &workspace_view::WorkspaceDataView<'_>,
    range: std::ops::RangeInclusive<i64>,
    resolution: daqcore::router::Resolution,
    sample_timestamps_ms: &[i64],
) -> (Vec<i64>, Vec<f64>, Vec<f64>) {
    let mut spd_dist =
        view.query_signal_vs_distance("vd.speed_mps", "vd.speed_mps", range.clone(), resolution);
    if spd_dist.distances_m.is_empty() {
        spd_dist = view.query_signal_vs_distance(
            "gps_speed_heading.gps_speed",
            "gps_speed_heading.gps_speed",
            range.clone(),
            resolution,
        );
    }
    let lookup_ts = spd_dist.timestamps_ms;
    let lookup_ds = spd_dist.distances_m;
    let start_ms = *range.start();
    let sample_dists: Vec<f64> = sample_timestamps_ms
        .iter()
        .map(|&t| {
            interpolate_distance_at_ms_xy(&lookup_ts, &lookup_ds, t)
                .unwrap_or_else(|| ((t - start_ms).max(0) as f64) / 1000.0)
        })
        .collect();
    (lookup_ts, lookup_ds, sample_dists)
}

#[allow(clippy::too_many_arguments)]
fn query_filtered_xy_range(
    view: &workspace_view::WorkspaceDataView<'_>,
    x_signal: &str,
    y_signal: &str,
    z_signal: Option<&str>,
    filter_ast: Option<&daqcore::analysis::Expr>,
    range: std::ops::RangeInclusive<i64>,
    resolution: daqcore::router::Resolution,
    staleness_ms: i64,
    max_pts: usize,
) -> (Vec<i64>, Vec<f64>, Vec<f64>, Option<Vec<f64>>) {
    let x_series = view.query_signal_range(x_signal, range.clone(), resolution);
    let y_series = view.query_signal_range(y_signal, range.clone(), resolution);

    let mut timestamps_ms: Vec<i64>;
    let mut x_vals: Vec<f64>;
    let mut y_vals: Vec<f64>;
    let mut z_vals: Option<Vec<f64>> = None;

    if let Some(z_sig) = z_signal {
        let z_series = view.query_signal_range(z_sig, range.clone(), resolution);
        let aligned_xyz =
            daqcore::analysis::align_xyz_triples(&x_series, &y_series, &z_series, staleness_ms);
        if !aligned_xyz.timestamps_ms.is_empty() {
            timestamps_ms = aligned_xyz.timestamps_ms;
            x_vals = aligned_xyz.x_values;
            y_vals = aligned_xyz.y_values;
            z_vals = Some(aligned_xyz.z_values);
        } else {
            let aligned_xy = daqcore::analysis::align_xy_pairs(&x_series, &y_series, staleness_ms);
            timestamps_ms = aligned_xy.timestamps_ms;
            x_vals = aligned_xy.x_values;
            y_vals = aligned_xy.y_values;
        }
    } else {
        let aligned_xy = daqcore::analysis::align_xy_pairs(&x_series, &y_series, staleness_ms);
        timestamps_ms = aligned_xy.timestamps_ms;
        x_vals = aligned_xy.x_values;
        y_vals = aligned_xy.y_values;
    }

    if let Some(ast) = filter_ast
        && !timestamps_ms.is_empty()
        && let Ok(filter_series) = view.router.formula_engine().evaluate_expr_with(
            ast,
            &daqcore::analysis::TargetGrid::Union,
            resolution,
            |raw_sig| view.query_signal_range(raw_sig, range.clone(), resolution),
        )
    {
        let (f_ts, f_vals) = extract_series_points(&filter_series);
        let effective_staleness = resolution
            .bucket_width_ms()
            .map_or(staleness_ms, |bw| staleness_ms.max(bw * 2));
        apply_filter_mask(
            &mut timestamps_ms,
            &mut x_vals,
            &mut y_vals,
            &mut z_vals,
            &f_ts,
            &f_vals,
            effective_staleness,
        );
    }

    if timestamps_ms.len() > max_pts {
        let step = timestamps_ms.len().div_ceil(max_pts).max(1);
        timestamps_ms = timestamps_ms.into_iter().step_by(step).collect();
        x_vals = x_vals.into_iter().step_by(step).collect();
        y_vals = y_vals.into_iter().step_by(step).collect();
        if let Some(zv) = z_vals {
            z_vals = Some(zv.into_iter().step_by(step).collect());
        }
    }

    (timestamps_ms, x_vals, y_vals, z_vals)
}

fn extract_series_points(series: &daqcore::router::SignalSeries) -> (Vec<i64>, Vec<f64>) {
    match series {
        daqcore::router::SignalSeries::Exact {
            timestamps_ms,
            values,
        } => (timestamps_ms.clone(), values.clone()),
        daqcore::router::SignalSeries::Envelope(buckets) => (
            buckets.iter().map(|b| b.utc_ms).collect(),
            buckets.iter().map(|b| b.mean).collect(),
        ),
    }
}

/// Keep only `(t, x, y, [z])` points where the nearest-neighbor filter sample within
/// `max_staleness_ms` is finite and strictly positive (`> 0.0`).
pub fn apply_filter_mask(
    timestamps_ms: &mut Vec<i64>,
    x_vals: &mut Vec<f64>,
    y_vals: &mut Vec<f64>,
    z_vals: &mut Option<Vec<f64>>,
    filter_ts: &[i64],
    filter_vals: &[f64],
    max_staleness_ms: i64,
) {
    if filter_ts.is_empty() || filter_vals.len() != filter_ts.len() {
        timestamps_ms.clear();
        x_vals.clear();
        y_vals.clear();
        if let Some(zv) = z_vals.as_mut() {
            zv.clear();
        }
        return;
    }
    let mut keep_ts = Vec::with_capacity(timestamps_ms.len());
    let mut keep_x = Vec::with_capacity(x_vals.len());
    let mut keep_y = Vec::with_capacity(y_vals.len());
    let mut keep_z = z_vals.as_ref().map(|z| Vec::with_capacity(z.len()));
    let mut fi = 0usize;

    for i in 0..timestamps_ms.len() {
        let t = timestamps_ms[i];
        while fi + 1 < filter_ts.len() && (filter_ts[fi + 1] - t).abs() <= (filter_ts[fi] - t).abs()
        {
            fi += 1;
        }
        let dt = (filter_ts[fi] - t).abs();
        let fv = filter_vals[fi];
        if dt <= max_staleness_ms && fv.is_finite() && fv > 0.0 {
            keep_ts.push(t);
            keep_x.push(x_vals[i]);
            keep_y.push(y_vals[i]);
            if let (Some(kz), Some(zv)) = (keep_z.as_mut(), z_vals.as_ref()) {
                kz.push(zv[i]);
            }
        }
    }
    *timestamps_ms = keep_ts;
    *x_vals = keep_x;
    *y_vals = keep_y;
    *z_vals = keep_z;
}

/// Fit an OLS linear (`y = m*x + b`) or quadratic (`y = a*x^2 + b*x + c`) trendline to
/// finite `(x, y)` pairs, returning coefficients, `R^2`, formatted equation label, and a
/// smooth curve across `[min_x, max_x]`.
pub fn fit_scatter_curve(xs: &[f64], ys: &[f64], mode: ScatterFitMode) -> Option<ScatterFitResult> {
    if mode == ScatterFitMode::None || xs.len() != ys.len() {
        return None;
    }
    let pairs: Vec<(f64, f64)> = xs
        .iter()
        .copied()
        .zip(ys.iter().copied())
        .filter(|(x, y)| x.is_finite() && y.is_finite())
        .collect();
    let min_pts = match mode {
        ScatterFitMode::None => return None,
        ScatterFitMode::Linear => 2,
        ScatterFitMode::Quadratic => 3,
    };
    if pairs.len() < min_pts {
        return None;
    }

    let n = pairs.len() as f64;
    let x_min = pairs.iter().map(|(x, _)| *x).fold(f64::INFINITY, f64::min);
    let x_max = pairs
        .iter()
        .map(|(x, _)| *x)
        .fold(f64::NEG_INFINITY, f64::max);
    if (x_max - x_min).abs() < 1e-12 {
        return None;
    }
    let y_mean = pairs.iter().map(|(_, y)| *y).sum::<f64>() / n;
    let ss_tot: f64 = pairs.iter().map(|(_, y)| (y - y_mean).powi(2)).sum();

    match mode {
        ScatterFitMode::None => None,
        ScatterFitMode::Linear => {
            let x_mean = pairs.iter().map(|(x, _)| *x).sum::<f64>() / n;
            let mut sxx = 0.0;
            let mut sxy = 0.0;
            for &(x, y) in &pairs {
                let dx = x - x_mean;
                sxx += dx * dx;
                sxy += dx * (y - y_mean);
            }
            if sxx.abs() < 1e-15 {
                return None;
            }
            let m = sxy / sxx;
            let b = y_mean - m * x_mean;
            let ss_res: f64 = pairs.iter().map(|&(x, y)| (y - (m * x + b)).powi(2)).sum();
            let r2 = if ss_tot > 1e-15 {
                (1.0 - ss_res / ss_tot).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let curve_points = vec![[x_min, m * x_min + b], [x_max, m * x_max + b]];
            let label = format!("y = {m:.4}x {b:+.4}  (R^2 = {r2:.4})");
            Some(ScatterFitResult {
                mode,
                coeffs: vec![m, b],
                r_squared: r2,
                label,
                curve_points,
            })
        }
        ScatterFitMode::Quadratic => {
            // Center x around x_mean for numerical stability before transforming back
            let xm = pairs.iter().map(|(x, _)| *x).sum::<f64>() / n;
            let mut s1 = 0.0;
            let mut s2 = 0.0;
            let mut s3 = 0.0;
            let mut s4 = 0.0;
            let mut sy0 = 0.0;
            let mut sy1 = 0.0;
            let mut sy2 = 0.0;
            for &(x, y) in &pairs {
                let u = x - xm;
                let u2 = u * u;
                s1 += u;
                s2 += u2;
                s3 += u2 * u;
                s4 += u2 * u2;
                sy0 += y;
                sy1 += u * y;
                sy2 += u2 * y;
            }
            let mat = [[n, s1, s2], [s1, s2, s3], [s2, s3, s4]];
            let rhs = [sy0, sy1, sy2];
            let [c0, c1, c2] = solve_3x3(mat, rhs)?;
            // Convert y = c0 + c1*(x - xm) + c2*(x - xm)^2 to a*x^2 + b*x + c
            let a = c2;
            let b = c1 - 2.0 * c2 * xm;
            let c = c0 - c1 * xm + c2 * xm * xm;

            let ss_res: f64 = pairs
                .iter()
                .map(|&(x, y)| (y - (a * x * x + b * x + c)).powi(2))
                .sum();
            let r2 = if ss_tot > 1e-15 {
                (1.0 - ss_res / ss_tot).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let steps = 48usize;
            let curve_points: Vec<[f64; 2]> = (0..=steps)
                .map(|i| {
                    let x = x_min + (x_max - x_min) * (i as f64 / steps as f64);
                    [x, a * x * x + b * x + c]
                })
                .collect();
            let label = format!("y = {a:.5}x^2 {b:+.4}x {c:+.4}  (R^2 = {r2:.4})");
            Some(ScatterFitResult {
                mode,
                coeffs: vec![a, b, c],
                r_squared: r2,
                label,
                curve_points,
            })
        }
    }
}

fn solve_3x3(mut a: [[f64; 3]; 3], mut b: [f64; 3]) -> Option<[f64; 3]> {
    for col in 0..3 {
        let mut pivot = col;
        for row in (col + 1)..3 {
            if a[row][col].abs() > a[pivot][col].abs() {
                pivot = row;
            }
        }
        if a[pivot][col].abs() < 1e-15 {
            return None;
        }
        if pivot != col {
            a.swap(col, pivot);
            b.swap(col, pivot);
        }
        let diag = a[col][col];
        for row in (col + 1)..3 {
            let factor = a[row][col] / diag;
            #[allow(clippy::needless_range_loop)]
            for k in col..3 {
                a[row][k] -= factor * a[col][k];
            }
            b[row] -= factor * b[col];
        }
    }
    let mut x = [0.0; 3];
    for row in (0..3).rev() {
        let mut sum = b[row];
        for k in (row + 1)..3 {
            sum -= a[row][k] * x[k];
        }
        x[row] = sum / a[row][row];
        if !x[row].is_finite() {
            return None;
        }
    }
    Some(x)
}

fn escape_svg(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xy_scatter_presets_and_drag_assignment_render_cleanly() {
        let t0 = daqcore::time::Time::from_unix_millis(1_794_500_000_000);
        let router = daqcore::router::VirtualTimelineRouter::live(t0, 30.0).expect("live router");

        let mut scatter = XYScatter::preset_gg_diagram(1);
        assert_eq!(scatter.x_signal, "-IMU_acceleration.Y_axis");
        assert_eq!(scatter.y_signal, "IMU_acceleration.X_axis");
        assert_eq!(
            scatter.z_color_signal.as_deref(),
            Some("gps_speed_heading.gps_speed")
        );

        scatter.apply_dragged_signal(ui::signal_browser::DraggedSignal::Derived {
            signal_id: "vd.understeer_deg".to_owned(),
            label: "Understeer".to_owned(),
            unit: "deg".to_owned(),
        });
        assert_eq!(scatter.x_signal, "vd.understeer_deg");
        assert!(!scatter.equal_aspect);
        assert!(!scatter.show_g_rings);
        assert_eq!(
            scatter.title,
            "XY: vd.understeer_deg vs IMU_acceleration.X_axis"
        );

        let rpm_bounds = compute_axis_bounds(&[0.0, 8800.0]);
        let g_bounds = compute_axis_bounds(&[-1.2, 1.4]);
        assert!(rpm_bounds.1 - rpm_bounds.0 > 8_800.0);
        assert!(g_bounds.1 - g_bounds.0 < 3.5);

        let ctx = eframe::egui::Context::default();
        ui::theme::store_theme(&ctx, ui::theme::ThemeSelection::default().get_colors());
        let view = workspace_view::WorkspaceDataView::new(&router);
        for mut w in [
            XYScatter::preset_gg_diagram(1),
            XYScatter::preset_understeer(2),
            XYScatter::preset_battery_scatter(3),
        ] {
            let raw_input = eframe::egui::RawInput {
                screen_rect: Some(eframe::egui::Rect::from_min_size(
                    eframe::egui::Pos2::ZERO,
                    eframe::egui::vec2(640.0, 480.0),
                )),
                ..Default::default()
            };
            let _ = ctx.run(raw_input, |ctx| {
                eframe::egui::CentralPanel::default().show(ctx, |ui| {
                    let _ = w.show(ui, &view);
                });
            });
        }
    }

    #[test]
    fn linear_and_quadratic_scatter_fits_recover_exact_coefficients() {
        let xs: Vec<f64> = (0..=20).map(|i| i as f64).collect();
        let lin_ys: Vec<f64> = xs.iter().map(|&x| 2.5 * x - 1.25).collect();
        let lin = fit_scatter_curve(&xs, &lin_ys, ScatterFitMode::Linear).expect("linear fit");
        assert!((lin.coeffs[0] - 2.5).abs() < 1e-9);
        assert!((lin.coeffs[1] + 1.25).abs() < 1e-9);
        assert!((lin.r_squared - 1.0).abs() < 1e-9);

        let quad_ys: Vec<f64> = xs.iter().map(|&x| 0.05 * x * x - 0.3 * x + 2.0).collect();
        let quad =
            fit_scatter_curve(&xs, &quad_ys, ScatterFitMode::Quadratic).expect("quadratic fit");
        assert!((quad.coeffs[0] - 0.05).abs() < 1e-9);
        assert!((quad.coeffs[1] + 0.3).abs() < 1e-9);
        assert!((quad.coeffs[2] - 2.0).abs() < 1e-9);
        assert!((quad.r_squared - 1.0).abs() < 1e-9);
        assert_eq!(quad.curve_points.len(), 49);
    }

    #[test]
    fn apply_filter_mask_keeps_only_active_non_stale_points() {
        let mut ts = vec![100, 200, 300, 1000];
        let mut x = vec![1.0, 2.0, 3.0, 4.0];
        let mut y = vec![10.0, 20.0, 30.0, 40.0];
        let mut z = Some(vec![0.1, 0.2, 0.3, 0.4]);
        let f_ts = vec![100, 200, 300];
        let f_vals = vec![1.0, 0.0, 1.0];
        apply_filter_mask(&mut ts, &mut x, &mut y, &mut z, &f_ts, &f_vals, 150);
        assert_eq!(ts, vec![100, 300]);
        assert_eq!(x, vec![1.0, 3.0]);
        assert_eq!(y, vec![10.0, 30.0]);
        assert_eq!(z, Some(vec![0.1, 0.3]));
    }
}
