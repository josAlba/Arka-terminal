# Spec-Driven Development (SDD) — Arka Terminal

Este directorio es la fuente de verdad del comportamiento. El código implementa
las specs; si divergen, se actualiza una de las dos en el mismo cambio.

## Estructura

```
specs/
  NNNN-feature/
    spec.md     # QUÉ y POR QUÉ: requisitos + escenarios
    design.md   # CÓMO: capas, puertos, comandos, datos, riesgos
    tasks.md    # orden de implementación TDD
```

## Flujo

1. `/spec <feature>` — requisitos RFC 2119 y escenarios Given/When/Then.
2. `/plan <feature>` — diseño técnico y alternativas.
3. `/tasks <feature>` — tareas pequeñas, cada una con su test.
4. `/tdd <task>` — rojo → verde → refactor.
5. Revisión con `reviewer`.
6. Actualizar estado en `tasks.md` y `AGENTS.md` si cambia una regla.

## Reglas

- Un requisito debe ser verificable por un test o un checklist manual.
- Usar **MUST / MUST NOT / SHOULD / MAY**.
- Los escenarios nombran el comportamiento, no la implementación.
- Los IDs (`HOST-1`, `TERM-3`, `MET-2`) se referencian en los tests y commits.
- Nunca crear una spec para una idea sin problema de usuario.

## Plantilla de spec

```md
# Feature — Título

- Estado: draft | accepted | implemented
- Owners: @…
- Issues: ARK-xxx

## Problema
## Requisitos
- R1 (MUST) …
## Escenarios
### Escenario: nombre
Given … When … Then …
## Fuera de alcance
## Métricas de éxito
```

## Plantilla de design

```md
# Diseño — Título
## Capas afectadas
## Modelo de dominio
## Puertos y adaptadores
## Comandos y queries
## Persistencia / datos
## UI
## Concurrencia
## Riesgos y alternativas
```

## Plantilla de tasks

```md
# Tasks — Título
- [ ] T1 (rojo) test que falla …
- [ ] T2 (verde) implementación mínima …
- [ ] T3 (refactor) …
```
