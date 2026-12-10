# Instalación — Arka Terminal

Guía para compilar, instalar y desinstalar Arka Terminal en Linux. La app es
100 % Rust y usa `eframe`/`egui`, así que necesita un entorno gráfico (X11 o
Wayland) y las bibliotecas de sistema habituales de una app de escritorio.

## Binarios precompilados

Si no quieres compilar, las releases publican binarios para Linux x86_64, macOS
arm64 y Windows x86_64 con sus checksums SHA-256:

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

## Datos y variables de entorno

Los datos viven en `~/.local/share/arka/` (o `$XDG_DATA_HOME/arka`):

- `arka.db` — SQLite con hosts, sesiones y perfil.
- `secrets.json` — solo si no hay keyring disponible; permisos `0600`.

| Variable | Uso |
| --- | --- |
| `ARKA_DATA_DIR` | Cambia el directorio de datos (pruebas o modo portable). |
| `ARKA_SSH_HOST_KEY_POLICY` | `tofu` (default) \| `strict` \| `insecure`. Controla la verificación de host key SSH contra `~/.ssh/known_hosts`. |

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

## Limitaciones conocidas

- No hay paquetes `.deb`/`.rpm`/Flatpak todavía; el script y el AppImage son las
  vías soportadas.
- El icono se instala solo en el tema `hicolor` (escalable). Temas que no
  hereden de `hicolor` pueden mostrarlo genérico.
- La integración con el menú depende de que el escritorio indexe
  `share/applications`; en sesiones mínimas puede requerir cerrar sesión.
