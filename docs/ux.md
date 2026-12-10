# UX — Arka Terminal

## Inspiración

### Termius

- **Vault de hosts** con grupos, tags y búsqueda inmediata.
- Tarjetas de host con endpoint y método de autenticación visibles.
- Acciones rápidas por host (conectar, editar, eliminar).
- Onboarding limpio y perfil de usuario omnipresente.
- Panel de estado del servidor junto a la sesión.

### iTerm2

- **Perfiles** y personalización por color/acento.
- Pestañas, paneles divididos, búsqueda y scrollback.
- **Shell integration** (OSC 7) para conocer el cwd real.
- Respeto por la terminal real: TUIs, colores 256/truecolor, resize.
- Atajos y pegado seguro.

Arka toma el gestor de hosts de Termius y el respeto por la terminal de iTerm2,
pero añade una capa de **conversación** para el trabajo diario.

## La idea: terminal con forma de chat

En la mayoría del tiempo no necesitas ver una cuadrícula: escribes un comando,
lees una salida, repites. Arka ofrece dos vistas sobre la **misma sesión PTY**:

| Vista | Cuándo | Qué muestra |
| --- | --- | --- |
| **Chat** | Comandos, logs, git, despliegues | Burbujas «Tú» y «Terminal», input tipo mensajería |
| **Terminal** | `vim`, `htop`, `tmux`, REPLs, ncurses | Cuadrícula `vt100` real con colores y cursor |

Reglas:

1. El modo terminal siempre está a un clic. Nunca se oculta la verdad.
2. En chat, el comando enviado se muestra como «Tú»; la salida posterior se
   agrupa en un bloque «Terminal» hasta el siguiente comando.
3. Se limpian secuencias ANSI solo para el texto del chat; el parser real
   conserva todo.
4. Los errores del sistema aparecen como mensajes centrados y discretos.
5. El input del chat es un composer con placeholder; `Enter` envía.
6. `clear` limpia también la conversación.

### Riesgos y mitigaciones

- El shell puede repetir el prompt/eco: el chat puede mostrar duplicados.
  Mitigación futura: shell integration y detección de prompt (issue).
- Aplicaciones de pantalla alternativa no se leen bien como chat. Mitigación:
  detectar `alternate_screen` y sugerir el modo terminal.
- Salidas enormes: se recortan a ~120 000 caracteres por pestaña.
- UTF-8 partido entre chunks: hoy se usa `from_utf8_lossy`; pendiente buffer.

## Onboarding (primer arranque)

Si no existe perfil, la app muestra un modal por pasos, sin acceso al resto:

1. **Nombre** — cómo saludarte y firmar tus mensajes.
2. **Email + Gravatar** — opcional; preview del avatar. Sin email, iniciales.
3. **Color de acento** — paleta rápida (`#2dd4bf`, `#60a5fa`, `#f97316`,
   `#f472b6`, `#a3e635`) o hex personalizado.
4. **Resumen** — avatar, nombre, email, color y ruta de datos; botón «Empezar».

Al terminar se crea el perfil, se abre un terminal local y se muestra un toast.
El perfil se puede editar desde la sidebar o la top bar.

## Layout

```
┌────────────────────────────────────────────────────────────────────┐
│ ARKA terminal   [Terminal local] [+ Host]        [perfil] [Editar] │
├──────────────┬──────────────────────────────────┬──────────────────┤
│ Perfil       │  ● Prod  ×  ○ Local ×           │ MÉTRICAS         │
│ [Terminal]   │  ─────────────────────────────── │ CPU   42%        │
│ Buscar…      │  Tú: ls -la                      │ ▓▓▓▓░░░░░░       │
│ HOSTS        │  Terminal: total 24 …            │ RAM   4/16 GiB   │
│ ▸ Prod       │  Tú: git status                  │ LATENCIA 38 ms   │
│ ▸ Staging    │  Terminal: On branch main…       │ CARGA 0.5 0.4…   │
│              │  ─────────────────────────────── │ CPU sparkline    │
│              │  [Tú] [composer…]      [Enviar]  │                  │
├──────────────┴──────────────────────────────────┴──────────────────┤
│ datos ~/.local/share/arka │ git: Arka-ssh · main* ↑1 │ CPU 42% …  │
└────────────────────────────────────────────────────────────────────┘
```

- **Sidebar**: perfil, terminal local, búsqueda, hosts con tags/grupo, sección
  LOCAL.
- **Tabs**: estado (● conectada, ◐ conectando, × error, ○ cerrada), título y
  cierre.
- **Panel de métricas**: solo sesión activa; local o remota. «Actualizar ahora».
- **Status bar**: ruta de datos, git de la sesión local activa y resumen de
  métricas.

## Detección de git

- Se inspecciona el cwd de la sesión local activa; si no hay, el cwd del proceso.
- Se escucha OSC 7 (`file://host/path`) para actualizar el cwd.
- Chip verde si limpio, ámbar si `dirty`, con `↑ahead` y `↓behind`; si la rama
  no tiene upstream se muestra «sin upstream».
- Botón ↻ para forzar la detección y «Abrir editor» (`$VISUAL`/`$EDITOR`/`code`)
  para repos locales.
- En sesiones remotas, el chip muestra el repo/rama del cwd remoto si el shell
  reporta OSC 7; sin shell integration usa `.` (home del exec) o muestra error.

## Tono y copy

- Español neutro, directo, sin humor forzado.
- Errores accionables: qué pasó y qué hacer.
- Nunca prometer seguridad que no existe (host key, cifrado de secretos).

## Futuro (ver `ISSUES.local.md`)

- Paneles divididos y pestañas arrastrables.
- Búsqueda en scrollback y enlaces clicables.
- SFTP, jump host y reenvío de puertos.
- Shell integration OSC 7/133, temas y tipografías configurables.
- Temas claros/oscuros y tipografías configurables.
- Notificaciones de fin de comando y campana.
- Sync opcional cifrado entre dispositivos.
