//! Toasts in the running GPUI app: queue caps at 3 visible capsules, prunes expired items, and
//! repeatedly toggling a bookmark on the same verse collapses into one toast showing the latest
//! state.

use std::sync::Arc;
use std::time::{Duration, Instant};

use bible_core::books::{BookId, ChapterIdx, VerseRef};
use gpui::{AppContext, Bounds, TestAppContext, VisualTestContext, WindowBounds, WindowOptions, px, size};
use hephzibah_bible::app::{initialize, online_counter};
use hephzibah_bible::gpui_ui::actions::{self, MenuState};
use hephzibah_bible::gpui_ui::overlays::ToastQueue;
use hephzibah_bible::gpui_ui::shell::BibleAppShell;
use hephzibah_bible::gpui_ui::{text_input, theme};

const JOHN: BookId = BookId(42);

#[gpui::test]
async fn toasts_cap_expire_and_collapse_bookmark_toggles(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("bible-rs-gpui-toasts-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let john3 = ChapterIdx::new(JOHN, 3).unwrap();
    let mut init = initialize(dir.clone(), Arc::new(|| {})).expect("initialize test data");
    init.settings.onboarded = true;
    init.settings.translation = "kjv".into();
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

    // Pushing 4 distinct messages caps the stack at 3 visible toasts.
    shell.update(&mut vcx, |s, cx| {
        s.push_toast("First toast", cx);
        s.push_toast("Second toast", cx);
        s.push_toast("Third toast", cx);
        s.push_toast("Fourth toast", cx);
    });
    vcx.refresh().unwrap();
    let msgs: Vec<String> = shell.read_with(&vcx, |s, _| {
        s.toasts().items().iter().map(|t| t.message.clone()).collect()
    });
    assert_eq!(msgs, vec!["Second toast", "Third toast", "Fourth toast"]);

    // Repeatedly toggling a bookmark on John 3:8 collapses into a single toast with latest state.
    let v8 = VerseRef::new(JOHN, 3, 8);
    shell.update(&mut vcx, |s, cx| {
        s.reader_mut().select_verse_click(v8, false);
        for _ in 0..4 {
            s.trigger_toggle_bookmark(cx);
        }
    });
    vcx.refresh().unwrap();
    let bm_msgs: Vec<String> = shell.read_with(&vcx, |s, _| {
        s.toasts()
            .items()
            .iter()
            .filter(|t| t.message.contains("John 3:8"))
            .map(|t| t.message.clone())
            .collect()
    });
    assert_eq!(bm_msgs, vec!["Removed bookmark John 3:8"]);

    // One more toggle turns it back to Bookmarked, still a single collapsed toast.
    shell.update(&mut vcx, |s, cx| s.trigger_toggle_bookmark(cx));
    vcx.refresh().unwrap();
    let bm_msgs: Vec<String> = shell.read_with(&vcx, |s, _| {
        s.toasts()
            .items()
            .iter()
            .filter(|t| t.message.contains("John 3:8"))
            .map(|t| t.message.clone())
            .collect()
    });
    assert_eq!(bm_msgs, vec!["Bookmarked John 3:8"]);

    // Verify time-based pruning clears expired toasts cleanly.
    let t0 = Instant::now();
    let mut q = ToastQueue::default();
    q.push("Bookmarked John 3:8", t0);
    q.push("Removed bookmark John 3:8", t0 + Duration::from_millis(500));
    assert_eq!(q.items().len(), 1);
    assert_eq!(q.items()[0].message, "Removed bookmark John 3:8");
    assert!(q.prune(t0 + Duration::from_secs(5)));
    assert!(q.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}
