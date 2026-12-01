use crate::{
    action, history, shortcuts, ui, widget_constructor, widget_ids, widgets, workspace,
    workspace_io, workspace_view,
};
use std::{collections::VecDeque, mem, ops::RangeInclusive, path};

pub use crate::widgets::PlatformWidget;
pub use daqcore::superdbc::DatabaseSelection;

pub const DEFAULT_CLOUD_URL: &str = "http://127.0.0.1:3000";
const UI_SCALE_STEP: f32 = 0.2;

#[derive(Debug, PartialEq, Clone)]
pub enum ConnectionStatus {
    Disconnected,
    Connected,
    Error(String),
}

/// Platform abstraction implemented by `DesktopPlatform` (`daqapp`) and `WebPlatform` (`daqweb`).
pub trait ViewerPlatform {
    fn supports_hardware_widgets(&self) -> bool {
        false
    }

    fn supports_native_file_dialogs(&self) -> bool {
        false
    }

    fn pending_platform_requests(&self) -> usize {
        0
    }

    fn share_base_url(&self, state: &ViewerState) -> String {
        let trimmed = state.cloud_url.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            DEFAULT_CLOUD_URL.to_owned()
        } else {
            trimmed.to_owned()
        }
    }

    fn create_platform_widget(
        &mut self,
        _ctor: &widget_constructor::WidgetConstructor,
        _id: usize,
    ) -> Option<Box<dyn PlatformWidget>> {
        None
    }

    fn instantiate_platform_pane(
        &mut self,
        _spec: &workspace_io::PaneSpec,
        _widget_ids: &mut widget_ids::WidgetIds,
    ) -> Option<Box<dyn PlatformWidget>> {
        None
    }

    fn on_widget_spawned(&mut self, _widget: &mut widgets::Widget) {}

    fn poll_platform(&mut self, _state: &mut ViewerState, _ctx: &eframe::egui::Context) {}

    /// Called at the end of each UI frame after all widgets have emitted `egui` output commands
    /// (e.g. `OutputCommand::CopyText`). Returns `Some(text)` when the platform cannot rely on
    /// programmatic clipboard access (e.g. plain HTTP / bare IP web deployments) so the viewer
    /// opens a manual `Ctrl+C` / Download fallback dialog.
    fn on_frame_end(&mut self, _ctx: &eframe::egui::Context) -> Option<String> {
        None
    }

    /// Trigger a direct browser/file download for text content (SVG, CSV, JSON, etc.).
    /// Returns `true` if the platform supports direct downloads.
    fn download_text_file(&mut self, _filename: &str, _mime_type: &str, _content: &str) -> bool {
        false
    }

    fn show_hardware_settings_ui(
        &mut self,
        _ui: &mut eframe::egui::Ui,
        _state: &mut ViewerState,
        _muted_color: eframe::egui::Color32,
    ) {
    }

    fn reload_formatter(&mut self) -> Option<daqcore::formatter::Formatter> {
        load_embedded_formatter()
    }

    fn save_settings(&mut self, _state: &ViewerState) {}

    fn on_workspace_changed(&mut self, state: &ViewerState) {
        self.save_settings(state);
    }

    fn on_attach_store(&mut self, state: &mut ViewerState, store_dir: path::PathBuf) {
        match state.router.attach_store(&store_dir) {
            Ok(_) => {
                state.log_folder = Some(store_dir);
                self.save_settings(state);
                if state.connection_status != ConnectionStatus::Connected
                    && let Some((day_min, day_max)) = state.router.timeline().day_bounds_ms()
                {
                    state
                        .router
                        .timeline_mut()
                        .snap_to_range_ms(day_min, day_max);
                }
            }
            Err(err) => {
                state.diagnostic = Some(format!(
                    "Failed to attach store {}: {err}",
                    store_dir.display()
                ));
            }
        }
    }

    fn on_connect_cloud(&mut self, state: &mut ViewerState, url: String) {
        state.cloud_url = url.clone();
        let token = (!state.cloud_write_token.trim().is_empty())
            .then(|| state.cloud_write_token.trim().to_owned());
        state.router.set_cloud_write_token(token);
        if let Err(err) = state.router.connect_cloud(url) {
            state.diagnostic = Some(format!("Failed to connect to daqcloud: {err}"));
        } else {
            state.diagnostic = None;
            self.save_settings(state);
        }
    }

    fn pick_save_daqview_path(&mut self, _current_path: &str) -> Option<String> {
        None
    }

    fn pick_load_daqview_file(&mut self) -> Option<Result<(String, String), String>> {
        None
    }

    fn save_daqview_content(
        &mut self,
        file_path_or_name: &str,
        content: &str,
    ) -> Result<String, String> {
        let p = path::Path::new(file_path_or_name);
        if let Some(parent) = p.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(p, content).map_err(|e| e.to_string())?;
        Ok(file_path_or_name.to_owned())
    }

    fn pick_export_path(
        &mut self,
        _format: daqcore::export::ExportFormat,
        _current_path: &str,
    ) -> Option<String> {
        None
    }

    fn execute_dataset_export(
        &mut self,
        router: &mut daqcore::router::VirtualTimelineRouter,
        range: RangeInclusive<i64>,
        signal_patterns: &[String],
        sampling_mode: daqcore::export::SamplingMode,
        format: daqcore::export::ExportFormat,
        output_path: &str,
    ) -> Result<daqcore::export::ExportSummary, daqcore::export::ExportError> {
        let table = daqcore::export::materialize_export_table(
            router,
            range,
            signal_patterns,
            sampling_mode,
        )?;
        let out_path = path::PathBuf::from(output_path);
        if let Some(parent) = out_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        match format {
            daqcore::export::ExportFormat::Csv => daqcore::export::write_csv(&table, &out_path)?,
            daqcore::export::ExportFormat::MatlabMat => {
                daqcore::export::write_matlab_mat(&table, &out_path)?
            }
            daqcore::export::ExportFormat::Parquet => {
                return Err(daqcore::export::ExportError::Format(
                    "Parquet file writing requires native platform backend or daqcloud /api/v1/export".to_owned(),
                ));
            }
        }
        let start_utc_ms = table.timestamps_utc_ms.first().copied().unwrap_or(0);
        let end_utc_ms = table.timestamps_utc_ms.last().copied().unwrap_or(0);
        let signals = table
            .columns
            .iter()
            .map(|c| (c.signal_id.clone(), c.unit.clone()))
            .collect();
        Ok(daqcore::export::ExportSummary {
            output_path: out_path,
            format,
            start_utc_ms,
            end_utc_ms,
            row_count: table.row_count(),
            signal_count: table.column_count(),
            signals,
        })
    }
}

/// Fallback dialog state shown when programmatic clipboard copy is unavailable (e.g. plain HTTP
/// / bare IP web deployments where `navigator.clipboard` is blocked by the browser).
#[derive(Debug, Clone)]
pub struct ClipboardFallbackState {
    pub text: String,
    pub filename: String,
    pub mime_type: String,
    pub needs_select_all: bool,
    pub downloaded_notice: Option<String>,
}

impl ClipboardFallbackState {
    pub fn from_text(text: String) -> Self {
        let trimmed = text.trim_start();
        let (filename, mime_type) = if trimmed.starts_with("<svg") || trimmed.starts_with("<?xml") {
            ("plot_snapshot.svg", "image/svg+xml")
        } else if trimmed.starts_with('{') || trimmed.starts_with('[') {
            ("export.json", "application/json")
        } else if text.contains('\n') && text.lines().next().is_some_and(|h| h.contains(',')) {
            ("table_export.csv", "text/csv;charset=utf-8")
        } else {
            ("copied_text.txt", "text/plain;charset=utf-8")
        };
        Self {
            text,
            filename: filename.to_owned(),
            mime_type: mime_type.to_owned(),
            needs_select_all: true,
            downloaded_notice: None,
        }
    }
}

/// Default no-op [`ViewerPlatform`] implementation used in headless unit tests.
#[derive(Default)]
pub struct NoopViewerPlatform;

impl ViewerPlatform for NoopViewerPlatform {}

/// Shared application state for both `daqapp` (Desktop) and `daqweb` (WebAssembly).
pub struct ViewerState {
    pub connection_status: ConnectionStatus,
    pub value_formatter: Option<daqcore::formatter::Formatter>,
    pub is_sidebar_open: bool,
    pub sidebar_tab: ui::sidebar::SidebarTab,
    pub active_workspace_tab: Option<String>,
    pub show_share_popover: bool,
    pub command_palette: ui::command_palette::CommandPalette,
    pub tile_tree: egui_tiles::Tree<widgets::Widget>,
    pub widget_ids: widget_ids::WidgetIds,
    pub action_queue: Vec<action::AppAction>,
    pub theme: eframe::egui::Style,
    pub theme_selection: ui::theme::ThemeSelection,
    pub pixels_per_point: Option<f32>,
    pub database: Option<DatabaseSelection>,
    pub selection_pending: bool,
    pub router: daqcore::router::VirtualTimelineRouter,
    pub bus_load_samples: Vec<workspace_view::BusLoadSample>,
    pub hover_utc_ms: Option<i64>,
    pub hover_distance_m: Option<f64>,
    pub comparison_distance_window_m: Option<(f64, f64)>,
    pub diagnostic: Option<String>,
    pub log_folder: Option<path::PathBuf>,
    pub cloud_url: String,
    pub cloud_write_token: String,
    pub cloud_auto_connect: bool,
    pub timeline_ui: ui::timeline::TimelineUiState,
    pub signal_browser: ui::signal_browser::SignalBrowserState,
    pub workspace_presets: workspace_io::WorkspacePresetRegistry,
    pub workspace_view_modal: workspace_io::WorkspaceViewModalState,
    pub export_modal: ui::export_modal::ExportModalState,
    pub clipboard_fallback: Option<ClipboardFallbackState>,
    pub history: history::WorkspaceHistory,
    frame_times: VecDeque<web_time::Instant>,
    pub fps: f32,
    pub frame_time_ms: f32,
}

impl ViewerState {
    pub fn new(
        router: daqcore::router::VirtualTimelineRouter,
        theme_selection: ui::theme::ThemeSelection,
        pixels_per_point: Option<f32>,
        cloud_url: String,
        cloud_auto_connect: bool,
        log_folder: Option<path::PathBuf>,
        value_formatter: Option<daqcore::formatter::Formatter>,
    ) -> Self {
        let theme = theme_selection.get_style();
        Self {
            connection_status: ConnectionStatus::Disconnected,
            value_formatter,
            is_sidebar_open: true,
            sidebar_tab: ui::sidebar::SidebarTab::default(),
            active_workspace_tab: None,
            show_share_popover: false,
            command_palette: ui::command_palette::CommandPalette::new(),
            tile_tree: egui_tiles::Tree::empty("workspace_tree"),
            widget_ids: widget_ids::WidgetIds::new(),
            action_queue: Vec::new(),
            theme,
            theme_selection,
            pixels_per_point,
            database: None,
            selection_pending: false,
            router,
            bus_load_samples: Vec::new(),
            hover_utc_ms: None,
            hover_distance_m: None,
            comparison_distance_window_m: None,
            diagnostic: None,
            log_folder,
            cloud_url,
            cloud_write_token: String::new(),
            cloud_auto_connect,
            timeline_ui: ui::timeline::TimelineUiState::default(),
            signal_browser: ui::signal_browser::SignalBrowserState::default(),
            workspace_presets: workspace_io::WorkspacePresetRegistry::with_builtin(),
            workspace_view_modal: workspace_io::WorkspaceViewModalState::default(),
            export_modal: ui::export_modal::ExportModalState::default(),
            clipboard_fallback: None,
            history: history::WorkspaceHistory::new(),
            frame_times: VecDeque::with_capacity(256),
            fps: 60.0,
            frame_time_ms: 16.6,
        }
    }

    pub fn selection_pending(&self) -> bool {
        self.selection_pending
    }

    pub fn add_widget_to_tree(&mut self, widget: widgets::Widget) {
        let new_tile_id = self.tile_tree.tiles.insert_pane(widget);

        let Some(root_id) = self.tile_tree.root else {
            self.tile_tree.root = Some(new_tile_id);
            return;
        };

        let Some(egui_tiles::Tile::Container(egui_tiles::Container::Tabs(tabs))) =
            self.tile_tree.tiles.get_mut(root_id)
        else {
            let tab_container = self
                .tile_tree
                .tiles
                .insert_tab_tile(vec![root_id, new_tile_id]);
            self.tile_tree.root = Some(tab_container);
            return;
        };

        tabs.add_child(new_tile_id);
        tabs.set_active(new_tile_id);
    }

    pub fn handle_action(
        &mut self,
        action: action::AppAction,
        platform: &mut dyn ViewerPlatform,
        ctx: &eframe::egui::Context,
    ) {
        match action {
            action::AppAction::SpawnWidget(widget_type) => {
                let kind = widget_type.kind();
                let existing_count = self
                    .tile_tree
                    .tiles
                    .tiles()
                    .filter(|tile| matches!(tile, egui_tiles::Tile::Pane(w) if w.kind() == kind))
                    .count();
                let created =
                    widget_type.create_all(&mut self.widget_ids, platform, existing_count);
                if created.is_empty() {
                    let existing_id = self.tile_tree.tiles.iter().find_map(|(id, tile)| {
                        matches!(tile, egui_tiles::Tile::Pane(w) if w.kind() == kind).then_some(*id)
                    });
                    if let Some(target_id) = existing_id {
                        for (_, tile) in self.tile_tree.tiles.iter_mut() {
                            if let egui_tiles::Tile::Container(egui_tiles::Container::Tabs(tabs)) =
                                tile
                                && tabs.children.contains(&target_id)
                            {
                                tabs.set_active(target_id);
                            }
                        }
                    } else {
                        log::warn!("Maximum number of {:?} widgets already open", kind);
                    }
                } else {
                    for mut widget in created {
                        platform.on_widget_spawned(&mut widget);
                        self.add_widget_to_tree(widget);
                    }
                    platform.on_workspace_changed(self);
                }
            }
            action::AppAction::AttachStore(store_dir) => {
                platform.on_attach_store(self, store_dir);
            }
            action::AppAction::ConnectCloud(url) => {
                platform.on_connect_cloud(self, url);
            }
            action::AppAction::DisconnectCloud => {
                self.router.disconnect_cloud();
                platform.save_settings(self);
            }
            action::AppAction::SyncCloudNow => {
                self.router.trigger_cloud_sync();
            }
            action::AppAction::OpenAnnotationModal => {
                self.timeline_ui.open_new_at_playhead(&self.router, true);
            }
            action::AppAction::LoadWorkspacePreset {
                preset_id,
                apply_time_context,
            } => {
                if let Some(preset) = self.workspace_presets.get(&preset_id).cloned() {
                    if let Err(err) = preset.apply_to_workspace(
                        &mut self.tile_tree,
                        &mut self.widget_ids,
                        &mut self.router,
                        platform,
                        apply_time_context,
                    ) {
                        self.diagnostic = Some(format!(
                            "Failed to apply workspace preset '{preset_id}': {err}"
                        ));
                    } else {
                        self.active_workspace_tab = Some(preset_id);
                        platform.on_workspace_changed(self);
                    }
                } else {
                    self.diagnostic = Some(format!("Unknown workspace preset: {preset_id}"));
                }
            }
            action::AppAction::OpenWorkspaceViewModal => {
                self.workspace_view_modal.open();
            }
            action::AppAction::CopyWorkspaceShareString => {
                if let Err(err) =
                    self.workspace_view_modal
                        .generate_and_copy(ctx, &self.tile_tree, &self.router)
                {
                    self.diagnostic =
                        Some(format!("Failed to generate workspace share string: {err}"));
                } else {
                    self.show_share_popover = true;
                }
            }
            action::AppAction::CopyWorkspaceShareUrl => {
                let base_url = platform.share_base_url(self);
                if let Err(err) = self.workspace_view_modal.generate_and_copy_url(
                    ctx,
                    &self.tile_tree,
                    &self.router,
                    &base_url,
                ) {
                    self.diagnostic =
                        Some(format!("Failed to generate workspace share URL: {err}"));
                } else {
                    self.show_share_popover = true;
                }
            }
            action::AppAction::OpenExportDataModal => {
                self.export_modal.open(&self.router);
            }
            action::AppAction::ToggleSidebar => {
                self.is_sidebar_open = !self.is_sidebar_open;
            }
            action::AppAction::FocusSidebarSearch => {
                self.is_sidebar_open = true;
                let search_id = if self.sidebar_tab == ui::sidebar::SidebarTab::Sessions {
                    eframe::egui::Id::new("chunk_navigator_search_input")
                } else {
                    self.sidebar_tab = ui::sidebar::SidebarTab::Channels;
                    eframe::egui::Id::new("signal_browser_search_input")
                };
                ctx.memory_mut(|m| m.request_focus(search_id));
            }
            action::AppAction::ToggleCommandPalette => {
                self.command_palette.toggle();
            }
            action::AppAction::CloseActiveWidget => {
                self.close_active_widget();
                platform.on_workspace_changed(self);
            }
            action::AppAction::ClearWorkspace => {
                self.tile_tree = egui_tiles::Tree::empty("workspace_tree");
                self.widget_ids = widget_ids::WidgetIds::new();
                self.active_workspace_tab = None;
                platform.on_workspace_changed(self);
            }
            action::AppAction::RenamePane { tile_id, title } => {
                if let Some(egui_tiles::Tile::Pane(widget)) = self.tile_tree.tiles.get_mut(tile_id)
                {
                    widget.set_title(title);
                    platform.on_workspace_changed(self);
                }
            }
            action::AppAction::ResetPaneTitle { tile_id } => {
                if let Some(egui_tiles::Tile::Pane(widget)) = self.tile_tree.tiles.get_mut(tile_id)
                {
                    widget.reset_auto_title();
                    platform.on_workspace_changed(self);
                }
            }
            action::AppAction::ClosePane { tile_id } => {
                self.tile_tree.tiles.remove(tile_id);
                platform.on_workspace_changed(self);
            }
            action::AppAction::IncreaseScale => {
                let current_scale = self
                    .pixels_per_point
                    .unwrap_or_else(|| ctx.pixels_per_point());
                self.pixels_per_point = Some((current_scale + UI_SCALE_STEP).clamp(0.5, 3.0));
                platform.save_settings(self);
            }
            action::AppAction::DecreaseScale => {
                let current_scale = self
                    .pixels_per_point
                    .unwrap_or_else(|| ctx.pixels_per_point());
                self.pixels_per_point = Some((current_scale - UI_SCALE_STEP).clamp(0.5, 3.0));
                platform.save_settings(self);
            }
            action::AppAction::TogglePlayback => {
                self.router.toggle_playback();
            }
            action::AppAction::StepPlayhead { direction, fine } => {
                let tl = self.router.timeline_mut();
                let step_ms = if fine {
                    10
                } else {
                    (tl.window_ms() / 100).max(10)
                };
                tl.step_by_ms(direction.saturating_mul(step_ms));
            }
            action::AppAction::PanWindow { direction } => {
                let tl = self.router.timeline_mut();
                let pan_ms = (tl.window_ms() / 10).max(50);
                let new_start = tl
                    .start_utc_ms()
                    .saturating_add(direction.saturating_mul(pan_ms));
                tl.pan_to_start_ms(new_start);
            }
            action::AppAction::ZoomWindow { factor } => {
                let tl = self.router.timeline_mut();
                let anchor_ms = self.hover_utc_ms.unwrap_or_else(|| tl.setpoint_utc_ms());
                tl.zoom_around_ms(anchor_ms, factor);
                platform.on_workspace_changed(self);
            }
            action::AppAction::JumpStint { direction } => {
                let active_day_id = self
                    .router
                    .timeline()
                    .active_track_day_id()
                    .map(str::to_owned);
                let mut stints: Vec<daqcore::storage::Annotation> = self
                    .router
                    .query_annotations_in_range(i64::MIN / 2..=i64::MAX / 2)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|a| {
                        a.category != "fault"
                            && active_day_id.as_deref().is_none_or(|d| a.track_day_id == d)
                    })
                    .collect();
                stints.sort_by_key(|a| (a.start_utc_ms, a.end_utc_ms.unwrap_or(a.start_utc_ms)));
                if !stints.is_empty() {
                    let cur_start = self.router.timeline().start_utc_ms();
                    let target = if direction < 0 {
                        stints
                            .iter()
                            .rev()
                            .find(|a| a.start_utc_ms < cur_start - 500)
                            .or_else(|| stints.last())
                    } else {
                        stints
                            .iter()
                            .find(|a| a.start_utc_ms > cur_start + 500)
                            .or_else(|| stints.first())
                    };
                    if let Some(ann) = target {
                        self.router.timeline_mut().select_single_annotation(
                            ann.id.clone(),
                            ann.start_utc_ms,
                            ann.end_utc_ms,
                        );
                    }
                }
            }
            action::AppAction::FitDay => {
                if let Some((day_min, day_max)) = self.router.timeline().day_bounds_ms() {
                    self.router
                        .timeline_mut()
                        .snap_to_range_ms(day_min, day_max);
                }
            }
            action::AppAction::ToggleFoldGaps => {
                let next = !self.router.timeline().collapse_idle_gaps();
                self.router.timeline_mut().set_collapse_idle_gaps(next);
            }
            action::AppAction::DetectLaps {
                gate,
                range_ms,
                auto_compare_best_two,
            } => {
                let (start_ms, end_ms) = range_ms.unwrap_or_else(|| {
                    (
                        self.router.timeline().start_utc_ms(),
                        self.router.timeline().end_utc_ms(),
                    )
                });
                let range = start_ms..=end_ms.max(start_ms);
                let lat = self.router.query_signal(
                    "gps_coordinates.latitude",
                    range.clone(),
                    daqcore::router::Resolution::FullRes,
                );
                let lon = self.router.query_signal(
                    "gps_coordinates.longitude",
                    range,
                    daqcore::router::Resolution::FullRes,
                );
                let staleness_ms = self.router.formula_engine().max_staleness_ms().max(1_000);
                let gps_pts = ui::gps_plot::filter_and_align_gps_points(
                    &lat,
                    &lon,
                    staleness_ms,
                    Some(2_000.0),
                );
                let cfg = daqcore::analysis::LapDetectionConfig::default();
                let resolved_gate = gate.or_else(|| {
                    daqcore::analysis::infer_start_finish_gate(&gps_pts, cfg.auto_gate_half_width_m)
                });
                if let Some(active_gate) = resolved_gate {
                    let laps = daqcore::analysis::detect_laps_from_gps(&gps_pts, active_gate, cfg);
                    if !laps.is_empty() {
                        let track_day_id = self
                            .router
                            .timeline()
                            .active_track_day_id()
                            .map(str::to_owned)
                            .or_else(|| {
                                self.router
                                    .partitions()
                                    .iter()
                                    .find(|p| p.start_utc_ms <= end_ms && p.end_utc_ms >= start_ms)
                                    .map(|p| p.track_day_id.clone())
                            })
                            .unwrap_or_else(|| "session".to_owned());
                        let now_ms = daqcore::time::Time::now().unix_millis();
                        // Replace any stale auto-detected laps inside this exact window so re-detection stays clean
                        if let Ok(existing) = self.router.all_annotations_cached() {
                            for old in existing.iter() {
                                if old.id.starts_with("auto_lap_")
                                    && old.category.eq_ignore_ascii_case("lap")
                                    && old.start_utc_ms >= start_ms.saturating_sub(2_000)
                                    && old.end_utc_ms.unwrap_or(old.start_utc_ms)
                                        <= end_ms.saturating_add(2_000)
                                {
                                    let mut tombstone = old.clone();
                                    tombstone.deleted = true;
                                    tombstone.updated_at_ms = now_ms;
                                    let _ = self.router.upsert_annotation(&tombstone);
                                }
                            }
                        }
                        let mut created_anns = Vec::with_capacity(laps.len());
                        for lap in &laps {
                            let ann = lap.to_annotation(&track_day_id, now_ms);
                            let _ = self.router.upsert_annotation(&ann);
                            created_anns.push((ann, lap.duration_s, lap.distance_m));
                        }
                        if auto_compare_best_two && created_anns.len() >= 2 {
                            // Pick the 2 fastest full-length laps (ignore abbreviated outliers < 70% median distance)
                            let mut dists: Vec<f64> =
                                created_anns.iter().map(|(_, _, d)| *d).collect();
                            dists.sort_by(|a, b| a.total_cmp(b));
                            let med_dist = dists[dists.len() / 2];
                            let mut candidates: Vec<_> = created_anns
                                .iter()
                                .filter(|(_, _, d)| *d >= med_dist * 0.7)
                                .collect();
                            if candidates.len() < 2 {
                                candidates = created_anns.iter().collect();
                            }
                            candidates.sort_by(|a, b| a.1.total_cmp(&b.1));
                            self.router.timeline_mut().clear_selected_annotations();
                            let mut primary_range: Option<(i64, i64)> = None;
                            for (ann, _, _) in candidates.into_iter().take(2) {
                                if primary_range.is_none()
                                    && let Some(end_ms) = ann.end_utc_ms
                                    && end_ms > ann.start_utc_ms
                                {
                                    primary_range = Some((ann.start_utc_ms, end_ms));
                                }
                                self.router.timeline_mut().toggle_comparison_annotation(
                                    ann.id.clone(),
                                    ann.start_utc_ms,
                                    ann.end_utc_ms,
                                );
                            }
                            if let Some((ref_start, ref_end)) = primary_range {
                                let mid_ms = ref_start + (ref_end - ref_start) * 35 / 100;
                                self.router
                                    .timeline_mut()
                                    .set_setpoint(daqcore::time::Time::from_unix_millis(mid_ms));
                            }
                        }
                    }
                }
            }
            action::AppAction::FocusAnnotation {
                annotation_id,
                start_utc_ms,
                end_utc_ms,
                toggle_compare,
            } => {
                if toggle_compare {
                    self.router.timeline_mut().toggle_comparison_annotation(
                        annotation_id,
                        start_utc_ms,
                        end_utc_ms,
                    );
                    if let Some(first_id) = self
                        .router
                        .timeline()
                        .selected_annotation_ids()
                        .first()
                        .cloned()
                        && let Ok(all_anns) = self.router.all_annotations_cached()
                        && let Some(primary) = all_anns.iter().find(|a| a.id == first_id)
                        && let Some(p_end) = primary.end_utc_ms
                        && p_end > primary.start_utc_ms
                    {
                        let p_start = primary.start_utc_ms;
                        let tl = self.router.timeline_mut();
                        let cur_sp = tl.setpoint_utc_ms();
                        let offset = if cur_sp > p_start && cur_sp < p_end {
                            cur_sp - p_start
                        } else {
                            (p_end - p_start) * 35 / 100
                        };
                        tl.snap_to_range_ms(p_start, p_end);
                        tl.set_setpoint(daqcore::time::Time::from_unix_millis(p_start + offset));
                    }
                } else {
                    self.router.timeline_mut().clear_selected_annotations();
                    if let Some(end) = end_utc_ms
                        && end > start_utc_ms
                    {
                        let mid_ms = start_utc_ms + (end - start_utc_ms) * 35 / 100;
                        let tl = self.router.timeline_mut();
                        tl.snap_to_range_ms(start_utc_ms, end);
                        tl.set_setpoint(daqcore::time::Time::from_unix_millis(mid_ms));
                    } else {
                        self.router
                            .timeline_mut()
                            .set_setpoint(daqcore::time::Time::from_unix_millis(start_utc_ms));
                    }
                }
            }
            action::AppAction::SetReferenceAnnotation {
                annotation_id,
                start_utc_ms,
                end_utc_ms,
            } => {
                self.comparison_distance_window_m = None;
                let tl = self.router.timeline_mut();
                tl.set_reference_annotation(annotation_id, start_utc_ms, end_utc_ms);
                if let Some(end) = end_utc_ms
                    && end > start_utc_ms
                {
                    let mid_ms = start_utc_ms + (end - start_utc_ms) * 35 / 100;
                    tl.set_setpoint(daqcore::time::Time::from_unix_millis(mid_ms));
                }
            }
            action::AppAction::SetPrimaryOverlayAnnotation {
                annotation_id,
                start_utc_ms,
                end_utc_ms,
            } => {
                let was_empty = self.router.timeline().selected_annotation_ids().is_empty();
                let tl = self.router.timeline_mut();
                tl.set_primary_overlay_annotation(annotation_id, start_utc_ms, end_utc_ms);
                if was_empty
                    && let Some(end) = end_utc_ms
                    && end > start_utc_ms
                {
                    let mid_ms = start_utc_ms + (end - start_utc_ms) * 35 / 100;
                    tl.set_setpoint(daqcore::time::Time::from_unix_millis(mid_ms));
                }
            }
            action::AppAction::SwapComparisonReference => {
                self.comparison_distance_window_m = None;
                if let Some(new_ref_id) = self.router.timeline_mut().swap_reference_and_overlay()
                    && let Ok(all_anns) = self.router.all_annotations_cached()
                    && let Some(primary) = all_anns.iter().find(|a| a.id == new_ref_id)
                    && let Some(p_end) = primary.end_utc_ms
                    && p_end > primary.start_utc_ms
                {
                    let p_start = primary.start_utc_ms;
                    let mid_ms = p_start + (p_end - p_start) * 35 / 100;
                    let tl = self.router.timeline_mut();
                    tl.snap_to_range_ms(p_start, p_end);
                    tl.set_setpoint(daqcore::time::Time::from_unix_millis(mid_ms));
                }
            }
            action::AppAction::StepComparisonOverlay { direction } => {
                let selected: Vec<String> =
                    self.router.timeline().selected_annotation_ids().to_vec();
                if selected.is_empty() {
                    return;
                }
                let active_day = self
                    .router
                    .timeline()
                    .active_track_day_id()
                    .map(str::to_owned);
                let Ok(all_anns) = self.router.all_annotations_cached() else {
                    return;
                };
                let ref_ann = all_anns.iter().find(|a| a.id == selected[0]);
                let target_cat = ref_ann.map(|a| a.category.as_str()).unwrap_or("lap");
                let mut peers: Vec<&daqcore::storage::Annotation> = all_anns
                    .iter()
                    .filter(|a| {
                        active_day.as_deref().is_none_or(|d| a.track_day_id == d)
                            && a.category.eq_ignore_ascii_case(target_cat)
                            && a.end_utc_ms.is_some_and(|e| e > a.start_utc_ms)
                    })
                    .collect();
                peers.sort_by_key(|a| a.start_utc_ms);
                if peers.len() < 2 {
                    return;
                }
                let cur_id = selected.get(1).unwrap_or(&selected[0]);
                let cur_idx = peers.iter().position(|a| &a.id == cur_id).unwrap_or(0);
                let step = if direction >= 0 { 1isize } else { -1isize };
                let n = peers.len() as isize;
                for offset in 1..peers.len() as isize {
                    let cand_idx = ((cur_idx as isize + step * offset).rem_euclid(n)) as usize;
                    let cand = peers[cand_idx];
                    if cand.id != selected[0] {
                        self.router.timeline_mut().set_primary_overlay_annotation(
                            cand.id.clone(),
                            cand.start_utc_ms,
                            cand.end_utc_ms,
                        );
                        break;
                    }
                }
            }
            action::AppAction::SetComparisonDistanceWindow(window) => {
                self.comparison_distance_window_m = window;
            }
            action::AppAction::ClearComparisonSelection => {
                self.comparison_distance_window_m = None;
                self.router.timeline_mut().clear_selected_annotations();
            }
            action::AppAction::Undo => {
                if let Some(snapshot) = self.history.step_undo() {
                    history::apply_snapshot(
                        &snapshot,
                        &mut self.tile_tree,
                        &mut self.widget_ids,
                        &mut self.router,
                        &mut self.active_workspace_tab,
                        platform,
                        ctx,
                    );
                    platform.on_workspace_changed(self);
                }
            }
            action::AppAction::Redo => {
                if let Some(snapshot) = self.history.step_redo() {
                    history::apply_snapshot(
                        &snapshot,
                        &mut self.tile_tree,
                        &mut self.widget_ids,
                        &mut self.router,
                        &mut self.active_workspace_tab,
                        platform,
                        ctx,
                    );
                    platform.on_workspace_changed(self);
                }
            }
        }
    }

    /// Seed or reset the Undo/Redo baseline to the current workspace state.
    pub fn reset_undo_history(&mut self) {
        let baseline = history::WorkspaceSnapshot::capture(
            &self.tile_tree,
            &self.router,
            self.active_workspace_tab.clone(),
        );
        self.history.reset(baseline);
    }

    pub fn set_theme(&mut self, ctx: &eframe::egui::Context, selection: ui::theme::ThemeSelection) {
        self.theme_selection = selection;
        self.theme = self.theme_selection.get_style();
        ui::theme::store_theme(ctx, self.theme_selection.get_colors());
    }

    pub fn close_active_widget(&mut self) {
        let active_tiles = self.tile_tree.active_tiles();

        for tile_id in active_tiles {
            if let Some(egui_tiles::Tile::Pane(_)) = self.tile_tree.tiles.get(tile_id) {
                self.tile_tree.tiles.remove(tile_id);
                break;
            }
        }
    }

    pub fn record_frame(&mut self, ctx: &eframe::egui::Context) {
        let now = web_time::Instant::now();
        self.frame_times.push_back(now);
        while self.frame_times.len() > 240
            || self
                .frame_times
                .front()
                .is_some_and(|&front| now.duration_since(front).as_secs_f32() > 0.5)
        {
            if self.frame_times.len() <= 2 {
                break;
            }
            self.frame_times.pop_front();
        }
        if self.frame_times.len() >= 2
            && let (Some(&first), Some(&last)) = (self.frame_times.front(), self.frame_times.back())
        {
            let span_s = last.duration_since(first).as_secs_f32();
            let intervals = (self.frame_times.len() - 1) as f32;
            if span_s > 1e-4 {
                self.fps = intervals / span_s;
                self.frame_time_ms = (span_s * 1000.0) / intervals;
                return;
            }
        }
        let dt = ctx.input(|i| i.predicted_dt).max(1e-4);
        self.fps = 1.0 / dt;
        self.frame_time_ms = dt * 1000.0;
    }

    pub fn update_frame(&mut self, platform: &mut dyn ViewerPlatform, ctx: &eframe::egui::Context) {
        self.record_frame(ctx);
        self.router.poll_background_tiles();
        self.router.poll_cloud_sync();
        platform.poll_platform(self, ctx);
        if let Some(ppp) = self.pixels_per_point {
            ctx.set_pixels_per_point(ppp.clamp(0.5, 3.0));
        }
        ctx.set_style(self.theme.clone());
        let bg_color = ui::theme::get_theme(ctx).panel_color();
        ctx.layer_painter(eframe::egui::LayerId::background())
            .rect_filled(ctx.content_rect(), 0.0, bg_color);

        // Handle keyboard shortcuts
        self.action_queue
            .extend(shortcuts::ShortcutHandler::check_shortcuts(ctx));

        // Command Palette UI and action generation
        self.action_queue.extend(
            self.command_palette
                .ui_for(ctx, platform.supports_hardware_widgets()),
        );

        // Drain the action queue and handle all actions
        for action in mem::take(&mut self.action_queue) {
            self.handle_action(action, platform, ctx);
        }

        // Render the most recent state of the UI
        ui::sidebar::show(self, platform, ctx);
        workspace::show(self, platform, ctx);
        let base_url = platform.share_base_url(self);
        if self.workspace_view_modal.show(
            ctx,
            &mut self.tile_tree,
            &mut self.widget_ids,
            &mut self.router,
            platform,
            &base_url,
        ) {
            platform.on_workspace_changed(self);
        }
        self.export_modal.show(ctx, &mut self.router, platform);
        self.show_clipboard_fallback_modal(ctx, platform);
        for action in mem::take(&mut self.action_queue) {
            self.handle_action(action, platform, ctx);
        }
        self.history.sync_after_frame(
            &self.tile_tree,
            &self.router,
            self.active_workspace_tab.clone(),
            ctx,
        );
        if let Some(text) = platform.on_frame_end(ctx) {
            let already_showing = self
                .clipboard_fallback
                .as_ref()
                .is_some_and(|f| f.text == text);
            if !already_showing {
                self.clipboard_fallback = Some(ClipboardFallbackState::from_text(text));
            }
        }
        ctx.request_repaint();
    }

    fn show_clipboard_fallback_modal(
        &mut self,
        ctx: &eframe::egui::Context,
        platform: &mut dyn ViewerPlatform,
    ) {
        let Some(state) = self.clipboard_fallback.as_mut() else {
            return;
        };
        let mut open = true;
        if ctx.input(|i| i.key_pressed(eframe::egui::Key::Escape)) {
            open = false;
        }
        eframe::egui::Window::new("Copy or Download")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(480.0)
            .anchor(eframe::egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(
                    eframe::egui::RichText::new(
                        "Browser clipboard is restricted over plain HTTP. Press Ctrl+C / Cmd+C below or download as a file.",
                    )
                    .small()
                    .weak(),
                );
                ui.add_space(6.0);
                let mut preview = state.text.clone();
                let output = eframe::egui::ScrollArea::vertical()
                    .max_height(220.0)
                    .show(ui, |ui| {
                        eframe::egui::TextEdit::multiline(&mut preview)
                            .code_editor()
                            .desired_width(f32::INFINITY)
                            .desired_rows(8)
                            .show(ui)
                    })
                    .inner;
                if state.needs_select_all {
                    output.response.request_focus();
                    let mut edit_state = output.state;
                    let len = state.text.chars().count();
                    edit_state
                        .cursor
                        .set_char_range(Some(eframe::egui::text::CCursorRange::two(
                            eframe::egui::text::CCursor::new(0),
                            eframe::egui::text::CCursor::new(len),
                        )));
                    edit_state.store(ctx, output.response.id);
                    state.needs_select_all = false;
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui
                        .button(format!("Download {}", state.filename))
                        .clicked()
                        && platform.download_text_file(
                            &state.filename,
                            &state.mime_type,
                            &state.text,
                        )
                    {
                        state.downloaded_notice =
                            Some(format!("Downloaded {}", state.filename));
                    }
                    if let Some(notice) = &state.downloaded_notice {
                        ui.label(
                            eframe::egui::RichText::new(notice)
                                .small()
                                .color(eframe::egui::Color32::from_rgb(34, 197, 94)),
                        );
                    }
                });
            });
        if !open {
            self.clipboard_fallback = None;
        }
    }
}

/// Top-level `eframe::App` combining [`ViewerState`] and a platform implementation `P: ViewerPlatform`.
pub struct ViewerApp<P: ViewerPlatform> {
    pub state: ViewerState,
    pub platform: P,
}

impl<P: ViewerPlatform> ViewerApp<P> {
    pub fn new(state: ViewerState, platform: P) -> Self {
        Self { state, platform }
    }
}

impl<P: ViewerPlatform> eframe::App for ViewerApp<P> {
    fn update(&mut self, ctx: &eframe::egui::Context, _frame: &mut eframe::Frame) {
        self.state.update_frame(&mut self.platform, ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.platform.save_settings(&self.state);
    }
}

pub fn load_embedded_formatter() -> Option<daqcore::formatter::Formatter> {
    daqcore::formatter::Formatter::from_json(include_str!("../formatter_config.json"))
        .map_err(|e| log::error!("Invalid embedded formatter: {e}"))
        .ok()
}
