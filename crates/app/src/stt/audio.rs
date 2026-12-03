//! Cross-platform microphone / line-in audio capture via `cpal`.
//!
//! Captures mono-mixed audio from the selected (or default) OS input device, linearly resamples it
//! to 16 kHz `f32` PCM for local ONNX speech recognition, and publishes a smoothed RMS level for
//! the live microphone meter.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::SyncSender;

use anyhow::{Context, Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};

/// Target sample rate expected by Parakeet, Moonshine, and Silero VAD.
pub const TARGET_SAMPLE_RATE: u32 = 16_000;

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

/// Active `cpal` input stream. Dropping this struct stops microphone capture cleanly.
pub struct AudioCapture {
    _stream: Stream,
    pub device_name: String,
}

impl AudioCapture {
    /// Opens the requested input device (or the OS default input device when `preferred_device` is
    /// `None` or not found) and streams 16 kHz mono `f32` chunks into `tx`.
    pub fn start(
        preferred_device: Option<&str>,
        tx: SyncSender<Vec<f32>>,
        rms_bits: Arc<AtomicU32>,
    ) -> Result<Self> {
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

        let supported = device
            .default_input_config()
            .with_context(|| format!("Could not read input format for {device_name}"))?;
        let sample_format = supported.sample_format();
        let config: StreamConfig = supported.into();
        let channels = config.channels.max(1) as usize;
        let in_rate = config.sample_rate;

        let err_fn = |err| {
            eprintln!("bible-rs audio input error: {err}");
        };

        let mut resampler = LinearResampler::new(in_rate, TARGET_SAMPLE_RATE);

        let stream = match sample_format {
            SampleFormat::F32 => {
                let tx = tx.clone();
                let rms = rms_bits.clone();
                device.build_input_stream(
                    config,
                    move |data: &[f32], _| {
                        process_interleaved_f32(data, channels, &mut resampler, &tx, &rms);
                    },
                    err_fn,
                    None,
                )?
            }
            SampleFormat::I16 => {
                let tx = tx.clone();
                let rms = rms_bits.clone();
                let mut mono = Vec::with_capacity(1024);
                device.build_input_stream(
                    config,
                    move |data: &[i16], _| {
                        mono.clear();
                        mix_to_mono(data, channels, |s| s as f32 / i16::MAX as f32, &mut mono);
                        push_mono(&mono, &mut resampler, &tx, &rms);
                    },
                    err_fn,
                    None,
                )?
            }
            SampleFormat::U16 => {
                let tx = tx.clone();
                let rms = rms_bits.clone();
                let mut mono = Vec::with_capacity(1024);
                device.build_input_stream(
                    config,
                    move |data: &[u16], _| {
                        mono.clear();
                        mix_to_mono(data, channels, |s| (s as f32 / 32768.0) - 1.0, &mut mono);
                        push_mono(&mono, &mut resampler, &tx, &rms);
                    },
                    err_fn,
                    None,
                )?
            }
            SampleFormat::I32 => {
                let tx = tx.clone();
                let rms = rms_bits.clone();
                let mut mono = Vec::with_capacity(1024);
                device.build_input_stream(
                    config,
                    move |data: &[i32], _| {
                        mono.clear();
                        mix_to_mono(data, channels, |s| s as f32 / i32::MAX as f32, &mut mono);
                        push_mono(&mono, &mut resampler, &tx, &rms);
                    },
                    err_fn,
                    None,
                )?
            }
            SampleFormat::F64 => {
                let tx = tx.clone();
                let rms = rms_bits.clone();
                let mut mono = Vec::with_capacity(1024);
                device.build_input_stream(
                    config,
                    move |data: &[f64], _| {
                        mono.clear();
                        mix_to_mono(data, channels, |s| s as f32, &mut mono);
                        push_mono(&mono, &mut resampler, &tx, &rms);
                    },
                    err_fn,
                    None,
                )?
            }
            other => {
                return Err(anyhow!("Unsupported microphone sample format: {other:?}"));
            }
        };

        stream.play().with_context(|| format!("Could not start audio capture on {device_name}"))?;
        Ok(Self { _stream: stream, device_name })
    }
}

fn process_interleaved_f32(
    data: &[f32],
    channels: usize,
    resampler: &mut LinearResampler,
    tx: &SyncSender<Vec<f32>>,
    rms_bits: &AtomicU32,
) {
    let mut mono = Vec::with_capacity(data.len() / channels.max(1) + 1);
    mix_to_mono(data, channels, |s| s, &mut mono);
    push_mono(&mono, resampler, tx, rms_bits);
}

fn push_mono(mono: &[f32], resampler: &mut LinearResampler, tx: &SyncSender<Vec<f32>>, rms_bits: &AtomicU32) {
    if mono.is_empty() {
        return;
    }
    let level = compute_rms(mono);
    // Smooth EMA on the live level meter so it feels responsive without jitter.
    let prev = f32::from_bits(rms_bits.load(Ordering::Relaxed));
    let smoothed = prev * 0.65 + level * 0.35;
    rms_bits.store(smoothed.to_bits(), Ordering::Relaxed);

    let resampled = resampler.process(mono);
    if !resampled.is_empty() {
        // Non-blocking send: drop oldest/excess frames under heavy CPU load rather than blocking
        // the real-time audio callback thread.
        let _ = tx.try_send(resampled);
    }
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

/// Streaming linear resampler from an arbitrary input sample rate to `out_rate` (16 kHz).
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
        // 4800 stereo frames at 48 kHz = 100 ms -> ~1600 samples at 16 kHz.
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
        // Within 2 samples of exact 1600 across streaming chunk boundaries.
        assert!((total as isize - 1600).abs() <= 2, "total={total}");
    }
}
