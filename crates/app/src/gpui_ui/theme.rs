//! Compile-time design tokens, theme & accent palettes, and bundled font loading for GPUI.
//!
//! Every colour, elevation shadow, type style, and layout metric is generated at build time
//! from `assets/design-tokens.json` into `gpui_tokens.rs` with zero startup parsing.

use std::borrow::Cow;
use std::sync::OnceLock;

use bible_core::study::HighlightColor;
use gpui::{App, BoxShadow, Font, FontFeatures, FontStyle, FontWeight, Hsla, Rgba, hsla, point, px};

pub use crate::theme::{Accent, Theme};

include!(concat!(env!("OUT_DIR"), "/gpui_tokens.rs"));

/// Bundled UI sans-serif family (`assets/fonts/Inter*.ttf`).
pub const UI_FONT: &str = "Inter";
/// Bundled Scripture reading serif family (`assets/fonts/Literata*.ttf`).
pub const READING_FONT: &str = "Literata";

/// Loads the bundled `Literata` and `Inter` font faces into GPUI's text system.
pub fn register_fonts(cx: &App) -> anyhow::Result<()> {
    cx.text_system().add_fonts(vec![
        Cow::Borrowed(include_bytes!("../../assets/fonts/Inter.ttf")),
        Cow::Borrowed(include_bytes!("../../assets/fonts/Inter-Medium.ttf")),
        Cow::Borrowed(include_bytes!("../../assets/fonts/Inter-SemiBold.ttf")),
        Cow::Borrowed(include_bytes!("../../assets/fonts/Literata.ttf")),
        Cow::Borrowed(include_bytes!("../../assets/fonts/Literata-Italic.ttf")),
    ])
}

/// One type style from the design token scale (`text::BODY`, `text::UI`, etc.).
#[derive(Clone, Copy, Debug)]
pub struct TypeStyle {
    pub reading: bool,
    pub size: f32,
    pub line_height: f32,
    pub weight: u16,
    pub tracking: f32,
}

impl TypeStyle {
    pub fn family(self) -> &'static str {
        if self.reading { READING_FONT } else { UI_FONT }
    }

    pub fn font_weight(self) -> FontWeight {
        FontWeight(self.weight as f32)
    }

    pub fn font(self) -> Font {
        Font {
            family: self.family().into(),
            features: FontFeatures::default(),
            fallbacks: None,
            weight: self.font_weight(),
            style: FontStyle::Normal,
        }
    }

    pub fn italic(self) -> Font {
        Font { style: FontStyle::Italic, ..self.font() }
    }
}

/// Multi-layer GPU `BoxShadow` elevations for each surface tier in `design-tokens.json`.
#[derive(Clone, Debug)]
pub struct Shadows {
    /// Toolbar capsules and secondary buttons.
    pub control: [BoxShadow; 2],
    /// Floating sidebar and inspector panels.
    pub panel: [BoxShadow; 2],
    /// Menus, popovers, and hover cards.
    pub popover: [BoxShadow; 2],
    /// Command palette and modal sheets.
    pub modal: [BoxShadow; 2],
    /// Toggle/slider knobs and selected segments.
    pub knob: [BoxShadow; 2],
}

/// One theme's colour and elevation roles in GPUI `Hsla`.
#[derive(Clone, Debug)]
pub struct Palette {
    pub paper: Hsla,
    pub sidebar: Hsla,
    pub surface: Hsla,
    pub toolbar: Hsla,
    pub glass: Hsla,
    pub field: Hsla,
    pub raised: Hsla,
    pub fill: Hsla,
    pub fill_strong: Hsla,
    pub separator: Hsla,
    pub border: Hsla,
    pub scrim: Hsla,
    pub ink: Hsla,
    pub ink_2: Hsla,
    pub ink_3: Hsla,
    pub verse: Hsla,
    pub rubric: Hsla,
    pub accent: Hsla,
    pub on_accent: Hsla,
    pub accent_soft: Hsla,
    pub selection: Hsla,
    pub focus: Hsla,
    pub danger: Hsla,
    pub success: Hsla,
    pub highlights: [Hsla; 6],
    pub swatches: [Hsla; 6],
    pub shadows: Shadows,
}

impl Palette {
    pub fn highlight(&self, c: HighlightColor) -> Hsla {
        self.highlights[HighlightColor::ALL.iter().position(|x| *x == c).unwrap_or(0)]
    }

    pub fn swatch(&self, c: HighlightColor) -> Hsla {
        self.swatches[HighlightColor::ALL.iter().position(|x| *x == c).unwrap_or(0)]
    }

    pub fn hover_wash(&self, is_dark: bool) -> Hsla {
        if is_dark { state_colors::HOVER_WASH_DARK } else { state_colors::HOVER_WASH_LIGHT }
    }

    pub fn pressed_wash(&self, is_dark: bool) -> Hsla {
        if is_dark { state_colors::PRESSED_WASH_DARK } else { state_colors::PRESSED_WASH_LIGHT }
    }
}

/// Converts an accent preset to its light-theme sRGB swatch colour.
pub fn accent_swatch(accent: Accent) -> Hsla {
    match accent {
        Accent::Ink => LIGHT.accent,
        Accent::Oxblood => rgb_u8(0x8E, 0x2B, 0x2B, 0xFF).into(),
        Accent::Forest => rgb_u8(0x2F, 0x6B, 0x4F, 0xFF).into(),
        Accent::Plum => rgb_u8(0x6B, 0x3F, 0x7A, 0xFF).into(),
        Accent::Graphite => rgb_u8(0x4A, 0x4D, 0x55, 0xFF).into(),
    }
}

/// Returns the static GPUI [`Palette`] for `(theme, accent)`.
pub fn palette(theme: Theme, accent: Accent) -> &'static Palette {
    let base = match theme {
        Theme::Light => &LIGHT,
        Theme::Sepia => &SEPIA,
        Theme::Dark => &DARK,
    };
    match accent {
        Accent::Ink => base,
        a => &accented()[theme as usize * 4 + (a as usize - 1)],
    }
}

/// Returns the GPUI [`Palette`] using the active process-wide accent setting.
pub fn active_palette(theme: Theme) -> &'static Palette {
    palette(theme, crate::theme::accent())
}

fn rgb_u8(r: u8, g: u8, b: u8, a: u8) -> Rgba {
    Rgba { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a: a as f32 / 255.0 }
}

fn mix_rgba(a: Rgba, b: Rgba, t: f32) -> Rgba {
    Rgba {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: 1.0,
    }
}

fn accented() -> &'static [Palette] {
    static PALETTES: OnceLock<Vec<Palette>> = OnceLock::new();
    PALETTES.get_or_init(|| {
        let mut out = Vec::with_capacity(Theme::ALL.len() * (Accent::ALL.len() - 1));
        for theme in Theme::ALL {
            let base = match theme {
                Theme::Light => &LIGHT,
                Theme::Sepia => &SEPIA,
                Theme::Dark => &DARK,
            };
            let paper_rgb = base.paper.to_rgb();
            let white = Rgba { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
            for &a in &Accent::ALL[1..] {
                let mut p = base.clone();
                let swatch_rgb = accent_swatch(a).to_rgb();
                let (accent_rgb, soft_rgb, sel_alpha, focus_alpha) = if theme.is_dark() {
                    let acc = mix_rgba(swatch_rgb, white, 0.5);
                    (acc, mix_rgba(acc, paper_rgb, 0.8), 0.20, 0.50)
                } else {
                    (swatch_rgb, mix_rgba(swatch_rgb, paper_rgb, 0.88), 0.14, 0.40)
                };
                p.accent = accent_rgb.into();
                p.accent_soft = soft_rgb.into();
                p.selection = Rgba { a: sel_alpha, ..accent_rgb }.into();
                p.focus = Rgba { a: focus_alpha, ..accent_rgb }.into();
                out.push(p);
            }
        }
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_tokens_match_design_metrics() {
        assert_eq!(titlebar::HEIGHT, 52.0);
        assert_eq!(titlebar::TRAFFIC_LIGHT_FIRST_CENTER_X, 27.0);
        assert_eq!(titlebar::TRAFFIC_LIGHT_CENTER_Y, 26.0);
        assert_eq!(space::S4, 16.0);
        assert_eq!(radius::LG, 16.0);
        assert_eq!(size::SIDEBAR, 256.0);
        assert_eq!(text::BODY.size, 20.0);
        assert!(text::BODY.reading);
        assert!(!text::UI.reading);
    }

    #[test]
    fn all_themes_and_accents_derive_distinct_palettes() {
        for theme in Theme::ALL {
            let ink = palette(theme, Accent::Ink);
            let oxblood = palette(theme, Accent::Oxblood);
            let forest = palette(theme, Accent::Forest);
            assert_ne!(ink.accent, oxblood.accent);
            assert_ne!(oxblood.accent, forest.accent);
            assert_eq!(ink.paper, oxblood.paper);
            assert!(oxblood.selection.a > 0.1 && oxblood.selection.a < 0.3);
            assert!(oxblood.focus.a >= 0.39 && oxblood.focus.a <= 0.51);
        }
    }

    #[test]
    fn highlight_lookup_matches_all_six_colors() {
        let p = palette(Theme::Light, Accent::Ink);
        let mut seen = Vec::new();
        for c in HighlightColor::ALL {
            let h = p.highlight(c);
            let s = p.swatch(c);
            assert_eq!(h.a, 1.0);
            assert_eq!(s.a, 1.0);
            seen.push(h);
        }
        assert_eq!(seen.len(), 6);
    }

    #[gpui::test]
    fn bundled_fonts_register_in_gpui_text_system(cx: &mut gpui::TestAppContext) {
        let res = cx.update(|cx| register_fonts(cx));
        assert!(res.is_ok(), "bundled Literata and Inter fonts should register cleanly: {res:?}");
    }
}
