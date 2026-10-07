//! AI verse, line and word timing from a karaoke video (lyrics on screen, each word colored in as it is sung): Gemini
//! *watches* when every word is highlighted.
//!
//! Experiments on a real song against hand-made word times (see CLAUDE.md): the song's audio is usually an instrumental
//! karaoke track, so asking Gemini to *listen* for the words only produced guesses (1-3 s off, anchored to wherever
//! the clip began). Watching the video works, but only with more frames than the default 1 per second (5 fps: median
//! ~0.15 s; 1 fps: ~0.8 s late), and only for short ranges: a whole song in one request drifted and confused the repeated
//! choruses, and a word-level answer for a whole song did not come back at all. Hence two passes over one upload:
//!
//! 1. Coarse: overlapping 20 s windows. Gemini lists the words it sees highlighted, as written on screen (it does not
//!    have to know which repeat of a chorus it is in). The words are aligned to the lyrics by order (`align`), giving
//!    each verse's rough position (~0.4 s) without relying on the verse times the song already has.
//! 2. Fine: one request per verse over the range from the previous verse to the next, with the verse's numbered words.
//!
//! Requests point at parts of the uploaded file with `videoMetadata` start/end offsets; the times Gemini reports are
//! then video times (checked: relative times would have been off by the offset). About 20 cents for a 3-minute song.

use std::path::Path;

use futures_util::stream::{self, StreamExt};
use serde_json::{json, Map, Value};

use crate::gemini::{self, Client, GeminiError, UploadedFile};
use crate::gemini_timing::parse_timestamp;
use crate::py;

/// Frames per second Gemini samples from the video (its default, 1, is too coarse for words)
const FPS: u32 = 5;
const WINDOW_SECONDS: f64 = 20.0;
const WINDOW_STEP_SECONDS: f64 = 16.0;
/// Words this close to a window's edge are left to the neighboring window, which sees them whole
const WINDOW_EDGE_SECONDS: f64 = 2.0;
/// Requests sent at the same time
const PARALLEL_REQUESTS: usize = 4;
/// Extra video before and after a verse's range in the fine pass
const VERSE_MARGIN_SECONDS: f64 = 1.0;
/// A word with no usable end lasts this long (or until the next word)
const DEFAULT_WORD_SECONDS: f64 = 0.6;

const KARAOKE_INTRO: &str = "This is a karaoke video. The lyrics are shown on screen and each word is colored in (highlighted) as it should be sung. ";

fn coarse_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "words": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "word": {"type": "string", "description": "The word as written on screen"},
                        "start": {"type": "string", "description": "MM:SS.ss when its highlighting starts"},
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
                        "start": {"type": "string", "description": "MM:SS.ss when its highlighting starts"},
                        "end": {"type": "string", "description": "MM:SS.ss when its highlighting is complete"},
                    },
                    "required": ["n", "word", "start", "end"],
                },
            },
        },
        "required": ["words"],
    })
}

pub fn coarse_prompt() -> String {
    format!(
        "{}List, in order, every word whose highlighting STARTS during this part of the video, copied exactly as shown on \
         screen, with the moment its highlighting starts (its first letter starts changing color) as MM:SS.ss. Do not list \
         words that were already highlighted when this part starts or that are not highlighted by its end.",
        KARAOKE_INTRO
    )
}

pub fn fine_prompt(lines: &[Vec<String>]) -> String {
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
        "{}This part of the video contains this verse (it may also show the end of the previous verse or the start of the \
         next one; ignore those). Its words, numbered:\n\n{}\n\nThe words on screen may be spelled slightly differently. For \
         every numbered word, report the moment its highlighting starts (its first letter starts changing color) and the \
         moment its highlighting is complete, as MM:SS.ss.",
        KARAOKE_INTRO,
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

/// One verse's words as the fine pass reported them: (start, end) per word, None where unusable.
fn parse_fine(raw: &str, word_count: usize, range: (f64, f64)) -> Option<Vec<Option<(f64, Option<f64>)>>> {
    let value: Value = serde_json::from_str(raw).ok()?;
    let entries = value.get("words")?.as_array()?;
    let mut out = vec![None; word_count];
    for e in entries {
        let Some(n) = e.get("n").and_then(Value::as_i64).filter(|n| *n >= 1 && *n as usize <= word_count) else { continue };
        let Some(start) = e.get("start").and_then(parse_timestamp).filter(|t| *t >= range.0 - 0.5 && *t <= range.1 + 0.5) else { continue };
        let end = e.get("end").and_then(parse_timestamp).filter(|t| *t > start);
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

/// Ask about a part of the uploaded video; returns the answer's text and the usage to bill.
async fn ask(client: &Client, file: &UploadedFile, from: f64, to: f64, prompt: &str, schema: Value) -> Result<(Option<String>, Value), GeminiError> {
    let body = json!({
        "contents": [{"role": "user", "parts": [
            {
                "fileData": {"file_uri": file.uri, "mime_type": file.mime_type},
                "videoMetadata": {"startOffset": format!("{:.2}s", from), "endOffset": format!("{:.2}s", to), "fps": FPS},
            },
            {"text": prompt},
        ]}],
        "generationConfig": {
            "responseMimeType": "application/json",
            "responseJsonSchema": schema,
            "thinkingConfig": gemini::thinking_config(),
        },
    });
    let response = client.generate_content(&body).await?;
    Ok((gemini::response_text(&response), response.get("usageMetadata").cloned().unwrap_or(Value::Null)))
}

fn split_verse(text: &str) -> Vec<Vec<String>> {
    text.split('\n')
        .map(py::strip)
        .filter(|l| !l.is_empty())
        .map(|l| l.split_whitespace().map(String::from).collect())
        .collect()
}

/// Time every verse, line and word of a song from its karaoke video (`duration` seconds long).
///
/// Result keys: `timings` (per verse {start_time, end_time}, nulls when it could not be timed), `lines` (per verse a list
/// of {text, start_time, end_time, words: [{text, start_time, end_time}]} or null), `warnings`, `cost`.
pub async fn time_from_video(video: &Path, duration: f64, verses: &[String], title: &str, artist: &str) -> Result<Map<String, Value>, GeminiError> {
    let _ = (title, artist); // the screen shows the words; the song's name adds nothing
    let verses: Vec<Vec<Vec<String>>> = verses.iter().map(|v| split_verse(v)).collect();
    if verses.iter().all(Vec::is_empty) {
        return Err(GeminiError("אין מילים לתזמון. הוסף מילים קודם.".into()));
    }
    let key = gemini::api_key()?;
    let client = Client::new(key);
    let duration = if duration > 0.0 { duration } else { crate::audio::probe_duration(video) };
    if duration <= 0.0 {
        return Err(GeminiError("לא ניתן לקבוע את אורך הסרטון.".into()));
    }
    let file = client.upload(video, "video/mp4").await?;
    let file = match client.wait_until_active(file).await {
        Ok(f) => f,
        Err(e) => return Err(e),
    };
    let result = run(&client, &file, duration, &verses).await;
    client.delete_file(&file.name).await;
    result
}

async fn run(client: &Client, file: &UploadedFile, duration: f64, verses: &[Vec<Vec<String>>]) -> Result<Map<String, Value>, GeminiError> {
    let mut usage = Map::new();
    let mut warnings: Vec<String> = Vec::new();

    // 1. Coarse: overlapping windows, words as seen on screen
    let mut windows = Vec::new();
    let mut at = 0.0;
    while at < duration - WINDOW_EDGE_SECONDS || windows.is_empty() {
        windows.push((at, (at + WINDOW_SECONDS).min(duration)));
        at += WINDOW_STEP_SECONDS;
    }
    let prompt = coarse_prompt();
    let (windows_ref, prompt_ref) = (&windows, &prompt);
    let answers: Vec<_> = stream::iter((0..windows.len()).map(|i| async move {
        let (a, b) = windows_ref[i];
        ((a, b), ask(client, file, a, b, prompt_ref, coarse_schema()).await)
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
        let lo = if a > 0.0 { a + WINDOW_EDGE_SECONDS } else { f64::NEG_INFINITY };
        let hi = if b < duration { b - WINDOW_EDGE_SECONDS } else { f64::INFINITY };
        let words = text.and_then(|t| serde_json::from_str::<Value>(&t).ok()).and_then(|v| v.get("words").cloned());
        for w in words.as_ref().and_then(Value::as_array).into_iter().flatten() {
            let (Some(word), Some(t)) = (w.get("word").and_then(Value::as_str), w.get("start").and_then(parse_timestamp)) else { continue };
            if t >= lo && t < hi && t >= a - 0.5 && t <= b + 0.5 {
                seen.push((t, word.to_string()));
            }
        }
    }
    if failures == windows.len() {
        return Err(first_error.unwrap());
    }
    if failures > 0 {
        warnings.push(format!("{} מתוך {} קטעי הסרטון נכשלו בסריקה הראשונה", failures, windows.len()));
    }
    seen.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap_or(std::cmp::Ordering::Equal));
    let lyric_words: Vec<String> = verses.iter().flatten().flatten().cloned().collect();
    let matched = align(&seen, &lyric_words);
    let mut coarse: Vec<Vec<Option<f64>>> = Vec::new();
    let mut k = 0;
    for v in verses {
        let n = v.iter().map(Vec::len).sum::<usize>();
        coarse.push(matched[k..k + n].to_vec());
        k += n;
    }

    // 2. Fine: each verse in its own range, with its numbered words
    let ranges = verse_ranges(&coarse, duration);
    let ranges_ref = &ranges;
    let fine: Vec<_> = stream::iter((0..verses.len()).map(|i| async move {
        let (a, b) = ranges_ref[i];
        if verses[i].is_empty() {
            return Ok((None, Value::Null));
        }
        ask(client, file, a, b, &fine_prompt(&verses[i]), fine_schema()).await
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
        let starts = found.as_ref().and_then(|f| fill_starts(f, &words, not_before));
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
    out.insert("video_seconds".into(), json!(duration));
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
}
