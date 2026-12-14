//! Application settings, navigation history, startup initialization, and platform launch helpers.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use bible_core::books::{BookId, ChapterIdx};
use bible_core::library::Library;
use bible_core::study::StudyStore;
use serde::{Deserialize, Serialize};

use crate::actions::SidebarTab;
use crate::reader::layout::Typography;
use crate::sidebar::BookGrouping;
use crate::theme::{self, Theme};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub translation: String,
    pub parallel: Vec<String>,
    pub parallel_on: bool,
    pub theme: Theme,
    pub typo: Typography,
    pub sidebar_open: bool,
    pub sidebar_tab: SidebarTab,
    /// Follow the system's light or dark appearance instead of `theme`.
    pub theme_system: bool,
    pub chapter: u16,
    pub verse: u8,
    pub whole_words: bool,
    pub accent: theme::Accent,
    pub toolbar_translation: bool,
    pub sidebar_attached: bool,
    pub highlight_names: Vec<String>,
    pub reduce_motion: bool,
    pub flash_jumps: bool,
    /// Data: what exports include (highlights, notes, bookmarks, history), and automatic backups.
    pub export_include: [bool; 4],
    pub backup_auto: bool,
    pub backup_weekly: bool,
    /// Chords chosen in Settings › Shortcuts, by row id (`keymap::ALL`).
    pub shortcuts: std::collections::BTreeMap<String, String>,
    /// The share sheet's style and options, as last used.
    pub share: crate::share_sheet::ShareOptions,
    /// The first-launch screens are done. Settings saved before they existed count as done.
    #[serde(default = "yes")]
    pub onboarded: bool,
    /// Books pinned above the testaments in the sidebar, in the order they were pinned.
    pub pinned_books: Vec<u8>,
    /// The sidebar's books in their testaments, or in the canon's sections.
    pub book_grouping: BookGrouping,
    /// Presentation Mode: local ONNX speech recognition model & preferences.
    pub stt_model: crate::stt::models::SttModelId,
    #[serde(default)]
    pub stt_source_mode: crate::stt::audio::AudioSourceMode,
    pub stt_device: Option<String>,
    #[serde(default = "yes")]
    pub stt_auto_jump: bool,
    #[serde(default = "yes")]
    pub stt_auto_advance: bool,
    #[serde(default)]
    pub stt_paraphrase_mode: crate::presenter::ParaphraseMode,
    /// Remember whether Presentation Mode opens the Operator Desk + chromeless Projector Window
    /// (`true`, default) or Single-Screen fullscreen stage (`false`).
    #[serde(default = "yes")]
    pub presenter_projector_mode: bool,
    /// Persisted Presentation Mode stage colour theme.
    #[serde(default)]
    pub presenter_stage_theme: crate::presenter::StageTheme,
    /// Persisted Presentation Mode previous/next wheel context toggle.
    #[serde(default = "yes")]
    pub presenter_show_next_preview: bool,
    /// Automatically launch staged clean offline transcription after stopping a sermon recording.
    #[serde(default)]
    pub sermon_auto_clean_transcribe: bool,
}

fn yes() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            translation: bible_core::bundled::DEFAULT_ID.into(),
            parallel: vec!["web".into()],
            parallel_on: false,
            theme: Theme::Light,
            typo: Typography::default(),
            sidebar_open: false,
            sidebar_tab: SidebarTab::Books,
            theme_system: false,
            // John 1 is a friendlier first page than Genesis 1.
            chapter: ChapterIdx::new(BookId(42), 1).unwrap().0,
            verse: 1,
            whole_words: false,
            accent: theme::Accent::Ink,
            toolbar_translation: true,
            sidebar_attached: false,
            highlight_names: Vec::new(),
            reduce_motion: false,
            flash_jumps: true,
            shortcuts: Default::default(),
            export_include: [true, true, true, false],
            backup_auto: true,
            backup_weekly: false,
            share: Default::default(),
            onboarded: false,
            pinned_books: Vec::new(),
            book_grouping: BookGrouping::Testament,
            stt_model: crate::stt::hardware::recommended_model(),
            stt_source_mode: crate::stt::audio::AudioSourceMode::Microphone,
            stt_device: None,
            stt_auto_jump: true,
            stt_auto_advance: true,
            stt_paraphrase_mode: crate::presenter::ParaphraseMode::ConfirmOnly,
            presenter_projector_mode: true,
            presenter_stage_theme: crate::presenter::StageTheme::PureBlack,
            presenter_show_next_preview: true,
            sermon_auto_clean_transcribe: false,
        }
    }
}

impl Settings {
    /// A highlight colour's name: the one given in Settings, else the colour's.
    pub fn highlight_name(&self, c: bible_core::study::HighlightColor) -> String {
        let i = bible_core::study::HighlightColor::ALL.iter().position(|x| *x == c).unwrap_or(0);
        match self.highlight_names.get(i).map(|n| n.trim()).filter(|n| !n.is_empty()) {
            Some(n) => n.to_string(),
            None => {
                let name = c.name();
                name[..1].to_uppercase() + &name[1..]
            }
        }
    }

    /// The pinned books, oldest pin first (unknown ids from a newer version are skipped).
    pub fn pinned(&self) -> Vec<BookId> {
        self.pinned_books.iter().filter(|b| **b < 66).map(|b| BookId(*b)).collect()
    }

    pub fn is_pinned(&self, b: BookId) -> bool {
        self.pinned_books.contains(&b.0)
    }

    /// Pins a book after the ones already pinned; pinning it again leaves it where it is.
    pub fn pin_book(&mut self, b: BookId) {
        if !self.is_pinned(b) {
            self.pinned_books.push(b.0);
        }
    }

    pub fn unpin_book(&mut self, b: BookId) {
        self.pinned_books.retain(|x| *x != b.0);
    }

    pub fn load(study: &StudyStore) -> Self {
        study.setting("app").and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    pub fn save(&self, study: &mut StudyStore) {
        if let Ok(s) = serde_json::to_string(self) {
            let _ = study.set_setting("app", &s);
        }
    }
}

/// Everything loaded before the first frame (done on a background thread while the GPUI window opens).
pub struct Init {
    pub data_dir: PathBuf,
    pub study: StudyStore,
    pub library: Library,
    pub settings: Settings,
    pub elapsed: Duration,
}

pub fn initialize(data_dir: PathBuf, notify: Arc<dyn Fn() + Send + Sync>) -> Result<Init> {
    let t = Instant::now();
    let study = StudyStore::open(&data_dir.join("study.sqlite"))?;
    let mut settings = Settings::load(&study);
    let library = Library::open(&data_dir, notify);
    if !library.contains(&settings.translation) {
        settings.translation = bible_core::bundled::DEFAULT_ID.into();
    }
    // Decode the translation being read now; the rest warm up after the first frame.
    let _ = library.load(&settings.translation);
    Ok(Init { data_dir, study, library, settings, elapsed: t.elapsed() })
}

/// Back/forward navigation history.
#[derive(Default)]
pub struct History {
    back: Vec<(ChapterIdx, u8)>,
    forward: Vec<(ChapterIdx, u8)>,
}

impl History {
    pub fn push(&mut self, here: (ChapterIdx, u8)) {
        if self.back.last() != Some(&here) {
            self.back.push(here);
            if self.back.len() > 200 {
                self.back.remove(0);
            }
        }
        self.forward.clear();
    }

    pub fn back(&mut self, here: (ChapterIdx, u8)) -> Option<(ChapterIdx, u8)> {
        let to = self.back.pop()?;
        self.forward.push(here);
        Some(to)
    }

    pub fn forward(&mut self, here: (ChapterIdx, u8)) -> Option<(ChapterIdx, u8)> {
        let to = self.forward.pop()?;
        self.back.push(here);
        Some(to)
    }

    pub fn can_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    pub fn recent(&self) -> impl Iterator<Item = &(ChapterIdx, u8)> {
        self.back.iter().rev()
    }
}

/// Shared counter bumped whenever an online chapter finishes loading.
pub fn online_counter() -> Arc<AtomicU64> {
    Arc::new(AtomicU64::new(0))
}

pub fn bump(counter: &AtomicU64) {
    counter.fetch_add(1, Ordering::Relaxed);
}

pub fn backups_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("backups")
}

pub fn last_backup(data_dir: &Path) -> Option<(i64, u64)> {
    std::fs::read_dir(backups_dir(data_dir))
        .ok()?
        .filter_map(|e| e.ok()?.metadata().ok())
        .filter(|m| m.is_file())
        .filter_map(|m| {
            let at = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64;
            Some((at, m.len()))
        })
        .max_by_key(|(at, _)| *at)
}

/// Opens a folder in the system's file browser.
pub fn reveal(path: &Path) {
    #[cfg(windows)]
    shell_open(path.as_os_str());
    #[cfg(not(windows))]
    {
        let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        let _ = std::process::Command::new(opener).arg(path).spawn();
    }
}

/// Opens a web page in the browser.
pub fn open_url(url: &str) {
    #[cfg(windows)]
    shell_open(std::ffi::OsStr::new(url));
    #[cfg(not(windows))]
    {
        let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        let _ = std::process::Command::new(opener).arg(url).spawn();
    }
}

/// Windows: opens a folder in File Explorer or a link in the default browser.
#[cfg(windows)]
pub fn shell_open(target: &std::ffi::OsStr) {
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let wide: Vec<u16> = target.encode_wide().chain([0]).collect();
    let open: Vec<u16> = "open".encode_utf16().chain([0]).collect();
    // SAFETY: both strings are NUL-terminated and outlive the call.
    unsafe {
        let com =
            CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32);
        ShellExecuteW(
            std::ptr::null_mut(),
            open.as_ptr(),
            wide.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        );
        if com >= 0 {
            CoUninitialize();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_books_keep_their_order_and_survive_a_restart() {
        let mut study = StudyStore::open_in_memory().unwrap();
        let mut s = Settings::default();
        s.pin_book(BookId::PSALMS);
        s.pin_book(BookId(42)); // John
        s.pin_book(BookId::PSALMS); // already pinned
        assert_eq!(s.pinned(), vec![BookId::PSALMS, BookId(42)]);
        s.save(&mut study);

        let loaded = Settings::load(&study);
        assert_eq!(loaded.pinned(), vec![BookId::PSALMS, BookId(42)]);
        let mut loaded = loaded;
        loaded.unpin_book(BookId::PSALMS);
        assert_eq!(loaded.pinned(), vec![BookId(42)]);
    }
}
