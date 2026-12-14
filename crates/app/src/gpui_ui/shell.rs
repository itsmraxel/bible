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
    IntoElement, PathPromptOptions, Render, TitlebarOptions, Window, WindowBounds, WindowOptions, div, point,
    prelude::*, px, size,
};

use crate::app::{History, Init, Settings};
use crate::pages::Page;
use crate::reader::layout::Mode;
use crate::theme::Theme;

use super::actions::{self, MenuState, SHELL_KEY_CONTEXT};
use super::overlays::{
    OnboardingState, OverlayEvent, ShareSheetState, ToastQueue, render_onboarding, render_share_sheet,
    render_shortcuts_overlay, render_toast_stack, render_update_sheet, render_verse_card_png,
};
use super::pages::{PageEvent, SermonLiveStatus, StudyPagesState};
use super::palette::{PaletteAction, PaletteState};
use super::popovers::{
    ActivePopover, PopoverEvent, persist_note_edit, render_book_picker, render_compare_popover,
    render_note_popover, render_translation_picker, render_verse_action_bar,
};
use super::presenter::{
    OperatorTab, PresenterCallback, PresenterEvent, PresenterModel, ProjectorWindow, render_operator_desk,
    render_stage_surface,
};
use super::primitives::{Button, ButtonKind, ButtonSize, Capsule, Divider};
use super::reader::format_popover::{FormatChange, apply_format_change, render_text_format_popover};
use super::reader::{ReaderActions, ReaderState};
use super::settings::{SettingsEvent, SettingsState};
use super::sidebar::{SidebarEvent, SidebarState};
use super::text_input::{self, TextInput, TextInputEvent};
use super::theme::{self, Palette, space, titlebar};

/// Events forwarded from non-UI threads (online library updates, deep links, updater) into GPUI.
#[derive(Debug, Clone, Copy)]
enum WakeEvent {
    OnlineUpdated,
    DeepLink,
    Updater,
    Stt,
}

/// Creates a GPUI [`Application`] wired to the current desktop OS backend via `gpui_platform`.
pub fn application() -> Application {
    gpui_platform::application()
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
    focus_mode: bool,
    active_popover: ActivePopover,
    palette: PaletteState,
    pages: StudyPagesState,
    settings_ui: SettingsState,
    onboarding: OnboardingState,
    share_sheet: ShareSheetState,
    shortcuts_open: bool,
    toasts: ToastQueue,
    toast_timer_active: bool,
    presenter_model: Entity<PresenterModel>,
    presenter_jump_input: Entity<TextInput>,
    presenter_search_input: Entity<TextInput>,
    stt: crate::stt::SttController,
    wake_tx: Option<mpsc::Sender<WakeEvent>>,
    presenter_poll_active: bool,
    book_picker_input: Entity<TextInput>,
    note_popover_input: Entity<TextInput>,
    sidebar: SidebarState,
    reader: ReaderState,
    reading_tracker: crate::reading::Tracker,
    started_at: Instant,
    search_input: Entity<TextInput>,
    online_gen: Arc<AtomicU64>,
    status_message: Option<String>,
    init_elapsed_ms: Option<f64>,
    startup_probe: Option<crate::probe::StartupProbe>,
    scroll_probe: Option<crate::probe::ScrollProbe>,
    sidebar_probe: Option<crate::probe::SidebarProbe>,
    _subscriptions: Vec<gpui::Subscription>,
}

impl BibleAppShell {
    /// Creates the shell immediately (while background startup may still be running) or with
    /// pre-initialized backend state (for `TestAppContext` tests).
    pub fn new(init: Option<Init>, online_gen: Arc<AtomicU64>, cx: &mut Context<Self>) -> Self {
        let initial_theme = init.as_ref().map_or(Theme::Light, |i| i.settings.theme);
        let search_input = cx.new(|cx| TextInput::new("Search or jump…", initial_theme, cx));
        let book_picker_input = cx.new(|cx| TextInput::new("Filter books…", initial_theme, cx));
        let note_popover_input =
            cx.new(|cx| TextInput::new("Write a study note…", initial_theme, cx).multiline(true));
        let palette = PaletteState::new(initial_theme, cx);
        let pages = StudyPagesState::new(initial_theme, cx);
        let settings_ui = SettingsState::new(initial_theme, cx);
        let presenter_model = cx.new(|_| PresenterModel::new(initial_theme));
        let presenter_jump_input =
            cx.new(|cx| TextInput::new("Quick jump (e.g. John 3:16 or keyword)…", initial_theme, cx));
        let presenter_search_input =
            cx.new(|cx| TextInput::new("Search scripture or paraphrase…", initial_theme, cx));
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
            cx.subscribe(&presenter_jump_input, Self::on_presenter_jump_input),
            cx.subscribe(&presenter_search_input, |_, _, ev, cx| {
                if matches!(ev, TextInputEvent::Changed(_)) {
                    cx.notify();
                }
            }),
            cx.observe(&presenter_model, |_, _, cx| cx.notify()),
        ];
        subscriptions.extend(settings_ui.subscribe_inputs(cx));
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
            focus_mode: false,
            active_popover: ActivePopover::None,
            palette,
            pages,
            settings_ui,
            onboarding: OnboardingState::default(),
            share_sheet: ShareSheetState::default(),
            shortcuts_open: false,
            toasts: ToastQueue::default(),
            toast_timer_active: false,
            presenter_model,
            presenter_jump_input,
            presenter_search_input,
            stt: crate::stt::SttController::default(),
            wake_tx: None,
            presenter_poll_active: false,
            book_picker_input,
            note_popover_input,
            sidebar,
            reader: ReaderState::new(),
            reading_tracker: crate::reading::Tracker::default(),
            started_at: Instant::now(),
            search_input,
            online_gen,
            status_message: None,
            init_elapsed_ms: None,
            startup_probe: None,
            scroll_probe: None,
            sidebar_probe: None,
            _subscriptions: subscriptions,
        };
        let shell_weak = cx.entity().downgrade();
        shell.reader.list_state.set_scroll_handler(move |ev, _window, cx| {
            let top_item_ix = ev.visible_range.start;
            let _ = shell_weak.update(cx, |this, cx| {
                this.sync_scroll_position_at(top_item_ix, cx);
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
        self.settings_ui.set_theme(theme, cx);
        self.presenter_jump_input.update(cx, |i, cx| i.set_theme(theme, cx));
        self.presenter_search_input.update(cx, |i, cx| i.set_theme(theme, cx));
        self.book_picker_input.update(cx, |i, cx| i.set_theme(theme, cx));
        self.note_popover_input.update(cx, |i, cx| i.set_theme(theme, cx));
        if !init.settings.onboarded && !cfg!(test) && !crate::offscreen() && !crate::probing() {
            self.onboarding.open_first_launch();
        }
        if let Some(probe) = &mut self.startup_probe {
            probe.mark_init_applied();
        }
        let system_reduce_motion = cx.reduce_motion();
        self.presenter_model.update(cx, |m, _| {
            m.presenter = crate::presenter::Presenter::from_settings(&init.settings);
            m.app_theme = theme;
            m.red_letters = init.settings.typo.red_letters;
            m.reduce_motion = init.settings.reduce_motion || system_reduce_motion;
        });
        let custom_shortcuts = init.settings.shortcuts.clone();
        self.backend = Some(Backend { study: init.study, library: init.library, settings: init.settings });
        if !custom_shortcuts.is_empty() {
            actions::register_keybindings_with_overrides(cx, &custom_shortcuts);
        }
        self.sync_reader();
        self.search_input.update(cx, |input, cx| input.set_theme(theme, cx));
        self.drain_deep_links(cx);
        self.sync_menus(cx);
        cx.notify();
    }

    pub fn active_columns(&self) -> Vec<String> {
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

    fn schedule_reader_splice_flush(&self, cx: &mut Context<Self>) {
        if self.reader.has_pending_splices() {
            let weak = cx.entity().downgrade();
            cx.defer(move |cx| {
                let _ = weak.update(cx, |this, cx| {
                    if this.reader.flush_pending_splices() {
                        cx.notify();
                    }
                });
            });
        }
    }

    fn sync_scroll_position_at(&mut self, top_item_ix: usize, cx: &mut Context<Self>) {
        let now_secs = self.started_at.elapsed().as_secs_f64();
        let mut changed = false;
        if let Some(b) = &mut self.backend
            && let Some((ch, v)) = self.reader.visible_anchor_at(&b.library, top_item_ix)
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
        self.schedule_reader_splice_flush(cx);
        if changed {
            cx.notify();
        }
    }

    fn sync_scroll_position(&mut self, cx: &mut Context<Self>) {
        let top_item_ix = self.reader.list_state.logical_scroll_top().item_ix;
        self.sync_scroll_position_at(top_item_ix, cx);
    }

    pub fn settings(&self) -> Option<&Settings> {
        self.backend.as_ref().map(|b| &b.settings)
    }

    pub fn study(&self) -> Option<&StudyStore> {
        self.backend.as_ref().map(|b| &b.study)
    }

    pub fn library(&self) -> Option<&Library> {
        self.backend.as_ref().map(|b| &b.library)
    }

    pub fn reader(&self) -> &ReaderState {
        &self.reader
    }

    pub fn reader_mut(&mut self) -> &mut ReaderState {
        &mut self.reader
    }

    pub fn update_reader_pointer_drag(
        &mut self,
        vref: bible_core::VerseRef,
        char_offset: usize,
        col: usize,
        pos: gpui::Point<gpui::Pixels>,
    ) {
        let cols = self.active_columns();
        if let Some(b) = &self.backend {
            self.reader.update_pointer_drag(vref, char_offset, col, pos, &b.library, &cols);
        }
    }

    pub fn sidebar(&self) -> &SidebarState {
        &self.sidebar
    }

    pub fn sidebar_mut(&mut self) -> &mut SidebarState {
        &mut self.sidebar
    }

    pub fn active_popover(&self) -> &ActivePopover {
        &self.active_popover
    }

    pub fn toasts(&self) -> &ToastQueue {
        &self.toasts
    }

    pub fn search_input(&self) -> Entity<TextInput> {
        self.search_input.clone()
    }

    pub fn book_picker_input(&self) -> Entity<TextInput> {
        self.book_picker_input.clone()
    }

    pub fn open_book_picker(&mut self, cx: &mut Context<Self>) {
        self.active_popover = ActivePopover::BookPicker { selected_book: self.active_chapter.book() };
        cx.notify();
    }

    pub fn set_translation(&mut self, id: &str, cx: &mut Context<Self>) {
        self.handle_popover_event(PopoverEvent::SetTranslation(id.to_string()), cx);
    }

    pub fn jump_to_passage(&mut self, chapter: ChapterIdx, verse: u8, cx: &mut Context<Self>) {
        self.jump_to(chapter, verse, true, cx);
    }

    pub fn apply_highlight_color(&mut self, color: Option<HighlightColor>, cx: &mut Context<Self>) {
        self.apply_highlight(color, cx);
    }

    pub fn copy_selected_text(&mut self, with_ref: bool, cx: &mut Context<Self>) -> Option<String> {
        let cols = self.active_columns();
        let text =
            self.backend.as_ref().and_then(|b| self.reader.selected_copy_text(&b.library, &cols, with_ref));
        if let Some(ref t) = text {
            cx.write_to_clipboard(ClipboardItem::new_string(t.clone()));
            self.status_message = Some(if with_ref { "Copied passage".into() } else { "Copied text".into() });
            cx.notify();
        }
        text
    }

    pub fn trigger_toggle_bookmark(&mut self, cx: &mut Context<Self>) {
        let verse = self.reader.selection.verse_range().map(|(a, _)| a).unwrap_or_else(|| {
            bible_core::VerseRef::new(
                self.active_chapter.book(),
                self.active_chapter.chapter(),
                self.active_verse.max(1),
            )
        });
        if let Some(b) = &mut self.backend {
            let result = if let Some(added) = self.reader.toggle_bookmark(&mut b.study) {
                Ok(added)
            } else {
                b.study.toggle_bookmark(verse)
            };
            match result {
                Ok(added) => {
                    let msg = if added {
                        format!("Bookmarked {verse}")
                    } else {
                        format!("Removed bookmark {verse}")
                    };
                    self.push_toast(msg, cx);
                }
                Err(e) => {
                    self.push_toast(format!("Could not update bookmark: {e}"), cx);
                }
            }
        }
    }

    pub fn trigger_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.on_clear_selection(&actions::ClearSelection, window, cx);
    }

    pub fn trigger_next_chapter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.on_next_chapter(&actions::NextChapter, window, cx);
    }

    pub fn trigger_prev_chapter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.on_prev_chapter(&actions::PrevChapter, window, cx);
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

    pub fn focus_mode(&self) -> bool {
        self.focus_mode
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
                focus_mode: self.focus_mode,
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
        if self.backend.is_none() {
            return;
        }
        let links = crate::deep_link::take();
        for link in links {
            if let Some(trans_id) = link.translation.as_deref()
                && let Some(b) = &mut self.backend
                && b.library.contains(trans_id)
            {
                b.settings.translation = trans_id.to_string();
                self.sync_reader();
            }
            if let Some(ch) = ChapterIdx::new(link.reference.book, link.reference.chapter) {
                let v = link.reference.verse.unwrap_or(1);
                self.jump_to(ch, v, true, cx);
                if let Some(b) = &self.backend {
                    self.reader.jump_to(&b.library, ch, v, true);
                }
                if let Some((anchor, head)) = crate::deep_link::selection(&link) {
                    self.reader.selection = super::reader::ReaderSelection::Verses { anchor, head };
                } else {
                    self.reader.clear_selection();
                }
                self.status_message = Some(format!("Opened {}", link.reference.display()));
                cx.notify();
            }
        }
    }

    fn handle_wake(&mut self, event: WakeEvent, cx: &mut Context<Self>) {
        match event {
            WakeEvent::OnlineUpdated => {
                self.online_gen.fetch_add(1, Ordering::Relaxed);
                self.sync_reader();
                self.sync_presenter_snapshot(cx);
                cx.notify();
            }
            WakeEvent::DeepLink => {
                self.drain_deep_links(cx);
                cx.notify();
            }
            WakeEvent::Updater => {
                cx.notify();
            }
            WakeEvent::Stt => {
                self.poll_presenter_engines(cx);
            }
        }
    }

    fn on_search_event(&mut self, _input: Entity<TextInput>, event: &TextInputEvent, cx: &mut Context<Self>) {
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
        self.settings_ui.set_theme(theme, cx);
        self.presenter_jump_input.update(cx, |i, cx| i.set_theme(theme, cx));
        self.presenter_search_input.update(cx, |i, cx| i.set_theme(theme, cx));
        self.book_picker_input.update(cx, |i, cx| i.set_theme(theme, cx));
        self.note_popover_input.update(cx, |i, cx| i.set_theme(theme, cx));
        self.sync_presenter_snapshot(cx);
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
                let vref = bible_core::VerseRef::new(
                    self.active_chapter.book(),
                    self.active_chapter.chapter(),
                    self.active_verse,
                );
                self.toggle_presenter(vref, false, cx);
            }
            PaletteAction::OpenPage(page) => {
                self.settings_ui.close();
                self.on_open_page(page, cx);
            }
            PaletteAction::OpenSettings => {
                self.open_settings(crate::actions::SettingsTab::Reading, cx);
            }
            PaletteAction::ShowShortcuts => {
                self.shortcuts_open = true;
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
                    if b.settings.translation != id {
                        // Word-level character offsets belong to the previous translation; keep
                        // the selected verse(s) whole when switching translations.
                        if let Some((a, z)) = self.reader.selection.verse_range()
                            && self.reader.selection.text_span().is_some()
                        {
                            self.reader.selection =
                                super::reader::ReaderSelection::Verses { anchor: a, head: z };
                        }
                    }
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
                    if b.settings.parallel_on && b.settings.parallel.contains(&id) {
                        b.settings.parallel.retain(|p| p != &id);
                        if b.settings.parallel.is_empty() {
                            b.settings.parallel_on = false;
                        }
                    } else {
                        if !b.settings.parallel.contains(&id) {
                            b.settings.parallel.push(id);
                        }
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
                            self.active_popover = ActivePopover::Note { verse, saved_base, error: Some(err) };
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
            PopoverEvent::ShareVerse(v) => {
                self.open_share_sheet_for(v, cx);
            }
            PopoverEvent::PresentVerse(v) => {
                self.enter_presenter(v, false, cx);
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
                self.sidebar.expanded_book =
                    if self.sidebar.expanded_book == Some(book) { None } else { Some(book) };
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

    fn on_toggle_red_letters(
        &mut self,
        _: &actions::ToggleRedLetters,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
        if self.active_popover != ActivePopover::None || self.palette.open {
            return;
        }
        if self.active_chapter.0 > 0 {
            self.jump_to(ChapterIdx(self.active_chapter.0 - 1), 1, true, cx);
        }
    }

    fn on_next_chapter(&mut self, _: &actions::NextChapter, _w: &mut Window, cx: &mut Context<Self>) {
        if self.active_popover != ActivePopover::None || self.palette.open {
            return;
        }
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
                self.open_settings(crate::actions::SettingsTab::Translations, cx);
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
                self.pages.select_sermon(dir, cx);
                cx.notify();
            }
            PageEvent::ToggleSermonRecording => {
                self.toggle_sermon_recording(cx);
            }
            PageEvent::StartBatchTranscription(dir) => {
                if let Some(b) = &self.backend {
                    let wake = self.stt_wake_callback();
                    self.stt.start_staged_transcription(
                        b.library.data_dir().to_path_buf(),
                        dir,
                        b.settings.stt_model,
                        move || wake(),
                    );
                    self.ensure_presenter_poll_loop(cx);
                    self.sync_presenter_snapshot(cx);
                    self.status_message = Some("Started clean sermon transcription…".into());
                }
                cx.notify();
            }
            PageEvent::CancelBatchTranscription => {
                self.stt.cancel_batch();
                self.sync_presenter_snapshot(cx);
                cx.notify();
            }
            PageEvent::SaveSermonTitle(dir, title) => {
                match crate::sermon::save_title(&dir, &title) {
                    Ok(()) => {
                        self.stt.refresh_sermons();
                        self.status_message = Some("Saved sermon title".into());
                    }
                    Err(e) => {
                        self.status_message = Some(format!("Failed to save title: {e}"));
                    }
                }
                cx.notify();
            }
            PageEvent::ExportSermonMarkdown(dir) => {
                let events = crate::sermon::load_events(&dir);
                let title = crate::sermon::load_title(&dir);
                let out = dir.join("transcript-export.md");
                match std::fs::write(&out, crate::sermon::format_markdown(&title, &events)) {
                    Ok(()) => self.status_message = Some(format!("Exported {}", out.display())),
                    Err(e) => self.status_message = Some(format!("Export failed: {e}")),
                }
                cx.notify();
            }
            PageEvent::ExportSermonText(dir) => {
                let events = crate::sermon::load_events(&dir);
                let title = crate::sermon::load_title(&dir);
                let out = dir.join("transcript-export.txt");
                match std::fs::write(&out, crate::sermon::format_plain_text(&title, &events)) {
                    Ok(()) => self.status_message = Some(format!("Exported {}", out.display())),
                    Err(e) => self.status_message = Some(format!("Export failed: {e}")),
                }
                cx.notify();
            }
            PageEvent::PresentVerse(vref) => {
                self.enter_presenter(vref, false, cx);
            }
            PageEvent::RequestDeleteSermon(dir) => {
                self.pages.confirm_delete_sermon = Some(dir);
                cx.notify();
            }
            PageEvent::CancelDeleteSermon => {
                self.pages.confirm_delete_sermon = None;
                cx.notify();
            }
            PageEvent::DeleteSermon(dir) => {
                let locked = self.stt.active_recording_dir() == Some(dir.as_path())
                    || self.stt.active_batch_dir() == Some(dir.as_path());
                if locked {
                    self.push_toast("Cannot delete a sermon while recording or transcribing", cx);
                    self.pages.confirm_delete_sermon = None;
                    cx.notify();
                    return;
                }
                match crate::sermon::delete_sermon(&dir) {
                    Ok(()) => {
                        self.stt.refresh_sermons();
                        if self.pages.selected_sermon.as_ref() == Some(&dir) {
                            self.pages.selected_sermon = None;
                        }
                        self.pages.confirm_delete_sermon = None;
                    }
                    Err(e) => {
                        self.push_toast(format!("Delete failed: {e}"), cx);
                    }
                }
                cx.notify();
            }
        }
    }

    // -------------------------------------------------------------------------
    // M4: Live Presenter, Native Projector Window, Local STT & Sermon Recording
    // -------------------------------------------------------------------------

    fn stt_wake_callback(&self) -> Arc<dyn Fn() + Send + Sync> {
        let tx = self.wake_tx.clone();
        Arc::new(move || {
            if let Some(tx) = &tx {
                let _ = tx.send(WakeEvent::Stt);
            }
        })
    }

    fn sermon_live_status(&self) -> SermonLiveStatus {
        let (batch_summary, batch_fraction) = match self.stt.batch_progress() {
            Some(bp) => (Some(bp.summary()), bp.fraction()),
            None => (None, 0.0),
        };
        SermonLiveStatus {
            is_recording: self.stt.is_recording(),
            recording_elapsed_secs: self.stt.recording_elapsed_secs(),
            recording_parts: self.stt.recording_part_count(),
            batch_summary,
            batch_fraction,
            active_batch_dir: self.stt.active_batch_dir().map(PathBuf::from),
        }
    }

    pub fn is_presenter_active(&self, cx: &App) -> bool {
        self.presenter_model.read(cx).presenter.active
    }

    pub fn sync_presenter_snapshot(&mut self, cx: &mut Context<Self>) {
        let online_gen = self.online_gen.load(Ordering::Relaxed);
        if let Some(b) = &self.backend {
            let stt = &mut self.stt;
            self.presenter_model.update(cx, |m, cx| {
                m.sync_snapshot(&b.library, &b.settings, stt, online_gen);
                cx.notify();
            });
        }
    }

    fn ensure_presenter_poll_loop(&mut self, cx: &mut Context<Self>) {
        if self.presenter_poll_active {
            return;
        }
        let need_poll = self.stt.needs_background_poll() || self.presenter_model.read(cx).animating;
        if !need_poll {
            return;
        }
        self.presenter_poll_active = true;
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(45)).await;
                let keep_going = weak
                    .update(cx, |shell, cx| {
                        shell.poll_presenter_engines(cx);
                        let still =
                            shell.stt.needs_background_poll() || shell.presenter_model.read(cx).animating;
                        if !still {
                            shell.presenter_poll_active = false;
                        }
                        still
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn enter_presenter(
        &mut self,
        verse: bible_core::VerseRef,
        projector_window: bool,
        cx: &mut Context<Self>,
    ) {
        self.active_popover = ActivePopover::None;
        self.palette.close();
        let now = self.presenter_model.read(cx).elapsed_now();
        self.presenter_model.update(cx, |m, cx| {
            m.presenter.enter_gpui(verse, projector_window, now);
            cx.notify();
        });
        if projector_window {
            self.open_projector_window(cx);
        }
        self.sync_presenter_snapshot(cx);
        self.ensure_presenter_poll_loop(cx);
        self.sync_menus(cx);
        cx.notify();
    }

    pub fn toggle_presenter(
        &mut self,
        verse: bible_core::VerseRef,
        projector_window: bool,
        cx: &mut Context<Self>,
    ) {
        if self.is_presenter_active(cx) {
            self.handle_presenter_event(PresenterEvent::RequestExit, cx);
        } else {
            self.enter_presenter(verse, projector_window, cx);
        }
    }

    fn on_toggle_presenter(&mut self, _: &actions::TogglePresenter, _w: &mut Window, cx: &mut Context<Self>) {
        let vref = bible_core::VerseRef::new(
            self.active_chapter.book(),
            self.active_chapter.chapter(),
            self.active_verse,
        );
        self.toggle_presenter(vref, false, cx);
    }

    fn on_toggle_projector_window(
        &mut self,
        _: &actions::ToggleProjectorWindow,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.handle_presenter_event(PresenterEvent::ToggleProjectorWindow, cx);
    }

    fn on_toggle_focus(&mut self, _: &actions::ToggleFocus, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_mode = !self.focus_mode;
        if self.focus_mode {
            self.active_popover = ActivePopover::None;
        }
        if !cfg!(test) && window.is_fullscreen() != self.focus_mode {
            window.toggle_fullscreen();
        }
        self.sync_menus(cx);
        cx.notify();
    }

    fn open_projector_window(&mut self, cx: &mut Context<Self>) {
        let open_gen = {
            let m = self.presenter_model.read(cx);
            if m.projector_handle.is_some() || m.projector_opening {
                return;
            }
            m.projector_open_gen.wrapping_add(1)
        };
        self.presenter_model.update(cx, |m, _| {
            m.projector_open_gen = open_gen;
            m.projector_opening = true;
        });
        let model = self.presenter_model.clone();
        let shell_weak = cx.entity().downgrade();
        let options = ProjectorWindow::window_options(cx);
        let on_event: PresenterCallback = Rc::new(move |ev, cx| {
            let _ = shell_weak.update(cx, |shell, cx| shell.handle_presenter_event(ev, cx));
        });
        let shell_close = cx.entity().downgrade();
        let model_store = self.presenter_model.clone();
        cx.spawn(async move |_this, cx| {
            let task = cx.update(|cx| {
                cx.open_window(options, move |window, cx| {
                    window.on_window_should_close(cx, move |_, cx| {
                        let _ = shell_close.update(cx, |shell, cx| {
                            shell.handle_presenter_event(PresenterEvent::CloseProjectorWindow, cx);
                        });
                        true
                    });
                    cx.new(|cx| ProjectorWindow::new(model.clone(), on_event.clone(), cx))
                })
            });
            match task.await {
                Ok(handle) => {
                    let stale = cx.update(|cx| {
                        model_store.update(cx, |m, cx| {
                            if m.projector_open_gen != open_gen || !m.projector_opening {
                                return true;
                            }
                            m.projector_opening = false;
                            m.projector_handle = Some(handle);
                            m.presenter.projector_window = true;
                            cx.notify();
                            false
                        })
                    });
                    if stale {
                        cx.update(|cx| {
                            let _ = handle.update(cx, |_, window, _| window.remove_window());
                        });
                    }
                }
                Err(_) => {
                    cx.update(|cx| {
                        model_store.update(cx, |m, _| {
                            if m.projector_open_gen == open_gen {
                                m.projector_opening = false;
                            }
                        });
                    });
                }
            }
        })
        .detach();
    }

    fn close_projector_window(&mut self, cx: &mut Context<Self>) {
        let handle = self.presenter_model.update(cx, |m, cx| {
            m.projector_open_gen = m.projector_open_gen.wrapping_add(1);
            m.projector_opening = false;
            m.presenter.projector_window = false;
            m.presenter.projector_fullscreen = false;
            m.pending_projector_fullscreen = None;
            cx.notify();
            m.projector_handle.take()
        });
        if let Some(handle) = handle {
            let _ = handle.update(cx, |_, window, _| {
                window.remove_window();
            });
        }
    }

    fn toggle_sermon_recording(&mut self, cx: &mut Context<Self>) {
        let mut toast: Option<String> = None;
        if let Some(b) = &self.backend {
            let wake = self.stt_wake_callback();
            if self.stt.is_recording() {
                let summary = self.stt.stop_recording_with_handoff(
                    b.library.data_dir(),
                    b.settings.stt_model,
                    b.settings.sermon_auto_clean_transcribe,
                    move || wake(),
                );
                self.presenter_model.update(cx, |m, _| m.presenter.clear_last_logged_verse());
                toast = Some(match summary {
                    Some(_) => "Stopped and saved sermon recording".into(),
                    None => self
                        .stt
                        .session_recorder
                        .last_notice
                        .clone()
                        .unwrap_or_else(|| "Recording stopped without saving audio".into()),
                });
            } else {
                self.presenter_model.update(cx, |m, _| m.presenter.clear_last_logged_verse());
                self.stt.start_recording(
                    b.library.data_dir(),
                    b.settings.stt_model,
                    b.settings.stt_source_mode,
                    b.settings.stt_device.as_deref(),
                    move || wake(),
                );
                toast = Some(if self.stt.is_recording() {
                    "Started sermon recording".into()
                } else {
                    match &self.stt.status {
                        crate::stt::engine::SttStatus::Error(e) => {
                            format!("Could not start recording: {e}")
                        }
                        _ => "Could not start sermon recording".into(),
                    }
                });
            }
        }
        if let Some(msg) = toast {
            self.push_toast(msg, cx);
        }
        self.sync_presenter_snapshot(cx);
        self.ensure_presenter_poll_loop(cx);
        cx.notify();
    }

    fn on_presenter_jump_input(
        &mut self,
        _input: Entity<TextInput>,
        event: &TextInputEvent,
        cx: &mut Context<Self>,
    ) {
        if let TextInputEvent::Submit(raw) = event {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return;
            }
            if let Some(parsed) = bible_core::reference::parse(trimmed) {
                let target =
                    bible_core::VerseRef::new(parsed.book, parsed.chapter, parsed.verse.unwrap_or(1));
                self.presenter_jump_input.update(cx, |i, cx| i.set_value("", cx));
                self.handle_presenter_event(PresenterEvent::JumpVerse(target), cx);
            } else {
                // Non-reference query falls back to Verify search rail cleanly.
                let q = trimmed.to_string();
                self.presenter_jump_input.update(cx, |i, cx| i.set_value("", cx));
                self.presenter_search_input.update(cx, |i, cx| i.set_value(q, cx));
                self.presenter_model.update(cx, |m, cx| {
                    m.operator_tab = OperatorTab::Verify;
                    cx.notify();
                });
            }
        }
    }

    fn poll_presenter_engines(&mut self, cx: &mut Context<Self>) {
        let transcripts = self.stt.poll();
        let vad_speaking = self.stt.vad_speaking;
        let vad_silence_ms = self.stt.vad_silence_ms;
        let is_listening = self.stt.is_active();
        let wake = self.stt_wake_callback();

        // Lazily warm local ONNX semantic index when installed and presenter is active.
        if self.is_presenter_active(cx)
            && let Some(b) = &self.backend
            && !self.stt.semantic.is_ready()
            && !self.stt.semantic.is_busy()
            && !matches!(self.stt.semantic.status, crate::semantic::SemanticStatus::Error(_))
            && crate::semantic::is_model_installed(b.library.data_dir())
        {
            let wake_sem = wake.clone();
            self.stt.semantic.ensure_loaded(b.library.data_dir(), move || wake_sem());
        }

        let mut switched_trans: Option<String> = None;
        if self.is_presenter_active(cx)
            && let Some(b) = &mut self.backend
        {
            let now = self.presenter_model.read(cx).elapsed_now();
            let semantic = &mut self.stt.semantic;
            self.presenter_model.update(cx, |m, _| {
                let mut actions = Vec::new();
                for (text, is_final) in transcripts {
                    m.presenter.process_transcript_with_wakeup(
                        &b.library,
                        &mut b.settings,
                        Some(semantic),
                        Some(wake.clone()),
                        &text,
                        is_final,
                        now,
                        &mut actions,
                    );
                }
                if is_listening {
                    m.presenter.poll_vad_breath(&b.library, &b.settings, vad_speaking, vad_silence_ms, now);
                }
                m.presenter.poll_pending_voice_paraphrase_gpui(&b.library, &b.settings, semantic, now);
                for act in actions {
                    if let crate::actions::Action::SetTranslation(id) = act {
                        switched_trans = Some(id);
                    }
                }
            });
            if let Some(id) = switched_trans {
                b.settings.translation = id;
                b.settings.save(&mut b.study);
            }
        }
        self.sync_presenter_snapshot(cx);
        cx.notify();
    }

    pub fn handle_presenter_event(&mut self, event: PresenterEvent, cx: &mut Context<Self>) {
        let now = self.presenter_model.read(cx).elapsed_now();
        let mut persist_presenter_prefs = false;

        match event {
            PresenterEvent::StepNext => {
                if let Some(b) = &self.backend {
                    self.presenter_model.update(cx, |m, _| {
                        m.presenter.step_next(&b.library, &b.settings.translation, now);
                    });
                }
            }
            PresenterEvent::StepPrev => {
                if let Some(b) = &self.backend {
                    self.presenter_model.update(cx, |m, _| {
                        m.presenter.step_prev(&b.library, &b.settings.translation, now);
                    });
                }
            }
            PresenterEvent::ScrollWheel(dy) => {
                if let Some(b) = &self.backend {
                    self.presenter_model.update(cx, |m, _| {
                        m.presenter.handle_scroll(dy, &b.library, &b.settings.translation, now);
                    });
                }
            }
            PresenterEvent::JumpVerse(vref) => {
                self.presenter_model.update(cx, |m, _| {
                    m.presenter.set_verse(vref, now);
                });
            }
            PresenterEvent::ToggleBlackout => {
                self.presenter_model.update(cx, |m, _| {
                    m.presenter.blackout = !m.presenter.blackout;
                });
            }
            PresenterEvent::CycleStageTheme => {
                self.presenter_model.update(cx, |m, _| {
                    m.presenter.stage_theme = m.presenter.stage_theme.next();
                });
                persist_presenter_prefs = true;
            }
            PresenterEvent::SetStageTheme(st) => {
                self.presenter_model.update(cx, |m, _| {
                    m.presenter.stage_theme = st;
                });
                persist_presenter_prefs = true;
            }
            PresenterEvent::ToggleWheelContext => {
                self.presenter_model.update(cx, |m, _| {
                    m.presenter.show_next_preview = !m.presenter.show_next_preview;
                });
                persist_presenter_prefs = true;
            }
            PresenterEvent::ToggleAdvanceLock => {
                self.presenter_model.update(cx, |m, _| {
                    m.presenter.advance_locked = !m.presenter.advance_locked;
                });
            }
            PresenterEvent::CycleParaphraseMode => {
                if let Some(b) = &mut self.backend {
                    b.settings.stt_paraphrase_mode = b.settings.stt_paraphrase_mode.next();
                    b.settings.save(&mut b.study);
                }
            }
            PresenterEvent::PinMainText => {
                self.presenter_model.update(cx, |m, _| m.presenter.pin_main_text());
            }
            PresenterEvent::ReturnToMainText => {
                self.presenter_model.update(cx, |m, _| {
                    m.presenter.return_to_main_text(now);
                });
            }
            PresenterEvent::GoBackHistory => {
                self.presenter_model.update(cx, |m, _| {
                    m.presenter.go_back_history(now);
                });
            }
            PresenterEvent::SetOperatorTab(tab) => {
                self.presenter_model.update(cx, |m, _| m.operator_tab = tab);
            }
            PresenterEvent::ToggleProjectorWindow => {
                let is_open = self.presenter_model.read(cx).presenter.projector_window;
                if is_open {
                    self.close_projector_window(cx);
                } else {
                    self.presenter_model.update(cx, |m, _| m.presenter.projector_window = true);
                    self.open_projector_window(cx);
                }
            }
            PresenterEvent::CloseProjectorWindow => {
                self.close_projector_window(cx);
            }
            PresenterEvent::ToggleProjectorFullscreen => {
                self.presenter_model.update(cx, |m, cx| {
                    let next_fs = !m.presenter.projector_fullscreen;
                    m.pending_projector_fullscreen = Some(next_fs);
                    cx.notify();
                });
            }
            PresenterEvent::SyncProjectorFullscreen(fs) => {
                self.presenter_model.update(cx, |m, _| {
                    m.presenter.projector_fullscreen = fs;
                    m.pending_projector_fullscreen = None;
                });
            }
            PresenterEvent::ToggleListening => {
                if let Some(b) = &self.backend {
                    if self.stt.is_active() {
                        self.stt.stop();
                        self.presenter_model.update(cx, |m, _| m.presenter.live_status = None);
                    } else {
                        let wake = self.stt_wake_callback();
                        self.stt.start(
                            b.library.data_dir(),
                            b.settings.stt_model,
                            b.settings.stt_source_mode,
                            b.settings.stt_device.as_deref(),
                            move || wake(),
                        );
                    }
                }
            }
            PresenterEvent::ToggleRecording => {
                self.toggle_sermon_recording(cx);
                return;
            }
            PresenterEvent::CancelBatchTranscription => {
                self.stt.cancel_batch();
            }
            PresenterEvent::ConfirmPendingJump => {
                if let Some(b) = &mut self.backend {
                    let actions = self.presenter_model.update(cx, |m, _| {
                        m.presenter.confirm_pending_jump_gpui(&b.library, &mut b.settings, now)
                    });
                    if !actions.is_empty() {
                        b.settings.save(&mut b.study);
                    }
                }
            }
            PresenterEvent::PickSuggestion(idx) => {
                self.presenter_model.update(cx, |m, _| {
                    m.presenter.select_quick_pick(idx, now);
                });
            }
            PresenterEvent::UndoAutoRecovery => {
                self.presenter_model.update(cx, |m, _| {
                    m.presenter.undo_auto_paraphrase(now);
                });
            }
            PresenterEvent::PickRecoveryAlt(idx) => {
                self.presenter_model.update(cx, |m, _| {
                    m.presenter.select_recovery_alternate(idx, now);
                });
            }
            PresenterEvent::DismissBanner => {
                self.presenter_model.update(cx, |m, _| m.presenter.clear_voice_banner());
            }
            PresenterEvent::RequestExit => {
                let need_confirm =
                    self.stt.is_recording() || self.presenter_model.read(cx).presenter.projector_window;
                if need_confirm {
                    self.presenter_model.update(cx, |m, _| m.presenter.confirm_exit_open = true);
                } else {
                    self.finish_presenter_exit(cx);
                    return;
                }
            }
            PresenterEvent::ConfirmExit => {
                self.finish_presenter_exit(cx);
                return;
            }
            PresenterEvent::CancelExit => {
                self.presenter_model.update(cx, |m, _| m.presenter.confirm_exit_open = false);
            }
        }

        if persist_presenter_prefs && let Some(b) = &mut self.backend {
            self.presenter_model.read(cx).presenter.sync_to_settings(&mut b.settings);
            b.settings.save(&mut b.study);
        }
        self.sync_presenter_snapshot(cx);
        self.ensure_presenter_poll_loop(cx);
        cx.notify();
    }

    fn finish_presenter_exit(&mut self, cx: &mut Context<Self>) {
        if self.stt.is_recording()
            && let Some(b) = &self.backend
        {
            let wake = self.stt_wake_callback();
            let _ = self.stt.stop_recording_with_handoff(
                b.library.data_dir(),
                b.settings.stt_model,
                b.settings.sermon_auto_clean_transcribe,
                move || wake(),
            );
        }
        self.stt.stop();
        self.close_projector_window(cx);
        self.presenter_model.update(cx, |m, cx| {
            m.presenter.exit_gpui();
            cx.notify();
        });
        self.sync_menus(cx);
        cx.notify();
    }

    fn any_presenter_input_focused(&self, window: &Window, cx: &App) -> bool {
        self.presenter_jump_input.read(cx).focus_handle(cx).is_focused(window)
            || self.presenter_search_input.read(cx).focus_handle(cx).is_focused(window)
            || self.search_input.read(cx).focus_handle(cx).is_focused(window)
    }

    fn handle_presenter_key_down(
        &mut self,
        ev: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_presenter_active(cx) {
            return;
        }
        if self.any_presenter_input_focused(window, cx) && ev.keystroke.key.as_str() != "escape" {
            return;
        }
        let key = ev.keystroke.key.as_str();
        let has_pending = self.presenter_model.read(cx).presenter.pending_jump().is_some();
        let has_picks = !self.presenter_model.read(cx).presenter.quick_picks().is_empty();
        let has_recovery = self.presenter_model.read(cx).presenter.auto_recovery().is_some();

        match key {
            "down" | "right" | "space" | "pagedown" => {
                cx.stop_propagation();
                self.handle_presenter_event(PresenterEvent::StepNext, cx);
            }
            "up" | "left" | "pageup" => {
                cx.stop_propagation();
                self.handle_presenter_event(PresenterEvent::StepPrev, cx);
            }
            "b" => {
                cx.stop_propagation();
                self.handle_presenter_event(PresenterEvent::ToggleBlackout, cx);
            }
            "t" => {
                cx.stop_propagation();
                self.handle_presenter_event(PresenterEvent::CycleStageTheme, cx);
            }
            "p" => {
                cx.stop_propagation();
                self.handle_presenter_event(PresenterEvent::ToggleProjectorWindow, cx);
            }
            "f" => {
                cx.stop_propagation();
                self.handle_presenter_event(PresenterEvent::ToggleProjectorFullscreen, cx);
            }
            "enter" if has_pending => {
                cx.stop_propagation();
                self.handle_presenter_event(PresenterEvent::ConfirmPendingJump, cx);
            }
            "1" if has_picks => {
                cx.stop_propagation();
                self.handle_presenter_event(PresenterEvent::PickSuggestion(0), cx);
            }
            "2" if has_picks => {
                cx.stop_propagation();
                self.handle_presenter_event(PresenterEvent::PickSuggestion(1), cx);
            }
            "3" if has_picks => {
                cx.stop_propagation();
                self.handle_presenter_event(PresenterEvent::PickSuggestion(2), cx);
            }
            "2" if has_recovery => {
                cx.stop_propagation();
                self.handle_presenter_event(PresenterEvent::PickRecoveryAlt(0), cx);
            }
            "3" if has_recovery => {
                cx.stop_propagation();
                self.handle_presenter_event(PresenterEvent::PickRecoveryAlt(1), cx);
            }
            "z" if has_recovery => {
                cx.stop_propagation();
                self.handle_presenter_event(PresenterEvent::UndoAutoRecovery, cx);
            }
            "escape" => {
                cx.stop_propagation();
                let is_rec = self.stt.is_recording();
                let exit_now =
                    self.presenter_model.update(cx, |m, _| m.presenter.handle_escape_layer(is_rec));
                if exit_now {
                    self.finish_presenter_exit(cx);
                } else {
                    cx.notify();
                }
            }
            _ => {}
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
        self.trigger_toggle_bookmark(cx);
    }

    fn on_clear_selection(
        &mut self,
        _: &actions::ClearSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.shortcuts_open {
            self.shortcuts_open = false;
            cx.notify();
            return;
        }
        if self.share_sheet.open {
            self.share_sheet.close();
            cx.notify();
            return;
        }
        if self.settings_ui.open {
            self.settings_ui.close();
            cx.notify();
            return;
        }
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
        if self.sidebar_open {
            let filter_nonempty = !self.sidebar.book_filter_input.read(cx).value().is_empty();
            let filter_focused = self.sidebar.book_filter_input.read(cx).focus_handle(cx).is_focused(window);
            if filter_nonempty || filter_focused {
                self.sidebar.book_filter_input.update(cx, |input, cx| input.clear(window, cx));
                self.focus_handle.focus(window, cx);
                cx.notify();
                return;
            }
        }
        if !self.reader.selection.is_empty() {
            self.reader.clear_selection();
            cx.notify();
            return;
        }
        if self.focus_mode {
            self.focus_mode = false;
            if !cfg!(test) && window.is_fullscreen() {
                window.toggle_fullscreen();
            }
            self.sync_menus(cx);
            cx.notify();
        }
    }

    // -------------------------------------------------------------------------
    // M5: Settings (7 tabs), Onboarding, Share Verse Card, Shortcuts & Toasts
    // -------------------------------------------------------------------------

    pub fn push_toast(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        let text = msg.into();
        self.status_message = Some(text.clone());
        self.toasts.push(text, Instant::now());
        if !self.toast_timer_active {
            self.toast_timer_active = true;
            let weak = cx.entity().downgrade();
            cx.spawn(async move |_this, cx| {
                loop {
                    cx.background_executor().timer(std::time::Duration::from_millis(250)).await;
                    let keep = weak
                        .update(cx, |shell, cx| {
                            if shell.toasts.prune(Instant::now()) {
                                cx.notify();
                            }
                            let any = !shell.toasts.is_empty();
                            if !any {
                                shell.toast_timer_active = false;
                            }
                            any
                        })
                        .unwrap_or(false);
                    if !keep {
                        break;
                    }
                }
            })
            .detach();
        }
        cx.notify();
    }

    pub fn open_settings(&mut self, tab: crate::actions::SettingsTab, cx: &mut Context<Self>) {
        self.active_popover = ActivePopover::None;
        self.palette.close();
        if let Some(b) = &self.backend {
            self.settings_ui.open_tab(tab, &b.settings, cx);
        }
        cx.notify();
    }

    fn on_open_settings(&mut self, _: &actions::OpenSettings, _w: &mut Window, cx: &mut Context<Self>) {
        if self.settings_ui.open {
            self.settings_ui.close();
            cx.notify();
        } else {
            self.open_settings(crate::actions::SettingsTab::Reading, cx);
        }
    }

    fn on_show_shortcuts(&mut self, _: &actions::ShowShortcuts, _w: &mut Window, cx: &mut Context<Self>) {
        self.shortcuts_open = !self.shortcuts_open;
        cx.notify();
    }

    pub fn open_share_sheet_for(&mut self, verse: bible_core::VerseRef, cx: &mut Context<Self>) {
        let Some(b) = &self.backend else { return };
        let range = self.reader.selection.verse_range().unwrap_or((verse, verse));
        let (lo, hi) = range;
        let trans = match b.library.chapter(&b.settings.translation, lo.chapter_idx()) {
            bible_core::library::Chapter::Ready(t) => Some(t),
            _ => b
                .library
                .load(&b.settings.translation)
                .or_else(|_| b.library.load(bible_core::bundled::DEFAULT_ID))
                .ok(),
        };
        let (verses, abbrev, label, text) = if let Some(t) = trans {
            let mut verses = Vec::new();
            let mut texts = Vec::new();
            if lo.chapter_idx() == hi.chapter_idx() {
                for v in lo.verse..=hi.verse {
                    let vr = bible_core::VerseRef::new(lo.book, lo.chapter, v);
                    if let Some(found) = t.find(vr) {
                        verses.push(vr);
                        texts.push(found.plain_text());
                    }
                }
            } else if let Some(found) = t.find(lo) {
                verses.push(lo);
                texts.push(found.plain_text());
            }
            if verses.is_empty() {
                verses.push(lo);
            }
            let lbl = if lo == hi {
                format!("{} {}:{}", t.meta.ref_name(lo.book), lo.chapter, lo.verse)
            } else if lo.chapter_idx() == hi.chapter_idx() {
                format!("{} {}:{}–{}", t.meta.ref_name(lo.book), lo.chapter, lo.verse, hi.verse)
            } else {
                format!("{lo}–{hi}")
            };
            (verses, t.meta.abbrev.clone(), lbl, texts.join(" "))
        } else {
            (vec![lo], b.settings.translation.to_uppercase(), format!("{lo}"), String::new())
        };
        self.active_popover = ActivePopover::None;
        self.share_sheet.open_for(verses, label, abbrev, text);
        cx.notify();
    }

    pub fn handle_settings_event(&mut self, event: SettingsEvent, cx: &mut Context<Self>) {
        match event {
            SettingsEvent::Close => {
                self.settings_ui.close();
                cx.notify();
                return;
            }
            SettingsEvent::SelectTab(tab) => {
                self.settings_ui.tab = tab;
                self.settings_ui.capturing_shortcut = None;
                self.settings_ui.confirm_erase = false;
                cx.notify();
                return;
            }
            SettingsEvent::SetFontSize(sz) => {
                if let Some(b) = &mut self.backend {
                    b.settings.typo.size = sz.clamp(14.0, 32.0);
                    b.settings.save(&mut b.study);
                }
                self.sync_reader();
            }
            SettingsEvent::SetLineHeight(lh) => {
                if let Some(b) = &mut self.backend {
                    b.settings.typo.line_height = lh.clamp(1.3, 2.2);
                    b.settings.save(&mut b.study);
                }
                self.sync_reader();
            }
            SettingsEvent::SetMeasure(m) => {
                if let Some(b) = &mut self.backend {
                    b.settings.typo.measure = m.clamp(24.0, 44.0);
                    b.settings.save(&mut b.study);
                }
                self.sync_reader();
            }
            SettingsEvent::SetMode(mode) => {
                if let Some(b) = &mut self.backend {
                    b.settings.typo.mode = mode;
                    b.settings.save(&mut b.study);
                }
                self.sync_reader();
                self.sync_menus(cx);
            }
            SettingsEvent::ToggleRedLetters => {
                if let Some(b) = &mut self.backend {
                    b.settings.typo.red_letters = !b.settings.typo.red_letters;
                    b.settings.save(&mut b.study);
                }
                self.sync_presenter_snapshot(cx);
                self.sync_menus(cx);
            }
            SettingsEvent::ToggleHeadings => {
                if let Some(b) = &mut self.backend {
                    b.settings.typo.headings = !b.settings.typo.headings;
                    b.settings.save(&mut b.study);
                }
                self.sync_reader();
            }
            SettingsEvent::ToggleVerseNumbers => {
                if let Some(b) = &mut self.backend {
                    b.settings.typo.verse_numbers = !b.settings.typo.verse_numbers;
                    b.settings.save(&mut b.study);
                }
                self.sync_reader();
            }
            SettingsEvent::ResetReading => {
                if let Some(b) = &mut self.backend {
                    b.settings.typo = crate::reader::layout::Typography::default();
                    b.settings.save(&mut b.study);
                }
                self.sync_reader();
                self.push_toast("Reset reading typography to defaults", cx);
            }
            SettingsEvent::SetTheme(t) => {
                self.set_theme(t, cx);
                return;
            }
            SettingsEvent::ToggleSystemTheme => {
                if let Some(b) = &mut self.backend {
                    b.settings.theme_system = !b.settings.theme_system;
                    b.settings.save(&mut b.study);
                }
            }
            SettingsEvent::SetAccent(acc) => {
                crate::theme::set_accent(acc);
                if let Some(b) = &mut self.backend {
                    b.settings.accent = acc;
                    b.settings.save(&mut b.study);
                }
            }
            SettingsEvent::SaveHighlightNames(names) => {
                if let Some(b) = &mut self.backend {
                    b.settings.highlight_names = names.to_vec();
                    b.settings.save(&mut b.study);
                }
                self.push_toast("Saved highlight labels", cx);
            }
            SettingsEvent::ResetHighlightNames => {
                if let Some(b) = &mut self.backend {
                    b.settings.highlight_names.clear();
                    b.settings.save(&mut b.study);
                    for (i, c) in HighlightColor::ALL.iter().enumerate() {
                        let name = b.settings.highlight_name(*c);
                        if let Some(inp) = self.settings_ui.highlight_inputs.get(i) {
                            inp.update(cx, |input, cx| input.set_value(name, cx));
                        }
                    }
                }
                self.push_toast("Reset highlight labels to defaults", cx);
            }
            SettingsEvent::ToggleSidebarAttached => {
                if let Some(b) = &mut self.backend {
                    b.settings.sidebar_attached = !b.settings.sidebar_attached;
                    b.settings.save(&mut b.study);
                }
            }
            SettingsEvent::ToggleToolbarTranslation => {
                if let Some(b) = &mut self.backend {
                    b.settings.toolbar_translation = !b.settings.toolbar_translation;
                    b.settings.save(&mut b.study);
                }
            }
            SettingsEvent::ToggleReduceMotion => {
                if let Some(b) = &mut self.backend {
                    b.settings.reduce_motion = !b.settings.reduce_motion;
                    b.settings.save(&mut b.study);
                }
                self.sync_presenter_snapshot(cx);
            }
            SettingsEvent::ToggleFlashJumps => {
                if let Some(b) = &mut self.backend {
                    b.settings.flash_jumps = !b.settings.flash_jumps;
                    b.settings.save(&mut b.study);
                }
            }
            SettingsEvent::ActivateTranslation(id) => {
                self.handle_page_event(PageEvent::ActivateTranslation(id), cx);
                return;
            }
            SettingsEvent::ToggleParallelTranslation(id) => {
                self.handle_page_event(PageEvent::ToggleParallelTranslation(id), cx);
                return;
            }
            SettingsEvent::RemoveTranslation(id) => {
                self.handle_page_event(PageEvent::RemoveTranslation(id), cx);
                return;
            }
            SettingsEvent::ImportTranslationFile => {
                let rx = cx.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some("Import Bible Translation (.bbl, USFM, OSIS, Zefania, SWORD)".into()),
                });
                cx.spawn(async move |this, cx| {
                    if let Ok(Ok(Some(paths))) = rx.await
                        && let Some(path) = paths.into_iter().next()
                    {
                        let _ = this.update(cx, |this, cx| {
                            if let Some(b) = &this.backend {
                                let dst_dir = b.library.data_dir().join("translations");
                                let _ = std::fs::create_dir_all(&dst_dir);
                                if path.extension().is_some_and(|e| e == "bbl") {
                                    let name = path.file_name().unwrap_or_default();
                                    match std::fs::copy(&path, dst_dir.join(name)) {
                                        Ok(_) => this.push_toast("Imported .bbl file — restart to load", cx),
                                        Err(e) => this.push_toast(format!("Import failed: {e}"), cx),
                                    }
                                } else {
                                    this.push_toast(
                                        format!(
                                            "Selected {} — use CLI `import` to compile into .bbl",
                                            path.display()
                                        ),
                                        cx,
                                    );
                                }
                            }
                        });
                    }
                })
                .detach();
            }
            SettingsEvent::AddNetBible => {
                let msg = if let Some(b) = &mut self.backend {
                    let cfg = bible_core::online::OnlineConfig {
                        id: "yv-net".into(),
                        abbrev: "NET".into(),
                        name: "New English Translation".into(),
                        provider: bible_core::online::ProviderKind::YouVersion { bible_id: 107 },
                        copyright: "NET Bible (YouVersion Platform)".into(),
                    };
                    match b.library.add_online(cfg) {
                        Ok(_) => "Added NET Bible (YouVersion online)".to_string(),
                        Err(e) => format!("{e}"),
                    }
                } else {
                    String::new()
                };
                if !msg.is_empty() {
                    self.push_toast(msg, cx);
                }
            }
            SettingsEvent::SaveApiKey(key_name, value) => {
                let msg = if let Some(b) = &self.backend {
                    match b.library.set_api_key(key_name, &value) {
                        Ok(()) => format!("Saved {key_name} in OS keychain"),
                        Err(e) => format!("Could not save key: {e}"),
                    }
                } else {
                    String::new()
                };
                if let Some((_, inp)) = self.settings_ui.api_key_inputs.iter().find(|(k, _)| *k == key_name) {
                    inp.update(cx, |i, cx| i.set_value("", cx));
                }
                if !msg.is_empty() {
                    self.push_toast(msg, cx);
                }
            }
            SettingsEvent::ClearApiKey(key_name) => {
                let msg = if let Some(b) = &self.backend {
                    match b.library.set_api_key(key_name, "") {
                        Ok(()) => format!("Cleared {key_name}"),
                        Err(e) => format!("Could not clear key: {e}"),
                    }
                } else {
                    String::new()
                };
                if !msg.is_empty() {
                    self.push_toast(msg, cx);
                }
            }
            SettingsEvent::RestoreBuiltinApiKey(key_name) => {
                let msg = if let Some(b) = &self.backend {
                    match b.library.restore_builtin_api_key(key_name) {
                        Ok(()) => "Restored built-in YouVersion App Key".to_string(),
                        Err(e) => format!("Restore failed: {e}"),
                    }
                } else {
                    String::new()
                };
                if !msg.is_empty() {
                    self.push_toast(msg, cx);
                }
            }
            SettingsEvent::SetPresenterProjectorMode(dual) => {
                if let Some(b) = &mut self.backend {
                    b.settings.presenter_projector_mode = dual;
                    b.settings.save(&mut b.study);
                }
            }
            SettingsEvent::SetPresenterStageTheme(st) => {
                if let Some(b) = &mut self.backend {
                    b.settings.presenter_stage_theme = st;
                    b.settings.save(&mut b.study);
                }
                self.presenter_model.update(cx, |m, _| m.presenter.stage_theme = st);
                self.sync_presenter_snapshot(cx);
            }
            SettingsEvent::TogglePresenterNextPreview => {
                if let Some(b) = &mut self.backend {
                    b.settings.presenter_show_next_preview = !b.settings.presenter_show_next_preview;
                    let on = b.settings.presenter_show_next_preview;
                    b.settings.save(&mut b.study);
                    self.presenter_model.update(cx, |m, _| m.presenter.show_next_preview = on);
                }
                self.sync_presenter_snapshot(cx);
            }
            SettingsEvent::SelectSttModel(m) => {
                if let Some(b) = &mut self.backend {
                    b.settings.stt_model = m;
                    b.settings.save(&mut b.study);
                }
            }
            SettingsEvent::DownloadSttModel(m) => {
                if let Some(b) = &self.backend {
                    let wake = self.stt_wake_callback();
                    self.stt.start_download(b.library.data_dir().to_path_buf(), m, move || wake());
                    self.ensure_presenter_poll_loop(cx);
                    self.push_toast(format!("Downloading {}…", m.tier_label()), cx);
                }
            }
            SettingsEvent::RemoveSttModel(m) => {
                let msg = if let Some(b) = &self.backend {
                    match crate::stt::models::remove_model(b.library.data_dir(), m) {
                        Ok(()) => format!("Removed {}", m.tier_label()),
                        Err(e) => format!("Could not remove model: {e}"),
                    }
                } else {
                    String::new()
                };
                if !msg.is_empty() {
                    self.push_toast(msg, cx);
                }
            }
            SettingsEvent::SetAudioSourceMode(mode) => {
                if let Some(b) = &mut self.backend {
                    b.settings.stt_source_mode = mode;
                    b.settings.save(&mut b.study);
                }
            }
            SettingsEvent::SetAudioDevice(dev) => {
                if let Some(b) = &mut self.backend {
                    b.settings.stt_device = dev;
                    b.settings.save(&mut b.study);
                }
            }
            SettingsEvent::RefreshAudioDevices => {
                self.stt.refresh_devices();
            }
            SettingsEvent::ToggleSttAutoJump => {
                if let Some(b) = &mut self.backend {
                    b.settings.stt_auto_jump = !b.settings.stt_auto_jump;
                    b.settings.save(&mut b.study);
                }
            }
            SettingsEvent::ToggleSttAutoAdvance => {
                if let Some(b) = &mut self.backend {
                    b.settings.stt_auto_advance = !b.settings.stt_auto_advance;
                    b.settings.save(&mut b.study);
                }
            }
            SettingsEvent::SetParaphraseMode(pm) => {
                if let Some(b) = &mut self.backend {
                    b.settings.stt_paraphrase_mode = pm;
                    b.settings.save(&mut b.study);
                }
            }
            SettingsEvent::ToggleSermonAutoClean => {
                if let Some(b) = &mut self.backend {
                    b.settings.sermon_auto_clean_transcribe = !b.settings.sermon_auto_clean_transcribe;
                    b.settings.save(&mut b.study);
                }
            }
            SettingsEvent::BeginCaptureShortcut(id) => {
                self.settings_ui.capturing_shortcut = Some(id);
            }
            SettingsEvent::CancelCaptureShortcut => {
                self.settings_ui.capturing_shortcut = None;
            }
            SettingsEvent::AssignShortcut(id, spec) => {
                let updated = if let Some(b) = &mut self.backend {
                    b.settings.shortcuts.insert(id.to_string(), spec.clone());
                    b.settings.save(&mut b.study);
                    Some(b.settings.shortcuts.clone())
                } else {
                    None
                };
                if let Some(overrides) = updated {
                    actions::register_keybindings_with_overrides(cx, &overrides);
                }
                self.settings_ui.capturing_shortcut = None;
                self.push_toast(format!("Updated shortcut ({spec})"), cx);
            }
            SettingsEvent::ResetShortcut(id) => {
                let updated = if let Some(b) = &mut self.backend {
                    b.settings.shortcuts.remove(id);
                    b.settings.save(&mut b.study);
                    Some(b.settings.shortcuts.clone())
                } else {
                    None
                };
                if let Some(overrides) = updated {
                    actions::register_keybindings_with_overrides(cx, &overrides);
                }
            }
            SettingsEvent::ResetAllShortcuts => {
                if let Some(b) = &mut self.backend {
                    b.settings.shortcuts.clear();
                    b.settings.save(&mut b.study);
                }
                actions::register_keybindings(cx);
                self.push_toast("Reset all shortcuts to defaults", cx);
            }
            SettingsEvent::ToggleExportInclude(idx) => {
                if let Some(b) = &mut self.backend
                    && let Some(slot) = b.settings.export_include.get_mut(idx)
                {
                    *slot = !*slot;
                    b.settings.save(&mut b.study);
                }
            }
            SettingsEvent::ExportStudy(kind) => {
                let ext = match kind {
                    crate::actions::ExportKind::Json => "json",
                    crate::actions::ExportKind::Markdown => "md",
                };
                let dir = dirs::document_dir().or_else(dirs::home_dir).unwrap_or_else(std::env::temp_dir);
                let suggested = format!("hephzibah-study.{ext}");
                let rx = cx.prompt_for_new_path(&dir, Some(&suggested));
                cx.spawn(async move |this, cx| {
                    if let Ok(Ok(Some(path))) = rx.await {
                        let _ = this.update(cx, |this, cx| {
                            let msg = if let Some(b) = &this.backend {
                                let [highlights, notes, bookmarks, history] = b.settings.export_include;
                                let include =
                                    bible_core::study::Include { highlights, notes, bookmarks, history };
                                let trans = b
                                    .library
                                    .load(&b.settings.translation)
                                    .or_else(|_| b.library.load(bible_core::bundled::DEFAULT_ID));
                                match trans {
                                    Ok(t) => {
                                        let text =
                                            |v: bible_core::VerseRef| t.find(v).map(|vv| vv.plain_text());
                                        let abbrev = t.meta.abbrev.clone();
                                        let res = match kind {
                                            crate::actions::ExportKind::Json => {
                                                b.study.export_json_with(&abbrev, text, include)
                                            }
                                            crate::actions::ExportKind::Markdown => {
                                                Ok(b.study.export_markdown_with(&abbrev, text, include))
                                            }
                                        };
                                        match res.and_then(|body| Ok(std::fs::write(&path, body)?)) {
                                            Ok(()) => format!("Exported to {}", path.display()),
                                            Err(e) => format!("Export failed: {e}"),
                                        }
                                    }
                                    Err(e) => format!("Export failed: {e}"),
                                }
                            } else {
                                String::new()
                            };
                            if !msg.is_empty() {
                                this.push_toast(msg, cx);
                            }
                        });
                    }
                })
                .detach();
            }
            SettingsEvent::ImportStudy => {
                let rx = cx.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some("Import Study Backup (.json)".into()),
                });
                cx.spawn(async move |this, cx| {
                    if let Ok(Ok(Some(paths))) = rx.await
                        && let Some(path) = paths.into_iter().next()
                    {
                        let _ = this.update(cx, |this, cx| {
                            let msg = if let Some(b) = &mut this.backend {
                                match std::fs::read_to_string(&path)
                                    .map_err(anyhow::Error::from)
                                    .and_then(|s| b.study.import_json(&s))
                                {
                                    Ok((h, n, bm)) => {
                                        format!("Imported {h} highlights, {n} notes, {bm} bookmarks")
                                    }
                                    Err(e) => format!("Import failed: {e}"),
                                }
                            } else {
                                String::new()
                            };
                            if !msg.is_empty() {
                                this.push_toast(msg, cx);
                            }
                        });
                    }
                })
                .detach();
            }
            SettingsEvent::ToggleBackupAuto => {
                if let Some(b) = &mut self.backend {
                    b.settings.backup_auto = !b.settings.backup_auto;
                    b.settings.save(&mut b.study);
                }
            }
            SettingsEvent::SetBackupWeekly(weekly) => {
                if let Some(b) = &mut self.backend {
                    b.settings.backup_weekly = weekly;
                    b.settings.save(&mut b.study);
                }
            }
            SettingsEvent::BackupNow => {
                let msg = match self.write_study_backup() {
                    Ok(path) => format!("Backup saved to {}", path.display()),
                    Err(e) => e,
                };
                self.push_toast(msg, cx);
            }
            SettingsEvent::RevealDataDir => {
                if let Some(b) = &self.backend {
                    let dir = b.library.data_dir().to_path_buf();
                    cx.reveal_path(&dir);
                }
            }
            SettingsEvent::RequestEraseStudy => {
                self.settings_ui.confirm_erase = true;
            }
            SettingsEvent::CancelEraseStudy => {
                self.settings_ui.confirm_erase = false;
            }
            SettingsEvent::ConfirmEraseStudy => {
                if let Err(err) = self.write_study_backup() {
                    self.settings_ui.confirm_erase = false;
                    self.push_toast(format!("Erase cancelled — {err}"), cx);
                } else {
                    let erase_res = if let Some(b) = &mut self.backend {
                        let r = b.study.erase_all();
                        b.settings.save(&mut b.study);
                        r
                    } else {
                        Ok(())
                    };
                    self.settings_ui.confirm_erase = false;
                    match erase_res {
                        Ok(()) => self.push_toast("Erased study data (backup saved first)", cx),
                        Err(e) => self.push_toast(format!("Erase failed (backup saved): {e}"), cx),
                    }
                }
            }
            SettingsEvent::OpenReleaseNotes => {
                cx.open_url(crate::updater::RELEASES);
            }
            SettingsEvent::CheckForUpdates => {
                crate::updater::check_for_updates(true);
                self.push_toast("Checking for updates…", cx);
            }
            SettingsEvent::InstallUpdate => {
                crate::updater::update();
            }
            SettingsEvent::RetryUpdate => {
                crate::updater::retry();
            }
        }
        cx.notify();
    }

    fn write_study_backup(&self) -> Result<PathBuf, String> {
        let Some(b) = &self.backend else {
            return Err("No study database loaded".into());
        };
        let dir = b.library.data_dir().join("backups");
        std::fs::create_dir_all(&dir).map_err(|e| format!("Backup failed: {e}"))?;
        let stamp = bible_core::study::rfc3339(bible_core::study::now()).replace(':', "-");
        let path = dir.join(format!("study-{stamp}.json"));
        let trans = b
            .library
            .load(&b.settings.translation)
            .or_else(|_| b.library.load(bible_core::bundled::DEFAULT_ID))
            .map_err(|e| format!("Backup failed: {e}"))?;
        let text = |v: bible_core::VerseRef| trans.find(v).map(|vv| vv.plain_text());
        let json =
            b.study.export_json(&trans.meta.abbrev, text).map_err(|e| format!("Backup failed: {e}"))?;
        std::fs::write(&path, json).map_err(|e| format!("Backup failed: {e}"))?;
        // Retain at most the 10 newest snapshots.
        if let Ok(entries) = std::fs::read_dir(&dir) {
            let mut snapshots: Vec<PathBuf> = entries
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().is_some_and(|ext| ext == "json"))
                .collect();
            snapshots.sort();
            while snapshots.len() > 10 {
                let oldest = snapshots.remove(0);
                let _ = std::fs::remove_file(oldest);
            }
        }
        Ok(path)
    }

    pub fn handle_overlay_event(&mut self, event: OverlayEvent, cx: &mut Context<Self>) {
        match event {
            OverlayEvent::OnboardingStep(step) => {
                self.onboarding.step = step.min(2);
            }
            OverlayEvent::OnboardingSetTheme(t) => {
                self.set_theme(t, cx);
                return;
            }
            OverlayEvent::OnboardingSetAccent(acc) => {
                crate::theme::set_accent(acc);
                if let Some(b) = &mut self.backend {
                    b.settings.accent = acc;
                    b.settings.save(&mut b.study);
                }
            }
            OverlayEvent::OnboardingSetTranslation(id) => {
                if let Some(b) = &mut self.backend
                    && b.library.contains(&id)
                {
                    b.settings.translation = id;
                    b.settings.save(&mut b.study);
                }
                self.sync_reader();
            }
            OverlayEvent::OnboardingFinish => {
                self.onboarding.finish();
                if let Some(b) = &mut self.backend {
                    b.settings.onboarded = true;
                    b.settings.save(&mut b.study);
                }
                self.push_toast("Welcome to Hephzibah Bible", cx);
                return;
            }
            OverlayEvent::ShareClose => {
                self.share_sheet.close();
            }
            OverlayEvent::ShareSetStyle(st) => {
                if let Some(b) = &mut self.backend {
                    b.settings.share.style = st;
                    b.settings.save(&mut b.study);
                }
            }
            OverlayEvent::ShareSetShape(sh) => {
                if let Some(b) = &mut self.backend {
                    b.settings.share.shape = sh;
                    b.settings.save(&mut b.study);
                }
            }
            OverlayEvent::ShareToggleReference => {
                if let Some(b) = &mut self.backend {
                    b.settings.share.reference = !b.settings.share.reference;
                    b.settings.save(&mut b.study);
                }
            }
            OverlayEvent::ShareToggleTranslation => {
                if let Some(b) = &mut self.backend {
                    b.settings.share.translation = !b.settings.share.translation;
                    b.settings.save(&mut b.study);
                }
            }
            OverlayEvent::ShareToggleRedLetters => {
                if let Some(b) = &mut self.backend {
                    b.settings.share.red_letters = !b.settings.share.red_letters;
                    b.settings.save(&mut b.study);
                }
            }
            OverlayEvent::ShareSetCopyFormat(fmt) => {
                if let Some(b) = &mut self.backend {
                    b.settings.share.copy = fmt;
                    b.settings.save(&mut b.study);
                }
            }
            OverlayEvent::ShareCopyText => {
                let opts = self.settings().map(|s| s.share.clone()).unwrap_or_default();
                let formatted = self.share_sheet.formatted_copy_text(&opts);
                cx.write_to_clipboard(ClipboardItem::new_string(formatted));
                self.push_toast("Copied formatted verse to clipboard", cx);
                return;
            }
            OverlayEvent::ShareSavePng => {
                let opts = self.settings().map(|s| s.share.clone()).unwrap_or_default();
                let dir = dirs::picture_dir()
                    .or_else(dirs::document_dir)
                    .or_else(dirs::home_dir)
                    .unwrap_or_else(std::env::temp_dir);
                let rx = cx.prompt_for_new_path(&dir, Some("verse-card.png"));
                cx.spawn(async move |this, cx| {
                    if let Ok(Ok(Some(path))) = rx.await {
                        let _ = this.update(cx, |this, cx| {
                            match render_verse_card_png(&this.share_sheet, &opts)
                                .and_then(|bytes| Ok(std::fs::write(&path, bytes)?))
                            {
                                Ok(()) => this.push_toast(format!("Saved PNG to {}", path.display()), cx),
                                Err(e) => this.push_toast(format!("PNG export failed: {e}"), cx),
                            }
                        });
                    }
                })
                .detach();
                return;
            }
            OverlayEvent::ShortcutsClose => {
                self.shortcuts_open = false;
            }
            OverlayEvent::ShortcutsOpenSettings => {
                self.shortcuts_open = false;
                self.open_settings(crate::actions::SettingsTab::Shortcuts, cx);
                return;
            }
            OverlayEvent::UpdateDismiss => {
                crate::updater::dismiss();
            }
            OverlayEvent::UpdateInstall => {
                crate::updater::update();
            }
            OverlayEvent::UpdateRetry => {
                crate::updater::retry();
            }
            OverlayEvent::DismissToast(id) => {
                self.toasts.dismiss(id);
            }
        }
        cx.notify();
    }

    fn on_toggle_text_format(
        &mut self,
        _: &actions::ToggleTextFormat,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
            self.pages.set_theme(t, cx);
            self.settings_ui.set_theme(t, cx);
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
        let _ = self.copy_selected_text(with_ref, cx);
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

    fn render_reader_block(&mut self, ix: usize, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = self.palette();
        let is_dark = self.theme().is_dark();
        let actions = self.reader_actions(cx);
        let Some(b) = &self.backend else {
            return div().into_any_element();
        };
        let el = self.reader.render_item(
            ix,
            &b.library,
            &b.study,
            &b.settings.typo,
            p,
            is_dark,
            b.settings.flash_jumps,
            Some(&actions),
        );
        self.schedule_reader_splice_flush(cx);
        el
    }

    fn render_titlebar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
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
                    .overflow_hidden()
                    .when(self.settings().is_none_or(|s| s.toolbar_translation), |this| {
                        this.child(
                            Capsule::new("tb-translation", p, is_dark)
                                .active(self.active_popover == ActivePopover::TranslationPicker)
                                .child(self.active_translation_abbrev())
                                .on_click({
                                    let entity = entity.clone();
                                    move |_, _, cx| {
                                        entity.update(cx, |this, cx| {
                                            this.active_popover =
                                                if this.active_popover == ActivePopover::TranslationPicker {
                                                    ActivePopover::None
                                                } else {
                                                    ActivePopover::TranslationPicker
                                                };
                                            cx.notify();
                                        });
                                    }
                                }),
                        )
                    })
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
                            .min_w(px(88.0))
                            .flex_shrink(1.0)
                            .child(self.search_input.clone()),
                    )
                    .child(
                        Button::new("tb-present", "Present", theme)
                            .palette(p, is_dark)
                            .kind(ButtonKind::Secondary)
                            .on_click({
                                let entity = entity.clone();
                                move |_, window, cx| {
                                    entity.update(cx, |this, cx| {
                                        this.on_toggle_presenter(&actions::TogglePresenter, window, cx);
                                    });
                                }
                            }),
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
                        Button::new("tb-settings", "⚙", theme)
                            .palette(p, is_dark)
                            .kind(ButtonKind::Secondary)
                            .selected(self.settings_ui.open)
                            .on_click({
                                let entity = entity.clone();
                                move |_, window, cx| {
                                    entity.update(cx, |this, cx| {
                                        this.on_open_settings(&actions::OpenSettings, window, cx);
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

    fn render_content(&mut self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette();
        let entity_sb = cx.entity().clone();
        let settings_open = self.settings_ui.open;
        let settings_el = if settings_open {
            self.backend.as_ref().map(|b| {
                let entity_set = cx.entity().clone();
                self.settings_ui
                    .render(cx, &b.library, &b.settings, &mut self.stt, p, move |ev, cx| {
                        entity_set.update(cx, |shell, cx| shell.handle_settings_event(ev, cx));
                    })
                    .into_any_element()
            })
        } else {
            None
        };

        div()
            .relative()
            .flex_1()
            .flex()
            .flex_row()
            .w_full()
            .min_h_0()
            .bg(p.paper)
            .when(self.sidebar_open && !settings_open && !self.focus_mode, |this| {
                this.when_some(self.backend.as_ref(), |this, b| {
                    let sermon_count = crate::sermon::list_recent_sermons(b.library.data_dir(), 200).len();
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
                    .when_some(settings_el, |this, el| this.child(el))
                    .when(!settings_open && self.active_page != Page::Reader, |this| {
                        this.when_some(self.backend.as_ref(), |this, b| {
                            let query = self.search_input.read(cx).value().to_string();
                            let live = self.sermon_live_status();
                            let entity_pg = cx.entity().clone();
                            this.child(self.pages.render(
                                self.active_page,
                                &query,
                                cx,
                                &b.library,
                                &b.study,
                                &b.settings,
                                &live,
                                p,
                                move |ev, cx| {
                                    entity_pg.update(cx, |shell, cx| shell.handle_page_event(ev, cx));
                                },
                            ))
                        })
                    })
                    .when(!settings_open && self.active_page == Page::Reader, |this| {
                        this.child(self.reader.render_viewport(p, Self::render_reader_block, cx))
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
                                            entity.update(cx, |shell, cx| shell.handle_popover_event(ev, cx));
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
                                move |ev, cx| {
                                    entity.update(cx, |shell, cx| shell.handle_popover_event(ev, cx))
                                },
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
                                move |ev, cx| {
                                    entity.update(cx, |shell, cx| shell.handle_popover_event(ev, cx))
                                },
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
                                move |act, cx| {
                                    entity.update(cx, |shell, cx| shell.handle_palette_action(act, cx))
                                },
                            ))
                        })
                    })
                    // M5.2 Overlays: Share Verse Card, Shortcuts, Onboarding, Update Sheet & Toasts.
                    .when(self.share_sheet.open, |this| {
                        let entity = cx.entity().clone();
                        let opts = self.settings().map(|s| s.share.clone()).unwrap_or_default();
                        this.child(render_share_sheet(
                            &self.share_sheet,
                            &opts,
                            self.theme(),
                            p,
                            move |ev, cx| {
                                entity.update(cx, |shell, cx| shell.handle_overlay_event(ev, cx));
                            },
                        ))
                    })
                    .when(self.shortcuts_open, |this| {
                        let entity = cx.entity().clone();
                        this.when_some(self.backend.as_ref(), |this, b| {
                            this.child(render_shortcuts_overlay(&b.settings, p, move |ev, cx| {
                                entity.update(cx, |shell, cx| shell.handle_overlay_event(ev, cx));
                            }))
                        })
                    })
                    .when(self.onboarding.open, |this| {
                        let entity = cx.entity().clone();
                        this.when_some(self.backend.as_ref(), |this, b| {
                            this.child(render_onboarding(
                                &self.onboarding,
                                &b.library,
                                &b.settings,
                                p,
                                move |ev, cx| {
                                    entity.update(cx, |shell, cx| shell.handle_overlay_event(ev, cx));
                                },
                            ))
                        })
                    })
                    .when(crate::updater::sheet_open(), |this| {
                        let entity = cx.entity().clone();
                        this.child(render_update_sheet(self.theme(), p, move |ev, cx| {
                            entity.update(cx, |shell, cx| shell.handle_overlay_event(ev, cx));
                        }))
                    })
                    .when(!self.toasts.is_empty(), |this| {
                        let entity = cx.entity().clone();
                        this.child(render_toast_stack(&self.toasts, p, move |ev, cx| {
                            entity.update(cx, |shell, cx| shell.handle_overlay_event(ev, cx));
                        }))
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
        let frame_start = Instant::now();
        let p = self.palette();

        // Schedule active benchmark probes (`BIBLE_RS_STARTUP_PROBE`, `BIBLE_RS_SCROLL_PROBE`,
        // `BIBLE_RS_SIDEBAR_PROBE`) with zero overhead during normal usage.
        if let Some(probe) = &mut self.startup_probe {
            probe.mark_frame_built();
            if self.backend.is_some() {
                let entity = cx.entity().clone();
                window.on_next_frame(move |_window, cx| {
                    let report =
                        entity.update(cx, |this, _| this.startup_probe.as_mut().and_then(|p| p.try_finish()));
                    if let Some(json) = report {
                        println!("{json}");
                        cx.quit();
                    }
                });
            }
        } else if self.scroll_probe.is_some() && self.backend.is_some() {
            self.reader.scroll_by(24.0);
            self.sync_scroll_position(cx);
            let ch = self.active_chapter.0;
            let done = self.scroll_probe.as_mut().and_then(|p| p.record_frame(frame_start, ch));
            if let Some(json) = done {
                println!("{json}");
                window.on_next_frame(|_, cx| cx.quit());
            } else {
                let entity = cx.entity().clone();
                window.on_next_frame(move |_window, cx| {
                    entity.update(cx, |_, cx| cx.notify());
                });
            }
        } else if self.sidebar_probe.is_some() && self.backend.is_some() {
            let now = Instant::now();
            let (toggle, delay) = self.sidebar_probe.as_mut().unwrap().begin(now);
            if toggle {
                self.sidebar_open = !self.sidebar_open;
            }
            let report = self.sidebar_probe.as_mut().unwrap().end(frame_start, 0);
            if let Some(json) = report {
                println!("{json}");
                cx.quit();
            } else {
                let entity = cx.entity().clone();
                let wait = delay.min(std::time::Duration::from_millis(16));
                cx.spawn(async move |_, cx| {
                    cx.background_executor().timer(wait).await;
                    entity.update(cx, |_, cx| cx.notify());
                })
                .detach();
            }
        }
        div()
            .id("bible-app-shell")
            .key_context(SHELL_KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_toggle_sidebar))
            .on_action(cx.listener(Self::on_toggle_presenter))
            .on_action(cx.listener(Self::on_toggle_projector_window))
            .on_action(cx.listener(Self::on_toggle_focus))
            .on_action(cx.listener(Self::on_open_settings))
            .on_action(cx.listener(Self::on_show_shortcuts))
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
            .on_action(cx.listener(|this, _: &actions::ClearHighlight, _, cx| this.apply_highlight(None, cx)))
            .on_action(cx.listener(Self::on_toggle_bookmark))
            .on_action(cx.listener(Self::on_clear_selection))
            .on_action(cx.listener(|this, _: &actions::CopySelected, _, cx| this.on_copy_selected(true, cx)))
            .on_action(
                cx.listener(|this, _: &actions::CopySelectedText, _, cx| this.on_copy_selected(false, cx)),
            )
            .on_action(
                cx.listener(|this, _: &actions::OpenReader, _, cx| this.on_open_page(Page::Reader, cx)),
            )
            .on_action(cx.listener(|this, _: &actions::OpenTranslations, _, cx| {
                this.on_open_page(Page::Translations, cx)
            }))
            .on_action(
                cx.listener(|this, _: &actions::OpenBookmarks, _, cx| this.on_open_page(Page::Bookmarks, cx)),
            )
            .on_action(
                cx.listener(|this, _: &actions::OpenHighlights, _, cx| {
                    this.on_open_page(Page::Highlights, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &actions::OpenNotes, _, cx| this.on_open_page(Page::Notes, cx)))
            .on_action(
                cx.listener(|this, _: &actions::OpenHistory, _, cx| this.on_open_page(Page::History, cx)),
            )
            .on_action(
                cx.listener(|this, _: &actions::OpenSermons, _, cx| this.on_open_page(Page::Sermons, cx)),
            )
            .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, window, cx| {
                this.handle_presenter_key_down(ev, window, cx);
            }))
            .flex()
            .flex_col()
            .size_full()
            .bg(p.paper)
            .text_color(p.ink)
            .map(|root| {
                let (pres_active, dual_screen) = {
                    let m = self.presenter_model.read(cx);
                    (m.presenter.active, m.presenter.projector_window)
                };
                if pres_active {
                    let entity = cx.entity().clone();
                    if dual_screen {
                        // Dual-screen mode: show Operator Desk in main window (titlebar + desk).
                        let titlebar = self.render_titlebar(cx);
                        let model = self.presenter_model.read(cx);
                        let body = self.backend.as_ref().map(|b| {
                            render_operator_desk(
                                model,
                                &self.presenter_jump_input,
                                &self.presenter_search_input,
                                cx,
                                &b.library,
                                &b.settings,
                                p,
                                move |ev, cx| {
                                    entity.update(cx, |shell, cx| shell.handle_presenter_event(ev, cx));
                                },
                            )
                        });
                        root.child(titlebar).when_some(body, |this, el| this.child(el))
                    } else {
                        // Single-screen distraction-free stage (full-bleed).
                        let model = self.presenter_model.read(cx);
                        root.child(render_stage_surface(model, false, true, p, move |ev, cx| {
                            entity.update(cx, |shell, cx| shell.handle_presenter_event(ev, cx));
                        }))
                    }
                } else {
                    root.when(!self.focus_mode, |this| this.child(self.render_titlebar(cx)))
                        .child(self.render_content(window, cx))
                }
            })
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

    {
        let tx = wake_tx.clone();
        crate::deep_link::set_wakeup(Arc::new(move || {
            let _ = tx.send(WakeEvent::DeepLink);
        }));
    }

    let app = application();
    app.on_open_urls(|urls| {
        for url in urls {
            crate::deep_link::open(&url);
        }
    });
    app.run(move |cx: &mut App| {
        if let Err(e) = theme::register_fonts(cx) {
            eprintln!("warning: failed to register bundled fonts: {e:#}");
        }
        text_input::register_keybindings(cx);
        actions::register_keybindings(cx);
        cx.on_action(|_: &actions::Quit, cx| cx.quit());
        cx.on_window_closed(|cx, _window_id| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        actions::set_app_menus(cx, MenuState::default());

        let bg_launch = std::env::var_os("BIBLE_RS_BACKGROUND").is_some();
        let bounds = Bounds::centered(None, size(px(1280.0), px(800.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(titlebar_options()),
            focus: !bg_launch,
            show: true,
            app_id: Some("hephzibah-bible".into()),
            window_min_size: Some(size(px(620.0), px(420.0))),
            ..Default::default()
        };

        let online_gen = online_gen.clone();
        let wake_tx_shell = wake_tx.clone();
        let wake_tx_updater = wake_tx.clone();
        let mut init_handle = Some(init_handle);
        let mut wake_rx = Some(wake_rx);

        cx.open_window(options, move |window, cx| {
            crate::trace(t0, "GPUI window ready");
            let shell = cx.new(|cx| {
                let mut s = BibleAppShell::new(None, online_gen.clone(), cx);
                s.wake_tx = Some(wake_tx_shell.clone());
                if let Some(mut sp) = crate::probe::StartupProbe::from_env(t0) {
                    sp.mark_window_ready();
                    s.startup_probe = Some(sp);
                }
                s.scroll_probe = crate::probe::ScrollProbe::from_env();
                s.sidebar_probe = crate::probe::SidebarProbe::from_env();
                s
            });
            if !bg_launch {
                let focus = shell.read(cx).focus_handle(cx);
                focus.focus(window, cx);
            }

            // Await background startup init off the UI thread and hand it off to `BibleAppShell`.
            if let Some(handle) = init_handle.take() {
                let shell_weak = shell.downgrade();
                cx.spawn(async move |cx| {
                    let init_res = cx
                        .background_spawn(async move {
                            handle.join().map_err(|_| anyhow::anyhow!("init thread panicked"))?
                        })
                        .await;
                    match init_res {
                        Ok(init) => {
                            crate::trace(t0, "GPUI background init applied");
                            let _ = shell_weak.update(cx, |shell, cx| shell.apply_init(init, cx));
                        }
                        Err(e) => {
                            eprintln!("error: background startup initialization failed: {e:#}");
                        }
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

        if !bg_launch {
            cx.activate(true);
        }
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
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos()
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
            shell.read_with(&vcx, |s, _| s
                .backend
                .as_ref()
                .unwrap()
                .study
                .note(vref)
                .map(|n| n.body.clone())),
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
        for page in
            [Page::Translations, Page::Bookmarks, Page::Highlights, Page::Notes, Page::History, Page::Sermons]
        {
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
            shell.read_with(&vcx, |s, _| s
                .backend
                .as_ref()
                .unwrap()
                .study
                .note(vref)
                .map(|n| n.body.clone())),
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

    #[gpui::test]
    async fn presenter_stage_operator_desk_voice_banners_and_guarded_exit(cx: &mut TestAppContext) {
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

        let john_3_16 = bible_core::VerseRef::new(BookId(42), 3, 16);
        shell.update(&mut vcx, |this, cx| {
            this.enter_presenter(john_3_16, false, cx);
        });
        vcx.run_until_parked();
        assert!(shell.read_with(&vcx, |s, cx| s.is_presenter_active(cx)));
        assert_eq!(shell.read_with(&vcx, |s, cx| s.presenter_model.read(cx).presenter.verse), john_3_16);

        // Step next, toggle blackout, cycle stage theme, pin main text, jump far, return to main.
        let ps_23_1 = bible_core::VerseRef::new(BookId::PSALMS, 23, 1);
        shell.update(&mut vcx, |this, cx| {
            this.handle_presenter_event(PresenterEvent::StepNext, cx);
            this.handle_presenter_event(PresenterEvent::ToggleBlackout, cx);
            this.handle_presenter_event(PresenterEvent::CycleStageTheme, cx);
            this.handle_presenter_event(PresenterEvent::PinMainText, cx);
            this.handle_presenter_event(PresenterEvent::JumpVerse(ps_23_1), cx);
        });
        vcx.run_until_parked();
        assert_eq!(shell.read_with(&vcx, |s, cx| s.presenter_model.read(cx).presenter.verse), ps_23_1);
        assert!(shell.read_with(&vcx, |s, cx| s.presenter_model.read(cx).presenter.blackout));

        shell.update(&mut vcx, |this, cx| {
            this.handle_presenter_event(PresenterEvent::ToggleBlackout, cx);
            this.handle_presenter_event(PresenterEvent::ReturnToMainText, cx);
        });
        assert_eq!(
            shell.read_with(&vcx, |s, cx| s.presenter_model.read(cx).presenter.verse),
            bible_core::VerseRef::new(BookId(42), 3, 17)
        );

        // Switch into Operator Desk dual-screen mode & switch right rail tabs.
        shell.update(&mut vcx, |this, cx| {
            this.handle_presenter_event(PresenterEvent::ToggleProjectorWindow, cx);
            this.handle_presenter_event(PresenterEvent::SetOperatorTab(OperatorTab::Chapter), cx);
        });
        vcx.run_until_parked();
        assert!(shell.read_with(&vcx, |s, cx| s.presenter_model.read(cx).presenter.projector_window));
        assert_eq!(
            shell.read_with(&vcx, |s, cx| s.presenter_model.read(cx).operator_tab),
            OperatorTab::Chapter
        );

        // Quick Jump non-reference falls back to Verify search rail cleanly.
        let jump_in = shell.read_with(&vcx, |s, _| s.presenter_jump_input.clone());
        jump_in.update_in(&mut vcx, |input, window, cx| {
            input.replace_text_in_range(None, "shepherd", window, cx);
            cx.emit(TextInputEvent::Submit("shepherd".into()));
        });
        assert_eq!(
            shell.read_with(&vcx, |s, cx| s.presenter_model.read(cx).operator_tab),
            OperatorTab::Verify
        );

        // Voice banner flows: PendingJump confirm -> QuickPicks pick -> AutoRecovery undo.
        let rom_8_28 = bible_core::VerseRef::new(BookId(44), 8, 28);
        shell.update(&mut vcx, |this, cx| {
            this.presenter_model.update(cx, |m, _| {
                m.presenter.voice_banner =
                    crate::presenter::VoiceBanner::PendingJump(crate::presenter::PendingJump {
                        vref: rom_8_28,
                        label: "Romans 8:28".into(),
                        reason: "Spoken reference",
                        heard: "Romans 8 28".into(),
                        translation: None,
                    });
            });
            this.handle_presenter_event(PresenterEvent::ConfirmPendingJump, cx);
        });
        assert_eq!(shell.read_with(&vcx, |s, cx| s.presenter_model.read(cx).presenter.verse), rom_8_28);

        let gen_1_1 = bible_core::VerseRef::new(BookId::GENESIS, 1, 1);
        shell.update(&mut vcx, |this, cx| {
            this.presenter_model.update(cx, |m, _| {
                m.presenter.voice_banner = crate::presenter::VoiceBanner::QuickPicks {
                    picks: vec![crate::presenter::VoiceSuggestion {
                        vref: gen_1_1,
                        label: "Genesis 1:1".into(),
                        snippet: "In the beginning".into(),
                        score: 0.9,
                        source: "Lexical",
                    }],
                    at: 1.0,
                };
            });
            this.handle_presenter_event(PresenterEvent::PickSuggestion(0), cx);
        });
        assert_eq!(shell.read_with(&vcx, |s, cx| s.presenter_model.read(cx).presenter.verse), gen_1_1);

        shell.update(&mut vcx, |this, cx| {
            this.presenter_model.update(cx, |m, _| {
                m.presenter.voice_banner =
                    crate::presenter::VoiceBanner::AutoRecovery(crate::presenter::AutoRecovery {
                        previous_verse: rom_8_28,
                        projected_label: "Genesis 1:1".into(),
                        alternates: Vec::new(),
                        expires_at: 999.0,
                    });
            });
            this.handle_presenter_event(PresenterEvent::UndoAutoRecovery, cx);
        });
        assert_eq!(shell.read_with(&vcx, |s, cx| s.presenter_model.read(cx).presenter.verse), rom_8_28);

        // Guarded exit opens confirmation modal while dual-screen projector is active.
        shell.update(&mut vcx, |this, cx| {
            this.handle_presenter_event(PresenterEvent::RequestExit, cx);
        });
        assert!(shell.read_with(&vcx, |s, cx| s.presenter_model.read(cx).presenter.confirm_exit_open));
        shell.update(&mut vcx, |this, cx| {
            this.handle_presenter_event(PresenterEvent::CancelExit, cx);
        });
        assert!(!shell.read_with(&vcx, |s, cx| s.presenter_model.read(cx).presenter.confirm_exit_open));
        assert!(shell.read_with(&vcx, |s, cx| s.is_presenter_active(cx)));

        shell.update(&mut vcx, |this, cx| {
            this.handle_presenter_event(PresenterEvent::ConfirmExit, cx);
        });
        vcx.run_until_parked();
        assert!(!shell.read_with(&vcx, |s, cx| s.is_presenter_active(cx)));
    }

    #[gpui::test]
    async fn sermons_page_title_edit_present_verse_and_guarded_delete(cx: &mut TestAppContext) {
        let init = test_init();
        let data_dir = init.library.data_dir().to_path_buf();
        let sermon_dir = crate::sermon::sermons_root(&data_dir).join("2026-12-14-010000");
        std::fs::create_dir_all(&sermon_dir).unwrap();
        let events = vec![crate::sermon::SermonEvent::Verse {
            at_secs: 12.0,
            reference: "Psalm 23:1".into(),
            translation: "KJV".into(),
            text: "The LORD is my shepherd; I shall not want.".into(),
        }];
        crate::sermon::write_exports(&sermon_dir, "transcript", "Sunday Service", &events).unwrap();
        crate::sermon::save_title(&sermon_dir, "Sunday Service").unwrap();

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

        shell.update(&mut vcx, |this, cx| {
            this.on_open_page(Page::Sermons, cx);
            this.handle_page_event(PageEvent::SelectSermon(sermon_dir.clone()), cx);
            this.handle_page_event(
                PageEvent::SaveSermonTitle(sermon_dir.clone(), "Shepherd Message".into()),
                cx,
            );
        });
        vcx.run_until_parked();
        assert_eq!(crate::sermon::load_title(&sermon_dir), "Shepherd Message");

        // Present directly from a detected sermon scripture reference.
        let ps_23_1 = bible_core::VerseRef::new(BookId::PSALMS, 23, 1);
        shell.update(&mut vcx, |this, cx| {
            this.handle_page_event(PageEvent::PresentVerse(ps_23_1), cx);
        });
        assert!(shell.read_with(&vcx, |s, cx| s.is_presenter_active(cx)));
        assert_eq!(shell.read_with(&vcx, |s, cx| s.presenter_model.read(cx).presenter.verse), ps_23_1);

        // Exit presenter and test two-step sermon delete confirmation.
        shell.update(&mut vcx, |this, cx| {
            this.handle_presenter_event(PresenterEvent::ConfirmExit, cx);
            this.handle_page_event(PageEvent::RequestDeleteSermon(sermon_dir.clone()), cx);
        });
        assert_eq!(
            shell.read_with(&vcx, |s, _| s.pages.confirm_delete_sermon.clone()),
            Some(sermon_dir.clone())
        );
        assert!(sermon_dir.exists());

        shell.update(&mut vcx, |this, cx| {
            this.handle_page_event(PageEvent::DeleteSermon(sermon_dir.clone()), cx);
        });
        assert!(!sermon_dir.exists());
    }

    #[gpui::test]
    async fn settings_all_seven_tabs_persist_and_update_app_live(cx: &mut TestAppContext) {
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

        // Open Settings and render all 7 tabs cleanly.
        for &(tab, _) in &crate::gpui_ui::settings::SETTINGS_TABS {
            shell.update(&mut vcx, |this, cx| {
                this.open_settings(tab, cx);
            });
            vcx.run_until_parked();
            assert!(shell.read_with(&vcx, |s, _| s.settings_ui.open));
            assert_eq!(shell.read_with(&vcx, |s, _| s.settings_ui.tab), tab);
        }

        // Exercise Reading, Appearance, Presentation, Shortcuts, and Data mutations.
        shell.update(&mut vcx, |this, cx| {
            this.handle_settings_event(SettingsEvent::SetFontSize(22.0), cx);
            this.handle_settings_event(SettingsEvent::SetMeasure(38.0), cx);
            this.handle_settings_event(SettingsEvent::SetAccent(crate::theme::Accent::Forest), cx);
            this.handle_settings_event(SettingsEvent::ToggleSidebarAttached, cx);
            this.handle_settings_event(SettingsEvent::ToggleReduceMotion, cx);
            this.handle_settings_event(
                SettingsEvent::SetPresenterStageTheme(crate::presenter::StageTheme::Dark),
                cx,
            );
            this.handle_settings_event(SettingsEvent::AssignShortcut("jump", "shift+cmd+J".into()), cx);
            this.handle_settings_event(SettingsEvent::ToggleExportInclude(3), cx);
            this.handle_settings_event(SettingsEvent::BackupNow, cx);
            this.handle_settings_event(SettingsEvent::Close, cx);
        });
        vcx.run_until_parked();

        assert!(!shell.read_with(&vcx, |s, _| s.settings_ui.open));
        assert_eq!(shell.read_with(&vcx, |s, _| s.settings().unwrap().typo.size), 22.0);
        assert_eq!(shell.read_with(&vcx, |s, _| s.settings().unwrap().typo.measure), 38.0);
        assert_eq!(shell.read_with(&vcx, |s, _| s.settings().unwrap().accent), crate::theme::Accent::Forest);
        assert!(shell.read_with(&vcx, |s, _| s.settings().unwrap().sidebar_attached));
        assert!(shell.read_with(&vcx, |s, _| s.settings().unwrap().reduce_motion));
        assert_eq!(
            shell.read_with(&vcx, |s, _| s.settings().unwrap().shortcuts.get("jump").cloned()),
            Some("shift+cmd+J".to_string())
        );
        assert!(shell.read_with(&vcx, |s, _| s.settings().unwrap().export_include[3]));
    }

    #[gpui::test]
    async fn onboarding_share_shortcuts_toasts_and_compact_620x420_layout(cx: &mut TestAppContext) {
        let init = test_init();
        let online_gen = crate::app::online_counter();

        // Compact minimum window size (620x420) audit across views & overlays.
        let compact_opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                point(px(0.0), px(0.0)),
                size(px(620.0), px(420.0)),
            ))),
            ..Default::default()
        };
        let window = cx
            .update(|cx| {
                theme::register_fonts(cx).unwrap();
                text_input::register_keybindings(cx);
                actions::register_keybindings(cx);
                actions::set_app_menus(cx, MenuState::default());
                cx.open_window(compact_opts, |window, cx| {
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

        // 1. Onboarding 3-step completion sets `onboarded = true`.
        shell.update(&mut vcx, |this, cx| {
            this.onboarding.open_first_launch();
            this.handle_overlay_event(OverlayEvent::OnboardingStep(1), cx);
            this.handle_overlay_event(OverlayEvent::OnboardingSetTheme(Theme::Sepia), cx);
            this.handle_overlay_event(OverlayEvent::OnboardingStep(2), cx);
            this.handle_overlay_event(OverlayEvent::OnboardingSetTranslation("web".into()), cx);
        });
        vcx.run_until_parked();
        shell.update(&mut vcx, |this, cx| {
            this.handle_overlay_event(OverlayEvent::OnboardingFinish, cx);
        });
        vcx.run_until_parked();
        assert!(!shell.read_with(&vcx, |s, _| s.onboarding.open));
        assert!(shell.read_with(&vcx, |s, _| s.settings().unwrap().onboarded));
        assert_eq!(shell.read_with(&vcx, |s, _| s.theme()), Theme::Sepia);

        // 2. Share Verse Image sheet renders & updates style/shape/copy format.
        let ps_23_1 = bible_core::VerseRef::new(BookId::PSALMS, 23, 1);
        shell.update(&mut vcx, |this, cx| {
            this.open_share_sheet_for(ps_23_1, cx);
            this.handle_overlay_event(OverlayEvent::ShareSetStyle(crate::share_sheet::CardStyle::Night), cx);
            this.handle_overlay_event(OverlayEvent::ShareSetShape(crate::share_sheet::Shape::Square), cx);
            this.handle_overlay_event(OverlayEvent::ShareCopyText, cx);
        });
        vcx.run_until_parked();
        assert!(shell.read_with(&vcx, |s, _| s.share_sheet.open));
        assert!(!shell.read_with(&vcx, |s, _| s.toasts.is_empty()));
        shell.update(&mut vcx, |this, cx| {
            this.handle_overlay_event(OverlayEvent::ShareClose, cx);
        });

        // 3. Shortcuts overlay opens & transitions cleanly into Settings › Shortcuts.
        shell.update_in(&mut vcx, |this, window, cx| {
            this.on_show_shortcuts(&actions::ShowShortcuts, window, cx);
        });
        vcx.run_until_parked();
        assert!(shell.read_with(&vcx, |s, _| s.shortcuts_open));
        shell.update(&mut vcx, |this, cx| {
            this.handle_overlay_event(OverlayEvent::ShortcutsOpenSettings, cx);
        });
        vcx.run_until_parked();
        assert!(!shell.read_with(&vcx, |s, _| s.shortcuts_open));
        assert!(shell.read_with(&vcx, |s, _| s.settings_ui.open));
        assert_eq!(shell.read_with(&vcx, |s, _| s.settings_ui.tab), crate::actions::SettingsTab::Shortcuts);

        // 4. Compact 620x420 layout smoke audit across Sidebar, Study pages & Operator Desk.
        shell.update(&mut vcx, |this, cx| {
            this.handle_settings_event(SettingsEvent::Close, cx);
            this.sidebar_open = true;
            this.on_open_page(Page::Translations, cx);
        });
        vcx.run_until_parked();
        shell.update(&mut vcx, |this, cx| {
            this.enter_presenter(ps_23_1, true, cx);
        });
        vcx.run_until_parked();
        shell.update(&mut vcx, |this, cx| {
            this.handle_presenter_event(PresenterEvent::ConfirmExit, cx);
        });
        vcx.run_until_parked();
        assert!(!shell.read_with(&vcx, |s, cx| s.is_presenter_active(cx)));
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
