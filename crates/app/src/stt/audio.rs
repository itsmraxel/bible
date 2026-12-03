//! Cross-platform studio-clean audio capture:
//! - Microphone / Mixer input via `cpal`
//! - Native System Audio capture (macOS 14.2+ CoreAudio Process Tap, Windows WASAPI Loopback,
//!   Linux PipeWire/PulseAudio `.monitor` source) — zero third-party virtual audio driver
//! - Call Mode (`CallMix`): captures BOTH System Audio (Zoom, Google Meet, WhatsApp, browser) AND
//!   local Microphone simultaneously, conditioning and mixing both cleanly into one stream.
//!
//! Every stream passes through a pure-Rust broadcast voice conditioner (`AudioConditioner`:
//! 80 Hz high-pass filter + smooth RMS noise gate + speech-gated auto-leveler + soft limiter)
//! and fans out to:
//! 1. **16 kHz mono `f32`** → local ONNX STT (`Parakeet` / `Moonshine` + Silero VAD)
//! 2. **48 kHz mono `f32`** → optional live 6-hour-capable crash-safe Sermon WAV recorder (hot-attachable)

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, SampleFormat, Stream, StreamConfig};
use serde::{Deserialize, Serialize};

#[cfg(target_os = "macos")]
use crate::stt::macos_tap::MacOsSystemTap;

/// Target sample rate expected by Parakeet, Moonshine, and Silero VAD.
pub const TARGET_SAMPLE_RATE: u32 = 16_000;
/// Broadcast-clean sample rate used for archival Sermon WAV recordings.
pub const RECORDING_SAMPLE_RATE: u32 = 48_000;

/// Hot-attachable 48 kHz conditioned recording sink (shared between `AudioCapture` and `SermonRecorder`).
pub type RecorderSink = Arc<Mutex<Option<SyncSender<Vec<f32>>>>>;

/// Which audio source(s) to capture for live speech tracking and sermon recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AudioSourceMode {
    /// Standard microphone, pulpit wireless receiver, or USB audio mixer input.
    #[default]
    Microphone,
    /// Clean computer / system audio only (Zoom, Google Meet in browser, WhatsApp, OBS, media).
    SystemAudio,
    /// Call Mode: blends System Audio (remote callers) + Microphone (local voice) cleanly.
    CallMix,
}

impl AudioSourceMode {
    pub const ALL: [AudioSourceMode; 3] =
        [AudioSourceMode::Microphone, AudioSourceMode::SystemAudio, AudioSourceMode::CallMix];

    pub fn label(self) -> &'static str {
        match self {
            AudioSourceMode::Microphone => "Microphone / Mixer",
            AudioSourceMode::SystemAudio => "System Audio (Clean Computer Sound)",
            AudioSourceMode::CallMix => "Call Mode (System Audio + Mic)",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            AudioSourceMode::Microphone => "Mic",
            AudioSourceMode::SystemAudio => "System Audio",
            AudioSourceMode::CallMix => "Call Mix",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            AudioSourceMode::Microphone => "Captures your microphone or church USB audio mixer.",
            AudioSourceMode::SystemAudio => {
                "Direct OS system audio (browser Meet, Zoom, WhatsApp, media) with zero room noise."
            }
            AudioSourceMode::CallMix => {
                "Captures both remote callers (System Audio) and your Microphone together cleanly."
            }
        }
    }
}

/// Lists available OS audio input devices by name (returns an empty list if none exist).
pub fn list_input_devices() -> Vec<String> {
    let host = cpal::default_host();
    let Ok(devices) = host.input_devices() else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for dev in devices {
        if let Ok(desc) = dev.description() {
            let name = desc.name().trim().to_string();
            if !name.is_empty() && !names.contains(&name) {
                names.push(name);
            }
        }
    }
    names
}

/// Returns whether native OS system-audio capture is supported on this machine.
pub fn system_audio_supported() -> bool {
    #[cfg(target_os = "macos")]
    {
        MacOsSystemTap::is_supported()
    }
    #[cfg(target_os = "windows")]
    {
        true
    }
    #[cfg(target_os = "linux")]
    {
        find_linux_monitor_device().is_some()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        false
    }
}

/// Pure-Rust studio voice conditioner:
/// 1. 80 Hz 1st-order high-pass filter (removes AC 50/60 Hz hum, desk rumble, DC offset)
/// 2. Smooth RMS noise gate (gently lowers room hiss below floor without clipping consonants)
/// 3. Speech-gated auto-leveler (brings quiet Zoom/Meet voices up smoothly without boosting noise)
/// 4. Soft-knee brickwall limiter (`tanh`) keeping output cleanly within `[-0.96, 0.96]`
pub struct AudioConditioner {
    hp_alpha: f32,
    hp_prev_x: f32,
    hp_prev_y: f32,
    rms_env: f32,
    gate_gain: f32,
    agc_gain: f32,
    attack_coeff: f32,
    release_coeff: f32,
    agc_coeff: f32,
}

impl AudioConditioner {
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.max(8_000) as f32;
        // 80 Hz high-pass RC coefficient: alpha = RC / (RC + dt)
        let rc = 1.0 / (2.0 * std::f32::consts::PI * 80.0);
        let dt = 1.0 / sr;
        let hp_alpha = rc / (rc + dt);

        // Envelope time constants (computed per-sample).
        let attack_coeff = (-1.0 / (0.008 * sr)).exp(); // 8 ms fast open
        let release_coeff = (-1.0 / (0.180 * sr)).exp(); // 180 ms smooth release
        let agc_coeff = (-1.0 / (0.600 * sr)).exp(); // 600 ms natural broadcast AGC

        Self {
            hp_alpha,
            hp_prev_x: 0.0,
            hp_prev_y: 0.0,
            rms_env: 0.0,
            gate_gain: 1.0,
            agc_gain: 1.0,
            attack_coeff,
            release_coeff,
            agc_coeff,
        }
    }

    /// Conditions mono `f32` audio in-place (zero allocations).
    pub fn process_in_place(&mut self, samples: &mut [f32]) {
        const GATE_THRESHOLD: f32 = 0.0045; // ~ -47 dBFS
        const GATE_FLOOR: f32 = 0.14; // gentle -17 dB floor (natural room tone, never robotic)
        const TARGET_RMS: f32 = 0.14; // ~ -17 dBFS broadcast speech level
        const MAX_AGC_GAIN: f32 = 3.5; // cap gain so quiet mics stay clean
        const MIN_AGC_GAIN: f32 = 0.5;

        for s in samples.iter_mut() {
            // 1. High-pass filter at 80 Hz.
            let x = if s.is_finite() { *s } else { 0.0 };
            let hp = self.hp_alpha * (self.hp_prev_y + x - self.hp_prev_x);
            self.hp_prev_x = x;
            self.hp_prev_y = hp;

            // 2. Smooth RMS envelope.
            let abs_hp = hp.abs();
            let env_c = if abs_hp > self.rms_env { self.attack_coeff } else { self.release_coeff };
            self.rms_env = env_c * self.rms_env + (1.0 - env_c) * abs_hp;

            // 3. Soft noise gate.
            let target_gate = if self.rms_env >= GATE_THRESHOLD {
                1.0
            } else {
                let ratio = (self.rms_env / GATE_THRESHOLD).clamp(0.0, 1.0);
                GATE_FLOOR + (1.0 - GATE_FLOOR) * ratio * ratio
            };
            let g_c = if target_gate > self.gate_gain { self.attack_coeff } else { self.release_coeff };
            self.gate_gain = g_c * self.gate_gain + (1.0 - g_c) * target_gate;

            // 4. Speech-gated AGC (only adjust gain while speech is clearly above noise floor).
            if self.rms_env > GATE_THRESHOLD * 2.2 {
                let desired = (TARGET_RMS / self.rms_env.max(1e-4)).clamp(MIN_AGC_GAIN, MAX_AGC_GAIN);
                self.agc_gain = self.agc_coeff * self.agc_gain + (1.0 - self.agc_coeff) * desired;
            } else {
                // Drift slowly back toward unity during extended silence.
                self.agc_gain = self.agc_coeff * self.agc_gain + (1.0 - self.agc_coeff) * 1.0;
            }

            // 5. Apply gain + soft-knee safety limiter.
            let leveled = hp * self.gate_gain * self.agc_gain;
            *s = soft_limit(leveled);
        }
    }
}

/// Smooth soft-knee limiter mapping any amplitude safely into `(-0.98, 0.98)`.
#[inline]
pub fn soft_limit(x: f32) -> f32 {
    if x.abs() <= 0.72 { x } else { 0.96 * (x / 0.96).tanh() }
}

/// Internal handle to whichever OS capture stream(s) are live.
#[allow(dead_code)]
enum CaptureBackend {
    Cpal(Stream),
    #[cfg(target_os = "macos")]
    MacOsSystem(MacOsSystemTap),
    CallMix {
        _mic: Stream,
        #[cfg(target_os = "macos")]
        _sys_mac: MacOsSystemTap,
        #[cfg(not(target_os = "macos"))]
        _sys_cpal: Stream,
        stop: Arc<AtomicBool>,
        mixer: Option<JoinHandle<()>>,
    },
}

impl Drop for CaptureBackend {
    fn drop(&mut self) {
        if let CaptureBackend::CallMix { stop, mixer, .. } = self {
            stop.store(true, Ordering::Relaxed);
            if let Some(h) = mixer.take() {
                let _ = h.join();
            }
        }
    }
}

/// Active audio capture stream (Microphone, System Audio, or Call Mix).
/// Dropping this struct stops all audio capture threads cleanly.
pub struct AudioCapture {
    _backend: CaptureBackend,
    pub device_name: String,
    pub source_mode: AudioSourceMode,
}

impl AudioCapture {
    /// Starts capturing audio according to `mode`, conditioning it cleanly and forwarding:
    /// - 16 kHz mono `f32` chunks to `stt_tx` (when `Some`)
    /// - 48 kHz mono `f32` chunks to `recorder_sink` (whenever a recording is attached)
    /// - smoothed RMS amplitude to `rms_bits`
    pub fn start(
        mode: AudioSourceMode,
        preferred_device: Option<&str>,
        stt_tx: Option<SyncSender<Vec<f32>>>,
        recorder_sink: RecorderSink,
        rms_bits: Arc<AtomicU32>,
    ) -> Result<Self> {
        match mode {
            AudioSourceMode::Microphone => Self::start_mic(preferred_device, stt_tx, recorder_sink, rms_bits),
            AudioSourceMode::SystemAudio => Self::start_system_audio(stt_tx, recorder_sink, rms_bits),
            AudioSourceMode::CallMix => {
                Self::start_call_mix(preferred_device, stt_tx, recorder_sink, rms_bits)
            }
        }
    }

    fn start_mic(
        preferred_device: Option<&str>,
        stt_tx: Option<SyncSender<Vec<f32>>>,
        recorder_sink: RecorderSink,
        rms_bits: Arc<AtomicU32>,
    ) -> Result<Self> {
        let (device, device_name) = resolve_mic_device(preferred_device)?;
        let supported = device
            .default_input_config()
            .with_context(|| format!("Could not read input format for {device_name}"))?;
        let sample_format = supported.sample_format();
        let config: StreamConfig = supported.into();
        let in_rate = config.sample_rate;

        let mut pipe = SingleSourcePipeline::new(in_rate, stt_tx, recorder_sink, rms_bits);
        let stream = build_cpal_input_stream(&device, config, sample_format, move |mono| {
            pipe.push_mono(mono);
        })?;
        stream.play().with_context(|| format!("Could not start audio capture on {device_name}"))?;

        Ok(Self {
            _backend: CaptureBackend::Cpal(stream),
            device_name,
            source_mode: AudioSourceMode::Microphone,
        })
    }

    fn start_system_audio(
        stt_tx: Option<SyncSender<Vec<f32>>>,
        recorder_sink: RecorderSink,
        rms_bits: Arc<AtomicU32>,
    ) -> Result<Self> {
        #[cfg(target_os = "macos")]
        {
            let pipe = Arc::new(Mutex::new(Option::<SingleSourcePipeline>::None));
            let pipe_cb = pipe.clone();
            let tap = MacOsSystemTap::start(move |mono, sample_rate| {
                if let Ok(mut guard) = pipe_cb.lock() {
                    let p = guard.get_or_insert_with(|| {
                        SingleSourcePipeline::new(
                            sample_rate,
                            stt_tx.clone(),
                            recorder_sink.clone(),
                            rms_bits.clone(),
                        )
                    });
                    p.push_mono(mono);
                }
            })?;
            let rate_khz = tap.sample_rate as f32 / 1000.0;
            Ok(Self {
                _backend: CaptureBackend::MacOsSystem(tap),
                device_name: format!("macOS System Audio ({rate_khz:.0} kHz)"),
                source_mode: AudioSourceMode::SystemAudio,
            })
        }

        #[cfg(target_os = "windows")]
        {
            let (device, device_name, config, sample_format) = resolve_windows_loopback_device()?;
            let mut pipe = SingleSourcePipeline::new(config.sample_rate, stt_tx, recorder_sink, rms_bits);
            let stream = build_cpal_input_stream(&device, config, sample_format, move |mono| {
                pipe.push_mono(mono);
            })?;
            stream.play().with_context(|| format!("Could not start WASAPI loopback on {device_name}"))?;
            Ok(Self {
                _backend: CaptureBackend::Cpal(stream),
                device_name: format!("{device_name} (Loopback)"),
                source_mode: AudioSourceMode::SystemAudio,
            })
        }

        #[cfg(target_os = "linux")]
        {
            let (device, device_name) = find_linux_monitor_device().ok_or_else(|| {
                anyhow!(
                    "No PipeWire/PulseAudio monitor source found. Expose a desktop output monitor in your audio mixer."
                )
            })?;
            let supported = device
                .default_input_config()
                .with_context(|| format!("Could not read input format for {device_name}"))?;
            let sample_format = supported.sample_format();
            let config: StreamConfig = supported.into();
            let mut pipe = SingleSourcePipeline::new(config.sample_rate, stt_tx, recorder_sink, rms_bits);
            let stream = build_cpal_input_stream(&device, config, sample_format, move |mono| {
                pipe.push_mono(mono);
            })?;
            stream.play().with_context(|| format!("Could not start monitor capture on {device_name}"))?;
            Ok(Self {
                _backend: CaptureBackend::Cpal(stream),
                device_name,
                source_mode: AudioSourceMode::SystemAudio,
            })
        }

        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            let _ = (stt_tx, recorder_sink, rms_bits);
            Err(anyhow!("System Audio capture is not supported on this platform"))
        }
    }

    fn start_call_mix(
        preferred_device: Option<&str>,
        stt_tx: Option<SyncSender<Vec<f32>>>,
        recorder_sink: RecorderSink,
        rms_bits: Arc<AtomicU32>,
    ) -> Result<Self> {
        // Bounded 48 kHz queues for each conditioned source (~500 ms max cushion so latency stays tiny).
        const MAX_RING_SAMPLES: usize = RECORDING_SAMPLE_RATE as usize / 2;
        let mic_ring: Arc<Mutex<VecDeque<f32>>> = Arc::new(Mutex::new(VecDeque::with_capacity(4096)));
        let sys_ring: Arc<Mutex<VecDeque<f32>>> = Arc::new(Mutex::new(VecDeque::with_capacity(4096)));

        // 1. Start Microphone stream -> 48 kHz conditioned -> mic_ring.
        let (mic_dev, mic_name) = resolve_mic_device(preferred_device)?;
        let mic_supported = mic_dev
            .default_input_config()
            .with_context(|| format!("Could not read input format for {mic_name}"))?;
        let mic_fmt = mic_supported.sample_format();
        let mic_cfg: StreamConfig = mic_supported.into();
        let mut mic_cond = AudioConditioner::new(mic_cfg.sample_rate);
        let mut mic_resamp = LinearResampler::new(mic_cfg.sample_rate, RECORDING_SAMPLE_RATE);
        let mic_ring_cb = mic_ring.clone();
        let mic_stream = build_cpal_input_stream(&mic_dev, mic_cfg, mic_fmt, move |mono| {
            let mut clean = mono.to_vec();
            mic_cond.process_in_place(&mut clean);
            let at48 = mic_resamp.process(&clean);
            push_ring(&mic_ring_cb, &at48, MAX_RING_SAMPLES);
        })?;
        mic_stream.play().with_context(|| format!("Could not start microphone {mic_name}"))?;

        // 2. Start System Audio stream -> 48 kHz conditioned -> sys_ring.
        #[cfg(target_os = "macos")]
        let (sys_backend, sys_label) = {
            let state: Arc<Mutex<Option<(AudioConditioner, LinearResampler)>>> = Arc::new(Mutex::new(None));
            let state_cb = state.clone();
            let sys_ring_cb = sys_ring.clone();
            let tap = MacOsSystemTap::start(move |mono, sample_rate| {
                if let Ok(mut guard) = state_cb.lock() {
                    let (cond, resamp) = guard.get_or_insert_with(|| {
                        (
                            AudioConditioner::new(sample_rate),
                            LinearResampler::new(sample_rate, RECORDING_SAMPLE_RATE),
                        )
                    });
                    let mut clean = mono.to_vec();
                    cond.process_in_place(&mut clean);
                    let at48 = resamp.process(&clean);
                    push_ring(&sys_ring_cb, &at48, MAX_RING_SAMPLES);
                }
            })?;
            (tap, "System Audio".to_string())
        };

        #[cfg(target_os = "windows")]
        let (sys_backend, sys_label) = {
            let (sys_dev, sys_name, sys_cfg, sys_fmt) = resolve_windows_loopback_device()?;
            let mut sys_cond = AudioConditioner::new(sys_cfg.sample_rate);
            let mut sys_resamp = LinearResampler::new(sys_cfg.sample_rate, RECORDING_SAMPLE_RATE);
            let sys_ring_cb = sys_ring.clone();
            let stream = build_cpal_input_stream(&sys_dev, sys_cfg, sys_fmt, move |mono| {
                let mut clean = mono.to_vec();
                sys_cond.process_in_place(&mut clean);
                let at48 = sys_resamp.process(&clean);
                push_ring(&sys_ring_cb, &at48, MAX_RING_SAMPLES);
            })?;
            stream.play().with_context(|| format!("Could not start WASAPI loopback on {sys_name}"))?;
            (stream, "System Audio".to_string())
        };

        #[cfg(target_os = "linux")]
        let (sys_backend, sys_label) = {
            let (sys_dev, sys_name) = find_linux_monitor_device()
                .ok_or_else(|| anyhow!("No PipeWire/PulseAudio monitor source found for Call Mode"))?;
            let supported = sys_dev.default_input_config()?;
            let sys_fmt = supported.sample_format();
            let sys_cfg: StreamConfig = supported.into();
            let mut sys_cond = AudioConditioner::new(sys_cfg.sample_rate);
            let mut sys_resamp = LinearResampler::new(sys_cfg.sample_rate, RECORDING_SAMPLE_RATE);
            let sys_ring_cb = sys_ring.clone();
            let stream = build_cpal_input_stream(&sys_dev, sys_cfg, sys_fmt, move |mono| {
                let mut clean = mono.to_vec();
                sys_cond.process_in_place(&mut clean);
                let at48 = sys_resamp.process(&clean);
                push_ring(&sys_ring_cb, &at48, MAX_RING_SAMPLES);
            })?;
            stream.play()?;
            (stream, sys_name)
        };

        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            let _ = (mic_stream, stt_tx, recorder_sink, rms_bits, mic_ring, sys_ring);
            return Err(anyhow!("Call Mode is not supported on this platform"));
        }

        // 3. Dedicated 20 ms mixer thread combining both 48 kHz rings cleanly (zero stutter even
        //    when one side is silent/paused).
        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        {
            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = stop.clone();
            let mixer = thread::Builder::new()
                .name("audio-call-mixer".into())
                .spawn(move || {
                    const BLOCK_48K: usize = 960; // 20 ms at 48 kHz
                    let mut to_16k = LinearResampler::new(RECORDING_SAMPLE_RATE, TARGET_SAMPLE_RATE);
                    let mut mixed = Vec::with_capacity(BLOCK_48K);

                    while !stop_bg.load(Ordering::Relaxed) {
                        thread::sleep(Duration::from_millis(18));

                        loop {
                            let mic_avail = mic_ring.lock().map(|q| q.len()).unwrap_or(0);
                            let sys_avail = sys_ring.lock().map(|q| q.len()).unwrap_or(0);
                            let max_avail = mic_avail.max(sys_avail);
                            if max_avail < BLOCK_48K {
                                break;
                            }
                            let n = BLOCK_48K;
                            mixed.clear();
                            let mut mic_chunk = vec![0.0f32; n];
                            let mut sys_chunk = vec![0.0f32; n];
                            if let Ok(mut q) = mic_ring.lock() {
                                let take = q.len().min(n);
                                for slot in mic_chunk.iter_mut().take(take) {
                                    *slot = q.pop_front().unwrap_or(0.0);
                                }
                            }
                            if let Ok(mut q) = sys_ring.lock() {
                                let take = q.len().min(n);
                                for slot in sys_chunk.iter_mut().take(take) {
                                    *slot = q.pop_front().unwrap_or(0.0);
                                }
                            }

                            for i in 0..n {
                                mixed.push(soft_limit(mic_chunk[i] + sys_chunk[i]));
                            }

                            publish_rms(&mixed, &rms_bits);
                            if let Ok(guard) = recorder_sink.try_lock() {
                                if let Some(rec_tx) = guard.as_ref() {
                                    let _ = rec_tx.try_send(mixed.clone());
                                }
                            }
                            if let Some(tx) = &stt_tx {
                                let at16 = to_16k.process(&mixed);
                                if !at16.is_empty() {
                                    let _ = tx.try_send(at16);
                                }
                            }
                        }
                    }
                })
                .context("spawn audio-call-mixer thread")?;

            let device_name = format!("{sys_label} + {mic_name}");
            Ok(Self {
                _backend: CaptureBackend::CallMix {
                    _mic: mic_stream,
                    #[cfg(target_os = "macos")]
                    _sys_mac: sys_backend,
                    #[cfg(not(target_os = "macos"))]
                    _sys_cpal: sys_backend,
                    stop,
                    mixer: Some(mixer),
                },
                device_name,
                source_mode: AudioSourceMode::CallMix,
            })
        }
    }
}

fn push_ring(ring: &Mutex<VecDeque<f32>>, samples: &[f32], max_len: usize) {
    if samples.is_empty() {
        return;
    }
    if let Ok(mut q) = ring.lock() {
        if q.len() + samples.len() > max_len {
            let drop_n = (q.len() + samples.len()).saturating_sub(max_len);
            let actual = drop_n.min(q.len());
            q.drain(..actual);
        }
        q.extend(samples.iter().copied());
    }
}

/// Conditioning + dual-rate fan-out pipeline for a single capture source.
struct SingleSourcePipeline {
    conditioner: AudioConditioner,
    to_16k: LinearResampler,
    to_48k: LinearResampler,
    stt_tx: Option<SyncSender<Vec<f32>>>,
    recorder_sink: RecorderSink,
    rms_bits: Arc<AtomicU32>,
    scratch: Vec<f32>,
}

impl SingleSourcePipeline {
    fn new(
        in_rate: u32,
        stt_tx: Option<SyncSender<Vec<f32>>>,
        recorder_sink: RecorderSink,
        rms_bits: Arc<AtomicU32>,
    ) -> Self {
        Self {
            conditioner: AudioConditioner::new(in_rate),
            to_16k: LinearResampler::new(in_rate, TARGET_SAMPLE_RATE),
            to_48k: LinearResampler::new(in_rate, RECORDING_SAMPLE_RATE),
            stt_tx,
            recorder_sink,
            rms_bits,
            scratch: Vec::with_capacity(2048),
        }
    }

    fn push_mono(&mut self, mono: &[f32]) {
        if mono.is_empty() {
            return;
        }
        self.scratch.clear();
        self.scratch.extend_from_slice(mono);
        self.conditioner.process_in_place(&mut self.scratch);

        publish_rms(&self.scratch, &self.rms_bits);

        // Fan-out 48 kHz clean audio to live Sermon Recorder if currently recording.
        if let Ok(guard) = self.recorder_sink.try_lock() {
            if let Some(rec_tx) = guard.as_ref() {
                let at48 = self.to_48k.process(&self.scratch);
                if !at48.is_empty() {
                    let _ = rec_tx.try_send(at48);
                }
            }
        }

        // Fan-out 16 kHz clean audio to local ONNX STT worker if active.
        if let Some(tx) = &self.stt_tx {
            let at16 = self.to_16k.process(&self.scratch);
            if !at16.is_empty() {
                let _ = tx.try_send(at16);
            }
        }
    }
}

fn publish_rms(samples: &[f32], rms_bits: &AtomicU32) {
    let level = compute_rms(samples);
    let prev = f32::from_bits(rms_bits.load(Ordering::Relaxed));
    let smoothed = prev * 0.65 + level * 0.35;
    rms_bits.store(smoothed.to_bits(), Ordering::Relaxed);
}

fn resolve_mic_device(preferred_device: Option<&str>) -> Result<(Device, String)> {
    let host = cpal::default_host();
    let device = if let Some(wanted) = preferred_device {
        host.input_devices()
            .ok()
            .and_then(|mut iter| {
                iter.find(|d| d.description().ok().is_some_and(|desc| desc.name() == wanted))
            })
            .or_else(|| host.default_input_device())
    } else {
        host.default_input_device()
    }
    .ok_or_else(|| anyhow!("No microphone or audio input device found"))?;

    let device_name =
        device.description().map(|d| d.name().to_string()).unwrap_or_else(|_| "Default Mic".into());
    Ok((device, device_name))
}

#[cfg(target_os = "windows")]
fn resolve_windows_loopback_device() -> Result<(Device, String, StreamConfig, SampleFormat)> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| anyhow!("No Windows audio output device found for WASAPI loopback"))?;
    let device_name =
        device.description().map(|d| d.name().to_string()).unwrap_or_else(|_| "System Output".into());
    let supported = device
        .default_output_config()
        .with_context(|| format!("Could not read WASAPI loopback format for {device_name}"))?;
    let sample_format = supported.sample_format();
    let config: StreamConfig = supported.into();
    Ok((device, device_name, config, sample_format))
}

#[cfg(target_os = "linux")]
fn find_linux_monitor_device() -> Option<(Device, String)> {
    let host = cpal::default_host();
    let devices = host.input_devices().ok()?;
    for dev in devices {
        if let Ok(desc) = dev.description() {
            let name = desc.name().to_string();
            let lower = name.to_ascii_lowercase();
            if lower.contains("monitor") {
                return Some((dev, name));
            }
        }
    }
    None
}

fn build_cpal_input_stream(
    device: &Device,
    config: StreamConfig,
    sample_format: SampleFormat,
    mut on_mono: impl FnMut(&[f32]) + Send + 'static,
) -> Result<Stream> {
    let channels = config.channels.max(1) as usize;
    let err_fn = |err| {
        eprintln!("bible-rs audio input error: {err}");
    };
    let mut mono = Vec::with_capacity(1024);

    let stream = match sample_format {
        SampleFormat::F32 => device.build_input_stream(
            config,
            move |data: &[f32], _| {
                mono.clear();
                mix_to_mono(data, channels, |s| s, &mut mono);
                on_mono(&mono);
            },
            err_fn,
            None,
        )?,
        SampleFormat::I16 => device.build_input_stream(
            config,
            move |data: &[i16], _| {
                mono.clear();
                mix_to_mono(data, channels, |s| s as f32 / i16::MAX as f32, &mut mono);
                on_mono(&mono);
            },
            err_fn,
            None,
        )?,
        SampleFormat::U16 => device.build_input_stream(
            config,
            move |data: &[u16], _| {
                mono.clear();
                mix_to_mono(data, channels, |s| (s as f32 / 32768.0) - 1.0, &mut mono);
                on_mono(&mono);
            },
            err_fn,
            None,
        )?,
        SampleFormat::I32 => device.build_input_stream(
            config,
            move |data: &[i32], _| {
                mono.clear();
                mix_to_mono(data, channels, |s| s as f32 / i32::MAX as f32, &mut mono);
                on_mono(&mono);
            },
            err_fn,
            None,
        )?,
        SampleFormat::F64 => device.build_input_stream(
            config,
            move |data: &[f64], _| {
                mono.clear();
                mix_to_mono(data, channels, |s| s as f32, &mut mono);
                on_mono(&mono);
            },
            err_fn,
            None,
        )?,
        other => {
            return Err(anyhow!("Unsupported audio sample format: {other:?}"));
        }
    };
    Ok(stream)
}

/// Mixes interleaved multi-channel samples into mono `f32`.
pub(crate) fn mix_to_mono<T: Copy>(
    interleaved: &[T],
    channels: usize,
    to_f32: impl Fn(T) -> f32,
    out: &mut Vec<f32>,
) {
    if channels <= 1 {
        out.extend(interleaved.iter().copied().map(to_f32));
        return;
    }
    let inv = 1.0 / channels as f32;
    for frame in interleaved.chunks_exact(channels) {
        let mut sum = 0.0f32;
        for &s in frame {
            sum += to_f32(s);
        }
        out.push(sum * inv);
    }
}

/// Computes root-mean-square amplitude in `[0.0, 1.0]`.
pub(crate) fn compute_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let mean_sq = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
    mean_sq.sqrt().clamp(0.0, 1.0)
}

/// Streaming linear resampler from an arbitrary input sample rate to `out_rate`.
pub(crate) struct LinearResampler {
    in_rate: u32,
    out_rate: u32,
    /// Fractional read position in input sample space relative to the current chunk.
    pos: f64,
    /// Last sample from the previous chunk for seamless cross-boundary interpolation.
    prev: f32,
    has_prev: bool,
}

impl LinearResampler {
    pub fn new(in_rate: u32, out_rate: u32) -> Self {
        Self { in_rate: in_rate.max(1), out_rate: out_rate.max(1), pos: 0.0, prev: 0.0, has_prev: false }
    }

    pub fn process(&mut self, input: &[f32]) -> Vec<f32> {
        if input.is_empty() {
            return Vec::new();
        }
        if self.in_rate == self.out_rate {
            self.prev = *input.last().unwrap_or(&0.0);
            self.has_prev = true;
            return input.to_vec();
        }

        let step = self.in_rate as f64 / self.out_rate as f64;
        let est = ((input.len() as f64 / step).ceil() as usize).saturating_add(2);
        let mut out = Vec::with_capacity(est);
        let n = input.len() as f64;

        while self.pos < n {
            let idx = self.pos.floor() as isize;
            let frac = (self.pos - idx as f64) as f32;
            let s0 =
                if idx < 0 { if self.has_prev { self.prev } else { input[0] } } else { input[idx as usize] };
            let next_idx = idx + 1;
            let s1 = if next_idx < 0 {
                input[0]
            } else if (next_idx as usize) < input.len() {
                input[next_idx as usize]
            } else {
                // Need the first sample of the next chunk before interpolating across the end.
                break;
            };
            out.push(s0 + (s1 - s0) * frac);
            self.pos += step;
        }

        self.pos -= n;
        self.prev = *input.last().unwrap_or(&0.0);
        self.has_prev = true;
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_mix_and_resample_48k_to_16k() {
        let mut stereo = Vec::with_capacity(4800 * 2);
        for i in 0..4800 {
            let t = i as f32 / 48_000.0;
            let s = (2.0 * std::f32::consts::PI * 440.0 * t).sin();
            stereo.push(s);
            stereo.push(s);
        }
        let mut mono = Vec::new();
        mix_to_mono(&stereo, 2, |x| x, &mut mono);
        assert_eq!(mono.len(), 4800);
        let rms = compute_rms(&mono);
        assert!((rms - std::f32::consts::FRAC_1_SQRT_2).abs() < 0.02, "rms={rms}");

        let mut resampler = LinearResampler::new(48_000, 16_000);
        let mut total = 0;
        for chunk in mono.chunks(512) {
            total += resampler.process(chunk).len();
        }
        assert!((total as isize - 1600).abs() <= 2, "total={total}");
    }

    #[test]
    fn conditioner_removes_dc_and_limits_peaks() {
        let mut cond = AudioConditioner::new(48_000);

        // 1. Constant DC offset should be high-passed down near 0.
        let mut dc = vec![0.4f32; 48_000];
        cond.process_in_place(&mut dc);
        let tail_mean: f32 = dc[40_000..].iter().map(|x| x.abs()).sum::<f32>() / 8_000.0;
        assert!(tail_mean < 0.01, "expected DC removed by 80 Hz HPF, got tail_mean={tail_mean}");

        // 2. Massive clipped burst should be smoothly brickwall-limited under 1.0.
        let mut loud: Vec<f32> = (0..4800)
            .map(|i| 5.0 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin())
            .collect();
        cond.process_in_place(&mut loud);
        let max_abs = loud.iter().fold(0.0f32, |acc, &x| acc.max(x.abs()));
        assert!(max_abs <= 0.97, "limiter failed: max_abs={max_abs}");
    }

    #[test]
    fn conditioner_attenuates_room_hiss_and_preserves_speech() {
        let mut cond = AudioConditioner::new(16_000);

        // Quiet -55 dBFS hiss (~0.0018 amplitude) should be attenuated by noise gate.
        let mut hiss: Vec<f32> = (0..16_000)
            .map(|i| 0.0018 * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 16_000.0).sin())
            .collect();
        let before = compute_rms(&hiss[8_000..]);
        cond.process_in_place(&mut hiss);
        let after = compute_rms(&hiss[8_000..]);
        assert!(
            after < before * 0.4,
            "noise gate should attenuate quiet hiss: before={before}, after={after}"
        );

        // Normal speech tone at 400 Hz (~0.08 amplitude) should pass clearly & level up gently.
        let mut speech: Vec<f32> = (0..16_000)
            .map(|i| 0.08 * (2.0 * std::f32::consts::PI * 400.0 * i as f32 / 16_000.0).sin())
            .collect();
        cond.process_in_place(&mut speech);
        let speech_rms = compute_rms(&speech[8_000..]);
        assert!(speech_rms > 0.05 && speech_rms < 0.4, "speech_rms={speech_rms}");
    }
}
