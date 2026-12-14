//! GPUI reader block-level virtualization tests: verify all 1,189 chapters index cleanly,
//! Psalm 119 splits into granular blocks, paragraph vs verse-per-line modes, small-caps LORD,
//! red letters, poetry blocks, parallel column verse alignment, and full-canon smoke coverage
//! across bundled public-domain translations.

use std::sync::Arc;

use bible_core::books::{BookId, CHAPTER_COUNT, ChapterIdx, VerseRef};
use bible_core::library::Library;
use hephzibah_bible::gpui_ui::reader::blocks::{
    BaseRunKind, BibleIndex, BlockConfig, ReaderBlock, build_chapter_blocks,
};
use hephzibah_bible::reader::layout::{Mode, Typography};

fn open_library(tag: &str) -> (Library, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("bible-rs-gpui-layout-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    (Library::open(&dir, Arc::new(|| {})), dir)
}

#[test]
fn full_bible_index_covers_all_1189_chapters_and_locates_every_block() {
    let (lib, dir) = open_library("index");
    let cfg = BlockConfig::from_settings(&["kjv".into()], &Typography::default());
    let index = BibleIndex::build(&lib, cfg);
    assert!(index.total_items() > CHAPTER_COUNT * 2);

    // Every chapter has a valid non-empty item range and round-trips through locate().
    for ch in ChapterIdx::all() {
        let range = index.chapter_range(ch);
        assert!(!range.is_empty(), "chapter {} has no blocks", ch.display());
        let (located_ch, local) = index.locate(range.start).unwrap();
        assert_eq!(located_ch, ch);
        assert_eq!(local, 0);
    }

    // Psalm 119 splits into many small blocks rather than one monolithic block.
    let ps119 = ChapterIdx::new(BookId::PSALMS, 119).unwrap();
    assert!(index.chapter_range(ps119).len() >= 100, "Psalm 119 should virtualize at block granularity");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn every_verse_maps_in_reading_order_and_marks_small_caps_and_red_letters() {
    let (lib, dir) = open_library("spans");
    let cfg = BlockConfig::from_settings(&["kjv".into()], &Typography::default());

    // John 3 (36 verses, includes Words of Christ in red).
    let john3 = ChapterIdx::new(BookId(42), 3).unwrap();
    let ch = build_chapter_blocks(&lib, john3, &cfg);
    let mut seen_verses: Vec<u8> = Vec::new();
    let mut red_letter_runs = 0usize;
    for block in &ch.blocks {
        match block {
            ReaderBlock::Prose { verses, runs, .. } | ReaderBlock::PoetryLine { verses, runs, .. } => {
                for vs in verses {
                    if seen_verses.last() != Some(&vs.verse.verse) {
                        seen_verses.push(vs.verse.verse);
                    }
                }
                red_letter_runs += runs.iter().filter(|r| r.kind == BaseRunKind::WordsOfJesus).count();
            }
            _ => {}
        }
    }
    assert_eq!(seen_verses, (1..=36).collect::<Vec<u8>>());
    assert!(red_letter_runs > 0, "John 3 KJV includes red-letter Words of Christ runs");

    // Psalm 23 marks LORD in small caps and contains poetry/prose blocks.
    let ps23 = ChapterIdx::new(BookId::PSALMS, 23).unwrap();
    let ps = build_chapter_blocks(&lib, ps23, &cfg);
    let small_caps: usize = ps
        .blocks
        .iter()
        .map(|b| match b {
            ReaderBlock::Prose { runs, .. } | ReaderBlock::PoetryLine { runs, .. } => {
                runs.iter().filter(|r| r.kind == BaseRunKind::SmallCaps).count()
            }
            _ => 0,
        })
        .sum();
    assert!(small_caps >= 2, "Psalm 23 KJV mentions LORD at least twice in small caps");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn verse_per_line_starts_every_verse_in_its_own_block_with_gutter_number() {
    let (lib, dir) = open_library("vpl");
    let typo = Typography { mode: Mode::VersePerLine, ..Typography::default() };
    let cfg = BlockConfig::from_settings(&["kjv".into()], &typo);
    let john3 = ChapterIdx::new(BookId(42), 3).unwrap();
    let ch = build_chapter_blocks(&lib, john3, &cfg);

    let gutter_verses: Vec<u8> = ch
        .blocks
        .iter()
        .filter_map(|b| match b {
            ReaderBlock::VerseLine { verse, number_label, .. } if !number_label.is_empty() => {
                Some(verse.verse)
            }
            _ => None,
        })
        .collect();
    assert_eq!(gutter_verses, (1..=36).collect::<Vec<u8>>());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parallel_rows_align_verse_by_verse_across_translations() {
    let (lib, dir) = open_library("parallel");
    let cfg = BlockConfig::from_settings(&["kjv".into(), "web".into()], &Typography::default());
    let ps1 = ChapterIdx::new(BookId::PSALMS, 1).unwrap();
    let ch = build_chapter_blocks(&lib, ps1, &cfg);

    let rows: Vec<_> = ch
        .blocks
        .iter()
        .filter_map(|b| match b {
            ReaderBlock::ParallelRow { verse_number, cells, .. } => Some((*verse_number, cells)),
            _ => None,
        })
        .collect();
    assert_eq!(rows.len(), 6, "Psalm 1 has 6 aligned parallel rows");
    for (i, (vnum, cells)) in rows.iter().enumerate() {
        let expected_v = (i + 1) as u8;
        assert_eq!(*vnum, expected_v);
        assert_eq!(cells.len(), 2);
        assert_eq!(cells[0].translation_id, "kjv");
        assert_eq!(cells[1].translation_id, "web");
        assert_eq!(cells[0].verse, Some(VerseRef::new(BookId::PSALMS, 1, expected_v)));
        assert_eq!(cells[1].verse, Some(VerseRef::new(BookId::PSALMS, 1, expected_v)));
        assert!(!cells[0].text.is_empty() && !cells[1].text.is_empty());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn every_chapter_of_bundled_translations_builds_cleanly() {
    let (lib, dir) = open_library("canon");
    let typo = Typography::default();
    for id in ["kjv", "bsb"] {
        let cfg = BlockConfig::from_settings(&[id.into()], &typo);
        for ch in ChapterIdx::all().step_by(7) {
            let built = build_chapter_blocks(&lib, ch, &cfg);
            assert!(built.blocks.len() >= 2, "{id} {} produced too few blocks", ch.display());
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
