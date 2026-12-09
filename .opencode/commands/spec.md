---
description: Crea o actualiza la spec SDD de una feature
agent: spec-writer
subagent: true
---

Feature solicitada: **$ARGUMENTS**

Lee `specs/README.md` y `AGENTS.md`. Revisa si ya existe una spec relacionada:

!`ls -1 specs 2>/dev/null || true`

Si no existe, crea `specs/NNNN-slug/spec.md` (siguiente número libre). Si existe,
actualízala sin duplicar requisitos.

Incluye obligatoriamente:

1. Problema de usuario y contexto.
2. Requisitos RFC 2119 con IDs estables (`HOST-1`, `TERM-2`…).
3. Escenarios Given/When/Then para camino feliz, error y límites.
4. Fuera de alcance explícito.
5. Métricas de éxito verificables.

No escribas código ni detalles de implementación. Al terminar, devuelve los
requisitos clave y las preguntas abiertas.
