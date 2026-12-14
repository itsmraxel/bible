//! GPUI Presentation Stage renderer: centered vertical focus wheel, `Literata` rich typography
//! (red letters, italics, OpenType `c2sc` small-caps `LORD`), GPU-native linear-gradient fade
//! masks, blackout state, and single-screen floating HUD + voice confirmation banner.

use std::rc::Rc;
use std::sync::Arc;

use bible_core::model::{MarkKind, Style};
use gpui::{
    App, Font, FontFeatures, FontStyle, FontWeight, Hsla, IntoElement, ScrollDelta, SharedString,
    StyledText, TextRun, div, hsla, prelude::*, px,
};

use crate::gpui_ui::primitives::{Badge, Button, ButtonKind, ButtonSize, FadeMask, Keycap};
use crate::gpui_ui::theme::{self, Palette, Theme, radius, space, text};
use crate::presenter::{ResolvedVerse, StageContent, StageTheme, VoiceBanner};
use crate::sermon;

use super::{PresenterCallback, PresenterEvent, PresenterModel};

/// GPUI color scheme resolved for the active [`StageTheme`] and app [`Theme`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StagePalette {
    pub bg: Hsla,
    pub ink: Hsla,
    pub ink_muted: Hsla,
    pub accent: Hsla,
    pub red_letter: Hsla,
    pub is_dark: bool,
}

impl StagePalette {
    pub fn resolve(stage_theme: StageTheme, app_theme: Theme) -> Self {
        match stage_theme {
            StageTheme::PureBlack => Self {
                bg: rgb_hsla(0x09, 0x0A, 0x0D),
                ink: rgb_hsla(0xF5, 0xF3, 0xEE),
                ink_muted: rgb_hsla(0xA6, 0xA2, 0x99),
                accent: rgb_hsla(0xE2, 0xB8, 0x72),
                red_letter: rgb_hsla(0xE5, 0x6B, 0x63),
                is_dark: true,
            },
            StageTheme::FollowApp => Self::from_app_palette(theme::active_palette(app_theme), app_theme.is_dark()),
            StageTheme::Light => Self::from_app_palette(theme::active_palette(Theme::Light), false),
            StageTheme::Sepia => Self::from_app_palette(theme::active_palette(Theme::Sepia), false),
            StageTheme::Dark => Self::from_app_palette(theme::active_palette(Theme::Dark), true),
        }
    }

    fn from_app_palette(p: &Palette, is_dark: bool) -> Self {
        Self {
            bg: p.paper,
            ink: p.ink,
            ink_muted: p.ink_3,
            accent: p.accent,
            red_letter: p.rubric,
            is_dark,
        }
    }
}

fn rgb_hsla(r: u8, g: u8, b: u8) -> Hsla {
    let rgba = gpui::Rgba {
        r: f32::from(r) / 255.0,
        g: f32::from(g) / 255.0,
        b: f32::from(b) / 255.0,
        a: 1.0,
    };
    rgba.into()
}

/// Builds GPUI [`StyledText`] from a [`ResolvedVerse`] preserving red letters, italics, bold,
/// small-caps `LORD` (`c2sc`), and verse-number superscripts with an overall opacity multiplier.
pub fn build_stage_styled_text(
    verse: &ResolvedVerse,
    colors: StagePalette,
    red_letters: bool,
    opacity: f32,
) -> StyledText {
    let Some(vv) = verse.translation.verse_view(verse.global_index) else {
        return StyledText::new("");
    };
    let mut text_buf = String::with_capacity(vv.text.len() + 8);
    let mut runs: Vec<TextRun> = Vec::new();
    let base_ink = colors.ink.opacity(opacity);
    let rubric = colors.red_letter.opacity(opacity);

    let mut push_run = |slice: &str, is_wj: bool, is_bold: bool, is_italic: bool, small_caps: bool| {
        if slice.is_empty() {
            return;
        }
        let len = slice.len();
        text_buf.push_str(slice);
        let color = if is_wj && red_letters { rubric } else { base_ink };
        let font = Font {
            family: theme::READING_FONT.into(),
            features: if small_caps {
                FontFeatures(Arc::new(vec![("c2sc".into(), 1)]))
            } else {
                FontFeatures::default()
            },
            fallbacks: None,
            weight: if is_bold { FontWeight::SEMIBOLD } else { FontWeight::NORMAL },
            style: if is_italic { FontStyle::Italic } else { FontStyle::Normal },
        };
        runs.push(TextRun {
            len,
            font,
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        });
    };

    // Split text on span/mark boundaries.
    let raw = vv.text;
    let mut cuts = vec![0usize, raw.len()];
    for sp in vv.spans {
        cuts.push((sp.start as usize).min(raw.len()));
        cuts.push((sp.end as usize).min(raw.len()));
    }
    for mk in vv.marks {
        cuts.push((mk.offset as usize).min(raw.len()));
    }
    cuts.sort_unstable();
    cuts.dedup();

    for pair in cuts.windows(2) {
        let (s, e) = (pair[0], pair[1]);
        if s >= e || !raw.is_char_boundary(s) || !raw.is_char_boundary(e) {
            continue;
        }
        let (mut is_wj, mut is_bold, mut is_italic, mut small_caps) = (false, false, false, false);
        for sp in vv.spans {
            if (sp.start as usize) <= s && (sp.end as usize) >= e {
                match sp.style {
                    Style::WordsOfJesus => is_wj = true,
                    Style::Bold => is_bold = true,
                    Style::Italic | Style::Added | Style::Selah => is_italic = true,
                    Style::DivineName | Style::SmallCaps => small_caps = true,
                }
            }
        }
        let _ = MarkKind::Paragraph;
        push_run(&raw[s..e], is_wj, is_bold, is_italic, small_caps);
    }

    if text_buf.is_empty() {
        StyledText::new("")
    } else {
        StyledText::new(text_buf).with_runs(runs)
    }
}

/// Computes an adaptive reading font size so short verses feel commanding and long verses
/// (like Esther 8:9) never clip or overflow on stage or in the scaled preview monitor.
fn stage_font_size(verse: &ResolvedVerse, is_preview: bool) -> f32 {
    let char_count = verse
        .translation
        .verse_view(verse.global_index)
        .map_or(80, |v| v.text.chars().count());
    let base: f32 = if char_count < 85 {
        44.0
    } else if char_count < 160 {
        38.0
    } else if char_count < 260 {
        32.0
    } else {
        26.0
    };
    if is_preview { (base * 0.46_f32).max(13.0) } else { base }
}

/// Renders the core centered vertical verse focus wheel stage surface.
///
/// Reused identically across:
/// - Single-screen Presentation Mode (main window, `is_preview = false`, `show_hud = true`)
/// - Dual-screen OS Projector Window (`is_preview = false`, `show_hud = false`)
/// - Operator Desk live scaled monitor (`is_preview = true`, `show_hud = false`)
#[allow(clippy::too_many_arguments)]
pub fn render_stage_surface(
    model: &PresenterModel,
    is_preview: bool,
    show_hud: bool,
    palette: &'static Palette,
    on_event: impl Fn(PresenterEvent, &mut App) + 'static,
) -> gpui::AnyElement {
    let colors = StagePalette::resolve(model.presenter.stage_theme, model.app_theme);
    let cb = Rc::new(on_event);
    let cb_scroll = cb.clone();
    let cb_prev = cb.clone();
    let cb_next = cb.clone();
    let show_wheel = model.presenter.show_next_preview;
    let blackout = model.presenter.blackout;
    let anim_t = model.anim_t.clamp(0.0, 1.0);
    let roll_shift = (1.0 - anim_t) * model.presenter.roll_dir() * if is_preview { 18.0 } else { 42.0 };
    let pad_x = if is_preview { 22.0 } else { 72.0 };
    let pad_y = if is_preview { 16.0 } else { 40.0 };
    let fade_h = if is_preview { 34.0 } else { 112.0 };

    let mut root = div()
        .id(if is_preview { "presenter-stage-preview" } else { "presenter-stage-live" })
        .relative()
        .size_full()
        .overflow_hidden()
        .bg(colors.bg)
        .flex()
        .flex_col()
        .items_center()
        .justify_between()
        .px(px(pad_x))
        .py(px(pad_y));

    if !is_preview {
        root = root.on_scroll(move |ev, _, cx| {
            let dy = match ev.delta {
                ScrollDelta::Pixels(p) => f32::from(p.y),
                ScrollDelta::Lines(l) => l.y * 28.0,
            };
            if dy.abs() > 0.01 {
                cb_scroll(PresenterEvent::ScrollWheel(dy), cx);
            }
        });
    }

    if blackout {
        return root
            .justify_center()
            .when(is_preview, |this| {
                this.child(
                    div()
                        .px(px(space::S3))
                        .py(px(space::S1 + 2.0))
                        .rounded(px(radius::PILL))
                        .bg(hsla(0.0, 0.0, 1.0, 0.12))
                        .font_family(theme::UI_FONT)
                        .text_size(px(text::CAPTION.size))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors.ink_muted)
                        .child("STAGE BLACKED OUT · Press B to resume"),
                )
            })
            .when(show_hud, |this| {
                this.child(render_single_screen_hud(model, colors, palette, cb.clone()))
            })
            .into_any_element();
    }

    let content = match &model.stage_snapshot {
        Some(StageContent::Ready { prev, current, next }) => {
            let active_size = stage_font_size(current, is_preview);
            let ctx_size = (active_size * 0.62).max(if is_preview { 11.0 } else { 18.0 });
            let active_lh = active_size * 1.44;
            let ctx_lh = ctx_size * 1.48;
            let header_size = if is_preview { 11.0 } else { 16.0 };

            let header = div()
                .flex()
                .flex_row()
                .items_center()
                .justify_center()
                .gap(px(space::S2))
                .child(
                    div()
                        .font_family(theme::UI_FONT)
                        .text_size(px(header_size))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors.accent)
                        .child(current.reference_label.clone()),
                )
                .child(
                    div()
                        .font_family(theme::UI_FONT)
                        .text_size(px(header_size * 0.85))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.ink_muted)
                        .child(current.translation_abbrev.clone()),
                );

            let prev_el = show_wheel.then(|| {
                prev.as_ref().map(|pv| {
                    let cb_p = cb_prev.clone();
                    let styled = build_stage_styled_text(pv, colors, model.red_letters, 0.34);
                    div()
                        .id(if is_preview { "stage-prev-preview" } else { "stage-prev-verse" })
                        .w_full()
                        .max_w(px(if is_preview { 460.0 } else { 920.0 }))
                        .cursor_pointer()
                        .on_click(move |_, _, cx| cb_p(PresenterEvent::StepPrev, cx))
                        .font_family(theme::READING_FONT)
                        .text_size(px(ctx_size))
                        .line_height(px(ctx_lh))
                        .text_color(colors.ink.opacity(0.34))
                        .child(styled)
                })
            });

            let active_styled = build_stage_styled_text(current, colors, model.red_letters, 0.98);
            let active_el = div()
                .w_full()
                .max_w(px(if is_preview { 480.0 } else { 980.0 }))
                .py(px(if is_preview { 6.0 } else { 14.0 }))
                .font_family(theme::READING_FONT)
                .text_size(px(active_size))
                .line_height(px(active_lh))
                .text_color(colors.ink)
                .child(active_styled);

            let next_el = show_wheel.then(|| {
                next.as_ref().map(|nv| {
                    let cb_n = cb_next.clone();
                    let styled = build_stage_styled_text(nv, colors, model.red_letters, 0.34);
                    div()
                        .id(if is_preview { "stage-next-preview" } else { "stage-next-verse" })
                        .w_full()
                        .max_w(px(if is_preview { 460.0 } else { 920.0 }))
                        .cursor_pointer()
                        .on_click(move |_, _, cx| cb_n(PresenterEvent::StepNext, cx))
                        .font_family(theme::READING_FONT)
                        .text_size(px(ctx_size))
                        .line_height(px(ctx_lh))
                        .text_color(colors.ink.opacity(0.34))
                        .child(styled)
                })
            });

            // Centered vertical focus wheel with smooth spring roll offset.
            let wheel = div()
                .flex_1()
                .w_full()
                .min_h_0()
                .overflow_hidden()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(if is_preview { 10.0 } else { 26.0 }))
                .pt(px(roll_shift.max(0.0)))
                .pb(px((-roll_shift).max(0.0)))
                .when_some(prev_el.flatten(), |this, el| this.child(el))
                .child(active_el)
                .when_some(next_el.flatten(), |this, el| this.child(el));

            let footer = (!is_preview && !current.copyright.is_empty()).then(|| {
                div()
                    .font_family(theme::UI_FONT)
                    .text_size(px(text::CAPTION.size))
                    .text_color(colors.ink_muted.opacity(0.55))
                    .child(current.copyright.clone())
            });

            div()
                .flex_1()
                .w_full()
                .min_h_0()
                .flex()
                .flex_col()
                .items_center()
                .justify_between()
                .gap(px(space::S3))
                .child(header)
                .child(wheel)
                .when_some(footer, |this, f| this.child(f))
                .into_any_element()
        }
        Some(StageContent::Pending { reference_label, translation_abbrev }) => div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(space::S2))
            .child(
                div()
                    .font_family(theme::UI_FONT)
                    .text_size(px(if is_preview { 12.0 } else { 18.0 }))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.accent)
                    .child(format!("{reference_label} · {translation_abbrev}")),
            )
            .child(
                div()
                    .font_family(theme::UI_FONT)
                    .text_size(px(if is_preview { 11.0 } else { 15.0 }))
                    .text_color(colors.ink_muted)
                    .child("Loading chapter…"),
            )
            .into_any_element(),
        Some(StageContent::Error { reference_label, message }) => div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(space::S2))
            .child(
                div()
                    .font_family(theme::UI_FONT)
                    .text_size(px(if is_preview { 12.0 } else { 18.0 }))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.accent)
                    .child(reference_label.clone()),
            )
            .child(
                div()
                    .max_w(px(520.0))
                    .font_family(theme::UI_FONT)
                    .text_size(px(if is_preview { 11.0 } else { 14.0 }))
                    .text_color(colors.ink_muted)
                    .child(message.clone()),
            )
            .into_any_element(),
        None => div().flex_1().into_any_element(),
    };

    let show_entry_hint = show_hud
        && !is_preview
        && (model.elapsed_now() - model.presenter.single_screen_entered_at()) < 4.5;

    root.child(content)
        // GPU-native top and bottom cylindrical fade masks matching the stage theme background.
        .child(FadeMask::top(colors.bg, fade_h))
        .child(FadeMask::bottom(colors.bg, fade_h))
        .when(show_entry_hint, |this| {
            this.child(
                div()
                    .absolute()
                    .top(px(space::S4))
                    .right(px(space::S4))
                    .px(px(space::S3))
                    .py(px(space::S1 + 2.0))
                    .rounded(px(radius::PILL))
                    .bg(hsla(0.0, 0.0, 0.0, 0.55))
                    .border_1()
                    .border_color(hsla(0.0, 0.0, 1.0, 0.14))
                    .font_family(theme::UI_FONT)
                    .text_size(px(text::CAPTION.size))
                    .text_color(colors.ink)
                    .child("↑/↓ or scroll to step · B blackout · P projector · Esc exit"),
            )
        })
        .when(show_hud && model.presenter.has_voice_banner(), |this| {
            this.child(
                div()
                    .absolute()
                    .bottom(px(80.0))
                    .left_0()
                    .right_0()
                    .px(px(space::S6))
                    .flex()
                    .justify_center()
                    .child(render_voice_banner(
                        &model.presenter.voice_banner,
                        model.app_theme,
                        palette,
                        cb.clone(),
                    )),
            )
        })
        .when(show_hud, |this| {
            this.child(render_single_screen_hud(model, colors, palette, cb.clone()))
        })
        .into_any_element()
}

/// Floating auto-hiding HUD control pill on the single-screen Presentation Stage.
fn render_single_screen_hud(
    model: &PresenterModel,
    _colors: StagePalette,
    palette: &'static Palette,
    cb: PresenterCallback,
) -> impl IntoElement {
    let theme = model.app_theme;
    let cb_prev = cb.clone();
    let cb_next = cb.clone();
    let cb_black = cb.clone();
    let cb_theme = cb.clone();
    let cb_wheel = cb.clone();
    let cb_proj = cb.clone();
    let cb_mic = cb.clone();
    let cb_rec = cb.clone();
    let cb_exit = cb.clone();

    div()
        .absolute()
        .bottom(px(space::S4))
        .left_0()
        .right_0()
        .px(px(space::S4))
        .flex()
        .justify_center()
        .child(
            div()
                .px(px(space::S3))
                .py(px(space::S2))
                .rounded(px(radius::PILL))
                .bg(palette.surface.opacity(0.92))
                .border_1()
                .border_color(palette.border)
                .shadow(palette.shadows.popover.to_vec())
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_center()
                .gap(px(space::S1 + 2.0))
                .child(
                    Button::new("hud-prev", "‹ Prev", theme)
                        .kind(ButtonKind::Secondary)
                        .size(ButtonSize::Compact)
                        .on_click(move |_, _, cx| cb_prev(PresenterEvent::StepPrev, cx)),
                )
                .child(
                    Button::new("hud-next", "Next ›", theme)
                        .kind(ButtonKind::Secondary)
                        .size(ButtonSize::Compact)
                        .on_click(move |_, _, cx| cb_next(PresenterEvent::StepNext, cx)),
                )
                .child(
                    Button::new(
                        "hud-blackout",
                        if model.presenter.blackout { "Resume (B)" } else { "Blackout (B)" },
                        theme,
                    )
                    .kind(if model.presenter.blackout { ButtonKind::Danger } else { ButtonKind::Ghost })
                    .size(ButtonSize::Compact)
                    .on_click(move |_, _, cx| cb_black(PresenterEvent::ToggleBlackout, cx)),
                )
                .child(
                    Button::new("hud-theme", model.presenter.stage_theme.label(), theme)
                        .kind(ButtonKind::Ghost)
                        .size(ButtonSize::Compact)
                        .on_click(move |_, _, cx| cb_theme(PresenterEvent::CycleStageTheme, cx)),
                )
                .child(
                    Button::new(
                        "hud-wheel",
                        if model.presenter.show_next_preview { "Wheel On" } else { "Single Verse" },
                        theme,
                    )
                    .kind(ButtonKind::Ghost)
                    .selected(model.presenter.show_next_preview)
                    .size(ButtonSize::Compact)
                    .on_click(move |_, _, cx| cb_wheel(PresenterEvent::ToggleWheelContext, cx)),
                )
                .child(
                    Button::new("hud-projector", "Dual Screen", theme)
                        .kind(ButtonKind::Secondary)
                        .size(ButtonSize::Compact)
                        .on_click(move |_, _, cx| cb_proj(PresenterEvent::ToggleProjectorWindow, cx)),
                )
                .child(
                    Button::new(
                        "hud-mic",
                        if model.stt_listening { "Listening…" } else { "Voice Mic" },
                        theme,
                    )
                    .kind(if model.stt_listening { ButtonKind::Primary } else { ButtonKind::Ghost })
                    .size(ButtonSize::Compact)
                    .on_click(move |_, _, cx| cb_mic(PresenterEvent::ToggleListening, cx)),
                )
                .child(
                    Button::new(
                        "hud-rec",
                        if model.stt_recording {
                            format!("● {}", sermon::format_hms(model.recording_elapsed_secs))
                        } else {
                            "Record".into()
                        },
                        theme,
                    )
                    .kind(if model.stt_recording { ButtonKind::Danger } else { ButtonKind::Ghost })
                    .size(ButtonSize::Compact)
                    .on_click(move |_, _, cx| cb_rec(PresenterEvent::ToggleRecording, cx)),
                )
                .child(
                    Button::new("hud-exit", "Exit", theme)
                        .kind(ButtonKind::Ghost)
                        .size(ButtonSize::Compact)
                        .on_click(move |_, _, cx| cb_exit(PresenterEvent::RequestExit, cx)),
                ),
        )
}

/// Shared voice action banner (`PendingJump`, `QuickPicks [1][2][3]`, `AutoRecovery [Z]`)
/// rendered in both the Single-Screen Stage HUD and the Operator Desk.
pub fn render_voice_banner(
    banner: &VoiceBanner,
    theme: Theme,
    palette: &'static Palette,
    cb: PresenterCallback,
) -> impl IntoElement {
    match banner {
        VoiceBanner::None => div().into_any_element(),
        VoiceBanner::PendingJump(pj) => {
            let cb_ok = cb.clone();
            let cb_dismiss = cb.clone();
            div()
                .max_w(px(640.0))
                .p(px(space::S3))
                .rounded(px(radius::MD))
                .bg(palette.surface)
                .border_1()
                .border_color(palette.accent)
                .shadow(palette.shadows.popover.to_vec())
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(space::S3))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(space::S2))
                                .child(Badge::accent(pj.reason, palette))
                                .child(
                                    div()
                                        .font_family(theme::UI_FONT)
                                        .text_size(px(text::UI_STRONG.size))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.ink)
                                        .child(format!("Jump to {}?", pj.label)),
                                ),
                        )
                        .child(
                            div()
                                .font_family(theme::UI_FONT)
                                .text_size(px(text::SMALL.size))
                                .text_color(palette.ink_2)
                                .child(format!("Heard: \"{}\"", pj.heard)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(space::S1 + 2.0))
                        .child(Keycap::new("↵", palette))
                        .child(
                            Button::new("vb-confirm-jump", "Project", theme)
                                .kind(ButtonKind::Primary)
                                .size(ButtonSize::Compact)
                                .on_click(move |_, _, cx| cb_ok(PresenterEvent::ConfirmPendingJump, cx)),
                        )
                        .child(
                            Button::new("vb-dismiss-jump", "Dismiss", theme)
                                .kind(ButtonKind::Ghost)
                                .size(ButtonSize::Compact)
                                .on_click(move |_, _, cx| cb_dismiss(PresenterEvent::DismissBanner, cx)),
                        ),
                )
                .into_any_element()
        }
        VoiceBanner::QuickPicks { picks, .. } => {
            let cb_dismiss = cb.clone();
            div()
                .max_w(px(720.0))
                .p(px(space::S3))
                .rounded(px(radius::MD))
                .bg(palette.surface)
                .border_1()
                .border_color(palette.accent)
                .shadow(palette.shadows.popover.to_vec())
                .flex()
                .flex_col()
                .gap(px(space::S2))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .font_family(theme::UI_FONT)
                                .text_size(px(text::SMALL.size))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.accent)
                                .child("Paraphrase matches · press 1, 2, or 3 to project"),
                        )
                        .child(
                            Button::new("vb-qp-dismiss", "Esc", theme)
                                .kind(ButtonKind::Ghost)
                                .size(ButtonSize::Compact)
                                .on_click(move |_, _, cx| cb_dismiss(PresenterEvent::DismissBanner, cx)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(space::S2))
                        .children(picks.iter().take(3).enumerate().map(|(i, pick)| {
                            let cb_p = cb.clone();
                            Button::new(
                                SharedString::from(format!("vb-qp-{i}")),
                                format!("[{}] {}", i + 1, pick.label),
                                theme,
                            )
                            .kind(if i == 0 { ButtonKind::Primary } else { ButtonKind::Secondary })
                            .size(ButtonSize::Compact)
                            .on_click(move |_, _, cx| cb_p(PresenterEvent::PickSuggestion(i), cx))
                        })),
                )
                .into_any_element()
        }
        VoiceBanner::AutoRecovery(rec) => {
            let cb_undo = cb.clone();
            div()
                .max_w(px(720.0))
                .p(px(space::S3))
                .rounded(px(radius::MD))
                .bg(palette.surface)
                .border_1()
                .border_color(palette.accent)
                .shadow(palette.shadows.popover.to_vec())
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(space::S2))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(space::S2))
                        .child(Badge::accent("Auto-projected", palette))
                        .child(
                            div()
                                .font_family(theme::UI_FONT)
                                .text_size(px(text::UI_STRONG.size))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.ink)
                                .child(rec.projected_label.clone()),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(space::S1 + 2.0))
                        .child(
                            Button::new("vb-rec-undo", "[Z] Undo", theme)
                                .kind(ButtonKind::Danger)
                                .size(ButtonSize::Compact)
                                .on_click(move |_, _, cx| cb_undo(PresenterEvent::UndoAutoRecovery, cx)),
                        )
                        .children(rec.alternates.iter().take(2).enumerate().map(|(i, alt)| {
                            let cb_a = cb.clone();
                            Button::new(
                                SharedString::from(format!("vb-rec-alt-{i}")),
                                format!("[{}] {}", i + 2, alt.label),
                                theme,
                            )
                            .kind(ButtonKind::Secondary)
                            .size(ButtonSize::Compact)
                            .on_click(move |_, _, cx| cb_a(PresenterEvent::PickRecoveryAlt(i), cx))
                        })),
                )
                .into_any_element()
        }
    }
}
