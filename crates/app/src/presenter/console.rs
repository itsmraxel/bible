//! Calm 2-Column Operator Desk for Hephzibah Bible:
//! - Left: Live Stage Monitor + Quick Jump / Paraphrase input + on-demand hardware-matched speech setup.
//! - Right: Live Transcript & Paraphrase Verification Rail (`Live & Verify`) + clean `Chapter` verse list.

use bible_core::library::{Chapter, EntryKind, Library};
use bible_core::model::Translation;
use bible_core::search::{Query, Scope};
use bible_core::speech_match::{self, ReadingPhase};
use bible_core::{ChapterIdx, VerseRef};
use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::{
    self, Align, Align2, Color32, FontId, Id, Key, Rect, ScrollArea, Sense, Stroke, Ui, pos2, vec2,
};

use crate::actions::{Action, SettingsTab};
use crate::app::Settings;
use crate::sermon;
use crate::stt::SttController;
use crate::stt::audio::AudioSourceMode;
use crate::stt::engine::SttStatus;
use crate::stt::models as stt_models;
use crate::theme::{self, Palette, SERIF, text};
use crate::widgets::{Button, Kind};

use super::stage::{StageColors, StageTheme, format_vref, paint_stage, truncate_utf8};
use super::voice::{
    VoiceBanner, VoiceSuggestion, build_hybrid_suggestions, local_index_translation,
    local_paraphrase_translations,
};
use super::{OperatorTab, Presenter};

/// Bounded cache of shaped `egui::Galley`s for the Operator Desk (live transcript rows and verse
/// cards). Uses `Color32::PLACEHOLDER` so theme/selection color changes reuse the same galley with
/// zero per-frame text shaping.
#[derive(Default)]
pub(super) struct TextGalleyCache {
    entries: std::collections::HashMap<(u64, i32, u16, bool), std::sync::Arc<egui::Galley>>,
}

impl TextGalleyCache {
    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }

    pub(super) fn get_or_layout(
        &mut self,
        painter: &egui::Painter,
        text: &str,
        max_width: f32,
        font_id: FontId,
        serif: bool,
    ) -> std::sync::Arc<egui::Galley> {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        text.hash(&mut h);
        let key = (h.finish(), (max_width * 0.5).round() as i32, (font_id.size * 10.0).round() as u16, serif);
        if let Some(g) = self.entries.get(&key) {
            return g.clone();
        }
        if self.entries.len() >= 128 {
            self.entries.clear();
        }
        let mut job = LayoutJob::default();
        job.wrap.max_width = max_width;
        job.append(
            text,
            0.0,
            TextFormat { font_id, color: Color32::PLACEHOLDER, ..Default::default() },
        );
        let galley = painter.layout_job(job);
        self.entries.insert(key, galley.clone());
        galley
    }
}

/// Cached per-chapter verse list + measured row geometry + shaped galleys for virtualized Operator
/// Chapter rendering (zero per-frame text shaping on idle repaints).
#[derive(Default)]
pub(super) struct ChapterListCache {
    chapter: Option<ChapterIdx>,
    translation_id: String,
    row_w_bucket: i32,
    verses: Vec<(u8, String)>,
    galleys: Vec<std::sync::Arc<egui::Galley>>,
    row_heights: Vec<f32>,
    prefix_y: Vec<f32>,
    total_height: f32,
}

impl ChapterListCache {
    pub(super) fn clear(&mut self) {
        self.chapter = None;
        self.translation_id.clear();
        self.row_w_bucket = 0;
        self.verses.clear();
        self.galleys.clear();
        self.row_heights.clear();
        self.prefix_y.clear();
        self.total_height = 0.0;
    }

    fn ensure_measured(
        &mut self,
        t: &Translation,
        ch: ChapterIdx,
        translation_id: &str,
        row_w: f32,
        painter: &egui::Painter,
    ) {
        let w_bucket = (row_w * 0.5).round() as i32;
        if self.chapter != Some(ch) || self.translation_id != translation_id {
            self.chapter = Some(ch);
            self.translation_id = translation_id.to_string();
            self.verses = t.verses_in(ch).map(|v| (v.number, truncate_utf8(&v.plain_text(), 120))).collect();
            self.row_w_bucket = -1;
        }
        if self.row_w_bucket != w_bucket {
            self.row_w_bucket = w_bucket;
            self.galleys.clear();
            self.row_heights.clear();
            self.prefix_y.clear();
            let wrap_w = (row_w - 76.0).max(120.0);
            let mut y = 6.0_f32;
            for (_, snippet) in &self.verses {
                self.prefix_y.push(y);
                let mut job = LayoutJob::default();
                job.wrap.max_width = wrap_w;
                job.append(
                    snippet,
                    0.0,
                    TextFormat {
                        font_id: FontId::new(13.0, theme::family(SERIF)),
                        color: Color32::PLACEHOLDER,
                        ..Default::default()
                    },
                );
                let galley = painter.layout_job(job);
                let h = (galley.size().y + 18.0).max(40.0);
                self.galleys.push(galley);
                self.row_heights.push(h);
                y += h;
            }
            self.prefix_y.push(y);
            self.total_height = y + 12.0;
        }
    }
}

/// Cached Search / Paraphrase verification results + debounce state so full-Bible lexical search
/// and ONNX semantic queries never run on every UI repaint.
#[derive(Default)]
pub(super) struct SearchCache {
    query: String,
    translation_id: String,
    abbrev: String,
    hits: Vec<(VerseRef, String, String)>,
    paraphrase_query: String,
    paraphrase_translation_id: String,
    paraphrase_chapter: Option<ChapterIdx>,
    paraphrase_sem_included: bool,
    paraphrase_hits: Vec<VoiceSuggestion>,
    last_typed_query: String,
    last_typed_at: f64,
}

impl SearchCache {
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }
}

impl Presenter {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn show_operator_console(
        &mut self,
        ui: &mut Ui,
        library: &Library,
        settings: &mut Settings,
        stt: &mut SttController,
        content: &super::stage::StageContent,
        stage_colors: StageColors,
        transition: f32,
        blackout_t: f32,
        now: f64,
        actions: &mut Vec<Action>,
    ) {
        let ctx = ui.ctx().clone();
        let p = settings.theme.palette();
        let full = ui.max_rect();
        ui.painter().rect_filled(full, 0.0, p.sidebar);

        // Clean top bar (54 pt). Right-aligned actions laid out first to guarantee zero overlap.
        let top_h = 54.0;
        let top_rect = Rect::from_min_size(full.min, vec2(full.width(), top_h));
        ui.painter().rect_filled(top_rect, 0.0, p.paper);
        ui.painter().hline(top_rect.x_range(), top_rect.bottom() - 0.5, Stroke::new(1.0, p.separator));

        let cy = top_rect.center().y;
        let compact = top_rect.width() < 1120.0;

        let mut rx = top_rect.right() - 16.0;
        let (er, eresp) =
            Button::new(Kind::Secondary, "Exit").small().show_right(ui, p, rx, cy, Id::unique("op-exit"));
        if eresp.clicked() {
            self.request_exit(&ctx, library, settings, stt);
        }
        rx = er.left() - 8.0;

        let (sr, sresp) = Button::new(Kind::Ghost, if compact { "Single" } else { "Single Screen" })
            .small()
            .show_right(ui, p, rx, cy, Id::unique("op-single"));
        if sresp.clicked() {
            actions.push(Action::ToggleProjectorWindow);
        }
        rx = sr.left() - 8.0;

        // Compact Stage options popup (Fullscreen, Theme, Next-Verse Wheel toggle).
        let (st_r, st_resp) = Button::new(Kind::Secondary, "Stage ›")
            .small()
            .show_right(ui, p, rx, cy, Id::unique("op-stage-menu"));
        crate::menu::popup(&st_resp, p).show(|ui| {
            ui.set_min_width(210.0);
            let fs_label = if self.projector_fullscreen {
                "Exit Projector Fullscreen (F)"
            } else {
                "Projector Fullscreen (F)"
            };
            if ui.selectable_label(self.projector_fullscreen, fs_label).clicked() {
                self.projector_fullscreen_cmd = Some(!self.projector_fullscreen);
            }
            ui.separator();
            ui.label(egui::RichText::new("Stage Theme").size(11.0).color(p.ink_3));
            for t in [
                StageTheme::PureBlack,
                StageTheme::FollowApp,
                StageTheme::Dark,
                StageTheme::Sepia,
                StageTheme::Light,
            ] {
                if ui.selectable_label(self.stage_theme == t, t.label()).clicked() {
                    self.stage_theme = t;
                }
            }
            ui.separator();
            let preview_lbl = if self.show_next_preview {
                "✓ Show Next-Verse Wheel (P)"
            } else {
                "Show Next-Verse Wheel (P)"
            };
            if ui.selectable_label(self.show_next_preview, preview_lbl).clicked() {
                self.show_next_preview = !self.show_next_preview;
            }
            let clean_lbl = if self.clean_stage {
                "✓ Clean Single-Screen Stage"
            } else {
                "Clean Single-Screen Stage"
            };
            if ui.selectable_label(self.clean_stage, clean_lbl).clicked() {
                self.clean_stage = !self.clean_stage;
                settings.presenter_clean_stage = self.clean_stage;
            }
        });
        rx = st_r.left() - 8.0;

        let active_abbrev = library
            .get(&settings.translation)
            .map(|e| e.meta.abbrev.clone())
            .unwrap_or_else(|| settings.translation.to_uppercase());
        let (tr_r, trans_resp) = Button::new(Kind::Secondary, &format!("{active_abbrev} ›"))
            .small()
            .show_right(ui, p, rx, cy, Id::unique("op-translation"));
        show_translation_popup(&trans_resp, p, library, settings, actions);
        let right_limit = tr_r.left() - 12.0;

        // Left-aligned live controls: LIVE dot · Ref · Prev / Next · Blank · Listen · Audio · Rec
        // Inset past macOS traffic lights when the main window isn't fullscreen.
        let left_inset = if cfg!(target_os = "macos") && !ui.input(|i| i.viewport().fullscreen.unwrap_or(false)) {
            86.0
        } else {
            16.0
        };
        let mut x = top_rect.left() + left_inset;
        let live_badge = if self.blackout { "BLANK" } else { "LIVE" };
        let live_color = if self.blackout { p.ink_3 } else { Color32::from_rgb(0x2E, 0x9E, 0x5B) };
        let b_rect = Rect::from_min_size(pos2(x, cy - 10.0), vec2(52.0, 20.0));
        ui.painter().rect_filled(b_rect, 10.0, live_color.linear_multiply(0.18));
        ui.painter().text(b_rect.center(), Align2::CENTER_CENTER, live_badge, theme::ui_bold(10.0), live_color);
        x = b_rect.right() + 10.0;

        let ref_text = match content {
            super::stage::StageContent::Ready { current, .. } => {
                format!("{} · {}", current.reference_label, current.translation_abbrev)
            }
            super::stage::StageContent::Pending { reference_label, translation_abbrev } => {
                format!("{reference_label} · {translation_abbrev}")
            }
            super::stage::StageContent::Error { reference_label, .. } => reference_label.clone(),
        };
        let ref_max_w = (right_limit - x - 420.0).clamp(80.0, 210.0);
        let ref_elided = crate::pages::elide(ui.painter(), &ref_text, &theme::ui_semibold(13.5), ref_max_w);
        let ref_g = ui.painter().layout_no_wrap(ref_elided, theme::ui_semibold(13.5), p.ink);
        ui.painter().galley(pos2(x, cy - ref_g.size().y / 2.0), ref_g.clone(), p.ink);
        x += ref_g.size().x + 12.0;

        let (pr, presp) = Button::new(Kind::Secondary, if compact { "←" } else { "← Prev" })
            .small()
            .show_left(ui, p, x, cy, Id::unique("op-prev"));
        if presp.clicked() {
            self.step_prev(library, &settings.translation, now);
        }
        x = pr.right() + 6.0;

        let (nr, nresp) = Button::new(Kind::Primary, if compact { "→" } else { "Next →" })
            .small()
            .show_left(ui, p, x, cy, Id::unique("op-next"));
        if nresp.clicked() {
            self.step_next(library, &settings.translation, now);
        }
        x = nr.right() + 10.0;

        if x + 64.0 < right_limit {
            let blank_lbl = if self.blackout { "Unblank" } else { "Blank (B)" };
            let (br, bresp) = Button::new(if self.blackout { Kind::Primary } else { Kind::Secondary }, blank_lbl)
                .small()
                .show_left(ui, p, x, cy, Id::unique("op-blank"));
            if bresp.clicked() {
                self.blackout = !self.blackout;
            }
            x = br.right() + 6.0;
        }

        if x + 68.0 < right_limit {
            let listen_label = match &stt.status {
                SttStatus::LoadingModel(_) => "Loading…",
                SttStatus::Listening { .. } => "• Live (L)",
                _ => "Listen (L)",
            };
            let (lr, lresp) = Button::new(if stt.is_active() { Kind::Primary } else { Kind::Secondary }, listen_label)
                .small()
                .show_left(ui, p, x, cy, Id::unique("op-listen"));
            if lresp.clicked() {
                self.toggle_listening(&ctx, library, settings, stt);
            }
            x = lr.right() + 6.0;
        }

        if x + 64.0 < right_limit {
            x = show_audio_source_control(ui, &ctx, p, x, cy, library, settings, stt, Id::unique("op-audio-src"))
                .right()
                + 6.0;
        }

        if x + 68.0 < right_limit {
            let rec_clicked = if stt.is_recording() {
                let rec_label = format!("● REC {}", sermon::format_hms(stt.recording_elapsed_secs()));
                show_recording_pill_left(ui, x, cy, &rec_label, Id::unique("op-sermon-rec")).1.clicked()
            } else {
                Button::new(Kind::Secondary, "● Rec")
                    .small()
                    .show_left(ui, p, x, cy, Id::unique("op-sermon-rec"))
                    .1
                    .clicked()
            };
            if rec_clicked {
                self.toggle_recording(&ctx, library, settings, stt);
            }
        }

        // Main 2-column split: Left = Live Stage Preview + Quick Jump; Right = Calm Verification Rail.
        let body = Rect::from_min_max(pos2(full.left(), top_rect.bottom()), full.max);
        let right_w = (body.width() * 0.44).clamp(360.0, 480.0);
        let left_rect = Rect::from_min_max(body.min, pos2(body.right() - right_w, body.bottom()));
        let right_rect = Rect::from_min_max(pos2(left_rect.right(), body.top()), body.max);

        self.show_left_stage_pane(
            ui,
            left_rect,
            library,
            settings,
            stt,
            content,
            stage_colors,
            transition,
            blackout_t,
            now,
            actions,
        );
        self.show_verification_rail(ui, right_rect, library, settings, stt, now, actions);
    }

    #[allow(clippy::too_many_arguments)]
    fn show_left_stage_pane(
        &mut self,
        ui: &mut Ui,
        rect: Rect,
        library: &Library,
        settings: &mut Settings,
        stt: &mut SttController,
        content: &super::stage::StageContent,
        stage_colors: StageColors,
        transition: f32,
        blackout_t: f32,
        now: f64,
        actions: &mut Vec<Action>,
    ) {
        let ctx = ui.ctx().clone();
        let p = settings.theme.palette();
        let pad = 20.0;
        let inner_w = (rect.width() - pad * 2.0).max(200.0);
        let mut y = rect.top() + 18.0;

        // 16:9 Live Stage Monitor (mirrors audience projector output cleanly).
        let max_mon_h = (rect.height() - 180.0).max(180.0);
        let mon_h = (inner_w * 9.0 / 16.0).min(max_mon_h);
        let mon_w = (mon_h * 16.0 / 9.0).min(inner_w);
        let mon_rect = Rect::from_min_size(pos2(rect.center().x - mon_w * 0.5, y), vec2(mon_w, mon_h));
        ui.painter().rect_stroke(mon_rect.expand(1.0), 10.0, Stroke::new(1.0, p.border), egui::StrokeKind::Outside);
        paint_stage(
            ui,
            mon_rect,
            content,
            self.stage_theme,
            settings.theme,
            stage_colors,
            settings.typo.red_letters,
            self.show_next_preview,
            transition,
            self.roll_dir,
            blackout_t,
            true,
            &mut self.stage_cache.preview,
        );
        let mon_resp = ui.interact(mon_rect, Id::unique("op-monitor-wheel"), Sense::click());
        if mon_resp.hovered() {
            let scroll_y = ui.input(|i| i.smooth_scroll_delta.y);
            if self.handle_scroll(scroll_y, library, &settings.translation, now) {
                ctx.request_repaint();
            }
        }
        if mon_resp.clicked()
            && let Some(pt) = mon_resp.interact_pointer_pos()
        {
            if pt.y < mon_rect.top() + mon_rect.height() * 0.30 {
                self.step_prev(library, &settings.translation, now);
            } else {
                self.step_next(library, &settings.translation, now);
            }
        }
        y = mon_rect.bottom() + 14.0;

        // Quick Jump or Paraphrase bar (valid ref projects live; phrases jump to Verification Rail).
        let jump_rect = Rect::from_min_size(pos2(mon_rect.left(), y), vec2(mon_rect.width(), 34.0));
        let mut jui = ui.new_child(egui::UiBuilder::new().max_rect(jump_rect).layout(egui::Layout::left_to_right(Align::Center)));
        let resp = jui.add(
            egui::TextEdit::singleline(&mut self.jump_input)
                .id(Id::unique("op-jump-field"))
                .desired_width(mon_rect.width())
                .hint_text("Jump to verse or paraphrase… (e.g. John 3:16 or 'do not worry') · /"),
        );
        if self.focus_jump_requested {
            resp.request_focus();
            self.focus_jump_requested = false;
        }
        if resp.lost_focus() && jui.input(|i| i.key_pressed(Key::Enter)) {
            self.submit_jump_input(now);
        }
        y = jump_rect.bottom() + 12.0;

        // On-demand Hardware-Matched Model Setup card (shown ONLY when no speech model is installed).
        let data_dir = library.data_dir();
        let has_model = stt_models::first_installed(data_dir, settings.stt_model).is_some();
        if !has_model && y + 76.0 <= rect.bottom() - 12.0 {
            let hw = crate::stt::hardware::recommendation();
            let card = Rect::from_min_size(pos2(mon_rect.left(), y), vec2(mon_rect.width(), 72.0));
            ui.painter().rect_filled(card, 10.0, p.paper);
            ui.painter().rect_stroke(card, 10.0, Stroke::new(1.0, p.accent), egui::StrokeKind::Inside);
            let mut right = card.right() - 12.0;
            if let Some(dl) = &stt.download {
                ui.painter().text(
                    pos2(right, card.center().y),
                    Align2::RIGHT_CENTER,
                    dl.summary(),
                    theme::ui_semibold(11.5),
                    p.accent,
                );
            } else {
                let (cfg_r, cfg_resp) = Button::new(Kind::Ghost, "All Models…")
                    .small()
                    .show_right(ui, p, right, card.center().y, Id::unique("op-hw-models"));
                if cfg_resp.clicked() {
                    actions.push(Action::OpenSettings(SettingsTab::Presentation));
                }
                right = cfg_r.left() - 6.0;
                let dl_lbl = format!("Download {} (~{} MB)", hw.model.tier_label(), hw.model.approx_size_mb());
                let (dl_r, dl_resp) = Button::new(Kind::Primary, &dl_lbl)
                    .small()
                    .show_right(ui, p, right, card.center().y, Id::unique("op-hw-dl"));
                if dl_resp.clicked() {
                    settings.stt_model = hw.model;
                    let wake_ctx = ctx.clone();
                    stt.start_download(data_dir.to_path_buf(), hw.model, move || wake_ctx.request_repaint());
                }
                right = dl_r.left() - 10.0;
            }
            let text_w = (right - card.left() - 14.0).max(80.0);
            let title = format!("Recommended for your computer ({})", hw.computer_summary);
            ui.painter().text(
                pos2(card.left() + 12.0, card.top() + 22.0),
                Align2::LEFT_CENTER,
                crate::pages::elide(ui.painter(), &title, &theme::ui_semibold(12.0), text_w),
                theme::ui_semibold(12.0),
                p.ink,
            );
            ui.painter().text(
                pos2(card.left() + 12.0, card.top() + 46.0),
                Align2::LEFT_CENTER,
                crate::pages::elide(ui.painter(), &hw.reason, &text::SMALL.font(), text_w),
                text::SMALL.font(),
                p.ink_2,
            );
            y = card.bottom() + 10.0;
        }

        // Concise live status / error line beneath the monitor.
        if let SttStatus::Error(err) = &stt.status {
            let err_rect = Rect::from_min_size(pos2(mon_rect.left(), y), vec2(mon_rect.width(), 32.0));
            ui.painter().rect_filled(err_rect, 8.0, p.accent_soft);
            ui.painter().text(
                pos2(err_rect.left() + 10.0, err_rect.center().y),
                Align2::LEFT_CENTER,
                crate::pages::elide(ui.painter(), err, &text::SMALL.font(), (err_rect.width() - 20.0).max(60.0)),
                text::SMALL.font(),
                p.accent,
            );
        } else if let Some(status) = &self.live_status {
            ui.painter().text(
                pos2(mon_rect.left() + 2.0, y + 10.0),
                Align2::LEFT_CENTER,
                crate::pages::elide(ui.painter(), status, &text::SMALL.font(), mon_rect.width()),
                text::SMALL.font(),
                p.ink_2,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn show_verification_rail(
        &mut self,
        ui: &mut Ui,
        rect: Rect,
        library: &Library,
        settings: &mut Settings,
        stt: &mut SttController,
        now: f64,
        actions: &mut Vec<Action>,
    ) {
        let p = settings.theme.palette();
        ui.painter().rect_filled(rect, 0.0, p.paper);
        ui.painter().vline(rect.left() + 0.5, rect.y_range(), Stroke::new(1.0, p.separator));

        // Simple 2-tab header: `Live & Verify` | `Chapter`
        let tabs_rect = Rect::from_min_size(rect.min, vec2(rect.width(), 40.0));
        ui.painter().hline(tabs_rect.x_range(), tabs_rect.bottom() - 0.5, Stroke::new(1.0, p.separator));
        let tab_specs = [
            (
                OperatorTab::Verify,
                if self.voice_suggestions.is_empty() {
                    "Live & Verify".to_string()
                } else {
                    format!("Live & Verify ({})", self.voice_suggestions.len())
                },
            ),
            (OperatorTab::Chapter, "Chapter".to_string()),
        ];
        let tab_w = (tabs_rect.width() - 16.0) / 2.0;
        for (idx, (tab, label)) in tab_specs.iter().enumerate() {
            let r = Rect::from_min_size(
                pos2(tabs_rect.left() + 8.0 + idx as f32 * tab_w, tabs_rect.top() + 5.0),
                vec2(tab_w - 4.0, 30.0),
            );
            let selected = self.operator_tab == *tab;
            let resp = ui.interact(r, Id::unique(("op-desk-tab", idx)), Sense::click());
            if selected {
                ui.painter().rect_filled(r, 7.0, p.accent_soft);
            } else if resp.hovered() {
                ui.painter().rect_filled(r, 7.0, p.fill);
            }
            ui.painter().text(
                r.center(),
                Align2::CENTER_CENTER,
                label,
                if selected { theme::ui_semibold(12.5) } else { theme::ui_medium(12.5) },
                if selected { p.accent } else { p.ink_2 },
            );
            if resp.clicked() {
                self.operator_tab = *tab;
            }
        }

        let body_rect = Rect::from_min_max(pos2(rect.left(), tabs_rect.bottom()), rect.max);
        let mut body_ui =
            ui.new_child(egui::UiBuilder::new().max_rect(body_rect).layout(egui::Layout::top_down(Align::Min)));
        body_ui.set_clip_rect(body_rect);

        match self.operator_tab {
            OperatorTab::Verify => self.show_verify_tab(&mut body_ui, library, settings, stt, now, actions),
            OperatorTab::Chapter => self.show_chapter_tab(&mut body_ui, library, settings, now),
        }
    }

    fn show_verify_tab(
        &mut self,
        ui: &mut Ui,
        library: &Library,
        settings: &mut Settings,
        stt: &mut SttController,
        now: f64,
        actions: &mut Vec<Action>,
    ) {
        let p = settings.theme.palette();

        // Compact editable correction / paraphrase search input at top of rail.
        let search_bar = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), 44.0));
        let _ = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover());
        ui.painter().hline(search_bar.x_range(), search_bar.bottom() - 0.5, Stroke::new(1.0, p.separator));
        let field_rect = search_bar.shrink2(vec2(12.0, 6.0));
        let mut fui =
            ui.new_child(egui::UiBuilder::new().max_rect(field_rect).layout(egui::Layout::left_to_right(Align::Center)));
        let resp = fui.add(
            egui::TextEdit::singleline(&mut self.search_input)
                .id(Id::unique("op-desk-search"))
                .desired_width(field_rect.width())
                .hint_text("Correct a heard phrase or search paraphrase / verse…"),
        );
        if resp.lost_focus() && fui.input(|i| i.key_pressed(Key::Enter)) {
            let trimmed = self.search_input.trim().to_string();
            if let Some(parsed) = bible_core::reference::parse(&trimmed) {
                self.set_verse(VerseRef::new(parsed.book, parsed.chapter, parsed.verse.unwrap_or(1)), now);
                self.search_input.clear();
            }
        }

        ScrollArea::vertical().id_salt("op-verify-scroll").auto_shrink([false, false]).show(ui, |ui| {
            ui.add_space(10.0);

            // 1. Active Pending Jump / Recovery banner (when waiting for 1-click confirmation).
            match self.voice_banner.clone() {
                VoiceBanner::PendingJump(pending) => {
                    let (card, _) = ui.allocate_exact_size(vec2(ui.available_width(), 64.0), Sense::hover());
                    let c = card.shrink2(vec2(10.0, 2.0));
                    ui.painter().rect_filled(c, 8.0, p.accent_soft);
                    ui.painter().rect_stroke(c, 8.0, Stroke::new(1.0, p.accent), egui::StrokeKind::Inside);
                    let (dr, dresp) = Button::new(Kind::Ghost, "Dismiss").small().show_right(
                        ui,
                        p,
                        c.right() - 8.0,
                        c.center().y,
                        Id::unique("op-pend-dismiss"),
                    );
                    let (_, jresp) = Button::new(Kind::Primary, &format!("Go: {}", pending.label)).small().show_right(
                        ui,
                        p,
                        dr.left() - 6.0,
                        c.center().y,
                        Id::unique("op-pend-go"),
                    );
                    ui.painter().text(
                        pos2(c.left() + 10.0, c.top() + 20.0),
                        Align2::LEFT_CENTER,
                        pending.reason,
                        theme::ui_semibold(12.0),
                        p.accent,
                    );
                    ui.painter().text(
                        pos2(c.left() + 10.0, c.top() + 40.0),
                        Align2::LEFT_CENTER,
                        crate::pages::elide(ui.painter(), &pending.heard, &text::SMALL.font(), (c.width() - 180.0).max(60.0)),
                        text::SMALL.font(),
                        p.ink_2,
                    );
                    if jresp.clicked() {
                        self.accept_pending_jump(pending.vref, pending.translation, library, settings, now, actions);
                    } else if dresp.clicked() {
                        self.clear_voice_banner();
                    }
                    ui.add_space(6.0);
                }
                VoiceBanner::AutoRecovery(rec) => {
                    let (card, _) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover());
                    let c = card.shrink2(vec2(10.0, 2.0));
                    ui.painter().rect_filled(c, 8.0, p.accent_soft);
                    let (_, uresp) = Button::new(Kind::Secondary, "Undo (Z)").small().show_right(
                        ui,
                        p,
                        c.right() - 8.0,
                        c.center().y,
                        Id::unique("op-rec-undo"),
                    );
                    ui.painter().text(
                        pos2(c.left() + 10.0, c.center().y),
                        Align2::LEFT_CENTER,
                        format!("Auto-projected {}", rec.projected_label),
                        theme::ui_semibold(12.0),
                        p.ink,
                    );
                    if uresp.clicked() {
                        self.undo_auto_paraphrase(now);
                    }
                    ui.add_space(6.0);
                }
                _ => {}
            }

            // 2. Live Transcript Verification Feed (so speakers/operators can verify what STT heard).
            let phase_label = if !stt.is_active() {
                "Mic Idle".to_string()
            } else {
                match self.tracker.phase() {
                    ReadingPhase::Reading => "Listening · Following Verse".to_string(),
                    ReadingPhase::Commenting => "Listening · Holding (Preaching)".to_string(),
                    ReadingPhase::Waiting => "Listening · Ready".to_string(),
                }
            };
            let (hdr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
            ui.painter().text(
                pos2(hdr.left() + 12.0, hdr.center().y),
                Align2::LEFT_CENTER,
                "LIVE TRANSCRIPT",
                theme::ui_bold(10.5),
                p.ink_3,
            );
            ui.painter().text(
                pos2(hdr.right() - 12.0, hdr.center().y),
                Align2::RIGHT_CENTER,
                phase_label,
                theme::ui_semibold(11.0),
                if stt.is_active() { p.accent } else { p.ink_3 },
            );

            // Live audio level hairline when active.
            if stt.is_active() {
                let (bar_outer, _) = ui.allocate_exact_size(vec2(ui.available_width(), 8.0), Sense::hover());
                let bar = Rect::from_min_size(pos2(bar_outer.left() + 12.0, bar_outer.center().y - 2.0), vec2((bar_outer.width() - 24.0).max(40.0), 4.0));
                ui.painter().rect_filled(bar, 2.0, p.fill);
                let lvl = stt.level();
                if lvl > 0.01 {
                    ui.painter().rect_filled(Rect::from_min_size(bar.min, vec2(bar.width() * lvl, 4.0)), 2.0, p.accent);
                }
            }

            if self.last_transcript.is_empty() && self.recent_transcripts.is_empty() {
                let (empty_r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
                ui.painter().text(
                    pos2(empty_r.left() + 12.0, empty_r.center().y),
                    Align2::LEFT_CENTER,
                    "Click Listen (L) to follow live speech and verify heard text here.",
                    text::SMALL.font(),
                    p.ink_3,
                );
            } else {
                // Show recent utterances (newest first, up to 5) with 1-click "Verify" to edit/search.
                let mut lines: Vec<String> = self.recent_transcripts.iter().rev().take(5).cloned().collect();
                if !self.last_transcript.is_empty()
                    && lines.first().map(String::as_str) != Some(self.last_transcript.as_str())
                {
                    lines.insert(0, self.last_transcript.clone());
                    lines.truncate(5);
                }
                let mut copy_to_search: Option<String> = None;
                for (idx, line) in lines.iter().enumerate() {
                    let row_w = (ui.available_width() - 24.0).max(140.0);
                    let wrap_w = (row_w - 64.0).max(80.0);
                    let font = theme::ui_font(if idx == 0 { 12.5 } else { 11.5 });
                    let color = if idx == 0 { p.ink } else { p.ink_2 };
                    let galley = self.console_galleys.get_or_layout(ui.painter(), line, wrap_w, font, false);
                    let h = (galley.size().y + 14.0).max(30.0);
                    let (outer, _) = ui.allocate_exact_size(vec2(ui.available_width(), h + 4.0), Sense::hover());
                    let card = outer.shrink2(vec2(10.0, 2.0));
                    ui.painter().rect_filled(card, 7.0, if idx == 0 { p.sidebar } else { p.paper });
                    ui.painter().rect_stroke(card, 7.0, Stroke::new(1.0, p.separator), egui::StrokeKind::Inside);
                    ui.painter().galley(pos2(card.left() + 10.0, card.top() + 7.0), galley, color);
                    let (_, fresp) = Button::new(Kind::Ghost, "Match")
                        .small()
                        .show_right(ui, p, card.right() - 6.0, card.center().y, Id::unique(("op-tr-fix", idx)));
                    if fresp.clicked() {
                        copy_to_search = Some(line.clone());
                    }
                }
                if let Some(txt) = copy_to_search {
                    self.search_input = txt;
                }
            }

            ui.add_space(10.0);

            // 3. Paraphrase & Quote Suggestions (from live voice OR manual correction search).
            let q = self.search_input.trim().to_string();
            if q.is_empty() {
                if !self.voice_suggestions.is_empty() {
                    let (sh, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
                    ui.painter().text(
                        pos2(sh.left() + 12.0, sh.center().y),
                        Align2::LEFT_CENTER,
                        "PARAPHRASE & VERSE MATCHES · PRESS 1–3 OR CLICK",
                        theme::ui_bold(10.5),
                        p.ink_3,
                    );
                    let sugs = self.voice_suggestions.clone();
                    for (i, sug) in sugs.iter().take(3).enumerate() {
                        let meta = format!("[{}] {} · {}%", i + 1, sug.source, (sug.score * 100.0).round() as i32);
                        if paint_verse_card(
                            ui,
                            p,
                            &mut self.console_galleys,
                            &sug.label,
                            &meta,
                            &sug.snippet,
                            sug.vref == self.verse,
                            Id::unique(("op-vsug", i)),
                        ) {
                            self.set_verse(sug.vref, now);
                            self.live_status = Some(format!("Projected {}", sug.label));
                        }
                    }
                }
            } else {
                // Direct reference card when user typed a Bible reference.
                if let Some(parsed) = bible_core::reference::parse(&q) {
                    let target = VerseRef::new(parsed.book, parsed.chapter, parsed.verse.unwrap_or(1));
                    let lbl = format_vref(target);
                    if paint_verse_card(
                        ui,
                        p,
                        &mut self.console_galleys,
                        &lbl,
                        "Direct reference",
                        "Click to project immediately",
                        target == self.verse,
                        Id::unique("op-search-direct-ref"),
                    ) {
                        self.set_verse(target, now);
                        self.search_input.clear();
                    }
                }
                self.show_cached_search_results(ui, library, settings, stt, &q, now);
            }

            // 4. Compact Sermons link footer (keeps saved session transcripts 1 click away).
            ui.add_space(12.0);
            let (foot, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
            ui.painter().hline(foot.x_range(), foot.top() + 0.5, Stroke::new(1.0, p.separator));
            let rec_txt = if stt.is_recording() {
                format!("Recording session ({})", sermon::format_hms(stt.recording_elapsed_secs()))
            } else {
                "Session recordings & transcripts".to_string()
            };
            ui.painter().text(
                pos2(foot.left() + 12.0, foot.center().y),
                Align2::LEFT_CENTER,
                rec_txt,
                text::SMALL.font(),
                p.ink_3,
            );
            let (_, lib_resp) = Button::new(Kind::Ghost, "Sermons ›")
                .small()
                .show_right(ui, p, foot.right() - 10.0, foot.center().y, Id::unique("op-sermons-link"));
            if lib_resp.clicked() {
                self.request_exit(&ui.ctx().clone(), library, settings, stt);
                if !self.confirm_exit_open {
                    actions.push(Action::OpenPage(crate::pages::Page::Sermons));
                }
            }
            ui.add_space(8.0);
        });
    }

    fn show_cached_search_results(
        &mut self,
        ui: &mut Ui,
        library: &Library,
        settings: &Settings,
        stt: &mut SttController,
        q: &str,
        now: f64,
    ) {
        let p = settings.theme.palette();
        let word_count = q.split_whitespace().count();
        if word_count >= 2 {
            let locals = local_paraphrase_translations(library, &settings.translation);
            if !locals.is_empty() {
                let sem_ready = stt.semantic.is_ready();
                let cur_ch = Some(self.verse.chapter_idx());
                if self.search_cache.last_typed_query != q {
                    self.search_cache.last_typed_query = q.to_string();
                    self.search_cache.last_typed_at = now;
                }
                let sem_cached = if sem_ready { stt.semantic.cached_ui_result_for(q, 8) } else { None };
                let need_recompute = self.search_cache.paraphrase_query != q
                    || self.search_cache.paraphrase_translation_id != settings.translation
                    || self.search_cache.paraphrase_chapter != cur_ch
                    || (sem_ready && !self.search_cache.paraphrase_sem_included && sem_cached.is_some());

                if need_recompute {
                    let refs: Vec<&Translation> = locals.iter().map(|t| t.as_ref()).collect();
                    let lex = speech_match::suggest_verses(&refs, q, Some(self.verse), 6);
                    let sem_hits = sem_cached.unwrap_or_default();
                    let sem_included = !sem_hits.is_empty() || !sem_ready;
                    self.search_cache.paraphrase_hits =
                        build_hybrid_suggestions(&refs, &lex, &sem_hits, false, 5);
                    self.search_cache.paraphrase_query = q.to_string();
                    self.search_cache.paraphrase_translation_id = settings.translation.clone();
                    self.search_cache.paraphrase_chapter = cur_ch;
                    self.search_cache.paraphrase_sem_included = sem_included;
                } else if sem_ready
                    && !self.search_cache.paraphrase_sem_included
                    && sem_cached.is_none()
                    && now - self.search_cache.last_typed_at >= 0.25
                {
                    let wake_ctx = ui.ctx().clone();
                    let _ = stt.semantic.search_async(q, 8, move || wake_ctx.request_repaint());
                }

                if !self.search_cache.paraphrase_hits.is_empty() {
                    let (sh, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
                    ui.painter().text(
                        pos2(sh.left() + 12.0, sh.center().y),
                        Align2::LEFT_CENTER,
                        "PARAPHRASE MATCHES",
                        theme::ui_bold(10.5),
                        p.ink_3,
                    );
                    let hits = self.search_cache.paraphrase_hits.clone();
                    for (i, sug) in hits.iter().take(4).enumerate() {
                        let meta = format!("{} · {}%", sug.source, (sug.score * 100.0).round() as i32);
                        if paint_verse_card(
                            ui,
                            p,
                            &mut self.console_galleys,
                            &sug.label,
                            &meta,
                            &sug.snippet,
                            sug.vref == self.verse,
                            Id::unique(("op-para-hit", i)),
                        ) {
                            self.set_verse(sug.vref, now);
                        }
                    }
                }
            }
        }

        if let Some(t) = local_index_translation(library, &settings.translation) {
            if self.search_cache.query != q || self.search_cache.translation_id != settings.translation {
                let query = Query::parse(q, false);
                let indices = t.search_index().search(&t, &query, Scope::All);
                self.search_cache.query = q.to_string();
                self.search_cache.translation_id = settings.translation.clone();
                self.search_cache.abbrev = t.meta.abbrev.clone();
                self.search_cache.hits = indices
                    .into_iter()
                    .take(20)
                    .filter_map(|idx| {
                        let v = t.verse_view(idx)?;
                        let vref = v.reference();
                        Some((vref, format_vref(vref), truncate_utf8(&v.plain_text(), 110)))
                    })
                    .collect();
            }
            if !self.search_cache.hits.is_empty() {
                let (kh, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
                ui.painter().text(
                    pos2(kh.left() + 12.0, kh.center().y),
                    Align2::LEFT_CENTER,
                    format!("EXACT MATCHES ({})", self.search_cache.abbrev),
                    theme::ui_bold(10.5),
                    p.ink_3,
                );
                let hits = self.search_cache.hits.clone();
                for (i, (vref, label, snippet)) in hits.iter().take(12).enumerate() {
                    if paint_verse_card(
                        ui,
                        p,
                        &mut self.console_galleys,
                        label,
                        "",
                        snippet,
                        *vref == self.verse,
                        Id::unique(("op-search-hit", i, vref.book.0, vref.chapter, vref.verse)),
                    ) {
                        self.set_verse(*vref, now);
                    }
                }
            }
        }
    }

    fn show_chapter_tab(&mut self, ui: &mut Ui, library: &Library, settings: &Settings, now: f64) {
        let p = settings.theme.palette();
        let rect = ui.max_rect();
        let live_ch = self.verse.chapter_idx();

        let header = Rect::from_min_size(rect.min, vec2(rect.width(), 42.0));
        ui.painter().hline(header.x_range(), header.bottom() - 0.5, Stroke::new(1.0, p.separator));
        let title = format!("{} {}", live_ch.book().info().name, live_ch.chapter());
        ui.painter().text(
            pos2(header.left() + 14.0, header.center().y),
            Align2::LEFT_CENTER,
            title,
            theme::ui_semibold(13.5),
            p.ink,
        );

        let (nc_r, nc_resp) = Button::new(Kind::Ghost, "Next Ch ›")
            .small()
            .enabled(live_ch.next().is_some())
            .show_right(ui, p, header.right() - 10.0, header.center().y, Id::unique("op-next-ch"));
        if nc_resp.clicked()
            && let Some(nc) = live_ch.next()
        {
            self.set_verse(VerseRef::new(nc.book(), nc.chapter(), 1), now);
        }
        let (_, pc_resp) = Button::new(Kind::Ghost, "‹ Prev Ch")
            .small()
            .enabled(live_ch.prev().is_some())
            .show_right(ui, p, nc_r.left() - 6.0, header.center().y, Id::unique("op-prev-ch"));
        if pc_resp.clicked()
            && let Some(pc) = live_ch.prev()
        {
            self.set_verse(VerseRef::new(pc.book(), pc.chapter(), 1), now);
        }

        let list_rect = Rect::from_min_max(pos2(rect.left(), header.bottom()), rect.max);
        let mut list_ui =
            ui.new_child(egui::UiBuilder::new().max_rect(list_rect).layout(egui::Layout::top_down(Align::Min)));
        list_ui.set_clip_rect(list_rect);

        let ch_data = library.chapter(&settings.translation, live_ch);
        match ch_data {
            Chapter::Ready(t) => {
                let row_w = list_rect.width();
                self.chapter_cache.ensure_measured(&t, live_ch, &settings.translation, row_w, list_ui.painter());
                let total_h = self.chapter_cache.total_height;
                let auto_scroll = self.last_scrolled_verse != Some(self.verse);
                let mut clicked_v: Option<u8> = None;

                ScrollArea::vertical().id_salt("op-chapter-scroll").auto_shrink([false, false]).show_viewport(
                    &mut list_ui,
                    |ui, viewport| {
                        let (full_r, _) = ui.allocate_exact_size(vec2(row_w, total_h), Sense::hover());
                        if auto_scroll
                            && let Some(pos) =
                                self.chapter_cache.verses.iter().position(|(n, _)| *n == self.verse.verse)
                        {
                            let vy = self.chapter_cache.prefix_y[pos];
                            let vh = self.chapter_cache.row_heights[pos];
                            ui.scroll_to_rect(
                                Rect::from_min_size(pos2(full_r.left(), full_r.top() + vy), vec2(row_w, vh)),
                                Some(Align::Center),
                            );
                        }
                        let start = self.chapter_cache.prefix_y.partition_point(|&y| y < viewport.min.y - 80.0).saturating_sub(1);
                        for idx in start..self.chapter_cache.verses.len() {
                            let y = self.chapter_cache.prefix_y[idx];
                            if y > viewport.max.y + 80.0 {
                                break;
                            }
                            let h = self.chapter_cache.row_heights[idx];
                            let num = self.chapter_cache.verses[idx].0;
                            let row_r = Rect::from_min_size(pos2(full_r.left(), full_r.top() + y), vec2(row_w, h));
                            let active = self.verse.verse == num;
                            let resp = ui.interact(
                                row_r,
                                Id::unique(("op-cue-row", live_ch.book().0, live_ch.chapter(), num)),
                                Sense::click(),
                            );
                            if active {
                                ui.painter().rect_filled(row_r.shrink2(vec2(8.0, 2.0)), 8.0, p.accent_soft);
                            } else if resp.hovered() {
                                ui.painter().rect_filled(row_r.shrink2(vec2(8.0, 2.0)), 8.0, p.fill);
                            }
                            ui.painter().text(
                                pos2(row_r.left() + 20.0, row_r.top() + 14.0),
                                Align2::LEFT_TOP,
                                num.to_string(),
                                theme::ui_semibold(11.5),
                                if active { p.accent } else { p.ink_3 },
                            );
                            if let Some(galley) = self.chapter_cache.galleys.get(idx) {
                                ui.painter().galley(
                                    pos2(row_r.left() + 48.0, row_r.top() + 9.0),
                                    galley.clone(),
                                    if active { p.ink } else { p.ink_2 },
                                );
                            }
                            if resp.clicked() {
                                clicked_v = Some(num);
                            }
                        }
                    },
                );
                if auto_scroll {
                    self.last_scrolled_verse = Some(self.verse);
                }
                if let Some(v) = clicked_v {
                    self.set_verse(VerseRef::new(live_ch.book(), live_ch.chapter(), v), now);
                }
            }
            Chapter::Pending => {
                list_ui.centered_and_justified(|ui| {
                    ui.label(egui::RichText::new("Loading chapter…").color(p.ink_3));
                });
            }
            Chapter::Failed(msg) => {
                list_ui.centered_and_justified(|ui| {
                    ui.label(egui::RichText::new(msg).color(p.ink_3));
                });
            }
            Chapter::NoKey => {
                list_ui.centered_and_justified(|ui| {
                    ui.label(egui::RichText::new("Add an API key in Settings › Translations.").color(p.ink_3));
                });
            }
            Chapter::Missing => {
                list_ui.centered_and_justified(|ui| {
                    ui.label(egui::RichText::new("Chapter not available in this translation.").color(p.ink_3));
                });
            }
        }
    }
}

/// Renders a high-contrast warm-red recording status pill (`● REC HH:MM:SS`).
pub(super) fn show_recording_pill_left(
    ui: &mut Ui,
    left: f32,
    cy: f32,
    label: &str,
    id: Id,
) -> (Rect, egui::Response) {
    let font = theme::ui_semibold(12.0);
    let g = ui.painter().layout_no_wrap(label.to_string(), font, Color32::WHITE);
    let w = (g.size().x + 20.0).ceil();
    let h = 26.0;
    let rect = Rect::from_min_size(pos2(left, cy - h * 0.5), vec2(w, h));
    let resp = ui.interact(rect, id, Sense::click());
    let bg = if resp.hovered() {
        Color32::from_rgb(0xB3, 0x2F, 0x2A)
    } else {
        Color32::from_rgb(0xCC, 0x39, 0x33)
    };
    ui.painter().rect_filled(rect, 7.0, bg);
    ui.painter().galley(pos2(rect.left() + 10.0, rect.center().y - g.size().y * 0.5), g, Color32::WHITE);
    (rect, resp)
}

/// Shared audio input source button + popup menu used by both the Operator Desk and Single-Screen HUD.
#[allow(clippy::too_many_arguments)]
pub(super) fn show_audio_source_control(
    ui: &mut Ui,
    ctx: &egui::Context,
    p: &Palette,
    x: f32,
    cy: f32,
    library: &Library,
    settings: &mut Settings,
    stt: &mut SttController,
    id: Id,
) -> Rect {
    let recording = stt.is_recording();
    let (src_r, src_resp) = Button::new(Kind::Secondary, &format!("{} ›", settings.stt_source_mode.short_label()))
        .small()
        .enabled(!recording)
        .show_left(ui, p, x, cy, id);
    if recording {
        src_resp.on_hover_text("Stop recording to change audio input");
    } else {
        crate::menu::popup(&src_resp, p).show(|ui| {
            ui.set_min_width(250.0);
            for mode in AudioSourceMode::ALL {
                let selected = settings.stt_source_mode == mode;
                if ui.selectable_label(selected, mode.label()).clicked() && !selected {
                    settings.stt_source_mode = mode;
                    if stt.is_active() {
                        let wake_ctx = ctx.clone();
                        stt.start(
                            library.data_dir(),
                            settings.stt_model,
                            settings.stt_source_mode,
                            settings.stt_device.as_deref(),
                            move || wake_ctx.request_repaint(),
                        );
                    }
                }
            }
        });
    }
    src_r
}

pub(super) fn show_translation_popup(
    resp: &egui::Response,
    p: &Palette,
    library: &Library,
    settings: &mut Settings,
    actions: &mut Vec<Action>,
) {
    crate::menu::popup(resp, p).show(|ui| {
        ui.set_min_width(230.0);
        ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
            for entry in library.entries() {
                let id = &entry.meta.id;
                let suffix = match entry.kind {
                    EntryKind::Online(_) => " · Online",
                    _ => "",
                };
                let label = format!("{} ({}){}", entry.meta.name, entry.meta.abbrev, suffix);
                let selected = *id == settings.translation;
                if ui.selectable_label(selected, label).clicked() {
                    settings.translation = id.clone();
                    actions.push(Action::SetTranslation(id.clone()));
                }
            }
        });
    });
}

#[allow(clippy::too_many_arguments)]
fn paint_verse_card(
    ui: &mut Ui,
    p: &Palette,
    galleys: &mut TextGalleyCache,
    title: &str,
    meta: &str,
    snippet: &str,
    is_live: bool,
    id: Id,
) -> bool {
    let row_w = (ui.available_width() - 20.0).max(160.0);
    let wrap_w = (row_w - 24.0).max(100.0);
    let galley = galleys.get_or_layout(
        ui.painter(),
        snippet,
        wrap_w,
        FontId::new(12.5, theme::family(SERIF)),
        true,
    );
    let card_h = (galley.size().y + 40.0).max(62.0);
    let (outer, resp) = ui.allocate_exact_size(vec2(ui.available_width(), card_h + 6.0), Sense::click());
    let card = outer.shrink2(vec2(10.0, 3.0));
    ui.painter().rect_filled(
        card,
        8.0,
        if is_live {
            p.accent_soft
        } else if resp.hovered() {
            p.fill
        } else {
            p.sidebar
        },
    );
    ui.painter().rect_stroke(
        card,
        8.0,
        Stroke::new(1.0, if is_live { p.accent } else { p.border }),
        egui::StrokeKind::Inside,
    );

    let header_y = card.top() + 15.0;
    let title_galley = galleys.get_or_layout(ui.painter(), title, f32::INFINITY, theme::ui_semibold(12.5), false);
    let title_w = title_galley.size().x;
    ui.painter().galley(
        pos2(card.left() + 10.0, header_y - title_galley.size().y * 0.5),
        title_galley,
        if is_live { p.accent } else { p.ink },
    );
    let (lr, lresp) = Button::new(Kind::Primary, "Project").small().show_right(
        ui,
        p,
        card.right() - 8.0,
        header_y,
        id.with("live"),
    );
    if !meta.is_empty() {
        let meta_x = card.left() + 10.0 + title_w + 8.0;
        if meta_x + 36.0 < lr.left() - 6.0 {
            ui.painter().text(pos2(meta_x, header_y), Align2::LEFT_CENTER, meta, text::SMALL.font(), p.ink_3);
        }
    }
    ui.painter().galley(pos2(card.left() + 10.0, card.top() + 28.0), galley, p.ink_2);
    lresp.clicked() || resp.clicked()
}
