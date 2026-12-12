//! Hex-inspired local Speech-to-Text subsystem (`cpal` + macOS CoreAudio Tap / Windows WASAPI
//! Loopback + `transcribe-rs` ONNX Parakeet/Moonshine + Silero/Energy VAD).
//!
//! Responsibilities are cleanly separated:
//! - `hardware`: runtime computer profiling & plain-English model recommendations
//! - `audio`: Mic / System Audio capture into 16 kHz STT + 48 kHz recorder sinks
//! - `engine`: non-blocking VAD ingest + ONNX inference + Bible vocabulary post-correction
//! - `models`: on-demand model download & cache management
//! - `recorder`: decoupled [`SessionRecorder`] for crash-safe WAV + transcript recording

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread::JoinHandle;

pub mod audio;
pub mod engine;
pub mod hardware;
#[cfg(target_os = "macos")]
pub mod macos_tap;
pub mod models;
pub mod recorder;

use crate::semantic::SemanticController;
use crate::sermon::{BatchProgress, SermonSummary};
use crate::stt::audio::{AudioCapture, AudioSourceMode};
use crate::stt::engine::{SttEvent, SttStatus};
use crate::stt::models::{DownloadEvent, SttModelId};
use crate::stt::recorder::SessionRecorder;

/// Active download progress snapshot for display in Settings and Presentation Mode.
#[derive(Debug, Clone)]
pub struct DownloadProgress {
    pub model: SttModelId,
    pub stage: String,
    pub bytes_done: u64,
    pub bytes_total: Option<u64>,
}

impl DownloadProgress {
    pub fn fraction(&self) -> Option<f32> {
        let total = self.bytes_total?;
        if total == 0 {
            return None;
        }
        Some((self.bytes_done as f64 / total as f64).clamp(0.0, 1.0) as f32)
    }

    pub fn summary(&self) -> String {
        let mb = self.bytes_done as f64 / 1_048_576.0;
        if let Some(total) = self.bytes_total.filter(|&t| t > 0) {
            let total_mb = total as f64 / 1_048_576.0;
            let pct = ((self.bytes_done as f64 / total as f64) * 100.0).clamp(0.0, 100.0);
            format!("{} ({mb:.0} / {total_mb:.0} MB · {pct:.0}%)", self.stage)
        } else if self.bytes_done > 0 {
            format!("{} ({mb:.1} MB)", self.stage)
        } else {
            self.stage.clone()
        }
    }
}

/// Clear single-owner state for the open OS audio capture stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum CaptureOwner {
    #[default]
    Idle,
    AudioTest,
    RecordingOnly,
    LiveStt,
}

/// Top-level local transcription controller; delegates session recording to [`SessionRecorder`].
pub struct SttController {
    capture: Option<AudioCapture>,
    capture_owner: CaptureOwner,
    /// Independent session recorder tapping the shared audio & transcript stream.
    pub session_recorder: SessionRecorder,
    stop_flag: Option<Arc<AtomicBool>>,
    worker: Option<JoinHandle<()>>,
    event_rx: Option<Receiver<SttEvent>>,
    rms_bits: Arc<AtomicU32>,
    pub status: SttStatus,
    /// Real-time VAD speech/silence telemetry updated from the audio ingest thread.
    pub vad_speaking: bool,
    pub vad_silence_ms: u32,
    download_rx: Option<Receiver<DownloadEvent>>,
    pub download: Option<DownloadProgress>,
    download_queue: VecDeque<SttModelId>,
    download_data_dir: Option<PathBuf>,
    download_wake: Option<Arc<dyn Fn() + Send + Sync>>,
    pub last_download_notice: Option<String>,
    /// Cached list of OS audio input devices (refreshed on demand).
    devices_cache: Option<Vec<String>>,
    /// Optional local ONNX semantic paraphrase engine.
    pub semantic: SemanticController,
}

impl Default for SttController {
    fn default() -> Self {
        Self {
            capture: None,
            capture_owner: CaptureOwner::Idle,
            session_recorder: SessionRecorder::default(),
            stop_flag: None,
            worker: None,
            event_rx: None,
            rms_bits: Arc::new(AtomicU32::new(0.0f32.to_bits())),
            status: SttStatus::Idle,
            vad_speaking: false,
            vad_silence_ms: 0,
            download_rx: None,
            download: None,
            download_queue: VecDeque::new(),
            download_data_dir: None,
            download_wake: None,
            last_download_notice: None,
            devices_cache: None,
            semantic: SemanticController::default(),
        }
    }
}

impl Drop for SttController {
    fn drop(&mut self) {
        self.session_recorder.cancel_batch();
        let _ = self.stop_recording();
        self.stop_all();
    }
}

impl SttController {
    pub fn is_active(&self) -> bool {
        matches!(self.status, SttStatus::LoadingModel(_) | SttStatus::Listening { .. })
    }

    pub fn is_recording(&self) -> bool {
        self.session_recorder.is_recording()
    }

    pub fn active_recording_dir(&self) -> Option<&Path> {
        self.session_recorder.active_dir()
    }

    pub fn active_batch_dir(&self) -> Option<&Path> {
        self.session_recorder.active_batch_dir()
    }

    pub fn active_source_mode(&self) -> Option<AudioSourceMode> {
        self.capture.as_ref().map(|c| c.source_mode)
    }

    pub fn needs_background_poll(&self) -> bool {
        self.is_recording()
            || self.is_active()
            || self.session_recorder.batch_progress().is_some()
            || self.has_pending_downloads()
            || self.semantic.is_busy()
            || self.is_testing_audio()
    }

    pub fn recording_elapsed_secs(&self) -> f64 {
        self.session_recorder.elapsed_secs()
    }

    pub fn recording_part_count(&self) -> u32 {
        self.session_recorder.part_count()
    }

    pub fn batch_progress(&self) -> Option<&BatchProgress> {
        self.session_recorder.batch_progress()
    }

    pub fn cancel_batch(&mut self) {
        self.session_recorder.cancel_batch();
    }

    pub fn is_testing_audio(&self) -> bool {
        self.capture_owner == CaptureOwner::AudioTest && self.capture.is_some()
    }

    pub fn start_audio_test(&mut self, source_mode: AudioSourceMode, preferred_device: Option<&str>) {
        if self.is_active() || self.is_recording() {
            return;
        }
        self.stop_audio_test();
        self.rms_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
        match AudioCapture::start(
            source_mode,
            preferred_device,
            None,
            self.session_recorder.sink.clone(),
            self.rms_bits.clone(),
        ) {
            Ok(c) => {
                self.capture = Some(c);
                self.capture_owner = CaptureOwner::AudioTest;
                if matches!(self.status, SttStatus::Error(_)) {
                    self.status = SttStatus::Idle;
                }
            }
            Err(e) => {
                self.status = SttStatus::Error(format!("Audio check failed: {e}"));
            }
        }
    }

    pub fn stop_audio_test(&mut self) {
        if self.capture_owner == CaptureOwner::AudioTest {
            self.capture = None;
            self.capture_owner = CaptureOwner::Idle;
            self.rms_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
        }
    }

    pub fn level(&self) -> f32 {
        if !self.is_active() && !self.is_recording() && !self.is_testing_audio() {
            return 0.0;
        }
        f32::from_bits(self.rms_bits.load(Ordering::Relaxed)).clamp(0.0, 1.0)
    }

    pub fn input_devices(&mut self) -> &[String] {
        self.devices_cache.get_or_insert_with(audio::list_input_devices)
    }

    pub fn refresh_devices(&mut self) {
        self.devices_cache = Some(audio::list_input_devices());
    }

    pub fn recent_sermons(&mut self, data_dir: &Path) -> &[SermonSummary] {
        self.session_recorder.recent_sermons(data_dir)
    }

    pub fn sermon_count(&mut self, data_dir: &Path) -> usize {
        self.session_recorder.recent_sermons(data_dir).len()
    }

    pub fn refresh_sermons(&mut self) {
        self.session_recorder.refresh_sermons();
    }

    pub fn is_downloading(&self, model: SttModelId) -> bool {
        self.download.as_ref().is_some_and(|d| d.model == model)
    }

    pub fn is_queued(&self, model: SttModelId) -> bool {
        self.download_queue.contains(&model)
    }

    pub fn has_pending_downloads(&self) -> bool {
        self.download.is_some() || !self.download_queue.is_empty()
    }

    /// Starts live audio capture + local ONNX transcription while keeping any active recording alive.
    pub fn start(
        &mut self,
        data_dir: &Path,
        preferred_model: SttModelId,
        source_mode: AudioSourceMode,
        preferred_device: Option<&str>,
        wake: impl Fn() + Send + 'static,
    ) {
        self.stop_audio_test();

        let Some(model) = models::first_installed(data_dir, preferred_model) else {
            self.stop_stt_worker();
            if self.is_recording() && self.capture.is_some() {
                self.capture_owner = CaptureOwner::RecordingOnly;
            } else {
                self.capture = None;
                self.capture_owner = CaptureOwner::Idle;
            }
            let hw = hardware::recommendation();
            self.status = SttStatus::Error(format!(
                "No speech model installed yet — download {} (~{} MB, recommended for your {}) to start listening.",
                hw.model.tier_label(),
                hw.model.approx_size_mb(),
                hw.computer_summary
            ));
            return;
        };

        let prev_mode = self.capture.as_ref().map(|c| c.source_mode);
        self.stop_stt_worker();
        self.capture = None;
        self.capture_owner = CaptureOwner::Idle;

        let (audio_tx, audio_rx) = mpsc::sync_channel::<Vec<f32>>(256);
        self.rms_bits.store(0.0f32.to_bits(), Ordering::Relaxed);

        let capture = match AudioCapture::start(
            source_mode,
            preferred_device,
            Some(audio_tx),
            self.session_recorder.sink.clone(),
            self.rms_bits.clone(),
        ) {
            Ok(c) => c,
            Err(e) => {
                self.status = SttStatus::Error(format!("Audio error: {e}"));
                if self.is_recording() {
                    let restored = prev_mode.and_then(|fallback_mode| {
                        AudioCapture::start(
                            fallback_mode,
                            preferred_device,
                            None,
                            self.session_recorder.sink.clone(),
                            self.rms_bits.clone(),
                        )
                        .ok()
                    });
                    if let Some(c) = restored {
                        self.capture = Some(c);
                        self.capture_owner = CaptureOwner::RecordingOnly;
                        self.session_recorder.last_notice = Some(format!(
                            "Could not switch to {}; recording continues on {}.",
                            source_mode.short_label(),
                            prev_mode.unwrap_or(source_mode).short_label()
                        ));
                    } else {
                        let _ = self.stop_recording();
                        self.session_recorder.last_notice = Some(format!("Recording stopped — audio error: {e}"));
                    }
                }
                return;
            }
        };
        let device_name = capture.device_name.clone();

        let (event_tx, event_rx) = mpsc::channel();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let worker = engine::spawn_worker(
            data_dir.to_path_buf(),
            model,
            device_name,
            audio_rx,
            event_tx,
            stop_flag.clone(),
            wake,
        );

        self.capture = Some(capture);
        self.capture_owner = CaptureOwner::LiveStt;
        self.stop_flag = Some(stop_flag);
        self.worker = Some(worker);
        self.event_rx = Some(event_rx);
        self.status = SttStatus::LoadingModel(model);
    }

    pub fn start_recording(
        &mut self,
        data_dir: &Path,
        preferred_model: SttModelId,
        source_mode: AudioSourceMode,
        preferred_device: Option<&str>,
        wake: impl Fn() + Send + 'static,
    ) {
        if self.is_recording() {
            return;
        }
        self.stop_audio_test();
        if self.session_recorder.start_session(data_dir).is_err() {
            return;
        }
        if self.capture.is_none() {
            if models::first_installed(data_dir, preferred_model).is_some() {
                self.start(data_dir, preferred_model, source_mode, preferred_device, wake);
                if self.capture.is_none() && self.is_recording() {
                    let _ = self.stop_recording();
                }
            } else {
                match AudioCapture::start(
                    source_mode,
                    preferred_device,
                    None,
                    self.session_recorder.sink.clone(),
                    self.rms_bits.clone(),
                ) {
                    Ok(c) => {
                        self.capture = Some(c);
                        self.capture_owner = CaptureOwner::RecordingOnly;
                    }
                    Err(e) => {
                        let _ = self.stop_recording();
                        self.status = SttStatus::Error(format!("Audio error: {e}"));
                        self.session_recorder.last_notice = Some(format!("Recording audio error: {e}"));
                    }
                }
            }
        }
    }

    pub fn switch_recording_source(&mut self, source_mode: AudioSourceMode, preferred_device: Option<&str>) {
        if !self.is_recording() || self.capture_owner != CaptureOwner::RecordingOnly {
            return;
        }
        let prev_mode = self.capture.as_ref().map(|c| c.source_mode);
        self.capture = None;
        match AudioCapture::start(
            source_mode,
            preferred_device,
            None,
            self.session_recorder.sink.clone(),
            self.rms_bits.clone(),
        ) {
            Ok(c) => {
                self.capture = Some(c);
                self.capture_owner = CaptureOwner::RecordingOnly;
                self.session_recorder.last_notice =
                    Some(format!("Switched recording input to {}.", source_mode.short_label()));
            }
            Err(e) => {
                self.status = SttStatus::Error(format!("Audio error: {e}"));
                if let Some(prev) = prev_mode
                    && let Ok(c) = AudioCapture::start(
                        prev,
                        preferred_device,
                        None,
                        self.session_recorder.sink.clone(),
                        self.rms_bits.clone(),
                    )
                {
                    self.capture = Some(c);
                    self.capture_owner = CaptureOwner::RecordingOnly;
                    return;
                }
                let _ = self.stop_recording();
                self.session_recorder.last_notice = Some(format!("Recording stopped — audio error: {e}"));
            }
        }
    }

    pub fn stop_recording(&mut self) -> Option<SermonSummary> {
        let summary = self.session_recorder.stop_session()?;
        if self.capture_owner == CaptureOwner::RecordingOnly {
            self.capture = None;
            self.capture_owner = CaptureOwner::Idle;
            self.rms_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
        }
        Some(summary)
    }

    pub fn stop_recording_with_handoff(
        &mut self,
        data_dir: &Path,
        preferred_model: SttModelId,
        auto_clean: bool,
        wake: impl Fn() + Send + 'static,
    ) -> Option<SermonSummary> {
        let summary = self.stop_recording()?;
        if summary.part_count > 0 {
            if auto_clean
                && self.session_recorder.batch_progress().is_none()
                && models::first_installed(data_dir, preferred_model).is_some()
            {
                self.session_recorder.pending_clean_prompt = None;
                self.start_staged_transcription(
                    data_dir.to_path_buf(),
                    summary.dir.clone(),
                    preferred_model,
                    wake,
                );
            } else {
                self.session_recorder.pending_clean_prompt = Some(summary.dir.clone());
            }
        }
        Some(summary)
    }

    pub fn record_projected_verse(&mut self, reference: &str, translation: &str, text: &str) {
        self.session_recorder.log_verse(reference, translation, text);
    }

    pub fn start_staged_transcription(
        &mut self,
        data_dir: PathBuf,
        sermon_dir: PathBuf,
        preferred_model: SttModelId,
        wake: impl Fn() + Send + 'static,
    ) {
        self.session_recorder.start_batch(data_dir, sermon_dir, preferred_model, wake);
    }

    fn stop_stt_worker(&mut self) {
        if let Some(flag) = self.stop_flag.take() {
            flag.store(true, Ordering::Relaxed);
        }
        self.worker = None;
        self.event_rx = None;
        self.vad_speaking = false;
        self.vad_silence_ms = 0;
        if matches!(self.status, SttStatus::LoadingModel(_) | SttStatus::Listening { .. }) {
            self.status = SttStatus::Idle;
        }
    }

    /// Stops live speech transcription while keeping any active recording stream uninterrupted.
    pub fn stop(&mut self) {
        self.stop_stt_worker();
        if self.capture_owner == CaptureOwner::AudioTest {
            self.capture_owner = CaptureOwner::Idle;
        }
        if self.is_recording() && self.capture.is_some() {
            self.capture_owner = CaptureOwner::RecordingOnly;
        } else {
            self.capture = None;
            self.capture_owner = CaptureOwner::Idle;
            self.rms_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
        }
    }

    fn stop_all(&mut self) {
        self.stop_stt_worker();
        self.capture = None;
        self.capture_owner = CaptureOwner::Idle;
        self.rms_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
    }

    pub fn start_download(
        &mut self,
        data_dir: PathBuf,
        model: SttModelId,
        wake: impl Fn() + Send + Sync + 'static,
    ) {
        self.enqueue_downloads(data_dir, &[model], Arc::new(wake));
    }

    pub fn enqueue_downloads(
        &mut self,
        data_dir: PathBuf,
        models_to_get: &[SttModelId],
        wake: Arc<dyn Fn() + Send + Sync>,
    ) {
        self.download_data_dir = Some(data_dir.clone());
        self.download_wake = Some(wake);
        for &m in models_to_get {
            if models::is_installed(&data_dir, m) || self.is_downloading(m) || self.is_queued(m) {
                continue;
            }
            self.download_queue.push_back(m);
        }
        self.kick_next_download();
    }

    fn kick_next_download(&mut self) {
        if self.download.is_some() {
            return;
        }
        let Some(model) = self.download_queue.pop_front() else {
            return;
        };
        let Some(data_dir) = self.download_data_dir.clone() else {
            return;
        };
        let wake = self.download_wake.clone();
        let (tx, rx) = mpsc::channel();
        self.download_rx = Some(rx);
        self.download = Some(DownloadProgress {
            model,
            stage: format!("Starting {} download…", model.short_label()),
            bytes_done: 0,
            bytes_total: None,
        });
        self.last_download_notice = None;
        models::spawn_download(data_dir, model, tx, move || {
            if let Some(w) = &wake {
                w();
            }
        });
    }

    /// Polls background STT transcripts/VAD, model downloads, semantic index, and batch jobs.
    pub fn poll(&mut self) -> Vec<(String, bool)> {
        let mut transcripts = Vec::new();
        let mut disconnect_stt = false;
        if let Some(rx) = &self.event_rx {
            loop {
                match rx.try_recv() {
                    Ok(SttEvent::Status(s)) => {
                        if matches!(s, SttStatus::Error(_)) {
                            if self.is_recording() && self.capture.is_some() {
                                self.capture_owner = CaptureOwner::RecordingOnly;
                            } else {
                                self.capture = None;
                                self.capture_owner = CaptureOwner::Idle;
                            }
                        }
                        self.status = s;
                    }
                    Ok(SttEvent::Transcript { text, is_final }) => {
                        if is_final {
                            self.session_recorder.log_transcript(&text);
                        }
                        transcripts.push((text, is_final));
                    }
                    Ok(SttEvent::Vad { speaking, silence_ms }) => {
                        self.vad_speaking = speaking;
                        self.vad_silence_ms = silence_ms;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnect_stt = true;
                        break;
                    }
                }
            }
        }
        if disconnect_stt {
            self.event_rx = None;
            if self.is_recording() && self.capture.is_some() {
                self.capture_owner = CaptureOwner::RecordingOnly;
            } else {
                self.capture = None;
                self.capture_owner = CaptureOwner::Idle;
            }
            if matches!(self.status, SttStatus::LoadingModel(_) | SttStatus::Listening { .. }) {
                self.status = SttStatus::Idle;
            }
        }

        self.semantic.poll();
        self.session_recorder.poll_batch();

        let mut finish_dl = false;
        if let Some(rx) = &self.download_rx {
            loop {
                match rx.try_recv() {
                    Ok(DownloadEvent::Progress { model, stage, bytes_done, bytes_total }) => {
                        self.download = Some(DownloadProgress { model, stage, bytes_done, bytes_total });
                    }
                    Ok(DownloadEvent::Finished { model, result }) => {
                        self.download = None;
                        finish_dl = true;
                        if let Some(dir) = &self.download_data_dir {
                            models::invalidate_install_cache(dir, Some(model));
                        }
                        match result {
                            Ok(()) => {
                                self.last_download_notice = Some(format!(
                                    "{} is installed and ready for offline speech tracking.",
                                    model.label()
                                ));
                                if matches!(self.status, SttStatus::Error(_)) {
                                    self.status = SttStatus::Idle;
                                }
                            }
                            Err(err) => {
                                self.last_download_notice = Some(format!("Download failed: {err}"));
                            }
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.download = None;
                        finish_dl = true;
                        break;
                    }
                }
            }
        }
        if finish_dl {
            self.download_rx = None;
            self.kick_next_download();
        }

        transcripts
    }
}

/// Opens the OS Microphone or Screen & System Audio Recording privacy settings pane.
pub fn open_os_audio_privacy_settings(source_mode: AudioSourceMode, error_msg: &str) {
    let lower = error_msg.to_lowercase();
    let wants_screen_audio = (source_mode != AudioSourceMode::Microphone
        || lower.contains("screen")
        || lower.contains("system audio")
        || lower.contains("tap")
        || lower.contains("loopback"))
        && !lower.contains("microphone");

    #[cfg(target_os = "macos")]
    {
        let url = if wants_screen_audio {
            "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
        } else {
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone"
        };
        crate::app::open_url(url);
    }
    #[cfg(windows)]
    {
        let _ = wants_screen_audio;
        crate::app::open_url("ms-settings:privacy-microphone");
    }
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    {
        let _ = wants_screen_audio;
        let _ = std::process::Command::new("gnome-control-center").arg("sound").spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_preserves_active_recorder_without_ending_session() {
        let dir = std::env::temp_dir().join(format!("bible-rs-stt-stop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut ctrl = SttController::default();
        ctrl.session_recorder.start_session(&dir).expect("start recorder");
        let rec_dir = ctrl.active_recording_dir().expect("active dir").to_path_buf();
        ctrl.status = SttStatus::Listening {
            model: SttModelId::default(),
            device: "Test Mic".into(),
            using_silero: false,
        };

        // Pausing live STT must leave the active sermon recorder intact.
        ctrl.stop();
        assert!(ctrl.is_recording(), "SttController::stop() must not terminate active recording");
        assert_eq!(ctrl.active_recording_dir(), Some(rec_dir.as_path()));
        assert_eq!(ctrl.status, SttStatus::Idle);

        // Explicitly stopping recording flushes and clears active_recording_dir.
        let summary = ctrl.stop_recording().expect("summary");
        assert!(!ctrl.is_recording());
        assert_eq!(summary.dir, rec_dir);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
