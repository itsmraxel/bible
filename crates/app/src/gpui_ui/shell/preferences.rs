use super::*;

impl BibleAppShell {
    pub fn handle_settings_event(&mut self, event: SettingsEvent, cx: &mut Context<Self>) {
        match event {
            SettingsEvent::Close => {
                self.settings_ui.close();
                self.update_session(cx);
                cx.notify();
                return;
            }
            SettingsEvent::SelectTab(tab) => {
                self.settings_ui.tab = tab;
                self.settings_ui.capturing_shortcut = None;
                self.settings_ui.confirm_erase = false;
                cx.notify();
                return;
            }
            SettingsEvent::SetFontSize(sz) => {
                if let Some(b) = &mut self.backend {
                    b.settings.typo.size = sz.clamp(14.0, 32.0);
                    b.save();
                }
                self.sync_reader(cx);
            }
            SettingsEvent::SetLineHeight(lh) => {
                if let Some(b) = &mut self.backend {
                    b.settings.typo.line_height = lh.clamp(1.3, 2.2);
                    b.save();
                }
                self.sync_reader(cx);
            }
            SettingsEvent::SetMeasure(m) => {
                if let Some(b) = &mut self.backend {
                    b.settings.typo.measure = m.clamp(24.0, 44.0);
                    b.save();
                }
                self.sync_reader(cx);
            }
            SettingsEvent::SetMode(mode) => {
                if let Some(b) = &mut self.backend {
                    b.settings.typo.mode = mode;
                    b.save();
                }
                self.sync_reader(cx);
                self.sync_menus(cx);
            }
            SettingsEvent::ToggleRedLetters => {
                if let Some(b) = &mut self.backend {
                    b.settings.typo.red_letters = !b.settings.typo.red_letters;
                    b.save();
                }
                self.sync_presenter_snapshot(cx);
                self.sync_menus(cx);
            }
            SettingsEvent::ToggleHeadings => {
                if let Some(b) = &mut self.backend {
                    b.settings.typo.headings = !b.settings.typo.headings;
                    b.save();
                }
                self.sync_reader(cx);
            }
            SettingsEvent::ToggleVerseNumbers => {
                if let Some(b) = &mut self.backend {
                    b.settings.typo.verse_numbers = !b.settings.typo.verse_numbers;
                    b.save();
                }
                self.sync_reader(cx);
            }
            SettingsEvent::ResetReading => {
                if let Some(b) = &mut self.backend {
                    b.settings.typo = crate::reader::layout::Typography::default();
                    b.save();
                }
                self.sync_reader(cx);
                self.push_toast("Reset reading typography to defaults", cx);
            }
            SettingsEvent::SetTheme(t) => {
                self.set_theme(t, cx);
                return;
            }
            SettingsEvent::ToggleSystemTheme => {
                if let Some(b) = &mut self.backend {
                    b.settings.theme_system = !b.settings.theme_system;
                    b.save();
                }
            }
            SettingsEvent::SetAccent(acc) => {
                crate::theme::set_accent(acc);
                if let Some(b) = &mut self.backend {
                    b.settings.accent = acc;
                    b.save();
                }
            }
            SettingsEvent::SaveHighlightNames(names) => {
                if let Some(b) = &mut self.backend {
                    b.settings.highlight_names = names.to_vec();
                    b.save();
                }
                self.push_toast("Saved highlight labels", cx);
            }
            SettingsEvent::ResetHighlightNames => {
                if let Some(b) = &mut self.backend {
                    b.settings.highlight_names.clear();
                    b.save();
                    for (i, c) in HighlightColor::ALL.iter().enumerate() {
                        let name = b.settings.highlight_name(*c);
                        if let Some(inp) = self.settings_ui.highlight_inputs.get(i) {
                            inp.update(cx, |input, cx| input.set_value(name, cx));
                        }
                    }
                }
                self.push_toast("Reset highlight labels to defaults", cx);
            }
            SettingsEvent::ToggleSidebarAttached => {
                if let Some(b) = &mut self.backend {
                    b.settings.sidebar_attached = !b.settings.sidebar_attached;
                    b.save();
                }
            }
            SettingsEvent::ToggleToolbarTranslation => {
                if let Some(b) = &mut self.backend {
                    b.settings.toolbar_translation = !b.settings.toolbar_translation;
                    b.save();
                }
            }
            SettingsEvent::ToggleReduceMotion => {
                if let Some(b) = &mut self.backend {
                    b.settings.reduce_motion = !b.settings.reduce_motion;
                    b.save();
                }
                self.sync_presenter_snapshot(cx);
            }
            SettingsEvent::ToggleFlashJumps => {
                if let Some(b) = &mut self.backend {
                    b.settings.flash_jumps = !b.settings.flash_jumps;
                    b.save();
                }
            }
            SettingsEvent::ActivateTranslation(id) => {
                self.handle_page_event(PageEvent::ActivateTranslation(id), cx);
                return;
            }
            SettingsEvent::ToggleParallelTranslation(id) => {
                self.handle_page_event(PageEvent::ToggleParallelTranslation(id), cx);
                return;
            }
            SettingsEvent::RemoveTranslation(id) => {
                self.handle_page_event(PageEvent::RemoveTranslation(id), cx);
                return;
            }
            SettingsEvent::ImportTranslationFile => {
                let rx = cx.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some("Import Bible Translation (.bbl, USFM, OSIS, Zefania, SWORD)".into()),
                });
                cx.spawn(async move |this, cx| {
                    if let Ok(Ok(Some(paths))) = rx.await
                        && let Some(path) = paths.into_iter().next()
                    {
                        let _ = this.update(cx, |this, cx| {
                            if let Some(b) = &this.backend {
                                let dst_dir = b.library.data_dir().join("translations");
                                let _ = std::fs::create_dir_all(&dst_dir);
                                if path.extension().is_some_and(|e| e == "bbl") {
                                    let name = path.file_name().unwrap_or_default();
                                    match std::fs::copy(&path, dst_dir.join(name)) {
                                        Ok(_) => this.push_toast("Imported .bbl file — restart to load", cx),
                                        Err(e) => this.push_toast(format!("Import failed: {e}"), cx),
                                    }
                                } else {
                                    this.push_toast(
                                        format!(
                                            "Selected {} — use CLI `import` to compile into .bbl",
                                            path.display()
                                        ),
                                        cx,
                                    );
                                }
                            }
                        });
                    }
                })
                .detach();
            }
            SettingsEvent::AddNetBible => {
                let msg = if let Some(b) = &mut self.backend {
                    let cfg = bible_core::online::OnlineConfig {
                        id: "yv-net".into(),
                        abbrev: "NET".into(),
                        name: "New English Translation".into(),
                        provider: bible_core::online::ProviderKind::YouVersion { bible_id: 107 },
                        copyright: "NET Bible (YouVersion Platform)".into(),
                    };
                    match b.library.add_online(cfg) {
                        Ok(_) => "Added NET Bible (YouVersion online)".to_string(),
                        Err(e) => format!("{e}"),
                    }
                } else {
                    String::new()
                };
                if !msg.is_empty() {
                    self.push_toast(msg, cx);
                }
            }
            SettingsEvent::SaveApiKey(key_name, value) => {
                let msg = if let Some(b) = &self.backend {
                    match b.library.set_api_key(key_name, &value) {
                        Ok(()) => format!("Saved {key_name} in OS keychain"),
                        Err(e) => format!("Could not save key: {e}"),
                    }
                } else {
                    String::new()
                };
                if let Some((_, inp)) = self.settings_ui.api_key_inputs.iter().find(|(k, _)| *k == key_name) {
                    inp.update(cx, |i, cx| i.set_value("", cx));
                }
                if !msg.is_empty() {
                    self.push_toast(msg, cx);
                }
            }
            SettingsEvent::ClearApiKey(key_name) => {
                let msg = if let Some(b) = &self.backend {
                    match b.library.set_api_key(key_name, "") {
                        Ok(()) => format!("Cleared {key_name}"),
                        Err(e) => format!("Could not clear key: {e}"),
                    }
                } else {
                    String::new()
                };
                if !msg.is_empty() {
                    self.push_toast(msg, cx);
                }
            }
            SettingsEvent::RestoreBuiltinApiKey(key_name) => {
                let msg = if let Some(b) = &self.backend {
                    match b.library.restore_builtin_api_key(key_name) {
                        Ok(()) => "Restored built-in YouVersion App Key".to_string(),
                        Err(e) => format!("Restore failed: {e}"),
                    }
                } else {
                    String::new()
                };
                if !msg.is_empty() {
                    self.push_toast(msg, cx);
                }
            }
            SettingsEvent::SetPresenterProjectorMode(dual) => {
                if let Some(b) = &mut self.backend {
                    b.settings.presenter_projector_mode = dual;
                    b.save();
                }
            }
            SettingsEvent::SetPresenterStageTheme(st) => {
                if let Some(b) = &mut self.backend {
                    b.settings.presenter_stage_theme = st;
                    b.save();
                }
                self.presenter_model.update(cx, |m, _| m.presenter.stage_theme = st);
                self.sync_presenter_snapshot(cx);
            }
            SettingsEvent::TogglePresenterNextPreview => {
                if let Some(b) = &mut self.backend {
                    b.settings.presenter_show_next_preview = !b.settings.presenter_show_next_preview;
                    let on = b.settings.presenter_show_next_preview;
                    b.save();
                    self.presenter_model.update(cx, |m, _| m.presenter.show_next_preview = on);
                }
                self.sync_presenter_snapshot(cx);
            }
            SettingsEvent::SelectSttModel(m) => {
                if let Some(b) = &mut self.backend {
                    b.settings.stt_model = m;
                    b.save();
                }
            }
            SettingsEvent::DownloadSttModel(m) => {
                if let Some(b) = &self.backend {
                    let wake = self.stt_wake_callback();
                    self.stt.start_download(b.library.data_dir().to_path_buf(), m, move || wake());
                    self.ensure_presenter_poll_loop(cx);
                    self.push_toast(format!("Downloading {}…", m.tier_label()), cx);
                }
            }
            SettingsEvent::RemoveSttModel(m) => {
                let msg = if let Some(b) = &self.backend {
                    match crate::stt::models::remove_model(b.library.data_dir(), m) {
                        Ok(()) => format!("Removed {}", m.tier_label()),
                        Err(e) => format!("Could not remove model: {e}"),
                    }
                } else {
                    String::new()
                };
                if !msg.is_empty() {
                    self.push_toast(msg, cx);
                }
            }
            SettingsEvent::SetAudioSourceMode(mode) => {
                if let Some(b) = &mut self.backend {
                    b.settings.stt_source_mode = mode;
                    b.save();
                }
            }
            SettingsEvent::SetAudioDevice(dev) => {
                if let Some(b) = &mut self.backend {
                    b.settings.stt_device = dev;
                    b.save();
                }
            }
            SettingsEvent::RefreshAudioDevices => {
                self.stt.refresh_devices();
            }
            SettingsEvent::ToggleSttAutoJump => {
                if let Some(b) = &mut self.backend {
                    b.settings.stt_auto_jump = !b.settings.stt_auto_jump;
                    b.save();
                }
            }
            SettingsEvent::ToggleSttAutoAdvance => {
                if let Some(b) = &mut self.backend {
                    b.settings.stt_auto_advance = !b.settings.stt_auto_advance;
                    b.save();
                }
            }
            SettingsEvent::SetParaphraseMode(pm) => {
                if let Some(b) = &mut self.backend {
                    b.settings.stt_paraphrase_mode = pm;
                    b.save();
                }
            }
            SettingsEvent::ToggleSermonAutoClean => {
                if let Some(b) = &mut self.backend {
                    b.settings.sermon_auto_clean_transcribe = !b.settings.sermon_auto_clean_transcribe;
                    b.save();
                }
            }
            SettingsEvent::BeginCaptureShortcut(id) => {
                self.settings_ui.capturing_shortcut = Some(id);
            }
            SettingsEvent::CancelCaptureShortcut => {
                self.settings_ui.capturing_shortcut = None;
            }
            SettingsEvent::AssignShortcut(id, spec) => {
                let updated = if let Some(b) = &mut self.backend {
                    b.settings.shortcuts.insert(id.to_string(), spec.clone());
                    b.save();
                    Some(b.settings.shortcuts.clone())
                } else {
                    None
                };
                if let Some(overrides) = updated {
                    actions::register_keybindings_with_overrides(cx, &overrides);
                }
                self.settings_ui.capturing_shortcut = None;
                self.push_toast(format!("Updated shortcut ({spec})"), cx);
            }
            SettingsEvent::ResetShortcut(id) => {
                let updated = if let Some(b) = &mut self.backend {
                    b.settings.shortcuts.remove(id);
                    b.save();
                    Some(b.settings.shortcuts.clone())
                } else {
                    None
                };
                if let Some(overrides) = updated {
                    actions::register_keybindings_with_overrides(cx, &overrides);
                }
            }
            SettingsEvent::ResetAllShortcuts => {
                if let Some(b) = &mut self.backend {
                    b.settings.shortcuts.clear();
                    b.save();
                }
                actions::register_keybindings(cx);
                self.push_toast("Reset all shortcuts to defaults", cx);
            }
            SettingsEvent::ToggleExportInclude(idx) => {
                if let Some(b) = &mut self.backend
                    && let Some(slot) = b.settings.export_include.get_mut(idx)
                {
                    *slot = !*slot;
                    b.save();
                }
            }
            SettingsEvent::ExportStudy(kind) => {
                let ext = match kind {
                    crate::actions::ExportKind::Json => "json",
                    crate::actions::ExportKind::Markdown => "md",
                };
                let dir = dirs::document_dir().or_else(dirs::home_dir).unwrap_or_else(std::env::temp_dir);
                let suggested = format!("hephzibah-study.{ext}");
                let rx = cx.prompt_for_new_path(&dir, Some(&suggested));
                cx.spawn(async move |this, cx| {
                    if let Ok(Ok(Some(path))) = rx.await {
                        let _ = this.update(cx, |this, cx| {
                            let msg = if let Some(b) = &this.backend {
                                let [highlights, notes, bookmarks, history] = b.settings.export_include;
                                let include =
                                    bible_core::study::Include { highlights, notes, bookmarks, history };
                                let trans = b
                                    .library
                                    .load(&b.settings.translation)
                                    .or_else(|_| b.library.load(bible_core::bundled::DEFAULT_ID));
                                match trans {
                                    Ok(t) => {
                                        let text =
                                            |v: bible_core::VerseRef| t.find(v).map(|vv| vv.plain_text());
                                        let abbrev = t.meta.abbrev.clone();
                                        let res = match kind {
                                            crate::actions::ExportKind::Json => {
                                                b.study.export_json_with(&abbrev, text, include)
                                            }
                                            crate::actions::ExportKind::Markdown => {
                                                Ok(b.study.export_markdown_with(&abbrev, text, include))
                                            }
                                        };
                                        match res.and_then(|body| Ok(std::fs::write(&path, body)?)) {
                                            Ok(()) => format!("Exported to {}", path.display()),
                                            Err(e) => format!("Export failed: {e}"),
                                        }
                                    }
                                    Err(e) => format!("Export failed: {e}"),
                                }
                            } else {
                                String::new()
                            };
                            if !msg.is_empty() {
                                this.push_toast(msg, cx);
                            }
                        });
                    }
                })
                .detach();
            }
            SettingsEvent::ImportStudy => {
                let rx = cx.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some("Import Study Backup (.json)".into()),
                });
                cx.spawn(async move |this, cx| {
                    if let Ok(Ok(Some(paths))) = rx.await
                        && let Some(path) = paths.into_iter().next()
                    {
                        let _ = this.update(cx, |this, cx| {
                            let msg = if let Some(b) = &mut this.backend {
                                match std::fs::read_to_string(&path)
                                    .map_err(anyhow::Error::from)
                                    .and_then(|s| b.study.import_json(&s))
                                {
                                    Ok((h, n, bm)) => {
                                        format!("Imported {h} highlights, {n} notes, {bm} bookmarks")
                                    }
                                    Err(e) => format!("Import failed: {e}"),
                                }
                            } else {
                                String::new()
                            };
                            if !msg.is_empty() {
                                this.push_toast(msg, cx);
                            }
                        });
                    }
                })
                .detach();
            }
            SettingsEvent::ToggleBackupAuto => {
                if let Some(b) = &mut self.backend {
                    b.settings.backup_auto = !b.settings.backup_auto;
                    b.save();
                }
            }
            SettingsEvent::SetBackupWeekly(weekly) => {
                if let Some(b) = &mut self.backend {
                    b.settings.backup_weekly = weekly;
                    b.save();
                }
            }
            SettingsEvent::BackupNow => self.start_backup(Backup::Manual, cx),
            SettingsEvent::RevealDataDir => {
                if let Some(b) = &self.backend {
                    let dir = b.library.data_dir().to_path_buf();
                    cx.reveal_path(&dir);
                }
            }
            SettingsEvent::RequestEraseStudy => {
                self.settings_ui.confirm_erase = true;
            }
            SettingsEvent::CancelEraseStudy => {
                self.settings_ui.confirm_erase = false;
            }
            SettingsEvent::ConfirmEraseStudy => {
                self.settings_ui.confirm_erase = false;
                self.start_backup(Backup::BeforeErase, cx);
            }
            SettingsEvent::OpenReleaseNotes => {
                cx.open_url(crate::updater::RELEASES);
            }
            SettingsEvent::CheckForUpdates => {
                crate::updater::check_for_updates(true);
                self.push_toast("Checking for updates…", cx);
            }
            SettingsEvent::InstallUpdate => {
                crate::updater::update();
            }
            SettingsEvent::RetryUpdate => {
                crate::updater::retry();
            }
        }
        cx.notify();
        self.update_session(cx);
    }

    pub fn handle_overlay_event(&mut self, event: OverlayEvent, cx: &mut Context<Self>) {
        match event {
            OverlayEvent::OnboardingStep(step) => {
                self.onboarding.step = step.min(2);
            }
            OverlayEvent::OnboardingSetTheme(t) => {
                self.set_theme(t, cx);
                return;
            }
            OverlayEvent::OnboardingSetAccent(acc) => {
                crate::theme::set_accent(acc);
                if let Some(b) = &mut self.backend {
                    b.settings.accent = acc;
                    b.save();
                }
            }
            OverlayEvent::OnboardingSetTranslation(id) => {
                if let Some(b) = &mut self.backend
                    && b.library.contains(&id)
                {
                    b.settings.translation = id;
                    b.save();
                }
                self.sync_reader(cx);
            }
            OverlayEvent::OnboardingFinish => {
                self.onboarding.finish();
                if let Some(b) = &mut self.backend {
                    b.settings.onboarded = true;
                    b.save();
                }
                self.push_toast("Welcome to Hephzibah Bible", cx);
                return;
            }
            OverlayEvent::ShareClose => {
                self.share_sheet.close();
            }
            OverlayEvent::ShareSetStyle(st) => {
                if let Some(b) = &mut self.backend {
                    b.settings.share.style = st;
                    b.save();
                }
            }
            OverlayEvent::ShareSetShape(sh) => {
                if let Some(b) = &mut self.backend {
                    b.settings.share.shape = sh;
                    b.save();
                }
            }
            OverlayEvent::ShareToggleReference => {
                if let Some(b) = &mut self.backend {
                    b.settings.share.reference = !b.settings.share.reference;
                    b.save();
                }
            }
            OverlayEvent::ShareToggleTranslation => {
                if let Some(b) = &mut self.backend {
                    b.settings.share.translation = !b.settings.share.translation;
                    b.save();
                }
            }
            OverlayEvent::ShareToggleRedLetters => {
                if let Some(b) = &mut self.backend {
                    b.settings.share.red_letters = !b.settings.share.red_letters;
                    b.save();
                }
            }
            OverlayEvent::ShareSetCopyFormat(fmt) => {
                if let Some(b) = &mut self.backend {
                    b.settings.share.copy = fmt;
                    b.save();
                }
            }
            OverlayEvent::ShareCopyText => {
                let opts = self.settings().map(|s| s.share.clone()).unwrap_or_default();
                let formatted = self.share_sheet.formatted_copy_text(&opts);
                cx.write_to_clipboard(ClipboardItem::new_string(formatted));
                self.push_toast("Copied formatted verse to clipboard", cx);
                return;
            }
            OverlayEvent::ShareSavePng => {
                let opts = self.settings().map(|s| s.share.clone()).unwrap_or_default();
                let dir = dirs::picture_dir()
                    .or_else(dirs::document_dir)
                    .or_else(dirs::home_dir)
                    .unwrap_or_else(std::env::temp_dir);
                let rx = cx.prompt_for_new_path(&dir, Some("verse-card.png"));
                cx.spawn(async move |this, cx| {
                    if let Ok(Ok(Some(path))) = rx.await {
                        let _ = this.update(cx, |this, cx| {
                            match render_verse_card_png(&this.share_sheet, &opts)
                                .and_then(|bytes| Ok(std::fs::write(&path, bytes)?))
                            {
                                Ok(()) => this.push_toast(format!("Saved PNG to {}", path.display()), cx),
                                Err(e) => this.push_toast(format!("PNG export failed: {e}"), cx),
                            }
                        });
                    }
                })
                .detach();
                return;
            }
            OverlayEvent::ShortcutsClose => {
                self.shortcuts_open = false;
            }
            OverlayEvent::ShortcutsOpenSettings => {
                self.shortcuts_open = false;
                self.open_settings(crate::actions::SettingsTab::Shortcuts, cx);
                return;
            }
            OverlayEvent::UpdateDismiss => {
                crate::updater::dismiss();
            }
            OverlayEvent::UpdateInstall => {
                crate::updater::update();
            }
            OverlayEvent::UpdateRetry => {
                crate::updater::retry();
            }
            OverlayEvent::DismissToast(id) => {
                self.toasts.dismiss(id);
            }
        }
        cx.notify();
        self.update_session(cx);
    }
}
