//! Heuristic filter that hides the shell's own command echo from the chat.
//!
//! The real terminal parser keeps receiving every byte; this module only
//! decides which sanitized text reaches a `Terminal` chat message.

/// Removes the prompt/echo duplication the PTY sends back in chat mode.
///
/// The filter is deliberately conservative: when a line is not clearly a
/// prompt or the exact echo of the submitted command, it is kept.
#[derive(Debug, Default)]
pub struct ChatFilter {
    /// Sanitized text that has not reached a newline yet.
    pending: String,
    /// A complete prompt-only line that may still be the last line. It is
    /// released if more output proves it was not the final prompt.
    held: Option<String>,
    /// Command whose prompt+echo line should be dropped when it arrives.
    pending_echo: Option<String>,
}

impl ChatFilter {
    #[must_use]
    pub const fn new() -> Self {
        Self { pending: String::new(), held: None, pending_echo: None }
    }

    /// Records the command that was just sent so its prompt echo is dropped.
    pub fn on_submit(&mut self, command: &str) {
        self.pending_echo = if command.trim().is_empty() { None } else { Some(command.to_owned()) };
    }

    /// Consumes sanitized terminal text and returns the lines to show.
    ///
    /// Incomplete lines stay buffered until the next call, so a prompt and its
    /// echoed command can be evaluated together even when they arrive in
    /// different PTY chunks.
    pub fn push(&mut self, text: &str) -> String {
        if text.is_empty() {
            return String::new();
        }
        self.pending.push_str(text);
        let mut out = String::new();
        while let Some(index) = self.pending.find('\n') {
            let mut line = self.pending[..index].to_owned();
            self.pending.drain(..=index);
            trim_carriage_return(&mut line);
            self.push_line(&mut out, &line);
        }
        out
    }

    /// Flushes the last partial line when the session closes.
    ///
    /// A trailing prompt-only line is discarded; any other partial output is
    /// returned so a session that closes mid-line does not lose text.
    pub fn finish(&mut self) -> String {
        let mut out = String::new();
        if let Some(held) = self.held.take() {
            if !self.pending.is_empty() {
                out.push_str(&held);
                out.push('\n');
            }
        }
        let mut line = std::mem::take(&mut self.pending);
        trim_carriage_return(&mut line);
        if !line.is_empty() && !self.is_prompt_echo(&line) && !is_prompt_only(&line) {
            out.push_str(&line);
        }
        self.pending_echo = None;
        out
    }

    fn push_line(&mut self, out: &mut String, line: &str) {
        if let Some(held) = self.held.take() {
            out.push_str(&held);
            out.push('\n');
        }
        if self.is_prompt_echo(line) {
            return;
        }
        if is_prompt_only(line) {
            self.held = Some(line.to_owned());
            return;
        }
        out.push_str(line);
        out.push('\n');
    }

    fn is_prompt_echo(&mut self, line: &str) -> bool {
        let Some(command) = self.pending_echo.as_deref() else {
            return false;
        };
        if is_prompt_echo(line, command) {
            self.pending_echo = None;
            true
        } else {
            false
        }
    }
}

fn trim_carriage_return(line: &mut String) {
    if line.ends_with('\r') {
        line.pop();
    }
}

/// Whether `line` is a shell prompt followed by exactly `command`.
fn is_prompt_echo(line: &str, command: &str) -> bool {
    if command.is_empty() {
        return false;
    }
    let Some(before) = line.strip_suffix(command) else {
        return false;
    };
    // Require at least one space between the marker and the command; otherwise
    // output such as `$PATH=…` would look like a prompt for `PATH=…`.
    if !before.ends_with(' ') {
        return false;
    }
    let before = before.trim_end_matches([' ', '\t']);
    let Some(marker) = before.chars().next_back() else {
        return false;
    };
    if !is_prompt_marker(marker) {
        return false;
    }
    let prefix = &before[..before.len() - marker.len_utf8()];
    looks_like_prompt(prefix, marker)
}

/// Whether `line` is only a shell prompt, with no command after it.
fn is_prompt_only(line: &str) -> bool {
    let trimmed = line.trim_end_matches([' ', '\t']);
    if trimmed.is_empty() {
        return false;
    }
    let Some(marker) = trimmed.chars().next_back() else {
        return false;
    };
    if !is_prompt_marker(marker) {
        return false;
    }
    let prefix = &trimmed[..trimmed.len() - marker.len_utf8()];
    looks_like_prompt(prefix, marker)
}

fn is_prompt_marker(marker: char) -> bool {
    matches!(marker, '$' | '#' | '%' | '>' | '❯')
}

/// Conservative test for the text that precedes a prompt marker.
///
/// Recognizes `user@host`, bracketed bash prompts, `(venv)`, `host:~`,
/// `host ~`/`~/dir` and bare hostnames before `$`/`#`. Anything else is kept.
fn looks_like_prompt(prefix: &str, marker: char) -> bool {
    let trimmed = prefix.trim_end_matches([' ', '\t']);
    if trimmed.is_empty() {
        return true;
    }
    // `user@host:~`, `user@host ~`, `user@host:~$` (after stripping `$`).
    if trimmed.contains('@') {
        return true;
    }
    // `[user@host dir]`, `[root@host ~]`.
    if trimmed.starts_with('[') && trimmed.ends_with(']') {
        return true;
    }
    // `(venv)`, `(base)`.
    if trimmed.starts_with('(') && trimmed.ends_with(')') {
        return true;
    }
    // `host:~`, `host:/home/user`, `host:~/.ssh`.
    if !trimmed.chars().any(char::is_whitespace) {
        if let Some((_, path)) = trimmed.rsplit_once(':') {
            if path.starts_with('~') || path.starts_with('/') || path.starts_with('.') {
                return true;
            }
        }
    }
    // `host ~`, `~/project/`.
    if trimmed.ends_with('~') || trimmed.ends_with('/') {
        return true;
    }
    // `host$`, `bash-5.1#`. Requiring no space before the marker avoids
    // dropping output such as `total $`.
    matches!(marker, '$' | '#') && trimmed.len() == prefix.len() && is_hostname_like(trimmed)
}

fn is_hostname_like(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 64
        && !text.chars().all(|c| c.is_ascii_digit())
        && text.chars().all(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filter() -> ChatFilter {
        ChatFilter::new()
    }

    #[test]
    fn drops_bash_prompt_echo_after_submit() {
        let mut filter = filter();
        filter.on_submit("ls -la");
        assert_eq!(filter.push("user@host:~$ ls -la\n"), "");
    }

    #[test]
    fn drops_zsh_prompt_echo() {
        let mut filter = filter();
        filter.on_submit("git status");
        assert_eq!(filter.push("user@host ~ % git status\n"), "");
    }

    #[test]
    fn drops_minimal_zsh_prompt_echo() {
        let mut filter = filter();
        filter.on_submit("git status");
        assert_eq!(filter.push("% git status\n"), "");
    }

    #[test]
    fn drops_fish_prompt_echo() {
        let mut filter = filter();
        filter.on_submit("cargo test");
        assert_eq!(filter.push("❯ cargo test\n"), "");
    }

    #[test]
    fn drops_echo_that_was_split_from_the_prompt() {
        let mut filter = filter();
        assert_eq!(filter.push("user@host:~$ "), "");
        filter.on_submit("pwd");
        assert_eq!(filter.push("pwd\n"), "");
    }

    #[test]
    fn drops_prompt_only_line_on_finish() {
        let mut filter = filter();
        assert_eq!(filter.push("hola\nuser@host:~$ "), "hola\n");
        assert_eq!(filter.finish(), "");
    }

    #[test]
    fn drops_complete_prompt_only_line_at_the_end() {
        let mut filter = filter();
        assert_eq!(filter.push("user@host:~$ \n"), "");
        assert_eq!(filter.finish(), "");
    }

    #[test]
    fn keeps_prompt_like_line_when_output_follows() {
        let mut filter = filter();
        assert_eq!(filter.push("user@host:~$ \n"), "");
        assert_eq!(filter.push("resultado\n"), "user@host:~$ \nresultado\n");
    }

    #[test]
    fn keeps_output_that_contains_the_command_text() {
        let mut filter = filter();
        filter.on_submit("ls");
        assert_eq!(filter.push("total ls\n"), "total ls\n");
    }

    #[test]
    fn only_drops_the_exact_echo_not_a_longer_command() {
        let mut filter = filter();
        filter.on_submit("ls");
        assert_eq!(filter.push("user@host:~$ ls -la\n"), "user@host:~$ ls -la\n");
        assert_eq!(filter.push("user@host:~$ ls\n"), "");
    }

    #[test]
    fn drops_the_echo_only_once() {
        let mut filter = filter();
        filter.on_submit("pwd");
        assert_eq!(filter.push("user@host:~$ pwd\n"), "");
        assert_eq!(filter.push("user@host:~$ pwd\n"), "user@host:~$ pwd\n");
    }

    #[test]
    fn keeps_dollar_variable_output() {
        let mut filter = filter();
        assert_eq!(filter.push("$PATH=/usr/bin\n"), "$PATH=/usr/bin\n");
    }

    #[test]
    fn keeps_percent_output() {
        let mut filter = filter();
        assert_eq!(filter.push("100%\n"), "100%\n");
        assert_eq!(filter.finish(), "");
    }

    #[test]
    fn keeps_output_ending_in_angle_bracket() {
        let mut filter = filter();
        assert_eq!(filter.push("diff >"), "");
        assert_eq!(filter.finish(), "diff >");
    }

    #[test]
    fn keeps_multiline_output() {
        let mut filter = filter();
        assert_eq!(filter.push("uno\ndos\ntres\n"), "uno\ndos\ntres\n");
    }

    #[test]
    fn rejoins_a_line_split_across_chunks() {
        let mut filter = filter();
        assert_eq!(filter.push("uno do"), "");
        assert_eq!(filter.push("s\n"), "uno dos\n");
    }

    #[test]
    fn keeps_empty_and_whitespace_lines() {
        let mut filter = filter();
        assert_eq!(filter.push("\n"), "\n");
        assert_eq!(filter.push("   \n"), "   \n");
    }

    #[test]
    fn ignores_empty_input() {
        let mut filter = filter();
        assert_eq!(filter.push(""), "");
    }

    #[test]
    fn keeps_a_partial_output_line_on_finish() {
        let mut filter = filter();
        assert_eq!(filter.push("sin salto"), "");
        assert_eq!(filter.finish(), "sin salto");
    }
}
