use super::*;

impl BibleAppShell {
    pub fn handle_page_event(&mut self, event: PageEvent, cx: &mut Context<Self>) {
        match event {
            PageEvent::BackToReader => self.on_open_page(Page::Reader, cx),
            PageEvent::Jump(ch, v) => {
                self.jump_to(ch, v, true, cx);
                self.reader.trigger_flash(bible_core::VerseRef::new(ch.book(), ch.chapter(), v));
            }
            PageEvent::SetTranslationFilter(f) => {
                self.pages.translation_filter = f;
                cx.notify();
            }
            PageEvent::ToggleTranslationSort => {
                self.pages.translation_sort = match self.pages.translation_sort {
                    crate::gpui_ui::pages::TranslationSort::Kind => {
                        crate::gpui_ui::pages::TranslationSort::Name
                    }
                    crate::gpui_ui::pages::TranslationSort::Name => {
                        crate::gpui_ui::pages::TranslationSort::Kind
                    }
                };
                cx.notify();
            }
            PageEvent::SelectTranslation(id) => {
                self.pages.selected_translation = Some(id);
                cx.notify();
            }
            PageEvent::ActivateTranslation(id) => {
                if let Some(b) = &mut self.backend
                    && b.library.contains(&id)
                {
                    b.settings.translation = id;
                    b.save();
                }
                self.sync_reader(cx);
                self.sync_menus(cx);
                cx.notify();
            }
            PageEvent::ToggleParallelTranslation(id) => {
                if let Some(b) = &mut self.backend {
                    if b.settings.parallel.contains(&id) {
                        b.settings.parallel.retain(|p| p != &id);
                        if b.settings.parallel.is_empty() {
                            b.settings.parallel_on = false;
                        }
                    } else {
                        b.settings.parallel.push(id);
                        b.settings.parallel_on = true;
                    }
                    b.save();
                }
                self.sync_reader(cx);
                self.sync_menus(cx);
                cx.notify();
            }
            PageEvent::RemoveTranslation(id) => {
                if let Some(b) = &mut self.backend {
                    match b.library.remove(&id) {
                        Ok(()) => {
                            if b.settings.translation == id {
                                b.settings.translation = bible_core::bundled::DEFAULT_ID.into();
                            }
                            b.settings.parallel.retain(|p| p != &id);
                            if b.settings.parallel.is_empty() {
                                b.settings.parallel_on = false;
                            }
                            b.save();
                            self.status_message = Some(format!("Removed translation {id}"));
                        }
                        Err(e) => {
                            self.status_message = Some(format!("Could not remove translation: {e}"));
                        }
                    }
                }
                self.sync_reader(cx);
                self.sync_menus(cx);
                cx.notify();
            }
            PageEvent::OpenTranslationSettings => {
                self.open_settings(crate::actions::SettingsTab::Translations, cx);
            }
            PageEvent::RemoveBookmark(vref) => {
                if let Some(b) = &mut self.backend
                    && let Err(e) = b.study.set_bookmark(vref, None)
                {
                    self.push_toast(format!("Study change failed. {e}"), cx);
                    return;
                }
                cx.notify();
            }
            PageEvent::SetHighlightFilter(color) => {
                self.pages.highlight_filter = color;
                cx.notify();
            }
            PageEvent::RemoveHighlight(vref, start) => {
                if let Some(b) = &mut self.backend
                    && let Err(e) = b.study.remove_highlight(vref, start)
                {
                    self.push_toast(format!("Study change failed. {e}"), cx);
                    return;
                }
                cx.notify();
            }
            PageEvent::SelectNote(vref) => {
                if let Some(b) = &self.backend {
                    self.pages.select_note(vref, &b.study, cx);
                }
                cx.notify();
            }
            PageEvent::SaveNote(vref, body) => {
                if let Some(b) = &mut self.backend {
                    let base = self.pages.note_saved_base.clone();
                    match persist_note_edit(&mut b.study, vref, &body, &base) {
                        Ok(()) => {
                            self.pages.note_saved_base = body;
                            self.pages.note_error = None;
                            self.status_message = Some(format!("Saved note on {vref}"));
                        }
                        Err(err) => {
                            self.pages.note_error = Some(err);
                        }
                    }
                }
                cx.notify();
            }
            PageEvent::DeleteNote(vref) => {
                if let Some(b) = &mut self.backend {
                    if let Err(e) = b.study.set_note(vref, "") {
                        self.push_toast(format!("Study change failed. {e}"), cx);
                        return;
                    }
                    self.pages.ensure_note_selected(&b.study, cx);
                }
                cx.notify();
            }
            PageEvent::SetHistoryRange(range) => {
                self.pages.history_range = range;
                cx.notify();
            }
            PageEvent::ClearHistory(since) => {
                self.end_session();
                if let Some(b) = &mut self.backend
                    && let Err(e) = b.study.clear_reading(since)
                {
                    self.push_toast(format!("Study change failed. {e}"), cx);
                    return;
                }
                cx.notify();
            }
            PageEvent::SelectSermon(dir) => {
                self.pages.select_sermon(dir, cx);
                self.refresh_transcript(cx);
                cx.notify();
            }
            PageEvent::ToggleSermonRecording => {
                self.toggle_sermon_recording(cx);
            }
            PageEvent::StartBatchTranscription(dir) => {
                if let Some(b) = &self.backend {
                    let wake = self.stt_wake_callback();
                    self.stt.start_staged_transcription(
                        b.library.data_dir().to_path_buf(),
                        dir,
                        b.settings.stt_model,
                        move || wake(),
                    );
                    self.ensure_presenter_poll_loop(cx);
                    self.sync_presenter_snapshot(cx);
                    self.status_message = Some("Started clean sermon transcription…".into());
                }
                cx.notify();
            }
            PageEvent::CancelBatchTranscription => {
                self.stt.cancel_batch();
                self.sync_presenter_snapshot(cx);
                cx.notify();
            }
            PageEvent::SaveSermonTitle(dir, title) => {
                match crate::sermon::save_title(&dir, &title) {
                    Ok(()) => {
                        self.refresh_catalog(cx);
                        self.status_message = Some("Saved sermon title".into());
                    }
                    Err(e) => {
                        self.status_message = Some(format!("Failed to save title: {e}"));
                    }
                }
                cx.notify();
            }
            PageEvent::ExportSermonMarkdown(dir) => {
                let events = crate::sermon::load_events(&dir);
                let title = crate::sermon::load_title(&dir);
                let out = dir.join("transcript-export.md");
                match std::fs::write(&out, crate::sermon::format_markdown(&title, &events)) {
                    Ok(()) => self.status_message = Some(format!("Exported {}", out.display())),
                    Err(e) => self.status_message = Some(format!("Export failed: {e}")),
                }
                cx.notify();
            }
            PageEvent::ExportSermonText(dir) => {
                let events = crate::sermon::load_events(&dir);
                let title = crate::sermon::load_title(&dir);
                let out = dir.join("transcript-export.txt");
                match std::fs::write(&out, crate::sermon::format_plain_text(&title, &events)) {
                    Ok(()) => self.status_message = Some(format!("Exported {}", out.display())),
                    Err(e) => self.status_message = Some(format!("Export failed: {e}")),
                }
                cx.notify();
            }
            PageEvent::PresentVerse(vref) => {
                self.enter_presenter(vref, false, cx);
            }
            PageEvent::RequestDeleteSermon(dir) => {
                self.pages.confirm_delete_sermon = Some(dir);
                cx.notify();
            }
            PageEvent::CancelDeleteSermon => {
                self.pages.confirm_delete_sermon = None;
                cx.notify();
            }
            PageEvent::DeleteSermon(dir) => {
                let locked = self.stt.active_recording_dir() == Some(dir.as_path())
                    || self.stt.active_batch_dir() == Some(dir.as_path());
                if locked {
                    self.push_toast("Cannot delete a sermon while recording or transcribing", cx);
                    self.pages.confirm_delete_sermon = None;
                    cx.notify();
                    return;
                }
                match crate::sermon::delete_sermon(&dir) {
                    Ok(()) => {
                        self.refresh_catalog(cx);
                        if self.pages.selected_sermon.as_ref() == Some(&dir) {
                            self.pages.selected_sermon = None;
                        }
                        self.pages.confirm_delete_sermon = None;
                    }
                    Err(e) => {
                        self.push_toast(format!("Delete failed: {e}"), cx);
                    }
                }
                cx.notify();
            }
        }
    }
}
