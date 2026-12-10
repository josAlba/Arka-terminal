# Tasks — Chat terminal UX

- [x] T1 (rojo) test: `sanitize` quita CSI/OSC, normaliza CRLF y aplica backspace.
- [x] T2 (verde) `ansi::sanitize`.
- [x] T3 (rojo/verde) mapeo de teclas: Ctrl+C, flechas, Enter, Backspace, resize.
- [x] T4 (verde) `SessionTab` con parser + chat + estados.
- [x] T5 (verde) composer, envío con Enter, botón, `clear`.
- [x] T6 (verde) render raw con runs de color, cursor y resize.
- [x] T7 (verde) toggle Chat/Terminal y toolbar de sesión.
- [x] T8 (verde) límite de historial del chat.
- [x] T9 Detección de prompt y bloques por comando (ARK-501). Heurística de
  eco/prompt para bash/zsh/fish con tests; OSC 133/multilínea queda en ARK-505.
- [x] T10 Buffer UTF-8 incremental entre chunks (ARK-502).
- [x] T11 Detectar alternate screen y sugerir modo terminal (ARK-503).
- [x] T12 Selección, copia y búsqueda en scrollback (ARK-504). Selección/copia
  del terminal y búsqueda del chat implementadas; la búsqueda en scrollback
  completo sigue pendiente (ARK-209).
  Implementado copiar por mensaje, copiar transcripción y búsqueda filtrada;
  falta selección libre con ratón.
- [ ] T13 Shell integration bidireccional (OSC 7/133) (ARK-505).
