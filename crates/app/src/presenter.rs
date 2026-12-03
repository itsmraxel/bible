//! Presentation / Projection Mode for live Scripture reading and church projection.
//!
//! Renders verses as a centered vertical focus wheel (inspired by the iOS Clock wheel picker):
//! the active verse sits crisp and dead-center in focus, flanked above by the softly faded
//! previous verse and below by the softly faded next verse — with no divider lines or extra
//! cue labels — rolling smoothly via voice auto-advance, scroll wheel/trackpad, click, or keys
//! seamlessly across verse, chapter, and book boundaries.
//!
//! Supports both single-screen stage presentation (with auto-hiding controls) and dual-screen
//! projection via a dedicated secondary OS window (`ctx.show_viewport_immediate`), turning the
//! main window into an Operator Console with live stage preview and chapter verse cueing.

use std::sync::Arc;

use bible_core::library::{Chapter, EntryKind, Library};
use bible_core::model::{MarkKind, Style, Translation, VerseView};
use bible_core::speech_match::{self, ReadingTracker, SpokenIntent, TrackerEvent};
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
use crate::stt::SttController;
use crate::stt::engine::SttStatus;
use crate::stt::models::{self, SttModelId};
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
}

impl StageColors {
    fn from_palette(p: &Palette) -> Self {
        Self {
            bg: p.paper,
            ink: p.ink,
            ink_muted: p.ink_3,
            accent: p.accent,
            red_letter: p.rubric,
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
    Ready {
        prev: Option<ResolvedVerse>,
        current: ResolvedVerse,
        next: Option<ResolvedVerse>,
    },
    Pending { reference_label: String, translation_abbrev: String },
    Error { reference_label: String, message: String },
}

/// Spoken verse suggestion awaiting 1-click confirmation when Auto-Jump is off (or on lower-confidence quote matches).
#[derive(Debug, Clone)]
pub struct PendingJump {
    pub vref: VerseRef,
    pub label: String,
    pub reason: &'static str,
    pub heard: String,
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
    /// Directional roll sign for the wheel animation (+1.0 rolling forward/up, -1.0 rolling back/down).
    roll_dir: f32,
    /// Accumulated vertical scroll delta for mouse-wheel / trackpad detent stepping.
    scroll_accum: f32,
    /// Timestamp of the last scroll-wheel step to pace fast trackpad flings cleanly.
    last_scroll_step: f64,
    /// Whether single-screen mode switched the main viewport into fullscreen.
    entered_fullscreen: bool,
    /// Optional status line from live speech tracking.
    pub live_status: Option<String>,
    /// Live 2-verse reading tracker (active verse + faded next-verse preview handoff).
    tracker: ReadingTracker,
    /// Rolling window of recent finalized words for cross-chunk reference/quote detection.
    rolling_words: Vec<String>,
    /// Most recent transcript line heard from the local STT engine.
    last_transcript: String,
    /// Optional confirmation banner before jumping to a detected verse.
    pub pending_jump: Option<PendingJump>,
    /// Operator lock that pauses automatic next-verse stepping while keeping mic listening active.
    pub advance_locked: bool,
    /// Avoid repeating an identical spoken jump back-to-back within a short window.
    last_spoken_jump: Option<(VerseRef, f64)>,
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
            roll_dir: 1.0,
            scroll_accum: 0.0,
            last_scroll_step: -10.0,
            entered_fullscreen: false,
            live_status: None,
            tracker: ReadingTracker::new(),
            rolling_words: Vec::new(),
            last_transcript: String::new(),
            pending_jump: None,
            advance_locked: false,
            last_spoken_jump: None,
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
        self.set_verse_dir(verse, 0.45, now);
    }

    fn set_verse_dir(&mut self, verse: VerseRef, dir: f32, now: f64) {
        if self.anim_verse != Some(verse) {
            self.verse = verse;
            self.anim_verse = Some(verse);
            self.anim_since = now;
            self.roll_dir = dir;
            self.verse_anim = Spring::new(0.0);
        }
    }

    /// Steps to the next verse (seamlessly crossing chapter and book boundaries).
    pub fn step_next(&mut self, library: &Library, translation_id: &str, now: f64) -> bool {
        if let Some(next) = next_verse_ref(library, translation_id, self.verse) {
            self.set_verse_dir(next, 1.0, now);
            true
        } else {
            false
        }
    }

    /// Steps to the previous verse (seamlessly crossing chapter and book boundaries).
    pub fn step_prev(&mut self, library: &Library, translation_id: &str, now: f64) -> bool {
        if let Some(prev) = prev_verse_ref(library, translation_id, self.verse) {
            self.set_verse_dir(prev, -1.0, now);
            true
        } else {
            false
        }
    }

    /// Handles mouse-wheel / trackpad vertical scroll with an iOS-wheel detent:
    /// negative `delta_y` (scroll down/forward) rolls to the next verse;
    /// positive `delta_y` (scroll up/backward) rolls to the previous verse.
    pub fn handle_scroll(
        &mut self,
        delta_y: f32,
        library: &Library,
        translation_id: &str,
        now: f64,
    ) -> bool {
        if delta_y.abs() < 0.01 {
            self.scroll_accum *= 0.82;
            if self.scroll_accum.abs() < 0.5 {
                self.scroll_accum = 0.0;
            }
            return false;
        }
        if self.scroll_accum * delta_y < 0.0 {
            self.scroll_accum = 0.0;
        }
        self.scroll_accum += delta_y;

        const DETENT: f32 = 34.0;
        const COOLDOWN_S: f64 = 0.11;
        if now - self.last_scroll_step < COOLDOWN_S {
            self.scroll_accum = self.scroll_accum.clamp(-DETENT * 1.1, DETENT * 1.1);
            return false;
        }
        if self.scroll_accum <= -DETENT {
            self.scroll_accum = 0.0;
            self.last_scroll_step = now;
            return self.step_next(library, translation_id, now);
        }
        if self.scroll_accum >= DETENT {
            self.scroll_accum = 0.0;
            self.last_scroll_step = now;
            return self.step_prev(library, translation_id, now);
        }
        false
    }

    /// Resolves the previous, active, and next verses for the centered focus wheel.
    /// Proactively prefetches adjacent chapters for online translations near chapter boundaries.
    pub fn resolve(&self, library: &Library, translation_id: &str) -> StageContent {
        resolve_stage(library, translation_id, self.verse)
    }

    /// Renders Presentation Mode for the current frame.
    ///
    /// - When `projector_window == false`, renders the full stage in the main window with
    ///   auto-hiding minimal controls.
    /// - When `projector_window == true`, renders the Operator Console in the main window AND
    ///   spawns a separate native OS window (`ViewportId("projector")`) showing pure stage output.
    /// Toggles local Speech-to-Text listening on or off.
    pub fn toggle_listening(
        &mut self,
        ctx: &egui::Context,
        library: &Library,
        settings: &Settings,
        stt: &mut SttController,
    ) {
        if stt.is_active() {
            stt.stop();
            self.live_status = None;
        } else {
            let wake_ctx = ctx.clone();
            stt.start(
                library.data_dir(),
                settings.stt_model,
                settings.stt_device.as_deref(),
                move || wake_ctx.request_repaint(),
            );
        }
    }

    /// Processes an incoming local STT transcript chunk (partial or final):
    /// 1. Explicit spoken references (`"John 3:16"`, `"Psalm twenty three"`, `"verse 18"`, `"next verse"`).
    /// 2. Live 2-verse reading tracker (advances seamlessly when finishing active verse or starting faded preview).
    /// 3. Spoken quote matching on finalized utterances using the active local (or bundled) search index.
    pub fn process_transcript(
        &mut self,
        library: &Library,
        settings: &Settings,
        text: &str,
        is_final: bool,
        now: f64,
    ) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        self.last_transcript = trimmed.to_string();

        // Maintain a rolling 28-word buffer across recent utterances so references spanning a
        // pause (e.g. "turn to" + "first corinthians 13 verse 4") are still caught.
        let new_words: Vec<String> = trimmed.split_whitespace().map(|w| w.to_string()).collect();
        if is_final {
            self.rolling_words.extend(new_words.iter().cloned());
            if self.rolling_words.len() > 28 {
                let drop = self.rolling_words.len() - 28;
                self.rolling_words.drain(..drop);
            }
        }
        let rolling_tail = if is_final {
            let start = self.rolling_words.len().saturating_sub(14);
            self.rolling_words[start..].join(" ")
        } else {
            let mut combined: Vec<&str> = self
                .rolling_words
                .iter()
                .rev()
                .take(8)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .map(|s| s.as_str())
                .collect();
            combined.extend(new_words.iter().map(|s| s.as_str()));
            combined.join(" ")
        };

        // 1. Explicit spoken references & voice commands.
        let intent = speech_match::parse_spoken_reference(trimmed, Some(self.verse))
            .or_else(|| speech_match::parse_spoken_reference(&rolling_tail, Some(self.verse)));

        if let Some(intent) = intent {
            match intent {
                SpokenIntent::NextVerse => {
                    if self.step_next(library, &settings.translation, now) {
                        self.rolling_words.clear();
                        self.pending_jump = None;
                        self.live_status = Some(format!("Voice command → {}", format_vref(self.verse)));
                    }
                    return;
                }
                SpokenIntent::PrevVerse => {
                    if self.step_prev(library, &settings.translation, now) {
                        self.rolling_words.clear();
                        self.pending_jump = None;
                        self.live_status = Some(format!("Voice command → {}", format_vref(self.verse)));
                    }
                    return;
                }
                SpokenIntent::Reference { reference, confidence, .. } => {
                    let target = VerseRef::new(reference.book, reference.chapter, reference.verse.unwrap_or(1));
                    let duplicate = self
                        .last_spoken_jump
                        .is_some_and(|(v, t)| v == target && (now - t).abs() < 4.0);
                    if target != self.verse && !duplicate {
                        let label = format_vref(target);
                        if settings.stt_auto_jump && confidence >= 0.72 {
                            self.set_verse(target, now);
                            self.last_spoken_jump = Some((target, now));
                            self.pending_jump = None;
                            self.rolling_words.clear();
                            self.live_status = Some(format!("Spoken reference → {label}"));
                        } else {
                            self.pending_jump = Some(PendingJump {
                                vref: target,
                                label,
                                reason: "Spoken reference",
                                heard: trimmed.to_string(),
                            });
                        }
                    }
                    return;
                }
                SpokenIntent::Quote { .. } => {}
            }
        }

        // 2. Live 2-verse reading tracker (advances when speaker finishes active verse or begins reading
        //    the faded next-verse preview).
        if settings.stt_auto_advance && !self.advance_locked {
            let stage = self.resolve(library, &settings.translation);
            sync_tracker(&mut self.tracker, &stage);
            match self.tracker.feed(trimmed, now) {
                TrackerEvent::AdvanceNext => {
                    if self.step_next(library, &settings.translation, now) {
                        self.rolling_words.clear();
                        self.pending_jump = None;
                        self.live_status = Some(format!("Auto-advanced → {}", format_vref(self.verse)));
                    }
                    return;
                }
                TrackerEvent::StepPrev => {
                    if self.step_prev(library, &settings.translation, now) {
                        self.rolling_words.clear();
                        self.pending_jump = None;
                        self.live_status = Some(format!("Stepped back → {}", format_vref(self.verse)));
                    }
                    return;
                }
                TrackerEvent::Reading { .. } => {}
            }
        }

        // 3. Spoken quote matching on finalized utterances when speaker isn't actively reading the
        //    current verse (uses active local translation or bundled fallback so it works even with
        //    online YouVersion translations!).
        if is_final && self.tracker.progress() < 0.35 {
            if let Some(t) = local_index_translation(library, &settings.translation) {
                let window = self.rolling_words.join(" ");
                if let Some(SpokenIntent::Quote { verse, confidence, .. }) =
                    speech_match::match_spoken_quote(&t, &window, Some(self.verse))
                {
                    let duplicate = self
                        .last_spoken_jump
                        .is_some_and(|(v, ts)| v == verse && (now - ts).abs() < 5.0);
                    if verse != self.verse && !duplicate {
                        let label = format_vref(verse);
                        if settings.stt_auto_jump && confidence >= 0.72 {
                            self.set_verse(verse, now);
                            self.last_spoken_jump = Some((verse, now));
                            self.pending_jump = None;
                            self.rolling_words.clear();
                            self.live_status = Some(format!("Matched quote → {label}"));
                        } else {
                            self.pending_jump = Some(PendingJump {
                                vref: verse,
                                label,
                                reason: "Matched Scripture quote",
                                heard: trimmed.to_string(),
                            });
                        }
                    }
                }
            }
        }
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
        stt: &mut SttController,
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
            self.handle_keys(&ctx, library, settings, stt, now);
        }

        if !self.active {
            stt.stop();
            return;
        }

        // Resolve stage first so ReadingTracker has the exact current + faded next verse text.
        let mut content = self.resolve(library, &translation_id);
        sync_tracker(&mut self.tracker, &content);

        // Drain live local STT transcripts & download updates.
        let transcripts = stt.poll();
        let mut verse_changed = false;
        let before = self.verse;
        for (text, is_final) in transcripts {
            self.process_transcript(library, settings, &text, is_final, now);
            if self.verse != before {
                verse_changed = true;
                let updated = self.resolve(library, &translation_id);
                sync_tracker(&mut self.tracker, &updated);
                content = updated;
            }
        }
        if verse_changed {
            ctx.request_repaint();
        }
        if stt.is_active() || stt.download.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(60));
        }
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
                stt,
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
                self.roll_dir,
                blackout_t,
                false,
            );

            // Click upper 30% (previous verse) to roll back; lower 70% (active / next verse) to advance.
            let click_rect = Rect::from_min_max(pos2(full.left(), full.top() + 72.0), full.max);
            let stage_resp = ui.interact(click_rect, Id::unique("presenter-stage-click"), Sense::click());
            if stage_resp.clicked()
                && let Some(pt) = stage_resp.interact_pointer_pos()
            {
                if pt.y < full.top() + full.height() * 0.30 {
                    self.step_prev(library, &translation_id, now);
                } else {
                    self.step_next(library, &translation_id, now);
                }
            }

            // Mouse-wheel / trackpad vertical scroll rolls the verse wheel smoothly.
            let scroll_y = ui.input(|i| i.smooth_scroll_delta.y);
            if self.handle_scroll(scroll_y, library, &translation_id, now) {
                ctx.request_repaint();
            }

            // Auto-hiding minimal controls near the top edge.
            self.single_screen_controls(ui, full, library, settings, stt, now, actions);
        }
    }

    fn handle_keys(
        &mut self,
        ctx: &egui::Context,
        library: &Library,
        settings: &Settings,
        stt: &mut SttController,
        now: f64,
    ) {
        let mut exit = false;
        let mut next = false;
        let mut prev = false;
        let mut toggle_blackout = false;
        let mut toggle_preview = false;
        let mut toggle_listen = false;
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
            if i.consume_key(Modifiers::NONE, Key::L) {
                toggle_listen = true;
            }
        });
        if exit {
            stt.stop();
            self.exit(ctx);
        } else {
            if next {
                self.step_next(library, &settings.translation, now);
            }
            if prev {
                self.step_prev(library, &settings.translation, now);
            }
            if toggle_blackout {
                self.blackout = !self.blackout;
            }
            if toggle_preview {
                self.show_next_preview = !self.show_next_preview;
            }
            if toggle_listen {
                self.toggle_listening(ctx, library, settings, stt);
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
        let roll_dir = self.roll_dir;
        let mut proj_scroll_y = 0.0_f32;
        ctx.show_viewport_immediate(ViewportId::from_hash_of("projector"), builder, |ui, _class| {
            let vctx = ui.ctx().clone();
            if vctx.input(|i| i.viewport().close_requested()) {
                close_projector = true;
            }
            proj_scroll_y = vctx.input(|i| i.smooth_scroll_delta.y);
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
            paint_stage(
                ui,
                rect,
                content,
                colors,
                red_letters,
                show_preview,
                transition,
                roll_dir,
                blackout_t,
                false,
            );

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
        if proj_scroll_y.abs() > 0.01 && self.handle_scroll(proj_scroll_y, library, translation_id, now) {
            ctx.request_repaint();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn single_screen_controls(
        &mut self,
        ui: &mut Ui,
        full: Rect,
        library: &Library,
        settings: &mut Settings,
        stt: &mut SttController,
        now: f64,
        actions: &mut Vec<Action>,
    ) {
        let ctx = ui.ctx().clone();
        let p = settings.theme.palette();

        // Always show a compact pending-jump confirmation pill if one is queued.
        if let Some(pending) = self.pending_jump.clone() {
            let pill_w = (full.width() - 48.0).min(520.0);
            let pill_rect = Rect::from_center_size(pos2(full.center().x, full.top() + 92.0), vec2(pill_w, 42.0));
            ui.painter().rect_filled(pill_rect, 21.0, p.surface);
            ui.painter().rect_stroke(pill_rect, 21.0, Stroke::new(1.0, p.accent), egui::StrokeKind::Inside);
            ui.painter().text(
                pos2(pill_rect.left() + 16.0, pill_rect.center().y),
                Align2::LEFT_CENTER,
                format!("{}: {}", pending.reason, pending.label),
                theme::ui_semibold(13.0),
                p.ink,
            );
            let (dr, dresp) = Button::new(Kind::Ghost, "Dismiss").small().show_right(
                ui,
                p,
                pill_rect.right() - 10.0,
                pill_rect.center().y,
                Id::unique("single-pending-dismiss"),
            );
            let (_, jresp) = Button::new(Kind::Primary, &format!("Jump to {}", pending.label))
                .small()
                .show_right(
                    ui,
                    p,
                    dr.left() - 6.0,
                    pill_rect.center().y,
                    Id::unique("single-pending-jump"),
                );
            if jresp.clicked() {
                self.set_verse(pending.vref, now);
                self.pending_jump = None;
                self.rolling_words.clear();
            } else if dresp.clicked() {
                self.pending_jump = None;
            }
        }

        // Subtle bottom-left live mic indicator when actively listening and top bar is hidden.
        let near = ctx.input(|i| i.pointer.hover_pos().is_some_and(|q| q.y < full.top() + 84.0))
            || matches!(stt.status, SttStatus::Error(_))
            || stt.download.is_some();
        if !near && stt.is_active() {
            let dot_pos = pos2(full.left() + 26.0, full.bottom() - 22.0);
            let level = (stt.level() * 3.0).clamp(0.0, 1.0);
            ui.painter().circle_filled(
                dot_pos,
                4.5 + level * 4.5,
                Color32::from_rgb(0xE0, 0x52, 0x4C).gamma_multiply(0.35),
            );
            ui.painter().circle_filled(dot_pos, 4.0, Color32::from_rgb(0xE0, 0x52, 0x4C));
            ui.painter().text(
                pos2(dot_pos.x + 12.0, dot_pos.y),
                Align2::LEFT_CENTER,
                "Listening (L)",
                theme::ui_medium(11.0),
                Color32::from_rgba_unmultiplied(0xF5, 0xF3, 0xEE, 140),
            );
        }

        let alpha = ctx.animate_bool_with_time(
            Id::unique("presenter-controls"),
            near,
            if settings.reduce_motion { 0.0 } else { 0.18 },
        );
        if alpha <= 0.01 {
            return;
        }
        let bar_h = 48.0;
        let bar_w = (full.width() - 48.0).min(880.0);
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

        // Wheel context toggle (prev / next verses around focus)
        let prev_kind = if self.show_next_preview { Kind::Secondary } else { Kind::Ghost };
        let (pr, presp) =
            Button::new(prev_kind, if self.show_next_preview { "Wheel: On" } else { "Wheel: Off" })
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
        x = tr.right() + 8.0;

        // Live Listen (L) toggle
        let listen_label = match &stt.status {
            SttStatus::LoadingModel(_) => "Loading…",
            SttStatus::Listening { .. } => "● Listening (L)",
            _ => "Listen (L)",
        };
        let listen_kind = if stt.is_active() { Kind::Primary } else { Kind::Secondary };
        let (_, lresp) = Button::new(listen_kind, listen_label).small().show_left(
            &mut bar,
            p,
            x,
            cy,
            Id::unique("pres-listen"),
        );
        if lresp.clicked() {
            self.toggle_listening(&ctx, library, settings, stt);
        }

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
            stt.stop();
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
        stt: &mut SttController,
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

        let (npr, prev_resp) = Button::new(
            if self.show_next_preview { Kind::Secondary } else { Kind::Ghost },
            if self.show_next_preview { "Wheel: On" } else { "Wheel: Off" },
        )
        .small()
        .show_left(ui, p, x, cy, Id::unique("op-next-preview"));
        if prev_resp.clicked() {
            self.show_next_preview = !self.show_next_preview;
        }
        x = npr.right() + 6.0;

        let listen_label = match &stt.status {
            SttStatus::LoadingModel(_) => "Loading…",
            SttStatus::Listening { .. } => "● Listening (L)",
            _ => "Listen (L)",
        };
        let (_, lresp) = Button::new(
            if stt.is_active() { Kind::Primary } else { Kind::Secondary },
            listen_label,
        )
        .small()
        .show_left(ui, p, x, cy, Id::unique("op-listen"));
        if lresp.clicked() {
            self.toggle_listening(&ctx, library, settings, stt);
        }

        // Right-aligned operator controls.
        let mut rx = top_rect.right() - 16.0;
        let (er, eresp) =
            Button::new(Kind::Secondary, "Exit").small().show_right(ui, p, rx, cy, Id::unique("op-exit"));
        if eresp.clicked() {
            stt.stop();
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

        // Left: 16:9 Stage Preview Monitor + Quick Reference Jump + Live Speech & Tracking Card.
        let pad = 20.0;
        let status_h = 128.0;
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
            self.roll_dir,
            blackout_t,
            true,
        );
        let mon_resp = ui.interact(mon_rect, Id::unique("op-monitor-wheel"), Sense::click());
        if mon_resp.clicked()
            && let Some(pt) = mon_resp.interact_pointer_pos()
        {
            if pt.y < mon_rect.top() + mon_rect.height() * 0.30 {
                self.step_prev(library, &settings.translation, now);
            } else {
                self.step_next(library, &settings.translation, now);
            }
        }
        if mon_resp.hovered() {
            let scroll_y = ui.input(|i| i.smooth_scroll_delta.y);
            if self.handle_scroll(scroll_y, library, &settings.translation, now) {
                ctx.request_repaint();
            }
        }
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

        // Live Speech-to-Text & Auto-Advance Console Card.
        let stt_rect = Rect::from_min_size(
            pos2(mon_rect.left(), jump_rect.bottom() + 12.0),
            vec2(mon_rect.width(), (left_area.bottom() - (jump_rect.bottom() + 12.0) - 12.0).max(108.0)),
        );
        self.show_stt_console_card(ui, p, stt_rect, library, settings, stt, now);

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
                                let target = VerseRef::new(cur_ch.book(), cur_ch.chapter(), *num);
                                let dir = if *num >= self.verse.verse { 1.0 } else { -1.0 };
                                self.set_verse_dir(target, dir, now);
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

    #[allow(clippy::too_many_arguments)]
    fn show_stt_console_card(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        rect: Rect,
        library: &Library,
        settings: &mut Settings,
        stt: &mut SttController,
        now: f64,
    ) {
        let ctx = ui.ctx().clone();
        ui.painter().rect_filled(rect, 10.0, p.paper);
        ui.painter().rect_stroke(rect, 10.0, Stroke::new(1.0, p.border), egui::StrokeKind::Inside);

        let left = rect.left() + 14.0;
        let right = rect.right() - 14.0;
        let row1_y = rect.top() + 20.0;

        let (badge_kind, badge_text, status_detail) = match &stt.status {
            SttStatus::Listening { model, device, using_silero } => (
                widgets::BadgeKind::Success,
                "LISTENING",
                format!(
                    "{} · {} · {}",
                    model.short_label(),
                    device,
                    if *using_silero { "Silero VAD" } else { "Energy VAD" }
                ),
            ),
            SttStatus::LoadingModel(m) => (
                widgets::BadgeKind::Accent,
                "LOADING",
                format!("Loading {} ONNX model locally…", m.short_label()),
            ),
            SttStatus::Error(msg) => (widgets::BadgeKind::Neutral, "MIC / MODEL", msg.clone()),
            SttStatus::Idle => {
                if let Some(installed) = models::first_installed(library.data_dir(), settings.stt_model) {
                    (
                        widgets::BadgeKind::Neutral,
                        "SPEECH IDLE",
                        format!("{} ready (100% local) · press L to listen", installed.short_label()),
                    )
                } else {
                    (
                        widgets::BadgeKind::Neutral,
                        "NO MODEL",
                        "Download a local speech model below (runs offline on CPU)".into(),
                    )
                }
            }
        };

        let b_rect = widgets::badge(ui.painter(), p, left, row1_y, badge_kind, badge_text);
        let mut rx = right;
        let (lock_r, lock_resp) = Button::new(
            if self.advance_locked || !settings.stt_auto_advance { Kind::Ghost } else { Kind::Secondary },
            if !settings.stt_auto_advance {
                "Auto-Advance: Off"
            } else if self.advance_locked {
                "Advance: Locked"
            } else {
                "Auto-Advance: On"
            },
        )
        .small()
        .show_right(ui, p, rx, row1_y, Id::unique("op-stt-lock"));
        if lock_resp.clicked() {
            if !settings.stt_auto_advance {
                settings.stt_auto_advance = true;
                self.advance_locked = false;
            } else {
                self.advance_locked = !self.advance_locked;
            }
        }
        rx = lock_r.left() - 6.0;

        let (jump_r, jump_resp) = Button::new(
            if settings.stt_auto_jump { Kind::Secondary } else { Kind::Ghost },
            if settings.stt_auto_jump { "Auto-Jump: On" } else { "Auto-Jump: Confirm" },
        )
        .small()
        .show_right(ui, p, rx, row1_y, Id::unique("op-stt-jump-mode"));
        if jump_resp.clicked() {
            settings.stt_auto_jump = !settings.stt_auto_jump;
        }
        let max_detail_w = (jump_r.left() - (b_rect.right() + 10.0) - 8.0).max(40.0);
        let detail_elided = crate::pages::elide(ui.painter(), &status_detail, &text::SMALL.font(), max_detail_w);
        ui.painter().text(
            pos2(b_rect.right() + 10.0, row1_y),
            Align2::LEFT_CENTER,
            detail_elided,
            text::SMALL.font(),
            p.ink_2,
        );

        let row2_y = rect.top() + 46.0;

        // Live download progress bar.
        if let Some(dl) = &stt.download {
            let summary = dl.summary();
            ui.painter().text(pos2(left, row2_y), Align2::LEFT_TOP, summary, text::SMALL.font(), p.ink);
            let bar = Rect::from_min_size(pos2(left, row2_y + 20.0), vec2((right - left).max(80.0), 6.0));
            ui.painter().rect_filled(bar, 3.0, p.fill);
            let frac = dl.fraction().unwrap_or(((now * 0.6) as f32).sin().abs());
            let fill = Rect::from_min_size(bar.min, vec2(bar.width() * frac, bar.height()));
            ui.painter().rect_filled(fill, 3.0, p.accent);
            return;
        }

        // Inline 1-click model download when no speech model is installed yet.
        if models::first_installed(library.data_dir(), settings.stt_model).is_none() {
            let (p_rect, p_resp) =
                Button::new(Kind::Primary, "Download Parakeet v3 (~464 MB · Best Accents)")
                    .small()
                    .show_left(ui, p, left, row2_y + 14.0, Id::unique("op-dl-parakeet"));
            if p_resp.clicked() {
                settings.stt_model = SttModelId::ParakeetV3Int8;
                let wake_ctx = ctx.clone();
                stt.start_download(library.data_dir().to_path_buf(), SttModelId::ParakeetV3Int8, move || {
                    wake_ctx.request_repaint()
                });
            }
            let (_, m_resp) = Button::new(Kind::Secondary, "Download Moonshine Tiny (~60 MB)")
                .small()
                .show_left(ui, p, p_rect.right() + 8.0, row2_y + 14.0, Id::unique("op-dl-moonshine"));
            if m_resp.clicked() {
                settings.stt_model = SttModelId::MoonshineTiny;
                let wake_ctx = ctx.clone();
                stt.start_download(library.data_dir().to_path_buf(), SttModelId::MoonshineTiny, move || {
                    wake_ctx.request_repaint()
                });
            }
            if let Some(notice) = &stt.last_download_notice {
                ui.painter().text(
                    pos2(left, row2_y + 38.0),
                    Align2::LEFT_TOP,
                    notice,
                    text::SMALL.font(),
                    p.ink_3,
                );
            }
            return;
        }

        // Pending confirmation banner when Auto-Jump is in Confirm mode (or lower-confidence quote).
        if let Some(pending) = self.pending_jump.clone() {
            let banner = Rect::from_min_size(pos2(left, row2_y), vec2((right - left).max(120.0), 36.0));
            ui.painter().rect_filled(banner, 8.0, p.accent_soft);
            ui.painter().rect_stroke(banner, 8.0, Stroke::new(1.0, p.accent), egui::StrokeKind::Inside);
            ui.painter().text(
                pos2(banner.left() + 10.0, banner.center().y),
                Align2::LEFT_CENTER,
                format!("{}: {}", pending.reason, pending.label),
                theme::ui_semibold(12.5),
                p.ink,
            );
            let (dr, dresp) = Button::new(Kind::Ghost, "Dismiss").small().show_right(
                ui,
                p,
                banner.right() - 8.0,
                banner.center().y,
                Id::unique("op-pending-dismiss"),
            );
            let (_, jresp) = Button::new(Kind::Primary, &format!("Jump to {}", pending.label))
                .small()
                .show_right(
                    ui,
                    p,
                    dr.left() - 6.0,
                    banner.center().y,
                    Id::unique("op-pending-jump"),
                );
            if jresp.clicked() {
                self.set_verse(pending.vref, now);
                self.pending_jump = None;
                self.rolling_words.clear();
            } else if dresp.clicked() {
                self.pending_jump = None;
            }
            return;
        }

        // Live audio level meter + active verse reading progress + heard transcript line.
        let meter_w = 88.0;
        let meter_rect = Rect::from_min_size(pos2(left, row2_y + 5.0), vec2(meter_w, 6.0));
        ui.painter().rect_filled(meter_rect, 3.0, p.fill);
        let level = (stt.level() * 3.5).clamp(0.0, 1.0);
        if level > 0.01 {
            let fill = Rect::from_min_size(meter_rect.min, vec2(meter_rect.width() * level, 6.0));
            ui.painter().rect_filled(fill, 3.0, p.accent);
        }

        let prog = self.tracker.progress();
        let prog_label = format!(
            "Verse tracking: {:.0}%{}",
            prog * 100.0,
            if self.tracker.is_armed() { " · armed for next verse" } else { "" }
        );
        ui.painter().text(
            pos2(meter_rect.right() + 12.0, row2_y + 8.0),
            Align2::LEFT_CENTER,
            prog_label,
            text::SMALL.font(),
            p.ink_2,
        );

        let transcript_line = if !self.last_transcript.is_empty() {
            format!("Heard: \"{}\"", self.last_transcript)
        } else if let Some(s) = &self.live_status {
            s.clone()
        } else {
            "Shortcuts: L Listen · Scroll / Space / → Next · ← Prev · B Blank · P Wheel · Esc Exit".into()
        };
        let line_elided = crate::pages::elide(
            ui.painter(),
            &transcript_line,
            &text::SMALL.font(),
            (right - left).max(80.0),
        );
        ui.painter().text(
            pos2(left, row2_y + 26.0),
            Align2::LEFT_TOP,
            line_elided,
            text::SMALL.font(),
            p.ink_3,
        );
    }
}

fn sync_tracker(tracker: &mut ReadingTracker, content: &StageContent) {
    if let StageContent::Ready { current, next, .. } = content {
        let cur_text = current
            .translation
            .find(current.vref)
            .map(|v| v.plain_text())
            .unwrap_or_default();
        let (next_ref, next_text) = match next {
            Some(n) => (Some(n.vref), n.translation.find(n.vref).map(|v| v.plain_text())),
            None => (None, None),
        };
        tracker.sync_verses(current.vref, &cur_text, next_ref, next_text.as_deref());
    }
}

fn local_index_translation(library: &Library, active_id: &str) -> Option<Arc<Translation>> {
    if let Some(entry) = library.get(active_id)
        && !matches!(entry.kind, EntryKind::Online(_))
        && let Ok(t) = library.load(active_id)
    {
        return Some(t);
    }
    for fallback in ["web", "kjv", "bsb"] {
        if let Ok(t) = library.load(fallback) {
            return Some(t);
        }
    }
    None
}

fn format_vref(vref: VerseRef) -> String {
    format!("{} {}:{}", vref.book.ref_name(), vref.chapter, vref.verse)
}

/// Paints the projection stage into `rect` as a centered vertical focus wheel
/// (inspired by the iOS Clock picker):
/// - Minimal centered reference & translation header at top
/// - Dead-center active verse in crisp focus, flanked by softly faded previous (above) and
///   next (below) verses — no divider lines or "NEXT" labels
/// - Soft top & bottom cylindrical edge fade masks
/// - Subtle copyright attribution footer
#[allow(clippy::too_many_arguments)]
fn paint_stage(
    ui: &mut Ui,
    rect: Rect,
    content: &StageContent,
    colors: StageColors,
    red_letters: bool,
    show_wheel_context: bool,
    transition: f32,
    roll_dir: f32,
    blackout_t: f32,
    is_monitor_preview: bool,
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
        StageContent::Error { reference_label, message } => {
            painter.text(
                pos2(cx, rect.center().y - 16.0 * scale),
                Align2::CENTER_CENTER,
                reference_label,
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

            // 1. Minimal centered reference + translation badge at top.
            let header_y = rect.top() + h * 0.058;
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
            let header_g = painter.layout_job(header_job);
            // Note: egui lays out `Align::Center` galleys centered around x = 0.0,
            // so painting at `cx` places every line mathematically dead-center!
            painter.galley(pos2(cx, header_y - header_g.size().y * 0.5), header_g, colors.accent);

            // 2. Centered iOS-Clock-Wheel Focus Viewport.
            let wheel_top = rect.top() + h * 0.105;
            let wheel_bottom = rect.bottom() - h * 0.060;
            let wheel_h = (wheel_bottom - wheel_top).max(80.0);
            let center_y = (wheel_top + wheel_bottom) * 0.50;
            let wheel_rect = Rect::from_min_max(pos2(rect.left(), wheel_top), pos2(rect.right(), wheel_bottom));
            let wheel_painter = painter.with_clip_rect(wheel_rect);

            let gap_y = (32.0 * scale).clamp(14.0, 52.0);
            let roll_px = (1.0 - transition) * (gap_y + 44.0 * scale) * roll_dir;

            // Active (focused) verse — dead-center horizontally & vertically.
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
                let active_h = active_galley.size().y;
                let active_top = center_y - active_h * 0.5 + roll_px;
                let active_bottom = active_top + active_h;

                wheel_painter.galley(pos2(cx, active_top), active_galley, colors.ink);

                // Unfocused wheel context: previous verse directly above, next verse directly below.
                // No divider lines and no "PREV"/"NEXT" labels — pure focus depth & opacity.
                if show_wheel_context {
                    // Previous verse (receding gently upward above the focused verse).
                    if let Some(prev_v) = prev
                        && let Some(prev_view) = prev_v.translation.verse_view(prev_v.global_index)
                    {
                        let prev_pt = (active_pt * 0.64).clamp(10.5 * scale, 32.0 * scale);
                        let prev_colors = StageColors {
                            ink: blend_color(colors.bg, colors.ink, 0.28),
                            red_letter: blend_color(colors.bg, colors.red_letter, 0.28),
                            ..colors
                        };
                        let prev_job = build_verse_job(
                            &prev_view,
                            prev_pt,
                            content_w * 0.84,
                            prev_colors,
                            red_letters,
                            1.0,
                            None,
                        );
                        let prev_galley = wheel_painter.layout_job(prev_job);
                        let prev_top = active_top - gap_y - prev_galley.size().y;
                        wheel_painter.galley(pos2(cx, prev_top), prev_galley, prev_colors.ink);
                    }

                    // Next verse (curving cleanly in below the focused verse so speaker can read straight into it).
                    if let Some(next_v) = next
                        && let Some(next_view) = next_v.translation.verse_view(next_v.global_index)
                    {
                        let next_pt = (active_pt * 0.68).clamp(10.5 * scale, 34.0 * scale);
                        let next_colors = StageColors {
                            ink: blend_color(colors.bg, colors.ink, 0.38),
                            red_letter: blend_color(colors.bg, colors.red_letter, 0.38),
                            ..colors
                        };
                        let next_job = build_verse_job(
                            &next_view,
                            next_pt,
                            content_w * 0.86,
                            next_colors,
                            red_letters,
                            1.0,
                            None,
                        );
                        let next_galley = wheel_painter.layout_job(next_job);
                        let next_top = active_bottom + gap_y;
                        wheel_painter.galley(pos2(cx, next_top), next_galley, next_colors.ink);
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

/// Resolves the previous, active, and next verses (across chapter/book boundaries) with online prefetch.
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
    fn resolve_stage_supplies_prev_and_next_verses_across_chapter_rollover() {
        let lib = test_library();
        let jn3_36 = VerseRef::new(BookId(42), 3, 36);
        let stage = resolve_stage(&lib, "kjv", jn3_36);
        let StageContent::Ready { prev, current, next } = stage else {
            panic!("expected ready stage for bundled KJV");
        };
        assert_eq!(current.vref, jn3_36);
        assert_eq!(current.reference_label, "John 3:36");
        assert_eq!(current.translation_abbrev, "KJV");
        let prev = prev.expect("John 3:35 should be resolved as previous wheel verse");
        assert_eq!(prev.vref, VerseRef::new(BookId(42), 3, 35));
        assert_eq!(prev.reference_label, "John 3:35");
        let next = next.expect("John 4:1 should be resolved as next wheel verse");
        assert_eq!(next.vref, VerseRef::new(BookId(42), 4, 1));
        assert_eq!(next.reference_label, "John 4:1");

        // Chapter start rollover: John 4:1 should resolve John 3:36 as its previous wheel verse.
        let jn4_1 = VerseRef::new(BookId(42), 4, 1);
        let stage4 = resolve_stage(&lib, "kjv", jn4_1);
        let StageContent::Ready { prev: prev4, current: cur4, next: next4 } = stage4 else {
            panic!("expected ready stage for John 4:1");
        };
        assert_eq!(cur4.vref, jn4_1);
        assert_eq!(prev4.expect("John 3:36 prev").vref, jn3_36);
        assert_eq!(next4.expect("John 4:2 next").vref, VerseRef::new(BookId(42), 4, 2));

        // Genesis 1:1 has no previous verse; Revelation 22:21 has no next verse.
        let StageContent::Ready { prev: gen_prev, next: gen_next, .. } =
            resolve_stage(&lib, "kjv", VerseRef::new(BookId(0), 1, 1))
        else {
            panic!("expected ready stage for Genesis 1:1");
        };
        assert!(gen_prev.is_none());
        assert_eq!(gen_next.expect("Gen 1:2").vref, VerseRef::new(BookId(0), 1, 2));
    }

    #[test]
    fn scroll_wheel_detent_rolls_forward_and_backward_with_direction() {
        let lib = test_library();
        let mut p = Presenter::default();
        assert_eq!(p.verse, VerseRef::new(BookId(42), 3, 16));

        // Small trackpad jitter below detent should not step.
        assert!(!p.handle_scroll(-10.0, &lib, "kjv", 1.0));
        assert_eq!(p.verse, VerseRef::new(BookId(42), 3, 16));

        // Scrolling down (negative delta_y) crosses detent -> advances to 3:17 with roll_dir > 0.
        assert!(p.handle_scroll(-30.0, &lib, "kjv", 1.05));
        assert_eq!(p.verse, VerseRef::new(BookId(42), 3, 17));
        assert!(p.roll_dir > 0.0);

        // Immediate extra delta inside cooldown is paced and doesn't double-skip.
        assert!(!p.handle_scroll(-40.0, &lib, "kjv", 1.08));
        assert_eq!(p.verse, VerseRef::new(BookId(42), 3, 17));

        // Scrolling up (positive delta_y) after cooldown -> steps back to 3:16 with roll_dir < 0.
        assert!(p.handle_scroll(38.0, &lib, "kjv", 1.30));
        assert_eq!(p.verse, VerseRef::new(BookId(42), 3, 16));
        assert!(p.roll_dir < 0.0);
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

    #[test]
    fn presenter_speech_jump_confirm_and_live_auto_advance() {
        let lib = test_library();
        let mut settings = Settings::default();
        settings.translation = "kjv".into();
        settings.stt_auto_jump = true;
        settings.stt_auto_advance = true;

        let mut p = Presenter::default();
        // 1. Spoken accented reference jumps immediately when auto-jump is on.
        p.process_transcript(&lib, &settings, "let us open to salm twenty three verse one", true, 1.0);
        assert_eq!(p.verse, VerseRef::new(BookId(18), 23, 1));

        // 2. Speaker reads the first half of Psalm 23:1 -> stays on 23:1 while tracking progress.
        p.process_transcript(&lib, &settings, "the lord is my shepherd", false, 2.0);
        assert_eq!(p.verse, VerseRef::new(BookId(18), 23, 1));
        assert!(p.tracker.progress() > 0.4);

        // Speaker finishes 23:1 and starts reading the faded preview of 23:2 -> seamlessly advances to 23:2!
        p.process_transcript(&lib, &settings, "i shall not want he maketh me to lie down", false, 3.5);
        assert_eq!(p.verse, VerseRef::new(BookId(18), 23, 2));

        // 3. When auto-jump is off (Confirm mode), a spoken reference queues a PendingJump banner instead of jumping.
        settings.stt_auto_jump = false;
        p.process_transcript(&lib, &settings, "turn to romans chapter eight verse twenty eight", true, 6.0);
        assert_eq!(p.verse, VerseRef::new(BookId(18), 23, 2));
        let pending = p.pending_jump.as_ref().expect("expected confirmation banner");
        assert_eq!(pending.vref, VerseRef::new(BookId(44), 8, 28));
    }
}
