#!/usr/bin/env bash
# Empaqueta Arka Terminal como `Arka Terminal.app` para macOS.
#
# Uso:
#   ./packaging/macos-bundle.sh [/ruta/al/binario] [/ruta/Arka Terminal.app]
#
# Sin argumentos usa `target/release/arka` y crea `dist/Arka Terminal.app`.
# Las rutas relativas se resuelven desde la raíz del repo. El bundle se firma
# ad-hoc (`codesign --sign -`) si la herramienta existe; **no** se firma con un
# Developer ID ni se notariza (pendiente).
set -euo pipefail

readonly APP_NAME="Arka Terminal"
readonly BUNDLE_ID="dev.arka.terminal"
readonly EXECUTABLE="arka-terminal"
readonly MIN_MACOS="11.0"

script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
readonly script_dir
repo_root="$(cd -- "${script_dir}/.." && pwd)"
readonly repo_root

log() {
  printf '==> %s\n' "$*"
}

warn() {
  printf 'aviso: %s\n' "$*" >&2
}

die() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

usage() {
  cat <<EOF
Uso: $(basename "$0") [--version VERSIÓN] [BINARIO] [APP]

  BINARIO  Binario de arka (por defecto target/release/arka, o ARKA_BINARY).
  APP      Ruta del .app a crear (por defecto dist/Arka Terminal.app, o
           ARKA_APP_DIR). Se reemplaza si ya existe.

Opciones:
  --version VERSIÓN  Versión para Info.plist (forma 0.2.0 o 0.2.0-rc.1).
                     Gana a ARKA_VERSION y al último tag git.

Variables:
  ARKA_VERSION   Versión para Info.plist (por defecto el último tag git).
  ARKA_BINARY    Alternativa al primer argumento.
  ARKA_APP_DIR   Alternativa al segundo argumento.

Compila antes con: cargo build --release -p arka-ui
EOF
}

binary_arg=""
app_arg=""
version_arg=""
while (($# > 0)); do
  case "$1" in
    -h|--help) usage; exit 0 ;;
    --version)
      (($# >= 2)) || die "--version necesita un valor (por ejemplo 0.2.0)"
      version_arg="$2"
      shift 2
      ;;
    --version=*)
      version_arg="${1#*=}"
      shift
      ;;
    -*) die "opción desconocida: $1 (usa --help)" ;;
    *)
      if [[ -z "${binary_arg}" ]]; then
        binary_arg="$1"
      elif [[ -z "${app_arg}" ]]; then
        app_arg="$1"
      else
        die "argumento inesperado: $1"
      fi
      shift
      ;;
  esac
done

binary="${binary_arg:-${ARKA_BINARY:-target/release/arka}}"
[[ "${binary}" = /* ]] || binary="${repo_root}/${binary}"

app="${app_arg:-${ARKA_APP_DIR:-${repo_root}/dist/${APP_NAME}.app}}"
[[ "${app}" = /* ]] || app="${repo_root}/${app}"

[[ -f "${binary}" ]] || die "no existe el binario '${binary}'; compílalo con: cargo build --release -p arka-ui"
[[ -x "${binary}" ]] || die "'${binary}' no es ejecutable"

# El destino se borra antes de crear el bundle: nunca permitas la raíz ni el
# propio repo como "app".
case "${app}" in
  "/"|"//") die "ruta de salida no permitida: ${app}" ;;
  "${repo_root}"|"${script_dir}") die "ruta de salida no permitida: ${app}" ;;
esac
[[ "${app}" == *.app ]] || warn "el destino no termina en .app: ${app}"

if [[ "$(uname -s)" != "Darwin" ]]; then
  warn "no estás en macOS: se genera el bundle igualmente, pero codesign/iconutil/plutil no estarán disponibles"
fi

# Versión: --version, ARKA_VERSION, último tag git o 0.0.0 como último recurso.
# Se valida antes de tocar nada: una versión inválida aborta en vez de colarse
# en Info.plist con caracteres raros.
version="${version_arg:-${ARKA_VERSION:-}}"
if [[ -z "${version}" ]]; then
  version="$(git -C "${repo_root}" describe --tags --abbrev=0 2>/dev/null || true)"
fi
version="${version#v}"
if [[ -z "${version}" ]]; then
  version="0.0.0"
elif [[ ! "${version}" =~ ^[0-9]+(\.[0-9]+){0,3}([-.][0-9A-Za-z][0-9A-Za-z.-]*)?$ ]]; then
  die "versión inválida '${version}': usa algo como 0.2.0 o 0.2.0-rc.1 (sin espacios ni '/' )"
fi

template="${script_dir}/arka-terminal.Info.plist"
[[ -f "${template}" ]] || die "falta la plantilla ${template}"

log "Creando ${APP_NAME}.app en ${app} (versión ${version})"
rm -rf -- "${app}"

contents="${app}/Contents"
mkdir -p "${contents}/MacOS" "${contents}/Resources"

install -m 755 "${binary}" "${contents}/MacOS/${EXECUTABLE}"
printf 'APPL????' > "${contents}/PkgInfo"

# Info.plist generado desde la plantilla; sustituye la versión y conserva el
# resto de claves (CFBundleName, CFBundleIdentifier, LSMinimumSystemVersion…).
sed -e "s/__ARKA_VERSION__/${version}/g" "${template}" > "${contents}/Info.plist"
chmod 644 "${contents}/Info.plist"

icon_svg="${script_dir}/arka-terminal.svg"
icon_png="${script_dir}/arka-terminal.png"
icon_icns="${script_dir}/arka-terminal.icns"

if [[ -f "${icon_svg}" ]]; then
  install -m 644 "${icon_svg}" "${contents}/Resources/arka-terminal.svg"
fi
if [[ -f "${icon_png}" ]]; then
  install -m 644 "${icon_png}" "${contents}/Resources/arka-terminal.png"
fi

# Genera un .icns a partir del PNG cuando macOS trae las herramientas.
build_icns() {
  local png="$1" out="$2" tmp iconset size
  tmp="$(mktemp -d)"
  iconset="${tmp}/arka.iconset"
  mkdir -p "${iconset}"
  for size in 16 32 128 256 512; do
    sips -z "${size}" "${size}" "${png}" \
      --out "${iconset}/icon_${size}x${size}.png" >/dev/null 2>&1 || { rm -rf "${tmp}"; return 1; }
    sips -z "$((size * 2))" "$((size * 2))" "${png}" \
      --out "${iconset}/icon_${size}x${size}@2x.png" >/dev/null 2>&1 || { rm -rf "${tmp}"; return 1; }
  done
  iconutil -c icns "${iconset}" -o "${out}" >/dev/null 2>&1 || { rm -rf "${tmp}"; return 1; }
  rm -rf "${tmp}"
  return 0
}

if [[ -f "${icon_icns}" ]]; then
  install -m 644 "${icon_icns}" "${contents}/Resources/arka-terminal.icns"
elif [[ -f "${icon_png}" ]] \
  && command -v sips >/dev/null 2>&1 \
  && command -v iconutil >/dev/null 2>&1 \
  && build_icns "${icon_png}" "${contents}/Resources/arka-terminal.icns"; then
  log 'Icono .icns generado con sips/iconutil'
else
  warn 'no hay arka-terminal.icns ni PNG convertible: Finder mostrará un icono genérico'
fi

if command -v plutil >/dev/null 2>&1; then
  plutil -lint "${contents}/Info.plist" >/dev/null \
    || die "Info.plist inválido en ${contents}/Info.plist"
fi

# Firma ad-hoc: suficiente para lanzar el binario, pero no una firma de
# distribución. La notarización sigue pendiente.
if command -v codesign >/dev/null 2>&1; then
  log 'Firmando ad-hoc (codesign --force --deep --sign -)'
  codesign --force --deep --sign - "${app}"
  codesign --verify --deep --strict --verbose=2 "${app}" \
    || warn 'codesign --verify falló; el bundle puede no arrancar en otro Mac'
else
  warn 'codesign no está disponible: el bundle queda sin firmar'
fi

cat <<EOF

Bundle listo: ${app}
  Ejecutable: ${contents}/MacOS/${EXECUTABLE}
  Info.plist: ${contents}/Info.plist (${BUNDLE_ID}, macOS >= ${MIN_MACOS})

Abrir:
  open "${app}"

Notas:
  - Firma ad-hoc, sin Developer ID y SIN notarizar. Gatekeeper puede avisar
    ("no se puede verificar el desarrollador").
  - Si el .app viene de un zip descargado, quita la cuarentena:
      xattr -dr com.apple.quarantine "${app}"
    o ábrelo con clic derecho > Abrir.
  - Datos: ~/Library/Application Support/dev.arka.Arka
  - Icono: copia packaging/arka-terminal.png o .icns para evitar el genérico.
EOF
