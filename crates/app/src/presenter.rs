//! Presentation / Projection Mode for live Scripture reading and church projection.
//!
//! Renders the active verse large and auto-fitted in the top ~65% of the stage, with a faded
//! next-verse preview (~38% opacity with a soft bottom fade mask) in the lower ~25% so the
//! speaker can read continuously into the next verse and advance seamlessly across verse, chapter,
//! and book boundaries.
//!
//! Supports both single-screen stage presentation (with auto-hiding controls) and dual-screen
//! projection via a dedicated secondary OS window (`ctx.show_viewport_immediate`), turning the
//! main window into an Operator Console with live stage preview and chapter verse cueing.

use std::sync::Arc;

use bible_core::library::{Chapter, Library};
use bible_core::model::{MarkKind, Style, Translation, VerseView};
use bible_core::{ChapterIdx, VerseRef};
use eframe::egui::epaint::{Mesh, Vertex};
use eframe::egui::text::{LayoutJob, TextFormat, TextWrapping};
use eframe::egui::{
    self, Align, Align2, Color32, FontId, Id, Key, Modifiers, Pos2, Rect, ScrollArea, Sense, Stroke, Ui,
    ViewportBuilder, ViewportCommand, ViewportId, pos2, vec2,
};
use serde::{Deserialize, Serialize};

use crate::actions::Action;
use crate::app::Settings;
use crate::icons;
use crate::motion::Spring;
use crate::theme::{self, Palette, SERIF, SERIF_ITALIC, SERIF_SEMIBOLD, Theme, text};
use crate::widgets::{self, Button, CapsuleButton, Kind};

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

    fn colors(self, app_theme: Theme) -> StageColors {
        match self {
            StageTheme::PureBlack => StageColors {
                bg: Color32::from_rgb(0x09, 0x0A, 0x0D),
                ink: Color32::from_rgb(0xF5, 0xF3, 0xEE),
                ink_muted: Color32::from_rgb(0xA6, 0xA2, 0x99),
                accent: Color32::from_rgb(0xE2, 0xB8, 0x72),
                red_letter: Color32::from_rgb(0xE5, 0x6B, 0x63),
                divider: Color32::from_rgba_unmultiplied(0xF5, 0xF3, 0xEE, 36),
            },
            StageTheme::FollowApp => StageColors::from_palette(app_theme.palette()),
            StageTheme::Light => StageColors::from_palette(Theme::Light.palette()),
            StageTheme::Sepia => StageColors::from_palette(Theme::Sepia.palette()),
            StageTheme::Dark => StageColors::from_palette(Theme::Dark.palette()),
        }
    }
}

#[derive(Clone, Copy)]
struct StageColors {
    bg: Color32,
    ink: Color32,
    ink_muted: Color32,
    accent: Color32,
    red_letter: Color32,
    divider: Color32,
}

impl StageColors {
    fn from_palette(p: &Palette) -> Self {
        Self {
            bg: p.paper,
            ink: p.ink,
            ink_muted: p.ink_3,
            accent: p.accent,
            red_letter: p.rubric,
            divider: p.separator,
        }
    }
}

/// Resolved verse snapshot ready for rendering on the stage.
#[derive(Clone)]
pub struct ResolvedVerse {
    pub vref: VerseRef,
    pub end_verse: u8,
    pub reference_label: String,
    pub translation_abbrev: String,
    pub copyright: String,
    /// Backing translation + global verse index for styled span/mark rendering.
    pub translation: Arc<Translation>,
    pub global_index: u32,
}

/// What the stage currently holds (ready, loading from online API, or error).
pub enum StageContent {
    Ready { current: ResolvedVerse, next: Option<ResolvedVerse>, prev_ref: Option<VerseRef> },
    Pending { reference_label: String, translation_abbrev: String },
    Error { reference_label: String, message: String },
}

pub struct Presenter {
    pub active: bool,
    pub projector_window: bool,
    pub projector_fullscreen: bool,
    pub blackout: bool,
    pub show_next_preview: bool,
    pub stage_theme: StageTheme,
    pub verse: VerseRef,
    /// Quick reference input in the Operator Console.
    jump_input: String,
    /// Spring animation driven from 0 -> 1 whenever `verse` changes.
    verse_anim: Spring,
    anim_verse: Option<VerseRef>,
    anim_since: f64,
    /// Whether single-screen mode switched the main viewport into fullscreen.
    entered_fullscreen: bool,
    /// Optional status line from live speech tracking (populated by STT module).
    pub live_status: Option<String>,
}

impl Default for Presenter {
    fn default() -> Self {
        Self {
            active: false,
            projector_window: false,
            projector_fullscreen: false,
            blackout: false,
            show_next_preview: true,
            stage_theme: StageTheme::PureBlack,
            verse: VerseRef::new(bible_core::BookId(42), 3, 16), // John 3:16 default
            jump_input: String::new(),
            verse_anim: Spring::new(1.0),
            anim_verse: None,
            anim_since: 0.0,
            entered_fullscreen: false,
            live_status: None,
        }
    }
}

impl Presenter {
    /// Enters presentation mode starting at `verse`.
    pub fn enter(&mut self, ctx: &egui::Context, verse: VerseRef) {
        self.active = true;
        self.blackout = false;
        self.set_verse(verse, ctx.input(|i| i.time));
        if !self.projector_window && !crate::offscreen() {
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(true));
            self.entered_fullscreen = true;
        }
    }

    /// Exits presentation mode and restores windowed state if we entered fullscreen.
    pub fn exit(&mut self, ctx: &egui::Context) {
        self.active = false;
        self.projector_window = false;
        self.projector_fullscreen = false;
        if self.entered_fullscreen && !crate::offscreen() {
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
            self.entered_fullscreen = false;
        }
    }

    /// Toggles the dedicated secondary projector window.
    pub fn toggle_projector_window(&mut self, ctx: &egui::Context) {
        if !self.active {
            self.active = true;
            self.projector_window = true;
            self.blackout = false;
            return;
        }
        self.projector_window = !self.projector_window;
        if self.projector_window && self.entered_fullscreen && !crate::offscreen() {
            // Returning main window to windowed mode so it acts as the Operator Console.
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
            self.entered_fullscreen = false;
        } else if !self.projector_window && !crate::offscreen() {
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(true));
            self.entered_fullscreen = true;
        }
    }

    pub fn set_verse(&mut self, verse: VerseRef, now: f64) {
        if self.anim_verse != Some(verse) {
            self.verse = verse;
            self.anim_verse = Some(verse);
            self.anim_since = now;
            self.verse_anim = Spring::new(0.0);
        }
    }

    /// Steps to the next verse (seamlessly crossing chapter and book boundaries).
    pub fn step_next(&mut self, library: &Library, translation_id: &str, now: f64) -> bool {
        if let Some(next) = next_verse_ref(library, translation_id, self.verse) {
            self.set_verse(next, now);
            true
        } else {
            false
        }
    }

    /// Steps to the previous verse (seamlessly crossing chapter and book boundaries).
    pub fn step_prev(&mut self, library: &Library, translation_id: &str, now: f64) -> bool {
        if let Some(prev) = prev_verse_ref(library, translation_id, self.verse) {
            self.set_verse(prev, now);
            true
        } else {
            false
        }
    }

    /// Resolves the active verse, the next verse (for the faded preview), and the previous ref.
    /// Proactively prefetches `chapter + 1` for online translations when within 3 verses of the end.
    pub fn resolve(&self, library: &Library, translation_id: &str) -> StageContent {
        resolve_stage(library, translation_id, self.verse)
    }

    /// Renders Presentation Mode for the current frame.
    ///
    /// - When `projector_window == false`, renders the full stage in the main window with
    ///   auto-hiding minimal controls.
    /// - When `projector_window == true`, renders the Operator Console in the main window AND
    ///   spawns a separate native OS window (`ViewportId("projector")`) showing pure stage output.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        library: &Library,
        settings: &mut Settings,
        actions: &mut Vec<Action>,
    ) {
        let ctx = ui.ctx().clone();
        let now = ctx.input(|i| i.time);
        let translation_id = settings.translation.clone();

        // Advance transition spring.
        let transition = self.verse_anim.update(1.0, self.anim_since, now, settings.reduce_motion);
        if self.verse_anim.moving() {
            ctx.request_repaint();
        }

        // Handle presenter keyboard navigation (when not typing in a text input).
        let typing = ctx.egui_wants_keyboard_input();
        if !typing {
            self.handle_keys(&ctx, library, &translation_id, now);
        }

        if !self.active {
            return;
        }

        let content = self.resolve(library, &translation_id);
        let blackout_t = ctx.animate_bool_with_time(
            Id::unique("presenter-blackout"),
            self.blackout,
            if settings.reduce_motion { 0.0 } else { 0.22 },
        );

        let stage_colors = self.stage_theme.colors(settings.theme);

        if self.projector_window {
            // 1. Secondary native OS projector window (pure stage output).
            if !crate::offscreen() {
                self.show_projector_viewport(
                    &ctx,
                    library,
                    &translation_id,
                    &content,
                    stage_colors,
                    settings.typo.red_letters,
                    transition,
                    blackout_t,
                    now,
                );
            }
            // 2. Main window becomes the Operator Console.
            self.show_operator_console(
                ui,
                library,
                settings,
                &content,
                stage_colors,
                transition,
                blackout_t,
                now,
                actions,
            );
        } else {
            // Single-screen stage mode.
            let full = ui.max_rect();
            paint_stage(
                ui,
                full,
                &content,
                stage_colors,
                settings.typo.red_letters,
                self.show_next_preview,
                transition,
                blackout_t,
                false,
            );

            // Click left third to go back, right two-thirds (outside top bar) to advance.
            let click_rect = Rect::from_min_max(pos2(full.left(), full.top() + 72.0), full.max);
            let stage_resp = ui.interact(click_rect, Id::unique("presenter-stage-click"), Sense::click());
            if stage_resp.clicked()
                && let Some(pt) = stage_resp.interact_pointer_pos()
            {
                if pt.x < full.left() + full.width() * 0.25 {
                    self.step_prev(library, &translation_id, now);
                } else {
                    self.step_next(library, &translation_id, now);
                }
            }

            // Auto-hiding minimal controls near the top edge.
            self.single_screen_controls(ui, full, library, settings, now, actions);
        }
    }

    fn handle_keys(&mut self, ctx: &egui::Context, library: &Library, translation_id: &str, now: f64) {
        let mut exit = false;
        let mut next = false;
        let mut prev = false;
        let mut toggle_blackout = false;
        let mut toggle_preview = false;
        ctx.input_mut(|i| {
            if i.consume_key(Modifiers::NONE, Key::Escape) {
                exit = true;
            }
            if i.consume_key(Modifiers::NONE, Key::Space)
                || i.consume_key(Modifiers::NONE, Key::ArrowRight)
                || i.consume_key(Modifiers::NONE, Key::ArrowDown)
                || i.consume_key(Modifiers::NONE, Key::PageDown)
                || i.consume_key(Modifiers::NONE, Key::Enter)
            {
                next = true;
            }
            if i.consume_key(Modifiers::NONE, Key::ArrowLeft)
                || i.consume_key(Modifiers::NONE, Key::ArrowUp)
                || i.consume_key(Modifiers::NONE, Key::PageUp)
                || i.consume_key(Modifiers::NONE, Key::Backspace)
            {
                prev = true;
            }
            if i.consume_key(Modifiers::NONE, Key::B) {
                toggle_blackout = true;
            }
            if i.consume_key(Modifiers::NONE, Key::P) {
                toggle_preview = true;
            }
        });
        if exit {
            self.exit(ctx);
        } else {
            if next {
                self.step_next(library, translation_id, now);
            }
            if prev {
                self.step_prev(library, translation_id, now);
            }
            if toggle_blackout {
                self.blackout = !self.blackout;
            }
            if toggle_preview {
                self.show_next_preview = !self.show_next_preview;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn show_projector_viewport(
        &mut self,
        ctx: &egui::Context,
        library: &Library,
        translation_id: &str,
        content: &StageContent,
        colors: StageColors,
        red_letters: bool,
        transition: f32,
        blackout_t: f32,
        now: f64,
    ) {
        let builder = ViewportBuilder::default()
            .with_title("Bible — Projector")
            .with_inner_size([1280.0, 720.0])
            .with_min_inner_size([640.0, 360.0]);
        let mut close_projector = false;
        let mut toggle_fs = false;
        let mut key_next = false;
        let mut key_prev = false;
        let mut key_blackout = false;

        let show_preview = self.show_next_preview;
        let want_fs = self.projector_fullscreen;
        ctx.show_viewport_immediate(ViewportId::from_hash_of("projector"), builder, |ui, _class| {
            let vctx = ui.ctx().clone();
            if vctx.input(|i| i.viewport().close_requested()) {
                close_projector = true;
            }
            vctx.input_mut(|i| {
                if i.consume_key(Modifiers::NONE, Key::Space)
                    || i.consume_key(Modifiers::NONE, Key::ArrowRight)
                    || i.consume_key(Modifiers::NONE, Key::ArrowDown)
                    || i.consume_key(Modifiers::NONE, Key::PageDown)
                {
                    key_next = true;
                }
                if i.consume_key(Modifiers::NONE, Key::ArrowLeft)
                    || i.consume_key(Modifiers::NONE, Key::ArrowUp)
                    || i.consume_key(Modifiers::NONE, Key::PageUp)
                {
                    key_prev = true;
                }
                if i.consume_key(Modifiers::NONE, Key::B) {
                    key_blackout = true;
                }
                if i.consume_key(Modifiers::NONE, Key::F) {
                    toggle_fs = true;
                }
                if i.consume_key(Modifiers::NONE, Key::Escape) && want_fs {
                    toggle_fs = true;
                }
            });

            let rect = ui.max_rect();
            paint_stage(ui, rect, content, colors, red_letters, show_preview, transition, blackout_t, false);

            let resp = ui.interact(rect, Id::unique("projector-dblclick"), Sense::click());
            if resp.double_clicked() {
                toggle_fs = true;
            }
            if toggle_fs {
                vctx.send_viewport_cmd(ViewportCommand::Fullscreen(!want_fs));
            }
        });

        if close_projector {
            self.projector_window = false;
            self.projector_fullscreen = false;
        }
        if toggle_fs {
            self.projector_fullscreen = !self.projector_fullscreen;
        }
        if key_next {
            self.step_next(library, translation_id, now);
        }
        if key_prev {
            self.step_prev(library, translation_id, now);
        }
        if key_blackout {
            self.blackout = !self.blackout;
        }
    }

    fn single_screen_controls(
        &mut self,
        ui: &mut Ui,
        full: Rect,
        library: &Library,
        settings: &mut Settings,
        now: f64,
        actions: &mut Vec<Action>,
    ) {
        let ctx = ui.ctx().clone();
        let near = ctx.input(|i| i.pointer.hover_pos().is_some_and(|q| q.y < full.top() + 84.0));
        let alpha = ctx.animate_bool_with_time(
            Id::unique("presenter-controls"),
            near,
            if settings.reduce_motion { 0.0 } else { 0.18 },
        );
        if alpha <= 0.01 {
            return;
        }
        let p = settings.theme.palette();
        let bar_h = 48.0;
        let bar_w = (full.width() - 48.0).min(780.0);
        let bar_rect = Rect::from_center_size(pos2(full.center().x, full.top() + 34.0), vec2(bar_w, bar_h));
        let mut bar = ui.new_child(egui::UiBuilder::new().max_rect(bar_rect));
        bar.set_opacity(alpha);

        bar.painter().rect_filled(bar_rect, 24.0, p.surface);
        bar.painter().rect_stroke(bar_rect, 24.0, Stroke::new(1.0, p.border), egui::StrokeKind::Inside);

        let cy = bar_rect.center().y;
        let mut x = bar_rect.left() + 12.0;

        // Prev / Next capsule
        let nav = [
            CapsuleButton {
                tooltip: "Previous verse (←)",
                enabled: true,
                on: false,
                icon: icons::chevron_left,
            },
            CapsuleButton {
                tooltip: "Next verse (Space / →)",
                enabled: true,
                on: false,
                icon: icons::chevron_right,
            },
        ];
        let (nr, nresp) = widgets::button_capsule(&mut bar, p, x, cy, 34.0, false, &nav);
        if nresp[0].clicked() {
            self.step_prev(library, &settings.translation, now);
        }
        if nresp[1].clicked() {
            self.step_next(library, &settings.translation, now);
        }
        x = nr.right() + 10.0;

        // Blackout button
        let blackout_kind = if self.blackout { Kind::Primary } else { Kind::Secondary };
        let (br, bresp) = Button::new(blackout_kind, if self.blackout { "Unblank (B)" } else { "Blank (B)" })
            .small()
            .show_left(&mut bar, p, x, cy, Id::unique("pres-blank"));
        if bresp.clicked() {
            self.blackout = !self.blackout;
        }
        x = br.right() + 8.0;

        // Next preview toggle
        let prev_kind = if self.show_next_preview { Kind::Secondary } else { Kind::Ghost };
        let (pr, presp) =
            Button::new(prev_kind, if self.show_next_preview { "Next: On" } else { "Next: Off" })
                .small()
                .show_left(&mut bar, p, x, cy, Id::unique("pres-next-toggle"));
        if presp.clicked() {
            self.show_next_preview = !self.show_next_preview;
        }
        x = pr.right() + 8.0;

        // Stage theme cycle
        let (tr, tresp) = Button::new(Kind::Secondary, self.stage_theme.label()).small().show_left(
            &mut bar,
            p,
            x,
            cy,
            Id::unique("pres-theme"),
        );
        if tresp.clicked() {
            self.stage_theme = self.stage_theme.next();
        }
        let _ = tr;

        // Right-aligned: Exit + Dual Window
        let right = bar_rect.right() - 12.0;
        let (er, eresp) = Button::new(Kind::Primary, "Exit (Esc)").small().show_right(
            &mut bar,
            p,
            right,
            cy,
            Id::unique("pres-exit"),
        );
        if eresp.clicked() {
            self.exit(&ctx);
        }

        let (_, dresp) = Button::new(Kind::Secondary, "Projector Window").small().show_right(
            &mut bar,
            p,
            er.left() - 8.0,
            cy,
            Id::unique("pres-dual"),
        );
        if dresp.clicked() {
            actions.push(Action::ToggleProjectorWindow);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn show_operator_console(
        &mut self,
        ui: &mut Ui,
        library: &Library,
        settings: &mut Settings,
        content: &StageContent,
        stage_colors: StageColors,
        transition: f32,
        blackout_t: f32,
        now: f64,
        actions: &mut Vec<Action>,
    ) {
        let ctx = ui.ctx().clone();
        let p = settings.theme.palette();
        let full = ui.max_rect();
        ui.painter().rect_filled(full, 0.0, p.sidebar);

        // Top operator bar (56 pt).
        let top_h = 56.0;
        let top_rect = Rect::from_min_size(full.min, vec2(full.width(), top_h));
        ui.painter().rect_filled(top_rect, 0.0, p.paper);
        ui.painter().hline(top_rect.x_range(), top_rect.bottom() - 0.5, Stroke::new(1.0, p.separator));

        let cy = top_rect.center().y;
        let mut x = top_rect.left() + 16.0;

        // Live indicator badge + current reference
        let badge_label = if self.blackout { "BLANKED" } else { "LIVE" };
        let badge_kind =
            if self.blackout { widgets::BadgeKind::Neutral } else { widgets::BadgeKind::Success };
        let b_rect = widgets::badge(ui.painter(), p, x, cy, badge_kind, badge_label);
        x = b_rect.right() + 12.0;

        let ref_text = match content {
            StageContent::Ready { current, .. } => {
                format!("{} · {}", current.reference_label, current.translation_abbrev)
            }
            StageContent::Pending { reference_label, translation_abbrev } => {
                format!("{reference_label} · {translation_abbrev}")
            }
            StageContent::Error { reference_label, .. } => reference_label.clone(),
        };
        let ref_g = ui.painter().layout_no_wrap(ref_text, theme::ui_semibold(14.0), p.ink);
        ui.painter().galley(pos2(x, cy - ref_g.size().y / 2.0), ref_g.clone(), p.ink);
        x += ref_g.size().x + 16.0;

        // Prev / Next buttons
        let (pr, presp) =
            Button::new(Kind::Secondary, "◀ Prev").small().show_left(ui, p, x, cy, Id::unique("op-prev"));
        if presp.clicked() {
            self.step_prev(library, &settings.translation, now);
        }
        x = pr.right() + 6.0;

        let (nr, nresp) =
            Button::new(Kind::Primary, "Next ▶").small().show_left(ui, p, x, cy, Id::unique("op-next"));
        if nresp.clicked() {
            self.step_next(library, &settings.translation, now);
        }
        x = nr.right() + 12.0;

        let (br, bresp) = Button::new(
            if self.blackout { Kind::Primary } else { Kind::Secondary },
            if self.blackout { "Unblank (B)" } else { "Blank (B)" },
        )
        .small()
        .show_left(ui, p, x, cy, Id::unique("op-blank"));
        if bresp.clicked() {
            self.blackout = !self.blackout;
        }
        x = br.right() + 6.0;

        let (_, prev_resp) = Button::new(
            if self.show_next_preview { Kind::Secondary } else { Kind::Ghost },
            if self.show_next_preview { "Next Preview: On" } else { "Next Preview: Off" },
        )
        .small()
        .show_left(ui, p, x, cy, Id::unique("op-next-preview"));
        if prev_resp.clicked() {
            self.show_next_preview = !self.show_next_preview;
        }

        // Right-aligned operator controls.
        let mut rx = top_rect.right() - 16.0;
        let (er, eresp) =
            Button::new(Kind::Secondary, "Exit").small().show_right(ui, p, rx, cy, Id::unique("op-exit"));
        if eresp.clicked() {
            self.exit(&ctx);
        }
        rx = er.left() - 8.0;

        let (sr, sresp) = Button::new(Kind::Secondary, "Single Screen").small().show_right(
            ui,
            p,
            rx,
            cy,
            Id::unique("op-single"),
        );
        if sresp.clicked() {
            actions.push(Action::ToggleProjectorWindow);
        }
        rx = sr.left() - 8.0;

        let (tr, tresp) = Button::new(Kind::Secondary, self.stage_theme.label()).small().show_right(
            ui,
            p,
            rx,
            cy,
            Id::unique("op-theme"),
        );
        if tresp.clicked() {
            self.stage_theme = self.stage_theme.next();
        }
        let _ = tr;

        // Main body split: Left = Live Stage Monitor + Quick Jump; Right = Chapter Verse Cue List.
        let body = Rect::from_min_max(pos2(full.left(), top_rect.bottom()), full.max);
        let right_w = (body.width() * 0.36).clamp(280.0, 440.0);
        let left_area = Rect::from_min_max(body.min, pos2(body.right() - right_w, body.bottom()));
        let right_area = Rect::from_min_max(pos2(body.right() - right_w, body.top()), body.max);

        // Separator between monitor and cue list.
        ui.painter().vline(right_area.left(), body.y_range(), Stroke::new(1.0, p.separator));

        // Left: 16:9 Stage Preview Monitor + Quick Reference Jump + Live STT Status Strip.
        let pad = 20.0;
        let status_h = if self.live_status.is_some() { 52.0 } else { 36.0 };
        let jump_h = 40.0;
        let avail_w = (left_area.width() - pad * 2.0).max(200.0);
        let avail_h = (left_area.height() - pad * 3.0 - jump_h - status_h - 24.0).max(160.0);
        let aspect = 16.0 / 9.0;
        let (mon_w, mon_h) = if avail_w / avail_h > aspect {
            (avail_h * aspect, avail_h)
        } else {
            (avail_w, avail_w / aspect)
        };
        let mon_rect = Rect::from_min_size(
            pos2(left_area.center().x - mon_w / 2.0, left_area.top() + pad + 20.0),
            vec2(mon_w, mon_h),
        );
        ui.painter().text(
            pos2(mon_rect.left(), mon_rect.top() - 10.0),
            Align2::LEFT_BOTTOM,
            "LIVE PROJECTOR OUTPUT (drag the Projector window to your 2nd display and press F for fullscreen)",
            theme::ui_medium(11.0),
            p.ink_3,
        );
        // Clip stage preview cleanly inside rounded monitor frame.
        let mut mon_ui = ui.new_child(egui::UiBuilder::new().max_rect(mon_rect));
        mon_ui.set_clip_rect(mon_rect);
        paint_stage(
            &mut mon_ui,
            mon_rect,
            content,
            stage_colors,
            settings.typo.red_letters,
            self.show_next_preview,
            transition,
            blackout_t,
            true,
        );
        ui.painter().rect_stroke(mon_rect, 8.0, Stroke::new(1.5, p.border), egui::StrokeKind::Outside);

        // Quick Jump bar below stage monitor.
        let jump_rect = Rect::from_min_size(
            pos2(mon_rect.left(), mon_rect.bottom() + 16.0),
            vec2(mon_rect.width(), 34.0),
        );
        let resp = widgets::text_field(
            ui,
            p,
            jump_rect,
            &mut self.jump_input,
            "Jump live to reference (e.g. John 3:16, Ps 23:1, Rom 8:28) and press Enter…",
            Some(icons::search),
            false,
            false,
            Id::unique("op-jump-field"),
        );
        if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
            if let Some(parsed) = bible_core::reference::parse(&self.jump_input) {
                let target = VerseRef::new(parsed.book, parsed.chapter, parsed.verse.unwrap_or(1));
                self.set_verse(target, now);
                self.jump_input.clear();
            }
        }

        // Bottom live status / shortcut hint strip.
        let strip_y = jump_rect.bottom() + 14.0;
        let hint = self.live_status.as_deref().unwrap_or(
            "Shortcuts: Space / → Next verse · ← Prev verse · B Blank screen · P Toggle next preview · Esc Exit",
        );
        ui.painter().text(
            pos2(mon_rect.left(), strip_y),
            Align2::LEFT_TOP,
            hint,
            text::SMALL.font(),
            p.ink_2,
        );

        // Right: Chapter Verse Cue List.
        let mut cue_ui = ui.new_child(
            egui::UiBuilder::new().max_rect(right_area).layout(egui::Layout::top_down(Align::Min)),
        );
        cue_ui.set_clip_rect(right_area);
        self.show_cue_list(&mut cue_ui, library, settings, now);
    }

    fn show_cue_list(&mut self, ui: &mut Ui, library: &Library, settings: &Settings, now: f64) {
        let p = settings.theme.palette();
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0.0, p.paper);

        let cur_ch = self.verse.chapter_idx();
        let header = Rect::from_min_size(rect.min, vec2(rect.width(), 44.0));
        ui.painter().hline(header.x_range(), header.bottom() - 0.5, Stroke::new(1.0, p.separator));
        let title = format!("{} {}", cur_ch.book().ref_name(), cur_ch.chapter());
        ui.painter().text(
            pos2(header.left() + 16.0, header.center().y),
            Align2::LEFT_CENTER,
            title,
            theme::ui_semibold(13.0),
            p.ink,
        );

        // Prev / Next chapter quick steppers in cue header.
        let nav = [
            CapsuleButton {
                tooltip: "Previous chapter",
                enabled: cur_ch.prev().is_some(),
                on: false,
                icon: icons::chevron_left,
            },
            CapsuleButton {
                tooltip: "Next chapter",
                enabled: cur_ch.next().is_some(),
                on: false,
                icon: icons::chevron_right,
            },
        ];
        let (_, nresp) = widgets::button_capsule(
            ui,
            p,
            header.right() - 12.0 - 68.0,
            header.center().y,
            34.0,
            false,
            &nav,
        );
        if nresp[0].clicked()
            && let Some(prev_ch) = cur_ch.prev()
        {
            self.set_verse(VerseRef::new(prev_ch.book(), prev_ch.chapter(), 1), now);
        }
        if nresp[1].clicked()
            && let Some(next_ch) = cur_ch.next()
        {
            self.set_verse(VerseRef::new(next_ch.book(), next_ch.chapter(), 1), now);
        }

        let list_rect = Rect::from_min_max(pos2(rect.left(), header.bottom()), rect.max);
        let mut child = ui
            .new_child(egui::UiBuilder::new().max_rect(list_rect).layout(egui::Layout::top_down(Align::Min)));
        child.set_clip_rect(list_rect);

        match library.chapter(&settings.translation, cur_ch) {
            Chapter::Ready(t) => {
                let verses: Vec<(u8, String)> =
                    t.verses_in(cur_ch).map(|v| (v.number, v.plain_text())).collect();
                let next_num = verses.iter().find(|(n, _)| *n > self.verse.verse).map(|(n, _)| *n);

                ScrollArea::vertical().id_salt("presenter-cue-list").auto_shrink([false, false]).show(
                    &mut child,
                    |ui| {
                        ui.add_space(6.0);
                        for (num, text_str) in &verses {
                            let is_active = *num == self.verse.verse;
                            let is_next = next_num == Some(*num);
                            let row_w = ui.available_width() - 16.0;
                            let snippet = if text_str.len() > 120 {
                                let mut cut = 120;
                                while cut > 0 && !text_str.is_char_boundary(cut) {
                                    cut -= 1;
                                }
                                format!("{}…", &text_str[..cut])
                            } else {
                                text_str.clone()
                            };

                            let mut job = LayoutJob::default();
                            job.wrap.max_width = (row_w - 56.0).max(120.0);
                            job.append(
                                &snippet,
                                0.0,
                                TextFormat {
                                    font_id: FontId::new(13.0, theme::family(SERIF)),
                                    color: if is_active { p.ink } else { p.ink_2 },
                                    ..Default::default()
                                },
                            );
                            let galley = ui.painter().layout_job(job);
                            let row_h = (galley.size().y + 18.0).max(40.0);
                            let (outer, resp) =
                                ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
                            let card = outer.shrink2(vec2(8.0, 2.0));

                            if is_active {
                                ui.painter().rect_filled(card, 8.0, p.accent_soft);
                                ui.painter().rect_stroke(
                                    card,
                                    8.0,
                                    Stroke::new(1.0, p.accent),
                                    egui::StrokeKind::Inside,
                                );
                            } else if resp.hovered() {
                                ui.painter().rect_filled(card, 8.0, p.fill);
                            }

                            ui.painter().text(
                                pos2(card.left() + 12.0, card.top() + 12.0),
                                Align2::LEFT_TOP,
                                num.to_string(),
                                theme::ui_bold(12.0),
                                if is_active { p.accent } else { p.ink_3 },
                            );
                            if is_next {
                                ui.painter().text(
                                    pos2(card.left() + 12.0, card.top() + 28.0),
                                    Align2::LEFT_TOP,
                                    "NEXT",
                                    theme::ui_bold(8.5),
                                    p.ink_3,
                                );
                            }
                            ui.painter().galley(pos2(card.left() + 44.0, card.top() + 8.0), galley, p.ink);

                            if resp.clicked() {
                                self.set_verse(VerseRef::new(cur_ch.book(), cur_ch.chapter(), *num), now);
                            }
                        }
                        ui.add_space(12.0);
                    },
                );
            }
            Chapter::Pending => {
                child.centered_and_justified(|ui| {
                    ui.label("Loading chapter…");
                });
            }
            Chapter::NoKey => {
                child.centered_and_justified(|ui| {
                    ui.label("API key required in Settings › Translations.");
                });
            }
            Chapter::Missing | Chapter::Failed(_) => {
                child.centered_and_justified(|ui| {
                    ui.label("Chapter unavailable in this translation.");
                });
            }
        }
    }
}

/// Paints the projection stage into `rect`:
/// - Header reference & translation badge at top
/// - Active verse auto-fitted in the upper ~62%
/// - Subtle divider + faded next-verse preview with bottom linear fade mask in the lower ~25%
/// - Copyright attribution footer
#[allow(clippy::too_many_arguments)]
fn paint_stage(
    ui: &mut Ui,
    rect: Rect,
    content: &StageContent,
    colors: StageColors,
    red_letters: bool,
    show_next_preview: bool,
    transition: f32,
    blackout_t: f32,
    is_monitor_preview: bool,
) {
    let painter = ui.painter();
    painter.rect_filled(rect, 0.0, colors.bg);

    let w = rect.width();
    let h = rect.height();
    let scale = (h / 720.0).clamp(0.35, 2.2);
    let pad_x = (w * 0.08).clamp(20.0, 140.0);
    let content_w = (w - pad_x * 2.0).min(1260.0 * scale.max(1.0)).max(120.0);
    let content_left = rect.center().x - content_w / 2.0;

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
        StageContent::Error { reference_label, message } => {
            painter.text(
                pos2(rect.center().x, rect.center().y - 16.0 * scale),
                Align2::CENTER_CENTER,
                reference_label,
                theme::ui_semibold((18.0 * scale).clamp(11.0, 26.0)),
                colors.accent,
            );
            painter.text(
                pos2(rect.center().x, rect.center().y + 16.0 * scale),
                Align2::CENTER_CENTER,
                message,
                theme::ui_medium((14.0 * scale).clamp(10.0, 20.0)),
                colors.ink_muted,
            );
        }
        StageContent::Ready { current, next, .. } => {
            let alpha = (0.45 + 0.55 * transition).clamp(0.0, 1.0);
            let slide_y = (1.0 - transition) * 12.0 * scale;

            // 1. Header reference + translation badge (top ~8%).
            let header_y = rect.top() + h * 0.075;
            let ref_upper =
                format!("{}  ·  {}", current.reference_label.to_uppercase(), current.translation_abbrev);
            let header_font = theme::ui_semibold((15.0 * scale).clamp(9.0, 26.0));
            let mut header_job = LayoutJob::single_section(
                ref_upper,
                TextFormat {
                    font_id: header_font,
                    color: colors.accent.gamma_multiply(alpha),
                    extra_letter_spacing: (1.8 * scale).clamp(0.6, 3.0),
                    ..Default::default()
                },
            );
            header_job.wrap.max_width = content_w;
            let header_g = painter.layout_job(header_job);
            painter.galley(
                pos2(rect.center().x - header_g.size().x / 2.0, header_y - header_g.size().y / 2.0),
                header_g,
                colors.accent,
            );

            // 2. Active Verse Zone (upper ~62% when next preview is shown, or ~78% when hidden).
            let has_next = show_next_preview && next.is_some();
            let active_top = rect.top() + h * 0.13;
            let active_bottom = rect.top() + h * if has_next { 0.67 } else { 0.88 };
            let active_h = (active_bottom - active_top).max(40.0);

            if let Some(view) = current.translation.verse_view(current.global_index) {
                let min_pt = (16.0 * scale).clamp(9.0, 28.0);
                let max_pt = (64.0 * scale).clamp(20.0, 92.0);
                let (font_pt, galley) = fit_verse_galley(
                    painter,
                    &view,
                    content_w,
                    active_h,
                    min_pt,
                    max_pt,
                    colors,
                    red_letters,
                    alpha,
                    None,
                );
                let _ = font_pt;
                let gx = rect.center().x - galley.size().x / 2.0;
                // Slightly optically raised (47% down the active zone).
                let gy = active_top + (active_h - galley.size().y) * 0.46 + slide_y;
                painter.galley(pos2(gx.max(content_left), gy), galley, colors.ink);
            }

            // 3. Faded Next-Verse Preview Zone (lower ~24%).
            if has_next && let Some(nxt) = next {
                let divider_y = rect.top() + h * 0.695;
                let div_half = (content_w * 0.14).clamp(36.0, 180.0);
                painter.hline(
                    (rect.center().x - div_half)..=(rect.center().x + div_half),
                    divider_y,
                    Stroke::new(1.0, colors.divider),
                );

                let preview_top = divider_y + h * 0.028;
                let preview_bottom = rect.bottom() - h * 0.06;
                
                // Subtle "NEXT · v. 17" (or "NEXT · John 4:1" on chapter rollover) cue label.
                let next_cue = if nxt.vref.chapter_idx() == current.vref.chapter_idx() {
                    if nxt.end_verse > nxt.vref.verse {
                        format!("NEXT  ·  vv. {}–{}", nxt.vref.verse, nxt.end_verse)
                    } else {
                        format!("NEXT  ·  v. {}", nxt.vref.verse)
                    }
                } else {
                    format!("NEXT  ·  {}", nxt.reference_label)
                };
                let cue_font = theme::ui_semibold((11.0 * scale).clamp(7.5, 16.0));
                let cue_color = blend_color(colors.bg, colors.ink_muted, 0.55 * alpha);
                painter.text(
                    pos2(rect.center().x, preview_top),
                    Align2::CENTER_TOP,
                    next_cue,
                    cue_font,
                    cue_color,
                );

                let text_top = preview_top + (18.0 * scale).clamp(11.0, 26.0);
                let text_h = (preview_bottom - text_top).max(16.0);

                if let Some(next_view) = nxt.translation.verse_view(nxt.global_index) {
                    let preview_pt = (26.0 * scale).clamp(11.0, 38.0);
                    let preview_colors = StageColors {
                        ink: blend_color(colors.bg, colors.ink, 0.42 * alpha),
                        red_letter: blend_color(colors.bg, colors.red_letter, 0.42 * alpha),
                        ..colors
                    };
                    let job = build_verse_job(
                        &next_view,
                        preview_pt,
                        content_w * 0.92,
                        preview_colors,
                        red_letters,
                        1.0,
                        Some(3),
                    );
                    let galley = painter.layout_job(job);
                    let clip =
                        Rect::from_min_max(pos2(rect.left(), text_top), pos2(rect.right(), preview_bottom));
                    let clipped = painter.with_clip_rect(clip);
                    let gx = rect.center().x - galley.size().x / 2.0;
                    clipped.galley(pos2(gx.max(content_left), text_top), galley, preview_colors.ink);

                    // Soft vertical gradient fade mask over the bottom 55% of the next-verse preview
                    // so the opening words stay legible while the rest fades smoothly into the stage.
                    let fade_rect = Rect::from_min_max(
                        pos2(rect.left(), text_top + text_h * 0.35),
                        pos2(rect.right(), preview_bottom + 2.0),
                    );
                    paint_vertical_fade(painter, fade_rect, colors.bg);
                }
            }

            // 4. Required copyright attribution footer (subtle, never collides with preview).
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
                    pos2(rect.center().x, rect.bottom() - (16.0 * scale).clamp(8.0, 24.0)),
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

/// Paints a smooth vertical linear gradient from transparent (`top`) to opaque `color` (`bottom`).
fn paint_vertical_fade(painter: &egui::Painter, rect: Rect, color: Color32) {
    if rect.height() <= 0.0 || rect.width() <= 0.0 {
        return;
    }
    let transparent = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 0);
    let mut mesh = Mesh::default();
    let uv = Pos2::ZERO;
    mesh.vertices.push(Vertex { pos: rect.left_top(), uv, color: transparent });
    mesh.vertices.push(Vertex { pos: rect.right_top(), uv, color: transparent });
    mesh.vertices.push(Vertex { pos: rect.right_bottom(), uv, color });
    mesh.vertices.push(Vertex { pos: rect.left_bottom(), uv, color });
    mesh.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
    painter.add(egui::Shape::mesh(mesh));
}

fn blend_color(bg: Color32, fg: Color32, t: f32) -> Color32 {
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
    let mut job = LayoutJob::default();
    job.halign = Align::Center;
    job.wrap = TextWrapping {
        max_width: max_width.max(80.0),
        max_rows: max_rows.unwrap_or(usize::MAX),
        break_anywhere: false,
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

/// Collects `(global_index, start_verse, end_verse)` entries for a chapter using public `verses_in`.
fn chapter_entries(t: &Translation, c: ChapterIdx) -> Vec<(u32, u8, u8)> {
    t.verses_in(c).map(|v| (v.index, v.number, v.number_end.max(v.number))).collect()
}

fn find_pos(entries: &[(u32, u8, u8)], verse_num: u8) -> Option<usize> {
    if entries.is_empty() {
        return None;
    }
    if let Some(pos) = entries.iter().position(|&(_, n, end)| verse_num >= n && verse_num <= end) {
        return Some(pos);
    }
    if let Some(pos) = entries.iter().position(|&(_, n, _)| n >= verse_num) {
        return Some(pos);
    }
    Some(0)
}

fn make_resolved(
    library: &Library,
    translation_id: &str,
    t: Arc<Translation>,
    idx: u32,
    vref: VerseRef,
    end_verse: u8,
) -> ResolvedVerse {
    let reference_label = format_ref(&t, vref, end_verse);
    let translation_abbrev = t.meta.abbrev.clone();
    let copyright = library.get(translation_id).map(|e| e.copyright()).unwrap_or_default();
    ResolvedVerse {
        vref,
        end_verse,
        reference_label,
        translation_abbrev,
        copyright,
        translation: t,
        global_index: idx,
    }
}

/// Resolves the active verse and next verse (across chapter/book boundaries) with online prefetch.
pub fn resolve_stage(library: &Library, translation_id: &str, target: VerseRef) -> StageContent {
    let cur_ch = target.chapter_idx();
    let abbrev = library
        .get(translation_id)
        .map(|e| e.meta.abbrev.clone())
        .unwrap_or_else(|| translation_id.to_uppercase());
    let fallback_label = format!("{} {}:{}", target.book.ref_name(), target.chapter, target.verse);

    match library.chapter(translation_id, cur_ch) {
        Chapter::Pending => {
            StageContent::Pending { reference_label: fallback_label, translation_abbrev: abbrev }
        }
        Chapter::NoKey => StageContent::Error {
            reference_label: fallback_label,
            message: "API key required — configure in Settings › Translations.".into(),
        },
        Chapter::Missing => StageContent::Error {
            reference_label: fallback_label,
            message: "This chapter is not present in the selected translation.".into(),
        },
        Chapter::Failed(e) => StageContent::Error { reference_label: fallback_label, message: e },
        Chapter::Ready(t) => {
            let entries = chapter_entries(&t, cur_ch);
            let Some(pos) = find_pos(&entries, target.verse) else {
                return StageContent::Error {
                    reference_label: fallback_label,
                    message: "No verses found in this chapter.".into(),
                };
            };
            let (cur_idx, cur_num, cur_end) = entries[pos];
            let cur_vref = VerseRef::new(cur_ch.book(), cur_ch.chapter(), cur_num);
            let remaining_in_ch = entries.len().saturating_sub(pos + 1);

            // Proactively prefetch next chapter when within 3 verses of the chapter end.
            if remaining_in_ch <= 3
                && let Some(next_ch) = cur_ch.next()
            {
                let _ = library.chapter(translation_id, next_ch);
            }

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

            let prev_ref = prev_verse_ref(library, translation_id, cur_vref);
            let current = make_resolved(library, translation_id, t, cur_idx, cur_vref, cur_end);
            StageContent::Ready { current, next, prev_ref }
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
    // Step back to last verse of previous chapter.
    let prev_ch = cur_ch.prev()?;
    if let Chapter::Ready(pt) = library.chapter(translation_id, prev_ch)
        && let Some(pv) = pt.verses_in(prev_ch).last()
    {
        return Some(VerseRef::new(prev_ch.book(), prev_ch.chapter(), pv.number));
    }
    Some(VerseRef::new(prev_ch.book(), prev_ch.chapter(), 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bible_core::BookId;

    fn test_library() -> Library {
        let dir = std::env::temp_dir().join(format!("bible-rs-presenter-test-{}", std::process::id()));
        Library::open(&dir, Arc::new(|| {}))
    }

    #[test]
    fn steps_within_chapter_and_across_chapter_and_book_boundaries() {
        let lib = test_library();
        // John 3:16 -> John 3:17 -> John 3:16
        let jn3_16 = VerseRef::new(BookId(42), 3, 16);
        let next = next_verse_ref(&lib, "kjv", jn3_16).unwrap();
        assert_eq!(next, VerseRef::new(BookId(42), 3, 17));
        assert_eq!(prev_verse_ref(&lib, "kjv", next), Some(jn3_16));

        // End of John 3 (3:36) rolls over to John 4:1
        let jn3_36 = VerseRef::new(BookId(42), 3, 36);
        let jn4_1 = next_verse_ref(&lib, "kjv", jn3_36).unwrap();
        assert_eq!(jn4_1, VerseRef::new(BookId(42), 4, 1));
        assert_eq!(prev_verse_ref(&lib, "kjv", jn4_1), Some(jn3_36));

        // End of Malachi (OT last verse, Mal 4:6) rolls over to Matthew 1:1
        let mal4_6 = VerseRef::new(BookId(38), 4, 6);
        let mat1_1 = next_verse_ref(&lib, "kjv", mal4_6).unwrap();
        assert_eq!(mat1_1, VerseRef::new(BookId(39), 1, 1));
        assert_eq!(prev_verse_ref(&lib, "kjv", mat1_1), Some(mal4_6));

        // Genesis 1:1 has no previous verse; Revelation 22:21 has no next verse
        assert_eq!(prev_verse_ref(&lib, "kjv", VerseRef::new(BookId(0), 1, 1)), None);
        assert_eq!(next_verse_ref(&lib, "kjv", VerseRef::new(BookId(65), 22, 21)), None);
    }

    #[test]
    fn resolve_stage_supplies_faded_next_verse_across_chapter_rollover() {
        let lib = test_library();
        let jn3_36 = VerseRef::new(BookId(42), 3, 36);
        let stage = resolve_stage(&lib, "kjv", jn3_36);
        let StageContent::Ready { current, next, prev_ref } = stage else {
            panic!("expected ready stage for bundled KJV");
        };
        assert_eq!(current.vref, jn3_36);
        assert_eq!(current.reference_label, "John 3:36");
        assert_eq!(current.translation_abbrev, "KJV");
        let next = next.expect("John 4:1 should be resolved as next preview");
        assert_eq!(next.vref, VerseRef::new(BookId(42), 4, 1));
        assert_eq!(next.reference_label, "John 4:1");
        assert_eq!(prev_ref, Some(VerseRef::new(BookId(42), 3, 35)));
    }

    #[test]
    fn presenter_step_and_theme_cycling() {
        let lib = test_library();
        let mut p = Presenter::default();
        assert_eq!(p.stage_theme, StageTheme::PureBlack);
        assert_eq!(p.stage_theme.next(), StageTheme::Dark);
        assert!(p.step_next(&lib, "kjv", 1.0));
        assert_eq!(p.verse, VerseRef::new(BookId(42), 3, 17));
        assert!(p.step_prev(&lib, "kjv", 2.0));
        assert_eq!(p.verse, VerseRef::new(BookId(42), 3, 16));
    }
}
