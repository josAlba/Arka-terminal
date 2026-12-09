# ADR 0005 — Terminal con vista de chat primero

- Estado: aceptado
- Fecha: 2026-12-09

## Contexto

La mayoría del uso de una terminal es conversacional: escribir un comando y leer
una salida. Una cuadrícula es necesaria para TUIs, pero no es la mejor
presentación para logs, git o despliegues. Se quiere una experiencia más cercana
a un chat, sin perder la terminal real.

## Decisión

Mantener **dos vistas sobre la misma sesión PTY**:

1. **Chat**: mensajes «Tú» y «Terminal», input tipo composer. La salida cruda se
   limpia de ANSI y se agrupa hasta el siguiente comando.
2. **Terminal**: cuadrícula `vt100` real con colores, cursor y resize.

El modo terminal siempre está a un clic y es la fuente de verdad. El chat es una
presentación, no un emulador alternativo.

## Alternativas

- **Solo cuadrícula**: fiel pero fría; no cumple la petición.
- **Solo chat**: rompe `vim`, `htop`, `tmux` y REPLs.
- **Parsear el prompt para separar comandos**: más preciso, pero depende del
  shell y de shell integration; se puede añadir después.
- **Bloques de salida por comando con metadatos**: requiere integración con el
  shell; evolución natural del chat actual.

## Consecuencias

- Hay duplicación de eco/prompt en el chat (heurística actual).
- Las TUIs se ven mal en chat; hay que detectar `alternate_screen` y sugerir el
  modo terminal (backlog).
- El parser `vt100` se actualiza siempre, así que cambiar de modo es instantáneo.
- El render de chat debe recortar historial para no consumir memoria.
