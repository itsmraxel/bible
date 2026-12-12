//! Stage layout, typography, cached galley rendering, and verse resolution for Presentation Mode.

use std::sync::Arc;

use bible_core::library::{Chapter, Library};
use bible_core::model::{MarkKind, Style, Translation, VerseView};
use bible_core::{ChapterIdx, VerseRef};
use eframe::egui::epaint::{Mesh, Vertex};
use eframe::egui::text::{LayoutJob, TextFormat, TextWrapping};
use eframe::egui::{self, Align, Align2, Color32, FontId, Pos2, Rect, Ui, pos2};
use serde::{Deserialize, Serialize};

use crate::theme::{self, Palette, SERIF, SERIF_ITALIC, SERIF_SEMIBOLD, Theme};

/// Stage colour preset for projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum StageTheme {
    /// High-contrast pure black stage with warm white text (ideal for projectors & LED walls).
    #[default]
    PureBlack,
    /// Match the app's current Light / Sepia / Dark theme.
    FollowApp,
    Light,
    Sepia,
    Dark,
}

impl StageTheme {
    pub const ALL: [StageTheme; 5] = [
        StageTheme::PureBlack,
        StageTheme::Dark,
        StageTheme::Sepia,
        StageTheme::Light,
        StageTheme::FollowApp,
    ];

    pub fn label(self) -> &'static str {
        match self {
            StageTheme::PureBlack => "Stage Black",
            StageTheme::FollowApp => "Match App",
            StageTheme::Light => "Light",
            StageTheme::Sepia => "Sepia",
            StageTheme::Dark => "Dark",
        }
    }

    pub fn next(self) -> Self {
        match self {
            StageTheme::PureBlack => StageTheme::Dark,
            StageTheme::Dark => StageTheme::Sepia,
            StageTheme::Sepia => StageTheme::Light,
            StageTheme::Light => StageTheme::FollowApp,
            StageTheme::FollowApp => StageTheme::PureBlack,
        }
    }

    pub(super) fn colors(self, app_theme: Theme) -> StageColors {
        match self {
            StageTheme::PureBlack => StageColors {
                bg: Color32::from_rgb(0x09, 0x0A, 0x0D),
                ink: Color32::from_rgb(0xF5, 0xF3, 0xEE),
                ink_muted: Color32::from_rgb(0xA6, 0xA2, 0x99),
                accent: Color32::from_rgb(0xE2, 0xB8, 0x72),
                red_letter: Color32::from_rgb(0xE5, 0x6B, 0x63),
            },
            StageTheme::FollowApp => StageColors::from_palette(app_theme.palette()),
            StageTheme::Light => StageColors::from_palette(Theme::Light.palette()),
            StageTheme::Sepia => StageColors::from_palette(Theme::Sepia.palette()),
            StageTheme::Dark => StageColors::from_palette(Theme::Dark.palette()),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct StageColors {
    pub(super) bg: Color32,
    pub(super) ink: Color32,
    pub(super) ink_muted: Color32,
    pub(super) accent: Color32,
    pub(super) red_letter: Color32,
}

impl StageColors {
    fn from_palette(p: &Palette) -> Self {
        Self { bg: p.paper, ink: p.ink, ink_muted: p.ink_3, accent: p.accent, red_letter: p.rubric }
    }
}

/// Resolved verse snapshot ready for rendering on the stage.
#[derive(Clone)]
pub struct ResolvedVerse {
    pub vref: VerseRef,
    pub end_verse: u8,
    pub reference_label: String,
    pub translation_id: String,
    pub translation_abbrev: String,
    pub copyright: String,
    /// Backing translation + global verse index for styled span/mark rendering.
    pub translation: Arc<Translation>,
    pub global_index: u32,
}

/// What the stage currently holds (ready, loading from online API, or error).
#[allow(clippy::large_enum_variant)]
pub enum StageContent {
    Ready { prev: Option<ResolvedVerse>, current: ResolvedVerse, next: Option<ResolvedVerse> },
    Pending { reference_label: String, translation_abbrev: String },
    Error { reference_label: String, translation_abbrev: String, message: String },
}

#[derive(Clone, PartialEq, Eq)]
struct StageLayoutKey {
    vref: VerseRef,
    prev_vref: Option<VerseRef>,
    next_vref: Option<VerseRef>,
    translation_id: String,
    translation_abbrev: String,
    w_bucket: i32,
    h_bucket: i32,
    ppp_bucket: i32,
    stage_theme: StageTheme,
    app_theme: Theme,
    colors: StageColors,
    show_wheel_context: bool,
    red_letters: bool,
    alpha_bucket: u8,
    is_monitor_preview: bool,
}

#[derive(Clone)]
pub(super) struct CachedStageLayout {
    key: StageLayoutKey,
    header_galley: Arc<egui::Galley>,
    active_galley: Arc<egui::Galley>,
    prev_galley: Option<Arc<egui::Galley>>,
    next_galley: Option<Arc<egui::Galley>>,
}

/// Two-slot galley cache (main/projector stage + operator monitor preview) that avoids running the
/// 9-step binary-search font fitter and prev/next/header text shaping on idle frames.
#[derive(Default)]
pub(super) struct StageGalleyCache {
    pub(super) main: Option<CachedStageLayout>,
    pub(super) preview: Option<CachedStageLayout>,
}

impl StageGalleyCache {
    pub(super) fn clear(&mut self) {
        self.main = None;
        self.preview = None;
    }
}

/// Paints the projection stage into `rect` as a centered vertical focus wheel
/// (inspired by the iOS Clock picker):
/// - Minimal centered reference & translation header at top
/// - Dead-center active verse in crisp focus, flanked by softly faded previous (above) and
///   next (below) verses — no divider lines or "NEXT" labels
/// - Soft top & bottom cylindrical edge fade masks
/// - Subtle copyright attribution footer
#[allow(clippy::too_many_arguments)]
pub(super) fn paint_stage(
    ui: &mut Ui,
    rect: Rect,
    content: &StageContent,
    stage_theme: StageTheme,
    app_theme: Theme,
    colors: StageColors,
    red_letters: bool,
    show_wheel_context: bool,
    transition: f32,
    roll_dir: f32,
    blackout_t: f32,
    is_monitor_preview: bool,
    cache_slot: &mut Option<CachedStageLayout>,
) {
    let painter = ui.painter();
    painter.rect_filled(rect, 0.0, colors.bg);

    let w = rect.width();
    let h = rect.height();
    let cx = rect.center().x;
    let scale = (h / 720.0).clamp(0.35, 2.2);
    let pad_x = (w * 0.08).clamp(20.0, 140.0);
    let content_w = (w - pad_x * 2.0).min(1160.0 * scale.max(1.0)).max(120.0);

    match content {
        StageContent::Pending { reference_label, translation_abbrev } => {
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                format!("Loading {reference_label} ({translation_abbrev})…"),
                FontId::new((24.0 * scale).clamp(12.0, 32.0), theme::family(SERIF)),
                colors.ink_muted,
            );
        }
        StageContent::Error { reference_label, translation_abbrev, message } => {
            let title = if translation_abbrev.is_empty() {
                reference_label.to_uppercase()
            } else {
                format!("{}  ·  {}", reference_label.to_uppercase(), translation_abbrev)
            };
            painter.text(
                pos2(cx, rect.center().y - 16.0 * scale),
                Align2::CENTER_CENTER,
                title,
                theme::ui_semibold((18.0 * scale).clamp(11.0, 26.0)),
                colors.accent,
            );
            painter.text(
                pos2(cx, rect.center().y + 16.0 * scale),
                Align2::CENTER_CENTER,
                message,
                theme::ui_medium((14.0 * scale).clamp(10.0, 20.0)),
                colors.ink_muted,
            );
        }
        StageContent::Ready { prev, current, next } => {
            let alpha = (0.50 + 0.50 * transition).clamp(0.0, 1.0);
            let alpha_bucket = (alpha * 255.0).round() as u8;
            let key = StageLayoutKey {
                vref: current.vref,
                prev_vref: prev.as_ref().map(|v| v.vref),
                next_vref: next.as_ref().map(|v| v.vref),
                translation_id: current.translation_id.clone(),
                translation_abbrev: current.translation_abbrev.clone(),
                w_bucket: (w * 2.0).round() as i32,
                h_bucket: (h * 2.0).round() as i32,
                ppp_bucket: (ui.ctx().pixels_per_point() * 100.0).round() as i32,
                stage_theme,
                app_theme,
                colors,
                show_wheel_context,
                red_letters,
                alpha_bucket,
                is_monitor_preview,
            };

            let header_y = rect.top() + h * 0.058;
            let wheel_top = rect.top() + h * 0.105;
            let wheel_bottom = rect.bottom()
                - h * if !current.copyright.is_empty() && !is_monitor_preview { 0.088 } else { 0.060 };
            let wheel_h = (wheel_bottom - wheel_top).max(80.0);
            let center_y = (wheel_top + wheel_bottom) * 0.50;
            let wheel_rect =
                Rect::from_min_max(pos2(rect.left(), wheel_top), pos2(rect.right(), wheel_bottom));
            let wheel_painter = painter.with_clip_rect(wheel_rect);

            let gap_y = (32.0 * scale).clamp(14.0, 52.0);
            let roll_px = (1.0 - transition) * (gap_y + 44.0 * scale) * roll_dir;

            let hit = cache_slot.as_ref().is_some_and(|c| c.key == key);
            if !hit {
                let ref_upper =
                    format!("{}  ·  {}", current.reference_label.to_uppercase(), current.translation_abbrev);
                let header_font = theme::ui_semibold((14.5 * scale).clamp(8.5, 24.0));
                let mut header_job = LayoutJob::single_section(
                    ref_upper,
                    TextFormat {
                        font_id: header_font,
                        color: colors.accent.gamma_multiply(alpha),
                        extra_letter_spacing: (1.8 * scale).clamp(0.6, 3.0),
                        ..Default::default()
                    },
                );
                header_job.halign = Align::Center;
                header_job.wrap.max_width = content_w;
                let header_galley = painter.layout_job(header_job);

                if let Some(view) = current.translation.verse_view(current.global_index) {
                    let active_max_h = wheel_h * if show_wheel_context { 0.44 } else { 0.76 };
                    let min_pt = (16.0 * scale).clamp(9.0, 26.0);
                    let max_pt = if show_wheel_context {
                        (56.0 * scale).clamp(18.0, 82.0)
                    } else {
                        (64.0 * scale).clamp(20.0, 92.0)
                    };
                    let (active_pt, active_galley) = fit_verse_galley(
                        &wheel_painter,
                        &view,
                        content_w,
                        active_max_h,
                        min_pt,
                        max_pt,
                        colors,
                        red_letters,
                        alpha,
                        None,
                    );

                    let prev_galley = if show_wheel_context
                        && let Some(prev_v) = prev
                        && let Some(prev_view) = prev_v.translation.verse_view(prev_v.global_index)
                    {
                        let prev_pt = (active_pt * 0.64).clamp(10.5 * scale, 32.0 * scale);
                        let prev_ink = blend_color(colors.bg, colors.ink, 0.34);
                        let prev_colors = StageColors { ink: prev_ink, red_letter: prev_ink, ..colors };
                        let prev_job = build_verse_job(
                            &prev_view,
                            prev_pt,
                            content_w * 0.84,
                            prev_colors,
                            false,
                            1.0,
                            None,
                        );
                        Some(wheel_painter.layout_job(prev_job))
                    } else {
                        None
                    };

                    let next_galley = if show_wheel_context
                        && let Some(next_v) = next
                        && let Some(next_view) = next_v.translation.verse_view(next_v.global_index)
                    {
                        let next_pt = (active_pt * 0.68).clamp(10.5 * scale, 34.0 * scale);
                        let next_ink = blend_color(colors.bg, colors.ink, 0.46);
                        let next_colors = StageColors { ink: next_ink, red_letter: next_ink, ..colors };
                        let next_job = build_verse_job(
                            &next_view,
                            next_pt,
                            content_w * 0.86,
                            next_colors,
                            false,
                            1.0,
                            None,
                        );
                        Some(wheel_painter.layout_job(next_job))
                    } else {
                        None
                    };

                    *cache_slot = Some(CachedStageLayout {
                        key,
                        header_galley,
                        active_galley,
                        prev_galley,
                        next_galley,
                    });
                } else {
                    *cache_slot = None;
                    painter.galley(
                        pos2(cx, header_y - header_galley.size().y * 0.5),
                        header_galley,
                        colors.accent,
                    );
                }
            }

            if let Some(cached) = cache_slot.as_ref() {
                // 1. Minimal centered reference + translation badge at top.
                painter.galley(
                    pos2(cx, header_y - cached.header_galley.size().y * 0.5),
                    cached.header_galley.clone(),
                    colors.accent,
                );

                // 2. Centered iOS-Clock-Wheel Focus Viewport.
                let active_h = cached.active_galley.size().y;
                let active_top = center_y - active_h * 0.5 + roll_px;
                let active_bottom = active_top + active_h;

                // Note: egui lays out `Align::Center` galleys centered around x = 0.0,
                // so painting at `cx` places every line mathematically dead-center!
                wheel_painter.galley(pos2(cx, active_top), cached.active_galley.clone(), colors.ink);

                if show_wheel_context {
                    if let Some(prev_galley) = &cached.prev_galley {
                        let prev_ink = blend_color(colors.bg, colors.ink, 0.34);
                        let prev_top = active_top - gap_y - prev_galley.size().y;
                        wheel_painter.galley(pos2(cx, prev_top), prev_galley.clone(), prev_ink);
                    }
                    if let Some(next_galley) = &cached.next_galley {
                        let next_ink = blend_color(colors.bg, colors.ink, 0.46);
                        let next_top = active_bottom + gap_y;
                        wheel_painter.galley(pos2(cx, next_top), next_galley.clone(), next_ink);
                    }

                    // Cylindrical top & bottom edge fades (dissolving outer wheel edges into stage bg
                    // without touching the centered active verse).
                    let top_fade = Rect::from_min_max(
                        pos2(rect.left(), wheel_top - 1.0),
                        pos2(rect.right(), wheel_top + wheel_h * 0.19),
                    );
                    paint_vertical_fade(&wheel_painter, top_fade, colors.bg, true);

                    let bottom_fade = Rect::from_min_max(
                        pos2(rect.left(), wheel_bottom - wheel_h * 0.21),
                        pos2(rect.right(), wheel_bottom + 1.0),
                    );
                    paint_vertical_fade(&wheel_painter, bottom_fade, colors.bg, false);
                }
            }

            // 3. Required copyright attribution footer (subtle, outside the wheel viewport).
            if !current.copyright.is_empty() && !is_monitor_preview {
                let notice = if current.copyright.len() > 140 {
                    let mut cut = 140;
                    while cut > 0 && !current.copyright.is_char_boundary(cut) {
                        cut -= 1;
                    }
                    format!("{}…", &current.copyright[..cut])
                } else {
                    current.copyright.clone()
                };
                painter.text(
                    pos2(cx, rect.bottom() - (16.0 * scale).clamp(8.0, 24.0)),
                    Align2::CENTER_CENTER,
                    notice,
                    theme::ui_medium((11.0 * scale).clamp(8.0, 14.0)),
                    blend_color(colors.bg, colors.ink_muted, 0.48),
                );
            }
        }
    }

    // Smooth blackout curtain.
    if blackout_t > 0.005 {
        let curtain = Color32::from_rgba_unmultiplied(
            colors.bg.r(),
            colors.bg.g(),
            colors.bg.b(),
            (blackout_t * 255.0).round() as u8,
        );
        painter.rect_filled(rect, 0.0, curtain);
    }
}

/// Paints a smooth vertical linear gradient across `rect`:
/// - `top_opaque == true`: opaque `color` at top edge fading to transparent at bottom edge.
/// - `top_opaque == false`: transparent at top edge fading to opaque `color` at bottom edge.
fn paint_vertical_fade(painter: &egui::Painter, rect: Rect, color: Color32, top_opaque: bool) {
    if rect.height() <= 0.0 || rect.width() <= 0.0 {
        return;
    }
    let transparent = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 0);
    let (top_c, bot_c) = if top_opaque { (color, transparent) } else { (transparent, color) };
    let mut mesh = Mesh::default();
    let uv = Pos2::ZERO;
    mesh.vertices.push(Vertex { pos: rect.left_top(), uv, color: top_c });
    mesh.vertices.push(Vertex { pos: rect.right_top(), uv, color: top_c });
    mesh.vertices.push(Vertex { pos: rect.right_bottom(), uv, color: bot_c });
    mesh.vertices.push(Vertex { pos: rect.left_bottom(), uv, color: bot_c });
    mesh.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
    painter.add(egui::Shape::mesh(mesh));
}

pub(super) fn blend_color(bg: Color32, fg: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
    Color32::from_rgb(mix(bg.r(), fg.r()), mix(bg.g(), fg.g()), mix(bg.b(), fg.b()))
}

/// Builds a styled `LayoutJob` for a single `VerseView`, preserving red letters, divine name
/// small-caps, italics/Selah, and poetry line breaks.
fn build_verse_job(
    view: &VerseView<'_>,
    font_size: f32,
    max_width: f32,
    colors: StageColors,
    red_letters: bool,
    alpha: f32,
    max_rows: Option<usize>,
) -> LayoutJob {
    let mut job = LayoutJob {
        halign: Align::Center,
        wrap: TextWrapping {
            max_width: max_width.max(80.0),
            max_rows: max_rows.unwrap_or(usize::MAX),
            break_anywhere: false,
            ..Default::default()
        },
        ..Default::default()
    };

    let line_height = (font_size * 1.38).round();
    let base_ink = colors.ink.gamma_multiply(alpha);
    let red_ink = colors.red_letter.gamma_multiply(alpha);

    // Collect line-break byte offsets (poetry / stanza breaks inside the verse).
    let mut breaks: Vec<usize> = view
        .marks
        .iter()
        .filter(|m| {
            m.offset > 0
                && matches!(
                    m.kind,
                    MarkKind::Poetry | MarkKind::PoetryRight | MarkKind::Centered | MarkKind::Blank
                )
        })
        .map(|m| (m.offset as usize).min(view.text.len()))
        .collect();
    breaks.sort_unstable();
    breaks.dedup();

    // Collect all style boundary offsets so every slice has uniform styling.
    let mut cuts = vec![0usize, view.text.len()];
    cuts.extend(breaks.iter().copied());
    for sp in view.spans {
        cuts.push((sp.start as usize).min(view.text.len()));
        cuts.push((sp.end as usize).min(view.text.len()));
    }
    cuts.sort_unstable();
    cuts.dedup();

    for win in cuts.windows(2) {
        let (a, b) = (win[0], win[1]);
        if breaks.binary_search(&a).is_ok() && !job.text.is_empty() && !job.text.ends_with('\n') {
            job.append(
                "\n",
                0.0,
                TextFormat {
                    font_id: FontId::new(font_size, theme::family(SERIF)),
                    color: base_ink,
                    line_height: Some(line_height),
                    ..Default::default()
                },
            );
        }
        if a >= b || !view.text.is_char_boundary(a) || !view.text.is_char_boundary(b) {
            continue;
        }
        let slice = &view.text[a..b];
        let mut is_jesus = false;
        let mut is_italic = false;
        let mut is_bold = false;
        let mut is_small_caps = false;

        for sp in view.spans {
            if (sp.start as usize) <= a && (sp.end as usize) >= b {
                match sp.style {
                    Style::WordsOfJesus => is_jesus = true,
                    Style::Added | Style::Italic | Style::Selah => is_italic = true,
                    Style::Bold => is_bold = true,
                    Style::DivineName | Style::SmallCaps => is_small_caps = true,
                }
            }
        }

        let family = if is_italic {
            theme::family(SERIF_ITALIC)
        } else if is_bold {
            theme::family(SERIF_SEMIBOLD)
        } else {
            theme::family(SERIF)
        };
        let color = if is_jesus && red_letters { red_ink } else { base_ink };

        if is_small_caps {
            // Render lowercase letters as uppercase at 0.80× font size (matching reader/layout.rs).
            for ch in slice.chars() {
                if ch.is_lowercase() {
                    let upper: String = ch.to_uppercase().collect();
                    job.append(
                        &upper,
                        0.0,
                        TextFormat {
                            font_id: FontId::new((font_size * 0.80).round(), family.clone()),
                            color,
                            line_height: Some(line_height),
                            ..Default::default()
                        },
                    );
                } else {
                    let mut buf = [0u8; 4];
                    job.append(
                        ch.encode_utf8(&mut buf),
                        0.0,
                        TextFormat {
                            font_id: FontId::new(font_size, family.clone()),
                            color,
                            line_height: Some(line_height),
                            ..Default::default()
                        },
                    );
                }
            }
        } else {
            job.append(
                slice,
                0.0,
                TextFormat {
                    font_id: FontId::new(font_size, family),
                    color,
                    line_height: Some(line_height),
                    ..Default::default()
                },
            );
        }
    }
    job
}

/// Binary-searches the largest font size in `[min_pt, max_pt]` that fits `view` within
/// `(max_width, max_height)` without vertical overflow.
#[allow(clippy::too_many_arguments)]
fn fit_verse_galley(
    painter: &egui::Painter,
    view: &VerseView<'_>,
    max_width: f32,
    max_height: f32,
    min_pt: f32,
    max_pt: f32,
    colors: StageColors,
    red_letters: bool,
    alpha: f32,
    max_rows: Option<usize>,
) -> (f32, Arc<egui::Galley>) {
    let mut lo = min_pt;
    let mut hi = max_pt.max(min_pt);
    let mut best_pt = lo;
    let mut best_galley: Option<Arc<egui::Galley>> = None;

    for _ in 0..9 {
        let mid = (lo + hi) * 0.5;
        let job = build_verse_job(view, mid, max_width, colors, red_letters, alpha, max_rows);
        let g = painter.layout_job(job);
        if g.size().y <= max_height {
            best_pt = mid;
            best_galley = Some(g);
            lo = mid;
        } else {
            hi = mid;
        }
    }

    let galley = best_galley.unwrap_or_else(|| {
        let job = build_verse_job(view, min_pt, max_width, colors, red_letters, alpha, max_rows);
        painter.layout_job(job)
    });
    (best_pt, galley)
}

/// Formats a verse reference label, including end verse for bridged verses (e.g. `John 3:16–17`).
fn format_ref(t: &Translation, vref: VerseRef, end_verse: u8) -> String {
    let book = t.meta.ref_name(vref.book);
    if end_verse > vref.verse {
        format!("{book} {}:{}\u{2013}{}", vref.chapter, vref.verse, end_verse)
    } else {
        format!("{book} {}:{}", vref.chapter, vref.verse)
    }
}

pub(super) fn format_vref(vref: VerseRef) -> String {
    format!("{} {}:{}", vref.book.ref_name(), vref.chapter, vref.verse)
}

pub(super) fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut cut = max_bytes;
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}…", &s[..cut])
}

/// Collects `(global_index, start_verse, end_verse)` entries for a chapter using public `verses_in`.
fn chapter_entries(t: &Translation, c: ChapterIdx) -> Vec<(u32, u8, u8)> {
    t.verses_in(c).map(|v| (v.index, v.number, v.number_end.max(v.number))).collect()
}

pub(super) fn find_pos(entries: &[(u32, u8, u8)], verse_num: u8) -> Option<usize> {
    if entries.is_empty() {
        return None;
    }
    if let Some(pos) = entries.iter().position(|&(_, n, end)| verse_num >= n && verse_num <= end) {
        return Some(pos);
    }
    if let Some(pos) = entries.iter().position(|&(_, n, _)| n >= verse_num) {
        return Some(pos);
    }
    // Clamp out-of-range verse numbers to the last verse of the chapter rather than jumping to v.1.
    Some(entries.len() - 1)
}

pub(super) fn library_abbrev(library: &Library, translation_id: &str) -> String {
    library
        .get(translation_id)
        .map(|e| e.meta.abbrev.trim().to_string())
        .filter(|a| !a.is_empty())
        .unwrap_or_else(|| translation_id.to_uppercase())
}

pub(super) fn make_resolved(
    library: &Library,
    translation_id: &str,
    t: Arc<Translation>,
    idx: u32,
    vref: VerseRef,
    end_verse: u8,
) -> ResolvedVerse {
    let reference_label = format_ref(&t, vref, end_verse);
    let translation_abbrev = {
        let trimmed = t.meta.abbrev.trim();
        if !trimmed.is_empty() {
            trimmed.to_string()
        } else {
            library_abbrev(library, translation_id)
        }
    };
    let copyright = library.get(translation_id).map(|e| e.copyright()).unwrap_or_default();
    ResolvedVerse {
        vref,
        end_verse,
        reference_label,
        translation_id: translation_id.to_string(),
        translation_abbrev,
        copyright,
        translation: t,
        global_index: idx,
    }
}

/// Resolves the previous, active, and next verses (across chapter/book boundaries) with online prefetch.
pub fn resolve_stage(library: &Library, translation_id: &str, target: VerseRef) -> StageContent {
    let cur_ch = target.chapter_idx();
    let abbrev = library_abbrev(library, translation_id);
    let fallback_label = format!("{} {}:{}", target.book.ref_name(), target.chapter, target.verse);

    match library.chapter(translation_id, cur_ch) {
        Chapter::Pending => {
            StageContent::Pending { reference_label: fallback_label, translation_abbrev: abbrev }
        }
        Chapter::NoKey => StageContent::Error {
            reference_label: fallback_label,
            translation_abbrev: abbrev,
            message: "API key required — configure in Settings › Translations.".into(),
        },
        Chapter::Missing => StageContent::Error {
            reference_label: fallback_label,
            translation_abbrev: abbrev,
            message: "This chapter is not present in the selected translation.".into(),
        },
        Chapter::Failed(e) => StageContent::Error {
            reference_label: fallback_label,
            translation_abbrev: abbrev,
            message: e,
        },
        Chapter::Ready(t) => {
            let entries = chapter_entries(&t, cur_ch);
            let Some(pos) = find_pos(&entries, target.verse) else {
                return StageContent::Error {
                    reference_label: fallback_label,
                    translation_abbrev: abbrev,
                    message: "No verses found in this chapter.".into(),
                };
            };
            let (cur_idx, cur_num, cur_end) = entries[pos];
            let cur_vref = VerseRef::new(cur_ch.book(), cur_ch.chapter(), cur_num);
            let remaining_in_ch = entries.len().saturating_sub(pos + 1);

            // Proactively prefetch adjacent chapters when near start or end of the current chapter.
            if pos <= 2
                && let Some(prev_ch) = cur_ch.prev()
            {
                let _ = library.chapter(translation_id, prev_ch);
            }
            if remaining_in_ch <= 3
                && let Some(next_ch) = cur_ch.next()
            {
                let _ = library.chapter(translation_id, next_ch);
            }

            // Previous verse: either in this chapter or last verse of previous chapter.
            let prev = if pos > 0 {
                let (p_idx, p_num, p_end) = entries[pos - 1];
                let pvref = VerseRef::new(cur_ch.book(), cur_ch.chapter(), p_num);
                Some(make_resolved(library, translation_id, t.clone(), p_idx, pvref, p_end))
            } else if let Some(prev_ch) = cur_ch.prev() {
                if let Chapter::Ready(pt) = library.chapter(translation_id, prev_ch) {
                    pt.verses_in(prev_ch).last().map(|pv| {
                        let pvref = VerseRef::new(prev_ch.book(), prev_ch.chapter(), pv.number);
                        let pend = pv.number_end.max(pv.number);
                        make_resolved(library, translation_id, pt.clone(), pv.index, pvref, pend)
                    })
                } else {
                    None
                }
            } else {
                None
            };

            // Next verse: either in this chapter or first verse of next chapter.
            let next = if let Some(&(n_idx, n_num, n_end)) = entries.get(pos + 1) {
                let nvref = VerseRef::new(cur_ch.book(), cur_ch.chapter(), n_num);
                Some(make_resolved(library, translation_id, t.clone(), n_idx, nvref, n_end))
            } else if let Some(next_ch) = cur_ch.next() {
                if let Chapter::Ready(nt) = library.chapter(translation_id, next_ch) {
                    nt.verses_in(next_ch).next().map(|nv| {
                        let nvref = VerseRef::new(next_ch.book(), next_ch.chapter(), nv.number);
                        let nend = nv.number_end.max(nv.number);
                        make_resolved(library, translation_id, nt.clone(), nv.index, nvref, nend)
                    })
                } else {
                    None
                }
            } else {
                None
            };

            let current = make_resolved(library, translation_id, t, cur_idx, cur_vref, cur_end);
            StageContent::Ready { prev, current, next }
        }
    }
}

/// Computes the next `VerseRef` after `cur`, seamlessly crossing chapter and book boundaries.
pub fn next_verse_ref(library: &Library, translation_id: &str, cur: VerseRef) -> Option<VerseRef> {
    let cur_ch = cur.chapter_idx();
    if let Chapter::Ready(t) = library.chapter(translation_id, cur_ch) {
        let entries = chapter_entries(&t, cur_ch);
        if let Some(pos) = find_pos(&entries, cur.verse)
            && let Some(&(_, n_num, _)) = entries.get(pos + 1)
        {
            return Some(VerseRef::new(cur_ch.book(), cur_ch.chapter(), n_num));
        }
    }
    // Advance to first verse of next chapter (even if online chapter is still fetching).
    let next_ch = cur_ch.next()?;
    if let Chapter::Ready(nt) = library.chapter(translation_id, next_ch)
        && let Some(nv) = nt.verses_in(next_ch).next()
    {
        return Some(VerseRef::new(next_ch.book(), next_ch.chapter(), nv.number));
    }
    Some(VerseRef::new(next_ch.book(), next_ch.chapter(), 1))
}

/// Computes the previous `VerseRef` before `cur`, seamlessly crossing chapter and book boundaries.
pub fn prev_verse_ref(library: &Library, translation_id: &str, cur: VerseRef) -> Option<VerseRef> {
    let cur_ch = cur.chapter_idx();
    if let Chapter::Ready(t) = library.chapter(translation_id, cur_ch) {
        let entries = chapter_entries(&t, cur_ch);
        if let Some(pos) = find_pos(&entries, cur.verse)
            && pos > 0
        {
            let (_, p_num, _) = entries[pos - 1];
            return Some(VerseRef::new(cur_ch.book(), cur_ch.chapter(), p_num));
        }
    }
    // Step back to last verse of previous chapter. When an online previous chapter is still
    // loading (`Chapter::Pending`), stay at the boundary until its verse count is known so we
    // don't flash verse 1; for unavailable/error states, still step to verse 1 so the stage
    // surfaces the chapter error message.
    let prev_ch = cur_ch.prev()?;
    match library.chapter(translation_id, prev_ch) {
        Chapter::Ready(pt) => {
            let last_num = pt.verses_in(prev_ch).last().map(|pv| pv.number).unwrap_or(1);
            Some(VerseRef::new(prev_ch.book(), prev_ch.chapter(), last_num))
        }
        Chapter::Pending => None,
        Chapter::NoKey | Chapter::Missing | Chapter::Failed(_) => {
            Some(VerseRef::new(prev_ch.book(), prev_ch.chapter(), 1))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bible_core::books::BookId;
    use bible_core::model::{TranslationBuilder, TranslationMeta};
    use bible_core::online::{BookShare, CachePolicy, FetchedChapter, OnlineConfig, ProviderKind, Source};
    use std::sync::mpsc;
    use std::time::Duration;

    struct EmptyMetaOnline;
    impl Source for EmptyMetaOnline {
        fn policy(&self) -> CachePolicy {
            CachePolicy {
                max_verses: 500,
                book_share: BookShare::Any,
                max_age_secs: 3600,
                min_request_interval: Duration::ZERO,
            }
        }
        fn needs_key(&self) -> bool {
            false
        }
        fn fetch(&self, _key: &str, c: ChapterIdx) -> anyhow::Result<FetchedChapter> {
            let mut b = TranslationBuilder::new(TranslationMeta::default());
            b.begin_book(c.book());
            b.begin_chapter(c.chapter() as u32);
            b.begin_verse(1, 1);
            b.text("The book of the generation of Jesus Christ, the son of David, the son of Abraham.");
            Ok(FetchedChapter { chapter: b.finish(), copyright: Some("© Test".into()), fums_token: None })
        }
    }

    #[test]
    fn resolve_stage_populates_translation_abbrev_for_online_translations() {
        let dir = std::env::temp_dir().join(format!(
            "bible-rs-stage-online-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let (tx, rx) = mpsc::channel();
        let mut lib = Library::open(
            &dir,
            Arc::new(move || {
                let _ = tx.send(());
            }),
        );
        let id = lib.add_online_with_source(
            OnlineConfig {
                id: "nlt".into(),
                abbrev: "NLT".into(),
                name: "New Living Translation".into(),
                provider: ProviderKind::Nlt,
                copyright: String::new(),
            },
            Arc::new(EmptyMetaOnline),
        );

        let mat1_1 = VerseRef::new(BookId(39), 1, 1);
        let mut resolved = None;
        for _ in 0..50 {
            match resolve_stage(&lib, &id, mat1_1) {
                StageContent::Ready { current, .. } => {
                    resolved = Some(current);
                    break;
                }
                StageContent::Pending { translation_abbrev, .. } => {
                    assert_eq!(translation_abbrev, "NLT");
                    let _ = rx.recv_timeout(Duration::from_millis(100));
                }
                StageContent::Error { message, .. } => panic!("unexpected stage error: {message}"),
            }
        }
        let current = resolved.expect("online stage should become ready");
        assert_eq!(current.reference_label, "Matthew 1:1");
        assert_eq!(current.translation_abbrev, "NLT");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn make_resolved_falls_back_to_library_abbrev_and_uppercase_id_when_chapter_abbrev_empty() {
        let dir = std::env::temp_dir().join(format!(
            "bible-rs-stage-fallback-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let mut lib = Library::open(&dir, Arc::new(|| {}));
        lib.add_online_with_source(
            OnlineConfig {
                id: "custom-net".into(),
                abbrev: String::new(),
                name: "Custom Online".into(),
                provider: ProviderKind::Net,
                copyright: String::new(),
            },
            Arc::new(EmptyMetaOnline),
        );

        let mat1_1 = VerseRef::new(BookId(39), 1, 1);
        let mut b = TranslationBuilder::new(TranslationMeta::default());
        b.begin_book(mat1_1.book);
        b.begin_chapter(mat1_1.chapter as u32);
        b.begin_verse(1, 1);
        b.text("The book of the generation of Jesus Christ.");
        let empty_meta_chapter = Arc::new(b.finish());
        assert!(empty_meta_chapter.meta.abbrev.is_empty());

        let resolved_lib = make_resolved(&lib, "kjv", empty_meta_chapter.clone(), 0, mat1_1, 1);
        assert_eq!(resolved_lib.translation_abbrev, "KJV");

        let resolved_empty_entry = make_resolved(&lib, "custom-net", empty_meta_chapter.clone(), 0, mat1_1, 1);
        assert_eq!(resolved_empty_entry.translation_abbrev, "CUSTOM-NET");
        assert_eq!(library_abbrev(&lib, "custom-net"), "CUSTOM-NET");

        let resolved_unknown = make_resolved(&lib, "esv", empty_meta_chapter, 0, mat1_1, 1);
        assert_eq!(resolved_unknown.translation_abbrev, "ESV");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
