//! Property tests for the pure UI helpers (ARK-903/ARK-904).
//!
//! The crate is a binary, so the modules under test are included by path. Both
//! are dependency-free and never touch egui, which keeps these tests fast.

#[path = "../src/ansi.rs"]
mod ansi;

#[path = "../src/chat_filter.rs"]
mod chat_filter;

use chat_filter::ChatFilter;
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn sanitize_never_panics_and_strips_escape_bytes(
        bytes in prop::collection::vec(any::<u8>(), 0..=512),
    ) {
        let text = ansi::sanitize(&bytes);
        prop_assert!(!text.contains('\x1b'));
        // Every remaining control character must be one the chat can render.
        prop_assert!(
            !text.chars().any(|c| c.is_control() && c != '\n' && c != '\t'),
            "sanitize dejó caracteres de control: {text:?}"
        );
    }

    #[test]
    fn utf8_sanitizer_never_panics_and_strips_escape_bytes(
        chunks in prop::collection::vec(
            prop::collection::vec(any::<u8>(), 0..=64),
            0..=8,
        ),
    ) {
        let mut sanitizer = ansi::Utf8Sanitizer::new();
        for chunk in chunks {
            let text = sanitizer.push(&chunk);
            prop_assert!(!text.contains('\x1b'));
        }
    }

    #[test]
    fn chat_filter_never_panics_on_arbitrary_text(
        command in any::<String>(),
        chunks in prop::collection::vec(any::<String>(), 0..=8),
    ) {
        let mut filter = ChatFilter::new();
        filter.on_submit(&command);
        for chunk in chunks {
            let _ = filter.push(&chunk);
        }
        let _ = filter.finish();
    }

    #[test]
    fn chat_filter_output_is_bounded_by_its_input(
        chunks in prop::collection::vec(any::<String>(), 0..=16),
    ) {
        let mut filter = ChatFilter::new();
        let mut input_len = 0usize;
        let mut newlines = 0usize;
        let mut output_len = 0usize;

        for chunk in chunks {
            input_len += chunk.len();
            newlines += chunk.matches('\n').count();
            output_len += filter.push(&chunk).len();
            // At most the bytes fed plus one newline per line and the single
            // line kept as pending/held: the buffer cannot grow unbounded.
            prop_assert!(output_len <= input_len + newlines + 1);
        }
    }
}
