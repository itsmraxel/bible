//! GPUI `actions!`, default keybindings, and native application menus (`cx.set_menus`).
//!
//! Replaces `muda`, `macos_menu.rs`, `windows_menu.rs`, and `native_menu.rs` with GPUI's
//! built-in action dispatch and OS menu bar integration.

use gpui::{App, KeyBinding, Menu, MenuItem, SystemMenuType, actions};

use crate::pages::Page;
use crate::reader::layout::Mode;
use crate::theme::Theme;

/// Key-context name for the root Hephzibah Bible GPUI window.
pub const SHELL_KEY_CONTEXT: &str = "BibleShell";
/// Context predicate for bare unmodified reader shortcuts so typing in any `TextInput`
/// (search, notes, command palette, presenter jump/search) is never intercepted.
pub const READER_KEY_CONTEXT: &str = "BibleShell && !BibleTextInput";

actions!(
    hephzibah_bible,
    [
        Quit,
        ToggleSidebar,
        OpenPalette,
        FocusSearch,
        OpenSettings,
        ToggleParallel,
        TogglePresenter,
        ToggleProjectorWindow,
        ToggleFocus,
        CycleTheme,
        SetThemeLight,
        SetThemeSepia,
        SetThemeDark,
        FontIncrease,
        FontDecrease,
        FontReset,
        ToggleTextFormat,
        ToggleMode,
        ToggleRedLetters,
        ScrollDown,
        ScrollUp,
        PageDown,
        PageUp,
        PrevChapter,
        NextChapter,
        NavBack,
        NavForward,
        HighlightYellow,
        HighlightGreen,
        HighlightBlue,
        HighlightPink,
        HighlightPurple,
        HighlightOrange,
        ClearHighlight,
        ToggleBookmark,
        ClearSelection,
        SelectNextVerse,
        SelectPrevVerse,
        CopySelected,
        CopySelectedText,
        ShowShortcuts,
        CheckForUpdates,
        OpenReader,
        OpenTranslations,
        OpenBookmarks,
        OpenHighlights,
        OpenNotes,
        OpenHistory,
        OpenSermons,
    ]
);

/// Snapshot of shell state used to keep native OS menu checkmarks synchronized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MenuState {
    pub theme: Theme,
    pub mode: Mode,
    pub sidebar_open: bool,
    pub parallel_on: bool,
    pub focus_mode: bool,
    pub red_letters: bool,
    pub page: Page,
}

impl Default for MenuState {
    fn default() -> Self {
        Self {
            theme: Theme::Light,
            mode: Mode::Paragraph,
            sidebar_open: false,
            parallel_on: false,
            focus_mode: false,
            red_letters: true,
            page: Page::Reader,
        }
    }
}

/// Registers default global and shell keybindings (plus any user-customized shortcut overrides)
/// for the GPUI frontend.
pub fn register_keybindings(cx: &mut App) {
    register_keybindings_with_overrides(cx, &std::collections::BTreeMap::new());
}

/// Registers GPUI keybindings, layering any persisted custom chords from `Settings::shortcuts`.
pub fn register_keybindings_with_overrides(
    cx: &mut App,
    overrides: &std::collections::BTreeMap<String, String>,
) {
    let mac = cfg!(target_os = "macos");
    let ctx = Some(SHELL_KEY_CONTEXT);
    let reader_ctx = Some(READER_KEY_CONTEXT);
    let mut bindings = vec![
        KeyBinding::new(if mac { "cmd-q" } else { "ctrl-q" }, Quit, None),
        KeyBinding::new(if mac { "cmd-," } else { "ctrl-," }, OpenSettings, None),
        KeyBinding::new(if mac { "cmd-k" } else { "ctrl-k" }, OpenPalette, ctx),
        KeyBinding::new(if mac { "cmd-f" } else { "ctrl-f" }, FocusSearch, ctx),
        KeyBinding::new(if mac { "cmd-\\" } else { "ctrl-\\" }, ToggleSidebar, ctx),
        KeyBinding::new(if mac { "cmd-shift-p" } else { "ctrl-shift-p" }, ToggleParallel, ctx),
        KeyBinding::new(if mac { "cmd-shift-f" } else { "ctrl-shift-f" }, ToggleFocus, ctx),
        KeyBinding::new(if mac { "cmd-p" } else { "ctrl-p" }, TogglePresenter, ctx),
        KeyBinding::new(if mac { "cmd-=" } else { "ctrl-=" }, FontIncrease, ctx),
        KeyBinding::new(if mac { "cmd--" } else { "ctrl--" }, FontDecrease, ctx),
        KeyBinding::new(if mac { "cmd-0" } else { "ctrl-0" }, FontReset, ctx),
        KeyBinding::new(if mac { "cmd-t" } else { "ctrl-t" }, ToggleTextFormat, ctx),
        KeyBinding::new(if mac { "cmd-shift-l" } else { "ctrl-shift-l" }, CycleTheme, ctx),
        KeyBinding::new(if mac { "cmd-d" } else { "ctrl-d" }, ToggleBookmark, ctx),
        KeyBinding::new("j", ScrollDown, reader_ctx),
        KeyBinding::new("down", ScrollDown, reader_ctx),
        KeyBinding::new("k", ScrollUp, reader_ctx),
        KeyBinding::new("up", ScrollUp, reader_ctx),
        KeyBinding::new("pagedown", PageDown, reader_ctx),
        KeyBinding::new("space", PageDown, reader_ctx),
        KeyBinding::new("pageup", PageUp, reader_ctx),
        KeyBinding::new("shift-space", PageUp, reader_ctx),
        KeyBinding::new("[", PrevChapter, reader_ctx),
        KeyBinding::new("left", PrevChapter, reader_ctx),
        KeyBinding::new("]", NextChapter, reader_ctx),
        KeyBinding::new("right", NextChapter, reader_ctx),
        KeyBinding::new(if mac { "cmd-[" } else { "alt-left" }, NavBack, ctx),
        KeyBinding::new(if mac { "cmd-]" } else { "alt-right" }, NavForward, ctx),
        KeyBinding::new(if mac { "cmd-/" } else { "ctrl-/" }, ShowShortcuts, ctx),
        KeyBinding::new("1", HighlightYellow, reader_ctx),
        KeyBinding::new("2", HighlightGreen, reader_ctx),
        KeyBinding::new("3", HighlightBlue, reader_ctx),
        KeyBinding::new("4", HighlightPink, reader_ctx),
        KeyBinding::new("5", HighlightPurple, reader_ctx),
        KeyBinding::new("6", HighlightOrange, reader_ctx),
        KeyBinding::new("0", ClearHighlight, reader_ctx),
        KeyBinding::new("b", ToggleBookmark, reader_ctx),
        KeyBinding::new("escape", ClearSelection, ctx),
        KeyBinding::new(if mac { "cmd-c" } else { "ctrl-c" }, CopySelected, reader_ctx),
        KeyBinding::new(if mac { "cmd-shift-c" } else { "ctrl-shift-c" }, CopySelectedText, reader_ctx),
    ];

    if !overrides.is_empty() {
        let shell_pred =
            gpui::KeyBindingContextPredicate::parse(SHELL_KEY_CONTEXT).ok().map(std::rc::Rc::new);
        let reader_pred =
            gpui::KeyBindingContextPredicate::parse(READER_KEY_CONTEXT).ok().map(std::rc::Rc::new);
        type MappedBinding = (Box<dyn gpui::Action>, Option<std::rc::Rc<gpui::KeyBindingContextPredicate>>);
        for (chord, action) in crate::keymap::bindings(overrides) {
            let spec = chord.to_gpui_keystroke();
            let pred =
                if chord.cmd || chord.ctrl || chord.alt { shell_pred.clone() } else { reader_pred.clone() };
            let mapped: Option<MappedBinding> = match action {
                crate::actions::Action::OpenPalette => Some((Box::new(OpenPalette), pred)),
                crate::actions::Action::OpenSearch(_) => Some((Box::new(FocusSearch), pred)),
                crate::actions::Action::ToggleSidebar => Some((Box::new(ToggleSidebar), pred)),
                crate::actions::Action::OpenSettings(_) => Some((Box::new(OpenSettings), None)),
                crate::actions::Action::ToggleParallel => Some((Box::new(ToggleParallel), pred)),
                crate::actions::Action::ToggleFocus => Some((Box::new(ToggleFocus), pred)),
                crate::actions::Action::TogglePresenter => Some((Box::new(TogglePresenter), pred)),
                crate::actions::Action::ToggleProjectorWindow => {
                    Some((Box::new(ToggleProjectorWindow), pred))
                }
                crate::actions::Action::TextFormat => Some((Box::new(ToggleTextFormat), pred)),
                crate::actions::Action::CycleTheme => Some((Box::new(CycleTheme), pred)),
                crate::actions::Action::FontSize(d) if d > 0.0 => Some((Box::new(FontIncrease), pred)),
                crate::actions::Action::FontSize(d) if d < 0.0 => Some((Box::new(FontDecrease), pred)),
                crate::actions::Action::FontReset => Some((Box::new(FontReset), pred)),
                crate::actions::Action::ToggleMode => Some((Box::new(ToggleMode), pred)),
                crate::actions::Action::ToggleRedLetters => Some((Box::new(ToggleRedLetters), pred)),
                crate::actions::Action::PrevChapter => Some((Box::new(PrevChapter), pred)),
                crate::actions::Action::NextChapter => Some((Box::new(NextChapter), pred)),
                crate::actions::Action::Back => Some((Box::new(NavBack), pred)),
                crate::actions::Action::Forward => Some((Box::new(NavForward), pred)),
                crate::actions::Action::ToggleBookmark => Some((Box::new(ToggleBookmark), pred)),
                crate::actions::Action::ShowShortcuts => Some((Box::new(ShowShortcuts), pred)),
                crate::actions::Action::Quit => Some((Box::new(Quit), None)),
                _ => None,
            };
            if let Some((boxed, predicate)) = mapped
                && let Ok(kb) = KeyBinding::load(&spec, boxed, predicate, false, None, cx)
            {
                bindings.push(kb);
            }
        }
    }

    cx.bind_keys(bindings);
}

/// Installs or updates the native OS application menu bar via `cx.set_menus(...)`.
pub fn set_app_menus(cx: &mut App, state: MenuState) {
    cx.set_menus([
        Menu::new(crate::platform::APP_NAME).items([
            MenuItem::action("Check for Updates…", CheckForUpdates),
            MenuItem::separator(),
            MenuItem::action("Settings…", OpenSettings),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action(format!("Quit {}", crate::platform::APP_NAME), Quit),
        ]),
        Menu::new("Navigate").items([
            MenuItem::action("Command Palette…", OpenPalette),
            MenuItem::action("Search Scripture…", FocusSearch),
            MenuItem::separator(),
            MenuItem::action("Back", NavBack),
            MenuItem::action("Forward", NavForward),
            MenuItem::separator(),
            MenuItem::action("Previous Chapter", PrevChapter),
            MenuItem::action("Next Chapter", NextChapter),
        ]),
        Menu::new("View").items([
            MenuItem::action("Sidebar", ToggleSidebar).checked(state.sidebar_open),
            MenuItem::action("Parallel Translations", ToggleParallel).checked(state.parallel_on),
            MenuItem::action("Focus Mode", ToggleFocus).checked(state.focus_mode),
            MenuItem::separator(),
            MenuItem::submenu(Menu::new("Theme").items([
                MenuItem::action("Light", SetThemeLight).checked(state.theme == Theme::Light),
                MenuItem::action("Sepia", SetThemeSepia).checked(state.theme == Theme::Sepia),
                MenuItem::action("Dark", SetThemeDark).checked(state.theme == Theme::Dark),
            ])),
            MenuItem::action("Verse per Line", ToggleMode).checked(state.mode == Mode::VersePerLine),
            MenuItem::action("Red Letters", ToggleRedLetters).checked(state.red_letters),
            MenuItem::separator(),
            MenuItem::action("Larger Text", FontIncrease),
            MenuItem::action("Smaller Text", FontDecrease),
            MenuItem::action("Actual Size", FontReset),
            MenuItem::action("Text & Layout…", ToggleTextFormat),
        ]),
        Menu::new("Study").items([
            MenuItem::action("Reader", OpenReader).checked(state.page == Page::Reader),
            MenuItem::separator(),
            MenuItem::action("Translations", OpenTranslations).checked(state.page == Page::Translations),
            MenuItem::action("Bookmarks", OpenBookmarks).checked(state.page == Page::Bookmarks),
            MenuItem::action("Highlights", OpenHighlights).checked(state.page == Page::Highlights),
            MenuItem::action("Notes", OpenNotes).checked(state.page == Page::Notes),
            MenuItem::action("History", OpenHistory).checked(state.page == Page::History),
            MenuItem::action("Sermons", OpenSermons).checked(state.page == Page::Sermons),
        ]),
        Menu::new("Present").items([
            MenuItem::action("Presentation Mode", TogglePresenter),
            MenuItem::action("Projector Window", ToggleProjectorWindow),
        ]),
        Menu::new("Help").items([MenuItem::action("Keyboard Shortcuts", ShowShortcuts)]),
    ]);
}
