# ADR 0006 — Detección de git mediante la CLI

- Estado: aceptado
- Fecha: 2026-12-09

## Contexto

Arka debe mostrar si el cwd está en un repo, la rama, si hay cambios y cuántos
commits hay por delante/detrás. El cwd puede venir del proceso, de la sesión
local o de OSC 7.

## Decisión

Ejecutar `git -C <path>` como subproceso con argumentos separados:

- `rev-parse --show-toplevel`
- `rev-parse --abbrev-ref HEAD`
- `rev-parse --short HEAD`
- `status --porcelain`
- `rev-list --left-right --count HEAD...@{upstream}`

Si `git` falla o no existe, el workspace se marca como “sin repo”, no como
error fatal. La inspección corre en un hilo y se cachea por path.

## Alternativas

- **gix (gitoxide)**: pure Rust y sin subproceso, pero más código y superficie
  de API para el MVP.
- **git2/libgit2**: dependencia C; choca con “100 % Rust”.
- **Parsear `.git` a mano**: frágil con worktrees, submódulos y packed-refs.

## Consecuencias

- Dependencia de que `git` esté instalado en la máquina local.
- Worktrees, submódulos y upstream se resuelven correctamente gratis.
- Riesgo de bloquear si un repo es enorme; se ejecuta fuera del hilo de UI.
- Para remoto hará falta ejecutar el mismo comando por SSH (backlog).
- Nunca se interpola el path en una shell: se pasa como argumento.
