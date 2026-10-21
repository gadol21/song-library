//! ElevenLabs Scribe v2: speech to text with a start and end time for every word.
//!
//! Used on the version of the song *with the singer*: the words come back with the moment the voice starts each one, to
//! within ~30 ms of the sound onset (measured on a test song). Timing a recording by asking a general language model to
//! listen (Gemini) was ~0.18 s off typically, and watching a karaoke video's highlighting 0.15-0.3 s, see CLAUDE.md.
//!
//! Known weak spot, handled in `word_timing`: in fast passages Scribe sometimes returns several words with almost the same
//! time, and once made up a squeezed repeat of a phrase.

use std::path::Path;

use serde_json::Value;

use crate::config;

/// Env var holding the key (the first one set wins)
pub const API_KEY_VARS: [&str; 2] = ["ELEVENLABS_API_KEY", "XI_API_KEY"];

/// Scribe v2 list price on the paid API plan (USD per hour of audio), given by the owner in Oct 2026
pub const PRICE_PER_HOUR_USD: f64 = 0.22;

/// What transcribing `audio_seconds` of audio costs
pub fn cost_usd(audio_seconds: f64) -> f64 {
    audio_seconds / 3600.0 * PRICE_PER_HOUR_USD
}

#[derive(Debug, Clone, PartialEq)]
pub struct Word {
    pub text: String,
    pub start: f64,
    pub end: f64,
}

#[derive(Debug)]
pub struct Transcript {
    pub words: Vec<Word>,
    pub audio_seconds: f64,
    /// The response body as ElevenLabs sent it (every field), kept with the song
    pub raw: Value,
}

#[derive(Debug)]
pub struct ScribeError(pub String);

fn base_url() -> String {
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
        ScribeError(
            "לא הוגדר מפתח ELEVENLABS_API_KEY (ראה .env.example). המפתח נדרש לתזמון המילים.".into(),
        )
    })
}

/// The words of a speech-to-text response (spacing and audio events like "(music)" are left out).
pub fn parse_response(v: &Value) -> Result<Transcript, ScribeError> {
    let words = v
        .get("words")
        .and_then(Value::as_array)
        .ok_or_else(|| ScribeError("התשובה של ElevenLabs לא הייתה בפורמט צפוי.".into()))?;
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
            format!("למפתח ElevenLabs חסרה הרשאה לתמלול: {}", message)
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
    ScribeError(text)
}

/// Transcribe a recording; `language` is a three-letter code ("heb", "eng") or None to detect it.
pub async fn transcribe(audio: &Path, language: Option<&str>) -> Result<Transcript, ScribeError> {
    let key = api_key()?;
    let bytes = tokio::fs::read(audio)
        .await
        .map_err(|e| ScribeError(e.to_string()))?;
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
    let http = reqwest::Client::builder()
        .user_agent(format!("sing-along-studio/{}", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(30))
        .timeout(std::time::Duration::from_secs(900))
        .build()
        .expect("HTTP client");
    let response = http
        .post(format!("{}/v1/speech-to-text", base_url()))
        .header("xi-api-key", &key)
        .multipart(form)
        .send()
        .await
        .map_err(|e| {
            ScribeError(format!(
                "החיבור ל-ElevenLabs נכשל: {}",
                e.to_string().replace(&key, "***")
            ))
        })?;
    let status = response.status().as_u16();
    let body = response
        .text()
        .await
        .map_err(|e| ScribeError(e.to_string()))?;
    if !(200..300).contains(&status) {
        return Err(friendly_error(status, &body));
    }
    parse_response(
        &serde_json::from_str(&body)
            .map_err(|_| ScribeError("התשובה של ElevenLabs לא הייתה בפורמט צפוי.".into()))?,
    )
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
    }

    #[test]
    fn errors_are_explained() {
        assert!(friendly_error(401, "{}").0.contains("מפתח"));
        assert!(friendly_error(
            422,
            r#"{"detail":{"status":"quota_exceeded","message":"x"}}"#
        )
        .0
        .contains("מכסת"));
        assert!(friendly_error(500, r#"{"detail":{"message":"boom"}}"#)
            .0
            .contains("boom"));
    }
}
