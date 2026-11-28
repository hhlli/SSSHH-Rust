mod collector;
mod config;
mod probes;
mod storage;

use std::env;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use collector::{CollectorBaselines, ProbeSample};
use config::{AgentConfig, DEFAULT_CONFIG_PATH};

static SHOULD_STOP: AtomicBool = AtomicBool::new(false);
static SHOULD_RELOAD: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_term(_sig: libc::c_int) {
    SHOULD_STOP.store(true, Ordering::SeqCst);
}

extern "C" fn handle_hup(_sig: libc::c_int) {
    SHOULD_RELOAD.store(true, Ordering::SeqCst);
}

fn install_signal_handlers() {
    unsafe {
        libc::signal(libc::SIGTERM, handle_term as usize);
        libc::signal(libc::SIGINT, handle_term as usize);
        libc::signal(libc::SIGHUP, handle_hup as usize);
    }
}

fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str).unwrap_or("run");

    match cmd {
        "version" | "--version" | "-V" => {
            println!("ssshh-agent {}", env!("CARGO_PKG_VERSION"));
        }
        "dump" => {
            if let Err(err) = cmd_dump(&args[1..]) {
                eprintln!("error: {err}");
                std::process::exit(1);
            }
        }
        "check" => {
            let cfg_path = parse_flag_value(&args[1..], "--config")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG_PATH));
            match AgentConfig::load(&cfg_path) {
                Ok(cfg) => {
                    println!(
                        "ok interval={}s retention={}d docker={} probes={}",
                        cfg.interval_seconds,
                        cfg.retention_days,
                        cfg.include_docker,
                        cfg.probes.len()
                    );
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    std::process::exit(1);
                }
            }
        }
        "run" => {
            let rest = if args.first().map(String::as_str) == Some("run") {
                &args[1..]
            } else {
                &args[..]
            };
            if let Err(err) = cmd_run(rest) {
                eprintln!("error: {err}");
                std::process::exit(1);
            }
        }
        other => {
            eprintln!("unknown subcommand: {other}");
            std::process::exit(2);
        }
    }
}

fn parse_flag_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.windows(2)
        .find(|w| w[0] == flag)
        .map(|w| w[1].as_str())
}

fn has_flag(args: &[String], flag: &str) -> bool {
    args.iter().any(|a| a == flag)
}

fn cmd_dump(args: &[String]) -> Result<(), String> {
    let cfg_path = parse_flag_value(args, "--config")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG_PATH));
    let cfg = AgentConfig::load(&cfg_path)?;

    let since_ts: i64 = parse_flag_value(args, "--since")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let max_points: usize = parse_flag_value(args, "--max-points")
        .and_then(|s| s.parse().ok())
        .unwrap_or(1500);
    let deflate_b64 = parse_flag_value(args, "--format") == Some("deflate-b64")
        || has_flag(args, "--deflate-b64");

    let output = storage::dump_since(&cfg.data_dir, since_ts, max_points, deflate_b64)?;
    println!("{output}");
    Ok(())
}

fn cmd_run(args: &[String]) -> Result<(), String> {
    install_signal_handlers();

    let cfg_path = parse_flag_value(args, "--config")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG_PATH));
    let mut cfg = AgentConfig::load(&cfg_path)?;
    let mut baselines = CollectorBaselines::default();
    let mut last_probe_ts: i64 = 0;
    let mut last_prune_ts: i64 = 0;
    let mut cached_probes: Vec<ProbeSample> = Vec::new();

    // Prime CPU / net / disk deltas on startup before entering the periodic append loop.
    let _ = baselines.sample(unix_now_secs(), cfg.include_docker, Vec::new());
    std::thread::sleep(Duration::from_secs(1));

    while !SHOULD_STOP.load(Ordering::SeqCst) {
        if SHOULD_RELOAD.swap(false, Ordering::SeqCst) {
            if let Ok(reloaded) = AgentConfig::load(&cfg_path) {
                cfg = reloaded;
                last_probe_ts = 0;
                if cfg.probes.is_empty() {
                    cached_probes.clear();
                }
            }
        }

        let now = unix_now_secs();
        if !cfg.probes.is_empty()
            && (last_probe_ts == 0 || now - last_probe_ts >= cfg.probe_interval_seconds as i64)
        {
            cached_probes = probes::run_all_probes(&cfg.probes);
            last_probe_ts = now;
        }

        let record = baselines.sample(now, cfg.include_docker, cached_probes.clone());
        if let Err(err) = storage::append_record(&cfg.data_dir, &record) {
            eprintln!("append error: {err}");
        }

        if last_prune_ts == 0 || now - last_prune_ts >= 3600 {
            storage::prune_expired_days(&cfg.data_dir, now, cfg.retention_days);
            last_prune_ts = now;
        }

        for _ in 0..cfg.interval_seconds {
            if SHOULD_STOP.load(Ordering::SeqCst) || SHOULD_RELOAD.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    Ok(())
}
