//! Local ONNX speech-to-text inference thread with Silero VAD / Energy VAD speech segmentation.
//!
//! Runs 100% offline on CPU via `transcribe-rs` (`ParakeetModel` INT8 or `StreamingModel` for
//! Moonshine). Emits both fast interim transcripts (~1.2s cadence during active speech) and
//! finalized utterance transcripts on pause/hangover so live verse tracking feels instantaneous.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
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
/// Cadence between interim transcripts while speaker continues talking (1.2 s).
const INTERIM_STEP_SAMPLES: usize = (TARGET_SAMPLE_RATE as usize * 12) / 10;
/// Maximum continuous speech chunk before flushing a finalized segment (10 s).
const MAX_SEGMENT_SAMPLES: usize = TARGET_SAMPLE_RATE as usize * 10;
/// Tail kept when splitting a long continuous monologue so boundary words aren't clipped (0.8 s).
const SPLIT_OVERLAP_SAMPLES: usize = (TARGET_SAMPLE_RATE as usize * 8) / 10;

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
    Transcript { text: String, is_final: bool },
}

/// Abstraction over the local ASR backend so the speech segmentation loop can be unit-tested
/// without ONNX model weights on disk.
pub trait LocalTranscriber: Send {
    fn transcribe_16k(&mut self, samples: &[f32]) -> Result<String>;
}

struct SpeechModelAdapter {
    inner: Box<dyn SpeechModel>,
}

impl LocalTranscriber for SpeechModelAdapter {
    fn transcribe_16k(&mut self, samples: &[f32]) -> Result<String> {
        let res = self
            .inner
            .transcribe(samples, &TranscribeOptions::default())
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(res.text.trim().to_string())
    }
}

/// Loads the requested ONNX model from `<data_dir>/models/<model-dir>`.
pub fn load_transcriber(data_dir: &std::path::Path, model: SttModelId) -> Result<Box<dyn LocalTranscriber>> {
    let dir = models::model_dir(data_dir, model);
    if !models::is_installed(data_dir, model) {
        anyhow::bail!(
            "{} is not downloaded yet. Open Settings › Reading (or click Download) to install it.",
            model.label()
        );
    }
    let threads = std::thread::available_parallelism().map(|n| n.get().clamp(2, 6)).unwrap_or(4);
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
    Ok(Box::new(SpeechModelAdapter { inner: speech }))
}

/// Creates a smoothed VAD (Silero ONNX when present, else built-in EnergyVad).
pub fn build_vad(data_dir: &std::path::Path) -> (SmoothedVad, bool) {
    let vad_path = models::silero_vad_path(data_dir);
    if vad_path.is_file() {
        if let Ok(silero) = SileroVad::new(&vad_path, 0.3) {
            return (SmoothedVad::new(Box::new(silero), 15, 16, 2), true);
        }
    }
    let energy = EnergyVad::new(VAD_FRAME_SAMPLES, 0.015);
    (SmoothedVad::new(Box::new(energy), 15, 16, 2), false)
}

/// Stateful VAD-driven speech segmenter that emits interim and final audio segments.
pub struct SpeechSegmenter {
    vad: SmoothedVad,
    frame_size: usize,
    pending: Vec<f32>,
    segment: Vec<f32>,
    in_speech: bool,
    last_interim_len: usize,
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
        }
    }

    /// Feeds 16 kHz mono samples and invokes `on_segment(samples, is_final)` whenever an interim
    /// or finalized speech chunk is ready for transcription.
    pub fn push_samples(&mut self, samples: &[f32], mut on_segment: impl FnMut(&[f32], bool)) {
        self.pending.extend_from_slice(samples);
        let mut cursor = 0;
        while cursor + self.frame_size <= self.pending.len() {
            let frame = &self.pending[cursor..cursor + self.frame_size];
            cursor += self.frame_size;

            let speech_now = self.vad.is_speech(frame).unwrap_or(false);
            if speech_now {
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
                    on_segment(&self.segment, false);
                }
            } else if self.in_speech {
                self.in_speech = false;
                if self.segment.len() >= MIN_SEGMENT_SAMPLES {
                    on_segment(&self.segment, true);
                }
                self.segment.clear();
                self.last_interim_len = 0;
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
        self.vad.reset();
    }
}

/// Spawns the background STT inference worker thread.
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
            let mut segmenter = SpeechSegmenter::new(vad);

            let _ = event_tx.send(SttEvent::Status(SttStatus::Listening {
                model,
                device: device_name,
                using_silero,
            }));
            wake();

            let mut emit = |samples: &[f32], is_final: bool| {
                if stop_flag.load(Ordering::Relaxed) {
                    return;
                }
                if let Ok(text) = transcriber.transcribe_16k(samples) {
                    let cleaned = text.trim();
                    if !cleaned.is_empty() {
                        let _ = event_tx.send(SttEvent::Transcript { text: cleaned.to_string(), is_final });
                        wake();
                    }
                }
            };

            while !stop_flag.load(Ordering::Relaxed) {
                match audio_rx.recv_timeout(Duration::from_millis(80)) {
                    Ok(chunk) => {
                        segmenter.push_samples(&chunk, &mut emit);
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }

            segmenter.flush(&mut emit);
            let _ = event_tx.send(SttEvent::Status(SttStatus::Idle));
            wake();
        })
        .expect("spawn stt-worker thread")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segmenter_emits_interim_and_final_on_speech_burst() {
        let vad = SmoothedVad::new(Box::new(EnergyVad::new(VAD_FRAME_SAMPLES, 0.05)), 2, 3, 2);
        let mut seg = SpeechSegmenter::new(vad);

        let mut events: Vec<(usize, bool)> = Vec::new();
        // 1.5s of loud sine wave (speech), followed by 0.4s of silence (hangover flush).
        let loud: Vec<f32> = (0..24_000)
            .map(|i| (2.0 * std::f32::consts::PI * 300.0 * i as f32 / 16_000.0).sin() * 0.5)
            .collect();
        let silence = vec![0.0f32; 8_000];

        seg.push_samples(&loud, |s, fin| events.push((s.len(), fin)));
        seg.push_samples(&silence, |s, fin| events.push((s.len(), fin)));

        assert!(
            events.iter().any(|&(_, fin)| !fin),
            "expected at least one interim emission during 1.5s speech, got {events:?}"
        );
        assert!(
            events.last().is_some_and(|&(_, fin)| fin),
            "expected finalized emission after silence hangover, got {events:?}"
        );
    }
}
