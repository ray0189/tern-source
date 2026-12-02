//! Tern's visual language: a calm graphite (dark) / porcelain (light) base with a single
//! workspace accent. All colours are defined here so the rest of the UI stays declarative.

use egui::{Color32, CornerRadius, Shadow, Stroke, Visuals};

#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    pub bg: Color32,
    pub bar: Color32,
    pub surface: Color32,
    pub raised: Color32,
    pub hover: Color32,
    pub line: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub faint: Color32,
    pub accent: Color32,
    pub accent_soft: Color32,
    pub on_accent: Color32,
    pub danger: Color32,
    pub good: Color32,
    pub private: Color32,
}

/// Workspace accents: tide, iris, ember, coral, sky, moss.
const ACCENTS_DARK: [Color32; 6] = [
    Color32::from_rgb(0x4F, 0xD6, 0xBE),
    Color32::from_rgb(0xA3, 0x8E, 0xFF),
    Color32::from_rgb(0xF5, 0xB9, 0x4E),
    Color32::from_rgb(0xFF, 0x86, 0x75),
    Color32::from_rgb(0x62, 0xB6, 0xFF),
    Color32::from_rgb(0x9C, 0xD0, 0x6A),
];
const ACCENTS_LIGHT: [Color32; 6] = [
    Color32::from_rgb(0x0F, 0x9E, 0x87),
    Color32::from_rgb(0x6B, 0x55, 0xE0),
    Color32::from_rgb(0xC9, 0x84, 0x10),
    Color32::from_rgb(0xD9, 0x50, 0x3F),
    Color32::from_rgb(0x21, 0x7F, 0xD6),
    Color32::from_rgb(0x4C, 0x8F, 0x22),
];

pub fn accent(dark: bool, index: u8) -> Color32 {
    let set = if dark { &ACCENTS_DARK } else { &ACCENTS_LIGHT };
    set[index as usize % set.len()]
}

impl Palette {
    pub fn new(dark: bool, accent_index: u8, private: bool) -> Self {
        let mut accent = accent(dark, accent_index);
        let private_tint = if dark { Color32::from_rgb(0xB4, 0x8C, 0xFF) } else { Color32::from_rgb(0x74, 0x4D, 0xD6) };
        if private {
            accent = private_tint;
        }
        // Workspace hue: the window frame carries a faint wash of the workspace accent, so
        // each workspace (and private windows) reads as its own space at a glance.
        let tint = |base: Color32, amount: f32| base.lerp_to_gamma(accent, amount);
        let p = if dark {
            Palette {
                dark,
                bg: Color32::from_rgb(0x0E, 0x10, 0x14),
                bar: tint(Color32::from_rgb(0x12, 0x14, 0x19), if private { 0.10 } else { 0.06 }),
                surface: Color32::from_rgb(0x1A, 0x1D, 0x24),
                raised: Color32::from_rgb(0x23, 0x27, 0x30),
                hover: tint(Color32::from_rgb(0x26, 0x2A, 0x33), 0.08),
                line: Color32::from_rgb(0x2C, 0x31, 0x3B),
                text: Color32::from_rgb(0xE9, 0xEB, 0xF0),
                muted: Color32::from_rgb(0x9A, 0xA1, 0xAF),
                faint: Color32::from_rgb(0x63, 0x6A, 0x78),
                accent,
                accent_soft: accent.gamma_multiply(0.18),
                on_accent: Color32::from_rgb(0x07, 0x14, 0x12),
                danger: Color32::from_rgb(0xFF, 0x6B, 0x6B),
                good: Color32::from_rgb(0x5E, 0xD3, 0x8C),
                private: private_tint,
            }
        } else {
            Palette {
                dark,
                bg: Color32::from_rgb(0xF3, 0xF4, 0xF6),
                bar: tint(Color32::from_rgb(0xEA, 0xEC, 0xF0), if private { 0.10 } else { 0.07 }),
                surface: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                raised: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                hover: tint(Color32::from_rgb(0xDF, 0xE2, 0xE8), 0.08),
                line: Color32::from_rgb(0xDA, 0xDE, 0xE4),
                text: Color32::from_rgb(0x17, 0x1A, 0x21),
                muted: Color32::from_rgb(0x5D, 0x64, 0x72),
                faint: Color32::from_rgb(0x9A, 0xA0, 0xAB),
                accent,
                accent_soft: accent.gamma_multiply(0.14),
                on_accent: Color32::WHITE,
                danger: Color32::from_rgb(0xD6, 0x3B, 0x3B),
                good: Color32::from_rgb(0x1F, 0x9D, 0x55),
                private: private_tint,
            }
        };
        p
    }

    pub fn shadow(&self) -> Shadow {
        Shadow {
            offset: [0, 6],
            blur: 22,
            spread: 0,
            color: Color32::from_black_alpha(if self.dark { 120 } else { 40 }),
        }
    }

    /// Soft accent glow used around the page card and the active tab.
    pub fn aura(&self, strength: f32) -> Shadow {
        Shadow {
            offset: [0, 0],
            blur: 18,
            spread: 0,
            color: self.accent.gamma_multiply(if self.dark { 0.22 } else { 0.16 } * strength),
        }
    }

    pub fn visuals(&self) -> Visuals {
        let mut v = if self.dark { Visuals::dark() } else { Visuals::light() };
        v.panel_fill = self.bar;
        v.window_fill = self.surface;
        v.extreme_bg_color = if self.dark { Color32::from_rgb(0x12, 0x14, 0x19) } else { Color32::from_rgb(0xF6, 0xF7, 0xF9) };
        v.faint_bg_color = self.raised;
        v.window_stroke = Stroke::new(1.0, self.line);
        v.window_corner_radius = CornerRadius::same(14);
        v.menu_corner_radius = CornerRadius::same(10);
        v.window_shadow = self.shadow();
        v.popup_shadow = self.shadow();
        v.selection.bg_fill = self.accent.gamma_multiply(0.35);
        v.selection.stroke = Stroke::new(1.0, self.accent);
        v.hyperlink_color = self.accent;
        v.override_text_color = Some(self.text);
        let r = CornerRadius::same(8);
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, self.line);
        v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, self.text);
        v.widgets.noninteractive.corner_radius = r;
        for (w, fill) in [
            (&mut v.widgets.inactive, self.hover),
            (&mut v.widgets.hovered, self.hover),
            (&mut v.widgets.active, self.accent_soft),
            (&mut v.widgets.open, self.hover),
        ] {
            w.bg_fill = fill;
            w.weak_bg_fill = fill;
            w.corner_radius = r;
            w.bg_stroke = Stroke::NONE;
            w.fg_stroke = Stroke::new(1.0, self.text);
            w.expansion = 0.0;
        }
        v.widgets.hovered.bg_stroke = Stroke::new(1.0, self.line);
        v.widgets.active.bg_stroke = Stroke::new(1.0, self.accent);
        v
    }
}
