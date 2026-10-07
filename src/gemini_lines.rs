//! AI verse, line and word timing for a song whose audio is a karaoke track (no lead singer), using a version of the song
//! *with* the singer: Gemini hears when each word is sung there, and the karaoke track supplies the timeline.
//!
//! What was measured (Oct 2026, one song, against hand-made word times and the karaoke video's highlighting, see
//! CLAUDE.md): the karaoke track alone has no voice, so asking the model to listen to it only produced guesses; watching a
//! karaoke video's colored-in lyrics reached ~0.15-0.3 s; sending the karaoke clip and the matching singer clip together
//! reached ~0.08-0.2 s (worst words 0.3-0.5 s) at a fraction of the cost, and the owner found it good enough. More frames,
//! shorter clips (per line), phase-shifted runs and whole-song requests did not beat it.
//!
//! The two recordings are first lined up by their music without AI (`sync::find_offset`: karaoke tracks follow the
//! original's tempo, so one shift fits the whole song). Then:
//! 1. Coarse: overlapping 20 s windows of the singer version; Gemini lists the words it hears. They are aligned to the
//!    lyrics by order (`align`, Needleman-Wunsch), which places each verse without trusting stored verse times.
//! 2. Fine: per verse, the karaoke clip and the singer clip that plays in sync with it, with the verse's numbered words.
//! Words given the same moment are spread apart (`spread_ties`) so they never light up together. About 7 cents for a
//! 3-minute song.

use std::path::Path;

use base64::Engine;
use futures_util::stream::{self, StreamExt};
use serde_json::{json, Map, Value};

use crate::gemini::{self, Client, GeminiError};
use crate::gemini_timing::parse_timestamp;
use crate::py;
use crate::sync;

const WINDOW_SECONDS: f64 = 20.0;
const WINDOW_STEP_SECONDS: f64 = 16.0;
/// Words this close to a window's edge are left to the neighboring window, which hears them whole
const WINDOW_EDGE_SECONDS: f64 = 2.0;
/// Requests sent at the same time
const PARALLEL_REQUESTS: usize = 4;
/// Extra audio before and after a verse's range in the fine pass
const VERSE_MARGIN_SECONDS: f64 = 1.0;
/// A word with no usable end lasts this long (or until the next word)
const DEFAULT_WORD_SECONDS: f64 = 0.6;
/// Words closer than this are treated as given the same moment and spread apart
const TIE_SECONDS: f64 = 0.08;
/// Below this share of the song agreeing on one shift, the recordings probably differ in tempo or structure
const MIN_AGREEMENT: f64 = 0.5;

fn coarse_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "words": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "word": {"type": "string", "description": "The word as sung"},
                        "start": {"type": "string", "description": "MM:SS.ss from the start of the clip when it starts being sung"},
                    },
                    "required": ["word", "start"],
                },
            },
        },
        "required": ["words"],
    })
}

fn fine_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "words": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "n": {"type": "integer", "description": "The word number"},
                        "word": {"type": "string"},
                        "start": {"type": "string", "description": "MM:SS.ss from the start of recording 1 when the word starts"},
                        "end": {"type": "string", "description": "MM:SS.ss from the start of recording 1 when the word ends"},
                    },
                    "required": ["n", "word", "start", "end"],
                },
            },
        },
        "required": ["words"],
    })
}

pub fn coarse_prompt(clip_seconds: f64, lyrics: &str) -> String {
    format!(
        "This is a {:.0}-second clip of a song with a lead singer. List, in order, every word the singer starts singing \
         in this clip, with the moment it starts as MM:SS.ss from the start of the clip. Do not list words that were already \
         being sung when the clip starts. The song's lyrics are below, so you can spell the words as written there; list \
         only words actually sung in this clip.\n\nLyrics:\n{}",
        clip_seconds, lyrics
    )
}

pub fn fine_prompt(lines: &[Vec<String>], clip_seconds: f64) -> String {
    let mut n = 0;
    let rows: Vec<String> = lines
        .iter()
        .enumerate()
        .map(|(i, words)| {
            let numbered: Vec<String> = words.iter().map(|w| {
                n += 1;
                format!("{}:{}", n, w)
            }).collect();
            format!("Line {}: {}", i + 1, numbered.join("  "))
        })
        .collect();
    format!(
        "Recording 1 is a {:.1}-second clip of a KARAOKE version of a song (the backing track without the lead singer). \
         Recording 2 is the matching clip of the song WITH the singer; it runs in sync with recording 1. They contain this \
         verse (possibly also the end of the previous part or the start of the next; ignore those). Its words, \
         numbered:\n\n{}\n\nUse the singer in recording 2 to hear when each word is sung. For every numbered word, report \
         the moment it starts and the moment it ends, as MM:SS.ss measured from the start of recording 1.",
        clip_seconds,
        rows.join("\n")
    )
}

/// Lowercase letters, digits and apostrophes: how words are compared between the screen and the lyrics.
fn normalize(word: &str) -> String {
    word.to_lowercase().replace('’', "'").chars().filter(|c| c.is_alphanumeric() || *c == '\'').collect()
}

/// Align the words seen on screen (in time order) to the lyrics' words (Needleman-Wunsch: +2 for a match, -1 for a
/// mismatch or a gap). Returns, per lyrics word, the time of the screen word matched to it.
pub fn align(seen: &[(f64, String)], lyrics: &[String]) -> Vec<Option<f64>> {
    let x: Vec<String> = seen.iter().map(|(_, w)| normalize(w)).collect();
    let y: Vec<String> = lyrics.iter().map(|w| normalize(w)).collect();
    let (n, m) = (x.len(), y.len());
    let pair = |i: usize, j: usize| if x[i] == y[j] && !y[j].is_empty() { 2 } else { -1 };
    let mut score = vec![vec![0i32; m + 1]; n + 1];
    for (i, row) in score.iter_mut().enumerate() {
        row[0] = -(i as i32);
    }
    for j in 0..=m {
        score[0][j] = -(j as i32);
    }
    for i in 1..=n {
        for j in 1..=m {
            score[i][j] = (score[i - 1][j - 1] + pair(i - 1, j - 1)).max(score[i - 1][j] - 1).max(score[i][j - 1] - 1);
        }
    }
    let mut out = vec![None; m];
    let (mut i, mut j) = (n, m);
    while i > 0 && j > 0 {
        if score[i][j] == score[i - 1][j - 1] + pair(i - 1, j - 1) {
            if pair(i - 1, j - 1) > 0 {
                out[j - 1] = Some(seen[i - 1].0);
            }
            i -= 1;
            j -= 1;
        } else if score[i][j] == score[i - 1][j] - 1 {
            i -= 1;
        } else {
            j -= 1;
        }
    }
    out
}

/// The part of the video searched for each verse in the fine pass: from the end of the previous verse to the start of the
/// next (as found by the coarse pass), widened to the verse's own coarse words. Verses the coarse pass missed get the gap
/// between their neighbors.
pub fn verse_ranges(coarse: &[Vec<Option<f64>>], duration: f64) -> Vec<(f64, f64)> {
    let first = |v: &Vec<Option<f64>>| v.iter().flatten().copied().reduce(f64::min);
    let last = |v: &Vec<Option<f64>>| v.iter().flatten().copied().reduce(f64::max);
    (0..coarse.len())
        .map(|i| {
            let prev_end = (0..i).rev().find_map(|k| last(&coarse[k])).unwrap_or(0.0);
            let next_start = (i + 1..coarse.len()).find_map(|k| first(&coarse[k])).unwrap_or(duration);
            let mut from = prev_end;
            let mut to = next_start;
            if let (Some(a), Some(b)) = (first(&coarse[i]), last(&coarse[i])) {
                from = from.min(a - 2.0);
                to = to.max(b + 3.0);
            }
            ((from - VERSE_MARGIN_SECONDS).max(0.0), (to + VERSE_MARGIN_SECONDS).min(duration))
        })
        .collect()
}

/// One verse's words as the fine pass reported them (times from the start of the clip, which plays `range`): song times
/// (start, end) per word, None where unusable.
fn parse_fine(raw: &str, word_count: usize, range: (f64, f64)) -> Option<Vec<Option<(f64, Option<f64>)>>> {
    let value: Value = serde_json::from_str(raw).ok()?;
    let entries = value.get("words")?.as_array()?;
    let mut out = vec![None; word_count];
    for e in entries {
        let Some(n) = e.get("n").and_then(Value::as_i64).filter(|n| *n >= 1 && *n as usize <= word_count) else { continue };
        let Some(start) = e.get("start").and_then(parse_timestamp).map(|t| range.0 + t).filter(|t| *t >= range.0 - 0.5 && *t <= range.1 + 0.5) else { continue };
        let end = e.get("end").and_then(parse_timestamp).map(|t| range.0 + t).filter(|t| *t > start);
        out[n as usize - 1] = Some((start, end));
    }
    out.iter().any(Option::is_some).then_some(out)
}

fn round2(x: f64) -> f64 {
    py::round_to(x, 2)
}

/// Word starts for a verse: times that go backwards are dropped, and missing words are spread between their timed
/// neighbors by length. None if no word of the verse is usable.
fn fill_starts(found: &[Option<(f64, Option<f64>)>], words: &[String], not_before: f64) -> Option<Vec<f64>> {
    let mut starts: Vec<Option<f64>> = Vec::with_capacity(found.len());
    let mut last = not_before;
    for f in found {
        match f {
            Some((s, _)) if *s >= last => {
                starts.push(Some(*s));
                last = *s;
            }
            _ => starts.push(None),
        }
    }
    let known: Vec<usize> = (0..starts.len()).filter(|&i| starts[i].is_some()).collect();
    let (&first, &final_known) = (known.first()?, known.last()?);
    let weight = |i: usize| words[i].chars().count().max(1) as f64;
    // Before the first and after the last timed word: about a third of a second per word
    for i in (0..first).rev() {
        starts[i] = Some(starts[i + 1].unwrap() - 0.35);
    }
    for i in final_known + 1..starts.len() {
        starts[i] = Some(starts[i - 1].unwrap() + 0.35);
    }
    for w in known.windows(2) {
        let (a, b) = (w[0], w[1]);
        let (ta, tb) = (starts[a].unwrap(), starts[b].unwrap());
        let total: f64 = (a..b).map(weight).sum();
        let mut at = ta;
        for i in a + 1..b {
            at += (tb - ta) * weight(i - 1) / total;
            starts[i] = Some(at);
        }
    }
    Some(starts.into_iter().map(|s| s.unwrap().max(not_before)).collect())
}

fn add_usage(total: &mut Map<String, Value>, usage: &Value) {
    for key in ["promptTokenCount", "candidatesTokenCount", "thoughtsTokenCount", "totalTokenCount"] {
        let add = usage.get(key).and_then(Value::as_i64).unwrap_or(0);
        let now = total.get(key).and_then(Value::as_i64).unwrap_or(0);
        total.insert(key.into(), json!(now + add));
    }
    if let Some(Value::Array(details)) = usage.get("promptTokensDetails") {
        if let Value::Array(list) = total.entry("promptTokensDetails").or_insert_with(|| json!([])) {
            list.extend(details.iter().cloned());
        }
    }
}

fn split_verse(text: &str) -> Vec<Vec<String>> {
    text.split('\n')
        .map(py::strip)
        .filter(|l| !l.is_empty())
        .map(|l| l.split_whitespace().map(String::from).collect())
        .collect()
}


/// Words given (almost) the same moment are spread evenly up to the next word's time (at most 0.3 s apart), so the
/// highlight moves word by word instead of jumping over several at once.
fn spread_ties(starts: &mut [f64], next: Option<f64>) {
    let mut i = 0;
    while i < starts.len() {
        let mut j = i;
        while j + 1 < starts.len() && starts[j + 1] - starts[i] < TIE_SECONDS {
            j += 1;
        }
        if j > i {
            let count = (j - i + 1) as f64;
            let limit = starts.get(j + 1).copied().or(next).unwrap_or(starts[i] + 0.3 * count);
            let step = ((limit - starts[i]) / count).clamp(0.0, 0.3);
            for q in i + 1..=j {
                starts[q] = starts[i] + step * (q - i) as f64;
            }
        }
        i = j + 1;
    }
}

fn audio_part(x: &[f32], from: f64, to: f64) -> Value {
    let data = base64::engine::general_purpose::STANDARD.encode(sync::wav_clip(x, from, to));
    json!({"inline_data": {"mime_type": "audio/wav", "data": data}})
}

/// Ask Gemini; returns the answer's text and the usage to bill.
async fn ask(client: &Client, mut parts: Vec<Value>, prompt: String, schema: Value) -> Result<(Option<String>, Value), GeminiError> {
    parts.push(json!({"text": prompt}));
    let body = json!({
        "contents": [{"role": "user", "parts": parts}],
        "generationConfig": {
            "responseMimeType": "application/json",
            "responseJsonSchema": schema,
            "thinkingConfig": gemini::thinking_config(),
        },
    });
    let response = client.generate_content(&body).await?;
    Ok((gemini::response_text(&response), response.get("usageMetadata").cloned().unwrap_or(Value::Null)))
}

/// Time every verse, line and word of a karaoke track (`karaoke`, the song's own audio) with the help of a version of
/// the song with the singer (`singer`).
///
/// Result keys: `timings` (per verse {start_time, end_time}, nulls when it could not be timed), `lines` (per verse a list
/// of {text, start_time, end_time, words: [{text, start_time, end_time}]} or null), `warnings`, `cost`, `singer_offset`.
pub async fn time_with_singer(karaoke: &Path, singer: &Path, verses: &[String]) -> Result<Map<String, Value>, GeminiError> {
    let verses: Vec<Vec<Vec<String>>> = verses.iter().map(|v| split_verse(v)).collect();
    if verses.iter().all(Vec::is_empty) {
        return Err(GeminiError("אין מילים לתזמון. הוסף מילים קודם.".into()));
    }
    let client = Client::new(gemini::api_key()?);
    let (karaoke, singer) = (karaoke.to_path_buf(), singer.to_path_buf());
    let decoded = tokio::task::spawn_blocking(move || -> Result<_, String> {
        let k = sync::mono_16k(&crate::audio::decode(&karaoke).map_err(|e| format!("קובץ השמע של השיר: {}", e))?);
        let s = sync::mono_16k(&crate::audio::decode(&singer).map_err(|e| format!("גרסת הזמר: {}", e))?);
        let offset = sync::find_offset(&k, &s);
        Ok((k, s, offset))
    })
    .await
    .map_err(|e| GeminiError(e.to_string()))?
    .map_err(GeminiError)?;
    let (k, s, offset) = decoded;
    let Some(offset) = offset else {
        return Err(GeminiError("לא הצלחתי להתאים את גרסת הזמר לגרסת הקריוקי (אחת ההקלטות קצרה מדי).".into()));
    };
    let mut warnings = Vec::new();
    if offset.agreement < MIN_AGREEMENT {
        warnings.push("גרסת הזמר וגרסת הקריוקי לא מתאימות היטב זו לזו (קצב או מבנה שונים), ולכן התזמון עלול להיות לא מדויק".to_string());
    }
    crate::log::info(&format!("word timing: singer = karaoke {:+.3} s (agreement {:.0} %)", offset.offset, offset.agreement * 100.0));
    let mut out = run(&client, &k, &s, offset.offset, &verses, warnings).await?;
    out.insert("singer_offset".into(), json!(offset.offset));
    Ok(out)
}

async fn run(client: &Client, k: &[f32], s: &[f32], offset: f64, verses: &[Vec<Vec<String>>], mut warnings: Vec<String>) -> Result<Map<String, Value>, GeminiError> {
    let mut usage = Map::new();
    let rate = sync::RATE as f64;
    let (duration, singer_duration) = (k.len() as f64 / rate, s.len() as f64 / rate);
    // The part of the karaoke timeline the singer version covers
    let (covered_from, covered_to) = ((-offset).max(0.0), (singer_duration - offset).min(duration));

    // 1. Coarse: overlapping windows of the singer version, words as heard
    let lyrics: String = verses.iter().map(|v| v.iter().map(|l| l.join(" ")).collect::<Vec<_>>().join("\n")).collect::<Vec<_>>().join("\n\n");
    let mut windows = Vec::new();
    let mut at = 0.0;
    while at < singer_duration - WINDOW_EDGE_SECONDS || windows.is_empty() {
        windows.push((at, (at + WINDOW_SECONDS).min(singer_duration)));
        at += WINDOW_STEP_SECONDS;
    }
    let (windows_ref, lyrics_ref) = (&windows, &lyrics);
    let answers: Vec<_> = stream::iter((0..windows.len()).map(|i| async move {
        let (a, b) = windows_ref[i];
        ((a, b), ask(client, vec![audio_part(s, a, b)], coarse_prompt(b - a, lyrics_ref), coarse_schema()).await)
    }))
    .buffered(PARALLEL_REQUESTS)
    .collect()
    .await;
    let mut seen: Vec<(f64, String)> = Vec::new();
    let mut failures = 0;
    let mut first_error = None;
    for ((a, b), answer) in answers {
        // One failed request (Google answers 5xx now and then) costs only its window: its neighbors overlap it
        let (text, used) = match answer {
            Ok(x) => x,
            Err(e) => {
                crate::log::warn(&format!("word timing: window {:.0}-{:.0} s failed: {}", a, b, e.0));
                failures += 1;
                first_error.get_or_insert(e);
                continue;
            }
        };
        add_usage(&mut usage, &used);
        let lo = if a > 0.0 { WINDOW_EDGE_SECONDS } else { f64::NEG_INFINITY };
        let hi = if b < singer_duration { b - a - WINDOW_EDGE_SECONDS } else { f64::INFINITY };
        let words = text.and_then(|t| serde_json::from_str::<Value>(&t).ok()).and_then(|v| v.get("words").cloned());
        for w in words.as_ref().and_then(Value::as_array).into_iter().flatten() {
            let (Some(word), Some(t)) = (w.get("word").and_then(Value::as_str), w.get("start").and_then(parse_timestamp)) else { continue };
            if t >= lo && t < hi && t >= -0.5 && t <= b - a + 0.5 {
                seen.push((a + t - offset, word.to_string())); // as karaoke time
            }
        }
    }
    if failures == windows.len() {
        return Err(first_error.unwrap());
    }
    if failures > 0 {
        warnings.push(format!("{} מתוך {} קטעי ההקלטה נכשלו בסריקה הראשונה", failures, windows.len()));
    }
    seen.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap_or(std::cmp::Ordering::Equal));
    let lyric_words: Vec<String> = verses.iter().flatten().flatten().cloned().collect();
    let matched = align(&seen, &lyric_words);
    let mut coarse: Vec<Vec<Option<f64>>> = Vec::new();
    let mut k_at = 0;
    for v in verses {
        let n = v.iter().map(Vec::len).sum::<usize>();
        coarse.push(matched[k_at..k_at + n].to_vec());
        k_at += n;
    }

    // 2. Fine: each verse's karaoke clip with the singer clip that plays in sync with it, and its numbered words
    let ranges: Vec<(f64, f64)> = verse_ranges(&coarse, duration).into_iter().map(|(a, b)| (a.max(covered_from), b.min(covered_to))).collect();
    let ranges_ref = &ranges;
    let fine: Vec<_> = stream::iter((0..verses.len()).map(|i| async move {
        let (a, b) = ranges_ref[i];
        if verses[i].is_empty() || b - a < 1.0 {
            return Ok((None, Value::Null));
        }
        let parts = vec![
            json!({"text": "Recording 1 (karaoke):"}),
            audio_part(k, a, b),
            json!({"text": "Recording 2 (with singer):"}),
            audio_part(s, a + offset, b + offset),
        ];
        ask(client, parts, fine_prompt(&verses[i], b - a), fine_schema()).await
    }))
    .buffered(PARALLEL_REQUESTS)
    .collect()
    .await;

    // 3. Assemble: words in order across the whole song, lines and verses from their words
    let mut timings = Vec::new();
    let mut lines_out = Vec::new();
    let mut not_before = 0.0;
    let mut timed_verses: Vec<Option<(Vec<Vec<f64>>, Vec<Vec<f64>>)>> = Vec::new();
    for (i, (lines, answer)) in verses.iter().zip(fine).enumerate() {
        let (text, used) = match answer {
            Ok(x) => x,
            Err(e) => {
                crate::log::warn(&format!("word timing: verse {} ({:.0}-{:.0} s) failed: {}", i + 1, ranges[i].0, ranges[i].1, e.0));
                (None, Value::Null)
            }
        };
        add_usage(&mut usage, &used);
        let words: Vec<String> = lines.iter().flatten().cloned().collect();
        let found = text.and_then(|t| parse_fine(&t, words.len(), ranges[i]));
        let mut starts = found.as_ref().and_then(|f| fill_starts(f, &words, not_before));
        if let Some(st) = starts.as_mut() {
            spread_ties(st, None);
        }
        let Some(starts) = starts else {
            if !words.is_empty() {
                warnings.push(format!("בית {}: לא התקבל תזמון", i + 1));
            }
            timed_verses.push(None);
            continue;
        };
        let reported_ends: Vec<Option<f64>> = found.unwrap().iter().map(|f| f.and_then(|(_, e)| e)).collect();
        not_before = *starts.last().unwrap();
        let mut per_line_starts = Vec::new();
        let mut per_line_ends = Vec::new();
        let mut k = 0;
        for line in lines {
            let s: Vec<f64> = starts[k..k + line.len()].to_vec();
            let e: Vec<f64> = (0..line.len())
                .map(|j| {
                    let own = reported_ends[k + j].filter(|e| *e > s[j]).unwrap_or(s[j] + DEFAULT_WORD_SECONDS);
                    if j + 1 < line.len() { own.min(s[j + 1]).max(s[j]) } else { own }
                })
                .collect();
            per_line_starts.push(s);
            per_line_ends.push(e);
            k += line.len();
        }
        timed_verses.push(Some((per_line_starts, per_line_ends)));
    }
    // A verse ends when its last word does, but never after the next timed verse starts
    for i in 0..verses.len() {
        let Some((starts, ends)) = &timed_verses[i] else {
            timings.push(json!({"start_time": null, "end_time": null}));
            lines_out.push(Value::Null);
            continue;
        };
        let next_start = timed_verses[i + 1..].iter().flatten().next().map(|(s, _)| s[0][0]);
        let cap = |t: f64| next_start.map_or(t, |n| t.min(n - 0.1));
        let mut lines = Vec::new();
        for (li, line) in verses[i].iter().enumerate() {
            let words: Vec<Value> = line
                .iter()
                .enumerate()
                .map(|(j, w)| json!({"text": w, "start_time": round2(starts[li][j]), "end_time": round2(cap(ends[li][j]).max(starts[li][j]))}))
                .collect();
            let (ls, le) = (starts[li][0], cap(*ends[li].last().unwrap()).max(starts[li][0]));
            lines.push(json!({"text": line.join(" "), "start_time": round2(ls), "end_time": round2(le), "words": words}));
        }
        let start = starts[0][0];
        let end = cap(*ends.last().unwrap().last().unwrap()).max(start + 0.1);
        timings.push(json!({"start_time": round2(start), "end_time": round2(end)}));
        lines_out.push(Value::Array(lines));
    }
    let mut out = Map::new();
    out.insert("timings".into(), Value::Array(timings));
    out.insert("lines".into(), Value::Array(lines_out));
    out.insert("warnings".into(), json!(warnings));
    out.insert("cost".into(), Value::Object(gemini::compute_cost(&Value::Object(usage))));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn screen_words_are_matched_to_the_lyrics_in_order() {
        // The screen spells some words differently and the chorus repeats; order decides which repeat is which
        let seen: Vec<(f64, String)> = [(1.0, "Ain't"), (1.5, "no"), (2.0, "mountain"), (9.0, "Aint"), (9.4, "no"), (9.8, "valley")]
            .iter()
            .map(|(t, s)| (*t, s.to_string()))
            .collect();
        let lyrics = w("Ain't no mountain high Ain't no valley low");
        assert_eq!(align(&seen, &lyrics), vec![Some(1.0), Some(1.5), Some(2.0), None, None, Some(9.4), Some(9.8), None]);
    }

    #[test]
    fn a_verse_the_coarse_pass_missed_gets_the_gap_between_its_neighbors() {
        let coarse = vec![vec![Some(5.0), Some(14.0)], vec![None], vec![Some(20.0), None]];
        let r = verse_ranges(&coarse, 60.0);
        assert_eq!(r[1], (13.0, 21.0));
        assert_eq!(r[0], (0.0, 21.0));
        assert_eq!(r[2], (13.0, 60.0));
    }

    #[test]
    fn missing_or_backward_words_are_spread_between_timed_ones() {
        let found = vec![Some((10.0, None)), None, Some((9.0, None)), Some((12.0, Some(12.5)))];
        let starts = fill_starts(&found, &w("ab cd ef gh"), 0.0).unwrap();
        assert_eq!(starts[0], 10.0);
        assert!((starts[1] - 10.666).abs() < 0.01 && (starts[2] - 11.333).abs() < 0.01);
        assert_eq!(starts[3], 12.0);
        assert!(fill_starts(&[None, None], &w("a b"), 0.0).is_none());
    }

    #[test]
    fn words_given_the_same_moment_are_spread_apart() {
        let mut t = vec![8.8, 8.8, 8.8, 9.6];
        spread_ties(&mut t, None);
        assert_eq!(t[0], 8.8);
        assert!((t[1] - 9.067).abs() < 0.01 && (t[2] - 9.333).abs() < 0.01 && t[3] == 9.6, "{:?}", t);
        // At most 0.3 s apart when the next word is far away
        let mut t = vec![1.0, 1.0];
        spread_ties(&mut t, Some(5.0));
        assert_eq!(t, vec![1.0, 1.3]);
    }
}
