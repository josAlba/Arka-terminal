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
pub fn avatar(ui: &mut Ui, url: Option<&str>, initials: &str, color: Color32, size: f32) {
    if let Some(url) = url {
        ui.add(
            egui::Image::new(url)
                .fit_to_exact_size(Vec2::splat(size))
                .corner_radius(egui::CornerRadius::same((size / 2.0) as u8)),
        );
        return;
    }
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    ui.painter().circle_filled(rect.center(), size / 2.0, color);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        initials,
        FontId::proportional((size * 0.38).max(10.0)),
        Color32::from_rgb(8, 12, 15),
    );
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
