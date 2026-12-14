//! Live speech tracking, voice command routing, 3-tier paraphrase projection, and STT console card.

use std::sync::{Arc, mpsc};

use bible_core::VerseRef;
use bible_core::books::BookId;
use bible_core::library::{Entry, EntryKind, Library};
use bible_core::model::Translation;
use bible_core::speech_match::{self, ReadingTracker, SpokenIntent, TrackerEvent};
use eframe::egui;
use serde::{Deserialize, Serialize};

use crate::actions::Action;
use crate::app::Settings;
use crate::semantic::{self, SemanticController};
use crate::stt::SttController;

use super::Presenter;
use super::stage::{ResolvedVerse, StageContent, format_vref, truncate_utf8};

/// Result of off-UI-thread multi-translation lexical quote & paraphrase scanning.
pub(super) struct LexicalMatchResult {
    pub best_quote: Option<(VerseRef, f32)>,
    pub lex_sugs: Vec<speech_match::VerseSuggestion>,
}

/// In-flight async lexical + semantic paraphrase lookup queued from a finalized live transcript.
pub(super) struct PendingVoiceParaphrase {
    pub window: String,
    pub heard: String,
    pub lex_rx: Option<mpsc::Receiver<LexicalMatchResult>>,
    pub lex_ready: Option<LexicalMatchResult>,
    pub wait_semantic: bool,
    pub origin_verse: VerseRef,
    pub nav_gen: u64,
    pub translation_id: String,
    pub queued_at: f64,
}

/// Spoken verse suggestion awaiting 1-click confirmation when Auto-Jump is off (or on lower-confidence quote matches).
#[derive(Debug, Clone)]
pub struct PendingJump {
    pub vref: VerseRef,
    pub label: String,
    pub reason: &'static str,
    pub heard: String,
    /// Optional translation code requested alongside the spoken reference (e.g. `"nlt"`).
    pub translation: Option<String>,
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

/// Mutually exclusive active voice-action banner shown in the Operator STT card and Single-Screen HUD.
#[derive(Debug, Clone, Default)]
pub enum VoiceBanner {
    #[default]
    None,
    PendingJump(PendingJump),
    QuickPicks {
        picks: Vec<VoiceSuggestion>,
        at: f64,
    },
    AutoRecovery(AutoRecovery),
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
    pub const ALL: [ParaphraseMode; 3] =
        [ParaphraseMode::AutoSmart, ParaphraseMode::ConfirmOnly, ParaphraseMode::SoloHandsFree];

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
            ParaphraseMode::AutoSmart => "Auto-projects clear or cued matches; shows [1][2][3] on ties",
            ParaphraseMode::ConfirmOnly => "Always shows [1][2][3] quick-picks before projecting",
            ParaphraseMode::SoloHandsFree => "Lower threshold for solo presenters without an operator",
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

/// Source of a verse-to-verse step, tracked in the unified advance ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AdvanceSource {
    AutoReading,
    VoiceCommand,
    Manual,
}

/// Unified advance ledger entry preventing auto-advance + trailing "next verse" double-skips.
#[derive(Debug, Clone, Copy)]
pub(super) struct AdvanceRecord {
    pub to: VerseRef,
    pub at: f64,
    pub source: AdvanceSource,
}

/// Deduplication key for voice navigation/control commands across interim + final STT chunks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum VoiceCommandKey {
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

impl Presenter {
    pub fn pending_jump(&self) -> Option<&PendingJump> {
        match &self.voice_banner {
            VoiceBanner::PendingJump(p) => Some(p),
            _ => None,
        }
    }

    pub fn quick_picks(&self) -> &[VoiceSuggestion] {
        match &self.voice_banner {
            VoiceBanner::QuickPicks { picks, .. } => picks.as_slice(),
            _ => &[],
        }
    }

    pub fn auto_recovery(&self) -> Option<&AutoRecovery> {
        match &self.voice_banner {
            VoiceBanner::AutoRecovery(r) => Some(r),
            _ => None,
        }
    }

    pub fn has_voice_banner(&self) -> bool {
        !matches!(self.voice_banner, VoiceBanner::None)
    }

    pub fn clear_voice_banner(&mut self) {
        self.voice_banner = VoiceBanner::None;
    }

    /// Accepts a confirmed `PendingJump` banner, jumping to its target verse and applying any
    /// requested translation (reporting in `live_status` if that translation is not installed).
    pub(super) fn accept_pending_jump(
        &mut self,
        vref: VerseRef,
        translation: Option<String>,
        library: &Library,
        settings: &mut Settings,
        now: f64,
        actions: &mut Vec<Action>,
    ) {
        self.set_verse(vref, now);
        let base_label = format_vref(vref);
        if let Some(code) = translation {
            if let Some(entry) = find_installed_translation(library, &code) {
                let id = entry.meta.id.clone();
                let abbrev = if !entry.meta.abbrev.is_empty() {
                    entry.meta.abbrev.clone()
                } else {
                    id.to_uppercase()
                };
                if settings.translation != id {
                    settings.translation = id.clone();
                    actions.push(Action::SetTranslation(id));
                }
                self.live_status = Some(format!("Jumped → {base_label} ({abbrev})"));
            } else {
                self.live_status =
                    Some(format!("Jumped → {base_label} ({} not installed)", code.to_uppercase()));
            }
        }
        self.clear_voice_banner();
        self.rolling_words.clear();
    }

    /// Undoes a recent Tier-1 automatic paraphrase projection (restoring the verse that was on stage).
    pub fn undo_auto_paraphrase(&mut self, now: f64) -> bool {
        if matches!(self.voice_banner, VoiceBanner::AutoRecovery(_))
            && let VoiceBanner::AutoRecovery(rec) = std::mem::take(&mut self.voice_banner)
        {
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
        let Some(pick) = self.auto_recovery().and_then(|r| r.alternates.get(alt_idx)).cloned() else {
            return false;
        };
        self.clear_voice_banner();
        self.set_verse_internal(pick.vref, 0.45, now, false);
        self.last_spoken_jump = Some((pick.vref, now));
        self.last_paraphrase_jump = Some((pick.vref, now));
        self.live_status = Some(format!("Switched → {}", pick.label));
        true
    }

    /// Projects one of the Tier-2 quick-pick suggestions (0-indexed: 0, 1, or 2).
    pub fn select_quick_pick(&mut self, idx: usize, now: f64) -> bool {
        if let Some(pick) = self.quick_picks().get(idx).cloned() {
            self.set_verse(pick.vref, now);
            self.last_spoken_jump = Some((pick.vref, now));
            self.last_paraphrase_jump = Some((pick.vref, now));
            self.clear_voice_banner();
            self.rolling_words.clear();
            self.live_status = Some(format!("Selected → {}", pick.label));
            true
        } else {
            false
        }
    }

    /// Deduplicates voice navigation/control commands across interim + final transcripts so a
    /// single spoken command ("next", "go to the next verse", "previous verse", "go back")
    /// executes immediately once on interim and is NOT re-executed when its final arrives.
    pub(super) fn should_skip_voice_command(
        &mut self,
        key: VoiceCommandKey,
        is_final: bool,
        now: f64,
    ) -> bool {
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

    /// Evaluates real-time VAD speech/silence state for anticipatory end-of-verse page turns in
    /// single-verse mode (when the faded next-verse wheel is hidden).
    pub fn poll_vad_breath(
        &mut self,
        library: &Library,
        settings: &Settings,
        speaking: bool,
        silence_ms: u32,
        now: f64,
    ) -> bool {
        let stage = self.resolve(library, &settings.translation);
        self.sync_tracker(&stage);
        match self.tracker.on_vad_state(speaking, silence_ms, self.show_next_preview, now) {
            TrackerEvent::AdvanceNext => {
                if self.step_next_with_source(
                    library,
                    &settings.translation,
                    now,
                    AdvanceSource::AutoReading,
                ) {
                    self.rolling_words.clear();
                    self.clear_voice_banner();
                    self.live_status = Some(format!("Auto-advanced → {}", format_vref(self.verse)));
                    return true;
                }
                false
            }
            _ => false,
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
        self.process_transcript_with_semantic(library, settings, None, None, text, is_final, now, actions);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn process_transcript_with_semantic(
        &mut self,
        library: &Library,
        settings: &mut Settings,
        semantic: Option<&mut SemanticController>,
        wake_ctx: Option<&egui::Context>,
        text: &str,
        is_final: bool,
        now: f64,
        actions: &mut Vec<Action>,
    ) {
        let wake = wake_ctx.map(|c| {
            let c = c.clone();
            Arc::new(move || c.request_repaint()) as Arc<dyn Fn() + Send + Sync>
        });
        self.process_transcript_with_wakeup(library, settings, semantic, wake, text, is_final, now, actions);
    }

    /// UI-framework-independent transcript ingestion used by both GPUI and legacy egui.
    #[allow(clippy::too_many_arguments)]
    pub fn process_transcript_with_wakeup(
        &mut self,
        library: &Library,
        settings: &mut Settings,
        mut semantic: Option<&mut SemanticController>,
        wake_cb: Option<Arc<dyn Fn() + Send + Sync>>,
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
        if is_final {
            if self.recent_transcripts.last().map(String::as_str) != Some(trimmed) {
                self.recent_transcripts.push(trimmed.to_string());
                if self.recent_transcripts.len() > 8 {
                    self.recent_transcripts.remove(0);
                }
            }
        }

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
        let (mut intent, matched_rolling) =
            if let Some(i) = speech_match::parse_spoken_reference(trimmed, Some(self.verse)) {
                (Some(i), false)
            } else if let Some(i) = speech_match::parse_spoken_reference(&rolling_tail, Some(self.verse)) {
                (Some(i), true)
            } else {
                // Dynamic fallback for custom / non-English installed translations outside the
                // built-in English alias table (e.g. "give me Louis Segond", "switch to Kinyarwanda").
                let dyn_intent = extract_installed_translation_id(library, trimmed)
                    .or_else(|| extract_installed_translation_id(library, &rolling_tail))
                    .map(SpokenIntent::SwitchTranslation);
                (dyn_intent, false)
            };

        // Enrich combined reference utterances targeting a custom / non-English installed
        // translation outside the built-in alias table (e.g. "Matthew 1:3 in Louis Segond").
        if let Some(SpokenIntent::Reference { ref mut translation, .. }) = intent
            && translation.is_none()
        {
            let src = if matched_rolling { rolling_tail.as_str() } else { trimmed };
            *translation = extract_installed_translation_id(library, src);
        }

        if let Some(intent) = intent {
            match intent {
                SpokenIntent::NextVerse => {
                    // Never execute relative step commands from the 14-word rolling history buffer.
                    if matched_rolling {
                        return;
                    }
                    if self.should_skip_voice_command(VoiceCommandKey::NextVerse, is_final, now) {
                        self.rolling_words.clear();
                        return;
                    }
                    // Unified Advance Ledger: if ReadingTracker already auto-advanced onto this
                    // verse within the last 2.5s (while the speaker was mid-breath saying "next"
                    // before seeing the screen update) and they haven't started reading it yet,
                    // absorb this trailing "next verse" so 13 -> 14 never double-skips to 15!
                    // Clear the record so a SECOND "next verse" genuinely advances to 15.
                    if let Some(adv) = self.last_advance
                        && adv.source == AdvanceSource::AutoReading
                        && adv.to == self.verse
                        && (now - adv.at).abs() < 2.5
                        && (self.tracker.current_ref() != Some(self.verse)
                            || self.tracker.progress() < 0.15)
                    {
                        self.last_advance = None;
                        self.rolling_words.clear();
                        self.live_status = Some(format!("On {} (already advanced)", format_vref(self.verse)));
                        return;
                    }
                    if self.step_next_with_source(library, &settings.translation, now, AdvanceSource::VoiceCommand)
                    {
                        self.rolling_words.clear();
                        self.clear_voice_banner();
                        self.live_status = Some(format!("Voice command → {}", format_vref(self.verse)));
                    }
                    return;
                }
                SpokenIntent::PrevVerse => {
                    if matched_rolling {
                        return;
                    }
                    if self.should_skip_voice_command(VoiceCommandKey::PrevVerse, is_final, now) {
                        self.rolling_words.clear();
                        return;
                    }
                    if self.step_prev(library, &settings.translation, now) {
                        self.last_advance = None;
                        self.rolling_words.clear();
                        self.clear_voice_banner();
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
                        self.clear_voice_banner();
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
                        self.clear_voice_banner();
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
                    self.clear_voice_banner();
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
                    self.clear_voice_banner();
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
                    self.live_status =
                        Some(format!("Holding on {} (auto-advance paused)", format_vref(self.verse)));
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
                    self.live_status =
                        Some(if blank { "Screen blanked".into() } else { "Screen restored".into() });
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
                    if let Some(entry) = find_installed_translation(library, &wanted) {
                        let id = entry.meta.id.clone();
                        let abbrev = if !entry.meta.abbrev.is_empty() {
                            entry.meta.abbrev.clone()
                        } else {
                            id.to_uppercase()
                        };
                        settings.translation = id.clone();
                        actions.push(Action::SetTranslation(id));
                        self.rolling_words.clear();
                        self.live_status = Some(format!("Switched translation → {abbrev}"));
                    } else {
                        self.live_status =
                            Some(format!("Translation '{}' not installed yet", wanted.to_uppercase()));
                    }
                    return;
                }
                SpokenIntent::Reference { reference, confidence, translation, .. } => {
                    if is_final {
                        self.interim_cmd_fired = None;
                    }
                    let target =
                        VerseRef::new(reference.book, reference.chapter, reference.verse.unwrap_or(1));
                    let duplicate =
                        self.last_spoken_jump.is_some_and(|(v, t)| v == target && (now - t).abs() < 4.0);
                    let can_auto_jump = settings.stt_auto_jump && confidence >= 0.72;

                    // Apply requested translation immediately when auto-jumping OR when already on
                    // the target verse (including interim "Matthew 1:3" -> final "Matthew 1:3 in NLT").
                    let mut switched_abbrev: Option<String> = None;
                    let mut missing_trans: Option<String> = None;
                    if let Some(ref code) = translation
                        && (can_auto_jump || target == self.verse)
                    {
                        if let Some(entry) = find_installed_translation(library, code) {
                            let id = entry.meta.id.clone();
                            let abbrev = if !entry.meta.abbrev.is_empty() {
                                entry.meta.abbrev.clone()
                            } else {
                                id.to_uppercase()
                            };
                            if settings.translation != id {
                                settings.translation = id.clone();
                                actions.push(Action::SetTranslation(id));
                                switched_abbrev = Some(abbrev);
                            }
                        } else {
                            missing_trans = Some(code.to_uppercase());
                        }
                    }

                    if target != self.verse && !duplicate {
                        let base_label = format_vref(target);
                        if can_auto_jump {
                            let lower_src = trimmed.to_ascii_lowercase();
                            let is_passage_range = reference.verse_end.is_some()
                                || lower_src.contains("from verse")
                                || lower_src.contains("starting at")
                                || lower_src.contains("read from");
                            self.tracker.on_jump(is_passage_range);
                            self.set_verse(target, now);
                            self.last_advance = None;
                            self.last_spoken_jump = Some((target, now));
                            self.clear_voice_banner();
                            self.rolling_words.clear();
                            self.live_status = Some(match (switched_abbrev, missing_trans) {
                                (Some(abbrev), _) => format!("Spoken reference → {base_label} ({abbrev})"),
                                (None, Some(missing)) => {
                                    format!("Spoken reference → {base_label} ({missing} not installed)")
                                }
                                (None, None) => format!("Spoken reference → {base_label}"),
                            });
                        } else {
                            let display_label = match translation.as_deref() {
                                Some(code) => format!("{base_label} ({})", code.to_uppercase()),
                                None => base_label,
                            };
                            self.rolling_words.clear();
                            self.voice_banner = VoiceBanner::PendingJump(PendingJump {
                                vref: target,
                                label: display_label,
                                reason: "Spoken reference",
                                heard: trimmed.to_string(),
                                translation,
                            });
                        }
                    } else if let Some(abbrev) = switched_abbrev {
                        self.rolling_words.clear();
                        self.live_status = Some(format!("Switched translation → {abbrev}"));
                    } else if let Some(missing) = missing_trans {
                        self.rolling_words.clear();
                        self.live_status = Some(format!("Translation '{missing}' not installed yet"));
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
            self.sync_tracker(&stage);
            match self.tracker.feed(trimmed, now) {
                TrackerEvent::AdvanceNext => {
                    if self.step_next_with_source(
                        library,
                        &settings.translation,
                        now,
                        AdvanceSource::AutoReading,
                    ) {
                        self.rolling_words.clear();
                        self.clear_voice_banner();
                        self.live_status = Some(format!("Auto-advanced → {}", format_vref(self.verse)));
                    }
                    return;
                }
                TrackerEvent::StepPrev => {
                    if self.step_prev(library, &settings.translation, now) {
                        self.rolling_words.clear();
                        self.clear_voice_banner();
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

            if !locals.is_empty() {
                if let Some(wake) = wake_cb {
                    // GUI path: offload BOTH full-Bible lexical scans (~93k verses across local
                    // translations) and ONNX semantic embedding off the UI thread so live speech
                    // never stalls rendering.
                    let (tx, rx) = mpsc::channel();
                    let bg_locals = locals;
                    let bg_window = window.clone();
                    let bg_origin = self.verse;
                    let wake_lex = wake.clone();
                    let _ = std::thread::Builder::new().name("voice-match".into()).spawn(move || {
                        let res = run_lexical_match(&bg_locals, &bg_window, bg_origin);
                        let _ = tx.send(res);
                        wake_lex();
                    });

                    let wait_semantic = match semantic.as_mut() {
                        Some(sem) if sem.is_ready() => {
                            let wake_sem = wake.clone();
                            sem.search_voice_async(&window, 8, move || wake_sem()).is_none()
                        }
                        _ => false,
                    };

                    self.pending_voice_paraphrase = Some(PendingVoiceParaphrase {
                        window,
                        heard: trimmed.to_string(),
                        lex_rx: Some(rx),
                        lex_ready: None,
                        wait_semantic,
                        origin_verse: self.verse,
                        nav_gen: self.nav_generation,
                        translation_id: settings.translation.clone(),
                        queued_at: now,
                    });
                } else {
                    // Synchronous path (unit tests / headless without an egui context).
                    let lex = run_lexical_match(&locals, &window, self.verse);
                    let matched_exact = self.apply_quote_match(lex.best_quote, trimmed, settings, now);
                    let refs: Vec<&Translation> = locals.iter().map(|t| t.as_ref()).collect();
                    let sem_hits = match semantic.as_mut() {
                        Some(sem) if sem.is_ready() => sem.search(&window, 8),
                        _ => Vec::new(),
                    };
                    self.pending_voice_paraphrase = None;
                    self.apply_paraphrase_fusion(
                        &refs,
                        settings,
                        &window,
                        &lex.lex_sugs,
                        &sem_hits,
                        matched_exact,
                        now,
                    );
                }
            }
        }
    }

    fn apply_quote_match(
        &mut self,
        best_quote: Option<(VerseRef, f32)>,
        heard: &str,
        settings: &Settings,
        now: f64,
    ) -> bool {
        let Some((verse, confidence)) = best_quote else {
            return false;
        };
        let duplicate =
            self.last_spoken_jump.is_some_and(|(v, ts)| v == verse && (now - ts).abs() < 5.0);
        if verse != self.verse && !duplicate {
            let label = format_vref(verse);
            if settings.stt_auto_jump && confidence >= 0.72 && !self.advance_locked {
                self.set_verse(verse, now);
                self.last_spoken_jump = Some((verse, now));
                self.clear_voice_banner();
                self.rolling_words.clear();
                self.live_status = Some(format!("Matched quote → {label}"));
            } else if !self.advance_locked {
                self.rolling_words.clear();
                self.voice_banner = VoiceBanner::PendingJump(PendingJump {
                    vref: verse,
                    label,
                    reason: "Matched Scripture quote",
                    heard: heard.to_string(),
                    translation: None,
                });
            }
        }
        true
    }

    /// Completes any pending off-UI-thread lexical + semantic paraphrase lookup once ready.
    /// Drops stale lookups immediately if navigation, translation, or session state has moved on.
    /// Returns `true` if a pending lookup was finalized this frame.
    pub(super) fn poll_pending_voice_paraphrase(
        &mut self,
        library: &Library,
        settings: &Settings,
        semantic: &mut SemanticController,
        now: f64,
    ) -> bool {
        let Some(pend) = self.pending_voice_paraphrase.as_mut() else {
            return false;
        };
        if pend.nav_gen != self.nav_generation
            || pend.origin_verse != self.verse
            || pend.translation_id != settings.translation
        {
            self.pending_voice_paraphrase = None;
            return false;
        }
        if pend.lex_ready.is_none()
            && let Some(rx) = pend.lex_rx.as_ref()
        {
            match rx.try_recv() {
                Ok(res) => {
                    pend.lex_ready = Some(res);
                    pend.lex_rx = None;
                }
                Err(mpsc::TryRecvError::Empty) => return false,
                Err(mpsc::TryRecvError::Disconnected) => {
                    pend.lex_ready = Some(LexicalMatchResult { best_quote: None, lex_sugs: Vec::new() });
                    pend.lex_rx = None;
                }
            }
        }
        let sem_hits = if pend.wait_semantic {
            let ready_hits = semantic.cached_voice_result_for(&pend.window, 8);
            let timed_out = !semantic.is_voice_searching() && (now - pend.queued_at) > 2.0;
            if ready_hits.is_none() && !timed_out {
                return false;
            }
            ready_hits.unwrap_or_default()
        } else {
            semantic.cached_voice_result_for(&pend.window, 8).unwrap_or_default()
        };
        let Some(pend) = self.pending_voice_paraphrase.take() else {
            return false;
        };
        let lex = pend
            .lex_ready
            .unwrap_or(LexicalMatchResult { best_quote: None, lex_sugs: Vec::new() });
        let matched_exact = self.apply_quote_match(lex.best_quote, &pend.heard, settings, now);
        let locals = local_paraphrase_translations(library, &pend.translation_id);
        if locals.is_empty() {
            return true;
        }
        let refs: Vec<&Translation> = locals.iter().map(|t| t.as_ref()).collect();
        self.apply_paraphrase_fusion(
            &refs,
            settings,
            &pend.window,
            &lex.lex_sugs,
            &sem_hits,
            matched_exact,
            now,
        );
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_paraphrase_fusion(
        &mut self,
        refs: &[&Translation],
        settings: &Settings,
        window: &str,
        lex_sugs: &[speech_match::VerseSuggestion],
        sem_hits: &[(VerseRef, f32)],
        matched_exact: bool,
        now: f64,
    ) {
        let fused = build_hybrid_suggestions(refs, lex_sugs, sem_hits, matched_exact, 3);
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
                let has_cue = speech_match::has_scripture_cue(window);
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

                let cooldown_active =
                    self.last_paraphrase_jump.is_some_and(|(_, ts)| (now - ts).abs() < 6.0)
                        || self
                            .last_spoken_jump
                            .is_some_and(|(v, ts)| v == top.vref && (now - ts).abs() < 6.0);

                if tier1_auto && top.vref != self.verse && !cooldown_active {
                    // Tier 1: Clear winner -> project immediately + arm 6.5s Undo/Alternate bar!
                    let prev_v = self.verse;
                    let alternates: Vec<VoiceSuggestion> =
                        fused.iter().skip(1).take(2).cloned().collect();
                    self.set_verse(top.vref, now);
                    self.last_spoken_jump = Some((top.vref, now));
                    self.last_paraphrase_jump = Some((top.vref, now));
                    self.rolling_words.clear();
                    self.voice_banner = VoiceBanner::AutoRecovery(AutoRecovery {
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
                    // Keep an unexpired AutoRecovery (Undo + Alternates) banner ahead of ordinary
                    // QuickPicks so the operator's 6.5s Undo window is never erased prematurely.
                    let has_active_recovery = matches!(
                        &self.voice_banner,
                        VoiceBanner::AutoRecovery(rec) if now < rec.expires_at
                    );
                    if !has_active_recovery {
                        // Tier 2: Ambiguous / medium confidence / ConfirmOnly -> instant Top-3 Quick-Pick Bar!
                        self.voice_banner = VoiceBanner::QuickPicks {
                            picks: fused.into_iter().take(3).collect(),
                            at: now,
                        };
                    }
                }
                // Tier 3 (< 0.56): Stay completely quiet on stage; Operator Search tab retains suggestions.
            }
        }
    }

}

pub(super) fn plain_verse_text(v: &ResolvedVerse) -> String {
    v.translation.find(v.vref).map(|vv| vv.plain_text()).unwrap_or_default()
}

impl Presenter {
    /// Synchronizes `ReadingTracker` with the current and next verse text, resetting tracker state
    /// whenever the active translation changes so live translation switches never retain stale tokens.
    pub(super) fn sync_tracker(&mut self, content: &StageContent) {
        if let StageContent::Ready { current, next, .. } = content {
            if self.tracker_translation_id == current.translation_id
                && self.tracker.current_ref() == Some(current.vref)
            {
                return;
            }
            if !self.tracker_translation_id.is_empty()
                && self.tracker_translation_id != current.translation_id
            {
                self.tracker = ReadingTracker::new();
                self.pending_voice_paraphrase = None;
            }
            self.tracker_translation_id = current.translation_id.clone();
            let cur_text =
                current.translation.find(current.vref).map(|v| v.plain_text()).unwrap_or_default();
            let (next_ref, next_text) = match next {
                Some(n) => (Some(n.vref), n.translation.find(n.vref).map(|v| v.plain_text())),
                None => (None, None),
            };
            self.tracker.sync_verses(current.vref, &cur_text, next_ref, next_text.as_deref());
        }
    }
}

pub(super) fn local_index_translation(library: &Library, active_id: &str) -> Option<Arc<Translation>> {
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

pub(super) fn build_hybrid_suggestions(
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
                .or_else(|| translations.iter().find_map(|t| t.find(vref).map(|v| v.plain_text())))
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

pub(super) fn local_paraphrase_translations(library: &Library, active_id: &str) -> Vec<Arc<Translation>> {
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

/// Normalizes a translation name/code into space-separated lowercase alphanumeric tokens with
/// optional leading article (`"the"`) and trailing `"version"`/`"translation"`/`"bible"`/`"edition"`
/// suffixes removed.
fn normalize_translation_label(raw: &str) -> String {
    let tokens = speech_match::tokenize_spoken(raw);
    let joined = tokens.join(" ");
    let s = joined.strip_prefix("the ").unwrap_or(&joined).trim();
    let mut cur = s;
    loop {
        let next = cur
            .strip_suffix(" version")
            .or_else(|| cur.strip_suffix(" translation"))
            .or_else(|| cur.strip_suffix(" bible"))
            .or_else(|| cur.strip_suffix(" edition"));
        if let Some(stripped) = next {
            cur = stripped.trim();
        } else {
            break;
        }
    }
    cur.to_string()
}

/// Attempts to resolve a spoken transcript's translation target directly against installed
/// `Library` entries (for custom/non-English translations outside `speech_match`'s built-in table).
fn extract_installed_translation_id(library: &Library, transcript: &str) -> Option<String> {
    let (candidate, strong, has_suffix) = speech_match::extract_translation_target(transcript)?;
    if speech_match::is_ambiguous_translation_phrase(&candidate) && !strong && !has_suffix {
        return None;
    }
    if !strong && !has_suffix && candidate.len() < 3 {
        return None;
    }
    find_installed_translation(library, &candidate).map(|e| e.meta.id.clone())
}

/// Alternate edition abbreviation spellings for canonical edition codes (e.g. `niv11` <-> `niv2011`).
fn edition_aliases(code: &str) -> &'static [&'static str] {
    match code {
        "niv11" => &["niv11", "niv2011"],
        "niv84" => &["niv84", "niv1984"],
        "nasb1995" => &["nasb1995", "nasb95"],
        "nasb2020" => &["nasb2020", "nasb20"],
        "esvuk" => &["esvuk"],
        "nrsvue" => &["nrsvue"],
        _ => &[],
    }
}

/// Base translation family for an edition-specific code (e.g. `"nasb1995"` -> `"nasb"`,
/// `"niv84"` -> `"niv"`, `"esvuk"` -> `"esv"`), used only when the exact requested edition is not
/// installed.
fn edition_base_family(code: &str) -> Option<&str> {
    if let Some(base) = code.strip_suffix("uk").or_else(|| code.strip_suffix("ue"))
        && base.len() >= 2
    {
        return Some(base);
    }
    let trimmed = code.trim_end_matches(|c: char| c.is_ascii_digit());
    if trimmed.len() >= 2 && trimmed.len() < code.len() {
        Some(trimmed)
    } else {
        None
    }
}

/// Extracts a normalized 4-digit edition year from an edition suffix (e.g. `"2020"` -> `Some(2020)`,
/// `"1995"` -> `Some(1995)`, `"11"` -> `Some(2011)`, `"84"` -> `Some(1984)`, `"-1995"` -> `Some(1995)`).
fn edition_suffix_year(suffix: &str) -> Option<u16> {
    let trimmed = suffix.trim_start_matches(['-', '_', ' ']);
    let digits: String = trimmed.chars().take_while(|c| c.is_ascii_digit()).collect();
    match digits.len() {
        4 => digits.parse::<u16>().ok(),
        2 => {
            let n: u16 = digits.parse().ok()?;
            Some(if n <= 49 { 2000 + n } else { 1900 + n })
        }
        _ => None,
    }
}

/// Resolves a spoken translation code or name against installed library entries:
/// 1. Exact case-insensitive `meta.id` or `meta.abbrev` match (including edition aliases such as
///    `nasb1995` <-> `nasb95` and `niv11` <-> `niv2011`).
/// 2. Edition-suffixed `meta.abbrev` match (e.g. `"nasb"` -> `NASB2020`/`NASB1995`, `"niv"` ->
///    `NIV11`, `"esv"` -> `ESVUK`, `"amp"` -> `AMPC`, `"nrsv"` -> `NRSVUE`), deterministically
///    preferring the newest edition year regardless of installation order (breaking ties by
///    shortest abbreviation, then lexicographical abbreviation/id).
/// 3. If an edition-specific code was requested (`"niv11"`, `"nasb1995"`, `"esvuk"`) and that exact
///    edition isn't installed, fall back to its base family (`"niv"`, `"nasb"`, `"esv"`).
/// 4. Normalized full `meta.name` match (so custom/non-English installed translations also match),
///    preferring exact name match and otherwise the newest trailing edition year deterministically.
pub(super) fn find_installed_translation<'a>(library: &'a Library, wanted: &str) -> Option<&'a Arc<Entry>> {
    let wanted_trim = wanted.trim();
    if wanted_trim.is_empty() {
        return None;
    }

    // 1. Exact id or abbrev match (case-insensitive), plus canonical edition aliases.
    let wanted_lower = wanted_trim.to_ascii_lowercase();
    let aliases = edition_aliases(&wanted_lower);
    if let Some(entry) = library.entries().iter().find(|e| {
        e.meta.id.eq_ignore_ascii_case(wanted_trim)
            || e.meta.abbrev.eq_ignore_ascii_case(wanted_trim)
            || aliases.iter().any(|a| {
                e.meta.id.eq_ignore_ascii_case(a) || e.meta.abbrev.eq_ignore_ascii_case(a)
            })
    }) {
        return Some(entry);
    }

    // 2. Edition-suffixed abbrev match (e.g. NASB -> NASB2020/NASB1995, NIV -> NIV11, ESV -> ESVUK).
    //    Deterministically prefer the newest edition year, independent of installation order.
    let match_edition_prefix = |prefix: &str| -> Option<&'a Arc<Entry>> {
        if prefix.len() < 2 || !prefix.chars().all(|c| c.is_ascii_alphanumeric()) {
            return None;
        }
        library
            .entries()
            .iter()
            .filter_map(|entry| {
                let abbrev_lc = entry.meta.abbrev.to_ascii_lowercase();
                let suffix = abbrev_lc.strip_prefix(prefix).filter(|s| !s.is_empty())?;
                let valid_edition_suffix = suffix.starts_with(|c: char| {
                    c.is_ascii_digit() || matches!(c, '-' | '_' | ' ')
                }) || matches!(suffix, "uk" | "us" | "ce" | "ue" | "c");
                if !valid_edition_suffix {
                    return None;
                }
                let year = edition_suffix_year(suffix);
                Some((entry, std::cmp::Reverse(year), abbrev_lc.len(), abbrev_lc))
            })
            .min_by(|a, b| {
                (a.1, a.2, a.3.as_str(), a.0.meta.id.to_ascii_lowercase())
                    .cmp(&(b.1, b.2, b.3.as_str(), b.0.meta.id.to_ascii_lowercase()))
            })
            .map(|(entry, ..)| entry)
    };

    if let Some(entry) = match_edition_prefix(&wanted_lower) {
        return Some(entry);
    }

    // 3. Edition-specific fallback to base family when exact edition isn't installed.
    if let Some(base) = edition_base_family(&wanted_lower) {
        if let Some(entry) = library.entries().iter().find(|e| {
            e.meta.id.eq_ignore_ascii_case(base) || e.meta.abbrev.eq_ignore_ascii_case(base)
        }) {
            return Some(entry);
        }
        if let Some(entry) = match_edition_prefix(base) {
            return Some(entry);
        }
    }

    // 4. Normalized full-name match (e.g. "new living" / "louis segond" / "kinyarwanda").
    //    Prefer exact match first, otherwise newest trailing edition year deterministically.
    let wanted_norm = normalize_translation_label(wanted_trim);
    if !wanted_norm.is_empty()
        && let Some((entry, ..)) = library
            .entries()
            .iter()
            .filter_map(|entry| {
                let entry_norm = normalize_translation_label(&entry.meta.name);
                let (is_suffixed, year) = if entry_norm == wanted_norm {
                    (false, None)
                } else {
                    let r = entry_norm.strip_prefix(&wanted_norm)?.trim();
                    if r.is_empty() || !r.chars().all(|c| c.is_ascii_digit()) {
                        return None;
                    }
                    (true, edition_suffix_year(r))
                };
                Some((entry, is_suffixed, std::cmp::Reverse(year), entry_norm))
            })
            .min_by(|a, b| {
                (a.1, a.2, a.3.as_str(), a.0.meta.id.to_ascii_lowercase())
                    .cmp(&(b.1, b.2, b.3.as_str(), b.0.meta.id.to_ascii_lowercase()))
            })
    {
        return Some(entry);
    }

    None
}

/// Runs multi-translation quote matching and lexical paraphrase scoring. Safe to invoke on a
/// background worker thread with `Arc<Translation>` handles.
fn run_lexical_match(
    locals: &[Arc<Translation>],
    window: &str,
    origin_verse: VerseRef,
) -> LexicalMatchResult {
    let mut best_quote: Option<(VerseRef, f32)> = None;
    for t in locals {
        if let Some(SpokenIntent::Quote { verse, confidence, .. }) =
            speech_match::match_spoken_quote(t, window, Some(origin_verse))
            && best_quote.is_none_or(|(_, c)| confidence > c)
        {
            best_quote = Some((verse, confidence));
        }
    }
    let refs: Vec<&Translation> = locals.iter().map(|t| t.as_ref()).collect();
    let lex_sugs = speech_match::suggest_verses(&refs, window, Some(origin_verse), 6);
    LexicalMatchResult { best_quote, lex_sugs }
}
