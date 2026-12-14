//! Crash-safe 6-hour+ Sermon Audio Recorder & Staged Chunked Transcription pipeline.
//!
//! Architecture designed for long services, conferences, and calls (up to 6–12+ hours):
//! 1. **Crash-safe multi-part WAV recording (`StreamingWavWriter`)**: writes 48 kHz 16-bit mono PCM
//!    (~345 MB/hr), periodically patches the 44-byte RIFF/WAVE header every 5 seconds, and rolls
//!    cleanly to `audio-part-001.wav`, `audio-part-002.wav`, ... every 2 hours (~690 MB/part) so it
//!    never approaches WAV's 4 GB RIFF limit and survives unexpected power loss.
//! 2. **Incremental structured event log (`events.jsonl`)**: appends every finalized transcript
//!    segment and every projected Bible verse (`[00:14:22] 📖 John 3:16 (NIV)`) immediately to disk,
//!    exporting clean `transcript.md`, `transcript.txt`, and `transcript.srt`.
//! 3. **Staged Chunked Offline Transcription (`BatchTranscriber`)**: streams multi-hour WAV parts
//!    from disk in tiny 1-second buffers (constant low RAM), segments speech at natural VAD pauses
//!    into bounded 16–26 s chunks with pre-roll padding, runs local ONNX Parakeet/Moonshine
//!    chunk-by-chunk with live progress & cancellation, merges projected scripture markers, and
//!    writes polished `transcript-clean.md`, `transcript-clean.txt`, and `transcript-clean.srt`.

use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread::{self, JoinHandle};

use anyhow::{Context, Result, anyhow};
use bible_core::VerseRef;
use serde::{Deserialize, Serialize};
use transcribe_rs::vad::{EnergyVad, SileroVad, SmoothedVad, Vad};

use crate::stt::audio::{LinearResampler, RECORDING_SAMPLE_RATE, RecorderSink, TARGET_SAMPLE_RATE};
use crate::stt::engine::{self, VAD_FRAME_SAMPLES};
use crate::stt::models::{self, SttModelId};

/// Default rollover duration per WAV part: 2 hours (7,200 s ≈ 691 MB at 48 kHz 16-bit mono).
pub const DEFAULT_MAX_PART_SECS: u64 = 7_200;
/// Patch RIFF/WAVE header sizes every ~5 seconds so power loss never corrupts the recording.
const HEADER_FLUSH_SECS: u64 = 5;

/// Staged chunked transcription bounds (sweet spot for Parakeet TDT v3 & Moonshine accuracy).
/// Target clean pause split after ~18 s; hard cap continuous monologue at 26 s with 0.6 s overlap.
const BATCH_SOFT_CHUNK_SAMPLES: usize = TARGET_SAMPLE_RATE as usize * 18;
const BATCH_MAX_CHUNK_SAMPLES: usize = TARGET_SAMPLE_RATE as usize * 26;
const BATCH_OVERLAP_SAMPLES: usize = (TARGET_SAMPLE_RATE as usize * 6) / 10;
const BATCH_MIN_CHUNK_SAMPLES: usize = (TARGET_SAMPLE_RATE as usize * 35) / 100;

/// Single structured entry persisted crash-safely into `events.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SermonEvent {
    Transcript { start_secs: f64, end_secs: f64, text: String },
    Verse { at_secs: f64, reference: String, translation: String, text: String },
}

impl SermonEvent {
    pub fn timestamp_secs(&self) -> f64 {
        match self {
            SermonEvent::Transcript { start_secs, .. } => *start_secs,
            SermonEvent::Verse { at_secs, .. } => *at_secs,
        }
    }
}

/// Optional user-editable metadata persisted in `<sermon_dir>/meta.json`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SermonMeta {
    pub title: String,
}

/// Summary of a saved sermon directory on disk.
#[derive(Debug, Clone)]
pub struct SermonSummary {
    pub dir: PathBuf,
    pub name: String,
    pub title: String,
    pub part_count: usize,
    pub duration_secs: f64,
    pub has_clean_transcript: bool,
    pub has_draft_transcript: bool,
}

/// Parsed item from `transcript-clean.md` or `transcript.md` for rich in-app display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscriptItem {
    Verse {
        timestamp: String,
        reference_label: String,
        translation: String,
        verse_ref: Option<VerseRef>,
        text: String,
    },
    Spoken {
        timestamp: String,
        text: String,
        mentioned_verses: Vec<VerseRef>,
    },
}

/// Live progress snapshot for an in-flight staged batch transcription job.
#[derive(Debug, Clone)]
pub struct BatchProgress {
    pub sermon_dir: PathBuf,
    pub sermon_name: String,
    pub stage: String,
    pub chunks_done: usize,
    pub audio_secs_done: f64,
    pub audio_secs_total: f64,
}

impl BatchProgress {
    pub fn fraction(&self) -> f32 {
        if self.audio_secs_total <= 0.01 {
            return 0.0;
        }
        (self.audio_secs_done / self.audio_secs_total).clamp(0.0, 1.0) as f32
    }

    pub fn summary(&self) -> String {
        if self.audio_secs_total > 0.5 {
            format!(
                "{} · {} / {} ({:.0}%)",
                self.stage,
                format_hms(self.audio_secs_done),
                format_hms(self.audio_secs_total),
                self.fraction() * 100.0
            )
        } else {
            self.stage.clone()
        }
    }
}

/// Event emitted from the background staged batch transcription worker.
#[derive(Debug, Clone)]
pub enum BatchEvent {
    Progress(BatchProgress),
    Finished { dir: PathBuf, result: Result<usize, String> },
}

/// Crash-safe multi-part 16-bit mono PCM WAV writer.
pub struct StreamingWavWriter {
    dir: PathBuf,
    sample_rate: u32,
    max_part_samples: u64,
    flush_every_samples: u64,
    part_index: u32,
    part_samples: u64,
    since_header_flush: u64,
    total_samples: u64,
    file: Option<File>,
    pcm_buf: Vec<u8>,
    part_paths: Vec<PathBuf>,
}

impl StreamingWavWriter {
    pub fn create(dir: &Path, sample_rate: u32, max_part_secs: u64) -> Result<Self> {
        fs::create_dir_all(dir)
            .with_context(|| format!("Could not create sermon folder {}", dir.display()))?;
        let sr = sample_rate.max(8_000);
        let mut writer = Self {
            dir: dir.to_path_buf(),
            sample_rate: sr,
            max_part_samples: max_part_secs.max(1).saturating_mul(sr as u64),
            flush_every_samples: HEADER_FLUSH_SECS.saturating_mul(sr as u64),
            part_index: 0,
            part_samples: 0,
            since_header_flush: 0,
            total_samples: 0,
            file: None,
            pcm_buf: Vec::with_capacity(8192),
            part_paths: Vec::new(),
        };
        writer.open_next_part()?;
        Ok(writer)
    }

    fn open_next_part(&mut self) -> Result<()> {
        self.finalize_current_part()?;
        self.part_index += 1;
        let path = self.dir.join(format!("audio-part-{:03}.wav", self.part_index));
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&path)
            .with_context(|| format!("Could not create WAV part {}", path.display()))?;
        write_wav_header(&mut file, self.sample_rate, 1, 0)?;
        self.file = Some(file);
        self.part_samples = 0;
        self.since_header_flush = 0;
        self.part_paths.push(path);
        Ok(())
    }

    fn patch_current_header(&mut self) -> Result<()> {
        let Some(file) = self.file.as_mut() else {
            return Ok(());
        };
        let data_bytes = (self.part_samples.saturating_mul(2)).min(u32::MAX as u64 - 44) as u32;
        file.flush()?;
        file.seek(SeekFrom::Start(0))?;
        write_wav_header(file, self.sample_rate, 1, data_bytes)?;
        file.seek(SeekFrom::End(0))?;
        file.flush()?;
        self.since_header_flush = 0;
        Ok(())
    }

    fn finalize_current_part(&mut self) -> Result<()> {
        if self.file.is_some() {
            self.patch_current_header()?;
            self.file = None;
        }
        Ok(())
    }

    /// Writes `f32` mono samples (`[-1.0, 1.0]`) as 16-bit little-endian PCM, rolling cleanly to
    /// the next numbered WAV part when `max_part_samples` is reached.
    pub fn write_f32(&mut self, samples: &[f32]) -> Result<()> {
        let mut offset = 0;

        while offset < samples.len() {
            if self.part_samples >= self.max_part_samples {
                self.open_next_part()?;
            }
            let room = (self.max_part_samples - self.part_samples) as usize;
            let take = (samples.len() - offset).min(room).min(4096);
            self.pcm_buf.clear();
            for &s in &samples[offset..offset + take] {
                let clamped = if s.is_finite() { s.clamp(-1.0, 1.0) } else { 0.0 };
                let q = (clamped * 32767.0).round() as i16;
                self.pcm_buf.extend_from_slice(&q.to_le_bytes());
            }
            if let Some(file) = self.file.as_mut() {
                file.write_all(&self.pcm_buf)?;
            }
            offset += take;
            self.part_samples += take as u64;
            self.total_samples += take as u64;
            self.since_header_flush += take as u64;

            if self.since_header_flush >= self.flush_every_samples {
                self.patch_current_header()?;
            }
        }
        Ok(())
    }

    pub fn part_count(&self) -> u32 {
        self.part_index
    }

    pub fn total_samples(&self) -> u64 {
        self.total_samples
    }

    pub fn part_paths(&self) -> &[PathBuf] {
        &self.part_paths
    }

    pub fn finish(mut self) -> Result<Vec<PathBuf>> {
        self.finalize_current_part()?;
        Ok(std::mem::take(&mut self.part_paths))
    }
}

impl Drop for StreamingWavWriter {
    fn drop(&mut self) {
        let _ = self.finalize_current_part();
    }
}

fn write_wav_header(file: &mut File, sample_rate: u32, channels: u16, data_bytes: u32) -> Result<()> {
    let bits_per_sample: u16 = 16;
    let block_align: u16 = channels * (bits_per_sample / 8);
    let byte_rate: u32 = sample_rate * block_align as u32;
    let riff_size: u32 = 36u32.saturating_add(data_bytes);

    let mut hdr = [0u8; 44];
    hdr[0..4].copy_from_slice(b"RIFF");
    hdr[4..8].copy_from_slice(&riff_size.to_le_bytes());
    hdr[8..12].copy_from_slice(b"WAVE");
    hdr[12..16].copy_from_slice(b"fmt ");
    hdr[16..20].copy_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    hdr[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM format = 1
    hdr[22..24].copy_from_slice(&channels.to_le_bytes());
    hdr[24..28].copy_from_slice(&sample_rate.to_le_bytes());
    hdr[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    hdr[32..34].copy_from_slice(&block_align.to_le_bytes());
    hdr[34..36].copy_from_slice(&bits_per_sample.to_le_bytes());
    hdr[36..40].copy_from_slice(b"data");
    hdr[40..44].copy_from_slice(&data_bytes.to_le_bytes());
    file.write_all(&hdr)?;
    Ok(())
}

/// Streaming reader for 16-bit PCM WAV files (never loads the whole file into memory).
pub struct WavSampleReader {
    reader: BufReader<File>,
    pub sample_rate: u32,
    pub channels: u16,
    pub total_frames: u64,
    frames_read: u64,
    raw_buf: Vec<u8>,
}

impl WavSampleReader {
    pub fn open(path: &Path) -> Result<Self> {
        let mut file =
            File::open(path).with_context(|| format!("Could not open WAV file {}", path.display()))?;
        let mut riff = [0u8; 12];
        file.read_exact(&mut riff).context("WAV file truncated before RIFF header")?;
        if &riff[0..4] != b"RIFF" || &riff[8..12] != b"WAVE" {
            return Err(anyhow!("Not a valid RIFF/WAVE file: {}", path.display()));
        }

        let mut sample_rate = 0u32;
        let mut channels = 0u16;
        let mut data_bytes = 0u64;
        let mut found_data = false;

        loop {
            let mut chunk_hdr = [0u8; 8];
            if file.read_exact(&mut chunk_hdr).is_err() {
                break;
            }
            let id = &chunk_hdr[0..4];
            let size = u32::from_le_bytes([chunk_hdr[4], chunk_hdr[5], chunk_hdr[6], chunk_hdr[7]]) as u64;
            if id == b"fmt " {
                let mut fmt = vec![0u8; size as usize];
                file.read_exact(&mut fmt)?;
                if fmt.len() < 16 {
                    return Err(anyhow!("Malformed WAV fmt chunk"));
                }
                let audio_fmt = u16::from_le_bytes([fmt[0], fmt[1]]);
                if audio_fmt != 1 {
                    return Err(anyhow!("Unsupported WAV format {audio_fmt} (only 16-bit PCM supported)"));
                }
                channels = u16::from_le_bytes([fmt[2], fmt[3]]);
                sample_rate = u32::from_le_bytes([fmt[4], fmt[5], fmt[6], fmt[7]]);
                let bits_per_sample = u16::from_le_bytes([fmt[14], fmt[15]]);
                if bits_per_sample != 16 {
                    return Err(anyhow!("Unsupported WAV bit depth {bits_per_sample} (expected 16-bit)"));
                }
            } else if id == b"data" {
                data_bytes = size;
                found_data = true;
                break;
            } else {
                // Skip unknown chunk (pad to even byte boundary per RIFF spec).
                let skip = size + (size % 2);
                file.seek(SeekFrom::Current(skip as i64))?;
            }
        }

        if !found_data || sample_rate == 0 || channels == 0 {
            return Err(anyhow!("WAV file missing fmt/data chunk: {}", path.display()));
        }
        // If a crash prevented final header patching and data_bytes == 0, derive from remaining file size.
        if data_bytes == 0 {
            let pos = file.stream_position()?;
            let len = file.metadata()?.len();
            data_bytes = len.saturating_sub(pos);
        }
        let frame_bytes = (channels as u64) * 2;
        let total_frames = data_bytes / frame_bytes.max(2);

        Ok(Self {
            reader: BufReader::with_capacity(64 * 1024, file),
            sample_rate,
            channels,
            total_frames,
            frames_read: 0,
            raw_buf: Vec::new(),
        })
    }

    pub fn duration_secs(&self) -> f64 {
        self.total_frames as f64 / self.sample_rate.max(1) as f64
    }

    /// Reads up to `max_frames` mono `f32` samples into `out`. Returns `0` at EOF.
    pub fn read_mono_f32(&mut self, max_frames: usize, out: &mut Vec<f32>) -> Result<usize> {
        out.clear();
        let remaining = self.total_frames.saturating_sub(self.frames_read) as usize;
        let want = max_frames.min(remaining);
        if want == 0 {
            return Ok(0);
        }
        let ch = self.channels.max(1) as usize;
        let want_bytes = want * ch * 2;
        self.raw_buf.resize(want_bytes, 0);
        let mut got = 0;
        while got < want_bytes {
            let n = self.reader.read(&mut self.raw_buf[got..])?;
            if n == 0 {
                break;
            }
            got += n;
        }
        let got_frames = got / (ch * 2);
        let inv_ch = 1.0 / ch as f32;
        out.reserve(got_frames);
        for f in 0..got_frames {
            let mut sum = 0.0f32;
            for c in 0..ch {
                let idx = (f * ch + c) * 2;
                let sample = i16::from_le_bytes([self.raw_buf[idx], self.raw_buf[idx + 1]]);
                sum += sample as f32 / 32768.0;
            }
            out.push(sum * inv_ch);
        }
        self.frames_read += got_frames as u64;
        Ok(got_frames)
    }
}

/// Active live Sermon recording handle.
pub struct SermonRecorder {
    session_dir: PathBuf,
    title: String,
    audio_tx: Option<SyncSender<Vec<f32>>>,
    writer_thread: Option<JoinHandle<Result<()>>>,
    samples_written: Arc<AtomicU64>,
    part_count: Arc<AtomicU32>,
    events: Vec<SermonEvent>,
    events_file: Option<BufWriter<File>>,
    last_transcript_end: f64,
}

impl SermonRecorder {
    /// Starts a new crash-safe sermon recording inside `<data_dir>/sermons/<timestamp>/`
    /// and attaches it immediately to `recorder_sink`.
    pub fn start(data_dir: &Path, recorder_sink: &RecorderSink) -> Result<Self> {
        let base_stamp = session_timestamp_string();
        let root = sermons_root(data_dir);
        let (stamp, session_dir) = unique_session_dir(&root, &base_stamp)?;
        let title = default_title_for_name(&stamp);

        let events_path = session_dir.join("events.jsonl");
        let events_file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&events_path)
            .with_context(|| format!("Could not open {}", events_path.display()))?;

        let (tx, rx) = mpsc::sync_channel::<Vec<f32>>(128);
        let samples_written = Arc::new(AtomicU64::new(0));
        let part_count = Arc::new(AtomicU32::new(1));

        let dir_bg = session_dir.clone();
        let written_bg = samples_written.clone();
        let parts_bg = part_count.clone();

        let writer_thread = thread::Builder::new()
            .name("sermon-wav-writer".into())
            .spawn(move || {
                let mut writer =
                    StreamingWavWriter::create(&dir_bg, RECORDING_SAMPLE_RATE, DEFAULT_MAX_PART_SECS)?;
                while let Ok(chunk) = rx.recv() {
                    writer.write_f32(&chunk)?;
                    written_bg.store(writer.total_samples(), Ordering::Relaxed);
                    parts_bg.store(writer.part_count(), Ordering::Relaxed);
                }
                writer.finish()?;
                Ok(())
            })
            .context("spawn sermon-wav-writer thread")?;

        if let Ok(mut guard) = recorder_sink.lock() {
            *guard = Some(tx.clone());
        }

        Ok(Self {
            session_dir,
            title,
            audio_tx: Some(tx),
            writer_thread: Some(writer_thread),
            samples_written,
            part_count,
            events: Vec::new(),
            events_file: Some(BufWriter::new(events_file)),
            last_transcript_end: 0.0,
        })
    }

    /// Elapsed recorded audio duration in seconds (derived from actual samples written).
    pub fn elapsed_secs(&self) -> f64 {
        self.samples_written.load(Ordering::Relaxed) as f64 / RECORDING_SAMPLE_RATE as f64
    }

    pub fn part_count(&self) -> u32 {
        self.part_count.load(Ordering::Relaxed)
    }

    pub fn session_dir(&self) -> &Path {
        &self.session_dir
    }

    pub fn verse_count(&self) -> usize {
        self.events.iter().filter(|e| matches!(e, SermonEvent::Verse { .. })).count()
    }

    /// Appends a finalized spoken transcript line immediately to `events.jsonl`.
    pub fn log_transcript(&mut self, text: &str) {
        let cleaned = text.trim();
        if cleaned.is_empty() {
            return;
        }
        let end = self.elapsed_secs();
        // Estimate segment start from word count (clamped cleanly after the previous segment).
        let est_dur = (cleaned.split_whitespace().count() as f64 / 2.6).clamp(1.2, 12.0);
        let start = (end - est_dur).max(self.last_transcript_end).max(0.0);
        let end = end.max(start + 0.4);
        self.last_transcript_end = end;

        self.append_event(SermonEvent::Transcript {
            start_secs: start,
            end_secs: end,
            text: cleaned.to_string(),
        });
    }

    /// Appends a projected Bible verse event immediately to `events.jsonl`.
    pub fn log_verse(&mut self, reference: &str, translation: &str, text: &str) {
        let at_secs = self.elapsed_secs();
        self.append_event(SermonEvent::Verse {
            at_secs,
            reference: reference.to_string(),
            translation: translation.to_string(),
            text: text.trim().to_string(),
        });
    }

    fn append_event(&mut self, ev: SermonEvent) {
        if let Some(f) = self.events_file.as_mut()
            && let Ok(line) = serde_json::to_string(&ev)
        {
            let _ = writeln!(f, "{line}");
            let _ = f.flush();
        }
        self.events.push(ev);
    }

    /// Stops recording, detaches from `recorder_sink`, finalizes the WAV header cleanly, and
    /// writes `transcript.md`, `transcript.txt`, and `transcript.srt`.
    pub fn stop(mut self, recorder_sink: &RecorderSink) -> Result<SermonSummary> {
        if let Ok(mut guard) = recorder_sink.lock() {
            *guard = None;
        }
        self.audio_tx.take();
        if let Some(h) = self.writer_thread.take() {
            h.join().map_err(|_| anyhow!("Recording writer stopped unexpectedly"))??;
        }
        if let Some(mut f) = self.events_file.take() {
            let _ = f.flush();
        }

        write_exports(&self.session_dir, "transcript", &self.title, &self.events)?;
        let duration_secs = self.elapsed_secs();
        let part_count = self.part_count() as usize;
        let name = self
            .session_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.title.clone());
        let title = load_title(&self.session_dir);
        let has_draft_transcript =
            !self.events.is_empty() || self.session_dir.join("transcript.md").is_file();
        Ok(SermonSummary {
            dir: self.session_dir,
            name,
            title,
            part_count,
            duration_secs,
            has_clean_transcript: false,
            has_draft_transcript,
        })
    }
}

/// Root folder for all saved sermons: `<data_dir>/sermons/`.
pub fn sermons_root(data_dir: &Path) -> PathBuf {
    data_dir.join("sermons")
}

/// Turns a session folder name like `2026-04-12_10-30-00` into a friendly default title.
pub fn default_title_for_name(name: &str) -> String {
    if let Some((date, time)) = name.split_once('_') {
        let hm = time.replace('-', ":");
        let hm = hm.get(..5).unwrap_or(&hm);
        format!("Sermon {date} {hm}")
    } else if name.is_empty() {
        "Sermon".into()
    } else {
        format!("Sermon {name}")
    }
}

/// Loads the user-assigned title from `<dir>/meta.json`, falling back to a friendly default.
pub fn load_title(dir: &Path) -> String {
    let meta_path = dir.join("meta.json");
    if let Ok(raw) = fs::read_to_string(meta_path)
        && let Ok(meta) = serde_json::from_str::<SermonMeta>(&raw)
    {
        let trimmed = meta.title.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    default_title_for_name(&name)
}

/// Persists a user-assigned title to `<dir>/meta.json`.
pub fn save_title(dir: &Path, title: &str) -> Result<()> {
    let trimmed = title.trim();
    let meta_path = dir.join("meta.json");
    if trimmed.is_empty() {
        if meta_path.is_file() {
            fs::remove_file(&meta_path)?;
        }
        return Ok(());
    }
    let json = serde_json::to_string_pretty(&SermonMeta { title: trimmed.to_string() })?;
    fs::write(&meta_path, json).with_context(|| format!("Could not write {}", meta_path.display()))
}

/// Permanently removes a saved sermon folder from disk.
pub fn delete_sermon(dir: &Path) -> Result<()> {
    if !dir.is_dir() {
        return Err(anyhow!("Sermon folder does not exist: {}", dir.display()));
    }
    fs::remove_dir_all(dir).with_context(|| format!("Could not delete {}", dir.display()))
}

/// Lists the most recent saved sermon folders (newest first).
pub fn list_recent_sermons(data_dir: &Path, limit: usize) -> Vec<SermonSummary> {
    let root = sermons_root(data_dir);
    let Ok(entries) = fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    dirs.reverse();

    let mut out = Vec::new();
    for dir in dirs.into_iter().take(limit) {
        let parts = discover_wav_parts(&dir);
        let has_clean_transcript = dir.join("transcript-clean.md").is_file();
        let has_draft_transcript = dir.join("transcript.md").is_file();
        if parts.is_empty() && !has_clean_transcript && !has_draft_transcript {
            continue;
        }
        let duration_secs: f64 =
            parts.iter().filter_map(|p| WavSampleReader::open(p).ok()).map(|r| r.duration_secs()).sum();
        let name =
            dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "Sermon".into());
        let title = load_title(&dir);
        out.push(SermonSummary {
            dir,
            name,
            title,
            part_count: parts.len(),
            duration_secs,
            has_clean_transcript,
            has_draft_transcript,
        });
    }
    out
}

/// Loads the best available transcript in `dir` (`transcript-clean.md` first, else `transcript.md`).
/// Returns `Some((is_clean, markdown, plain_text))`.
pub fn load_best_transcript(dir: &Path) -> Option<(bool, String, String)> {
    let clean_md = dir.join("transcript-clean.md");
    if clean_md.is_file()
        && let Ok(md) = fs::read_to_string(&clean_md)
    {
        let txt =
            fs::read_to_string(dir.join("transcript-clean.txt")).unwrap_or_else(|_| strip_markdown(&md));
        return Some((true, md, txt));
    }
    let draft_md = dir.join("transcript.md");
    if draft_md.is_file()
        && let Ok(md) = fs::read_to_string(&draft_md)
    {
        let txt = fs::read_to_string(dir.join("transcript.txt")).unwrap_or_else(|_| strip_markdown(&md));
        return Some((false, md, txt));
    }
    None
}

fn strip_markdown(md: &str) -> String {
    md.lines()
        .map(|l| l.replace('📖', "").replace("**", "").trim_start_matches(['>', '-', '#', ' ']).to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Sanitizes non-Inter emoji characters (like `📖`) out of text before rendering in egui.
fn sanitize_ui_text(s: &str) -> String {
    s.replace('📖', "").trim().to_string()
}

/// Parses a sermon Markdown transcript (`transcript-clean.md` or `transcript.md`) into structured
/// spoken paragraphs and projected Scripture callouts with clickable [`VerseRef`] links.
pub fn parse_transcript_markdown(md: &str) -> Vec<TranscriptItem> {
    let mut items = Vec::new();
    for raw_line in md.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // Projected verse callout: `> 📖 **[00:14:22] John 3:16 (KJV)** — For God so loved...`
        if let Some(after_quote) = line.strip_prefix('>') {
            let cleaned = sanitize_ui_text(after_quote);
            if let Some(rest) = cleaned.strip_prefix("**")
                && let Some((header, tail)) = rest.split_once("**")
            {
                let header = header.trim();
                let (timestamp, ref_part) = if let Some(after_open) = header.strip_prefix('[')
                    && let Some((ts, r)) = after_open.split_once(']')
                {
                    (ts.trim().to_string(), r.trim())
                } else {
                    (String::new(), header)
                };
                let (reference_label, translation) = if let Some(open) = ref_part.rfind('(')
                    && ref_part.ends_with(')')
                {
                    (
                        ref_part[..open].trim().to_string(),
                        ref_part[open + 1..ref_part.len() - 1].trim().to_string(),
                    )
                } else {
                    (ref_part.to_string(), String::new())
                };
                let verse_ref = bible_core::reference::parse(&reference_label).map(|r| r.verse_ref());
                let text = tail.trim().trim_start_matches(['—', '–', '-', ' ']).trim().to_string();
                items.push(TranscriptItem::Verse {
                    timestamp,
                    reference_label,
                    translation,
                    verse_ref,
                    text,
                });
                continue;
            }
        }

        // Spoken segment: `- **[00:01:14]** Good morning church...`
        let body = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")).unwrap_or(line).trim();
        let body = sanitize_ui_text(body);
        if body.is_empty() {
            continue;
        }
        let (timestamp, text) = if let Some(after) = body.strip_prefix("**[")
            && let Some((ts, rest)) = after.split_once("]**")
        {
            (ts.trim().to_string(), rest.trim().to_string())
        } else if let Some(after) = body.strip_prefix('[')
            && let Some((ts, rest)) = after.split_once(']')
        {
            (ts.trim().to_string(), rest.trim().to_string())
        } else {
            (String::new(), body)
        };
        if text.is_empty() {
            continue;
        }
        let mentioned_verses = crate::pages::notes::mentioned(&text);
        items.push(TranscriptItem::Spoken { timestamp, text, mentioned_verses });
    }
    items
}

/// Finds all `audio-part-*.wav` (or any `.wav`) files in `dir`, sorted chronologically.
pub fn discover_wav_parts(dir: &Path) -> Vec<PathBuf> {
    if dir.is_file() {
        return vec![dir.to_path_buf()];
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut parts: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("wav"))
        })
        .collect();
    parts.sort();
    parts
}

/// Loads any previously logged events (e.g., projected Bible verses) from `events.jsonl`.
pub fn load_events(dir: &Path) -> Vec<SermonEvent> {
    let path = dir.join("events.jsonl");
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    raw.lines().filter_map(|line| serde_json::from_str::<SermonEvent>(line.trim()).ok()).collect()
}

/// Writes `.md`, `.txt`, and `.srt` files using `stem` (e.g., `"transcript"` or `"transcript-clean"`).
pub fn write_exports(dir: &Path, stem: &str, title: &str, events: &[SermonEvent]) -> Result<()> {
    let md = format_markdown(title, events);
    let txt = format_plain_text(title, events);
    let srt = format_srt(events);
    fs::write(dir.join(format!("{stem}.md")), md)?;
    fs::write(dir.join(format!("{stem}.txt")), txt)?;
    fs::write(dir.join(format!("{stem}.srt")), srt)?;
    Ok(())
}

/// Formats `[HH:MM:SS]` cleanly (supports arbitrary multi-hour durations like `06:14:22`).
pub fn format_hms(secs: f64) -> String {
    let total = secs.max(0.0).floor() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

/// Formats SRT subtitle timestamp `HH:MM:SS,mmm`.
pub fn format_srt_time(secs: f64) -> String {
    let total_ms = (secs.max(0.0) * 1000.0).round() as u64;
    let h = total_ms / 3_600_000;
    let m = (total_ms % 3_600_000) / 60_000;
    let s = (total_ms % 60_000) / 1_000;
    let ms = total_ms % 1_000;
    format!("{h:02}:{m:02}:{s:02},{ms:03}")
}

pub fn format_markdown(title: &str, events: &[SermonEvent]) -> String {
    let mut out = format!("# {title}\n\n");
    for ev in events {
        match ev {
            SermonEvent::Transcript { start_secs, text, .. } => {
                out.push_str(&format!("- **[{}]** {}\n", format_hms(*start_secs), text.trim()));
            }
            SermonEvent::Verse { at_secs, reference, translation, text } => {
                out.push_str(&format!(
                    "\n> 📖 **[{}] {} ({})** — {}\n\n",
                    format_hms(*at_secs),
                    reference,
                    translation,
                    text.trim()
                ));
            }
        }
    }
    out
}

pub fn format_plain_text(title: &str, events: &[SermonEvent]) -> String {
    let mut out = format!("{title}\n{}\n\n", "=".repeat(title.len().max(12)));
    for ev in events {
        match ev {
            SermonEvent::Transcript { start_secs, text, .. } => {
                out.push_str(&format!("[{}] {}\n", format_hms(*start_secs), text.trim()));
            }
            SermonEvent::Verse { at_secs, reference, translation, text } => {
                out.push_str(&format!(
                    "\n[{}] SCRIPTURE: {} ({}) — {}\n\n",
                    format_hms(*at_secs),
                    reference,
                    translation,
                    text.trim()
                ));
            }
        }
    }
    out
}

pub fn format_srt(events: &[SermonEvent]) -> String {
    let mut out = String::new();
    let mut index = 1usize;
    for ev in events {
        if let SermonEvent::Transcript { start_secs, end_secs, text } = ev {
            let t = text.trim();
            if t.is_empty() {
                continue;
            }
            let end = end_secs.max(start_secs + 0.5);
            out.push_str(&format!(
                "{index}\n{} --> {}\n{t}\n\n",
                format_srt_time(*start_secs),
                format_srt_time(end)
            ));
            index += 1;
        }
    }
    out
}

/// Bounded speech chunk emitted by `StagedChunkSplitter` for offline multi-hour transcription.
#[derive(Debug, Clone)]
pub struct SpeechChunk {
    pub start_secs: f64,
    pub end_secs: f64,
    pub samples_16k: Vec<f32>,
}

/// Streaming VAD-driven speech chunker tuned for multi-hour offline transcription:
/// - Never buffers more than ~26 seconds in RAM at any time (constant memory for 6-hour+ audio!)
/// - Splits preferentially at natural silence pauses once past 18 s (or immediately when speech stops)
/// - Hard-caps nonstop continuous speech at 26 s with 0.6 s overlap so boundary words aren't clipped.
pub struct StagedChunkSplitter {
    vad: SmoothedVad,
    frame_size: usize,
    pending: Vec<f32>,
    chunk: Vec<f32>,
    in_speech: bool,
    total_samples_seen: u64,
    chunk_start_sample: u64,
}

impl StagedChunkSplitter {
    pub fn new(vad: SmoothedVad) -> Self {
        let frame_size = vad.frame_size();
        Self {
            vad,
            frame_size,
            pending: Vec::with_capacity(frame_size * 4),
            chunk: Vec::with_capacity(BATCH_MAX_CHUNK_SAMPLES + frame_size),
            in_speech: false,
            total_samples_seen: 0,
            chunk_start_sample: 0,
        }
    }

    pub fn push_16k(&mut self, samples: &[f32], mut on_chunk: impl FnMut(SpeechChunk)) {
        self.pending.extend_from_slice(samples);
        let mut cursor = 0;
        while cursor + self.frame_size <= self.pending.len() {
            let frame = &self.pending[cursor..cursor + self.frame_size];
            cursor += self.frame_size;

            let speech_now = self.vad.is_speech(frame).unwrap_or(false);
            if speech_now {
                if !self.in_speech {
                    self.in_speech = true;
                    self.chunk.clear();
                    let prefill = self.vad.drain_prefill();
                    let pre_len = prefill.len() as u64;
                    self.chunk_start_sample = self.total_samples_seen.saturating_sub(pre_len);
                    self.chunk.extend_from_slice(&prefill);
                }
                self.chunk.extend_from_slice(frame);

                let frame_rms = crate::stt::audio::compute_rms(frame);
                let soft_breath_split = self.chunk.len() >= BATCH_SOFT_CHUNK_SAMPLES && frame_rms < 0.015;
                if self.chunk.len() >= BATCH_MAX_CHUNK_SAMPLES || soft_breath_split {
                    let end_sample = self.chunk_start_sample + self.chunk.len() as u64;
                    on_chunk(SpeechChunk {
                        start_secs: self.chunk_start_sample as f64 / TARGET_SAMPLE_RATE as f64,
                        end_secs: end_sample as f64 / TARGET_SAMPLE_RATE as f64,
                        samples_16k: self.chunk.clone(),
                    });
                    let keep_from = if soft_breath_split {
                        self.chunk.len()
                    } else {
                        self.chunk.len().saturating_sub(BATCH_OVERLAP_SAMPLES)
                    };
                    self.chunk.drain(..keep_from);
                    self.chunk_start_sample = end_sample.saturating_sub(self.chunk.len() as u64);
                }
            } else if self.in_speech {
                // Natural pause: flush whenever we have meaningful speech.
                self.in_speech = false;
                if self.chunk.len() >= BATCH_MIN_CHUNK_SAMPLES {
                    let end_sample = self.chunk_start_sample + self.chunk.len() as u64;
                    on_chunk(SpeechChunk {
                        start_secs: self.chunk_start_sample as f64 / TARGET_SAMPLE_RATE as f64,
                        end_secs: end_sample as f64 / TARGET_SAMPLE_RATE as f64,
                        samples_16k: std::mem::take(&mut self.chunk),
                    });
                } else {
                    self.chunk.clear();
                }
            }

            self.total_samples_seen += self.frame_size as u64;
        }
        if cursor > 0 {
            self.pending.drain(..cursor);
        }
    }

    pub fn flush(&mut self, mut on_chunk: impl FnMut(SpeechChunk)) {
        if self.chunk.len() >= BATCH_MIN_CHUNK_SAMPLES {
            let end_sample = self.chunk_start_sample + self.chunk.len() as u64;
            on_chunk(SpeechChunk {
                start_secs: self.chunk_start_sample as f64 / TARGET_SAMPLE_RATE as f64,
                end_secs: end_sample as f64 / TARGET_SAMPLE_RATE as f64,
                samples_16k: std::mem::take(&mut self.chunk),
            });
        }
        self.chunk.clear();
        self.pending.clear();
        self.in_speech = false;
        self.vad.reset();
    }
}

/// Controller for an asynchronous multi-hour staged offline transcription job.
pub struct BatchTranscriber {
    cancel: Arc<AtomicBool>,
    rx: Receiver<BatchEvent>,
    pub progress: BatchProgress,
}

impl BatchTranscriber {
    /// Launches staged offline transcription over all WAV parts in `sermon_dir`, writing
    /// `transcript-clean.md`, `transcript-clean.txt`, and `transcript-clean.srt` on completion.
    pub fn spawn(
        data_dir: PathBuf,
        sermon_dir: PathBuf,
        preferred_model: SttModelId,
        wake: impl Fn() + Send + 'static,
    ) -> Result<Self> {
        let Some(model) = models::first_installed(&data_dir, preferred_model) else {
            return Err(anyhow!(models::unavailable_reason(&data_dir)));
        };
        let parts = discover_wav_parts(&sermon_dir);
        if parts.is_empty() {
            return Err(anyhow!("No WAV audio files found in {}", sermon_dir.display()));
        }

        let sermon_name = load_title(&sermon_dir);
        let total_secs: f64 =
            parts.iter().filter_map(|p| WavSampleReader::open(p).ok()).map(|r| r.duration_secs()).sum();

        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        let name_bg = sermon_name.clone();
        let progress_dir = sermon_dir.clone();

        thread::Builder::new()
            .name("sermon-staged-stt".into())
            .spawn(move || {
                let res = run_staged_transcription(
                    &data_dir,
                    &sermon_dir,
                    &name_bg,
                    &parts,
                    total_secs,
                    model,
                    &cancel_bg,
                    &tx,
                    &wake,
                );
                let _ =
                    tx.send(BatchEvent::Finished { dir: sermon_dir, result: res.map_err(|e| e.to_string()) });
                wake();
            })
            .context("spawn sermon-staged-stt thread")?;

        Ok(Self {
            cancel,
            rx,
            progress: BatchProgress {
                sermon_dir: progress_dir,
                sermon_name,
                stage: format!("Loading {}…", model.short_label()),
                chunks_done: 0,
                audio_secs_done: 0.0,
                audio_secs_total: total_secs,
            },
        })
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Polls background progress. Returns `Some(Finished)` when the job ends.
    pub fn poll(&mut self) -> Option<(PathBuf, Result<usize, String>)> {
        loop {
            match self.rx.try_recv() {
                Ok(BatchEvent::Progress(p)) => self.progress = p,
                Ok(BatchEvent::Finished { dir, result }) => return Some((dir, result)),
                Err(mpsc::TryRecvError::Empty) => return None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Some((PathBuf::new(), Err("Transcription worker stopped unexpectedly.".into())));
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_staged_transcription(
    data_dir: &Path,
    sermon_dir: &Path,
    sermon_name: &str,
    parts: &[PathBuf],
    total_secs: f64,
    model: SttModelId,
    cancel: &AtomicBool,
    tx: &mpsc::Sender<BatchEvent>,
    wake: &dyn Fn(),
) -> Result<usize> {
    let mut transcriber = engine::load_transcriber(data_dir, model)?;
    let vad_path = models::silero_vad_path(data_dir);
    let vad = if vad_path.is_file() {
        if let Ok(silero) = SileroVad::new(&vad_path, 0.3) {
            SmoothedVad::new(Box::new(silero), 16, 20, 2)
        } else {
            SmoothedVad::new(Box::new(EnergyVad::new(VAD_FRAME_SAMPLES, 0.015)), 16, 20, 2)
        }
    } else {
        SmoothedVad::new(Box::new(EnergyVad::new(VAD_FRAME_SAMPLES, 0.015)), 16, 20, 2)
    };

    let mut splitter = StagedChunkSplitter::new(vad);
    let mut clean_events: Vec<SermonEvent> = Vec::new();
    let chunks_done = std::sync::atomic::AtomicUsize::new(0);
    let mut secs_processed = 0.0f64;

    let failure = std::cell::Cell::new(None);
    let mut emit_chunk = |chunk: SpeechChunk| {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        match transcriber.transcribe_16k(&chunk.samples_16k) {
            Err(e) => {
                failure.set(Some(e));
                return;
            }
            Ok(text) => {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    clean_events.push(SermonEvent::Transcript {
                        start_secs: chunk.start_secs,
                        end_secs: chunk.end_secs,
                        text: trimmed.to_string(),
                    });
                }
            }
        }
        let done = chunks_done.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = tx.send(BatchEvent::Progress(BatchProgress {
            sermon_dir: sermon_dir.to_path_buf(),
            sermon_name: sermon_name.to_string(),
            stage: format!("Transcribing chunk {done}"),
            chunks_done: done,
            audio_secs_done: chunk.end_secs.min(total_secs),
            audio_secs_total: total_secs,
        }));
        wake();
    };

    for (part_idx, part_path) in parts.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            anyhow::bail!("Cancelled by user.");
        }
        let mut reader = WavSampleReader::open(part_path)?;
        let mut resampler = LinearResampler::new(reader.sample_rate, TARGET_SAMPLE_RATE);
        let read_block = reader.sample_rate.max(8_000) as usize; // 1 second buffer -> tiny constant RAM
        let mut mono_buf = Vec::with_capacity(read_block);

        let done_now = chunks_done.load(Ordering::Relaxed);
        let _ = tx.send(BatchEvent::Progress(BatchProgress {
            sermon_dir: sermon_dir.to_path_buf(),
            sermon_name: sermon_name.to_string(),
            stage: format!("Part {}/{} · chunk {done_now}", part_idx + 1, parts.len()),
            chunks_done: done_now,
            audio_secs_done: secs_processed,
            audio_secs_total: total_secs,
        }));
        wake();

        loop {
            if cancel.load(Ordering::Relaxed) {
                anyhow::bail!("Cancelled by user.");
            }
            let got = reader.read_mono_f32(read_block, &mut mono_buf)?;
            if got == 0 {
                break;
            }
            secs_processed += got as f64 / reader.sample_rate.max(1) as f64;
            let at16 = resampler.process(&mono_buf);
            splitter.push_16k(&at16, &mut emit_chunk);
            if let Some(e) = failure.take() {
                anyhow::bail!("Offline transcription failed: {e}");
            }
        }
    }

    splitter.flush(&mut emit_chunk);
    if let Some(e) = failure.take() {
        anyhow::bail!("Offline transcription failed: {e}");
    }
    let chunks_done = chunks_done.load(Ordering::Relaxed);

    if cancel.load(Ordering::Relaxed) {
        anyhow::bail!("Cancelled by user.");
    }

    // Merge any projected Bible verses logged during the live sermon into chronological order!
    let existing = load_events(sermon_dir);
    for ev in existing {
        if matches!(ev, SermonEvent::Verse { .. }) {
            clean_events.push(ev);
        }
    }
    clean_events.sort_by(|a, b| {
        a.timestamp_secs().partial_cmp(&b.timestamp_secs()).unwrap_or(std::cmp::Ordering::Equal)
    });

    let title = format!("{} (Clean Staged Transcript)", load_title(sermon_dir));
    write_exports(sermon_dir, "transcript-clean", &title, &clean_events)?;
    Ok(chunks_done)
}

/// Generates a filesystem-safe local timestamp `YYYY-MM-DD_HH-MM-SS`.
fn session_timestamp_string() -> String {
    let unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let local = crate::time::local(unix);
    let sec = unix.rem_euclid(60);
    format!(
        "{:04}-{:02}-{:02}_{:02}-{:02}-{:02}",
        local.year, local.month, local.day, local.hour, local.minute, sec
    )
}

/// Atomically reserves a non-colliding session folder inside `root` so stopping and restarting
/// within the same second never overwrites an existing `audio-part-001.wav`.
///
/// Collision suffixes are zero-padded (`-0002`, ..., `-0010`) so lexicographic folder ordering
/// matches chronological order.
fn unique_session_dir(root: &Path, base_stamp: &str) -> Result<(String, PathBuf)> {
    fs::create_dir_all(root)?;
    let candidate = root.join(base_stamp);
    match fs::create_dir(&candidate) {
        Ok(()) => return Ok((base_stamp.to_string(), candidate)),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    for n in 2..=9999 {
        let name = format!("{base_stamp}-{n:04}");
        let dir = root.join(&name);
        match fs::create_dir(&dir) {
            Ok(()) => return Ok((name, dir)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Err(anyhow!("Could not allocate unique sermon session directory for {base_stamp}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let p = std::env::temp_dir().join(format!("bible-rs-sermon-{tag}-{nanos}"));
        let _ = fs::create_dir_all(&p);
        p
    }

    #[test]
    #[ignore = "writes 173 MB of synthetic audio"]
    fn sustained_recording() {
        let dir = temp_dir("sustained");
        let sink: RecorderSink = Default::default();
        let recorder = SermonRecorder::start(&dir, &sink).unwrap();
        let tx = sink.lock().unwrap().clone().unwrap();
        for _ in 0..180_000 {
            tx.send(vec![0.25; 480]).unwrap();
        }
        drop(tx);
        let summary = recorder.stop(&sink).unwrap();
        let mut frames = 0;
        let mut buf = Vec::new();
        for path in discover_wav_parts(&summary.dir) {
            let mut reader = WavSampleReader::open(&path).unwrap();
            while reader.read_mono_f32(4096, &mut buf).unwrap() > 0 {
                assert!(buf.iter().all(|v| (v - 0.25).abs() < 0.001));
                frames += buf.len();
            }
        }
        assert_eq!(frames, 86_400_000);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn wav_writer_rolls_over_and_preserves_samples() {
        let dir = temp_dir("wav-roll");
        let sr = 16_000u32;
        // Max 2 seconds per part, write 5 seconds -> 3 valid WAV parts (2s, 2s, 1s).
        let mut writer = StreamingWavWriter::create(&dir, sr, 2).unwrap();
        let total = sr as usize * 5;
        let signal: Vec<f32> = (0..total)
            .map(|i| (2.0 * std::f32::consts::PI * 300.0 * i as f32 / sr as f32).sin() * 0.5)
            .collect();
        for chunk in signal.chunks(1024) {
            writer.write_f32(chunk).unwrap();
        }
        let parts = writer.finish().unwrap();
        assert_eq!(parts.len(), 3, "expected 3 rolled WAV parts, got {}", parts.len());

        // Read all 3 parts back and verify total frames + waveform fidelity.
        let mut read_back = Vec::new();
        let mut buf = Vec::new();
        for part in &parts {
            let mut r = WavSampleReader::open(part).unwrap();
            assert_eq!(r.sample_rate, sr);
            assert_eq!(r.channels, 1);
            while r.read_mono_f32(4096, &mut buf).unwrap() > 0 {
                read_back.extend_from_slice(&buf);
            }
        }
        assert_eq!(read_back.len(), total);
        let max_err = signal.iter().zip(read_back.iter()).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(max_err < 1e-3, "16-bit PCM round-trip error too large: {max_err}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_formats_support_six_hour_timestamps_and_verses() {
        let events = vec![
            SermonEvent::Transcript {
                start_secs: 12.5,
                end_secs: 18.25,
                text: "Let us turn to John chapter three.".into(),
            },
            SermonEvent::Verse {
                at_secs: 19.0,
                reference: "John 3:16".into(),
                translation: "BSB".into(),
                text: "For God so loved the world that He gave His one and only Son.".into(),
            },
            SermonEvent::Transcript {
                start_secs: 22_324.5, // 06:12:04.500 (6+ hours in!)
                end_secs: 22_330.0,
                text: "Thank you for joining this conference.".into(),
            },
        ];

        let md = format_markdown("Conference Day 1", &events);
        assert!(md.contains("**[00:00:12]** Let us turn to John chapter three."));
        assert!(md.contains("> 📖 **[00:00:19] John 3:16 (BSB)**"));
        assert!(md.contains("**[06:12:04]** Thank you for joining this conference."));

        let txt = format_plain_text("Conference Day 1", &events);
        assert!(txt.contains("[00:00:19] SCRIPTURE: John 3:16 (BSB)"));

        let srt = format_srt(&events);
        assert!(srt.contains("00:00:12,500 --> 00:00:18,250"));
        assert!(srt.contains("06:12:04,500 --> 06:12:10,000"));
        assert!(!srt.contains("SCRIPTURE"), "SRT subtitles should only carry spoken lines");
    }

    #[test]
    fn staged_chunk_splitter_caps_continuous_monologue_under_max_window() {
        let vad = SmoothedVad::new(Box::new(EnergyVad::new(VAD_FRAME_SAMPLES, 0.05)), 2, 3, 2);
        let mut splitter = StagedChunkSplitter::new(vad);

        // Simulate 65 seconds of nonstop continuous speech (no pauses at all) -> must split
        // cleanly into bounded <= 26 s chunks with monotonically increasing timestamps!
        let speech_65s: Vec<f32> = (0..(16_000 * 65))
            .map(|i| (2.0 * std::f32::consts::PI * 320.0 * i as f32 / 16_000.0).sin() * 0.4)
            .collect();
        let mut chunks = Vec::new();
        for slice in speech_65s.chunks(16_000) {
            splitter.push_16k(slice, |c| chunks.push(c));
        }
        splitter.flush(|c| chunks.push(c));

        assert!(
            chunks.len() >= 3,
            "65s continuous speech must split into >=3 bounded chunks, got {}",
            chunks.len()
        );
        let mut prev_start = -1.0f64;
        for c in &chunks {
            let dur = c.end_secs - c.start_secs;
            assert!(dur <= 26.5, "chunk exceeded 26s Parakeet window: {dur:.2}s");
            assert!(c.start_secs > prev_start, "timestamps must strictly advance");
            prev_start = c.start_secs;
        }
        assert!(chunks.last().unwrap().end_secs >= 64.0, "must cover full 65s duration");
    }

    #[test]
    fn sermon_meta_title_roundtrip_and_delete() {
        let root = temp_dir("meta");
        let dir = root.join("2026-04-12_10-30-00");
        fs::create_dir_all(&dir).unwrap();

        assert_eq!(load_title(&dir), "Sermon 2026-04-12 10:30");
        save_title(&dir, "Sunday Morning: Grace & Peace").unwrap();
        assert_eq!(load_title(&dir), "Sunday Morning: Grace & Peace");

        // Clearing title removes meta.json and restores default.
        save_title(&dir, "   ").unwrap();
        assert_eq!(load_title(&dir), "Sermon 2026-04-12 10:30");

        delete_sermon(&dir).unwrap();
        assert!(!dir.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn parse_transcript_markdown_strips_emoji_and_extracts_verses() {
        let md = "\
# Sunday Morning

- **[00:00:12]** Good morning church, let us consider Romans 8:28 together today.

> 📖 **[00:01:05] John 3:16 (KJV)** — For God so loved the world, that he gave his only begotten Son.

- **[00:02:10]** Compare that with Psalm 23:1 and 1 John 4:8.
";
        let items = parse_transcript_markdown(md);
        assert_eq!(items.len(), 3);

        match &items[0] {
            TranscriptItem::Spoken { timestamp, text, mentioned_verses } => {
                assert_eq!(timestamp, "00:00:12");
                assert!(!text.contains('📖'));
                assert_eq!(mentioned_verses.len(), 1);
                assert_eq!(mentioned_verses[0], VerseRef::new(bible_core::BookId(44), 8, 28));
            }
            other => panic!("expected Spoken, got {other:?}"),
        }

        match &items[1] {
            TranscriptItem::Verse { timestamp, reference_label, translation, verse_ref, text } => {
                assert_eq!(timestamp, "00:01:05");
                assert_eq!(reference_label, "John 3:16");
                assert_eq!(translation, "KJV");
                assert_eq!(*verse_ref, Some(VerseRef::new(bible_core::BookId(42), 3, 16)));
                assert!(text.starts_with("For God so loved"));
                assert!(!text.contains('📖'));
            }
            other => panic!("expected Verse, got {other:?}"),
        }

        match &items[2] {
            TranscriptItem::Spoken { mentioned_verses, .. } => {
                assert_eq!(mentioned_verses.len(), 2);
            }
            other => panic!("expected Spoken, got {other:?}"),
        }
    }

    #[test]
    fn unique_session_dir_avoids_same_second_overwrite() {
        let root = temp_dir("unique-stamp");

        let (s1, d1) = unique_session_dir(&root, "2026-04-12_10-30-00").unwrap();
        assert_eq!(s1, "2026-04-12_10-30-00");
        assert_eq!(d1.file_name().unwrap(), "2026-04-12_10-30-00");
        assert!(d1.is_dir(), "unique_session_dir should atomically reserve the directory");

        let (s2, d2) = unique_session_dir(&root, "2026-04-12_10-30-00").unwrap();
        assert_eq!(s2, "2026-04-12_10-30-00-0002");
        assert_eq!(d2.file_name().unwrap(), "2026-04-12_10-30-00-0002");
        assert!(d2.is_dir());

        let (s3, d3) = unique_session_dir(&root, "2026-04-12_10-30-00").unwrap();
        assert_eq!(s3, "2026-04-12_10-30-00-0003");
        assert_eq!(d3.file_name().unwrap(), "2026-04-12_10-30-00-0003");
        assert!(d3.is_dir());

        // Zero-padding guarantees chronological lexicographic sorting past 9 collisions.
        let mut names = Vec::new();
        for _ in 4..=10 {
            let (name, dir) = unique_session_dir(&root, "2026-04-12_10-30-00").unwrap();
            assert!(dir.is_dir());
            names.push(name);
        }
        let s9 = &names[5];
        let s10 = &names[6];
        assert_eq!(s9, "2026-04-12_10-30-00-0009");
        assert_eq!(s10, "2026-04-12_10-30-00-0010");
        assert!(s9 < s10);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn batch_segmenter_splits_on_soft_breath_after_18s() {
        // Low-threshold EnergyVad stays in speech even across a quiet 0.01-amplitude breath dip,
        // exercising the soft-breath boundary splitter once chunk length reaches 18s.
        let vad = SmoothedVad::new(Box::new(EnergyVad::new(VAD_FRAME_SAMPLES, 0.005)), 1, 2, 2);
        let mut seg = StagedChunkSplitter::new(vad);
        let mut chunks: Vec<SpeechChunk> = Vec::new();

        // 19 seconds of loud speech, 0.15s soft breath (RMS ~0.008 < 0.015), then 3s loud speech + silence.
        let loud_19s: Vec<f32> = (0..(TARGET_SAMPLE_RATE as usize * 19))
            .map(|i| (2.0 * std::f32::consts::PI * 300.0 * i as f32 / TARGET_SAMPLE_RATE as f32).sin() * 0.4)
            .collect();
        let soft_breath: Vec<f32> = (0..(VAD_FRAME_SAMPLES * 5))
            .map(|i| {
                (2.0 * std::f32::consts::PI * 300.0 * i as f32 / TARGET_SAMPLE_RATE as f32).sin() * 0.011
            })
            .collect();
        let loud_3s: Vec<f32> = (0..(TARGET_SAMPLE_RATE as usize * 3))
            .map(|i| (2.0 * std::f32::consts::PI * 300.0 * i as f32 / TARGET_SAMPLE_RATE as f32).sin() * 0.4)
            .collect();
        let silence = vec![0.0f32; TARGET_SAMPLE_RATE as usize];

        seg.push_16k(&loud_19s, |c| chunks.push(c));
        seg.push_16k(&soft_breath, |c| chunks.push(c));
        seg.push_16k(&loud_3s, |c| chunks.push(c));
        seg.push_16k(&silence, |c| chunks.push(c));
        seg.flush(|c| chunks.push(c));

        assert!(
            chunks.len() >= 2,
            "expected soft-breath split after 18s to emit >=2 chunks, got {}",
            chunks.len()
        );
        assert!(
            chunks[0].samples_16k.len() < BATCH_MAX_CHUNK_SAMPLES,
            "first chunk should split on soft breath before hitting 28s hard cap, got {} samples",
            chunks[0].samples_16k.len()
        );
        // Soft-breath splits drop overlap cleanly so chunk[1] begins right at chunk[0].end_secs.
        assert!(
            (chunks[1].start_secs - chunks[0].end_secs).abs() < 0.05,
            "expected monotonic non-overlapping soft-breath boundary, got c0={:.3}..{:.3}, c1={:.3}..{:.3}",
            chunks[0].start_secs,
            chunks[0].end_secs,
            chunks[1].start_secs,
            chunks[1].end_secs
        );
    }
}
