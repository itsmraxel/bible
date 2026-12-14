//! Dedicated native OS Projector Window opened via GPUI's `cx.open_window(...)`.
//!
//! Observes the exact same `Entity<PresenterModel>` as the main window's Operator Desk so every
//! verse step, translation switch, stage theme change, blackout toggle, and spring roll frame
//! stays in instantaneous lockstep — replacing egui's secondary viewport workaround completely.

use gpui::{
    App, Context, Entity, FocusHandle, Focusable, IntoElement, KeyDownEvent, Render, Window,
    WindowBounds, WindowOptions, Bounds, div, prelude::*, px, size,
};

use crate::gpui_ui::theme;

use super::stage::render_stage_surface;
use super::{PresenterCallback, PresenterEvent, PresenterModel};

/// Root GPUI view for the chromeless secondary OS Projector Window (`Bible — Projector`).
pub struct ProjectorWindow {
    focus_handle: FocusHandle,
    model: Entity<PresenterModel>,
    on_event: PresenterCallback,
    _observer: gpui::Subscription,
}

impl ProjectorWindow {
    pub fn new(
        model: Entity<PresenterModel>,
        on_event: PresenterCallback,
        cx: &mut Context<Self>,
    ) -> Self {
        let observer = cx.observe(&model, |_, _, cx| cx.notify());
        Self { focus_handle: cx.focus_handle(), model, on_event, _observer: observer }
    }

    /// Standard chromeless `WindowOptions` for the secondary OS Projector Window.
    pub fn window_options(cx: &App) -> WindowOptions {
        let bounds = Bounds::centered(None, size(px(1280.0), px(720.0)), cx);
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("Hephzibah Bible — Projector".into()),
                appears_transparent: true,
                traffic_light_position: None,
            }),
            focus: false,
            show: true,
            app_id: Some("hephzibah-bible-projector".into()),
            window_min_size: Some(size(px(480.0), px(300.0))),
            ..Default::default()
        }
    }
}

impl Focusable for ProjectorWindow {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Drop for ProjectorWindow {
    fn drop(&mut self) {
        // Window teardown is also notified via `on_window_closed`; keep drop infallible.
    }
}

impl Render for ProjectorWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Sync fullscreen state when requested from the Operator Desk before borrowing `model` for render.
        let pending_fs = self.model.read(cx).pending_projector_fullscreen;
        if let Some(want_fs) = pending_fs {
            let is_fs = window.is_fullscreen();
            if want_fs != is_fs {
                window.toggle_fullscreen();
            }
            let model_entity = self.model.clone();
            cx.defer(move |cx| {
                model_entity.update(cx, |m, _| {
                    m.pending_projector_fullscreen = None;
                    m.presenter.projector_fullscreen = want_fs;
                });
            });
        }

        let model = self.model.read(cx);
        let palette = theme::active_palette(model.app_theme);
        let cb_stage = self.on_event.clone();
        let cb_keys = self.on_event.clone();

        div()
            .id("projector-window-root")
            .track_focus(&self.focus_handle)
            .size_full()
            .on_key_down(move |ev: &KeyDownEvent, window, cx| {
                match ev.keystroke.key.as_str() {
                    "down" | "right" | "space" | "pagedown" => {
                        cx.stop_propagation();
                        cb_keys(PresenterEvent::StepNext, cx);
                    }
                    "up" | "left" | "pageup" => {
                        cx.stop_propagation();
                        cb_keys(PresenterEvent::StepPrev, cx);
                    }
                    "b" => {
                        cx.stop_propagation();
                        cb_keys(PresenterEvent::ToggleBlackout, cx);
                    }
                    "t" => {
                        cx.stop_propagation();
                        cb_keys(PresenterEvent::CycleStageTheme, cx);
                    }
                    "f" => {
                        cx.stop_propagation();
                        window.toggle_fullscreen();
                        cb_keys(PresenterEvent::SyncProjectorFullscreen(!window.is_fullscreen()), cx);
                    }
                    "escape" => {
                        cx.stop_propagation();
                        cb_keys(PresenterEvent::CloseProjectorWindow, cx);
                    }
                    _ => {}
                }
            })
            .child(render_stage_surface(model, false, false, palette, move |ev, cx| {
                cb_stage(ev, cx);
            }))
    }
}
