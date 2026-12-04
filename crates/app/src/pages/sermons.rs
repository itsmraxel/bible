//! Study › Sermons: standalone sermon & call recorder (Mic / System Audio / Call Mix),
//! local recordings library, staged clean offline transcription, and built-in transcript viewer
//! with clickable Scripture links.

use std::path::{Path, PathBuf};

use bible_core::VerseRef;
use bible_core::library::Library;
use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::{
    self, Align, Align2, Color32, FontId, Id, Key, Rect, ScrollArea, Sense, Stroke, Ui, pos2, vec2,
};

use super::{Empty, Tone};
use crate::actions::{Action, SettingsTab};
use crate::app::Settings;
use crate::icons;
use crate::sermon::{self, SermonSummary, TranscriptItem};
use crate::stt::SttController;
use crate::stt::audio::AudioSourceMode;
use crate::stt::engine::SttStatus;
use crate::stt::models;
use crate::theme::{self, Palette, SERIF, SERIF_HEADING, text};
use crate::widgets::{self, BadgeKind, Button, Kind};

const LIST_W: f32 = 336.0;
const HEADER_H: f32 = 72.0;
const READER_MEASURE: f32 = 660.0;

struct CachedTranscript {
    dir: PathBuf,
    has_clean: bool,
    has_draft: bool,
    is_clean: bool,
    markdown: String,
    plain_text: String,
    items: Vec<TranscriptItem>,
    /// Cached per-item layout heights for virtualized transcript scrolling.
    cached_measure: u32,
    row_heights: Vec<f32>,
}

#[derive(Default)]
pub struct State {
    pub selected: Option<PathBuf>,
    renaming: Option<(PathBuf, String)>,
    confirm_delete: Option<PathBuf>,
    cached: Option<CachedTranscript>,
}

impl State {
    /// Draws the full Sermons page inside `area` (starting at window top, beneath `toolbar` height).
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut Ui,
        area: Rect,
        toolbar: f32,
        query: &str,
        library: &Library,
        settings: &mut Settings,
        stt: &mut SttController,
        actions: &mut Vec<Action>,
    ) {
        let p = settings.theme.palette();
        let ctx = ui.ctx().clone();
        let data_dir = library.data_dir().to_path_buf();

        ui.painter().rect_filled(area, 0.0, p.paper);

        // Top header bar (sits immediately beneath the app toolbar).
        let header_rect =
            Rect::from_min_size(pos2(area.left(), area.top() + toolbar), vec2(area.width(), HEADER_H));
        ui.painter().rect_filled(header_rect, 0.0, p.paper);
        ui.painter().hline(header_rect.x_range(), header_rect.bottom() - 0.5, Stroke::new(1.0, p.separator));

        let sermons = stt.recent_sermons(&data_dir).to_vec();
        self.show_header(ui, p, header_rect, &data_dir, sermons.len(), settings, stt, actions);

        let mut body_top = header_rect.bottom();

        // Contextual strip 1: Actionable OS Audio permission / device error banner.
        if let SttStatus::Error(msg) = stt.status.clone() {
            let banner = Rect::from_min_size(pos2(area.left(), body_top), vec2(area.width(), 44.0));
            ui.painter().rect_filled(banner, 0.0, p.accent_soft);
            ui.painter().hline(banner.x_range(), banner.bottom() - 0.5, Stroke::new(1.0, p.accent));
            let cy = banner.center().y;
            let (dis_r, dis_resp) = Button::new(Kind::Ghost, "Dismiss").small().show_right(
                ui,
                p,
                banner.right() - 20.0,
                cy,
                Id::unique("sermons-err-dismiss"),
            );
            let (sys_r, sys_resp) = Button::new(Kind::Primary, "Open System Settings").small().show_right(
                ui,
                p,
                dis_r.left() - 6.0,
                cy,
                Id::unique("sermons-err-privacy"),
            );
            let text_w = (sys_r.left() - banner.left() - 36.0).max(80.0);
            let txt = super::elide(ui.painter(), &msg, &text::SMALL.font(), text_w);
            ui.painter().text(
                pos2(banner.left() + 24.0, cy),
                Align2::LEFT_CENTER,
                txt,
                text::SMALL.font(),
                p.ink,
            );
            if sys_resp.clicked() {
                crate::stt::open_os_audio_privacy_settings(settings.stt_source_mode, &msg);
            } else if dis_resp.clicked() {
                stt.status = SttStatus::Idle;
            }
            body_top = banner.bottom();
        }

        // Contextual strip 2: Active staged batch transcription progress bar.
        if let Some(bp) = stt.batch_progress().cloned() {
            let banner = Rect::from_min_size(pos2(area.left(), body_top), vec2(area.width(), 48.0));
            ui.painter().rect_filled(banner, 0.0, p.accent_soft);
            ui.painter().hline(banner.x_range(), banner.bottom() - 0.5, Stroke::new(1.0, p.separator));
            let (cancel_r, cancel_resp) = Button::new(Kind::Ghost, "Cancel").small().show_right(
                ui,
                p,
                banner.right() - 20.0,
                banner.center().y,
                Id::unique("sermons-batch-cancel"),
            );
            if cancel_resp.clicked() {
                stt.cancel_batch();
            }
            let text_w = (cancel_r.left() - banner.left() - 36.0).max(120.0);
            let lbl = super::elide(
                ui.painter(),
                &format!("Transcribing {} · {}", bp.sermon_name, bp.summary()),
                &theme::ui_medium(12.5),
                text_w,
            );
            ui.painter().text(
                pos2(banner.left() + 24.0, banner.top() + 16.0),
                Align2::LEFT_CENTER,
                lbl,
                theme::ui_medium(12.5),
                p.ink,
            );
            let bar = Rect::from_min_size(
                pos2(banner.left() + 24.0, banner.bottom() - 12.0),
                vec2((cancel_r.left() - banner.left() - 40.0).max(80.0), 5.0),
            );
            ui.painter().rect_filled(bar, 2.5, p.fill);
            ui.painter().rect_filled(
                Rect::from_min_size(bar.min, vec2(bar.width() * bp.fraction(), 5.0)),
                2.5,
                p.accent,
            );
            body_top = banner.bottom();
        } else if let Some(pending_dir) = stt.pending_clean_prompt.clone() {
            // Contextual strip 3: Post-stop 1-click clean transcription handoff prompt.
            let banner = Rect::from_min_size(pos2(area.left(), body_top), vec2(area.width(), 44.0));
            ui.painter().rect_filled(banner, 0.0, p.sidebar);
            ui.painter().hline(banner.x_range(), banner.bottom() - 0.5, Stroke::new(1.0, p.separator));
            let cy = banner.center().y;
            let (dis_r, dis_resp) = Button::new(Kind::Ghost, "Dismiss").small().show_right(
                ui,
                p,
                banner.right() - 20.0,
                cy,
                Id::unique("sermons-handoff-dismiss"),
            );
            let has_model = models::first_installed(&data_dir, settings.stt_model).is_some();
            let cta_label = if has_model { "Run Clean Transcript" } else { "Download Speech Model" };
            let (run_r, run_resp) = Button::new(Kind::Primary, cta_label).small().show_right(
                ui,
                p,
                dis_r.left() - 6.0,
                cy,
                Id::unique("sermons-handoff-run"),
            );
            let title = sermon::load_title(&pending_dir);
            let msg = format!("Recording saved: {title} — generate a polished offline transcript?");
            let txt = super::elide(
                ui.painter(),
                &msg,
                &theme::ui_medium(12.5),
                (run_r.left() - banner.left() - 36.0).max(80.0),
            );
            ui.painter().text(
                pos2(banner.left() + 24.0, cy),
                Align2::LEFT_CENTER,
                txt,
                theme::ui_medium(12.5),
                p.ink,
            );
            if run_resp.clicked() {
                self.selected = Some(pending_dir.clone());
                if has_model {
                    let wake_ctx = ctx.clone();
                    stt.start_staged_transcription(
                        data_dir.clone(),
                        pending_dir,
                        settings.stt_model,
                        move || wake_ctx.request_repaint(),
                    );
                } else {
                    actions.push(Action::OpenSettings(SettingsTab::Presentation));
                }
            } else if dis_resp.clicked() {
                stt.pending_clean_prompt = None;
            }
            body_top = banner.bottom();
        }

        let body_rect = Rect::from_min_max(pos2(area.left(), body_top), area.max);

        // Empty library state (no recordings yet).
        if sermons.is_empty() {
            let empty = Empty {
                glyph: icons::mic,
                tone: Tone::Accent,
                title: "Record sermons & calls locally",
                body: "Capture clean 48 kHz audio from your microphone, computer audio, or Zoom and Google Meet calls. Every session stays on this computer and exports Markdown, plain text, and SRT subtitles.",
                buttons: &[
                    Button::new(Kind::Primary, "• Start Recording"),
                    Button::new(Kind::Ghost, "Presentation Settings"),
                ],
                hints: &[],
                width: 380.0,
            };
            let room = (body_rect.width() - 64.0).max(200.0);
            let h = empty.height(ui.painter(), room);
            let top = super::optical_top(
                egui::Rangef::new(body_rect.top(), body_rect.bottom()),
                h,
                body_rect.top() + 32.0,
            );
            let responses = empty.show(ui, p, body_rect.center().x, top, room);
            if responses.first().is_some_and(egui::Response::clicked) {
                let wake_ctx = ctx.clone();
                stt.start_recording(
                    &data_dir,
                    settings.stt_model,
                    settings.stt_source_mode,
                    settings.stt_device.as_deref(),
                    move || wake_ctx.request_repaint(),
                );
            }
            if responses.get(1).is_some_and(egui::Response::clicked) {
                actions.push(Action::OpenSettings(SettingsTab::Presentation));
            }
            return;
        }

        // Filter sermons by toolbar search query.
        let needle = query.trim().to_lowercase();
        let filtered: Vec<&SermonSummary> = sermons
            .iter()
            .filter(|s| {
                needle.is_empty()
                    || s.title.to_lowercase().contains(&needle)
                    || s.name.to_lowercase().contains(&needle)
            })
            .collect();

        // Keep selection valid (pick newest matching item when current selection isn't present).
        if self.selected.as_ref().is_none_or(|sel| !sermons.iter().any(|s| &s.dir == sel)) {
            self.selected = filtered.first().copied().or_else(|| sermons.first()).map(|s| s.dir.clone());
        }

        // Split pane: left list (LIST_W) + right built-in transcript viewer.
        let list_w = LIST_W.min((body_rect.width() * 0.36).max(240.0));
        let list_rect =
            Rect::from_min_max(body_rect.min, pos2(body_rect.left() + list_w, body_rect.bottom()));
        let viewer_rect = Rect::from_min_max(pos2(list_rect.right(), body_rect.top()), body_rect.max);

        self.show_list(ui, p, list_rect, &filtered, stt);
        ui.painter().vline(list_rect.right() - 0.5, body_rect.y_range(), Stroke::new(1.0, p.separator));

        let selected_item =
            self.selected.as_ref().and_then(|sel| sermons.iter().find(|s| &s.dir == sel)).cloned();

        if let Some(item) = selected_item {
            let is_active_recording =
                stt.is_recording() && sermons.first().is_some_and(|newest| newest.dir == item.dir);
            self.show_viewer(
                ui,
                p,
                viewer_rect,
                &data_dir,
                &item,
                is_active_recording,
                settings,
                stt,
                actions,
            );
        } else {
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(viewer_rect));
            child.centered_and_justified(|ui| {
                ui.label(egui::RichText::new("Select a recording to read its transcript.").color(p.ink_3));
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn show_header(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        rect: Rect,
        data_dir: &Path,
        count: usize,
        settings: &mut Settings,
        stt: &mut SttController,
        actions: &mut Vec<Action>,
    ) {
        let ctx = ui.ctx().clone();
        let left = rect.left() + 24.0;
        let right = rect.right() - 24.0;
        let cy = rect.center().y;

        // Right-aligned controls: Open Folder | Record/Stop | Audio Source
        let (folder_r, folder_resp) = Button::new(Kind::Ghost, "Open Folder")
            .small()
            .icon(icons::folder)
            .show_right(ui, p, right, cy, Id::unique("sermons-hdr-folder"));
        if folder_resp.clicked() {
            let dir = sermon::sermons_root(data_dir);
            let _ = std::fs::create_dir_all(&dir);
            crate::app::reveal(&dir);
        }

        let (rec_r, rec_clicked) = if stt.is_recording() {
            let lbl = format!("• Stop REC {}", sermon::format_hms(stt.recording_elapsed_secs()));
            let (r, resp) =
                show_recording_pill_right(ui, folder_r.left() - 8.0, cy, &lbl, Id::unique("sermons-hdr-rec"));
            (r, resp.clicked())
        } else {
            let (r, resp) = Button::new(Kind::Primary, "• Record Sermon / Call").small().show_right(
                ui,
                p,
                folder_r.left() - 8.0,
                cy,
                Id::unique("sermons-hdr-rec"),
            );
            (r, resp.clicked())
        };
        if rec_clicked {
            if stt.is_recording() {
                let wake_ctx = ctx.clone();
                if let Some(summary) = stt.stop_recording_with_handoff(
                    data_dir,
                    settings.stt_model,
                    settings.sermon_auto_clean_transcribe,
                    move || wake_ctx.request_repaint(),
                ) {
                    self.selected = Some(summary.dir);
                    actions.push(Action::Toast(format!("Saved recording: {}", summary.title)));
                }
            } else {
                let wake_ctx = ctx.clone();
                stt.start_recording(
                    data_dir,
                    settings.stt_model,
                    settings.stt_source_mode,
                    settings.stt_device.as_deref(),
                    move || wake_ctx.request_repaint(),
                );
            }
        }

        let src_lbl = format!("{} ›", settings.stt_source_mode.short_label());
        let (src_r, src_resp) = Button::new(Kind::Secondary, &src_lbl)
            .small()
            .enabled(!stt.is_recording())
            .show_right(
                ui,
                p,
                rec_r.left() - 8.0,
                cy,
                Id::unique("sermons-hdr-source"),
            );
        if stt.is_recording() {
            src_resp.on_disabled_hover_text("Stop recording to change audio input");
        } else {
            crate::menu::popup(&src_resp, p).show(|ui| {
                ui.set_min_width(280.0);
                for mode in AudioSourceMode::ALL {
                    let on = settings.stt_source_mode == mode;
                    if ui.selectable_label(on, mode.label()).clicked() {
                        settings.stt_source_mode = mode;
                        ui.close();
                    }
                }
            });
        }

        // Left heading + subtitle (with live red recording indicator & RMS bar when recording).
        let title_w = (src_r.left() - left - 16.0).max(120.0);
        ui.painter().text(
            pos2(left, rect.top() + 24.0),
            Align2::LEFT_CENTER,
            "Sermons",
            FontId::new(22.0, theme::family(SERIF_HEADING)),
            p.ink,
        );
        if stt.is_recording() {
            let elapsed = sermon::format_hms(stt.recording_elapsed_secs());
            let parts = stt.recording_part_count().max(1);
            let sub = format!("• REC {elapsed} · Part {parts} · {}", settings.stt_source_mode.short_label());
            let rec_color = Color32::from_rgb(0xD9, 0x4E, 0x43);
            let g = ui.painter().layout_no_wrap(sub, theme::ui_semibold(12.5), rec_color);
            let text_end = left + g.size().x;
            ui.painter().galley(pos2(left, rect.top() + 48.0 - g.size().y / 2.0), g, rec_color);
            // Live audio level meter right next to recording status.
            let meter_x = text_end + 12.0;
            if meter_x + 76.0 < src_r.left() - 12.0 {
                let bar = Rect::from_min_size(pos2(meter_x, rect.top() + 45.0), vec2(76.0, 6.0));
                ui.painter().rect_filled(bar, 3.0, p.fill);
                let lvl = (stt.level() * 3.5).clamp(0.0, 1.0);
                if lvl > 0.01 {
                    ui.painter().rect_filled(
                        Rect::from_min_size(bar.min, vec2(bar.width() * lvl, 6.0)),
                        3.0,
                        rec_color,
                    );
                }
            }
        } else {
            let sub = if count == 0 {
                "Record services, Zoom & Google Meet calls locally with offline transcripts".to_string()
            } else {
                format!(
                    "{count} {} · local 48 kHz audio & offline transcripts",
                    if count == 1 { "recording" } else { "recordings" }
                )
            };
            let elided = super::elide(ui.painter(), &sub, &text::SMALL.font(), title_w);
            ui.painter().text(
                pos2(left, rect.top() + 48.0),
                Align2::LEFT_CENTER,
                elided,
                text::SMALL.font(),
                p.ink_3,
            );
        }
    }

    fn show_list(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        rect: Rect,
        sermons: &[&SermonSummary],
        stt: &SttController,
    ) {
        let mut child =
            ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::top_down(Align::Min)));
        child.set_clip_rect(rect);

        if sermons.is_empty() {
            child.centered_and_justified(|ui| {
                ui.label(egui::RichText::new("No matching sermons").color(p.ink_3));
            });
            return;
        }

        let active_batch = stt.batch_progress().cloned();

        ScrollArea::vertical().id_salt("sermons-list").auto_shrink([false, false]).show(&mut child, |ui| {
            ui.add_space(8.0);
            for (i, item) in sermons.iter().enumerate() {
                let selected = self.selected.as_ref() == Some(&item.dir);
                let (outer, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 68.0), Sense::click());
                let card = outer.shrink2(vec2(10.0, 3.0));
                if selected {
                    ui.painter().rect_filled(card, 9.0, p.accent_soft);
                    ui.painter().rect_stroke(card, 9.0, Stroke::new(1.0, p.accent), egui::StrokeKind::Inside);
                } else if resp.hovered() {
                    ui.painter().rect_filled(card, 9.0, p.fill);
                }

                // Status badge on right of row 1.
                let (b_kind, b_label) =
                    if let Some(bp) = active_batch.as_ref().filter(|b| b.sermon_dir == item.dir) {
                        (BadgeKind::Accent, format!("{:.0}%", bp.fraction() * 100.0))
                    } else if item.has_clean_transcript {
                        (BadgeKind::Success, "Clean Ready".to_string())
                    } else if item.has_draft_transcript {
                        (BadgeKind::Neutral, "Live Draft".to_string())
                    } else {
                        (BadgeKind::Neutral, "Audio Only".to_string())
                    };
                let bw = widgets::badge_width(ui.painter(), b_kind, &b_label);
                let bx = card.right() - 10.0 - bw;
                widgets::badge(ui.painter(), p, bx, card.top() + 20.0, b_kind, &b_label);

                let title_font = if selected { theme::ui_semibold(13.5) } else { theme::ui_medium(13.5) };
                let title_w = (bx - card.left() - 18.0).max(60.0);
                let title = super::elide(ui.painter(), &item.title, &title_font, title_w);
                ui.painter().text(
                    pos2(card.left() + 12.0, card.top() + 20.0),
                    Align2::LEFT_CENTER,
                    title,
                    title_font,
                    if selected { p.accent } else { p.ink },
                );

                // Row 2 metadata: duration + parts, plus folder date.
                let meta_left = if item.part_count > 0 {
                    format!(
                        "{} · {} part{}",
                        sermon::format_hms(item.duration_secs),
                        item.part_count,
                        if item.part_count == 1 { "" } else { "s" }
                    )
                } else {
                    "Transcript saved".to_string()
                };
                let date_label = item.name.split('_').next().unwrap_or(&item.name);
                ui.painter().text(
                    pos2(card.left() + 12.0, card.bottom() - 16.0),
                    Align2::LEFT_CENTER,
                    meta_left,
                    text::SMALL.font(),
                    p.ink_3,
                );
                ui.painter().text(
                    pos2(card.right() - 10.0, card.bottom() - 16.0),
                    Align2::RIGHT_CENTER,
                    date_label,
                    text::SMALL.font(),
                    p.ink_3,
                );

                if resp.clicked() && self.selected.as_ref() != Some(&item.dir) {
                    self.selected = Some(item.dir.clone());
                    self.renaming = None;
                    self.confirm_delete = None;
                }
                let _ = i;
            }
            ui.add_space(16.0);
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn show_viewer(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        rect: Rect,
        data_dir: &Path,
        item: &SermonSummary,
        is_active_recording: bool,
        settings: &Settings,
        stt: &mut SttController,
        actions: &mut Vec<Action>,
    ) {
        let ctx = ui.ctx().clone();

        // Refresh parsed transcript cache only when selected dir or clean/draft availability changes.
        let cache_valid = self.cached.as_ref().is_some_and(|c| {
            c.dir == item.dir
                && c.has_clean == item.has_clean_transcript
                && c.has_draft == item.has_draft_transcript
        });
        if !cache_valid {
            self.cached = sermon::load_best_transcript(&item.dir).map(|(is_clean, md, txt)| {
                let items = sermon::parse_transcript_markdown(&md);
                let row_heights =
                    items.iter().map(|it| estimate_transcript_row_height(it, READER_MEASURE)).collect();
                CachedTranscript {
                    dir: item.dir.clone(),
                    has_clean: item.has_clean_transcript,
                    has_draft: item.has_draft_transcript,
                    is_clean,
                    markdown: md,
                    plain_text: txt,
                    items,
                    cached_measure: 0,
                    row_heights,
                }
            });
        }

        let mut child =
            ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::top_down(Align::Min)));
        child.set_clip_rect(rect);

        // Viewer top header (title + metadata + action buttons).
        let hdr_h = 104.0;
        let hdr = Rect::from_min_size(rect.min, vec2(rect.width(), hdr_h));
        child.painter().rect_filled(hdr, 0.0, p.paper);
        child.painter().hline(hdr.x_range(), hdr.bottom() - 0.5, Stroke::new(1.0, p.separator));

        let pad_x = 28.0;
        let left = hdr.left() + pad_x;
        let right = hdr.right() - pad_x;

        // Row 1 inside viewer header: Title (or inline rename field).
        let is_renaming = self.renaming.as_ref().is_some_and(|(d, _)| d == &item.dir);
        if is_renaming {
            let mut commit_rename = false;
            let mut cancel_rename = false;
            if let Some((_, draft)) = self.renaming.as_mut() {
                let row_y = hdr.top() + 28.0;
                let (cancel_r, cancel_resp) = Button::new(Kind::Ghost, "Cancel").small().show_right(
                    &mut child,
                    p,
                    right,
                    row_y,
                    Id::unique("sermon-rename-cancel"),
                );
                let (save_r, save_resp) = Button::new(Kind::Primary, "Save").small().show_right(
                    &mut child,
                    p,
                    cancel_r.left() - 6.0,
                    row_y,
                    Id::unique("sermon-rename-save"),
                );
                let field_w = (save_r.left() - left - 10.0).max(140.0);
                let field_r = Rect::from_min_size(pos2(left, row_y - 16.0), vec2(field_w, 32.0));
                let fresp = widgets::text_field(
                    &mut child,
                    p,
                    field_r,
                    draft,
                    "Sermon title…",
                    None,
                    false,
                    false,
                    Id::unique("sermon-rename-field"),
                );
                if save_resp.clicked() || (fresp.lost_focus() && child.input(|i| i.key_pressed(Key::Enter))) {
                    commit_rename = true;
                } else if cancel_resp.clicked() || child.input(|i| i.key_pressed(Key::Escape)) {
                    cancel_rename = true;
                }
            }
            if commit_rename {
                if let Some((dir, draft)) = self.renaming.take() {
                    match sermon::save_title(&dir, &draft) {
                        Ok(()) => {
                            stt.refresh_sermons();
                            actions.push(Action::Toast("Sermon title saved".into()));
                        }
                        Err(e) => {
                            actions.push(Action::Toast(format!("Could not rename: {e}")));
                        }
                    }
                }
            } else if cancel_rename {
                self.renaming = None;
            }
        } else {
            let title_font = FontId::new(20.0, theme::family(SERIF_HEADING));
            let title = super::elide(child.painter(), &item.title, &title_font, (right - left).max(100.0));
            child.painter().text(pos2(left, hdr.top() + 26.0), Align2::LEFT_CENTER, title, title_font, p.ink);
            let status_txt = if item.has_clean_transcript {
                "Clean Staged Transcript"
            } else if item.has_draft_transcript {
                "Live Draft Transcript"
            } else {
                "Audio Recording"
            };
            let meta = if item.part_count > 0 {
                format!(
                    "{} · {} · {} WAV part{} · {status_txt}",
                    item.name,
                    sermon::format_hms(item.duration_secs),
                    item.part_count,
                    if item.part_count == 1 { "" } else { "s" }
                )
            } else {
                format!("{} · {status_txt}", item.name)
            };
            let meta_elided =
                super::elide(child.painter(), &meta, &text::SMALL.font(), (right - left).max(100.0));
            child.painter().text(
                pos2(left, hdr.top() + 48.0),
                Align2::LEFT_CENTER,
                meta_elided,
                text::SMALL.font(),
                p.ink_3,
            );
        }

        // Row 2 inside viewer header: Action buttons bar.
        let act_y = hdr.top() + 78.0;
        let mut x = left;
        let has_transcript = self.cached.is_some();
        let has_model = models::first_installed(data_dir, settings.stt_model).is_some();

        let transcribe_kind =
            if !item.has_clean_transcript && item.part_count > 0 { Kind::Primary } else { Kind::Secondary };
        let transcribe_lbl =
            if item.has_clean_transcript { "Re-run Clean Transcript" } else { "Clean Transcribe" };
        let (tr_r, tr_resp) = Button::new(transcribe_kind, transcribe_lbl)
            .small()
            .enabled(item.part_count > 0 && stt.batch_progress().is_none())
            .show_left(&mut child, p, x, act_y, Id::unique("sermon-act-transcribe"));
        if tr_resp.clicked() {
            if has_model {
                let wake_ctx = ctx.clone();
                stt.start_staged_transcription(
                    data_dir.to_path_buf(),
                    item.dir.clone(),
                    settings.stt_model,
                    move || wake_ctx.request_repaint(),
                );
            } else {
                actions.push(Action::Toast(
                    "Download a local speech model in Settings › Present to run offline transcription."
                        .into(),
                ));
                actions.push(Action::OpenSettings(SettingsTab::Presentation));
            }
        }
        x = tr_r.right() + 6.0;

        let (md_r, md_resp) = Button::new(Kind::Secondary, "Copy Markdown")
            .small()
            .icon(icons::copy)
            .enabled(has_transcript)
            .show_left(&mut child, p, x, act_y, Id::unique("sermon-act-copy-md"));
        if md_resp.clicked()
            && let Some(c) = &self.cached
        {
            ctx.copy_text(c.markdown.clone());
            actions.push(Action::Toast("Copied Markdown transcript".into()));
        }
        x = md_r.right() + 6.0;

        let (txt_r, txt_resp) = Button::new(Kind::Secondary, "Copy Text")
            .small()
            .enabled(has_transcript)
            .show_left(&mut child, p, x, act_y, Id::unique("sermon-act-copy-txt"));
        if txt_resp.clicked()
            && let Some(c) = &self.cached
        {
            ctx.copy_text(c.plain_text.clone());
            actions.push(Action::Toast("Copied plain text transcript".into()));
        }
        x = txt_r.right() + 6.0;

        let (ren_r, ren_resp) = Button::new(Kind::Ghost, "Rename").small().show_left(
            &mut child,
            p,
            x,
            act_y,
            Id::unique("sermon-act-rename"),
        );
        if ren_resp.clicked() {
            self.renaming = Some((item.dir.clone(), item.title.clone()));
        }
        x = ren_r.right() + 4.0;

        let (_, rev_resp) = Button::new(Kind::Ghost, "Reveal Files").small().show_left(
            &mut child,
            p,
            x,
            act_y,
            Id::unique("sermon-act-reveal"),
        );
        if rev_resp.clicked() {
            crate::app::reveal(&item.dir);
        }

        // Right-aligned 2-click safe Delete button (guarded while recording or transcribing this session).
        let is_active_batch = stt.batch_progress().is_some_and(|bp| bp.sermon_dir == item.dir);
        let delete_blocked = is_active_recording || is_active_batch;
        if delete_blocked && self.confirm_delete.as_ref() == Some(&item.dir) {
            self.confirm_delete = None;
        }
        let confirming_del = !delete_blocked && self.confirm_delete.as_ref() == Some(&item.dir);
        if confirming_del {
            let (cancel_r, cancel_resp) = Button::new(Kind::Ghost, "Cancel").small().show_right(
                &mut child,
                p,
                right,
                act_y,
                Id::unique("sermon-del-cancel"),
            );
            let (_, conf_resp) = Button::new(Kind::Primary, "Confirm Delete").small().show_right(
                &mut child,
                p,
                cancel_r.left() - 6.0,
                act_y,
                Id::unique("sermon-del-confirm"),
            );
            if cancel_resp.clicked() {
                self.confirm_delete = None;
            } else if conf_resp.clicked() {
                match sermon::delete_sermon(&item.dir) {
                    Ok(()) => {
                        self.confirm_delete = None;
                        self.selected = None;
                        self.cached = None;
                        if stt.pending_clean_prompt.as_ref() == Some(&item.dir) {
                            stt.pending_clean_prompt = None;
                        }
                        stt.refresh_sermons();
                        actions.push(Action::Toast("Deleted sermon recording".into()));
                        return;
                    }
                    Err(e) => {
                        actions.push(Action::Toast(format!("Could not delete: {e}")));
                    }
                }
            }
        } else {
            let (_, del_resp) = Button::new(Kind::Ghost, "Delete")
                .small()
                .enabled(!delete_blocked)
                .show_right(
                    &mut child,
                    p,
                    right,
                    act_y,
                    Id::unique("sermon-act-delete"),
                );
            if delete_blocked {
                del_resp.on_disabled_hover_text("Stop recording or transcription before deleting");
            } else if del_resp.clicked() {
                self.confirm_delete = Some(item.dir.clone());
            }
        }

        // Scrollable transcript body below viewer header.
        let body_rect = Rect::from_min_max(pos2(rect.left(), hdr.bottom()), rect.max);
        let mut body_ui = child
            .new_child(egui::UiBuilder::new().max_rect(body_rect).layout(egui::Layout::top_down(Align::Min)));
        body_ui.set_clip_rect(body_rect);

        let items = self.cached.as_ref().map(|c| c.items.as_slice()).unwrap_or(&[]);
        if items.is_empty() {
            let empty = Empty {
                glyph: icons::doc,
                tone: Tone::Quiet,
                title: "No transcript generated yet",
                body: if item.part_count > 0 {
                    "Your studio-quality WAV audio is safely saved. Run offline clean transcription to generate a timestamped transcript with clickable Scripture links."
                } else {
                    "This sermon folder does not contain spoken transcript lines yet."
                },
                buttons: if item.part_count > 0 && stt.batch_progress().is_none() {
                    if has_model {
                        &[Button::new(Kind::Primary, "Run Clean Transcript")]
                    } else {
                        &[Button::new(Kind::Primary, "Download Speech Model")]
                    }
                } else {
                    &[]
                },
                hints: &[],
                width: 360.0,
            };
            let room = (body_rect.width() - 56.0).max(200.0);
            let h = empty.height(body_ui.painter(), room);
            let top = super::optical_top(
                egui::Rangef::new(body_rect.top(), body_rect.bottom()),
                h,
                body_rect.top() + 32.0,
            );
            let responses = empty.show(&mut body_ui, p, body_rect.center().x, top, room);
            if responses.first().is_some_and(egui::Response::clicked) {
                if has_model {
                    let wake_ctx = ctx.clone();
                    stt.start_staged_transcription(
                        data_dir.to_path_buf(),
                        item.dir.clone(),
                        settings.stt_model,
                        move || wake_ctx.request_repaint(),
                    );
                } else {
                    actions.push(Action::OpenSettings(SettingsTab::Presentation));
                }
            }
            return;
        }

        let Some(cached) = self.cached.as_mut() else {
            return;
        };
        let is_clean = cached.is_clean;
        ScrollArea::vertical().id_salt(("sermon-reader", &item.dir)).auto_shrink([false, false]).show_viewport(
            &mut body_ui,
            |ui, viewport| {
                // Eliminate egui's default 6pt vertical gap between allocated rows so offscreen
                // spacer sums match rendered row heights identically without scroll drift.
                ui.spacing_mut().item_spacing.y = 0.0;
                let avail_w = ui.available_width();
                let measure = (avail_w - pad_x * 2.0).clamp(240.0, READER_MEASURE);
                let measure_bucket = (measure / 8.0).round() as u32;
                if cached.cached_measure != measure_bucket || cached.row_heights.len() != cached.items.len() {
                    cached.cached_measure = measure_bucket;
                    cached.row_heights = cached
                        .items
                        .iter()
                        .map(|it| estimate_transcript_row_height(it, measure))
                        .collect();
                }
                let left_pad = pad_x;

                ui.add_space(20.0);

                // Subtle transcript provenance note.
                let (note_r, _) = ui.allocate_exact_size(vec2(avail_w, 22.0), Sense::hover());
                let badge_lbl = if is_clean { "CLEAN STAGED TRANSCRIPT" } else { "LIVE DRAFT TRANSCRIPT" };
                ui.painter().text(
                    pos2(note_r.left() + left_pad, note_r.center().y),
                    Align2::LEFT_CENTER,
                    format!("{badge_lbl} · Click any Scripture reference to open in Reader"),
                    theme::ui_semibold(10.5),
                    p.ink_3,
                );
                ui.add_space(10.0);

                // Virtualize long transcripts: skip shaping & painting entries outside the viewport + overscan.
                let header_offset = 52.0;
                let vis_top = (viewport.top() - 360.0).max(0.0);
                let vis_bot = viewport.bottom() + 360.0;
                let mut y_cursor = header_offset;
                let mut first_vis = cached.items.len();
                let mut last_vis = cached.items.len();
                let mut prefix_h = 0.0f32;
                let mut suffix_h = 0.0f32;

                for (idx, &est_h) in cached.row_heights.iter().enumerate() {
                    let row_bot = y_cursor + est_h;
                    if row_bot < vis_top {
                        prefix_h += est_h;
                    } else if y_cursor <= vis_bot {
                        if first_vis == cached.items.len() {
                            first_vis = idx;
                        }
                        last_vis = idx + 1;
                    } else {
                        suffix_h += est_h;
                    }
                    y_cursor = row_bot;
                }

                if prefix_h > 0.0 {
                    ui.add_space(prefix_h);
                }

                for idx in first_vis..last_vis {
                    let entry = &cached.items[idx];
                    let measured_h = match entry {
                        TranscriptItem::Verse {
                            timestamp,
                            reference_label,
                            translation,
                            verse_ref,
                            text: verse_text,
                        } => {
                            let mut job = LayoutJob::default();
                            job.wrap.max_width = (measure - 36.0).max(160.0);
                            job.append(
                                verse_text,
                                0.0,
                                TextFormat {
                                    font_id: FontId::new(15.5, theme::family(SERIF)),
                                    color: p.ink,
                                    line_height: Some(24.0),
                                    ..Default::default()
                                },
                            );
                            let galley = ui.painter().layout_job(job);
                            let card_h = 34.0 + galley.size().y + 18.0;
                            let total_h = card_h + 12.0;
                            let (outer, _) =
                                ui.allocate_exact_size(vec2(avail_w, total_h), Sense::hover());
                            let card = Rect::from_min_size(
                                pos2(outer.left() + left_pad, outer.top() + 4.0),
                                vec2(measure, card_h),
                            );

                            ui.painter().rect_filled(card, 10.0, p.accent_soft);
                            // Left accent ribbon inside card.
                            let bar = Rect::from_min_size(
                                pos2(card.left(), card.top() + 6.0),
                                vec2(3.5, card.height() - 12.0),
                            );
                            ui.painter().rect_filled(bar, 2.0, p.accent);

                            let mut rx = card.left() + 16.0;
                            let top_cy = card.top() + 20.0;
                            if !timestamp.is_empty() {
                                let ts_g = ui.painter().layout_no_wrap(
                                    timestamp.clone(),
                                    FontId::monospace(11.5),
                                    p.ink_3,
                                );
                                let ts_w = ts_g.size().x;
                                ui.painter().galley(pos2(rx, top_cy - ts_g.size().y / 2.0), ts_g, p.ink_3);
                                rx += ts_w + 10.0;
                            }

                            let ref_btn_label = if translation.is_empty() {
                                format!("{reference_label} →")
                            } else {
                                format!("{reference_label} ({translation}) →")
                            };
                            if let Some(vref) = verse_ref {
                                let (_, resp) = Button::new(Kind::Secondary, &ref_btn_label)
                                    .small()
                                    .icon(icons::book)
                                    .show_left(ui, p, rx, top_cy, Id::unique(("sermon-verse-jump", idx)));
                                if resp.clicked() {
                                    actions.push(Action::Jump {
                                        chapter: vref.chapter_idx(),
                                        verse: Some(vref.verse),
                                        flash: true,
                                    });
                                }
                            } else {
                                ui.painter().text(
                                    pos2(rx, top_cy),
                                    Align2::LEFT_CENTER,
                                    ref_btn_label,
                                    theme::ui_semibold(13.0),
                                    p.accent,
                                );
                            }

                            ui.painter().galley(pos2(card.left() + 16.0, card.top() + 36.0), galley, p.ink);
                            total_h
                        }
                        TranscriptItem::Spoken { timestamp, text: spoken, mentioned_verses } => {
                            let ts_col = 72.0;
                            let text_w = (measure - ts_col).max(160.0);
                            let mut job = LayoutJob::default();
                            job.wrap.max_width = text_w;
                            job.append(
                                spoken,
                                0.0,
                                TextFormat {
                                    font_id: theme::ui_font(14.5),
                                    color: p.ink,
                                    line_height: Some(23.0),
                                    ..Default::default()
                                },
                            );
                            let galley = ui.painter().layout_job(job);
                            let chips_h = if mentioned_verses.is_empty() { 0.0 } else { 32.0 };
                            let row_h = galley.size().y.max(22.0) + chips_h + 12.0;
                            let (outer, _) = ui.allocate_exact_size(vec2(avail_w, row_h), Sense::hover());

                            if !timestamp.is_empty() {
                                ui.painter().text(
                                    pos2(outer.left() + left_pad, outer.top() + 4.0),
                                    Align2::LEFT_TOP,
                                    timestamp,
                                    FontId::monospace(11.5),
                                    p.ink_3,
                                );
                            }
                            let text_x = outer.left() + left_pad + ts_col;
                            ui.painter().galley(pos2(text_x, outer.top()), galley, p.ink);

                            if !mentioned_verses.is_empty() {
                                let chip_y = outer.bottom() - 20.0;
                                let mut cx = text_x;
                                for (vi, vref) in mentioned_verses.iter().enumerate() {
                                    let lbl = format!("{} →", format_vref(*vref));
                                    let (br, resp) = Button::new(Kind::Secondary, &lbl)
                                        .small()
                                        .icon(icons::book)
                                        .show_left(
                                            ui,
                                            p,
                                            cx,
                                            chip_y,
                                            Id::unique(("sermon-inline-verse", idx, vi)),
                                        );
                                    if resp.clicked() {
                                        actions.push(Action::Jump {
                                            chapter: vref.chapter_idx(),
                                            verse: Some(vref.verse),
                                            flash: true,
                                        });
                                    }
                                    cx = br.right() + 6.0;
                                    if cx > outer.left() + left_pad + measure - 80.0 {
                                        break;
                                    }
                                }
                            }
                            row_h
                        }
                    };
                    cached.row_heights[idx] = measured_h;
                }

                if suffix_h > 0.0 {
                    ui.add_space(suffix_h);
                }
                ui.add_space(36.0);
            },
        );
    }
}

fn estimate_transcript_row_height(item: &TranscriptItem, measure: f32) -> f32 {
    match item {
        TranscriptItem::Verse { text, .. } => {
            let wrap_w = (measure - 36.0).max(160.0);
            let chars_per_line = (wrap_w / 8.2).max(16.0);
            let lines = (text.chars().count() as f32 / chars_per_line).ceil().max(1.0);
            64.0 + lines * 24.0
        }
        TranscriptItem::Spoken { text, mentioned_verses, .. } => {
            let wrap_w = (measure - 86.0).max(160.0);
            let chars_per_line = (wrap_w / 7.8).max(16.0);
            let lines = (text.chars().count() as f32 / chars_per_line).ceil().max(1.0);
            let chips = if mentioned_verses.is_empty() { 0.0 } else { 32.0 };
            12.0 + (lines * 23.0).max(22.0) + chips
        }
    }
}

fn format_vref(v: VerseRef) -> String {
    format!("{} {}:{}", v.book.ref_name(), v.chapter, v.verse)
}

/// Distinct warm-red recording status pill (`#D94E43`) so active recording stands out immediately.
fn show_recording_pill_right(
    ui: &mut Ui,
    right: f32,
    cy: f32,
    label: &str,
    id: Id,
) -> (Rect, egui::Response) {
    let font = theme::ui_semibold(12.5);
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, Color32::WHITE);
    let w = (galley.size().x + 22.0).max(96.0);
    let rect = Rect::from_min_size(pos2(right - w, cy - 14.0), vec2(w, 28.0));
    let resp = ui.interact(rect, id, Sense::click());
    let fill = if resp.hovered() {
        Color32::from_rgb(0xC2, 0x3E, 0x34)
    } else {
        Color32::from_rgb(0xD9, 0x4E, 0x43)
    };
    ui.painter().rect_filled(rect, 7.0, fill);
    ui.painter().galley(
        pos2(rect.center().x - galley.size().x / 2.0, rect.center().y - galley.size().y / 2.0),
        galley,
        Color32::WHITE,
    );
    (rect, resp)
}
