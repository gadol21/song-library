//! Pure UI domain logic for lyrics reconciliation, word-level timing fine-tuning,
//! audio cutting, automatic timing application, and transcript review.

use std::collections::HashMap;

use serde_json::{json, Map, Value};

use crate::py;
use crate::song::{Line, Verse, Word};
use crate::storage;

pub const WORD_LEAD_SECONDS: f64 = 0.2;
pub const MIN_KEPT_SECONDS: f64 = 5.0;

// ---------------------------------------------------------------------------
// Lyrics splitting & order-preserving verse reconciliation
// ---------------------------------------------------------------------------

pub fn normalize_verse_text(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn split_lyrics_into_verses(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if !current.is_empty() {
                out.push(current.join("\n"));
                current.clear();
            }
        } else {
            current.push(trimmed);
        }
    }
    if !current.is_empty() {
        out.push(current.join("\n"));
    }
    out
}

fn char_bigrams(text: &str) -> (HashMap<(char, char), usize>, usize) {
    let chars: Vec<char> = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .collect();
    if chars.len() < 2 {
        return (HashMap::new(), 0);
    }
    let mut counts = HashMap::new();
    for w in chars.windows(2) {
        *counts.entry((w[0], w[1])).or_insert(0) += 1;
    }
    (counts, chars.len() - 1)
}

pub fn dice_similarity(a: &str, b: &str) -> f64 {
    if a == b {
        return 1.0;
    }
    let (ca, ta) = char_bigrams(a);
    let (cb, tb) = char_bigrams(b);
    if ta == 0 || tb == 0 {
        return 0.0;
    }
    let mut overlap = 0usize;
    for (gram, na) in &ca {
        if let Some(nb) = cb.get(gram) {
            overlap += (*na).min(*nb);
        }
    }
    (2.0 * overlap as f64) / (ta + tb) as f64
}

pub fn reconcile_verses(old_verses: &[Verse], new_texts: &[String]) -> Vec<Verse> {
    const THRESHOLD: f64 = 0.4;
    let old_norm: Vec<String> = old_verses
        .iter()
        .map(|v| normalize_verse_text(v.text()))
        .collect();
    let n = old_norm.len();
    let m = new_texts.len();

    let mut score = vec![vec![0.0_f64; m + 1]; n + 1];
    for i in 1..=n {
        for j in 1..=m {
            let s = dice_similarity(&old_norm[i - 1], &new_texts[j - 1]);
            let diag = if s >= THRESHOLD {
                score[i - 1][j - 1] + s
            } else {
                0.0
            };
            score[i][j] = score[i - 1][j].max(score[i][j - 1]).max(diag);
        }
    }

    let mut matched = vec![None; m];
    let (mut i, mut j) = (n, m);
    while i > 0 && j > 0 {
        let s = dice_similarity(&old_norm[i - 1], &new_texts[j - 1]);
        if s >= THRESHOLD && (score[i][j] - (score[i - 1][j - 1] + s)).abs() < 1e-9 {
            matched[j - 1] = Some(i - 1);
            i -= 1;
            j -= 1;
        } else if (score[i][j] - score[i - 1][j]).abs() < 1e-9 {
            i -= 1;
        } else {
            j -= 1;
        }
    }

    new_texts
        .iter()
        .enumerate()
        .map(|(idx, text)| {
            if let Some(old_idx) = matched[idx] {
                let mut v = old_verses[old_idx].clone();
                if normalize_verse_text(v.text()) != *text {
                    v.lines = None;
                }
                v.id = Some(json!(idx + 1));
                v.text = Some(text.clone());
                v
            } else {
                Verse {
                    id: Some(json!(idx + 1)),
                    text: Some(text.clone()),
                    start_time: None,
                    end_time: None,
                    lines: None,
                    extra: Map::new(),
                }
            }
        })
        .collect()
}

pub fn active_verse_index(verses: &[Verse], time: f64) -> Option<usize> {
    let timed: Vec<(usize, &Verse)> = verses
        .iter()
        .enumerate()
        .filter(|(_, v)| v.is_timed())
        .collect();
    let mut active = None;
    for (pos, (idx, verse)) in timed.iter().enumerate() {
        let start = verse.start();
        if time < start {
            continue;
        }
        let end = if pos + 1 < timed.len() {
            Some(timed[pos + 1].1.start())
        } else {
            verse.end().filter(|e| *e > start)
        };
        if end.is_none_or(|e| time < e) {
            active = Some(*idx);
        }
    }
    active
}

pub fn first_untimed_index(verses: &[Verse]) -> Option<usize> {
    verses.iter().position(|v| !v.is_timed())
}

// ---------------------------------------------------------------------------
// Word-level timing editing & live karaoke line breakdown
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct FlatWord {
    pub flat_index: usize,
    pub line_index: usize,
    pub word_index: usize,
    pub text: String,
    pub start_time: f64,
    pub end_time: f64,
}

pub fn verse_has_words(verse: &Verse) -> bool {
    verse.lines.as_ref().is_some_and(|lines| {
        lines
            .iter()
            .any(|l| l.words.as_ref().is_some_and(|w| !w.is_empty()))
    })
}

pub fn flat_words(verse: &Verse) -> Vec<FlatWord> {
    let Some(lines) = &verse.lines else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (li, line) in lines.iter().enumerate() {
        if let Some(words) = &line.words {
            for (wi, w) in words.iter().enumerate() {
                out.push(FlatWord {
                    flat_index: out.len(),
                    line_index: li,
                    word_index: wi,
                    text: w.text.clone().unwrap_or_default(),
                    start_time: w.start_time.unwrap_or(0.0),
                    end_time: w
                        .end_time
                        .unwrap_or_else(|| w.start_time.unwrap_or(0.0) + 0.3),
                });
            }
        }
    }
    out
}

/// Moves a verse's start time to `new_start`, shifting its lines and words by the same delta
/// (matching `app/ts/words.ts::moveVerseStart`).
pub fn move_verse_start(verse: &mut Verse, new_start: f64) {
    let target = py::round_to(new_start.max(0.0), 2);
    let Some(old_start) = verse.start_time else {
        verse.start_time = Some(target);
        verse.lines = None;
        return;
    };
    let delta = target - old_start;
    verse.start_time = Some(target);
    if let Some(end) = verse.end_time {
        verse.end_time = Some(py::round_to((end + delta).max(target), 2));
    }
    if let Some(lines) = &mut verse.lines {
        for line in lines.iter_mut() {
            if let Some(s) = line.start_time {
                line.start_time = Some(py::round_to((s + delta).max(0.0), 2));
            }
            if let Some(e) = line.end_time {
                line.end_time = Some(py::round_to((e + delta).max(0.0), 2));
            }
            if let Some(words) = &mut line.words {
                for w in words.iter_mut() {
                    if let Some(s) = w.start_time {
                        w.start_time = Some(py::round_to((s + delta).max(0.0), 2));
                    }
                    if let Some(e) = w.end_time {
                        w.end_time = Some(py::round_to((e + delta).max(0.0), 2));
                    }
                }
            }
        }
    }
}

/// Updates one word's start time (clamped between its neighbours) and derives all word/line/verse ends.
pub fn set_word_start(verse: &mut Verse, flat_idx: usize, new_start: f64) -> bool {
    let flat = flat_words(verse);
    if flat_idx >= flat.len() {
        return false;
    }
    let min_t = if flat_idx > 0 {
        flat[flat_idx - 1].start_time + 0.02
    } else {
        0.0
    };
    let max_t = if flat_idx + 1 < flat.len() {
        (flat[flat_idx + 1].start_time - 0.02).max(min_t)
    } else {
        f64::INFINITY
    };
    let clamped = py::round_to(new_start.clamp(min_t, max_t), 2);

    let target_li = flat[flat_idx].line_index;
    let target_wi = flat[flat_idx].word_index;
    if let Some(lines) = &mut verse.lines {
        if let Some(w) = lines
            .get_mut(target_li)
            .and_then(|l| l.words.as_mut())
            .and_then(|ws| ws.get_mut(target_wi))
        {
            w.start_time = Some(clamped);
        }
    }
    refresh_word_times(verse);
    true
}

/// Derives every word end from the next word's start, plus line & verse start/end.
pub fn refresh_word_times(verse: &mut Verse) {
    let Some(lines) = &mut verse.lines else {
        return;
    };
    let mut coords: Vec<(usize, usize, f64)> = Vec::new();
    for (li, line) in lines.iter().enumerate() {
        if let Some(words) = &line.words {
            for (wi, w) in words.iter().enumerate() {
                if let Some(st) = w.start_time {
                    coords.push((li, wi, st));
                }
            }
        }
    }
    if coords.is_empty() {
        return;
    }
    for i in 0..coords.len() {
        let (li, wi, st) = coords[i];
        let end = if i + 1 < coords.len() {
            coords[i + 1].2.max(st + 0.05)
        } else {
            py::round_to(st + 0.8, 2)
        };
        if let Some(w) = lines[li].words.as_mut().and_then(|ws| ws.get_mut(wi)) {
            w.end_time = Some(py::round_to(end, 2));
        }
    }
    for line in lines.iter_mut() {
        if let Some(words) = &line.words {
            if let (Some(first), Some(last)) = (words.first(), words.last()) {
                line.start_time = first.start_time;
                line.end_time = last.end_time;
            }
        }
    }
    verse.start_time = Some(coords[0].2);
    let last_end = lines
        .iter()
        .filter_map(|l| l.end_time)
        .fold(coords[0].2, f64::max);
    verse.end_time = Some(py::round_to(last_end, 2));
}

/// Continuous fill fraction in `0.0..=1.0` for a word spanning `[start, end]` at `time`
/// (matching `app/ts/words.ts::wordFill`).
pub fn word_fill(start: f64, end: f64, time: f64) -> f32 {
    if time <= start {
        0.0
    } else if end > start {
        ((time - start) / (end - start)).clamp(0.0, 1.0) as f32
    } else {
        1.0
    }
}

/// One visual word inside a karaoke line with its continuous fill progress (`0.0..=1.0`).
#[derive(Clone, Debug, PartialEq)]
pub struct KaraokeWordState {
    pub text: String,
    pub fill: f32,
    pub gap_after: bool,
}

/// One visual line of a verse in left-to-right display order for gradual karaoke rendering.
#[derive(Clone, Debug)]
pub struct KaraokeLineSplit {
    pub words: Vec<KaraokeWordState>,
    pub is_rtl: bool,
}

pub fn split_karaoke_lines(verse: &Verse, time: f64) -> Vec<KaraokeLineSplit> {
    let verse_rtl = storage::detect_language(verse.text()) == "he";
    if let Some(lines) = &verse.lines {
        if !lines.is_empty() {
            return lines
                .iter()
                .map(|line| {
                    let line_text = line.text.as_deref().unwrap_or("");
                    let is_rtl = if line_text.is_empty() {
                        verse_rtl
                    } else {
                        storage::detect_language(line_text) == "he"
                    };

                    if let Some(words) = &line.words {
                        if !words.is_empty() {
                            let mut rest = line_text;
                            let mut logical: Vec<(String, f32, bool)> =
                                Vec::with_capacity(words.len());
                            for (i, w) in words.iter().enumerate() {
                                let txt = w.text.as_deref().unwrap_or("");
                                let trimmed = rest.trim_start();
                                let had_ws = trimmed.len() < rest.len();
                                let space_before = if !rest.is_empty() && trimmed.starts_with(txt) {
                                    rest = &trimmed[txt.len()..];
                                    i > 0 && had_ws
                                } else {
                                    rest = "";
                                    i > 0
                                };

                                let fill = match w.start_time {
                                    Some(st) => {
                                        let end = w
                                            .end_time
                                            .filter(|&e| e > st)
                                            .or_else(|| {
                                                words
                                                    .get(i + 1)
                                                    .and_then(|nw| nw.start_time)
                                                    .filter(|&ns| ns > st)
                                            })
                                            .or_else(|| line.end_time.filter(|&le| le > st))
                                            .unwrap_or(st + 0.3);
                                        word_fill(st, end, time)
                                    }
                                    None => 0.0,
                                };
                                logical.push((txt.to_string(), fill, space_before));
                            }

                            let n = logical.len();
                            let visual_words: Vec<KaraokeWordState> = if is_rtl {
                                (0..n)
                                    .rev()
                                    .map(|i| KaraokeWordState {
                                        text: logical[i].0.clone(),
                                        fill: logical[i].1,
                                        gap_after: i > 0 && logical[i].2,
                                    })
                                    .collect()
                            } else {
                                (0..n)
                                    .map(|i| KaraokeWordState {
                                        text: logical[i].0.clone(),
                                        fill: logical[i].1,
                                        gap_after: i + 1 < n && logical[i + 1].2,
                                    })
                                    .collect()
                            };

                            return KaraokeLineSplit {
                                words: visual_words,
                                is_rtl,
                            };
                        }
                    }

                    // Line without per-word timings
                    let fill = match line.start_time {
                        Some(st) => {
                            let end = line.end_time.filter(|&e| e > st).unwrap_or(st + 0.3);
                            word_fill(st, end, time)
                        }
                        None => 0.0,
                    };
                    let words = if line_text.is_empty() {
                        Vec::new()
                    } else {
                        vec![KaraokeWordState {
                            text: line_text.to_string(),
                            fill,
                            gap_after: false,
                        }]
                    };
                    KaraokeLineSplit { words, is_rtl }
                })
                .collect();
        }
    }

    // Plain verse without word timings
    verse
        .text_lines()
        .into_iter()
        .map(|l| {
            let is_rtl = storage::detect_language(&l) == "he";
            KaraokeLineSplit {
                words: vec![KaraokeWordState {
                    text: l,
                    fill: 0.0,
                    gap_after: false,
                }],
                is_rtl,
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Audio cutting logic (ported from app/ts/audio-cut.ts)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AudioCut {
    pub from: f64,
    pub to: Option<f64>,
}

impl AudioCut {
    pub fn is_active(&self, duration: f64) -> bool {
        self.from > 0.05 || self.to.is_some_and(|t| t + 0.05 < duration)
    }

    pub fn effective_to(&self, duration: f64) -> f64 {
        self.to.unwrap_or(duration).min(duration)
    }

    pub fn cut_start_at(&mut self, pos: f64, duration: f64) -> Result<(), String> {
        let end = self.effective_to(duration);
        let from = py::round_to(pos.clamp(0.0, duration), 2);
        if end - from < MIN_KEPT_SECONDS {
            return Err(format!(
                "חייבים להשאיר לפחות {} שניות מהשיר",
                MIN_KEPT_SECONDS as i32
            ));
        }
        self.from = from;
        Ok(())
    }

    pub fn cut_end_at(&mut self, pos: f64, duration: f64) -> Result<(), String> {
        let to = py::round_to(pos.clamp(0.0, duration), 2);
        if to - self.from < MIN_KEPT_SECONDS {
            return Err(format!(
                "חייבים להשאיר לפחות {} שניות מהשיר",
                MIN_KEPT_SECONDS as i32
            ));
        }
        self.to = Some(to);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Applying `auto_timing::time_song` results onto song verses
// ---------------------------------------------------------------------------

pub fn apply_auto_timing_response(verses: &mut Vec<Verse>, response: &Map<String, Value>) {
    // If repeated verses were inserted, rebuild verses from `verses` array first
    if let Some(Value::Array(new_texts)) = response.get("verses") {
        let strings: Vec<String> = new_texts
            .iter()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect();
        if !strings.is_empty() {
            *verses = strings
                .into_iter()
                .enumerate()
                .map(|(i, text)| Verse {
                    id: Some(json!(i + 1)),
                    text: Some(text),
                    start_time: None,
                    end_time: None,
                    lines: None,
                    extra: Map::new(),
                })
                .collect();
        }
    }

    if let Some(Value::Array(timings)) = response.get("timings") {
        for (idx, item) in timings.iter().enumerate() {
            let Some(v) = verses.get_mut(idx) else {
                continue;
            };
            if let Some(st) = item.get("start_time").and_then(py::float) {
                v.start_time = Some(st);
            }
            if let Some(et) = item.get("end_time").and_then(py::float) {
                v.end_time = Some(et);
            }
            if let Some(lines_val) = item.get("lines") {
                if let Ok(parsed_lines) = serde_json::from_value::<Vec<Line>>(lines_val.clone()) {
                    if !parsed_lines.is_empty() {
                        v.lines = Some(parsed_lines);
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Transcript review alignment & application
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ReviewWordEntry {
    pub index: usize,
    pub verse_index: usize,
    pub line_index: usize,
    pub word_in_line: usize,
    pub heard: String,
    pub lyric: String,
    pub edited: String,
    pub start_time: Option<f64>,
    pub matched: bool,
}

fn clean_token(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Builds a flat review list pairing each lyric word in `verses` with the closest heard word from
/// Scribe's raw `transcript` JSON (shifted onto the karaoke timeline).
pub fn build_transcript_review(verses: &[Verse], transcript: &Value) -> Vec<ReviewWordEntry> {
    let offset = transcript
        .get("offset_seconds")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);

    // Collect heard words from Scribe JSON
    let mut heard: Vec<(String, f64)> = Vec::new();
    if let Some(words) = transcript.get("words").and_then(Value::as_array) {
        for w in words {
            if w.get("type").and_then(Value::as_str).unwrap_or("word") != "word" {
                continue;
            }
            let text = w.get("text").and_then(Value::as_str).unwrap_or("").trim();
            if text.is_empty() {
                continue;
            }
            let start = w.get("start").and_then(Value::as_f64).unwrap_or(0.0);
            let shifted = (start + offset - WORD_LEAD_SECONDS).max(0.0);
            heard.push((text.to_string(), py::round_to(shifted, 2)));
        }
    }

    // Collect lyric words with verse/line coordinates
    let mut lyric_coords: Vec<(usize, usize, usize, String, Option<f64>)> = Vec::new();
    for (vi, verse) in verses.iter().enumerate() {
        let lines_vec = verse.text_lines();
        for (li, line_text) in lines_vec.iter().enumerate() {
            let timed_words = verse
                .lines
                .as_ref()
                .and_then(|ls| ls.get(li))
                .and_then(|l| l.words.as_ref());
            for (wi, token) in line_text.split_whitespace().enumerate() {
                let existing_time = timed_words
                    .and_then(|ws| ws.get(wi))
                    .and_then(|w| w.start_time);
                lyric_coords.push((vi, li, wi, token.to_string(), existing_time));
            }
        }
    }

    // Pair each lyric word with nearest heard word in time (or by order if untimed)
    let mut used = vec![false; heard.len()];
    let mut out = Vec::with_capacity(lyric_coords.len());
    for (idx, (vi, li, wi, lyric, existing_time)) in lyric_coords.into_iter().enumerate() {
        let best_h = if let Some(t) = existing_time {
            heard
                .iter()
                .enumerate()
                .filter(|(hi, _)| !used[*hi])
                .min_by(|(_, (_, ta)), (_, (_, tb))| {
                    (ta - t)
                        .abs()
                        .partial_cmp(&(tb - t).abs())
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .filter(|(_, (_, ht))| (ht - t).abs() <= 2.0)
                .map(|(hi, _)| hi)
        } else {
            (0..heard.len()).find(|hi| !used[*hi])
        };

        let (heard_txt, start_time) = if let Some(hi) = best_h {
            used[hi] = true;
            (heard[hi].0.clone(), Some(heard[hi].1))
        } else {
            (String::new(), existing_time)
        };
        let matched = !heard_txt.is_empty() && clean_token(&heard_txt) == clean_token(&lyric);
        out.push(ReviewWordEntry {
            index: idx,
            verse_index: vi,
            line_index: li,
            word_in_line: wi,
            heard: heard_txt,
            edited: lyric.clone(),
            lyric,
            start_time,
            matched,
        });
    }
    out
}

/// Applies edited words from `entries` back to `verses`, updating text and preserving word timings.
pub fn apply_transcript_review(verses: &mut [Verse], entries: &[ReviewWordEntry]) {
    let mut by_verse: HashMap<usize, HashMap<usize, Vec<&ReviewWordEntry>>> = HashMap::new();
    for e in entries {
        by_verse
            .entry(e.verse_index)
            .or_default()
            .entry(e.line_index)
            .or_default()
            .push(e);
    }

    for (vi, verse) in verses.iter_mut().enumerate() {
        let Some(lines_map) = by_verse.get(&vi) else {
            continue;
        };
        let mut line_indices: Vec<usize> = lines_map.keys().copied().collect();
        line_indices.sort_unstable();

        let mut new_text_lines = Vec::new();
        let mut new_lines = Vec::new();
        for li in line_indices {
            let mut row = lines_map[&li].clone();
            row.sort_by_key(|e| e.word_in_line);
            let line_words: Vec<Word> = row
                .iter()
                .filter(|e| !e.edited.trim().is_empty())
                .map(|e| Word {
                    text: Some(e.edited.trim().to_string()),
                    start_time: e.start_time,
                    end_time: None,
                    extra: Map::new(),
                })
                .collect();
            let line_text = line_words
                .iter()
                .filter_map(|w| w.text.as_deref())
                .collect::<Vec<_>>()
                .join(" ");
            if !line_text.is_empty() {
                new_text_lines.push(line_text.clone());
                new_lines.push(Line {
                    text: Some(line_text),
                    start_time: line_words.first().and_then(|w| w.start_time),
                    end_time: None,
                    words: Some(line_words),
                    extra: Map::new(),
                });
            }
        }
        verse.text = Some(new_text_lines.join("\n"));
        if !new_lines.is_empty() {
            verse.lines = Some(new_lines);
            refresh_word_times(verse);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconcile_keeps_timings_of_unchanged_verses() {
        let old = vec![
            Verse {
                id: Some(json!(1)),
                text: Some("ארצנו הקטנטונת, ארצנו היפה".into()),
                start_time: Some(1.5),
                end_time: Some(7.5),
                ..Verse::default()
            },
            Verse {
                id: Some(json!(2)),
                text: Some("קבליני אל שירייך, כלה יפהפיה".into()),
                start_time: Some(8.0),
                end_time: Some(14.5),
                ..Verse::default()
            },
        ];
        let new_texts = split_lyrics_into_verses(
            "ארצנו הקטנטונת, ארצנו היפה\n\nבית חדש לגמרי\n\nקבליני אל שירייך, כלה יפהפיה",
        );
        let merged = reconcile_verses(&old, &new_texts);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0].start_time, Some(1.5));
        assert_eq!(merged[1].start_time, None);
        assert_eq!(merged[2].start_time, Some(8.0));
    }

    #[test]
    fn word_editing_clamps_and_updates_verse_bounds() {
        let mut verse = Verse {
            text: Some("hello world".into()),
            start_time: Some(2.0),
            end_time: Some(4.0),
            lines: Some(vec![Line {
                text: Some("hello world".into()),
                start_time: Some(2.0),
                end_time: Some(4.0),
                words: Some(vec![
                    Word {
                        text: Some("hello".into()),
                        start_time: Some(2.0),
                        end_time: Some(3.0),
                        ..Word::default()
                    },
                    Word {
                        text: Some("world".into()),
                        start_time: Some(3.0),
                        end_time: Some(3.8),
                        ..Word::default()
                    },
                ]),
                ..Line::default()
            }]),
            ..Verse::default()
        };
        assert!(set_word_start(&mut verse, 0, 2.5));
        assert_eq!(verse.start_time, Some(2.5));
        move_verse_start(&mut verse, 5.0);
        assert_eq!(verse.start_time, Some(5.0));
        let fw = flat_words(&verse);
        assert_eq!(fw[0].start_time, 5.0);
        assert_eq!(fw[1].start_time, 5.5);
    }

    #[test]
    fn audio_cut_enforces_minimum_kept_duration() {
        let mut cut = AudioCut::default();
        assert!(cut.cut_start_at(10.0, 30.0).is_ok());
        assert!(cut.cut_end_at(12.0, 30.0).is_err());
        assert!(cut.cut_end_at(20.0, 30.0).is_ok());
        assert!(cut.is_active(30.0));
    }

    #[test]
    fn gradual_word_fill_rtl_ltr_and_unspaced_scripts() {
        assert_eq!(word_fill(2.0, 4.0, 1.5), 0.0);
        assert_eq!(word_fill(2.0, 4.0, 2.0), 0.0);
        assert!((word_fill(2.0, 4.0, 2.5) - 0.25).abs() < 1e-5);
        assert!((word_fill(2.0, 4.0, 3.0) - 0.5).abs() < 1e-5);
        assert_eq!(word_fill(2.0, 4.0, 4.0), 1.0);
        assert_eq!(word_fill(2.0, 4.0, 5.0), 1.0);

        // RTL Hebrew verse: visual order is reversed left-to-right; word 1 fills gradually at t=2.5
        let he_verse = Verse {
            text: Some("שלום עולם".into()),
            start_time: Some(1.0),
            end_time: Some(4.0),
            lines: Some(vec![Line {
                text: Some("שלום עולם".into()),
                words: Some(vec![
                    Word {
                        text: Some("שלום".into()),
                        start_time: Some(1.0),
                        end_time: Some(2.0),
                        ..Word::default()
                    },
                    Word {
                        text: Some("עולם".into()),
                        start_time: Some(2.0),
                        end_time: Some(4.0),
                        ..Word::default()
                    },
                ]),
                ..Line::default()
            }]),
            ..Verse::default()
        };
        let he_lines = split_karaoke_lines(&he_verse, 2.5);
        assert_eq!(he_lines.len(), 1);
        assert!(he_lines[0].is_rtl);
        assert_eq!(he_lines[0].words.len(), 2);
        // Leftmost visually is the 2nd logical word ("עולם") at 25% fill, with space after it
        assert_eq!(he_lines[0].words[0].text, "עולם");
        assert!((he_lines[0].words[0].fill - 0.25).abs() < 1e-5);
        assert!(he_lines[0].words[0].gap_after);
        // Rightmost visually is the 1st logical word ("שלום") at 100% fill
        assert_eq!(he_lines[0].words[1].text, "שלום");
        assert_eq!(he_lines[0].words[1].fill, 1.0);
        assert!(!he_lines[0].words[1].gap_after);

        // Unspaced Japanese characters: no whitespace gaps inserted between characters
        let jp_verse = Verse {
            text: Some("かっこいい".into()),
            start_time: Some(1.0),
            end_time: Some(2.0),
            lines: Some(vec![Line {
                text: Some("かっこいい".into()),
                words: Some(vec![
                    Word {
                        text: Some("か".into()),
                        start_time: Some(1.0),
                        end_time: Some(1.5),
                        ..Word::default()
                    },
                    Word {
                        text: Some("っ".into()),
                        start_time: Some(1.5),
                        end_time: Some(2.0),
                        ..Word::default()
                    },
                ]),
                ..Line::default()
            }]),
            ..Verse::default()
        };
        let jp_lines = split_karaoke_lines(&jp_verse, 1.75);
        assert!(!jp_lines[0].is_rtl);
        assert!(!jp_lines[0].words[0].gap_after);
        assert!(!jp_lines[0].words[1].gap_after);
        assert_eq!(jp_lines[0].words[0].fill, 1.0);
        assert!((jp_lines[0].words[1].fill - 0.5).abs() < 1e-5);
    }
}
