# Guía de usuario — Arka Terminal

Guía práctica de las funciones disponibles hoy. Arka Terminal es una app de
escritorio que combina un terminal local con un cliente SSH, una vista de chat y
un panel de métricas y contexto git. Linux es la plataforma principal
documentada.

## 1. Qué es y requisitos

Arka Terminal ofrece:

- Terminal local con PTY real y cliente SSH nativo.
- Dos vistas de la misma sesión: **Chat** (comandos y salida agrupada) y
  **Terminal** (cuadrícula real para `vim`, `htop`, `tmux`, REPLs…).
- Gestor de hosts con favoritos, tags, grupos (metadatos), duplicado,
  importación de `~/.ssh/config` y conexión rápida sin guardar el host.
- Métricas del servidor (CPU, RAM, carga, uptime y latencia) y contexto git.
- Perfil local con avatar de Gravatar e iniciales de respaldo.
- Snippets de comandos con variables.

Requisitos:

- **Linux x86_64** con sesión gráfica X11 o Wayland y OpenGL/EGL. También hay
  binarios precompilados para macOS arm64 y Windows x86_64 (sin firmar); esta
  guía asume Linux, que es la plataforma con instalación de escritorio
  documentada.
- Para compilar desde el código: Rust estable, `cargo`, `cc`, `pkg-config` y las
  bibliotecas de sistema de una app `egui`/`eframe`. Ver
  [`installation.md`](installation.md).
- Opcional: un keyring del sistema (GNOME Keyring, KWallet con `kwalletd`). Sin
  él, Arka funciona con un fallback de secretos en archivo.
- Para métricas remotas: servidor **Linux o macOS** con SSH y `git` si quieres
  contexto git remoto.

La app no crea cuentas ni sincroniza datos: todo se guarda en tu equipo.

## 2. Primer arranque: perfil, Gravatar y color

Si no existe un perfil, Arka muestra un asistente de cuatro pasos antes de
abrir el resto de la interfaz:

1. **Nombre**: se usa en el saludo, el perfil y tus mensajes del chat.
2. **Email + Gravatar** (opcional): con email, Arka calcula el hash MD5
   normalizado y pide el avatar a `gravatar.com`; la vista previa aparece en el
   paso. Sin email, se dibujan tus **iniciales** sobre el color de acento.
3. **Color de acento**: paleta rápida o hex `#RRGGBB`. Se usa en acentos,
   burbujas y botones.
4. **Resumen**: avatar, nombre, email, color y ruta de datos. Pulsa
   **Empezar**.

Al terminar se guarda el perfil, se abre un terminal local y aparece un aviso.
Puedes cambiar nombre, email o color después con **Editar perfil** en la barra
superior o desde la tarjeta del perfil en la sidebar.

Si el avatar de Gravatar no carga (sin red, email sin cuenta o servicio caído),
las iniciales siguen visibles como respaldo.

## 3. Terminal local

Abre una sesión local de cualquiera de estas formas:

- Botón **Abrir terminal local** de la barra superior.
- Botón grande de la sidebar o de la pantalla vacía.
- Tarjeta **LOCAL → Esta máquina → Abrir**.

Arka lanza tu `$SHELL` en un PTY real (si no está definido, `/bin/bash`) y
conserva colores, resize y aplicaciones interactivas.

Con `"shell_integration": "auto"` en `config.json`, las sesiones locales de
bash y zsh cargan un arranque generado por Arka que emite OSC 7 (directorio
actual) y OSC 133 (límites de prompt y comando). Está **apagada por defecto**,
solo afecta a terminales locales y **no modifica tus dotfiles**: los archivos
viven en el directorio de datos. Para desactivarla, borra la clave o pon
`null`. Ver [`configuration.md`](configuration.md).

### Chat y terminal real

Cada pestaña tiene dos modos sobre la misma sesión:

- **Chat**: el comando enviado aparece como «Tú» y la salida posterior se agrupa
  como «Terminal». Es útil para comandos, logs, git y despliegues.
- **Terminal**: cuadrícula `vt100` real. Úsala para `vim`, `htop`, `tmux`, REPLs
  y aplicaciones de pantalla alternativa.

En Chat, escribe en el composer y pulsa **Enter** o **Enviar**. El comando
`clear` limpia la conversación además de la pantalla del shell. Si se detecta
una aplicación de pantalla completa, Arka muestra un aviso con el botón
**Usar terminal real**.

### Atajos y teclado

- En Chat, **Enter** envía el comando.
- En Terminal, las teclas se envían al shell: **Ctrl+C**, **Ctrl+D**,
  **Ctrl+L**, **Ctrl+Z**, **Tab**, **Shift+Tab**, flechas, **Home/End**,
  **PgUp/PgDn**, **Enter** y **Backspace** funcionan como en una terminal
  normal.
- En Terminal, **Shift+Enter** envía un salto de línea (LF).
- **Ctrl+F** abre la búsqueda en el Chat; **Ctrl+T** nueva pestaña local,
  **Ctrl+W** cerrar pestaña, **Ctrl+Tab / Ctrl+Shift+Tab** cambiar de pestaña,
  **Ctrl+K** paleta de comandos.
- **Ctrl+Shift+E** divide a la derecha, **Ctrl+Shift+O** divide abajo y
  **Ctrl+Shift+W** cierra el panel secundario. En Terminal real esos atajos se
  envían al shell.
- La copia del terminal real se hace con el ratón (ver abajo).

### Selección y copia

- **Terminal real**: arrastra para seleccionar; al soltar, el texto se copia al
  portapapeles. Doble clic selecciona y copia una palabra. **Shift+clic** o
  **Shift+arrastrar** extienden la selección. Un clic normal limpia la
  selección.
- **Chat**: cada mensaje tiene su botón **Copiar**; **Copiar todo** copia la
  conversación completa. **Exportar** guarda la conversación en Markdown en
  `<datos>/arka-exports/`.
- Aviso: en el terminal real, **Ctrl+Shift+C** no es «copiar»; se interpreta
  como **Ctrl+C**. Usa la selección con el ratón.

### Búsqueda

El botón **Buscar** (o **Ctrl+F**) abre la búsqueda en todo el transcript:

- Subcadena literal, sin distinguir mayúsculas/minúsculas (puedes activar
  «Mayúsculas»).
- Muestra «N de M», resalta la coincidencia activa y salta al mensaje.
- **Anterior/Siguiente**, **Enter** y **Shift+Enter** navegan con wrap;
  **Escape** cierra y limpia.
- Cap de 500 coincidencias para evitar búsquedas patológicas.

La búsqueda cubre el chat; el grid del terminal real no se indexa.

### Historial y autocompletado

- **↑/↓** en el composer recorren los comandos enviados en esa pestaña.
- **Escape** cancela la navegación y restaura lo que estabas escribiendo.
- Con 2+ caracteres aparece una tira de sugerencias (historial + comandos
  habituales); **Tab** o un clic rellenan el composer.
- El historial vive en memoria y no se comparte con el shell remoto.

### Historial del terminal

El idioma de la interfaz (español/inglés) y el tema se cambian en **Tu perfil → Apariencia** y se guardan al instante.

El selector **Historial** de la barra del terminal permite 1k/5k/10k/50k líneas
de scrollback. Cambiarlo reconstruye el parser y descarta el historial actual
del grid (el chat no se toca).

### tmux control mode

La acción **Nueva pestaña tmux** (paleta **Ctrl+K** o botón `tmux`) abre
`tmux -CC new-session -A -s arka` en una pestaña propia. Arka interpreta el
protocolo de control: lista las ventanas, permite cambiar con los botones de la
barra, crear (`+`) y cerrar (`x`) ventanas. Requiere `tmux` instalado.

Limitaciones: el teclado no se reenvía al panel (usa la barra para cambiar de
ventana), no se interpreta el layout completo y al cambiar de ventana solo se
muestran los deltas nuevos.

### Paneles y pestañas

- **Dividir →** / **Dividir ↓** abren un segundo panel con otra pestaña; el
  divisor se arrastra para redimensionar.
- El panel con foco recibe los comandos y snippets; el panel principal es el
  que muestra métricas y git.
- Arrastra una pestaña para reordenarla o usa el menú contextual
  **Mover a la izquierda/derecha**.
- El orden y el layout viven en memoria; al reiniciar se restauran las pestañas
  guardadas, no la división.

## 4. Hosts SSH

### Crear un host

Pulsa **+ Host** en la barra superior o **+ Añadir** junto a **HOSTS**. Rellena:

- **Nombre**: etiqueta visible (por ejemplo, «Producción»).
- **Host o IP**, **Puerto** y **Usuario**.
- **Autenticación**: agente SSH, contraseña o clave privada (ver sección 5).
- **Grupo** y **Tags** (separados por coma).

Al guardar se valida el endpoint. Arka rechaza un host duplicado si coinciden
hostname, puerto y usuario.

### Conectar, editar, duplicar y borrar

- **Conectar**: doble clic en la tarjeta o botón **Conectar**.
- **Menú contextual** (clic derecho sobre la tarjeta): Conectar, Favorito,
  Editar, Duplicar, Eliminar.
- **Favoritos**: usa la estrella de la tarjeta. Los favoritos se ordenan antes
  que el resto.
- **Editar**: abre el editor con los datos actuales. Si cambias la contraseña y
  dejas el campo vacío, se conserva la anterior. En un host existente también
  se muestran las claves registradas en `known_hosts`.
- **Duplicar**: crea una copia con el nombre «(copia)», incluidos auth, tags,
  grupo, favorito y contraseña guardada.
- **Eliminar**: pide confirmación y borra también el secreto asociado.

### Tags, grupos y búsqueda

Los tags y el grupo se muestran como chips en la tarjeta. El buscador de la
sidebar filtra por **nombre, host/IP y tags**; el grupo no se usa para agrupar
visualmente ni para buscar. El grupo es metadato del host, no un árbol de
carpetas.

### Importar `~/.ssh/config`

Pulsa **Importar SSH config** en la sidebar. Arka lee `~/.ssh/config` y añade
los hosts que aún no estén guardados:

- Reconoce `Host` (incluidos varios alias), `HostName`, `User`, `Port` e
  `IdentityFile`.
- Ignora `Include`, `ProxyJump`, bloques `Match`, comodines (`*`, `?`) y
  directivas desconocidas.
- Cada host importado recibe el tag `ssh-config`.
- Sin `User` usa `$USER`; sin `Port`, 22; sin `IdentityFile`, agente SSH.
- Omite duplicados por hostname + puerto + usuario y muestra cuántos importó y
  cuántos omitió.
- No lee ni guarda contraseñas ni material de claves.

### Conexión rápida

El botón **Conexión rápida** de la barra superior abre una sesión SSH **sin
guardar el host** en el vault. Rellena:

- **Nombre (opcional)**: si lo dejas vacío, la pestaña se titula `usuario@host`.
- **Host o IP**, **Puerto** y **Usuario**.
- **Autenticación**: agente, contraseña o clave privada.

La sesión funciona como una pestaña normal para terminal, chat y reconexión, pero
el host no aparece en **HOSTS**, no admite tags, grupo ni favorito, y la
contraseña no se guarda en el keyring ni en `secrets.json`: solo se mantiene en
memoria mientras la sesión está abierta. Si cierras la pestaña, tendrás que
volver a introducir los datos. Al no existir en el vault, las métricas y el
contexto git remoto no pueden resolver el host y muestran error; para esas dos
funciones usa un host guardado.

## 5. Autenticación y host keys

### Métodos

- **Contraseña**: se guarda fuera de la base de datos, en el keyring del sistema
  o en el fallback `secrets.json`.
- **Clave privada**: indica la ruta (`~` se expande). Arka no pide passphrase,
  así que una clave cifrada debe usarse a través del agente SSH.
- **Agente SSH**: usa `SSH_AUTH_SOCK` y ofrece todas las identidades cargadas.
  Necesita un agente en marcha y claves añadidas con `ssh-add`; en Unix es el
  método recomendado para claves con passphrase.

Arka no soporta autenticación `keyboard-interactive` ni 2FA interactivo. Un
servidor que solo acepte ese método puede rechazar la conexión aunque la
contraseña sea correcta.

### `known_hosts` y modal de huella

La verificación se hace contra `~/.ssh/known_hosts` con la política
`ARKA_SSH_HOST_KEY_POLICY`:

- `tofu` (por defecto): aprende hosts nuevos y, si la clave cambió, pide
  confirmación antes de reemplazarla.
- `strict`: exige que el host ya esté en `known_hosts`; nunca aprende ni
  pregunta. Un host desconocido o una clave cambiada se rechazan.
- `insecure`: acepta cualquier clave sin verificar. Solo para desarrollo.

En `tofu`, al conectar con un host nuevo o con una clave distinta aparece el
modal **Verificación de host key** con:

- host y puerto;
- estado («clave nueva» o «la clave ha cambiado»);
- huella **SHA256:…**;
- ruta del `known_hosts`.

Pulsa **Confiar y guardar** para aceptar y registrar la clave, o **Rechazar**
para cancelar sin modificar el archivo. Con `strict` el rechazo llega como error
de conexión, con la huella incluida.

### Cómo verificar una huella `SHA256:…`

No confíes en una huella solo porque la app la muestre. Compárala por un canal
distinto:

- Pide al administrador la huella del servidor.
- O ejecuta en la consola del servidor:
  `ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub` (usa el archivo del tipo de
  clave que anuncia el servidor: ed25519, rsa, ecdsa…).

Si coincide, acepta. Si no coincide, rechaza y revisa el servidor; puede ser una
reinstalación legítima o un ataque. Si el cambio es legítimo y usas `strict`,
elimina la entrada antigua con `ssh-keygen -R <host>` y vuelve a conectar.

## 6. Métricas del servidor

El panel derecho muestra las métricas de la **pestaña activa**, local o remota:

- CPU y su sparkline de las últimas muestras.
- RAM usada / total y porcentaje.
- Latencia del sondeo.
- Carga media (1m, 5m, 15m), si el sistema la ofrece.
- Uptime y hora de la muestra.

Se actualizan cada 2 segundos mientras la sesión está activa; **Actualizar
ahora** fuerza un sondeo. En local se usa `sysinfo`; en remoto, un script POSIX
por un canal `exec` de SSH que lee `/proc` en Linux o `top`/`vm_stat`/`sysctl`
en macOS. La latencia incluye el tiempo total del sondeo.

Si el servidor remoto no es Linux ni macOS, el panel muestra un error del tipo
«el sistema remoto “FreeBSD” no está soportado». Arka prefiere no mostrar cifras
antes que inventarlas. Las métricas dejan de actualizarse si no hay pestaña
activa o si la sesión está cerrada o en error; puede quedar visible la última
muestra.

## 7. Git local y remoto

La barra de estado muestra un chip **git** (sesión local) o **git remoto** con:

- nombre del repositorio;
- rama y HEAD corto;
- `*` si hay cambios sin commit;
- `↑N` / `↓N` para commits por delante/detrás del upstream.

El chip es verde si el árbol está limpio y ámbar si está sucio. Si no hay
repositorio, muestra «sin repositorio git». El botón **↻** fuerza una nueva
detección.

El objetivo es siempre la pestaña activa:

- **Local**: el cwd se actualiza por **OSC 7** si tu shell lo emite, o de forma
  automática si activas `shell_integration: "auto"` en bash/zsh. Si no, se usa
  el directorio de trabajo del proceso (donde se lanzó Arka) o el directorio
  actual cuando no hay pestaña.
- **Remoto**: también se escucha OSC 7. Sin OSC 7, el path cae a `.`, es decir,
  el home del usuario SSH. La inspección ejecuta `git -C <path>` en el servidor,
  con timeout; el servidor debe tener `git` instalado.

En remoto, Arka no instala shell integration: si tu prompt no emite OSC 7, el
cwd remoto puede quedarse en el home hasta que lo configures en tu shell. Esto
solo afecta al contexto mostrado, no a la terminal. La integración automática
(`shell_integration: "auto"`) es solo para terminales locales de bash/zsh.

## 8. Snippets

En la sidebar, sección **SNIPPETS**:

1. Pulsa **+ Añadir**.
2. Escribe un **Nombre**, el **Comando** (multilínea) y **Tags** separados por
   coma.
3. **Guardar**.

Para usar uno, pulsa **Insertar**: el comando se añade al composer de la pestaña
activa, pero **no se envía**. Revísalo y pulsa Enter. Si no hay ninguna pestaña
abierta, Arka avisa de que abras un terminal.

Puedes editar o eliminar un snippet con clic derecho sobre su tarjeta.

### Variables

Usa placeholders `{{nombre}}` dentro del comando:

```bash
ssh {{usuario}}@{{host}}
```

Al insertar, Arka abre **Completar snippet** y pide un valor por cada variable
única. Al pulsar **Insertar**, sustituye los placeholders en el comando y lo
añade al composer.

## 9. Reconexión

En sesiones SSH, Arka mantiene un keepalive (cada 30 s). Si se cae la red o el
transporte:

1. La pestaña pasa a **reconectando** y el chat muestra «Reconectando (intento
   N)…».
2. Se reintenta con backoff exponencial y jitter: desde ~0,5 s hasta un máximo
   de 30 s, con **8 intentos**.
3. Si vuelve la conexión, aparece «Reconectado.» y se abre una **shell nueva**
   con el último tamaño de PTY.
4. Si se agotan los intentos, la pestaña queda en error con el detalle.

La pestaña y el historial de chat se conservan, pero **el estado del proceso
remoto no se preserva**: lo que estuviera ejecutándose (un `vim`, un despliegue,
un `tmux` sin sesión persistente) se pierde. Mientras está reconectando, los
comandos nuevos fallan con «sin conexión SSH: el comando no se envió» en vez de
descartarse en silencio.

Las sesiones locales no se reconectan: si el shell local termina, la pestaña se
cierra.

## 10. Datos y seguridad

El directorio de datos por defecto en Linux es `~/.local/share/arka/` (o
`$XDG_DATA_HOME/arka`). Puedes cambiarlo con `ARKA_DATA_DIR`. La ruta actual
aparece en la barra de estado y en el resumen del onboarding.

Contenido habitual:

- `arka.db`: SQLite con hosts, perfil, sesiones y snippets.
- `secrets.json`: solo si el keyring no está disponible.
- `arka.db.bak-vN-<ts>`: copia previa a una migración.
- `arka.db.corrupt-<ts>`: base corrupta apartada al recuperar el arranque.

El directorio se crea con permisos `0700`; la base y `secrets.json` con `0600`.

### Secretos

- El **keyring del sistema** (Secret Service/Keychain, servicio
  `arka-terminal`) es el almacén preferente para contraseñas.
- Si no está disponible, se usa `secrets.json` como fallback con permisos
  `0600`. Puedes cifrarlo: pon `"secrets_encryption": "passphrase"` en
  `config.json` y define `ARKA_SECRETS_PASSPHRASE` (o
  `ARKA_SECRETS_PASSPHRASE_FILE`). Usa Argon2id + XChaCha20-Poly1305.
- Sin cifrado configurado, el archivo guarda las contraseñas en claro y Arka
  avisa al arrancar si el keyring no está disponible. Con cifrado activo y sin
  passphrase, el arranque falla con un error claro.
- Cambiar la passphrase no re-cifra automáticamente el archivo; hay que volver a
  guardar los secretos.
- Al volver a guardar una contraseña con el keyring disponible, la nueva copia
  se escribe en el keyring y se usa con prioridad; el archivo de fallback puede
  conservar la entrada antigua.

No se registran secretos en logs. Las contraseñas se mantienen en memoria en
`Zeroizing<String>` y se borran al liberarlas.

### `known_hosts`

La verificación usa `~/.ssh/known_hosts`, fuera del directorio de datos. Arka
solo escribe ahí cuando aceptas una clave nueva o un cambio en el modal.

### Variables de entorno

| Variable | Uso |
| --- | --- |
| `ARKA_DATA_DIR` | Cambia el directorio de datos (pruebas o modo portable). |
| `ARKA_PORTABLE` | `1` guarda los datos en `./arka-data`. |
| `ARKA_SSH_HOST_KEY_POLICY` | `tofu` (default), `strict` o `insecure`. |
| `ARKA_SECRETS_PASSPHRASE` | Passphrase para cifrar `secrets.json`. |
| `ARKA_SECRETS_PASSPHRASE_FILE` | Archivo con la passphrase (una línea). |

El resto de ajustes (`metrics_interval_seconds`, `history_retention_days`, …)
vive en `config.json`; ver `docs/configuration.md`.

No hay telemetría ni sincronización en la nube. Con email configurado, la app
hace una petición a Gravatar para descargar el avatar.

## 11. Problemas comunes

### El keyring no está disponible

Verás el aviso «El keyring del sistema no está disponible; las contraseñas se
guardarán en secrets.json sin cifrar». Instala o desbloquea GNOME Keyring,
KWallet u otro Secret Service, vuelve a iniciar Arka y guarda de nuevo la
contraseña de cada host para que la nueva copia vaya al keyring. Cuando ninguna
contraseña dependa ya del archivo, puedes borrar `secrets.json`; Arka no limpia
automáticamente las entradas antiguas. Mientras tanto, el fallback funciona pero
no está cifrado.

### La host key ha cambiado

Comprueba la huella `SHA256:…` por un canal independiente (sección 5). Si el
cambio es legítimo, acepta en TOFU o elimina la entrada antigua con
`ssh-keygen -R <host>` si usas `strict`. Si no puedes verificarlo, rechaza.

### SSH rechazado o no conecta

Revisa, por este orden:

- usuario, host y puerto;
- método de autenticación correcto para ese servidor;
- agente SSH en marcha, `SSH_AUTH_SOCK` definido y claves cargadas con
  `ssh-add`;
- ruta y permisos de la clave privada;
- que la clave no tenga passphrase (sin agente no hay prompt);
- que el servidor no exija `keyboard-interactive` o 2FA, no soportados.

### Métricas sin datos

- Debe haber una pestaña activa y conectada.
- El servidor remoto debe ser Linux o macOS.
- El servidor debe permitir canales `exec` por SSH.
- En «no soportado», el mensaje indica el SO detectado; no es un fallo de red.

### Git sin contexto o con el directorio equivocado

- Local: si tu shell no emite OSC 7, Arka usa el cwd del proceso. Pulsa **↻**.
- Remoto: sin OSC 7 el path es `.` (home del usuario SSH). Configura shell
  integration o revisa que estés en el repo esperado.
- Si no hay repo, el chip dice «sin repositorio git»; si falta `git` en el
  servidor, la detección remota falla.

## 12. Limitaciones actuales

- SFTP disponible desde el menú del host; sin subida recursiva ni selector nativo.
- Reenvíos `-L` y `-R` desde el panel «Reenvíos»; SOCKS/`-D` no soportado.
- La búsqueda cubre el chat, no el grid del terminal real.
- La shell integration OSC 133 se consume si tu shell/tmux lo emite o si
  activas `shell_integration: "auto"` (solo bash/zsh locales).
- Worktrees y submodules se gestionan desde la pestaña correspondiente de «Cambios».
- La integración automática de OSC 7 es opt-in, solo en terminales locales de
  bash/zsh; en remoto el cwd puede quedar desactualizado o caer al home.
- El replay de SSH abre una shell nueva: no se conserva el estado del proceso
  remoto.
- Las claves privadas con passphrase necesitan el agente SSH; no hay prompt de
  passphrase.
- El fallback `secrets.json` solo se cifra si configuras una passphrase.
- La conexión rápida no guarda el host, así que no tiene métricas ni contexto
  git remoto.
- Los perfiles comparten hosts, snippets y secretos; solo cambian identidad, avatar y acento.
- Sin sincronización entre dispositivos, tmux control, ConPTY, i18n, voz ni auto-update firmado.

El backlog y las limitaciones se siguen en
[GitHub Issues](https://github.com/josAlba/Arka-terminal/issues).
