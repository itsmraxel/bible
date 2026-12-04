//! Local Speech-to-Text & Sermon Recording subsystem (`cpal` + native macOS CoreAudio Tap /
//! Windows WASAPI Loopback + `transcribe-rs` ONNX Parakeet/Moonshine + Silero/Energy VAD +
//! crash-safe 6-hour-capable Sermon Recorder & Staged Chunked Transcriber).
//!
//! Coordinates studio-clean audio capture (Microphone, System Audio, or Call Mix), background
//! model loading/inference, live multi-part WAV sermon recording, staged offline transcription,
//! and on-demand multi-model downloads while keeping the UI thread 100% non-blocking.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

pub mod audio;
pub mod engine;
#[cfg(target_os = "macos")]
pub mod macos_tap;
pub mod models;

use crate::semantic::SemanticController;
use crate::sermon::{self, BatchProgress, BatchTranscriber, SermonRecorder, SermonSummary};
use crate::stt::audio::{AudioCapture, AudioSourceMode, RecorderSink};
use crate::stt::engine::{SttEvent, SttStatus};
use crate::stt::models::{DownloadEvent, SttModelId};

/// Active download progress snapshot for display in Onboarding, Settings, and Operator Console.
#[derive(Debug, Clone)]
pub struct DownloadProgress {
    pub model: SttModelId,
    pub stage: String,
    pub bytes_done: u64,
    pub bytes_total: Option<u64>,
}

impl DownloadProgress {
    pub fn fraction(&self) -> Option<f32> {
        let total = self.bytes_total.filter(|&t| t > 0)?;
        Some((self.bytes_done as f32 / total as f32).clamp(0.0, 1.0))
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

/// Top-level controller owned by the application and shared between Onboarding, Presentation Mode,
/// Sermons Library, and Settings.
pub struct SttController {
    capture: Option<AudioCapture>,
    /// True if `capture` is currently kept alive solely for sermon recording (no live STT worker).
    capture_only_for_recording: bool,
    /// True if `capture` was started solely for Settings pre-flight audio level testing.
    capture_only_for_test: bool,
    recorder_sink: RecorderSink,
    recorder: Option<SermonRecorder>,
    batch: Option<BatchTranscriber>,
    pub last_sermon_notice: Option<String>,
    pub last_recorded_dir: Option<PathBuf>,
    /// Set after stopping a recording when auto-clean transcription isn't enabled, prompting the
    /// user with a 1-click "Run Clean Transcript" banner.
    pub pending_clean_prompt: Option<PathBuf>,
    recent_sermons_cache: Option<Vec<SermonSummary>>,
    stop_flag: Option<Arc<AtomicBool>>,
    worker: Option<JoinHandle<()>>,
    event_rx: Option<Receiver<SttEvent>>,
    rms_bits: Arc<AtomicU32>,
    pub status: SttStatus,
    download_rx: Option<Receiver<DownloadEvent>>,
    pub download: Option<DownloadProgress>,
    download_queue: VecDeque<SttModelId>,
    download_data_dir: Option<PathBuf>,
    download_wake: Option<Arc<dyn Fn() + Send + Sync>>,
    pub last_download_notice: Option<String>,
    /// Cached list of OS audio input devices (refreshed on demand so we don't query CoreAudio every frame).
    devices_cache: Option<Vec<String>>,
    /// Optional local ONNX semantic paraphrase engine (`all-MiniLM-L6-v2` INT8 + verse vector index).
    pub semantic: SemanticController,
}

impl Default for SttController {
    fn default() -> Self {
        Self {
            capture: None,
            capture_only_for_recording: false,
            capture_only_for_test: false,
            recorder_sink: Arc::new(Mutex::new(None)),
            recorder: None,
            batch: None,
            last_sermon_notice: None,
            last_recorded_dir: None,
            pending_clean_prompt: None,
            recent_sermons_cache: None,
            stop_flag: None,
            worker: None,
            event_rx: None,
            rms_bits: Arc::new(AtomicU32::new(0.0f32.to_bits())),
            status: SttStatus::Idle,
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
        if let Some(b) = &self.batch {
            b.cancel();
        }
        let _ = self.stop_recording();
        self.stop_all();
    }
}

impl SttController {
    /// Returns true while loading a model or actively capturing/transcribing audio.
    pub fn is_active(&self) -> bool {
        matches!(self.status, SttStatus::LoadingModel(_) | SttStatus::Listening { .. })
    }

    /// Returns true while actively recording a sermon WAV + transcript session.
    pub fn is_recording(&self) -> bool {
        self.recorder.is_some()
    }

    /// Directory of the currently active sermon recording, if any.
    pub fn active_recording_dir(&self) -> Option<&Path> {
        self.recorder.as_ref().map(|r| r.session_dir())
    }

    /// Directory of the currently running staged transcription batch job, if any.
    pub fn active_batch_dir(&self) -> Option<&Path> {
        self.batch.as_ref().map(|b| b.progress.sermon_dir.as_path())
    }

    /// The active audio capture source mode, if any capture stream is open.
    pub fn active_source_mode(&self) -> Option<AudioSourceMode> {
        self.capture.as_ref().map(|c| c.source_mode)
    }

    /// True if any background STT, recording, staged batch, model download, semantic indexing,
    /// or audio level test work requires periodic UI polling outside Presentation Mode.
    pub fn needs_background_poll(&self) -> bool {
        self.is_recording()
            || self.is_active()
            || self.batch.is_some()
            || self.has_pending_downloads()
            || self.semantic.is_busy()
            || self.is_testing_audio()
    }

    /// Elapsed recorded duration in seconds (0.0 when not recording).
    pub fn recording_elapsed_secs(&self) -> f64 {
        self.recorder.as_ref().map(|r| r.elapsed_secs()).unwrap_or(0.0)
    }

    /// Number of 2-hour WAV parts created so far during the active recording.
    pub fn recording_part_count(&self) -> u32 {
        self.recorder.as_ref().map(|r| r.part_count()).unwrap_or(0)
    }

    /// Returns live progress if an offline staged batch transcription is running.
    pub fn batch_progress(&self) -> Option<&BatchProgress> {
        self.batch.as_ref().map(|b| &b.progress)
    }

    /// Cancels an in-flight staged batch transcription job, if any.
    pub fn cancel_batch(&mut self) {
        if let Some(b) = &self.batch {
            b.cancel();
        }
    }

    /// True while Settings pre-flight mic / system-audio level check is running.
    pub fn is_testing_audio(&self) -> bool {
        self.capture_only_for_test && self.capture.is_some()
    }

    /// Starts a lightweight pre-flight audio level check (no ONNX model needed) so users can
    /// verify microphone or system-audio permissions & input levels in Settings before a service.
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
            self.recorder_sink.clone(),
            self.rms_bits.clone(),
        ) {
            Ok(c) => {
                self.capture = Some(c);
                self.capture_only_for_test = true;
                if matches!(self.status, SttStatus::Error(_)) {
                    self.status = SttStatus::Idle;
                }
            }
            Err(e) => {
                self.status = SttStatus::Error(format!("Audio check failed: {e}"));
            }
        }
    }

    /// Stops the pre-flight Settings audio level test stream (leaves live STT/recording untouched).
    pub fn stop_audio_test(&mut self) {
        if self.capture_only_for_test {
            self.capture = None;
            self.capture_only_for_test = false;
            self.rms_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
        }
    }

    /// Smoothed live audio RMS amplitude in `[0.0, 1.0]`.
    pub fn level(&self) -> f32 {
        if !self.is_active() && !self.is_recording() && !self.capture_only_for_test {
            return 0.0;
        }
        f32::from_bits(self.rms_bits.load(Ordering::Relaxed)).clamp(0.0, 1.0)
    }

    /// Returns the cached list of OS input devices, querying the OS on first call.
    pub fn input_devices(&mut self) -> &[String] {
        self.devices_cache.get_or_insert_with(audio::list_input_devices)
    }

    /// Forces a refresh of OS audio input devices.
    pub fn refresh_devices(&mut self) {
        self.devices_cache = Some(audio::list_input_devices());
    }

    /// Returns cached saved sermon sessions (newest first, up to 50).
    pub fn recent_sermons(&mut self, data_dir: &Path) -> &[SermonSummary] {
        self.recent_sermons_cache.get_or_insert_with(|| sermon::list_recent_sermons(data_dir, 50))
    }

    /// Number of saved sermons in `<data_dir>/sermons/` (cached).
    pub fn sermon_count(&mut self, data_dir: &Path) -> usize {
        self.recent_sermons(data_dir).len()
    }

    /// Invalidates the recent sermons cache so it reloads on next draw.
    pub fn refresh_sermons(&mut self) {
        self.recent_sermons_cache = None;
    }

    /// Returns true if `model` is currently downloading.
    pub fn is_downloading(&self, model: SttModelId) -> bool {
        self.download.as_ref().is_some_and(|d| d.model == model)
    }

    /// Returns true if `model` is waiting in the download queue.
    pub fn is_queued(&self, model: SttModelId) -> bool {
        self.download_queue.contains(&model)
    }

    /// Returns true if any download is running or queued.
    pub fn has_pending_downloads(&self) -> bool {
        self.download.is_some() || !self.download_queue.is_empty()
    }

    /// Starts live audio capture + local ONNX transcription using `source_mode`.
    ///
    /// If a sermon recording is already running, it seamlessly stays attached to the new capture
    /// stream without dropping the recording session. If opening the new audio capture fails while
    /// a recording is active, the previous capture (or fallback recording-only capture) is preserved
    /// or recording is stopped cleanly so the UI never displays a dead `• REC` badge.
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
            // Tear down any prior STT worker so a missing-model error never leaves an old
            // transcription worker running behind `SttStatus::Error`. Preserve audio capture if
            // a sermon recording is currently active.
            self.stop_stt_worker();
            if self.is_recording() {
                self.capture_only_for_recording = self.capture.is_some();
            } else {
                self.capture = None;
                self.capture_only_for_recording = false;
            }
            self.status = SttStatus::Error(format!(
                "No speech model installed yet — download {} (~{} MB) to start listening.",
                preferred_model.short_label(),
                preferred_model.approx_size_mb()
            ));
            return;
        };

        // Remember prior source in case re-opening capture for the new mode fails mid-recording.
        let prev_mode = self.capture.as_ref().map(|c| c.source_mode);
        self.stop_stt_worker();
        self.capture = None;
        self.capture_only_for_recording = false;

        let (audio_tx, audio_rx) = mpsc::sync_channel::<Vec<f32>>(256);
        self.rms_bits.store(0.0f32.to_bits(), Ordering::Relaxed);

        let capture = match AudioCapture::start(
            source_mode,
            preferred_device,
            Some(audio_tx),
            self.recorder_sink.clone(),
            self.rms_bits.clone(),
        ) {
            Ok(c) => c,
            Err(e) => {
                self.status = SttStatus::Error(format!("Audio error: {e}"));
                // If a recording was active, try to keep it fed on its previous source; if that
                // also fails, stop the recording cleanly rather than leaving a silent dead REC.
                if self.is_recording() {
                    let restored = prev_mode.and_then(|fallback_mode| {
                        AudioCapture::start(
                            fallback_mode,
                            preferred_device,
                            None,
                            self.recorder_sink.clone(),
                            self.rms_bits.clone(),
                        )
                        .ok()
                    });
                    if let Some(c) = restored {
                        self.capture = Some(c);
                        self.capture_only_for_recording = true;
                        self.last_sermon_notice = Some(format!(
                            "Could not switch to {}; recording continues on {}.",
                            source_mode.short_label(),
                            prev_mode.unwrap_or(source_mode).short_label()
                        ));
                    } else {
                        let _ = self.stop_recording();
                        self.last_sermon_notice = Some(format!("Recording stopped — audio error: {e}"));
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
        self.capture_only_for_recording = false;
        self.stop_flag = Some(stop_flag);
        self.worker = Some(worker);
        self.event_rx = Some(event_rx);
        self.status = SttStatus::LoadingModel(model);
    }

    /// Starts crash-safe multi-part Sermon WAV recording + live event logging.
    ///
    /// - If live STT is already running, attaches instantaneously to the existing clean 48 kHz stream.
    /// - Otherwise starts audio capture in `source_mode` (and also starts live STT automatically if
    ///   a local speech model is installed; if not, records clean audio ready for later transcription!).
    pub fn start_recording(
        &mut self,
        data_dir: &Path,
        preferred_model: SttModelId,
        source_mode: AudioSourceMode,
        preferred_device: Option<&str>,
        wake: impl Fn() + Send + 'static,
    ) {
        if self.recorder.is_some() {
            return;
        }
        self.stop_audio_test();
        self.pending_clean_prompt = None;
        match SermonRecorder::start(data_dir, &self.recorder_sink) {
            Ok(rec) => {
                let dir_name = rec
                    .session_dir()
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "sermon".into());
                self.recorder = Some(rec);
                self.last_sermon_notice =
                    Some(format!("Recording {} ({})…", dir_name, source_mode.short_label()));
            }
            Err(e) => {
                self.last_sermon_notice = Some(format!("Could not start recording: {e}"));
                return;
            }
        }

        // Ensure an audio capture stream is actually feeding `recorder_sink`.
        if self.capture.is_none() {
            if models::first_installed(data_dir, preferred_model).is_some() {
                self.start(data_dir, preferred_model, source_mode, preferred_device, wake);
                // If starting audio capture failed, ensure we don't leave a silent zombie recorder.
                if self.capture.is_none() && self.recorder.is_some() {
                    let _ = self.stop_recording();
                }
            } else {
                // No STT model installed yet: capture pure 48 kHz studio-clean audio directly!
                match AudioCapture::start(
                    source_mode,
                    preferred_device,
                    None,
                    self.recorder_sink.clone(),
                    self.rms_bits.clone(),
                ) {
                    Ok(c) => {
                        self.capture = Some(c);
                        self.capture_only_for_recording = true;
                    }
                    Err(e) => {
                        let _ = self.stop_recording();
                        self.status = SttStatus::Error(format!("Audio error: {e}"));
                        self.last_sermon_notice = Some(format!("Recording audio error: {e}"));
                    }
                }
            }
        }
    }

    /// Switches audio source while a recording-only stream (no live STT) is active.
    pub fn switch_recording_source(&mut self, source_mode: AudioSourceMode, preferred_device: Option<&str>) {
        if !self.is_recording() || !self.capture_only_for_recording {
            return;
        }
        let prev_mode = self.capture.as_ref().map(|c| c.source_mode);
        self.capture = None;
        match AudioCapture::start(
            source_mode,
            preferred_device,
            None,
            self.recorder_sink.clone(),
            self.rms_bits.clone(),
        ) {
            Ok(c) => {
                self.capture = Some(c);
                self.capture_only_for_recording = true;
                self.last_sermon_notice =
                    Some(format!("Switched recording input to {}.", source_mode.short_label()));
            }
            Err(e) => {
                self.status = SttStatus::Error(format!("Audio error: {e}"));
                if let Some(prev) = prev_mode
                    && let Ok(c) = AudioCapture::start(
                        prev,
                        preferred_device,
                        None,
                        self.recorder_sink.clone(),
                        self.rms_bits.clone(),
                    )
                {
                    self.capture = Some(c);
                    self.capture_only_for_recording = true;
                    return;
                }
                let _ = self.stop_recording();
                self.last_sermon_notice = Some(format!("Recording stopped — audio error: {e}"));
            }
        }
    }

    /// Stops the active Sermon recording, flushes WAV headers, and exports `.md`, `.txt`, and `.srt`.
    pub fn stop_recording(&mut self) -> Option<SermonSummary> {
        let rec = self.recorder.take()?;
        let res = rec.stop(&self.recorder_sink);
        if self.capture_only_for_recording {
            self.capture = None;
            self.capture_only_for_recording = false;
            self.rms_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
        }
        self.recent_sermons_cache = None;
        match res {
            Ok(summary) => {
                self.last_recorded_dir = Some(summary.dir.clone());
                self.last_sermon_notice = Some(format!(
                    "Saved {} ({} · {} WAV part{}) + .md / .txt / .srt",
                    summary.title,
                    sermon::format_hms(summary.duration_secs),
                    summary.part_count.max(1),
                    if summary.part_count == 1 { "" } else { "s" }
                ));
                Some(summary)
            }
            Err(e) => {
                self.last_sermon_notice = Some(format!("Error saving recording: {e}"));
                None
            }
        }
    }

    /// Stops the active recording and hands off smoothly to staged clean transcription:
    /// - When `auto_clean` is enabled and a local model is installed, launches staged transcription immediately.
    /// - Otherwise sets `pending_clean_prompt` so the UI offers a 1-click "Run Clean Transcript" action.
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
                && self.batch.is_none()
                && models::first_installed(data_dir, preferred_model).is_some()
            {
                self.pending_clean_prompt = None;
                self.start_staged_transcription(
                    data_dir.to_path_buf(),
                    summary.dir.clone(),
                    preferred_model,
                    wake,
                );
            } else {
                self.pending_clean_prompt = Some(summary.dir.clone());
            }
        }
        Some(summary)
    }

    /// Logs a projected Bible verse into the currently active sermon recording (if recording).
    pub fn record_projected_verse(&mut self, reference: &str, translation: &str, text: &str) {
        if let Some(rec) = self.recorder.as_mut() {
            rec.log_verse(reference, translation, text);
        }
    }

    /// Starts staged chunked offline transcription over a saved sermon folder (handles 6+ hours
    /// in constant memory, exporting polished `transcript-clean.md/.txt/.srt`).
    pub fn start_staged_transcription(
        &mut self,
        data_dir: PathBuf,
        sermon_dir: PathBuf,
        preferred_model: SttModelId,
        wake: impl Fn() + Send + 'static,
    ) {
        if self.batch.is_some() {
            self.last_sermon_notice = Some("A staged transcription is already running.".into());
            return;
        }
        if self.pending_clean_prompt.as_ref() == Some(&sermon_dir) {
            self.pending_clean_prompt = None;
        }
        match BatchTranscriber::spawn(data_dir, sermon_dir, preferred_model, wake) {
            Ok(job) => {
                self.last_sermon_notice =
                    Some(format!("Started clean staged transcription for {}…", job.progress.sermon_name));
                self.batch = Some(job);
            }
            Err(e) => {
                self.last_sermon_notice = Some(format!("Staged transcription error: {e}"));
            }
        }
    }

    fn stop_stt_worker(&mut self) {
        if let Some(flag) = self.stop_flag.take() {
            flag.store(true, Ordering::Relaxed);
        }
        self.worker = None;
        self.event_rx = None;
        if matches!(self.status, SttStatus::LoadingModel(_) | SttStatus::Listening { .. }) {
            self.status = SttStatus::Idle;
        }
    }

    /// Stops live speech transcription. If a sermon recording is currently active, keeps the
    /// underlying 48 kHz audio capture alive in recording-only mode so WAV recording is never
    /// silently interrupted when pausing live STT (`L`).
    pub fn stop(&mut self) {
        self.stop_stt_worker();
        self.capture_only_for_test = false;
        if self.is_recording() {
            if self.capture.is_some() {
                self.capture_only_for_recording = true;
            }
        } else {
            self.capture = None;
            self.capture_only_for_recording = false;
            self.rms_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
        }
    }

    /// Tears down live STT and any open audio capture unconditionally (used on drop/shutdown).
    fn stop_all(&mut self) {
        self.stop_stt_worker();
        self.capture = None;
        self.capture_only_for_recording = false;
        self.capture_only_for_test = false;
        self.rms_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
    }

    /// Begins an asynchronous download of `model` (or enqueues it if another model is already
    /// downloading) into `<data_dir>/models/`.
    pub fn start_download(
        &mut self,
        data_dir: PathBuf,
        model: SttModelId,
        wake: impl Fn() + Send + Sync + 'static,
    ) {
        self.enqueue_downloads(data_dir, &[model], Arc::new(wake));
    }

    /// Enqueues one or more models for sequential background download (skipping already installed,
    /// active, or already queued models).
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

    /// Polls background STT transcripts/status, model downloads, and staged batch transcription.
    /// Automatically logs finalized transcripts into any active sermon recording.
    /// Returns any newly arrived `(transcript, is_final)` pairs.
    pub fn poll(&mut self) -> Vec<(String, bool)> {
        let mut transcripts = Vec::new();
        let mut disconnect_stt = false;
        if let Some(rx) = &self.event_rx {
            loop {
                match rx.try_recv() {
                    Ok(SttEvent::Status(s)) => {
                        if matches!(s, SttStatus::Error(_)) {
                            if self.is_recording() {
                                if self.capture.is_some() {
                                    self.capture_only_for_recording = true;
                                }
                            } else {
                                self.capture = None;
                            }
                        }
                        self.status = s;
                    }
                    Ok(SttEvent::Transcript { text, is_final }) => {
                        if is_final && let Some(rec) = self.recorder.as_mut() {
                            rec.log_transcript(&text);
                        }
                        transcripts.push((text, is_final));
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
            if self.is_recording() {
                if self.capture.is_some() {
                    self.capture_only_for_recording = true;
                }
            } else {
                self.capture = None;
            }
            if matches!(self.status, SttStatus::LoadingModel(_) | SttStatus::Listening { .. }) {
                self.status = SttStatus::Idle;
            }
        }

        // Poll local ONNX semantic paraphrase download / indexing / loading.
        self.semantic.poll();

        // Poll offline staged batch transcription job.
        if let Some(job) = self.batch.as_mut()
            && let Some((dir, result)) = job.poll()
        {
            self.batch = None;
            self.recent_sermons_cache = None;
            match result {
                Ok(chunks) => {
                    let name = sermon::load_title(&dir);
                    self.last_sermon_notice = Some(format!(
                        "Clean transcript ready for {name} ({chunks} chunks → transcript-clean.md/.txt/.srt)"
                    ));
                }
                Err(err) => {
                    self.last_sermon_notice = Some(format!("Staged transcription: {err}"));
                }
            }
        }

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

/// Opens the operating system's Microphone or Screen & System Audio Recording privacy settings
/// pane so the user can grant permissions in 1 click when audio capture fails.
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
        let rec = SermonRecorder::start(&dir, &ctrl.recorder_sink).expect("start recorder");
        let rec_dir = rec.session_dir().to_path_buf();
        ctrl.recorder = Some(rec);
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
