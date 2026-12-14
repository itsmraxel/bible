//! Parallel columns in the running GPUI app: removing a column removes that translation, and
//! removing the last extra column leaves parallel view cleanly.

use std::path::Path;
use std::sync::Arc;

use bible_core::books::{BookId, ChapterIdx};
use gpui::{AppContext, Bounds, TestAppContext, VisualTestContext, WindowBounds, WindowOptions, px, size};
use hephzibah_bible::app::{initialize, online_counter};
use hephzibah_bible::gpui_ui::actions::{self, MenuState};
use hephzibah_bible::gpui_ui::shell::BibleAppShell;
use hephzibah_bible::gpui_ui::{text_input, theme};

const JOHN: BookId = BookId(42);

async fn open_parallel(
    cx: &mut TestAppContext,
    dir: &Path,
    parallel: &[&str],
) -> (VisualTestContext, gpui::Entity<BibleAppShell>) {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).unwrap();
    let mut init = initialize(dir.to_path_buf(), Arc::new(|| {})).expect("initialize test data");
    init.settings.onboarded = true;
    init.settings.translation = "kjv".into();
    init.settings.chapter = ChapterIdx::new(JOHN, 3).unwrap().0;
    init.settings.parallel = parallel.iter().map(|id| (*id).to_string()).collect();
    init.settings.parallel_on = true;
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
    vcx.refresh().unwrap();
    (vcx, shell)
}

#[gpui::test]
async fn remove_column_removes_that_column_and_the_last_one_leaves_parallel_view(
    cx: &mut TestAppContext,
) {
    let dir = std::env::temp_dir().join(format!("bible-rs-gpui-parallel-{}", std::process::id()));

    // Removing the only extra column turns off parallel view completely.
    {
        let (mut vcx, shell) = open_parallel(cx, &dir, &["web"]).await;
        assert_eq!(shell.read_with(&vcx, |s, _| s.active_columns()), vec!["kjv", "web"]);
        shell.update(&mut vcx, |s, cx| s.remove_parallel_column("web", cx));
        vcx.refresh().unwrap();
        assert!(!shell.read_with(&vcx, |s, _| s.parallel_on()));
        assert!(shell.read_with(&vcx, |s, _| s.settings().unwrap().parallel.is_empty()));
        assert_eq!(shell.read_with(&vcx, |s, _| s.active_columns()), vec!["kjv"]);
    }

    // Removing one of several extra columns keeps parallel view enabled with the remaining column.
    {
        let (mut vcx, shell) = open_parallel(cx, &dir, &["web", "asv"]).await;
        assert_eq!(shell.read_with(&vcx, |s, _| s.active_columns()), vec!["kjv", "web", "asv"]);
        shell.update(&mut vcx, |s, cx| s.remove_parallel_column("web", cx));
        vcx.refresh().unwrap();
        assert!(shell.read_with(&vcx, |s, _| s.parallel_on()));
        assert_eq!(shell.read_with(&vcx, |s, _| s.active_columns()), vec!["kjv", "asv"]);
    }

    let _ = std::fs::remove_dir_all(&dir);
}
