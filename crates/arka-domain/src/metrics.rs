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
}
