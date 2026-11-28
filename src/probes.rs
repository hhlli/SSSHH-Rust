use socket2::{Domain, Protocol, Socket, Type};
use std::fs;
use std::mem::MaybeUninit;
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::process::Command;
use std::time::{Duration, Instant};

use crate::collector::ProbeSample;
use crate::config::{ProbeKind, ProbeTargetConfig};

pub fn run_all_probes(targets: &[ProbeTargetConfig]) -> Vec<ProbeSample> {
    if targets.is_empty() {
        return Vec::new();
    }
    let mut handles = Vec::with_capacity(targets.len());
    for cfg in targets.iter().cloned() {
        handles.push(std::thread::spawn(move || run_single_probe(&cfg)));
    }
    handles
        .into_iter()
        .filter_map(|h| h.join().ok())
        .collect()
}

fn run_single_probe(cfg: &ProbeTargetConfig) -> ProbeSample {
    let timeout = Duration::from_millis(cfg.timeout_ms);
    let (latency_ms, ok, status_code) = match cfg.kind {
        ProbeKind::Tcp => {
            let port = cfg.port.unwrap_or(443);
            match probe_tcp(&cfg.target, port, timeout) {
                Some(ms) => (Some(ms), true, None),
                None => (None, false, None),
            }
        }
        ProbeKind::Http => probe_http(&cfg.target, timeout),
        ProbeKind::Dns => {
            let server = cfg
                .dns_server
                .clone()
                .unwrap_or_else(default_dns_server);
            let qname = cfg.query_name.as_deref().unwrap_or(&cfg.target);
            match probe_dns(&server, qname, timeout) {
                Some(ms) => (Some(ms), true, None),
                None => (None, false, None),
            }
        }
        ProbeKind::Icmp => match probe_icmp(&cfg.target, timeout) {
            Some(ms) => (Some(ms), true, None),
            None => (None, false, None),
        },
    };

    ProbeSample {
        id: cfg.id.clone(),
        name: cfg.name.clone(),
        kind: cfg.kind.clone(),
        target: cfg.target.clone(),
        latency_ms,
        ok,
        status_code,
    }
}

fn probe_tcp(host: &str, port: u16, timeout: Duration) -> Option<f64> {
    let addr = format!("{host}:{port}").to_socket_addrs().ok()?.next()?;
    let start = Instant::now();
    TcpStream::connect_timeout(&addr, timeout).ok()?;
    Some(start.elapsed().as_secs_f64() * 1000.0)
}

fn probe_http(url: &str, timeout: Duration) -> (Option<f64>, bool, Option<u16>) {
    let normalized = if url.starts_with("http://") || url.starts_with("https://") {
        url.to_string()
    } else {
        format!("https://{url}")
    };
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(timeout)
        .timeout_read(timeout)
        .timeout(timeout)
        .redirects(2)
        .build();

    let start = Instant::now();
    match agent.head(&normalized).call() {
        Ok(resp) => (
            Some(start.elapsed().as_secs_f64() * 1000.0),
            true,
            Some(resp.status()),
        ),
        Err(ureq::Error::Status(405, _)) => {
            let retry_start = Instant::now();
            match agent.get(&normalized).call() {
                Ok(resp) => (
                    Some(retry_start.elapsed().as_secs_f64() * 1000.0),
                    true,
                    Some(resp.status()),
                ),
                Err(ureq::Error::Status(code, _)) => (
                    Some(retry_start.elapsed().as_secs_f64() * 1000.0),
                    code < 500,
                    Some(code),
                ),
                Err(_) => (None, false, None),
            }
        }
        Err(ureq::Error::Status(code, _)) => (
            Some(start.elapsed().as_secs_f64() * 1000.0),
            code < 500,
            Some(code),
        ),
        Err(_) => (None, false, None),
    }
}

fn default_dns_server() -> String {
    if let Ok(raw) = fs::read_to_string("/etc/resolv.conf") {
        for line in raw.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("nameserver") {
                if let Some(ip) = rest.split_whitespace().next() {
                    return ip.to_string();
                }
            }
        }
    }
    "8.8.8.8".to_string()
}

fn probe_dns(server: &str, domain: &str, timeout: Duration) -> Option<f64> {
    let server_addr: SocketAddr = if server.contains(':') {
        server.parse().ok()?
    } else {
        format!("{server}:53").parse().ok()?
    };

    let bind_addr = if server_addr.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" };
    let sock = UdpSocket::bind(bind_addr).ok()?;
    sock.set_read_timeout(Some(timeout)).ok()?;
    sock.set_write_timeout(Some(timeout)).ok()?;

    let tx_id: u16 = ((std::process::id() as u16) ^ 0xA55A).wrapping_add(1);
    let packet = build_dns_a_query(tx_id, domain)?;

    let start = Instant::now();
    sock.send_to(&packet, server_addr).ok()?;
    let mut buf = [0u8; 512];
    let (n, _) = sock.recv_from(&mut buf).ok()?;
    if n < 12 || u16::from_be_bytes([buf[0], buf[1]]) != tx_id {
        return None;
    }
    Some(start.elapsed().as_secs_f64() * 1000.0)
}

fn build_dns_a_query(tx_id: u16, domain: &str) -> Option<Vec<u8>> {
    let clean = domain.trim().trim_end_matches('.');
    if clean.is_empty() {
        return None;
    }
    let mut pkt = Vec::with_capacity(64);
    pkt.extend_from_slice(&tx_id.to_be_bytes());
    pkt.extend_from_slice(&[0x01, 0x00]); // Standard recursive query
    pkt.extend_from_slice(&[0x00, 0x01]); // QDCOUNT = 1
    pkt.extend_from_slice(&[0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);
    for label in clean.split('.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        pkt.push(label.len() as u8);
        pkt.extend_from_slice(label.as_bytes());
    }
    pkt.push(0x00);
    pkt.extend_from_slice(&[0x00, 0x01]); // QTYPE = A
    pkt.extend_from_slice(&[0x00, 0x01]); // QCLASS = IN
    Some(pkt)
}

fn probe_icmp(host: &str, timeout: Duration) -> Option<f64> {
    let ip: IpAddr = host
        .parse()
        .ok()
        .or_else(|| format!("{host}:0").to_socket_addrs().ok()?.next().map(|a| a.ip()))?;

    if let IpAddr::V4(v4) = ip {
        if let Some(ms) = probe_icmp_v4_dgram(v4, timeout) {
            return Some(ms);
        }
    }
    probe_icmp_cli_fallback(host, timeout)
}

fn probe_icmp_v4_dgram(ip: std::net::Ipv4Addr, timeout: Duration) -> Option<f64> {
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::ICMPV4)).ok()?;
    sock.set_read_timeout(Some(timeout)).ok()?;
    sock.set_write_timeout(Some(timeout)).ok()?;

    let seq: u16 = 1;
    let ident: u16 = (std::process::id() & 0xFFFF) as u16;
    let mut pkt = [0u8; 16];
    pkt[0] = 8; // Echo Request
    pkt[1] = 0;
    pkt[4..6].copy_from_slice(&ident.to_be_bytes());
    pkt[6..8].copy_from_slice(&seq.to_be_bytes());
    pkt[8..16].copy_from_slice(b"ssshh001");
    let csum = internet_checksum(&pkt);
    pkt[2..4].copy_from_slice(&csum.to_be_bytes());

    let dest = SocketAddr::new(IpAddr::V4(ip), 0);
    let start = Instant::now();
    sock.send_to(&pkt, &dest.into()).ok()?;

    let mut recv_buf = [MaybeUninit::<u8>::uninit(); 128];
    let (n, _) = sock.recv_from(&mut recv_buf).ok()?;
    if n < 8 {
        return None;
    }
    Some(start.elapsed().as_secs_f64() * 1000.0)
}

fn probe_icmp_cli_fallback(host: &str, timeout: Duration) -> Option<f64> {
    let secs = timeout.as_secs().max(1);
    let out = Command::new("ping")
        .args(["-c", "1", "-W", &secs.to_string(), host])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    for token in stdout.split_whitespace() {
        if let Some(val) = token.strip_prefix("time=") {
            if let Ok(ms) = val.parse::<f64>() {
                return Some(ms);
            }
        }
    }
    None
}

fn internet_checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let mut chunks = data.chunks_exact(2);
    for chunk in &mut chunks {
        sum += u16::from_be_bytes([chunk[0], chunk[1]]) as u32;
    }
    if let Some(&rem) = chunks.remainder().first() {
        sum += (rem as u32) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}
