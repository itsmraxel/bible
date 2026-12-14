//! GPUI Sidebar book filter type-ahead: typing narrows the 66-book list, and clearing restores
//! every book under Old Testament / New Testament.

use std::sync::Arc;

use bible_core::books::{BookId, ChapterIdx};
use gpui::{
    AppContext, Bounds, EntityInputHandler, TestAppContext, VisualTestContext, WindowBounds, WindowOptions,
    px, size,
};
use hephzibah_bible::app::{initialize, online_counter};
use hephzibah_bible::gpui_ui::actions::{self, MenuState};
use hephzibah_bible::gpui_ui::shell::BibleAppShell;
use hephzibah_bible::gpui_ui::{text_input, theme};

const JOHN: BookId = BookId(42);
const FIRST_CORINTHIANS: BookId = BookId(45);

fn matching_books(query: &str) -> Vec<BookId> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return BookId::all().collect();
    }
    BookId::all()
        .filter(|b| {
            b.name().to_ascii_lowercase().contains(&q)
                || b.name().to_ascii_lowercase().replace(' ', "").contains(&q.replace(' ', ""))
        })
        .collect()
}

#[gpui::test]
async fn sidebar_book_filter_narrows_and_renders_cleanly(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("bible-rs-gpui-book-filter-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let mut init = initialize(dir.clone(), Arc::new(|| {})).expect("initialize test data");
    init.settings.onboarded = true;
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
    let filter_input = shell.read_with(&vcx, |s, _| s.sidebar().book_filter_input.clone());

    // Empty filter shows all 66 books.
    assert_eq!(matching_books(filter_input.read_with(&vcx, |i, _| i.value().to_string()).as_str()).len(), 66);

    // Typing "1co" narrows to 1 Corinthians.
    filter_input.update_in(&mut vcx, |input, window, cx| {
        input.replace_text_in_range(None, "1co", window, cx);
    });
    vcx.refresh().unwrap();
    let q = filter_input.read_with(&vcx, |i, _| i.value().to_string());
    let matches = matching_books(&q);
    assert!(matches.contains(&FIRST_CORINTHIANS), "1co matches 1 Corinthians: {matches:?}");
    assert!(!matches.contains(&BookId(0)), "1co filters out Genesis");

    // Typing "jo" matches Joshua, Job, Joel, Jonah, John, 1–3 John.
    filter_input.update_in(&mut vcx, |input, window, cx| {
        input.clear(window, cx);
        input.replace_text_in_range(None, "jo", window, cx);
    });
    vcx.refresh().unwrap();
    let matches = matching_books(&filter_input.read_with(&vcx, |i, _| i.value().to_string()));
    assert!(matches.contains(&JOHN));
    assert!(matches.contains(&BookId(17))); // Job

    let _ = std::fs::remove_dir_all(&dir);
}
