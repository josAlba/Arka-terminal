//! Micro-benchmarks for the pure parsers that run on every chunk (ARK-906).
//!
//! The crate is a binary, so the modules are included by path, exactly like
//! `tests/properties.rs` does. The three parsers are dependency-light and never
//! open a window, which keeps the benchmark deterministic and CI-friendly.
//!
//! Run with `cargo bench -p arka-ui` or compile only with
//! `cargo bench -p arka-ui --no-run`.

// `terminal.rs` re-exports a lot of UI helpers that this benchmark does not
// exercise; without the allow the bench target would fail clippy on dead code.
#[allow(dead_code, unused_imports)]
#[path = "../src/i18n.rs"]
mod i18n;

#[allow(dead_code, unused_imports)]
#[path = "../src/ansi.rs"]
mod ansi;

#[allow(dead_code)]
#[path = "../src/chat_filter.rs"]
mod chat_filter;

#[allow(dead_code)]
#[path = "../src/theme.rs"]
mod theme;

#[allow(dead_code, unused_imports)]
#[path = "../src/tmux.rs"]
mod tmux;

#[allow(dead_code)]
#[path = "../src/terminal.rs"]
mod terminal;

use chat_filter::ChatFilter;
use criterion::{black_box, criterion_group, criterion_main, BatchSize, Criterion, Throughput};

/// A realistic `cargo build` log: SGR colors, an OSC title, CRLF and paths.
fn build_log() -> Vec<u8> {
    let mut log = Vec::with_capacity(24 * 1024);
    log.extend_from_slice(b"\x1b]0;cargo build\x07");
    for index in 0..200 {
        log.extend_from_slice(b"\x1b[32m   Compiling\x1b[0m \x1b[1marka-domain\x1b[0m v0.1.0");
        log.extend_from_slice(b" (/home/josalba/github/Arka-ssh/crates/arka-domain)\r\n");
        if index % 25 == 0 {
            log.extend_from_slice(b"\x1b[1m\x1b[33mwarning\x1b[0m: unused variable: `x`\n");
            log.extend_from_slice(
                b"  --> crates/arka-ui/src/app.rs:120:9\n   |\n120 | let x = 1;\n   |     ^ help: if this is intentional, prefix it with an underscore: `_x`\n",
            );
        }
        log.extend_from_slice(
            b"\x1b[36m     Running\x1b[0m unittests src/lib.rs (target/debug/deps/arka_domain-0f2a)\n",
        );
    }
    log
}

/// The sanitized version of a build log, one line per push.
fn chat_lines() -> Vec<String> {
    let text = ansi::sanitize(&build_log());
    text.lines().map(|line| format!("{line}\n")).collect()
}

/// A long chat transcript, about 20 KiB, with a link every other line.
fn transcript() -> String {
    let mut text = String::with_capacity(24 * 1024);
    for index in 0..200 {
        text.push_str("user@host:~/proyecto$ cargo test --package arka-ui\n");
        text.push_str("test result: ok. 42 passed; 0 failed; finished in 0.12s\n");
        if index % 2 == 0 {
            text.push_str(
                "detalle en https://doc.rust-lang.org/std/vec/struct.Vec.html y https://example.com/arka/bench?line=42#output\n",
            );
        }
        text.push_str("warning: unused variable: `file` at crates/arka-ui/src/app.rs:3810\n");
    }
    text
}

fn bench_sanitize(criterion: &mut Criterion) {
    let log = build_log();
    let mut group = criterion.benchmark_group("ui/sanitize");
    group.throughput(Throughput::Bytes(log.len() as u64));
    group.bench_function("cargo_build_log", |bencher| {
        bencher.iter(|| ansi::sanitize(black_box(&log)));
    });
    group.finish();
}

fn bench_chat_filter(criterion: &mut Criterion) {
    let lines = chat_lines();
    let mut group = criterion.benchmark_group("ui/chat_filter");
    group.bench_function("push_200_lines", |bencher| {
        bencher.iter_batched(
            ChatFilter::new,
            |mut filter| {
                let mut shown = 0usize;
                for line in &lines {
                    shown += filter.push(black_box(line)).len();
                }
                shown += filter.finish().len();
                black_box(shown)
            },
            BatchSize::SmallInput,
        );
    });
    group.finish();
}

fn bench_split_links(criterion: &mut Criterion) {
    let transcript = transcript();
    let mut group = criterion.benchmark_group("ui/split_links");
    group.throughput(Throughput::Bytes(transcript.len() as u64));
    group.bench_function("long_transcript", |bencher| {
        bencher.iter(|| terminal::split_links(black_box(&transcript)));
    });
    group.finish();
}

/// Ten thousand sanitized chat lines for the load case (ARK-910).
fn load_chat_lines() -> Vec<String> {
    (0..10_000)
        .map(|index| {
            format!("user@host:~/proyecto$ cargo test --package arka-ui --test caso_{index:05}\n")
        })
        .collect()
}

fn bench_chat_filter_load(criterion: &mut Criterion) {
    let lines = load_chat_lines();
    let mut group = criterion.benchmark_group("ui/chat_filter/load");
    group.sample_size(10);
    group.bench_function("push_10k_lines", |bencher| {
        bencher.iter_batched(
            ChatFilter::new,
            |mut filter| {
                let mut shown = 0usize;
                for line in &lines {
                    shown += filter.push(black_box(line)).len();
                }
                shown += filter.finish().len();
                black_box(shown)
            },
            BatchSize::SmallInput,
        );
    });
    group.finish();
}

criterion_group!(
    benches,
    bench_sanitize,
    bench_chat_filter,
    bench_split_links,
    bench_chat_filter_load
);
criterion_main!(benches);
