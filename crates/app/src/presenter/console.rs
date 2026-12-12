//! Operator Console UI: live stage monitor, responsive top bar, virtualized Chapter cue list,
//! cached + async debounced Search desk, and Service playlist / Sermon recorder panel.

use bible_core::books::{BOOKS, BookId, FIRST_NT_BOOK};
use bible_core::library::{Chapter, EntryKind, Library};
use bible_core::model::Translation;
use bible_core::search::{Query, Scope};
use bible_core::speech_match;
use bible_core::{ChapterIdx, VerseRef};
use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::{
    self, Align, Align2, Color32, FontId, Id, Key, Rect, ScrollArea, Sense, Stroke, Ui, pos2, vec2,
};

use crate::actions::Action;
use crate::app::Settings;
use crate::icons;
use crate::sermon;
use crate::stt::SttController;
use crate::stt::audio::AudioSourceMode;
use crate::stt::engine::SttStatus;
use crate::theme::{self, Palette, SERIF, text};
use crate::widgets::{self, Button, CapsuleButton, Kind};

use super::stage::{StageColors, StageTheme, format_vref, paint_stage, truncate_utf8};
use super::voice::{
    VoiceSuggestion, build_hybrid_suggestions, local_index_translation, local_paraphrase_translations,
};
use super::{OperatorTab, Presenter};

/// Cached per-chapter verse list + measured row geometry for virtualized Operator Chapter rendering.
#[derive(Default)]
pub(super) struct ChapterListCache {
    chapter: Option<ChapterIdx>,
    translation_id: String,
    row_w_bucket: i32,
    verses: Vec<(u8, String)>,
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
        let same_chapter = self.chapter == Some(ch) && self.translation_id == translation_id;
        if !same_chapter {
            self.chapter = Some(ch);
            self.translation_id = translation_id.to_string();
            self.verses = t.verses_in(ch).map(|v| (v.number, truncate_utf8(&v.plain_text(), 120))).collect();
            self.row_w_bucket = -1;
        }
        if self.row_w_bucket != w_bucket {
            self.row_w_bucket = w_bucket;
            self.row_heights.clear();
            self.row_heights.reserve(self.verses.len());
            self.prefix_y.clear();
            self.prefix_y.reserve(self.verses.len() + 1);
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
                        color: Color32::WHITE,
                        ..Default::default()
                    },
                );
                let h = (painter.layout_job(job).size().y + 18.0).max(40.0);
                self.row_heights.push(h);
                y += h;
            }
            self.prefix_y.push(y);
            self.total_height = y + 12.0;
        }
    }
}

/// Cached Search tab results + debounce state so full-Bible lexical search and ONNX semantic
/// embedding queries never run on every UI repaint.
#[derive(Default)]
pub(super) struct SearchCache {
    query: String,
    translation_id: String,
    abbrev: String,
    total_hits: usize,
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

        // Top operator bar (56 pt). Lay out right-aligned controls FIRST to establish `right_limit`
        // so left controls adapt/elide cleanly and never overlap at 1000–1280px widths.
        let top_h = 56.0;
        let top_rect = Rect::from_min_size(full.min, vec2(full.width(), top_h));
        ui.painter().rect_filled(top_rect, 0.0, p.paper);
        ui.painter().hline(top_rect.x_range(), top_rect.bottom() - 0.5, Stroke::new(1.0, p.separator));

        let cy = top_rect.center().y;
        let compact = top_rect.width() < 1180.0;

        // Right-aligned operator controls: {ABBREV} › · Stage › · Single Screen · Exit
        let mut rx = top_rect.right() - 16.0;
        let (er, eresp) =
            Button::new(Kind::Secondary, "Exit").small().show_right(ui, p, rx, cy, Id::unique("op-exit"));
        if eresp.clicked() {
            self.request_exit(&ctx, library, settings, stt);
        }
        rx = er.left() - 6.0;

        let single_lbl = if compact { "Single" } else { "Single Screen" };
        let (sr, sresp) = Button::new(Kind::Secondary, single_lbl).small().show_right(
            ui,
            p,
            rx,
            cy,
            Id::unique("op-single"),
        );
        if sresp.clicked() {
            actions.push(Action::ToggleProjectorWindow);
        }
        rx = sr.left() - 6.0;

        // Compact Stage › menu grouping Stage Theme + Previous/Next Wheel + Projector Fullscreen + Clean Stage.
        let (tr, tresp) = Button::new(Kind::Secondary, "Stage ›").small().show_right(
            ui,
            p,
            rx,
            cy,
            Id::unique("op-stage-menu"),
        );
        crate::menu::popup(&tresp, p).show(|ui| {
            ui.set_min_width(216.0);
            ui.label(egui::RichText::new("STAGE THEME").size(10.0).strong().color(p.ink_3));
            for theme in StageTheme::ALL {
                if ui.selectable_label(self.stage_theme == theme, theme.label()).clicked() {
                    self.stage_theme = theme;
                }
            }
            ui.separator();
            let wheel_lbl =
                if self.show_next_preview { "Wheel Context: On (P)" } else { "Wheel Context: Off (P)" };
            if ui.selectable_label(self.show_next_preview, wheel_lbl).clicked() {
                self.show_next_preview = !self.show_next_preview;
            }
            let proj_fs_lbl = if self.projector_fullscreen {
                "Exit Projector Fullscreen (F)"
            } else {
                "Projector Fullscreen (F)"
            };
            if ui.selectable_label(self.projector_fullscreen, proj_fs_lbl).clicked() {
                self.projector_fullscreen_cmd = Some(!self.projector_fullscreen);
            }
            let clean_lbl = if self.clean_stage {
                "Clean Stage (No Top Bar): On"
            } else {
                "Clean Stage (No Top Bar): Off"
            };
            if ui.selectable_label(self.clean_stage, clean_lbl).clicked() {
                self.clean_stage = !self.clean_stage;
                settings.presenter_clean_stage = self.clean_stage;
            }
        });
        rx = tr.left() - 6.0;

        let active_abbrev = library
            .get(&settings.translation)
            .map(|e| e.meta.abbrev.clone())
            .unwrap_or_else(|| settings.translation.to_uppercase());
        let (trans_r, trans_resp) = Button::new(Kind::Secondary, &format!("{active_abbrev} ›"))
            .small()
            .show_right(ui, p, rx, cy, Id::unique("op-translation"));
        show_translation_popup(&trans_resp, p, library, settings, actions);
        let right_limit = trans_r.left() - 10.0;

        // Left-aligned operator controls, bounded strictly by `right_limit`.
        let mut x = top_rect.left() + if cfg!(target_os = "macos") { 82.0 } else { 16.0 };

        // Live indicator badge + current reference
        let badge_label = if self.blackout { "BLANKED" } else { "LIVE" };
        let badge_kind =
            if self.blackout { widgets::BadgeKind::Neutral } else { widgets::BadgeKind::Success };
        let b_rect = widgets::badge(ui.painter(), p, x, cy, badge_kind, badge_label);
        x = b_rect.right() + if compact { 8.0 } else { 12.0 };

        let ref_text = match content {
            super::stage::StageContent::Ready { current, .. } => {
                format!("{} · {}", current.reference_label, current.translation_abbrev)
            }
            super::stage::StageContent::Pending { reference_label, translation_abbrev } => {
                format!("{reference_label} · {translation_abbrev}")
            }
            super::stage::StageContent::Error { reference_label, .. } => reference_label.clone(),
        };
        let ref_max_w = if compact {
            (right_limit - x - 410.0).clamp(80.0, 150.0)
        } else {
            (right_limit - x - 490.0).clamp(110.0, 220.0)
        };
        let ref_elided = crate::pages::elide(ui.painter(), &ref_text, &theme::ui_semibold(14.0), ref_max_w);
        let ref_g = ui.painter().layout_no_wrap(ref_elided, theme::ui_semibold(14.0), p.ink);
        ui.painter().galley(pos2(x, cy - ref_g.size().y / 2.0), ref_g.clone(), p.ink);
        x += ref_g.size().x + if compact { 10.0 } else { 14.0 };

        // Prev / Next buttons
        let (pr, presp) = Button::new(Kind::Secondary, if compact { "←" } else { "← Prev" })
            .small()
            .show_left(ui, p, x, cy, Id::unique("op-prev"));
        if presp.clicked() {
            self.step_prev(library, &settings.translation, now);
        }
        x = pr.right() + 6.0;

        let (nr, nresp) = Button::new(Kind::Primary, if compact { "→" } else { "Next →" }).small().show_left(
            ui,
            p,
            x,
            cy,
            Id::unique("op-next"),
        );
        if nresp.clicked() {
            self.step_next(library, &settings.translation, now);
        }
        x = nr.right() + if compact { 8.0 } else { 12.0 };

        let blank_lbl = match (self.blackout, compact) {
            (true, true) => "Unblank",
            (true, false) => "Unblank (B)",
            (false, true) => "Blank",
            (false, false) => "Blank (B)",
        };
        if x + 64.0 < right_limit {
            let (br, bresp) =
                Button::new(if self.blackout { Kind::Primary } else { Kind::Secondary }, blank_lbl)
                    .small()
                    .show_left(ui, p, x, cy, Id::unique("op-blank"));
            if bresp.clicked() {
                self.blackout = !self.blackout;
            }
            x = br.right() + 6.0;
        }

        let listen_label = match (&stt.status, compact) {
            (SttStatus::LoadingModel(_), _) => "Loading…",
            (SttStatus::Listening { .. }, true) => "• Live (L)",
            (SttStatus::Listening { .. }, false) => "• Listening (L)",
            (_, true) => "Listen",
            (_, false) => "Listen (L)",
        };
        if x + 64.0 < right_limit {
            let (lr, lresp) =
                Button::new(if stt.is_active() { Kind::Primary } else { Kind::Secondary }, listen_label)
                    .small()
                    .show_left(ui, p, x, cy, Id::unique("op-listen"));
            if lresp.clicked() {
                self.toggle_listening(&ctx, library, settings, stt);
            }
            x = lr.right() + 6.0;
        }

        // Compact audio source mode selector (Mic / System Audio / Call Mix).
        if x + 68.0 < right_limit {
            let recording = stt.is_recording();
            let (src_r, src_resp) =
                Button::new(Kind::Secondary, &format!("{} ›", settings.stt_source_mode.short_label()))
                    .small()
                    .enabled(!recording)
                    .show_left(ui, p, x, cy, Id::unique("op-audio-src"));
            if recording {
                src_resp.on_hover_text("Stop recording to change audio input");
            } else {
                crate::menu::popup(&src_resp, p).show(|ui| {
                    ui.set_min_width(270.0);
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
            x = src_r.right() + 6.0;
        }

        // Crash-safe 6h+ Sermon Recorder button (distinct red pill while recording).
        if x + 70.0 < right_limit {
            let rec_resp = if stt.is_recording() {
                let rec_label = format!("• REC {}", sermon::format_hms(stt.recording_elapsed_secs()));
                show_recording_pill_left(ui, x, cy, &rec_label, Id::unique("op-sermon-rec")).1
            } else {
                Button::new(Kind::Secondary, if compact { "• Rec" } else { "• Record" })
                    .small()
                    .show_left(ui, p, x, cy, Id::unique("op-sermon-rec"))
                    .1
            };
            if rec_resp.clicked() {
                self.toggle_recording(&ctx, library, settings, stt);
            }
        }

        // Main body split: Left = Live Stage Monitor + Quick Jump + STT; Right = 3-tab Operator Desk.
        let body = Rect::from_min_max(pos2(full.left(), top_rect.bottom()), full.max);
        let right_w = (body.width() * 0.38).clamp(310.0, 470.0);
        let left_area = Rect::from_min_max(body.min, pos2(body.right() - right_w, body.bottom()));
        let right_area = Rect::from_min_max(pos2(body.right() - right_w, body.top()), body.max);

        // Separator between monitor and cue list.
        ui.painter().vline(right_area.left(), body.y_range(), Stroke::new(1.0, p.separator));

        // Left: 16:9 Stage Preview Monitor + Quick Reference Jump + Live Speech & Tracking Card.
        let pad = 20.0;
        let status_h = 128.0;
        let jump_h = 40.0;
        let avail_w = (left_area.width() - pad * 2.0).max(200.0);
        let avail_h = (left_area.height() - pad * 3.0 - jump_h - status_h - 24.0).max(160.0);
        let aspect = 16.0 / 9.0;
        let (mon_w, mon_h) = if avail_w / avail_h > aspect {
            (avail_h * aspect, avail_h)
        } else {
            (avail_w, avail_w / aspect)
        };
        let mon_rect = Rect::from_min_size(
            pos2(left_area.center().x - mon_w / 2.0, left_area.top() + pad + 20.0),
            vec2(mon_w, mon_h),
        );
        ui.painter().text(
            pos2(mon_rect.left(), mon_rect.top() - 10.0),
            Align2::LEFT_BOTTOM,
            "LIVE PROJECTOR OUTPUT (drag the chromeless Projector window to a 2nd display or press F for fullscreen)",
            theme::ui_medium(11.0),
            p.ink_3,
        );
        // Clip stage preview cleanly inside rounded monitor frame.
        let mut mon_ui = ui.new_child(egui::UiBuilder::new().max_rect(mon_rect));
        mon_ui.set_clip_rect(mon_rect);
        paint_stage(
            &mut mon_ui,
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
        if mon_resp.clicked()
            && let Some(pt) = mon_resp.interact_pointer_pos()
        {
            if pt.y < mon_rect.top() + mon_rect.height() * 0.30 {
                self.step_prev(library, &settings.translation, now);
            } else {
                self.step_next(library, &settings.translation, now);
            }
        }
        if mon_resp.hovered() {
            let scroll_y = ui.input(|i| i.smooth_scroll_delta.y);
            if self.handle_scroll(scroll_y, library, &settings.translation, now) {
                ctx.request_repaint();
            }
        }
        ui.painter().rect_stroke(mon_rect, 8.0, Stroke::new(1.5, p.border), egui::StrokeKind::Outside);

        // Quick Jump bar below stage monitor.
        let jump_rect = Rect::from_min_size(
            pos2(mon_rect.left(), mon_rect.bottom() + 16.0),
            vec2(mon_rect.width(), 34.0),
        );
        let resp = widgets::text_field(
            ui,
            p,
            jump_rect,
            &mut self.jump_input,
            "Jump to reference or search words (/ · e.g. John 3:16, shepherd)…",
            Some(icons::search),
            false,
            false,
            Id::unique("op-jump-field"),
        );
        if self.focus_jump_requested {
            resp.request_focus();
            self.focus_jump_requested = false;
        }
        if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
            self.submit_jump_input(now);
        }

        // Live Speech-to-Text & Auto-Advance Console Card.
        let stt_rect = Rect::from_min_size(
            pos2(mon_rect.left(), jump_rect.bottom() + 12.0),
            vec2(mon_rect.width(), (left_area.bottom() - (jump_rect.bottom() + 12.0) - 12.0).max(108.0)),
        );
        self.show_stt_console_card(ui, p, stt_rect, library, settings, stt, now, actions);

        // Right: 3-Tab Operator Desk (Chapter + Book/Ch Picker | Search & Suggestions | Service & History).
        let mut desk_ui = ui.new_child(
            egui::UiBuilder::new().max_rect(right_area).layout(egui::Layout::top_down(Align::Min)),
        );
        desk_ui.set_clip_rect(right_area);
        self.show_operator_desk(&mut desk_ui, library, settings, stt, now, actions);
    }

    fn show_operator_desk(
        &mut self,
        ui: &mut Ui,
        library: &Library,
        settings: &Settings,
        stt: &mut SttController,
        now: f64,
        actions: &mut Vec<Action>,
    ) {
        let p = settings.theme.palette();
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0.0, p.paper);

        // Top 3-tab strip: Chapter | Search | Service
        let tabs_rect = Rect::from_min_size(rect.min, vec2(rect.width(), 40.0));
        ui.painter().hline(tabs_rect.x_range(), tabs_rect.bottom() - 0.5, Stroke::new(1.0, p.separator));
        let tab_specs = [
            (OperatorTab::Chapter, "Chapter".to_string()),
            (
                OperatorTab::Search,
                if self.voice_suggestions.is_empty() {
                    "Search".to_string()
                } else {
                    format!("Search ({})", self.voice_suggestions.len())
                },
            ),
            (
                OperatorTab::Service,
                if self.service_queue.is_empty() {
                    "Service".to_string()
                } else {
                    format!("Service ({})", self.service_queue.len())
                },
            ),
        ];
        let tab_w = (tabs_rect.width() - 16.0) / 3.0;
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

        // Persistent quick-return strip visible across all 3 desk tabs whenever a Back/Swap
        // target or pinned Main Sermon Text is available.
        let back_target = self.back_target();
        let has_quick_nav = back_target.is_some() || self.main_text.is_some();
        let nav_bottom = if has_quick_nav {
            let nav_rect =
                Rect::from_min_size(pos2(rect.left(), tabs_rect.bottom()), vec2(rect.width(), 34.0));
            ui.painter().rect_filled(nav_rect, 0.0, p.sidebar);
            ui.painter().hline(nav_rect.x_range(), nav_rect.bottom() - 0.5, Stroke::new(1.0, p.separator));
            let mut nx = nav_rect.left() + 10.0;
            if let Some(bt) = back_target {
                let lbl = format!("← Back: {} (Z)", format_vref(bt));
                let (br, bresp) = Button::new(Kind::Secondary, &lbl).small().show_left(
                    ui,
                    p,
                    nx,
                    nav_rect.center().y,
                    Id::unique("op-desk-quick-back"),
                );
                if bresp.clicked() {
                    self.go_back_history(now);
                }
                nx = br.right() + 6.0;
            }
            if let Some(mt) = self.main_text {
                let lbl = format!("Main: {} (M)", format_vref(mt));
                let kind = if mt == self.verse { Kind::Ghost } else { Kind::Secondary };
                let (_, mresp) = Button::new(kind, &lbl).small().show_left(
                    ui,
                    p,
                    nx,
                    nav_rect.center().y,
                    Id::unique("op-desk-quick-main"),
                );
                if mresp.clicked() {
                    self.return_to_main_text(now);
                }
            }
            nav_rect.bottom()
        } else {
            tabs_rect.bottom()
        };

        let body_rect = Rect::from_min_max(pos2(rect.left(), nav_bottom), rect.max);
        let mut body_ui = ui
            .new_child(egui::UiBuilder::new().max_rect(body_rect).layout(egui::Layout::top_down(Align::Min)));
        body_ui.set_clip_rect(body_rect);

        match self.operator_tab {
            OperatorTab::Chapter => self.show_chapter_tab(&mut body_ui, library, settings, now),
            OperatorTab::Search => self.show_search_tab(&mut body_ui, library, settings, stt, now),
            OperatorTab::Service => self.show_service_tab(&mut body_ui, library, settings, stt, now, actions),
        }
    }

    fn show_chapter_tab(&mut self, ui: &mut Ui, library: &Library, settings: &Settings, now: f64) {
        let p = settings.theme.palette();
        let rect = ui.max_rect();
        let live_ch = self.verse.chapter_idx();
        let cur_ch = self.browse_chapter.unwrap_or(live_ch);
        let is_browsing = cur_ch != live_ch;

        let header = Rect::from_min_size(rect.min, vec2(rect.width(), 44.0));
        ui.painter().hline(header.x_range(), header.bottom() - 0.5, Stroke::new(1.0, p.separator));

        // Clickable Book & Chapter selector button ("John 3 ›")
        let title = format!(
            "{} {} {}",
            cur_ch.book().ref_name(),
            cur_ch.chapter(),
            if self.picker_open { "×" } else { "›" }
        );
        let (pick_r, pick_resp) =
            Button::new(if self.picker_open { Kind::Primary } else { Kind::Secondary }, &title)
                .small()
                .show_left(
                    ui,
                    p,
                    header.left() + 12.0,
                    header.center().y,
                    Id::unique("op-book-picker-toggle"),
                );
        if pick_resp.clicked() {
            self.picker_open = !self.picker_open;
            self.picker_book = None;
            self.picker_filter.clear();
        }

        // Pin Main Text button right next to book picker
        let is_pinned = self.main_text == Some(self.verse);
        let (_, pin_resp) = Button::new(
            if is_pinned { Kind::Primary } else { Kind::Ghost },
            if is_pinned { "Pinned" } else { "Pin" },
        )
        .small()
        .show_left(ui, p, pick_r.right() + 6.0, header.center().y, Id::unique("op-pin-main"));
        if pin_resp.clicked() {
            if is_pinned {
                self.main_text = None;
            } else {
                self.pin_main_text();
            }
        }

        // Prev / Next chapter quick steppers on the right.
        let nav = [
            CapsuleButton {
                tooltip: "Previous chapter",
                enabled: cur_ch.prev().is_some(),
                on: false,
                icon: icons::chevron_left,
            },
            CapsuleButton {
                tooltip: "Next chapter",
                enabled: cur_ch.next().is_some(),
                on: false,
                icon: icons::chevron_right,
            },
        ];
        let (_, nresp) = widgets::button_capsule(
            ui,
            p,
            header.right() - 12.0 - 68.0,
            header.center().y,
            34.0,
            false,
            &nav,
        );
        if nresp[0].clicked()
            && let Some(prev_ch) = cur_ch.prev()
        {
            // Browse adjacent chapter without prematurely flashing verse 1 live!
            self.browse_chapter = if prev_ch == live_ch { None } else { Some(prev_ch) };
            self.picker_open = false;
        }
        if nresp[1].clicked()
            && let Some(next_ch) = cur_ch.next()
        {
            self.browse_chapter = if next_ch == live_ch { None } else { Some(next_ch) };
            self.picker_open = false;
        }

        let list_top = if is_browsing && !self.picker_open {
            let banner = Rect::from_min_size(pos2(rect.left(), header.bottom()), vec2(rect.width(), 34.0));
            ui.painter().rect_filled(banner, 0.0, p.accent_soft);
            ui.painter().hline(banner.x_range(), banner.bottom() - 0.5, Stroke::new(1.0, p.accent));
            let (ret_r, ret_resp) = Button::new(Kind::Ghost, "Back to Live").small().show_right(
                ui,
                p,
                banner.right() - 8.0,
                banner.center().y,
                Id::unique("op-browse-return-live"),
            );
            let txt = crate::pages::elide(
                ui.painter(),
                &format!(
                    "Previewing {} {} · Live: {}",
                    cur_ch.book().ref_name(),
                    cur_ch.chapter(),
                    format_vref(self.verse)
                ),
                &theme::ui_semibold(11.5),
                (ret_r.left() - banner.left() - 18.0).max(40.0),
            );
            ui.painter().text(
                pos2(banner.left() + 12.0, banner.center().y),
                Align2::LEFT_CENTER,
                txt,
                theme::ui_semibold(11.5),
                p.accent,
            );
            if ret_resp.clicked() {
                self.browse_chapter = None;
            }
            banner.bottom()
        } else {
            header.bottom()
        };

        let list_rect = Rect::from_min_max(pos2(rect.left(), list_top), rect.max);
        let mut child = ui
            .new_child(egui::UiBuilder::new().max_rect(list_rect).layout(egui::Layout::top_down(Align::Min)));
        child.set_clip_rect(list_rect);

        if self.picker_open {
            self.show_inline_book_chapter_picker(&mut child, p);
            return;
        }

        match library.chapter(&settings.translation, cur_ch) {
            Chapter::Ready(t) => {
                let row_w = (child.available_width() - 16.0).max(160.0);
                self.chapter_cache.ensure_measured(&t, cur_ch, &settings.translation, row_w, child.painter());

                let next_num =
                    self.chapter_cache.verses.iter().find(|(n, _)| *n > self.verse.verse).map(|(n, _)| *n);
                let active_idx = if !is_browsing {
                    self.chapter_cache.verses.iter().position(|(n, _)| *n == self.verse.verse)
                } else {
                    None
                };

                let mut clicked_verse: Option<u8> = None;
                let need_scroll = active_idx.is_some() && self.last_scrolled_verse != Some(self.verse);

                ScrollArea::vertical()
                    .id_salt("presenter-cue-list")
                    .auto_shrink([false, false])
                    .show_viewport(&mut child, |ui, viewport| {
                        let avail_w = ui.available_width();
                        let total_h = self.chapter_cache.total_height;
                        let (content_rect, _) =
                            ui.allocate_exact_size(vec2(avail_w, total_h), Sense::hover());

                        // Auto-scroll to newly active verse even if currently outside the visible viewport.
                        if need_scroll && let Some(idx) = active_idx {
                            let y = self.chapter_cache.prefix_y[idx];
                            let h = self.chapter_cache.row_heights[idx];
                            let target_rect = Rect::from_min_size(
                                pos2(content_rect.left(), content_rect.top() + y),
                                vec2(avail_w, h),
                            );
                            ui.scroll_to_rect(target_rect, Some(Align::Center));
                            self.last_scrolled_verse = Some(self.verse);
                        }

                        // Binary search visible row range inside `viewport` (with 1-row overscan).
                        let count = self.chapter_cache.verses.len();
                        if count == 0 {
                            return;
                        }
                        let start_idx = self
                            .chapter_cache
                            .prefix_y
                            .partition_point(|&y| y < viewport.min.y)
                            .saturating_sub(1)
                            .min(count.saturating_sub(1));
                        let wrap_w = (avail_w - 76.0).max(120.0);

                        for idx in start_idx..count {
                            let y = self.chapter_cache.prefix_y[idx];
                            if y > viewport.max.y + 80.0 {
                                break;
                            }
                            let row_h = self.chapter_cache.row_heights[idx];
                            let (num, ref snippet) = self.chapter_cache.verses[idx];
                            let is_active = !is_browsing && num == self.verse.verse;
                            let is_next = !is_browsing && next_num == Some(num);

                            let outer = Rect::from_min_size(
                                pos2(content_rect.left(), content_rect.top() + y),
                                vec2(avail_w, row_h),
                            );
                            let resp = ui.interact(
                                outer,
                                Id::unique(("op-cue-row", cur_ch.book().0, cur_ch.chapter(), num)),
                                Sense::click(),
                            );
                            let card = outer.shrink2(vec2(8.0, 2.0));

                            if is_active {
                                ui.painter().rect_filled(card, 8.0, p.accent_soft);
                                ui.painter().rect_stroke(
                                    card,
                                    8.0,
                                    Stroke::new(1.0, p.accent),
                                    egui::StrokeKind::Inside,
                                );
                            } else if resp.hovered() {
                                ui.painter().rect_filled(card, 8.0, p.fill);
                            }

                            ui.painter().text(
                                pos2(card.left() + 12.0, card.top() + 12.0),
                                Align2::LEFT_TOP,
                                num.to_string(),
                                theme::ui_bold(12.0),
                                if is_active { p.accent } else { p.ink_3 },
                            );
                            if is_next {
                                ui.painter().text(
                                    pos2(card.left() + 12.0, card.top() + 28.0),
                                    Align2::LEFT_TOP,
                                    "NEXT",
                                    theme::ui_bold(8.5),
                                    p.ink_3,
                                );
                            }

                            let mut job = LayoutJob::default();
                            job.wrap.max_width = wrap_w;
                            job.append(
                                snippet,
                                0.0,
                                TextFormat {
                                    font_id: FontId::new(13.0, theme::family(SERIF)),
                                    color: if is_active { p.ink } else { p.ink_2 },
                                    ..Default::default()
                                },
                            );
                            let galley = ui.painter().layout_job(job);
                            ui.painter().galley(pos2(card.left() + 44.0, card.top() + 8.0), galley, p.ink);

                            if resp.clicked() {
                                clicked_verse = Some(num);
                            }
                        }
                    });

                if let Some(num) = clicked_verse {
                    let target = VerseRef::new(cur_ch.book(), cur_ch.chapter(), num);
                    let dir = if num >= self.verse.verse { 1.0 } else { -1.0 };
                    self.set_verse_dir(target, dir, now);
                    self.browse_chapter = None;
                }
            }
            Chapter::Pending => {
                child.centered_and_justified(|ui| {
                    ui.label("Loading chapter…");
                });
            }
            Chapter::NoKey => {
                child.centered_and_justified(|ui| {
                    ui.label("API key required in Settings › Translations.");
                });
            }
            Chapter::Missing | Chapter::Failed(_) => {
                child.centered_and_justified(|ui| {
                    ui.label("Chapter unavailable in this translation.");
                });
            }
        }
    }

    fn show_inline_book_chapter_picker(&mut self, ui: &mut Ui, p: &Palette) {
        if let Some(book_id) = self.picker_book {
            let info = book_id.info();
            let (top_r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
            let (br, back_resp) = Button::new(Kind::Ghost, "← Books").small().show_left(
                ui,
                p,
                top_r.left() + 10.0,
                top_r.center().y,
                Id::unique("op-pick-back"),
            );
            if back_resp.clicked() {
                self.picker_book = None;
            }
            ui.painter().text(
                pos2(br.right() + 10.0, top_r.center().y),
                Align2::LEFT_CENTER,
                format!("{} — choose chapter", info.name),
                theme::ui_semibold(13.0),
                p.ink,
            );

            ScrollArea::vertical().id_salt("op-chapter-grid").auto_shrink([false, false]).show(ui, |ui| {
                let cols = 6usize;
                let avail_w = (ui.available_width() - 20.0).max(160.0);
                let cell_w = ((avail_w - (cols as f32 - 1.0) * 6.0) / cols as f32).max(34.0);
                let cell_h = 34.0;
                let total = info.chapters as usize;
                let rows = total.div_ceil(cols);
                for row in 0..rows {
                    let (row_r, _) =
                        ui.allocate_exact_size(vec2(ui.available_width(), cell_h + 6.0), Sense::hover());
                    for col in 0..cols {
                        let ch_num = row * cols + col + 1;
                        if ch_num > total {
                            break;
                        }
                        let r = Rect::from_min_size(
                            pos2(row_r.left() + 10.0 + col as f32 * (cell_w + 6.0), row_r.top() + 3.0),
                            vec2(cell_w, cell_h),
                        );
                        let is_cur = self.verse.book == book_id && self.verse.chapter as usize == ch_num;
                        let resp =
                            ui.interact(r, Id::unique(("op-ch-cell", book_id.0, ch_num)), Sense::click());
                        ui.painter().rect_filled(
                            r,
                            7.0,
                            if is_cur {
                                p.accent_soft
                            } else if resp.hovered() {
                                p.fill
                            } else {
                                p.sidebar
                            },
                        );
                        if is_cur {
                            ui.painter().rect_stroke(
                                r,
                                7.0,
                                Stroke::new(1.0, p.accent),
                                egui::StrokeKind::Inside,
                            );
                        }
                        ui.painter().text(
                            r.center(),
                            Align2::CENTER_CENTER,
                            ch_num.to_string(),
                            if is_cur { theme::ui_bold(13.0) } else { theme::ui_medium(13.0) },
                            if is_cur { p.accent } else { p.ink },
                        );
                        if resp.clicked() {
                            if let Some(chosen_ch) = ChapterIdx::new(book_id, ch_num as u8) {
                                self.browse_chapter = if chosen_ch == self.verse.chapter_idx() {
                                    None
                                } else {
                                    Some(chosen_ch)
                                };
                            }
                            self.picker_open = false;
                            self.picker_book = None;
                        }
                    }
                }
                ui.add_space(12.0);
            });
            return;
        }

        // Book filter input + 2-column OT/NT quick selector.
        let (f_row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover());
        let f_rect = f_row.shrink2(vec2(10.0, 5.0));
        widgets::text_field(
            ui,
            p,
            f_rect,
            &mut self.picker_filter,
            "Filter book (e.g. John, Ps, 1 Cor, Rev)…",
            Some(icons::search),
            false,
            false,
            Id::unique("op-book-filter"),
        );

        let needle = self.picker_filter.trim().to_lowercase();
        let matches_book = |info: &bible_core::books::BookInfo| -> bool {
            if needle.is_empty() {
                return true;
            }
            info.name.to_lowercase().contains(&needle)
                || info.abbrev.to_lowercase().contains(&needle)
                || info.aliases.iter().any(|a| a.contains(&needle))
        };

        ScrollArea::vertical().id_salt("op-book-grid").auto_shrink([false, false]).show(ui, |ui| {
            let sections: [(&str, std::ops::Range<usize>); 2] = [
                ("OLD TESTAMENT", 0..FIRST_NT_BOOK.0 as usize),
                ("NEW TESTAMENT", FIRST_NT_BOOK.0 as usize..BOOKS.len()),
            ];
            for (heading, range) in sections {
                let items: Vec<usize> = range.filter(|&i| matches_book(&BOOKS[i])).collect();
                if items.is_empty() {
                    continue;
                }
                let (hr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
                ui.painter().text(
                    pos2(hr.left() + 12.0, hr.center().y),
                    Align2::LEFT_CENTER,
                    heading,
                    theme::ui_bold(10.5),
                    p.ink_3,
                );
                let cols = 2usize;
                let avail_w = (ui.available_width() - 20.0).max(160.0);
                let cell_w = ((avail_w - 6.0) / 2.0).max(80.0);
                for pair in items.chunks(cols) {
                    let (row_r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
                    for (col, &idx) in pair.iter().enumerate() {
                        let bid = BookId(idx as u8);
                        let info = &BOOKS[idx];
                        let r = Rect::from_min_size(
                            pos2(row_r.left() + 10.0 + col as f32 * (cell_w + 6.0), row_r.top() + 2.0),
                            vec2(cell_w, 30.0),
                        );
                        let is_cur = self.verse.book == bid;
                        let resp = ui.interact(r, Id::unique(("op-book-cell", idx)), Sense::click());
                        ui.painter().rect_filled(
                            r,
                            6.0,
                            if is_cur {
                                p.accent_soft
                            } else if resp.hovered() {
                                p.fill
                            } else {
                                p.sidebar
                            },
                        );
                        let label = crate::pages::elide(
                            ui.painter(),
                            info.name,
                            &theme::ui_medium(12.5),
                            (cell_w - 16.0).max(40.0),
                        );
                        ui.painter().text(
                            pos2(r.left() + 8.0, r.center().y),
                            Align2::LEFT_CENTER,
                            label,
                            if is_cur { theme::ui_semibold(12.5) } else { theme::ui_medium(12.5) },
                            if is_cur { p.accent } else { p.ink },
                        );
                        if resp.clicked() {
                            if info.chapters == 1 {
                                if let Some(chosen_ch) = ChapterIdx::new(bid, 1) {
                                    self.browse_chapter = if chosen_ch == self.verse.chapter_idx() {
                                        None
                                    } else {
                                        Some(chosen_ch)
                                    };
                                }
                                self.picker_open = false;
                            } else {
                                self.picker_book = Some(bid);
                            }
                        }
                    }
                }
            }
            ui.add_space(12.0);
        });
    }

    fn show_search_tab(
        &mut self,
        ui: &mut Ui,
        library: &Library,
        settings: &Settings,
        stt: &mut SttController,
        now: f64,
    ) {
        let ctx = ui.ctx().clone();
        let p = settings.theme.palette();

        // Live search input (works for both references & words/phrases)
        let (s_row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::hover());
        let s_rect = s_row.shrink2(vec2(10.0, 7.0));
        let s_resp = widgets::text_field(
            ui,
            p,
            s_rect,
            &mut self.search_input,
            "Search words or ref (e.g. shepherd, peace, Rom 8:28)…",
            Some(icons::search),
            false,
            false,
            Id::unique("op-desk-search"),
        );

        let query_str = self.search_input.trim().to_string();
        if self.search_cache.last_typed_query != query_str {
            self.search_cache.last_typed_query = query_str.clone();
            self.search_cache.last_typed_at = now;
        }
        let parsed_ref = (!query_str.is_empty()).then(|| bible_core::reference::parse(&query_str)).flatten();
        if s_resp.lost_focus()
            && ui.input(|i| i.key_pressed(Key::Enter))
            && let Some(r) = parsed_ref
        {
            self.set_verse(VerseRef::new(r.book, r.chapter, r.verse.unwrap_or(1)), now);
        }

        // Refresh cached lexical search results ONLY when `(query, translation)` changes.
        if query_str.len() >= 2
            && (self.search_cache.query != query_str
                || self.search_cache.translation_id != settings.translation)
        {
            self.search_cache.query = query_str.clone();
            self.search_cache.translation_id = settings.translation.clone();
            self.search_cache.hits.clear();
            self.search_cache.total_hits = 0;
            self.search_cache.abbrev.clear();

            if let Some(t) = local_index_translation(library, &settings.translation) {
                let q = Query::parse(&query_str, false);
                let hits = t.search_index().search(&t, &q, Scope::All);
                self.search_cache.abbrev = t.meta.abbrev.clone();
                self.search_cache.total_hits = hits.len();
                for &idx in hits.iter().take(40) {
                    if let Some(v) = t.verse_view(idx) {
                        let vref = VerseRef::new(v.chapter.book(), v.chapter.chapter(), v.number);
                        self.search_cache.hits.push((
                            vref,
                            format_vref(vref),
                            truncate_utf8(&v.plain_text(), 115),
                        ));
                    }
                }
            }
        }

        // Refresh cached paraphrase / semantic fallback ONLY when lexical hits are empty and no direct ref.
        let mut sem_pending = false;
        if query_str.len() >= 2 && self.search_cache.total_hits == 0 && parsed_ref.is_none() {
            const DEBOUNCE_S: f64 = 0.15;
            let debounced = (now - self.search_cache.last_typed_at) >= DEBOUNCE_S;
            let sem_ready = stt.semantic.is_ready();

            let sem_hits_opt = if sem_ready && debounced {
                let wake_ctx = ctx.clone();
                stt.semantic.search_async(&query_str, 8, move || wake_ctx.request_repaint())
            } else if sem_ready {
                // Schedule a single repaint when the 150ms debounce window completes.
                let remaining = (DEBOUNCE_S - (now - self.search_cache.last_typed_at)).max(0.02);
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(remaining));
                None
            } else {
                Some(Vec::new())
            };

            let sem_included = sem_ready && sem_hits_opt.is_some();
            if sem_ready && sem_hits_opt.is_none() {
                sem_pending = true;
            }

            let cur_ch = self.verse.chapter_idx();
            let cache_stale = self.search_cache.paraphrase_query != query_str
                || self.search_cache.paraphrase_translation_id != settings.translation
                || self.search_cache.paraphrase_chapter != Some(cur_ch)
                || (sem_included && !self.search_cache.paraphrase_sem_included);

            if cache_stale {
                let locals = local_paraphrase_translations(library, &settings.translation);
                let refs: Vec<&Translation> = locals.iter().map(|tr| tr.as_ref()).collect();
                let lex_sugs = speech_match::suggest_verses(&refs, &query_str, Some(self.verse), 6);
                let sem_hits = sem_hits_opt.unwrap_or_default();
                self.search_cache.paraphrase_hits =
                    build_hybrid_suggestions(&refs, &lex_sugs, &sem_hits, false, 5);
                self.search_cache.paraphrase_query = query_str.clone();
                self.search_cache.paraphrase_translation_id = settings.translation.clone();
                self.search_cache.paraphrase_chapter = Some(cur_ch);
                self.search_cache.paraphrase_sem_included = sem_included;
            }
        }

        ScrollArea::vertical().id_salt("op-search-scroll").auto_shrink([false, false]).show(ui, |ui| {
            // 1. Live Voice Suggestions section (when voice/paraphrase detection found candidates).
            if !self.voice_suggestions.is_empty() {
                let (hr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
                ui.painter().text(
                    pos2(hr.left() + 12.0, hr.center().y),
                    Align2::LEFT_CENTER,
                    "LIVE VOICE SUGGESTIONS",
                    theme::ui_bold(10.5),
                    p.accent,
                );
                let suggestions = self.voice_suggestions.clone();
                for (i, sug) in suggestions.iter().enumerate() {
                    if let Some(action) = paint_verse_action_card(
                        ui,
                        p,
                        &sug.label,
                        &format!("{} · {:.0}%", sug.source, (sug.score * 100.0).clamp(0.0, 100.0)),
                        &sug.snippet,
                        self.verse == sug.vref,
                        Id::unique(("op-vsug", i)),
                    ) {
                        match action {
                            CardAction::GoLive => self.set_verse(sug.vref, now),
                            CardAction::Queue => {
                                if !self.service_queue.contains(&sug.vref) {
                                    self.service_queue.push(sug.vref);
                                }
                            }
                        }
                    }
                }
                ui.add_space(6.0);
            }

            // 2. Instant direct reference match card if query parses as a reference.
            if let Some(r) = parsed_ref {
                let target = VerseRef::new(r.book, r.chapter, r.verse.unwrap_or(1));
                let label = format_vref(target);
                let snippet = local_index_translation(library, &settings.translation)
                    .and_then(|t| t.find(target).map(|v| truncate_utf8(&v.plain_text(), 110)))
                    .unwrap_or_else(|| "Click Go Live to project this passage.".into());
                if let Some(action) = paint_verse_action_card(
                    ui,
                    p,
                    &label,
                    "Direct Reference",
                    &snippet,
                    self.verse == target,
                    Id::unique("op-search-direct-ref"),
                ) {
                    match action {
                        CardAction::GoLive => self.set_verse(target, now),
                        CardAction::Queue => {
                            if !self.service_queue.contains(&target) {
                                self.service_queue.push(target);
                            }
                        }
                    }
                }
            }

            // 3. Cached full-text keyword search & async semantic/paraphrase fallback.
            if query_str.len() >= 2 && !self.search_cache.abbrev.is_empty() {
                let (hr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
                ui.painter().text(
                    pos2(hr.left() + 12.0, hr.center().y),
                    Align2::LEFT_CENTER,
                    format!("MATCHES IN {} ({})", self.search_cache.abbrev, self.search_cache.total_hits),
                    theme::ui_bold(10.5),
                    p.ink_3,
                );
                if self.search_cache.total_hits == 0 && parsed_ref.is_none() {
                    let para = self.search_cache.paraphrase_hits.clone();
                    if para.is_empty() {
                        let (er, _) =
                            ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover());
                        ui.painter().text(
                            er.center(),
                            Align2::CENTER_CENTER,
                            if sem_pending {
                                "Searching semantic index…"
                            } else {
                                "No matches — try different keywords or a paraphrase."
                            },
                            text::SMALL.font(),
                            p.ink_3,
                        );
                    } else {
                        let (ph, _) =
                            ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
                        ui.painter().text(
                            pos2(ph.left() + 12.0, ph.center().y),
                            Align2::LEFT_CENTER,
                            if sem_pending {
                                "PARAPHRASE MATCHES (REFINING WITH SEMANTIC AI…)"
                            } else if stt.semantic.is_ready() {
                                "SEMANTIC & PARAPHRASE MATCHES"
                            } else {
                                "PARAPHRASE / CONCEPT MATCHES"
                            },
                            theme::ui_bold(10.5),
                            p.accent,
                        );
                        for (i, sug) in para.iter().enumerate() {
                            if let Some(action) = paint_verse_action_card(
                                ui,
                                p,
                                &sug.label,
                                &format!("{} · {:.0}%", sug.source, sug.score * 100.0),
                                &sug.snippet,
                                self.verse == sug.vref,
                                Id::unique(("op-para-hit", i)),
                            ) {
                                match action {
                                    CardAction::GoLive => self.set_verse(sug.vref, now),
                                    CardAction::Queue => {
                                        if !self.service_queue.contains(&sug.vref) {
                                            self.service_queue.push(sug.vref);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                let cached_abbrev = self.search_cache.abbrev.clone();
                let cached_hits = self.search_cache.hits.clone();
                for (i, (vref, label, snippet)) in cached_hits.iter().enumerate() {
                    if let Some(action) = paint_verse_action_card(
                        ui,
                        p,
                        label,
                        &cached_abbrev,
                        snippet,
                        self.verse == *vref,
                        Id::unique(("op-search-hit", i, vref.book.0, vref.chapter, vref.verse)),
                    ) {
                        match action {
                            CardAction::GoLive => self.set_verse(*vref, now),
                            CardAction::Queue => {
                                if !self.service_queue.contains(vref) {
                                    self.service_queue.push(*vref);
                                }
                            }
                        }
                    }
                }
            } else if self.voice_suggestions.is_empty() {
                let (er, _) = ui.allocate_exact_size(vec2(ui.available_width(), 80.0), Sense::hover());
                ui.painter().text(
                    pos2(er.center().x, er.center().y - 10.0),
                    Align2::CENTER_CENTER,
                    "Type any word, phrase, or Bible reference",
                    theme::ui_medium(12.5),
                    p.ink_2,
                );
                ui.painter().text(
                    pos2(er.center().x, er.center().y + 12.0),
                    Align2::CENTER_CENTER,
                    "Live spoken suggestions also appear here automatically.",
                    text::SMALL.font(),
                    p.ink_3,
                );
            }
            ui.add_space(12.0);
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn show_service_tab(
        &mut self,
        ui: &mut Ui,
        library: &Library,
        settings: &Settings,
        stt: &mut SttController,
        now: f64,
        actions: &mut Vec<Action>,
    ) {
        let p = settings.theme.palette();

        ScrollArea::vertical().id_salt("op-service-scroll").auto_shrink([false, false]).show(ui, |ui| {
            // 1. Pinned Main Sermon Text
            let (hr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
            ui.painter().text(
                pos2(hr.left() + 12.0, hr.center().y),
                Align2::LEFT_CENTER,
                "MAIN SERMON TEXT",
                theme::ui_bold(10.5),
                p.ink_3,
            );
            let (mr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover());
            let card = mr.shrink2(vec2(10.0, 2.0));
            ui.painter().rect_filled(card, 8.0, p.sidebar);
            ui.painter().rect_stroke(card, 8.0, Stroke::new(1.0, p.border), egui::StrokeKind::Inside);
            if let Some(main_v) = self.main_text {
                ui.painter().text(
                    pos2(card.left() + 12.0, card.center().y),
                    Align2::LEFT_CENTER,
                    format_vref(main_v),
                    theme::ui_semibold(13.0),
                    p.ink,
                );
                let (cr, cresp) = Button::new(Kind::Ghost, "Clear").small().show_right(
                    ui,
                    p,
                    card.right() - 8.0,
                    card.center().y,
                    Id::unique("op-main-clear"),
                );
                let (_, rresp) = Button::new(Kind::Primary, "Return").small().show_right(
                    ui,
                    p,
                    cr.left() - 6.0,
                    card.center().y,
                    Id::unique("op-main-return"),
                );
                if rresp.clicked() {
                    self.return_to_main_text(now);
                } else if cresp.clicked() {
                    self.main_text = None;
                }
            } else {
                ui.painter().text(
                    pos2(card.left() + 12.0, card.center().y),
                    Align2::LEFT_CENTER,
                    "No main text pinned yet",
                    text::SMALL.font(),
                    p.ink_3,
                );
                let (_, presp) = Button::new(Kind::Secondary, &format!("Pin {}", format_vref(self.verse)))
                    .small()
                    .show_right(ui, p, card.right() - 8.0, card.center().y, Id::unique("op-main-pin-now"));
                if presp.clicked() {
                    self.pin_main_text();
                }
            }

            // 2. Persisted Service Playlist (& contextual online cache preload)
            let is_online =
                library.get(&settings.translation).is_some_and(|e| matches!(e.kind, EntryKind::Online(_)));
            ui.add_space(6.0);
            let (qh, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
            ui.painter().text(
                pos2(qh.left() + 12.0, qh.center().y),
                Align2::LEFT_CENTER,
                if is_online { "SERVICE PLAYLIST (PRELOAD CACHE)" } else { "SERVICE PLAYLIST" },
                theme::ui_bold(10.5),
                p.ink_3,
            );
            let (add_row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
            let (add_btn_r, add_resp) = Button::new(Kind::Secondary, "Add").small().show_right(
                ui,
                p,
                add_row.right() - 10.0,
                add_row.center().y,
                Id::unique("op-svc-add"),
            );
            let input_rect = Rect::from_min_max(
                pos2(add_row.left() + 10.0, add_row.top() + 4.0),
                pos2(add_btn_r.left() - 6.0, add_row.bottom() - 4.0),
            );
            let inp_resp = widgets::text_field(
                ui,
                p,
                input_rect,
                &mut self.service_input,
                "John 3:16, Ps 23:1, Rom 8:28…",
                None,
                false,
                false,
                Id::unique("op-svc-input"),
            );
            if add_resp.clicked() || (inp_resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))) {
                let raw = std::mem::take(&mut self.service_input);
                self.add_service_passages(&raw);
            }

            let (act_row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
            let mut ax = act_row.left() + 10.0;
            if is_online {
                let (pr_r, pre_resp) = Button::new(Kind::Primary, "Preload Cache")
                    .small()
                    .enabled(!self.service_queue.is_empty() || self.main_text.is_some())
                    .show_left(ui, p, ax, act_row.center().y, Id::unique("op-svc-preload"));
                if pre_resp.clicked() {
                    self.preload_service_queue(library, &settings.translation);
                }
                ax = pr_r.right() + 6.0;
            }
            let (_, qcur_resp) = Button::new(Kind::Secondary, "+ Current Verse").small().show_left(
                ui,
                p,
                ax,
                act_row.center().y,
                Id::unique("op-svc-add-cur"),
            );
            if qcur_resp.clicked() && !self.service_queue.contains(&self.verse) {
                self.service_queue.push(self.verse);
            }
            if !self.service_queue.is_empty() {
                let (_, clr_resp) = Button::new(Kind::Ghost, "Clear").small().show_right(
                    ui,
                    p,
                    act_row.right() - 10.0,
                    act_row.center().y,
                    Id::unique("op-svc-clear"),
                );
                if clr_resp.clicked() {
                    self.service_queue.clear();
                    self.preload_notice = None;
                }
            }

            if let Some(notice) = &self.preload_notice {
                let (nr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
                ui.painter().text(
                    pos2(nr.left() + 12.0, nr.center().y),
                    Align2::LEFT_CENTER,
                    notice,
                    text::SMALL.font(),
                    p.ink_2,
                );
            }

            let preview_tr = local_index_translation(library, &settings.translation);
            let mut remove_idx = None;
            let mut move_up_idx = None;
            let mut move_down_idx = None;
            let queue_copy = self.service_queue.clone();
            let q_len = queue_copy.len();
            for (i, vref) in queue_copy.iter().enumerate() {
                let (row_r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 52.0), Sense::click());
                let card = row_r.shrink2(vec2(10.0, 2.0));
                let is_live = *vref == self.verse;
                ui.painter().rect_filled(
                    card,
                    7.0,
                    if is_live {
                        p.accent_soft
                    } else if resp.hovered() {
                        p.fill
                    } else {
                        p.sidebar
                    },
                );
                if is_live {
                    ui.painter().rect_stroke(card, 7.0, Stroke::new(1.0, p.accent), egui::StrokeKind::Inside);
                }
                let (del_r, del_resp) = Button::new(Kind::Ghost, "×").small().show_right(
                    ui,
                    p,
                    card.right() - 4.0,
                    card.center().y,
                    Id::unique(("op-svc-del", i)),
                );
                let dn_rect =
                    Rect::from_center_size(pos2(del_r.left() - 12.0, card.center().y), vec2(20.0, 22.0));
                let up_rect =
                    Rect::from_center_size(pos2(dn_rect.left() - 12.0, card.center().y), vec2(20.0, 22.0));
                let can_up = i > 0;
                let can_dn = i + 1 < q_len;
                let up_resp = ui.interact(up_rect, Id::unique(("op-svc-up", i)), Sense::click());
                if can_up && up_resp.hovered() {
                    ui.painter().rect_filled(up_rect, 5.0, p.fill);
                }
                icons::chevron_up(
                    ui.painter(),
                    Rect::from_center_size(up_rect.center(), vec2(12.0, 12.0)),
                    if can_up { p.ink_2 } else { p.ink_3.gamma_multiply(0.35) },
                );
                let dn_resp = ui.interact(dn_rect, Id::unique(("op-svc-dn", i)), Sense::click());
                if can_dn && dn_resp.hovered() {
                    ui.painter().rect_filled(dn_rect, 5.0, p.fill);
                }
                icons::chevron_down(
                    ui.painter(),
                    Rect::from_center_size(dn_rect.center(), vec2(12.0, 12.0)),
                    if can_dn { p.ink_2 } else { p.ink_3.gamma_multiply(0.35) },
                );

                let text_w = (up_rect.left() - card.left() - 18.0).max(60.0);
                let ref_lbl =
                    if is_live { format!("{} · LIVE", format_vref(*vref)) } else { format_vref(*vref) };
                ui.painter().text(
                    pos2(card.left() + 12.0, card.top() + 15.0),
                    Align2::LEFT_CENTER,
                    ref_lbl,
                    if is_live { theme::ui_semibold(12.5) } else { theme::ui_medium(12.5) },
                    if is_live { p.accent } else { p.ink },
                );
                let snippet = preview_tr
                    .as_ref()
                    .and_then(|t| t.find(*vref).map(|v| v.plain_text()))
                    .unwrap_or_else(|| "Click to project live".into());
                let snip_elided = crate::pages::elide(ui.painter(), &snippet, &text::SMALL.font(), text_w);
                ui.painter().text(
                    pos2(card.left() + 12.0, card.bottom() - 13.0),
                    Align2::LEFT_CENTER,
                    snip_elided,
                    text::SMALL.font(),
                    p.ink_3,
                );

                if del_resp.clicked() {
                    remove_idx = Some(i);
                } else if can_up && up_resp.clicked() {
                    move_up_idx = Some(i);
                } else if can_dn && dn_resp.clicked() {
                    move_down_idx = Some(i);
                } else if resp.clicked() {
                    self.set_verse(*vref, now);
                }
            }
            if let Some(idx) = remove_idx {
                self.service_queue.remove(idx);
            } else if let Some(idx) = move_up_idx {
                self.service_queue.swap(idx - 1, idx);
            } else if let Some(idx) = move_down_idx {
                self.service_queue.swap(idx, idx + 1);
            }

            // 3. Recent Passage History Stack
            ui.add_space(10.0);
            let (hh, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
            ui.painter().text(
                pos2(hh.left() + 12.0, hh.center().y),
                Align2::LEFT_CENTER,
                "RECENT PASSAGES (HISTORY)",
                theme::ui_bold(10.5),
                p.ink_3,
            );
            let mut hist: Vec<VerseRef> = self.verse_history.iter().rev().copied().collect();
            if let Some(swap) = self.correlation_swap
                && swap != self.verse
                && !hist.contains(&swap)
            {
                hist.insert(0, swap);
            }
            if !hist.is_empty() {
                let (_, b_resp) = Button::new(Kind::Secondary, "← Back").small().show_right(
                    ui,
                    p,
                    hh.right() - 10.0,
                    hh.center().y,
                    Id::unique("op-hist-back"),
                );
                if b_resp.clicked() {
                    self.go_back_history(now);
                }
            }

            if hist.is_empty() {
                let (er, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
                ui.painter().text(
                    pos2(er.left() + 12.0, er.center().y),
                    Align2::LEFT_CENTER,
                    "Passages you jump from appear here for 1-click return.",
                    text::SMALL.font(),
                    p.ink_3,
                );
            } else {
                for vref in &hist {
                    let (row_r, resp) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
                    let card = row_r.shrink2(vec2(10.0, 2.0));
                    if resp.hovered() {
                        ui.painter().rect_filled(card, 7.0, p.fill);
                    }
                    ui.painter().text(
                        pos2(card.left() + 12.0, card.center().y),
                        Align2::LEFT_CENTER,
                        format_vref(*vref),
                        theme::ui_medium(12.5),
                        p.ink_2,
                    );
                    if resp.clicked() {
                        self.set_verse(*vref, now);
                    }
                }
            }

            // 4. Sermon Recording & 6-Hour Staged Clean Transcription
            ui.add_space(10.0);
            let (sh, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
            ui.painter().text(
                pos2(sh.left() + 12.0, sh.center().y),
                Align2::LEFT_CENTER,
                "SERMON RECORDING & STAGED TRANSCRIPT",
                theme::ui_bold(10.5),
                p.ink_3,
            );
            let (folder_r, open_resp) = Button::new(Kind::Ghost, "Folder").small().show_right(
                ui,
                p,
                sh.right() - 10.0,
                sh.center().y,
                Id::unique("op-sermon-folder"),
            );
            if open_resp.clicked() {
                let dir = sermon::sermons_root(library.data_dir());
                let _ = std::fs::create_dir_all(&dir);
                crate::app::reveal(&dir);
            }
            let (_, lib_resp) = Button::new(Kind::Ghost, "Library").small().show_right(
                ui,
                p,
                folder_r.left() - 4.0,
                sh.center().y,
                Id::unique("op-sermon-library"),
            );
            if lib_resp.clicked() {
                let ctx_exit = ui.ctx().clone();
                if !stt.is_recording() {
                    stt.stop();
                }
                self.exit(&ctx_exit);
                actions.push(Action::OpenPage(crate::pages::Page::Sermons));
            }

            let ctx = ui.ctx().clone();
            let (rc_row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover());
            let rc_card = rc_row.shrink2(vec2(10.0, 2.0));
            ui.painter().rect_filled(rc_card, 8.0, p.sidebar);
            ui.painter().rect_stroke(rc_card, 8.0, Stroke::new(1.0, p.border), egui::StrokeKind::Inside);
            if stt.is_recording() {
                let elapsed = sermon::format_hms(stt.recording_elapsed_secs());
                let parts = stt.recording_part_count().max(1);
                ui.painter().text(
                    pos2(rc_card.left() + 12.0, rc_card.center().y),
                    Align2::LEFT_CENTER,
                    format!("• REC {elapsed} · Part {parts} ({})", settings.stt_source_mode.short_label()),
                    theme::ui_semibold(12.5),
                    p.accent,
                );
                let (_, stop_resp) = Button::new(Kind::Primary, "Stop & Export").small().show_right(
                    ui,
                    p,
                    rc_card.right() - 8.0,
                    rc_card.center().y,
                    Id::unique("op-svc-rec-stop"),
                );
                if stop_resp.clicked() {
                    self.toggle_recording(&ctx, library, settings, stt);
                }
            } else {
                ui.painter().text(
                    pos2(rc_card.left() + 12.0, rc_card.center().y),
                    Align2::LEFT_CENTER,
                    format!("Source: {}", settings.stt_source_mode.short_label()),
                    text::SMALL.font(),
                    p.ink_2,
                );
                let (_, start_resp) = Button::new(Kind::Secondary, "• Record Sermon").small().show_right(
                    ui,
                    p,
                    rc_card.right() - 8.0,
                    rc_card.center().y,
                    Id::unique("op-svc-rec-start"),
                );
                if start_resp.clicked() {
                    self.toggle_recording(&ctx, library, settings, stt);
                }
            }

            // Active staged batch transcription progress bar.
            if let Some(bp) = stt.batch_progress().cloned() {
                let (pr_row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 50.0), Sense::hover());
                let card = pr_row.shrink2(vec2(10.0, 2.0));
                ui.painter().rect_filled(card, 8.0, p.accent_soft);
                ui.painter().rect_stroke(card, 8.0, Stroke::new(1.0, p.accent), egui::StrokeKind::Inside);
                let (_, cancel_resp) = Button::new(Kind::Ghost, "Cancel").small().show_right(
                    ui,
                    p,
                    card.right() - 6.0,
                    card.top() + 16.0,
                    Id::unique("op-batch-cancel"),
                );
                if cancel_resp.clicked() {
                    stt.cancel_batch();
                }
                let txt = crate::pages::elide(
                    ui.painter(),
                    &bp.summary(),
                    &text::SMALL.font(),
                    (card.width() - 84.0).max(60.0),
                );
                ui.painter().text(
                    pos2(card.left() + 10.0, card.top() + 14.0),
                    Align2::LEFT_CENTER,
                    txt,
                    text::SMALL.font(),
                    p.ink,
                );
                let bar = Rect::from_min_size(
                    pos2(card.left() + 10.0, card.bottom() - 12.0),
                    vec2((card.width() - 20.0).max(40.0), 5.0),
                );
                ui.painter().rect_filled(bar, 2.5, p.fill);
                ui.painter().rect_filled(
                    Rect::from_min_size(bar.min, vec2(bar.width() * bp.fraction(), 5.0)),
                    2.5,
                    p.accent,
                );
            }

            if let Some(notice) = &stt.last_sermon_notice {
                let (nr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
                let line = crate::pages::elide(
                    ui.painter(),
                    notice,
                    &text::SMALL.font(),
                    (nr.width() - 24.0).max(40.0),
                );
                ui.painter().text(
                    pos2(nr.left() + 12.0, nr.center().y),
                    Align2::LEFT_CENTER,
                    line,
                    text::SMALL.font(),
                    p.ink_2,
                );
            }

            if let Some(pending_dir) = stt.pending_clean_prompt.clone()
                && stt.batch_progress().is_none()
            {
                let (hr_row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover());
                let card = hr_row.shrink2(vec2(10.0, 2.0));
                ui.painter().rect_filled(card, 8.0, p.accent_soft);
                ui.painter().rect_stroke(card, 8.0, Stroke::new(1.0, p.accent), egui::StrokeKind::Inside);
                let (dis_r, dis_resp) = Button::new(Kind::Ghost, "×").small().show_right(
                    ui,
                    p,
                    card.right() - 4.0,
                    card.center().y,
                    Id::unique("op-handoff-dismiss"),
                );
                let (run_r, run_resp) = Button::new(Kind::Primary, "Clean Transcribe").small().show_right(
                    ui,
                    p,
                    dis_r.left() - 4.0,
                    card.center().y,
                    Id::unique("op-handoff-run"),
                );
                let msg = crate::pages::elide(
                    ui.painter(),
                    "Recording saved — run clean transcript?",
                    &text::SMALL.font(),
                    (run_r.left() - card.left() - 16.0).max(50.0),
                );
                ui.painter().text(
                    pos2(card.left() + 10.0, card.center().y),
                    Align2::LEFT_CENTER,
                    msg,
                    text::SMALL.font(),
                    p.ink,
                );
                if run_resp.clicked() {
                    let wake_ctx = ctx.clone();
                    stt.start_staged_transcription(
                        library.data_dir().to_path_buf(),
                        pending_dir,
                        settings.stt_model,
                        move || wake_ctx.request_repaint(),
                    );
                } else if dis_resp.clicked() {
                    stt.pending_clean_prompt = None;
                }
            }

            let recent = stt.recent_sermons(library.data_dir()).to_vec();
            let mut transcribe_dir: Option<std::path::PathBuf> = None;
            for (i, item) in recent.iter().take(6).enumerate() {
                let (row_r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover());
                let card = row_r.shrink2(vec2(10.0, 2.0));
                ui.painter().rect_filled(card, 7.0, p.sidebar);
                let meta = format!(
                    "{} · {} part{}{}",
                    sermon::format_hms(item.duration_secs),
                    item.part_count,
                    if item.part_count == 1 { "" } else { "s" },
                    if item.has_clean_transcript { " · Clean" } else { "" }
                );
                let title_elided = crate::pages::elide(
                    ui.painter(),
                    &item.title,
                    &theme::ui_medium(12.0),
                    (card.width() - 168.0).max(60.0),
                );
                ui.painter().text(
                    pos2(card.left() + 10.0, card.top() + 13.0),
                    Align2::LEFT_CENTER,
                    title_elided,
                    theme::ui_medium(12.0),
                    p.ink,
                );
                ui.painter().text(
                    pos2(card.left() + 10.0, card.bottom() - 11.0),
                    Align2::LEFT_CENTER,
                    meta,
                    text::SMALL.font(),
                    p.ink_3,
                );
                let (fr, fresp) = Button::new(Kind::Ghost, "Open").small().show_right(
                    ui,
                    p,
                    card.right() - 4.0,
                    card.center().y,
                    Id::unique(("op-sermon-open", i)),
                );
                if fresp.clicked() {
                    crate::app::reveal(&item.dir);
                }
                let (_, tr_resp) = Button::new(
                    if item.has_clean_transcript { Kind::Ghost } else { Kind::Secondary },
                    "Clean Transcribe",
                )
                .small()
                .enabled(stt.batch_progress().is_none())
                .show_right(
                    ui,
                    p,
                    fr.left() - 4.0,
                    card.center().y,
                    Id::unique(("op-sermon-batch", i)),
                );
                if tr_resp.clicked() {
                    transcribe_dir = Some(item.dir.clone());
                }
            }
            if let Some(dir) = transcribe_dir {
                let wake_ctx = ctx.clone();
                stt.start_staged_transcription(
                    library.data_dir().to_path_buf(),
                    dir,
                    settings.stt_model,
                    move || wake_ctx.request_repaint(),
                );
            }
            ui.add_space(12.0);
        });
    }
}

/// Renders a high-contrast warm-red recording status pill (`• REC HH:MM:SS`) so active sermon
/// recording is visually unmistakable from LIVE and Listen states.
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

enum CardAction {
    GoLive,
    Queue,
}

fn paint_verse_action_card(
    ui: &mut Ui,
    p: &Palette,
    title: &str,
    meta: &str,
    snippet: &str,
    is_live: bool,
    id: Id,
) -> Option<CardAction> {
    let row_w = (ui.available_width() - 20.0).max(160.0);
    let mut job = LayoutJob::default();
    job.wrap.max_width = (row_w - 24.0).max(100.0);
    job.append(
        snippet,
        0.0,
        TextFormat { font_id: FontId::new(12.5, theme::family(SERIF)), color: p.ink_2, ..Default::default() },
    );
    let galley = ui.painter().layout_job(job);
    let card_h = (galley.size().y + 42.0).max(66.0);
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

    let header_y = card.top() + 16.0;
    ui.painter().text(
        pos2(card.left() + 10.0, header_y),
        Align2::LEFT_CENTER,
        title,
        theme::ui_semibold(12.5),
        if is_live { p.accent } else { p.ink },
    );
    let (qr, qresp) = Button::new(Kind::Ghost, "+ Queue").small().show_right(
        ui,
        p,
        card.right() - 6.0,
        header_y,
        id.with("queue"),
    );
    let (_, lresp) = Button::new(Kind::Primary, "Go Live").small().show_right(
        ui,
        p,
        qr.left() - 4.0,
        header_y,
        id.with("live"),
    );
    let meta_x = card.left()
        + 10.0
        + ui.painter().layout_no_wrap(title.into(), theme::ui_semibold(12.5), p.ink).size().x
        + 8.0;
    if meta_x + 40.0 < qr.left() - 62.0 {
        ui.painter().text(pos2(meta_x, header_y), Align2::LEFT_CENTER, meta, text::SMALL.font(), p.ink_3);
    }

    ui.painter().galley(pos2(card.left() + 10.0, card.top() + 30.0), galley, p.ink_2);

    if qresp.clicked() {
        Some(CardAction::Queue)
    } else if lresp.clicked() || resp.clicked() {
        Some(CardAction::GoLive)
    } else {
        None
    }
}
