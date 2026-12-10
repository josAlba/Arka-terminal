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

Cifras de referencia medidas en Linux x86_64 con la toolchain estable del repo
el 2026-12-10, compilando **el mismo árbol de fuentes** con cada perfil:

| Perfil | Tamaño |
| --- | --- |
| Antes: `lto="thin"`, `codegen-units=1`, `strip=true` | 37.946.864 bytes (~36,2 MiB) |
| Después: + `strip="symbols"`, `panic="abort"` | 34.847.344 bytes (~33,2 MiB) |
| Diferencia | −3.099.520 bytes (−8,17 %) |

`strip = "symbols"` es equivalente a `strip = true`, así que la mejora viene de
`panic = "abort"`. Aun así el binario **sigue por encima del objetivo de 30 MB**:
el grueso son `eframe`/`wgpu` y las fuentes/imágenes embebidas. Bajar de ahí
exigiría recortar features del renderer o dependencias, lo que cambiaría
comportamiento y queda fuera de este ajuste de perfil.

Cuidado al comparar con artefactos antiguos: un `target/release/arka` de una
fecha anterior puede ser más pequeño simplemente porque no incluía features
posteriores (jump host, worktrees de git, paneles de forwarding…). Compara
siempre en la misma máquina, con la misma toolchain y el mismo código.

El tamaño depende de la toolchain, del linker y de las features activas.

## Medir el arranque

La app acepta una traza de fases opt-in:

```bash
ARKA_STARTUP_TRACE=1 cargo run --release -p arka-ui 2> /tmp/arka-startup.log
# o con un binario ya compilado
ARKA_STARTUP_TRACE=1 ./target/release/arka 2> /tmp/arka-startup.log
```

Cada línea se escribe en **stderr** con el tiempo desde la marca anterior y el
total desde el origen del proceso:

Salida real de un arranque en Linux x86_64 sin servidor gráfico (por eso no
llega a `ui-app` ni `first-frame`; con ventana se añaden esas dos líneas):

```
arka-startup: config         +    0.0 ms  total     0.0 ms
arka-startup: data-dir+lock  +    0.1 ms  total     0.1 ms
arka-startup: passphrase     +    0.0 ms  total     0.1 ms
arka-startup: database       +    4.7 ms  total     4.8 ms
arka-startup: secrets        +    0.1 ms  total     4.9 ms
arka-startup: keyring        +   20.8 ms  total    25.7 ms
arka-startup: retention      +    0.1 ms  total    25.8 ms
arka-startup: adapters       +    0.2 ms  total    26.1 ms
arka-startup: application    +    0.0 ms  total    26.1 ms
arka-startup: runtime        +   26.1 ms  total    26.1 ms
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

### ¿Merece la pena diferir el sondeo del keyring?

Se midió antes de moverlo. En el arranque de referencia el sondeo tarda ~8-21 ms
(la variación depende de DBus/Secret Service) y el resto de `bootstrap` suma
~5 ms; `adapters` y `application` son < 1 ms. Diferirlo ahorraría como mucho
esas decenas de milisegundos, pero retrasaría el aviso de "contraseñas en texto
plano" y complicaría el orden de arranque. Por eso se mantiene como un único
sondeo síncrono al inicio: el coste real está en la creación de la ventana y el
primer frame, no en el keyring. Los adaptadores tampoco hacen trabajo pesado
antes del primer frame, así que no se reordena nada más.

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
