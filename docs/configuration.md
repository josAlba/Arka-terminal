# Configuración — Arka Terminal

Arka funciona sin configuración. Todo lo de este documento es opcional.

## Archivo `config.json`

Se lee de **directorio base**:

- `$ARKA_DATA_DIR/config.json` si defines la variable.
- `~/.local/share/arka/config.json` en Linux (`%APPDATA%\arka\Arka\data` en
  Windows, `~/Library/Application Support/dev.arka.Arka` en macOS).

Ejemplo completo:

```json
{
  "ssh_host_key_policy": "tofu",
  "metrics_interval_seconds": 2,
  "history_retention_days": 30,
  "portable": false,
  "data_dir": null,
  "secrets_encryption": null,
  "database_encryption": null,
  "shell_integration": null
}
```

Todas las claves son opcionales y las desconocidas se ignoran. Un archivo
inválido no impide arrancar: se avisa en la UI y se usan los valores por
defecto.

| Clave | Tipo | Efecto |
| --- | --- | --- |
| `ssh_host_key_policy` | `"tofu"`, `"strict"`, `"insecure"` | Verificación de host key. Se puentea a `ARKA_SSH_HOST_KEY_POLICY` al arrancar. |
| `metrics_interval_seconds` | entero | Intervalo de sondeo de métricas, acotado a `1..=300`. |
| `history_retention_days` | entero | Días de sesiones cerradas que se conservan; `0` = siempre. |
| `crash_reports` | `"local"` | Guarda informes de fallo en `<datos>/crashes/` (máx. 20). Apagado por defecto. |
| `telemetry` | booleano | Contadores locales en `<datos>/telemetry.json`. Sin red y apagado por defecto. |
| `shell_integration` | `"auto"` | Añade OSC 7/133 a bash/zsh locales con rc generados. Apagado por defecto. |
| `update_manifest_url` | URL | Manifiesto firmado de actualizaciones (ARK-804). |
| `update_public_key` | base64 | Clave Ed25519 que firma el manifiesto. |
| `voice_command` | texto | Comando externo de voz a texto; imprime la transcripción en stdout. |
| `portable` | booleano | Guarda los datos en `./arka-data`. |
| `data_dir` | ruta | Directorio de datos explícito. Se ignora si `ARKA_DATA_DIR` está definida. |
| `secrets_encryption` | `"passphrase"` | Cifra `secrets.json` en reposo. La passphrase se lee del entorno; nunca se guarda en `config.json`. |
| `database_encryption` | `"sqlcipher"` | Cifra la base de datos SQLite con SQLCipher (sin distinguir mayúsculas). Comparte la passphrase con `secrets_encryption`. |
| `shell_integration` | `"auto"` | Añade OSC 7/133 a los terminales **locales** de bash/zsh con archivos generados. Apagado por defecto; no toca tus dotfiles ni las sesiones SSH. |

## Variables de entorno

| Variable | Precedencia | Notas |
| --- | --- | --- |
| `ARKA_DATA_DIR` | gana a todo | Directorio de datos, base de datos, secretos y `config.json`. |
| `ARKA_PORTABLE` | gana a `portable` | `1`, `true`, `yes` u `on` activan el modo portable. |
| `ARKA_SSH_HOST_KEY_POLICY` | gana a `ssh_host_key_policy` | `tofu` (por defecto), `strict` o `insecure`. |
| `ARKA_SECRETS_PASSPHRASE` | gana al archivo de passphrase | Passphrase para cifrar `secrets.json`. |
| `ARKA_SECRETS_PASSPHRASE_FILE` | alternativa a la variable anterior | Archivo cuyo contenido (sin espacios ni saltos de línea) es la passphrase. |
| `VISUAL` / `EDITOR` | — | Editor para el botón «Abrir editor» del panel git. |

Precedencia exacta: **variable de entorno > `config.json` > valor por defecto**.

## Cifrado en reposo de `secrets.json`

El keyring del sistema sigue siendo el almacén preferente. El cifrado aplica
solo al respaldo en archivo, que hasta ahora se guardaba en claro.

Para activarlo, añade a `config.json`:

```json
{ "secrets_encryption": "passphrase" }
```

La passphrase **no** se escribe nunca en `config.json`. Se resuelve, en este
orden:

1. `ARKA_SECRETS_PASSPHRASE` (valor directo).
2. `ARKA_SECRETS_PASSPHRASE_FILE` (ruta a un archivo; se aplica `trim()` a su
   contenido).
3. Si no hay ninguna de las dos, Arka **no arranca** cuando el cifrado está
   activado, en lugar de escribir secretos en claro.

La misma passphrase se reutiliza para la base de datos cuando activas
`database_encryption` (ver más abajo); no hay una variable separada.

Formato del archivo cifrado (permisos `0600`, escritura atómica con `rename`):

```json
{
  "version": 1,
  "kdf": "argon2id",
  "salt": "<base64, 16 bytes>",
  "nonce": "<base64, 24 bytes>",
  "ciphertext": "<base64>"
}
```

- Clave: Argon2id (v=0x13) con 19 MiB de memoria, 2 iteraciones, paralelismo 1 y
  salida de 32 bytes.
- Cifrado: XChaCha20-Poly1305 con nonce aleatorio de 24 bytes.
- Sal y nonce se generan con el CSPRNG del sistema en cada guardado.
- Un `secrets.json` antiguo (mapa plano `{ "<host-uuid>": "contraseña" }`) se
  sigue leyendo; al guardar la siguiente vez se migra al sobre cifrado.

Fallos:

- Passphrase incorrecta o ciphertext alterado: error en español; nunca se cae a
  texto plano en silencio.
- Archivo cifrado con `secrets_encryption` desactivado: error que explica cómo
  activarlo.
- Cifrado activo sin passphrase disponible: fallo de arranque explícito.

Limitaciones actuales:

- No hay diálogo de UI para pedir la passphrase; debe venir del entorno.
- No existe comando de migración/rotación. Cambiar la passphrase obliga a
  volver a introducir las contraseñas (o a borrar `secrets.json`), porque el
  archivo anterior deja de poder descifrarse con la nueva.

## Cifrado en reposo de la base de datos

El cifrado de SQLite es opcional y usa **SQLCipher** compilado dentro del
binario (con OpenSSL vendorizado), así que no hace falta instalar nada aparte.
Se activa en `config.json`:

```json
{ "database_encryption": "sqlcipher" }
```

- El valor no distingue mayúsculas (`sqlcipher`, `SQLCipher`, …). Cualquier otro
  valor desactiva el cifrado y muestra un aviso.
- Comparte la **misma passphrase** que `secrets_encryption`, resuelta desde
  `ARKA_SECRETS_PASSPHRASE` o `ARKA_SECRETS_PASSPHRASE_FILE`. Cambiar una
  variable afecta a ambos.
- Si el cifrado está activado y no hay passphrase, Arka **no arranca**: muestra
  un error en español en lugar de crear o abrir una base en claro.
- Con el cifrado activado, Arka aplica `PRAGMA key` antes de cualquier otra
  sentencia y valida la clave con una lectura temprana. Una passphrase
  incorrecta falla con un mensaje claro y **nunca mueve ni reemplaza** el
  archivo: una clave mala no es corrupción.
- Desactivado (por defecto), el comportamiento es el de siempre: base SQLite en
  claro con permisos `0600`.

Bases de datos existentes en texto plano:

- Activar `database_encryption` sobre una base ya creada **no la cifra**. Arka
  falla al arrancar con un error que lo explica y deja el archivo intacto.
- Todavía **no hay herramienta de rekey/migración**. Para empezar cifrado usa un
  directorio de datos nuevo (`ARKA_DATA_DIR` o `data_dir`), aceptando que el
  historial anterior queda en la base antigua.
- Tampoco se puede desactivar el cifrado sobre una base ya cifrada: Arka no
  puede leerla y la conservará como respaldo antes de crear una nueva en claro.
  Mantén la configuración y la passphrase.

Respaldos:

- Los respaldos previos a una migración (`<db>.bak-v<versión>-<epoch>`) y los de
  recuperación (`<db>.corrupt-<epoch>`) son copias byte a byte del archivo.
  Si la base está cifrada, **el respaldo también lo está**: necesita la misma
  passphrase para abrirse.
- Los sidecars WAL/SHM (`-wal`, `-shm`) también se copian y se cifran con la
  base cuando SQLCipher está activo.
- Guarda la passphrase: sin ella, ni la base ni sus respaldos se pueden
  descifrar. Arka no la almacena.

## Integración automática del shell local (opt-in)

`"shell_integration": "auto"` hace que las sesiones **locales** de bash y zsh
emitan OSC 7 (directorio actual) y OSC 133 (inicio/fin de prompt y comando) sin
que tengas que editar tus dotfiles. Está **apagada por defecto** y no afecta a
las sesiones SSH.

```json
{ "shell_integration": "auto" }
```

Al arrancar, Arka escribe en el directorio de datos:

- `shell-integration.bash`: rcfile que carga `~/.bashrc` (si existe) y después
  el fragmento OSC 7/133. El terminal local arranca bash con
  `bash --rcfile <archivo>`, que **sustituye el rc de login solo en esa
  sesión**.
- `shell-integration.zsh/.zshrc`: rcfile de zsh. Arka define `ZDOTDIR` a
  `shell-integration.zsh/` y guarda tu `ZDOTDIR` original en
  `ARKA_ORIGINAL_ZDOTDIR`; el archivo generado carga tu `.zshrc` original (o
  `~/.zshrc`) y después el fragmento.

Los archivos se escriben con permisos `0600` y se reescriben en cada arranque.
Arka **nunca modifica** tus dotfiles. Otros shells (fish, etc.) conservan el
comportamiento actual: se lanzan tal cual.

Para desactivarla, elimina la clave o pon `null`. Cualquier valor distinto de
`"auto"` se ignora con un aviso en la UI.

Limitaciones:

- Solo bash y zsh, y solo terminales locales. Los shells remotos no se tocan.
- `bash --rcfile` carga `~/.bashrc`, pero no los rcfiles de login
  (`~/.bash_profile`, `~/.profile`).
- Con zsh, mientras la integración está activa los demás archivos de arranque
  (`.zshenv`, `.zprofile`, `.zlogin`) no se leen desde tu `ZDOTDIR` original; el
  generado carga tu `.zshrc`.
- Si tu prompt ya emite OSC 7/133, el fragmento duplica los marcadores. No rompe
  la terminal, pero puede generar eventos repetidos: desactívala en ese caso.

## Modo portable

Con `portable: true` o `ARKA_PORTABLE=1`, la base de datos, los secretos y la
exportación de vault viven en `./arka-data` junto al directorio desde el que se
ejecuta Arka. El directorio se crea con permisos `0700` en Unix.

Limitaciones:

- `config.json` se sigue leyendo del directorio base, no de `./arka-data`.
- Las contraseñas mantienen la misma política: keyring del sistema y, si no
  está disponible, `secrets.json` con permisos `0600` (en claro salvo que
  actives `secrets_encryption`).
- Un `data_dir` explícito gana sobre el modo portable.

## Retención de historial

`history_retention_days` se aplica al arrancar sobre la tabla `sessions`:
elimina las sesiones en estado `closed` o `failed` cuya última actividad sea
anterior al límite. Las sesiones activas y las recientes se conservan.

- `0` (valor por defecto) no borra nada.
- Un fallo al aplicar la retención se muestra como aviso y no impide arrancar.
- Hoy no existe un historial de comandos persistido; la retención afecta solo a
  las sesiones terminales registradas.

## Apariencia

El tema (`Oscuro`, `Claro`, `Alto contraste`) y el tamaño de fuente
(`12`–`24` px) se guardan en `ui-settings.conf` dentro del directorio de datos.
Se cambian desde **Tu perfil → Apariencia** y se aplican al instante.

## Diagnóstico local (opt-in)

Ambas opciones están apagadas por defecto y **no envían nada por la red**:

- `crash_reports: "local"`: instala un hook de pánico que escribe
  `<datos>/crashes/crash-<fecha>.log` con mensaje, ubicación, hilo y una
  backtrace corta si `RUST_BACKTRACE` está definida. Se conservan los últimos 20
  informes y nunca se incluyen contraseñas ni secretos. En builds `release` con
  `panic = "abort"` el hook se ejecuta antes de abortar.
- `telemetry: true`: incrementa contadores locales (`launches`, `crashes`) en
  `<datos>/telemetry.json`. No hay endpoint ni peticiones de red; borrar el
  archivo reinicia los contadores.

## Actualizaciones firmadas

Arka **no instala nada automáticamente**. Si configuras
`update_manifest_url` y `update_public_key`, el menú de perfil puede comprobar
un manifiesto firmado con Ed25519, verificar el SHA-256 del artefacto y
descargarlo en `<datos>/updates/` para que lo instales tú (o tu gestor de
paquetes).

Manifiesto:

```json
{
  "version": "0.2.0",
  "notes": "Notas de la versión",
  "artifacts": [
    {
      "target": "linux-x86_64",
      "url": "https://example.com/arka-0.2.0",
      "sha256": "hex…"
    }
  ],
  "signature": "base64…"
}
```

La firma cubre exactamente `{"version":…,"notes":…,"artifacts":[…]}` en JSON
compacto (mismo orden). Firma con
`packaging/sign-update-manifest.sh manifiesto.json clave.pem`, que usa `jq` y
`openssl pkeyutl -sign -rawin`, y pega la salida en `signature`.

Limitaciones: no hay instalación automática ni claves de release publicadas;
la URL y la clave las eliges tú, así que sirve también para un servidor propio.

## Voz a texto (ARK-515)

Arka no graba audio ni empaqueta un modelo de reconocimiento. Si configuras
`voice_command`, la paleta (**Ctrl+K → Dictado por voz**) ejecuta ese comando
sin shell (programa y argumentos separados por espacios), espera hasta 60 s y
inserta su **stdout** en el composer de la pestaña enfocada.

Ejemplos:

```json
{ "voice_command": "whisper-cli --model /modelos/ggml-base.bin --output-txt -f /tmp/arka.wav" }
```

```json
{ "voice_command": "/home/tu/bin/dictado" }
```

Limitaciones: Arka no captura micrófono; el comando debe encargarse de grabar y
transcribir. Un comando que no termine en 60 s se descarta (el proceso puede
seguir vivo; ciérralo tú). No se envía audio a ninguna red salvo la que use el
propio comando.
