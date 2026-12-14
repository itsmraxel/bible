//! Reading history: how long each chapter was read and how far, saved as the reader moves on.
//!
//! Count focused reader time between navigation, focus and periodic checkpoint events.

use bible_core::books::ChapterIdx;
use bible_core::library::Library;
use bible_core::study::{ReadingSession, StudyStore, now};

/// Sessions shorter than this aren't history.
const MIN_SECONDS: f64 = 8.0;
/// Gaps between frames longer than this aren't counted as reading.
const MAX_GAP: f64 = 120.0;
/// Save an open session this often.
const SAVE_EVERY: f64 = 20.0;

#[derive(Default)]
pub struct Tracker {
    session: Option<ReadingSession>,
    seconds: f64,
    last: Option<f64>,
    saved_at: f64,
    pub save_error: Option<String>,
}

impl Tracker {
    /// Called once a frame with where the reader is (`furthest`: the furthest verse in view).
    #[allow(clippy::too_many_arguments)]
    pub fn tick(
        &mut self,
        time: f64,
        focused: bool,
        chapter: ChapterIdx,
        furthest: u8,
        translation: &str,
        library: &Library,
        study: &mut StudyStore,
    ) {
        self.advance(time, focused);
        let same = self
            .session
            .as_ref()
            .is_some_and(|s| s.chapter_idx() == Some(chapter) && s.translation == translation);
        if !same {
            self.finish(study);
            self.last = Some(time);
            let verses = library
                .load(translation)
                .ok()
                .and_then(|t| t.verses_in(chapter).map(|v| v.number_end.max(v.number)).max())
                .unwrap_or(0);
            self.session = Some(ReadingSession {
                started: now(),
                book: chapter.book(),
                chapter: chapter.chapter(),
                translation: translation.to_string(),
                seconds: 0,
                furthest: 0,
                verses,
            });
            self.seconds = 0.0;
            self.saved_at = time;
        }
        if let Some(s) = &mut self.session {
            s.furthest = s.furthest.max(furthest);
            s.seconds = self.seconds as u32;
        }
        if time - self.saved_at >= SAVE_EVERY {
            self.save(study);
            self.saved_at = time;
        }
    }

    fn advance(&mut self, time: f64, focused: bool) {
        if let Some(last) = self.last
            && focused
        {
            let gap = time - last;
            if gap > 0.0 && gap < MAX_GAP {
                self.seconds += gap;
            }
        }
        self.last = Some(time);
        if let Some(s) = &mut self.session {
            s.seconds = self.seconds as u32;
        }
    }

    pub fn finish_at(&mut self, time: f64, study: &mut StudyStore) {
        self.advance(time, true);
        self.finish(study);
    }

    fn save(&mut self, study: &mut StudyStore) {
        if let Some(s) = &self.session
            && self.seconds >= MIN_SECONDS
        {
            self.save_error =
                study.record_reading(s).err().map(|e| format!("Could not save reading history. {e}"));
        }
    }

    /// Saves the open session (on leaving a chapter, and on quit).
    pub fn finish(&mut self, study: &mut StudyStore) {
        self.save(study);
        self.session = None;
        self.last = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn time_stays_with_previous_chapter_and_blur_ends_session() {
        let mut study = StudyStore::new();
        let dir = std::env::temp_dir().join(format!("heph-reading-{}", std::process::id()));
        let lib = Library::open(&dir, std::sync::Arc::new(|| {}));
        let mut tracker = Tracker::default();
        tracker.tick(0., true, ChapterIdx(0), 1, "kjv", &lib, &mut study);
        tracker.tick(12., true, ChapterIdx(1), 2, "kjv", &lib, &mut study);
        tracker.finish_at(15., &mut study);
        tracker.tick(90., true, ChapterIdx(1), 3, "kjv", &lib, &mut study);
        tracker.finish_at(91., &mut study);
        let rows = study.reading_since(0);
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].chapter, rows[0].seconds), (1, 12));
    }
}
