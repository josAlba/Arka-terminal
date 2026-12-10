use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        mpsc::{Receiver, RecvTimeoutError},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Result};
use arka_application::{
    MetricsProbe, MetricsTarget, ProbeError, RemoteAuth, SshAuthKind, SshChannelEvent,
    SshChannelRequest, SshConnectionKey, SshConnectionManager,
};
use arka_domain::{AuthMethod, Host, ServerMetrics, TopProcess};
use chrono::Utc;
use russh::ChannelMsg;
use sysinfo::{Disks, Networks, ProcessesToUpdate, System};

use crate::{host_key_prompt::HostKeyPrompter, ssh};

/// Upper bound for one metrics probe over a shared exec channel. The Linux
/// branch sleeps 0.25 s and Darwin's `top -l 1` needs about a second, so this
/// only trips on a hung transport.
const EXEC_TIMEOUT: Duration = Duration::from_secs(15);

/// Coarse cause of a failed metrics probe, derived from its message.
///
/// The UI uses it to show an actionable Spanish hint and to decide whether a
/// retry makes sense. Classification is intentionally heuristic: probe errors
/// come from SSH, the remote shell and `sysinfo`, and only the message text is
/// available at the edge (ARK-307).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeErrorClass {
    /// The target refused access (for example an unreadable `/proc` or a
    /// rejected authentication).
    PermissionDenied,
    /// The remote OS or command is not supported.
    Unsupported,
    /// The transport failed (refused, reset, unreachable, broken channel).
    Network,
    /// The probe or the SSH handshake exceeded its deadline.
    Timeout,
    /// Anything else, including malformed output.
    Other,
}

/// Classifies a metrics probe error message.
///
/// Timeouts win over network errors (`connection timed out`), and permission
/// errors win over the generic unsupported/output messages. Unknown messages
/// fall back to [`ProbeErrorClass::Other`] so the caller always has a hint.
#[must_use]
pub fn classify_probe_error(message: &str) -> ProbeErrorClass {
    let lower = message.to_lowercase();
    if contains_any(&lower, &["tiempo límite", "timed out", "timeout"]) {
        return ProbeErrorClass::Timeout;
    }
    if contains_any(
        &lower,
        &[
            "permission denied",
            "operation not permitted",
            "not permitted",
            "permiso denegado",
            "sin permisos",
            "no tiene permisos",
            "access denied",
            "eacces",
            "código 126",
        ],
    ) {
        return ProbeErrorClass::PermissionDenied;
    }
    if contains_any(
        &lower,
        &[
            "no está soportado",
            "no soportado",
            "not supported",
            "unsupported",
            "no implementado",
            "no está implementado",
        ],
    ) {
        return ProbeErrorClass::Unsupported;
    }
    if contains_any(
        &lower,
        &[
            "connection refused",
            "connection reset",
            "connection closed",
            "connection aborted",
            "network is unreachable",
            "no route to host",
            "broken pipe",
            "conexión rechazada",
            "fue rechazada",
            "conexión restablecida",
            "red inalcanzable",
            "transporte ssh",
            "conexión corta",
            "ssh",
            "canal",
        ],
    ) {
        return ProbeErrorClass::Network;
    }
    ProbeErrorClass::Other
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

/// Remote probe payload. Pins `LC_ALL=C` so `awk` and `top` use `.` as the
/// decimal separator (a Spanish locale would emit `18,54` and break parsing),
/// then runs `uname -s` once and dispatches:
///
/// - `Linux`: the original `/proc` script (unchanged): two reads of
///   `/proc/stat` 0.25 s apart for CPU, plus `meminfo`, `loadavg` and `uptime`.
///   The same two samples drive per-core usage (`ARKA_CORE<N>`, delta of
///   `idle + iowait` against total jiffies per `cpuN` line); `df -kP /` adds
///   `ARKA_DISK_USED`/`ARKA_DISK_TOTAL` in bytes. Two `/proc/net/dev` reads
///   around the same 0.25 s sleep produce cumulative `ARKA_NET_RX`/`ARKA_NET_TX`
///   plus `ARKA_NET_RX_RATE`/`ARKA_NET_TX_RATE` (delta × 4, clamped at zero when
///   an interface resets). Two `/proc/diskstats` reads around the same sleep add
///   `ARKA_DISK_READ_RATE`/`ARKA_DISK_WRITE_RATE` from the sectors read/written
///   deltas (512 bytes per sector × 4 to get bytes/s), skipping `loop*`/`ram*`
///   devices. `ps -eo pid,pcpu,comm --sort=-pcpu | head -6` adds
///   one `ARKA_TOP=<pid>\t<cpu>\t<comm>` line per process (header skipped).
/// - `Darwin`: `top -l 1 -n 0` for CPU (`user + sys`, stripped of `%`, clamped
///   to `0..=100`), `hw.memsize` for total RAM, `vm_stat` for used RAM,
///   `vm.loadavg` for load and `kern.boottime` + `date +%s` for uptime. Darwin
///   does not emit the extended keys (no per-core, disk, network, rates or top
///   processes): the sample omits them instead of inventing values.
/// - Anything else: prints `ARKA_UNSUPPORTED=<os>` and exits 0, so the parser
///   can show a clear Spanish error instead of a generic failure.
///
/// Darwin memory formula: `used = (active + wired + compressor) * page_size`,
/// where `page_size` comes from the `vm_stat` banner and `compressor` is
/// `Pages occupied by compressor`. Compressed pages are counted as used because
/// they still hold physical memory. When `vm_stat` has no compressor line
/// (older releases) it falls back to
/// `total - (free + inactive) * page_size`, never below zero and never above
/// the total. Both variants are documented here because the script is the only
/// place that knows the platform.
///
/// Darwin was validated against fixtures (see the `remote_script` tests below),
/// not against a live Mac.
const REMOTE_SCRIPT: &str = r#"
LC_ALL=C
export LC_ALL
os=$(uname -s 2>/dev/null)
case "$os" in
Linux)
read _ u n s i w irq sirq st _ < /proc/stat
t1=$((u+n+s+i+w+irq+sirq+st)); d1=$((i+w))
cores1=$(awk '/^cpu[0-9]/' /proc/stat)
net1=$(awk 'NR > 2 { iface = $1; sub(/:$/, "", iface); if (iface == "lo") next; rx += $2; tx += $10; seen = 1 } END { if (seen) printf "%d %d", rx, tx }' /proc/net/dev 2>/dev/null)
disk1=$(awk 'NF >= 10 { name = $3; if (name ~ /^(loop|ram)/) next; rd += $6; wr += $10; seen = 1 } END { if (seen) printf "%d %d", rd, wr }' /proc/diskstats 2>/dev/null)
sleep 0.25
read _ u n s i w irq sirq st _ < /proc/stat
t2=$((u+n+s+i+w+irq+sirq+st)); d2=$((i+w))
cores2=$(awk '/^cpu[0-9]/' /proc/stat)
net2=$(awk 'NR > 2 { iface = $1; sub(/:$/, "", iface); if (iface == "lo") next; rx += $2; tx += $10; seen = 1 } END { if (seen) printf "%d %d", rx, tx }' /proc/net/dev 2>/dev/null)
disk2=$(awk 'NF >= 10 { name = $3; if (name ~ /^(loop|ram)/) next; rd += $6; wr += $10; seen = 1 } END { if (seen) printf "%d %d", rd, wr }' /proc/diskstats 2>/dev/null)
cpu=$(awk -v t1="$t1" -v d1="$d1" -v t2="$t2" -v d2="$d2" 'BEGIN { dt=t2-t1; dd=d2-d1; if (dt<=0) { print "0" } else if (dd>dt) { print "100" } else { printf "%.2f", (dt-dd)*100/dt } }')
awk -v cpu="$cpu" '/^MemTotal:/ {total=$2} /^MemAvailable:/ {avail=$2} END { if (total=="") total=0; if (avail=="") avail=0; printf "ARKA_CPU=%s\nARKA_MEM_TOTAL=%d\nARKA_MEM_USED=%d\n", cpu, total*1024, (total-avail)*1024 }' /proc/meminfo
awk -v s1="$cores1" -v s2="$cores2" 'BEGIN {
  n1 = split(s1, first, "\n")
  n2 = split(s2, second, "\n")
  n = n1 < n2 ? n1 : n2
  for (i = 1; i <= n; i++) {
    if (first[i] == "" || second[i] == "") continue
    if (split(first[i], a, /[ \t]+/) < 9) continue
    if (split(second[i], b, /[ \t]+/) < 9) continue
    name = a[1]
    sub(/^cpu/, "", name)
    if (name !~ /^[0-9]+$/) continue
    t1 = 0; t2 = 0
    for (j = 2; j <= 9; j++) { t1 += a[j]; t2 += b[j] }
    dt = t2 - t1
    dd = (b[5] + b[6]) - (a[5] + a[6])
    if (dt <= 0) usage = 0
    else if (dd > dt) usage = 100
    else usage = (dt - dd) * 100 / dt
    printf "ARKA_CORE%s=%.2f\n", name, usage
  }
}'
awk '{ printf "ARKA_LOAD=%s,%s,%s\n", $1, $2, $3 }' /proc/loadavg
awk '{ printf "ARKA_UPTIME=%d\n", $1 }' /proc/uptime
if disk=$(df -kP / 2>/dev/null); then
  printf '%s\n' "$disk" | awk 'NR == 2 && $2 ~ /^[0-9]+$/ && $3 ~ /^[0-9]+$/ { printf "ARKA_DISK_USED=%d\nARKA_DISK_TOTAL=%d\n", $3 * 1024, $2 * 1024 }'
fi
if [ -r /proc/net/dev ]; then
  if [ -n "$net1" ] && [ -n "$net2" ]; then
    set -- $net1; rx1=$1; tx1=$2
    set -- $net2; rx2=$1; tx2=$2
    drx=$((rx2 - rx1)); if [ "$drx" -lt 0 ]; then drx=0; fi
    dtx=$((tx2 - tx1)); if [ "$dtx" -lt 0 ]; then dtx=0; fi
    printf 'ARKA_NET_RX_RATE=%d\nARKA_NET_TX_RATE=%d\n' "$((drx * 4))" "$((dtx * 4))"
  fi
  if [ -n "$net2" ]; then
    set -- $net2
    printf 'ARKA_NET_RX=%d\nARKA_NET_TX=%d\n' "$1" "$2"
  fi
fi
if [ -r /proc/diskstats ]; then
  if [ -n "$disk1" ] && [ -n "$disk2" ]; then
    set -- $disk1; rd1=$1; wr1=$2
    set -- $disk2; rd2=$1; wr2=$2
    drd=$((rd2 - rd1)); if [ "$drd" -lt 0 ]; then drd=0; fi
    dwr=$((wr2 - wr1)); if [ "$dwr" -lt 0 ]; then dwr=0; fi
    printf 'ARKA_DISK_READ_RATE=%d\nARKA_DISK_WRITE_RATE=%d\n' "$((drd * 512 * 4))" "$((dwr * 512 * 4))"
  fi
fi
if top=$(ps -eo pid,pcpu,comm --sort=-pcpu 2>/dev/null | head -6); then
  printf '%s\n' "$top" | awk 'NR > 1 && NF >= 3 { pid = $1; cpu = $2; name = $3; for (i = 4; i <= NF; i++) name = name " " $i; printf "ARKA_TOP=%s\t%s\t%s\n", pid, cpu, name }'
fi
if command -v nvidia-smi >/dev/null 2>&1; then
  gpu=$(nvidia-smi --query-gpu=utilization.gpu,memory.used,memory.total --format=csv,noheader,nounits 2>/dev/null | head -n 1)
  if [ -n "$gpu" ]; then
    printf 'ARKA_GPU=%s\n' "$gpu"
  fi
fi
if [ -f /.dockerenv ]; then
  printf 'ARKA_CONTAINER=docker\n'
elif [ -f /run/.containerenv ]; then
  printf 'ARKA_CONTAINER=podman\n'
fi
if [ -r /sys/fs/cgroup/memory.max ] && [ -r /sys/fs/cgroup/memory.current ]; then
  cg_total=$(cat /sys/fs/cgroup/memory.max 2>/dev/null)
  cg_used=$(cat /sys/fs/cgroup/memory.current 2>/dev/null)
  case "$cg_total" in
    ''|*[!0-9]*) ;;
    *)
      case "$cg_used" in
        ''|*[!0-9]*) ;;
        *) printf 'ARKA_CGROUP_MEM_USED=%s\nARKA_CGROUP_MEM_TOTAL=%s\n' "$cg_used" "$cg_total" ;;
      esac
      ;;
  esac
fi
;;
Darwin)
cpu=$(top -l 1 -n 0 2>/dev/null | awk '/CPU usage/ { for (i = 1; i < NF; i++) { if ($(i + 1) ~ /^user/ && $i ~ /^[0-9.]+%?$/) vuser = $i; if ($(i + 1) ~ /^sys/ && $i ~ /^[0-9.]+%?$/) vsys = $i } if (vuser != "" && vsys != "") { gsub(/%/, "", vuser); gsub(/%/, "", vsys); total = vuser + vsys; if (total < 0) total = 0; if (total > 100) total = 100; printf "%.2f", total } exit }')
if [ -n "$cpu" ]; then
  printf 'ARKA_CPU=%s\n' "$cpu"
fi
vmstat=$(vm_stat 2>/dev/null)
page_size=$(printf '%s\n' "$vmstat" | awk '/page size of/ { for (i = 1; i < NF; i++) if ($i == "of") { print $(i + 1); exit } }')
case "$page_size" in ''|*[!0-9]*) page_size= ;; esac
vm_page() {
  printf '%s\n' "$vmstat" | awk -F: -v want="$1" '$1 == want { value = $2; gsub(/[^0-9]/, "", value); print value + 0; exit }'
}
mem_total=$(sysctl -n hw.memsize 2>/dev/null)
case "$mem_total" in ''|*[!0-9]*) mem_total= ;; esac
active=$(vm_page 'Pages active')
wired=$(vm_page 'Pages wired down')
compressed=$(vm_page 'Pages occupied by compressor')
free=$(vm_page 'Pages free')
inactive=$(vm_page 'Pages inactive')
mem_used=
if [ -n "$page_size" ] && [ "$page_size" -gt 0 ]; then
  if [ -n "$active" ] && [ -n "$wired" ] && [ -n "$compressed" ]; then
    mem_used=$(( (active + wired + compressed) * page_size ))
  elif [ -n "$mem_total" ] && [ -n "$free" ] && [ -n "$inactive" ]; then
    mem_used=$(( mem_total - (free + inactive) * page_size ))
    if [ "$mem_used" -lt 0 ]; then
      mem_used=0
    fi
  fi
fi
if [ -n "$mem_used" ] && [ -n "$mem_total" ] && [ "$mem_used" -gt "$mem_total" ]; then
  mem_used=$mem_total
fi
if [ -n "$mem_total" ]; then
  printf 'ARKA_MEM_TOTAL=%s\n' "$mem_total"
fi
if [ -n "$mem_used" ]; then
  printf 'ARKA_MEM_USED=%s\n' "$mem_used"
fi
load=$(sysctl -n vm.loadavg 2>/dev/null | awk '{ gsub(/[{},]/, ""); if (NF >= 3) printf "%s,%s,%s", $1, $2, $3 }')
if [ -n "$load" ]; then
  printf 'ARKA_LOAD=%s\n' "$load"
fi
boot=$(sysctl -n kern.boottime 2>/dev/null | awk '{ for (i = 1; i < NF; i++) if ($i == "sec") { value = $(i + 2); gsub(/[^0-9]/, "", value); if (value != "") print value; exit } }')
now=$(date +%s 2>/dev/null)
case "$now" in ''|*[!0-9]*) now= ;; esac
if [ -n "$boot" ] && [ -n "$now" ] && [ "$now" -ge "$boot" ]; then
  printf 'ARKA_UPTIME=%s\n' "$((now - boot))"
fi
;;
*)
printf 'ARKA_UNSUPPORTED=%s\n' "${os:-unknown}"
exit 0
;;
esac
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
    /// Persistent local counters, initialized lazily on the first local probe.
    local: Mutex<Option<LocalProbeState>>,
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
        Ok(Self { manager, runtime, prompter, local: Mutex::new(None) })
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
        parse_remote_metrics(&stdout, latency_ms).map_err(ProbeFailure::Output)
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
            MetricsTarget::Local => {
                let mut state = self
                    .local
                    .lock()
                    .map_err(|_| ProbeError::new("el estado local de métricas está bloqueado"))?;
                if state.is_none() {
                    *state = Some(LocalProbeState::new()?);
                }
                let state = state.as_mut().ok_or_else(|| {
                    ProbeError::new("no se pudo inicializar el estado local de métricas")
                })?;
                probe_local(state)
            }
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

fn probe_local(state: &mut LocalProbeState) -> Result<ServerMetrics, ProbeError> {
    let (cpu_percent, memory_used, memory_total, load, uptime, per_core, top_processes) = {
        let system = &mut state.system;
        system.refresh_memory();
        system.refresh_cpu_usage();
        // Two samples around the minimum interval make both global and per-process
        // CPU meaningful on the first poll instead of reporting the initial zero.
        system.refresh_processes(ProcessesToUpdate::All, true);
        std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
        system.refresh_cpu_usage();
        system.refresh_processes(ProcessesToUpdate::All, true);

        let load = System::load_average().ok().map(|load| [load.one, load.five, load.fifteen]);
        let per_core: Vec<f32> = system.cpus().iter().map(|cpu| cpu.usage()).collect();
        (
            system.global_cpu_usage(),
            system.used_memory(),
            system.total_memory(),
            load,
            System::uptime().ok(),
            per_core,
            local_top_processes(system),
        )
    };

    let now = Instant::now();
    let network = state.network_sample(now);
    let disk = state.disk_sample();
    let disk_io = state.disk_io_rates(now);

    let metrics =
        ServerMetrics::new(cpu_percent, memory_used, memory_total, load, uptime, 0.0, Utc::now())
            .map_err(|error| ProbeError::new(error.to_string()))?
            .with_per_core_cpu(per_core)
            .map_err(|error| ProbeError::new(error.to_string()))?
            .with_top_processes(top_processes)
            .map_err(|error| ProbeError::new(error.to_string()))?;

    let (mut rx_rate, mut tx_rate) = (None, None);
    let metrics = match network {
        Some((rx, tx, rx_bytes_per_second, tx_bytes_per_second)) => {
            rx_rate = rx_bytes_per_second;
            tx_rate = tx_bytes_per_second;
            metrics.with_network_totals(rx, tx)
        }
        None => metrics,
    };
    let metrics = match disk {
        Some((used, total)) => metrics
            .with_disk_usage(used, total)
            .map_err(|error| ProbeError::new(error.to_string()))?,
        None => metrics,
    };
    let (mut read_rate, mut write_rate) = (None, None);
    if let Some((read_bytes_per_second, write_bytes_per_second)) = disk_io {
        read_rate = read_bytes_per_second;
        write_rate = write_bytes_per_second;
    }
    let metrics = match state.gpu_snapshot() {
        Some(gpu) => metrics
            .with_gpu(gpu.percent, gpu.memory_used_bytes, gpu.memory_total_bytes)
            .map_err(|error| ProbeError::new(error.to_string()))?,
        None => metrics,
    };
    let metrics = match state.container.as_deref() {
        Some(container) => metrics.with_container(container),
        None => metrics,
    };
    let metrics = if state.cgroup_memory {
        match read_cgroup_memory() {
            Some((used, total)) => metrics
                .with_container_memory(used, total)
                .map_err(|error| ProbeError::new(error.to_string()))?,
            None => metrics,
        }
    } else {
        metrics
    };
    Ok(metrics.with_rates(rx_rate, tx_rate, read_rate, write_rate))
}

/// Persistent local probe state.
///
/// A fresh `System`/`Networks`/`Disks` per poll would reset the counters that
/// back throughput and process CPU (both are "since the previous refresh"), so
/// the probe keeps them alive behind a `Mutex` for the lifetime of the probe.
struct LocalProbeState {
    system: System,
    networks: Option<Networks>,
    disks: Option<Disks>,
    last_network: Option<(u64, u64, Instant)>,
    /// Cumulative `/proc/diskstats` counters from the previous poll.
    last_disk_io: Option<(DiskIoCounters, Instant)>,
    /// `nvidia-smi` resolved once; `None` on machines without NVIDIA tooling.
    gpu_command: Option<PathBuf>,
    /// Container runtime detected at startup, if any.
    container: Option<String>,
    /// Whether cgroup v2 memory files are readable and should be polled.
    cgroup_memory: bool,
}

impl LocalProbeState {
    fn new() -> Result<Self, ProbeError> {
        let system = System::new().map_err(|error| ProbeError::new(error.to_string()))?;
        let (container, cgroup_memory) = match local_container() {
            Some((name, memory)) => (Some(name), memory),
            None => (None, false),
        };
        Ok(Self {
            system,
            networks: Networks::new_with_refreshed_list().ok(),
            disks: Disks::new_with_refreshed_list().ok(),
            last_network: None,
            last_disk_io: None,
            gpu_command: executable_in_path("nvidia-smi"),
            container,
            cgroup_memory,
        })
    }

    fn gpu_snapshot(&self) -> Option<GpuSnapshot> {
        gpu_snapshot_from(self.gpu_command.as_deref()?)
    }

    /// Refreshes the network counters and returns `(rx_total, tx_total,
    /// rx_rate, tx_rate)`. Rates are `None` on the first sample; totals are
    /// `None` when `sysinfo` lists no usable interface.
    fn network_sample(&mut self, now: Instant) -> Option<(u64, u64, Option<u64>, Option<u64>)> {
        let networks = self.networks.as_mut()?;
        networks.refresh(true);
        let (rx, tx) = sum_network_totals(networks)?;
        let (rx_rate, tx_rate) = match self.last_network {
            Some((previous_rx, previous_tx, previous_at)) => {
                let elapsed = now.saturating_duration_since(previous_at).as_secs_f64();
                (
                    Some(bytes_per_second(rx, previous_rx, elapsed)),
                    Some(bytes_per_second(tx, previous_tx, elapsed)),
                )
            }
            None => (None, None),
        };
        self.last_network = Some((rx, tx, now));
        Some((rx, tx, rx_rate, tx_rate))
    }

    /// Reads the root filesystem usage, `(used, total)`. `None` when no disk
    /// has a usable total, so the sample omits the disk card instead of failing.
    fn disk_sample(&mut self) -> Option<(u64, u64)> {
        let disks = self.disks.as_mut()?;
        disks.refresh(true);
        local_disk_usage(disks)
    }

    /// Reads `/proc/diskstats` and returns `(read_rate, write_rate)` in bytes
    /// per second.
    ///
    /// The first poll has no previous counters, so both rates are `None`; later
    /// polls reuse [`bytes_per_second`] on the cumulative sector counters. A
    /// platform without `/proc/diskstats` (Darwin/BSD) returns `None`, and the
    /// sample simply omits the disk rates.
    fn disk_io_rates(&mut self, now: Instant) -> Option<(Option<u64>, Option<u64>)> {
        let current = read_disk_io()?;
        let rates = match self.last_disk_io {
            Some((previous, previous_at)) => {
                let elapsed = now.saturating_duration_since(previous_at).as_secs_f64();
                (
                    Some(bytes_per_second(current.read_bytes, previous.read_bytes, elapsed)),
                    Some(bytes_per_second(current.written_bytes, previous.written_bytes, elapsed)),
                )
            }
            None => (None, None),
        };
        self.last_disk_io = Some((current, now));
        Some(rates)
    }
}

/// Root filesystem usage from `sysinfo`'s disk list.
///
/// Prefers the disk mounted at `/` and falls back to the first one, which is
/// what a container or a non-standard layout exposes. Returns `None` when the
/// list is unavailable or has no usable total.
fn local_disk_usage(disks: &Disks) -> Option<(u64, u64)> {
    let disk = disks
        .iter()
        .find(|disk| disk.mount_point() == Path::new("/"))
        .or_else(|| disks.iter().next())?;
    let total = disk.total_space();
    if total == 0 {
        return None;
    }
    Some((total.saturating_sub(disk.available_space()), total))
}

/// Cumulative disk I/O in bytes, summed across the devices in
/// `/proc/diskstats`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DiskIoCounters {
    read_bytes: u64,
    written_bytes: u64,
}

/// Bytes per sector reported by `/proc/diskstats`.
const DISK_SECTOR_BYTES: u64 = 512;

/// Parses `/proc/diskstats` into cumulative read/written bytes.
///
/// Each line is `major minor name … sectors_read … sectors_written …`; sectors
/// are 512-byte units. `loop*` and `ram*` devices are skipped so virtual
/// devices do not inflate the rate. Partition and whole-disk lines are both
/// summed, which can double-count some traffic on hosts that expose both; the
/// figure is still a stable delta between polls. Returns `None` when no line
/// has the expected shape.
fn parse_diskstats(raw: &str) -> Option<DiskIoCounters> {
    let mut read_bytes = 0u64;
    let mut written_bytes = 0u64;
    let mut seen = false;
    for line in raw.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 10 {
            continue;
        }
        let name = fields[2];
        if name.starts_with("loop") || name.starts_with("ram") {
            continue;
        }
        let (Ok(sectors_read), Ok(sectors_written)) =
            (fields[5].parse::<u64>(), fields[9].parse::<u64>())
        else {
            continue;
        };
        read_bytes = read_bytes.saturating_add(sectors_read.saturating_mul(DISK_SECTOR_BYTES));
        written_bytes =
            written_bytes.saturating_add(sectors_written.saturating_mul(DISK_SECTOR_BYTES));
        seen = true;
    }
    seen.then_some(DiskIoCounters { read_bytes, written_bytes })
}

/// Reads the local cumulative disk counters from `/proc/diskstats`.
#[cfg(target_os = "linux")]
fn read_disk_io() -> Option<DiskIoCounters> {
    parse_diskstats(&fs::read_to_string("/proc/diskstats").ok()?)
}

/// Non-Linux platforms have no `/proc/diskstats`; disk rates stay absent.
#[cfg(not(target_os = "linux"))]
fn read_disk_io() -> Option<DiskIoCounters> {
    None
}

/// Current cumulative network counters, summed across non-loopback interfaces.
///
/// Loopback traffic (`lo`, `lo0`, `lo1`, …) is excluded so the figure matches
/// what the user thinks of as network usage. Returns `None` when `sysinfo` has
/// no interfaces to report.
fn sum_network_totals(networks: &Networks) -> Option<(u64, u64)> {
    let mut rx = 0u64;
    let mut tx = 0u64;
    let mut seen = false;
    for (name, data) in networks {
        let name = name.to_string_lossy();
        if is_loopback_interface(&name) {
            continue;
        }
        rx = rx.saturating_add(data.total_received());
        tx = tx.saturating_add(data.total_transmitted());
        seen = true;
    }
    seen.then_some((rx, tx))
}

/// Throughput between two cumulative counter samples.
///
/// A counter that goes backwards (interface/disk reset) yields zero instead of
/// an underflow, and a non-positive interval yields zero as well.
fn bytes_per_second(current: u64, previous: u64, elapsed_seconds: f64) -> u64 {
    if elapsed_seconds <= 0.0 || current < previous {
        return 0;
    }
    ((current - previous) as f64 / elapsed_seconds).round() as u64
}

/// Busiest processes by CPU, capped at 5.
///
/// `sysinfo` reports process CPU relative to one core, so a multi-threaded
/// process can exceed 100. The domain invariant is `0..=100`, so the adapter
/// clamps instead of dropping the entry.
fn local_top_processes(system: &System) -> Vec<TopProcess> {
    let mut processes: Vec<TopProcess> = system
        .processes()
        .iter()
        .filter_map(|(pid, process)| {
            let cpu = process.cpu_usage().clamp(0.0, 100.0);
            let name = process.name().to_string_lossy();
            TopProcess::new(pid.as_u32(), name.as_ref(), cpu).ok()
        })
        .collect();
    processes.sort_by(|a, b| b.cpu_percent().total_cmp(&a.cpu_percent()));
    processes.truncate(5);
    processes
}

/// True for `lo`, `lo0`, `lo1`, … but not for names such as `local0`.
fn is_loopback_interface(name: &str) -> bool {
    name == "lo"
        || name
            .strip_prefix("lo")
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit()))
}

/// One NVIDIA GPU reading, already converted to bytes.
#[derive(Debug, Clone, Copy, PartialEq)]
struct GpuSnapshot {
    percent: f32,
    memory_used_bytes: u64,
    memory_total_bytes: u64,
}

/// Parses the first line of `nvidia-smi --query-gpu=... --format=csv,noheader,nounits`.
///
/// `nounits` reports memory in MiB, so the values are scaled to bytes here.
/// A malformed line, `[N/A]`, an out-of-range percentage or
/// `used > total` yields `None`: the sample omits the GPU instead of inventing
/// a value.
fn parse_nvidia_smi(output: &str) -> Option<GpuSnapshot> {
    let line = output.lines().find(|line| !line.trim().is_empty())?;
    let mut parts = line.split(',');
    let percent = parts.next()?.trim().parse::<f32>().ok()?;
    let used_mib = parts.next()?.trim().parse::<u64>().ok()?;
    let total_mib = parts.next()?.trim().parse::<u64>().ok()?;
    if !percent.is_finite() || !(0.0..=100.0).contains(&percent) || used_mib > total_mib {
        return None;
    }
    const MIB: u64 = 1024 * 1024;
    Some(GpuSnapshot {
        percent,
        memory_used_bytes: used_mib.saturating_mul(MIB),
        memory_total_bytes: total_mib.saturating_mul(MIB),
    })
}

/// Runs `nvidia-smi` and parses the first GPU. The program is a parameter so
/// tests can prove that a missing binary simply yields `None`.
fn gpu_snapshot_from(program: &Path) -> Option<GpuSnapshot> {
    let output = Command::new(program)
        .args([
            "--query-gpu=utilization.gpu,memory.used,memory.total",
            "--format=csv,noheader,nounits",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_nvidia_smi(&String::from_utf8_lossy(&output.stdout))
}

/// Resolves `program` in `PATH` once, so a machine without NVIDIA hardware
/// does not spawn a failing process on every 2 s poll.
fn executable_in_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|dir| dir.join(program)).find(|candidate| candidate.is_file())
}

/// Pure container-runtime detection from the markers the probe can read.
///
/// `.dockerenv` and `/run/.containerenv` are authoritative. A non-root cgroup
/// v2 path with a numeric `memory.max` is a best-effort fallback; a host with
/// the root cgroup (`/`) or an unlimited (`max`) limit is not a container.
fn detect_container_from(
    dockerenv: bool,
    containerenv: bool,
    cgroup_path: Option<&str>,
    memory_max: Option<&str>,
) -> Option<String> {
    if dockerenv {
        return Some("docker".to_string());
    }
    if containerenv {
        return Some("podman".to_string());
    }
    let path = cgroup_path?.trim();
    if path.is_empty() || path == "/" {
        return None;
    }
    let limit = memory_max?.trim();
    if limit.is_empty() || limit == "max" || limit.parse::<u64>().is_err() {
        return None;
    }
    Some("cgroup v2".to_string())
}

fn read_trimmed(path: &str) -> Option<String> {
    fs::read_to_string(path).ok().map(|value| value.trim().to_string())
}

/// cgroup v2 path of the current process (`0::/…`), if the host uses the
/// unified hierarchy.
fn current_cgroup_path() -> Option<String> {
    let raw = fs::read_to_string("/proc/self/cgroup").ok()?;
    raw.lines().find_map(|line| line.strip_prefix("0::").map(|path| path.trim().to_string()))
}

/// Reads cgroup v2 memory usage and limit. `memory.max == "max"` (unlimited)
/// and unreadable files yield `None`.
fn read_cgroup_memory() -> Option<(u64, u64)> {
    let used = read_trimmed("/sys/fs/cgroup/memory.current")?.parse::<u64>().ok()?;
    let total = read_trimmed("/sys/fs/cgroup/memory.max")?.parse::<u64>().ok()?;
    (total > 0 && used <= total).then_some((used, total))
}

/// Container name plus whether cgroup v2 memory files should be polled.
fn local_container() -> Option<(String, bool)> {
    let name = detect_container_from(
        Path::new("/.dockerenv").exists(),
        Path::new("/run/.containerenv").exists(),
        current_cgroup_path().as_deref(),
        read_trimmed("/sys/fs/cgroup/memory.max").as_deref(),
    )?;
    Some((name, true))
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

    parse_remote_metrics(&stdout, latency_ms).map_err(|error| anyhow!(error.0))
}

fn parse_remote_metrics(raw: &[u8], latency_ms: f64) -> Result<ServerMetrics, ProbeError> {
    let text = String::from_utf8_lossy(raw);
    let mut cpu = None;
    let mut memory_total = None;
    let mut memory_used = None;
    let mut load = None;
    let mut uptime = None;
    let mut unsupported = None;
    let mut per_core: Vec<(usize, f32)> = Vec::new();
    let mut disk_used = None;
    let mut disk_total = None;
    let mut network_rx = None;
    let mut network_tx = None;
    let mut network_rx_rate = None;
    let mut network_tx_rate = None;
    let mut disk_read_rate = None;
    let mut disk_write_rate = None;
    let mut top_processes: Vec<TopProcess> = Vec::new();
    let mut gpu = None;
    let mut container = None;
    let mut cgroup_memory_used = None;
    let mut cgroup_memory_total = None;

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
            "ARKA_DISK_USED" => disk_used = value.parse::<u64>().ok(),
            "ARKA_DISK_TOTAL" => disk_total = value.parse::<u64>().ok(),
            "ARKA_NET_RX" => network_rx = value.parse::<u64>().ok(),
            "ARKA_NET_TX" => network_tx = value.parse::<u64>().ok(),
            "ARKA_NET_RX_RATE" => network_rx_rate = value.parse::<u64>().ok(),
            "ARKA_NET_TX_RATE" => network_tx_rate = value.parse::<u64>().ok(),
            "ARKA_DISK_READ_RATE" => disk_read_rate = value.parse::<u64>().ok(),
            "ARKA_DISK_WRITE_RATE" => disk_write_rate = value.parse::<u64>().ok(),
            // One process per line as `pid\tcpu\tname`; a broken line is dropped
            // on its own and the rest of the sample survives.
            "ARKA_TOP" => {
                if let Some(process) = parse_top_process(value) {
                    top_processes.push(process);
                }
            }
            "ARKA_GPU" => gpu = parse_nvidia_smi(value),
            "ARKA_CONTAINER" => {
                if !value.is_empty() {
                    container = Some(value.to_string());
                }
            }
            "ARKA_CGROUP_MEM_USED" => cgroup_memory_used = value.parse::<u64>().ok(),
            "ARKA_CGROUP_MEM_TOTAL" => cgroup_memory_total = value.parse::<u64>().ok(),
            "ARKA_UNSUPPORTED" => unsupported = Some(value.to_string()),
            // Per-core keys are `ARKA_CORE<N>`. Each malformed value is dropped
            // on its own: one broken core must not discard the whole sample.
            key if key.starts_with("ARKA_CORE") => {
                let index = key["ARKA_CORE".len()..].parse::<usize>().ok();
                let usage = value
                    .parse::<f32>()
                    .ok()
                    .filter(|usage| usage.is_finite() && (0.0..=100.0).contains(usage));
                if let (Some(index), Some(usage)) = (index, usage) {
                    per_core.push((index, usage));
                }
            }
            _ => {}
        }
    }

    // The script reports the OS instead of inventing values; surface it as a
    // clear, actionable error rather than a missing-key message.
    if let Some(os) = unsupported {
        let os = if os.is_empty() { "desconocido" } else { &os };
        return Err(ProbeError::new(format!(
            "el sistema remoto «{os}» no está soportado: Arka mide métricas remotas solo en Linux y macOS"
        )));
    }

    let cpu = cpu.ok_or_else(|| ProbeError::new("la salida remota no incluye ARKA_CPU"))?;
    let memory_total = memory_total
        .ok_or_else(|| ProbeError::new("la salida remota no incluye ARKA_MEM_TOTAL"))?;
    let memory_used =
        memory_used.ok_or_else(|| ProbeError::new("la salida remota no incluye ARKA_MEM_USED"))?;

    // Extended probes are optional and degrade one by one: an unsupported or
    // malformed section just disappears from the sample.
    per_core.sort_by_key(|(index, _)| *index);
    let per_core: Vec<f32> = per_core.into_iter().map(|(_, usage)| usage).collect();
    let disk = match (disk_used, disk_total) {
        (Some(used), Some(total)) if total > 0 && used <= total => Some((used, total)),
        _ => None,
    };
    let network = match (network_rx, network_tx) {
        (Some(rx), Some(tx)) => Some((rx, tx)),
        _ => None,
    };

    top_processes.sort_by(|a, b| b.cpu_percent().total_cmp(&a.cpu_percent()));
    top_processes.truncate(5);

    let metrics =
        ServerMetrics::new(cpu, memory_used, memory_total, load, uptime, latency_ms, Utc::now())
            .map_err(|error| ProbeError::new(error.to_string()))?
            .with_per_core_cpu(per_core)
            .map_err(|error| ProbeError::new(error.to_string()))?
            .with_top_processes(top_processes)
            .map_err(|error| ProbeError::new(error.to_string()))?;
    let metrics = match disk {
        Some((used, total)) => metrics
            .with_disk_usage(used, total)
            .map_err(|error| ProbeError::new(error.to_string()))?,
        None => metrics,
    };
    let metrics = match network {
        Some((rx, tx)) => metrics.with_network_totals(rx, tx),
        None => metrics,
    };
    let metrics = match gpu {
        Some(gpu) => metrics
            .with_gpu(gpu.percent, gpu.memory_used_bytes, gpu.memory_total_bytes)
            .map_err(|error| ProbeError::new(error.to_string()))?,
        None => metrics,
    };
    let metrics = match container {
        Some(container) => metrics.with_container(container),
        None => metrics,
    };
    let metrics = match (cgroup_memory_used, cgroup_memory_total) {
        (Some(used), Some(total)) if total > 0 && used <= total => metrics
            .with_container_memory(used, total)
            .map_err(|error| ProbeError::new(error.to_string()))?,
        _ => metrics,
    };
    Ok(metrics.with_rates(network_rx_rate, network_tx_rate, disk_read_rate, disk_write_rate))
}

/// Parses one `ARKA_TOP` payload (`pid\tcpu\tname`). Returns `None` when any
/// component is malformed or the CPU is outside `0..=100`, so the caller can
/// skip just that entry.
fn parse_top_process(value: &str) -> Option<TopProcess> {
    let mut parts = value.splitn(3, '\t');
    let pid = parts.next()?.trim().parse::<u32>().ok()?;
    let cpu = parts.next()?.trim().parse::<f32>().ok()?;
    let name = parts.next()?.trim();
    if name.is_empty() {
        return None;
    }
    TopProcess::new(pid, name, cpu).ok()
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

    #[test]
    fn classifies_permission_errors_in_english_and_spanish() {
        for message in [
            "Permission denied (publickey)",
            "open /proc/stat: Operation not permitted",
            "permiso denegado al leer /proc/meminfo",
            "el comando no tiene permisos para leer /proc",
            "el sondeo de métricas falló (código 126)",
        ] {
            assert_eq!(
                classify_probe_error(message),
                ProbeErrorClass::PermissionDenied,
                "mensaje: {message}"
            );
        }
    }

    #[test]
    fn classifies_unsupported_systems() {
        for message in [
            "the remote system is not supported",
            "Unsupported platform: FreeBSD",
            "el sistema remoto «FreeBSD» no está soportado: Arka mide métricas remotas solo en Linux y macOS",
            "el comando remoto no está implementado",
        ] {
            assert_eq!(
                classify_probe_error(message),
                ProbeErrorClass::Unsupported,
                "mensaje: {message}"
            );
        }
    }

    #[test]
    fn classifies_network_errors() {
        for message in [
            "Connection refused by 10.0.0.1",
            "no route to host",
            "network is unreachable",
            "broken pipe while writing to the channel",
            "no se pudo reutilizar el transporte SSH (sin transporte); conexión corta: fallo",
            "la conexión fue rechazada por el servidor",
        ] {
            assert_eq!(
                classify_probe_error(message),
                ProbeErrorClass::Network,
                "mensaje: {message}"
            );
        }
    }

    #[test]
    fn classifies_timeouts_before_network_errors() {
        for message in [
            "el sondeo de métricas superó el tiempo límite de 15 s",
            "la conexión SSH a example.com:22 superó el tiempo límite de 10 s",
            "Connection timed out",
            "request TIMEOUT",
        ] {
            assert_eq!(
                classify_probe_error(message),
                ProbeErrorClass::Timeout,
                "mensaje: {message}"
            );
        }
    }

    #[test]
    fn unknown_messages_are_other() {
        for message in ["", "algo raro pasó", "la salida remota no incluye ARKA_CPU"] {
            assert_eq!(classify_probe_error(message), ProbeErrorClass::Other, "mensaje: {message}");
        }
    }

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
                jump_host_id: None,
                shell_enabled: true,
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
    fn parses_linux_proc_payload() {
        // Shape emitted by the Linux branch: CPU from two /proc/stat reads,
        // memory from meminfo, comma-separated load and uptime in seconds.
        let output = b"ARKA_CPU=37.50\nARKA_MEM_TOTAL=17179869184\nARKA_MEM_USED=4294967296\nARKA_LOAD=0.52,0.41,0.38\nARKA_UPTIME=90061\n";
        let metrics = parse_remote_metrics(output, 42.0).unwrap();
        assert!((metrics.cpu_percent() - 37.5).abs() < f32::EPSILON);
        assert_eq!(metrics.memory_total_bytes(), 17_179_869_184);
        assert_eq!(metrics.memory_used_bytes(), 4_294_967_296);
        assert_eq!(metrics.load_average(), Some([0.52, 0.41, 0.38]));
        assert_eq!(metrics.uptime_seconds(), Some(90_061));
        assert!((metrics.latency_ms() - 42.0).abs() < f64::EPSILON);
        // Extended keys are optional: an older payload simply has none.
        assert!(metrics.per_core_cpu().is_empty());
        assert_eq!(metrics.disk_total_bytes(), None);
        assert_eq!(metrics.network_rx_bytes(), None);
        assert_eq!(metrics.network_rx_rate(), None);
        assert_eq!(metrics.network_tx_rate(), None);
        assert!(metrics.top_processes().is_empty());
    }

    #[test]
    fn parses_linux_extended_payload() {
        let output = b"ARKA_CPU=37.50\nARKA_MEM_TOTAL=17179869184\nARKA_MEM_USED=4294967296\nARKA_LOAD=0.52,0.41,0.38\nARKA_UPTIME=90061\nARKA_CORE0=12.50\nARKA_CORE1=80.00\nARKA_CORE2=0.00\nARKA_DISK_USED=107374182400\nARKA_DISK_TOTAL=1073741824000\nARKA_NET_RX=123456\nARKA_NET_TX=654321\n";
        let metrics = parse_remote_metrics(output, 42.0).expect("payload extendido de Linux");

        assert_eq!(metrics.per_core_cpu(), [12.5, 80.0, 0.0]);
        assert_eq!(metrics.disk_used_bytes(), Some(107_374_182_400));
        assert_eq!(metrics.disk_total_bytes(), Some(1_073_741_824_000));
        assert!((metrics.disk_percent().expect("disco presente") - 10.0).abs() < 0.01);
        assert_eq!(metrics.network_rx_bytes(), Some(123_456));
        assert_eq!(metrics.network_tx_bytes(), Some(654_321));
    }

    #[test]
    fn core_indices_are_sorted_and_malformed_ones_are_ignored() {
        // Out of order, with a non-numeric, a NaN and an out-of-range core:
        // each bad value is dropped individually, the sample still parses.
        let output = b"ARKA_CPU=10\nARKA_MEM_TOTAL=100\nARKA_MEM_USED=50\nARKA_CORE2=42.0\nARKA_CORE0=n/a\nARKA_CORE1=NaN\nARKA_CORE3=120.0\nARKA_CORE4=-1.0\n";
        let metrics =
            parse_remote_metrics(output, 1.0).expect("muestra válida pese a núcleos rotos");

        assert_eq!(metrics.per_core_cpu(), [42.0]);
    }

    #[test]
    fn disk_used_above_total_is_ignored_without_failing_the_sample() {
        let output = b"ARKA_CPU=10\nARKA_MEM_TOTAL=100\nARKA_MEM_USED=50\nARKA_DISK_USED=200\nARKA_DISK_TOTAL=100\n";
        let metrics =
            parse_remote_metrics(output, 1.0).expect("el disco inválido no rompe la muestra");

        assert_eq!(metrics.disk_used_bytes(), None);
        assert_eq!(metrics.disk_total_bytes(), None);
        assert_eq!(metrics.disk_percent(), None);
    }

    #[test]
    fn partial_disk_or_network_keys_are_ignored_individually() {
        let output = b"ARKA_CPU=10\nARKA_MEM_TOTAL=100\nARKA_MEM_USED=50\nARKA_DISK_TOTAL=n/a\nARKA_NET_RX=10\n";
        let metrics = parse_remote_metrics(output, 1.0).expect("las claves parciales se ignoran");

        assert_eq!(metrics.disk_used_bytes(), None);
        assert_eq!(metrics.disk_total_bytes(), None);
        assert_eq!(metrics.network_rx_bytes(), None);
        assert_eq!(metrics.network_tx_bytes(), None);
    }

    #[test]
    fn parses_darwin_payload() {
        // Same keys as Linux, values produced by the Darwin branch. Darwin does
        // not report per-core, disk or network totals today: they must be
        // absent instead of zero.
        let output = b"ARKA_CPU=13.63\nARKA_MEM_TOTAL=68719476736\nARKA_MEM_USED=11811160064\nARKA_LOAD=1.20,1.45,1.60\nARKA_UPTIME=10000\n";
        let metrics = parse_remote_metrics(output, 7.5).unwrap();
        assert!((metrics.cpu_percent() - 13.63).abs() < 0.01);
        assert_eq!(metrics.memory_total_bytes(), 68_719_476_736);
        assert_eq!(metrics.memory_used_bytes(), 11_811_160_064);
        assert_eq!(metrics.load_average(), Some([1.20, 1.45, 1.60]));
        assert_eq!(metrics.uptime_seconds(), Some(10_000));
        assert!(metrics.per_core_cpu().is_empty());
        assert_eq!(metrics.disk_total_bytes(), None);
        assert_eq!(metrics.network_tx_bytes(), None);
        assert_eq!(metrics.network_rx_rate(), None);
        assert_eq!(metrics.disk_read_rate(), None);
        assert!(metrics.top_processes().is_empty());
    }

    #[test]
    fn rejects_incomplete_remote_output() {
        let error = parse_remote_metrics(b"ARKA_CPU=1.0\n", 10.0).unwrap_err();
        assert!(error.to_string().contains("ARKA_MEM_TOTAL"));
    }

    #[test]
    fn rejects_unsupported_systems_with_a_clear_message() {
        let error = parse_remote_metrics(b"ARKA_UNSUPPORTED=FreeBSD\n", 10.0).unwrap_err();
        assert!(error.0.contains("FreeBSD"), "mensaje inesperado: {}", error.0);
        assert!(error.0.contains("no está soportado"), "mensaje inesperado: {}", error.0);
    }

    #[test]
    fn unsupported_without_an_os_name_is_still_clear() {
        let error = parse_remote_metrics(b"ARKA_UNSUPPORTED=\n", 10.0).unwrap_err();
        assert!(error.0.contains("desconocido"), "mensaje inesperado: {}", error.0);
        assert!(error.0.contains("no está soportado"), "mensaje inesperado: {}", error.0);
    }

    #[test]
    fn rejects_malformed_darwin_values_without_panicking() {
        // Garbage numbers, out-of-range CPU, NaN and used > total must all be
        // rejected by the parser or by `ServerMetrics`, never panic.
        for output in [
            "ARKA_CPU=n/a\nARKA_MEM_TOTAL=1\nARKA_MEM_USED=0\n",
            "ARKA_CPU=120\nARKA_MEM_TOTAL=1\nARKA_MEM_USED=0\n",
            "ARKA_CPU=NaN\nARKA_MEM_TOTAL=1\nARKA_MEM_USED=0\n",
            "ARKA_CPU=1\nARKA_MEM_TOTAL=18446744073709551616\nARKA_MEM_USED=0\n",
            "ARKA_CPU=1\nARKA_MEM_TOTAL=10\nARKA_MEM_USED=20\n",
            "ARKA_CPU=1\nARKA_MEM_USED=0\n",
        ] {
            let error = parse_remote_metrics(output.as_bytes(), 1.0)
                .expect_err("un valor inválido no puede producir métricas");
            assert!(!error.0.is_empty(), "el error debe explicar el problema");
        }
    }

    #[test]
    fn parses_linux_top_and_rates() {
        let output = b"ARKA_CPU=37.50\nARKA_MEM_TOTAL=17179869184\nARKA_MEM_USED=4294967296\nARKA_LOAD=0.52,0.41,0.38\nARKA_UPTIME=90061\nARKA_NET_RX=123456\nARKA_NET_TX=654321\nARKA_NET_RX_RATE=4096\nARKA_NET_TX_RATE=8192\nARKA_DISK_READ_RATE=1048576\nARKA_DISK_WRITE_RATE=2097152\nARKA_TOP=1\t0.50\tsystemd\nARKA_TOP=42\t87.30\tcargo build\n";
        let metrics = parse_remote_metrics(output, 42.0).expect("payload con top y tasas");

        assert_eq!(metrics.network_rx_rate(), Some(4_096));
        assert_eq!(metrics.network_tx_rate(), Some(8_192));
        assert_eq!(metrics.disk_read_rate(), Some(1_048_576));
        assert_eq!(metrics.disk_write_rate(), Some(2_097_152));
        assert_eq!(metrics.disk_read_rate_human().as_deref(), Some("1.0 MiB/s"));
        assert_eq!(metrics.top_processes().len(), 2);
        assert_eq!(metrics.top_processes()[0].pid(), 42, "ordenados por CPU descendente");
        assert_eq!(metrics.top_processes()[0].name(), "cargo build");
        assert_eq!(metrics.top_processes()[1].pid(), 1);
    }

    #[test]
    fn parses_nvidia_smi_first_gpu() {
        let snapshot = parse_nvidia_smi("45, 2048, 8192\n99, 0, 0\n").expect("GPU válida");

        assert!((snapshot.percent - 45.0).abs() < f32::EPSILON);
        assert_eq!(snapshot.memory_used_bytes, 2_048 * 1024 * 1024);
        assert_eq!(snapshot.memory_total_bytes, 8_192 * 1024 * 1024);
    }

    #[test]
    fn malformed_nvidia_smi_is_ignored() {
        for output in ["", "  \n", "[N/A], 1, 2\n", "120, 1, 2\n", "50, 3, 2\n", "50, n/a, 2\n"] {
            assert!(parse_nvidia_smi(output).is_none(), "salida inesperada: {output:?}");
        }
    }

    #[test]
    fn absent_nvidia_smi_binary_yields_none() {
        assert!(
            gpu_snapshot_from(std::path::Path::new("arka-nvidia-smi-absent")).is_none(),
            "un binario ausente no puede producir GPU"
        );
    }

    #[test]
    fn parses_remote_gpu_container_and_cgroup_memory() {
        let output = b"ARKA_CPU=10\nARKA_MEM_TOTAL=100\nARKA_MEM_USED=50\nARKA_GPU=73, 1024, 8192\nARKA_CONTAINER=docker\nARKA_CGROUP_MEM_USED=512\nARKA_CGROUP_MEM_TOTAL=2048\n";
        let metrics = parse_remote_metrics(output, 1.0).expect("payload con GPU y contenedor");

        assert_eq!(metrics.gpu_percent(), Some(73.0));
        assert_eq!(metrics.gpu_memory_used_bytes(), Some(1024 * 1024 * 1024));
        assert_eq!(metrics.gpu_memory_total_bytes(), Some(8 * 1024 * 1024 * 1024));
        assert_eq!(metrics.container(), Some("docker"));
        assert_eq!(metrics.container_memory_used_bytes(), Some(512));
        assert_eq!(metrics.container_memory_total_bytes(), Some(2_048));
        assert!(
            (metrics.container_memory_percent().expect("límite presente") - 25.0).abs()
                < f32::EPSILON
        );
    }

    #[test]
    fn invalid_remote_gpu_and_cgroup_values_are_omitted() {
        let output = b"ARKA_CPU=10\nARKA_MEM_TOTAL=100\nARKA_MEM_USED=50\nARKA_GPU=n/a, 1, 2\nARKA_CONTAINER=\nARKA_CGROUP_MEM_USED=4096\nARKA_CGROUP_MEM_TOTAL=2048\n";
        let metrics = parse_remote_metrics(output, 1.0).expect("la muestra base sigue válida");

        assert_eq!(metrics.gpu_percent(), None);
        assert_eq!(metrics.container(), None);
        assert_eq!(metrics.container_memory_used_bytes(), None);
        assert_eq!(metrics.container_memory_total_bytes(), None);
    }

    #[test]
    fn detects_containers_from_markers_and_cgroup_v2() {
        assert_eq!(detect_container_from(true, false, None, None).as_deref(), Some("docker"));
        assert_eq!(detect_container_from(false, true, None, None).as_deref(), Some("podman"));
        assert_eq!(
            detect_container_from(false, false, Some("/docker/abc"), Some("1073741824")).as_deref(),
            Some("cgroup v2")
        );
        assert_eq!(detect_container_from(false, false, Some("/"), Some("1073741824")), None);
        assert_eq!(detect_container_from(false, false, Some("/user.slice"), Some("max")), None);
        assert_eq!(detect_container_from(false, false, None, None), None);
    }

    #[test]
    fn malformed_top_entries_are_ignored_individually() {
        let output = b"ARKA_CPU=10\nARKA_MEM_TOTAL=100\nARKA_MEM_USED=50\nARKA_TOP=n/a\t5\troto\nARKA_TOP=2\tNaN\troto\nARKA_TOP=3\t101\troto\nARKA_TOP=4\t5\t\nARKA_TOP=5\t10\tvalido\n";
        let metrics =
            parse_remote_metrics(output, 1.0).expect("las entradas rotas no rompen la muestra");

        assert_eq!(metrics.top_processes().len(), 1);
        assert_eq!(metrics.top_processes()[0].pid(), 5);
        assert_eq!(metrics.top_processes()[0].name(), "valido");
    }

    #[test]
    fn remote_top_is_capped_at_five_processes() {
        let mut output = String::from("ARKA_CPU=10\nARKA_MEM_TOTAL=100\nARKA_MEM_USED=50\n");
        for pid in 1..=7 {
            output.push_str(&format!("ARKA_TOP={pid}\t{pid}.0\tproceso{pid}\n"));
        }
        let metrics = parse_remote_metrics(output.as_bytes(), 1.0).expect("muestra válida");

        assert_eq!(metrics.top_processes().len(), 5);
        assert_eq!(metrics.top_processes()[0].pid(), 7);
    }

    #[test]
    fn rates_are_parsed_independently() {
        let output = b"ARKA_CPU=10\nARKA_MEM_TOTAL=100\nARKA_MEM_USED=50\nARKA_NET_RX_RATE=n/a\nARKA_DISK_READ_RATE=1024\nARKA_DISK_WRITE_RATE=n/a\n";
        let metrics = parse_remote_metrics(output, 1.0).expect("tasas parciales");

        assert_eq!(metrics.network_rx_rate(), None);
        assert_eq!(metrics.network_tx_rate(), None);
        assert_eq!(metrics.disk_read_rate(), Some(1_024));
        assert_eq!(metrics.disk_write_rate(), None);
    }

    #[test]
    fn bytes_per_second_uses_the_elapsed_interval() {
        assert_eq!(bytes_per_second(2_048, 1_024, 2.0), 512);
        assert_eq!(bytes_per_second(1_024, 2_048, 2.0), 0, "un contador que baja no resta");
        assert_eq!(bytes_per_second(2_048, 1_024, 0.0), 0, "sin tiempo no hay tasa");
    }

    #[test]
    fn parses_diskstats_and_skips_loop_and_ram_devices() {
        // Fields: major minor name reads merged sectors_read ms writes merged
        // sectors_written ... Only fields 6 and 10 matter.
        let raw = "\
   8       0 sda 100 0 2048 10 50 0 4096 20 0 0 0 0 0 0 0 0 0
   8       1 sda1 90 0 1024 5 40 0 2048 10 0 0 0 0 0 0 0 0 0
   7       0 loop0 10 0 999 0 0 0 0 0 0 0 0 0 0 0 0 0 0
   1       0 ram0 5 0 777 0 5 0 777 0 0 0 0 0 0 0 0 0 0
";
        let counters = parse_diskstats(raw).expect("dispositivos físicos presentes");

        // (2048 + 1024) and (4096 + 2048) sectors, 512 bytes each.
        assert_eq!(counters.read_bytes, (2048 + 1024) * DISK_SECTOR_BYTES);
        assert_eq!(counters.written_bytes, (4096 + 2048) * DISK_SECTOR_BYTES);
    }

    #[test]
    fn malformed_diskstats_lines_are_skipped() {
        let raw = "\
   8 0 sda 1 2 3
   8 0 sdb 1 0 n/a 0 1 0 999 0
   8 0 sdc 1 0 100 0 1 0 200 0
";
        let counters = parse_diskstats(raw).expect("queda una línea válida");
        assert_eq!(counters.read_bytes, 100 * DISK_SECTOR_BYTES);
        assert_eq!(counters.written_bytes, 200 * DISK_SECTOR_BYTES);
    }

    #[test]
    fn diskstats_without_physical_devices_yields_none() {
        assert_eq!(parse_diskstats(""), None);
        assert_eq!(parse_diskstats("7 0 loop0 1 0 9 0 1 0 9 0\n1 0 ram0 1 0 9 0 1 0 9 0\n"), None);
    }

    #[test]
    fn diskstats_delta_between_polls_becomes_bytes_per_second() {
        let first = parse_diskstats("8 0 sda 0 0 100 0 0 0 200 0\n").expect("primera muestra");
        let second = parse_diskstats("8 0 sda 0 0 500 0 0 0 1000 0\n").expect("segunda muestra");

        // (500 - 100) sectors in two seconds.
        assert_eq!(
            bytes_per_second(second.read_bytes, first.read_bytes, 2.0),
            400 * DISK_SECTOR_BYTES / 2
        );
        assert_eq!(
            bytes_per_second(second.written_bytes, first.written_bytes, 2.0),
            800 * DISK_SECTOR_BYTES / 2
        );
    }

    #[test]
    fn local_probe_returns_a_valid_sample() {
        let mut state = LocalProbeState::new().expect("estado local de métricas");
        let metrics = probe_local(&mut state).unwrap();
        assert!((0.0..=100.0).contains(&metrics.cpu_percent()));
        assert!(metrics.memory_total_bytes() > 0);
        assert!(metrics.memory_used_bytes() <= metrics.memory_total_bytes());
        assert_eq!(metrics.latency_ms(), 0.0);
        // `sysinfo` always lists the cores it knows about; each value is valid.
        assert!(!metrics.per_core_cpu().is_empty(), "el sondeo local debe listar núcleos");
        assert!(metrics.per_core_cpu().iter().all(|value| (0.0..=100.0).contains(value)));
        if let (Some(used), Some(total)) = (metrics.disk_used_bytes(), metrics.disk_total_bytes()) {
            assert!(used <= total, "disco usado {used} > total {total}");
        }
        assert!(metrics.top_processes().len() <= 5);
        assert!(metrics.top_processes().iter().all(|process| {
            process.cpu_percent().is_finite() && (0.0..=100.0).contains(&process.cpu_percent())
        }));
    }

    /// Exercises the production script with fake `uname`/`top`/`vm_stat`/
    /// `sysctl`/`date` executables, so the shell formulas run for real without
    /// a Darwin host and without network.
    #[cfg(unix)]
    mod remote_script {
        use std::{
            fs,
            os::unix::fs::PermissionsExt,
            path::PathBuf,
            process::Command,
            sync::atomic::{AtomicU64, Ordering},
        };

        use super::super::{parse_remote_metrics, REMOTE_SCRIPT};

        static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

        /// Sandbox with mock commands; the script under test is the production
        /// one, so CPU sum/clamp, `vm_stat` page size and boottime are covered.
        struct Remote {
            dir: PathBuf,
            env: Vec<(&'static str, String)>,
        }

        impl Remote {
            fn new(os: &str) -> Self {
                let unique = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
                let dir = std::env::temp_dir()
                    .join(format!("arka-metrics-script-{}-{unique}", std::process::id()));
                fs::create_dir_all(&dir).expect("directorio de mocks del script");
                let remote = Self { dir, env: Vec::new() }
                    .var("ARKA_MOCK_NOW", "2000000")
                    .var("ARKA_MOCK_TOP", "")
                    .var("ARKA_MOCK_VM_STAT", "")
                    .var("ARKA_MOCK_MEMSIZE", "")
                    .var("ARKA_MOCK_LOADAVG", "")
                    .var("ARKA_MOCK_BOOTTIME", "");
                remote.write_exe("uname", &format!("printf '%s\\n' \"{os}\""));
                remote.write_exe("date", "printf '%s\\n' \"$ARKA_MOCK_NOW\"");
                remote.write_exe("top", "printf '%s\\n' \"$ARKA_MOCK_TOP\"");
                remote.write_exe("vm_stat", "printf '%s\\n' \"$ARKA_MOCK_VM_STAT\"");
                remote.write_exe(
                    "sysctl",
                    "case \"$2\" in\nhw.memsize) printf '%s\\n' \"$ARKA_MOCK_MEMSIZE\" ;;\nvm.loadavg) printf '%s\\n' \"$ARKA_MOCK_LOADAVG\" ;;\nkern.boottime) printf '%s\\n' \"$ARKA_MOCK_BOOTTIME\" ;;\nesac",
                );
                remote
            }

            fn var(mut self, key: &'static str, value: impl Into<String>) -> Self {
                self.env.push((key, value.into()));
                self
            }

            fn top(self, output: &str) -> Self {
                self.var("ARKA_MOCK_TOP", output)
            }

            fn vm_stat(self, output: &str) -> Self {
                self.var("ARKA_MOCK_VM_STAT", output)
            }

            fn memsize(self, bytes: u64) -> Self {
                self.var("ARKA_MOCK_MEMSIZE", bytes.to_string())
            }

            fn loadavg(self, raw: &str) -> Self {
                self.var("ARKA_MOCK_LOADAVG", raw)
            }

            fn boottime(self, raw: &str) -> Self {
                self.var("ARKA_MOCK_BOOTTIME", raw)
            }

            fn write_exe(&self, name: &str, body: &str) {
                let path = self.dir.join(name);
                fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("mock del script");
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
                    .expect("permisos del mock");
            }

            fn run(&self) -> (String, i32) {
                let mut command = Command::new("/bin/sh");
                command
                    .arg("-c")
                    .arg(REMOTE_SCRIPT)
                    .env("PATH", format!("{}:/usr/bin:/bin", self.dir.display()));
                for (key, value) in &self.env {
                    command.env(key, value);
                }
                let output = command.output().expect("el script de métricas se ejecuta con sh");
                (
                    String::from_utf8_lossy(&output.stdout).into_owned(),
                    output.status.code().unwrap_or(-1),
                )
            }
        }

        impl Drop for Remote {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.dir);
            }
        }

        const DARWIN_TOP: &str = "CPU usage: 4.54% user, 9.09% sys, 86.36% idle";
        const DARWIN_VM_STAT: &str = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\nPages free:                              262144.\nPages active:                            524288.\nPages inactive:                          262144.\nPages speculative:                        32768.\nPages wired down:                        131072.\nPages purgeable:                          16384.\nPages occupied by compressor:             65536.";
        const DARWIN_LOADAVG: &str = "{ 1.20 1.45 1.60 }";
        const DARWIN_BOOTTIME: &str = "{ sec = 1990000, usec = 0 } Wed Dec 10 10:00:00 2025";

        fn darwin() -> Remote {
            Remote::new("Darwin")
                .top(DARWIN_TOP)
                .vm_stat(DARWIN_VM_STAT)
                .memsize(68_719_476_736)
                .loadavg(DARWIN_LOADAVG)
                .boottime(DARWIN_BOOTTIME)
        }

        #[test]
        fn darwin_script_reports_cpu_memory_load_and_uptime() {
            let (stdout, code) = darwin().run();
            assert_eq!(code, 0, "el script debe terminar bien: {stdout}");

            let metrics = parse_remote_metrics(stdout.as_bytes(), 5.0).expect("métricas de Darwin");

            // 4.54 + 9.09
            assert!((metrics.cpu_percent() - 13.63).abs() < 0.01, "cpu: {}", metrics.cpu_percent());
            assert_eq!(metrics.memory_total_bytes(), 68_719_476_736);
            // (524288 active + 131072 wired + 65536 compressor) * 16384
            assert_eq!(metrics.memory_used_bytes(), 11_811_160_064);
            assert_eq!(metrics.load_average(), Some([1.20, 1.45, 1.60]));
            // now 2000000 - boot 1990000
            assert_eq!(metrics.uptime_seconds(), Some(10_000));
        }

        #[test]
        fn darwin_script_clamps_the_cpu_sum_to_one_hundred() {
            let (stdout, code) =
                darwin().top("CPU usage: 60.00% user, 60.00% sys, 0.00% idle").run();
            assert_eq!(code, 0, "el script debe terminar bien: {stdout}");

            let metrics = parse_remote_metrics(stdout.as_bytes(), 5.0).expect("cpu acotada");
            assert!((metrics.cpu_percent() - 100.0).abs() < f32::EPSILON);
        }

        #[test]
        fn darwin_script_falls_back_when_compressor_stats_are_missing() {
            let vm_stat = "Mach Virtual Memory Statistics: (page size of 4096 bytes)\nPages free:                              1000.\nPages active:                            5000.\nPages inactive:                          2000.\nPages wired down:                         500.";
            let (stdout, code) = darwin().vm_stat(vm_stat).memsize(20_971_520).run();
            assert_eq!(code, 0, "el script debe terminar bien: {stdout}");

            let metrics =
                parse_remote_metrics(stdout.as_bytes(), 5.0).expect("memoria por diferencia");
            // 20971520 - (1000 free + 2000 inactive) * 4096
            assert_eq!(metrics.memory_used_bytes(), 8_683_520);
        }

        #[test]
        fn darwin_script_reports_missing_memory_instead_of_zero() {
            let remote = darwin();
            remote.write_exe("vm_stat", "exit 1");
            let (stdout, code) = remote.run();
            assert_eq!(code, 0, "un vm_stat roto no debe romper el script: {stdout}");
            assert!(!stdout.contains("ARKA_MEM_USED="), "no debe inventar memoria: {stdout}");

            let error = parse_remote_metrics(stdout.as_bytes(), 5.0)
                .expect_err("sin vm_stat no hay memoria");
            assert!(error.0.contains("ARKA_MEM_USED"), "mensaje inesperado: {}", error.0);
        }

        #[test]
        fn unsupported_system_reports_the_os_and_exits_zero() {
            let (stdout, code) = Remote::new("FreeBSD").run();
            assert_eq!(code, 0, "un sistema no soportado no es un fallo: {stdout}");
            assert!(stdout.contains("ARKA_UNSUPPORTED=FreeBSD"), "salida: {stdout}");

            let error = parse_remote_metrics(stdout.as_bytes(), 5.0)
                .expect_err("el sistema no soportado se explica");
            assert!(error.0.contains("FreeBSD"), "mensaje inesperado: {}", error.0);
            assert!(error.0.contains("no está soportado"), "mensaje inesperado: {}", error.0);
        }

        #[cfg(target_os = "linux")]
        #[test]
        fn linux_branch_keeps_reading_proc() {
            let output = Command::new("/bin/sh")
                .arg("-c")
                .arg(REMOTE_SCRIPT)
                .output()
                .expect("sh disponible");
            assert!(output.status.success(), "el script Linux debe terminar bien");
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(stdout.contains("ARKA_CPU="), "salida: {stdout}");
            assert!(stdout.contains("ARKA_CORE0="), "salida: {stdout}");
            assert!(stdout.contains("ARKA_DISK_TOTAL="), "salida: {stdout}");
            assert!(stdout.contains("ARKA_DISK_READ_RATE="), "salida: {stdout}");
            assert!(stdout.contains("ARKA_NET_RX_RATE="), "salida: {stdout}");
            assert!(stdout.contains("ARKA_TOP="), "salida: {stdout}");

            let metrics = parse_remote_metrics(&output.stdout, 1.0).expect("métricas de /proc");
            assert!(metrics.memory_total_bytes() > 0);
            assert!(!metrics.per_core_cpu().is_empty(), "Linux debe reportar núcleos");
            assert!(metrics.disk_total_bytes().is_some_and(|total| total > 0));
            assert!(!metrics.top_processes().is_empty(), "Linux debe reportar procesos");
            assert!(metrics.top_processes().len() <= 5);
        }
    }
}
