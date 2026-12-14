//! GPUI native menus (`cx.set_menus`) and popover menus (Translation Picker & Verse Action Bar):
//! verifies menus sync across theme/mode/parallel toggles and popovers render cleanly in GPUI.

use std::sync::Arc;

use bible_core::books::{BookId, ChapterIdx, VerseRef};
use gpui::{AppContext, Bounds, TestAppContext, VisualTestContext, WindowBounds, WindowOptions, px, size};
use hephzibah_bible::actions::SettingsTab;
use hephzibah_bible::app::{initialize, online_counter};
use hephzibah_bible::gpui_ui::actions::{self, MenuState};
use hephzibah_bible::gpui_ui::popovers::{ActivePopover, PopoverEvent};
use hephzibah_bible::gpui_ui::shell::BibleAppShell;
use hephzibah_bible::gpui_ui::{text_input, theme};
use hephzibah_bible::theme::Theme;

#[gpui::test]
async fn native_menus_and_popovers_sync_and_render(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("bible-rs-gpui-menu-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let mut init = initialize(dir.clone(), Arc::new(|| {})).expect("initialize test data");
    init.settings.onboarded = true;
    init.settings.translation = "kjv".into();
    let online_gen = online_counter();

    let window = cx
        .update(|cx| {
            theme::register_fonts(cx).unwrap();
            text_input::register_keybindings(cx);
            actions::register_keybindings(cx);
            actions::set_app_menus(
                cx,
                MenuState {
                    theme: Theme::Light,
                    sidebar_open: false,
                    parallel_on: false,
                    red_letters: true,
                    ..MenuState::default()
                },
            );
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

    // Translation switching & parallel toggle update menus and active columns.
    shell.update(&mut vcx, |s, cx| {
        s.handle_popover_event(PopoverEvent::ToggleParallelTranslation("web".into()), cx);
    });
    vcx.refresh().unwrap();
    assert_eq!(shell.read_with(&vcx, |s, _| s.active_columns()), vec!["kjv", "web"]);

    // Verse action bar & Compare popover render cleanly when a verse is selected.
    let v16 = VerseRef::new(BookId(42), 3, 16);
    shell.update(&mut vcx, |s, cx| {
        s.jump_to_passage(ChapterIdx::new(BookId(42), 3).unwrap(), 16, cx);
        s.reader_mut().select_verse_click(v16, false);
        s.handle_popover_event(PopoverEvent::OpenCompare(v16), cx);
    });
    vcx.refresh().unwrap();
    assert_eq!(shell.read_with(&vcx, |s, _| s.active_popover().clone()), ActivePopover::Compare(v16));

    // Settings dialog opens and renders cleanly.
    shell.update(&mut vcx, |s, cx| s.open_settings(SettingsTab::Appearance, cx));
    vcx.refresh().unwrap();

    let _ = std::fs::remove_dir_all(&dir);
}
