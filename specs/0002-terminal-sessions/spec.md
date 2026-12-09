# Terminal sessions — local y SSH

- Estado: implemented (MVP)
- Issues: ARK-201, ARK-202, ARK-203, ARK-204, ARK-205

## Problema

Arka debe servir como terminal local y como cliente SSH con la misma experiencia:
pestañas, resize, cierre limpio y eventos en tiempo real. Sin PTY real no
funcionan `vim`, `htop` ni los colores.

## Requisitos

- **TERM-1 (MUST)** abrir un shell local con el `$SHELL` del usuario en un PTY,
  con cwd inicial y `TERM=xterm-256color`.
- **TERM-2 (MUST)** abrir una shell SSH interactiva para un host guardado con
  password o clave privada.
- **TERM-3 (MUST)** reenviar keystrokes, paste y resize a la sesión.
- **TERM-4 (MUST)** emitir eventos `Connected`, `Data`, `Error` y `Disconnected`
  a la UI sin bloquear el hilo de dibujo.
- **TERM-5 (MUST)** mantener una pestaña por sesión; cerrar una pestaña cierra el
  backend y persiste el estado.
- **TERM-6 (MUST)** aislar la UI de `russh`/`portable-pty` mediante
  `TerminalBackend`.
- **TERM-7 (SHOULD)** soportar resize de la cuadrícula y `window_change` SSH.
- **TERM-8 (MUST NOT)** dejar procesos hijos huérfanos al cerrar.

## Escenarios

### Terminal local
Given la app abierta
When el usuario pulsa «Abrir terminal local»
Then aparece una pestaña «Terminal local»
And `echo hola` produce salida
And `htop` se renderiza en modo terminal.

### SSH con contraseña
Given un host con secreto guardado
When el usuario conecta
Then se abre un canal PTY+shell
And el estado pasa de `connecting` a `connected`
And los bytes del servidor llegan a la pestaña.

### Resize
Given una sesión activa
When el usuario redimensiona la ventana o cambia a modo terminal
Then el PTY local recibe `PtySize`
And el canal SSH recibe `window_change`.

### Cierre
Given una sesión con shell
When el usuario cierra la pestaña
Then el backend hace `kill`/`eof` + `disconnect`
And la sesión queda `closed` en SQLite
And no queda proceso hijo.

## Fuera de alcance

Reconexión automática, multiplexación, jump host, reenvío de puertos, SFTP,
agente SSH, keyboard-interactive y keepalive. Ver backlog.

## Métricas de éxito

- Abrir terminal local < 200 ms.
- Cambiar Chat ↔ Terminal sin reconectar.
- Cero fugas de PTY en cierre (test + revisión de procesos).
