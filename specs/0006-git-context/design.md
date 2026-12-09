# Diseño — Git context

## Capas afectadas

- `arka-domain`: `GitContext`, `WorkspaceContext` (`summary()`, `name()`,
  `is_repo()`).
- `arka-application`: `InspectWorkspace`, `WorkspaceInspector`, `WorkspaceError`;
  `Osc7Parser` para cwd.
- `arka-infrastructure`: `GitCliInspector`.
- `arka-ui`: `GitPanel` con hilo + receiver, chip en status bar.

## Modelo

```rust
pub struct GitContext {
    root: String,
    branch: String,
    head: Option<String>,
    dirty: bool,
    ahead: usize,
    behind: usize,
}

pub struct WorkspaceContext {
    path: String,
    git: Option<GitContext>,
}
```

`summary()` genera `main* ↑2 ↓1`; `is_repo()` indica presencia.

## Inspector

`GitCliInspector` ejecuta, con `Command::new("git").arg("-C").arg(path)`:

```text
rev-parse --show-toplevel
rev-parse --abbrev-ref HEAD
rev-parse --short HEAD
status --porcelain
rev-list --left-right --count HEAD...@{upstream}
```

- Si `rev-parse --show-toplevel` falla → `WorkspaceContext::new(path, None)`.
- `status --porcelain` no vacío → dirty.
- `rev-list` devuelve “ahead behind”; si no hay upstream se usa `(0,0)`.
- Probado con un repo temporal `git init` + commit + archivo sucio.

## cwd

- Al abrir un terminal local se usa `current_dir()`.
- Si el shell emite OSC 7 (`ESC ] 7 ; file://host/path BEL/ST`), `Osc7Parser`
  extrae el path y actualiza `SessionTab.cwd`.
- La UI reacciona al cambio y fuerza una nueva inspección.

## UI

- `GitPanel` guarda path, contexto, error, receiver y flag pending.
- `refresh` evita repetir el mismo path salvo `force`; corre en un hilo.
- `poll` drena el receiver en cada frame y pide repaint.
- Status bar: chip «git», `nombre-del-repo · rama* ↑↓`, HEAD corto y botón ↻.
- Sesión remota activa: se indica «git remoto: pendiente», sin mezclar el
  contexto local.

## Riesgos

- Dependencia de `git` instalado en local.
- Repos enormes pueden tardar; el hilo lo aísla pero no hay cancelación.
- OSC 7 no lo emiten todos los shells por defecto (falta shell integration).
- Detección remota requiere ejecutar el mismo comando por SSH (pendiente).
