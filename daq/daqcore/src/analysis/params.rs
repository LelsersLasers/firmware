use crate::analysis::AnalysisError;
use std::collections::BTreeMap;

/// Namespace prefix for vehicle parameter references in derived-signal expressions
/// (e.g., `param.mass_kg`, `param.wheelbase_m`).
pub const PARAM_PREFIX: &str = "param.";

/// Embedded default vehicle parameter profiles from `daq/config/vehicle_params.json`.
pub const BUILTIN_VEHICLE_PARAMS_JSON: &str = include_str!("../../../config/vehicle_params.json");

/// Returns `true` if `reference` addresses a configurable vehicle parameter (`param.<key>`).
pub fn is_param_ref(reference: &str) -> bool {
    reference.trim().starts_with(PARAM_PREFIX)
}

/// Strip the `param.` prefix from a parameter reference, returning the bare parameter key.
pub fn strip_param_prefix(reference: &str) -> Option<&str> {
    let key = reference.trim().strip_prefix(PARAM_PREFIX)?;
    (!key.is_empty()).then_some(key)
}

/// Single scalar vehicle parameter entry with metadata for UI editing and units display.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct VehicleParamEntry {
    pub value: f64,
    #[serde(default)]
    pub unit: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub group: String,
}

/// Named collection of physical vehicle parameters (e.g. `PER26`, `PER27`).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct VehicleProfile {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub params: BTreeMap<String, VehicleParamEntry>,
    #[serde(default)]
    pub updated_at_ms: i64,
}

/// Complete vehicle parameter registry supporting multiple car profiles and live overrides.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct VehicleParams {
    pub active_profile: String,
    pub profiles: Vec<VehicleProfile>,
}

impl Default for VehicleParams {
    fn default() -> Self {
        Self::with_builtin()
    }
}

impl VehicleParams {
    /// Load the embedded repo-tracked profiles from `daq/config/vehicle_params.json`.
    pub fn with_builtin() -> Self {
        Self::from_json_str(BUILTIN_VEHICLE_PARAMS_JSON)
            .expect("embedded daq/config/vehicle_params.json must be valid")
    }

    /// Parse a [`VehicleParams`] JSON string.
    pub fn from_json_str(json: &str) -> Result<Self, AnalysisError> {
        let mut parsed: Self = serde_json::from_str(json)
            .map_err(|e| AnalysisError::ConfigParse(format!("vehicle params JSON error: {e}")))?;
        if parsed.profiles.is_empty() {
            return Err(AnalysisError::ConfigParse(
                "vehicle params must define at least one profile".to_owned(),
            ));
        }
        if !parsed
            .profiles
            .iter()
            .any(|p| p.id == parsed.active_profile)
        {
            parsed.active_profile = parsed.profiles[0].id.clone();
        }
        Ok(parsed)
    }

    /// Serialize to formatted JSON for export/persistence.
    pub fn to_json_pretty(&self) -> Result<String, AnalysisError> {
        serde_json::to_string_pretty(self)
            .map_err(|e| AnalysisError::ConfigParse(format!("serialize vehicle params: {e}")))
    }

    /// Currently active [`VehicleProfile`].
    pub fn active(&self) -> &VehicleProfile {
        self.profiles
            .iter()
            .find(|p| p.id == self.active_profile)
            .unwrap_or(&self.profiles[0])
    }

    /// Mutable reference to the active [`VehicleProfile`].
    pub fn active_mut(&mut self) -> &mut VehicleProfile {
        let idx = self
            .profiles
            .iter()
            .position(|p| p.id == self.active_profile)
            .unwrap_or(0);
        &mut self.profiles[idx]
    }

    /// Switch the active car profile by ID. Returns `true` if the active profile changed.
    pub fn set_active_profile(&mut self, profile_id: &str) -> bool {
        if self.active_profile == profile_id {
            return false;
        }
        if self.profiles.iter().any(|p| p.id == profile_id) {
            self.active_profile = profile_id.to_owned();
            true
        } else {
            false
        }
    }

    /// Look up a scalar parameter value by bare key (`"mass_kg"`) or prefixed ref (`"param.mass_kg"`).
    pub fn get_value(&self, key_or_ref: &str) -> Option<f64> {
        let key = strip_param_prefix(key_or_ref).unwrap_or(key_or_ref.trim());
        self.active()
            .params
            .get(key)
            .map(|entry| entry.value)
            .filter(|v| v.is_finite())
    }

    /// Update a parameter value on the active profile. Returns `true` if modified.
    pub fn set_value(&mut self, key_or_ref: &str, value: f64) -> bool {
        if !value.is_finite() {
            return false;
        }
        let key = strip_param_prefix(key_or_ref)
            .unwrap_or(key_or_ref.trim())
            .to_owned();
        if key.is_empty() {
            return false;
        }
        let profile = self.active_mut();
        if let Some(entry) = profile.params.get_mut(&key) {
            if (entry.value - value).abs() <= f64::EPSILON {
                return false;
            }
            entry.value = value;
            true
        } else {
            profile.params.insert(
                key.clone(),
                VehicleParamEntry {
                    value,
                    unit: String::new(),
                    label: key,
                    group: "Custom".to_owned(),
                },
            );
            true
        }
    }

    /// Reset the currently active profile back to the repo-bundled defaults (if it is a built-in profile).
    pub fn reset_active_to_builtin(&mut self) -> bool {
        let builtin = Self::with_builtin();
        let active_id = self.active_profile.clone();
        let Some(default_profile) = builtin.profiles.into_iter().find(|p| p.id == active_id) else {
            return false;
        };
        if let Some(slot) = self.profiles.iter_mut().find(|p| p.id == active_id) {
            if slot.params == default_profile.params
                && slot.name == default_profile.name
                && slot.description == default_profile.description
            {
                return false;
            }
            let prev_ts = slot.updated_at_ms;
            *slot = default_profile;
            slot.updated_at_ms = prev_ts;
            true
        } else {
            false
        }
    }

    /// Merge synced [`VehicleProfile`] records using Last-Write-Wins (`updated_at_ms`).
    /// Returns `true` if any profile changed.
    pub fn apply_synced_profiles(&mut self, incoming: &[VehicleProfile]) -> bool {
        let mut changed = false;
        for prof in incoming {
            let id = prof.id.trim();
            if id.is_empty() {
                continue;
            }
            if let Some(existing) = self.profiles.iter_mut().find(|p| p.id == id) {
                if prof.updated_at_ms > existing.updated_at_ms
                    || (prof.updated_at_ms == existing.updated_at_ms
                        && prof.updated_at_ms > 0
                        && existing.params != prof.params)
                {
                    let mut clean = prof.clone();
                    clean.id = id.to_owned();
                    *existing = clean;
                    changed = true;
                }
            } else {
                let mut clean = prof.clone();
                clean.id = id.to_owned();
                self.profiles.push(clean);
                changed = true;
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_vehicle_params_loads_per26_and_per27() {
        let mut vp = VehicleParams::with_builtin();
        assert_eq!(vp.active_profile, "PER26");
        assert_eq!(vp.get_value("param.gear_ratio"), Some(12.51));
        assert_eq!(vp.get_value("amk_nominal_torque_nm"), Some(9.8));
        assert_eq!(vp.get_value("mr_front"), Some(1.05));
        assert_eq!(vp.get_value("imu_accel_sign"), Some(-1.0));
        assert_eq!(vp.get_value("drivetrain_eff"), None);
        assert!(vp.set_value("param.mass_kg", 295.0));
        assert_eq!(vp.get_value("mass_kg"), Some(295.0));
        assert!(vp.reset_active_to_builtin());
        assert_eq!(vp.get_value("mass_kg"), Some(280.0));
        assert!(vp.set_active_profile("PER27"));
        assert_eq!(vp.get_value("mass_kg"), Some(265.0));
        assert_eq!(vp.get_value("gear_ratio"), Some(13.0));
        assert_eq!(vp.get_value("aero_cla"), Some(4.5));
        assert_eq!(vp.get_value("mr_front"), Some(1.04));
    }
}
