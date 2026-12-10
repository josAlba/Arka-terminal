//! Fuzz target for the incremental OSC 7 working-directory parser (ARK-903).
//!
//! `Osc7Parser::MAX_BUFFER` caps its internal buffer at 8 KiB. The field is
//! private, so the target asserts the observable consequences instead: no
//! panic, every emitted path is non-empty and starts with `/`, and no emitted
//! value can exceed the buffer's lossy-UTF-8 ceiling.

#![no_main]

use libfuzzer_sys::fuzz_target;

#[allow(dead_code)]
#[path = "../../crates/arka-application/src/osc7.rs"]
mod osc7;

use osc7::Osc7Parser;

/// Mirrors the private `MAX_BUFFER` in `osc7.rs`.
const MAX_BUFFER: usize = 8 * 1024;

/// `String::from_utf8_lossy` can triple a byte sequence.
const LOSSY_GROWTH: usize = 3;

fn assert_update_is_bounded(update: &osc7::CwdUpdate) {
    assert!(!update.path.is_empty(), "OSC 7 emitted an empty path");
    assert!(update.path.starts_with('/'), "OSC 7 path does not start with '/': {:?}", update.path);
    assert!(
        update.path.len() <= MAX_BUFFER.saturating_mul(LOSSY_GROWTH) + 3,
        "OSC 7 path exceeded the buffer ceiling: {} bytes",
        update.path.len()
    );
    if let Some(host) = &update.host {
        assert!(!host.is_empty(), "OSC 7 emitted an empty host");
        assert!(host.len() <= MAX_BUFFER, "OSC 7 host exceeded the buffer: {} bytes", host.len());
    }
}

fuzz_target!(|data: &[u8]| {
    // Split the arbitrary input into PTY-sized chunks, including chunk
    // boundaries that fall in the middle of the escape sequence.
    let chunk = 1 + usize::from(data.first().copied().unwrap_or(0)) % 257;
    let mut parser = Osc7Parser::new();
    for piece in data.chunks(chunk) {
        if let Some(update) = parser.feed(piece) {
            assert_update_is_bounded(&update);
        }
    }

    // Unterminated prefixes must not make the parser grow or panic; repeating
    // them is the worst case for a naive `find` + buffer implementation.
    for _ in 0..64 {
        assert!(parser.feed(b"\x1b]7;file://").is_none());
    }

    // A fresh parser fed more than `MAX_BUFFER` of noise still parses a valid
    // sequence afterwards: the buffer is trimmed, not kept forever.
    let mut bounded = Osc7Parser::new();
    bounded.feed(&vec![b'a'; MAX_BUFFER.saturating_mul(3)]);
    let update = bounded
        .feed(b"\x1b]7;file://bounded/marker\x07")
        .expect("valid OSC 7 after noise was dropped");
    assert_update_is_bounded(&update);
    assert_eq!(update.host.as_deref(), Some("bounded"));
    assert_eq!(update.path, "/marker");
});
