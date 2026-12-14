//! `⌘T` Text Format popover for live reader typography, layout mode, and theme adjustments.

use std::rc::Rc;

use gpui::{App, FontWeight, IntoElement, div, prelude::*, px};

use crate::gpui_ui::primitives::{Button, ButtonKind, ButtonSize, Divider, SectionHeader};
use crate::gpui_ui::theme::{self, Palette, Theme, radius, reading, size, space, text};
use crate::reader::layout::{Mode, Typography};

/// Mutations emitted by the Text Format popover.
#[derive(Debug, Clone, PartialEq)]
pub enum FormatChange {
    SetTheme(Theme),
    FontSize(f32),
    FontReset,
    LineHeight(f32),
    Measure(f32),
    Mode(Mode),
    ToggleRedLetters,
    ToggleHeadings,
    ToggleVerseNumbers,
    Close,
}

/// Applies a [`FormatChange`] directly to `(Theme, Typography)`.
pub fn apply_format_change(theme: &mut Theme, typo: &mut Typography, change: &FormatChange) {
    match *change {
        FormatChange::SetTheme(t) => *theme = t,
        FormatChange::FontSize(sz) => typo.size = sz.clamp(14.0, 32.0),
        FormatChange::FontReset => {
            typo.size = reading::SIZE_DEFAULT;
            typo.line_height = reading::LINE_HEIGHT_RATIO;
            typo.measure = reading::MEASURE / reading::SIZE_DEFAULT;
        }
        FormatChange::LineHeight(lh) => typo.line_height = (lh * 10.0).round() / 10.0,
        FormatChange::Measure(m) => typo.measure = m.clamp(22.0, 48.0),
        FormatChange::Mode(m) => typo.mode = m,
        FormatChange::ToggleRedLetters => typo.red_letters = !typo.red_letters,
        FormatChange::ToggleHeadings => typo.headings = !typo.headings,
        FormatChange::ToggleVerseNumbers => typo.verse_numbers = !typo.verse_numbers,
        FormatChange::Close => {}
    }
    typo.line_height = typo.line_height.clamp(1.3, 2.0);
}

/// Renders the anchored `⌘T` Text Format popover card.
pub fn render_text_format_popover(
    current_theme: Theme,
    typo: &Typography,
    palette: &'static Palette,
    on_change: impl Fn(FormatChange, &mut App) + 'static,
) -> impl IntoElement {
    let is_dark = current_theme.is_dark();
    let cb = Rc::new(on_change);

    let size_cur = typo.size;
    let lh_cur = typo.line_height;
    let measure_cur = typo.measure;
    let mode_cur = typo.mode;
    let red_letters = typo.red_letters;
    let headings = typo.headings;
    let verse_numbers = typo.verse_numbers;

    div()
        .id("text-format-popover")
        .absolute()
        .top(px(space::S2))
        .right(px(space::S4))
        .w(px(size::POPOVER))
        .p(px(space::S4))
        .rounded(px(radius::MD))
        .bg(palette.surface)
        .border_1()
        .border_color(palette.border)
        .shadow(palette.shadows.popover.to_vec())
        .flex()
        .flex_col()
        .gap(px(space::S3))
        .occlude()
        // Header row
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .font_family(theme::UI_FONT)
                        .text_size(px(text::UI_TITLE.size))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.ink)
                        .child("Text & Layout"),
                )
                .child(
                    Button::new("fmt-reset", "Reset", current_theme)
                        .palette(palette, is_dark)
                        .kind(ButtonKind::Ghost)
                        .size(ButtonSize::Compact)
                        .on_click({
                            let cb = cb.clone();
                            move |_, _, cx| cb(FormatChange::FontReset, cx)
                        }),
                ),
        )
        // Theme switcher
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(space::S1 + 2.0))
                .child(SectionHeader::new("Appearance", palette))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(space::S2))
                        .children(Theme::ALL.into_iter().map(|t| {
                            let cb = cb.clone();
                            Button::new(format!("fmt-theme-{}", t.label()), t.label(), current_theme)
                                .palette(palette, is_dark)
                                .kind(ButtonKind::Secondary)
                                .size(ButtonSize::Compact)
                                .selected(t == current_theme)
                                .on_click(move |_, _, cx| cb(FormatChange::SetTheme(t), cx))
                        })),
                ),
        )
        .child(Divider::horizontal(palette))
        // Font size stepper
        .child(stepper_row(
            "Text Size",
            format!("{size_cur:.0} pt"),
            current_theme,
            palette,
            size_cur <= 14.0,
            size_cur >= 32.0,
            {
                let cb = cb.clone();
                move |cx| cb(FormatChange::FontSize(size_cur - 1.0), cx)
            },
            {
                let cb = cb.clone();
                move |cx| cb(FormatChange::FontSize(size_cur + 1.0), cx)
            },
        ))
        // Line spacing stepper
        .child(stepper_row(
            "Line Spacing",
            format!("{lh_cur:.1}×"),
            current_theme,
            palette,
            lh_cur <= 1.31,
            lh_cur >= 1.99,
            {
                let cb = cb.clone();
                move |cx| cb(FormatChange::LineHeight(lh_cur - 0.1), cx)
            },
            {
                let cb = cb.clone();
                move |cx| cb(FormatChange::LineHeight(lh_cur + 0.1), cx)
            },
        ))
        // Measure stepper
        .child(stepper_row(
            "Column Width",
            format!("{measure_cur:.0} em"),
            current_theme,
            palette,
            measure_cur <= 22.0,
            measure_cur >= 48.0,
            {
                let cb = cb.clone();
                move |cx| cb(FormatChange::Measure(measure_cur - 2.0), cx)
            },
            {
                let cb = cb.clone();
                move |cx| cb(FormatChange::Measure(measure_cur + 2.0), cx)
            },
        ))
        .child(Divider::horizontal(palette))
        // Reading Mode
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(space::S1 + 2.0))
                .child(SectionHeader::new("Layout Mode", palette))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(space::S2))
                        .child(
                            Button::new("fmt-mode-para", "Paragraph", current_theme)
                                .palette(palette, is_dark)
                                .kind(ButtonKind::Secondary)
                                .size(ButtonSize::Compact)
                                .selected(mode_cur == Mode::Paragraph)
                                .on_click({
                                    let cb = cb.clone();
                                    move |_, _, cx| cb(FormatChange::Mode(Mode::Paragraph), cx)
                                }),
                        )
                        .child(
                            Button::new("fmt-mode-vpl", "Verse per Line", current_theme)
                                .palette(palette, is_dark)
                                .kind(ButtonKind::Secondary)
                                .size(ButtonSize::Compact)
                                .selected(mode_cur == Mode::VersePerLine)
                                .on_click({
                                    let cb = cb.clone();
                                    move |_, _, cx| cb(FormatChange::Mode(Mode::VersePerLine), cx)
                                }),
                        ),
                ),
        )
        .child(Divider::horizontal(palette))
        // Scripture feature toggles
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(space::S2))
                .child(
                    Button::new("fmt-red", "Red Letters", current_theme)
                        .palette(palette, is_dark)
                        .kind(ButtonKind::Secondary)
                        .size(ButtonSize::Compact)
                        .selected(red_letters)
                        .on_click({
                            let cb = cb.clone();
                            move |_, _, cx| cb(FormatChange::ToggleRedLetters, cx)
                        }),
                )
                .child(
                    Button::new("fmt-headings", "Headings", current_theme)
                        .palette(palette, is_dark)
                        .kind(ButtonKind::Secondary)
                        .size(ButtonSize::Compact)
                        .selected(headings)
                        .on_click({
                            let cb = cb.clone();
                            move |_, _, cx| cb(FormatChange::ToggleHeadings, cx)
                        }),
                )
                .child(
                    Button::new("fmt-vnums", "Verse Numbers", current_theme)
                        .palette(palette, is_dark)
                        .kind(ButtonKind::Secondary)
                        .size(ButtonSize::Compact)
                        .selected(verse_numbers)
                        .on_click(move |_, _, cx| cb(FormatChange::ToggleVerseNumbers, cx)),
                ),
        )
}

#[allow(clippy::too_many_arguments)]
fn stepper_row(
    label: &'static str,
    value: String,
    theme: Theme,
    palette: &'static Palette,
    min_disabled: bool,
    max_disabled: bool,
    on_dec: impl Fn(&mut App) + 'static,
    on_inc: impl Fn(&mut App) + 'static,
) -> impl IntoElement {
    let is_dark = theme.is_dark();
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .child(
            div()
                .font_family(theme::UI_FONT)
                .text_size(px(text::UI.size))
                .text_color(palette.ink)
                .child(label),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(space::S2))
                .child(
                    Button::new(format!("dec-{label}"), "−", theme)
                        .palette(palette, is_dark)
                        .kind(ButtonKind::Secondary)
                        .size(ButtonSize::Compact)
                        .disabled(min_disabled)
                        .on_click(move |_, _, cx| on_dec(cx)),
                )
                .child(
                    div()
                        .w(px(52.0))
                        .text_center()
                        .font_family(theme::UI_FONT)
                        .text_size(px(text::SMALL.size))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.ink_2)
                        .child(value),
                )
                .child(
                    Button::new(format!("inc-{label}"), "+", theme)
                        .palette(palette, is_dark)
                        .kind(ButtonKind::Secondary)
                        .size(ButtonSize::Compact)
                        .disabled(max_disabled)
                        .on_click(move |_, _, cx| on_inc(cx)),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_changes_clamp_and_reset_cleanly() {
        let mut theme = Theme::Light;
        let mut typo = Typography::default();
        apply_format_change(&mut theme, &mut typo, &FormatChange::SetTheme(Theme::Dark));
        assert_eq!(theme, Theme::Dark);

        apply_format_change(&mut theme, &mut typo, &FormatChange::FontSize(99.0));
        assert_eq!(typo.size, 32.0);
        apply_format_change(&mut theme, &mut typo, &FormatChange::LineHeight(2.8));
        assert_eq!(typo.line_height, 2.0);
        apply_format_change(&mut theme, &mut typo, &FormatChange::Mode(Mode::VersePerLine));
        assert_eq!(typo.mode, Mode::VersePerLine);
        apply_format_change(&mut theme, &mut typo, &FormatChange::ToggleHeadings);
        assert!(!typo.headings);

        apply_format_change(&mut theme, &mut typo, &FormatChange::FontReset);
        assert_eq!(typo.size, reading::SIZE_DEFAULT);
        assert_eq!(typo.line_height, reading::LINE_HEIGHT_RATIO);
    }
}
