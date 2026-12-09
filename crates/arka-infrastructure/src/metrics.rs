use std::{
    path::PathBuf,
    sync::{
        mpsc::{Receiver, RecvTimeoutError},
        Arc,
    },
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Context, Result};
use arka_application::{
    MetricsProbe, MetricsTarget, ProbeError, RemoteAuth, SshAuthKind, SshChannelEvent,
    SshChannelRequest, SshConnectionKey, SshConnectionManager,
};
use arka_domain::{AuthMethod, Host, ServerMetrics};
use chrono::Utc;
use russh::ChannelMsg;
use sysinfo::System;

use crate::{host_key_prompt::HostKeyPrompter, ssh};

/// Upper bound for one metrics probe over a shared exec channel. The remote
/// script sleeps 0.25 s, so this only trips on a hung transport.
const EXEC_TIMEOUT: Duration = Duration::from_secs(15);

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
///
/// Remote samples reuse the shared transport owned by
/// [`SshConnectionManager`]: each probe opens only an `exec` channel, so the
/// 2 s poll does not repeat a handshake or authentication. The runtime is kept
/// for the documented fallback: when the manager cannot serve the host (no live
/// transport, dead handle, channel error or timeout), the probe opens a
/// short-lived [`ssh::connect`] session so metrics still work.
pub struct SystemMetricsProbe {
    manager: Arc<dyn SshConnectionManager>,
    runtime: tokio::runtime::Runtime,
    /// Prompter used by the short-lived fallback; `None` keeps TOFU auto-learn.
    prompter: Option<Arc<dyn HostKeyPrompter>>,
}

impl SystemMetricsProbe {
    pub fn new(manager: Arc<dyn SshConnectionManager>) -> Result<Self, ProbeError> {
        Self::build(manager, None)
    }

    /// Builds the probe with an interactive host-key prompter.
    pub fn with_prompter(
        manager: Arc<dyn SshConnectionManager>,
        prompter: Arc<dyn HostKeyPrompter>,
    ) -> Result<Self, ProbeError> {
        Self::build(manager, Some(prompter))
    }

    fn build(
        manager: Arc<dyn SshConnectionManager>,
        prompter: Option<Arc<dyn HostKeyPrompter>>,
    ) -> Result<Self, ProbeError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .thread_name("arka-metrics")
            .build()
            .map_err(|error| ProbeError::new(error.to_string()))?;
        Ok(Self { manager, runtime, prompter })
    }

    /// Probes the remote host over the shared transport, falling back to a
    /// short-lived connection when the manager cannot serve it.
    fn probe_remote(&self, host: &Host, auth: &RemoteAuth) -> Result<ServerMetrics, ProbeError> {
        match self.probe_shared(host) {
            Ok(metrics) => Ok(metrics),
            // A payload that arrived intact but lacks ARKA_* keys is an output
            // problem: another handshake would return the same bytes.
            Err(ProbeFailure::Output(error)) => Err(error),
            Err(ProbeFailure::Transport(shared_error)) => self
                .runtime
                .block_on(probe_short_connection(host, auth, self.prompter.clone()))
                .map_err(|error| {
                    ProbeError::new(format!(
                        "no se pudo reutilizar el transporte SSH ({shared_error}); conexión corta: {error:#}"
                    ))
                }),
        }
    }

    /// Runs `REMOTE_SCRIPT` as one exec channel over the manager's transport.
    fn probe_shared(&self, host: &Host) -> Result<ServerMetrics, ProbeFailure> {
        let key = connection_key(host);
        let started = Instant::now();
        let (channel, events) = self
            .manager
            .open_channel(&key, SshChannelRequest::Exec { command: REMOTE_SCRIPT.to_string() })
            .map_err(|error| ProbeFailure::Transport(error.to_string()))?;

        let collected = collect_exec_stdout(events, EXEC_TIMEOUT);
        // The channel task may already have removed its state; closing is
        // best-effort. The shared transport and other channels stay alive.
        let _ = self.manager.close_channel(channel);

        let stdout = collected.map_err(|error| ProbeFailure::Transport(error.0))?;
        let latency_ms = started.elapsed().as_secs_f64() * 1000.0;
        parse_remote_metrics(&stdout, latency_ms)
            .map_err(|error| ProbeFailure::Output(ProbeError::new(error.to_string())))
    }
}

/// Why a probe over the shared transport did not produce metrics.
enum ProbeFailure {
    /// The manager could not serve the host; retry over a short connection.
    Transport(String),
    /// The command completed but its payload is unusable; do not retry.
    Output(ProbeError),
}

impl MetricsProbe for SystemMetricsProbe {
    fn probe(&self, target: &MetricsTarget) -> Result<ServerMetrics, ProbeError> {
        match target {
            MetricsTarget::Local => probe_local(),
            MetricsTarget::Remote { host, password } => {
                let auth = remote_auth(host, password)?;
                self.probe_remote(host, &auth)
            }
        }
    }
}

/// Builds the transport identity for `host`. Carries no secret: only the auth
/// *kind* (ADR 0007).
fn connection_key(host: &Host) -> SshConnectionKey {
    let auth_kind = match host.auth() {
        AuthMethod::Password => SshAuthKind::Password,
        AuthMethod::PrivateKey { .. } => SshAuthKind::PrivateKey,
        AuthMethod::Agent => SshAuthKind::Agent,
    };
    SshConnectionKey {
        host_id: host.id(),
        hostname: host.hostname().to_string(),
        port: host.port(),
        username: host.username().to_string(),
        auth_kind,
    }
}

/// Resolves the auth material used by the short-lived fallback connection.
fn remote_auth(host: &Host, password: &Option<String>) -> Result<RemoteAuth, ProbeError> {
    match host.auth() {
        AuthMethod::Password => Ok(RemoteAuth::Password(
            password.clone().ok_or_else(|| ProbeError::new("falta la contraseña del host"))?.into(),
        )),
        AuthMethod::PrivateKey { path } => Ok(RemoteAuth::PrivateKey { path: PathBuf::from(path) }),
        AuthMethod::Agent => Ok(RemoteAuth::Agent),
    }
}

/// Collects an exec channel's stdout until it ends, bounded by `timeout`.
///
/// `ExitStatus(0)` and `Eof` are success; a non-zero exit or a channel error is
/// reported with a clear message. Data is concatenated in arrival order.
fn collect_exec_stdout(
    events: Receiver<SshChannelEvent>,
    timeout: Duration,
) -> Result<Vec<u8>, ProbeError> {
    let deadline = Instant::now() + timeout;
    let mut stdout = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(timeout_error(timeout));
        }

        match events.recv_timeout(remaining) {
            Ok(SshChannelEvent::Connected) => {}
            Ok(SshChannelEvent::Data(chunk)) => stdout.extend_from_slice(&chunk),
            Ok(SshChannelEvent::ExitStatus(0)) => return Ok(stdout),
            Ok(SshChannelEvent::ExitStatus(code)) => {
                return Err(ProbeError::new(format!(
                    "el sondeo de métricas falló (código {code})"
                )));
            }
            Ok(SshChannelEvent::Eof) => return Ok(stdout),
            Ok(SshChannelEvent::Error(message)) => {
                return Err(ProbeError::new(format!("el canal de métricas SSH falló: {message}")));
            }
            Err(RecvTimeoutError::Timeout) => return Err(timeout_error(timeout)),
            // The producer went away without an explicit end of stream: treat
            // whatever arrived as the whole payload.
            Err(RecvTimeoutError::Disconnected) => return Ok(stdout),
        }
    }
}

fn timeout_error(timeout: Duration) -> ProbeError {
    ProbeError::new(format!(
        "el sondeo de métricas superó el tiempo límite de {} s",
        timeout.as_secs()
    ))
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

/// Fallback path: opens, uses and releases its own SSH session.
///
/// Kept for hosts the manager cannot serve (no live transport, dead handle,
/// channel failure or probe timeout) so a transient manager problem does not
/// leave the metrics panel empty. It costs one handshake per probe, which is
/// exactly what ARK-301 removes from the steady state.
async fn probe_short_connection(
    host: &Host,
    auth: &RemoteAuth,
    prompter: Option<Arc<dyn HostKeyPrompter>>,
) -> Result<ServerMetrics> {
    let started = Instant::now();
    // Bound the handshake too: the manager already caps it, but the fallback
    // path must not hang on a silent network either (ARK-010).
    let session = tokio::time::timeout(
        ssh::CONNECT_TIMEOUT,
        ssh::connect(host.hostname(), host.port(), host.username(), auth, prompter),
    )
    .await
    .map_err(|_| {
        anyhow!(
            "la conexión SSH a {}:{} superó el tiempo límite de {} s",
            host.hostname(),
            host.port(),
            ssh::CONNECT_TIMEOUT.as_secs()
        )
    })??;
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
    use std::{
        collections::HashMap,
        sync::{mpsc, Arc, Mutex},
        time::Duration,
    };

    use arka_application::{SshChannelId, SshManagerError, SshTransportState};
    use arka_domain::{HostId, NewHost};

    use super::*;

    const ARKA_PAYLOAD: &[u8] = b"ARKA_CPU=37.50\nARKA_MEM_TOTAL=17179869184\nARKA_MEM_USED=4294967296\nARKA_LOAD=0.52,0.41,0.38\nARKA_UPTIME=90061\n";

    fn test_host(auth: AuthMethod, hostname: &str, port: u16) -> Host {
        Host::create(
            HostId::new(),
            NewHost {
                name: "Servidor de pruebas".to_string(),
                hostname: hostname.to_string(),
                port: Some(port),
                username: "deploy".to_string(),
                auth,
                tags: vec![],
                group: None,
            },
            Utc::now(),
        )
        .expect("valid host fixture")
    }

    /// Delivers `events` through a real `mpsc` channel before collecting, so the
    /// helper is exercised exactly as the manager feeds it.
    fn collect_from(
        events: Vec<SshChannelEvent>,
        timeout: Duration,
    ) -> Result<Vec<u8>, ProbeError> {
        let (tx, rx) = mpsc::channel();
        for event in events {
            tx.send(event).expect("receptor vivo");
        }
        drop(tx);
        collect_exec_stdout(rx, timeout)
    }

    #[test]
    fn collect_exec_stdout_concatenates_data_until_a_zero_exit_status() {
        let stdout = collect_from(
            vec![
                SshChannelEvent::Connected,
                SshChannelEvent::Data(b"ARKA_CPU=1.0\n".to_vec()),
                SshChannelEvent::Data(b"ARKA_MEM_TOTAL=2\n".to_vec()),
                SshChannelEvent::ExitStatus(0),
            ],
            Duration::from_secs(5),
        )
        .expect("salida completa");

        assert_eq!(stdout, b"ARKA_CPU=1.0\nARKA_MEM_TOTAL=2\n");
    }

    #[test]
    fn collect_exec_stdout_accepts_eof_as_end_of_stream() {
        let stdout = collect_from(
            vec![SshChannelEvent::Data(b"ARKA_CPU=0\n".to_vec()), SshChannelEvent::Eof],
            Duration::from_secs(5),
        )
        .expect("eof cierra el canal sin estado de salida");

        assert_eq!(stdout, b"ARKA_CPU=0\n");
    }

    #[test]
    fn collect_exec_stdout_rejects_a_non_zero_exit_status() {
        let error = collect_from(
            vec![SshChannelEvent::Data(b"parcial".to_vec()), SshChannelEvent::ExitStatus(2)],
            Duration::from_secs(5),
        )
        .expect_err("un código distinto de cero es un error");

        assert!(error.0.contains("código 2"), "mensaje inesperado: {}", error.0);
    }

    #[test]
    fn collect_exec_stdout_reports_channel_errors() {
        let error = collect_from(
            vec![SshChannelEvent::Error("no se pudo abrir el canal SSH".to_string())],
            Duration::from_secs(5),
        )
        .expect_err("el error de canal se propaga");

        assert!(error.0.contains("no se pudo abrir el canal SSH"));
    }

    #[test]
    fn collect_exec_stdout_times_out_without_events() {
        let (tx, rx) = mpsc::channel();
        let started = Instant::now();
        let error = collect_exec_stdout(rx, Duration::from_millis(50))
            .expect_err("sin eventos debe agotar el tiempo límite");
        drop(tx);

        assert!(error.0.contains("tiempo límite"), "mensaje inesperado: {}", error.0);
        assert!(started.elapsed() < Duration::from_secs(2), "el timeout no fue acotado");
    }

    /// Local double of the manager port: records requests and serves a canned
    /// exec payload. No SSH I/O involved.
    #[derive(Default)]
    struct FakeSshConnectionManager {
        state: Mutex<FakeState>,
    }

    #[derive(Default)]
    struct FakeState {
        next_channel: u64,
        requests: Vec<(SshConnectionKey, SshChannelRequest)>,
        channels: HashMap<SshChannelId, mpsc::Sender<SshChannelEvent>>,
        closed: Vec<SshChannelId>,
        payload: Vec<u8>,
        failure: Option<SshManagerError>,
    }

    impl FakeSshConnectionManager {
        fn serving(payload: &[u8]) -> Self {
            let fake = Self::default();
            fake.state.lock().expect("estado del fake").payload = payload.to_vec();
            fake
        }

        fn failing(error: SshManagerError) -> Self {
            let fake = Self::default();
            fake.state.lock().expect("estado del fake").failure = Some(error);
            fake
        }

        fn requests(&self) -> Vec<(SshConnectionKey, SshChannelRequest)> {
            self.state.lock().expect("estado del fake").requests.clone()
        }

        fn closed(&self) -> Vec<SshChannelId> {
            self.state.lock().expect("estado del fake").closed.clone()
        }
    }

    impl SshConnectionManager for FakeSshConnectionManager {
        fn open_channel(
            &self,
            key: &SshConnectionKey,
            request: SshChannelRequest,
        ) -> Result<(SshChannelId, Receiver<SshChannelEvent>), SshManagerError> {
            let mut state = self.state.lock().expect("estado del fake");
            state.requests.push((key.clone(), request));
            if let Some(failure) = state.failure.clone() {
                return Err(failure);
            }

            state.next_channel += 1;
            let id = SshChannelId::new(state.next_channel);
            let (tx, rx) = mpsc::channel();
            for event in [
                SshChannelEvent::Connected,
                SshChannelEvent::Data(std::mem::take(&mut state.payload)),
                SshChannelEvent::ExitStatus(0),
            ] {
                tx.send(event).expect("receptor recién creado");
            }
            state.channels.insert(id, tx);
            Ok((id, rx))
        }

        fn write(&self, _channel: SshChannelId, _data: &[u8]) -> Result<(), SshManagerError> {
            Ok(())
        }

        fn resize(
            &self,
            _channel: SshChannelId,
            _cols: u16,
            _rows: u16,
        ) -> Result<(), SshManagerError> {
            Ok(())
        }

        fn close_channel(&self, channel: SshChannelId) -> Result<(), SshManagerError> {
            let mut state = self.state.lock().expect("estado del fake");
            state.channels.remove(&channel);
            state.closed.push(channel);
            Ok(())
        }

        fn transport_state(&self, _key: &SshConnectionKey) -> Option<SshTransportState> {
            None
        }

        fn subscribe_transport(&self) -> Receiver<(SshConnectionKey, SshTransportState)> {
            let (_tx, rx) = mpsc::channel();
            rx
        }
    }

    #[test]
    fn metrics_reuse_live_transport() {
        // Port 1 on loopback refuses connections: a fallback to the short-lived
        // `ssh::connect` path could never produce metrics, so a successful probe
        // proves the shared transport served the sample.
        let host = test_host(AuthMethod::Password, "127.0.0.1", 1);
        let manager = Arc::new(FakeSshConnectionManager::serving(ARKA_PAYLOAD));
        let probe = SystemMetricsProbe::new(manager.clone()).expect("runtime de métricas");
        let target = MetricsTarget::Remote {
            host: Box::new(host.clone()),
            password: Some("secreto".into()),
        };

        let metrics = probe.probe(&target).expect("métricas por el transporte compartido");

        assert!((metrics.cpu_percent() - 37.5).abs() < f32::EPSILON);
        assert_eq!(metrics.memory_total_bytes(), 17_179_869_184);
        assert_eq!(metrics.uptime_seconds(), Some(90_061));

        let requests = manager.requests();
        assert_eq!(requests.len(), 1, "un solo canal exec por sondeo");
        let (key, request) = &requests[0];
        assert_eq!(key.host_id, host.id());
        assert_eq!(key.hostname, "127.0.0.1");
        assert_eq!(key.port, 1);
        assert_eq!(key.username, "deploy");
        assert_eq!(key.auth_kind, SshAuthKind::Password);
        assert_eq!(request, &SshChannelRequest::Exec { command: REMOTE_SCRIPT.to_string() });
        assert_eq!(manager.closed().len(), 1, "el canal exec se cierra tras el sondeo");
    }

    #[test]
    fn metrics_fall_back_to_short_connection() {
        let host = test_host(AuthMethod::Password, "127.0.0.1", 1);
        let manager = Arc::new(FakeSshConnectionManager::failing(SshManagerError::Unavailable));
        let probe = SystemMetricsProbe::new(manager.clone()).expect("runtime de métricas");
        let target =
            MetricsTarget::Remote { host: Box::new(host), password: Some("secreto".into()) };

        let error = probe.probe(&target).expect_err("sin gestor ni servidor no hay métricas");

        assert_eq!(manager.requests().len(), 1, "se intenta el gestor una sola vez");
        assert!(
            error.0.contains("no se pudo reutilizar el transporte SSH"),
            "mensaje inesperado: {}",
            error.0
        );
        // The short-lived fallback was attempted too: it reports its own failure
        // instead of the manager error.
        assert!(error.0.contains("conexión corta"), "mensaje inesperado: {}", error.0);
    }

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
