//! Load-level benchmarks for the UI hot paths (ARK-910).
//!
//! These are coarser than `benches/parsers.rs`: they feed the sizes the app is
//! expected to survive in real use (a 10k-line chat, a full 200x50 screen and a
//! transcript with 10k links). The crate is a binary, so the modules are
//! included by path, exactly like the micro-benchmarks and property tests.
//!
//! Run with `cargo bench -p arka-ui --bench load` or compile only with
//! `cargo bench -p arka-ui --no-run`.

use std::{num::NonZeroU16, time::Duration};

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

use criterion::{black_box, criterion_group, criterion_main, BatchSize, Criterion, Throughput};
use terminal::{ChatMessage, ChatRole};

/// Same budget as `SessionTab::trim_chat` in `terminal.rs`.
const CHAT_MAX_CHARS: usize = 120_000;

/// Mirrors the append + trim loop of `SessionTab::append_terminal_text` /
/// `trim_chat`, using the production `ChatMessage` type. Keeping the loop here
/// avoids constructing a full session (PTY channel, metrics, egui state) for a
/// data-structure benchmark.
fn append_and_trim(chat: &mut Vec<ChatMessage>, text: String) {
    chat.push(ChatMessage {
        role: ChatRole::Terminal,
        text,
        command: None,
        collapsed: false,
        exit_code: None,
        created_at: None,
        images: Vec::new(),
    });
    // The production method recomputes the total on every append; mirroring
    // that is the point of the load case.
    let mut total: usize = chat.iter().map(|message| message.text.len()).sum();
    while total > CHAT_MAX_CHARS && chat.len() > 1 {
        if let Some(removed) = chat.first() {
            total = total.saturating_sub(removed.text.len());
        }
        chat.remove(0);
    }
}

/// Ten thousand realistic chat lines (prompt plus command) of ~70 bytes.
fn chat_lines() -> Vec<String> {
    (0..10_000)
        .map(|index| {
            format!("user@host:~/proyecto$ cargo test --package arka-ui --test caso_{index:05}\n")
        })
        .collect()
}

fn bench_chat_append_trim(criterion: &mut Criterion) {
    let lines = chat_lines();
    let bytes: u64 = lines.iter().map(|line| line.len() as u64).sum();
    let mut group = criterion.benchmark_group("ui/load/chat");
    group.throughput(Throughput::Bytes(bytes));
    group.sample_size(10);
    group.warm_up_time(Duration::from_secs(1));
    group.measurement_time(Duration::from_secs(3));
    group.bench_function("append_10k_trim_120k", |bencher| {
        bencher.iter(|| {
            let mut chat: Vec<ChatMessage> = Vec::with_capacity(lines.len());
            for line in &lines {
                append_and_trim(&mut chat, line.clone());
            }
            black_box((chat.len(), chat.first().map(|message| message.text.len())))
        });
    });
    group.finish();
}

/// A full 200x50 screen: 50 lines of 200 columns, each with SGR colors.
fn screen_200x50() -> Vec<u8> {
    let mut payload = Vec::with_capacity(12 * 1024);
    for row in 0..50 {
        payload.extend_from_slice(b"\x1b[1;32m");
        let prefix = format!("row {row:02} | ");
        payload.extend_from_slice(prefix.as_bytes());
        payload.extend(std::iter::repeat_n(b'.', 200 - prefix.len()));
        payload.extend_from_slice(b"\x1b[0m\r\n");
    }
    payload
}

fn bench_terminal_feed(criterion: &mut Criterion) {
    let payload = screen_200x50();
    let chunks: Vec<&[u8]> = payload.chunks(256).collect();
    let mut group = criterion.benchmark_group("ui/load/terminal");
    group.throughput(Throughput::Bytes(payload.len() as u64));
    group.bench_function("feed_200x50", |bencher| {
        bencher.iter_batched(
            || {
                vt100::Parser::new(
                    NonZeroU16::new(50).expect("rows"),
                    NonZeroU16::new(200).expect("cols"),
                    2_000,
                )
            },
            |mut parser| {
                for chunk in &chunks {
                    parser.process(black_box(chunk));
                }
                black_box(parser.screen().size())
            },
            BatchSize::SmallInput,
        );
    });
    group.finish();
}

/// A transcript with ten thousand `https` links, one per line.
fn transcript_with_links() -> String {
    let mut text = String::with_capacity(10_000 * 72);
    for index in 0..10_000 {
        text.push_str("detalle en https://example.com/arka/bench/");
        text.push_str(&index.to_string());
        text.push_str("/docs?page=42#salida\n");
    }
    text
}

fn bench_split_links(criterion: &mut Criterion) {
    let transcript = transcript_with_links();
    let mut group = criterion.benchmark_group("ui/load/split_links");
    group.throughput(Throughput::Bytes(transcript.len() as u64));
    group.sample_size(20);
    group.warm_up_time(Duration::from_secs(1));
    group.measurement_time(Duration::from_secs(3));
    group.bench_function("transcript_10k_links", |bencher| {
        bencher.iter(|| black_box(terminal::split_links(black_box(&transcript)).len()));
    });
    group.finish();
}

criterion_group!(benches, bench_chat_append_trim, bench_terminal_feed, bench_split_links);
criterion_main!(benches);
