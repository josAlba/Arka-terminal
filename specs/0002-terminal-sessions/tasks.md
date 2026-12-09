# Tasks — Terminal sessions

- [x] T1 (rojo) test de dominio: ciclo de vida de `Session` y cierre.
- [x] T2 (verde) `Session`, `SessionId`, `SessionTarget`, `SessionStatus`.
- [x] T3 (rojo) test de aplicación: `ConnectHost` abre spec remota y persiste sesión.
- [x] T4 (verde) `ConnectHostHandler` + `TerminalBackend` fake.
- [x] T5 (rojo/verde) `OpenLocalTerminal` con shell/cwd.
- [x] T6 (verde) `WriteToSession`, `ResizeSession`, `CloseSession`.
- [x] T7 PTY real: abrir `/bin/sh`, `echo`, leer salida, cerrar.
- [x] T8 SSH: `russh` connect + auth password/clave + PTY + shell.
- [x] T9 Router local/SSH por `SessionId`.
- [x] T10 Persistencia de sesiones en SQLite.
- [x] T11 UI: pestañas, estado, cierre, toggle chat/terminal.
- [ ] T12 (rojo) reconexión con backoff (ARK-202).
- [ ] T13 Agente SSH (ARK-203).
- [ ] T14 `known_hosts` estricto (ARK-204).
- [ ] T15 Keepalive y detección de red caída (ARK-205).
