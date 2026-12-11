use std::{
    collections::{HashMap, HashSet},
    hash::{Hash, Hasher},
    io::Cursor,
    num::NonZeroU16,
    ops::Range,
    sync::{
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
    time::{Duration, Instant},
};

use arka_application::{
    Application, CollectMetrics, KnownHostKeyView, Osc133Event, Osc133Parser, Osc7Parser,
    ProfileView, ResizeSession, TerminalEvent, WriteToSession,
};
use arka_domain::{HostId, ServerMetrics, SessionId, TopProcess};
use arka_infrastructure::metrics::{classify_probe_error, ProbeErrorClass};
use egui::{
    Align, Align2, Color32, CornerRadius, Event, EventFilter, FontId, ImeEvent, Key, Layout,
    Modifiers, Pos2, Rect, RichText, Sense, Shape, Stroke, Ui, Vec2,
};
use vt100::{Color as VtColor, Parser};

use crate::i18n::t;
use crate::{
    ansi,
    chat_filter::ChatFilter,
    theme,
    tmux::{self, TmuxControl},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabStatus {
    Connecting,
    Connected,
    Reconnecting,
    Closed,
    Failed,
}

impl TabStatus {
    /// Whether the session may still produce output or recover on its own.
    ///
    /// `Reconnecting` counts as active on purpose: the tab stays open, so
    /// metrics polling keeps running and the panel is current as soon as the
    /// transport is back.
    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Connecting | Self::Connected | Self::Reconnecting)
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Connecting => "conectando",
            Self::Connected => "conectada",
            Self::Reconnecting => "reconectando",
            Self::Closed => "cerrada",
            Self::Failed => "error",
        }
    }

    #[must_use]
    pub fn color(self) -> Color32 {
        match self {
            Self::Connecting => theme::amber(),
            Self::Connected => theme::green(),
            Self::Reconnecting => theme::amber(),
            Self::Closed => theme::muted(),
            Self::Failed => theme::red(),
        }
    }
}

/// Status transition caused by a lifecycle event, plus the system message to
/// append to the chat.
///
/// Pure on purpose: the tab rendering only has to apply the result. `Data`
/// events are not lifecycle transitions and yield `None`.
#[must_use]
pub fn apply_lifecycle(status: TabStatus, event: &TerminalEvent) -> Option<(TabStatus, String)> {
    match event {
        TerminalEvent::Connected => match status {
            TabStatus::Connecting => Some((TabStatus::Connected, "Sesión conectada.".to_owned())),
            // A replayed shell announces `Connected` again after a reconnect.
            TabStatus::Reconnecting => Some((TabStatus::Connected, "Reconectado.".to_owned())),
            // Duplicate `Connected`: keep the tab quiet.
            TabStatus::Connected | TabStatus::Closed | TabStatus::Failed => None,
        },
        TerminalEvent::Reconnecting { attempt, .. } => {
            if status.is_active() {
                Some((TabStatus::Reconnecting, format!("Reconectando (intento {attempt})…")))
            } else {
                // A closed or failed tab must not be resurrected by a stale
                // transport event.
                None
            }
        }
        TerminalEvent::Error(message) => Some((TabStatus::Failed, format!("Error: {message}"))),
        TerminalEvent::Disconnected { reason } => match status {
            // A fatal error is more informative than the generic close that the
            // backend sends right after it.
            TabStatus::Failed => None,
            _ => Some((
                TabStatus::Closed,
                reason.clone().unwrap_or_else(|| "La sesión se ha cerrado.".to_owned()),
            )),
        },
        TerminalEvent::Data(_) => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatRole {
    You,
    Terminal,
    System,
}

/// A block of chat output longer than this many lines starts collapsed.
pub const COLLAPSE_MAX_LINES: usize = 20;

/// A block of chat output longer than this many characters starts collapsed.
pub const COLLAPSE_MAX_CHARS: usize = 4_000;

/// Upper bound of scrollback matches kept for navigation.
///
/// The transcript is capped at 120 000 bytes, so a short query such as `a`
/// could otherwise yield tens of thousands of ranges and make navigation and
/// painting pathological. Scanning stops at this many matches; the search bar
/// reports the truncation with a `(límite)` suffix.
pub const MAX_SEARCH_MATCHES: usize = 500;

/// Number of chat messages laid out per page by the windowed renderer.
///
/// A huge transcript is never laid out in full: only the newest page is drawn
/// and older pages are revealed on demand with «Cargar anteriores». Search
/// still scans every message, so a match in hidden history expands the window
/// automatically.
pub const CHAT_WINDOW_MESSAGES: usize = 200;

/// Byte budget of the chat transcript.
///
/// It counts UTF-8 bytes (not chars) because it bounds the memory the transcript
/// keeps, and it must stay in sync with `benches/load.rs`.
pub const CHAT_MAX_CHARS: usize = 120_000;

/// Greatest number of messages evicted by one `trim_chat` pass.
///
/// Eviction is batched so a large overflow costs one `drain(..n)` instead of a
/// `Vec::remove(0)` per message, which would be quadratic.
pub const CHAT_TRIM_BATCH: usize = 64;

/// Default number of scrollback lines of a session parser.
pub const SCROLLBACK_DEFAULT: usize = 2_000;

/// Smallest accepted scrollback capacity.
pub const SCROLLBACK_MIN: usize = 100;

/// Largest accepted scrollback capacity.
pub const SCROLLBACK_MAX: usize = 100_000;

/// Values offered by the toolbar selector. Kept in memory per tab only.
pub const SCROLLBACK_OPTIONS: [usize; 4] = [1_000, 5_000, 10_000, 50_000];

/// How long the terminal size must stay stable before the PTY resize is sent.
///
/// Dragging a window or a split delivers a new size every frame; forwarding
/// each one floods `window_change` and may reflow the remote screen dozens of
/// times. The final size is sent once the value has not changed for this long,
/// or immediately when the pointer is released.
pub const RESIZE_DEBOUNCE: Duration = Duration::from_millis(80);

/// One occurrence of the search query inside a chat message.
///
/// `start` and `end` are char offsets (not bytes), so the range can be applied
/// to text with multibyte characters without splitting a glyph. The range is
/// half-open: `start..end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchMatch {
    pub message: usize,
    pub start: usize,
    pub end: usize,
}

/// Inputs that decide the result of scanning the transcript for a query.
///
/// The renderer used to rescan every message on each frame. Keeping this key
/// next to the last result makes the steady-state frame one cheap comparison.
/// `chat_revision` is bumped on every append, eviction or clear; the size
/// fields are a safety net for direct mutations. The query is compared exactly
/// (not hashed) so a hash collision can never reuse stale matches.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ChatScanKey {
    chat_revision: u64,
    chat_len: usize,
    chat_bytes: usize,
    query: String,
    case_sensitive: bool,
}

impl ChatScanKey {
    fn new(
        chat_revision: u64,
        chat_len: usize,
        chat_bytes: usize,
        query: &str,
        case_sensitive: bool,
    ) -> Self {
        Self { chat_revision, chat_len, chat_bytes, query: query.to_owned(), case_sensitive }
    }
}

/// Per-message match counts for the visible window, reused between frames.
///
/// Keyed by the transcript scan and the number of expanded history pages, so a
/// new message, an eviction, a query change or «Cargar anteriores» recomputes
/// it. Stepping through matches does not change the key: the counts are the
/// same, only the active highlight moves.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WindowCache {
    scan: ChatScanKey,
    expanded_pages: usize,
    /// Number of matches per message in the visible range, in order.
    counts: Vec<usize>,
}

/// Counts the matches that fall inside `range` for each visible message.
///
/// Matches outside the window are ignored; `visible_len` must be the length of
/// `range`. Pure so the cache can be tested without an egui context.
#[must_use]
fn window_match_counts(
    matches: &[SearchMatch],
    range: &Range<usize>,
    visible_len: usize,
) -> Vec<usize> {
    let mut counts = vec![0usize; visible_len];
    for found in matches {
        let Some(offset) = found.message.checked_sub(range.start) else {
            continue;
        };
        if let Some(slot) = counts.get_mut(offset) {
            *slot += 1;
        }
    }
    counts
}

/// Slice of the chat that the windowed renderer must lay out.
///
/// `window` is the newest page size and `expanded_pages` counts the extra pages
/// the user asked for with «Cargar anteriores». The result is always the tail
/// `start..total`: the newest messages stay visible while old history is
/// revealed incrementally. `window` is clamped to at least one so a bad
/// configuration cannot make the range empty forever.
#[must_use]
pub fn visible_range(total: usize, window: usize, expanded_pages: usize) -> Range<usize> {
    let window = window.max(1);
    let visible = window.saturating_mul(expanded_pages.saturating_add(1));
    let start = total.saturating_sub(visible);
    start..total
}

/// Compact label for a scrollback capacity: `2k` for 2 000, or the raw number
/// below one thousand.
#[must_use]
pub fn scrollback_label(lines: usize) -> String {
    if lines >= 1_000 {
        format!("{}k", lines / 1_000)
    } else {
        lines.to_string()
    }
}

/// Size to forward to the PTY once it has been stable long enough.
///
/// Returns the pending size only when `now` is at least [`RESIZE_DEBOUNCE`]
/// past the last observed change. Missing state (no pending size or no
/// timestamp) yields `None`; a caller that must send on release flushes the
/// pending value directly instead of waiting for this timeout.
#[must_use]
pub fn debounced_size(
    now: Instant,
    pending: Option<(u16, u16)>,
    last_change: Option<Instant>,
) -> Option<(u16, u16)> {
    let pending = pending?;
    let last_change = last_change?;
    (now.saturating_duration_since(last_change) >= RESIZE_DEBOUNCE).then_some(pending)
}

/// Maximum number of image-placeholder chips inserted per chat block.
///
/// A binary stream can contain thousands of image sequences; capping them keeps
/// the transcript readable and the render cost bounded.
pub const MAX_IMAGE_PLACEHOLDERS_PER_BLOCK: usize = 20;

/// Prefix shared by every image placeholder, used to count them per block.
const IMAGE_PLACEHOLDER_PREFIX: &str = "[imagen ";

/// Inline image protocol detected in one PTY chunk.
///
/// Detection is all this module does: the image bytes are never decoded, so the
/// chat shows a placeholder and the raw grid silently drops the sequence. That
/// is the documented degradation until a decoder lands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageProtocol {
    /// Kitty graphics protocol (`APC G`).
    Kitty,
    /// iTerm2 inline images (`OSC 1337;File=`).
    Iterm2,
    /// Sixel graphics (`DCS … q`).
    Sixel,
}

impl ImageProtocol {
    /// Stable label used in UI text.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Kitty => "kitty",
            Self::Iterm2 => "iTerm2",
            Self::Sixel => "sixel",
        }
    }

    /// Compact placeholder inserted into the chat transcript.
    #[must_use]
    pub fn placeholder(self) -> String {
        format!("{IMAGE_PLACEHOLDER_PREFIX}{}]", self.label())
    }
}

/// Detects a kitty, iTerm2 or sixel image sequence in one PTY chunk.
///
/// The ANSI sanitizer already removes the sequence from the visible text; this
/// helper only decides which placeholder to show. A sequence split across two
/// chunks is out of scope, so a split image shows no chip. When a chunk carries
/// more than one protocol the earliest sequence wins.
#[must_use]
pub fn detect_image_protocol(chunk: &[u8]) -> Option<ImageProtocol> {
    let candidates = [
        (find_bytes(chunk, b"\x1b_G"), ImageProtocol::Kitty),
        (find_bytes(chunk, b"\x1b]1337;File="), ImageProtocol::Iterm2),
        (find_sixel(chunk), ImageProtocol::Sixel),
    ];
    candidates
        .into_iter()
        .filter_map(|(index, protocol)| index.map(|index| (index, protocol)))
        .min_by_key(|(index, _)| *index)
        .map(|(_, protocol)| protocol)
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

/// Position of a sixel `DCS` introducer followed by parameters and `q`.
///
/// Only digits, `;`, `:` and `?` are accepted before the `q`, so an unrelated
/// DCS sequence cannot be mistaken for sixel.
fn find_sixel(chunk: &[u8]) -> Option<usize> {
    let mut index = 0;
    while index + 2 < chunk.len() {
        if chunk[index] == 0x1b && chunk[index + 1] == b'P' {
            let mut cursor = index + 2;
            while let Some(byte) = chunk.get(cursor) {
                if *byte == b'q' {
                    return Some(index);
                }
                if !(byte.is_ascii_digit() || matches!(byte, b';' | b':' | b'?')) {
                    break;
                }
                cursor += 1;
            }
        }
        index += 1;
    }
    None
}

/// Whether `line` is one of the compact image placeholders.
#[must_use]
fn is_image_placeholder(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with(IMAGE_PLACEHOLDER_PREFIX) && trimmed.ends_with(']')
}

/// Placeholder text for the next image in a block that already holds
/// `existing` placeholders, or `None` once the per-block cap is reached.
#[must_use]
fn image_placeholder_for_block(existing: usize, protocol: ImageProtocol) -> Option<String> {
    (existing < MAX_IMAGE_PLACEHOLDERS_PER_BLOCK).then(|| protocol.placeholder())
}

/// Maximum decoded size of an inline image accepted by the parser.
///
/// Chat history lives in memory, so a binary stream cannot be allowed to park
/// arbitrary blobs there. Anything larger degrades to a placeholder chip.
pub const MAX_INLINE_IMAGE_BYTES: usize = 2 * 1024 * 1024;

/// Maximum number of decoded inline images attached to one chat block.
pub const MAX_INLINE_IMAGES_PER_BLOCK: usize = 5;

/// Longest side, in points, used to draw an inline image in the chat.
pub const MAX_RENDERED_IMAGE_SIDE: f32 = 320.0;

/// Maximum number of decoded textures cached per tab.
///
/// A cache miss only costs one re-decode, so the cache may be cleared when the
/// transcript holds more distinct images than this.
pub const MAX_IMAGE_TEXTURES: usize = 48;

/// Largest accepted decoded side, in pixels, of an inline image.
const MAX_DECODED_IMAGE_SIDE: u32 = 8_192;

/// Allocation budget handed to the `image` decoder (decompression bomb guard).
const MAX_DECODED_IMAGE_ALLOC: u64 = 64 * 1024 * 1024;

/// Introducer of an iTerm2 inline image (`OSC 1337;File=`).
const ITERM2_PREFIX: &[u8] = b"\x1b]1337;File=";

/// Introducer of a kitty graphics sequence (`APC G`).
const KITTY_PREFIX: &[u8] = b"\x1b_G";

/// Container format of an accepted inline image, detected from its magic
/// bytes. The label is only used in UI hints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Jpeg,
    Webp,
    Gif,
}

impl ImageFormat {
    /// Stable label used in UI text.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::Webp => "WebP",
            Self::Gif => "GIF",
        }
    }

    /// Detects the format from the leading magic bytes.
    ///
    /// Only the four formats the `image` feature set can decode are accepted;
    /// anything else (SVG, BMP, TIFF, sixel payloads…) is rejected so the chat
    /// never tries to decode data it cannot display.
    #[must_use]
    fn from_magic(bytes: &[u8]) -> Option<Self> {
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some(Self::Png)
        } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
            Some(Self::Jpeg)
        } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
            Some(Self::Gif)
        } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
            Some(Self::Webp)
        } else {
            None
        }
    }
}

/// One decoded inline image attached to a chat block.
///
/// The bytes are the raw container (PNG/JPEG/WebP/GIF), never the base64 text:
/// copy, search and export keep working on the text transcript and never see
/// them. Decoding to a texture happens lazily at render time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineImage {
    pub protocol: ImageProtocol,
    pub format: ImageFormat,
    bytes: Vec<u8>,
}

impl InlineImage {
    /// Raw container bytes, used to decode the texture and to key its cache.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Size of the raw container in bytes.
    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.bytes.len()
    }

    /// Compact `format · size` label shown on hover.
    #[must_use]
    pub fn size_label(&self) -> String {
        format!("{} · {}", self.format.label(), human_bytes_short(self.byte_len() as u64))
    }
}

/// Parses the earliest inline image in one PTY chunk.
///
/// Supported sequences are iTerm2 `OSC 1337;File=<params>:<base64>` (BEL or ST
/// terminated) and a single-frame kitty `APC G` with `f=100` and no `m=1`.
/// Multi-chunk kitty images, sixel and every unsupported or malformed sequence
/// yield `None`, which keeps the existing placeholder chip and leaves the text
/// stream untouched.
#[must_use]
pub fn parse_inline_image(chunk: &[u8]) -> Option<InlineImage> {
    let candidates = [
        find_bytes(chunk, KITTY_PREFIX)
            .and_then(|index| parse_kitty_at(chunk, index).map(|image| (index, image))),
        find_bytes(chunk, ITERM2_PREFIX)
            .and_then(|index| parse_iterm2_at(chunk, index).map(|image| (index, image))),
    ];
    candidates.into_iter().flatten().min_by_key(|(index, _)| *index).map(|(_, image)| image)
}

fn parse_kitty_at(chunk: &[u8], start: usize) -> Option<InlineImage> {
    let rest = chunk.get(start + KITTY_PREFIX.len()..)?;
    let end = find_bytes(rest, b"\x1b\\")?;
    let body = &rest[..end];
    let split = body.iter().position(|byte| *byte == b';')?;
    if !kitty_is_single_frame(&body[..split]) {
        return None;
    }
    build_inline_image(ImageProtocol::Kitty, &body[split + 1..])
}

/// Whether the kitty control data describes one complete PNG frame.
///
/// `f=100` is the PNG format; `m` is the more-chunks flag and defaults to `0`.
/// The first chunk of a multi-chunk image carries `m=1` and is ignored.
fn kitty_is_single_frame(control: &[u8]) -> bool {
    let mut format = None;
    let mut more = None;
    for field in control.split(|byte| *byte == b',') {
        if let Some(value) = field.strip_prefix(b"f=") {
            format = std::str::from_utf8(value).ok().and_then(|value| value.parse::<u32>().ok());
        } else if let Some(value) = field.strip_prefix(b"m=") {
            more = std::str::from_utf8(value).ok().and_then(|value| value.parse::<u32>().ok());
        }
    }
    format == Some(100) && more.unwrap_or(0) == 0
}

fn parse_iterm2_at(chunk: &[u8], start: usize) -> Option<InlineImage> {
    let rest = chunk.get(start + ITERM2_PREFIX.len()..)?;
    let colon = rest.iter().position(|byte| *byte == b':')?;
    let params = &rest[..colon];
    // `inline=0` asks the terminal to save the file and print a path instead.
    if params.split(|byte| *byte == b';').any(|field| field == b"inline=0") {
        return None;
    }
    let payload = &rest[colon + 1..];
    let end = iterm2_end(payload)?;
    build_inline_image(ImageProtocol::Iterm2, &payload[..end])
}

/// Offset of the earliest iTerm2 terminator (`BEL` or `ST`).
fn iterm2_end(payload: &[u8]) -> Option<usize> {
    let bell = payload.iter().position(|byte| *byte == 0x07);
    let st = find_bytes(payload, b"\x1b\\");
    match (bell, st) {
        (Some(bell), Some(st)) => Some(bell.min(st)),
        (bell, st) => bell.or(st),
    }
}

fn build_inline_image(protocol: ImageProtocol, encoded: &[u8]) -> Option<InlineImage> {
    let bytes = decode_base64(encoded)?;
    if bytes.len() > MAX_INLINE_IMAGE_BYTES {
        return None;
    }
    let format = ImageFormat::from_magic(&bytes)?;
    Some(InlineImage { protocol, format, bytes })
}

/// Decodes a base64 payload, ignoring the line breaks some emitters insert.
fn decode_base64(payload: &[u8]) -> Option<Vec<u8>> {
    use base64::Engine as _;
    let encoded: Vec<u8> =
        payload.iter().copied().filter(|byte| !byte.is_ascii_whitespace()).collect();
    if encoded.is_empty() {
        return None;
    }
    base64::engine::general_purpose::STANDARD.decode(encoded).ok()
}

/// Stable cache key of an image's bytes.
///
/// Hashing is enough for a per-tab texture cache: a collision would only reuse
/// the wrong texture for one frame, and the bytes themselves are never mutated.
#[must_use]
pub fn image_texture_key(bytes: &[u8]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// Fits an image inside a `max_side` square preserving its aspect ratio.
///
/// Small images keep their size (no upscaling); zero-sized images or a
/// non-positive bound yield `Vec2::ZERO`, which the renderer skips.
#[must_use]
pub fn fit_image_size(width: u32, height: u32, max_side: f32) -> Vec2 {
    if width == 0 || height == 0 || max_side <= 0.0 {
        return Vec2::ZERO;
    }
    let (width, height) = (width as f32, height as f32);
    let scale = (max_side / width).min(max_side / height).min(1.0);
    Vec2::new(width * scale, height * scale)
}

/// Coarse classification of a chat line for the optional rich renderer.
///
/// It is intentionally shallow: only the current line is inspected, no code is
/// parsed, and a false positive merely changes the colour. The renderer never
/// edits the text, so copy and search keep working on the original content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Plain,
    /// The whole trimmed line looks like a file path.
    Path,
    /// The line starts with `warning:`/`warn:`.
    Warning,
    /// The line starts with `error:`.
    Error,
}

/// Classifies one line for the rich renderer.
///
/// Precedence is `Error` > `Warning` > `Path`; matching is case-insensitive for
/// the log prefixes and accepts the full path prefixes `./`, `/` and `~/`.
#[must_use]
pub fn classify_line(line: &str) -> LineKind {
    let trimmed = line.trim();
    let lower = trimmed.to_lowercase();
    if lower.starts_with("error:") || lower.starts_with("error ") {
        return LineKind::Error;
    }
    if lower.starts_with("warning:") || lower.starts_with("warning ") || lower.starts_with("warn:")
    {
        return LineKind::Warning;
    }
    if is_path_token(trimmed) {
        LineKind::Path
    } else {
        LineKind::Plain
    }
}

fn is_path_token(token: &str) -> bool {
    (token.starts_with("./") && token.len() > 2)
        || (token.starts_with("~/") && token.len() > 2)
        || (token.starts_with('/') && token.len() > 1)
}

/// Bytes a committed IME composition must send to the PTY.
///
/// Only `ImeEvent::Commit` yields bytes. `Preedit` (the in-progress
/// composition) is deliberately ignored so preview glyphs never reach the
/// shell; an empty `Preedit` cancels the composition. `Event::Text` keeps
/// flowing through the normal text path.
///
/// `winit` only emits these events when the platform text-input/IME is active.
/// On Linux that requires the desktop IME (fcitx/ibus) to be running and the
/// window to have text input enabled; without it, accented keys still arrive as
/// `Event::Text`.
#[must_use]
pub fn ime_bytes(event: &Event) -> Option<Vec<u8>> {
    match event {
        Event::Ime(ImeEvent::Commit(text)) if !text.is_empty() => Some(text.as_bytes().to_vec()),
        _ => None,
    }
}

/// Whether `key` must be held back because an IME composition is in progress.
///
/// Enter during composition belongs to the IME (it confirms the candidate), so
/// it must not submit the command or reach the PTY.
#[must_use]
fn key_is_blocked_by_composition(key: Key, preedit: &str) -> bool {
    key == Key::Enter && !preedit.is_empty()
}

/// How long the “¿Seguro?” guard stays armed for a destructive re-run.
pub const RERUN_CONFIRM_WINDOW: Duration = Duration::from_secs(3);

#[derive(Debug, Clone)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub text: String,
    /// Exact line sent to the session, kept for `ChatRole::You` blocks so the
    /// re-run button replays what was typed and not a re-rendered copy. On a
    /// `ChatRole::Terminal` block it is the command that produced the output,
    /// taken from the composer when the command was sent.
    pub command: Option<String>,
    /// Whether a long `ChatRole::Terminal` block hides its output behind
    /// “Ver más”. Short blocks ignore the flag.
    pub collapsed: bool,
    /// Exit status of the command that produced a `ChatRole::Terminal` block,
    /// when the shell reported it through OSC 133.
    pub exit_code: Option<i32>,
    /// Local wall-clock time when the block was created. The Markdown export
    /// prints it when present; tests build messages with `None` for stable
    /// expectations.
    pub created_at: Option<chrono::DateTime<chrono::Local>>,
    /// Decoded inline images attached to a `ChatRole::Terminal` block. They are
    /// never part of `text`, so copy, search and export do not see their bytes.
    pub images: Vec<InlineImage>,
}

impl ChatMessage {
    fn system(text: impl Into<String>) -> Self {
        Self {
            role: ChatRole::System,
            text: text.into(),
            command: None,
            collapsed: false,
            exit_code: None,
            created_at: Some(chrono::Local::now()),
            images: Vec::new(),
        }
    }

    fn user(text: impl Into<String>) -> Self {
        let text = text.into();
        Self {
            role: ChatRole::You,
            command: Some(text.clone()),
            text,
            collapsed: false,
            exit_code: None,
            created_at: Some(chrono::Local::now()),
            images: Vec::new(),
        }
    }

    fn terminal(text: impl Into<String>) -> Self {
        let text = text.into();
        let collapsed = is_long_output(&text);
        Self {
            role: ChatRole::Terminal,
            text,
            command: None,
            collapsed,
            exit_code: None,
            created_at: Some(chrono::Local::now()),
            images: Vec::new(),
        }
    }
}

/// Whether chat text is long enough to start collapsed.
///
/// The character limit counts `char`s, not bytes, so a block of accented text
/// is not collapsed twice as early as the budget suggests. The byte length is
/// only a cheap pre-check.
#[must_use]
pub fn is_long_output(text: &str) -> bool {
    if text.lines().count() > COLLAPSE_MAX_LINES {
        return true;
    }
    text.len() > COLLAPSE_MAX_CHARS && text.chars().count() > COLLAPSE_MAX_CHARS
}

/// Applies an OSC 133 event to the metadata of the most recent Terminal block.
///
/// Only the terminal block is touched, so system messages and You blocks keep
/// their own state. Prompt and command-start markers do not change metadata;
/// the block starts with `exit_code: None` and a command end fills it in.
fn apply_block_metadata(chat: &mut [ChatMessage], event: Osc133Event) {
    let Osc133Event::CommandEnd { exit_code } = event else {
        return;
    };
    if let Some(message) = chat.iter_mut().rev().find(|message| message.role == ChatRole::Terminal)
    {
        message.exit_code = exit_code;
    }
}

/// Compact exit-status label for a Terminal block: `✓`, `✗ N` or `…`.
#[must_use]
pub fn exit_chip(exit_code: Option<i32>) -> String {
    match exit_code {
        Some(0) => "✓".to_owned(),
        Some(code) => format!("✗ {code}"),
        None => "…".to_owned(),
    }
}

/// Colour of the exit-status chip: green on success, red on failure, amber
/// while the command is still running (or the shell did not report a status).
#[must_use]
pub fn exit_chip_color(exit_code: Option<i32>) -> Color32 {
    match exit_code {
        Some(0) => theme::green(),
        Some(_) => theme::red(),
        None => theme::amber(),
    }
}

/// Commands that take at least this long get a long-command notification.
///
/// The duration is measured from the OSC 133 `CommandStart` marker to
/// `CommandEnd`, so it only works with shell integration enabled. A missing
/// marker simply leaves the duration unknown.
pub const LONG_COMMAND_THRESHOLD: Duration = Duration::from_secs(5);

/// Identical notifications closer than this are suppressed, so a shell that
/// repeats a marker (or two identical quick commands) cannot spam the user.
pub const NOTIFICATION_DEDUPE_WINDOW: Duration = Duration::from_secs(2);

/// Why a finished command is worth a notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationKind {
    /// The command finished successfully while the user was looking elsewhere.
    Finished,
    /// The command finished with a non-zero exit status.
    Failed,
    /// The command took at least [`LONG_COMMAND_THRESHOLD`].
    Long,
}

/// A finished-command notification ready to be shown by the caller.
///
/// `terminal.rs` never talks to the OS notification service: it only builds
/// this value (non-blocking, no I/O) and `app.rs` decides how to display it,
/// e.g. as a toast.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    /// Tab title, so the caller can tell which session finished.
    pub title: String,
    /// Human-readable summary, e.g. `make · ✗ 2 · 12.4 s`.
    pub body: String,
    pub kind: NotificationKind,
}

impl Notification {
    /// Builds the notification for a finished command.
    #[must_use]
    pub fn for_command(
        title: &str,
        command: Option<&str>,
        exit_code: Option<i32>,
        duration: Option<Duration>,
    ) -> Self {
        let kind = match exit_code {
            Some(0) | None if is_long_command(duration) => NotificationKind::Long,
            Some(0) | None => NotificationKind::Finished,
            Some(_) => NotificationKind::Failed,
        };
        Self {
            title: title.to_owned(),
            body: notification_body(command, exit_code, duration),
            kind,
        }
    }
}

/// Whether a command lasted long enough to be treated as a long command.
#[must_use]
pub fn is_long_command(duration: Option<Duration>) -> bool {
    duration.is_some_and(|duration| duration >= LONG_COMMAND_THRESHOLD)
}

/// Whether a finished command should raise a notification.
///
/// The only situation with no notification is the tab being active while the
/// window has focus: the user is already looking at the result. A non-zero
/// exit status does not change that rule; it only shapes the body through
/// [`notification_body`].
#[must_use]
pub fn should_notify(active_tab: bool, window_focused: bool, _exit_code: Option<i32>) -> bool {
    !(active_tab && window_focused)
}

/// Body of a finished-command notification: command, exit chip and duration,
/// joined with ` · ` so the toast stays a single compact line.
#[must_use]
pub fn notification_body(
    command: Option<&str>,
    exit_code: Option<i32>,
    duration: Option<Duration>,
) -> String {
    let mut parts = Vec::new();
    if let Some(command) = copyable_command(command) {
        parts.push(command.to_owned());
    }
    if let Some(code) = exit_code {
        parts.push(exit_chip(Some(code)));
    }
    if let Some(duration) = duration {
        parts.push(format_latency(duration.as_secs_f64() * 1_000.0));
    }
    if parts.is_empty() {
        return "El comando terminó.".to_owned();
    }
    parts.join(" · ")
}

/// Whether `candidate` repeats `last` within [`NOTIFICATION_DEDUPE_WINDOW`].
fn is_duplicate_notification(
    last: Option<(&Notification, Instant)>,
    candidate: &Notification,
    now: Instant,
) -> bool {
    last.is_some_and(|(last, at)| {
        last == candidate && now.saturating_duration_since(at) < NOTIFICATION_DEDUPE_WINDOW
    })
}

/// Originating command of a Terminal block, when it can be copied.
///
/// The «Copiar comando» action is only offered when a command is known and not
/// blank; «Copiar salida» is always available.
#[must_use]
pub fn copyable_command(command: Option<&str>) -> Option<&str> {
    command.filter(|command| !command.trim().is_empty())
}

/// First [`COLLAPSE_MAX_LINES`] lines (and at most [`COLLAPSE_MAX_CHARS`]
/// characters) of a long block, with a trailing ellipsis when anything was
/// hidden. The stored message keeps the full text, so copy still copies it all.
#[must_use]
pub fn collapsed_preview(text: &str) -> String {
    let mut preview = String::new();
    let mut dropped = false;
    for (index, line) in text.lines().enumerate() {
        if index >= COLLAPSE_MAX_LINES {
            dropped = true;
            break;
        }
        if index > 0 {
            preview.push('\n');
        }
        preview.push_str(line);
    }
    if preview.chars().count() > COLLAPSE_MAX_CHARS {
        preview = preview.chars().take(COLLAPSE_MAX_CHARS).collect();
        dropped = true;
    }
    if dropped {
        preview.push('…');
    }
    preview
}

/// Label of the expand button, with the total line count of the hidden block.
#[must_use]
pub fn expand_label(lines: usize) -> String {
    if lines == 1 {
        "Ver más (1 línea)".to_owned()
    } else {
        format!("Ver más ({lines} líneas)")
    }
}

/// Cheap heuristic for commands that can destroy data when replayed.
///
/// It lowercases the command and looks for a short list of dangerous
/// substrings. It is intentionally conservative: a false positive only costs
/// one extra click, which is cheaper than replaying `rm -rf` by accident. It
/// does not try to parse the shell, so whitespace variants such as `rm  -rf`
/// are not detected; a shell parser is out of scope for a chat affordance.
#[must_use]
pub fn is_destructive(command: &str) -> bool {
    const DESTRUCTIVE: [&str; 6] =
        ["rm -rf", "mkfs", "shutdown", "reboot", "git reset --hard", "dd if="];
    let lower = command.to_lowercase();
    DESTRUCTIVE.iter().any(|needle| lower.contains(needle))
}

/// Maximum CPU samples kept per tab: five minutes at the 2 s poll rate, with
/// headroom for the manual «Actualizar ahora».
pub const METRICS_HISTORY_CAP: usize = 300;

/// Minimum time between two alerts of the same kind.
pub const ALERT_COOLDOWN: Duration = Duration::from_secs(60);

/// Compact min/avg/max summary of the CPU history.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HistorySummary {
    pub min: f32,
    pub max: f32,
    pub avg: f32,
}

/// Summarizes the finite CPU values. Empty (or all-invalid) input yields
/// `None` so the panel can hide the row instead of showing `NaN`.
#[must_use]
pub fn history_summary(values: &[f32]) -> Option<HistorySummary> {
    let mut count = 0usize;
    let mut sum = 0.0f64;
    let mut min = f32::MAX;
    let mut max = f32::MIN;
    for value in values.iter().copied().filter(|value| value.is_finite()) {
        count += 1;
        sum += f64::from(value);
        min = min.min(value);
        max = max.max(value);
    }
    (count > 0).then(|| HistorySummary { min, max, avg: (sum / count as f64) as f32 })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AlertKind {
    Cpu,
    Memory,
    Load,
    Disk,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Alert {
    pub kind: AlertKind,
    pub message: String,
}

impl Alert {
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self.kind {
            AlertKind::Cpu => "CPU",
            AlertKind::Memory => "RAM",
            AlertKind::Load => "CARGA",
            AlertKind::Disk => "DISCO",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AlertThresholds {
    pub cpu_percent: f32,
    pub memory_percent: f32,
    /// Multiplier over the number of cores; the default (1.0) means load over
    /// cores.
    pub load_per_core: f64,
    pub disk_percent: f32,
    pub cooldown: Duration,
}

impl Default for AlertThresholds {
    fn default() -> Self {
        Self {
            cpu_percent: 90.0,
            memory_percent: 90.0,
            load_per_core: 1.0,
            disk_percent: 90.0,
            cooldown: ALERT_COOLDOWN,
        }
    }
}

/// Evaluates the thresholds and returns only the alerts that are due.
///
/// `last_fired` is updated in place so a sustained threshold fires at most
/// once per `thresholds.cooldown` (dedupe by [`AlertKind`]).
#[must_use]
pub fn evaluate_alerts(
    sample: &ServerMetrics,
    thresholds: &AlertThresholds,
    last_fired: &mut HashMap<AlertKind, Instant>,
) -> Vec<Alert> {
    let now = Instant::now();
    let mut alerts = Vec::new();
    let mut consider = |kind: AlertKind, exceeded: bool, message: String| {
        if !exceeded {
            return;
        }
        if last_fired
            .get(&kind)
            .is_some_and(|fired| now.saturating_duration_since(*fired) < thresholds.cooldown)
        {
            return;
        }
        last_fired.insert(kind, now);
        alerts.push(Alert { kind, message });
    };

    let cpu = sample.cpu_percent();
    consider(
        AlertKind::Cpu,
        cpu > thresholds.cpu_percent,
        format!("CPU al {cpu:.0}% (umbral {:.0}%)", thresholds.cpu_percent),
    );

    let memory = sample.memory_percent();
    consider(
        AlertKind::Memory,
        memory > thresholds.memory_percent,
        format!("RAM al {memory:.0}% (umbral {:.0}%)", thresholds.memory_percent),
    );

    if let Some(load) = sample.load_average() {
        let cores = sample.per_core_cpu().len();
        if cores > 0 {
            let limit = cores as f64 * thresholds.load_per_core;
            consider(
                AlertKind::Load,
                load[0] > limit,
                format!("Carga {:.2} por encima de {} núcleo(s)", load[0], cores),
            );
        }
    }

    if let Some(disk) = sample.disk_percent() {
        consider(
            AlertKind::Disk,
            disk > thresholds.disk_percent,
            format!("Disco al {disk:.0}% (umbral {:.0}%)", thresholds.disk_percent),
        );
    }

    alerts
}

/// Whether the tab may poll now.
///
/// `active` means visible (active tab or secondary pane); hidden tabs and an
/// unfocused window keep the last sample and resume when focus returns.
#[must_use]
pub const fn should_poll(active: bool, window_focused: bool, interval_elapsed: bool) -> bool {
    active && window_focused && interval_elapsed
}

/// CSV header for the metrics export (ARK-309).
pub const METRICS_CSV_HEADER: &str =
    "timestamp,cpu,ram,load,latency_ms,disk_used,disk_total,net_rx,net_tx,gpu";

/// Spanish hint for a classified probe error (ARK-307).
#[must_use]
pub fn probe_error_hint(class: ProbeErrorClass) -> &'static str {
    match class {
        ProbeErrorClass::PermissionDenied => "Sin permisos para leer las métricas del sistema.",
        ProbeErrorClass::Unsupported => "Este sistema operativo no está soportado para métricas.",
        ProbeErrorClass::Network => "Revisa la conexión con el host e inténtalo de nuevo.",
        ProbeErrorClass::Timeout => "El sondeo superó el tiempo límite; reintenta.",
        ProbeErrorClass::Other => "No se pudieron leer las métricas.",
    }
}

fn csv_cell(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

/// Serializes the sampled metrics as CSV, oldest first.
#[must_use]
pub fn metrics_csv(samples: &[ServerMetrics]) -> String {
    let mut out = String::from(METRICS_CSV_HEADER);
    out.push('\n');
    for sample in samples {
        let load = sample.load_average().map(|load| format!("{:.2}", load[0])).unwrap_or_default();
        let cells = [
            sample.captured_at().to_rfc3339(),
            format!("{:.1}", sample.cpu_percent()),
            format!("{:.1}", sample.memory_percent()),
            load,
            sample.latency_ms().to_string(),
            sample.disk_used_bytes().map(|value| value.to_string()).unwrap_or_default(),
            sample.disk_total_bytes().map(|value| value.to_string()).unwrap_or_default(),
            sample.network_rx_bytes().map(|value| value.to_string()).unwrap_or_default(),
            sample.network_tx_bytes().map(|value| value.to_string()).unwrap_or_default(),
            sample.gpu_percent().map(|value| format!("{value:.1}")).unwrap_or_default(),
        ];
        out.push_str(&cells.iter().map(|cell| csv_cell(cell)).collect::<Vec<_>>().join(","));
        out.push('\n');
    }
    out
}

pub struct MetricsState {
    pub latest: Option<ServerMetrics>,
    pub error: Option<String>,
    pub history: Vec<f32>,
    /// Full samples backing the CSV export (ARK-309), capped like `history`.
    pub samples: Vec<ServerMetrics>,
    /// Wall-clock capture time of each entry in `history`, kept in sync so the
    /// sparkline tooltip can label the samples.
    pub history_times: Vec<chrono::DateTime<chrono::Utc>>,
    pub pending: bool,
    /// Most recent alert, shown as a banner for [`ALERT_COOLDOWN`].
    pub last_alert: Option<(Alert, Instant)>,
    alert_cooldowns: HashMap<AlertKind, Instant>,
    rx: Option<Receiver<Result<ServerMetrics, String>>>,
    last_poll: Option<Instant>,
    /// Configured poll interval in seconds (1..=300), from `config.json`.
    interval_seconds: u64,
    /// Per-host alert thresholds (ARK-310).
    thresholds: AlertThresholds,
}

impl Default for MetricsState {
    fn default() -> Self {
        Self {
            latest: None,
            error: None,
            history: Vec::new(),
            samples: Vec::new(),
            history_times: Vec::new(),
            pending: false,
            last_alert: None,
            alert_cooldowns: HashMap::new(),
            rx: None,
            last_poll: None,
            interval_seconds: 2,
            thresholds: AlertThresholds::default(),
        }
    }
}

impl MetricsState {
    fn new() -> Self {
        Self::default()
    }

    fn mark_due(&mut self) {
        self.last_poll = None;
    }

    fn is_due(&self) -> bool {
        let interval = Duration::from_secs(self.interval_seconds.clamp(1, 300));
        self.last_poll.is_none_or(|last| last.elapsed() >= interval)
    }

    fn set_interval(&mut self, seconds: u64) {
        self.interval_seconds = seconds.clamp(1, 300);
    }

    fn set_thresholds(&mut self, thresholds: AlertThresholds) {
        self.thresholds = thresholds;
    }

    fn record(&mut self, metrics: ServerMetrics) {
        let captured_at = metrics.captured_at();
        self.history.push(metrics.cpu_percent());
        self.history_times.push(captured_at);
        self.samples.push(metrics.clone());
        while self.history.len() > METRICS_HISTORY_CAP {
            self.history.remove(0);
            self.history_times.remove(0);
        }
        while self.samples.len() > METRICS_HISTORY_CAP {
            self.samples.remove(0);
        }
        let thresholds = self.thresholds;
        let alerts = evaluate_alerts(&metrics, &thresholds, &mut self.alert_cooldowns);
        if let Some(alert) = alerts.into_iter().last() {
            self.last_alert = Some((alert, Instant::now()));
        }
        self.latest = Some(metrics);
        self.error = None;
    }
}

/// Free-form mouse selection over the raw terminal grid.
///
/// `anchor` is where the drag started and `end` the current pointer cell; both
/// corners are inclusive and may come in any order. `selecting` is true while
/// the drag is in progress. Once released the highlight stays on screen until
/// the next click or drag, so the user sees exactly what was copied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Selection {
    anchor: (u16, u16),
    end: (u16, u16),
    selecting: bool,
}

/// Destructive command waiting for the second click of the re-run guard.
#[derive(Debug, Clone)]
struct PendingRerun {
    command: String,
    expires: Instant,
}

/// Why a command cannot be re-run right now, or `None` when the session is
/// ready. A `Reconnecting` tab keeps its channel alive but cannot take input,
/// so the click is reported in the chat instead of being dropped silently.
#[must_use]
fn rerun_block_reason(status: TabStatus, command: &str) -> Option<String> {
    match status {
        TabStatus::Connected => None,
        TabStatus::Connecting => {
            Some(format!("No se puede reejecutar «{command}»: la sesión aún está conectando."))
        }
        TabStatus::Reconnecting => Some(format!(
            "No se puede reejecutar «{command}»: la sesión está reconectando. Espera a que vuelva."
        )),
        TabStatus::Closed => {
            Some(format!("No se puede reejecutar «{command}»: la sesión está cerrada."))
        }
        TabStatus::Failed => {
            Some(format!("No se puede reejecutar «{command}»: la sesión terminó con error."))
        }
    }
}

/// Whether a click still needs the “¿Seguro?” confirmation.
///
/// The first click on a destructive command arms the guard; a second click on
/// the same command before the deadline sends. A different command or an
/// expired deadline starts over.
#[must_use]
fn needs_confirmation(pending: Option<&PendingRerun>, command: &str, now: Instant) -> bool {
    pending.is_none_or(|pending| pending.command != command || now > pending.expires)
}

/// Upper bound of commands kept per tab.
///
/// History lives in memory only: it is not persisted and does not read the
/// remote shell history. Shell integration is tracked by ARK-505.
pub const COMMAND_HISTORY_CAP: usize = 500;

/// In-memory command history of one session tab.
///
/// It dedupes consecutive repeats, caps the oldest entries and keeps a cursor
/// plus the draft the user was writing before browsing so Up/Down can restore
/// it. Nothing here touches I/O.
#[derive(Debug, Default, Clone)]
pub struct CommandHistory {
    entries: Vec<String>,
    cursor: Option<usize>,
    draft: String,
}

impl CommandHistory {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn entries(&self) -> &[String] {
        &self.entries
    }

    #[cfg(test)]
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[cfg(test)]
    #[must_use]
    pub fn is_browsing(&self) -> bool {
        self.cursor.is_some()
    }

    /// Records a submitted command.
    pub fn push(&mut self, command: &str) {
        if command.trim().is_empty() {
            return;
        }
        self.stop_browsing();
        if self.entries.last().is_some_and(|last| last == command) {
            return;
        }
        self.entries.push(command.to_owned());
        if self.entries.len() > COMMAND_HISTORY_CAP {
            self.entries.remove(0);
        }
    }

    /// Moves to the previous (older) command, saving the current draft the
    /// first time. The oldest entry stays fixed.
    pub fn previous(&mut self, current: &str) -> Option<String> {
        if self.entries.is_empty() {
            return None;
        }
        let next = match self.cursor {
            Some(0) => 0,
            Some(cursor) => cursor - 1,
            None => {
                self.draft = current.to_owned();
                self.entries.len() - 1
            }
        };
        self.cursor = Some(next);
        self.entries.get(next).cloned()
    }

    /// Moves to the next (newer) command. Past the newest entry it restores the
    /// saved draft and leaves browsing mode.
    pub fn next(&mut self) -> Option<String> {
        let cursor = self.cursor?;
        if let Some(next) = cursor.checked_add(1).filter(|next| *next < self.entries.len()) {
            self.cursor = Some(next);
            self.entries.get(next).cloned()
        } else {
            self.cursor = None;
            Some(std::mem::take(&mut self.draft))
        }
    }

    /// Cancels browsing and returns the saved draft, if there was one.
    pub fn cancel(&mut self) -> Option<String> {
        self.cursor.take()?;
        Some(std::mem::take(&mut self.draft))
    }

    /// Leaves browsing mode without returning the draft.
    pub fn stop_browsing(&mut self) {
        self.cursor = None;
        self.draft.clear();
    }
}

/// Maximum number of suggestions shown above the composer.
pub const MAX_SUGGESTIONS: usize = 8;

/// Small built-in list of common commands used to seed autocomplete.
pub const BUILTIN_COMMANDS: [&str; 16] = [
    "ls",
    "cd",
    "pwd",
    "git status",
    "git pull",
    "cargo test",
    "cargo run",
    "docker ps",
    "systemctl status",
    "journalctl -u",
    "tail -f",
    "ssh",
    "htop",
    "df -h",
    "free -h",
    "uname -a",
];

/// Candidates for the composer autocomplete: history entries, a small built-in
/// list and the first token of every history entry.
#[must_use]
pub fn completion_candidates(history: &[String]) -> Vec<String> {
    let mut candidates = history.to_vec();
    candidates.extend(BUILTIN_COMMANDS.iter().map(|command| (*command).to_owned()));
    for entry in history {
        if let Some(first) = entry.split_whitespace().next() {
            candidates.push(first.to_owned());
        }
    }
    candidates
}

/// Case-insensitive prefix completion over `candidates`.
///
/// Matches are trimmed, sorted case-insensitively, deduplicated by their
/// lowercase form and capped at `limit`. A blank prefix yields no suggestions.
#[must_use]
pub fn complete(prefix: &str, candidates: &[String], limit: usize) -> Vec<String> {
    let prefix = prefix.trim();
    if prefix.is_empty() || limit == 0 {
        return Vec::new();
    }
    let needle = prefix.to_lowercase();
    let mut matches: Vec<String> = candidates
        .iter()
        .map(|candidate| candidate.trim())
        .filter(|candidate| !candidate.is_empty())
        .filter(|candidate| candidate.to_lowercase().starts_with(&needle))
        .map(str::to_owned)
        .collect();
    matches.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b)));
    let mut seen = HashSet::new();
    matches.retain(|candidate| seen.insert(candidate.to_lowercase()));
    matches.truncate(limit);
    matches
}

/// Whether the composer should offer suggestions: at least two non-blank
/// characters were typed.
#[must_use]
pub fn suggestions_visible(input: &str) -> bool {
    input.trim().chars().count() >= 2
}

pub struct SessionTab {
    pub id: SessionId,
    pub host_id: Option<HostId>,
    pub title: String,
    pub subtitle: String,
    pub status: TabStatus,
    pub parser: Parser,
    pub chat: Vec<ChatMessage>,
    /// Total UTF-8 bytes of `chat`, kept in sync on every append and eviction so
    /// the trim never rescans the whole transcript.
    chat_chars: usize,
    /// Extra pages of older history revealed by «Cargar anteriores».
    chat_expanded_pages: usize,
    /// Message of the page just loaded that the next chat frame should reveal.
    chat_load_anchor: Option<usize>,
    /// Monotonic revision bumped on every chat mutation, used by the search and
    /// window caches to avoid rescanning the transcript on every frame.
    chat_revision: u64,
    pub input: String,
    /// Composition preview of the platform IME in raw mode. It is rendered but
    /// never sent; `Event::Ime(ImeEvent::Commit)` clears it and sends the text.
    ime_preedit: String,
    pub raw_mode: bool,
    /// Per-tab toggle for the rich renderer. It defaults to on because chat is
    /// the default view; raw mode always draws the untouched VT grid and simply
    /// ignores the flag.
    pub rich_render: bool,
    /// Shell dialect selected for the «Integración de shell» snippet.
    shell_integration_shell: ShellKind,
    pub search: String,
    pub search_open: bool,
    /// Whether the scrollback search distinguishes upper and lower case.
    search_case_sensitive: bool,
    /// Matches of the current query, recomputed whenever the chat or the query
    /// changes and capped at [`MAX_SEARCH_MATCHES`].
    search_matches: Vec<SearchMatch>,
    /// Key of the last transcript scan; `None` forces the next scan.
    search_scan: Option<ChatScanKey>,
    /// Per-message match counts for the visible window, reused across frames.
    window_cache: Option<WindowCache>,
    /// Index into `search_matches` of the match the user is navigating.
    search_current: Option<usize>,
    /// Ask the next chat render to scroll the active match into view.
    search_scroll: bool,
    /// Ask the next search render to focus the query field.
    search_focus: bool,
    pub alternate_hint: bool,
    /// A BEL rang since the last time the UI acknowledged it.
    pub bell: bool,
    pub cwd: Option<std::path::PathBuf>,
    /// Compact host-key summary shown in the toolbar (`algorithm SHA256:…`).
    pub key_info: Option<String>,
    /// Full host keys for the toolbar tooltip, one `algorithm  SHA256:…` per line.
    pub key_details: Option<String>,
    pub metrics: MetricsState,
    selection: Option<Selection>,
    /// Armed re-run confirmation for a destructive command, if any.
    rerun_confirm: Option<PendingRerun>,
    /// Whether this tab is the one the user is looking at.
    ///
    /// `terminal.rs` cannot infer it (only visible tabs are rendered), so
    /// `app.rs` is expected to call [`SessionTab::set_active`] every frame. The
    /// default is `false`: a finished command queues a notification instead of
    /// being dropped.
    active: bool,
    /// Window focus reported by egui on the last rendered frame.
    window_focused: bool,
    /// When the current command started, from the OSC 133 `CommandStart`
    /// marker. `None` until shell integration reports one.
    command_started: Option<Instant>,
    /// A BEL rang after the last `CommandStart`, so the end-of-command toast
    /// must not duplicate the bell.
    bell_since_command_start: bool,
    /// Finished-command notification waiting for the caller (`app.rs`).
    pending_notification: Option<Notification>,
    /// Last notification handed to the caller, used to drop duplicates.
    last_notification: Option<(Notification, Instant)>,
    /// Markdown export waiting for `app.rs` to write it to the data dir.
    pending_export: Option<ChatExport>,
    /// In-memory command history of this tab. Not persisted; shell history
    /// integration is tracked by ARK-505.
    pub history: CommandHistory,
    /// Whether the user closed the suggestion list; typing re-opens it.
    completion_dismissed: bool,
    events: Receiver<TerminalEvent>,
    osc7: Osc7Parser,
    osc133: Osc133Parser,
    /// Command sent most recently, attached to the next Terminal block so its
    /// status chip can name the command.
    pending_command: Option<String>,
    utf8: ansi::Utf8Sanitizer,
    filter: ChatFilter,
    /// Decoded textures of inline images, keyed by [`image_texture_key`].
    image_textures: HashMap<u64, egui::TextureHandle>,
    last_size: (u16, u16),
    /// Scrollback capacity of `parser`, configurable from the toolbar.
    scrollback: usize,
    /// Size observed locally but not yet forwarded to the PTY.
    pending_resize: Option<(u16, u16)>,
    /// When `pending_resize` last changed, used by the debounce.
    resize_changed_at: Option<Instant>,
    /// `Some` when this tab drives `tmux -CC` control mode (ARK-217).
    pub tmux: Option<TmuxControl>,
    /// Whether the end of the tmux client was already reported, so the generic
    /// disconnect and the explicit `%exit` do not duplicate the message.
    tmux_end_noted: bool,
}

impl SessionTab {
    #[must_use]
    pub fn new(
        id: SessionId,
        host_id: Option<HostId>,
        title: String,
        subtitle: String,
        events: Receiver<TerminalEvent>,
        rows: u16,
        cols: u16,
    ) -> Self {
        let rows = rows.max(1);
        let cols = cols.max(1);
        let chat = vec![ChatMessage::system("Conectando…")];
        let chat_chars = chat.iter().map(|message| message.text.len()).sum();
        Self {
            id,
            host_id,
            title,
            subtitle,
            status: TabStatus::Connecting,
            parser: Parser::new(
                NonZeroU16::new(rows).unwrap_or(NonZeroU16::MIN),
                NonZeroU16::new(cols).unwrap_or(NonZeroU16::MIN),
                SCROLLBACK_DEFAULT,
            ),
            chat,
            chat_chars,
            chat_expanded_pages: 0,
            chat_load_anchor: None,
            chat_revision: 0,
            input: String::new(),
            ime_preedit: String::new(),
            raw_mode: false,
            rich_render: true,
            shell_integration_shell: ShellKind::Bash,
            search: String::new(),
            search_open: false,
            search_case_sensitive: false,
            search_matches: Vec::new(),
            search_scan: None,
            window_cache: None,
            search_current: None,
            search_scroll: false,
            search_focus: false,
            alternate_hint: false,
            bell: false,
            cwd: None,
            key_info: None,
            key_details: None,
            metrics: MetricsState::new(),
            selection: None,
            rerun_confirm: None,
            active: false,
            window_focused: true,
            command_started: None,
            bell_since_command_start: false,
            pending_notification: None,
            last_notification: None,
            pending_export: None,
            history: CommandHistory::new(),
            completion_dismissed: false,
            events,
            osc7: Osc7Parser::new(),
            osc133: Osc133Parser::new(),
            pending_command: None,
            utf8: ansi::Utf8Sanitizer::new(),
            filter: ChatFilter::new(),
            image_textures: HashMap::new(),
            last_size: (rows, cols),
            scrollback: SCROLLBACK_DEFAULT,
            pending_resize: None,
            resize_changed_at: None,
            tmux: None,
            tmux_end_noted: false,
        }
    }

    /// Turns the tab into a `tmux -CC` control-mode view.
    ///
    /// The raw grid is shown by default because control-mode tabs have no
    /// shell prompt of their own: the grid is the active tmux pane. Normal
    /// tabs never call this and keep their previous behavior.
    pub fn enable_tmux_control(&mut self) {
        self.tmux = Some(TmuxControl::new());
        self.raw_mode = true;
        self.rich_render = false;
        self.tmux_end_noted = false;
    }

    /// Drains terminal events. Returns cwd updates reported by shell integration.
    pub fn poll_events(&mut self) -> Vec<String> {
        let mut cwds = Vec::new();
        loop {
            match self.events.try_recv() {
                Ok(TerminalEvent::Data(data)) => {
                    if self.tmux.is_some() {
                        // Control-mode lines are protocol, not screen bytes:
                        // only the active pane's `%output` reaches the grid.
                        let outputs =
                            self.tmux.as_mut().map_or_else(Vec::new, |control| control.feed(&data));
                        for output in outputs {
                            cwds.extend(self.ingest_output(&output.data));
                        }
                        if self.tmux.as_ref().is_some_and(|control| control.model().exited()) {
                            self.note_tmux_end();
                        }
                    } else {
                        cwds.extend(self.ingest_output(&data));
                    }
                }
                Ok(event) => {
                    if let Some((status, message)) = apply_lifecycle(self.status, &event) {
                        self.status = status;
                        if matches!(status, TabStatus::Closed | TabStatus::Failed) {
                            let tail = self.filter.finish();
                            self.append_terminal_text(&tail);
                            self.note_tmux_end();
                        }
                        self.push_system(message);
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if self.status.is_active() {
                        self.status = TabStatus::Closed;
                    }
                    let tail = self.filter.finish();
                    self.append_terminal_text(&tail);
                    self.note_tmux_end();
                    break;
                }
            }
        }
        cwds
    }

    /// Feeds screen bytes to the VT parser, chat transcript and shell
    /// integrations. Returns cwd updates reported by OSC 7.
    ///
    /// Control-mode tabs call this only with the active pane's `%output`, so
    /// the control-protocol lines themselves never reach the grid.
    fn ingest_output(&mut self, data: &[u8]) -> Vec<String> {
        let mut cwds = Vec::new();
        if contains_bell(data) {
            self.bell = true;
            self.bell_since_command_start = true;
        }
        let osc133 = self.osc133.feed(&String::from_utf8_lossy(data));
        self.parser.process(data);
        self.append_output(data);
        for event in osc133 {
            self.apply_osc133_event(event);
        }
        self.alternate_hint =
            alternate_hint_visible(self.parser.screen().alternate_screen(), self.raw_mode);
        if let Some(update) = self.osc7.feed(data) {
            self.cwd = Some(std::path::PathBuf::from(&update.path));
            cwds.push(update.path);
        }
        cwds
    }

    /// Reports the end of a control client exactly once.
    ///
    /// A client that never emitted a window almost always means the wrapper
    /// could not find `tmux`; the shell then exits with status 127 and the
    /// protocol produced no `%window-add`. The message is Spanish and stays in
    /// the chat so the failure is visible, not only in the PTY stream.
    fn note_tmux_end(&mut self) {
        if self.tmux.is_none() || self.tmux_end_noted {
            return;
        }
        self.tmux_end_noted = true;
        let (exited, has_windows) = self.tmux.as_ref().map_or((false, false), |control| {
            (control.model().exited(), !control.model().windows().is_empty())
        });
        if exited {
            self.push_system(t("tmux terminó."));
        } else if !has_windows {
            self.push_system(
                "No se pudo iniciar tmux. Comprueba que está instalado y disponible en PATH.",
            );
        }
    }

    fn append_output(&mut self, bytes: &[u8]) {
        let sanitized = self.utf8.push(bytes);
        let mut text =
            if sanitized.is_empty() { String::new() } else { self.filter.push(&sanitized) };
        let image = parse_inline_image(bytes);
        if image.is_none() {
            if let Some(protocol) = detect_image_protocol(bytes) {
                self.push_image_placeholder(&mut text, protocol);
            }
        }
        if !text.is_empty() {
            self.append_terminal_text(&text);
        }
        if let Some(image) = image {
            self.attach_inline_image(image);
        }
    }

    /// Attaches a decoded image to the current terminal block.
    ///
    /// A new block is opened when the last message is not terminal output, so
    /// the image stays next to the command that produced it. Attaching beyond
    /// [`MAX_INLINE_IMAGES_PER_BLOCK`] drops the image instead of growing the
    /// transcript without bound; unsupported sequences never reach this path
    /// and keep their placeholder chip.
    fn attach_inline_image(&mut self, image: InlineImage) {
        if self.chat.last().is_none_or(|last| last.role != ChatRole::Terminal) {
            let mut message = ChatMessage::terminal("");
            if let Some(command) = self.pending_command.take() {
                message.command = Some(command);
            }
            self.chat.push(message);
        }
        if let Some(last) = self.chat.last_mut() {
            if last.images.len() < MAX_INLINE_IMAGES_PER_BLOCK {
                last.images.push(image);
                self.touch_chat();
            }
        }
    }

    /// Adds a placeholder chip for an image sequence, capped per terminal block.
    ///
    /// The raw bytes still reach `vt100` untouched; only the chat transcript
    /// gets the compact placeholder. The count is read from the current block,
    /// so a new command starts a fresh budget without extra state.
    fn push_image_placeholder(&mut self, text: &mut String, protocol: ImageProtocol) {
        let existing = self
            .chat
            .last()
            .filter(|message| message.role == ChatRole::Terminal)
            .map_or(0, |message| message.text.matches(IMAGE_PLACEHOLDER_PREFIX).count());
        if existing >= MAX_IMAGE_PLACEHOLDERS_PER_BLOCK {
            return;
        }
        let Some(placeholder) = image_placeholder_for_block(existing, protocol) else {
            return;
        };
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&placeholder);
        text.push('\n');
    }

    /// Appends already-filtered chat text, merging it with the last terminal
    /// block so each submitted command keeps a single block.
    fn append_terminal_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let starts_new_block = self.chat.last().is_none_or(|last| last.role != ChatRole::Terminal);
        if starts_new_block {
            let mut message = ChatMessage::terminal(text);
            // The first output after a send belongs to that command, so the
            // block can show it in the status chip and copy it later.
            if let Some(command) = self.pending_command.take() {
                message.command = Some(command);
            }
            self.chat_chars += message.text.len();
            self.chat.push(message);
        } else if let Some(last) = self.chat.last_mut() {
            // Collapse only when the block crosses the limit for the first
            // time, so a block the user expanded stays expanded while more
            // output streams in.
            let was_long = is_long_output(&last.text);
            last.text.push_str(text);
            self.chat_chars += text.len();
            if !was_long && is_long_output(&last.text) {
                last.collapsed = true;
            }
        }
        self.trim_chat();
        self.touch_chat();
    }

    /// Marks the transcript as changed so the search/window caches rescan.
    fn touch_chat(&mut self) {
        self.chat_revision = self.chat_revision.saturating_add(1);
    }

    /// Applies an OSC 133 marker to the current Terminal block.
    ///
    /// `CommandStart` starts the duration clock and clears the bell flag so a
    /// BEL from the previous command cannot suppress this one.
    fn apply_osc133_event(&mut self, event: Osc133Event) {
        match event {
            Osc133Event::CommandStart => {
                self.command_started = Some(Instant::now());
                self.bell_since_command_start = false;
            }
            Osc133Event::CommandEnd { exit_code } => {
                apply_block_metadata(&mut self.chat, event);
                self.finish_command(exit_code);
                return;
            }
            Osc133Event::PromptStart | Osc133Event::PromptEnd => {}
        }
        apply_block_metadata(&mut self.chat, event);
    }

    /// Queues a notification for a command that just ended.
    ///
    /// Non-blocking and deduped: it never waits for the OS, a bell that already
    /// asked for attention suppresses the toast and a repeated notification is
    /// dropped. The decision itself is pure ([`should_notify`]); this method
    /// only wires it to the tab state.
    fn finish_command(&mut self, exit_code: Option<i32>) {
        let now = Instant::now();
        let duration =
            self.command_started.take().map(|start| now.saturating_duration_since(start));
        let bell = std::mem::take(&mut self.bell_since_command_start);
        if bell || !should_notify(self.active, self.window_focused, exit_code) {
            return;
        }
        let command = self
            .chat
            .iter()
            .rev()
            .find(|message| message.role == ChatRole::Terminal)
            .and_then(|message| message.command.clone());
        let notification =
            Notification::for_command(&self.title, command.as_deref(), exit_code, duration);
        let duplicate = is_duplicate_notification(
            self.last_notification.as_ref().map(|(last, at)| (last, *at)),
            &notification,
            now,
        );
        if duplicate || self.pending_notification.as_ref() == Some(&notification) {
            return;
        }
        self.pending_notification = Some(notification);
    }

    /// Records whether this tab is the one the user is looking at.
    ///
    /// `app.rs` owns the knowledge (only visible tabs are rendered), so it
    /// should call this every frame. Without the call the tab behaves as a
    /// background tab and notifies on command end.
    pub fn set_active(&mut self, active: bool) {
        self.active = active;
    }

    /// Applies the configured poll interval (ARK-306).
    pub fn set_metrics_interval(&mut self, seconds: u64) {
        self.metrics.set_interval(seconds);
    }

    /// Applies a saved host's alert thresholds (ARK-310).
    pub fn set_alert_thresholds(&mut self, thresholds: arka_domain::AlertThresholds) {
        self.metrics.set_thresholds(AlertThresholds {
            cpu_percent: f32::from(thresholds.cpu_percent()),
            memory_percent: f32::from(thresholds.ram_percent()),
            disk_percent: f32::from(thresholds.disk_percent()),
            load_per_core: f64::from(thresholds.load_multiplier()),
            cooldown: ALERT_COOLDOWN,
        });
    }

    /// Changes how many lines of terminal scrollback the raw grid keeps.
    ///
    /// The value is clamped to [`SCROLLBACK_MIN`]..=[`SCROLLBACK_MAX`] and lives
    /// only in memory (it is not persisted). `vt100` fixes the capacity when the
    /// parser is built, so the parser is recreated at the current size: changing
    /// the value — including reducing it — drops the grid contents and the
    /// scrollback history it already had. The chat transcript is untouched.
    pub fn set_scrollback(&mut self, lines: usize) {
        let lines = lines.clamp(SCROLLBACK_MIN, SCROLLBACK_MAX);
        if lines == self.scrollback {
            return;
        }
        let (rows, cols) = self.parser.screen().size();
        self.scrollback = lines;
        self.parser = Parser::new(rows, cols, lines);
        self.last_size = (rows.get(), cols.get());
        self.selection = None;
    }

    /// Current scrollback capacity of the raw grid.
    #[must_use]
    pub fn scrollback(&self) -> usize {
        self.scrollback
    }

    /// Forwards the pending PTY resize now, if any.
    ///
    /// Used by the debounce timeout and by the pointer release so dropping a
    /// window handle does not leave the remote side at an intermediate size.
    fn flush_resize(&mut self, app: &Application) {
        let Some((rows, cols)) = self.pending_resize.take() else {
            return;
        };
        self.resize_changed_at = None;
        if let Err(error) = app.dispatch(ResizeSession { session_id: self.id, cols, rows }) {
            self.push_system(format!("No se pudo redimensionar la sesión: {error}"));
        }
    }

    /// Flushes the pending resize once [`RESIZE_DEBOUNCE`] has elapsed.
    fn flush_resize_if_stable(&mut self, app: &Application) {
        if debounced_size(Instant::now(), self.pending_resize, self.resize_changed_at).is_some() {
            self.flush_resize(app);
        }
    }

    /// Takes the pending finished-command notification, if any.
    ///
    /// The caller (`app.rs`) turns it into a toast; this method never blocks
    /// and never touches the OS notification service.
    pub fn take_notification(&mut self) -> Option<Notification> {
        let notification = self.pending_notification.take()?;
        self.last_notification = Some((notification.clone(), Instant::now()));
        Some(notification)
    }

    /// Takes the pending Markdown export, if any.
    ///
    /// `app.rs` should write `content` to
    /// `<data_dir>/arka-exports/<suggested_name>` (after creating the folder).
    /// The toolbar also copies the Markdown to the clipboard so the action is
    /// useful before that wiring lands.
    pub fn take_export(&mut self) -> Option<ChatExport> {
        self.pending_export.take()
    }

    /// Markdown export of the conversation, ready for
    /// `<data_dir>/arka-exports/<suggested_name>`.
    ///
    /// The conversion is pure: it never touches the filesystem. See
    /// [`markdown_transcript`] for the exact shape.
    #[must_use]
    pub fn export_markdown(&self) -> String {
        markdown_transcript(&self.chat)
    }

    /// Copies the Markdown export and leaves it queued for the caller to save.
    fn export_to_clipboard(&mut self, ctx: &egui::Context) {
        let content = self.export_markdown();
        ctx.copy_text(content.clone());
        let timestamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
        self.pending_export =
            Some(ChatExport { suggested_name: export_file_name(&self.title, &timestamp), content });
        self.push_system(t("Conversación exportada en Markdown y copiada al portapapeles."));
    }

    /// Copies the OSC 7 / OSC 133 snippet for the selected shell.
    ///
    /// Arka never installs it: the user decides where to paste it, so the chat
    /// explains that the shell is not modified automatically.
    fn copy_shell_integration(&mut self, ctx: &egui::Context) {
        let script = shell_integration_script(self.shell_integration_shell);
        ctx.copy_text(script);
        self.push_system(format!(
            "Integración de {} copiada al portapapeles. Arka no modifica tu shell automáticamente: revisa el fragmento y pégalo en tu ~/.bashrc o ~/.zshrc.",
            self.shell_integration_shell.label()
        ));
    }

    /// Evicts the oldest blocks until the transcript fits the byte budget.
    ///
    /// `chat_chars` is a running total, so an append under the budget costs one
    /// comparison instead of a full scan. When the budget is exceeded, eviction
    /// removes up to [`CHAT_TRIM_BATCH`] messages with a single `drain(..n)`
    /// instead of one `Vec::remove(0)` per message (which would be quadratic).
    /// The last message is always kept, so a single block larger than the budget
    /// survives; the next appends keep trimming around it.
    fn trim_chat(&mut self) {
        if self.chat_chars <= CHAT_MAX_CHARS || self.chat.len() <= 1 {
            return;
        }
        let mut remove = 0;
        let mut removed_chars = 0;
        while remove < CHAT_TRIM_BATCH
            && self.chat.len() - remove > 1
            && self.chat_chars.saturating_sub(removed_chars) > CHAT_MAX_CHARS
        {
            let Some(message) = self.chat.get(remove) else {
                break;
            };
            removed_chars += message.text.len();
            remove += 1;
        }
        if remove == 0 {
            return;
        }
        self.chat.drain(..remove);
        self.chat_chars = self.chat_chars.saturating_sub(removed_chars);
    }

    fn push_system(&mut self, text: impl Into<String>) {
        let text = text.into();
        if self.chat.last().is_some_and(|last| last.role == ChatRole::System && last.text == text) {
            return;
        }
        self.chat_chars += text.len();
        self.chat.push(ChatMessage::system(text));
        self.touch_chat();
    }

    fn submit(&mut self, app: &Application) -> Result<(), String> {
        self.history.stop_browsing();
        let line = std::mem::take(&mut self.input);
        if line.trim().is_empty() {
            return Ok(());
        }
        if line.trim() == "clear" {
            self.chat.clear();
            self.chat_chars = 0;
            self.chat_expanded_pages = 0;
            self.chat_load_anchor = None;
            self.touch_chat();
        }
        self.send_command(app, &line)
    }

    /// Shared send path for the composer and the re-run button: records the
    /// command as a You block and writes it to the session. History only keeps
    /// commands that reached the session.
    fn send_command(&mut self, app: &Application, line: &str) -> Result<(), String> {
        self.filter.on_submit(line);
        self.chat_chars += line.len();
        self.chat.push(ChatMessage::user(line));
        self.touch_chat();
        let result = app
            .dispatch(WriteToSession {
                session_id: self.id,
                data: format!("{line}\r").into_bytes(),
            })
            .map_err(|error| error.to_string());
        if result.is_ok() {
            self.history.push(line);
            self.pending_command = Some(line.to_owned());
        }
        result
    }

    /// Re-runs a command taken from a previous You block.
    ///
    /// The click is ignored while the session cannot take input, and reported
    /// in the chat instead. Destructive-looking commands need a second click
    /// within [`RERUN_CONFIRM_WINDOW`]; the button itself turns into “¿Seguro?”
    /// while the guard is armed, so no modal is needed.
    fn rerun(&mut self, app: &Application, command: &str) {
        let command = command.trim();
        if command.is_empty() {
            return;
        }
        if let Some(reason) = rerun_block_reason(self.status, command) {
            self.push_system(reason);
            return;
        }
        let now = Instant::now();
        if is_destructive(command) && needs_confirmation(self.rerun_confirm.as_ref(), command, now)
        {
            self.rerun_confirm = Some(PendingRerun {
                command: command.to_owned(),
                expires: now + RERUN_CONFIRM_WINDOW,
            });
            return;
        }
        self.rerun_confirm = None;
        if let Err(error) = self.send_command(app, command) {
            self.push_system(format!("Error al reejecutar: {error}"));
        }
    }

    fn apply_chat_action(&mut self, app: &Application, action: ChatAction) {
        match action {
            ChatAction::ToggleCollapse { index } => {
                if let Some(message) = self.chat.get_mut(index) {
                    message.collapsed = !message.collapsed;
                }
            }
            ChatAction::Rerun { command } => self.rerun(app, &command),
        }
    }

    fn send_bytes(&mut self, app: &Application, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if let Err(error) =
            app.dispatch(WriteToSession { session_id: self.id, data: bytes.to_vec() })
        {
            self.push_system(format!("No se pudo enviar al terminal: {error}"));
        }
    }

    pub fn poll_metrics(&mut self, app: &Arc<Application>, ctx: &egui::Context) {
        let window_focused = ctx.input(|input| input.focused);
        self.window_focused = window_focused;
        if let Some(rx) = self.metrics.rx.take() {
            match rx.try_recv() {
                Ok(Ok(metrics)) => {
                    self.metrics.pending = false;
                    self.metrics.record(metrics);
                }
                Ok(Err(error)) => {
                    self.metrics.pending = false;
                    self.metrics.error = Some(error);
                }
                Err(TryRecvError::Empty) => {
                    self.metrics.rx = Some(rx);
                }
                Err(TryRecvError::Disconnected) => {
                    self.metrics.pending = false;
                    self.metrics.error = Some("el sondeo de métricas terminó".into());
                }
            }
        }

        if self.metrics.pending {
            ctx.request_repaint_after(Duration::from_millis(80));
            return;
        }
        // `self.active` means visible (active tab or secondary pane). Hidden or
        // unfocused tabs keep their last sample and resume on focus.
        if !self.status.is_active()
            || !should_poll(self.active, window_focused, self.metrics.is_due())
        {
            return;
        }

        let host_id = self.host_id;
        let app = Arc::clone(app);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let result =
                app.dispatch(CollectMetrics { host_id }).map_err(|error| error.to_string());
            let _ = tx.send(result);
        });
        self.metrics.rx = Some(rx);
        self.metrics.pending = true;
        self.metrics.last_poll = Some(Instant::now());
        ctx.request_repaint_after(Duration::from_millis(120));
    }

    pub fn render(
        &mut self,
        ui: &mut Ui,
        app: &Arc<Application>,
        profile: Option<&ProfileView>,
        accent: Color32,
    ) {
        // A resize observed while the user dragged is forwarded here once the
        // size has been stable for RESIZE_DEBOUNCE, even if the pointer left the
        // raw view before the deadline.
        self.flush_resize_if_stable(app);
        self.render_toolbar(ui);
        if self.tmux.is_some() {
            ui.separator();
            self.render_tmux_bar(ui, app);
        }
        ui.separator();
        self.window_focused = ui.ctx().input(|input| input.focused);
        self.alternate_hint =
            alternate_hint_visible(self.parser.screen().alternate_screen(), self.raw_mode);
        if self.raw_mode {
            self.render_raw(ui, app, accent);
        } else {
            self.render_chat(ui, app, profile, accent);
        }
    }

    /// Window bar of a `tmux -CC` tab.
    ///
    /// It only reads the model and dispatches control commands through the
    /// application; no business rule lives here. Switching updates the local
    /// model optimistically so the highlight responds immediately, while the
    /// `select-window` command asks tmux to do the same.
    fn render_tmux_bar(&mut self, ui: &mut Ui, app: &Arc<Application>) {
        let Some(control) = self.tmux.as_ref() else {
            return;
        };
        let windows: Vec<(u32, String)> = control
            .model()
            .windows()
            .iter()
            .map(|window| (window.id, window.name.clone()))
            .collect();
        let active = control.model().active_window();
        let exited = control.model().exited();
        let mut select = None;
        let mut command = None;
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(t("tmux")).small().strong().color(theme::amber()));
            if exited {
                ui.label(RichText::new(t("cliente terminado")).small().color(theme::muted()));
            } else if windows.is_empty() {
                ui.label(RichText::new(t("iniciando…")).small().color(theme::muted()));
            }
            for (id, name) in &windows {
                if ui
                    .selectable_label(active == Some(*id), format!("{name} @{id}"))
                    .on_hover_text(t("Cambiar a esta ventana (select-window)"))
                    .clicked()
                    && active != Some(*id)
                {
                    select = Some(*id);
                }
            }
            if !exited {
                if ui.small_button(t("+")).on_hover_text(t("Nueva ventana (new-window)")).clicked()
                {
                    command = Some(tmux::NEW_WINDOW_COMMAND.to_owned());
                }
                if ui
                    .small_button("x")
                    .on_hover_text(t("Cerrar la ventana activa (kill-window)"))
                    .clicked()
                {
                    command = Some(tmux::KILL_WINDOW_COMMAND.to_owned());
                }
            }
            ui.label(
                RichText::new(t("el teclado no se reenvía al panel")).small().color(theme::muted()),
            );
        });
        if let Some(id) = select {
            if let Some(control) = self.tmux.as_mut() {
                control.model_mut().select(id);
            }
            command = Some(tmux::select_window_command(id));
        }
        let Some(command) = command else {
            return;
        };
        if let Err(error) =
            app.dispatch(WriteToSession { session_id: self.id, data: command.into_bytes() })
        {
            self.push_system(format!("No se pudo enviar el comando a tmux: {error}"));
        }
    }

    fn render_toolbar(&mut self, ui: &mut Ui) {
        // Wrapped on purpose: the terminal can be narrow (split panes, sidebar
        // and metrics visible at once) and an unwrapped row used to paint over
        // the neighbouring panels.
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(t("●")).size(10.0).color(self.status.color()));
            ui.label(RichText::new(&self.title).strong());
            ui.label(RichText::new(&self.subtitle).small().color(theme::muted()));
            if let Some(cwd) = &self.cwd {
                theme::chip(ui, &cwd.display().to_string(), theme::muted());
            }
            self.render_key_chip(ui);
            ui.separator();
            if ui.selectable_label(!self.raw_mode, t("Chat")).clicked() {
                self.raw_mode = false;
            }
            if ui.selectable_label(self.raw_mode, t("Terminal")).clicked() {
                self.raw_mode = true;
            }
            let mut scrollback = self.scrollback();
            let selector = egui::ComboBox::from_id_salt(("scrollback", self.id))
                .selected_text(format!("{} {}", t("Historial"), scrollback_label(scrollback)))
                .show_ui(ui, |ui| {
                    for option in SCROLLBACK_OPTIONS {
                        ui.selectable_value(&mut scrollback, option, scrollback_label(option));
                    }
                });
            selector.response.on_hover_text(
                "Líneas de scrollback del terminal. Reducirlo descarta el historial guardado.",
            );
            if scrollback != self.scrollback {
                self.set_scrollback(scrollback);
            }
            ui.label(RichText::new(self.status.label()).small().color(self.status.color()));
            if !self.raw_mode {
                ui.separator();
                if ui
                    .selectable_label(self.search_open, t("Buscar"))
                    .on_hover_text(t("Buscar en la conversación (Ctrl+F)"))
                    .clicked()
                {
                    if self.search_open {
                        self.close_search();
                    } else {
                        self.open_search();
                    }
                }
                if ui.small_button(t("Copiar todo")).clicked() {
                    ui.ctx().copy_text(transcript(&self.chat));
                }
                if ui
                    .small_button(t("Exportar"))
                    .on_hover_text(t("Copiar la conversación en Markdown"))
                    .clicked()
                {
                    self.export_to_clipboard(ui.ctx());
                }
                if ui
                    .selectable_label(self.rich_render, t("Render enriquecido"))
                    .on_hover_text("Colorea rutas, errores y avisos; el texto copiado no cambia")
                    .clicked()
                {
                    self.rich_render = !self.rich_render;
                }
                let mut shell = self.shell_integration_shell;
                egui::ComboBox::from_id_salt(("shell_integration", self.id))
                    .selected_text(shell.label())
                    .width(64.0)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut shell, ShellKind::Bash, ShellKind::Bash.label());
                        ui.selectable_value(&mut shell, ShellKind::Zsh, ShellKind::Zsh.label());
                    });
                self.shell_integration_shell = shell;
                if ui
                    .small_button(t("Integración de shell"))
                    .on_hover_text(
                        "Copia un fragmento para bash/zsh con OSC 7 y OSC 133. Arka no modifica tu shell automáticamente.",
                    )
                    .clicked()
                {
                    self.copy_shell_integration(ui.ctx());
                }
            }
        });
        if !self.raw_mode && ui.input_mut(|input| input.consume_key(Modifiers::CTRL, Key::F)) {
            self.open_search();
        }
    }

    fn open_search(&mut self) {
        self.search_open = true;
        self.search_focus = true;
        self.raw_mode = false;
    }

    fn close_search(&mut self) {
        self.search_open = false;
        self.search.clear();
        self.clear_search_results();
        self.search_scroll = false;
    }

    /// Drops the cached transcript scan so the next frame recomputes it.
    fn clear_search_results(&mut self) {
        self.search_matches.clear();
        self.search_current = None;
        self.search_scan = None;
    }

    /// Recomputes the matches of the current query when its key changed.
    ///
    /// The transcript is only rescanned when the chat revision, its size, the
    /// query or the case sensitivity changed; the steady-state frame is one
    /// comparison instead of walking every message. Scanning stops at
    /// [`MAX_SEARCH_MATCHES`]. `search_current` is preserved by value (not by
    /// index) so incoming output does not move the selection under the user; if
    /// the active match disappears the first one becomes active.
    fn refresh_search(&mut self) {
        if !self.search_open || self.search.trim().is_empty() {
            self.clear_search_results();
            return;
        }
        let key = ChatScanKey::new(
            self.chat_revision,
            self.chat.len(),
            self.chat_chars,
            &self.search,
            self.search_case_sensitive,
        );
        if self.search_scan.as_ref() == Some(&key) {
            return;
        }
        let previous =
            self.search_current.and_then(|index| self.search_matches.get(index)).copied();
        let matches = find_matches(&self.chat, &self.search, self.search_case_sensitive);
        let current = match previous {
            Some(previous) => matches
                .iter()
                .position(|candidate| *candidate == previous)
                .or_else(|| (!matches.is_empty()).then_some(0)),
            None => (!matches.is_empty()).then_some(0),
        };
        if current != self.search_current {
            self.search_scroll = true;
        }
        self.search_matches = matches;
        self.search_current = current;
        self.search_scan = Some(key);
    }

    fn current_match(&self) -> Option<SearchMatch> {
        self.search_current.and_then(|index| self.search_matches.get(index)).copied()
    }

    /// Grows the visible chat window until `message` is inside it.
    ///
    /// Search may land on a message older than the current page; revealing the
    /// exact page that contains it keeps the highlight reachable without
    /// rendering the whole transcript.
    fn expand_chat_window_to(&mut self, message: usize) {
        let range = visible_range(self.chat.len(), CHAT_WINDOW_MESSAGES, self.chat_expanded_pages);
        if message >= range.start {
            return;
        }
        let hidden = range.start - message;
        let pages = hidden.div_ceil(CHAT_WINDOW_MESSAGES);
        self.chat_expanded_pages = self.chat_expanded_pages.saturating_add(pages);
    }

    /// Subtle trust chip with the accepted host key, plus a tooltip that lists
    /// every recorded fingerprint. Drawn next to the cwd so it never pushes the
    /// session title.
    fn render_key_chip(&self, ui: &mut Ui) {
        let Some(info) = self.key_info.as_deref() else {
            return;
        };
        let color = theme::green();
        let response = egui::Frame::new()
            .fill(Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 30))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::symmetric(7, 2))
            .show(ui, |ui| {
                ui.label(RichText::new(info).size(10.5).color(color));
            })
            .response;
        if let Some(details) = self.key_details.as_deref() {
            response.on_hover_text(details);
        }
    }

    fn render_chat(
        &mut self,
        ui: &mut Ui,
        app: &Arc<Application>,
        profile: Option<&ProfileView>,
        accent: Color32,
    ) {
        self.render_alternate_hint(ui);
        self.refresh_search();
        self.render_search(ui);
        let active = self.current_match();
        let active_message = active.map(|found| found.message);
        // A match in hidden history must be laid out before it can be scrolled
        // to, so the window grows until it contains the active match.
        if let Some(message) = active_message {
            self.expand_chat_window_to(message);
        }
        let scroll_requested = std::mem::take(&mut self.search_scroll);
        let now = Instant::now();
        if self.rerun_confirm.as_ref().is_some_and(|pending| now > pending.expires) {
            self.rerun_confirm = None;
        }
        if let Some(pending) = &self.rerun_confirm {
            // The button reverts to “Reejecutar” when the guard expires.
            ui.ctx().request_repaint_after(pending.expires.saturating_duration_since(now));
        }
        let pending = self.rerun_confirm.as_ref().map(|pending| pending.command.as_str());
        let rich = self.rich_render;
        // Reserve the composer and, when shown, the suggestion strip above it;
        // otherwise the strip pushes the input below the window.
        let suggestions_height =
            if !self.completion_dismissed && suggestions_visible(&self.input) { 44.0 } else { 0.0 };
        let height = (ui.available_height() - 52.0 - suggestions_height).max(120.0);
        let range = visible_range(self.chat.len(), CHAT_WINDOW_MESSAGES, self.chat_expanded_pages);
        let visible = &self.chat[range.clone()];
        // The texture cache is taken out of `self` so the chat closure can pass
        // it as `&mut` while `visible` keeps borrowing `self.chat`.
        let mut textures = std::mem::take(&mut self.image_textures);
        // Reuse the per-message counts while the transcript, the window and the
        // query are unchanged; only «Cargar anteriores», new output or a query
        // edit recompute them.
        let scan = ChatScanKey::new(
            self.chat_revision,
            self.chat.len(),
            self.chat_chars,
            &self.search,
            self.search_case_sensitive,
        );
        let cache_current = self.window_cache.as_ref().is_some_and(|cache| {
            cache.scan == scan
                && cache.expanded_pages == self.chat_expanded_pages
                && cache.counts.len() == visible.len()
        });
        if !cache_current {
            let counts = window_match_counts(&self.search_matches, &range, visible.len());
            self.window_cache =
                Some(WindowCache { scan, expanded_pages: self.chat_expanded_pages, counts });
        }
        let match_counts =
            self.window_cache.as_ref().map_or(&[][..], |cache| cache.counts.as_slice());
        let load_anchor = self.chat_load_anchor;
        let mut load_older = false;
        let mut anchor_revealed = false;
        let mut actions = Vec::new();
        egui::ScrollArea::vertical()
            .id_salt(("chat", self.id))
            .max_height(height)
            .auto_shrink([false, false])
            // Sticking to the bottom would fight scrolling to an older match.
            .stick_to_bottom(active.is_none())
            .show(ui, |ui| {
                ui.add_space(6.0);
                if range.start > 0 {
                    ui.horizontal(|ui| {
                        let page = range.start.min(CHAT_WINDOW_MESSAGES);
                        if ui
                            .small_button(format!("Cargar {page} anteriores"))
                            .on_hover_text(t("Muestra la página anterior del historial"))
                            .clicked()
                        {
                            load_older = true;
                        }
                        ui.label(
                            RichText::new(format!("{} mensajes anteriores ocultos", range.start))
                                .small()
                                .color(theme::muted()),
                        );
                    });
                }
                for (offset, message) in visible.iter().enumerate() {
                    let index = range.start + offset;
                    let message_matches = match_counts.get(offset).copied().unwrap_or(0);
                    let highlighted = active
                        .filter(|found| found.message == index)
                        .map(|found| (found.start, found.end));
                    let rendered = ui.scope(|ui| {
                        render_message(
                            ui,
                            message,
                            index,
                            profile,
                            accent,
                            pending,
                            highlighted,
                            message_matches,
                            rich,
                            &mut textures,
                        )
                    });
                    if let Some(action) = rendered.inner {
                        actions.push(action);
                    }
                    if load_anchor == Some(index) {
                        rendered.response.scroll_to_me(Some(Align::TOP));
                        anchor_revealed = true;
                    }
                    if scroll_requested && active_message == Some(index) {
                        rendered.response.scroll_to_me(Some(Align::Center));
                    }
                }
                ui.add_space(6.0);
            });
        self.image_textures = textures;
        if load_older {
            // The newly revealed page sits above the old top: remember the old
            // start so the next frame keeps the reader on the same message.
            self.chat_load_anchor = Some(range.start);
            self.chat_expanded_pages = self.chat_expanded_pages.saturating_add(1);
        } else if anchor_revealed {
            self.chat_load_anchor = None;
        }
        for action in actions {
            self.apply_chat_action(app, action);
        }

        ui.separator();
        self.render_completions(ui);
        ui.horizontal(|ui| {
            let (url, initials) = match profile {
                Some(profile) => (profile.avatar_url.as_deref(), profile.initials.as_str()),
                None => (None, "Tú"),
            };
            theme::avatar(ui, url, initials, accent, 28.0);
            let width = (ui.available_width() - 92.0).max(120.0);
            let response = ui.add_sized(
                [width, 30.0],
                egui::TextEdit::singleline(&mut self.input)
                    .hint_text("Escribe un comando y pulsa Enter…")
                    // Keep arrows, Tab and Escape for the composer while it has
                    // focus: Up/Down browse history, Tab completes, Escape
                    // closes suggestions or restores the draft.
                    .event_filter(EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: true,
                    }),
            );
            if response.changed() {
                self.completion_dismissed = false;
            }
            let focused = response.has_focus() && !self.raw_mode;
            if focused {
                let up = ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::ArrowUp));
                let down = ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::ArrowDown));
                if up {
                    if let Some(entry) = self.history.previous(&self.input) {
                        self.input = entry;
                        self.completion_dismissed = true;
                    }
                } else if down {
                    if let Some(entry) = self.history.next() {
                        self.input = entry;
                        self.completion_dismissed = true;
                    }
                }
                if ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
                    if let Some(draft) = self.history.cancel() {
                        self.input = draft;
                    }
                    self.completion_dismissed = true;
                }
                if !self.completion_dismissed
                    && ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Tab))
                {
                    if let Some(first) = self.composer_suggestions().first() {
                        self.input = first.clone();
                        self.completion_dismissed = true;
                    }
                }
            }
            let submit = ui.add_sized([76.0, 30.0], egui::Button::new(t("Enviar"))).clicked();
            let enter = response.has_focus() && ui.input(|input| input.key_pressed(Key::Enter));
            if submit || enter {
                if let Err(error) = self.submit(app) {
                    self.push_system(format!("Error al enviar: {error}"));
                }
                response.request_focus();
            }
        });
    }

    /// Suggestions for the current composer text, honoring the dismissal flag.
    fn composer_suggestions(&self) -> Vec<String> {
        if self.completion_dismissed || !suggestions_visible(&self.input) {
            return Vec::new();
        }
        let candidates = completion_candidates(self.history.entries());
        complete(&self.input, &candidates, MAX_SUGGESTIONS)
    }

    /// Compact suggestion strip shown above the composer. Clicking a chip
    /// fills the composer; Tab does the same with the first suggestion.
    fn render_completions(&mut self, ui: &mut Ui) {
        let suggestions = self.composer_suggestions();
        if suggestions.is_empty() {
            return;
        }
        let mut picked = None;
        egui::Frame::new()
            .fill(theme::card())
            .corner_radius(8)
            .inner_margin(egui::Margin::symmetric(6, 4))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(t("Sugerencias")).small().color(theme::muted()));
                    for suggestion in &suggestions {
                        if ui
                            .small_button(RichText::new(suggestion).monospace())
                            .on_hover_text(t("Tab para completar"))
                            .clicked()
                        {
                            picked = Some(suggestion.clone());
                        }
                    }
                });
            });
        if let Some(suggestion) = picked {
            self.input = suggestion;
            self.completion_dismissed = true;
        }
        ui.add_space(4.0);
    }

    fn render_search(&mut self, ui: &mut Ui) {
        if !self.search_open {
            return;
        }
        let mut previous = false;
        let mut next = false;
        let mut clear = false;
        let mut close = false;
        egui::Frame::new().fill(theme::card()).corner_radius(8).inner_margin(6).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(t("Buscar")).small().color(theme::muted()));
                let width = (ui.available_width() - 330.0).max(110.0);
                let response = ui.add_sized(
                    [width, 24.0],
                    egui::TextEdit::singleline(&mut self.search)
                        .hint_text("Buscar en la conversación…"),
                );
                if std::mem::take(&mut self.search_focus) {
                    response.request_focus();
                }
                ui.checkbox(&mut self.search_case_sensitive, t("Mayúsculas"))
                    .on_hover_text(t("Distinguir mayúsculas y minúsculas"));
                let status = if self.search.trim().is_empty() {
                    "escribe para buscar".to_owned()
                } else {
                    search_status(self.search_current.unwrap_or(0), self.search_matches.len())
                };
                ui.label(RichText::new(status).small().color(theme::muted()));
                previous = ui.small_button(t("Anterior")).clicked();
                next = ui.small_button(t("Siguiente")).clicked();
                clear = ui.small_button(t("Limpiar")).clicked();
                close = ui.small_button(t("Cerrar")).clicked();
                if response.has_focus()
                    && ui.input(|input| input.key_pressed(Key::Enter))
                    && ui.input(|input| input.modifiers.shift)
                {
                    previous = true;
                } else if response.has_focus() && ui.input(|input| input.key_pressed(Key::Enter)) {
                    next = true;
                }
            });
        });
        ui.add_space(4.0);
        if clear {
            self.search.clear();
            self.search_matches.clear();
            self.search_current = None;
        }
        if next || previous {
            if let Some(index) = stepped_match(self.search_current, self.search_matches.len(), next)
            {
                self.search_current = Some(index);
                self.search_scroll = true;
            }
        }
        if close || ui.input(|input| input.key_pressed(Key::Escape)) {
            self.close_search();
        }
    }

    fn render_alternate_hint(&mut self, ui: &mut Ui) {
        if !self.alternate_hint {
            return;
        }
        egui::Frame::new()
            .fill(Color32::from_rgba_unmultiplied(
                theme::amber().r(),
                theme::amber().g(),
                theme::amber().b(),
                30,
            ))
            .corner_radius(8)
            .inner_margin(8)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(t("Aplicación de pantalla completa detectada"))
                            .small()
                            .color(theme::amber()),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button(t("Usar terminal real")).clicked() {
                            self.raw_mode = true;
                            self.alternate_hint = false;
                        }
                    });
                });
            });
        ui.add_space(6.0);
    }

    fn render_raw(&mut self, ui: &mut Ui, app: &Arc<Application>, accent: Color32) {
        let font = FontId::monospace(14.0);
        let char_width = ui.ctx().fonts_mut(|fonts| fonts.glyph_width(&font, 'M')).max(1.0);
        let row_height = ui.ctx().fonts_mut(|fonts| fonts.row_height(&font)).max(1.0);
        let available = ui.available_size();
        let cols = (((available.x - 10.0) / char_width).floor() as u16).max(20);
        let rows = (((available.y - 10.0) / row_height).floor() as u16).max(6);

        if (rows, cols) != self.last_size {
            self.parser.set_size(
                NonZeroU16::new(rows).unwrap_or(NonZeroU16::MIN),
                NonZeroU16::new(cols).unwrap_or(NonZeroU16::MIN),
            );
            self.last_size = (rows, cols);
            // The local grid follows every pixel for an accurate preview, but
            // the PTY only learns the final size once it stops changing.
            self.pending_resize = Some((rows, cols));
            self.resize_changed_at = Some(Instant::now());
            ui.ctx().request_repaint_after(RESIZE_DEBOUNCE);
        }

        let (rect, response) = ui.allocate_exact_size(available, Sense::click_and_drag());
        if ui.input(|input| input.pointer.any_released()) {
            self.flush_resize(app);
        }
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, CornerRadius::same(6), theme::term_bg());
        let origin = rect.min + Vec2::new(4.0, 4.0);
        let grid_rect = Rect::from_min_size(
            origin,
            Vec2::new(f32::from(cols) * char_width, f32::from(rows) * row_height),
        );
        self.update_selection(ui.ctx(), &response, grid_rect, char_width, row_height);

        let (cursor_row, cursor_col, cursor_visible) = {
            let screen = self.parser.screen();
            for row in 0..rows {
                let y = origin.y + f32::from(row) * row_height;
                let mut run = String::new();
                let mut run_start = 0u16;
                let mut run_fg = theme::term_fg();
                for col in 0..cols {
                    let Some(cell) = screen.cell(row, col) else {
                        continue;
                    };
                    if cell.is_wide_continuation() {
                        continue;
                    }
                    let mut foreground = vt_color(cell.fgcolor(), theme::term_fg());
                    let mut background = vt_color(cell.bgcolor(), theme::term_bg());
                    if cell.inverse() {
                        std::mem::swap(&mut foreground, &mut background);
                    }
                    if background != theme::term_bg() {
                        let cell_rect = Rect::from_min_size(
                            Pos2::new(origin.x + f32::from(col) * char_width, y),
                            Vec2::new(char_width, row_height),
                        );
                        painter.rect_filled(cell_rect, CornerRadius::same(0), background);
                    }
                    if foreground != run_fg {
                        if !run.is_empty() {
                            painter.text(
                                Pos2::new(origin.x + f32::from(run_start) * char_width, y),
                                Align2::LEFT_TOP,
                                &run,
                                font.clone(),
                                run_fg,
                            );
                        }
                        run.clear();
                        run_start = col;
                        run_fg = foreground;
                    }
                    let contents = cell.contents();
                    if contents.is_empty() {
                        run.push(' ');
                    } else {
                        run.push_str(contents);
                    }
                }
                if !run.is_empty() {
                    painter.text(
                        Pos2::new(origin.x + f32::from(run_start) * char_width, y),
                        Align2::LEFT_TOP,
                        &run,
                        font.clone(),
                        run_fg,
                    );
                }
            }
            let (row, col) = screen.cursor_position();
            (row, col, !screen.hide_cursor())
        };

        if let Some(selection) = self.selection {
            let highlight = Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 70);
            let (start, end) = ordered_corners(selection.anchor, selection.end);
            let last_col = cols.saturating_sub(1);
            for row in start.0..=end.0.min(rows.saturating_sub(1)) {
                let from = if row == start.0 { start.1 } else { 0 }.min(last_col);
                let to = if row == end.0 { end.1 } else { last_col }.min(last_col);
                if from > to {
                    continue;
                }
                let cell_rect = Rect::from_min_size(
                    Pos2::new(
                        origin.x + f32::from(from) * char_width,
                        origin.y + f32::from(row) * row_height,
                    ),
                    Vec2::new(f32::from(to - from + 1) * char_width, row_height),
                );
                painter.rect_filled(cell_rect, CornerRadius::same(0), highlight);
            }
        }

        if cursor_visible && response.has_focus() {
            let cursor = Rect::from_min_size(
                Pos2::new(
                    origin.x + f32::from(cursor_col) * char_width,
                    origin.y + f32::from(cursor_row) * row_height,
                ),
                Vec2::new(char_width, row_height),
            );
            painter.rect_filled(
                cursor,
                CornerRadius::same(2),
                Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 170),
            );
        }

        if !self.ime_preedit.is_empty() && response.has_focus() {
            // Composition preview: visible at the cursor but never forwarded to
            // the PTY. It disappears as soon as the IME commits or cancels.
            let position = Pos2::new(
                origin.x + f32::from(cursor_col) * char_width,
                origin.y + f32::from(cursor_row) * row_height,
            );
            let width = (char_width * self.ime_preedit.chars().count() as f32).max(char_width);
            painter.rect_filled(
                Rect::from_min_size(position, Vec2::new(width, row_height)),
                CornerRadius::same(2),
                Color32::from_rgba_unmultiplied(
                    theme::amber().r(),
                    theme::amber().g(),
                    theme::amber().b(),
                    45,
                ),
            );
            painter.text(
                position,
                Align2::LEFT_TOP,
                &self.ime_preedit,
                font.clone(),
                theme::amber(),
            );
        }

        // In tmux control mode the keyboard belongs to the tmux client;
        // window actions are buttons, not raw key bytes.
        if response.has_focus() && self.tmux.is_none() {
            let application_cursor = self.parser.screen().application_cursor();
            let events = ui.input(|input| input.events.clone());
            for event in events {
                // IME: winit only delivers these events when the platform's
                // text input is enabled (on Wayland/X11 that means the desktop
                // IME, e.g. fcitx/ibus, is running).
                if let Event::Ime(ime) = &event {
                    match ime {
                        ImeEvent::Preedit { text, .. } => {
                            self.ime_preedit = text.clone();
                            continue;
                        }
                        ImeEvent::Commit(_) => {}
                        _ => {
                            // Disabled/cancel variants: drop the preview.
                            self.ime_preedit.clear();
                            continue;
                        }
                    }
                }
                if let Some(bytes) = ime_bytes(&event) {
                    self.ime_preedit.clear();
                    self.send_bytes(app, &bytes);
                    continue;
                }
                match event {
                    Event::Text(text) => {
                        // While composing, the IME owns the text; do not leak the
                        // preview through the plain text event.
                        if self.ime_preedit.is_empty() {
                            self.send_bytes(app, text.as_bytes());
                        }
                    }
                    Event::Paste(text) => self.send_bytes(app, text.as_bytes()),
                    Event::Key { key, pressed: true, modifiers, .. } => {
                        if key_is_blocked_by_composition(key, &self.ime_preedit) {
                            continue;
                        }
                        if let Some(bytes) = key_bytes(key, modifiers, application_cursor) {
                            self.send_bytes(app, &bytes);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// Applies mouse gestures to the raw-grid selection and copies on release.
    ///
    /// - A plain click only focuses the terminal and clears any previous
    ///   highlight.
    /// - A double click selects the whole word under the pointer and copies it;
    ///   the highlight stays visible until the next gesture.
    /// - Shift+click and shift+drag extend the current selection from its
    ///   existing anchor instead of starting a new one.
    /// - A plain drag starts a new selection and extends it to the cell under
    ///   the pointer (clamped to the grid). On release the selected text is
    ///   copied to the system clipboard.
    fn update_selection(
        &mut self,
        ctx: &egui::Context,
        response: &egui::Response,
        grid_rect: Rect,
        char_width: f32,
        row_height: f32,
    ) {
        let pointer_cell = response
            .interact_pointer_pos()
            .map(|pos| cell_at(pos, grid_rect, char_width, row_height));
        let shift = ctx.input(|input| input.modifiers.shift);

        // Double click wins over `clicked`, which may also fire on release.
        if response.double_clicked() {
            if let Some((row, col)) = pointer_cell {
                if let Some(((start_row, start_col), (end_row, end_col))) =
                    word_range(self.parser.screen(), row, col)
                {
                    let selection = Selection {
                        anchor: (start_row, start_col),
                        end: (end_row, end_col),
                        selecting: false,
                    };
                    self.selection = Some(selection);
                    let text = selected_text(self.parser.screen(), selection.anchor, selection.end);
                    if !text.is_empty() {
                        ctx.copy_text(text);
                    }
                }
            }
            response.request_focus();
            return;
        }

        if response.clicked() {
            if shift {
                if let (Some(cell), Some(selection)) = (pointer_cell, self.selection) {
                    let anchor = selection.anchor;
                    self.selection = Some(Selection { anchor, end: cell, selecting: false });
                    let text = selected_text(self.parser.screen(), anchor, cell);
                    if !text.is_empty() {
                        ctx.copy_text(text);
                    }
                    response.request_focus();
                    return;
                }
            }
            self.selection = None;
            response.request_focus();
            return;
        }

        if response.drag_started() {
            if let Some(cell) = pointer_cell {
                let anchor = drag_anchor(self.selection, cell, shift);
                self.selection = Some(Selection { anchor, end: cell, selecting: true });
            }
            response.request_focus();
        } else if response.dragged() {
            if let Some(cell) = pointer_cell {
                match self.selection.as_mut() {
                    Some(selection) => selection.end = cell,
                    None => {
                        self.selection =
                            Some(Selection { anchor: cell, end: cell, selecting: true });
                    }
                }
            }
        }

        if response.drag_stopped() {
            if let Some(mut selection) = self.selection {
                if selection.selecting {
                    selection.selecting = false;
                    self.selection = Some(selection);
                    let text = selected_text(self.parser.screen(), selection.anchor, selection.end);
                    if !text.is_empty() {
                        ctx.copy_text(text);
                    }
                }
            }
        }
    }

    pub fn render_metrics(&mut self, ui: &mut Ui, accent: Color32) {
        let mut export = false;
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(t("MÉTRICAS")).small().color(theme::muted()));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.metrics.latest.is_some() && ui.small_button(t("Exportar")).clicked() {
                    export = true;
                }
                ui.label(RichText::new(t("cada 2 s")).small().color(theme::muted()));
            });
        });
        ui.label(RichText::new(&self.title).strong().size(17.0));
        ui.label(RichText::new(&self.subtitle).small().color(theme::muted()));
        ui.add_space(8.0);
        if export {
            let csv = metrics_csv(&self.metrics.samples);
            let rows = csv.lines().count().saturating_sub(1);
            ui.ctx().copy_text(csv);
            self.push_system(format!("Métricas exportadas al portapapeles ({rows} muestras)."));
        }

        if let Some(error) = &self.metrics.error {
            egui::Frame::new()
                .fill(Color32::from_rgba_unmultiplied(
                    theme::red().r(),
                    theme::red().g(),
                    theme::red().b(),
                    28,
                ))
                .corner_radius(8)
                .inner_margin(8)
                .show(ui, |ui| {
                    ui.label(RichText::new(error).small().color(theme::red()));
                    ui.label(
                        RichText::new(probe_error_hint(classify_probe_error(error)))
                            .small()
                            .color(theme::muted()),
                    );
                });
            ui.add_space(6.0);
        }

        if let Some((alert, born)) = &self.metrics.last_alert {
            if born.elapsed() < ALERT_COOLDOWN {
                egui::Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(
                        theme::amber().r(),
                        theme::amber().g(),
                        theme::amber().b(),
                        30,
                    ))
                    .corner_radius(8)
                    .inner_margin(8)
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(format!(
                                "Alerta · {} · {}",
                                alert.label(),
                                alert.message
                            ))
                            .small()
                            .color(theme::amber()),
                        );
                    });
                ui.add_space(6.0);
            }
        }

        if let Some(metrics) = self.metrics.latest.as_ref() {
            if let Some(container) = metrics.container() {
                let detail = match (
                    metrics.container_memory_used_bytes(),
                    metrics.container_memory_total_bytes(),
                ) {
                    (Some(used), Some(total)) => {
                        format!(
                            "{} / {} de cgroup",
                            human_bytes_short(used),
                            human_bytes_short(total)
                        )
                    }
                    _ => "límites del contenedor".to_string(),
                };
                egui::Frame::new().fill(theme::card()).corner_radius(8).inner_margin(8).show(
                    ui,
                    |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(t("CONTENEDOR")).small().color(theme::muted()));
                            ui.label(RichText::new(container).strong().small());
                        });
                        ui.label(RichText::new(detail).small().color(theme::muted()));
                    },
                );
                ui.add_space(6.0);
            }

            metric_card(
                ui,
                "CPU",
                &format!("{:.0}%", metrics.cpu_percent()),
                "uso de procesador",
                theme::load_color(metrics.cpu_percent()),
            );
            ui.add(
                egui::ProgressBar::new(metrics.cpu_percent() / 100.0)
                    .desired_width(ui.available_width())
                    .text(format!("{:.1}%", metrics.cpu_percent())),
            );
            ui.add_space(6.0);

            if !metrics.per_core_cpu().is_empty() {
                core_grid(ui, metrics.per_core_cpu());
                ui.add_space(6.0);
            }

            if let Some(percent) = metrics.gpu_percent() {
                let detail =
                    match (metrics.gpu_memory_used_human(), metrics.gpu_memory_total_human()) {
                        (Some(used), Some(total)) => format!("{used} / {total}"),
                        _ => "sin memoria reportada".to_string(),
                    };
                metric_card(
                    ui,
                    "GPU",
                    &format!("{percent:.0}%"),
                    &detail,
                    theme::load_color(percent),
                );
                ui.add(
                    egui::ProgressBar::new(percent / 100.0)
                        .desired_width(ui.available_width())
                        .text(format!("{percent:.0}%")),
                );
                ui.add_space(6.0);
            }

            metric_card(
                ui,
                "RAM",
                &format!("{} / {}", metrics.memory_used_human(), metrics.memory_total_human()),
                &format!("{:.0}% en uso", metrics.memory_percent()),
                theme::load_color(metrics.memory_percent()),
            );
            ui.add(
                egui::ProgressBar::new(metrics.memory_percent() / 100.0)
                    .desired_width(ui.available_width())
                    .text(format!("{:.0}%", metrics.memory_percent())),
            );
            ui.add_space(6.0);

            if let (Some(used), Some(total)) =
                (metrics.disk_used_human(), metrics.disk_total_human())
            {
                let percent = metrics.disk_percent().unwrap_or(0.0);
                metric_card(
                    ui,
                    "DISCO /",
                    &format!("{used} / {total}"),
                    &format!("{percent:.0}% usado"),
                    theme::load_color(percent),
                );
                ui.add(
                    egui::ProgressBar::new(percent / 100.0)
                        .desired_width(ui.available_width())
                        .text(format!("{percent:.0}%")),
                );
                ui.add_space(6.0);
            }

            latency_card(ui, metrics.latency_ms());
            ui.add_space(6.0);

            if let Some(load) = metrics.load_average() {
                egui::Frame::new().fill(theme::card()).corner_radius(10).inner_margin(10).show(
                    ui,
                    |ui| {
                        ui.label(RichText::new(t("CARGA MEDIA")).small().color(theme::muted()));
                        ui.horizontal(|ui| {
                            for (label, value) in
                                [("1m", load[0]), ("5m", load[1]), ("15m", load[2])]
                            {
                                ui.vertical(|ui| {
                                    ui.label(RichText::new(label).small().color(theme::muted()));
                                    ui.label(
                                        RichText::new(format!("{value:.2}")).strong().size(16.0),
                                    );
                                });
                                ui.add_space(8.0);
                            }
                        });
                    },
                );
                ui.add_space(6.0);
            }

            let rx_rate = metrics.network_rx_rate_human();
            let tx_rate = metrics.network_tx_rate_human();
            let read_rate = metrics.disk_read_rate_human();
            let write_rate = metrics.disk_write_rate_human();
            let rx_total = metrics.network_rx_human();
            let tx_total = metrics.network_tx_human();
            let has_rates = rx_rate.is_some()
                || tx_rate.is_some()
                || read_rate.is_some()
                || write_rate.is_some();
            if has_rates || (rx_total.is_some() && tx_total.is_some()) {
                egui::Frame::new().fill(theme::card()).corner_radius(10).inner_margin(10).show(
                    ui,
                    |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(t("RED")).small().color(theme::muted()));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if has_rates {
                                    ui.label(
                                        RichText::new(t("ahora")).small().color(theme::muted()),
                                    );
                                }
                            });
                        });
                        if has_rates {
                            ui.horizontal(|ui| {
                                for (label, value) in [("RX/s", rx_rate), ("TX/s", tx_rate)] {
                                    if let Some(value) = value {
                                        rate_cell(ui, label, &value);
                                    }
                                }
                            });
                            if read_rate.is_some() || write_rate.is_some() {
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    for (label, value) in
                                        [("LECTURA/s", read_rate), ("ESCRITURA/s", write_rate)]
                                    {
                                        if let Some(value) = value {
                                            rate_cell(ui, label, &value);
                                        }
                                    }
                                });
                            }
                        }
                        if let (Some(rx), Some(tx)) = (rx_total, tx_total) {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(format!("Desde el arranque: RX {rx} · TX {tx}"))
                                    .small()
                                    .color(theme::muted()),
                            );
                        }
                    },
                );
                ui.add_space(6.0);
            }

            if !metrics.top_processes().is_empty() {
                top_processes_card(ui, metrics.top_processes());
                ui.add_space(6.0);
            }

            egui::Frame::new().fill(theme::card()).corner_radius(10).inner_margin(10).show(
                ui,
                |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(t("UPTIME")).small().color(theme::muted()));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(RichText::new(metrics.uptime_human()).strong());
                        });
                    });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(t("MUESTRA")).small().color(theme::muted()));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(
                                RichText::new(
                                    metrics
                                        .captured_at()
                                        .with_timezone(&chrono::Local)
                                        .format("%H:%M:%S")
                                        .to_string(),
                                )
                                .small()
                                .color(theme::muted()),
                            );
                        });
                    });
                },
            );

            ui.add_space(10.0);
            if let Some(summary) = history_summary(&self.metrics.history) {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(t("Historial")).small().color(theme::muted()));
                    ui.label(
                        RichText::new(format!(
                            "mín {:.0}% · med {:.0}% · máx {:.0}%",
                            summary.min, summary.avg, summary.max
                        ))
                        .small()
                        .color(theme::muted()),
                    );
                });
            }
            ui.label(RichText::new(t("CPU (últimas muestras)")).small().color(theme::muted()));
            sparkline(ui, &self.metrics.history, &self.metrics.history_times, accent);
        } else if self.metrics.pending {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new());
                ui.label(RichText::new(t("Midiendo el servidor…")).color(theme::muted()));
            });
        } else {
            ui.label(
                RichText::new(t("Aún no hay métricas. Abre una sesión activa."))
                    .small()
                    .color(theme::muted()),
            );
        }

        ui.add_space(8.0);
        if ui.button(t("Actualizar ahora")).clicked() {
            if !self.metrics.pending {
                self.metrics.mark_due();
            }
            ui.ctx().request_repaint();
        }
    }
}

#[must_use]
pub fn alternate_hint_visible(alternate_screen: bool, raw_mode: bool) -> bool {
    alternate_screen && !raw_mode
}

/// Compact toolbar summary of the known host keys.
///
/// It always shows the first key (`algorithm SHA256:…`) and appends the count
/// of additional keys, so the chip stays short no matter how many algorithms
/// the host advertises. `None` when the host has no recorded key.
#[must_use]
pub fn key_info_summary(keys: &[KnownHostKeyView]) -> Option<String> {
    let first = keys.first()?;
    let mut summary = format!("{} {}", first.algorithm, first.fingerprint);
    let extra = keys.len().saturating_sub(1);
    if extra > 0 {
        summary.push_str(&format!(" +{extra}"));
    }
    Some(summary)
}

/// Full `known_hosts` detail for the toolbar tooltip, one key per line.
///
/// Fingerprints are public information, so showing them cannot leak secrets.
#[must_use]
pub fn key_info_tooltip(keys: &[KnownHostKeyView]) -> Option<String> {
    if keys.is_empty() {
        return None;
    }
    let lines: Vec<String> =
        keys.iter().map(|key| format!("{}  {}", key.algorithm, key.fingerprint)).collect();
    Some(format!("Claves conocidas de este host:\n{}", lines.join("\n")))
}

/// Orders two grid corners so the first one is the top-left-most.
#[must_use]
fn ordered_corners(start: (u16, u16), end: (u16, u16)) -> ((u16, u16), (u16, u16)) {
    if start <= end {
        (start, end)
    } else {
        (end, start)
    }
}

/// Anchor of a new drag selection.
///
/// With shift the previous anchor is kept so the drag extends the existing
/// selection; otherwise the drag starts under the pointer.
#[must_use]
fn drag_anchor(selection: Option<Selection>, cell: (u16, u16), shift: bool) -> (u16, u16) {
    if shift {
        selection.map_or(cell, |selection| selection.anchor)
    } else {
        cell
    }
}

/// Whether the cell at `(row, col)` belongs to a "word".
///
/// A word is a run of non-whitespace characters; wide-continuation cells count
/// as part of the glyph they follow. Empty cells, spaces and tabs are not word
/// characters.
fn is_word_cell(screen: &vt100::Screen, row: u16, col: u16) -> bool {
    let Some(cell) = screen.cell(row, col) else {
        return false;
    };
    if cell.is_wide_continuation() {
        return true;
    }
    let contents = cell.contents();
    !contents.is_empty() && !contents.chars().all(char::is_whitespace)
}

/// Inclusive grid range of the word under a cell, or `None` on whitespace.
///
/// The run stops at the row edges, so a word touching the margin is selected
/// up to the last visible column.
#[must_use]
pub fn word_range(screen: &vt100::Screen, row: u16, col: u16) -> Option<((u16, u16), (u16, u16))> {
    let (rows, cols) = screen.size();
    if row >= rows.get() {
        return None;
    }
    let last_col = cols.get().saturating_sub(1);
    let col = col.min(last_col);
    if !is_word_cell(screen, row, col) {
        return None;
    }
    let mut start = col;
    while start > 0 && is_word_cell(screen, row, start - 1) {
        start -= 1;
    }
    let mut end = col;
    while end < last_col && is_word_cell(screen, row, end + 1) {
        end += 1;
    }
    Some(((row, start), (row, end)))
}

/// Maps a pointer position to a grid cell, clamped to the visible grid.
///
/// Coordinates outside `rect` collapse to the nearest row/column, so a drag
/// that leaves the terminal keeps extending the selection.
#[must_use]
pub fn cell_at(pos: Pos2, rect: Rect, char_width: f32, row_height: f32) -> (u16, u16) {
    let char_width = if char_width.is_finite() { char_width.max(1.0) } else { 1.0 };
    let row_height = if row_height.is_finite() { row_height.max(1.0) } else { 1.0 };
    let cols = (rect.width() / char_width).floor().max(1.0);
    let rows = (rect.height() / row_height).floor().max(1.0);
    let x = (pos.x - rect.min.x).clamp(0.0, (cols - 1.0) * char_width);
    let y = (pos.y - rect.min.y).clamp(0.0, (rows - 1.0) * row_height);
    let col = (x / char_width).floor();
    let row = (y / row_height).floor();
    (row as u16, col as u16)
}

/// Plain text for the inclusive grid rectangle between two corners.
///
/// Corners may come in any order. Rows are joined with `\n`, wide-continuation
/// cells are skipped (their base cell already carries the glyph) and trailing
/// spaces are trimmed from every line.
#[must_use]
pub fn selected_text(screen: &vt100::Screen, start: (u16, u16), end: (u16, u16)) -> String {
    let (start, end) = ordered_corners(start, end);
    let (screen_rows, screen_cols) = screen.size();
    let last_row = end.0.min(screen_rows.get().saturating_sub(1));
    let last_col = screen_cols.get().saturating_sub(1);
    let mut out = String::new();
    for row in start.0..=last_row {
        let from = if row == start.0 { start.1 } else { 0 }.min(last_col);
        let to = if row == end.0 { end.1 } else { last_col }.min(last_col);
        let mut line = String::new();
        for col in from..=to {
            let Some(cell) = screen.cell(row, col) else {
                continue;
            };
            if cell.is_wide_continuation() {
                continue;
            }
            let contents = cell.contents();
            if contents.is_empty() {
                line.push(' ');
            } else {
                line.push_str(contents);
            }
        }
        out.push_str(line.trim_end_matches(' '));
        if row != last_row {
            out.push('\n');
        }
    }
    out
}

/// All occurrences of `query` across the chat, in reading order.
///
/// Matching is a plain substring search, not a regex. The query is trimmed;
/// an empty or blank query returns no matches so the search bar never lights
/// up the whole transcript. With `case_sensitive` false every char is compared
/// through its Unicode lowercase form, which covers accents (`SESIÓN` matches
/// `sesión`) but does not apply locale-specific folding. Ranges are char based
/// and scanning stops at [`MAX_SEARCH_MATCHES`].
#[must_use]
pub fn find_matches(
    messages: &[ChatMessage],
    query: &str,
    case_sensitive: bool,
) -> Vec<SearchMatch> {
    let query = query.trim();
    if query.is_empty() {
        return Vec::new();
    }
    let needle: Vec<char> = query.chars().collect();
    let mut matches = Vec::new();
    for (message_index, message) in messages.iter().enumerate() {
        let haystack: Vec<char> = message.text.chars().collect();
        if haystack.len() < needle.len() {
            continue;
        }
        let mut start = 0;
        while start + needle.len() <= haystack.len() {
            let window = &haystack[start..start + needle.len()];
            if window_matches(window, &needle, case_sensitive) {
                matches.push(SearchMatch {
                    message: message_index,
                    start,
                    end: start + needle.len(),
                });
                if matches.len() >= MAX_SEARCH_MATCHES {
                    return matches;
                }
                start += needle.len();
            } else {
                start += 1;
            }
        }
    }
    matches
}

fn window_matches(window: &[char], needle: &[char], case_sensitive: bool) -> bool {
    window.iter().zip(needle).all(|(haystack, needle)| {
        if case_sensitive {
            haystack == needle
        } else {
            haystack.to_lowercase().eq(needle.to_lowercase())
        }
    })
}

/// Text of the search bar status: `"N de M"`, `"sin resultados"` with no
/// matches, and a `(límite)` suffix once the cap was reached.
#[must_use]
pub fn search_status(current: usize, total: usize) -> String {
    if total == 0 {
        return "sin resultados".to_owned();
    }
    let position = current.min(total - 1) + 1;
    if total >= MAX_SEARCH_MATCHES {
        format!("{position} de {total} (límite)")
    } else {
        format!("{position} de {total}")
    }
}

/// Next match index when moving forward or backward, wrapping at both ends.
///
/// With no active match a forward step starts at the first match and a
/// backward step at the last one; `None` means there is nothing to navigate.
#[must_use]
pub fn stepped_match(current: Option<usize>, total: usize, forward: bool) -> Option<usize> {
    if total == 0 {
        return None;
    }
    Some(match current {
        None if forward => 0,
        None => total - 1,
        Some(index) => {
            let index = index.min(total - 1);
            if forward {
                (index + 1) % total
            } else {
                (index + total - 1) % total
            }
        }
    })
}

/// Splits `text` into the pieces before, inside and after the active match.
///
/// `base` is the char offset of `text` inside the whole message, so the active
/// range can span several segments (plain text and links). Every piece keeps
/// its original order, which lets the renderer paint a background only on the
/// matched run without touching copy, collapse or link handling.
#[must_use]
fn highlight_pieces(text: &str, base: usize, active: Option<(usize, usize)>) -> Vec<(&str, bool)> {
    let Some((active_start, active_end)) = active else {
        return vec![(text, false)];
    };
    let length = text.chars().count();
    let from = active_start.max(base).saturating_sub(base);
    let to = active_end.min(base + length).saturating_sub(base);
    if from >= to {
        return vec![(text, false)];
    }
    let byte_at = |char_index: usize| {
        text.char_indices().nth(char_index).map_or(text.len(), |(byte, _)| byte)
    };
    let from_byte = byte_at(from);
    let to_byte = byte_at(to);
    let mut pieces = Vec::with_capacity(3);
    if from_byte > 0 {
        pieces.push((&text[..from_byte], false));
    }
    pieces.push((&text[from_byte..to_byte], true));
    if to_byte < text.len() {
        pieces.push((&text[to_byte..], false));
    }
    pieces
}

/// One piece of chat text: either plain text or an `http(s)` URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkSegment {
    Text(String),
    Link(String),
}

/// Splits chat text into plain runs and clickable `http`/`https` URLs.
///
/// Only those two schemes are recognised, so `file:`, `javascript:` or an
/// arbitrary path is never turned into a link. A URL ends at whitespace or a
/// delimiter that cannot belong to it, and trailing punctuation (`.`, `,`,
/// `)`, …) stays in the surrounding text. Balanced parentheses are kept, so
/// `…/Foo_(bar)` survives. Newlines stay untouched inside text runs.
#[must_use]
pub fn split_links(text: &str) -> Vec<LinkSegment> {
    const HTTP: &str = "http://";
    const HTTPS: &str = "https://";

    let mut segments = Vec::new();
    let mut text_start = 0;
    let mut cursor = 0;
    while cursor < text.len() {
        let rest = &text[cursor..];
        let is_url_start = (rest.starts_with(HTTPS) || rest.starts_with(HTTP))
            && text[..cursor]
                .chars()
                .next_back()
                .is_none_or(|before| !before.is_alphanumeric() && before != '_');
        if is_url_start {
            if let Some(end) = url_end(text, cursor) {
                if cursor > text_start {
                    segments.push(LinkSegment::Text(text[text_start..cursor].to_owned()));
                }
                segments.push(LinkSegment::Link(text[cursor..end].to_owned()));
                cursor = end;
                text_start = end;
                continue;
            }
        }
        match rest.chars().next() {
            Some(character) => cursor += character.len_utf8(),
            None => break,
        }
    }
    if text_start < text.len() {
        segments.push(LinkSegment::Text(text[text_start..].to_owned()));
    }
    segments
}

/// End offset of the URL that starts at `start`, or `None` when the candidate
/// is only a scheme without a host.
fn url_end(text: &str, start: usize) -> Option<usize> {
    let mut end = start;
    for (offset, character) in text[start..].char_indices() {
        if character.is_whitespace()
            || character.is_control()
            || matches!(character, '<' | '>' | '"' | '\'' | '`' | '|' | '\\' | '^' | '{' | '}')
        {
            break;
        }
        end = start + offset + character.len_utf8();
    }
    end = trim_trailing_punctuation(text, start, end);
    let candidate = &text[start..end];
    let host = candidate
        .strip_prefix("https://")
        .or_else(|| candidate.strip_prefix("http://"))
        .unwrap_or("");
    host.chars().any(char::is_alphanumeric).then_some(end)
}

/// Drops punctuation that belongs to the sentence rather than the URL.
fn trim_trailing_punctuation(text: &str, start: usize, mut end: usize) -> usize {
    while let Some(character) = text[start..end].chars().next_back() {
        let trim = match character {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' => true,
            ')' => unbalanced(text, start, end, '(', ')'),
            ']' => unbalanced(text, start, end, '[', ']'),
            '}' => unbalanced(text, start, end, '{', '}'),
            _ => false,
        };
        if !trim {
            break;
        }
        end -= character.len_utf8();
    }
    end
}

/// Whether `text[start..end]` has more `close` characters than `open` ones.
fn unbalanced(text: &str, start: usize, end: usize, open: char, close: char) -> bool {
    let slice = &text[start..end];
    let opens = slice.chars().filter(|character| *character == open).count();
    let closes = slice.chars().filter(|character| *character == close).count();
    closes > opens
}

/// Whether `bytes` contains a BEL that is not just an OSC terminator.
///
/// Shells often end an `OSC 0;title` sequence with `0x07`; treating that as a
/// bell would fire on every prompt. A standalone BEL still counts.
#[must_use]
pub fn contains_bell(bytes: &[u8]) -> bool {
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            0x07 => return true,
            0x1b => {
                index += 1;
                match bytes.get(index) {
                    Some(b']') => {
                        // OSC: the terminating BEL is not a bell.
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
            _ => index += 1,
        }
    }
    false
}

/// Plain-text rendering of a conversation, one `Role: text` line per message.
#[must_use]
pub fn transcript(messages: &[ChatMessage]) -> String {
    let mut out = String::new();
    for message in messages {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(match message.role {
            ChatRole::You => "You: ",
            ChatRole::Terminal => "Terminal: ",
            ChatRole::System => "System: ",
        });
        out.push_str(&message.text);
    }
    out
}

/// A Markdown export handed to the caller because `terminal.rs` does not know
/// the data directory.
///
/// `app.rs` should create `<data_dir>/arka-exports/` and write `content` to
/// `suggested_name` there (same `0600` policy as the rest of the data dir).
/// Until that wiring lands the toolbar also copies the Markdown to the
/// clipboard, so the button is useful on its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatExport {
    /// File name only, e.g. `conversation-dev-prod-20260101-120000.md`.
    pub suggested_name: String,
    pub content: String,
}

/// Markdown export of a conversation.
///
/// Shape:
///
///     # Conversación
///
///     ## Tú · 14:03:12
///
///     git status
///
///     ## Terminal · 14:03:13
///
///     ```console
///     $ git status
///     On branch main
///     ```
///
///     Estado: ✓
///
/// - The heading carries a local time when the message has one.
/// - Terminal blocks put the command line (`$ …`) first, then the output, all
///   inside a fence that is longer than any backtick run in the content, so
///   output containing triple backticks cannot break the export.
/// - `Estado:` appears only when the shell reported an exit status.
#[must_use]
pub fn markdown_transcript(messages: &[ChatMessage]) -> String {
    let mut out = String::from("# Conversación\n");
    for message in messages {
        out.push('\n');
        push_markdown_message(&mut out, message);
    }
    out
}

fn push_markdown_message(out: &mut String, message: &ChatMessage) {
    out.push_str("## ");
    out.push_str(match message.role {
        ChatRole::You => "Tú",
        ChatRole::Terminal => "Terminal",
        ChatRole::System => "Sistema",
    });
    if let Some(created_at) = message.created_at {
        out.push_str(" · ");
        out.push_str(&created_at.format("%H:%M:%S").to_string());
    }
    out.push_str("\n\n");
    match message.role {
        ChatRole::Terminal => {
            let mut body = String::new();
            if let Some(command) = copyable_command(message.command.as_deref()) {
                body.push_str("$ ");
                body.push_str(command);
                body.push('\n');
            }
            body.push_str(&message.text);
            let fence = code_fence(&body);
            out.push_str(&fence);
            out.push_str("console\n");
            out.push_str(body.trim_end_matches('\n'));
            out.push('\n');
            out.push_str(&fence);
            out.push('\n');
            if let Some(exit_code) = message.exit_code {
                out.push_str("\nEstado: ");
                out.push_str(&exit_chip(Some(exit_code)));
                out.push('\n');
            }
        }
        ChatRole::You | ChatRole::System => {
            out.push_str(message.text.trim_end());
            out.push('\n');
        }
    }
}

/// Backtick fence long enough to contain `content` verbatim.
///
/// CommonMark requires a fence at least as long as any backtick run inside the
/// block, so output with ``` inside gets a ```` fence.
#[must_use]
pub fn code_fence(content: &str) -> String {
    let mut longest: usize = 0;
    let mut current: usize = 0;
    for character in content.chars() {
        if character == '`' {
            current += 1;
            longest = longest.max(current);
        } else {
            current = 0;
        }
    }
    "`".repeat(longest.saturating_add(1).max(3))
}

/// Suggested export file name: `conversation-<tab>-<timestamp>.md`.
///
/// The tab title is slugified to keep the name portable; a blank title falls
/// back to `sesion`.
#[must_use]
pub fn export_file_name(tab: &str, timestamp: &str) -> String {
    format!("conversation-{}-{timestamp}.md", slugify(tab))
}

fn slugify(text: &str) -> String {
    let mut slug = String::new();
    for character in text.chars().flat_map(char::to_lowercase) {
        if character.is_alphanumeric() {
            slug.push(character);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_matches('-');
    if slug.is_empty() {
        "sesion".to_owned()
    } else {
        slug.to_owned()
    }
}

/// Shell dialects offered by the copyable OSC 7 / OSC 133 integration snippet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellKind {
    Bash,
    Zsh,
}

impl ShellKind {
    /// Stable label used by the toolbar selector.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Bash => "bash",
            Self::Zsh => "zsh",
        }
    }
}

/// Copyable snippet that makes a bash/zsh session report its cwd (OSC 7) and
/// the prompt/command boundaries with exit codes (OSC 133 A/B/C/D).
///
/// Pure: it only builds text. Arka never writes to the user's dotfiles; the
/// snippet is copied to the clipboard and the user decides where to paste it.
/// Values are quoted (`"$PWD"`, `${HOSTNAME:-localhost}`) and no shell input is
/// interpolated into code, so pasting a transcript into a shell cannot execute
/// session data. The tmux note is only a comment for the user.
#[must_use]
pub fn shell_integration_script(shell: ShellKind) -> String {
    match shell {
        ShellKind::Bash => BASH_SHELL_INTEGRATION.to_owned(),
        ShellKind::Zsh => ZSH_SHELL_INTEGRATION.to_owned(),
    }
}

const BASH_SHELL_INTEGRATION: &str = r#"# Arka Terminal · integración para bash
# Emite OSC 7 (directorio actual) y OSC 133 (inicio/fin de prompt y comando).
# Pega este bloque al final de ~/.bashrc y abre una shell nueva.
__arka_prompt() {
  local status=$?
  printf '\033]133;D;exit=%s\033\\' "$status"
  printf '\033]7;file://%s%s\033\\' "${HOSTNAME:-localhost}" "$PWD"
  printf '\033]133;A\033\\\033]133;B\033\\'
}
case "${PROMPT_COMMAND:-}" in
  *__arka_prompt*) ;;
  *) PROMPT_COMMAND="__arka_prompt${PROMPT_COMMAND:+; $PROMPT_COMMAND}" ;;
esac
PS0='\033]133;C\033\\'
# tmux: permite que las secuencias OSC lleguen a Arka.
#   set -g allow-passthrough on   (tmux >= 3.3)
"#;

const ZSH_SHELL_INTEGRATION: &str = r#"# Arka Terminal · integración para zsh
# Emite OSC 7 (directorio actual) y OSC 133 (inicio/fin de prompt y comando).
# Pega este bloque al final de ~/.zshrc y abre una shell nueva.
__arka_precmd() {
  local status=$?
  printf '\033]133;D;exit=%s\033\\' "$status"
  printf '\033]7;file://%s%s\033\\' "${HOST:-localhost}" "$PWD"
  printf '\033]133;A\033\\\033]133;B\033\\'
}
__arka_preexec() {
  printf '\033]133;C\033\\'
}
autoload -Uz add-zsh-hook
add-zsh-hook precmd __arka_precmd
add-zsh-hook preexec __arka_preexec
# tmux: permite que las secuencias OSC lleguen a Arka.
#   set -g allow-passthrough on   (tmux >= 3.3)
"#;

/// A deferred chat interaction. Rendering never mutates the tab, so clicks are
/// collected and applied once the scroll area has finished borrowing the chat.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ChatAction {
    /// Re-run the command of the You block at `index`.
    Rerun { command: String },
    /// Expand or collapse the long Terminal block at `index`.
    ToggleCollapse { index: usize },
}

#[allow(clippy::too_many_arguments)] // one flat call keeps the chat renderer readable
fn render_message(
    ui: &mut Ui,
    message: &ChatMessage,
    index: usize,
    profile: Option<&ProfileView>,
    accent: Color32,
    pending_confirm: Option<&str>,
    active_match: Option<(usize, usize)>,
    match_count: usize,
    rich: bool,
    textures: &mut HashMap<u64, egui::TextureHandle>,
) -> Option<ChatAction> {
    let matched = match_count > 0;
    let mut action = None;
    match message.role {
        ChatRole::System => {
            ui.add_space(2.0);
            ui.vertical_centered(|ui| {
                let color = if matched { theme::amber() } else { theme::muted() };
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    for (piece, highlighted) in highlight_pieces(&message.text, 0, active_match) {
                        let mut text = RichText::new(piece).small().italics().color(color);
                        if highlighted {
                            text = text.background_color(active_match_fill());
                        }
                        ui.label(text);
                    }
                });
                if ui.small_button(t("Copiar")).clicked() {
                    ui.ctx().copy_text(message.text.clone());
                }
            });
            ui.add_space(2.0);
        }
        ChatRole::You => {
            // The stored command is the exact line that was sent; fall back to
            // the rendered text for messages built without one.
            let command = message.command.as_deref().unwrap_or(message.text.as_str());
            let confirming = pending_confirm == Some(command);
            ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
                let (url, initials) = match profile {
                    Some(profile) => (profile.avatar_url.as_deref(), profile.initials.as_str()),
                    None => (None, "Tú"),
                };
                theme::avatar(ui, url, initials, accent, 26.0);
                let fill = if matched {
                    Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 58)
                } else {
                    Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 38)
                };
                let mut frame = egui::Frame::new()
                    .fill(fill)
                    .corner_radius(12)
                    .inner_margin(egui::Margin::same(10));
                if matched {
                    frame = frame.stroke(Stroke::new(1.0, match_outline()));
                }
                frame.show(ui, |ui| {
                    ui.set_max_width((ui.available_width() * 0.72).max(160.0));
                    ui.vertical(|ui| {
                        render_linked_text(ui, &message.text, theme::text(), active_match, rich);
                        ui.horizontal(|ui| {
                            if ui.small_button(t("Copiar")).clicked() {
                                ui.ctx().copy_text(message.text.clone());
                            }
                            let label = if confirming { "¿Seguro?" } else { "Reejecutar" };
                            let button = ui.small_button(label);
                            let button = if confirming {
                                button.on_hover_text(
                                    "Pulsa otra vez para confirmar el comando destructivo",
                                )
                            } else {
                                button.on_hover_text(t("Enviar este comando otra vez al terminal"))
                            };
                            if button.clicked() {
                                action = Some(ChatAction::Rerun { command: command.to_owned() });
                            }
                        });
                    });
                });
            });
        }
        ChatRole::Terminal => {
            let long = is_long_output(&message.text);
            ui.with_layout(Layout::left_to_right(Align::TOP), |ui| {
                theme::avatar(ui, None, ">_", Color32::from_rgb(43, 51, 64), 26.0);
                let mut frame = egui::Frame::new()
                    .fill(theme::card())
                    .corner_radius(12)
                    .inner_margin(egui::Margin::same(10));
                if matched {
                    frame = frame.stroke(Stroke::new(1.0, match_outline()));
                }
                frame.show(ui, |ui| {
                    ui.set_max_width((ui.available_width() * 0.82).max(200.0));
                    ui.vertical(|ui| {
                        if message.command.is_some() || message.exit_code.is_some() {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                theme::chip(
                                    ui,
                                    &exit_chip(message.exit_code),
                                    exit_chip_color(message.exit_code),
                                );
                                if let Some(command) = copyable_command(message.command.as_deref())
                                {
                                    ui.label(
                                        RichText::new(command)
                                            .monospace()
                                            .small()
                                            .color(theme::muted()),
                                    );
                                }
                            });
                            ui.add_space(2.0);
                        }
                        if long && message.collapsed {
                            render_linked_text(
                                ui,
                                &collapsed_preview(&message.text),
                                theme::text(),
                                active_match,
                                rich,
                            );
                        } else {
                            render_linked_text(
                                ui,
                                &message.text,
                                theme::text(),
                                active_match,
                                rich,
                            );
                        }
                        render_inline_images(ui, &message.images, textures);
                        ui.horizontal(|ui| {
                            // Copy always takes the full block, never the
                            // collapsed preview. The command button only shows
                            // up when the originating line is known.
                            if let Some(command) = copyable_command(message.command.as_deref()) {
                                if ui.small_button(t("Copiar comando")).clicked() {
                                    ui.ctx().copy_text(command.to_owned());
                                }
                            }
                            if ui.small_button(t("Copiar salida")).clicked() {
                                ui.ctx().copy_text(message.text.clone());
                            }
                            if long {
                                let label = if message.collapsed {
                                    expand_label(message.text.lines().count())
                                } else {
                                    "Ver menos".to_owned()
                                };
                                if ui.small_button(label).clicked() {
                                    action = Some(ChatAction::ToggleCollapse { index });
                                }
                            }
                        });
                    });
                });
            });
        }
    }
    ui.add_space(4.0);
    action
}

/// Draws the inline images of a chat block, decoding lazily on first sight and
/// caching the texture by a hash of its bytes.
///
/// Decoding is bounded by [`MAX_DECODED_IMAGE_SIDE`] and
/// [`MAX_DECODED_IMAGE_ALLOC`]; a corrupt payload is skipped without panicking,
/// and its bytes never enter the text, so copy, search and export stay intact.
fn render_inline_images(
    ui: &mut Ui,
    images: &[InlineImage],
    textures: &mut HashMap<u64, egui::TextureHandle>,
) {
    if images.is_empty() {
        return;
    }
    ui.add_space(4.0);
    for image in images {
        let key = image_texture_key(image.bytes());
        let handle = match textures.get(&key) {
            Some(handle) => handle.clone(),
            None => {
                let Some(color) = decode_inline_image(image.bytes()) else {
                    continue;
                };
                if textures.len() >= MAX_IMAGE_TEXTURES {
                    // A miss only costs one re-decode, so bounding the VRAM is
                    // cheaper than keeping every texture of a long transcript.
                    textures.clear();
                }
                let handle = ui.ctx().load_texture(
                    format!("arka-inline-{key:016x}"),
                    color,
                    egui::TextureOptions::LINEAR,
                );
                textures.insert(key, handle.clone());
                handle
            }
        };
        let resolution = handle.resolution();
        let size = fit_image_size(
            u32::try_from(resolution[0]).unwrap_or(u32::MAX),
            u32::try_from(resolution[1]).unwrap_or(u32::MAX),
            MAX_RENDERED_IMAGE_SIDE,
        );
        if size.x <= 0.0 || size.y <= 0.0 {
            continue;
        }
        ui.add(egui::Image::new(&handle).fit_to_exact_size(size)).on_hover_text(format!(
            "Imagen {} · {}",
            image.protocol.label(),
            image.size_label()
        ));
    }
}

/// Decodes an inline image into an egui texture source.
///
/// The reader gets a strict side limit and an allocation budget, so a corrupt
/// payload or a decompression bomb is rejected before it can exhaust memory.
fn decode_inline_image(bytes: &[u8]) -> Option<egui::ColorImage> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DECODED_IMAGE_SIDE);
    limits.max_image_height = Some(MAX_DECODED_IMAGE_SIDE);
    limits.max_alloc = Some(MAX_DECODED_IMAGE_ALLOC);
    reader.limits(limits);
    let rgba = reader.decode().ok()?.to_rgba8();
    let (width, height) = rgba.dimensions();
    if width == 0 || height == 0 {
        return None;
    }
    Some(egui::ColorImage::from_rgba_unmultiplied([width as usize, height as usize], rgba.as_raw()))
}

/// Background of the active match, translucent so the glyphs stay readable.
fn active_match_fill() -> Color32 {
    Color32::from_rgba_unmultiplied(theme::amber().r(), theme::amber().g(), theme::amber().b(), 90)
}

/// Outline that marks a message holding at least one match.
fn match_outline() -> Color32 {
    Color32::from_rgba_unmultiplied(theme::amber().r(), theme::amber().g(), theme::amber().b(), 130)
}

/// Renders monospace chat text, turning `http(s)` URLs into Ctrl+click links.
///
/// Line breaks are kept by laying out one wrapped row per line. Opening needs
/// Ctrl so a plain click cannot launch the browser by accident. When
/// `active_match` falls inside the text, its run gets a background highlight;
/// links keep their style and click behaviour because only the visual run is
/// split, never the URL itself.
fn render_linked_text(
    ui: &mut Ui,
    text: &str,
    color: Color32,
    active_match: Option<(usize, usize)>,
    rich: bool,
) {
    const SIZE: f32 = 13.0;
    let link_color = ui.visuals().hyperlink_color;
    ui.spacing_mut().item_spacing.y = 0.0;
    let mut line_start = 0usize;
    for line in text.split('\n') {
        let line_length = line.chars().count();
        if line.is_empty() {
            ui.label(RichText::new(t(" ")).monospace().size(SIZE).color(color));
        } else if is_image_placeholder(line) {
            // Detected image protocols are never decoded: the placeholder is
            // the whole rendering, and the original bytes stay out of the chat.
            theme::chip(ui, line.trim(), theme::muted());
        } else {
            let kind = if rich { classify_line(line) } else { LineKind::Plain };
            let line_color = match kind {
                LineKind::Error => theme::red(),
                LineKind::Warning => theme::amber(),
                LineKind::Path => link_color,
                LineKind::Plain => color,
            };
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let mut segment_start = line_start;
                for segment in split_links(line) {
                    match segment {
                        LinkSegment::Text(segment_text) => {
                            for (piece, highlighted) in
                                highlight_pieces(&segment_text, segment_start, active_match)
                            {
                                let mut rich_text =
                                    RichText::new(piece).monospace().size(SIZE).color(line_color);
                                if highlighted {
                                    rich_text = rich_text.background_color(active_match_fill());
                                }
                                ui.label(rich_text);
                            }
                            segment_start += segment_text.chars().count();
                        }
                        LinkSegment::Link(url) => {
                            for (piece, highlighted) in
                                highlight_pieces(&url, segment_start, active_match)
                            {
                                let mut link = RichText::new(piece)
                                    .monospace()
                                    .size(SIZE)
                                    .color(link_color)
                                    .underline();
                                if highlighted {
                                    link = link.background_color(active_match_fill());
                                }
                                let response = ui
                                    .add(egui::Label::new(link).sense(Sense::click()))
                                    .on_hover_text(t("Ctrl+clic para abrir en el navegador"));
                                if response.clicked() && ui.input(|input| input.modifiers.ctrl) {
                                    ui.ctx().open_url(egui::OpenUrl::new_tab(&url));
                                }
                            }
                            segment_start += url.chars().count();
                        }
                    }
                }
            });
        }
        line_start += line_length + 1;
    }
}

/// Compact binary byte formatting for the container chip.
fn human_bytes_short(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Compact per-core grid: a small labeled bar for each logical core.
fn core_grid(ui: &mut Ui, usage: &[f32]) {
    egui::Frame::new().fill(theme::card()).corner_radius(10).inner_margin(10).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(t("NÚCLEOS")).small().color(theme::muted()));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(format!("{} hilos", usage.len())).small().color(theme::muted()),
                );
            });
        });
        let columns = core_grid_columns(ui.available_width());
        egui::Grid::new(("per_core_cpu", ui.scope_id()))
            .num_columns(columns)
            .spacing(Vec2::new(10.0, 5.0))
            .show(ui, |ui| {
                for (index, usage) in usage.iter().enumerate() {
                    core_cell(ui, index, *usage);
                    if (index + 1) % columns == 0 {
                        ui.end_row();
                    }
                }
            });
    });
}

/// Number of columns for the per-core grid, bounded so a narrow panel still
/// fits two bars and a wide one does not stretch them.
#[must_use]
fn core_grid_columns(available_width: f32) -> usize {
    ((available_width / 72.0).floor() as usize).clamp(2, 6)
}

fn core_cell(ui: &mut Ui, index: usize, usage: f32) {
    ui.vertical(|ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{index}")).small().color(theme::muted()));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(format!("{usage:.0}%")).small().strong());
            });
        });
        let (rect, _) = ui.allocate_exact_size(Vec2::new(56.0, 6.0), Sense::hover());
        let painter = ui.painter();
        painter.rect_filled(rect, CornerRadius::same(3), theme::term_bg());
        let ratio = (usage / 100.0).clamp(0.0, 1.0);
        if ratio > 0.0 {
            let bar = Rect::from_min_size(rect.min, Vec2::new(rect.width() * ratio, rect.height()));
            painter.rect_filled(bar, CornerRadius::same(3), theme::load_color(usage));
        }
    });
}

fn metric_card(ui: &mut Ui, title: &str, value: &str, hint: &str, color: Color32) {
    egui::Frame::new().fill(theme::card()).corner_radius(10).inner_margin(10).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(title).small().color(theme::muted()));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(hint).small().color(theme::muted()));
            });
        });
        ui.label(RichText::new(value).strong().size(24.0).color(color));
    });
}

/// Latency card whose value is the full probe round trip, with an explicit
/// tooltip because that number is not a bare ICMP ping.
fn latency_card(ui: &mut Ui, milliseconds: f64) {
    let response = egui::Frame::new()
        .fill(theme::card())
        .corner_radius(10)
        .inner_margin(10)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(t("LATENCIA (ida y vuelta)")).small().color(theme::muted()));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(latency_quality(milliseconds)).small().color(theme::muted()),
                    );
                });
            });
            ui.label(
                RichText::new(format_latency(milliseconds))
                    .strong()
                    .size(24.0)
                    .color(latency_color(milliseconds)),
            );
        })
        .response;
    response.on_hover_text(
        "Tiempo de ida y vuelta del sondeo de métricas: incluye el viaje SSH, \
         la ejecución del comando y la recogida de la salida. En Linux suma los \
         0,25 s de muestreo del propio script, así que no equivale a un ping ICMP.",
    );
}

/// Compact `label` + value pair for the throughput section.
fn rate_cell(ui: &mut Ui, label: &str, value: &str) {
    ui.vertical(|ui| {
        ui.label(RichText::new(label).small().color(theme::muted()));
        ui.label(RichText::new(value).strong().size(16.0));
    });
    ui.add_space(16.0);
}

/// Busiest processes with a small CPU bar each.
fn top_processes_card(ui: &mut Ui, processes: &[TopProcess]) {
    egui::Frame::new().fill(theme::card()).corner_radius(10).inner_margin(10).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(t("PROCESOS")).small().color(theme::muted()));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(format!("{} con más CPU", processes.len()))
                        .small()
                        .color(theme::muted()),
                );
            });
        });
        for process in processes {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{}", process.pid())).small().color(theme::muted()));
                ui.label(RichText::new(process.name()).small().strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("{:.0}%", process.cpu_percent())).small().strong(),
                    );
                });
            });
            process_bar(ui, process.cpu_percent());
            ui.add_space(3.0);
        }
    });
}

fn process_bar(ui: &mut Ui, cpu_percent: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 4.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(2), theme::term_bg());
    let fraction = cpu_bar_fraction(cpu_percent);
    if fraction > 0.0 {
        let bar = Rect::from_min_size(rect.min, Vec2::new(rect.width() * fraction, rect.height()));
        painter.rect_filled(bar, CornerRadius::same(2), theme::load_color(cpu_percent));
    }
}

/// Fraction of the CPU bar, clamped so a bad sample never paints outside it.
#[must_use]
pub fn cpu_bar_fraction(cpu_percent: f32) -> f32 {
    (cpu_percent / 100.0).clamp(0.0, 1.0)
}

fn sparkline(ui: &mut Ui, values: &[f32], times: &[chrono::DateTime<chrono::Utc>], color: Color32) {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 52.0), Sense::hover());
    response.on_hover_text(sparkline_tooltip(values, times, 8));
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(8), theme::term_bg());
    if values.len() < 2 {
        return;
    }
    let last_index = (values.len() - 1) as f32;
    let points: Vec<Pos2> = values
        .iter()
        .enumerate()
        .map(|(index, value)| {
            let x = rect.left() + rect.width() * (index as f32 / last_index);
            let ratio = (value / 100.0).clamp(0.0, 1.0);
            let y = rect.bottom() - 4.0 - (rect.height() - 8.0) * ratio;
            Pos2::new(x, y)
        })
        .collect();
    painter.add(Shape::line(points, Stroke::new(1.6, color)));
}

/// Tooltip body for the sparkline: the last `limit` samples, one per line,
/// with the local capture time. Missing timestamps degrade to the bare value
/// instead of dropping the sample.
#[must_use]
pub fn sparkline_tooltip(
    values: &[f32],
    times: &[chrono::DateTime<chrono::Utc>],
    limit: usize,
) -> String {
    if values.is_empty() {
        return "Sin muestras todavía".to_string();
    }
    let start = values.len().saturating_sub(limit);
    let mut lines = Vec::new();
    for (index, value) in values.iter().enumerate().skip(start) {
        let value = *value;
        match times.get(index) {
            Some(at) => lines.push(format!(
                "{}  {:.0}%",
                at.with_timezone(&chrono::Local).format("%H:%M:%S"),
                value
            )),
            None => lines.push(format!("{value:.0}%")),
        }
    }
    lines.join("\n")
}

#[must_use]
pub fn format_latency(milliseconds: f64) -> String {
    if milliseconds < 1_000.0 {
        format!("{milliseconds:.0} ms")
    } else {
        format!("{:.2} s", milliseconds / 1_000.0)
    }
}

#[must_use]
pub fn latency_quality(milliseconds: f64) -> &'static str {
    if milliseconds < 50.0 {
        "excelente"
    } else if milliseconds < 120.0 {
        "buena"
    } else if milliseconds < 250.0 {
        "aceptable"
    } else {
        "alta"
    }
}

#[must_use]
pub fn latency_color(milliseconds: f64) -> Color32 {
    if milliseconds < 80.0 {
        theme::green()
    } else if milliseconds < 200.0 {
        theme::amber()
    } else {
        theme::red()
    }
}

fn vt_color(color: VtColor, default: Color32) -> Color32 {
    match color {
        VtColor::Default => default,
        VtColor::Idx(index) => xterm_color(index),
        VtColor::Rgb(r, g, b) => Color32::from_rgb(r, g, b),
    }
}

fn xterm_color(index: u8) -> Color32 {
    const BASE: [Color32; 16] = [
        Color32::from_rgb(0x1b, 0x1d, 0x23),
        Color32::from_rgb(0xcc, 0x66, 0x66),
        Color32::from_rgb(0x8f, 0xc1, 0x7a),
        Color32::from_rgb(0xe5, 0xc0, 0x7b),
        Color32::from_rgb(0x6c, 0x99, 0xbb),
        Color32::from_rgb(0xb2, 0x94, 0xbb),
        Color32::from_rgb(0x66, 0xbb, 0xb0),
        Color32::from_rgb(0xbf, 0xbf, 0xbf),
        Color32::from_rgb(0x50, 0x55, 0x60),
        Color32::from_rgb(0xf2, 0x7f, 0x7f),
        Color32::from_rgb(0xa8, 0xe6, 0x8f),
        Color32::from_rgb(0xff, 0xd4, 0x8f),
        Color32::from_rgb(0x8f, 0xbf, 0xff),
        Color32::from_rgb(0xd4, 0xad, 0xe6),
        Color32::from_rgb(0x8f, 0xe6, 0xdc),
        Color32::from_rgb(0xff, 0xff, 0xff),
    ];
    if let Some(color) = BASE.get(index as usize) {
        return *color;
    }
    if index < 232 {
        let value = index - 16;
        let r = value / 36;
        let g = (value % 36) / 6;
        let b = value % 6;
        let channel = |level: u8| {
            if level == 0 {
                0
            } else {
                55 + level * 40
            }
        };
        return Color32::from_rgb(channel(r), channel(g), channel(b));
    }
    let gray = 8 + (index - 232) * 10;
    Color32::from_gray(gray)
}

fn key_bytes(key: Key, modifiers: Modifiers, application_cursor: bool) -> Option<Vec<u8>> {
    if modifiers.ctrl && !modifiers.alt {
        if let Some(letter) = letter_byte(key) {
            return Some(vec![letter & 0x1f]);
        }
        if key == Key::Space {
            return Some(vec![0]);
        }
    }

    let bytes: &[u8] = match key {
        Key::Enter => {
            return Some(if modifiers.shift { b"\n".to_vec() } else { b"\r".to_vec() });
        }
        Key::Backspace => return Some(vec![0x7f]),
        Key::Tab => {
            return Some(if modifiers.shift { b"\x1b[Z".to_vec() } else { b"\t".to_vec() });
        }
        Key::Escape => return Some(vec![0x1b]),
        Key::ArrowUp if application_cursor => b"\x1bOA",
        Key::ArrowDown if application_cursor => b"\x1bOB",
        Key::ArrowRight if application_cursor => b"\x1bOC",
        Key::ArrowLeft if application_cursor => b"\x1bOD",
        Key::ArrowUp => b"\x1b[A",
        Key::ArrowDown => b"\x1b[B",
        Key::ArrowRight => b"\x1b[C",
        Key::ArrowLeft => b"\x1b[D",
        Key::Home => b"\x1b[H",
        Key::End => b"\x1b[F",
        Key::Delete => b"\x1b[3~",
        Key::PageUp => b"\x1b[5~",
        Key::PageDown => b"\x1b[6~",
        _ => return None,
    };
    Some(bytes.to_vec())
}

fn letter_byte(key: Key) -> Option<u8> {
    Some(match key {
        Key::A => b'a',
        Key::B => b'b',
        Key::C => b'c',
        Key::D => b'd',
        Key::E => b'e',
        Key::F => b'f',
        Key::G => b'g',
        Key::H => b'h',
        Key::I => b'i',
        Key::J => b'j',
        Key::K => b'k',
        Key::L => b'l',
        Key::M => b'm',
        Key::N => b'n',
        Key::O => b'o',
        Key::P => b'p',
        Key::Q => b'q',
        Key::R => b'r',
        Key::S => b's',
        Key::T => b't',
        Key::U => b'u',
        Key::V => b'v',
        Key::W => b'w',
        Key::X => b'x',
        Key::Y => b'y',
        Key::Z => b'z',
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctrl_c_sends_etx() {
        let modifiers = Modifiers { ctrl: true, ..Modifiers::default() };
        assert_eq!(key_bytes(Key::C, modifiers, false), Some(vec![0x03]));
    }

    #[test]
    fn arrows_follow_cursor_mode() {
        assert_eq!(key_bytes(Key::ArrowUp, Modifiers::default(), false), Some(b"\x1b[A".to_vec()));
        assert_eq!(key_bytes(Key::ArrowUp, Modifiers::default(), true), Some(b"\x1bOA".to_vec()));
    }

    #[test]
    fn enter_and_backspace_are_terminal_codes() {
        assert_eq!(key_bytes(Key::Enter, Modifiers::default(), false), Some(b"\r".to_vec()));
        assert_eq!(key_bytes(Key::Backspace, Modifiers::default(), false), Some(vec![0x7f]));
    }

    #[test]
    fn formats_latency_and_quality() {
        assert_eq!(format_latency(42.4), "42 ms");
        assert_eq!(format_latency(1_250.0), "1.25 s");
        assert_eq!(latency_quality(30.0), "excelente");
        assert_eq!(latency_quality(300.0), "alta");
    }

    #[test]
    fn sparkline_tooltip_lists_the_last_samples_with_time() {
        let times = vec![
            chrono::DateTime::from_timestamp(1_700_000_000, 0).expect("marca válida"),
            chrono::DateTime::from_timestamp(1_700_000_002, 0).expect("marca válida"),
            chrono::DateTime::from_timestamp(1_700_000_004, 0).expect("marca válida"),
        ];
        let values = [10.0, 20.0, 42.4];

        let tooltip = sparkline_tooltip(&values, &times, 8);
        assert_eq!(tooltip.lines().count(), 3);
        assert!(tooltip.contains("42%"), "tooltip inesperado: {tooltip}");
        assert!(tooltip.contains(':'), "debe incluir la hora local: {tooltip}");

        let last = sparkline_tooltip(&values, &times, 1);
        assert_eq!(last.lines().count(), 1);
        assert!(last.contains("42%"));

        assert_eq!(sparkline_tooltip(&[], &[], 8), "Sin muestras todavía");
        // A missing timestamp still shows the value.
        assert_eq!(sparkline_tooltip(&values, &[], 2), "20%\n42%");
    }

    #[test]
    fn cpu_bar_fraction_is_clamped_to_the_track() {
        assert_eq!(cpu_bar_fraction(0.0), 0.0);
        assert!((cpu_bar_fraction(42.0) - 0.42).abs() < f32::EPSILON);
        assert_eq!(cpu_bar_fraction(120.0), 1.0);
        assert_eq!(cpu_bar_fraction(-5.0), 0.0);
    }

    #[test]
    fn core_grid_columns_stay_within_bounds() {
        assert_eq!(core_grid_columns(40.0), 2);
        assert_eq!(core_grid_columns(288.0), 4);
        assert_eq!(core_grid_columns(10_000.0), 6);
    }

    #[test]
    fn xterm_palette_maps_basic_colors() {
        assert_eq!(xterm_color(1), Color32::from_rgb(0xcc, 0x66, 0x66));
        assert_eq!(xterm_color(232), Color32::from_gray(8));
    }

    #[test]
    fn alternate_hint_only_when_chatting_an_alternate_screen() {
        assert!(alternate_hint_visible(true, false));
        assert!(!alternate_hint_visible(true, true));
        assert!(!alternate_hint_visible(false, false));
    }

    #[test]
    fn blank_queries_have_no_matches() {
        let messages = vec![ChatMessage::user("git status")];
        assert!(find_matches(&messages, "", false).is_empty());
        assert!(find_matches(&messages, "   ", false).is_empty());
    }

    #[test]
    fn search_is_case_insensitive_substring_with_accents() {
        let messages = vec![ChatMessage::system("Sesión lista")];
        assert_eq!(find_matches(&messages, "SESIÓN", false).len(), 1);
        assert!(find_matches(&messages, "sesión", true).is_empty());
        assert_eq!(find_matches(&messages, "sesión", false).len(), 1);
    }

    #[test]
    fn search_finds_every_occurrence_in_order() {
        let messages =
            vec![ChatMessage::user("git status"), ChatMessage::terminal("git status --short")];
        let found = find_matches(&messages, "status", false);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0], SearchMatch { message: 0, start: 4, end: 10 });
        assert_eq!(found[1], SearchMatch { message: 1, start: 4, end: 10 });
    }

    #[test]
    fn search_stops_at_the_match_cap() {
        let messages = vec![ChatMessage::user("x".repeat(MAX_SEARCH_MATCHES + 50))];
        assert_eq!(find_matches(&messages, "x", true).len(), MAX_SEARCH_MATCHES);
    }

    #[test]
    fn search_status_and_navigation_wrap() {
        assert_eq!(search_status(0, 0), "sin resultados");
        assert_eq!(search_status(0, 3), "1 de 3");
        assert_eq!(stepped_match(None, 3, true), Some(0));
        assert_eq!(stepped_match(None, 3, false), Some(2));
        assert_eq!(stepped_match(Some(2), 3, true), Some(0));
        assert_eq!(stepped_match(Some(0), 3, false), Some(2));
        assert_eq!(stepped_match(Some(0), 0, true), None);
    }

    #[test]
    fn highlight_pieces_isolate_the_active_run() {
        assert_eq!(highlight_pieces("hello", 0, None), vec![("hello", false)]);
        assert_eq!(
            highlight_pieces("hello", 0, Some((1, 3))),
            vec![("h", false), ("el", true), ("lo", false)]
        );
        assert_eq!(highlight_pieces("llo", 2, Some((1, 4))), vec![("ll", true), ("o", false)]);
    }

    #[test]
    fn transcript_prefixes_each_role_on_its_own_line() {
        let messages = vec![
            ChatMessage::user("ls -l"),
            ChatMessage::terminal("total 0"),
            ChatMessage::system("Sesión conectada."),
        ];
        assert_eq!(
            transcript(&messages),
            "You: ls -l\nTerminal: total 0\nSystem: Sesión conectada."
        );
    }

    #[test]
    fn transcript_of_an_empty_chat_is_empty() {
        assert_eq!(transcript(&[]), "");
    }

    #[test]
    fn reconnecting_sets_the_tab_status_and_message() {
        let (status, message) = apply_lifecycle(
            TabStatus::Connected,
            &TerminalEvent::Reconnecting { attempt: 3, retry_in_ms: 750 },
        )
        .expect("la reconexión cambia el estado");

        assert_eq!(status, TabStatus::Reconnecting);
        assert_eq!(message, "Reconectando (intento 3)…");
        assert_eq!(status.label(), "reconectando");
        assert_eq!(status.color(), theme::amber());
        assert!(status.is_active(), "una pestaña que reconecta sigue viva");
    }

    #[test]
    fn connected_after_reconnecting_reports_it_restored() {
        let (status, message) = apply_lifecycle(TabStatus::Reconnecting, &TerminalEvent::Connected)
            .expect("la reconexión debe terminar");

        assert_eq!(status, TabStatus::Connected);
        assert_eq!(message, "Reconectado.");
    }

    #[test]
    fn a_duplicate_connected_keeps_the_tab_quiet() {
        assert_eq!(apply_lifecycle(TabStatus::Connected, &TerminalEvent::Connected), None);
        assert_eq!(apply_lifecycle(TabStatus::Closed, &TerminalEvent::Connected), None);
    }

    #[test]
    fn first_connection_and_terminal_end_keep_their_messages() {
        assert_eq!(
            apply_lifecycle(TabStatus::Connecting, &TerminalEvent::Connected),
            Some((TabStatus::Connected, "Sesión conectada.".to_owned()))
        );
        assert_eq!(
            apply_lifecycle(TabStatus::Connected, &TerminalEvent::Disconnected { reason: None }),
            Some((TabStatus::Closed, "La sesión se ha cerrado.".to_owned()))
        );
        assert_eq!(
            apply_lifecycle(
                TabStatus::Connected,
                &TerminalEvent::Disconnected { reason: Some("timeout".to_owned()) }
            ),
            Some((TabStatus::Closed, "timeout".to_owned()))
        );
    }

    #[test]
    fn data_events_are_not_lifecycle_transitions() {
        assert_eq!(
            apply_lifecycle(TabStatus::Connected, &TerminalEvent::Data(b"ls\n".to_vec())),
            None
        );
    }

    fn parser_with(input: &[u8], rows: u16, cols: u16) -> Parser {
        let mut parser = Parser::new(
            NonZeroU16::new(rows).unwrap_or(NonZeroU16::MIN),
            NonZeroU16::new(cols).unwrap_or(NonZeroU16::MIN),
            0,
        );
        parser.process(input);
        parser
    }

    #[test]
    fn selected_text_orders_corners_and_keeps_row_breaks() {
        let parser = parser_with(b"hello\r\nworld\r\n", 4, 10);
        assert_eq!(selected_text(parser.screen(), (1, 2), (0, 1)), "ello\nwor");
        assert_eq!(selected_text(parser.screen(), (0, 1), (1, 2)), "ello\nwor");
    }

    #[test]
    fn selected_text_trims_trailing_spaces_per_line() {
        let parser = parser_with(b"hi   \r\nthere", 2, 10);
        assert_eq!(selected_text(parser.screen(), (0, 0), (0, 9)), "hi");
        assert_eq!(selected_text(parser.screen(), (0, 0), (1, 4)), "hi\nthere");
    }

    #[test]
    fn selected_text_skips_wide_continuation_cells() {
        let parser = parser_with("世界".as_bytes(), 2, 10);
        assert_eq!(selected_text(parser.screen(), (0, 0), (0, 3)), "世界");
    }

    #[test]
    fn selected_text_clamps_to_screen_bounds() {
        let parser = parser_with(b"ab", 2, 5);
        assert_eq!(selected_text(parser.screen(), (0, 0), (0, 99)), "ab");
        assert_eq!(selected_text(parser.screen(), (5, 5), (9, 9)), "");
    }

    #[test]
    fn cell_at_maps_and_clamps_pointer_position() {
        let rect = Rect::from_min_size(Pos2::new(10.0, 20.0), Vec2::new(80.0, 40.0));
        assert_eq!(cell_at(Pos2::new(10.0, 20.0), rect, 8.0, 10.0), (0, 0));
        assert_eq!(cell_at(Pos2::new(33.0, 44.0), rect, 8.0, 10.0), (2, 2));
        assert_eq!(cell_at(Pos2::new(-50.0, -50.0), rect, 8.0, 10.0), (0, 0));
        assert_eq!(cell_at(Pos2::new(500.0, 500.0), rect, 8.0, 10.0), (3, 9));
    }

    #[test]
    fn cell_at_guards_against_zero_sized_metrics() {
        let rect = Rect::from_min_size(Pos2::new(0.0, 0.0), Vec2::new(80.0, 40.0));
        assert_eq!(cell_at(Pos2::new(5.0, 5.0), rect, 0.0, 0.0), (5, 5));
    }

    fn key(algorithm: &str, fingerprint: &str) -> KnownHostKeyView {
        KnownHostKeyView { algorithm: algorithm.into(), fingerprint: fingerprint.into() }
    }

    #[test]
    fn key_info_summary_is_none_without_keys() {
        assert_eq!(key_info_summary(&[]), None);
        assert_eq!(key_info_tooltip(&[]), None);
    }

    #[test]
    fn key_info_summary_shows_algorithm_and_fingerprint() {
        let keys = vec![key("ssh-ed25519", "SHA256:abc")];
        assert_eq!(key_info_summary(&keys), Some("ssh-ed25519 SHA256:abc".to_owned()));
    }

    #[test]
    fn key_info_summary_counts_the_extra_keys() {
        let keys = vec![key("ssh-ed25519", "SHA256:abc"), key("rsa-sha2-512", "SHA256:def")];
        assert_eq!(key_info_summary(&keys), Some("ssh-ed25519 SHA256:abc +1".to_owned()));
    }

    #[test]
    fn key_info_tooltip_lists_every_fingerprint() {
        let keys = vec![key("ssh-ed25519", "SHA256:abc"), key("rsa-sha2-512", "SHA256:def")];
        let tooltip = key_info_tooltip(&keys).expect("hay claves que describir");
        assert!(tooltip.contains("ssh-ed25519  SHA256:abc"), "tooltip inesperado: {tooltip}");
        assert!(tooltip.contains("rsa-sha2-512  SHA256:def"), "tooltip inesperado: {tooltip}");
    }

    #[test]
    fn word_range_selects_the_contiguous_run_under_the_cell() {
        let parser = parser_with(b"git status --short\r\n", 2, 30);
        assert_eq!(word_range(parser.screen(), 0, 0), Some(((0, 0), (0, 2))));
        assert_eq!(word_range(parser.screen(), 0, 5), Some(((0, 4), (0, 9))));
        assert_eq!(word_range(parser.screen(), 0, 12), Some(((0, 11), (0, 17))));
    }

    #[test]
    fn word_range_returns_none_on_whitespace_and_out_of_bounds() {
        let parser = parser_with(b"ab cd\r\n", 2, 10);
        assert_eq!(word_range(parser.screen(), 0, 2), None);
        assert_eq!(word_range(parser.screen(), 1, 0), None);
        assert_eq!(word_range(parser.screen(), 9, 0), None);
    }

    #[test]
    fn shift_extends_from_the_previous_anchor() {
        let selection = Selection { anchor: (1, 2), end: (1, 5), selecting: false };
        assert_eq!(drag_anchor(Some(selection), (0, 9), true), (1, 2));
        assert_eq!(drag_anchor(Some(selection), (0, 9), false), (0, 9));
        assert_eq!(drag_anchor(None, (0, 9), true), (0, 9));
    }

    #[test]
    fn split_links_detects_several_urls_and_keeps_surrounding_text() {
        assert_eq!(
            split_links("mira https://a.com y http://b.org/x"),
            vec![
                LinkSegment::Text("mira ".into()),
                LinkSegment::Link("https://a.com".into()),
                LinkSegment::Text(" y ".into()),
                LinkSegment::Link("http://b.org/x".into()),
            ]
        );
    }

    #[test]
    fn split_links_trims_trailing_punctuation() {
        assert_eq!(
            split_links("(https://example.com)."),
            vec![
                LinkSegment::Text("(".into()),
                LinkSegment::Link("https://example.com".into()),
                LinkSegment::Text(").".into()),
            ]
        );
        assert_eq!(
            split_links("https://example.com/a?b=c#d, next"),
            vec![
                LinkSegment::Link("https://example.com/a?b=c#d".into()),
                LinkSegment::Text(", next".into()),
            ]
        );
    }

    #[test]
    fn split_links_keeps_balanced_parentheses() {
        assert_eq!(
            split_links("https://en.wikipedia.org/wiki/Foo_(bar)"),
            vec![LinkSegment::Link("https://en.wikipedia.org/wiki/Foo_(bar)".into())]
        );
    }

    #[test]
    fn split_links_preserves_newlines() {
        assert_eq!(
            split_links("uno\nhttps://a.com\ndos"),
            vec![
                LinkSegment::Text("uno\n".into()),
                LinkSegment::Link("https://a.com".into()),
                LinkSegment::Text("\ndos".into()),
            ]
        );
    }

    #[test]
    fn split_links_handles_urls_at_the_edges() {
        assert_eq!(
            split_links("https://a.com fin"),
            vec![LinkSegment::Link("https://a.com".into()), LinkSegment::Text(" fin".into()),]
        );
        assert_eq!(
            split_links("fin https://a.com"),
            vec![LinkSegment::Text("fin ".into()), LinkSegment::Link("https://a.com".into()),]
        );
        assert_eq!(split_links("https://a.com"), vec![LinkSegment::Link("https://a.com".into())]);
    }

    #[test]
    fn split_links_leaves_text_without_links_untouched() {
        assert_eq!(split_links("solo texto"), vec![LinkSegment::Text("solo texto".into())]);
        assert_eq!(split_links(""), Vec::new());
    }

    #[test]
    fn split_links_only_accepts_http_and_https() {
        let text = "ftp://a.com javascript:alert(1) file:///etc/passwd";
        assert_eq!(split_links(text), vec![LinkSegment::Text(text.into())]);
        assert_eq!(split_links("https://"), vec![LinkSegment::Text("https://".into())]);
    }

    #[test]
    fn contains_bell_detects_plain_bel_but_ignores_osc_terminators() {
        assert!(contains_bell(b"\x07"));
        assert!(contains_bell(b"hola\x07mundo"));
        assert!(!contains_bell(b"sin campana"));
        assert!(!contains_bell(b"\x1b]0;titulo\x07texto"));
    }

    #[test]
    fn long_output_collapses_by_lines_or_characters() {
        let twenty_lines: String =
            (0..COLLAPSE_MAX_LINES).map(|index| format!("l{index}\n")).collect();
        assert!(!is_long_output(&twenty_lines), "20 líneas caben sin colapsar");

        let twenty_one_lines: String =
            (0..=COLLAPSE_MAX_LINES).map(|index| format!("l{index}\n")).collect();
        assert!(is_long_output(&twenty_one_lines), "21 líneas se colapsan");

        assert!(!is_long_output(&"a".repeat(COLLAPSE_MAX_CHARS)));
        assert!(is_long_output(&"a".repeat(COLLAPSE_MAX_CHARS + 1)));

        // `len` mide bytes: 2001 'á' ocupan 4002 bytes pero son 2001 caracteres.
        assert!(!is_long_output(&"á".repeat(2_001)));
        assert!(is_long_output(&"á".repeat(COLLAPSE_MAX_CHARS + 1)));
    }

    #[test]
    fn collapsed_preview_keeps_twenty_lines_then_ellipsizes() {
        let text: String = (0..25).map(|index| format!("l{index}\n")).collect();
        let preview = collapsed_preview(&text);

        assert_eq!(preview.lines().count(), COLLAPSE_MAX_LINES);
        assert!(preview.contains("l19"));
        assert!(!preview.contains("l20"));
        assert!(preview.ends_with('…'), "preview inesperado: {preview}");
    }

    #[test]
    fn collapsed_preview_caps_characters() {
        let text = "x".repeat(COLLAPSE_MAX_CHARS + 10);
        let preview = collapsed_preview(&text);

        assert_eq!(preview.chars().count(), COLLAPSE_MAX_CHARS + 1);
        assert!(preview.ends_with('…'));
        assert_eq!(collapsed_preview("corto"), "corto");
    }

    #[test]
    fn expand_label_uses_singular_for_one_line() {
        assert_eq!(expand_label(1), "Ver más (1 línea)");
        assert_eq!(expand_label(21), "Ver más (21 líneas)");
    }

    #[test]
    fn destructive_commands_are_detected() {
        for command in [
            "rm -rf /tmp/x",
            "sudo mkfs.ext4 /dev/sdb",
            "shutdown now",
            "reboot",
            "git reset --hard HEAD",
            "dd if=/dev/zero of=/dev/sda",
        ] {
            assert!(is_destructive(command), "{command} debería pedir confirmación");
        }
        for command in ["ls -la", "git status", "echo rm", "git reset --soft HEAD~1", "df -h"] {
            assert!(!is_destructive(command), "{command} no debería pedir confirmación");
        }
    }

    #[test]
    fn rerunning_a_destructive_command_needs_a_second_click() {
        let now = Instant::now();
        let command = "rm -rf /tmp/x";

        assert!(needs_confirmation(None, command, now), "el primer clic arma el aviso");

        let armed =
            PendingRerun { command: command.to_owned(), expires: now + RERUN_CONFIRM_WINDOW };
        assert!(!needs_confirmation(Some(&armed), command, now + Duration::from_secs(1)));
        assert!(
            needs_confirmation(Some(&armed), command, now + Duration::from_secs(4)),
            "el aviso caduca a los 3 s"
        );
        assert!(needs_confirmation(Some(&armed), "ls", now), "otro comando reinicia el aviso");
    }

    #[test]
    fn rerun_is_blocked_while_the_session_cannot_take_input() {
        assert_eq!(rerun_block_reason(TabStatus::Connected, "ls"), None);

        let reason = rerun_block_reason(TabStatus::Reconnecting, "ls")
            .expect("reconectar bloquea el reenvío");
        assert!(reason.contains("reconectando"), "mensaje inesperado: {reason}");
        assert!(rerun_block_reason(TabStatus::Connecting, "ls").is_some());
        assert!(rerun_block_reason(TabStatus::Closed, "ls").is_some());
        assert!(rerun_block_reason(TabStatus::Failed, "ls").is_some());
    }

    #[test]
    fn you_messages_keep_the_exact_command() {
        let message = ChatMessage::user("git reset --hard HEAD");

        assert_eq!(message.role, ChatRole::You);
        assert_eq!(message.command.as_deref(), Some("git reset --hard HEAD"));
    }

    #[test]
    fn terminal_messages_start_collapsed_only_when_long() {
        assert!(!ChatMessage::terminal("hola").collapsed);
        assert!(ChatMessage::terminal("x".repeat(COLLAPSE_MAX_CHARS + 1)).collapsed);
        assert_eq!(ChatMessage::terminal("hola").command, None);
        assert_eq!(ChatMessage::terminal("hola").exit_code, None);
    }

    #[test]
    fn exit_chip_formats_success_failure_and_pending() {
        assert_eq!(exit_chip(Some(0)), "✓");
        assert_eq!(exit_chip(Some(1)), "✗ 1");
        assert_eq!(exit_chip(None), "…");

        assert_eq!(exit_chip_color(Some(0)), theme::green());
        assert_eq!(exit_chip_color(Some(2)), theme::red());
        assert_eq!(exit_chip_color(None), theme::amber());
    }

    #[test]
    fn copy_command_is_only_offered_when_known() {
        assert_eq!(copyable_command(None), None);
        assert_eq!(copyable_command(Some("   ")), None);
        assert_eq!(copyable_command(Some("git status")), Some("git status"));
    }

    #[test]
    fn command_end_annotates_the_last_terminal_block() {
        let mut chat = vec![
            ChatMessage::user("false"),
            ChatMessage::terminal("salida anterior"),
            ChatMessage::system("aviso"),
            ChatMessage::terminal("salida actual"),
        ];

        apply_block_metadata(&mut chat, Osc133Event::CommandEnd { exit_code: Some(1) });

        assert_eq!(chat[1].exit_code, None, "un bloque antiguo no se toca");
        assert_eq!(chat[3].exit_code, Some(1));

        // Prompt markers never erase the reported status.
        apply_block_metadata(&mut chat, Osc133Event::PromptEnd);
        apply_block_metadata(&mut chat, Osc133Event::CommandStart);
        assert_eq!(chat[3].exit_code, Some(1));
    }

    #[test]
    fn command_end_without_an_exit_code_keeps_the_block_unknown() {
        let mut chat = vec![ChatMessage::terminal("salida")];

        apply_block_metadata(&mut chat, Osc133Event::CommandEnd { exit_code: None });

        assert_eq!(chat[0].exit_code, None);
    }

    #[test]
    fn history_pushes_and_dedupes_consecutive_commands() {
        let mut history = CommandHistory::new();
        history.push("ls");
        history.push("git status");
        history.push("git status");
        assert_eq!(history.entries(), ["ls", "git status"]);

        history.push("ls");
        assert_eq!(history.entries(), ["ls", "git status", "ls"]);

        history.push("   ");
        assert_eq!(history.len(), 3);
    }

    #[test]
    fn history_caps_the_oldest_entries() {
        let mut history = CommandHistory::new();
        for index in 0..COMMAND_HISTORY_CAP + 5 {
            history.push(&format!("cmd {index}"));
        }

        assert_eq!(history.len(), COMMAND_HISTORY_CAP);
        assert_eq!(history.entries().first().map(String::as_str), Some("cmd 5"));
        assert_eq!(
            history.entries().last().map(String::as_str),
            Some(format!("cmd {}", COMMAND_HISTORY_CAP + 4).as_str())
        );
    }

    #[test]
    fn history_navigates_up_and_down_with_a_cursor() {
        let mut history = CommandHistory::new();
        history.push("uno");
        history.push("dos");

        assert_eq!(history.previous("borrador"), Some("dos".to_owned()));
        assert_eq!(history.previous("dos"), Some("uno".to_owned()));
        assert_eq!(history.previous("uno"), Some("uno".to_owned()), "el más antiguo se queda fijo");

        assert_eq!(history.next(), Some("dos".to_owned()));
        assert_eq!(history.next(), Some("borrador".to_owned()), "al final se restaura el borrador");
        assert_eq!(history.next(), None);
        assert!(!history.is_browsing());
    }

    #[test]
    fn history_cancel_restores_the_draft() {
        let mut history = CommandHistory::new();
        history.push("uno");

        assert_eq!(history.previous("mi borrador"), Some("uno".to_owned()));
        assert!(history.is_browsing());
        assert_eq!(history.cancel(), Some("mi borrador".to_owned()));
        assert!(!history.is_browsing());
        assert_eq!(history.cancel(), None);
    }

    #[test]
    fn empty_history_has_nothing_to_browse() {
        let mut history = CommandHistory::new();

        assert!(history.is_empty());
        assert!(!history.is_browsing());
        assert_eq!(history.previous("x"), None);
        assert_eq!(history.next(), None);
        assert_eq!(history.cancel(), None);
    }

    fn candidates(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn complete_matches_prefix_ignoring_case() {
        let list = candidates(&["Git status", "git pull", "ls"]);

        assert_eq!(complete("GIT S", &list, 8), vec!["Git status".to_owned()]);
        assert_eq!(complete("git", &list, 8), vec!["git pull".to_owned(), "Git status".to_owned()]);
    }

    #[test]
    fn complete_dedupes_and_caps_the_matches() {
        let list = candidates(&["git status", "git status", "git pull"]);
        assert_eq!(complete("git", &list, 8), vec!["git pull".to_owned(), "git status".to_owned()]);

        let many: Vec<String> = (0..10).map(|index| format!("cmd{index}")).collect();
        let capped = complete("cmd", &many, 3);
        assert_eq!(capped, candidates(&["cmd0", "cmd1", "cmd2"]));
    }

    #[test]
    fn complete_needs_a_prefix_and_returns_nothing_without_matches() {
        let list = candidates(&["git status", "ls"]);

        assert!(complete("", &list, 8).is_empty());
        assert!(complete("   ", &list, 8).is_empty());
        assert!(complete("zzz", &list, 8).is_empty());
    }

    #[test]
    fn completions_need_two_non_blank_characters() {
        assert!(!suggestions_visible(""));
        assert!(!suggestions_visible("  "));
        assert!(!suggestions_visible(" l "));
        assert!(suggestions_visible("ls"));
        assert!(suggestions_visible(" git"));
    }

    #[test]
    fn completion_candidates_combine_history_builtins_and_first_tokens() {
        let history = vec!["kubectl get pods".to_owned()];
        let candidates = completion_candidates(&history);

        assert!(candidates.iter().any(|candidate| candidate == "kubectl get pods"));
        assert!(candidates.iter().any(|candidate| candidate == "kubectl"));
        assert!(candidates.iter().any(|candidate| candidate == "git status"));
        assert!(candidates.iter().any(|candidate| candidate == "cargo test"));
    }

    #[test]
    fn notifications_skip_only_the_focused_visible_tab() {
        assert!(!should_notify(true, true, Some(0)));
        assert!(!should_notify(true, true, Some(1)));
        assert!(should_notify(false, true, Some(0)));
        assert!(should_notify(true, false, Some(0)));
        assert!(should_notify(false, false, None));
    }

    fn metrics_sample(
        cpu: f32,
        memory_used: u64,
        memory_total: u64,
        load: [f64; 3],
        cores: usize,
    ) -> ServerMetrics {
        ServerMetrics::new(
            cpu,
            memory_used,
            memory_total,
            Some(load),
            None,
            5.0,
            chrono::Utc::now(),
        )
        .expect("muestra de prueba válida")
        .with_per_core_cpu(vec![cpu; cores])
        .expect("núcleos de prueba válidos")
    }

    #[test]
    fn history_summary_reports_min_average_and_max() {
        let summary = history_summary(&[10.0, 20.0, 60.0]).expect("hay muestras");
        assert!((summary.min - 10.0).abs() < f32::EPSILON);
        assert!((summary.avg - 30.0).abs() < 0.01);
        assert!((summary.max - 60.0).abs() < f32::EPSILON);

        assert_eq!(history_summary(&[]), None);
        assert_eq!(history_summary(&[f32::NAN, f32::INFINITY]), None);
    }

    #[test]
    fn alerts_trigger_only_above_the_thresholds() {
        let thresholds = AlertThresholds::default();
        let hot = metrics_sample(95.0, 95, 100, [3.0, 2.0, 1.0], 2)
            .with_disk_usage(95, 100)
            .expect("disco válido");
        let mut last_fired = HashMap::new();
        let alerts = evaluate_alerts(&hot, &thresholds, &mut last_fired);

        assert_eq!(alerts.len(), 4, "CPU, RAM, carga y disco");
        let kinds: HashSet<AlertKind> = alerts.iter().map(|alert| alert.kind).collect();
        assert!(kinds.contains(&AlertKind::Cpu));
        assert!(kinds.contains(&AlertKind::Memory));
        assert!(kinds.contains(&AlertKind::Load));
        assert!(kinds.contains(&AlertKind::Disk));

        let cool = metrics_sample(10.0, 20, 100, [0.2, 0.2, 0.2], 2)
            .with_disk_usage(10, 100)
            .expect("disco válido");
        assert!(evaluate_alerts(&cool, &thresholds, &mut HashMap::new()).is_empty());
    }

    #[test]
    fn alerts_are_deduped_during_the_cooldown() {
        let thresholds = AlertThresholds::default();
        let hot = metrics_sample(95.0, 95, 100, [3.0, 2.0, 1.0], 2)
            .with_disk_usage(95, 100)
            .expect("disco válido");
        let mut last_fired = HashMap::new();

        assert_eq!(evaluate_alerts(&hot, &thresholds, &mut last_fired).len(), 4);
        assert!(evaluate_alerts(&hot, &thresholds, &mut last_fired).is_empty());
    }

    #[test]
    fn alerts_fire_again_once_the_cooldown_elapsed() {
        let thresholds = AlertThresholds::default();
        let hot = metrics_sample(95.0, 50, 100, [0.1, 0.1, 0.1], 2);
        let mut last_fired = HashMap::new();

        assert_eq!(evaluate_alerts(&hot, &thresholds, &mut last_fired).len(), 1);
        assert!(evaluate_alerts(&hot, &thresholds, &mut last_fired).is_empty());

        last_fired
            .insert(AlertKind::Cpu, Instant::now() - (ALERT_COOLDOWN + Duration::from_secs(1)));
        let alerts = evaluate_alerts(&hot, &thresholds, &mut last_fired);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].kind, AlertKind::Cpu);
    }

    #[test]
    fn polling_requires_visibility_focus_and_due_time() {
        assert!(should_poll(true, true, true));
        assert!(!should_poll(false, true, true), "pestaña oculta");
        assert!(!should_poll(true, false, true), "ventana sin foco");
        assert!(!should_poll(true, true, false), "todavía no toca");
        assert!(!should_poll(false, false, false));
    }

    #[test]
    fn metrics_history_is_bounded_to_the_cap() {
        let mut state = MetricsState::new();
        for _ in 0..(METRICS_HISTORY_CAP + 5) {
            state.record(metrics_sample(10.0, 1, 2, [0.1, 0.1, 0.1], 1));
        }

        assert_eq!(state.history.len(), METRICS_HISTORY_CAP);
        assert_eq!(state.history_times.len(), METRICS_HISTORY_CAP);
    }

    #[test]
    fn long_commands_use_the_threshold() {
        assert!(!is_long_command(None));
        assert!(!is_long_command(Some(Duration::from_secs(1))));
        assert!(is_long_command(Some(LONG_COMMAND_THRESHOLD)));
        assert!(is_long_command(Some(LONG_COMMAND_THRESHOLD + Duration::from_secs(1))));
    }

    #[test]
    fn notification_body_includes_command_exit_and_duration() {
        let body = notification_body(Some("make"), Some(2), Some(Duration::from_secs(12)));
        assert!(body.contains("make"), "cuerpo: {body}");
        assert!(body.contains('2'), "cuerpo: {body}");
        assert!(body.contains("12"), "cuerpo: {body}");
        assert_eq!(notification_body(None, None, None), "El comando terminó.");
    }

    #[test]
    fn markdown_export_wraps_output_and_escapes_fences() {
        let mut terminal = ChatMessage::terminal("antes ``` dentro");
        terminal.command = Some("printf".into());
        terminal.exit_code = Some(0);
        terminal.created_at = None;
        let mut you = ChatMessage::user("printf");
        you.created_at = None;
        let messages = vec![you, terminal];

        let markdown = markdown_transcript(&messages);
        assert!(markdown.starts_with("# Conversación"));
        assert!(markdown.contains("## Tú"));
        assert!(markdown.contains("## Terminal"));
        assert!(markdown.contains("$ printf"));
        assert!(markdown.contains("````console"), "markdown: {markdown}");
        assert!(markdown.contains("Estado:"));
    }

    #[test]
    fn empty_conversation_exports_only_the_heading() {
        assert_eq!(markdown_transcript(&[]), "# Conversación\n");
    }

    #[test]
    fn export_file_names_are_slugified() {
        assert_eq!(
            export_file_name("Prod · web", "20260101-120000"),
            "conversation-prod-web-20260101-120000.md"
        );
        assert_eq!(export_file_name("", "x"), "conversation-sesion-x.md");
    }

    #[test]
    fn code_fence_grows_past_inner_backticks() {
        assert_eq!(code_fence("plain"), "```");
        assert_eq!(code_fence("a ``` b"), "````");
        assert_eq!(code_fence("````"), "`````");
    }

    #[test]
    fn ime_commit_sends_utf8_bytes() {
        let event = Event::Ime(ImeEvent::Commit("ñandú 世界".to_owned()));
        assert_eq!(ime_bytes(&event), Some("ñandú 世界".as_bytes().to_vec()));
    }

    #[test]
    fn ime_preedit_is_shown_but_never_sent() {
        let event = Event::Ime(ImeEvent::Preedit {
            text: "にほん".to_owned(),
            active_range_chars: Some(0..2),
        });
        assert_eq!(ime_bytes(&event), None);
    }

    #[test]
    fn ime_cancel_and_plain_events_send_nothing() {
        let cancelled =
            Event::Ime(ImeEvent::Preedit { text: String::new(), active_range_chars: None });
        assert_eq!(ime_bytes(&cancelled), None);
        assert_eq!(ime_bytes(&Event::Ime(ImeEvent::Commit(String::new()))), None);
        assert_eq!(ime_bytes(&Event::Text("a".to_owned())), None);
    }

    #[test]
    fn enter_is_held_while_composing() {
        assert!(key_is_blocked_by_composition(Key::Enter, "に"));
        assert!(!key_is_blocked_by_composition(Key::Enter, ""));
        assert!(!key_is_blocked_by_composition(Key::A, "に"));
    }

    #[test]
    fn detects_each_image_protocol() {
        assert_eq!(
            detect_image_protocol(b"\x1b_Ga=T,f=100;AAAA\x1b\\"),
            Some(ImageProtocol::Kitty)
        );
        assert_eq!(
            detect_image_protocol(b"\x1b]1337;File=inline=1:AAAA\x07"),
            Some(ImageProtocol::Iterm2)
        );
        assert_eq!(
            detect_image_protocol(b"\x1bPq#0;2;0;0;0#0~~@@\x1b\\"),
            Some(ImageProtocol::Sixel)
        );
    }

    #[test]
    fn plain_text_has_no_image_protocol() {
        assert_eq!(detect_image_protocol(b"hola mundo\n"), None);
        assert_eq!(detect_image_protocol(b"\x1b[1;32mverde\x1b[0m"), None);
        assert_eq!(detect_image_protocol(b""), None);
    }

    #[test]
    fn image_placeholders_are_capped_per_block() {
        assert_eq!(
            image_placeholder_for_block(0, ImageProtocol::Kitty),
            Some("[imagen kitty]".to_owned())
        );
        assert_eq!(
            image_placeholder_for_block(MAX_IMAGE_PLACEHOLDERS_PER_BLOCK - 1, ImageProtocol::Sixel),
            Some("[imagen sixel]".to_owned())
        );
        assert_eq!(
            image_placeholder_for_block(MAX_IMAGE_PLACEHOLDERS_PER_BLOCK, ImageProtocol::Iterm2),
            None
        );
        assert!(is_image_placeholder("[imagen iTerm2]"));
        assert!(!is_image_placeholder("imagen kitty"));
    }

    /// 1×1 transparent PNG used to exercise the decoder and both protocols.
    const PNG_1PX: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

    fn decoded_png() -> Vec<u8> {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.decode(PNG_1PX).expect("PNG de prueba válido")
    }

    #[test]
    fn parses_an_iterm2_png() {
        let chunk = format!("\x1b]1337;File=inline=1;size=68:{PNG_1PX}\x07");
        let image = parse_inline_image(chunk.as_bytes()).expect("imagen iTerm2");
        assert_eq!(image.protocol, ImageProtocol::Iterm2);
        assert_eq!(image.format, ImageFormat::Png);
        assert_eq!(image.bytes(), decoded_png().as_slice());
        assert_eq!(image.byte_len(), decoded_png().len());
    }

    #[test]
    fn parses_a_single_frame_kitty_png() {
        let chunk = format!("\x1b_Ga=T,f=100,m=0;{PNG_1PX}\x1b\\");
        let image = parse_inline_image(chunk.as_bytes()).expect("imagen kitty");
        assert_eq!(image.protocol, ImageProtocol::Kitty);
        assert_eq!(image.format, ImageFormat::Png);
        assert_eq!(image.bytes(), decoded_png().as_slice());
    }

    #[test]
    fn rejects_bad_base64_and_unknown_formats() {
        assert!(parse_inline_image(b"\x1b]1337;File=inline=1:!!!!\x07").is_none());
        assert!(parse_inline_image(b"\x1b_Gf=100;!!!!\x1b\\").is_none());
        // base64("hola") decodes, but it is not a supported image container.
        assert!(parse_inline_image(b"\x1b]1337;File=inline=1:aG9sYQ==\x07").is_none());
    }

    #[test]
    fn rejects_images_over_two_mebibytes() {
        let payload = "A".repeat((MAX_INLINE_IMAGE_BYTES / 3 + 2) * 4);
        let iterm2 = format!("\x1b]1337;File=inline=1:{payload}\x07");
        assert!(parse_inline_image(iterm2.as_bytes()).is_none());
        let kitty = format!("\x1b_Gf=100;{payload}\x1b\\");
        assert!(parse_inline_image(kitty.as_bytes()).is_none());
    }

    #[test]
    fn ignores_plain_text_sixel_and_multichunk_kitty() {
        assert!(parse_inline_image(b"hola mundo\n").is_none());
        assert!(parse_inline_image(b"\x1b[1;32mverde\x1b[0m").is_none());
        let sixel = b"\x1bPq#0;2;0;0;0#0~~@@\x1b\\";
        assert!(parse_inline_image(sixel).is_none());
        let multichunk = format!("\x1b_Gf=100,m=1;{PNG_1PX}\x1b\\");
        assert!(parse_inline_image(multichunk.as_bytes()).is_none());
    }

    #[test]
    fn inline_images_are_capped_per_block() {
        let mut tab = test_tab();
        let chunk = format!("\x1b_Gf=100;{PNG_1PX}\x1b\\");
        for _ in 0..(MAX_INLINE_IMAGES_PER_BLOCK + 2) {
            tab.append_output(chunk.as_bytes());
        }
        let block = tab.chat.last().expect("bloque terminal");
        assert_eq!(block.role, ChatRole::Terminal);
        assert_eq!(block.images.len(), MAX_INLINE_IMAGES_PER_BLOCK);
        // Image bytes never leak into the copyable/exportable text.
        assert!(!block.text.contains(PNG_1PX));
        assert!(!transcript(&tab.chat).contains(PNG_1PX));
    }

    #[test]
    fn texture_keys_are_stable_per_image_bytes() {
        assert_eq!(image_texture_key(b"uno"), image_texture_key(b"uno"));
        assert_ne!(image_texture_key(b"uno"), image_texture_key(b"dos"));
    }

    #[test]
    fn image_fit_preserves_aspect_and_never_upscales() {
        assert_eq!(fit_image_size(640, 320, MAX_RENDERED_IMAGE_SIDE), Vec2::new(320.0, 160.0));
        let tall = fit_image_size(200, 800, MAX_RENDERED_IMAGE_SIDE);
        assert!((tall.x - 80.0).abs() < 0.01);
        assert!((tall.y - MAX_RENDERED_IMAGE_SIDE).abs() < 0.01);
        assert_eq!(fit_image_size(100, 50, MAX_RENDERED_IMAGE_SIDE), Vec2::new(100.0, 50.0));
        assert_eq!(fit_image_size(0, 50, MAX_RENDERED_IMAGE_SIDE), Vec2::ZERO);
        assert_eq!(fit_image_size(50, 50, 0.0), Vec2::ZERO);
    }

    #[test]
    fn decodes_a_valid_png_for_the_texture() {
        let image = decode_inline_image(&decoded_png()).expect("PNG válido");
        assert_eq!(image.resolution(), [1, 1]);
    }

    #[test]
    fn classifies_error_warning_path_and_plain_lines() {
        assert_eq!(classify_line("error: no se pudo compilar"), LineKind::Error);
        assert_eq!(classify_line("  ERROR: fallo"), LineKind::Error);
        assert_eq!(classify_line("warning: variable sin usar"), LineKind::Warning);
        assert_eq!(classify_line("warn: revisa esto"), LineKind::Warning);
        assert_eq!(classify_line("./src/main.rs"), LineKind::Path);
        assert_eq!(classify_line("/var/log/syslog"), LineKind::Path);
        assert_eq!(classify_line("~/notas.txt"), LineKind::Path);
        assert_eq!(classify_line("hola mundo"), LineKind::Plain);
        assert_eq!(classify_line("usa ./src/main.rs"), LineKind::Plain);
        assert_eq!(classify_line("/"), LineKind::Plain);
    }

    #[test]
    fn visible_range_shows_the_whole_chat_when_it_fits() {
        assert_eq!(visible_range(0, 200, 0), 0..0);
        assert_eq!(visible_range(100, 200, 0), 0..100);
        assert_eq!(visible_range(200, 200, 0), 0..200);
    }

    #[test]
    fn visible_range_keeps_only_the_newest_page() {
        assert_eq!(visible_range(500, 200, 0), 300..500);
        assert_eq!(visible_range(10_000, 200, 0), 9_800..10_000);
    }

    #[test]
    fn visible_range_reveals_older_pages_on_demand() {
        assert_eq!(visible_range(500, 200, 1), 100..500);
        assert_eq!(visible_range(500, 200, 2), 0..500, "las páginas extra se recortan");
        assert_eq!(visible_range(10_000, 200, 49), 0..10_000);
    }

    #[test]
    fn visible_range_never_divides_by_zero() {
        assert_eq!(visible_range(10, 0, 0), 9..10, "la ventana mínima es un mensaje");
        assert_eq!(visible_range(10, 0, 1), 8..10);
    }

    #[test]
    fn visible_range_saturates_with_absurd_page_counts() {
        assert_eq!(visible_range(10, 200, usize::MAX), 0..10);
    }

    #[test]
    fn resize_is_sent_after_eighty_milliseconds_of_stability() {
        let now = Instant::now();
        let size = Some((50, 200));

        assert_eq!(debounced_size(now, None, None), None);
        assert_eq!(debounced_size(now, size, None), None);

        let changed = now;
        assert_eq!(
            debounced_size(now + Duration::from_millis(79), size, Some(changed)),
            None,
            "un cambio reciente aún no se envía"
        );
        assert_eq!(debounced_size(now + RESIZE_DEBOUNCE, size, Some(changed)), Some((50, 200)));
        assert_eq!(
            debounced_size(now + Duration::from_secs(1), size, Some(changed)),
            Some((50, 200))
        );
    }

    #[test]
    fn a_new_change_restarts_the_resize_debounce() {
        let now = Instant::now();
        let size = Some((40, 120));
        let changed = now + Duration::from_millis(70);

        assert_eq!(
            debounced_size(now + RESIZE_DEBOUNCE, size, Some(changed)),
            None,
            "el temporizador se reinicia con cada tamaño"
        );
        assert_eq!(debounced_size(changed + RESIZE_DEBOUNCE, size, Some(changed)), Some((40, 120)));
    }

    #[test]
    fn resize_debounce_tolerates_a_clock_that_goes_backwards() {
        let now = Instant::now();
        assert_eq!(
            debounced_size(now, Some((10, 10)), Some(now + Duration::from_millis(10))),
            None
        );
    }

    fn test_tab() -> SessionTab {
        let (_sender, events) = mpsc::channel();
        SessionTab::new(
            SessionId::new(),
            None,
            "test".to_owned(),
            "host".to_owned(),
            events,
            24,
            80,
        )
    }

    fn chat_chars_of(tab: &SessionTab) -> usize {
        tab.chat.iter().map(|message| message.text.len()).sum()
    }

    #[test]
    fn scrollback_starts_at_the_default_capacity() {
        let tab = test_tab();
        assert_eq!(tab.scrollback(), SCROLLBACK_DEFAULT);
        assert_eq!(tab.parser.screen().scrollback_capacity(), SCROLLBACK_DEFAULT);
        assert_eq!(scrollback_label(SCROLLBACK_DEFAULT), "2k");
        assert_eq!(scrollback_label(100_000), "100k");
        assert_eq!(scrollback_label(500), "500");
    }

    #[test]
    fn scrollback_is_clamped_and_rebuilds_the_parser_at_the_same_size() {
        let mut tab = test_tab();
        tab.set_scrollback(10);
        assert_eq!(tab.scrollback(), SCROLLBACK_MIN);
        assert_eq!(tab.parser.screen().scrollback_capacity(), SCROLLBACK_MIN);
        let (rows, cols) = tab.parser.screen().size();
        assert_eq!((rows.get(), cols.get()), (24, 80), "el tamaño no cambia");

        tab.set_scrollback(1_000_000);
        assert_eq!(tab.scrollback(), SCROLLBACK_MAX);
        assert_eq!(tab.parser.screen().scrollback_capacity(), SCROLLBACK_MAX);
        let (rows, cols) = tab.parser.screen().size();
        assert_eq!((rows.get(), cols.get()), (24, 80));
    }

    #[test]
    fn setting_the_same_scrollback_keeps_the_grid() {
        let mut tab = test_tab();
        tab.parser.process(b"contenido");
        let capacity = tab.parser.screen().scrollback_capacity();

        tab.set_scrollback(capacity);

        assert_eq!(tab.scrollback(), capacity);
        assert_eq!(selected_text(tab.parser.screen(), (0, 0), (0, 8)), "contenido");
    }

    #[test]
    fn changing_scrollback_drops_the_current_grid() {
        let mut tab = test_tab();
        tab.parser.process(b"contenido");

        tab.set_scrollback(SCROLLBACK_MIN);

        assert_eq!(selected_text(tab.parser.screen(), (0, 0), (0, 8)), "");
    }

    #[test]
    fn append_and_system_messages_keep_the_char_counter_exact() {
        let mut tab = test_tab();
        assert_eq!(tab.chat_chars, chat_chars_of(&tab));

        tab.append_terminal_text("hola");
        assert_eq!(tab.chat_chars, chat_chars_of(&tab));
        assert_eq!(tab.chat_chars, "Conectando…".len() + "hola".len());

        tab.append_terminal_text(" mundo");
        assert_eq!(tab.chat_chars, chat_chars_of(&tab));

        tab.push_system("aviso");
        assert_eq!(tab.chat_chars, chat_chars_of(&tab));
    }

    #[test]
    fn trim_evicts_in_batches_up_to_the_cap() {
        let mut tab = test_tab();
        tab.chat.clear();
        tab.chat_chars = 0;
        for index in 0..400 {
            let text = format!("{index:0>500}");
            tab.chat_chars += text.len();
            tab.chat.push(ChatMessage::terminal(text));
        }
        assert_eq!(tab.chat_chars, 400 * 500);

        // One pass may only evict CHAT_TRIM_BATCH messages, so a big overflow
        // converges over successive appends/trims instead of blocking a frame.
        tab.trim_chat();
        assert_eq!(tab.chat.len(), 400 - CHAT_TRIM_BATCH);
        assert!(tab.chat_chars > CHAT_MAX_CHARS);
        assert_eq!(tab.chat_chars, chat_chars_of(&tab));

        let mut passes = 0;
        while tab.chat_chars > CHAT_MAX_CHARS && tab.chat.len() > 1 {
            tab.trim_chat();
            passes += 1;
            assert!(passes < 100, "trim no converge");
        }
        assert_eq!(tab.chat_chars, CHAT_MAX_CHARS, "240 x 500 bytes");
        assert_eq!(tab.chat.len(), 240);
        assert_eq!(tab.chat_chars, chat_chars_of(&tab));
    }

    #[test]
    fn trim_keeps_a_single_message_larger_than_the_budget() {
        let mut tab = test_tab();
        tab.chat.clear();
        tab.chat_chars = 0;
        let oversized = "x".repeat(CHAT_MAX_CHARS + 5_000);
        tab.chat_chars += "ls".len();
        tab.chat.push(ChatMessage::user("ls"));
        tab.chat_chars += oversized.len();
        tab.chat.push(ChatMessage::terminal(oversized.clone()));

        tab.trim_chat();

        assert_eq!(tab.chat.len(), 1, "nunca se vacía el chat");
        assert_eq!(tab.chat[0].text, oversized);
        assert_eq!(tab.chat_chars, oversized.len());
        assert_eq!(tab.chat_chars, chat_chars_of(&tab));
    }

    #[test]
    fn trim_counts_utf8_bytes_not_chars() {
        let mut tab = test_tab();
        tab.chat.clear();
        tab.chat_chars = 0;
        let chunk = "á".repeat(200);
        for _ in 0..350 {
            tab.chat_chars += chunk.len();
            tab.chat.push(ChatMessage::terminal(chunk.clone()));
        }
        assert_eq!(tab.chat_chars, 350 * 400, "cada 'á' ocupa dos bytes");

        let mut passes = 0;
        while tab.chat_chars > CHAT_MAX_CHARS && tab.chat.len() > 1 {
            tab.trim_chat();
            passes += 1;
            assert!(passes < 100, "trim no converge");
        }
        assert!(tab.chat_chars <= CHAT_MAX_CHARS);
        assert_eq!(tab.chat_chars, chat_chars_of(&tab));
        let chars: usize = tab.chat.iter().map(|message| message.text.chars().count()).sum();
        assert_eq!(chars * 2, tab.chat_chars, "el presupuesto se mide en bytes");
    }

    #[test]
    fn appending_unicode_uses_byte_lengths() {
        let mut tab = test_tab();
        tab.append_terminal_text(&"á".repeat(10));
        assert_eq!(tab.chat_chars, chat_chars_of(&tab));
        assert_eq!(tab.chat.last().map(|message| message.text.len()), Some("á".repeat(10).len()));
    }

    #[test]
    fn shell_integration_script_emits_osc7_and_osc133_for_bash_and_zsh() {
        for shell in [ShellKind::Bash, ShellKind::Zsh] {
            let script = shell_integration_script(shell);

            for marker in ["133;A", "133;B", "133;C", "133;D;exit="] {
                assert!(script.contains(marker), "{} sin {marker}", shell.label());
            }
            assert!(script.contains("7;file://"), "{} sin OSC 7", shell.label());
            assert!(script.contains("allow-passthrough"), "{} sin nota de tmux", shell.label());
            assert!(!script.contains("eval"), "{} no debe usar eval", shell.label());
            assert!(script.contains("\"$PWD\""), "{} debe entrecomillar el cwd", shell.label());
        }

        assert!(shell_integration_script(ShellKind::Bash).contains("PROMPT_COMMAND"));
        assert!(shell_integration_script(ShellKind::Zsh).contains("add-zsh-hook"));
    }

    #[test]
    fn window_match_counts_align_with_the_visible_range() {
        let matches = [
            SearchMatch { message: 5, start: 0, end: 1 },
            SearchMatch { message: 5, start: 2, end: 3 },
            SearchMatch { message: 7, start: 0, end: 1 },
            SearchMatch { message: 12, start: 0, end: 1 },
        ];

        assert_eq!(window_match_counts(&matches, &(5..9), 4), vec![2, 0, 1, 0]);
        assert_eq!(window_match_counts(&matches, &(0..3), 3), vec![0, 0, 0]);
        assert_eq!(window_match_counts(&[], &(0..2), 2), vec![0, 0]);
    }

    #[test]
    fn scan_key_invalidates_on_chat_or_query_changes() {
        let base = ChatScanKey::new(1, 3, 10, "ls", false);

        assert_eq!(base, ChatScanKey::new(1, 3, 10, "ls", false));
        assert_ne!(base, ChatScanKey::new(2, 3, 10, "ls", false), "revisión");
        assert_ne!(base, ChatScanKey::new(1, 4, 10, "ls", false), "mensajes");
        assert_ne!(base, ChatScanKey::new(1, 3, 11, "ls", false), "bytes");
        assert_ne!(base, ChatScanKey::new(1, 3, 10, "Ls", false), "query");
        assert_ne!(base, ChatScanKey::new(1, 3, 10, "ls", true), "mayúsculas");
    }

    #[test]
    fn search_scan_refreshes_when_output_arrives() {
        let mut tab = test_tab();
        tab.search_open = true;
        tab.search = "hola".to_owned();

        tab.append_terminal_text("hola");
        tab.refresh_search();
        assert_eq!(tab.search_matches.len(), 1);

        tab.append_terminal_text(" hola");
        tab.refresh_search();
        assert_eq!(tab.search_matches.len(), 2, "el nuevo texto invalida la caché");

        // A cache hit keeps the matches without moving the selection.
        let current = tab.search_current;
        tab.refresh_search();
        assert_eq!(tab.search_current, current);
        assert_eq!(tab.search_matches.len(), 2);
    }

    #[test]
    fn metrics_csv_has_a_header_and_one_row_per_sample() {
        let sample = ServerMetrics::new(
            12.5,
            4_000,
            10_000,
            Some([0.5, 0.4, 0.3]),
            Some(3600),
            15.0,
            chrono::Utc::now(),
        )
        .unwrap();
        let csv = metrics_csv(std::slice::from_ref(&sample));
        let mut lines = csv.lines();
        assert_eq!(lines.next(), Some(METRICS_CSV_HEADER));
        let row = lines.next().expect("una fila");
        assert!(row.starts_with(&sample.captured_at().to_rfc3339()), "fila: {row}");
        assert!(row.contains("12.5"));
        assert_eq!(lines.count(), 0);
    }

    #[test]
    fn metrics_csv_quotes_cells_and_handles_empty_history() {
        assert_eq!(metrics_csv(&[]), format!("{METRICS_CSV_HEADER}\n"));
        assert_eq!(csv_cell("a,b"), "\"a,b\"");
        assert_eq!(csv_cell("a\"b"), "\"a\"\"b\"");
    }

    #[test]
    fn probe_hints_are_specific_per_class() {
        assert!(probe_error_hint(ProbeErrorClass::PermissionDenied).contains("permisos"));
        assert!(probe_error_hint(ProbeErrorClass::Unsupported).contains("soportado"));
        assert!(probe_error_hint(ProbeErrorClass::Network).contains("conexión"));
        assert!(probe_error_hint(ProbeErrorClass::Timeout).contains("tiempo"));
    }

    #[test]
    fn metrics_interval_is_clamped() {
        let mut state = MetricsState::new();
        state.set_interval(10);
        assert_eq!(state.interval_seconds, 10);
        state.set_interval(0);
        assert_eq!(state.interval_seconds, 1);
        state.set_interval(9_999);
        assert_eq!(state.interval_seconds, 300);
    }

    #[test]
    fn custom_thresholds_drive_the_alert_banner() {
        let mut state = MetricsState::new();
        state.set_thresholds(AlertThresholds { cpu_percent: 50.0, ..AlertThresholds::default() });
        let sample =
            ServerMetrics::new(75.0, 1_000, 10_000, None, None, 1.0, chrono::Utc::now()).unwrap();
        state.record(sample);
        assert!(
            matches!(state.last_alert, Some((Alert { kind: AlertKind::Cpu, .. }, _))),
            "un umbral de 50 % debe disparar con 75 %"
        );
    }
}
