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

mod console;
mod stage;
mod voice;

pub use stage::{ResolvedVerse, StageContent, StageTheme, next_verse_ref, prev_verse_ref, resolve_stage};
pub use voice::{AutoRecovery, ParaphraseMode, PendingJump, VoiceBanner, VoiceSuggestion};

/// Stable `ViewportId` for the secondary OS Projector Window (`Bible — Projector`).
pub fn projector_viewport_id() -> ViewportId {
    ViewportId::from_hash_of("projector")
}

/// Requests a repaint of the secondary Projector Window viewport along with a one-shot
/// `RequestPaintWhileHidden` command so macOS Spaces / occluded-window pauses never leave the
/// projected verse stale while sharing the fullscreen stage on a call.
pub(crate) fn request_projector_repaint(ctx: &egui::Context) {
    let id = projector_viewport_id();
    ctx.send_viewport_cmd_to(id, ViewportCommand::RequestPaintWhileHidden);
    ctx.request_repaint_of(id);
}

use std::collections::HashMap;

use bible_core::books::BookId;
use bible_core::library::{Chapter, Library};
use bible_core::speech_match::ReadingTracker;
use bible_core::{ChapterIdx, VerseRef};
use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::{
    self, Align2, Color32, Id, Key, Modifiers, Rect, Sense, Stroke, Ui, ViewportBuilder, ViewportCommand,
    ViewportId, pos2, vec2,
};

use crate::actions::Action;
use crate::app::Settings;
use crate::icons;
use crate::motion::Spring;
use crate::semantic;
use crate::sermon;
use crate::stt::SttController;
use crate::stt::audio::AudioSourceMode;
use crate::stt::engine::SttStatus;
use crate::theme;
use crate::widgets::{self, Button, CapsuleButton, Kind};

use console::{
    ChapterListCache, SearchCache, TextGalleyCache, show_recording_pill_left, show_translation_popup,
};
use stage::{StageColors, StageGalleyCache, blend_color, paint_stage, truncate_utf8};
use voice::{VoiceCommandKey, plain_verse_text};

/// Active tab in the calm Operator Desk right-hand rail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum OperatorTab {
    #[default]
    Verify,
    Chapter,
}

pub struct Presenter {
    pub active: bool,
    pub projector_window: bool,
    pub projector_fullscreen: bool,
    pub blackout: bool,
    pub show_next_preview: bool,
    /// When `true` (default), Single-Screen fullscreen stage stays completely distraction-free:
    /// no hover-triggered top control bar, no bottom-left transcript caption, and no floating HUD
    /// overlays over the projected Scripture (press `H` to reveal controls on demand).
    pub clean_stage: bool,
    /// Explicit one-session toggle (`H` key or bottom-right corner pill) to show the floating
    /// Single-Screen control bar while `clean_stage` is enabled.
    show_stage_hud: bool,
    /// Timestamp when single-screen stage was entered, driving a gentle 3.5 s fade-out hint so
    /// users are never trapped in a blank fullscreen stage without knowing how to reach controls.
    single_screen_entered_at: f64,
    /// Pending fullscreen command queued from the Operator Desk (`F` key / Stage menu) to apply
    /// to the secondary Projector Window on the same frame.
    projector_fullscreen_cmd: Option<bool>,
    pub stage_theme: StageTheme,
    pub verse: VerseRef,
    /// Quick reference / paraphrase input in the Operator Desk.
    jump_input: String,
    /// Active tab in the Operator Desk right panel.
    operator_tab: OperatorTab,
    /// Live keyword/paraphrase correction box inside the Live & Verify rail.
    search_input: String,
    /// Live ranked verse suggestions surfaced from speech / paraphrase detection.
    pub voice_suggestions: Vec<VoiceSuggestion>,
    /// Pinned Main Sermon Text for 1-click or spoken return ("back to our main text").
    pub main_text: Option<VerseRef>,
    /// Recent passage history stack (non-adjacent jumps / chapter switches), newest last.
    pub verse_history: Vec<VerseRef>,
    /// Pre-service / sermon cue list (also pre-warmable into YouVersion's local cache).
    pub service_queue: Vec<VerseRef>,
    /// Status notice shown after clicking "Preload Cache".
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
    /// Translation ID currently synced into `tracker` so live translation switches reset it.
    tracker_translation_id: String,
    /// Monotonic navigation/session generation so stale async voice lookups are discarded.
    nav_generation: u64,
    /// Pending off-UI-thread semantic paraphrase lookup for finalized live speech.
    pending_voice_paraphrase: Option<voice::PendingVoiceParaphrase>,
    /// Rolling window of recent finalized words for cross-chunk reference/quote detection.
    rolling_words: Vec<String>,
    /// Most recent transcript line heard from the local STT engine.
    last_transcript: String,
    /// Mutually exclusive active voice banner (PendingJump | QuickPicks | AutoRecovery | None).
    pub voice_banner: VoiceBanner,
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
    /// smoothly between two correlated passages within a quick peek window.
    correlation_swap: Option<VerseRef>,
    /// Tracks `(landing_verse, timestamp)` of the most recent cross-passage jump or correlation
    /// toggle. Cleared once the speaker steps through verses in the new chapter; after ~20 s,
    /// bare `"go back"` defaults to stepping back one verse (`step_prev`) instead of unexpectedly
    /// teleporting back to a book from minutes earlier.
    last_passage_jump: Option<(VerseRef, f64)>,
    /// Tracks a voice command already executed on an interim transcript so the matching final
    /// transcript for the same utterance does NOT double-execute (fixing 2-verse skips!).
    interim_cmd_fired: Option<(VoiceCommandKey, f64)>,
    /// Short anti-bounce guard for back-to-back identical voice commands.
    last_cmd_fired: Option<(VoiceCommandKey, f64)>,
    /// Cooldown for Tier-1 automatic paraphrase projections so stage never ping-pongs.
    last_paraphrase_jump: Option<(VerseRef, f64)>,
    /// Unified advance ledger shared across ReadingTracker auto-advance, voice "next verse", and
    /// manual steps — absorbs trailing "next verse" commands right after an automatic page turn
    /// so verse 13 never double-skips to 15/16.
    last_advance: Option<voice::AdvanceRecord>,
    /// Rolling log of recent finalized utterances for the calm Side Transcript Verification rail.
    pub recent_transcripts: Vec<String>,
    /// Last active verse we auto-scrolled the Operator Chapter cue list to.
    last_scrolled_verse: Option<VerseRef>,
    /// One-shot focus request for the Operator Console Quick Jump field (`/` shortcut).
    focus_jump_requested: bool,
    /// Confirmation modal open before exiting an active recording or live dual-screen projector.
    pub confirm_exit_open: bool,
    /// Cached stage galleys (main/projector stage + operator preview monitor).
    stage_cache: StageGalleyCache,
    /// Cached virtualized chapter cue-list measurements & galleys.
    chapter_cache: ChapterListCache,
    /// Cached shaped galleys for operator live transcript & verse cards.
    console_galleys: TextGalleyCache,
    /// Cached resolved stage content keyed by `(verse, translation_id, online_gen)` so idle
    /// repaints skip library locks and chapter lookups.
    cached_stage: Option<(VerseRef, String, u64, StageContent)>,
    /// Latest async online-fetch generation observed from `BibleApp`.
    online_gen: u64,
    /// Cached lexical & debounced semantic search results.
    search_cache: SearchCache,
}

impl Default for Presenter {
    fn default() -> Self {
        Self {
            active: false,
            projector_window: false,
            projector_fullscreen: false,
            blackout: false,
            show_next_preview: true,
            clean_stage: true,
            show_stage_hud: false,
            single_screen_entered_at: -100.0,
            projector_fullscreen_cmd: None,
            stage_theme: StageTheme::PureBlack,
            verse: VerseRef::new(BookId(42), 3, 16), // John 3:16 default
            jump_input: String::new(),
            operator_tab: OperatorTab::Verify,
            search_input: String::new(),
            voice_suggestions: Vec::new(),
            main_text: None,
            verse_history: Vec::new(),
            service_queue: Vec::new(),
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
            tracker_translation_id: String::new(),
            nav_generation: 0,
            pending_voice_paraphrase: None,
            rolling_words: Vec::new(),
            last_transcript: String::new(),
            voice_banner: VoiceBanner::None,
            advance_locked: false,
            last_spoken_jump: None,
            last_logged_verse: None,
            book_last_verse: HashMap::new(),
            correlation_swap: None,
            last_passage_jump: None,
            interim_cmd_fired: None,
            last_cmd_fired: None,
            last_paraphrase_jump: None,
            last_advance: None,
            recent_transcripts: Vec::new(),
            last_scrolled_verse: None,
            focus_jump_requested: false,
            confirm_exit_open: false,
            stage_cache: StageGalleyCache::default(),
            chapter_cache: ChapterListCache::default(),
            console_galleys: TextGalleyCache::default(),
            cached_stage: None,
            online_gen: 0,
            search_cache: SearchCache::default(),
        }
    }
}

impl Presenter {
    /// Hydrates Presentation Mode's persisted Main Sermon Text, Service Playlist, stage theme, and
    /// wheel context preference from `settings`.
    pub fn from_settings(settings: &Settings) -> Self {
        Self {
            main_text: settings.presenter_main_text.and_then(|v| v.to_verse_ref()),
            service_queue: settings
                .presenter_service_queue
                .iter()
                .filter_map(|v| v.to_verse_ref())
                .collect(),
            stage_theme: settings.presenter_stage_theme,
            show_next_preview: settings.presenter_show_next_preview,
            clean_stage: settings.presenter_clean_stage,
            ..Self::default()
        }
    }

    /// Syncs mutable presenter preferences, Main Sermon Text, and Service Playlist back into
    /// `settings` for persistence.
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
        if settings.presenter_stage_theme != self.stage_theme {
            settings.presenter_stage_theme = self.stage_theme;
        }
        if settings.presenter_show_next_preview != self.show_next_preview {
            settings.presenter_show_next_preview = self.show_next_preview;
        }
        if settings.presenter_clean_stage != self.clean_stage {
            settings.presenter_clean_stage = self.clean_stage;
        }
    }

    /// Enters presentation mode starting at `verse` (single-screen mode).
    pub fn enter(&mut self, ctx: &egui::Context, verse: VerseRef) {
        self.enter_mode(ctx, verse, false);
    }

    /// Enters presentation mode in either Dual-Screen Operator + Projector (`projector_window = true`)
    /// or Single-Screen Stage mode (`projector_window = false`).
    pub fn enter_mode(&mut self, ctx: &egui::Context, verse: VerseRef, projector_window: bool) {
        let now = ctx.input(|i| i.time);
        self.active = true;
        self.projector_window = projector_window;
        self.blackout = false;
        self.set_verse(verse, now);
        if !self.projector_window {
            self.single_screen_entered_at = now;
            if !crate::offscreen() {
                ctx.send_viewport_cmd(ViewportCommand::Fullscreen(true));
                self.entered_fullscreen = true;
            }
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
        self.operator_tab = OperatorTab::Verify;
        self.jump_input.clear();
        self.live_status = Some(format!("Searching \"{trimmed}\"…"));
        false
    }

    /// Unified guarded exit request: opens the confirmation modal whenever a sermon recording or
    /// live dual-screen projector window is active, otherwise finishes exiting immediately.
    pub fn request_exit(
        &mut self,
        ctx: &egui::Context,
        library: &Library,
        settings: &Settings,
        stt: &mut SttController,
    ) {
        if stt.is_recording() || self.projector_window {
            self.confirm_exit_open = true;
        } else {
            self.finish_exit(ctx, library, settings, stt);
        }
    }

    /// Unified confirmed exit: cleanly stops any active recording (honoring the post-recording
    /// clean-transcript handoff preference), stops live STT, and resets presentation state.
    pub fn finish_exit(
        &mut self,
        ctx: &egui::Context,
        library: &Library,
        settings: &Settings,
        stt: &mut SttController,
    ) {
        if stt.is_recording() {
            let wake_ctx = ctx.clone();
            // `stop_recording_with_handoff` returns `Option<SermonSummary>` and records any save or
            // handoff warning directly into `stt.last_sermon_notice`.
            let _ = stt.stop_recording_with_handoff(
                library.data_dir(),
                settings.stt_model,
                settings.sermon_auto_clean_transcribe,
                move || wake_ctx.request_repaint(),
            );
        }
        stt.stop();
        self.exit(ctx);
    }

    /// Exits presentation mode, clears transient session state, and restores windowed mode if we
    /// entered fullscreen.
    pub fn exit(&mut self, ctx: &egui::Context) {
        self.active = false;
        self.projector_window = false;
        self.projector_fullscreen = false;
        self.projector_fullscreen_cmd = None;
        self.show_stage_hud = false;
        self.single_screen_entered_at = -100.0;
        self.confirm_exit_open = false;
        self.voice_banner = VoiceBanner::None;
        self.nav_generation = self.nav_generation.wrapping_add(1);
        self.pending_voice_paraphrase = None;
        self.tracker_translation_id.clear();
        self.rolling_words.clear();
        self.last_transcript.clear();
        self.live_status = None;
        self.advance_locked = false;
        self.last_spoken_jump = None;
        self.last_logged_verse = None;
        self.last_passage_jump = None;
        self.interim_cmd_fired = None;
        self.last_cmd_fired = None;
        self.last_paraphrase_jump = None;
        self.last_scrolled_verse = None;
        self.focus_jump_requested = false;
        self.stage_cache.clear();
        self.chapter_cache.clear();
        self.console_galleys.clear();
        self.cached_stage = None;
        self.search_cache.clear();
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
            // Returning main window to windowed mode so it acts as the Operator Desk.
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
            self.entered_fullscreen = false;
        } else if !self.projector_window {
            self.single_screen_entered_at = ctx.input(|i| i.time);
            if !crate::offscreen() {
                ctx.send_viewport_cmd(ViewportCommand::Fullscreen(true));
                self.entered_fullscreen = true;
            }
        }
    }

    pub fn set_verse(&mut self, verse: VerseRef, now: f64) {
        self.set_verse_internal(verse, 0.45, now, true);
    }

    fn set_verse_dir(&mut self, verse: VerseRef, dir: f32, now: f64) {
        self.set_verse_internal(verse, dir, now, true);
    }

    fn set_verse_internal(&mut self, verse: VerseRef, dir: f32, now: f64, record_history: bool) {
        // Any explicit navigation supersedes in-flight async voice paraphrase lookups.
        self.nav_generation = self.nav_generation.wrapping_add(1);
        self.pending_voice_paraphrase = None;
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
                self.last_passage_jump = Some((verse, now));
            }
            self.verse = verse;
            self.anim_verse = Some(verse);
            self.book_last_verse.insert(verse.book, verse);
            self.anim_since = now;
            self.roll_dir = dir;
            self.verse_anim = Spring::new(0.0);
        }
    }

    /// Selects an Operator Desk right-rail tab by name (`verify`, `search`, `chapter`).
    pub fn set_operator_tab(&mut self, name: &str) {
        self.operator_tab = match name {
            "chapter" => OperatorTab::Chapter,
            _ => OperatorTab::Verify,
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
                self.last_passage_jump = Some((prev, now));
                return true;
            }
        }
        if let Some(swap) = self.correlation_swap.take()
            && swap != leaving
        {
            self.book_last_verse.insert(leaving.book, leaving);
            self.correlation_swap = Some(leaving);
            self.set_verse_internal(swap, -0.8, now, false);
            self.last_passage_jump = Some((swap, now));
            return true;
        }
        false
    }

    /// Context-aware voice `"back"` / `"go back"` / `"let's go back"`:
    /// - If the speaker *just* jumped from another passage within the last 20 s and hasn't stepped
    ///   through verses in the new chapter yet (a quick cross-reference peek), returns to the
    ///   previous passage.
    /// - Otherwise (e.g. reading/stepping through Matthew or preaching on a verse for > 20 s),
    ///   steps back ONE verse in the current chapter (`step_prev`) so `"go back"` never
    ///   unexpectedly teleports back to an earlier book from minutes ago.
    pub fn smart_go_back(&mut self, library: &Library, translation_id: &str, now: f64) -> bool {
        const PEEK_WINDOW_S: f64 = 20.0;
        let is_fresh_peek = self.last_passage_jump.is_some_and(|(landing, at)| {
            landing == self.verse && (now - at).abs() <= PEEK_WINDOW_S
        });
        if is_fresh_peek && self.go_back_history(now) {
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

    /// Simple `Esc` handler: dismisses open modal/HUD/banner first, then confirms before closing
    /// an active recording or live projector window.
    pub fn handle_escape_layer(&mut self, is_recording: bool) -> bool {
        if self.confirm_exit_open {
            self.confirm_exit_open = false;
            return false;
        }
        if self.has_voice_banner() {
            self.clear_voice_banner();
            return false;
        }
        if self.show_stage_hud {
            self.show_stage_hud = false;
            return false;
        }
        if is_recording || self.projector_window {
            self.confirm_exit_open = true;
            return false;
        }
        true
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
        let mut unavailable = 0usize;
        for ch in &chapters {
            match library.chapter(translation_id, *ch) {
                Chapter::Ready(_) => ready += 1,
                Chapter::Pending => pending += 1,
                Chapter::NoKey | Chapter::Missing | Chapter::Failed(_) => unavailable += 1,
            }
        }
        let abbrev = library
            .get(translation_id)
            .map(|e| e.meta.abbrev.clone())
            .unwrap_or_else(|| translation_id.to_uppercase());
        self.preload_notice = Some(if chapters.is_empty() {
            "Add passages above to preload.".into()
        } else if pending == 0 && unavailable == 0 {
            format!("All {ready} chapter{} ready offline in {abbrev} cache.", if ready == 1 { "" } else { "s" })
        } else if pending == 0 {
            format!(
                "{ready} ready, {unavailable} unavailable in {abbrev} (check API key or translation coverage)."
            )
        } else if unavailable > 0 {
            format!(
                "Preloading {pending} chapter{} into {abbrev} ({ready} ready, {unavailable} unavailable)…",
                if pending == 1 { "" } else { "s" }
            )
        } else {
            format!(
                "Preloading {pending} chapter{} into {abbrev} cache ({ready} already ready)…",
                if pending == 1 { "" } else { "s" }
            )
        });
        (ready, pending)
    }

    /// Steps to the next verse (seamlessly crossing chapter and book boundaries).
    pub fn step_next(&mut self, library: &Library, translation_id: &str, now: f64) -> bool {
        self.step_next_with_source(library, translation_id, now, voice::AdvanceSource::Manual)
    }

    fn step_next_with_source(
        &mut self,
        library: &Library,
        translation_id: &str,
        now: f64,
        source: voice::AdvanceSource,
    ) -> bool {
        let from = self.verse;
        if let Some(next) = next_verse_ref(library, translation_id, from) {
            if source != voice::AdvanceSource::AutoReading {
                self.tracker.on_step_next();
            }
            self.set_verse_dir(next, 1.0, now);
            self.last_passage_jump = None;
            self.last_advance = Some(voice::AdvanceRecord { to: next, at: now, source });
            true
        } else {
            false
        }
    }

    /// Steps to the previous verse (seamlessly crossing chapter and book boundaries).
    pub fn step_prev(&mut self, library: &Library, translation_id: &str, now: f64) -> bool {
        if let Some(prev) = prev_verse_ref(library, translation_id, self.verse) {
            self.set_verse_dir(prev, -1.0, now);
            self.last_passage_jump = None;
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

    /// Updates the latest online-fetch generation counter so cached stage resolutions refresh
    /// automatically whenever an online chapter finishes downloading.
    pub fn set_online_gen(&mut self, generation: u64) {
        self.online_gen = generation;
    }

    /// Resolves the previous, active, and next verses for the centered focus wheel.
    /// Proactively prefetches adjacent chapters for online translations near chapter boundaries.
    pub fn resolve(&self, library: &Library, translation_id: &str) -> StageContent {
        resolve_stage(library, translation_id, self.verse)
    }

    /// Cached version of [`resolve`] used on every UI frame: reuses `StageContent::Ready` while
    /// `(verse, translation_id, online_gen)` are unchanged so idle listening repaints avoid
    /// library locks and string formatting.
    fn resolve_cached(&mut self, library: &Library, translation_id: &str) -> StageContent {
        if let Some((v, tid, cached_gen, content)) = &self.cached_stage
            && *v == self.verse
            && tid == translation_id
            && *cached_gen == self.online_gen
            && matches!(content, StageContent::Ready { .. })
        {
            return content.clone();
        }
        let content = resolve_stage(library, translation_id, self.verse);
        if matches!(content, StageContent::Ready { .. }) {
            self.cached_stage = Some((self.verse, translation_id.to_string(), self.online_gen, content.clone()));
        } else {
            self.cached_stage = None;
        }
        content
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

        // Expire 6.5s auto-paraphrase recovery banner cleanly.
        if self.auto_recovery().is_some_and(|r| now >= r.expires_at) {
            self.clear_voice_banner();
        }
        if self.auto_recovery().is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
        }

        // Advance transition spring.
        let mut transition = self.verse_anim.update(1.0, self.anim_since, now, settings.reduce_motion);
        if self.verse_anim.moving() {
            ctx.request_repaint();
            if self.projector_window {
                request_projector_repaint(&ctx);
            }
        }

        // Sync `clean_stage` preference if changed externally (e.g. Settings).
        self.clean_stage = settings.presenter_clean_stage;

        // Handle presenter keyboard navigation (when not typing in a text input).
        let typing = ctx.egui_wants_keyboard_input();
        if !typing {
            self.handle_keys(&ctx, library, settings, stt, now);
        }

        if !self.active {
            return;
        }

        // Resolve stage first (cached across idle frames) so ReadingTracker has the exact current + next verse.
        let mut content = self.resolve_cached(library, &settings.translation);
        self.sync_tracker(&content);

        // Drain live local STT transcripts, staged batch progress, & download updates.
        let transcripts = stt.poll();
        let mut verse_changed = false;
        let mut before = self.verse;
        let mut trans_before = settings.translation.clone();
        for (text, is_final) in transcripts {
            self.process_transcript_with_semantic(
                library,
                settings,
                Some(&mut stt.semantic),
                Some(&ctx),
                &text,
                is_final,
                now,
                actions,
            );
            if self.verse != before || settings.translation != trans_before {
                verse_changed = true;
                before = self.verse;
                trans_before = settings.translation.clone();
                let updated = self.resolve_cached(library, &settings.translation);
                self.sync_tracker(&updated);
                content = updated;
            }
        }
        // Anticipatory breath-window advance (single-verse mode with no wheel): when the speaker
        // cleanly finished a verse mid-passage and pauses quietly (>= 650 ms VAD silence), smoothly
        // glide to the next verse without requiring "next verse".
        if stt.is_active()
            && settings.stt_auto_advance
            && !self.advance_locked
            && self.poll_vad_breath(library, settings, stt.vad_speaking, stt.vad_silence_ms, now)
        {
            verse_changed = true;
            let updated = self.resolve_cached(library, &settings.translation);
            self.sync_tracker(&updated);
            content = updated;
        }
        // Complete any off-UI-thread semantic paraphrase lookup that finished this frame.
        if self.poll_pending_voice_paraphrase(library, settings, &mut stt.semantic, now)
            && self.verse != before
        {
            verse_changed = true;
            let updated = self.resolve_cached(library, &settings.translation);
            self.sync_tracker(&updated);
            content = updated;
        }
        // Snapshot translation AFTER transcript commands so voice `SwitchTranslation` applies on this frame.
        let translation_id = settings.translation.clone();

        // Automatically timestamp every projected verse into an active sermon recording.
        if stt.is_recording()
            && let StageContent::Ready { current, .. } = &content
        {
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
        if verse_changed {
            ctx.request_repaint();
            if self.projector_window {
                request_projector_repaint(&ctx);
            }
        }
        // Lazily load cached local ONNX semantic index on background thread when installed.
        // Do NOT retry automatically on `SemanticStatus::Error(_)` to avoid infinite thread-spawn loops.
        if !stt.semantic.is_ready()
            && !stt.semantic.is_busy()
            && !matches!(stt.semantic.status, semantic::SemanticStatus::Error(_))
            && semantic::is_model_installed(library.data_dir())
        {
            let wake_ctx = ctx.clone();
            stt.semantic.ensure_loaded(library.data_dir(), move || wake_ctx.request_repaint());
        }
        let high_activity = (stt.is_active() && stt.vad_speaking)
            || stt.batch_progress().is_some()
            || stt.semantic.is_busy()
            || stt.semantic.is_searching()
            || stt.semantic.is_voice_searching()
            || self.pending_voice_paraphrase.is_some()
            || stt.download.is_some();
        if high_activity {
            ctx.request_repaint_after(std::time::Duration::from_millis(65));
        } else if stt.is_active() || stt.is_recording() {
            // Quiet listening / recording: keep live timer & breath-window responsive at ~5.5 fps
            // instead of hammering full UI repaints when nobody is speaking.
            ctx.request_repaint_after(std::time::Duration::from_millis(180));
        }
        let mut blackout_t = ctx.animate_bool_with_time(
            Id::unique("presenter-blackout"),
            self.blackout,
            if settings.reduce_motion { 0.0 } else { 0.22 },
        );
        if self.projector_window && blackout_t > 0.001 && blackout_t < 0.999 {
            request_projector_repaint(&ctx);
        }

        let mut stage_colors = self.stage_theme.colors(settings.theme);

        if self.projector_window {
            // 1. Run Operator Console FIRST so any verse click, jump, translation switch, blank
            //    toggle, or theme/wheel change renders to the Projector Window on this exact frame.
            let pre_verse = self.verse;
            let pre_trans = settings.translation.clone();
            let pre_blackout = self.blackout;
            let pre_theme = self.stage_theme;
            let pre_wheel = self.show_next_preview;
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
            let console_mutated = self.verse != pre_verse
                || settings.translation != pre_trans
                || self.blackout != pre_blackout
                || self.stage_theme != pre_theme
                || self.show_next_preview != pre_wheel
                || self.projector_fullscreen_cmd.is_some();
            if console_mutated {
                if self.verse != pre_verse || settings.translation != pre_trans {
                    content = self.resolve_cached(library, &settings.translation);
                    self.sync_tracker(&content);
                }
                if self.blackout != pre_blackout {
                    blackout_t = ctx.animate_bool_with_time(
                        Id::unique("presenter-blackout"),
                        self.blackout,
                        if settings.reduce_motion { 0.0 } else { 0.22 },
                    );
                }
                stage_colors = self.stage_theme.colors(settings.theme);
                transition = self.verse_anim.update(1.0, self.anim_since, now, settings.reduce_motion);
                ctx.request_repaint();
                if self.projector_window {
                    request_projector_repaint(&ctx);
                }
            }
            // Snapshot translation after console interactions as well.
            let proj_translation_id = settings.translation.clone();
            // 2. Secondary native OS projector window (pure chromeless stage output).
            if self.projector_window && !crate::offscreen() {
                self.show_projector_viewport(
                    &ctx,
                    library,
                    settings,
                    stt,
                    &proj_translation_id,
                    &content,
                    stage_colors,
                    transition,
                    blackout_t,
                    now,
                );
            }
        } else {
            // Single-screen stage mode.
            let full = ui.max_rect();
            paint_stage(
                ui,
                full,
                &content,
                self.stage_theme,
                settings.theme,
                stage_colors,
                settings.typo.red_letters,
                self.show_next_preview,
                transition,
                self.roll_dir,
                blackout_t,
                false,
                &mut self.stage_cache.main,
            );

            let hide_stage_chrome = self.clean_stage && !self.show_stage_hud;
            // Allocate stage click region BEFORE controls so floating controls sit above it in egui's
            // hit-test order, then filter out any click inside floating pill/bar rectangles.
            let click_rect = if hide_stage_chrome {
                full
            } else {
                Rect::from_min_max(pos2(full.left(), full.top() + 72.0), full.max)
            };
            let stage_resp = ui.interact(click_rect, Id::unique("presenter-stage-click"), Sense::click());

            // In Clean Stage mode, keep the fullscreen stage distraction-free for calls & stages:
            // - Show a gentle 3.5 s fade-out hint on entry so nobody feels trapped.
            // - Hovering the tiny bottom-right corner reveals a discreet `Controls (H)` pill.
            let blocked_rects = if hide_stage_chrome {
                let mut b = Vec::new();
                if !crate::offscreen() {
                    let elapsed = now - self.single_screen_entered_at;
                    if (0.0..3.6).contains(&elapsed) {
                        let alpha = if elapsed < 2.6 { 1.0 } else { (1.0 - (elapsed - 2.6)).clamp(0.0, 1.0) };
                        let p = settings.theme.palette();
                        let hint_rect = Rect::from_center_size(
                            pos2(full.center().x, full.bottom() - 32.0),
                            vec2(390.0, 28.0),
                        );
                        ui.painter().rect_filled(
                            hint_rect,
                            14.0,
                            p.surface.linear_multiply(0.85 * alpha as f32),
                        );
                        ui.painter().text(
                            hint_rect.center(),
                            Align2::CENTER_CENTER,
                            "Press H for controls · D for Operator Desk · Esc to exit",
                            theme::ui_medium(11.5),
                            p.ink_2.linear_multiply(alpha as f32),
                        );
                        ctx.request_repaint_after(std::time::Duration::from_millis(40));
                    }
                    let corner = Rect::from_min_max(
                        pos2(full.right() - 132.0, full.bottom() - 44.0),
                        full.max,
                    );
                    let pointer_in_corner = ui.input(|i| i.pointer.hover_pos()).is_some_and(|pt| corner.contains(pt));
                    if pointer_in_corner {
                        let p = settings.theme.palette();
                        let (cr, cresp) = Button::new(Kind::Secondary, "Controls (H)").small().show_right(
                            ui,
                            p,
                            full.right() - 14.0,
                            full.bottom() - 22.0,
                            Id::unique("single-corner-controls"),
                        );
                        b.push(cr);
                        if cresp.clicked() {
                            self.show_stage_hud = true;
                        }
                    }
                }
                b
            } else {
                self.single_screen_controls(ui, full, stage_colors, library, settings, stt, now, actions)
            };

            // Click upper 30% (previous verse) to roll back; lower 70% (active / next verse) to advance.
            if self.active
                && !self.confirm_exit_open
                && stage_resp.clicked()
                && let Some(pt) = stage_resp.interact_pointer_pos()
                && !blocked_rects.iter().any(|r| r.contains(pt))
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
        }

        // Safe exit confirmation modal when stopping an active recording or live dual-screen stage.
        if self.confirm_exit_open {
            self.show_exit_confirm_modal(ui, library, settings, stt);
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
        let mut toggle_fullscreen = false;
        let mut toggle_hud = false;
        let mut toggle_dual = false;
        let mut go_back = false;
        let mut go_main = false;
        let mut focus_jump = false;
        let mut pick_idx: Option<usize> = None;
        let mut recovery_alt_idx: Option<usize> = None;
        let has_picks = !self.quick_picks().is_empty();
        let has_recovery = self.auto_recovery().is_some();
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
            if i.consume_key(Modifiers::NONE, Key::F) {
                toggle_fullscreen = true;
            }
            if i.consume_key(Modifiers::NONE, Key::H) {
                toggle_hud = true;
            }
            if i.consume_key(Modifiers::NONE, Key::D) {
                toggle_dual = true;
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
                self.finish_exit(ctx, library, settings, stt);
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
            if toggle_fullscreen {
                if self.projector_window {
                    self.projector_fullscreen_cmd = Some(!self.projector_fullscreen);
                    request_projector_repaint(ctx);
                } else if !crate::offscreen() {
                    let cur_fs = ctx.input(|i| i.viewport().fullscreen).unwrap_or(self.entered_fullscreen);
                    let want = !cur_fs;
                    ctx.send_viewport_cmd(ViewportCommand::Fullscreen(want));
                    self.entered_fullscreen = want;
                }
            }
            if toggle_hud && !self.projector_window {
                self.show_stage_hud = !self.show_stage_hud;
            }
            if toggle_dual {
                self.toggle_projector_window(ctx);
            }
            if go_back && !self.undo_auto_paraphrase(now) {
                self.smart_go_back(library, &settings.translation, now);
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

    fn show_exit_confirm_modal(
        &mut self,
        ui: &mut Ui,
        library: &Library,
        settings: &Settings,
        stt: &mut SttController,
    ) {
        let ctx = ui.ctx().clone();
        let p = settings.theme.palette();
        let screen = ui.max_rect();
        egui::Area::new(Id::unique("presenter-exit-scrim"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(&ctx, |ui| {
                let (r, scrim_resp) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter().rect_filled(r, 0.0, Color32::from_black_alpha(135));

                let card_w = (screen.width() - 48.0).min(420.0);
                let card_h = 168.0;
                let card = Rect::from_center_size(screen.center(), vec2(card_w, card_h));

                // Only dismiss when clicking outside the modal card so clicks on the card body never dismiss it.
                if scrim_resp.clicked()
                    && !scrim_resp.interact_pointer_pos().is_some_and(|pt| card.contains(pt))
                {
                    self.confirm_exit_open = false;
                }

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
                    self.finish_exit(&ctx, library, settings, stt);
                }
            });
    }

    #[allow(clippy::too_many_arguments)]
    fn show_projector_viewport(
        &mut self,
        ctx: &egui::Context,
        library: &Library,
        settings: &mut Settings,
        stt: &mut SttController,
        translation_id: &str,
        content: &StageContent,
        colors: StageColors,
        transition: f32,
        blackout_t: f32,
        now: f64,
    ) {
        let mut builder = ViewportBuilder::default()
            .with_title("Hephzibah Bible — Projector")
            .with_inner_size([1280.0, 720.0])
            .with_min_inner_size([640.0, 360.0]);
        #[cfg(target_os = "macos")]
        {
            // Pure edge-to-edge stage with zero title bar, title text, or traffic lights even
            // when windowed/screen-shared on calls; dragging the stage moves it between displays.
            builder = builder
                .with_fullsize_content_view(true)
                .with_titlebar_shown(false)
                .with_title_shown(false)
                .with_titlebar_buttons_shown(false)
                .with_movable_by_background(true);
        }
        let mut close_projector = false;
        let mut toggle_fs = false;
        let mut os_fullscreen: Option<bool> = None;
        let mut key_next = false;
        let mut key_prev = false;
        let mut key_blackout = false;
        let mut key_preview = false;
        let mut key_listen = false;
        let mut key_record = false;
        let mut key_back = false;
        let mut key_main = false;

        let stage_theme = self.stage_theme;
        let app_theme = settings.theme;
        let red_letters = settings.typo.red_letters;
        let show_preview = self.show_next_preview;
        let want_fs = self.projector_fullscreen;
        let external_fs_cmd = self.projector_fullscreen_cmd.take();
        let roll_dir = self.roll_dir;
        let mut proj_scroll_y = 0.0_f32;
        let mut main_cache = self.stage_cache.main.take();

        ctx.show_viewport_immediate(projector_viewport_id(), builder, |ui, _class| {
            let vctx = ui.ctx().clone();
            os_fullscreen = vctx.input(|i| i.viewport().fullscreen);
            if vctx.input(|i| i.viewport().close_requested()) {
                close_projector = true;
            }
            proj_scroll_y = vctx.input(|i| i.smooth_scroll_delta.y);
            let cur_fs = os_fullscreen.unwrap_or(want_fs);
            vctx.input_mut(|i| {
                if i.consume_key(Modifiers::NONE, Key::Space)
                    || i.consume_key(Modifiers::NONE, Key::ArrowRight)
                    || i.consume_key(Modifiers::NONE, Key::ArrowDown)
                    || i.consume_key(Modifiers::NONE, Key::PageDown)
                    || i.consume_key(Modifiers::NONE, Key::Enter)
                {
                    key_next = true;
                }
                if i.consume_key(Modifiers::NONE, Key::ArrowLeft)
                    || i.consume_key(Modifiers::NONE, Key::ArrowUp)
                    || i.consume_key(Modifiers::NONE, Key::PageUp)
                    || i.consume_key(Modifiers::NONE, Key::Backspace)
                {
                    key_prev = true;
                }
                if i.consume_key(Modifiers::NONE, Key::B) {
                    key_blackout = true;
                }
                if i.consume_key(Modifiers::NONE, Key::P) {
                    key_preview = true;
                }
                if i.consume_key(Modifiers::NONE, Key::L) {
                    key_listen = true;
                }
                if i.consume_key(Modifiers::NONE, Key::R) {
                    key_record = true;
                }
                if i.consume_key(Modifiers::NONE, Key::Z) {
                    key_back = true;
                }
                if i.consume_key(Modifiers::NONE, Key::M) {
                    key_main = true;
                }
                if i.consume_key(Modifiers::NONE, Key::F) {
                    toggle_fs = true;
                }
                if i.consume_key(Modifiers::NONE, Key::Escape) && cur_fs {
                    toggle_fs = true;
                }
            });

            let rect = ui.max_rect();
            paint_stage(
                ui,
                rect,
                content,
                stage_theme,
                app_theme,
                colors,
                red_letters,
                show_preview,
                transition,
                roll_dir,
                blackout_t,
                false,
                &mut main_cache,
            );

            let resp = ui.interact(rect, Id::unique("projector-dblclick"), Sense::click());
            if resp.double_clicked() {
                toggle_fs = true;
            }
            let target_fs = if let Some(cmd_fs) = external_fs_cmd {
                Some(cmd_fs)
            } else if toggle_fs {
                Some(!cur_fs)
            } else {
                None
            };
            if let Some(fs) = target_fs {
                main_cache = None;
                vctx.send_viewport_cmd(ViewportCommand::Fullscreen(fs));
            }
        });

        self.stage_cache.main = main_cache;

        let prev_fs = self.projector_fullscreen;
        if close_projector {
            self.projector_window = false;
            self.projector_fullscreen = false;
            settings.presenter_projector_mode = false;
            if !crate::offscreen() {
                ctx.send_viewport_cmd(ViewportCommand::Fullscreen(true));
                self.entered_fullscreen = true;
            }
        } else if let Some(cmd_fs) = external_fs_cmd {
            self.projector_fullscreen = cmd_fs;
        } else if toggle_fs {
            let cur_fs = os_fullscreen.unwrap_or(self.projector_fullscreen);
            self.projector_fullscreen = !cur_fs;
        } else if let Some(fs) = os_fullscreen {
            self.projector_fullscreen = fs;
        }
        let fs_changed = self.projector_fullscreen != prev_fs;
        if fs_changed {
            self.stage_cache.main = None;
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
        if key_preview {
            self.show_next_preview = !self.show_next_preview;
        }
        if key_listen {
            self.toggle_listening(ctx, library, settings, stt);
        }
        if key_record {
            self.toggle_recording(ctx, library, settings, stt);
        }
        if key_back && !self.undo_auto_paraphrase(now) {
            self.smart_go_back(library, translation_id, now);
        }
        if key_main {
            self.return_to_main_text(now);
        }
        let scrolled =
            proj_scroll_y.abs() > 0.01 && self.handle_scroll(proj_scroll_y, library, translation_id, now);
        if key_next
            || key_prev
            || key_blackout
            || key_preview
            || key_listen
            || key_record
            || key_back
            || key_main
            || toggle_fs
            || external_fs_cmd.is_some()
            || fs_changed
            || close_projector
            || scrolled
        {
            ctx.request_repaint();
            if self.projector_window {
                request_projector_repaint(ctx);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn single_screen_controls(
        &mut self,
        ui: &mut Ui,
        full: Rect,
        stage_colors: StageColors,
        library: &Library,
        settings: &mut Settings,
        stt: &mut SttController,
        now: f64,
        actions: &mut Vec<Action>,
    ) -> Vec<Rect> {
        let ctx = ui.ctx().clone();
        let p = settings.theme.palette();
        let mut blocked = Vec::new();

        // Single-screen Solo HUD: mutually exclusive PendingJump | AutoRecovery | QuickPicks pill.
        match self.voice_banner.clone() {
            VoiceBanner::PendingJump(pending) => {
                let pill_w = (full.width() - 48.0).min(520.0);
                let pill_rect =
                    Rect::from_center_size(pos2(full.center().x, full.top() + 92.0), vec2(pill_w, 42.0));
                blocked.push(pill_rect);
                ui.painter().rect_filled(pill_rect, 21.0, p.surface);
                ui.painter().rect_stroke(pill_rect, 21.0, Stroke::new(1.0, p.accent), egui::StrokeKind::Inside);
                let (dr, dresp) = Button::new(Kind::Ghost, "Dismiss").small().show_right(
                    ui,
                    p,
                    pill_rect.right() - 10.0,
                    pill_rect.center().y,
                    Id::unique("single-pending-dismiss"),
                );
                let (jr, jresp) = Button::new(Kind::Primary, &format!("Jump to {}", pending.label))
                    .small()
                    .show_right(
                        ui,
                        p,
                        dr.left() - 6.0,
                        pill_rect.center().y,
                        Id::unique("single-pending-jump"),
                    );
                let lbl = crate::pages::elide(
                    ui.painter(),
                    &format!("{}: {}", pending.reason, pending.label),
                    &theme::ui_semibold(13.0),
                    (jr.left() - pill_rect.left() - 24.0).max(50.0),
                );
                ui.painter().text(
                    pos2(pill_rect.left() + 16.0, pill_rect.center().y),
                    Align2::LEFT_CENTER,
                    lbl,
                    theme::ui_semibold(13.0),
                    p.ink,
                );
                if jresp.clicked() {
                    self.accept_pending_jump(pending.vref, pending.translation, library, settings, now, actions);
                } else if dresp.clicked() {
                    self.clear_voice_banner();
                }
            }
            VoiceBanner::AutoRecovery(rec) => {
                let pill_w = (full.width() - 48.0).min(680.0);
                let pill_rect =
                    Rect::from_center_size(pos2(full.center().x, full.bottom() - 56.0), vec2(pill_w, 40.0));
                blocked.push(pill_rect);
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
                    self.clear_voice_banner();
                } else if uresp.clicked() {
                    self.undo_auto_paraphrase(now);
                } else if let Some(ai) = alt_pick {
                    self.select_recovery_alternate(ai, now);
                }
            }
            VoiceBanner::QuickPicks { picks, .. } if !picks.is_empty() => {
                let pill_w = (full.width() - 48.0).min(720.0);
                let pill_rect =
                    Rect::from_center_size(pos2(full.center().x, full.bottom() - 56.0), vec2(pill_w, 40.0));
                blocked.push(pill_rect);
                ui.painter().rect_filled(pill_rect, 20.0, p.surface);
                ui.painter().rect_stroke(pill_rect, 20.0, Stroke::new(1.0, p.accent), egui::StrokeKind::Inside);
                let (dis_r, dis_resp) = Button::new(Kind::Ghost, "×").small().show_right(
                    ui,
                    p,
                    pill_rect.right() - 8.0,
                    pill_rect.center().y,
                    Id::unique("single-qp-dismiss"),
                );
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
                    self.clear_voice_banner();
                } else if let Some(idx) = chosen {
                    self.select_quick_pick(idx, now);
                }
            }
            VoiceBanner::QuickPicks { .. } | VoiceBanner::None => {}
        }

        // Subtle bottom-left live mic / recording indicator + theme-aware "Heard:" caption when top bar is hidden.
        let near = self.show_stage_hud
            || ctx.input(|i| i.pointer.hover_pos().is_some_and(|q| q.y < full.top() + 84.0))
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
            let caption_color = blend_color(stage_colors.bg, stage_colors.ink_muted, 0.72);
            ui.painter().text(
                pos2(dot_pos.x + 12.0, dot_pos.y),
                Align2::LEFT_CENTER,
                caption,
                theme::ui_medium(11.0),
                caption_color,
            );
        }

        let alpha = ctx.animate_bool_with_time(
            Id::unique("presenter-controls"),
            near,
            if settings.reduce_motion { 0.0 } else { 0.18 },
        );
        if alpha <= 0.01 {
            return blocked;
        }
        let bar_h = 48.0;
        let bar_w = (full.width() - 48.0).min(1040.0);
        let bar_rect = Rect::from_center_size(pos2(full.center().x, full.top() + 34.0), vec2(bar_w, bar_h));
        blocked.push(bar_rect);
        let mut bar = ui.new_child(egui::UiBuilder::new().max_rect(bar_rect));
        bar.set_opacity(alpha);

        bar.painter().rect_filled(bar_rect, 24.0, p.surface);
        bar.painter().rect_stroke(bar_rect, 24.0, Stroke::new(1.0, p.border), egui::StrokeKind::Inside);

        let cy = bar_rect.center().y;
        let compact = bar_rect.width() < 960.0;

        // Right-aligned controls laid out FIRST to establish `right_limit`.
        let right = bar_rect.right() - 12.0;
        let (er, eresp) = Button::new(Kind::Primary, if compact { "Exit" } else { "Exit (Esc)" })
            .small()
            .show_right(&mut bar, p, right, cy, Id::unique("pres-exit"));
        if eresp.clicked() {
            self.request_exit(&ctx, library, settings, stt);
        }

        let (dr, dresp) = Button::new(Kind::Secondary, if compact { "Desk (D)" } else { "Operator Desk (D)" })
            .small()
            .show_right(&mut bar, p, er.left() - 8.0, cy, Id::unique("pres-dual"));
        if dresp.clicked() {
            actions.push(Action::ToggleProjectorWindow);
        }
        let right_limit = dr.left() - 10.0;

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
        x = nr.right() + 8.0;

        // Blackout button
        let blackout_kind = if self.blackout { Kind::Primary } else { Kind::Secondary };
        let blank_lbl = match (self.blackout, compact) {
            (true, true) => "Unblank",
            (true, false) => "Unblank (B)",
            (false, true) => "Blank",
            (false, false) => "Blank (B)",
        };
        if x + 60.0 < right_limit {
            let (br, bresp) = Button::new(blackout_kind, blank_lbl)
                .small()
                .show_left(&mut bar, p, x, cy, Id::unique("pres-blank"));
            if bresp.clicked() {
                self.blackout = !self.blackout;
            }
            x = br.right() + 6.0;
        }

        // Wheel context toggle (prev / next verses around focus)
        if x + 76.0 < right_limit {
            let prev_kind = if self.show_next_preview { Kind::Secondary } else { Kind::Ghost };
            let wheel_lbl = match (self.show_next_preview, compact) {
                (true, true) => "Wheel",
                (true, false) => "Wheel: On",
                (false, true) => "Wheel Off",
                (false, false) => "Wheel: Off",
            };
            let (pr, presp) = Button::new(prev_kind, wheel_lbl)
                .small()
                .show_left(&mut bar, p, x, cy, Id::unique("pres-next-toggle"));
            if presp.clicked() {
                self.show_next_preview = !self.show_next_preview;
            }
            x = pr.right() + 6.0;
        }

        // Live translation switcher
        if x + 64.0 < right_limit {
            let active_abbrev = library
                .get(&settings.translation)
                .map(|e| e.meta.abbrev.clone())
                .unwrap_or_else(|| settings.translation.to_uppercase());
            let (tr_r, tr_resp) = Button::new(Kind::Secondary, &format!("{active_abbrev} ›"))
                .small()
                .show_left(&mut bar, p, x, cy, Id::unique("pres-translation"));
            show_translation_popup(&tr_resp, p, library, settings, actions);
            x = tr_r.right() + 6.0;
        }

        // Stage theme cycle
        if x + 78.0 < right_limit {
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
            x = tr.right() + 6.0;
        }

        // Live Listen (L) toggle
        if x + 76.0 < right_limit {
            let listen_label = match (&stt.status, compact) {
                (SttStatus::LoadingModel(_), _) => "Loading…",
                (SttStatus::Listening { .. }, true) => "• Live (L)",
                (SttStatus::Listening { .. }, false) => "• Listening (L)",
                (_, true) => "Listen",
                (_, false) => "Listen (L)",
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
        }

        // Audio source switcher (disabled while actively recording)
        if x + 70.0 < right_limit {
            let recording = stt.is_recording();
            let (sr_r, sr_resp) = Button::new(Kind::Secondary, &format!("{} ›", settings.stt_source_mode.short_label()))
                .small()
                .enabled(!recording)
                .show_left(&mut bar, p, x, cy, Id::unique("pres-audio-src"));
            if recording {
                sr_resp.on_hover_text("Stop recording to change audio input");
            } else {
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
            }
            x = sr_r.right() + 6.0;
        }

        // Record pill
        if x + 70.0 < right_limit {
            let rec_resp = if stt.is_recording() {
                let rec_lbl = format!("• REC {}", sermon::format_hms(stt.recording_elapsed_secs()));
                show_recording_pill_left(&mut bar, x, cy, &rec_lbl, Id::unique("pres-rec")).1
            } else {
                Button::new(Kind::Secondary, if compact { "• Rec" } else { "• Record" })
                    .small()
                    .show_left(&mut bar, p, x, cy, Id::unique("pres-rec"))
                    .1
            };
            if rec_resp.clicked() {
                self.toggle_recording(&ctx, library, settings, stt);
            }
        }

        blocked
    }
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use std::sync::Arc;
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
    fn find_pos_clamps_out_of_range_verse_to_last_verse() {
        let entries = [(10, 1, 1), (11, 2, 2), (12, 3, 3), (13, 4, 4)];
        assert_eq!(stage::find_pos(&entries, 99), Some(3));
        assert_eq!(stage::find_pos(&entries, 2), Some(1));
        assert_eq!(stage::find_pos(&[], 1), None);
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
    fn resolve_stage_populates_translation_abbrev_for_online_translations() {
        use bible_core::model::{TranslationBuilder, TranslationMeta};
        use bible_core::online::{BookShare, CachePolicy, FetchedChapter, OnlineConfig, ProviderKind, Source};
        use std::sync::{Arc, mpsc};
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
                // Mirrors real online parsers that build chapter translations with empty abbrev.
                let mut b = TranslationBuilder::new(TranslationMeta::default());
                b.begin_book(c.book());
                b.begin_chapter(c.chapter() as u32);
                b.begin_verse(1, 1);
                b.text("The book of the generation of Jesus Christ, the son of David, the son of Abraham.");
                Ok(FetchedChapter { chapter: b.finish(), copyright: Some("© Test".into()), fums_token: None })
            }
        }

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
        use bible_core::model::{TranslationBuilder, TranslationMeta};
        use bible_core::online::{BookShare, CachePolicy, FetchedChapter, OnlineConfig, ProviderKind, Source};
        use std::sync::Arc;
        use std::time::Duration;

        struct NoopSource;
        impl Source for NoopSource {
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
            fn fetch(&self, _key: &str, _c: ChapterIdx) -> anyhow::Result<FetchedChapter> {
                anyhow::bail!("unused")
            }
        }

        let dir = std::env::temp_dir().join(format!(
            "bible-rs-stage-fallback-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let mut lib = Library::open(&dir, Arc::new(|| {}));
        // Online entry with empty configured abbrev to verify uppercase-ID fallback in both
        // `library_abbrev` and `make_resolved`.
        lib.add_online_with_source(
            OnlineConfig {
                id: "custom-net".into(),
                abbrev: String::new(),
                name: "Custom Online".into(),
                provider: ProviderKind::Net,
                copyright: String::new(),
            },
            Arc::new(NoopSource),
        );

        let mat1_1 = VerseRef::new(BookId(39), 1, 1);
        let mut b = TranslationBuilder::new(TranslationMeta::default());
        b.begin_book(mat1_1.book);
        b.begin_chapter(mat1_1.chapter as u32);
        b.begin_verse(1, 1);
        b.text("The book of the generation of Jesus Christ.");
        let empty_meta_chapter = Arc::new(b.finish());
        assert!(empty_meta_chapter.meta.abbrev.is_empty());

        // 1. Empty chapter abbrev falls back to installed library entry's abbrev ("KJV").
        let resolved_lib = stage::make_resolved(&lib, "kjv", empty_meta_chapter.clone(), 0, mat1_1, 1);
        assert_eq!(resolved_lib.translation_abbrev, "KJV");

        // 2. Empty chapter abbrev + empty library entry abbrev falls back to uppercase ID.
        let resolved_empty_entry =
            stage::make_resolved(&lib, "custom-net", empty_meta_chapter.clone(), 0, mat1_1, 1);
        assert_eq!(resolved_empty_entry.translation_abbrev, "CUSTOM-NET");
        assert_eq!(stage::library_abbrev(&lib, "custom-net"), "CUSTOM-NET");

        // 3. Empty chapter abbrev + unknown translation ID falls back to uppercase ID.
        let resolved_unknown = stage::make_resolved(&lib, "esv", empty_meta_chapter, 0, mat1_1, 1);
        assert_eq!(resolved_unknown.translation_abbrev, "ESV");

        let _ = std::fs::remove_dir_all(&dir);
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
        let pending = p.pending_jump().expect("expected confirmation banner");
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

        // After moving into a new chapter and stepping verses (or preaching > 20 s), saying bare
        // "go back" steps back ONE verse in the current chapter instead of teleporting to an old book!
        let jn3_16 = VerseRef::new(BookId(42), 3, 16);
        let mat5_1 = VerseRef::new(BookId(39), 5, 1);
        let mat5_2 = VerseRef::new(BookId(39), 5, 2);
        let mat5_3 = VerseRef::new(BookId(39), 5, 3);
        p.set_verse(jn3_16, 10.0);
        p.set_verse(mat5_1, 11.0);
        p.step_next(&lib, "kjv", 12.0); // Matthew 5:2
        p.step_next(&lib, "kjv", 13.0); // Matthew 5:3
        p.process_transcript(&lib, &mut settings, "go back", true, 14.0, &mut actions);
        assert_eq!(p.verse, mat5_2, "bare 'go back' while reading Matthew 5 must go to 5:2, not John 3:16");

        // After preaching on a jumped verse for > 20 s without stepping, "go back" also steps back 1 verse.
        p.set_verse(jn3_16, 20.0);
        p.set_verse(mat5_3, 21.0);
        p.process_transcript(&lib, &mut settings, "go back", true, 60.0, &mut actions);
        assert_eq!(p.verse, mat5_2, "bare 'go back' after preaching > 20s must step back 1 verse");
        // Explicit "go back to John" still jumps straight back to John 3:16!
        p.process_transcript(&lib, &mut settings, "go back to john", true, 62.0, &mut actions);
        assert_eq!(p.verse, jn3_16);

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
        assert!(!p2.quick_picks().is_empty(), "ConfirmOnly must populate quick_picks");
        let idx = p2
            .quick_picks()
            .iter()
            .position(|s| s.vref == VerseRef::new(BookId(39), 6, 34))
            .expect("Matthew 6:34 should be in quick_picks");
        assert!(p2.select_quick_pick(idx, 11.0));
        assert_eq!(p2.verse, VerseRef::new(BookId(39), 6, 34));
        assert!(p2.quick_picks().is_empty());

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
        assert!(p3.quick_picks().is_empty());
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
        p.set_verse(john3_16, 1.0);
        p.projector_window = true;

        // 1. Auto-Paraphrase populates 6.5s AutoRecovery; Esc dismisses recovery, or Z undoes!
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
        assert!(p.auto_recovery().is_some(), "expected 6.5s auto_recovery banner");
        assert_eq!(p.back_target(), Some(john3_16));

        // Undo restores John 3:16 cleanly!
        assert!(p.undo_auto_paraphrase(11.0));
        assert_eq!(p.verse, john3_16);
        assert!(p.auto_recovery().is_none());

        // 2. Simple Esc confirmation when live projector window or active recording is open!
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

        // 1. Add passages + pin main text + change stage theme & wheel preview -> sync -> JSON round-trip -> rehydrate!
        p.set_verse(john3_16, 1.0);
        p.pin_main_text();
        p.add_service_passages("Rom 8:28, Ps 23:1");
        p.stage_theme = StageTheme::Sepia;
        p.show_next_preview = false;
        p.sync_to_settings(&mut settings);

        let json = serde_json::to_string(&settings).unwrap();
        let reloaded: Settings = serde_json::from_str(&json).unwrap();
        let p2 = Presenter::from_settings(&reloaded);
        assert_eq!(p2.main_text, Some(john3_16));
        assert_eq!(p2.service_queue, vec![rom8_28, ps23_1]);
        assert_eq!(p2.stage_theme, StageTheme::Sepia);
        assert!(!p2.show_next_preview);

        // 2. Unified Quick Jump: valid ref jumps live; keyword/typo falls back to Search tab!
        p.jump_input = "Romans 8:28".into();
        assert!(p.submit_jump_input(2.0), "valid reference should jump live");
        assert_eq!(p.verse, rom8_28);
        assert!(p.jump_input.is_empty());

        p.operator_tab = OperatorTab::Chapter;
        p.jump_input = "good shepherd".into();
        assert!(!p.submit_jump_input(3.0), "keyword should fall back to Verify tab");
        assert_eq!(p.operator_tab, OperatorTab::Verify);
        assert_eq!(p.search_input, "good shepherd");
        assert!(p.jump_input.is_empty());
    }

    #[test]
    fn ruc251_unified_advance_ledger_absorbs_overlapping_next_verse_and_glides_on_breath() {
        let lib = test_library();
        let mut settings = Settings::default();
        settings.translation = "kjv".into();
        settings.stt_auto_advance = true;
        settings.stt_auto_jump = true;
        let mut actions = Vec::new();

        // Start on John 3:13 with wheel OFF (single-verse mode) in passage flow.
        let mut p = Presenter::default();
        p.show_next_preview = false;
        let jn3_13 = VerseRef::new(BookId(42), 3, 13);
        let jn3_14 = VerseRef::new(BookId(42), 3, 14);
        let jn3_15 = VerseRef::new(BookId(42), 3, 15);
        p.set_verse(jn3_13, 1.0);
        p.tracker.on_jump(true); // cued passage read ("read from verse 13")

        // Speaker finishes reading John 3:13 cleanly -> holds until quiet breath!
        p.process_transcript(
            &lib,
            &mut settings,
            "and no man hath ascended up to heaven but he that came down from heaven even the son of man which is in heaven",
            true,
            2.0,
            &mut actions,
        );
        assert_eq!(p.verse, jn3_13, "must hold on 3:13 until breath or v14 words");

        // Speaker pauses quietly for 700 ms (waiting for v14 with no wheel) -> glides 13 -> 14!
        assert!(p.poll_vad_breath(&lib, &settings, false, 700, 3.0));
        assert_eq!(p.verse, jn3_14);

        // Speaker said "next verse" mid-breath 0.4s later before noticing v14 appeared ->
        // MUST BE ABSORBED by unified advance ledger so 13 -> 14 never double-skips to 15!
        p.process_transcript(&lib, &mut settings, "next verse", true, 3.4, &mut actions);
        assert_eq!(p.verse, jn3_14, "overlapping 'next verse' right after auto-advance must stay on 3:14");

        // A SECOND explicit "next verse" genuinely advances 14 -> 15!
        p.process_transcript(&lib, &mut settings, "next verse", true, 4.5, &mut actions);
        assert_eq!(p.verse, jn3_15, "second explicit 'next verse' should move 3:14 -> 3:15");
    }

    #[test]
    fn voice_banner_enforces_mutual_exclusivity() {
        let mut p = Presenter::default();
        let v1 = VerseRef::new(BookId(42), 3, 16);
        let v2 = VerseRef::new(BookId(44), 8, 28);

        p.voice_banner = VoiceBanner::PendingJump(PendingJump {
            vref: v1,
            label: "John 3:16".into(),
            reason: "Spoken reference",
            heard: "john 3 16".into(),
            translation: None,
        });
        assert!(p.pending_jump().is_some());
        assert!(p.quick_picks().is_empty());
        assert!(p.auto_recovery().is_none());

        p.voice_banner = VoiceBanner::QuickPicks {
            picks: vec![VoiceSuggestion {
                vref: v2,
                label: "Romans 8:28".into(),
                snippet: "All things work together".into(),
                score: 0.72,
                source: "Paraphrase",
            }],
            at: 1.0,
        };
        assert!(p.pending_jump().is_none());
        assert_eq!(p.quick_picks().len(), 1);
        assert!(p.auto_recovery().is_none());

        p.voice_banner = VoiceBanner::AutoRecovery(AutoRecovery {
            previous_verse: v1,
            projected_label: "Romans 8:28".into(),
            alternates: Vec::new(),
            expires_at: 8.0,
        });
        assert!(p.pending_jump().is_none());
        assert!(p.quick_picks().is_empty());
        assert!(p.auto_recovery().is_some());
    }

    #[test]
    fn request_exit_gates_projector_window_and_exit_clears_transient_state() {
        let lib = test_library();
        let settings = Settings::default();
        let mut stt = SttController::default();
        let ctx = egui::Context::default();

        let mut p = Presenter::default();
        p.active = true;
        p.projector_window = true;
        p.advance_locked = true;
        p.rolling_words = vec!["turn".into(), "to".into()];
        p.last_transcript = "turn to romans".into();
        p.live_status = Some("Holding".into());
        p.voice_banner = VoiceBanner::PendingJump(PendingJump {
            vref: VerseRef::new(BookId(44), 8, 28),
            label: "Romans 8:28".into(),
            reason: "Spoken reference",
            heard: "romans 8 28".into(),
            translation: None,
        });

        // With projector window open, request_exit must open confirm modal rather than exiting immediately.
        p.request_exit(&ctx, &lib, &settings, &mut stt);
        assert!(p.active);
        assert!(p.confirm_exit_open);

        // finish_exit exits and clears all transient state.
        p.finish_exit(&ctx, &lib, &settings, &mut stt);
        assert!(!p.active);
        assert!(!p.projector_window);
        assert!(!p.confirm_exit_open);
        assert!(!p.has_voice_banner());
        assert!(!p.advance_locked);
        assert!(p.rolling_words.is_empty());
        assert!(p.last_transcript.is_empty());
        assert!(p.live_status.is_none());
    }

    #[test]
    fn unexpired_auto_recovery_is_not_overwritten_by_quick_picks_and_pending_clears_rolling_words() {
        let lib = test_library();
        let mut settings = Settings::default();
        settings.translation = "kjv".into();
        settings.stt_auto_jump = false;
        let mut actions = Vec::new();

        // 1. Queuing a PendingJump clears rolling_words so dismissal doesn't re-parse stale words.
        let mut p = Presenter::default();
        p.verse = VerseRef::new(BookId(42), 3, 16);
        p.process_transcript(&lib, &mut settings, "turn to romans chapter eight verse twenty eight", true, 1.0, &mut actions);
        assert!(p.pending_jump().is_some(), "expected PendingJump when stt_auto_jump is false");
        assert!(p.rolling_words.is_empty(), "PendingJump should clear rolling_words");

        // 2. Unexpired AutoRecovery banner must not be replaced by a subsequent Tier-2 QuickPicks match.
        settings.stt_auto_jump = true;
        settings.stt_paraphrase_mode = ParaphraseMode::ConfirmOnly;
        p.verse = VerseRef::new(BookId(44), 8, 28);
        p.voice_banner = VoiceBanner::AutoRecovery(AutoRecovery {
            previous_verse: VerseRef::new(BookId(42), 3, 16),
            projected_label: "Romans 8:28".into(),
            alternates: Vec::new(),
            expires_at: 10.0,
        });
        p.process_transcript(
            &lib,
            &mut settings,
            "god loved humanity so deeply he gave his son for eternal life",
            true,
            5.0,
            &mut actions,
        );
        assert!(
            p.auto_recovery().is_some(),
            "unexpired AutoRecovery banner must survive a medium-confidence Tier-2 match"
        );
    }

    #[test]
    fn sync_tracker_resets_when_translation_id_changes_on_same_verse() {
        let lib = test_library();
        let mut p = Presenter::default();
        p.verse = VerseRef::new(BookId(42), 3, 16);

        let kjv = p.resolve(&lib, "kjv");
        p.sync_tracker(&kjv);
        let _ = p.tracker.feed("for god so loved the world that he gave his only begotten son", 1.0);
        assert!(p.tracker.progress() > 0.35);

        let web = p.resolve(&lib, "web");
        p.sync_tracker(&web);
        assert_eq!(p.tracker.progress(), 0.0, "translation switch must reset ReadingTracker progress");
    }

    #[test]
    fn navigation_invalidates_pending_voice_paraphrase_so_old_speech_never_overrides() {
        let lib = test_library();
        let mut settings = Settings::default();
        settings.translation = "kjv".into();
        let mut sem = semantic::SemanticController::default();

        let mut p = Presenter::default();
        p.verse = VerseRef::new(BookId(42), 3, 16);
        p.pending_voice_paraphrase = Some(voice::PendingVoiceParaphrase {
            window: "all things work together for good to them that love god".into(),
            heard: "all things work together for good to them that love god".into(),
            lex_rx: None,
            lex_ready: Some(voice::LexicalMatchResult { best_quote: None, lex_sugs: Vec::new() }),
            wait_semantic: true,
            origin_verse: p.verse,
            nav_gen: p.nav_generation,
            translation_id: settings.translation.clone(),
            queued_at: 1.0,
        });

        // Operator navigates to Psalm 23:1 before async lookup finishes -> clears pending lookup.
        let ps23 = VerseRef::new(BookId(18), 23, 1);
        p.set_verse(ps23, 2.0);
        assert!(p.pending_voice_paraphrase.is_none());
        assert!(!p.poll_pending_voice_paraphrase(&lib, &settings, &mut sem, 5.0));
        assert_eq!(p.verse, ps23);

        // Even if a stale pending lookup existed with an old nav_gen or translation, poll drops it.
        p.pending_voice_paraphrase = Some(voice::PendingVoiceParaphrase {
            window: "all things work together for good".into(),
            heard: "all things work together for good".into(),
            lex_rx: None,
            lex_ready: Some(voice::LexicalMatchResult { best_quote: None, lex_sugs: Vec::new() }),
            wait_semantic: true,
            origin_verse: ps23,
            nav_gen: p.nav_generation.wrapping_sub(1),
            translation_id: settings.translation.clone(),
            queued_at: 1.0,
        });
        assert!(!p.poll_pending_voice_paraphrase(&lib, &settings, &mut sem, 5.0));
        assert!(p.pending_voice_paraphrase.is_none());
        assert_eq!(p.verse, ps23);
    }

    #[test]
    fn ruc216_voice_translation_switch_preserves_verse_and_matches_online_editions() {
        use bible_core::online::{BookShare, CachePolicy, FetchedChapter, OnlineConfig, ProviderKind, Source};
        use std::sync::Arc;
        use std::time::Duration;

        struct DummyOnline;
        impl Source for DummyOnline {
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
            fn fetch(&self, _key: &str, _c: ChapterIdx) -> anyhow::Result<FetchedChapter> {
                anyhow::bail!("unused")
            }
        }

        let dir = std::env::temp_dir().join(format!(
            "bible-rs-voice-trans-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let mut lib = Library::open(&dir, Arc::new(|| {}));
        lib.add_online_with_source(
            OnlineConfig {
                id: "nlt".into(),
                abbrev: "NLT".into(),
                name: "New Living Translation".into(),
                provider: ProviderKind::Nlt,
                copyright: String::new(),
            },
            Arc::new(DummyOnline),
        );
        lib.add_online_with_source(
            OnlineConfig {
                id: "yv-100".into(),
                abbrev: "NASB1995".into(),
                name: "New American Standard Bible 1995".into(),
                provider: ProviderKind::YouVersion { bible_id: 100 },
                copyright: String::new(),
            },
            Arc::new(DummyOnline),
        );
        lib.add_online_with_source(
            OnlineConfig {
                id: "yv-2692".into(),
                abbrev: "NASB2020".into(),
                name: "New American Standard Bible 2020".into(),
                provider: ProviderKind::YouVersion { bible_id: 2692 },
                copyright: String::new(),
            },
            Arc::new(DummyOnline),
        );
        lib.add_online_with_source(
            OnlineConfig {
                id: "yv-93".into(),
                abbrev: "LSG".into(),
                name: "Louis Segond 1910".into(),
                provider: ProviderKind::YouVersion { bible_id: 93 },
                copyright: String::new(),
            },
            Arc::new(DummyOnline),
        );

        let mut settings = Settings::default();
        settings.translation = "kjv".into();
        settings.stt_auto_jump = true;
        let mut actions = Vec::new();
        let mut p = Presenter::default();
        let mat1_3 = VerseRef::new(BookId(39), 1, 3);
        p.set_verse(mat1_3, 1.0);

        // 1. "give me NLT" switches translation to NLT while keeping Matthew 1:3!
        p.process_transcript(&lib, &mut settings, "give me NLT", false, 2.0, &mut actions);
        assert_eq!(p.verse, mat1_3);
        assert_eq!(settings.translation, "nlt");
        assert!(matches!(actions.last(), Some(Action::SetTranslation(id)) if id == "nlt"));

        // Final for the same utterance is deduplicated.
        let count_before = actions.len();
        p.process_transcript(&lib, &mut settings, "give me NLT", true, 2.4, &mut actions);
        assert_eq!(actions.len(), count_before);

        // 2. Edition-suffixed online entries: with both NASB1995 (installed first) and NASB2020
        //    (installed second), bare "give me NASB" deterministically prefers the newest edition
        //    (NASB2020) rather than depending on insertion order.
        p.process_transcript(&lib, &mut settings, "give me NASB", true, 6.0, &mut actions);
        assert_eq!(p.verse, mat1_3);
        assert_eq!(settings.translation, "yv-2692");

        // Verify the same result when NASB2020 is installed BEFORE NASB1995 (order-independent).
        let rev_dir = std::env::temp_dir().join(format!(
            "bible-rs-voice-trans-rev-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&rev_dir);
        let mut rev_lib = Library::open(&rev_dir, Arc::new(|| {}));
        rev_lib.add_online_with_source(
            OnlineConfig {
                id: "yv-2692".into(),
                abbrev: "NASB2020".into(),
                name: "New American Standard Bible 2020".into(),
                provider: ProviderKind::YouVersion { bible_id: 2692 },
                copyright: String::new(),
            },
            Arc::new(DummyOnline),
        );
        rev_lib.add_online_with_source(
            OnlineConfig {
                id: "yv-100".into(),
                abbrev: "NASB1995".into(),
                name: "New American Standard Bible 1995".into(),
                provider: ProviderKind::YouVersion { bible_id: 100 },
                copyright: String::new(),
            },
            Arc::new(DummyOnline),
        );
        assert_eq!(
            voice::find_installed_translation(&rev_lib, "nasb").map(|e| e.meta.id.as_str()),
            Some("yv-2692"),
            "bare NASB should prefer newest edition (NASB2020) regardless of installation order"
        );
        let _ = std::fs::remove_dir_all(&rev_dir);

        // 3. Combined verse + translation in one utterance jumps to verse AND switches translation.
        let rom8_28 = VerseRef::new(BookId(44), 8, 28);
        p.process_transcript(&lib, &mut settings, "Romans 8 verse 28 in KJV", true, 10.0, &mut actions);
        assert_eq!(p.verse, rom8_28);
        assert_eq!(settings.translation, "kjv");

        // 4. Real-world interim -> final progression: interim jumps to verse, final adds "in NLT"
        //    and switches translation even though `target == self.verse`!
        let jn3_16 = VerseRef::new(BookId(42), 3, 16);
        p.process_transcript(&lib, &mut settings, "John 3 verse 16", false, 15.0, &mut actions);
        assert_eq!(p.verse, jn3_16);
        assert_eq!(settings.translation, "kjv");
        p.process_transcript(&lib, &mut settings, "John 3 verse 16 in NLT", true, 15.6, &mut actions);
        assert_eq!(p.verse, jn3_16);
        assert_eq!(settings.translation, "nlt");

        // 5. Custom/non-English installed translation matched dynamically (standalone AND combined
        //    with a spoken reference: "Matthew 1:3 in Louis Segond").
        p.process_transcript(&lib, &mut settings, "switch to LSG", true, 20.0, &mut actions);
        assert_eq!(p.verse, jn3_16);
        assert_eq!(settings.translation, "yv-93");

        p.process_transcript(&lib, &mut settings, "give me NASB 2020", true, 22.0, &mut actions);
        assert_eq!(settings.translation, "yv-2692", "edition-specific request should select NASB2020");

        p.process_transcript(&lib, &mut settings, "give me NASB 1995", true, 24.0, &mut actions);
        assert_eq!(settings.translation, "yv-100", "edition-specific request should select NASB1995");

        p.process_transcript(&lib, &mut settings, "Matthew 1 verse 3 in Louis Segond", true, 26.0, &mut actions);
        assert_eq!(p.verse, mat1_3);
        assert_eq!(settings.translation, "yv-93", "combined reference + custom translation should apply both");

        // 6. Confirm mode preserves requested translation on PendingJump without mutating live stage,
        //    and accepting a PendingJump with a missing translation reports status feedback.
        settings.stt_auto_jump = false;
        p.process_transcript(&lib, &mut settings, "Psalm 23 verse 1 in ESV", true, 30.0, &mut actions);
        assert_eq!(p.verse, mat1_3);
        assert_eq!(settings.translation, "yv-93");
        let pending = p.pending_jump().cloned().expect("expected PendingJump in confirm mode");
        assert_eq!(pending.vref, VerseRef::new(BookId(18), 23, 1));
        assert_eq!(pending.translation.as_deref(), Some("esv"));

        p.accept_pending_jump(pending.vref, pending.translation, &lib, &mut settings, 31.0, &mut actions);
        assert_eq!(p.verse, VerseRef::new(BookId(18), 23, 1));
        assert_eq!(settings.translation, "yv-93");
        assert!(
            p.live_status.as_deref().is_some_and(|s| s.contains("ESV not installed")),
            "expected missing translation status, got {:?}",
            p.live_status
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ruc249_clean_stage_defaults_on_persists_and_esc_hides_explicit_hud_first() {
        let mut settings = Settings::default();
        assert!(settings.presenter_clean_stage, "clean_stage should default on for distraction-free calls");

        let mut p = Presenter::from_settings(&settings);
        assert!(p.clean_stage);
        assert!(!p.show_stage_hud);

        // Explicitly revealing HUD via `H` is dismissed by `Esc` before exiting presentation mode.
        p.show_stage_hud = true;
        assert!(!p.handle_escape_layer(false), "first Esc should dismiss explicit stage HUD");
        assert!(!p.show_stage_hud);
        assert!(p.handle_escape_layer(false), "second Esc exits clean single-screen stage");

        // Persisting clean_stage back to Settings round-trips cleanly.
        p.clean_stage = false;
        p.sync_to_settings(&mut settings);
        assert!(!settings.presenter_clean_stage);
        assert!(!Presenter::from_settings(&settings).clean_stage);
    }

    #[test]
    fn ruc249_fullscreen_transitions_and_operator_f_shortcut_preserve_projected_verse() {
        let lib = test_library();
        let settings = Settings::default();
        let mut stt = SttController::default();
        let ctx = egui::Context::default();

        let mat1_3 = VerseRef::new(BookId(39), 1, 3);
        let mut p = Presenter::default();
        p.enter_mode(&ctx, mat1_3, true);
        assert!(p.active && p.projector_window);
        assert_eq!(p.verse, mat1_3);

        // Pressing `F` in Operator Console queues fullscreen toggle for the Projector Window
        // while keeping the exact projected verse intact.
        let mut input = egui::RawInput::default();
        input.events.push(egui::Event::Key {
            key: Key::F,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        });
        let mut out = ctx.run_ui(input, |_| {
            p.handle_keys(&ctx, &lib, &settings, &mut stt, 2.0);
        });
        out.textures_delta.clear();
        assert_eq!(p.projector_fullscreen_cmd, Some(true));
        assert_eq!(p.verse, mat1_3);

        // Switching between Dual-Screen and Single-Screen fullscreen preserves the projected verse.
        p.toggle_projector_window(&ctx);
        assert!(!p.projector_window);
        assert_eq!(p.verse, mat1_3);
        p.toggle_projector_window(&ctx);
        assert!(p.projector_window);
        assert_eq!(p.verse, mat1_3);
    }
}
