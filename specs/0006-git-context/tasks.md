# Tasks — Git context

- [x] T1 (rojo) test de dominio: `summary()` con dirty/ahead/behind y sin repo.
- [x] T2 (verde) `GitContext` + `WorkspaceContext`.
- [x] T3 (rojo) test de aplicación: `InspectWorkspace` con inspector fake.
- [x] T4 (verde) `InspectWorkspaceHandler`.
- [x] T5 (rojo) test de infra: directorio normal no es repo.
- [x] T6 (rojo) test de infra: repo temporal detecta rama y dirty.
- [x] T7 (verde) `GitCliInspector` con rev-parse/status/rev-list.
- [x] T8 (rojo/verde) parser OSC 7 con chunks, ST y percent-decoding.
- [x] T9 UI: `GitPanel` en hilo, chip de status bar y botón refrescar.
- [x] T10 Git remoto por SSH (ARK-601). Backend `InspectRemoteWorkspace` +
  `SshRemoteGitInspector` y chip de status bar con target local/remoto.
- [ ] T11 Diff/stage/commit desde la UI (ARK-602).
- [ ] T12 Cancelación/timeout de inspección en repos enormes (ARK-603).
- [ ] T13 Shell integration automática para bash/zsh/fish (ARK-604).
