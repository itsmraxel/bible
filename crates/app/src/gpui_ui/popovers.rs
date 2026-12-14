//! GPUI popovers & contextual menus:
//! - Book/Chapter Picker (toolbar chapter capsule)
//! - Translation Picker (toolbar translation capsule)
//! - Floating Verse Selection Bar / Context Menu (6 highlights, bookmark, note, compare, copy, present)
//! - Compare Popover (side-by-side translation comparison for a verse)
//! - Note Popover (multi-line GPUI `TextInput` editor with reliable save/delete handling)

use std::rc::Rc;

use bible_core::books::{BOOK_COUNT, BookId, ChapterIdx, VerseRef};
use bible_core::library::{Chapter, Library};
use bible_core::study::{HighlightColor, StudyStore};
use gpui::{App, Entity, FontWeight, IntoElement, SharedString, div, prelude::*, px};

use crate::app::Settings;
use crate::gpui_ui::primitives::{Badge, Button, ButtonKind, ButtonSize, Divider, SectionHeader};
use crate::gpui_ui::text_input::TextInput;
use crate::gpui_ui::theme::{self, Palette, Theme, radius, space, text};
use crate::pages::note_save_failed;

/// Active toolbar or verse popover in `BibleAppShell`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ActivePopover {
    #[default]
    None,
    TextFormat,
    BookPicker {
        selected_book: BookId,
    },
    TranslationPicker,
    Compare(VerseRef),
    Note {
        verse: VerseRef,
        saved_base: String,
        error: Option<String>,
    },
}

/// Actions emitted by the popovers and verse selection bar.
#[derive(Debug, Clone)]
pub enum PopoverEvent {
    Close,
    SelectBook(BookId),
    JumpChapter(ChapterIdx, u8),
    SetTranslation(String),
    ToggleParallelTranslation(String),
    Highlight(Option<HighlightColor>),
    ToggleBookmark,
    OpenNote(VerseRef),
    SaveNote(VerseRef, String),
    DeleteNote(VerseRef),
    OpenCompare(VerseRef),
    CopyWithRef,
    CopyTextOnly,
    ShareVerse(VerseRef),
    PresentVerse(VerseRef),
}

/// Renders the toolbar Book & Chapter Picker popover (books list + wrapped chapter grid).
pub fn render_book_picker(
    selected_book: BookId,
    active_chapter: ChapterIdx,
    filter_input: &Entity<TextInput>,
    cx: &App,
    theme: Theme,
    palette: &'static Palette,
    on_event: impl Fn(PopoverEvent, &mut App) + 'static,
) -> impl IntoElement {
    let is_dark = theme.is_dark();
    let filter = filter_input.read(cx).value().trim().to_lowercase();
    let cb = Rc::new(on_event);

    let books: Vec<BookId> = (0..BOOK_COUNT as u8)
        .map(BookId)
        .filter(|b| {
            filter.is_empty()
                || b.info().name.to_lowercase().contains(&filter)
                || b.info().osis.to_lowercase().contains(&filter)
        })
        .collect();
    let shown_book = if books.contains(&selected_book) {
        selected_book
    } else {
        books.first().copied().unwrap_or(selected_book)
    };

    div()
        .id("book-picker-popover")
        .absolute()
        .top(px(space::S2))
        .left(px(80.0))
        .w(px(460.0))
        .h(px(380.0))
        .rounded(px(radius::MD))
        .bg(palette.surface)
        .border_1()
        .border_color(palette.border)
        .shadow(palette.shadows.popover.to_vec())
        .flex()
        .flex_col()
        .overflow_hidden()
        .occlude()
        .child(
            div().p(px(space::S2)).border_b_1().border_color(palette.separator).child(filter_input.clone()),
        )
        .child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_row()
                // Books column
                .child(
                    div()
                        .id("bp-books")
                        .w(px(190.0))
                        .h_full()
                        .overflow_y_scroll()
                        .border_r_1()
                        .border_color(palette.separator)
                        .p(px(space::S2))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .children(books.into_iter().map(|b| {
                            let cb = cb.clone();
                            let active = b == shown_book;
                            div()
                                .id(SharedString::from(format!("bp-b-{}", b.0)))
                                .px(px(space::S2))
                                .py(px(5.0))
                                .rounded(px(radius::XS))
                                .cursor_pointer()
                                .bg(if active { palette.accent_soft } else { gpui::transparent_black() })
                                .hover(move |s| if active { s } else { s.bg(palette.hover_wash(is_dark)) })
                                .font_family(theme::UI_FONT)
                                .text_size(px(text::UI.size))
                                .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                .text_color(if active { palette.accent } else { palette.ink })
                                .on_click(move |_, _, cx| cb(PopoverEvent::SelectBook(b), cx))
                                .child(b.info().name)
                        })),
                )
                // Chapters grid column
                .child(
                    div()
                        .id("bp-chapters")
                        .flex_1()
                        .h_full()
                        .overflow_y_scroll()
                        .p(px(space::S3))
                        .flex()
                        .flex_col()
                        .gap(px(space::S2))
                        .child(SectionHeader::new(shown_book.info().name, palette))
                        .child(div().flex().flex_row().flex_wrap().gap(px(6.0)).children(
                            (1..=shown_book.info().chapters).map(|ch| {
                                let cb = cb.clone();
                                let idx = ChapterIdx::new(shown_book, ch).unwrap_or(ChapterIdx::FIRST);
                                let current = idx == active_chapter;
                                div()
                                    .id(SharedString::from(format!("bp-ch-{}-{ch}", shown_book.0)))
                                    .w(px(36.0))
                                    .h(px(30.0))
                                    .rounded(px(radius::XS + 2.0))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .bg(if current { palette.accent } else { palette.fill })
                                    .text_color(if current { palette.on_accent } else { palette.ink })
                                    .font_family(theme::UI_FONT)
                                    .text_size(px(text::SMALL.size))
                                    .font_weight(if current {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .hover(move |s| if current { s } else { s.bg(palette.fill_strong) })
                                    .on_click(move |_, _, cx| cb(PopoverEvent::JumpChapter(idx, 1), cx))
                                    .child(ch.to_string())
                            }),
                        )),
                ),
        )
}

/// Renders the toolbar Translation Picker dropdown (local + online editions + parallel toggle).
pub fn render_translation_picker(
    library: &Library,
    settings: &Settings,
    palette: &'static Palette,
    on_event: impl Fn(PopoverEvent, &mut App) + 'static,
) -> impl IntoElement {
    let theme = settings.theme;
    let is_dark = theme.is_dark();
    let cb = Rc::new(on_event);

    div()
        .id("translation-picker-popover")
        .absolute()
        .top(px(space::S2))
        .right(px(180.0))
        .w(px(310.0))
        .max_h(px(400.0))
        .rounded(px(radius::MD))
        .bg(palette.surface)
        .border_1()
        .border_color(palette.border)
        .shadow(palette.shadows.popover.to_vec())
        .p(px(space::S2))
        .flex()
        .flex_col()
        .gap(px(space::S1))
        .overflow_y_scroll()
        .occlude()
        .child(div().px(px(space::S2)).py(px(4.0)).child(SectionHeader::new("Translations", palette)))
        .children(library.entries().iter().map(|entry| {
            let id = entry.meta.id.clone();
            let id_par = id.clone();
            let active = settings.translation == id;
            let in_parallel = settings.parallel_on && settings.parallel.contains(&id);
            let cb_sel = cb.clone();
            let cb_par = cb.clone();
            div()
                .id(SharedString::from(format!("tp-row-{id}")))
                .px(px(space::S2))
                .py(px(6.0))
                .rounded(px(radius::XS + 2.0))
                .cursor_pointer()
                .bg(if active { palette.accent_soft } else { gpui::transparent_black() })
                .hover(move |s| if active { s } else { s.bg(palette.hover_wash(is_dark)) })
                .on_click(move |_, _, cx| cb_sel(PopoverEvent::SetTranslation(id.clone()), cx))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(space::S2))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(space::S2))
                                .child(
                                    div()
                                        .font_family(theme::UI_FONT)
                                        .text_size(px(text::UI_STRONG.size))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(if active { palette.accent } else { palette.ink })
                                        .child(entry.meta.abbrev.clone()),
                                )
                                .when(!entry.is_local(), |this| this.child(Badge::subtle("Online", palette))),
                        )
                        .child(
                            div()
                                .font_family(theme::UI_FONT)
                                .text_size(px(text::CAPTION.size))
                                .text_color(palette.ink_2)
                                .child(entry.meta.name.clone()),
                        ),
                )
                .when(!active, |this| {
                    this.child(
                        Button::new(format!("tp-par-{id_par}"), if in_parallel { "−∥" } else { "+∥" }, theme)
                            .palette(palette, is_dark)
                            .kind(ButtonKind::Ghost)
                            .size(ButtonSize::Compact)
                            .selected(in_parallel)
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                cb_par(PopoverEvent::ToggleParallelTranslation(id_par.clone()), cx);
                            }),
                    )
                })
        }))
}

/// Floating Verse Context / Action Bar shown cleanly whenever one or more verses or words are selected.
#[allow(clippy::too_many_arguments)]
pub fn render_verse_action_bar(
    primary_verse: VerseRef,
    label: String,
    bookmarked: bool,
    has_note: bool,
    theme: Theme,
    palette: &'static Palette,
    on_event: impl Fn(PopoverEvent, &mut App) + 'static,
) -> impl IntoElement {
    let is_dark = theme.is_dark();
    let cb = Rc::new(on_event);

    div()
        .id("verse-action-bar")
        .absolute()
        .bottom(px(space::S6))
        .left_0()
        .right_0()
        .flex()
        .justify_center()
        .child(
            div()
                .px(px(space::S3))
                .py(px(space::S2))
                .rounded(px(radius::LG))
                .bg(palette.surface)
                .border_1()
                .border_color(palette.border)
                .shadow(palette.shadows.popover.to_vec())
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(space::S2))
                .occlude()
                .child(
                    div()
                        .font_family(theme::UI_FONT)
                        .text_size(px(text::SMALL.size))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.ink)
                        .pr(px(space::S1))
                        .child(label),
                )
                // 6 highlight swatches + clear
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .children(HighlightColor::ALL.into_iter().map(|c| {
                            let cb = cb.clone();
                            div()
                                .id(SharedString::from(format!("vm-hl-{}", c.name())))
                                .w(px(20.0))
                                .h(px(20.0))
                                .rounded_full()
                                .bg(palette.swatch(c))
                                .border_1()
                                .border_color(palette.border)
                                .cursor_pointer()
                                .on_click(move |_, _, cx| cb(PopoverEvent::Highlight(Some(c)), cx))
                        }))
                        .child(
                            Button::new("vm-hl-clear", "×", theme)
                                .palette(palette, is_dark)
                                .kind(ButtonKind::Ghost)
                                .size(ButtonSize::Compact)
                                .on_click({
                                    let cb = cb.clone();
                                    move |_, _, cx| cb(PopoverEvent::Highlight(None), cx)
                                }),
                        ),
                )
                .child(Divider::vertical(palette, 18.0))
                .child(
                    Button::new("vm-bm", if bookmarked { "Bookmarked" } else { "Bookmark" }, theme)
                        .palette(palette, is_dark)
                        .kind(ButtonKind::Ghost)
                        .size(ButtonSize::Compact)
                        .selected(bookmarked)
                        .on_click({
                            let cb = cb.clone();
                            move |_, _, cx| cb(PopoverEvent::ToggleBookmark, cx)
                        }),
                )
                .child(
                    Button::new("vm-note", if has_note { "Edit Note" } else { "Note" }, theme)
                        .palette(palette, is_dark)
                        .kind(ButtonKind::Ghost)
                        .size(ButtonSize::Compact)
                        .selected(has_note)
                        .on_click({
                            let cb = cb.clone();
                            move |_, _, cx| cb(PopoverEvent::OpenNote(primary_verse), cx)
                        }),
                )
                .child(
                    Button::new("vm-compare", "Compare", theme)
                        .palette(palette, is_dark)
                        .kind(ButtonKind::Ghost)
                        .size(ButtonSize::Compact)
                        .on_click({
                            let cb = cb.clone();
                            move |_, _, cx| cb(PopoverEvent::OpenCompare(primary_verse), cx)
                        }),
                )
                .child(
                    Button::new("vm-copy", "Copy", theme)
                        .palette(palette, is_dark)
                        .kind(ButtonKind::Ghost)
                        .size(ButtonSize::Compact)
                        .on_click({
                            let cb = cb.clone();
                            move |_, _, cx| cb(PopoverEvent::CopyWithRef, cx)
                        }),
                )
                .child(
                    Button::new("vm-share", "Share", theme)
                        .palette(palette, is_dark)
                        .kind(ButtonKind::Ghost)
                        .size(ButtonSize::Compact)
                        .on_click({
                            let cb = cb.clone();
                            move |_, _, cx| cb(PopoverEvent::ShareVerse(primary_verse), cx)
                        }),
                )
                .child(
                    Button::new("vm-present", "Present", theme)
                        .palette(palette, is_dark)
                        .kind(ButtonKind::Primary)
                        .size(ButtonSize::Compact)
                        .on_click(move |_, _, cx| cb(PopoverEvent::PresentVerse(primary_verse), cx)),
                ),
        )
}

/// Renders the Compare Popover showing `verse` across all installed translations.
pub fn render_compare_popover(
    verse: VerseRef,
    library: &Library,
    settings: &Settings,
    palette: &'static Palette,
    on_event: impl Fn(PopoverEvent, &mut App) + 'static,
) -> impl IntoElement {
    let theme = settings.theme;
    let is_dark = theme.is_dark();
    let cb = Rc::new(on_event);
    let ch = verse.chapter_idx();

    div()
        .id("compare-popover")
        .absolute()
        .top(px(space::S4))
        .right(px(space::S4))
        .w(px(420.0))
        .max_h(px(460.0))
        .rounded(px(radius::MD))
        .bg(palette.surface)
        .border_1()
        .border_color(palette.border)
        .shadow(palette.shadows.popover.to_vec())
        .flex()
        .flex_col()
        .overflow_hidden()
        .occlude()
        .child(
            div()
                .px(px(space::S4))
                .py(px(space::S3))
                .border_b_1()
                .border_color(palette.separator)
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .font_family(theme::UI_FONT)
                        .text_size(px(text::UI_TITLE.size))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.ink)
                        .child(format!("Compare {verse}")),
                )
                .child(
                    Button::new("cmp-close", "Done", theme)
                        .palette(palette, is_dark)
                        .kind(ButtonKind::Ghost)
                        .size(ButtonSize::Compact)
                        .on_click({
                            let cb = cb.clone();
                            move |_, _, cx| cb(PopoverEvent::Close, cx)
                        }),
                ),
        )
        .child(
            div()
                .id("cmp-rows")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p(px(space::S3))
                .flex()
                .flex_col()
                .gap(px(space::S3))
                .children(library.entries().iter().filter(|e| e.is_local()).map(|entry| {
                    let id = entry.meta.id.clone();
                    let id_par = id.clone();
                    let body = match library.chapter(&id, ch) {
                        Chapter::Ready(t) => {
                            t.find(verse).map(|v| v.text.to_string()).unwrap_or_else(|| "—".into())
                        }
                        Chapter::Pending => "Loading…".into(),
                        _ => "Unavailable".into(),
                    };
                    let cb_sw = cb.clone();
                    let cb_par = cb.clone();
                    div()
                        .p(px(space::S3))
                        .rounded(px(radius::SM))
                        .bg(palette.paper)
                        .border_1()
                        .border_color(palette.border)
                        .flex()
                        .flex_col()
                        .gap(px(space::S2))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .child(Badge::accent(entry.meta.abbrev.clone(), palette))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .gap(px(4.0))
                                        .child(
                                            Button::new(format!("cmp-use-{id}"), "Read", theme)
                                                .palette(palette, is_dark)
                                                .kind(ButtonKind::Ghost)
                                                .size(ButtonSize::Compact)
                                                .on_click(move |_, _, cx| {
                                                    cb_sw(PopoverEvent::SetTranslation(id.clone()), cx)
                                                }),
                                        )
                                        .child(
                                            Button::new(format!("cmp-par-{id_par}"), "+ Parallel", theme)
                                                .palette(palette, is_dark)
                                                .kind(ButtonKind::Ghost)
                                                .size(ButtonSize::Compact)
                                                .on_click(move |_, _, cx| {
                                                    cb_par(
                                                        PopoverEvent::ToggleParallelTranslation(
                                                            id_par.clone(),
                                                        ),
                                                        cx,
                                                    )
                                                }),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .font_family(theme::READING_FONT)
                                .text_size(px(text::SNIPPET.size))
                                .line_height(px(text::SNIPPET.line_height))
                                .text_color(palette.ink)
                                .child(body),
                        )
                })),
        )
}

/// Saves a note into [`StudyStore`] with [`note_save_failed`] verification.
pub fn persist_note_edit(
    study: &mut StudyStore,
    verse: VerseRef,
    draft: &str,
    saved_base: &str,
) -> Result<(), String> {
    let trimmed = draft.trim();
    let reported_ok = study.set_note_over(verse, trimmed, saved_base).ok();
    let stored = study.note(verse).map(|n| n.body.as_str()).unwrap_or("");
    if note_save_failed(stored, trimmed, saved_base, reported_ok) {
        Err("Could not save note — please try again.".into())
    } else {
        Ok(())
    }
}

/// Renders the anchored Note Popover with multi-line GPUI `TextInput`.
#[allow(clippy::too_many_arguments)]
pub fn render_note_popover(
    verse: VerseRef,
    note_input: &Entity<TextInput>,
    error: Option<&str>,
    theme: Theme,
    palette: &'static Palette,
    on_event: impl Fn(PopoverEvent, &mut App) + 'static,
) -> impl IntoElement {
    let is_dark = theme.is_dark();
    let cb = Rc::new(on_event);
    let input_save = note_input.clone();

    div()
        .id("note-popover")
        .absolute()
        .top(px(space::S4))
        .right(px(space::S4))
        .w(px(380.0))
        .rounded(px(radius::MD))
        .bg(palette.surface)
        .border_1()
        .border_color(palette.border)
        .shadow(palette.shadows.popover.to_vec())
        .p(px(space::S4))
        .flex()
        .flex_col()
        .gap(px(space::S3))
        .occlude()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .font_family(theme::UI_FONT)
                        .text_size(px(text::UI_TITLE.size))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.ink)
                        .child(format!("Note · {verse}")),
                )
                .child(
                    Button::new("note-close", "Close", theme)
                        .palette(palette, is_dark)
                        .kind(ButtonKind::Ghost)
                        .size(ButtonSize::Compact)
                        .on_click({
                            let cb = cb.clone();
                            move |_, _, cx| cb(PopoverEvent::Close, cx)
                        }),
                ),
        )
        .child(note_input.clone())
        .when_some(error.map(str::to_string), |this, err| {
            this.child(
                div()
                    .font_family(theme::UI_FONT)
                    .text_size(px(text::SMALL.size))
                    .text_color(palette.danger)
                    .child(err),
            )
        })
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    Button::new("note-delete", "Delete", theme)
                        .palette(palette, is_dark)
                        .kind(ButtonKind::Ghost)
                        .size(ButtonSize::Compact)
                        .on_click({
                            let cb = cb.clone();
                            move |_, _, cx| cb(PopoverEvent::DeleteNote(verse), cx)
                        }),
                )
                .child(
                    Button::new("note-save", "Save Note", theme)
                        .palette(palette, is_dark)
                        .kind(ButtonKind::Primary)
                        .size(ButtonSize::Compact)
                        .on_click(move |_, _, cx| {
                            let body = input_save.read(cx).value().to_string();
                            cb(PopoverEvent::SaveNote(verse, body), cx);
                        }),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn note_popover_saves_updates_and_deletes_in_study_store() {
        let mut study = StudyStore::open_in_memory().unwrap();
        let v = VerseRef::new(BookId(42), 3, 16);
        assert!(persist_note_edit(&mut study, v, "Grace and truth", "").is_ok());
        assert_eq!(study.note(v).map(|n| n.body.as_str()), Some("Grace and truth"));

        assert!(persist_note_edit(&mut study, v, "Updated note", "Grace and truth").is_ok());
        assert_eq!(study.note(v).map(|n| n.body.as_str()), Some("Updated note"));

        assert!(persist_note_edit(&mut study, v, "", "Updated note").is_ok());
        assert!(study.note(v).is_none());
    }
}
