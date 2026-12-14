use super::*;
use std::time::Duration;

impl BibleAppShell {
    pub(super) fn attach_lifecycle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focused = window.is_window_active();
        cx.observe_window_activation(window, |s, w, cx| {
            s.focused = w.is_window_active();
            s.update_session(cx);
            if !s.focused {
                s.save_settings();
            }
        })
        .detach();
        cx.on_app_quit(|s, _| {
            s.shutdown();
            async {}
        })
        .detach();
        cx.on_release(|s, _| s.shutdown()).detach();
    }

    pub(super) fn shutdown(&mut self) {
        self.end_session();
        self.save_settings();
        if self.stt.is_recording() {
            self.stt.stop_recording();
        }
    }

    pub(super) fn end_session(&mut self) {
        self.session_timer = None;
        if let Some(b) = &mut self.backend {
            self.reading_tracker.finish_at(self.started_at.elapsed().as_secs_f64(), &mut b.study);
        }
    }

    pub(super) fn update_session(&mut self, cx: &mut Context<Self>) {
        if !self.focused
            || self.active_page != Page::Reader
            || self.settings_ui.open
            || self.is_presenter_active(cx)
            || self.onboarding.open
        {
            self.end_session();
            return;
        }
        let Some(b) = &mut self.backend else { return };
        let had_error = self.reading_tracker.save_error.is_some();
        self.reading_tracker.tick(
            self.started_at.elapsed().as_secs_f64(),
            true,
            self.active_chapter,
            self.active_verse,
            &b.settings.translation,
            &b.library,
            &mut b.study,
        );
        if self.reading_tracker.save_error.is_some() != had_error {
            cx.notify();
        }
        if self.session_timer.is_none() {
            self.session_timer = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(20)).await;
                    if this.update(cx, |s, cx| s.update_session(cx)).is_err() {
                        break;
                    }
                }
            }));
        }
    }

    pub(super) fn schedule_position_save(&mut self, cx: &mut Context<Self>) {
        const DELAY: Duration = Duration::from_millis(500);
        if self.position_save.replace(Instant::now() + DELAY).is_some() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let mut wait = DELAY;
            loop {
                cx.background_executor().timer(wait).await;
                let Ok(Some(remaining)) = this.update(cx, |s, cx| {
                    let deadline = s.position_save?;
                    if let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
                        return Some(remaining);
                    }
                    s.position_save = None;
                    s.save_settings();
                    if s.backend.as_ref().is_some_and(|b| b.save_error.is_some()) {
                        cx.notify();
                    }
                    None
                }) else {
                    break;
                };
                wait = remaining;
            }
        })
        .detach();
    }

    pub(super) fn retry_init(&mut self, cx: &mut Context<Self>) {
        if self.startup_error.take().is_none() {
            return;
        }
        let tx = self.wake_tx.clone();
        let generation = self.online_gen.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    crate::app::initialize(
                        crate::data_dir(),
                        Arc::new(move || {
                            crate::app::bump(&generation);
                            if let Some(tx) = &tx {
                                let _ = tx.try_send(WakeEvent::OnlineUpdated);
                            }
                        }),
                    )
                })
                .await;
            let _ = this.update(cx, |s, cx| match result {
                Ok(init) => s.apply_init(init, cx),
                Err(e) => {
                    s.startup_error = Some(format!("{e:#}"));
                    cx.notify();
                }
            });
        })
        .detach();
    }
}
