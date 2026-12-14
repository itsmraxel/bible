//! GPUI Live Presenter, native dual-screen Projector Window, and Operator Desk.
//!
//! Wraps the battle-tested pure-Rust [`crate::presenter::Presenter`] state machine inside a shared
//! `Entity<PresenterModel>` observed by BOTH the main window (Single-Screen Stage or Operator Desk)
//! and the chromeless secondary OS [`ProjectorWindow`] opened via `cx.open_window(...)`.

pub mod desk;
pub mod projector;
pub mod stage;

use std::rc::Rc;
use std::time::Instant;

use bible_core::VerseRef;
use bible_core::library::Library;
use gpui::{App, WindowHandle};

use crate::app::Settings;
use crate::presenter::{Presenter, StageContent, StageTheme};
use crate::stt::SttController;
use crate::stt::engine::SttStatus;
use crate::theme::Theme;

pub use desk::render_operator_desk;
pub use projector::ProjectorWindow;
pub use stage::{StagePalette, build_stage_styled_text, render_stage_surface};

/// Shared callback type emitted by all GPUI Presenter surfaces.
pub type PresenterCallback = Rc<dyn Fn(PresenterEvent, &mut App)>;

/// Active tab in the Operator Desk right-hand cue rail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OperatorTab {
    #[default]
    Verify,
    Chapter,
}

/// Interactive events emitted by the Single-Screen Stage HUD, Projector Window, and Operator Desk.
#[derive(Debug, Clone)]
pub enum PresenterEvent {
    StepNext,
    StepPrev,
    ScrollWheel(f32),
    JumpVerse(VerseRef),
    ToggleBlackout,
    CycleStageTheme,
    SetStageTheme(StageTheme),
    ToggleWheelContext,
    ToggleAdvanceLock,
    CycleParaphraseMode,
    PinMainText,
    ReturnToMainText,
    GoBackHistory,
    SetOperatorTab(OperatorTab),
    ToggleProjectorWindow,
    CloseProjectorWindow,
    ToggleProjectorFullscreen,
    SyncProjectorFullscreen(bool),
    ToggleListening,
    ToggleRecording,
    CancelBatchTranscription,
    ConfirmPendingJump,
    PickSuggestion(usize),
    UndoAutoRecovery,
    PickRecoveryAlt(usize),
    DismissBanner,
    RequestExit,
    ConfirmExit,
    CancelExit,
}

/// Shared GPUI entity observed simultaneously by the main window and the secondary Projector Window.
pub struct PresenterModel {
    pub presenter: Presenter,
    pub stage_snapshot: Option<StageContent>,
    pub app_theme: Theme,
    pub red_letters: bool,
    pub reduce_motion: bool,
    pub operator_tab: OperatorTab,
    pub anim_t: f32,
    pub animating: bool,
    pub started_at: Instant,
    pub stt_listening: bool,
    pub stt_recording: bool,
    pub stt_level: f32,
    pub stt_status_label: String,
    pub recording_elapsed_secs: f64,
    pub recording_parts: u32,
    pub batch_summary: Option<String>,
    pub batch_fraction: f32,
    pub projector_handle: Option<WindowHandle<ProjectorWindow>>,
    pub projector_open_gen: u64,
    pub projector_opening: bool,
    pub pending_projector_fullscreen: Option<bool>,
}

impl PresenterModel {
    pub fn new(app_theme: Theme) -> Self {
        Self {
            presenter: Presenter::default(),
            stage_snapshot: None,
            app_theme,
            red_letters: true,
            reduce_motion: false,
            operator_tab: OperatorTab::Verify,
            anim_t: 1.0,
            animating: false,
            started_at: Instant::now(),
            stt_listening: false,
            stt_recording: false,
            stt_level: 0.0,
            stt_status_label: "Voice Mic Idle".into(),
            recording_elapsed_secs: 0.0,
            recording_parts: 0,
            batch_summary: None,
            batch_fraction: 0.0,
            projector_handle: None,
            projector_open_gen: 0,
            projector_opening: false,
            pending_projector_fullscreen: None,
        }
    }

    pub fn elapsed_now(&self) -> f64 {
        self.started_at.elapsed().as_secs_f64()
    }

    /// Desk telemetry changes independently of the projected stage.
    pub(crate) fn refresh(
        &mut self,
        library: &Library,
        settings: &Settings,
        stt: &mut SttController,
        online_gen: u64,
        stage_changed: bool,
        cx: &mut gpui::Context<Self>,
    ) {
        self.sync_snapshot(library, settings, stt, online_gen);
        if stage_changed {
            cx.notify();
        }
    }

    /// Refreshes the resolved stage snapshot, animation progress, and STT/recording telemetry.
    pub fn sync_snapshot(
        &mut self,
        library: &Library,
        settings: &Settings,
        stt: &mut SttController,
        online_gen: u64,
    ) {
        let now = self.elapsed_now();
        self.app_theme = settings.theme;
        self.red_letters = settings.typo.red_letters;
        self.reduce_motion = settings.reduce_motion;
        self.presenter.set_online_gen(online_gen);
        self.presenter.expire_banners(now);
        let (t, moving) = self.presenter.tick_roll_anim(now, settings.reduce_motion);
        self.anim_t = t;
        self.animating = moving;

        let content = self.presenter.resolve_cached_gpui(library, &settings.translation);
        self.presenter.log_projected_verse_if_recording(&content, stt);
        self.stage_snapshot = Some(content);

        self.stt_listening = stt.is_active();
        self.stt_recording = stt.is_recording();
        self.stt_level = stt.level();
        self.recording_elapsed_secs = stt.recording_elapsed_secs();
        self.recording_parts = stt.recording_part_count();
        self.stt_status_label = match &stt.status {
            SttStatus::Idle => "Voice Mic Idle".into(),
            SttStatus::LoadingModel(m) => format!("Loading {}…", m.tier_label()),
            SttStatus::Listening { model, .. } => format!("Listening ({})", model.tier_label()),
            SttStatus::Error(err) => err.clone(),
        };
        if let Some(bp) = stt.batch_progress() {
            self.batch_summary = Some(bp.summary());
            self.batch_fraction = bp.fraction();
        } else {
            self.batch_summary = None;
            self.batch_fraction = 0.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;
    use std::sync::Arc;

    use bible_core::books::BookId;
    use gpui::{AppContext, TestAppContext, VisualTestContext};

    use super::*;
    use crate::gpui_ui::theme;
    use crate::presenter::{PendingJump, VoiceBanner};

    fn test_library() -> Library {
        let dir = std::env::temp_dir().join(format!(
            "hephzibah-presenter-gpui-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos()
        ));
        let _ = std::fs::create_dir_all(&dir);
        Library::open(&dir, Arc::new(|| {}))
    }

    #[test]
    fn stage_palette_resolves_all_five_stage_themes() {
        for st in StageTheme::ALL {
            let sp = StagePalette::resolve(st, Theme::Light);
            assert!(sp.bg.a > 0.9);
            assert!(sp.ink.a > 0.9);
        }
    }

    #[gpui::test]
    async fn projector_window_stays_in_lockstep_with_shared_presenter_model(cx: &mut TestAppContext) {
        let lib = test_library();
        let settings = Settings::default();
        let mut stt = SttController::default();

        let model = cx.update(|cx| {
            theme::register_fonts(cx).unwrap();
            let model = cx.new(|_| PresenterModel::new(Theme::Light));
            model.update(cx, |m, _| {
                m.presenter.enter_gpui(VerseRef::new(BookId(42), 3, 16), true, 0.0);
                m.sync_snapshot(&lib, &settings, &mut stt, 0);
            });
            model
        });
        let proj_win = cx
            .update(|cx| {
                let m = model.clone();
                cx.open_window(Default::default(), |_w, cx| {
                    cx.new(|cx| ProjectorWindow::new(m, Rc::new(|_, _| {}), cx))
                })
            })
            .await
            .unwrap();

        let projector = proj_win.root(cx).unwrap();
        let notifications = Rc::new(std::cell::Cell::new(0));
        let count = notifications.clone();
        let _subscription = cx.update(|cx| cx.observe(&projector, move |_, _| count.set(count.get() + 1)));
        let mut vcx = VisualTestContext::from_window(proj_win.into(), cx);
        vcx.run_until_parked();

        notifications.set(0);
        for _ in 0..10 {
            model.update(&mut vcx, |m, cx| m.refresh(&lib, &settings, &mut stt, 0, false, cx));
        }
        vcx.run_until_parked();
        assert_eq!(notifications.get(), 0);

        // Step next, toggle blackout, switch stage theme, and set a PendingJump voice banner.
        model.update(&mut vcx, |m, cx| {
            assert!(m.presenter.step_next(&lib, &settings.translation, 1.0));
            assert_eq!(m.presenter.verse, VerseRef::new(BookId(42), 3, 17));
            m.presenter.blackout = true;
            m.presenter.stage_theme = StageTheme::Sepia;
            m.presenter.voice_banner = VoiceBanner::PendingJump(PendingJump {
                vref: VerseRef::new(BookId::PSALMS, 23, 1),
                label: "Psalms 23:1".into(),
                reason: "Spoken reference",
                heard: "Psalm 23 verse 1".into(),
                translation: None,
            });
            m.refresh(&lib, &settings, &mut stt, 0, true, cx);
        });
        vcx.run_until_parked();

        assert_eq!(notifications.get(), 1);
        assert_eq!(model.read_with(&vcx, |m, _| m.presenter.verse), VerseRef::new(BookId(42), 3, 17));
        assert!(model.read_with(&vcx, |m, _| m.presenter.blackout));
        assert_eq!(model.read_with(&vcx, |m, _| m.presenter.stage_theme), StageTheme::Sepia);
        assert!(model.read_with(&vcx, |m, _| m.presenter.pending_jump().is_some()));

        // Reduce motion jumps animation progress straight to 1.0.
        let mut rm_settings = settings.clone();
        rm_settings.reduce_motion = true;
        model.update(&mut vcx, |m, cx| {
            m.presenter.blackout = false;
            m.presenter.step_prev(&lib, &rm_settings.translation, 2.0);
            m.sync_snapshot(&lib, &rm_settings, &mut stt, 0);
            cx.notify();
        });
        vcx.run_until_parked();
        assert_eq!(model.read_with(&vcx, |m, _| m.anim_t), 1.0);
        assert!(!model.read_with(&vcx, |m, _| m.animating));
    }
}
