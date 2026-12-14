//! Word-level and verse-level selection & highlighting in the running GPUI app:
//! dragging across words selects a `TextSpan` (in one verse or across verses), highlighting colors
//! only those words, clearing with `None` removes only the chosen span, clicking/shift-clicking
//! selects whole verses, `⌘C`/`⇧⌘C` copy accurately, switching translations keeps the verse
//! selected while dropping translation-specific character offsets, and Escape clears selection.

use std::sync::Arc;

use bible_core::books::{BookId, ChapterIdx, VerseRef};
use bible_core::study::{HighlightColor, TextSpan};
use gpui::{AppContext, Bounds, TestAppContext, VisualTestContext, WindowBounds, WindowOptions, point, px, size};
use hephzibah_bible::app::{initialize, online_counter};
use hephzibah_bible::gpui_ui::actions::{self, MenuState};
use hephzibah_bible::gpui_ui::shell::BibleAppShell;
use hephzibah_bible::gpui_ui::{text_input, theme};

const JOHN: BookId = BookId(42);

fn char_offset(text: &str, needle: &str) -> usize {
    text[..text.find(needle).unwrap_or_else(|| panic!("{needle:?} not found in {text:?}"))]
        .chars()
        .count()
}

#[gpui::test]
async fn word_drag_cross_verse_highlights_copy_and_translation_switch(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("bible-rs-gpui-highlight-words-{}", std::process::id()));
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
    shell.update(&mut vcx, |s, cx| s.jump_to_passage(john3, 16, cx));
    vcx.refresh().unwrap();

    let kjv = bible_core::bundled::load("kjv").unwrap();
    let v = |n: u8| VerseRef::new(JOHN, 3, n);
    let text = |n: u8| kjv.find(v(n)).unwrap().text.to_string();
    let shown = |vcx: &VisualTestContext, n: u8| {
        let t = text(n);
        shell.read_with(vcx, |s, _| {
            s.study()
                .unwrap()
                .highlight_ranges(v(n), &t)
                .into_iter()
                .map(|(r, c)| (t.chars().skip(r.start).take(r.len()).collect::<String>(), c))
                .collect::<Vec<_>>()
        })
    };

    // 1. Drag across words within John 3:16.
    let words = "God so loved the world";
    let a = char_offset(&text(16), words);
    let b = a + words.chars().count();
    shell.update(&mut vcx, |s, _| {
        s.reader_mut().begin_pointer_selection(v(16), a, 0, false, point(px(100.0), px(100.0)));
        s.update_reader_pointer_drag(v(16), b, 0, point(px(260.0), px(100.0)));
        s.reader_mut().finish_pointer_selection();
    });
    assert_eq!(
        shell.read_with(&vcx, |s, _| s.reader().selection.text_span()),
        Some(TextSpan { first: v(16), start: a, last: v(16), end: b })
    );
    assert_eq!(shell.read_with(&vcx, |s, _| s.reader().selection.verse_range()), Some((v(16), v(16))));
    assert_eq!(shell.update(&mut vcx, |s, cx| s.copy_selected_text(false, cx)).as_deref(), Some(words));
    let copied_ref = shell.update(&mut vcx, |s, cx| s.copy_selected_text(true, cx)).unwrap();
    assert!(copied_ref.contains(words) && copied_ref.contains("John 3:16"));

    // Highlight yellow.
    shell.update(&mut vcx, |s, cx| s.apply_highlight_color(Some(HighlightColor::Yellow), cx));
    assert_eq!(shown(&vcx, 16), vec![(words.to_string(), HighlightColor::Yellow)]);

    // 2. Drag across verse boundary (end of 16 into 17) and highlight green.
    let from = char_offset(&text(16), "everlasting");
    let to = char_offset(&text(17), "to condemn").saturating_sub(1);
    shell.update(&mut vcx, |s, _| {
        s.reader_mut().begin_pointer_selection(v(16), from, 0, false, point(px(100.0), px(120.0)));
        s.update_reader_pointer_drag(v(17), to, 0, point(px(220.0), px(160.0)));
        s.reader_mut().finish_pointer_selection();
    });
    assert_eq!(shell.read_with(&vcx, |s, _| s.reader().selection.verse_range()), Some((v(16), v(17))));
    shell.update(&mut vcx, |s, cx| s.apply_highlight_color(Some(HighlightColor::Green), cx));
    let rest16: String = text(16).chars().skip(from).collect();
    let start17: String = text(17).chars().take(to).collect();
    assert_eq!(
        shown(&vcx, 16),
        vec![(words.to_string(), HighlightColor::Yellow), (rest16.clone(), HighlightColor::Green)]
    );
    assert_eq!(shown(&vcx, 17), vec![(start17.trim_end().to_string(), HighlightColor::Green)]);

    // 3. Clear just "so loved" in the middle of the yellow span.
    let s_off = char_offset(&text(16), "so loved");
    let e_off = s_off + "so loved".chars().count();
    shell.update(&mut vcx, |s, _| {
        s.reader_mut().begin_pointer_selection(v(16), s_off, 0, false, point(px(120.0), px(100.0)));
        s.update_reader_pointer_drag(v(16), e_off, 0, point(px(190.0), px(100.0)));
        s.reader_mut().finish_pointer_selection();
    });
    shell.update(&mut vcx, |s, cx| s.apply_highlight_color(None, cx));
    assert_eq!(
        shown(&vcx, 16),
        vec![
            ("God".into(), HighlightColor::Yellow),
            ("the world".into(), HighlightColor::Yellow),
            (rest16, HighlightColor::Green),
        ]
    );

    // 4. Whole-verse click & shift-click selection + highlight blue.
    shell.update(&mut vcx, |s, cx| {
        s.reader_mut().select_verse_click(v(18), false);
        s.reader_mut().select_verse_click(v(19), true);
        s.apply_highlight_color(Some(HighlightColor::Blue), cx);
    });
    assert_eq!(shell.read_with(&vcx, |s, _| s.reader().selection.verse_range()), Some((v(18), v(19))));
    for n in [18, 19] {
        assert_eq!(shown(&vcx, n), vec![(text(n), HighlightColor::Blue)]);
        assert!(shell.read_with(&vcx, |s, _| s.study().unwrap().highlight_parts(v(n))[0].is_whole()));
    }

    // 5. Switching translations drops word offsets while keeping the selected verse.
    shell.update(&mut vcx, |s, cx| {
        s.reader_mut().begin_pointer_selection(v(16), a, 0, false, point(px(100.0), px(100.0)));
        s.update_reader_pointer_drag(v(16), b, 0, point(px(260.0), px(100.0)));
        s.reader_mut().finish_pointer_selection();
        assert!(s.reader().selection.text_span().is_some());
        s.set_translation("web", cx);
    });
    assert_eq!(shell.read_with(&vcx, |s, _| s.reader().selection.text_span()), None);
    assert_eq!(shell.read_with(&vcx, |s, _| s.reader().selection.verse_range()), Some((v(16), v(16))));

    // 6. Escape clears selection.
    shell.update_in(&mut vcx, |s, w, cx| s.trigger_escape(w, cx));
    assert!(shell.read_with(&vcx, |s, _| s.reader().selection.is_empty()));

    let _ = std::fs::remove_dir_all(&dir);
}
