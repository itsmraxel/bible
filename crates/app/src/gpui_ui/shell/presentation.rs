use super::*;

impl BibleAppShell {
    // -------------------------------------------------------------------------
    // M4: Live Presenter, Native Projector Window, Local STT & Sermon Recording
    // -------------------------------------------------------------------------

    pub(super) fn stt_wake_callback(&self) -> Arc<dyn Fn() + Send + Sync> {
        let tx = self.wake_tx.clone();
        Arc::new(move || {
            if let Some(tx) = &tx {
                let _ = tx.try_send(WakeEvent::Stt);
            }
        })
    }

    pub(super) fn sermon_live_status(&self) -> SermonLiveStatus {
        let (batch_summary, batch_fraction) = match self.stt.batch_progress() {
            Some(bp) => (Some(bp.summary()), bp.fraction()),
            None => (None, 0.0),
        };
        SermonLiveStatus {
            is_recording: self.stt.is_recording(),
            recording_elapsed_secs: self.stt.recording_elapsed_secs(),
            recording_parts: self.stt.recording_part_count(),
            batch_summary,
            batch_fraction,
            active_batch_dir: self.stt.active_batch_dir().map(PathBuf::from),
        }
    }

    pub fn is_presenter_active(&self, cx: &App) -> bool {
        self.presenter_model.read(cx).presenter.active
    }

    pub fn sync_presenter_snapshot(&mut self, cx: &mut Context<Self>) {
        self.refresh_presenter(true, cx);
    }

    pub(super) fn refresh_presenter(&mut self, stage_changed: bool, cx: &mut Context<Self>) {
        let online_gen = self.online_gen.load(Ordering::Relaxed);
        if let Some(b) = &self.backend {
            let stt = &mut self.stt;
            self.presenter_model.update(cx, |m, cx| {
                m.sync_snapshot(&b.library, &b.settings, stt, online_gen);
                if stage_changed {
                    cx.notify();
                }
            });
        }
    }

    pub(super) fn ensure_presenter_poll_loop(&mut self, cx: &mut Context<Self>) {
        if self.presenter_poll_active {
            return;
        }
        let need_poll = self.stt.needs_background_poll();
        if !need_poll {
            return;
        }
        self.presenter_poll_active = true;
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(45)).await;
                let keep_going = weak
                    .update(cx, |shell, cx| {
                        shell.poll_presenter_engines(cx);
                        let still = shell.stt.needs_background_poll();
                        if !still {
                            shell.presenter_poll_active = false;
                        }
                        still
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn enter_presenter(
        &mut self,
        verse: bible_core::VerseRef,
        projector_window: bool,
        cx: &mut Context<Self>,
    ) {
        self.active_popover = ActivePopover::None;
        self.palette.close();
        let now = self.presenter_model.read(cx).elapsed_now();
        self.presenter_model.update(cx, |m, cx| {
            m.presenter.enter_gpui(verse, projector_window, now);
            cx.notify();
        });
        if projector_window {
            self.open_projector_window(cx);
        }
        self.sync_presenter_snapshot(cx);
        self.ensure_presenter_poll_loop(cx);
        self.sync_menus(cx);
        cx.notify();
        self.update_session(cx);
    }

    pub fn toggle_presenter(
        &mut self,
        verse: bible_core::VerseRef,
        projector_window: bool,
        cx: &mut Context<Self>,
    ) {
        if self.is_presenter_active(cx) {
            self.handle_presenter_event(PresenterEvent::RequestExit, cx);
        } else {
            self.enter_presenter(verse, projector_window, cx);
        }
    }

    pub(super) fn on_toggle_presenter(
        &mut self,
        _: &actions::TogglePresenter,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let vref = bible_core::VerseRef::new(
            self.active_chapter.book(),
            self.active_chapter.chapter(),
            self.active_verse,
        );
        self.toggle_presenter(vref, false, cx);
    }

    pub(super) fn on_toggle_projector_window(
        &mut self,
        _: &actions::ToggleProjectorWindow,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.handle_presenter_event(PresenterEvent::ToggleProjectorWindow, cx);
    }

    pub(super) fn on_toggle_focus(
        &mut self,
        _: &actions::ToggleFocus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_mode = !self.focus_mode;
        if self.focus_mode {
            self.active_popover = ActivePopover::None;
        }
        if !cfg!(test) && window.is_fullscreen() != self.focus_mode {
            window.toggle_fullscreen();
        }
        self.sync_menus(cx);
        cx.notify();
    }

    pub(super) fn open_projector_window(&mut self, cx: &mut Context<Self>) {
        let open_gen = {
            let m = self.presenter_model.read(cx);
            if m.projector_handle.is_some() || m.projector_opening {
                return;
            }
            m.projector_open_gen.wrapping_add(1)
        };
        self.presenter_model.update(cx, |m, _| {
            m.projector_open_gen = open_gen;
            m.projector_opening = true;
        });
        let model = self.presenter_model.clone();
        let shell_weak = cx.entity().downgrade();
        let options = ProjectorWindow::window_options(cx);
        let on_event: PresenterCallback = Rc::new(move |ev, cx| {
            let _ = shell_weak.update(cx, |shell, cx| shell.handle_presenter_event(ev, cx));
        });
        let shell_close = cx.entity().downgrade();
        let model_store = self.presenter_model.clone();
        cx.spawn(async move |_this, cx| {
            let task = cx.update(|cx| {
                cx.open_window(options, move |window, cx| {
                    window.on_window_should_close(cx, move |_, cx| {
                        let _ = shell_close.update(cx, |shell, cx| {
                            shell.handle_presenter_event(PresenterEvent::CloseProjectorWindow, cx);
                        });
                        true
                    });
                    cx.new(|cx| ProjectorWindow::new(model.clone(), on_event.clone(), cx))
                })
            });
            match task.await {
                Ok(handle) => {
                    let stale = cx.update(|cx| {
                        model_store.update(cx, |m, cx| {
                            if m.projector_open_gen != open_gen || !m.projector_opening {
                                return true;
                            }
                            m.projector_opening = false;
                            m.projector_handle = Some(handle);
                            m.presenter.projector_window = true;
                            cx.notify();
                            false
                        })
                    });
                    if stale {
                        cx.update(|cx| {
                            let _ = handle.update(cx, |_, window, _| window.remove_window());
                        });
                    }
                }
                Err(_) => {
                    cx.update(|cx| {
                        model_store.update(cx, |m, _| {
                            if m.projector_open_gen == open_gen {
                                m.projector_opening = false;
                            }
                        });
                    });
                }
            }
        })
        .detach();
    }

    pub(super) fn close_projector_window(&mut self, cx: &mut Context<Self>) {
        let handle = self.presenter_model.update(cx, |m, cx| {
            m.projector_open_gen = m.projector_open_gen.wrapping_add(1);
            m.projector_opening = false;
            m.presenter.projector_window = false;
            m.presenter.projector_fullscreen = false;
            m.pending_projector_fullscreen = None;
            cx.notify();
            m.projector_handle.take()
        });
        if let Some(handle) = handle {
            let _ = handle.update(cx, |_, window, _| {
                window.remove_window();
            });
        }
    }

    pub(super) fn toggle_sermon_recording(&mut self, cx: &mut Context<Self>) {
        let mut toast: Option<String> = None;
        if let Some(b) = &self.backend {
            let wake = self.stt_wake_callback();
            if self.stt.is_recording() {
                let summary = self.stt.stop_recording_with_handoff(
                    b.library.data_dir(),
                    b.settings.stt_model,
                    b.settings.sermon_auto_clean_transcribe,
                    move || wake(),
                );
                self.presenter_model.update(cx, |m, _| m.presenter.clear_last_logged_verse());
                self.refresh_catalog(cx);
                self.report_audio_loss(cx);
                toast = Some(match summary {
                    Some(_) => "Stopped and saved sermon recording".into(),
                    None => self
                        .stt
                        .session_recorder
                        .last_notice
                        .clone()
                        .unwrap_or_else(|| "Recording stopped without saving audio".into()),
                });
            } else {
                self.presenter_model.update(cx, |m, _| m.presenter.clear_last_logged_verse());
                self.stt.start_recording(
                    b.library.data_dir(),
                    b.settings.stt_model,
                    b.settings.stt_source_mode,
                    b.settings.stt_device.as_deref(),
                    move || wake(),
                );
                toast = Some(if self.stt.is_recording() {
                    "Started sermon recording".into()
                } else {
                    match &self.stt.status {
                        crate::stt::engine::SttStatus::Error(e) => {
                            format!("Could not start recording: {e}")
                        }
                        _ => "Could not start sermon recording".into(),
                    }
                });
            }
        }
        if let Some(msg) = toast {
            self.push_toast(msg, cx);
        }
        self.sync_presenter_snapshot(cx);
        self.ensure_presenter_poll_loop(cx);
        cx.notify();
    }

    pub(super) fn on_presenter_jump_input(
        &mut self,
        _input: Entity<TextInput>,
        event: &TextInputEvent,
        cx: &mut Context<Self>,
    ) {
        if let TextInputEvent::Submit(raw) = event {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return;
            }
            if let Some(parsed) = bible_core::reference::parse(trimmed) {
                let target =
                    bible_core::VerseRef::new(parsed.book, parsed.chapter, parsed.verse.unwrap_or(1));
                self.presenter_jump_input.update(cx, |i, cx| i.set_value("", cx));
                self.handle_presenter_event(PresenterEvent::JumpVerse(target), cx);
            } else {
                // Non-reference query falls back to Verify search rail cleanly.
                let q = trimmed.to_string();
                self.presenter_jump_input.update(cx, |i, cx| i.set_value("", cx));
                self.presenter_search_input.update(cx, |i, cx| i.set_value(q, cx));
                self.presenter_model.update(cx, |m, cx| {
                    m.operator_tab = OperatorTab::Verify;
                    cx.notify();
                });
            }
        }
    }

    pub(super) fn poll_presenter_engines(&mut self, cx: &mut Context<Self>) {
        let batch = self.stt.active_batch_dir().is_some();
        let recording = self.stt.is_recording();
        let transcripts = self.stt.poll();
        if (batch && self.stt.active_batch_dir().is_none()) || (recording && !self.stt.is_recording()) {
            self.refresh_catalog(cx);
        }
        self.report_audio_loss(cx);
        let vad_speaking = self.stt.vad_speaking;
        let vad_silence_ms = self.stt.vad_silence_ms;
        let is_listening = self.stt.is_active();
        let wake = self.stt_wake_callback();

        // Give speech priority over the optional semantic index.
        if self.is_presenter_active(cx)
            && let Some(b) = &self.backend
            && matches!(self.stt.status, crate::stt::engine::SttStatus::Listening { .. })
            && !self.stt.semantic.is_ready()
            && !self.stt.semantic.is_busy()
            && !matches!(self.stt.semantic.status, crate::semantic::SemanticStatus::Error(_))
            && crate::stt::hardware::recent_available_mib().is_none_or(|mib| mib >= 1024)
            && crate::semantic::is_model_installed(b.library.data_dir())
        {
            let wake_sem = wake.clone();
            self.stt.semantic.ensure_loaded(b.library.data_dir(), move || wake_sem());
        }

        let stage_key = |m: &PresenterModel| {
            (m.presenter.verse, m.presenter.blackout, m.presenter.show_next_preview, m.presenter.stage_theme)
        };
        let before = stage_key(self.presenter_model.read(cx));
        let old_translation = self.settings().map(|s| s.translation.clone());
        let mut switched_trans: Option<String> = None;
        if self.is_presenter_active(cx)
            && let Some(b) = &mut self.backend
        {
            let now = self.presenter_model.read(cx).elapsed_now();
            let semantic = &mut self.stt.semantic;
            self.presenter_model.update(cx, |m, _| {
                let mut actions = Vec::new();
                for (text, is_final) in transcripts {
                    m.presenter.process_transcript_with_wakeup(
                        &b.library,
                        &mut b.settings,
                        Some(semantic),
                        Some(wake.clone()),
                        &text,
                        is_final,
                        now,
                        &mut actions,
                    );
                }
                if is_listening {
                    m.presenter.poll_vad_breath(&b.library, &b.settings, vad_speaking, vad_silence_ms, now);
                }
                m.presenter.poll_pending_voice_paraphrase_gpui(&b.library, &b.settings, semantic, now);
                for act in actions {
                    if let crate::actions::Action::SetTranslation(id) = act {
                        switched_trans = Some(id);
                    }
                }
            });
            if let Some(id) = switched_trans {
                b.settings.translation = id;
                b.save();
            }
        }
        if self.is_presenter_active(cx) {
            let changed = before != stage_key(self.presenter_model.read(cx))
                || self.settings().map(|s| &s.translation) != old_translation.as_ref();
            self.refresh_presenter(changed, cx);
            cx.notify();
        } else if self.active_page == Page::Sermons || self.settings_ui.open {
            cx.notify();
        }
    }

    pub fn handle_presenter_event(&mut self, event: PresenterEvent, cx: &mut Context<Self>) {
        let now = self.presenter_model.read(cx).elapsed_now();
        let mut persist_presenter_prefs = false;

        match event {
            PresenterEvent::StepNext => {
                if let Some(b) = &self.backend {
                    self.presenter_model.update(cx, |m, _| {
                        m.presenter.step_next(&b.library, &b.settings.translation, now);
                    });
                }
            }
            PresenterEvent::StepPrev => {
                if let Some(b) = &self.backend {
                    self.presenter_model.update(cx, |m, _| {
                        m.presenter.step_prev(&b.library, &b.settings.translation, now);
                    });
                }
            }
            PresenterEvent::ScrollWheel(dy) => {
                if let Some(b) = &self.backend {
                    self.presenter_model.update(cx, |m, _| {
                        m.presenter.handle_scroll(dy, &b.library, &b.settings.translation, now);
                    });
                }
            }
            PresenterEvent::JumpVerse(vref) => {
                self.presenter_model.update(cx, |m, _| {
                    m.presenter.set_verse(vref, now);
                });
            }
            PresenterEvent::ToggleBlackout => {
                self.presenter_model.update(cx, |m, _| {
                    m.presenter.blackout = !m.presenter.blackout;
                });
            }
            PresenterEvent::CycleStageTheme => {
                self.presenter_model.update(cx, |m, _| {
                    m.presenter.stage_theme = m.presenter.stage_theme.next();
                });
                persist_presenter_prefs = true;
            }
            PresenterEvent::SetStageTheme(st) => {
                self.presenter_model.update(cx, |m, _| {
                    m.presenter.stage_theme = st;
                });
                persist_presenter_prefs = true;
            }
            PresenterEvent::ToggleWheelContext => {
                self.presenter_model.update(cx, |m, _| {
                    m.presenter.show_next_preview = !m.presenter.show_next_preview;
                });
                persist_presenter_prefs = true;
            }
            PresenterEvent::ToggleAdvanceLock => {
                self.presenter_model.update(cx, |m, _| {
                    m.presenter.advance_locked = !m.presenter.advance_locked;
                });
            }
            PresenterEvent::CycleParaphraseMode => {
                if let Some(b) = &mut self.backend {
                    b.settings.stt_paraphrase_mode = b.settings.stt_paraphrase_mode.next();
                    b.save();
                }
            }
            PresenterEvent::PinMainText => {
                self.presenter_model.update(cx, |m, _| m.presenter.pin_main_text());
            }
            PresenterEvent::ReturnToMainText => {
                self.presenter_model.update(cx, |m, _| {
                    m.presenter.return_to_main_text(now);
                });
            }
            PresenterEvent::GoBackHistory => {
                self.presenter_model.update(cx, |m, _| {
                    m.presenter.go_back_history(now);
                });
            }
            PresenterEvent::SetOperatorTab(tab) => {
                self.presenter_model.update(cx, |m, _| m.operator_tab = tab);
            }
            PresenterEvent::ToggleProjectorWindow => {
                let is_open = self.presenter_model.read(cx).presenter.projector_window;
                if is_open {
                    self.close_projector_window(cx);
                } else {
                    self.presenter_model.update(cx, |m, _| m.presenter.projector_window = true);
                    self.open_projector_window(cx);
                }
            }
            PresenterEvent::CloseProjectorWindow => {
                self.close_projector_window(cx);
            }
            PresenterEvent::ToggleProjectorFullscreen => {
                self.presenter_model.update(cx, |m, cx| {
                    let next_fs = !m.presenter.projector_fullscreen;
                    m.pending_projector_fullscreen = Some(next_fs);
                    cx.notify();
                });
            }
            PresenterEvent::SyncProjectorFullscreen(fs) => {
                self.presenter_model.update(cx, |m, _| {
                    m.presenter.projector_fullscreen = fs;
                    m.pending_projector_fullscreen = None;
                });
            }
            PresenterEvent::ToggleListening => {
                if let Some(b) = &self.backend {
                    if self.stt.is_active() {
                        self.stt.stop();
                        self.presenter_model.update(cx, |m, _| m.presenter.live_status = None);
                    } else {
                        let wake = self.stt_wake_callback();
                        self.stt.start(
                            b.library.data_dir(),
                            b.settings.stt_model,
                            b.settings.stt_source_mode,
                            b.settings.stt_device.as_deref(),
                            move || wake(),
                        );
                    }
                }
            }
            PresenterEvent::ToggleRecording => {
                self.toggle_sermon_recording(cx);
                return;
            }
            PresenterEvent::CancelBatchTranscription => {
                self.stt.cancel_batch();
            }
            PresenterEvent::ConfirmPendingJump => {
                if let Some(b) = &mut self.backend {
                    let actions = self.presenter_model.update(cx, |m, _| {
                        m.presenter.confirm_pending_jump_gpui(&b.library, &mut b.settings, now)
                    });
                    if !actions.is_empty() {
                        b.save();
                    }
                }
            }
            PresenterEvent::PickSuggestion(idx) => {
                self.presenter_model.update(cx, |m, _| {
                    m.presenter.select_quick_pick(idx, now);
                });
            }
            PresenterEvent::UndoAutoRecovery => {
                self.presenter_model.update(cx, |m, _| {
                    m.presenter.undo_auto_paraphrase(now);
                });
            }
            PresenterEvent::PickRecoveryAlt(idx) => {
                self.presenter_model.update(cx, |m, _| {
                    m.presenter.select_recovery_alternate(idx, now);
                });
            }
            PresenterEvent::DismissBanner => {
                self.presenter_model.update(cx, |m, _| m.presenter.clear_voice_banner());
            }
            PresenterEvent::RequestExit => {
                let need_confirm =
                    self.stt.is_recording() || self.presenter_model.read(cx).presenter.projector_window;
                if need_confirm {
                    self.presenter_model.update(cx, |m, _| m.presenter.confirm_exit_open = true);
                } else {
                    self.finish_presenter_exit(cx);
                    return;
                }
            }
            PresenterEvent::ConfirmExit => {
                self.finish_presenter_exit(cx);
                return;
            }
            PresenterEvent::CancelExit => {
                self.presenter_model.update(cx, |m, _| m.presenter.confirm_exit_open = false);
            }
        }

        if persist_presenter_prefs && let Some(b) = &mut self.backend {
            self.presenter_model.read(cx).presenter.sync_to_settings(&mut b.settings);
            b.save();
        }
        self.sync_presenter_snapshot(cx);
        self.ensure_presenter_poll_loop(cx);
        cx.notify();
    }

    pub(super) fn finish_presenter_exit(&mut self, cx: &mut Context<Self>) {
        if self.stt.is_recording()
            && let Some(b) = &self.backend
        {
            let wake = self.stt_wake_callback();
            let _ = self.stt.stop_recording_with_handoff(
                b.library.data_dir(),
                b.settings.stt_model,
                b.settings.sermon_auto_clean_transcribe,
                move || wake(),
            );
            self.refresh_catalog(cx);
            self.report_audio_loss(cx);
        }
        self.stt.stop();
        self.close_projector_window(cx);
        self.presenter_model.update(cx, |m, cx| {
            m.presenter.exit_gpui();
            cx.notify();
        });
        self.sync_menus(cx);
        cx.notify();
        self.update_session(cx);
    }

    pub(super) fn any_presenter_input_focused(&self, window: &Window, cx: &App) -> bool {
        self.presenter_jump_input.read(cx).focus_handle(cx).is_focused(window)
            || self.presenter_search_input.read(cx).focus_handle(cx).is_focused(window)
            || self.search_input.read(cx).focus_handle(cx).is_focused(window)
    }

    pub(super) fn handle_presenter_key_down(
        &mut self,
        ev: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_presenter_active(cx) {
            return;
        }
        if self.any_presenter_input_focused(window, cx) && ev.keystroke.key.as_str() != "escape" {
            return;
        }
        let key = ev.keystroke.key.as_str();
        let has_pending = self.presenter_model.read(cx).presenter.pending_jump().is_some();
        let has_picks = !self.presenter_model.read(cx).presenter.quick_picks().is_empty();
        let has_recovery = self.presenter_model.read(cx).presenter.auto_recovery().is_some();

        match key {
            "down" | "right" | "space" | "pagedown" => {
                cx.stop_propagation();
                self.handle_presenter_event(PresenterEvent::StepNext, cx);
            }
            "up" | "left" | "pageup" => {
                cx.stop_propagation();
                self.handle_presenter_event(PresenterEvent::StepPrev, cx);
            }
            "b" => {
                cx.stop_propagation();
                self.handle_presenter_event(PresenterEvent::ToggleBlackout, cx);
            }
            "t" => {
                cx.stop_propagation();
                self.handle_presenter_event(PresenterEvent::CycleStageTheme, cx);
            }
            "p" => {
                cx.stop_propagation();
                self.handle_presenter_event(PresenterEvent::ToggleProjectorWindow, cx);
            }
            "f" => {
                cx.stop_propagation();
                self.handle_presenter_event(PresenterEvent::ToggleProjectorFullscreen, cx);
            }
            "enter" if has_pending => {
                cx.stop_propagation();
                self.handle_presenter_event(PresenterEvent::ConfirmPendingJump, cx);
            }
            "1" if has_picks => {
                cx.stop_propagation();
                self.handle_presenter_event(PresenterEvent::PickSuggestion(0), cx);
            }
            "2" if has_picks => {
                cx.stop_propagation();
                self.handle_presenter_event(PresenterEvent::PickSuggestion(1), cx);
            }
            "3" if has_picks => {
                cx.stop_propagation();
                self.handle_presenter_event(PresenterEvent::PickSuggestion(2), cx);
            }
            "2" if has_recovery => {
                cx.stop_propagation();
                self.handle_presenter_event(PresenterEvent::PickRecoveryAlt(0), cx);
            }
            "3" if has_recovery => {
                cx.stop_propagation();
                self.handle_presenter_event(PresenterEvent::PickRecoveryAlt(1), cx);
            }
            "z" if has_recovery => {
                cx.stop_propagation();
                self.handle_presenter_event(PresenterEvent::UndoAutoRecovery, cx);
            }
            "escape" => {
                cx.stop_propagation();
                let is_rec = self.stt.is_recording();
                let exit_now =
                    self.presenter_model.update(cx, |m, _| m.presenter.handle_escape_layer(is_rec));
                if exit_now {
                    self.finish_presenter_exit(cx);
                } else {
                    cx.notify();
                }
            }
            _ => {}
        }
    }
}
