//! Fuzz target for the chat text pipeline: `ansi::sanitize`,
//! `ansi::Utf8Sanitizer` and `ChatFilter` (ARK-903).
//!
//! The UI crate is a binary, so the pure modules are included by path exactly
//! like the property tests and benchmarks do. Nothing here talks to egui, the
//! PTY or the network.

#![no_main]

use libfuzzer_sys::fuzz_target;

#[allow(dead_code)]
#[path = "../../crates/arka-ui/src/ansi.rs"]
mod ansi;

#[allow(dead_code)]
#[path = "../../crates/arka-ui/src/chat_filter.rs"]
mod chat_filter;

use chat_filter::ChatFilter;

/// `String::from_utf8_lossy` emits at most three bytes (U+FFFD) per invalid
/// input byte, so this is the hard ceiling for sanitizer output.
const LOSSY_GROWTH: usize = 3;

/// Splits `text` at char boundaries so a fuzz-chosen chunk size never panics
/// on the harness side.
fn chunks_by_chars(text: &str, chunk: usize) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let end = rest.char_indices().nth(chunk).map_or(rest.len(), |(index, _)| index);
        let (head, tail) = rest.split_at(end);
        rest = tail;
        Some(head)
    })
}

fuzz_target!(|data: &[u8]| {
    // `chunk` is derived from the input so libFuzzer explores split points of
    // escape sequences and multi-byte UTF-8 characters.
    let chunk = 1 + usize::from(data.first().copied().unwrap_or(0)) % 97;

    // 1. One-shot sanitize: no panic, no escapes or control bytes, bounded
    // output.
    let text = ansi::sanitize(data);
    assert!(
        text.len() <= data.len().saturating_mul(LOSSY_GROWTH) + LOSSY_GROWTH,
        "sanitize grew beyond the lossy-UTF-8 ceiling: {} bytes from {}",
        text.len(),
        data.len()
    );
    assert!(
        !text.chars().any(|character| character.is_control()
            && character != '\n'
            && character != '\t'),
        "sanitize left an unrenderable control character: {text:?}"
    );

    // 2. Stateful sanitizer: arbitrary chunk boundaries, same output ceiling.
    let mut sanitizer = ansi::Utf8Sanitizer::new();
    let mut sanitized = String::new();
    for piece in data.chunks(chunk) {
        sanitized.push_str(&sanitizer.push(piece));
    }
    assert!(
        sanitized.len() <= data.len().saturating_mul(LOSSY_GROWTH) + LOSSY_GROWTH,
        "Utf8Sanitizer grew beyond the lossy-UTF-8 ceiling"
    );
    assert!(!sanitized.contains('\x1b'), "Utf8Sanitizer leaked an escape byte");

    // 3. ChatFilter: exercise the echo path with a fuzz-supplied command and
    // arbitrary sanitized chunks. The filter must never panic and its output
    // must stay bounded by its input (one newline is stripped and re-added).
    let command = String::from_utf8_lossy(data)
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned();
    let mut filter = ChatFilter::new();
    filter.on_submit(&command);

    let mut output = String::new();
    for piece in chunks_by_chars(&sanitized, chunk) {
        output.push_str(&filter.push(piece));
    }
    output.push_str(&filter.finish());

    assert!(
        output.len() <= sanitized.len() + 4,
        "ChatFilter output grew beyond its input: {} bytes from {}",
        output.len(),
        sanitized.len()
    );
    assert!(!output.contains('\x1b'), "ChatFilter leaked an escape byte");
    assert!(
        !output.chars().any(|character| character.is_control()
            && character != '\n'
            && character != '\t'),
        "ChatFilter emitted an unrenderable control character"
    );
});
