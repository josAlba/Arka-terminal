# Arquitectura — Arka Terminal

## 1. Objetivos

- App de escritorio nativa, **100 % Rust**.
- Terminal local y SSH con la misma experiencia.
- Vista de chat + terminal real (dos modos sobre la misma sesión PTY).
- Métricas de CPU, RAM, carga, uptime y latencia por sesión.
- Perfil local con Gravatar y onboarding de primer arranque.
- Detección de repo git, rama y estado.
- Base de código testeable, con dominio aislado de la infraestructura.

No objetivos por ahora: sincronización multi-dispositivo, colaboración en vivo,
SFTP, reenvío de puertos ni servidor remoto.

## 2. Capas y regla de dependencias

```
┌──────────────────────────────────────────────────────────────┐
│ arka-ui (eframe/egui)                                        │
│  onboarding · sidebar · tabs · chat/raw · métricas · git     │
└───────────────┬──────────────────────────────┬───────────────┘
                │ Application (CQRS)           │ ArkaRuntime
┌───────────────▼──────────────────────────────▼───────────────┐
│ arka-application                                             │
│  CommandBus / QueryBus · handlers · ports · views · OSC7     │
└───────────────┬──────────────────────────────▲───────────────┘
                │ ports (traits)               │
┌───────────────▼──────────────────────────────┴───────────────┐
│ arka-infrastructure                                          │
│  SQLite · Keyring/FileSecretStore · LocalPty · SshTerminal · Metrics │
│  GitCliInspector · SystemClock · UuidIds                     │
└──────────────────────────────┬───────────────────────────────┘
                               │ usa
┌──────────────────────────────▼───────────────────────────────┐
│ arka-domain (puro)                                           │
│  Host · Session · ServerMetrics · Profile · GitContext       │
└──────────────────────────────────────────────────────────────┘
```

Regla: las flechas de dependencia solo apuntan hacia dentro. El dominio no
importa nada del workspace. La aplicación no conoce adaptadores. La UI no habla
con SQLite/SSH/PTY; solo con `Application` y sus puertos.

## 3. Dominio

### Host (agregado raíz)

- `HostId` (UUID v4), `DisplayName`, `Hostname`, `Port`, `Username`,
  `AuthMethod` (`Agent | Password | PrivateKey { path }`), `Tag`, `GroupName`.
- Invariantes: nombre 1..=64, hostname no vacío y sin espacios, puerto 1..=65535,
  usuario sin separadores, tags sin comas.
- `Host::create` valida y normaliza; `apply_update` mantiene el id y mueve
  `updated_at`; `restore` rehidrata desde persistencia.
- Los secretos **no** viven en el agregado: solo el método de autenticación.

### Session

- `SessionId`, `SessionTarget::{Local, Remote{host_id}}`,
  `SessionStatus::{Connecting, Connected, Closed, Failed}`.
- Guarda `cwd` (actualizado por OSC 7), `opened_at`, `last_activity_at`,
  `closed_at`. Transiciones inválidas son idempotentes o devuelven error.

### ServerMetrics

Value object inmutable: CPU 0..=100, RAM usada ≤ total, load average opcional,
uptime opcional, latencia ≥ 0, `captured_at`. Calcula porcentaje de RAM y
formatea bytes/uptime.

### Profile

- `ProfileId`, `ProfileName`, `Email` (normalizado), `AccentColor` (#RRGGBB),
  `AvatarSource::{Gravatar{hash}, Initials, LocalFile{path}}`.
- `gravatar_hash` = MD5 del email trim+lowercase.
- `initials()` para el fallback sin conexión.

### GitContext / WorkspaceContext

`GitContext` (raíz, rama, HEAD, dirty, ahead, behind) y `WorkspaceContext`
(path + git opcional). `summary()` produce `main* ↑2 ↓1`.

## 4. Aplicación (CQRS)

### Buses

`CommandBus` y `QueryBus` guardan handlers type-erased:

```rust
type BoxedCommandHandler<C> =
    Box<dyn Fn(C) -> Result<<C as Command>::Output, ApplicationError> + Send + Sync>;
```

El registro se hace en `Application::new`; el despacho resuelve por `TypeId` y
hace `downcast_ref`. Un comando sin handler devuelve
`ApplicationError::HandlerNotRegistered`.

### Comandos

| Comando | Salida | Efectos |
| --- | --- | --- |
| `CreateHost` | `HostId` | valida, guarda host y contraseña |
| `UpdateHost` | `()` | rota/borra secreto, actualiza host |
| `DeleteHost` | `()` | borra host y secreto |
| `SaveProfile` | `ProfileId` | upsert del perfil único |
| `ConnectHost` | `TerminalOpened` | resuelve auth, crea sesión, abre SSH |
| `OpenLocalTerminal` | `TerminalOpened` | crea sesión y PTY local |
| `WriteToSession` | `()` | bytes al PTY/canal SSH |
| `ResizeSession` | `()` | `window_change` / `PtySize` |
| `CloseSession` | `()` | cierra backend y persiste estado |
| `CollectMetrics` | `ServerMetrics` | sondeo local o SSH |
| `InspectWorkspace` | `WorkspaceContext` | git CLI sobre un path |

### Queries

`ListHosts`, `GetHost`, `GetProfile`, `ListSessions`, `GetSession`. Devuelven
views (`HostView`, `ProfileView`, `SessionView`) con strings serializables para
la UI; nunca exponen agregados mutables.

### Puertos

- `HostRepository`, `ProfileRepository`, `SessionRepository`.
- `SecretStore` (keyring del sistema con fallback a archivo).
- `TerminalBackend` (`open/write/resize/close`) con `TerminalSpec` y
  `TerminalEvent::{Connected, Data, Disconnected, Error}`.
- `MetricsProbe` con `MetricsTarget::{Local, Remote}`.
- `WorkspaceInspector`.
- `Clock`, `IdGenerator`.

Los tests de `host_flow.rs` implementan todos los puertos con dobles en memoria
y un `FakeTerminal`, lo que permite probar CQRS sin red ni disco.

## 5. Infraestructura

### SQLite (`SqliteStore`)

- `PRAGMA journal_mode=WAL`, tablas `hosts`, `profile`, `sessions`, `snippets`.
- Migraciones con `PRAGMA user_version`; una DB de versión futura se rechaza.
- Antes de migrar se copia la DB y sus sidecars a `<db>.bak-vN-<ts>` (0600); si
  el backup falla, no se migra.
- DB y sidecars `-wal`/`-shm` a `0600`; directorio `0700`.
- `arka.lock` con lock exclusivo evita dos instancias escribiendo; el guard vive
  en `ArkaRuntime` y se libera al cerrar.
- Al abrir se ejecuta `PRAGMA wal_checkpoint(TRUNCATE)` best-effort (un checkpoint
  busy con lectores activos no impide arrancar).
- Export/import del vault en JSON versionado (`vault-export.json`) con hosts,
  snippets y perfil; nunca incluye secretos. Importa con deduplicación y errores
  por elemento sin abortar.
- Si el archivo no es una DB válida, se renombra a `<db>.corrupt-<ts>` (con sus
  sidecars) y se crea una DB nueva; `recovered_from()` alimenta el banner de
  arranque con la ruta del backup.
- Upsert de hosts, `DELETE+INSERT` transaccional para el perfil único.
- Tags y auth se serializan; timestamps RFC 3339.
- Una sola conexión protegida por `Mutex`; suficiente para la app monousuario.

### Secretos (`FallbackSecretStore`)

- Preferencia: keyring del sistema (`keyring` 4, Secret Service/Keychain) con
  servicio `arka-terminal` y usuario = UUID del host.
- Fallback: `secrets.json` `{ "<host-uuid>": "password" }`, `0600`, escritura
  atómica con rename. Se usa si el keyring no está disponible o falla; también
  permite leer vaults antiguos.
- Al guardar, no se escribe en ambos si el keyring funciona.
- Cifrado opcional del fallback (`secrets_encryption: "passphrase"`): sobre
  JSON con `{ version, kdf, salt, nonce, ciphertext }`, clave Argon2id
  (19 MiB, 2 iteraciones, 1 hilo) y XChaCha20-Poly1305, permisos `0600`.
  La passphrase solo llega por `ARKA_SECRETS_PASSPHRASE` o
  `ARKA_SECRETS_PASSPHRASE_FILE`; si el cifrado está activo y falta, el
  arranque falla con un error claro. Los archivos en claro siguen leyéndose y
  se migran al siguiente guardado.
- Sin cifrado configurado, al arrancar se avisa si el keyring no está
  disponible. Migrar a keyring es progresivo al volver a guardar cada contraseña.

### Terminal local (`LocalPtyBackend`)

- `portable-pty`: `openpty`, `spawn_command`, `take_writer`,
  `try_clone_reader`.
- Hilo lector → `mpsc<TerminalEvent>`; el escritor se usa desde la UI.
- `resize` propaga `PtySize`; `close` mata el hijo y libera el PTY.

### SSH (`SshTerminalBackend` + `RusshConnectionManager`)

- `RusshConnectionManager` (infra) posee un runtime tokio y un `Arc<Handle>` por
  `SshConnectionKey`; `RepositoryAuthResolver` resuelve password/clave/agente
  desde host + secret store.
- `SshTerminalBackend` es un adaptador fino: `open/write/resize/close` se mapean
  a `SshChannelId`; los eventos se traducen a `TerminalEvent` en un hilo.
- `open_channel` no bloquea: registra el canal y lanza la tarea de conexión.
- Canales shell/exec independientes; un fallo de canal no derriba el transporte.
- `SystemMetricsProbe` ya usa el canal `exec` del gestor; si no hay transporte
  vivo, cae a una conexión corta acotada por timeout.
- Keepalive, supervisor de reconexión con backoff/jitter y replay de shells con
  estado «Reconectando» ya implementados. El replay abre una shell nueva: el
  proceso remoto anterior no se conserva.
- `known_hosts` con TOFU/strict e auth por agente ya implementados; falta el
  prompt interactivo de host key (TOFU) y keyboard-interactive.

### Métricas (`SystemMetricsProbe`)

- Local: `sysinfo` con dos refrescos de CPU separados por
  `MINIMUM_CPU_UPDATE_INTERVAL`.
- Remoto: `Exec` del script POSIX sobre el transporte SSH compartido (mismo
  handshake que la pestaña); la latencia es el tiempo total del sondeo.
- El script detecta el SO: Linux (`/proc`) y macOS (`top`, `vm_stat`, `sysctl`).
  FreeBSD/OpenBSD reciben un error explícito «no soportado», nunca cifras falsas.
- Linux añade CPU por núcleo, uso del disco raíz y contadores acumulados de red;
  macOS los omite (ausencia explícita, sin inventar).
- Fallback: si el gestor no puede servir el host, se abre una conexión corta
  con timeout de 15 s; el panel muestra el error combinado si ambas fallan.
- Límite: un transporte recién caído hace que el siguiente sondeo use el
  fallback hasta que la oleada de reconexión lo recupere.

### Git (`GitCliInspector` + `SshRemoteGitInspector`)

- Local: `git -C <path> rev-parse/status/rev-list` como subproceso. Detecta
  worktrees y submodules gratis; si no hay repo devuelve `git: None`.
- Remoto: `SshRemoteGitInspector` ejecuta el mismo conjunto por un canal `exec`
  del transporte SSH compartido, con timeout de 10 s y quoting de path.
- `InspectRemoteWorkspace { host_id, path }` resuelve el host y delega en el
  puerto `RemoteWorkspaceInspector`.
- `GitOperations` (local) expone status/diff/stage/unstage/commit; la UI abre
  un modal «Cambios» con lista, diff monoespaciado y mensaje de commit.
- `GetKnownHostKeys { host_id }` lee `known_hosts` (`KnownHostsInspector`) y el
  editor muestra algoritmo + `SHA256:…` por clave; nunca expone material privado.
- UI: `GitPanel` tiene target local/remoto y despacha el comando en un hilo; el
  chip muestra repo/rama/dirty y nunca mezcla el repo local con una pestaña
  remota. Sin OSC 7, el path remoto cae a `"."` (home del exec).
- No se interpola input de usuario sin quoting; el local usa argumentos
  separados.

## 6. UI y concurrencia

- Un único hilo de UI (egui). Cada frame:
  1. drena eventos de terminal de todas las pestañas;
  2. drena resultados de métricas;
  3. drena el resultado de git;
  4. pinta paneles;
  5. pide repintado cada ~450 ms.
- Los sondeos de métricas y git corren en hilos cortos con `mpsc`.
- Las sesiones SSH corren en el runtime tokio de infraestructura.
- El parser `vt100` vive en la pestaña (hilo UI) y recibe copias de los bytes.
- El modo chat reutiliza esos bytes, limpia ANSI y agrupa por comando.

### Layout

- Top bar: marca, acciones, perfil.
- Sidebar: perfil, terminal local, búsqueda y hosts (tags/grupo).
- Central: pestañas y sesión activa (chat o terminal).
- Panel derecho: CPU, RAM, latencia, carga, uptime, sparkline.
- Status bar: directorio de datos, git (rama/dirty/ahead/behind), métricas
  resumidas de la sesión activa.

## 7. Errores

- Dominio: `HostError`, `MetricsError`, `SessionError`, `ProfileError`.
- Aplicación: `ApplicationError` envuelve dominio, repositorio, secretos,
  terminal, probe y workspace con `#[from]`.
- Infraestructura: mapea errores nativos a `RepositoryError`,
  `TerminalError`, `ProbeError`, `SecretError`.
- UI: muestra toasts y mensajes de sistema en el chat; nunca solo `stderr`.

## 8. Decisiones

- [ADR 0001](adr/0001-rust-workspace-ddd-cqrs.md)
- [ADR 0002](adr/0002-egui-native-ui.md)
- [ADR 0003](adr/0003-russh-and-pty.md)
- [ADR 0004](adr/0004-sqlite-and-file-secrets.md)
- [ADR 0005](adr/0005-chat-first-terminal.md)
- [ADR 0006](adr/0006-git-context-via-cli.md)

## 9. Limitaciones conocidas

Ver `ISSUES.local.md` (no versionado). Resumen: el fallback de secretos a archivo
solo se cifra si se configura una passphrase; falta keyboard-interactive, shell
integration y SFTP/port forwarding; el chat usa heurísticas de prompt; y quedan
features grandes de producto (jump host, restore de pestañas, i18n).
