# Auditoría de accesibilidad — Arka Terminal

Estado actual y huecos conocidos. No es una certificación WCAG.

## Contraste (calculado)

Pares estáticos sobre el tema oscuro:

| Par | Ratio |
| --- | ---: |
| `TEXT` / `BG` | 16.24 |
| `TEXT` / `CARD` | 14.56 |
| `MUTED` / `BG` | 6.46 |
| `MUTED` / `PANEL` | 6.21 |
| `MUTED` / `CARD` | 5.79 |
| `GREEN` / `BG` | 10.30 |
| `AMBER` / `BG` | 11.87 |
| `RED` / `BG` | 7.16 |
| `ACCENT` / `BG` | 10.64 |
| `TERM_FG` / `TERM_BG` | 14.53 |

Todos superan AA (4.5:1) para texto normal en los tamaños actuales. Los chips
usan 10.5 px y `MUTED` sobre `CARD` (5.79:1), aceptable pero pequeño.

## Tipografía

- Body 14 px, botones 13 px, small 11.5 px, chips 10.5 px.
- Chat 13 px monoespaciado; terminal 14 px monoespaciado.
- No hay ajuste de tamaño de fuente ni tema de alto contraste.

## Teclado

- Tab recorre widgets estándar de egui.
- **No hay atajos globales** (Ctrl+T/W/F, navegación de paneles, splits).
- Cerrar pestaña solo con el botón `×`; búsqueda solo con el botón.
- Chat: hace falta foco + Enter; Escape cierra búsqueda.
- Enlaces: Ctrl+clic (ratón); no hay activación por teclado.
- El terminal toma foco al hacer clic; no hay atajo para enfocarlo.
- Los modales no tienen focus trap ni foco inicial explícito.

## Lector de pantalla / AccessKit

- eframe incluye `accesskit`: botones, labels y TextEdit se exponen.
- La cuadrícula del terminal es texto pintado a mano y **no** se expone como texto.
- Marcadores de pestaña (`●◐×○`), `↻` y avatares no tienen nombre accesible.
- Toasts/estado son labels; puede que no se anuncien si el foco está lejos.
- Los tooltips son solo hover; no hay equivalente por teclado.

## Prioridades

1. Focus trap y foco inicial en onboarding y modales.
2. Atajos globales configurables (nueva pestaña, cerrar, buscar, split).
3. Exponer el buffer/selección del terminal vía AccessKit y nombres accesibles
   para botones icónicos.
4. Ajuste de tamaño de fuente y mínimo 12 px para chips.
5. Anunciar errores/toasts como live region.
6. Tema de alto contraste y respeto a `prefers-reduced-motion` donde aplique.
