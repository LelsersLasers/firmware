pub mod align;
pub mod distance;
pub mod expr;
pub mod laps;
pub mod params;

pub use align::{
    AlignedXY, AlignedXYZ, TargetGrid, align_series_map, align_xy_pairs, align_xyz_triples,
    infer_series_staleness_ms, infer_signal_series_staleness_ms, resample_continuous_linear,
    resample_discrete_hold, series_to_timestamp_values,
};
pub use distance::{
    DEFAULT_SPEED_INTEGRATION_GAP_MS, DistanceSeries, compute_distance_axis,
    compute_distance_axis_with_max_gap, integrate_velocity_samples, map_series_to_distance,
};
pub use expr::{
    AnalysisError, BinaryOp, CompiledDerivedSignal, DEFAULT_DERIVATIVE_WINDOW_MS,
    DEFAULT_MAX_STALENESS_MS, DerivedSignalDef, DerivedSignalsConfigFile, Expr, ScalarFn, SeriesFn,
    UnaryOp, canonicalize_signal_ref, compile_and_sort_derived_signals, eval_series_fn,
};
pub use laps::{
    DetectedLap, LapDeltaSeries, LapDetectionConfig, MeanStd, RunMetricInputs, RunMetrics,
    StartFinishGate, compute_lap_delta, compute_run_metrics, detect_laps_from_gps,
    infer_start_finish_gate,
};
pub use params::{
    BUILTIN_VEHICLE_PARAMS_JSON, PARAM_PREFIX, VehicleParamEntry, VehicleParams, VehicleProfile,
    is_param_ref, strip_param_prefix,
};

use crate::router::{
    BUCKET_1HZ_MS, BUCKET_10HZ_MS, EnvelopePoint, Resolution, SignalSeries, build_envelope_buckets,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, path,
};

/// Legacy built-in derived signal IDs that were retired from `daq/config/derived_signals.json`
/// and should not be resurrected from older synced registries.
pub const RETIRED_BUILTIN_SIGNAL_IDS: &[&str] = &[
    "vd.fl_damper_vel_mms",
    "vd.fr_damper_vel_mms",
    "vd.rl_damper_vel_mms",
    "vd.rr_damper_vel_mms",
    "vd.fl_shockpot_50hz_mm",
    "vd.fr_shockpot_50hz_mm",
    "vd.rl_shockpot_50hz_mm",
    "vd.rr_shockpot_50hz_mm",
    "vd.understeer_gradient",
    "aero.drag_load_transfer_n",
    "aero.est_cda",
    "brakes.hyd_force_total_n",
    "driver.input_intensity",
];
/// Embedded JSON configuration from `daq/config/derived_signals.json`.
pub const BUILTIN_DERIVED_SIGNALS_JSON: &str = include_str!("../../../config/derived_signals.json");

/// Native vectorized formula and multi-rate alignment engine.
///
/// Evaluates both repo-tracked derived signals (`daq/config/derived_signals.json`) and
/// ad-hoc user formulas across raw CAN signals and nested derived channels.
#[derive(Debug, Clone)]
pub struct FormulaEngine {
    ordered: Vec<CompiledDerivedSignal>,
    index_by_id: BTreeMap<String, usize>,
    max_staleness_ms: i64,
    vehicle_params: VehicleParams,
}

impl Default for FormulaEngine {
    fn default() -> Self {
        Self::with_builtin_config()
    }
}

impl FormulaEngine {
    /// Create an empty `FormulaEngine` with no pre-registered derived channels.
    pub fn empty() -> Self {
        Self {
            ordered: Vec::new(),
            index_by_id: BTreeMap::new(),
            max_staleness_ms: DEFAULT_MAX_STALENESS_MS,
            vehicle_params: VehicleParams::with_builtin(),
        }
    }

    /// Create a `FormulaEngine` pre-populated with `daq/config/derived_signals.json`.
    pub fn with_builtin_config() -> Self {
        Self::from_json_str(BUILTIN_DERIVED_SIGNALS_JSON)
            .expect("embedded daq/config/derived_signals.json must be valid")
    }

    /// Return the built-in [`DerivedSignalDef`] definitions from `daq/config/derived_signals.json`.
    pub fn builtin_defs() -> Vec<DerivedSignalDef> {
        parse_derived_signals_json(BUILTIN_DERIVED_SIGNALS_JSON)
            .expect("embedded daq/config/derived_signals.json must be valid")
    }

    /// Construct a `FormulaEngine` from a slice of [`DerivedSignalDef`]s.
    pub fn from_defs(defs: &[DerivedSignalDef]) -> Result<Self, AnalysisError> {
        let ordered = compile_and_sort_derived_signals(defs)?;
        let index_by_id = ordered
            .iter()
            .enumerate()
            .map(|(i, c)| (c.def.id.clone(), i))
            .collect();
        Ok(Self {
            ordered,
            index_by_id,
            max_staleness_ms: DEFAULT_MAX_STALENESS_MS,
            vehicle_params: VehicleParams::with_builtin(),
        })
    }

    /// Construct a `FormulaEngine` from a JSON string (accepting either `{"derived_signals": [...]}`
    /// or a top-level JSON array `[...]`).
    pub fn from_json_str(json: &str) -> Result<Self, AnalysisError> {
        let defs = parse_derived_signals_json(json)?;
        Self::from_defs(&defs)
    }

    /// Load a `FormulaEngine` from a `.json` file on disk.
    pub fn load_json_file(path: impl AsRef<path::Path>) -> Result<Self, AnalysisError> {
        let content = fs::read_to_string(path.as_ref())
            .map_err(|e| AnalysisError::ConfigParse(e.to_string()))?;
        Self::from_json_str(&content)
    }

    pub fn max_staleness_ms(&self) -> i64 {
        self.max_staleness_ms
    }

    pub fn set_max_staleness_ms(&mut self, max_staleness_ms: i64) {
        self.max_staleness_ms = max_staleness_ms.max(1);
    }

    pub fn vehicle_params(&self) -> &VehicleParams {
        &self.vehicle_params
    }

    pub fn vehicle_params_mut(&mut self) -> &mut VehicleParams {
        &mut self.vehicle_params
    }

    pub fn set_vehicle_params(&mut self, params: VehicleParams) {
        self.vehicle_params = params;
    }

    pub fn set_vehicle_param(&mut self, key_or_ref: &str, value: f64) -> bool {
        self.vehicle_params.set_value(key_or_ref, value)
    }

    pub fn set_active_vehicle_profile(&mut self, profile_id: &str) -> bool {
        self.vehicle_params.set_active_profile(profile_id)
    }

    pub fn reset_active_vehicle_profile(&mut self) -> bool {
        self.vehicle_params.reset_active_to_builtin()
    }

    pub fn apply_synced_vehicle_profiles(&mut self, profiles: &[VehicleProfile]) -> bool {
        self.vehicle_params.apply_synced_profiles(profiles)
    }

    pub fn contains(&self, id: &str) -> bool {
        self.index_by_id.contains_key(id.trim())
    }

    pub fn get(&self, id: &str) -> Option<&CompiledDerivedSignal> {
        let idx = *self.index_by_id.get(id.trim())?;
        self.ordered.get(idx)
    }

    pub fn definitions(&self) -> &[CompiledDerivedSignal] {
        &self.ordered
    }

    pub fn unit_for(&self, id: &str) -> Option<&str> {
        self.get(id).map(|c| c.def.unit.as_str())
    }

    pub fn label_for(&self, id: &str) -> Option<&str> {
        self.get(id).map(|c| c.def.label.as_str())
    }

    /// Insert or update a derived channel definition, re-verifying topological order and
    /// rejecting cycles or syntax errors without mutating `self` on failure.
    pub fn upsert_formula(&mut self, def: DerivedSignalDef) -> Result<(), AnalysisError> {
        let target_id = def.id.trim();
        if target_id.is_empty() {
            return Err(AnalysisError::EmptyChannelId);
        }
        let mut current_defs: Vec<DerivedSignalDef> =
            self.ordered.iter().map(|c| c.def.clone()).collect();
        if let Some(existing) = current_defs.iter_mut().find(|d| d.id == target_id) {
            *existing = def;
        } else {
            current_defs.push(def);
        }
        let updated = Self::from_defs(&current_defs)?;
        self.ordered = updated.ordered;
        self.index_by_id = updated.index_by_id;
        Ok(())
    }

    /// Merge multiple derived channel definitions into `self`.
    pub fn merge_defs(&mut self, defs: &[DerivedSignalDef]) -> Result<(), AnalysisError> {
        let mut current_defs: Vec<DerivedSignalDef> =
            self.ordered.iter().map(|c| c.def.clone()).collect();
        for def in defs {
            let target_id = def.id.trim();
            if target_id.is_empty() {
                return Err(AnalysisError::EmptyChannelId);
            }
            if let Some(existing) = current_defs.iter_mut().find(|d| d.id == target_id) {
                *existing = def.clone();
            } else {
                current_defs.push(def.clone());
            }
        }
        let updated = Self::from_defs(&current_defs)?;
        self.ordered = updated.ordered;
        self.index_by_id = updated.index_by_id;
        Ok(())
    }

    /// Remove a derived channel by ID. Returns `true` if it was present.
    pub fn remove_formula(&mut self, id: &str) -> bool {
        let target_id = id.trim();
        if !self.index_by_id.contains_key(target_id) {
            return false;
        }
        let remaining: Vec<DerivedSignalDef> = self
            .ordered
            .iter()
            .filter(|c| c.def.id != target_id)
            .map(|c| c.def.clone())
            .collect();
        if let Ok(updated) = Self::from_defs(&remaining) {
            self.ordered = updated.ordered;
            self.index_by_id = updated.index_by_id;
            true
        } else {
            false
        }
    }

    /// Reconcile a slice of synced [`DerivedSignalDef`] records (including tombstones with `deleted = true`)
    /// into `self` using last-write-wins `updated_at_ms`. Returns `true` if `self` changed.
    pub fn apply_synced_defs(&mut self, defs: &[DerivedSignalDef]) -> bool {
        let mut changed = false;
        for def in defs {
            let target_id = def.id.trim();
            if target_id.is_empty() {
                continue;
            }
            if RETIRED_BUILTIN_SIGNAL_IDS.contains(&target_id) {
                if self.remove_formula(target_id) {
                    changed = true;
                }
                continue;
            }
            if def.deleted {
                if let Some(existing) = self.get(target_id)
                    && def.updated_at_ms >= existing.def.updated_at_ms
                    && self.remove_formula(target_id)
                {
                    changed = true;
                }
            } else {
                let should_apply = self.get(target_id).is_none_or(|existing| {
                    def.updated_at_ms > existing.def.updated_at_ms
                        || (def.updated_at_ms == existing.def.updated_at_ms && existing.def != *def)
                });
                if should_apply && self.upsert_formula(def.clone()).is_ok() {
                    changed = true;
                }
            }
        }
        changed
    }

    /// Compute the topological execution plan for `expr`:
    /// returns `(ordered_derived_channels, leaf_raw_signal_ids)`.
    pub fn execution_plan_for_expr(
        &self,
        expr: &Expr,
    ) -> Result<(Vec<CompiledDerivedSignal>, Vec<String>), AnalysisError> {
        let mut needed_derived_ids = BTreeSet::new();
        let mut leaf_raw_ids = BTreeSet::new();
        let mut stack = expr.referenced_signals();

        while let Some(ref_id) = stack.pop() {
            if is_param_ref(&ref_id) {
                continue;
            }
            if let Some(compiled) = self.get(&ref_id) {
                if needed_derived_ids.insert(compiled.def.id.clone()) {
                    for dep in &compiled.dependencies {
                        stack.push(dep.clone());
                    }
                }
            } else {
                leaf_raw_ids.insert(ref_id);
            }
        }

        // Preserve the precomputed topological order in `self.ordered`
        let ordered_derived: Vec<CompiledDerivedSignal> = self
            .ordered
            .iter()
            .filter(|c| needed_derived_ids.contains(&c.def.id))
            .cloned()
            .collect();

        Ok((ordered_derived, leaf_raw_ids.into_iter().collect()))
    }

    /// Return `true` if every required raw signal branch of `expr` (recursing through derived
    /// dependencies and treating `coalesce(...)` as OR and `param.*` as always available) is
    /// satisfied by `is_raw_available`.
    pub fn is_expr_satisfiable<F>(&self, expr: &Expr, is_raw_available: &F) -> bool
    where
        F: Fn(&str) -> bool,
    {
        let visiting = std::cell::RefCell::new(BTreeSet::<String>::new());
        self.is_expr_satisfiable_inner(expr, is_raw_available, &visiting)
    }

    fn is_expr_satisfiable_inner<F>(
        &self,
        expr: &Expr,
        is_raw_available: &F,
        visiting: &std::cell::RefCell<BTreeSet<String>>,
    ) -> bool
    where
        F: Fn(&str) -> bool,
    {
        expr.is_satisfiable(&|ref_id| {
            if is_param_ref(ref_id) {
                return true;
            }
            if let Some(compiled) = self.get(ref_id) {
                if !visiting.borrow_mut().insert(compiled.def.id.clone()) {
                    return false;
                }
                let ok = self.is_expr_satisfiable_inner(&compiled.ast, is_raw_available, visiting);
                visiting.borrow_mut().remove(&compiled.def.id);
                ok
            } else {
                is_raw_available(ref_id)
            }
        })
    }

    /// Return `true` if `expr` or any derived channel in its execution plan uses a stateful
    /// time-series calculus/window function (`integral`, `derivative`, `lowpass`, `rolling_mean`).
    pub fn plan_contains_series_fn(&self, expr: &Expr) -> bool {
        if expr.contains_series_fn() {
            return true;
        }
        let Ok((derived_plan, _)) = self.execution_plan_for_expr(expr) else {
            return false;
        };
        derived_plan
            .iter()
            .any(|step| step.ast.contains_series_fn())
    }

    /// Evaluate a registered derived channel by `channel_id` using `fetch_raw` to retrieve
    /// any underlying raw CAN signals.
    pub fn evaluate_channel_with<F>(
        &self,
        channel_id: &str,
        grid: &TargetGrid,
        resolution: Resolution,
        fetch_raw: F,
    ) -> Result<SignalSeries, AnalysisError>
    where
        F: FnMut(&str) -> SignalSeries,
    {
        let canonical = canonicalize_signal_ref(channel_id);
        let compiled = self
            .get(channel_id)
            .or_else(|| self.get(&canonical))
            .ok_or_else(|| AnalysisError::UnknownChannel(channel_id.to_owned()))?;
        let ast = compiled.ast.clone();
        self.evaluate_expr_with(&ast, grid, resolution, fetch_raw)
    }

    /// Evaluate an arbitrary [`Expr`] AST using `fetch_raw` to retrieve underlying raw CAN signals.
    pub fn evaluate_expr_with<F>(
        &self,
        expr: &Expr,
        grid: &TargetGrid,
        resolution: Resolution,
        mut fetch_raw: F,
    ) -> Result<SignalSeries, AnalysisError>
    where
        F: FnMut(&str) -> SignalSeries,
    {
        let (derived_plan, raw_ids) = self.execution_plan_for_expr(expr)?;

        let mut raw_series_map: BTreeMap<String, SignalSeries> = BTreeMap::new();
        for raw_id in &raw_ids {
            raw_series_map.insert(raw_id.clone(), fetch_raw(raw_id));
        }

        if !raw_ids.is_empty() && raw_series_map.values().all(SignalSeries::is_empty) {
            return Ok(SignalSeries::empty_for(resolution));
        }

        let any_envelope = raw_series_map
            .values()
            .any(|s| matches!(s, SignalSeries::Envelope(_)));
        let all_envelope = !raw_series_map.is_empty()
            && raw_series_map
                .values()
                .filter(|s| !s.is_empty())
                .all(|s| matches!(s, SignalSeries::Envelope(_)));

        let effective_staleness_ms = if any_envelope {
            self.max_staleness_ms.max(BUCKET_1HZ_MS * 2)
        } else {
            self.max_staleness_ms
        };

        let has_series_fn =
            expr.contains_series_fn() || derived_plan.iter().any(|s| s.ast.contains_series_fn());

        let param_refs = self.collect_param_refs(expr, &derived_plan);

        // Stateful calculus/window functions (`derivative`, `integral`, `lowpass`, `rolling_mean`, etc.)
        // must be evaluated on the native union grid first before resampling onto an explicit/uniform
        // target grid so coarse export grids do not distort derivatives/filters or exceed staleness.
        let (timestamps_ms, mean_cols, mean_out) = if has_series_fn
            && !matches!(grid, TargetGrid::Union)
        {
            let (union_ts, mut union_cols) =
                align_series_map(&raw_series_map, &TargetGrid::Union, effective_staleness_ms);
            if union_ts.is_empty() {
                return Ok(SignalSeries::empty_for(resolution));
            }
            self.inject_param_columns(&param_refs, union_ts.len(), &mut union_cols);
            for step in &derived_plan {
                let vals = step
                    .ast
                    .eval_aligned(&union_ts, &union_cols, effective_staleness_ms)?;
                union_cols.insert(step.def.id.clone(), vals);
            }
            let union_out = expr.eval_aligned(&union_ts, &union_cols, effective_staleness_ms)?;

            let target_ts = grid.build_timestamps([union_ts.as_slice()]);
            if target_ts.is_empty() {
                return Ok(SignalSeries::empty_for(resolution));
            }
            let resampled_out = resample_continuous_linear(
                &union_ts,
                &union_out,
                &target_ts,
                effective_staleness_ms,
            );
            let mut resampled_cols = BTreeMap::new();
            if all_envelope {
                for (k, v) in &union_cols {
                    resampled_cols.insert(
                        k.clone(),
                        resample_continuous_linear(
                            &union_ts,
                            v,
                            &target_ts,
                            effective_staleness_ms,
                        ),
                    );
                }
            }
            (target_ts, resampled_cols, resampled_out)
        } else {
            let (timestamps_ms, mut mean_cols) =
                align_series_map(&raw_series_map, grid, effective_staleness_ms);
            if timestamps_ms.is_empty() {
                return Ok(SignalSeries::empty_for(resolution));
            }
            self.inject_param_columns(&param_refs, timestamps_ms.len(), &mut mean_cols);
            for step in &derived_plan {
                let vals =
                    step.ast
                        .eval_aligned(&timestamps_ms, &mean_cols, effective_staleness_ms)?;
                mean_cols.insert(step.def.id.clone(), vals);
            }
            let mean_out = expr.eval_aligned(&timestamps_ms, &mean_cols, effective_staleness_ms)?;
            (timestamps_ms, mean_cols, mean_out)
        };

        // If an overview resolution was requested (or all inputs were fallback Envelopes),
        // produce a SignalSeries::Envelope preserving min/max bounds.
        if resolution != Resolution::FullRes || all_envelope {
            if all_envelope {
                let mut min_cols = align_envelope_bound(
                    &raw_series_map,
                    &timestamps_ms,
                    effective_staleness_ms,
                    false,
                );
                let mut max_cols = align_envelope_bound(
                    &raw_series_map,
                    &timestamps_ms,
                    effective_staleness_ms,
                    true,
                );
                self.inject_param_columns(&param_refs, timestamps_ms.len(), &mut min_cols);
                self.inject_param_columns(&param_refs, timestamps_ms.len(), &mut max_cols);

                for step in &derived_plan {
                    if let Ok((lo, hi)) = step.ast.eval_bounds_aligned(
                        &timestamps_ms,
                        &mean_cols,
                        &min_cols,
                        &max_cols,
                        effective_staleness_ms,
                    ) {
                        min_cols.insert(step.def.id.clone(), lo);
                        max_cols.insert(step.def.id.clone(), hi);
                    }
                }

                let (low_out, high_out) = expr
                    .eval_bounds_aligned(
                        &timestamps_ms,
                        &mean_cols,
                        &min_cols,
                        &max_cols,
                        effective_staleness_ms,
                    )
                    .unwrap_or_else(|_| (mean_out.clone(), mean_out.clone()));

                let mut buckets = Vec::with_capacity(timestamps_ms.len());
                for i in 0..timestamps_ms.len() {
                    let mean = mean_out[i];
                    if !mean.is_finite() {
                        continue;
                    }
                    let lo = if low_out[i].is_finite() {
                        low_out[i]
                    } else {
                        mean
                    };
                    let hi = if high_out[i].is_finite() {
                        high_out[i]
                    } else {
                        mean
                    };
                    let min = mean.min(lo).min(hi);
                    let max = mean.max(lo).max(hi);
                    buckets.push(EnvelopePoint {
                        utc_ms: timestamps_ms[i],
                        min,
                        max,
                        mean,
                    });
                }
                return Ok(SignalSeries::Envelope(buckets));
            }

            let bucket_width_ms = resolution.bucket_width_ms().unwrap_or(BUCKET_10HZ_MS);
            let buckets =
                build_envelope_buckets(timestamps_ms.into_iter().zip(mean_out), bucket_width_ms);
            return Ok(SignalSeries::Envelope(buckets));
        }

        Ok(SignalSeries::Exact {
            timestamps_ms,
            values: mean_out,
        })
    }

    fn collect_param_refs(
        &self,
        expr: &Expr,
        derived_plan: &[CompiledDerivedSignal],
    ) -> BTreeSet<String> {
        let mut refs = BTreeSet::new();
        for r in expr.referenced_signals() {
            if is_param_ref(&r) {
                refs.insert(r);
            }
        }
        for step in derived_plan {
            for r in &step.dependencies {
                if is_param_ref(r) {
                    refs.insert(r.clone());
                }
            }
        }
        refs
    }

    fn inject_param_columns(
        &self,
        param_refs: &BTreeSet<String>,
        len: usize,
        cols: &mut BTreeMap<String, Vec<f64>>,
    ) {
        for pref in param_refs {
            let val = self.vehicle_params.get_value(pref).unwrap_or(f64::NAN);
            cols.insert(pref.clone(), vec![val; len]);
        }
    }
}

fn align_envelope_bound(
    series_map: &BTreeMap<String, SignalSeries>,
    target_ts: &[i64],
    max_staleness_ms: i64,
    use_max: bool,
) -> BTreeMap<String, Vec<f64>> {
    let mut out = BTreeMap::new();
    for (name, series) in series_map {
        let (ts, vals) = match series {
            SignalSeries::Exact {
                timestamps_ms,
                values,
            } => (timestamps_ms.clone(), values.clone()),
            SignalSeries::Envelope(buckets) => {
                let ts: Vec<i64> = buckets.iter().map(|b| b.utc_ms).collect();
                let vals: Vec<f64> = buckets
                    .iter()
                    .map(|b| if use_max { b.max } else { b.min })
                    .collect();
                (ts, vals)
            }
        };
        let sig_staleness_ms = infer_series_staleness_ms(&ts, max_staleness_ms);
        let aligned = resample_continuous_linear(&ts, &vals, target_ts, sig_staleness_ms);
        out.insert(name.clone(), aligned);
    }
    out
}

fn parse_derived_signals_json(json: &str) -> Result<Vec<DerivedSignalDef>, AnalysisError> {
    let trimmed = json.trim();
    if trimmed.starts_with('[') {
        serde_json::from_str::<Vec<DerivedSignalDef>>(trimmed)
            .map_err(|e| AnalysisError::ConfigParse(e.to_string()))
    } else {
        serde_json::from_str::<DerivedSignalsConfigFile>(trimmed)
            .map(|cfg| cfg.derived_signals)
            .map_err(|e| AnalysisError::ConfigParse(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesce_falls_back_across_missing_signals_for_exact_and_envelope() {
        let mut engine = FormulaEngine::empty();
        engine
            .upsert_formula(DerivedSignalDef {
                id: "battery.v_any".to_owned(),
                label: "Unified Voltage".to_owned(),
                expression: "coalesce(pack_analog.pack_voltage, pack_stats.vbatt_adc, 0.0)"
                    .to_owned(),
                unit: "V".to_owned(),
                updated_at_ms: 0,
                deleted: false,
            })
            .unwrap();

        let legacy = SignalSeries::Exact {
            timestamps_ms: vec![0, 100, 200],
            values: vec![500.0, 495.0, 490.0],
        };
        let exact = engine
            .evaluate_channel_with(
                "battery.v_any",
                &TargetGrid::Union,
                Resolution::FullRes,
                |id| {
                    if id == "pack_stats.vbatt_adc" {
                        legacy.clone()
                    } else {
                        SignalSeries::empty_for(Resolution::FullRes)
                    }
                },
            )
            .unwrap();
        let SignalSeries::Exact { values, .. } = exact else {
            panic!("expected exact series");
        };
        assert_eq!(values, vec![500.0, 495.0, 490.0]);

        let env = SignalSeries::Envelope(vec![EnvelopePoint {
            utc_ms: 1000,
            min: 480.0,
            max: 510.0,
            mean: 495.0,
        }]);
        let env_out = engine
            .evaluate_channel_with(
                "battery.v_any",
                &TargetGrid::Union,
                Resolution::Overview1Hz,
                |id| {
                    if id == "pack_stats.vbatt_adc" {
                        env.clone()
                    } else {
                        SignalSeries::empty_for(Resolution::Overview1Hz)
                    }
                },
            )
            .unwrap();
        let SignalSeries::Envelope(pts) = env_out else {
            panic!("expected envelope series");
        };
        assert_eq!(pts.len(), 1);
        assert_eq!(pts[0].min, 480.0);
        assert_eq!(pts[0].max, 510.0);
        assert_eq!(pts[0].mean, 495.0);
    }

    #[test]
    fn formula_engine_resolves_vehicle_params_without_fetching_raw() {
        let mut engine = FormulaEngine::empty();
        engine
            .upsert_formula(DerivedSignalDef {
                id: "vd.test_force_n".to_owned(),
                label: "Test Force".to_owned(),
                expression: "IMU_acceleration.X_axis * 9.80665 * param.mass_kg".to_owned(),
                unit: "N".to_owned(),
                updated_at_ms: 0,
                deleted: false,
            })
            .unwrap();

        let (plan, raw_ids) = engine
            .execution_plan_for_expr(&Expr::parse("vd.test_force_n").unwrap())
            .unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!(raw_ids, vec!["IMU_acceleration.X_axis".to_owned()]);

        let ax = SignalSeries::Exact {
            timestamps_ms: vec![0, 100],
            values: vec![1.0, -0.5],
        };
        let out = engine
            .evaluate_channel_with(
                "vd.test_force_n",
                &TargetGrid::Union,
                Resolution::FullRes,
                |id| {
                    assert_eq!(id, "IMU_acceleration.X_axis");
                    ax.clone()
                },
            )
            .unwrap();
        let SignalSeries::Exact { values, .. } = out else {
            panic!("expected exact series");
        };
        assert!((values[0] - 280.0 * 9.80665).abs() < 1e-6);
        assert!((values[1] + 140.0 * 9.80665).abs() < 1e-6);

        assert!(engine.set_vehicle_param("param.mass_kg", 300.0));
        let out2 = engine
            .evaluate_channel_with(
                "vd.test_force_n",
                &TargetGrid::Union,
                Resolution::FullRes,
                |_| ax.clone(),
            )
            .unwrap();
        let SignalSeries::Exact { values: v2, .. } = out2 else {
            panic!("expected exact series");
        };
        assert!((v2[0] - 300.0 * 9.80665).abs() < 1e-6);
    }

    #[test]
    fn builtin_derived_signals_json_compiles_and_sorts_cleanly() {
        let engine = FormulaEngine::with_builtin_config();
        assert!(engine.contains("battery.voltage_v"));
        assert!(!engine.contains("battery.power_w"));
        assert!(!engine.contains("battery.pack_power_w"));
        assert!(!engine.contains("battery.energy_wh"));
        assert!(engine.contains("battery.power_kw"));
        assert!(engine.contains("battery.pack_power_kw"));
        assert!(engine.contains("battery.energy_kwh"));
        assert!(engine.contains("vd.total_distance_m"));
        assert_eq!(engine.unit_for("vd.total_distance_m"), Some("m"));
        assert!(engine.contains("vd.front_roll_displacement_mm"));
        assert!(engine.contains("vd.front_heave_mm"));
        assert!(engine.contains("vd.rear_heave_mm"));
        assert!(engine.contains("vd.damper_vel_fl_mms"));
        assert!(engine.contains("vd.damper_vel_fl_high_mms"));
        assert!(engine.contains("vd.fz_fl_n"));
        assert!(engine.contains("vd.fx_fl_n"));
        assert!(engine.contains("vd.chassis_roll_deg"));
        assert!(engine.contains("vd.chassis_beta_deg"));
        assert!(engine.contains("powertrain.total_mech_power_kw"));
        assert!(engine.contains("powertrain.efficiency_pct"));
        assert!(engine.contains("aero.downforce_n"));
        assert!(engine.contains("brakes.mech_power_kw"));
        assert!(!engine.contains("vd.fl_damper_vel_mms"));
        assert!(!engine.contains("vd.fl_shockpot_50hz_mm"));
        assert!(!engine.contains("vd.understeer_gradient"));
        assert!(!engine.contains("aero.est_cda"));
        assert!(!engine.contains("brakes.hyd_force_total_n"));
        assert!(!engine.contains("driver.input_intensity"));
        assert!(engine.contains("vd.understeer_deg"));
        assert!(engine.contains("powertrain.total_torque_request"));
        assert_eq!(
            engine
                .get("powertrain.total_torque_request")
                .map(|c| c.def.expression.as_str()),
            Some(
                "INVA_SET.AMK_TorqueSetpoint + INVB_SET.AMK_TorqueSetpoint + INVC_SET.AMK_TorqueSetpoint + INVD_SET.AMK_TorqueSetpoint"
            )
        );
        assert!(engine.contains("thermals.max_igbt_temp_c"));
        assert_eq!(engine.unit_for("battery.power_kw"), Some("kW"));
        assert_eq!(engine.unit_for("battery.pack_power_kw"), Some("kW"));
        assert_eq!(engine.unit_for("battery.energy_kwh"), Some("kWh"));
    }

    /// Milestone 4 Verification (Roadmap Step 4.4):
    /// Multi-rate synthetic inputs (`100 Hz` voltage × `500 Hz` current with a 10-second gap in the middle)
    /// verifying exact numerical output and gap handling (`NaN` across the 10-second gap).
    #[test]
    fn formula_engine_evaluates_multirate_100hz_voltage_times_500hz_current_with_10s_gap() {
        let engine = FormulaEngine::with_builtin_config();

        // Stint 1: 0 ..= 100 ms
        // Stint 2: 10,100 ..= 10,200 ms (after a 10,000 ms gap)
        // `pack_stats.vbatt_adc` at 100 Hz (every 10 ms), calibrated in Volts:
        //   Stint 1: constant 300.0 V, Stint 2: constant 400.0 V
        let mut v_ts = Vec::new();
        let mut v_vals = Vec::new();
        for step in 0..=10 {
            v_ts.push(step * 10);
            v_vals.push(300.0);
        }
        for step in 0..=10 {
            v_ts.push(10_100 + step * 10);
            v_vals.push(400.0);
        }

        // `pack_stats.pack_current` at 500 Hz (every 2 ms):
        //   Stint 1: linear ramp I(t) = 10.0 + 0.1 * t_ms (at t=0 -> 10A, at t=100 -> 20A)
        //    Plus an extra sample at t = 5,000 ms (in the middle of the 10s voltage gap!) to verify
        //   that union-grid timestamps inside the gap emit NaN!
        //   Stint 2: constant I(t) = 50.0 A
        let mut i_ts = Vec::new();
        let mut i_vals = Vec::new();
        for step in 0..=50 {
            let t = step * 2;
            i_ts.push(t);
            i_vals.push(10.0 + 0.1 * (t as f64));
        }
        i_ts.push(5_000);
        i_vals.push(999.0);
        for step in 0..=50 {
            let t = 10_100 + step * 2;
            i_ts.push(t);
            i_vals.push(50.0);
        }

        let series_v = SignalSeries::Exact {
            timestamps_ms: v_ts,
            values: v_vals,
        };
        let series_i = SignalSeries::Exact {
            timestamps_ms: i_ts,
            values: i_vals,
        };

        let power_series = engine
            .evaluate_channel_with(
                "battery.power_kw",
                &TargetGrid::Union,
                Resolution::FullRes,
                |raw_id| match raw_id {
                    "pack_stats.vbatt_adc" => series_v.clone(),
                    "pack_stats.pack_current" => series_i.clone(),
                    _ => SignalSeries::empty_for(Resolution::FullRes),
                },
            )
            .expect("evaluate battery.power_kw");

        let SignalSeries::Exact {
            timestamps_ms,
            values,
        } = power_series
        else {
            panic!("expected Exact series at FullRes");
        };

        // Total union points: 51 (Stint 1 at 2ms) + 1 (at 5000ms) + 51 (Stint 2 at 2ms) = 103
        assert_eq!(timestamps_ms.len(), 103);

        let v1_expected = 300.0;
        for (idx, &val) in values.iter().enumerate().take(51) {
            let t = (idx * 2) as f64;
            let expected_kw = (v1_expected * (10.0 + 0.1 * t)) / 1000.0;
            assert!(
                (val - expected_kw).abs() < 1e-6,
                "mismatch at idx={idx} (t={t}): got {val}, expected {expected_kw}",
            );
        }

        // At idx = 51 (t = 5,000 ms, inside the 10-second gap), voltage is stale -> NaN!
        assert_eq!(timestamps_ms[51], 5_000);
        assert!(
            values[51].is_nan(),
            "expected NaN inside 10s gap at t=5000ms, got {}",
            values[51]
        );

        // Stint 2 (idx 52..=102, t = 10,100 ..= 10,200 ms)
        let v2_expected = 400.0;
        for (idx, &val) in values.iter().enumerate().take(103).skip(52) {
            let expected_kw = (v2_expected * 50.0) / 1000.0;
            assert!(
                (val - expected_kw).abs() < 1e-6,
                "mismatch at idx={idx}: got {val}, expected {expected_kw}",
            );
        }
    }

    #[test]
    fn integrated_signal_at_overview_resolutions_integrates_then_downscales_without_diverging_bounds()
     {
        let engine = FormulaEngine::with_builtin_config();
        let energy_expr = Expr::parse("battery.energy_kwh").expect("parse energy_kwh");
        assert!(engine.plan_contains_series_fn(&energy_expr));

        // 1. High-rate (100 Hz) oscillating current around 20 A (between 0 A and 40 A) over 10 seconds,
        //    evaluated at Overview1Hz from Exact inputs (integrate high-rate, then downscale).
        let vbatt_adc_const = 100.0; // -> 100.0 V
        let mut ts = Vec::new();
        let mut v_vals = Vec::new();
        let mut i_vals = Vec::new();
        for step in 0..=1_000 {
            let t_ms = step * 10;
            ts.push(t_ms);
            v_vals.push(vbatt_adc_const);
            // Alternate 0 A and 40 A every 10 ms -> exact mean is 20 A (2.0 kW)
            i_vals.push(if step % 2 == 0 { 0.0 } else { 40.0 });
        }

        let exact_v = SignalSeries::Exact {
            timestamps_ms: ts.clone(),
            values: v_vals,
        };
        let exact_i = SignalSeries::Exact {
            timestamps_ms: ts,
            values: i_vals,
        };

        let downscaled = engine
            .evaluate_channel_with(
                "battery.energy_kwh",
                &TargetGrid::Union,
                Resolution::Overview1Hz,
                |raw_id| match raw_id {
                    "pack_stats.vbatt_adc" => exact_v.clone(),
                    "pack_stats.pack_current" => exact_i.clone(),
                    _ => SignalSeries::empty_for(Resolution::FullRes),
                },
            )
            .expect("evaluate downscaled energy_kwh");

        let SignalSeries::Envelope(buckets) = downscaled else {
            panic!("expected Envelope at Overview1Hz");
        };
        let last_bucket = buckets.last().expect("non-empty buckets");
        // 2.0 kW * 10 s = 20.0 kJ = 0.005555555... kWh
        let expected_total_kwh = 20.0 / 3_600.0;
        assert!((last_bucket.max - expected_total_kwh).abs() < 1e-6);
        // Within a single 1-second bucket, energy only changes by 2.0 kJ / 3,600 = 0.0005555 kWh,
        // never diverging into [0, 2 * expected_total_kwh].
        for b in &buckets {
            assert!(
                (b.max - b.min) <= (2.0 / 3_600.0) + 1e-6,
                "bucket at {}ms had diverging span [{}, {}]",
                b.utc_ms,
                b.min,
                b.max
            );
        }

        // 2. Fallback Envelope inputs (with wide [0 A, 40 A] min/max in every 1s bucket):
        //    must integrate the mean (20 A) and bound each bucket by its step transition,
        //    never summing min (0 A) and max (40 A) cumulatively.
        let mut env_v = Vec::new();
        let mut env_i = Vec::new();
        for sec in 0..=10 {
            let utc_ms = sec * 1_000;
            env_v.push(EnvelopePoint {
                utc_ms,
                min: vbatt_adc_const,
                max: vbatt_adc_const,
                mean: vbatt_adc_const,
            });
            env_i.push(EnvelopePoint {
                utc_ms,
                min: 0.0,
                max: 40.0,
                mean: 20.0,
            });
        }
        let fallback_series = engine
            .evaluate_channel_with(
                "battery.energy_kwh",
                &TargetGrid::Union,
                Resolution::Overview1Hz,
                |raw_id| match raw_id {
                    "pack_stats.vbatt_adc" => SignalSeries::Envelope(env_v.clone()),
                    "pack_stats.pack_current" => SignalSeries::Envelope(env_i.clone()),
                    _ => SignalSeries::empty_for(Resolution::Overview1Hz),
                },
            )
            .expect("evaluate fallback envelope energy_kwh");

        let SignalSeries::Envelope(fb_buckets) = fallback_series else {
            panic!("expected Envelope from fallback inputs");
        };
        let fb_last = fb_buckets.last().expect("non-empty fallback buckets");
        assert!((fb_last.mean - expected_total_kwh).abs() < 1e-6);
        // At t = 10s, min must be the start of the 9s..10s step (9 * 2.0 / 3600 = 0.005 kWh)
        // and max must be the end of the step (10 * 2.0 / 3600 = 0.005556 kWh), NOT [0.0, 0.011111 kWh]!
        assert!((fb_last.min - (18.0 / 3_600.0)).abs() < 1e-6);
        assert!((fb_last.max - expected_total_kwh).abs() < 1e-6);
    }

    #[test]
    fn thermals_derived_signals_evaluate_for_staggered_2hz_inverter_temps() {
        let engine = FormulaEngine::with_builtin_config();

        // Simulate 2 Hz (500 ms period) staggered inverter temperatures as on MCAN (`2026-06-14`):
        // INVA at t = 502, 1002, 1502, 2002 ms
        // INVB at t = 500, 1000, 1500, 2000 ms
        // INVC at t = 504, 1004, 1504, 2004 ms
        // INVD at t = 500, 1000, 1500, 2000 ms
        let inva = SignalSeries::Exact {
            timestamps_ms: vec![502, 1002, 1502, 2002],
            values: vec![48.0, 49.0, 50.0, 51.0],
        };
        let invb = SignalSeries::Exact {
            timestamps_ms: vec![500, 1000, 1500, 2000],
            values: vec![45.0, 46.0, 47.0, 48.0],
        };
        let invc = SignalSeries::Exact {
            timestamps_ms: vec![504, 1004, 1504, 2004],
            values: vec![52.0, 53.0, 54.0, 55.0],
        };
        let invd = SignalSeries::Exact {
            timestamps_ms: vec![500, 1000, 1500, 2000],
            values: vec![49.0, 50.0, 51.0, 52.0],
        };

        for channel_id in [
            "thermals.max_igbt_temp_c",
            "thermals.max_motor_temp_c",
            "thermals.max_inverter_temp_c",
        ] {
            let series = engine
                .evaluate_channel_with(
                    channel_id,
                    &TargetGrid::Union,
                    Resolution::FullRes,
                    |raw_id| {
                        if raw_id.starts_with("INVA_TEMPS.") {
                            inva.clone()
                        } else if raw_id.starts_with("INVB_TEMPS.") {
                            invb.clone()
                        } else if raw_id.starts_with("INVC_TEMPS.") {
                            invc.clone()
                        } else if raw_id.starts_with("INVD_TEMPS.") {
                            invd.clone()
                        } else {
                            panic!("unexpected raw signal: {raw_id}")
                        }
                    },
                )
                .expect("evaluate thermal derived channel");

            let (_, latest_val) = series
                .latest_at_or_before(1_800)
                .expect("must produce finite readout at cursor");
            assert!(
                (latest_val - 54.0).abs() < 1.0,
                "unexpected value for {channel_id}: {latest_val}"
            );
        }
    }

    #[test]
    fn vd_tire_loads_conserve_weight_plus_downforce_and_powertrain_efficiency_evaluates() {
        let engine = FormulaEngine::with_builtin_config();
        let ts = vec![0, 50, 100, 150, 200];
        let const_series = |v: f64| SignalSeries::Exact {
            timestamps_ms: ts.clone(),
            values: vec![v; ts.len()],
        };
        let fetch = |raw_id: &str| match raw_id {
            // PER26 Izze IMU has imu_accel_sign = -1.0, so raw -0.5g X = +0.5g forward accel,
            // raw -0.8g Y = +0.8g leftward accel.
            "IMU_acceleration.X_axis" => const_series(-0.5),
            "IMU_acceleration.Y_axis" => const_series(-0.8),
            "gps_speed_heading.gps_speed" => const_series(20.0),
            "pack_stats.vbatt_adc" => const_series(500.0),
            "pack_stats.pack_current" => const_series(80.0), // 40 kW DC
            "INVA_CRIT.AMK_ActualTorque"
            | "INVB_CRIT.AMK_ActualTorque"
            | "INVC_CRIT.AMK_ActualTorque"
            | "INVD_CRIT.AMK_ActualTorque" => const_series(100.0), // 9.8 Nm each
            "INVA_CRIT.AMK_ActualSpeed"
            | "INVB_CRIT.AMK_ActualSpeed"
            | "INVC_CRIT.AMK_ActualSpeed"
            | "INVD_CRIT.AMK_ActualSpeed" => const_series(8000.0), // ~8.21 kW each -> 32.84 kW total
            "front_shockpots.left" => const_series(188.0 - 10.5), // 10.5 mm compression / 1.05 MR = +10.0 mm bump
            "front_shockpots.right" => const_series(186.0 - 10.5),
            _ => SignalSeries::empty_for(Resolution::FullRes),
        };

        let mut fz = [0.0; 4];
        for (idx, id) in ["vd.fz_fl_n", "vd.fz_fr_n", "vd.fz_rl_n", "vd.fz_rr_n"]
            .into_iter()
            .enumerate()
        {
            let s = engine
                .evaluate_channel_with(id, &TargetGrid::Union, Resolution::FullRes, fetch)
                .unwrap();
            let (_, v) = s.latest_at_or_before(200).unwrap();
            fz[idx] = v;
        }
        let fz_sum: f64 = fz.iter().sum();
        // m*g + 0.5*rho*ClA*v^2 = 280*9.80665 + 0.5*1.225*3.5*400 = 2745.862 + 857.5 = 3603.362 N
        let expected_fz = 280.0 * 9.80665 + 0.5 * 1.225 * 3.5 * 400.0;
        assert!(
            (fz_sum - expected_fz).abs() < 1e-3,
            "Fz sum {fz_sum} != expected {expected_fz}"
        );
        // Under +0.5g forward accel, rear axle gains load relative to front, and under +0.8g left turn, right tires gain load.
        assert!(
            fz[2] + fz[3] > fz[0] + fz[1],
            "rear axle must gain load under forward accel"
        );
        assert!(
            fz[1] > fz[0] && fz[3] > fz[2],
            "outside right tires must gain load on +Ay left turn"
        );

        // Verify shockpot motion ratio & bump sign: 10.5 mm shock compression / 1.05 MR = +10.0 mm wheel bump -> ride height drops 10 mm.
        let (_, heave_f) = engine
            .evaluate_channel_with(
                "vd.front_heave_mm",
                &TargetGrid::Union,
                Resolution::FullRes,
                fetch,
            )
            .unwrap()
            .latest_at_or_before(200)
            .unwrap();
        assert!(
            (heave_f - 10.0).abs() < 1e-6,
            "expected +10.0 mm bump heave, got {heave_f}"
        );
        let (_, rh_f) = engine
            .evaluate_channel_with(
                "vd.front_ride_height_mm",
                &TargetGrid::Union,
                Resolution::FullRes,
                fetch,
            )
            .unwrap()
            .latest_at_or_before(200)
            .unwrap();
        assert!(
            (rh_f - 25.0).abs() < 1e-6,
            "expected 25.0 mm dynamic ride height, got {rh_f}"
        );

        // Verify ideal tractive force uses exact T * GR / R without guessed drivetrain_eff.
        let (_, fx_fl) = engine
            .evaluate_channel_with("vd.fx_fl_n", &TargetGrid::Union, Resolution::FullRes, fetch)
            .unwrap()
            .latest_at_or_before(200)
            .unwrap();
        let expected_fx = 9.8 * 12.51 / 0.2032;
        assert!(
            (fx_fl - expected_fx).abs() < 1e-3,
            "expected {expected_fx} N, got {fx_fl}"
        );

        let eff = engine
            .evaluate_channel_with(
                "powertrain.efficiency_pct",
                &TargetGrid::Union,
                Resolution::FullRes,
                fetch,
            )
            .unwrap();
        let (_, eff_val) = eff.latest_at_or_before(200).unwrap();
        // 4 * 9.8 * (8000 * 2pi/60) / 40000 = ~82.1%
        assert!(
            (eff_val - 82.1).abs() < 0.2,
            "expected ~82.1% efficiency, got {eff_val}"
        );
    }

    #[test]
    fn is_expr_satisfiable_treats_coalesce_as_or_and_params_as_available() {
        let engine = FormulaEngine::with_builtin_config();
        let battery_pwr = &engine.get("battery.power_kw").unwrap().ast;
        // Only PER26 pack_stats signals present (none of PER27 pack_analog / e_meter)
        let per26_only =
            |sig: &str| matches!(sig, "pack_stats.pack_voltage" | "pack_stats.pack_current");
        assert!(engine.is_expr_satisfiable(battery_pwr, &per26_only));

        // Missing current -> not satisfiable
        let voltage_only = |sig: &str| sig == "pack_stats.pack_voltage";
        assert!(!engine.is_expr_satisfiable(battery_pwr, &voltage_only));
    }
}
