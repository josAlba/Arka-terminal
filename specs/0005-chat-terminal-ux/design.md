# Diseño — Chat terminal UX

## Capas afectadas

- `arka-ui`: `SessionTab`, `ChatMessage`, `render_chat`, `render_raw`,
  `ansi::sanitize`, `key_bytes`.
- `arka-application`/infra: sin cambios; se reutilizan los bytes del
  `TerminalEvent::Data`.

## Estado por pestaña

```rust
pub struct SessionTab {
    id: SessionId,
    status: TabStatus,
    parser: vt100::Parser,       // fuente de verdad para la vista real
    chat: Vec<ChatMessage>,      // presentación
    input: String,
    raw_mode: bool,
    cwd: Option<PathBuf>,
    osc7: Osc7Parser,
    metrics: MetricsState,
    // receiver de TerminalEvent, last_size…
}

pub enum ChatRole { You, Terminal, System }
```

## Flujo de datos

1. `TerminalEvent::Data(bytes)` llega al frame.
2. `parser.process(&bytes)` actualiza la pantalla real.
3. `ansi::sanitize(&bytes)` produce texto legible.
4. Si el último mensaje es `Terminal`, se concatena; si no, se crea uno nuevo.
5. `osc7.feed(&bytes)` puede actualizar el cwd y disparar la detección git.
6. Si el total supera 120 000 caracteres, se eliminan mensajes antiguos.

## Envío

- Chat: `WriteToSession { data: format!("{line}\r") }`; se añade burbuja «Tú».
- Raw: se traducen eventos egui a bytes POSIX (`\r`, `0x7f`, `\x1b[A`, Ctrl+C =
  `0x03`, etc.) con `application_cursor` para SS3 vs CSI.
- Paste: `Event::Paste` se envía tal cual.

## Render raw

- Fuente monoespaciada 14; se calcula ancho de celda con `Fonts::glyph_width`.
- Se resuelve el tamaño objetivo (cols/rows) y se llama `Parser::set_size` +
  `ResizeSession`.
- Se dibuja fondo por celda solo si no es el default, y texto por *runs* con el
  mismo color para reducir draw calls.
- Colores `vt100::Color` → paleta xterm 256; `inverse` intercambia fg/bg.
- Cursor dibujado con el acento del perfil cuando la vista tiene foco.

## Render chat

- Burbujas redondeadas: «Tú» alineado a la derecha con tinte del acento;
  «Terminal» a la izquierda con fondo de tarjeta; «Sistema» centrado y discreto.
- ScrollArea con `stick_to_bottom(true)` e id por sesión.
- Composer con avatar del perfil, TextEdit de una línea y botón.

## Riesgos

- El eco del shell y el prompt aparecen en el chat: se necesitará shell
  integration/prompt detection (ARK-501).
- Salidas con UTF-8 partido entre chunks pueden corromperse (`from_utf8_lossy`);
  pendiente buffer incremental (ARK-502).
- `alternate_screen` en modo chat no se detecta; sugerir cambio (ARK-503).
- No hay selección/copia ni búsqueda (ARK-504).
