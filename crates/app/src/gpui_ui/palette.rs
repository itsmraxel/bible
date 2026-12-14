//! Modal `⌘K` Command & Passage Jump Palette in GPUI.
//!
//! Combines instant scripture reference parsing (`bible_core::reference`), recent navigation
//! history, application commands, and live SIMD scripture search fallback with full keyboard
//! navigation (`Up` / `Down` / `Enter` / `Esc`).

use std::rc::Rc;

use bible_core::books::{ChapterIdx, VerseRef};
use bible_core::library::Library;
use bible_core::search::{self, Scope};
use gpui::{
    App, Context, Entity, FontWeight, IntoElement, MouseButton, SharedString, Window, div, prelude::*, px,
};

use crate::app::{History, Settings};
use crate::gpui_ui::primitives::{Badge, Divider, Keycap};
use crate::gpui_ui::text_input::{TextInput, TextInputEvent};
use crate::gpui_ui::theme::{self, Palette, Theme, radius, size, space, text};
use crate::pages::Page;

/// Action executed when a palette row is chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteAction {
    Jump(ChapterIdx, u8),
    SetTheme(Theme),
    ToggleSidebar,
    ToggleParallel,
    ToggleTextFormat,
    ToggleMode,
    ToggleRedLetters,
    TogglePresenter,
    OpenPage(Page),
    OpenSettings,
    ShowShortcuts,
    CheckForUpdates,
    MoveUp,
    MoveDown,
    Close,
}

/// One row displayed in the `⌘K` palette.
#[derive(Debug, Clone)]
pub struct PaletteItem {
    pub title: SharedString,
    pub subtitle: Option<SharedString>,
    pub badge: &'static str,
    pub action: PaletteAction,
}

/// Live state for the modal `⌘K` Command/Jump Palette.
pub struct PaletteState {
    pub open: bool,
    pub query_input: Entity<TextInput>,
    pub selected: usize,
}

impl PaletteState {
    pub fn new(theme: Theme, cx: &mut App) -> Self {
        let query_input = cx.new(|cx| TextInput::new("Jump to passage, search, or run command…", theme, cx));
        Self { open: false, query_input, selected: 0 }
    }

    pub fn set_theme(&self, theme: Theme, cx: &mut App) {
        self.query_input.update(cx, |i, cx| i.set_theme(theme, cx));
    }

    pub fn open(&mut self, window: &mut Window, cx: &mut App) {
        self.open = true;
        self.selected = 0;
        self.query_input.update(cx, |i, cx| {
            i.set_value("", cx);
            i.focus(window, cx);
        });
    }

    pub fn close(&mut self) {
        self.open = false;
        self.selected = 0;
    }

    pub fn subscribe<V: 'static>(
        &self,
        cx: &mut Context<V>,
        handler: impl Fn(&mut V, &TextInputEvent, &mut Context<V>) + 'static,
    ) -> gpui::Subscription {
        cx.subscribe(&self.query_input, move |this, _, ev, cx| handler(this, ev, cx))
    }

    /// Computes ranked palette items for the current query.
    pub fn items(query: &str, library: &Library, history: &History, settings: &Settings) -> Vec<PaletteItem> {
        let trimmed = query.trim();
        let lower = trimmed.to_lowercase();
        let mut out = Vec::new();

        // 1. Instant scripture reference jump.
        // Only treat queries with an explicit chapter/verse number (e.g. `John 3`, `Ps 23:1`) as
        // instant reference jumps so ordinary words like `dark`, `love`, or `hope` don't fuzzy-match
        // book names (Mark 1 / Luke 1 / Hosea 1) and block commands or verse search.
        let has_digit = trimmed.bytes().any(|b| b.is_ascii_digit());
        let parsed_ref =
            if !trimmed.is_empty() && has_digit { bible_core::reference::parse(trimmed) } else { None };
        if let Some(r) = parsed_ref
            && let Some(ch) = ChapterIdx::new(r.book, r.chapter)
        {
            let v = r.verse.unwrap_or(1);
            out.push(PaletteItem {
                title: format!("Go to {}", r.display()).into(),
                subtitle: Some("Press Enter to jump immediately".into()),
                badge: "Jump",
                action: PaletteAction::Jump(ch, v),
            });
        }

        // 2. Recent history passages when query is empty.
        if trimmed.is_empty() {
            for &(ch, v) in history.recent().take(4) {
                let label = if v > 1 {
                    format!("{} {}:{}", ch.book().ref_name(), ch.chapter(), v)
                } else {
                    format!("{} {}", ch.book().ref_name(), ch.chapter())
                };
                out.push(PaletteItem {
                    title: label.into(),
                    subtitle: Some("Recent passage".into()),
                    badge: "Recent",
                    action: PaletteAction::Jump(ch, v),
                });
            }
        }

        // 3. Built-in commands filtered by query substring.
        let commands: [(&str, &str, PaletteAction); 17] = [
            ("Toggle Sidebar", "Show or hide navigation panel", PaletteAction::ToggleSidebar),
            (
                "Toggle Parallel Translations",
                "Compare translations side by side",
                PaletteAction::ToggleParallel,
            ),
            ("Text & Layout", "Adjust font size, spacing, and reading mode", PaletteAction::ToggleTextFormat),
            (
                "Toggle Verse per Line",
                "Switch between paragraph and verse-per-line",
                PaletteAction::ToggleMode,
            ),
            ("Toggle Red Letters", "Highlight words of Christ", PaletteAction::ToggleRedLetters),
            ("Theme: Light", "Switch to Light reading theme", PaletteAction::SetTheme(Theme::Light)),
            ("Theme: Sepia", "Switch to warm Sepia paper theme", PaletteAction::SetTheme(Theme::Sepia)),
            ("Theme: Dark", "Switch to Dark reading theme", PaletteAction::SetTheme(Theme::Dark)),
            ("Presentation Mode", "Launch distraction-free projection stage", PaletteAction::TogglePresenter),
            (
                "Open Settings",
                "Configure reading, appearance, translations, STT & backups",
                PaletteAction::OpenSettings,
            ),
            ("Keyboard Shortcuts", "View and customize keyboard shortcuts", PaletteAction::ShowShortcuts),
            (
                "Translations Library",
                "Manage bundled, imported, and online editions",
                PaletteAction::OpenPage(Page::Translations),
            ),
            ("Bookmarks", "Browse saved verse bookmarks", PaletteAction::OpenPage(Page::Bookmarks)),
            (
                "Highlights",
                "Browse highlighted passages by colour",
                PaletteAction::OpenPage(Page::Highlights),
            ),
            ("Notes", "Open study notes workspace", PaletteAction::OpenPage(Page::Notes)),
            ("Reading History", "Review recent reading sessions", PaletteAction::OpenPage(Page::History)),
            ("Sermons", "Browse recorded sermons and transcripts", PaletteAction::OpenPage(Page::Sermons)),
        ];
        for (title, sub, action) in commands {
            if lower.is_empty()
                || title.to_lowercase().contains(&lower)
                || sub.to_lowercase().contains(&lower)
            {
                out.push(PaletteItem {
                    title: title.into(),
                    subtitle: Some(sub.into()),
                    badge: "Command",
                    action,
                });
            }
        }

        // 4. Live SIMD verse search fallback for non-reference queries >= 2 chars.
        if trimmed.len() >= 2
            && parsed_ref.is_none()
            && let Ok(trans) =
                library.load(&settings.translation).or_else(|_| library.load(bible_core::bundled::DEFAULT_ID))
        {
            let res = search::run(&trans, trimmed, Scope::All, settings.whole_words);
            for &vi in res.verses.iter().take(6) {
                if let Some(vv) = trans.verse_view(vi) {
                    let vref = VerseRef::new(vv.chapter.book(), vv.chapter.chapter(), vv.number);
                    let snippet: String = vv.text.chars().take(90).collect();
                    out.push(PaletteItem {
                        title: format!("{} {}:{}", trans.meta.ref_name(vref.book), vref.chapter, vref.verse)
                            .into(),
                        subtitle: Some(snippet.into()),
                        badge: "Verse",
                        action: PaletteAction::Jump(vv.chapter, vv.number),
                    });
                }
            }
        }

        out
    }

    /// Renders the modal palette scrim and centered card.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &self,
        cx: &App,
        library: &Library,
        history: &History,
        settings: &Settings,
        palette: &'static Palette,
        on_action: impl Fn(PaletteAction, &mut App) + 'static,
    ) -> impl IntoElement {
        let query = self.query_input.read(cx).value().to_string();
        let items = Self::items(&query, library, history, settings);
        let selected = if items.is_empty() { 0 } else { self.selected.min(items.len() - 1) };
        let is_dark = settings.theme.is_dark();
        let cb = Rc::new(on_action);
        let cb_scrim = cb.clone();
        let cb_keys = cb.clone();

        div()
            .id("command-palette-scrim")
            .absolute()
            .inset_0()
            .bg(palette.scrim)
            .flex()
            .flex_col()
            .items_center()
            .pt(px(88.0))
            .px(px(space::S4))
            .occlude()
            .on_mouse_down(MouseButton::Left, move |_, _, cx| cb_scrim(PaletteAction::Close, cx))
            .child(
                div()
                    .id("command-palette-card")
                    .w_full()
                    .max_w(px(size::PALETTE))
                    .max_h(px(460.0))
                    .rounded(px(radius::LG))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .shadow(palette.shadows.modal.to_vec())
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_key_down(move |ev: &gpui::KeyDownEvent, _, cx| match ev.keystroke.key.as_str() {
                        "up" => {
                            cx.stop_propagation();
                            cb_keys(PaletteAction::MoveUp, cx);
                        }
                        "down" => {
                            cx.stop_propagation();
                            cb_keys(PaletteAction::MoveDown, cx);
                        }
                        _ => {}
                    })
                    .child(div().p(px(space::S3)).child(self.query_input.clone()))
                    .child(Divider::horizontal(palette))
                    .child(
                        div()
                            .id("palette-items")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .p(px(space::S2))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .when(items.is_empty(), |this| {
                                this.child(
                                    div()
                                        .p(px(space::S4))
                                        .font_family(theme::UI_FONT)
                                        .text_size(px(text::UI.size))
                                        .text_color(palette.ink_3)
                                        .child("No matching passages or commands."),
                                )
                            })
                            .children(items.into_iter().enumerate().map(|(i, item)| {
                                let cb_row = cb.clone();
                                let action = item.action.clone();
                                let active = i == selected;
                                div()
                                    .id(SharedString::from(format!("pal-row-{i}")))
                                    .px(px(space::S3))
                                    .py(px(space::S2))
                                    .rounded(px(radius::SM))
                                    .cursor_pointer()
                                    .bg(if active { palette.accent_soft } else { gpui::transparent_black() })
                                    .hover(
                                        move |s| if active { s } else { s.bg(palette.hover_wash(is_dark)) },
                                    )
                                    .on_click(move |_, _, cx| cb_row(action.clone(), cx))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(space::S3))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .font_family(theme::UI_FONT)
                                                    .text_size(px(text::UI_STRONG.size))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(if active {
                                                        palette.accent
                                                    } else {
                                                        palette.ink
                                                    })
                                                    .child(item.title),
                                            )
                                            .when_some(item.subtitle, |this, sub| {
                                                this.child(
                                                    div()
                                                        .font_family(theme::UI_FONT)
                                                        .text_size(px(text::SMALL.size))
                                                        .text_color(palette.ink_2)
                                                        .child(sub),
                                                )
                                            }),
                                    )
                                    .child(Badge::subtle(item.badge, palette))
                            })),
                    )
                    .child(Divider::horizontal(palette))
                    .child(
                        div()
                            .px(px(space::S3))
                            .py(px(space::S2))
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(space::S2))
                                    .child(Keycap::new("↑↓", palette))
                                    .child(
                                        div()
                                            .font_family(theme::UI_FONT)
                                            .text_size(px(text::CAPTION.size))
                                            .text_color(palette.ink_3)
                                            .child("Navigate"),
                                    )
                                    .child(Keycap::new("↵", palette))
                                    .child(
                                        div()
                                            .font_family(theme::UI_FONT)
                                            .text_size(px(text::CAPTION.size))
                                            .text_color(palette.ink_3)
                                            .child("Open"),
                                    )
                                    .child(Keycap::new("Esc", palette))
                                    .child(
                                        div()
                                            .font_family(theme::UI_FONT)
                                            .text_size(px(text::CAPTION.size))
                                            .text_color(palette.ink_3)
                                            .child("Dismiss"),
                                    ),
                            )
                            .child(
                                div()
                                    .font_family(theme::UI_FONT)
                                    .text_size(px(text::CAPTION.size))
                                    .text_color(palette.ink_3)
                                    .child("Try \"Rom 8:28\", \"Dark\", or a keyword"),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn palette_parses_references_commands_and_search_fallback() {
        let dir = std::env::temp_dir().join(format!(
            "hephzibah-palette-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let library = Library::open(&dir, Arc::new(|| {}));
        let history = History::default();
        let settings = Settings::default();

        let jump_items = PaletteState::items("John 3:16", &library, &history, &settings);
        assert!(matches!(
            jump_items.first().map(|i| &i.action),
            Some(PaletteAction::Jump(ch, 16)) if ch.book().info().name == "John" && ch.chapter() == 3
        ));

        let cmd_items = PaletteState::items("Sepia", &library, &history, &settings);
        assert!(cmd_items.iter().any(|i| i.action == PaletteAction::SetTheme(Theme::Sepia)));

        let search_items = PaletteState::items("shepherd", &library, &history, &settings);
        assert!(search_items.iter().any(|i| i.badge == "Verse"));
    }
}
