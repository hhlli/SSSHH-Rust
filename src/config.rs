use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub const DEFAULT_CONFIG_PATH: &str = "/etc/ssshh-agent/config.toml";
pub const DEFAULT_DATA_DIR: &str = "/var/lib/ssshh-agent/data";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ProbeKind {
    Icmp,
    Tcp,
    Http,
    Dns,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeTargetConfig {
    pub id: String,
    pub name: String,
    pub kind: ProbeKind,
    /// Hostname/IP for ICMP/TCP, full URL for HTTP, or domain to resolve for DNS.
    pub target: String,
    #[serde(default)]
    pub port: Option<u16>,
    /// Optional DNS resolver IP (e.g. "8.8.8.8" or "223.5.5.5"); defaults to system /etc/resolv.conf.
    #[serde(default)]
    pub dns_server: Option<String>,
    /// Optional domain to query for DNS probes; falls back to `target`.
    #[serde(default)]
    pub query_name: Option<String>,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentConfig {
    #[serde(default = "default_interval_seconds")]
    pub interval_seconds: u64,
    #[serde(default = "default_retention_days")]
    pub retention_days: u64,
    #[serde(default = "default_data_dir")]
    pub data_dir: PathBuf,
    #[serde(default = "default_true")]
    pub include_docker: bool,
    #[serde(default = "default_probe_interval_seconds")]
    pub probe_interval_seconds: u64,
    #[serde(default)]
    pub probes: Vec<ProbeTargetConfig>,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            interval_seconds: default_interval_seconds(),
            retention_days: default_retention_days(),
            data_dir: default_data_dir(),
            include_docker: true,
            probe_interval_seconds: default_probe_interval_seconds(),
            probes: Vec::new(),
        }
    }
}

impl AgentConfig {
    pub fn load(path: &Path) -> Result<Self, String> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("failed to read config {}: {e}", path.display()))?;
        let mut cfg: AgentConfig = toml::from_str(&raw)
            .map_err(|e| format!("failed to parse config {}: {e}", path.display()))?;
        cfg.interval_seconds = cfg.interval_seconds.clamp(5, 300);
        cfg.retention_days = cfg.retention_days.clamp(1, 30);
        cfg.probe_interval_seconds = cfg.probe_interval_seconds.clamp(10, 600);
        for p in &mut cfg.probes {
            p.timeout_ms = p.timeout_ms.clamp(300, 10_000);
        }
        Ok(cfg)
    }
}

fn default_interval_seconds() -> u64 {
    10
}

fn default_retention_days() -> u64 {
    15
}

fn default_data_dir() -> PathBuf {
    PathBuf::from(DEFAULT_DATA_DIR)
}

fn default_true() -> bool {
    true
}

fn default_probe_interval_seconds() -> u64 {
    30
}

fn default_timeout_ms() -> u64 {
    2000
}
