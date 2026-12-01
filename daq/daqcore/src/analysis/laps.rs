use crate::{
    analysis::{
        align::{resample_continuous_linear, series_to_timestamp_values},
        distance::{DEFAULT_SPEED_INTEGRATION_GAP_MS, integrate_velocity_samples},
    },
    router::SignalSeries,
    storage::Annotation,
};
use std::ops::RangeInclusive;

const EARTH_RADIUS_M: f64 = 6_371_008.8;
const MAX_GPS_CROSSING_GAP_MS: i64 = 2_500;

/// Geographic Start/Finish timing gate line segment `(lat1, lon1) -> (lat2, lon2)`.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StartFinishGate {
    pub lat1: f64,
    pub lon1: f64,
    pub lat2: f64,
    pub lon2: f64,
    /// Optional unit forward crossing direction in local `(east, north)` meters.
    /// When `Some`, crossings must travel in the same direction (`dot > 0`).
    #[serde(default)]
    pub forward_en: Option<[f64; 2]>,
}

impl StartFinishGate {
    /// Construct a gate centered at `(lat, lon)` perpendicular to travel heading `(east, north)`
    /// with total width `2 * half_width_m`.
    pub fn from_center_and_heading(
        lat: f64,
        lon: f64,
        heading_east: f64,
        heading_north: f64,
        half_width_m: f64,
    ) -> Option<Self> {
        let norm = heading_east.hypot(heading_north);
        if !norm.is_finite() || norm < 1e-6 || !half_width_m.is_finite() || half_width_m <= 0.0 {
            return None;
        }
        let fe = heading_east / norm;
        let fn_ = heading_north / norm;
        // Perpendicular left/right vector: (-fn_, fe)
        let pe = -fn_ * half_width_m;
        let pn = fe * half_width_m;
        let (lat1, lon1) = offset_lat_lon(lat, lon, -pe, -pn);
        let (lat2, lon2) = offset_lat_lon(lat, lon, pe, pn);
        Some(Self {
            lat1,
            lon1,
            lat2,
            lon2,
            forward_en: Some([fe, fn_]),
        })
    }

    pub fn center(&self) -> (f64, f64) {
        (0.5 * (self.lat1 + self.lat2), 0.5 * (self.lon1 + self.lon2))
    }
}

/// Configuration for automatic GPS lap detection.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LapDetectionConfig {
    /// Minimum valid lap duration in milliseconds (default: `10_000 ms`).
    pub min_lap_duration_ms: i64,
    /// Minimum valid lap distance in meters (default: `50.0 m`).
    pub min_lap_distance_m: f64,
    /// Half-width of an auto-inferred Start/Finish gate in meters (default: `15.0 m`).
    pub auto_gate_half_width_m: f64,
}

impl Default for LapDetectionConfig {
    fn default() -> Self {
        Self {
            min_lap_duration_ms: 10_000,
            min_lap_distance_m: 50.0,
            auto_gate_half_width_m: 15.0,
        }
    }
}

/// A single detected lap bounded by Start/Finish gate crossings.
#[derive(Debug, Clone, PartialEq)]
pub struct DetectedLap {
    pub lap_number: usize,
    pub start_utc_ms: i64,
    pub end_utc_ms: i64,
    pub duration_s: f64,
    pub distance_m: f64,
}

impl DetectedLap {
    pub fn to_annotation(&self, track_day_id: &str, updated_at_ms: i64) -> Annotation {
        Annotation {
            id: format!("auto_lap_{}_{}", self.start_utc_ms, self.end_utc_ms),
            track_day_id: track_day_id.to_owned(),
            name: format!("Lap {} ({:.2}s)", self.lap_number, self.duration_s),
            category: "lap".to_owned(),
            color: "#38bdf8".to_owned(),
            start_utc_ms: self.start_utc_ms,
            end_utc_ms: Some(self.end_utc_ms),
            author: "daqcore".to_owned(),
            source: "auto".to_owned(),
            notes: format!(
                "Auto-detected GPS lap ({:.2} s, {:.0} m)",
                self.duration_s, self.distance_m
            ),
            updated_at_ms,
            deleted: false,
        }
    }
}

fn project_to_local_en(lat: f64, lon: f64, ref_lat: f64, ref_lon: f64) -> (f64, f64) {
    let cos_lat = ref_lat.to_radians().cos().max(1e-6);
    let east = (lon - ref_lon).to_radians() * EARTH_RADIUS_M * cos_lat;
    let north = (lat - ref_lat).to_radians() * EARTH_RADIUS_M;
    (east, north)
}

fn offset_lat_lon(ref_lat: f64, ref_lon: f64, east_m: f64, north_m: f64) -> (f64, f64) {
    let cos_lat = ref_lat.to_radians().cos().max(1e-6);
    let dlat = (north_m / EARTH_RADIUS_M).to_degrees();
    let dlon = (east_m / (EARTH_RADIUS_M * cos_lat)).to_degrees();
    (ref_lat + dlat, ref_lon + dlon)
}

fn segment_intersection_u(
    p0: (f64, f64),
    p1: (f64, f64),
    g0: (f64, f64),
    g1: (f64, f64),
) -> Option<f64> {
    let rx = p1.0 - p0.0;
    let ry = p1.1 - p0.1;
    let sx = g1.0 - g0.0;
    let sy = g1.1 - g0.1;
    let denom = rx * sy - ry * sx;
    if denom.abs() < 1e-9 {
        return None;
    }
    let qpx = g0.0 - p0.0;
    let qpy = g0.1 - p0.1;
    let u = (qpx * sy - qpy * sx) / denom;
    let v = (qpx * ry - qpy * rx) / denom;
    if (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v) {
        Some(u)
    } else {
        None
    }
}

/// Automatically infer a perpendicular Start/Finish gate from a GPS trajectory `(utc_ms, lat, lon)`.
///
/// Selects the first well-moving segment (speed `>= 4.0 m/s` after the initial 10% warm-up)
/// and constructs a perpendicular timing line of width `2 * half_width_m`.
pub fn infer_start_finish_gate(
    gps_points: &[(i64, f64, f64)],
    half_width_m: f64,
) -> Option<StartFinishGate> {
    if gps_points.len() < 4 {
        return None;
    }
    let start_idx = (gps_points.len() / 10).min(gps_points.len().saturating_sub(3));
    let mut best_candidate: Option<(f64, f64, f64, f64, f64)> = None;

    for i in start_idx..(gps_points.len() - 1) {
        let (t0, lat0, lon0) = gps_points[i];
        let (t1, lat1, lon1) = gps_points[i + 1];
        let dt_ms = t1.saturating_sub(t0);
        if dt_ms <= 0 || dt_ms > MAX_GPS_CROSSING_GAP_MS {
            continue;
        }
        let (de, dn) = project_to_local_en(lat1, lon1, lat0, lon0);
        let dist = de.hypot(dn);
        let speed = dist / (dt_ms as f64 / 1000.0);
        if (4.0..=65.0).contains(&speed) {
            return StartFinishGate::from_center_and_heading(lat0, lon0, de, dn, half_width_m);
        }
        if speed <= 65.0
            && dist > 0.25
            && best_candidate.is_none_or(|(_, _, _, _, best_spd)| speed > best_spd)
        {
            best_candidate = Some((lat0, lon0, de, dn, speed));
        }
    }

    best_candidate.and_then(|(lat0, lon0, de, dn, _)| {
        StartFinishGate::from_center_and_heading(lat0, lon0, de, dn, half_width_m)
    })
}

/// Detect closed-loop laps from `(utc_ms, lat, lon)` samples crossing `gate`.
pub fn detect_laps_from_gps(
    gps_points: &[(i64, f64, f64)],
    gate: StartFinishGate,
    config: LapDetectionConfig,
) -> Vec<DetectedLap> {
    if gps_points.len() < 3 {
        return Vec::new();
    }
    let (ref_lat, ref_lon) = gate.center();
    let g0 = project_to_local_en(gate.lat1, gate.lon1, ref_lat, ref_lon);
    let g1 = project_to_local_en(gate.lat2, gate.lon2, ref_lat, ref_lon);

    // Precompute cumulative GPS path distance so each lap has an accurate distance even without speed.
    let mut cum_dist = Vec::with_capacity(gps_points.len());
    let mut local_pts: Vec<(f64, f64)> = Vec::with_capacity(gps_points.len());
    let mut acc_dist = 0.0;
    for (idx, &(t, lat, lon)) in gps_points.iter().enumerate() {
        let p = project_to_local_en(lat, lon, ref_lat, ref_lon);
        if idx > 0 {
            let dt = t.saturating_sub(gps_points[idx - 1].0);
            let prev = local_pts[idx - 1];
            let step = (p.0 - prev.0).hypot(p.1 - prev.1);
            if dt > 0 && dt <= MAX_GPS_CROSSING_GAP_MS && step <= 60.0 {
                acc_dist += step;
            }
        }
        local_pts.push(p);
        cum_dist.push(acc_dist);
    }

    let mut crossings: Vec<(i64, f64)> = Vec::new();
    for i in 1..gps_points.len() {
        let t0 = gps_points[i - 1].0;
        let t1 = gps_points[i].0;
        let dt_ms = t1.saturating_sub(t0);
        if dt_ms <= 0 || dt_ms > MAX_GPS_CROSSING_GAP_MS {
            continue;
        }
        let p0 = local_pts[i - 1];
        let p1 = local_pts[i];
        let step_dist = (p1.0 - p0.0).hypot(p1.1 - p0.1);
        if !(1e-4..=60.0).contains(&step_dist) {
            continue;
        }
        if let Some([fe, fn_]) = gate.forward_en {
            let dot = (p1.0 - p0.0) * fe + (p1.1 - p0.1) * fn_;
            if dot <= 0.0 {
                continue;
            }
        }
        if let Some(u) = segment_intersection_u(p0, p1, g0, g1) {
            let t_cross = t0.saturating_add((u * dt_ms as f64).round() as i64);
            let d_cross = cum_dist[i - 1] + u * (cum_dist[i] - cum_dist[i - 1]);
            // Debounce double-triggers within 2 seconds of an accepted crossing
            if crossings
                .last()
                .is_none_or(|&(prev_t, _)| t_cross.saturating_sub(prev_t) > 2_000)
            {
                crossings.push((t_cross, d_cross));
            }
        }
    }

    let mut laps = Vec::new();
    let mut last_valid_crossing: Option<(i64, f64)> = crossings.first().copied();
    for &(t_end, d_end) in crossings.iter().skip(1) {
        let Some((t_start, d_start)) = last_valid_crossing else {
            last_valid_crossing = Some((t_end, d_end));
            continue;
        };
        let dur_ms = t_end.saturating_sub(t_start);
        let lap_dist = (d_end - d_start).max(0.0);
        if dur_ms >= config.min_lap_duration_ms && lap_dist >= config.min_lap_distance_m {
            laps.push(DetectedLap {
                lap_number: laps.len() + 1,
                start_utc_ms: t_start,
                end_utc_ms: t_end,
                duration_s: dur_ms as f64 / 1000.0,
                distance_m: lap_dist,
            });
            last_valid_crossing = Some((t_end, d_end));
        }
    }

    laps
}

/// Distance-indexed comparison deltas between a comparison lap and a reference lap.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LapDeltaSeries {
    pub distances_m: Vec<f64>,
    /// `t_cmp_rel(d) - t_ref_rel(d)` in seconds (`< 0` = faster than ref, `> 0` = slower).
    pub time_delta_s: Vec<f64>,
    /// `v_cmp(d) - v_ref(d)` in m/s (`> 0` = faster at distance `d`).
    pub vel_delta_mps: Vec<f64>,
    /// `E_cmp_rel(d) - E_ref_rel(d)` in Wh (`< 0` = less energy used than ref).
    pub energy_delta_wh: Vec<f64>,
}

fn integrate_cumulative_wh(timestamps_ms: &[i64], power_kw: &[f64], max_gap_ms: i64) -> Vec<f64> {
    let n = timestamps_ms.len().min(power_kw.len());
    if n == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(n);
    let mut acc_wh = 0.0;
    out.push(0.0);
    for i in 1..n {
        let dt_ms = timestamps_ms[i].saturating_sub(timestamps_ms[i - 1]);
        let p0 = power_kw[i - 1];
        let p1 = power_kw[i];
        if dt_ms > 0 && dt_ms <= max_gap_ms && p0.is_finite() && p1.is_finite() {
            // kW * s / 3.6 == Wh
            let dt_s = dt_ms as f64 / 1000.0;
            acc_wh += 0.5 * (p0 + p1) * dt_s / 3.6;
        }
        out.push(acc_wh);
    }
    out
}

fn sample_at_distance(distances_m: &[f64], values: &[f64], target_d: f64) -> f64 {
    let n = distances_m.len().min(values.len());
    if n == 0 {
        return f64::NAN;
    }
    if target_d <= distances_m[0] {
        return values[0];
    }
    if target_d >= distances_m[n - 1] {
        return values[n - 1];
    }
    let idx = distances_m.partition_point(|&d| d < target_d).min(n - 1);
    if idx == 0 {
        return values[0];
    }
    let d0 = distances_m[idx - 1];
    let d1 = distances_m[idx];
    let span = d1 - d0;
    if span <= 1e-9 {
        return values[idx];
    }
    let alpha = ((target_d - d0) / span).clamp(0.0, 1.0);
    values[idx - 1] + alpha * (values[idx] - values[idx - 1])
}

/// Compute distance-aligned Time Delta (`Δt`), Velocity Delta (`Δv`), and EV Energy Delta (`ΔE`)
/// between a reference run (`ref_range`) and a comparison run (`cmp_range`).
#[allow(clippy::too_many_arguments)]
pub fn compute_lap_delta(
    ref_speed: &SignalSeries,
    ref_power_kw: Option<&SignalSeries>,
    ref_range: RangeInclusive<i64>,
    cmp_speed: &SignalSeries,
    cmp_power_kw: Option<&SignalSeries>,
    cmp_range: RangeInclusive<i64>,
    step_m: f64,
) -> LapDeltaSeries {
    let (ref_ts, ref_v) = series_to_timestamp_values(&ref_speed.slice_range(ref_range.clone()));
    let (cmp_ts, cmp_v) = series_to_timestamp_values(&cmp_speed.slice_range(cmp_range.clone()));
    if ref_ts.len() < 2 || cmp_ts.len() < 2 {
        return LapDeltaSeries::default();
    }

    let ref_dist = integrate_velocity_samples(&ref_ts, &ref_v, DEFAULT_SPEED_INTEGRATION_GAP_MS);
    let cmp_dist = integrate_velocity_samples(&cmp_ts, &cmp_v, DEFAULT_SPEED_INTEGRATION_GAP_MS);
    let max_d = ref_dist
        .last()
        .copied()
        .unwrap_or(0.0)
        .min(cmp_dist.last().copied().unwrap_or(0.0));
    if !max_d.is_finite() || max_d <= 0.5 {
        return LapDeltaSeries::default();
    }

    let ref_t0 = ref_ts[0];
    let cmp_t0 = cmp_ts[0];
    let ref_t_rel: Vec<f64> = ref_ts
        .iter()
        .map(|&t| (t - ref_t0) as f64 / 1000.0)
        .collect();
    let cmp_t_rel: Vec<f64> = cmp_ts
        .iter()
        .map(|&t| (t - cmp_t0) as f64 / 1000.0)
        .collect();

    let ref_wh: Option<Vec<f64>> = ref_power_kw.map(|ps| {
        let (pts, pvals) = series_to_timestamp_values(&ps.slice_range(ref_range));
        let aligned =
            resample_continuous_linear(&pts, &pvals, &ref_ts, DEFAULT_SPEED_INTEGRATION_GAP_MS);
        integrate_cumulative_wh(&ref_ts, &aligned, DEFAULT_SPEED_INTEGRATION_GAP_MS)
    });
    let cmp_wh: Option<Vec<f64>> = cmp_power_kw.map(|ps| {
        let (pts, pvals) = series_to_timestamp_values(&ps.slice_range(cmp_range));
        let aligned =
            resample_continuous_linear(&pts, &pvals, &cmp_ts, DEFAULT_SPEED_INTEGRATION_GAP_MS);
        integrate_cumulative_wh(&cmp_ts, &aligned, DEFAULT_SPEED_INTEGRATION_GAP_MS)
    });

    let ds = step_m.clamp(0.5, 50.0);
    let count = ((max_d / ds).floor() as usize).min(20_000);
    let mut out = LapDeltaSeries {
        distances_m: Vec::with_capacity(count + 2),
        time_delta_s: Vec::with_capacity(count + 2),
        vel_delta_mps: Vec::with_capacity(count + 2),
        energy_delta_wh: Vec::with_capacity(count + 2),
    };

    for step in 0..=count {
        let d = (step as f64 * ds).min(max_d);
        let t_ref = sample_at_distance(&ref_dist, &ref_t_rel, d);
        let t_cmp = sample_at_distance(&cmp_dist, &cmp_t_rel, d);
        let v_ref = sample_at_distance(&ref_dist, &ref_v, d);
        let v_cmp = sample_at_distance(&cmp_dist, &cmp_v, d);
        let e_delta = match (&ref_wh, &cmp_wh) {
            (Some(er), Some(ec)) => {
                sample_at_distance(&cmp_dist, ec, d) - sample_at_distance(&ref_dist, er, d)
            }
            _ => f64::NAN,
        };
        out.distances_m.push(d);
        out.time_delta_s.push(t_cmp - t_ref);
        out.vel_delta_mps.push(v_cmp - v_ref);
        out.energy_delta_wh.push(e_delta);
    }

    out
}

/// Summary engineering KPIs for a single lap or driving stint.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunMetrics {
    pub duration_s: f64,
    pub distance_m: f64,
    pub avg_speed_mps: f64,
    pub max_speed_mps: f64,
    pub net_energy_wh: f64,
    pub discharge_energy_wh: f64,
    pub regen_energy_wh: f64,
    pub regen_recovery_pct: f64,
    pub avg_power_kw: f64,
    pub rms_power_kw: f64,
    pub est_endurance_laps: Option<f64>,
    pub max_lat_g: f64,
    pub max_accel_g: f64,
    pub max_brake_g: f64,
    pub full_throttle_pct: f64,
    pub braking_pct: f64,
    pub coasting_pct: f64,
    pub overlap_pct: f64,
    pub peak_pack_temp_c: Option<f64>,
    pub peak_igbt_temp_c: Option<f64>,
    pub peak_motor_temp_c: Option<f64>,
    pub fault_count: usize,
}

/// Pre-queried signals for [`compute_run_metrics`].
#[derive(Default)]
pub struct RunMetricInputs<'a> {
    pub speed_mps: Option<&'a SignalSeries>,
    pub power_kw: Option<&'a SignalSeries>,
    pub ax_g: Option<&'a SignalSeries>,
    pub ay_g: Option<&'a SignalSeries>,
    pub throttle_pct: Option<&'a SignalSeries>,
    pub brake_pct: Option<&'a SignalSeries>,
    pub regen_pct: Option<&'a SignalSeries>,
    pub pack_temp_c: Option<&'a SignalSeries>,
    pub igbt_temp_c: Option<&'a SignalSeries>,
    pub motor_temp_c: Option<&'a SignalSeries>,
    pub fault_count: usize,
    pub pack_usable_kwh: f64,
}

fn series_max_finite(series: Option<&SignalSeries>, range: RangeInclusive<i64>) -> Option<f64> {
    let s = series?.slice_range(range);
    let (_, vals) = series_to_timestamp_values(&s);
    let mut best = f64::NEG_INFINITY;
    for v in vals {
        if v.is_finite() {
            best = best.max(v);
        }
    }
    best.is_finite().then_some(best)
}

/// Compute comprehensive lap/stint metrics across `range`.
pub fn compute_run_metrics(range: RangeInclusive<i64>, inputs: &RunMetricInputs<'_>) -> RunMetrics {
    let start_ms = *range.start();
    let end_ms = *range.end();
    let duration_s = (end_ms.saturating_sub(start_ms) as f64 / 1000.0).max(0.0);
    let mut m = RunMetrics {
        duration_s,
        fault_count: inputs.fault_count,
        ..Default::default()
    };

    if let Some(speed) = inputs.speed_mps {
        let (ts, vals) = series_to_timestamp_values(&speed.slice_range(range.clone()));
        let dist = integrate_velocity_samples(&ts, &vals, DEFAULT_SPEED_INTEGRATION_GAP_MS);
        m.distance_m = dist.last().copied().unwrap_or(0.0);
        let mut sum = 0.0;
        let mut cnt = 0usize;
        let mut vmax = 0.0_f64;
        for v in vals {
            if v.is_finite() {
                sum += v.max(0.0);
                cnt += 1;
                vmax = vmax.max(v);
            }
        }
        m.max_speed_mps = vmax;
        m.avg_speed_mps = if duration_s > 0.0 && m.distance_m > 0.0 {
            m.distance_m / duration_s
        } else if cnt > 0 {
            sum / cnt as f64
        } else {
            0.0
        };
    }

    if let Some(power) = inputs.power_kw {
        let (ts, vals) = series_to_timestamp_values(&power.slice_range(range.clone()));
        let mut net_wh = 0.0;
        let mut dis_wh = 0.0;
        let mut reg_wh = 0.0;
        let mut sum_sq_dt = 0.0;
        let mut total_dt = 0.0;
        for i in 1..ts.len().min(vals.len()) {
            let dt_ms = ts[i].saturating_sub(ts[i - 1]);
            let p0 = vals[i - 1];
            let p1 = vals[i];
            if dt_ms > 0
                && dt_ms <= DEFAULT_SPEED_INTEGRATION_GAP_MS
                && p0.is_finite()
                && p1.is_finite()
            {
                let dt_s = dt_ms as f64 / 1000.0;
                let p_mid = 0.5 * (p0 + p1);
                net_wh += p_mid * dt_s / 3.6;
                if p_mid >= 0.0 {
                    dis_wh += p_mid * dt_s / 3.6;
                } else {
                    reg_wh += (-p_mid) * dt_s / 3.6;
                }
                sum_sq_dt += p_mid * p_mid * dt_s;
                total_dt += dt_s;
            }
        }
        m.net_energy_wh = net_wh;
        m.discharge_energy_wh = dis_wh;
        m.regen_energy_wh = reg_wh;
        m.regen_recovery_pct = if dis_wh > 1e-6 {
            100.0 * reg_wh / dis_wh
        } else {
            0.0
        };
        if total_dt > 0.0 {
            m.avg_power_kw = (net_wh * 3.6) / total_dt;
            m.rms_power_kw = (sum_sq_dt / total_dt).sqrt();
        }
        if net_wh > 1.0 && inputs.pack_usable_kwh.is_finite() && inputs.pack_usable_kwh > 0.0 {
            m.est_endurance_laps = Some((inputs.pack_usable_kwh * 1000.0) / net_wh);
        }
    }

    if let Some(ax) = inputs.ax_g {
        let (_, vals) = series_to_timestamp_values(&ax.slice_range(range.clone()));
        for v in vals {
            if v.is_finite() {
                if v > 0.0 {
                    m.max_accel_g = m.max_accel_g.max(v);
                } else {
                    m.max_brake_g = m.max_brake_g.max(-v);
                }
            }
        }
    }

    if let Some(ay) = inputs.ay_g {
        let (_, vals) = series_to_timestamp_values(&ay.slice_range(range.clone()));
        for v in vals {
            if v.is_finite() {
                m.max_lat_g = m.max_lat_g.max(v.abs());
            }
        }
    }

    if let Some(throt) = inputs.throttle_pct {
        let (ts, t_vals) = series_to_timestamp_values(&throt.slice_range(range.clone()));
        if !ts.is_empty() {
            let b_vals = inputs.brake_pct.map(|b| {
                let (bts, bv) = series_to_timestamp_values(&b.slice_range(range.clone()));
                resample_continuous_linear(&bts, &bv, &ts, DEFAULT_SPEED_INTEGRATION_GAP_MS)
            });
            let r_vals = inputs.regen_pct.map(|r| {
                let (rts, rv) = series_to_timestamp_values(&r.slice_range(range.clone()));
                resample_continuous_linear(&rts, &rv, &ts, DEFAULT_SPEED_INTEGRATION_GAP_MS)
            });
            let mut n_valid = 0usize;
            let mut n_full = 0usize;
            let mut n_brake = 0usize;
            let mut n_coast = 0usize;
            let mut n_overlap = 0usize;
            for (i, &t) in t_vals.iter().enumerate().take(ts.len()) {
                if !t.is_finite() {
                    continue;
                }
                let b = b_vals
                    .as_ref()
                    .and_then(|v| v.get(i).copied())
                    .filter(|v| v.is_finite())
                    .unwrap_or(0.0);
                let r = r_vals
                    .as_ref()
                    .and_then(|v| v.get(i).copied())
                    .filter(|v| v.is_finite())
                    .unwrap_or(0.0);
                n_valid += 1;
                if t >= 90.0 {
                    n_full += 1;
                }
                if b >= 5.0 || r >= 5.0 {
                    n_brake += 1;
                }
                if t < 3.0 && b < 3.0 && r < 3.0 {
                    n_coast += 1;
                }
                if t > 5.0 && b > 5.0 {
                    n_overlap += 1;
                }
            }
            if n_valid > 0 {
                let denom = n_valid as f64;
                m.full_throttle_pct = 100.0 * n_full as f64 / denom;
                m.braking_pct = 100.0 * n_brake as f64 / denom;
                m.coasting_pct = 100.0 * n_coast as f64 / denom;
                m.overlap_pct = 100.0 * n_overlap as f64 / denom;
            }
        }
    }

    m.peak_pack_temp_c = series_max_finite(inputs.pack_temp_c, range.clone());
    m.peak_igbt_temp_c = series_max_finite(inputs.igbt_temp_c, range.clone());
    m.peak_motor_temp_c = series_max_finite(inputs.motor_temp_c, range);
    m
}

/// Mean and sample standard deviation for repeated-run statistical summaries.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MeanStd {
    pub mean: f64,
    pub std_dev: f64,
}

impl MeanStd {
    pub fn from_slice(values: &[f64]) -> Self {
        let finite: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
        let n = finite.len();
        if n == 0 {
            return Self::default();
        }
        let mean = finite.iter().sum::<f64>() / n as f64;
        if n < 2 {
            return Self { mean, std_dev: 0.0 };
        }
        let var = finite.iter().map(|v| (v - mean) * (v - mean)).sum::<f64>() / (n - 1) as f64;
        Self {
            mean,
            std_dev: var.max(0.0).sqrt(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_laps_on_synthetic_circular_track_and_computes_deltas() {
        // Synthetic circular track of radius 30 m (circumference ~188.5 m) around (40.43, -86.92).
        // Lap 1 takes 20.0s (constant 9.425 m/s), Lap 2 takes 18.0s (constant 10.472 m/s).
        let center_lat = 40.43;
        let center_lon = -86.92;
        let radius_m = 30.0;

        let mut gps_pts = Vec::new();
        let mut t_ms = 0i64;
        // 3 full laps: 20s, 18s, 20s at 20 Hz (50 ms)
        for lap_dur_s in [20.0_f64, 18.0_f64, 20.0_f64] {
            let steps = (lap_dur_s * 20.0) as usize;
            for k in 0..steps {
                let theta = std::f64::consts::TAU * (k as f64 / steps as f64);
                let east = radius_m * theta.cos();
                let north = radius_m * theta.sin();
                let (lat, lon) = offset_lat_lon(center_lat, center_lon, east, north);
                gps_pts.push((t_ms, lat, lon));
                t_ms += 50;
            }
        }
        // Final point closing lap 3
        let (lat_end, lon_end) = offset_lat_lon(center_lat, center_lon, radius_m, 0.0);
        gps_pts.push((t_ms, lat_end, lon_end));

        let gate = infer_start_finish_gate(&gps_pts, 15.0).expect("infer gate");
        let laps = detect_laps_from_gps(&gps_pts, gate, LapDetectionConfig::default());
        assert_eq!(
            laps.len(),
            2,
            "expected 2 complete laps after first gate crossing, got {laps:?}"
        );
        assert!((laps[0].duration_s - 18.0).abs() < 0.6 || (laps[0].duration_s - 20.0).abs() < 0.6);
        assert!((laps[0].distance_m - std::f64::consts::TAU * radius_m).abs() < 5.0);

        // Delta calculation: Ref = 10 m/s @ 20 kW for 10s (100 m); Cmp = 12.5 m/s @ 25 kW for 8s (100 m)
        let ref_spd = SignalSeries::Exact {
            timestamps_ms: (0..=100).map(|i| i * 100).collect(),
            values: vec![10.0; 101],
        };
        let ref_pwr = SignalSeries::Exact {
            timestamps_ms: (0..=100).map(|i| i * 100).collect(),
            values: vec![20.0; 101],
        };
        let cmp_spd = SignalSeries::Exact {
            timestamps_ms: (0..=80).map(|i| 20_000 + i * 100).collect(),
            values: vec![12.5; 81],
        };
        let cmp_pwr = SignalSeries::Exact {
            timestamps_ms: (0..=80).map(|i| 20_000 + i * 100).collect(),
            values: vec![25.0; 81],
        };

        let delta = compute_lap_delta(
            &ref_spd,
            Some(&ref_pwr),
            0..=10_000,
            &cmp_spd,
            Some(&cmp_pwr),
            20_000..=28_000,
            5.0,
        );
        assert!(!delta.distances_m.is_empty());
        // At 100 m: cmp took 8s vs ref 10s -> time_delta = -2.0s (2s faster)
        assert!((delta.time_delta_s.last().unwrap() + 2.0).abs() < 0.05);
        // Velocity delta = +2.5 m/s everywhere
        assert!((delta.vel_delta_mps[5] - 2.5).abs() < 0.05);
        // Energy: ref = 20 kW * 10s / 3.6 = 55.56 Wh; cmp = 25 kW * 8s / 3.6 = 55.56 Wh -> delta ~0 Wh
        assert!(delta.energy_delta_wh.last().unwrap().abs() < 0.1);
    }

    #[test]
    fn computes_run_metrics_for_ev_lap_with_regen() {
        // 10s lap: 6s @ +30 kW discharge, 4s @ -15 kW regen
        let ts: Vec<i64> = (0..=100).map(|i| i * 100).collect();
        let pwr: Vec<f64> = ts
            .iter()
            .map(|&t| if t < 6_000 { 30.0 } else { -15.0 })
            .collect();
        let spd = vec![15.0; ts.len()];
        let s_spd = SignalSeries::Exact {
            timestamps_ms: ts.clone(),
            values: spd,
        };
        let s_pwr = SignalSeries::Exact {
            timestamps_ms: ts,
            values: pwr,
        };
        let metrics = compute_run_metrics(
            0..=10_000,
            &RunMetricInputs {
                speed_mps: Some(&s_spd),
                power_kw: Some(&s_pwr),
                pack_usable_kwh: 6.5,
                ..Default::default()
            },
        );
        assert!((metrics.distance_m - 150.0).abs() < 1e-6);
        // Discharge: 30 kW * 6s / 3.6 = 50 Wh; Regen: 15 kW * 4s / 3.6 = 16.67 Wh -> Net = 33.33 Wh
        assert!((metrics.discharge_energy_wh - 50.0).abs() < 1.0);
        assert!((metrics.regen_energy_wh - 16.67).abs() < 1.0);
        assert!((metrics.net_energy_wh - 33.33).abs() < 1.0);
        assert!(metrics.rms_power_kw > 24.0 && metrics.rms_power_kw < 26.0);
        assert!(metrics.est_endurance_laps.unwrap() > 190.0);
    }
}
