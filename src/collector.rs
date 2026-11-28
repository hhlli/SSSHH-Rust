use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use crate::config::ProbeKind;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContainerHistorySample {
    pub id: String,
    pub name: String,
    pub cpu_pct: f64,
    pub mem_mb: f64,
    pub net_rx_bytes: u64,
    pub net_tx_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeSample {
    pub id: String,
    pub name: String,
    pub kind: ProbeKind,
    pub target: String,
    pub latency_ms: Option<f64>,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetricRecord {
    /// Unix timestamp in seconds.
    pub ts: i64,
    pub cpu_pct: f64,
    pub load_1m: f64,
    pub load_5m: f64,
    pub load_15m: f64,
    pub mem_used_mb: f64,
    pub mem_total_mb: f64,
    pub mem_pct: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub swap_pct: Option<f64>,
    pub disk_pct: f64,
    pub disk_used_gb: f64,
    pub disk_total_gb: f64,
    pub disk_read_kbps: f64,
    pub disk_write_kbps: f64,
    pub net_rx_kbps: f64,
    pub net_tx_kbps: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temp_c: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub docker_cpu_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub docker_mem_mb: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub docker_mem_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub docker_rx_kbps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub docker_tx_kbps: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub containers: Vec<ContainerHistorySample>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub probes: Vec<ProbeSample>,
}

#[derive(Default)]
pub struct CollectorBaselines {
    prev_cpu: Option<(u64, u64)>,
    prev_net: Option<(u64, u64, Instant)>,
    prev_disk: Option<(u64, u64, Instant)>,
    prev_docker_net: Option<(u64, u64, Instant)>,
    prev_docker_cpu: HashMap<String, (u64, u64)>,
    root_disk_name: Option<String>,
}

impl CollectorBaselines {
    pub fn sample(
        &mut self,
        ts: i64,
        include_docker: bool,
        probes: Vec<ProbeSample>,
    ) -> MetricRecord {
        let now = Instant::now();
        let cpu_pct = self.read_cpu_percent();
        let (load_1m, load_5m, load_15m) = read_loadavg();
        let (mem_used_mb, mem_total_mb, mem_pct, swap_pct) = read_meminfo();
        let (disk_used_gb, disk_total_gb, disk_pct) = read_root_disk_usage();
        let (disk_read_kbps, disk_write_kbps) = self.read_root_disk_io(now);
        let (net_rx_kbps, net_tx_kbps) = self.read_network_rate(now);
        let temp_c = read_max_temperature();

        let (docker_cpu_pct, docker_mem_mb, docker_mem_pct, docker_rx_kbps, docker_tx_kbps, containers) =
            if include_docker {
                self.read_docker_via_socket(now)
            } else {
                (None, None, None, None, None, Vec::new())
            };

        MetricRecord {
            ts,
            cpu_pct,
            load_1m,
            load_5m,
            load_15m,
            mem_used_mb,
            mem_total_mb,
            mem_pct,
            swap_pct,
            disk_pct,
            disk_used_gb,
            disk_total_gb,
            disk_read_kbps,
            disk_write_kbps,
            net_rx_kbps,
            net_tx_kbps,
            temp_c,
            docker_cpu_pct,
            docker_mem_mb,
            docker_mem_pct,
            docker_rx_kbps,
            docker_tx_kbps,
            containers,
            probes,
        }
    }

    fn read_cpu_percent(&mut self) -> f64 {
        let Ok(raw) = fs::read_to_string("/proc/stat") else {
            return 0.0;
        };
        let Some(line) = raw.lines().next() else {
            return 0.0;
        };
        let vals: Vec<u64> = line
            .split_whitespace()
            .skip(1)
            .filter_map(|s| s.parse::<u64>().ok())
            .collect();
        if vals.len() < 4 {
            return 0.0;
        }
        let idle = vals[3].saturating_add(*vals.get(4).unwrap_or(&0));
        let total: u64 = vals.iter().sum();

        let pct = if let Some((prev_total, prev_idle)) = self.prev_cpu {
            let dt = total.saturating_sub(prev_total);
            let di = idle.saturating_sub(prev_idle);
            if dt > 0 {
                ((dt.saturating_sub(di)) as f64 / dt as f64) * 100.0
            } else {
                0.0
            }
        } else {
            0.0
        };
        self.prev_cpu = Some((total, idle));
        pct.clamp(0.0, 100.0)
    }

    fn read_network_rate(&mut self, now: Instant) -> (f64, f64) {
        let Ok(raw) = fs::read_to_string("/proc/net/dev") else {
            return (0.0, 0.0);
        };
        let mut rx_total: u64 = 0;
        let mut tx_total: u64 = 0;
        for line in raw.lines().skip(2) {
            let Some((iface, rest)) = line.split_once(':') else {
                continue;
            };
            if iface.trim() == "lo" {
                continue;
            }
            let cols: Vec<u64> = rest
                .split_whitespace()
                .filter_map(|s| s.parse::<u64>().ok())
                .collect();
            if cols.len() >= 10 {
                rx_total = rx_total.saturating_add(cols[0]);
                tx_total = tx_total.saturating_add(cols[8]);
            }
        }

        let (rx_kbps, tx_kbps) = if let Some((prx, ptx, ptime)) = self.prev_net {
            let dt = now.duration_since(ptime).as_secs_f64().max(0.5);
            let rx = if rx_total >= prx {
                ((rx_total - prx) as f64 / dt) / 1024.0
            } else {
                0.0
            };
            let tx = if tx_total >= ptx {
                ((tx_total - ptx) as f64 / dt) / 1024.0
            } else {
                0.0
            };
            (rx, tx)
        } else {
            (0.0, 0.0)
        };
        self.prev_net = Some((rx_total, tx_total, now));
        (rx_kbps, tx_kbps)
    }

    fn read_root_disk_io(&mut self, now: Instant) -> (f64, f64) {
        if self.root_disk_name.is_none() {
            self.root_disk_name = detect_root_block_device();
        }
        let Some(ref target_dev) = self.root_disk_name else {
            return (0.0, 0.0);
        };
        let Ok(raw) = fs::read_to_string("/proc/diskstats") else {
            return (0.0, 0.0);
        };
        let mut sectors_read: u64 = 0;
        let mut sectors_written: u64 = 0;
        let mut found = false;

        for line in raw.lines() {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() >= 10 && cols[2] == target_dev {
                sectors_read = cols[5].parse().unwrap_or(0);
                sectors_written = cols[9].parse().unwrap_or(0);
                found = true;
                break;
            }
        }
        if !found {
            return (0.0, 0.0);
        }

        let (read_kbps, write_kbps) = if let Some((pr, pw, ptime)) = self.prev_disk {
            let dt = now.duration_since(ptime).as_secs_f64().max(0.5);
            let rk = if sectors_read >= pr {
                (((sectors_read - pr) * 512) as f64 / dt) / 1024.0
            } else {
                0.0
            };
            let wk = if sectors_written >= pw {
                (((sectors_written - pw) * 512) as f64 / dt) / 1024.0
            } else {
                0.0
            };
            (rk, wk)
        } else {
            (0.0, 0.0)
        };
        self.prev_disk = Some((sectors_read, sectors_written, now));
        (read_kbps, write_kbps)
    }

    fn read_docker_via_socket(
        &mut self,
        now: Instant,
    ) -> (
        Option<f64>,
        Option<f64>,
        Option<f64>,
        Option<f64>,
        Option<f64>,
        Vec<ContainerHistorySample>,
    ) {
        let Ok(list_json) = docker_unix_get("/containers/json") else {
            return (None, None, None, None, None, Vec::new());
        };
        let Ok(containers_val) = serde_json::from_str::<serde_json::Value>(&list_json) else {
            return (None, None, None, None, None, Vec::new());
        };
        let Some(arr) = containers_val.as_array() else {
            return (None, None, None, None, None, Vec::new());
        };

        let mut total_cpu = 0.0;
        let mut total_mem_mb = 0.0;
        let mut max_mem_limit_mb = 0.0_f64;
        let mut total_rx_bytes: u64 = 0;
        let mut total_tx_bytes: u64 = 0;
        let mut samples = Vec::new();

        for item in arr.iter().take(30) {
            let Some(full_id) = item.get("Id").and_then(|v| v.as_str()) else {
                continue;
            };
            let short_id = &full_id[..full_id.len().min(12)];
            let name = item
                .get("Names")
                .and_then(|v| v.as_array())
                .and_then(|a| a.first())
                .and_then(|v| v.as_str())
                .map(|s| s.trim_start_matches('/'))
                .unwrap_or(short_id)
                .to_string();

            let path = format!("/containers/{full_id}/stats?stream=false&one-shot=true");
            let Ok(stats_raw) = docker_unix_get(&path) else {
                continue;
            };
            let Ok(stats) = serde_json::from_str::<serde_json::Value>(&stats_raw) else {
                continue;
            };

            let cpu_pct = compute_docker_cpu_percent(short_id, &stats, &mut self.prev_docker_cpu);
            let (mem_mb, mem_limit_mb) = compute_docker_memory_mb(&stats);
            let (rx_bytes, tx_bytes) = compute_docker_net_bytes(&stats);

            total_cpu += cpu_pct;
            total_mem_mb += mem_mb;
            max_mem_limit_mb = max_mem_limit_mb.max(mem_limit_mb);
            total_rx_bytes = total_rx_bytes.saturating_add(rx_bytes);
            total_tx_bytes = total_tx_bytes.saturating_add(tx_bytes);

            samples.push(ContainerHistorySample {
                id: short_id.to_string(),
                name,
                cpu_pct,
                mem_mb,
                net_rx_bytes: rx_bytes,
                net_tx_bytes: tx_bytes,
            });
        }

        let (rx_kbps, tx_kbps) = if let Some((prx, ptx, ptime)) = self.prev_docker_net {
            let dt = now.duration_since(ptime).as_secs_f64().max(0.5);
            let rx = if total_rx_bytes >= prx {
                ((total_rx_bytes - prx) as f64 / dt) / 1024.0
            } else {
                0.0
            };
            let tx = if total_tx_bytes >= ptx {
                ((total_tx_bytes - ptx) as f64 / dt) / 1024.0
            } else {
                0.0
            };
            (rx, tx)
        } else {
            (0.0, 0.0)
        };
        self.prev_docker_net = Some((total_rx_bytes, total_tx_bytes, now));

        let mem_pct = if max_mem_limit_mb > 0.0 {
            Some(((total_mem_mb / max_mem_limit_mb) * 100.0).clamp(0.0, 100.0))
        } else {
            None
        };

        (
            Some(total_cpu),
            Some(total_mem_mb),
            mem_pct,
            Some(rx_kbps),
            Some(tx_kbps),
            samples,
        )
    }
}

fn read_loadavg() -> (f64, f64, f64) {
    let Ok(raw) = fs::read_to_string("/proc/loadavg") else {
        return (0.0, 0.0, 0.0);
    };
    let mut parts = raw.split_whitespace();
    let l1 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
    let l5 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
    let l15 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
    (l1, l5, l15)
}

fn read_meminfo() -> (f64, f64, f64, Option<f64>) {
    let Ok(raw) = fs::read_to_string("/proc/meminfo") else {
        return (0.0, 0.0, 0.0, None);
    };
    let mut map: HashMap<&str, u64> = HashMap::new();
    for line in raw.lines() {
        let Some((k, rest)) = line.split_once(':') else {
            continue;
        };
        if let Some(kb) = rest.split_whitespace().next().and_then(|v| v.parse::<u64>().ok()) {
            map.insert(k.trim(), kb);
        }
    }

    let total_kb = *map.get("MemTotal").unwrap_or(&0);
    let avail_kb = if let Some(&a) = map.get("MemAvailable") {
        a
    } else {
        map.get("MemFree").unwrap_or(&0)
            + map.get("Buffers").unwrap_or(&0)
            + map.get("Cached").unwrap_or(&0)
            + map.get("SReclaimable").unwrap_or(&0)
    };
    let used_kb = total_kb.saturating_sub(avail_kb);
    let total_mb = total_kb as f64 / 1024.0;
    let used_mb = used_kb as f64 / 1024.0;
    let mem_pct = if total_kb > 0 {
        (used_kb as f64 / total_kb as f64) * 100.0
    } else {
        0.0
    };

    let swap_total = *map.get("SwapTotal").unwrap_or(&0);
    let swap_free = *map.get("SwapFree").unwrap_or(&0);
    let swap_pct = if swap_total > 0 {
        Some((swap_total.saturating_sub(swap_free) as f64 / swap_total as f64) * 100.0)
    } else {
        None
    };

    (used_mb, total_mb, mem_pct.clamp(0.0, 100.0), swap_pct)
}

fn read_root_disk_usage() -> (f64, f64, f64) {
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let path = b"/\0";
    let rc = unsafe { libc::statvfs(path.as_ptr() as *const libc::c_char, &mut stat) };
    if rc != 0 || stat.f_blocks == 0 {
        return (0.0, 0.0, 0.0);
    }
    let frsize = if stat.f_frsize > 0 {
        stat.f_frsize as f64
    } else {
        stat.f_bsize as f64
    };
    let total_bytes = (stat.f_blocks as f64) * frsize;
    let avail_bytes = (stat.f_bavail as f64) * frsize;
    let free_bytes = (stat.f_bfree as f64) * frsize;
    let used_bytes = (total_bytes - free_bytes).max(0.0);
    let non_root_total = used_bytes + avail_bytes;
    let pct = if non_root_total > 0.0 {
        (used_bytes / non_root_total) * 100.0
    } else {
        0.0
    };
    let gib = 1024.0 * 1024.0 * 1024.0;
    (used_bytes / gib, total_bytes / gib, pct.clamp(0.0, 100.0))
}

fn detect_root_block_device() -> Option<String> {
    let mounts = fs::read_to_string("/proc/mounts").ok()?;
    for line in mounts.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() >= 2 && cols[1] == "/" && cols[0].starts_with("/dev/") {
            let resolved = fs::canonicalize(cols[0]).unwrap_or_else(|_| cols[0].into());
            return resolved
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.to_string());
        }
    }
    None
}

fn read_max_temperature() -> Option<f64> {
    let mut max_temp: Option<f64> = None;
    let Ok(entries) = fs::read_dir("/sys/class/thermal") else {
        return None;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("thermal_zone") {
            continue;
        }
        let temp_path = entry.path().join("temp");
        let Ok(raw) = fs::read_to_string(temp_path) else {
            continue;
        };
        let Ok(val) = raw.trim().parse::<f64>() else {
            continue;
        };
        let celsius = if val > 200.0 { val / 1000.0 } else { val };
        if (0.0..150.0).contains(&celsius) {
            max_temp = Some(max_temp.map_or(celsius, |m| m.max(celsius)));
        }
    }
    max_temp
}

fn docker_unix_get(path: &str) -> Result<String, String> {
    let mut stream = UnixStream::connect("/var/run/docker.sock")
        .map_err(|e| format!("docker.sock connect failed: {e}"))?;
    let timeout = Some(Duration::from_secs(3));
    let _ = stream.set_read_timeout(timeout);
    let _ = stream.set_write_timeout(timeout);

    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nAccept: application/json\r\n\r\n"
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("docker.sock write failed: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut header = String::new();
    let mut is_chunked = false;
    loop {
        header.clear();
        let n = reader
            .read_line(&mut header)
            .map_err(|e| format!("docker.sock read header failed: {e}"))?;
        if n == 0 || header == "\r\n" || header == "\n" {
            break;
        }
        if header.to_ascii_lowercase().contains("transfer-encoding: chunked") {
            is_chunked = true;
        }
    }

    if is_chunked {
        let mut out = Vec::new();
        loop {
            let mut size_line = String::new();
            if reader.read_line(&mut size_line).unwrap_or(0) == 0 {
                break;
            }
            let hex = size_line.trim().split(';').next().unwrap_or("0");
            let chunk_len = usize::from_str_radix(hex, 16).unwrap_or(0);
            if chunk_len == 0 {
                break;
            }
            let mut buf = vec![0u8; chunk_len];
            reader
                .read_exact(&mut buf)
                .map_err(|e| format!("docker.sock chunk read failed: {e}"))?;
            out.extend_from_slice(&buf);
            let mut crlf = [0u8; 2];
            let _ = reader.read_exact(&mut crlf);
        }
        String::from_utf8(out).map_err(|e| format!("utf8 decode failed: {e}"))
    } else {
        let mut out = String::new();
        reader
            .read_to_string(&mut out)
            .map_err(|e| format!("docker.sock body read failed: {e}"))?;
        Ok(out)
    }
}

fn compute_docker_cpu_percent(
    container_id: &str,
    stats: &serde_json::Value,
    prev_map: &mut HashMap<String, (u64, u64)>,
) -> f64 {
    let cpu = stats.get("cpu_stats");
    let precpu = stats.get("precpu_stats");
    let total = cpu
        .and_then(|c| c.get("cpu_usage"))
        .and_then(|u| u.get("total_usage"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let sys = cpu
        .and_then(|c| c.get("system_cpu_usage"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let api_prev_total = precpu
        .and_then(|c| c.get("cpu_usage"))
        .and_then(|u| u.get("total_usage"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let api_prev_sys = precpu
        .and_then(|c| c.get("system_cpu_usage"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);

    let (prev_total, prev_sys) = if api_prev_total > 0 && api_prev_sys > 0 {
        (api_prev_total, api_prev_sys)
    } else if let Some(&(pt, ps)) = prev_map.get(container_id) {
        (pt, ps)
    } else {
        prev_map.insert(container_id.to_string(), (total, sys));
        return 0.0;
    };
    prev_map.insert(container_id.to_string(), (total, sys));

    let online_cpus = cpu
        .and_then(|c| c.get("online_cpus"))
        .and_then(|v| v.as_f64())
        .or_else(|| {
            cpu.and_then(|c| c.get("cpu_usage"))
                .and_then(|u| u.get("percpu_usage"))
                .and_then(|a| a.as_array())
                .map(|a| a.len() as f64)
        })
        .unwrap_or(1.0)
        .max(1.0);

    if total > prev_total && sys > prev_sys {
        let cpu_delta = (total - prev_total) as f64;
        let sys_delta = (sys - prev_sys) as f64;
        ((cpu_delta / sys_delta) * online_cpus * 100.0).max(0.0)
    } else {
        0.0
    }
}

fn compute_docker_memory_mb(stats: &serde_json::Value) -> (f64, f64) {
    let mem = stats.get("memory_stats");
    let usage = mem.and_then(|m| m.get("usage")).and_then(|v| v.as_f64()).unwrap_or(0.0);
    let cache = mem
        .and_then(|m| m.get("stats"))
        .and_then(|s| s.get("inactive_file").or_else(|| s.get("cache")))
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let limit = mem.and_then(|m| m.get("limit")).and_then(|v| v.as_f64()).unwrap_or(0.0);
    let used = (usage - cache).max(0.0);
    let mib = 1024.0 * 1024.0;
    (used / mib, limit / mib)
}

fn compute_docker_net_bytes(stats: &serde_json::Value) -> (u64, u64) {
    let Some(nets) = stats.get("networks").and_then(|n| n.as_object()) else {
        return (0, 0);
    };
    let mut rx: u64 = 0;
    let mut tx: u64 = 0;
    for iface in nets.values() {
        rx = rx.saturating_add(iface.get("rx_bytes").and_then(|v| v.as_u64()).unwrap_or(0));
        tx = tx.saturating_add(iface.get("tx_bytes").and_then(|v| v.as_u64()).unwrap_or(0));
    }
    (rx, tx)
}
