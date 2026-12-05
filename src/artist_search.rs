//! Look up candidate performing artists for a song title from open public music APIs
//! (no AI, no API keys, no HTML scraping, and no bot-blocked sites).
//!
//! Queries three public JSON APIs in parallel with a short timeout, then merges, filters,
//! deduplicates, and ranks the artists:
//!   - iTunes Search API (`ITUNES_BASE_URL`, default `https://itunes.apple.com`)
//!   - Deezer Search API (`DEEZER_BASE_URL`, default `https://api.deezer.com`)
//!   - LRCLIB (`LRCLIB_BASE_URL`, default `https://lrclib.net`)
//!
//! Every source fails softly so a slow or unreachable host never blocks the others.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

use regex::Regex;
use serde::Serialize;
use serde_json::Value;

use crate::log;
use crate::py;

const ITUNES_DEFAULT_BASE: &str = "https://itunes.apple.com";
const DEEZER_DEFAULT_BASE: &str = "https://api.deezer.com";
const LRCLIB_DEFAULT_BASE: &str = "https://lrclib.net";

const TIMEOUT_SECONDS: u64 = 6;
const MIN_TITLE_CHARS: usize = 2;
const MIN_TITLE_SCORE: u32 = 55;
const MAX_RESULTS: usize = 8;

/// Artists that represent karaoke/backing/tribute noise rather than real performers.
const EXCLUDED_ARTIST_TERMS: &[&str] = &[
    "karaoke",
    "קריוקי",
    "backing track",
    "backing tracks",
    "tribute",
    "ringtone",
    "lullaby",
    "lullabies",
    "rockabye baby",
    "8-bit",
    "music box",
    "piano cover",
    "various artists",
    "tabata",
    "workout",
];

/// Track-title decorators that indicate a karaoke/instrumental/backing copy rather than a sung performance.
const EXCLUDED_TITLE_DECORATORS: &[&str] = &[
    "karaoke",
    "קריוקי",
    "instrumental",
    "backing track",
    "נעימה",
    "playback",
    "פלייבק",
    "ringtone",
    "lullaby",
    "8-bit",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArtistSource {
    Itunes,
    Deezer,
    Lrclib,
}

impl ArtistSource {
    pub fn label(self) -> &'static str {
        match self {
            ArtistSource::Itunes => "iTunes",
            ArtistSource::Deezer => "Deezer",
            ArtistSource::Lrclib => "LRCLIB",
        }
    }

    /// Higher number = cleaner canonical artist spelling when merging the same artist across sources.
    fn spelling_priority(self) -> u8 {
        match self {
            ArtistSource::Itunes => 3,
            ArtistSource::Deezer => 2,
            ArtistSource::Lrclib => 1,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawArtistHit {
    pub title: String,
    pub artist: String,
    pub source: ArtistSource,
    pub rank_in_source: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ArtistOption {
    pub artist: String,
    pub matched_title: String,
    pub source: String,
}

fn has_hebrew(s: &str) -> bool {
    s.chars().any(|c| ('\u{0590}'..='\u{05FF}').contains(&c))
}

fn is_niqqud(c: char) -> bool {
    ('\u{0591}'..='\u{05C7}').contains(&c)
}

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

fn env_base(var: &str, default: &str) -> String {
    std::env::var(var)
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default.into())
        .trim_end_matches('/')
        .to_string()
}

fn build_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent("SingAlongStudio/1.0")
        .redirect(reqwest::redirect::Policy::limited(5))
        .connect_timeout(Duration::from_secs(TIMEOUT_SECONDS))
        .read_timeout(Duration::from_secs(TIMEOUT_SECONDS))
        .timeout(Duration::from_secs(TIMEOUT_SECONDS))
        .build()
        .expect("HTTP client")
}

async fn fetch_json_soft(http: &reqwest::Client, url: &str) -> Option<Value> {
    let response = http
        .get(url)
        .header("Accept", "application/json")
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let text = response.text().await.ok()?;
    serde_json::from_str(&text).ok()
}

// ---------------------------------------------------------------- parsers

/// Parse iTunes Search API JSON (`results[]` with `trackName` and `artistName`).
pub fn parse_itunes_search(json: &Value) -> Vec<RawArtistHit> {
    let Some(results) = json.get("results").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut hits = Vec::new();
    for (rank, item) in results.iter().enumerate() {
        let title = item
            .get("trackName")
            .and_then(Value::as_str)
            .map(py::strip)
            .unwrap_or("");
        let artist = item
            .get("artistName")
            .and_then(Value::as_str)
            .map(py::strip)
            .unwrap_or("");
        if title.is_empty() || artist.is_empty() {
            continue;
        }
        hits.push(RawArtistHit {
            title: title.to_string(),
            artist: artist.to_string(),
            source: ArtistSource::Itunes,
            rank_in_source: rank,
        });
    }
    hits
}

/// Parse Deezer `/search/track` JSON (`data[]` with `title` and `artist.name`).
pub fn parse_deezer_search(json: &Value) -> Vec<RawArtistHit> {
    let Some(results) = json.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut hits = Vec::new();
    for (rank, item) in results.iter().enumerate() {
        let title = item
            .get("title")
            .and_then(Value::as_str)
            .map(py::strip)
            .unwrap_or("");
        let artist = item
            .get("artist")
            .and_then(|a| a.get("name"))
            .and_then(Value::as_str)
            .map(py::strip)
            .unwrap_or("");
        if title.is_empty() || artist.is_empty() {
            continue;
        }
        hits.push(RawArtistHit {
            title: title.to_string(),
            artist: artist.to_string(),
            source: ArtistSource::Deezer,
            rank_in_source: rank,
        });
    }
    hits
}

/// Parse LRCLIB `/api/search` JSON array (`trackName`, `artistName`, `instrumental`).
pub fn parse_lrclib_search(json: &Value) -> Vec<RawArtistHit> {
    let Some(results) = json.as_array() else {
        return Vec::new();
    };
    let mut hits = Vec::new();
    for (rank, item) in results.iter().enumerate() {
        if item
            .get("instrumental")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            continue;
        }
        let title = item
            .get("trackName")
            .and_then(Value::as_str)
            .map(py::strip)
            .unwrap_or("");
        let artist = item
            .get("artistName")
            .and_then(Value::as_str)
            .map(py::strip)
            .unwrap_or("");
        if title.is_empty() || artist.is_empty() {
            continue;
        }
        hits.push(RawArtistHit {
            title: title.to_string(),
            artist: artist.to_string(),
            source: ArtistSource::Lrclib,
            rank_in_source: rank,
        });
    }
    hits
}

// ---------------------------------------------------------------- source queries

async fn query_itunes(http: &reqwest::Client, base: &str, title: &str) -> Vec<RawArtistHit> {
    let country = if has_hebrew(title) { "IL" } else { "US" };
    let Ok(url) = reqwest::Url::parse_with_params(
        &format!("{}/search", base),
        &[
            ("term", title),
            ("media", "music"),
            ("entity", "song"),
            ("limit", "20"),
            ("country", country),
        ],
    ) else {
        return Vec::new();
    };
    fetch_json_soft(http, url.as_str())
        .await
        .map(|v| parse_itunes_search(&v))
        .unwrap_or_default()
}

async fn query_deezer(http: &reqwest::Client, base: &str, title: &str) -> Vec<RawArtistHit> {
    let Ok(url) = reqwest::Url::parse_with_params(
        &format!("{}/search/track", base),
        &[("q", title), ("limit", "20")],
    ) else {
        return Vec::new();
    };
    fetch_json_soft(http, url.as_str())
        .await
        .map(|v| parse_deezer_search(&v))
        .unwrap_or_default()
}

async fn query_lrclib(http: &reqwest::Client, base: &str, title: &str) -> Vec<RawArtistHit> {
    let Ok(url) =
        reqwest::Url::parse_with_params(&format!("{}/api/search", base), &[("track_name", title)])
    else {
        return Vec::new();
    };
    fetch_json_soft(http, url.as_str())
        .await
        .map(|v| parse_lrclib_search(&v))
        .unwrap_or_default()
}

// ---------------------------------------------------------------- filtering & ranking

fn is_noise_hit(query_lower: &str, title: &str, artist: &str) -> bool {
    let artist_lower = artist.to_lowercase();
    if EXCLUDED_ARTIST_TERMS
        .iter()
        .any(|term| artist_lower.contains(term) && !query_lower.contains(term))
    {
        return true;
    }
    let title_lower = title.to_lowercase();
    EXCLUDED_TITLE_DECORATORS
        .iter()
        .any(|term| title_lower.contains(term) && !query_lower.contains(term))
}

struct ArtistAggregate {
    display_artist: String,
    spelling_priority: u8,
    matched_title: String,
    primary_source: ArtistSource,
    best_title_score: u32,
    best_rank: usize,
    hit_count: usize,
    sources: Vec<ArtistSource>,
}

/// Filter, deduplicate, and rank artist candidates for a song title.
pub fn rank_artist_candidates(query_title: &str, hits: &[RawArtistHit]) -> Vec<ArtistOption> {
    let query_title = py::strip(query_title);
    if query_title.chars().count() < MIN_TITLE_CHARS {
        return Vec::new();
    }
    let query_lower = query_title.to_lowercase();
    let query_is_hebrew = has_hebrew(query_title);

    let mut groups: HashMap<String, ArtistAggregate> = HashMap::new();

    for hit in hits {
        let artist = py::strip(&hit.artist);
        let title = py::strip(&hit.title);
        if artist.is_empty() || title.is_empty() {
            continue;
        }
        if is_noise_hit(&query_lower, title, artist) {
            continue;
        }
        let ts = name_score(query_title, title);
        if ts < MIN_TITLE_SCORE {
            continue;
        }
        let key = compact_name(artist);
        if key.is_empty() {
            continue;
        }
        let clean_title = {
            let stripped = strip_decorators(title);
            if stripped.is_empty() {
                title.to_string()
            } else {
                stripped
            }
        };

        let entry = groups.entry(key).or_insert_with(|| ArtistAggregate {
            display_artist: artist.to_string(),
            spelling_priority: hit.source.spelling_priority(),
            matched_title: clean_title.clone(),
            primary_source: hit.source,
            best_title_score: ts,
            best_rank: hit.rank_in_source,
            hit_count: 0,
            sources: Vec::new(),
        });

        entry.hit_count += 1;
        if !entry.sources.contains(&hit.source) {
            entry.sources.push(hit.source);
        }
        if hit.source.spelling_priority() > entry.spelling_priority {
            entry.display_artist = artist.to_string();
            entry.spelling_priority = hit.source.spelling_priority();
            entry.primary_source = hit.source;
        }
        if ts > entry.best_title_score {
            entry.best_title_score = ts;
            entry.matched_title = clean_title;
        }
        if hit.rank_in_source < entry.best_rank {
            entry.best_rank = hit.rank_in_source;
        }
    }

    let mut scored: Vec<(u32, u32, usize, ArtistAggregate)> = groups
        .into_values()
        .map(|agg| {
            let mut score = agg.best_title_score;
            if query_is_hebrew && has_hebrew(&agg.display_artist) {
                score += 20;
            }
            score += 30u32.saturating_sub((agg.best_rank as u32).saturating_mul(3));
            let extra_sources = agg.sources.len().min(3).saturating_sub(1) as u32;
            let extra_hits = agg.hit_count.min(4).saturating_sub(1) as u32;
            score += extra_sources * 18 + extra_hits * 6;
            (score, agg.best_title_score, agg.best_rank, agg)
        })
        .collect();

    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.3.display_artist.cmp(&b.3.display_artist))
    });

    scored
        .into_iter()
        .take(MAX_RESULTS)
        .map(|(_, _, _, agg)| ArtistOption {
            artist: agg.display_artist,
            matched_title: agg.matched_title,
            source: agg.primary_source.label().to_string(),
        })
        .collect()
}

// ---------------------------------------------------------------- public entry point

/// Look up candidate artists for a song title across free public music JSON APIs.
pub async fn find_artists(title: &str) -> Vec<ArtistOption> {
    find_artists_with_bases(
        title,
        &env_base("ITUNES_BASE_URL", ITUNES_DEFAULT_BASE),
        &env_base("DEEZER_BASE_URL", DEEZER_DEFAULT_BASE),
        &env_base("LRCLIB_BASE_URL", LRCLIB_DEFAULT_BASE),
    )
    .await
}

async fn find_artists_with_bases(
    title: &str,
    itunes_url: &str,
    deezer_url: &str,
    lrclib_url: &str,
) -> Vec<ArtistOption> {
    let title = py::strip(title);
    if title.chars().count() < MIN_TITLE_CHARS {
        return Vec::new();
    }

    let http = build_http_client();

    let (itunes_hits, deezer_hits, lrclib_hits) = tokio::join!(
        query_itunes(&http, itunes_url, title),
        query_deezer(&http, deezer_url, title),
        query_lrclib(&http, lrclib_url, title),
    );

    let mut all_hits =
        Vec::with_capacity(itunes_hits.len() + deezer_hits.len() + lrclib_hits.len());
    all_hits.extend(itunes_hits);
    all_hits.extend(deezer_hits);
    all_hits.extend(lrclib_hits);

    let ranked = rank_artist_candidates(title, &all_hits);
    log::info(&format!(
        "find_artists: {:?} -> {} option(s) from {} raw hit(s)",
        title,
        ranked.len(),
        all_hits.len()
    ));
    ranked
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn name_matching_handles_niqqud_quotes_and_decorators() {
        assert_eq!(name_score("ארצנו הקטנטונת", "אַרְצֵנוּ הַקְּטַנְטוֹנֶת"), 100);
        assert_eq!(name_score("להקת הנח\"ל", "להקת הנחל"), 100);
        assert_eq!(name_score("Don't Stop Me Now", "Dont Stop Me Now"), 100);
        assert!(name_score("Yesterday", "Yesterday (Remastered 2009)") >= 90);
        assert_eq!(name_score("Yesterday", "Bohemian Rhapsody"), 0);
    }

    #[test]
    fn parse_itunes_extracts_tracks_and_artists() {
        let payload = json!({
            "resultCount": 3,
            "results": [
                {"trackName": "Bohemian Rhapsody", "artistName": "Queen"},
                {"trackName": "  ", "artistName": "Nobody"},
                {"trackName": "Bohemian Rhapsody (Live)", "artistName": "Panic! At the Disco"}
            ]
        });
        let hits = parse_itunes_search(&payload);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].title, "Bohemian Rhapsody");
        assert_eq!(hits[0].artist, "Queen");
        assert_eq!(hits[0].source, ArtistSource::Itunes);
        assert_eq!(hits[1].artist, "Panic! At the Disco");
    }

    #[test]
    fn parse_deezer_extracts_tracks_and_artists() {
        let payload = json!({
            "data": [
                {"title": "תן לי יד", "artist": {"name": "Elai Botner"}},
                {"title": "תן לי יד", "artist": {"name": "  "}}
            ]
        });
        let hits = parse_deezer_search(&payload);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "תן לי יד");
        assert_eq!(hits[0].artist, "Elai Botner");
        assert_eq!(hits[0].source, ArtistSource::Deezer);
    }

    #[test]
    fn parse_lrclib_skips_instrumentals() {
        let payload = json!([
            {"trackName": "מתנות קטנות", "artistName": "רמי קלינשטיין", "instrumental": false},
            {"trackName": "מתנות קטנות", "artistName": "Backing Band", "instrumental": true}
        ]);
        let hits = parse_lrclib_search(&payload);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].artist, "רמי קלינשטיין");
    }

    #[test]
    fn rank_filters_unrelated_and_karaoke_noise_and_deduplicates() {
        let hits = vec![
            RawArtistHit {
                title: "Bohemian Rhapsody".into(),
                artist: "Queen".into(),
                source: ArtistSource::Itunes,
                rank_in_source: 0,
            },
            RawArtistHit {
                title: "Bohemian Rhapsody (Live Aid)".into(),
                artist: "Queen".into(),
                source: ArtistSource::Deezer,
                rank_in_source: 0,
            },
            RawArtistHit {
                title: "Bohemian Rhapsody (Karaoke Version)".into(),
                artist: "Karaoke Stars".into(),
                source: ArtistSource::Itunes,
                rank_in_source: 1,
            },
            RawArtistHit {
                title: "Bohemian Rhapsody".into(),
                artist: "Panic! At the Disco".into(),
                source: ArtistSource::Itunes,
                rank_in_source: 2,
            },
            RawArtistHit {
                title: "Completely Unrelated Song".into(),
                artist: "Random Artist".into(),
                source: ArtistSource::Deezer,
                rank_in_source: 0,
            },
        ];

        let ranked = rank_artist_candidates("Bohemian Rhapsody", &hits);
        let artists: Vec<&str> = ranked.iter().map(|o| o.artist.as_str()).collect();
        assert_eq!(artists, vec!["Queen", "Panic! At the Disco"]);
    }

    #[test]
    fn rank_prefers_hebrew_for_hebrew_titles_and_merges_punctuation() {
        let hits = vec![
            RawArtistHit {
                title: "שיר לשלום".into(),
                artist: "Lehakat Hanachal".into(),
                source: ArtistSource::Itunes,
                rank_in_source: 0,
            },
            RawArtistHit {
                title: "שיר לשלום".into(),
                artist: "להקת הנח'ל".into(),
                source: ArtistSource::Lrclib,
                rank_in_source: 2,
            },
            RawArtistHit {
                title: "שיר לשלום".into(),
                artist: "להקת הנח\"ל".into(),
                source: ArtistSource::Deezer,
                rank_in_source: 1,
            },
        ];

        let ranked = rank_artist_candidates("שיר לשלום", &hits);
        let artists: Vec<&str> = ranked.iter().map(|o| o.artist.as_str()).collect();
        assert_eq!(artists, vec!["להקת הנח\"ל", "Lehakat Hanachal"]);
        assert_eq!(ranked[0].source, "Deezer");
    }

    #[test]
    fn rank_ignores_very_short_queries() {
        let hits = vec![RawArtistHit {
            title: "א".into(),
            artist: "אמן".into(),
            source: ArtistSource::Itunes,
            rank_in_source: 0,
        }];
        assert!(rank_artist_candidates("א", &hits).is_empty());
        assert!(rank_artist_candidates("  ", &hits).is_empty());
    }

    #[tokio::test]
    async fn find_artists_with_mock_servers_merges_and_survives_unreachable_source() {
        use axum::{routing::get, Json, Router};

        let itunes_app = Router::new().route(
            "/search",
            get(|| async {
                Json(json!({
                    "resultCount": 2,
                    "results": [
                        {"trackName": "עוד לא תמו כל פלאייך", "artistName": "Rami Kleinstein"},
                        {"trackName": "עוד לא תמו כל פלאייך", "artistName": "Lehakat Pikud Tzafon"}
                    ]
                }))
            }),
        );
        let deezer_app = Router::new().route(
            "/search/track",
            get(|| async { (axum::http::StatusCode::SERVICE_UNAVAILABLE, "down") }),
        );
        let lrclib_app = Router::new().route(
            "/api/search",
            get(|| async {
                Json(json!([
                    {"trackName": "עוד לא תמו כל פלאייך", "artistName": "רמי קלינשטיין", "instrumental": false}
                ]))
            }),
        );

        let spawn = |app: Router| async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            format!("http://{}", addr)
        };

        let (itunes_url, deezer_url, lrclib_url) =
            tokio::join!(spawn(itunes_app), spawn(deezer_app), spawn(lrclib_app));

        let he = find_artists_with_bases(
            "עוד לא תמו כל פלאייך",
            &itunes_url,
            &deezer_url,
            &lrclib_url,
        )
        .await;
        assert!(!he.is_empty());
        assert_eq!(he[0].artist, "רמי קלינשטיין");
        assert!(he.iter().any(|o| o.artist == "Rami Kleinstein"));
    }
}
