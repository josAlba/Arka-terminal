//! Turns a raw terminal byte stream into readable chat text.

/// Removes ANSI/VT escape sequences, normalizes newlines and applies
/// backspaces. Used by the chat view; the raw view still gets the untouched
/// bytes through `vt100`.
#[must_use]
pub fn sanitize(bytes: &[u8]) -> String {
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            0x1b => {
                index += 1;
                match bytes.get(index) {
                    Some(b']') => {
                        // OSC: skip until BEL or ST.
                        index += 1;
                        while index < bytes.len() {
                            if bytes[index] == 0x07 {
                                index += 1;
                                break;
                            }
                            if bytes[index] == 0x1b && bytes.get(index + 1) == Some(&b'\\') {
                                index += 2;
                                break;
                            }
                            index += 1;
                        }
                    }
                    Some(b'[') => {
                        // CSI: skip until a final byte in 0x40..=0x7e.
                        index += 1;
                        while index < bytes.len() {
                            let byte = bytes[index];
                            index += 1;
                            if (0x40..=0x7e).contains(&byte) {
                                break;
                            }
                        }
                    }
                    Some(b'P') | Some(b'^') | Some(b'_') => {
                        // DCS / PM / APC: skip until ST.
                        index += 1;
                        while index < bytes.len() {
                            if bytes[index] == 0x1b && bytes.get(index + 1) == Some(&b'\\') {
                                index += 2;
                                break;
                            }
                            index += 1;
                        }
                    }
                    Some(_) => index += 1,
                    None => {}
                }
            }
            b'\r' => {
                if bytes.get(index + 1) == Some(&b'\n') {
                    index += 1;
                }
                out.push(b'\n');
                index += 1;
            }
            b'\n' | b'\t' => {
                out.push(bytes[index]);
                index += 1;
            }
            0x08 => {
                out.pop();
                index += 1;
            }
            byte if byte < 0x20 || byte == 0x7f => {
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    // Drop C1 control characters too (U+0080..=U+009F), which UTF-8 can encode
    // but the chat must never render as invisible/garbled controls.
    String::from_utf8_lossy(&out)
        .chars()
        .filter(|character| !('\u{80}'..='\u{9f}').contains(character))
        .collect()
}

/// Stateful UTF-8 aware wrapper around [`sanitize`].
///
/// Terminal chunks may split a multi-byte UTF-8 character in half. This type
/// keeps the incomplete trailing bytes for the next call so that the chat never
/// shows a replacement character for a character that arrives in two reads.
#[derive(Debug, Default)]
pub struct Utf8Sanitizer {
    pending: Vec<u8>,
}

impl Utf8Sanitizer {
    #[must_use]
    pub const fn new() -> Self {
        Self { pending: Vec::new() }
    }

    /// Sanitizes the complete part of `bytes`, buffering any incomplete trailing
    /// UTF-8 sequence until the next call.
    pub fn push(&mut self, bytes: &[u8]) -> String {
        let mut buffer = std::mem::take(&mut self.pending);
        buffer.extend_from_slice(bytes);
        let split = complete_utf8_len(&buffer);
        self.pending = buffer[split..].to_vec();
        sanitize(&buffer[..split])
    }
}

/// Returns the length of the prefix that ends on a complete UTF-8 boundary.
fn complete_utf8_len(bytes: &[u8]) -> usize {
    let mut start = bytes.len();
    let mut continuations = 0;
    while start > 0 && bytes[start - 1] & 0xc0 == 0x80 && continuations < 3 {
        start -= 1;
        continuations += 1;
    }
    if start == 0 {
        // The whole buffer is continuation bytes (invalid): let `sanitize`
        // handle it lossily.
        return bytes.len();
    }

    let lead = bytes[start - 1];
    let needed = match lead {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        // Invalid lead byte: let `sanitize` handle it lossily.
        _ => return bytes.len(),
    };
    let available = bytes.len() - (start - 1);
    if available < needed {
        start - 1
    } else {
        bytes.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_colors_and_cursor_codes() {
        let raw = b"\x1b[1;32mhola\x1b[0m \x1b[2Kmundo\x1b[0m";
        assert_eq!(sanitize(raw), "hola mundo");
    }

    #[test]
    fn strips_osc_titles() {
        let raw = b"\x1b]0;mi titulo\x07texto";
        assert_eq!(sanitize(raw), "texto");
    }

    #[test]
    fn normalizes_crlf_and_cr() {
        assert_eq!(sanitize(b"uno\r\ndos\rtres"), "uno\ndos\ntres");
    }

    #[test]
    fn applies_backspace() {
        assert_eq!(sanitize(b"abc\x08d"), "abd");
    }

    #[test]
    fn strips_c1_control_characters() {
        // U+0080 is a C1 control encoded as C2 80 in UTF-8.
        assert_eq!(sanitize(b"a\xc2\x80b"), "ab");
    }

    #[test]
    fn keeps_utf8() {
        assert_eq!(sanitize("héllø".as_bytes()), "héllø");
    }

    #[test]
    fn reassembles_emoji_split_across_chunks() {
        let mut sanitizer = Utf8Sanitizer::new();
        let bytes = "😀".as_bytes();
        assert_eq!(sanitizer.push(&bytes[..2]), "");
        assert_eq!(sanitizer.push(&bytes[2..]), "😀");
    }

    #[test]
    fn reassembles_accented_char_split_across_chunks() {
        let mut sanitizer = Utf8Sanitizer::new();
        assert_eq!(sanitizer.push(&[0xc3]), "");
        assert_eq!(sanitizer.push(&[0xa9]), "é");
        assert!(!sanitizer.push(b"").contains('\u{fffd}'));
    }

    #[test]
    fn buffers_incomplete_char_after_ascii_text() {
        let mut sanitizer = Utf8Sanitizer::new();
        assert_eq!(sanitizer.push(b"a\xc3"), "a");
        assert_eq!(sanitizer.push(b"\xa9"), "é");
    }

    #[test]
    fn keeps_surrounding_text_when_a_char_is_split() {
        let mut sanitizer = Utf8Sanitizer::new();
        let bytes = "a😀b".as_bytes();
        assert_eq!(sanitizer.push(&bytes[..2]), "a");
        assert_eq!(sanitizer.push(&bytes[2..]), "😀b");
    }

    #[test]
    fn accumulates_normal_text_across_chunks() {
        let mut sanitizer = Utf8Sanitizer::new();
        let mut out = String::new();
        out.push_str(&sanitizer.push(b"hola "));
        out.push_str(&sanitizer.push(b"mun"));
        out.push_str(&sanitizer.push(b"do\n"));
        assert_eq!(out, "hola mundo\n");
    }

    #[test]
    fn still_strips_ansi_while_buffering_utf8() {
        let mut sanitizer = Utf8Sanitizer::new();
        assert_eq!(sanitizer.push(b"\x1b[1;32mhola"), "hola");
        assert_eq!(sanitizer.push(b"\x1b[0m"), "");
    }
}
