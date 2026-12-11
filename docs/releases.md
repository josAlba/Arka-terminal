# Releases — Arka Terminal

Guía para publicar binarios de Arka Terminal, reconstruirlos de forma
reproducible y verificar su integridad. El workflow
[`.github/workflows/release.yml`](../.github/workflows/release.yml) construye y
sube los artefactos a la release del tag; **no publica en crates.io** ni usa
secretos.

Página de descargas:
<https://github.com/josAlba/Arka-terminal/releases>

## Publicar una versión

El disparador normal es un tag `v*`. Usa versionado semántico y crea un tag
anotado para que quede la fecha y el autor:

```bash
git checkout main
git pull --ff-only
git tag -a v0.1.0 -m "Arka Terminal v0.1.0"
git push origin v0.1.0
```

Al hacer push del tag, `.github/workflows/release.yml` se ejecuta y crea (o
actualiza) la release de ese tag con los binarios, sus checksums y las notas
generadas automáticamente desde los commits.

Para reconstruir una release ya publicada sin crear otro tag:

1. Abre **Actions → Release → Run workflow**.
2. Indica en `tag` el tag existente (por ejemplo `v0.1.0`).
3. El workflow hace checkout de ese tag y vuelve a subir los artefactos.

El input se valida contra `^v[0-9]`; un valor como `main` o `0.1.0` falla
antes de compilar. Si el tag no existe, el checkout falla.

### Qué hace el workflow

| Paso | Detalle |
| --- | --- |
| Disparadores | Push de tags `v*` y `workflow_dispatch` con input `tag`. |
| Matriz | `ubuntu-latest`, `macos-latest`, `windows-latest`. |
| Dependencias Linux | `libxkbcommon-dev`, `libwayland-dev`, `libx11-dev`, `libxi-dev`, `libgl1-mesa-dev`, `pkg-config` (solo Ubuntu). |
| Build | `cargo build --release --locked -p arka-ui`, con `CARGO_INCREMENTAL=0`. |
| Toolchain | La fija `rust-toolchain.toml` (canal `stable`, `rustfmt` y `clippy`); la acción instala ese canal. |
| Reproducibilidad | `SOURCE_DATE_EPOCH` se toma del timestamp del commit (`git log -1 --format=%ct`). |
| Publicación | Un job `publish` descarga los artefactos de la matriz y `softprops/action-gh-release@v2` los sube una sola vez al tag, generando las release notes. |
| Permisos | Solo `contents: write` sobre el `GITHUB_TOKEN`; no hay secretos adicionales. |

Los tags con guion (por ejemplo `v0.2.0-rc.1`) se publican como *pre-release*.

## Artefactos

Cada plataforma produce un único archivo comprimido y su checksum:

| Plataforma | Archivo |
| --- | --- |
| Linux x86_64 | `arka-terminal-vX.Y.Z-linux-x86_64.tar.gz` |
| macOS arm64 | `arka-terminal-vX.Y.Z-macos-aarch64.zip` |
| Windows x86_64 | `arka-terminal-vX.Y.Z-windows-x86_64.zip` |
| Checksums | `SHA256SUMS-linux-x86_64.txt`, `SHA256SUMS-macos-aarch64.txt`, `SHA256SUMS-windows-x86_64.txt` |

Contenido de cada paquete:

- El binario `arka` (`arka.exe` en Windows).
- `README.md`.
- `LICENSE` (GPL-3.0-or-later).

El zip de macOS lleva el ejecutable **suelto** (no un `.app`) en
`arka-terminal-vX.Y.Z/`; el de Windows lleva `arka.exe` en esa misma carpeta.
Ambos son portables y **no llevan firma de distribución** (Developer
ID/Authenticode) ni notarización. El binario se llama `arka`; el script
`packaging/install-linux.sh` lo renombra a `arka-terminal` al instalarlo en el
sistema.

## Build local reproducible

Requisitos en Linux (equivalentes a los del CI):

```bash
sudo apt-get install -y \
  build-essential pkg-config \
  libxkbcommon-dev libwayland-dev libx11-dev libxi-dev libgl1-mesa-dev
```

Compila con el mismo lockfile y el mismo timestamp que usa el workflow:

```bash
SOURCE_DATE_EPOCH="$(git log -1 --format=%ct)" \
CARGO_INCREMENTAL=0 \
cargo build --release --locked -p arka-ui
```

El binario queda en `target/release/arka`. La toolchain la resuelve `rustup`
desde `rust-toolchain.toml`; no la cambies si quieres comparar checksums. Para
empaquetar igual que el CI:

```bash
VERSION=v0.1.0
STAGE="dist/arka-terminal-${VERSION}"
mkdir -p "$STAGE"
cp target/release/arka README.md LICENSE "$STAGE"/
tar -czf "dist/arka-terminal-${VERSION}-linux-x86_64.tar.gz" -C dist "arka-terminal-${VERSION}"
sha256sum "dist/arka-terminal-${VERSION}-linux-x86_64.tar.gz" \
  > dist/SHA256SUMS-linux-x86_64.txt
```

### macOS y Windows (local)

El workflow también sube **zips sin firma de distribución** para macOS y
Windows: no hay Developer ID, notarización, Authenticode ni instalador. Para
generar artefactos equivalentes en tu máquina:

macOS (desde un Mac):

```bash
cargo build --release --locked -p arka-ui
./packaging/macos-bundle.sh
# -> dist/Arka Terminal.app (firma ad-hoc con codesign si existe)
```

El script arma un `.app` con `Contents/Info.plist` (identificador
`dev.arka.terminal`), el ejecutable renombrado a `arka-terminal` y el icono si
está disponible. Firma **ad-hoc** (`codesign --sign -`) y no notariza: el
resultado no es apto para distribución sin avisos de Gatekeeper. El zip de la
release no contiene `.app`; si quieres uno, genera el bundle y comprímelo tú
(por ejemplo `ditto -c -k --keepParent "dist/Arka Terminal.app" dist/arka-terminal-vX.Y.Z-macos-aarch64-app.zip`).
Los checksums de un build local no coinciden con los publicados.

Windows (PowerShell 5.1 o 7):

```powershell
cargo build --release --locked -p arka-ui
pwsh -File .\packaging\windows-package.ps1
# -> dist\arka-terminal-<version>-windows-x86_64.zip
#    dist\SHA256SUMS-windows-x86_64.txt
```

El script copia `arka.exe`, `README.md` y `LICENSE` a una carpeta
`arka-terminal\`, la comprime con `Compress-Archive` y calcula el SHA-256. No
genera instalador ni firma Authenticode; no requiere WiX ni Inno Setup. El zip
resultante extrae en `arka-terminal\`, mientras que el del CI extrae en
`arka-terminal-vX.Y.Z\`; el contenido es el mismo.

Alcance de la reproducibilidad:

- Mismo sistema operativo, toolchain, dependencias y `Cargo.lock` producen el
  mismo binario; el perfil release ya usa `lto = "thin"`, `codegen-units = 1` y
  `strip = true`.
- Entre máquinas o versiones de distinta librería C, enlazador o rutas de build
  el hash puede variar aunque el código sea idéntico. No se promete
  reproducibilidad binaria *bit a bit* entre plataformas.
- Los `.tar.gz`/`.zip` guardan fechas de modificación de los archivos; su
  checksum puede cambiar entre ejecuciones aunque el binario sea idéntico.
  Para comparar el binario, extrae el `arka` y hashléalo por separado.
- Los checksums publicados corresponden al artefacto generado en el runner de
  GitHub, no a un rebuild local en otra máquina.

## Verificar checksums

Linux:

```bash
sha256sum -c SHA256SUMS-linux-x86_64.txt
```

macOS (`sha256sum` no viene por defecto):

```bash
shasum -a 256 -c SHA256SUMS-macos-aarch64.txt
```

Windows PowerShell:

```powershell
Get-FileHash .\arka-terminal-vX.Y.Z-windows-x86_64.zip -Algorithm SHA256
# Compara el hash con el contenido de SHA256SUMS-windows-x86_64.txt
```

También puedes usar `certutil -hashfile <archivo> SHA256`. Los paquetes se
descargan por HTTPS, pero los checksums **no están firmados** con una clave
propia; sirven para detectar corrupción o sustituciones dentro de esa release,
no como firma de código.

## Limitaciones conocidas

- **macOS sin firmar ni notarizar.** Gatekeeper puede bloquear el binario. Para
  abrirlo: clic derecho → **Abrir**, o `xattr -dr com.apple.quarantine arka`.
  El artefacto es `macos-aarch64` (runner `macos-latest`); no hay build Intel.
  El zip no incluye un `.app`: se genera en local con
  `packaging/macos-bundle.sh`, que firma ad-hoc pero **no** notariza.
- **Windows sin firmar.** SmartScreen puede mostrar "Windows protegió su PC".
  No hay firma Authenticode ni instalador `.msi`/`.exe`; es un zip portable que
  se reproduce con `packaging/windows-package.ps1` (zip + checksum, sin firma).
- **Linux dinámico.** El binario enlaza contra las bibliotecas del sistema
  (X11/Wayland, OpenGL/EGL, fuentes). Necesita los paquetes listados en
  [`installation.md`](installation.md); el `.tar.gz` no las incluye. Está
  construido en Ubuntu reciente, así que requiere una glibc igual o más nueva
  que la del runner.
- **Solo x86_64 en Linux/Windows y arm64 en macOS.** No hay builds para otras
  arquitecturas.
- **Sin paquetes de distro ni auto-update.** No hay `.deb`, `.rpm`, Flatpak ni
  AppImage en la release; el AppImage sigue siendo una receta manual
  (`packaging/arka-terminal.AppImageBuilder.yml`). Tampoco hay actualizaciones
  automáticas.
- **Sin firma criptográfica de artefactos.** Solo checksums SHA-256.

## Rollback de una release

Si una versión sale mal:

1. **Ocultar sin borrar:** edita la release en GitHub y márcala como
   *pre-release* o vuelve a borrador. El tag y los artefactos siguen ahí.
2. **Borrar la release:** desde la UI de GitHub o con GitHub CLI:

   ```bash
   gh release delete v0.1.0 --yes
   ```

3. **Borrar el tag** (local y remoto), si la versión no debe reutilizarse:

   ```bash
   git tag -d v0.1.0
   git push origin :refs/tags/v0.1.0
   ```

   Evita mover un tag ya publicado: los usuarios y cachés pueden conservar los
   artefactos anteriores. Publica una versión nueva (`v0.1.1`) en su lugar.

4. **Republicar:** crea un tag nuevo o usa **Run workflow** con el tag
   existente. Los archivos con el mismo nombre se sobrescriben en la release.

Las descargas ya realizadas no se pueden revocar. Si el problema es de
seguridad, publica un aviso en la release y en el README además de retirar los
binarios.

## Diagnóstico y privacidad

En macOS la release publica `Arka Terminal.app` dentro del zip: ábrelo con Finder y arrástralo a Aplicaciones. No ejecutes el binario interno desde Terminal. Los artefactos publicados no incluyen telemetría activa: `crash_reports` y
`telemetry` están apagados por defecto y, si se activan, solo escriben en el
directorio de datos del usuario. Los binarios de macOS/Windows siguen sin firma
de distribución; el CI los compila, pero no los notariza.
