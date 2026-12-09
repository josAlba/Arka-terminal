#!/usr/bin/env bash
# Instala Arka Terminal en el sistema (binario, entrada de escritorio e icono).
#
# Uso:
#   ./packaging/install-linux.sh [/ruta/al/binario]
#
# Sin argumento compila en modo release con Cargo si hace falta y usa
# `target/release/arka`. El prefijo por defecto es /usr/local; la variable
# DESTDIR lo reemplaza por completo (por ejemplo DESTDIR="$PWD/AppDir/usr").
# El script no llama a sudo: ejecútalo con los permisos necesarios.
set -euo pipefail

readonly APP_ID="arka-terminal"
script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
readonly script_dir
repo_root="$(cd -- "${script_dir}/.." && pwd)"
readonly repo_root
readonly PREFIX="${DESTDIR:-/usr/local}"

log() {
  printf '==> %s\n' "$*"
}

die() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

binary="${1:-${ARKA_BINARY:-}}"

if [[ -n "${binary}" ]]; then
  [[ -f "${binary}" ]] || die "'${binary}' no existe"
  [[ -x "${binary}" ]] || die "'${binary}' no es ejecutable"
else
  binary="${repo_root}/target/release/arka"
  if [[ ! -x "${binary}" ]]; then
    command -v cargo >/dev/null 2>&1 \
      || die 'cargo no está en PATH; compila antes o pasa la ruta del binario'
    log 'Compilando arka-ui en modo release...'
    ( cd -- "${repo_root}" && cargo build --release -p arka-ui )
  fi
  [[ -x "${binary}" ]] || die "la compilación no generó '${binary}'"
fi

log "Instalando binario en ${PREFIX}/bin/${APP_ID}"
install -Dm755 "${binary}" "${PREFIX}/bin/${APP_ID}"

log "Instalando entrada de escritorio en ${PREFIX}/share/applications"
install -Dm644 "${script_dir}/${APP_ID}.desktop" \
  "${PREFIX}/share/applications/${APP_ID}.desktop"

log "Instalando icono en ${PREFIX}/share/icons/hicolor/scalable/apps"
install -Dm644 "${script_dir}/${APP_ID}.svg" \
  "${PREFIX}/share/icons/hicolor/scalable/apps/${APP_ID}.svg"

# Refrescar cachés si las herramientas existen; un fallo aquí no invalida la
# instalación (contenedores mínimos suelen no tenerlas).
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "${PREFIX}/share/applications" >/dev/null 2>&1 || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1 \
  && [[ -f "${PREFIX}/share/icons/hicolor/index.theme" ]]; then
  gtk-update-icon-cache --quiet --force "${PREFIX}/share/icons/hicolor" >/dev/null 2>&1 || true
fi

cat <<EOF

Arka Terminal instalado en ${PREFIX}.

Siguientes pasos:
  - Inicia la app con: ${APP_ID}
  - Si ${PREFIX}/bin no está en PATH, añádelo o usa la ruta completa.
  - En el escritorio, búscala como "Arka Terminal" (el menú puede tardar
    unos segundos en refrescarse).
  - Datos y configuración: \${XDG_DATA_HOME:-~/.local/share}/arka

Para desinstalar:
  rm -f ${PREFIX}/bin/${APP_ID} \\
        ${PREFIX}/share/applications/${APP_ID}.desktop \\
        ${PREFIX}/share/icons/hicolor/scalable/apps/${APP_ID}.svg
  # Opcional y destructivo: rm -rf \${XDG_DATA_HOME:-~/.local/share}/arka
EOF
