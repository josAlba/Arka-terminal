# Server metrics — CPU, RAM, latencia

- Estado: implemented (MVP)
- Issues: ARK-301, ARK-302, ARK-303, ARK-304, ARK-305

## Problema

Al conectarse a un servidor el usuario quiere saber si está sano sin escribir
comandos: CPU, memoria, carga, uptime y latencia. Debe funcionar igual en local y
en remoto, con una sola forma de datos para la UI.

## Requisitos

- **MET-1 (MUST)** exponer una muestra inmutable `ServerMetrics` con CPU
  (0..=100), RAM usada/total, load average opcional, uptime opcional, latencia y
  timestamp.
- **MET-2 (MUST)** validar la muestra (CPU finita, usada ≤ total, latencia ≥ 0).
- **MET-3 (MUST)** medir localmente con `sysinfo` (dos refrescos de CPU).
- **MET-4 (MUST)** medir remoto por SSH leyendo `proc/stat`, `proc/meminfo`,
  `proc/loadavg` y `proc/uptime`.
- **MET-5 (MUST)** refrescar la UI cada 2 s sin bloquear el dibujo.
- **MET-6 (MUST)** mostrar error visible si el sondeo falla; nunca romper la
  sesión.
- **MET-7 (SHOULD)** dibujar histórico de CPU (sparkline) y latencia cualitativa.

## Escenarios

### Sesión local
Given una pestaña local activa
When pasan 2 s
Then el panel muestra CPU/RAM/load/uptime
And la latencia es 0 ms.

### Sesión remota
Given un host SSH conectado
When se ejecuta el sondeo
Then se lee `/proc` por un canal exec
And la latencia es el tiempo total del sondeo
And un fallo de red muestra el error en el panel.

### Muestra inválida
Given CPU 120 o usada > total
When se construye `ServerMetrics`
Then devuelve `MetricsError::InvalidCpu`/`InvalidMemory`.

## Fuera de alcance

CPU por núcleo, GPU, disco, red, procesos top, alertas, histórico persistente y
sistemas no Linux. Ver backlog.

## Métricas de éxito

- Panel actualizado en < 2 s desde que se abre la pestaña.
- Cero bloqueos de UI durante el sondeo.
- Local y remoto comparten exactamente el mismo modelo.
