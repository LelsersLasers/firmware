use crate::{action, workspace_view};
use eframe::egui::{self, Color32};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LapFilterMode {
    #[default]
    LapsOnly,
    StintsOnly,
    AllRuns,
}

impl LapFilterMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::LapsOnly => "Laps",
            Self::StintsOnly => "Stints",
            Self::AllRuns => "All",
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

#[derive(Debug, Clone)]
struct StintSummary {
    id: String,
    name: String,
    start_utc_ms: i64,
    end_utc_ms: i64,
    lap_count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LapSummaryCacheKey {
    data_revision: u64,
    filter_mode: LapFilterMode,
    scoped_stint_id: Option<String>,
    pack_usable_wh_key: i64,
    /// Only populated when falling back to a synthetic "Current Viewport" row.
    viewport_fallback_range: Option<(i64, i64)>,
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
    /// Explicitly chosen stint for `LapsOnly` mode. `None` = auto-follow stint overlapping viewport.
    /// `Some("")` = explicitly show all laps across the whole track day.
    selected_stint_id: Option<String>,
    /// Tracks `(stint_id -> gps_sample_count)` for which auto lap detection has already been queued,
    /// preventing repeated firing on non-loop stints (e.g. straight-line accel runs).
    auto_detect_attempted: BTreeMap<String, usize>,
    last_viewport_range: Option<(i64, i64)>,
    sort_col: SortColumn,
    sort_asc: bool,
    show_full_kpis: bool,
    add_lap_search: String,
    cached: Option<CachedLapSummary>,
}

impl LapSummary {
    pub fn new(instance_num: usize) -> Self {
        Self {
            title: format!("Lap & Stint Summary #{instance_num}"),
            instance_num,
            custom_title: false,
            filter_mode: LapFilterMode::LapsOnly,
            selected_stint_id: None,
            auto_detect_attempted: BTreeMap::new(),
            last_viewport_range: None,
            sort_col: SortColumn::Chronological,
            sort_asc: true,
            show_full_kpis: false,
            add_lap_search: String::new(),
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
            selected_stint_id: None,
            auto_detect_attempted: BTreeMap::new(),
            last_viewport_range: None,
            sort_col: SortColumn::Chronological,
            sort_asc: true,
            show_full_kpis: false,
            add_lap_search: String::new(),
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
        let vp_start = *range_ms.start();
        let vp_end = *range_ms.end();
        let active_day = view.timeline.active_track_day_id().map(str::to_owned);

        // Gather all driving stints and lap annotations for the active track day
        let all_anns = view.router.all_annotations_cached().unwrap_or_default();
        let day_laps: Vec<&daqcore::storage::Annotation> = all_anns
            .iter()
            .filter(|a| {
                active_day.as_deref().is_none_or(|d| a.track_day_id == d)
                    && a.category.eq_ignore_ascii_case("lap")
                    && a.end_utc_ms.is_some_and(|e| e > a.start_utc_ms)
            })
            .collect();
        let mut stints: Vec<StintSummary> = all_anns
            .iter()
            .filter(|a| {
                active_day.as_deref().is_none_or(|d| a.track_day_id == d)
                    && a.category.eq_ignore_ascii_case("driving_stint")
                    && a.end_utc_ms.is_some_and(|e| e > a.start_utc_ms)
            })
            .map(|a| {
                let end = a.end_utc_ms.unwrap_or(a.start_utc_ms);
                let lap_count = day_laps
                    .iter()
                    .filter(|l| {
                        let mid = (l.start_utc_ms + l.end_utc_ms.unwrap_or(l.start_utc_ms)) / 2;
                        mid >= a.start_utc_ms.saturating_sub(2_000)
                            && mid <= end.saturating_add(2_000)
                    })
                    .count();
                StintSummary {
                    id: a.id.clone(),
                    name: a.name.clone(),
                    start_utc_ms: a.start_utc_ms,
                    end_utc_ms: end,
                    lap_count,
                }
            })
            .collect();
        stints.sort_by_key(|s| s.start_utc_ms);

        // If the user navigated the timeline to a different stint, keep the stint selector synced
        if self.last_viewport_range != Some((vp_start, vp_end)) {
            self.last_viewport_range = Some((vp_start, vp_end));
            if self.selected_stint_id.as_deref() != Some("")
                && let Some(overlapping) = best_overlapping_stint(&stints, vp_start, vp_end)
            {
                self.selected_stint_id = Some(overlapping.id.clone());
            }
        }

        // Resolve active stint for LapsOnly mode
        let active_stint: Option<StintSummary> = if self.filter_mode == LapFilterMode::LapsOnly {
            match self.selected_stint_id.as_deref() {
                Some("") => None, // explicit "All Laps Today"
                Some(id) => stints
                    .iter()
                    .find(|s| s.id == id)
                    .cloned()
                    .or_else(|| best_overlapping_stint(&stints, vp_start, vp_end).cloned())
                    .or_else(|| stints.last().cloned()),
                None => best_overlapping_stint(&stints, vp_start, vp_end)
                    .cloned()
                    .or_else(|| stints.last().cloned()),
            }
        } else {
            None
        };

        let scoped_stint_id = active_stint.as_ref().map(|s| s.id.clone());
        let scoped_range = active_stint
            .as_ref()
            .map(|s| (s.start_utc_ms, s.end_utc_ms));

        // Auto-detect individual GPS laps when inspecting a driving stint that has no laps yet
        let mut gps_loading_for_stint = false;
        if self.filter_mode == LapFilterMode::LapsOnly
            && let Some(stint) = &active_stint
            && stint.lap_count == 0
        {
            let stint_dur_ms = stint.end_utc_ms.saturating_sub(stint.start_utc_ms);
            if stint_dur_ms >= 15_000 {
                let lat_series = view.query_signal_range(
                    "gps_coordinates.latitude",
                    stint.start_utc_ms..=stint.end_utc_ms,
                    daqcore::router::Resolution::FullRes,
                );
                let lon_series = view.query_signal_range(
                    "gps_coordinates.longitude",
                    stint.start_utc_ms..=stint.end_utc_ms,
                    daqcore::router::Resolution::FullRes,
                );
                let sample_count = lat_series.len().min(lon_series.len());
                if sample_count < 20 {
                    gps_loading_for_stint = true;
                } else {
                    let prev_count = self.auto_detect_attempted.get(&stint.id).copied();
                    // Re-run only if we haven't tried yet, or significantly more GPS samples arrived
                    if prev_count.is_none_or(|c| sample_count > c.saturating_add(50)) {
                        self.auto_detect_attempted
                            .insert(stint.id.clone(), sample_count);
                        action_queue.push(action::AppAction::DetectLaps {
                            gate: None,
                            range_ms: Some((stint.start_utc_ms, stint.end_utc_ms)),
                            auto_compare_best_two: true,
                        });
                    }
                }
            }
        }

        let uses_viewport_fallback = match self.filter_mode {
            LapFilterMode::LapsOnly => false,
            LapFilterMode::StintsOnly => stints.is_empty(),
            LapFilterMode::AllRuns => day_laps.is_empty() && stints.is_empty(),
        };
        let cache_key = LapSummaryCacheKey {
            data_revision: view.data_revision(),
            filter_mode: self.filter_mode,
            scoped_stint_id: scoped_stint_id.clone(),
            pack_usable_wh_key: (pack_usable_kwh * 1000.0).round() as i64,
            viewport_fallback_range: uses_viewport_fallback.then_some((vp_start, vp_end)),
            active_track_day_id: active_day.clone(),
        };

        if self.cached.as_ref().is_none_or(|c| c.key != cache_key) {
            let rows = compute_rows(
                view,
                self.filter_mode,
                scoped_range,
                pack_usable_kwh,
                active_day.as_deref(),
            );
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

        // 1. Fixed single-row Active Data Sources Bar: left-anchored invariant controls + scrollable pills
        let active_anns: Vec<&daqcore::storage::Annotation> = selected_ids
            .iter()
            .filter_map(|id| all_anns.iter().find(|a| &a.id == id))
            .collect();
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), 22.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;

                // Fixed left-anchored controls (always rendered, disabled when inapplicable so they never shift)
                egui::containers::menu::MenuButton::new(
                    egui::RichText::new("+").strong().size(11.0),
                )
                .config(
                    egui::containers::menu::MenuConfig::new()
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside),
                )
                .ui(ui, |ui| {
                    ui.set_min_width(250.0);
                    if !active_anns.is_empty() {
                        ui.label(
                            egui::RichText::new("Active Comparison")
                                .small()
                                .strong()
                                .weak(),
                        );
                        for (slot, ann) in active_anns.iter().enumerate() {
                            let col = crate::workspace::lap_compare_color(slot);
                            let role = if slot == 0 { "REF" } else { "CMP" };
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(role)
                                        .monospace()
                                        .strong()
                                        .size(9.5)
                                        .color(col),
                                );
                                ui.label(
                                    egui::RichText::new(crate::workspace::compact_lap_name(
                                        &ann.name,
                                    ))
                                    .size(10.5),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui
                                            .small_button("×")
                                            .on_hover_text("Remove from comparison")
                                            .clicked()
                                        {
                                            action_queue.push(action::AppAction::FocusAnnotation {
                                                annotation_id: ann.id.clone(),
                                                start_utc_ms: ann.start_utc_ms,
                                                end_utc_ms: ann.end_utc_ms,
                                                toggle_compare: true,
                                            });
                                        }
                                    },
                                );
                            });
                        }
                        ui.separator();
                    }
                    ui.add(
                        egui::TextEdit::singleline(&mut self.add_lap_search)
                            .hint_text("Filter laps across all stints...")
                            .desired_width(240.0),
                    );
                    ui.separator();
                    let q = self.add_lap_search.trim().to_ascii_lowercase();
                    egui::ScrollArea::vertical()
                        .max_height(260.0)
                        .show(ui, |ui| {
                            if day_laps.is_empty() {
                                ui.label(
                                    egui::RichText::new("No detected laps yet — open … to detect.")
                                        .small()
                                        .weak(),
                                );
                            } else {
                                let mut sorted_laps = day_laps.clone();
                                sorted_laps.sort_by_key(|a| a.start_utc_ms);
                                for lap in sorted_laps {
                                    if !q.is_empty() && !lap.name.to_ascii_lowercase().contains(&q)
                                    {
                                        continue;
                                    }
                                    let is_sel = selected_ids.iter().any(|id| id == &lap.id);
                                    let dur_s = lap
                                        .end_utc_ms
                                        .map(|e| (e - lap.start_utc_ms) as f64 / 1000.0)
                                        .unwrap_or(0.0);
                                    let lbl = format!(
                                        "{} {} ({:.2}s)",
                                        if is_sel { "-" } else { "+" },
                                        crate::workspace::compact_lap_name(&lap.name),
                                        dur_s
                                    );
                                    if ui.selectable_label(is_sel, lbl).clicked() {
                                        action_queue.push(action::AppAction::FocusAnnotation {
                                            annotation_id: lap.id.clone(),
                                            start_utc_ms: lap.start_utc_ms,
                                            end_utc_ms: lap.end_utc_ms,
                                            toggle_compare: true,
                                        });
                                    }
                                }
                            }
                        });
                })
                .0
                .on_hover_text("Add or remove any lap from any stint");

                if ui
                    .add_enabled(selected_ids.len() >= 2, egui::Button::new("Swap").small())
                    .on_hover_text("Swap Reference (REF) and primary Overlay (CMP) laps")
                    .clicked()
                {
                    action_queue.push(action::AppAction::SwapComparisonReference);
                }
                if ui
                    .add_enabled(!selected_ids.is_empty(), egui::Button::new("<").small())
                    .on_hover_text("Previous comparison lap (P)")
                    .clicked()
                {
                    action_queue.push(action::AppAction::StepComparisonOverlay { direction: -1 });
                }
                if ui
                    .add_enabled(!selected_ids.is_empty(), egui::Button::new(">").small())
                    .on_hover_text("Next comparison lap (N)")
                    .clicked()
                {
                    action_queue.push(action::AppAction::StepComparisonOverlay { direction: 1 });
                }
                if ui
                    .add_enabled(!selected_ids.is_empty(), egui::Button::new("Clear").small())
                    .on_hover_text("Clear active lap comparison")
                    .clicked()
                {
                    action_queue.push(action::AppAction::ClearComparisonSelection);
                }

                ui.separator();

                // Variable-width REF / CMP chips in a single non-wrapping horizontal strip
                egui::ScrollArea::horizontal()
                    .id_salt(("lap_summary_chips_hscroll", self.instance_num))
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            if active_anns.is_empty() {
                                ui.label(
                                    egui::RichText::new("Click R or + below to compare")
                                        .small()
                                        .weak(),
                                );
                            } else {
                                let ref_dur_s = active_anns.first().and_then(|a| {
                                    a.end_utc_ms
                                        .map(|e| (e - a.start_utc_ms).max(0) as f64 / 1000.0)
                                });
                                for (slot, ann) in active_anns.iter().enumerate() {
                                    let col = crate::workspace::lap_compare_color(slot);
                                    let role = if slot == 0 { "REF" } else { "CMP" };
                                    let compact = crate::workspace::compact_lap_name(&ann.name);
                                    let short_name =
                                        compact.strip_prefix("Driving ").unwrap_or(compact);
                                    let dur_s = ann
                                        .end_utc_ms
                                        .map(|e| (e - ann.start_utc_ms).max(0) as f64 / 1000.0);
                                    let delta_suffix = if slot > 0
                                        && let (Some(d), Some(rd)) = (dur_s, ref_dur_s)
                                    {
                                        format!(" {:+.2}s", d - rd)
                                    } else {
                                        String::new()
                                    };
                                    let pill_frame = egui::Frame::NONE
                                        .fill(col.gamma_multiply(0.16))
                                        .stroke(egui::Stroke::new(
                                            1.0_f32,
                                            col.gamma_multiply(0.75),
                                        ))
                                        .corner_radius(4.0)
                                        .inner_margin(egui::Margin::symmetric(5, 1));
                                    pill_frame.show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 3.0;
                                            let (dot_rect, _) = ui.allocate_exact_size(
                                                egui::vec2(7.0, 11.0),
                                                egui::Sense::hover(),
                                            );
                                            ui.painter().circle_filled(dot_rect.center(), 3.2, col);
                                            ui.label(
                                                egui::RichText::new(role)
                                                    .monospace()
                                                    .strong()
                                                    .size(9.5)
                                                    .color(col),
                                            );
                                            ui.label(
                                                egui::RichText::new(format!(
                                                    "{short_name}{delta_suffix}"
                                                ))
                                                .monospace()
                                                .size(10.0),
                                            )
                                            .on_hover_text(&ann.name);
                                            if ui
                                                .add(
                                                    egui::Button::new(
                                                        egui::RichText::new("×").size(10.0),
                                                    )
                                                    .frame(false),
                                                )
                                                .on_hover_text("Remove from active comparison")
                                                .clicked()
                                            {
                                                action_queue.push(
                                                    action::AppAction::FocusAnnotation {
                                                        annotation_id: ann.id.clone(),
                                                        start_utc_ms: ann.start_utc_ms,
                                                        end_utc_ms: ann.end_utc_ms,
                                                        toggle_compare: true,
                                                    },
                                                );
                                            }
                                        });
                                    });
                                }
                            }

                            if let Some((d0, d1)) = view.comparison_distance_window_m()
                                && ui
                                    .small_button(format!("{d0:.0}-{d1:.0}m ×"))
                                    .on_hover_text("Reset corner distance zoom to full lap")
                                    .clicked()
                            {
                                action_queue
                                    .push(action::AppAction::SetComparisonDistanceWindow(None));
                            }
                        });
                    });
            },
        );

        // 2. Fixed single-row Filter & Stint Bar (zero wrapping, stable button positions)
        let mut copy_csv = false;
        let mut compare_top_two = false;
        let mut jump_to_stint: Option<StintSummary> = None;
        let mut open_stint_laps: Option<StintSummary> = None;

        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), 22.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for mode in [
                    LapFilterMode::LapsOnly,
                    LapFilterMode::StintsOnly,
                    LapFilterMode::AllRuns,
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
                let combo_label = if self.filter_mode != LapFilterMode::LapsOnly {
                    "All Stints".to_owned()
                } else if stints.is_empty() {
                    "No Stints".to_owned()
                } else {
                    match &active_stint {
                        Some(s) => format_stint_combo_label(s),
                        None => format!("All Laps ({})", day_laps.len()),
                    }
                };
                ui.add_enabled_ui(
                    self.filter_mode == LapFilterMode::LapsOnly && !stints.is_empty(),
                    |ui| {
                        egui::ComboBox::from_id_salt(("lap_summary_stint_picker", self.instance_num))
                            .selected_text(combo_label)
                            .width(165.0)
                            .show_ui(ui, |ui| {
                                let is_all = active_stint.is_none();
                                if ui
                                    .selectable_label(
                                        is_all,
                                        format!("All Laps Today ({})", day_laps.len()),
                                    )
                                    .clicked()
                                {
                                    self.selected_stint_id = Some(String::new());
                                    self.cached = None;
                                }
                                ui.separator();
                                for s in &stints {
                                    let is_cur =
                                        active_stint.as_ref().is_some_and(|a| a.id == s.id);
                                    if ui
                                        .selectable_label(is_cur, format_stint_combo_label(s))
                                        .clicked()
                                    {
                                        self.selected_stint_id = Some(s.id.clone());
                                        self.cached = None;
                                        jump_to_stint = Some(s.clone());
                                    }
                                }
                            });
                    },
                );

                if ui
                    .add_enabled(ann_row_count >= 2, egui::Button::new("Best 2").small())
                    .on_hover_text("Overlay the 2 fastest laps (or longest stints) across all plots")
                    .clicked()
                {
                    compare_top_two = true;
                }

                egui::containers::menu::MenuButton::new("…")
                    .config(
                        egui::containers::menu::MenuConfig::new()
                            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside),
                    )
                    .ui(ui, |ui| {
                        ui.set_min_width(165.0);
                        let detect_label = if active_stint.as_ref().is_some_and(|s| s.lap_count > 0)
                        {
                            "Re-detect Laps"
                        } else {
                            "Detect Laps"
                        };
                        if ui
                            .button(detect_label)
                            .on_hover_text(
                                "Auto-detect individual GPS laps inside the selected stint and compare the 2 fastest laps",
                            )
                            .clicked()
                        {
                            if let Some(s) = &active_stint {
                                self.auto_detect_attempted.remove(&s.id);
                            }
                            self.filter_mode = LapFilterMode::LapsOnly;
                            self.cached = None;
                            action_queue.push(action::AppAction::DetectLaps {
                                gate: None,
                                range_ms: scoped_range,
                                auto_compare_best_two: true,
                            });
                            ui.close();
                        }
                        ui.checkbox(&mut self.show_full_kpis, "Full KPI Columns");
                        if ui
                            .add_enabled(has_any_rows, egui::Button::new("Copy Table CSV"))
                            .clicked()
                        {
                            copy_csv = true;
                            ui.close();
                        }
                    });
            },
        );

        if let Some(stint) = jump_to_stint {
            action_queue.push(action::AppAction::FocusAnnotation {
                annotation_id: stint.id,
                start_utc_ms: stint.start_utc_ms,
                end_utc_ms: Some(stint.end_utc_ms),
                toggle_compare: false,
            });
        }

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
            let has_laps = ranked
                .iter()
                .any(|r| r.category.eq_ignore_ascii_case("lap"));
            if has_laps {
                ranked.retain(|r| r.category.eq_ignore_ascii_case("lap"));
                // Ignore abbreviated partial crossings (< 70% median distance) when picking Best 2
                if ranked.len() >= 3 {
                    let mut dists: Vec<f64> = ranked.iter().map(|r| r.metrics.distance_m).collect();
                    dists.sort_by(|a, b| a.total_cmp(b));
                    let med = dists[dists.len() / 2];
                    let full_laps: Vec<&LapSummaryRow> = ranked
                        .iter()
                        .copied()
                        .filter(|r| r.metrics.distance_m >= med * 0.7)
                        .collect();
                    if full_laps.len() >= 2 {
                        ranked = full_laps;
                    }
                }
                ranked.sort_by(|a, b| a.metrics.duration_s.total_cmp(&b.metrics.duration_s));
            } else {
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

        // Empty-state banner in Laps mode when GPS is loading or stint is not a closed loop
        if self.filter_mode == LapFilterMode::LapsOnly && cached.rows.is_empty() {
            let msg = if gps_loading_for_stint {
                if let Some(s) = &active_stint {
                    format!(
                        "Loading GPS fixes to auto-detect individual laps in {}...",
                        s.name
                    )
                } else {
                    "Loading GPS fixes to detect laps...".to_owned()
                }
            } else if let Some(s) = &active_stint {
                let dur_s = (s.end_utc_ms - s.start_utc_ms) as f64 / 1000.0;
                format!(
                    "No closed-loop laps detected in {} ({:.0}s). Pick another stint above, click 'Stints' to compare full runs, or set a Start/Finish gate on the GPS Track map.",
                    s.name, dur_s
                )
            } else {
                "No laps detected yet on this track day. Select a Driving Stint above or click 'Detect Laps'.".to_owned()
            };
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(msg)
                    .size(11.5)
                    .color(ui.visuals().weak_text_color()),
            );
            return egui_tiles::UiResponse::None;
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
                SortColumn::NetEnergy => ra
                    .metrics
                    .net_energy_wh
                    .total_cmp(&rb.metrics.net_energy_wh),
                SortColumn::RmsPower => ra.metrics.rms_power_kw.total_cmp(&rb.metrics.rms_power_kw),
                SortColumn::MaxLatG => ra.metrics.max_lat_g.total_cmp(&rb.metrics.max_lat_g),
                SortColumn::CoastingPct => {
                    ra.metrics.coasting_pct.total_cmp(&rb.metrics.coasting_pct)
                }
            };
            if self.sort_asc { ord } else { ord.reverse() }
        });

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

        let ref_duration_s = selected_ids
            .first()
            .and_then(|ref_id| {
                cached
                    .rows
                    .iter()
                    .find(|r| r.annotation_id.as_deref() == Some(ref_id.as_str()))
                    .map(|r| r.metrics.duration_s)
            })
            .filter(|d| d.is_finite() && *d > 0.5);
        let baseline_duration_s = ref_duration_s.unwrap_or(best_duration_s);
        let delta_hdr_label = if ref_duration_s.is_some() {
            "Δ Ref"
        } else {
            "Δ Best"
        };

        let show_stint_drilldown = self.filter_mode != LapFilterMode::LapsOnly;
        let show_full = self.show_full_kpis;
        let stint_by_id: BTreeMap<&str, &StintSummary> =
            stints.iter().map(|s| (s.id.as_str(), s)).collect();

        enum RowClickAction {
            FocusSingle(String, i64, i64),
            SetReference(String, i64, i64),
            SetPrimaryOverlay(String, i64, i64),
            ToggleOverlay(String, i64, i64),
        }
        let mut next_sort = None;
        let mut row_action: Option<RowClickAction> = None;

        let table_avail_w = ui.available_width();
        egui::ScrollArea::horizontal()
            .id_salt(("lap_summary_hscroll", self.instance_num))
            .show(ui, |ui| {
                ui.set_min_width(table_avail_w);
                use egui_extras::{Column, TableBuilder};
                let mut table = TableBuilder::new(ui)
                    .striped(true)
                    .resizable(true)
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .column(Column::exact(22.0)) // R (Reference)
                    .column(Column::exact(24.0)); // + (Overlay)
                if show_full {
                    table = table.column(Column::initial(88.0).at_least(72.0)); // Lap / Run
                    if show_stint_drilldown {
                        table = table.column(Column::initial(64.0).at_least(56.0)); // Laps drill-down
                    }
                    table = table
                        .column(Column::initial(54.0).at_least(46.0)) // Time
                        .column(Column::initial(58.0).at_least(48.0)) // Δ Ref / Δ Best
                        .column(Column::initial(50.0).at_least(42.0)) // Dist
                        .column(Column::initial(50.0).at_least(42.0)) // Net Wh
                        .column(Column::initial(58.0).at_least(48.0)) // Max |Ay|
                        .column(Column::initial(72.0).at_least(62.0)) // Avg/Max m/s
                        .column(Column::initial(48.0).at_least(42.0)) // Pack %
                        .column(Column::initial(52.0).at_least(44.0)) // Regen %
                        .column(Column::initial(76.0).at_least(64.0)) // Avg/RMS kW
                        .column(Column::initial(96.0).at_least(80.0)) // Ay/Ax/Brk g
                        .column(Column::initial(88.0).at_least(76.0)) // Cst/Brk/Ovl%
                        .column(Column::initial(92.0).at_least(78.0)) // Pack/IGBT/Mot
                        .column(Column::remainder().at_least(38.0)); // Flts
                } else {
                    // Fill 100% of available pane width cleanly with proportional columns
                    let flex_w = (table_avail_w - 64.0).max(340.0);
                    table = table.column(Column::initial((flex_w * 0.24).max(76.0)).at_least(72.0));
                    if show_stint_drilldown {
                        table = table.column(Column::initial(66.0).at_least(56.0));
                    }
                    table = table
                        .column(Column::remainder().at_least(48.0)) // Time
                        .column(Column::remainder().at_least(52.0)) // Δ Ref / Δ Best
                        .column(Column::remainder().at_least(44.0)) // Dist
                        .column(Column::remainder().at_least(44.0)) // Net Wh
                        .column(Column::remainder().at_least(52.0)); // Max |Ay|
                }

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
                                        .selectable_label(
                                            active,
                                            egui::RichText::new(text).strong().small(),
                                        )
                                        .clicked()
                                    {
                                        next_sort = Some(col);
                                    }
                                });
                            };
                        header.col(|ui| {
                            ui.label(
                                egui::RichText::new("R")
                                    .strong()
                                    .small()
                                    .color(crate::workspace::lap_compare_color(0)),
                            )
                            .on_hover_text("Reference lap (0.0s baseline) — click any dot to change Reference");
                        });
                        header.col(|ui| {
                            ui.label(
                                egui::RichText::new("+")
                                    .strong()
                                    .small()
                                    .color(crate::workspace::lap_compare_color(1)),
                            )
                            .on_hover_text("Overlay lap — click + to add/remove comparison overlays");
                        });
                        sort_hdr(
                            &mut header,
                            if self.filter_mode == LapFilterMode::LapsOnly {
                                "Lap"
                            } else {
                                "Run / Lap"
                            },
                            SortColumn::Chronological,
                        );
                        if show_stint_drilldown {
                            header.col(|ui| {
                                ui.label(egui::RichText::new("Laps").strong().small())
                                    .on_hover_text("Open individual detected laps inside a stint");
                            });
                        }
                        sort_hdr(&mut header, "Time", SortColumn::Duration);
                        header.col(|ui| {
                            ui.label(egui::RichText::new(delta_hdr_label).strong().small());
                        });
                        sort_hdr(&mut header, "Dist", SortColumn::Distance);
                        sort_hdr(&mut header, "Wh", SortColumn::NetEnergy);
                        sort_hdr(&mut header, "Max |Ay|", SortColumn::MaxLatG);
                        if show_full {
                            header.col(|ui| {
                                ui.label(egui::RichText::new("Avg/Max m/s").strong().small());
                            });
                            header.col(|ui| {
                                ui.label(egui::RichText::new("Pack %").strong().small())
                                    .on_hover_text(format!(
                                        "Percent of usable accumulator ({pack_usable_kwh:.1} kWh) consumed"
                                    ));
                            });
                            header.col(|ui| {
                                ui.label(egui::RichText::new("Regen %").strong().small());
                            });
                            sort_hdr(&mut header, "Avg/RMS kW", SortColumn::RmsPower);
                            header.col(|ui| {
                                ui.label(egui::RichText::new("Ay/Ax/Brk g").strong().small());
                            });
                            sort_hdr(&mut header, "Cst/Brk/Ovl%", SortColumn::CoastingPct);
                            header.col(|ui| {
                                ui.label(egui::RichText::new("Pack/IGBT/Mot").strong().small());
                            });
                            header.col(|ui| {
                                ui.label(egui::RichText::new("Flts").strong().small());
                            });
                        }
                    })
                    .body(|mut body| {
                        let mono = egui::FontId::monospace(10.5);
                        for &idx in &order {
                            let row = &cached.rows[idx];
                            let m = &row.metrics;
                            let compare_slot = row.annotation_id.as_ref().and_then(|id| {
                                selected_ids.iter().position(|s| s == id)
                            });
                            let is_ref = compare_slot == Some(0);
                            let is_overlay = compare_slot.is_some_and(|s| s >= 1);
                            let is_selected = compare_slot.is_some();
                            let slot_color = compare_slot.map(crate::workspace::lap_compare_color);
                            let is_lap = row.category.eq_ignore_ascii_case("lap");
                            let is_best = is_lap
                                && row.annotation_id.is_some()
                                && best_duration_s.is_finite()
                                && (m.duration_s - best_duration_s).abs() < 1e-3;

                            body.row(20.0, |mut tr| {
                                // Column 1: R (Reference radio dot)
                                tr.col(|ui| {
                                    if let Some(id) = &row.annotation_id {
                                        let (rect, resp) = ui.allocate_exact_size(
                                            egui::vec2(16.0, 16.0),
                                            egui::Sense::click(),
                                        );
                                        let ref_col = crate::workspace::lap_compare_color(0);
                                        let painter = ui.painter();
                                        if is_ref {
                                            painter.circle_filled(rect.center(), 5.0, ref_col);
                                            painter.circle_stroke(
                                                rect.center(),
                                                5.0,
                                                egui::Stroke::new(1.0_f32, Color32::WHITE),
                                            );
                                        } else {
                                            let stroke_col = if resp.hovered() {
                                                ref_col
                                            } else {
                                                ui.visuals().weak_text_color()
                                            };
                                            painter.circle_stroke(
                                                rect.center(),
                                                4.5,
                                                egui::Stroke::new(1.2_f32, stroke_col),
                                            );
                                        }
                                        if resp
                                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                                            .on_hover_text("Set as Reference (REF) baseline lap")
                                            .clicked()
                                        {
                                            row_action = Some(RowClickAction::SetReference(
                                                id.clone(),
                                                row.start_utc_ms,
                                                row.end_utc_ms,
                                            ));
                                        }
                                    }
                                });
                                // Column 2: + (Overlay toggle button / color dot)
                                tr.col(|ui| {
                                    if let Some(id) = &row.annotation_id {
                                        let (rect, resp) = ui.allocate_exact_size(
                                            egui::vec2(18.0, 16.0),
                                            egui::Sense::click(),
                                        );
                                        let painter = ui.painter();
                                        if is_overlay {
                                            let col = slot_color.unwrap_or_else(|| {
                                                crate::workspace::lap_compare_color(1)
                                            });
                                            painter.circle_filled(rect.center(), 5.0, col);
                                            painter.circle_stroke(
                                                rect.center(),
                                                5.0,
                                                egui::Stroke::new(1.0_f32, Color32::WHITE),
                                            );
                                        } else if is_ref {
                                            painter.text(
                                                rect.center(),
                                                egui::Align2::CENTER_CENTER,
                                                "R",
                                                egui::FontId::monospace(9.5),
                                                crate::workspace::lap_compare_color(0),
                                            );
                                        } else {
                                            let txt_col = if resp.hovered() {
                                                crate::workspace::lap_compare_color(1)
                                            } else {
                                                ui.visuals().weak_text_color()
                                            };
                                            if resp.hovered() {
                                                painter.rect_filled(
                                                    rect.shrink(1.0),
                                                    3.0,
                                                    crate::workspace::lap_compare_color(1)
                                                        .gamma_multiply(0.18),
                                                );
                                            }
                                            painter.text(
                                                rect.center(),
                                                egui::Align2::CENTER_CENTER,
                                                "+",
                                                egui::FontId::monospace(12.0),
                                                txt_col,
                                            );
                                        }
                                        if resp
                                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                                            .on_hover_text(if is_selected {
                                                "Remove from comparison overlay"
                                            } else {
                                                "Add as comparison overlay (+)"
                                            })
                                            .clicked()
                                        {
                                            row_action = Some(RowClickAction::ToggleOverlay(
                                                id.clone(),
                                                row.start_utc_ms,
                                                row.end_utc_ms,
                                            ));
                                        }
                                    }
                                });
                                // Column 3: Lap / Run Name (compact — Time column sits right beside it)
                                tr.col(|ui| {
                                    let display_name = if is_lap {
                                        crate::workspace::compact_lap_name(&row.name)
                                    } else {
                                        row.name.as_str()
                                    };
                                    let mut label = egui::RichText::new(display_name)
                                        .font(mono.clone())
                                        .color(if let Some(col) = slot_color {
                                            col
                                        } else if is_best {
                                            Color32::from_rgb(22, 163, 74)
                                        } else {
                                            ui.visuals().text_color()
                                        });
                                    if is_selected {
                                        label = label.strong();
                                    }
                                    let tip = if selected_ids.is_empty() {
                                        format!(
                                            "{}\nClick to inspect · Click R or + to compare",
                                            row.name
                                        )
                                    } else {
                                        format!(
                                            "{}\nClick to compare against REF · Shift+Click to add overlay",
                                            row.name
                                        )
                                    };
                                    let btn = if let Some(col) = slot_color {
                                        egui::Button::new(label)
                                            .fill(col.gamma_multiply(0.14))
                                            .stroke(egui::Stroke::NONE)
                                            .corner_radius(3.0)
                                    } else {
                                        egui::Button::new(label).frame(false)
                                    };
                                    let resp = ui
                                        .add(btn)
                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                        .on_hover_text(tip);
                                    if resp.clicked()
                                        && let Some(id) = &row.annotation_id
                                    {
                                        let shift = ui.input(|i| i.modifiers.shift);
                                        row_action = Some(if shift {
                                            RowClickAction::ToggleOverlay(
                                                id.clone(),
                                                row.start_utc_ms,
                                                row.end_utc_ms,
                                            )
                                        } else if !selected_ids.is_empty() {
                                            RowClickAction::SetPrimaryOverlay(
                                                id.clone(),
                                                row.start_utc_ms,
                                                row.end_utc_ms,
                                            )
                                        } else {
                                            RowClickAction::FocusSingle(
                                                id.clone(),
                                                row.start_utc_ms,
                                                row.end_utc_ms,
                                            )
                                        });
                                    }
                                });
                                if show_stint_drilldown {
                                    tr.col(|ui| {
                                        if !is_lap
                                            && let Some(id) = row.annotation_id.as_deref()
                                            && let Some(stint) = stint_by_id.get(id)
                                        {
                                            let btn_lbl = if stint.lap_count > 0 {
                                                format!("{} laps", stint.lap_count)
                                            } else {
                                                "Find Laps".to_owned()
                                            };
                                            if ui
                                                .small_button(btn_lbl)
                                                .on_hover_text(
                                                    "Detect and inspect individual laps inside this stint",
                                                )
                                                .clicked()
                                            {
                                                open_stint_laps = Some((*stint).clone());
                                            }
                                        } else {
                                            ui.label(egui::RichText::new("--").weak().small());
                                        }
                                    });
                                }
                                tr.col(|ui| {
                                    ui.label(
                                        egui::RichText::new(format!("{:.2}", m.duration_s))
                                            .font(mono.clone()),
                                    );
                                });
                                tr.col(|ui| {
                                    let (delta_str, delta_col) = if is_ref {
                                        (
                                            "REF".to_owned(),
                                            crate::workspace::lap_compare_color(0),
                                        )
                                    } else if ref_duration_s.is_none() && is_best {
                                        ("BEST".to_owned(), Color32::from_rgb(52, 211, 153))
                                    } else if baseline_duration_s.is_finite()
                                        && row.annotation_id.is_some()
                                    {
                                        let diff = m.duration_s - baseline_duration_s;
                                        let col = if diff < -0.01 {
                                            Color32::from_rgb(34, 197, 94)
                                        } else if diff > 0.01 {
                                            ui.visuals().weak_text_color()
                                        } else {
                                            ui.visuals().text_color()
                                        };
                                        (format!("{diff:+.2}s"), col)
                                    } else {
                                        ("--".to_owned(), ui.visuals().weak_text_color())
                                    };
                                    ui.label(
                                        egui::RichText::new(delta_str)
                                            .font(mono.clone())
                                            .color(delta_col),
                                    );
                                });
                                tr.col(|ui| {
                                    ui.label(
                                        egui::RichText::new(format!("{:.0}m", m.distance_m))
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
                                        egui::RichText::new(format!("{:.2}g", m.max_lat_g))
                                            .font(mono.clone()),
                                    );
                                });
                                if show_full {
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
                                        let usable_wh = (pack_usable_kwh * 1000.0).max(1.0);
                                        let pct = 100.0 * m.net_energy_wh / usable_wh;
                                        let txt = if m.net_energy_wh > 0.0 {
                                            format!("{pct:.1}%")
                                        } else {
                                            "--".to_owned()
                                        };
                                        let lbl =
                                            ui.label(egui::RichText::new(txt).font(mono.clone()));
                                        if let Some(repeats) = m.est_endurance_laps {
                                            lbl.on_hover_text(format!(
                                                "{pct:.2}% of {pack_usable_kwh:.1} kWh usable pack (~{repeats:.1}x repeats on full pack)"
                                            ));
                                        }
                                    });
                                    tr.col(|ui| {
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "{:.1}%",
                                                m.regen_recovery_pct
                                            ))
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
                                }
                            });
                        }

                        // Mean +/- Std footer row across compared (or all) rows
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
                                tr.col(|_| {}); // R
                                tr.col(|_| {}); // +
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
                                if show_stint_drilldown {
                                    tr.col(|_| {});
                                }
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
                                tr.col(|ui| {
                                    ui.label(
                                        egui::RichText::new(format_mean_std(wh_s, 1))
                                            .font(mono.clone())
                                            .color(accent),
                                    );
                                });
                                tr.col(|ui| {
                                    ui.label(
                                        egui::RichText::new(format_mean_std(lat_s, 2))
                                            .font(mono.clone())
                                            .color(accent),
                                    );
                                });
                                if show_full {
                                    tr.col(|_| {}); // Avg/Max m/s
                                    tr.col(|_| {}); // Pack %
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
                                    tr.col(|_| {}); // Ay/Ax/Brk
                                    tr.col(|ui| {
                                        ui.label(
                                            egui::RichText::new(format_mean_std(cst_s, 0))
                                                .font(mono.clone())
                                                .color(accent),
                                        );
                                    });
                                    tr.col(|_| {});
                                    tr.col(|_| {});
                                }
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
        if let Some(stint) = open_stint_laps {
            self.selected_stint_id = Some(stint.id.clone());
            self.filter_mode = LapFilterMode::LapsOnly;
            self.cached = None;
            action_queue.push(action::AppAction::FocusAnnotation {
                annotation_id: stint.id.clone(),
                start_utc_ms: stint.start_utc_ms,
                end_utc_ms: Some(stint.end_utc_ms),
                toggle_compare: false,
            });
            if stint.lap_count == 0 {
                self.auto_detect_attempted.remove(&stint.id);
                action_queue.push(action::AppAction::DetectLaps {
                    gate: None,
                    range_ms: Some((stint.start_utc_ms, stint.end_utc_ms)),
                    auto_compare_best_two: true,
                });
            }
        } else if let Some(act) = row_action {
            match act {
                RowClickAction::FocusSingle(annotation_id, start_utc_ms, end_utc_ms) => {
                    action_queue.push(action::AppAction::FocusAnnotation {
                        annotation_id,
                        start_utc_ms,
                        end_utc_ms: Some(end_utc_ms),
                        toggle_compare: false,
                    });
                }
                RowClickAction::SetReference(annotation_id, start_utc_ms, end_utc_ms) => {
                    action_queue.push(action::AppAction::SetReferenceAnnotation {
                        annotation_id,
                        start_utc_ms,
                        end_utc_ms: Some(end_utc_ms),
                    });
                }
                RowClickAction::SetPrimaryOverlay(annotation_id, start_utc_ms, end_utc_ms) => {
                    action_queue.push(action::AppAction::SetPrimaryOverlayAnnotation {
                        annotation_id,
                        start_utc_ms,
                        end_utc_ms: Some(end_utc_ms),
                    });
                }
                RowClickAction::ToggleOverlay(annotation_id, start_utc_ms, end_utc_ms) => {
                    action_queue.push(action::AppAction::FocusAnnotation {
                        annotation_id,
                        start_utc_ms,
                        end_utc_ms: Some(end_utc_ms),
                        toggle_compare: true,
                    });
                }
            }
        }

        egui_tiles::UiResponse::None
    }
}

fn best_overlapping_stint(
    stints: &[StintSummary],
    vp_start: i64,
    vp_end: i64,
) -> Option<&StintSummary> {
    stints
        .iter()
        .filter_map(|s| {
            let ov_start = s.start_utc_ms.max(vp_start);
            let ov_end = s.end_utc_ms.min(vp_end);
            let overlap = ov_end.saturating_sub(ov_start);
            (overlap > 0).then_some((overlap, s))
        })
        .max_by_key(|(ov, _)| *ov)
        .map(|(_, s)| s)
}

fn format_stint_combo_label(s: &StintSummary) -> String {
    let short = s.name.strip_prefix("Driving ").unwrap_or(s.name.as_str());
    if s.lap_count > 0 {
        format!("{short} ({} laps)", s.lap_count)
    } else {
        let dur_s = (s.end_utc_ms - s.start_utc_ms).max(0) / 1000;
        if dur_s >= 60 {
            format!("{short} ({}m{:02}s)", dur_s / 60, dur_s % 60)
        } else {
            format!("{short} ({dur_s}s)")
        }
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
    scoped_range: Option<(i64, i64)>,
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
                LapFilterMode::LapsOnly => {
                    if !a.category.eq_ignore_ascii_case("lap") {
                        return false;
                    }
                    if let Some((s0, s1)) = scoped_range {
                        let mid = (a.start_utc_ms + end) / 2;
                        mid >= s0.saturating_sub(2_000) && mid <= s1.saturating_add(2_000)
                    } else {
                        true
                    }
                }
                LapFilterMode::StintsOnly => a.category.eq_ignore_ascii_case("driving_stint"),
            }
        })
        .collect();

    if matching.is_empty() {
        if filter_mode == LapFilterMode::LapsOnly {
            // In Laps mode, show an explicit empty-state banner instead of disguising a whole viewport as a lap
            return Vec::new();
        }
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
    let ax = view.query_signal_range("vd.ax_filt_g", range.clone(), res);
    let ay = view.query_signal_range("vd.ay_filt_g", range.clone(), res);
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

    #[test]
    fn compact_lap_name_and_short_signal_name_strip_redundant_suffixes() {
        assert_eq!(
            crate::workspace::compact_lap_name("Lap 5 (29.88s)"),
            "Lap 5"
        );
        assert_eq!(
            crate::workspace::compact_lap_name("Lap 11 (17.59s)"),
            "Lap 11"
        );
        assert_eq!(
            crate::workspace::compact_lap_name("Driving Stint #13"),
            "Driving Stint #13"
        );
        assert_eq!(
            crate::workspace::compact_lap_name("Endurance Attempt (Couple Laps)"),
            "Endurance Attempt (Couple Laps)"
        );
        assert_eq!(
            crate::workspace::short_signal_name("vd.speed_mps"),
            "speed_mps"
        );
        assert_eq!(
            crate::workspace::short_signal_name("IMU_acceleration.Y_axis"),
            "Y_axis"
        );
    }

    #[test]
    fn lap_summary_header_height_is_invariant_across_selection_counts() {
        let t0 = daqcore::time::Time::from_unix_millis(1_794_500_000_000);
        let mut router =
            daqcore::router::VirtualTimelineRouter::live(t0, 60.0).expect("live router");
        let ctx = egui::Context::default();
        crate::ui::theme::store_theme(
            &ctx,
            crate::ui::theme::ThemeSelection::default().get_colors(),
        );
        let mut w = LapSummary::new(1);
        w.filter_mode = LapFilterMode::AllRuns;

        let measure_table_top_y =
            |router: &daqcore::router::VirtualTimelineRouter, w: &mut LapSummary| -> f32 {
                let view = workspace_view::WorkspaceDataView::new(router);
                let mut actions = Vec::new();
                let raw_input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(460.0, 320.0),
                    )),
                    ..Default::default()
                };
                let mut end_y = 0.0_f32;
                let _ = ctx.run(raw_input, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let _ = w.show(ui, &view, &mut actions);
                        end_y = ui.min_rect().height();
                    });
                });
                end_y
            };

        let h0 = measure_table_top_y(&router, &mut w);
        for i in 1..=4 {
            let start = t0.unix_millis() + i * 5_000;
            router.timeline_mut().toggle_comparison_annotation(
                format!("lap_{i}"),
                start,
                Some(start + 4_000),
            );
            let hi = measure_table_top_y(&router, &mut w);
            assert!(
                (hi - h0).abs() < 1.0,
                "LapSummary height shifted from {h0} to {hi} with {i} selected laps"
            );
        }
    }
}
