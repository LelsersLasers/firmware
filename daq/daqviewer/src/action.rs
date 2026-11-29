use crate::widget_constructor;
use std::path;

#[derive(Debug, Clone)]
pub enum AppAction {
    SpawnWidget(widget_constructor::WidgetConstructor),
    AttachStore(path::PathBuf),
    ConnectCloud(String),
    DisconnectCloud,
    SyncCloudNow,
    OpenAnnotationModal,
    LoadWorkspacePreset {
        preset_id: String,
        apply_time_context: bool,
    },
    OpenWorkspaceViewModal,
    CopyWorkspaceShareString,
    CopyWorkspaceShareUrl,
    OpenExportDataModal,
    ToggleSidebar,
    FocusSidebarSearch,
    ToggleCommandPalette,
    CloseActiveWidget,
    ClearWorkspace,
    RenamePane {
        tile_id: egui_tiles::TileId,
        title: String,
    },
    ResetPaneTitle {
        tile_id: egui_tiles::TileId,
    },
    ClosePane {
        tile_id: egui_tiles::TileId,
    },
    IncreaseScale,
    DecreaseScale,
    TogglePlayback,
    StepPlayhead {
        direction: i64,
        fine: bool,
    },
    PanWindow {
        direction: i64,
    },
    ZoomWindow {
        factor: f64,
    },
    JumpStint {
        direction: i64,
    },
    FitDay,
    ToggleFoldGaps,
    DetectLaps {
        gate: Option<daqcore::analysis::StartFinishGate>,
        range_ms: Option<(i64, i64)>,
        auto_compare_best_two: bool,
    },
    FocusAnnotation {
        annotation_id: String,
        start_utc_ms: i64,
        end_utc_ms: Option<i64>,
        toggle_compare: bool,
    },
    SetReferenceAnnotation {
        annotation_id: String,
        start_utc_ms: i64,
        end_utc_ms: Option<i64>,
    },
    SetPrimaryOverlayAnnotation {
        annotation_id: String,
        start_utc_ms: i64,
        end_utc_ms: Option<i64>,
    },
    SwapComparisonReference,
    StepComparisonOverlay {
        direction: i32,
    },
    SetComparisonDistanceWindow(Option<(f64, f64)>),
    ClearComparisonSelection,
    Undo,
    Redo,
}

impl AppAction {
    pub fn cmd_palette_actions() -> Vec<(&'static str, Self)> {
        Self::cmd_palette_actions_for(true)
    }

    pub fn cmd_palette_actions_for(supports_hardware_widgets: bool) -> Vec<(&'static str, Self)> {
        let mut actions = vec![
            (
                "Workspace: VD — Handling, Suspension & G-G",
                Self::LoadWorkspacePreset {
                    preset_id: "vd_handling_suspension".to_owned(),
                    apply_time_context: true,
                },
            ),
            (
                "Workspace: Tires & Load Transfer — Fz/Fx, Wheel Speeds, Roll & Slip",
                Self::LoadWorkspacePreset {
                    preset_id: "tires_load_transfer".to_owned(),
                    apply_time_context: true,
                },
            ),
            (
                "Workspace: Driver & Lap Analysis — Deltas, Distance Traces & Track Map",
                Self::LoadWorkspacePreset {
                    preset_id: "driver_lap_analysis".to_owned(),
                    apply_time_context: true,
                },
            ),
            (
                "Workspace: Aerodynamics — Ride Height, Heave, Pitch & Coastdown",
                Self::LoadWorkspacePreset {
                    preset_id: "aero_ride_height".to_owned(),
                    apply_time_context: true,
                },
            ),
            (
                "Workspace: Brakes, Slip & MCAN Torque Response",
                Self::LoadWorkspacePreset {
                    preset_id: "brakes_controls_tv".to_owned(),
                    apply_time_context: true,
                },
            ),
            (
                "Workspace: Powertrain — Accumulator, Torque, Efficiency & Overload",
                Self::LoadWorkspacePreset {
                    preset_id: "powertrain_accumulator".to_owned(),
                    apply_time_context: true,
                },
            ),
            (
                "Workspace: Thermals & Cooling — IGBTs, Motors, Oil, Pack & Pumps",
                Self::LoadWorkspacePreset {
                    preset_id: "thermals_cooling".to_owned(),
                    apply_time_context: true,
                },
            ),
            (
                "Workspace: Sensors & Controls — IMU, GPS, Pedals & Steering",
                Self::LoadWorkspacePreset {
                    preset_id: "sensors_controls".to_owned(),
                    apply_time_context: true,
                },
            ),
            (
                "Workspace: Trackside Live Debug — CAN Table, States, Health & Laps",
                Self::LoadWorkspacePreset {
                    preset_id: "trackside_live_debug".to_owned(),
                    apply_time_context: true,
                },
            ),
            (
                "Detect GPS Laps in Current Window",
                Self::DetectLaps {
                    gate: None,
                    range_ms: None,
                    auto_compare_best_two: true,
                },
            ),
            (
                "Export Dataset (Parquet / CSV / MATLAB .mat)...",
                Self::OpenExportDataModal,
            ),
            (
                "Save / Import Workspace View (.daqview.json / Share String)...",
                Self::OpenWorkspaceViewModal,
            ),
            (
                "Copy Workspace Share URL (/daqview/daqview1:...)",
                Self::CopyWorkspaceShareUrl,
            ),
            (
                "Copy Workspace Share String (daqview1:...)",
                Self::CopyWorkspaceShareString,
            ),
            ("Edit: Undo (Ctrl+Z)", Self::Undo),
            ("Edit: Redo (Ctrl+Shift+Z)", Self::Redo),
            ("Clear Workspace (Close All Views)", Self::ClearWorkspace),
            (
                "Spawn YT Plot",
                Self::SpawnWidget(widget_constructor::WidgetConstructor::ScopeEmpty),
            ),
            (
                "Spawn State Lanes",
                Self::SpawnWidget(widget_constructor::WidgetConstructor::StateLane),
            ),
            (
                "Spawn XY Scatter",
                Self::SpawnWidget(widget_constructor::WidgetConstructor::XYScatter),
            ),
            (
                "Spawn Histogram (Damper / Speed / Power)",
                Self::SpawnWidget(widget_constructor::WidgetConstructor::Histogram),
            ),
            (
                "Preset: Damper Velocity Histogram",
                Self::SpawnWidget(widget_constructor::WidgetConstructor::PresetDamperHistogram),
            ),
            (
                "Preset: Speed Distribution Histogram",
                Self::SpawnWidget(widget_constructor::WidgetConstructor::PresetSpeedHistogram),
            ),
            (
                "Spawn Lap & Stint Summary Table",
                Self::SpawnWidget(widget_constructor::WidgetConstructor::LapSummary),
            ),
            (
                "Spawn GPS Plot",
                Self::SpawnWidget(widget_constructor::WidgetConstructor::GpsPlot),
            ),
            (
                "Preset: G-G Diagram",
                Self::SpawnWidget(widget_constructor::WidgetConstructor::PresetGgDiagram),
            ),
            (
                "Preset: Handling Understeer",
                Self::SpawnWidget(widget_constructor::WidgetConstructor::PresetHandlingUndersteer),
            ),
            (
                "Preset: Battery Pack Overview",
                Self::SpawnWidget(widget_constructor::WidgetConstructor::PresetBatteryOverview),
            ),
            (
                "Spawn CAN Table",
                Self::SpawnWidget(widget_constructor::WidgetConstructor::ViewerTable),
            ),
            (
                "Spawn CAN List",
                Self::SpawnWidget(widget_constructor::WidgetConstructor::ViewerList),
            ),
            (
                "Spawn Bus Load",
                Self::SpawnWidget(widget_constructor::WidgetConstructor::BusLoad),
            ),
            (
                "Spawn Jitter",
                Self::SpawnWidget(widget_constructor::WidgetConstructor::Jitter),
            ),
            (
                "Spawn daqcloud Stats Dashboard",
                Self::SpawnWidget(widget_constructor::WidgetConstructor::CloudStats),
            ),
        ];

        if supports_hardware_widgets {
            actions.extend([
                (
                    "Spawn Bootloader",
                    Self::SpawnWidget(widget_constructor::WidgetConstructor::Bootloader),
                ),
                (
                    "Spawn Log Parser",
                    Self::SpawnWidget(widget_constructor::WidgetConstructor::LogParser),
                ),
                (
                    "Spawn Send UI",
                    Self::SpawnWidget(widget_constructor::WidgetConstructor::SendUi),
                ),
                (
                    "Spawn HIL",
                    Self::SpawnWidget(widget_constructor::WidgetConstructor::Hil),
                ),
            ]);
        }

        actions
    }
}
