# Diseño — Terminal sessions

## Capas afectadas

- `arka-domain`: `Session`, `SessionId`, `SessionTarget`, `SessionStatus`.
- `arka-application`: `ConnectHost`, `OpenLocalTerminal`, `WriteToSession`,
  `ResizeSession`, `CloseSession`; puerto `TerminalBackend`, `SessionRepository`.
- `arka-infrastructure`: `LocalPtyBackend`, `SshTerminalBackend`,
  `TerminalRouter`, `SqliteStore`.
- `arka-ui`: `SessionTab`, tabs, render chat/raw, input.

## Puerto

```rust
pub enum TerminalSpec {
    Local { shell: String, cwd: Option<PathBuf>, cols: u16, rows: u16 },
    Remote {
        host_id: HostId,
        hostname: String,
        port: u16,
        username: String,
        auth: RemoteAuth,
        cols: u16,
        rows: u16,
    },
}

pub enum TerminalEvent {
    Connected,
    Data(Vec<u8>),
    Disconnected { reason: Option<String> },
    Error(String),
}

pub trait TerminalBackend: Send + Sync {
    fn open(&self, session_id: SessionId, spec: TerminalSpec)
        -> Result<Receiver<TerminalEvent>, TerminalError>;
    fn write(&self, session_id: SessionId, data: &[u8]) -> Result<(), TerminalError>;
    fn resize(&self, session_id: SessionId, cols: u16, rows: u16) -> Result<(), TerminalError>;
    fn close(&self, session_id: SessionId) -> Result<(), TerminalError>;
}
```

## Flujo

1. `ConnectHostHandler` resuelve auth (secreto) y crea `Session` (`Connecting`).
2. `Application` despacha a `TerminalBackend::open`, que devuelve el `Receiver`.
3. La UI crea la pestaña con el receiver y el parser `vt100`.
4. Cada frame drena eventos y actualiza parser/chat/estado.
5. `CloseSession` cierra backend, marca `Closed` y guarda.

## Local (`LocalPtyBackend`)

- `portable-pty` `openpty` → `spawn_command($SHELL)` → `take_writer` +
  `try_clone_reader`.
- Hilo lector envía `Data`; al EOF envía `Disconnected`.
- `write` escribe y hace flush; `resize` llama `master.resize`; `close` hace
  `child.kill` y elimina la entrada.
- `Drop` mata cualquier hijo restante.

## SSH (`SshTerminalBackend`)

- Runtime tokio propio (`arka-ssh`, 2 workers).
- `ssh::connect` → auth password/clave privada → `channel_open_session` →
  `request_pty` → `request_shell(true)`.
- `SshInput::{Data, Resize, Close}` por `tokio::sync::mpsc`.
- Bucle `select!` entre `ChannelMsg` y `SshInput`.
- `ExtendedData` se envía como `Data` (stderr incluido).
- El `JoinHandle` se deja desprendido; el runtime se apaga al cerrar la app.

## Router

`TerminalRouter` decide local vs SSH por la variante de `TerminalSpec`, guarda la
ruta por `SessionId` y enruta `write/resize/close`.

## Concurrencia

- UI thread: parser `vt100` y render.
- Hilos/hilo tokio: I/O de PTY/SSH.
- Comunicación unidireccional por `std::sync::mpsc`.
- El hilo de UI nunca hace `recv()` bloqueante: usa `try_recv`.

## Riesgos

- `russh` es 0.x: cambios de API entre versiones.
- Verificación de host key permisiva (deuda de seguridad).
- Falta reconexión y keepalive.
- Windows/ConPTY sin probar.
