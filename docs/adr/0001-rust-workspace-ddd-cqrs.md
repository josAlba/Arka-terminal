# ADR 0001 — Workspace Rust con DDD, CQRS y SOLID

- Estado: aceptado
- Fecha: 2026-12-09

## Contexto

Arka Terminal debe crecer desde un MVP hasta un cliente de terminal completo sin
convertirse en un monolito de UI acoplada a SSH y SQLite. Queremos pruebas
rápidas y la posibilidad de cambiar adaptadores (por ejemplo, keyring en lugar
de archivo de secretos).

## Decisión

Un workspace Cargo con cuatro crates y dependencias unidireccionales:
`domain ← application ← infrastructure` y `application ← ui`. La UI solo usa
`Application` (buses CQRS) y los tipos de lectura. Los puertos son traits
pequeños. Los handlers se registran en un composition root
(`Application::new` / `bootstrap`).

## Alternativas

- **Monolito con módulos**: menos ceremonia, pero la UI acabaría llamando a
  SQLite/SSH y los tests necesitarían red.
- **Hexagonal con un solo crate y features**: possible, pero el compilador no
  impide las dependencias prohibidas.
- **Microcrates por feature**: excesiva fragmentación para el tamaño actual.

## Consecuencias

- Más código de wiring, compensado por tests sin I/O y límites claros.
- `domain` y `application` compilan rápido y no arrastran `egui`/`russh`.
- El composition root es el único lugar que conoce adaptadores.
- Riesgo: sobre-ingeniería si una feature es trivial; se permite excepción con
  ADR y test.
