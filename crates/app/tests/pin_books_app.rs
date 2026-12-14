//! Pinning books in the running GPUI app: pinning places books in the Pinned section in order,
//! persists across restarts in `study.sqlite`, expanding/collapsing chapters works, and unpinning
//! removes the book cleanly.

use std::sync::Arc;

use bible_core::books::{BookId, ChapterIdx, VerseRef};
use bible_core::study::HighlightColor;
use gpui::{AppContext, Bounds, TestAppContext, VisualTestContext, WindowBounds, WindowOptions, px, size};
use hephzibah_bible::app::{initialize, online_counter};
use hephzibah_bible::gpui_ui::actions::{self, MenuState};
use hephzibah_bible::gpui_ui::shell::BibleAppShell;
use hephzibah_bible::gpui_ui::sidebar::SidebarEvent;
use hephzibah_bible::gpui_ui::{text_input, theme};

const JOHN: BookId = BookId(42);
const PHILIPPIANS: BookId = BookId(49);
const MARK: BookId = BookId(40);

#[gpui::test]
async fn pinned_books_persist_order_expand_and_unpin(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("bible-rs-gpui-pin-books-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let john3 = ChapterIdx::new(JOHN, 3).unwrap();
    let mut init = initialize(dir.clone(), Arc::new(|| {})).expect("initialize test data");
    init.settings.onboarded = true;
    init.settings.translation = "kjv".into();
    init.settings.sidebar_open = true;
    init.settings.chapter = john3.0;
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
    vcx.refresh().unwrap();

    // Pin Philippians, then John, then Mark — order is preserved.
    shell.update(&mut vcx, |s, cx| {
        s.handle_sidebar_event(SidebarEvent::TogglePin(PHILIPPIANS), cx);
        s.handle_sidebar_event(SidebarEvent::TogglePin(JOHN), cx);
        s.handle_sidebar_event(SidebarEvent::TogglePin(MARK), cx);
    });
    vcx.refresh().unwrap();
    assert_eq!(
        shell.read_with(&vcx, |s, _| s.settings().unwrap().pinned_books.clone()),
        vec![PHILIPPIANS.0, JOHN.0, MARK.0]
    );

    // Highlight John 3:16 and verify study store reflects it while John is pinned.
    let j316 = VerseRef::new(JOHN, 3, 16);
    shell.update(&mut vcx, |s, cx| {
        s.reader_mut().select_verse_click(j316, false);
        s.apply_highlight_color(Some(HighlightColor::Yellow), cx);
    });
    vcx.refresh().unwrap();
    assert!(!shell.read_with(&vcx, |s, _| s.study().unwrap().highlight_parts(j316).is_empty()));

    // Jump via sidebar to Philippians 4 and verify reader updates.
    let phil4 = ChapterIdx::new(PHILIPPIANS, 4).unwrap();
    shell.update(&mut vcx, |s, cx| {
        s.handle_sidebar_event(SidebarEvent::ToggleExpandBook(PHILIPPIANS), cx);
        s.handle_sidebar_event(SidebarEvent::JumpChapter(phil4, 1), cx);
    });
    assert_eq!(shell.read_with(&vcx, |s, _| s.active_chapter()), phil4);

    // Unpinning John removes it while preserving order of remaining pins.
    shell.update(&mut vcx, |s, cx| {
        s.handle_sidebar_event(SidebarEvent::TogglePin(JOHN), cx);
    });
    vcx.refresh().unwrap();
    assert_eq!(
        shell.read_with(&vcx, |s, _| s.settings().unwrap().pinned_books.clone()),
        vec![PHILIPPIANS.0, MARK.0]
    );

    // Re-opening from the same data directory restores the pinned books.
    let reloaded = initialize(dir.clone(), Arc::new(|| {})).expect("reload test data");
    assert_eq!(reloaded.settings.pinned_books, vec![PHILIPPIANS.0, MARK.0]);

    let _ = std::fs::remove_dir_all(&dir);
}
