//! Book picker inside the running GPUI app: while open, chapter navigation keys do not move the
//! reader behind the picker, copying still copies the selected verse, and Escape closes the picker
//! before clearing the verse selection.

use std::sync::Arc;

use bible_core::books::{BookId, ChapterIdx, VerseRef};
use gpui::{AppContext, Bounds, TestAppContext, VisualTestContext, WindowBounds, WindowOptions, px, size};
use hephzibah_bible::app::{initialize, online_counter};
use hephzibah_bible::gpui_ui::actions::{self, MenuState};
use hephzibah_bible::gpui_ui::popovers::ActivePopover;
use hephzibah_bible::gpui_ui::shell::BibleAppShell;
use hephzibah_bible::gpui_ui::{text_input, theme};

const JOHN: BookId = BookId(42);

#[gpui::test]
async fn in_the_app_the_picker_guards_chapter_keys_and_escape_while_copying_works(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("bible-rs-gpui-book-picker-app-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let john1 = ChapterIdx::new(JOHN, 1).unwrap();
    let mut init = initialize(dir.clone(), Arc::new(|| {})).expect("initialize test data");
    init.settings.onboarded = true;
    init.settings.translation = "kjv".into();
    init.settings.chapter = john1.0;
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
                    size(px(1280.0), px(800.0)),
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

    // Select John 1:1 and open the book picker.
    let v1 = VerseRef::new(JOHN, 1, 1);
    shell.update(&mut vcx, |s, cx| {
        s.reader_mut().select_verse_click(v1, false);
        s.open_book_picker(cx);
    });
    vcx.refresh().unwrap();
    assert_eq!(
        shell.read_with(&vcx, |s, _| s.active_popover().clone()),
        ActivePopover::BookPicker { selected_book: JOHN }
    );

    // Chapter navigation actions do not move the reader behind the open picker.
    shell.update_in(&mut vcx, |s, w, cx| s.trigger_next_chapter(w, cx));
    assert_eq!(shell.read_with(&vcx, |s, _| s.active_chapter()), john1);
    assert!(matches!(
        shell.read_with(&vcx, |s, _| s.active_popover().clone()),
        ActivePopover::BookPicker { .. }
    ));

    // Copying (plain text and with reference) still works while the picker is open.
    let plain = shell.update(&mut vcx, |s, cx| s.copy_selected_text(false, cx));
    let with_ref = shell.update(&mut vcx, |s, cx| s.copy_selected_text(true, cx));
    assert!(plain.as_deref().is_some_and(|t| t.contains("In the beginning was the Word")));
    assert!(with_ref.as_deref().is_some_and(|t| t.contains("John 1:1")));
    assert!(matches!(
        shell.read_with(&vcx, |s, _| s.active_popover().clone()),
        ActivePopover::BookPicker { .. }
    ));

    // Escape closes the picker first without dropping the selected verse.
    shell.update_in(&mut vcx, |s, w, cx| s.trigger_escape(w, cx));
    assert_eq!(shell.read_with(&vcx, |s, _| s.active_popover().clone()), ActivePopover::None);
    assert_eq!(shell.read_with(&vcx, |s, _| s.reader().selection.verse_range()), Some((v1, v1)));

    let _ = std::fs::remove_dir_all(&dir);
}
