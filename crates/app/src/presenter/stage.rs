//! Pure-Rust Presentation Stage types, themes, and verse resolution across chapter/book boundaries.

use std::sync::Arc;

use bible_core::library::{Chapter, Library};
use bible_core::model::Translation;
use bible_core::{ChapterIdx, VerseRef};
use serde::{Deserialize, Serialize};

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
}

/// Resolved verse snapshot ready for rendering on the GPUI stage or Projector Window.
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
#[derive(Clone)]
#[allow(clippy::large_enum_variant)]
pub enum StageContent {
    Ready { prev: Option<ResolvedVerse>, current: ResolvedVerse, next: Option<ResolvedVerse> },
    Pending { reference_label: String, translation_abbrev: String },
    Error { reference_label: String, message: String },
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
    Some(entries.len() - 1)
}

pub(super) fn library_abbrev(library: &Library, translation_id: &str) -> String {
    library
        .get(translation_id)
        .map(|e| e.meta.abbrev.clone())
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
    let translation_abbrev = if !t.meta.abbrev.is_empty() {
        t.meta.abbrev.clone()
    } else {
        library_abbrev(library, translation_id)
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
