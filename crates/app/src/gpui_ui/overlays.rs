//! M5.2 Polish overlays and sheets in pure responsive GPUI Flexbox:
//! - First-launch multi-step Onboarding flow
//! - Share Verse Image sheet (live card preview + pure-Rust PNG export via `image`)
//! - Grouped Keyboard Shortcuts overlay (`?` / `⌘/`)
//! - Non-blocking auto-expiring Toast stack
//! - In-app Updater status sheet

use std::rc::Rc;
use std::time::{Duration, Instant};

use bible_core::VerseRef;
use bible_core::library::Library;
use gpui::{App, FontWeight, Hsla, IntoElement, MouseButton, SharedString, div, hsla, prelude::*, px};
use image::{Rgba, RgbaImage};

use crate::app::Settings;
use crate::gpui_ui::primitives::{Badge, Button, ButtonKind, ButtonSize, Divider, Keycap};
use crate::gpui_ui::theme::{self, Accent, Palette, Theme, radius, space, text};
use crate::keymap;
use crate::share_sheet::{CardStyle, CopyFormat, Shape, ShareOptions};
use crate::updater;

/// Events emitted by M5.2 overlays & sheets.
#[derive(Debug, Clone)]
pub enum OverlayEvent {
    // Onboarding
    OnboardingStep(usize),
    OnboardingSetTheme(Theme),
    OnboardingSetAccent(Accent),
    OnboardingSetTranslation(String),
    OnboardingFinish,
    // Share sheet
    ShareClose,
    ShareSetStyle(CardStyle),
    ShareSetShape(Shape),
    ShareToggleReference,
    ShareToggleTranslation,
    ShareToggleRedLetters,
    ShareSetCopyFormat(CopyFormat),
    ShareCopyText,
    ShareSavePng,
    // Shortcuts overlay
    ShortcutsClose,
    ShortcutsOpenSettings,
    // Update sheet
    UpdateDismiss,
    UpdateInstall,
    UpdateRetry,
    // Toasts
    DismissToast(u64),
}

pub type OverlayCallback = Rc<dyn Fn(OverlayEvent, &mut App)>;

// -----------------------------------------------------------------------------
// Toast Stack
// -----------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ToastItem {
    pub id: u64,
    pub message: String,
    pub expires_at: Instant,
}

/// Non-blocking auto-expiring toast queue (capped at 3 visible items).
#[derive(Debug, Default)]
pub struct ToastQueue {
    next_id: u64,
    items: Vec<ToastItem>,
}

impl ToastQueue {
    pub fn push(&mut self, message: impl Into<String>, now: Instant) {
        let msg = message.into();
        if msg.trim().is_empty() {
            return;
        }
        self.next_id += 1;
        let id = self.next_id;
        let expires_at = now + Duration::from_millis(3500);
        if let Some(last) = self.items.last_mut()
            && last.message == msg
        {
            last.expires_at = expires_at;
            return;
        }
        // Repeatedly toggling a bookmark on the same verse collapses into one toast with the
        // latest state ("Bookmarked John 3:8" <-> "Removed bookmark John 3:8").
        if let Some(target_ref) = bookmark_toast_ref(&msg)
            && let Some(existing) =
                self.items.iter_mut().rev().find(|t| bookmark_toast_ref(&t.message) == Some(target_ref))
        {
            existing.message = msg;
            existing.expires_at = expires_at;
            return;
        }
        self.items.push(ToastItem { id, message: msg, expires_at });
        if self.items.len() > 3 {
            let excess = self.items.len() - 3;
            self.items.drain(..excess);
        }
    }

    pub fn dismiss(&mut self, id: u64) {
        self.items.retain(|t| t.id != id);
    }

    /// Removes expired toasts and returns `true` if any were pruned.
    pub fn prune(&mut self, now: Instant) -> bool {
        let before = self.items.len();
        self.items.retain(|t| t.expires_at > now);
        self.items.len() != before
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn items(&self) -> &[ToastItem] {
        &self.items
    }
}

fn bookmark_toast_ref(msg: &str) -> Option<&str> {
    msg.strip_prefix("Bookmarked ")
        .or_else(|| msg.strip_prefix("Removed bookmark "))
        .filter(|s| !s.is_empty())
}

pub fn render_toast_stack(
    toasts: &ToastQueue,
    palette: &'static Palette,
    on_event: impl Fn(OverlayEvent, &mut App) + 'static,
) -> impl IntoElement {
    let cb: OverlayCallback = Rc::new(on_event);
    div()
        .absolute()
        .bottom(px(space::S6))
        .left_0()
        .right_0()
        .px(px(space::S4))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(space::S2))
        .children(toasts.items().iter().map(|toast| {
            let id = toast.id;
            let cb_d = cb.clone();
            div()
                .id(SharedString::from(format!("toast-{id}")))
                .max_w(px(460.0))
                .px(px(space::S4))
                .py(px(space::S2 + 2.0))
                .rounded(px(radius::PILL))
                .bg(palette.ink)
                .shadow(palette.shadows.popover.to_vec())
                .cursor_pointer()
                .on_click(move |_, _, cx| cb_d(OverlayEvent::DismissToast(id), cx))
                .font_family(theme::UI_FONT)
                .text_size(px(text::UI_STRONG.size))
                .text_color(palette.paper)
                .child(toast.message.clone())
        }))
}

// -----------------------------------------------------------------------------
// First-Launch Onboarding Flow
// -----------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct OnboardingState {
    pub open: bool,
    pub step: usize,
}

impl OnboardingState {
    pub fn open_first_launch(&mut self) {
        self.open = true;
        self.step = 0;
    }

    pub fn finish(&mut self) {
        self.open = false;
        self.step = 0;
    }
}

pub fn render_onboarding(
    state: &OnboardingState,
    library: &Library,
    settings: &Settings,
    palette: &'static Palette,
    on_event: impl Fn(OverlayEvent, &mut App) + 'static,
) -> impl IntoElement {
    let cb: OverlayCallback = Rc::new(on_event);
    let theme = settings.theme;
    let step = state.step.min(2);
    let cb_skip = cb.clone();
    let cb_back = cb.clone();
    let cb_next = cb.clone();

    let step_content = match step {
        0 => div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(space::S3))
            .py(px(space::S4))
            .child(
                div()
                    .w(px(56.0))
                    .h(px(56.0))
                    .rounded(px(radius::LG))
                    .bg(palette.accent_soft)
                    .flex()
                    .items_center()
                    .justify_center()
                    .font_family(theme::READING_FONT)
                    .text_size(px(28.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.accent)
                    .child("H"),
            )
            .child(
                div()
                    .font_family(theme::READING_FONT)
                    .text_size(px(text::HEADING.size))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.ink)
                    .child("Welcome to Hephzibah Bible"),
            )
            .child(
                div()
                    .max_w(px(420.0))
                    .font_family(theme::UI_FONT)
                    .text_size(px(text::UI.size))
                    .line_height(px(22.0))
                    .text_color(palette.ink_2)
                    .child(
                        "Distraction-free Scripture reading, instant offline search, local study notes, and live church presentation — all fast and private on your computer.",
                    ),
            )
            .into_any_element(),
        1 => div()
            .flex()
            .flex_col()
            .gap(px(space::S4))
            .child(
                div()
                    .font_family(theme::READING_FONT)
                    .text_size(px(text::SUBTITLE.size))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.ink)
                    .child("Choose Your Reading Appearance"),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(space::S2))
                    .children(Theme::ALL.into_iter().map(|t| {
                        let cb_t = cb.clone();
                        Button::new(SharedString::from(format!("ob-th-{}", t.label())), t.label(), theme)
                            .kind(ButtonKind::Secondary)
                            .selected(settings.theme == t)
                            .on_click(move |_, _, cx| cb_t(OverlayEvent::OnboardingSetTheme(t), cx))
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(space::S2))
                    .children(Accent::ALL.into_iter().map(|acc| {
                        let cb_a = cb.clone();
                        let active = settings.accent == acc;
                        div()
                            .id(SharedString::from(format!("ob-acc-{acc:?}")))
                            .px(px(space::S3))
                            .py(px(space::S1 + 2.0))
                            .rounded(px(radius::PILL))
                            .cursor_pointer()
                            .bg(if active { palette.accent_soft } else { palette.fill })
                            .border_1()
                            .border_color(if active { palette.accent } else { palette.border })
                            .on_click(move |_, _, cx| cb_a(OverlayEvent::OnboardingSetAccent(acc), cx))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(space::S1 + 2.0))
                            .child(
                                div()
                                    .w(px(12.0))
                                    .h(px(12.0))
                                    .rounded(px(radius::PILL))
                                    .bg(theme::accent_swatch(acc)),
                            )
                            .child(
                                div()
                                    .font_family(theme::UI_FONT)
                                    .text_size(px(text::SMALL.size))
                                    .text_color(palette.ink)
                                    .child(acc.label()),
                            )
                    })),
            )
            .child(
                div()
                    .p(px(space::S4))
                    .rounded(px(radius::MD))
                    .bg(palette.paper)
                    .border_1()
                    .border_color(palette.border)
                    .font_family(theme::READING_FONT)
                    .text_size(px(text::SNIPPET.size))
                    .line_height(px(text::SNIPPET.line_height))
                    .text_color(palette.ink)
                    .child("In the beginning was the Word, and the Word was with God, and the Word was God."),
            )
            .into_any_element(),
        _ => div()
            .flex()
            .flex_col()
            .gap(px(space::S3))
            .child(
                div()
                    .font_family(theme::READING_FONT)
                    .text_size(px(text::SUBTITLE.size))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.ink)
                    .child("Pick a Starting Translation"),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::S1 + 2.0))
                    .children(library.entries().iter().take(6).map(|entry| {
                        let id = entry.meta.id.clone();
                        let id_c = id.clone();
                        let cb_tr = cb.clone();
                        let active = id == settings.translation;
                        div()
                            .id(SharedString::from(format!("ob-tr-{id}")))
                            .p(px(space::S3))
                            .rounded(px(radius::MD))
                            .cursor_pointer()
                            .bg(if active { palette.accent_soft } else { palette.fill })
                            .border_1()
                            .border_color(if active { palette.accent } else { palette.border })
                            .on_click(move |_, _, cx| {
                                cb_tr(OverlayEvent::OnboardingSetTranslation(id_c.clone()), cx)
                            })
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(space::S2))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(space::S2))
                                    .child(Badge::subtle(entry.meta.abbrev.clone(), palette))
                                    .child(
                                        div()
                                            .font_family(theme::UI_FONT)
                                            .text_size(px(text::UI_STRONG.size))
                                            .text_color(palette.ink)
                                            .child(entry.meta.name.clone()),
                                    ),
                            )
                            .when(active, |this| this.child(Badge::accent("Selected", palette)))
                    })),
            )
            .into_any_element(),
    };

    div()
        .id("onboarding-scrim")
        .absolute()
        .inset_0()
        .bg(palette.scrim)
        .p(px(space::S4))
        .flex()
        .items_center()
        .justify_center()
        .occlude()
        .child(
            div()
                .w_full()
                .max_w(px(540.0))
                .max_h(px(520.0))
                .p(px(space::S6))
                .rounded(px(radius::LG))
                .bg(palette.surface)
                .border_1()
                .border_color(palette.border)
                .shadow(palette.shadows.modal.to_vec())
                .flex()
                .flex_col()
                .gap(px(space::S4))
                .child(step_content)
                .child(Divider::horizontal(palette))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(space::S2))
                        .child(
                            div()
                                .font_family(theme::UI_FONT)
                                .text_size(px(text::CAPTION.size))
                                .text_color(palette.ink_3)
                                .child(format!("Step {} of 3", step + 1)),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(space::S2))
                                .child(
                                    Button::new("ob-skip", "Skip", theme)
                                        .kind(ButtonKind::Ghost)
                                        .size(ButtonSize::Compact)
                                        .on_click(move |_, _, cx| {
                                            cb_skip(OverlayEvent::OnboardingFinish, cx)
                                        }),
                                )
                                .when(step > 0, |this| {
                                    this.child(
                                        Button::new("ob-back", "Back", theme)
                                            .kind(ButtonKind::Secondary)
                                            .size(ButtonSize::Compact)
                                            .on_click(move |_, _, cx| {
                                                cb_back(OverlayEvent::OnboardingStep(step - 1), cx)
                                            }),
                                    )
                                })
                                .child(
                                    Button::new(
                                        "ob-next",
                                        if step < 2 { "Continue" } else { "Start Reading" },
                                        theme,
                                    )
                                    .kind(ButtonKind::Primary)
                                    .size(ButtonSize::Compact)
                                    .on_click(move |_, _, cx| {
                                        if step < 2 {
                                            cb_next(OverlayEvent::OnboardingStep(step + 1), cx);
                                        } else {
                                            cb_next(OverlayEvent::OnboardingFinish, cx);
                                        }
                                    }),
                                ),
                        ),
                ),
        )
}

// -----------------------------------------------------------------------------
// Share Verse Image Sheet + Pure-Rust PNG Exporter
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct ShareSheetState {
    pub open: bool,
    pub verses: Vec<VerseRef>,
    pub reference_label: String,
    pub translation_abbrev: String,
    pub verse_text: String,
}

impl ShareSheetState {
    pub fn open_for(
        &mut self,
        verses: Vec<VerseRef>,
        reference_label: String,
        translation_abbrev: String,
        verse_text: String,
    ) {
        self.open = true;
        self.verses = verses;
        self.reference_label = reference_label;
        self.translation_abbrev = translation_abbrev;
        self.verse_text = verse_text;
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn formatted_copy_text(&self, opts: &ShareOptions) -> String {
        let footer = match (opts.reference, opts.translation) {
            (true, true) => format!("{} ({})", self.reference_label, self.translation_abbrev),
            (true, false) => self.reference_label.clone(),
            (false, true) => self.translation_abbrev.clone(),
            (false, false) => String::new(),
        };
        match opts.copy {
            CopyFormat::Plain => self.verse_text.clone(),
            CopyFormat::WithReference => {
                if footer.is_empty() {
                    self.verse_text.clone()
                } else {
                    format!("“{}” — {footer}", self.verse_text)
                }
            }
            CopyFormat::Markdown => {
                if footer.is_empty() {
                    format!("> {}", self.verse_text)
                } else {
                    format!("> {}\n>\n> — **{footer}**", self.verse_text)
                }
            }
        }
    }
}

struct CardColors {
    bg: Hsla,
    ink: Hsla,
    accent: Hsla,
    muted: Hsla,
    rgba_bg: [u8; 4],
    rgba_accent: [u8; 4],
    rgba_border: [u8; 4],
}

fn card_colors(style: CardStyle) -> CardColors {
    let from_p =
        |p: &'static Palette, rgba_bg: [u8; 4], rgba_accent: [u8; 4], rgba_border: [u8; 4]| CardColors {
            bg: p.paper,
            ink: p.ink,
            accent: p.accent,
            muted: p.ink_3,
            rgba_bg,
            rgba_accent,
            rgba_border,
        };
    match style {
        CardStyle::Paper => from_p(
            theme::active_palette(Theme::Light),
            [0xFA, 0xF8, 0xF4, 0xFF],
            [0x8E, 0x2B, 0x2B, 0xFF],
            [0xE2, 0xDC, 0xD2, 0xFF],
        ),
        CardStyle::Sepia => from_p(
            theme::active_palette(Theme::Sepia),
            [0xF5, 0xEC, 0xDC, 0xFF],
            [0x8A, 0x5A, 0x2B, 0xFF],
            [0xDE, 0xCF, 0xB8, 0xFF],
        ),
        CardStyle::Night => from_p(
            theme::active_palette(Theme::Dark),
            [0x15, 0x16, 0x1A, 0xFF],
            [0xE2, 0xB8, 0x72, 0xFF],
            [0x2C, 0x2E, 0x36, 0xFF],
        ),
        CardStyle::Ink => CardColors {
            bg: theme::active_palette(Theme::Light).accent,
            ink: hsla(0.0, 0.0, 1.0, 0.98),
            accent: hsla(0.0, 0.0, 1.0, 0.92),
            muted: hsla(0.0, 0.0, 1.0, 0.72),
            rgba_bg: [0x2A, 0x36, 0x48, 0xFF],
            rgba_accent: [0xF5, 0xF3, 0xEE, 0xFF],
            rgba_border: [0x47, 0x56, 0x6B, 0xFF],
        },
    }
}

/// Renders a verse card PNG buffer with real wrapped verse text and enabled metadata.
pub fn render_verse_card_png(state: &ShareSheetState, opts: &ShareOptions) -> anyhow::Result<Vec<u8>> {
    let (w, h): (u32, u32) = match opts.shape {
        Shape::Square => (1080, 1080),
        Shape::Portrait => (1080, 1350),
        Shape::Wide => (1280, 720),
    };
    let c = card_colors(opts.style);
    let mut img = RgbaImage::from_pixel(w, h, Rgba(c.rgba_bg));
    let pad = 56u32;

    // Subtle inset frame border and top accent bar.
    for x in pad..(w - pad) {
        img.put_pixel(x, pad, Rgba(c.rgba_border));
        img.put_pixel(x, h - pad, Rgba(c.rgba_border));
    }
    for y in pad..(h - pad) {
        img.put_pixel(pad, y, Rgba(c.rgba_border));
        img.put_pixel(w - pad, y, Rgba(c.rgba_border));
    }
    let bar_w = 120u32;
    let bar_x0 = (w - bar_w) / 2;
    for x in bar_x0..(bar_x0 + bar_w) {
        for y in (pad + 44)..(pad + 50) {
            img.put_pixel(x, y, Rgba(c.rgba_accent));
        }
    }

    // Wrap verse text cleanly to fit inside the card margins and draw crisp scaled glyphs.
    let body_scale = if opts.shape == Shape::Wide { 4u32 } else { 5u32 };
    let char_adv = 6 * body_scale;
    let line_h = 10 * body_scale;
    let max_cols = ((w - pad * 3) / char_adv).max(16) as usize;
    let quote = format!("\"{}\"", state.verse_text.trim());
    let lines = wrap_card_lines(&quote, max_cols, 12);

    let meta_line = match (opts.reference, opts.translation) {
        (true, true) => Some(format!("{} · {}", state.reference_label, state.translation_abbrev)),
        (true, false) => Some(state.reference_label.clone()),
        (false, true) => Some(state.translation_abbrev.clone()),
        (false, false) => None,
    };
    let meta_scale = 3u32;
    let total_h = (lines.len() as u32) * line_h + if meta_line.is_some() { 56 + 8 * meta_scale } else { 0 };
    let mut y = (h.saturating_sub(total_h)) / 2;
    let ink_rgba = if matches!(opts.style, CardStyle::Night | CardStyle::Ink) {
        [0xF2, 0xEF, 0xE9, 0xFF]
    } else {
        [0x1E, 0x1F, 0x24, 0xFF]
    };

    for line in &lines {
        let line_w = (line.chars().count() as u32) * char_adv;
        let x0 = (w.saturating_sub(line_w)) / 2;
        draw_bitmap_text(&mut img, line, x0, y, body_scale, Rgba(ink_rgba));
        y += line_h;
    }

    if let Some(meta) = meta_line {
        y += 32;
        let meta_adv = 6 * meta_scale;
        let meta_w = (meta.chars().count() as u32) * meta_adv;
        let x0 = (w.saturating_sub(meta_w)) / 2;
        draw_bitmap_text(&mut img, &meta, x0, y, meta_scale, Rgba(c.rgba_accent));
    }

    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png)?;
    Ok(out.into_inner())
}

fn wrap_card_lines(text: &str, max_cols: usize, max_lines: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        let wlen = word.chars().count();
        if !cur.is_empty() && cur.chars().count() + 1 + wlen > max_cols {
            lines.push(std::mem::take(&mut cur));
            if lines.len() >= max_lines {
                if let Some(last) = lines.last_mut() {
                    last.push_str("...");
                }
                return lines;
            }
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(word);
    }
    if !cur.is_empty() && lines.len() < max_lines {
        lines.push(cur);
    }
    lines
}

fn draw_bitmap_text(img: &mut RgbaImage, text: &str, x0: u32, y0: u32, scale: u32, color: Rgba<u8>) {
    let (iw, ih) = img.dimensions();
    let mut cx = x0;
    for ch in text.chars() {
        let rows = glyph_5x7(ch);
        for (ry, &bits) in rows.iter().enumerate() {
            for rx in 0..5u32 {
                if (bits >> (4 - rx)) & 1 != 0 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            let px_x = cx + rx * scale + sx;
                            let px_y = y0 + (ry as u32) * scale + sy;
                            if px_x < iw && px_y < ih {
                                img.put_pixel(px_x, px_y, color);
                            }
                        }
                    }
                }
            }
        }
        cx = cx.saturating_add(6 * scale);
    }
}

/// Compact 5×7 ASCII bitmap glyphs (normalized punctuation/smart-quotes for Scripture).
fn glyph_5x7(ch: char) -> [u8; 7] {
    let norm = match ch {
        '“' | '”' => '"',
        '‘' | '’' => '\'',
        '—' | '–' => '-',
        '·' => '.',
        other => other.to_ascii_uppercase(),
    };
    match norm {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x0E, 0x10, 0x1E, 0x11, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x01, 0x0E],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x08],
        ':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        ';' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x04, 0x08],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        '?' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x00, 0x04],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '\'' => [0x04, 0x04, 0x08, 0x00, 0x00, 0x00, 0x00],
        '"' => [0x0A, 0x0A, 0x00, 0x00, 0x00, 0x00, 0x00],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        _ => [0x00; 7],
    }
}

pub fn render_share_sheet(
    state: &ShareSheetState,
    opts: &ShareOptions,
    theme: Theme,
    palette: &'static Palette,
    on_event: impl Fn(OverlayEvent, &mut App) + 'static,
) -> impl IntoElement {
    let cb: OverlayCallback = Rc::new(on_event);
    let cb_scrim = cb.clone();
    let cb_close = cb.clone();
    let cb_ref = cb.clone();
    let cb_tr = cb.clone();
    let cb_red = cb.clone();
    let cb_copy = cb.clone();
    let cb_save = cb.clone();
    let cc = card_colors(opts.style);

    let (card_w, card_h) = match opts.shape {
        Shape::Square => (260.0, 260.0),
        Shape::Portrait => (250.0, 310.0),
        Shape::Wide => (300.0, 190.0),
    };
    let footer = match (opts.reference, opts.translation) {
        (true, true) => format!("{} · {}", state.reference_label, state.translation_abbrev),
        (true, false) => state.reference_label.clone(),
        (false, true) => state.translation_abbrev.clone(),
        (false, false) => String::new(),
    };

    div()
        .id("share-sheet-scrim")
        .absolute()
        .inset_0()
        .bg(palette.scrim)
        .p(px(space::S4))
        .flex()
        .items_center()
        .justify_center()
        .occlude()
        .on_mouse_down(MouseButton::Left, move |_, _, cx| cb_scrim(OverlayEvent::ShareClose, cx))
        .child(
            div()
                .id("share-sheet-card")
                .w_full()
                .max_w(px(740.0))
                .max_h(px(580.0))
                .p(px(space::S4))
                .rounded(px(radius::LG))
                .bg(palette.surface)
                .border_1()
                .border_color(palette.border)
                .shadow(palette.shadows.modal.to_vec())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .flex()
                .flex_col()
                .gap(px(space::S3))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .font_family(theme::READING_FONT)
                                .text_size(px(text::SUBTITLE.size))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.ink)
                                .child("Share Verse Card"),
                        )
                        .child(
                            Button::new("share-close", "Close", theme)
                                .kind(ButtonKind::Ghost)
                                .size(ButtonSize::Compact)
                                .on_click(move |_, _, cx| cb_close(OverlayEvent::ShareClose, cx)),
                        ),
                )
                .child(Divider::horizontal(palette))
                .child(
                    div()
                        .id("share-sheet-body")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_start()
                        .gap(px(space::S4))
                        // Live Card Preview Well
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(260.0))
                                .p(px(space::S4))
                                .rounded(px(radius::MD))
                                .bg(palette.fill)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    div()
                                        .w(px(card_w))
                                        .min_h(px(card_h))
                                        .p(px(space::S4))
                                        .rounded(px(radius::MD))
                                        .bg(cc.bg)
                                        .border_1()
                                        .border_color(palette.border)
                                        .shadow(palette.shadows.panel.to_vec())
                                        .flex()
                                        .flex_col()
                                        .justify_between()
                                        .gap(px(space::S3))
                                        .child(
                                            div()
                                                .w(px(36.0))
                                                .h(px(3.0))
                                                .rounded(px(radius::PILL))
                                                .bg(cc.accent),
                                        )
                                        .child(
                                            div()
                                                .font_family(theme::READING_FONT)
                                                .text_size(px(text::SNIPPET.size))
                                                .line_height(px(text::SNIPPET.line_height))
                                                .text_color(cc.ink)
                                                .child(state.verse_text.clone()),
                                        )
                                        .when(!footer.is_empty(), |this| {
                                            this.child(
                                                div()
                                                    .font_family(theme::UI_FONT)
                                                    .text_size(px(text::CAPTION.size))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(cc.muted)
                                                    .child(footer),
                                            )
                                        }),
                                ),
                        )
                        // Card Controls
                        .child(
                            div()
                                .w(px(280.0))
                                .flex_shrink_0()
                                .flex()
                                .flex_col()
                                .gap(px(space::S3))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(space::S1))
                                        .child(section_cap("Style", palette))
                                        .child(
                                            div().flex().flex_row().flex_wrap().gap(px(space::S1)).children(
                                                [
                                                    (CardStyle::Paper, "Paper"),
                                                    (CardStyle::Sepia, "Sepia"),
                                                    (CardStyle::Night, "Night"),
                                                    (CardStyle::Ink, "Ink"),
                                                ]
                                                .into_iter()
                                                .map(
                                                    |(st, lbl)| {
                                                        let cb_s = cb.clone();
                                                        Button::new(
                                                            SharedString::from(format!("sh-st-{lbl}")),
                                                            lbl,
                                                            theme,
                                                        )
                                                        .kind(ButtonKind::Ghost)
                                                        .selected(opts.style == st)
                                                        .size(ButtonSize::Compact)
                                                        .on_click(move |_, _, cx| {
                                                            cb_s(OverlayEvent::ShareSetStyle(st), cx)
                                                        })
                                                    },
                                                ),
                                            ),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(space::S1))
                                        .child(section_cap("Aspect", palette))
                                        .child(
                                            div().flex().flex_row().flex_wrap().gap(px(space::S1)).children(
                                                [
                                                    (Shape::Square, "Square"),
                                                    (Shape::Portrait, "Portrait"),
                                                    (Shape::Wide, "Wide"),
                                                ]
                                                .into_iter()
                                                .map(
                                                    |(sh, lbl)| {
                                                        let cb_sh = cb.clone();
                                                        Button::new(
                                                            SharedString::from(format!("sh-sh-{lbl}")),
                                                            lbl,
                                                            theme,
                                                        )
                                                        .kind(ButtonKind::Ghost)
                                                        .selected(opts.shape == sh)
                                                        .size(ButtonSize::Compact)
                                                        .on_click(move |_, _, cx| {
                                                            cb_sh(OverlayEvent::ShareSetShape(sh), cx)
                                                        })
                                                    },
                                                ),
                                            ),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .flex_wrap()
                                        .gap(px(space::S1))
                                        .child(
                                            Button::new("sh-ref", "Reference", theme)
                                                .kind(ButtonKind::Ghost)
                                                .selected(opts.reference)
                                                .size(ButtonSize::Compact)
                                                .on_click(move |_, _, cx| {
                                                    cb_ref(OverlayEvent::ShareToggleReference, cx)
                                                }),
                                        )
                                        .child(
                                            Button::new("sh-tr", "Translation", theme)
                                                .kind(ButtonKind::Ghost)
                                                .selected(opts.translation)
                                                .size(ButtonSize::Compact)
                                                .on_click(move |_, _, cx| {
                                                    cb_tr(OverlayEvent::ShareToggleTranslation, cx)
                                                }),
                                        )
                                        .child(
                                            Button::new("sh-red", "Red Letters", theme)
                                                .kind(ButtonKind::Ghost)
                                                .selected(opts.red_letters)
                                                .size(ButtonSize::Compact)
                                                .on_click(move |_, _, cx| {
                                                    cb_red(OverlayEvent::ShareToggleRedLetters, cx)
                                                }),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(space::S1))
                                        .child(section_cap("Copy Format", palette))
                                        .child(
                                            div().flex().flex_row().flex_wrap().gap(px(space::S1)).children(
                                                [
                                                    (CopyFormat::Plain, "Plain"),
                                                    (CopyFormat::WithReference, "With Ref"),
                                                    (CopyFormat::Markdown, "Markdown"),
                                                ]
                                                .into_iter()
                                                .map(
                                                    |(fmt, lbl)| {
                                                        let cb_f = cb.clone();
                                                        Button::new(
                                                            SharedString::from(format!("sh-fmt-{lbl}")),
                                                            lbl,
                                                            theme,
                                                        )
                                                        .kind(ButtonKind::Ghost)
                                                        .selected(opts.copy == fmt)
                                                        .size(ButtonSize::Compact)
                                                        .on_click(move |_, _, cx| {
                                                            cb_f(OverlayEvent::ShareSetCopyFormat(fmt), cx)
                                                        })
                                                    },
                                                ),
                                            ),
                                        ),
                                )
                                .child(Divider::horizontal(palette))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .flex_wrap()
                                        .gap(px(space::S2))
                                        .child(
                                            Button::new("sh-save-png", "Save PNG…", theme)
                                                .kind(ButtonKind::Primary)
                                                .size(ButtonSize::Compact)
                                                .on_click(move |_, _, cx| {
                                                    cb_save(OverlayEvent::ShareSavePng, cx)
                                                }),
                                        )
                                        .child(
                                            Button::new("sh-copy-txt", "Copy Text", theme)
                                                .kind(ButtonKind::Secondary)
                                                .size(ButtonSize::Compact)
                                                .on_click(move |_, _, cx| {
                                                    cb_copy(OverlayEvent::ShareCopyText, cx)
                                                }),
                                        ),
                                ),
                        ),
                ),
        )
}

// -----------------------------------------------------------------------------
// Keyboard Shortcuts Overlay (? / ⌘/)
// -----------------------------------------------------------------------------

pub fn render_shortcuts_overlay(
    settings: &Settings,
    palette: &'static Palette,
    on_event: impl Fn(OverlayEvent, &mut App) + 'static,
) -> impl IntoElement {
    let cb: OverlayCallback = Rc::new(on_event);
    let cb_scrim = cb.clone();
    let cb_close = cb.clone();
    let cb_cust = cb.clone();
    let theme = settings.theme;

    div()
        .id("shortcuts-overlay-scrim")
        .absolute()
        .inset_0()
        .bg(palette.scrim)
        .p(px(space::S4))
        .flex()
        .items_center()
        .justify_center()
        .occlude()
        .on_mouse_down(MouseButton::Left, move |_, _, cx| cb_scrim(OverlayEvent::ShortcutsClose, cx))
        .child(
            div()
                .id("shortcuts-overlay-card")
                .w_full()
                .max_w(px(760.0))
                .max_h(px(560.0))
                .p(px(space::S4))
                .rounded(px(radius::LG))
                .bg(palette.surface)
                .border_1()
                .border_color(palette.border)
                .shadow(palette.shadows.modal.to_vec())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .flex()
                .flex_col()
                .gap(px(space::S3))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(space::S2))
                        .child(
                            div()
                                .font_family(theme::READING_FONT)
                                .text_size(px(text::SUBTITLE.size))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.ink)
                                .child("Keyboard Shortcuts"),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(space::S2))
                                .child(
                                    Button::new("sc-ov-settings", "Customize…", theme)
                                        .kind(ButtonKind::Secondary)
                                        .size(ButtonSize::Compact)
                                        .on_click(move |_, _, cx| {
                                            cb_cust(OverlayEvent::ShortcutsOpenSettings, cx)
                                        }),
                                )
                                .child(
                                    Button::new("sc-ov-close", "Close", theme)
                                        .kind(ButtonKind::Ghost)
                                        .size(ButtonSize::Compact)
                                        .on_click(move |_, _, cx| cb_close(OverlayEvent::ShortcutsClose, cx)),
                                ),
                        ),
                )
                .child(Divider::horizontal(palette))
                .child(
                    div()
                        .id("shortcuts-overlay-scroll")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_start()
                        .gap(px(space::S4))
                        .children(keymap::GROUPS.into_iter().map(|group| {
                            div()
                                .flex_1()
                                .min_w(px(210.0))
                                .flex()
                                .flex_col()
                                .gap(px(space::S2))
                                .child(section_cap(group, palette))
                                .children(keymap::ALL.iter().filter(|s| s.group == group).map(|sc| {
                                    let caps = keymap::keycaps(sc, &settings.shortcuts);
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(space::S2))
                                        .child(
                                            div()
                                                .font_family(theme::UI_FONT)
                                                .text_size(px(text::SMALL.size))
                                                .text_color(palette.ink)
                                                .child(sc.label),
                                        )
                                        .child(
                                            div().flex().flex_row().items_center().gap(px(2.0)).children(
                                                caps.into_iter().map(|cap| Keycap::new(cap, palette)),
                                            ),
                                        )
                                }))
                        })),
                ),
        )
}

// -----------------------------------------------------------------------------
// In-App Update Status Sheet
// -----------------------------------------------------------------------------

pub fn render_update_sheet(
    theme: Theme,
    palette: &'static Palette,
    on_event: impl Fn(OverlayEvent, &mut App) + 'static,
) -> impl IntoElement {
    let cb: OverlayCallback = Rc::new(on_event);
    let cb_scrim = cb.clone();
    let cb_dismiss = cb.clone();
    let cb_inst = cb.clone();
    let cb_retry = cb.clone();
    let status = updater::status();

    let (title, body, frac) = match &status {
        updater::Status::Checking => {
            ("Checking for Updates…", "Looking for a newer release of Hephzibah Bible.".to_string(), None)
        }
        updater::Status::UpToDate => (
            "You’re Up to Date",
            format!("Hephzibah Bible {} is the latest version.", updater::CURRENT),
            None,
        ),
        updater::Status::Available { version } => {
            ("Update Available", format!("Hephzibah Bible {version} is ready to download and install."), None)
        }
        updater::Status::Downloading { version, progress } => {
            let total = progress.total().max(1);
            let f = (progress.done() as f32 / total as f32).clamp(0.0, 1.0);
            ("Downloading Update…", format!("Downloading {version} ({:.0}%)…", f * 100.0), Some(f))
        }
        updater::Status::Installing { version } => {
            ("Installing Update…", format!("Launching installer for {version}…"), Some(1.0))
        }
        updater::Status::Failed { message, .. } => ("Update Failed", message.clone(), None),
        updater::Status::Unsupported => (
            "Manual Updates Only",
            "This build cannot update itself automatically. Visit Releases to download the latest installer."
                .to_string(),
            None,
        ),
        updater::Status::Idle => ("Updates", "Up to date.".to_string(), None),
    };

    div()
        .id("update-sheet-scrim")
        .absolute()
        .inset_0()
        .bg(palette.scrim)
        .p(px(space::S4))
        .flex()
        .items_center()
        .justify_center()
        .occlude()
        .on_mouse_down(MouseButton::Left, move |_, _, cx| cb_scrim(OverlayEvent::UpdateDismiss, cx))
        .child(
            div()
                .w_full()
                .max_w(px(420.0))
                .p(px(space::S4))
                .rounded(px(radius::LG))
                .bg(palette.surface)
                .border_1()
                .border_color(palette.border)
                .shadow(palette.shadows.modal.to_vec())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .flex()
                .flex_col()
                .gap(px(space::S3))
                .child(
                    div()
                        .font_family(theme::READING_FONT)
                        .text_size(px(text::SUBTITLE.size))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.ink)
                        .child(title),
                )
                .child(
                    div()
                        .font_family(theme::UI_FONT)
                        .text_size(px(text::UI.size))
                        .text_color(palette.ink_2)
                        .child(body),
                )
                .when_some(frac, |this, f| {
                    this.child(
                        div()
                            .w_full()
                            .h(px(6.0))
                            .rounded(px(radius::PILL))
                            .bg(palette.fill)
                            .overflow_hidden()
                            .child(div().h_full().w(px(360.0 * f)).bg(palette.accent)),
                    )
                })
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .justify_end()
                        .gap(px(space::S2))
                        .when(matches!(status, updater::Status::Available { .. }), |this| {
                            this.child(
                                Button::new("upd-sheet-install", "Update Now", theme)
                                    .kind(ButtonKind::Primary)
                                    .size(ButtonSize::Compact)
                                    .on_click(move |_, _, cx| cb_inst(OverlayEvent::UpdateInstall, cx)),
                            )
                        })
                        .when(matches!(status, updater::Status::Failed { .. }), |this| {
                            this.child(
                                Button::new("upd-sheet-retry", "Retry", theme)
                                    .kind(ButtonKind::Primary)
                                    .size(ButtonSize::Compact)
                                    .on_click(move |_, _, cx| cb_retry(OverlayEvent::UpdateRetry, cx)),
                            )
                        })
                        .child(
                            Button::new("upd-sheet-dismiss", "Close", theme)
                                .kind(ButtonKind::Secondary)
                                .size(ButtonSize::Compact)
                                .on_click(move |_, _, cx| cb_dismiss(OverlayEvent::UpdateDismiss, cx)),
                        ),
                ),
        )
}

fn section_cap(label: &'static str, palette: &'static Palette) -> impl IntoElement {
    div()
        .font_family(theme::UI_FONT)
        .text_size(px(text::LABEL.size))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette.ink_3)
        .child(label.to_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toast_queue_caps_deduplicates_and_expires() {
        let mut q = ToastQueue::default();
        let t0 = Instant::now();
        q.push("Saved note", t0);
        q.push("Saved note", t0 + Duration::from_millis(200));
        assert_eq!(q.items().len(), 1);
        q.push("Second", t0 + Duration::from_millis(300));
        q.push("Third", t0 + Duration::from_millis(400));
        q.push("Fourth", t0 + Duration::from_millis(500));
        assert_eq!(q.items().len(), 3);
        assert!(q.prune(t0 + Duration::from_secs(5)));
        assert!(q.is_empty());
    }

    #[test]
    fn share_sheet_formats_text_and_renders_valid_png() {
        let mut st = ShareSheetState::default();
        st.open_for(
            vec![VerseRef::new(bible_core::BookId::PSALMS, 23, 1)],
            "Psalms 23:1".into(),
            "KJV".into(),
            "The LORD is my shepherd; I shall not want.".into(),
        );
        let opts = ShareOptions::default();
        assert!(st.formatted_copy_text(&opts).contains("Psalms 23:1 (KJV)"));

        let bytes = render_verse_card_png(&st, &opts).expect("encode verse PNG");
        // PNG magic signature
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        let decoded = image::load_from_memory(&bytes).expect("decode PNG");
        assert_eq!(decoded.width(), 1080);
        assert_eq!(decoded.height(), 1350);
    }
}
