use egui::{Align2, Color32, Context, FontId, Frame, RichText, Sense, Ui, Vec2, Visuals};

pub const BG: Color32 = Color32::from_rgb(8, 10, 14);
pub const PANEL: Color32 = Color32::from_rgb(13, 16, 22);
pub const CARD: Color32 = Color32::from_rgb(20, 24, 33);
pub const INPUT: Color32 = Color32::from_rgb(16, 20, 28);
pub const TEXT: Color32 = Color32::from_rgb(227, 233, 243);
pub const MUTED: Color32 = Color32::from_rgb(137, 148, 166);
pub const TERM_BG: Color32 = Color32::from_rgb(9, 11, 16);
pub const TERM_FG: Color32 = Color32::from_rgb(214, 222, 235);
pub const GREEN: Color32 = Color32::from_rgb(52, 211, 153);
pub const AMBER: Color32 = Color32::from_rgb(251, 191, 36);
pub const RED: Color32 = Color32::from_rgb(248, 113, 113);
pub const DEFAULT_ACCENT: Color32 = Color32::from_rgb(45, 212, 191);

/// Applies the dark, Termius/iTerm2-inspired visual language.
pub fn install(ctx: &Context) {
    let mut visuals = Visuals::dark();
    visuals.panel_fill = BG;
    visuals.window_fill = PANEL;
    visuals.extreme_bg_color = INPUT;
    visuals.faint_bg_color = CARD;
    visuals.override_text_color = Some(TEXT);
    visuals.widgets.inactive.bg_fill = CARD;
    visuals.widgets.inactive.weak_bg_fill = CARD;
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(31, 37, 48);
    visuals.widgets.active.bg_fill = Color32::from_rgb(40, 47, 61);
    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(45, 212, 191, 70);
    visuals.selection.stroke = egui::Stroke::new(1.0, DEFAULT_ACCENT);
    ctx.set_visuals(visuals);

    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = Vec2::new(8.0, 8.0);
        style.spacing.button_padding = Vec2::new(10.0, 6.0);
        style.text_styles.insert(egui::TextStyle::Body, FontId::proportional(14.0));
        style.text_styles.insert(egui::TextStyle::Button, FontId::proportional(13.0));
        style.text_styles.insert(egui::TextStyle::Small, FontId::proportional(11.5));
    });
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

pub fn chip(ui: &mut Ui, text: &str, color: Color32) {
    Frame::new()
        .fill(Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 38))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(7, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(10.5).color(color));
        });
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
        RED
    } else if value >= 65.0 {
        AMBER
    } else {
        GREEN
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
    fn load_color_uses_red_amber_green_thresholds() {
        assert_eq!(load_color(100.0), RED);
        assert_eq!(load_color(85.0), RED);
        assert_eq!(load_color(84.9), AMBER);
        assert_eq!(load_color(65.0), AMBER);
        assert_eq!(load_color(64.9), GREEN);
        assert_eq!(load_color(0.0), GREEN);
    }
}
