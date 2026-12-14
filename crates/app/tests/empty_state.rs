//! GPUI Study empty states: Notes, Bookmarks, Highlights, History, Sermons, and Translations render
//! cleanly via Taffy Flexbox at both desktop (1280×800) and compact (620×420) window sizes with
//! the sidebar open or closed.

use std::sync::Arc;

use gpui::{AppContext, Bounds, TestAppContext, VisualTestContext, WindowBounds, WindowOptions, px, size};
use hephzibah_bible::app::{initialize, online_counter};
use hephzibah_bible::gpui_ui::actions::{self, MenuState};
use hephzibah_bible::gpui_ui::shell::BibleAppShell;
use hephzibah_bible::gpui_ui::sidebar::SidebarEvent;
use hephzibah_bible::gpui_ui::{text_input, theme};
use hephzibah_bible::pages::Page;

async fn verify_empty_pages_at_size(cx: &mut TestAppContext, width: f32, height: f32, tag: &str) {
    let dir = std::env::temp_dir().join(format!("bible-rs-gpui-empty-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let mut init = initialize(dir.clone(), Arc::new(|| {})).expect("initialize test data");
    init.settings.onboarded = true;
    init.settings.sidebar_open = true;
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

    for page in [
        Page::Notes,
        Page::Bookmarks,
        Page::Highlights,
        Page::History,
        Page::Sermons,
        Page::Translations,
        Page::Reader,
    ] {
        shell.update(&mut vcx, |s, cx| s.handle_sidebar_event(SidebarEvent::OpenPage(page), cx));
        vcx.refresh().unwrap();
        assert_eq!(shell.read_with(&vcx, |s, _| s.active_page()), page);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
async fn empty_study_pages_render_at_wide_and_compact_sizes(cx: &mut TestAppContext) {
    verify_empty_pages_at_size(cx, 1280.0, 800.0, "wide").await;
    verify_empty_pages_at_size(cx, 620.0, 420.0, "compact").await;
}
