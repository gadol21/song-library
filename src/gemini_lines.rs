//! AI line and word timing for karaoke highlighting: Gemini listens to one short clip per verse and reports when each
//! line and each word is sung.
//!
//! Why per verse: asking for the whole song in one go drifted by seconds (a first line reported at 0:01 that really
//! starts at 0:05, and later lines further off), and a request for every word of a whole song was refused with
//! upstream errors. A clip of one verse (the verse's own start and end, which the song already has, plus a second of
//! padding on each side) is small, cheap (about 0.5 cent each) and precise in relative terms. Its absolute scale is not:
//! the same verse cut with different padding came back stretched by up to 10 % and shifted by a second. So the answer is
//! only used for the *shape* of the verse (where each line and word falls between the first word and the last), which two
//! independent runs agreed on to ~0.15 s, and is mapped linearly onto the verse's known start and end.

use std::path::Path;

use futures_util::stream::{self, StreamExt};
use serde_json::{json, Map, Value};

use crate::audio::{self, Pcm};
use crate::gemini::{self, Client, GeminiError};
use crate::gemini_timing::{format_timestamp, parse_timestamp};
use crate::py;

/// Seconds of audio around the verse that are sent along, so a verse starting right at its first word is not cut
const CLIP_PADDING_SECONDS: f64 = 1.0;
const CLIP_MP3_KBPS: u32 = 96;
/// Verses timed at the same time
const PARALLEL_VERSES: usize = 4;
/// Shortest span between the model's first and last word that is trusted to be scaled onto the verse
const MIN_SPAN_SECONDS: f64 = 0.5;

fn response_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "lines": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "line": {"type": "integer", "description": "The line number, as given in the lyrics"},
                        "start": {"type": "string", "description": "Timestamp in the clip (MM:SS.s) when the line's first word is sung"},
                        "end": {"type": "string", "description": "Timestamp in the clip (MM:SS.s) when the line's last word ends"},
                        "words": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "word": {"type": "string"},
                                    "start": {"type": "string", "description": "Timestamp in the clip (MM:SS.s) when the word starts"},
                                    "end": {"type": "string", "description": "Timestamp in the clip (MM:SS.s) when the word ends"},
                                },
                                "required": ["word", "start", "end"],
                            },
                        },
                    },
                    "required": ["line", "start", "end", "words"],
                },
            },
        },
        "required": ["lines"],
    })
}

pub fn build_prompt(lines: &[String], title: &str, artist: &str, clip_seconds: f64) -> String {
    let numbered = lines.iter().enumerate().map(|(i, l)| format!("{}. {}", i + 1, l)).collect::<Vec<_>>().join("\n");
    let about = [py::strip(title), py::strip(artist)].iter().filter(|p| !p.is_empty()).copied().collect::<Vec<_>>().join(" - ");
    let mut s = format!(
        "You are given a short audio clip ({} long) of a song that contains one verse. The verse's lines, numbered:\n\n{}\n\n",
        format_timestamp(clip_seconds),
        numbered
    );
    if !about.is_empty() {
        s.push_str(&format!("Song: {}\n\n", about));
    }
    s.push_str(
        "For every line report the time its first word starts and the time its last word ends, and also the start and \
         end of every individual word in the line, in the order the words are written. Give every time as a timestamp \
         from the START OF THIS CLIP in MM:SS.s format, with one digit after the seconds. Times must increase. \
         Return every line number.",
    );
    s
}

/// A timed unit (word or line) in seconds
type Span = (f64, f64);

/// What the model said for one verse, before it is mapped onto the verse: per line its span and its words' spans.
struct Heard {
    lines: Vec<(Span, Vec<Span>)>,
}

/// The model's JSON as one entry per verse line. None when a line is missing or its times are unusable.
fn parse_heard(raw: &str, words_per_line: &[usize]) -> Option<Heard> {
    let value: Value = serde_json::from_str(raw).ok()?;
    let entries = value.get("lines")?.as_array()?;
    let mut lines = Vec::new();
    for (i, &expected) in words_per_line.iter().enumerate() {
        let entry = entries.iter().find(|e| e.get("line").and_then(Value::as_i64) == Some(i as i64 + 1)).or_else(|| entries.get(i))?;
        let span = |e: &Value| -> Option<Span> {
            let (s, t) = (parse_timestamp(e.get("start")?)?, parse_timestamp(e.get("end")?)?);
            (s >= 0.0 && t >= s).then_some((s, t))
        };
        let line_span = span(entry)?;
        let mut words: Vec<Span> = entry.get("words").and_then(Value::as_array).map(|ws| ws.iter().filter_map(span).collect()).unwrap_or_default();
        // The words must be the line's words, in order; otherwise they are spread over the line by the caller
        if words.len() != expected || words.windows(2).any(|w| w[1].0 < w[0].0) {
            words.clear();
        }
        lines.push((line_span, words));
    }
    Some(Heard { lines })
}

fn round2(x: f64) -> f64 {
    py::round_to(x, 2)
}

/// Spread `count` words over a line by their lengths in letters (used when the model's words were unusable).
fn spread_words(span: Span, weights: &[usize]) -> Vec<Span> {
    let total: usize = weights.iter().map(|w| (*w).max(1)).sum();
    let mut at = span.0;
    weights
        .iter()
        .map(|w| {
            let len = (span.1 - span.0) * (*w).max(1) as f64 / total as f64;
            let out = (at, at + len);
            at += len;
            out
        })
        .collect()
}

/// Map what was heard onto the verse [verse_start, verse_end]: the first word lands on the verse's start and the last
/// word's end on its end. Times then never decrease and stay inside the verse.
fn anchor(heard: &Heard, line_words: &[Vec<String>], verse_start: f64, verse_end: Option<f64>) -> Vec<Value> {
    let weights: Vec<Vec<usize>> = line_words.iter().map(|ws| ws.iter().map(|w| w.chars().count()).collect()).collect();
    let spans: Vec<(Span, Vec<Span>)> = heard
        .lines
        .iter()
        .zip(&weights)
        .map(|((line, words), w)| (*line, if words.is_empty() { spread_words(*line, w) } else { words.clone() }))
        .collect();
    let first = spans.first().and_then(|(l, w)| w.first().map(|x| x.0).or(Some(l.0))).unwrap_or(0.0);
    let last = spans.iter().map(|(l, w)| w.last().map_or(l.1, |x| x.1.max(l.1))).fold(first, f64::max);
    let scale = match verse_end {
        Some(end) if end > verse_start && last - first >= MIN_SPAN_SECONDS => (end - verse_start) / (last - first),
        _ => 1.0,
    };
    let upper = verse_end.unwrap_or(f64::INFINITY);
    let map = |t: f64| (verse_start + (t - first) * scale).clamp(verse_start, upper);

    // Times only move forward: each start is at least the previous start, each end at least its start
    let mut cursor = verse_start;
    let mut out = Vec::new();
    for ((line, words), texts) in spans.iter().zip(line_words) {
        let mut timed_words = Vec::new();
        for (w, text) in words.iter().zip(texts) {
            let start = map(w.0).max(cursor);
            let end = map(w.1).max(start);
            cursor = start;
            timed_words.push(json!({"text": text, "start_time": round2(start), "end_time": round2(end)}));
        }
        let line_start = timed_words.first().and_then(|w| w["start_time"].as_f64()).unwrap_or_else(|| round2(map(line.0).max(cursor)));
        let line_end = timed_words.last().and_then(|w| w["end_time"].as_f64()).unwrap_or_else(|| round2(map(line.1)));
        out.push(json!({"text": texts.join(" "), "start_time": line_start, "end_time": line_end.max(line_start), "words": timed_words}));
    }
    out
}

fn mono_clip(pcm: &Pcm, from: f64, to: f64) -> Pcm {
    let frames = pcm.frames();
    let a = ((from.max(0.0) * pcm.rate as f64) as usize).min(frames);
    let b = ((to * pcm.rate as f64).ceil() as usize).clamp(a, frames);
    let ch = pcm.channels.max(1);
    let samples = (a..b).map(|f| pcm.samples[f * ch..(f + 1) * ch].iter().sum::<f32>() / ch as f32).collect();
    Pcm { rate: pcm.rate, channels: 1, samples }
}

fn add_usage(total: &mut Map<String, Value>, usage: &Value) {
    for key in ["promptTokenCount", "candidatesTokenCount", "thoughtsTokenCount", "totalTokenCount"] {
        let add = usage.get(key).and_then(Value::as_i64).unwrap_or(0);
        let now = total.get(key).and_then(Value::as_i64).unwrap_or(0);
        total.insert(key.into(), json!(now + add));
    }
    if let Some(Value::Array(details)) = usage.get("promptTokensDetails") {
        let list = total.entry("promptTokensDetails").or_insert_with(|| json!([]));
        if let Value::Array(list) = list {
            list.extend(details.iter().cloned());
        }
    }
}

/// One verse to time: its text and its known start and end in the song.
pub struct VerseInput {
    pub text: String,
    pub start: Option<f64>,
    pub end: Option<f64>,
}

fn split_lines(text: &str) -> Vec<String> {
    text.split('\n').map(|l| py::strip(l).to_string()).filter(|l| !l.is_empty()).collect()
}

/// Ask Gemini for one verse; the second value is the usage to bill. Ok(None): no usable answer.
async fn time_one(client: &Client, pcm: &Pcm, song_seconds: f64, verse: &VerseInput, title: &str, artist: &str) -> (Result<Option<Vec<Value>>, GeminiError>, Value) {
    let lines = split_lines(&verse.text);
    let Some(start) = verse.start.filter(|_| !lines.is_empty()) else { return (Ok(None), Value::Null) };
    let end = verse.end.filter(|e| *e > start);
    let (from, to) = ((start - CLIP_PADDING_SECONDS).max(0.0), (end.unwrap_or(start + 8.0) + CLIP_PADDING_SECONDS).min(song_seconds));
    let mp3 = match audio::encode_mp3(&mono_clip(pcm, from, to), CLIP_MP3_KBPS) {
        Ok(m) => m,
        Err(e) => return (Err(GeminiError(e)), Value::Null),
    };
    use base64::Engine;
    let data = base64::engine::general_purpose::STANDARD.encode(mp3);
    let line_words: Vec<Vec<String>> = lines.iter().map(|l| l.split_whitespace().map(String::from).collect()).collect();
    let words_per_line: Vec<usize> = line_words.iter().map(Vec::len).collect();
    let prompt = build_prompt(&lines, title, artist, to - from);
    let body = json!({
        "contents": [{"role": "user", "parts": [{"inline_data": {"mime_type": "audio/mp3", "data": data}}, {"text": prompt}]}],
        "generationConfig": {
            "responseMimeType": "application/json",
            "responseJsonSchema": response_schema(),
            "thinkingConfig": gemini::thinking_config(),
        },
    });
    let mut usage = Map::new();
    // An unusable answer is asked for once more
    for _ in 0..2 {
        let response = match client.generate_content(&body).await {
            Ok(r) => r,
            Err(e) => return (Err(e), Value::Object(usage)),
        };
        add_usage(&mut usage, response.get("usageMetadata").unwrap_or(&Value::Null));
        let heard = gemini::response_text(&response).and_then(|t| parse_heard(&t, &words_per_line));
        if let Some(heard) = heard {
            return (Ok(Some(anchor(&heard, &line_words, start, end))), Value::Object(usage));
        }
    }
    (Ok(None), Value::Object(usage))
}

/// Time the lines and words of every verse that has a start time. Result keys: `lines` (one entry per verse: a list of
/// {text, start_time, end_time, words: [{text, start_time, end_time}]} or null), `warnings`, `cost`.
pub async fn time_lines(audio_path: &Path, verses: &[VerseInput], title: &str, artist: &str) -> Result<Map<String, Value>, GeminiError> {
    let key = gemini::api_key()?;
    if !verses.iter().any(|v| v.start.is_some()) {
        return Err(GeminiError("תזמון שורות ומילים דורש שהבתים כבר מתוזמנים. תזמן את הבתים קודם.".into()));
    }
    let pcm = audio::decode(audio_path).map_err(GeminiError)?;
    let song_seconds = pcm.frames() as f64 / pcm.rate.max(1) as f64;
    let client = Client::new(key);

    let (client, pcm) = (&client, &pcm);
    let jobs = (0..verses.len()).map(|i| async move {
        let (result, used) = time_one(client, pcm, song_seconds, &verses[i], title, artist).await;
        (i, result, used)
    });
    let mut results: Vec<(usize, Result<Option<Vec<Value>>, GeminiError>, Value)> = stream::iter(jobs).buffer_unordered(PARALLEL_VERSES).collect().await;
    results.sort_by_key(|r| r.0);

    let mut usage = Map::new();
    let mut lines_out = Vec::new();
    let mut warnings = Vec::new();
    let mut first_error = None;
    for (i, result, used) in results {
        add_usage(&mut usage, &used);
        match result {
            Ok(Some(lines)) => lines_out.push(Value::Array(lines)),
            Ok(None) => {
                if verses[i].start.is_some() {
                    warnings.push(format!("בית {}: לא התקבל תזמון שורות", i + 1));
                }
                lines_out.push(Value::Null);
            }
            Err(e) => {
                first_error.get_or_insert(e);
                lines_out.push(Value::Null);
            }
        }
    }
    if lines_out.iter().all(Value::is_null) {
        if let Some(e) = first_error {
            return Err(e);
        }
    } else if first_error.is_some() {
        warnings.push("חלק מהבתים נכשלו בגלל שגיאה מ-Gemini".into());
    }
    let mut out = Map::new();
    out.insert("lines".into(), Value::Array(lines_out));
    out.insert("warnings".into(), json!(warnings));
    out.insert("cost".into(), Value::Object(gemini::compute_cost(&Value::Object(usage))));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn the_first_word_lands_on_the_verse_start_and_the_last_on_its_end() {
        // The model stretched the verse (its words span 1.0 - 11.0 s of the clip) but the verse is 5.0 - 15.0
        let raw = r#"{"lines": [
            {"line": 1, "start": "00:01.0", "end": "00:03.0", "words": [
                {"word": "Listen,", "start": "00:01.0", "end": "00:02.0"}, {"word": "baby", "start": "00:02.0", "end": "00:03.0"}]},
            {"line": 2, "start": "00:05.0", "end": "00:11.0", "words": [
                {"word": "Ain't", "start": "00:05.0", "end": "00:07.0"}, {"word": "no", "start": "00:07.0", "end": "00:08.0"},
                {"word": "mountain", "start": "00:08.0", "end": "00:11.0"}]}]}"#;
        let heard = parse_heard(raw, &[2, 3]).unwrap();
        let out = anchor(&heard, &[words("Listen, baby"), words("Ain't no mountain")], 5.0, Some(15.0));
        assert_eq!(out[0]["start_time"], json!(5.0));
        assert_eq!(out[0]["words"][1]["start_time"], json!(6.0));
        assert_eq!(out[1]["start_time"], json!(9.0));
        assert_eq!(out[1]["end_time"], json!(15.0));
        assert_eq!(out[1]["words"][2]["text"], json!("mountain"));
    }

    #[test]
    fn unusable_words_are_spread_over_the_line() {
        let raw = r#"{"lines": [{"line": 1, "start": "00:00.0", "end": "00:04.0", "words": [{"word": "x", "start": "00:00.0", "end": "00:01.0"}]}]}"#;
        let heard = parse_heard(raw, &[2]).unwrap();
        assert!(heard.lines[0].1.is_empty());
        let out = anchor(&heard, &[words("ab cd")], 0.0, Some(4.0));
        assert_eq!(out[0]["words"][1]["start_time"], json!(2.0));
    }

    #[test]
    fn a_missing_line_makes_the_verse_unusable() {
        assert!(parse_heard(r#"{"lines": []}"#, &[1]).is_none());
        assert!(parse_heard("not json", &[1]).is_none());
    }
}
