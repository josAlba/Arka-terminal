# Git context — repo, rama y estado

- Estado: implemented (MVP, local)
- Issues: ARK-601, ARK-602, ARK-603, ARK-604

## Problema

El usuario necesita saber, sin escribir comandos, si el cwd está en un repo, en
qué rama, si hay cambios y si está adelantado/atrasado respecto al upstream.
Debe ser visible junto a la sesión y actualizarse al cambiar de directorio.

## Requisitos

- **GIT-1 (MUST)** detectar si el path está dentro de un repo git.
- **GIT-2 (MUST)** obtener raíz, rama, HEAD corto, dirty, ahead y behind.
- **GIT-3 (MUST)** no tratar “no es repo” como error fatal.
- **GIT-4 (MUST)** actualizar el contexto al cambiar el cwd de la sesión local
  (OSC 7) o al pulsar refrescar.
- **GIT-5 (MUST)** ejecutar la inspección fuera del hilo de UI.
- **GIT-6 (MUST)** no interpolar el path en una shell (evitar inyección).
- **GIT-7 (SHOULD)** mostrar un resumen compacto tipo `main* ↑2 ↓1`.

## Escenarios

### Repo limpio
Given un directorio dentro de un repo
When se inspecciona
Then la status bar muestra `repo · main` en verde
And HEAD corto y sin `*`.

### Cambios sin commit
Given un repo con un archivo modificado
When se inspecciona
Then el resumen incluye `*` y el chip pasa a ámbar.

### Fuera de repo
Given un directorio normal
When se inspecciona
Then no hay error
And la UI muestra «sin repositorio git».

### Cambio de cwd
Given un terminal local con shell integration OSC 7
When `cd` a otro repo
Then el cwd de la sesión se actualiza
And git se vuelve a inspeccionar.

## Fuera de alcance

Git remoto por SSH, visualización de diff, stage/commit desde la UI, worktrees
en pestañas y blame. Ver backlog.

## Métricas de éxito

- Detección < 100 ms en repos pequeños.
- Sin bloqueo perceptible de la UI.
- Estado correcto en worktrees y detached HEAD (`HEAD` como rama).
