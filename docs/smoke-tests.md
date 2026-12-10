# Smoke tests manuales — Arka Terminal

Checklist antes de publicar una release. Cada paso indica el resultado esperado.
Los tests automáticos están en `docs/testing.md`; esto cubre lo visual e
interactivo que egui no puede validar de forma fiable.

## Onboarding

- [ ] Primer arranque sin perfil: aparece el modal de 4 pasos y no deja usar la app.
- [ ] Nombre vacío bloquea «Continuar»; nombre válido avanza.
- [ ] Email válido muestra Gravatar; email vacío muestra iniciales.
- [ ] Color de acento cambia chips, burbujas y botones; hex inválido se rechaza.
- [ ] «Empezar» crea el perfil, abre un terminal local y muestra toast.
- [ ] Reiniciar la app conserva el perfil y no repite el onboarding.

## Hosts

- [ ] Crear host con agente, contraseña y clave privada.
- [ ] Validaciones: nombre/host/usuario vacíos, puerto 0/99999.
- [ ] Buscar por nombre, hostname y tag.
- [ ] Favorito: estrella, orden primero, persiste tras reiniciar.
- [ ] Duplicar copia endpoint/auth/tags y el secreto si existía.
- [ ] Endpoint duplicado se rechaza con mensaje accionable.
- [ ] Eliminar pide confirmación y borra host + secreto.
- [ ] Importar `~/.ssh/config`: reporte de importados/omitidos y dedupe.
- [ ] Editor muestra las huellas `SHA256:…` de `known_hosts`.

## Terminal

- [ ] Terminal local abre shell y `echo hola` funciona.
- [ ] Chat ↔ Terminal conserva la misma sesión; `vim`/`htop` se ven en raw.
- [ ] Enter envía comando; eco/prompt no se duplican en chat.
- [ ] Selección con ratón, doble clic por palabra, Shift+clic extiende y copia.
- [ ] Enlaces http/https: Ctrl+clic abre el navegador; clic normal no.
- [ ] BEL en pestaña de fondo muestra un único toast y chip `!`.
- [ ] Snippets: crear, tags, `{{var}}`, insertar en composer, editar y borrar.
- [ ] Conexión rápida abre pestaña sin guardar host.
- [ ] Cerrar pestaña no deja procesos PTY/SSH (ver `pty_leak` y `ps`).

## SSH

- [ ] Conectar con contraseña, clave privada y agente.
- [ ] Host key nueva: modal con `SHA256:…`; aceptar aprende y rechazar falla.
- [ ] Host key cambiada: modal avisa; aceptar reemplaza y rechazar no toca.
- [ ] `ARKA_SSH_HOST_KEY_POLICY=strict` no aprende nunca.
- [ ] Caída de red: «Reconectando (intento N)», replay de shell al volver.
- [ ] Cerrar todas las pestañas libera el transporte y no quedan keepalives.

## Métricas

- [ ] Local: CPU/RAM/load/uptime y latencia 0.
- [ ] Remoto Linux: CPU/RAM/load/uptime y latencia > 0.
- [ ] Remoto macOS: valores o mensaje claro si el fixture no aplica.
- [ ] FreeBSD/OpenBSD: «no soportado», sin cifras falsas.
- [ ] Fallo de red: error visible en el panel sin romper el terminal.

## Git

- [ ] Repo limpio: chip verde con rama y HEAD.
- [ ] Archivo modificado: chip ámbar con `*`.
- [ ] Sin upstream: «sin upstream» (no `↑0 ↓0`).
- [ ] Ahead/behind correctos tras commit local.
- [ ] Remoto: chip con repo/rama del cwd remoto; error claro sin cwd.
- [ ] «Abrir editor» respeta `$VISUAL`, `$EDITOR` o `code`.

## Persistencia y seguridad

- [ ] Exportar vault: JSON sin contraseñas; importar deduplica y reporta.
- [ ] Keyring no disponible: banner de aviso y fallback `0600`.
- [ ] DB corrupta: banner con backup `.corrupt-<ts>` y app usable.
- [ ] Migración: backup `.bak-vN-<ts>` antes de migrar.
- [ ] Segunda instancia: falla con mensaje claro y no toca la DB.
- [ ] `ARKA_DATA_DIR` aislado para pruebas.

## Accesibilidad

- [ ] Navegación con Tab por sidebar, formularios y modales.
- [ ] Escape cierra búsqueda y modales.
- [ ] Contraste de texto/chips legible en tema oscuro.
- [ ] Zoom/tamaño de fuente del sistema no rompe el layout.
