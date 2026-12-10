# Diseño — Server metrics

## Capas afectadas

- `arka-domain`: `ServerMetrics`, `MetricsError`, formateo de bytes/uptime.
- `arka-application`: `CollectMetrics`, `MetricsProbe`, `MetricsTarget`.
- `arka-infrastructure`: `SystemMetricsProbe` (sysinfo + script SSH).
- `arka-ui`: panel derecho, tarjetas, barras, sparkline, polling.

## Modelo

```rust
pub struct ServerMetrics {
    cpu_percent: f32,
    memory_used_bytes: u64,
    memory_total_bytes: u64,
    load_average: Option<[f64; 3]>,
    uptime_seconds: Option<u64>,
    latency_ms: f64,
    captured_at: DateTime<Utc>,
}
```

Validación en `new`; getters y helpers (`memory_percent`, `memory_used_human`,
`uptime_human`). Es `Clone` para que la UI lo copie sin bloquear.

## Puerto

```rust
pub enum MetricsTarget {
    Local,
    Remote { host: Host, password: Option<String> },
}

pub trait MetricsProbe: Send + Sync {
    fn probe(&self, target: &MetricsTarget) -> Result<ServerMetrics, ProbeError>;
}
```

`CollectMetrics { host_id: Option<HostId> }` resuelve host + secreto y elige el
target; es un comando porque puede leer secretos y ejecutar I/O.

## Local

`System::new()`, `refresh_memory`, `refresh_cpu_usage`, sleep
`MINIMUM_CPU_UPDATE_INTERVAL`, segundo `refresh_cpu_usage`, `global_cpu_usage`,
`used_memory`/`total_memory`, `System::load_average`, `System::uptime`.
Latencia = 0.

## Remoto

Conexión SSH corta (`ssh::connect`) + `exec` del script:

```sh
read _ u n s i w irq sirq st _ < /proc/stat
sleep 0.25
read _ u n s i w irq sirq st _ < /proc/stat
# awk calcula (delta_total - delta_idle) / delta_total
# /proc/meminfo aporta MemTotal y MemAvailable
# /proc/loadavg y /proc/uptime se imprimen como ARKA_*
```

La salida se parsea a `ServerMetrics`; la latencia es `Instant::elapsed` del
connect+exec. Un exit code distinto de 0 es `ProbeError`.

## UI

- `MetricsState` por pestaña: último valor, error, histórico (60), pending y
  receiver.
- El frame pide `CollectMetrics` en un hilo si han pasado 2 s y la sesión está
  activa.
- Panel: CPU (barra), RAM (barra), latencia (ms/s + cualidad), load 1/5/15,
  uptime, hora de muestra y sparkline de CPU.
- Botón «Actualizar ahora» fuerza el siguiente ciclo.

## Riesgos

- Abrir una conexión SSH nueva cada 2 s es caro; hay que cachear/reutilizar
  (ARK-301).
- **Resuelto parcialmente**: Linux (`/proc`) y macOS (`top`/`vm_stat`/`sysctl`)
  soportados con fixtures y mocks; otros Unix muestran «no soportado». Falta
  validación manual en un Mac real.
- El cálculo de CPU remoto depende de `awk`; si falta, el sondeo falla con error.
- No hay histórico persistente ni alertas.
