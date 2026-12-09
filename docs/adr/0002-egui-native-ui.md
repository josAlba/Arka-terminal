# ADR 0002 — UI nativa con egui/eframe

- Estado: aceptado
- Fecha: 2026-12-09

## Contexto

El requisito es una app de escritorio 100 % Rust, estilo Termius, con terminal
embebido, panel de métricas y theming propio. Tauri o Electron implicarían
HTML/JS y no cumplen “100 % Rust”.

## Decisión

`eframe` + `egui` 0.38 para la app nativa. El terminal se dibuja con `vt100` y
`egui::Painter` (fuente monoespaciada, colores 256/truecolor). Los loaders de
imagen de `egui_extras` permiten mostrar Gravatar por HTTPS.

## Alternativas

- **Tauri**: madurez y ecosistema web, pero frontend no Rust.
- **iced**: buena arquitectura Elm, pero el widget de terminal y el theming
  fino requieren más trabajo; ecosistema menor.
- **Slint**: declarativo y nativo, pero licencia/curva y menos ejemplos de PTY.
- **TUI (ratatui)**: no es una app de escritorio ni encaja con el onboarding y
  el perfil con avatar.

## Consecuencias

- Una sola base de código Rust y binarios autocontenidos.
- `eframe` con backend `wgpu` por defecto: compilación inicial lenta y
  dependencias de sistema (X11/Wayland).
- El render de la cuadrícula hay que optimizarlo por runs de color; ya se hace.
- Accesibilidad de egui es básica; queda en backlog.
- Riesgo de API joven entre versiones menores de egui; se fija versión.
