use crate::i18n::Lang;
use std::{
    io,
    path::{Path, PathBuf},
};

use egui::{Align2, Color32, Context, FontId, Frame, RichText, Sense, Stroke, Ui, Vec2, Visuals};

/// File name of the persisted appearance settings.
pub const SETTINGS_FILE: &str = "ui-settings.conf";

/// Smallest monospace/body font size accepted by the settings UI.
pub const MIN_FONT_SIZE: u16 = 10;
/// Largest monospace/body font size accepted by the settings UI.
pub const MAX_FONT_SIZE: u16 = 24;
/// Default font size for the body text and the terminal/chat monospace.
pub const DEFAULT_FONT_SIZE: u16 = 14;
/// Sizes offered by the appearance combo box. Any value in
/// [`MIN_FONT_SIZE`]..=[`MAX_FONT_SIZE`] is nevertheless accepted.
pub const FONT_SIZE_CHOICES: [u16; 6] = [12, 14, 16, 18, 20, 24];

/// Runtime-selectable palette family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeKind {
    /// The original dark, Termius/iTerm2-inspired look.
    #[default]
    Oscuro,
    /// Light surfaces with dark text.
    Claro,
    /// Black background and maximum-contrast foreground colours.
    AltoContraste,
}

impl ThemeKind {
    /// Every theme offered in the appearance combo box, in display order.
    pub const ALL: [Self; 3] = [Self::Oscuro, Self::Claro, Self::AltoContraste];

    /// Stable identifier used by the persisted settings file.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Oscuro => "oscuro",
            Self::Claro => "claro",
            Self::AltoContraste => "alto-contraste",
        }
    }

    /// Spanish label shown in the UI.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Oscuro => "Oscuro",
            Self::Claro => "Claro",
            Self::AltoContraste => "Alto contraste",
        }
    }

    /// Parses a persisted identifier or label. Unknown values return `None` so
    /// callers can keep the previous theme instead of failing to start.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let normalized = raw.trim().to_lowercase().replace(['_', ' '], "-");
        match normalized.as_str() {
            "oscuro" | "dark" => Some(Self::Oscuro),
            "claro" | "light" => Some(Self::Claro),
            "alto-contraste" | "altocontraste" | "high-contrast" => Some(Self::AltoContraste),
            _ => None,
        }
    }
}

/// A complete palette plus the typography size used by the UI and terminals.
///
/// The palette is a value type: `ArkaApp` stores the selected theme and passes
/// it to [`apply`], so there is no global mutable appearance state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    pub kind: ThemeKind,
    pub font_size: u16,
    pub bg: Color32,
    pub panel: Color32,
    pub card: Color32,
    pub input: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub term_bg: Color32,
    pub term_fg: Color32,
    pub green: Color32,
    pub amber: Color32,
    pub red: Color32,
    pub hover: Color32,
    pub active: Color32,
}

const DARK: Theme = Theme {
    kind: ThemeKind::Oscuro,
    font_size: DEFAULT_FONT_SIZE,
    bg: Color32::from_rgb(8, 10, 14),
    panel: Color32::from_rgb(13, 16, 22),
    card: Color32::from_rgb(20, 24, 33),
    input: Color32::from_rgb(16, 20, 28),
    text: Color32::from_rgb(227, 233, 243),
    muted: Color32::from_rgb(137, 148, 166),
    term_bg: Color32::from_rgb(9, 11, 16),
    term_fg: Color32::from_rgb(214, 222, 235),
    green: Color32::from_rgb(52, 211, 153),
    amber: Color32::from_rgb(251, 191, 36),
    red: Color32::from_rgb(248, 113, 113),
    hover: Color32::from_rgb(31, 37, 48),
    active: Color32::from_rgb(40, 47, 61),
};

const LIGHT: Theme = Theme {
    kind: ThemeKind::Claro,
    font_size: DEFAULT_FONT_SIZE,
    bg: Color32::from_rgb(245, 247, 250),
    panel: Color32::from_rgb(255, 255, 255),
    card: Color32::from_rgb(238, 241, 246),
    input: Color32::from_rgb(255, 255, 255),
    // All pairs below keep WCAG AA (>= 4.5:1) against bg/panel/card/input.
    text: Color32::from_rgb(20, 26, 36),
    muted: Color32::from_rgb(84, 95, 112),
    term_bg: Color32::from_rgb(250, 251, 253),
    term_fg: Color32::from_rgb(20, 26, 36),
    green: Color32::from_rgb(5, 122, 85),
    amber: Color32::from_rgb(140, 90, 0),
    red: Color32::from_rgb(176, 32, 32),
    hover: Color32::from_rgb(224, 229, 238),
    active: Color32::from_rgb(210, 218, 230),
};

const HIGH_CONTRAST: Theme = Theme {
    kind: ThemeKind::AltoContraste,
    font_size: DEFAULT_FONT_SIZE,
    bg: Color32::BLACK,
    panel: Color32::BLACK,
    card: Color32::from_rgb(16, 16, 16),
    input: Color32::BLACK,
    text: Color32::WHITE,
    muted: Color32::from_rgb(210, 210, 210),
    term_bg: Color32::BLACK,
    term_fg: Color32::WHITE,
    green: Color32::from_rgb(0, 255, 140),
    amber: Color32::from_rgb(255, 214, 0),
    red: Color32::from_rgb(255, 90, 90),
    hover: Color32::from_rgb(40, 40, 40),
    active: Color32::from_rgb(70, 70, 70),
};

impl Theme {
    /// Returns the palette for `kind` with the default font size.
    #[must_use]
    pub const fn of(kind: ThemeKind) -> Self {
        match kind {
            ThemeKind::Oscuro => DARK,
            ThemeKind::Claro => LIGHT,
            ThemeKind::AltoContraste => HIGH_CONTRAST,
        }
    }

    /// Replaces the palette while preserving the selected font size.
    pub fn set_kind(&mut self, kind: ThemeKind) {
        let size = self.font_size;
        *self = Self::of(kind);
        self.font_size = clamp_font_size(size);
    }

    /// Replaces the font size, clamping it to the accepted range.
    pub fn set_font_size(&mut self, size: u16) {
        self.font_size = clamp_font_size(size);
    }
}

/// Clamps a font size into [`MIN_FONT_SIZE`]..=[`MAX_FONT_SIZE`].
#[must_use]
pub fn clamp_font_size(size: u16) -> u16 {
    size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE)
}

// ---------------------------------------------------------------------------
// Active palette accessors
//
// Terminal/chat code reads the palette through these functions so the selected
// theme applies without threading `Theme` through every render function.
// ---------------------------------------------------------------------------

static CURRENT: std::sync::OnceLock<std::sync::RwLock<Theme>> = std::sync::OnceLock::new();

/// Stores the active palette.
pub fn set_current(theme: Theme) {
    let lock = CURRENT.get_or_init(|| std::sync::RwLock::new(DARK));
    if let Ok(mut current) = lock.write() {
        *current = theme;
    }
}

#[must_use]
pub fn current() -> Theme {
    CURRENT.get_or_init(|| std::sync::RwLock::new(DARK)).read().map(|theme| *theme).unwrap_or(DARK)
}

#[must_use]
pub fn card() -> Color32 {
    current().card
}
#[must_use]
pub fn text() -> Color32 {
    current().text
}
#[must_use]
pub fn muted() -> Color32 {
    current().muted
}
#[must_use]
pub fn term_bg() -> Color32 {
    current().term_bg
}
#[must_use]
pub fn term_fg() -> Color32 {
    current().term_fg
}
#[must_use]
pub fn green() -> Color32 {
    current().green
}
#[must_use]
pub fn amber() -> Color32 {
    current().amber
}
#[must_use]
pub fn red() -> Color32 {
    current().red
}
pub const DEFAULT_ACCENT: Color32 = Color32::from_rgb(45, 212, 191);

/// Appearance chosen by the user: theme family plus font size, and the active
/// profile id (ARK-405) persisted so the same profile is selected on restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiSettings {
    pub theme: ThemeKind,
    pub font_size: u16,
    pub active_profile: Option<String>,
    /// UI language (ARK-409).
    pub language: Lang,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            theme: ThemeKind::Oscuro,
            font_size: DEFAULT_FONT_SIZE,
            active_profile: None,
            language: Lang::Es,
        }
    }
}

impl UiSettings {
    #[must_use]
    pub fn with_active_profile(mut self, id: Option<String>) -> Self {
        self.active_profile = id;
        self
    }

    #[must_use]
    pub fn from_theme(theme: Theme) -> Self {
        Self {
            theme: theme.kind,
            font_size: clamp_font_size(theme.font_size),
            active_profile: None,
            language: Lang::Es,
        }
    }

    #[must_use]
    pub fn with_language(mut self, language: Lang) -> Self {
        self.language = language;
        self
    }

    #[must_use]
    pub fn to_theme(&self) -> Theme {
        Theme::of(self.theme).with_font_size(self.font_size)
    }

    /// Parses the tiny `key=value` settings file. Unknown keys and invalid
    /// values are ignored, so a damaged file never prevents startup.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        let mut settings = Self::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match key.trim().to_lowercase().as_str() {
                "theme" | "tema" => {
                    if let Some(kind) = ThemeKind::parse(value) {
                        settings.theme = kind;
                    }
                }
                "font_size" | "font-size" | "fuente" | "tamaño" => {
                    if let Ok(size) = value.trim().parse::<u16>() {
                        settings.font_size = clamp_font_size(size);
                    }
                }
                "active_profile" | "active-profile" | "perfil_activo" => {
                    let id = value.trim();
                    if !id.is_empty() {
                        settings.active_profile = Some(id.to_owned());
                    }
                }
                "language" | "lang" | "idioma" => {
                    if let Some(lang) = Lang::parse(value) {
                        settings.language = lang;
                    }
                }
                _ => {}
            }
        }
        settings
    }

    /// Serializes the settings file. The format is intentionally trivial: no
    /// extra dependency is needed and unknown future keys can be ignored.
    #[must_use]
    pub fn render(&self) -> String {
        let mut text = format!(
            "theme={}\nfont_size={}\nlanguage={}\n",
            self.theme.id(),
            self.font_size,
            self.language.id()
        );
        if let Some(id) = self.active_profile.as_deref().map(str::trim).filter(|id| !id.is_empty())
        {
            text.push_str(&format!("active_profile={id}\n"));
        }
        text
    }

    /// Loads `<data_dir>/ui-settings.conf`.
    pub fn load(data_dir: &Path) -> io::Result<Self> {
        let text = std::fs::read_to_string(settings_path(data_dir))?;
        Ok(Self::parse(&text))
    }

    /// Persists the settings file, creating the data directory if needed.
    pub fn save(&self, data_dir: &Path) -> io::Result<()> {
        std::fs::create_dir_all(data_dir)?;
        std::fs::write(settings_path(data_dir), self.render())
    }
}

#[must_use]
pub fn settings_path(data_dir: &Path) -> PathBuf {
    data_dir.join(SETTINGS_FILE)
}

impl Theme {
    /// Returns a copy with the font size clamped to the accepted range.
    #[must_use]
    pub fn with_font_size(mut self, size: u16) -> Self {
        self.font_size = clamp_font_size(size);
        self
    }
}

/// Applies the palette and typography to the egui context.
///
/// The whole application style is replaced, so a theme change is visible on
/// the next frame. `Monospace` is part of the style, which makes every label
/// that does not hardcode a size follow the selected font size automatically.
pub fn apply(ctx: &Context, theme: &Theme) {
    set_current(*theme);
    let mut visuals = match theme.kind {
        ThemeKind::Claro => Visuals::light(),
        ThemeKind::Oscuro | ThemeKind::AltoContraste => Visuals::dark(),
    };
    visuals.panel_fill = theme.panel;
    visuals.window_fill = theme.panel;
    visuals.extreme_bg_color = theme.input;
    visuals.faint_bg_color = theme.card;
    visuals.override_text_color = Some(theme.text);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, theme.text);
    visuals.widgets.inactive.bg_fill = theme.card;
    visuals.widgets.inactive.weak_bg_fill = theme.card;
    visuals.widgets.inactive.fg_stroke.color = theme.text;
    visuals.widgets.hovered.bg_fill = theme.hover;
    visuals.widgets.hovered.fg_stroke.color = theme.text;
    visuals.widgets.active.bg_fill = theme.active;
    visuals.widgets.active.fg_stroke.color = theme.text;
    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(45, 212, 191, 70);
    visuals.selection.stroke = Stroke::new(1.0, DEFAULT_ACCENT);
    if theme.kind == ThemeKind::AltoContraste {
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, theme.text);
        visuals.window_stroke = Stroke::new(1.0, theme.text);
    }
    ctx.set_visuals(visuals);

    let size = f32::from(theme.font_size);
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = Vec2::new(8.0, 8.0);
        style.spacing.button_padding = Vec2::new(10.0, 6.0);
        style.text_styles.insert(egui::TextStyle::Body, FontId::proportional(size));
        style.text_styles.insert(
            egui::TextStyle::Button,
            FontId::proportional((size - 1.0).max(MIN_FONT_SIZE as f32)),
        );
        style
            .text_styles
            .insert(egui::TextStyle::Small, FontId::proportional((size * 0.82).max(9.0)));
        style.text_styles.insert(egui::TextStyle::Monospace, FontId::monospace(size));
        style.text_styles.insert(egui::TextStyle::Heading, FontId::proportional(size + 6.0));
    });
}

/// WCAG 2.x relative luminance of an sRGB colour.
#[cfg(test)]
fn relative_luminance(color: Color32) -> f32 {
    fn channel(value: u8) -> f32 {
        let value = f32::from(value) / 255.0;
        if value <= 0.039_28 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    }
    let [r, g, b, _] = color.to_array();
    0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
}

/// WCAG contrast ratio between two opaque colours.
#[cfg(test)]
#[must_use]
pub fn contrast_ratio(a: Color32, b: Color32) -> f32 {
    let (lighter, darker) = {
        let la = relative_luminance(a);
        let lb = relative_luminance(b);
        if la >= lb {
            (la, lb)
        } else {
            (lb, la)
        }
    };
    (lighter + 0.05) / (darker + 0.05)
}

#[must_use]
pub fn accent_from_hex(hex: &str) -> Color32 {
    let raw = hex.trim().trim_start_matches('#');
    if raw.len() != 6 {
        return DEFAULT_ACCENT;
    }
    let channel = |start: usize| u8::from_str_radix(&raw[start..start + 2], 16).ok();
    match (channel(0), channel(2), channel(4)) {
        (Some(r), Some(g), Some(b)) => Color32::from_rgb(r, g, b),
        _ => DEFAULT_ACCENT,
    }
}

/// Linearly mixes `from` toward `to` by `t` in `0.0..=1.0`.
fn mix_color(from: Color32, to: Color32, t: f32) -> Color32 {
    let mix_channel = |a: u8, b: u8| {
        let value = f32::from(a) * (1.0 - t) + f32::from(b) * t;
        value.round().clamp(0.0, 255.0) as u8
    };
    let [fr, fg, fb, _] = from.to_array();
    let [tr, tg, tb, _] = to.to_array();
    Color32::from_rgb(mix_channel(fr, tr), mix_channel(fg, tg), mix_channel(fb, tb))
}

/// Derives the interactive shades of the profile accent (ARK-408).
///
/// Returns `(hover, active, soft)`, all deterministic for a given accent:
/// * `hover` — 16 % lighter, used for hovered buttons and outlined chips.
/// * `active` — 16 % darker, used for pressed buttons and selected swatches.
/// * `soft` — the accent with a translucent alpha, used for chip backgrounds.
///
/// The hue is preserved; the tests check the resulting contrast on the dark
/// surface so the shades stay legible instead of drifting to grey.
#[must_use]
pub fn accent_variants(accent: Color32) -> (Color32, Color32, Color32) {
    let hover = mix_color(accent, Color32::WHITE, 0.16);
    let active = mix_color(accent, Color32::BLACK, 0.16);
    let [r, g, b, _] = accent.to_array();
    let soft = Color32::from_rgba_unmultiplied(r, g, b, 64);
    (hover, active, soft)
}

/// Colours offered to tags. Every entry keeps WCAG AA on the dark surfaces
/// (`DARK.bg` and `DARK.card`); groups keep the accent colour instead.
const TAG_COLORS: [Color32; 10] = [
    Color32::from_rgb(125, 211, 252),
    Color32::from_rgb(134, 239, 172),
    Color32::from_rgb(253, 230, 138),
    Color32::from_rgb(252, 165, 165),
    Color32::from_rgb(196, 181, 253),
    Color32::from_rgb(249, 168, 212),
    Color32::from_rgb(165, 243, 252),
    Color32::from_rgb(252, 211, 77),
    Color32::from_rgb(147, 197, 253),
    Color32::from_rgb(217, 249, 157),
];

/// Deterministic colour for `tag`, stable across runs and platforms.
///
/// The tag bytes are hashed with FNV-1a (no `RandomState`, so the result never
/// changes between processes) and the hash picks an entry from [`TAG_COLORS`].
/// Group names deliberately do not use this: they keep the profile accent.
#[must_use]
pub fn tag_color(tag: &str) -> Color32 {
    let hash = fnv1a(tag.as_bytes());
    let index = (hash % TAG_COLORS.len() as u64) as usize;
    TAG_COLORS[index]
}

/// 64-bit FNV-1a hash: tiny, dependency-free and stable by definition.
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

pub fn chip(ui: &mut Ui, text: &str, color: Color32) {
    Frame::new()
        .fill(Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 38))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(7, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(10.5).color(color));
        });
}

/// Primary action button tinted with the profile accent (ARK-408).
///
/// The fill uses the `hover` shade and the border the `active` shade, so the
/// derived palette is visible in the profile editor instead of a single flat
/// accent colour. Text stays dark for contrast on the light accent.
pub fn accent_button(ui: &mut Ui, text: &str, accent: Color32) -> egui::Response {
    let (hover, active, _soft) = accent_variants(accent);
    ui.add(
        egui::Button::new(RichText::new(text).strong().color(Color32::from_rgb(8, 12, 15)))
            .fill(hover)
            .stroke(Stroke::new(1.0, active))
            .corner_radius(egui::CornerRadius::same(6)),
    )
}

/// Renders a Gravatar when available, otherwise initials on an accent circle.
///
/// The accent circle with the initials is painted first and always, so the
/// avatar is never empty: while the remote image loads (or if it fails) the
/// initials stay visible underneath.
pub fn avatar(ui: &mut Ui, url: Option<&str>, initials: &str, color: Color32, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let initials = if initials.is_empty() { "A" } else { initials };
    ui.painter().circle_filled(rect.center(), size / 2.0, color);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        initials,
        FontId::proportional((size * 0.38).max(10.0)),
        Color32::from_rgb(8, 12, 15),
    );

    let Some(url) = url else {
        return;
    };
    let image = egui::Image::new(url)
        .fit_to_exact_size(Vec2::splat(size))
        .corner_radius(egui::CornerRadius::same((size / 2.0) as u8));
    // Overlay the image only once the texture is decoded: while pending egui
    // paints a spinner and on error a warning glyph, both of which would cover
    // the initials that are already serving as fallback.
    if let Ok(egui::load::TexturePoll::Ready { .. }) =
        image.load_for_size(ui.ctx(), Vec2::splat(size))
    {
        let _ = ui.put(rect, image);
    }
}

#[must_use]
pub fn initials(name: &str) -> String {
    let mut out: String = name
        .split_whitespace()
        .take(2)
        .filter_map(|word| word.chars().next())
        .flat_map(char::to_uppercase)
        .collect();
    if out.is_empty() {
        out.push('A');
    }
    out
}

#[must_use]
pub fn load_color(value: f32) -> Color32 {
    if value >= 85.0 {
        red()
    } else if value >= 65.0 {
        amber()
    } else {
        green()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flatten(shape: egui::Shape, out: &mut Vec<egui::Shape>) {
        match shape {
            egui::Shape::Vec(shapes) => shapes.into_iter().for_each(|s| flatten(s, out)),
            other => out.push(other),
        }
    }

    /// Runs `avatar` for one headless frame and returns the flattened shapes.
    fn painted(url: Option<&str>, initials: &str, size: f32) -> Vec<egui::Shape> {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            avatar(ui, url, initials, DEFAULT_ACCENT, size);
        });
        let mut shapes = Vec::new();
        for clipped in std::mem::take(&mut output.shapes) {
            flatten(clipped.shape, &mut shapes);
        }
        output.drop_without_applying_deltas();
        shapes
    }

    fn has_text(shapes: &[egui::Shape], text: &str) -> bool {
        shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(t) if t.galley.text() == text))
    }

    fn has_accent_circle(shapes: &[egui::Shape]) -> bool {
        shapes
            .iter()
            .any(|shape| matches!(shape, egui::Shape::Circle(c) if c.fill == DEFAULT_ACCENT && c.radius > 0.0))
    }

    #[test]
    fn avatar_without_url_paints_initials() {
        let shapes = painted(None, "JA", 32.0);
        assert!(has_accent_circle(&shapes));
        assert!(has_text(&shapes, "JA"));
    }

    #[test]
    fn avatar_keeps_initials_when_image_fails() {
        // No image loaders are registered in tests, so the remote URI fails
        // immediately: the accent circle and initials must still be painted.
        let shapes =
            painted(Some("https://gravatar.invalid/avatar/x?d=identicon&s=200"), "JA", 32.0);
        assert!(has_accent_circle(&shapes));
        assert!(has_text(&shapes, "JA"));
    }

    #[test]
    fn avatar_never_paints_empty_initials() {
        let shapes = painted(None, "", 24.0);
        assert!(has_text(&shapes, "A"));
    }

    #[test]
    fn initials_fall_back_to_a_when_empty() {
        assert_eq!(initials(""), "A");
        assert_eq!(initials("   "), "A");
    }

    #[test]
    fn initials_take_the_first_letter_of_one_word() {
        assert_eq!(initials("josé"), "J");
        assert_eq!(initials("  arka  "), "A");
    }

    #[test]
    fn initials_take_at_most_two_words() {
        assert_eq!(initials("josé alba"), "JA");
        assert_eq!(initials("José Alba Ruiz"), "JA");
    }

    #[test]
    fn initials_uppercase_accented_characters() {
        assert_eq!(initials("élan vital"), "ÉV");
        assert_eq!(initials("über änder"), "ÜÄ");
    }

    #[test]
    fn accent_parses_valid_hex_with_and_without_hash() {
        let expected = Color32::from_rgb(45, 212, 191);
        assert_eq!(accent_from_hex("#2DD4BF"), expected);
        assert_eq!(accent_from_hex("2DD4BF"), expected);
        assert_eq!(accent_from_hex("  #2dd4bf  "), expected);
    }

    #[test]
    fn accent_falls_back_to_default_when_invalid() {
        assert_eq!(accent_from_hex(""), DEFAULT_ACCENT);
        assert_eq!(accent_from_hex("#12345"), DEFAULT_ACCENT);
        assert_eq!(accent_from_hex("#1234567"), DEFAULT_ACCENT);
        assert_eq!(accent_from_hex("#GGGGGG"), DEFAULT_ACCENT);
    }

    #[test]
    fn tag_colors_are_deterministic_and_depend_on_the_tag() {
        assert_eq!(tag_color("prod"), tag_color("prod"), "el mismo tag siempre usa el mismo color");
        assert_eq!(tag_color(""), tag_color(""));

        let distinct: std::collections::BTreeSet<[u8; 4]> =
            (0..40).map(|index| tag_color(&format!("tag-{index}")).to_array()).collect();
        assert!(distinct.len() > 1, "tags distintos deben repartirse por la paleta");
    }

    #[test]
    fn tag_colors_are_readable_on_the_dark_palette() {
        for tag in ["prod", "web", "db", "aws", "oficina", "k8s", "staging", "crítico"] {
            let color = tag_color(tag);
            for surface in [DARK.bg, DARK.card] {
                let ratio = contrast_ratio(color, surface);
                assert!(ratio >= 4.5, "tag «{tag}»: {color:?} sobre {surface:?} = {ratio:.2}");
            }
        }
    }

    #[test]
    fn load_color_uses_red_amber_green_thresholds() {
        assert_eq!(load_color(100.0), DARK.red);
        assert_eq!(load_color(85.0), DARK.red);
        assert_eq!(load_color(84.9), DARK.amber);
        assert_eq!(load_color(65.0), DARK.amber);
        assert_eq!(load_color(64.9), DARK.green);
        assert_eq!(load_color(0.0), DARK.green);
    }

    #[test]
    fn theme_ids_and_labels_roundtrip() {
        for kind in ThemeKind::ALL {
            assert_eq!(ThemeKind::parse(kind.id()), Some(kind));
            assert_eq!(ThemeKind::parse(kind.label()), Some(kind));
        }
        assert_eq!(ThemeKind::parse("ALTO_CONTRASTE"), Some(ThemeKind::AltoContraste));
        assert_eq!(ThemeKind::parse("nope"), None);
    }

    #[test]
    fn settings_parse_known_keys_and_ignore_noise() {
        let settings = UiSettings::parse(
            "# comentario\n\
             theme = claro\n\
             font_size=18\n\
             desconocido=42\n\
             linea sin igual\n",
        );
        assert_eq!(settings.theme, ThemeKind::Claro);
        assert_eq!(settings.font_size, 18);
    }

    #[test]
    fn settings_fall_back_to_defaults_on_invalid_values() {
        let settings = UiSettings::parse("theme=neón\nfont_size=muchos\n");
        assert_eq!(settings, UiSettings::default());

        let settings = UiSettings::parse("theme=alto contraste\nfont_size=200\n");
        assert_eq!(settings.theme, ThemeKind::AltoContraste);
        assert_eq!(settings.font_size, MAX_FONT_SIZE);
    }

    #[test]
    fn settings_roundtrip_through_text() {
        let settings = UiSettings {
            theme: ThemeKind::AltoContraste,
            font_size: 16,
            active_profile: Some("6f2c1f0e-1111-4222-8333-944455556666".into()),
            language: Lang::En,
        };
        assert_eq!(UiSettings::parse(&settings.render()), settings);
    }

    #[test]
    fn settings_persist_the_language() {
        let settings = UiSettings::parse("theme=oscuro\nlanguage=en\n");
        assert_eq!(settings.language, Lang::En);
        assert!(UiSettings::parse(&settings.render()).language == Lang::En);
        assert_eq!(UiSettings::parse("language=fr").language, Lang::Es);
    }

    #[test]
    fn settings_persist_and_drop_the_active_profile_id() {
        let settings = UiSettings::parse("theme=claro\nactive_profile=  abc-123  \n");
        assert_eq!(settings.active_profile.as_deref(), Some("abc-123"));
        assert!(
            settings.render().contains("active_profile=abc-123"),
            "el id activo se escribe sin espacios"
        );

        let empty = UiSettings::parse("active_profile=\n");
        assert_eq!(empty.active_profile, None);
        assert!(!empty.render().contains("active_profile="));
    }

    #[test]
    fn font_size_is_clamped_to_the_supported_range() {
        assert_eq!(clamp_font_size(0), MIN_FONT_SIZE);
        assert_eq!(clamp_font_size(9), MIN_FONT_SIZE);
        assert_eq!(clamp_font_size(10), 10);
        assert_eq!(clamp_font_size(18), 18);
        assert_eq!(clamp_font_size(24), 24);
        assert_eq!(clamp_font_size(25), MAX_FONT_SIZE);
        assert_eq!(clamp_font_size(u16::MAX), MAX_FONT_SIZE);
    }

    #[test]
    fn changing_the_theme_preserves_the_font_size() {
        let mut theme = Theme::of(ThemeKind::Oscuro).with_font_size(18);
        theme.set_kind(ThemeKind::Claro);
        assert_eq!(theme.kind, ThemeKind::Claro);
        assert_eq!(theme.font_size, 18);

        theme.set_font_size(999);
        assert_eq!(theme.font_size, MAX_FONT_SIZE);
    }

    #[test]
    fn every_text_pair_meets_wcag_aa() {
        for kind in ThemeKind::ALL {
            let theme = Theme::of(kind);
            let surfaces = [theme.bg, theme.panel, theme.card, theme.input, theme.term_bg];
            for surface in surfaces {
                for foreground in [theme.text, theme.muted, theme.green, theme.amber, theme.red] {
                    let ratio = contrast_ratio(foreground, surface);
                    assert!(
                        ratio >= 4.5,
                        "{}: {foreground:?} sobre {surface:?} = {ratio:.2}",
                        kind.id()
                    );
                }
            }
            let terminal = contrast_ratio(theme.term_fg, theme.term_bg);
            assert!(terminal >= 4.5, "{}: terminal = {terminal:.2}", kind.id());
        }
    }

    #[test]
    fn accent_variants_are_deterministic_and_distinct() {
        let first = accent_variants(DEFAULT_ACCENT);
        let second = accent_variants(DEFAULT_ACCENT);
        assert_eq!(first, second, "el mismo acento produce siempre los mismos tonos");

        let (hover, active, soft) = first;
        assert_ne!(hover, DEFAULT_ACCENT, "hover debe aclarar el acento");
        assert_ne!(active, DEFAULT_ACCENT, "active debe oscurecer el acento");
        assert_ne!(hover, active);
        assert_eq!(soft.to_array()[3], 64, "el tono suave conserva su alfa");
        let [r, g, b, _] = soft.to_srgba_unmultiplied();
        let [ar, ag, ab, _] = DEFAULT_ACCENT.to_srgba_unmultiplied();
        assert!(
            r.abs_diff(ar) <= 1 && g.abs_diff(ag) <= 1 && b.abs_diff(ab) <= 1,
            "el tono suave conserva el matiz (redondeo alfa): {r},{g},{b} vs {ar},{ag},{ab}"
        );
    }

    #[test]
    fn accent_variants_keep_contrast_on_the_dark_surface() {
        let (hover, active, _soft) = accent_variants(DEFAULT_ACCENT);
        assert!(
            contrast_ratio(DEFAULT_ACCENT, DARK.bg) >= 4.5,
            "el acento base debe leerse sobre el fondo oscuro"
        );
        assert!(
            contrast_ratio(hover, DARK.bg) >= 4.5,
            "hover debe seguir legible sobre el fondo oscuro"
        );
        assert!(
            contrast_ratio(active, DARK.bg) >= 3.0,
            "active debe mantener un contraste razonable sobre el fondo oscuro"
        );
    }
}
