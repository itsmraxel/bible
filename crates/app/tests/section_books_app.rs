//! Canon sections in the running GPUI app: defaults to Testaments, switches to canon Sections,
//! collapses/expands section groups, follows chapter jumps across sections, and persists cleanly.

use std::sync::Arc;

use bible_core::books::{BookId, ChapterIdx};
use gpui::{AppContext, Bounds, TestAppContext, VisualTestContext, WindowBounds, WindowOptions, px, size};
use hephzibah_bible::app::{initialize, online_counter};
use hephzibah_bible::gpui_ui::actions::{self, MenuState};
use hephzibah_bible::gpui_ui::shell::BibleAppShell;
use hephzibah_bible::gpui_ui::sidebar::SidebarEvent;
use hephzibah_bible::gpui_ui::{text_input, theme};
use hephzibah_bible::sidebar::BookGrouping;

const JOHN: BookId = BookId(42);
const ROMANS: BookId = BookId(44);
const HEBREWS: BookId = BookId(57);

#[gpui::test]
async fn books_group_by_testament_or_canon_section_and_follow_reader(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("bible-rs-gpui-section-books-{}", std::process::id()));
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
    vcx.refresh().unwrap();

    // Defaults to Testament grouping.
    assert_eq!(shell.read_with(&vcx, |s, _| s.settings().unwrap().book_grouping), BookGrouping::Testament);

    // Switch to canon Sections grouping.
    shell.update(&mut vcx, |s, cx| {
        s.handle_sidebar_event(SidebarEvent::SetGrouping(BookGrouping::Section), cx);
    });
    vcx.refresh().unwrap();
    assert_eq!(shell.read_with(&vcx, |s, _| s.settings().unwrap().book_grouping), BookGrouping::Section);

    // Collapse & re-expand a canon section group.
    shell.update(&mut vcx, |s, cx| {
        s.handle_sidebar_event(SidebarEvent::ToggleGroupCollapse("Pentateuch"), cx);
    });
    assert!(shell.read_with(&vcx, |s, _| s.sidebar().collapsed_groups.contains("Pentateuch")));
    shell.update(&mut vcx, |s, cx| {
        s.handle_sidebar_event(SidebarEvent::ToggleGroupCollapse("Pentateuch"), cx);
    });
    assert!(!shell.read_with(&vcx, |s, _| s.sidebar().collapsed_groups.contains("Pentateuch")));

    // Jumping to Romans 8 and Hebrews 11 renders cleanly under Section grouping.
    for (book, ch) in [(ROMANS, 8), (HEBREWS, 11)] {
        let target = ChapterIdx::new(book, ch).unwrap();
        shell.update(&mut vcx, |s, cx| s.jump_to_passage(target, 1, cx));
        vcx.refresh().unwrap();
        assert_eq!(shell.read_with(&vcx, |s, _| s.active_chapter()), target);
    }

    // Setting persists across restart and can switch back to Testament.
    let reloaded = initialize(dir.clone(), Arc::new(|| {})).expect("reload test data");
    assert_eq!(reloaded.settings.book_grouping, BookGrouping::Section);

    shell.update(&mut vcx, |s, cx| {
        s.handle_sidebar_event(SidebarEvent::SetGrouping(BookGrouping::Testament), cx);
    });
    vcx.refresh().unwrap();
    assert_eq!(shell.read_with(&vcx, |s, _| s.settings().unwrap().book_grouping), BookGrouping::Testament);

    let _ = std::fs::remove_dir_all(&dir);
}
