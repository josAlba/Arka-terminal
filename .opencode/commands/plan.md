---
description: Diseña técnicamente una feature (capas, puertos, comandos, riesgos)
agent: architect
subagent: true
---

Feature/área: **$ARGUMENTS**

Lee `AGENTS.md`, `docs/architecture.md`, los ADR y la spec correspondiente en
`specs/`. Escribe o actualiza `specs/NNNN-slug/design.md` con:

1. Capas afectadas y cumplimiento de la regla de dependencias.
2. Modelo de dominio (agregados, value objects, invariantes).
3. Puertos nuevos/cambiados y adaptadores.
4. Comandos y queries con `Output` y errores.
5. Persistencia/migraciones y datos sensibles.
6. UI: estados, widgets, textos y accesibilidad.
7. Concurrencia y rendimiento.
8. Tests TDD por nivel.
9. Alternativas y riesgos.

Si la decisión es estructural, añade un ADR en `docs/adr/`. No edites `crates/`.
Termina con la primera tarea TDD recomendada.
