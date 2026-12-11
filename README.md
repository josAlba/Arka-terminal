# Arka Terminal

Cliente de terminal nativo escrito **100 % en Rust**. Une dos mundos:

- **Terminal local** con PTY real (como iTerm2 / Terminal.app).
- **Cliente SSH** con gestor de hosts al estilo Termius: búsqueda, tags,
  grupos, favoritos, duplicado, detección de endpoints repetidos e importación
  de `~/.ssh/config`. El editor muestra las huellas `SHA256:…` de `known_hosts`.
- **Snippets** de comandos reutilizables con tags, placeholders `{{var}}`,
  inserción en el composer y edición/borrado desde la sidebar.
- **Conexión rápida** sin guardar el host (sin métricas/git remoto efímeros).
- **Un solo transporte SSH por host**: shell y métricas comparten canales, con
  keepalive y reconexión automática que reabre las pestañas.
- **Métricas del servidor** en vivo: CPU por núcleo, RAM, carga, uptime,
  latencia, disco, red, GPU NVIDIA, contenedores y top de procesos, con
  historial, alertas por host y dashboard multi-host.
- **Contexto git**: detecta el repo, rama y estado sucio, tanto en la sesión
  local como en el host remoto; permite ver diff, stage/unstage, commit y
  cambiar o crear ramas.
- **Paneles divididos** (derecha/abajo) y pestañas reordenables por arrastre o
  menú contextual.
- **Búsqueda en el scrollback** con resaltado y navegación, historial de
  comandos por pestaña y autocompletado del composer.
- **SFTP**, reenvíos de puertos `-L`/`-R`, jump host (ProxyJump) y
  autenticación keyboard-interactive/2FA.
- **Apariencia configurable**: temas oscuro, claro y alto contraste, tamaño de
  fuente 12–24 px e interfaz en español o inglés.
- **Perfiles múltiples**, avatar local con recorte y caché offline de Gravatar,
  onboarding por pasos y sincronización cifrada por archivo.
- **Secretos en el keyring del sistema** con fallback a `secrets.json` (`0600`),
  cifrado opcional con passphrase (Argon2id + XChaCha20-Poly1305) y aviso de
  arranque si el keyring no está disponible.

> Estado: **beta funcional** con las 120 issues del backlog cerradas. Incluye
> terminal local/SSH, chat con imágenes inline, SFTP, reenvíos, jump host,
> OTP/2FA, métricas con GPU y alertas, git con worktrees/submodules, perfiles
> múltiples, paneles divididos, temas, i18n, tmux control, ConPTY, shell
> integration opt-in, sync cifrado, actualizaciones firmadas y apps nativas para
> Linux, macOS (Apple Silicon) y Windows.

## Capturas

![Vista principal](docs/screenshots/main.png)
*Chat, hosts, métricas y contexto git en la misma ventana.*

| | |
| :---: | :---: |
| ![Paleta de comandos](docs/screenshots/command-palette.png)<br>*Paleta de comandos (Ctrl+K)* | ![Editor de host](docs/screenshots/host-editor.png)<br>*Editor de host con bastión, alertas y known_hosts* |
| ![Paneles divididos](docs/screenshots/split-panes.png)<br>*Paneles divididos* | ![Tema claro](docs/screenshots/light-theme.png)<br>*Tema claro* |

![Onboarding](docs/screenshots/onboarding.png)
*Onboarding por pasos en el primer arranque.*

## Arranque rápido

```bash
cargo run -p arka-ui
```

La primera vez se abre el asistente de perfil (nombre → email/Gravatar → color →
resumen). Los datos viven en:

- Linux: `~/.local/share/arka/`
- Base de datos: `arka.db` (SQLite). Antes de migrar se guarda
  `arka.db.bak-vN-<ts>`; si está corrupta, se conserva
  `arka.db.corrupt-<ts>` y se crea una base nueva. `arka.lock` impide dos
  instancias escribiendo a la vez; al abrir se hace checkpoint WAL best-effort.
- Vault portable: `vault-export.json` con hosts/snippets/perfil, **sin
  contraseñas**; importación con deduplicación.
- Secretos: keyring del sistema (Secret Service/Keychain) con fallback a
  `secrets.json` (`0600`) si el keyring no está disponible
- Override para pruebas: `ARKA_DATA_DIR=/tmp/arka-dev`

## Instalación

Apps precompiladas para Linux, macOS (Apple Silicon, `.app`/`.dmg`) y Windows en
[**Releases**](https://github.com/josAlba/Arka-terminal/releases). Cada release
incluye checksums SHA-256; el proceso de publicación y las limitaciones
(macOS/Windows sin firmar) están en [`docs/releases.md`](docs/releases.md).

Para instalar Arka Terminal en el sistema (binario, entrada de escritorio e
icono):

```bash
sudo ./packaging/install-linux.sh
```

El script compila en release si hace falta y copia el binario como
`arka-terminal` en `/usr/local` (prefijo configurable con `DESTDIR`). Es
idempotente y no llama a `sudo` por su cuenta; también acepta la ruta de un
binario ya compilado. Requisitos, build de release, AppImage, variables de
entorno y desinstalación en [`docs/installation.md`](docs/installation.md).

## Comandos

```bash
cargo test --workspace          # dominio + aplicación + infra + UI
cargo fmt --all                 # formato
cargo clippy --workspace --all-targets -- -D warnings
cargo run -p arka-ui            # app de escritorio
```

Alias:

```bash
cargo xt   # test --workspace
cargo xci  # clippy estricto
```

## Arquitectura

Workspace con cuatro crates y una regla de dependencias estricta:

```
arka-ui ─────────────► arka-infrastructure ─────► arka-application ─────► arka-domain
   │                          │                          │
   └──────────────► arka-application ◄───────────────────┘
```

| Crate | Responsabilidad |
| --- | --- |
| `arka-domain` | Agregados, value objects e invariantes. Cero I/O. `Host`, `Session`, `ServerMetrics`, `Profile`, `GitContext`. |
| `arka-application` | CQRS: comandos, queries, buses, puertos (traits) y casos de uso. Tests con dobles en memoria. |
| `arka-infrastructure` | Adaptadores: SQLite, PTY local (`portable-pty`), SSH (`russh`), métricas (`sysinfo` + `/proc` por SSH), secretos, git CLI. |
| `arka-ui` | App nativa `egui`/`eframe`: onboarding, hosts, pestañas, chat/terminal, panel de métricas y barra git. |

Detalle completo en [`docs/architecture.md`](docs/architecture.md).

### Flujo CQRS

```
UI ──dispatch(CreateHost)──► CommandBus ──► CreateHostHandler ──► HostRepository (SQLite)
                                              └───────────────► SecretStore (0600)

UI ──query(ListHosts)─────► QueryBus ────► ListHostsHandler ───► HostView (read model)
```

- **Comandos**: mutan estado y devuelven un resultado (`HostId`, `TerminalOpened`…).
- **Queries**: solo leen y devuelven *views* serializables para la UI.
- Los handlers dependen de **puertos**, nunca de implementaciones concretas (SOLID/ISP).
- La UI no habla con SQLite, SSH ni PTY: solo con `Application`.

## Terminal local y SSH

- **Local**: `portable-pty` abre un PTY real, lanza `$SHELL` y conserva resize,
  colores y aplicaciones interactivas.
- **SSH**: `russh` (Rust puro) abre un canal con PTY y shell. Password, clave
  privada OpenSSH y agente SSH (`SSH_AUTH_SOCK`) soportadas. La verificación de
  host key existe con TOFU/strict y confirmación interactiva.
- **Chat**: la app conserva además un `vt100::Parser` para la vista real. En
  modo chat se limpian secuencias ANSI y se agrupa la salida por comando.

## Métricas

- **Local**: `sysinfo` (CPU global, RAM usada/total, load average, uptime).
- **Remoto**: un script POSIX sobre un canal `exec` de SSH lee `/proc/stat`,
  `/proc/meminfo`, `/proc/loadavg` y `/proc/uptime`; la latencia es el tiempo
  total del sondeo. La UI refresca cada 2 s y dibuja una sparkline de CPU.

## Git

`GitCliInspector` ejecuta `git -C <cwd>` para obtener raíz, rama, HEAD corto,
estado sucio y `ahead/behind`. También se escucha **OSC 7** para actualizar el
cwd cuando el shell lo reporta. La detección remota está pendiente (issue).

## Perfil y Gravatar

El perfil se guarda en SQLite. Con email se calcula el hash MD5 canónico y se
usa `https://www.gravatar.com/avatar/<hash>?d=identicon&s=200`; sin email se
dibujan iniciales con el color de acento elegido.

## Seguridad (importante)

- Las contraseñas se guardan preferentemente en el **keyring del sistema**
  (Secret Service/Keychain) vía `keyring` 4. Si no está disponible, se usa
  `secrets.json` (`0600`) como fallback, **sin cifrar**. En ese caso la app
  funciona y muestra un aviso de arranque; el cifrado del fallback sigue
  pendiente (ARK-002). Las contraseñas se mantienen en `Zeroizing<String>` y se
  borran al dropear.
- La host key SSH se verifica contra `~/.ssh/known_hosts` con política
  `ARKA_SSH_HOST_KEY_POLICY`:
  - `tofu` (por defecto): aprende hosts nuevos y rechaza un cambio de clave;
  - `strict`: exige que el host ya esté en `known_hosts`;
  - `insecure`: acepta cualquier clave (solo desarrollo).
  La app muestra un modal con host/puerto, estado (nueva/cambiada), huella
  `SHA256:…` y la ruta de `known_hosts`, y permite confiar o rechazar. Sin UI
  (tests/headless) TOFU conserva el autoaprendizaje; `strict` nunca aprende.
- No se registran secretos en logs.

### Variables de entorno

| Variable | Uso |
| --- | --- |
| `ARKA_DATA_DIR` | Cambia el directorio de datos (útil para pruebas/portable). |
| `ARKA_SSH_HOST_KEY_POLICY` | `tofu` \| `strict` \| `insecure` (default `tofu`). |

## Documentación y SDD

- [`docs/architecture.md`](docs/architecture.md)
- [`docs/installation.md`](docs/installation.md) — compilar, instalar y
  desinstalar en Linux.
- [`docs/performance.md`](docs/performance.md) — tamaño del binario, perfil de
  release y traza de arranque (`ARKA_STARTUP_TRACE`).
- [`docs/user-guide.md`](docs/user-guide.md) — guía práctica: primer arranque,
  terminal, hosts SSH, auth, métricas, git y snippets.
- [`docs/releases.md`](docs/releases.md) — publicar releases, builds
  reproducibles, checksums y rollback.
- [`docs/ux.md`](docs/ux.md) — inspiración iTerm2/Termius y decisiones de chat.
- [`docs/testing.md`](docs/testing.md) — TDD y test doubles.
- [`docs/configuration.md`](docs/configuration.md) — `config.json`, variables y modo portable.
- [`docs/smoke-tests.md`](docs/smoke-tests.md) — checklist manual antes de release.
- [`docs/accessibility.md`](docs/accessibility.md) — contraste, teclado y huecos.
- [`docs/adr/`](docs/adr/) — decisiones de arquitectura.
- [`specs/`](specs/) — especificaciones por feature (`spec.md`, `design.md`, `tasks.md`).
- [`AGENTS.md`](AGENTS.md) — reglas para agentes de IA.
- `.opencode/agents/` y `.opencode/commands/` — agentes y comandos `/spec`,
  `/plan`, `/tasks`, `/tdd`.

## Licencia

GPL-3.0-or-later. Ver [`LICENSE`](LICENSE).
