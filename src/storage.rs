use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use flate2::write::DeflateEncoder;
use flate2::Compression;
use serde::Serialize;
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use crate::collector::{ContainerHistorySample, MetricRecord, ProbeSample};

#[derive(Debug, Serialize)]
pub struct DumpResponse {
    pub version: &'static str,
    pub latest_ts: i64,
    pub count: usize,
    pub records: Vec<MetricRecord>,
}

pub fn append_record(data_dir: &Path, record: &MetricRecord) -> Result<(), String> {
    fs::create_dir_all(data_dir)
        .map_err(|e| format!("failed to create data dir {}: {e}", data_dir.display()))?;
    let date_key = utc_date_key(record.ts);
    let file_path = data_dir.join(format!("{date_key}.ndjson"));
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&file_path)
        .map_err(|e| format!("failed to open {}: {e}", file_path.display()))?;
    let line = serde_json::to_string(record).map_err(|e| format!("serialize error: {e}"))?;
    writeln!(file, "{line}").map_err(|e| format!("write error: {e}"))?;
    Ok(())
}

pub fn prune_expired_days(data_dir: &Path, now_ts: i64, retention_days: u64) {
    let Ok(entries) = fs::read_dir(data_dir) else {
        return;
    };
    let cutoff_ts = now_ts - (retention_days as i64) * 86_400;
    let cutoff_key = utc_date_key(cutoff_ts);

    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("ndjson") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if stem < cutoff_key.as_str() {
            let _ = fs::remove_file(path);
        }
    }
}

pub fn dump_since(
    data_dir: &Path,
    since_ts: i64,
    max_points: usize,
    deflate_base64: bool,
) -> Result<String, String> {
    let mut records = read_records_since(data_dir, since_ts)?;
    if max_points > 0 && records.len() > max_points {
        records = downsample_records(records, max_points);
    }
    let latest_ts = records.last().map(|r| r.ts).unwrap_or(since_ts);
    let payload = DumpResponse {
        version: env!("CARGO_PKG_VERSION"),
        latest_ts,
        count: records.len(),
        records,
    };
    let json = serde_json::to_string(&payload).map_err(|e| format!("json encode failed: {e}"))?;
    if deflate_base64 {
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::fast());
        encoder
            .write_all(json.as_bytes())
            .map_err(|e| format!("deflate write failed: {e}"))?;
        let compressed = encoder
            .finish()
            .map_err(|e| format!("deflate finish failed: {e}"))?;
        Ok(format!("DEFB64:{}", BASE64.encode(compressed)))
    } else {
        Ok(json)
    }
}

fn read_records_since(data_dir: &Path, since_ts: i64) -> Result<Vec<MetricRecord>, String> {
    if !data_dir.exists() {
        return Ok(Vec::new());
    }
    let min_date_key = if since_ts > 0 {
        Some(utc_date_key(since_ts))
    } else {
        None
    };

    let mut files: Vec<PathBuf> = fs::read_dir(data_dir)
        .map_err(|e| format!("failed to read data dir: {e}"))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("ndjson"))
        .filter(|p| {
            if let (Some(min_key), Some(stem)) =
                (min_date_key.as_deref(), p.file_stem().and_then(|s| s.to_str()))
            {
                stem >= min_key
            } else {
                true
            }
        })
        .collect();
    files.sort();

    let mut records = Vec::new();
    for path in files {
        let Ok(file) = fs::File::open(&path) else {
            continue;
        };
        for line in BufReader::new(file).lines().map_while(Result::ok) {
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(rec) = serde_json::from_str::<MetricRecord>(&line) {
                if rec.ts > since_ts {
                    records.push(rec);
                }
            }
        }
    }
    records.sort_by_key(|r| r.ts);
    Ok(records)
}

fn downsample_records(records: Vec<MetricRecord>, max_points: usize) -> Vec<MetricRecord> {
    let Some(first_ts) = records.first().map(|r| r.ts) else {
        return records;
    };
    let Some(last_ts) = records.last().map(|r| r.ts) else {
        return records;
    };
    let span = (last_ts - first_ts).max(1);
    let bucket_secs = ((span as f64) / (max_points as f64)).ceil().max(1.0) as i64;

    let mut buckets: BTreeMap<i64, Vec<MetricRecord>> = BTreeMap::new();
    for rec in records {
        let bucket_idx = (rec.ts - first_ts) / bucket_secs;
        buckets.entry(bucket_idx).or_default().push(rec);
    }

    buckets
        .into_values()
        .filter_map(|group| merge_bucket(&group))
        .collect()
}

fn merge_bucket(group: &[MetricRecord]) -> Option<MetricRecord> {
    let last = group.last()?.clone();
    let n = group.len() as f64;
    if n <= 1.0 {
        return Some(last);
    }

    let avg = |f: fn(&MetricRecord) -> f64| -> f64 { group.iter().map(f).sum::<f64>() / n };
    let avg_opt = |f: fn(&MetricRecord) -> Option<f64>| -> Option<f64> {
        let vals: Vec<f64> = group.iter().filter_map(f).collect();
        if vals.is_empty() {
            None
        } else {
            Some(vals.iter().sum::<f64>() / vals.len() as f64)
        }
    };

    let containers: Vec<ContainerHistorySample> = last.containers;
    let probes: Vec<ProbeSample> = group
        .iter()
        .rev()
        .find(|r| !r.probes.is_empty())
        .map(|r| r.probes.clone())
        .unwrap_or_default();

    Some(MetricRecord {
        ts: last.ts,
        cpu_pct: avg(|r| r.cpu_pct),
        load_1m: avg(|r| r.load_1m),
        load_5m: avg(|r| r.load_5m),
        load_15m: avg(|r| r.load_15m),
        mem_used_mb: avg(|r| r.mem_used_mb),
        mem_total_mb: last.mem_total_mb,
        mem_pct: avg(|r| r.mem_pct),
        swap_pct: avg_opt(|r| r.swap_pct),
        disk_pct: avg(|r| r.disk_pct),
        disk_used_gb: last.disk_used_gb,
        disk_total_gb: last.disk_total_gb,
        disk_read_kbps: avg(|r| r.disk_read_kbps),
        disk_write_kbps: avg(|r| r.disk_write_kbps),
        net_rx_kbps: avg(|r| r.net_rx_kbps),
        net_tx_kbps: avg(|r| r.net_tx_kbps),
        temp_c: avg_opt(|r| r.temp_c),
        docker_cpu_pct: avg_opt(|r| r.docker_cpu_pct),
        docker_mem_mb: avg_opt(|r| r.docker_mem_mb),
        docker_mem_pct: avg_opt(|r| r.docker_mem_pct),
        docker_rx_kbps: avg_opt(|r| r.docker_rx_kbps),
        docker_tx_kbps: avg_opt(|r| r.docker_tx_kbps),
        containers,
        probes,
    })
}

/// Converts a Unix epoch timestamp (seconds) into a `YYYY-MM-DD` UTC calendar string
/// using Howard Hinnant's civil-from-days algorithm (zero external time crate).
fn utc_date_key(unix_secs: i64) -> String {
    let days = unix_secs.div_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02}")
}
