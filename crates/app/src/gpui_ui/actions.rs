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

/// Registers default global and shell keybindings for the GPUI frontend.
pub fn register_keybindings(cx: &mut App) {
    let mac = cfg!(target_os = "macos");
    let ctx = Some(SHELL_KEY_CONTEXT);
    cx.bind_keys([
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
        KeyBinding::new("j", ScrollDown, ctx),
        KeyBinding::new("down", ScrollDown, ctx),
        KeyBinding::new("k", ScrollUp, ctx),
        KeyBinding::new("up", ScrollUp, ctx),
        KeyBinding::new("pagedown", PageDown, ctx),
        KeyBinding::new("space", PageDown, ctx),
        KeyBinding::new("pageup", PageUp, ctx),
        KeyBinding::new("shift-space", PageUp, ctx),
        KeyBinding::new("[", PrevChapter, ctx),
        KeyBinding::new("]", NextChapter, ctx),
        KeyBinding::new(if mac { "cmd-[" } else { "alt-left" }, NavBack, ctx),
        KeyBinding::new(if mac { "cmd-]" } else { "alt-right" }, NavForward, ctx),
        KeyBinding::new(if mac { "cmd-/" } else { "ctrl-/" }, ShowShortcuts, ctx),
        KeyBinding::new("shift-t", CycleTheme, ctx),
        KeyBinding::new("1", HighlightYellow, ctx),
        KeyBinding::new("2", HighlightGreen, ctx),
        KeyBinding::new("3", HighlightBlue, ctx),
        KeyBinding::new("4", HighlightPink, ctx),
        KeyBinding::new("5", HighlightPurple, ctx),
        KeyBinding::new("6", HighlightOrange, ctx),
        KeyBinding::new("0", ClearHighlight, ctx),
        KeyBinding::new("b", ToggleBookmark, ctx),
        KeyBinding::new("escape", ClearSelection, ctx),
        KeyBinding::new(if mac { "cmd-c" } else { "ctrl-c" }, CopySelected, ctx),
        KeyBinding::new(if mac { "cmd-shift-c" } else { "ctrl-shift-c" }, CopySelectedText, ctx),
    ]);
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
