//! Accent-resilient spoken Bible reference parser, spoken quote matcher, and 2-verse live reading
//! tracker for local speech-to-text projection.
//!
//! Designed specifically to stay accurate across Nigerian, West/East African, Caribbean, British,
//! American, Indian, and other international English accents without external runtime dependencies.

use std::collections::{HashMap, HashSet};

use crate::books::{BOOKS, BookId, VerseRef};
use crate::model::Translation;
use crate::reference::Reference;
use crate::search::{Query, Scope, Term};

/// What a spoken transcript snippet resolved to.
#[derive(Debug, Clone, PartialEq)]
pub enum SpokenIntent {
    /// Explicit Bible reference announced by the speaker (e.g. "John 3:16", "First Corinthians 13",
    /// "Matthew 1 verse 3 in NLT").
    Reference {
        reference: Reference,
        confidence: f32,
        /// Whether this came from a relative phrase ("verse 18") using the active passage.
        contextual: bool,
        /// Optional translation code requested alongside the reference (e.g. `"nlt"`).
        translation: Option<String>,
    },
    /// A quoted Scripture verse detected by matching spoken text against the Bible index.
    Quote {
        verse: VerseRef,
        confidence: f32,
        matched_words: usize,
    },
    /// Explicit forward navigation phrase ("next verse", "keep reading", standalone "next").
    NextVerse,
    /// Explicit single-verse backward navigation ("previous verse", "step back", "back one verse").
    PrevVerse,
    /// Smart return to the previous passage / cross-book correlation ("back", "go back", "let's go back", "previous passage").
    PreviousPassage,
    /// Return to the pinned Main Sermon Text ("go back to our main text", "back to our text").
    MainText,
    /// Return to the most recent passage in a named book ("go back to John", "back to Romans").
    ReturnToBook(BookId),
    /// Jump to verse 1 of the current chapter ("from the top", "beginning of the chapter").
    ChapterStart,
    /// Lock auto-advance temporarily so the speaker can re-read or dwell ("hold here", "read that again").
    HoldVerse,
    /// Unlock / resume live auto-advance ("resume reading", "unlock advance").
    ResumeReading,
    /// Blank (`true`) or unblank (`false`) the projection stage ("clear screen", "blank screen").
    BlankScreen(bool),
    /// Switch active translation live ("switch to NIV", "read that in KJV").
    SwitchTranslation(String),
}

/// Ranked candidate returned by [`suggest_verses`] for paraphrase / spoken-idea lookup.
#[derive(Debug, Clone, PartialEq)]
pub struct VerseSuggestion {
    pub verse: VerseRef,
    pub score: f32,
    pub matched_terms: usize,
    pub snippet: String,
    pub translation_abbrev: String,
}

/// Output of [`ReadingTracker::feed`] while following a live reader across the active verse and
/// the faded next-verse preview.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TrackerEvent {
    /// Still reading the current verse (`progress` in `0.0..=1.0`).
    Reading { progress: f32, armed: bool },
    /// Speaker finished the active verse or started reading the faded next-verse preview.
    AdvanceNext,
    /// Speaker asked to step back ("previous verse").
    StepPrev,
}

/// Accent-resilient spoken reference parser.
///
/// Handles:
/// - Full spoken references: `"John chapter three verse sixteen"`, `"John three sixteen"`,
///   `"First Corinthians thirteen verse four"`, `"Psalm twenty three"`, `"Psalm one nineteen verse ten"`,
///   `"Jude verse three"`, `"Song of Solomon two verse one"`.
/// - Accented / ASR-misspelled book names: `"salm 23"`, `"first corintians 13"`, `"revelations 21"`,
///   `"philimon 6"`, `"tesalonians 5"`, `"duteronomy 6"`, `"ecclesiastis 3"`, `"habakuk 2"`.
/// - Contextual follow-ups relative to `current`: `"verse eighteen"`, `"go to verse 20"`,
///   `"chapter four verse one"`, `"read from verse 12"`.
/// - Navigation voice cues: `"next verse"`, `"previous verse"`.
pub fn parse_spoken_reference(transcript: &str, current: Option<VerseRef>) -> Option<SpokenIntent> {
    let raw_tokens = tokenize_spoken(transcript);
    if raw_tokens.is_empty() {
        return None;
    }

    // 1. Try matching an explicit Book + Chapter (+ Verse) anywhere in the transcript BEFORE
    //    navigation phrases so utterances like "next scripture John 3:16" jump directly to John 3:16
    //    rather than stepping one verse forward. Prefer the LAST reference mentioned ("not John 3,
    //    go to Romans 8:28").
    let mut best_explicit: Option<(usize, usize, usize, Reference, f32)> = None;
    let n = raw_tokens.len();

    for start in 0..n {
        // Never allow an inner token of an already-matched multi-token book name (e.g. "john"
        // inside "one john 3:16" or "corinthians" inside "two corinthians 5:17") to overwrite it
        // with the unnumbered book.
        if best_explicit.as_ref().is_some_and(|&(_, prev_book_end, _, _, _)| start < prev_book_end) {
            continue;
        }
        if let Some((book, book_end, book_score, ambiguous_alias)) = match_book_at(&raw_tokens, start) {
            let after = &raw_tokens[book_end..];
            if let Some((reference, num_bonus, has_number_cue, consumed)) =
                parse_numbers_for_book(book, after)
            {
                // Ambiguous common-word aliases ("number", "act", "judge", "root", "king", "palm", "sam")
                // require either an explicit Scripture lead-in cue ("turn to", "book of", "read", ...)
                // or an explicit chapter/verse/colon marker so ordinary commentary ("point number one",
                // "act one", "judge two") never causes false jumps.
                if ambiguous_alias && !has_number_cue && !has_pre_book_cue(&raw_tokens, start) {
                    continue;
                }
                let conf = (book_score * 0.72 + num_bonus * 0.28).clamp(0.0, 1.0);
                // Prefer later references when confidence is similar; require >= 0.72.
                if conf >= 0.72 {
                    match &best_explicit {
                        Some((_, _, _, _, prev_conf)) if conf + 0.08 < *prev_conf => {}
                        _ => best_explicit = Some((start, book_end, book_end + consumed, reference, conf)),
                    }
                }
            }
        }
    }

    if let Some((ref_start, _, ref_end, reference, confidence)) = best_explicit {
        let translation = detect_translation_around_span(&raw_tokens, ref_start, ref_end);
        return Some(SpokenIntent::Reference { reference, confidence, contextual: false, translation });
    }

    // Also handle "twenty third psalm" / "23rd psalm" / "ninety first psalm".
    if let Some((ref_start, ref_end, reference)) = parse_ordinal_psalm(&raw_tokens) {
        let translation = detect_translation_around_span(&raw_tokens, ref_start, ref_end);
        return Some(SpokenIntent::Reference { reference, confidence: 0.92, contextual: false, translation });
    }

    // 2. Contextual follow-ups relative to the currently projected verse BEFORE standalone
    //    translation switches so utterances like "verse 3 in NLT" or "chapter 4 verse 1 in ESV"
    //    apply both the verse jump and the translation switch together.
    if let Some(cur) = current
        && let Some((ref_start, ref_end, reference)) = parse_contextual(&raw_tokens, cur)
    {
        let translation = detect_translation_around_span(&raw_tokens, ref_start, ref_end);
        return Some(SpokenIntent::Reference { reference, confidence: 0.88, contextual: true, translation });
    }

    // 3. Check explicit short navigation commands & live translation switches (anchored at word
    //    boundaries near utterance end).
    if let Some(cmd) = detect_nav_command(&raw_tokens) {
        return Some(cmd);
    }

    // 4. Book-only return commands ("go back to John", "back to Romans") when no chapter/verse was stated.
    if let Some(book) = detect_return_to_book(&raw_tokens) {
        return Some(SpokenIntent::ReturnToBook(book));
    }

    None
}

fn detect_nav_command(tokens: &[String]) -> Option<SpokenIntent> {
    let n = tokens.len();
    if n == 0 {
        return None;
    }

    // 1. Live translation switch ("switch to NIV", "give me NLT", "read that in the New Living
    //    Translation please", standalone "NLT"). Uses a wider 12-token tail so multi-word triggers
    //    + full translation names aren't clipped, while keeping standalone matching full-utterance gated.
    let trans_tail = if n > 12 { &tokens[n - 12..] } else { tokens };
    if let Some(abbrev) = detect_translation_switch(trans_tail, n <= 6) {
        return Some(SpokenIntent::SwitchTranslation(abbrev));
    }

    // Consider tail up to 7 tokens so old words in a rolling buffer don't keep re-firing.
    let tail = if n > 7 { &tokens[n - 7..] } else { tokens };

    // 2. Main sermon text return ("go back to our main text", "back to our text", "back to the main text").
    for phrase in [
        "back to our main text",
        "back to the main text",
        "back to main text",
        "return to our main text",
        "return to the main text",
        "back to our text",
        "return to our text",
        "our main text",
    ] {
        if ends_with_words(tail, phrase) {
            return Some(SpokenIntent::MainText);
        }
    }

    // 3. History / previous passage & cross-book correlation ("previous passage", "let's go back", "where we were").
    //    Uses word-boundary end matching so "let's go back to verse 3" or "let's go back to Luke"
    //    fall through cleanly to contextual verse / ReturnToBook matching instead of firing early!
    for phrase in [
        "previous passage",
        "last passage",
        "where we were",
        "where we came from",
        "back to the previous passage",
        "back to the last one",
        "back to the previous one",
        "back to what we had",
        "back to the first one",
        "take us back",
        "lets go back",
        "let us go back",
        "can we go back",
        "please go back",
        "go back please",
    ] {
        if ends_with_words(tail, phrase) {
            return Some(SpokenIntent::PreviousPassage);
        }
    }

    // 4. Jump to beginning of current chapter ("from the top", "beginning of the chapter").
    for phrase in [
        "from the top",
        "start from the top",
        "beginning of the chapter",
        "start of the chapter",
        "from the beginning of the chapter",
    ] {
        if ends_with_words(tail, phrase) {
            return Some(SpokenIntent::ChapterStart);
        }
    }

    // 5. Hold / repeat verse vs resume auto-advance.
    for phrase in [
        "hold here",
        "hold there",
        "stay here",
        "stay on this verse",
        "stay on that verse",
        "read that again",
        "repeat that verse",
        "hold on this verse",
    ] {
        if ends_with_words(tail, phrase) {
            return Some(SpokenIntent::HoldVerse);
        }
    }
    for phrase in ["resume reading", "unlock advance", "auto advance on"] {
        if ends_with_words(tail, phrase) {
            return Some(SpokenIntent::ResumeReading);
        }
    }

    // 6. Blank / clear / restore projection stage (check unblank BEFORE blank and match word boundaries).
    for phrase in [
        "unblank screen",
        "unblank the screen",
        "show screen",
        "show the screen",
        "bring it back up",
        "put it back up",
    ] {
        if ends_with_words(tail, phrase) {
            return Some(SpokenIntent::BlankScreen(false));
        }
    }
    for phrase in [
        "blank screen",
        "blank the screen",
        "clear screen",
        "clear the screen",
        "blackout screen",
        "take it off the screen",
        "take it off",
    ] {
        if ends_with_words(tail, phrase) {
            return Some(SpokenIntent::BlankScreen(true));
        }
    }

    // 7. Explicit multi-word Next / Prev verse cues (word-boundary anchored near utterance end).
    let mut clean_end = n;
    while clean_end > 0 && matches!(tokens[clean_end - 1].as_str(), "please" | "now") {
        clean_end -= 1;
    }
    let clean_tokens = &tokens[..clean_end];
    let tail4_clean = if clean_tokens.len() > 5 {
        &clean_tokens[clean_tokens.len() - 5..]
    } else {
        clean_tokens
    };
    for phrase in ["keep reading", "continue reading", "read on", "go on reading", "move on to the next"] {
        if ends_with_words(tail4_clean, phrase) {
            return Some(SpokenIntent::NextVerse);
        }
    }
    for phrase in [
        "step back",
        "go back one",
        "go back one verse",
        "go back a verse",
        "back one verse",
        "back a verse",
        "one verse back",
        "back one",
        "verse before",
        "the verse before",
    ] {
        if ends_with_words(tail4_clean, phrase) {
            return Some(SpokenIntent::PrevVerse);
        }
    }
    if tail4_clean.len() >= 2 {
        let a = tail4_clean[tail4_clean.len() - 2].as_str();
        let b = tail4_clean[tail4_clean.len() - 1].as_str();
        if a == "next" && matches!(b, "verse" | "scripture" | "slide") {
            return Some(SpokenIntent::NextVerse);
        }
        if matches!(a, "previous" | "last" | "prior") && matches!(b, "verse" | "scripture" | "slide") {
            return Some(SpokenIntent::PrevVerse);
        }
    }

    // 8. Pause-gated standalone short cues ONLY (1-3 total tokens) so mid-sentence preaching
    //    ("he came back home", "the next morning") NEVER misfires!
    //    Standalone "back" / "go back" triggers smart passage return (PreviousPassage), which
    //    returns to the prior book/passage or falls back to PrevVerse when no history exists.
    if n <= 3 {
        let full = tokens.join(" ");
        if matches!(full.as_str(), "back" | "go back" | "go back please" | "back please") {
            return Some(SpokenIntent::PreviousPassage);
        }
        if matches!(full.as_str(), "previous" | "previous please") {
            return Some(SpokenIntent::PrevVerse);
        }
        if matches!(full.as_str(), "next" | "next please" | "continue" | "go on") {
            return Some(SpokenIntent::NextVerse);
        }
    }

    None
}

fn ends_with_words(tokens: &[String], phrase: &str) -> bool {
    let words: Vec<&str> = phrase.split_whitespace().collect();
    if tokens.len() < words.len() {
        return false;
    }
    tokens[tokens.len() - words.len()..]
        .iter()
        .zip(words.iter())
        .all(|(t, w)| t == w)
}

/// Returns `true` when the speaker explicitly signals that they are citing or paraphrasing
/// Scripture (e.g. "the Bible says…", "it is written…", "Jesus said…", "remember where it says…").
/// Used by the 3-tier automated paraphrase engine to safely lower the auto-projection threshold
/// for intentional Scripture references while keeping normal sermon commentary quiet.
pub fn has_scripture_cue(transcript: &str) -> bool {
    let tokens = tokenize_spoken(transcript);
    if tokens.len() < 2 {
        return false;
    }
    const CUES: &[&[&str]] = &[
        &["bible", "says"],
        &["bible", "said"],
        &["bible", "tells"],
        &["scripture", "says"],
        &["scriptures", "say"],
        &["scripture", "tells"],
        &["word", "of", "god", "says"],
        &["the", "word", "says"],
        &["it", "is", "written"],
        &["jesus", "said"],
        &["jesus", "says"],
        &["the", "lord", "says"],
        &["the", "lord", "said"],
        &["god", "says"],
        &["god", "said"],
        &["paul", "says"],
        &["paul", "said"],
        &["paul", "wrote"],
        &["paul", "writes"],
        &["david", "says"],
        &["david", "said"],
        &["psalmist", "says"],
        &["solomon", "says"],
        &["peter", "says"],
        &["john", "says"],
        &["remember", "where", "it", "says"],
        &["verse", "that", "says"],
        &["verse", "says"],
        &["in", "the", "bible", "where"],
    ];
    for cue in CUES {
        if tokens.len() >= cue.len()
            && tokens
                .windows(cue.len())
                .any(|w| w.iter().zip(cue.iter()).all(|(a, b)| a == b))
        {
            return true;
        }
    }
    false
}

/// Strips polite trailing fillers ("please", "now", "thanks", "thank you", "for me", "for us")
/// from a token slice so natural spoken commands like `"give me NLT please"` or
/// `"read that in the New Living Translation for me"` match cleanly.
fn strip_trailing_polite(mut tokens: &[String]) -> &[String] {
    loop {
        if tokens.len() >= 2 {
            let a = tokens[tokens.len() - 2].as_str();
            let b = tokens[tokens.len() - 1].as_str();
            if (a == "thank" && b == "you") || (a == "for" && matches!(b, "me" | "us")) {
                tokens = &tokens[..tokens.len() - 2];
                continue;
            }
        }
        if let Some(last) = tokens.last().map(String::as_str)
            && matches!(last, "please" | "now" | "thanks")
        {
            tokens = &tokens[..tokens.len() - 1];
            continue;
        }
        break;
    }
    tokens
}

/// Strips a single leading article (`"the"`, `"a"`, `"an"`) from a candidate translation phrase.
fn strip_leading_article(s: &str) -> &str {
    s.strip_prefix("the ")
        .or_else(|| s.strip_prefix("an "))
        .or_else(|| s.strip_prefix("a "))
        .unwrap_or(s)
        .trim()
}

/// Returns `(cleaned_phrase, has_explicit_bible_suffix)` after stripping trailing `"version"`,
/// `"translation"`, `"bible"`, or `"edition"`.
fn strip_translation_suffix(s: &str) -> (&str, bool) {
    let mut cur = s.trim();
    let mut had_suffix = false;
    loop {
        let next = cur
            .strip_suffix(" version")
            .or_else(|| cur.strip_suffix(" translation"))
            .or_else(|| cur.strip_suffix(" bible"))
            .or_else(|| cur.strip_suffix(" edition"));
        if let Some(stripped) = next {
            cur = stripped.trim();
            had_suffix = true;
        } else {
            break;
        }
    }
    (cur, had_suffix)
}

/// Trigger phrases that introduce a translation switch: `(prefix, is_strong_trigger)`.
///
/// Strong triggers (`true`) unambiguously mean a Bible translation switch even for common-word
/// translation names (`"switch to the message"`, `"read that in the net"`). Natural/medium
/// triggers (`false`) work immediately for unambiguous codes/names (`"give me NLT"`, `"show me
/// NIV"`, `"in ESV"`, `"open KJV"`) while requiring an explicit suffix (`"version"`/`"translation"`/
/// `"bible"`) for ambiguous English words (`"message"`, `"web"`, `"net"`, `"good news"`, `"passion"`).
const TRANSLATION_TRIGGERS: &[(&str, bool)] = &[
    // Strong explicit translation-switch triggers
    ("switch it to ", true),
    ("switch that to ", true),
    ("switch over to ", true),
    ("switch to ", true),
    ("change it to ", true),
    ("change that to ", true),
    ("change to ", true),
    ("read that in ", true),
    ("read this in ", true),
    ("read it in ", true),
    ("read in ", true),
    ("read that from ", true),
    ("read this from ", true),
    ("read it from ", true),
    ("read from ", true),
    ("put that in ", true),
    ("put this in ", true),
    ("put it in ", true),
    ("show that in ", true),
    ("show this in ", true),
    ("show it in ", true),
    ("show in ", true),
    ("display it in ", true),
    ("display in ", true),
    ("translate it to ", true),
    ("translate to ", true),
    ("let us read in ", true),
    ("lets read in ", true),
    // Natural spoken request triggers
    ("give me ", false),
    ("give us ", false),
    ("show me ", false),
    ("show us ", false),
    ("bring up ", false),
    ("pull up ", false),
    ("open up ", false),
    ("open ", false),
    ("go to ", false),
    ("let us see ", false),
    ("lets see ", false),
    ("let me see ", false),
    ("let us check ", false),
    ("lets check ", false),
    ("check ", false),
    ("try ", false),
    ("use ", false),
    ("from ", false),
    ("in ", false),
];

/// Extracts a raw candidate translation phrase from a spoken transcript (e.g. for matching custom
/// or non-English translations installed in `Library` that aren't in the built-in English alias table).
///
/// Returns `(candidate_phrase, is_strong_trigger, has_explicit_suffix)`.
pub fn extract_translation_target(transcript: &str) -> Option<(String, bool, bool)> {
    let tokens = tokenize_spoken(transcript);
    if tokens.is_empty() {
        return None;
    }
    let tail = if tokens.len() > 12 { &tokens[tokens.len() - 12..] } else { &tokens[..] };
    let clean = strip_trailing_polite(tail);
    if clean.is_empty() {
        return None;
    }
    let joined = clean.join(" ");
    // Prefer the rightmost trigger (longest prefix when tied at the same end position).
    let mut best: Option<(usize, usize, bool)> = None;
    for &(trig, strong) in TRANSLATION_TRIGGERS {
        if let Some(pos) = joined.rfind(trig) {
            if pos > 0 && joined.as_bytes()[pos - 1] != b' ' {
                continue;
            }
            let after_idx = pos + trig.len();
            if after_idx >= joined.len() {
                continue;
            }
            let replace = match best {
                None => true,
                Some((prev_after, prev_len, prev_strong)) => {
                    after_idx > prev_after
                        || (after_idx == prev_after && (trig.len() > prev_len || (strong && !prev_strong)))
                }
            };
            if replace {
                best = Some((after_idx, trig.len(), strong));
            }
        }
    }
    if let Some((after_idx, _, strong)) = best {
        let after = strip_leading_article(&joined[after_idx..]);
        let (candidate, has_suffix) = strip_translation_suffix(after);
        if !candidate.is_empty() {
            return Some((candidate.to_string(), strong, has_suffix));
        }
    }
    // Short standalone utterance ("NLT", "NLT please", "Louis Segond Bible").
    if tokens.len() <= 5 {
        let after = strip_leading_article(&joined);
        let (candidate, has_suffix) = strip_translation_suffix(after);
        if !candidate.is_empty() {
            return Some((candidate.to_string(), false, has_suffix));
        }
    }
    None
}

fn detect_translation_around_span(
    tokens: &[String],
    ref_start: usize,
    ref_end: usize,
) -> Option<String> {
    if ref_end < tokens.len() {
        let after = &tokens[ref_end..];
        let after_tail = if after.len() > 12 { &after[after.len() - 12..] } else { after };
        if let Some(code) = detect_translation_switch(after_tail, after.len() <= 5) {
            return Some(code);
        }
    }
    if ref_start > 0 {
        let before = &tokens[..ref_start];
        let before_tail = if before.len() > 12 { &before[before.len() - 12..] } else { before };
        if let Some(code) = detect_translation_switch(before_tail, before.len() <= 5) {
            return Some(code);
        }
    }
    None
}

fn detect_translation_switch(tail: &[String], allow_standalone: bool) -> Option<String> {
    let clean_tokens = strip_trailing_polite(tail);
    if clean_tokens.is_empty() {
        return None;
    }
    let joined = clean_tokens.join(" ");
    for &(trig, strong_trigger) in TRANSLATION_TRIGGERS {
        if let Some(pos) = joined.rfind(trig) {
            // Require word boundary before trigger so e.g. "refuse the message" never triggers "use ".
            if pos > 0 && joined.as_bytes()[pos - 1] != b' ' {
                continue;
            }
            let after = strip_leading_article(&joined[pos + trig.len()..]);
            let (stripped, has_explicit_suffix) = strip_translation_suffix(after);
            if let Some((code, ambiguous)) = match_translation_name(stripped) {
                if ambiguous && !strong_trigger && !has_explicit_suffix {
                    continue;
                }
                return Some(code.to_string());
            }
        }
    }
    // Standalone short translation callout ("NLT", "NLT please", "New Living Translation",
    // "the Message version"). Ambiguous English words still require an explicit suffix.
    if allow_standalone && clean_tokens.len() <= 5 {
        let after = strip_leading_article(&joined);
        let (stripped, has_explicit_suffix) = strip_translation_suffix(after);
        if let Some((code, ambiguous)) = match_translation_name(stripped)
            && (!ambiguous || has_explicit_suffix)
        {
            return Some(code.to_string());
        }
    }
    None
}

/// Returns `true` if `phrase` is a common English word/phrase that also names a Bible translation
/// (`"web"`, `"net"`, `"message"`, `"good news"`, `"passion"`, `"gods word"`, `"tree of life"`) and
/// therefore requires a strong switch trigger or explicit `"version"`/`"translation"`/`"bible"` suffix.
pub fn is_ambiguous_translation_phrase(phrase: &str) -> bool {
    matches!(match_translation_name(phrase), Some((_, true)))
}

/// Returns `(translation_code, is_ambiguous_common_word)` for a normalized translation phrase
/// (already stripped of trailing `"version"`/`"translation"`/`"bible"`/`"edition"`).
///
/// Edition-specific spoken aliases preserve their canonical edition code (`niv11`, `niv84`,
/// `nasb1995`, `nasb2020`, `esvuk`, `nrsvue`) so multiple installed editions disambiguate cleanly.
fn match_translation_name(clean: &str) -> Option<(&'static str, bool)> {
    match clean {
        "niv" | "n i v" | "new international" => Some(("niv", false)),
        "niv11" | "niv 11" | "niv 2011" => Some(("niv11", false)),
        "niv84" | "niv 84" | "niv 1984" => Some(("niv84", false)),
        "nirv" | "n i r v" | "new international readers" => Some(("nirv", false)),
        "kjv" | "k j v" | "king james" => Some(("kjv", false)),
        "nkjv" | "n k j v" | "new king james" => Some(("nkjv", false)),
        "nlt" | "n l t" | "new living" => Some(("nlt", false)),
        "esv" | "e s v" | "english standard" => Some(("esv", false)),
        "esvuk" | "esv uk" => Some(("esvuk", false)),
        "csb" | "c s b" | "christian standard" => Some(("csb", false)),
        "hcsb" | "h c s b" | "holman christian standard" => Some(("hcsb", false)),
        "holman" => Some(("hcsb", true)),
        "nasb" | "n a s b" | "new american standard" => Some(("nasb", false)),
        "nasb95" | "nasb 95" | "nasb 1995" => Some(("nasb1995", false)),
        "nasb20" | "nasb 20" | "nasb 2020" => Some(("nasb2020", false)),
        "amp" | "a m p" | "amplified" => Some(("amp", false)),
        "ampc" | "amplified classic" => Some(("ampc", false)),
        "world english" | "w e b" => Some(("web", false)),
        "web" => Some(("web", true)),
        "bsb" | "b s b" | "berean standard" => Some(("bsb", false)),
        "berean" => Some(("bsb", true)),
        "asv" | "a s v" | "american standard" => Some(("asv", false)),
        "msg" | "m s g" => Some(("msg", false)),
        "message" => Some(("msg", true)),
        "new english" | "n e t" => Some(("net", false)),
        "net" => Some(("net", true)),
        "rsv" | "r s v" | "revised standard" => Some(("rsv", false)),
        "nrsv" | "n r s v" | "new revised standard" => Some(("nrsv", false)),
        "nrsvue" => Some(("nrsvue", false)),
        "cev" | "c e v" | "contemporary english" => Some(("cev", false)),
        "gnt" | "g n t" => Some(("gnt", false)),
        "good news" => Some(("gnt", true)),
        "lsb" | "l s b" | "legacy standard" => Some(("lsb", false)),
        "tpt" | "t p t" => Some(("tpt", false)),
        "passion" => Some(("tpt", true)),
        "erv" | "e r v" => Some(("erv", false)),
        "easy to read" => Some(("erv", true)),
        "ylt" | "y l t" | "youngs literal" | "young literal" => Some(("ylt", false)),
        "darby" => Some(("darby", true)),
        "dra" | "d r a" | "douay rheims" => Some(("dra", false)),
        "gw" | "g w" => Some(("gw", false)),
        "gods word" => Some(("gw", true)),
        "gnv" => Some(("gnv", false)),
        "geneva" => Some(("gnv", true)),
        "mev" | "m e v" => Some(("mev", false)),
        "modern english" => Some(("mev", true)),
        "tlv" | "t l v" => Some(("tlv", false)),
        "tree of life" => Some(("tlv", true)),
        "isv" | "i s v" => Some(("isv", false)),
        "international standard" => Some(("isv", true)),
        "ncv" | "n c v" => Some(("ncv", false)),
        "new century" => Some(("ncv", true)),
        "icb" | "i c b" => Some(("icb", false)),
        "international childrens" => Some(("icb", true)),
        "cjb" | "c j b" => Some(("cjb", false)),
        "complete jewish" => Some(("cjb", true)),
        _ => None,
    }
}

fn detect_return_to_book(tokens: &[String]) -> Option<BookId> {
    for i in 0..tokens.len() {
        let is_trigger = (tokens[i] == "back" || tokens[i] == "return")
            && tokens.get(i + 1).is_some_and(|t| t == "to");
        if !is_trigger {
            continue;
        }
        let mut start = i + 2;
        while tokens.get(start).is_some_and(|t| matches!(t.as_str(), "the" | "book" | "of")) {
            start += 1;
        }
        if start < tokens.len()
            && let Some((book, book_end, score, ambiguous)) = match_book_at(tokens, start)
            && !ambiguous
            && score >= 0.85
            && book_end == tokens.len()
        {
            return Some(book);
        }
    }
    None
}

/// Parses `"the twenty third psalm"` or `"23rd psalm"` (and optional `"verse 4"`).
/// Returns `(start_token_idx, end_token_idx, Reference)`.
fn parse_ordinal_psalm(tokens: &[String]) -> Option<(usize, usize, Reference)> {
    for i in 1..tokens.len() {
        let t = tokens[i].as_str();
        if !matches!(t, "psalm" | "psalms" | "salm" | "salms" | "sam") {
            continue;
        }
        let start = i.saturating_sub(3);
        let before = &tokens[start..i];
        let nums = extract_numbers(before, true);
        if let Some(&ch) = nums.last()
            && (1..=150).contains(&ch)
        {
            let (verse, trailing_consumed) = parse_trailing_verse(&tokens[i + 1..]);
            let end = i + 1 + trailing_consumed;
            return Some((
                start,
                end,
                Reference { book: BookId::PSALMS, chapter: ch as u8, verse, verse_end: None },
            ));
        }
    }
    None
}

fn parse_trailing_verse(after: &[String]) -> (Option<u8>, usize) {
    for i in 0..after.len().min(4) {
        if is_verse_word(&after[i]) {
            let rest = &after[i + 1..after.len().min(i + 5)];
            if let Some((v, consumed)) = consume_one_number(rest, false)
                && (1..=200).contains(&v)
            {
                return (Some(v as u8), i + 1 + consumed);
            }
        }
    }
    (None, 0)
}

fn parse_contextual(tokens: &[String], current: VerseRef) -> Option<(usize, usize, Reference)> {
    // Check explicit "chapter N [verse M]" first so "chapter 4 verse 1" isn't shadowed by "verse 1".
    for i in (0..tokens.len()).rev() {
        if is_chapter_word(&tokens[i]) {
            let rest = &tokens[i + 1..tokens.len().min(i + 10)];
            if let Some((ch, consumed)) = consume_one_number(rest, current.book == BookId::PSALMS)
                && ch >= 1
                && ch <= current.book.chapters() as u32
            {
                let (verse, trailing_consumed) = parse_trailing_verse(&rest[consumed..]);
                let end = i + 1 + consumed + trailing_consumed;
                return Some((
                    i,
                    end,
                    Reference { book: current.book, chapter: ch as u8, verse, verse_end: None },
                ));
            }
        }
    }
    for i in (0..tokens.len()).rev() {
        if is_verse_word(&tokens[i]) {
            let rest = &tokens[i + 1..tokens.len().min(i + 8)];
            let verse_shorthand = current.book == BookId::PSALMS && current.chapter == 119;
            if let Some((v, consumed)) = consume_one_number(rest, verse_shorthand)
                && (1..=176).contains(&v)
            {
                let mut verse_end = None;
                let mut end = i + 1 + consumed;
                let after = &rest[consumed..];
                if after.first().is_some_and(|w| matches!(w.as_str(), "to" | "through" | "thru" | "and"))
                    && let Some((ve, c2)) = consume_one_number(&after[1..], false)
                    && ve > v
                    && ve <= 176
                {
                    verse_end = Some(ve as u8);
                    end += 1 + c2;
                }
                return Some((
                    i,
                    end,
                    Reference {
                        book: current.book,
                        chapter: current.chapter,
                        verse: Some(v as u8),
                        verse_end,
                    },
                ));
            }
        }
    }
    None
}

fn is_chapter_word(w: &str) -> bool {
    matches!(w, "chapter" | "chapters" | "chap" | "ch" | "chaper" | "shapter")
}

fn is_verse_word(w: &str) -> bool {
    matches!(w, "verse" | "verses" | "vs" | "v" | "vass" | "vas" | "vase" | "ver")
}

/// Tokenizes spoken ASR text into lowercase words and digit groups, splitting `"3:16"` or `"3-16"`
/// into `["3", ":", "16"]` so colon-separated references are recognized with high confidence.
pub fn tokenize_spoken(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let flush = |cur: &mut String, out: &mut Vec<String>| {
        if !cur.is_empty() {
            out.push(std::mem::take(cur));
        }
    };
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if ch.is_ascii_alphanumeric() {
            let lc = ch.to_ascii_lowercase();
            if !cur.is_empty() {
                let prev_digit = cur.chars().last().is_some_and(|c| c.is_ascii_digit());
                let now_digit = lc.is_ascii_digit();
                if prev_digit != now_digit {
                    // Only keep digit + letters joined when the trailing letters are an exact
                    // English ordinal suffix ("st", "nd", "rd", "th") ending the token.
                    let is_ordinal_suffix = prev_digit
                        && !now_digit
                        && i + 1 < chars.len()
                        && matches!(
                            (lc, chars[i + 1].to_ascii_lowercase()),
                            ('s', 't') | ('n', 'd') | ('r', 'd') | ('t', 'h')
                        )
                        && !chars.get(i + 2).is_some_and(|c| c.is_ascii_alphanumeric());
                    if is_ordinal_suffix {
                        cur.push(lc);
                        cur.push(chars[i + 1].to_ascii_lowercase());
                        i += 2;
                        continue;
                    }
                    flush(&mut cur, &mut out);
                }
            }
            cur.push(lc);
        } else if ch == ':' {
            flush(&mut cur, &mut out);
            out.push(":".into());
        } else if ch == '\'' || ch == '\u{2019}' {
            // Keep apostrophes joined inside words ("god's" -> "gods").
        } else {
            flush(&mut cur, &mut out);
        }
        i += 1;
    }
    flush(&mut cur, &mut out);
    out
}

/// Returns `true` when `tokens[..start]` ends with an explicit Scripture lead-in cue
/// (e.g. "book of", "turn to", "open to", "read", "reading", "from").
fn has_pre_book_cue(tokens: &[String], start: usize) -> bool {
    if start == 0 {
        return false;
    }
    let before = &tokens[..start];
    let last = before[before.len() - 1].as_str();
    if matches!(last, "read" | "reading" | "gospel" | "epistle") {
        return true;
    }
    for phrase in [
        "book of",
        "turn to",
        "turn to the",
        "open to",
        "open to the",
        "go to",
        "go to the",
        "read from",
        "reading from",
        "look at",
        "bible to",
        "bibles to",
        "scripture in",
    ] {
        if ends_with_words(before, phrase) {
            return true;
        }
    }
    false
}

/// Aliases that are also frequent ordinary English words in sermons; require an explicit cue
/// (either pre-book lead-in or chapter/verse/colon marker) to avoid false jumps on commentary.
fn is_ambiguous_book_alias(word: &str) -> bool {
    matches!(
        word,
        "number" | "act" | "judge" | "root" | "king" | "palm" | "palms" | "sam" | "sams"
    )
}

/// Matches a canonical Bible book starting at `tokens[start]`, returning
/// `(BookId, next_idx, score, ambiguous_alias)`.
fn match_book_at(tokens: &[String], start: usize) -> Option<(BookId, usize, f32, bool)> {
    // 1. Check multi-word "song of solomon" / "song of songs" / "songs of solomon".
    if start + 2 < tokens.len()
        && matches!(tokens[start].as_str(), "song" | "songs")
        && tokens[start + 1] == "of"
        && (tokens[start + 2].starts_with("solom")
            || tokens[start + 2].starts_with("salam")
            || matches!(tokens[start + 2].as_str(), "song" | "songs"))
    {
        return Some((BookId(21), start + 3, 1.0, false));
    }

    // 2. Check optional leading ordinal ("first", "second", "third", "1st", "2nd", "3rd", "1", "2", "3", "one", "two", "three").
    let (ordinal, name_idx) = if let Some(ord) = parse_book_ordinal(&tokens[start]) {
        if start + 1 < tokens.len() {
            // Skip optional "book of" ("first book of samuel").
            let mut idx = start + 1;
            if idx + 1 < tokens.len() && tokens[idx] == "book" && tokens[idx + 1] == "of" {
                idx += 2;
            }
            if idx < tokens.len() { (Some(ord), idx) } else { return None }
        } else {
            return None;
        }
    } else {
        (None, start)
    };

    let word = tokens[name_idx].as_str();
    // Skip obvious English filler/number words so they never spuriously match short book names.
    if word.len() < 3 || is_non_book_stopword(word) || word.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }

    let word_phon = phonetic_code(word);
    let mut best: Option<(BookId, f32)> = None;

    for (idx, info) in BOOKS.iter().enumerate() {
        let book = BookId(idx as u8);
        let (book_ord, base_name) = split_book_ordinal(info.name);
        if ordinal != book_ord {
            continue;
        }

        // Exact match on canonical base name or curated spoken aliases.
        if word == base_name || spoken_aliases(book).contains(&word) {
            let ambiguous = word != base_name && is_ambiguous_book_alias(word);
            return Some((book, name_idx + 1, 1.0, ambiguous));
        }
        // Check built-in abbreviations only if >= 3 chars (prevents "in"/"am"/"go" false hits).
        if word.len() >= 3
            && info.aliases.iter().any(|a| {
                let clean = a.trim_start_matches(|c: char| c.is_ascii_digit());
                clean.len() >= 3 && clean == word
            })
        {
            best = pick_better(best, (book, 0.96));
            continue;
        }

        // Phonetic exact match for longer book names (base_name >= 5 chars, phonetic >= 3)
        // so 4-letter names like Luke/John/Mark/Ruth don't collide with "lake"/"join"/"june"/"rate".
        let base_phon = phonetic_code(&base_name);
        if base_name.len() >= 5 && base_phon.len() >= 3 && word_phon == base_phon && word.len() >= 4 {
            best = pick_better(best, (book, 0.94));
            continue;
        }

        // Edit-distance fallback for longer book names (len >= 5) to catch ASR typos/accents
        // without matching 4-letter English words like "dark 3" -> Mark 3 or "lake 2" -> Luke 2.
        if word.len() >= 5 && base_name.len() >= 5 {
            let max_dist = match base_name.len() {
                5 => 1,
                6..=8 => 2,
                _ => 3,
            };
            let d = levenshtein(word, &base_name);
            let dp = levenshtein(&word_phon, &base_phon);
            if d <= max_dist {
                let sim = 1.0 - (d as f32 / base_name.len().max(word.len()) as f32);
                if sim >= 0.72 {
                    best = pick_better(best, (book, sim * 0.92));
                }
            } else if dp <= 1 && base_phon.len() >= 4 {
                best = pick_better(best, (book, 0.85));
            }
        }
    }

    best.map(|(b, score)| (b, name_idx + 1, score, is_ambiguous_book_alias(word)))
}

fn pick_better(cur: Option<(BookId, f32)>, cand: (BookId, f32)) -> Option<(BookId, f32)> {
    match cur {
        Some((_, s)) if s >= cand.1 => cur,
        _ => Some(cand),
    }
}

fn split_book_ordinal(name: &str) -> (Option<u8>, String) {
    let lower = name.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("1 ") {
        (Some(1), rest.into())
    } else if let Some(rest) = lower.strip_prefix("2 ") {
        (Some(2), rest.into())
    } else if let Some(rest) = lower.strip_prefix("3 ") {
        (Some(3), rest.into())
    } else {
        (None, lower)
    }
}

fn parse_book_ordinal(tok: &str) -> Option<u8> {
    match tok {
        "1" | "1st" | "first" | "firs" | "one" | "i" => Some(1),
        "2" | "2nd" | "second" | "secon" | "two" | "ii" => Some(2),
        "3" | "3rd" | "third" | "tird" | "thrd" | "three" | "iii" => Some(3),
        _ => None,
    }
}

fn is_non_book_stopword(w: &str) -> bool {
    matches!(
        w,
        "the"
            | "and"
            | "for"
            | "are"
            | "but"
            | "not"
            | "you"
            | "all"
            | "can"
            | "her"
            | "was"
            | "one"
            | "our"
            | "out"
            | "day"
            | "get"
            | "has"
            | "him"
            | "his"
            | "how"
            | "man"
            | "new"
            | "now"
            | "old"
            | "see"
            | "two"
            | "way"
            | "who"
            | "boy"
            | "did"
            | "its"
            | "let"
            | "put"
            | "say"
            | "she"
            | "too"
            | "use"
            | "that"
            | "with"
            | "have"
            | "this"
            | "will"
            | "your"
            | "from"
            | "they"
            | "know"
            | "want"
            | "been"
            | "good"
            | "much"
            | "some"
            | "time"
            | "very"
            | "when"
            | "come"
            | "here"
            | "just"
            | "like"
            | "long"
            | "make"
            | "many"
            | "more"
            | "only"
            | "over"
            | "such"
            | "take"
            | "than"
            | "them"
            | "well"
            | "were"
            | "what"
            | "read"
            | "open"
            | "turn"
            | "book"
            | "bible"
            | "chapter"
            | "verse"
            | "verses"
            | "god"
            | "lord"
            | "jesus"
            | "christ"
            | "amen"
            | "hallelujah"
            | "praise"
            | "church"
            | "people"
            | "world"
            | "word"
            | "today"
            | "about"
            | "after"
            | "again"
            | "being"
            | "could"
            | "every"
            | "first"
            | "found"
            | "great"
            | "house"
            | "might"
            | "never"
            | "other"
            | "place"
            | "right"
            | "shall"
            | "should"
            | "still"
            | "their"
            | "there"
            | "these"
            | "thing"
            | "think"
            | "those"
            | "three"
            | "under"
            | "where"
            | "which"
            | "while"
            | "would"
            | "years"
            | "look"
            | "life"
            | "love"
            | "work"
            | "said"
            | "says"
            | "told"
            | "gave"
            | "going"
            | "into"
            | "back"
            | "down"
            | "even"
            | "then"
    )
}

/// Curated spoken & multi-accent ASR aliases (covering Nigerian, West/East African, British,
/// American, and general ASR phonetic confusions).
fn spoken_aliases(book: BookId) -> &'static [&'static str] {
    match book.0 {
        0 => &["genesis", "jenesis", "genisis"],
        1 => &["exodus", "exodos", "eksodus"],
        2 => &["leviticus", "levitikus", "leviticas"],
        3 => &["numbers", "number"],
        4 => &["deuteronomy", "duteronomy", "deutronomy", "deteronomy"],
        5 => &["joshua", "joshuwa", "josua"],
        6 => &["judges", "judge"],
        7 => &["ruth", "rut", "root"],
        8 | 9 => &["samuel", "samwel", "sam"],
        10 | 11 => &["kings", "king"],
        12 | 13 => &["chronicles", "cronicles", "kronicles", "chronicle"],
        14 => &["ezra", "esra"],
        15 => &["nehemiah", "nehemia", "nehemya"],
        16 => &["esther", "ester"],
        17 => &["job", "jobe"],
        18 => &["psalm", "psalms", "salm", "salms", "sam", "sams", "palm", "palms", "psam"],
        19 => &["proverbs", "proverb", "provarbs"],
        20 => &["ecclesiastes", "ecclesiastis", "eklesiastis", "ecclesiastic"],
        21 => &["canticles"],
        22 => &["isaiah", "isaya", "izaya", "isiah"],
        23 => &["jeremiah", "jeremia", "jeremaya"],
        24 => &["lamentations", "lamentation"],
        25 => &["ezekiel", "ezekel", "esekiel", "ezekial"],
        26 => &["daniel", "danyel"],
        27 => &["hosea", "hosia", "hozea"],
        28 => &["joel", "jowel"],
        29 => &["amos", "amoss"],
        30 => &["obadiah", "obadia", "obadaya"],
        31 => &["jonah", "jona"],
        32 => &["micah", "maika", "mika"],
        33 => &["nahum", "nahom"],
        34 => &["habakkuk", "habakuk", "habacuc", "habakuc"],
        35 => &["zephaniah", "zefaniah", "sephaniah", "zephania"],
        36 => &["haggai", "hagai", "hagay"],
        37 => &["zechariah", "zekariah", "zachariah", "zacharia", "zecharia"],
        38 => &["malachi", "malakai", "malaki"],
        39 => &["matthew", "mathew", "mattew", "matiu", "mathews"],
        40 => &["mark", "marc"],
        41 => &["luke", "luk"],
        42 => &["john", "jon", "jhon"],
        43 => &["acts", "act"],
        44 => &["romans", "roman"],
        45 | 46 => &["corinthians", "corintians", "korintians", "corinthian", "corintian"],
        47 => &["galatians", "galasians", "galatian"],
        48 => &["ephesians", "efesians", "ephesian"],
        49 => &["philippians", "phillipians", "filipians", "philippian"],
        50 => &["colossians", "colosians", "colossian"],
        51 | 52 => &["thessalonians", "tesalonians", "dessalonians", "thessalonian"],
        53 | 54 => &["timothy", "timoti", "timoty", "timote"],
        55 => &["titus", "taitas"],
        56 => &["philemon", "philimon", "filemon", "phileman"],
        57 => &["hebrews", "hebrew", "ebrews"],
        58 => &["james", "jame"],
        59 | 60 => &["peter", "pita", "petar"],
        61..=63 => &["john", "jon", "jhon"],
        64 => &["jude", "jud"],
        65 => &["revelation", "revelations", "revalation", "revalations"],
        _ => &[],
    }
}

/// Parses chapter, verse, and optional verse_end right after a matched book name.
/// Returns `(Reference, bonus_confidence, has_explicit_number_cue, consumed_tokens)`.
fn parse_numbers_for_book(book: BookId, after: &[String]) -> Option<(Reference, f32, bool, usize)> {
    let window = &after[..after.len().min(14)];
    if window.is_empty() {
        return None;
    }

    let mut idx = 0usize;
    let mut explicit_chapter = false;
    let mut explicit_verse = false;
    let mut has_colon = false;

    // Optional filler right after book name ("the", "of").
    while idx < window.len() && matches!(window[idx].as_str(), "the" | "of") {
        idx += 1;
    }
    if idx < window.len() && is_chapter_word(&window[idx]) {
        explicit_chapter = true;
        idx += 1;
    }

    // Single-chapter book directly followed by "verse N" ("Jude verse 3", "Philemon verse 6").
    if book.chapters() == 1 && idx < window.len() && is_verse_word(&window[idx]) {
        idx += 1;
        let (v, consumed) = consume_one_number(&window[idx..], false)?;
        if !(1..=176).contains(&v) {
            return None;
        }
        idx += consumed;
        let (verse_end, end_consumed) = parse_verse_end(&window[idx..], v);
        idx += end_consumed;
        return Some((Reference { book, chapter: 1, verse: Some(v as u8), verse_end }, 1.0, true, idx));
    }

    let (first_num, c1) = consume_one_number(&window[idx..], book == BookId::PSALMS)?;
    idx += c1;

    // Single-chapter book with bare number ("Jude 3", "Philemon 6"): treat >1 as verse.
    if book.chapters() == 1 && !explicit_chapter {
        if (1..=176).contains(&first_num) {
            // Check if "1:3" or "1 verse 3".
            if first_num == 1 && idx < window.len() && (window[idx] == ":" || is_verse_word(&window[idx])) {
                let saved = idx;
                idx += 1;
                if let Some((v, c2)) = consume_one_number(&window[idx..], false)
                    && (1..=176).contains(&v)
                {
                    idx += c2;
                    let (verse_end, end_consumed) = parse_verse_end(&window[idx..], v);
                    idx += end_consumed;
                    return Some((
                        Reference { book, chapter: 1, verse: Some(v as u8), verse_end },
                        1.0,
                        true,
                        idx,
                    ));
                }
                idx = saved;
            }
            let (verse_end, end_consumed) = parse_verse_end(&window[idx..], first_num);
            idx += end_consumed;
            return Some((
                Reference { book, chapter: 1, verse: Some(first_num as u8), verse_end },
                0.92,
                false,
                idx,
            ));
        }
        return None;
    }

    if first_num < 1 || first_num > book.chapters() as u32 {
        return None;
    }
    let chapter = first_num as u8;

    // Look for optional verse number (after `:`, `"verse"`, `"from verse"`, or directly adjacent
    // when chapter wasn't introduced with the word "chapter").
    let mut verse: Option<u8> = None;
    let mut verse_end: Option<u8> = None;
    let saved_after_chapter = idx;

    if idx < window.len() && window[idx] == ":" {
        has_colon = true;
        idx += 1;
    } else {
        // Allow short connectors: "from verse", "reading from verse", "verse".
        let mut probe = idx;
        while probe < window.len()
            && probe < idx + 3
            && matches!(window[probe].as_str(), "from" | "at" | "reading" | "read" | "and")
        {
            probe += 1;
        }
        if probe < window.len() && is_verse_word(&window[probe]) {
            explicit_verse = true;
            idx = probe + 1;
        }
    }

    // If the speaker said "Romans chapter 8", do NOT treat an uncued trailing number ("two things")
    // as a verse unless preceded by ":" or "verse". Bare "John 3 16" / "Romans 8 28" still works.
    let allow_bare_verse = !explicit_chapter || has_colon || explicit_verse;
    let verse_shorthand = book == BookId::PSALMS && chapter == 119;
    if allow_bare_verse
        && let Some((v, c2)) = consume_one_number(&window[idx..], verse_shorthand)
        && (1..=176).contains(&v)
    {
        verse = Some(v as u8);
        idx += c2;
        let (ve, end_consumed) = parse_verse_end(&window[idx..], v);
        verse_end = ve;
        idx += end_consumed;
    } else if has_colon || explicit_verse {
        // Don't swallow a stray ":" or "verse" token if no verse number followed it.
        idx = saved_after_chapter;
    }

    let has_cue = explicit_chapter || explicit_verse || has_colon;
    let bonus = if has_colon || (explicit_chapter && explicit_verse) {
        1.0
    } else if explicit_chapter || explicit_verse || verse.is_some() {
        0.92
    } else {
        0.82
    };

    Some((Reference { book, chapter, verse, verse_end }, bonus, has_cue, idx))
}

fn parse_verse_end(rest: &[String], start_verse: u32) -> (Option<u8>, usize) {
    if rest.first().is_some_and(|w| matches!(w.as_str(), "to" | "through" | "thru"))
        && let Some((ve, c)) = consume_one_number(&rest[1..], false)
        && ve > start_verse
        && ve <= 176
    {
        return (Some(ve as u8), 1 + c);
    }
    (None, 0)
}

/// Consumes ONE spoken or numeric integer from the start of `tokens`, returning `(value, tokens_consumed)`.
///
/// Correctly keeps `"three sixteen"` as TWO numbers (`3`, then `16`) and `"eight twenty eight"` as
/// `8`, then `28`, while recognizing `"twenty eight"` as `28`, `"one hundred and nineteen"` as `119`,
/// and (when `allow_hundreds_shorthand` is true, e.g. Psalms) `"one nineteen"` / `"one oh five"` as `119` / `105`.
fn consume_one_number(tokens: &[String], allow_hundreds_shorthand: bool) -> Option<(u32, usize)> {
    let first = tokens.first()?.as_str();
    if let Some(d) = parse_digit_token(first) {
        return Some((d, 1));
    }

    // Handle "a hundred [and] [tens/teens/units]" (e.g. "psalm a hundred and nineteen").
    if first == "a" && tokens.get(1).is_some_and(|w| w == "hundred" || w == "hundredth") {
        let mut total = 100u32;
        let mut used = 2usize;
        if tokens.get(used).is_some_and(|w| w == "and") {
            used += 1;
        }
        if let Some((rem, c)) = consume_under_100(&tokens[used..]) {
            total += rem;
            used += c;
        }
        return Some((total, used));
    }

    // Spoken word number.
    let val0 = word_to_number(first)?;
    let mut total = val0;
    let mut used = 1usize;

    // Handle "one hundred [and] [tens/teens/units]"
    if val0 >= 1 && val0 <= 9 && tokens.get(used).is_some_and(|w| w == "hundred" || w == "hundredth") {
        total = val0 * 100;
        used += 1;
        if tokens.get(used).is_some_and(|w| w == "and") {
            used += 1;
        }
        if let Some((rem, c)) = consume_under_100(&tokens[used..]) {
            total += rem;
            used += c;
        }
        return Some((total, used));
    }

    // Handle Psalms 3-digit spoken shorthand: "one oh five" -> 105, "one nineteen" -> 119,
    // "one twenty one" -> 121, Psalm 119 "verse one seventy six" -> 176.
    if allow_hundreds_shorthand && val0 == 1 {
        if tokens.get(used).is_some_and(|w| matches!(w.as_str(), "oh" | "o" | "zero"))
            && let Some(u) = tokens.get(used + 1).and_then(|w| word_to_units(w))
        {
            return Some((100 + u, used + 2));
        }
        if let Some((rem, c)) = consume_under_100(&tokens[used..])
            && (10..=76).contains(&rem)
        {
            let next_after = tokens.get(used + c).map(String::as_str);
            // If followed by "verse" / ":" / end-of-phrase / non-number, "psalm one nineteen" means 119.
            if next_after.is_none()
                || next_after.is_some_and(|w| is_verse_word(w) || w == ":" || !is_number_token(w))
            {
                return Some((100 + rem, used + c));
            }
        }
    }

    // Handle tens + units ("twenty three", "thirty one", "forty five").
    if matches!(val0, 20 | 30 | 40 | 50 | 60 | 70 | 80 | 90)
        && let Some(u) = tokens.get(used).and_then(|w| word_to_units(w))
    {
        total += u;
        used += 1;
    }

    Some((total, used))
}

fn consume_under_100(tokens: &[String]) -> Option<(u32, usize)> {
    let first = tokens.first()?.as_str();
    if let Some(d) = parse_digit_token(first)
        && d < 100
    {
        return Some((d, 1));
    }
    let val0 = word_to_number(first)?;
    if val0 >= 100 {
        return None;
    }
    if matches!(val0, 20 | 30 | 40 | 50 | 60 | 70 | 80 | 90)
        && let Some(u) = tokens.get(1).and_then(|w| word_to_units(w))
    {
        return Some((val0 + u, 2));
    }
    Some((val0, 1))
}

fn extract_numbers(tokens: &[String], allow_shorthand: bool) -> Vec<u32> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        if let Some((v, c)) = consume_one_number(&tokens[i..], allow_shorthand) {
            out.push(v);
            i += c;
        } else {
            i += 1;
        }
    }
    out
}

fn is_number_token(w: &str) -> bool {
    parse_digit_token(w).is_some() || word_to_number(w).is_some()
}

fn parse_digit_token(w: &str) -> Option<u32> {
    let stripped = w
        .strip_suffix("st")
        .or_else(|| w.strip_suffix("nd"))
        .or_else(|| w.strip_suffix("rd"))
        .or_else(|| w.strip_suffix("th"))
        .unwrap_or(w);
    if !stripped.is_empty() && stripped.chars().all(|c| c.is_ascii_digit()) {
        stripped.parse::<u32>().ok()
    } else {
        None
    }
}

fn word_to_units(w: &str) -> Option<u32> {
    Some(match w {
        "one" | "first" | "firs" => 1,
        "two" | "second" | "secon" => 2,
        "three" | "tree" | "third" | "tird" => 3,
        "four" | "for" | "fourth" => 4,
        "five" | "fifth" => 5,
        "six" | "sixth" => 6,
        "seven" | "seventh" => 7,
        "eight" | "eighth" => 8,
        "nine" | "ninth" => 9,
        _ => return None,
    })
}

fn word_to_number(w: &str) -> Option<u32> {
    if let Some(u) = word_to_units(w) {
        // Avoid interpreting English preposition "for" as 4 unless preceded by tens ("twenty for").
        if w == "for" {
            return None;
        }
        return Some(u);
    }
    Some(match w {
        "ten" | "tenth" => 10,
        "eleven" | "eleventh" => 11,
        "twelve" | "twelfth" => 12,
        "thirteen" | "thirteenth" | "tirtin" => 13,
        "fourteen" | "fourteenth" => 14,
        "fifteen" | "fifteenth" => 15,
        "sixteen" | "sixteenth" => 16,
        "seventeen" | "seventeenth" => 17,
        "eighteen" | "eighteenth" => 18,
        "nineteen" | "nineteenth" => 19,
        "twenty" | "twentieth" => 20,
        "thirty" | "thirtieth" | "tirty" => 30,
        "forty" | "fourty" | "fortieth" => 40,
        "fifty" | "fiftieth" => 50,
        "sixty" | "sixtieth" => 60,
        "seventy" | "seventieth" => 70,
        "eighty" | "eightieth" => 80,
        "ninety" | "ninetieth" => 90,
        _ => return None,
    })
}

/// Simplified accent-tolerant phonetic skeleton (normalizes `th→t`, `ph→f`, `ps→s`, `ck/q/k→k`,
/// `z→s`, double letters, and non-leading vowels) so Nigerian, African, and international English
/// ASR variations map to the same phonetic code.
pub fn phonetic_code(word: &str) -> String {
    let s: String =
        word.chars().filter(|c| c.is_ascii_alphabetic()).map(|c| c.to_ascii_lowercase()).collect();
    if s.is_empty() {
        return s;
    }
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;

    // Leading silent clusters
    if s.starts_with("ps") {
        out.push('s');
        i = 2;
    } else if s.starts_with("kn") || s.starts_with("gn") {
        out.push('n');
        i = 2;
    } else if s.starts_with("wr") {
        out.push('r');
        i = 2;
    }

    while i < b.len() {
        let ch = b[i] as char;
        let next = b.get(i + 1).copied().map(char::from);
        let mapped: Option<char> = match (ch, next) {
            ('p', Some('h')) => {
                i += 1;
                Some('f')
            }
            ('t', Some('h')) => {
                i += 1;
                Some('t')
            }
            ('c', Some('h')) => {
                i += 1;
                Some('k')
            }
            ('s', Some('h')) => {
                i += 1;
                Some('s')
            }
            ('c', Some('k')) => {
                i += 1;
                Some('k')
            }
            ('c', Some('e' | 'i' | 'y')) => Some('s'),
            ('c', _) | ('q', _) => Some('k'),
            ('z', _) => Some('s'),
            ('d', _) => Some('t'),
            ('v', _) => Some('f'),
            ('w', _) => Some('w'),
            ('x', _) => Some('s'),
            ('g', Some('h')) => {
                i += 1;
                None
            }
            ('a' | 'e' | 'i' | 'o' | 'u' | 'y', _) => {
                if i == 0 {
                    Some('a')
                } else {
                    None
                }
            }
            ('h', _) => None,
            (c, _) => Some(c),
        };
        if let Some(m) = mapped
            && out.chars().last() != Some(m)
        {
            out.push(m);
        }
        i += 1;
    }
    out
}

/// Standard Levenshtein edit distance on ASCII/lowercase strings.
pub fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0usize; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

/// Checks whether two normalized words match (exact, phonetic match, or 1-char edit for len >= 5).
fn words_fuzzy_equal(a: &str, a_phon: &str, b: &str, b_phon: &str) -> bool {
    if a == b {
        return true;
    }
    if a.len() >= 4 && b.len() >= 4 && !a_phon.is_empty() && a_phon == b_phon {
        return true;
    }
    if a.len() >= 5 && b.len() >= 5 && a.len().abs_diff(b.len()) <= 1 && levenshtein(a, b) <= 1 {
        return true;
    }
    false
}

/// Matches a spoken Scripture quote (when no book/chapter reference was announced) against
/// `translation`'s fast [`crate::search::SearchIndex`].
///
/// Uses distinctive content words from the trailing window of `transcript` to retrieve candidate
/// verses in < 5 ms, then scores ordered fuzzy word overlap to prevent false jumps on commentary.
pub fn match_spoken_quote(
    translation: &Translation,
    transcript: &str,
    current: Option<VerseRef>,
) -> Option<SpokenIntent> {
    let all_words = normalize_words(transcript);
    if all_words.len() < 5 {
        return None;
    }
    // Use the trailing 24 words as the active spoken window.
    let window = if all_words.len() > 24 { &all_words[all_words.len() - 24..] } else { &all_words[..] };
    let content: Vec<&str> = window.iter().map(String::as_str).filter(|w| !is_quote_stopword(w)).collect();
    if content.len() < 3 || (content.len() == 3 && window.len() < 6) {
        return None;
    }

    // Pick up to 5 longest/most distinctive content words to query the SearchIndex.
    let mut seeds: Vec<&str> = content.clone();
    seeds.sort_by(|a, b| b.len().cmp(&a.len()));
    seeds.dedup();
    seeds.truncate(5);

    let index = translation.search_index();
    let mut vote_counts: HashMap<u32, usize> = HashMap::new();

    for seed in &seeds {
        let q = Query {
            terms: vec![Term { words: vec![(*seed).to_string()], whole_last: true, phrase: false }],
            excluded: Vec::new(),
        };
        let hits = index.search(translation, &q, Scope::All);
        // Skip overly common terms (> 2500 verses); give rare words (<= 120 hits) extra weight.
        if hits.len() > 2500 {
            continue;
        }
        let weight = if hits.len() <= 120 { 2 } else { 1 };
        for v_idx in hits {
            *vote_counts.entry(v_idx).or_insert(0) += weight;
        }
    }

    if vote_counts.is_empty() {
        return None;
    }

    // Keep top 40 candidate verses with >= 2 seed hits.
    let mut candidates: Vec<(u32, usize)> = vote_counts.into_iter().filter(|&(_, c)| c >= 2).collect();
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by(|a, b| b.1.cmp(&a.1));
    candidates.truncate(40);

    let win_tokens: Vec<(String, String)> = window.iter().map(|w| (w.clone(), phonetic_code(w))).collect();

    let mut best: Option<(VerseRef, f32, usize)> = None;
    let mut second_score = 0.0f32;

    for (v_idx, _) in candidates {
        let Some(view) = translation.verse_view(v_idx) else { continue };
        let v_words = normalize_words(view.text);
        if v_words.len() < 4 {
            continue;
        }
        let v_tokens: Vec<(String, String)> = v_words.iter().map(|w| (w.clone(), phonetic_code(w))).collect();

        let (matched, content_matched) = ordered_overlap_count(&win_tokens, &v_tokens);
        if matched < 4 || content_matched < 3 {
            continue;
        }

        // Precision over spoken window & coverage of verse.
        let win_cov = matched as f32 / win_tokens.len().min(v_tokens.len() + 4) as f32;
        let verse_cov = matched as f32 / v_tokens.len().min(14) as f32;
        let mut score = (win_cov * 0.55 + verse_cov * 0.45).min(1.0);

        // Gentle locality boost if quoting from the same book/chapter currently open.
        let vref = view.reference();
        if let Some(cur) = current {
            if vref.book == cur.book && vref.chapter == cur.chapter {
                score = (score + 0.08).min(1.0);
            } else if vref.book == cur.book {
                score = (score + 0.03).min(1.0);
            }
        }

        match best {
            Some((_, bs, _)) if score > bs => {
                second_score = bs;
                best = Some((vref, score, matched));
            }
            None => best = Some((vref, score, matched)),
            _ => {
                if score > second_score {
                    second_score = score;
                }
            }
        }
    }

    let (verse, confidence, matched_words) = best?;
    // Require strong confidence and separation from ambiguous ties.
    if confidence >= 0.62 && (matched_words >= 5 || confidence - second_score >= 0.06) {
        Some(SpokenIntent::Quote { verse, confidence, matched_words })
    } else {
        None
    }
}

/// Multi-translation hybrid paraphrase & quote suggestion engine.
///
/// Searches across all provided local translations simultaneously (e.g. BSB + WEB + KJV) using
/// content words, lightweight English stemming, and curated biblical concept/synonym expansion
/// so preachers who paraphrase a verse from memory (*"don't worry about tomorrow"*, *"God makes
/// everything work out for good"*, *"faith is the assurance of things unseen"*) receive ranked
/// Top-N suggestions in < 10 ms on CPU, 100% offline.
pub fn suggest_verses(
    translations: &[&Translation],
    transcript: &str,
    current: Option<VerseRef>,
    limit: usize,
) -> Vec<VerseSuggestion> {
    if translations.is_empty() || limit == 0 {
        return Vec::new();
    }
    let all_words = normalize_words(transcript);
    if all_words.len() < 3 {
        return Vec::new();
    }
    let window = if all_words.len() > 28 { &all_words[all_words.len() - 28..] } else { &all_words[..] };
    let content: Vec<&str> = window
        .iter()
        .map(String::as_str)
        .filter(|w| w.len() >= 3 && !is_paraphrase_stopword(w))
        .collect();
    if content.len() < 2 {
        return Vec::new();
    }

    let mut concepts: Vec<Vec<String>> = Vec::new();
    let mut seen_root: HashSet<String> = HashSet::new();
    for &w in &content {
        let root = light_stem(w);
        if !seen_root.insert(root.clone()) {
            continue;
        }
        let mut group = vec![w.to_string()];
        if root != w && root.len() >= 3 {
            group.push(root.clone());
        }
        for &syn in biblical_synonyms(w).iter().chain(biblical_synonyms(&root).iter()) {
            if !group.iter().any(|g| g == syn) {
                group.push(syn.to_string());
            }
        }
        concepts.push(group);
    }
    if concepts.len() < 2 {
        return Vec::new();
    }

    let mut best_by_vref: HashMap<VerseRef, (f32, usize, String, String)> = HashMap::new();

    for &t in translations {
        let index = t.search_index();
        // Track (weighted_score, matched_concept_indices, matched_terms_already_credited) per verse
        let mut verse_votes: HashMap<u32, (f32, HashSet<usize>, HashSet<String>)> = HashMap::new();

        for (c_idx, group) in concepts.iter().take(8).enumerate() {
            for (alt_idx, term) in group.iter().take(5).enumerate() {
                if term.len() < 3 {
                    continue;
                }
                let q = Query {
                    terms: vec![Term { words: vec![term.clone()], whole_last: alt_idx == 0, phrase: false }],
                    excluded: Vec::new(),
                };
                let hits = index.search(t, &q, Scope::All);
                if hits.is_empty() || hits.len() > 2500 {
                    continue;
                }
                let rarity = if hits.len() <= 35 {
                    3.6
                } else if hits.len() <= 140 {
                    2.4
                } else if hits.len() <= 500 {
                    1.4
                } else {
                    0.75
                };
                let exact_mult = if alt_idx == 0 { 1.0 } else { 0.80 };
                let w_score = rarity * exact_mult;
                for v_idx in hits {
                    let entry = verse_votes
                        .entry(v_idx)
                        .or_insert_with(|| (0.0, HashSet::new(), HashSet::new()));
                    if !entry.1.contains(&c_idx) && !entry.2.contains(term) {
                        entry.1.insert(c_idx);
                        entry.2.insert(term.clone());
                        entry.0 += w_score;
                    }
                }
            }
        }

        let min_concepts = 2.min(concepts.len());
        let mut ranked: Vec<(u32, f32, usize)> = verse_votes
            .into_iter()
            .filter(|(_, (_, matched_c, _))| matched_c.len() >= min_concepts)
            .map(|(v_idx, (s, matched_c, _))| (v_idx, s, matched_c.len()))
            .collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        ranked.truncate(30);

        let win_tokens: Vec<(String, String)> =
            window.iter().map(|w| (w.clone(), phonetic_code(w))).collect();

        for (v_idx, raw_vote, matched_concepts) in ranked {
            let Some(view) = t.verse_view(v_idx) else { continue };
            let v_words = normalize_words(view.text);
            if v_words.len() < 4 {
                continue;
            }
            let v_tokens: Vec<(String, String)> =
                v_words.iter().map(|w| (w.clone(), phonetic_code(w))).collect();

            let (ordered_matched, _) = ordered_overlap_count(&win_tokens, &v_tokens);
            let concept_cov = matched_concepts as f32 / concepts.len().min(6) as f32;
            let vote_norm = (raw_vote / (concepts.len().min(6) as f32 * 2.4)).min(1.0);
            let order_bonus = (ordered_matched as f32 / window.len().min(10) as f32).min(1.0);

            let len_penalty = if v_words.len() > 38 && matched_concepts <= 2 { 0.88 } else { 1.0 };
            let mut score = (concept_cov * 0.45 + vote_norm * 0.35 + order_bonus * 0.20) * len_penalty;

            let vref = view.reference();
            if let Some(cur) = current {
                if vref.book == cur.book && vref.chapter == cur.chapter {
                    score += 0.06;
                } else if vref.book == cur.book {
                    score += 0.02;
                }
            }
            score = score.clamp(0.0, 1.0);
            if score < 0.36 {
                continue;
            }

            let snippet = view.plain_text();
            let abbrev = t.meta.abbrev.clone();
            match best_by_vref.get(&vref) {
                Some((prev_s, _, _, _)) if *prev_s >= score => {}
                _ => {
                    best_by_vref.insert(vref, (score, matched_concepts, snippet, abbrev));
                }
            }
        }
    }

    let mut out: Vec<VerseSuggestion> = best_by_vref
        .into_iter()
        .map(|(verse, (score, matched_terms, snippet, translation_abbrev))| VerseSuggestion {
            verse,
            score,
            matched_terms,
            snippet,
            translation_abbrev,
        })
        .collect();
    out.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| b.matched_terms.cmp(&a.matched_terms)));
    out.truncate(limit);
    out
}

fn is_paraphrase_stopword(w: &str) -> bool {
    is_quote_stopword(w)
        || matches!(
            w,
            "verse"
                | "verses"
                | "bible"
                | "scripture"
                | "says"
                | "said"
                | "talks"
                | "talking"
                | "about"
                | "where"
                | "remember"
                | "something"
                | "somebody"
                | "someone"
                | "people"
                | "person"
                | "really"
                | "just"
                | "like"
                | "paul"
                | "jesus"
                | "david"
                | "moses"
                | "peter"
                | "john"
                | "dont"
                | "doesnt"
                | "cannot"
                | "cant"
                | "wont"
                | "makes"
                | "make"
                | "because"
                | "has"
                | "have"
                | "had"
                | "own"
                | "very"
                | "much"
                | "also"
                | "then"
                | "than"
                | "into"
                | "from"
                | "that"
                | "this"
                | "them"
                | "they"
                | "their"
                | "there"
                | "with"
                | "will"
                | "would"
                | "could"
                | "should"
        )
}

fn light_stem(w: &str) -> String {
    if w.len() <= 4 {
        return w.to_string();
    }
    for suf in ["ingly", "eth", "est", "ing", "ied", "ies", "ed", "es", "ly", "s"] {
        if let Some(stem) = w.strip_suffix(suf)
            && stem.len() >= 3
        {
            return stem.to_string();
        }
    }
    w.to_string()
}

/// Curated modern-English <-> biblical-vocabulary synonym/concept groups for paraphrase matching.
fn biblical_synonyms(w: &str) -> &'static [&'static str] {
    match w {
        "worry" | "worried" | "worrying" | "anxious" | "anxiety" | "stress" => {
            &["anxious", "worry", "careful", "thought"]
        }
        "tomorrow" | "morrow" => &["tomorrow", "morrow"],
        "trouble" | "troubles" | "problems" => &["trouble", "sufficient", "evil"],
        "love" | "loved" | "loving" | "charity" => &["love", "loved", "charity"],
        "everything" | "all" | "works" | "working" | "together" => &["together", "good", "work", "all"],
        "plans" | "plan" | "future" | "prosper" | "succeed" => &["plans", "thoughts", "prosper", "hope", "future"],
        "faith" | "believe" | "believing" | "evidence" | "assurance" | "unseen" => {
            &["faith", "substance", "assurance", "evidence", "conviction", "unseen", "hoped"]
        }
        "strength" | "strong" | "strengthen" | "strengthens" | "power" => {
            &["strength", "strengthens", "strengtheneth", "strong", "courage"]
        }
        "peace" | "calm" | "understanding" | "guard" => &["peace", "understanding", "guard", "keep", "heart"],
        "shepherd" | "lack" | "want" | "pastures" => &["shepherd", "want", "lack", "pastures", "valley"],
        "heal" | "healed" | "healing" | "wounds" | "stripes" => &["healed", "stripes", "wounds", "heal"],
        "forgive" | "forgiven" | "forgiveness" | "confess" => {
            &["forgive", "forgiven", "confess", "faithful", "cleanse", "sins"]
        }
        "protect" | "protection" | "shelter" | "refuge" | "fortress" => {
            &["refuge", "fortress", "shelter", "shadow", "almighty", "shield"]
        }
        "afraid" | "fear" | "scared" | "terrified" => &["fear", "afraid", "dismayed", "courage", "terror"],
        "money" | "wealth" | "riches" | "greedy" => &["money", "mammon", "riches", "wealth", "root", "evil"],
        "gathered" | "gather" | "meeting" | "midst" => &["gathered", "two", "three", "midst", "name"],
        "armor" | "armour" | "battle" | "weapon" | "weapons" => {
            &["armor", "armour", "shield", "helmet", "sword", "breastplate"]
        }
        "happy" | "blessed" | "joy" | "rejoice" => &["blessed", "rejoice", "joy", "glad"],
        "born" | "rebirth" | "again" => &["born", "again", "begotten", "perish", "everlasting", "eternal"],
        "ask" | "seek" | "knock" => &["ask", "seek", "knock", "given", "opened"],
        "forgave" | "mercy" | "grace" | "saved" => &["grace", "saved", "faith", "gift", "mercy"],
        "weary" | "tired" | "burden" | "heavy" | "rest" => &["weary", "heavy", "laden", "burden", "rest"],
        _ => &[],
    }
}

/// Counts how many words from `spoken` align in order against `verse` (allowing small skips and
/// accent-tolerant fuzzy matching), returning `(total_matched, content_words_matched)`.
fn ordered_overlap_count(spoken: &[(String, String)], verse: &[(String, String)]) -> (usize, usize) {
    let mut best_total = 0usize;
    let mut best_content = 0usize;

    // Try starting alignment from any spoken token that matches a verse token.
    for s0 in 0..spoken.len() {
        let Some(v0) =
            verse.iter().position(|(vw, vp)| words_fuzzy_equal(&spoken[s0].0, &spoken[s0].1, vw, vp))
        else {
            continue;
        };
        let mut s = s0;
        let mut v = v0;
        let mut total = 0usize;
        let mut content = 0usize;
        let mut seen = HashSet::new();

        while s < spoken.len() && v < verse.len() {
            let look = (v + 5).min(verse.len());
            if let Some(rel) = verse[v..look]
                .iter()
                .position(|(vw, vp)| words_fuzzy_equal(&spoken[s].0, &spoken[s].1, vw, vp))
            {
                let v_hit = v + rel;
                total += 1;
                if !is_quote_stopword(&verse[v_hit].0) && seen.insert(v_hit) {
                    content += 1;
                }
                v = v_hit + 1;
            }
            s += 1;
        }
        if total > best_total || (total == best_total && content > best_content) {
            best_total = total;
            best_content = content;
        }
    }

    (best_total, best_content)
}

fn normalize_words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphabetic() {
            cur.push(ch.to_ascii_lowercase());
        } else if ch == '\'' || ch == '\u{2019}' {
            // Join contractions/possessives ("lord's" -> "lords") matching SearchIndex.
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn is_quote_stopword(w: &str) -> bool {
    w.len() <= 2
        || matches!(
            w,
            "the"
                | "and"
                | "that"
                | "for"
                | "with"
                | "not"
                | "but"
                | "his"
                | "her"
                | "him"
                | "she"
                | "they"
                | "them"
                | "their"
                | "you"
                | "your"
                | "unto"
                | "into"
                | "from"
                | "shall"
                | "will"
                | "was"
                | "were"
                | "are"
                | "have"
                | "hath"
                | "had"
                | "this"
                | "these"
                | "those"
                | "said"
                | "saith"
                | "all"
                | "who"
                | "which"
                | "what"
                | "when"
                | "where"
                | "there"
                | "then"
                | "also"
                | "now"
                | "our"
                | "out"
                | "upon"
                | "over"
                | "than"
                | "one"
                | "two"
                | "thy"
                | "thee"
                | "thou"
                | "ye"
                | "may"
                | "can"
                | "did"
                | "has"
        )
}

#[derive(Debug, Clone)]
struct WordTok {
    word: String,
    phon: String,
}

/// Live 2-verse reading aligner that follows a speaker through the active verse and smoothly
/// auto-advances when they finish the active verse or begin reading the faded next-verse preview.
#[derive(Debug, Clone)]
pub struct ReadingTracker {
    current_ref: Option<VerseRef>,
    current_words: Vec<WordTok>,
    next_ref: Option<VerseRef>,
    next_words: Vec<WordTok>,
    /// Fast content hash of `(current_text, next_text)` so live translation switches reset tracking.
    text_hash: u64,
    /// Furthest matched word index (exclusive) in `current_words`.
    cursor: usize,
    /// Armed once the speaker passes ~60% of the active verse (or hits an end-of-verse anchor).
    armed: bool,
    /// Consecutive chunks with no content-word match to `current_words` (used to disengage tracking
    /// when the speaker switches from reading Scripture to commentary).
    non_matching_chunks: u8,
    /// Timestamp (seconds) of the last emitted advance, for cooldown hysteresis.
    last_advance_at: f64,
    /// Cooldown duration in seconds to prevent double-skipping on repeated ASR partials.
    cooldown_secs: f64,
    /// Sliding buffer of recent spoken tokens across short pauses so split openings
    /// (e.g. "and" + "ye therefore") match reliably without needing "next".
    recent_spoken: Vec<(WordTok, f64)>,
    /// Previous chunk's normalized words so extending ASR partials don't duplicate tokens.
    last_chunk_words: Vec<String>,
    /// Current speaker reading phase (`Waiting` | `Reading` | `Commenting`).
    phase: ReadingPhase,
    /// Consecutive verses read in a passage flow (0 = isolated verse, >=1 = active passage reading).
    reading_streak: u8,
    /// Timestamp when the speaker cleanly reached the final word of the active verse, awaiting
    /// either next-verse words (immediate advance), commentary (cancel & hold), or a quiet breath
    /// in single-verse mode when `reading_streak >= 1`.
    finished_verse_at: Option<f64>,
}

/// High-level live reading phase for anticipatory page turns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReadingPhase {
    #[default]
    Waiting,
    Reading,
    Commenting,
}

impl Default for ReadingTracker {
    fn default() -> Self {
        Self {
            current_ref: None,
            current_words: Vec::new(),
            next_ref: None,
            next_words: Vec::new(),
            text_hash: 0,
            cursor: 0,
            armed: false,
            non_matching_chunks: 0,
            last_advance_at: -100.0,
            cooldown_secs: 1.4,
            recent_spoken: Vec::new(),
            last_chunk_words: Vec::new(),
            phase: ReadingPhase::Waiting,
            reading_streak: 0,
            finished_verse_at: None,
        }
    }
}

fn hash_verse_pair(current_text: &str, next_text: Option<&str>) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in current_text.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h ^= 0xff;
    h = h.wrapping_mul(0x100000001b3);
    if let Some(nt) = next_text {
        for b in nt.as_bytes() {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x100000001b3);
        }
    }
    h
}

impl ReadingTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Updates the tracker with the currently projected verse and the faded next-verse preview.
    /// No-op if `current_ref`, `next_ref`, and the verse texts are unchanged.
    pub fn sync_verses(
        &mut self,
        current_ref: VerseRef,
        current_text: &str,
        next_ref: Option<VerseRef>,
        next_text: Option<&str>,
    ) {
        let th = hash_verse_pair(current_text, next_text);
        if self.current_ref == Some(current_ref)
            && self.next_ref == next_ref
            && self.text_hash == th
            && !self.current_words.is_empty()
        {
            return;
        }
        self.current_ref = Some(current_ref);
        self.current_words = to_word_toks(current_text);
        self.next_ref = next_ref;
        self.next_words = next_text.map(to_word_toks).unwrap_or_default();
        self.text_hash = th;
        self.cursor = 0;
        self.armed = false;
        self.non_matching_chunks = 0;
        self.recent_spoken.clear();
        self.last_chunk_words.clear();
        self.finished_verse_at = None;
        self.phase = ReadingPhase::Waiting;
    }

    pub fn phase(&self) -> ReadingPhase {
        self.phase
    }

    pub fn reading_streak(&self) -> u8 {
        self.reading_streak
    }

    /// Notifies the tracker of a direct verse jump. Range/passage cues (e.g. "read from verse 12",
    /// "verses 12 to 18") seed `reading_streak = 1` so hands-free single-verse flow activates
    /// immediately; isolated single-verse jumps reset `reading_streak = 0` so dramatic pauses
    /// after quoting one verse stay put.
    pub fn on_jump(&mut self, is_passage_range: bool) {
        self.reading_streak = if is_passage_range { 1 } else { 0 };
        self.finished_verse_at = None;
        self.phase = ReadingPhase::Waiting;
    }

    /// Notifies the tracker of a manual or voice `"next verse"` step. If the speaker had already
    /// read a substantial share of the verse (`progress >= 0.4` or `armed`), bumps
    /// `reading_streak` to at least `1` so subsequent verses glide hands-free.
    pub fn on_step_next(&mut self) {
        if self.armed || self.progress() >= 0.40 {
            self.reading_streak = self.reading_streak.saturating_add(1).max(1);
        }
        self.finished_verse_at = None;
        self.phase = ReadingPhase::Waiting;
    }

    /// Evaluates real-time VAD speech/silence state for anticipatory page turns.
    ///
    /// - When `preview_visible == true` (wheel ON), the speaker already sees Verse N+1 on screen,
    ///   so silence NEVER guesses an advance — only speaking Verse N+1 (or `"next"`) advances.
    /// - When `preview_visible == false` (single-verse mode, NO wheel), if the speaker cleanly
    ///   finished the active verse AND is in a passage-reading flow (`reading_streak >= 1`) AND
    ///   pauses quietly for a natural end-of-verse breath (`>= 650 ms`), smoothly advances to
    ///   Verse N+1 without requiring `"next verse"`.
    pub fn on_vad_state(
        &mut self,
        speaking: bool,
        silence_ms: u32,
        preview_visible: bool,
        now_secs: f64,
    ) -> TrackerEvent {
        if speaking
            || preview_visible
            || self.finished_verse_at.is_none()
            || self.next_words.is_empty()
            || self.reading_streak == 0
            || silence_ms < 650
            || now_secs - self.last_advance_at < self.cooldown_secs
        {
            return TrackerEvent::Reading { progress: self.progress(), armed: self.armed };
        }
        self.last_advance_at = now_secs;
        self.reading_streak = self.reading_streak.saturating_add(1);
        self.non_matching_chunks = 0;
        self.finished_verse_at = None;
        self.recent_spoken.clear();
        self.last_chunk_words.clear();
        self.phase = ReadingPhase::Reading;
        TrackerEvent::AdvanceNext
    }

    pub fn current_ref(&self) -> Option<VerseRef> {
        self.current_ref
    }

    pub fn progress(&self) -> f32 {
        if self.current_words.is_empty() {
            0.0
        } else {
            (self.cursor as f32 / self.current_words.len() as f32).clamp(0.0, 1.0)
        }
    }

    pub fn is_armed(&self) -> bool {
        self.armed
    }

    /// Feeds an incoming ASR transcript chunk (partial or final) at timestamp `now_secs`.
    pub fn feed(&mut self, transcript: &str, now_secs: f64) -> TrackerEvent {
        if self.current_words.is_empty() {
            return TrackerEvent::Reading { progress: 0.0, armed: false };
        }

        let spoken: Vec<WordTok> = normalize_words(transcript)
            .into_iter()
            .map(|word| {
                let phon = phonetic_code(&word);
                WordTok { word, phon }
            })
            .collect();
        if spoken.is_empty() {
            return TrackerEvent::Reading { progress: self.progress(), armed: self.armed };
        }

        // Update cross-chunk sliding spoken buffer (pruning tokens older than 4.5s and deduplicating
        // both exact extensions and revised ASR partials via longest common prefix / suffix overlap).
        self.recent_spoken.retain(|(_, ts)| now_secs - *ts <= 4.5);
        let cur_words: Vec<String> = spoken.iter().map(|t| t.word.clone()).collect();
        let is_repeated_chunk = cur_words == self.last_chunk_words;
        let mut is_partial_overlap = is_repeated_chunk;
        let append_from = if is_repeated_chunk {
            cur_words.len()
        } else if !self.last_chunk_words.is_empty() {
            let lcp = self
                .last_chunk_words
                .iter()
                .zip(cur_words.iter())
                .take_while(|(a, b)| a == b)
                .count();
            if lcp >= 1
                && (lcp == cur_words.len()
                    || lcp * 2 >= cur_words.len().max(self.last_chunk_words.len()))
            {
                is_partial_overlap = true;
            }
            if lcp == self.last_chunk_words.len() {
                // Pure extension of previous partial.
                lcp
            } else if lcp >= 1 && lcp * 2 >= self.last_chunk_words.len() {
                // ASR revised the tail of the previous partial: trim the replaced tail from
                // `recent_spoken` so revised words aren't duplicated.
                let replaced = self.last_chunk_words.len() - lcp;
                let trim = replaced.min(self.recent_spoken.len());
                self.recent_spoken.truncate(self.recent_spoken.len() - trim);
                lcp
            } else {
                // Check suffix-prefix overlap against `recent_spoken`.
                let max_ov = cur_words.len().min(self.recent_spoken.len());
                let mut overlap = 0usize;
                for ov in (1..=max_ov).rev() {
                    let recent_start = self.recent_spoken.len() - ov;
                    if self.recent_spoken[recent_start..]
                        .iter()
                        .zip(cur_words[..ov].iter())
                        .all(|((rt, _), cw)| &rt.word == cw)
                    {
                        overlap = ov;
                        break;
                    }
                }
                overlap
            }
        } else {
            0
        };
        for st in &spoken[append_from..] {
            self.recent_spoken.push((st.clone(), now_secs));
        }
        if self.recent_spoken.len() > 10 {
            let drop = self.recent_spoken.len() - 10;
            self.recent_spoken.drain(..drop);
        }
        self.last_chunk_words = cur_words;

        // 1. Advance cursor monotonically through `current_words`.
        //    To prevent commentary stopwords ("the", "and", "in", "to") from marching the cursor
        //    across the verse and falsely arming auto-advance:
        //    - Content words can look up to 8 words ahead.
        //    - Stopwords only match tightly (lookahead <= 2).
        //    - Cursor only commits if the chunk matched >= 1 content word (unless the verse has
        //      no content words at all).
        let verse_has_content = self.current_words.iter().any(|w| !is_quote_stopword(&w.word));
        let mut scan_cursor = self.cursor;
        let mut content_hits = 0usize;
        let mut total_hits = 0usize;
        let mut last_matched_spoken_idx: Option<usize> = None;

        for (si, st) in spoken.iter().enumerate() {
            if scan_cursor >= self.current_words.len() {
                break;
            }
            let st_is_stop = is_quote_stopword(&st.word);
            let look_window = if st_is_stop { 2 } else { 8 };
            let look_end = (scan_cursor + look_window).min(self.current_words.len());
            if let Some(rel) = self.current_words[scan_cursor..look_end]
                .iter()
                .position(|cw| reading_words_equal(&st.word, &st.phon, &cw.word, &cw.phon))
            {
                let matched_cw = &self.current_words[scan_cursor + rel];
                if !is_quote_stopword(&matched_cw.word) {
                    content_hits += 1;
                }
                total_hits += 1;
                scan_cursor = scan_cursor + rel + 1;
                last_matched_spoken_idx = Some(si);
            }
        }

        let mut matched_current = false;
        if content_hits >= 1 || (!verse_has_content && total_hits >= 1) {
            self.cursor = scan_cursor;
            matched_current = true;
        } else {
            last_matched_spoken_idx = None;
        }

        let len = self.current_words.len();
        // 1b. End-of-verse anchor detection: on longer verses (e.g. Luke 12:39), if the speaker
        //     paraphrased or skipped the middle and reads the closing clause (final 6 words),
        //     snap the cursor forward and arm so next-verse handoff never stalls.
        if len >= 8 && self.cursor + 4 < len {
            let anchor_start = len.saturating_sub(6);
            if let Some((end_pos, spoken_end)) =
                match_end_anchor(&spoken, &self.current_words[anchor_start..])
            {
                self.cursor = (anchor_start + end_pos).min(len);
                last_matched_spoken_idx = Some(spoken_end);
                self.armed = true;
                matched_current = true;
            }
        }

        if matched_current {
            self.non_matching_chunks = 0;
            self.phase = ReadingPhase::Reading;
        }

        let prog = self.progress();
        // Arm once speaker passes 60% of current verse (or 50% for very short verses <= 4 words),
        // or reaches within 3 words of the end.
        if matched_current
            && ((len <= 4 && prog >= 0.5) || prog >= 0.60 || len.saturating_sub(self.cursor) <= 3)
        {
            self.armed = true;
        }

        // Respect cooldown hysteresis so one chunk doesn't double-skip.
        if now_secs - self.last_advance_at < self.cooldown_secs {
            return TrackerEvent::Reading { progress: prog, armed: self.armed };
        }

        // 2. Check Trigger A: Speaker has started reading the next verse!
        if !self.next_words.is_empty() {
            let tail_start =
                last_matched_spoken_idx.map(|i| i + 1).unwrap_or_else(|| spoken.len().saturating_sub(8));
            let chunk_tail = if tail_start < spoken.len() {
                &spoken[tail_start..]
            } else {
                &spoken[spoken.len().saturating_sub(6)..]
            };
            let recent_tail: Vec<WordTok> = self
                .recent_spoken
                .iter()
                .rev()
                .take(8)
                .map(|(t, _)| t.clone())
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();

            if self.armed {
                // Armed early prefix handoff: even 2 opening words (e.g. "and ye", "be ye",
                // "and you") immediately advance to the next verse!
                if matches_opening_of_next(chunk_tail, &self.next_words)
                    || matches_opening_of_next(&recent_tail, &self.next_words)
                {
                    self.last_advance_at = now_secs;
                    self.reading_streak = self.reading_streak.saturating_add(1);
                    self.non_matching_chunks = 0;
                    self.finished_verse_at = None;
                    self.recent_spoken.clear();
                    self.last_chunk_words.clear();
                    self.phase = ReadingPhase::Reading;
                    return TrackerEvent::AdvanceNext;
                }
            } else {
                // Unarmed distinctive prefix handoff: even if the speaker summarized or skipped
                // the current verse, starting to read the next verse's opening phrase (e.g.
                // "and ye therefore", "be ye therefore ready", "for god sent not") advances
                // seamlessly without saying "next" — provided that phrase isn't still unread in
                // the current verse.
                let unread_cur = &self.current_words[self.cursor.min(len)..];
                if matches_distinctive_opening_of_next(chunk_tail, &self.next_words, unread_cur)
                    || matches_distinctive_opening_of_next(&recent_tail, &self.next_words, unread_cur)
                {
                    self.last_advance_at = now_secs;
                    self.reading_streak = self.reading_streak.saturating_add(1);
                    self.non_matching_chunks = 0;
                    self.finished_verse_at = None;
                    self.recent_spoken.clear();
                    self.last_chunk_words.clear();
                    self.phase = ReadingPhase::Reading;
                    return TrackerEvent::AdvanceNext;
                }
            }
        }

        // 3. End-of-verse reached: do NOT flip immediately (so speakers who finish a verse and
        //    pause or start explaining keep that verse on screen!). Record `finished_verse_at`
        //    so single-verse passage reading can glide smoothly on the quiet breath via
        //    `on_vad_state`, while immediate commentary cancels and holds the verse.
        if matched_current && self.armed && self.cursor >= len && len >= 2 {
            self.finished_verse_at.get_or_insert(now_secs);
        }

        // 4. Commentary disengagement:
        //    - If the speaker just finished the verse (`finished_verse_at.is_some()`) and their
        //      very next non-overlapping words are commentary (neither current verse nor next
        //      verse), immediately cancel the pending breath-advance and hold the verse!
        //    - Otherwise after 2 consecutive non-matching chunks, drop cursor/armed/streak so
        //      quote and paraphrase matching re-enable while preaching commentary.
        if !matched_current && !is_partial_overlap {
            if self.finished_verse_at.is_some() {
                self.finished_verse_at = None;
                self.reading_streak = 0;
                self.phase = ReadingPhase::Commenting;
            }
            self.non_matching_chunks = self.non_matching_chunks.saturating_add(1);
            if self.non_matching_chunks >= 2 {
                self.cursor = 0;
                self.armed = false;
                self.reading_streak = 0;
                self.phase = ReadingPhase::Commenting;
            }
        }

        TrackerEvent::Reading { progress: self.progress(), armed: self.armed }
    }
}

fn to_word_toks(text: &str) -> Vec<WordTok> {
    normalize_words(text)
        .into_iter()
        .map(|word| {
            let phon = phonetic_code(&word);
            WordTok { word, phon }
        })
        .collect()
}

/// Canonicalizes common archaic Bible words and frequent ASR pronoun substitutions so live reading
/// tracking stays resilient across KJV/DBY/ASV and modern speech ("ye" <-> "you", "saith" <-> "says").
fn canonical_reading_word(w: &str) -> &str {
    match w {
        "ye" | "thee" | "thou" | "you" | "yeah" => "you",
        "thy" | "thine" | "your" | "yours" => "your",
        "hath" | "hast" | "has" | "have" => "have",
        "doth" | "dost" | "does" | "do" => "do",
        "saith" | "says" => "says",
        "shalt" | "shall" | "will" => "shall",
        "art" | "are" => "are",
        "unto" | "to" => "to",
        _ => w,
    }
}

fn strip_archaic_verb_stem(w: &str) -> Option<&str> {
    if w.len() >= 5 {
        if let Some(stem) = w.strip_suffix("eth").or_else(|| w.strip_suffix("est")) {
            if stem.len() >= 3 {
                return Some(stem);
            }
        }
    }
    None
}

fn reading_words_equal(a: &str, a_phon: &str, b: &str, b_phon: &str) -> bool {
    if words_fuzzy_equal(a, a_phon, b, b_phon) {
        return true;
    }
    let ca = canonical_reading_word(a);
    let cb = canonical_reading_word(b);
    if ca == cb {
        return true;
    }
    // Match archaic -eth/-est forms against modern stems ("cometh" <-> "comes"/"coming",
    // "believeth" <-> "believes", "maketh" <-> "makes", "leadeth" <-> "leads").
    if let Some(stem) = strip_archaic_verb_stem(a) {
        if b.starts_with(stem) && b.len() <= stem.len() + 3 {
            return true;
        }
    }
    if let Some(stem) = strip_archaic_verb_stem(b) {
        if a.starts_with(stem) && a.len() <= stem.len() + 3 {
            return true;
        }
    }
    false
}

/// Detects >= 2 ordered word matches (including >= 1 content word) inside the final words of a long
/// verse so skipping/paraphrasing the middle never prevents arming for the next-verse handoff.
fn match_end_anchor(spoken: &[WordTok], anchor: &[WordTok]) -> Option<(usize, usize)> {
    if spoken.len() < 2 || anchor.len() < 2 {
        return None;
    }
    let mut a_idx = 0usize;
    let mut matched = 0usize;
    let mut content_matched = 0usize;
    let mut last_si = 0usize;
    for (si, st) in spoken.iter().enumerate() {
        let look = (a_idx + 3).min(anchor.len());
        if let Some(rel) =
            anchor[a_idx..look].iter().position(|aw| reading_words_equal(&st.word, &st.phon, &aw.word, &aw.phon))
        {
            let aw = &anchor[a_idx + rel];
            matched += 1;
            if !is_quote_stopword(&aw.word) {
                content_matched += 1;
            }
            a_idx = a_idx + rel + 1;
            last_si = si;
            if a_idx >= anchor.len() {
                break;
            }
        }
    }
    if matched >= 2 && content_matched >= 1 {
        Some((a_idx, last_si))
    } else {
        None
    }
}

/// Checks whether `spoken_tail` contains the opening words of `next_words` (e.g. >= 2 ordered
/// matches anchored at the opening of `next_words`, such as "and ye" or "be ye", or 1 exact match
/// if `next_words.len() <= 2`).
fn matches_opening_of_next(spoken_tail: &[WordTok], next_words: &[WordTok]) -> bool {
    if spoken_tail.is_empty() || next_words.is_empty() {
        return false;
    }
    let head = &next_words[..next_words.len().min(6)];
    let need = if next_words.len() <= 2 { 1 } else { 2 };
    let mut matched = 0usize;
    let mut n_idx = 0usize;
    let mut first_n_idx: Option<usize> = None;

    for st in spoken_tail {
        let look = (n_idx + 3).min(head.len());
        if let Some(rel) =
            head[n_idx..look].iter().position(|nw| reading_words_equal(&st.word, &st.phon, &nw.word, &nw.phon))
        {
            if first_n_idx.is_none() {
                first_n_idx = Some(n_idx + rel);
            }
            matched += 1;
            n_idx = n_idx + rel + 1;
            if matched >= need && first_n_idx.is_some_and(|i| i <= 2) {
                return true;
            }
            if n_idx >= head.len() {
                break;
            }
        }
    }
    false
}

/// Stricter opening-prefix matcher used when the tracker is NOT yet armed (e.g. the preacher
/// skipped/paraphrased the active verse and jumped straight to reading the faded next verse).
///
/// Requires either:
/// - >= 3 ordered opening words of `next_words` (starting at index 0 or 1) including >= 1 content
///   word (e.g. "and ye therefore", "be ye therefore", "for god sent"), OR
/// - >= 2 ordered opening content words starting at index 0 (e.g. "jesus wept", "jesus answered"),
/// AND verifies that those matched words do NOT also appear in order in `unread_current` so
/// repeated refrains never prematurely skip the active verse.
fn matches_distinctive_opening_of_next(
    spoken_tail: &[WordTok],
    next_words: &[WordTok],
    unread_current: &[WordTok],
) -> bool {
    if spoken_tail.len() < 2 || next_words.len() < 2 {
        return false;
    }
    let head = &next_words[..next_words.len().min(6)];
    let mut matched_toks: Vec<&WordTok> = Vec::new();
    let mut n_idx = 0usize;
    let mut first_n_idx: Option<usize> = None;
    let mut content_hits = 0usize;

    for st in spoken_tail {
        let look = if first_n_idx.is_none() {
            2.min(head.len())
        } else {
            (n_idx + 2).min(head.len())
        };
        if n_idx >= look {
            break;
        }
        if let Some(rel) =
            head[n_idx..look].iter().position(|nw| reading_words_equal(&st.word, &st.phon, &nw.word, &nw.phon))
        {
            let nw = &head[n_idx + rel];
            if first_n_idx.is_none() {
                first_n_idx = Some(n_idx + rel);
            }
            if !is_quote_stopword(&nw.word) {
                content_hits += 1;
            }
            matched_toks.push(nw);
            n_idx = n_idx + rel + 1;
            if n_idx >= head.len() {
                break;
            }
        }
    }

    let strong = (matched_toks.len() >= 3 && content_hits >= 1 && first_n_idx.is_some_and(|i| i <= 1))
        || (matched_toks.len() >= 2 && content_hits >= 2 && first_n_idx == Some(0));
    if !strong {
        return false;
    }

    // Don't jump early if the exact same opening sequence still appears unread in the current verse.
    if !unread_current.is_empty() && sequence_in_slice(&matched_toks, unread_current) {
        return false;
    }
    true
}

fn sequence_in_slice(needle: &[&WordTok], haystack: &[WordTok]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    let mut hi = 0usize;
    for nt in needle {
        let mut found = false;
        while hi < haystack.len() {
            let ht = &haystack[hi];
            hi += 1;
            if reading_words_equal(&nt.word, &nt.phon, &ht.word, &ht.phon) {
                found = true;
                break;
            }
        }
        if !found {
            return false;
        }
    }
    true
}

/// Hex-inspired Bible vocabulary post-correction: fixes frequent ASR misspellings of canonical
/// Bible book names and distinct biblical terms so both live verse matching and recorded sermon
/// transcripts stay accurate across diverse accents.
pub fn normalize_bible_transcript(raw: &str) -> String {
    let mut text = raw.to_string();
    // Multi-word ASR mishearings of distinct biblical names/books first.
    const PHRASE_FIXES: &[(&str, &str)] = &[
        ("have ziba", "Hephzibah"),
        ("hex zipper", "Hephzibah"),
        ("hephzibah", "Hephzibah"),
        ("song of solomon", "Song of Solomon"),
        ("thessalonians", "Thessalonians"),
        ("first thessalonians", "1 Thessalonians"),
        ("second thessalonians", "2 Thessalonians"),
        ("first corinthians", "1 Corinthians"),
        ("second corinthians", "2 Corinthians"),
        ("first chronicals", "1 Chronicles"),
        ("second chronicals", "2 Chronicles"),
    ];
    for &(needle, replacement) in PHRASE_FIXES {
        text = replace_word_phrase_ci(&text, needle, replacement);
    }

    // Single-word ASR misspellings of rare/distinct biblical terms & book names.
    const WORD_FIXES: &[(&str, &str)] = &[
        ("habakuk", "Habakkuk"),
        ("habakkuk", "Habakkuk"),
        ("habacuc", "Habakkuk"),
        ("deuteronomy", "Deuteronomy"),
        ("dutronomy", "Deuteronomy"),
        ("ecclesiastes", "Ecclesiastes"),
        ("eclesiastes", "Ecclesiastes"),
        ("leviticus", "Leviticus"),
        ("leviticas", "Leviticus"),
        ("philippians", "Philippians"),
        ("phillipians", "Philippians"),
        ("colossians", "Colossians"),
        ("colosians", "Colossians"),
        ("galatians", "Galatians"),
        ("galations", "Galatians"),
        ("ephesians", "Ephesians"),
        ("ephesions", "Ephesians"),
        ("corinthians", "Corinthians"),
        ("corintheans", "Corinthians"),
        ("thessalonian", "Thessalonian"),
        ("zephaniah", "Zephaniah"),
        ("zechariah", "Zechariah"),
        ("zachariah", "Zechariah"),
        ("nehemiah", "Nehemiah"),
        ("obadiah", "Obadiah"),
        ("malachi", "Malachi"),
        ("philemon", "Philemon"),
        ("nebuchadnezzar", "Nebuchadnezzar"),
        ("melchizedek", "Melchizedek"),
        ("gethsemane", "Gethsemane"),
        ("sela", "Selah"),
        ("shepard", "shepherd"),
    ];

    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let bytes = text.as_bytes();
    while i < bytes.len() {
        let ch = text[i..].chars().next().unwrap();
        if ch.is_alphabetic() {
            let start = i;
            i += ch.len_utf8();
            while i < bytes.len() {
                let c = text[i..].chars().next().unwrap();
                if c.is_alphabetic() {
                    i += c.len_utf8();
                } else {
                    break;
                }
            }
            let word = &text[start..i];
            let lower = word.to_ascii_lowercase();
            if let Some(&(_, fixed)) = WORD_FIXES.iter().find(|&&(k, _)| k == lower) {
                out.push_str(fixed);
            } else {
                out.push_str(word);
            }
        } else {
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn replace_word_phrase_ci(haystack: &str, needle_lower: &str, replacement: &str) -> String {
    let lower = haystack.to_ascii_lowercase();
    if !lower.contains(needle_lower) {
        return haystack.to_string();
    }
    let mut out = String::with_capacity(haystack.len());
    let mut pos = 0;
    let nlen = needle_lower.len();
    while let Some(rel) = lower[pos..].find(needle_lower) {
        let idx = pos + rel;
        let before_ok = idx == 0 || !haystack[..idx].chars().next_back().unwrap().is_alphanumeric();
        let after_idx = idx + nlen;
        let after_ok =
            after_idx >= haystack.len() || !haystack[after_idx..].chars().next().unwrap().is_alphanumeric();
        if before_ok && after_ok {
            out.push_str(&haystack[pos..idx]);
            out.push_str(replacement);
            pos = after_idx;
        } else {
            out.push_str(&haystack[pos..idx + 1]);
            pos = idx + 1;
        }
    }
    out.push_str(&haystack[pos..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundled;

    #[test]
    fn parses_standard_and_spoken_word_references() {
        let cases = [
            ("open your bibles to john chapter three verse sixteen", BookId(42), 3, Some(16)),
            ("john three sixteen", BookId(42), 3, Some(16)),
            ("romans eight twenty eight", BookId(44), 8, Some(28)),
            ("first corinthians chapter thirteen verse four", BookId(45), 13, Some(4)),
            ("second timothy 3:16", BookId(54), 3, Some(16)),
            ("third john verse 2", BookId(63), 1, Some(2)),
            ("jude verse three", BookId(64), 1, Some(3)),
            ("psalm twenty three", BookId(18), 23, None),
            ("the twenty third psalm verse four", BookId(18), 23, Some(4)),
            ("psalm one nineteen verse one hundred and five", BookId(18), 119, Some(105)),
            ("psalm one oh five verse one", BookId(18), 105, Some(1)),
            ("song of solomon chapter two verse one", BookId(21), 2, Some(1)),
        ];

        for (text, book, ch, v) in cases {
            let Some(SpokenIntent::Reference { reference, contextual, .. }) =
                parse_spoken_reference(text, None)
            else {
                panic!("failed to parse: {text:?}");
            };
            assert!(!contextual, "expected explicit ref for {text:?}");
            assert_eq!(reference.book, book, "book mismatch for {text:?}");
            assert_eq!(reference.chapter, ch, "chapter mismatch for {text:?}");
            assert_eq!(reference.verse, v, "verse mismatch for {text:?}");
        }
    }

    #[test]
    fn handles_nigerian_and_international_accent_asr_variations() {
        let cases = [
            ("let us read salm twenty three verse one", BookId(18), 23, Some(1)),
            ("firs corintians thirteen verse four", BookId(45), 13, Some(4)),
            ("secon tesalonians chapter three verse three", BookId(52), 3, Some(3)),
            ("book of revelations twenty one verse four", BookId(65), 21, Some(4)),
            ("duteronomy six verse four", BookId(4), 6, Some(4)),
            ("philimon verse six", BookId(56), 1, Some(6)),
            ("ecclesiastis three verse one", BookId(20), 3, Some(1)),
            ("habakuk two verse two", BookId(34), 2, Some(2)),
            ("efesians two verse eight", BookId(48), 2, Some(8)),
            ("filipians four verse thirteen", BookId(49), 4, Some(13)),
            ("matiu twenty eight verse nineteen", BookId(39), 28, Some(19)),
        ];

        for (text, book, ch, v) in cases {
            let Some(SpokenIntent::Reference { reference, .. }) = parse_spoken_reference(text, None) else {
                panic!("accent variation failed to parse: {text:?}");
            };
            assert_eq!((reference.book, reference.chapter, reference.verse), (book, ch, v), "{text:?}");
        }
    }

    #[test]
    fn handles_contextual_followups_and_ignores_sermon_chatter() {
        let active = VerseRef::new(BookId(42), 3, 16); // John 3:16

        let Some(SpokenIntent::Reference { reference, contextual, .. }) =
            parse_spoken_reference("now let us read verse eighteen", Some(active))
        else {
            panic!("expected contextual verse jump");
        };
        assert!(contextual);
        assert_eq!((reference.book, reference.chapter, reference.verse), (BookId(42), 3, Some(18)));

        let Some(SpokenIntent::Reference { reference, contextual, .. }) =
            parse_spoken_reference("go to chapter four verse one", Some(active))
        else {
            panic!("expected contextual chapter jump");
        };
        assert!(contextual);
        assert_eq!((reference.book, reference.chapter, reference.verse), (BookId(42), 4, Some(1)));

        // Navigation cues
        assert_eq!(parse_spoken_reference("next verse please", Some(active)), Some(SpokenIntent::NextVerse));
        assert_eq!(parse_spoken_reference("previous verse", Some(active)), Some(SpokenIntent::PrevVerse));

        // Everyday sermon commentary should NOT produce false reference jumps.
        assert_eq!(
            parse_spoken_reference("good morning church we are so glad to be here today amen", Some(active)),
            None
        );
    }

    #[test]
    fn matches_spoken_quotes_against_bundled_kjv() {
        let kjv = bundled::load("kjv").expect("bundled kjv");

        // Famous KJV wording (public domain) with a minor ASR slip ("begoten")
        let m =
            match_spoken_quote(&kjv, "for god so loved the world that he gave his only begoten son", None);
        let Some(SpokenIntent::Quote { verse, confidence, .. }) = m else {
            panic!("expected John 3:16 quote match");
        };
        assert_eq!(verse, VerseRef::new(BookId(42), 3, 16));
        assert!(confidence >= 0.62);

        // Psalm 23:1 (public domain KJV)
        let m2 = match_spoken_quote(&kjv, "the lord is my shepherd i shall not want", None);
        let Some(SpokenIntent::Quote { verse, .. }) = m2 else {
            panic!("expected Psalm 23:1 quote match");
        };
        assert_eq!(verse, VerseRef::new(BookId(18), 23, 1));

        // Non-scriptural sermon remark should NOT match.
        assert_eq!(
            match_spoken_quote(&kjv, "please remember to pick up your coffee after service today", None),
            None
        );
    }

    #[test]
    fn live_two_verse_tracker_arms_and_advances_on_faded_preview_handoff() {
        // Public-domain KJV John 3:16 -> John 3:17
        let v16_ref = VerseRef::new(BookId(42), 3, 16);
        let v17_ref = VerseRef::new(BookId(42), 3, 17);
        let v16 = "For God so loved the world, that he gave his only begotten Son, that whosoever believeth in him should not perish, but have everlasting life.";
        let v17 = "For God sent not his Son into the world to condemn the world; but that the world through him might be saved.";

        let mut tracker = ReadingTracker::new();
        tracker.sync_verses(v16_ref, v16, Some(v17_ref), Some(v17));

        // Early in verse 16: reading, not yet armed.
        let e1 = tracker.feed("for god so loved the world that he gave his only begotten son", 1.0);
        assert!(matches!(e1, TrackerEvent::Reading { armed: false, .. }), "got {e1:?}");

        // Nearing the end of verse 16: arms auto-advance.
        let e2 = tracker.feed("that whosoever believeth in him should not perish but have", 2.0);
        assert!(matches!(e2, TrackerEvent::Reading { armed: true, .. }), "got {e2:?}");

        // Speaker begins reading the faded preview of verse 17 -> immediately advances!
        let e3 = tracker.feed("everlasting for god sent not his son", 3.0);
        assert_eq!(e3, TrackerEvent::AdvanceNext);

        // Cooldown prevents double-skip on immediate repeated partial within 1.2s.
        let e4 = tracker.feed("for god sent not his son", 3.4);
        assert!(matches!(e4, TrackerEvent::Reading { .. }));
    }

    #[test]
    fn live_reading_flow_holds_for_preaching_and_glides_on_breath_without_wheel() {
        let v1_ref = VerseRef::new(BookId(18), 23, 1);
        let v2_ref = VerseRef::new(BookId(18), 23, 2);
        let v1 = "The LORD is my shepherd; I shall not want.";
        let v2 = "He maketh me to lie down in green pastures: he leadeth me beside the still waters.";

        // 1. Isolated single verse (reading_streak == 0): finishing the verse + dramatic pause
        //    MUST HOLD on verse 1 (never prematurely flips while preaching!).
        let mut t1 = ReadingTracker::new();
        t1.sync_verses(v1_ref, v1, Some(v2_ref), Some(v2));
        let _ = t1.feed("the lord is my shepard", 1.0);
        let e_done = t1.feed("i shall not want", 2.5);
        assert!(matches!(e_done, TrackerEvent::Reading { armed: true, .. }), "should hold after last word: {e_done:?}");
        assert!(
            matches!(t1.on_vad_state(false, 900, false, 3.4), TrackerEvent::Reading { .. }),
            "isolated single verse must stay put during dramatic pause"
        );

        // 2. Passage-reading flow (reading_streak >= 1, e.g. cued range or consecutive verses):
        //    - With wheel ON (preview_visible = true), silence still holds (speaker sees v2).
        //    - With wheel OFF (preview_visible = false), quiet end-of-verse breath (>= 650 ms)
        //      smoothly glides to verse 2 hands-free!
        let mut t2 = ReadingTracker::new();
        t2.sync_verses(v1_ref, v1, Some(v2_ref), Some(v2));
        t2.on_jump(true); // cued passage range ("read from verse 1")
        let _ = t2.feed("the lord is my shepherd", 1.0);
        assert!(matches!(t2.feed("i shall not want", 2.5), TrackerEvent::Reading { armed: true, .. }));
        assert!(
            matches!(t2.on_vad_state(false, 800, true, 3.3), TrackerEvent::Reading { .. }),
            "wheel ON must not guess on silence"
        );
        assert_eq!(
            t2.on_vad_state(false, 700, false, 3.3),
            TrackerEvent::AdvanceNext,
            "wheel OFF in passage flow should advance smoothly after quiet breath"
        );

        // 3. Immediate commentary after finishing verse cancels pending breath advance & holds!
        let mut t3 = ReadingTracker::new();
        t3.sync_verses(v1_ref, v1, Some(v2_ref), Some(v2));
        t3.on_jump(true);
        let _ = t3.feed("the lord is my shepherd i shall not want", 1.0);
        let _ = t3.feed("now notice what david is declaring here church", 2.0);
        assert_eq!(t3.phase(), ReadingPhase::Commenting);
        assert_eq!(t3.reading_streak(), 0);
        assert!(
            matches!(t3.on_vad_state(false, 1200, false, 3.2), TrackerEvent::Reading { .. }),
            "commentary must cancel breath advance and hold verse 1"
        );

        // 4. Hex-inspired Bible vocabulary post-correction fixes common ASR mishearings.
        assert_eq!(normalize_bible_transcript("turn to habakuk chapter two"), "turn to Habakkuk chapter two");
        assert_eq!(normalize_bible_transcript("open have ziba bible"), "open Hephzibah bible");
        assert_eq!(normalize_bible_transcript("the lord is my shepard"), "the lord is my shepherd");
    }

    #[test]
    fn versatile_preacher_voice_commands_and_anti_misfire() {
        let jn3_16 = Some(VerseRef::new(BookId(42), 3, 16));

        // Backward relative verse jump ("go back to verse 3") must resolve to John 3:3, NOT PrevVerse!
        let intent = parse_spoken_reference("let us go back to verse three", jn3_16).unwrap();
        match intent {
            SpokenIntent::Reference { reference, contextual, .. } => {
                assert!(contextual);
                assert_eq!(reference.book, BookId(42));
                assert_eq!(reference.chapter, 3);
                assert_eq!(reference.verse, Some(3));
            }
            other => panic!("expected contextual Reference John 3:3, got {other:?}"),
        }

        // Standalone "back" / "go back" / "let's go back" trigger smart PreviousPassage (which returns
        // to the prior passage or falls back to PrevVerse), while "previous verse" / "go back a verse"
        // always trigger PrevVerse, and mid-sentence "came back home" NEVER misfires!
        assert_eq!(parse_spoken_reference("back", jn3_16), Some(SpokenIntent::PreviousPassage));
        assert_eq!(parse_spoken_reference("go back", jn3_16), Some(SpokenIntent::PreviousPassage));
        assert_eq!(parse_spoken_reference("let's go back", jn3_16), Some(SpokenIntent::PreviousPassage));
        assert_eq!(parse_spoken_reference("okay let us go back", jn3_16), Some(SpokenIntent::PreviousPassage));
        assert_eq!(parse_spoken_reference("previous verse", jn3_16), Some(SpokenIntent::PrevVerse));
        assert_eq!(parse_spoken_reference("go back a verse", jn3_16), Some(SpokenIntent::PrevVerse));
        assert_eq!(parse_spoken_reference("back one verse", jn3_16), Some(SpokenIntent::PrevVerse));
        assert_eq!(parse_spoken_reference("and then he came back home to his father", jn3_16), None);
        assert_eq!(parse_spoken_reference("the next morning we woke up early", jn3_16), None);

        // Scripture cue detector for 3-tier automated paraphrase projection
        assert!(has_scripture_cue("remember where the Bible says do not worry about tomorrow"));
        assert!(has_scripture_cue("Jesus said ask and it will be given"));
        assert!(has_scripture_cue("as it is written man shall not live by bread alone"));
        assert!(!has_scripture_cue("please remember to pick up your coffee after church"));

        // Main sermon text, history, book return, chapter start
        assert_eq!(parse_spoken_reference("let us go back to our main text", jn3_16), Some(SpokenIntent::MainText));
        assert_eq!(
            parse_spoken_reference("take us back to where we were", jn3_16),
            Some(SpokenIntent::PreviousPassage)
        );
        assert_eq!(
            parse_spoken_reference("let us go back to romans", jn3_16),
            Some(SpokenIntent::ReturnToBook(BookId(44)))
        );
        assert_eq!(parse_spoken_reference("read it from the top", jn3_16), Some(SpokenIntent::ChapterStart));

        // Flow, hold, blackout, and live translation switching
        assert_eq!(parse_spoken_reference("please keep reading", jn3_16), Some(SpokenIntent::NextVerse));
        assert_eq!(parse_spoken_reference("hold here", jn3_16), Some(SpokenIntent::HoldVerse));
        assert_eq!(parse_spoken_reference("read that again", jn3_16), Some(SpokenIntent::HoldVerse));
        assert_eq!(parse_spoken_reference("resume reading", jn3_16), Some(SpokenIntent::ResumeReading));
        assert_eq!(parse_spoken_reference("clear the screen", jn3_16), Some(SpokenIntent::BlankScreen(true)));
        assert_eq!(parse_spoken_reference("unblank the screen", jn3_16), Some(SpokenIntent::BlankScreen(false)));
        assert_eq!(
            parse_spoken_reference("switch to NIV", jn3_16),
            Some(SpokenIntent::SwitchTranslation("niv".into()))
        );
        assert_eq!(
            parse_spoken_reference("read that in king james version", jn3_16),
            Some(SpokenIntent::SwitchTranslation("kjv".into()))
        );
    }

    #[test]
    fn paraphrase_suggest_verses_ranks_top_matches() {
        let kjv = crate::bundled::load("kjv").expect("bundled KJV");
        let web = crate::bundled::load("web").expect("bundled WEB");

        // Paraphrase of Matthew 6:34 ("don't worry about tomorrow")
        let sugs = suggest_verses(
            &[&web, &kjv],
            "jesus says do not worry about tomorrow because tomorrow has trouble",
            None,
            3,
        );
        assert!(
            sugs.iter().any(|s| s.verse == VerseRef::new(BookId(39), 6, 34)),
            "expected Matthew 6:34 in top 3, got {:?}",
            sugs.iter().map(|s| (s.verse, s.score)).collect::<Vec<_>>()
        );

        // Paraphrase of Romans 8:28 ("all things work together for good")
        let sugs2 = suggest_verses(
            &[&web, &kjv],
            "paul says all things work together for good to those who love god",
            None,
            3,
        );
        assert!(
            sugs2.iter().any(|s| s.verse == VerseRef::new(BookId(44), 8, 28)),
            "expected Romans 8:28 in top 3, got {:?}",
            sugs2.iter().map(|s| (s.verse, s.score)).collect::<Vec<_>>()
        );

        // Paraphrase of Hebrews 11:1 ("faith is assurance of things hoped for and unseen")
        let sugs3 = suggest_verses(
            &[&web, &kjv],
            "faith is the assurance of things hoped for and evidence of unseen",
            None,
            3,
        );
        assert!(
            sugs3.iter().any(|s| s.verse == VerseRef::new(BookId(57), 11, 1)),
            "expected Hebrews 11:1 in top 3, got {:?}",
            sugs3.iter().map(|s| (s.verse, s.score)).collect::<Vec<_>>()
        );
    }

    #[test]
    fn hands_free_luke_12_39_to_40_early_next_verse_handoff() {
        // Public-domain Darby (DBY) Luke 12:39 -> Luke 12:40
        let v39_ref = VerseRef::new(BookId(41), 12, 39);
        let v40_ref = VerseRef::new(BookId(41), 12, 40);
        let v39 = "But know this, that if the master of the house had known in what hour the thief was coming, he would have watched, and not have suffered his house to be dug through.";
        let v40 = "And ye therefore, be ye ready, for in the hour in which ye do not think it, the Son of man comes.";

        // Scenario 1: Speaker finishes verse 39 and starts verse 40 with just "and ye" (no "next"!)
        let mut t1 = ReadingTracker::new();
        t1.sync_verses(v39_ref, v39, Some(v40_ref), Some(v40));
        let _ = t1.feed(
            "but know this that if the master of the house had known in what hour the thief was coming",
            1.0,
        );
        let e_mid = t1.feed("he would have watched and not have suffered his house to be dug", 3.0);
        assert!(matches!(e_mid, TrackerEvent::Reading { armed: true, .. }), "expected armed, got {e_mid:?}");
        // Even just the first 2 opening words "and ye" advance immediately!
        let e_adv = t1.feed("and ye", 4.0);
        assert_eq!(e_adv, TrackerEvent::AdvanceNext, "expected 'and ye' to advance Luke 12:39 -> 12:40");

        // Scenario 2: ASR hears "ye" as "you" ("and you") after cross-chunk pause ("and" + "you")
        let mut t2 = ReadingTracker::new();
        t2.sync_verses(v39_ref, v39, Some(v40_ref), Some(v40));
        // Speaker skipped the middle of the long verse and only read the closing anchor clause
        let e_end = t2.feed("not have suffered his house to be dug", 1.0);
        assert!(matches!(e_end, TrackerEvent::Reading { armed: true, .. }), "end anchor should arm: {e_end:?}");
        let _ = t2.feed("and", 2.0);
        let e_adv2 = t2.feed("you", 2.4);
        assert_eq!(e_adv2, TrackerEvent::AdvanceNext, "cross-chunk 'and' + 'you' should advance");

        // Scenario 3: Speaker paraphrased/commented on verse 39 (NEVER armed!) and starts reading
        // Luke 12:40 directly from the presentation screen ("and ye therefore")
        let mut t3 = ReadingTracker::new();
        t3.sync_verses(v39_ref, v39, Some(v40_ref), Some(v40));
        let e_unarmed = t3.feed("and ye therefore", 2.0);
        assert_eq!(
            e_unarmed,
            TrackerEvent::AdvanceNext,
            "unarmed distinctive opening 'and ye therefore' should advance hands-free"
        );

        // Scenario 4: Casual commentary ("and you know what happened") when NOT armed must NOT jump!
        let mut t4 = ReadingTracker::new();
        t4.sync_verses(v39_ref, v39, Some(v40_ref), Some(v40));
        let e_chat = t4.feed("and you know what happened yesterday at the church", 2.0);
        assert!(
            matches!(e_chat, TrackerEvent::Reading { armed: false, .. }),
            "casual commentary must not advance when unarmed, got {e_chat:?}"
        );

        // Scenario 5: Anti-double-skip when advancing on interim then receiving final transcript
        let mut t5 = ReadingTracker::new();
        t5.sync_verses(v39_ref, v39, Some(v40_ref), Some(v40));
        assert_eq!(t5.feed("and ye therefore", 3.0), TrackerEvent::AdvanceNext);
        // Presenter advances to verse 40 & syncs tracker for 40 -> 41
        let v41_ref = VerseRef::new(BookId(41), 12, 41);
        let v41 = "And Peter said to him, Lord, sayest thou this parable to us, or also to all?";
        t5.sync_verses(v40_ref, v40, Some(v41_ref), Some(v41));
        // Final transcript arrives 0.4s later -> must track verse 40 without double-skipping!
        let e_final = t5.feed("and ye therefore be ye ready", 3.4);
        assert!(matches!(e_final, TrackerEvent::Reading { .. }), "must not double-skip: {e_final:?}");
        assert!(t5.progress() > 0.2, "cursor should already track into verse 40");
    }

    #[test]
    fn ruc211_prevents_false_jumps_and_fixes_tokenization_and_numbers() {
        let active = Some(VerseRef::new(BookId(42), 3, 16));

        // 1. Tokenization keeps genuine ordinals joined but splits digit+book/word
        assert_eq!(tokenize_spoken("1st 2nd 3rd 23rd"), vec!["1st", "2nd", "3rd", "23rd"]);
        assert_eq!(tokenize_spoken("1samuel 1timothy 2thessalonians 3to5"), vec!["1", "samuel", "1", "timothy", "2", "thessalonians", "3", "to", "5"]);

        // 2. Spoken ordinals "one"/"two"/"three" work, while "fast"/"sec" do not falsely match
        let Some(SpokenIntent::Reference { reference, .. }) = parse_spoken_reference("one corinthians thirteen verse four", None) else {
            panic!("expected 1 Corinthians 13:4");
        };
        assert_eq!((reference.book, reference.chapter, reference.verse), (BookId(45), 13, Some(4)));
        assert_eq!(parse_spoken_reference("fast peter two", None), None);
        assert_eq!(parse_spoken_reference("wait a sec peter two", None), None);

        // 3. No 4-letter fuzzy/phonetic false jumps ("join 2", "lake 2", "dark 3", "june 5")
        for chatter in [
            "join two groups together",
            "lake two miles away",
            "dark three nights",
            "june five is coming",
            "point number one is faith",
            "act one of the play",
            "judge two sides carefully",
            "root three of the issue",
            "use the message wisely",
            "refuse the message today",
            "the last verse was so powerful",
        ] {
            assert_eq!(
                parse_spoken_reference(chatter, active),
                None,
                "expected no false jump for {chatter:?}"
            );
        }

        // 4. Cued ambiguous alias & strong-trigger translation switch still work
        let Some(SpokenIntent::Reference { reference, .. }) =
            parse_spoken_reference("read psalm twenty three verse one", None)
        else {
            panic!("expected Psalm 23:1");
        };
        assert_eq!((reference.book, reference.chapter, reference.verse), (BookId(18), 23, Some(1)));
        assert_eq!(
            parse_spoken_reference("switch to the message", active),
            Some(SpokenIntent::SwitchTranslation("msg".into()))
        );
        assert_eq!(
            parse_spoken_reference("use the message version", active),
            Some(SpokenIntent::SwitchTranslation("msg".into()))
        );

        // 5. Explicit reference takes precedence over nav phrases ("next scripture John 3:16")
        let Some(SpokenIntent::Reference { reference, .. }) =
            parse_spoken_reference("next scripture john three sixteen", active)
        else {
            panic!("expected John 3:16 instead of NextVerse");
        };
        assert_eq!((reference.book, reference.chapter, reference.verse), (BookId(42), 3, Some(16)));

        // 6. "a hundred and nineteen" + Psalm 119 verse shorthand "verse one oh five"
        let Some(SpokenIntent::Reference { reference, .. }) =
            parse_spoken_reference("psalm a hundred and nineteen verse one oh five", None)
        else {
            panic!("expected Psalm 119:105");
        };
        assert_eq!((reference.book, reference.chapter, reference.verse), (BookId(18), 119, Some(105)));

        // 7. "Romans chapter eight two things" must NOT turn "two" into verse 2
        let Some(SpokenIntent::Reference { reference, .. }) =
            parse_spoken_reference("romans chapter eight two things we must learn", None)
        else {
            panic!("expected Romans 8");
        };
        assert_eq!((reference.book, reference.chapter, reference.verse), (BookId(44), 8, None));
    }

    #[test]
    fn ruc211_reading_tracker_resists_stopword_drift_resets_on_translation_and_disengages() {
        let v16_ref = VerseRef::new(BookId(42), 3, 16);
        let v17_ref = VerseRef::new(BookId(42), 3, 17);
        let kjv16 = "For God so loved the world, that he gave his only begotten Son, that whosoever believeth in him should not perish, but have everlasting life.";
        let web16 = "For God so loved the world, that he gave his one and only Son, that whoever believes in him should not perish, but have eternal life.";
        let kjv17 = "For God sent not his Son into the world to condemn the world; but that the world through him might be saved.";

        let mut tracker = ReadingTracker::new();
        tracker.sync_verses(v16_ref, kjv16, Some(v17_ref), Some(kjv17));

        // Pure stopword commentary must NOT advance cursor or arm the tracker
        for i in 0..5 {
            let ev = tracker.feed("and the that he in him not but have for the", 1.0 + i as f64);
            assert!(matches!(ev, TrackerEvent::Reading { armed: false, .. }), "stopword drift armed tracker: {ev:?}");
            assert_eq!(tracker.progress(), 0.0, "stopwords must not drift cursor");
        }

        // Start reading KJV verse -> advances progress
        let _ = tracker.feed("for god so loved the world that he gave his only begotten son", 10.0);
        assert!(tracker.progress() > 0.35);

        // Translation switch on the same VerseRef resets tracker cleanly
        tracker.sync_verses(v16_ref, web16, Some(v17_ref), Some(kjv17));
        assert_eq!(tracker.progress(), 0.0);
        assert!(!tracker.is_armed());

        // Read midway, then switch to 2 commentary chunks -> disengages so quote matching unlocks
        let _ = tracker.feed("for god so loved the world that he gave his one and only son", 12.0);
        assert!(tracker.progress() > 0.35);
        let _ = tracker.feed("now church let us pause and reflect on this wonderful grace today", 14.0);
        let _ = tracker.feed("remember to greet your neighbor after the benediction this morning", 16.0);
        assert_eq!(tracker.progress(), 0.0, "tracker should disengage after sustained commentary");
        assert!(!tracker.is_armed());
    }

    #[test]
    fn spoken_cardinal_numbered_books_are_not_overwritten_by_bare_book() {
        // "one john three sixteen" must resolve to 1 John 3:16, not John 3:16.
        let Some(SpokenIntent::Reference { reference, .. }) =
            parse_spoken_reference("one john three sixteen", None)
        else {
            panic!("expected 1 John 3:16");
        };
        assert_eq!((reference.book, reference.chapter, reference.verse), (BookId(61), 3, Some(16)));

        // "two corinthians five seventeen" -> 2 Corinthians 5:17.
        let Some(SpokenIntent::Reference { reference, .. }) =
            parse_spoken_reference("two corinthians five seventeen", None)
        else {
            panic!("expected 2 Corinthians 5:17");
        };
        assert_eq!((reference.book, reference.chapter, reference.verse), (BookId(46), 5, Some(17)));

        // Later explicit reference still overrides earlier numbered book: "not 1 John 3, go to John 3:16".
        let Some(SpokenIntent::Reference { reference, .. }) =
            parse_spoken_reference("not one john three go to john three sixteen", None)
        else {
            panic!("expected John 3:16");
        };
        assert_eq!((reference.book, reference.chapter, reference.verse), (BookId(42), 3, Some(16)));

        // Stacked trailing politeness/filler words ("now please") still match nav commands.
        assert_eq!(
            parse_spoken_reference("next verse now please", Some(VerseRef::new(BookId(42), 3, 16))),
            Some(SpokenIntent::NextVerse)
        );
        assert_eq!(
            parse_spoken_reference("go back one verse now please", Some(VerseRef::new(BookId(42), 3, 16))),
            Some(SpokenIntent::PrevVerse)
        );
    }

    #[test]
    fn reading_tracker_preserves_progress_across_repeated_partials() {
        let v16_ref = VerseRef::new(BookId(42), 3, 16);
        let v17_ref = VerseRef::new(BookId(42), 3, 17);
        let kjv16 = "For God so loved the world, that he gave his only begotten Son, that whosoever believeth in him should not perish, but have everlasting life.";
        let kjv17 = "For God sent not his Son into the world to condemn the world; but that the world through him might be saved.";

        let mut tracker = ReadingTracker::new();
        tracker.sync_verses(v16_ref, kjv16, Some(v17_ref), Some(kjv17));

        let _ = tracker.feed("for god so loved the world", 1.0);
        let initial_progress = tracker.progress();
        assert!(initial_progress > 0.2);

        // Repeated identical ASR partials must NOT trigger commentary disengagement.
        for i in 0..4 {
            let _ = tracker.feed("for god so loved the world", 1.5 + i as f64 * 0.5);
            assert_eq!(
                tracker.progress(),
                initial_progress,
                "repeated partial #{i} should preserve reading progress"
            );
        }

        // Slightly revised partial of the already-tracked prefix also preserves progress.
        let _ = tracker.feed("for god so loved the world that he gave his only", 4.0);
        let mid_progress = tracker.progress();
        assert!(mid_progress > initial_progress);
        let _ = tracker.feed("for god so loved the world", 4.5);
        let _ = tracker.feed("for god so loved the world", 5.0);
        assert_eq!(tracker.progress(), mid_progress);

        // Distinct commentary sentences that happen to reuse verse words ("God loved") must
        // still disengage cleanly after 2 chunks so later quote/paraphrase matching works.
        let _ = tracker.feed("because god loved us we must show mercy to our neighbors today", 7.0);
        let _ = tracker.feed("remember god loved the whole world whenever you pray this week", 9.0);
        assert_eq!(
            tracker.progress(),
            0.0,
            "commentary reusing isolated verse words must still disengage ReadingTracker"
        );
    }

    #[test]
    fn ruc216_natural_translation_switching_and_combined_verse_translation() {
        let mat1_3 = Some(VerseRef::new(BookId(39), 1, 3));

        // 1. Natural standalone & triggered translation requests keep current verse via SwitchTranslation.
        for (phrase, expected) in [
            ("give me NLT", "nlt"),
            ("give me the NLT", "nlt"),
            ("give me the New Living Translation", "nlt"),
            ("give me NLT please", "nlt"),
            ("give us NIV now", "niv"),
            ("show me ESV", "esv"),
            ("open NKJV for me", "nkjv"),
            ("go to KJV", "kjv"),
            ("in NLT", "nlt"),
            ("in the New Living Translation please", "nlt"),
            ("put that in CSB", "csb"),
            ("read this in BSB", "bsb"),
            ("read that in the New American Standard Bible please", "nasb"),
            ("NLT", "nlt"),
            ("NLT please", "nlt"),
            ("New Living Translation", "nlt"),
            ("the Message version", "msg"),
            ("give me the good news translation", "gnt"),
            ("give me the passion translation", "tpt"),
            ("switch to the message", "msg"),
            ("switch it to NIV11", "niv11"),
            ("switch it to NIV 1984", "niv84"),
            ("change that to NASB 1995", "nasb1995"),
            ("change that to NASB 2020", "nasb2020"),
            ("give me the Geneva Bible", "gnv"),
            ("in the New Century Version", "ncv"),
        ] {
            assert_eq!(
                parse_spoken_reference(phrase, mat1_3),
                Some(SpokenIntent::SwitchTranslation(expected.into())),
                "expected SwitchTranslation({expected:?}) for {phrase:?}"
            );
        }

        // 2. Combined verse + translation utterances return Reference with `translation: Some(...)`.
        let Some(SpokenIntent::Reference { reference, translation, contextual, .. }) =
            parse_spoken_reference("Matthew 1 verse 3 in NLT", mat1_3)
        else {
            panic!("expected Matthew 1:3 in NLT");
        };
        assert_eq!((reference.book, reference.chapter, reference.verse), (BookId(39), 1, Some(3)));
        assert!(!contextual);
        assert_eq!(translation.as_deref(), Some("nlt"));

        let Some(SpokenIntent::Reference { reference, translation, .. }) =
            parse_spoken_reference("Matthew 1:3 NLT please", mat1_3)
        else {
            panic!("expected Matthew 1:3 NLT please");
        };
        assert_eq!((reference.book, reference.chapter, reference.verse), (BookId(39), 1, Some(3)));
        assert_eq!(translation.as_deref(), Some("nlt"));

        let Some(SpokenIntent::Reference { reference, translation, .. }) =
            parse_spoken_reference("give me NLT Matthew 1 verse 3", mat1_3)
        else {
            panic!("expected give me NLT Matthew 1:3");
        };
        assert_eq!((reference.book, reference.chapter, reference.verse), (BookId(39), 1, Some(3)));
        assert_eq!(translation.as_deref(), Some("nlt"));

        // 3. Contextual verse/chapter + translation applies both instead of dropping the verse.
        let Some(SpokenIntent::Reference { reference, translation, contextual, .. }) =
            parse_spoken_reference("verse 5 in NLT", mat1_3)
        else {
            panic!("expected contextual verse 5 in NLT");
        };
        assert_eq!((reference.book, reference.chapter, reference.verse), (BookId(39), 1, Some(5)));
        assert!(contextual);
        assert_eq!(translation.as_deref(), Some("nlt"));

        let Some(SpokenIntent::Reference { reference, translation, contextual, .. }) =
            parse_spoken_reference("chapter 2 verse 1 in ESV", mat1_3)
        else {
            panic!("expected contextual chapter 2 verse 1 in ESV");
        };
        assert_eq!((reference.book, reference.chapter, reference.verse), (BookId(39), 2, Some(1)));
        assert!(contextual);
        assert_eq!(translation.as_deref(), Some("esv"));

        // 4. Anti-false-positive guards: ambiguous common English words without strong triggers or
        //    explicit version/translation/bible suffixes MUST NOT switch translation.
        for chatter in [
            "give me the message",
            "in the net",
            "cast it in the net",
            "in the web",
            "share the good news",
            "open the good news",
            "the passion of christ",
            "give me passion",
            "read gods word",
            "give me a minute",
            "the message today is faith",
            "he preached in geneva",
            "in the new century",
            "in modern english",
            "from darby",
        ] {
            assert_eq!(
                parse_spoken_reference(chatter, mat1_3),
                None,
                "expected no false translation switch for {chatter:?}"
            );
        }

        // Reference followed by ambiguous common English word keeps translation = None.
        let Some(SpokenIntent::Reference { reference, translation, .. }) =
            parse_spoken_reference("John 3:16 has a great message", mat1_3)
        else {
            panic!("expected John 3:16");
        };
        assert_eq!((reference.book, reference.chapter, reference.verse), (BookId(42), 3, Some(16)));
        assert_eq!(translation, None);
    }
}
