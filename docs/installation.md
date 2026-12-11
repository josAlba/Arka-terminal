# Instalación — Arka Terminal

Guía para compilar, instalar y desinstalar Arka Terminal. La app es 100 % Rust y
usa `eframe`/`egui` con el renderer `wgpu`, así que necesita un entorno gráfico y
controladores GPU compatibles. Linux es la vía principal (X11 o Wayland);
macOS y Windows tienen secciones propias más abajo.

## Binarios precompilados

Si no quieres compilar, las releases publican una app nativa para Linux x86_64,
macOS arm64 (`.app` y `.dmg`) y Windows x86_64 (`.exe` sin consola) con sus
checksums SHA-256:

- Descargas: <https://github.com/josAlba/Arka-terminal/releases>
- Procedimiento de publicación, nombres de artefacto, verificación de checksums
  y limitaciones (macOS/Windows sin firmar): [`docs/releases.md`](releases.md).

En Linux, el `.tar.gz` contiene solo el binario `arka`, `README.md` y `LICENSE`;
las bibliotecas del sistema siguen siendo necesarias (ver abajo) y la
instalación en el escritorio se hace con `packaging/install-linux.sh`.

## Requisitos

- **Linux x86_64** (probado en distribuciones con X11 y Wayland).
- **Rust** estable; el repo fija la toolchain en `rust-toolchain.toml`, así que
  `rustup` la descarga sola. `cargo` debe estar en `PATH`.
- **Toolchain nativa**: `cc`, `pkg-config` y las cabeceras de las bibliotecas
  que se listan abajo.
- **Entorno gráfico**: servidor X11 o Wayland con OpenGL/EGL. Sin sesión
  gráfica la app no arranca.
- **DBus + Secret Service (opcional)**: si existe un keyring (GNOME Keyring,
  KWallet con `kwalletd`), las contraseñas se guardan ahí. Si no, la app
  funciona igual y usa `secrets.json` (`0600`) como fallback.

Bibliotecas por distribución (nombres aproximados):

| Distribución | Paquetes |
| --- | --- |
| Debian/Ubuntu | `libx11-dev libxcursor-dev libxi-dev libxrandr-dev libxkbcommon-dev libwayland-dev libgl1-mesa-dev libegl1-mesa-dev libfontconfig1-dev libfreetype6-dev` |
| Fedora | `libX11-devel libXcursor-devel libXi-devel libXrandr-devel libxkbcommon-devel wayland-devel mesa-libGL-devel mesa-libEGL-devel fontconfig-devel freetype-devel` |
| Arch | `libx11 libxcursor libxi libxrandr libxkbcommon wayland mesa fontconfig freetype2` |

En Debian/Ubuntu también hacen falta `build-essential` y `pkg-config`.

## Compilar y ejecutar

```bash
# Desarrollo: compila y abre la app
cargo run -p arka-ui

# Build de release (binario en target/release/arka)
cargo build --release -p arka-ui
```

El paquete se llama `arka-ui` y el binario resultante es `arka`; al instalarlo
se renombra a `arka-terminal` para que coincida con la entrada de escritorio.

### Windows y ConPTY

En Windows, el terminal local usa `portable-pty`, que se apoya en **ConPTY**
(Windows 10 1809+). Si `SHELL` no está definido se usa `%COMSPEC%`
(`cmd.exe`); PowerShell también funciona si lo configuras como shell. La CI
compila y ejecuta los tests en `windows-latest`.

Limitaciones: la integración de shell automática es solo para bash/zsh
locales; en Windows no se inyecta nada. Los artefactos siguen sin firma.

### Diagnóstico y datos

Si activas `crash_reports`/`telemetry` en `config.json`, los informes y
contadores se guardan **solo** en el directorio de datos (`crashes/`,
`telemetry.json`); no se suben a ningún servidor. Consulta
`docs/configuration.md`.

### Tamaño y arranque

El perfil `release` usa LTO thin, una sola codegen unit, `strip = "symbols"` y
`panic = "abort"` para reducir el binario (~8 % medido, ARK-1007); el build
de release tarda más que el de desarrollo. Para medir:

```bash
ls -lh target/release/arka
ARKA_STARTUP_TRACE=1 ./target/release/arka 2> /tmp/arka-startup.log
```

La traza imprime las fases (config, base de datos, secretos, keyring,
adaptadores y primer frame) solo en stderr y solo cuando la variable está
activa; sin ella no cambia nada. Detalles, cifras y benchmarks en
[`docs/performance.md`](performance.md).

## Instalar en el sistema

El script `packaging/install-linux.sh` instala el binario, la entrada de
escritorio y el icono. Es idempotente: se puede ejecutar varias veces y
sobrescribe lo anterior. **No llama a `sudo`**; pásalo tú si hace falta.

```bash
# Compila si falta target/release/arka y luego instala
sudo ./packaging/install-linux.sh

# Instalar un binario ya compilado
sudo ./packaging/install-linux.sh ./target/release/arka

# Instalar en otro prefijo (por defecto /usr/local)
sudo DESTDIR=/opt/arka ./packaging/install-linux.sh
```

Qué instala, con el prefijo por defecto (`/usr/local`):

| Archivo | Destino |
| --- | --- |
| Binario `arka` | `/usr/local/bin/arka-terminal` |
| Entrada de escritorio | `/usr/local/share/applications/arka-terminal.desktop` |
| Icono | `/usr/local/share/icons/hicolor/scalable/apps/arka-terminal.svg` |

Al terminar, el script refresca las cachés de escritorio e iconos si
`update-desktop-database` y `gtk-update-icon-cache` están disponibles, e imprime
los siguientes pasos. Para lanzarla: `arka-terminal` o el menú de aplicaciones
("Arka Terminal").

Ojo: aquí `DESTDIR` actúa como **prefijo raíz**, no como el `DESTDIR` de
staging de los Makefiles. `DESTDIR=/tmp/pkg` instala en `/tmp/pkg/bin`,
`/tmp/pkg/share/applications`, etc. Para empaquetar en un AppDir, usa algo como
`DESTDIR="$PWD/AppDir/usr"`.

## AppImage (experimental)

Hay una receta best-effort para
[AppImageBuilder](https://appimage-builder.readthedocs.io) en
`packaging/arka-terminal.AppImageBuilder.yml`:

```bash
cargo build --release -p arka-ui
appimage-builder --recipe packaging/arka-terminal.AppImageBuilder.yml
./arka-terminal-x86_64.AppImage
```

La receta copia el binario al AppDir con el nombre `arka-terminal`, junto a la
entrada de escritorio y el icono, y empaqueta las bibliotecas de X11/Wayland,
OpenGL y fuentes. Las dependencias de `apt.include` están pensadas para Ubuntu
24.04; ajústalas si construyes en otra distribución. Considera el AppImage
como una vía secundaria: no está probado en todas las distros.

## macOS (bundle `.app`)

La release de macOS publica un zip con el ejecutable `arka` (arm64 y **sin
firma de distribución**), no un `.app`. Para tener una app normal, con icono y
doble clic, genera el bundle en local.

Requisitos:

- **macOS 11 Big Sur o superior** (`LSMinimumSystemVersion` del bundle).
- **Xcode Command Line Tools** para el enlazador: `xcode-select --install`.
- **Rust estable**; `rustup` instala la toolchain que fija
  `rust-toolchain.toml`.
- **Apple Silicon (arm64)**: es la única arquitectura publicada. En Intel se
  puede intentar compilar, pero no está probado ni se publica artefacto.

```bash
cargo build --release -p arka-ui
./packaging/macos-bundle.sh                     # usa target/release/arka
./packaging/macos-bundle.sh /ruta/al/arka      # binario ya compilado
ARKA_APP_DIR="$PWD/dist/Arka Terminal.app" ./packaging/macos-bundle.sh
```

El bundle se crea en `dist/Arka Terminal.app` (segundo argumento o
`ARKA_APP_DIR` para cambiarlo) con esta estructura:

| Ruta | Contenido |
| --- | --- |
| `Contents/MacOS/arka-terminal` | Binario `arka` renombrado y ejecutable. |
| `Contents/Info.plist` | Generado desde `packaging/arka-terminal.Info.plist`: `CFBundleName`, identificador `dev.arka.terminal`, ejecutable, icono y `LSMinimumSystemVersion`. |
| `Contents/Resources/` | `arka-terminal.svg` y, si existen en `packaging/`, `arka-terminal.png` / `.icns`. |

La versión de `Info.plist` sale de `ARKA_VERSION` o del último tag
`git describe` (sin la `v`). Para abrirla:

```bash
open "dist/Arka Terminal.app"
# o el binario directamente:
"dist/Arka Terminal.app/Contents/MacOS/arka-terminal"
```

**Firma y notarización.** El script firma **ad-hoc**
(`codesign --force --deep --sign -`) si `codesign` está disponible. Eso basta
para que el binario arranque en Apple Silicon, pero **no** es una firma
Developer ID y **no hay notarización**: `spctl --assess` rechazará el bundle y
Gatekeeper avisará. No se ha implementado firma ni notarización en el CI.

**Gatekeeper.** Si el `.app` viene de un zip descargado, macOS le añade
cuarentena y puede negarse a abrirlo. Opciones:

```bash
# Quitar la cuarentena solo de este bundle
xattr -dr com.apple.quarantine "dist/Arka Terminal.app"
open "dist/Arka Terminal.app"
```

También puedes hacer clic derecho → **Abrir**, o en macOS recientes permitirlo
desde **Ajustes → Privacidad y seguridad → Abrir igualmente**. El binario suelto
del zip de la release tiene la misma limitación.

Datos en macOS: `~/Library/Application Support/dev.arka.Arka/` (o
`ARKA_DATA_DIR`). Las contraseñas usan el **Llavero** (Keychain) del sistema.

## Windows (zip portable)

Requisitos:

- **Windows 10/11 x86_64**.
- **Rust estable** y las **Build Tools de Visual Studio** con "Desarrollo de
  escritorio con C++" (toolchain MSVC y enlazador).
- **GPU con Direct3D 12 o Vulkan**: `eframe` usa `wgpu`; en máquinas virtuales
  sin aceleración gráfica la ventana puede no abrirse.

La release publica un zip **sin firmar** que se extrae en
`arka-terminal-vX.Y.Z\` y contiene `arka.exe`, `README.md` y `LICENSE`. Es
portable: no hay instalador, entrada en el menú Inicio ni actualizaciones
automáticas.

```powershell
Expand-Archive .\arka-terminal-vX.Y.Z-windows-x86_64.zip -DestinationPath .
.\arka-terminal-vX.Y.Z\arka.exe
```

Si el zip vino de internet, desbloquéalo antes de extraer (o usa el botón
**Desbloquear** en las propiedades del archivo):

```powershell
Unblock-File .\arka-terminal-vX.Y.Z-windows-x86_64.zip
```

**SmartScreen.** Al no haber firma Authenticode, Windows puede mostrar
"Windows protegió su PC". Comprueba el SHA-256 contra
`SHA256SUMS-windows-x86_64.txt` y elige **Más información → Ejecutar de todas
formas**. No se ha implementado firma de código ni instalador.

**Empaquetar en local.** El script reproduce el zip desde un binario compilado:

```powershell
cargo build --release -p arka-ui
pwsh -File .\packaging\windows-package.ps1
pwsh -File .\packaging\windows-package.ps1 -Binary .\target\release\arka.exe -Version v0.2.0
```

Genera `dist\arka-terminal-<versión>-windows-x86_64.zip` (con
`arka-terminal\arka.exe`, `README.md` y `LICENSE`), su
`SHA256SUMS-windows-x86_64.txt` y un resumen por consola. Funciona con
PowerShell 7 (`pwsh`) y con Windows PowerShell 5.1 (`powershell -File ...`); el
script es solo ASCII para evitar problemas de codificación.

Datos en Windows: `%APPDATA%\arka\Arka\data\` (o `ARKA_DATA_DIR`). Las
contraseñas usan el **Administrador de credenciales** del sistema.

## Datos y variables de entorno

Los datos viven en el directorio de datos del proyecto (`ARKA_DATA_DIR` lo
sobrescribe). Por defecto:

| Plataforma | Directorio |
| --- | --- |
| Linux | `~/.local/share/arka/` (o `$XDG_DATA_HOME/arka`) |
| macOS | `~/Library/Application Support/dev.arka.Arka/` |
| Windows | `%APPDATA%\arka\Arka\data\` |

- `arka.db` — SQLite con hosts, sesiones y perfil.
- `secrets.json` — solo si no hay keyring disponible; permisos `0600`.

| Variable | Uso |
| --- | --- |
| `ARKA_DATA_DIR` | Cambia el directorio de datos (pruebas o modo portable). |
| `ARKA_SSH_HOST_KEY_POLICY` | `tofu` (default) \| `strict` \| `insecure`. Controla la verificación de host key SSH contra `~/.ssh/known_hosts`. |
| `ARKA_STARTUP_TRACE` | `1` imprime fases de arranque en stderr (diagnóstico local, sin telemetría). Ver [`performance.md`](performance.md). |

## Desinstalar

```bash
# Quitar binario, entrada de escritorio e icono (mismo PREFIX que al instalar)
sudo rm -f /usr/local/bin/arka-terminal \
           /usr/local/share/applications/arka-terminal.desktop \
           /usr/local/share/icons/hicolor/scalable/apps/arka-terminal.svg

# Opcional: refrescar cachés
sudo update-desktop-database /usr/local/share/applications || true
sudo gtk-update-icon-cache --force /usr/local/share/icons/hicolor || true
```

Los datos **no** se borran automáticamente. Si quieres eliminar también perfil,
hosts y secretos:

```bash
rm -rf "${XDG_DATA_HOME:-$HOME/.local/share}/arka"
```

> Aviso: ese último comando es destructivo e irreversible; asegúrate de que no
> necesitas la base de datos ni los secretos guardados.

Para un AppImage basta con borrar el archivo `.AppImage`; sus datos siguen en
el directorio indicado arriba.

En macOS, borra el bundle (`rm -rf "dist/Arka Terminal.app"`) y, si quieres,
`~/Library/Application Support/dev.arka.Arka`. En Windows, borra la carpeta
extraída (`arka-terminal\` o `arka-terminal-vX.Y.Z\`) y, opcionalmente,
`%APPDATA%\arka`. Los datos no se eliminan al desinstalar el binario.

## Limitaciones conocidas

- No hay paquetes `.deb`/`.rpm`/Flatpak todavía; el script y el AppImage son las
  vías soportadas en Linux.
- El icono se instala solo en el tema `hicolor` (escalable). Temas que no
  hereden de `hicolor` pueden mostrarlo genérico.
- La integración con el menú depende de que el escritorio indexe
  `share/applications`; en sesiones mínimas puede requerir cerrar sesión.
- **macOS sin firma Developer ID ni notarización.** El bundle local se firma
  ad-hoc; el zip de la release lleva el binario sin firma de distribución.
  Gatekeeper puede bloquearlo (ver arriba). Solo se publica arm64.
- **Windows sin Authenticode ni instalador.** Es un zip portable; SmartScreen
  puede avisar y no hay entrada en el menú Inicio ni auto-update.
- **Icono de macOS genérico por defecto.** El repo incluye el SVG, pero no hay
  PNG/`.icns`; añade `packaging/arka-terminal.png` para que el script genere el
  `.icns` con `sips`/`iconutil`.
