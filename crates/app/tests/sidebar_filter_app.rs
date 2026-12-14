//! Escape closes/clears the running GPUI app's sidebar book filter before clearing the reader's
//! selected verse.

use std::sync::Arc;

use bible_core::books::{BookId, ChapterIdx, VerseRef};
use gpui::{
    AppContext, Bounds, EntityInputHandler, Focusable, TestAppContext, VisualTestContext, WindowBounds,
    WindowOptions, px, size,
};
use hephzibah_bible::app::{initialize, online_counter};
use hephzibah_bible::gpui_ui::actions::{self, MenuState};
use hephzibah_bible::gpui_ui::shell::BibleAppShell;
use hephzibah_bible::gpui_ui::{text_input, theme};

const JOHN: BookId = BookId(42);

#[gpui::test]
async fn escape_clears_sidebar_filter_before_clearing_selected_verse(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("bible-rs-gpui-sidebar-filter-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let mut init = initialize(dir.clone(), Arc::new(|| {})).expect("initialize test data");
    init.settings.onboarded = true;
    init.settings.translation = "kjv".into();
    init.settings.sidebar_open = true;
    init.settings.chapter = ChapterIdx::new(JOHN, 1).unwrap().0;
    let online_gen = online_counter();

    let window = cx
        .update(|cx| {
            theme::register_fonts(cx).unwrap();
            text_input::register_keybindings(cx);
            actions::register_keybindings(cx);
            actions::set_app_menus(cx, MenuState::default());
            let opts = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1280.0), px(900.0)),
                    cx,
                ))),
                ..Default::default()
            };
            cx.open_window(opts, |_w, cx| cx.new(|cx| BibleAppShell::new(Some(init), online_gen, cx)))
        })
        .await
        .unwrap();

    let mut vcx = VisualTestContext::from_window(window.into(), cx);
    let shell = window.root(&mut vcx).unwrap();

    // Select John 1:1 in the reader.
    let v1 = VerseRef::new(JOHN, 1, 1);
    shell.update(&mut vcx, |s, _| s.reader_mut().select_verse_click(v1, false));
    assert_eq!(shell.read_with(&vcx, |s, _| s.reader().selection.verse_range()), Some((v1, v1)));

    // Focus the sidebar book filter and type "phil".
    let filter_input = shell.read_with(&vcx, |s, _| s.sidebar().book_filter_input.clone());
    filter_input.update_in(&mut vcx, |input, window, cx| {
        input.focus_handle(cx).focus(window, cx);
        input.replace_text_in_range(None, "phil", window, cx);
    });
    vcx.refresh().unwrap();
    assert_eq!(filter_input.read_with(&vcx, |i, _| i.value().to_string()), "phil");

    // First Escape clears the filter and moves focus back to the shell without clearing the verse.
    shell.update_in(&mut vcx, |s, w, cx| s.trigger_escape(w, cx));
    vcx.refresh().unwrap();
    assert_eq!(filter_input.read_with(&vcx, |i, _| i.value().to_string()), "");
    assert_eq!(shell.read_with(&vcx, |s, _| s.reader().selection.verse_range()), Some((v1, v1)));

    // Second Escape clears the reader's selected verse.
    shell.update_in(&mut vcx, |s, w, cx| s.trigger_escape(w, cx));
    assert!(shell.read_with(&vcx, |s, _| s.reader().selection.is_empty()));

    let _ = std::fs::remove_dir_all(&dir);
}
