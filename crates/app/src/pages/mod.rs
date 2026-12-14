//! Pure-Rust Study page identifiers and note-save failure detection shared by the GPUI UI.

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Page {
    #[default]
    Reader,
    Translations,
    Bookmarks,
    Highlights,
    Notes,
    History,
    Sermons,
}

impl Page {
    /// The toolbar field's placeholder on this page.
    pub fn placeholder(self) -> &'static str {
        match self {
            Page::Reader => "Search or jump…",
            Page::Translations => "Filter translations",
            Page::Bookmarks => "Search bookmarks",
            Page::Highlights => "Search highlights",
            Page::Notes => "Search notes",
            Page::History => "Search history",
            Page::Sermons => "Search sermons",
        }
    }

    pub fn from_name(name: &str) -> Option<Page> {
        Some(match name {
            "reader" => Page::Reader,
            "translations" => Page::Translations,
            "bookmarks" => Page::Bookmarks,
            "highlights" => Page::Highlights,
            "notes" => Page::Notes,
            "history" => Page::History,
            "sermons" => Page::Sermons,
            _ => return None,
        })
    }
}

/// Whether `Action::SaveNote` wrote the text the editor sent.
#[derive(Debug, Clone)]
pub struct NoteSaveResult {
    pub body: String,
    pub ok: bool,
}

/// Whether a just-sent note save should be treated as failed, restoring `sent_base` as the
/// editor's saved text. Prefer the write's own result; only fall back to comparing texts when
/// it hasn't been reported yet, and never treat a different stored note (a remote edit) as a
/// failed save.
pub fn note_save_failed(stored: &str, saved: &str, sent_base: &str, reported_ok: Option<bool>) -> bool {
    match reported_ok {
        Some(ok) => !ok,
        None => stored != saved && stored == sent_base,
    }
}

/// Pure-Rust note helpers shared with sermon transcript parsing.
pub mod notes {
    use bible_core::books::VerseRef;

    /// Extracts canonical Bible verse references mentioned in free-form note or transcript text.
    pub fn mentioned(text: &str) -> Vec<VerseRef> {
        let words: Vec<&str> = text.split(|c: char| c.is_whitespace() || c == '(' || c == ')').collect();
        let mut out: Vec<VerseRef> = Vec::new();
        for (i, w) in words.iter().enumerate() {
            let cv = w.trim_end_matches([',', '.', ';', ':', '—', '–', '!', '?', '”', '"']);
            let Some((c, v)) = cv.split_once(':') else { continue };
            if c.is_empty()
                || !c.chars().all(|ch| ch.is_ascii_digit())
                || !v.starts_with(|ch: char| ch.is_ascii_digit())
            {
                continue;
            }
            for n in (1..=3usize).rev() {
                if i < n {
                    continue;
                }
                let candidate = format!("{} {cv}", words[i - n..i].join(" "));
                if let Some(r) = bible_core::reference::parse(&candidate)
                    && r.verse.is_some()
                {
                    let v = r.verse_ref();
                    if !out.contains(&v) {
                        out.push(v);
                    }
                    break;
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod note_save_tests {
    use super::note_save_failed;

    #[test]
    fn a_reported_failure_restores_the_base() {
        assert!(note_save_failed("old", "new", "old", Some(false)));
    }

    #[test]
    fn a_reported_success_keeps_the_saved_text_even_if_the_store_moved_on() {
        assert!(!note_save_failed("remote", "new", "old", Some(true)));
    }

    #[test]
    fn without_a_report_a_store_that_matches_the_saved_text_succeeded() {
        assert!(!note_save_failed("new", "new", "old", None));
    }

    #[test]
    fn without_a_report_an_unchanged_store_means_the_save_failed() {
        assert!(note_save_failed("old", "new", "old", None));
    }

    #[test]
    fn without_a_report_a_later_remote_edit_is_not_treated_as_failure() {
        assert!(!note_save_failed("remote", "new", "old", None));
    }
}
