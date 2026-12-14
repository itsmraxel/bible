//! Calm GPUI Operator Desk console (shown in the main window during dual-screen projection).
//!
//! Pure Taffy Flexbox layout with live scaled stage preview, stage controls, quick jump bar,
//! Main Sermon Text anchor, recent passage history chips, mutually exclusive voice banners,
//! sermon recording + batch transcription status, and right-hand `Verify` / `Chapter` cue rail.

use std::rc::Rc;

use bible_core::VerseRef;
use bible_core::library::{Chapter, Library};
use bible_core::search::{self, Scope};
use gpui::{
    App, Entity, FontWeight, IntoElement, SharedString, div, prelude::*, px,
};

use crate::app::Settings;
use crate::gpui_ui::primitives::{Badge, Button, ButtonKind, ButtonSize, Divider};
use crate::gpui_ui::text_input::TextInput;
use crate::gpui_ui::theme::{self, Palette, radius, space, text};
use crate::presenter::StageTheme;
use crate::sermon;

use super::stage::{render_stage_surface, render_voice_banner};
use super::{OperatorTab, PresenterEvent, PresenterModel};

type DeskCallback = Rc<dyn Fn(PresenterEvent, &mut App)>;

/// Renders the complete Operator Desk console in responsive Flexbox.
#[allow(clippy::too_many_arguments)]
pub fn render_operator_desk(
    model: &PresenterModel,
    jump_input: &Entity<TextInput>,
    search_input: &Entity<TextInput>,
    cx: &App,
    library: &Library,
    settings: &Settings,
    palette: &'static Palette,
    on_event: impl Fn(PresenterEvent, &mut App) + 'static,
) -> impl IntoElement {
    let cb: DeskCallback = Rc::new(on_event);
    let theme = settings.theme;
    let is_dark = theme.is_dark();

    // Top Operator Header Strip
    let cb_fs = cb.clone();
    let cb_single = cb.clone();
    let cb_mic = cb.clone();
    let cb_rec = cb.clone();
    let cb_exit = cb.clone();
    let active_ref = format!(
        "{} {}:{}",
        model.presenter.verse.book.info().name,
        model.presenter.verse.chapter,
        model.presenter.verse.verse
    );

    let header = div()
        .w_full()
        .px(px(space::S4))
        .py(px(space::S2 + 2.0))
        .bg(palette.surface)
        .border_b_1()
        .border_color(palette.border)
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(space::S2))
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(space::S2))
                .child(Badge::accent("LIVE PROJECTOR", palette))
                .child(
                    div()
                        .font_family(theme::UI_FONT)
                        .text_size(px(text::UI_STRONG.size))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.ink)
                        .child(active_ref),
                )
                .child(Badge::subtle(settings.translation.to_uppercase(), palette))
                .when_some(model.presenter.live_status.clone(), |this, status| {
                    this.child(
                        div()
                            .font_family(theme::UI_FONT)
                            .text_size(px(text::SMALL.size))
                            .text_color(palette.ink_2)
                            .child(status),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(space::S1 + 2.0))
                .child(
                    Button::new(
                        "desk-mic",
                        if model.stt_listening { "Listening…" } else { "Voice Mic" },
                        theme,
                    )
                    .kind(if model.stt_listening { ButtonKind::Primary } else { ButtonKind::Secondary })
                    .size(ButtonSize::Compact)
                    .on_click(move |_, _, cx| cb_mic(PresenterEvent::ToggleListening, cx)),
                )
                .child(
                    Button::new(
                        "desk-rec",
                        if model.stt_recording {
                            format!("● Stop ({})", sermon::format_hms(model.recording_elapsed_secs))
                        } else {
                            "Record Sermon".into()
                        },
                        theme,
                    )
                    .kind(if model.stt_recording { ButtonKind::Danger } else { ButtonKind::Secondary })
                    .size(ButtonSize::Compact)
                    .on_click(move |_, _, cx| cb_rec(PresenterEvent::ToggleRecording, cx)),
                )
                .child(
                    Button::new(
                        "desk-proj-fs",
                        if model.presenter.projector_fullscreen {
                            "Window Projector (F)"
                        } else {
                            "Fullscreen Projector (F)"
                        },
                        theme,
                    )
                    .kind(ButtonKind::Secondary)
                    .size(ButtonSize::Compact)
                    .on_click(move |_, _, cx| cb_fs(PresenterEvent::ToggleProjectorFullscreen, cx)),
                )
                .child(
                    Button::new("desk-single", "Single Screen", theme)
                        .kind(ButtonKind::Ghost)
                        .size(ButtonSize::Compact)
                        .on_click(move |_, _, cx| cb_single(PresenterEvent::ToggleProjectorWindow, cx)),
                )
                .child(
                    Button::new("desk-exit", "Exit Presenter", theme)
                        .kind(ButtonKind::Danger)
                        .size(ButtonSize::Compact)
                        .on_click(move |_, _, cx| cb_exit(PresenterEvent::RequestExit, cx)),
                ),
        );

    // Optional Batch Transcription Progress Banner (M4.3)
    let cb_cancel_batch = cb.clone();
    let batch_bar = model.batch_summary.as_ref().map(|summary| {
        let pct = (model.batch_fraction.clamp(0.0, 1.0) * 100.0).round() as u32;
        div()
            .w_full()
            .px(px(space::S4))
            .py(px(space::S2))
            .bg(palette.accent_soft)
            .border_b_1()
            .border_color(palette.border)
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(space::S2))
            .child(
                div()
                    .font_family(theme::UI_FONT)
                    .text_size(px(text::SMALL.size))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.accent)
                    .child(format!("Clean Sermon Transcription: {summary} ({pct}%)")),
            )
            .child(
                Button::new("desk-cancel-batch", "Cancel", theme)
                    .kind(ButtonKind::Ghost)
                    .size(ButtonSize::Compact)
                    .on_click(move |_, _, cx| cb_cancel_batch(PresenterEvent::CancelBatchTranscription, cx)),
            )
    });

    // Left / Main Stage Monitor & Controls Column
    let cb_stage = cb.clone();
    let cb_prev = cb.clone();
    let cb_next = cb.clone();
    let cb_black = cb.clone();
    let cb_wheel = cb.clone();
    let cb_lock = cb.clone();
    let cb_para = cb.clone();
    let cb_pin = cb.clone();
    let cb_ret_main = cb.clone();
    let cb_back_hist = cb.clone();

    let stage_monitor = div()
        .w_full()
        .h(px(280.0))
        .rounded(px(radius::LG))
        .overflow_hidden()
        .border_1()
        .border_color(palette.border)
        .shadow(palette.shadows.panel.to_vec())
        .child(render_stage_surface(model, true, false, palette, move |ev, cx| cb_stage(ev, cx)));

    let stage_controls = div()
        .w_full()
        .p(px(space::S3))
        .rounded(px(radius::MD))
        .bg(palette.surface)
        .border_1()
        .border_color(palette.border)
        .flex()
        .flex_col()
        .gap(px(space::S2 + 2.0))
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(space::S2))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(space::S1 + 2.0))
                        .child(
                            Button::new("desk-prev", "‹ Prev Verse", theme)
                                .kind(ButtonKind::Secondary)
                                .size(ButtonSize::Compact)
                                .on_click(move |_, _, cx| cb_prev(PresenterEvent::StepPrev, cx)),
                        )
                        .child(
                            Button::new("desk-next", "Next Verse ›", theme)
                                .kind(ButtonKind::Primary)
                                .size(ButtonSize::Compact)
                                .on_click(move |_, _, cx| cb_next(PresenterEvent::StepNext, cx)),
                        )
                        .child(
                            Button::new(
                                "desk-blackout",
                                if model.presenter.blackout { "Resume Stage (B)" } else { "Blackout (B)" },
                                theme,
                            )
                            .kind(if model.presenter.blackout {
                                ButtonKind::Danger
                            } else {
                                ButtonKind::Secondary
                            })
                            .size(ButtonSize::Compact)
                            .on_click(move |_, _, cx| cb_black(PresenterEvent::ToggleBlackout, cx)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(space::S1))
                        .child(
                            Button::new(
                                "desk-wheel",
                                if model.presenter.show_next_preview { "Wheel On" } else { "Single Verse" },
                                theme,
                            )
                            .kind(ButtonKind::Ghost)
                            .selected(model.presenter.show_next_preview)
                            .size(ButtonSize::Compact)
                            .on_click(move |_, _, cx| cb_wheel(PresenterEvent::ToggleWheelContext, cx)),
                        )
                        .child(
                            Button::new(
                                "desk-lock",
                                if model.presenter.advance_locked { "Auto-Advance Held" } else { "Hold Verse" },
                                theme,
                            )
                            .kind(ButtonKind::Ghost)
                            .selected(model.presenter.advance_locked)
                            .size(ButtonSize::Compact)
                            .on_click(move |_, _, cx| cb_lock(PresenterEvent::ToggleAdvanceLock, cx)),
                        )
                        .child(
                            Button::new("desk-paraphrase", settings.stt_paraphrase_mode.short_label(), theme)
                                .kind(ButtonKind::Ghost)
                                .size(ButtonSize::Compact)
                                .on_click(move |_, _, cx| cb_para(PresenterEvent::CycleParaphraseMode, cx)),
                        ),
                ),
        )
        .child(Divider::horizontal(palette))
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(space::S1))
                .child(
                    div()
                        .font_family(theme::UI_FONT)
                        .text_size(px(text::CAPTION.size))
                        .text_color(palette.ink_3)
                        .mr(px(space::S1))
                        .child("Stage Theme:"),
                )
                .children(StageTheme::ALL.into_iter().map(|st| {
                    let cb_st = cb.clone();
                    let active = model.presenter.stage_theme == st;
                    Button::new(SharedString::from(format!("desk-st-{}", st.label())), st.label(), theme)
                        .kind(ButtonKind::Ghost)
                        .selected(active)
                        .size(ButtonSize::Compact)
                        .on_click(move |_, _, cx| cb_st(PresenterEvent::SetStageTheme(st), cx))
                })),
        );

    // Quick Jump + Main Text + History Row
    let main_text_label = model.presenter.main_text.map(|v| {
        format!("Back to {} {}:{}", v.book.info().name, v.chapter, v.verse)
    });
    let jump_card = div()
        .w_full()
        .p(px(space::S3))
        .rounded(px(radius::MD))
        .bg(palette.surface)
        .border_1()
        .border_color(palette.border)
        .flex()
        .flex_col()
        .gap(px(space::S2))
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(space::S2))
                .child(div().flex_1().min_w(px(200.0)).child(jump_input.clone()))
                .child(
                    Button::new("desk-pin-main", "Pin Main Text", theme)
                        .kind(ButtonKind::Secondary)
                        .size(ButtonSize::Compact)
                        .on_click(move |_, _, cx| cb_pin(PresenterEvent::PinMainText, cx)),
                )
                .when_some(main_text_label, |this, lbl| {
                    this.child(
                        Button::new("desk-ret-main", lbl, theme)
                            .kind(ButtonKind::Ghost)
                            .selected(true)
                            .size(ButtonSize::Compact)
                            .on_click(move |_, _, cx| cb_ret_main(PresenterEvent::ReturnToMainText, cx)),
                    )
                })
                .when(!model.presenter.verse_history.is_empty(), |this| {
                    this.child(
                        Button::new("desk-go-back", "← Previous Passage", theme)
                            .kind(ButtonKind::Ghost)
                            .size(ButtonSize::Compact)
                            .on_click(move |_, _, cx| cb_back_hist(PresenterEvent::GoBackHistory, cx)),
                    )
                }),
        )
        .when(!model.presenter.verse_history.is_empty(), |this| {
            this.child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(space::S1))
                    .child(
                        div()
                            .font_family(theme::UI_FONT)
                            .text_size(px(text::CAPTION.size))
                            .text_color(palette.ink_3)
                            .child("Recent:"),
                    )
                    .children(
                        model
                            .presenter
                            .verse_history
                            .iter()
                            .rev()
                            .take(6)
                            .copied()
                            .enumerate()
                            .map(|(i, vref)| {
                                let cb_h = cb.clone();
                                let label = format!(
                                    "{} {}:{}",
                                    vref.book.info().name,
                                    vref.chapter,
                                    vref.verse
                                );
                                Button::new(SharedString::from(format!("desk-hist-{i}")), label, theme)
                                    .kind(ButtonKind::Ghost)
                                    .size(ButtonSize::Compact)
                                    .on_click(move |_, _, cx| cb_h(PresenterEvent::JumpVerse(vref), cx))
                            }),
                    ),
            )
        });

    let left_column = div()
        .flex_1()
        .min_w(px(360.0))
        .flex()
        .flex_col()
        .gap(px(space::S3))
        .child(stage_monitor)
        .when(model.presenter.has_voice_banner(), |this| {
            this.child(render_voice_banner(&model.presenter.voice_banner, theme, palette, cb.clone()))
        })
        .child(stage_controls)
        .child(jump_card);

    // Right Rail: Verify (Live STT + Search + Suggestions) & Chapter Cue List
    let cb_tab_verify = cb.clone();
    let cb_tab_chapter = cb.clone();
    let rail_tabs = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(space::S1))
        .child(
            Button::new("desk-tab-verify", "Verify & Search", theme)
                .kind(ButtonKind::Ghost)
                .selected(model.operator_tab == OperatorTab::Verify)
                .size(ButtonSize::Compact)
                .on_click(move |_, _, cx| cb_tab_verify(PresenterEvent::SetOperatorTab(OperatorTab::Verify), cx)),
        )
        .child(
            Button::new("desk-tab-chapter", "Chapter Cues", theme)
                .kind(ButtonKind::Ghost)
                .selected(model.operator_tab == OperatorTab::Chapter)
                .size(ButtonSize::Compact)
                .on_click(move |_, _, cx| {
                    cb_tab_chapter(PresenterEvent::SetOperatorTab(OperatorTab::Chapter), cx)
                }),
        );

    let rail_body = match model.operator_tab {
        OperatorTab::Verify => {
            let query = search_input.read(cx).value().trim().to_string();
            let search_hits: Vec<(VerseRef, String, String)> = if !query.is_empty()
                && let Ok(trans) = library
                    .load(&settings.translation)
                    .or_else(|_| library.load(bible_core::bundled::DEFAULT_ID))
            {
                let res = search::run(&trans, &query, Scope::All, settings.whole_words);
                res.verses
                    .iter()
                    .take(10)
                    .filter_map(|&vi| {
                        let vv = trans.verse_view(vi)?;
                        let vref = VerseRef::new(vv.chapter.book(), vv.chapter.chapter(), vv.number);
                        let label = format!("{} {}:{}", trans.meta.ref_name(vref.book), vref.chapter, vref.verse);
                        let snip: String = vv.text.chars().take(110).collect();
                        Some((vref, label, snip))
                    })
                    .collect()
            } else {
                Vec::new()
            };

            let meter_pct = (model.stt_level.clamp(0.0, 1.0) * 100.0).round();
            div()
                .id("desk-verify-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(space::S3))
                // Live Audio & Transcript Status Card
                .child(
                    div()
                        .p(px(space::S3))
                        .rounded(px(radius::SM))
                        .bg(palette.fill)
                        .flex()
                        .flex_col()
                        .gap(px(space::S1 + 2.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .font_family(theme::UI_FONT)
                                        .text_size(px(text::CAPTION.size))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.ink_2)
                                        .child(model.stt_status_label.clone()),
                                )
                                .child(
                                    div()
                                        .w(px(64.0))
                                        .h(px(6.0))
                                        .rounded(px(radius::PILL))
                                        .bg(palette.border)
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .h_full()
                                                .w(px(0.64 * meter_pct))
                                                .bg(palette.accent),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .font_family(theme::UI_FONT)
                                .text_size(px(text::SMALL.size))
                                .text_color(if model.presenter.last_transcript().is_empty() {
                                    palette.ink_3
                                } else {
                                    palette.ink
                                })
                                .child(if model.presenter.last_transcript().is_empty() {
                                    "Click Voice Mic to hear spoken scripture references & auto-advance verses.".to_string()
                                } else {
                                    format!("“{}”", model.presenter.last_transcript())
                                }),
                        ),
                )
                // Keyword / Paraphrase Correction Search Box
                .child(search_input.clone())
                // Search Results (when query non-empty)
                .when(!search_hits.is_empty(), |this| {
                    this.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(space::S1))
                            .children(search_hits.into_iter().enumerate().map(|(i, (vref, label, snip))| {
                                let cb_s = cb.clone();
                                div()
                                    .id(SharedString::from(format!("desk-sr-{i}")))
                                    .p(px(space::S2))
                                    .rounded(px(radius::SM))
                                    .cursor_pointer()
                                    .bg(palette.paper)
                                    .border_1()
                                    .border_color(palette.border)
                                    .hover(move |s| s.bg(palette.hover_wash(is_dark)))
                                    .on_click(move |_, _, cx| cb_s(PresenterEvent::JumpVerse(vref), cx))
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .font_family(theme::UI_FONT)
                                            .text_size(px(text::SMALL.size))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette.accent)
                                            .child(label),
                                    )
                                    .child(
                                        div()
                                            .font_family(theme::READING_FONT)
                                            .text_size(px(text::SNIPPET_SM.size))
                                            .text_color(palette.ink_2)
                                            .child(snip),
                                    )
                            })),
                    )
                })
                // Ranked Voice Suggestions (when available)
                .when(!model.presenter.voice_suggestions.is_empty(), |this| {
                    this.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(space::S1))
                            .child(
                                div()
                                    .font_family(theme::UI_FONT)
                                    .text_size(px(text::LABEL.size))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.ink_3)
                                    .child("VOICE SUGGESTIONS"),
                            )
                            .children(
                                model
                                    .presenter
                                    .voice_suggestions
                                    .iter()
                                    .take(5)
                                    .enumerate()
                                    .map(|(i, sug)| {
                                        let cb_v = cb.clone();
                                        let vref = sug.vref;
                                        div()
                                            .id(SharedString::from(format!("desk-vs-{i}")))
                                            .p(px(space::S2))
                                            .rounded(px(radius::SM))
                                            .cursor_pointer()
                                            .bg(palette.paper)
                                            .border_1()
                                            .border_color(palette.border)
                                            .hover(move |s| s.bg(palette.hover_wash(is_dark)))
                                            .on_click(move |_, _, cx| {
                                                cb_v(PresenterEvent::JumpVerse(vref), cx)
                                            })
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .justify_between()
                                                    .child(
                                                        div()
                                                            .font_family(theme::UI_FONT)
                                                            .text_size(px(text::SMALL.size))
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(palette.ink)
                                                            .child(sug.label.clone()),
                                                    )
                                                    .child(Badge::subtle(sug.source, palette)),
                                            )
                                            .child(
                                                div()
                                                    .font_family(theme::READING_FONT)
                                                    .text_size(px(text::SNIPPET_SM.size))
                                                    .text_color(palette.ink_2)
                                                    .child(sug.snippet.clone()),
                                            )
                                    }),
                            ),
                    )
                })
                .into_any_element()
        }
        OperatorTab::Chapter => {
            let ch_idx = model.presenter.verse.chapter_idx();
            let chapter_verses: Vec<(VerseRef, String)> = match library.chapter(&settings.translation, ch_idx)
            {
                Chapter::Ready(translation) => translation
                    .chapter_verse_range(ch_idx)
                    .filter_map(|vi| {
                        let vv = translation.verse_view(vi)?;
                        let vref = VerseRef::new(ch_idx.book(), ch_idx.chapter(), vv.number);
                        Some((vref, vv.text.to_string()))
                    })
                    .collect(),
                _ => Vec::new(),
            };

            div()
                .id("desk-chapter-cues")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(space::S1))
                .children(chapter_verses.into_iter().map(|(vref, body)| {
                    let cb_c = cb.clone();
                    let active = vref == model.presenter.verse;
                    let preview: String = body.chars().take(120).collect();
                    div()
                        .id(SharedString::from(format!("desk-cue-v{}", vref.verse)))
                        .p(px(space::S2))
                        .rounded(px(radius::SM))
                        .cursor_pointer()
                        .bg(if active { palette.accent_soft } else { palette.paper })
                        .border_1()
                        .border_color(if active { palette.accent } else { palette.border })
                        .hover(move |s| if active { s } else { s.bg(palette.hover_wash(is_dark)) })
                        .on_click(move |_, _, cx| cb_c(PresenterEvent::JumpVerse(vref), cx))
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(space::S2))
                        .child(
                            div()
                                .w(px(24.0))
                                .flex_shrink_0()
                                .font_family(theme::UI_FONT)
                                .text_size(px(text::CAPTION.size))
                                .font_weight(FontWeight::BOLD)
                                .text_color(if active { palette.accent } else { palette.ink_3 })
                                .child(vref.verse.to_string()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family(theme::READING_FONT)
                                .text_size(px(text::SNIPPET_SM.size))
                                .text_color(if active { palette.ink } else { palette.ink_2 })
                                .child(preview),
                        )
                }))
                .into_any_element()
        }
    };

    let right_rail = div()
        .w(px(340.0))
        .min_w(px(280.0))
        .max_h(px(640.0))
        .p(px(space::S3))
        .rounded(px(radius::LG))
        .bg(palette.surface)
        .border_1()
        .border_color(palette.border)
        .flex()
        .flex_col()
        .gap(px(space::S3))
        .child(rail_tabs)
        .child(Divider::horizontal(palette))
        .child(rail_body);

    // Optional Exit Confirmation Scrim
    let confirm_modal = model.presenter.confirm_exit_open.then(|| {
        let cb_cancel = cb.clone();
        let cb_confirm = cb.clone();
        div()
            .absolute()
            .inset_0()
            .bg(palette.scrim)
            .flex()
            .items_center()
            .justify_center()
            .occlude()
            .child(
                div()
                    .w(px(400.0))
                    .p(px(space::S4))
                    .rounded(px(radius::LG))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .shadow(palette.shadows.modal.to_vec())
                    .flex()
                    .flex_col()
                    .gap(px(space::S3))
                    .child(
                        div()
                            .font_family(theme::READING_FONT)
                            .text_size(px(text::SUBTITLE.size))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.ink)
                            .child("End live presentation?"),
                    )
                    .child(
                        div()
                            .font_family(theme::UI_FONT)
                            .text_size(px(text::UI.size))
                            .text_color(palette.ink_2)
                            .child(if model.stt_recording {
                                "Exiting will close the Projector Window and stop & save your active sermon recording."
                            } else {
                                "Exiting will close the secondary Projector Window and return to the Bible reader."
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_end()
                            .gap(px(space::S2))
                            .child(
                                Button::new("desk-exit-cancel", "Keep Presenting", theme)
                                    .kind(ButtonKind::Secondary)
                                    .on_click(move |_, _, cx| cb_cancel(PresenterEvent::CancelExit, cx)),
                            )
                            .child(
                                Button::new("desk-exit-confirm", "End Presentation", theme)
                                    .kind(ButtonKind::Danger)
                                    .on_click(move |_, _, cx| cb_confirm(PresenterEvent::ConfirmExit, cx)),
                            ),
                    ),
            )
    });

    div()
        .id("operator-desk-root")
        .relative()
        .flex_1()
        .w_full()
        .min_h_0()
        .bg(palette.paper)
        .flex()
        .flex_col()
        .child(header)
        .when_some(batch_bar, |this, bar| this.child(bar))
        .child(
            div()
                .id("operator-desk-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p(px(space::S4))
                .flex()
                .flex_row()
                .flex_wrap()
                .items_start()
                .gap(px(space::S4))
                .child(left_column)
                .child(right_rail),
        )
        .when_some(confirm_modal, |this, modal| this.child(modal))
}
