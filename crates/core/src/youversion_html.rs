//! YouVersion Platform REST API HTML (`api.youversion.com/v1`) read into the model.
//!
//! Passages come back as HTML combining USFM class names (`p`, `q1`, `q2`, `s1`, `d`, `b`, `wj`,
//! `nd`, `add`, `qs`, …) with YouVersion-specific classes and attributes:
//!
//! * `<span class="yv-v" v="16">` (optional `ev="18"` for bridged verses) marks a verse start; it
//!   may either wrap the verse text or appear as an empty marker before the text.
//! * `<span class="yv-vlbl">16&nbsp;</span>` holds the printed verse number (dropped, since
//!   bible-rs renders its own).
//! * `<div class="s yv-h">` / `<div class="s1 yv-h">` holds section headings; `<div class="r yv-h">`
//!   holds parallel-passage references (dropped, as in the USFM importer).
//! * Footnote elements (`yv-n`, `note`, `f`, `x`, `[data-verse-footnote]`) are dropped.

use crate::books::ChapterIdx;
use crate::model::{MarkKind, Style, Translation, TranslationBuilder, TranslationMeta};
use crate::usfm::{Para, char_style, para_kind, verse_range};
use crate::xml::{self, Tok};

/// Parses one YouVersion HTML passage into a single-chapter [`Translation`].
pub fn parse_html(c: ChapterIdx, html: &str) -> Translation {
    let mut b = TranslationBuilder::new(TranslationMeta::default());
    b.begin_book(c.book());
    b.begin_chapter(c.chapter() as u32);
    parse_into(&mut b, html);
    b.finish()
}

struct OpenElem<'a> {
    name: &'a str,
    skip: bool,
    styles: Vec<Style>,
    applied: bool,
}

struct Capture<'a> {
    mark: Option<(MarkKind, u8)>,
    end: &'a str,
    depth: usize,
    text: String,
}

/// Feeds YouVersion HTML into `b` (whose book and chapter are already begun); returns how many
/// verses were started.
pub fn parse_into(b: &mut TranslationBuilder, html: &str) -> usize {
    let mut verses = 0usize;
    let mut skip = 0usize;
    let mut open: Vec<OpenElem<'_>> = Vec::new();
    let mut capture: Option<Capture<'_>> = None;

    for tok in xml::tokens(html) {
        match tok {
            Tok::Start { name, attrs } | Tok::Empty { name, attrs } => {
                let empty = matches!(tok, Tok::Empty { .. });
                let class = xml::attr(attrs, "class").unwrap_or_default();
                let classes: Vec<&str> = class.split_whitespace().collect();

                // Inside a heading capture: track nested tags of the same name and drop footnotes.
                if let Some(cap) = &mut capture {
                    if !empty && name == cap.end {
                        cap.depth += 1;
                    }
                    let skip_it = is_skipped(&classes, attrs);
                    if !empty {
                        skip += usize::from(skip_it);
                        open.push(OpenElem { name, skip: skip_it, styles: Vec::new(), applied: false });
                    }
                    continue;
                }

                // Verse marker: `<span class="yv-v" v="16">` or `v="16" ev="18"`.
                if let Some((start, end)) = verse_marker(&classes, attrs) {
                    if start > 0 && skip == 0 {
                        b.begin_verse(start, end);
                        verses += 1;
                    }
                    if !empty {
                        open.push(OpenElem { name, skip: false, styles: Vec::new(), applied: false });
                    }
                    continue;
                }

                // Dropped elements: verse labels, chapter labels, footnotes, cross-references.
                if is_skipped(&classes, attrs) {
                    if !empty {
                        skip += 1;
                        open.push(OpenElem { name, skip: true, styles: Vec::new(), applied: false });
                    }
                    continue;
                }

                // Block / paragraph / heading elements.
                if matches!(name, "div" | "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "section") {
                    if skip == 0 {
                        match classify_block(name, &classes) {
                            BlockKind::Break(kind, level) => {
                                b.mark(kind, level);
                            }
                            BlockKind::Heading(kind, level) if !empty => {
                                capture = Some(Capture {
                                    mark: Some((kind, level)),
                                    end: name,
                                    depth: 1,
                                    text: String::new(),
                                });
                                continue;
                            }
                            BlockKind::Skip if !empty => {
                                skip += 1;
                                open.push(OpenElem { name, skip: true, styles: Vec::new(), applied: false });
                                continue;
                            }
                            BlockKind::Body | BlockKind::Heading(_, _) | BlockKind::Skip => {}
                        }
                    }
                    if !empty {
                        open.push(OpenElem { name, skip: false, styles: Vec::new(), applied: false });
                    }
                    continue;
                }

                if name == "br" {
                    if skip == 0 {
                        b.mark(MarkKind::ParagraphFlush, 0);
                    }
                    continue;
                }

                // Inline character styles (`span`, `em`, `i`, `b`, `strong`, etc.).
                let styles = inline_styles(name, &classes);
                let applied = skip == 0 && !styles.is_empty() && !empty;
                if applied {
                    for s in &styles {
                        b.push_style(*s);
                    }
                }
                if !empty {
                    open.push(OpenElem { name, skip: false, styles, applied });
                }
            }
            Tok::End { name } => {
                if let Some(cap) = &mut capture {
                    if name == cap.end {
                        cap.depth -= 1;
                        if cap.depth == 0 {
                            if let Some(Capture { mark: Some((kind, level)), text, .. }) = capture.take() {
                                let trimmed = text.trim();
                                if !trimmed.is_empty() {
                                    b.heading(kind, level, trimmed);
                                }
                            }
                            continue;
                        }
                    }
                }
                if let Some(at) = open.iter().rposition(|e| e.name == name) {
                    for e in open.drain(at..).rev() {
                        skip = skip.saturating_sub(usize::from(e.skip));
                        if e.applied {
                            for s in e.styles.iter().rev() {
                                b.pop_style(*s);
                            }
                        }
                    }
                }
            }
            Tok::Text(t) => {
                if skip > 0 {
                    continue;
                }
                match &mut capture {
                    Some(c) => c.text.push_str(&t),
                    None => b.text(&t),
                }
            }
        }
    }

    for e in open.iter().rev().filter(|e| e.applied) {
        for s in e.styles.iter().rev() {
            b.pop_style(*s);
        }
    }
    verses
}

fn verse_marker(classes: &[&str], attrs: &str) -> Option<(u32, u32)> {
    let is_verse_class = classes.iter().any(|&c| c == "yv-v" || c == "v");
    let v_attr = xml::attr(attrs, "v").or_else(|| xml::attr(attrs, "data-verse"));
    if !is_verse_class && v_attr.is_none() {
        return None;
    }
    let v = v_attr?;
    let (start, mut end) = verse_range(&v);
    if start == 0 {
        return None;
    }
    if let Some(ev) = xml::attr(attrs, "ev") {
        let (_, ev_end) = verse_range(&ev);
        if ev_end > end {
            end = ev_end;
        }
    }
    Some((start, end))
}

fn is_skipped(classes: &[&str], attrs: &str) -> bool {
    if xml::attr(attrs, "data-verse-footnote").is_some() {
        return true;
    }
    classes.iter().any(|&c| {
        matches!(
            c,
            "yv-vlbl"
                | "yv-clbl"
                | "yv-c"
                | "yv-n"
                | "yv-f"
                | "yv-x"
                | "label"
                | "note"
                | "footnote"
                | "f"
                | "fe"
                | "x"
                | "fr"
                | "ft"
                | "fq"
                | "xt"
                | "c"
                | "cl"
        )
    })
}

enum BlockKind {
    Break(MarkKind, u8),
    Heading(MarkKind, u8),
    Body,
    Skip,
}

fn classify_block(tag: &str, classes: &[&str]) -> BlockKind {
    let mut is_yv_heading = false;
    for &c in classes {
        if c == "yv-h" {
            is_yv_heading = true;
            continue;
        }
        if c == "r" || c == "mr" || c == "sr" || c == "cl" || c == "c" {
            return BlockKind::Skip;
        }
        match para_kind(c) {
            Para::Break(kind, level) => return BlockKind::Break(kind, level),
            Para::Heading(kind, level) => return BlockKind::Heading(kind, level),
            Para::Body => return BlockKind::Body,
            Para::Title(_) => return BlockKind::Skip,
            Para::Ignore => {}
        }
    }
    if is_yv_heading || matches!(tag, "h1" | "h2" | "h3" | "h4" | "h5" | "h6") {
        return BlockKind::Heading(MarkKind::Heading, 1);
    }
    if tag == "p" {
        return BlockKind::Break(MarkKind::Paragraph, 0);
    }
    BlockKind::Body
}

fn inline_styles(tag: &str, classes: &[&str]) -> Vec<Style> {
    let mut styles = Vec::new();
    match tag {
        "em" | "i" => styles.push(Style::Italic),
        "strong" | "b" => styles.push(Style::Bold),
        _ => {}
    }
    for &c in classes {
        if let Some(Some(s)) = char_style(c) {
            if !styles.contains(&s) {
                styles.push(s);
            }
            continue;
        }
        let extra = match c {
            "red" | "words-of-jesus" | "yv-wj" => Some(Style::WordsOfJesus),
            "small-caps" => Some(Style::SmallCaps),
            _ => None,
        };
        if let Some(s) = extra
            && !styles.contains(&s)
        {
            styles.push(s);
        }
    }
    styles
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::books::{BookId, VerseRef};

    // YouVersion Platform HTML format filled with public-domain (KJV) text.
    const JOHN_HTML: &str = r#"
<div class="s1 yv-h">For God So Loved the World</div>
<div class="r yv-h">(Numbers 21:4–9)</div>
<div class="p">
  <span class="yv-v" v="16"><span class="yv-vlbl">16&nbsp;</span><span class="wj">For God so loved the world,<span class="yv-n">A footnote.</span> that he gave his only begotten Son,</span></span>
  <span class="yv-v" v="17" ev="18"><span class="yv-vlbl">17-18&nbsp;</span>For God sent not his <span class="add">own</span> Son into the world.</span>
</div>
"#;

    const PSALM_HTML: &str = r#"
<div class="d yv-h">A Psalm of David.</div>
<div class="q1"><span class="yv-v" v="1"></span>The <span class="nd">Lord</span> is my shepherd;</div>
<div class="q2">I shall not want.</div>
<div class="b"></div>
<div class="q1"><span class="yv-v" v="2"></span>He maketh me to lie down in green pastures.</div>
<div class="qr"><span class="qs">Selah</span></div>
"#;

    #[test]
    fn parses_prose_headings_red_letters_and_bridged_verses() {
        let c = ChapterIdx::new(BookId(42), 3).unwrap();
        let t = parse_html(c, JOHN_HTML);
        let v16 = t.find(VerseRef::new(BookId(42), 3, 16)).unwrap();
        assert_eq!(v16.text, "For God so loved the world, that he gave his only begotten Son,");
        assert_eq!(
            v16.marks.iter().map(|m| m.kind).collect::<Vec<_>>(),
            [MarkKind::Heading, MarkKind::Paragraph]
        );
        assert_eq!(t.mark_text(&v16.marks[0]), "For God So Loved the World");
        assert!(v16.spans.iter().any(|s| s.style == Style::WordsOfJesus));

        let v17 = t.find(VerseRef::new(BookId(42), 3, 18)).unwrap();
        assert_eq!((v17.number, v17.number_end), (17, 18));
        assert_eq!(v17.text, "For God sent not his own Son into the world.");
        assert!(v17.spans.iter().any(|s| s.style == Style::Added));
    }

    #[test]
    fn parses_psalm_poetry_divine_name_and_empty_verse_markers() {
        let c = ChapterIdx::new(BookId::PSALMS, 23).unwrap();
        let t = parse_html(c, PSALM_HTML);
        let v1 = t.find(VerseRef::new(BookId::PSALMS, 23, 1)).unwrap();
        assert_eq!(v1.plain_text(), "The Lord is my shepherd; I shall not want.");
        assert_eq!(
            v1.marks.iter().map(|m| (m.kind, m.level)).collect::<Vec<_>>(),
            [(MarkKind::PsalmTitle, 0), (MarkKind::Poetry, 1), (MarkKind::Poetry, 2)]
        );
        assert_eq!(t.mark_text(&v1.marks[0]), "A Psalm of David.");
        assert!(v1.spans.iter().any(|s| s.style == Style::DivineName));

        let v2 = t.find(VerseRef::new(BookId::PSALMS, 23, 2)).unwrap();
        assert_eq!(v2.plain_text(), "He maketh me to lie down in green pastures. Selah");
        assert!(v2.spans.iter().any(|s| s.style == Style::Selah));
    }
}
