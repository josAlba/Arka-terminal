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
