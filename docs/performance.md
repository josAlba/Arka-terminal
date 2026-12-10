# Rendimiento — tamaño del binario y arranque

Notas para mantener el binario de release ligero (**ARK-1007**, objetivo
< 30 MB) y el arranque rápido (**ARK-1008**, objetivo < 500 ms hasta el primer
frame en un arranque en frío razonable). Todo lo de aquí es local: no hay
telemetría ni envío de métricas.

## Perfil de release

El workspace ajusta el perfil `release` en el `Cargo.toml` raíz:

```toml
[profile.release]
lto = "thin"
codegen-units = 1
strip = "symbols"
panic = "abort"
```

| Opción | Qué hace | Coste |
| --- | --- | --- |
| `lto = "thin"` | Inlining y eliminación de código muerto entre crates. | Build más lento que el LTO por defecto. |
| `codegen-units = 1` | Unidad de codegen única: mejor optimización y binario más pequeño. | Menos paralelismo al compilar. |
| `strip = "symbols"` | Elimina símbolos de depuración del binario final. | Los backtraces de release salen sin nombres. |
| `panic = "abort"` | Aborta en `panic` en vez de desenrollar la pila; quita las tablas de unwinding. | Un `panic` en release termina el proceso sin `Drop`; la UI no tenía recuperación de panics de todos modos. |

`panic = "abort"` **solo** afecta al perfil `release`. `cargo test --workspace`
usa `dev`/`test`, así que los tests siguen con unwinding normal. Un build limpio
de release es notablemente más lento que el de desarrollo (varios minutos en un
portátil); es el precio de `lto`, `codegen-units = 1` y recompilar dependencias
al cambiar la estrategia de panic.

No se desactivan features de `eframe`/`wgpu`: el renderer y la carga de imágenes
son parte del producto y recortarlas cambiaría comportamiento.

## Medir el tamaño

```bash
cargo build --release
ls -lh target/release/arka
stat -c '%s bytes' target/release/arka   # Linux
```

El paquete se llama `arka-ui`, pero el binario es `target/release/arka`. Si
existe `size` en el sistema (binutils), `size target/release/arka` desglosa
secciones; `cargo bloat` es una alternativa opcional que **no** es dependencia
del repo.

Cifras de referencia medidas en Linux x86_64 con la toolchain estable del repo:

| Fecha | Perfil | Tamaño |
| --- | --- | --- |
| 2026-12-10 | antes (`lto=thin`, `codegen-units=1`, `strip=true`) | 31.882.504 bytes (~30,4 MiB) |
| 2026-12-10 | después (+ `panic="abort"`, `strip="symbols"`) | _(ver nota al final)_ |

El tamaño depende de la toolchain, del linker y de las features activas; compara
siempre en la misma máquina y con la misma toolchain.

## Medir el arranque

La app acepta una traza de fases opt-in:

```bash
ARKA_STARTUP_TRACE=1 cargo run --release -p arka-ui 2> /tmp/arka-startup.log
# o con un binario ya compilado
ARKA_STARTUP_TRACE=1 ./target/release/arka 2> /tmp/arka-startup.log
```

Cada línea se escribe en **stderr** con el tiempo desde la marca anterior y el
total desde el origen del proceso:

```
arka-startup: config              +    0.3 ms  total     0.3 ms
arka-startup: data-dir+lock       +    0.2 ms  total     0.5 ms
arka-startup: passphrase          +    0.0 ms  total     0.5 ms
arka-startup: database            +    2.1 ms  total     2.6 ms
arka-startup: secrets             +    0.1 ms  total     2.7 ms
arka-startup: keyring             +   35.4 ms  total    38.1 ms
arka-startup: retention           +    0.4 ms  total    38.5 ms
arka-startup: adapters            +    0.2 ms  total    38.7 ms
arka-startup: application         +    0.0 ms  total    38.7 ms
arka-startup: runtime             +    0.1 ms  total    38.8 ms
arka-startup: ui-app              +  180.0 ms  total   218.8 ms
arka-startup: first-frame         +   12.0 ms  total   230.8 ms
```

Fases y qué incluyen:

| Fase | Qué mide |
| --- | --- |
| `config` | Leer `config.json` y resolver variables de entorno. |
| `data-dir+lock` | Crear el directorio de datos y tomar `arka.lock`. |
| `passphrase` | Resolver la passphrase (solo si hay cifrado activo). |
| `database` | Abrir SQLite, migrar y hacer el checkpoint WAL. |
| `secrets` | Construir el almacén de secretos (archivo y cifrado). |
| `keyring` | Único sondeo al keyring del sistema; puede bloquear en DBus. |
| `retention` | Aplicar la retención de historial (best effort). |
| `adapters` | Construir PTY, SSH, métricas, git, SFTP, vault. |
| `application` | Ensamblar el `Application` de CQRS. |
| `runtime` | Volver de `bootstrap` a `main`. |
| `ui-app` | Crear la ventana/contexto y `ArkaApp::new`. |
| `first-frame` | Inicio del primer pase de UI (primer `update`). |

Con `ARKA_STARTUP_TRACE` sin definir (o en `0`/`false`), la traza es un no-op:
no imprime nada y no cambia el orden de arranque. Solo escribe en stderr; no hay
telemetría. El primer frame se reporta cuando empieza el primer pase de UI, justo
antes del dibujado; no incluye la presentación real en pantalla, que depende de
la GPU y del compositor.

Cómo interpretar los números:

- El sondeo de keyring es la fase más variable: en sistemas con Secret Service
  puede tardar decenas de milisegundos; sin keyring falla rápido. Se mantiene
  porque decide el aviso de contraseñas en texto plano.
- El primer arranque abre/crea la base de datos y migra; los siguientes suelen
  ser más rápidos.
- La caché de disco y el driver gráfico influyen en `ui-app` y `first-frame`.
- Para comparar, ejecuta varias veces y quédate con la mediana.

## Benchmarks

Los benchmarks de UI (Criterion) cubren parseo ANSI/chat y carga:

```bash
cargo bench -p arka-ui
cargo bench -p arka-ui --bench parsers
cargo bench -p arka-ui --bench load
```

Los resultados quedan en `target/criterion/`. Para el arranque de pared a pared
(proceso completo, incluyendo presentación) se puede usar `hyperfine` u otra
herramienta externa; no es dependencia del proyecto:

```bash
hyperfine --warmup 2 './target/release/arka'
```

## Limitaciones

- Las cifras son de Linux x86_64; macOS arm64 y Windows x86_64 pueden diferir.
- `panic = "abort"` y `strip = "symbols"` degradan el diagnóstico de un fallo en
  release (sin unwind, backtraces sin nombres). Para depurar, compila sin esas
  opciones o con `--profile dev`.
- El objetivo < 30 MB y el < 500 ms de arranque son metas de referencia, no
  garantías en cualquier máquina.
- La traza no instrumenta el renderer (`wgpu`) ni la presentación final; mide
  hasta el inicio del primer pase de UI.
