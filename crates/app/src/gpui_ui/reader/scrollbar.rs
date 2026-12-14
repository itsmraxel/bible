//! Full-Bible overlay scrollbar spanning all 1,189 chapters with an OT/NT canon divider,
//! proportional thumb, click/drag scrubbing, and floating chapter hover tooltip.

use std::cell::Cell;
use std::rc::Rc;

use bible_core::books::{CHAPTER_COUNT, ChapterIdx, FIRST_NT_BOOK};
use bible_core::library::Library;
use gpui::{
    App, Bounds, FontWeight, IntoElement, MouseButton, Pixels, Point, canvas, div, prelude::*, px,
    relative,
};

use crate::gpui_ui::theme::{self, Palette, radius, space, text};

/// Fractional vertical position of the Old Testament / New Testament canon boundary
/// (Matthew 1 out of 1,189 chapters ≈ 0.7813).
pub fn nt_divider_fraction() -> f32 {
    FIRST_NT_BOOK.first_chapter().0 as f32 / CHAPTER_COUNT as f32
}

/// Maps a normalized `[0.0, 1.0]` vertical position along the track to a canonical [`ChapterIdx`].
pub fn chapter_for_fraction(frac: f32) -> ChapterIdx {
    let clamped = frac.clamp(0.0, 0.999_99);
    let idx = (clamped * CHAPTER_COUNT as f32).floor() as u16;
    ChapterIdx(idx.min(ChapterIdx::LAST.0))
}

/// Maps `(chapter, intra_chapter_fraction)` to a normalized `[0.0, 1.0]` thumb position.
pub fn fraction_for_chapter(ch: ChapterIdx, intra: f32) -> f32 {
    ((ch.0 as f32 + intra.clamp(0.0, 1.0)) / CHAPTER_COUNT as f32).clamp(0.0, 1.0)
}

/// Formats the floating scrollbar tooltip label (e.g. `"Psalm 119"`, `"Matthew 1"`).
pub fn chapter_tooltip_label(ch: ChapterIdx, translation_id: &str, library: &Library) -> String {
    library
        .get(translation_id)
        .map(|e| format!("{} {}", e.meta.ref_name(ch.book()), ch.chapter()))
        .unwrap_or_else(|| ch.display())
}

/// Live interaction state for the full-Bible overlay scrollbar.
#[derive(Default)]
pub struct BibleScrollbarState {
    pub dragging: bool,
    pub hover_frac: Option<f32>,
    track_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl BibleScrollbarState {
    pub fn new() -> Self {
        Self { dragging: false, hover_frac: None, track_bounds: Rc::new(Cell::new(None)) }
    }

    pub fn fraction_for_point(&self, pos: Point<Pixels>) -> Option<f32> {
        let bounds = self.track_bounds.get()?;
        let h = bounds.size.height.as_f32();
        if h <= 1.0 {
            return None;
        }
        Some(((pos.y - bounds.top()).as_f32() / h).clamp(0.0, 1.0))
    }

    pub fn hovered_chapter(&self) -> Option<ChapterIdx> {
        self.hover_frac.map(chapter_for_fraction)
    }

    /// Renders the overlay scrollbar track, OT/NT divider tick, proportional thumb, and floating
    /// chapter tooltip on the right edge of the reader viewport.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &self,
        active_chapter: ChapterIdx,
        intra_chapter_frac: f32,
        translation_id: &str,
        library: &Library,
        palette: &'static Palette,
        on_scrub: impl Fn(ChapterIdx, &mut App) + 'static,
        on_hover: impl Fn(Option<f32>, bool, &mut App) + 'static,
    ) -> impl IntoElement {
        let thumb_frac = fraction_for_chapter(active_chapter, intra_chapter_frac);
        let nt_frac = nt_divider_fraction();
        let active = self.dragging || self.hover_frac.is_some();
        let track_bounds = self.track_bounds.clone();

        let on_scrub = Rc::new(on_scrub);
        let on_hover = Rc::new(on_hover);

        let tooltip = self.hover_frac.map(|f| {
            let ch = chapter_for_fraction(f);
            (f, chapter_tooltip_label(ch, translation_id, library))
        });

        let tb_down = track_bounds.clone();
        let scrub_down = on_scrub.clone();
        let hover_down = on_hover.clone();

        let tb_move = track_bounds.clone();
        let scrub_move = on_scrub;
        let hover_move = on_hover.clone();

        let hover_up = on_hover.clone();

        div()
            .id("full-bible-scrollbar")
            .absolute()
            .top(px(space::S4))
            .bottom(px(space::S4))
            .right(px(4.0))
            .w(px(14.0))
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, move |ev, _, cx| {
                if let Some(b) = tb_down.get()
                    && b.size.height.as_f32() > 1.0
                {
                    let f = ((ev.position.y - b.top()).as_f32() / b.size.height.as_f32()).clamp(0.0, 1.0);
                    hover_down(Some(f), true, cx);
                    scrub_down(chapter_for_fraction(f), cx);
                }
            })
            .on_mouse_move(move |ev, _, cx| {
                if let Some(b) = tb_move.get()
                    && b.size.height.as_f32() > 1.0
                {
                    let f = ((ev.position.y - b.top()).as_f32() / b.size.height.as_f32()).clamp(0.0, 1.0);
                    let dragging = ev.pressed_button == Some(MouseButton::Left);
                    hover_move(Some(f), dragging, cx);
                    if dragging {
                        scrub_move(chapter_for_fraction(f), cx);
                    }
                }
            })
            .on_mouse_up(MouseButton::Left, move |_, _, cx| {
                hover_up(None, false, cx);
            })
            .on_mouse_up_out(MouseButton::Left, move |_, _, cx| {
                on_hover(None, false, cx);
            })
            // Invisible bounds tracker canvas so hover/drag math maps exactly to layout height.
            .child(
                canvas(
                    move |bounds, _, _| {
                        track_bounds.set(Some(bounds));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            // Track background when hovered or dragging.
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(radius::PILL))
                    .when(active, |this| this.bg(palette.fill)),
            )
            // OT / NT canon divider tick.
            .child(
                div()
                    .absolute()
                    .left(px(2.0))
                    .right(px(2.0))
                    .top(relative(nt_frac))
                    .h(px(1.5))
                    .bg(palette.separator),
            )
            // Proportional thumb pill.
            .child(
                div()
                    .absolute()
                    .left(px(3.0))
                    .right(px(3.0))
                    .top(relative(thumb_frac * 0.92))
                    .h(px(36.0))
                    .rounded(px(radius::PILL))
                    .bg(if active { palette.ink_2 } else { palette.ink_3.opacity(0.6) }),
            )
            // Floating chapter tooltip beside the pointer when hovering or scrubbing.
            .when_some(tooltip, |this, (frac, label)| {
                this.child(
                    div()
                        .absolute()
                        .right(px(22.0))
                        .top(relative((frac * 0.92).clamp(0.02, 0.90)))
                        .px(px(space::S2 + 2.0))
                        .py(px(space::S1))
                        .rounded(px(radius::SM))
                        .bg(palette.surface)
                        .border_1()
                        .border_color(palette.border)
                        .shadow(palette.shadows.popover.to_vec())
                        .font_family(theme::UI_FONT)
                        .text_size(px(text::SMALL.size))
                        .line_height(px(text::SMALL.line_height))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.ink)
                        .whitespace_nowrap()
                        .child(label),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrollbar_maps_full_1189_chapters_and_ot_nt_divider() {
        let nt = nt_divider_fraction();
        assert!(nt > 0.77 && nt < 0.79, "OT/NT divider should sit near 78%: {nt}");
        assert_eq!(chapter_for_fraction(0.0), ChapterIdx::FIRST);
        assert_eq!(chapter_for_fraction(1.0), ChapterIdx::LAST);
        assert_eq!(chapter_for_fraction(nt + 0.0005), FIRST_NT_BOOK.first_chapter());

        let ps23 = ChapterIdx::new(bible_core::books::BookId::PSALMS, 23).unwrap();
        let f = fraction_for_chapter(ps23, 0.5);
        assert_eq!(chapter_for_fraction(f), ps23);
    }
}
