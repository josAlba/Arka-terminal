# Tasks — Server metrics

- [x] T1 (rojo) test de dominio: muestra válida, CPU inválida, RAM incoherente,
  latencia negativa, formateo.
- [x] T2 (verde) `ServerMetrics` + `MetricsError`.
- [x] T3 (rojo) test de aplicación: `CollectMetrics` local y remoto con fake.
- [x] T4 (verde) `CollectMetricsHandler` + `MetricsProbe`.
- [x] T5 (verde) probe local con `sysinfo`.
- [x] T6 (verde) probe remoto por `russh` + script `/proc`.
- [x] T7 (rojo/verde) parser de salida remota y error si falta una clave.
- [x] T8 UI: panel de métricas, barras, load, uptime, sparkline y refresco 2 s.
- [ ] T9 Reutilizar/cachear conexión SSH para el probe (ARK-301).
- [ ] T10 Variante de probe para macOS/BSD y non-`/proc` (ARK-302).
- [ ] T11 CPU por núcleo, disco, red y procesos top (ARK-303).
- [ ] T12 Histórico persistente y alertas (ARK-304).
- [ ] T13 Medición de latencia por ICMP/TCP separada del tiempo de sondeo
  (ARK-305).

## ADR 0007 — métricas sobre canal compartido

- [x] T14 (rojo) test de aplicación: con `FakeSshConnectionManager` que ya tiene
  transporte para la clave del host, `CollectMetrics` usa `open_exec` y **no**
  llama a `SshConnector::connect`. Salida: `metrics_reuse_live_transport`
  (ARK-301).
- [x] T15 (verde) `SystemMetricsProbe` depende de `SshConnectionManager`; ejecuta
  el script `/proc` por `open_exec` y parsea la salida como hoy.
- [x] T16 (rojo) fallback: sin transporte vivo o tras `Disconnected`, el probe
  abre una conexión corta, mide y la libera; el test verifica un solo handshake
  por sondeo. Salida: `metrics_fall_back_to_short_connection` (ARK-301).
- [x] T17 (verde) fallback acotado y timeout de sondeo; el error de canal no
  derriba la pestaña SSH del mismo host. Salida: panel muestra «sin métricas»
  sin afectar el terminal.

