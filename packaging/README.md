# Empaquetado — Arka Terminal

Scripts locales para producir artefactos además de los que genera el workflow de
release (`.github/workflows/release.yml`), que ya compila Linux, macOS y Windows
sin firma.

## macOS

```bash
cargo build --release
bash packaging/macos-bundle.sh --version 0.2.0
```

Genera `dist/Arka Terminal.app` con `Info.plist`, el binario en
`Contents/MacOS/arka-terminal` y el icono. El script valida la versión y hace
firma ad-hoc (`codesign --sign -`) si está disponible; **no** hay Developer ID
ni notarización, así que Gatekeeper seguirá avisando.

## Windows

```powershell
cargo build --release
pwsh packaging/windows-package.ps1 -Version 0.2.0
```

Genera `dist/arka-terminal-<versión>-windows-x86_64.zip` con `arka.exe`,
`README.md`, `LICENSE` y `SHA256SUMS-windows-x86_64.txt`. El zip no está firmado
con Authenticode; SmartScreen puede avisar.

## Limitaciones

- Los artefactos son **sin firma de distribución**.
- El `.app` debe construirse en macOS; un binario ELF no arranca allí.
- El script de Windows requiere PowerShell 5.1+ y no genera instalador MSI/NSIS.
- No hay auto-update: descarga la release manualmente.
