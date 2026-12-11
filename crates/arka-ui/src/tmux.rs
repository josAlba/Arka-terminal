//! tmux control mode (`tmux -CC`) support (ARK-217).
//!
//! This module is deliberately pure: it parses the control-protocol lines,
//! unescapes pane output and keeps a small window model. It never spawns a
//! process or touches the PTY; `app.rs` opens the local session and
//! `terminal.rs` feeds its bytes through [`TmuxControl`].
//!
//! Only the subset needed to list, switch, create and close windows is
//! understood. Command replies (`%begin`/`%end`/`%error`), `%window-pane-changed`
//! and the full layout grammar are ignored on purpose: an unknown or malformed
//! line never breaks the tab.

use std::collections::HashMap;

/// Command the shell wrapper runs. `-CC` enables control mode and `-A` attaches
/// to an existing session (or creates it) so several Arka tabs share it.
pub const CONTROL_COMMAND: &str = "exec tmux -CC new-session -A -s arka";

/// Control-mode command that creates a window.
pub const NEW_WINDOW_COMMAND: &str = "new-window\n";

/// Control-mode command that closes the active window.
pub const KILL_WINDOW_COMMAND: &str = "kill-window\n";

/// Shell script used as the local «shell» because `TerminalSpec::Local` cannot
/// carry arguments.
///
/// `exec` replaces the shell, so when `tmux` is missing the script exits with
/// status 127 and the tab can report it instead of leaving an idle shell.
#[must_use]
pub fn wrapper_script() -> String {
    format!("#!/bin/sh\n{CONTROL_COMMAND}\n")
}

/// Control-mode command that switches to `window`.
#[must_use]
pub fn select_window_command(window: u32) -> String {
    format!("select-window -t @{window}\n")
}

/// One event of the tmux control protocol that the UI understands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TmuxEvent {
    /// `%output %<pane> <escaped data>`: bytes produced by a pane.
    Output { pane: u32, data: Vec<u8> },
    /// `%window-add @<id>`.
    WindowAdd { window: u32 },
    /// `%window-close @<id>`.
    WindowClose { window: u32 },
    /// `%window-renamed @<id> <name>`.
    WindowRenamed { window: u32, name: String },
    /// `%layout-change @<id> <layout>`.
    LayoutChange { window: u32, layout: String },
    /// `%session-changed $<id> <name>`.
    SessionChanged { session_id: String, name: String },
    /// `%exit [reason]`.
    Exit { reason: Option<String> },
}

/// Parses one complete control-protocol line.
///
/// Unknown lines, replies inside `%begin`/`%end` blocks and malformed fields
/// return `None`; the caller keeps going. The line may carry a trailing `\r`.
#[must_use]
pub fn parse_line(line: &str) -> Option<TmuxEvent> {
    let line = line.trim_end_matches(['\r', '\n']);

    if let Some(rest) = line.strip_prefix("%output ") {
        let (pane, data) = rest.split_once(' ').unwrap_or((rest, ""));
        let pane = pane.strip_prefix('%')?.parse::<u32>().ok()?;
        return Some(TmuxEvent::Output { pane, data: unescape(data) });
    }

    if let Some(rest) = line.strip_prefix("%window-add ") {
        return Some(TmuxEvent::WindowAdd { window: parse_window(rest)? });
    }

    if let Some(rest) = line.strip_prefix("%window-close ") {
        return Some(TmuxEvent::WindowClose { window: parse_window(rest)? });
    }

    if let Some(rest) = line.strip_prefix("%window-renamed ") {
        let (window, name) = rest.split_once(' ')?;
        return Some(TmuxEvent::WindowRenamed {
            window: parse_window(window)?,
            name: name.to_owned(),
        });
    }

    if let Some(rest) = line.strip_prefix("%layout-change ") {
        let (window, layout) = rest.split_once(' ')?;
        return Some(TmuxEvent::LayoutChange {
            window: parse_window(window)?,
            layout: layout.trim().to_owned(),
        });
    }

    if let Some(rest) = line.strip_prefix("%session-changed ") {
        let (session_id, name) = rest.split_once(' ').unwrap_or((rest, ""));
        if !session_id.starts_with('$') {
            return None;
        }
        return Some(TmuxEvent::SessionChanged {
            session_id: session_id.to_owned(),
            name: name.to_owned(),
        });
    }

    if line == "%exit" {
        return Some(TmuxEvent::Exit { reason: None });
    }
    if let Some(reason) = line.strip_prefix("%exit ") {
        return Some(TmuxEvent::Exit { reason: Some(reason.trim().to_owned()) });
    }

    None
}

/// Parses `@<id>` (tmux window ids are decimal).
fn parse_window(token: &str) -> Option<u32> {
    token.strip_prefix('@')?.parse::<u32>().ok()
}

/// Decodes the escapes tmux applies to `%output` data.
///
/// The protocol sends control bytes as three octal digits (`\015`, `\033`) and
/// escapes the backslash itself. Some clients also emit `\n`; both forms are
/// accepted. Anything that is not a recognized escape is kept verbatim.
#[must_use]
pub fn unescape(data: &str) -> Vec<u8> {
    let bytes = data.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte != b'\\' || index + 1 >= bytes.len() {
            out.push(byte);
            index += 1;
            continue;
        }
        match bytes[index + 1] {
            b'n' => {
                out.push(b'\n');
                index += 2;
            }
            b'r' => {
                out.push(b'\r');
                index += 2;
            }
            b'\\' => {
                out.push(b'\\');
                index += 2;
            }
            _ => {
                let digits = bytes.get(index + 1..index + 4);
                match digits.and_then(octal_byte) {
                    Some(decoded) => {
                        out.push(decoded);
                        index += 4;
                    }
                    None => {
                        out.push(byte);
                        index += 1;
                    }
                }
            }
        }
    }
    out
}

/// Decodes exactly three octal digits into one byte.
fn octal_byte(digits: &[u8]) -> Option<u8> {
    if digits.len() != 3 {
        return None;
    }
    let mut value = 0u32;
    for digit in digits {
        if !(b'0'..=b'7').contains(digit) {
            return None;
        }
        value = value * 8 + u32::from(digit - b'0');
    }
    u8::try_from(value).ok()
}

/// Longest line kept while waiting for its terminating newline.
///
/// A control line larger than this is dropped instead of growing the buffer
/// forever; tmux pane output lines are far below the limit.
pub const MAX_PENDING_BYTES: usize = 1024 * 1024;

/// Incremental parser for a byte stream of control-protocol lines.
///
/// [`TmuxParser::feed`] returns only complete lines, so a `%output` split
/// across two PTY reads is emitted exactly once, when its newline arrives.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TmuxParser {
    buffer: Vec<u8>,
}

impl TmuxParser {
    #[cfg(test)]
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends `data` and parses every complete line it completes.
    pub fn feed(&mut self, data: &[u8]) -> Vec<TmuxEvent> {
        self.buffer.extend_from_slice(data);
        let mut events = Vec::new();
        while let Some(newline) = self.buffer.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.buffer.drain(..=newline).collect();
            let line = &line[..line.len().saturating_sub(1)];
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if let Some(event) = parse_line(&String::from_utf8_lossy(line)) {
                events.push(event);
            }
        }
        if self.buffer.len() > MAX_PENDING_BYTES {
            self.buffer.clear();
        }
        events
    }

    /// Bytes of the current, not yet terminated line.
    #[cfg(test)]
    #[must_use]
    pub fn pending(&self) -> &[u8] {
        &self.buffer
    }
}

/// One window of the tmux session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmuxWindow {
    pub id: u32,
    pub name: String,
    pub panes: Vec<u32>,
    pub layout: String,
}

/// Bytes produced by the active pane, ready to be fed to the vt100 grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmuxOutput {
    pub pane: u32,
    pub data: Vec<u8>,
}

/// Windows, panes and active selection of one control-mode session.
///
/// Pane membership comes from `%output`: tmux does not announce the owning
/// window for a pane here, so an unknown pane is attached to the active window
/// the first time it produces output. That is enough to paint the active pane
/// and route its output, and it degrades to "nothing shown" for the others.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TmuxModel {
    windows: Vec<TmuxWindow>,
    active: Option<u32>,
    pane_windows: HashMap<u32, u32>,
    session: Option<String>,
    exited: bool,
}

impl TmuxModel {
    #[cfg(test)]
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn windows(&self) -> &[TmuxWindow] {
        &self.windows
    }

    #[must_use]
    pub fn active_window(&self) -> Option<u32> {
        self.active
    }

    /// Name of the tmux session reported by `%session-changed`.
    #[cfg(test)]
    #[must_use]
    pub fn session(&self) -> Option<&str> {
        self.session.as_deref()
    }

    /// Whether the control client sent `%exit`.
    #[must_use]
    pub fn exited(&self) -> bool {
        self.exited
    }

    /// Makes `window` the active one. Returns `false` for an unknown window.
    pub fn select(&mut self, window: u32) -> bool {
        if self.windows.iter().any(|candidate| candidate.id == window) {
            self.active = Some(window);
            true
        } else {
            false
        }
    }

    /// Applies one event.
    ///
    /// Returns the pane output only when it belongs to the active window; the
    /// rest is remembered or ignored. Non-output events always return `None`.
    pub fn apply(&mut self, event: TmuxEvent) -> Option<TmuxOutput> {
        match event {
            TmuxEvent::Output { pane, data } => {
                let window = match self.pane_windows.get(&pane).copied() {
                    Some(window) => Some(window),
                    None => self.active,
                }?;
                self.pane_windows.entry(pane).or_insert(window);
                if let Some(entry) = self.windows.iter_mut().find(|entry| entry.id == window) {
                    if !entry.panes.contains(&pane) {
                        entry.panes.push(pane);
                    }
                }
                (self.active == Some(window)).then_some(TmuxOutput { pane, data })
            }
            TmuxEvent::WindowAdd { window } => {
                if !self.windows.iter().any(|entry| entry.id == window) {
                    self.windows.push(TmuxWindow {
                        id: window,
                        name: format!("ventana {window}"),
                        panes: Vec::new(),
                        layout: String::new(),
                    });
                }
                if self.active.is_none() {
                    self.active = Some(window);
                }
                None
            }
            TmuxEvent::WindowClose { window } => {
                self.windows.retain(|entry| entry.id != window);
                self.pane_windows.retain(|_, owner| *owner != window);
                if self.active == Some(window) {
                    self.active = self.windows.first().map(|entry| entry.id);
                }
                None
            }
            TmuxEvent::WindowRenamed { window, name } => {
                if let Some(entry) = self.windows.iter_mut().find(|entry| entry.id == window) {
                    entry.name = name;
                }
                None
            }
            TmuxEvent::LayoutChange { window, layout } => {
                if let Some(entry) = self.windows.iter_mut().find(|entry| entry.id == window) {
                    entry.layout = layout;
                }
                None
            }
            TmuxEvent::SessionChanged { name, .. } => {
                self.session = Some(name);
                None
            }
            TmuxEvent::Exit { .. } => {
                self.exited = true;
                None
            }
        }
    }
}

/// Parser plus model of a control-mode tab.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TmuxControl {
    parser: TmuxParser,
    model: TmuxModel,
}

impl TmuxControl {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds PTY bytes and returns the output of the active pane.
    pub fn feed(&mut self, data: &[u8]) -> Vec<TmuxOutput> {
        self.parser.feed(data).into_iter().filter_map(|event| self.model.apply(event)).collect()
    }

    #[must_use]
    pub fn model(&self) -> &TmuxModel {
        &self.model
    }

    pub fn model_mut(&mut self) -> &mut TmuxModel {
        &mut self.model
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pane_output_and_unescapes_octal_and_newline() {
        let event = parse_line(r"%output %3 echo\040hola\012linea\033[31m");
        assert_eq!(
            event,
            Some(TmuxEvent::Output { pane: 3, data: b"echo hola\nlinea\x1b[31m".to_vec() })
        );
    }

    #[test]
    fn output_supports_empty_payloads_and_escaped_backslashes() {
        assert_eq!(
            parse_line("%output %0 "),
            Some(TmuxEvent::Output { pane: 0, data: Vec::new() })
        );
        assert_eq!(
            parse_line(r"%output %1 C:\\Users\\arka"),
            Some(TmuxEvent::Output { pane: 1, data: b"C:\\Users\\arka".to_vec() })
        );
    }

    #[test]
    fn parses_window_lifecycle_events() {
        assert_eq!(parse_line("%window-add @7"), Some(TmuxEvent::WindowAdd { window: 7 }));
        assert_eq!(parse_line("%window-close @7"), Some(TmuxEvent::WindowClose { window: 7 }));
        assert_eq!(
            parse_line("%window-renamed @7 editor"),
            Some(TmuxEvent::WindowRenamed { window: 7, name: "editor".to_owned() })
        );
    }

    #[test]
    fn parses_layout_session_and_exit_events() {
        assert_eq!(
            parse_line("%layout-change @1 bb62,80x24,0,0,0"),
            Some(TmuxEvent::LayoutChange { window: 1, layout: "bb62,80x24,0,0,0".to_owned() })
        );
        assert_eq!(
            parse_line("%session-changed $0 arka"),
            Some(TmuxEvent::SessionChanged {
                session_id: "$0".to_owned(),
                name: "arka".to_owned()
            })
        );
        assert_eq!(parse_line("%exit"), Some(TmuxEvent::Exit { reason: None }));
        assert_eq!(
            parse_line("%exit detached"),
            Some(TmuxEvent::Exit { reason: Some("detached".to_owned()) })
        );
    }

    #[test]
    fn malformed_and_unknown_lines_are_ignored() {
        for line in [
            "",
            "basura",
            "%begin 1 2 3",
            "%end 1 2 3",
            "%error 1 2 3",
            "%output sin-pane datos",
            "%output %x datos",
            "%window-add nope",
            "%window-close 1",
            "%window-renamed @1",
            "%layout-change @1",
            "%session-changed 0 arka",
        ] {
            assert_eq!(parse_line(line), None, "«{line}» debe ignorarse");
        }
    }

    #[test]
    fn parser_keeps_a_partial_line_until_the_next_feed() {
        let mut parser = TmuxParser::new();
        assert_eq!(
            parser.feed(b"%window-add @0\n%window-ren"),
            vec![TmuxEvent::WindowAdd { window: 0 }]
        );
        assert_eq!(parser.pending(), b"%window-ren");
        assert_eq!(
            parser.feed(b"amed @0 build\n"),
            vec![TmuxEvent::WindowRenamed { window: 0, name: "build".to_owned() }]
        );
        assert!(parser.pending().is_empty());
    }

    #[test]
    fn parser_reassembles_output_split_across_feeds() {
        let mut parser = TmuxParser::new();
        assert!(parser.feed(b"%output %2 ho").is_empty());
        assert_eq!(
            parser.feed(b"la\\012mundo\n"),
            vec![TmuxEvent::Output { pane: 2, data: b"hola\nmundo".to_vec() }]
        );
    }

    #[test]
    fn parser_accepts_crlf_lines() {
        let mut parser = TmuxParser::new();
        assert_eq!(
            parser.feed(b"%window-add @0\r\n%window-close @0\r\n"),
            vec![TmuxEvent::WindowAdd { window: 0 }, TmuxEvent::WindowClose { window: 0 }]
        );
    }

    #[test]
    fn model_adds_renames_closes_and_switches_windows() {
        let mut model = TmuxModel::new();
        model.apply(TmuxEvent::WindowAdd { window: 0 });
        model.apply(TmuxEvent::WindowAdd { window: 1 });
        assert_eq!(model.active_window(), Some(0));
        assert_eq!(model.windows().len(), 2);

        model.apply(TmuxEvent::WindowRenamed { window: 1, name: "logs".to_owned() });
        assert_eq!(model.windows()[1].name, "logs");

        assert!(model.select(1));
        assert_eq!(model.active_window(), Some(1));
        assert!(!model.select(9), "una ventana desconocida no cambia la activa");

        model.apply(TmuxEvent::WindowClose { window: 1 });
        assert_eq!(model.windows().len(), 1);
        assert_eq!(model.active_window(), Some(0), "la activa pasa a la primera que queda");
    }

    #[test]
    fn model_routes_only_the_active_panes_output() {
        let mut model = TmuxModel::new();
        model.apply(TmuxEvent::WindowAdd { window: 0 });
        model.apply(TmuxEvent::WindowAdd { window: 1 });

        assert_eq!(
            model.apply(TmuxEvent::Output { pane: 0, data: b"uno".to_vec() }),
            Some(TmuxOutput { pane: 0, data: b"uno".to_vec() })
        );
        model.select(1);
        assert_eq!(
            model.apply(TmuxEvent::Output { pane: 0, data: b"viejo".to_vec() }),
            None,
            "el panel de la ventana inactiva no se pinta"
        );
        assert_eq!(
            model.apply(TmuxEvent::Output { pane: 1, data: b"dos".to_vec() }),
            Some(TmuxOutput { pane: 1, data: b"dos".to_vec() })
        );
        assert_eq!(model.windows()[1].panes, vec![1]);
    }

    #[test]
    fn closing_a_window_drops_its_known_panes() {
        let mut model = TmuxModel::new();
        model.apply(TmuxEvent::WindowAdd { window: 0 });
        model.apply(TmuxEvent::Output { pane: 4, data: Vec::new() });
        model.apply(TmuxEvent::WindowClose { window: 0 });
        model.apply(TmuxEvent::WindowAdd { window: 2 });
        assert_eq!(
            model.apply(TmuxEvent::Output { pane: 4, data: b"nuevo".to_vec() }),
            Some(TmuxOutput { pane: 4, data: b"nuevo".to_vec() }),
            "un panel reciclado vuelve a asociarse a la ventana activa"
        );
    }

    #[test]
    fn control_feeds_lines_and_returns_only_active_output() {
        let mut control = TmuxControl::new();
        assert_eq!(
            control.feed(b"%window-add @0\n%window-renamed @0 build\n%output %0 hola\n"),
            vec![TmuxOutput { pane: 0, data: b"hola".to_vec() }]
        );
        assert_eq!(
            control.feed(b"%output %0 mundo\n"),
            vec![TmuxOutput { pane: 0, data: b"mundo".to_vec() }]
        );
        assert_eq!(control.model().windows()[0].name, "build");
    }

    #[test]
    fn control_remembers_session_and_exit() {
        let mut control = TmuxControl::new();
        control.feed(b"%session-changed $0 arka\n%exit detached\n");
        assert_eq!(control.model().session(), Some("arka"));
        assert!(control.model().exited());
    }

    #[test]
    fn wrapper_script_execs_tmux_control_mode() {
        let script = wrapper_script();
        assert!(script.starts_with("#!/bin/sh\n"));
        assert!(script.contains("exec tmux -CC new-session -A -s arka"));
        assert_eq!(select_window_command(3), "select-window -t @3\n");
    }
}
