use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Errors raised while validating a metrics sample.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum MetricsError {
    #[error("el uso de CPU debe estar entre 0 y 100")]
    InvalidCpu,
    #[error("la memoria usada no puede superar la memoria total")]
    InvalidMemory,
    #[error("la latencia no puede ser negativa")]
    InvalidLatency,
    #[error("la carga media contiene valores no finitos")]
    InvalidLoadAverage,
    #[error("el uso de CPU por núcleo debe estar entre 0 y 100")]
    InvalidPerCoreCpu,
    #[error("el disco usado no puede superar el disco total")]
    InvalidDisk,
    #[error("se admiten como máximo 5 procesos en la lista")]
    TooManyProcesses,
    #[error("el uso de CPU de un proceso debe estar entre 0 y 100")]
    InvalidProcessCpu,
    #[error("el uso de GPU debe estar entre 0 y 100")]
    InvalidGpu,
    #[error("la memoria usada de la GPU no puede superar la memoria total")]
    InvalidGpuMemory,
    #[error("la memoria usada del contenedor no puede superar su límite")]
    InvalidContainerMemory,
}

/// One entry of the remote/local "top processes" list.
///
/// `cpu_percent` is a snapshot of the process CPU usage, already normalized to
/// `0..=100` by the probe (some platforms report >100 for multi-threaded
/// processes, so the adapter clamps instead of failing the whole sample).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TopProcess {
    pid: u32,
    name: String,
    cpu_percent: f32,
}

impl TopProcess {
    pub fn new(pid: u32, name: impl Into<String>, cpu_percent: f32) -> Result<Self, MetricsError> {
        if !cpu_percent.is_finite() || !(0.0..=100.0).contains(&cpu_percent) {
            return Err(MetricsError::InvalidProcessCpu);
        }
        Ok(Self { pid, name: name.into(), cpu_percent })
    }

    #[must_use]
    pub const fn pid(&self) -> u32 {
        self.pid
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[must_use]
    pub const fn cpu_percent(&self) -> f32 {
        self.cpu_percent
    }
}

/// Immutable health sample for a machine.
///
/// Used both for local shells (`sysinfo`) and remote hosts (a small
/// `/proc` based probe executed over SSH), so the UI has a single shape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerMetrics {
    cpu_percent: f32,
    memory_used_bytes: u64,
    memory_total_bytes: u64,
    load_average: Option<[f64; 3]>,
    uptime_seconds: Option<u64>,
    latency_ms: f64,
    captured_at: DateTime<Utc>,
    /// Usage per logical core, in the same order the probe reported it.
    /// Empty when the target does not expose per-core data.
    #[serde(default)]
    per_core_cpu: Vec<f32>,
    /// Root filesystem usage, when the target reports it.
    #[serde(default)]
    disk_used_bytes: Option<u64>,
    #[serde(default)]
    disk_total_bytes: Option<u64>,
    /// Cumulative counters since boot, summed across non-loopback interfaces.
    #[serde(default)]
    network_rx_bytes: Option<u64>,
    #[serde(default)]
    network_tx_bytes: Option<u64>,
    /// Network throughput in bytes per second, derived from two consecutive
    /// samples of the cumulative counters. `None` on the first sample or when
    /// the target does not expose the counters.
    #[serde(default)]
    network_rx_rate: Option<u64>,
    #[serde(default)]
    network_tx_rate: Option<u64>,
    /// Disk throughput in bytes per second. `None` when the target does not
    /// expose I/O counters (Darwin/BSD remote probes omit them).
    #[serde(default)]
    disk_read_rate: Option<u64>,
    #[serde(default)]
    disk_write_rate: Option<u64>,
    /// Busiest processes, sorted by CPU descending and capped at 5. Empty when
    /// the target does not report process data.
    #[serde(default)]
    top_processes: Vec<TopProcess>,
    /// NVIDIA GPU utilization, when `nvidia-smi` is available and reported a
    /// usable value. `None` means the target does not expose GPU data; it is
    /// never invented.
    #[serde(default)]
    gpu_percent: Option<f32>,
    #[serde(default)]
    gpu_memory_used_bytes: Option<u64>,
    #[serde(default)]
    gpu_memory_total_bytes: Option<u64>,
    /// Container/runtime name when the sample comes from inside one
    /// (`docker`, `podman` or `cgroup v2`). `None` for a plain host.
    #[serde(default)]
    container: Option<String>,
    /// Container memory usage and limit, when a cgroup v2 limit is readable.
    #[serde(default)]
    container_memory_used_bytes: Option<u64>,
    #[serde(default)]
    container_memory_total_bytes: Option<u64>,
}

impl ServerMetrics {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cpu_percent: f32,
        memory_used_bytes: u64,
        memory_total_bytes: u64,
        load_average: Option<[f64; 3]>,
        uptime_seconds: Option<u64>,
        latency_ms: f64,
        captured_at: DateTime<Utc>,
    ) -> Result<Self, MetricsError> {
        if !cpu_percent.is_finite() || !(0.0..=100.0).contains(&cpu_percent) {
            return Err(MetricsError::InvalidCpu);
        }
        if memory_used_bytes > memory_total_bytes {
            return Err(MetricsError::InvalidMemory);
        }
        if !latency_ms.is_finite() || latency_ms < 0.0 {
            return Err(MetricsError::InvalidLatency);
        }
        if let Some(load) = load_average {
            if load.iter().any(|value| !value.is_finite() || *value < 0.0) {
                return Err(MetricsError::InvalidLoadAverage);
            }
        }
        Ok(Self {
            cpu_percent,
            memory_used_bytes,
            memory_total_bytes,
            load_average,
            uptime_seconds,
            latency_ms,
            captured_at,
            per_core_cpu: Vec::new(),
            disk_used_bytes: None,
            disk_total_bytes: None,
            network_rx_bytes: None,
            network_tx_bytes: None,
            network_rx_rate: None,
            network_tx_rate: None,
            disk_read_rate: None,
            disk_write_rate: None,
            top_processes: Vec::new(),
            gpu_percent: None,
            gpu_memory_used_bytes: None,
            gpu_memory_total_bytes: None,
            container: None,
            container_memory_used_bytes: None,
            container_memory_total_bytes: None,
        })
    }

    /// Adds per-core CPU usage. An empty vector means "not reported" and is
    /// accepted, so callers can pass a probe result unchanged.
    pub fn with_per_core_cpu(mut self, per_core_cpu: Vec<f32>) -> Result<Self, MetricsError> {
        if per_core_cpu.iter().any(|value| !value.is_finite() || !(0.0..=100.0).contains(value)) {
            return Err(MetricsError::InvalidPerCoreCpu);
        }
        self.per_core_cpu = per_core_cpu;
        Ok(self)
    }

    /// Adds root filesystem usage. `used_bytes > total_bytes` is rejected.
    pub fn with_disk_usage(
        mut self,
        used_bytes: u64,
        total_bytes: u64,
    ) -> Result<Self, MetricsError> {
        if used_bytes > total_bytes {
            return Err(MetricsError::InvalidDisk);
        }
        self.disk_used_bytes = Some(used_bytes);
        self.disk_total_bytes = Some(total_bytes);
        Ok(self)
    }

    /// Adds cumulative network counters (bytes since boot, both directions).
    #[must_use]
    pub fn with_network_totals(mut self, rx_bytes: u64, tx_bytes: u64) -> Self {
        self.network_rx_bytes = Some(rx_bytes);
        self.network_tx_bytes = Some(tx_bytes);
        self
    }

    /// Adds throughput rates in bytes per second. Every direction is optional
    /// because a probe may know network but not disk counters (or vice versa).
    #[must_use]
    pub fn with_rates(
        mut self,
        network_rx_rate: Option<u64>,
        network_tx_rate: Option<u64>,
        disk_read_rate: Option<u64>,
        disk_write_rate: Option<u64>,
    ) -> Self {
        self.network_rx_rate = network_rx_rate;
        self.network_tx_rate = network_tx_rate;
        self.disk_read_rate = disk_read_rate;
        self.disk_write_rate = disk_write_rate;
        self
    }

    /// Adds the busiest processes. At most 5 entries; an empty list means the
    /// target does not report process data.
    pub fn with_top_processes(mut self, processes: Vec<TopProcess>) -> Result<Self, MetricsError> {
        if processes.len() > 5 {
            return Err(MetricsError::TooManyProcesses);
        }
        self.top_processes = processes;
        Ok(self)
    }

    /// Adds NVIDIA GPU utilization and memory. `memory.used` above
    /// `memory.total` is rejected; a target without `nvidia-smi` simply never
    /// calls this method and the fields stay `None`.
    pub fn with_gpu(
        mut self,
        percent: f32,
        memory_used_bytes: u64,
        memory_total_bytes: u64,
    ) -> Result<Self, MetricsError> {
        if !percent.is_finite() || !(0.0..=100.0).contains(&percent) {
            return Err(MetricsError::InvalidGpu);
        }
        if memory_used_bytes > memory_total_bytes {
            return Err(MetricsError::InvalidGpuMemory);
        }
        self.gpu_percent = Some(percent);
        self.gpu_memory_used_bytes = Some(memory_used_bytes);
        self.gpu_memory_total_bytes = Some(memory_total_bytes);
        Ok(self)
    }

    /// Marks the sample as taken inside a container. Blank names are ignored so
    /// the UI never shows an empty chip.
    #[must_use]
    pub fn with_container(mut self, container: impl Into<String>) -> Self {
        let container = container.into();
        if !container.trim().is_empty() {
            self.container = Some(container);
        }
        self
    }

    /// Adds the container memory usage and limit read from cgroup v2. A limit
    /// of zero or a used value above it is rejected instead of showing a bogus
    /// percentage.
    pub fn with_container_memory(
        mut self,
        used_bytes: u64,
        total_bytes: u64,
    ) -> Result<Self, MetricsError> {
        if total_bytes == 0 || used_bytes > total_bytes {
            return Err(MetricsError::InvalidContainerMemory);
        }
        self.container_memory_used_bytes = Some(used_bytes);
        self.container_memory_total_bytes = Some(total_bytes);
        Ok(self)
    }

    #[must_use]
    pub const fn cpu_percent(&self) -> f32 {
        self.cpu_percent
    }

    #[must_use]
    pub const fn memory_used_bytes(&self) -> u64 {
        self.memory_used_bytes
    }

    #[must_use]
    pub const fn memory_total_bytes(&self) -> u64 {
        self.memory_total_bytes
    }

    #[must_use]
    pub fn memory_percent(&self) -> f32 {
        if self.memory_total_bytes == 0 {
            0.0
        } else {
            (self.memory_used_bytes as f64 / self.memory_total_bytes as f64 * 100.0) as f32
        }
    }

    #[must_use]
    pub const fn load_average(&self) -> Option<[f64; 3]> {
        self.load_average
    }

    #[must_use]
    pub const fn uptime_seconds(&self) -> Option<u64> {
        self.uptime_seconds
    }

    #[must_use]
    pub const fn latency_ms(&self) -> f64 {
        self.latency_ms
    }

    #[must_use]
    pub const fn captured_at(&self) -> DateTime<Utc> {
        self.captured_at
    }

    /// Usage per logical core; empty when the target does not report it.
    #[must_use]
    pub fn per_core_cpu(&self) -> &[f32] {
        &self.per_core_cpu
    }

    #[must_use]
    pub const fn disk_used_bytes(&self) -> Option<u64> {
        self.disk_used_bytes
    }

    #[must_use]
    pub const fn disk_total_bytes(&self) -> Option<u64> {
        self.disk_total_bytes
    }

    /// Root filesystem usage percentage, when a disk sample is present.
    #[must_use]
    pub fn disk_percent(&self) -> Option<f32> {
        let total = self.disk_total_bytes?;
        let used = self.disk_used_bytes?;
        if total == 0 {
            Some(0.0)
        } else {
            Some((used as f64 / total as f64 * 100.0) as f32)
        }
    }

    #[must_use]
    pub fn disk_used_human(&self) -> Option<String> {
        self.disk_used_bytes.map(human_bytes)
    }

    #[must_use]
    pub fn disk_total_human(&self) -> Option<String> {
        self.disk_total_bytes.map(human_bytes)
    }

    /// Cumulative received bytes, when the target reports network totals.
    #[must_use]
    pub const fn network_rx_bytes(&self) -> Option<u64> {
        self.network_rx_bytes
    }

    /// Cumulative transmitted bytes, when the target reports network totals.
    #[must_use]
    pub const fn network_tx_bytes(&self) -> Option<u64> {
        self.network_tx_bytes
    }

    #[must_use]
    pub fn network_rx_human(&self) -> Option<String> {
        self.network_rx_bytes.map(human_bytes)
    }

    #[must_use]
    pub fn network_tx_human(&self) -> Option<String> {
        self.network_tx_bytes.map(human_bytes)
    }

    /// Received bytes per second, when two consecutive samples were available.
    #[must_use]
    pub const fn network_rx_rate(&self) -> Option<u64> {
        self.network_rx_rate
    }

    /// Transmitted bytes per second, when two consecutive samples were available.
    #[must_use]
    pub const fn network_tx_rate(&self) -> Option<u64> {
        self.network_tx_rate
    }

    /// Disk read throughput in bytes per second, when the target reports it.
    #[must_use]
    pub const fn disk_read_rate(&self) -> Option<u64> {
        self.disk_read_rate
    }

    /// Disk write throughput in bytes per second, when the target reports it.
    #[must_use]
    pub const fn disk_write_rate(&self) -> Option<u64> {
        self.disk_write_rate
    }

    #[must_use]
    pub fn network_rx_rate_human(&self) -> Option<String> {
        self.network_rx_rate.map(human_rate)
    }

    #[must_use]
    pub fn network_tx_rate_human(&self) -> Option<String> {
        self.network_tx_rate.map(human_rate)
    }

    #[must_use]
    pub fn disk_read_rate_human(&self) -> Option<String> {
        self.disk_read_rate.map(human_rate)
    }

    #[must_use]
    pub fn disk_write_rate_human(&self) -> Option<String> {
        self.disk_write_rate.map(human_rate)
    }

    /// Busiest processes sorted by CPU descending; empty when unknown.
    #[must_use]
    pub fn top_processes(&self) -> &[TopProcess] {
        &self.top_processes
    }

    /// GPU utilization percentage, when `nvidia-smi` reported it.
    #[must_use]
    pub const fn gpu_percent(&self) -> Option<f32> {
        self.gpu_percent
    }

    #[must_use]
    pub const fn gpu_memory_used_bytes(&self) -> Option<u64> {
        self.gpu_memory_used_bytes
    }

    #[must_use]
    pub const fn gpu_memory_total_bytes(&self) -> Option<u64> {
        self.gpu_memory_total_bytes
    }

    #[must_use]
    pub fn gpu_memory_used_human(&self) -> Option<String> {
        self.gpu_memory_used_bytes.map(human_bytes)
    }

    #[must_use]
    pub fn gpu_memory_total_human(&self) -> Option<String> {
        self.gpu_memory_total_bytes.map(human_bytes)
    }

    /// Container runtime name, when the sample comes from inside one.
    #[must_use]
    pub fn container(&self) -> Option<&str> {
        self.container.as_deref()
    }

    #[must_use]
    pub const fn container_memory_used_bytes(&self) -> Option<u64> {
        self.container_memory_used_bytes
    }

    #[must_use]
    pub const fn container_memory_total_bytes(&self) -> Option<u64> {
        self.container_memory_total_bytes
    }

    /// Container memory percentage, when a cgroup v2 limit is known.
    #[must_use]
    pub fn container_memory_percent(&self) -> Option<f32> {
        let total = self.container_memory_total_bytes?;
        let used = self.container_memory_used_bytes?;
        if total == 0 {
            return None;
        }
        Some((used as f64 / total as f64 * 100.0) as f32)
    }

    #[must_use]
    pub fn memory_used_human(&self) -> String {
        human_bytes(self.memory_used_bytes)
    }

    #[must_use]
    pub fn memory_total_human(&self) -> String {
        human_bytes(self.memory_total_bytes)
    }

    #[must_use]
    pub fn uptime_human(&self) -> String {
        match self.uptime_seconds {
            None => "—".into(),
            Some(seconds) => {
                let days = seconds / 86_400;
                let hours = (seconds % 86_400) / 3_600;
                let minutes = (seconds % 3_600) / 60;
                if days > 0 {
                    format!("{days}d {hours}h")
                } else if hours > 0 {
                    format!("{hours}h {minutes}m")
                } else {
                    format!("{minutes}m")
                }
            }
        }
    }
}

#[must_use]
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} {}", bytes, UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Formats a throughput in bytes per second with binary units and one decimal
/// (`512 B/s`, `1.5 KiB/s`, `2.0 MiB/s`).
#[must_use]
pub fn human_rate(bytes_per_second: u64) -> String {
    format!("{}/s", human_bytes(bytes_per_second))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_700_000_000, 0).expect("valid timestamp")
    }

    #[test]
    fn accepts_a_valid_sample() {
        let metrics = ServerMetrics::new(
            42.5,
            4 * 1024 * 1024 * 1024,
            16 * 1024 * 1024 * 1024,
            Some([0.5, 0.4, 0.3]),
            Some(90_061),
            23.4,
            now(),
        )
        .unwrap();

        assert!((metrics.memory_percent() - 25.0).abs() < f32::EPSILON);
        assert_eq!(metrics.memory_used_human(), "4.0 GiB");
        assert_eq!(metrics.uptime_human(), "1d 1h");
    }

    #[test]
    fn rejects_invalid_cpu() {
        assert_eq!(
            ServerMetrics::new(101.0, 0, 0, None, None, 1.0, now()),
            Err(MetricsError::InvalidCpu)
        );
        assert_eq!(
            ServerMetrics::new(f32::NAN, 0, 0, None, None, 1.0, now()),
            Err(MetricsError::InvalidCpu)
        );
    }

    #[test]
    fn rejects_used_memory_above_total() {
        assert_eq!(
            ServerMetrics::new(10.0, 2, 1, None, None, 1.0, now()),
            Err(MetricsError::InvalidMemory)
        );
    }

    #[test]
    fn rejects_negative_latency() {
        assert_eq!(
            ServerMetrics::new(10.0, 1, 2, None, None, -1.0, now()),
            Err(MetricsError::InvalidLatency)
        );
    }

    #[test]
    fn formats_bytes() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(1024), "1.0 KiB");
        assert_eq!(human_bytes(1024 * 1024), "1.0 MiB");
    }

    fn base() -> ServerMetrics {
        ServerMetrics::new(10.0, 1, 2, None, None, 1.0, now()).expect("muestra base válida")
    }

    #[test]
    fn extended_fields_default_to_absent() {
        let metrics = base();

        assert!(metrics.per_core_cpu().is_empty());
        assert_eq!(metrics.disk_used_bytes(), None);
        assert_eq!(metrics.disk_total_bytes(), None);
        assert_eq!(metrics.disk_percent(), None);
        assert_eq!(metrics.network_rx_bytes(), None);
        assert_eq!(metrics.network_tx_bytes(), None);
        assert_eq!(metrics.gpu_percent(), None);
        assert_eq!(metrics.gpu_memory_used_bytes(), None);
        assert_eq!(metrics.gpu_memory_total_bytes(), None);
        assert_eq!(metrics.container(), None);
        assert_eq!(metrics.container_memory_used_bytes(), None);
        assert_eq!(metrics.container_memory_total_bytes(), None);
    }

    #[test]
    fn accepts_per_core_disk_and_network() {
        let metrics = base()
            .with_per_core_cpu(vec![12.5, 80.0, 0.0])
            .expect("núcleos válidos")
            .with_disk_usage(40, 100)
            .expect("disco válido")
            .with_network_totals(1_024, 2_048);

        assert_eq!(metrics.per_core_cpu(), [12.5, 80.0, 0.0]);
        assert_eq!(metrics.disk_used_bytes(), Some(40));
        assert_eq!(metrics.disk_total_bytes(), Some(100));
        assert!((metrics.disk_percent().expect("disco presente") - 40.0).abs() < f32::EPSILON);
        assert_eq!(metrics.network_rx_bytes(), Some(1_024));
        assert_eq!(metrics.network_tx_bytes(), Some(2_048));
    }

    #[test]
    fn accepts_empty_per_core() {
        let metrics = base().with_per_core_cpu(Vec::new()).expect("sin núcleos es válido");

        assert!(metrics.per_core_cpu().is_empty());
    }

    #[test]
    fn rejects_invalid_per_core_cpu() {
        assert_eq!(
            base().with_per_core_cpu(vec![50.0, 101.0]),
            Err(MetricsError::InvalidPerCoreCpu)
        );
        assert_eq!(base().with_per_core_cpu(vec![f32::NAN]), Err(MetricsError::InvalidPerCoreCpu));
        assert_eq!(base().with_per_core_cpu(vec![-1.0]), Err(MetricsError::InvalidPerCoreCpu));
    }

    #[test]
    fn rejects_disk_used_above_total() {
        assert_eq!(base().with_disk_usage(101, 100), Err(MetricsError::InvalidDisk));
    }

    #[test]
    fn rates_default_to_absent() {
        let metrics = base();

        assert_eq!(metrics.network_rx_rate(), None);
        assert_eq!(metrics.network_tx_rate(), None);
        assert_eq!(metrics.disk_read_rate(), None);
        assert_eq!(metrics.disk_write_rate(), None);
        assert_eq!(metrics.network_rx_rate_human(), None);
    }

    #[test]
    fn accepts_network_and_disk_rates() {
        let metrics = base().with_rates(Some(1_024), Some(2_048), Some(4_096), Some(8_192));

        assert_eq!(metrics.network_rx_rate(), Some(1_024));
        assert_eq!(metrics.network_tx_rate(), Some(2_048));
        assert_eq!(metrics.disk_read_rate(), Some(4_096));
        assert_eq!(metrics.disk_write_rate(), Some(8_192));
        assert_eq!(metrics.network_rx_rate_human().as_deref(), Some("1.0 KiB/s"));
        assert_eq!(metrics.disk_write_rate_human().as_deref(), Some("8.0 KiB/s"));
    }

    #[test]
    fn rates_can_be_partial() {
        let metrics = base().with_rates(Some(10), None, None, Some(20));

        assert_eq!(metrics.network_rx_rate(), Some(10));
        assert_eq!(metrics.network_tx_rate(), None);
        assert_eq!(metrics.disk_read_rate(), None);
        assert_eq!(metrics.disk_write_rate(), Some(20));
        assert_eq!(metrics.network_tx_rate_human(), None);
    }

    #[test]
    fn accepts_a_top_process_list() {
        let processes = vec![
            TopProcess::new(1, "systemd", 1.5).expect("proceso válido"),
            TopProcess::new(42, "cargo", 87.0).expect("proceso válido"),
        ];
        let metrics = base().with_top_processes(processes).expect("lista válida");

        assert_eq!(metrics.top_processes().len(), 2);
        assert_eq!(metrics.top_processes()[0].pid(), 1);
        assert_eq!(metrics.top_processes()[0].name(), "systemd");
        assert!((metrics.top_processes()[1].cpu_percent() - 87.0).abs() < f32::EPSILON);
    }

    #[test]
    fn accepts_an_empty_top_process_list() {
        let metrics = base().with_top_processes(Vec::new()).expect("sin procesos es válido");

        assert!(metrics.top_processes().is_empty());
    }

    #[test]
    fn rejects_more_than_five_top_processes() {
        let processes: Vec<TopProcess> =
            (0..6).map(|pid| TopProcess::new(pid, "proceso", 1.0).expect("válido")).collect();

        assert_eq!(base().with_top_processes(processes), Err(MetricsError::TooManyProcesses));
    }

    #[test]
    fn rejects_non_finite_or_out_of_range_process_cpu() {
        assert_eq!(TopProcess::new(1, "uno", f32::NAN), Err(MetricsError::InvalidProcessCpu));
        assert_eq!(TopProcess::new(1, "uno", 101.0), Err(MetricsError::InvalidProcessCpu));
        assert_eq!(TopProcess::new(1, "uno", -1.0), Err(MetricsError::InvalidProcessCpu));
    }

    #[test]
    fn accepts_a_gpu_sample() {
        let metrics =
            base().with_gpu(73.5, 2 * 1024 * 1024 * 1024, 8 * 1024 * 1024 * 1024).unwrap();

        assert_eq!(metrics.gpu_percent(), Some(73.5));
        assert_eq!(metrics.gpu_memory_used_bytes(), Some(2 * 1024 * 1024 * 1024));
        assert_eq!(metrics.gpu_memory_total_bytes(), Some(8 * 1024 * 1024 * 1024));
        assert_eq!(metrics.gpu_memory_used_human().as_deref(), Some("2.0 GiB"));
        assert_eq!(metrics.gpu_memory_total_human().as_deref(), Some("8.0 GiB"));
    }

    #[test]
    fn rejects_invalid_gpu_values() {
        assert_eq!(base().with_gpu(101.0, 1, 2), Err(MetricsError::InvalidGpu));
        assert_eq!(base().with_gpu(f32::NAN, 1, 2), Err(MetricsError::InvalidGpu));
        assert_eq!(base().with_gpu(-1.0, 1, 2), Err(MetricsError::InvalidGpu));
    }

    #[test]
    fn rejects_gpu_memory_used_above_total() {
        assert_eq!(base().with_gpu(50.0, 3, 2), Err(MetricsError::InvalidGpuMemory));
    }

    #[test]
    fn accepts_a_container_name_and_ignores_blank_ones() {
        assert_eq!(base().with_container("docker").container(), Some("docker"));
        assert_eq!(base().with_container("   ").container(), None);
    }

    #[test]
    fn accepts_container_memory_within_its_limit() {
        let metrics = base().with_container_memory(512, 2_048).expect("límite válido");

        assert_eq!(metrics.container_memory_used_bytes(), Some(512));
        assert_eq!(metrics.container_memory_total_bytes(), Some(2_048));
        assert!(
            (metrics.container_memory_percent().expect("límite presente") - 25.0).abs()
                < f32::EPSILON
        );
    }

    #[test]
    fn rejects_invalid_container_memory() {
        assert_eq!(base().with_container_memory(1, 0), Err(MetricsError::InvalidContainerMemory));
        assert_eq!(base().with_container_memory(3, 2), Err(MetricsError::InvalidContainerMemory));
    }

    /// Minimal map deserializer used to prove that the new optional fields
    /// default when the serialized map omits them, without pulling
    /// `serde_json` into this crate.
    mod defaults {
        use serde::{
            de::{
                value::{Error as ValueError, MapDeserializer},
                IntoDeserializer,
            },
            forward_to_deserialize_any, Deserialize, Deserializer,
        };

        use super::*;

        enum Value {
            F32(f32),
            F64(f64),
            U64(u64),
            Str(&'static str),
        }

        struct ValueDeserializer(Value);

        impl<'de> Deserializer<'de> for ValueDeserializer {
            type Error = ValueError;

            fn deserialize_any<V>(self, visitor: V) -> Result<V::Value, Self::Error>
            where
                V: serde::de::Visitor<'de>,
            {
                match self.0 {
                    Value::F32(value) => visitor.visit_f32(value),
                    Value::F64(value) => visitor.visit_f64(value),
                    Value::U64(value) => visitor.visit_u64(value),
                    Value::Str(value) => visitor.visit_borrowed_str(value),
                }
            }

            forward_to_deserialize_any! {
                bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
                bytes byte_buf option unit unit_struct newtype_struct seq tuple
                tuple_struct map struct enum identifier ignored_any
            }
        }

        impl<'de> IntoDeserializer<'de, ValueError> for Value {
            type Deserializer = ValueDeserializer;

            fn into_deserializer(self) -> Self::Deserializer {
                ValueDeserializer(self)
            }
        }

        #[test]
        fn extended_fields_default_when_absent_from_serialized_data() {
            let fields = [
                ("cpu_percent", Value::F32(10.0)),
                ("memory_used_bytes", Value::U64(1)),
                ("memory_total_bytes", Value::U64(2)),
                ("latency_ms", Value::F64(1.0)),
                ("captured_at", Value::Str("2026-12-10T00:00:00Z")),
            ];
            let deserializer = MapDeserializer::<_, ValueError>::new(fields.into_iter());
            let metrics = ServerMetrics::deserialize(deserializer)
                .expect("la muestra sin campos nuevos vale");

            assert_eq!(metrics.network_rx_rate(), None);
            assert_eq!(metrics.network_tx_rate(), None);
            assert_eq!(metrics.disk_read_rate(), None);
            assert_eq!(metrics.disk_write_rate(), None);
            assert!(metrics.top_processes().is_empty());
            assert_eq!(metrics.gpu_percent(), None);
            assert_eq!(metrics.gpu_memory_used_bytes(), None);
            assert_eq!(metrics.gpu_memory_total_bytes(), None);
            assert_eq!(metrics.container(), None);
            assert_eq!(metrics.container_memory_used_bytes(), None);
            assert_eq!(metrics.container_memory_total_bytes(), None);
        }
    }
}
