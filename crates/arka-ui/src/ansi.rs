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
    String::from_utf8_lossy(&out).into_owned()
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
    fn keeps_utf8() {
        assert_eq!(sanitize("héllø".as_bytes()), "héllø");
    }
}
