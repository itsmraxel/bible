//! Independent Session Recorder controller.
//!
//! Owns crash-safe multi-part 48 kHz WAV sermon recording, live transcript/verse event logging,
//! offline staged batch transcription, and the cached recent-sermons list — cleanly decoupled
//! from live speech recognition (`SttController`) and audio capture ownership.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::sermon::{self, BatchProgress, BatchTranscriber, SermonRecorder, SermonSummary};
use crate::stt::audio::RecorderSink;
use crate::stt::models::SttModelId;

/// Standalone controller for sermon/call audio recording and offline transcript generation.
pub struct SessionRecorder {
    pub sink: RecorderSink,
    recorder: Option<SermonRecorder>,
    batch: Option<BatchTranscriber>,
    recent_cache: Option<Vec<SermonSummary>>,
    pub last_notice: Option<String>,
    pub last_recorded_dir: Option<PathBuf>,
    pub pending_clean_prompt: Option<PathBuf>,
}

impl Default for SessionRecorder {
    fn default() -> Self {
        Self {
            sink: Arc::new(Mutex::new(None)),
            recorder: None,
            batch: None,
            recent_cache: None,
            last_notice: None,
            last_recorded_dir: None,
            pending_clean_prompt: None,
        }
    }
}

impl SessionRecorder {
    pub fn is_recording(&self) -> bool {
        self.recorder.is_some()
    }

    pub fn active_dir(&self) -> Option<&Path> {
        self.recorder.as_ref().map(|r| r.session_dir())
    }

    pub fn active_batch_dir(&self) -> Option<&Path> {
        self.batch.as_ref().map(|b| b.progress.sermon_dir.as_path())
    }

    pub fn elapsed_secs(&self) -> f64 {
        self.recorder.as_ref().map(|r| r.elapsed_secs()).unwrap_or(0.0)
    }

    pub fn part_count(&self) -> u32 {
        self.recorder.as_ref().map(|r| r.part_count()).unwrap_or(0)
    }

    pub fn batch_progress(&self) -> Option<&BatchProgress> {
        self.batch.as_ref().map(|b| &b.progress)
    }

    pub fn cancel_batch(&mut self) {
        if let Some(b) = &self.batch {
            b.cancel();
        }
    }

    pub fn recent_sermons(&mut self, data_dir: &Path) -> &[SermonSummary] {
        self.recent_cache.get_or_insert_with(|| sermon::list_recent_sermons(data_dir, 50))
    }

    pub fn refresh_sermons(&mut self) {
        self.recent_cache = None;
    }

    pub fn start_session(&mut self, data_dir: &Path) -> Result<(), String> {
        if self.recorder.is_some() {
            return Ok(());
        }
        match SermonRecorder::start(data_dir, &self.sink) {
            Ok(rec) => {
                self.pending_clean_prompt = None;
                self.last_notice = Some(format!("Recording session → {}", rec.session_dir().display()));
                self.recorder = Some(rec);
                Ok(())
            }
            Err(e) => {
                let msg = format!("Could not start recording: {e}");
                self.last_notice = Some(msg.clone());
                Err(msg)
            }
        }
    }

    pub fn stop_session(&mut self) -> Option<SermonSummary> {
        let rec = self.recorder.take()?;
        let res = rec.stop(&self.sink);
        self.recent_cache = None;
        match res {
            Ok(summary) => {
                self.last_recorded_dir = Some(summary.dir.clone());
                self.last_notice = Some(format!(
                    "Saved {} ({} · {} WAV part{}) + .md / .txt / .srt",
                    summary.title,
                    sermon::format_hms(summary.duration_secs),
                    summary.part_count.max(1),
                    if summary.part_count == 1 { "" } else { "s" }
                ));
                Some(summary)
            }
            Err(e) => {
                self.last_notice = Some(format!("Error saving recording: {e}"));
                None
            }
        }
    }

    pub fn log_transcript(&mut self, text: &str) {
        if let Some(rec) = self.recorder.as_mut() {
            rec.log_transcript(text);
        }
    }

    pub fn log_verse(&mut self, reference: &str, translation: &str, text: &str) {
        if let Some(rec) = self.recorder.as_mut() {
            rec.log_verse(reference, translation, text);
        }
    }

    pub fn start_batch(
        &mut self,
        data_dir: PathBuf,
        sermon_dir: PathBuf,
        preferred_model: SttModelId,
        wake: impl Fn() + Send + 'static,
    ) {
        if self.batch.is_some() {
            self.last_notice = Some("A staged transcription is already running.".into());
            return;
        }
        if self.pending_clean_prompt.as_ref() == Some(&sermon_dir) {
            self.pending_clean_prompt = None;
        }
        match BatchTranscriber::spawn(data_dir, sermon_dir, preferred_model, wake) {
            Ok(job) => {
                self.last_notice =
                    Some(format!("Started clean staged transcription for {}…", job.progress.sermon_name));
                self.batch = Some(job);
            }
            Err(e) => {
                self.last_notice = Some(format!("Staged transcription error: {e}"));
            }
        }
    }

    pub fn poll_batch(&mut self) {
        if let Some(job) = self.batch.as_mut()
            && let Some((dir, result)) = job.poll()
        {
            self.batch = None;
            self.recent_cache = None;
            match result {
                Ok(chunks) => {
                    let name = sermon::load_title(&dir);
                    self.last_notice = Some(format!(
                        "Clean transcript ready for {name} ({chunks} chunks → transcript-clean.md/.txt/.srt)"
                    ));
                }
                Err(err) => {
                    self.last_notice = Some(format!("Staged transcription: {err}"));
                }
            }
        }
    }
}
