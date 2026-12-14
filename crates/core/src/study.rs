//! Local study data: highlights, notes, bookmarks, reading history, and settings.
//!
//! Everything is keyed by canonical verse reference (not by translation), so a highlight made
//! while reading the KJV shows up in the WEB too. A verse can hold several highlights, each over
//! part of it or all of it ([`crate::highlight`] places them in a translation's text).
//!
//! The store lives in memory so the reader can look it up per verse every frame, backed by a
//! single local SQLite file (WAL mode).

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result, bail};
#[cfg(feature = "native")]
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::books::{BookId, ChapterIdx, VerseRef};
use crate::highlight;
pub use crate::highlight::{Highlight, TextSpan};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HighlightColor {
    Yellow,
    Green,
    Blue,
    Pink,
    Purple,
    Orange,
}

impl HighlightColor {
    /// In key order: 1–6 apply these, 0 clears.
    pub const ALL: [HighlightColor; 6] = [
        HighlightColor::Yellow,
        HighlightColor::Green,
        HighlightColor::Blue,
        HighlightColor::Pink,
        HighlightColor::Purple,
        HighlightColor::Orange,
    ];

    pub fn name(self) -> &'static str {
        match self {
            HighlightColor::Yellow => "yellow",
            HighlightColor::Green => "green",
            HighlightColor::Blue => "blue",
            HighlightColor::Pink => "pink",
            HighlightColor::Purple => "purple",
            HighlightColor::Orange => "orange",
        }
    }

    #[cfg(feature = "native")]
    fn from_i64(v: i64) -> Option<Self> {
        Self::ALL.get(usize::try_from(v).ok()?).copied()
    }

    #[cfg(feature = "native")]
    fn to_i64(self) -> i64 {
        Self::ALL.iter().position(|c| *c == self).unwrap() as i64
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub body: String,
    pub created: i64,
    pub updated: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bookmark {
    pub label: String,
    pub created: i64,
}

/// A stretch of reading one chapter: when it started, for how long, and how far it got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadingSession {
    pub started: i64,
    pub book: BookId,
    pub chapter: u8,
    pub translation: String,
    pub seconds: u32,
    pub furthest: u8,
    pub verses: u8,
}

impl ReadingSession {
    pub fn chapter_idx(&self) -> Option<ChapterIdx> {
        ChapterIdx::new(self.book, self.chapter)
    }

    pub fn finished(&self) -> bool {
        self.verses > 0 && self.furthest >= self.verses
    }

    pub fn progress(&self) -> f32 {
        if self.verses == 0 { 0.0 } else { (self.furthest as f32 / self.verses as f32).min(1.0) }
    }
}

pub struct StudyStore {
    #[cfg(feature = "native")]
    conn: Option<Connection>,
    highlights: HashMap<u32, Vec<Highlight>>,
    notes: HashMap<u32, Note>,
    bookmarks: BTreeMap<u32, Bookmark>,
    reading: BTreeMap<i64, ReadingSession>,
    settings: HashMap<String, String>,
    generation: u64,
}

#[cfg(feature = "native")]
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS highlights(
    book TEXT NOT NULL, chapter INTEGER NOT NULL, verse INTEGER NOT NULL,
    char_start INTEGER NOT NULL DEFAULT 0, char_end INTEGER, quote TEXT,
    color INTEGER NOT NULL, created INTEGER NOT NULL, edited INTEGER,
    PRIMARY KEY(book, chapter, verse, char_start));
CREATE TABLE IF NOT EXISTS notes(
    book TEXT NOT NULL, chapter INTEGER NOT NULL, verse INTEGER NOT NULL,
    body TEXT NOT NULL, created INTEGER NOT NULL, updated INTEGER NOT NULL,
    PRIMARY KEY(book, chapter, verse));
CREATE TABLE IF NOT EXISTS bookmarks(
    book TEXT NOT NULL, chapter INTEGER NOT NULL, verse INTEGER NOT NULL,
    label TEXT NOT NULL, created INTEGER NOT NULL,
    PRIMARY KEY(book, chapter, verse));
CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS reading(
    started INTEGER PRIMARY KEY, book TEXT NOT NULL, chapter INTEGER NOT NULL,
    translation TEXT NOT NULL, seconds INTEGER NOT NULL, furthest INTEGER NOT NULL,
    verses INTEGER NOT NULL);
";

/// Current Unix timestamp in seconds.
pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

#[cfg(feature = "native")]
fn verse_from_row(book: &str, chapter: i64, verse: i64) -> Option<VerseRef> {
    Some(VerseRef::new(BookId::from_code(book)?, u8::try_from(chapter).ok()?, u8::try_from(verse).ok()?))
}

#[cfg(feature = "native")]
fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let cols: Vec<String> = stmt.query_map([], |r| r.get(1))?.collect::<rusqlite::Result<_>>()?;
    Ok(cols.iter().any(|c| c == column))
}

#[cfg(feature = "native")]
fn migrate(conn: &Connection) -> Result<()> {
    // Legacy highlights table without char_start: upgrade in place.
    if !has_column(conn, "highlights", "char_start")? {
        conn.execute_batch(
            "BEGIN;
             CREATE TABLE highlights_new(
                 book TEXT NOT NULL, chapter INTEGER NOT NULL, verse INTEGER NOT NULL,
                 char_start INTEGER NOT NULL DEFAULT 0, char_end INTEGER, quote TEXT,
                 color INTEGER NOT NULL, created INTEGER NOT NULL, edited INTEGER,
                 PRIMARY KEY(book, chapter, verse, char_start));
             INSERT INTO highlights_new(book, chapter, verse, color, created, edited)
                 SELECT book, chapter, verse, color, created, created FROM highlights;
             DROP TABLE highlights;
             ALTER TABLE highlights_new RENAME TO highlights;
             COMMIT;",
        )?;
    } else if !has_column(conn, "highlights", "edited")? {
        conn.execute("ALTER TABLE highlights ADD COLUMN edited INTEGER", [])?;
    }
    Ok(())
}

impl Default for StudyStore {
    fn default() -> Self {
        Self::new()
    }
}

impl StudyStore {
    /// Detached copy for background exports and rollback of staged imports.
    pub fn snapshot(&self) -> Self {
        Self {
            #[cfg(feature = "native")]
            conn: None,
            highlights: self.highlights.clone(),
            notes: self.notes.clone(),
            bookmarks: self.bookmarks.clone(),
            reading: self.reading.clone(),
            settings: self.settings.clone(),
            generation: self.generation,
        }
    }

    /// An empty in-memory store with no SQLite backing.
    pub fn new() -> Self {
        Self {
            #[cfg(feature = "native")]
            conn: None,
            highlights: HashMap::new(),
            notes: HashMap::new(),
            bookmarks: BTreeMap::new(),
            reading: BTreeMap::new(),
            settings: HashMap::new(),
            generation: 0,
        }
    }

    #[cfg(feature = "native")]
    pub fn open(path: &std::path::Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        Self::with_connection(conn)
    }

    #[cfg(feature = "native")]
    pub fn open_in_memory() -> Result<Self> {
        Self::with_connection(Connection::open_in_memory()?)
    }

    #[cfg(feature = "native")]
    fn with_connection(conn: Connection) -> Result<Self> {
        conn.execute_batch(SCHEMA)?;
        migrate(&conn)?;
        let mut store = Self::new();
        store.conn = Some(conn);
        store.load()?;
        Ok(store)
    }

    #[cfg(feature = "native")]
    fn load(&mut self) -> Result<()> {
        let Some(conn) = &self.conn else { return Ok(()) };

        // Respect legacy `deleted` column if opening a database written by an older sync build.
        let hl_filter = if has_column(conn, "highlights", "deleted")? { "WHERE deleted = 0" } else { "" };
        {
            let mut stmt = conn.prepare(&format!(
                "SELECT book, chapter, verse, char_start, char_end, quote, color, created, edited FROM highlights {hl_filter}"
            ))?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, i64>(6)?,
                    r.get::<_, i64>(7)?,
                    r.get::<_, Option<i64>>(8)?,
                ))
            })?;
            for row in rows {
                let (b, ch, v, start, end, quote, col, created, edited) = row?;
                if let (Some(vref), Some(color)) = (verse_from_row(&b, ch, v), HighlightColor::from_i64(col))
                {
                    let h = Highlight {
                        color,
                        created,
                        edited: edited.unwrap_or(created),
                        start: start.max(0) as u32,
                        end: end.and_then(|e| u32::try_from(e).ok()),
                        quote,
                    };
                    self.highlights.entry(vref.key()).or_default().push(h);
                }
            }
            for parts in self.highlights.values_mut() {
                parts.sort_by_key(|h| h.start);
            }
        }

        let note_filter = if has_column(conn, "notes", "deleted")? { "WHERE deleted = 0" } else { "" };
        {
            let mut stmt = conn.prepare(&format!(
                "SELECT book, chapter, verse, body, created, updated FROM notes {note_filter}"
            ))?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            })?;
            for row in rows {
                let (b, ch, v, body, created, updated) = row?;
                if let Some(vref) = verse_from_row(&b, ch, v) {
                    self.notes.insert(vref.key(), Note { body, created, updated });
                }
            }
        }

        let bm_filter = if has_column(conn, "bookmarks", "deleted")? { "WHERE deleted = 0" } else { "" };
        {
            let mut stmt = conn.prepare(&format!(
                "SELECT book, chapter, verse, label, created FROM bookmarks {bm_filter}"
            ))?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })?;
            for row in rows {
                let (b, ch, v, label, created) = row?;
                if let Some(vref) = verse_from_row(&b, ch, v) {
                    self.bookmarks.insert(vref.key(), Bookmark { label, created });
                }
            }
        }

        {
            let mut stmt = conn.prepare(
                "SELECT started, book, chapter, translation, seconds, furthest, verses FROM reading",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)?,
                ))
            })?;
            for row in rows {
                let (started, b, ch, translation, seconds, furthest, verses) = row?;
                if let (Some(book), Ok(chapter), Ok(seconds), Ok(furthest), Ok(verses)) = (
                    BookId::from_code(&b),
                    u8::try_from(ch),
                    u32::try_from(seconds),
                    u8::try_from(furthest),
                    u8::try_from(verses),
                ) {
                    self.reading.insert(
                        started,
                        ReadingSession { started, book, chapter, translation, seconds, furthest, verses },
                    );
                }
            }
        }

        {
            let mut stmt = conn.prepare("SELECT key, value FROM settings")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for row in rows {
                let (k, v) = row?;
                self.settings.insert(k, v);
            }
        }
        Ok(())
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn highlight(&self, v: VerseRef) -> Option<HighlightColor> {
        self.highlights.get(&v.key())?.first().map(|h| h.color)
    }

    pub fn highlight_parts(&self, v: VerseRef) -> &[Highlight] {
        self.highlights.get(&v.key()).map_or(&[], Vec::as_slice)
    }

    pub fn highlight_ranges(&self, v: VerseRef, text: &str) -> Vec<(std::ops::Range<usize>, HighlightColor)> {
        highlight::ranges(self.highlight_parts(v), text)
    }

    pub fn span_color(
        &self,
        span: &TextSpan,
        mut text: impl FnMut(VerseRef) -> Option<String>,
    ) -> Option<HighlightColor> {
        let mut color = None;
        for v in span.refs() {
            let t = text(v)?;
            let c = highlight::color_of(self.highlight_parts(v), &t, span.range_of(v))?;
            match color {
                None => color = Some(c),
                Some(prev) if prev == c => {}
                Some(_) => return None,
            }
        }
        color
    }

    pub fn note(&self, v: VerseRef) -> Option<&Note> {
        self.notes.get(&v.key())
    }

    pub fn bookmark(&self, v: VerseRef) -> Option<&Bookmark> {
        self.bookmarks.get(&v.key())
    }

    pub fn is_bookmarked(&self, v: VerseRef) -> bool {
        self.bookmarks.contains_key(&v.key())
    }

    pub fn set_highlight(&mut self, v: VerseRef, color: Option<HighlightColor>) -> Result<()> {
        let t = now();
        let parts = match color {
            Some(c) => {
                let created = self
                    .highlights
                    .get(&v.key())
                    .and_then(|p| p.iter().map(|h| h.created).min())
                    .unwrap_or(t);
                vec![Highlight { edited: t, ..Highlight::whole(c, created) }]
            }
            None => Vec::new(),
        };
        self.put_highlights(v, parts)
    }

    pub fn highlight_span(
        &mut self,
        span: &TextSpan,
        color: Option<HighlightColor>,
        mut text: impl FnMut(VerseRef) -> Option<String>,
    ) -> Result<()> {
        let t = now();
        let edits: Vec<_> = span
            .refs()
            .into_iter()
            .filter_map(|v| {
                let verse_text = text(v)?;
                let next = highlight::paint(self.highlight_parts(v), &verse_text, span.range_of(v), color, t);
                Some((v, next))
            })
            .collect();
        if edits.len() == 1 {
            let (v, parts) = edits.into_iter().next().unwrap();
            return self.put_highlights(v, parts);
        }
        let apply = |s: &mut Self| {
            for (v, parts) in edits {
                s.put_highlights(v, parts)?;
            }
            Ok(())
        };
        self.atomic(apply)
    }

    pub fn remove_highlight(&mut self, v: VerseRef, start: u32) -> Result<()> {
        let mut parts = self.highlight_parts(v).to_vec();
        let before = parts.len();
        parts.retain(|h| h.start != start);
        if parts.len() != before {
            self.put_highlights(v, parts)?;
        }
        Ok(())
    }

    fn put_highlights(&mut self, v: VerseRef, mut parts: Vec<Highlight>) -> Result<()> {
        parts.sort_by_key(|h| h.start);
        #[cfg(feature = "native")]
        if let Some(conn) = &self.conn {
            let code = v.book.info().code;
            // Bulk imports already own a transaction.
            let tx = conn.is_autocommit().then(|| conn.unchecked_transaction()).transpose()?;
            conn.execute(
                "DELETE FROM highlights WHERE book = ?1 AND chapter = ?2 AND verse = ?3",
                params![code, v.chapter as i64, v.verse as i64],
            )?;
            for h in &parts {
                conn.execute(
                    "INSERT INTO highlights(book, chapter, verse, char_start, char_end, quote, color, created, edited) \
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        code,
                        v.chapter as i64,
                        v.verse as i64,
                        h.start as i64,
                        h.end.map(|e| e as i64),
                        h.quote.as_deref(),
                        h.color.to_i64(),
                        h.created,
                        h.edited,
                    ],
                )?;
            }
            if let Some(tx) = tx {
                tx.commit()?;
            }
        }
        if parts.is_empty() {
            self.highlights.remove(&v.key());
        } else {
            self.highlights.insert(v.key(), parts);
        }
        self.generation += 1;
        Ok(())
    }

    pub fn set_note(&mut self, v: VerseRef, body: &str) -> Result<()> {
        let trimmed = body.trim();
        let t = now();
        let note = if trimmed.is_empty() {
            None
        } else {
            let created = self.notes.get(&v.key()).map_or(t, |n| n.created);
            Some(Note { body: body.to_string(), created, updated: t })
        };
        self.store_note(v, note)
    }

    /// Saves a note (single-device local store; always succeeds cleanly).
    pub fn set_note_over(&mut self, v: VerseRef, body: &str, _base: &str) -> Result<bool> {
        self.set_note(v, body)?;
        Ok(true)
    }

    fn store_note(&mut self, v: VerseRef, note: Option<Note>) -> Result<()> {
        #[cfg(feature = "native")]
        if let Some(conn) = &self.conn {
            let code = v.book.info().code;
            match &note {
                Some(n) => {
                    conn.execute(
                        "INSERT INTO notes(book, chapter, verse, body, created, updated) \
                         VALUES(?1, ?2, ?3, ?4, ?5, ?6) \
                         ON CONFLICT(book, chapter, verse) DO UPDATE SET body = excluded.body, updated = excluded.updated",
                        params![code, v.chapter as i64, v.verse as i64, &n.body, n.created, n.updated],
                    )?;
                }
                None => {
                    conn.execute(
                        "DELETE FROM notes WHERE book = ?1 AND chapter = ?2 AND verse = ?3",
                        params![code, v.chapter as i64, v.verse as i64],
                    )?;
                }
            }
        }
        match note {
            Some(n) => {
                self.notes.insert(v.key(), n);
            }
            None => {
                self.notes.remove(&v.key());
            }
        }
        self.generation += 1;
        Ok(())
    }

    pub fn set_bookmark(&mut self, v: VerseRef, label: Option<&str>) -> Result<()> {
        self.store_bookmark(v, label, now())
    }

    fn store_bookmark(&mut self, v: VerseRef, label: Option<&str>, t: i64) -> Result<()> {
        let bm = label.map(|l| {
            let created = self.bookmarks.get(&v.key()).map_or(t, |b| b.created);
            Bookmark { label: l.to_string(), created }
        });
        #[cfg(feature = "native")]
        if let Some(conn) = &self.conn {
            let code = v.book.info().code;
            match &bm {
                Some(b) => {
                    conn.execute(
                        "INSERT INTO bookmarks(book, chapter, verse, label, created) \
                         VALUES(?1, ?2, ?3, ?4, ?5) \
                         ON CONFLICT(book, chapter, verse) DO UPDATE SET label = excluded.label",
                        params![code, v.chapter as i64, v.verse as i64, &b.label, b.created],
                    )?;
                }
                None => {
                    conn.execute(
                        "DELETE FROM bookmarks WHERE book = ?1 AND chapter = ?2 AND verse = ?3",
                        params![code, v.chapter as i64, v.verse as i64],
                    )?;
                }
            }
        }
        match bm {
            Some(b) => {
                self.bookmarks.insert(v.key(), b);
            }
            None => {
                self.bookmarks.remove(&v.key());
            }
        }
        self.generation += 1;
        Ok(())
    }

    pub fn toggle_bookmark(&mut self, v: VerseRef) -> Result<bool> {
        if self.is_bookmarked(v) {
            self.set_bookmark(v, None)?;
            Ok(false)
        } else {
            self.set_bookmark(v, Some(""))?;
            Ok(true)
        }
    }

    pub fn highlights(&self) -> Vec<(VerseRef, &Highlight)> {
        let mut out: Vec<_> = self
            .highlights
            .iter()
            .filter_map(|(&k, parts)| {
                let v = VerseRef::from_key(k)?;
                Some(parts.iter().map(move |h| (v, h)))
            })
            .flatten()
            .collect();
        out.sort_by_key(|(v, h)| (v.key(), h.start));
        out
    }

    pub fn highlights_dated(&self) -> Vec<(VerseRef, &Highlight)> {
        let mut out = self.highlights();
        out.sort_by(|(va, ha), (vb, hb)| hb.edited.cmp(&ha.edited).then_with(|| va.key().cmp(&vb.key())));
        out
    }

    pub fn notes(&self) -> Vec<(VerseRef, &Note)> {
        let mut out: Vec<_> =
            self.notes.iter().filter_map(|(&k, n)| Some((VerseRef::from_key(k)?, n))).collect();
        out.sort_by_key(|(v, _)| v.key());
        out
    }

    pub fn bookmarks(&self) -> Vec<(VerseRef, &Bookmark)> {
        self.bookmarks.iter().filter_map(|(&k, b)| Some((VerseRef::from_key(k)?, b))).collect()
    }

    /// Recovery exports cover user study content, independent of application preferences.
    pub fn same_study_data(&self, other: &Self) -> bool {
        self.highlights == other.highlights
            && self.notes == other.notes
            && self.bookmarks == other.bookmarks
            && self.reading == other.reading
    }

    pub fn counts(&self) -> (usize, usize, usize) {
        (self.highlights.values().map(Vec::len).sum(), self.notes.len(), self.bookmarks.len())
    }

    pub fn record_reading(&mut self, s: &ReadingSession) -> Result<()> {
        #[cfg(feature = "native")]
        if let Some(conn) = &self.conn {
            conn.execute(
                "INSERT INTO reading(started, book, chapter, translation, seconds, furthest, verses) \
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7) \
                 ON CONFLICT(started) DO UPDATE SET seconds = excluded.seconds, furthest = excluded.furthest, \
                 verses = excluded.verses, translation = excluded.translation",
                params![
                    s.started,
                    s.book.info().code,
                    s.chapter as i64,
                    &s.translation,
                    s.seconds as i64,
                    s.furthest as i64,
                    s.verses as i64,
                ],
            )?;
        }
        self.reading.insert(s.started, s.clone());
        self.generation += 1;
        Ok(())
    }

    pub fn reading_since(&self, since: i64) -> Vec<ReadingSession> {
        self.reading.range(since..).map(|(_, s)| s.clone()).rev().collect()
    }

    pub fn clear_reading(&mut self, since: i64) -> Result<()> {
        #[cfg(feature = "native")]
        if let Some(conn) = &self.conn {
            conn.execute("DELETE FROM reading WHERE started >= ?1", params![since])?;
        }
        self.reading.retain(|&started, _| started < since);
        self.generation += 1;
        Ok(())
    }

    pub fn setting(&self, key: &str) -> Option<&str> {
        self.settings.get(key).map(String::as_str)
    }

    pub fn set_setting(&mut self, key: &str, value: &str) -> Result<()> {
        #[cfg(feature = "native")]
        if let Some(conn) = &self.conn {
            conn.execute(
                "INSERT INTO settings(key, value) VALUES(?1, ?2) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )?;
        }
        self.settings.insert(key.to_string(), value.to_string());
        Ok(())
    }

    pub fn export_json(
        &self,
        translation: &str,
        text: impl Fn(VerseRef) -> Option<String>,
    ) -> Result<String> {
        self.export_json_with(translation, text, Include::STUDY)
    }

    pub fn export_json_with(
        &self,
        translation: &str,
        text: impl Fn(VerseRef) -> Option<String>,
        include: Include,
    ) -> Result<String> {
        let entry = |v: VerseRef| ExportVerse {
            reference: v.to_string(),
            book: v.book.info().code.to_string(),
            chapter: v.chapter,
            verse: v.verse,
            text: text(v),
        };
        let doc = ExportDoc {
            app: "bible-rs".into(),
            format: EXPORT_FORMAT,
            exported_at: rfc3339(now()),
            translation: translation.to_string(),
            highlights: if include.highlights {
                self.highlights()
                    .into_iter()
                    .map(|(v, h)| ExportHighlight {
                        verse: entry(v),
                        color: h.color,
                        created: rfc3339(h.created),
                        start: h.start,
                        end: h.end,
                        quote: h.quote.clone(),
                        edited: (h.edited != h.created).then(|| rfc3339(h.edited)),
                    })
                    .collect()
            } else {
                Vec::new()
            },
            notes: if include.notes {
                self.notes()
                    .into_iter()
                    .map(|(v, n)| ExportNote {
                        verse: entry(v),
                        note: n.body.clone(),
                        created: rfc3339(n.created),
                        updated: rfc3339(n.updated),
                    })
                    .collect()
            } else {
                Vec::new()
            },
            bookmarks: if include.bookmarks {
                self.bookmarks()
                    .into_iter()
                    .map(|(v, b)| ExportBookmark {
                        verse: entry(v),
                        label: b.label.clone(),
                        created: rfc3339(b.created),
                    })
                    .collect()
            } else {
                Vec::new()
            },
            history: if include.history {
                self.reading_since(0)
                    .into_iter()
                    .map(|s| ExportReading {
                        started: rfc3339(s.started),
                        book: s.book.info().code.to_string(),
                        chapter: s.chapter,
                        translation: s.translation,
                        seconds: s.seconds,
                        furthest: s.furthest,
                        verses: s.verses,
                    })
                    .collect()
            } else {
                Vec::new()
            },
        };
        Ok(serde_json::to_string_pretty(&doc)?)
    }

    pub fn export_markdown(&self, translation: &str, text: impl Fn(VerseRef) -> Option<String>) -> String {
        self.export_markdown_with(translation, text, Include::STUDY)
    }

    pub fn export_markdown_with(
        &self,
        translation: &str,
        text: impl Fn(VerseRef) -> Option<String>,
        include: Include,
    ) -> String {
        use std::fmt::Write;
        let mut md = String::new();
        let _ = writeln!(md, "# Bible study notes\n");
        let _ = writeln!(
            md,
            "Exported from Hephzibah Bible on {} · verse text: {translation}\n",
            &rfc3339(now())[..10]
        );
        let bookmarks = if include.bookmarks { self.bookmarks() } else { Vec::new() };
        if !bookmarks.is_empty() {
            let _ = writeln!(md, "## Bookmarks\n");
            for (v, b) in bookmarks {
                if b.label.is_empty() {
                    let _ = writeln!(md, "- **{v}**");
                } else {
                    let _ = writeln!(md, "- **{v}** — {}", b.label);
                }
            }
            md.push('\n');
        }
        let highlights = if include.highlights { self.highlights() } else { Vec::new() };
        if !highlights.is_empty() {
            let _ = writeln!(md, "## Highlights\n");
            let mut book = None;
            for (v, h) in highlights {
                if book != Some(v.book) {
                    book = Some(v.book);
                    let _ = writeln!(md, "### {}\n", v.book.name());
                }
                let t = match text(v) {
                    Some(t) if !h.is_whole() => h.excerpt(&t),
                    Some(t) => t,
                    None => h.quote.clone().unwrap_or_default(),
                };
                let _ = writeln!(md, "- **{v}** ({}) {t}", h.color.name());
            }
            md.push('\n');
        }
        let notes = if include.notes { self.notes() } else { Vec::new() };
        if !notes.is_empty() {
            let _ = writeln!(md, "## Notes\n");
            for (v, n) in notes {
                let _ = writeln!(md, "### {v}\n");
                if let Some(t) = text(v) {
                    let _ = writeln!(md, "> {t}\n");
                }
                let _ = writeln!(md, "{}\n", n.body.trim_end());
            }
        }
        let history = if include.history { self.reading_since(0) } else { Vec::new() };
        if !history.is_empty() {
            let _ = writeln!(md, "## Reading history\n");
            for s in history {
                let minutes = (s.seconds + 30) / 60;
                let done = if s.finished() {
                    "finished".to_string()
                } else {
                    format!("{:.0} %", s.progress() * 100.0)
                };
                let _ = writeln!(
                    md,
                    "- {} — {} {} ({}), {minutes} min, {done}",
                    &rfc3339(s.started)[..10],
                    s.book.name(),
                    s.chapter,
                    s.translation
                );
            }
            md.push('\n');
        }
        md
    }

    /// Imports highlights, notes, bookmarks, and reading history from a JSON export.
    pub fn import_json(&mut self, json: &str) -> Result<(usize, usize, usize)> {
        let doc: ExportDoc = serde_json::from_str(json).context("not a study export")?;
        if doc.app != "bible-rs" && doc.app != "hephzibah-bible" {
            bail!("not a study export");
        }
        if doc.format > EXPORT_FORMAT {
            bail!("unsupported study export version");
        }
        self.atomic(|s| s.apply_import(doc))
    }

    /// Multi-row changes stage all cache updates until SQLite commits.
    pub fn atomic<T>(&mut self, edit: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        // Stage all cache changes privately until the entire document commits.
        let mut staged = self.snapshot();
        #[cfg(feature = "native")]
        if let Some(conn) = &self.conn {
            conn.execute_batch("BEGIN IMMEDIATE")?;
            staged.conn = self.conn.take();
        }
        let result = edit(&mut staged);
        #[cfg(feature = "native")]
        if let Some(conn) = staged.conn.take() {
            self.conn = Some(conn);
            let conn = self.conn.as_ref().unwrap();
            if result.is_err() {
                conn.execute_batch("ROLLBACK")?;
            } else if let Err(e) = conn.execute_batch("COMMIT") {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(e.into());
            } else {
                staged.conn = self.conn.take();
            }
        }
        let counts = result?;
        *self = staged;
        Ok(counts)
    }

    fn apply_import(&mut self, doc: ExportDoc) -> Result<(usize, usize, usize)> {
        let t = now();
        let date = |s: &str| parse_rfc3339(s).unwrap_or(t);
        let verse = |e: &ExportVerse| -> Result<VerseRef> {
            let book = BookId::from_code(&e.book).with_context(|| format!("unknown book {}", e.book))?;
            if ChapterIdx::new(book, e.chapter).is_none() || e.verse == 0 {
                bail!("invalid study reference");
            }
            Ok(VerseRef::new(book, e.chapter, e.verse))
        };

        let mut by_verse: BTreeMap<u32, (VerseRef, Vec<Highlight>)> = BTreeMap::new();
        for h in &doc.highlights {
            let v = verse(&h.verse)?;
            let created = date(&h.created);
            let edited = h.edited.as_deref().and_then(parse_rfc3339).unwrap_or(created);
            by_verse.entry(v.key()).or_insert_with(|| (v, Vec::new())).1.push(Highlight {
                color: h.color,
                created,
                edited,
                start: h.start,
                end: h.end,
                quote: h.quote.clone(),
            });
        }
        for (_, (v, parts)) in by_verse {
            self.put_highlights(v, parts)?;
        }
        for n in &doc.notes {
            let v = verse(&n.verse)?;
            let created = date(&n.created);
            let updated = date(&n.updated);
            if self.notes.get(&v.key()).is_none_or(|cur| updated >= cur.updated) {
                self.store_note(v, Some(Note { body: n.note.clone(), created, updated }))?;
            }
        }
        for b in &doc.bookmarks {
            let v = verse(&b.verse)?;
            self.store_bookmark(v, Some(&b.label), date(&b.created))?;
        }
        for r in &doc.history {
            let book = BookId::from_code(&r.book).context("unknown reading history book")?;
            if ChapterIdx::new(book, r.chapter).is_none() {
                bail!("invalid reading history chapter");
            }
            self.record_reading(&ReadingSession {
                started: date(&r.started),
                book,
                chapter: r.chapter,
                translation: r.translation.clone(),
                seconds: r.seconds,
                furthest: r.furthest,
                verses: r.verses,
            })?;
        }
        Ok((doc.highlights.len(), doc.notes.len(), doc.bookmarks.len()))
    }

    pub fn erase_all(&mut self) -> Result<()> {
        #[cfg(feature = "native")]
        if let Some(conn) = &self.conn {
            let tx = conn.unchecked_transaction()?;
            tx.execute_batch(
                "DELETE FROM highlights; DELETE FROM notes; DELETE FROM bookmarks; DELETE FROM reading;",
            )?;
            tx.commit()?;
        }
        self.highlights.clear();
        self.notes.clear();
        self.bookmarks.clear();
        self.reading.clear();
        self.generation += 1;
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct ExportDoc {
    app: String,
    #[serde(default)]
    format: u32,
    exported_at: String,
    translation: String,
    #[serde(default)]
    highlights: Vec<ExportHighlight>,
    #[serde(default)]
    notes: Vec<ExportNote>,
    #[serde(default)]
    bookmarks: Vec<ExportBookmark>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    history: Vec<ExportReading>,
}

pub const EXPORT_FORMAT: u32 = 2;

#[derive(Serialize, Deserialize)]
struct ExportReading {
    started: String,
    book: String,
    chapter: u8,
    translation: String,
    seconds: u32,
    furthest: u8,
    verses: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Include {
    pub highlights: bool,
    pub notes: bool,
    pub bookmarks: bool,
    pub history: bool,
}

impl Include {
    pub const STUDY: Include = Include { highlights: true, notes: true, bookmarks: true, history: false };
    pub const EVERYTHING: Include = Include { highlights: true, notes: true, bookmarks: true, history: true };

    pub const fn default_none() -> Include {
        Include { highlights: false, notes: false, bookmarks: false, history: false }
    }
}

#[derive(Serialize, Deserialize)]
struct ExportVerse {
    reference: String,
    book: String,
    chapter: u8,
    verse: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    text: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct ExportHighlight {
    #[serde(flatten)]
    verse: ExportVerse,
    color: HighlightColor,
    created: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    start: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    end: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    quote: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    edited: Option<String>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

#[derive(Serialize, Deserialize)]
struct ExportNote {
    #[serde(flatten)]
    verse: ExportVerse,
    note: String,
    created: String,
    updated: String,
}

#[derive(Serialize, Deserialize)]
struct ExportBookmark {
    #[serde(flatten)]
    verse: ExportVerse,
    label: String,
    created: String,
}

/// Unix seconds -> `YYYY-MM-DDTHH:MM:SSZ` (proleptic Gregorian, UTC).
pub fn rfc3339(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

fn parse_rfc3339(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let days = days_from_civil(num(0..4)?, num(5..7)? as u32, num(8..10)? as u32);
    Some(days * 86_400 + num(11..13)? * 3600 + num(14..16)? * 60 + num(17..19)?)
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jn316() -> VerseRef {
        VerseRef::new(BookId(42), 3, 16)
    }

    #[test]
    fn failed_mutations_preserve_sqlite_and_cache() {
        let mut s = StudyStore::open_in_memory().unwrap();
        let v = jn316();
        s.set_highlight(v, Some(HighlightColor::Green)).unwrap();
        s.set_note(v, "before").unwrap();
        s.conn
            .as_ref()
            .unwrap()
            .execute_batch(
                "
            CREATE TRIGGER no_insert BEFORE INSERT ON highlights BEGIN SELECT RAISE(ABORT,'full'); END;
            CREATE TRIGGER no_delete BEFORE DELETE ON notes BEGIN SELECT RAISE(ABORT,'full'); END;
            CREATE TRIGGER no_bookmark BEFORE INSERT ON bookmarks BEGIN SELECT RAISE(ABORT,'full'); END;
        ",
            )
            .unwrap();
        assert!(s.set_highlight(v, Some(HighlightColor::Green)).is_err());
        assert!(s.erase_all().is_err());
        let mut src = StudyStore::new();
        src.set_note(v, "after").unwrap();
        src.set_bookmark(v, Some("test")).unwrap();
        assert!(s.import_json(&src.export_json("test", |_| None).unwrap()).is_err());
        assert_eq!(s.note(v).unwrap().body, "before");
        assert_eq!(s.highlight(v), Some(HighlightColor::Green));
        let reopened = StudyStore::with_connection(s.conn.take().unwrap()).unwrap();
        assert_eq!(reopened.note(v).unwrap().body, "before");
        assert_eq!(reopened.highlight(v), Some(HighlightColor::Green));
    }

    #[test]
    fn reading_sessions() {
        let mut s = StudyStore::open_in_memory().unwrap();
        let sess = ReadingSession {
            started: 1_700_000_000,
            book: BookId(42),
            chapter: 3,
            translation: "kjv".into(),
            seconds: 180,
            furthest: 36,
            verses: 36,
        };
        s.record_reading(&sess).unwrap();
        assert_eq!(s.reading_since(0), vec![sess]);
        s.clear_reading(0).unwrap();
        assert!(s.reading_since(0).is_empty());
    }

    #[test]
    fn crud_and_persistence() {
        let dir = std::env::temp_dir().join(format!("hephzibah-study-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("study.sqlite");
        {
            let mut s = StudyStore::open(&path).unwrap();
            s.set_highlight(jn316(), Some(HighlightColor::Yellow)).unwrap();
            s.set_note(jn316(), "God so loved the world").unwrap();
            assert!(s.toggle_bookmark(jn316()).unwrap());
            s.set_setting("theme", "dark").unwrap();
        }
        let s = StudyStore::open(&path).unwrap();
        assert_eq!(s.highlight(jn316()), Some(HighlightColor::Yellow));
        assert_eq!(s.note(jn316()).unwrap().body, "God so loved the world");
        assert!(s.is_bookmarked(jn316()));
        assert_eq!(s.setting("theme"), Some("dark"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn json_round_trip_and_markdown() {
        let mut s = StudyStore::open_in_memory().unwrap();
        s.set_highlight(jn316(), Some(HighlightColor::Blue)).unwrap();
        s.set_note(jn316(), "Key verse").unwrap();
        s.set_bookmark(jn316(), Some("Gospel")).unwrap();

        let json = s.export_json("KJV", |_| Some("For God so loved the world".into())).unwrap();
        let mut s2 = StudyStore::open_in_memory().unwrap();
        assert_eq!(s2.import_json(&json).unwrap(), (1, 1, 1));
        assert_eq!(s2.highlight(jn316()), Some(HighlightColor::Blue));
        assert_eq!(s2.note(jn316()).unwrap().body, "Key verse");
        assert_eq!(s2.bookmark(jn316()).unwrap().label, "Gospel");

        let md = s2.export_markdown("KJV", |_| Some("For God so loved the world".into()));
        assert!(md.contains("John 3:16"));
        assert!(md.contains("Key verse"));
    }

    #[test]
    fn dates() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339(&rfc3339(1_760_000_000)), Some(1_760_000_000));
    }
}
