# Chat terminal UX — dos vistas, una sesión

- Estado: implemented (MVP)
- Issues: ARK-501, ARK-502, ARK-503, ARK-504, ARK-505

## Problema

La cuadrícula de terminal es fiel pero no es la mejor forma de leer logs, git o
salidas largas. Se quiere una experiencia tipo chat sin perder la terminal real
para TUIs. Además hay que evitar que la app “finja” una terminal: el modo real
siempre debe estar disponible.

## Requisitos

- **UX-1 (MUST)** ofrecer vista Chat y vista Terminal sobre la misma sesión PTY;
  cambiar de vista no reconecta.
- **UX-2 (MUST)** en Chat, el comando enviado aparece como mensaje «Tú» y la
  salida posterior se agrupa en un bloque «Terminal».
- **UX-3 (MUST)** limpiar ANSI/OSC y normalizar saltos de línea para el texto del
  chat, sin alterar el stream del parser.
- **UX-4 (MUST)** input tipo composer: `Enter` envía, botón «Enviar», placeholder
  y foco tras enviar.
- **UX-5 (MUST)** la vista Terminal renderiza colores, fondo, cursor y resize.
- **UX-6 (MUST)** limitar el historial del chat para no crecer sin control.
- **UX-7 (SHOULD)** `clear` limpia la conversación y el shell.
- **UX-8 (MUST NOT)** bloquear la UI esperando al terminal.

## Escenarios

### Enviar un comando
Given una pestaña en modo Chat
When escribo `git status` y pulso Enter
Then aparece una burbuja «Tú: git status»
And la salida se acumula en un bloque «Terminal»
And el comando se envía al PTY con `\r`.

### Cambiar a terminal real
Given `vim` abierto desde el shell
When pulso «Terminal»
Then veo la pantalla alternativa real
And las teclas (flechas, Ctrl, Tab) llegan al PTY
And al volver a Chat la conversación sigue.

### Salida enorme
Given una salida de más de 120 000 caracteres
When se acumula en el chat
Then se descartan los mensajes más antiguos
And la app sigue fluida.

## Fuera de alcance

Detección de prompt, bloques con metadatos de shell integration, selección/copia,
búsqueda, hipervínculos, imágenes inline y notificaciones. Ver backlog.

## Métricas de éxito

- Cambio Chat/Terminal instantáneo.
- Sin duplicación de comando en el 90 % de shells comunes (heurística actual).
- Chat fluido con 10 000 líneas.
