//! Verse, line and word times from a transcript of the singer's recording (`scribe`).
//!
//! The transcript says when the voice starts each word, in the singer recording's time. This module
//! 1. drops words that cannot be real (Scribe sometimes squeezes four or more words into a fraction of a second in fast
//!    passages, and once invented a squeezed repeat of a phrase), see `drop_bunched`;
//! 2. aligns what was heard to the lyrics by word order (Needleman-Wunsch, `align`), which copes with misheard, missing
//!    and extra words and with choruses that repeat;
//! 3. moves the times onto the karaoke recording (`karaoke = singer + shift`, the shift found by `sync`, 0 when the karaoke
//!    audio was made from the singer recording) and starts each word `LEAD_SECONDS` before the voice does, as karaoke
//!    highlights do;
//! 4. fills in words that were not heard, spreads words that got (almost) the same moment so the highlight never jumps
//!    over several at once, and builds the verses and lines from their words.

use serde_json::{json, Map, Value};

use crate::py;
use crate::scribe::Word;

/// Words light up this long before the singer starts them
pub const LEAD_SECONDS: f64 = 0.2;
/// This many words within `BUNCH_SECONDS` of each other cannot be sung
const BUNCH_WORDS: usize = 4;
const BUNCH_SECONDS: f64 = 0.45;
/// Words closer than this are treated as given the same moment and spread apart
const TIE_SECONDS: f64 = 0.08;
/// Words whose time is guessed (not heard) before the first and after the last heard word of a verse
const GUESSED_WORD_SECONDS: f64 = 0.35;
/// Below this share of the lyrics' words found in the recording, the recording is probably not this song
const MIN_MATCH_SHARE: f64 = 0.6;

/// Lowercase letters and digits only: how words are compared between what was sung and the lyrics (so "Ain't", "Aint",
/// "'Cause" and "cause," are the same as their counterparts, and so are Hebrew words with or without a geresh or niqqud).
fn normalize(word: &str) -> String {
    word.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect()
}

/// Indexes of the words that are kept: those not part of a run of `BUNCH_WORDS` or more starting within `BUNCH_SECONDS`.
pub fn drop_bunched(words: &[Word]) -> Vec<usize> {
    let mut dropped = vec![false; words.len()];
    let mut i = 0;
    while i < words.len() {
        let mut j = i;
        while j + 1 < words.len() && words[j + 1].start - words[i].start < BUNCH_SECONDS {
            j += 1;
        }
        if j + 1 - i >= BUNCH_WORDS {
            dropped[i..=j].iter_mut().for_each(|d| *d = true);
            i = j + 1;
        } else {
            i += 1;
        }
    }
    (0..words.len()).filter(|&k| !dropped[k]).collect()
}

/// Align the words that were sung to the lyrics' words (Needleman-Wunsch: +2 for a match, -1 for a mismatch or a gap).
/// Returns, per lyrics word, the index of the sung word matched to it.
pub fn align(sung: &[String], lyrics: &[String]) -> Vec<Option<usize>> {
    let x: Vec<String> = sung.iter().map(|w| normalize(w)).collect();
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
                out[j - 1] = Some(i - 1);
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

/// A verse's word starts with the missing ones filled in: times that go backwards are dropped, words between two heard ones
/// are spread between them by length, those before the first and after the last follow at a steady pace. None if no word of
/// the verse was heard.
pub fn fill_starts(heard: &[Option<f64>], words: &[String]) -> Option<Vec<f64>> {
    let mut out: Vec<Option<f64>> = Vec::with_capacity(heard.len());
    let mut last = f64::NEG_INFINITY;
    for h in heard {
        match h {
            Some(t) if *t >= last => {
                out.push(Some(*t));
                last = *t;
            }
            _ => out.push(None),
        }
    }
    let known: Vec<usize> = (0..out.len()).filter(|&i| out[i].is_some()).collect();
    let (&first, &final_known) = (known.first()?, known.last()?);
    let weight = |i: usize| words[i].chars().count().max(1) as f64;
    for i in (0..first).rev() {
        out[i] = Some(out[i + 1].unwrap() - GUESSED_WORD_SECONDS);
    }
    for i in final_known + 1..out.len() {
        out[i] = Some(out[i - 1].unwrap() + GUESSED_WORD_SECONDS);
    }
    for w in known.windows(2) {
        let (a, b) = (w[0], w[1]);
        let (ta, tb) = (out[a].unwrap(), out[b].unwrap());
        let total: f64 = (a..b).map(weight).sum();
        let mut at = ta;
        for i in a + 1..b {
            at += (tb - ta) * weight(i - 1) / total;
            out[i] = Some(at);
        }
    }
    Some(out.into_iter().map(|t| t.unwrap()).collect())
}

/// Words given (almost) the same moment are spread evenly up to the next word's time (at most 0.3 s apart), so the highlight
/// moves word by word instead of jumping over several at once.
pub fn spread_ties(starts: &mut [f64], next: Option<f64>) {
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

fn round2(x: f64) -> f64 {
    py::round_to(x, 2)
}

pub struct Timed {
    /// Per verse {start_time, end_time}, nulls when none of its words was heard
    pub timings: Vec<Value>,
    /// Per verse a list of {text, start_time, end_time, words: [{text, start_time, end_time}]}, or null
    pub lines: Vec<Value>,
    pub warnings: Vec<String>,
}

fn split_verse(text: &str) -> Vec<Vec<String>> {
    text.split('\n').map(py::strip).filter(|l| !l.is_empty()).map(|l| l.split_whitespace().map(String::from).collect()).collect()
}

/// Time every verse, line and word. `karaoke_minus_singer` is added to the transcript's times (the karaoke recording's time
/// of a moment minus the singer recording's time of it).
pub fn time_words(verse_texts: &[String], transcript: &[Word], karaoke_minus_singer: f64) -> Result<Timed, String> {
    let verses: Vec<Vec<Vec<String>>> = verse_texts.iter().map(|t| split_verse(t)).collect();
    let lyrics: Vec<String> = verses.iter().flatten().flatten().cloned().collect();
    if lyrics.is_empty() {
        return Err("אין מילים לתזמון. הוסף מילים קודם.".into());
    }
    if transcript.is_empty() {
        return Err("לא זוהו מילים בהקלטת הזמר. ודא שזו הקלטה עם שירה.".into());
    }
    let kept = drop_bunched(transcript);
    let sung: Vec<String> = kept.iter().map(|&k| transcript[k].text.clone()).collect();
    let matched = align(&sung, &lyrics);
    let found = matched.iter().filter(|m| m.is_some()).count();
    let mut warnings = Vec::new();
    if (found as f64) < MIN_MATCH_SHARE * lyrics.len() as f64 {
        warnings.push(format!("זוהו בהקלטה רק {} מתוך {} מילות השיר. ייתכן שההקלטה או המילים לא תואמות, ולכן התזמון עלול להיות לא מדויק", found, lyrics.len()));
    }

    // Each verse's words with the time the voice starts them (on the karaoke timeline), then the missing ones filled in
    let mut per_verse: Vec<Option<Vec<f64>>> = Vec::new();
    let mut k = 0;
    for (vi, verse) in verses.iter().enumerate() {
        let words: Vec<String> = verse.iter().flatten().cloned().collect();
        let heard: Vec<Option<f64>> = (0..words.len()).map(|i| matched[k + i].map(|s| (transcript[kept[s]].start + karaoke_minus_singer - LEAD_SECONDS).max(0.0))).collect();
        k += words.len();
        let mut starts = fill_starts(&heard, &words);
        if let Some(s) = starts.as_mut() {
            spread_ties(s, None);
        } else if !words.is_empty() {
            warnings.push(format!("בית {}: לא נמצאו מילים שלו בהקלטת הזמר", vi + 1));
        }
        per_verse.push(starts);
    }
    // A verse can't start before the previous one's last word
    let mut floor = 0.0f64;
    for starts in per_verse.iter_mut().flatten() {
        for s in starts.iter_mut() {
            *s = s.max(floor);
            floor = *s;
        }
    }

    let first_of = |from: usize| per_verse[from..].iter().flatten().next().map(|s| s[0]);
    let (mut timings, mut lines_out) = (Vec::new(), Vec::new());
    for (vi, verse) in verses.iter().enumerate() {
        let Some(starts) = &per_verse[vi] else {
            timings.push(json!({"start_time": null, "end_time": null}));
            lines_out.push(Value::Null);
            continue;
        };
        let next_start = first_of(vi + 1);
        // The verse ends a little after its last word starts, but not after the next verse does
        let last = *starts.last().unwrap();
        let end = (last + 0.8).min(next_start.map_or(f64::INFINITY, |n| n - 0.1)).max(last + 0.3);
        let mut lines = Vec::new();
        let mut at = 0;
        for line in verse {
            let words: Vec<Value> = line
                .iter()
                .enumerate()
                .map(|(j, w)| {
                    let i = at + j;
                    let word_end = starts.get(i + 1).copied().unwrap_or(end);
                    json!({"text": w, "start_time": round2(starts[i]), "end_time": round2(word_end.max(starts[i]))})
                })
                .collect();
            let (ls, le) = (words[0]["start_time"].clone(), words.last().unwrap()["end_time"].clone());
            lines.push(json!({"text": line.join(" "), "start_time": ls, "end_time": le, "words": words}));
            at += line.len();
        }
        timings.push(json!({"start_time": round2(starts[0]), "end_time": round2(end.max(starts[0] + 0.1))}));
        lines_out.push(Value::Array(lines));
    }
    Ok(Timed { timings, lines: lines_out, warnings })
}

/// The result as the API returns it.
pub fn to_json(timed: Timed, extra: Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("timings".into(), Value::Array(timed.timings));
    out.insert("lines".into(), Value::Array(timed.lines));
    out.insert("warnings".into(), json!(timed.warnings));
    out.extend(extra);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(text: &str, start: f64) -> Word {
        Word { text: text.into(), start, end: start + 0.3 }
    }
    fn s(text: &str) -> Vec<String> {
        text.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn impossible_clusters_are_dropped() {
        // Seven words inside 0.1 s: a squeezed phrase, not singing. Four words 0.2 s apart are fine
        let mut words: Vec<Word> = (0..4).map(|i| w("ok", 1.0 + 0.2 * i as f64)).collect();
        words.extend((0..7).map(|i| w("bunch", 10.0 + 0.01 * i as f64)));
        words.push(w("after", 12.0));
        let kept = drop_bunched(&words);
        assert_eq!(kept, vec![0, 1, 2, 3, 11]);
    }

    #[test]
    fn what_was_sung_is_matched_to_the_lyrics_in_order() {
        // Spelled differently, a word missing, an extra "yeah", and the chorus repeats: order decides which repeat is which
        let sung = s("Aint no mountain yeah Ain't no valley");
        let lyrics = s("Ain't no mountain high Ain't no valley low");
        assert_eq!(align(&sung, &lyrics), vec![Some(0), Some(1), Some(2), None, Some(4), Some(5), Some(6), None]);
    }

    #[test]
    fn missing_or_backward_words_are_filled_in() {
        let heard = vec![Some(10.0), None, Some(9.0), Some(12.0)];
        let starts = fill_starts(&heard, &s("ab cd ef gh")).unwrap();
        assert_eq!(starts[0], 10.0);
        assert!((starts[1] - 10.666).abs() < 0.01 && (starts[2] - 11.333).abs() < 0.01);
        assert_eq!(starts[3], 12.0);
        assert!(fill_starts(&[None, None], &s("a b")).is_none());
        // Before the first and after the last heard word
        let starts = fill_starts(&[None, Some(5.0), None], &s("a b c")).unwrap();
        assert_eq!(starts, vec![5.0 - GUESSED_WORD_SECONDS, 5.0, 5.0 + GUESSED_WORD_SECONDS]);
    }

    #[test]
    fn words_given_the_same_moment_are_spread_apart() {
        let mut t = vec![8.8, 8.8, 8.8, 9.6];
        spread_ties(&mut t, None);
        assert!((t[1] - 9.067).abs() < 0.01 && (t[2] - 9.333).abs() < 0.01 && t[3] == 9.6, "{:?}", t);
        let mut t = vec![1.0, 1.0];
        spread_ties(&mut t, Some(5.0));
        assert_eq!(t, vec![1.0, 1.3]);
    }

    #[test]
    fn a_whole_song_from_a_transcript() {
        let verses = vec!["Listen baby\nAin't no mountain".to_string(), "If you need me".to_string(), "Never heard".to_string()];
        let transcript = vec![
            w("Listen,", 6.0), w("baby.", 7.0), w("Ain't", 8.0), w("no", 8.4), w("mountain", 8.8),
            w("If", 16.0), w("you", 16.3), w("need", 16.6), w("me", 17.0),
        ];
        // The karaoke recording runs 0.5 s behind the singer recording
        let timed = time_words(&verses, &transcript, 0.5).unwrap();
        let first = &timed.lines[0][0]["words"][0];
        assert_eq!(first["text"], "Listen");
        // 6.0 + 0.5 shift - 0.2 lead
        assert_eq!(first["start_time"], 6.3);
        assert_eq!(timed.timings[0]["start_time"], 6.3);
        assert_eq!(timed.timings[1]["start_time"], 16.3);
        // The second line of verse 1 is its own line; every word ends where the next starts
        assert_eq!(timed.lines[0][1]["words"][0]["start_time"], 8.3);
        assert_eq!(timed.lines[0][0]["words"][1]["end_time"], 7.3 + 0.0 + (8.3 - 7.3));
        // A verse nobody sang is left untimed, with a warning
        assert!(timed.timings[2]["start_time"].is_null());
        assert!(timed.lines[2].is_null());
        assert!(timed.warnings.iter().any(|m| m.contains("בית 3")));
    }
}
