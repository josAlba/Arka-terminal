//! Minimal OSC 133 (shell integration / semantic prompt) parser.
//!
//! Shells configured with OSC 133 emit markers around every command:
//!
//! * `ESC ] 133 ; A ST` — prompt starts
//! * `ESC ] 133 ; B ST` — command input starts
//! * `ESC ] 133 ; C [ ; exit=N ] ST` — command output starts / ends
//! * `ESC ] 133 ; D ST` — prompt ends
//!
//! This parser only *consumes* those markers; injecting them into the user's
//! shell is still pending (ARK-604). It is streaming and tolerates sequences
//! split across reads, unrelated OSC/CSI output and oversized garbage.

/// A semantic-prompt marker reported by the shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Osc133Event {
    /// `A`: the shell is about to draw the prompt.
    PromptStart,
    /// `B`: the user command starts.
    CommandStart,
    /// `C`: the command ended; `exit=N` is optional in the marker.
    CommandEnd { exit_code: Option<i32> },
    /// `D`: the prompt ended and the shell is ready.
    PromptEnd,
}

const PREFIX: &[u8] = b"\x1b]133;";
const MAX_BUFFER: usize = 8 * 1024;

/// Incremental OSC 133 parser: feed terminal text, get semantic events.
#[derive(Debug, Default)]
pub struct Osc133Parser {
    buffer: Vec<u8>,
}

impl Osc133Parser {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds a chunk of terminal output and returns every complete marker in
    /// it. Partial sequences stay buffered for the next call; unrelated output
    /// is discarded so the parser never grows without bound.
    pub fn feed(&mut self, chunk: &str) -> Vec<Osc133Event> {
        self.buffer.extend_from_slice(chunk.as_bytes());
        if self.buffer.len() > MAX_BUFFER {
            let keep = self.buffer.len().saturating_sub(MAX_BUFFER);
            self.buffer.drain(..keep);
        }

        let mut events = Vec::new();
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
            let Some((end, terminator_len)) = find_terminator(&self.buffer, payload_start) else {
                // Incomplete payload: drop preceding noise and wait.
                if start > 0 {
                    self.buffer.drain(..start);
                }
                break;
            };

            let payload = String::from_utf8_lossy(&self.buffer[payload_start..end]);
            if let Some(event) = parse_payload(&payload) {
                events.push(event);
            }
            self.buffer.drain(..end + terminator_len);
        }

        events
    }
}

fn parse_payload(payload: &str) -> Option<Osc133Event> {
    let payload = payload.trim_end_matches('\r');
    let mut parts = payload.split(';');
    let kind = parts.next()?;
    match kind {
        "A" => Some(Osc133Event::PromptStart),
        "B" => Some(Osc133Event::CommandStart),
        "C" => Some(Osc133Event::CommandEnd { exit_code: parse_exit_code(parts) }),
        "D" => Some(Osc133Event::PromptEnd),
        _ => None,
    }
}

fn parse_exit_code<'a>(params: impl Iterator<Item = &'a str>) -> Option<i32> {
    for param in params {
        if let Some(value) = param.strip_prefix("exit=") {
            return value.trim().parse().ok();
        }
    }
    None
}

fn find_terminator(buffer: &[u8], start: usize) -> Option<(usize, usize)> {
    let mut index = start;
    while index < buffer.len() {
        match buffer[index] {
            0x07 => return Some((index, 1)),
            0x1b if buffer.get(index + 1) == Some(&b'\\') => return Some((index, 2)),
            _ => index += 1,
        }
    }
    None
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
    fn parses_a_full_sequence() {
        let mut parser = Osc133Parser::new();
        let events = parser
            .feed("\x1b]133;A\x07$ \x1b]133;B\x07ls\r\nout\r\n\x1b]133;C;exit=0\x07\x1b]133;D\x07");
        assert_eq!(
            events,
            vec![
                Osc133Event::PromptStart,
                Osc133Event::CommandStart,
                Osc133Event::CommandEnd { exit_code: Some(0) },
                Osc133Event::PromptEnd,
            ]
        );
    }

    #[test]
    fn handles_sequences_split_across_chunks() {
        let mut parser = Osc133Parser::new();
        assert!(parser.feed("\x1b]1").is_empty());
        assert!(parser.feed("33;A").is_empty());
        assert_eq!(parser.feed("\x07$ "), vec![Osc133Event::PromptStart]);

        assert!(parser.feed("\x1b]133;B\x1b").is_empty());
        assert_eq!(parser.feed("\\"), vec![Osc133Event::CommandStart]);
    }

    #[test]
    fn accepts_bel_and_st_terminators() {
        let mut parser = Osc133Parser::new();
        assert_eq!(parser.feed("\x1b]133;A\x07"), vec![Osc133Event::PromptStart]);
        assert_eq!(parser.feed("\x1b]133;B\x1b\\"), vec![Osc133Event::CommandStart]);
    }

    #[test]
    fn missing_exit_code_is_none() {
        let mut parser = Osc133Parser::new();
        assert_eq!(
            parser.feed("\x1b]133;C\x07"),
            vec![Osc133Event::CommandEnd { exit_code: None }]
        );
    }

    #[test]
    fn reads_a_non_zero_exit_code() {
        let mut parser = Osc133Parser::new();
        assert_eq!(
            parser.feed("\x1b]133;C;exit=1\x07"),
            vec![Osc133Event::CommandEnd { exit_code: Some(1) }]
        );
    }

    #[test]
    fn ignores_malformed_and_unrelated_sequences() {
        let mut parser = Osc133Parser::new();
        assert!(parser.feed("\x1b]0;title\x07\x1b[32mgreen\x1b[0m").is_empty());
        assert!(parser.feed("\x1b]133;Z\x07").is_empty());
        // The parser must still work after unrelated output.
        assert_eq!(parser.feed("\x1b]133;A\x07"), vec![Osc133Event::PromptStart]);
    }

    #[test]
    fn oversized_unterminated_payload_does_not_block_forever() {
        let mut parser = Osc133Parser::new();
        parser.feed("\x1b]133;A");
        for _ in 0..2_000 {
            assert!(parser.feed(&"x".repeat(8)).is_empty());
        }
        assert_eq!(parser.feed("\x1b]133;B\x07"), vec![Osc133Event::CommandStart]);
    }
}
