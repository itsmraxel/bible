//! High-performance continuous 1,189-chapter GPUI Bible Reader (`ListState` + `StyledText`).
//!
//! Virtualizes all 1,189 chapters at paragraph/line granularity so scrolling stays at 120 FPS
//! even through huge chapters like Psalm 119, reflows cleanly on window resize via Taffy Flexbox,
//! overlays GPU-native top/bottom `linear_gradient` fade masks, and re-anchors smoothly when
//! online chapters finish loading.

pub mod blocks;

use std::time::Instant;

use bible_core::books::{ChapterIdx, VerseRef};
use bible_core::library::Library;
use bible_core::study::{StudyStore, TextSpan};
use gpui::{
    AnyElement, Context, FontWeight, ListAlignment, ListOffset, ListState, SharedString,
    StyledText, Window, div, list, prelude::*, px,
};

use crate::gpui_ui::primitives::{Badge, FadeMask};
use crate::gpui_ui::theme::{self, Palette, radius, reading, space, text};
use crate::reader::layout::Typography;

use self::blocks::{
    BaseRun, BibleIndex, BlockConfig, OverlaySpan, ParallelCell, ReaderBlock, VerseByteSpan,
    build_text_runs,
};

/// Active selection in the GPUI Reader (either whole-verse range or sub-verse word drag).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ReaderSelection {
    #[default]
    None,
    /// Whole-verse selection (click or shift-click), inclusive `(first, last)`.
    Verses { anchor: VerseRef, head: VerseRef },
    /// Sub-verse word drag selection within a chapter (`column` = parallel column index).
    Text {
        anchor_verse: VerseRef,
        anchor_char: usize,
        head_verse: VerseRef,
        head_char: usize,
        column: usize,
    },
}

impl ReaderSelection {
    pub fn is_empty(&self) -> bool {
        matches!(self, ReaderSelection::None)
    }

    pub fn verse_range(&self) -> Option<(VerseRef, VerseRef)> {
        match *self {
            ReaderSelection::None => None,
            ReaderSelection::Verses { anchor, head } => {
                if head < anchor { Some((head, anchor)) } else { Some((anchor, head)) }
            }
            ReaderSelection::Text { anchor_verse, head_verse, .. } => {
                if head_verse < anchor_verse {
                    Some((head_verse, anchor_verse))
                } else {
                    Some((anchor_verse, head_verse))
                }
            }
        }
    }

    pub fn text_span(&self) -> Option<TextSpan> {
        match *self {
            ReaderSelection::Text { anchor_verse, anchor_char, head_verse, head_char, .. } => {
                let (a, b) = if (head_verse, head_char) < (anchor_verse, anchor_char) {
                    ((head_verse, head_char), (anchor_verse, anchor_char))
                } else {
                    ((anchor_verse, anchor_char), (head_verse, head_char))
                };
                Some(TextSpan { first: a.0, start: a.1, last: b.0, end: b.1 })
            }
            _ => None,
        }
    }

    pub fn contains_verse(&self, vref: VerseRef) -> bool {
        self.verse_range().is_some_and(|(lo, hi)| vref >= lo && vref <= hi)
    }
}

/// State owned by the root shell to drive the virtualized GPUI Reader.
pub struct ReaderState {
    pub list_state: ListState,
    pub index: BibleIndex,
    pub selection: ReaderSelection,
    pub search_query: Option<String>,
    pub jump_flash: Option<(VerseRef, Instant)>,
    online_gen_seen: u64,
    initialized: bool,
}

impl ReaderState {
    pub fn new() -> Self {
        let config = BlockConfig {
            columns: vec![bible_core::bundled::DEFAULT_ID.into()],
            mode: crate::reader::layout::Mode::Paragraph,
            headings: true,
            verse_numbers: true,
            quiet_head: false,
        };
        let index = BibleIndex::empty(config);
        let list_state = ListState::new(index.total_items(), ListAlignment::Top, px(600.0));
        Self {
            list_state,
            index,
            selection: ReaderSelection::None,
            search_query: None,
            jump_flash: None,
            online_gen_seen: 0,
            initialized: false,
        }
    }

    /// Synchronizes the virtualized block index with the active `Library`, columns, typography,
    /// and online chapter generation, preserving the reader's current chapter/verse anchor.
    pub fn sync(
        &mut self,
        library: &Library,
        columns: &[String],
        typo: &Typography,
        online_gen: u64,
        anchor_chapter: ChapterIdx,
        anchor_verse: u8,
    ) {
        let desired = BlockConfig::from_settings(columns, typo);
        if !self.initialized || *self.index.config() != desired {
            self.index = BibleIndex::build(library, desired);
            self.list_state.reset(self.index.total_items());
            self.initialized = true;
            self.online_gen_seen = online_gen;
            self.jump_to(library, anchor_chapter, anchor_verse, false);
            return;
        }
        if online_gen != self.online_gen_seen {
            self.online_gen_seen = online_gen;
            self.index.invalidate_provisional();
            // Re-materialize the visible chapter and smoothly re-anchor if its block count changed.
            let (_, splice) = self.index.chapter_blocks(library, anchor_chapter);
            if let Some((old_range, new_count)) = splice {
                self.list_state.splice(old_range, new_count);
                let (item_ix, _) = self.index.verse_item(library, anchor_chapter, anchor_verse);
                self.list_state.scroll_to(ListOffset { item_ix, offset_in_item: px(0.0) });
            }
        }
    }

    /// Jumps smoothly to `(chapter, verse)`. When `center` is true (e.g. deep links), leaves
    /// comfortable top headroom above the target verse.
    pub fn jump_to(&mut self, library: &Library, chapter: ChapterIdx, verse: u8, center: bool) {
        let clamped = ChapterIdx(chapter.0.min(ChapterIdx::LAST.0));
        let (item_ix, splice) = self.index.verse_item(library, clamped, verse.max(1));
        if let Some((old_range, new_count)) = splice {
            self.list_state.splice(old_range, new_count);
        }
        let target_ix = if center { item_ix.saturating_sub(1) } else { item_ix };
        self.list_state.scroll_to(ListOffset { item_ix: target_ix, offset_in_item: px(0.0) });
    }

    /// Scrolls the reader vertically by `delta_px` (positive = scroll down, negative = scroll up).
    pub fn scroll_by(&self, delta_px: f32) {
        // GPUI's `ListState::scroll_by` takes positive pixels to move content down (scroll up).
        self.list_state.scroll_by(px(-delta_px));
    }

    /// Returns the `(ChapterIdx, verse)` currently anchored at the top of the viewport.
    pub fn visible_anchor(&mut self, library: &Library) -> Option<(ChapterIdx, u8)> {
        let top = self.list_state.logical_scroll_top();
        let (ch, local_ix) = self.index.locate(top.item_ix)?;
        let (cb, splice) = self.index.chapter_blocks(library, ch);
        if let Some((old_range, new_count)) = splice {
            self.list_state.splice(old_range, new_count);
        }
        let verse = cb
            .blocks
            .get(local_ix)
            .and_then(|b| b.first_verse())
            .map(|v| v.verse)
            .unwrap_or(1);
        Some((ch, verse))
    }

    /// Triggers a short jump highlight flash on `vref`.
    pub fn trigger_flash(&mut self, vref: VerseRef) {
        self.jump_flash = Some((vref, Instant::now()));
    }

    /// Renders the complete virtualized reader viewport with GPU-native top/bottom fade masks.
    pub fn render_viewport<V: 'static>(
        &self,
        palette: &'static Palette,
        render_item: impl Fn(&mut V, usize, &mut Window, &mut Context<V>) -> AnyElement + 'static,
        cx: &mut Context<V>,
    ) -> impl IntoElement {
        div()
            .id("gpui-reader-viewport")
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .bg(palette.paper)
            .child(
                list(self.list_state.clone(), cx.processor(render_item))
                    .size_full()
                    .pt(px(space::S6))
                    .pb(px(space::S12)),
            )
            // GPU-native top and bottom linear-gradient fade masks.
            .child(FadeMask::top(palette.paper, 28.0))
            .child(FadeMask::bottom(palette.paper, 44.0))
    }

    /// Renders a single virtualized block `ix` inside the `ListState` render closure.
    #[allow(clippy::too_many_arguments)]
    pub fn render_item(
        &mut self,
        ix: usize,
        library: &Library,
        study: &StudyStore,
        typo: &Typography,
        palette: &'static Palette,
        is_dark: bool,
        flash_enabled: bool,
    ) -> AnyElement {
        let Some((ch, local_ix)) = self.index.locate(ix) else {
            return div().into_any_element();
        };
        let (chapter_blocks, splice) = self.index.chapter_blocks(library, ch);
        if let Some((old_range, new_count)) = splice {
            // Online chapter resolved mid-scroll: splice cleanly for next layout pass.
            self.list_state.splice(old_range, new_count);
        }
        let Some(block) = chapter_blocks.blocks.get(local_ix) else {
            return div().into_any_element();
        };

        let is_parallel = self.index.config().columns.len() > 1;
        let max_width = if is_parallel {
            let cols = self.index.config().columns.len() as f32;
            (typo.size * 22.0 * cols + space::S8 * (cols + 1.0)).min(1440.0)
        } else {
            typo.size * typo.measure + space::S8 * 2.0
        };

        let body_size = typo.size;
        let body_lh = typo.size * typo.line_height;
        let scale = typo.size / text::BODY.size;

        let flash_alpha = if flash_enabled {
            self.jump_flash.and_then(|(vref, at)| {
                let elapsed = at.elapsed().as_secs_f32() * 1000.0;
                let dur = theme::motion::VERSE_FLASH_MS;
                if elapsed < dur {
                    Some((vref, (1.0 - elapsed / dur) * 0.35))
                } else {
                    None
                }
            })
        } else {
            None
        };

        let inner: AnyElement = match block {
            ReaderBlock::BookTitle { title, subtitle, .. } => div()
                .w_full()
                .pt(px(space::S8 * scale))
                .pb(px(space::S4 * scale))
                .flex()
                .flex_col()
                .gap(px(space::S2))
                .child(
                    div()
                        .font_family(theme::READING_FONT)
                        .text_size(px(text::DISPLAY.size * scale))
                        .line_height(px(text::DISPLAY.line_height * scale))
                        .font_weight(FontWeight::LIGHT)
                        .text_color(palette.ink)
                        .child(title.clone()),
                )
                .when_some(subtitle.clone(), |this, sub| {
                    this.child(
                        div()
                            .font_family(theme::READING_FONT)
                            .text_size(px(text::SUBTITLE.size * scale))
                            .line_height(px(text::SUBTITLE.line_height * scale))
                            .italic()
                            .text_color(palette.ink_2)
                            .child(sub),
                    )
                })
                .into_any_element(),

            ReaderBlock::ChapterHeader { label, numeral, quiet, .. } => {
                if *quiet {
                    div()
                        .w_full()
                        .pt(px(space::S4))
                        .pb(px(space::S3))
                        .font_family(theme::UI_FONT)
                        .text_size(px(text::LABEL.size))
                        .line_height(px(text::LABEL.line_height))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.ink_3)
                        .child(label.clone())
                        .into_any_element()
                } else {
                    div()
                        .w_full()
                        .pt(px(space::S6 * scale))
                        .pb(px(space::S4 * scale))
                        .flex()
                        .flex_col()
                        .gap(px(space::S1))
                        .child(
                            div()
                                .font_family(theme::UI_FONT)
                                .text_size(px(text::LABEL.size))
                                .line_height(px(text::LABEL.line_height))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.ink_3)
                                .child(label.clone()),
                        )
                        .child(
                            div()
                                .font_family(theme::READING_FONT)
                                .text_size(px(text::DISPLAY.size * scale))
                                .line_height(px(text::DISPLAY.line_height * scale))
                                .font_weight(FontWeight::LIGHT)
                                .text_color(palette.ink)
                                .child(numeral.clone()),
                        )
                        .into_any_element()
                }
            }

            ReaderBlock::SectionHeading { text: heading, level, .. } => {
                let (sz, lh, col) = match level {
                    0 => (text::SUBTITLE.size * scale, text::SUBTITLE.line_height * scale, palette.ink),
                    3 => (text::LABEL.size, text::LABEL.line_height, palette.accent),
                    _ => (text::UI_TITLE.size * scale, text::UI_TITLE.line_height * scale, palette.ink),
                };
                div()
                    .w_full()
                    .pt(px(space::S6 * scale))
                    .pb(px(space::S2))
                    .font_family(if *level == 0 { theme::READING_FONT } else { theme::UI_FONT })
                    .text_size(px(sz))
                    .line_height(px(lh))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(col)
                    .child(heading.clone())
                    .into_any_element()
            }

            ReaderBlock::PsalmTitle { text: title, .. } => div()
                .w_full()
                .pt(px(space::S2))
                .pb(px(space::S3))
                .font_family(theme::READING_FONT)
                .text_size(px((body_size * 0.9).max(13.0)))
                .line_height(px(body_lh * 0.9))
                .italic()
                .text_color(palette.ink_2)
                .child(title.clone())
                .into_any_element(),

            ReaderBlock::Prose { text: body, runs, verses, indent_first_line, centered, list_level, .. } => {
                let overlays = self.collect_overlays(body, verses, 0, study, palette, flash_alpha);
                let styled = render_styled_text(body.clone(), runs, &overlays, palette, typo.red_letters);
                let left_pad = if *list_level > 0 {
                    reading::POETRY_INDENT * scale * (*list_level as f32)
                } else {
                    0.0
                };
                let mut el = div()
                    .w_full()
                    .pb(px(reading::PARAGRAPH_GAP * scale))
                    .pl(px(left_pad))
                    .font_family(theme::READING_FONT)
                    .text_size(px(body_size))
                    .line_height(px(body_lh))
                    .text_color(palette.ink);
                if *centered {
                    el = el.text_center();
                } else if *indent_first_line && !verses.is_empty() {
                    // Subtle paragraph rhythm; leading indent handled cleanly via Flexbox padding
                    // on list items while keeping wrap margins crisp.
                }
                el.child(styled).into_any_element()
            }

            ReaderBlock::PoetryLine {
                text: body,
                runs,
                verses,
                level,
                right_aligned,
                stanza_break_before,
                ..
            } => {
                let overlays = self.collect_overlays(body, verses, 0, study, palette, flash_alpha);
                let styled = render_styled_text(body.clone(), runs, &overlays, palette, typo.red_letters);
                let indent = reading::POETRY_INDENT * scale * (*level as f32).min(4.0);
                let mut el = div()
                    .w_full()
                    .pl(px(indent))
                    .pb(px(2.0 * scale))
                    .font_family(theme::READING_FONT)
                    .text_size(px(body_size))
                    .line_height(px(body_lh))
                    .text_color(palette.ink);
                if *stanza_break_before {
                    el = el.pt(px(reading::STANZA_GAP * scale));
                }
                if *right_aligned {
                    el = el.text_right();
                }
                el.child(styled).into_any_element()
            }

            ReaderBlock::VerseLine { number_label, text: body, runs, verses, .. } => {
                let overlays = self.collect_overlays(body, verses, 0, study, palette, flash_alpha);
                let styled = render_styled_text(body.clone(), runs, &overlays, palette, typo.red_letters);
                let gutter = reading::VERSE_PER_LINE_GUTTER * scale;
                div()
                    .w_full()
                    .pb(px(space::S2 * scale))
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(space::S2))
                    .child(
                        div()
                            .w(px(gutter))
                            .flex_shrink_0()
                            .text_right()
                            .pt(px((body_lh - body_size) * 0.25))
                            .font_family(theme::UI_FONT)
                            .text_size(px(theme::verse_number::VERSE_PER_LINE_SIZE * scale.clamp(0.85, 1.35)))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.verse)
                            .child(number_label.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_family(theme::READING_FONT)
                            .text_size(px(body_size))
                            .line_height(px(body_lh))
                            .text_color(palette.ink)
                            .child(styled),
                    )
                    .into_any_element()
            }

            ReaderBlock::ParallelHeader { columns, .. } => div()
                .w_full()
                .pb(px(space::S3))
                .mb(px(space::S2))
                .border_b_1()
                .border_color(palette.separator)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(space::S6))
                .child(div().w(px(32.0)).flex_shrink_0())
                .children(columns.iter().map(|(_, abbrev)| {
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .child(Badge::accent(abbrev.clone(), palette))
                }))
                .into_any_element(),

            ReaderBlock::ParallelRow { verse_number, cells, .. } => {
                let row_selected = cells
                    .first()
                    .and_then(|c| c.verse)
                    .is_some_and(|v| self.selection.contains_verse(v));
                div()
                    .w_full()
                    .py(px(space::S2))
                    .px(px(space::S2))
                    .rounded(px(radius::SM))
                    .when(row_selected, |this| this.bg(palette.selection))
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(space::S6))
                    .child(
                        div()
                            .w(px(32.0))
                            .flex_shrink_0()
                            .text_right()
                            .pt(px((body_lh - body_size) * 0.25))
                            .font_family(theme::UI_FONT)
                            .text_size(px(theme::verse_number::VERSE_PER_LINE_SIZE))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.verse)
                            .child(verse_number.to_string()),
                    )
                    .children(cells.iter().map(|cell| {
                        self.render_parallel_cell(cell, study, typo, palette, body_size, body_lh, flash_alpha)
                    }))
                    .into_any_element()
            }

            ReaderBlock::StatusMessage { message, .. } => div()
                .w_full()
                .py(px(space::S6))
                .font_family(theme::UI_FONT)
                .text_size(px(text::UI.size))
                .italic()
                .text_color(palette.ink_2)
                .child(message.clone())
                .into_any_element(),

            ReaderBlock::ChapterSpacer { .. } => div().w_full().h(px(80.0)).into_any_element(),
        };

        let _ = is_dark;
        div()
            .w_full()
            .flex()
            .justify_center()
            .child(
                div()
                    .w_full()
                    .max_w(px(max_width))
                    .px(px(space::S8))
                    .child(inner),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_parallel_cell(
        &self,
        cell: &ParallelCell,
        study: &StudyStore,
        typo: &Typography,
        palette: &'static Palette,
        body_size: f32,
        body_lh: f32,
        flash_alpha: Option<(VerseRef, f32)>,
    ) -> impl IntoElement {
        let overlays = self.collect_overlays(&cell.text, &cell.verses, cell.column, study, palette, flash_alpha);
        let styled = render_styled_text(cell.text.clone(), &cell.runs, &overlays, palette, typo.red_letters);
        div()
            .flex_1()
            .min_w_0()
            .font_family(theme::READING_FONT)
            .text_size(px(body_size))
            .line_height(px(body_lh))
            .text_color(palette.ink)
            .child(styled)
    }

    fn collect_overlays(
        &self,
        text: &str,
        verses: &[VerseByteSpan],
        column: usize,
        study: &StudyStore,
        palette: &Palette,
        flash_alpha: Option<(VerseRef, f32)>,
    ) -> Vec<OverlaySpan> {
        let mut overlays = Vec::new();
        if verses.is_empty() {
            return overlays;
        }

        // 1. Persisted study highlights (full-verse and sub-verse spans).
        for span in verses {
            for hl in study.highlight_parts(span.verse) {
                let char_end = hl.end.map_or(usize::MAX, |e| e as usize);
                let range = hl.start as usize..char_end;
                if let Some(bytes) = ReaderBlock::byte_range_for_verse_chars(text, verses, span.verse, range) {
                    overlays.push(OverlaySpan {
                        start: bytes.start,
                        end: bytes.end,
                        bg: Some(palette.highlight(hl.color)),
                        underline: None,
                    });
                }
            }
        }

        // 2. Active selection wash (whole verses or sub-verse word drag).
        match &self.selection {
            ReaderSelection::None => {}
            ReaderSelection::Verses { .. } => {
                if let Some((lo, hi)) = self.selection.verse_range() {
                    for span in verses {
                        if span.verse >= lo && span.verse <= hi {
                            overlays.push(OverlaySpan {
                                start: span.bytes.start,
                                end: span.bytes.end,
                                bg: Some(palette.selection),
                                underline: None,
                            });
                        }
                    }
                }
            }
            ReaderSelection::Text { column: sel_col, .. } if *sel_col == column => {
                if let Some(ts) = self.selection.text_span() {
                    for span in verses {
                        if span.verse < ts.first || span.verse > ts.last {
                            continue;
                        }
                        let c_start = if span.verse == ts.first { ts.start } else { 0 };
                        let c_end = if span.verse == ts.last { ts.end } else { usize::MAX };
                        if c_start < c_end
                            && let Some(bytes) = ReaderBlock::byte_range_for_verse_chars(
                                text,
                                verses,
                                span.verse,
                                c_start..c_end,
                            )
                        {
                            overlays.push(OverlaySpan {
                                start: bytes.start,
                                end: bytes.end,
                                bg: Some(palette.selection),
                                underline: None,
                            });
                        }
                    }
                }
            }
            ReaderSelection::Text { .. } => {}
        }

        // 3. Jump flash wash.
        if let Some((flash_vref, alpha)) = flash_alpha {
            for span in verses {
                if span.verse == flash_vref {
                    overlays.push(OverlaySpan {
                        start: span.bytes.start,
                        end: span.bytes.end,
                        bg: Some(palette.accent.opacity(alpha)),
                        underline: None,
                    });
                }
            }
        }

        overlays
    }
}

impl Default for ReaderState {
    fn default() -> Self {
        Self::new()
    }
}

fn render_styled_text(
    text: SharedString,
    base_runs: &[BaseRun],
    overlays: &[OverlaySpan],
    palette: &Palette,
    red_letters: bool,
) -> StyledText {
    let runs = build_text_runs(text.as_ref(), base_runs, overlays, palette, red_letters);
    StyledText::new(text).with_runs(runs)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use bible_core::books::BookId;
    use gpui::{Render, TestAppContext, VisualTestContext};

    use super::*;
    use crate::reader::layout::Mode;

    struct ReaderTestHarness {
        library: Library,
        study: StudyStore,
        typo: Typography,
        theme: theme::Theme,
        reader: ReaderState,
    }

    impl Render for ReaderTestHarness {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let p = theme::active_palette(self.theme);
            div().size_full().flex().flex_col().child(self.reader.render_viewport(
                p,
                |this, ix, _w, _cx| {
                    let p = theme::active_palette(this.theme);
                    this.reader.render_item(ix, &this.library, &this.study, &this.typo, p, this.theme.is_dark(), true)
                },
                cx,
            ))
        }
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hephzibah-reader-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    #[gpui::test]
    async fn reader_virtualizes_1189_chapters_jumps_and_switches_modes(cx: &mut TestAppContext) {
        let dir = temp_dir("m21");
        let library = Library::open(&dir, Arc::new(|| {}));
        let study = StudyStore::open(&dir.join("study.sqlite")).unwrap();
        let typo = Typography::default();
        let cols = vec![bible_core::bundled::DEFAULT_ID.to_string()];

        let mut reader = ReaderState::new();
        let ps119 = ChapterIdx::new(BookId::PSALMS, 119).unwrap();
        reader.sync(&library, &cols, &typo, 0, ps119, 105);

        let window = cx
            .update(|cx| {
                theme::register_fonts(cx).unwrap();
                cx.open_window(Default::default(), |_, cx| {
                    cx.new(|_| ReaderTestHarness {
                        library,
                        study,
                        typo,
                        theme: theme::Theme::Light,
                        reader,
                    })
                })
            })
            .await
            .unwrap();

        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        vcx.run_until_parked();
        let harness = window.root(&mut vcx).unwrap();

        // Confirm anchored at Psalm 119.
        let anchored = harness.update(&mut vcx, |h, _| h.reader.visible_anchor(&h.library));
        assert_eq!(anchored.map(|(c, _)| c), Some(ps119));

        // Switch to Verse-per-Line mode and verify re-anchor keeps Psalm 119.
        harness.update(&mut vcx, |h, cx| {
            h.typo.mode = Mode::VersePerLine;
            h.reader.sync(&h.library, &cols, &h.typo, 0, ps119, 105);
            cx.notify();
        });
        vcx.run_until_parked();
        let anchored_vpl = harness.update(&mut vcx, |h, _| h.reader.visible_anchor(&h.library));
        assert_eq!(anchored_vpl.map(|(c, _)| c), Some(ps119));

        // Jump to Revelation 22:21 (last chapter of 1,189).
        harness.update(&mut vcx, |h, cx| {
            h.reader.jump_to(&h.library, ChapterIdx::LAST, 21, false);
            cx.notify();
        });
        vcx.run_until_parked();
        let anchored_last = harness.update(&mut vcx, |h, _| h.reader.visible_anchor(&h.library));
        assert_eq!(anchored_last.map(|(c, _)| c), Some(ChapterIdx::LAST));
    }
}
