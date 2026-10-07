//! Find a version of a song on YouTube: the YouTube Data API searches, and Gemini picks the result that is the right
//! kind of recording of this very song (not a cover, a live show, a piano rendition...) from the results' details.
//! Two kinds: a karaoke version (the music without the lead vocals) and the original recording with the singer (which
//! the studio times the words from, and can remove the voice from).
//!
//!   1. search.list (100 quota units each, of 10,000 a day free) with "karaoke" (plus "קריוקי" for Hebrew songs), or
//!      with the artist and title for the singer's version.
//!   2. videos.list (1 unit) adds each result's length and view count.
//!   3. Gemini, with no tools, gets the list and answers with the number of the best one (JSON).

use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::gemini::{self, Client, GeminiError};
use crate::log;
use crate::py;
use crate::youtube::MAX_DURATION_SECONDS;

/// Env var holding the YouTube Data API key (first one set wins)
pub const API_KEY_VARS: [&str; 1] = ["YOUTUBE_API_KEY"];

/// Results asked for per search query (search.list allows up to 50)
const RESULTS_PER_QUERY: u32 = 15;
const TIMEOUT_SECONDS: u64 = 20;
/// Descriptions are cut to this many characters in the prompt (they are mostly links and hashtags)
const MAX_DESCRIPTION_CHARS: usize = 300;
/// Other suitable results shown to the user besides the pick
const MAX_ALTERNATIVES: usize = 3;

pub fn api_key() -> Result<String, GeminiError> {
    crate::config::api_key(&API_KEY_VARS)
        .ok_or_else(|| GeminiError(format!("לא נמצא מפתח API של YouTube Data API. הוסף את {} לקובץ .env והפעל מחדש את האפליקציה.", API_KEY_VARS[0])))
}

#[derive(Debug, Clone)]
pub struct Candidate {
    pub video_id: String,
    pub title: String,
    pub channel: String,
    pub description: String,
    pub published: String,
    pub duration: Option<u64>,
    pub views: Option<u64>,
}

impl Candidate {
    pub fn url(&self) -> String {
        format!("https://www.youtube.com/watch?v={}", self.video_id)
    }

    fn to_json(&self) -> Value {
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
    let mut queries = vec![format!("{} {}", artist, title), format!("{} {} official music video", artist, title)];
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

fn format_duration(seconds: u64) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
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
        let base = std::env::var("YOUTUBE_API_BASE_URL").ok().filter(|b| !b.is_empty()).unwrap_or_else(|| "https://youtube.googleapis.com".into());
        let http = reqwest::Client::builder().timeout(Duration::from_secs(TIMEOUT_SECONDS)).build().expect("HTTP client");
        YouTube { http, key, base: base.trim_end_matches('/').to_string() }
    }

    /// GET an endpoint. The key goes in the x-goog-api-key header rather than ?key=, so it never shows up in a logged
    /// URL (and a proxy that injects keys replaces the header).
    async fn get(&self, endpoint: &str, params: &[(&str, &str)]) -> Result<Value, GeminiError> {
        let url = reqwest::Url::parse_with_params(&format!("{}/youtube/v3/{}", self.base, endpoint), params)
            .map_err(|e| GeminiError(format!("כתובת YouTube API לא תקינה: {}", e)))?;
        let response = self
            .http
            .get(url)
            .header("x-goog-api-key", &self.key)
            .send()
            .await
            .map_err(|e| GeminiError(format!("לא ניתן להתחבר ל-YouTube: {}", e.to_string().replace(&self.key, "***"))))?;
        let code = response.status().as_u16();
        let body: Value = serde_json::from_str(&response.text().await.unwrap_or_default()).unwrap_or(Value::Null);
        if (200..300).contains(&code) {
            return Ok(body);
        }
        let error = body.get("error");
        let message = error.and_then(|e| e.get("message")).and_then(Value::as_str).unwrap_or("").replace(&self.key, "***");
        let reason = error.and_then(|e| e.get("errors")).and_then(|e| e.get(0)).and_then(|e| e.get("reason")).and_then(Value::as_str).unwrap_or("");
        log::warn(&format!("karaoke search: YouTube API {} answered {} {}: {}", endpoint, code, reason, message));
        Err(GeminiError(match (code, reason) {
            (_, "quotaExceeded" | "dailyLimitExceeded") => "נגמרה המכסה היומית של YouTube Data API. נסה שוב מחר.".into(),
            (_, "accessNotConfigured") => "YouTube Data API לא מופעל בפרויקט של המפתח. הפעל אותו ב-Google Cloud Console.".into(),
            (400 | 401 | 403, _) if message.to_lowercase().contains("api key") => "מפתח ה-API של YouTube לא תקין. בדוק את הערך ב-.env.".into(),
            _ => format!("שגיאה מ-YouTube ({}): {}", code, message),
        }))
    }

    async fn search(&self, query: &str) -> Result<Vec<Candidate>, GeminiError> {
        let max = RESULTS_PER_QUERY.to_string();
        let body = self.get("search", &[("part", "snippet"), ("type", "video"), ("maxResults", &max), ("q", query)]).await?;
        let items = body.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
        Ok(items
            .iter()
            .filter_map(|item| {
                let id = item.get("id")?.get("videoId")?.as_str()?.to_string();
                let s = item.get("snippet")?;
                let text = |k: &str| s.get(k).and_then(Value::as_str).unwrap_or("").to_string();
                // Upcoming and live broadcasts can't be downloaded as a song
                if !matches!(s.get("liveBroadcastContent").and_then(Value::as_str), None | Some("none")) {
                    return None;
                }
                Some(Candidate {
                    video_id: id,
                    title: html_unescape(&text("title")),
                    channel: html_unescape(&text("channelTitle")),
                    description: html_unescape(&text("description")),
                    published: text("publishedAt").chars().take(10).collect(),
                    duration: None,
                    views: None,
                })
            })
            .collect())
    }

    /// Fill in each video's length and view count (one request for up to 50 videos).
    async fn add_details(&self, candidates: &mut [Candidate]) -> Result<(), GeminiError> {
        for chunk in candidates.chunks_mut(50) {
            let ids = chunk.iter().map(|c| c.video_id.as_str()).collect::<Vec<_>>().join(",");
            let body = self.get("videos", &[("part", "contentDetails,statistics"), ("id", &ids)]).await?;
            for item in body.get("items").and_then(Value::as_array).cloned().unwrap_or_default() {
                let Some(id) = item.get("id").and_then(Value::as_str) else { continue };
                if let Some(c) = chunk.iter_mut().find(|c| c.video_id == id) {
                    c.duration = item.get("contentDetails").and_then(|d| d.get("duration")).and_then(Value::as_str).and_then(parse_duration);
                    c.views = item.get("statistics").and_then(|s| s.get("viewCount")).and_then(Value::as_str).and_then(|v| v.parse().ok());
                }
            }
        }
        Ok(())
    }
}

/// search.list titles come HTML-escaped ("Rock &amp; Roll", "&#39;")
fn html_unescape(s: &str) -> String {
    s.replace("&quot;", "\"").replace("&#39;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

/// Step 1 and 2: the results of all queries, without duplicates, with their details.
async fn search_candidates(youtube: &YouTube, queries: &[String]) -> Result<Vec<Candidate>, GeminiError> {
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
    candidates.retain(|c| c.duration.is_some_and(|d| d > 0 && d <= MAX_DURATION_SECONDS));
    Ok(candidates)
}

// ---------------------------------------------------------------- step 3: Gemini picks

fn pick_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "choice": {"type": "integer", "description": "Number of the best matching result, or 0 if none of the results matches"},
            "alternatives": {"type": "array", "items": {"type": "integer"}, "description": "Numbers of other suitable results, best first"},
            "reason": {"type": "string", "description": "One short sentence in Hebrew explaining the choice"},
        },
        "required": ["choice", "alternatives", "reason"],
    })
}

pub fn build_pick_prompt(kind: Kind, title: &str, artist: &str, request: &str, candidates: &[Candidate]) -> String {
    let listing: Vec<String> = candidates
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let description: String = c.description.chars().take(MAX_DESCRIPTION_CHARS).collect();
            format!(
                "<result number=\"{}\">\nTitle: {}\nChannel: {}\nLength: {}\nViews: {}\nPublished: {}\nDescription: {}\n</result>",
                i + 1,
                c.title,
                c.channel,
                c.duration.map(format_duration).unwrap_or_else(|| "unknown".into()),
                c.views.map(|v| v.to_string()).unwrap_or_else(|| "unknown".into()),
                c.published,
                description
            )
        })
        .collect();
    let request = if request.is_empty() { "none".to_string() } else { request.to_string() };
    let (wanted, criteria, none_text) = match kind {
        Kind::Karaoke => (
            "a karaoke version",
            format!(
                "A good result:
- is this very song (not another song with a similar name), in the arrangement of the original recording by {}
- is a karaoke version: the music of the song without the lead vocals, usually with the lyrics on screen
- is the complete song, not a short or a part of it
- is not a cover by another singer, a version that still has the lead vocals, a live performance, a remix, a medley, \
a lesson, or a piano, guitar, acoustic or other instrumental rendition
Prefer versions by karaoke channels; many views can help to decide between similar results.",
                artist
            ),
            "a karaoke version of this song",
        ),
        Kind::Singer => (
            "the original singer's music video",
            format!(
                "We are looking for the original singer's music video, so that the song can be heard exactly as {} sang it. A good result:
- is this very song (not another song with a similar name), by the original singer
- has the lead vocals: the official music video if there is one; otherwise the official audio, a lyric video or another \
upload of the original studio recording
- is the complete song, not a short or a part of it
- is not a karaoke or instrumental version, a backing track, a cover by another singer, a live performance, a remix, \
a sped-up, slowed-down, nightcore or 8D version, a medley, a lesson or a reaction
Prefer the artist's official channel or an auto-generated \"Topic\" channel; many views can help to decide between similar results.",
                artist
            ),
            "the original singer's music video of this song",
        ),
    };
    format!(
        "Below are YouTube search results for {} of the song \"{}\" by {}. Pick the result that is the best match, for a \
sing-along event.

{}

The user's special request (it overrides the rules above, e.g. if it asks for an acoustic or a cover version): {}

If none of the results is {}, answer with choice 0. Also list up to {} other suitable \
results, best first. Explain the choice in one short sentence in Hebrew, without mentioning result numbers.

{}",
        wanted,
        title,
        artist,
        criteria,
        request,
        none_text,
        MAX_ALTERNATIVES,
        listing.join("\n\n")
    )
}

struct Pick {
    choice: usize,
    alternatives: Vec<usize>,
    reason: String,
    cost: Map<String, Value>,
}

/// A result number from the answer, if it names one of the candidates.
fn result_number(v: &Value, count: usize) -> Option<usize> {
    let n = v.as_i64().or_else(|| v.as_f64().map(|f| f.trunc() as i64)).or_else(|| v.as_str().and_then(|s| py::strip(s).parse().ok()))?;
    (n >= 1 && n as usize <= count).then_some(n as usize)
}

async fn pick(client: &Client, kind: Kind, title: &str, artist: &str, request: &str, candidates: &[Candidate]) -> Result<Pick, GeminiError> {
    let body = json!({
        "contents": [{"parts": [{"text": build_pick_prompt(kind, title, artist, request, candidates)}], "role": "user"}],
        "generationConfig": {
            "responseMimeType": "application/json",
            "responseJsonSchema": pick_schema(),
            "thinkingConfig": gemini::thinking_config(),
        },
    });
    let response = client.generate_content(&body).await?;
    let cost = gemini::compute_cost(response.get("usageMetadata").unwrap_or(&Value::Null));
    let bad = || GeminiError("התשובה של Gemini לא הייתה בפורמט הצפוי. נסה שוב.".into());
    let text = gemini::response_text(&response).filter(|t| !t.is_empty()).ok_or_else(bad)?;
    let answer: Value = serde_json::from_str(&text).map_err(|_| bad())?;
    let choice = answer.get("choice").and_then(|v| result_number(v, candidates.len())).unwrap_or(0);
    let mut alternatives: Vec<usize> = Vec::new();
    for v in answer.get("alternatives").and_then(Value::as_array).cloned().unwrap_or_default() {
        if let Some(n) = result_number(&v, candidates.len()) {
            if n != choice && !alternatives.contains(&n) && alternatives.len() < MAX_ALTERNATIVES {
                alternatives.push(n);
            }
        }
    }
    let reason = answer.get("reason").and_then(Value::as_str).map(|s| py::strip(s).to_string()).unwrap_or_default();
    Ok(Pick { choice, alternatives, reason, cost })
}

// ---------------------------------------------------------------- together

/// Find a karaoke version of a song on YouTube. `request` is the user's optional special request (e.g. "acoustic").
/// Returns {"video": {...}, "alternatives": [...], "reason", "search_queries", "candidate_count", "cost"}.
pub async fn find_karaoke(title: &str, artist: &str, request: &str) -> Result<Map<String, Value>, GeminiError> {
    find(Kind::Karaoke, title, artist, request).await
}

/// Find the original recording (with the singer) of a song on YouTube; the same result as `find_karaoke`.
pub async fn find_singer(title: &str, artist: &str, request: &str) -> Result<Map<String, Value>, GeminiError> {
    find(Kind::Singer, title, artist, request).await
}

async fn find(kind: Kind, title: &str, artist: &str, request: &str) -> Result<Map<String, Value>, GeminiError> {
    let (title, artist, request) = (py::strip(title), py::strip(artist), py::strip(request));
    let what = match kind {
        Kind::Karaoke => "גרסת קריוקי",
        Kind::Singer => "הקלטה עם זמר",
    };
    if title.is_empty() || artist.is_empty() {
        return Err(GeminiError(format!("יש למלא גם שם שיר וגם שם אמן כדי לחפש {}.", what)));
    }
    // Both keys are checked before anything is spent
    let client = Client::new(gemini::api_key()?);
    let youtube = YouTube::new(api_key()?);

    let mut queries = match kind {
        Kind::Karaoke => search_queries(title, artist),
        Kind::Singer => singer_queries(title, artist),
    };
    if !request.is_empty() {
        // A special request ("acoustic", "female key"...) is searched for too
        queries.push(match kind {
            Kind::Karaoke => format!("{} {} karaoke {}", artist, title, request),
            Kind::Singer => format!("{} {} {}", artist, title, request),
        });
    }
    let candidates = search_candidates(&youtube, &queries).await?;
    log::info(&format!("find {:?}: {:?} by {:?}: {} results for {:?}", kind, title, artist, candidates.len(), queries));
    if candidates.is_empty() {
        return Err(GeminiError("החיפוש ביוטיוב לא מצא תוצאות. בדוק את שם השיר והאמן.".into()));
    }

    let picked = pick(&client, kind, title, artist, request, &candidates).await?;
    if picked.choice == 0 {
        return Err(GeminiError(format!(
            "לא נמצאה ביוטיוב {} של השיר הזה ({} תוצאות נבדקו).{}",
            what,
            candidates.len(),
            if picked.reason.is_empty() { String::new() } else { format!(" {}", picked.reason) }
        )));
    }
    let chosen = &candidates[picked.choice - 1];
    log::info(&format!("find {:?}: picked {} {:?} ({:?})", kind, chosen.video_id, chosen.title, picked.reason));

    let mut out = Map::new();
    out.insert("video".into(), chosen.to_json());
    out.insert("alternatives".into(), Value::Array(picked.alternatives.iter().map(|n| candidates[n - 1].to_json()).collect()));
    out.insert("reason".into(), json!(picked.reason));
    out.insert("search_queries".into(), json!(queries));
    out.insert("candidate_count".into(), json!(candidates.len()));
    out.insert("cost".into(), Value::Object(picked.cost));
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
    fn queries_add_hebrew_for_hebrew_songs() {
        assert_eq!(search_queries("Yesterday", "The Beatles"), vec!["The Beatles Yesterday karaoke"]);
        assert_eq!(search_queries("ארצנו הקטנטונת", "נעמי שמר"), vec!["ארצנו הקטנטונת נעמי שמר קריוקי", "נעמי שמר ארצנו הקטנטונת karaoke"]);
    }

    #[test]
    fn the_singer_search_is_for_the_original_recording() {
        assert_eq!(singer_queries("Yesterday", "The Beatles"), vec!["The Beatles Yesterday", "The Beatles Yesterday official music video"]);
        assert!(singer_queries("Yesterday", "The Beatles").iter().all(|q| !q.to_lowercase().contains("karaoke")));
        assert_eq!(singer_queries("ארצנו הקטנטונת", "נעמי שמר")[0], "ארצנו הקטנטונת נעמי שמר");
        let candidates = vec![Candidate { video_id: "x".into(), title: "T".into(), channel: "C".into(), description: "D".into(), published: "2020".into(), duration: Some(180), views: Some(5) }];
        let singer = build_pick_prompt(Kind::Singer, "Yesterday", "The Beatles", "", &candidates);
        let karaoke = build_pick_prompt(Kind::Karaoke, "Yesterday", "The Beatles", "", &candidates);
        assert!(singer.contains("looking for the original singer's music video") && !singer.contains("is a karaoke version: the music"));
        assert!(karaoke.contains("is a karaoke version: the music") && !karaoke.contains("original singer's music video"));
        assert!(singer.contains("<result number=\"1\">") && karaoke.contains("Length: 3:00"));
    }

    #[test]
    fn result_numbers_must_name_a_candidate() {
        assert_eq!(result_number(&json!(2), 3), Some(2));
        assert_eq!(result_number(&json!("3"), 3), Some(3));
        assert_eq!(result_number(&json!(0), 3), None);
        assert_eq!(result_number(&json!(4), 3), None);
    }
}
