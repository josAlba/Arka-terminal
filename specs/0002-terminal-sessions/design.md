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

## SshConnectionManager (ADR 0007)

`SshTerminalBackend` y `SystemMetricsProbe` dejan de llamar `ssh::connect` por su
cuenta. Ambos dependen del puerto de aplicación `SshConnectionManager`, que posee
el transporte y su reconexión.

```rust
pub struct SshConnectionKey {
    pub host_id: HostId,
    pub hostname: String,
    pub port: u16,
    pub username: String,
    pub auth_kind: SshAuthKind, // Password | PrivateKey | Agent
}

pub enum SshChannelRequest {
    Shell { cols: u16, rows: u16 },
    Exec { command: String },
}

pub trait SshConnectionManager: Send + Sync {
    fn open_channel(
        &self,
        key: &SshConnectionKey,
        request: SshChannelRequest,
    ) -> Result<(SshChannelId, Receiver<SshChannelEvent>), SshManagerError>;

    fn write(&self, channel: SshChannelId, data: &[u8]) -> Result<(), SshManagerError>;
    fn resize(&self, channel: SshChannelId, cols: u16, rows: u16) -> Result<(), SshManagerError>;
    fn close_channel(&self, channel: SshChannelId) -> Result<(), SshManagerError>;
    fn transport_state(&self, key: &SshConnectionKey) -> Option<SshTransportState>;
    fn subscribe_transport(&self) -> Receiver<(SshConnectionKey, SshTransportState)>;
}
```

- Un `russh::client::Handle` por `SshConnectionKey`; `open_channel` reutiliza
  uno vivo o arranca handshake+auth.
- N canales por transporte (shell por pestaña, exec por métricas).
- Un owner de keepalive por transporte (30 s por defecto, N fallos → caído).
- Refcount interno: cada canal abierto retiene el transporte y `close_channel`
  lo libera; al llegar a cero se cierra el `Handle`.
- `subscribe_transport` publica `Connected`/`Reconnecting`/`Disconnected`/
  `Failed` para la UI; las claves nunca contienen secretos.

### Autenticación con agente SSH

`SshAuthKind::Agent` ejecuta, en el adaptador:

1. `AgentClient::connect_env()` (respeta `SSH_AUTH_SOCK`); `connect_uds(path)`
   como alternativa explícita.
2. `agent.request_identities()`.
3. Por identidad: `identity.public_key().into_owned()`, luego
   `session.authenticate_publickey_with(username, key, session.best_supported_rsa_hash().await?.flatten(), &mut agent)`
   hasta `AuthResult::success()`.

No se lee ninguna clave privada del disco. Si el agente no está disponible o no
ofrece una identidad aceptada, se devuelve `SshError::AgentUnavailable` /
`SshError::AuthRejected`.

## Reconexión

Máquina de estados dentro del adaptador, publicada como eventos:

```
Connected -> Disconnected -> Backoff { attempt, next_at } -> Reconnecting
                                                            -> Connected
                                                            -> Failed
```

- Backoff exponencial acotado: base 500 ms, techo 30 s, jitter ±20 %, máximo 8
  intentos; se detiene antes si no quedan canales.
- `retry_in_ms` permite a la UI mostrar el próximo intento sin dormir.
- El `sleep` ocurre en el runtime tokio del adaptador, nunca en el hilo egui.
- Reintenta hasta el presupuesto o el cierre de la pestaña; entonces
  `Failed`/`Closed`.
- `TerminalEvent` añade `Reconnecting { attempt, retry_in_ms }`; `TabStatus`
  añade `Reconnecting`. `SessionStatus` de dominio **no** cambia: la reconexión
  es estado de UI y no se persiste.
- Al reconectar se reabren shell (proceso remoto nuevo, no se conserva estado) y
  los exec se reintentan en el siguiente sondeo.

## Multiplexación de canales

- Cada canal tiene su `Receiver` y su tarea; el fallo de un canal no cierra el
  transporte ni los demás canales.
- El transporte solo se declara muerto por `Disconnected` del `Handle` o por el
  keepalive; entonces todos los canales reciben `Disconnected` y entran en
  `Backoff`.
- Los errores de apertura de canal (p. ej. `MaxSessions`) se devuelven como
  `TerminalError::Channel`, no como fallo de transporte.

## Requisitos nuevos

- **TERM-9 (MUST)** autenticar con agente SSH enumerando identidades vía
  `SSH_AUTH_SOCK`, sin cargar claves privadas del disco.
- **TERM-10 (MUST)** mantener un único transporte por
  `SshConnectionKey` y multiplexar canales PTY/shell y exec sobre él.
- **TERM-11 (MUST)** reconectar automáticamente con backoff acotado y jitter,
  publicando `Reconnecting` sin bloquear la UI.
- **TERM-12 (SHOULD)** aislar fallos por canal: un exec o shell roto no derriba
  el transporte ni los demás canales.

## Cambios de puertos

- `TerminalBackend` se mantiene como contrato de la UI (`open/write/resize/close`).
- El puerto de aplicación es `SshConnectionManager` (transporte + canales).
  `SshTerminalBackend` y `SystemMetricsProbe` lo consumen; el probe usa `Exec`
  y cae a una conexión corta si el gestor no puede servir el host.
- El gestor se construye en el composition root de infraestructura; no se añade
  a `Dependencies` de la aplicación porque la UI no lo necesita (ISP).
- Fakes: `FakeSshConnectionManager` (canales en memoria, script de fallos) y
  `FakeSshConnector` (identidades de agente y resultados de auth) para tests de
  aplicación sin red.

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
- Verificación de host key: `known_hosts` con TOFU/strict; falta el prompt
  interactivo y el manejo visual de clave cambiada.
- Replay de shell y reconexión con backoff ya implementados; el estado del
  proceso remoto no se preserva.
- Windows/ConPTY sin probar.
