//! The look of Artmancer: black, yellow for what matters or is on, sharp corners.
//! Fonts: Barlow and Michroma (SIL OFL, see assets), and Artmancer's heavy cut of Michroma.

use eframe::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, RichText, Stroke, TextStyle, Vec2};
use std::sync::Arc;

pub const PANEL: Color32 = Color32::from_rgb(0x14, 0x14, 0x14);
pub const RAISED: Color32 = Color32::from_rgb(0x26, 0x26, 0x26);
pub const HOVER: Color32 = Color32::from_rgb(0x38, 0x38, 0x38);
pub const LINE: Color32 = Color32::from_rgb(0x3c, 0x3c, 0x3c);
pub const MUTED: Color32 = Color32::from_rgb(0xa8, 0xa8, 0xa8);
pub const YELLOW: Color32 = Color32::from_rgb(0xff, 0xc4, 0x0c);

pub fn black(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("black".into()))
}

pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    for (name, file) in [
        ("barlow", include_bytes!("../assets/Barlow-Medium.ttf").as_slice()),
        ("michroma", include_bytes!("../assets/Michroma-Regular.ttf")),
        ("black", include_bytes!("../assets/Artmancer-Black.ttf")),
    ] {
        fonts.font_data.insert(name.into(), Arc::new(FontData::from_static(file)));
    }
    let usual = fonts.families.entry(FontFamily::Proportional).or_default();
    usual.insert(0, "barlow".into());
    let usual = usual.clone();
    for name in ["michroma", "black"] {
        let all = std::iter::once(name.to_string()).chain(usual.iter().cloned()).collect();
        fonts.families.insert(FontFamily::Name(name.into()), all);
    }
    ctx.set_fonts(fonts);
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Small, FontId::proportional(12.5)),
            (TextStyle::Body, FontId::proportional(15.0)),
            (TextStyle::Button, FontId::proportional(15.0)),
            (TextStyle::Heading, black(17.0)),
            (TextStyle::Monospace, FontId::monospace(12.0)),
        ]
        .into();
        style.spacing.item_spacing = Vec2::new(8.0, 8.0);
        style.spacing.button_padding = Vec2::new(12.0, 6.0);
        style.spacing.interact_size = Vec2::new(36.0, 30.0);
        style.spacing.slider_width = 200.0;
        let v = &mut style.visuals;
        v.dark_mode = true;
        v.panel_fill = Color32::BLACK;
        v.window_fill = PANEL;
        v.extreme_bg_color = PANEL;
        v.window_corner_radius = CornerRadius::ZERO;
        v.menu_corner_radius = CornerRadius::ZERO;
        v.selection.bg_fill = YELLOW;
        v.selection.stroke = Stroke::new(1.0_f32, Color32::BLACK);
        v.text_cursor.stroke = Stroke::new(2.0_f32, YELLOW);
        v.slider_trailing_fill = true;
        let w = &mut v.widgets;
        for (state, fill) in [(&mut w.noninteractive, PANEL), (&mut w.inactive, RAISED), (&mut w.hovered, HOVER), (&mut w.active, HOVER), (&mut w.open, HOVER)] {
            state.bg_fill = fill;
            state.weak_bg_fill = fill;
            state.bg_stroke = Stroke::NONE;
            state.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
            state.corner_radius = CornerRadius::ZERO;
            state.expansion = 0.0;
        }
        w.noninteractive.bg_stroke = Stroke::new(1.0_f32, LINE);
        w.active.bg_stroke = Stroke::new(1.5_f32, YELLOW);
    });
}

/// The one button that matters.
pub fn primary(text: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(text).font(black(18.0)).color(Color32::BLACK)).fill(YELLOW).min_size(Vec2::new(150.0, 44.0))
}
