# AGENTS.md — Arka Terminal

Instrucciones para agentes de IA (OpenCode y otros) que trabajen en este repo.

## Identidad

- Producto: **Arka Terminal**.
- Propósito: terminal local + cliente SSH nativo, 100 % Rust, con vista de chat,
  perfiles con Gravatar, métricas del servidor y contexto git.
- UI en español; identificadores, tipos, módulos y commits en inglés.

## Reglas no negociables

1. **DDD**: la lógica de negocio vive en `arka-domain`. El dominio no conoce
   SQLite, SSH, PTY, egui, hilos ni red. Solo tipos, invariantes y errores.
2. **CQRS**: toda escritura es un `Command` con su `CommandHandler`; toda lectura
   es una `Query` con su `QueryHandler`. No mezclar lectura y escritura.
3. **SOLID**: los handlers dependen de *ports* (`trait`), nunca de adaptadores
   concretos. Un trait debe ser pequeño (ISP); composición sobre herencia.
4. **TDD**: primero un test que falle, luego la implementación mínima, luego
   refactor. No se acepta código nuevo sin test salvo UI puramente declarativa.
5. **100 % Rust** para la aplicación y sus adaptadores. Herramientas externas
   (`git`) solo como subprocesos documentados.
6. **Seguridad**: nunca commitear secretos, `*.db`, `secrets.json` ni
   `ISSUES.local.md`. No afirmar que una feature de seguridad existe si no está.

## Mapa del workspace

```
crates/
  arka-domain/          # agregados, value objects, errores. Sin I/O.
  arka-application/     # Commands, Queries, buses, ports, fakes de test.
  arka-infrastructure/  # SQLite, PTY, russh, sysinfo, git CLI, secretos.
  arka-ui/              # eframe/egui: onboarding, hosts, tabs, chat, métricas.
docs/
  architecture.md  ux.md  testing.md  adr/
specs/
  NNNN-feature/{spec.md,design.md,tasks.md}
.opencode/
  agents/  commands/
```

### Regla de dependencias

```
ui ──► infrastructure ──► application ──► domain
ui ──► application ──► domain
infrastructure ──► application ──► domain
```

Prohibido:
- `domain` importando cualquier otro crate del workspace o crates de I/O.
- `application` importando `infrastructure`, `ui`, `rusqlite`, `russh`, `egui`.
- `ui` importando `rusqlite`/`russh` directamente.
- Acceder a la base de datos desde la UI.

## Flujo de trabajo SDD

1. `/spec <feature>` → crear/actualizar `specs/NNNN-feature/spec.md` con
   requisitos RFC 2119 y escenarios Given/When/Then.
2. `/plan <feature>` → `design.md` con puertos, comandos, queries, modelos,
   riesgos y alternativas.
3. `/tasks <feature>` → `tasks.md` con tareas pequeñas, ordenadas por TDD.
4. `/tdd <task>` → implementar en rojo-verde-refactor.
5. Revisión con el agente `reviewer` (solo lectura).
6. Actualizar `AGENTS.md`, README o ADR si cambia una decisión.

Un cambio no está terminado si la spec y las tasks no reflejan lo implementado.

## TDD en la práctica

- Dominio: tests unitarios dentro del módulo (`#[cfg(test)]`).
- Aplicación: tests de casos de uso con dobles en memoria
  (`crates/arka-application/tests/host_flow.rs`).
- Infraestructura: tests de integración con SQLite en memoria, PTY real, git
  temporal y un servidor `russh` embebido en loopback para el transporte SSH.
  Nunca depender de una red o servidor externo.
- UI: extraer lógica a funciones puras testables (`ansi`, `forms`, `key_bytes`).
- Un bug se arregla primero con un test que lo reproduce.

## Comandos

```bash
cargo test --workspace
cargo test -p arka-domain
cargo test -p arka-application
cargo test -p arka-infrastructure
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo run -p arka-ui
```

Alias: `cargo xt`, `cargo xci`.

## Convenciones de código

- Rust edition 2021, `rustfmt` por defecto, `clippy -D warnings`.
- Errores de dominio con `thiserror` y variantes específicas; no `anyhow` en
  dominio/aplicación. `anyhow` solo dentro de adaptadores puntuales.
- Nada de `unwrap()`/`expect()` en producción salvo invariantes demostrables;
  en tests está permitido.
- IDs tipados (`HostId`, `SessionId`, `ProfileId`), nunca `String` sueltos.
- Timestamps `chrono::DateTime<Utc>`; en UI se convierten a local al mostrar.
- Value objects validados en construcción (`Hostname`, `Port`, `Email`, …).
- Textos de UI en español, sin emojis si el glifo no está garantizado.

## Seguridad y datos

- Directorio de datos: `~/.local/share/arka/` (`ARKA_DATA_DIR` para override).
- `secrets.json` se escribe con `0600`; el keyring del sistema es el almacén
  preferente (con fallback al archivo si no está disponible). Las contraseñas
  viajan en `Zeroizing<String>` y se zeroizan al dropear.
- Verificación de host key SSH: `known_hosts` con `tofu` (default), `strict` o
  `insecure` vía `ARKA_SSH_HOST_KEY_POLICY`; los rechazos muestran `SHA256:…`.
  TOFU pide confirmación en un modal; `strict` no aprende nunca.
- Reconnect/keepalive: un transporte por host, keepalive único y replay de
  shells; el estado del proceso remoto no se conserva.
- No añadir telemetría, red no solicitada ni dependencias que llamen a casa.
- Revisar que un comando de shell no interpole input del usuario sin escapar.

## Definition of Done

- [ ] Tests nuevos/actualizados pasan (`cargo test --workspace`).
- [ ] `cargo fmt --all` aplicado.
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` limpio.
- [ ] Sin secretos, bases de datos ni archivos locales en el diff.
- [ ] Spec/design/tasks actualizados si cambia comportamiento.
- [ ] Errores de usuario mostrados en UI, no solo en consola.
- [ ] Documentación de limitaciones actualizada.

## Backlog local

`ISSUES.local.md` contiene el backlog completo y **está en `.gitignore`**.
No lo commitees. Si se pide crear issues, actualiza ese archivo.

## Commits

Conventional Commits en inglés:

```
feat(terminal): add local PTY backend
fix(ssh): keep channel open on resize
test(application): cover password rotation
docs(sdd): add metrics spec
```

Primero el qué, luego el porqué en el cuerpo. No mezclar refactor masivo con
feature en el mismo commit.
