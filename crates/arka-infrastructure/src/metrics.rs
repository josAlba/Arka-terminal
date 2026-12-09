use std::{path::PathBuf, time::Instant};

use anyhow::{anyhow, bail, Context, Result};
use arka_application::{MetricsProbe, MetricsTarget, ProbeError, RemoteAuth};
use arka_domain::{AuthMethod, ServerMetrics};
use chrono::Utc;
use russh::ChannelMsg;
use sysinfo::System;

use crate::ssh;

/// Collected on any Linux host with `/proc` mounted. Works over a plain SSH
/// exec channel, so it does not need an agent or shell integration.
const REMOTE_SCRIPT: &str = r#"
read _ u n s i w irq sirq st _ < /proc/stat
t1=$((u+n+s+i+w+irq+sirq+st)); d1=$((i+w))
sleep 0.25
read _ u n s i w irq sirq st _ < /proc/stat
t2=$((u+n+s+i+w+irq+sirq+st)); d2=$((i+w))
cpu=$(awk -v t1="$t1" -v d1="$d1" -v t2="$t2" -v d2="$d2" 'BEGIN { dt=t2-t1; dd=d2-d1; if (dt<=0) { print "0" } else if (dd>dt) { print "100" } else { printf "%.2f", (dt-dd)*100/dt } }')
awk -v cpu="$cpu" '/^MemTotal:/ {total=$2} /^MemAvailable:/ {avail=$2} END { if (total=="") total=0; if (avail=="") avail=0; printf "ARKA_CPU=%s\nARKA_MEM_TOTAL=%d\nARKA_MEM_USED=%d\n", cpu, total*1024, (total-avail)*1024 }' /proc/meminfo
awk '{ printf "ARKA_LOAD=%s,%s,%s\n", $1, $2, $3 }' /proc/loadavg
awk '{ printf "ARKA_UPTIME=%d\n", $1 }' /proc/uptime
"#;

/// Implements local metrics with `sysinfo` and remote metrics over SSH.
pub struct SystemMetricsProbe {
    runtime: tokio::runtime::Runtime,
}

impl SystemMetricsProbe {
    pub fn new() -> Result<Self, ProbeError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .thread_name("arka-metrics")
            .build()
            .map_err(|error| ProbeError::new(error.to_string()))?;
        Ok(Self { runtime })
    }
}

impl MetricsProbe for SystemMetricsProbe {
    fn probe(&self, target: &MetricsTarget) -> Result<ServerMetrics, ProbeError> {
        match target {
            MetricsTarget::Local => probe_local(),
            MetricsTarget::Remote { host, password } => {
                let auth = match host.auth() {
                    AuthMethod::Password => RemoteAuth::Password(
                        password
                            .clone()
                            .ok_or_else(|| ProbeError::new("falta la contraseña del host"))?,
                    ),
                    AuthMethod::PrivateKey { path } => {
                        RemoteAuth::PrivateKey { path: PathBuf::from(path) }
                    }
                    AuthMethod::Agent => RemoteAuth::Agent,
                };

                self.runtime
                    .block_on(probe_remote(host.hostname(), host.port(), host.username(), &auth))
                    .map_err(|error| ProbeError::new(error.to_string()))
            }
        }
    }
}

fn probe_local() -> Result<ServerMetrics, ProbeError> {
    let mut system = System::new().map_err(|error| ProbeError::new(error.to_string()))?;
    system.refresh_memory();
    system.refresh_cpu_usage();
    std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
    system.refresh_cpu_usage();

    let load = System::load_average().ok().map(|load| [load.one, load.five, load.fifteen]);
    let uptime = System::uptime().ok();

    ServerMetrics::new(
        system.global_cpu_usage(),
        system.used_memory(),
        system.total_memory(),
        load,
        uptime,
        0.0,
        Utc::now(),
    )
    .map_err(|error| ProbeError::new(error.to_string()))
}

async fn probe_remote(
    hostname: &str,
    port: u16,
    username: &str,
    auth: &RemoteAuth,
) -> Result<ServerMetrics> {
    let started = Instant::now();
    let session = ssh::connect(hostname, port, username, auth).await?;
    let mut channel = session.channel_open_session().await?;
    channel.exec(true, REMOTE_SCRIPT).await?;

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut exit_status = None;
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Data { data }) => stdout.extend_from_slice(&data),
            Some(ChannelMsg::ExtendedData { data, ext }) => {
                if ext == 1 {
                    stderr.extend_from_slice(&data);
                }
            }
            Some(ChannelMsg::ExitStatus { exit_status: status }) => {
                exit_status = Some(status);
                break;
            }
            Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => break,
            Some(_) => {}
        }
    }

    let latency_ms = started.elapsed().as_secs_f64() * 1000.0;
    let _ = session.disconnect(russh::Disconnect::ByApplication, "", "en").await;

    if let Some(status) = exit_status {
        if status != 0 {
            bail!(
                "el sondeo de métricas falló (código {status}): {}",
                String::from_utf8_lossy(&stderr).trim()
            );
        }
    }

    parse_remote_metrics(&stdout, latency_ms)
}

fn parse_remote_metrics(raw: &[u8], latency_ms: f64) -> Result<ServerMetrics> {
    let text = String::from_utf8_lossy(raw);
    let mut cpu = None;
    let mut memory_total = None;
    let mut memory_used = None;
    let mut load = None;
    let mut uptime = None;

    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "ARKA_CPU" => cpu = value.parse::<f32>().ok(),
            "ARKA_MEM_TOTAL" => memory_total = value.parse::<u64>().ok(),
            "ARKA_MEM_USED" => memory_used = value.parse::<u64>().ok(),
            "ARKA_UPTIME" => uptime = value.parse::<u64>().ok(),
            "ARKA_LOAD" => {
                let parts: Vec<f64> =
                    value.split(',').filter_map(|part| part.trim().parse::<f64>().ok()).collect();
                if parts.len() == 3 {
                    load = Some([parts[0], parts[1], parts[2]]);
                }
            }
            _ => {}
        }
    }

    let cpu = cpu.context("la salida remota no incluye ARKA_CPU")?;
    let memory_total = memory_total.context("la salida remota no incluye ARKA_MEM_TOTAL")?;
    let memory_used = memory_used.context("la salida remota no incluye ARKA_MEM_USED")?;

    ServerMetrics::new(cpu, memory_used, memory_total, load, uptime, latency_ms, Utc::now())
        .map_err(|error| anyhow!(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_remote_metrics_output() {
        let output = b"ARKA_CPU=37.50\nARKA_MEM_TOTAL=17179869184\nARKA_MEM_USED=4294967296\nARKA_LOAD=0.52,0.41,0.38\nARKA_UPTIME=90061\n";
        let metrics = parse_remote_metrics(output, 42.0).unwrap();
        assert!((metrics.cpu_percent() - 37.5).abs() < f32::EPSILON);
        assert_eq!(metrics.memory_total_bytes(), 17_179_869_184);
        assert_eq!(metrics.memory_used_bytes(), 4_294_967_296);
        assert_eq!(metrics.load_average(), Some([0.52, 0.41, 0.38]));
        assert_eq!(metrics.uptime_seconds(), Some(90_061));
        assert!((metrics.latency_ms() - 42.0).abs() < f64::EPSILON);
    }

    #[test]
    fn rejects_incomplete_remote_output() {
        let error = parse_remote_metrics(b"ARKA_CPU=1.0\n", 10.0).unwrap_err();
        assert!(error.to_string().contains("ARKA_MEM_TOTAL"));
    }

    #[test]
    fn local_probe_returns_a_valid_sample() {
        let metrics = probe_local().unwrap();
        assert!((0.0..=100.0).contains(&metrics.cpu_percent()));
        assert!(metrics.memory_total_bytes() > 0);
        assert!(metrics.memory_used_bytes() <= metrics.memory_total_bytes());
        assert_eq!(metrics.latency_ms(), 0.0);
    }
}
