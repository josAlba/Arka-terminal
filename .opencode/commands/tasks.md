---
description: Genera el plan de tareas TDD de una feature
agent: spec-writer
subagent: true
---

Feature: **$ARGUMENTS**

Lee la spec y el diseño en `specs/NNNN-slug/`. Genera/actualiza `tasks.md` con
tareas pequeñas y ordenadas:

- cada tarea tiene un verbo y un resultado observable;
- alterna (rojo) test que falla y (verde) implementación mínima;
- añade (refactor) cuando haga falta;
- marca `[x]` solo lo que ya existe en el código y esté cubierto por tests;
- agrupa por capa: dominio → aplicación → infraestructura → UI;
- cada tarea referencia su requisito (`HOST-1`, `MET-2`…).

No inventes tareas enormes. Si una tarea no cabe en una sesión, pártela. No edites
`crates/**`.
