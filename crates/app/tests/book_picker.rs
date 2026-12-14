//! GPUI Book & Chapter Picker popover: opens on the current book, allows selecting another book
//! and chapter, jumps cleanly, closes on Escape, and renders cleanly at both desktop and compact
//! (620×420) window sizes.

use std::sync::Arc;

use bible_core::books::{BookId, ChapterIdx};
use gpui::{
    AppContext, Bounds, EntityInputHandler, TestAppContext, VisualTestContext, WindowBounds, WindowOptions,
    px, size,
};
use hephzibah_bible::app::{initialize, online_counter};
use hephzibah_bible::gpui_ui::actions::{self, MenuState};
use hephzibah_bible::gpui_ui::popovers::{ActivePopover, PopoverEvent};
use hephzibah_bible::gpui_ui::shell::BibleAppShell;
use hephzibah_bible::gpui_ui::{text_input, theme};

const JOHN: BookId = BookId(42);
const GALATIANS: BookId = BookId(47);

async fn open_shell(
    cx: &mut TestAppContext,
    width: f32,
    height: f32,
    tag: &str,
) -> (VisualTestContext, gpui::Entity<BibleAppShell>, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("bible-rs-gpui-book-picker-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let mut init = initialize(dir.clone(), Arc::new(|| {})).expect("initialize test data");
    init.settings.onboarded = true;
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
                    size(px(width), px(height)),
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
    (vcx, shell, dir)
}

#[gpui::test]
async fn book_picker_selects_book_and_chapter_and_escape_closes(cx: &mut TestAppContext) {
    let (mut vcx, shell, dir) = open_shell(cx, 1280.0, 800.0, "wide").await;

    // Opening the picker highlights the current book (John).
    shell.update(&mut vcx, |s, cx| s.open_book_picker(cx));
    vcx.refresh().unwrap();
    assert_eq!(
        shell.read_with(&vcx, |s, _| s.active_popover().clone()),
        ActivePopover::BookPicker { selected_book: JOHN }
    );

    // Filter input works while picker is open.
    let picker_input = shell.read_with(&vcx, |s, _| s.book_picker_input());
    picker_input.update_in(&mut vcx, |i, w, cx| i.replace_text_in_range(None, "gal", w, cx));
    vcx.refresh().unwrap();

    // Selecting Galatians updates the picker without jumping yet.
    shell.update(&mut vcx, |s, cx| s.handle_popover_event(PopoverEvent::SelectBook(GALATIANS), cx));
    vcx.refresh().unwrap();
    assert_eq!(
        shell.read_with(&vcx, |s, _| s.active_popover().clone()),
        ActivePopover::BookPicker { selected_book: GALATIANS }
    );
    assert_eq!(shell.read_with(&vcx, |s, _| s.active_chapter()), ChapterIdx::new(JOHN, 1).unwrap());

    // Choosing Galatians 2 jumps and closes the picker.
    let gal2 = ChapterIdx::new(GALATIANS, 2).unwrap();
    shell.update(&mut vcx, |s, cx| s.handle_popover_event(PopoverEvent::JumpChapter(gal2, 1), cx));
    vcx.refresh().unwrap();
    assert_eq!(shell.read_with(&vcx, |s, _| s.active_chapter()), gal2);
    assert_eq!(shell.read_with(&vcx, |s, _| s.active_popover().clone()), ActivePopover::None);

    // Reopening and pressing Escape closes cleanly.
    shell.update(&mut vcx, |s, cx| s.open_book_picker(cx));
    shell.update_in(&mut vcx, |s, w, cx| s.trigger_escape(w, cx));
    assert_eq!(shell.read_with(&vcx, |s, _| s.active_popover().clone()), ActivePopover::None);

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
async fn book_picker_renders_at_narrowest_window_width(cx: &mut TestAppContext) {
    let (mut vcx, shell, dir) = open_shell(cx, 620.0, 420.0, "compact").await;

    shell.update(&mut vcx, |s, cx| s.open_book_picker(cx));
    vcx.refresh().unwrap();
    assert_eq!(
        shell.read_with(&vcx, |s, _| s.active_popover().clone()),
        ActivePopover::BookPicker { selected_book: JOHN }
    );

    let _ = std::fs::remove_dir_all(&dir);
}
