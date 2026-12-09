//! Minimal OSC 7 parser used for shell integration.
//!
//! Most shells can report their working directory with
//! `ESC ] 7 ; file://host/path BEL` (or `ESC \`). Detecting it lets Arka show
//! the git branch of the directory the user is actually in, not just the
//! directory the app was launched from.

/// A working directory reported by the remote or local shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CwdUpdate {
    pub host: Option<String>,
    pub path: String,
}

const PREFIX: &[u8] = b"\x1b]7;";
const MAX_BUFFER: usize = 8 * 1024;

/// Incremental OSC 7 parser: feed it raw terminal bytes, get cwd updates.
#[derive(Debug, Default)]
pub struct Osc7Parser {
    buffer: Vec<u8>,
}

impl Osc7Parser {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds a chunk of terminal output. Returns the last cwd reported in the
    /// chunk, if any. Partial sequences are buffered for the next call.
    pub fn feed(&mut self, data: &[u8]) -> Option<CwdUpdate> {
        self.buffer.extend_from_slice(data);
        if self.buffer.len() > MAX_BUFFER {
            let keep = self.buffer.len().saturating_sub(MAX_BUFFER);
            self.buffer.drain(..keep);
        }

        let mut latest = None;
        loop {
            let Some(start) = find_subslice(&self.buffer, PREFIX) else {
                // Keep only a possible partial prefix at the end.
                let keep = PREFIX.len().saturating_sub(1).min(self.buffer.len());
                if self.buffer.len() > keep {
                    let drain = self.buffer.len() - keep;
                    self.buffer.drain(..drain);
                }
                break;
            };

            let payload_start = start + PREFIX.len();
            let mut end = None;
            let mut terminator_len = 0;
            let mut index = payload_start;
            while index < self.buffer.len() {
                match self.buffer[index] {
                    0x07 => {
                        end = Some(index);
                        terminator_len = 1;
                        break;
                    }
                    0x1b if self.buffer.get(index + 1) == Some(&b'\\') => {
                        end = Some(index);
                        terminator_len = 2;
                        break;
                    }
                    _ => index += 1,
                }
            }

            let Some(end) = end else {
                // Incomplete payload: drop preceding noise and wait.
                if start > 0 {
                    self.buffer.drain(..start);
                }
                break;
            };

            let payload = String::from_utf8_lossy(&self.buffer[payload_start..end]);
            if let Some(update) = parse_payload(&payload) {
                latest = Some(update);
            }
            self.buffer.drain(..end + terminator_len);
        }

        latest
    }
}

fn parse_payload(payload: &str) -> Option<CwdUpdate> {
    let rest = payload.strip_prefix("file://")?;
    let (host, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, "/"),
    };
    let path = percent_decode(path);
    if path.is_empty() {
        return None;
    }
    Some(CwdUpdate { host: (!host.is_empty()).then(|| host.to_owned()), path })
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
            {
                out.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

const fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bel_terminated_osc7() {
        let mut parser = Osc7Parser::new();
        let update = parser.feed(b"\x1b]7;file://localhost/home/josalba/Arka%20SSH\x07$ ").unwrap();
        assert_eq!(update.host.as_deref(), Some("localhost"));
        assert_eq!(update.path, "/home/josalba/Arka SSH");
    }

    #[test]
    fn parses_st_terminated_osc7() {
        let mut parser = Osc7Parser::new();
        let update = parser.feed(b"\x1b]7;file://server/srv/app\x1b\\").unwrap();
        assert_eq!(update.host.as_deref(), Some("server"));
        assert_eq!(update.path, "/srv/app");
    }

    #[test]
    fn handles_sequences_split_across_chunks() {
        let mut parser = Osc7Parser::new();
        assert!(parser.feed(b"\x1b]7;file://host/home/jo").is_none());
        let update = parser.feed(b"se/repo\x07").unwrap();
        assert_eq!(update.path, "/home/jose/repo");
    }

    #[test]
    fn returns_the_last_update_in_a_chunk() {
        let mut parser = Osc7Parser::new();
        let update =
            parser.feed(b"\x1b]7;file://host/a\x07middle\x1b]7;file://host/b\x07").unwrap();
        assert_eq!(update.path, "/b");
    }

    #[test]
    fn ignores_other_escape_sequences() {
        let mut parser = Osc7Parser::new();
        assert!(parser.feed(b"\x1b]0;title\x07\x1b[32mgreen\x1b[0m").is_none());
        // The parser must still work after unrelated output.
        let update = parser.feed(b"\x1b]7;file://host/repo\x07").unwrap();
        assert_eq!(update.path, "/repo");
    }

    #[test]
    fn decodes_utf8_percent_escapes() {
        let mut parser = Osc7Parser::new();
        let update = parser.feed(b"\x1b]7;file://host/home/jos%C3%A9/proyecto\x07").unwrap();
        assert_eq!(update.path, "/home/josé/proyecto");
    }

    #[test]
    fn incomplete_payload_waits_without_growing_forever() {
        let mut parser = Osc7Parser::new();
        for _ in 0..10_000 {
            assert!(parser.feed(b"noise").is_none());
        }
        let update = parser.feed(b"\x1b]7;file://host/repo\x07").unwrap();
        assert_eq!(update.path, "/repo");
    }
}
