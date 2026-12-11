//! The strip board's look: colors, type and the egui style built from them.
//! SF is read from macOS at start; elsewhere egui's own face stands in.

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle,
};

pub const GROUND: Color32 = Color32::from_rgb(0x1E, 0x1F, 0x22);
pub const STRIP: Color32 = Color32::from_rgb(0x2A, 0x2C, 0x30);
pub const STRIP_ON: Color32 = Color32::from_rgb(0x38, 0x3B, 0x41);
pub const INK: Color32 = Color32::from_rgb(0xE4, 0xE8, 0xE3);
pub const MUTED: Color32 = Color32::from_rgb(0x9C, 0xA0, 0xA8);
pub const AMBER: Color32 = Color32::from_rgb(0xF0, 0xB5, 0x4A);
pub const SKY: Color32 = Color32::from_rgb(0x6F, 0xB7, 0xC9);
pub const SAGE: Color32 = Color32::from_rgb(0x9C, 0xC5, 0x8A);
pub const CORAL: Color32 = Color32::from_rgb(0xE0, 0x70, 0x5F);
pub const SLATE: Color32 = Color32::from_rgb(0x6E, 0x72, 0x7A);

/// The longest line the detail column sets, for reading.
pub const MEASURE: f32 = 620.0;

/// A lane's state: its word on the strip and its color.
pub fn state(status: &str, phase: Option<&str>, flag: bool) -> (&'static str, Color32) {
    match (status, phase) {
        _ if flag => ("needs you", AMBER),
        ("blocked", _) => ("blocked", CORAL),
        (_, Some("ready")) | ("review", _) => ("ready", SAGE),
        ("queued", _) => ("queued", SLATE),
        ("done", _) => ("done", SLATE),
        ("cancelled", _) => ("cancelled", SLATE),
        _ => ("working", SKY),
    }
}

pub fn apply(ctx: &egui::Context) {
    fonts(ctx);
    let mut style = (*ctx.global_style()).clone();
    let body = FontFamily::Proportional;
    style.text_styles = [
        (TextStyle::Small, FontId::new(12.0, body.clone())),
        (TextStyle::Body, FontId::new(14.0, body.clone())),
        (TextStyle::Button, FontId::new(14.0, body.clone())),
        (TextStyle::Heading, FontId::new(17.0, body)),
        (
            TextStyle::Monospace,
            FontId::new(13.0, FontFamily::Monospace),
        ),
    ]
    .into();
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    let v = &mut style.visuals;
    *v = egui::Visuals::dark();
    v.panel_fill = GROUND;
    v.window_fill = GROUND;
    v.extreme_bg_color = STRIP;
    v.override_text_color = Some(INK);
    v.hyperlink_color = SKY;
    v.warn_fg_color = AMBER;
    v.error_fg_color = CORAL;
    v.selection.bg_fill = STRIP_ON;
    v.selection.stroke = Stroke::new(1.0, INK);
    for w in [
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
    ] {
        w.corner_radius = CornerRadius::same(3);
    }
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, STRIP_ON);
    v.widgets.inactive.weak_bg_fill = STRIP;
    v.widgets.hovered.weak_bg_fill = STRIP_ON;
    ctx.set_global_style(style);
}

/// SF, the macOS screen face, for everything when this Mac has it.
fn fonts(ctx: &egui::Context) {
    let mut defs = FontDefinitions::default();
    let Ok(bytes) = std::fs::read("/System/Library/Fonts/SFNS.ttf") else {
        return;
    };
    defs.font_data
        .insert("sf".into(), FontData::from_owned(bytes).into());
    if let Some(list) = defs.families.get_mut(&FontFamily::Proportional) {
        list.insert(0, "sf".into());
    }
    ctx.set_fonts(defs);
}
