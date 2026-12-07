//! ElevenLabs Scribe v2: speech to text with a start and end time for every word.
//!
//! Used on the version of the song *with the singer*: the words come back with the moment the voice starts each one, to
//! within ~30 ms of the sound onset (measured on a test song). Timing a recording by asking a general language model to
//! listen (Gemini) was ~0.18 s off typically, and watching a karaoke video's highlighting 0.15-0.3 s, see CLAUDE.md.
//!
//! Known weak spot, handled in `word_timing`: in fast passages Scribe sometimes returns several words with almost the same
//! time, and once made up a squeezed repeat of a phrase.

use std::collections::HashSet;
use std::path::Path;

use serde_json::Value;

use crate::{config, py};

/// Env var holding the key (the first one set wins)
pub const API_KEY_VARS: [&str; 2] = ["ELEVENLABS_API_KEY", "XI_API_KEY"];

/// Scribe v2 list price on the paid API plan (USD per hour of audio), given by the owner in Oct 2026
pub const PRICE_PER_HOUR_USD: f64 = 0.22;
/// Forced Alignment list price on the paid API plan (USD per hour of audio)
pub const FORCED_ALIGNMENT_PRICE_PER_HOUR_USD: f64 = 0.20;
/// Surcharge ElevenLabs adds when `keyterms` are sent (20% of the base transcription rate)
pub const KEYTERMS_SURCHARGE: f64 = 0.20;
/// ElevenLabs limits for `keyterms` on Scribe v2
pub const MAX_KEYTERMS: usize = 1000;
pub const MAX_KEYTERM_CHARS: usize = 50;
/// Above this many keyterms, ElevenLabs bills a minimum audio duration of 20 seconds per request
pub const KEYTERMS_MIN_BILLABLE_COUNT: usize = 100;
pub const KEYTERMS_MIN_BILLABLE_SECONDS: f64 = 20.0;

/// Hourly rate for a transcription request with `keyterm_count` keyterms
pub fn price_per_hour(keyterm_count: usize) -> f64 {
    if keyterm_count > 0 {
        py::round_to(PRICE_PER_HOUR_USD * (1.0 + KEYTERMS_SURCHARGE), 4)
    } else {
        PRICE_PER_HOUR_USD
    }
}

/// What transcribing `audio_seconds` of audio costs (without keyterms)
pub fn cost_usd(audio_seconds: f64) -> f64 {
    cost_usd_with_keyterms(audio_seconds, 0)
}

/// What transcribing `audio_seconds` of audio costs when `keyterm_count` keyterms are supplied
pub fn cost_usd_with_keyterms(audio_seconds: f64, keyterm_count: usize) -> f64 {
    let billable = if keyterm_count > KEYTERMS_MIN_BILLABLE_COUNT {
        audio_seconds.max(KEYTERMS_MIN_BILLABLE_SECONDS)
    } else {
        audio_seconds
    };
    billable / 3600.0 * price_per_hour(keyterm_count)
}

/// What running Forced Alignment on `audio_seconds` of audio costs
pub fn forced_alignment_cost_usd(audio_seconds: f64) -> f64 {
    audio_seconds / 3600.0 * FORCED_ALIGNMENT_PRICE_PER_HOUR_USD
}

/// Characters ElevenLabs forbids inside `keyterms` values (returns HTTP 400 `invalid_keyword`)
fn is_forbidden_keyterm_char(c: char) -> bool {
    matches!(c, '<' | '>' | '{' | '}' | '[' | ']' | '\\')
}

/// Hebrew cantillation and niqqud marks (U+0591..=U+05C7): stripped so keyterms match unvocalized Hebrew transcription
fn is_hebrew_mark(c: char) -> bool {
    matches!(c as u32, 0x0591..=0x05C7)
}

/// Extract unique lyric words as Scribe v2 `keyterms` to bias transcription toward the song's vocabulary.
/// Preserves first-seen casing, removes punctuation/niqqud/forbidden characters, skips 1-character words,
/// and enforces ElevenLabs' limits (at most 1000 terms, each at most 50 characters).
pub fn extract_keyterms(verses: &[String]) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<String> = Vec::new();
    for verse in verses {
        for chunk in
            verse.split(|c: char| c.is_whitespace() || matches!(c, '-' | '־' | '–' | '—' | '/'))
        {
            let cleaned: String = chunk
                .chars()
                .filter(|&c| !is_forbidden_keyterm_char(c) && !is_hebrew_mark(c))
                .collect();
            let term = cleaned.trim_matches(|c: char| !c.is_alphanumeric());
            if term.is_empty() {
                continue;
            }
            let alnum_count = term.chars().filter(|c| c.is_alphanumeric()).count();
            if alnum_count < 2 || term.chars().count() > MAX_KEYTERM_CHARS {
                continue;
            }
            if seen.insert(term.to_lowercase()) {
                out.push(term.to_string());
                if out.len() >= MAX_KEYTERMS {
                    return out;
                }
            }
        }
    }
    out
}

/// Join verses into clean single-line text for ElevenLabs Forced Alignment (no `\n` so multipart form encoding never
/// introduces `\r\n` character drift, standalone punctuation tokens dropped, Hebrew niqqud stripped).
pub fn alignment_text(verses: &[String]) -> String {
    let mut words = Vec::new();
    for verse in verses {
        for piece in verse.split_whitespace() {
            let cleaned: String = piece.chars().filter(|&c| !is_hebrew_mark(c)).collect();
            if cleaned.chars().any(|c| c.is_alphanumeric()) {
                words.push(cleaned);
            }
        }
    }
    words.join(" ")
}

#[derive(Debug, Clone, PartialEq)]
pub struct Word {
    pub text: String,
    pub start: f64,
    pub end: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AlignedWord {
    pub text: String,
    pub start: f64,
    pub end: f64,
    pub loss: f64,
}

#[derive(Debug)]
pub struct ForcedAlignment {
    pub words: Vec<AlignedWord>,
    pub loss: f64,
    pub audio_seconds: f64,
    /// The response body as ElevenLabs sent it
    pub raw: Value,
}

impl ForcedAlignment {
    pub fn to_words(&self) -> Vec<Word> {
        self.words
            .iter()
            .map(|w| Word {
                text: w.text.clone(),
                start: w.start,
                end: w.end,
            })
            .collect()
    }
}

#[derive(Debug)]
pub struct Transcript {
    pub words: Vec<Word>,
    pub audio_seconds: f64,
    /// The response body as ElevenLabs sent it (every field), kept with the song
    pub raw: Value,
}

#[derive(Debug)]
pub struct ScribeError {
    pub message: String,
    pub http_status: Option<u16>,
    pub raw_body: Option<String>,
}

impl ScribeError {
    pub fn msg(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            http_status: None,
            raw_body: None,
        }
    }

    pub fn http(status: u16, raw_body: String, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            http_status: Some(status),
            raw_body: Some(raw_body),
        }
    }
}

pub(crate) fn base_url() -> String {
    // ELEVENLABS_API_BASE_URL lets tests point at a stand-in server
    std::env::var("ELEVENLABS_API_BASE_URL")
        .ok()
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| "https://api.elevenlabs.io".into())
        .trim_end_matches('/')
        .to_string()
}

pub fn api_key() -> Result<String, ScribeError> {
    config::api_key(&API_KEY_VARS).ok_or_else(|| {
        ScribeError::msg(
            "לא הוגדר מפתח ELEVENLABS_API_KEY (ראה .env.example). המפתח נדרש לתזמון המילים.",
        )
    })
}

/// The words of a speech-to-text response (spacing and audio events like "(music)" are left out).
pub fn parse_response(v: &Value) -> Result<Transcript, ScribeError> {
    let words = v
        .get("words")
        .and_then(Value::as_array)
        .ok_or_else(|| ScribeError::msg("התשובה של ElevenLabs לא הייתה בפורמט צפוי."))?;
    let mut out = Vec::new();
    for w in words {
        if w.get("type")
            .and_then(Value::as_str)
            .is_some_and(|t| t != "word")
        {
            continue;
        }
        let (Some(text), Some(start), Some(end)) = (
            w.get("text").and_then(Value::as_str),
            w.get("start").and_then(Value::as_f64),
            w.get("end").and_then(Value::as_f64),
        ) else {
            continue;
        };
        if !text.trim().is_empty() {
            out.push(Word {
                text: text.trim().to_string(),
                start,
                end: end.max(start),
            });
        }
    }
    let audio_seconds = v
        .get("audio_duration_secs")
        .and_then(Value::as_f64)
        .unwrap_or_else(|| out.last().map_or(0.0, |w| w.end));
    Ok(Transcript {
        words: out,
        audio_seconds,
        raw: v.clone(),
    })
}

fn friendly_error(status: u16, body: &str) -> ScribeError {
    let parsed: Option<Value> = serde_json::from_str(body).ok();
    let detail = parsed.as_ref().and_then(|v| v.get("detail"));
    let message = detail
        .and_then(|d| d.get("message"))
        .and_then(Value::as_str)
        .or_else(|| detail.and_then(Value::as_str))
        .unwrap_or("")
        .to_string();
    let code = detail
        .and_then(|d| d.get("status"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let text = match status {
        401 => "מפתח ElevenLabs לא תקין. בדוק את ELEVENLABS_API_KEY.".to_string(),
        402 | 429 => "מכסת ElevenLabs נגמרה או שיש יותר מדי בקשות. נסה שוב מאוחר יותר.".to_string(),
        _ if code == "quota_exceeded" => "מכסת ElevenLabs נגמרה.".to_string(),
        _ if code == "missing_permissions" => {
            format!(
                "למפתח ElevenLabs חסרה הרשאה (ודא ש-Speech to Text ו-Forced Alignment מאופשרים): {}",
                message
            )
        }
        _ => format!(
            "התמלול ב-ElevenLabs נכשל ({}): {}",
            status,
            if message.is_empty() {
                body.chars().take(200).collect::<String>()
            } else {
                message
            }
        ),
    };
    ScribeError::http(status, body.to_string(), text)
}

/// Minimum intra-word silence gap between consecutive characters that indicates a stray leading/trailing
/// character snapped across an instrumental break or unscripted vocalization (rather than melismatic singing).
const MAX_INTRA_WORD_CHAR_GAP_SECONDS: f64 = 3.0;
/// Only trim a word via `characters` when the word exceeds this duration (matching `word_timing`'s max word
/// duration), so genuinely held singing notes are left untouched.
const STRETCHED_WORD_TRIM_THRESHOLD_SECONDS: f64 = 6.0;
/// Minimum span for a trimmed character cluster (prevents promoting zero-length collapsed stubs).
const MIN_TRIMMED_CLUSTER_DURATION_SECONDS: f64 = 0.02;
/// Maximum distance to the adjacent word on the cluster's side to confirm the cluster is anchored to singing.
const MAX_CLUSTER_NEIGHBOR_GAP_SECONDS: f64 = 1.0;

#[derive(Clone, Copy)]
struct CharCluster {
    count: usize,
    start: f64,
    end: f64,
}

/// If a stretched word (`end - start > 6 s`) split into exactly two character clusters separated by a long gap
/// (`>= 3 s`), return the dominant, neighbor-anchored cluster's `(start, end)` so a stray first/last letter stuck
/// on an earlier vocalization or trailing instrumental doesn't pull the whole word off-beat.
fn trim_stretched_word_by_chars(
    chars: &[(f64, f64)],
    prev_end: Option<f64>,
    next_start: Option<f64>,
) -> Option<(f64, f64)> {
    if chars.len() < 2 {
        return None;
    }
    let mut clusters: Vec<CharCluster> = Vec::new();
    for &(cs, ce) in chars {
        let ce = ce.max(cs);
        if let Some(last) = clusters.last_mut() {
            if cs - last.end < MAX_INTRA_WORD_CHAR_GAP_SECONDS {
                last.count += 1;
                last.end = last.end.max(ce);
                continue;
            }
        }
        clusters.push(CharCluster {
            count: 1,
            start: cs,
            end: ce,
        });
    }
    if clusters.len() != 2 {
        return None;
    }
    let (c0, c1) = (clusters[0], clusters[1]);
    let valid = |c: CharCluster| {
        let d = c.end - c.start;
        (MIN_TRIMMED_CLUSTER_DURATION_SECONDS..=STRETCHED_WORD_TRIM_THRESHOLD_SECONDS).contains(&d)
    };
    let c0_gap = prev_end.map(|pe| (c0.start - pe).abs());
    let c1_gap = next_start.map(|ns| (ns - c1.end).abs());
    let anchored = |gap: Option<f64>| gap.is_none_or(|g| g <= MAX_CLUSTER_NEIGHBOR_GAP_SECONDS);

    let chosen = if c1.count > c0.count && valid(c1) && anchored(c1_gap) {
        c1
    } else if c0.count > c1.count && valid(c0) && anchored(c0_gap) {
        c0
    } else if c0.count == c1.count {
        // Equal-size split (e.g. a 2-letter word split 1+1 across a break): pick the valid cluster
        // that sits strictly closer to its adjacent word.
        match (valid(c0), valid(c1), c0_gap, c1_gap) {
            (_, true, Some(g0), Some(g1)) if g1 < g0 && g1 <= MAX_CLUSTER_NEIGHBOR_GAP_SECONDS => {
                c1
            }
            (true, _, Some(g0), Some(g1)) if g0 < g1 && g0 <= MAX_CLUSTER_NEIGHBOR_GAP_SECONDS => {
                c0
            }
            (_, true, None, Some(g1)) if g1 <= MAX_CLUSTER_NEIGHBOR_GAP_SECONDS => c1,
            (true, _, Some(g0), None) if g0 <= MAX_CLUSTER_NEIGHBOR_GAP_SECONDS => c0,
            _ => return None,
        }
    } else {
        return None;
    };

    if prev_end.is_some_and(|pe| chosen.start < pe - 0.05)
        || next_start.is_some_and(|ns| chosen.end > ns + 0.05)
    {
        return None;
    }
    Some((chosen.start, chosen.end))
}

/// Parse an ElevenLabs `/v1/forced-alignment` response (`words: [{text, start, end, loss}], loss`).
pub fn parse_forced_alignment(v: &Value) -> Result<ForcedAlignment, ScribeError> {
    let words = v.get("words").and_then(Value::as_array).ok_or_else(|| {
        ScribeError::msg("התשובה של ElevenLabs (forced alignment) לא הייתה בפורמט צפוי.")
    })?;
    let chars_opt: Option<Vec<(&str, f64, f64)>> = v
        .get("characters")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .map(|c| {
                    let text = c.get("text").and_then(Value::as_str)?;
                    let start = c
                        .get("start")
                        .and_then(Value::as_f64)
                        .filter(|x| x.is_finite())?;
                    let end = c
                        .get("end")
                        .and_then(Value::as_f64)
                        .filter(|x| x.is_finite())?;
                    Some((text, start, end))
                })
                .collect()
        });

    let mut out = Vec::new();
    let mut word_chars: Vec<Option<Vec<(f64, f64)>>> = Vec::new();
    let mut char_cursor = 0usize;
    for w in words {
        let (Some(text), Some(start), Some(end)) = (
            w.get("text").and_then(Value::as_str),
            w.get("start").and_then(Value::as_f64),
            w.get("end").and_then(Value::as_f64),
        ) else {
            continue;
        };
        let char_len = text.chars().count();
        let matched_chars = chars_opt.as_ref().and_then(|all| {
            let slice = all.get(char_cursor..char_cursor + char_len)?;
            let mut joined = String::with_capacity(text.len());
            for &(ct, _, _) in slice {
                joined.push_str(ct);
            }
            if joined != text {
                return None;
            }
            let spans: Vec<(f64, f64)> = slice
                .iter()
                .filter(|(ct, _, _)| !ct.trim().is_empty())
                .map(|&(_, s, e)| (s, e))
                .collect();
            Some(spans)
        });
        char_cursor += char_len;

        let trimmed = text.trim();
        if !trimmed.is_empty() && trimmed.chars().any(|c| c.is_alphanumeric()) {
            let loss = w
                .get("loss")
                .and_then(Value::as_f64)
                .filter(|x| x.is_finite())
                .unwrap_or(0.0);
            out.push(AlignedWord {
                text: trimmed.to_string(),
                start,
                end: end.max(start),
                loss,
            });
            word_chars.push(matched_chars);
        }
    }

    for i in 0..out.len() {
        if out[i].end - out[i].start <= STRETCHED_WORD_TRIM_THRESHOLD_SECONDS {
            continue;
        }
        let Some(spans) = word_chars[i].as_deref() else {
            continue;
        };
        let prev_end = (i > 0).then(|| out[i - 1].end);
        let next_start = out.get(i + 1).map(|w| w.start);
        if let Some((new_start, new_end)) =
            trim_stretched_word_by_chars(spans, prev_end, next_start)
        {
            out[i].start = new_start;
            out[i].end = new_end;
        }
    }

    let loss = v
        .get("loss")
        .and_then(Value::as_f64)
        .filter(|x| x.is_finite())
        .unwrap_or(0.0);
    let audio_seconds = out.last().map_or(0.0, |w| w.end);
    Ok(ForcedAlignment {
        words: out,
        loss,
        audio_seconds,
        raw: v.clone(),
    })
}

/// Transcribe a recording; `language` is a three-letter code ("heb", "eng") or None to detect it.
/// `keyterms` are optional lyric words sent as repeated `keyterms` form fields to bias Scribe v2.
pub async fn transcribe(
    audio: &Path,
    language: Option<&str>,
    keyterms: &[String],
) -> Result<Transcript, ScribeError> {
    let key = api_key()?;
    transcribe_at(&base_url(), &key, audio, language, keyterms).await
}

pub(crate) async fn transcribe_at(
    base_url: &str,
    key: &str,
    audio: &Path,
    language: Option<&str>,
    keyterms: &[String],
) -> Result<Transcript, ScribeError> {
    let bytes = tokio::fs::read(audio)
        .await
        .map_err(|e| ScribeError::msg(e.to_string()))?;
    let name = audio
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "audio.mp3".into());
    let file = reqwest::multipart::Part::bytes(bytes).file_name(name);
    let mut form = reqwest::multipart::Form::new()
        .text("model_id", "scribe_v2")
        .text("timestamps_granularity", "word")
        .text("tag_audio_events", "false")
        .text("diarize", "false")
        .part("file", file);
    if let Some(lang) = language {
        form = form.text("language_code", lang.to_string());
    }
    // ElevenLabs expects each keyterm as its own repeated `keyterms` multipart field (not a JSON array)
    for term in keyterms.iter().take(MAX_KEYTERMS) {
        form = form.text("keyterms", term.clone());
    }
    let http = reqwest::Client::builder()
        .user_agent(format!("sing-along-studio/{}", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(30))
        .timeout(std::time::Duration::from_secs(900))
        .build()
        .expect("HTTP client");
    let response = http
        .post(format!("{}/v1/speech-to-text", base_url))
        .header("xi-api-key", key)
        .multipart(form)
        .send()
        .await
        .map_err(|e| {
            ScribeError::msg(format!(
                "החיבור ל-ElevenLabs נכשל: {}",
                e.to_string().replace(key, "***")
            ))
        })?;
    let status = response.status().as_u16();
    let body = response
        .text()
        .await
        .map_err(|e| ScribeError::msg(e.to_string()))?;
    if !(200..300).contains(&status) {
        return Err(friendly_error(status, &body));
    }
    let parsed: Value = serde_json::from_str(&body).map_err(|_| {
        ScribeError::http(
            status,
            body.clone(),
            "התשובה של ElevenLabs לא הייתה בפורמט צפוי.",
        )
    })?;
    parse_response(&parsed).map_err(|e| ScribeError::http(status, body, e.message))
}

/// Force-align a known lyric transcript to a recording via ElevenLabs `/v1/forced-alignment`.
pub async fn force_align(audio: &Path, text: &str) -> Result<ForcedAlignment, ScribeError> {
    let key = api_key()?;
    force_align_at(&base_url(), &key, audio, text).await
}

pub(crate) async fn force_align_at(
    base_url: &str,
    key: &str,
    audio: &Path,
    text: &str,
) -> Result<ForcedAlignment, ScribeError> {
    if text.trim().is_empty() {
        return Err(ScribeError::msg("אין טקסט להתאמה ישירה."));
    }
    let bytes = tokio::fs::read(audio)
        .await
        .map_err(|e| ScribeError::msg(e.to_string()))?;
    let name = audio
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "audio.mp3".into());
    let file = reqwest::multipart::Part::bytes(bytes).file_name(name);
    let form = reqwest::multipart::Form::new()
        .text("text", text.to_string())
        .part("file", file);
    let http = reqwest::Client::builder()
        .user_agent(format!("sing-along-studio/{}", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(30))
        .timeout(std::time::Duration::from_secs(900))
        .build()
        .expect("HTTP client");
    let response = http
        .post(format!("{}/v1/forced-alignment", base_url))
        .header("xi-api-key", key)
        .multipart(form)
        .send()
        .await
        .map_err(|e| {
            ScribeError::msg(format!(
                "החיבור ל-ElevenLabs נכשל: {}",
                e.to_string().replace(key, "***")
            ))
        })?;
    let status = response.status().as_u16();
    let body = response
        .text()
        .await
        .map_err(|e| ScribeError::msg(e.to_string()))?;
    if !(200..300).contains(&status) {
        return Err(friendly_error(status, &body));
    }
    let parsed: Value = serde_json::from_str(&body).map_err(|_| {
        ScribeError::http(
            status,
            body.clone(),
            "התשובה של ElevenLabs (forced alignment) לא הייתה בפורמט צפוי.",
        )
    })?;
    parse_forced_alignment(&parsed).map_err(|e| ScribeError::http(status, body, e.message))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_only() {
        let v: Value = serde_json::from_str(
            r#"{"language_code":"eng","audio_duration_secs":151.56,"words":[
                {"text":"Listen,","start":6.14,"end":6.78,"type":"word"},
                {"text":" ","start":6.78,"end":6.92,"type":"spacing"},
                {"text":"(music)","start":7.0,"end":8.0,"type":"audio_event"},
                {"text":"baby.","start":6.92,"end":7.72,"type":"word"}]}"#,
        )
        .unwrap();
        let t = parse_response(&v).unwrap();
        assert_eq!(
            t.words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(),
            vec!["Listen,", "baby."]
        );
        assert_eq!(t.audio_seconds, 151.56);
        assert_eq!(t.raw, v); // the spacing and audio events stay in the stored copy
        assert!(parse_response(&serde_json::json!({"nope": 1})).is_err());
    }

    #[test]
    fn cost_is_per_hour_of_audio() {
        assert!((cost_usd(3600.0) - 0.22).abs() < 1e-12);
        assert!((cost_usd(151.56) - 0.009262).abs() < 1e-5);
        assert!((price_per_hour(0) - 0.22).abs() < 1e-12);
        assert!((price_per_hour(50) - 0.264).abs() < 1e-12);
        assert!((cost_usd_with_keyterms(3600.0, 50) - 0.264).abs() < 1e-12);
        // More than 100 keyterms triggers ElevenLabs' 20-second minimum billable duration
        assert!((cost_usd_with_keyterms(5.0, 50) - 5.0 / 3600.0 * 0.264).abs() < 1e-12);
        assert!((cost_usd_with_keyterms(5.0, 101) - 20.0 / 3600.0 * 0.264).abs() < 1e-12);
    }

    #[test]
    fn extract_keyterms_deduplicates_cleans_and_enforces_limits() {
        let verses = vec![
            "הָבָה נרימה\nנס ואבוקה - שיר-החנוכה!".to_string(),
            "Ain't a [bad] {song} <tag> \\hello\\ don't ain't".to_string(),
            "a".repeat(60),
        ];
        let terms = extract_keyterms(&verses);
        assert_eq!(
            terms,
            vec![
                "הבה",
                "נרימה",
                "נס",
                "ואבוקה",
                "שיר",
                "החנוכה",
                "Ain't",
                "bad",
                "song",
                "tag",
                "hello",
                "don't",
            ]
        );
        // Never exceeds MAX_KEYTERMS
        let huge = vec![(0..1500)
            .map(|i| format!("word{:04}", i))
            .collect::<Vec<_>>()
            .join(" ")];
        assert_eq!(extract_keyterms(&huge).len(), MAX_KEYTERMS);
    }

    #[tokio::test]
    async fn transcribe_sends_keyterms_as_repeated_multipart_fields() {
        use axum::{extract::Multipart, routing::post, Router};
        use std::sync::{Arc, Mutex};

        let received = Arc::new(Mutex::new(Vec::<String>::new()));
        let captured = received.clone();
        let app = Router::new().route(
            "/v1/speech-to-text",
            post(move |mut mp: Multipart| {
                let captured = captured.clone();
                async move {
                    while let Ok(Some(field)) = mp.next_field().await {
                        if field.name() == Some("keyterms") {
                            if let Ok(text) = field.text().await {
                                captured.lock().unwrap().push(text);
                            }
                        }
                    }
                    r#"{"language_code":"heb","audio_duration_secs":10.0,"words":[{"text":"שלום","start":1.0,"end":1.5,"type":"word"}]}"#
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let dir = tempfile::tempdir().unwrap();
        let audio = dir.path().join("test.wav");
        std::fs::write(&audio, b"fake").unwrap();

        let keyterms = vec!["שלום".to_string(), "עולם".to_string()];
        let t = transcribe_at(
            &format!("http://{}", addr),
            "test-key",
            &audio,
            Some("heb"),
            &keyterms,
        )
        .await
        .unwrap();
        assert_eq!(t.words.len(), 1);
        assert_eq!(*received.lock().unwrap(), keyterms);
    }

    #[test]
    fn alignment_text_joins_single_line_and_strips_niqqud_and_lone_punctuation() {
        let verses = vec![
            "הָבָה נרימה\nנס ואבוקה -".to_string(),
            "שיר-החנוכה.\n\n...".to_string(),
        ];
        assert_eq!(alignment_text(&verses), "הבה נרימה נס ואבוקה שיר-החנוכה.");
        assert!((forced_alignment_cost_usd(3600.0) - 0.20).abs() < 1e-12);
    }

    #[test]
    fn parse_forced_alignment_reads_words_and_skips_spacing() {
        let v: Value = serde_json::from_str(
            r#"{"loss":0.18,"words":[
                {"text":"Hello","start":1.0,"end":1.4,"loss":0.1},
                {"text":" ","start":1.4,"end":1.5,"loss":0.0},
                {"text":"world!","start":1.5,"end":2.1,"loss":0.25}
            ]}"#,
        )
        .unwrap();
        let fa = parse_forced_alignment(&v).unwrap();
        assert_eq!(fa.words.len(), 2);
        assert_eq!(fa.words[0].text, "Hello");
        assert_eq!(fa.words[1].text, "world!");
        assert!((fa.loss - 0.18).abs() < 1e-12);
        assert!((fa.audio_seconds - 2.1).abs() < 1e-12);
        assert!(parse_forced_alignment(&serde_json::json!({"nope": 1})).is_err());
    }

    #[test]
    fn parse_forced_alignment_trims_stray_char_across_long_break_without_touching_held_or_shattered_words(
    ) {
        let mk_char =
            |t: &str, s: f64, e: f64| serde_json::json!({"text": t, "start": s, "end": e});
        let v = serde_json::json!({
            "loss": 2.1,
            "characters": [
                // "הללי" 151.78..152.78 + space
                mk_char("ה", 151.78, 152.04),
                mk_char("ל", 152.04, 152.14),
                mk_char("ל", 152.52, 152.62),
                mk_char("י", 152.62, 152.78),
                mk_char(" ", 152.78, 153.58),
                // "אודה": leading 'א' stuck at 154.30 on an unscripted "אהה", rest at 179.28..180.14
                mk_char("א", 154.30, 154.40),
                mk_char("ו", 179.28, 179.58),
                mk_char("ד", 179.58, 179.64),
                mk_char("ה", 179.68, 180.14),
                mk_char(" ", 180.14, 180.20),
                // "לאלי" 180.20..181.38 + space
                mk_char("ל", 180.20, 180.30),
                mk_char("א", 180.30, 181.04),
                mk_char("ל", 181.04, 181.16),
                mk_char("י", 181.16, 181.38),
                mk_char(" ", 181.38, 181.90),
                // 2-letter word "כל" split 1+1 across a 14.8 s break; 'ל' sits right before next word
                mk_char("כ", 181.92, 182.04),
                mk_char("ל", 196.82, 196.90),
                mk_char(" ", 196.90, 196.94),
                // "עוד" 196.94..197.40 + space
                mk_char("ע", 196.94, 197.10),
                mk_char("ו", 197.10, 197.25),
                mk_char("ד", 197.25, 197.40),
                mk_char(" ", 197.40, 198.00),
                // Held singing note <= 6 s ("תביאו" 198.00..203.00 with 4.5 s internal hold): must NOT trim
                mk_char("ת", 198.00, 198.20),
                mk_char("ב", 198.20, 198.30),
                mk_char("י", 202.80, 202.88),
                mk_char("א", 202.88, 202.94),
                mk_char("ו", 202.94, 203.00),
                mk_char(" ", 203.00, 203.10),
                // Shattered 3-cluster word ("גלגל" 203.10..235.74): must NOT trim
                mk_char("ג", 203.10, 203.12),
                mk_char("ל", 210.00, 210.10),
                mk_char("ג", 210.10, 210.14),
                mk_char("ל", 235.70, 235.74),
            ],
            "words": [
                {"text": "הללי", "start": 151.78, "end": 152.78, "loss": 2.0},
                {"text": " ", "start": 152.78, "end": 153.58, "loss": 2.0},
                {"text": "אודה", "start": 154.30, "end": 180.14, "loss": 3.15},
                {"text": " ", "start": 180.14, "end": 180.20, "loss": 2.0},
                {"text": "לאלי", "start": 180.20, "end": 181.38, "loss": 2.0},
                {"text": " ", "start": 181.38, "end": 181.90, "loss": 2.0},
                {"text": "כל", "start": 181.92, "end": 196.90, "loss": 2.35},
                {"text": " ", "start": 196.90, "end": 196.94, "loss": 2.0},
                {"text": "עוד", "start": 196.94, "end": 197.40, "loss": 1.8},
                {"text": " ", "start": 197.40, "end": 198.00, "loss": 2.0},
                {"text": "תביאו", "start": 198.00, "end": 203.00, "loss": 1.9},
                {"text": " ", "start": 203.00, "end": 203.10, "loss": 2.0},
                {"text": "גלגל", "start": 203.10, "end": 235.74, "loss": 5.3},
            ]
        });
        let fa = parse_forced_alignment(&v).unwrap();
        assert_eq!(fa.words.len(), 7);
        // "אודה" snapped from 154.30 to 179.28..180.14
        assert!(
            (fa.words[1].start - 179.28).abs() < 1e-9,
            "{:?}",
            fa.words[1]
        );
        assert!((fa.words[1].end - 180.14).abs() < 1e-9, "{:?}", fa.words[1]);
        // "כל" snapped from 181.92 to 196.82..196.90 (closer to "עוד" at 196.94 than to "לאלי" at 181.38)
        assert!(
            (fa.words[3].start - 196.82).abs() < 1e-9,
            "{:?}",
            fa.words[3]
        );
        assert!((fa.words[3].end - 196.90).abs() < 1e-9, "{:?}", fa.words[3]);
        // "תביאו" (5.0 s held note) untouched
        assert!(
            (fa.words[5].start - 198.00).abs() < 1e-9,
            "{:?}",
            fa.words[5]
        );
        assert!((fa.words[5].end - 203.00).abs() < 1e-9, "{:?}", fa.words[5]);
        // "גלגל" (3 scattered clusters) untouched so quality validation flags it as stretched
        assert!(
            (fa.words[6].start - 203.10).abs() < 1e-9,
            "{:?}",
            fa.words[6]
        );
        assert!((fa.words[6].end - 235.74).abs() < 1e-9, "{:?}", fa.words[6]);
    }

    #[tokio::test]
    async fn force_align_sends_file_and_text_fields() {
        use axum::{extract::Multipart, routing::post, Router};
        use std::sync::{Arc, Mutex};

        let received = Arc::new(Mutex::new(String::new()));
        let captured = received.clone();
        let app = Router::new().route(
            "/v1/forced-alignment",
            post(move |mut mp: Multipart| {
                let captured = captured.clone();
                async move {
                    while let Ok(Some(field)) = mp.next_field().await {
                        if field.name() == Some("text") {
                            if let Ok(text) = field.text().await {
                                *captured.lock().unwrap() = text;
                            }
                        }
                    }
                    r#"{"loss":0.12,"words":[{"text":"שלום","start":1.0,"end":1.5,"loss":0.1},{"text":"עולם","start":1.6,"end":2.1,"loss":0.14}]}"#
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let dir = tempfile::tempdir().unwrap();
        let audio = dir.path().join("test.wav");
        std::fs::write(&audio, b"fake").unwrap();

        let fa = force_align_at(&format!("http://{}", addr), "test-key", &audio, "שלום עולם")
            .await
            .unwrap();
        assert_eq!(*received.lock().unwrap(), "שלום עולם");
        assert_eq!(fa.words.len(), 2);
    }

    #[test]
    fn errors_are_explained() {
        let e401 = friendly_error(401, "{}");
        assert!(e401.message.contains("מפתח"));
        assert_eq!(e401.http_status, Some(401));
        assert!(friendly_error(
            422,
            r#"{"detail":{"status":"quota_exceeded","message":"x"}}"#
        )
        .message
        .contains("מכסת"));
        assert!(friendly_error(500, r#"{"detail":{"message":"boom"}}"#)
            .message
            .contains("boom"));
    }
}
