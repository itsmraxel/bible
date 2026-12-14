//! Local ONNX speech-to-text inference thread with Silero VAD / Energy VAD speech segmentation.
//!
//! Runs 100% offline on CPU via `transcribe-rs` (`ParakeetModel` INT8 or `StreamingModel` for
//! Moonshine). Audio ingest + VAD runs decoupled from ONNX inference so CPU transcription spikes
//! never stall `audio_rx` or drop live speech frames, and interim snapshots are bounded to a
//! sliding window (O(N) rather than O(N²)) with single-slot coalescing.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use anyhow::Result;
use transcribe_rs::onnx::Quantization;
use transcribe_rs::onnx::moonshine::StreamingModel;
use transcribe_rs::onnx::parakeet::ParakeetModel;
use transcribe_rs::vad::{EnergyVad, SileroVad, SmoothedVad, Vad};
use transcribe_rs::{SpeechModel, TranscribeOptions};

use crate::stt::audio::TARGET_SAMPLE_RATE;
use crate::stt::models::{self, SttModelId};

/// 30 ms at 16 kHz — native frame size for Silero VAD v4.
pub const VAD_FRAME_SAMPLES: usize = 480;
/// Minimum speech length to transcribe (350 ms).
const MIN_SEGMENT_SAMPLES: usize = (TARGET_SAMPLE_RATE as usize * 35) / 100;
/// Minimum length before first interim transcript (1.0 s).
const INTERIM_MIN_SAMPLES: usize = TARGET_SAMPLE_RATE as usize;
/// Cadence between interim transcripts while speaker continues talking (1.6 s).
const INTERIM_STEP_SAMPLES: usize = (TARGET_SAMPLE_RATE as usize * 16) / 10;
/// Bounded sliding window for interim transcripts (6.0 s) to avoid O(N²) CPU re-transcription
/// while retaining spoken book names through full reference utterances.
const INTERIM_WINDOW_SAMPLES: usize = TARGET_SAMPLE_RATE as usize * 6;
/// Maximum continuous speech chunk before flushing a finalized segment (8 s).
const MAX_SEGMENT_SAMPLES: usize = TARGET_SAMPLE_RATE as usize * 8;
/// Tail kept when splitting a long continuous monologue so boundary words aren't clipped (0.8 s).
const SPLIT_OVERLAP_SAMPLES: usize = (TARGET_SAMPLE_RATE as usize * 8) / 10;
/// Cap on queued finalized segments waiting for ONNX inference so memory stays bounded while
/// absorbing brief CPU inference spikes without dropping utterances.
const MAX_PENDING_FINALS: usize = 16;

/// Lifecycle state reported by the STT worker thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SttStatus {
    Idle,
    LoadingModel(SttModelId),
    Listening { model: SttModelId, device: String, using_silero: bool },
    Error(String),
}

/// Event emitted from the STT worker back to the UI thread.
#[derive(Debug, Clone)]
pub enum SttEvent {
    Status(SttStatus),
    Transcript {
        text: String,
        is_final: bool,
    },
    /// Real-time VAD speech/silence state (used for anticipatory breath-window page turns).
    Vad {
        speaking: bool,
        silence_ms: u32,
    },
}

/// Abstraction over the local ASR backend so the speech segmentation loop can be unit-tested
/// without ONNX model weights on disk.
pub trait LocalTranscriber: Send {
    fn transcribe_16k(&mut self, samples: &[f32]) -> Result<String>;
}

/// Fixed 2-second bucket quantum for hardware-accelerated ONNX inference (CoreML / DirectML).
/// Rounding variable-length speech chunks up to 2s / 4s / 6s / 8s with trailing silence collapses
/// thousands of arbitrary tensor shapes down to 4 cached graphs, preventing repeated CoreML
/// subgraph recompilation pauses during live speech.
const ACCEL_BUCKET_SAMPLES: usize = TARGET_SAMPLE_RATE as usize * 2;

/// Computes the fixed-bucket length (multiple of 2 s at 16 kHz) for hardware-accelerated inference.
pub(crate) fn bucket_padded_len(len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    len.div_ceil(ACCEL_BUCKET_SAMPLES) * ACCEL_BUCKET_SAMPLES
}

struct SpeechModelAdapter {
    inner: Box<dyn SpeechModel>,
    use_buckets: bool,
    pad_buf: Vec<f32>,
}

impl LocalTranscriber for SpeechModelAdapter {
    fn transcribe_16k(&mut self, samples: &[f32]) -> Result<String> {
        let input: &[f32] = if self.use_buckets {
            let target = bucket_padded_len(samples.len());
            if target > samples.len() {
                self.pad_buf.clear();
                self.pad_buf.reserve(target);
                self.pad_buf.extend_from_slice(samples);
                self.pad_buf.resize(target, 0.0);
                &self.pad_buf
            } else {
                samples
            }
        } else {
            samples
        };
        let res = self
            .inner
            .transcribe(input, &TranscribeOptions::default())
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(res.text.trim().to_string())
    }
}

/// Configures the ONNX execution provider based on host hardware and returns `true` when a
/// hardware accelerator (CoreML / DirectML) is enabled:
/// - `HEPHZIBAH_STT_CPU=1`: forces `CpuOnly`
/// - macOS (≥ 8 GB RAM): `Auto` (tries CoreML Neural Engine/GPU first, automatic CPU fallback)
/// - Windows (≥ 8 GB RAM, ≥ 4 cores): `DirectMl` (tries GPU first, automatic CPU fallback)
/// - Older / low-RAM laptops (< 8 GB RAM): `CpuOnly` for rock-solid stability
pub fn configure_accelerator() -> bool {
    if std::env::var("HEPHZIBAH_STT_CPU").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true")) {
        transcribe_rs::accel::set_ort_accelerator(transcribe_rs::accel::OrtAccelerator::CpuOnly);
        return false;
    }
    let hw = super::hardware::current_profile();
    let (pref, hw_accel) = if cfg!(target_os = "macos") && hw.total_ram_gb >= 8 {
        (transcribe_rs::accel::OrtAccelerator::Auto, true)
    } else if cfg!(windows) && hw.total_ram_gb >= 8 && hw.logical_cores >= 4 {
        (transcribe_rs::accel::OrtAccelerator::DirectMl, true)
    } else {
        (transcribe_rs::accel::OrtAccelerator::CpuOnly, false)
    };
    transcribe_rs::accel::set_ort_accelerator(pref);
    hw_accel
}

/// Loads the requested ONNX model from `<data_dir>/models/<model-dir>`.
pub fn load_transcriber(data_dir: &std::path::Path, model: SttModelId) -> Result<Box<dyn LocalTranscriber>> {
    if !super::hardware::fits(model, super::hardware::available_mib()) {
        anyhow::bail!(super::hardware::LOW_MEMORY);
    }
    let use_buckets = configure_accelerator();
    let dir = models::model_dir(data_dir, model);
    if !models::is_installed(data_dir, model) {
        anyhow::bail!(
            "{} is not downloaded yet. Open Settings › Present (or click Download) to install it.",
            model.label()
        );
    }
    let threads = super::hardware::current_profile().logical_cores.saturating_sub(1).clamp(1, 6);
    let speech: Box<dyn SpeechModel> = match model {
        SttModelId::ParakeetV3Int8 => {
            let m = ParakeetModel::load(&dir, &Quantization::Int8)
                .map_err(|e| anyhow::anyhow!("Failed to load Parakeet ONNX model: {e}"))?;
            Box::new(m)
        }
        SttModelId::MoonshineMedium | SttModelId::MoonshineTiny => {
            let m = StreamingModel::load(&dir, threads, &Quantization::default())
                .map_err(|e| anyhow::anyhow!("Failed to load Moonshine ONNX model: {e}"))?;
            Box::new(m)
        }
    };
    Ok(Box::new(SpeechModelAdapter {
        inner: speech,
        use_buckets,
        pad_buf: Vec::with_capacity(MAX_SEGMENT_SAMPLES),
    }))
}

/// Creates a smoothed VAD (Silero ONNX when present, else built-in EnergyVad).
pub fn build_vad(data_dir: &std::path::Path) -> (SmoothedVad, bool) {
    let vad_path = models::silero_vad_path(data_dir);
    if vad_path.is_file()
        && let Ok(silero) = SileroVad::new(&vad_path, 0.3)
    {
        return (SmoothedVad::new(Box::new(silero), 15, 16, 2), true);
    }
    let energy = EnergyVad::new(VAD_FRAME_SAMPLES, 0.015);
    (SmoothedVad::new(Box::new(energy), 15, 16, 2), false)
}

/// Stateful VAD-driven speech segmenter that emits bounded interim and final audio segments.
pub struct SpeechSegmenter {
    vad: SmoothedVad,
    frame_size: usize,
    pending: Vec<f32>,
    segment: Vec<f32>,
    in_speech: bool,
    last_interim_len: usize,
    silence_ms: u32,
}

impl SpeechSegmenter {
    pub fn new(vad: SmoothedVad) -> Self {
        let frame_size = vad.frame_size();
        Self {
            vad,
            frame_size,
            pending: Vec::with_capacity(frame_size * 4),
            segment: Vec::with_capacity(TARGET_SAMPLE_RATE as usize * 4),
            in_speech: false,
            last_interim_len: 0,
            silence_ms: 0,
        }
    }

    pub fn is_speaking(&self) -> bool {
        self.in_speech
    }

    pub fn silence_ms(&self) -> u32 {
        self.silence_ms
    }

    /// Feeds 16 kHz mono samples and invokes `on_segment(samples, is_final)` whenever an interim
    /// or finalized speech chunk is ready for transcription.
    ///
    /// Interim emissions are bounded to the latest `INTERIM_WINDOW_SAMPLES` (6 s) so continuous
    /// speech does not trigger quadratic CPU re-transcription.
    pub fn push_samples(&mut self, samples: &[f32], mut on_segment: impl FnMut(&[f32], bool)) {
        self.pending.extend_from_slice(samples);
        let frame_ms = ((self.frame_size as u32) * 1000 / TARGET_SAMPLE_RATE).max(1);
        let mut cursor = 0;
        while cursor + self.frame_size <= self.pending.len() {
            let frame = &self.pending[cursor..cursor + self.frame_size];
            cursor += self.frame_size;

            let speech_now = self.vad.is_speech(frame).unwrap_or(false);
            if speech_now {
                self.silence_ms = 0;
                if !self.in_speech {
                    self.in_speech = true;
                    self.segment.clear();
                    self.last_interim_len = 0;
                    let prefill = self.vad.drain_prefill();
                    self.segment.extend_from_slice(&prefill);
                }
                self.segment.extend_from_slice(frame);

                if self.segment.len() >= MAX_SEGMENT_SAMPLES {
                    on_segment(&self.segment, true);
                    let keep_from = self.segment.len().saturating_sub(SPLIT_OVERLAP_SAMPLES);
                    self.segment.drain(..keep_from);
                    self.last_interim_len = self.segment.len();
                } else if self.segment.len() >= INTERIM_MIN_SAMPLES
                    && self.segment.len().saturating_sub(self.last_interim_len) >= INTERIM_STEP_SAMPLES
                {
                    self.last_interim_len = self.segment.len();
                    let start = self.segment.len().saturating_sub(INTERIM_WINDOW_SAMPLES);
                    on_segment(&self.segment[start..], false);
                }
            } else {
                self.silence_ms = self.silence_ms.saturating_add(frame_ms).min(10_000);
                if self.in_speech {
                    self.in_speech = false;
                    if self.segment.len() >= MIN_SEGMENT_SAMPLES {
                        on_segment(&self.segment, true);
                    }
                    self.segment.clear();
                    self.last_interim_len = 0;
                }
            }
        }
        if cursor > 0 {
            self.pending.drain(..cursor);
        }
    }

    /// Flushes any buffered speech when stopping capture.
    pub fn flush(&mut self, mut on_segment: impl FnMut(&[f32], bool)) {
        if self.in_speech && self.segment.len() >= MIN_SEGMENT_SAMPLES {
            on_segment(&self.segment, true);
        }
        self.segment.clear();
        self.pending.clear();
        self.in_speech = false;
        self.last_interim_len = 0;
        self.silence_ms = 0;
        self.vad.reset();
    }
}

/// Bounded handoff queue between the fast VAD ingest thread and the ONNX inference worker.
///
/// Finalized segments take priority in a capped FIFO; interim snapshots occupy a single
/// overwrite slot so slow CPU inference never backs up or drops incoming audio.
#[derive(Default)]
struct InferenceQueue {
    finals: VecDeque<Vec<f32>>,
    latest_interim: Option<Vec<f32>>,
    closed: bool,
}

impl InferenceQueue {
    fn push(&mut self, samples: Vec<f32>, is_final: bool) {
        if is_final {
            if self.finals.len() >= MAX_PENDING_FINALS
                && let Some(lost) = self.finals.pop_front()
            {
                super::audio::SPEECH_LOSS.fetch_add(lost.len() as u64, Ordering::Relaxed);
            }
            self.finals.push_back(samples);
            // Any earlier interim snapshot is superseded by this finalized utterance.
            self.latest_interim = None;
        } else if self.finals.is_empty() {
            // Single overwrite slot: drop stale interim if inference is still busy.
            self.latest_interim = Some(samples);
        }
    }

    fn pop_next(&mut self) -> Option<(Vec<f32>, bool)> {
        if let Some(fin) = self.finals.pop_front() {
            return Some((fin, true));
        }
        self.latest_interim.take().map(|s| (s, false))
    }
}

/// Spawns the background STT inference worker thread (and a paired non-blocking VAD ingest thread).
pub fn spawn_worker(
    data_dir: PathBuf,
    model: SttModelId,
    device_name: String,
    audio_rx: Receiver<Vec<f32>>,
    event_tx: Sender<SttEvent>,
    stop_flag: Arc<AtomicBool>,
    wake: impl Fn() + Send + 'static,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("stt-worker".into())
        .spawn(move || {
            let _ = event_tx.send(SttEvent::Status(SttStatus::LoadingModel(model)));
            wake();

            let mut transcriber = match load_transcriber(&data_dir, model) {
                Ok(t) => t,
                Err(e) => {
                    let _ = event_tx.send(SttEvent::Status(SttStatus::Error(e.to_string())));
                    wake();
                    return;
                }
            };

            let (vad, using_silero) = build_vad(&data_dir);

            let queue = Arc::new((Mutex::new(InferenceQueue::default()), Condvar::new()));
            let queue_ingest = queue.clone();
            let stop_ingest = stop_flag.clone();
            let vad_tx = event_tx.clone();

            // Dedicated fast VAD ingest thread: drains `audio_rx` continuously so live audio
            // frames are never dropped while ONNX runs on CPU. Spawn BEFORE reporting Listening
            // so a thread-creation failure surfaces as an Error rather than hanging silently.
            let ingest_handle =
                match std::thread::Builder::new().name("stt-vad-ingest".into()).spawn(move || {
                    let mut segmenter = SpeechSegmenter::new(vad);
                    let mut last_vad_speaking = false;
                    let mut last_vad_silence_bucket = 0u32;
                    let enqueue = |samples: &[f32], is_final: bool| {
                        let (lock, cvar) = &*queue_ingest;
                        if let Ok(mut q) = lock.lock()
                            && (is_final || q.finals.is_empty())
                        {
                            q.push(samples.to_vec(), is_final);
                            cvar.notify_one();
                        }
                    };

                    while !stop_ingest.load(Ordering::Relaxed) {
                        match audio_rx.recv_timeout(Duration::from_millis(60)) {
                            Ok(chunk) => {
                                segmenter.push_samples(&chunk, enqueue);
                                let speaking = segmenter.is_speaking();
                                let silence_ms = segmenter.silence_ms();
                                // Emit VAD state on speech<->silence transitions and every 150 ms
                                // during the first 2.1 s of silence (so breath-window advances fire
                                // promptly without flooding the channel).
                                let bucket = if speaking { 0 } else { (silence_ms / 150).min(14) };
                                if speaking != last_vad_speaking || bucket != last_vad_silence_bucket {
                                    last_vad_speaking = speaking;
                                    last_vad_silence_bucket = bucket;
                                    let _ = vad_tx.send(SttEvent::Vad { speaking, silence_ms });
                                }
                            }
                            Err(RecvTimeoutError::Timeout) => {}
                            Err(RecvTimeoutError::Disconnected) => break,
                        }
                    }

                    // Only flush trailing speech on natural stream disconnect; when explicitly
                    // stopped, the controller has already detached `event_rx`.
                    if !stop_ingest.load(Ordering::Relaxed) {
                        segmenter.flush(enqueue);
                    }
                    let (lock, cvar) = &*queue_ingest;
                    if let Ok(mut q) = lock.lock() {
                        q.closed = true;
                        cvar.notify_all();
                    }
                }) {
                    Ok(h) => h,
                    Err(e) => {
                        let _ = event_tx.send(SttEvent::Status(SttStatus::Error(format!(
                            "Could not start audio ingest thread: {e}"
                        ))));
                        wake();
                        return;
                    }
                };

            let _ = event_tx.send(SttEvent::Status(SttStatus::Listening {
                model,
                device: device_name,
                using_silero,
            }));
            wake();

            let (lock, cvar) = &*queue;
            loop {
                if stop_flag.load(Ordering::Relaxed) {
                    break;
                }
                let job = {
                    let Ok(mut q) = lock.lock() else {
                        break;
                    };
                    loop {
                        if stop_flag.load(Ordering::Relaxed) {
                            break None;
                        }
                        if let Some(next) = q.pop_next() {
                            break Some(next);
                        }
                        if q.closed {
                            break None;
                        }
                        let (guard, _) = match cvar.wait_timeout(q, Duration::from_millis(80)) {
                            Ok(pair) => pair,
                            Err(poisoned) => poisoned.into_inner(),
                        };
                        q = guard;
                    }
                };

                let Some((samples, is_final)) = job else {
                    break;
                };
                if stop_flag.load(Ordering::Relaxed) {
                    break;
                }
                match transcriber.transcribe_16k(&samples) {
                    Ok(text) => {
                        let cleaned = bible_core::speech_match::normalize_bible_transcript(text.trim());
                        if !cleaned.is_empty() {
                            let _ = event_tx.send(SttEvent::Transcript { text: cleaned, is_final });
                            wake();
                        }
                    }
                    Err(e) if is_final => {
                        stop_flag.store(true, Ordering::Relaxed);
                        let _ = ingest_handle.join();
                        let _ = event_tx.send(SttEvent::Status(SttStatus::Error(format!(
                            "Offline transcription failed: {e}"
                        ))));
                        wake();
                        return;
                    }
                    Err(_) => {}
                }
            }

            let _ = ingest_handle.join();
            let _ = event_tx.send(SttEvent::Status(SttStatus::Idle));
            wake();
        })
        .expect("spawn stt-worker thread")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segmenter_emits_bounded_interim_and_final_on_speech_burst() {
        let vad = SmoothedVad::new(Box::new(EnergyVad::new(VAD_FRAME_SAMPLES, 0.05)), 2, 3, 2);
        let mut seg = SpeechSegmenter::new(vad);

        let mut events: Vec<(usize, bool)> = Vec::new();
        // 6.0s of loud sine wave (speech), followed by 0.4s of silence (hangover flush).
        let loud: Vec<f32> = (0..96_000)
            .map(|i| (2.0 * std::f32::consts::PI * 300.0 * i as f32 / 16_000.0).sin() * 0.5)
            .collect();
        let silence = vec![0.0f32; 8_000];

        seg.push_samples(&loud, |s, fin| events.push((s.len(), fin)));
        seg.push_samples(&silence, |s, fin| events.push((s.len(), fin)));

        let interims: Vec<usize> = events.iter().filter(|&&(_, fin)| !fin).map(|&(len, _)| len).collect();
        assert!(
            !interims.is_empty(),
            "expected at least one interim emission during 6.0s speech, got {events:?}"
        );
        assert!(
            interims.iter().all(|&len| len <= INTERIM_WINDOW_SAMPLES),
            "all interim chunks must be bounded to <= {INTERIM_WINDOW_SAMPLES}, got {interims:?}"
        );
        assert!(
            events.last().is_some_and(|&(_, fin)| fin),
            "expected finalized emission after silence hangover, got {events:?}"
        );
    }

    #[test]
    fn inference_queue_coalesces_interims_and_prioritizes_finals() {
        let mut q = InferenceQueue::default();
        q.push(vec![1.0], false);
        q.push(vec![2.0], false);
        // Only the newest interim is kept.
        assert_eq!(q.pop_next(), Some((vec![2.0], false)));
        assert_eq!(q.pop_next(), None);

        // Final supersedes any pending interim and preserves FIFO order.
        q.push(vec![3.0], false);
        q.push(vec![4.0], true);
        q.push(vec![5.0], false); // ignored while final is waiting
        assert_eq!(q.pop_next(), Some((vec![4.0], true)));
        assert_eq!(q.pop_next(), None);
    }

    #[test]
    fn bucket_padding_quantizes_arbitrary_lengths_to_fixed_shapes() {
        assert_eq!(bucket_padded_len(0), 0);
        assert_eq!(bucket_padded_len(16_000), 32_000); // 1.0s -> 2.0s bucket
        assert_eq!(bucket_padded_len(32_000), 32_000); // exact 2.0s
        assert_eq!(bucket_padded_len(41_600), 64_000); // 2.6s -> 4.0s bucket
        assert_eq!(bucket_padded_len(67_200), 96_000); // 4.2s -> 6.0s bucket
        assert_eq!(bucket_padded_len(96_000), 96_000); // exact 6.0s
        assert_eq!(bucket_padded_len(112_000), 128_000); // 7.0s -> 8.0s bucket
        assert_eq!(bucket_padded_len(MAX_SEGMENT_SAMPLES), 128_000); // exact 8.0s
    }
}
