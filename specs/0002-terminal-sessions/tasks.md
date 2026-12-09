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
- [x] T13 Agente SSH (ARK-203). Implementado con `AgentClient`; pendiente test
  end-to-end (ARK-901).
- [x] T14 `known_hosts` estricto (ARK-204). Implementado con TOFU/strict
  configurable; el rechazo incluye la huella `SHA256:…`. Pendiente prompt
  interactivo.
- [x] T15 Keepalive y detección de red caída (ARK-205). Owner único por
  transporte, `send_keepalive(true)` cada 30 s y `Failed` + retirada al fallar.
  La reconexión automática queda en T19.

## ADR 0007 — gestor de conexiones multiplexadas

- [ ] T16 (rojo) `FakeSshConnector` con identidades de agente: un test de
  aplicación verifica que `SshAuthKind::Agent` autentica con la primera identidad
  aceptada y no toca disco. Salida: `agent_auth_uses_first_accepted_identity`
  (ARK-203).
- [x] T17 (verde) `AgentClient::connect_env` + `request_identities` +
  `authenticate_publickey_with`; errores `AgentUnavailable`/`AuthRejected`.
  Salida: agente funciona con `ssh-agent`; sin agente, error de usuario en UI.
- [ ] T18 (rojo) test de aplicación con `FakeSshConnection` que devuelve
  `Disconnected` una vez: la máquina emite `Reconnecting { attempt: 1 }` y luego
  `Connected`, y el `next_at` crece con jitter dentro de [base, techo].
  Salida: `reconnect_backoff_is_bounded_and_jittered` (ARK-202).
- [x] T19 (verde) máquina `Connected -> Disconnected -> Backoff -> Reconnecting
  -> Connected|Failed` en el adaptador, con `sleep` en tokio y sin bloqueo de UI.
  Backoff 500 ms–30 s, jitter, dedupe y supervisor implementados.
- [x] T22 Replay de canales shell tras reconectar + `TabStatus::Reconnecting` y
  mensaje «Reconectando (intento N)» en UI (ARK-202). El replay abre una shell
  nueva; el estado del proceso remoto no se preserva.
- [x] T20 (rojo) multiplexación: un `SshConnection` abre dos canales (shell +
  exec); cerrar/fallar el exec deja el shell vivo y viceversa. Cubierto por los
  tests del manager y del probe de métricas.
  Salida: `channel_failure_is_isolated` (ARK-218/301).
- [x] T21 (verde) `SshConnectionManager` con ciclo de vida por
  `SshConnectionKey`, `open_shell`/`open_exec`/`close_channel` y un owner de
  keepalive. Al cerrar el último canal se libera el transporte y el keepalive.
  Salida: dos consumidores comparten un solo handshake.
- [x] T21a (ARK-218/301) puerto de aplicación `SshConnectionManager` con
  `SshConnectionKey`, `SshChannelRequest::{Shell, Exec}`, eventos por canal,
  estados de transporte, suscripción y fake object-safe. Adaptador real en T21b.
- [x] T21b (ARK-218) adaptador `russh` con un `Arc<Handle>` por clave, canales
  shell/exec independientes, resolución de auth desde repositorios y
  `SshTerminalBackend` fino. Keepalive en T15; métricas en T20/ARK-301.
  Pendiente: reconexión (T19).

