//! Local Speech-to-Text subsystem (`cpal` audio capture + `transcribe-rs` ONNX Parakeet/Moonshine
//! + Silero/Energy VAD + on-demand model downloads).
//!
//! Coordinates microphone capture, background model loading/inference, and on-demand multi-model
//! downloads while keeping the UI thread 100% non-blocking.

pub mod audio;
pub mod engine;
pub mod models;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread::JoinHandle;

use crate::stt::audio::AudioCapture;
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
/// and Settings.
pub struct SttController {
    capture: Option<AudioCapture>,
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
}

impl Default for SttController {
    fn default() -> Self {
        Self {
            capture: None,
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
        }
    }
}

impl Drop for SttController {
    fn drop(&mut self) {
        self.stop();
    }
}

impl SttController {
    /// Returns true while loading a model or actively capturing/transcribing audio.
    pub fn is_active(&self) -> bool {
        matches!(self.status, SttStatus::LoadingModel(_) | SttStatus::Listening { .. })
    }

    /// Smoothed live microphone RMS amplitude in `[0.0, 1.0]`.
    pub fn level(&self) -> f32 {
        if !self.is_active() {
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

    /// Starts live microphone capture + local ONNX transcription.
    ///
    /// If the selected model is not installed yet, falls back to any other installed model, or sets
    /// a friendly `SttStatus::Error` guiding the user to download one.
    pub fn start(
        &mut self,
        data_dir: &Path,
        preferred_model: SttModelId,
        preferred_device: Option<&str>,
        wake: impl Fn() + Send + 'static,
    ) {
        self.stop();

        let Some(model) = models::first_installed(data_dir, preferred_model) else {
            self.status = SttStatus::Error(format!(
                "No speech model installed yet — download {} (~{} MB) to start listening.",
                preferred_model.short_label(),
                preferred_model.approx_size_mb()
            ));
            return;
        };

        let (audio_tx, audio_rx) = mpsc::sync_channel::<Vec<f32>>(64);
        self.rms_bits.store(0.0f32.to_bits(), Ordering::Relaxed);

        let capture = match AudioCapture::start(preferred_device, audio_tx, self.rms_bits.clone()) {
            Ok(c) => c,
            Err(e) => {
                self.status = SttStatus::Error(format!("Microphone error: {e}"));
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
        self.stop_flag = Some(stop_flag);
        self.worker = Some(worker);
        self.event_rx = Some(event_rx);
        self.status = SttStatus::LoadingModel(model);
    }

    /// Stops live microphone capture and signals the worker thread to exit cleanly.
    pub fn stop(&mut self) {
        self.capture = None;
        if let Some(flag) = self.stop_flag.take() {
            flag.store(true, Ordering::Relaxed);
        }
        self.worker = None;
        self.event_rx = None;
        self.rms_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
        if matches!(self.status, SttStatus::LoadingModel(_) | SttStatus::Listening { .. }) {
            self.status = SttStatus::Idle;
        }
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

    /// Polls background STT transcripts/status and model download progress.
    /// Returns any newly arrived `(transcript, is_final)` pairs.
    pub fn poll(&mut self) -> Vec<(String, bool)> {
        let mut transcripts = Vec::new();
        let mut disconnect_stt = false;
        if let Some(rx) = &self.event_rx {
            loop {
                match rx.try_recv() {
                    Ok(SttEvent::Status(s)) => {
                        if matches!(s, SttStatus::Error(_)) {
                            self.capture = None;
                        }
                        self.status = s;
                    }
                    Ok(SttEvent::Transcript { text, is_final }) => {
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
            self.capture = None;
            if matches!(self.status, SttStatus::LoadingModel(_) | SttStatus::Listening { .. }) {
                self.status = SttStatus::Idle;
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
