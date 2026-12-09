# ADR 0007 — Gestor de conexiones SSH multiplexadas

- Estado: implementado (transporte, canales, keepalive, métricas, reconexión y
  replay de shells; el estado del proceso remoto no se preserva)
- Fecha: 2026-12-09
- Supersede parcialmente: ADR 0003 (solo el ciclo de vida de la conexión)

## Contexto

Hoy `ssh::connect(...)` (`crates/arka-infrastructure/src/ssh.rs`) es la única
ruta de autenticación y cada consumidor abre su propio transporte:

- el probe de métricas abre un handshake + auth **en cada sondeo** (2 s);
- cada pestaña SSH abre y autentica su propia conexión;
- no hay keepalive ni reconexión: al caer el transporte la pestaña queda muerta
  y el usuario debe cerrarla y volver a conectar;
- `RemoteAuth::Agent` ya tiene flujo de autenticación con `AgentClient`
  (ARK-203); al escribir este ADR no había test end-to-end de agente;
- la verificación de host key se implementó en ARK-204 (`known_hosts` con
  `tofu`/`strict`), pero todavía no hay prompt interactivo ni UI de confirmación.

El coste es handshakes redundantes, latencia de métricas, límites de
`MaxSessions`/`MaxStartups` del servidor y una UX de reconexión manual.

## Decisión

Introducir un **puerto de aplicación** `SshConnectionManager` que posee el ciclo
de vida del transporte; la UI sigue hablando solo de `TerminalBackend`.

### Clave de conexión

```rust
pub struct SshConnectionKey {
    pub host_id: HostId,
    pub hostname: String,
    pub port: u16,
    pub username: String,
    pub auth_kind: SshAuthKind, // Password | PrivateKey | Agent
}
```

El gestor mantiene **un `russh::client::Handle<ClientHandler>` por clave**.
En `russh` 0.66.1 el `Handle` **no implementa `Clone`**; se comparte con
`Arc<Handle>` (es `Send + Sync`), así que los canales reutilizan transporte sin
duplicar handshake ni autenticación.

### Canales

Por conexión viva se abren múltiples canales:

- `open_shell(cols, rows)` → PTY + `request_shell` por pestaña;
- `open_exec(command)` → canal exec por sondeo de métricas;
- `close_channel(id)` cierra solo ese canal.

Cada canal tiene su propio `Receiver` de eventos y su propio `JoinHandle`; un
fallo de canal (exec roto, shell con EOF) **no** derriba el transporte ni los
demás canales. El gestor decide cuándo el transporte completo está muerto
(`Disconnected`/keepalive fallido) y entonces reconecta.

### Keepalive

Un único **owner de keepalive** por transporte envía `keepalive` periódico
(configurable, por defecto 30 s) y marca el transporte caído tras N fallos. No
hay keepalive por canal. El owner corre en el runtime dedicado del adaptador,
nunca en el hilo de UI.

### Reconexión (máquina de estados del adaptador)

```
Connected -> Disconnected -> Backoff { attempt, next_at } -> Reconnecting
                                                            -> Connected
                                                            -> Failed
```

- `Backoff` usa exponencial acotada (base 500 ms, techo 30 s) **con jitter**
  (±20 %) para evitar sincronización de reintentos.
- Es **bounded en el intervalo y en intentos**: base 500 ms, techo 30 s, jitter
  ±20 %, máximo 8 intentos (≈2 min) y parada inmediata si no quedan canales. Al
  agotarse publica `Failed`; el usuario puede reconectar manualmente.
- El adaptador **duerme en su runtime** y publica eventos; nunca bloquea el hilo
  egui. La UI drena `try_recv` como hoy.
- Al reconectar se reabren los canales vivos: shell por pestaña (nueva shell, el
  estado del proceso remoto no se preserva) y exec se reintenta en el siguiente
  sondeo. No se persiste la reconexión en SQLite: el estado es **solo de UI**
  (`TabStatus::Reconnecting`); `SessionStatus` de dominio no cambia.

### Autenticación con agente SSH (russh 0.66.1)

Flujo verificado contra la API del crate:

```rust
use russh::keys::agent::client::AgentClient;

let mut agent = AgentClient::connect_env().await?; // SSH_AUTH_SOCK; o connect_uds(path)
let identities = agent.request_identities().await?;
for identity in identities {
    let key = identity.public_key().into_owned(); // ssh_key::PublicKey
    let hash = session.best_supported_rsa_hash().await?.flatten();
    if session
        .authenticate_publickey_with(username, key, hash, &mut agent)
        .await?
        .success()
    {
        return Ok(session);
    }
}
bail!("el agente no ofreció ninguna identidad aceptada");
```

`AgentClient` satisface el `auth::Signer` que exige
`authenticate_publickey_with`; no se carga ninguna clave privada desde disco.

## Alternativas

| Alternativa | Ventaja | Coste | Veredicto |
|---|---|---|---|
| Conexión por sondeo (actual) | aislada, simple | handshake+auth cada 2 s, límites del servidor, sin reconexión | descartada |
| Una sesión SSH por pestaña, sin gestor | menos acoplamiento entre pestañas | sin multiplexación, keepalive/reconnect duplicados, métricas siguen aparte | descartada |
| Una conexión global única | mínimo coste | un fallo tumba todas las pestañas; no escala a hosts distintos | descartada |
| **Gestor por clave + N canales (elegida)** | un handshake, reconexión y keepalive únicos, aislamiento por canal | blast radius compartido a nivel transporte, más estado en el adaptador | aceptada |

## Consecuencias y riesgos

- **Blast radius**: un fallo del transporte afecta a todos los canales de esa
  clave. Mitigación: reconexión automática + aislamiento de canales; el usuario
  ve `Reconnecting` por pestaña.
- **API drift**: `russh` es 0.x; el flujo de agente y `authenticate_publickey_with`
  pueden cambiar entre versiones. Aislado en un único módulo del adaptador.
- **Host key**: ARK-204 ya verifica `known_hosts` con TOFU/strict, pero falta el
  prompt interactivo y la UI de clave cambiada. No presentar la conexión como
  "segura" hasta cerrar esa UX.
- **Cambios de tipos**: `TerminalEvent` gana `Reconnecting { attempt, next_at }`
  (y opcional `ConnectionRestored`); `TabStatus` gana `Reconnecting`. Se difieren
  de `SessionStatus` para no tocar persistencia.
- **Persistencia**: se recomienda **no** persistir reconexión; al reiniciar la
  app las sesiones no se reabren automáticamente (decisión abierta si se quiere
  "restore on launch").
- **Coste de canales**: hay que respetar `MaxSessions`; si el servidor rechaza un
  canal se devuelve error de canal, no de transporte, y la UI lo muestra.
