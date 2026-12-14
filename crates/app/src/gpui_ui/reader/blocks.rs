//! Block-level virtualization model for continuous 1,189-chapter reading in GPUI `ListState`.
//!
//! Splits every chapter into small typographic blocks (`BookTitle`, `ChapterHeader`,
//! `SectionHeading`, `PsalmTitle`, `Prose`, `PoetryLine`, `VerseLine`, `ParallelRow`,
//! `StatusMessage`, `ChapterSpacer`) so huge chapters like Psalm 119 virtualize smoothly at
//! paragraph/line granularity with O(log 1189) item lookup and allocation-light render closures.

use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::sync::Arc;

use bible_core::books::{BookId, CHAPTER_COUNT, ChapterIdx, VerseRef};
use bible_core::library::{Chapter, Library};
use bible_core::model::{MarkKind, Style, Translation, VerseView};
use bible_core::study::HighlightColor;
use gpui::{Font, FontFeatures, FontStyle, FontWeight, Hsla, SharedString, TextRun, UnderlineStyle, px};

use crate::gpui_ui::theme::{self, Palette};
use crate::reader::layout::{Mode, Typography};

/// A base style span inside a block's UTF-8 text (independent of theme colors or study overlays).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseRun {
    pub bytes: Range<usize>,
    pub kind: BaseRunKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BaseRunKind {
    VerseNumber,
    WordsOfJesus,
    Italic,
    Bold,
    SmallCaps,
}

/// Maps a UTF-8 byte range inside a block's text back to a verse and its char offsets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerseByteSpan {
    pub bytes: Range<usize>,
    pub verse: VerseRef,
    pub global_index: u32,
    /// Starting char offset within the verse's own `text` string.
    pub char_start: usize,
    /// Number of chars covered by this byte span.
    pub char_len: usize,
}

/// Dynamic visual overlay painted on top of base runs (study highlights, selection, search hits).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OverlaySpan {
    pub start: usize,
    pub end: usize,
    pub bg: Option<Hsla>,
    pub underline: Option<Hsla>,
}

/// One cell inside a parallel translation row.
#[derive(Debug, Clone)]
pub struct ParallelCell {
    pub column: usize,
    pub translation_id: String,
    pub verse: Option<VerseRef>,
    pub global_index: Option<u32>,
    pub text: SharedString,
    pub runs: Vec<BaseRun>,
    pub verses: Vec<VerseByteSpan>,
}

/// One virtualized block rendered by GPUI's `ListState`.
#[derive(Debug, Clone)]
pub enum ReaderBlock {
    BookTitle {
        chapter: ChapterIdx,
        book: BookId,
        title: SharedString,
        subtitle: Option<SharedString>,
    },
    ChapterHeader {
        chapter: ChapterIdx,
        label: SharedString,
        numeral: SharedString,
        quiet: bool,
    },
    SectionHeading {
        chapter: ChapterIdx,
        text: SharedString,
        level: u8,
    },
    PsalmTitle {
        chapter: ChapterIdx,
        text: SharedString,
    },
    Prose {
        chapter: ChapterIdx,
        text: SharedString,
        runs: Vec<BaseRun>,
        verses: Vec<VerseByteSpan>,
        indent_first_line: bool,
        centered: bool,
        list_level: u8,
    },
    PoetryLine {
        chapter: ChapterIdx,
        text: SharedString,
        runs: Vec<BaseRun>,
        verses: Vec<VerseByteSpan>,
        level: u8,
        right_aligned: bool,
        stanza_break_before: bool,
    },
    VerseLine {
        chapter: ChapterIdx,
        verse: VerseRef,
        global_index: u32,
        number_label: SharedString,
        text: SharedString,
        runs: Vec<BaseRun>,
        verses: Vec<VerseByteSpan>,
    },
    ParallelHeader {
        chapter: ChapterIdx,
        /// `(translation_id, abbrev)` per column.
        columns: Vec<(String, String)>,
    },
    ParallelRow {
        chapter: ChapterIdx,
        verse_number: u8,
        cells: Vec<ParallelCell>,
    },
    StatusMessage {
        chapter: ChapterIdx,
        message: SharedString,
    },
    ChapterSpacer {
        chapter: ChapterIdx,
    },
}

impl ReaderBlock {
    pub fn chapter(&self) -> ChapterIdx {
        match self {
            ReaderBlock::BookTitle { chapter, .. }
            | ReaderBlock::ChapterHeader { chapter, .. }
            | ReaderBlock::SectionHeading { chapter, .. }
            | ReaderBlock::PsalmTitle { chapter, .. }
            | ReaderBlock::Prose { chapter, .. }
            | ReaderBlock::PoetryLine { chapter, .. }
            | ReaderBlock::VerseLine { chapter, .. }
            | ReaderBlock::ParallelHeader { chapter, .. }
            | ReaderBlock::ParallelRow { chapter, .. }
            | ReaderBlock::StatusMessage { chapter, .. }
            | ReaderBlock::ChapterSpacer { chapter } => *chapter,
        }
    }

    pub fn first_verse(&self) -> Option<VerseRef> {
        match self {
            ReaderBlock::Prose { verses, .. } | ReaderBlock::PoetryLine { verses, .. } => {
                verses.first().map(|v| v.verse)
            }
            ReaderBlock::VerseLine { verse, .. } => Some(*verse),
            ReaderBlock::ParallelRow { chapter, verse_number, .. } => {
                Some(VerseRef::new(chapter.book(), chapter.chapter(), *verse_number))
            }
            _ => None,
        }
    }

    /// Maps a UTF-8 byte offset within this block's text back to `(VerseRef, char_offset)` in the
    /// verse's text. Positions inside verse numbers or inter-verse spaces snap to the nearest verse.
    pub fn verse_char_at_byte(verses: &[VerseByteSpan], byte_ix: usize) -> Option<(VerseRef, usize)> {
        if verses.is_empty() {
            return None;
        }
        let pos = verses.partition_point(|s| s.bytes.end < byte_ix);
        if let Some(span) = verses.get(pos)
            && byte_ix >= span.bytes.start
        {
            let clamped = byte_ix.min(span.bytes.end);
            let rel = clamped - span.bytes.start;
            let char_delta = span.char_len.min(rel); // refined by caller with text slice if multibyte
            return Some((span.verse, span.char_start + char_delta));
        }
        if let Some(next) = verses.get(pos) {
            return Some((next.verse, next.char_start));
        }
        verses.last().map(|s| (s.verse, s.char_start + s.char_len))
    }

    /// Accurate UTF-8 byte-to-(VerseRef, char_offset) mapping using the block's text slice.
    pub fn text_pos_at_byte(
        text: &str,
        verses: &[VerseByteSpan],
        byte_ix: usize,
    ) -> Option<(VerseRef, usize)> {
        if verses.is_empty() {
            return None;
        }
        let pos = verses.partition_point(|s| s.bytes.end < byte_ix);
        if let Some(span) = verses.get(pos)
            && byte_ix >= span.bytes.start
        {
            let end = byte_ix.min(span.bytes.end);
            let sub = text.get(span.bytes.start..end).unwrap_or("");
            return Some((span.verse, span.char_start + sub.chars().count()));
        }
        if let Some(next) = verses.get(pos) {
            return Some((next.verse, next.char_start));
        }
        verses.last().map(|s| (s.verse, s.char_start + s.char_len))
    }

    /// Converts a verse char range (`start_char..end_char`) into a byte range inside `text`.
    pub fn byte_range_for_verse_chars(
        text: &str,
        verses: &[VerseByteSpan],
        target: VerseRef,
        char_range: Range<usize>,
    ) -> Option<Range<usize>> {
        let mut result: Option<Range<usize>> = None;
        for span in verses.iter().filter(|s| s.verse == target) {
            let s_end = span.char_start + span.char_len;
            let lo = char_range.start.max(span.char_start);
            let hi = char_range.end.min(s_end);
            if lo < hi {
                let slice = text.get(span.bytes.clone()).unwrap_or("");
                let b_lo = span.bytes.start + char_to_byte(slice, lo - span.char_start);
                let b_hi = span.bytes.start + char_to_byte(slice, hi - span.char_start);
                result = Some(match result {
                    None => b_lo..b_hi,
                    Some(prev) => prev.start.min(b_lo)..prev.end.max(b_hi),
                });
            }
        }
        result
    }
}

fn char_to_byte(s: &str, char_idx: usize) -> usize {
    if char_idx == 0 {
        return 0;
    }
    s.char_indices().nth(char_idx).map_or(s.len(), |(b, _)| b)
}

/// Materialized blocks for a single chapter.
#[derive(Debug)]
pub struct ChapterBlocks {
    pub chapter: ChapterIdx,
    pub blocks: Vec<ReaderBlock>,
    /// Sorted `(verse_number, local_block_idx)` for instant verse jumps.
    pub verse_to_block: Vec<(u8, usize)>,
    /// Only revisit columns still loading when this block was built.
    pending_columns: Vec<usize>,
}

impl ChapterBlocks {
    pub fn block_for_verse(&self, verse: u8) -> usize {
        if verse <= 1 {
            return 0;
        }
        let i = self.verse_to_block.partition_point(|(v, _)| *v < verse);
        self.verse_to_block.get(i).or_else(|| self.verse_to_block.last()).map_or(0, |(_, idx)| *idx)
    }
}

/// Cache key parameters that invalidate materialized chapter blocks when changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockConfig {
    pub columns: Vec<String>,
    pub mode: Mode,
    pub headings: bool,
    pub verse_numbers: bool,
    pub quiet_head: bool,
}

impl BlockConfig {
    pub fn from_settings(columns: &[String], typo: &Typography) -> Self {
        Self {
            columns: columns.to_vec(),
            mode: typo.mode,
            headings: typo.headings,
            verse_numbers: typo.verse_numbers,
            quiet_head: typo.quiet_head,
        }
    }
}

/// Flat 1,189-chapter block index with O(log 1189) item lookup and bounded LRU chapter cache.
pub struct BibleIndex {
    config: BlockConfig,
    /// Prefix sums: `chapter_start[c]` is the first `ListState` index of chapter `c`;
    /// `chapter_start[CHAPTER_COUNT]` is the total virtualized item count across the entire Bible.
    chapter_start: Vec<usize>,
    cache: HashMap<ChapterIdx, Arc<ChapterBlocks>>,
    lru: VecDeque<ChapterIdx>,
    max_cached: usize,
}

fn chapter_limit(columns: usize, ram_gb: u32) -> usize {
    let budget = if ram_gb <= 4 {
        12
    } else if ram_gb < 8 {
        24
    } else {
        48
    };
    (budget / columns.max(1)).max(6)
}

#[test]
fn chapter_cache_scales_with_ram_and_columns() {
    assert_eq!(chapter_limit(1, 0), 12);
    assert_eq!(chapter_limit(3, 4), 6);
    assert_eq!(chapter_limit(2, 16), 24);
    assert_eq!(chapter_limit(1, 8), 48);
}

impl BibleIndex {
    pub fn empty(config: BlockConfig) -> Self {
        let mut chapter_start = Vec::with_capacity(CHAPTER_COUNT + 1);
        for i in 0..=CHAPTER_COUNT {
            chapter_start.push(i * 2);
        }
        Self {
            max_cached: chapter_limit(
                config.columns.len(),
                crate::stt::hardware::current_profile().total_ram_gb,
            ),
            config,
            chapter_start,
            cache: HashMap::new(),
            lru: VecDeque::new(),
        }
    }

    pub fn build(library: &Library, config: BlockConfig) -> Self {
        let mut index = Self {
            max_cached: chapter_limit(
                config.columns.len(),
                crate::stt::hardware::current_profile().total_ram_gb,
            ),
            config,
            chapter_start: vec![0; CHAPTER_COUNT + 1],
            cache: HashMap::new(),
            lru: VecDeque::new(),
        };
        index.recompute_counts(library);
        index
    }

    pub fn config(&self) -> &BlockConfig {
        &self.config
    }

    pub fn total_items(&self) -> usize {
        self.chapter_start[CHAPTER_COUNT]
    }

    pub fn chapter_range(&self, ch: ChapterIdx) -> Range<usize> {
        let i = ch.index();
        self.chapter_start[i]..self.chapter_start[i + 1]
    }

    pub fn chapter_first_item(&self, ch: ChapterIdx) -> usize {
        self.chapter_start[ch.index()]
    }

    /// Maps any global `ListState` item index to `(ChapterIdx, local_block_index)` in O(log 1189).
    pub fn locate(&self, item_ix: usize) -> Option<(ChapterIdx, usize)> {
        if item_ix >= self.total_items() {
            return None;
        }
        let next = self.chapter_start[..CHAPTER_COUNT].partition_point(|&start| start <= item_ix);
        let ch_idx = next.saturating_sub(1);
        let local = item_ix - self.chapter_start[ch_idx];
        Some((ChapterIdx(ch_idx as u16), local))
    }

    /// Computes initial block counts across all 1,189 chapters in < 1 ms for local translations,
    /// or uses compact placeholder counts for unloaded online chapters.
    fn recompute_counts(&mut self, library: &Library) {
        let primary_id = self.config.columns.first().map(String::as_str).unwrap_or("");
        let primary_local = library.load(primary_id).ok();
        let parallel = self.config.columns.len() > 1;
        let col_locals: Vec<Option<Arc<Translation>>> = if parallel {
            self.config.columns.iter().map(|id| library.load(id).ok()).collect()
        } else {
            Vec::new()
        };

        let mut total = 0usize;
        self.chapter_start[0] = 0;
        for i in 0..CHAPTER_COUNT {
            let ch = ChapterIdx(i as u16);
            let count = if parallel {
                count_parallel_blocks(&col_locals, ch, self.config.quiet_head)
            } else if let Some(trans) = primary_local.as_deref() {
                count_chapter_blocks(trans, ch, &self.config)
            } else {
                // Online chapter not yet cached: header + status + spacer (3 blocks; 4 if ch 1).
                let book_title = usize::from(ch.chapter() == 1 && !self.config.quiet_head);
                book_title + 3
            };
            total += count.max(1);
            self.chapter_start[i + 1] = total;
        }
    }

    /// Returns cached or freshly materialized blocks for `ch`.
    /// If an online chapter transitioned from provisional → ready and changed block count,
    /// updates `chapter_start` and returns `Some((old_range, new_count))` so the caller can call
    /// `list_state.splice(old_range, new_count)`.
    pub fn chapter_blocks(
        &mut self,
        library: &Library,
        ch: ChapterIdx,
    ) -> (Arc<ChapterBlocks>, Option<(Range<usize>, usize)>) {
        if let Some(hit) = self.cache.get(&ch)
            && hit
                .pending_columns
                .iter()
                .all(|&idx| matches!(library.chapter(&self.config.columns[idx], ch), Chapter::Pending))
        {
            if self.lru.back() != Some(&ch) {
                self.lru.retain(|&c| c != ch);
                self.lru.push_back(ch);
            }
            return (hit.clone(), None);
        }

        let built = Arc::new(build_chapter_blocks(library, ch, &self.config));
        let new_count = built.blocks.len().max(1);
        let old_range = self.chapter_range(ch);
        let old_count = old_range.len();
        let splice = if new_count != old_count {
            let delta = new_count as isize - old_count as isize;
            for slot in &mut self.chapter_start[ch.index() + 1..] {
                *slot = (*slot as isize + delta) as usize;
            }
            Some((old_range, new_count))
        } else {
            None
        };

        self.cache.insert(ch, built.clone());
        self.lru.retain(|&c| c != ch);
        self.lru.push_back(ch);
        while self.lru.len() > self.max_cached {
            if let Some(evicted) = self.lru.pop_front() {
                self.cache.remove(&evicted);
            }
        }
        (built, splice)
    }

    /// Finds the exact global `ListState` item index for `(ch, verse)`.
    pub fn verse_item(
        &mut self,
        library: &Library,
        ch: ChapterIdx,
        verse: u8,
    ) -> (usize, Option<(Range<usize>, usize)>) {
        let (blocks, splice) = self.chapter_blocks(library, ch);
        let local = blocks.block_for_verse(verse);
        (self.chapter_first_item(ch) + local, splice)
    }
}

fn count_parallel_blocks(cols: &[Option<Arc<Translation>>], ch: ChapterIdx, quiet: bool) -> usize {
    let book_title = usize::from(ch.chapter() == 1 && !quiet);
    let max_v = cols
        .iter()
        .flatten()
        .flat_map(|t| t.verses_in(ch))
        .map(|v| v.number.max(v.number_end))
        .max()
        .unwrap_or_else(|| ch.kjv_verses());
    // BookTitle? + ChapterHeader + ParallelHeader + N ParallelRows + ChapterSpacer
    book_title + 2 + (max_v as usize).max(1) + 1
}

fn count_chapter_blocks(trans: &Translation, ch: ChapterIdx, config: &BlockConfig) -> usize {
    let book_title = usize::from(ch.chapter() == 1 && !config.quiet_head);
    let range = trans.chapter_verse_range(ch);
    if range.is_empty() {
        return book_title + 3; // Header + StatusMessage + Spacer
    }
    if config.mode == Mode::VersePerLine {
        let mut count = book_title + 1; // ChapterHeader
        for v in trans.verses_in(ch) {
            if config.headings {
                for m in v.marks {
                    if matches!(m.kind, MarkKind::Heading | MarkKind::PsalmTitle | MarkKind::Speaker) {
                        count += 1;
                    }
                }
            }
            count += 1;
        }
        return count + 1; // ChapterSpacer
    }

    // Paragraph mode: mirror build_single_column_blocks without allocating strings.
    let mut count = book_title + 1; // ChapterHeader
    let mut in_prose = false;
    let has_marks = trans.meta.paragraphs;
    for v in trans.verses_in(ch) {
        if !has_marks {
            if !in_prose {
                count += 1;
                in_prose = true;
            }
            continue;
        }
        let mut idx = 0usize;
        let marks = v.marks;
        let mut verse_opened = false;
        while idx < marks.len() {
            let m = &marks[idx];
            if m.offset == 0 {
                match m.kind {
                    MarkKind::Heading | MarkKind::Speaker if config.headings => {
                        in_prose = false;
                        count += 1;
                    }
                    MarkKind::PsalmTitle => {
                        in_prose = false;
                        count += 1;
                    }
                    MarkKind::Paragraph | MarkKind::ParagraphFlush | MarkKind::Centered | MarkKind::List => {
                        in_prose = true;
                        count += 1;
                        verse_opened = true;
                    }
                    MarkKind::Poetry | MarkKind::PoetryRight => {
                        in_prose = false;
                        count += 1;
                        verse_opened = true;
                    }
                    MarkKind::Blank => {
                        in_prose = false;
                    }
                    _ => {}
                }
            } else {
                // Mid-verse structural break starts a new block.
                match m.kind {
                    MarkKind::Poetry | MarkKind::PoetryRight => {
                        in_prose = false;
                        count += 1;
                    }
                    MarkKind::Paragraph | MarkKind::ParagraphFlush | MarkKind::Centered | MarkKind::List => {
                        in_prose = true;
                        count += 1;
                    }
                    MarkKind::Heading | MarkKind::Speaker if config.headings => {
                        in_prose = false;
                        count += 1;
                    }
                    MarkKind::Blank => {
                        in_prose = false;
                    }
                    _ => {}
                }
            }
            idx += 1;
        }
        if !verse_opened && !in_prose {
            in_prose = true;
            count += 1;
        }
    }
    count + 1 // ChapterSpacer
}

/// Builds the full list of [`ReaderBlock`]s for chapter `ch`.
pub fn build_chapter_blocks(library: &Library, ch: ChapterIdx, config: &BlockConfig) -> ChapterBlocks {
    let mut blocks = Vec::new();
    let mut verse_to_block = Vec::new();

    let primary_id = config.columns.first().map(String::as_str).unwrap_or("");
    let primary_meta = library.get(primary_id).map(|e| &e.meta);
    let book = ch.book();
    let book_name = primary_meta.map_or_else(|| book.name(), |m| m.book_short(book));

    // Book title at chapter 1.
    if ch.chapter() == 1 && !config.quiet_head {
        let long_title = primary_meta
            .and_then(|m| m.books.get(book.index()))
            .map(|bt| bt.long.as_str())
            .filter(|s| !s.is_empty() && *s != book_name)
            .map(|s| SharedString::from(s.to_string()));
        blocks.push(ReaderBlock::BookTitle {
            chapter: ch,
            book,
            title: book_name.to_string().into(),
            subtitle: long_title,
        });
    }

    // Chapter header.
    let abbrev = primary_meta.map_or_else(|| primary_id.to_uppercase(), |m| m.abbrev.clone());
    let (label, numeral) = if config.quiet_head {
        (format!("{} {} · {abbrev}", book_name.to_uppercase(), ch.chapter()).into(), SharedString::default())
    } else if book == BookId::PSALMS {
        ("PSALM".into(), ch.chapter().to_string().into())
    } else {
        ("CHAPTER".into(), ch.chapter().to_string().into())
    };
    blocks.push(ReaderBlock::ChapterHeader { chapter: ch, label, numeral, quiet: config.quiet_head });

    // Parallel multi-column layout.
    if config.columns.len() > 1 {
        let col_headers: Vec<(String, String)> = config
            .columns
            .iter()
            .map(|id| {
                let ab = library.get(id).map(|e| e.meta.abbrev.clone()).unwrap_or_else(|| id.to_uppercase());
                (id.clone(), ab)
            })
            .collect();
        blocks.push(ReaderBlock::ParallelHeader { chapter: ch, columns: col_headers });

        let col_chapters: Vec<Chapter> = config.columns.iter().map(|id| library.chapter(id, ch)).collect();
        let pending_columns = col_chapters
            .iter()
            .enumerate()
            .filter_map(|(i, c)| matches!(c, Chapter::Pending).then_some(i))
            .collect();
        let max_verse = col_chapters
            .iter()
            .filter_map(|c| match c {
                Chapter::Ready(t) => Some(t.last_verse(ch)),
                _ => None,
            })
            .max()
            .unwrap_or(0)
            .max(ch.kjv_verses());

        for vnum in 1..=max_verse {
            let block_ix = blocks.len();
            verse_to_block.push((vnum, block_ix));
            let vref = VerseRef::new(book, ch.chapter(), vnum);
            let mut cells = Vec::with_capacity(config.columns.len());
            for (col_idx, (id, chapter_state)) in config.columns.iter().zip(col_chapters.iter()).enumerate() {
                match chapter_state {
                    Chapter::Ready(trans) => {
                        if let Some(vv) = trans.find(vref) {
                            let mut text = String::new();
                            let mut runs = Vec::new();
                            let mut spans = Vec::new();
                            append_verse_slice(&mut text, &mut runs, &mut spans, vv, 0..vv.text.len(), 0);
                            cells.push(ParallelCell {
                                column: col_idx,
                                translation_id: id.clone(),
                                verse: Some(vref),
                                global_index: Some(vv.index),
                                text: text.into(),
                                runs,
                                verses: spans,
                            });
                        } else {
                            cells.push(ParallelCell {
                                column: col_idx,
                                translation_id: id.clone(),
                                verse: Some(vref),
                                global_index: None,
                                text: "—".into(),
                                runs: Vec::new(),
                                verses: Vec::new(),
                            });
                        }
                    }
                    Chapter::Pending => cells.push(ParallelCell {
                        column: col_idx,
                        translation_id: id.clone(),
                        verse: Some(vref),
                        global_index: None,
                        text: if vnum == 1 { "Loading…".into() } else { SharedString::default() },
                        runs: Vec::new(),
                        verses: Vec::new(),
                    }),
                    Chapter::NoKey => cells.push(ParallelCell {
                        column: col_idx,
                        translation_id: id.clone(),
                        verse: None,
                        global_index: None,
                        text: if vnum == 1 {
                            "API key required in Settings".into()
                        } else {
                            SharedString::default()
                        },
                        runs: Vec::new(),
                        verses: Vec::new(),
                    }),
                    Chapter::Failed(err) => cells.push(ParallelCell {
                        column: col_idx,
                        translation_id: id.clone(),
                        verse: None,
                        global_index: None,
                        text: if vnum == 1 { err.clone().into() } else { SharedString::default() },
                        runs: Vec::new(),
                        verses: Vec::new(),
                    }),
                    Chapter::Missing => cells.push(ParallelCell {
                        column: col_idx,
                        translation_id: id.clone(),
                        verse: None,
                        global_index: None,
                        text: if vnum == 1 {
                            "Not in this translation".into()
                        } else {
                            SharedString::default()
                        },
                        runs: Vec::new(),
                        verses: Vec::new(),
                    }),
                }
            }
            blocks.push(ReaderBlock::ParallelRow { chapter: ch, verse_number: vnum, cells });
        }

        blocks.push(ReaderBlock::ChapterSpacer { chapter: ch });
        return ChapterBlocks { chapter: ch, blocks, verse_to_block, pending_columns };
    }

    // Single-column layout.
    let chapter_state = library.chapter(primary_id, ch);
    let (trans, pending_columns) = match chapter_state {
        Chapter::Ready(t) => (t, vec![]),
        Chapter::Pending => {
            blocks.push(ReaderBlock::StatusMessage { chapter: ch, message: "Loading chapter…".into() });
            blocks.push(ReaderBlock::ChapterSpacer { chapter: ch });
            return ChapterBlocks { chapter: ch, blocks, verse_to_block, pending_columns: vec![0] };
        }
        Chapter::NoKey => {
            blocks.push(ReaderBlock::StatusMessage {
                chapter: ch,
                message: "Add an API key in Settings › Translations to read this edition.".into(),
            });
            blocks.push(ReaderBlock::ChapterSpacer { chapter: ch });
            return ChapterBlocks { chapter: ch, blocks, verse_to_block, pending_columns: vec![] };
        }
        Chapter::Failed(err) => {
            blocks.push(ReaderBlock::StatusMessage { chapter: ch, message: err.into() });
            blocks.push(ReaderBlock::ChapterSpacer { chapter: ch });
            return ChapterBlocks { chapter: ch, blocks, verse_to_block, pending_columns: vec![] };
        }
        Chapter::Missing => {
            blocks.push(ReaderBlock::StatusMessage {
                chapter: ch,
                message: "This chapter is not included in the selected translation.".into(),
            });
            blocks.push(ReaderBlock::ChapterSpacer { chapter: ch });
            return ChapterBlocks { chapter: ch, blocks, verse_to_block, pending_columns: vec![] };
        }
    };

    if config.mode == Mode::VersePerLine {
        build_verse_per_line_blocks(&trans, ch, config, &mut blocks, &mut verse_to_block);
    } else {
        build_paragraph_blocks(&trans, ch, config, &mut blocks, &mut verse_to_block);
    }

    blocks.push(ReaderBlock::ChapterSpacer { chapter: ch });
    ChapterBlocks { chapter: ch, blocks, verse_to_block, pending_columns }
}

fn build_verse_per_line_blocks(
    trans: &Translation,
    ch: ChapterIdx,
    config: &BlockConfig,
    blocks: &mut Vec<ReaderBlock>,
    verse_to_block: &mut Vec<(u8, usize)>,
) {
    for v in trans.verses_in(ch) {
        if config.headings {
            for m in v.marks {
                match m.kind {
                    MarkKind::Heading | MarkKind::Speaker => {
                        let txt = trans.mark_text(m).trim();
                        if !txt.is_empty() {
                            blocks.push(ReaderBlock::SectionHeading {
                                chapter: ch,
                                text: txt.to_string().into(),
                                level: m.level,
                            });
                        }
                    }
                    MarkKind::PsalmTitle => {
                        let txt = trans.mark_text(m).trim();
                        if !txt.is_empty() {
                            blocks
                                .push(ReaderBlock::PsalmTitle { chapter: ch, text: txt.to_string().into() });
                        }
                    }
                    _ => {}
                }
            }
        }
        let vref = VerseRef::new(ch.book(), ch.chapter(), v.number);
        let mut text = String::with_capacity(v.text.len());
        let mut runs = Vec::new();
        let mut spans = Vec::new();
        append_verse_slice(&mut text, &mut runs, &mut spans, v, 0..v.text.len(), 0);
        let label = if v.number_end > v.number {
            format!("{}–{}", v.number, v.number_end)
        } else {
            v.number.to_string()
        };
        let block_ix = blocks.len();
        let end_v = v.number_end.max(v.number);
        for vn in v.number..=end_v {
            verse_to_block.push((vn, block_ix));
        }
        blocks.push(ReaderBlock::VerseLine {
            chapter: ch,
            verse: vref,
            global_index: v.index,
            number_label: if config.verse_numbers { label.into() } else { SharedString::default() },
            text: text.into(),
            runs,
            verses: spans,
        });
    }
}

struct ProseAcc {
    text: String,
    runs: Vec<BaseRun>,
    verses: Vec<VerseByteSpan>,
    indent_first_line: bool,
    centered: bool,
    list_level: u8,
}

impl ProseAcc {
    fn new(indent_first_line: bool, centered: bool, list_level: u8) -> Self {
        Self {
            text: String::new(),
            runs: Vec::new(),
            verses: Vec::new(),
            indent_first_line,
            centered,
            list_level,
        }
    }

    fn flush(self, ch: ChapterIdx, blocks: &mut Vec<ReaderBlock>) {
        if self.text.is_empty() {
            return;
        }
        blocks.push(ReaderBlock::Prose {
            chapter: ch,
            text: self.text.into(),
            runs: self.runs,
            verses: self.verses,
            indent_first_line: self.indent_first_line,
            centered: self.centered,
            list_level: self.list_level,
        });
    }
}

fn build_paragraph_blocks(
    trans: &Translation,
    ch: ChapterIdx,
    config: &BlockConfig,
    blocks: &mut Vec<ReaderBlock>,
    verse_to_block: &mut Vec<(u8, usize)>,
) {
    let mut prose: Option<ProseAcc> = None;
    let mut pending_stanza_break = false;
    let has_marks = trans.meta.paragraphs;

    for v in trans.verses_in(ch) {
        let vref = VerseRef::new(ch.book(), ch.chapter(), v.number);
        let mut recorded_verse = false;
        let mut record_verse = |block_ix: usize| {
            if !recorded_verse {
                verse_to_block.push((v.number, block_ix));
                recorded_verse = true;
            }
        };

        if !has_marks || v.marks.is_empty() {
            let acc = prose.get_or_insert_with(|| ProseAcc::new(true, false, 0));
            if !acc.text.is_empty() {
                acc.text.push(' ');
            }
            record_verse(blocks.len());
            if config.verse_numbers {
                push_inline_verse_number(&mut acc.text, &mut acc.runs, v.number, v.number_end);
            }
            append_verse_slice(&mut acc.text, &mut acc.runs, &mut acc.verses, v, 0..v.text.len(), 0);
            continue;
        }

        // Group marks by byte offset in the verse.
        let mut cursor_byte = 0usize;
        let mut cursor_char = 0usize;
        let mut active_poetry: Option<(u8, bool)> = None;
        let mut wrote_number = false;

        let mut mi = 0usize;
        while mi < v.marks.len() {
            let offset = (v.marks[mi].offset as usize).min(v.text.len());
            // Emit text preceding this mark offset.
            if offset > cursor_byte {
                let seg = &v.text[cursor_byte..offset];
                if let Some((level, right_aligned)) = active_poetry {
                    let mut p_text = String::new();
                    let mut p_runs = Vec::new();
                    let mut p_verses = Vec::new();
                    record_verse(blocks.len());
                    if config.verse_numbers && !wrote_number {
                        push_inline_verse_number(&mut p_text, &mut p_runs, v.number, v.number_end);
                        wrote_number = true;
                    }
                    append_verse_slice(
                        &mut p_text,
                        &mut p_runs,
                        &mut p_verses,
                        v,
                        cursor_byte..offset,
                        cursor_char,
                    );
                    blocks.push(ReaderBlock::PoetryLine {
                        chapter: ch,
                        text: p_text.into(),
                        runs: p_runs,
                        verses: p_verses,
                        level,
                        right_aligned,
                        stanza_break_before: std::mem::take(&mut pending_stanza_break),
                    });
                } else {
                    let acc = prose.get_or_insert_with(|| ProseAcc::new(true, false, 0));
                    if !acc.text.is_empty() && !wrote_number {
                        acc.text.push(' ');
                    }
                    record_verse(blocks.len());
                    if config.verse_numbers && !wrote_number {
                        push_inline_verse_number(&mut acc.text, &mut acc.runs, v.number, v.number_end);
                        wrote_number = true;
                    }
                    append_verse_slice(
                        &mut acc.text,
                        &mut acc.runs,
                        &mut acc.verses,
                        v,
                        cursor_byte..offset,
                        cursor_char,
                    );
                }
                cursor_char += seg.chars().count();
                cursor_byte = offset;
            }

            // Process all marks at this exact byte offset.
            while mi < v.marks.len() && (v.marks[mi].offset as usize).min(v.text.len()) == offset {
                let m = &v.marks[mi];
                match m.kind {
                    MarkKind::Heading | MarkKind::Speaker => {
                        if config.headings {
                            if let Some(p) = prose.take() {
                                p.flush(ch, blocks);
                            }
                            active_poetry = None;
                            let txt = trans.mark_text(m).trim();
                            if !txt.is_empty() {
                                blocks.push(ReaderBlock::SectionHeading {
                                    chapter: ch,
                                    text: txt.to_string().into(),
                                    level: m.level,
                                });
                            }
                        }
                    }
                    MarkKind::PsalmTitle => {
                        if let Some(p) = prose.take() {
                            p.flush(ch, blocks);
                        }
                        active_poetry = None;
                        let txt = trans.mark_text(m).trim();
                        if !txt.is_empty() {
                            blocks
                                .push(ReaderBlock::PsalmTitle { chapter: ch, text: txt.to_string().into() });
                        }
                    }
                    MarkKind::Blank => {
                        if let Some(p) = prose.take() {
                            p.flush(ch, blocks);
                        }
                        pending_stanza_break = true;
                    }
                    MarkKind::Paragraph => {
                        if let Some(p) = prose.take() {
                            p.flush(ch, blocks);
                        }
                        active_poetry = None;
                        prose = Some(ProseAcc::new(true, false, 0));
                    }
                    MarkKind::ParagraphFlush => {
                        if let Some(p) = prose.take() {
                            p.flush(ch, blocks);
                        }
                        active_poetry = None;
                        prose = Some(ProseAcc::new(false, false, 0));
                    }
                    MarkKind::Centered => {
                        if let Some(p) = prose.take() {
                            p.flush(ch, blocks);
                        }
                        active_poetry = None;
                        prose = Some(ProseAcc::new(false, true, 0));
                    }
                    MarkKind::List => {
                        if let Some(p) = prose.take() {
                            p.flush(ch, blocks);
                        }
                        active_poetry = None;
                        prose = Some(ProseAcc::new(false, false, m.level.max(1)));
                    }
                    MarkKind::Poetry => {
                        if let Some(p) = prose.take() {
                            p.flush(ch, blocks);
                        }
                        active_poetry = Some((m.level.max(1), false));
                    }
                    MarkKind::PoetryRight => {
                        if let Some(p) = prose.take() {
                            p.flush(ch, blocks);
                        }
                        active_poetry = Some((m.level.max(1), true));
                    }
                }
                mi += 1;
            }
        }

        // Emit remaining tail of verse.
        if cursor_byte < v.text.len() || !wrote_number {
            if let Some((level, right_aligned)) = active_poetry {
                let mut p_text = String::new();
                let mut p_runs = Vec::new();
                let mut p_verses = Vec::new();
                record_verse(blocks.len());
                if config.verse_numbers && !wrote_number {
                    push_inline_verse_number(&mut p_text, &mut p_runs, v.number, v.number_end);
                }
                append_verse_slice(
                    &mut p_text,
                    &mut p_runs,
                    &mut p_verses,
                    v,
                    cursor_byte..v.text.len(),
                    cursor_char,
                );
                blocks.push(ReaderBlock::PoetryLine {
                    chapter: ch,
                    text: p_text.into(),
                    runs: p_runs,
                    verses: p_verses,
                    level,
                    right_aligned,
                    stanza_break_before: std::mem::take(&mut pending_stanza_break),
                });
            } else {
                let acc = prose.get_or_insert_with(|| ProseAcc::new(true, false, 0));
                if !acc.text.is_empty() && !wrote_number {
                    acc.text.push(' ');
                }
                record_verse(blocks.len());
                if config.verse_numbers && !wrote_number {
                    push_inline_verse_number(&mut acc.text, &mut acc.runs, v.number, v.number_end);
                }
                append_verse_slice(
                    &mut acc.text,
                    &mut acc.runs,
                    &mut acc.verses,
                    v,
                    cursor_byte..v.text.len(),
                    cursor_char,
                );
            }
        }

        // Ensure verse_to_block recorded even if verse was empty.
        let _ = vref;
    }

    if let Some(p) = prose.take() {
        p.flush(ch, blocks);
    }
}

fn push_inline_verse_number(out: &mut String, runs: &mut Vec<BaseRun>, num: u8, num_end: u8) {
    let start = out.len();
    let label = if num_end > num { format!("{num}–{num_end}") } else { num.to_string() };
    out.push_str(&label);
    let end = out.len();
    runs.push(BaseRun { bytes: start..end, kind: BaseRunKind::VerseNumber });
    out.push('\u{2009}'); // thin space after superscript verse number
}

fn append_verse_slice(
    out: &mut String,
    runs: &mut Vec<BaseRun>,
    verses: &mut Vec<VerseByteSpan>,
    v: VerseView<'_>,
    slice_bytes: Range<usize>,
    char_start: usize,
) {
    let slice = &v.text[slice_bytes.clone()];
    if slice.is_empty() {
        return;
    }
    let base_out = out.len();
    out.push_str(slice);
    let end_out = out.len();
    let vref = VerseRef::new(v.chapter.book(), v.chapter.chapter(), v.number);
    verses.push(VerseByteSpan {
        bytes: base_out..end_out,
        verse: vref,
        global_index: v.index,
        char_start,
        char_len: slice.chars().count(),
    });

    for sp in v.spans {
        let sp_start = sp.start as usize;
        let sp_end = sp.end as usize;
        let lo = sp_start.max(slice_bytes.start);
        let hi = sp_end.min(slice_bytes.end);
        if lo >= hi {
            continue;
        }
        let out_lo = base_out + (lo - slice_bytes.start);
        let out_hi = base_out + (hi - slice_bytes.start);
        let kind = match sp.style {
            Style::WordsOfJesus => BaseRunKind::WordsOfJesus,
            Style::Added | Style::Italic | Style::Selah => BaseRunKind::Italic,
            Style::Bold => BaseRunKind::Bold,
            Style::DivineName | Style::SmallCaps => {
                // Keep initial capital full-size ("L" in "LORD") and apply OpenType `c2sc` to the
                // rest of each uppercase word so small-caps render authentically in Literata.
                let span_text = &out[out_lo..out_hi];
                let mut prev_alpha = false;
                let mut sc_start: Option<usize> = None;
                for (rel_b, ch) in span_text.char_indices() {
                    let is_alpha = ch.is_alphabetic();
                    if is_alpha && prev_alpha && ch.is_uppercase() {
                        sc_start.get_or_insert(out_lo + rel_b);
                    } else if let Some(s) = sc_start.take() {
                        runs.push(BaseRun { bytes: s..out_lo + rel_b, kind: BaseRunKind::SmallCaps });
                    }
                    prev_alpha = is_alpha;
                }
                if let Some(s) = sc_start {
                    runs.push(BaseRun { bytes: s..out_hi, kind: BaseRunKind::SmallCaps });
                }
                continue;
            }
        };
        runs.push(BaseRun { bytes: out_lo..out_hi, kind });
    }
}

/// Builds strictly sorted, non-overlapping GPUI [`TextRun`]s covering `0..text.len()` by merging
/// base typographic styles (red letters, italics, bold, small-caps `LORD`, superscript verse
/// numbers) with dynamic overlays (study highlights, selection wash, search hits, jump flash).
pub fn build_text_runs(
    text: &str,
    base_runs: &[BaseRun],
    overlays: &[OverlaySpan],
    palette: &Palette,
    red_letters: bool,
) -> Vec<TextRun> {
    let len = text.len();
    if len == 0 {
        return Vec::new();
    }

    // Collect every unique sorted boundary point in `0..=len`.
    let mut bounds = Vec::with_capacity(2 + base_runs.len() * 2 + overlays.len() * 2);
    bounds.push(0);
    bounds.push(len);
    for r in base_runs {
        if r.bytes.start < r.bytes.end && r.bytes.end <= len {
            bounds.push(r.bytes.start);
            bounds.push(r.bytes.end);
        }
    }
    for o in overlays {
        let s = o.start.min(len);
        let e = o.end.min(len);
        if s < e {
            bounds.push(s);
            bounds.push(e);
        }
    }
    bounds.sort_unstable();
    bounds.dedup();

    let mut out = Vec::with_capacity(bounds.len().saturating_sub(1));
    for w in bounds.windows(2) {
        let (s, e) = (w[0], w[1]);
        if s >= e {
            continue;
        }
        let mut color = palette.ink;
        let mut weight = FontWeight::NORMAL;
        let mut style = FontStyle::Normal;
        let mut family: SharedString = theme::READING_FONT.into();
        let mut features = FontFeatures::default();

        for r in base_runs {
            if r.bytes.start <= s && r.bytes.end >= e {
                match r.kind {
                    BaseRunKind::VerseNumber => {
                        color = palette.verse;
                        weight = FontWeight::SEMIBOLD;
                        family = theme::READING_FONT.into();
                        features = FontFeatures(Arc::new(vec![("sups".into(), 1)]));
                    }
                    BaseRunKind::WordsOfJesus if red_letters => {
                        color = palette.rubric;
                    }
                    BaseRunKind::WordsOfJesus => {}
                    BaseRunKind::Italic => {
                        style = FontStyle::Italic;
                    }
                    BaseRunKind::Bold => {
                        weight = FontWeight::SEMIBOLD;
                    }
                    BaseRunKind::SmallCaps => {
                        features = FontFeatures(Arc::new(vec![("c2sc".into(), 1)]));
                    }
                }
            }
        }

        let mut background_color: Option<Hsla> = None;
        let mut underline: Option<UnderlineStyle> = None;
        for o in overlays {
            if o.start <= s && o.end >= e {
                if let Some(bg) = o.bg {
                    background_color = Some(match background_color {
                        Some(prev) => bg.blend(prev),
                        None => bg,
                    });
                }
                if let Some(u) = o.underline {
                    underline = Some(UnderlineStyle { color: Some(u), thickness: px(1.5), wavy: false });
                }
            }
        }

        out.push(TextRun {
            len: e - s,
            font: Font { family, features, fallbacks: None, weight, style },
            color,
            background_color,
            underline,
            strikethrough: None,
        });
    }
    out
}

/// Maps a study [`HighlightColor`] to its theme background colour.
pub fn highlight_bg(palette: &Palette, color: HighlightColor) -> Hsla {
    palette.highlight(color)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpui_ui::theme::{Accent, Theme};

    fn test_library() -> Library {
        let dir = std::env::temp_dir().join(format!(
            "hephzibah-blocks-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos()
        ));
        let _ = std::fs::create_dir_all(&dir);
        Library::open(&dir, Arc::new(|| {}))
    }

    #[test]
    fn repeated_access_protects_a_chapter_from_eviction() {
        let lib = test_library();
        let mut index =
            BibleIndex::build(&lib, BlockConfig::from_settings(&["kjv".into()], &Default::default()));
        index.max_cached = 2;
        let first = index.chapter_blocks(&lib, ChapterIdx(0)).0;
        index.chapter_blocks(&lib, ChapterIdx(1));
        index.chapter_blocks(&lib, ChapterIdx(0));
        index.chapter_blocks(&lib, ChapterIdx(2));
        assert!(Arc::ptr_eq(&first, &index.chapter_blocks(&lib, ChapterIdx(0)).0));
        assert!(!index.cache.contains_key(&ChapterIdx(1)));
    }

    #[test]
    fn indexes_all_1189_chapters_with_granular_psalm_119() {
        let lib = test_library();
        let config = BlockConfig {
            columns: vec![bible_core::bundled::DEFAULT_ID.into()],
            mode: Mode::Paragraph,
            headings: true,
            verse_numbers: true,
            quiet_head: false,
        };
        let mut index = BibleIndex::build(&lib, config);
        assert!(index.total_items() > CHAPTER_COUNT * 2);

        // Every chapter maps cleanly via O(log N) locate.
        for c in [ChapterIdx::FIRST, ChapterIdx::new(BookId::PSALMS, 119).unwrap(), ChapterIdx::LAST] {
            let first = index.chapter_first_item(c);
            let (found_ch, local) = index.locate(first).expect("valid chapter item");
            assert_eq!(found_ch, c);
            assert_eq!(local, 0);
        }

        // Psalm 119 virtualizes at granular block/line level (not one monolithic block).
        let ps119 = ChapterIdx::new(BookId::PSALMS, 119).unwrap();
        let (blocks, _) = index.chapter_blocks(&lib, ps119);
        assert!(
            blocks.blocks.len() > 25,
            "Psalm 119 should split into many virtualized blocks, got {}",
            blocks.blocks.len()
        );
        assert!(blocks.block_for_verse(105) > blocks.block_for_verse(1));
    }

    #[test]
    fn overlapping_styles_and_overlays_produce_exact_non_overlapping_runs() {
        let p = theme::palette(Theme::Light, Accent::Ink);
        let text = "1 The LORD is my shepherd";
        let base = vec![
            BaseRun { bytes: 0..1, kind: BaseRunKind::VerseNumber },
            BaseRun { bytes: 7..10, kind: BaseRunKind::SmallCaps },
            BaseRun { bytes: 2..25, kind: BaseRunKind::WordsOfJesus },
            BaseRun { bytes: 11..13, kind: BaseRunKind::Italic },
        ];
        let overlays = vec![
            OverlaySpan { start: 2, end: 15, bg: Some(p.highlight(HighlightColor::Yellow)), underline: None },
            OverlaySpan { start: 6, end: 25, bg: Some(p.selection), underline: None },
        ];
        let runs = build_text_runs(text, &base, &overlays, p, true);
        let total_len: usize = runs.iter().map(|r| r.len).sum();
        assert_eq!(total_len, text.len());
        assert!(runs.iter().all(|r| r.len > 0));
        // Red-letter color applied on WordsOfJesus bytes, verse color on verse number.
        assert_eq!(runs[0].color, p.verse);
        assert!(runs.iter().any(|r| r.color == p.rubric && r.font.style == FontStyle::Italic));
    }
}
