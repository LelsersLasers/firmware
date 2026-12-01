use eframe::egui;
use std::collections::BTreeMap;

/// Compact sidebar editor for [`daqcore::analysis::VehicleParams`] (`param.*` constants).
///
/// Any edit immediately updates the active profile in `router` and invalidates the query cache
/// so derived VD, aero, brake, tire-load, and EV energy formulas recompute live.
pub fn show_vehicle_params_section(
    ui: &mut egui::Ui,
    router: &mut daqcore::router::VirtualTimelineRouter,
    muted_color: egui::Color32,
) {
    ui.label(
        egui::RichText::new("VEHICLE PARAMETERS (param.*)")
            .small()
            .strong()
            .color(muted_color),
    );
    ui.add_space(2.0);

    let (active_id, profile_choices, grouped_entries, json_export) = {
        let vp = router.formula_engine().vehicle_params();
        let active_id = vp.active_profile.clone();
        let profile_choices: Vec<(String, String)> = vp
            .profiles
            .iter()
            .map(|p| (p.id.clone(), p.name.clone()))
            .collect();
        let active = vp.active();
        let mut groups: BTreeMap<String, Vec<(String, String, String, f64)>> = BTreeMap::new();
        for (key, entry) in &active.params {
            let group = if entry.group.trim().is_empty() {
                "General".to_owned()
            } else {
                entry.group.clone()
            };
            groups.entry(group).or_default().push((
                key.clone(),
                entry.label.clone(),
                entry.unit.clone(),
                entry.value,
            ));
        }
        let json_export = vp.to_json_pretty().ok();
        (active_id, profile_choices, groups, json_export)
    };

    let mut next_profile: Option<String> = None;
    let mut reset_profile = false;
    let mut preview_params: Vec<(String, f64)> = Vec::new();
    let mut committed_params: Vec<(String, f64)> = Vec::new();
    let mut sync_profile = false;

    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new("Profile:").small());
        for (pid, pname) in &profile_choices {
            if ui
                .selectable_label(*pid == active_id, egui::RichText::new(pid).small().strong())
                .on_hover_text(pname)
                .clicked()
                && *pid != active_id
            {
                next_profile = Some(pid.clone());
            }
        }
    });

    ui.horizontal_wrapped(|ui| {
        if ui
            .small_button("Reset Defaults")
            .on_hover_text("Restore built-in PER26/PER27 constants for the active profile")
            .clicked()
        {
            reset_profile = true;
        }
        if let Some(json) = json_export
            && ui
                .small_button("Copy JSON")
                .on_hover_text("Copy all vehicle profiles as JSON")
                .clicked()
        {
            ui.ctx().copy_text(json);
        }
    });

    ui.add_space(2.0);
    for (group_name, entries) in grouped_entries {
        egui::CollapsingHeader::new(egui::RichText::new(&group_name).small().strong())
            .id_salt(("vehicle_params_group", &active_id, &group_name))
            .default_open(false)
            .show(ui, |ui| {
                for (key, label, unit, mut value) in entries {
                    let speed = (value.abs() * 0.005).max(0.01);
                    let row_w = ui.available_width().max(120.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(row_w, 20.0),
                        egui::Layout::right_to_left(egui::Align::Center),
                        |ui| {
                            ui.add_sized(
                                [38.0, 18.0],
                                egui::Label::new(egui::RichText::new(&unit).small().weak())
                                    .truncate(),
                            );
                            let resp = ui.add(
                                egui::DragValue::new(&mut value)
                                    .speed(speed)
                                    .max_decimals(4),
                            );
                            if resp.changed() {
                                if resp.dragged() {
                                    preview_params.push((key.clone(), value));
                                } else {
                                    committed_params.push((key.clone(), value));
                                }
                            } else if resp.drag_stopped() {
                                sync_profile = true;
                            }
                            ui.with_layout(
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.add(
                                        egui::Label::new(egui::RichText::new(&label).small())
                                            .truncate(),
                                    )
                                    .on_hover_text(format!("{label}\nFormula ref: param.{key}"));
                                },
                            );
                        },
                    );
                }
            });
    }

    if let Some(pid) = next_profile {
        router.set_active_vehicle_profile(&pid);
    }
    if reset_profile {
        router.reset_active_vehicle_profile();
    }
    for (key, value) in preview_params {
        router.formula_engine_mut().set_vehicle_param(&key, value);
    }
    for (key, value) in committed_params {
        router.set_vehicle_param(&key, value);
    }
    if sync_profile {
        router.sync_active_vehicle_profile();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vehicle_params_section_renders_cleanly_within_sidebar_width() {
        let t0 = daqcore::time::Time::from_unix_millis(1_794_500_000_000);
        let mut router =
            daqcore::router::VirtualTimelineRouter::live(t0, 30.0).expect("live router");
        let ctx = egui::Context::default();
        let raw_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(260.0, 600.0),
            )),
            ..Default::default()
        };
        let _ = ctx.run(raw_input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_vehicle_params_section(ui, &mut router, egui::Color32::GRAY);
            });
        });
    }
}
