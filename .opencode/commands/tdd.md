---
description: Implementa la siguiente tarea en rojo-verde-refactor
agent: tdd-engineer
subagent: false
---

Tarea: **$ARGUMENTS**

Sigue el ciclo TDD estricto:

1. Localiza la tarea en `specs/*/tasks.md` y el requisito que cubre.
2. Escribe el test que falla por la razón correcta. Ejecútalo y muestra el fallo.
3. Implementa lo mínimo para pasarlo.
4. Refactoriza sin cambiar comportamiento.
5. Ejecuta:
   - `cargo test -p <crate>`
   - `cargo clippy -p <crate> --all-targets -- -D warnings`
   - `cargo fmt --all`
6. Marca la task como `[x]` y explica qué cambió.

Respeta DDD/CQRS/SOLID y la regla de dependencias de `AGENTS.md`. Si la spec es
ambigua, detente y pregunta.
