//! YouVersion Platform REST API (`api.youversion.com/v1`) — access to licensed Bible versions
//! across 1,280+ languages using the user's YouVersion Platform App Key (`X-YVP-App-Key`).
//!
//! Chapters are fetched from `GET /v1/bibles/{bible_id}/passages/{USFM}.{CHAPTER}?format=html`
//! and parsed via [`crate::youversion_html`]. Required copyright attribution is fetched from
//! `GET /v1/bibles/{bible_id}` and shown with every chapter.

use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::Deserialize;

use super::{BookShare, CachePolicy, FetchedChapter, Source, http_agent};
use crate::books::ChapterIdx;
use crate::youversion_html;

pub const DEFAULT_BASE: &str = "https://api.youversion.com/v1";
pub const WEBSITE: &str = "https://www.bible.com";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YouVersionBible {
    pub id: u32,
    pub abbreviation: String,
    pub title: String,
    pub localized_title: String,
    pub language_tag: String,
    pub copyright: String,
    pub promotional_content: String,
}

impl YouVersionBible {
    /// Best human-readable name for UI display.
    pub fn display_name(&self) -> &str {
        if !self.localized_title.is_empty() {
            &self.localized_title
        } else if !self.title.is_empty() {
            &self.title
        } else {
            &self.abbreviation
        }
    }

    /// Required publisher attribution notice.
    pub fn attribution(&self) -> String {
        let mut parts = Vec::new();
        let cr = self.copyright.trim();
        if !cr.is_empty() {
            parts.push(cr);
        }
        let promo = self.promotional_content.trim();
        if !promo.is_empty() && promo != cr {
            parts.push(promo);
        }
        parts.join(" ")
    }
}

pub struct YouVersion {
    base: String,
    bible_id: u32,
    agent: ureq::Agent,
    /// Cached copyright string fetched once from `GET /v1/bibles/{bible_id}`.
    copyright: Mutex<Option<String>>,
}

impl YouVersion {
    pub fn new(bible_id: u32) -> Self {
        Self::with_base(DEFAULT_BASE, bible_id)
    }

    pub fn with_base(base: &str, bible_id: u32) -> Self {
        Self {
            base: base.trim_end_matches('/').to_string(),
            bible_id,
            agent: http_agent(),
            copyright: Mutex::new(None),
        }
    }

    fn ensure_copyright(&self, key: &str) -> Option<String> {
        if let Some(cached) = self.copyright.lock().unwrap().clone() {
            return (!cached.is_empty()).then_some(cached);
        }
        if let Ok(meta) = fetch_bible_meta_with(&self.agent, &self.base, key, self.bible_id) {
            let notice = meta.attribution();
            *self.copyright.lock().unwrap() = Some(notice.clone());
            return (!notice.is_empty()).then_some(notice);
        }
        None
    }
}

/// Lists licensed Bible versions accessible by `key` for the given BCP-47/ISO language ranges
/// (e.g. `&["en"]`). Follows pagination automatically up to 10 pages.
pub fn list_bibles(base: &str, key: &str, language_ranges: &[&str]) -> Result<Vec<YouVersionBible>> {
    let base = base.trim_end_matches('/');
    let ranges: Vec<&str> = if language_ranges.is_empty() {
        vec!["en"]
    } else {
        language_ranges.iter().copied().map(str::trim).filter(|s| !s.is_empty()).collect()
    };
    let ranges = if ranges.is_empty() { vec!["en"] } else { ranges };
    let agent = http_agent();
    let mut out = Vec::new();
    let mut page_token: Option<String> = None;

    for _ in 0..10 {
        let mut url = format!("{base}/bibles?page_size=99");
        for lang in &ranges {
            url.push_str("&language_ranges[]=");
            url.push_str(&url_encode(lang));
        }
        if let Some(tok) = &page_token {
            url.push_str("&page_token=");
            url.push_str(&url_encode(tok));
        }

        let Some(body) = read_yvp_body(agent.get(&url).header("X-YVP-App-Key", key).call())? else {
            // 204 No Content: no Bibles for this language range.
            break;
        };

        #[derive(Deserialize)]
        struct Page {
            #[serde(default)]
            data: Vec<RawBible>,
            #[serde(default)]
            next_page_token: Option<String>,
        }
        let page: Page = serde_json::from_str(&body).context("unexpected YouVersion /bibles response")?;
        for item in page.data {
            out.push(item.into_bible());
        }
        match page.next_page_token.filter(|t| !t.is_empty()) {
            Some(tok) => page_token = Some(tok),
            None => break,
        }
    }

    out.sort_by(|a, b| {
        a.abbreviation
            .to_lowercase()
            .cmp(&b.abbreviation.to_lowercase())
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });
    Ok(out)
}

/// Fetches metadata (including copyright attribution) for a single YouVersion Bible ID.
pub fn fetch_bible_meta(base: &str, key: &str, bible_id: u32) -> Result<YouVersionBible> {
    fetch_bible_meta_with(&http_agent(), base.trim_end_matches('/'), key, bible_id)
}

fn fetch_bible_meta_with(
    agent: &ureq::Agent,
    base: &str,
    key: &str,
    bible_id: u32,
) -> Result<YouVersionBible> {
    let url = format!("{base}/bibles/{bible_id}");
    let body = read_yvp_body(agent.get(&url).header("X-YVP-App-Key", key).call())?
        .context("YouVersion: empty metadata response")?;
    let raw: RawBible = serde_json::from_str(&body).context("unexpected YouVersion Bible metadata")?;
    Ok(raw.into_bible())
}

impl Source for YouVersion {
    fn policy(&self) -> CachePolicy {
        CachePolicy {
            // Conservative publisher-respecting cache: < 500 verses, never a whole book, 7-day TTL.
            max_verses: 499,
            book_share: BookShare::LessThanWhole,
            max_age_secs: 7 * 86_400,
            min_request_interval: Duration::from_millis(500),
        }
    }

    fn fetch(&self, key: &str, c: ChapterIdx) -> Result<FetchedChapter> {
        let passage_id = format!("{}.{}", c.book().info().code, c.chapter());
        let url = format!(
            "{}/bibles/{}/passages/{passage_id}?format=html&include_headings=true&include_notes=false",
            self.base, self.bible_id
        );
        let body = read_yvp_body(self.agent.get(&url).header("X-YVP-App-Key", key).call())?
            .with_context(|| format!("YouVersion: empty chapter response for {}", c.display()))?;

        #[derive(Deserialize)]
        struct PassageResp {
            #[serde(default)]
            content: String,
        }
        let parsed: PassageResp =
            serde_json::from_str(&body).context("unexpected YouVersion passage response")?;
        let mut chapter = youversion_html::parse_html(c, &parsed.content);
        if chapter.verse_count() == 0 && !parsed.content.trim().is_empty() {
            // Fallback in case the endpoint returned plain text without HTML verse spans.
            chapter = parse_plain_text(c, &parsed.content);
        }
        anyhow::ensure!(chapter.verse_count() > 0, "YouVersion: no verses returned for {}", c.display());
        let copyright = self.ensure_copyright(key);
        Ok(FetchedChapter { chapter, copyright, fums_token: None })
    }
}

/// Minimal fallback parser for plain-text responses using `[n]` or `[c:n]` verse markers.
fn parse_plain_text(c: ChapterIdx, raw: &str) -> crate::model::Translation {
    use crate::model::TranslationBuilder;
    let mut b = TranslationBuilder::for_chapter(c);
    let mut pos = 0usize;
    let mut in_verse = false;
    while let Some((start, end, verse)) = find_bracket_verse(raw, pos) {
        if in_verse {
            let chunk = raw[pos..start].split_whitespace().collect::<Vec<_>>().join(" ");
            if !chunk.is_empty() {
                b.text(&chunk);
            }
        }
        b.begin_verse(verse, verse);
        in_verse = true;
        pos = end;
    }
    if in_verse {
        let chunk = raw[pos..].split_whitespace().collect::<Vec<_>>().join(" ");
        if !chunk.is_empty() {
            b.text(&chunk);
        }
    }
    b.finish()
}

fn find_bracket_verse(s: &str, from: usize) -> Option<(usize, usize, u32)> {
    let bytes = s.as_bytes();
    let mut i = from;
    while let Some(rel) = s[i..].find('[') {
        let start = i + rel;
        let mut j = start + 1;
        while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == b':') {
            j += 1;
        }
        if j < bytes.len() && bytes[j] == b']' && j > start + 1 {
            let verse = s[start + 1..j].rsplit(':').next()?.parse().ok()?;
            let mut end = j + 1;
            if bytes.get(end) == Some(&b' ') {
                end += 1;
            }
            return Some((start, end, verse));
        }
        i = start + 1;
    }
    None
}

#[derive(Deserialize)]
struct RawBible {
    id: u32,
    #[serde(default)]
    abbreviation: String,
    #[serde(default)]
    localized_abbreviation: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    localized_title: String,
    #[serde(default)]
    language_tag: String,
    #[serde(default)]
    copyright: Option<String>,
    #[serde(default)]
    promotional_content: Option<String>,
}

impl RawBible {
    fn into_bible(self) -> YouVersionBible {
        let abbreviation = if !self.localized_abbreviation.trim().is_empty() {
            self.localized_abbreviation.trim().to_string()
        } else {
            self.abbreviation.trim().to_string()
        };
        YouVersionBible {
            id: self.id,
            abbreviation,
            title: self.title.trim().to_string(),
            localized_title: self.localized_title.trim().to_string(),
            language_tag: self.language_tag.trim().to_string(),
            copyright: self.copyright.unwrap_or_default().trim().to_string(),
            promotional_content: self.promotional_content.unwrap_or_default().trim().to_string(),
        }
    }
}

/// Reads a YouVersion Platform HTTP response safely before any JSON parsing:
/// - `204 No Content` → `Ok(None)`
/// - `429 Too Many Requests` (`text/plain` at the edge) → includes `Retry-After` if present
/// - `401` / `403` → clear key/license error message
fn read_yvp_body(
    resp: std::result::Result<ureq::http::Response<ureq::Body>, ureq::Error>,
) -> Result<Option<String>> {
    let mut resp = resp.context("YouVersion Platform: network error")?;
    let status = resp.status().as_u16();
    if status == 204 {
        return Ok(None);
    }
    let retry_after = resp
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let body = resp.body_mut().read_to_string().unwrap_or_default();
    match status {
        200..=299 => Ok(Some(body)),
        401 => anyhow::bail!("YouVersion Platform: invalid App Key (HTTP 401)"),
        403 => anyhow::bail!(
            "YouVersion Platform: access denied — check your App Key or accept this Bible's license in platform.youversion.com (HTTP 403)"
        ),
        404 => anyhow::bail!("YouVersion Platform: passage or Bible version not found (HTTP 404)"),
        422 => anyhow::bail!("YouVersion Platform: invalid query parameters (HTTP 422)"),
        429 => match retry_after {
            Some(secs) => {
                anyhow::bail!("YouVersion Platform: rate limit reached; retry after {secs}s (HTTP 429)")
            }
            None => anyhow::bail!("YouVersion Platform: rate limit reached; try again later (HTTP 429)"),
        },
        _ => anyhow::bail!(
            "YouVersion Platform: HTTP {status}: {}",
            body.chars().take(200).collect::<String>()
        ),
    }
}

fn url_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chapter_memory_budget() {
        let c = ChapterIdx(0);
        let html = crate::youversion_html::parse_html(c, r#"<span class="yv-v" v="1">Sample text</span>"#);
        let plain = parse_plain_text(c, "[1] Sample text");
        let cached = crate::format::decode(&crate::format::encode(&html, 1).unwrap()).unwrap();
        let sizes = [&html, &plain, &cached].map(|t| t.buffer_bytes());
        eprintln!("HTML, plain, disk buffers (bytes) {sizes:?}");
        for t in [&html, &plain, &cached] {
            assert_eq!(t.verse_count(), 1);
            assert_eq!(t.text, "Sample text");
        }
        assert!(sizes.into_iter().all(|n| n <= 16 * 1024));
    }

    #[test]
    fn online_working_set_memory_budget() {
        // Hold 480 verses together, just below the provider's 499-verse limit.
        let text = "Sample text ".repeat(12);
        let html: String = (1..=30).map(|v| format!(r#"<span class="yv-v" v="{v}">{text}</span>"#)).collect();
        let chapters: Vec<_> =
            (0..16).map(|i| crate::youversion_html::parse_html(ChapterIdx(i), &html)).collect();
        assert!(chapters.iter().all(|t| t.verse_count() == 30));
        let total: usize = chapters.iter().map(|t| t.buffer_bytes()).sum();
        eprintln!("16 online chapters, model buffers {total} bytes");
        assert!(total <= 256 * 1024);
    }

    #[test]
    fn attribution_combines_copyright_and_promo_without_duplication() {
        let b = YouVersionBible {
            id: 3034,
            abbreviation: "BSB".into(),
            title: "Berean Standard Bible".into(),
            localized_title: String::new(),
            language_tag: "en".into(),
            copyright: "Public Domain.".into(),
            promotional_content: "Read more on bible.com.".into(),
        };
        assert_eq!(b.display_name(), "Berean Standard Bible");
        assert_eq!(b.attribution(), "Public Domain. Read more on bible.com.");
    }

    #[test]
    fn policy_enforces_conservative_limits() {
        let p = YouVersion::new(3034).policy();
        assert_eq!(p.max_verses, 499);
        assert_eq!(p.book_share, BookShare::LessThanWhole);
        assert!(YouVersion::new(3034).needs_key());
    }
}
