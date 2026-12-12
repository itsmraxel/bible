//! Live speech tracking, voice command routing, 3-tier paraphrase projection, and STT console card.

use std::sync::Arc;

use bible_core::VerseRef;
use bible_core::books::BookId;
use bible_core::library::{Entry, EntryKind, Library};
use bible_core::model::Translation;
use bible_core::speech_match::{self, ReadingTracker, SpokenIntent, TrackerEvent};
use eframe::egui::{self, Align2, Id, Rect, Stroke, Ui, pos2, vec2};
use serde::{Deserialize, Serialize};

use crate::actions::Action;
use crate::app::Settings;
use crate::semantic::{self, SemanticController};
use crate::stt::SttController;
use crate::stt::engine::SttStatus;
use crate::stt::models::{self, SttModelId};
use crate::theme::{self, Palette, text};
use crate::widgets::{self, Button, Kind};

use super::Presenter;
use super::stage::{ResolvedVerse, StageContent, format_vref, truncate_utf8};

/// In-flight async semantic paraphrase lookup queued from a finalized live transcript.
pub(super) struct PendingVoiceParaphrase {
    pub window: String,
    pub lex_sugs: Vec<speech_match::VerseSuggestion>,
    pub matched_exact: bool,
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
        mut semantic: Option<&mut SemanticController>,
        wake_ctx: Option<&egui::Context>,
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
                    if self.should_skip_voice_command(VoiceCommandKey::NextVerse, is_final, now) {
                        self.rolling_words.clear();
                        return;
                    }
                    if self.step_next(library, &settings.translation, now) {
                        self.rolling_words.clear();
                        self.clear_voice_banner();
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
                            self.set_verse(target, now);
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
                    if self.step_next(library, &settings.translation, now) {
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

            // 3a. Multi-translation verbatim/near-verbatim quote matching.
            let mut best_quote: Option<(VerseRef, f32)> = None;
            for t in &locals {
                if let Some(SpokenIntent::Quote { verse, confidence, .. }) =
                    speech_match::match_spoken_quote(t, &window, Some(self.verse))
                    && best_quote.is_none_or(|(_, c)| confidence > c)
                {
                    best_quote = Some((verse, confidence));
                }
            }
            let mut matched_exact = false;
            if let Some((verse, confidence)) = best_quote {
                matched_exact = true;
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
                            heard: trimmed.to_string(),
                            translation: None,
                        });
                    }
                }
            }

            // 3b. Hybrid (lexical + local ONNX semantic) paraphrase ranking + 3-Tier Automation.
            //     Dispatch ONNX semantic embedding asynchronously when `wake_ctx` is available so
            //     live speech never stalls the presenter UI thread.
            if !locals.is_empty() {
                let refs: Vec<&Translation> = locals.iter().map(|t| t.as_ref()).collect();
                let lex_sugs = speech_match::suggest_verses(&refs, &window, Some(self.verse), 6);
                let sem_hits_opt = match (semantic.as_mut(), wake_ctx) {
                    (Some(sem), Some(ctx)) if sem.is_ready() => {
                        let wake = ctx.clone();
                        sem.search_voice_async(&window, 8, move || wake.request_repaint())
                    }
                    (Some(sem), None) if sem.is_ready() => Some(sem.search(&window, 8)),
                    _ => Some(Vec::new()),
                };

                if let Some(sem_hits) = sem_hits_opt {
                    self.pending_voice_paraphrase = None;
                    self.apply_paraphrase_fusion(
                        &refs,
                        settings,
                        &window,
                        &lex_sugs,
                        &sem_hits,
                        matched_exact,
                        now,
                    );
                } else {
                    self.pending_voice_paraphrase = Some(PendingVoiceParaphrase {
                        window,
                        lex_sugs,
                        matched_exact,
                        origin_verse: self.verse,
                        nav_gen: self.nav_generation,
                        translation_id: settings.translation.clone(),
                        queued_at: now,
                    });
                }
            }
        }
    }

    /// Completes any pending off-UI-thread semantic paraphrase lookup once `semantic` delivers hits.
    /// Drops stale lookups immediately if navigation, translation, or session state has moved on.
    /// Returns `true` if a pending lookup was finalized this frame.
    pub(super) fn poll_pending_voice_paraphrase(
        &mut self,
        library: &Library,
        settings: &Settings,
        semantic: &mut SemanticController,
        now: f64,
    ) -> bool {
        let Some(pend) = self.pending_voice_paraphrase.as_ref() else {
            return false;
        };
        if pend.nav_gen != self.nav_generation
            || pend.origin_verse != self.verse
            || pend.translation_id != settings.translation
        {
            self.pending_voice_paraphrase = None;
            return false;
        }
        let ready_hits = semantic.cached_voice_result_for(&pend.window, 8);
        let timed_out = !semantic.is_voice_searching() && (now - pend.queued_at) > 2.0;
        if ready_hits.is_none() && !timed_out {
            return false;
        }
        let Some(pend) = self.pending_voice_paraphrase.take() else {
            return false;
        };
        let sem_hits = ready_hits.unwrap_or_default();
        let locals = local_paraphrase_translations(library, &pend.translation_id);
        if locals.is_empty() {
            return true;
        }
        let refs: Vec<&Translation> = locals.iter().map(|t| t.as_ref()).collect();
        self.apply_paraphrase_fusion(
            &refs,
            settings,
            &pend.window,
            &pend.lex_sugs,
            &sem_hits,
            pend.matched_exact,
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

    #[allow(clippy::too_many_arguments)]
    pub(super) fn show_stt_console_card(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        rect: Rect,
        library: &Library,
        settings: &mut Settings,
        stt: &mut SttController,
        now: f64,
        actions: &mut Vec<Action>,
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
        let detail_elided =
            crate::pages::elide(ui.painter(), &status_detail, &text::SMALL.font(), max_detail_w);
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
            let (dis_r, dis_resp) = Button::new(Kind::Ghost, "×").small().show_right(
                ui,
                p,
                bar.right() - 6.0,
                bar.center().y,
                Id::unique("op-stt-err-dismiss"),
            );
            let (sys_r, sys_resp) = Button::new(Kind::Primary, "Open System Settings").small().show_right(
                ui,
                p,
                dis_r.left() - 6.0,
                bar.center().y,
                Id::unique("op-stt-err-settings"),
            );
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

        // Mutually exclusive VoiceBanner: PendingJump | AutoRecovery | QuickPicks.
        // Borrow `&self.voice_banner` (zero per-frame Vec clones) and apply any clicked action after.
        enum BannerAction {
            None,
            AcceptJump(VerseRef, Option<String>),
            Dismiss,
            UndoRecovery,
            PickRecoveryAlt(usize),
            PickQuick(usize),
        }
        let mut banner_action = BannerAction::None;
        let mut handled_banner = false;
        match &self.voice_banner {
            VoiceBanner::PendingJump(pending) => {
                handled_banner = true;
                let banner = Rect::from_min_size(pos2(left, row2_y), vec2((right - left).max(120.0), 36.0));
                ui.painter().rect_filled(banner, 8.0, p.accent_soft);
                ui.painter().rect_stroke(banner, 8.0, Stroke::new(1.0, p.accent), egui::StrokeKind::Inside);
                let (dr, dresp) = Button::new(Kind::Ghost, "Dismiss").small().show_right(
                    ui,
                    p,
                    banner.right() - 8.0,
                    banner.center().y,
                    Id::unique("op-pending-dismiss"),
                );
                let (jr, jresp) = Button::new(Kind::Primary, &format!("Jump to {}", pending.label))
                    .small()
                    .show_right(ui, p, dr.left() - 6.0, banner.center().y, Id::unique("op-pending-jump"));
                let label = crate::pages::elide(
                    ui.painter(),
                    &format!("{}: {}", pending.reason, pending.label),
                    &theme::ui_semibold(12.5),
                    (jr.left() - banner.left() - 18.0).max(50.0),
                );
                ui.painter().text(
                    pos2(banner.left() + 10.0, banner.center().y),
                    Align2::LEFT_CENTER,
                    label,
                    theme::ui_semibold(12.5),
                    p.ink,
                );
                if jresp.clicked() {
                    banner_action = BannerAction::AcceptJump(pending.vref, pending.translation.clone());
                } else if dresp.clicked() {
                    banner_action = BannerAction::Dismiss;
                }
            }
            VoiceBanner::AutoRecovery(rec) => {
                handled_banner = true;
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
                    banner_action = BannerAction::Dismiss;
                } else if uresp.clicked() {
                    banner_action = BannerAction::UndoRecovery;
                } else if let Some(ai) = chosen_alt {
                    banner_action = BannerAction::PickRecoveryAlt(ai);
                }
                let secs_left = (rec.expires_at - now).max(0.0).ceil() as u32;
                let sub = format!(
                    "Press Z to restore {} · or 2–3 for alternates ({secs_left}s)",
                    format_vref(rec.previous_verse)
                );
                let sub_elided =
                    crate::pages::elide(ui.painter(), &sub, &text::SMALL.font(), (right - left).max(80.0));
                ui.painter().text(
                    pos2(left, bar.bottom() + 6.0),
                    Align2::LEFT_TOP,
                    sub_elided,
                    text::SMALL.font(),
                    p.ink_3,
                );
            }
            VoiceBanner::QuickPicks { picks, .. } if !picks.is_empty() => {
                handled_banner = true;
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
                    banner_action = BannerAction::Dismiss;
                } else if let Some(idx) = chosen {
                    banner_action = BannerAction::PickQuick(idx);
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
            }
            VoiceBanner::QuickPicks { .. } | VoiceBanner::None => {}
        }
        if handled_banner {
            match banner_action {
                BannerAction::None => {}
                BannerAction::AcceptJump(vref, trans) => {
                    self.accept_pending_jump(vref, trans, library, settings, now, actions);
                }
                BannerAction::Dismiss => self.clear_voice_banner(),
                BannerAction::UndoRecovery => {
                    let _ = self.undo_auto_paraphrase(now);
                }
                BannerAction::PickRecoveryAlt(ai) => {
                    let _ = self.select_recovery_alternate(ai, now);
                }
                BannerAction::PickQuick(idx) => {
                    let _ = self.select_quick_pick(idx, now);
                }
            }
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
            widgets::badge(
                ui.painter(),
                p,
                right - w,
                row2_y + 8.0,
                widgets::BadgeKind::Success,
                "Semantic AI",
            );
        } else if stt.semantic.is_busy() {
            let w = widgets::badge_width(ui.painter(), widgets::BadgeKind::Accent, "Semantic…");
            widgets::badge(ui.painter(), p, right - w, row2_y + 8.0, widgets::BadgeKind::Accent, "Semantic…");
        } else if !semantic::is_model_installed(library.data_dir()) {
            let (_, sem_resp) = Button::new(Kind::Ghost, "+ Semantic (~23 MB)").small().show_right(
                ui,
                p,
                right,
                row2_y + 8.0,
                Id::unique("op-stt-sem-install"),
            );
            if sem_resp.clicked() {
                let wake_sem = ctx.clone();
                stt.semantic
                    .start_install(library.data_dir().to_path_buf(), move || wake_sem.request_repaint());
            }
        }

        let transcript_line = if !self.last_transcript.is_empty() {
            format!("Heard: \"{}\"", self.last_transcript)
        } else if let Some(s) = &self.live_status {
            s.clone()
        } else {
            "Shortcuts: L Listen · R Record · / Jump · Z Back · M Main · Space/→ Next · B Blank · P Wheel"
                .into()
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

pub(super) fn plain_verse_text(v: &ResolvedVerse) -> String {
    v.translation.find(v.vref).map(|vv| vv.plain_text()).unwrap_or_default()
}

impl Presenter {
    /// Synchronizes `ReadingTracker` with the current and next verse text, resetting tracker state
    /// whenever the active translation changes so live translation switches never retain stale tokens.
    pub(super) fn sync_tracker(&mut self, content: &StageContent) {
        if let StageContent::Ready { current, next, .. } = content {
            if self.tracker_translation_id != current.translation_id {
                self.tracker = ReadingTracker::new();
                self.tracker_translation_id = current.translation_id.clone();
                self.pending_voice_paraphrase = None;
            }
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
