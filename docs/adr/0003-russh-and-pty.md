# ADR 0003 — SSH con russh y PTY local con portable-pty

- Estado: aceptado
- Fecha: 2026-12-09

## Contexto

Necesitamos terminal local real y SSH interactivo. “100 % Rust” descarta
`libssh2`/OpenSSL vía `ssh2`, y los pipes sin PTY rompen TUIs, colores y resize.

## Decisión

- **Local**: `portable-pty` (familia wezterm) para `openpty`, spawn de `$SHELL`,
  reader/writer clonables y `resize`.
- **SSH**: `russh` 0.66 (Rust puro) con un runtime tokio dedicado, canal PTY,
  `request_shell` y un `select!` entre mensajes del canal y un canal de entrada.
- La UI recibe eventos por `std::sync::mpsc`; nunca se bloquea el hilo egui.
- Password y clave privada OpenSSH están implementados.

## Alternativas

- **ssh2/libssh2**: maduro, pero dependencia C y TLS/OpenSSL.
- **openssh subprocess**: simple, pero difícil de embeber, multiplataforma y
  controlar resize de forma fiable.
- **Pipes + shell**: no hay PTY; `vim`/`htop` fallan.

## Consecuencias

- Seguridad y mantenimiento delegados a `russh`; hay que seguir sus cambios de
  API (0.x).
- `known_hosts` está implementado con política `tofu`/`strict`/`insecure`
  (ARK-204); falta el prompt interactivo de confirmación.
- La autenticación con agente SSH está implementada (ARK-203); falta el test de
  integración end-to-end.
- Falta keyboard-interactive y keepalive.
- El PTY local funciona en Linux/macOS; Windows requiere ConPTY y pruebas.
- El cierre de sesión debe hacer `eof` + `disconnect` sin bloquear la UI.
