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
    /// Explicit Bible reference announced by the speaker (e.g. "John 3:16", "First Corinthians 13").
    Reference {
        reference: Reference,
        confidence: f32,
        /// Whether this came from a relative phrase ("verse 18") using the active passage.
        contextual: bool,
    },
    /// A quoted Scripture verse detected by matching spoken text against the Bible index.
    Quote {
        verse: VerseRef,
        confidence: f32,
        matched_words: usize,
    },
    /// Explicit navigation phrase ("next verse", "previous verse").
    NextVerse,
    PrevVerse,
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

    // 1. Check explicit short navigation commands first (if near end of utterance).
    if let Some(cmd) = detect_nav_command(&raw_tokens) {
        return Some(cmd);
    }

    // 2. Try matching an explicit Book + Chapter (+ Verse) anywhere in the transcript,
    //    preferring the LAST reference mentioned in the utterance ("not John 3, go to Romans 8:28").
    let mut best_explicit: Option<(usize, Reference, f32)> = None;
    let n = raw_tokens.len();

    for start in 0..n {
        if let Some((book, book_end, book_score)) = match_book_at(&raw_tokens, start) {
            // Check for an ordinal BEFORE the book only if `match_book_at` didn't already consume it
            // (it handles ordinals directly, including "first", "second", "third", "1st", "2nd", "3rd").
            let after = &raw_tokens[book_end..];
            if let Some((reference, num_bonus)) = parse_numbers_for_book(book, after) {
                let conf = (book_score * 0.72 + num_bonus * 0.28).clamp(0.0, 1.0);
                // Prefer later references when confidence is similar; require >= 0.72.
                if conf >= 0.72 {
                    match &best_explicit {
                        Some((_, _, prev_conf)) if conf + 0.08 < *prev_conf => {}
                        _ => best_explicit = Some((start, reference, conf)),
                    }
                }
            }
        }
    }

    if let Some((_, reference, confidence)) = best_explicit {
        return Some(SpokenIntent::Reference { reference, confidence, contextual: false });
    }

    // Also handle "twenty third psalm" / "23rd psalm" / "ninety first psalm".
    if let Some(reference) = parse_ordinal_psalm(&raw_tokens) {
        return Some(SpokenIntent::Reference { reference, confidence: 0.92, contextual: false });
    }

    // 3. Contextual follow-ups relative to the currently projected verse:
    //    "chapter 4 verse 1", "verse 18", "verses 16 to 18".
    if let Some(cur) = current
        && let Some(reference) = parse_contextual(&raw_tokens, cur)
    {
        return Some(SpokenIntent::Reference { reference, confidence: 0.88, contextual: true });
    }

    None
}

fn detect_nav_command(tokens: &[String]) -> Option<SpokenIntent> {
    // Only consider the tail 4 tokens so old words in a rolling buffer don't keep firing.
    let tail = if tokens.len() > 4 { &tokens[tokens.len() - 4..] } else { tokens };
    for win in tail.windows(2) {
        let (a, b) = (win[0].as_str(), win[1].as_str());
        if a == "next" && matches!(b, "verse" | "scripture" | "slide") {
            return Some(SpokenIntent::NextVerse);
        }
        if matches!(a, "previous" | "last" | "prior") && matches!(b, "verse" | "scripture" | "slide") {
            return Some(SpokenIntent::PrevVerse);
        }
    }
    None
}

/// Parses `"the twenty third psalm"` or `"23rd psalm"` (and optional `"verse 4"`).
fn parse_ordinal_psalm(tokens: &[String]) -> Option<Reference> {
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
            let verse = parse_trailing_verse(&tokens[i + 1..]);
            return Some(Reference { book: BookId::PSALMS, chapter: ch as u8, verse, verse_end: None });
        }
    }
    None
}

fn parse_trailing_verse(after: &[String]) -> Option<u8> {
    for i in 0..after.len().min(4) {
        if is_verse_word(&after[i]) {
            let nums = extract_numbers(&after[i + 1..after.len().min(i + 5)], false);
            if let Some(&v) = nums.first()
                && (1..=200).contains(&v)
            {
                return Some(v as u8);
            }
        }
    }
    None
}

fn parse_contextual(tokens: &[String], current: VerseRef) -> Option<Reference> {
    // Check explicit "chapter N [verse M]" first so "chapter 4 verse 1" isn't shadowed by "verse 1".
    for i in (0..tokens.len()).rev() {
        if is_chapter_word(&tokens[i]) {
            let rest = &tokens[i + 1..tokens.len().min(i + 10)];
            if let Some((ch, consumed)) = consume_one_number(rest, current.book == BookId::PSALMS)
                && ch >= 1
                && ch <= current.book.chapters() as u32
            {
                let verse = parse_trailing_verse(&rest[consumed..]);
                return Some(Reference { book: current.book, chapter: ch as u8, verse, verse_end: None });
            }
        }
    }
    for i in (0..tokens.len()).rev() {
        if is_verse_word(&tokens[i]) {
            let rest = &tokens[i + 1..tokens.len().min(i + 8)];
            if let Some((v, consumed)) = consume_one_number(rest, false)
                && (1..=176).contains(&v)
            {
                let mut verse_end = None;
                let after = &rest[consumed..];
                if after.first().is_some_and(|w| matches!(w.as_str(), "to" | "through" | "thru" | "and"))
                    && let Some((ve, _)) = consume_one_number(&after[1..], false)
                    && ve > v
                    && ve <= 176
                {
                    verse_end = Some(ve as u8);
                }
                return Some(Reference {
                    book: current.book,
                    chapter: current.chapter,
                    verse: Some(v as u8),
                    verse_end,
                });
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
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            let lc = ch.to_ascii_lowercase();
            // Split transitions between letters and digits, except ordinals like "1st", "2nd", "3rd", "23rd".
            if !cur.is_empty() {
                let prev_digit = cur.chars().last().is_some_and(|c| c.is_ascii_digit());
                let now_digit = lc.is_ascii_digit();
                if prev_digit != now_digit && !(!now_digit && matches!(lc, 's' | 'n' | 'r' | 't')) {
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
    }
    flush(&mut cur, &mut out);
    out
}

/// Matches a canonical Bible book starting at `tokens[start]`, returning `(BookId, next_idx, score)`.
fn match_book_at(tokens: &[String], start: usize) -> Option<(BookId, usize, f32)> {
    // 1. Check multi-word "song of solomon" / "song of songs" / "songs of solomon".
    if start + 2 < tokens.len()
        && matches!(tokens[start].as_str(), "song" | "songs")
        && tokens[start + 1] == "of"
        && (tokens[start + 2].starts_with("solom")
            || tokens[start + 2].starts_with("salam")
            || matches!(tokens[start + 2].as_str(), "song" | "songs"))
    {
        return Some((BookId(21), start + 3, 1.0));
    }

    // 2. Check optional leading ordinal ("first", "second", "third", "1st", "2nd", "3rd", "1", "2", "3").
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
            return Some((book, name_idx + 1, 1.0));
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

        // Phonetic exact match (handles Nigerian/African/international th->t, ph->f, ps->s, etc.).
        let base_phon = phonetic_code(&base_name);
        if !word_phon.is_empty() && word_phon == base_phon && word.len() >= 4 {
            best = pick_better(best, (book, 0.94));
            continue;
        }

        // Edit-distance fallback for longer book names (len >= 5) to catch ASR typos/accents.
        if word.len() >= 4 && base_name.len() >= 4 {
            let max_dist = match base_name.len() {
                4..=5 => 1,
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

    best.map(|(b, score)| (b, name_idx + 1, score))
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
        "1" | "1st" | "first" | "firs" | "fast" | "i" => Some(1),
        "2" | "2nd" | "second" | "secon" | "sec" | "ii" => Some(2),
        "3" | "3rd" | "third" | "tird" | "thrd" | "iii" => Some(3),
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
            | "come"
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
/// Returns `(Reference, bonus_confidence)`.
fn parse_numbers_for_book(book: BookId, after: &[String]) -> Option<(Reference, f32)> {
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
        let verse_end = parse_verse_end(&window[idx + consumed..], v);
        return Some((Reference { book, chapter: 1, verse: Some(v as u8), verse_end }, 1.0));
    }

    let (first_num, c1) = consume_one_number(&window[idx..], book == BookId::PSALMS)?;
    idx += c1;

    // Single-chapter book with bare number ("Jude 3", "Philemon 6"): treat >1 as verse.
    if book.chapters() == 1 && !explicit_chapter {
        if first_num >= 1 && first_num <= 176 {
            // Check if "1:3" or "1 verse 3".
            if first_num == 1 && idx < window.len() && (window[idx] == ":" || is_verse_word(&window[idx])) {
                idx += 1;
                if let Some((v, c2)) = consume_one_number(&window[idx..], false)
                    && (1..=176).contains(&v)
                {
                    let verse_end = parse_verse_end(&window[idx + c2..], v);
                    return Some((Reference { book, chapter: 1, verse: Some(v as u8), verse_end }, 1.0));
                }
            }
            let verse_end = parse_verse_end(&window[idx..], first_num);
            return Some((Reference { book, chapter: 1, verse: Some(first_num as u8), verse_end }, 0.92));
        }
        return None;
    }

    if first_num < 1 || first_num > book.chapters() as u32 {
        return None;
    }
    let chapter = first_num as u8;

    // Look for optional verse number (after `:`, `"verse"`, `"from verse"`, or directly adjacent).
    let mut verse: Option<u8> = None;
    let mut verse_end: Option<u8> = None;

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

    if let Some((v, c2)) = consume_one_number(&window[idx..], false)
        && (1..=176).contains(&v)
    {
        verse = Some(v as u8);
        idx += c2;
        verse_end = parse_verse_end(&window[idx..], v);
    }

    let bonus = if has_colon || (explicit_chapter && explicit_verse) {
        1.0
    } else if explicit_chapter || explicit_verse || verse.is_some() {
        0.92
    } else {
        0.82
    };

    Some((Reference { book, chapter, verse, verse_end }, bonus))
}

fn parse_verse_end(rest: &[String], start_verse: u32) -> Option<u8> {
    if rest.first().is_some_and(|w| matches!(w.as_str(), "to" | "through" | "thru"))
        && let Some((ve, _)) = consume_one_number(&rest[1..], false)
        && ve > start_verse
        && ve <= 176
    {
        return Some(ve as u8);
    }
    None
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
    // "one twenty one" -> 121 (only when followed by EOF or "verse" or another number).
    if allow_hundreds_shorthand && val0 == 1 {
        if tokens.get(used).is_some_and(|w| matches!(w.as_str(), "oh" | "o" | "zero"))
            && let Some(u) = tokens.get(used + 1).and_then(|w| word_to_units(w))
        {
            return Some((100 + u, used + 2));
        }
        if let Some((rem, c)) = consume_under_100(&tokens[used..])
            && (10..=50).contains(&rem)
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
    /// Furthest matched word index (exclusive) in `current_words`.
    cursor: usize,
    /// Armed once the speaker passes ~70% of the active verse (or nears the end of short verses).
    armed: bool,
    /// Timestamp (seconds) of the last emitted advance, for cooldown hysteresis.
    last_advance_at: f64,
    /// Cooldown duration in seconds to prevent double-skipping on repeated ASR partials.
    cooldown_secs: f64,
}

impl Default for ReadingTracker {
    fn default() -> Self {
        Self {
            current_ref: None,
            current_words: Vec::new(),
            next_ref: None,
            next_words: Vec::new(),
            cursor: 0,
            armed: false,
            last_advance_at: -100.0,
            cooldown_secs: 1.2,
        }
    }
}

impl ReadingTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Updates the tracker with the currently projected verse and the faded next-verse preview.
    /// No-op if `current_ref` and `next_ref` are unchanged.
    pub fn sync_verses(
        &mut self,
        current_ref: VerseRef,
        current_text: &str,
        next_ref: Option<VerseRef>,
        next_text: Option<&str>,
    ) {
        if self.current_ref == Some(current_ref)
            && self.next_ref == next_ref
            && !self.current_words.is_empty()
        {
            return;
        }
        self.current_ref = Some(current_ref);
        self.current_words = to_word_toks(current_text);
        self.next_ref = next_ref;
        self.next_words = next_text.map(to_word_toks).unwrap_or_default();
        self.cursor = 0;
        self.armed = false;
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
        let raw = tokenize_spoken(transcript);
        if raw.is_empty() {
            return TrackerEvent::Reading { progress: self.progress(), armed: self.armed };
        }

        // Explicit voice commands always work (subject to cooldown).
        if now_secs - self.last_advance_at >= self.cooldown_secs {
            if let Some(cmd) = detect_nav_command(&raw) {
                self.last_advance_at = now_secs;
                return match cmd {
                    SpokenIntent::NextVerse => TrackerEvent::AdvanceNext,
                    SpokenIntent::PrevVerse => TrackerEvent::StepPrev,
                    _ => TrackerEvent::Reading { progress: self.progress(), armed: self.armed },
                };
            }
        }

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

        // 1. Advance cursor monotonically through `current_words` using a generous lookahead window
        //    so a misheard or skipped word never stalls the tracker.
        let mut last_matched_spoken_idx: Option<usize> = None;
        for (si, st) in spoken.iter().enumerate() {
            if self.cursor >= self.current_words.len() {
                break;
            }
            let look_end = (self.cursor + 8).min(self.current_words.len());
            if let Some(rel) = self.current_words[self.cursor..look_end]
                .iter()
                .position(|cw| words_fuzzy_equal(&st.word, &st.phon, &cw.word, &cw.phon))
            {
                self.cursor = self.cursor + rel + 1;
                last_matched_spoken_idx = Some(si);
            }
        }

        let len = self.current_words.len();
        let prog = self.progress();
        // Arm once speaker passes 70% of current verse (or 50% for very short verses <= 4 words).
        if (len <= 4 && prog >= 0.5) || prog >= 0.70 || len.saturating_sub(self.cursor) <= 3 {
            self.armed = true;
        }

        // Respect cooldown hysteresis so one chunk doesn't double-skip.
        if now_secs - self.last_advance_at < self.cooldown_secs {
            return TrackerEvent::Reading { progress: prog, armed: self.armed };
        }

        // 2. Check Trigger A: Speaker has started reading the faded next-verse preview!
        if self.armed && !self.next_words.is_empty() {
            // Inspect either the spoken words AFTER the last current-verse match, or the tail 8 words.
            let tail_start =
                last_matched_spoken_idx.map(|i| i + 1).unwrap_or_else(|| spoken.len().saturating_sub(8));
            let tail = if tail_start < spoken.len() {
                &spoken[tail_start..]
            } else {
                &spoken[spoken.len().saturating_sub(6)..]
            };
            if matches_opening_of_next(tail, &self.next_words) {
                self.last_advance_at = now_secs;
                return TrackerEvent::AdvanceNext;
            }
        }

        // 3. Check Trigger B: Speaker cleanly finished the final word(s) of the active verse.
        if self.armed && self.cursor >= len && len >= 2 {
            self.last_advance_at = now_secs;
            return TrackerEvent::AdvanceNext;
        }

        TrackerEvent::Reading { progress: prog, armed: self.armed }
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

/// Checks whether `spoken_tail` contains the opening words of `next_words` (e.g. >= 2 ordered
/// matches within the first 6 words of `next_words`, or 1 exact match if `next_words.len() <= 2`).
fn matches_opening_of_next(spoken_tail: &[WordTok], next_words: &[WordTok]) -> bool {
    if spoken_tail.is_empty() || next_words.is_empty() {
        return false;
    }
    let head = &next_words[..next_words.len().min(6)];
    let need = if next_words.len() <= 2 { 1 } else { 2 };
    let mut matched = 0usize;
    let mut n_idx = 0usize;

    for st in spoken_tail {
        let look = (n_idx + 3).min(head.len());
        if let Some(rel) =
            head[n_idx..look].iter().position(|nw| words_fuzzy_equal(&st.word, &st.phon, &nw.word, &nw.phon))
        {
            matched += 1;
            n_idx = n_idx + rel + 1;
            if matched >= need {
                return true;
            }
            if n_idx >= head.len() {
                break;
            }
        }
    }
    false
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
    fn live_two_verse_tracker_advances_on_clean_verse_completion() {
        let v1_ref = VerseRef::new(BookId(18), 23, 1);
        let v2_ref = VerseRef::new(BookId(18), 23, 2);
        let v1 = "The LORD is my shepherd; I shall not want.";
        let v2 = "He maketh me to lie down in green pastures: he leadeth me beside the still waters.";

        let mut tracker = ReadingTracker::new();
        tracker.sync_verses(v1_ref, v1, Some(v2_ref), Some(v2));

        let e1 = tracker.feed("the lord is my shepard", 1.0);
        assert!(matches!(e1, TrackerEvent::Reading { .. }));

        // Completes final words of verse 1 cleanly -> advances even before starting verse 2.
        let e2 = tracker.feed("i shall not want", 2.5);
        assert_eq!(e2, TrackerEvent::AdvanceNext);
    }
}
