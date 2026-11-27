use crate::{
    log_parse::correlate,
    storage::{self, ImportError, ImportSummary, RawSample, SignalColumnAccumulator},
};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

/// How timestamps in the selected time column should be interpreted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CsvTimeUnit {
    /// Auto-detect: ISO-8601/RFC3339 -> UTC ms; `>= 1e11` -> epoch ms; `>= 1e9` -> epoch s; otherwise relative seconds.
    #[default]
    Auto,
    /// Relative or epoch seconds (multiplied by `1000.0`, then shifted by `offset_ms`).
    Seconds,
    /// Relative or epoch milliseconds (shifted by `offset_ms`).
    Milliseconds,
}

/// Configuration for importing an external CSV (e.g., IR brake pyrometer, tire probe,
/// phone IMU, dyno sweep, or OptimumLap/MATLAB simulation run) into a Parquet partition store.
#[derive(Debug, Clone)]
pub struct CsvImportConfig {
    pub csv_path: PathBuf,
    pub store_dir: PathBuf,
    /// Optional explicit Track Day ID (e.g. `"2026-09-06"`). If `None`, derived from the first timestamp.
    pub track_day_id: Option<String>,
    /// Signal namespace prefix (e.g. `"ext_thermo"` -> `ext_thermo.brake_rotor_fl`).
    pub prefix: String,
    /// Optional time column header name. If `None`, auto-detects `utc_ms`/`time_ms`/`time_s`/`time`/`t` or column 0.
    pub time_col: Option<String>,
    pub time_unit: CsvTimeUnit,
    /// Additive offset in milliseconds applied to every parsed timestamp (for event-based time sync).
    pub offset_ms: i64,
}

/// Parse a CSV header token like `"brake_rotor_fl [C]"` or `"speed (m/s)"` into `(sanitized_name, unit)`.
pub fn parse_header_name_and_unit(raw: &str) -> (String, String) {
    let trimmed = raw.trim().trim_matches('"').trim();
    let (name_part, unit_part) = if let Some(open) = trimmed.rfind('[')
        && trimmed.ends_with(']')
        && open > 0
    {
        (
            trimmed[..open].trim(),
            trimmed[open + 1..trimmed.len() - 1].trim(),
        )
    } else if let Some(open) = trimmed.rfind('(')
        && trimmed.ends_with(')')
        && open > 0
    {
        (
            trimmed[..open].trim(),
            trimmed[open + 1..trimmed.len() - 1].trim(),
        )
    } else {
        (trimmed, "")
    };

    let mut clean = String::with_capacity(name_part.len());
    let mut prev_underscore = false;
    for ch in name_part.chars() {
        if ch.is_ascii_alphanumeric() {
            clean.push(ch);
            prev_underscore = false;
        } else if !prev_underscore && !clean.is_empty() {
            clean.push('_');
            prev_underscore = true;
        }
    }
    let clean = clean.trim_end_matches('_').to_owned();
    (clean, unit_part.to_owned())
}

fn split_csv_line(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                if in_quotes && chars.peek() == Some(&'"') {
                    current.push('"');
                    chars.next();
                } else {
                    in_quotes = !in_quotes;
                }
            }
            ',' if !in_quotes => {
                fields.push(current.trim().to_owned());
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    fields.push(current.trim().to_owned());
    fields
}

fn parse_timestamp_ms(raw: &str, unit: CsvTimeUnit, offset_ms: i64) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if unit == CsvTimeUnit::Auto
        && let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s)
    {
        return Some(dt.timestamp_millis().saturating_add(offset_ms));
    }
    let val: f64 = s.parse().ok()?;
    if !val.is_finite() {
        return None;
    }
    let base_ms = match unit {
        CsvTimeUnit::Milliseconds => val.round() as i64,
        CsvTimeUnit::Seconds => (val * 1000.0).round() as i64,
        CsvTimeUnit::Auto => {
            if val.abs() >= 1.0e11 {
                val.round() as i64
            } else if val.abs() >= 1.0e9 {
                (val * 1000.0).round() as i64
            } else {
                (val * 1000.0).round() as i64
            }
        }
    };
    Some(base_ms.saturating_add(offset_ms))
}

fn detect_time_col_index(headers: &[String], requested: Option<&str>) -> Option<usize> {
    if let Some(req) = requested {
        let req_trim = req.trim();
        if let Some(idx) = headers
            .iter()
            .position(|h| h.trim().eq_ignore_ascii_case(req_trim))
        {
            return Some(idx);
        }
        let (req_clean, _) = parse_header_name_and_unit(req_trim);
        if let Some(idx) = headers
            .iter()
            .position(|h| parse_header_name_and_unit(h).0.eq_ignore_ascii_case(&req_clean))
        {
            return Some(idx);
        }
        return None;
    }

    const CANDIDATES: [&str; 8] = [
        "utc_ms",
        "timestamp_ms",
        "time_ms",
        "timestamp",
        "time_s",
        "time",
        "elapsed_s",
        "t",
    ];
    for cand in CANDIDATES {
        if let Some(idx) = headers
            .iter()
            .position(|h| parse_header_name_and_unit(h).0.eq_ignore_ascii_case(cand))
        {
            return Some(idx);
        }
    }
    (!headers.is_empty()).then_some(0)
}

/// Import a generic external CSV file into `<store_dir>/partitions/` as a standard
/// multi-resolution Parquet partition pyramid and register it in the store's SQLite `Registry`.
pub fn import_external_csv_to_store(config: &CsvImportConfig) -> Result<ImportSummary, ImportError> {
    let raw_text = fs::read_to_string(&config.csv_path)?;
    let mut lines = raw_text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'));

    let header_line = lines.next().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "CSV file is empty or has no header")
    })?;
    let headers = split_csv_line(header_line);
    let time_idx = detect_time_col_index(&headers, config.time_col.as_deref()).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "Time column {:?} not found in CSV headers {:?}",
                config.time_col, headers
            ),
        )
    })?;

    let (clean_prefix, _) = parse_header_name_and_unit(&config.prefix);
    let prefix = if clean_prefix.is_empty() {
        "external".to_owned()
    } else {
        clean_prefix
    };

    let mut col_meta: Vec<Option<(String, String)>> = Vec::with_capacity(headers.len());
    let mut columns: BTreeMap<storage::SignalId, SignalColumnAccumulator> = BTreeMap::new();
    for (idx, hdr) in headers.iter().enumerate() {
        if idx == time_idx {
            col_meta.push(None);
            continue;
        }
        let (name, unit) = parse_header_name_and_unit(hdr);
        if name.is_empty() {
            col_meta.push(None);
            continue;
        }
        let sig_id = format!("{prefix}.{name}");
        columns.insert(
            sig_id.clone(),
            SignalColumnAccumulator {
                unit: unit.clone(),
                is_discrete: false,
                is_fault_flag: false,
                fault_severity: None,
                bus_name: "CSV".to_owned(),
                bus_id: 255,
                can_id: 0,
                transmitter: prefix.clone(),
                nominal_period_ms: None,
                description: format!(
                    "Imported from {}",
                    config
                        .csv_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("external.csv")
                ),
                samples: Vec::new(),
            },
        );
        col_meta.push(Some((sig_id, unit)));
    }

    let mut first_utc_ms: Option<i64> = None;
    for line in lines {
        let fields = split_csv_line(line);
        let Some(time_raw) = fields.get(time_idx) else {
            continue;
        };
        let Some(utc_ms) = parse_timestamp_ms(time_raw, config.time_unit, config.offset_ms) else {
            continue;
        };
        let base_t = *first_utc_ms.get_or_insert(utc_ms);
        let ticks_ms = utc_ms.saturating_sub(base_t).clamp(0, i64::from(u32::MAX)) as u32;

        for (idx, meta) in col_meta.iter().enumerate() {
            let Some((sig_id, _)) = meta else {
                continue;
            };
            let Some(val_str) = fields.get(idx) else {
                continue;
            };
            let Ok(val) = val_str.trim().parse::<f64>() else {
                continue;
            };
            if !val.is_finite() {
                continue;
            }
            if let Some(acc) = columns.get_mut(sig_id) {
                acc.samples.push(RawSample {
                    utc_ms,
                    ticks_ms,
                    physical: val,
                    raw_int: val.round() as i64,
                    enum_label: None,
                });
            }
        }
    }

    let Some(t0) = first_utc_ms else {
        return Err(ImportError::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            "No valid numeric rows found in CSV file",
        )));
    };

    let track_day_id = config
        .track_day_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            chrono::DateTime::from_timestamp_millis(t0)
                .map(|dt| dt.format("%Y-%m-%d").to_string())
                .unwrap_or_else(|| "1970-01-01".to_owned())
        });

    let clock_mapping = correlate::ClockMapping {
        slope: 1.0,
        intercept_ms: t0 as f64,
        confidence: correlate::ClockConfidence::ManualOffset,
    };

    let source_hash = compute_csv_tag(&config.csv_path);
    storage::write_column_accumulators_to_store(
        &config.store_dir,
        &track_day_id,
        &clock_mapping,
        &[],
        &source_hash,
        columns,
        &[],
    )
}

fn compute_csv_tag(path: &Path) -> String {
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("external_csv");
    format!("csv_import:{fname}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{router::Resolution, storage::NativeRouterExt as _};

    #[test]
    fn header_parser_extracts_sanitized_name_and_unit() {
        assert_eq!(
            parse_header_name_and_unit("Brake Rotor FL [C]"),
            ("Brake_Rotor_FL".to_owned(), "C".to_owned())
        );
        assert_eq!(
            parse_header_name_and_unit("sim_speed (m/s)"),
            ("sim_speed".to_owned(), "m/s".to_owned())
        );
    }

    #[test]
    fn imports_external_thermocouple_csv_and_queries_back_through_router() {
        let tmp = std::env::temp_dir().join(format!(
            "daq_csv_import_test_{}",
            uuid::Uuid::new_v4()
        ));
        let store_dir = tmp.join("store");
        fs::create_dir_all(&store_dir).expect("create temp store");
        let csv_path = tmp.join("brake_thermo.csv");
        let base_ms: i64 = 1_788_646_162_000;
        let csv_content = "\
time_s,brake_rotor_fl [C],tire_temp_fl [C]\n\
0.0,120.5,48.0\n\
0.1,135.0,49.2\n\
0.2,162.5,51.0\n\
0.3,188.0,52.4\n";
        fs::write(&csv_path, csv_content).expect("write csv");

        let cfg = CsvImportConfig {
            csv_path,
            store_dir: store_dir.clone(),
            track_day_id: Some("2026-09-06".to_owned()),
            prefix: "ext_thermo".to_owned(),
            time_col: Some("time_s".to_owned()),
            time_unit: CsvTimeUnit::Seconds,
            offset_ms: base_ms,
        };
        let summary = import_external_csv_to_store(&cfg).expect("import csv");
        assert_eq!(summary.partitions_written, 1);

        let router = crate::router::VirtualTimelineRouter::open_store(
            &store_dir,
            crate::time::Time::from_unix_millis(base_ms + 500),
            10.0,
        )
        .expect("open store router");
        let series = router
            .query_signal_blocking(
                "ext_thermo.brake_rotor_fl",
                base_ms..=(base_ms + 500),
                Resolution::FullRes,
            )
            .expect("query full res");
        match series {
            crate::router::SignalSeries::Exact { values, .. } => {
                assert_eq!(values.len(), 4);
                assert!((values[0] - 120.5).abs() < 1e-6);
                assert!((values[3] - 188.0).abs() < 1e-6);
            }
            other => panic!("expected Exact series for FullRes query, got {other:?}"),
        }

        let _ = fs::remove_dir_all(&tmp);
    }
}
