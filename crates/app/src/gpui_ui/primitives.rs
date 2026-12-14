//! Small, composable `RenderOnce` GPUI primitives driven directly by `design-tokens.json`.
//!
//! Keeps styling consistent across the titlebar, reader, sidebar, study pages, presenter console,
//! and settings without pulling in a bloated third-party widget kit.

use std::rc::Rc;

use gpui::{
    AnyElement, App, ClickEvent, Div, ElementId, Hsla, IntoElement, RenderOnce, SharedString, Window, div,
    linear_color_stop, linear_gradient, prelude::*, px,
};

use super::theme::{Palette, Theme, radius, size, space, text, titlebar};

/// Visual hierarchy for [`Button`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ButtonKind {
    Primary,
    #[default]
    Secondary,
    Ghost,
    Danger,
}

/// Control height preset for [`Button`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ButtonSize {
    Compact,
    #[default]
    Regular,
    Large,
}

type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// Reusable token-driven button primitive (`RenderOnce`).
#[derive(IntoElement)]
pub struct Button {
    id: ElementId,
    label: SharedString,
    kind: ButtonKind,
    size: ButtonSize,
    palette: &'static Palette,
    is_dark: bool,
    selected: bool,
    disabled: bool,
    leading: Option<SharedString>,
    trailing: Option<SharedString>,
    on_click: Option<ClickHandler>,
}

impl Button {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>, theme: Theme) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            kind: ButtonKind::Secondary,
            size: ButtonSize::Regular,
            palette: super::theme::active_palette(theme),
            is_dark: theme.is_dark(),
            selected: false,
            disabled: false,
            leading: None,
            trailing: None,
            on_click: None,
        }
    }

    pub fn palette(mut self, palette: &'static Palette, is_dark: bool) -> Self {
        self.palette = palette;
        self.is_dark = is_dark;
        self
    }

    pub fn kind(mut self, kind: ButtonKind) -> Self {
        self.kind = kind;
        self
    }

    pub fn size(mut self, size: ButtonSize) -> Self {
        self.size = size;
        self
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn leading(mut self, text: impl Into<SharedString>) -> Self {
        self.leading = Some(text.into());
        self
    }

    pub fn trailing(mut self, text: impl Into<SharedString>) -> Self {
        self.trailing = Some(text.into());
        self
    }

    pub fn on_click(mut self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Button {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let p = self.palette;
        let height = match self.size {
            ButtonSize::Compact => px(size::CONTROL_SM),
            ButtonSize::Regular => px(size::CONTROL),
            ButtonSize::Large => px(size::CONTROL_LG),
        };
        let pad_x = match self.size {
            ButtonSize::Compact => px(space::S2),
            ButtonSize::Regular => px(space::S3),
            ButtonSize::Large => px(space::S4),
        };
        let (bg, fg, border, hover_bg, with_shadow) = match self.kind {
            ButtonKind::Primary => (p.accent, p.on_accent, p.accent, p.accent.opacity(0.9), true),
            ButtonKind::Danger => (p.danger, p.on_accent, p.danger, p.danger.opacity(0.9), true),
            ButtonKind::Secondary => {
                if self.selected {
                    (p.accent_soft, p.accent, p.accent.opacity(0.35), p.accent_soft, false)
                } else {
                    (p.surface, p.ink, p.border, p.fill, true)
                }
            }
            ButtonKind::Ghost => {
                if self.selected {
                    (p.accent_soft, p.accent, gpui::transparent_black(), p.accent_soft, false)
                } else {
                    (
                        gpui::transparent_black(),
                        p.ink,
                        gpui::transparent_black(),
                        p.hover_wash(self.is_dark),
                        false,
                    )
                }
            }
        };

        let mut el = div()
            .id(self.id)
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(px(space::S1 + 2.0))
            .h(height)
            .px(pad_x)
            .rounded(px(radius::SM))
            .bg(bg)
            .text_color(fg)
            .font_family(super::theme::UI_FONT)
            .text_size(px(text::UI.size))
            .line_height(px(text::UI.line_height))
            .font_weight(if self.selected || self.kind == ButtonKind::Primary {
                gpui::FontWeight::SEMIBOLD
            } else {
                gpui::FontWeight::MEDIUM
            })
            .border_1()
            .border_color(border)
            .whitespace_nowrap();

        if with_shadow {
            el = el.shadow(p.shadows.control.to_vec());
        }

        if self.disabled {
            el = el.opacity(super::theme::state::DISABLED_OPACITY);
        } else {
            el = el.cursor_pointer().hover(move |s| s.bg(hover_bg));
            if let Some(handler) = self.on_click {
                el = el.on_click(move |event, window, cx| handler(event, window, cx));
            }
        }

        if let Some(leading) = self.leading {
            el = el.child(div().text_color(fg.opacity(0.85)).child(leading));
        }
        el = el.child(self.label);
        if let Some(trailing) = self.trailing {
            el = el.child(div().text_color(fg.opacity(0.7)).child(trailing));
        }
        el
    }
}

/// Toolbar glass capsule pill (`titlebar::CAPSULE_HEIGHT` = 32 pt, `CAPSULE_RADIUS` = 16 pt).
#[derive(IntoElement)]
pub struct Capsule {
    id: ElementId,
    palette: &'static Palette,
    is_dark: bool,
    active: bool,
    children: Vec<AnyElement>,
    on_click: Option<ClickHandler>,
}

impl Capsule {
    pub fn new(id: impl Into<ElementId>, palette: &'static Palette, is_dark: bool) -> Self {
        Self { id: id.into(), palette, is_dark, active: false, children: Vec::new(), on_click: None }
    }

    pub fn active(mut self, active: bool) -> Self {
        self.active = active;
        self
    }

    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }

    pub fn on_click(mut self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Capsule {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let p = self.palette;
        let bg = if self.active { p.accent_soft } else { p.glass };
        let fg = if self.active { p.accent } else { p.ink };
        let hover_bg = if self.active { p.accent_soft } else { p.hover_wash(self.is_dark).blend(p.glass) };

        let mut el = div()
            .id(self.id)
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(px(space::S1 + 2.0))
            .h(px(titlebar::CAPSULE_HEIGHT))
            .px(px(space::S3))
            .rounded(px(titlebar::CAPSULE_RADIUS))
            .bg(bg)
            .text_color(fg)
            .font_family(super::theme::UI_FONT)
            .text_size(px(text::UI_STRONG.size))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .border_1()
            .border_color(if self.active { p.accent.opacity(0.3) } else { p.border })
            .shadow(p.shadows.control.to_vec())
            .whitespace_nowrap();

        if let Some(handler) = self.on_click {
            el = el
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(move |event, window, cx| handler(event, window, cx));
        }

        el.children(self.children)
    }
}

/// Compact pill badge (translation codes, counts, live status).
#[derive(IntoElement)]
pub struct Badge {
    label: SharedString,
    bg: Hsla,
    fg: Hsla,
}

impl Badge {
    pub fn subtle(label: impl Into<SharedString>, p: &Palette) -> Self {
        Self { label: label.into(), bg: p.fill, fg: p.ink_2 }
    }

    pub fn accent(label: impl Into<SharedString>, p: &Palette) -> Self {
        Self { label: label.into(), bg: p.accent_soft, fg: p.accent }
    }

    pub fn danger(label: impl Into<SharedString>, p: &Palette) -> Self {
        Self { label: label.into(), bg: p.danger.opacity(0.14), fg: p.danger }
    }
}

impl RenderOnce for Badge {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .justify_center()
            .px(px(space::S2))
            .py(px(2.0))
            .rounded(px(radius::PILL))
            .bg(self.bg)
            .text_color(self.fg)
            .font_family(super::theme::UI_FONT)
            .text_size(px(text::CAPTION.size))
            .line_height(px(text::CAPTION.line_height))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .whitespace_nowrap()
            .child(self.label)
    }
}

/// Hairline separator driven by `p.separator`.
#[derive(IntoElement)]
pub struct Divider {
    color: Hsla,
    vertical: bool,
    length: Option<f32>,
}

impl Divider {
    pub fn horizontal(p: &Palette) -> Self {
        Self { color: p.separator, vertical: false, length: None }
    }

    pub fn vertical(p: &Palette, height: f32) -> Self {
        Self { color: p.separator, vertical: true, length: Some(height) }
    }
}

impl RenderOnce for Divider {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        if self.vertical {
            let mut d = div().w(px(1.0)).bg(self.color).flex_shrink_0();
            if let Some(h) = self.length {
                d = d.h(px(h));
            } else {
                d = d.h_full();
            }
            d
        } else {
            div().h(px(1.0)).w_full().bg(self.color).flex_shrink_0()
        }
    }
}

/// Uppercase section label (`text::LABEL`, 11/16 semibold, tertiary ink).
#[derive(IntoElement)]
pub struct SectionHeader {
    label: SharedString,
    color: Hsla,
}

impl SectionHeader {
    pub fn new(label: impl Into<SharedString>, p: &Palette) -> Self {
        Self { label: label.into().to_uppercase().into(), color: p.ink_3 }
    }
}

impl RenderOnce for SectionHeader {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        div()
            .font_family(super::theme::UI_FONT)
            .text_size(px(text::LABEL.size))
            .line_height(px(text::LABEL.line_height))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(self.color)
            .child(self.label)
    }
}

/// Keyboard shortcut keycap chip (`⌘`, `K`, `⇧`, etc.).
#[derive(IntoElement)]
pub struct Keycap {
    label: SharedString,
    palette: &'static Palette,
}

impl Keycap {
    pub fn new(label: impl Into<SharedString>, palette: &'static Palette) -> Self {
        Self { label: label.into(), palette }
    }
}

impl RenderOnce for Keycap {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let p = self.palette;
        div()
            .flex()
            .items_center()
            .justify_center()
            .min_w(px(20.0))
            .h(px(20.0))
            .px(px(5.0))
            .rounded(px(radius::XS))
            .bg(p.fill)
            .border_1()
            .border_color(p.border)
            .font_family(super::theme::UI_FONT)
            .text_size(px(text::CAPTION.size))
            .line_height(px(text::CAPTION.line_height))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(p.ink_2)
            .child(self.label)
    }
}

/// Edge for a GPU-native [`FadeMask`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FadeEdge {
    Top,
    Bottom,
}

/// GPU-native top or bottom linear-gradient fade mask overlaid on scrolling views
/// (reader, presenter verse wheel, sidebars) so text dissolves smoothly at the edges.
///
/// Positioned `absolute` with no hit handlers so wheel/scroll and pointer clicks pass through.
#[derive(IntoElement)]
pub struct FadeMask {
    edge: FadeEdge,
    color: Hsla,
    height: f32,
}

impl FadeMask {
    pub fn top(color: Hsla, height: f32) -> Self {
        Self { edge: FadeEdge::Top, color, height }
    }

    pub fn bottom(color: Hsla, height: f32) -> Self {
        Self { edge: FadeEdge::Bottom, color, height }
    }
}

impl RenderOnce for FadeMask {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let opaque = self.color.opacity(1.0);
        let transparent = self.color.opacity(0.0);
        let angle = match self.edge {
            // 180 deg = top to bottom: solid at top edge (0.0), transparent at bottom (1.0).
            FadeEdge::Top => 180.0,
            // 0 deg = bottom to top: solid at bottom edge (0.0), transparent at top (1.0).
            FadeEdge::Bottom => 0.0,
        };
        let mut el = div().absolute().left_0().right_0().h(px(self.height)).bg(linear_gradient(
            angle,
            linear_color_stop(opaque, 0.0),
            linear_color_stop(transparent, 1.0),
        ));
        el = match self.edge {
            FadeEdge::Top => el.top_0(),
            FadeEdge::Bottom => el.bottom_0(),
        };
        el
    }
}

/// Helper for building a surface container with token radius, border, and elevation shadow.
pub fn surface_card(p: &Palette) -> Div {
    div()
        .bg(p.surface)
        .rounded(px(radius::MD))
        .border_1()
        .border_color(p.border)
        .shadow(p.shadows.panel.to_vec())
}

#[cfg(test)]
mod tests {
    use gpui::{Context, Render, TestAppContext, VisualTestContext, Window};

    use super::*;

    struct PrimitivesHarness {
        clicks: usize,
    }

    impl Render for PrimitivesHarness {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let p = super::super::theme::palette(Theme::Light, super::super::theme::Accent::Ink);
            let entity = cx.entity().clone();
            div()
                .relative()
                .size_full()
                .flex()
                .flex_col()
                .gap(px(space::S3))
                .p(px(space::S4))
                .bg(p.paper)
                .child(SectionHeader::new("Controls", p))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(space::S2))
                        .child(
                            Button::new("primary-btn", "Continue", Theme::Light)
                                .kind(ButtonKind::Primary)
                                .on_click(move |_, _, cx| {
                                    entity.update(cx, |this, cx| {
                                        this.clicks += 1;
                                        cx.notify();
                                    });
                                }),
                        )
                        .child(Capsule::new("pill", p, false).child("John 3"))
                        .child(Badge::accent("KJV", p))
                        .child(Keycap::new("⌘", p))
                        .child(Keycap::new("K", p)),
                )
                .child(Divider::horizontal(p))
                .child(FadeMask::top(p.paper, 24.0))
                .child(FadeMask::bottom(p.paper, 24.0))
        }
    }

    #[gpui::test]
    async fn primitives_render_in_gpui_window(cx: &mut TestAppContext) {
        let window = cx
            .update(|cx| {
                super::super::theme::register_fonts(cx).unwrap();
                cx.open_window(Default::default(), |_, cx| cx.new(|_| PrimitivesHarness { clicks: 0 }))
            })
            .await
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let root = window.root(&mut cx).unwrap();
        assert_eq!(root.read_with(&cx, |h, _| h.clicks), 0);
    }
}
