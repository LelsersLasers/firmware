use crate::{action, workspace_view};
use eframe::egui::{self, Color32};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LapFilterMode {
    #[default]
    AllRuns,
    LapsOnly,
    StintsOnly,
}

impl LapFilterMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::AllRuns => "All Runs",
            Self::LapsOnly => "Laps",
            Self::StintsOnly => "Stints",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortColumn {
    Chronological,
    Duration,
    Distance,
    NetEnergy,
    RmsPower,
    MaxLatG,
    CoastingPct,
}

#[derive(Debug, Clone)]
pub struct LapSummaryRow {
    pub annotation_id: Option<String>,
    pub name: String,
    pub category: String,
    pub start_utc_ms: i64,
    pub end_utc_ms: i64,
    pub metrics: daqcore::analysis::RunMetrics,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LapSummaryCacheKey {
    data_revision: u64,
    filter_mode: LapFilterMode,
    pack_usable_wh_key: i64,
    viewport_start_ms: i64,
    viewport_end_ms: i64,
    active_track_day_id: Option<String>,
}

struct CachedLapSummary {
    key: LapSummaryCacheKey,
    rows: Vec<LapSummaryRow>,
}

pub struct LapSummary {
    pub title: String,
    instance_num: usize,
    custom_title: bool,
    pub filter_mode: LapFilterMode,
    sort_col: SortColumn,
    sort_asc: bool,
    cached: Option<CachedLapSummary>,
}

impl LapSummary {
    pub fn new(instance_num: usize) -> Self {
        Self {
            title: format!("Lap & Stint Summary #{instance_num}"),
            instance_num,
            custom_title: false,
            filter_mode: LapFilterMode::AllRuns,
            sort_col: SortColumn::Chronological,
            sort_asc: true,
            cached: None,
        }
    }

    pub fn new_configured(
        instance_num: usize,
        title: impl Into<String>,
        filter_mode: LapFilterMode,
    ) -> Self {
        let t = title.into();
        let custom = !t.trim().is_empty();
        Self {
            title: if custom {
                t
            } else {
                format!("Lap & Stint Summary #{instance_num}")
            },
            instance_num,
            custom_title: custom,
            filter_mode,
            sort_col: SortColumn::Chronological,
            sort_asc: true,
            cached: None,
        }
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
        self.title = format!("Lap & Stint Summary #{}", self.instance_num);
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        view: &workspace_view::WorkspaceDataView<'_>,
        action_queue: &mut Vec<action::AppAction>,
    ) -> egui_tiles::UiResponse {
        ui.spacing_mut().item_spacing = egui::vec2(6.0, 3.0);

        let pack_usable_kwh = view
            .router
            .formula_engine()
            .vehicle_params()
            .get_value("pack_usable_kwh")
            .unwrap_or(6.5);
        let range_ms = view.timeline.range_ms();
        let active_day = view.timeline.active_track_day_id().map(str::to_owned);

        let cache_key = LapSummaryCacheKey {
            data_revision: view.data_revision(),
            filter_mode: self.filter_mode,
            pack_usable_wh_key: (pack_usable_kwh * 1000.0).round() as i64,
            viewport_start_ms: *range_ms.start(),
            viewport_end_ms: *range_ms.end(),
            active_track_day_id: active_day.clone(),
        };

        if self.cached.as_ref().is_none_or(|c| c.key != cache_key) {
            let rows = compute_rows(view, self.filter_mode, pack_usable_kwh, active_day.as_deref());
            self.cached = Some(CachedLapSummary {
                key: cache_key,
                rows,
            });
        }

        let selected_ids: Vec<String> = view.timeline.selected_annotation_ids().to_vec();
        let (ann_row_count, has_any_rows) = self.cached.as_ref().map_or((0, false), |c| {
            (
                c.rows.iter().filter(|r| r.annotation_id.is_some()).count(),
                !c.rows.is_empty(),
            )
        });

        // Compact control bar
        let mut copy_csv = false;
        let mut compare_top_two = false;
        ui.horizontal_wrapped(|ui| {
            for mode in [
                LapFilterMode::AllRuns,
                LapFilterMode::LapsOnly,
                LapFilterMode::StintsOnly,
            ] {
                if ui
                    .selectable_label(self.filter_mode == mode, mode.label())
                    .clicked()
                {
                    self.filter_mode = mode;
                    self.cached = None;
                }
            }
            ui.separator();
            if ui
                .small_button("Detect Laps")
                .on_hover_text("Auto-detect GPS laps in the current viewport")
                .clicked()
            {
                action_queue.push(action::AppAction::DetectLaps { gate: None });
            }
            if ann_row_count >= 2
                && ui
                    .small_button("Compare Best 2")
                    .on_hover_text("Select the 2 fastest laps/runs for Scope & Scatter comparison")
                    .clicked()
            {
                compare_top_two = true;
            }
            if !selected_ids.is_empty() && ui.small_button("Clear Compare").clicked() {
                action_queue.push(action::AppAction::ClearComparisonSelection);
            }
            if has_any_rows && ui.small_button("Copy CSV").clicked() {
                copy_csv = true;
            }
        });

        let Some(cached) = self.cached.as_ref() else {
            return egui_tiles::UiResponse::None;
        };

        if copy_csv {
            ui.ctx().copy_text(rows_to_csv(&cached.rows));
        }

        if compare_top_two {
            let mut ranked: Vec<&LapSummaryRow> = cached
                .rows
                .iter()
                .filter(|r| {
                    r.annotation_id.is_some()
                        && r.metrics.duration_s > 1.0
                        && (r.category.eq_ignore_ascii_case("lap") || r.metrics.distance_m >= 100.0)
                })
                .collect();
            let has_laps = ranked.iter().any(|r| r.category.eq_ignore_ascii_case("lap"));
            if has_laps {
                ranked.retain(|r| r.category.eq_ignore_ascii_case("lap"));
                ranked.sort_by(|a, b| a.metrics.duration_s.total_cmp(&b.metrics.duration_s));
            } else {
                // For stints, compare the two longest real driving runs
                ranked.sort_by(|a, b| b.metrics.distance_m.total_cmp(&a.metrics.distance_m));
            }
            action_queue.push(action::AppAction::ClearComparisonSelection);
            for row in ranked.into_iter().take(2) {
                if let Some(id) = &row.annotation_id {
                    action_queue.push(action::AppAction::FocusAnnotation {
                        annotation_id: id.clone(),
                        start_utc_ms: row.start_utc_ms,
                        end_utc_ms: Some(row.end_utc_ms),
                        toggle_compare: true,
                    });
                }
            }
        }

        // Pinned Mean +/- Std KPI strip (always visible without scrolling past 20+ stints)
        let stat_rows: Vec<&LapSummaryRow> = if selected_ids.len() >= 2 {
            cached
                .rows
                .iter()
                .filter(|r| {
                    r.annotation_id
                        .as_ref()
                        .is_some_and(|id| selected_ids.iter().any(|s| s == id))
                })
                .collect()
        } else {
            cached
                .rows
                .iter()
                .filter(|r| r.metrics.distance_m >= 50.0 || cached.rows.len() <= 2)
                .collect()
        };
        if stat_rows.len() >= 2 {
            let ms_of = |f: fn(&LapSummaryRow) -> f64| {
                let vals: Vec<f64> = stat_rows.iter().map(|r| f(r)).collect();
                daqcore::analysis::MeanStd::from_slice(&vals)
            };
            let dur_s = ms_of(|r| r.metrics.duration_s);
            let wh_s = ms_of(|r| r.metrics.net_energy_wh);
            let pwr_s = ms_of(|r| r.metrics.rms_power_kw);
            let lat_s = ms_of(|r| r.metrics.max_lat_g);
            let accent = if ui.visuals().dark_mode {
                Color32::from_rgb(245, 158, 11)
            } else {
                Color32::from_rgb(180, 83, 9)
            };
            let scope_lbl = if selected_ids.len() >= 2 {
                format!("Compared (n={})", stat_rows.len())
            } else {
                format!("Session Runs (n={})", stat_rows.len())
            };
            ui.label(
                egui::RichText::new(format!(
                    "{scope_lbl} Mean ± Std:  Time {} s | Net {} Wh | RMS {} kW | Max |Ay| {} g",
                    format_mean_std(dur_s, 1),
                    format_mean_std(wh_s, 1),
                    format_mean_std(pwr_s, 1),
                    format_mean_std(lat_s, 2),
                ))
                .monospace()
                .size(10.5)
                .color(accent),
            );
        }

        // Build sorted view indices
        let mut order: Vec<usize> = (0..cached.rows.len()).collect();
        order.sort_by(|&a, &b| {
            let ra = &cached.rows[a];
            let rb = &cached.rows[b];
            let ord = match self.sort_col {
                SortColumn::Chronological => ra.start_utc_ms.cmp(&rb.start_utc_ms),
                SortColumn::Duration => ra.metrics.duration_s.total_cmp(&rb.metrics.duration_s),
                SortColumn::Distance => ra.metrics.distance_m.total_cmp(&rb.metrics.distance_m),
                SortColumn::NetEnergy => {
                    ra.metrics.net_energy_wh.total_cmp(&rb.metrics.net_energy_wh)
                }
                SortColumn::RmsPower => {
                    ra.metrics.rms_power_kw.total_cmp(&rb.metrics.rms_power_kw)
                }
                SortColumn::MaxLatG => ra.metrics.max_lat_g.total_cmp(&rb.metrics.max_lat_g),
                SortColumn::CoastingPct => {
                    ra.metrics.coasting_pct.total_cmp(&rb.metrics.coasting_pct)
                }
            };
            if self.sort_asc { ord } else { ord.reverse() }
        });

        // Only compute BEST / Δ Best across actual laps (not heterogeneous stint durations)
        let best_duration_s = cached
            .rows
            .iter()
            .filter(|r| {
                r.annotation_id.is_some()
                    && r.category.eq_ignore_ascii_case("lap")
                    && r.metrics.duration_s > 0.5
            })
            .map(|r| r.metrics.duration_s)
            .fold(f64::INFINITY, f64::min);

        let mut next_sort = None;
        let mut clicked_row: Option<(String, i64, i64, bool)> = None;

        egui::ScrollArea::horizontal()
            .id_salt(("lap_summary_hscroll", self.instance_num))
            .show(ui, |ui| {
                use egui_extras::{Column, TableBuilder};
                let table = TableBuilder::new(ui)
                    .striped(true)
                    .resizable(true)
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .column(Column::exact(32.0)) // Cmp
                    .column(Column::initial(135.0).at_least(90.0)) // Run / Lap
                    .column(Column::initial(64.0).at_least(52.0)) // Time
                    .column(Column::initial(62.0).at_least(52.0)) // Delta
                    .column(Column::initial(62.0).at_least(52.0)) // Dist
                    .column(Column::initial(92.0).at_least(76.0)) // Avg/Max m/s
                    .column(Column::initial(64.0).at_least(54.0)) // Net Wh
                    .column(Column::initial(58.0).at_least(48.0)) // Regen %
                    .column(Column::initial(92.0).at_least(76.0)) // Avg/RMS kW
                    .column(Column::initial(60.0).at_least(50.0)) // Est Laps
                    .column(Column::initial(112.0).at_least(90.0)) // Max G (Ay/Ax/Brk)
                    .column(Column::initial(104.0).at_least(86.0)) // Coast/Brk/Ovlp %
                    .column(Column::initial(108.0).at_least(86.0)) // Peak Temps
                    .column(Column::initial(48.0).at_least(40.0)); // Faults

                table
                    .header(20.0, |mut header| {
                        let mut sort_hdr =
                            |h: &mut egui_extras::TableRow<'_, '_>, label: &str, col: SortColumn| {
                                h.col(|ui| {
                                    let active = self.sort_col == col;
                                    let text = if active {
                                        format!("{label} {}", if self.sort_asc { "^" } else { "v" })
                                    } else {
                                        label.to_owned()
                                    };
                                    if ui
                                        .selectable_label(active, egui::RichText::new(text).strong().small())
                                        .clicked()
                                    {
                                        next_sort = Some(col);
                                    }
                                });
                            };
                        header.col(|ui| {
                            ui.label(egui::RichText::new("Cmp").strong().small());
                        });
                        sort_hdr(&mut header, "Run / Lap", SortColumn::Chronological);
                        sort_hdr(&mut header, "Time (s)", SortColumn::Duration);
                        header.col(|ui| {
                            ui.label(egui::RichText::new("Δ Best").strong().small());
                        });
                        sort_hdr(&mut header, "Dist (m)", SortColumn::Distance);
                        header.col(|ui| {
                            ui.label(egui::RichText::new("Avg/Max m/s").strong().small());
                        });
                        sort_hdr(&mut header, "Net Wh", SortColumn::NetEnergy);
                        header.col(|ui| {
                            ui.label(egui::RichText::new("Regen %").strong().small());
                        });
                        sort_hdr(&mut header, "Avg/RMS kW", SortColumn::RmsPower);
                        header.col(|ui| {
                            ui.label(egui::RichText::new("Est Laps").strong().small());
                        });
                        sort_hdr(&mut header, "Ay/Ax/Brk g", SortColumn::MaxLatG);
                        sort_hdr(&mut header, "Cst/Brk/Ovl%", SortColumn::CoastingPct);
                        header.col(|ui| {
                            ui.label(egui::RichText::new("Pack/IGBT/Mot").strong().small());
                        });
                        header.col(|ui| {
                            ui.label(egui::RichText::new("Flts").strong().small());
                        });
                    })
                    .body(|mut body| {
                        let mono = egui::FontId::monospace(10.5);
                        for &idx in &order {
                            let row = &cached.rows[idx];
                            let m = &row.metrics;
                            let is_selected = row
                                .annotation_id
                                .as_ref()
                                .is_some_and(|id| selected_ids.iter().any(|s| s == id));
                            let is_lap = row.category.eq_ignore_ascii_case("lap");
                            let is_best = is_lap
                                && row.annotation_id.is_some()
                                && best_duration_s.is_finite()
                                && (m.duration_s - best_duration_s).abs() < 1e-3;

                            body.row(20.0, |mut tr| {
                                tr.col(|ui| {
                                    if let Some(id) = &row.annotation_id {
                                        let mut checked = is_selected;
                                        if ui.checkbox(&mut checked, "").changed() {
                                            clicked_row = Some((
                                                id.clone(),
                                                row.start_utc_ms,
                                                row.end_utc_ms,
                                                true,
                                            ));
                                        }
                                    } else {
                                        ui.label(egui::RichText::new("--").weak().small());
                                    }
                                });
                                tr.col(|ui| {
                                    let label = egui::RichText::new(&row.name)
                                        .font(mono.clone())
                                        .color(if is_selected {
                                            Color32::from_rgb(80, 190, 255)
                                        } else if is_best {
                                            Color32::from_rgb(52, 211, 153)
                                        } else {
                                            ui.visuals().text_color()
                                        });
                                    let resp = ui.selectable_label(is_selected, label);
                                    if resp.clicked()
                                        && let Some(id) = &row.annotation_id
                                    {
                                        let shift = ui.input(|i| i.modifiers.shift);
                                        clicked_row = Some((
                                            id.clone(),
                                            row.start_utc_ms,
                                            row.end_utc_ms,
                                            shift,
                                        ));
                                    }
                                });
                                tr.col(|ui| {
                                    ui.label(
                                        egui::RichText::new(format!("{:.2}", m.duration_s))
                                            .font(mono.clone()),
                                    );
                                });
                                tr.col(|ui| {
                                    let delta_str = if is_best {
                                        "BEST".to_owned()
                                    } else if is_lap
                                        && best_duration_s.is_finite()
                                        && row.annotation_id.is_some()
                                    {
                                        format!("{:+.2}s", m.duration_s - best_duration_s)
                                    } else {
                                        "--".to_owned()
                                    };
                                    ui.label(
                                        egui::RichText::new(delta_str)
                                            .font(mono.clone())
                                            .color(if is_best {
                                                Color32::from_rgb(52, 211, 153)
                                            } else {
                                                ui.visuals().weak_text_color()
                                            }),
                                    );
                                });
                                tr.col(|ui| {
                                    ui.label(
                                        egui::RichText::new(format!("{:.0}", m.distance_m))
                                            .font(mono.clone()),
                                    );
                                });
                                tr.col(|ui| {
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "{:.1}/{:.1}",
                                            m.avg_speed_mps, m.max_speed_mps
                                        ))
                                        .font(mono.clone()),
                                    );
                                });
                                tr.col(|ui| {
                                    ui.label(
                                        egui::RichText::new(format!("{:.1}", m.net_energy_wh))
                                            .font(mono.clone()),
                                    );
                                });
                                tr.col(|ui| {
                                    ui.label(
                                        egui::RichText::new(format!("{:.1}%", m.regen_recovery_pct))
                                            .font(mono.clone()),
                                    );
                                });
                                tr.col(|ui| {
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "{:.1}/{:.1}",
                                            m.avg_power_kw, m.rms_power_kw
                                        ))
                                        .font(mono.clone()),
                                    );
                                });
                                tr.col(|ui| {
                                    let s = m
                                        .est_endurance_laps
                                        .map(|l| format!("{l:.1}"))
                                        .unwrap_or_else(|| "--".to_owned());
                                    ui.label(egui::RichText::new(s).font(mono.clone()));
                                });
                                tr.col(|ui| {
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "{:.2}/{:.2}/{:.2}",
                                            m.max_lat_g, m.max_accel_g, m.max_brake_g
                                        ))
                                        .font(mono.clone()),
                                    );
                                });
                                tr.col(|ui| {
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "{:.0}/{:.0}/{:.0}",
                                            m.coasting_pct, m.braking_pct, m.overlap_pct
                                        ))
                                        .font(mono.clone()),
                                    );
                                });
                                tr.col(|ui| {
                                    let fmt_t = |t: Option<f64>| {
                                        t.map(|v| format!("{v:.0}"))
                                            .unwrap_or_else(|| "-".to_owned())
                                    };
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "{}/{}/{}",
                                            fmt_t(m.peak_pack_temp_c),
                                            fmt_t(m.peak_igbt_temp_c),
                                            fmt_t(m.peak_motor_temp_c)
                                        ))
                                        .font(mono.clone()),
                                    );
                                });
                                tr.col(|ui| {
                                    let col = if m.fault_count > 0 {
                                        Color32::from_rgb(239, 68, 68)
                                    } else {
                                        ui.visuals().weak_text_color()
                                    };
                                    ui.label(
                                        egui::RichText::new(m.fault_count.to_string())
                                            .font(mono.clone())
                                            .color(col),
                                    );
                                });
                            });
                        }

                        // Mean +/- Std footer row across compared (or all) runs
                        let stat_rows: Vec<&LapSummaryRow> = if selected_ids.len() >= 2 {
                            cached
                                .rows
                                .iter()
                                .filter(|r| {
                                    r.annotation_id
                                        .as_ref()
                                        .is_some_and(|id| selected_ids.iter().any(|s| s == id))
                                })
                                .collect()
                        } else {
                            cached.rows.iter().collect()
                        };
                        if stat_rows.len() >= 2 {
                            let ms_of = |f: fn(&LapSummaryRow) -> f64| {
                                let vals: Vec<f64> = stat_rows.iter().map(|r| f(r)).collect();
                                daqcore::analysis::MeanStd::from_slice(&vals)
                            };
                            let dur_s = ms_of(|r| r.metrics.duration_s);
                            let dist_s = ms_of(|r| r.metrics.distance_m);
                            let wh_s = ms_of(|r| r.metrics.net_energy_wh);
                            let reg_s = ms_of(|r| r.metrics.regen_recovery_pct);
                            let pwr_s = ms_of(|r| r.metrics.rms_power_kw);
                            let lat_s = ms_of(|r| r.metrics.max_lat_g);
                            let cst_s = ms_of(|r| r.metrics.coasting_pct);
                            let accent = Color32::from_rgb(245, 158, 11);
                            body.row(22.0, |mut tr| {
                                tr.col(|_| {});
                                tr.col(|ui| {
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "Mean ± Std (n={})",
                                            stat_rows.len()
                                        ))
                                        .strong()
                                        .font(mono.clone())
                                        .color(accent),
                                    );
                                });
                                tr.col(|ui| {
                                    ui.label(
                                        egui::RichText::new(format_mean_std(dur_s, 2))
                                            .font(mono.clone())
                                            .color(accent),
                                    );
                                });
                                tr.col(|_| {});
                                tr.col(|ui| {
                                    ui.label(
                                        egui::RichText::new(format_mean_std(dist_s, 0))
                                            .font(mono.clone())
                                            .color(accent),
                                    );
                                });
                                tr.col(|_| {});
                                tr.col(|ui| {
                                    ui.label(
                                        egui::RichText::new(format_mean_std(wh_s, 1))
                                            .font(mono.clone())
                                            .color(accent),
                                    );
                                });
                                tr.col(|ui| {
                                    ui.label(
                                        egui::RichText::new(format_mean_std(reg_s, 1))
                                            .font(mono.clone())
                                            .color(accent),
                                    );
                                });
                                tr.col(|ui| {
                                    ui.label(
                                        egui::RichText::new(format_mean_std(pwr_s, 1))
                                            .font(mono.clone())
                                            .color(accent),
                                    );
                                });
                                tr.col(|_| {});
                                tr.col(|ui| {
                                    ui.label(
                                        egui::RichText::new(format_mean_std(lat_s, 2))
                                            .font(mono.clone())
                                            .color(accent),
                                    );
                                });
                                tr.col(|ui| {
                                    ui.label(
                                        egui::RichText::new(format_mean_std(cst_s, 0))
                                            .font(mono.clone())
                                            .color(accent),
                                    );
                                });
                                tr.col(|_| {});
                                tr.col(|_| {});
                            });
                        }
                    });
            });

        if let Some(col) = next_sort {
            if self.sort_col == col {
                self.sort_asc = !self.sort_asc;
            } else {
                self.sort_col = col;
                self.sort_asc = true;
            }
        }
        if let Some((annotation_id, start_utc_ms, end_utc_ms, toggle_compare)) = clicked_row {
            action_queue.push(action::AppAction::FocusAnnotation {
                annotation_id,
                start_utc_ms,
                end_utc_ms: Some(end_utc_ms),
                toggle_compare,
            });
        }

        egui_tiles::UiResponse::None
    }
}

fn format_mean_std(ms: daqcore::analysis::MeanStd, decimals: usize) -> String {
    if ms.mean.is_finite() && ms.std_dev.is_finite() {
        format!("{:.prec$}±{:.prec$}", ms.mean, ms.std_dev, prec = decimals)
    } else {
        "--".to_owned()
    }
}

fn compute_rows(
    view: &workspace_view::WorkspaceDataView<'_>,
    filter_mode: LapFilterMode,
    pack_usable_kwh: f64,
    active_track_day_id: Option<&str>,
) -> Vec<LapSummaryRow> {
    let all_anns = view.router.all_annotations_cached().unwrap_or_default();
    let fault_anns: Vec<&daqcore::storage::Annotation> = all_anns
        .iter()
        .filter(|a| a.category.eq_ignore_ascii_case("fault"))
        .collect();

    let matching: Vec<&daqcore::storage::Annotation> = all_anns
        .iter()
        .filter(|a| {
            if let Some(day_id) = active_track_day_id
                && a.track_day_id != day_id
            {
                return false;
            }
            let Some(end) = a.end_utc_ms else {
                return false;
            };
            if end <= a.start_utc_ms {
                return false;
            }
            match filter_mode {
                LapFilterMode::AllRuns => {
                    a.category.eq_ignore_ascii_case("lap")
                        || a.category.eq_ignore_ascii_case("driving_stint")
                }
                LapFilterMode::LapsOnly => a.category.eq_ignore_ascii_case("lap"),
                LapFilterMode::StintsOnly => a.category.eq_ignore_ascii_case("driving_stint"),
            }
        })
        .collect();

    if matching.is_empty() {
        let r = view.timeline.range_ms();
        let start = *r.start();
        let end = *r.end();
        if end > start {
            let faults = fault_anns
                .iter()
                .filter(|f| f.start_utc_ms >= start && f.start_utc_ms <= end)
                .count();
            let metrics = query_metrics_for_range(view, start..=end, faults, pack_usable_kwh);
            return vec![LapSummaryRow {
                annotation_id: None,
                name: "Current Viewport".to_owned(),
                category: "viewport".to_owned(),
                start_utc_ms: start,
                end_utc_ms: end,
                metrics,
            }];
        }
        return Vec::new();
    }

    matching
        .into_iter()
        .map(|ann| {
            let start = ann.start_utc_ms;
            let end = ann.end_utc_ms.unwrap_or(start + 1_000);
            let faults = fault_anns
                .iter()
                .filter(|f| f.start_utc_ms >= start && f.start_utc_ms <= end)
                .count();
            let metrics = query_metrics_for_range(view, start..=end, faults, pack_usable_kwh);
            LapSummaryRow {
                annotation_id: Some(ann.id.clone()),
                name: ann.name.clone(),
                category: ann.category.clone(),
                start_utc_ms: start,
                end_utc_ms: end,
                metrics,
            }
        })
        .collect()
}

fn query_metrics_for_range(
    view: &workspace_view::WorkspaceDataView<'_>,
    range: std::ops::RangeInclusive<i64>,
    fault_count: usize,
    pack_usable_kwh: f64,
) -> daqcore::analysis::RunMetrics {
    let span_ms = (*range.end() - *range.start()).max(1);
    let res = if span_ms <= 120_000 {
        daqcore::router::Resolution::FullRes
    } else {
        daqcore::router::Resolution::Overview10Hz
    };
    let speed = view.query_signal_range("vd.speed_mps", range.clone(), res);
    let power = view.query_signal_range("battery.power_kw", range.clone(), res);
    let ax = view.query_signal_range("IMU_acceleration.X_axis", range.clone(), res);
    let ay = view.query_signal_range("IMU_acceleration.Y_axis", range.clone(), res);
    let throttle = view.query_signal_range("pedals.throttle", range.clone(), res);
    let brake = view.query_signal_range("pedals.brake", range.clone(), res);
    let pack_temp = view.query_signal_range("battery.pack_temp_c", range.clone(), res);
    let igbt_temp = view.query_signal_range("thermals.max_igbt_temp_c", range.clone(), res);
    let motor_temp = view.query_signal_range("thermals.max_motor_temp_c", range.clone(), res);

    daqcore::analysis::compute_run_metrics(
        range,
        &daqcore::analysis::RunMetricInputs {
            speed_mps: (!speed.is_empty()).then_some(&speed),
            power_kw: (!power.is_empty()).then_some(&power),
            ax_g: (!ax.is_empty()).then_some(&ax),
            ay_g: (!ay.is_empty()).then_some(&ay),
            throttle_pct: (!throttle.is_empty()).then_some(&throttle),
            brake_pct: (!brake.is_empty()).then_some(&brake),
            // On PER26 `pedals.regen` is the regen-strength dial (stays at 100%), not a pedal.
            regen_pct: None,
            pack_temp_c: (!pack_temp.is_empty()).then_some(&pack_temp),
            igbt_temp_c: (!igbt_temp.is_empty()).then_some(&igbt_temp),
            motor_temp_c: (!motor_temp.is_empty()).then_some(&motor_temp),
            fault_count,
            pack_usable_kwh,
        },
    )
}

pub fn rows_to_csv(rows: &[LapSummaryRow]) -> String {
    let mut out = String::from(
        "name,category,duration_s,distance_m,avg_speed_mps,max_speed_mps,net_energy_wh,discharge_wh,regen_wh,regen_pct,avg_power_kw,rms_power_kw,est_endurance_laps,max_lat_g,max_accel_g,max_brake_g,coasting_pct,braking_pct,overlap_pct,peak_pack_temp_c,peak_igbt_temp_c,peak_motor_temp_c,fault_count\n",
    );
    for r in rows {
        let m = &r.metrics;
        let opt = |v: Option<f64>| v.map(|x| format!("{x:.2}")).unwrap_or_default();
        out.push_str(&format!(
            "\"{}\",\"{}\",{:.3},{:.1},{:.2},{:.2},{:.2},{:.2},{:.2},{:.1},{:.2},{:.2},{},{:.3},{:.3},{:.3},{:.1},{:.1},{:.1},{},{},{},{}\n",
            r.name.replace('"', "\"\""),
            r.category,
            m.duration_s,
            m.distance_m,
            m.avg_speed_mps,
            m.max_speed_mps,
            m.net_energy_wh,
            m.discharge_energy_wh,
            m.regen_energy_wh,
            m.regen_recovery_pct,
            m.avg_power_kw,
            m.rms_power_kw,
            opt(m.est_endurance_laps),
            m.max_lat_g,
            m.max_accel_g,
            m.max_brake_g,
            m.coasting_pct,
            m.braking_pct,
            m.overlap_pct,
            opt(m.peak_pack_temp_c),
            opt(m.peak_igbt_temp_c),
            opt(m.peak_motor_temp_c),
            m.fault_count
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lap_summary_renders_and_exports_csv_cleanly() {
        let t0 = daqcore::time::Time::from_unix_millis(1_794_500_000_000);
        let router = daqcore::router::VirtualTimelineRouter::live(t0, 30.0).expect("live router");
        let ctx = egui::Context::default();
        crate::ui::theme::store_theme(
            &ctx,
            crate::ui::theme::ThemeSelection::default().get_colors(),
        );
        let view = workspace_view::WorkspaceDataView::new(&router);
        let mut w = LapSummary::new(1);
        let mut actions = Vec::new();
        let raw_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(960.0, 320.0),
            )),
            ..Default::default()
        };
        let _ = ctx.run(raw_input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let _ = w.show(ui, &view, &mut actions);
            });
        });

        let sample_rows = vec![LapSummaryRow {
            annotation_id: Some("lap_1".to_owned()),
            name: "Lap 1".to_owned(),
            category: "lap".to_owned(),
            start_utc_ms: 0,
            end_utc_ms: 62_500,
            metrics: daqcore::analysis::RunMetrics {
                duration_s: 62.5,
                distance_m: 980.0,
                net_energy_wh: 295.0,
                rms_power_kw: 24.0,
                ..Default::default()
            },
        }];
        let csv = rows_to_csv(&sample_rows);
        assert!(csv.contains("duration_s,distance_m"));
        assert!(csv.contains("\"Lap 1\",\"lap\",62.500,980.0"));
    }
}
