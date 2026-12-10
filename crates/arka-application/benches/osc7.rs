//! Micro-benchmarks for the incremental OSC 7 parser (ARK-906).
//!
//! The parser runs on every PTY/SSH chunk, so the benchmark covers the two
//! shapes that matter: normal chunks with sparse sequences and a sequence that
//! arrives split byte by byte (the worst case for the buffering path).
//!
//! Run with `cargo bench -p arka-application` or compile only with
//! `cargo bench -p arka-application --no-run`.

use arka_application::Osc7Parser;
use criterion::{black_box, criterion_group, criterion_main, Criterion, Throughput};

const SEQUENCE: &[u8] = b"\x1b]7;file://build-host/home/josalba/Arka%20SSH\x07";

/// Simulates a prompt loop: mostly noise with a cwd report every few chunks.
fn prompt_stream() -> Vec<Vec<u8>> {
    let mut chunks = Vec::with_capacity(256);
    for index in 0..256u32 {
        if index % 16 == 0 {
            chunks.push(SEQUENCE.to_vec());
        } else {
            chunks.push(format!("user@host:~/repo$ make target-{index}\r\n").into_bytes());
        }
    }
    chunks
}

fn bench_feed_chunks(criterion: &mut Criterion) {
    let chunks = prompt_stream();
    let bytes: usize = chunks.iter().map(Vec::len).sum();
    let mut group = criterion.benchmark_group("osc7/feed");
    group.throughput(Throughput::Bytes(bytes as u64));
    group.bench_function("prompt_stream_256_chunks", |bencher| {
        bencher.iter_batched(
            Osc7Parser::new,
            |mut parser| {
                let mut updates = 0usize;
                for chunk in &chunks {
                    updates += usize::from(parser.feed(black_box(chunk)).is_some());
                }
                black_box(updates)
            },
            criterion::BatchSize::SmallInput,
        );
    });
    group.finish();
}

fn bench_split_sequence(criterion: &mut Criterion) {
    // One byte per chunk splits the prefix, payload and terminator.
    let chunks: Vec<[u8; 1]> = SEQUENCE.iter().map(|byte| [*byte]).collect();
    let mut group = criterion.benchmark_group("osc7/feed");
    group.throughput(Throughput::Bytes(SEQUENCE.len() as u64));
    group.bench_function("split_sequence_bytewise", |bencher| {
        bencher.iter_batched(
            Osc7Parser::new,
            |mut parser| {
                let mut updates = 0usize;
                for chunk in &chunks {
                    updates += usize::from(parser.feed(black_box(chunk)).is_some());
                }
                black_box(updates)
            },
            criterion::BatchSize::SmallInput,
        );
    });
    group.finish();
}

fn bench_noise(criterion: &mut Criterion) {
    let noise = vec![b'n'; 1024];
    let mut group = criterion.benchmark_group("osc7/feed");
    group.throughput(Throughput::Bytes(noise.len() as u64));
    group.bench_function("unrelated_kib_without_sequence", |bencher| {
        bencher.iter_batched(
            Osc7Parser::new,
            |mut parser| black_box(parser.feed(black_box(&noise))),
            criterion::BatchSize::SmallInput,
        );
    });
    group.finish();
}

criterion_group!(benches, bench_feed_chunks, bench_split_sequence, bench_noise);
criterion_main!(benches);
