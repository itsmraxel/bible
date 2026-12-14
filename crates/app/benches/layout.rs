//! Benchmarks GPUI block indexing (`BibleIndex::build` across all 1,189 chapters) and
//! per-chapter block materialization (`build_chapter_blocks`) including Psalm 119.

use std::hint::black_box;
use std::sync::Arc;

use bible_core::books::{BookId, ChapterIdx};
use bible_core::library::Library;
use criterion::{Criterion, criterion_group, criterion_main};
use hephzibah_bible::gpui_ui::reader::blocks::{BibleIndex, BlockConfig, build_chapter_blocks};
use hephzibah_bible::reader::layout::Typography;

fn bench_index_and_blocks(c: &mut Criterion) {
    let dir = std::env::temp_dir().join(format!("bible-rs-bench-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let lib = Library::open(&dir, Arc::new(|| {}));
    let typo = Typography::default();
    let cfg = BlockConfig::from_settings(&["kjv".to_string()], &typo);

    c.bench_function("gpui_bible_index_build_kjv_1189_chapters", |b| {
        b.iter(|| {
            let idx = BibleIndex::build(black_box(&lib), black_box(cfg.clone()));
            black_box(idx.total_items())
        });
    });

    let psalm_119 = ChapterIdx::new(BookId::PSALMS, 119).unwrap();
    c.bench_function("gpui_build_chapter_blocks_psalm_119", |b| {
        b.iter(|| {
            let blocks = build_chapter_blocks(black_box(&lib), black_box(psalm_119), black_box(&cfg));
            black_box(blocks.blocks.len())
        });
    });

    let parallel_cfg =
        BlockConfig::from_settings(&["kjv".to_string(), "web".to_string()], &typo);
    c.bench_function("gpui_build_chapter_blocks_parallel_psalm_119", |b| {
        b.iter(|| {
            let blocks =
                build_chapter_blocks(black_box(&lib), black_box(psalm_119), black_box(&parallel_cfg));
            black_box(blocks.blocks.len())
        });
    });

    let _ = std::fs::remove_dir_all(&dir);
}

criterion_group!(benches, bench_index_and_blocks);
criterion_main!(benches);
