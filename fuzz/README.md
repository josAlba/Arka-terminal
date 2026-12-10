# Fuzzing — Arka Terminal (ARK-903)

Standalone [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) workspace for
the parsers that touch untrusted terminal output. It is intentionally **not** a
member of the root workspace: `fuzz/Cargo.toml` has its own empty `[workspace]`
table and the root manifest only includes `crates/*`, so no root change is
needed.

## Targets

| Target | Code under test | Invariants |
| --- | --- | --- |
| `sanitize` | `arka-ui/src/ansi.rs` (`sanitize`, `Utf8Sanitizer`) and `arka-ui/src/chat_filter.rs` (`ChatFilter`) | No panic; no escape/control bytes leak; output stays within the lossy-UTF-8 ceiling of its input. |
| `osc7` | `arka-application/src/osc7.rs` (`Osc7Parser`) | No panic; every reported path is non-empty and absolute; values are bounded by the 8 KiB internal buffer; a valid sequence is still recognised after more than `MAX_BUFFER` of noise. |

Both targets include the real source files with `#[path = "..."]`, exactly like
the property tests and benchmarks, so the fuzzed code is the production code.

## Setup

```bash
rustup toolchain install nightly
cargo install cargo-fuzz
```

`cargo-fuzz` needs a nightly toolchain for the sanitizer runtime; the stable
workspace toolchain is unaffected.

## Run

```bash
# List targets.
cargo +nightly fuzz list

# Run each target (Ctrl-C to stop).
cargo +nightly fuzz run sanitize
cargo +nightly fuzz run osc7

# Short deterministic run for a smoke check.
cargo +nightly fuzz run sanitize -- -max_total_time=60 -max_len=65536
cargo +nightly fuzz run osc7 -- -max_total_time=60 -max_len=65536
```

## Corpus and artifacts

- Seeds live in `fuzz/corpus/<target>/`. cargo-fuzz creates the directory on
  the first run; add small hand-written inputs there to keep interesting cases
  (split OSC prefixes, invalid UTF-8, C1 controls, prompt echoes).
- Inputs that crash are written to `fuzz/artifacts/<target>/`. Reproduce with
  `cargo +nightly fuzz run <target> fuzz/artifacts/<target>/<file>`.
- Shrink a crash with
  `cargo +nightly fuzz tmin <target> fuzz/artifacts/<target>/<file>`.
- Generated build output (`fuzz/target/`), corpora and artifacts are local and
  are not meant to be committed.

## CI

The fuzz targets are **not part of normal CI** or of
`cargo test --workspace` / `cargo clippy --workspace`: they need nightly and a
long-running process. Run them locally before release, or wire a separate
scheduled job if the project ever adopts one.
