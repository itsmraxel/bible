//! Presentation / Projection Mode state machine for live Scripture reading and church projection.
//!
//! Drives the centered vertical focus wheel, voice command routing, anticipatory reading tracker,
//! 3-tier paraphrase verification, Main Sermon Text anchor, and passage history — rendered natively
//! by GPUI in `gpui_ui::presenter`.

mod stage;
mod voice;

pub use stage::{ResolvedVerse, StageContent, StageTheme, next_verse_ref, prev_verse_ref, resolve_stage};
pub use voice::{AutoRecovery, ParaphraseMode, PendingJump, VoiceBanner, VoiceSuggestion};

use std::collections::HashMap;

use bible_core::VerseRef;
use bible_core::books::BookId;
use bible_core::library::Library;
use bible_core::speech_match::ReadingTracker;

use crate::actions::Action;
use crate::app::Settings;
use crate::motion::Spring;
use crate::semantic;
use crate::stt::SttController;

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
    /// Main Sermon Text anchor (automatically set to the opening passage for "back to our main text").
    pub main_text: Option<VerseRef>,
    /// Recent passage history stack (non-adjacent jumps / chapter switches), newest last.
    pub verse_history: Vec<VerseRef>,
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
    #[allow(dead_code)]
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
    /// Cached resolved stage content keyed by `(verse, translation_id, online_gen)` so idle
    /// repaints skip library locks and chapter lookups.
    cached_stage: Option<(VerseRef, String, u64, StageContent)>,
    /// Latest async online-fetch generation observed from the app shell.
    online_gen: u64,
}

impl Default for Presenter {
    fn default() -> Self {
        Self {
            active: false,
            projector_window: false,
            projector_fullscreen: false,
            blackout: false,
            show_next_preview: true,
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
            cached_stage: None,
            online_gen: 0,
        }
    }
}

impl Presenter {
    /// Hydrates Presentation Mode's persisted stage theme and wheel context preference from `settings`.
    pub fn from_settings(settings: &Settings) -> Self {
        Self {
            stage_theme: settings.presenter_stage_theme,
            show_next_preview: settings.presenter_show_next_preview,
            ..Self::default()
        }
    }

    /// Syncs mutable presenter preferences back into `settings` for persistence.
    pub fn sync_to_settings(&self, settings: &mut Settings) {
        if settings.presenter_stage_theme != self.stage_theme {
            settings.presenter_stage_theme = self.stage_theme;
        }
        if settings.presenter_show_next_preview != self.show_next_preview {
            settings.presenter_show_next_preview = self.show_next_preview;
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
        let is_fresh_peek = self
            .last_passage_jump
            .is_some_and(|(landing, at)| landing == self.verse && (now - at).abs() <= PEEK_WINDOW_S);
        if is_fresh_peek && self.go_back_history(now) {
            return true;
        }
        self.step_prev(library, translation_id, now)
    }

    /// Simple `Esc` handler: dismisses open modal/banner first, then confirms before closing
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
        if is_recording || self.projector_window {
            self.confirm_exit_open = true;
            return false;
        }
        true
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
    pub fn handle_scroll(&mut self, delta_y: f32, library: &Library, translation_id: &str, now: f64) -> bool {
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
            self.cached_stage =
                Some((self.verse, translation_id.to_string(), self.online_gen, content.clone()));
        } else {
            self.cached_stage = None;
        }
        content
    }

    // -------------------------------------------------------------------------
    // UI-agnostic Presenter hooks (used by GPUI Presentation Stage & Operator Desk)
    // -------------------------------------------------------------------------

    /// Enters presentation mode without touching egui viewports.
    pub fn enter_gpui(&mut self, verse: VerseRef, projector_window: bool, now: f64) {
        self.active = true;
        self.projector_window = projector_window;
        self.blackout = false;
        self.confirm_exit_open = false;
        self.main_text = Some(verse);
        self.set_verse(verse, now);
        if !projector_window {
            self.single_screen_entered_at = now;
        }
    }

    /// Exits presentation mode and clears transient session state without touching egui.
    pub fn exit_gpui(&mut self) {
        self.active = false;
        self.projector_window = false;
        self.projector_fullscreen = false;
        self.projector_fullscreen_cmd = None;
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
        self.cached_stage = None;
    }

    /// Cached stage resolution for GPUI views.
    pub fn resolve_cached_gpui(&mut self, library: &Library, translation_id: &str) -> StageContent {
        self.resolve_cached(library, translation_id)
    }

    /// Advances the wheel roll spring animation at timestamp `now`, returning
    /// `(progress_0_to_1, still_animating)`.
    pub fn tick_roll_anim(&mut self, now: f64, reduce_motion: bool) -> (f32, bool) {
        let t = self.verse_anim.update(1.0, self.anim_since, now, reduce_motion).clamp(0.0, 1.0);
        (t, self.verse_anim.moving())
    }

    pub fn roll_dir(&self) -> f32 {
        self.roll_dir
    }

    pub fn single_screen_entered_at(&self) -> f64 {
        self.single_screen_entered_at
    }

    pub fn last_transcript(&self) -> &str {
        &self.last_transcript
    }

    pub fn clear_last_logged_verse(&mut self) {
        self.last_logged_verse = None;
    }

    /// Expires any timed-out voice recovery banner.
    pub fn expire_banners(&mut self, now: f64) -> bool {
        if self.auto_recovery().is_some_and(|r| now >= r.expires_at) {
            self.clear_voice_banner();
            return true;
        }
        false
    }

    /// Accepts an active `PendingJump` voice banner (if present) and returns any switched translation.
    pub fn confirm_pending_jump_gpui(
        &mut self,
        library: &Library,
        settings: &mut Settings,
        now: f64,
    ) -> Vec<Action> {
        let mut actions = Vec::new();
        if let Some(pj) = self.pending_jump().cloned() {
            self.accept_pending_jump(pj.vref, pj.translation, library, settings, now, &mut actions);
        }
        actions
    }

    /// Polls any in-flight async lexical/semantic paraphrase lookup.
    pub fn poll_pending_voice_paraphrase_gpui(
        &mut self,
        library: &Library,
        settings: &Settings,
        semantic: &mut semantic::SemanticController,
        now: f64,
    ) -> bool {
        self.poll_pending_voice_paraphrase(library, settings, semantic, now)
    }

    /// Logs the currently projected verse into an active sermon recording once per `(verse, abbrev)`.
    pub fn log_projected_verse_if_recording(&mut self, content: &StageContent, stt: &mut SttController) {
        if self.active
            && stt.is_recording()
            && let StageContent::Ready { current, .. } = content
        {
            let key = (current.vref, current.translation_abbrev.clone());
            if self.last_logged_verse.as_ref() != Some(&key) {
                let plain = plain_verse_text(current);
                stt.record_projected_verse(&current.reference_label, &current.translation_abbrev, &plain);
                self.last_logged_verse = Some(key);
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use bible_core::{BookId, ChapterIdx};
    use std::sync::Arc;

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
        use bible_core::online::{
            BookShare, CachePolicy, FetchedChapter, OnlineConfig, ProviderKind, Source,
        };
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
                Ok(FetchedChapter {
                    chapter: b.finish(), copyright: Some("© Test".into()), fums_token: None
                })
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
                provider: ProviderKind::YouVersion { bible_id: 116 },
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
        use bible_core::online::{
            BookShare, CachePolicy, FetchedChapter, OnlineConfig, ProviderKind, Source,
        };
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
                provider: ProviderKind::YouVersion { bible_id: 107 },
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
        p.process_transcript(
            &lib,
            &mut settings,
            "let us open to salm twenty three verse one",
            true,
            1.0,
            &mut actions,
        );
        assert_eq!(p.verse, VerseRef::new(BookId(18), 23, 1));

        // 2. Speaker reads the first half of Psalm 23:1 -> stays on 23:1 while tracking progress.
        p.process_transcript(&lib, &mut settings, "the lord is my shepherd", false, 2.0, &mut actions);
        assert_eq!(p.verse, VerseRef::new(BookId(18), 23, 1));
        assert!(p.tracker.progress() > 0.4);

        // Speaker finishes 23:1 and starts reading the faded preview of 23:2 -> seamlessly advances to 23:2!
        p.process_transcript(
            &lib,
            &mut settings,
            "i shall not want he maketh me to lie down",
            false,
            3.5,
            &mut actions,
        );
        assert_eq!(p.verse, VerseRef::new(BookId(18), 23, 2));

        // 3. When auto-jump is off (Confirm mode), a spoken reference queues a PendingJump banner instead of jumping.
        settings.stt_auto_jump = false;
        p.process_transcript(
            &lib,
            &mut settings,
            "turn to romans chapter eight verse twenty eight",
            true,
            6.0,
            &mut actions,
        );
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
    fn operator_main_text_and_history() {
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
        p.process_transcript(
            &lib,
            &mut settings,
            "turn to matthew chapter 7 verse 7",
            true,
            2.0,
            &mut actions,
        );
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
    fn p1_persisted_stage_prefs_and_jump_to_search_fallback() {
        let mut settings = Settings::default();
        let mut p = Presenter::from_settings(&settings);
        let rom8_28 = VerseRef::new(BookId(44), 8, 28);

        // 1. Change stage theme & wheel preview -> sync -> JSON round-trip -> rehydrate!
        p.stage_theme = StageTheme::Sepia;
        p.show_next_preview = false;
        p.sync_to_settings(&mut settings);

        let json = serde_json::to_string(&settings).unwrap();
        let reloaded: Settings = serde_json::from_str(&json).unwrap();
        let p2 = Presenter::from_settings(&reloaded);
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

        // With voice banner active, first Esc dismisses the banner; next Esc opens confirm modal.
        assert!(!p.handle_escape_layer(false));
        assert!(!p.has_voice_banner());
        assert!(!p.handle_escape_layer(false));
        assert!(p.active);
        assert!(p.confirm_exit_open);

        // exit_gpui exits and clears all transient state.
        p.exit_gpui();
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
        p.process_transcript(
            &lib,
            &mut settings,
            "turn to romans chapter eight verse twenty eight",
            true,
            1.0,
            &mut actions,
        );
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
        use bible_core::online::{
            BookShare, CachePolicy, FetchedChapter, OnlineConfig, ProviderKind, Source,
        };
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
                provider: ProviderKind::YouVersion { bible_id: 116 },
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

        p.process_transcript(
            &lib,
            &mut settings,
            "Matthew 1 verse 3 in Louis Segond",
            true,
            26.0,
            &mut actions,
        );
        assert_eq!(p.verse, mat1_3);
        assert_eq!(
            settings.translation, "yv-93",
            "combined reference + custom translation should apply both"
        );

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
    fn ruc249_mode_transitions_preserve_projected_verse() {
        let mat1_3 = VerseRef::new(BookId(39), 1, 3);
        let mut p = Presenter::default();
        p.enter_gpui(mat1_3, true, 0.0);
        assert!(p.active && p.projector_window);
        assert_eq!(p.verse, mat1_3);

        // Switching between Dual-Screen and Single-Screen preserves the projected verse.
        p.projector_window = false;
        assert_eq!(p.verse, mat1_3);
        p.projector_window = true;
        assert_eq!(p.verse, mat1_3);
    }
}
