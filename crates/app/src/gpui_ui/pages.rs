//! Main-area Study pages in GPUI: Translations, Bookmarks, Highlights, Notes, History, and Sermons.
//!
//! All six pages share a responsive Taffy Flexbox page shell (`Literata` 28/36 header + subtitle,
//! live toolbar search filtering, scrollable content area, and a design-system empty state) with
//! zero hardcoded pixel coordinates.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use bible_core::books::{BookId, ChapterIdx, VerseRef};
use bible_core::bundled;
use bible_core::library::{Entry, EntryKind, Library};
use bible_core::study::{Bookmark, Highlight, HighlightColor, Note, ReadingSession, StudyStore};
use gpui::{App, Context, Entity, FontWeight, IntoElement, SharedString, div, prelude::*, px};

use crate::app::Settings;
use crate::gpui_ui::primitives::{Badge, Button, ButtonKind, ButtonSize, Divider, Keycap};
use crate::gpui_ui::text_input::{TextInput, TextInputEvent};
use crate::gpui_ui::theme::{self, Palette, Theme, radius, space, text};
use crate::pages::Page;
use crate::sermon::{self, SermonSummary, TranscriptItem};
use crate::time;

const DAY_SECS: i64 = 86_400;

/// Filter chip on the Translations page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TranslationFilter {
    #[default]
    All,
    Bundled,
    Imported,
    Online,
}

/// Sort order on the Translations page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TranslationSort {
    #[default]
    Kind,
    Name,
}

/// Time range filter on the History page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HistoryRange {
    Today,
    #[default]
    Week,
    All,
}

/// Actions emitted by interactive controls across the Study pages.
#[derive(Debug, Clone)]
pub enum PageEvent {
    BackToReader,
    Jump(ChapterIdx, u8),
    SetTranslationFilter(TranslationFilter),
    ToggleTranslationSort,
    SelectTranslation(String),
    ActivateTranslation(String),
    ToggleParallelTranslation(String),
    RemoveTranslation(String),
    OpenTranslationSettings,
    RemoveBookmark(VerseRef),
    SetHighlightFilter(Option<HighlightColor>),
    RemoveHighlight(VerseRef, u32),
    SelectNote(VerseRef),
    SaveNote(VerseRef, String),
    DeleteNote(VerseRef),
    SetHistoryRange(HistoryRange),
    ClearHistory(i64),
    SelectSermon(PathBuf),
    ToggleSermonRecording,
    StartBatchTranscription(PathBuf),
    CancelBatchTranscription,
    SaveSermonTitle(PathBuf, String),
    ExportSermonMarkdown(PathBuf),
    ExportSermonText(PathBuf),
    PresentVerse(VerseRef),
    RequestDeleteSermon(PathBuf),
    CancelDeleteSermon,
    DeleteSermon(PathBuf),
}

/// Live sermon recording & batch transcription snapshot passed into the Sermons page.
#[derive(Debug, Clone, Default)]
pub struct SermonLiveStatus {
    pub is_recording: bool,
    pub recording_elapsed_secs: f64,
    pub recording_parts: u32,
    pub batch_summary: Option<String>,
    pub batch_fraction: f32,
    pub active_batch_dir: Option<PathBuf>,
}

type PageCallback = Rc<dyn Fn(PageEvent, &mut App)>;

type CachedTranscript = (PathBuf, Option<(bool, Vec<TranscriptItem>)>);

/// Persistent UI state for the six GPUI Study pages.
pub struct StudyPagesState {
    lists: [gpui::ListState; 5],
    pub list_height: gpui::Pixels,
    pub catalog: Vec<SermonSummary>,
    pub transcript: Option<CachedTranscript>,
    pub translation_filter: TranslationFilter,
    pub translation_sort: TranslationSort,
    pub selected_translation: Option<String>,
    pub highlight_filter: Option<HighlightColor>,
    pub selected_note: Option<VerseRef>,
    pub note_saved_base: String,
    pub note_error: Option<String>,
    pub note_editor: Entity<TextInput>,
    pub history_range: HistoryRange,
    pub selected_sermon: Option<PathBuf>,
    pub sermon_title_editor: Entity<TextInput>,
    pub confirm_delete_sermon: Option<PathBuf>,
}

impl StudyPagesState {
    pub fn new(theme: Theme, cx: &mut App) -> Self {
        let note_editor =
            cx.new(|cx| TextInput::new("Write a study note for this verse…", theme, cx).multiline(true));
        let sermon_title_editor = cx.new(|cx| TextInput::new("Sermon title…", theme, cx));
        Self {
            translation_filter: TranslationFilter::All,
            translation_sort: TranslationSort::Kind,
            selected_translation: None,
            highlight_filter: None,
            selected_note: None,
            note_saved_base: String::new(),
            note_error: None,
            note_editor,
            history_range: HistoryRange::Week,
            lists: std::array::from_fn(|_| gpui::ListState::new(0, gpui::ListAlignment::Top, px(240.))),
            list_height: px(480.),
            catalog: vec![],
            transcript: None,
            selected_sermon: None,
            sermon_title_editor,
            confirm_delete_sermon: None,
        }
    }

    fn rows<T: 'static, R: IntoElement + 'static>(
        &self,
        index: usize,
        rows: Vec<T>,
        render: impl Fn(&T) -> R + 'static,
    ) -> gpui::AnyElement {
        let state = &self.lists[index];
        if state.item_count() != rows.len() {
            state.reset(rows.len());
        }
        if rows.len() < 16 {
            return div()
                .flex()
                .flex_col()
                .gap(px(space::S2))
                .children(rows.iter().map(render))
                .into_any_element();
        }
        gpui::list(state.clone(), move |i, _, _| {
            div().pb(px(space::S2)).child(render(&rows[i])).into_any_element()
        })
        .w_full()
        .h(self.list_height)
        .into_any_element()
    }

    pub fn set_theme(&self, theme: Theme, cx: &mut App) {
        self.note_editor.update(cx, |i, cx| i.set_theme(theme, cx));
        self.sermon_title_editor.update(cx, |i, cx| i.set_theme(theme, cx));
    }

    pub fn select_sermon(&mut self, dir: PathBuf, cx: &mut App) {
        let title = self
            .catalog
            .iter()
            .find(|s| s.dir == dir)
            .map(|s| s.title.clone())
            .unwrap_or_else(|| sermon::load_title(&dir));
        self.selected_sermon = Some(dir);
        self.confirm_delete_sermon = None;
        self.sermon_title_editor.update(cx, |ed, cx| ed.set_value(title, cx));
    }

    pub fn subscribe_note_editor<V: 'static>(
        &self,
        cx: &mut Context<V>,
        handler: impl Fn(&mut V, &TextInputEvent, &mut Context<V>) + 'static,
    ) -> gpui::Subscription {
        cx.subscribe(&self.note_editor, move |this, _, ev, cx| handler(this, ev, cx))
    }

    /// Selects a note and loads its persisted text into the multi-line GPUI editor.
    pub fn select_note(&mut self, vref: VerseRef, study: &StudyStore, cx: &mut App) {
        let body = study.note(vref).map(|n| n.body.clone()).unwrap_or_default();
        self.selected_note = Some(vref);
        self.note_saved_base = body.clone();
        self.note_error = None;
        self.note_editor.update(cx, |editor, cx| editor.set_value(body, cx));
    }

    /// Ensures the Notes page has an active selection when notes exist.
    pub fn ensure_note_selected(&mut self, study: &StudyStore, cx: &mut App) {
        if let Some(vref) = self.selected_note
            && study.note(vref).is_some()
        {
            return;
        }
        if let Some((first, _)) = study.notes().into_iter().next() {
            self.select_note(first, study, cx);
        } else {
            self.selected_note = None;
            self.note_saved_base.clear();
            self.note_error = None;
            self.note_editor.update(cx, |editor, cx| editor.set_value("", cx));
        }
    }

    /// Renders whichever Study page is currently active (`page != Page::Reader`).
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &self,
        page: Page,
        query: &str,
        cx: &App,
        library: &Library,
        study: &StudyStore,
        settings: &Settings,
        sermon_live: &SermonLiveStatus,
        palette: &'static Palette,
        on_event: impl Fn(PageEvent, &mut App) + 'static,
    ) -> impl IntoElement {
        let cb: PageCallback = Rc::new(on_event);
        match page {
            Page::Translations => {
                self.render_translations(query, library, settings, palette, cb).into_any_element()
            }
            Page::Bookmarks => {
                self.render_bookmarks(query, library, study, settings, palette, cb).into_any_element()
            }
            Page::Highlights => {
                self.render_highlights(query, library, study, settings, palette, cb).into_any_element()
            }
            Page::Notes => {
                self.render_notes(query, cx, library, study, settings, palette, cb).into_any_element()
            }
            Page::History => {
                self.render_history(query, library, study, settings, palette, cb).into_any_element()
            }
            Page::Sermons => {
                self.render_sermons(query, cx, library, settings, sermon_live, palette, cb).into_any_element()
            }
            Page::Reader => div().into_any_element(),
        }
    }

    fn render_translations(
        &self,
        query: &str,
        library: &Library,
        settings: &Settings,
        palette: &'static Palette,
        cb: PageCallback,
    ) -> impl IntoElement {
        let entries: Vec<Arc<Entry>> = library.entries().to_vec();
        let count_kind = |f: TranslationFilter| {
            entries.iter().filter(|e| f == TranslationFilter::All || entry_filter(e) == f).count()
        };
        let (nb, ni, no) = (
            count_kind(TranslationFilter::Bundled),
            count_kind(TranslationFilter::Imported),
            count_kind(TranslationFilter::Online),
        );
        let mut parts = Vec::new();
        for (n, label) in [(nb, "bundled"), (ni, "imported"), (no, "online")] {
            if n > 0 {
                parts.push(format!("{n} {label}"));
            }
        }
        let subtitle = format!("{} installed · {}", entries.len(), parts.join(", "));
        let shown = filter_translations(&entries, self.translation_filter, self.translation_sort, query);
        let selected_id = self
            .selected_translation
            .as_deref()
            .filter(|id| shown.iter().any(|e| e.meta.id == *id))
            .or_else(|| shown.iter().find(|e| e.meta.id == settings.translation).map(|e| e.meta.id.as_str()))
            .or_else(|| shown.first().map(|e| e.meta.id.as_str()))
            .map(str::to_string);
        let inspected = selected_id.as_deref().and_then(|id| library.get(id)).cloned();
        let is_dark = settings.theme.is_dark();
        let theme = settings.theme;

        let cb_api = cb.clone();
        let right_actions = div().flex().flex_row().items_center().gap(px(space::S2)).child(
            Button::new("trans-add-api", "Add API Key…", theme)
                .kind(ButtonKind::Primary)
                .size(ButtonSize::Compact)
                .on_click(move |_, _, cx| cb_api(PageEvent::OpenTranslationSettings, cx)),
        );

        let cb_sort = cb.clone();
        let sort_label = match self.translation_sort {
            TranslationSort::Kind => "Sort: Kind",
            TranslationSort::Name => "Sort: Name",
        };
        let filter_row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(space::S2))
            .child(
                div().flex().flex_row().flex_wrap().items_center().gap(px(space::S1)).children(
                    [
                        (TranslationFilter::All, "All", entries.len()),
                        (TranslationFilter::Bundled, "Bundled", nb),
                        (TranslationFilter::Imported, "Imported", ni),
                        (TranslationFilter::Online, "Online", no),
                    ]
                    .into_iter()
                    .map(|(f, label, count)| {
                        let cb_f = cb.clone();
                        let active = self.translation_filter == f;
                        Button::new(
                            SharedString::from(format!("tr-filter-{label}")),
                            format!("{label} ({count})"),
                            theme,
                        )
                        .kind(ButtonKind::Ghost)
                        .selected(active)
                        .size(ButtonSize::Compact)
                        .on_click(move |_, _, cx| cb_f(PageEvent::SetTranslationFilter(f), cx))
                    }),
                ),
            )
            .child(
                Button::new("tr-sort-toggle", sort_label, theme)
                    .kind(ButtonKind::Ghost)
                    .size(ButtonSize::Compact)
                    .on_click(move |_, _, cx| cb_sort(PageEvent::ToggleTranslationSort, cx)),
            );

        let body = if shown.is_empty() {
            render_empty_state(
                "Aa",
                "No matching translations",
                "Try a different filter or clear the search field.",
                None,
                &[],
                palette,
            )
            .into_any_element()
        } else {
            let list = div().flex_1().min_w(px(320.0)).flex().flex_col().gap(px(space::S2)).children(
                shown.into_iter().map(|entry| {
                    let id = entry.meta.id.clone();
                    let id_sel = id.clone();
                    let id_read = id.clone();
                    let id_par = id.clone();
                    let id_rem = id.clone();
                    let cb_sel = cb.clone();
                    let cb_read = cb.clone();
                    let cb_par = cb.clone();
                    let cb_rem = cb.clone();
                    let is_active = id == settings.translation;
                    let is_parallel = settings.parallel.contains(&id);
                    let is_selected = selected_id.as_deref() == Some(id.as_str());
                    let can_remove = !matches!(entry.kind, EntryKind::Bundled(_));
                    let kind_badge = match entry.kind {
                        EntryKind::Bundled(_) => "Bundled",
                        EntryKind::Imported(_) => "Imported",
                        EntryKind::Online(_) => "Online",
                    };

                    div()
                        .id(SharedString::from(format!("tr-row-{id}")))
                        .p(px(space::S3))
                        .rounded(px(radius::MD))
                        .bg(if is_selected { palette.accent_soft } else { palette.surface })
                        .border_1()
                        .border_color(if is_selected { palette.accent } else { palette.border })
                        .cursor_pointer()
                        .hover(move |s| if is_selected { s } else { s.bg(palette.hover_wash(is_dark)) })
                        .on_click(move |_, _, cx| cb_sel(PageEvent::SelectTranslation(id_sel.clone()), cx))
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(space::S3))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(200.0))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(space::S3))
                                .child(
                                    div()
                                        .w(px(48.0))
                                        .h(px(34.0))
                                        .rounded(px(radius::SM))
                                        .bg(if is_active { palette.accent } else { palette.fill })
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .font_family(theme::UI_FONT)
                                        .text_size(px(text::LABEL.size))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(if is_active { palette.on_accent } else { palette.ink })
                                        .child(entry.meta.abbrev.clone()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .flex_wrap()
                                                .items_center()
                                                .gap(px(space::S2))
                                                .child(
                                                    div()
                                                        .font_family(theme::UI_FONT)
                                                        .text_size(px(text::UI_STRONG.size))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(palette.ink)
                                                        .child(entry.meta.name.clone()),
                                                )
                                                .child(Badge::subtle(kind_badge, palette))
                                                .when(is_active, |this| {
                                                    this.child(Badge::accent("Active", palette))
                                                }),
                                        )
                                        .child(
                                            div()
                                                .font_family(theme::UI_FONT)
                                                .text_size(px(text::SMALL.size))
                                                .text_color(palette.ink_2)
                                                .child(translation_description(&entry)),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(space::S1))
                                .when(!is_active, |this| {
                                    this.child(
                                        Button::new(
                                            SharedString::from(format!("tr-use-{id}")),
                                            "Read",
                                            theme,
                                        )
                                        .kind(ButtonKind::Secondary)
                                        .size(ButtonSize::Compact)
                                        .on_click(move |_, _, cx| {
                                            cb_read(PageEvent::ActivateTranslation(id_read.clone()), cx)
                                        }),
                                    )
                                })
                                .when(!is_active, |this| {
                                    this.child(
                                        Button::new(
                                            SharedString::from(format!("tr-par-{id}")),
                                            if is_parallel { "✓ Parallel" } else { "+ Parallel" },
                                            theme,
                                        )
                                        .kind(ButtonKind::Ghost)
                                        .selected(is_parallel)
                                        .size(ButtonSize::Compact)
                                        .on_click(move |_, _, cx| {
                                            cb_par(PageEvent::ToggleParallelTranslation(id_par.clone()), cx)
                                        }),
                                    )
                                })
                                .when(can_remove, |this| {
                                    this.child(
                                        Button::new(
                                            SharedString::from(format!("tr-rem-{id}")),
                                            "Remove",
                                            theme,
                                        )
                                        .kind(ButtonKind::Danger)
                                        .size(ButtonSize::Compact)
                                        .on_click(move |_, _, cx| {
                                            cb_rem(PageEvent::RemoveTranslation(id_rem.clone()), cx)
                                        }),
                                    )
                                }),
                        )
                }),
            );

            let inspector = inspected.map(|entry| {
                let id = entry.meta.id.clone();
                let is_active = id == settings.translation;
                let cb_open = cb.clone();
                let id_open = id.clone();
                div()
                    .w(px(280.0))
                    .flex_shrink_0()
                    .p(px(space::S4))
                    .rounded(px(radius::LG))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .flex()
                    .flex_col()
                    .gap(px(space::S3))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(space::S1))
                            .child(
                                div()
                                    .font_family(theme::READING_FONT)
                                    .text_size(px(text::SUBTITLE.size))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.ink)
                                    .child(entry.meta.name.clone()),
                            )
                            .child(
                                div()
                                    .font_family(theme::UI_FONT)
                                    .text_size(px(text::SMALL.size))
                                    .text_color(palette.ink_2)
                                    .child(translation_description(&entry)),
                            ),
                    )
                    .child(Divider::horizontal(palette))
                    .child(inspector_row("Abbreviation", entry.meta.abbrev.clone(), palette))
                    .child(inspector_row(
                        "Language",
                        language_name(&entry.meta.language).to_string(),
                        palette,
                    ))
                    .child(inspector_row("Features", translation_features(&entry), palette))
                    .child(inspector_row("License", entry.copyright(), palette))
                    .when(!is_active, |this| {
                        this.child(
                            Button::new("tr-insp-read", "Switch to Translation", theme)
                                .kind(ButtonKind::Primary)
                                .size(ButtonSize::Regular)
                                .on_click(move |_, _, cx| {
                                    cb_open(PageEvent::ActivateTranslation(id_open.clone()), cx)
                                }),
                        )
                    })
            });

            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_start()
                .gap(px(space::S6))
                .child(list)
                .when_some(inspector, |this, card| this.child(card))
                .into_any_element()
        };

        render_page_shell(
            "Translations",
            subtitle,
            Some(right_actions.into_any_element()),
            Some(filter_row.into_any_element()),
            body,
            theme,
            palette,
            cb,
        )
    }

    fn render_bookmarks(
        &self,
        query: &str,
        library: &Library,
        study: &StudyStore,
        settings: &Settings,
        palette: &'static Palette,
        cb: PageCallback,
    ) -> impl IntoElement {
        let all = study.bookmarks();
        let filtered = filter_bookmarks(&all, library, &settings.translation, query);
        let subtitle = match all.len() {
            0 => "Save verses you want to return to".to_string(),
            1 => "1 saved verse".to_string(),
            n => format!("{n} saved verses"),
        };

        let theme = settings.theme;
        let body = if all.is_empty() {
            let cb_open = cb.clone();
            let john_1 = ChapterIdx::new(BookId(42), 1).unwrap_or(ChapterIdx(0));
            render_empty_state(
                "★",
                "No bookmarks yet",
                "Press B while reading or click a verse to bookmark passages you want to keep close.",
                Some(
                    Button::new("bm-empty-john", "Open John 1", theme)
                        .kind(ButtonKind::Primary)
                        .on_click(move |_, _, cx| cb_open(PageEvent::Jump(john_1, 1), cx))
                        .into_any_element(),
                ),
                &[("B", "Bookmark verse")],
                palette,
            )
            .into_any_element()
        } else if filtered.is_empty() {
            render_empty_state(
                "★",
                "No matching bookmarks",
                "No saved bookmarks matched your search filter.",
                None,
                &[],
                palette,
            )
            .into_any_element()
        } else {
            let rows = filtered
                .into_iter()
                .map(|(v, h, snippet)| {
                    (v, h.clone(), snippet, format_verse_ref(library, &settings.translation, v))
                })
                .collect();
            let cb_rows = cb.clone();
            self.rows(0, rows, move |(vref, bm, snippet, ref_label)| {
                let cb = &cb_rows;
                let vref = *vref;
                let snippet = snippet.clone();
                let cb_jump = cb.clone();
                let cb_rem = cb.clone();
                let ref_label = ref_label.clone();
                let vkey = verse_key(vref);
                div()
                    .id(SharedString::from(format!("bm-row-{vkey}")))
                    .p(px(space::S4))
                    .rounded(px(radius::MD))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .flex()
                    .flex_col()
                    .gap(px(space::S2))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(px(space::S2))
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
                                            .text_color(palette.accent)
                                            .child(ref_label),
                                    )
                                    .when(!bm.label.trim().is_empty(), |this| {
                                        this.child(Badge::subtle(bm.label.clone(), palette))
                                    })
                                    .child(
                                        div()
                                            .font_family(theme::UI_FONT)
                                            .text_size(px(text::CAPTION.size))
                                            .text_color(palette.ink_3)
                                            .child(time::ago(bm.created)),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(space::S1))
                                    .child(
                                        Button::new(
                                            SharedString::from(format!("bm-open-{vkey}")),
                                            "Open",
                                            theme,
                                        )
                                        .kind(ButtonKind::Secondary)
                                        .size(ButtonSize::Compact)
                                        .on_click(move |_, _, cx| {
                                            cb_jump(PageEvent::Jump(vref.chapter_idx(), vref.verse), cx)
                                        }),
                                    )
                                    .child(
                                        Button::new(
                                            SharedString::from(format!("bm-del-{vkey}")),
                                            "Remove",
                                            theme,
                                        )
                                        .kind(ButtonKind::Ghost)
                                        .size(ButtonSize::Compact)
                                        .on_click(move |_, _, cx| {
                                            cb_rem(PageEvent::RemoveBookmark(vref), cx)
                                        }),
                                    ),
                            ),
                    )
                    .when_some(snippet, |this, text_body| {
                        this.child(
                            div()
                                .font_family(theme::READING_FONT)
                                .text_size(px(text::SNIPPET.size))
                                .line_height(px(text::SNIPPET.line_height))
                                .text_color(palette.ink)
                                .child(text_body),
                        )
                    })
            })
        };

        render_page_shell("Bookmarks", subtitle, None, None, body, theme, palette, cb)
    }

    fn render_highlights(
        &self,
        query: &str,
        library: &Library,
        study: &StudyStore,
        settings: &Settings,
        palette: &'static Palette,
        cb: PageCallback,
    ) -> impl IntoElement {
        let all = study.highlights_dated();
        let filtered = filter_highlights(&all, self.highlight_filter, library, &settings.translation, query);
        let subtitle = match all.len() {
            0 => "Color passages as you read".to_string(),
            1 => "1 highlighted passage".to_string(),
            n => format!("{n} highlighted passages"),
        };

        let theme = settings.theme;
        let cb_all = cb.clone();
        let filter_row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(space::S1))
            .child(
                Button::new("hl-filter-all", format!("All ({})", all.len()), theme)
                    .kind(ButtonKind::Ghost)
                    .selected(self.highlight_filter.is_none())
                    .size(ButtonSize::Compact)
                    .on_click(move |_, _, cx| cb_all(PageEvent::SetHighlightFilter(None), cx)),
            )
            .children(HighlightColor::ALL.into_iter().map(|c| {
                let count = all.iter().filter(|(_, h)| h.color == c).count();
                let active = self.highlight_filter == Some(c);
                let cb_c = cb.clone();
                let swatch = palette.highlight(c);
                div()
                    .id(SharedString::from(format!("hl-chip-{}", c.name())))
                    .px(px(space::S2 + 2.0))
                    .py(px(space::S1))
                    .rounded(px(radius::PILL))
                    .cursor_pointer()
                    .bg(if active { palette.accent_soft } else { palette.fill })
                    .border_1()
                    .border_color(if active { palette.accent } else { palette.border })
                    .on_click(move |_, _, cx| cb_c(PageEvent::SetHighlightFilter(Some(c)), cx))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(space::S1 + 2.0))
                    .child(div().w(px(10.0)).h(px(10.0)).rounded(px(radius::PILL)).bg(swatch))
                    .child(
                        div()
                            .font_family(theme::UI_FONT)
                            .text_size(px(text::SMALL.size))
                            .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                            .text_color(if active { palette.accent } else { palette.ink_2 })
                            .child(format!("{} ({count})", settings.highlight_name(c))),
                    )
            }));

        let body =
            if all.is_empty() {
                let cb_open = cb.clone();
                let john_1 = ChapterIdx::new(BookId(42), 1).unwrap_or(ChapterIdx(0));
                render_empty_state(
                    "🖍",
                    "No highlights yet",
                    "Select any verse or drag across words in the reader, then press 1–6 to color it.",
                    Some(
                        Button::new("hl-empty-john", "Open John 1", theme)
                            .kind(ButtonKind::Primary)
                            .on_click(move |_, _, cx| cb_open(PageEvent::Jump(john_1, 1), cx))
                            .into_any_element(),
                    ),
                    &[("1–6", "Highlight color"), ("0", "Clear")],
                    palette,
                )
                .into_any_element()
            } else if filtered.is_empty() {
                render_empty_state(
                    "🖍",
                    "No matching highlights",
                    "Try another highlight color or clear your search filter.",
                    None,
                    &[],
                    palette,
                )
                .into_any_element()
            } else {
                let rows = filtered
                    .into_iter()
                    .map(|(v, h, snippet)| {
                        (
                            v,
                            h.clone(),
                            snippet,
                            format_verse_ref(library, &settings.translation, v),
                            settings.highlight_name(h.color).to_string(),
                        )
                    })
                    .collect();
                let cb_rows = cb.clone();
                self.rows(1, rows, move |(vref, hl, snippet, ref_label, color_name)| {
                    let cb = &cb_rows;
                    let vref = *vref;
                    let snippet = snippet.clone();
                    let cb_jump = cb.clone();
                    let cb_rem = cb.clone();
                    let ref_label = ref_label.clone();
                    let start = hl.start;
                    let swatch = palette.highlight(hl.color);
                    let color_name = color_name.clone();
                    let vkey = verse_key(vref);
                    div()
                        .id(SharedString::from(format!("hl-row-{vkey}-{start}")))
                        .rounded(px(radius::MD))
                        .bg(palette.surface)
                        .border_1()
                        .border_color(palette.border)
                        .overflow_hidden()
                        .flex()
                        .flex_row()
                        .child(div().w(px(5.0)).flex_shrink_0().bg(swatch))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .p(px(space::S4))
                                .flex()
                                .flex_col()
                                .gap(px(space::S2))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .flex_wrap()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(space::S2))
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
                                                        .text_color(palette.ink)
                                                        .child(ref_label),
                                                )
                                                .child(Badge::subtle(color_name, palette))
                                                .child(
                                                    div()
                                                        .font_family(theme::UI_FONT)
                                                        .text_size(px(text::CAPTION.size))
                                                        .text_color(palette.ink_3)
                                                        .child(time::ago(hl.edited)),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(space::S1))
                                                .child(
                                                    Button::new(
                                                        SharedString::from(format!("hl-open-{vkey}-{start}")),
                                                        "Open",
                                                        theme,
                                                    )
                                                    .kind(ButtonKind::Secondary)
                                                    .size(ButtonSize::Compact)
                                                    .on_click(move |_, _, cx| {
                                                        cb_jump(
                                                            PageEvent::Jump(vref.chapter_idx(), vref.verse),
                                                            cx,
                                                        )
                                                    }),
                                                )
                                                .child(
                                                    Button::new(
                                                        SharedString::from(format!("hl-del-{vkey}-{start}")),
                                                        "Remove",
                                                        theme,
                                                    )
                                                    .kind(ButtonKind::Ghost)
                                                    .size(ButtonSize::Compact)
                                                    .on_click(move |_, _, cx| {
                                                        cb_rem(PageEvent::RemoveHighlight(vref, start), cx)
                                                    }),
                                                ),
                                        ),
                                )
                                .when_some(snippet, |this, text_body| {
                                    this.child(
                                        div()
                                            .font_family(theme::READING_FONT)
                                            .text_size(px(text::SNIPPET.size))
                                            .line_height(px(text::SNIPPET.line_height))
                                            .text_color(palette.ink)
                                            .child(text_body),
                                    )
                                }),
                        )
                })
            };

        render_page_shell(
            "Highlights",
            subtitle,
            None,
            if all.is_empty() { None } else { Some(filter_row.into_any_element()) },
            body,
            theme,
            palette,
            cb,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_notes(
        &self,
        query: &str,
        cx: &App,
        library: &Library,
        study: &StudyStore,
        settings: &Settings,
        palette: &'static Palette,
        cb: PageCallback,
    ) -> impl IntoElement {
        let all = study.notes();
        let filtered = filter_notes(&all, library, &settings.translation, query);
        let subtitle = match all.len() {
            0 => "Capture thoughts beside any verse".to_string(),
            1 => "1 study note".to_string(),
            n => format!("{n} study notes"),
        };
        let is_dark = settings.theme.is_dark();
        let theme = settings.theme;

        let body = if all.is_empty() {
            let cb_open = cb.clone();
            let john_1 = ChapterIdx::new(BookId(42), 1).unwrap_or(ChapterIdx(0));
            render_empty_state(
                "✎",
                "No notes yet",
                "Select a verse in the reader and click Note to attach study notes that stay with the passage across translations.",
                Some(
                    Button::new("note-empty-john", "Open John 1", theme)
                        .kind(ButtonKind::Primary)
                        .on_click(move |_, _, cx| cb_open(PageEvent::Jump(john_1, 1), cx))
                        .into_any_element(),
                ),
                &[("Click verse", "Open verse action bar")],
                palette,
            )
            .into_any_element()
        } else if filtered.is_empty() {
            render_empty_state(
                "✎",
                "No matching notes",
                "No study notes matched your search filter.",
                None,
                &[],
                palette,
            )
            .into_any_element()
        } else {
            // Only keep the editor bound to the explicitly selected note while it remains visible;
            // never silently rebind to a different filtered note while holding another note's draft.
            let active_vref = self.selected_note.filter(|v| filtered.iter().any(|(rv, _)| rv == v));

            let rows = filtered
                .into_iter()
                .map(|(v, n)| {
                    (
                        v,
                        n.updated,
                        n.body.lines().next().unwrap_or("").chars().take(72).collect::<String>(),
                        format_verse_ref(library, &settings.translation, v),
                    )
                })
                .collect();
            let cb_rows = cb.clone();
            let list_pane = div().w(px(280.)).flex_shrink_0().child(self.rows(
                2,
                rows,
                move |(vref, updated, preview, ref_label)| {
                    let cb_sel = cb_rows.clone();
                    let vref = *vref;
                    let selected = active_vref == Some(vref);
                    let preview = preview.clone();
                    let ref_label = ref_label.clone();
                    let vkey = verse_key(vref);
                    div()
                        .id(SharedString::from(format!("note-item-{vkey}")))
                        .p(px(space::S3))
                        .rounded(px(radius::MD))
                        .cursor_pointer()
                        .bg(if selected { palette.accent_soft } else { palette.surface })
                        .border_1()
                        .border_color(if selected { palette.accent } else { palette.border })
                        .hover(move |s| if selected { s } else { s.bg(palette.hover_wash(is_dark)) })
                        .on_click(move |_, _, cx| cb_sel(PageEvent::SelectNote(vref), cx))
                        .flex()
                        .flex_col()
                        .gap(px(space::S1))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .font_family(theme::UI_FONT)
                                        .text_size(px(text::UI_STRONG.size))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(if selected { palette.accent } else { palette.ink })
                                        .child(ref_label),
                                )
                                .child(
                                    div()
                                        .font_family(theme::UI_FONT)
                                        .text_size(px(text::CAPTION.size))
                                        .text_color(palette.ink_3)
                                        .child(time::ago(*updated)),
                                ),
                        )
                        .child(
                            div()
                                .font_family(theme::UI_FONT)
                                .text_size(px(text::SMALL.size))
                                .text_color(palette.ink_2)
                                .child(preview),
                        )
                },
            ));

            let editor_pane = if let Some(vref) = active_vref {
                let ref_label = format_verse_ref(library, &settings.translation, vref);
                let verse_text = verse_snippet(library, &settings.translation, vref);
                let current_val = self.note_editor.read(cx).value().to_string();
                let dirty = current_val != self.note_saved_base;
                let cb_save = cb.clone();
                let cb_jump = cb.clone();
                let cb_del = cb.clone();
                let editor_entity = self.note_editor.clone();
                div()
                    .flex_1()
                    .min_w(px(320.0))
                    .p(px(space::S4))
                    .rounded(px(radius::LG))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .flex()
                    .flex_col()
                    .gap(px(space::S3))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(px(space::S2))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(space::S2))
                                    .child(
                                        div()
                                            .font_family(theme::READING_FONT)
                                            .text_size(px(text::SUBTITLE.size))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette.ink)
                                            .child(ref_label),
                                    )
                                    .child(Badge::subtle(if dirty { "Unsaved" } else { "Saved" }, palette)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(space::S1))
                                    .child(
                                        Button::new("note-open-verse", "Open Verse", theme)
                                            .kind(ButtonKind::Secondary)
                                            .size(ButtonSize::Compact)
                                            .on_click(move |_, _, cx| {
                                                cb_jump(PageEvent::Jump(vref.chapter_idx(), vref.verse), cx)
                                            }),
                                    )
                                    .child(
                                        Button::new("note-delete", "Delete", theme)
                                            .kind(ButtonKind::Danger)
                                            .size(ButtonSize::Compact)
                                            .on_click(move |_, _, cx| {
                                                cb_del(PageEvent::DeleteNote(vref), cx)
                                            }),
                                    ),
                            ),
                    )
                    .when_some(verse_text, |this, snippet| {
                        this.child(
                            div()
                                .p(px(space::S3))
                                .rounded(px(radius::SM))
                                .bg(palette.fill)
                                .font_family(theme::READING_FONT)
                                .text_size(px(text::SNIPPET.size))
                                .line_height(px(text::SNIPPET.line_height))
                                .text_color(palette.ink_2)
                                .child(snippet),
                        )
                    })
                    .child(div().min_h(px(180.0)).child(self.note_editor.clone()))
                    .when_some(self.note_error.clone(), |this, err| {
                        this.child(
                            div()
                                .font_family(theme::UI_FONT)
                                .text_size(px(text::SMALL.size))
                                .text_color(palette.danger)
                                .child(err),
                        )
                    })
                    .child(
                        div().flex().flex_row().items_center().justify_end().gap(px(space::S2)).child(
                            Button::new("note-save-btn", "Save Note", theme)
                                .kind(ButtonKind::Primary)
                                .size(ButtonSize::Regular)
                                .on_click(move |_, _, cx| {
                                    let body = editor_entity.read(cx).value().to_string();
                                    cb_save(PageEvent::SaveNote(vref, body), cx);
                                }),
                        ),
                    )
            } else {
                div().flex_1()
            };

            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_start()
                .gap(px(space::S4))
                .child(list_pane)
                .child(editor_pane)
                .into_any_element()
        };

        render_page_shell("Notes", subtitle, None, None, body, theme, palette, cb)
    }

    fn render_history(
        &self,
        query: &str,
        library: &Library,
        study: &StudyStore,
        settings: &Settings,
        palette: &'static Palette,
        cb: PageCallback,
    ) -> impl IntoElement {
        let now = bible_core::study::now();
        let today = time::day_start(now);
        let all_sessions = study.reading_since(0);
        let since = match self.history_range {
            HistoryRange::Today => today,
            HistoryRange::Week => today - 6 * DAY_SECS,
            HistoryRange::All => 0,
        };
        let in_range = study.reading_since(since);
        let filtered = filter_history(&in_range, library, query);
        let total_secs: u32 = filtered.iter().map(|s| s.seconds).sum();
        let subtitle = if all_sessions.is_empty() {
            "Everything you've read, newest first".to_string()
        } else {
            format!(
                "{} sessions · {} read",
                filtered.len(),
                time::duration(total_secs.max(if filtered.is_empty() { 0 } else { 60 }))
            )
        };

        let theme = settings.theme;
        let cb_clear_today = cb.clone();
        let cb_clear_all = cb.clone();
        let right_actions = (!all_sessions.is_empty()).then(|| {
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(space::S2))
                .child(
                    Button::new("hist-clear-today", "Clear Today", theme)
                        .kind(ButtonKind::Ghost)
                        .size(ButtonSize::Compact)
                        .on_click(move |_, _, cx| cb_clear_today(PageEvent::ClearHistory(today), cx)),
                )
                .child(
                    Button::new("hist-clear-all", "Clear All", theme)
                        .kind(ButtonKind::Danger)
                        .size(ButtonSize::Compact)
                        .on_click(move |_, _, cx| cb_clear_all(PageEvent::ClearHistory(0), cx)),
                )
                .into_any_element()
        });

        let filter_row = (!all_sessions.is_empty()).then(|| {
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(space::S1))
                .children(
                    [
                        (HistoryRange::Today, "Today"),
                        (HistoryRange::Week, "Last 7 Days"),
                        (HistoryRange::All, "All Time"),
                    ]
                    .into_iter()
                    .map(|(range, label)| {
                        let cb_r = cb.clone();
                        let active = self.history_range == range;
                        Button::new(SharedString::from(format!("hist-range-{label}")), label, theme)
                            .kind(ButtonKind::Ghost)
                            .selected(active)
                            .size(ButtonSize::Compact)
                            .on_click(move |_, _, cx| cb_r(PageEvent::SetHistoryRange(range), cx))
                    }),
                )
                .into_any_element()
        });

        let is_dark = settings.theme.is_dark();
        let body = if all_sessions.is_empty() {
            let cb_open = cb.clone();
            let john_1 = ChapterIdx::new(BookId(42), 1).unwrap_or(ChapterIdx(0));
            render_empty_state(
                "◷",
                "Your reading will show up here",
                "Each chapter you read is recorded locally — when, for how long, and how far you read.",
                Some(
                    Button::new("hist-empty-john", "Open John 1", theme)
                        .kind(ButtonKind::Primary)
                        .on_click(move |_, _, cx| cb_open(PageEvent::Jump(john_1, 1), cx))
                        .into_any_element(),
                ),
                &[],
                palette,
            )
            .into_any_element()
        } else if filtered.is_empty() {
            render_empty_state(
                "◷",
                "No reading sessions in this range",
                "Try expanding the date filter or clearing your search query.",
                None,
                &[],
                palette,
            )
            .into_any_element()
        } else {
            let grouped = group_sessions_by_day(&filtered, today);
            let mut rows = vec![];
            for (day, sessions) in grouped {
                for (pos, session) in sessions.into_iter().enumerate() {
                    rows.push((
                        (pos == 0).then(|| day.to_uppercase()),
                        session_title(&session, library),
                        session,
                    ));
                }
            }
            let cb_rows = cb.clone();
            self.rows(3, rows, move |(day, title, s)| {
                let cb_jump = cb_rows.clone();
                let title = title.clone();
                let row = {
                    let pct = (s.progress() * 100.0).round() as u32;
                    let meta = format!(
                        "{} · {} · {}%",
                        time::clock(s.started),
                        time::duration(s.seconds.max(60)),
                        pct
                    );
                    let ch_idx = s.chapter_idx().unwrap_or(ChapterIdx(0));
                    div()
                        .id(SharedString::from(format!("hist-row-{}", s.started)))
                        .p(px(space::S3))
                        .rounded(px(radius::MD))
                        .bg(palette.surface)
                        .border_1()
                        .border_color(palette.border)
                        .cursor_pointer()
                        .hover(move |st| st.bg(palette.hover_wash(is_dark)))
                        .on_click(move |_, _, cx| cb_jump(PageEvent::Jump(ch_idx, 1), cx))
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(space::S3))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .font_family(theme::UI_FONT)
                                        .text_size(px(text::UI_STRONG.size))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.ink)
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .font_family(theme::UI_FONT)
                                        .text_size(px(text::SMALL.size))
                                        .text_color(palette.ink_2)
                                        .child(meta),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(space::S2))
                                .child(Badge::subtle(s.translation.to_uppercase(), palette))
                                .when(s.finished(), |this| this.child(Badge::accent("Finished", palette))),
                        )
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::S2))
                    .when_some(day.clone(), |d, label| d.child(div().text_color(palette.ink_3).child(label)))
                    .child(row)
            })
        };

        render_page_shell("History", subtitle, right_actions, filter_row, body, theme, palette, cb)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_sermons(
        &self,
        query: &str,
        cx: &App,
        library: &Library,
        settings: &Settings,
        live: &SermonLiveStatus,
        palette: &'static Palette,
        cb: PageCallback,
    ) -> impl IntoElement {
        let all = &self.catalog;
        let filtered = filter_sermons(all, query);
        let subtitle = if live.is_recording {
            format!(
                "Recording in progress · {} ({} part{})",
                sermon::format_hms(live.recording_elapsed_secs),
                live.recording_parts.max(1),
                if live.recording_parts <= 1 { "" } else { "s" }
            )
        } else {
            match all.len() {
                0 => "Recorded sermons and transcripts with detected verses".to_string(),
                1 => "1 saved sermon".to_string(),
                n => format!("{n} saved sermons"),
            }
        };
        let is_dark = settings.theme.is_dark();
        let theme = settings.theme;

        let cb_rec = cb.clone();
        let right_actions = Button::new(
            "serm-record-toggle",
            if live.is_recording {
                format!("● Stop Recording ({})", sermon::format_hms(live.recording_elapsed_secs))
            } else {
                "● Record Sermon".into()
            },
            theme,
        )
        .kind(if live.is_recording { ButtonKind::Danger } else { ButtonKind::Primary })
        .size(ButtonSize::Compact)
        .on_click(move |_, _, cx| cb_rec(PageEvent::ToggleSermonRecording, cx))
        .into_any_element();

        let cb_cancel_batch = cb.clone();
        let sub_bar = live.batch_summary.as_ref().map(|summary| {
            let pct = (live.batch_fraction.clamp(0.0, 1.0) * 100.0).round() as u32;
            div()
                .w_full()
                .p(px(space::S3))
                .rounded(px(radius::MD))
                .bg(palette.accent_soft)
                .border_1()
                .border_color(palette.accent)
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(space::S2))
                .child(
                    div()
                        .font_family(theme::UI_FONT)
                        .text_size(px(text::SMALL.size))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.accent)
                        .child(format!("Clean Batch Transcription: {summary} ({pct}%)")),
                )
                .child(
                    Button::new("serm-cancel-batch", "Cancel", theme)
                        .kind(ButtonKind::Ghost)
                        .size(ButtonSize::Compact)
                        .on_click(move |_, _, cx| cb_cancel_batch(PageEvent::CancelBatchTranscription, cx)),
                )
                .into_any_element()
        });

        let body = if all.is_empty() {
            let cb_start = cb.clone();
            render_empty_state(
                "🎙",
                "No recorded sermons yet",
                "Start a standalone sermon recording right here or during Live Presentation to capture crash-safe audio and timestamped scripture transcripts.",
                Some(
                    Button::new("serm-empty-rec", "Start Recording", theme)
                        .kind(ButtonKind::Primary)
                        .on_click(move |_, _, cx| cb_start(PageEvent::ToggleSermonRecording, cx))
                        .into_any_element(),
                ),
                &[],
                palette,
            )
            .into_any_element()
        } else if filtered.is_empty() {
            render_empty_state(
                "🎙",
                "No matching sermons",
                "No saved sermons matched your search filter.",
                None,
                &[],
                palette,
            )
            .into_any_element()
        } else {
            let active_dir = self
                .selected_sermon
                .as_ref()
                .filter(|d| filtered.iter().any(|s| &s.dir == *d))
                .cloned()
                .or_else(|| filtered.first().map(|s| s.dir.clone()));

            let cb_rows = cb.clone();
            let selection = active_dir.clone();
            let list_pane =
                div().w(px(280.)).flex_shrink_0().child(self.rows(4, filtered.clone(), move |s| {
                    let cb_sel = cb_rows.clone();
                    let dir = s.dir.clone();
                    let selected = selection.as_ref() == Some(&s.dir);
                    let badge = if s.has_clean_transcript {
                        "Clean"
                    } else if s.has_draft_transcript {
                        "Draft"
                    } else {
                        "Audio"
                    };
                    div()
                        .id(SharedString::from(format!("sermon-row-{}", s.name)))
                        .p(px(space::S3))
                        .rounded(px(radius::MD))
                        .cursor_pointer()
                        .bg(if selected { palette.accent_soft } else { palette.surface })
                        .border_1()
                        .border_color(if selected { palette.accent } else { palette.border })
                        .hover(move |st| if selected { st } else { st.bg(palette.hover_wash(is_dark)) })
                        .on_click(move |_, _, cx| cb_sel(PageEvent::SelectSermon(dir.clone()), cx))
                        .flex()
                        .flex_col()
                        .gap(px(space::S1))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(space::S2))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .font_family(theme::UI_FONT)
                                        .text_size(px(text::UI_STRONG.size))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(if selected { palette.accent } else { palette.ink })
                                        .child(s.title.clone()),
                                )
                                .child(Badge::subtle(badge, palette)),
                        )
                        .child(
                            div()
                                .font_family(theme::UI_FONT)
                                .text_size(px(text::CAPTION.size))
                                .text_color(palette.ink_3)
                                .child(format!(
                                    "{} · {} part{}",
                                    sermon::format_hms(s.duration_secs),
                                    s.part_count,
                                    if s.part_count == 1 { "" } else { "s" }
                                )),
                        )
                }));

            let detail_pane = if let Some(dir) = active_dir
                && let Some(summary) = filtered.iter().find(|s| s.dir == dir)
            {
                let transcript =
                    self.transcript.as_ref().filter(|(d, _)| d == &dir).and_then(|(_, v)| v.clone());
                let cb_title = cb.clone();
                let cb_batch = cb.clone();
                let cb_exp_md = cb.clone();
                let cb_exp_txt = cb.clone();
                let cb_req_del = cb.clone();
                let cb_cancel_del = cb.clone();
                let cb_del = cb.clone();
                let title_dir = dir.clone();
                let batch_dir = dir.clone();
                let md_dir = dir.clone();
                let txt_dir = dir.clone();
                let req_del_dir = dir.clone();
                let del_dir = dir.clone();
                let title_editor = self.sermon_title_editor.clone();
                let title_text = title_editor.read(cx).value().to_string();
                let confirming_del = self.confirm_delete_sermon.as_ref() == Some(&dir);
                let batch_running_here = live.active_batch_dir.as_ref() == Some(&dir);

                div()
                    .flex_1()
                    .min_w(px(320.0))
                    .p(px(space::S4))
                    .rounded(px(radius::LG))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .flex()
                    .flex_col()
                    .gap(px(space::S3))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(space::S2))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(space::S2))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(200.0))
                                            .child(self.sermon_title_editor.clone()),
                                    )
                                    .child(
                                        Button::new("sermon-save-title", "Save Title", theme)
                                            .kind(ButtonKind::Secondary)
                                            .size(ButtonSize::Compact)
                                            .on_click(move |_, _, cx| {
                                                let val = title_editor.read(cx).value().to_string();
                                                cb_title(
                                                    PageEvent::SaveSermonTitle(title_dir.clone(), val),
                                                    cx,
                                                );
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(space::S2))
                                    .child(
                                        div()
                                            .font_family(theme::UI_FONT)
                                            .text_size(px(text::SMALL.size))
                                            .text_color(palette.ink_2)
                                            .child(format!(
                                                "{} · {} · {} audio part{}",
                                                if title_text.trim().is_empty() {
                                                    summary.title.as_str()
                                                } else {
                                                    title_text.trim()
                                                },
                                                sermon::format_hms(summary.duration_secs),
                                                summary.part_count,
                                                if summary.part_count == 1 { "" } else { "s" }
                                            )),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .flex_wrap()
                                            .items_center()
                                            .gap(px(space::S1))
                                            .when(summary.part_count > 0 && !batch_running_here, |this| {
                                                this.child(
                                                    Button::new(
                                                        "sermon-clean-transcribe",
                                                        if summary.has_clean_transcript {
                                                            "Re-Transcribe"
                                                        } else {
                                                            "Clean Transcribe"
                                                        },
                                                        theme,
                                                    )
                                                    .kind(ButtonKind::Primary)
                                                    .size(ButtonSize::Compact)
                                                    .on_click(move |_, _, cx| {
                                                        cb_batch(
                                                            PageEvent::StartBatchTranscription(
                                                                batch_dir.clone(),
                                                            ),
                                                            cx,
                                                        )
                                                    }),
                                                )
                                            })
                                            .child(
                                                Button::new("sermon-exp-md", "Export .md", theme)
                                                    .kind(ButtonKind::Ghost)
                                                    .size(ButtonSize::Compact)
                                                    .on_click(move |_, _, cx| {
                                                        cb_exp_md(
                                                            PageEvent::ExportSermonMarkdown(md_dir.clone()),
                                                            cx,
                                                        )
                                                    }),
                                            )
                                            .child(
                                                Button::new("sermon-exp-txt", "Export .txt", theme)
                                                    .kind(ButtonKind::Ghost)
                                                    .size(ButtonSize::Compact)
                                                    .on_click(move |_, _, cx| {
                                                        cb_exp_txt(
                                                            PageEvent::ExportSermonText(txt_dir.clone()),
                                                            cx,
                                                        )
                                                    }),
                                            )
                                            .when(!confirming_del, |this| {
                                                let delete_locked = live.is_recording
                                                    || live.active_batch_dir.as_ref() == Some(&req_del_dir);
                                                this.child(
                                                    Button::new("sermon-delete", "Delete", theme)
                                                        .kind(ButtonKind::Danger)
                                                        .size(ButtonSize::Compact)
                                                        .disabled(delete_locked)
                                                        .on_click(move |_, _, cx| {
                                                            cb_req_del(
                                                                PageEvent::RequestDeleteSermon(
                                                                    req_del_dir.clone(),
                                                                ),
                                                                cx,
                                                            )
                                                        }),
                                                )
                                            })
                                            .when(confirming_del, |this| {
                                                let delete_locked = live.is_recording
                                                    || live.active_batch_dir.as_ref() == Some(&del_dir);
                                                this.child(
                                                    Button::new("sermon-del-cancel", "Cancel", theme)
                                                        .kind(ButtonKind::Ghost)
                                                        .size(ButtonSize::Compact)
                                                        .on_click(move |_, _, cx| {
                                                            cb_cancel_del(PageEvent::CancelDeleteSermon, cx)
                                                        }),
                                                )
                                                .child(
                                                    Button::new(
                                                        "sermon-del-confirm",
                                                        "Confirm Delete",
                                                        theme,
                                                    )
                                                    .kind(ButtonKind::Danger)
                                                    .size(ButtonSize::Compact)
                                                    .disabled(delete_locked)
                                                    .on_click(move |_, _, cx| {
                                                        cb_del(PageEvent::DeleteSermon(del_dir.clone()), cx)
                                                    }),
                                                )
                                            }),
                                    ),
                            ),
                    )
                    .child(Divider::horizontal(palette))
                    .child(match transcript {
                        Some((is_clean, items)) if !items.is_empty() => div()
                            .flex()
                            .flex_col()
                            .gap(px(space::S3))
                            .child(Badge::accent(
                                if is_clean { "Clean Transcript" } else { "Draft Transcript" },
                                palette,
                            ))
                            .children(items.into_iter().enumerate().map(|(idx, item)| {
                                match item {
                                    TranscriptItem::Verse {
                                        timestamp,
                                        reference_label,
                                        translation,
                                        verse_ref,
                                        text: body_text,
                                    } => {
                                        let cb_v = cb.clone();
                                        div()
                                        .p(px(space::S3))
                                        .rounded(px(radius::SM))
                                        .bg(palette.accent_soft)
                                        .flex()
                                        .flex_col()
                                        .gap(px(space::S1))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .justify_between()
                                                .child(
                                                    div()
                                                        .font_family(theme::UI_FONT)
                                                        .text_size(px(text::UI_STRONG.size))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(palette.accent)
                                                        .child(format!(
                                                            "{timestamp} · {reference_label} ({translation})"
                                                        )),
                                                )
                                                .when_some(verse_ref, |this, vref| {
                                                    let cb_pres = cb.clone();
                                                    this.child(
                                                        div()
                                                            .flex()
                                                            .flex_row()
                                                            .items_center()
                                                            .gap(px(space::S1))
                                                            .child(
                                                                Button::new(
                                                                    SharedString::from(format!(
                                                                        "serm-v-{idx}"
                                                                    )),
                                                                    "Open",
                                                                    theme,
                                                                )
                                                                .kind(ButtonKind::Secondary)
                                                                .size(ButtonSize::Compact)
                                                                .on_click(move |_, _, cx| {
                                                                    cb_v(
                                                                        PageEvent::Jump(
                                                                            vref.chapter_idx(),
                                                                            vref.verse,
                                                                        ),
                                                                        cx,
                                                                    )
                                                                }),
                                                            )
                                                            .child(
                                                                Button::new(
                                                                    SharedString::from(format!(
                                                                        "serm-vp-{idx}"
                                                                    )),
                                                                    "Present",
                                                                    theme,
                                                                )
                                                                .kind(ButtonKind::Primary)
                                                                .size(ButtonSize::Compact)
                                                                .on_click(move |_, _, cx| {
                                                                    cb_pres(
                                                                        PageEvent::PresentVerse(vref),
                                                                        cx,
                                                                    )
                                                                }),
                                                            ),
                                                    )
                                                }),
                                        )
                                        .child(
                                            div()
                                                .font_family(theme::READING_FONT)
                                                .text_size(px(text::SNIPPET.size))
                                                .line_height(px(text::SNIPPET.line_height))
                                                .text_color(palette.ink)
                                                .child(body_text),
                                        )
                                    }
                                    TranscriptItem::Spoken { timestamp, text: spoken, mentioned_verses } => {
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap(px(space::S1))
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .items_baseline()
                                                    .gap(px(space::S2))
                                                    .child(
                                                        div()
                                                            .font_family(theme::UI_FONT)
                                                            .text_size(px(text::CAPTION.size))
                                                            .text_color(palette.ink_3)
                                                            .child(timestamp),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .font_family(theme::UI_FONT)
                                                            .text_size(px(text::UI.size))
                                                            .line_height(px(20.0))
                                                            .text_color(palette.ink)
                                                            .child(spoken),
                                                    ),
                                            )
                                            .when(!mentioned_verses.is_empty(), |this| {
                                                this.child(
                                                    div()
                                                        .flex()
                                                        .flex_row()
                                                        .flex_wrap()
                                                        .gap(px(space::S1))
                                                        .children(
                                                            mentioned_verses.into_iter().enumerate().map(
                                                                |(vi, vref)| {
                                                                    let cb_m = cb.clone();
                                                                    let label = format_verse_ref(
                                                                        library,
                                                                        &settings.translation,
                                                                        vref,
                                                                    );
                                                                    Button::new(
                                                                        SharedString::from(format!(
                                                                            "serm-m-{idx}-{vi}"
                                                                        )),
                                                                        label,
                                                                        theme,
                                                                    )
                                                                    .kind(ButtonKind::Ghost)
                                                                    .selected(true)
                                                                    .size(ButtonSize::Compact)
                                                                    .on_click(move |_, _, cx| {
                                                                        cb_m(
                                                                            PageEvent::Jump(
                                                                                vref.chapter_idx(),
                                                                                vref.verse,
                                                                            ),
                                                                            cx,
                                                                        )
                                                                    })
                                                                },
                                                            ),
                                                        ),
                                                )
                                            })
                                    }
                                }
                            }))
                            .into_any_element(),
                        _ => div()
                            .font_family(theme::UI_FONT)
                            .text_size(px(text::UI.size))
                            .text_color(palette.ink_2)
                            .child("No transcript text saved for this recording yet.")
                            .into_any_element(),
                    })
            } else {
                div().flex_1()
            };

            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_start()
                .gap(px(space::S4))
                .child(list_pane)
                .child(detail_pane)
                .into_any_element()
        };

        render_page_shell("Sermons", subtitle, Some(right_actions), sub_bar, body, theme, palette, cb)
    }
}

#[allow(clippy::too_many_arguments)]
fn render_page_shell(
    title: &'static str,
    subtitle: String,
    right_slot: Option<gpui::AnyElement>,
    sub_bar: Option<gpui::AnyElement>,
    body: gpui::AnyElement,
    theme: Theme,
    palette: &'static Palette,
    cb: PageCallback,
) -> impl IntoElement {
    let cb_back = cb.clone();
    div()
        .id(SharedString::from(format!("study-page-{title}")))
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_y_scroll()
        .px(px(space::S6))
        .py(px(space::S6))
        .flex()
        .flex_col()
        .items_center()
        .child(
            div()
                .w_full()
                .max_w(px(1000.0))
                .flex()
                .flex_col()
                .gap(px(space::S4))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_start()
                        .justify_between()
                        .gap(px(space::S3))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(space::S1))
                                .child(
                                    div()
                                        .font_family(theme::READING_FONT)
                                        .text_size(px(28.0))
                                        .line_height(px(36.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.ink)
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .font_family(theme::UI_FONT)
                                        .text_size(px(text::UI.size))
                                        .line_height(px(20.0))
                                        .text_color(palette.ink_2)
                                        .child(subtitle),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(space::S2))
                                .when_some(right_slot, |this, el| this.child(el))
                                .child(
                                    Button::new("page-back-reader", "← Reader", theme)
                                        .kind(ButtonKind::Secondary)
                                        .size(ButtonSize::Compact)
                                        .on_click(move |_, _, cx| cb_back(PageEvent::BackToReader, cx)),
                                ),
                        ),
                )
                .when_some(sub_bar, |this, bar| this.child(bar))
                .child(Divider::horizontal(palette))
                .child(body),
        )
}

fn render_empty_state(
    glyph: &'static str,
    title: &'static str,
    body: &'static str,
    action_button: Option<gpui::AnyElement>,
    hints: &[(&'static str, &'static str)],
    palette: &'static Palette,
) -> impl IntoElement {
    div()
        .w_full()
        .py(px(space::S12))
        .px(px(space::S4))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(space::S3))
        .child(
            div()
                .w(px(52.0))
                .h(px(52.0))
                .rounded(px(radius::PILL))
                .bg(palette.accent_soft)
                .flex()
                .items_center()
                .justify_center()
                .font_family(theme::UI_FONT)
                .text_size(px(20.0))
                .text_color(palette.accent)
                .child(glyph),
        )
        .child(
            div()
                .font_family(theme::READING_FONT)
                .text_size(px(text::SUBTITLE.size))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.ink)
                .child(title),
        )
        .child(
            div()
                .max_w(px(380.0))
                .font_family(theme::UI_FONT)
                .text_size(px(text::UI.size))
                .line_height(px(20.0))
                .text_color(palette.ink_2)
                .child(body),
        )
        .when_some(action_button, |this, btn| this.child(div().pt(px(space::S1)).child(btn)))
        .when(!hints.is_empty(), |this| {
            this.child(
                div()
                    .pt(px(space::S2))
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_center()
                    .gap(px(space::S3))
                    .children(hints.iter().map(|(key, desc)| {
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(space::S1 + 2.0))
                            .child(Keycap::new(*key, palette))
                            .child(
                                div()
                                    .font_family(theme::UI_FONT)
                                    .text_size(px(text::CAPTION.size))
                                    .text_color(palette.ink_3)
                                    .child(*desc),
                            )
                    })),
            )
        })
}

fn inspector_row(label: &'static str, value: String, palette: &'static Palette) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .font_family(theme::UI_FONT)
                .text_size(px(text::LABEL.size))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.ink_3)
                .child(label.to_uppercase()),
        )
        .child(
            div()
                .font_family(theme::UI_FONT)
                .text_size(px(text::SMALL.size))
                .text_color(palette.ink)
                .child(value),
        )
}

fn entry_filter(e: &Entry) -> TranslationFilter {
    match e.kind {
        EntryKind::Bundled(_) => TranslationFilter::Bundled,
        EntryKind::Imported(_) => TranslationFilter::Imported,
        EntryKind::Online(_) => TranslationFilter::Online,
    }
}

fn translation_description(e: &Entry) -> String {
    let m = &e.meta;
    match &e.kind {
        EntryKind::Bundled(_) => {
            bundled::description(&m.id).map(str::to_string).unwrap_or_else(|| m.license.clone())
        }
        EntryKind::Imported(_) => m.source.clone(),
        EntryKind::Online(o) => {
            let key = match (o.has_key(), o.needs_key()) {
                (true, _) => crate::platform::KEY_SAVED,
                (false, true) => "no API key",
                (false, false) => "no key needed",
            };
            format!("{} · {key}", o.config.provider.host())
        }
    }
}

fn translation_features(e: &Entry) -> String {
    let m = &e.meta;
    let mut f = Vec::new();
    if m.headings {
        f.push("Section headings");
    }
    if m.red_letters {
        f.push("Red letters");
    }
    if m.paragraphs {
        f.push("Paragraphs");
    }
    if f.is_empty() { "Plain text".into() } else { f.join(", ") }
}

fn language_name(tag: &str) -> &str {
    match tag.split('-').next().unwrap_or(tag) {
        "en" => "English",
        "de" => "German",
        "fr" => "French",
        "es" => "Spanish",
        "pt" => "Portuguese",
        "it" => "Italian",
        "ko" => "Korean",
        "zh" => "Chinese",
        "ru" => "Russian",
        other => other,
    }
}

fn verse_key(v: VerseRef) -> u32 {
    (u32::from(v.book.0) << 16) | (u32::from(v.chapter) << 8) | u32::from(v.verse)
}

pub fn format_verse_ref(library: &Library, trans_id: &str, vref: VerseRef) -> String {
    let name = library
        .get(trans_id)
        .map(|e| e.meta.ref_name(vref.book).to_string())
        .unwrap_or_else(|| vref.book.ref_name().to_string());
    format!("{name} {}:{}", vref.chapter, vref.verse)
}

pub fn verse_snippet(library: &Library, trans_id: &str, vref: VerseRef) -> Option<String> {
    let trans = library.load(trans_id).or_else(|_| library.load(bundled::DEFAULT_ID)).ok()?;
    trans.find(vref).map(|v| v.plain_text())
}

pub fn filter_translations(
    entries: &[Arc<Entry>],
    filter: TranslationFilter,
    sort: TranslationSort,
    query: &str,
) -> Vec<Arc<Entry>> {
    let q = query.trim().to_lowercase();
    let mut out: Vec<Arc<Entry>> = entries
        .iter()
        .filter(|e| filter == TranslationFilter::All || entry_filter(e) == filter)
        .filter(|e| {
            q.is_empty()
                || e.meta.abbrev.to_lowercase().contains(&q)
                || e.meta.name.to_lowercase().contains(&q)
                || translation_description(e).to_lowercase().contains(&q)
        })
        .cloned()
        .collect();
    if sort == TranslationSort::Name {
        out.sort_by_key(|a| a.meta.name.to_lowercase());
    }
    out
}

pub fn filter_bookmarks<'a>(
    bookmarks: &[(VerseRef, &'a Bookmark)],
    library: &Library,
    trans_id: &str,
    query: &str,
) -> Vec<(VerseRef, &'a Bookmark, Option<String>)> {
    let q = query.trim().to_lowercase();
    let mut out: Vec<(VerseRef, &'a Bookmark, Option<String>)> = bookmarks
        .iter()
        .filter_map(|&(vref, bm)| {
            let snippet = verse_snippet(library, trans_id, vref);
            let ref_str = format_verse_ref(library, trans_id, vref).to_lowercase();
            let matches = q.is_empty()
                || ref_str.contains(&q)
                || bm.label.to_lowercase().contains(&q)
                || snippet.as_deref().is_some_and(|s| s.to_lowercase().contains(&q));
            matches.then_some((vref, bm, snippet))
        })
        .collect();
    out.sort_by_key(|item| std::cmp::Reverse(item.1.created));
    out
}

pub fn filter_highlights<'a>(
    highlights: &[(VerseRef, &'a Highlight)],
    color_filter: Option<HighlightColor>,
    library: &Library,
    trans_id: &str,
    query: &str,
) -> Vec<(VerseRef, &'a Highlight, Option<String>)> {
    let q = query.trim().to_lowercase();
    highlights
        .iter()
        .filter(|(_, h)| color_filter.is_none_or(|c| h.color == c))
        .filter_map(|&(vref, hl)| {
            let snippet = hl.quote.clone().or_else(|| verse_snippet(library, trans_id, vref));
            let ref_str = format_verse_ref(library, trans_id, vref).to_lowercase();
            let matches = q.is_empty()
                || ref_str.contains(&q)
                || snippet.as_deref().is_some_and(|s| s.to_lowercase().contains(&q));
            matches.then_some((vref, hl, snippet))
        })
        .collect()
}

pub fn filter_notes<'a>(
    notes: &[(VerseRef, &'a Note)],
    library: &Library,
    trans_id: &str,
    query: &str,
) -> Vec<(VerseRef, &'a Note)> {
    let q = query.trim().to_lowercase();
    notes
        .iter()
        .filter(|&&(vref, note)| {
            if q.is_empty() {
                return true;
            }
            let ref_str = format_verse_ref(library, trans_id, vref).to_lowercase();
            ref_str.contains(&q) || note.body.to_lowercase().contains(&q)
        })
        .copied()
        .collect()
}

fn session_title(s: &ReadingSession, library: &Library) -> String {
    let name = library
        .get(&s.translation)
        .map(|e| e.meta.ref_name(s.book).to_string())
        .unwrap_or_else(|| s.book.ref_name().to_string());
    format!("{name} {}", s.chapter)
}

pub fn filter_history(sessions: &[ReadingSession], library: &Library, query: &str) -> Vec<ReadingSession> {
    let q = query.trim().to_lowercase();
    sessions
        .iter()
        .filter(|s| q.is_empty() || session_title(s, library).to_lowercase().contains(&q))
        .cloned()
        .collect()
}

fn group_sessions_by_day(sessions: &[ReadingSession], today: i64) -> Vec<(String, Vec<ReadingSession>)> {
    let mut groups: Vec<(i64, String, Vec<ReadingSession>)> = Vec::new();
    for s in sessions {
        let day = time::day_start(s.started);
        if let Some(last) = groups.last_mut()
            && last.0 == day
        {
            last.2.push(s.clone());
            continue;
        }
        let label = if day == today {
            "Today".to_string()
        } else if day == today - DAY_SECS {
            "Yesterday".to_string()
        } else {
            let l = time::local(day);
            format!("{} · {}", time::weekday(l.weekday), time::short_date(day))
        };
        groups.push((day, label, vec![s.clone()]));
    }
    groups.into_iter().map(|(_, label, items)| (label, items)).collect()
}

pub fn filter_sermons(sermons: &[SermonSummary], query: &str) -> Vec<SermonSummary> {
    let q = query.trim().to_lowercase();
    sermons
        .iter()
        .filter(|s| q.is_empty() || s.title.to_lowercase().contains(&q) || s.name.to_lowercase().contains(&q))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_env() -> (PathBuf, Library, StudyStore) {
        let dir = std::env::temp_dir().join(format!(
            "hephzibah-pages-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let lib = Library::open(&dir, Arc::new(|| {}));
        let study = StudyStore::open_in_memory().unwrap();
        (dir, lib, study)
    }

    #[test]
    fn filters_translations_bookmarks_highlights_notes_and_history() {
        let (_dir, lib, mut study) = test_env();
        let trs =
            filter_translations(lib.entries(), TranslationFilter::Bundled, TranslationSort::Name, "king");
        assert!(trs.iter().any(|e| e.meta.id == "kjv"));

        let gen1 = VerseRef::new(BookId::GENESIS, 1, 1);
        let ps23 = VerseRef::new(BookId::PSALMS, 23, 1);
        study.set_bookmark(gen1, Some("Creation")).unwrap();
        study.set_bookmark(ps23, Some("Shepherd")).unwrap();
        let bms = study.bookmarks();
        let filtered_bm = filter_bookmarks(&bms, &lib, "kjv", "shepherd");
        assert_eq!(filtered_bm.len(), 1);
        assert_eq!(filtered_bm[0].0, ps23);

        study.set_highlight(gen1, Some(HighlightColor::Yellow)).unwrap();
        study.set_highlight(ps23, Some(HighlightColor::Blue)).unwrap();
        let hls = study.highlights_dated();
        let blue_hls = filter_highlights(&hls, Some(HighlightColor::Blue), &lib, "kjv", "");
        assert_eq!(blue_hls.len(), 1);
        assert_eq!(blue_hls[0].0, ps23);

        study.set_note(gen1, "Opening verse of scripture").unwrap();
        let notes = study.notes();
        assert_eq!(filter_notes(&notes, &lib, "kjv", "opening").len(), 1);
        assert!(filter_notes(&notes, &lib, "kjv", "unrelated").is_empty());

        let now = bible_core::study::now();
        study
            .record_reading(&ReadingSession {
                started: now,
                book: BookId(42),
                chapter: 3,
                translation: "kjv".into(),
                seconds: 180,
                furthest: 36,
                verses: 36,
            })
            .unwrap();
        let hist = study.reading_since(0);
        assert_eq!(filter_history(&hist, &lib, "john").len(), 1);
        assert!(filter_history(&hist, &lib, "genesis").is_empty());
    }
}
