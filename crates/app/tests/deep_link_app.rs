//! Deep links (`bible://`) in the running GPUI app: cold links queued before startup and warm
//! links received while running jump to the passage, select verse ranges, clear stale selections on
//! chapter links, ignore out-of-bounds single verses, and clamp ranges to the chapter's end.

use std::sync::Arc;

use bible_core::books::{BookId, ChapterIdx, VerseRef};
use gpui::{AppContext, Bounds, TestAppContext, VisualTestContext, WindowBounds, WindowOptions, px, size};
use hephzibah_bible::app::{initialize, online_counter};
use hephzibah_bible::deep_link;
use hephzibah_bible::gpui_ui::actions::{self, MenuState};
use hephzibah_bible::gpui_ui::shell::BibleAppShell;
use hephzibah_bible::gpui_ui::{text_input, theme};

const ROMANS: BookId = BookId(44);
const FIRST_CORINTHIANS: BookId = BookId(45);

#[gpui::test]
async fn deep_links_open_and_select_passages_on_cold_and_warm_open(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("bible-rs-gpui-deep-link-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let mut init = initialize(dir.clone(), Arc::new(|| {})).expect("initialize test data");
    init.settings.onboarded = true;
    init.settings.translation = "kjv".into();
    init.settings.chapter = ChapterIdx::new(FIRST_CORINTHIANS, 13).unwrap().0;
    let online_gen = online_counter();

    // Cold link queued before the shell initializes.
    assert!(deep_link::open("bible://1co.13.4-7"));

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

    let v = |n| VerseRef::new(FIRST_CORINTHIANS, 13, n);
    assert_eq!(
        shell.read_with(&vcx, |s, _| s.active_chapter()),
        ChapterIdx::new(FIRST_CORINTHIANS, 13).unwrap()
    );
    assert_eq!(shell.read_with(&vcx, |s, _| s.reader().selection.verse_range()), Some((v(4), v(7))));

    // Warm link while running: clear selection, navigate away, then reopen 1 Cor 13:4-7.
    shell.update(&mut vcx, |s, cx| {
        s.reader_mut().clear_selection();
        s.jump_to_passage(ChapterIdx::new(BookId(0), 1).unwrap(), 1, cx);
    });
    assert!(deep_link::open("bible://1co.13.4-7"));
    shell.update(&mut vcx, |s, cx| s.drain_deep_links(cx));
    vcx.refresh().unwrap();
    assert_eq!(
        shell.read_with(&vcx, |s, _| s.active_chapter()),
        ChapterIdx::new(FIRST_CORINTHIANS, 13).unwrap()
    );
    assert_eq!(shell.read_with(&vcx, |s, _| s.reader().selection.verse_range()), Some((v(4), v(7))));

    // A chapter-only link jumps and clears the previous verse selection.
    assert!(deep_link::open("bible://rom.8"));
    shell.update(&mut vcx, |s, cx| s.drain_deep_links(cx));
    assert_eq!(shell.read_with(&vcx, |s, _| s.active_chapter()), ChapterIdx::new(ROMANS, 8).unwrap());
    assert_eq!(shell.read_with(&vcx, |s, _| s.reader().selection.verse_range()), None);

    // Verses past the end of Romans 8 (39 verses) are rejected without changing state.
    assert!(!deep_link::open("bible://rom.8.40"));
    assert!(!deep_link::open("bible://rom8:99"));
    shell.update(&mut vcx, |s, cx| s.drain_deep_links(cx));
    assert_eq!(shell.read_with(&vcx, |s, _| s.active_chapter()), ChapterIdx::new(ROMANS, 8).unwrap());
    assert_eq!(shell.read_with(&vcx, |s, _| s.reader().selection.verse_range()), None);

    // A range extending past the chapter end clamps to Romans 8:38-39.
    assert!(deep_link::open("bible://rom8:38-99"));
    shell.update(&mut vcx, |s, cx| s.drain_deep_links(cx));
    let r = |n| VerseRef::new(ROMANS, 8, n);
    assert_eq!(shell.read_with(&vcx, |s, _| s.reader().selection.verse_range()), Some((r(38), r(39))));

    let _ = std::fs::remove_dir_all(&dir);
}
