use crate::{ui, workspace_view};
use eframe::egui::{self, Color32};

#[derive(Debug, Clone, PartialEq)]
pub struct DamperBandStats {
    pub threshold_mms: f64,
    pub hs_rebound_pct: f64,
    pub ls_rebound_pct: f64,
    pub ls_bump_pct: f64,
    pub hs_bump_pct: f64,
    pub total_rebound_pct: f64,
    pub total_bump_pct: f64,
    pub bump_to_rebound_ratio: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HistogramStats {
    pub count: usize,
    pub min: f64,
    pub max: f64,
    pub mean: f64,
    pub std_dev: f64,
    pub rms: f64,
    pub p5: f64,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub damper_bands: Option<DamperBandStats>,
}

#[derive(Debug, Clone)]
pub struct HistogramBin {
    pub lo: f64,
    pub hi: f64,
    pub center: f64,
    pub width: f64,
    pub count: usize,
    pub pct: f64,
}

#[derive(Debug, Clone)]
pub struct HistogramComputation {
    pub bins: Vec<HistogramBin>,
    pub stats: HistogramStats,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HistogramCacheKey {
    start_ms: i64,
    end_ms: i64,
    resolution: daqcore::router::Resolution,
    signal_id: String,
    bin_count: usize,
    symmetric_zero: bool,
    damper_split_key: Option<i64>,
    comparison_keys: Vec<(i64, i64, String)>,
    data_revision: u64,
}

struct CachedHistogramData {
    key: HistogramCacheKey,
    unit: String,
    primary: Option<HistogramComputation>,
    /// Optional per-run histogram series when 2+ runs are compared in the timeline.
    comparison_runs: Vec<(String, Color32, HistogramComputation)>,
}

pub struct Histogram {
    pub title: String,
    instance_num: usize,
    custom_title: bool,
    pub signal_id: String,
    pub bin_count: usize,
    pub percent_mode: bool,
    pub damper_split_mms: Option<f64>,
    pub symmetric_zero: bool,
    picking_signal: bool,
    search_query: String,
    cached_data: Option<CachedHistogramData>,
}

impl Histogram {
    pub fn new(instance_num: usize) -> Self {
        Self::preset_damper_velocity(instance_num, "vd.damper_vel_fl_mms", "Damper Vel FL")
    }

    pub fn new_configured(
        instance_num: usize,
        title: impl Into<String>,
        signal_id: impl Into<String>,
        bin_count: usize,
        percent_mode: bool,
        damper_split_mms: Option<f64>,
        symmetric_zero: bool,
    ) -> Self {
        Self {
            title: title.into(),
            instance_num,
            custom_title: true,
            signal_id: signal_id.into(),
            bin_count: bin_count.clamp(5, 120),
            percent_mode,
            damper_split_mms: damper_split_mms.filter(|v| v.is_finite() && *v > 0.0),
            symmetric_zero,
            picking_signal: false,
            search_query: String::new(),
            cached_data: None,
        }
    }

    pub fn preset_damper_velocity(instance_num: usize, signal_id: &str, short_label: &str) -> Self {
        Self::new_configured(
            instance_num,
            format!("Histogram: {short_label} #{instance_num}"),
            signal_id,
            36,
            true,
            Some(25.0),
            true,
        )
    }

    pub fn preset_speed(instance_num: usize) -> Self {
        Self::new_configured(
            instance_num,
            format!("Histogram: Vehicle Speed #{instance_num}"),
            "vd.speed_mps",
            24,
            true,
            None,
            false,
        )
    }

    pub fn preset_power(instance_num: usize) -> Self {
        Self::new_configured(
            instance_num,
            format!("Histogram: Battery Power #{instance_num}"),
            "battery.power_kw",
            30,
            true,
            None,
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

    pub fn set_signal(&mut self, signal_id: String) {
        self.signal_id = signal_id;
        let is_damper = self.signal_id.contains("damper_vel");
        if is_damper && self.damper_split_mms.is_none() {
            self.damper_split_mms = Some(50.0);
            self.symmetric_zero = true;
        }
        self.custom_title = false;
        self.refresh_title();
        self.cached_data = None;
    }

    fn refresh_title(&mut self) {
        if self.custom_title {
            return;
        }
        self.title = format!("Hist: {}", self.signal_id);
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        view: &workspace_view::WorkspaceDataView<'_>,
    ) -> egui_tiles::UiResponse {
        let pane_rect = ui.max_rect();
        if let Some(payload) =
            egui::DragAndDrop::payload::<ui::signal_browser::DraggedSignal>(ui.ctx())
            && ui.rect_contains_pointer(pane_rect)
        {
            ui.painter().rect_stroke(
                pane_rect.shrink(1.0),
                4.0,
                egui::Stroke::new(2.0_f32, Color32::from_rgb(80, 190, 255)),
                egui::StrokeKind::Inside,
            );
            if ui.input(|i| i.pointer.any_released()) {
                let sig_id = (*payload).clone().signal_id();
                self.set_signal(sig_id);
                let _ =
                    egui::DragAndDrop::take_payload::<ui::signal_browser::DraggedSignal>(ui.ctx());
            }
        }

        ui.spacing_mut().item_spacing = egui::vec2(4.0, 2.0);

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

        let width_px = ui.available_width().max(80.0);
        let resolution = view.timeline.resolution_for_width(width_px);
        let range_ms = view.timeline.range_ms();
        let cache_key = HistogramCacheKey {
            start_ms: *range_ms.start(),
            end_ms: *range_ms.end(),
            resolution,
            signal_id: self.signal_id.clone(),
            bin_count: self.bin_count,
            symmetric_zero: self.symmetric_zero,
            damper_split_key: self.damper_split_mms.map(|v| (v * 100.0).round() as i64),
            comparison_keys,
            data_revision: view.data_revision(),
        };

        if self.cached_data.as_ref().is_none_or(|c| c.key != cache_key) {
            let unit = view.resolve_signal_unit(&self.signal_id);
            let mut comparison_runs = Vec::new();
            let primary;

            if comparison_annotations.len() >= 2 {
                let mut raw_runs: Vec<(String, Color32, Vec<f64>)> = Vec::new();
                let mut global_min = f64::INFINITY;
                let mut global_max = f64::NEG_INFINITY;
                for (idx, ann) in comparison_annotations.iter().enumerate() {
                    let ann_end = ann.end_utc_ms.unwrap_or(ann.start_utc_ms + 1_000);
                    let ann_res = daqcore::router::Resolution::for_window_ms(
                        (ann_end - ann.start_utc_ms).max(1),
                        width_px,
                    );
                    let series = view.query_signal_range(
                        &self.signal_id,
                        ann.start_utc_ms..=ann_end,
                        ann_res,
                    );
                    let vals = extract_finite_values(&series);
                    for &v in &vals {
                        global_min = global_min.min(v);
                        global_max = global_max.max(v);
                    }
                    let color = ui::scope::CHANNEL_PALETTE[idx % ui::scope::CHANNEL_PALETTE.len()];
                    let name = if ann.name.trim().is_empty() {
                        format!("Run {}", idx + 1)
                    } else {
                        ann.name.clone()
                    };
                    raw_runs.push((name, color, vals));
                }
                let shared_bounds = (global_min.is_finite() && global_max.is_finite())
                    .then_some((global_min, global_max));
                for (name, color, vals) in raw_runs {
                    if let Some(comp) = compute_histogram(
                        &vals,
                        self.bin_count,
                        self.symmetric_zero,
                        self.damper_split_mms,
                        shared_bounds,
                    ) {
                        comparison_runs.push((name, color, comp));
                    }
                }
                primary = comparison_runs.first().map(|(_, _, c)| c.clone());
            } else {
                let series = view.query_signal(&self.signal_id, resolution);
                let vals = extract_finite_values(&series);
                primary = compute_histogram(
                    &vals,
                    self.bin_count,
                    self.symmetric_zero,
                    self.damper_split_mms,
                    None,
                );
            }

            self.cached_data = Some(CachedHistogramData {
                key: cache_key,
                unit,
                primary,
                comparison_runs,
            });
        }

        // Compact header strip
        let mut preset_choice: Option<u8> = None;
        ui.horizontal_wrapped(|ui| {
            let pill = format!("Signal: {}", self.signal_id);
            if ui
                .selectable_label(self.picking_signal, egui::RichText::new(pill).size(11.0))
                .on_hover_text("Click to choose a signal or drag one from the Signal Browser")
                .clicked()
            {
                self.picking_signal = !self.picking_signal;
            }

            if ui
                .selectable_label(
                    self.percent_mode,
                    egui::RichText::new(if self.percent_mode { "% Time" } else { "Count" })
                        .size(11.0),
                )
                .on_hover_text("Toggle between % of time and raw sample count")
                .clicked()
            {
                self.percent_mode = !self.percent_mode;
            }

            egui::containers::menu::MenuButton::new("…")
                .config(
                    egui::containers::menu::MenuConfig::new()
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside),
                )
                .ui(ui, |ui| {
                    ui.set_min_width(210.0);
                    ui.label(egui::RichText::new("Tab Title").weak().small());
                    ui.horizontal(|ui| {
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.title)
                                .desired_width(145.0)
                                .hint_text("Tab title…"),
                        );
                        if resp.changed() {
                            self.custom_title = !self.title.trim().is_empty();
                        }
                        if self.custom_title && ui.small_button("Auto").clicked() {
                            self.reset_auto_title();
                        }
                    });
                    ui.separator();
                    ui.label(egui::RichText::new("Histogram Presets").weak().small());
                    if ui.button("Damper Velocity FL (4-Band)").clicked() {
                        preset_choice = Some(0);
                        ui.close();
                    }
                    if ui.button("Damper Velocity RL (4-Band)").clicked() {
                        preset_choice = Some(1);
                        ui.close();
                    }
                    if ui.button("Vehicle Speed Distribution").clicked() {
                        preset_choice = Some(2);
                        ui.close();
                    }
                    if ui.button("Battery Power Distribution").clicked() {
                        preset_choice = Some(3);
                        ui.close();
                    }
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.label("Bins:");
                        let mut bins = self.bin_count as i32;
                        if ui
                            .add(egui::DragValue::new(&mut bins).range(5..=120).speed(1))
                            .changed()
                        {
                            self.bin_count = bins.clamp(5, 120) as usize;
                            self.cached_data = None;
                        }
                    });
                    if ui
                        .checkbox(&mut self.symmetric_zero, "Symmetric around 0")
                        .changed()
                    {
                        self.cached_data = None;
                    }
                    let mut damper_enabled = self.damper_split_mms.is_some();
                    if ui
                        .checkbox(&mut damper_enabled, "4-Band Damper Split")
                        .changed()
                    {
                        self.damper_split_mms = damper_enabled.then_some(50.0);
                        if damper_enabled {
                            self.symmetric_zero = true;
                        }
                        self.cached_data = None;
                    }
                    if let Some(thresh) = self.damper_split_mms.as_mut() {
                        ui.horizontal(|ui| {
                            ui.label("HS/LS Split (mm/s):");
                            if ui
                                .add(egui::DragValue::new(thresh).range(5.0..=500.0).speed(2.0))
                                .changed()
                            {
                                self.cached_data = None;
                            }
                        });
                    }
                });
        });

        match preset_choice {
            Some(0) => {
                *self = Self::preset_damper_velocity(
                    self.instance_num,
                    "vd.damper_vel_fl_mms",
                    "Damper Vel FL",
                );
                return egui_tiles::UiResponse::None;
            }
            Some(1) => {
                *self = Self::preset_damper_velocity(
                    self.instance_num,
                    "vd.damper_vel_rl_mms",
                    "Damper Vel RL",
                );
                return egui_tiles::UiResponse::None;
            }
            Some(2) => {
                *self = Self::preset_speed(self.instance_num);
                return egui_tiles::UiResponse::None;
            }
            Some(3) => {
                *self = Self::preset_power(self.instance_num);
                return egui_tiles::UiResponse::None;
            }
            _ => {}
        }

        if self.picking_signal {
            match ui::message_picker::show_signal_picker(
                ui,
                ("histogram_picker", self.instance_num),
                "Select signal for Histogram:",
                true,
                false,
                &mut self.search_query,
                view,
            ) {
                ui::message_picker::SignalPickerAction::None => {}
                ui::message_picker::SignalPickerAction::Cancelled => {
                    self.picking_signal = false;
                }
                ui::message_picker::SignalPickerAction::Picked(picked) => {
                    self.set_signal(picked.signal_id);
                    self.picking_signal = false;
                }
            }
            return egui_tiles::UiResponse::None;
        }

        let Some(cached) = self.cached_data.as_ref() else {
            return egui_tiles::UiResponse::None;
        };

        // Compact statistics strip
        if let Some(primary) = &cached.primary {
            let st = &primary.stats;
            let u = if cached.unit.is_empty() {
                String::new()
            } else {
                format!(" {}", cached.unit)
            };
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    egui::RichText::new(format!(
                        "n={} | mean {:.2}{u} | std {:.2} | rms {:.2} | p5 {:.2} | p50 {:.2} | p95 {:.2} | p99 {:.2}",
                        st.count, st.mean, st.std_dev, st.rms, st.p5, st.p50, st.p95, st.p99
                    ))
                    .monospace()
                    .size(10.5)
                    .weak(),
                );
            });
            if let Some(db) = &st.damper_bands {
                let band_col = if ui.visuals().dark_mode {
                    Color32::from_rgb(245, 158, 11)
                } else {
                    Color32::from_rgb(180, 83, 9)
                };
                ui.horizontal_wrapped(|ui| {
                    let ratio_str = db
                        .bump_to_rebound_ratio
                        .map(|r| format!("{r:.2}:1"))
                        .unwrap_or_else(|| "--".to_owned());
                    ui.label(
                        egui::RichText::new(format!(
                            "HS Reb {:.1}% | LS Reb {:.1}% | LS Bump {:.1}% | HS Bump {:.1}%  (Bump/Reb {ratio_str})",
                            db.hs_rebound_pct, db.ls_rebound_pct, db.ls_bump_pct, db.hs_bump_pct
                        ))
                        .monospace()
                        .size(10.5)
                        .color(band_col),
                    );
                });
            }
        }

        let x_label = if cached.unit.is_empty() {
            self.signal_id.clone()
        } else {
            format!("{} [{}]", self.signal_id, cached.unit)
        };
        let y_label = if self.percent_mode {
            "% Time".to_owned()
        } else {
            "Samples".to_owned()
        };

        let plot_w = ui.available_width().max(60.0);
        let plot_h = ui.available_height().max(60.0);
        let plot = egui_plot::Plot::new(("histogram_plot_v1", self.instance_num))
            .width(plot_w)
            .height(plot_h)
            .x_axis_label(x_label)
            .y_axis_label(y_label)
            .allow_drag(true)
            .allow_zoom(true);

        plot.show(ui, |plot_ui| {
            if cached.comparison_runs.len() >= 2 {
                // Multi-run comparison: draw translucent bars for run 0 + crisp step outlines for all runs
                for (run_idx, (name, color, comp)) in cached.comparison_runs.iter().enumerate() {
                    if run_idx == 0 {
                        let bars: Vec<egui_plot::Bar> = comp
                            .bins
                            .iter()
                            .map(|b| {
                                let y = if self.percent_mode {
                                    b.pct
                                } else {
                                    b.count as f64
                                };
                                egui_plot::Bar::new(b.center, y)
                                    .width(b.width * 0.92)
                                    .fill(color.gamma_multiply(0.35))
                                    .stroke(egui::Stroke::new(1.0_f32, *color))
                            })
                            .collect();
                        plot_ui.bar_chart(egui_plot::BarChart::new(name.clone(), bars));
                    } else {
                        let mut outline: Vec<[f64; 2]> =
                            Vec::with_capacity(comp.bins.len() * 2 + 2);
                        for b in &comp.bins {
                            let y = if self.percent_mode {
                                b.pct
                            } else {
                                b.count as f64
                            };
                            outline.push([b.lo, y]);
                            outline.push([b.hi, y]);
                        }
                        plot_ui.line(
                            egui_plot::Line::new(
                                name.clone(),
                                egui_plot::PlotPoints::from(outline),
                            )
                            .color(*color)
                            .width(2.0_f32),
                        );
                    }
                }
            } else if let Some(primary) = &cached.primary {
                let bars: Vec<egui_plot::Bar> = primary
                    .bins
                    .iter()
                    .map(|b| {
                        let y = if self.percent_mode {
                            b.pct
                        } else {
                            b.count as f64
                        };
                        let col = bin_color(b.center, self.damper_split_mms);
                        egui_plot::Bar::new(b.center, y)
                            .width(b.width * 0.92)
                            .fill(col.gamma_multiply(0.75))
                            .stroke(egui::Stroke::new(1.0_f32, col))
                    })
                    .collect();
                plot_ui.bar_chart(egui_plot::BarChart::new(self.signal_id.clone(), bars));
            }

            if let Some(thresh) = self.damper_split_mms {
                plot_ui.vline(
                    egui_plot::VLine::new("0", 0.0)
                        .color(Color32::from_rgba_unmultiplied(148, 163, 184, 180))
                        .width(1.2_f32),
                );
                for sign in [-1.0, 1.0] {
                    plot_ui.vline(
                        egui_plot::VLine::new(format!("{:+.0} mm/s", sign * thresh), sign * thresh)
                            .color(Color32::from_rgba_unmultiplied(245, 158, 11, 180))
                            .style(egui_plot::LineStyle::dashed_loose())
                            .width(1.1_f32),
                    );
                }
            }
        });

        egui_tiles::UiResponse::None
    }
}

fn bin_color(center: f64, damper_split_mms: Option<f64>) -> Color32 {
    if let Some(thresh) = damper_split_mms {
        if center < -thresh {
            Color32::from_rgb(59, 130, 246) // High-Speed Rebound
        } else if center < 0.0 {
            Color32::from_rgb(56, 189, 248) // Low-Speed Rebound
        } else if center <= thresh {
            Color32::from_rgb(245, 158, 11) // Low-Speed Bump
        } else {
            Color32::from_rgb(239, 68, 68) // High-Speed Bump
        }
    } else {
        Color32::from_rgb(80, 190, 255)
    }
}

fn extract_finite_values(series: &daqcore::router::SignalSeries) -> Vec<f64> {
    match series {
        daqcore::router::SignalSeries::Exact { values, .. } => {
            values.iter().copied().filter(|v| v.is_finite()).collect()
        }
        daqcore::router::SignalSeries::Envelope(buckets) => buckets
            .iter()
            .map(|b| b.mean)
            .filter(|v| v.is_finite())
            .collect(),
    }
}

/// Compute histogram bins, descriptive statistics (`mean`, `std`, `rms`, percentiles), and
/// optional 4-band damper velocity breakdown (`HS/LS Rebound`, `LS/HS Bump`).
pub fn compute_histogram(
    values: &[f64],
    bin_count: usize,
    symmetric_zero: bool,
    damper_split_mms: Option<f64>,
    forced_bounds: Option<(f64, f64)>,
) -> Option<HistogramComputation> {
    let mut sorted: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    if sorted.is_empty() {
        return None;
    }
    sorted.sort_by(|a, b| a.total_cmp(b));
    let n = sorted.len();
    let n_f = n as f64;
    let min_v = sorted[0];
    let max_v = sorted[n - 1];
    let sum: f64 = sorted.iter().sum();
    let sum_sq: f64 = sorted.iter().map(|v| v * v).sum();
    let mean = sum / n_f;
    let rms = (sum_sq / n_f).sqrt();
    let var = (sum_sq / n_f - mean * mean).max(0.0);
    let std_dev = var.sqrt();

    let pct_val = |p: f64| -> f64 {
        let idx = ((p * (n.saturating_sub(1) as f64)).round() as usize).min(n - 1);
        sorted[idx]
    };
    let p5 = pct_val(0.05);
    let p50 = pct_val(0.50);
    let p95 = pct_val(0.95);
    let p99 = pct_val(0.99);

    let damper_bands = damper_split_mms
        .filter(|t| t.is_finite() && *t > 0.0)
        .map(|thresh| {
            let mut hs_reb = 0usize;
            let mut ls_reb = 0usize;
            let mut ls_bump = 0usize;
            let mut hs_bump = 0usize;
            for &v in &sorted {
                if v < -thresh {
                    hs_reb += 1;
                } else if v < 0.0 {
                    ls_reb += 1;
                } else if v <= thresh {
                    ls_bump += 1;
                } else {
                    hs_bump += 1;
                }
            }
            let total_reb = hs_reb + ls_reb;
            let total_bump = ls_bump + hs_bump;
            DamperBandStats {
                threshold_mms: thresh,
                hs_rebound_pct: 100.0 * (hs_reb as f64) / n_f,
                ls_rebound_pct: 100.0 * (ls_reb as f64) / n_f,
                ls_bump_pct: 100.0 * (ls_bump as f64) / n_f,
                hs_bump_pct: 100.0 * (hs_bump as f64) / n_f,
                total_rebound_pct: 100.0 * (total_reb as f64) / n_f,
                total_bump_pct: 100.0 * (total_bump as f64) / n_f,
                bump_to_rebound_ratio: (total_reb > 0)
                    .then(|| (total_bump as f64) / (total_reb as f64)),
            }
        });

    let k = bin_count.clamp(5, 120);
    let (mut lo, mut hi) = forced_bounds.unwrap_or_else(|| {
        // For damper velocity histograms with large sample counts, clip extreme 0.5% single-sample
        // derivative spikes from display bin edges so the core distribution fills the plot.
        if damper_split_mms.is_some() && n >= 40 {
            let p005 = pct_val(0.005);
            let p995 = pct_val(0.995);
            if p995 > p005 {
                let pad = (p995 - p005) * 0.1;
                (p005 - pad, p995 + pad)
            } else {
                (min_v, max_v)
            }
        } else {
            (min_v, max_v)
        }
    });
    if symmetric_zero {
        let abs_max = lo.abs().max(hi.abs()).max(1e-3);
        lo = -abs_max;
        hi = abs_max;
    } else if (hi - lo).abs() < 1e-9 {
        let pad = (lo.abs() * 0.05).max(0.5);
        lo -= pad;
        hi += pad;
    }
    let width = ((hi - lo) / (k as f64)).max(1e-9);
    let mut counts = vec![0usize; k];
    for &v in &sorted {
        let idx = (((v - lo) / width).floor() as isize).clamp(0, (k - 1) as isize) as usize;
        counts[idx] += 1;
    }

    let bins = counts
        .into_iter()
        .enumerate()
        .map(|(i, count)| {
            let b_lo = lo + (i as f64) * width;
            let b_hi = b_lo + width;
            HistogramBin {
                lo: b_lo,
                hi: b_hi,
                center: 0.5 * (b_lo + b_hi),
                width,
                count,
                pct: 100.0 * (count as f64) / n_f,
            }
        })
        .collect();

    Some(HistogramComputation {
        bins,
        stats: HistogramStats {
            count: n,
            min: min_v,
            max: max_v,
            mean,
            std_dev,
            rms,
            p5,
            p50,
            p95,
            p99,
            damper_bands,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damper_histogram_computes_four_bands_and_symmetry() {
        let samples = vec![-120.0, -80.0, -20.0, -10.0, 15.0, 30.0, 40.0, 90.0];
        let comp = compute_histogram(&samples, 16, true, Some(50.0), None).expect("histogram");
        assert_eq!(comp.bins.len(), 16);
        assert_eq!(comp.stats.count, 8);
        let db = comp.stats.damper_bands.expect("damper bands");
        // 2 HS Reb (-120,-80) = 25%, 2 LS Reb (-20,-10) = 25%, 3 LS Bump (15,30,40) = 37.5%, 1 HS Bump (90) = 12.5%
        assert!((db.hs_rebound_pct - 25.0).abs() < 1e-9);
        assert!((db.ls_rebound_pct - 25.0).abs() < 1e-9);
        assert!((db.ls_bump_pct - 37.5).abs() < 1e-9);
        assert!((db.hs_bump_pct - 12.5).abs() < 1e-9);
        assert!((db.bump_to_rebound_ratio.unwrap() - 1.0).abs() < 1e-9);
        let total_pct: f64 = comp.bins.iter().map(|b| b.pct).sum();
        assert!((total_pct - 100.0).abs() < 1e-9);
    }

    #[test]
    fn histogram_widget_renders_cleanly_in_headless_egui() {
        let t0 = daqcore::time::Time::from_unix_millis(1_794_500_000_000);
        let router = daqcore::router::VirtualTimelineRouter::live(t0, 30.0).expect("live router");
        let ctx = egui::Context::default();
        ui::theme::store_theme(&ctx, ui::theme::ThemeSelection::default().get_colors());
        let view = workspace_view::WorkspaceDataView::new(&router);
        let mut w = Histogram::new(1);
        let raw_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(640.0, 360.0),
            )),
            ..Default::default()
        };
        let _ = ctx.run(raw_input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let _ = w.show(ui, &view);
            });
        });
    }
}
