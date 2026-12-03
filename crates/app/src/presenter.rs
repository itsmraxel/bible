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

use std::collections::HashMap;
use std::sync::Arc;

use bible_core::books::{BOOKS, BookId, FIRST_NT_BOOK};
use bible_core::library::{Chapter, EntryKind, Library};
use bible_core::model::{MarkKind, Style, Translation, VerseView};
use bible_core::search::{Query, Scope};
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
use crate::semantic::{self, SemanticController};
use crate::sermon;
use crate::stt::SttController;
use crate::stt::audio::AudioSourceMode;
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

/// Ranked verse suggestion shown live in the Operator Console Search & Suggestions panel.
#[derive(Debug, Clone)]
pub struct VoiceSuggestion {
    pub vref: VerseRef,
    pub label: String,
    pub snippet: String,
    pub score: f32,
    pub source: &'static str,
}

/// 6-second recovery banner shown right after a Tier-1 automatic paraphrase projection so an
/// operator (or solo preacher) can press `Z` to undo or `2` / `3` to switch to an alternate pick.
#[derive(Debug, Clone)]
pub struct AutoRecovery {
    pub previous_verse: VerseRef,
    pub projected_label: String,
    pub alternates: Vec<VoiceSuggestion>,
    pub expires_at: f64,
}

/// Active tab in the Operator Console right-hand desk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum OperatorTab {
    #[default]
    Chapter,
    Search,
    Service,
}

/// Automation level for paraphrased / semantic Scripture projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ParaphraseMode {
    /// Auto-project clear winners & scripture-cued paraphrases; show Top-3 quick-pick bar on close ties.
    #[default]
    AutoSmart,
    /// Never auto-project paraphrases; always surface Top-3 quick-picks for 1-click / 1-2-3 confirmation.
    ConfirmOnly,
    /// More eager auto-projection for solo preachers presenting without an operator.
    SoloHandsFree,
}

impl ParaphraseMode {
    pub const ALL: [ParaphraseMode; 3] = [
        ParaphraseMode::AutoSmart,
        ParaphraseMode::ConfirmOnly,
        ParaphraseMode::SoloHandsFree,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ParaphraseMode::AutoSmart => "Auto (Smart)",
            ParaphraseMode::ConfirmOnly => "Confirm Only",
            ParaphraseMode::SoloHandsFree => "Solo / Hands-Free",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            ParaphraseMode::AutoSmart => "Paraphrase: Auto",
            ParaphraseMode::ConfirmOnly => "Paraphrase: Confirm",
            ParaphraseMode::SoloHandsFree => "Paraphrase: Solo",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            ParaphraseMode::AutoSmart => {
                "Auto-projects clear or cued matches; shows [1][2][3] on ties"
            }
            ParaphraseMode::ConfirmOnly => {
                "Always shows [1][2][3] quick-picks before projecting"
            }
            ParaphraseMode::SoloHandsFree => {
                "Lower threshold for solo presenters without an operator"
            }
        }
    }

    pub fn next(self) -> Self {
        match self {
            ParaphraseMode::AutoSmart => ParaphraseMode::SoloHandsFree,
            ParaphraseMode::SoloHandsFree => ParaphraseMode::ConfirmOnly,
            ParaphraseMode::ConfirmOnly => ParaphraseMode::AutoSmart,
        }
    }
}

/// Deduplication key for voice navigation/control commands across interim + final STT chunks.
#[derive(Debug, Clone, PartialEq, Eq)]
enum VoiceCommandKey {
    NextVerse,
    PrevVerse,
    PreviousPassage,
    MainText,
    ReturnToBook(BookId),
    ChapterStart,
    HoldVerse,
    ResumeReading,
    BlankScreen(bool),
    SwitchTranslation(String),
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
    /// Active tab in the Operator Console right panel.
    operator_tab: OperatorTab,
    /// Inline Book -> Chapter picker open state in the Chapter tab.
    picker_open: bool,
    /// Book currently selected inside the inline chapter grid picker.
    picker_book: Option<BookId>,
    /// Type-to-filter box for the inline 66-book picker.
    picker_filter: String,
    /// Live keyword/phrase search box inside the Operator Search tab.
    search_input: String,
    /// Live ranked verse suggestions surfaced from speech / paraphrase detection.
    pub voice_suggestions: Vec<VoiceSuggestion>,
    /// Pinned Main Sermon Text for 1-click or spoken return ("back to our main text").
    pub main_text: Option<VerseRef>,
    /// Recent passage history stack (non-adjacent jumps / chapter switches), newest last.
    pub verse_history: Vec<VerseRef>,
    /// Pre-service / sermon cue list (also pre-warmable into YouVersion's local cache).
    pub service_queue: Vec<VerseRef>,
    /// Input box for adding passages to the Service Queue.
    service_input: String,
    /// Status notice shown after clicking "Preload Cache" in the Service tab.
    preload_notice: Option<String>,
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
    /// Tracks the last `(verse, translation)` logged into an active sermon recording so each
    /// projected passage is recorded cleanly once.
    last_logged_verse: Option<(VerseRef, String)>,
    /// Last verse visited in each Bible book so "back to Luke" / "back to Matthew" always
    /// returns to the exact verse being read in that book (even after history pops).
    book_last_verse: HashMap<BookId, VerseRef>,
    /// Preserves the passage just left during a "go back" so saying "go back" again toggles
    /// smoothly between two correlated passages (e.g. Matthew 7 <-> Luke 5).
    correlation_swap: Option<VerseRef>,
    /// Tracks a voice command already executed on an interim transcript so the matching final
    /// transcript for the same utterance does NOT double-execute (fixing 2-verse skips!).
    interim_cmd_fired: Option<(VoiceCommandKey, f64)>,
    /// Short anti-bounce guard for back-to-back identical voice commands.
    last_cmd_fired: Option<(VoiceCommandKey, f64)>,
    /// Tier-2 medium-confidence / ambiguous paraphrase picks shown inline in Operator Console
    /// with 1-click and `1` / `2` / `3` keyboard shortcuts.
    pub quick_picks: Vec<VoiceSuggestion>,
    /// Timestamp when `quick_picks` was last updated.
    quick_picks_at: f64,
    /// Cooldown for Tier-1 automatic paraphrase projections so stage never ping-pongs.
    last_paraphrase_jump: Option<(VerseRef, f64)>,
    /// 6-second undo + alternate pick recovery state after a Tier-1 auto-paraphrase projection.
    pub auto_recovery: Option<AutoRecovery>,
    /// Chapter currently being browsed/previewed in the Operator Chapter tab without changing
    /// the live projected verse on stage (Browse-before-Live).
    pub browse_chapter: Option<ChapterIdx>,
    /// Last active verse we auto-scrolled the Operator Chapter cue list to.
    last_scrolled_verse: Option<VerseRef>,
    /// One-shot focus request for the Operator Console Quick Jump field (`/` shortcut).
    focus_jump_requested: bool,
    /// Confirmation modal open before exiting an active recording or live dual-screen projector.
    pub confirm_exit_open: bool,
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
            verse: VerseRef::new(BookId(42), 3, 16), // John 3:16 default
            jump_input: String::new(),
            operator_tab: OperatorTab::Chapter,
            picker_open: false,
            picker_book: None,
            picker_filter: String::new(),
            search_input: String::new(),
            voice_suggestions: Vec::new(),
            main_text: None,
            verse_history: Vec::new(),
            service_queue: Vec::new(),
            service_input: String::new(),
            preload_notice: None,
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
            last_logged_verse: None,
            book_last_verse: HashMap::new(),
            correlation_swap: None,
            interim_cmd_fired: None,
            last_cmd_fired: None,
            quick_picks: Vec::new(),
            quick_picks_at: 0.0,
            last_paraphrase_jump: None,
            auto_recovery: None,
            browse_chapter: None,
            last_scrolled_verse: None,
            focus_jump_requested: false,
            confirm_exit_open: false,
        }
    }
}

impl Presenter {
    /// Hydrates Presentation Mode's persisted Main Sermon Text and Service Playlist from `settings`.
    pub fn from_settings(settings: &Settings) -> Self {
        let mut me = Self::default();
        me.main_text = settings.presenter_main_text.and_then(|v| v.to_verse_ref());
        me.service_queue = settings
            .presenter_service_queue
            .iter()
            .filter_map(|v| v.to_verse_ref())
            .collect();
        me
    }

    /// Syncs mutable Main Sermon Text and Service Playlist back into `settings` for persistence.
    pub fn sync_to_settings(&self, settings: &mut Settings) {
        let saved_main = self.main_text.map(crate::app::SavedVerse::from);
        if settings.presenter_main_text != saved_main {
            settings.presenter_main_text = saved_main;
        }
        let saved_queue: Vec<crate::app::SavedVerse> =
            self.service_queue.iter().copied().map(crate::app::SavedVerse::from).collect();
        if settings.presenter_service_queue != saved_queue {
            settings.presenter_service_queue = saved_queue;
        }
    }

    /// Enters presentation mode starting at `verse` (single-screen mode).
    pub fn enter(&mut self, ctx: &egui::Context, verse: VerseRef) {
        self.enter_mode(ctx, verse, false);
    }

    /// Enters presentation mode in either Dual-Screen Operator + Projector (`projector_window = true`)
    /// or Single-Screen Stage mode (`projector_window = false`).
    pub fn enter_mode(&mut self, ctx: &egui::Context, verse: VerseRef, projector_window: bool) {
        self.active = true;
        self.projector_window = projector_window;
        self.blackout = false;
        self.set_verse(verse, ctx.input(|i| i.time));
        if !self.projector_window && !crate::offscreen() {
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(true));
            self.entered_fullscreen = true;
        }
    }

    /// Handles submitting the Operator Console Quick Jump field:
    /// - Valid Scripture reference -> jumps live immediately and returns `true`.
    /// - Non-reference text (keywords, paraphrase, or typo) -> smoothly falls back to the
    ///   Operator Search tab populated with the query so Enter is never a silent dead-end.
    pub fn submit_jump_input(&mut self, now: f64) -> bool {
        let trimmed = self.jump_input.trim().to_string();
        if trimmed.is_empty() {
            return false;
        }
        if let Some(parsed) = bible_core::reference::parse(&trimmed) {
            let target = VerseRef::new(parsed.book, parsed.chapter, parsed.verse.unwrap_or(1));
            self.set_verse(target, now);
            self.jump_input.clear();
            return true;
        }
        self.search_input = trimmed.clone();
        self.operator_tab = OperatorTab::Search;
        self.jump_input.clear();
        self.live_status = Some(format!("Searching \"{trimmed}\"…"));
        false
    }

    /// Exits presentation mode and restores windowed state if we entered fullscreen.
    pub fn exit(&mut self, ctx: &egui::Context) {
        self.active = false;
        self.projector_window = false;
        self.projector_fullscreen = false;
        self.confirm_exit_open = false;
        self.browse_chapter = None;
        self.picker_open = false;
        self.picker_book = None;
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
            if self.anim_verse.is_none() {
                self.anim_verse = Some(self.verse);
            }
            self.book_last_verse.insert(self.verse.book, self.verse);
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
        self.set_verse_internal(verse, 0.45, now, true);
    }

    fn set_verse_dir(&mut self, verse: VerseRef, dir: f32, now: f64) {
        self.set_verse_internal(verse, dir, now, true);
    }

    fn set_verse_internal(&mut self, verse: VerseRef, dir: f32, now: f64, record_history: bool) {
        if self.anim_verse != Some(verse) {
            let prev = self.verse;
            let had_live_verse = self.anim_verse.is_some();
            let same_chapter = prev.book == verse.book && prev.chapter == verse.chapter;
            let far_jump = !same_chapter || prev.verse.abs_diff(verse.verse) > 2;
            if had_live_verse {
                self.book_last_verse.insert(prev.book, prev);
            }
            if record_history && had_live_verse && prev != verse && far_jump {
                if self.verse_history.last() != Some(&prev) {
                    self.verse_history.push(prev);
                    if self.verse_history.len() > 32 {
                        self.verse_history.remove(0);
                    }
                }
                self.correlation_swap = None;
            }
            self.verse = verse;
            self.anim_verse = Some(verse);
            self.book_last_verse.insert(verse.book, verse);
            self.anim_since = now;
            self.roll_dir = dir;
            self.verse_anim = Spring::new(0.0);
            self.browse_chapter = None;
        }
    }

    /// Selects an Operator Console right-desk tab by name (`chapter`, `search`, `service`).
    pub fn set_operator_tab(&mut self, name: &str) {
        self.operator_tab = match name {
            "search" => OperatorTab::Search,
            "service" => OperatorTab::Service,
            _ => OperatorTab::Chapter,
        };
    }

    /// Pins the currently projected verse as the sermon's Main Text anchor.
    pub fn pin_main_text(&mut self) {
        self.main_text = Some(self.verse);
    }

    /// Jumps back to the pinned Main Sermon Text (if one is set).
    pub fn return_to_main_text(&mut self, now: f64) -> bool {
        if let Some(target) = self.main_text {
            self.set_verse_internal(target, -0.6, now, true);
            true
        } else {
            false
        }
    }

    /// Returns to the most recent passage on the history stack, preserving the passage we just
    /// left in `correlation_swap` so saying "go back" again toggles smoothly between two passages
    /// (e.g. Matthew 7 <-> Luke 5 correlation).
    pub fn go_back_history(&mut self, now: f64) -> bool {
        let leaving = self.verse;
        while let Some(prev) = self.verse_history.pop() {
            if prev != leaving {
                self.book_last_verse.insert(leaving.book, leaving);
                self.correlation_swap = Some(leaving);
                self.set_verse_internal(prev, -1.0, now, false);
                return true;
            }
        }
        if let Some(swap) = self.correlation_swap.take()
            && swap != leaving
        {
            self.book_last_verse.insert(leaving.book, leaving);
            self.correlation_swap = Some(leaving);
            self.set_verse_internal(swap, -0.8, now, false);
            return true;
        }
        false
    }

    /// Smart voice "back" / "go back" / "let's go back":
    /// 1. Returns to the previous passage in history (or toggles with the correlated passage).
    /// 2. If the speaker hasn't jumped between passages yet, falls back cleanly to stepping one
    ///    verse backward (`step_prev`) instead of staying stuck.
    pub fn smart_go_back(&mut self, library: &Library, translation_id: &str, now: f64) -> bool {
        if self.go_back_history(now) {
            return true;
        }
        self.step_prev(library, translation_id, now)
    }

    /// Returns the verse that `← Back` / `Z` will return to (newest history entry or correlation swap).
    pub fn back_target(&self) -> Option<VerseRef> {
        if let Some(&prev) = self.verse_history.iter().rev().find(|&&v| v != self.verse) {
            return Some(prev);
        }
        self.correlation_swap.filter(|&v| v != self.verse)
    }

    /// Undoes a recent Tier-1 automatic paraphrase projection (restoring the verse that was on stage).
    pub fn undo_auto_paraphrase(&mut self, now: f64) -> bool {
        if let Some(rec) = self.auto_recovery.take() {
            self.set_verse_internal(rec.previous_verse, -0.8, now, false);
            self.live_status = Some(format!("Undid auto-jump → {}", format_vref(rec.previous_verse)));
            true
        } else {
            false
        }
    }

    /// Switches from a recent Tier-1 auto-paraphrase projection to alternate pick `alt_idx`
    /// (`0` = `[2]` alternate, `1` = `[3]` alternate).
    pub fn select_recovery_alternate(&mut self, alt_idx: usize, now: f64) -> bool {
        let Some(pick) = self.auto_recovery.as_ref().and_then(|r| r.alternates.get(alt_idx)).cloned() else {
            return false;
        };
        self.auto_recovery = None;
        self.set_verse_internal(pick.vref, 0.45, now, false);
        self.last_spoken_jump = Some((pick.vref, now));
        self.last_paraphrase_jump = Some((pick.vref, now));
        self.live_status = Some(format!("Switched → {}", pick.label));
        true
    }

    /// Layered `Esc` handler: dismisses transient overlays before ever asking to exit a live
    /// projector session or active sermon recording. Returns `true` only when safe to exit immediately.
    pub fn handle_escape_layer(&mut self, is_recording: bool) -> bool {
        if self.confirm_exit_open {
            self.confirm_exit_open = false;
            return false;
        }
        if self.picker_open {
            self.picker_open = false;
            self.picker_book = None;
            return false;
        }
        if self.browse_chapter.is_some() {
            self.browse_chapter = None;
            return false;
        }
        if !self.quick_picks.is_empty() || self.pending_jump.is_some() || self.auto_recovery.is_some() {
            self.quick_picks.clear();
            self.pending_jump = None;
            self.auto_recovery = None;
            return false;
        }
        if is_recording || self.projector_window {
            self.confirm_exit_open = true;
            return false;
        }
        true
    }

    /// Deduplicates voice navigation/control commands across interim + final transcripts so a
    /// single spoken command ("next", "go to the next verse", "previous verse", "go back")
    /// executes immediately once on interim and is NOT re-executed when its final arrives.
    fn should_skip_voice_command(&mut self, key: VoiceCommandKey, is_final: bool, now: f64) -> bool {
        const INTERIM_WINDOW_S: f64 = 3.5;
        const BOUNCE_WINDOW_S: f64 = 0.55;

        if !is_final {
            if let Some((prev_k, prev_t)) = &self.interim_cmd_fired
                && *prev_k == key
                && (now - *prev_t).abs() < INTERIM_WINDOW_S
            {
                return true;
            }
            if let Some((last_k, last_t)) = &self.last_cmd_fired
                && *last_k == key
                && (now - *last_t).abs() < BOUNCE_WINDOW_S
            {
                return true;
            }
            self.interim_cmd_fired = Some((key.clone(), now));
            self.last_cmd_fired = Some((key, now));
            false
        } else {
            if let Some((prev_k, prev_t)) = self.interim_cmd_fired.take()
                && prev_k == key
                && (now - prev_t).abs() < INTERIM_WINDOW_S
            {
                return true;
            }
            if let Some((last_k, last_t)) = &self.last_cmd_fired
                && *last_k == key
                && (now - *last_t).abs() < BOUNCE_WINDOW_S
            {
                return true;
            }
            self.last_cmd_fired = Some((key, now));
            false
        }
    }

    /// Projects one of the Tier-2 quick-pick suggestions (0-indexed: 0, 1, or 2).
    pub fn select_quick_pick(&mut self, idx: usize, now: f64) -> bool {
        if let Some(pick) = self.quick_picks.get(idx).cloned() {
            self.set_verse(pick.vref, now);
            self.last_spoken_jump = Some((pick.vref, now));
            self.last_paraphrase_jump = Some((pick.vref, now));
            self.quick_picks.clear();
            self.pending_jump = None;
            self.rolling_words.clear();
            self.live_status = Some(format!("Selected → {}", pick.label));
            true
        } else {
            false
        }
    }

    /// Parses comma-, semicolon-, or newline-separated Bible references and appends them to the
    /// Service Passage Queue. Returns the number of passages added.
    pub fn add_service_passages(&mut self, raw: &str) -> usize {
        let mut added = 0usize;
        for chunk in raw.split([',', ';', '\n']) {
            let trimmed = chunk.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(parsed) = bible_core::reference::parse(trimmed) {
                let vref = VerseRef::new(parsed.book, parsed.chapter, parsed.verse.unwrap_or(1));
                if !self.service_queue.contains(&vref) {
                    self.service_queue.push(vref);
                    added += 1;
                }
            }
        }
        added
    }

    /// Proactively warms all chapters in the Service Queue (and pinned Main Text) into the
    /// active translation's cache (e.g. YouVersion SQLite disk cache within publisher limits).
    /// Returns `(ready_chapters, fetching_chapters)`.
    pub fn preload_service_queue(&mut self, library: &Library, translation_id: &str) -> (usize, usize) {
        let mut chapters: Vec<ChapterIdx> = Vec::new();
        for v in self.main_text.iter().chain(self.service_queue.iter()) {
            let ch = v.chapter_idx();
            if !chapters.contains(&ch) {
                chapters.push(ch);
            }
        }
        let mut ready = 0usize;
        let mut pending = 0usize;
        for ch in &chapters {
            match library.chapter(translation_id, *ch) {
                Chapter::Ready(_) => ready += 1,
                Chapter::Pending => pending += 1,
                _ => {}
            }
        }
        let abbrev = library
            .get(translation_id)
            .map(|e| e.meta.abbrev.clone())
            .unwrap_or_else(|| translation_id.to_uppercase());
        self.preload_notice = Some(if chapters.is_empty() {
            "Add passages above to preload.".into()
        } else if pending == 0 {
            format!("All {ready} chapter{} ready offline in {abbrev} cache.", if ready == 1 { "" } else { "s" })
        } else {
            format!("Preloading {pending} chapter{} into {abbrev} cache ({ready} already ready)…", if pending == 1 { "" } else { "s" })
        });
        (ready, pending)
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
                settings.stt_source_mode,
                settings.stt_device.as_deref(),
                move || wake_ctx.request_repaint(),
            );
        }
    }

    /// Toggles crash-safe multi-part Sermon WAV recording & live transcript/verse logging.
    pub fn toggle_recording(
        &mut self,
        ctx: &egui::Context,
        library: &Library,
        settings: &Settings,
        stt: &mut SttController,
    ) {
        if stt.is_recording() {
            let wake_ctx = ctx.clone();
            let _ = stt.stop_recording_with_handoff(
                library.data_dir(),
                settings.stt_model,
                settings.sermon_auto_clean_transcribe,
                move || wake_ctx.request_repaint(),
            );
            self.last_logged_verse = None;
        } else {
            let wake_ctx = ctx.clone();
            self.last_logged_verse = None;
            stt.start_recording(
                library.data_dir(),
                settings.stt_model,
                settings.stt_source_mode,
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
        settings: &mut Settings,
        text: &str,
        is_final: bool,
        now: f64,
        actions: &mut Vec<Action>,
    ) {
        self.process_transcript_with_semantic(library, settings, None, text, is_final, now, actions);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn process_transcript_with_semantic(
        &mut self,
        library: &Library,
        settings: &mut Settings,
        mut semantic: Option<&mut SemanticController>,
        text: &str,
        is_final: bool,
        now: f64,
        actions: &mut Vec<Action>,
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
                    if self.should_skip_voice_command(VoiceCommandKey::NextVerse, is_final, now) {
                        self.rolling_words.clear();
                        return;
                    }
                    if self.step_next(library, &settings.translation, now) {
                        self.rolling_words.clear();
                        self.pending_jump = None;
                        self.quick_picks.clear();
                        self.live_status = Some(format!("Voice command → {}", format_vref(self.verse)));
                    }
                    return;
                }
                SpokenIntent::PrevVerse => {
                    if self.should_skip_voice_command(VoiceCommandKey::PrevVerse, is_final, now) {
                        self.rolling_words.clear();
                        return;
                    }
                    if self.step_prev(library, &settings.translation, now) {
                        self.rolling_words.clear();
                        self.pending_jump = None;
                        self.quick_picks.clear();
                        self.live_status = Some(format!("Previous verse → {}", format_vref(self.verse)));
                    }
                    return;
                }
                SpokenIntent::PreviousPassage => {
                    if self.should_skip_voice_command(VoiceCommandKey::PreviousPassage, is_final, now) {
                        self.rolling_words.clear();
                        return;
                    }
                    if self.smart_go_back(library, &settings.translation, now) {
                        self.rolling_words.clear();
                        self.pending_jump = None;
                        self.quick_picks.clear();
                        self.live_status = Some(format!("Returned → {}", format_vref(self.verse)));
                    }
                    return;
                }
                SpokenIntent::MainText => {
                    if self.should_skip_voice_command(VoiceCommandKey::MainText, is_final, now) {
                        self.rolling_words.clear();
                        return;
                    }
                    if self.return_to_main_text(now) {
                        self.rolling_words.clear();
                        self.pending_jump = None;
                        self.quick_picks.clear();
                        self.live_status = Some(format!("Main text → {}", format_vref(self.verse)));
                    }
                    return;
                }
                SpokenIntent::ReturnToBook(book) => {
                    if self.should_skip_voice_command(VoiceCommandKey::ReturnToBook(book), is_final, now) {
                        self.rolling_words.clear();
                        return;
                    }
                    // Prefer the exact last verse visited in that book (persisted even after history pops),
                    // then history/main-text, otherwise book 1:1.
                    let target = self
                        .book_last_verse
                        .get(&book)
                        .copied()
                        .or_else(|| self.verse_history.iter().rev().copied().find(|v| v.book == book))
                        .or_else(|| self.main_text.filter(|v| v.book == book))
                        .unwrap_or_else(|| VerseRef::new(book, 1, 1));
                    self.set_verse_dir(target, -0.8, now);
                    self.rolling_words.clear();
                    self.pending_jump = None;
                    self.quick_picks.clear();
                    self.live_status = Some(format!("Back to {}", format_vref(target)));
                    return;
                }
                SpokenIntent::ChapterStart => {
                    if self.should_skip_voice_command(VoiceCommandKey::ChapterStart, is_final, now) {
                        self.rolling_words.clear();
                        return;
                    }
                    let target = VerseRef::new(self.verse.book, self.verse.chapter, 1);
                    self.set_verse_dir(target, -1.0, now);
                    self.rolling_words.clear();
                    self.pending_jump = None;
                    self.quick_picks.clear();
                    self.live_status = Some(format!("From top → {}", format_vref(target)));
                    return;
                }
                SpokenIntent::HoldVerse => {
                    if self.should_skip_voice_command(VoiceCommandKey::HoldVerse, is_final, now) {
                        self.rolling_words.clear();
                        return;
                    }
                    self.advance_locked = true;
                    self.rolling_words.clear();
                    self.live_status = Some(format!("Holding on {} (auto-advance paused)", format_vref(self.verse)));
                    return;
                }
                SpokenIntent::ResumeReading => {
                    if self.should_skip_voice_command(VoiceCommandKey::ResumeReading, is_final, now) {
                        self.rolling_words.clear();
                        return;
                    }
                    self.advance_locked = false;
                    self.rolling_words.clear();
                    self.live_status = Some("Auto-advance resumed".into());
                    return;
                }
                SpokenIntent::BlankScreen(blank) => {
                    if self.should_skip_voice_command(VoiceCommandKey::BlankScreen(blank), is_final, now) {
                        self.rolling_words.clear();
                        return;
                    }
                    self.blackout = blank;
                    self.rolling_words.clear();
                    self.live_status = Some(if blank { "Screen blanked".into() } else { "Screen restored".into() });
                    return;
                }
                SpokenIntent::SwitchTranslation(code) => {
                    let wanted = code.to_lowercase();
                    if self.should_skip_voice_command(
                        VoiceCommandKey::SwitchTranslation(wanted.clone()),
                        is_final,
                        now,
                    ) {
                        self.rolling_words.clear();
                        return;
                    }
                    if let Some(entry) = library.entries().iter().find(|e| {
                        e.meta.id.eq_ignore_ascii_case(&wanted)
                            || e.meta.abbrev.eq_ignore_ascii_case(&wanted)
                    }) {
                        let id = entry.meta.id.clone();
                        let abbrev = entry.meta.abbrev.clone();
                        settings.translation = id.clone();
                        actions.push(Action::SetTranslation(id));
                        self.rolling_words.clear();
                        self.live_status = Some(format!("Switched translation → {abbrev}"));
                    } else {
                        self.live_status = Some(format!("Translation '{}' not installed yet", wanted.to_uppercase()));
                    }
                    return;
                }
                SpokenIntent::Reference { reference, confidence, .. } => {
                    if is_final {
                        self.interim_cmd_fired = None;
                    }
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
                            self.quick_picks.clear();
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
        } else if is_final {
            // Utterance finalized without matching a command — clear any stale interim marker.
            self.interim_cmd_fired = None;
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
                        self.quick_picks.clear();
                        self.live_status = Some(format!("Auto-advanced → {}", format_vref(self.verse)));
                    }
                    return;
                }
                TrackerEvent::StepPrev => {
                    if self.step_prev(library, &settings.translation, now) {
                        self.rolling_words.clear();
                        self.pending_jump = None;
                        self.quick_picks.clear();
                        self.live_status = Some(format!("Stepped back → {}", format_vref(self.verse)));
                    }
                    return;
                }
                TrackerEvent::Reading { .. } => {}
            }
        }

        // 3. Spoken quote & 3-tier automated paraphrase matching on finalized utterances when speaker
        //    isn't actively reading the current verse (searches all local translations — BSB, WEB, KJV —
        //    plus local ONNX semantic embeddings so modern paraphrases and classic quotes both work
        //    even when an online YouVersion translation is on stage!).
        if is_final && self.tracker.progress() < 0.35 {
            let window = self.rolling_words.join(" ");
            let locals = local_paraphrase_translations(library, &settings.translation);

            // 3a. Multi-translation verbatim/near-verbatim quote matching.
            let mut best_quote: Option<(VerseRef, f32)> = None;
            for t in &locals {
                if let Some(SpokenIntent::Quote { verse, confidence, .. }) =
                    speech_match::match_spoken_quote(t, &window, Some(self.verse))
                {
                    if best_quote.is_none_or(|(_, c)| confidence > c) {
                        best_quote = Some((verse, confidence));
                    }
                }
            }
            let mut matched_exact = false;
            if let Some((verse, confidence)) = best_quote {
                matched_exact = true;
                let duplicate = self
                    .last_spoken_jump
                    .is_some_and(|(v, ts)| v == verse && (now - ts).abs() < 5.0);
                if verse != self.verse && !duplicate {
                    let label = format_vref(verse);
                    if settings.stt_auto_jump && confidence >= 0.72 && !self.advance_locked {
                        self.set_verse(verse, now);
                        self.last_spoken_jump = Some((verse, now));
                        self.pending_jump = None;
                        self.quick_picks.clear();
                        self.rolling_words.clear();
                        self.live_status = Some(format!("Matched quote → {label}"));
                    } else if !self.advance_locked {
                        self.pending_jump = Some(PendingJump {
                            vref: verse,
                            label,
                            reason: "Matched Scripture quote",
                            heard: trimmed.to_string(),
                        });
                    }
                }
            }

            // 3b. Hybrid (lexical + local ONNX semantic) paraphrase ranking + 3-Tier Automation.
            if !locals.is_empty() {
                let refs: Vec<&Translation> = locals.iter().map(|t| t.as_ref()).collect();
                let lex_sugs = speech_match::suggest_verses(&refs, &window, Some(self.verse), 6);
                let sem_hits = semantic
                    .as_mut()
                    .map(|s| s.search(&window, 8))
                    .unwrap_or_default();
                let fused = build_hybrid_suggestions(&refs, &lex_sugs, &sem_hits, matched_exact, 3);
                if !fused.is_empty() {
                    self.voice_suggestions = fused.clone();
                }

                // 3-Tier Paraphrase Projection (only when not already handled by exact quote and not locked).
                if !matched_exact && !fused.is_empty() && !self.advance_locked {
                    let word_count = window.split_whitespace().count();
                    if word_count >= 5 {
                        let top = &fused[0];
                        let top1 = top.score;
                        let top2 = fused.get(1).map_or(0.0, |s| s.score);
                        let margin = top1 - top2;
                        let has_cue = speech_match::has_scripture_cue(&window);
                        let auto_allowed = settings.stt_auto_jump
                            && settings.stt_paraphrase_mode != ParaphraseMode::ConfirmOnly;

                        let tier1_auto = auto_allowed
                            && match settings.stt_paraphrase_mode {
                                ParaphraseMode::AutoSmart => {
                                    (top1 >= 0.78 && margin >= 0.10)
                                        || (has_cue && top1 >= 0.62 && margin >= 0.08)
                                }
                                ParaphraseMode::SoloHandsFree => {
                                    (top1 >= 0.68 && margin >= 0.08)
                                        || (has_cue && top1 >= 0.56 && margin >= 0.06)
                                }
                                ParaphraseMode::ConfirmOnly => false,
                            };

                        let cooldown_active = self
                            .last_paraphrase_jump
                            .is_some_and(|(_, ts)| (now - ts).abs() < 6.0)
                            || self
                                .last_spoken_jump
                                .is_some_and(|(v, ts)| v == top.vref && (now - ts).abs() < 6.0);

                        if tier1_auto && top.vref != self.verse && !cooldown_active {
                            // Tier 1: Clear winner -> project immediately + arm 6.5s Undo/Alternate bar!
                            let prev_v = self.verse;
                            let alternates: Vec<VoiceSuggestion> = fused.iter().skip(1).take(2).cloned().collect();
                            self.set_verse(top.vref, now);
                            self.last_spoken_jump = Some((top.vref, now));
                            self.last_paraphrase_jump = Some((top.vref, now));
                            self.quick_picks.clear();
                            self.pending_jump = None;
                            self.rolling_words.clear();
                            self.auto_recovery = Some(AutoRecovery {
                                previous_verse: prev_v,
                                projected_label: top.label.clone(),
                                alternates,
                                expires_at: now + 6.5,
                            });
                            self.live_status = Some(format!(
                                "Paraphrase → {} ({:.0}%)",
                                top.label,
                                (top1 * 100.0).clamp(0.0, 100.0)
                            ));
                        } else if top1 >= 0.56 {
                            // Tier 2: Ambiguous / medium confidence / ConfirmOnly -> populate instant Top-3 Quick-Pick Bar!
                            self.quick_picks = fused.into_iter().take(3).collect();
                            self.quick_picks_at = now;
                        }
                        // Tier 3 (< 0.56): Stay completely quiet on stage; Operator Search tab retains suggestions.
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

        // Expire 6.5s auto-paraphrase recovery banner cleanly.
        if self.auto_recovery.as_ref().is_some_and(|r| now >= r.expires_at) {
            self.auto_recovery = None;
        }
        if self.auto_recovery.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
        }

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
            let _ = stt.stop_recording();
            stt.stop();
            return;
        }

        // Resolve stage first so ReadingTracker has the exact current + faded next verse text.
        let mut content = self.resolve(library, &translation_id);
        sync_tracker(&mut self.tracker, &content);

        // Drain live local STT transcripts, staged batch progress, & download updates.
        let transcripts = stt.poll();
        let mut verse_changed = false;
        let before = self.verse;
        let mut trans_before = settings.translation.clone();
        for (text, is_final) in transcripts {
            self.process_transcript_with_semantic(library, settings, Some(&mut stt.semantic), &text, is_final, now, actions);
            if self.verse != before || settings.translation != trans_before {
                verse_changed = true;
                trans_before = settings.translation.clone();
                let updated = self.resolve(library, &settings.translation);
                sync_tracker(&mut self.tracker, &updated);
                content = updated;
            }
        }
        // Automatically timestamp every projected verse into an active sermon recording.
        if stt.is_recording() {
            if let StageContent::Ready { current, .. } = &content {
                let key = (current.vref, current.translation_abbrev.clone());
                if self.last_logged_verse.as_ref() != Some(&key) {
                    let plain = plain_verse_text(current);
                    stt.record_projected_verse(
                        &current.reference_label,
                        &current.translation_abbrev,
                        &plain,
                    );
                    self.last_logged_verse = Some(key);
                }
            }
        }
        if verse_changed {
            ctx.request_repaint();
        }
        // Lazily load cached local ONNX semantic index on background thread when installed.
        if !stt.semantic.is_ready() && !stt.semantic.is_busy() && semantic::is_model_installed(library.data_dir()) {
            let wake_ctx = ctx.clone();
            stt.semantic.ensure_loaded(library.data_dir(), move || wake_ctx.request_repaint());
        }
        if stt.is_active()
            || stt.is_recording()
            || stt.batch_progress().is_some()
            || stt.semantic.is_busy()
            || stt.download.is_some()
        {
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

        // Safe exit confirmation modal when stopping an active recording or live dual-screen stage.
        if self.confirm_exit_open {
            self.show_exit_confirm_modal(ui, settings, stt);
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
        let mut esc = false;
        let mut next = false;
        let mut prev = false;
        let mut toggle_blackout = false;
        let mut toggle_preview = false;
        let mut toggle_listen = false;
        let mut toggle_record = false;
        let mut go_back = false;
        let mut go_main = false;
        let mut focus_jump = false;
        let mut pick_idx: Option<usize> = None;
        let mut recovery_alt_idx: Option<usize> = None;
        let has_picks = !self.quick_picks.is_empty();
        let has_recovery = self.auto_recovery.is_some();
        let modal_open = self.confirm_exit_open;
        ctx.input_mut(|i| {
            if i.consume_key(Modifiers::NONE, Key::Escape) {
                esc = true;
            }
            if modal_open {
                return;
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
            if i.consume_key(Modifiers::NONE, Key::R) {
                toggle_record = true;
            }
            if i.consume_key(Modifiers::NONE, Key::Z) {
                go_back = true;
            }
            if i.consume_key(Modifiers::NONE, Key::M) {
                go_main = true;
            }
            if i.consume_key(Modifiers::NONE, Key::Slash) {
                focus_jump = true;
            }
            if has_picks {
                if i.consume_key(Modifiers::NONE, Key::Num1) {
                    pick_idx = Some(0);
                } else if i.consume_key(Modifiers::NONE, Key::Num2) {
                    pick_idx = Some(1);
                } else if i.consume_key(Modifiers::NONE, Key::Num3) {
                    pick_idx = Some(2);
                }
            } else if has_recovery {
                if i.consume_key(Modifiers::NONE, Key::Num2) {
                    recovery_alt_idx = Some(0);
                } else if i.consume_key(Modifiers::NONE, Key::Num3) {
                    recovery_alt_idx = Some(1);
                }
            }
        });
        if esc {
            if self.handle_escape_layer(stt.is_recording()) {
                let _ = stt.stop_recording();
                stt.stop();
                self.exit(ctx);
            }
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
            if toggle_record {
                self.toggle_recording(ctx, library, settings, stt);
            }
            if go_back {
                if !self.undo_auto_paraphrase(now) {
                    self.smart_go_back(library, &settings.translation, now);
                }
            }
            if go_main {
                self.return_to_main_text(now);
            }
            if focus_jump {
                self.focus_jump_requested = true;
            }
            if let Some(idx) = pick_idx {
                self.select_quick_pick(idx, now);
            } else if let Some(alt_idx) = recovery_alt_idx {
                self.select_recovery_alternate(alt_idx, now);
            }
        }
    }

    fn show_exit_confirm_modal(&mut self, ui: &mut Ui, settings: &Settings, stt: &mut SttController) {
        let ctx = ui.ctx().clone();
        let p = settings.theme.palette();
        let screen = ui.max_rect();
        egui::Area::new(Id::unique("presenter-exit-scrim"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(&ctx, |ui| {
                let (r, scrim_resp) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter().rect_filled(r, 0.0, Color32::from_black_alpha(135));
                if scrim_resp.clicked() {
                    self.confirm_exit_open = false;
                }
                let card_w = (screen.width() - 48.0).min(420.0);
                let card_h = 168.0;
                let card = Rect::from_center_size(screen.center(), vec2(card_w, card_h));
                ui.painter().rect_filled(card, 14.0, p.surface);
                ui.painter().rect_stroke(card, 14.0, Stroke::new(1.0, p.border), egui::StrokeKind::Inside);

                let title = if stt.is_recording() {
                    "Stop sermon recording & exit?"
                } else {
                    "Exit live presentation?"
                };
                let body = if stt.is_recording() {
                    format!(
                        "A sermon recording ({}) is still active. Exiting will save and close the recording and close the live stage.",
                        sermon::format_hms(stt.recording_elapsed_secs())
                    )
                } else {
                    "The live Projector Window is currently open. Exiting will close the projector output and return to the Bible reader.".into()
                };
                ui.painter().text(
                    pos2(card.left() + 20.0, card.top() + 26.0),
                    Align2::LEFT_CENTER,
                    title,
                    theme::ui_semibold(15.0),
                    p.ink,
                );
                let mut job = LayoutJob::default();
                job.wrap.max_width = card_w - 40.0;
                job.append(
                    &body,
                    0.0,
                    TextFormat {
                        font_id: theme::ui_font(13.0),
                        color: p.ink_2,
                        ..Default::default()
                    },
                );
                let g = ui.painter().layout_job(job);
                ui.painter().galley(pos2(card.left() + 20.0, card.top() + 48.0), g, p.ink_2);

                let btn_y = card.bottom() - 28.0;
                let (stop_r, stop_resp) = Button::new(
                    Kind::Primary,
                    if stt.is_recording() { "Stop & Exit" } else { "Exit Presentation" },
                )
                .small()
                .show_right(ui, p, card.right() - 20.0, btn_y, Id::unique("pres-confirm-exit"));
                let (_, keep_resp) = Button::new(Kind::Secondary, "Keep Presenting")
                    .small()
                    .show_right(ui, p, stop_r.left() - 8.0, btn_y, Id::unique("pres-confirm-cancel"));
                if keep_resp.clicked() {
                    self.confirm_exit_open = false;
                } else if stop_resp.clicked() {
                    let _ = stt.stop_recording();
                    stt.stop();
                    self.exit(&ctx);
                }
            });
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

        // Single-screen Solo HUD: floating Tier-2 [1][2][3] Quick-Pick Bar OR 6s Auto-Recovery Bar.
        if let Some(rec) = self.auto_recovery.clone() {
            let pill_w = (full.width() - 48.0).min(680.0);
            let pill_rect =
                Rect::from_center_size(pos2(full.center().x, full.bottom() - 56.0), vec2(pill_w, 40.0));
            ui.painter().rect_filled(pill_rect, 20.0, p.surface);
            ui.painter().rect_stroke(pill_rect, 20.0, Stroke::new(1.0, p.accent), egui::StrokeKind::Inside);
            let mut x = pill_rect.left() + 14.0;
            let (dis_r, dis_resp) = Button::new(Kind::Ghost, "×").small().show_right(
                ui,
                p,
                pill_rect.right() - 8.0,
                pill_rect.center().y,
                Id::unique("single-rec-dismiss"),
            );
            let lbl = format!("Auto: {}", rec.projected_label);
            let lg = ui.painter().layout_no_wrap(lbl, theme::ui_semibold(12.0), p.ink);
            ui.painter().galley(pos2(x, pill_rect.center().y - lg.size().y * 0.5), lg.clone(), p.ink);
            x += lg.size().x + 10.0;
            let (ur, uresp) = Button::new(Kind::Secondary, "Undo (Z)").small().show_left(
                ui,
                p,
                x,
                pill_rect.center().y,
                Id::unique("single-rec-undo"),
            );
            x = ur.right() + 6.0;
            let mut alt_pick = None;
            for (i, alt) in rec.alternates.iter().take(2).enumerate() {
                let albl = format!("[{}] {}", i + 2, alt.label);
                let (ar, aresp) = Button::new(Kind::Ghost, &albl).small().show_left(
                    ui,
                    p,
                    x,
                    pill_rect.center().y,
                    Id::unique(("single-rec-alt", i)),
                );
                if aresp.clicked() {
                    alt_pick = Some(i);
                }
                x = ar.right() + 4.0;
                if x + 80.0 > dis_r.left() {
                    break;
                }
            }
            if dis_resp.clicked() {
                self.auto_recovery = None;
            } else if uresp.clicked() {
                self.undo_auto_paraphrase(now);
            } else if let Some(ai) = alt_pick {
                self.select_recovery_alternate(ai, now);
            }
        } else if !self.quick_picks.is_empty() {
            let pill_w = (full.width() - 48.0).min(720.0);
            let pill_rect =
                Rect::from_center_size(pos2(full.center().x, full.bottom() - 56.0), vec2(pill_w, 40.0));
            ui.painter().rect_filled(pill_rect, 20.0, p.surface);
            ui.painter().rect_stroke(pill_rect, 20.0, Stroke::new(1.0, p.accent), egui::StrokeKind::Inside);
            let (dis_r, dis_resp) = Button::new(Kind::Ghost, "×").small().show_right(
                ui,
                p,
                pill_rect.right() - 8.0,
                pill_rect.center().y,
                Id::unique("single-qp-dismiss"),
            );
            let picks = self.quick_picks.clone();
            let mut x = pill_rect.left() + 10.0;
            let mut chosen = None;
            for (idx, sug) in picks.iter().take(3).enumerate() {
                let pct = (sug.score * 100.0).round().clamp(0.0, 100.0) as u32;
                let label = format!("[{}] {} ({pct}%)", idx + 1, sug.label);
                let kind = if idx == 0 { Kind::Primary } else { Kind::Secondary };
                let (br, resp) = Button::new(kind, &label).small().show_left(
                    ui,
                    p,
                    x,
                    pill_rect.center().y,
                    Id::unique(("single-qp", idx)),
                );
                if resp.clicked() {
                    chosen = Some(idx);
                }
                x = br.right() + 6.0;
                if x + 90.0 > dis_r.left() {
                    break;
                }
            }
            if dis_resp.clicked() {
                self.quick_picks.clear();
            } else if let Some(idx) = chosen {
                self.select_quick_pick(idx, now);
            }
        }

        // Subtle bottom-left live mic / recording indicator + compact "Heard:" caption when top bar is hidden.
        let near = ctx.input(|i| i.pointer.hover_pos().is_some_and(|q| q.y < full.top() + 84.0))
            || matches!(stt.status, SttStatus::Error(_))
            || stt.download.is_some();
        if !near && (stt.is_active() || stt.is_recording()) {
            let dot_pos = pos2(full.left() + 26.0, full.bottom() - 22.0);
            let level = (stt.level() * 3.0).clamp(0.0, 1.0);
            ui.painter().circle_filled(
                dot_pos,
                4.5 + level * 4.5,
                Color32::from_rgb(0xE0, 0x52, 0x4C).gamma_multiply(0.35),
            );
            ui.painter().circle_filled(dot_pos, 4.0, Color32::from_rgb(0xE0, 0x52, 0x4C));
            let caption = if stt.is_recording() && !stt.is_active() {
                format!("REC {}", sermon::format_hms(stt.recording_elapsed_secs()))
            } else if !self.last_transcript.is_empty() {
                let rec = if stt.is_recording() {
                    format!("REC {} · ", sermon::format_hms(stt.recording_elapsed_secs()))
                } else {
                    String::new()
                };
                format!("{rec}Heard: \"{}\"", truncate_utf8(&self.last_transcript, 52))
            } else {
                "Listening (L)".into()
            };
            ui.painter().text(
                pos2(dot_pos.x + 12.0, dot_pos.y),
                Align2::LEFT_CENTER,
                caption,
                theme::ui_medium(11.0),
                Color32::from_rgba_unmultiplied(0xF5, 0xF3, 0xEE, 150),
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
        let bar_w = (full.width() - 48.0).min(980.0);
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

        // Live translation switcher
        let active_abbrev = library
            .get(&settings.translation)
            .map(|e| e.meta.abbrev.clone())
            .unwrap_or_else(|| settings.translation.to_uppercase());
        let (tr_r, tr_resp) = Button::new(Kind::Secondary, &format!("{active_abbrev} ›"))
            .small()
            .show_left(&mut bar, p, x, cy, Id::unique("pres-translation"));
        show_translation_popup(&tr_resp, p, library, settings, actions);
        x = tr_r.right() + 8.0;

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
            SttStatus::Listening { .. } => "• Listening (L)",
            _ => "Listen (L)",
        };
        let listen_kind = if stt.is_active() { Kind::Primary } else { Kind::Secondary };
        let (lr, lresp) = Button::new(listen_kind, listen_label).small().show_left(
            &mut bar,
            p,
            x,
            cy,
            Id::unique("pres-listen"),
        );
        if lresp.clicked() {
            self.toggle_listening(&ctx, library, settings, stt);
        }
        x = lr.right() + 6.0;

        let (sr_r, sr_resp) = Button::new(Kind::Secondary, &format!("{} ›", settings.stt_source_mode.short_label()))
            .small()
            .show_left(&mut bar, p, x, cy, Id::unique("pres-audio-src"));
        crate::menu::popup(&sr_resp, p).show(|ui| {
            ui.set_min_width(250.0);
            for mode in AudioSourceMode::ALL {
                let selected = settings.stt_source_mode == mode;
                if ui.selectable_label(selected, mode.label()).clicked() && !selected {
                    settings.stt_source_mode = mode;
                    if stt.is_active() {
                        let wake_ctx = ctx.clone();
                        stt.start(
                            library.data_dir(),
                            settings.stt_model,
                            settings.stt_source_mode,
                            settings.stt_device.as_deref(),
                            move || wake_ctx.request_repaint(),
                        );
                    }
                }
            }
        });
        x = sr_r.right() + 6.0;

        let rec_resp = if stt.is_recording() {
            let rec_lbl = format!("• REC {}", sermon::format_hms(stt.recording_elapsed_secs()));
            show_recording_pill_left(&mut bar, x, cy, &rec_lbl, Id::unique("pres-rec")).1
        } else {
            Button::new(Kind::Secondary, "• Record")
                .small()
                .show_left(&mut bar, p, x, cy, Id::unique("pres-rec"))
                .1
        };
        if rec_resp.clicked() {
            self.toggle_recording(&ctx, library, settings, stt);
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
            if stt.is_recording() {
                self.confirm_exit_open = true;
            } else {
                let _ = stt.stop_recording();
                stt.stop();
                self.exit(&ctx);
            }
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
        let mut x = top_rect.left() + if cfg!(target_os = "macos") { 82.0 } else { 16.0 };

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
            Button::new(Kind::Secondary, "← Prev").small().show_left(ui, p, x, cy, Id::unique("op-prev"));
        if presp.clicked() {
            self.step_prev(library, &settings.translation, now);
        }
        x = pr.right() + 6.0;

        let (nr, nresp) =
            Button::new(Kind::Primary, "Next →").small().show_left(ui, p, x, cy, Id::unique("op-next"));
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

        let listen_label = match &stt.status {
            SttStatus::LoadingModel(_) => "Loading…",
            SttStatus::Listening { .. } => "• Listening (L)",
            _ => "Listen (L)",
        };
        let (lr, lresp) = Button::new(
            if stt.is_active() { Kind::Primary } else { Kind::Secondary },
            listen_label,
        )
        .small()
        .show_left(ui, p, x, cy, Id::unique("op-listen"));
        if lresp.clicked() {
            self.toggle_listening(&ctx, library, settings, stt);
        }
        x = lr.right() + 6.0;

        // Compact audio source mode selector (Mic / System Audio / Call Mix).
        let (src_r, src_resp) =
            Button::new(Kind::Secondary, &format!("{} ›", settings.stt_source_mode.short_label()))
                .small()
                .show_left(ui, p, x, cy, Id::unique("op-audio-src"));
        crate::menu::popup(&src_resp, p).show(|ui| {
            ui.set_min_width(270.0);
            for mode in AudioSourceMode::ALL {
                let selected = settings.stt_source_mode == mode;
                if ui.selectable_label(selected, mode.label()).clicked() && !selected {
                    settings.stt_source_mode = mode;
                    if stt.is_active() {
                        let wake_ctx = ctx.clone();
                        stt.start(
                            library.data_dir(),
                            settings.stt_model,
                            settings.stt_source_mode,
                            settings.stt_device.as_deref(),
                            move || wake_ctx.request_repaint(),
                        );
                    }
                }
            }
        });
        x = src_r.right() + 6.0;

        // Crash-safe 6h+ Sermon Recorder button (distinct red pill while recording).
        let rec_resp = if stt.is_recording() {
            let rec_label = format!("• REC {}", sermon::format_hms(stt.recording_elapsed_secs()));
            show_recording_pill_left(ui, x, cy, &rec_label, Id::unique("op-sermon-rec")).1
        } else {
            Button::new(Kind::Secondary, "• Record")
                .small()
                .show_left(ui, p, x, cy, Id::unique("op-sermon-rec"))
                .1
        };
        if rec_resp.clicked() {
            self.toggle_recording(&ctx, library, settings, stt);
        }

        // Right-aligned operator controls: KJV › · Stage › · Single Screen · Exit
        let mut rx = top_rect.right() - 16.0;
        let (er, eresp) =
            Button::new(Kind::Secondary, "Exit").small().show_right(ui, p, rx, cy, Id::unique("op-exit"));
        if eresp.clicked() {
            if stt.is_recording() {
                self.confirm_exit_open = true;
            } else {
                let _ = stt.stop_recording();
                stt.stop();
                self.exit(&ctx);
            }
        }
        rx = er.left() - 6.0;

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
        rx = sr.left() - 6.0;

        // Compact Stage › menu grouping Stage Theme + Previous/Next Wheel toggle.
        let (tr, tresp) = Button::new(Kind::Secondary, "Stage ›").small().show_right(
            ui,
            p,
            rx,
            cy,
            Id::unique("op-stage-menu"),
        );
        crate::menu::popup(&tresp, p).show(|ui| {
            ui.set_min_width(196.0);
            ui.label(egui::RichText::new("STAGE THEME").size(10.0).strong().color(p.ink_3));
            for theme in StageTheme::ALL {
                if ui.selectable_label(self.stage_theme == theme, theme.label()).clicked() {
                    self.stage_theme = theme;
                }
            }
            ui.separator();
            let wheel_lbl = if self.show_next_preview {
                "Wheel Context: On (P)"
            } else {
                "Wheel Context: Off (P)"
            };
            if ui.selectable_label(self.show_next_preview, wheel_lbl).clicked() {
                self.show_next_preview = !self.show_next_preview;
            }
        });
        rx = tr.left() - 6.0;

        let active_abbrev = library
            .get(&settings.translation)
            .map(|e| e.meta.abbrev.clone())
            .unwrap_or_else(|| settings.translation.to_uppercase());
        let (_, trans_resp) = Button::new(Kind::Secondary, &format!("{active_abbrev} ›"))
            .small()
            .show_right(ui, p, rx, cy, Id::unique("op-translation"));
        show_translation_popup(&trans_resp, p, library, settings, actions);

        // Main body split: Left = Live Stage Monitor + Quick Jump + STT; Right = 3-tab Operator Desk.
        let body = Rect::from_min_max(pos2(full.left(), top_rect.bottom()), full.max);
        let right_w = (body.width() * 0.38).clamp(310.0, 470.0);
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
            "Jump to reference or search words (/ · e.g. John 3:16, shepherd)…",
            Some(icons::search),
            false,
            false,
            Id::unique("op-jump-field"),
        );
        if self.focus_jump_requested {
            resp.request_focus();
            self.focus_jump_requested = false;
        }
        if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
            self.submit_jump_input(now);
        }

        // Live Speech-to-Text & Auto-Advance Console Card.
        let stt_rect = Rect::from_min_size(
            pos2(mon_rect.left(), jump_rect.bottom() + 12.0),
            vec2(mon_rect.width(), (left_area.bottom() - (jump_rect.bottom() + 12.0) - 12.0).max(108.0)),
        );
        self.show_stt_console_card(ui, p, stt_rect, library, settings, stt, now);

        // Right: 3-Tab Operator Desk (Chapter + Book/Ch Picker | Search & Suggestions | Service & History).
        let mut desk_ui = ui.new_child(
            egui::UiBuilder::new().max_rect(right_area).layout(egui::Layout::top_down(Align::Min)),
        );
        desk_ui.set_clip_rect(right_area);
        self.show_operator_desk(&mut desk_ui, library, settings, stt, now, actions);
    }

    fn show_operator_desk(&mut self, ui: &mut Ui, library: &Library, settings: &Settings, stt: &mut SttController, now: f64, actions: &mut Vec<Action>) {
        let p = settings.theme.palette();
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0.0, p.paper);

        // Top 3-tab strip: Chapter | Search | Service
        let tabs_rect = Rect::from_min_size(rect.min, vec2(rect.width(), 40.0));
        ui.painter().hline(tabs_rect.x_range(), tabs_rect.bottom() - 0.5, Stroke::new(1.0, p.separator));
        let tab_specs = [
            (OperatorTab::Chapter, "Chapter".to_string()),
            (
                OperatorTab::Search,
                if self.voice_suggestions.is_empty() {
                    "Search".to_string()
                } else {
                    format!("Search ({})", self.voice_suggestions.len())
                },
            ),
            (
                OperatorTab::Service,
                if self.service_queue.is_empty() {
                    "Service".to_string()
                } else {
                    format!("Service ({})", self.service_queue.len())
                },
            ),
        ];
        let tab_w = (tabs_rect.width() - 16.0) / 3.0;
        for (idx, (tab, label)) in tab_specs.iter().enumerate() {
            let r = Rect::from_min_size(
                pos2(tabs_rect.left() + 8.0 + idx as f32 * tab_w, tabs_rect.top() + 5.0),
                vec2(tab_w - 4.0, 30.0),
            );
            let selected = self.operator_tab == *tab;
            let resp = ui.interact(r, Id::unique(("op-desk-tab", idx)), Sense::click());
            if selected {
                ui.painter().rect_filled(r, 7.0, p.accent_soft);
            } else if resp.hovered() {
                ui.painter().rect_filled(r, 7.0, p.fill);
            }
            ui.painter().text(
                r.center(),
                Align2::CENTER_CENTER,
                label,
                if selected { theme::ui_semibold(12.5) } else { theme::ui_medium(12.5) },
                if selected { p.accent } else { p.ink_2 },
            );
            if resp.clicked() {
                self.operator_tab = *tab;
            }
        }

        // Persistent quick-return strip visible across all 3 desk tabs whenever a Back/Swap
        // target or pinned Main Sermon Text is available.
        let back_target = self.back_target();
        let has_quick_nav = back_target.is_some() || self.main_text.is_some();
        let nav_bottom = if has_quick_nav {
            let nav_rect = Rect::from_min_size(pos2(rect.left(), tabs_rect.bottom()), vec2(rect.width(), 34.0));
            ui.painter().rect_filled(nav_rect, 0.0, p.sidebar);
            ui.painter().hline(nav_rect.x_range(), nav_rect.bottom() - 0.5, Stroke::new(1.0, p.separator));
            let mut nx = nav_rect.left() + 10.0;
            if let Some(bt) = back_target {
                let lbl = format!("← Back: {} (Z)", format_vref(bt));
                let (br, bresp) = Button::new(Kind::Secondary, &lbl).small().show_left(
                    ui,
                    p,
                    nx,
                    nav_rect.center().y,
                    Id::unique("op-desk-quick-back"),
                );
                if bresp.clicked() {
                    self.go_back_history(now);
                }
                nx = br.right() + 6.0;
            }
            if let Some(mt) = self.main_text {
                let lbl = format!("Main: {} (M)", format_vref(mt));
                let kind = if mt == self.verse { Kind::Ghost } else { Kind::Secondary };
                let (_, mresp) = Button::new(kind, &lbl).small().show_left(
                    ui,
                    p,
                    nx,
                    nav_rect.center().y,
                    Id::unique("op-desk-quick-main"),
                );
                if mresp.clicked() {
                    self.return_to_main_text(now);
                }
            }
            nav_rect.bottom()
        } else {
            tabs_rect.bottom()
        };

        let body_rect = Rect::from_min_max(pos2(rect.left(), nav_bottom), rect.max);
        let mut body_ui = ui.new_child(
            egui::UiBuilder::new().max_rect(body_rect).layout(egui::Layout::top_down(Align::Min)),
        );
        body_ui.set_clip_rect(body_rect);

        match self.operator_tab {
            OperatorTab::Chapter => self.show_chapter_tab(&mut body_ui, library, settings, now),
            OperatorTab::Search => self.show_search_tab(&mut body_ui, library, settings, stt, now),
            OperatorTab::Service => self.show_service_tab(&mut body_ui, library, settings, stt, now, actions),
        }
    }

    fn show_chapter_tab(&mut self, ui: &mut Ui, library: &Library, settings: &Settings, now: f64) {
        let p = settings.theme.palette();
        let rect = ui.max_rect();
        let live_ch = self.verse.chapter_idx();
        let cur_ch = self.browse_chapter.unwrap_or(live_ch);
        let is_browsing = cur_ch != live_ch;

        let header = Rect::from_min_size(rect.min, vec2(rect.width(), 44.0));
        ui.painter().hline(header.x_range(), header.bottom() - 0.5, Stroke::new(1.0, p.separator));

        // Clickable Book & Chapter selector button ("John 3 ▾")
        let title = format!(
            "{} {} {}",
            cur_ch.book().ref_name(),
            cur_ch.chapter(),
            if self.picker_open { "×" } else { "›" }
        );
        let (pick_r, pick_resp) = Button::new(
            if self.picker_open { Kind::Primary } else { Kind::Secondary },
            &title,
        )
        .small()
        .show_left(ui, p, header.left() + 12.0, header.center().y, Id::unique("op-book-picker-toggle"));
        if pick_resp.clicked() {
            self.picker_open = !self.picker_open;
            self.picker_book = None;
            self.picker_filter.clear();
        }

        // Pin Main Text button right next to book picker
        let is_pinned = self.main_text == Some(self.verse);
        let (_, pin_resp) = Button::new(
            if is_pinned { Kind::Primary } else { Kind::Ghost },
            if is_pinned { "Pinned" } else { "Pin" },
        )
        .small()
        .show_left(ui, p, pick_r.right() + 6.0, header.center().y, Id::unique("op-pin-main"));
        if pin_resp.clicked() {
            if is_pinned {
                self.main_text = None;
            } else {
                self.pin_main_text();
            }
        }

        // Prev / Next chapter quick steppers on the right.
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
            // Browse adjacent chapter without prematurely flashing verse 1 live!
            self.browse_chapter = if prev_ch == live_ch { None } else { Some(prev_ch) };
            self.picker_open = false;
        }
        if nresp[1].clicked()
            && let Some(next_ch) = cur_ch.next()
        {
            self.browse_chapter = if next_ch == live_ch { None } else { Some(next_ch) };
            self.picker_open = false;
        }

        let list_top = if is_browsing && !self.picker_open {
            let banner = Rect::from_min_size(pos2(rect.left(), header.bottom()), vec2(rect.width(), 34.0));
            ui.painter().rect_filled(banner, 0.0, p.accent_soft);
            ui.painter().hline(banner.x_range(), banner.bottom() - 0.5, Stroke::new(1.0, p.accent));
            let (ret_r, ret_resp) = Button::new(Kind::Ghost, "Back to Live").small().show_right(
                ui,
                p,
                banner.right() - 8.0,
                banner.center().y,
                Id::unique("op-browse-return-live"),
            );
            let txt = crate::pages::elide(
                ui.painter(),
                &format!("Previewing {} {} · Live: {}", cur_ch.book().ref_name(), cur_ch.chapter(), format_vref(self.verse)),
                &theme::ui_semibold(11.5),
                (ret_r.left() - banner.left() - 18.0).max(40.0),
            );
            ui.painter().text(
                pos2(banner.left() + 12.0, banner.center().y),
                Align2::LEFT_CENTER,
                txt,
                theme::ui_semibold(11.5),
                p.accent,
            );
            if ret_resp.clicked() {
                self.browse_chapter = None;
            }
            banner.bottom()
        } else {
            header.bottom()
        };

        let list_rect = Rect::from_min_max(pos2(rect.left(), list_top), rect.max);
        let mut child = ui
            .new_child(egui::UiBuilder::new().max_rect(list_rect).layout(egui::Layout::top_down(Align::Min)));
        child.set_clip_rect(list_rect);

        if self.picker_open {
            self.show_inline_book_chapter_picker(&mut child, p);
            return;
        }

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
                            let is_active = !is_browsing && *num == self.verse.verse;
                            let is_next = !is_browsing && next_num == Some(*num);
                            let row_w = ui.available_width() - 16.0;
                            let snippet = truncate_utf8(text_str, 120);

                            let mut job = LayoutJob::default();
                            job.wrap.max_width = (row_w - 60.0).max(120.0);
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

                            if is_active && self.last_scrolled_verse != Some(self.verse) {
                                resp.scroll_to_me(Some(Align::Center));
                                self.last_scrolled_verse = Some(self.verse);
                            }
                            if resp.clicked() {
                                let target = VerseRef::new(cur_ch.book(), cur_ch.chapter(), *num);
                                let dir = if *num >= self.verse.verse { 1.0 } else { -1.0 };
                                self.set_verse_dir(target, dir, now);
                                self.browse_chapter = None;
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

    fn show_inline_book_chapter_picker(&mut self, ui: &mut Ui, p: &Palette) {
        if let Some(book_id) = self.picker_book {
            let info = book_id.info();
            let (top_r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
            let (br, back_resp) = Button::new(Kind::Ghost, "← Books")
                .small()
                .show_left(ui, p, top_r.left() + 10.0, top_r.center().y, Id::unique("op-pick-back"));
            if back_resp.clicked() {
                self.picker_book = None;
            }
            ui.painter().text(
                pos2(br.right() + 10.0, top_r.center().y),
                Align2::LEFT_CENTER,
                format!("{} — choose chapter", info.name),
                theme::ui_semibold(13.0),
                p.ink,
            );

            ScrollArea::vertical().id_salt("op-chapter-grid").auto_shrink([false, false]).show(ui, |ui| {
                let cols = 6usize;
                let avail_w = (ui.available_width() - 20.0).max(160.0);
                let cell_w = ((avail_w - (cols as f32 - 1.0) * 6.0) / cols as f32).max(34.0);
                let cell_h = 34.0;
                let total = info.chapters as usize;
                let rows = total.div_ceil(cols);
                for row in 0..rows {
                    let (row_r, _) =
                        ui.allocate_exact_size(vec2(ui.available_width(), cell_h + 6.0), Sense::hover());
                    for col in 0..cols {
                        let ch_num = row * cols + col + 1;
                        if ch_num > total {
                            break;
                        }
                        let r = Rect::from_min_size(
                            pos2(row_r.left() + 10.0 + col as f32 * (cell_w + 6.0), row_r.top() + 3.0),
                            vec2(cell_w, cell_h),
                        );
                        let is_cur =
                            self.verse.book == book_id && self.verse.chapter as usize == ch_num;
                        let resp =
                            ui.interact(r, Id::unique(("op-ch-cell", book_id.0, ch_num)), Sense::click());
                        ui.painter().rect_filled(
                            r,
                            7.0,
                            if is_cur {
                                p.accent_soft
                            } else if resp.hovered() {
                                p.fill
                            } else {
                                p.sidebar
                            },
                        );
                        if is_cur {
                            ui.painter().rect_stroke(
                                r,
                                7.0,
                                Stroke::new(1.0, p.accent),
                                egui::StrokeKind::Inside,
                            );
                        }
                        ui.painter().text(
                            r.center(),
                            Align2::CENTER_CENTER,
                            ch_num.to_string(),
                            if is_cur { theme::ui_bold(13.0) } else { theme::ui_medium(13.0) },
                            if is_cur { p.accent } else { p.ink },
                        );
                        if resp.clicked() {
                            if let Some(chosen_ch) = ChapterIdx::new(book_id, ch_num as u8) {
                                self.browse_chapter =
                                    if chosen_ch == self.verse.chapter_idx() { None } else { Some(chosen_ch) };
                            }
                            self.picker_open = false;
                            self.picker_book = None;
                        }
                    }
                }
                ui.add_space(12.0);
            });
            return;
        }

        // Book filter input + 2-column OT/NT quick selector.
        let (f_row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover());
        let f_rect = f_row.shrink2(vec2(10.0, 5.0));
        widgets::text_field(
            ui,
            p,
            f_rect,
            &mut self.picker_filter,
            "Filter book (e.g. John, Ps, 1 Cor, Rev)…",
            Some(icons::search),
            false,
            false,
            Id::unique("op-book-filter"),
        );

        let needle = self.picker_filter.trim().to_lowercase();
        let matches_book = |info: &bible_core::books::BookInfo| -> bool {
            if needle.is_empty() {
                return true;
            }
            info.name.to_lowercase().contains(&needle)
                || info.abbrev.to_lowercase().contains(&needle)
                || info.aliases.iter().any(|a| a.contains(&needle))
        };

        ScrollArea::vertical().id_salt("op-book-grid").auto_shrink([false, false]).show(ui, |ui| {
            let sections: [(&str, std::ops::Range<usize>); 2] = [
                ("OLD TESTAMENT", 0..FIRST_NT_BOOK.0 as usize),
                ("NEW TESTAMENT", FIRST_NT_BOOK.0 as usize..BOOKS.len()),
            ];
            for (heading, range) in sections {
                let items: Vec<usize> = range.filter(|&i| matches_book(&BOOKS[i])).collect();
                if items.is_empty() {
                    continue;
                }
                let (hr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
                ui.painter().text(
                    pos2(hr.left() + 12.0, hr.center().y),
                    Align2::LEFT_CENTER,
                    heading,
                    theme::ui_bold(10.5),
                    p.ink_3,
                );
                let cols = 2usize;
                let avail_w = (ui.available_width() - 20.0).max(160.0);
                let cell_w = ((avail_w - 6.0) / 2.0).max(80.0);
                for pair in items.chunks(cols) {
                    let (row_r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
                    for (col, &idx) in pair.iter().enumerate() {
                        let bid = BookId(idx as u8);
                        let info = &BOOKS[idx];
                        let r = Rect::from_min_size(
                            pos2(row_r.left() + 10.0 + col as f32 * (cell_w + 6.0), row_r.top() + 2.0),
                            vec2(cell_w, 30.0),
                        );
                        let is_cur = self.verse.book == bid;
                        let resp = ui.interact(r, Id::unique(("op-book-cell", idx)), Sense::click());
                        ui.painter().rect_filled(
                            r,
                            6.0,
                            if is_cur {
                                p.accent_soft
                            } else if resp.hovered() {
                                p.fill
                            } else {
                                p.sidebar
                            },
                        );
                        let label = crate::pages::elide(
                            ui.painter(),
                            info.name,
                            &theme::ui_medium(12.5),
                            (cell_w - 16.0).max(40.0),
                        );
                        ui.painter().text(
                            pos2(r.left() + 8.0, r.center().y),
                            Align2::LEFT_CENTER,
                            label,
                            if is_cur { theme::ui_semibold(12.5) } else { theme::ui_medium(12.5) },
                            if is_cur { p.accent } else { p.ink },
                        );
                        if resp.clicked() {
                            if info.chapters == 1 {
                                if let Some(chosen_ch) = ChapterIdx::new(bid, 1) {
                                    self.browse_chapter =
                                        if chosen_ch == self.verse.chapter_idx() { None } else { Some(chosen_ch) };
                                }
                                self.picker_open = false;
                            } else {
                                self.picker_book = Some(bid);
                            }
                        }
                    }
                }
            }
            ui.add_space(12.0);
        });
    }

    fn show_search_tab(&mut self, ui: &mut Ui, library: &Library, settings: &Settings, stt: &mut SttController, now: f64) {
        let p = settings.theme.palette();

        // Live search input (works for both references & words/phrases)
        let (s_row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::hover());
        let s_rect = s_row.shrink2(vec2(10.0, 7.0));
        let s_resp = widgets::text_field(
            ui,
            p,
            s_rect,
            &mut self.search_input,
            "Search words or ref (e.g. shepherd, peace, Rom 8:28)…",
            Some(icons::search),
            false,
            false,
            Id::unique("op-desk-search"),
        );

        let query_str = self.search_input.trim().to_string();
        let parsed_ref = (!query_str.is_empty()).then(|| bible_core::reference::parse(&query_str)).flatten();
        if s_resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
            if let Some(r) = parsed_ref {
                self.set_verse(VerseRef::new(r.book, r.chapter, r.verse.unwrap_or(1)), now);
            }
        }

        ScrollArea::vertical().id_salt("op-search-scroll").auto_shrink([false, false]).show(ui, |ui| {
            // 1. Live Voice Suggestions section (when voice/paraphrase detection found candidates).
            if !self.voice_suggestions.is_empty() {
                let (hr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
                ui.painter().text(
                    pos2(hr.left() + 12.0, hr.center().y),
                    Align2::LEFT_CENTER,
                    "LIVE VOICE SUGGESTIONS",
                    theme::ui_bold(10.5),
                    p.accent,
                );
                let suggestions = self.voice_suggestions.clone();
                for (i, sug) in suggestions.iter().enumerate() {
                    if let Some(action) = paint_verse_action_card(
                        ui,
                        p,
                        &sug.label,
                        &format!("{} · {:.0}%", sug.source, (sug.score * 100.0).clamp(0.0, 100.0)),
                        &sug.snippet,
                        self.verse == sug.vref,
                        Id::unique(("op-vsug", i)),
                    ) {
                        match action {
                            CardAction::GoLive => self.set_verse(sug.vref, now),
                            CardAction::Queue => {
                                if !self.service_queue.contains(&sug.vref) {
                                    self.service_queue.push(sug.vref);
                                }
                            }
                        }
                    }
                }
                ui.add_space(6.0);
            }

            // 2. Instant direct reference match card if query parses as a reference.
            if let Some(r) = parsed_ref {
                let target = VerseRef::new(r.book, r.chapter, r.verse.unwrap_or(1));
                let label = format_vref(target);
                let snippet = local_index_translation(library, &settings.translation)
                    .and_then(|t| t.find(target).map(|v| truncate_utf8(&v.plain_text(), 110)))
                    .unwrap_or_else(|| "Click Go Live to project this passage.".into());
                if let Some(action) = paint_verse_action_card(
                    ui,
                    p,
                    &label,
                    "Direct Reference",
                    &snippet,
                    self.verse == target,
                    Id::unique("op-search-direct-ref"),
                ) {
                    match action {
                        CardAction::GoLive => self.set_verse(target, now),
                        CardAction::Queue => {
                            if !self.service_queue.contains(&target) {
                                self.service_queue.push(target);
                            }
                        }
                    }
                }
            }

            // 3. Full-text keyword search across the local Bible index.
            if query_str.len() >= 2 {
                if let Some(t) = local_index_translation(library, &settings.translation) {
                    let q = Query::parse(&query_str, false);
                    let hits = t.search_index().search(&t, &q, Scope::All);
                    let (hr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
                    ui.painter().text(
                        pos2(hr.left() + 12.0, hr.center().y),
                        Align2::LEFT_CENTER,
                        format!("MATCHES IN {} ({})", t.meta.abbrev, hits.len()),
                        theme::ui_bold(10.5),
                        p.ink_3,
                    );
                    if hits.is_empty() && parsed_ref.is_none() {
                        let locals = local_paraphrase_translations(library, &settings.translation);
                        let refs: Vec<&Translation> = locals.iter().map(|tr| tr.as_ref()).collect();
                        let lex_sugs = speech_match::suggest_verses(&refs, &query_str, Some(self.verse), 6);
                        let sem_hits = stt.semantic.search(&query_str, 8);
                        let para = build_hybrid_suggestions(&refs, &lex_sugs, &sem_hits, false, 5);
                        if para.is_empty() {
                            let (er, _) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover());
                            ui.painter().text(
                                er.center(),
                                Align2::CENTER_CENTER,
                                "No matches — try different keywords or a paraphrase.",
                                text::SMALL.font(),
                                p.ink_3,
                            );
                        } else {
                            let (ph, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
                            ui.painter().text(
                                pos2(ph.left() + 12.0, ph.center().y),
                                Align2::LEFT_CENTER,
                                if stt.semantic.is_ready() {
                                    "SEMANTIC & PARAPHRASE MATCHES"
                                } else {
                                    "PARAPHRASE / CONCEPT MATCHES"
                                },
                                theme::ui_bold(10.5),
                                p.accent,
                            );
                            for (i, sug) in para.iter().enumerate() {
                                if let Some(action) = paint_verse_action_card(
                                    ui,
                                    p,
                                    &sug.label,
                                    &format!("{} · {:.0}%", sug.source, sug.score * 100.0),
                                    &sug.snippet,
                                    self.verse == sug.vref,
                                    Id::unique(("op-para-hit", i)),
                                ) {
                                    match action {
                                        CardAction::GoLive => self.set_verse(sug.vref, now),
                                        CardAction::Queue => {
                                            if !self.service_queue.contains(&sug.vref) {
                                                self.service_queue.push(sug.vref);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    for (i, &idx) in hits.iter().take(40).enumerate() {
                        if let Some(v) = t.verse_view(idx) {
                            let vref = VerseRef::new(v.chapter.book(), v.chapter.chapter(), v.number);
                            let label = format_vref(vref);
                            let snippet = truncate_utf8(&v.plain_text(), 115);
                            if let Some(action) = paint_verse_action_card(
                                ui,
                                p,
                                &label,
                                &t.meta.abbrev,
                                &snippet,
                                self.verse == vref,
                                Id::unique(("op-search-hit", i, idx)),
                            ) {
                                match action {
                                    CardAction::GoLive => self.set_verse(vref, now),
                                    CardAction::Queue => {
                                        if !self.service_queue.contains(&vref) {
                                            self.service_queue.push(vref);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            } else if self.voice_suggestions.is_empty() {
                let (er, _) = ui.allocate_exact_size(vec2(ui.available_width(), 80.0), Sense::hover());
                ui.painter().text(
                    pos2(er.center().x, er.center().y - 10.0),
                    Align2::CENTER_CENTER,
                    "Type any word, phrase, or Bible reference",
                    theme::ui_medium(12.5),
                    p.ink_2,
                );
                ui.painter().text(
                    pos2(er.center().x, er.center().y + 12.0),
                    Align2::CENTER_CENTER,
                    "Live spoken suggestions also appear here automatically.",
                    text::SMALL.font(),
                    p.ink_3,
                );
            }
            ui.add_space(12.0);
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn show_service_tab(
        &mut self,
        ui: &mut Ui,
        library: &Library,
        settings: &Settings,
        stt: &mut SttController,
        now: f64,
        actions: &mut Vec<Action>,
    ) {
        let p = settings.theme.palette();

        ScrollArea::vertical().id_salt("op-service-scroll").auto_shrink([false, false]).show(ui, |ui| {
            // 1. Pinned Main Sermon Text
            let (hr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
            ui.painter().text(
                pos2(hr.left() + 12.0, hr.center().y),
                Align2::LEFT_CENTER,
                "MAIN SERMON TEXT",
                theme::ui_bold(10.5),
                p.ink_3,
            );
            let (mr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover());
            let card = mr.shrink2(vec2(10.0, 2.0));
            ui.painter().rect_filled(card, 8.0, p.sidebar);
            ui.painter().rect_stroke(card, 8.0, Stroke::new(1.0, p.border), egui::StrokeKind::Inside);
            if let Some(main_v) = self.main_text {
                ui.painter().text(
                    pos2(card.left() + 12.0, card.center().y),
                    Align2::LEFT_CENTER,
                    format_vref(main_v),
                    theme::ui_semibold(13.0),
                    p.ink,
                );
                let (cr, cresp) = Button::new(Kind::Ghost, "Clear")
                    .small()
                    .show_right(ui, p, card.right() - 8.0, card.center().y, Id::unique("op-main-clear"));
                let (_, rresp) = Button::new(Kind::Primary, "Return")
                    .small()
                    .show_right(ui, p, cr.left() - 6.0, card.center().y, Id::unique("op-main-return"));
                if rresp.clicked() {
                    self.return_to_main_text(now);
                } else if cresp.clicked() {
                    self.main_text = None;
                }
            } else {
                ui.painter().text(
                    pos2(card.left() + 12.0, card.center().y),
                    Align2::LEFT_CENTER,
                    "No main text pinned yet",
                    text::SMALL.font(),
                    p.ink_3,
                );
                let (_, presp) = Button::new(Kind::Secondary, &format!("Pin {}", format_vref(self.verse)))
                    .small()
                    .show_right(ui, p, card.right() - 8.0, card.center().y, Id::unique("op-main-pin-now"));
                if presp.clicked() {
                    self.pin_main_text();
                }
            }

            // 2. Persisted Service Playlist (& contextual online cache preload)
            let is_online = library
                .get(&settings.translation)
                .is_some_and(|e| matches!(e.kind, EntryKind::Online(_)));
            ui.add_space(6.0);
            let (qh, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
            ui.painter().text(
                pos2(qh.left() + 12.0, qh.center().y),
                Align2::LEFT_CENTER,
                if is_online {
                    "SERVICE PLAYLIST (PRELOAD CACHE)"
                } else {
                    "SERVICE PLAYLIST"
                },
                theme::ui_bold(10.5),
                p.ink_3,
            );
            let (add_row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
            let (add_btn_r, add_resp) = Button::new(Kind::Secondary, "Add")
                .small()
                .show_right(ui, p, add_row.right() - 10.0, add_row.center().y, Id::unique("op-svc-add"));
            let input_rect = Rect::from_min_max(
                pos2(add_row.left() + 10.0, add_row.top() + 4.0),
                pos2(add_btn_r.left() - 6.0, add_row.bottom() - 4.0),
            );
            let inp_resp = widgets::text_field(
                ui,
                p,
                input_rect,
                &mut self.service_input,
                "John 3:16, Ps 23:1, Rom 8:28…",
                None,
                false,
                false,
                Id::unique("op-svc-input"),
            );
            if add_resp.clicked() || (inp_resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))) {
                let raw = std::mem::take(&mut self.service_input);
                self.add_service_passages(&raw);
            }

            let (act_row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
            let mut ax = act_row.left() + 10.0;
            if is_online {
                let (pr_r, pre_resp) = Button::new(Kind::Primary, "Preload Cache")
                    .small()
                    .enabled(!self.service_queue.is_empty() || self.main_text.is_some())
                    .show_left(ui, p, ax, act_row.center().y, Id::unique("op-svc-preload"));
                if pre_resp.clicked() {
                    self.preload_service_queue(library, &settings.translation);
                }
                ax = pr_r.right() + 6.0;
            }
            let (_, qcur_resp) = Button::new(Kind::Secondary, "+ Current Verse")
                .small()
                .show_left(ui, p, ax, act_row.center().y, Id::unique("op-svc-add-cur"));
            if qcur_resp.clicked() && !self.service_queue.contains(&self.verse) {
                self.service_queue.push(self.verse);
            }
            if !self.service_queue.is_empty() {
                let (_, clr_resp) = Button::new(Kind::Ghost, "Clear")
                    .small()
                    .show_right(ui, p, act_row.right() - 10.0, act_row.center().y, Id::unique("op-svc-clear"));
                if clr_resp.clicked() {
                    self.service_queue.clear();
                    self.preload_notice = None;
                }
            }

            if let Some(notice) = &self.preload_notice {
                let (nr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
                ui.painter().text(
                    pos2(nr.left() + 12.0, nr.center().y),
                    Align2::LEFT_CENTER,
                    notice,
                    text::SMALL.font(),
                    p.ink_2,
                );
            }

            let preview_tr = local_index_translation(library, &settings.translation);
            let mut remove_idx = None;
            let mut move_up_idx = None;
            let mut move_down_idx = None;
            let queue_copy = self.service_queue.clone();
            let q_len = queue_copy.len();
            for (i, vref) in queue_copy.iter().enumerate() {
                let (row_r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 52.0), Sense::click());
                let card = row_r.shrink2(vec2(10.0, 2.0));
                let is_live = *vref == self.verse;
                ui.painter().rect_filled(
                    card,
                    7.0,
                    if is_live {
                        p.accent_soft
                    } else if resp.hovered() {
                        p.fill
                    } else {
                        p.sidebar
                    },
                );
                if is_live {
                    ui.painter().rect_stroke(card, 7.0, Stroke::new(1.0, p.accent), egui::StrokeKind::Inside);
                }
                let (del_r, del_resp) = Button::new(Kind::Ghost, "×")
                    .small()
                    .show_right(ui, p, card.right() - 4.0, card.center().y, Id::unique(("op-svc-del", i)));
                let dn_rect = Rect::from_center_size(pos2(del_r.left() - 12.0, card.center().y), vec2(20.0, 22.0));
                let up_rect = Rect::from_center_size(pos2(dn_rect.left() - 12.0, card.center().y), vec2(20.0, 22.0));
                let can_up = i > 0;
                let can_dn = i + 1 < q_len;
                let up_resp = ui.interact(up_rect, Id::unique(("op-svc-up", i)), Sense::click());
                if can_up && up_resp.hovered() {
                    ui.painter().rect_filled(up_rect, 5.0, p.fill);
                }
                icons::chevron_up(
                    ui.painter(),
                    Rect::from_center_size(up_rect.center(), vec2(12.0, 12.0)),
                    if can_up { p.ink_2 } else { p.ink_3.gamma_multiply(0.35) },
                );
                let dn_resp = ui.interact(dn_rect, Id::unique(("op-svc-dn", i)), Sense::click());
                if can_dn && dn_resp.hovered() {
                    ui.painter().rect_filled(dn_rect, 5.0, p.fill);
                }
                icons::chevron_down(
                    ui.painter(),
                    Rect::from_center_size(dn_rect.center(), vec2(12.0, 12.0)),
                    if can_dn { p.ink_2 } else { p.ink_3.gamma_multiply(0.35) },
                );

                let text_w = (up_rect.left() - card.left() - 18.0).max(60.0);
                let ref_lbl = if is_live {
                    format!("{} · LIVE", format_vref(*vref))
                } else {
                    format_vref(*vref)
                };
                ui.painter().text(
                    pos2(card.left() + 12.0, card.top() + 15.0),
                    Align2::LEFT_CENTER,
                    ref_lbl,
                    if is_live { theme::ui_semibold(12.5) } else { theme::ui_medium(12.5) },
                    if is_live { p.accent } else { p.ink },
                );
                let snippet = preview_tr
                    .as_ref()
                    .and_then(|t| t.find(*vref).map(|v| v.plain_text()))
                    .unwrap_or_else(|| "Click to project live".into());
                let snip_elided = crate::pages::elide(ui.painter(), &snippet, &text::SMALL.font(), text_w);
                ui.painter().text(
                    pos2(card.left() + 12.0, card.bottom() - 13.0),
                    Align2::LEFT_CENTER,
                    snip_elided,
                    text::SMALL.font(),
                    p.ink_3,
                );

                if del_resp.clicked() {
                    remove_idx = Some(i);
                } else if can_up && up_resp.clicked() {
                    move_up_idx = Some(i);
                } else if can_dn && dn_resp.clicked() {
                    move_down_idx = Some(i);
                } else if resp.clicked() {
                    self.set_verse(*vref, now);
                }
            }
            if let Some(idx) = remove_idx {
                self.service_queue.remove(idx);
            } else if let Some(idx) = move_up_idx {
                self.service_queue.swap(idx - 1, idx);
            } else if let Some(idx) = move_down_idx {
                self.service_queue.swap(idx, idx + 1);
            }

            // 3. Recent Passage History Stack
            ui.add_space(10.0);
            let (hh, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
            ui.painter().text(
                pos2(hh.left() + 12.0, hh.center().y),
                Align2::LEFT_CENTER,
                "RECENT PASSAGES (HISTORY)",
                theme::ui_bold(10.5),
                p.ink_3,
            );
            let mut hist: Vec<VerseRef> = self.verse_history.iter().rev().copied().collect();
            if let Some(swap) = self.correlation_swap
                && swap != self.verse
                && !hist.contains(&swap)
            {
                hist.insert(0, swap);
            }
            if !hist.is_empty() {
                let (_, b_resp) = Button::new(Kind::Secondary, "← Back")
                    .small()
                    .show_right(ui, p, hh.right() - 10.0, hh.center().y, Id::unique("op-hist-back"));
                if b_resp.clicked() {
                    self.go_back_history(now);
                }
            }

            if hist.is_empty() {
                let (er, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
                ui.painter().text(
                    pos2(er.left() + 12.0, er.center().y),
                    Align2::LEFT_CENTER,
                    "Passages you jump from appear here for 1-click return.",
                    text::SMALL.font(),
                    p.ink_3,
                );
            } else {
                for (i, vref) in hist.iter().enumerate() {
                    let (row_r, resp) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
                    let card = row_r.shrink2(vec2(10.0, 2.0));
                    if resp.hovered() {
                        ui.painter().rect_filled(card, 7.0, p.fill);
                    }
                    ui.painter().text(
                        pos2(card.left() + 12.0, card.center().y),
                        Align2::LEFT_CENTER,
                        format_vref(*vref),
                        theme::ui_medium(12.5),
                        p.ink_2,
                    );
                    if resp.clicked() {
                        self.set_verse(*vref, now);
                    }
                    let _ = i;
                }
            }
            // 4. Sermon Recording & 6-Hour Staged Clean Transcription
            ui.add_space(10.0);
            let (sh, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
            ui.painter().text(
                pos2(sh.left() + 12.0, sh.center().y),
                Align2::LEFT_CENTER,
                "SERMON RECORDING & STAGED TRANSCRIPT",
                theme::ui_bold(10.5),
                p.ink_3,
            );
            let (folder_r, open_resp) = Button::new(Kind::Ghost, "Folder")
                .small()
                .show_right(ui, p, sh.right() - 10.0, sh.center().y, Id::unique("op-sermon-folder"));
            if open_resp.clicked() {
                let dir = sermon::sermons_root(library.data_dir());
                let _ = std::fs::create_dir_all(&dir);
                crate::app::reveal(&dir);
            }
            let (_, lib_resp) = Button::new(Kind::Ghost, "Library")
                .small()
                .show_right(ui, p, folder_r.left() - 4.0, sh.center().y, Id::unique("op-sermon-library"));
            if lib_resp.clicked() {
                let ctx_exit = ui.ctx().clone();
                if !stt.is_recording() {
                    stt.stop();
                }
                self.exit(&ctx_exit);
                actions.push(Action::OpenPage(crate::pages::Page::Sermons));
            }

            let ctx = ui.ctx().clone();
            let (rc_row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover());
            let rc_card = rc_row.shrink2(vec2(10.0, 2.0));
            ui.painter().rect_filled(rc_card, 8.0, p.sidebar);
            ui.painter().rect_stroke(rc_card, 8.0, Stroke::new(1.0, p.border), egui::StrokeKind::Inside);
            if stt.is_recording() {
                let elapsed = sermon::format_hms(stt.recording_elapsed_secs());
                let parts = stt.recording_part_count().max(1);
                ui.painter().text(
                    pos2(rc_card.left() + 12.0, rc_card.center().y),
                    Align2::LEFT_CENTER,
                    format!("• REC {elapsed} · Part {parts} ({})", settings.stt_source_mode.short_label()),
                    theme::ui_semibold(12.5),
                    p.accent,
                );
                let (_, stop_resp) = Button::new(Kind::Primary, "Stop & Export")
                    .small()
                    .show_right(ui, p, rc_card.right() - 8.0, rc_card.center().y, Id::unique("op-svc-rec-stop"));
                if stop_resp.clicked() {
                    self.toggle_recording(&ctx, library, settings, stt);
                }
            } else {
                ui.painter().text(
                    pos2(rc_card.left() + 12.0, rc_card.center().y),
                    Align2::LEFT_CENTER,
                    format!("Source: {}", settings.stt_source_mode.short_label()),
                    text::SMALL.font(),
                    p.ink_2,
                );
                let (_, start_resp) = Button::new(Kind::Secondary, "• Record Sermon")
                    .small()
                    .show_right(ui, p, rc_card.right() - 8.0, rc_card.center().y, Id::unique("op-svc-rec-start"));
                if start_resp.clicked() {
                    self.toggle_recording(&ctx, library, settings, stt);
                }
            }

            // Active staged batch transcription progress bar.
            if let Some(bp) = stt.batch_progress().cloned() {
                let (pr_row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 50.0), Sense::hover());
                let card = pr_row.shrink2(vec2(10.0, 2.0));
                ui.painter().rect_filled(card, 8.0, p.accent_soft);
                ui.painter().rect_stroke(card, 8.0, Stroke::new(1.0, p.accent), egui::StrokeKind::Inside);
                let (_, cancel_resp) = Button::new(Kind::Ghost, "Cancel")
                    .small()
                    .show_right(ui, p, card.right() - 6.0, card.top() + 16.0, Id::unique("op-batch-cancel"));
                if cancel_resp.clicked() {
                    stt.cancel_batch();
                }
                let txt = crate::pages::elide(
                    ui.painter(),
                    &bp.summary(),
                    &text::SMALL.font(),
                    (card.width() - 84.0).max(60.0),
                );
                ui.painter().text(
                    pos2(card.left() + 10.0, card.top() + 14.0),
                    Align2::LEFT_CENTER,
                    txt,
                    text::SMALL.font(),
                    p.ink,
                );
                let bar = Rect::from_min_size(
                    pos2(card.left() + 10.0, card.bottom() - 12.0),
                    vec2((card.width() - 20.0).max(40.0), 5.0),
                );
                ui.painter().rect_filled(bar, 2.5, p.fill);
                ui.painter().rect_filled(
                    Rect::from_min_size(bar.min, vec2(bar.width() * bp.fraction(), 5.0)),
                    2.5,
                    p.accent,
                );
            }

            if let Some(notice) = &stt.last_sermon_notice {
                let (nr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
                let line = crate::pages::elide(
                    ui.painter(),
                    notice,
                    &text::SMALL.font(),
                    (nr.width() - 24.0).max(40.0),
                );
                ui.painter().text(
                    pos2(nr.left() + 12.0, nr.center().y),
                    Align2::LEFT_CENTER,
                    line,
                    text::SMALL.font(),
                    p.ink_2,
                );
            }

            if let Some(pending_dir) = stt.pending_clean_prompt.clone()
                && stt.batch_progress().is_none()
            {
                let (hr_row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover());
                let card = hr_row.shrink2(vec2(10.0, 2.0));
                ui.painter().rect_filled(card, 8.0, p.accent_soft);
                ui.painter().rect_stroke(card, 8.0, Stroke::new(1.0, p.accent), egui::StrokeKind::Inside);
                let (dis_r, dis_resp) = Button::new(Kind::Ghost, "×")
                    .small()
                    .show_right(ui, p, card.right() - 4.0, card.center().y, Id::unique("op-handoff-dismiss"));
                let (run_r, run_resp) = Button::new(Kind::Primary, "Clean Transcribe")
                    .small()
                    .show_right(ui, p, dis_r.left() - 4.0, card.center().y, Id::unique("op-handoff-run"));
                let msg = crate::pages::elide(
                    ui.painter(),
                    "Recording saved — run clean transcript?",
                    &text::SMALL.font(),
                    (run_r.left() - card.left() - 16.0).max(50.0),
                );
                ui.painter().text(
                    pos2(card.left() + 10.0, card.center().y),
                    Align2::LEFT_CENTER,
                    msg,
                    text::SMALL.font(),
                    p.ink,
                );
                if run_resp.clicked() {
                    let wake_ctx = ctx.clone();
                    stt.start_staged_transcription(
                        library.data_dir().to_path_buf(),
                        pending_dir,
                        settings.stt_model,
                        move || wake_ctx.request_repaint(),
                    );
                } else if dis_resp.clicked() {
                    stt.pending_clean_prompt = None;
                }
            }

            let recent = stt.recent_sermons(library.data_dir()).to_vec();
            let mut transcribe_dir: Option<std::path::PathBuf> = None;
            for (i, item) in recent.iter().take(6).enumerate() {
                let (row_r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover());
                let card = row_r.shrink2(vec2(10.0, 2.0));
                ui.painter().rect_filled(card, 7.0, p.sidebar);
                let meta = format!(
                    "{} · {} part{}{}",
                    sermon::format_hms(item.duration_secs),
                    item.part_count,
                    if item.part_count == 1 { "" } else { "s" },
                    if item.has_clean_transcript { " · Clean" } else { "" }
                );
                let title_elided = crate::pages::elide(
                    ui.painter(),
                    &item.title,
                    &theme::ui_medium(12.0),
                    (card.width() - 168.0).max(60.0),
                );
                ui.painter().text(
                    pos2(card.left() + 10.0, card.top() + 13.0),
                    Align2::LEFT_CENTER,
                    title_elided,
                    theme::ui_medium(12.0),
                    p.ink,
                );
                ui.painter().text(
                    pos2(card.left() + 10.0, card.bottom() - 11.0),
                    Align2::LEFT_CENTER,
                    meta,
                    text::SMALL.font(),
                    p.ink_3,
                );
                let (fr, fresp) = Button::new(Kind::Ghost, "Open")
                    .small()
                    .show_right(ui, p, card.right() - 4.0, card.center().y, Id::unique(("op-sermon-open", i)));
                if fresp.clicked() {
                    crate::app::reveal(&item.dir);
                }
                let (_, tr_resp) = Button::new(
                    if item.has_clean_transcript { Kind::Ghost } else { Kind::Secondary },
                    "Clean Transcribe",
                )
                .small()
                .enabled(stt.batch_progress().is_none())
                .show_right(ui, p, fr.left() - 4.0, card.center().y, Id::unique(("op-sermon-batch", i)));
                if tr_resp.clicked() {
                    transcribe_dir = Some(item.dir.clone());
                }
            }
            if let Some(dir) = transcribe_dir {
                let wake_ctx = ctx.clone();
                stt.start_staged_transcription(
                    library.data_dir().to_path_buf(),
                    dir,
                    settings.stt_model,
                    move || wake_ctx.request_repaint(),
                );
            }
            ui.add_space(12.0);
        });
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

        let (para_r, para_resp) = Button::new(
            if settings.stt_paraphrase_mode == ParaphraseMode::ConfirmOnly {
                Kind::Ghost
            } else {
                Kind::Secondary
            },
            settings.stt_paraphrase_mode.short_label(),
        )
        .small()
        .show_right(ui, p, rx, row1_y, Id::unique("op-stt-para-mode"));
        if para_resp.clicked() {
            settings.stt_paraphrase_mode = settings.stt_paraphrase_mode.next();
        }
        rx = para_r.left() - 6.0;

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

        // Actionable OS Permission / Audio Error Banner inside Operator Console.
        if let SttStatus::Error(err_msg) = stt.status.clone() {
            let bar = Rect::from_min_size(pos2(left, row2_y), vec2((right - left).max(120.0), 36.0));
            ui.painter().rect_filled(bar, 8.0, p.accent_soft);
            ui.painter().rect_stroke(bar, 8.0, Stroke::new(1.0, p.accent), egui::StrokeKind::Inside);
            let (dis_r, dis_resp) = Button::new(Kind::Ghost, "×")
                .small()
                .show_right(ui, p, bar.right() - 6.0, bar.center().y, Id::unique("op-stt-err-dismiss"));
            let (sys_r, sys_resp) = Button::new(Kind::Primary, "Open System Settings")
                .small()
                .show_right(ui, p, dis_r.left() - 6.0, bar.center().y, Id::unique("op-stt-err-settings"));
            let msg_elided = crate::pages::elide(
                ui.painter(),
                &err_msg,
                &text::SMALL.font(),
                (sys_r.left() - bar.left() - 18.0).max(60.0),
            );
            ui.painter().text(
                pos2(bar.left() + 10.0, bar.center().y),
                Align2::LEFT_CENTER,
                msg_elided,
                text::SMALL.font(),
                p.ink,
            );
            if sys_resp.clicked() {
                crate::stt::open_os_audio_privacy_settings(settings.stt_source_mode, &err_msg);
            } else if dis_resp.clicked() {
                stt.status = SttStatus::Idle;
            }
            return;
        }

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

        // 6-second Auto-Paraphrase Recovery Bar ([Undo (Z)] + [2] / [3] alternate picks).
        if let Some(rec) = self.auto_recovery.clone() {
            let bar = Rect::from_min_size(pos2(left, row2_y), vec2((right - left).max(120.0), 34.0));
            ui.painter().rect_filled(bar, 8.0, p.accent_soft);
            ui.painter().rect_stroke(bar, 8.0, Stroke::new(1.0, p.accent), egui::StrokeKind::Inside);
            let (dis_r, dis_resp) = Button::new(Kind::Ghost, "×").small().show_right(
                ui,
                p,
                bar.right() - 6.0,
                bar.center().y,
                Id::unique("op-rec-dismiss"),
            );
            let mut x = bar.left() + 10.0;
            let lbl = format!("Auto-projected {}", rec.projected_label);
            let lg = ui.painter().layout_no_wrap(lbl, theme::ui_semibold(12.0), p.ink);
            ui.painter().galley(pos2(x, bar.center().y - lg.size().y * 0.5), lg.clone(), p.ink);
            x += lg.size().x + 10.0;

            let (ur, uresp) = Button::new(Kind::Secondary, "Undo (Z)").small().show_left(
                ui,
                p,
                x,
                bar.center().y,
                Id::unique("op-rec-undo"),
            );
            x = ur.right() + 6.0;
            let mut chosen_alt = None;
            for (ai, alt) in rec.alternates.iter().take(2).enumerate() {
                let albl = format!("[{}] {}", ai + 2, alt.label);
                let (ar, aresp) = Button::new(Kind::Ghost, &albl).small().show_left(
                    ui,
                    p,
                    x,
                    bar.center().y,
                    Id::unique(("op-rec-alt", ai)),
                );
                if aresp.clicked() {
                    chosen_alt = Some(ai);
                }
                x = ar.right() + 4.0;
                if x + 80.0 > dis_r.left() {
                    break;
                }
            }
            if dis_resp.clicked() {
                self.auto_recovery = None;
            } else if uresp.clicked() {
                self.undo_auto_paraphrase(now);
            } else if let Some(ai) = chosen_alt {
                self.select_recovery_alternate(ai, now);
            }
            let secs_left = (rec.expires_at - now).max(0.0).ceil() as u32;
            let sub = format!(
                "Press Z to restore {} · or 2–3 for alternates ({secs_left}s)",
                format_vref(rec.previous_verse)
            );
            let sub_elided = crate::pages::elide(
                ui.painter(),
                &sub,
                &text::SMALL.font(),
                (right - left).max(80.0),
            );
            ui.painter().text(pos2(left, bar.bottom() + 6.0), Align2::LEFT_TOP, sub_elided, text::SMALL.font(), p.ink_3);
            return;
        }

        // Tier-2 Instant Top-3 Paraphrase Quick-Pick Bar ([1] [2] [3] + inline verse preview + Dismiss).
        if !self.quick_picks.is_empty() {
            let bar = Rect::from_min_size(pos2(left, row2_y), vec2((right - left).max(120.0), 34.0));
            ui.painter().rect_filled(bar, 8.0, p.accent_soft);
            ui.painter().rect_stroke(bar, 8.0, Stroke::new(1.0, p.accent), egui::StrokeKind::Inside);
            let (dis_r, dis_resp) = Button::new(Kind::Ghost, "×").small().show_right(
                ui,
                p,
                bar.right() - 6.0,
                bar.center().y,
                Id::unique("op-quick-dismiss"),
            );
            let picks = self.quick_picks.clone();
            let mut x = bar.left() + 8.0;
            let mut chosen = None;
            let mut hovered_idx: Option<usize> = None;
            for (idx, sug) in picks.iter().take(3).enumerate() {
                let pct = (sug.score * 100.0).round().clamp(0.0, 100.0) as u32;
                let label = format!("[{}] {} ({pct}%)", idx + 1, sug.label);
                let kind = if idx == 0 { Kind::Primary } else { Kind::Secondary };
                let (br, resp) = Button::new(kind, &label).small().show_left(
                    ui,
                    p,
                    x,
                    bar.center().y,
                    Id::unique(("op-quick-pick", idx)),
                );
                if resp.hovered() {
                    hovered_idx = Some(idx);
                }
                if resp.clicked() {
                    chosen = Some(idx);
                }
                x = br.right() + 6.0;
                if x + 90.0 > dis_r.left() {
                    break;
                }
            }
            if dis_resp.clicked() {
                self.quick_picks.clear();
            } else if let Some(idx) = chosen {
                self.select_quick_pick(idx, now);
            }
            let preview_sug = hovered_idx.and_then(|i| picks.get(i)).or_else(|| picks.first());
            let preview_line = if let Some(sug) = preview_sug {
                format!("{} — {}  ·  Press 1–3 to project", sug.label, sug.snippet)
            } else if !self.last_transcript.is_empty() {
                format!("Heard: \"{}\" · Press 1–3 to project", self.last_transcript)
            } else {
                "Press 1, 2, or 3 to project a match immediately".into()
            };
            let line_elided = crate::pages::elide(
                ui.painter(),
                &preview_line,
                &text::SMALL.font(),
                (right - left).max(80.0),
            );
            ui.painter().text(
                pos2(left, bar.bottom() + 6.0),
                Align2::LEFT_TOP,
                line_elided,
                text::SMALL.font(),
                p.ink_2,
            );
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
        // Semantic Paraphrase Engine compact status / 1-click install chip on the right.
        if stt.semantic.is_ready() {
            let w = widgets::badge_width(ui.painter(), widgets::BadgeKind::Success, "Semantic AI");
            widgets::badge(ui.painter(), p, right - w, row2_y + 8.0, widgets::BadgeKind::Success, "Semantic AI");
        } else if stt.semantic.is_busy() {
            let w = widgets::badge_width(ui.painter(), widgets::BadgeKind::Accent, "Semantic…");
            widgets::badge(ui.painter(), p, right - w, row2_y + 8.0, widgets::BadgeKind::Accent, "Semantic…");
        } else if !semantic::is_model_installed(library.data_dir()) {
            let (_, sem_resp) = Button::new(Kind::Ghost, "+ Semantic (~23 MB)")
                .small()
                .show_right(ui, p, right, row2_y + 8.0, Id::unique("op-stt-sem-install"));
            if sem_resp.clicked() {
                let wake_sem = ctx.clone();
                stt.semantic.start_install(library.data_dir().to_path_buf(), move || wake_sem.request_repaint());
            }
        }

        let transcript_line = if !self.last_transcript.is_empty() {
            format!("Heard: \"{}\"", self.last_transcript)
        } else if let Some(s) = &self.live_status {
            s.clone()
        } else {
            "Shortcuts: L Listen · R Record · / Jump · Z Back · M Main · Space/→ Next · B Blank · P Wheel".into()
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

/// Renders a high-contrast warm-red recording status pill (`• REC HH:MM:SS`) so active sermon
/// recording is visually unmistakable from LIVE and Listen states.
fn show_recording_pill_left(
    ui: &mut Ui,
    left: f32,
    cy: f32,
    label: &str,
    id: Id,
) -> (Rect, egui::Response) {
    let font = theme::ui_semibold(12.0);
    let g = ui.painter().layout_no_wrap(label.to_string(), font.clone(), Color32::WHITE);
    let w = (g.size().x + 20.0).ceil();
    let h = 26.0;
    let rect = Rect::from_min_size(pos2(left, cy - h * 0.5), vec2(w, h));
    let resp = ui.interact(rect, id, Sense::click());
    let bg = if resp.hovered() {
        Color32::from_rgb(0xB3, 0x2F, 0x2A)
    } else {
        Color32::from_rgb(0xCC, 0x39, 0x33)
    };
    ui.painter().rect_filled(rect, 7.0, bg);
    ui.painter().galley(pos2(rect.left() + 10.0, rect.center().y - g.size().y * 0.5), g, Color32::WHITE);
    (rect, resp)
}

fn plain_verse_text(v: &ResolvedVerse) -> String {
    v.translation.find(v.vref).map(|vv| vv.plain_text()).unwrap_or_default()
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

fn build_hybrid_suggestions(
    translations: &[&Translation],
    lex_sugs: &[speech_match::VerseSuggestion],
    sem_hits: &[(VerseRef, f32)],
    matched_exact: bool,
    limit: usize,
) -> Vec<VoiceSuggestion> {
    if sem_hits.is_empty() {
        return lex_sugs
            .iter()
            .take(limit)
            .map(|s| VoiceSuggestion {
                vref: s.verse,
                label: format_vref(s.verse),
                snippet: truncate_utf8(&s.snippet, 125),
                score: s.score,
                source: if matched_exact { "Quote" } else { "Paraphrase" },
            })
            .collect();
    }

    let lex_pairs: Vec<(VerseRef, f32)> = lex_sugs.iter().map(|s| (s.verse, s.score)).collect();
    let fused = semantic::fuse_hybrid_scores(&lex_pairs, sem_hits, limit);
    fused
        .into_iter()
        .map(|(vref, score, label_src)| {
            let snippet = lex_sugs
                .iter()
                .find(|s| s.verse == vref)
                .map(|s| s.snippet.clone())
                .or_else(|| {
                    translations
                        .iter()
                        .find_map(|t| t.find(vref).map(|v| v.plain_text()))
                })
                .unwrap_or_default();
            VoiceSuggestion {
                vref,
                label: format_vref(vref),
                snippet: truncate_utf8(&snippet, 125),
                score,
                source: if matched_exact && label_src == "Paraphrase" { "Quote" } else { label_src },
            }
        })
        .collect()
}

fn local_paraphrase_translations(library: &Library, active_id: &str) -> Vec<Arc<Translation>> {
    let mut ids: Vec<&str> = Vec::new();
    if let Some(entry) = library.get(active_id)
        && !matches!(entry.kind, EntryKind::Online(_))
    {
        ids.push(active_id);
    }
    for fallback in ["bsb", "web", "kjv"] {
        if !ids.contains(&fallback) {
            ids.push(fallback);
        }
    }
    let mut out = Vec::new();
    for id in ids {
        if let Ok(t) = library.load(id) {
            out.push(t);
            if out.len() >= 3 {
                break;
            }
        }
    }
    out
}

fn format_vref(vref: VerseRef) -> String {
    format!("{} {}:{}", vref.book.ref_name(), vref.chapter, vref.verse)
}

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut cut = max_bytes;
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}…", &s[..cut])
}

fn show_translation_popup(
    resp: &egui::Response,
    p: &Palette,
    library: &Library,
    settings: &mut Settings,
    actions: &mut Vec<Action>,
) {
    crate::menu::popup(resp, p).show(|ui| {
        ui.set_min_width(230.0);
        ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
            for entry in library.entries() {
                let id = &entry.meta.id;
                let suffix = match entry.kind {
                    EntryKind::Online(_) => " · Online",
                    _ => "",
                };
                let label = format!("{} ({}){}", entry.meta.name, entry.meta.abbrev, suffix);
                let selected = *id == settings.translation;
                if ui.selectable_label(selected, label).clicked() {
                    settings.translation = id.clone();
                    actions.push(Action::SetTranslation(id.clone()));
                }
            }
        });
    });
}

enum CardAction {
    GoLive,
    Queue,
}

fn paint_verse_action_card(
    ui: &mut Ui,
    p: &Palette,
    title: &str,
    meta: &str,
    snippet: &str,
    is_live: bool,
    id: Id,
) -> Option<CardAction> {
    let row_w = (ui.available_width() - 20.0).max(160.0);
    let mut job = LayoutJob::default();
    job.wrap.max_width = (row_w - 24.0).max(100.0);
    job.append(
        snippet,
        0.0,
        TextFormat {
            font_id: FontId::new(12.5, theme::family(SERIF)),
            color: p.ink_2,
            ..Default::default()
        },
    );
    let galley = ui.painter().layout_job(job);
    let card_h = (galley.size().y + 42.0).max(66.0);
    let (outer, resp) = ui.allocate_exact_size(vec2(ui.available_width(), card_h + 6.0), Sense::click());
    let card = outer.shrink2(vec2(10.0, 3.0));
    ui.painter().rect_filled(
        card,
        8.0,
        if is_live {
            p.accent_soft
        } else if resp.hovered() {
            p.fill
        } else {
            p.sidebar
        },
    );
    ui.painter().rect_stroke(
        card,
        8.0,
        Stroke::new(1.0, if is_live { p.accent } else { p.border }),
        egui::StrokeKind::Inside,
    );

    let header_y = card.top() + 16.0;
    ui.painter().text(
        pos2(card.left() + 10.0, header_y),
        Align2::LEFT_CENTER,
        title,
        theme::ui_semibold(12.5),
        if is_live { p.accent } else { p.ink },
    );
    let (qr, qresp) = Button::new(Kind::Ghost, "+ Queue")
        .small()
        .show_right(ui, p, card.right() - 6.0, header_y, id.with("queue"));
    let (_, lresp) = Button::new(Kind::Primary, "Go Live")
        .small()
        .show_right(ui, p, qr.left() - 4.0, header_y, id.with("live"));
    let meta_x = card.left() + 10.0 + ui.painter().layout_no_wrap(title.into(), theme::ui_semibold(12.5), p.ink).size().x + 8.0;
    if meta_x + 40.0 < qr.left() - 62.0 {
        ui.painter().text(
            pos2(meta_x, header_y),
            Align2::LEFT_CENTER,
            meta,
            text::SMALL.font(),
            p.ink_3,
        );
    }

    ui.painter().galley(pos2(card.left() + 10.0, card.top() + 30.0), galley, p.ink_2);

    if qresp.clicked() {
        Some(CardAction::Queue)
    } else if lresp.clicked() || resp.clicked() {
        Some(CardAction::GoLive)
    } else {
        None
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
            let wheel_bottom =
                rect.bottom() - h * if !current.copyright.is_empty() && !is_monitor_preview { 0.088 } else { 0.060 };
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
                        // Neutral soft ink (no dimmed red-letter) keeps adjacent verses cleanly legible on projectors.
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
                        let prev_galley = wheel_painter.layout_job(prev_job);
                        let prev_top = active_top - gap_y - prev_galley.size().y;
                        wheel_painter.galley(pos2(cx, prev_top), prev_galley, prev_colors.ink);
                    }

                    // Next verse (curving cleanly in below the focused verse so speaker can read straight into it).
                    if let Some(next_v) = next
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
        let mut actions = Vec::new();
        // 1. Spoken accented reference jumps immediately when auto-jump is on.
        p.process_transcript(&lib, &mut settings, "let us open to salm twenty three verse one", true, 1.0, &mut actions);
        assert_eq!(p.verse, VerseRef::new(BookId(18), 23, 1));

        // 2. Speaker reads the first half of Psalm 23:1 -> stays on 23:1 while tracking progress.
        p.process_transcript(&lib, &mut settings, "the lord is my shepherd", false, 2.0, &mut actions);
        assert_eq!(p.verse, VerseRef::new(BookId(18), 23, 1));
        assert!(p.tracker.progress() > 0.4);

        // Speaker finishes 23:1 and starts reading the faded preview of 23:2 -> seamlessly advances to 23:2!
        p.process_transcript(&lib, &mut settings, "i shall not want he maketh me to lie down", false, 3.5, &mut actions);
        assert_eq!(p.verse, VerseRef::new(BookId(18), 23, 2));

        // 3. When auto-jump is off (Confirm mode), a spoken reference queues a PendingJump banner instead of jumping.
        settings.stt_auto_jump = false;
        p.process_transcript(&lib, &mut settings, "turn to romans chapter eight verse twenty eight", true, 6.0, &mut actions);
        assert_eq!(p.verse, VerseRef::new(BookId(18), 23, 2));
        let pending = p.pending_jump.as_ref().expect("expected confirmation banner");
        assert_eq!(pending.vref, VerseRef::new(BookId(44), 8, 28));
    }

    #[test]
    fn presenter_versatile_voice_commands_and_paraphrase_suggestions() {
        let lib = test_library();
        let mut settings = Settings::default();
        settings.translation = "kjv".into();
        settings.stt_auto_jump = true;
        settings.stt_auto_advance = true;

        let mut p = Presenter::default();
        let mut actions = Vec::new();

        // Pin John 3:16 as main text, jump to Romans 8:28, then use voice commands to navigate!
        let jn3_16 = VerseRef::new(BookId(42), 3, 16);
        p.set_verse(jn3_16, 1.0);
        p.pin_main_text();

        p.process_transcript(&lib, &mut settings, "turn to romans 8 verse 28", true, 2.0, &mut actions);
        assert_eq!(p.verse, VerseRef::new(BookId(44), 8, 28));

        // "go back to verse 3" -> Romans 8:3
        p.process_transcript(&lib, &mut settings, "go back to verse three", true, 3.0, &mut actions);
        assert_eq!(p.verse, VerseRef::new(BookId(44), 8, 3));

        // "go back to our main text" -> returns to pinned John 3:16
        p.process_transcript(&lib, &mut settings, "let us go back to our main text", true, 4.0, &mut actions);
        assert_eq!(p.verse, jn3_16);

        // "hold here" locks auto-advance; "clear the screen" blanks stage; "switch to WEB" switches translation!
        p.process_transcript(&lib, &mut settings, "hold here", true, 5.0, &mut actions);
        assert!(p.advance_locked);
        p.process_transcript(&lib, &mut settings, "clear the screen", true, 6.0, &mut actions);
        assert!(p.blackout);
        p.process_transcript(&lib, &mut settings, "switch to web", true, 7.0, &mut actions);
        assert_eq!(settings.translation, "web");

        // Spoken paraphrase populates Top-3 live suggestions without blindly hijacking the projector
        p.process_transcript(
            &lib,
            &mut settings,
            "jesus says do not worry about tomorrow because tomorrow has trouble",
            true,
            10.0,
            &mut actions,
        );
        assert!(
            p.voice_suggestions.iter().any(|s| s.vref == VerseRef::new(BookId(39), 6, 34)),
            "expected Matthew 6:34 in live Operator voice_suggestions, got {:?}",
            p.voice_suggestions.iter().map(|s| s.vref).collect::<Vec<_>>()
        );
    }

    #[test]
    fn operator_main_text_history_and_service_queue_preload() {
        let lib = test_library();
        let mut p = Presenter::default();

        // Set initial passage & pin as Main Sermon Text
        let jn3_16 = VerseRef::new(BookId(42), 3, 16);
        let rom8_28 = VerseRef::new(BookId(44), 8, 28);
        let ps23_1 = VerseRef::new(BookId(18), 23, 1);

        p.set_verse(jn3_16, 1.0);
        p.pin_main_text();
        assert_eq!(p.main_text, Some(jn3_16));

        // Jump to cross-references -> history records previous passages
        p.set_verse(rom8_28, 2.0);
        p.set_verse(ps23_1, 3.0);
        assert_eq!(p.verse_history, vec![jn3_16, rom8_28]);

        // Go back through history
        assert!(p.go_back_history(4.0));
        assert_eq!(p.verse, rom8_28);
        assert!(p.return_to_main_text(5.0));
        assert_eq!(p.verse, jn3_16);

        // Parse multi-passage Service Queue and preload into cache
        let added = p.add_service_passages("John 3:16, Ps 23:1; Rom 8:28, Ps 23:1");
        assert_eq!(added, 3);
        let (ready, pending) = p.preload_service_queue(&lib, "kjv");
        assert_eq!(ready, 3);
        assert_eq!(pending, 0);
        assert!(p.preload_notice.as_deref().unwrap_or("").contains("ready offline"));
    }

    #[test]
    fn voice_next_and_prev_never_double_skip_across_interim_and_final() {
        let lib = test_library();
        let mut settings = Settings::default();
        settings.translation = "kjv".into();
        settings.stt_auto_jump = true;
        settings.stt_auto_advance = true;

        let mut p = Presenter::default();
        let mut actions = Vec::new();
        p.set_verse(VerseRef::new(BookId(42), 3, 16), 1.0); // John 3:16

        // Interim + Final for "go to the next verse" MUST advance ONLY 1 verse (3:16 -> 3:17), NOT 2!
        p.process_transcript(&lib, &mut settings, "go to the next verse", false, 2.0, &mut actions);
        assert_eq!(p.verse, VerseRef::new(BookId(42), 3, 17));
        p.process_transcript(&lib, &mut settings, "go to the next verse", true, 2.6, &mut actions);
        assert_eq!(p.verse, VerseRef::new(BookId(42), 3, 17), "final must not double-skip!");

        // Second deliberate "next" utterance immediately after MUST advance 1 verse (3:17 -> 3:18)!
        p.process_transcript(&lib, &mut settings, "next", false, 3.5, &mut actions);
        assert_eq!(p.verse, VerseRef::new(BookId(42), 3, 18));
        p.process_transcript(&lib, &mut settings, "next", true, 4.0, &mut actions);
        assert_eq!(p.verse, VerseRef::new(BookId(42), 3, 18));

        // Interim + Final for "previous verse" MUST step back ONLY 1 verse (3:18 -> 3:17), NOT 2!
        p.process_transcript(&lib, &mut settings, "previous verse", false, 5.0, &mut actions);
        assert_eq!(p.verse, VerseRef::new(BookId(42), 3, 17));
        p.process_transcript(&lib, &mut settings, "previous verse", true, 5.5, &mut actions);
        assert_eq!(p.verse, VerseRef::new(BookId(42), 3, 17), "final must not double-step back!");
    }

    #[test]
    fn smart_back_and_two_way_cross_book_correlation() {
        let lib = test_library();
        let mut settings = Settings::default();
        settings.translation = "kjv".into();
        settings.stt_auto_jump = true;
        settings.stt_auto_advance = true;

        let mut p = Presenter::default();
        let mut actions = Vec::new();

        // Scenario 1: Correlating Luke 5:4 <-> Matthew 7:7
        let luke5_4 = VerseRef::new(BookId(41), 5, 4);
        let matt7_7 = VerseRef::new(BookId(39), 7, 7);
        p.set_verse(luke5_4, 1.0);
        p.process_transcript(&lib, &mut settings, "turn to matthew chapter 7 verse 7", true, 2.0, &mut actions);
        assert_eq!(p.verse, matt7_7);

        // "let's go back" (interim + final) returns to Luke 5:4 once (and does NOT stay stuck or bounce!)
        p.process_transcript(&lib, &mut settings, "let's go back", false, 3.0, &mut actions);
        assert_eq!(p.verse, luke5_4);
        p.process_transcript(&lib, &mut settings, "let's go back", true, 3.5, &mut actions);
        assert_eq!(p.verse, luke5_4);

        // Saying "go back" again toggles smoothly back to Matthew 7:7 for effortless correlation!
        p.process_transcript(&lib, &mut settings, "go back", true, 5.0, &mut actions);
        assert_eq!(p.verse, matt7_7);

        // Saying "back to Luke" jumps right back to Luke 5:4 (exact verse remembered per book!)
        p.process_transcript(&lib, &mut settings, "go back to luke", true, 6.5, &mut actions);
        assert_eq!(p.verse, luke5_4);

        // "previous verse" while on Luke 5:4 steps within Luke (5:4 -> 5:3), NOT back to Matthew!
        p.process_transcript(&lib, &mut settings, "previous verse", true, 8.0, &mut actions);
        assert_eq!(p.verse, VerseRef::new(BookId(41), 5, 3));

        // Scenario 2: Fresh presenter with NO passage history yet -> "go back" falls back to step_prev!
        let mut p2 = Presenter::default();
        p2.set_verse(VerseRef::new(BookId(42), 3, 16), 1.0);
        p2.step_next(&lib, "kjv", 2.0);
        assert_eq!(p2.verse, VerseRef::new(BookId(42), 3, 17));
        p2.process_transcript(&lib, &mut settings, "let's go back", true, 3.0, &mut actions);
        assert_eq!(p2.verse, VerseRef::new(BookId(42), 3, 16));
    }

    #[test]
    fn three_tier_automated_paraphrase_projection_and_quick_picks() {
        let lib = test_library();
        let mut settings = Settings::default();
        settings.translation = "kjv".into();
        settings.stt_auto_jump = true;
        settings.stt_auto_advance = true;
        settings.stt_paraphrase_mode = ParaphraseMode::AutoSmart;

        // Tier 1: Scripture-cued clear paraphrase auto-projects immediately in AutoSmart mode!
        let mut p = Presenter::default();
        let mut actions = Vec::new();
        p.set_verse(VerseRef::new(BookId(42), 3, 16), 1.0);
        p.process_transcript(
            &lib,
            &mut settings,
            "jesus says do not worry about tomorrow because tomorrow has trouble",
            true,
            10.0,
            &mut actions,
        );
        assert_eq!(
            p.verse,
            VerseRef::new(BookId(39), 6, 34),
            "expected Tier 1 AutoSmart to project Matthew 6:34 immediately"
        );

        // ConfirmOnly mode NEVER auto-projects paraphrases — instead populates Tier 2 Quick-Picks!
        let mut p2 = Presenter::default();
        settings.stt_paraphrase_mode = ParaphraseMode::ConfirmOnly;
        p2.set_verse(VerseRef::new(BookId(42), 3, 16), 1.0);
        p2.process_transcript(
            &lib,
            &mut settings,
            "jesus says do not worry about tomorrow because tomorrow has trouble",
            true,
            10.0,
            &mut actions,
        );
        assert_eq!(p2.verse, VerseRef::new(BookId(42), 3, 16), "ConfirmOnly must not auto-jump");
        assert!(!p2.quick_picks.is_empty(), "ConfirmOnly must populate quick_picks");
        let idx = p2
            .quick_picks
            .iter()
            .position(|s| s.vref == VerseRef::new(BookId(39), 6, 34))
            .expect("Matthew 6:34 should be in quick_picks");
        assert!(p2.select_quick_pick(idx, 11.0));
        assert_eq!(p2.verse, VerseRef::new(BookId(39), 6, 34));
        assert!(p2.quick_picks.is_empty());

        // Tier 3: Ordinary sermon commentary stays completely quiet on stage!
        let mut p3 = Presenter::default();
        settings.stt_paraphrase_mode = ParaphraseMode::AutoSmart;
        p3.set_verse(VerseRef::new(BookId(42), 3, 16), 1.0);
        p3.process_transcript(
            &lib,
            &mut settings,
            "please remember to pick up your coffee in the lobby right after church today",
            true,
            10.0,
            &mut actions,
        );
        assert_eq!(p3.verse, VerseRef::new(BookId(42), 3, 16));
        assert!(p3.quick_picks.is_empty());
    }

    #[test]
    fn hands_free_next_verse_reading_handoff_in_presenter() {
        let lib = test_library();
        let mut settings = Settings::default();
        settings.translation = "dby".into();
        settings.stt_auto_advance = true;
        settings.stt_auto_jump = true;

        // Luke 12:39 -> Luke 12:40 (DBY: "And ye therefore, be ye ready...")
        let luke_12_39 = VerseRef::new(BookId(41), 12, 39);
        let luke_12_40 = VerseRef::new(BookId(41), 12, 40);

        let mut p = Presenter::default();
        let mut actions = Vec::new();
        p.set_verse(luke_12_39, 1.0);

        // 1. Speaker reads the closing clause of Luke 12:39 and starts Luke 12:40 with "and ye"
        //    without saying "next".
        p.process_transcript(
            &lib,
            &mut settings,
            "he would have watched and not have suffered his house to be dug",
            false,
            2.0,
            &mut actions,
        );
        assert_eq!(p.verse, luke_12_39);
        p.process_transcript(&lib, &mut settings, "and ye", false, 2.5, &mut actions);
        assert_eq!(p.verse, luke_12_40, "saying 'and ye' after Luke 12:39 must auto-advance to 12:40");

        // Final transcript of the same utterance arrives 0.4s later -> must NOT double-skip to 12:41!
        p.process_transcript(&lib, &mut settings, "and ye therefore", true, 2.9, &mut actions);
        assert_eq!(p.verse, luke_12_40, "final transcript must not double-skip past Luke 12:40");

        // 2. Even if speaker never read Luke 12:39 aloud (unarmed), starting Luke 12:40 with
        //    "and ye therefore" auto-advances smoothly to Luke 12:40!
        let mut p2 = Presenter::default();
        p2.set_verse(luke_12_39, 1.0);
        p2.process_transcript(&lib, &mut settings, "and ye therefore", false, 3.0, &mut actions);
        assert_eq!(p2.verse, luke_12_40, "unarmed 'and ye therefore' must auto-advance to Luke 12:40");
    }

    #[test]
    fn p0_safe_layered_esc_browse_before_live_and_auto_recovery() {
        let lib = test_library();
        let mut settings = Settings::default();
        settings.translation = "kjv".into();
        settings.stt_auto_jump = true;
        settings.stt_auto_advance = true;
        settings.stt_paraphrase_mode = ParaphraseMode::AutoSmart;

        let mut p = Presenter::default();
        let mut actions = Vec::new();
        let john3_16 = VerseRef::new(BookId(42), 3, 16);
        let rom8 = ChapterIdx::new(BookId(44), 8).unwrap();
        p.set_verse(john3_16, 1.0);
        p.projector_window = true;

        // 1. Browse-before-Live: previewing Romans 8 must NOT change live stage verse (John 3:16)!
        p.browse_chapter = Some(rom8);
        assert_eq!(p.verse, john3_16);
        // Pressing Esc exits browse preview first without triggering exit modal!
        assert!(!p.handle_escape_layer(false));
        assert_eq!(p.browse_chapter, None);
        assert!(!p.confirm_exit_open);

        // 2. Tier-1 Auto-Paraphrase populates 6.5s AutoRecovery; Esc dismisses recovery, or Z undoes!
        p.process_transcript(
            &lib,
            &mut settings,
            "jesus says do not worry about tomorrow because tomorrow has trouble",
            true,
            10.0,
            &mut actions,
        );
        let matt6_34 = VerseRef::new(BookId(39), 6, 34);
        assert_eq!(p.verse, matt6_34);
        assert!(p.auto_recovery.is_some(), "expected 6.5s auto_recovery banner");
        assert_eq!(p.back_target(), Some(john3_16));

        // Undo restores John 3:16 cleanly!
        assert!(p.undo_auto_paraphrase(11.0));
        assert_eq!(p.verse, john3_16);
        assert!(p.auto_recovery.is_none());

        // 3. Layered Esc when live projector window or active recording is open asks for confirmation!
        p.picker_open = true;
        assert!(!p.handle_escape_layer(true), "Esc closes picker first");
        assert!(!p.picker_open);
        assert!(!p.confirm_exit_open);

        assert!(!p.handle_escape_layer(true), "Esc opens confirm modal when recording/projector active");
        assert!(p.confirm_exit_open);

        assert!(!p.handle_escape_layer(true), "Second Esc cancels confirm modal safely");
        assert!(!p.confirm_exit_open);

        // Single-screen with no recording exits immediately on Esc!
        p.projector_window = false;
        assert!(p.handle_escape_layer(false));
    }

    #[test]
    fn p1_persisted_service_playlist_and_jump_to_search_fallback() {
        let mut settings = Settings::default();
        let mut p = Presenter::from_settings(&settings);
        let john3_16 = VerseRef::new(BookId(42), 3, 16);
        let rom8_28 = VerseRef::new(BookId(44), 8, 28);
        let ps23_1 = VerseRef::new(BookId(18), 23, 1);

        // 1. Add passages + pin main text -> sync -> JSON round-trip -> rehydrate!
        p.set_verse(john3_16, 1.0);
        p.pin_main_text();
        p.add_service_passages("Rom 8:28, Ps 23:1");
        p.sync_to_settings(&mut settings);

        let json = serde_json::to_string(&settings).unwrap();
        let reloaded: Settings = serde_json::from_str(&json).unwrap();
        let p2 = Presenter::from_settings(&reloaded);
        assert_eq!(p2.main_text, Some(john3_16));
        assert_eq!(p2.service_queue, vec![rom8_28, ps23_1]);

        // 2. Unified Quick Jump: valid ref jumps live; keyword/typo falls back to Search tab!
        p.jump_input = "Romans 8:28".into();
        assert!(p.submit_jump_input(2.0), "valid reference should jump live");
        assert_eq!(p.verse, rom8_28);
        assert!(p.jump_input.is_empty());

        p.operator_tab = OperatorTab::Chapter;
        p.jump_input = "good shepherd".into();
        assert!(!p.submit_jump_input(3.0), "keyword should fall back to Search tab");
        assert_eq!(p.operator_tab, OperatorTab::Search);
        assert_eq!(p.search_input, "good shepherd");
        assert!(p.jump_input.is_empty());
    }
}
