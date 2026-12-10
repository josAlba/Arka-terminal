# Testing — Arka Terminal

## Ciclo TDD

1. **Rojo**: escribe un test pequeño que describa el comportamiento deseado.
2. **Verde**: implementa lo mínimo para que pase.
3. **Refactor**: limpia sin cambiar comportamiento; tests siguen verdes.

Un bug se reproduce con un test antes de tocarlo. Una feature nueva empieza en
la spec y su primer escenario se convierte en test.

## Pirámide

| Nivel | Dónde | Ejemplos |
| --- | --- | --- |
| Unitario de dominio | `crates/arka-domain/src/*.rs` | validación de host, transiciones de sesión, métricas, Gravatar |
| Casos de uso | `crates/arka-application/tests/host_flow.rs` | crear/editar/borrar host, conectar, perfil, métricas |
| Lógica pura de UI | `arka-ui/src/{ansi,forms,terminal}.rs` | limpieza ANSI, drafts, mapeo de teclas |
| Integración de infra | `arka-infrastructure/src/*.rs` | SQLite en memoria, PTY real, git temporal, secretos 0600 |
| Manual | app | abrir terminal local, conectar SSH, resize, métricas |

## Dobles de test

`host_flow.rs` implementa todos los puertos:

- `MemoryHosts`, `MemoryProfiles`, `MemorySessions`, `MemorySecrets`.
- `FakeTerminal` que registra `open/write/resize/close` y devuelve un canal.
- `FakeProbe` con una muestra fija.
- `FakeInspector` con un `GitContext` fijo.
- `FixedClock` y `SequentialIds` para resultados deterministas.

Esto permite probar CQRS completo sin red, disco ni egui.

## Infraestructura

- **SQLite**: `SqliteStore::in_memory()`, roundtrip de hosts (incluida auth por
  clave), perfil único (reemplazo), sesiones y orden de listado.
- **Secretos**: roundtrip en archivo temporal y verificación de permisos `0600`
  en Unix.
- **PTY**: abre `/bin/sh`, envía `echo arka-pty` y comprueba la salida con
  timeout. Demuestra que el terminal local funciona de verdad.
- **Git**: crea un repo temporal con `git init`, commit y archivo sucio; verifica
  rama, `dirty` y `summary`.
- **Métricas**: parser de la salida remota, caso incompleto y sondeo local real.

## SSH

`crates/arka-infrastructure/tests/ssh_integration.rs` levanta un servidor
`russh` embebido en `127.0.0.1:0` y prueba el camino real:

- password auth (usuario `arka` / `secret`) y rechazo de contraseña incorrecta;
- `Exec` con datos, `ExitStatus` y `Eof`;
- `Shell` con PTY, `Connected`, escritura y eco.

El test fuerza `ARKA_SSH_HOST_KEY_POLICY=insecure` para no tocar el
`known_hosts` real. No cubre reconnect/keepalive ni un servidor OpenSSH real;
esas variantes quedan para un harness con contenedor si hace falta.

## UI

egui no tiene snapshots estables fáciles. Regla: extraer lógica a funciones
puras y testearlas. Para el resto, checklist manual:

- onboarding completo (con y sin email);
- crear/editar/eliminar host;
- abrir terminal local y ejecutar `ls`, `git status`, `htop`;
- cambiar Chat ↔ Terminal;
- resize de ventana;
- métricas locales y remotas;
- status bar git en repo y fuera de repo;
- errores visibles (SSH caído, contraseña incorrecta).

## Fuzz y carga (ARK-903 / ARK-910)

El fuzz vive en `fuzz/`, un workspace `cargo-fuzz` independiente (no es miembro
del workspace raíz y no entra en `cargo test --workspace` ni en CI normal).
Necesita nightly y `cargo-fuzz`; ver `fuzz/README.md`.

```bash
cargo install cargo-fuzz
cargo +nightly fuzz run sanitize
cargo +nightly fuzz run osc7
```

Targets: `sanitize` cubre `ansi::sanitize`, `Utf8Sanitizer` y `ChatFilter`;
`osc7` cubre `Osc7Parser`. Ambos afirman que no hay pánicos, que no se filtran
escapes y que las salidas quedan dentro del límite del buffer de entrada.

Los benchmarks de carga están en `crates/arka-ui/benches/load.rs` (chat de 10k
líneas con recorte, pantalla 200x50 alimentando `vt100` y transcripción con 10k
enlaces). Los micro-benchmarks siguen en `benches/parsers.rs`.

```bash
cargo bench -p arka-ui
cargo bench -p arka-ui --no-run   # solo compilar, sin medir
```

## Comandos

```bash
cargo test --workspace
cargo test -p arka-domain
cargo test -p arka-application
cargo test -p arka-infrastructure
cargo test -p arka-ui
cargo clippy --workspace --all-targets -- -D warnings
```

## Criterios

- Cobertura alta en dominio y aplicación (invariantes y casos de uso).
- Nada de tests que dependan de un servidor SSH real en CI.
- Tests deterministas: reloj e IDs inyectados.
- Tests de infra usan directorios temporales únicos y limpian al final.
- Un test debe fallar por una razón clara, no por red o estado global.
