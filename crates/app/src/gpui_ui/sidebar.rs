//! Responsive GPUI Sidebar supporting floating and edge-attached layouts with Books (pins &
//! canon sections), live SIMD Search, and Study navigation tabs.

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use bible_core::books::{
    BIBLE_SECTIONS, BOOK_COUNT, BibleSection, BookId, ChapterIdx, FIRST_NT_BOOK, VerseRef,
};
use bible_core::library::Library;
use bible_core::search::{self, Scope};
use bible_core::study::StudyStore;
use gpui::{App, Context, Entity, FontWeight, IntoElement, SharedString, Window, div, prelude::*, px};

use crate::actions::SidebarTab;
use crate::app::Settings;
use crate::gpui_ui::primitives::{Badge, Button, ButtonKind, ButtonSize, Divider, SectionHeader};
use crate::gpui_ui::text_input::{TextInput, TextInputEvent};
use crate::gpui_ui::theme::{self, Palette, Theme, radius, size, space, text, titlebar};
use crate::pages::Page;
use crate::sidebar::BookGrouping;

static TESTAMENTS: [BibleSection; 2] = [
    BibleSection { name: "Old Testament", first: BookId::GENESIS, last: BookId(FIRST_NT_BOOK.0 - 1) },
    BibleSection { name: "New Testament", first: FIRST_NT_BOOK, last: BookId::REVELATION },
];

#[derive(Default, Clone)]
pub struct Matches {
    translation: Option<Arc<bible_core::Translation>>,
    indices: Arc<[u32]>,
    elapsed_ms: f32,
}

impl Matches {
    pub fn run(trans: Arc<bible_core::Translation>, q: &str, scope: Scope, whole: bool) -> Self {
        let result = search::run(&trans, q.trim(), scope, whole);
        Self {
            translation: Some(trans),
            indices: result.verses.into(),
            elapsed_ms: result.elapsed.as_secs_f32() * 1000.,
        }
    }
    pub fn verse(&self, i: usize) -> Option<VerseRef> {
        let v = self.translation.as_ref()?.verse_view(*self.indices.get(i)?)?;
        Some(VerseRef::new(v.chapter.book(), v.chapter.chapter(), v.number))
    }
}

type SidebarCallback = Rc<dyn Fn(SidebarEvent, &mut App)>;

/// Actions emitted by interactive controls in the GPUI Sidebar.
#[derive(Debug, Clone)]
pub enum SidebarEvent {
    SelectTab(SidebarTab),
    JumpChapter(ChapterIdx, u8),
    TogglePin(BookId),
    SetGrouping(BookGrouping),
    ToggleExpandBook(BookId),
    ToggleGroupCollapse(&'static str),
    SetSearchScope(Scope),
    ToggleWholeWords,
    SelectSearchHit(usize),
    ClearSearch,
    OpenPage(Page),
}

/// Live state for the GPUI Sidebar (Books, Search, Study).
pub struct SidebarState {
    pub tab: SidebarTab,
    pub book_filter_input: Entity<TextInput>,
    pub search_input: Entity<TextInput>,
    pub expanded_book: Option<BookId>,
    pub collapsed_groups: HashSet<&'static str>,
    pub search_scope: Scope,
    pub search_hits: Matches,
    pub searching: bool,
    pub search_total: usize,
    pub search_active_hit: Option<usize>,
    pub search_elapsed_ms: f32,
}

impl SidebarState {
    pub fn new(theme: Theme, cx: &mut App) -> Self {
        let book_filter_input = cx.new(|cx| TextInput::new("Filter books…", theme, cx));
        let search_input = cx.new(|cx| TextInput::new("Search scripture…", theme, cx));
        Self {
            tab: SidebarTab::Books,
            book_filter_input,
            search_input,
            expanded_book: Some(BookId(42)), // John expanded initially
            collapsed_groups: HashSet::new(),
            search_scope: Scope::All,
            search_hits: Matches::default(),
            searching: false,
            search_total: 0,
            search_active_hit: None,
            search_elapsed_ms: 0.0,
        }
    }

    pub fn set_theme(&self, theme: Theme, cx: &mut App) {
        self.book_filter_input.update(cx, |i, cx| i.set_theme(theme, cx));
        self.search_input.update(cx, |i, cx| i.set_theme(theme, cx));
    }

    pub fn set_matches(&mut self, hits: Matches) {
        self.search_total = hits.indices.len();
        self.search_elapsed_ms = hits.elapsed_ms;
        self.search_hits = hits;
        self.search_active_hit = None;
        self.searching = false;
    }

    /// Steps through search results (`delta = 1` next, `-1` prev) and returns the target verse.
    pub fn step_search(&mut self, delta: i32) -> Option<VerseRef> {
        if self.search_total == 0 {
            return None;
        }
        let len = self.search_total as i32;
        let next = match self.search_active_hit {
            None => {
                if delta >= 0 {
                    0
                } else {
                    len - 1
                }
            }
            Some(cur) => (cur as i32 + delta).rem_euclid(len),
        } as usize;
        self.search_active_hit = Some(next);
        self.search_hits.verse(next)
    }

    /// Subscribes to filter/search `TextInputEvent`s on the parent entity.
    pub fn subscribe<V: 'static>(
        &self,
        cx: &mut Context<V>,
        on_book_filter: impl Fn(&mut V, &TextInputEvent, &mut Context<V>) + 'static,
        on_search: impl Fn(&mut V, &TextInputEvent, &mut Context<V>) + 'static,
    ) -> Vec<gpui::Subscription> {
        vec![
            cx.subscribe(&self.book_filter_input, move |this, _, ev, cx| on_book_filter(this, ev, cx)),
            cx.subscribe(&self.search_input, move |this, _, ev, cx| on_search(this, ev, cx)),
        ]
    }

    /// Renders the complete responsive sidebar (floating or attached; overlays on compact windows).
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &self,
        window: &Window,
        cx: &App,
        active_chapter: ChapterIdx,
        active_page: Page,
        settings: &Settings,
        library: &Library,
        study: &StudyStore,
        sermon_count: usize,
        palette: &'static Palette,
        on_event: impl Fn(SidebarEvent, &mut App) + 'static,
    ) -> impl IntoElement {
        let theme = settings.theme;
        let is_dark = theme.is_dark();
        let compact = window.viewport_size().width.as_f32() < 820.0;
        let floating = !settings.sidebar_attached || compact;
        let cb = Rc::new(on_event);

        let book_filter = self.book_filter_input.read(cx).value().trim().to_lowercase();
        let search_query = self.search_input.read(cx).value().trim().to_string();

        let mut panel = div()
            .id("gpui-sidebar")
            .w(px(size::SIDEBAR))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .bg(palette.sidebar)
            .overflow_hidden();

        if compact {
            panel = panel
                .absolute()
                .top(px(titlebar::SIDEBAR_INSET))
                .bottom(px(titlebar::SIDEBAR_INSET))
                .left(px(titlebar::SIDEBAR_INSET))
                .rounded(px(radius::MD))
                .border_1()
                .border_color(palette.border)
                .shadow(palette.shadows.panel.to_vec())
                .occlude();
        } else if floating {
            panel = panel
                .m(px(titlebar::SIDEBAR_INSET))
                .rounded(px(radius::MD))
                .border_1()
                .border_color(palette.border)
                .shadow(palette.shadows.panel.to_vec());
        } else {
            panel = panel.h_full().border_r_1().border_color(palette.separator);
        }

        // Top segmented tab selector: Books | Search | Study
        let tabs = div()
            .w_full()
            .px(px(space::S2))
            .py(px(space::S2))
            .flex()
            .flex_row()
            .gap(px(space::S1))
            .border_b_1()
            .border_color(palette.separator)
            .children(
                [(SidebarTab::Books, "Books"), (SidebarTab::Search, "Search"), (SidebarTab::Study, "Study")]
                    .into_iter()
                    .map(|(tab, label)| {
                        let cb = cb.clone();
                        let selected = self.tab == tab;
                        div()
                            .id(SharedString::from(format!("sb-tab-{label}")))
                            .flex_1()
                            .h(px(26.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(radius::XS + 2.0))
                            .cursor_pointer()
                            .font_family(theme::UI_FONT)
                            .text_size(px(text::SMALL.size))
                            .font_weight(if selected { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                            .bg(if selected { palette.raised } else { gpui::transparent_black() })
                            .text_color(if selected { palette.ink } else { palette.ink_2 })
                            .when(selected, |this| this.shadow(palette.shadows.knob.to_vec()))
                            .hover(move |s| if selected { s } else { s.bg(palette.hover_wash(is_dark)) })
                            .on_click(move |_, _, cx| cb(SidebarEvent::SelectTab(tab), cx))
                            .child(label)
                    }),
            );

        let body: gpui::AnyElement = match self.tab {
            SidebarTab::Books => self
                .render_books_tab(&book_filter, active_chapter, settings, palette, is_dark, cb.clone())
                .into_any_element(),
            SidebarTab::Search => self
                .render_search_tab(&search_query, active_chapter, settings, palette, is_dark, cb.clone())
                .into_any_element(),
            SidebarTab::Study => self
                .render_study_tab(active_page, library, study, sermon_count, palette, is_dark, cb)
                .into_any_element(),
        };

        panel.child(tabs).child(body)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_books_tab(
        &self,
        filter: &str,
        active_chapter: ChapterIdx,
        settings: &Settings,
        palette: &'static Palette,
        is_dark: bool,
        cb: SidebarCallback,
    ) -> impl IntoElement {
        let pinned = settings.pinned();
        let grouping = settings.book_grouping;
        let groups: &[BibleSection] = match grouping {
            BookGrouping::Testament => &TESTAMENTS,
            BookGrouping::Section => &BIBLE_SECTIONS,
        };
        let active_book = active_chapter.book();

        let matches_filter = |b: BookId| -> bool {
            if filter.is_empty() {
                return true;
            }
            let info = b.info();
            info.name.to_lowercase().contains(filter) || info.osis.to_lowercase().contains(filter)
        };

        let mut list_content = div()
            .id("sb-books-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(space::S2))
            .py(px(space::S2))
            .flex()
            .flex_col()
            .gap(px(space::S2));

        // Pinned books section
        let visible_pins: Vec<BookId> = pinned.into_iter().filter(|&b| matches_filter(b)).collect();
        if !visible_pins.is_empty() {
            list_content = list_content
                .child(div().px(px(space::S2)).child(SectionHeader::new("Pinned", palette)))
                .children(visible_pins.into_iter().map(|book| {
                    self.render_book_row(
                        book,
                        true,
                        active_chapter,
                        active_book,
                        palette,
                        is_dark,
                        cb.clone(),
                    )
                }))
                .child(Divider::horizontal(palette));
        }

        // Grouped books (Testament or 8 Canon sections)
        for group in groups {
            let books_in_group: Vec<BookId> = (group.first.0..=group.last.0)
                .filter(|&i| (i as usize) < BOOK_COUNT)
                .map(BookId)
                .filter(|&b| matches_filter(b))
                .collect();
            if books_in_group.is_empty() {
                continue;
            }
            let collapsed = filter.is_empty() && self.collapsed_groups.contains(group.name);
            let group_name = group.name;
            let cb_group = cb.clone();
            list_content = list_content.child(
                div()
                    .id(SharedString::from(format!("sb-group-{group_name}")))
                    .px(px(space::S2))
                    .py(px(4.0))
                    .rounded(px(radius::XS))
                    .cursor_pointer()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .hover(move |s| s.bg(palette.hover_wash(is_dark)))
                    .on_click(move |_, _, cx| cb_group(SidebarEvent::ToggleGroupCollapse(group_name), cx))
                    .child(SectionHeader::new(group_name, palette))
                    .child(
                        div()
                            .font_family(theme::UI_FONT)
                            .text_size(px(text::CAPTION.size))
                            .text_color(palette.ink_3)
                            .child(if collapsed { "▸" } else { "▾" }),
                    ),
            );
            if !collapsed {
                list_content = list_content.children(books_in_group.into_iter().map(|book| {
                    let is_pinned = settings.is_pinned(book);
                    self.render_book_row(
                        book,
                        is_pinned,
                        active_chapter,
                        active_book,
                        palette,
                        is_dark,
                        cb.clone(),
                    )
                }));
            }
        }

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .px(px(space::S2))
                    .pt(px(space::S2))
                    .pb(px(space::S2))
                    .flex()
                    .flex_col()
                    .gap(px(space::S2))
                    .border_b_1()
                    .border_color(palette.separator)
                    .child(self.book_filter_input.clone())
                    .child(div().flex().flex_row().gap(px(space::S1)).children(
                        BookGrouping::ALL.into_iter().map(|g| {
                            let cb = cb.clone();
                            Button::new(format!("sb-grp-{}", g.label()), g.label(), settings.theme)
                                .palette(palette, is_dark)
                                .kind(ButtonKind::Ghost)
                                .size(ButtonSize::Compact)
                                .selected(grouping == g)
                                .on_click(move |_, _, cx| cb(SidebarEvent::SetGrouping(g), cx))
                        }),
                    )),
            )
            .child(list_content)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_book_row(
        &self,
        book: BookId,
        is_pinned: bool,
        active_chapter: ChapterIdx,
        active_book: BookId,
        palette: &'static Palette,
        is_dark: bool,
        cb: SidebarCallback,
    ) -> impl IntoElement {
        let info = book.info();
        let is_active = book == active_book;
        let expanded = self.expanded_book == Some(book);
        let cb_expand = cb.clone();
        let cb_pin = cb.clone();

        div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .id(SharedString::from(format!("sb-book-{}-{}", book.0, is_pinned)))
                    .h(px(size::ROW - 2.0))
                    .px(px(space::S2))
                    .rounded(px(radius::XS + 2.0))
                    .cursor_pointer()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .bg(if is_active { palette.accent_soft } else { gpui::transparent_black() })
                    .hover(move |s| if is_active { s } else { s.bg(palette.hover_wash(is_dark)) })
                    .on_click(move |_, _, cx| cb_expand(SidebarEvent::ToggleExpandBook(book), cx))
                    .child(
                        div()
                            .font_family(theme::UI_FONT)
                            .text_size(px(text::UI.size))
                            .font_weight(if is_active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                            .text_color(if is_active { palette.accent } else { palette.ink })
                            .child(info.name),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(space::S1))
                            .child(
                                div()
                                    .id(SharedString::from(format!("sb-pin-{}-{}", book.0, is_pinned)))
                                    .px(px(4.0))
                                    .rounded(px(radius::XS))
                                    .cursor_pointer()
                                    .text_size(px(text::CAPTION.size))
                                    .text_color(if is_pinned { palette.accent } else { palette.ink_3 })
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        cb_pin(SidebarEvent::TogglePin(book), cx);
                                    })
                                    .child(if is_pinned { "★" } else { "☆" }),
                            )
                            .child(
                                div()
                                    .font_family(theme::UI_FONT)
                                    .text_size(px(text::CAPTION.size))
                                    .text_color(palette.ink_3)
                                    .child(info.chapters.to_string()),
                            ),
                    ),
            )
            .when(expanded, |this| {
                this.child(
                    div()
                        .px(px(space::S2))
                        .pb(px(space::S2))
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(4.0))
                        .children((1..=info.chapters).map(|ch_num| {
                            let cb_ch = cb.clone();
                            let ch_idx = ChapterIdx::new(book, ch_num).unwrap_or(ChapterIdx::FIRST);
                            let current = ch_idx == active_chapter;
                            div()
                                .id(SharedString::from(format!("sb-ch-{}-{ch_num}", book.0)))
                                .w(px(32.0))
                                .h(px(26.0))
                                .rounded(px(radius::XS))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .font_family(theme::UI_FONT)
                                .text_size(px(text::SMALL.size))
                                .font_weight(if current { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                .bg(if current { palette.accent } else { palette.fill })
                                .text_color(if current { palette.on_accent } else { palette.ink })
                                .hover(move |s| if current { s } else { s.bg(palette.fill_strong) })
                                .on_click(move |_, _, cx| cb_ch(SidebarEvent::JumpChapter(ch_idx, 1), cx))
                                .child(ch_num.to_string())
                        })),
                )
            })
    }

    #[allow(clippy::too_many_arguments)]
    fn render_search_tab(
        &self,
        query: &str,
        active_chapter: ChapterIdx,
        settings: &Settings,
        palette: &'static Palette,
        is_dark: bool,
        cb: SidebarCallback,
    ) -> impl IntoElement {
        let hits = self.search_hits.clone();
        let current = self.search_active_hit;

        let cur_book = active_chapter.book();
        let scopes = [
            (Scope::All, "All"),
            (Scope::OldTestament, "OT"),
            (Scope::NewTestament, "NT"),
            (Scope::Book(cur_book), cur_book.info().osis),
        ];

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .p(px(space::S2))
                    .flex()
                    .flex_col()
                    .gap(px(space::S2))
                    .border_b_1()
                    .border_color(palette.separator)
                    .child(self.search_input.clone())
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(4.0))
                            .children(scopes.into_iter().map(|(scope, label)| {
                                let cb = cb.clone();
                                Button::new(format!("sb-scope-{label}"), label, settings.theme)
                                    .palette(palette, is_dark)
                                    .kind(ButtonKind::Ghost)
                                    .size(ButtonSize::Compact)
                                    .selected(self.search_scope == scope)
                                    .on_click(move |_, _, cx| cb(SidebarEvent::SetSearchScope(scope), cx))
                            }))
                            .child(
                                Button::new("sb-whole-words", "Exact", settings.theme)
                                    .palette(palette, is_dark)
                                    .kind(ButtonKind::Ghost)
                                    .size(ButtonSize::Compact)
                                    .selected(settings.whole_words)
                                    .on_click({
                                        let cb = cb.clone();
                                        move |_, _, cx| cb(SidebarEvent::ToggleWholeWords, cx)
                                    }),
                            ),
                    )
                    .when(!query.is_empty(), |this| {
                        this.child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .font_family(theme::UI_FONT)
                                        .text_size(px(text::CAPTION.size))
                                        .text_color(palette.ink_3)
                                        .child(format!(
                                            "{} matches · {:.1} ms",
                                            self.search_total, self.search_elapsed_ms
                                        )),
                                )
                                .child(
                                    Button::new("sb-search-clear", "Clear", settings.theme)
                                        .palette(palette, is_dark)
                                        .kind(ButtonKind::Ghost)
                                        .size(ButtonSize::Compact)
                                        .on_click({
                                            let cb = cb.clone();
                                            move |_, _, cx| cb(SidebarEvent::ClearSearch, cx)
                                        }),
                                ),
                        )
                    }),
            )
            .child(
                div()
                    .id("sb-search-results")
                    .flex_1()
                    .min_h_0()
                    .p(px(space::S2))
                    .flex()
                    .flex_col()
                    .gap(px(space::S1))
                    .when(query.is_empty(), |this| {
                        this.child(
                            div()
                                .p(px(space::S3))
                                .font_family(theme::UI_FONT)
                                .text_size(px(text::SMALL.size))
                                .text_color(palette.ink_3)
                                .child("Type a word, phrase, or reference to search the active translation."),
                        )
                    })
                    .when(!query.is_empty() && self.search_total == 0, |this| {
                        this.child(
                            div()
                                .p(px(space::S3))
                                .font_family(theme::UI_FONT)
                                .text_size(px(text::SMALL.size))
                                .text_color(palette.ink_2)
                                .child(if self.searching {
                                    "Searching…"
                                } else {
                                    "No matching verses in this scope."
                                }),
                        )
                    })
                    .when(self.search_total > 0, |this| {
                        this.child(
                            gpui::uniform_list("search-rows", self.search_total, move |range, _, _| {
                                range
                                    .filter_map(|i| {
                                        let trans = hits.translation.as_ref()?;
                                        let v = hits.verse(i)?;
                                        let label = format!(
                                            "{} {}:{}",
                                            trans.meta.ref_name(v.book),
                                            v.chapter,
                                            v.verse
                                        );
                                        let snippet: String = trans
                                            .verse_view(hits.indices[i])?
                                            .text
                                            .chars()
                                            .take(120)
                                            .collect();
                                        let cb_hit = cb.clone();
                                        let active = current == Some(i);
                                        Some(
                                            div()
                                                .h(px(76.))
                                                .overflow_hidden()
                                                .id(SharedString::from(format!("sb-hit-{i}")))
                                                .p(px(space::S2))
                                                .rounded(px(radius::SM))
                                                .cursor_pointer()
                                                .bg(if active {
                                                    palette.accent_soft
                                                } else {
                                                    gpui::transparent_black()
                                                })
                                                .hover(move |s| {
                                                    if active { s } else { s.bg(palette.hover_wash(is_dark)) }
                                                })
                                                .on_click(move |_, _, cx| {
                                                    cb_hit(SidebarEvent::SelectSearchHit(i), cx)
                                                })
                                                .flex()
                                                .flex_col()
                                                .gap(px(2.0))
                                                .child(
                                                    div()
                                                        .font_family(theme::UI_FONT)
                                                        .text_size(px(text::SMALL.size))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(if active {
                                                            palette.accent
                                                        } else {
                                                            palette.ink
                                                        })
                                                        .child(label),
                                                )
                                                .child(
                                                    div()
                                                        .font_family(theme::READING_FONT)
                                                        .text_size(px(text::SNIPPET_SM.size))
                                                        .line_height(px(text::SNIPPET_SM.line_height))
                                                        .text_color(palette.ink_2)
                                                        .child(snippet),
                                                ),
                                        )
                                    })
                                    .collect()
                            })
                            .flex_1()
                            .min_h_0(),
                        )
                    }),
            )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_study_tab(
        &self,
        active_page: Page,
        library: &Library,
        study: &StudyStore,
        sermon_count: usize,
        palette: &'static Palette,
        is_dark: bool,
        cb: SidebarCallback,
    ) -> impl IntoElement {
        let (hl_count, note_count, bm_count) = study.counts();
        let trans_count = library.entries().len();
        let hist_count = study.reading_since(0).len();

        let rows = [
            (Page::Reader, "Reader", None),
            (Page::Translations, "Translations", Some(trans_count)),
            (Page::Bookmarks, "Bookmarks", Some(bm_count)),
            (Page::Highlights, "Highlights", Some(hl_count)),
            (Page::Notes, "Notes", Some(note_count)),
            (Page::History, "History", Some(hist_count)),
            (Page::Sermons, "Sermons", Some(sermon_count)),
        ];

        div()
            .flex_1()
            .min_h_0()
            .p(px(space::S2))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(div().px(px(space::S2)).py(px(4.0)).child(SectionHeader::new("Library & Study", palette)))
            .children(rows.into_iter().map(|(page, label, count)| {
                let cb_row = cb.clone();
                let selected = active_page == page;
                div()
                    .id(SharedString::from(format!("sb-study-{label}")))
                    .h(px(size::ROW))
                    .px(px(space::S2 + 2.0))
                    .rounded(px(radius::XS + 2.0))
                    .cursor_pointer()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .bg(if selected { palette.accent_soft } else { gpui::transparent_black() })
                    .hover(move |s| if selected { s } else { s.bg(palette.hover_wash(is_dark)) })
                    .on_click(move |_, _, cx| cb_row(SidebarEvent::OpenPage(page), cx))
                    .child(
                        div()
                            .font_family(theme::UI_FONT)
                            .text_size(px(text::UI.size))
                            .font_weight(if selected { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                            .text_color(if selected { palette.accent } else { palette.ink })
                            .child(label),
                    )
                    .when_some(count, |this, n| this.child(Badge::subtle(n.to_string(), palette)))
            }))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui::TestAppContext;

    use super::*;

    #[gpui::test]
    fn sidebar_simd_search_and_stepping(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!(
            "hephzibah-sidebar-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let library = Library::open(&dir, Arc::new(|| {}));
        let settings = Settings::default();

        let mut sb = cx.update(|cx| SidebarState::new(Theme::Light, cx));
        sb.set_matches(Matches::run(
            library.load(&settings.translation).unwrap(),
            "shepherd",
            sb.search_scope,
            settings.whole_words,
        ));
        assert!(sb.search_total > 10, "expected matches for 'shepherd' in bundled KJV");
        let first = sb.step_search(1).expect("first hit");
        let second = sb.step_search(1).expect("second hit");
        assert_ne!(first, second);
        let back = sb.step_search(-1).expect("step back to first hit");
        assert_eq!(back, first);
    }
}
