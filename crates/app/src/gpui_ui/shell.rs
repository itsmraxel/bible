//! GPUI root application shell, unified transparent titlebar, responsive Flexbox toolbar,
//! and background-thread startup initialization.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Instant;

use bible_core::books::{BookId, CHAPTER_COUNT, ChapterIdx};
use bible_core::library::Library;
use bible_core::study::{HighlightColor, StudyStore};
use gpui::{
    AnyElement, App, Application, Bounds, ClipboardItem, Context, Entity, FocusHandle, Focusable,
    IntoElement, Platform, Render, TitlebarOptions, Window, WindowBounds, WindowOptions, div,
    point, prelude::*, px, size,
};

use crate::app::{History, Init, Settings};
use crate::pages::Page;
use crate::reader::layout::Mode;
use crate::theme::Theme;

use super::actions::{self, MenuState, SHELL_KEY_CONTEXT};
use super::pages::{PageEvent, StudyPagesState};
use super::palette::{PaletteAction, PaletteState};
use super::popovers::{
    ActivePopover, PopoverEvent, persist_note_edit, render_book_picker, render_compare_popover,
    render_note_popover, render_translation_picker, render_verse_action_bar,
};
use super::primitives::{Button, ButtonKind, ButtonSize, Capsule, Divider};
use super::reader::format_popover::{FormatChange, apply_format_change, render_text_format_popover};
use super::reader::scrollbar::BibleScrollbarState;
use super::reader::{ReaderActions, ReaderState};
use super::sidebar::{SidebarEvent, SidebarState};
use super::text_input::{self, TextInput, TextInputEvent};
use super::theme::{self, Palette, space, titlebar};

/// Events forwarded from non-UI threads (online library updates, deep links, updater) into GPUI.
#[derive(Debug, Clone, Copy)]
enum WakeEvent {
    OnlineUpdated,
    DeepLink,
    Updater,
}

/// Creates a GPUI [`Application`] wired to the current desktop OS backend.
///
/// Uses the official desktop platform crates directly during M1–M5 while `eframe 0.37` coexists,
/// and collapses into `gpui_platform::application()` in M6 (`RUC-267`).
pub fn application() -> Application {
    let platform: Rc<dyn Platform> = current_desktop_platform(false);
    Application::with_platform(platform)
}

fn current_desktop_platform(headless: bool) -> Rc<dyn Platform> {
    #[cfg(target_os = "macos")]
    {
        Rc::new(gpui_platform_macos::MacPlatform::new(headless))
    }
    #[cfg(windows)]
    {
        Rc::new(
            gpui_platform_windows::WindowsPlatform::new(headless)
                .expect("failed to initialize Windows GPUI platform"),
        )
    }
    #[cfg(target_os = "linux")]
    {
        gpui_platform_linux::current_platform(headless)
    }
}

/// Returns GPUI [`TitlebarOptions`] matching `design-tokens.json` titlebar geometry:
/// transparent unified titlebar (`height = 52`) with macOS traffic lights centered on `y = 26`.
pub fn titlebar_options() -> TitlebarOptions {
    let tl_x = titlebar::TRAFFIC_LIGHT_FIRST_CENTER_X - titlebar::TRAFFIC_LIGHT_DIAMETER / 2.0;
    let tl_y = titlebar::TRAFFIC_LIGHT_CENTER_Y - titlebar::TRAFFIC_LIGHT_DIAMETER / 2.0;
    TitlebarOptions {
        title: Some(crate::platform::APP_NAME.into()),
        appears_transparent: true,
        traffic_light_position: Some(point(px(tl_x), px(tl_y))),
    }
}

/// Initialized non-UI backend state handed off from the background startup thread.
struct Backend {
    study: StudyStore,
    library: Library,
    settings: Settings,
}

/// Root GPUI view for Hephzibah Bible: unified titlebar, responsive Flexbox toolbar, and content
/// area backed by `bible-core` (`StudyStore` + `Library`) loaded on a background thread.
pub struct BibleAppShell {
    focus_handle: FocusHandle,
    backend: Option<Backend>,
    history: History,
    active_chapter: ChapterIdx,
    active_verse: u8,
    active_page: Page,
    sidebar_open: bool,
    active_popover: ActivePopover,
    palette: PaletteState,
    pages: StudyPagesState,
    book_picker_input: Entity<TextInput>,
    note_popover_input: Entity<TextInput>,
    sidebar: SidebarState,
    reader: ReaderState,
    scrollbar: BibleScrollbarState,
    reading_tracker: crate::reading::Tracker,
    started_at: Instant,
    search_input: Entity<TextInput>,
    online_gen: Arc<AtomicU64>,
    status_message: Option<String>,
    init_elapsed_ms: Option<f64>,
    _subscriptions: Vec<gpui::Subscription>,
}

impl BibleAppShell {
    /// Creates the shell immediately (while background startup may still be running) or with
    /// pre-initialized backend state (for `TestAppContext` tests).
    pub fn new(init: Option<Init>, online_gen: Arc<AtomicU64>, cx: &mut Context<Self>) -> Self {
        let initial_theme = init.as_ref().map_or(Theme::Light, |i| i.settings.theme);
        let search_input = cx.new(|cx| TextInput::new("Search or jump…", initial_theme, cx));
        let book_picker_input = cx.new(|cx| TextInput::new("Filter books…", initial_theme, cx));
        let note_popover_input = cx.new(|cx| TextInput::new("Write a study note…", initial_theme, cx).multiline(true));
        let palette = PaletteState::new(initial_theme, cx);
        let pages = StudyPagesState::new(initial_theme, cx);
        let sidebar = SidebarState::new(initial_theme, cx);
        let mut subscriptions = vec![
            cx.subscribe(&search_input, Self::on_search_event),
            cx.subscribe(&book_picker_input, |this, _, ev, cx| match ev {
                TextInputEvent::Changed(_) => cx.notify(),
                TextInputEvent::Escape => {
                    if matches!(this.active_popover, ActivePopover::BookPicker { .. }) {
                        this.active_popover = ActivePopover::None;
                    }
                    cx.notify();
                }
                TextInputEvent::Submit(_) => {}
            }),
            palette.subscribe(cx, Self::on_palette_input),
            pages.subscribe_note_editor(cx, |_, ev, cx| {
                if matches!(ev, TextInputEvent::Changed(_)) {
                    cx.notify();
                }
            }),
        ];
        subscriptions.extend(sidebar.subscribe(
            cx,
            |this, ev, cx| {
                if matches!(ev, TextInputEvent::Changed(_) | TextInputEvent::Escape) {
                    cx.notify();
                }
                let _ = this;
            },
            |this, ev, cx| this.on_sidebar_search_input(ev, cx),
        ));

        let mut shell = Self {
            focus_handle: cx.focus_handle(),
            backend: None,
            history: History::default(),
            active_chapter: ChapterIdx::new(BookId(42), 1).unwrap_or(ChapterIdx(0)),
            active_verse: 1,
            active_page: Page::Reader,
            sidebar_open: false,
            active_popover: ActivePopover::None,
            palette,
            pages,
            book_picker_input,
            note_popover_input,
            sidebar,
            reader: ReaderState::new(),
            scrollbar: BibleScrollbarState::new(),
            reading_tracker: crate::reading::Tracker::default(),
            started_at: Instant::now(),
            search_input,
            online_gen,
            status_message: None,
            init_elapsed_ms: None,
            _subscriptions: subscriptions,
        };
        let shell_weak = cx.entity().downgrade();
        shell.reader.list_state.set_scroll_handler(move |_ev, _window, cx| {
            let _ = shell_weak.update(cx, |this, cx| {
                this.sync_scroll_position(cx);
            });
        });
        if let Some(init) = init {
            shell.apply_init(init, cx);
        }
        shell
    }

    /// Applies completed background initialization to the live shell and drains queued deep links.
    pub fn apply_init(&mut self, init: Init, cx: &mut Context<Self>) {
        crate::theme::set_accent(init.settings.accent);
        let chapter_idx = ChapterIdx(init.settings.chapter.min(ChapterIdx::LAST.0));
        self.active_chapter = chapter_idx;
        self.active_verse = init.settings.verse.max(1);
        self.sidebar_open = init.settings.sidebar_open;
        self.init_elapsed_ms = Some(init.elapsed.as_secs_f64() * 1000.0);
        let theme = init.settings.theme;
        self.sidebar.tab = init.settings.sidebar_tab;
        self.sidebar.expanded_book = Some(chapter_idx.book());
        self.sidebar.set_theme(theme, cx);
        self.palette.set_theme(theme, cx);
        self.pages.set_theme(theme, cx);
        self.book_picker_input.update(cx, |i, cx| i.set_theme(theme, cx));
        self.note_popover_input.update(cx, |i, cx| i.set_theme(theme, cx));
        self.backend = Some(Backend {
            study: init.study,
            library: init.library,
            settings: init.settings,
        });
        self.sync_reader();
        self.search_input.update(cx, |input, cx| input.set_theme(theme, cx));
        self.drain_deep_links(cx);
        self.sync_menus(cx);
        cx.notify();
    }

    fn active_columns(&self) -> Vec<String> {
        let Some(b) = &self.backend else {
            return vec![bible_core::bundled::DEFAULT_ID.into()];
        };
        let mut cols = vec![b.settings.translation.clone()];
        if b.settings.parallel_on {
            for id in &b.settings.parallel {
                if !cols.contains(id) && b.library.contains(id) {
                    cols.push(id.clone());
                }
            }
        }
        cols
    }

    fn sync_reader(&mut self) {
        let cols = self.active_columns();
        let online_gen = self.online_gen.load(Ordering::Relaxed);
        let anchor_ch = self.active_chapter;
        let anchor_v = self.active_verse;
        if let Some(b) = &self.backend {
            self.reader.sync(&b.library, &cols, &b.settings.typo, online_gen, anchor_ch, anchor_v);
        }
    }

    fn sync_scroll_position(&mut self, cx: &mut Context<Self>) {
        let now_secs = self.started_at.elapsed().as_secs_f64();
        let mut changed = false;
        if let Some(b) = &mut self.backend
            && let Some((ch, v)) = self.reader.visible_anchor(&b.library)
        {
            if ch != self.active_chapter || v != self.active_verse {
                self.active_chapter = ch;
                self.active_verse = v;
                changed = true;
            }
            self.reading_tracker.tick(
                now_secs,
                true,
                ch,
                v,
                &b.settings.translation,
                &b.library,
                &mut b.study,
            );
        }
        if changed {
            cx.notify();
        }
    }

    fn settings(&self) -> Option<&Settings> {
        self.backend.as_ref().map(|b| &b.settings)
    }

    pub fn theme(&self) -> Theme {
        self.settings().map_or(Theme::Light, |s| s.theme)
    }

    pub fn active_chapter(&self) -> ChapterIdx {
        self.active_chapter
    }

    pub fn active_verse(&self) -> u8 {
        self.active_verse
    }

    pub fn active_page(&self) -> Page {
        self.active_page
    }

    pub fn sidebar_open(&self) -> bool {
        self.sidebar_open
    }

    pub fn parallel_on(&self) -> bool {
        self.settings().is_some_and(|s| s.parallel_on)
    }

    fn palette(&self) -> &'static Palette {
        let accent = self.settings().map_or(crate::theme::Accent::Ink, |s| s.accent);
        theme::palette(self.theme(), accent)
    }

    fn menu_state(&self) -> MenuState {
        match self.settings() {
            Some(s) => MenuState {
                theme: s.theme,
                mode: s.typo.mode,
                sidebar_open: self.sidebar_open,
                parallel_on: s.parallel_on,
                red_letters: s.typo.red_letters,
                page: self.active_page,
            },
            None => MenuState::default(),
        }
    }

    fn sync_menus(&self, cx: &mut Context<Self>) {
        actions::set_app_menus(cx, self.menu_state());
    }

    fn save_settings(&mut self) {
        if let Some(b) = &mut self.backend {
            b.settings.chapter = self.active_chapter.0;
            b.settings.verse = self.active_verse;
            b.settings.sidebar_open = self.sidebar_open;
            b.settings.save(&mut b.study);
        }
    }

    fn jump_to(&mut self, chapter: ChapterIdx, verse: u8, record_history: bool, cx: &mut Context<Self>) {
        let clamped = ChapterIdx(chapter.0.min(ChapterIdx::LAST.0));
        let verse = verse.max(1);
        if record_history && (clamped != self.active_chapter || verse != self.active_verse) {
            self.history.push((self.active_chapter, self.active_verse));
        }
        self.active_chapter = clamped;
        self.active_verse = verse;
        if self.active_page != Page::Reader {
            self.active_page = Page::Reader;
            self.search_input.update(cx, |i, cx| {
                i.set_placeholder(Page::Reader.placeholder(), cx);
                i.set_value("", cx);
            });
        }
        if let Some(b) = &self.backend {
            self.reader.jump_to(&b.library, clamped, verse, false);
        }
        self.save_settings();
        self.sync_menus(cx);
        cx.notify();
    }

    /// Consumes any queued `bible://` links from CLI arguments or macOS Apple Events.
    pub fn drain_deep_links(&mut self, cx: &mut Context<Self>) {
        let links = crate::deep_link::take();
        for link in links {
            if let Some(trans_id) = link.translation.as_deref()
                && let Some(b) = &mut self.backend
                && b.library.contains(trans_id)
            {
                b.settings.translation = trans_id.to_string();
            }
            if let Some(ch) = ChapterIdx::new(link.reference.book, link.reference.chapter) {
                let v = link.reference.verse.unwrap_or(1);
                self.jump_to(ch, v, true, cx);
                self.status_message = Some(format!("Opened {}", link.reference.display()));
            }
        }
    }

    fn handle_wake(&mut self, event: WakeEvent, cx: &mut Context<Self>) {
        match event {
            WakeEvent::OnlineUpdated => {
                self.online_gen.fetch_add(1, Ordering::Relaxed);
                self.sync_reader();
                cx.notify();
            }
            WakeEvent::DeepLink => {
                self.drain_deep_links(cx);
                cx.notify();
            }
            WakeEvent::Updater => {
                cx.notify();
            }
        }
    }

    fn on_search_event(
        &mut self,
        _input: Entity<TextInput>,
        event: &TextInputEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            TextInputEvent::Submit(query) => {
                if self.active_page != Page::Reader {
                    cx.notify();
                    return;
                }
                let trimmed = query.trim();
                if let Some(r) = bible_core::reference::parse(trimmed)
                    && let Some(ch) = ChapterIdx::new(r.book, r.chapter)
                {
                    let verse = r.verse.unwrap_or(1);
                    self.jump_to(ch, verse, true, cx);
                    self.status_message = Some(format!("Jumped to {}", r.display()));
                } else if !trimmed.is_empty() {
                    self.sidebar_open = true;
                    self.sidebar.tab = crate::actions::SidebarTab::Search;
                    self.sidebar.search_input.update(cx, |i, cx| i.set_value(trimmed.to_string(), cx));
                    if let Some(b) = &self.backend {
                        self.sidebar.run_search(trimmed, &b.library, &b.settings);
                        self.reader.search_query = Some(trimmed.to_string());
                        self.reader.whole_words = b.settings.whole_words;
                    }
                    self.save_settings();
                    self.sync_menus(cx);
                    cx.notify();
                }
            }
            TextInputEvent::Escape => {
                self.status_message = None;
                cx.notify();
            }
            TextInputEvent::Changed(_) => {
                if self.active_page != Page::Reader {
                    cx.notify();
                }
            }
        }
    }

    fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        if let Some(b) = &mut self.backend {
            b.settings.theme = theme;
            b.settings.theme_system = false;
            b.settings.save(&mut b.study);
        }
        self.search_input.update(cx, |input, cx| input.set_theme(theme, cx));
        self.sidebar.set_theme(theme, cx);
        self.palette.set_theme(theme, cx);
        self.pages.set_theme(theme, cx);
        self.book_picker_input.update(cx, |i, cx| i.set_theme(theme, cx));
        self.note_popover_input.update(cx, |i, cx| i.set_theme(theme, cx));
        self.sync_menus(cx);
        cx.notify();
    }

    fn on_open_palette(&mut self, _: &actions::OpenPalette, window: &mut Window, cx: &mut Context<Self>) {
        self.active_popover = ActivePopover::None;
        self.palette.open(window, cx);
        cx.notify();
    }

    fn on_palette_input(&mut self, event: &TextInputEvent, cx: &mut Context<Self>) {
        match event {
            TextInputEvent::Changed(_) => {
                self.palette.selected = 0;
                cx.notify();
            }
            TextInputEvent::Submit(q) => {
                let action = self.backend.as_ref().and_then(|b| {
                    let items = PaletteState::items(q, &b.library, &self.history, &b.settings);
                    items.get(self.palette.selected).or_else(|| items.first()).map(|i| i.action.clone())
                });
                if let Some(action) = action {
                    self.handle_palette_action(action, cx);
                } else {
                    self.palette.close();
                    cx.notify();
                }
            }
            TextInputEvent::Escape => {
                self.palette.close();
                cx.notify();
            }
        }
    }

    pub fn handle_palette_action(&mut self, action: PaletteAction, cx: &mut Context<Self>) {
        match action {
            PaletteAction::MoveUp => {
                self.palette.selected = self.palette.selected.saturating_sub(1);
                cx.notify();
                return;
            }
            PaletteAction::MoveDown => {
                let count = self.backend.as_ref().map_or(0, |b| {
                    let q = self.palette.query_input.read(cx).value();
                    PaletteState::items(q, &b.library, &self.history, &b.settings).len()
                });
                if count > 0 {
                    self.palette.selected = (self.palette.selected + 1).min(count - 1);
                }
                cx.notify();
                return;
            }
            _ => {}
        }
        self.palette.close();
        match action {
            PaletteAction::Jump(ch, v) => {
                self.jump_to(ch, v, true, cx);
                self.reader.trigger_flash(bible_core::VerseRef::new(ch.book(), ch.chapter(), v));
            }
            PaletteAction::SetTheme(t) => self.set_theme(t, cx),
            PaletteAction::ToggleSidebar => {
                self.sidebar_open = !self.sidebar_open;
                self.save_settings();
                self.sync_menus(cx);
            }
            PaletteAction::ToggleParallel => {
                if let Some(b) = &mut self.backend {
                    b.settings.parallel_on = !b.settings.parallel_on;
                    b.settings.save(&mut b.study);
                }
                self.sync_reader();
                self.sync_menus(cx);
            }
            PaletteAction::ToggleTextFormat => {
                self.active_popover = ActivePopover::TextFormat;
            }
            PaletteAction::ToggleMode => {
                self.apply_format_change(
                    FormatChange::Mode(match self.settings().map_or(Mode::Paragraph, |s| s.typo.mode) {
                        Mode::Paragraph => Mode::VersePerLine,
                        Mode::VersePerLine => Mode::Paragraph,
                    }),
                    cx,
                );
            }
            PaletteAction::ToggleRedLetters => {
                self.apply_format_change(FormatChange::ToggleRedLetters, cx);
            }
            PaletteAction::TogglePresenter => {
                self.status_message = Some("Presentation Mode lands in M4".into());
            }
            PaletteAction::OpenPage(page) => {
                self.on_open_page(page, cx);
            }
            PaletteAction::CheckForUpdates => {
                crate::updater::check_for_updates(true);
            }
            PaletteAction::MoveUp | PaletteAction::MoveDown | PaletteAction::Close => {}
        }
        cx.notify();
    }

    pub fn handle_popover_event(&mut self, event: PopoverEvent, cx: &mut Context<Self>) {
        match event {
            PopoverEvent::Close => {
                self.active_popover = ActivePopover::None;
                cx.notify();
            }
            PopoverEvent::SelectBook(book) => {
                self.active_popover = ActivePopover::BookPicker { selected_book: book };
                cx.notify();
            }
            PopoverEvent::JumpChapter(ch, v) => {
                self.active_popover = ActivePopover::None;
                self.jump_to(ch, v, true, cx);
            }
            PopoverEvent::SetTranslation(id) => {
                if let Some(b) = &mut self.backend
                    && b.library.contains(&id)
                {
                    b.settings.translation = id;
                    b.settings.save(&mut b.study);
                }
                self.active_popover = ActivePopover::None;
                self.sync_reader();
                self.sync_menus(cx);
                cx.notify();
            }
            PopoverEvent::ToggleParallelTranslation(id) => {
                if let Some(b) = &mut self.backend {
                    if b.settings.parallel.contains(&id) {
                        b.settings.parallel.retain(|p| p != &id);
                        if b.settings.parallel.is_empty() {
                            b.settings.parallel_on = false;
                        }
                    } else {
                        b.settings.parallel.push(id);
                        b.settings.parallel_on = true;
                    }
                    b.settings.save(&mut b.study);
                }
                self.sync_reader();
                self.sync_menus(cx);
                cx.notify();
            }
            PopoverEvent::Highlight(color) => self.apply_highlight(color, cx),
            PopoverEvent::ToggleBookmark => {
                if let Some(b) = &mut self.backend {
                    let _ = self.reader.toggle_bookmark(&mut b.study);
                }
                cx.notify();
            }
            PopoverEvent::OpenNote(verse) => {
                let existing = self
                    .backend
                    .as_ref()
                    .and_then(|b| b.study.note(verse))
                    .map(|n| n.body.clone())
                    .unwrap_or_default();
                self.note_popover_input.update(cx, |i, cx| i.set_value(existing.clone(), cx));
                self.active_popover = ActivePopover::Note { verse, saved_base: existing, error: None };
                cx.notify();
            }
            PopoverEvent::SaveNote(verse, body) => {
                let saved_base = match &self.active_popover {
                    ActivePopover::Note { saved_base, .. } => saved_base.clone(),
                    _ => String::new(),
                };
                if let Some(b) = &mut self.backend {
                    match persist_note_edit(&mut b.study, verse, &body, &saved_base) {
                        Ok(()) => {
                            self.active_popover = ActivePopover::None;
                            self.status_message = Some(format!("Saved note on {verse}"));
                        }
                        Err(err) => {
                            self.active_popover = ActivePopover::Note {
                                verse,
                                saved_base,
                                error: Some(err),
                            };
                        }
                    }
                }
                cx.notify();
            }
            PopoverEvent::DeleteNote(verse) => {
                if let Some(b) = &mut self.backend {
                    let _ = b.study.set_note(verse, "");
                }
                self.active_popover = ActivePopover::None;
                cx.notify();
            }
            PopoverEvent::OpenCompare(verse) => {
                self.active_popover = ActivePopover::Compare(verse);
                cx.notify();
            }
            PopoverEvent::CopyWithRef => self.on_copy_selected(true, cx),
            PopoverEvent::CopyTextOnly => self.on_copy_selected(false, cx),
            PopoverEvent::PresentVerse(v) => {
                self.status_message = Some(format!("Present {v} (Live Presenter lands in M4)"));
                cx.notify();
            }
        }
    }

    fn on_sidebar_search_input(&mut self, event: &TextInputEvent, cx: &mut Context<Self>) {
        match event {
            TextInputEvent::Changed(q) => {
                if let Some(b) = &self.backend {
                    self.sidebar.run_search(q, &b.library, &b.settings);
                    self.reader.search_query = if q.trim().is_empty() { None } else { Some(q.clone()) };
                    self.reader.whole_words = b.settings.whole_words;
                }
                cx.notify();
            }
            TextInputEvent::Submit(_) => {
                if let Some(vref) = self.sidebar.step_search(1) {
                    self.jump_to(vref.chapter_idx(), vref.verse, true, cx);
                    self.reader.trigger_flash(vref);
                }
            }
            TextInputEvent::Escape => {
                self.reader.search_query = None;
                cx.notify();
            }
        }
    }

    pub fn handle_sidebar_event(&mut self, event: SidebarEvent, cx: &mut Context<Self>) {
        match event {
            SidebarEvent::SelectTab(tab) => {
                self.sidebar.tab = tab;
                if let Some(b) = &mut self.backend {
                    b.settings.sidebar_tab = tab;
                    b.settings.save(&mut b.study);
                }
                cx.notify();
            }
            SidebarEvent::JumpChapter(ch, verse) => {
                self.jump_to(ch, verse, true, cx);
            }
            SidebarEvent::TogglePin(book) => {
                if let Some(b) = &mut self.backend {
                    if b.settings.is_pinned(book) {
                        b.settings.unpin_book(book);
                    } else {
                        b.settings.pin_book(book);
                    }
                    b.settings.save(&mut b.study);
                }
                cx.notify();
            }
            SidebarEvent::SetGrouping(grouping) => {
                if let Some(b) = &mut self.backend {
                    b.settings.book_grouping = grouping;
                    b.settings.save(&mut b.study);
                }
                cx.notify();
            }
            SidebarEvent::ToggleExpandBook(book) => {
                self.sidebar.expanded_book = if self.sidebar.expanded_book == Some(book) {
                    None
                } else {
                    Some(book)
                };
                cx.notify();
            }
            SidebarEvent::ToggleGroupCollapse(name) => {
                if !self.sidebar.collapsed_groups.remove(name) {
                    self.sidebar.collapsed_groups.insert(name);
                }
                cx.notify();
            }
            SidebarEvent::SetSearchScope(scope) => {
                self.sidebar.search_scope = scope;
                let q = self.sidebar.search_input.read(cx).value().to_string();
                if let Some(b) = &self.backend {
                    self.sidebar.run_search(&q, &b.library, &b.settings);
                }
                cx.notify();
            }
            SidebarEvent::ToggleWholeWords => {
                let q = self.sidebar.search_input.read(cx).value().to_string();
                if let Some(b) = &mut self.backend {
                    b.settings.whole_words = !b.settings.whole_words;
                    b.settings.save(&mut b.study);
                    self.reader.whole_words = b.settings.whole_words;
                    self.sidebar.run_search(&q, &b.library, &b.settings);
                }
                cx.notify();
            }
            SidebarEvent::SelectSearchHit(i) => {
                self.sidebar.search_active_hit = Some(i);
                if let Some(hit) = self.sidebar.search_hits.get(i) {
                    let vref = hit.vref;
                    self.jump_to(vref.chapter_idx(), vref.verse, true, cx);
                    self.reader.trigger_flash(vref);
                }
            }
            SidebarEvent::ClearSearch => {
                self.sidebar.search_input.update(cx, |i, cx| i.set_value("", cx));
                self.sidebar.search_hits.clear();
                self.sidebar.search_total = 0;
                self.sidebar.search_active_hit = None;
                self.reader.search_query = None;
                cx.notify();
            }
            SidebarEvent::OpenPage(page) => {
                self.on_open_page(page, cx);
            }
        }
    }

    // --- Action handlers ---

    fn on_toggle_sidebar(&mut self, _: &actions::ToggleSidebar, _w: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_open = !self.sidebar_open;
        self.save_settings();
        self.sync_menus(cx);
        cx.notify();
    }

    fn on_cycle_theme(&mut self, _: &actions::CycleTheme, _w: &mut Window, cx: &mut Context<Self>) {
        let next = self.theme().next();
        self.set_theme(next, cx);
    }

    fn on_set_theme_light(&mut self, _: &actions::SetThemeLight, _w: &mut Window, cx: &mut Context<Self>) {
        self.set_theme(Theme::Light, cx);
    }

    fn on_set_theme_sepia(&mut self, _: &actions::SetThemeSepia, _w: &mut Window, cx: &mut Context<Self>) {
        self.set_theme(Theme::Sepia, cx);
    }

    fn on_set_theme_dark(&mut self, _: &actions::SetThemeDark, _w: &mut Window, cx: &mut Context<Self>) {
        self.set_theme(Theme::Dark, cx);
    }

    fn on_toggle_parallel(&mut self, _: &actions::ToggleParallel, _w: &mut Window, cx: &mut Context<Self>) {
        if let Some(b) = &mut self.backend {
            b.settings.parallel_on = !b.settings.parallel_on;
            b.settings.save(&mut b.study);
        }
        self.sync_reader();
        self.sync_menus(cx);
        cx.notify();
    }

    fn on_toggle_mode(&mut self, _: &actions::ToggleMode, _w: &mut Window, cx: &mut Context<Self>) {
        if let Some(b) = &mut self.backend {
            b.settings.typo.mode = match b.settings.typo.mode {
                Mode::Paragraph => Mode::VersePerLine,
                Mode::VersePerLine => Mode::Paragraph,
            };
            b.settings.save(&mut b.study);
        }
        self.sync_reader();
        self.sync_menus(cx);
        cx.notify();
    }

    fn on_toggle_red_letters(&mut self, _: &actions::ToggleRedLetters, _w: &mut Window, cx: &mut Context<Self>) {
        if let Some(b) = &mut self.backend {
            b.settings.typo.red_letters = !b.settings.typo.red_letters;
            b.settings.save(&mut b.study);
        }
        self.sync_menus(cx);
        cx.notify();
    }

    fn on_font_increase(&mut self, _: &actions::FontIncrease, _w: &mut Window, cx: &mut Context<Self>) {
        if let Some(b) = &mut self.backend {
            b.settings.typo.size = (b.settings.typo.size + 1.0).min(32.0);
            b.settings.save(&mut b.study);
        }
        cx.notify();
    }

    fn on_font_decrease(&mut self, _: &actions::FontDecrease, _w: &mut Window, cx: &mut Context<Self>) {
        if let Some(b) = &mut self.backend {
            b.settings.typo.size = (b.settings.typo.size - 1.0).max(14.0);
            b.settings.save(&mut b.study);
        }
        cx.notify();
    }

    fn on_font_reset(&mut self, _: &actions::FontReset, _w: &mut Window, cx: &mut Context<Self>) {
        if let Some(b) = &mut self.backend {
            b.settings.typo.size = theme::reading::SIZE_DEFAULT;
            b.settings.save(&mut b.study);
        }
        cx.notify();
    }

    fn on_prev_chapter(&mut self, _: &actions::PrevChapter, _w: &mut Window, cx: &mut Context<Self>) {
        if self.active_chapter.0 > 0 {
            self.jump_to(ChapterIdx(self.active_chapter.0 - 1), 1, true, cx);
        }
    }

    fn on_next_chapter(&mut self, _: &actions::NextChapter, _w: &mut Window, cx: &mut Context<Self>) {
        if usize::from(self.active_chapter.0 + 1) < CHAPTER_COUNT {
            self.jump_to(ChapterIdx(self.active_chapter.0 + 1), 1, true, cx);
        }
    }

    fn on_nav_back(&mut self, _: &actions::NavBack, _w: &mut Window, cx: &mut Context<Self>) {
        if let Some((ch, v)) = self.history.back((self.active_chapter, self.active_verse)) {
            self.jump_to(ch, v, false, cx);
        }
    }

    fn on_nav_forward(&mut self, _: &actions::NavForward, _w: &mut Window, cx: &mut Context<Self>) {
        if let Some((ch, v)) = self.history.forward((self.active_chapter, self.active_verse)) {
            self.jump_to(ch, v, false, cx);
        }
    }

    fn on_focus_search(&mut self, _: &actions::FocusSearch, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self.search_input.read(cx).focus_handle(cx);
        focus.focus(window, cx);
    }

    fn on_open_page(&mut self, page: Page, cx: &mut Context<Self>) {
        if self.active_page != page {
            self.active_page = page;
            self.active_popover = ActivePopover::None;
            self.search_input.update(cx, |i, cx| {
                i.set_placeholder(page.placeholder(), cx);
                i.set_value("", cx);
            });
            if page == Page::Notes
                && let Some(b) = &self.backend
            {
                self.pages.ensure_note_selected(&b.study, cx);
            }
        }
        self.sync_menus(cx);
        cx.notify();
    }

    pub fn handle_page_event(&mut self, event: PageEvent, cx: &mut Context<Self>) {
        match event {
            PageEvent::BackToReader => self.on_open_page(Page::Reader, cx),
            PageEvent::Jump(ch, v) => {
                self.jump_to(ch, v, true, cx);
                self.reader.trigger_flash(bible_core::VerseRef::new(ch.book(), ch.chapter(), v));
            }
            PageEvent::SetTranslationFilter(f) => {
                self.pages.translation_filter = f;
                cx.notify();
            }
            PageEvent::ToggleTranslationSort => {
                self.pages.translation_sort = match self.pages.translation_sort {
                    super::pages::TranslationSort::Kind => super::pages::TranslationSort::Name,
                    super::pages::TranslationSort::Name => super::pages::TranslationSort::Kind,
                };
                cx.notify();
            }
            PageEvent::SelectTranslation(id) => {
                self.pages.selected_translation = Some(id);
                cx.notify();
            }
            PageEvent::ActivateTranslation(id) => {
                if let Some(b) = &mut self.backend
                    && b.library.contains(&id)
                {
                    b.settings.translation = id;
                    b.settings.save(&mut b.study);
                }
                self.sync_reader();
                self.sync_menus(cx);
                cx.notify();
            }
            PageEvent::ToggleParallelTranslation(id) => {
                if let Some(b) = &mut self.backend {
                    if b.settings.parallel.contains(&id) {
                        b.settings.parallel.retain(|p| p != &id);
                        if b.settings.parallel.is_empty() {
                            b.settings.parallel_on = false;
                        }
                    } else {
                        b.settings.parallel.push(id);
                        b.settings.parallel_on = true;
                    }
                    b.settings.save(&mut b.study);
                }
                self.sync_reader();
                self.sync_menus(cx);
                cx.notify();
            }
            PageEvent::RemoveTranslation(id) => {
                if let Some(b) = &mut self.backend {
                    match b.library.remove(&id) {
                        Ok(()) => {
                            if b.settings.translation == id {
                                b.settings.translation = bible_core::bundled::DEFAULT_ID.into();
                            }
                            b.settings.parallel.retain(|p| p != &id);
                            if b.settings.parallel.is_empty() {
                                b.settings.parallel_on = false;
                            }
                            b.settings.save(&mut b.study);
                            self.status_message = Some(format!("Removed translation {id}"));
                        }
                        Err(e) => {
                            self.status_message = Some(format!("Could not remove translation: {e}"));
                        }
                    }
                }
                self.sync_reader();
                self.sync_menus(cx);
                cx.notify();
            }
            PageEvent::OpenTranslationSettings => {
                self.status_message = Some("Translation API settings land in M5".into());
                cx.notify();
            }
            PageEvent::RemoveBookmark(vref) => {
                if let Some(b) = &mut self.backend {
                    let _ = b.study.set_bookmark(vref, None);
                }
                cx.notify();
            }
            PageEvent::SetHighlightFilter(color) => {
                self.pages.highlight_filter = color;
                cx.notify();
            }
            PageEvent::RemoveHighlight(vref, start) => {
                if let Some(b) = &mut self.backend {
                    let _ = b.study.remove_highlight(vref, start);
                }
                cx.notify();
            }
            PageEvent::SelectNote(vref) => {
                if let Some(b) = &self.backend {
                    self.pages.select_note(vref, &b.study, cx);
                }
                cx.notify();
            }
            PageEvent::SaveNote(vref, body) => {
                if let Some(b) = &mut self.backend {
                    let base = self.pages.note_saved_base.clone();
                    match persist_note_edit(&mut b.study, vref, &body, &base) {
                        Ok(()) => {
                            self.pages.note_saved_base = body;
                            self.pages.note_error = None;
                            self.status_message = Some(format!("Saved note on {vref}"));
                        }
                        Err(err) => {
                            self.pages.note_error = Some(err);
                        }
                    }
                }
                cx.notify();
            }
            PageEvent::DeleteNote(vref) => {
                if let Some(b) = &mut self.backend {
                    let _ = b.study.set_note(vref, "");
                    self.pages.ensure_note_selected(&b.study, cx);
                }
                cx.notify();
            }
            PageEvent::SetHistoryRange(range) => {
                self.pages.history_range = range;
                cx.notify();
            }
            PageEvent::ClearHistory(since) => {
                if let Some(b) = &mut self.backend {
                    let _ = b.study.clear_reading(since);
                }
                cx.notify();
            }
            PageEvent::SelectSermon(dir) => {
                self.pages.selected_sermon = Some(dir);
                cx.notify();
            }
            PageEvent::DeleteSermon(dir) => {
                let _ = crate::sermon::delete_sermon(&dir);
                if self.pages.selected_sermon.as_ref() == Some(&dir) {
                    self.pages.selected_sermon = None;
                }
                cx.notify();
            }
        }
    }

    fn on_check_updates(&mut self, _: &actions::CheckForUpdates, _w: &mut Window, cx: &mut Context<Self>) {
        crate::updater::check_for_updates(true);
        self.status_message = Some("Checking for updates…".into());
        cx.notify();
    }

    fn active_translation_abbrev(&self) -> String {
        let Some(b) = &self.backend else {
            return "KJV".into();
        };
        b.library
            .entries()
            .iter()
            .find(|e| e.meta.id == b.settings.translation)
            .map(|e| e.meta.abbrev.clone())
            .unwrap_or_else(|| b.settings.translation.to_uppercase())
    }

    fn active_chapter_label(&self) -> String {
        format!("{} {}", self.active_chapter.book().info().name, self.active_chapter.chapter())
    }

    fn apply_highlight(&mut self, color: Option<HighlightColor>, cx: &mut Context<Self>) {
        let cols = self.active_columns();
        let changed = if let Some(b) = &mut self.backend {
            self.reader.apply_highlight(color, &mut b.study, &b.library, &cols)
        } else {
            false
        };
        if changed {
            cx.notify();
        }
    }

    fn on_toggle_bookmark(&mut self, _: &actions::ToggleBookmark, _w: &mut Window, cx: &mut Context<Self>) {
        if let Some(b) = &mut self.backend
            && let Some(added) = self.reader.toggle_bookmark(&mut b.study)
        {
            self.status_message = Some(if added { "Bookmarked verse".into() } else { "Removed bookmark".into() });
            cx.notify();
        }
    }

    fn on_clear_selection(&mut self, _: &actions::ClearSelection, _w: &mut Window, cx: &mut Context<Self>) {
        if self.palette.open {
            self.palette.close();
            cx.notify();
            return;
        }
        if self.active_popover != ActivePopover::None {
            self.active_popover = ActivePopover::None;
            cx.notify();
            return;
        }
        if !self.reader.selection.is_empty() {
            self.reader.clear_selection();
            cx.notify();
        }
    }

    fn on_toggle_text_format(&mut self, _: &actions::ToggleTextFormat, _w: &mut Window, cx: &mut Context<Self>) {
        self.active_popover = if self.active_popover == ActivePopover::TextFormat {
            ActivePopover::None
        } else {
            ActivePopover::TextFormat
        };
        cx.notify();
    }

    pub fn apply_format_change(&mut self, change: FormatChange, cx: &mut Context<Self>) {
        if matches!(change, FormatChange::Close) {
            self.active_popover = ActivePopover::None;
            cx.notify();
            return;
        }
        let mut new_theme = None;
        if let Some(b) = &mut self.backend {
            apply_format_change(&mut b.settings.theme, &mut b.settings.typo, &change);
            if matches!(change, FormatChange::SetTheme(_)) {
                b.settings.theme_system = false;
                new_theme = Some(b.settings.theme);
            }
            b.settings.save(&mut b.study);
        }
        if let Some(t) = new_theme {
            self.search_input.update(cx, |input, cx| input.set_theme(t, cx));
            self.sidebar.set_theme(t, cx);
            self.palette.set_theme(t, cx);
            self.book_picker_input.update(cx, |i, cx| i.set_theme(t, cx));
            self.note_popover_input.update(cx, |i, cx| i.set_theme(t, cx));
        }
        self.sync_reader();
        self.sync_menus(cx);
        cx.notify();
    }

    fn on_scroll_down(&mut self, _: &actions::ScrollDown, _w: &mut Window, cx: &mut Context<Self>) {
        self.reader.scroll_by(72.0);
        self.sync_scroll_position(cx);
    }

    fn on_scroll_up(&mut self, _: &actions::ScrollUp, _w: &mut Window, cx: &mut Context<Self>) {
        self.reader.scroll_by(-72.0);
        self.sync_scroll_position(cx);
    }

    fn on_page_down(&mut self, _: &actions::PageDown, _w: &mut Window, cx: &mut Context<Self>) {
        let page = self.reader.viewport_height() * 0.85;
        self.reader.scroll_by(page);
        self.sync_scroll_position(cx);
    }

    fn on_page_up(&mut self, _: &actions::PageUp, _w: &mut Window, cx: &mut Context<Self>) {
        let page = self.reader.viewport_height() * 0.85;
        self.reader.scroll_by(-page);
        self.sync_scroll_position(cx);
    }

    fn on_copy_selected(&mut self, with_ref: bool, cx: &mut Context<Self>) {
        let cols = self.active_columns();
        let text = self
            .backend
            .as_ref()
            .and_then(|b| self.reader.selected_copy_text(&b.library, &cols, with_ref));
        if let Some(text) = text {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.status_message = Some(if with_ref { "Copied passage".into() } else { "Copied text".into() });
            cx.notify();
        }
    }

    pub fn remove_parallel_column(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(b) = &mut self.backend {
            b.settings.parallel.retain(|p| p != id);
            if b.settings.parallel.is_empty() {
                b.settings.parallel_on = false;
            }
            b.settings.save(&mut b.study);
        }
        self.sync_reader();
        self.sync_menus(cx);
        cx.notify();
    }

    pub fn add_next_parallel_column(&mut self, cx: &mut Context<Self>) {
        let current = self.active_columns();
        if let Some(b) = &mut self.backend {
            let next = b
                .library
                .entries()
                .iter()
                .find(|e| e.is_local() && !current.contains(&e.meta.id))
                .map(|e| e.meta.id.clone());
            if let Some(id) = next {
                b.settings.parallel.push(id);
                b.settings.parallel_on = true;
                b.settings.save(&mut b.study);
            }
        }
        self.sync_reader();
        self.sync_menus(cx);
        cx.notify();
    }

    fn reader_actions(&self, cx: &mut Context<Self>) -> ReaderActions {
        let weak_down = cx.entity().downgrade();
        let weak_drag = cx.entity().downgrade();
        let weak_up = cx.entity().downgrade();
        let weak_rm = cx.entity().downgrade();
        let weak_add = cx.entity().downgrade();
        ReaderActions {
            on_pointer_down: std::rc::Rc::new(move |vref, ch_off, col, shift, pos, cx| {
                let _ = weak_down.update(cx, |this, cx| {
                    this.reader.begin_pointer_selection(vref, ch_off, col, shift, pos);
                    cx.notify();
                });
            }),
            on_pointer_drag: std::rc::Rc::new(move |vref, ch_off, col, pos, cx| {
                let _ = weak_drag.update(cx, |this, cx| {
                    let cols = this.active_columns();
                    if let Some(b) = &this.backend {
                        this.reader.update_pointer_drag(vref, ch_off, col, pos, &b.library, &cols);
                        cx.notify();
                    }
                });
            }),
            on_pointer_up: std::rc::Rc::new(move |cx| {
                let _ = weak_up.update(cx, |this, cx| {
                    this.reader.finish_pointer_selection();
                    cx.notify();
                });
            }),
            on_remove_parallel: std::rc::Rc::new(move |id, cx| {
                let _ = weak_rm.update(cx, |this, cx| {
                    this.remove_parallel_column(&id, cx);
                });
            }),
            on_add_parallel: std::rc::Rc::new(move |cx| {
                let _ = weak_add.update(cx, |this, cx| {
                    this.add_next_parallel_column(cx);
                });
            }),
        }
    }

    fn render_reader_block(
        &mut self,
        ix: usize,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette();
        let is_dark = self.theme().is_dark();
        let actions = self.reader_actions(cx);
        let Some(b) = &self.backend else {
            return div().into_any_element();
        };
        self.reader.render_item(
            ix,
            &b.library,
            &b.study,
            &b.settings.typo,
            p,
            is_dark,
            b.settings.flash_jumps,
            Some(&actions),
        )
    }

    fn render_titlebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette();
        let theme = self.theme();
        let is_dark = theme.is_dark();
        let can_back = self.history.can_back();
        let can_forward = self.history.can_forward();
        let entity = cx.entity().clone();

        // Reserve space on the left for macOS traffic lights (`first_center_x = 27`, 3 lights).
        let left_inset = if cfg!(target_os = "macos") { 80.0 } else { space::S3 };

        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .w_full()
            .h(px(titlebar::HEIGHT))
            .pl(px(left_inset))
            .pr(px(titlebar::TRAILING_INSET))
            .gap(px(titlebar::GROUP_GAP))
            .bg(p.toolbar)
            .border_b_1()
            .border_color(p.separator)
            .flex_shrink_0()
            // Leading cluster: Sidebar toggle, Back/Forward, Book & Chapter pill.
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(titlebar::GROUP_GAP))
                    .flex_shrink_0()
                    .child(
                        Button::new("tb-sidebar", "Sidebar", theme)
                            .palette(p, is_dark)
                            .kind(ButtonKind::Ghost)
                            .size(ButtonSize::Regular)
                            .selected(self.sidebar_open)
                            .on_click({
                                let entity = entity.clone();
                                move |_, window, cx| {
                                    entity.update(cx, |this, cx| {
                                        this.on_toggle_sidebar(&actions::ToggleSidebar, window, cx);
                                    });
                                }
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(2.0))
                            .child(
                                Button::new("tb-back", "‹", theme)
                                    .palette(p, is_dark)
                                    .kind(ButtonKind::Ghost)
                                    .disabled(!can_back)
                                    .on_click({
                                        let entity = entity.clone();
                                        move |_, window, cx| {
                                            entity.update(cx, |this, cx| {
                                                this.on_nav_back(&actions::NavBack, window, cx);
                                            });
                                        }
                                    }),
                            )
                            .child(
                                Button::new("tb-forward", "›", theme)
                                    .palette(p, is_dark)
                                    .kind(ButtonKind::Ghost)
                                    .disabled(!can_forward)
                                    .on_click({
                                        let entity = entity.clone();
                                        move |_, window, cx| {
                                            entity.update(cx, |this, cx| {
                                                this.on_nav_forward(&actions::NavForward, window, cx);
                                            });
                                        }
                                    }),
                            ),
                    )
                    .child(
                        Capsule::new("tb-chapter", p, is_dark)
                            .active(matches!(self.active_popover, ActivePopover::BookPicker { .. }))
                            .child(self.active_chapter_label())
                            .on_click({
                                let entity = entity.clone();
                                move |_, window, cx| {
                                    entity.update(cx, |this, cx| {
                                        if matches!(this.active_popover, ActivePopover::BookPicker { .. }) {
                                            this.active_popover = ActivePopover::None;
                                        } else {
                                            this.book_picker_input.update(cx, |i, cx| {
                                                i.set_value("", cx);
                                                i.focus(window, cx);
                                            });
                                            this.active_popover = ActivePopover::BookPicker {
                                                selected_book: this.active_chapter.book(),
                                            };
                                        }
                                        cx.notify();
                                    });
                                }
                            }),
                    ),
            )
            // Flexible drag/spacer middle.
            .child(div().flex_1().min_w(px(space::S2)))
            // Trailing cluster: Translation pill, Parallel toggle, Search field, Format, Theme.
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(titlebar::GROUP_GAP))
                    .min_w_0()
                    .child(
                        Capsule::new("tb-translation", p, is_dark)
                            .active(self.active_popover == ActivePopover::TranslationPicker)
                            .child(self.active_translation_abbrev())
                            .on_click({
                                let entity = entity.clone();
                                move |_, _, cx| {
                                    entity.update(cx, |this, cx| {
                                        this.active_popover = if this.active_popover == ActivePopover::TranslationPicker {
                                            ActivePopover::None
                                        } else {
                                            ActivePopover::TranslationPicker
                                        };
                                        cx.notify();
                                    });
                                }
                            }),
                    )
                    .child(
                        Button::new("tb-parallel", "Parallel", theme)
                            .palette(p, is_dark)
                            .kind(ButtonKind::Ghost)
                            .selected(self.parallel_on())
                            .on_click({
                                let entity = entity.clone();
                                move |_, window, cx| {
                                    entity.update(cx, |this, cx| {
                                        this.on_toggle_parallel(&actions::ToggleParallel, window, cx);
                                    });
                                }
                            }),
                    )
                    .child(Divider::vertical(p, titlebar::DIVIDER_HEIGHT))
                    .child(
                        div()
                            .w(px(titlebar::SEARCH_FIELD_WIDTH))
                            .min_w(px(titlebar::SEARCH_FIELD_WIDTH_COMPACT))
                            .flex_shrink(1.0)
                            .child(self.search_input.clone()),
                    )
                    .child(
                        Button::new("tb-format", "Aa", theme)
                            .palette(p, is_dark)
                            .kind(ButtonKind::Secondary)
                            .selected(self.active_popover == ActivePopover::TextFormat)
                            .on_click({
                                let entity = entity.clone();
                                move |_, window, cx| {
                                    entity.update(cx, |this, cx| {
                                        this.on_toggle_text_format(&actions::ToggleTextFormat, window, cx);
                                    });
                                }
                            }),
                    )
                    .child(
                        Button::new("tb-theme", theme.label(), theme)
                            .palette(p, is_dark)
                            .kind(ButtonKind::Secondary)
                            .on_click({
                                let entity = entity.clone();
                                move |_, window, cx| {
                                    entity.update(cx, |this, cx| {
                                        this.on_cycle_theme(&actions::CycleTheme, window, cx);
                                    });
                                }
                            }),
                    ),
            )
    }

    fn render_content(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette();
        let entity_sb = cx.entity().clone();

        div()
            .relative()
            .flex_1()
            .flex()
            .flex_row()
            .w_full()
            .min_h_0()
            .bg(p.paper)
            .when(self.sidebar_open, |this| {
                this.when_some(self.backend.as_ref(), |this, b| {
                    let sermon_count =
                        crate::sermon::list_recent_sermons(b.library.data_dir(), 200).len();
                    this.child(self.sidebar.render(
                        window,
                        cx,
                        self.active_chapter,
                        self.active_page,
                        &b.settings,
                        &b.library,
                        &b.study,
                        sermon_count,
                        p,
                        move |ev, cx| {
                            entity_sb.update(cx, |shell, cx| shell.handle_sidebar_event(ev, cx));
                        },
                    ))
                })
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .when(self.active_page != Page::Reader, |this| {
                        this.when_some(self.backend.as_ref(), |this, b| {
                            let query = self.search_input.read(cx).value().to_string();
                            let entity_pg = cx.entity().clone();
                            this.child(self.pages.render(
                                self.active_page,
                                &query,
                                cx,
                                &b.library,
                                &b.study,
                                &b.settings,
                                p,
                                move |ev, cx| {
                                    entity_pg.update(cx, |shell, cx| shell.handle_page_event(ev, cx));
                                },
                            ))
                        })
                    })
                    .when(self.active_page == Page::Reader, |this| {
                        this.child(self.reader.render_viewport(p, Self::render_reader_block, cx))
                            .when_some(self.backend.as_ref(), |this, b| {
                                let entity_scrub = cx.entity().clone();
                                let entity_hover = cx.entity().clone();
                                let intra = self.reader.intra_chapter_fraction(self.active_chapter);
                                this.child(self.scrollbar.render(
                                    self.active_chapter,
                                    intra,
                                    &b.settings.translation,
                                    &b.library,
                                    p,
                                    move |ch, cx| {
                                        entity_scrub.update(cx, |shell, cx| {
                                            shell.jump_to(ch, 1, false, cx);
                                        });
                                    },
                                    move |hover_frac, dragging, cx| {
                                        entity_hover.update(cx, |shell, cx| {
                                            shell.scrollbar.hover_frac = hover_frac;
                                            shell.scrollbar.dragging = dragging;
                                            cx.notify();
                                        });
                                    },
                                ))
                            })
                            // Floating Verse Selection Action Bar whenever verse(s) or words are selected.
                            .when_some(
                                self.reader.selection.verse_range().zip(self.backend.as_ref()),
                                |this, ((lo, hi), b)| {
                                    let label = if lo == hi {
                                        format!("{lo}")
                                    } else if lo.chapter_idx() == hi.chapter_idx() {
                                        format!(
                                            "{} {}:{}–{}",
                                            lo.book.info().name,
                                            lo.chapter,
                                            lo.verse,
                                            hi.verse
                                        )
                                    } else {
                                        format!("{lo}–{hi}")
                                    };
                                    let bookmarked = b.study.is_bookmarked(lo);
                                    let has_note = b.study.note(lo).is_some();
                                    let entity = cx.entity().clone();
                                    this.child(render_verse_action_bar(
                                        lo,
                                        label,
                                        bookmarked,
                                        has_note,
                                        b.settings.theme,
                                        p,
                                        move |ev, cx| {
                                            entity.update(cx, |shell, cx| {
                                                shell.handle_popover_event(ev, cx)
                                            });
                                        },
                                    ))
                                },
                            )
                    })
                    // Active toolbar or verse popover.
                    .when(self.active_popover != ActivePopover::None, |this| {
                        let entity = cx.entity().clone();
                        let theme = self.theme();
                        match &self.active_popover {
                            ActivePopover::TextFormat => {
                                let typo = self.settings().map(|s| s.typo.clone()).unwrap_or_default();
                                this.child(render_text_format_popover(theme, &typo, p, move |change, cx| {
                                    entity.update(cx, |shell, cx| shell.apply_format_change(change, cx));
                                }))
                            }
                            ActivePopover::BookPicker { selected_book } => this.child(render_book_picker(
                                *selected_book,
                                self.active_chapter,
                                &self.book_picker_input,
                                cx,
                                theme,
                                p,
                                move |ev, cx| entity.update(cx, |shell, cx| shell.handle_popover_event(ev, cx)),
                            )),
                            ActivePopover::TranslationPicker => {
                                this.when_some(self.backend.as_ref(), |this, b| {
                                    this.child(render_translation_picker(
                                        &b.library,
                                        &b.settings,
                                        p,
                                        move |ev, cx| {
                                            entity.update(cx, |shell, cx| shell.handle_popover_event(ev, cx))
                                        },
                                    ))
                                })
                            }
                            ActivePopover::Compare(verse) => {
                                let verse = *verse;
                                this.when_some(self.backend.as_ref(), |this, b| {
                                    this.child(render_compare_popover(
                                        verse,
                                        &b.library,
                                        &b.settings,
                                        p,
                                        move |ev, cx| {
                                            entity.update(cx, |shell, cx| shell.handle_popover_event(ev, cx))
                                        },
                                    ))
                                })
                            }
                            ActivePopover::Note { verse, error, .. } => this.child(render_note_popover(
                                *verse,
                                &self.note_popover_input,
                                error.as_deref(),
                                theme,
                                p,
                                move |ev, cx| entity.update(cx, |shell, cx| shell.handle_popover_event(ev, cx)),
                            )),
                            ActivePopover::None => this,
                        }
                    })
                    // Modal ⌘K Command & Passage Jump Palette.
                    .when(self.palette.open, |this| {
                        let entity = cx.entity().clone();
                        this.when_some(self.backend.as_ref(), |this, b| {
                            this.child(self.palette.render(
                                cx,
                                &b.library,
                                &self.history,
                                &b.settings,
                                p,
                                move |act, cx| entity.update(cx, |shell, cx| shell.handle_palette_action(act, cx)),
                            ))
                        })
                    }),
            )
    }
}

impl Focusable for BibleAppShell {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for BibleAppShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette();
        div()
            .id("bible-app-shell")
            .key_context(SHELL_KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_toggle_sidebar))
            .on_action(cx.listener(Self::on_open_palette))
            .on_action(cx.listener(Self::on_cycle_theme))
            .on_action(cx.listener(Self::on_set_theme_light))
            .on_action(cx.listener(Self::on_set_theme_sepia))
            .on_action(cx.listener(Self::on_set_theme_dark))
            .on_action(cx.listener(Self::on_toggle_parallel))
            .on_action(cx.listener(Self::on_toggle_mode))
            .on_action(cx.listener(Self::on_toggle_red_letters))
            .on_action(cx.listener(Self::on_font_increase))
            .on_action(cx.listener(Self::on_font_decrease))
            .on_action(cx.listener(Self::on_font_reset))
            .on_action(cx.listener(Self::on_toggle_text_format))
            .on_action(cx.listener(Self::on_scroll_down))
            .on_action(cx.listener(Self::on_scroll_up))
            .on_action(cx.listener(Self::on_page_down))
            .on_action(cx.listener(Self::on_page_up))
            .on_action(cx.listener(Self::on_prev_chapter))
            .on_action(cx.listener(Self::on_next_chapter))
            .on_action(cx.listener(Self::on_nav_back))
            .on_action(cx.listener(Self::on_nav_forward))
            .on_action(cx.listener(Self::on_focus_search))
            .on_action(cx.listener(Self::on_check_updates))
            .on_action(cx.listener(|this, _: &actions::HighlightYellow, _, cx| {
                this.apply_highlight(Some(HighlightColor::Yellow), cx)
            }))
            .on_action(cx.listener(|this, _: &actions::HighlightGreen, _, cx| {
                this.apply_highlight(Some(HighlightColor::Green), cx)
            }))
            .on_action(cx.listener(|this, _: &actions::HighlightBlue, _, cx| {
                this.apply_highlight(Some(HighlightColor::Blue), cx)
            }))
            .on_action(cx.listener(|this, _: &actions::HighlightPink, _, cx| {
                this.apply_highlight(Some(HighlightColor::Pink), cx)
            }))
            .on_action(cx.listener(|this, _: &actions::HighlightPurple, _, cx| {
                this.apply_highlight(Some(HighlightColor::Purple), cx)
            }))
            .on_action(cx.listener(|this, _: &actions::HighlightOrange, _, cx| {
                this.apply_highlight(Some(HighlightColor::Orange), cx)
            }))
            .on_action(cx.listener(|this, _: &actions::ClearHighlight, _, cx| {
                this.apply_highlight(None, cx)
            }))
            .on_action(cx.listener(Self::on_toggle_bookmark))
            .on_action(cx.listener(Self::on_clear_selection))
            .on_action(cx.listener(|this, _: &actions::CopySelected, _, cx| this.on_copy_selected(true, cx)))
            .on_action(cx.listener(|this, _: &actions::CopySelectedText, _, cx| this.on_copy_selected(false, cx)))
            .on_action(cx.listener(|this, _: &actions::OpenReader, _, cx| this.on_open_page(Page::Reader, cx)))
            .on_action(cx.listener(|this, _: &actions::OpenTranslations, _, cx| {
                this.on_open_page(Page::Translations, cx)
            }))
            .on_action(cx.listener(|this, _: &actions::OpenBookmarks, _, cx| {
                this.on_open_page(Page::Bookmarks, cx)
            }))
            .on_action(cx.listener(|this, _: &actions::OpenHighlights, _, cx| {
                this.on_open_page(Page::Highlights, cx)
            }))
            .on_action(cx.listener(|this, _: &actions::OpenNotes, _, cx| this.on_open_page(Page::Notes, cx)))
            .on_action(cx.listener(|this, _: &actions::OpenHistory, _, cx| this.on_open_page(Page::History, cx)))
            .on_action(cx.listener(|this, _: &actions::OpenSermons, _, cx| this.on_open_page(Page::Sermons, cx)))
            .flex()
            .flex_col()
            .size_full()
            .bg(p.paper)
            .text_color(p.ink)
            .child(self.render_titlebar(cx))
            .child(self.render_content(window, cx))
    }
}

/// Launches the Hephzibah Bible GPUI desktop application (CLI passthrough + background startup
/// init + unified transparent titlebar + native menus + deep-link and updater wakeups).
pub fn run_gpui() -> anyhow::Result<()> {
    let t0 = Instant::now();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir: PathBuf = crate::data_dir();

    if let Some(link) = crate::cli::link_argument(&args) {
        if !crate::deep_link::open(&link) {
            anyhow::bail!("not a passage: {link:?}");
        }
    } else if let Some(result) = crate::cli::run(&args, &dir) {
        return result;
    }

    let online_gen = crate::app::online_counter();
    let (wake_tx, wake_rx) = mpsc::channel::<WakeEvent>();

    let online_notify = {
        let tx = wake_tx.clone();
        let online_gen = online_gen.clone();
        Arc::new(move || {
            crate::app::bump(&online_gen);
            let _ = tx.send(WakeEvent::OnlineUpdated);
        }) as Arc<dyn Fn() + Send + Sync>
    };

    // Start SQLite study store + initial translation decode immediately on a background thread
    // while GPUI brings up the window and Metal/GPU context.
    let init_handle = std::thread::Builder::new()
        .name("gpui-init".into())
        .spawn(move || crate::app::initialize(dir, online_notify))
        .expect("spawn gpui-init thread");

    crate::deep_link::install();
    {
        let tx = wake_tx.clone();
        crate::deep_link::set_wakeup(Arc::new(move || {
            let _ = tx.send(WakeEvent::DeepLink);
        }));
    }

    application().run(move |cx: &mut App| {
        if let Err(e) = theme::register_fonts(cx) {
            eprintln!("warning: failed to register bundled fonts: {e:#}");
        }
        text_input::register_keybindings(cx);
        actions::register_keybindings(cx);
        cx.on_action(|_: &actions::Quit, cx| cx.quit());
        actions::set_app_menus(cx, MenuState::default());

        let bounds = Bounds::centered(None, size(px(1280.0), px(800.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(titlebar_options()),
            focus: true,
            show: true,
            app_id: Some("hephzibah-bible".into()),
            window_min_size: Some(size(px(620.0), px(420.0))),
            ..Default::default()
        };

        let online_gen = online_gen.clone();
        let wake_tx_updater = wake_tx.clone();
        let mut init_handle = Some(init_handle);
        let mut wake_rx = Some(wake_rx);

        cx.open_window(options, move |window, cx| {
            crate::trace(t0, "GPUI window ready");
            let shell = cx.new(|cx| BibleAppShell::new(None, online_gen.clone(), cx));
            let focus = shell.read(cx).focus_handle(cx);
            focus.focus(window, cx);

            // Await background startup init off the UI thread and hand it off to `BibleAppShell`.
            if let Some(handle) = init_handle.take() {
                let shell_weak = shell.downgrade();
                cx.spawn(async move |cx| {
                    let init_res = cx
                        .background_spawn(async move {
                            handle.join().map_err(|_| anyhow::anyhow!("init thread panicked"))?
                        })
                        .await;
                    if let Ok(init) = init_res {
                        crate::trace(t0, "GPUI background init applied");
                        let _ = shell_weak.update(cx, |shell, cx| shell.apply_init(init, cx));
                    }
                    if !crate::offscreen() && !crate::probing() {
                        crate::updater::start(Arc::new(move || {
                            let _ = wake_tx_updater.send(WakeEvent::Updater);
                        }));
                    }
                })
                .detach();
            }

            // Event-driven wakeup bridge for deep links, online chapter loads, and updater updates.
            if let Some(mut rx) = wake_rx.take() {
                let shell_weak = shell.downgrade();
                cx.spawn(async move |cx| {
                    loop {
                        let (ev, next_rx) = cx.background_spawn(async move { (rx.recv().ok(), rx) }).await;
                        rx = next_rx;
                        let Some(ev) = ev else { break };
                        if shell_weak.update(cx, |shell, cx| shell.handle_wake(ev, cx)).is_err() {
                            break;
                        }
                    }
                })
                .detach();
            }

            shell
        })
        .detach_and_log_err(cx);

        cx.activate(true);
    });

    Ok(())
}

#[cfg(test)]
mod tests {
    use gpui::{EntityInputHandler, TestAppContext, VisualTestContext};

    use super::*;

    fn test_init() -> Init {
        let dir = std::env::temp_dir().join(format!(
            "hephzibah-gpui-shell-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&dir);
        crate::app::initialize(dir, Arc::new(|| {})).expect("initialize test study db & library")
    }

    #[gpui::test]
    async fn shell_actions_navigation_and_reference_jump(cx: &mut TestAppContext) {
        let init = test_init();
        let online_gen = crate::app::online_counter();

        let window = cx
            .update(|cx| {
                theme::register_fonts(cx).unwrap();
                text_input::register_keybindings(cx);
                actions::register_keybindings(cx);
                actions::set_app_menus(cx, MenuState::default());
                cx.open_window(Default::default(), |window, cx| {
                    let shell = cx.new(|cx| BibleAppShell::new(Some(init), online_gen, cx));
                    let focus = shell.read(cx).focus_handle(cx);
                    focus.focus(window, cx);
                    shell
                })
            })
            .await
            .unwrap();

        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        let shell = window.root(&mut vcx).unwrap();
        let start_ch = shell.read_with(&vcx, |s, _| s.active_chapter());

        // Theme cycle & sidebar toggle via action handlers.
        shell.update_in(&mut vcx, |this, window, cx| {
            this.on_cycle_theme(&actions::CycleTheme, window, cx);
            this.on_toggle_sidebar(&actions::ToggleSidebar, window, cx);
            this.on_toggle_parallel(&actions::ToggleParallel, window, cx);
        });
        assert_eq!(shell.read_with(&vcx, |s, _| s.theme()), Theme::Sepia);
        assert!(shell.read_with(&vcx, |s, _| s.sidebar_open()));
        assert!(shell.read_with(&vcx, |s, _| s.parallel_on()));

        // Next chapter + back/forward history.
        shell.update_in(&mut vcx, |this, window, cx| {
            this.on_next_chapter(&actions::NextChapter, window, cx);
        });
        assert_eq!(shell.read_with(&vcx, |s, _| s.active_chapter().0), start_ch.0 + 1);

        shell.update_in(&mut vcx, |this, window, cx| {
            this.on_nav_back(&actions::NavBack, window, cx);
        });
        assert_eq!(shell.read_with(&vcx, |s, _| s.active_chapter()), start_ch);

        // Toolbar reference jump via TextInput Submit event.
        let search = shell.read_with(&vcx, |s, _| s.search_input.clone());
        search.update_in(&mut vcx, |input, window, cx| {
            input.replace_text_in_range(None, "Psalm 23:1", window, cx);
            cx.emit(TextInputEvent::Submit("Psalm 23:1".into()));
        });
        let (book_name, ch) = shell.read_with(&vcx, |s, _| {
            let idx = s.active_chapter();
            (idx.book().info().name, idx.chapter())
        });
        assert_eq!(book_name, "Psalms");
        assert_eq!(ch, 23);

        // Removing the last parallel column exits parallel mode cleanly.
        shell.update(&mut vcx, |this, cx| {
            this.remove_parallel_column("web", cx);
        });
        assert!(!shell.read_with(&vcx, |s, _| s.parallel_on()));

        // Text Format popover updates typography live and persists to Settings.
        shell.update_in(&mut vcx, |this, window, cx| {
            this.on_toggle_text_format(&actions::ToggleTextFormat, window, cx);
            this.apply_format_change(FormatChange::FontSize(24.0), cx);
            this.apply_format_change(FormatChange::SetTheme(Theme::Dark), cx);
        });
        vcx.run_until_parked();
        assert!(shell.read_with(&vcx, |s, _| s.active_popover == ActivePopover::TextFormat));
        assert_eq!(shell.read_with(&vcx, |s, _| s.theme()), Theme::Dark);
        assert_eq!(shell.read_with(&vcx, |s, _| s.settings().unwrap().typo.size), 24.0);

        // Sidebar book pinning & canon section grouping persist cleanly.
        shell.update(&mut vcx, |this, cx| {
            this.handle_sidebar_event(SidebarEvent::TogglePin(BookId::PSALMS), cx);
            this.handle_sidebar_event(SidebarEvent::SetGrouping(crate::sidebar::BookGrouping::Section), cx);
        });
        assert!(shell.read_with(&vcx, |s, _| s.settings().unwrap().is_pinned(BookId::PSALMS)));
        assert_eq!(
            shell.read_with(&vcx, |s, _| s.settings().unwrap().book_grouping),
            crate::sidebar::BookGrouping::Section
        );
    }

    #[gpui::test]
    async fn palette_pickers_and_note_popover_flow(cx: &mut TestAppContext) {
        let init = test_init();
        let online_gen = crate::app::online_counter();

        let window = cx
            .update(|cx| {
                theme::register_fonts(cx).unwrap();
                text_input::register_keybindings(cx);
                actions::register_keybindings(cx);
                actions::set_app_menus(cx, MenuState::default());
                cx.open_window(Default::default(), |window, cx| {
                    let shell = cx.new(|cx| BibleAppShell::new(Some(init), online_gen, cx));
                    let focus = shell.read(cx).focus_handle(cx);
                    focus.focus(window, cx);
                    shell
                })
            })
            .await
            .unwrap();

        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        let shell = window.root(&mut vcx).unwrap();

        // Open ⌘K palette, move selection down/up, then submit a scripture reference.
        shell.update_in(&mut vcx, |this, window, cx| {
            this.on_open_palette(&actions::OpenPalette, window, cx);
            this.handle_palette_action(PaletteAction::MoveDown, cx);
        });
        assert!(shell.read_with(&vcx, |s, _| s.palette.open));
        assert_eq!(shell.read_with(&vcx, |s, _| s.palette.selected), 1);

        let pal_input = shell.read_with(&vcx, |s, _| s.palette.query_input.clone());
        pal_input.update_in(&mut vcx, |input, window, cx| {
            input.replace_text_in_range(None, "Rom 8:28", window, cx);
            cx.emit(TextInputEvent::Submit("Rom 8:28".into()));
        });
        assert!(!shell.read_with(&vcx, |s, _| s.palette.open));
        assert_eq!(shell.read_with(&vcx, |s, _| s.active_chapter().book().info().name), "Romans");
        assert_eq!(shell.read_with(&vcx, |s, _| s.active_chapter().chapter()), 8);
        assert_eq!(shell.read_with(&vcx, |s, _| s.active_verse), 28);

        // BookPicker chapter jump and TranslationPicker switch.
        let gen_1 = ChapterIdx::new(BookId::GENESIS, 1).unwrap();
        shell.update(&mut vcx, |this, cx| {
            this.handle_popover_event(PopoverEvent::SelectBook(BookId::GENESIS), cx);
            this.handle_popover_event(PopoverEvent::JumpChapter(gen_1, 1), cx);
            this.handle_popover_event(PopoverEvent::SetTranslation("web".into()), cx);
        });
        assert_eq!(shell.read_with(&vcx, |s, _| s.active_chapter()), gen_1);
        assert_eq!(shell.read_with(&vcx, |s, _| s.settings().unwrap().translation.clone()), "web");

        // Note popover save and delete persistence.
        let vref = bible_core::VerseRef::new(BookId::GENESIS, 1, 1);
        shell.update(&mut vcx, |this, cx| {
            this.handle_popover_event(PopoverEvent::OpenNote(vref), cx);
            this.handle_popover_event(PopoverEvent::SaveNote(vref, "Creation opening note".into()), cx);
        });
        assert_eq!(
            shell.read_with(&vcx, |s, _| s.backend.as_ref().unwrap().study.note(vref).map(|n| n.body.clone())),
            Some("Creation opening note".to_string())
        );
        shell.update(&mut vcx, |this, cx| {
            this.handle_popover_event(PopoverEvent::DeleteNote(vref), cx);
        });
        assert!(shell.read_with(&vcx, |s, _| s.backend.as_ref().unwrap().study.note(vref).is_none()));
    }

    #[gpui::test]
    async fn study_pages_switching_filtering_and_crud(cx: &mut TestAppContext) {
        let init = test_init();
        let online_gen = crate::app::online_counter();

        let window = cx
            .update(|cx| {
                theme::register_fonts(cx).unwrap();
                text_input::register_keybindings(cx);
                actions::register_keybindings(cx);
                actions::set_app_menus(cx, MenuState::default());
                cx.open_window(Default::default(), |window, cx| {
                    let shell = cx.new(|cx| BibleAppShell::new(Some(init), online_gen, cx));
                    let focus = shell.read(cx).focus_handle(cx);
                    focus.focus(window, cx);
                    shell
                })
            })
            .await
            .unwrap();

        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        let shell = window.root(&mut vcx).unwrap();

        // Render empty states for every study page cleanly without panicking.
        for page in [
            Page::Translations,
            Page::Bookmarks,
            Page::Highlights,
            Page::Notes,
            Page::History,
            Page::Sermons,
        ] {
            shell.update(&mut vcx, |this, cx| this.on_open_page(page, cx));
            vcx.run_until_parked();
            assert_eq!(shell.read_with(&vcx, |s, _| s.active_page), page);
        }

        // Seed bookmark, highlight, note, and reading session; exercise page CRUD + filters.
        let vref = bible_core::VerseRef::new(BookId::PSALMS, 23, 1);
        shell.update(&mut vcx, |this, cx| {
            let b = this.backend.as_mut().unwrap();
            b.study.set_bookmark(vref, Some("Shepherd")).unwrap();
            b.study.set_highlight(vref, Some(HighlightColor::Green)).unwrap();
            b.study.set_note(vref, "Initial Psalm 23 note").unwrap();
            b.study
                .record_reading(&bible_core::study::ReadingSession {
                    started: bible_core::study::now(),
                    book: BookId::PSALMS,
                    chapter: 23,
                    translation: "kjv".into(),
                    seconds: 120,
                    furthest: 6,
                    verses: 6,
                })
                .unwrap();
            this.on_open_page(Page::Notes, cx);
        });
        vcx.run_until_parked();
        assert_eq!(shell.read_with(&vcx, |s, _| s.pages.selected_note), Some(vref));

        // Save edited note via PageEvent::SaveNote and verify persistence.
        shell.update(&mut vcx, |this, cx| {
            this.handle_page_event(PageEvent::SaveNote(vref, "Updated Psalm 23 reflection".into()), cx);
        });
        assert_eq!(
            shell.read_with(&vcx, |s, _| s.backend.as_ref().unwrap().study.note(vref).map(|n| n.body.clone())),
            Some("Updated Psalm 23 reflection".to_string())
        );

        // Live toolbar filter triggers re-render on active Study page.
        let search = shell.read_with(&vcx, |s, _| s.search_input.clone());
        search.update_in(&mut vcx, |input, window, cx| {
            input.replace_text_in_range(None, "reflection", window, cx);
        });
        vcx.run_until_parked();

        // Remove bookmark, highlight, note, and clear history via PageEvent.
        shell.update(&mut vcx, |this, cx| {
            this.handle_page_event(PageEvent::RemoveBookmark(vref), cx);
            this.handle_page_event(PageEvent::RemoveHighlight(vref, 0), cx);
            this.handle_page_event(PageEvent::DeleteNote(vref), cx);
            this.handle_page_event(PageEvent::ClearHistory(0), cx);
            this.handle_page_event(PageEvent::BackToReader, cx);
        });
        vcx.run_until_parked();

        assert_eq!(shell.read_with(&vcx, |s, _| s.active_page), Page::Reader);
        assert_eq!(shell.read_with(&vcx, |s, _| s.backend.as_ref().unwrap().study.counts()), (0, 0, 0));
        assert!(shell.read_with(&vcx, |s, _| s.backend.as_ref().unwrap().study.reading_since(0).is_empty()));
    }

    #[test]
    fn titlebar_options_match_design_tokens() {
        let opts = titlebar_options();
        assert!(opts.appears_transparent);
        let pos = opts.traffic_light_position.expect("traffic light position");
        assert_eq!(pos.x, px(20.0));
        assert_eq!(pos.y, px(19.0));
    }
}
