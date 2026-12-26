//! Find a version of a song on YouTube with plain rules (no AI, so it costs nothing): the YouTube Data API searches,
//! and the results are filtered by their names and the most viewed one wins.
//! Two kinds: a karaoke version (the music without the lead vocals) and the original recording with the singer (which
//! the studio times the words from, and can remove the voice from).
//!
//!   1. search.list (100 quota units each, of 10,000 a day free) with "karaoke" (plus "קריוקי" for Hebrew songs), or
//!      with the artist and title for the singer's version. When the day's quota is used up the same queries go through
//!      yt-dlp's own search (no quota, no key) with the same details and the same rules after it.
//!   2. videos.list (1 unit) adds each result's length and view count.
//!   3. `rank` keeps the results whose name fits the kind (see there) and orders them by views.

use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::gemini::GeminiError;
use crate::log;
use crate::py;
use crate::youtube::MAX_DURATION_SECONDS;

/// Env var holding the YouTube Data API key (first one set wins)
pub const API_KEY_VARS: [&str; 1] = ["YOUTUBE_API_KEY"];

/// Results asked for per search query (search.list allows up to 50)
const RESULTS_PER_QUERY: u32 = 15;
const TIMEOUT_SECONDS: u64 = 20;
/// Other suitable results shown to the user besides the pick
const MAX_ALTERNATIVES: usize = 3;

const QUOTA_MESSAGE: &str = "נגמרה המכסה היומית של YouTube Data API. נסה שוב מחר.";
const BAD_KEY_MESSAGE: &str = "מפתח ה-API של YouTube לא תקין. בדוק את הערך ב-.env.";

pub fn api_key() -> Result<String, GeminiError> {
    crate::config::api_key(&API_KEY_VARS).ok_or_else(|| {
        GeminiError(format!(
            "לא נמצא מפתח API של YouTube Data API. הוסף את {} לקובץ .env והפעל מחדש את האפליקציה.",
            API_KEY_VARS[0]
        ))
    })
}

/// Is this search error one that every other search would hit too (a bad key), so a batch should stop? (No quota left is
/// not one: the search goes on through yt-dlp, see `gather`.)
pub fn is_fatal(error: &GeminiError) -> bool {
    error.0 == BAD_KEY_MESSAGE
}

/// When (Unix seconds) the API last said its daily quota was used up; 0 = not seen. While it is recent, searches go
/// straight to yt-dlp instead of asking the API again (the quota comes back at midnight Pacific time).
static QUOTA_OUT_AT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
const QUOTA_RETRY_SECONDS: u64 = 3600;

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn quota_recently_out() -> bool {
    let at = QUOTA_OUT_AT.load(std::sync::atomic::Ordering::Relaxed);
    at != 0 && unix_now().saturating_sub(at) < QUOTA_RETRY_SECONDS
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Candidate {
    pub video_id: String,
    pub title: String,
    pub channel: String,
    pub duration: Option<u64>,
    pub views: Option<u64>,
}

impl Candidate {
    pub fn url(&self) -> String {
        format!("https://www.youtube.com/watch?v={}", self.video_id)
    }

    pub fn to_json(&self) -> Value {
        json!({
            "video_id": self.video_id,
            "url": self.url(),
            "title": self.title,
            "channel": self.channel,
            "duration": self.duration,
            "views": self.views,
        })
    }
}

fn has_hebrew(s: &str) -> bool {
    s.chars().any(|c| ('\u{0590}'..='\u{05FF}').contains(&c))
}

/// Which recording is wanted
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    /// The music without the lead vocals
    Karaoke,
    /// The original recording, with the singer
    Singer,
}

/// The search queries for a karaoke version of a song: in English, and also in Hebrew for a Hebrew song.
pub fn search_queries(title: &str, artist: &str) -> Vec<String> {
    let mut queries = vec![format!("{} {} karaoke", artist, title)];
    if has_hebrew(title) || has_hebrew(artist) {
        queries.insert(0, format!("{} {} קריוקי", title, artist));
    }
    queries
}

/// The search queries for the original singer's music video of a song (no "karaoke" in them).
pub fn singer_queries(title: &str, artist: &str) -> Vec<String> {
    let mut queries = vec![
        format!("{} {}", artist, title),
        format!("{} {} official music video", artist, title),
    ];
    if has_hebrew(title) || has_hebrew(artist) {
        queries.insert(0, format!("{} {}", title, artist));
    }
    queries
}

/// ISO 8601 duration as YouTube gives it ("PT1H2M3S", "P0D") in seconds.
pub fn parse_duration(iso: &str) -> Option<u64> {
    let rest = iso.strip_prefix('P')?;
    let (days, time) = match rest.split_once('T') {
        Some((d, t)) => (d, t),
        None => (rest, ""),
    };
    let mut total = 0u64;
    let mut number = String::new();
    let date_units: &[(char, u64)] = &[('W', 7 * 86400), ('D', 86400)];
    let time_units: &[(char, u64)] = &[('H', 3600), ('M', 60), ('S', 1)];
    for (part, units) in [(days, date_units), (time, time_units)] {
        for c in part.chars() {
            if c.is_ascii_digit() {
                number.push(c);
            } else {
                let (_, seconds) = units.iter().find(|(u, _)| *u == c)?;
                total += number.parse::<u64>().ok()? * seconds;
                number.clear();
            }
        }
        if !number.is_empty() {
            return None;
        }
    }
    Some(total)
}

// ---------------------------------------------------------------- the YouTube Data API

struct YouTube {
    http: reqwest::Client,
    key: String,
    base: String,
}

impl YouTube {
    fn new(key: String) -> YouTube {
        // YOUTUBE_API_BASE_URL points the app at a stand-in server for tests (like GOOGLE_GEMINI_BASE_URL)
        let base = std::env::var("YOUTUBE_API_BASE_URL")
            .ok()
            .filter(|b| !b.is_empty())
            .unwrap_or_else(|| "https://youtube.googleapis.com".into());
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(TIMEOUT_SECONDS))
            .build()
            .expect("HTTP client");
        YouTube {
            http,
            key,
            base: base.trim_end_matches('/').to_string(),
        }
    }

    /// GET an endpoint. The key goes in the x-goog-api-key header rather than ?key=, so it never shows up in a logged
    /// URL (and a proxy that injects keys replaces the header).
    async fn get(&self, endpoint: &str, params: &[(&str, &str)]) -> Result<Value, GeminiError> {
        let url = reqwest::Url::parse_with_params(
            &format!("{}/youtube/v3/{}", self.base, endpoint),
            params,
        )
        .map_err(|e| GeminiError(format!("כתובת YouTube API לא תקינה: {}", e)))?;
        let response = self
            .http
            .get(url)
            .header("x-goog-api-key", &self.key)
            .send()
            .await
            .map_err(|e| {
                GeminiError(format!(
                    "לא ניתן להתחבר ל-YouTube: {}",
                    e.to_string().replace(&self.key, "***")
                ))
            })?;
        let code = response.status().as_u16();
        let body: Value =
            serde_json::from_str(&response.text().await.unwrap_or_default()).unwrap_or(Value::Null);
        if (200..300).contains(&code) {
            return Ok(body);
        }
        let error = body.get("error");
        let message = error
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .replace(&self.key, "***");
        let reason = error
            .and_then(|e| e.get("errors"))
            .and_then(|e| e.get(0))
            .and_then(|e| e.get("reason"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let status = error
            .and_then(|e| e.get("status"))
            .and_then(Value::as_str)
            .unwrap_or("");
        log::warn(&format!(
            "karaoke search: YouTube API {} answered {} {} {}: {}",
            endpoint, code, status, reason, message
        ));
        Err(GeminiError(api_error_message(
            code, reason, status, &message,
        )))
    }

    async fn search(&self, query: &str) -> Result<Vec<Candidate>, GeminiError> {
        let max = RESULTS_PER_QUERY.to_string();
        let body = self
            .get(
                "search",
                &[
                    ("part", "snippet"),
                    ("type", "video"),
                    ("maxResults", &max),
                    ("q", query),
                ],
            )
            .await?;
        let items = body
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(items
            .iter()
            .filter_map(|item| {
                let id = item.get("id")?.get("videoId")?.as_str()?.to_string();
                let s = item.get("snippet")?;
                let text = |k: &str| s.get(k).and_then(Value::as_str).unwrap_or("").to_string();
                // Upcoming and live broadcasts can't be downloaded as a song
                if !matches!(
                    s.get("liveBroadcastContent").and_then(Value::as_str),
                    None | Some("none")
                ) {
                    return None;
                }
                Some(Candidate {
                    video_id: id,
                    title: html_unescape(&text("title")),
                    channel: html_unescape(&text("channelTitle")),
                    duration: None,
                    views: None,
                })
            })
            .collect())
    }

    /// Fill in each video's length and view count (one request for up to 50 videos).
    async fn add_details(&self, candidates: &mut [Candidate]) -> Result<(), GeminiError> {
        for chunk in candidates.chunks_mut(50) {
            let ids = chunk
                .iter()
                .map(|c| c.video_id.as_str())
                .collect::<Vec<_>>()
                .join(",");
            let body = self
                .get(
                    "videos",
                    &[("part", "contentDetails,statistics"), ("id", &ids)],
                )
                .await?;
            for item in body
                .get("items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
            {
                let Some(id) = item.get("id").and_then(Value::as_str) else {
                    continue;
                };
                if let Some(c) = chunk.iter_mut().find(|c| c.video_id == id) {
                    c.duration = item
                        .get("contentDetails")
                        .and_then(|d| d.get("duration"))
                        .and_then(Value::as_str)
                        .and_then(parse_duration);
                    c.views = item
                        .get("statistics")
                        .and_then(|s| s.get("viewCount"))
                        .and_then(Value::as_str)
                        .and_then(|v| v.parse().ok());
                }
            }
        }
        Ok(())
    }
}

/// The message for an error answer of the YouTube API. Everything that means "no more requests for now" (the daily quota, a
/// rate limit, HTTP 429, Google's RESOURCE_EXHAUSTED) is the quota message, which `gather` answers by searching through yt-dlp.
fn api_error_message(code: u16, reason: &str, status: &str, message: &str) -> String {
    let out_of_quota = code == 429
        || status == "RESOURCE_EXHAUSTED"
        || matches!(
            reason,
            "quotaExceeded" | "dailyLimitExceeded" | "rateLimitExceeded" | "userRateLimitExceeded"
        )
        || message.to_lowercase().contains("quota");
    if out_of_quota {
        QUOTA_MESSAGE.into()
    } else if reason == "accessNotConfigured" {
        "YouTube Data API לא מופעל בפרויקט של המפתח. הפעל אותו ב-Google Cloud Console.".into()
    } else if matches!(code, 400 | 401 | 403) && message.to_lowercase().contains("api key") {
        BAD_KEY_MESSAGE.into()
    } else {
        format!("שגיאה מ-YouTube ({}): {}", code, message)
    }
}

/// search.list titles come HTML-escaped ("Rock &amp; Roll", "&#39;")
fn html_unescape(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// Step 1 and 2: the results of all queries, without duplicates, with their details.
async fn search_candidates(
    youtube: &YouTube,
    queries: &[String],
) -> Result<Vec<Candidate>, GeminiError> {
    let results = futures_util::future::join_all(queries.iter().map(|q| youtube.search(q))).await;
    let mut candidates: Vec<Candidate> = Vec::new();
    for result in results {
        for c in result? {
            if !candidates.iter().any(|o| o.video_id == c.video_id) {
                candidates.push(c);
            }
        }
    }
    youtube.add_details(&mut candidates).await?;
    // Videos that are gone, or too long to be one song (the download would refuse them anyway)
    candidates.retain(|c| {
        c.duration
            .is_some_and(|d| d > 0 && d <= MAX_DURATION_SECONDS)
    });
    Ok(candidates)
}

/// The same results through yt-dlp's search, which costs no quota: less tidy than the API's, but the length, views and
/// channel are all there.
async fn search_candidates_ytdlp(queries: &[String]) -> Result<Vec<Candidate>, GeminiError> {
    // One after the other (a few at once make YouTube refuse more often); a query that fails only matters when all do
    let mut results = Vec::new();
    for q in queries {
        results.push(crate::youtube::search(q, RESULTS_PER_QUERY as usize).await);
    }
    if results.iter().all(Result::is_err) {
        if let Some(Err(e)) = results.into_iter().next() {
            return Err(GeminiError(e.0));
        }
        return Ok(Vec::new());
    }
    let mut candidates: Vec<Candidate> = Vec::new();
    for item in results.into_iter().flatten().flatten() {
        let text = |k: &str| {
            item.get(k)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let id = text("id");
        // Live and upcoming broadcasts can't be downloaded as a song
        if id.is_empty()
            || matches!(text("live_status").as_str(), "is_live" | "is_upcoming")
            || candidates.iter().any(|o| o.video_id == id)
        {
            continue;
        }
        candidates.push(Candidate {
            video_id: id,
            title: text("title"),
            channel: text("channel"),
            duration: item
                .get("duration")
                .and_then(Value::as_f64)
                .map(|d| d as u64),
            views: item.get("view_count").and_then(Value::as_u64),
        });
    }
    candidates.retain(|c| {
        c.duration
            .is_some_and(|d| d > 0 && d <= MAX_DURATION_SECONDS)
    });
    Ok(candidates)
}

/// The search results for the queries: from the YouTube Data API, or through yt-dlp when the API's daily quota is used up.
/// Returns them with `(candidates, used_ytdlp, quota_fallback)`.
async fn gather(queries: &[String]) -> Result<(Vec<Candidate>, bool, bool), GeminiError> {
    let mut quota_fallback = quota_recently_out();
    if !quota_fallback {
        let youtube = YouTube::new(api_key()?);
        match search_candidates(&youtube, queries).await {
            Err(e) if e.0 == QUOTA_MESSAGE => {
                log::warn(
                    "karaoke search: the YouTube API quota is used up, searching through yt-dlp",
                );
                QUOTA_OUT_AT.store(unix_now(), std::sync::atomic::Ordering::Relaxed);
                quota_fallback = true;
            }
            other => return other.map(|c| (c, false, false)),
        }
    }
    search_candidates_ytdlp(queries)
        .await
        .map(|c| (c, true, quota_fallback))
}

// ---------------------------------------------------------------- step 3: the rules

/// Hebrew cantillation marks and vowel points (niqqud); Rust counts them as letters
fn is_niqqud(c: char) -> bool {
    ('\u{0591}'..='\u{05C7}').contains(&c)
}

/// A name in lowercase letters and digits only (no spaces, punctuation or Hebrew niqqud), for "contains" checks.
pub(crate) fn compact(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric() && !is_niqqud(*c))
        .flat_map(char::to_lowercase)
        .collect()
}

/// The words of a name, lowercase, without niqqud.
fn words(s: &str) -> Vec<String> {
    let s: String = s.chars().filter(|c| !is_niqqud(*c)).collect();
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Spellings of "karaoke" (English, with accents, and Hebrew) in a video's name
const KARAOKE_WORDS: &[&str] = &["karaok", "קריוקי", "קראוקי", "קריאוקי", "קריוקה"];

fn mentions_karaoke(name: &str) -> bool {
    let name = name.to_lowercase();
    KARAOKE_WORDS.iter().any(|k| name.contains(k))
}

/// Words that make a result a different kind of recording than the one wanted (a cover, a live show, a lesson...). A
/// word of the song's own title or artist, or of the user's request, doesn't count ("Live and Let Die").
const UNWANTED_WORDS: &[&str] = &[
    "cover",
    "live",
    "remix",
    "medley",
    "lesson",
    "tutorial",
    "reaction",
    "piano",
    "guitar",
    "acoustic",
    "nightcore",
    "sped",
    "slowed",
    "8d",
    "קאבר",
    "הופעה",
    "רמיקס",
    "מחרוזת",
    "שיעור",
    "פסנתר",
    "גיטרה",
    "אקוסטי",
    "אקוסטית",
    "בהופעה",
    "בלייב",
    "ריאקשן",
    "מדריך",
    "לייב",
    "קאוור",
];
/// More unwanted words for the singer's version: it must not be a karaoke or instrumental version
const NOT_THE_SINGER_WORDS: &[&str] = &[
    "instrumental",
    "backing",
    "minus",
    "אינסטרומנטלי",
    "פלייבק",
    "מינוס",
];

/// The results fitting `kind`, best first: the name has the song's title in it, for a karaoke version also "karaoke"
/// (and for the singer's version not), and no word of an unwanted kind of recording (a cover, a live show...); then
/// the words of the user's `request` found in the name come first, for the singer's version also the artist's name
/// in the name or the channel, and among those the most viewed.
pub fn rank(
    kind: Kind,
    title: &str,
    artist: &str,
    request: &str,
    candidates: &[Candidate],
) -> Vec<Candidate> {
    let wanted_title = compact(title);
    let wanted_artist = compact(artist);
    let request_words: Vec<String> = words(request);
    // Words that appear in the song's own title or artist, or in the request, are fine in a name
    let allowed: Vec<String> = [words(title), words(artist), request_words.clone()].concat();
    let unwanted = |word: &String| {
        !allowed.contains(word)
            && (UNWANTED_WORDS.contains(&word.as_str())
                || (kind == Kind::Singer && NOT_THE_SINGER_WORDS.contains(&word.as_str())))
    };

    let mut fitting: Vec<(bool, bool, u64, &Candidate)> = candidates
        .iter()
        .filter(|c| {
            let name = compact(&c.title);
            (wanted_title.is_empty() || name.contains(&wanted_title))
                && match kind {
                    Kind::Karaoke => mentions_karaoke(&c.title),
                    Kind::Singer => !mentions_karaoke(&c.title),
                }
                && !words(&c.title).iter().any(unwanted)
        })
        .map(|c| {
            let name = compact(&c.title);
            let in_request =
                !request_words.is_empty() && request_words.iter().all(|w| name.contains(w));
            let by_artist = kind == Kind::Singer
                && !wanted_artist.is_empty()
                && (name.contains(&wanted_artist) || compact(&c.channel).contains(&wanted_artist));
            (in_request, by_artist, c.views.unwrap_or(0), c)
        })
        .collect();
    // The sort is stable, so equal views keep YouTube's relevance order
    fitting.sort_by_key(|f| std::cmp::Reverse((f.0, f.1, f.2)));
    fitting.into_iter().map(|(_, _, _, c)| c.clone()).collect()
}

// ---------------------------------------------------------------- together

/// Find a karaoke version of a song on YouTube. `request` is the user's optional special request (e.g. "acoustic").
/// Returns {"video": {...}, "alternatives": [...], "reason", "search_queries", "candidate_count"}.
pub async fn find_karaoke(
    title: &str,
    artist: &str,
    request: &str,
) -> Result<Map<String, Value>, GeminiError> {
    find(Kind::Karaoke, title, artist, request).await
}

/// Find the original recording (with the singer) of a song on YouTube; the same result as `find_karaoke`.
pub async fn find_singer(
    title: &str,
    artist: &str,
    request: &str,
) -> Result<Map<String, Value>, GeminiError> {
    find(Kind::Singer, title, artist, request).await
}

struct SearchOutcome {
    queries: Vec<String>,
    candidates: Vec<Candidate>,
    ranked: Vec<Candidate>,
    by_ytdlp: bool,
}

fn build_queries(kind: Kind, title: &str, artist: &str, request: &str) -> Vec<String> {
    let mut queries = match kind {
        Kind::Karaoke => search_queries(title, artist),
        Kind::Singer => singer_queries(title, artist),
    };
    if !request.is_empty() {
        // A special request ("acoustic", "female key"...) is tried first so we honor it in a single query when possible
        let req_query = match kind {
            Kind::Karaoke if has_hebrew(title) || has_hebrew(artist) => {
                format!("{} {} קריוקי {}", title, artist, request)
            }
            Kind::Karaoke => format!("{} {} karaoke {}", artist, title, request),
            Kind::Singer if has_hebrew(title) || has_hebrew(artist) => {
                format!("{} {} {}", title, artist, request)
            }
            Kind::Singer => format!("{} {} {}", artist, title, request),
        };
        queries.insert(0, req_query);
    }
    queries
}

/// Shared YouTube search + ranking + telemetry pipeline used by both Studio (`find`) and the AI agent (`find_candidates`).
/// Runs the primary query first and only fires fallback queries if `rank()` returns 0 matches.
async fn search_ranked(
    kind: Kind,
    title: &str,
    artist: &str,
    request: &str,
    require_ranked_match: bool,
) -> Result<SearchOutcome, GeminiError> {
    let (title, artist, request) = (py::strip(title), py::strip(artist), py::strip(request));
    let what = match kind {
        Kind::Karaoke => "גרסת קריוקי",
        Kind::Singer => "הקלטה עם זמר",
    };
    if title.is_empty() || artist.is_empty() {
        return Err(GeminiError(format!(
            "יש למלא גם שם שיר וגם שם אמן כדי לחפש {}.",
            what
        )));
    }
    let all_queries = build_queries(kind, title, artist, request);
    let started = std::time::Instant::now();
    let action = match kind {
        Kind::Karaoke => "search_karaoke",
        Kind::Singer => "search_singer",
    };
    let record = |used_ytdlp_fallback: bool,
                  quota_fallback: bool,
                  candidate_count: usize,
                  error_message: Option<String>| {
        crate::telemetry::record_youtube_search(&crate::telemetry::YoutubeSearchReport {
            action,
            title: title.to_string(),
            artist: artist.to_string(),
            used_ytdlp_fallback,
            quota_fallback,
            candidate_count,
            latency_ms: started.elapsed().as_millis() as u64,
            error_message,
        });
    };

    let mut executed_queries = Vec::new();
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut ranked: Vec<Candidate> = Vec::new();
    let mut by_ytdlp = false;
    let mut quota_fallback = false;

    for (idx, query) in all_queries.iter().enumerate() {
        executed_queries.push(query.clone());
        match gather(std::slice::from_ref(query)).await {
            Ok((batch, used_ytdlp, used_quota_fallback)) => {
                by_ytdlp |= used_ytdlp;
                quota_fallback |= used_quota_fallback;
                for c in batch {
                    if !candidates.iter().any(|o| o.video_id == c.video_id) {
                        candidates.push(c);
                    }
                }
                ranked = rank(kind, title, artist, request, &candidates);
                if !ranked.is_empty() {
                    break;
                }
            }
            Err(e) => {
                if idx == 0 || is_fatal(&e) {
                    let fallback = quota_recently_out();
                    record(fallback, fallback, 0, Some(e.0.clone()));
                    return Err(e);
                }
                log::warn(&format!(
                    "karaoke search: fallback query {:?} failed: {}",
                    query, e.0
                ));
            }
        }
    }

    log::info(&format!(
        "find {:?}: {:?} by {:?}: {} results ({} ranked) for {:?}",
        kind,
        title,
        artist,
        candidates.len(),
        ranked.len(),
        executed_queries
    ));
    if candidates.is_empty() {
        if require_ranked_match {
            let msg = "החיפוש ביוטיוב לא מצא תוצאות. בדוק את שם השיר והאמן.".to_string();
            record(by_ytdlp, quota_fallback, 0, Some(msg.clone()));
            return Err(GeminiError(msg));
        }
        record(by_ytdlp, quota_fallback, 0, None);
        return Ok(SearchOutcome {
            queries: executed_queries,
            candidates,
            ranked: Vec::new(),
            by_ytdlp,
        });
    }

    if require_ranked_match && ranked.is_empty() {
        let msg = format!(
            "לא נמצאה ביוטיוב {} של השיר הזה ({} תוצאות נבדקו). אפשר להדביק קישור בעצמך.",
            what,
            candidates.len()
        );
        record(
            by_ytdlp,
            quota_fallback,
            candidates.len(),
            Some(msg.clone()),
        );
        return Err(GeminiError(msg));
    }

    record(
        by_ytdlp,
        quota_fallback,
        if ranked.is_empty() {
            candidates.len()
        } else {
            ranked.len()
        },
        None,
    );
    Ok(SearchOutcome {
        queries: executed_queries,
        candidates,
        ranked,
        by_ytdlp,
    })
}

/// Ranked candidate list for the AI preparation agent (returns up to `limit` candidates, preferring strict `rank`
/// matches and falling back to raw YouTube candidates if strict filtering removed everything).
pub async fn find_candidates(
    kind: Kind,
    title: &str,
    artist: &str,
    request: &str,
    limit: usize,
) -> Result<Vec<Candidate>, GeminiError> {
    let outcome = search_ranked(kind, title, artist, request, false).await?;
    let mut ranked = outcome.ranked;
    if ranked.len() < limit {
        for c in outcome.candidates {
            if !ranked.iter().any(|r| r.video_id == c.video_id) {
                ranked.push(c);
                if ranked.len() >= limit {
                    break;
                }
            }
        }
    }
    ranked.truncate(limit);
    Ok(ranked)
}

/// Custom free-form YouTube search used by the AI agent's `search_youtube` tool (honors YouTube API + yt-dlp fallback).
pub async fn search_custom(query: &str, limit: usize) -> Result<Vec<Candidate>, GeminiError> {
    let q = py::strip(query);
    if q.is_empty() {
        return Err(GeminiError("שאילתת חיפוש ריקה".into()));
    }
    let started = std::time::Instant::now();
    match gather(&[q.to_string()]).await {
        Ok((mut candidates, by_ytdlp, quota_fallback)) => {
            crate::telemetry::record_youtube_search(&crate::telemetry::YoutubeSearchReport {
                action: "search_custom",
                title: q.to_string(),
                artist: String::new(),
                used_ytdlp_fallback: by_ytdlp,
                quota_fallback,
                candidate_count: candidates.len(),
                latency_ms: started.elapsed().as_millis() as u64,
                error_message: None,
            });
            candidates.truncate(limit);
            Ok(candidates)
        }
        Err(e) => {
            let fallback = quota_recently_out();
            crate::telemetry::record_youtube_search(&crate::telemetry::YoutubeSearchReport {
                action: "search_custom",
                title: q.to_string(),
                artist: String::new(),
                used_ytdlp_fallback: fallback,
                quota_fallback: fallback,
                candidate_count: 0,
                latency_ms: started.elapsed().as_millis() as u64,
                error_message: Some(e.0.clone()),
            });
            Err(e)
        }
    }
}

async fn find(
    kind: Kind,
    title: &str,
    artist: &str,
    request: &str,
) -> Result<Map<String, Value>, GeminiError> {
    let outcome = search_ranked(kind, title, artist, request, true).await?;
    let chosen = &outcome.ranked[0];
    log::info(&format!(
        "find {:?}: picked {} {:?} ({} fitting)",
        kind,
        chosen.video_id,
        chosen.title,
        outcome.ranked.len()
    ));

    let mut reason = match kind {
        Kind::Karaoke => format!(
            "מבין {} תוצאות שמופיע בשמן \"קריוקי\", נבחרה זו עם הכי הרבה צפיות.",
            outcome.ranked.len()
        ),
        Kind::Singer => format!(
            "מבין {} תוצאות מתאימות, נבחרה זו עם הכי הרבה צפיות (קודם כל של האמן עצמו).",
            outcome.ranked.len()
        ),
    };
    if outcome.by_ytdlp {
        reason.push_str(" (מכסת ה-API של YouTube נגמרה להיום, אז החיפוש נעשה דרך yt-dlp.)");
    }
    let mut out = Map::new();
    out.insert("video".into(), chosen.to_json());
    out.insert(
        "alternatives".into(),
        Value::Array(
            outcome
                .ranked
                .iter()
                .skip(1)
                .take(MAX_ALTERNATIVES)
                .map(Candidate::to_json)
                .collect(),
        ),
    );
    out.insert("reason".into(), json!(reason));
    out.insert("search_queries".into(), json!(outcome.queries));
    out.insert("candidate_count".into(), json!(outcome.candidates.len()));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(parse_duration("PT3M5S"), Some(185));
        assert_eq!(parse_duration("PT1H2M3S"), Some(3723));
        assert_eq!(parse_duration("PT45S"), Some(45));
        assert_eq!(parse_duration("P0D"), Some(0));
        assert_eq!(parse_duration("P1DT1S"), Some(86401));
        assert_eq!(parse_duration("3M"), None);
        assert_eq!(parse_duration("PT3X"), None);
    }

    #[test]
    fn every_kind_of_out_of_quota_answer_is_the_quota_message() {
        assert_eq!(
            api_error_message(403, "quotaExceeded", "PERMISSION_DENIED", "x"),
            QUOTA_MESSAGE
        );
        assert_eq!(
            api_error_message(429, "", "RESOURCE_EXHAUSTED", "Resource has been exhausted"),
            QUOTA_MESSAGE
        );
        assert_eq!(api_error_message(429, "", "", ""), QUOTA_MESSAGE);
        assert_eq!(
            api_error_message(403, "rateLimitExceeded", "", "x"),
            QUOTA_MESSAGE
        );
        assert_eq!(
            api_error_message(
                403,
                "",
                "",
                "The request cannot be completed because you have exceeded your quota."
            ),
            QUOTA_MESSAGE
        );
        // Not quota
        assert_eq!(
            api_error_message(
                400,
                "badRequest",
                "",
                "API key not valid. Please pass a valid API key."
            ),
            BAD_KEY_MESSAGE
        );
        assert!(api_error_message(500, "", "", "boom").contains("500"));
    }

    #[test]
    fn queries_add_hebrew_for_hebrew_songs() {
        assert_eq!(
            search_queries("Yesterday", "The Beatles"),
            vec!["The Beatles Yesterday karaoke"]
        );
        assert_eq!(
            search_queries("ארצנו הקטנטונת", "נעמי שמר"),
            vec![
                "ארצנו הקטנטונת נעמי שמר קריוקי",
                "נעמי שמר ארצנו הקטנטונת karaoke"
            ]
        );
    }

    #[test]
    fn the_singer_search_is_for_the_original_recording() {
        assert_eq!(
            singer_queries("Yesterday", "The Beatles"),
            vec![
                "The Beatles Yesterday",
                "The Beatles Yesterday official music video"
            ]
        );
        assert!(singer_queries("Yesterday", "The Beatles")
            .iter()
            .all(|q| !q.to_lowercase().contains("karaoke")));
        assert_eq!(
            singer_queries("ארצנו הקטנטונת", "נעמי שמר")[0],
            "ארצנו הקטנטונת נעמי שמר"
        );
    }

    fn video(id: &str, title: &str, channel: &str, views: u64) -> Candidate {
        Candidate {
            video_id: id.into(),
            title: title.into(),
            channel: channel.into(),
            duration: Some(200),
            views: Some(views),
        }
    }

    fn ids(ranked: Vec<Candidate>) -> Vec<String> {
        ranked.into_iter().map(|c| c.video_id).collect()
    }

    #[test]
    fn karaoke_is_the_most_viewed_with_karaoke_in_the_name() {
        let candidates = vec![
            video(
                "official",
                "The Beatles - Yesterday (Official Video)",
                "The Beatles",
                900,
            ),
            video(
                "small",
                "Yesterday - The Beatles (Karaoke Version)",
                "Sing King",
                50,
            ),
            video("big", "Yesterday KARAOKE with lyrics", "Karaoke Hits", 700),
            video("other", "Hey Jude - Karaoke", "Sing King", 5000),
            video("piano", "Yesterday piano karaoke", "Pianist", 6000),
            video("cover", "Yesterday (cover) karaoke", "Someone", 6000),
        ];
        let ranked = rank(Kind::Karaoke, "Yesterday", "The Beatles", "", &candidates);
        assert_eq!(ids(ranked), vec!["big", "small"]);
    }

    #[test]
    fn hebrew_karaoke_names_and_niqqud() {
        let candidates = vec![
            video("a", "ארצנו הקטנטונת - קריוקי", "ערוץ", 10),
            video("b", "ארצנו הקטנטונת קראוקי", "ערוץ", 20),
            video("c", "ארצנו הקטנטונת", "ערוץ", 99),
        ];
        assert_eq!(
            ids(rank(
                Kind::Karaoke,
                "אַרְצֵנוּ הַקְּטַנְטוֹנֶת",
                "נעמי שמר",
                "",
                &candidates
            )),
            vec!["b", "a"]
        );
    }

    #[test]
    fn words_of_the_song_and_the_request_are_not_unwanted() {
        let candidates = vec![
            video("a", "Live and Let Die karaoke", "K", 5),
            video("b", "Live and Let Die acoustic karaoke", "K", 9),
            video("c", "Live and Let Die karaoke", "K", 7),
        ];
        assert_eq!(
            ids(rank(
                Kind::Karaoke,
                "Live and Let Die",
                "Wings",
                "",
                &candidates
            )),
            vec!["c", "a"]
        );
        // "acoustic" is asked for: it is allowed, and results with it come first
        assert_eq!(
            ids(rank(
                Kind::Karaoke,
                "Live and Let Die",
                "Wings",
                "acoustic",
                &candidates
            )),
            vec!["b", "c", "a"]
        );
    }

    #[test]
    fn the_singer_is_the_artists_own_most_viewed_non_karaoke_video() {
        let candidates = vec![
            video(
                "karaoke",
                "Yesterday - The Beatles Karaoke",
                "Sing King",
                9000,
            ),
            video("instrumental", "Yesterday instrumental", "X", 9000),
            video("cover", "Yesterday - Beatles cover", "Y", 9000),
            video("copy", "Yesterday (lyrics)", "Random", 3000),
            video("topic", "Yesterday", "The Beatles - Topic", 1000),
            video(
                "official",
                "The Beatles - Yesterday (Remastered)",
                "The Beatles",
                2000,
            ),
            video(
                "live",
                "Yesterday (live at the Apollo)",
                "The Beatles",
                9000,
            ),
        ];
        assert_eq!(
            ids(rank(
                Kind::Singer,
                "Yesterday",
                "The Beatles",
                "",
                &candidates
            )),
            vec!["official", "topic", "copy"]
        );
    }

    #[tokio::test]
    async fn hebrew_search_uses_single_query_unless_rank_returns_zero_matches() {
        let _env_guard = crate::TEST_ENV_LOCK.lock().await;
        use axum::{extract::Query, routing::get, Router};
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};

        let queries_seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let q_clone = queries_seen.clone();
        let app = Router::new()
            .route(
                "/youtube/v3/search",
                get(move |Query(params): Query<HashMap<String, String>>| {
                    let q_clone = q_clone.clone();
                    async move {
                        let q = params.get("q").cloned().unwrap_or_default();
                        q_clone.lock().unwrap().push(q.clone());
                        // For "שיר ראשון", return a valid ranked match on the primary query.
                        // For "שיר נפילה", return only an unwanted live video on query 1 and a valid match on query 2.
                        let items = if q.contains("שיר ראשון") {
                            json!([{
                                "id": {"videoId": "vid11111111"},
                                "snippet": {
                                    "title": "שיר ראשון - זמר",
                                    "channelTitle": "זמר",
                                    "liveBroadcastContent": "none"
                                }
                            }])
                        } else if q.starts_with("שיר נפילה") {
                            json!([{
                                "id": {"videoId": "live2222222"},
                                "snippet": {
                                    "title": "שיר נפילה לייב",
                                    "channelTitle": "אמן",
                                    "liveBroadcastContent": "none"
                                }
                            }])
                        } else {
                            json!([{
                                "id": {"videoId": "good3333333"},
                                "snippet": {
                                    "title": "שיר נפילה - אמן",
                                    "channelTitle": "אמן",
                                    "liveBroadcastContent": "none"
                                }
                            }])
                        };
                        json!({"items": items}).to_string()
                    }
                }),
            )
            .route(
                "/youtube/v3/videos",
                get(|Query(params): Query<HashMap<String, String>>| async move {
                    let ids = params.get("id").cloned().unwrap_or_default();
                    let items: Vec<Value> = ids
                        .split(',')
                        .filter(|s| !s.is_empty())
                        .map(|id| {
                            json!({
                                "id": id,
                                "contentDetails": {"duration": "PT3M15S"},
                                "statistics": {"viewCount": "50000"}
                            })
                        })
                        .collect();
                    json!({"items": items}).to_string()
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        std::env::set_var("YOUTUBE_API_KEY", "test-yt-key");
        std::env::set_var("YOUTUBE_API_BASE_URL", &base);
        QUOTA_OUT_AT.store(0, std::sync::atomic::Ordering::Relaxed);

        // 1. Primary Hebrew singer query succeeds -> exactly 1 search.list call (instead of 3)
        let res1 = find_singer("שיר ראשון", "זמר", "").await.unwrap();
        assert_eq!(res1["video"]["video_id"], json!("vid11111111"));
        assert_eq!(queries_seen.lock().unwrap().len(), 1);

        // 2. Primary query yields 0 ranked matches -> fires fallback query and succeeds on query 2
        queries_seen.lock().unwrap().clear();
        let res2 = find_singer("שיר נפילה", "אמן", "").await.unwrap();
        assert_eq!(res2["video"]["video_id"], json!("good3333333"));
        assert_eq!(queries_seen.lock().unwrap().len(), 2);
    }
}
