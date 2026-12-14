//! High-performance continuous 1,189-chapter GPUI Bible Reader (`ListState` + `StyledText`).
//!
//! Virtualizes all 1,189 chapters at paragraph/line granularity so scrolling stays at 120 FPS
//! even through huge chapters like Psalm 119, reflows cleanly on window resize via Taffy Flexbox,
//! overlays GPU-native top/bottom `linear_gradient` fade masks, supports aligned parallel columns,
//! click / shift-click / drag word selection (`TextLayout`) without relayout, persisted study
//! highlights, search-match highlights, and bookmark/note margin indicators.

pub mod blocks;
pub mod format_popover;
pub mod scrollbar;

use std::rc::Rc;
use std::time::Instant;

use bible_core::books::{ChapterIdx, VerseRef};
use bible_core::library::{Chapter, Library};
use bible_core::search::Query as SearchQuery;
use bible_core::study::{HighlightColor, StudyStore, TextSpan};
use gpui::{
    AnyElement, App, Context, FontWeight, ListAlignment, ListOffset, ListState, MouseButton, Pixels, Point,
    SharedString, StyledText, TextLayout, Window, div, list, prelude::*, px,
};

use crate::gpui_ui::primitives::{Badge, FadeMask};
use crate::gpui_ui::theme::{self, Palette, radius, reading, space, text};
use crate::reader::layout::Typography;

use self::blocks::{
    BaseRun, BibleIndex, BlockConfig, OverlaySpan, ParallelCell, ReaderBlock, VerseByteSpan, build_text_runs,
};

/// Active selection in the GPUI Reader (either whole-verse range or sub-verse word drag).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ReaderSelection {
    #[default]
    None,
    /// Whole-verse selection (click or shift-click), inclusive `(first, last)`.
    Verses { anchor: VerseRef, head: VerseRef },
    /// Sub-verse word drag selection within a chapter (`column` = parallel column index).
    Text { anchor_verse: VerseRef, anchor_char: usize, head_verse: VerseRef, head_char: usize, column: usize },
}

impl ReaderSelection {
    pub fn is_empty(&self) -> bool {
        matches!(self, ReaderSelection::None)
    }

    pub fn verse_range(&self) -> Option<(VerseRef, VerseRef)> {
        match *self {
            ReaderSelection::None => None,
            ReaderSelection::Verses { anchor, head } => {
                if head < anchor {
                    Some((head, anchor))
                } else {
                    Some((anchor, head))
                }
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

    pub fn column(&self) -> usize {
        match *self {
            ReaderSelection::Text { column, .. } => column,
            _ => 0,
        }
    }

    pub fn contains_verse(&self, vref: VerseRef) -> bool {
        self.verse_range().is_some_and(|(lo, hi)| vref >= lo && vref <= hi)
    }
}

/// Active pointer-drag anchor tracked while dragging across words in a chapter.
#[derive(Debug, Clone, Copy)]
struct DragState {
    anchor_verse: VerseRef,
    anchor_char: usize,
    column: usize,
    start_pos: Point<Pixels>,
    shift: bool,
    moved: bool,
}

type PointerDownCb = Rc<dyn Fn(VerseRef, usize, usize, bool, Point<Pixels>, &mut App)>;
type PointerDragCb = Rc<dyn Fn(VerseRef, usize, usize, Point<Pixels>, &mut App)>;
type PointerUpCb = Rc<dyn Fn(&mut App)>;
type RemoveParallelCb = Rc<dyn Fn(String, &mut App)>;
type AddParallelCb = Rc<dyn Fn(&mut App)>;

/// Callbacks emitted by interactive elements inside a virtualized reader block.
#[derive(Clone)]
pub struct ReaderActions {
    pub on_pointer_down: PointerDownCb,
    pub on_pointer_drag: PointerDragCb,
    pub on_pointer_up: PointerUpCb,
    pub on_remove_parallel: RemoveParallelCb,
    pub on_add_parallel: AddParallelCb,
}

/// State owned by the root shell to drive the virtualized GPUI Reader.
pub struct ReaderState {
    pub list_state: ListState,
    pub index: BibleIndex,
    pub selection: ReaderSelection,
    pub search_query: Option<String>,
    pub whole_words: bool,
    pub jump_flash: Option<(VerseRef, Instant)>,
    drag: Option<DragState>,
    online_gen_seen: u64,
    initialized: bool,
    pending_splices: Vec<(std::ops::Range<usize>, usize)>,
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
            whole_words: false,
            jump_flash: None,
            drag: None,
            online_gen_seen: 0,
            initialized: false,
            pending_splices: Vec::new(),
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
        if self.initialized && self.index.config().columns != columns {
            library.retain_columns(columns);
        }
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
        self.list_state.scroll_by(px(delta_px));
    }

    /// Applies any chapter-materialization splices queued while `ListState` was borrowed by
    /// `gpui::list` layout/prepaint or `scroll_handler`.
    pub fn flush_pending_splices(&mut self) -> bool {
        if self.pending_splices.is_empty() {
            return false;
        }
        for (old_range, new_count) in self.pending_splices.drain(..) {
            self.list_state.splice(old_range, new_count);
        }
        true
    }

    pub fn has_pending_splices(&self) -> bool {
        !self.pending_splices.is_empty()
    }

    /// Returns the `(ChapterIdx, verse)` at `top_item_ix` without borrowing `ListState`
    /// (safe inside `ListState::set_scroll_handler`).
    pub fn visible_anchor_at(&mut self, library: &Library, top_item_ix: usize) -> Option<(ChapterIdx, u8)> {
        let (ch, local_ix) = self.index.locate(top_item_ix)?;
        let (cb, splice) = self.index.chapter_blocks(library, ch);
        if let Some(s) = splice {
            self.pending_splices.push(s);
        }
        let verse = cb.blocks.get(local_ix).and_then(|b| b.first_verse()).map(|v| v.verse).unwrap_or(1);
        Some((ch, verse))
    }

    /// Returns the `(ChapterIdx, verse)` currently anchored at the top of the viewport.
    pub fn visible_anchor(&mut self, library: &Library) -> Option<(ChapterIdx, u8)> {
        let top = self.list_state.logical_scroll_top();
        let anchor = self.visible_anchor_at(library, top.item_ix);
        self.flush_pending_splices();
        anchor
    }

    /// Computes the intra-chapter scroll fraction `[0.0, 1.0]` for the overlay scrollbar thumb.
    pub fn intra_chapter_fraction(&self, ch: ChapterIdx) -> f32 {
        let range = self.index.chapter_range(ch);
        let count = range.len().max(1);
        let top = self.list_state.logical_scroll_top().item_ix;
        let local = top.saturating_sub(range.start).min(count);
        (local as f32 / count as f32).clamp(0.0, 1.0)
    }

    /// Approximate viewport height in pixels (for PageUp / PageDown keyboard scrolling).
    pub fn viewport_height(&self) -> f32 {
        let h = self.list_state.viewport_bounds().size.height.as_f32();
        if h > 100.0 { h } else { 640.0 }
    }

    /// Triggers a short jump highlight flash on `vref`.
    pub fn trigger_flash(&mut self, vref: VerseRef) {
        self.jump_flash = Some((vref, Instant::now()));
    }

    // --- Interactive selection & highlight operations (no chapter relayout!) ---

    pub fn begin_pointer_selection(
        &mut self,
        vref: VerseRef,
        char_offset: usize,
        column: usize,
        shift: bool,
        pos: Point<Pixels>,
    ) {
        if shift {
            self.select_verse_click(vref, true);
            self.drag = None;
            return;
        }
        self.drag = Some(DragState {
            anchor_verse: vref,
            anchor_char: char_offset,
            column,
            start_pos: pos,
            shift,
            moved: false,
        });
    }

    pub fn update_pointer_drag(
        &mut self,
        vref: VerseRef,
        char_offset: usize,
        column: usize,
        pos: Point<Pixels>,
        library: &Library,
        columns: &[String],
    ) {
        let Some(drag) = self.drag.as_mut() else {
            return;
        };
        // Word drag stays within the originating chapter and parallel column.
        if drag.column != column || drag.anchor_verse.chapter_idx() != vref.chapter_idx() {
            return;
        }
        let dx = (pos.x - drag.start_pos.x).as_f32().abs();
        let dy = (pos.y - drag.start_pos.y).as_f32().abs();
        if !drag.moved
            && dx < 4.0
            && dy < 4.0
            && (vref == drag.anchor_verse && char_offset == drag.anchor_char)
        {
            return;
        }
        drag.moved = true;

        let col_id = columns.get(column).or_else(|| columns.first()).map(String::as_str).unwrap_or("");
        let (a_v, a_c, h_v, h_c) = if (vref, char_offset) < (drag.anchor_verse, drag.anchor_char) {
            (vref, char_offset, drag.anchor_verse, drag.anchor_char)
        } else {
            (drag.anchor_verse, drag.anchor_char, vref, char_offset)
        };
        let a_start = verse_text_in(library, col_id, a_v).map(|t| word_start_char(&t, a_c)).unwrap_or(a_c);
        let h_end = verse_text_in(library, col_id, h_v).map(|t| word_end_char(&t, h_c)).unwrap_or(h_c);

        if (vref, char_offset) < (drag.anchor_verse, drag.anchor_char) {
            self.selection = ReaderSelection::Text {
                anchor_verse: h_v,
                anchor_char: h_end,
                head_verse: a_v,
                head_char: a_start,
                column,
            };
        } else {
            self.selection = ReaderSelection::Text {
                anchor_verse: a_v,
                anchor_char: a_start,
                head_verse: h_v,
                head_char: h_end,
                column,
            };
        }
    }

    pub fn finish_pointer_selection(&mut self) {
        if let Some(drag) = self.drag.take()
            && !drag.moved
        {
            self.select_verse_click(drag.anchor_verse, drag.shift);
        }
    }

    /// Whole-verse click or shift-click range extension.
    pub fn select_verse_click(&mut self, vref: VerseRef, shift: bool) {
        if shift {
            let anchor = match self.selection {
                ReaderSelection::Verses { anchor, .. } => anchor,
                ReaderSelection::Text { anchor_verse, .. } => anchor_verse,
                ReaderSelection::None => vref,
            };
            self.selection = ReaderSelection::Verses { anchor, head: vref };
        } else if self.selection == (ReaderSelection::Verses { anchor: vref, head: vref }) {
            self.selection = ReaderSelection::None;
        } else {
            self.selection = ReaderSelection::Verses { anchor: vref, head: vref };
        }
    }

    pub fn clear_selection(&mut self) {
        self.selection = ReaderSelection::None;
        self.drag = None;
    }

    /// Persists a highlight (or clears it when `color` is `None`) for the active selection.
    /// Supports both whole-verse selections and sub-verse word-drag `TextSpan`s.
    pub fn apply_highlight(
        &self,
        color: Option<HighlightColor>,
        study: &mut StudyStore,
        library: &Library,
        columns: &[String],
    ) -> anyhow::Result<bool> {
        match &self.selection {
            ReaderSelection::None => Ok(false),
            ReaderSelection::Verses { .. } => {
                let Some((lo, hi)) = self.selection.verse_range() else { return Ok(false) };
                let span = TextSpan::verses(lo, hi);
                let col_id = columns.first().map(String::as_str).unwrap_or("");
                study.highlight_span(&span, color, |v| verse_text_in(library, col_id, v))?;
                Ok(true)
            }
            ReaderSelection::Text { column, .. } => {
                let Some(span) = self.selection.text_span() else { return Ok(false) };
                let col_id =
                    columns.get(*column).or_else(|| columns.first()).map(String::as_str).unwrap_or("");
                study.highlight_span(&span, color, |v| verse_text_in(library, col_id, v))?;
                Ok(true)
            }
        }
    }

    /// Toggles bookmarks on the selected verse(s), returning whether the primary verse is now bookmarked.
    pub fn toggle_bookmark(&self, study: &mut StudyStore) -> anyhow::Result<Option<bool>> {
        let Some((lo, hi)) = self.selection.verse_range() else { return Ok(None) };
        if lo == hi {
            return study.toggle_bookmark(lo).map(Some);
        }
        study.atomic(|s| {
            let add = !s.is_bookmarked(lo);
            for v in TextSpan::verses(lo, hi).refs() {
                if s.is_bookmarked(v) != add {
                    s.toggle_bookmark(v)?;
                }
            }
            Ok(Some(add))
        })
    }

    /// Formats the active selection for copying to the clipboard.
    pub fn selected_copy_text(
        &self,
        library: &Library,
        columns: &[String],
        with_reference: bool,
    ) -> Option<String> {
        let col_id = columns.get(self.selection.column()).or_else(|| columns.first()).map(String::as_str)?;
        let abbrev =
            library.get(col_id).map(|e| e.meta.abbrev.clone()).unwrap_or_else(|| col_id.to_uppercase());
        match &self.selection {
            ReaderSelection::None => None,
            ReaderSelection::Verses { .. } => {
                let (lo, hi) = self.selection.verse_range()?;
                let span = TextSpan::verses(lo, hi);
                let parts: Vec<String> =
                    span.refs().into_iter().filter_map(|v| verse_text_in(library, col_id, v)).collect();
                if parts.is_empty() {
                    return None;
                }
                let body = parts.join(" ");
                if with_reference {
                    let ref_label = if lo == hi {
                        format!("{lo}")
                    } else if lo.chapter_idx() == hi.chapter_idx() {
                        format!("{} {}:{}–{}", lo.book.name(), lo.chapter, lo.verse, hi.verse)
                    } else {
                        format!("{lo}–{hi}")
                    };
                    Some(format!("{body} — {ref_label} ({abbrev})"))
                } else {
                    Some(body)
                }
            }
            ReaderSelection::Text { .. } => {
                let span = self.selection.text_span()?;
                let mut parts = Vec::new();
                for v in span.refs() {
                    if let Some(txt) = verse_text_in(library, col_id, v) {
                        let range = span.range_of(v);
                        let chars: Vec<char> = txt.chars().collect();
                        let s = range.start.min(chars.len());
                        let e = range.end.min(chars.len());
                        if s < e {
                            parts.push(chars[s..e].iter().collect::<String>());
                        }
                    }
                }
                if parts.is_empty() {
                    return None;
                }
                let body = parts.join(" ");
                if with_reference {
                    Some(format!("{body} — {} ({abbrev})", span.first))
                } else {
                    Some(body)
                }
            }
        }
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
        actions: Option<&ReaderActions>,
    ) -> AnyElement {
        let Some((ch, local_ix)) = self.index.locate(ix) else {
            return div().into_any_element();
        };
        let (chapter_blocks, splice) = self.index.chapter_blocks(library, ch);
        if let Some(s) = splice {
            self.pending_splices.push(s);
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
                if elapsed < dur { Some((vref, (1.0 - elapsed / dur) * 0.35)) } else { None }
            })
        } else {
            None
        };

        let search = self
            .search_query
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(|q| SearchQuery::parse(q, self.whole_words));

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

            ReaderBlock::Prose { text: body, runs, verses, centered, list_level, .. } => {
                let overlays =
                    self.collect_overlays(body, verses, 0, study, palette, flash_alpha, search.as_ref());
                let styled = render_styled_text(body.clone(), runs, &overlays, palette, typo.red_letters);
                let layout = styled.layout().clone();
                let left_pad =
                    if *list_level > 0 { reading::POETRY_INDENT * scale * (*list_level as f32) } else { 0.0 };
                let (has_bm, has_note) = margin_markers(verses, study);
                let mut text_box = div()
                    .flex_1()
                    .min_w_0()
                    .pl(px(left_pad))
                    .font_family(theme::READING_FONT)
                    .text_size(px(body_size))
                    .line_height(px(body_lh))
                    .text_color(palette.ink);
                if *centered {
                    text_box = text_box.text_center();
                }
                text_box = attach_text_selection(text_box, body.clone(), verses.clone(), 0, layout, actions);

                div()
                    .w_full()
                    .pb(px(reading::PARAGRAPH_GAP * scale))
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(space::S2))
                    .child(render_margin_indicators(has_bm, has_note, palette))
                    .child(text_box.child(styled))
                    .into_any_element()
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
                let overlays =
                    self.collect_overlays(body, verses, 0, study, palette, flash_alpha, search.as_ref());
                let styled = render_styled_text(body.clone(), runs, &overlays, palette, typo.red_letters);
                let layout = styled.layout().clone();
                let indent = reading::POETRY_INDENT * scale * (*level as f32).min(4.0);
                let (has_bm, has_note) = margin_markers(verses, study);
                let mut text_box = div()
                    .flex_1()
                    .min_w_0()
                    .pl(px(indent))
                    .font_family(theme::READING_FONT)
                    .text_size(px(body_size))
                    .line_height(px(body_lh))
                    .text_color(palette.ink);
                if *right_aligned {
                    text_box = text_box.text_right();
                }
                text_box = attach_text_selection(text_box, body.clone(), verses.clone(), 0, layout, actions);

                let mut row =
                    div().w_full().pb(px(2.0 * scale)).flex().flex_row().items_start().gap(px(space::S2));
                if *stanza_break_before {
                    row = row.pt(px(reading::STANZA_GAP * scale));
                }
                row.child(render_margin_indicators(has_bm, has_note, palette))
                    .child(text_box.child(styled))
                    .into_any_element()
            }

            ReaderBlock::VerseLine { number_label, text: body, runs, verses, .. } => {
                let overlays =
                    self.collect_overlays(body, verses, 0, study, palette, flash_alpha, search.as_ref());
                let styled = render_styled_text(body.clone(), runs, &overlays, palette, typo.red_letters);
                let layout = styled.layout().clone();
                let gutter = reading::VERSE_PER_LINE_GUTTER * scale;
                let (has_bm, has_note) = margin_markers(verses, study);
                let text_box = attach_text_selection(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(theme::READING_FONT)
                        .text_size(px(body_size))
                        .line_height(px(body_lh))
                        .text_color(palette.ink),
                    body.clone(),
                    verses.clone(),
                    0,
                    layout,
                    actions,
                );
                div()
                    .w_full()
                    .pb(px(space::S2 * scale))
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(space::S2))
                    .child(render_margin_indicators(has_bm, has_note, palette))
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
                    .child(text_box.child(styled))
                    .into_any_element()
            }

            ReaderBlock::ParallelHeader { columns, .. } => {
                let actions_add = actions.cloned();
                div()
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
                    .children(columns.iter().enumerate().map(|(col_ix, (id, abbrev))| {
                        let remove_cb = actions.cloned();
                        let col_id = id.clone();
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(Badge::accent(abbrev.clone(), palette))
                            .when(col_ix > 0, |this| {
                                this.child(
                                    div()
                                        .id(SharedString::from(format!("rm-col-{col_ix}-{col_id}")))
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded(px(radius::XS))
                                        .cursor_pointer()
                                        .font_family(theme::UI_FONT)
                                        .text_size(px(text::CAPTION.size))
                                        .text_color(palette.ink_3)
                                        .hover(|s| s.bg(palette.hover_wash(is_dark)).text_color(palette.ink))
                                        .when_some(remove_cb, |el, acts| {
                                            el.on_click(move |_, _, cx| {
                                                (acts.on_remove_parallel)(col_id.clone(), cx);
                                            })
                                        })
                                        .child("×"),
                                )
                            })
                    }))
                    .when_some(actions_add, |this, acts| {
                        this.child(
                            div()
                                .id("add-parallel-col")
                                .px(px(8.0))
                                .py(px(2.0))
                                .rounded(px(radius::XS))
                                .cursor_pointer()
                                .font_family(theme::UI_FONT)
                                .text_size(px(text::CAPTION.size))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.accent)
                                .hover(|s| s.bg(palette.accent_soft))
                                .on_click(move |_, _, cx| (acts.on_add_parallel)(cx))
                                .child("+"),
                        )
                    })
                    .into_any_element()
            }

            ReaderBlock::ParallelRow { verse_number, cells, .. } => {
                let row_selected = cells.first().and_then(|c| c.verse).is_some_and(|v| {
                    matches!(self.selection, ReaderSelection::Verses { .. })
                        && self.selection.contains_verse(v)
                });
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
                        self.render_parallel_cell(
                            cell,
                            study,
                            typo,
                            palette,
                            body_size,
                            body_lh,
                            flash_alpha,
                            search.as_ref(),
                            actions,
                        )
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

        div()
            .w_full()
            .flex()
            .justify_center()
            .child(div().w_full().max_w(px(max_width)).px(px(space::S8)).child(inner))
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
        search: Option<&SearchQuery>,
        actions: Option<&ReaderActions>,
    ) -> impl IntoElement {
        let overlays =
            self.collect_overlays(&cell.text, &cell.verses, cell.column, study, palette, flash_alpha, search);
        let styled = render_styled_text(cell.text.clone(), &cell.runs, &overlays, palette, typo.red_letters);
        let layout = styled.layout().clone();
        let box_el = attach_text_selection(
            div()
                .flex_1()
                .min_w_0()
                .font_family(theme::READING_FONT)
                .text_size(px(body_size))
                .line_height(px(body_lh))
                .text_color(palette.ink),
            cell.text.clone(),
            cell.verses.clone(),
            cell.column,
            layout,
            actions,
        );
        box_el.child(styled)
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_overlays(
        &self,
        text: &str,
        verses: &[VerseByteSpan],
        column: usize,
        study: &StudyStore,
        palette: &Palette,
        flash_alpha: Option<(VerseRef, f32)>,
        search: Option<&SearchQuery>,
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
                if let Some(bytes) = ReaderBlock::byte_range_for_verse_chars(text, verses, span.verse, range)
                {
                    overlays.push(OverlaySpan {
                        start: bytes.start,
                        end: bytes.end,
                        bg: Some(palette.highlight(hl.color)),
                        underline: None,
                    });
                }
            }
        }

        // 2. Search-match highlights.
        if let Some(query) = search
            && !query.is_empty()
        {
            for span in verses {
                if let Some(slice) = text.get(span.bytes.clone()) {
                    for hit in query.match_ranges(slice) {
                        overlays.push(OverlaySpan {
                            start: span.bytes.start + hit.start,
                            end: span.bytes.start + hit.end,
                            bg: Some(palette.accent_soft),
                            underline: Some(palette.accent),
                        });
                    }
                }
            }
        }

        // 3. Active selection wash (whole verses or sub-verse word drag).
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

        // 4. Jump flash wash.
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

fn attach_text_selection(
    mut el: gpui::Div,
    body: SharedString,
    verses: Vec<VerseByteSpan>,
    column: usize,
    layout: TextLayout,
    actions: Option<&ReaderActions>,
) -> gpui::Div {
    let Some(acts) = actions else {
        return el;
    };
    if verses.is_empty() {
        return el;
    }

    let down_body = body.clone();
    let down_verses = verses.clone();
    let down_layout = layout.clone();
    let down_cb = acts.on_pointer_down.clone();
    el = el.on_mouse_down(MouseButton::Left, move |event, _window, cx| {
        let byte_ix = match down_layout.index_for_position(event.position) {
            Ok(i) | Err(i) => i,
        };
        if let Some((vref, ch_off)) = ReaderBlock::text_pos_at_byte(down_body.as_ref(), &down_verses, byte_ix)
        {
            down_cb(vref, ch_off, column, event.modifiers.shift, event.position, cx);
        }
    });

    let move_body = body;
    let move_verses = verses;
    let move_layout = layout;
    let move_cb = acts.on_pointer_drag.clone();
    el = el.on_mouse_move(move |event, _window, cx| {
        if event.pressed_button != Some(MouseButton::Left) {
            return;
        }
        let byte_ix = match move_layout.index_for_position(event.position) {
            Ok(i) | Err(i) => i,
        };
        if let Some((vref, ch_off)) = ReaderBlock::text_pos_at_byte(move_body.as_ref(), &move_verses, byte_ix)
        {
            move_cb(vref, ch_off, column, event.position, cx);
        }
    });

    let up_cb = acts.on_pointer_up.clone();
    el.on_mouse_up(MouseButton::Left, move |_, _, cx| up_cb(cx))
}

fn margin_markers(verses: &[VerseByteSpan], study: &StudyStore) -> (bool, bool) {
    let mut bookmarked = false;
    let mut noted = false;
    for span in verses {
        if !bookmarked && study.is_bookmarked(span.verse) {
            bookmarked = true;
        }
        if !noted && study.note(span.verse).is_some() {
            noted = true;
        }
        if bookmarked && noted {
            break;
        }
    }
    (bookmarked, noted)
}

fn render_margin_indicators(bookmarked: bool, noted: bool, p: &Palette) -> impl IntoElement {
    div()
        .w(px(14.0))
        .flex_shrink_0()
        .pt(px(8.0))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(4.0))
        .when(bookmarked, |this| this.child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(p.accent)))
        .when(noted, |this| this.child(div().w(px(6.0)).h(px(6.0)).rounded(px(2.0)).bg(p.ink_3)))
}

fn verse_text_in(library: &Library, translation_id: &str, vref: VerseRef) -> Option<String> {
    match library.chapter(translation_id, vref.chapter_idx()) {
        Chapter::Ready(t) => t.find(vref).map(|v| v.text.to_string()),
        _ => None,
    }
}

fn word_start_char(text: &str, ch_idx: usize) -> usize {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return 0;
    }
    let mut i = ch_idx.min(chars.len().saturating_sub(1));
    while i > 0 && is_word_char(chars[i - 1]) {
        i -= 1;
    }
    i
}

fn word_end_char(text: &str, ch_idx: usize) -> usize {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return 0;
    }
    let mut i = ch_idx.min(chars.len());
    while i < chars.len() && is_word_char(chars[i]) {
        i += 1;
    }
    i
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '\'' || c == '\u{2019}' || c == '-'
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
    use gpui::{Render, TestAppContext, VisualTestContext, point};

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
                    this.reader.render_item(
                        ix,
                        &this.library,
                        &this.study,
                        &this.typo,
                        p,
                        this.theme.is_dark(),
                        true,
                        None,
                    )
                },
                cx,
            ))
        }
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hephzibah-reader-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos()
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
                    cx.new(|_| ReaderTestHarness { library, study, typo, theme: theme::Theme::Light, reader })
                })
            })
            .await
            .unwrap();

        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        vcx.run_until_parked();
        let harness = window.root(&mut vcx).unwrap();

        let anchored = harness.update(&mut vcx, |h, _| h.reader.visible_anchor(&h.library));
        assert_eq!(anchored.map(|(c, _)| c), Some(ps119));

        harness.update(&mut vcx, |h, cx| {
            h.typo.mode = Mode::VersePerLine;
            h.reader.sync(&h.library, &cols, &h.typo, 0, ps119, 105);
            cx.notify();
        });
        vcx.run_until_parked();
        let anchored_vpl = harness.update(&mut vcx, |h, _| h.reader.visible_anchor(&h.library));
        assert_eq!(anchored_vpl.map(|(c, _)| c), Some(ps119));

        harness.update(&mut vcx, |h, cx| {
            h.reader.jump_to(&h.library, ChapterIdx::LAST, 21, false);
            cx.notify();
        });
        vcx.run_until_parked();
        let anchored_last = harness.update(&mut vcx, |h, _| h.reader.visible_anchor(&h.library));
        assert_eq!(anchored_last.map(|(c, _)| c), Some(ChapterIdx::LAST));

        // A real pointer event must move the viewport back up from Revelation 22.
        let list = harness.update(&mut vcx, |h, _| h.reader.list_state.clone());
        let before = list.logical_scroll_top();
        vcx.simulate_event(gpui::ScrollEvent {
            position: list.viewport_bounds().center(),
            delta: gpui::ScrollDelta::Pixels(point(px(0.), px(360.))),
            modifiers: Default::default(),
            touch_phase: gpui::TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        vcx.run_until_parked();
        let after = list.logical_scroll_top();
        assert!(
            after.item_ix < before.item_ix
                || (after.item_ix == before.item_ix && after.offset_in_item < before.offset_in_item),
            "{before:?} -> {after:?}"
        );
    }

    #[gpui::test]
    async fn word_drag_shift_click_highlights_bookmarks_and_parallel_columns(cx: &mut TestAppContext) {
        let dir = temp_dir("m22");
        let library = Library::open(&dir, Arc::new(|| {}));
        let mut study = StudyStore::open(&dir.join("study.sqlite")).unwrap();
        let cols = vec!["kjv".to_string(), "web".to_string()];
        let typo = Typography::default();
        let john3 = ChapterIdx::new(BookId(42), 3).unwrap();
        let v16 = VerseRef::new(BookId(42), 3, 16);
        let v17 = VerseRef::new(BookId(42), 3, 17);

        let mut reader = ReaderState::new();
        reader.sync(&library, &cols, &typo, 0, john3, 16);

        // 1. Click verse 16, then shift-click verse 17 -> range 16..=17.
        reader.select_verse_click(v16, false);
        assert_eq!(reader.selection.verse_range(), Some((v16, v16)));
        reader.select_verse_click(v17, true);
        assert_eq!(reader.selection.verse_range(), Some((v16, v17)));

        // Highlight whole verse range yellow, verify persistence in StudyStore.
        assert!(reader.apply_highlight(Some(HighlightColor::Yellow), &mut study, &library, &cols).unwrap());
        assert_eq!(study.highlight(v16), Some(HighlightColor::Yellow));
        assert_eq!(study.highlight(v17), Some(HighlightColor::Yellow));

        // 2. Drag across words inside verse 16 -> sub-verse TextSpan highlight (Blue).
        reader.begin_pointer_selection(v16, 4, 0, false, point(px(10.0), px(10.0)));
        reader.update_pointer_drag(v16, 12, 0, point(px(80.0), px(10.0)), &library, &cols);
        reader.finish_pointer_selection();
        let span = reader.selection.text_span().expect("word drag creates TextSpan");
        assert_eq!(span.first, v16);
        assert!(span.end > span.start);
        assert!(reader.apply_highlight(Some(HighlightColor::Blue), &mut study, &library, &cols).unwrap());
        assert!(study.highlight_parts(v16).iter().any(|h| h.color == HighlightColor::Blue));

        // 3. Toggle bookmark on selected verse.
        assert_eq!(reader.toggle_bookmark(&mut study).unwrap(), Some(true));
        assert!(study.is_bookmarked(v16));

        // 4. Parallel columns render cleanly in TestAppContext window.
        let window = cx
            .update(|cx| {
                theme::register_fonts(cx).unwrap();
                cx.open_window(Default::default(), |_, cx| {
                    cx.new(|_| ReaderTestHarness { library, study, typo, theme: theme::Theme::Sepia, reader })
                })
            })
            .await
            .unwrap();
        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        vcx.run_until_parked();
        let harness = window.root(&mut vcx).unwrap();
        let total = harness.read_with(&vcx, |h, _| h.reader.index.total_items());
        assert!(
            total > 31_000,
            "parallel mode should align every verse row across 1,189 chapters, got {total}"
        );
    }
}
