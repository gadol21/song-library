//! Find a song's lyrics without AI, directly from Shironet (Hebrew/Israeli songs) and Genius
//! (international and Hebrew songs), extracting the lyrics verbatim from the site's HTML.
//!
//! Order of sources:
//!   - Hebrew title or artist -> Shironet first, then Genius.
//!   - Non-Hebrew -> Genius first, then Shironet.
//!
//! Environment overrides for tests:
//!   - `SHIRONET_BASE_URL` (default `https://shironet.mako.co.il`)
//!   - `GENIUS_BASE_URL` (default `https://genius.com`)

use std::sync::OnceLock;
use std::time::Duration;

use regex::Regex;
use serde_json::{json, Map, Value};

use crate::gemini::GeminiError;
use crate::html_text;
use crate::log;
use crate::py;

const SHIRONET_DEFAULT_BASE: &str = "https://shironet.mako.co.il";
const GENIUS_DEFAULT_BASE: &str = "https://genius.com";

const FETCH_TIMEOUT_SECONDS: u64 = 15;
const MAX_CANDIDATES_TO_TRY: usize = 3;

const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";
const ACCEPT_HEADER: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";
const ACCEPT_LANGUAGE: &str = "he-IL,he;q=0.9,en-US;q=0.8,en;q=0.7";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Shironet,
    Genius,
}

impl Source {
    fn label_he(self) -> &'static str {
        match self {
            Source::Shironet => "שירונט",
            Source::Genius => "Genius",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundLyrics {
    pub lyrics: String,
    pub source: Source,
    pub source_url: String,
    pub matched_title: Option<String>,
    pub matched_artist: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceOutcome {
    NotFound,
    Blocked,
}

fn has_hebrew(s: &str) -> bool {
    s.chars().any(|c| ('\u{0590}'..='\u{05FF}').contains(&c))
}

fn is_niqqud(c: char) -> bool {
    ('\u{0591}'..='\u{05C7}').contains(&c)
}

fn shironet_base() -> String {
    std::env::var("SHIRONET_BASE_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| SHIRONET_DEFAULT_BASE.into())
        .trim_end_matches('/')
        .to_string()
}

fn genius_base() -> String {
    std::env::var("GENIUS_BASE_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| GENIUS_DEFAULT_BASE.into())
        .trim_end_matches('/')
        .to_string()
}

fn build_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .default_headers({
            let mut h = reqwest::header::HeaderMap::new();
            h.insert(
                "Accept",
                reqwest::header::HeaderValue::from_static(ACCEPT_HEADER),
            );
            h.insert(
                "Accept-Language",
                reqwest::header::HeaderValue::from_static(ACCEPT_LANGUAGE),
            );
            h
        })
        .redirect(reqwest::redirect::Policy::limited(10))
        .connect_timeout(Duration::from_secs(FETCH_TIMEOUT_SECONDS))
        .read_timeout(Duration::from_secs(FETCH_TIMEOUT_SECONDS))
        .build()
        .expect("HTTP client")
}

fn header_charset(content_type: &str) -> Option<String> {
    content_type.split(';').skip(1).find_map(|p| {
        let (k, v) = p.split_once('=')?;
        k.trim()
            .eq_ignore_ascii_case("charset")
            .then(|| v.trim().trim_matches('"').trim_matches('\'').to_lowercase())
    })
}

fn looks_like_bot_block(status: u16, cf_mitigated: bool, body: &str) -> bool {
    if cf_mitigated {
        return true;
    }
    if matches!(status, 403 | 429) {
        return true;
    }
    body.contains("Radware Block Page")
        || body.contains("validate.perfdrive.com")
        || body.contains("cf-challenge")
        || body.contains("/cdn-cgi/challenge-platform")
        || body.contains("Just a moment...")
}

async fn fetch_html(http: &reqwest::Client, url: &str) -> Result<String, SourceOutcome> {
    let response = http.get(url).send().await.map_err(|e| {
        log::warn(&format!("lyrics_search: GET {} failed: {}", url, e));
        SourceOutcome::NotFound
    })?;
    let status = response.status().as_u16();
    let cf_mitigated = response.headers().contains_key("cf-mitigated");
    let content_type = response
        .headers()
        .get("content-type")
        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned());
    let charset = content_type.as_deref().and_then(header_charset);
    let bytes = response
        .bytes()
        .await
        .map_err(|_| SourceOutcome::NotFound)?;
    let text = html_text::decode_page(&bytes, charset.as_deref());
    if looks_like_bot_block(status, cf_mitigated, &text) {
        log::warn(&format!(
            "lyrics_search: blocked by bot protection on {} (HTTP {})",
            url, status
        ));
        return Err(SourceOutcome::Blocked);
    }
    if !(200..300).contains(&status) {
        log::warn(&format!("lyrics_search: HTTP {} from {}", status, url));
        return Err(SourceOutcome::NotFound);
    }
    Ok(text)
}

async fn fetch_json(http: &reqwest::Client, url: &str) -> Result<Value, SourceOutcome> {
    let response = http
        .get(url)
        .header("Accept", "application/json, */*;q=0.8")
        .send()
        .await
        .map_err(|e| {
            log::warn(&format!("lyrics_search: GET {} failed: {}", url, e));
            SourceOutcome::NotFound
        })?;
    let status = response.status().as_u16();
    let cf_mitigated = response.headers().contains_key("cf-mitigated");
    let text = response.text().await.map_err(|_| SourceOutcome::NotFound)?;
    if looks_like_bot_block(status, cf_mitigated, &text) {
        log::warn(&format!(
            "lyrics_search: blocked by bot protection on {} (HTTP {})",
            url, status
        ));
        return Err(SourceOutcome::Blocked);
    }
    if !(200..300).contains(&status) {
        log::warn(&format!("lyrics_search: HTTP {} from {}", status, url));
        return Err(SourceOutcome::NotFound);
    }
    serde_json::from_str(&text).map_err(|_| SourceOutcome::NotFound)
}

// ---------------------------------------------------------------- name matching

/// Strip punctuation inside contractions/abbreviations (e.g. "don't" -> "dont", "הנח\"ל" -> "הנחל")
/// and remove Hebrew niqqud, returning lowercase words.
fn norm_words(s: &str) -> Vec<String> {
    let cleaned: String = s
        .chars()
        .filter(|&c| {
            !is_niqqud(c)
                && !matches!(
                    c,
                    '\'' | '"' | '\u{2018}' | '\u{2019}' | '\u{05F3}' | '\u{05F4}'
                )
        })
        .collect();
    cleaned
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn compact_name(s: &str) -> String {
    norm_words(s).concat()
}

/// Remove trailing parentheticals `(Remastered)` / `[Live]` and `feat.` / `ft.` clauses.
fn strip_decorators(s: &str) -> String {
    static PARENS: OnceLock<Regex> = OnceLock::new();
    static FEAT: OnceLock<Regex> = OnceLock::new();
    let s = PARENS
        .get_or_init(|| Regex::new(r"\s*[\(\[][^\)\]]*[\)\]]").unwrap())
        .replace_all(s, " ");
    let s = FEAT
        .get_or_init(|| Regex::new(r"(?i)\b(?:feat\.?|featuring|ft\.?)\b.*$").unwrap())
        .replace(&s, "");
    s.trim().to_string()
}

/// Score how closely `got` matches `want` (0..=100).
pub fn name_score(want: &str, got: &str) -> u32 {
    let wc = compact_name(want);
    let gc = compact_name(got);
    if wc.is_empty() || gc.is_empty() {
        return 0;
    }
    if wc == gc {
        return 100;
    }
    let wc_clean = compact_name(&strip_decorators(want));
    let gc_clean = compact_name(&strip_decorators(got));
    if !wc_clean.is_empty() && wc_clean == gc_clean {
        return 92;
    }
    if gc.contains(&wc) || (!wc_clean.is_empty() && gc_clean.contains(&wc_clean)) {
        return 75;
    }
    if wc.contains(&gc) || (!gc_clean.is_empty() && wc_clean.contains(&gc_clean)) {
        return 65;
    }
    let ww = norm_words(&strip_decorators(want));
    let gw = norm_words(&strip_decorators(got));
    if ww.is_empty() || gw.is_empty() {
        return 0;
    }
    let matched = ww
        .iter()
        .filter(|w| {
            gw.iter().any(|g| {
                g == *w
                    || (w.chars().count() >= 3
                        && (g.contains(w.as_str()) || w.contains(g.as_str())))
            })
        })
        .count();
    if matched == 0 {
        return 0;
    }
    ((matched * 60) / ww.len()) as u32
}

// ---------------------------------------------------------------- lyrics text cleanup

/// Is a trimmed line purely a non-sung section header (e.g. `[Chorus]`, `[Verse 1]`, `פזמון:`, `בית א':`)?
fn is_section_header(line: &str) -> bool {
    if line.is_empty() {
        return false;
    }
    // Bracketed Genius/lyrics headers: the whole line is `[...]` (with no other text outside)
    if line.starts_with('[') && line.ends_with(']') && !line[1..line.len() - 1].contains('[') {
        return true;
    }
    static HEBREW_OR_EN_LABEL: OnceLock<Regex> = OnceLock::new();
    let re = HEBREW_OR_EN_LABEL.get_or_init(|| {
        Regex::new(
            r#"(?i)^\(?\s*(?:פזמון(?:\s+חוזר)?|בית|גשר|מעבר|סיום|פתיחה|סולו|verse|chorus|pre-?chorus|post-?chorus|bridge|intro|outro|hook|refrain)(?:\s+(?:\d+|[א-ת]['״"]?))?\s*:?\s*\)?$"#,
        )
        .unwrap()
    });
    re.is_match(line)
}

/// Clean extracted lyrics while preserving exact wording and verse breaks.
/// Section headers are replaced by a blank line so verses remain cleanly separated.
pub fn clean_extracted_lyrics(raw: &str) -> String {
    static HORIZ_SPACE: OnceLock<Regex> = OnceLock::new();
    let horiz = HORIZ_SPACE.get_or_init(|| Regex::new("[ \t\u{a0}\u{200b}\u{feff}]+").unwrap());

    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines: Vec<String> = Vec::new();
    for raw_line in normalized.split('\n') {
        let collapsed = horiz.replace_all(raw_line, " ");
        let trimmed = py::strip(&collapsed);
        if trimmed.is_empty() || is_section_header(trimmed) {
            if lines.last().is_some_and(|l| !l.is_empty()) {
                lines.push(String::new());
            }
        } else {
            lines.push(trimmed.to_string());
        }
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines.join("\n")
}

/// Convert an HTML lyrics fragment (where `<br>` / `</p>` define line breaks, and raw `\r`/`\n`
/// are ordinary HTML whitespace) into plain text with line/stanza breaks intact.
fn lyrics_html_fragment_to_text(html_fragment: &str) -> String {
    static RAW_NEWLINES: OnceLock<Regex> = OnceLock::new();
    static BR_TAG: OnceLock<Regex> = OnceLock::new();
    static BLOCK_CLOSE: OnceLock<Regex> = OnceLock::new();
    static ANY_TAG: OnceLock<Regex> = OnceLock::new();

    // In HTML, raw \r and \n are whitespace; <br> is the actual line break.
    let s = RAW_NEWLINES
        .get_or_init(|| Regex::new(r"[\r\n]+").unwrap())
        .replace_all(html_fragment, " ");
    let s = BR_TAG
        .get_or_init(|| Regex::new(r"(?i)<br\s*/?>").unwrap())
        .replace_all(&s, "\n");
    let s = BLOCK_CLOSE
        .get_or_init(|| Regex::new(r"(?i)</p\s*>").unwrap())
        .replace_all(&s, "\n\n");
    let s = ANY_TAG
        .get_or_init(|| Regex::new(r"<[^>]+>").unwrap())
        .replace_all(&s, "");
    html_text::unescape(&s)
}

fn strip_tags_and_unescape(html_fragment: &str) -> String {
    static ANY_TAG: OnceLock<Regex> = OnceLock::new();
    let s = ANY_TAG
        .get_or_init(|| Regex::new(r"<[^>]+>").unwrap())
        .replace_all(html_fragment, "");
    py::strip(&html_text::unescape(&s)).to_string()
}

// ---------------------------------------------------------------- balanced HTML tag scanner

/// Find the closing `>` of the opening tag starting at `start` (which must point to `<`),
/// respecting single- and double-quoted attribute values.
fn find_tag_end(html: &str, start: usize) -> Option<usize> {
    let bytes = html.as_bytes();
    let mut i = start + 1;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(i + 1),
            None => {}
        }
        i += 1;
    }
    None
}

fn is_tag_boundary(b: Option<u8>) -> bool {
    matches!(b, Some(b' ' | b'\t' | b'\r' | b'\n' | b'/' | b'>') | None)
}

/// Given an opening `<tag ...>` starting at `tag_start` (with open tag ending at `open_end`),
/// find the byte range `(open_end, close_start, close_end)` of the matching closing `</tag>`.
fn find_matching_close(html: &str, tag: &str, open_end: usize) -> Option<(usize, usize)> {
    let bytes = html.as_bytes();
    let tag_bytes = tag.as_bytes();
    let mut depth: usize = 1;
    let mut pos = open_end;

    while pos < bytes.len() {
        let rel = html[pos..].find('<')?;
        let lt = pos + rel;
        let rest = &bytes[lt + 1..];
        if rest.first() == Some(&b'/') {
            if rest.len() > tag_bytes.len()
                && rest[1..1 + tag_bytes.len()].eq_ignore_ascii_case(tag_bytes)
                && is_tag_boundary(rest.get(1 + tag_bytes.len()).copied())
            {
                let close_end = find_tag_end(html, lt)?;
                depth -= 1;
                if depth == 0 {
                    return Some((lt, close_end));
                }
                pos = close_end;
                continue;
            }
        } else if rest.len() >= tag_bytes.len()
            && rest[..tag_bytes.len()].eq_ignore_ascii_case(tag_bytes)
            && is_tag_boundary(rest.get(tag_bytes.len()).copied())
        {
            if let Some(end) = find_tag_end(html, lt) {
                let self_closing = bytes[..end - 1]
                    .iter()
                    .rev()
                    .find(|b| !b.is_ascii_whitespace())
                    == Some(&b'/');
                if !self_closing {
                    depth += 1;
                }
                pos = end;
                continue;
            }
        }
        pos = lt + 1;
    }
    None
}

/// Extract inner HTML of every balanced `<tag ...>` whose opening tag satisfies `predicate`.
fn extract_balanced_elements<F>(html: &str, tag: &str, mut predicate: F) -> Vec<String>
where
    F: FnMut(&str) -> bool,
{
    let bytes = html.as_bytes();
    let tag_bytes = tag.as_bytes();
    let mut results = Vec::new();
    let mut pos = 0;

    while pos < bytes.len() {
        let Some(rel) = html[pos..].find('<') else {
            break;
        };
        let lt = pos + rel;
        let rest = &bytes[lt + 1..];
        if rest.len() >= tag_bytes.len()
            && rest[..tag_bytes.len()].eq_ignore_ascii_case(tag_bytes)
            && is_tag_boundary(rest.get(tag_bytes.len()).copied())
        {
            if let Some(open_end) = find_tag_end(html, lt) {
                let open_tag = &html[lt..open_end];
                if predicate(open_tag) {
                    let self_closing = bytes[..open_end - 1]
                        .iter()
                        .rev()
                        .find(|b| !b.is_ascii_whitespace())
                        == Some(&b'/');
                    if self_closing {
                        results.push(String::new());
                        pos = open_end;
                        continue;
                    }
                    if let Some((close_start, close_end)) = find_matching_close(html, tag, open_end)
                    {
                        results.push(html[open_end..close_start].to_string());
                        pos = close_end;
                        continue;
                    }
                }
                pos = open_end;
                continue;
            }
        }
        pos = lt + 1;
    }
    results
}

/// Remove every balanced `<tag ...>...</tag>` subtree whose opening tag satisfies `predicate`.
fn remove_balanced_elements<F>(html: &str, tag: &str, mut predicate: F) -> String
where
    F: FnMut(&str) -> bool,
{
    let bytes = html.as_bytes();
    let tag_bytes = tag.as_bytes();
    let mut out = String::with_capacity(html.len());
    let mut last_copied = 0;
    let mut pos = 0;

    while pos < bytes.len() {
        let Some(rel) = html[pos..].find('<') else {
            break;
        };
        let lt = pos + rel;
        let rest = &bytes[lt + 1..];
        if rest.len() >= tag_bytes.len()
            && rest[..tag_bytes.len()].eq_ignore_ascii_case(tag_bytes)
            && is_tag_boundary(rest.get(tag_bytes.len()).copied())
        {
            if let Some(open_end) = find_tag_end(html, lt) {
                let open_tag = &html[lt..open_end];
                if predicate(open_tag) {
                    let self_closing = bytes[..open_end - 1]
                        .iter()
                        .rev()
                        .find(|b| !b.is_ascii_whitespace())
                        == Some(&b'/');
                    let skip_to = if self_closing {
                        Some(open_end)
                    } else {
                        find_matching_close(html, tag, open_end).map(|(_, end)| end)
                    };
                    if let Some(end) = skip_to {
                        out.push_str(&html[last_copied..lt]);
                        last_copied = end;
                        pos = end;
                        continue;
                    }
                }
                pos = open_end;
                continue;
            }
        }
        pos = lt + 1;
    }
    out.push_str(&html[last_copied..]);
    out
}

/// Extract an attribute's value from an opening tag string (e.g. `href="..."` or `content='...'`).
fn attr_value(open_tag: &str, name: &str) -> Option<String> {
    let pattern = format!(
        r#"(?i)\b{}\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#,
        regex::escape(name)
    );
    let re = Regex::new(&pattern).ok()?;
    let caps = re.captures(open_tag)?;
    let raw = caps
        .get(1)
        .or_else(|| caps.get(2))
        .or_else(|| caps.get(3))?
        .as_str();
    Some(html_text::unescape(raw))
}

// ---------------------------------------------------------------- Shironet

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShironetHit {
    pub prfid: String,
    pub wrkid: String,
    pub lang: String,
    pub title: String,
    pub artist: Option<String>,
}

impl ShironetHit {
    fn url(&self, base: &str) -> String {
        format!(
            "{}/artist?type=lyrics&lang={}&prfid={}&wrkid={}",
            base, self.lang, self.prfid, self.wrkid
        )
    }
}

fn query_param(url_or_path: &str, key: &str) -> Option<String> {
    let (_, query) = url_or_path.split_once('?')?;
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if k.eq_ignore_ascii_case(key) {
            return Some(v.to_string());
        }
    }
    None
}

/// Parse Shironet search results HTML into song candidates (title + adjacent artist link if present).
pub fn parse_shironet_search(html: &str) -> Vec<ShironetHit> {
    static ANCHOR: OnceLock<Regex> = OnceLock::new();
    let anchor_re = ANCHOR.get_or_init(|| Regex::new(r"(?is)<a\b([^>]*)>(.*?)</a>").unwrap());

    let anchors: Vec<(usize, usize, String, String)> = anchor_re
        .captures_iter(html)
        .filter_map(|c| {
            let full = c.get(0)?;
            let attrs = c.get(1)?.as_str();
            let href = attr_value(&format!("<a{}>", attrs), "href")?;
            let text = strip_tags_and_unescape(c.get(2)?.as_str());
            Some((full.start(), full.end(), href, text))
        })
        .collect();

    let mut hits: Vec<ShironetHit> = Vec::new();
    for (idx, (_, end, href, title)) in anchors.iter().enumerate() {
        if title.is_empty() || !href.contains("artist?") {
            continue;
        }
        if query_param(href, "type").as_deref() != Some("lyrics") {
            continue;
        }
        if query_param(href, "play").as_deref() == Some("true") {
            continue;
        }
        let (Some(prfid), Some(wrkid)) = (query_param(href, "prfid"), query_param(href, "wrkid"))
        else {
            continue;
        };
        if !prfid.chars().all(|c| c.is_ascii_digit())
            || !wrkid.chars().all(|c| c.is_ascii_digit())
            || prfid.is_empty()
            || wrkid.is_empty()
        {
            continue;
        }
        if hits.iter().any(|h| h.prfid == prfid && h.wrkid == wrkid) {
            continue;
        }
        let lang = query_param(href, "lang")
            .filter(|l| !l.is_empty() && l.chars().all(|c| c.is_ascii_digit()))
            .unwrap_or_else(|| "1".into());

        // Shironet displays the artist link right after the song link (`Song Title - Artist Name`).
        let artist = anchors
            .get(idx + 1)
            .and_then(|(next_start, _, next_href, next_text)| {
                if *next_start > *end + 400 || next_text.is_empty() {
                    return None;
                }
                let between = &html[*end..*next_start];
                if between.to_ascii_lowercase().contains("</tr>") {
                    return None;
                }
                let is_artist_link = next_href.contains("artist?")
                    && query_param(next_href, "wrkid").is_none()
                    && query_param(next_href, "prfid").as_deref() == Some(prfid.as_str());
                is_artist_link.then(|| next_text.clone())
            });

        hits.push(ShironetHit {
            prfid,
            wrkid,
            lang,
            title: title.clone(),
            artist,
        });
    }
    hits
}

pub fn rank_shironet_hits(hits: &[ShironetHit], title: &str, artist: &str) -> Vec<ShironetHit> {
    let mut scored: Vec<(bool, u32, u32, usize, &ShironetHit)> = hits
        .iter()
        .enumerate()
        .filter_map(|(i, h)| {
            let ts = name_score(title, &h.title);
            if ts < 50 {
                return None;
            }
            let (artist_known, ascore) = match h.artist.as_deref() {
                Some(a) => (true, name_score(artist, a)),
                None => (false, 0),
            };
            // If we know the artist from the search listing, prefer candidates whose artist matches
            let strong_artist = artist_known && ascore >= 40;
            Some((strong_artist, ts * 2 + ascore, ts, i, h))
        })
        .collect();
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| a.3.cmp(&b.3))
    });
    scored
        .into_iter()
        .map(|(_, _, _, _, h)| h.clone())
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedPage {
    pub lyrics: String,
    pub title: Option<String>,
    pub artist: Option<String>,
}

/// Extract exact lyrics, title, and artist from a Shironet song page.
pub fn parse_shironet_song_page(html: &str) -> Option<ParsedPage> {
    let spans = extract_balanced_elements(html, "span", |open| {
        let lower = open.to_ascii_lowercase();
        lower.contains("artist_lyrics_text")
            || lower.contains("itemprop=\"lyrics\"")
            || lower.contains("itemprop='lyrics'")
    });
    let lyrics_raw = spans.into_iter().find(|s| !s.trim().is_empty())?;
    let lyrics = clean_extracted_lyrics(&lyrics_html_fragment_to_text(&lyrics_raw));
    if lyrics.is_empty() {
        return None;
    }

    static TITLE_H1: OnceLock<Regex> = OnceLock::new();
    static ARTIST_A: OnceLock<Regex> = OnceLock::new();
    static TITLE_TAG: OnceLock<Regex> = OnceLock::new();
    static META_ARTIST: OnceLock<Regex> = OnceLock::new();

    let title_from_el = TITLE_H1
        .get_or_init(|| {
            Regex::new(r#"(?is)<h1[^>]*class="[^"]*artist_song_name_txt[^"]*"[^>]*>(.*?)</h1>"#)
                .unwrap()
        })
        .captures(html)
        .map(|c| strip_tags_and_unescape(&c[1]))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            extract_balanced_elements(html, "span", |open| {
                open.to_ascii_lowercase().contains("artist_song_name_txt")
            })
            .into_iter()
            .map(|s| strip_tags_and_unescape(&s))
            .find(|s| !s.is_empty())
        });

    let artist_from_el = ARTIST_A
        .get_or_init(|| {
            Regex::new(r#"(?is)<a[^>]*class="[^"]*artist_singer_title[^"]*"[^>]*>(.*?)</a>"#)
                .unwrap()
        })
        .captures(html)
        .map(|c| strip_tags_and_unescape(&c[1]))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            META_ARTIST
                .get_or_init(|| {
                    Regex::new(r#"(?is)<meta[^>]*itemprop=["']byArtist["'][^>]*>"#).unwrap()
                })
                .find(html)
                .and_then(|m| attr_value(m.as_str(), "content"))
                .map(|s| py::strip(&s).to_string())
                .filter(|s| !s.is_empty())
        });

    let (title_fallback, artist_fallback) = TITLE_TAG
        .get_or_init(|| {
            Regex::new(r"(?is)<title>\s*מילים לשיר\s*(.*?)\s*-\s*שירונט\s*</title>").unwrap()
        })
        .captures(html)
        .map(|c| {
            let full = strip_tags_and_unescape(&c[1]);
            match full.rsplit_once(" - ") {
                Some((t, a)) => (Some(t.trim().to_string()), Some(a.trim().to_string())),
                None => (Some(full), None),
            }
        })
        .unwrap_or((None, None));

    Some(ParsedPage {
        lyrics,
        title: title_from_el.or(title_fallback),
        artist: artist_from_el.or(artist_fallback),
    })
}

fn shironet_search_url(
    base: &str,
    path: &str,
    query: &str,
    extra_type: Option<&str>,
) -> Option<String> {
    let mut params: Vec<(&str, &str)> = vec![("q", query)];
    if let Some(t) = extra_type {
        params.push(("type", t));
    }
    reqwest::Url::parse_with_params(&format!("{}{}", base, path), &params)
        .ok()
        .map(|u| u.to_string())
}

async fn search_shironet(
    http: &reqwest::Client,
    base: &str,
    title: &str,
    artist: &str,
) -> Result<FoundLyrics, SourceOutcome> {
    let combined = format!("{} {}", title, artist);
    let search_urls: Vec<String> = [
        shironet_search_url(base, "/search", &combined, None),
        shironet_search_url(base, "/searchSongs", title, Some("works")),
    ]
    .into_iter()
    .flatten()
    .collect();

    let mut all_hits: Vec<ShironetHit> = Vec::new();
    for url in &search_urls {
        let html = fetch_html(http, url).await?;
        let new_hits = parse_shironet_search(&html);
        for h in new_hits {
            if !all_hits
                .iter()
                .any(|o| o.prfid == h.prfid && o.wrkid == h.wrkid)
            {
                all_hits.push(h);
            }
        }
        // Stop searching as soon as we already have a strong title + artist match
        let ranked_so_far = rank_shironet_hits(&all_hits, title, artist);
        if let Some(top) = ranked_so_far.first() {
            let ts = name_score(title, &top.title);
            let ascore = top.artist.as_deref().map_or(0, |a| name_score(artist, a));
            if ts >= 65 && ascore >= 40 {
                break;
            }
        }
    }

    let ranked = rank_shironet_hits(&all_hits, title, artist);
    if ranked.is_empty() {
        return Err(SourceOutcome::NotFound);
    }

    let mut fallback: Option<FoundLyrics> = None;
    for hit in ranked.into_iter().take(MAX_CANDIDATES_TO_TRY) {
        let page_url = hit.url(base);
        let html = fetch_html(http, &page_url).await?;
        let Some(parsed) = parse_shironet_song_page(&html) else {
            continue;
        };
        let page_title = parsed.title.as_deref().unwrap_or(&hit.title);
        let page_artist = parsed.artist.as_deref().or(hit.artist.as_deref());
        let ts = name_score(title, page_title);
        if ts < 50 {
            continue;
        }
        let artist_ok = page_artist.is_none_or(|a| name_score(artist, a) >= 40);
        let found = FoundLyrics {
            lyrics: parsed.lyrics,
            source: Source::Shironet,
            source_url: page_url,
            matched_title: Some(page_title.to_string()),
            matched_artist: page_artist.map(String::from),
        };
        if artist_ok {
            return Ok(found);
        }
        if fallback.is_none() && ts >= 75 {
            fallback = Some(found);
        }
    }

    // Only accept a title-only match if the artist names are in different scripts (e.g. Hebrew vs English)
    if let Some(f) = fallback {
        if let Some(ref got_artist) = f.matched_artist {
            if has_hebrew(artist) != has_hebrew(got_artist) {
                return Ok(f);
            }
        }
    }
    Err(SourceOutcome::NotFound)
}

// ---------------------------------------------------------------- Genius

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeniusHit {
    pub id: u64,
    pub title: String,
    pub artist: String,
    pub artist_names: String,
    pub path: String,
    pub url: String,
    pub pageviews: u64,
}

const GENIUS_EXCLUDED_TITLE_TERMS: &[&str] = &[
    "tracklist",
    "track list",
    "album art",
    "album artwork",
    "liner notes",
    "booklet",
    "credits",
    "setlist",
    "interview",
    "english translation",
    "romanized",
    "תרגום",
];

const GENIUS_EXCLUDED_ARTISTS: &[&str] = &[
    "genius english translations",
    "genius romanizations",
    "genius translations",
    "genius traductions",
    "genius traducciones",
    "genius deutsche",
    "genius brasil",
];

/// Extract song hits from a Genius `/api/search/multi` JSON payload.
pub fn parse_genius_search(json: &Value) -> Vec<GeniusHit> {
    let Some(sections) = json
        .get("response")
        .and_then(|r| r.get("sections"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut hits: Vec<GeniusHit> = Vec::new();
    for section in sections {
        let Some(section_hits) = section.get("hits").and_then(Value::as_array) else {
            continue;
        };
        for hit in section_hits {
            let is_song = hit.get("type").and_then(Value::as_str) == Some("song")
                || hit.get("index").and_then(Value::as_str) == Some("song");
            if !is_song {
                continue;
            }
            let Some(result) = hit.get("result") else {
                continue;
            };
            if result
                .get("lyrics_state")
                .and_then(Value::as_str)
                .is_some_and(|s| s != "complete")
            {
                continue;
            }
            if result
                .get("instrumental")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                continue;
            }
            let id = result.get("id").and_then(Value::as_u64).unwrap_or(0);
            let title = result
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let artist = result
                .get("primary_artist")
                .and_then(|a| a.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let artist_names = result
                .get("artist_names")
                .and_then(Value::as_str)
                .unwrap_or(&artist)
                .trim()
                .to_string();
            let path = result
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let url = result
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if title.is_empty() || (path.is_empty() && url.is_empty()) {
                continue;
            }
            if hits.iter().any(|h| (id != 0 && h.id == id) || h.url == url) {
                continue;
            }
            let pageviews = result
                .get("stats")
                .and_then(|s| s.get("pageviews"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            hits.push(GeniusHit {
                id,
                title,
                artist,
                artist_names,
                path,
                url,
                pageviews,
            });
        }
    }
    hits
}

pub fn rank_genius_hits(hits: &[GeniusHit], title: &str, artist: &str) -> Vec<GeniusHit> {
    let want_title_lower = title.to_lowercase();
    let want_artist_lower = artist.to_lowercase();

    let mut scored: Vec<(bool, u32, u64, &GeniusHit)> = hits
        .iter()
        .filter_map(|h| {
            let h_title_lower = h.title.to_lowercase();
            let h_artist_lower = h.artist.to_lowercase();
            if GENIUS_EXCLUDED_TITLE_TERMS
                .iter()
                .any(|term| h_title_lower.contains(term) && !want_title_lower.contains(term))
            {
                return None;
            }
            if GENIUS_EXCLUDED_ARTISTS
                .iter()
                .any(|a| h_artist_lower.contains(a) && !want_artist_lower.contains(a))
            {
                return None;
            }
            let ts = name_score(title, &h.title);
            if ts < 50 {
                return None;
            }
            let ascore = name_score(artist, &h.artist).max(name_score(artist, &h.artist_names));
            let artist_matches = ascore >= 40;
            // Allow script mismatch (e.g. Hebrew artist query vs transliterated English artist on Genius)
            // only if the title is a strong match.
            let cross_script_ok =
                !artist_matches && ts >= 75 && has_hebrew(artist) != has_hebrew(&h.artist);
            if !artist_matches && !cross_script_ok {
                return None;
            }
            Some((artist_matches, ts * 2 + ascore, h.pageviews, h))
        })
        .collect();

    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| b.2.cmp(&a.2))
    });
    scored.into_iter().map(|(_, _, _, h)| h.clone()).collect()
}

/// Decode a JS single-quoted string literal (as used in `window.__PRELOADED_STATE__ = JSON.parse('...')`).
fn decode_js_single_quoted(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('\'') => out.push('\''),
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some('/') => out.push('/'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('b') => out.push('\u{0008}'),
            Some('f') => out.push('\u{000C}'),
            Some('u') => {
                let hex: String = chars.by_ref().take(4).collect();
                if hex.len() == 4 {
                    if let Ok(code) = u32::from_str_radix(&hex, 16) {
                        if let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                            continue;
                        }
                    }
                }
                out.push_str("\\u");
                out.push_str(&hex);
            }
            Some(other) => out.push(other),
            None => break,
        }
    }
    out
}

fn extract_genius_preloaded_lyrics_html(page: &str) -> Option<String> {
    static PRELOADED: OnceLock<Regex> = OnceLock::new();
    let re = PRELOADED.get_or_init(|| {
        Regex::new(r"window\.__PRELOADED_STATE__\s*=\s*JSON\.parse\('((?:[^'\\]|\\.)*)'\)").unwrap()
    });
    let cap = re.captures(page)?;
    let decoded = decode_js_single_quoted(&cap[1]);
    let state: Value = serde_json::from_str(&decoded).ok()?;
    state
        .get("songPage")?
        .get("lyricsData")?
        .get("body")?
        .get("html")?
        .as_str()
        .map(String::from)
}

/// Extract exact lyrics from a Genius song page HTML.
pub fn parse_genius_song_page(html: &str) -> Option<String> {
    let containers = extract_balanced_elements(html, "div", |open| {
        let lower = open.to_ascii_lowercase();
        lower.contains("data-lyrics-container=\"true\"")
            || lower.contains("data-lyrics-container='true'")
    });

    let raw = if !containers.is_empty() {
        let mut combined = String::new();
        for container in containers {
            // Strip Genius's contributor/translations header and any non-lyrics excluded blocks
            let cleaned = remove_balanced_elements(&container, "div", |open| {
                let lower = open.to_ascii_lowercase();
                lower.contains("data-exclude-from-selection=\"true\"")
                    || lower.contains("data-exclude-from-selection='true'")
                    || lower.contains("lyricsheader")
            });
            let text = lyrics_html_fragment_to_text(&cleaned);
            if text.trim().is_empty() {
                // Genius puts an empty data-lyrics-container between sections
                combined.push('\n');
            } else {
                if !combined.is_empty() && !combined.ends_with('\n') && !text.starts_with('\n') {
                    combined.push('\n');
                }
                combined.push_str(&text);
            }
        }
        combined
    } else {
        let preloaded_html = extract_genius_preloaded_lyrics_html(html)?;
        lyrics_html_fragment_to_text(&preloaded_html)
    };

    let lyrics = clean_extracted_lyrics(&raw);
    (!lyrics.is_empty()).then_some(lyrics)
}

fn genius_song_url(base: &str, hit: &GeniusHit) -> String {
    if !hit.path.is_empty() {
        let path = if hit.path.starts_with('/') {
            hit.path.clone()
        } else {
            format!("/{}", hit.path)
        };
        format!("{}{}", base, path)
    } else {
        hit.url.clone()
    }
}

async fn search_genius(
    http: &reqwest::Client,
    base: &str,
    title: &str,
    artist: &str,
) -> Result<FoundLyrics, SourceOutcome> {
    let queries = [format!("{} {}", title, artist), title.to_string()];

    let mut all_hits: Vec<GeniusHit> = Vec::new();
    for q in &queries {
        let Ok(url) = reqwest::Url::parse_with_params(
            &format!("{}/api/search/multi", base),
            &[("per_page", "5"), ("q", q.as_str())],
        ) else {
            continue;
        };
        let payload = fetch_json(http, url.as_str()).await?;
        for h in parse_genius_search(&payload) {
            if !all_hits
                .iter()
                .any(|o| (h.id != 0 && o.id == h.id) || o.url == h.url)
            {
                all_hits.push(h);
            }
        }
        if !rank_genius_hits(&all_hits, title, artist).is_empty() {
            break;
        }
    }

    let ranked = rank_genius_hits(&all_hits, title, artist);
    if ranked.is_empty() {
        return Err(SourceOutcome::NotFound);
    }

    for hit in ranked.into_iter().take(MAX_CANDIDATES_TO_TRY) {
        let page_url = genius_song_url(base, &hit);
        let html = fetch_html(http, &page_url).await?;
        if let Some(lyrics) = parse_genius_song_page(&html) {
            let public_url = if !hit.url.is_empty() && base == GENIUS_DEFAULT_BASE {
                hit.url
            } else {
                page_url
            };
            return Ok(FoundLyrics {
                lyrics,
                source: Source::Genius,
                source_url: public_url,
                matched_title: Some(hit.title),
                matched_artist: (!hit.artist.is_empty()).then_some(hit.artist),
            });
        }
    }

    Err(SourceOutcome::NotFound)
}

// ---------------------------------------------------------------- together

/// Find a song's lyrics on Shironet or Genius without AI.
/// Returns `{"lyrics", "source_url", "source_name", "matched_title", "matched_artist"}`.
pub async fn find_lyrics(title: &str, artist: &str) -> Result<Map<String, Value>, GeminiError> {
    find_lyrics_with_bases(title, artist, &shironet_base(), &genius_base()).await
}

async fn find_lyrics_with_bases(
    title: &str,
    artist: &str,
    shironet_url: &str,
    genius_url: &str,
) -> Result<Map<String, Value>, GeminiError> {
    let (title, artist) = (py::strip(title), py::strip(artist));
    if title.is_empty() || artist.is_empty() {
        return Err(GeminiError(
            "יש למלא גם שם שיר וגם שם אמן כדי לחפש מילים.".into(),
        ));
    }

    let http = build_http_client();
    let order = if has_hebrew(title) || has_hebrew(artist) {
        [Source::Shironet, Source::Genius]
    } else {
        [Source::Genius, Source::Shironet]
    };

    let mut outcomes: Vec<(Source, SourceOutcome)> = Vec::new();
    for source in order {
        let res = match source {
            Source::Shironet => search_shironet(&http, shironet_url, title, artist).await,
            Source::Genius => search_genius(&http, genius_url, title, artist).await,
        };
        match res {
            Ok(found) => {
                log::info(&format!(
                    "find_lyrics: {:?} by {:?} -> {} ({})",
                    title,
                    artist,
                    found.source.label_he(),
                    found.source_url
                ));
                let mut out = Map::new();
                out.insert("lyrics".into(), json!(found.lyrics));
                out.insert("source_url".into(), json!(found.source_url));
                out.insert("source_name".into(), json!(found.source.label_he()));
                if let Some(t) = found.matched_title {
                    out.insert("matched_title".into(), json!(t));
                }
                if let Some(a) = found.matched_artist {
                    out.insert("matched_artist".into(), json!(a));
                }
                return Ok(out);
            }
            Err(outcome) => outcomes.push((source, outcome)),
        }
    }

    log::info(&format!(
        "find_lyrics: {:?} by {:?} -> not found ({:?})",
        title, artist, outcomes
    ));

    let blocked: Vec<&str> = outcomes
        .iter()
        .filter(|(_, o)| *o == SourceOutcome::Blocked)
        .map(|(s, _)| s.label_he())
        .collect();

    let message = match blocked.as_slice() {
        [_, _] => "שירונט ו-Genius חסמו את הבקשה האוטומטית (הגנת בוטים). אפשר לפתוח את האתר בדפדפן ולהדביק את המילים ידנית.".into(),
        [only] => {
            let other = outcomes
                .iter()
                .find(|(s, _)| s.label_he() != *only)
                .map(|(s, _)| s.label_he())
                .unwrap_or("האתר השני");
            format!(
                "לא נמצאו מילים ב-{}, ו-{} חסם את הבקשה האוטומטית (הגנת בוטים). בדוק את שם השיר והאמן, או הדבק את המילים ידנית.",
                other, only
            )
        }
        _ => "לא נמצאו מילים לשיר הזה בשירונט או ב-Genius. בדוק את שם השיר והאמן, או הדבק את המילים ידנית.".into(),
    };
    Err(GeminiError(message))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_matching_handles_niqqud_quotes_and_suffixes() {
        assert_eq!(name_score("ארצנו הקטנטונת", "אַרְצֵנוּ הַקְּטַנְטוֹנֶת"), 100);
        assert_eq!(name_score("להקת הנח\"ל", "להקת הנחל"), 100);
        assert_eq!(name_score("Don't Stop Me Now", "Dont Stop Me Now"), 100);
        assert!(name_score("Yesterday", "Yesterday (Remastered 2009)") >= 90);
        assert!(name_score("גלי עטרי", "חלב ודבש וגלי עטרי") >= 70);
        assert_eq!(name_score("Yesterday", "Bohemian Rhapsody"), 0);
    }

    #[test]
    fn shironet_search_parses_songs_and_adjacent_artists() {
        let html = r#"
            <table>
              <tr><td>
                <a href="/artist?type=lyrics&amp;lang=1&amp;prfid=953&amp;wrkid=3891" class="search_link_name_big"><b>הללויה</b></a>
                -
                <a href="/artist?prfid=953&amp;lang=1" class="search_link_name_small">גלי עטרי וחלב ודבש</a>
                <a href="/artist?type=lyrics&amp;lang=1&amp;prfid=953&amp;wrkid=3891&amp;play=true">נגן</a>
              </td></tr>
              <tr><td>
                <a href="/artist?type=lyrics&amp;lang=1&amp;prfid=200&amp;wrkid=555" class="search_link_name_big">הללויה</a>
                -
                <a href="/artist?prfid=200&amp;lang=1" class="search_link_name_small">זמר אחר</a>
              </td></tr>
            </table>
        "#;
        let hits = parse_shironet_search(html);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].title, "הללויה");
        assert_eq!(hits[0].artist.as_deref(), Some("גלי עטרי וחלב ודבש"));
        assert_eq!(hits[0].prfid, "953");
        assert_eq!(hits[0].wrkid, "3891");

        let ranked = rank_shironet_hits(&hits, "הללויה", "גלי עטרי");
        assert_eq!(ranked[0].prfid, "953");
    }

    #[test]
    fn shironet_song_page_preserves_exact_lines_and_verses() {
        // Real Shironet puts \r\n before every <br>, and <br>\r\n<br> between verses!
        let html = concat!(
            "<html><head><title>מילים לשיר יוגה ופילאטיס - שני פלג - שירונט</title></head><body>",
            "<span itemprop=\"name\" class=\"artist_song_name_txt\"><h1 class=\"artist_song_name_txt\">יוגה ופילאטיס</h1></span>",
            "<a class=\"artist_singer_title\" href=\"/artist?prfid=6322&lang=1\">שני פלג</a>",
            "<span itemprop=\"Lyrics\" class=\"artist_lyrics_text\">אמא מקפידה לחיות נכון\r\n",
            "<br>מתרגלת יוגה ופילאטיס\r\n",
            "<br>ומודטת כל יום\r\n",
            "<br>\r\n",
            "<br>פזמון:\r\n",
            "<br>אבא&#39;לה עובד המון\r\n",
            "<br>המזכירה שלו קיבלה אותו</span>",
            "</body></html>"
        );
        let parsed = parse_shironet_song_page(html).expect("parsed");
        assert_eq!(parsed.title.as_deref(), Some("יוגה ופילאטיס"));
        assert_eq!(parsed.artist.as_deref(), Some("שני פלג"));
        assert_eq!(
            parsed.lyrics,
            "אמא מקפידה לחיות נכון\nמתרגלת יוגה ופילאטיס\nומודטת כל יום\n\nאבא'לה עובד המון\nהמזכירה שלו קיבלה אותו"
        );
    }

    #[test]
    fn genius_search_filters_translations_and_picks_canonical() {
        let payload = json!({
            "response": {
                "sections": [
                    {
                        "type": "song",
                        "hits": [
                            {
                                "type": "song",
                                "result": {
                                    "id": 1,
                                    "title": "Bohemian Rhapsody (English Translation)",
                                    "primary_artist": {"name": "Genius English Translations"},
                                    "artist_names": "Genius English Translations",
                                    "path": "/Genius-english-translations-bohemian-rhapsody-lyrics",
                                    "url": "https://genius.com/Genius-english-translations-bohemian-rhapsody-lyrics",
                                    "lyrics_state": "complete",
                                    "stats": {"pageviews": 99999999}
                                }
                            },
                            {
                                "type": "song",
                                "result": {
                                    "id": 2,
                                    "title": "Bohemian Rhapsody",
                                    "primary_artist": {"name": "Queen"},
                                    "artist_names": "Queen",
                                    "path": "/Queen-bohemian-rhapsody-lyrics",
                                    "url": "https://genius.com/Queen-bohemian-rhapsody-lyrics",
                                    "lyrics_state": "complete",
                                    "stats": {"pageviews": 11067562}
                                }
                            },
                            {
                                "type": "song",
                                "result": {
                                    "id": 3,
                                    "title": "Bohemian Rhapsody",
                                    "primary_artist": {"name": "Queen"},
                                    "artist_names": "Queen",
                                    "path": "/Queen-bohemian-rhapsody-live-lyrics",
                                    "url": "https://genius.com/Queen-bohemian-rhapsody-live-lyrics",
                                    "lyrics_state": "incomplete",
                                    "stats": {"pageviews": 500}
                                }
                            }
                        ]
                    }
                ]
            }
        });
        let hits = parse_genius_search(&payload);
        assert_eq!(hits.len(), 2); // incomplete filtered out
        let ranked = rank_genius_hits(&hits, "Bohemian Rhapsody", "Queen");
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].id, 2);
    }

    #[test]
    fn genius_song_page_strips_header_and_section_labels_verbatim() {
        let html = r#"
            <html><body>
              <div data-lyrics-container="true" class="Lyrics__Container-sc-123">
                <div data-exclude-from-selection="true" class="LyricsHeader__Container-sc-456">
                  <div>516 Contributors</div>
                  <div>Translations</div>
                  <h2>Yesterday Lyrics</h2>
                </div>
                [Verse 1]<br/>
                <a href="/1"><span>Yesterday, all my troubles seemed so far away</span></a><br/>
                Now it looks as though they&#x27;re here to stay<br/>
                Oh, I believe in yesterday<br/>
              </div>
              <div data-lyrics-container="true"></div>
              <div data-lyrics-container="true">
                [Verse 2]<br/>
                Suddenly, I&#39;m not half the man I used to be<br/>
                There&#x27;s a shadow hanging over me
              </div>
            </body></html>
        "#;
        let lyrics = parse_genius_song_page(html).expect("lyrics");
        assert_eq!(
            lyrics,
            "Yesterday, all my troubles seemed so far away\nNow it looks as though they're here to stay\nOh, I believe in yesterday\n\nSuddenly, I'm not half the man I used to be\nThere's a shadow hanging over me"
        );
    }

    #[test]
    fn genius_preloaded_state_fallback() {
        let html = r#"
            <script>
            window.__PRELOADED_STATE__ = JSON.parse('{\"songPage\":{\"lyricsData\":{\"body\":{\"html\":\"<p>[Intro]<br>Line one<br>Line two</p><p>Verse two line</p>\"}}}}');
            </script>
        "#;
        let lyrics = parse_genius_song_page(html).expect("preloaded lyrics");
        assert_eq!(lyrics, "Line one\nLine two\n\nVerse two line");
    }

    #[test]
    fn section_headers_do_not_drop_real_lyrics() {
        assert!(is_section_header("[Chorus]"));
        assert!(is_section_header("[Verse 1: Paul McCartney]"));
        assert!(is_section_header("פזמון:"));
        assert!(is_section_header("בית א':"));
        assert!(is_section_header("(פזמון)"));
        // Real sung lines must NEVER be dropped
        assert!(!is_section_header("פזמון חוזר של אהבה"));
        assert!(!is_section_header("בית קטן בערבה"));
        assert!(!is_section_header("Verse by verse we sing"));
    }

    #[tokio::test]
    async fn end_to_end_shironet_and_genius_and_fallback() {
        use axum::{http::StatusCode, routing::get, Router};

        let shironet_app = Router::new()
            .route(
                "/search",
                get(|| async {
                    r#"<html><body>
                        <a href="/artist?type=lyrics&amp;lang=1&amp;prfid=10&amp;wrkid=20" class="search_link_name_big">ארצנו הקטנטונת</a>
                        -
                        <a href="/artist?prfid=10&amp;lang=1" class="search_link_name_small">נעמי שמר</a>
                    </body></html>"#
                }),
            )
            .route("/searchSongs", get(|| async { "<html><body></body></html>" }))
            .route(
                "/artist",
                get(|| async {
                    "<html><body>\
                    <h1 class=\"artist_song_name_txt\">ארצנו הקטנטונת</h1>\
                    <a class=\"artist_singer_title\" href=\"/artist?prfid=10\">נעמי שמר</a>\
                    <span itemprop=\"Lyrics\" class=\"artist_lyrics_text\">ארצנו הקטנטונת\r\n<br>ארצנו היפה\r\n<br>\r\n<br>בית שני</span>\
                    </body></html>"
                }),
            );

        let genius_app = Router::new()
            .route(
                "/api/search/multi",
                get(|| async {
                    axum::Json(json!({
                        "response": {
                            "sections": [{
                                "type": "song",
                                "hits": [{
                                    "type": "song",
                                    "result": {
                                        "id": 42,
                                        "title": "Yesterday",
                                        "primary_artist": {"name": "The Beatles"},
                                        "artist_names": "The Beatles",
                                        "path": "/The-beatles-yesterday-lyrics",
                                        "url": "https://genius.com/The-beatles-yesterday-lyrics",
                                        "lyrics_state": "complete",
                                        "stats": {"pageviews": 500000}
                                    }
                                }]
                            }]
                        }
                    }))
                }),
            )
            .route(
                "/The-beatles-yesterday-lyrics",
                get(|| async {
                    r#"<html><body>
                        <div data-lyrics-container="true">
                          <div data-exclude-from-selection="true">100 Contributors</div>
                          [Verse 1]<br/>Yesterday<br/>All my troubles seemed so far away
                        </div>
                    </body></html>"#
                }),
            );

        let blocked_app = Router::new().fallback(|| async {
            (
                StatusCode::FORBIDDEN,
                "<html><body>Radware Block Page</body></html>",
            )
        });

        let s_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let s_base = format!("http://{}", s_listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(s_listener, shironet_app).await.unwrap() });

        let g_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let g_base = format!("http://{}", g_listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(g_listener, genius_app).await.unwrap() });

        let b_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let b_base = format!("http://{}", b_listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(b_listener, blocked_app).await.unwrap() });

        // Hebrew -> Shironet
        let he = find_lyrics_with_bases("ארצנו הקטנטונת", "נעמי שמר", &s_base, &g_base)
            .await
            .unwrap();
        assert_eq!(he["source_name"], "שירונט");
        assert_eq!(he["lyrics"], "ארצנו הקטנטונת\nארצנו היפה\n\nבית שני");
        assert_eq!(he["matched_title"], "ארצנו הקטנטונת");
        assert_eq!(he["matched_artist"], "נעמי שמר");

        // English -> Genius
        let en = find_lyrics_with_bases("Yesterday", "The Beatles", &s_base, &g_base)
            .await
            .unwrap();
        assert_eq!(en["source_name"], "Genius");
        assert_eq!(
            en["lyrics"],
            "Yesterday\nAll my troubles seemed so far away"
        );

        // Fallback when primary source is blocked
        let fallback = find_lyrics_with_bases("Yesterday", "The Beatles", &s_base, &b_base)
            .await
            .unwrap_err();
        assert!(fallback.0.contains("Genius"));
        assert!(fallback.0.contains("שירונט"));

        // Both blocked -> clear Hebrew bot-block message
        let both_blocked = find_lyrics_with_bases("Yesterday", "The Beatles", &b_base, &b_base)
            .await
            .unwrap_err();
        assert!(both_blocked.0.contains("הגנת בוטים"));
    }
}
