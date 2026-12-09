---
description: Revisa el diff actual (arquitectura, seguridad, tests, UX)
agent: reviewer
subagent: true
---

Revisa: **$ARGUMENTS** (si está vacío, revisa el diff actual).

Contexto:

!`git status --short 2>/dev/null || true`

!`git diff --stat 2>/dev/null || true`

Devuelve hallazgos priorizados con `archivo:línea`, enfocándote en:

1. Violaciones de DDD/CQRS/SOLID o de la regla de dependencias.
2. Bugs de concurrencia, cierre de PTY/SSH, resize o estados de sesión.
3. Seguridad: secretos, host key, inyección de shell, permisos.
4. Tests faltantes o que no reproducen el bug.
5. Regresiones de UX y textos.

No edites ni ejecutes comandos que modifiquen el repo.
