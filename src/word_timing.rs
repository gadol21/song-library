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
const BUNCH_CHARACTERS: usize = 8;
/// Words closer than this are treated as given the same moment and spread apart
const TIE_SECONDS: f64 = 0.08;
/// Words whose time is guessed (not heard) before the first and after the last heard word of a verse
const GUESSED_WORD_SECONDS: f64 = 0.35;
/// Heard stretches of at least this many words that the lyrics do not have are reported (and handled)
const MIN_EXTRA_WORDS: usize = 5;
/// ... and of characters, for lyrics in an unspaced script (a misheard phrase is five characters)
const MIN_EXTRA_CHARACTERS: usize = 12;
/// A heard stretch is a repeat of a passage when this share of its words appear in that passage in the same order
const MIN_REPEAT_SIMILARITY: f64 = 0.75;
/// A heard stretch that starts within this long of the verse before it is taken to be the rest of that verse
const TAIL_GAP_SECONDS: f64 = 1.5;
/// Fewest heard words (characters in unspaced scripts) that count as the last lines of a verse sung again: much lower than
/// `MIN_EXTRA_WORDS`, because matching the end of the verse just before is strong evidence by itself
const MIN_ENDING_WORDS: usize = 3;
const MIN_ENDING_CHARACTERS: usize = 6;
/// Below this share of the lyrics' words found in the recording, the recording is probably not this song
const MIN_MATCH_SHARE: f64 = 0.6;

/// Lowercase letters and digits only: how words are compared between what was sung and the lyrics (so "Ain't", "Aint",
/// "'Cause" and "cause," are the same as their counterparts, and so are Hebrew words with or without a geresh or niqqud).
fn normalize(word: &str) -> String {
    word.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

/// Scripts written without spaces between words (Chinese, Japanese, Thai, Lao, Khmer, Burmese). Their lyrics are timed one
/// character at a time (see `units`), as the recognizer hears them.
fn is_unspaced(c: char) -> bool {
    matches!(c as u32,
        0x0E00..=0x0EFF | 0x1000..=0x109F | 0x1780..=0x17FF // Thai, Lao, Burmese, Khmer
        | 0x2E80..=0x2FDF | 0x3005..=0x3007 | 0x3021..=0x3029 | 0x3038..=0x303B | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF // Han
        | 0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9F // Hiragana, Katakana (with the long-vowel mark), half-width Katakana
        | 0x20000..=0x3FFFF)
}

/// Vowels written before the consonant they follow in sound: they belong to the next character.
fn is_prefix_vowel(c: char) -> bool {
    matches!(c as u32, 0x0E40..=0x0E44 | 0x0EC0..=0x0EC4)
}

/// The units a whitespace-free chunk of text is timed in: every character of an unspaced script on its own, any other run
/// of letters and digits as one word (so spaced languages keep their words), marks and punctuation attached to the unit
/// before them (opening brackets and prefix vowels to the one after). The units always add up to the chunk.
fn units(chunk: &str) -> Vec<String> {
    use unicode_general_category::{get_general_category as category, GeneralCategory as Cat};
    let mut out: Vec<String> = Vec::new();
    let mut pending = String::new();
    // The last unit is a run of letters that more letters can join
    let mut open_run = false;
    for c in chunk.chars() {
        let cat = category(c);
        let mark = matches!(
            cat,
            Cat::NonspacingMark | Cat::SpacingMark | Cat::EnclosingMark
        );
        if is_prefix_vowel(c)
            || (!open_run && matches!(cat, Cat::OpenPunctuation | Cat::InitialPunctuation))
        {
            pending.push(c);
        } else if mark || !c.is_alphanumeric() {
            match out.last_mut() {
                Some(last) => last.push(c),
                None => pending.push(c),
            }
        } else if is_unspaced(c) {
            let mut unit = std::mem::take(&mut pending);
            unit.push(c);
            out.push(unit);
            open_run = false;
        } else if open_run && pending.is_empty() {
            out.last_mut().unwrap().push(c);
        } else {
            let mut unit = std::mem::take(&mut pending);
            unit.push(c);
            out.push(unit);
            open_run = true;
        }
    }
    if !pending.is_empty() {
        match out.last_mut() {
            Some(last) => last.push_str(&pending),
            None => out.push(pending),
        }
    }
    out
}

fn has_letters(text: &str) -> bool {
    text.chars().any(|c| c.is_alphanumeric())
}

/// The transcript in the units the lyrics are timed in: a heard token with several units (a recognizer that returns whole
/// Japanese phrases) is cut into them over the time it takes, and a token of only punctuation joins the one before it.
fn heard_units(transcript: &[Word]) -> Vec<Word> {
    let mut out: Vec<Word> = Vec::with_capacity(transcript.len());
    for word in transcript {
        let parts = units(&word.text);
        if !has_letters(&word.text) {
            if let Some(last) = out.last_mut() {
                last.text.push_str(&word.text);
            }
            continue;
        }
        let n = parts.len();
        let span = word.end - word.start;
        for (k, text) in parts.into_iter().enumerate() {
            let (start, end) = (
                word.start + span * k as f64 / n as f64,
                word.start + span * (k + 1) as f64 / n as f64,
            );
            out.push(Word { text, start, end });
        }
    }
    out
}

/// Indexes of the words that are kept: those not part of a run of `BUNCH_WORDS` or more starting within `BUNCH_SECONDS`
/// (`BUNCH_CHARACTERS` when the run is single characters of an unspaced script, which are sung several to a second).
pub fn drop_bunched(words: &[Word]) -> Vec<usize> {
    let mut dropped = vec![false; words.len()];
    let mut i = 0;
    while i < words.len() {
        let mut j = i;
        while j + 1 < words.len() && words[j + 1].start - words[i].start < BUNCH_SECONDS {
            j += 1;
        }
        let needed = if words[i..=j].iter().any(|w| w.text.chars().any(is_unspaced)) {
            BUNCH_CHARACTERS
        } else {
            BUNCH_WORDS
        };
        if j + 1 - i >= needed {
            dropped[i..=j].iter_mut().for_each(|d| *d = true);
            i = j + 1;
        } else {
            i += 1;
        }
    }
    (0..words.len()).filter(|&k| !dropped[k]).collect()
}

/// Alignment scores. Words heard that are not in the lyrics cost little between verses (a repeated chorus the lyrics
/// leave out, an intro, an outro) and much inside a verse, so a verse stays on one stretch of the recording instead of
/// borrowing words from several repeats of the same chorus.
const MATCH: i32 = 8;
const MISMATCH: i32 = -4;
const NOT_HEARD: i32 = -4;
const EXTRA_INSIDE_VERSE: i32 = -5;
const EXTRA_BETWEEN_VERSES: i32 = -2;

/// `align_verses` for lyrics that are one verse
pub fn align(sung: &[String], lyrics: &[String]) -> Vec<Option<usize>> {
    align_verses(sung, lyrics, &vec![0; lyrics.len()])
}

/// Align the words that were sung to the lyrics' words (Needleman-Wunsch, scores above); `verse_of` is the verse of each
/// lyrics word. Returns, per lyrics word, the index of the sung word matched to it.
pub fn align_verses(sung: &[String], lyrics: &[String], verse_of: &[usize]) -> Vec<Option<usize>> {
    let x: Vec<String> = sung.iter().map(|w| normalize(w)).collect();
    let y: Vec<String> = lyrics.iter().map(|w| normalize(w)).collect();
    let (n, m) = (x.len(), y.len());
    let pair = |i: usize, j: usize| {
        if x[i] == y[j] && !y[j].is_empty() {
            MATCH
        } else {
            MISMATCH
        }
    };
    // Cost of a heard word that has no lyrics word, when `j` lyrics words have been used
    let extra = |j: usize| {
        if j == 0 || j == m || verse_of[j] != verse_of[j - 1] {
            EXTRA_BETWEEN_VERSES
        } else {
            EXTRA_INSIDE_VERSE
        }
    };
    let mut score = vec![vec![0i32; m + 1]; n + 1];
    for (i, row) in score.iter_mut().enumerate() {
        row[0] = i as i32 * EXTRA_BETWEEN_VERSES;
    }
    for (j, cell) in score[0].iter_mut().enumerate() {
        *cell = j as i32 * NOT_HEARD;
    }
    for i in 1..=n {
        for j in 1..=m {
            score[i][j] = (score[i - 1][j - 1] + pair(i - 1, j - 1))
                .max(score[i - 1][j] + extra(j))
                .max(score[i][j - 1] + NOT_HEARD);
        }
    }
    let mut out = vec![None; m];
    let (mut i, mut j) = (n, m);
    while i > 0 && j > 0 {
        if score[i][j] == score[i - 1][j - 1] + pair(i - 1, j - 1) {
            if pair(i - 1, j - 1) == MATCH {
                out[j - 1] = Some(i - 1);
            }
            i -= 1;
            j -= 1;
        } else if score[i][j] == score[i - 1][j] + extra(j) {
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
        for (k, slot) in out[a + 1..b].iter_mut().enumerate() {
            at += (tb - ta) * weight(a + k) / total;
            *slot = Some(at);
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
            let limit = starts
                .get(j + 1)
                .copied()
                .or(next)
                .unwrap_or(starts[i] + 0.3 * count);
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
    /// The verses that were timed (always the caller's own verses, unchanged)
    pub verses: Vec<String>,
    /// Kept empty for response compatibility (repeats are suggested rather than auto-inserted)
    pub inserted: Vec<Value>,
    /// Repeated verses (or repeated endings) heard in the recording that the lyrics leave out
    pub suggested_repeats: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExtraKind {
    /// Sung again from this verse of the lyrics (or from a passage that starts like it)
    Repeat(usize),
    /// The last lines of this verse (from this line on) sung again
    RepeatEnd { verse: usize, from_line: usize },
    /// Follows a verse straight away: the lines the author left out of it
    Tail,
    /// Anything else (an ad-lib, a bridge missing from the lyrics)
    Other,
}

/// A stretch of heard words (indexes into the kept words, inclusive) that no lyrics word was matched to
#[derive(Debug, Clone, PartialEq)]
pub struct Extra {
    pub first: usize,
    pub last: usize,
    /// The verses of the matched lyrics words on either side
    pub after_verse: Option<usize>,
    pub before_verse: Option<usize>,
    pub kind: ExtraKind,
}

/// Length of the longest common subsequence
fn lcs(a: &[String], b: &[String]) -> usize {
    let mut row = vec![0usize; b.len() + 1];
    for x in a {
        let mut diagonal = 0;
        for (j, y) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = if x == y {
                diagonal + 1
            } else {
                row[j + 1].max(row[j])
            };
            diagonal = above;
        }
    }
    row[b.len()]
}

/// Cuts `run` into consecutive stretches that each repeat `words` (the stretch ends are free to differ from the verse's
/// length by 2 words, since the recognizer adds and drops words). None unless there are at least two and all of the run
/// is covered.
fn tile_repeats(run: &[String], words: &[String], min_len: usize) -> Option<Vec<(usize, usize)>> {
    let l = words.len();
    if l < min_len || run.len() < l + l / 2 {
        return None;
    }
    let (mut at, mut parts) = (0, Vec::new());
    while at < run.len() {
        let mut best: Option<(f64, usize)> = None;
        for end in (at + l.saturating_sub(2)).max(at + 1)..=(at + l + 2).min(run.len()) {
            let similarity = lcs(&run[at..end], words) as f64 / (end - at).max(l) as f64;
            if best.is_none_or(|(b, _)| similarity > b + 1e-9) {
                best = Some((similarity, end));
            }
        }
        let (similarity, end) = best?;
        if similarity < MIN_REPEAT_SIMILARITY {
            return None;
        }
        parts.push((at, end - 1));
        at = end;
    }
    (parts.len() >= 2).then_some(parts)
}

/// Cuts `run` into one or more repeats of the last lines of a verse (`tail`), same tolerance as `tile_repeats`.
fn tile_ending(run: &[String], tail: &[String]) -> Option<Vec<(usize, usize)>> {
    let (r, l) = (run.len(), tail.len());
    if l < 2 {
        return None;
    }
    if r.abs_diff(l) <= 2 && lcs(run, tail) as f64 >= MIN_REPEAT_SIMILARITY * r.max(l) as f64 {
        return Some(vec![(0, r - 1)]);
    }
    tile_repeats(run, tail, 2)
}

/// The stretches of heard words between matched lyrics words (or before the first / after the last) that no lyrics word
/// was matched to, with what each one is. `heard` and `lyrics` are normalized words, `verse_of` the verse of each lyrics
/// word, `matched` as `align_verses` returns it and `starts` the times the heard words start.
#[allow(clippy::too_many_arguments)]
fn find_extras(
    heard: &[String],
    lyrics: &[String],
    verse_of: &[usize],
    matched: &[Option<usize>],
    starts: &[f64],
    line_starts: &[Vec<usize>],
    min_extra: usize,
    min_ending: usize,
) -> Vec<Extra> {
    let n = heard.len();
    let mut owner: Vec<Option<usize>> = vec![None; n];
    for (j, m) in matched.iter().enumerate() {
        if let Some(s) = m {
            owner[*s] = Some(j);
        }
    }
    let pairs: Vec<(usize, usize)> = (0..n).filter_map(|s| owner[s].map(|j| (j, s))).collect();
    if pairs.is_empty() {
        return Vec::new();
    }
    let verse_count = verse_of.last().map_or(0, |v| v + 1);
    let mut verse_words: Vec<Vec<String>> = vec![Vec::new(); verse_count];
    for (j, w) in lyrics.iter().enumerate() {
        verse_words[verse_of[j]].push(w.clone());
    }

    let mut out = Vec::new();
    for g in 0..=pairs.len() {
        let left = if g > 0 { Some(pairs[g - 1]) } else { None };
        let right = pairs.get(g).copied();
        let from = left.map_or(0, |(_, s)| s + 1);
        let to = right.map_or(n, |(_, s)| s);
        if to < from + min_extra.min(min_ending) {
            continue;
        }
        let (after_verse, before_verse) = (
            left.map(|(j, _)| verse_of[j]),
            right.map(|(j, _)| verse_of[j]),
        );
        if after_verse.is_some() && after_verse == before_verse {
            continue; // inside a verse: heard words that are not in it, not a passage of their own
        }
        let run = &heard[from..to];
        let r = run.len();

        // The last line(s) of the verse before, sung again (once or several times)
        let ending = after_verse.and_then(|a| {
            let offsets = &line_starts[a];
            (1..offsets.len()).rev().find_map(|i| {
                tile_ending(run, &verse_words[a][offsets[i]..]).map(|parts| (a, i, parts))
            })
        });
        if r < min_extra && ending.is_none() {
            continue;
        }

        // Sung before, with a lyrics verse among it?
        let mut best: Option<(f64, usize)> = None;
        for w in (0..=n - r).filter(|&w| w + r <= from || w >= to) {
            let mut verses_here = vec![0usize; verse_count];
            for slot in &owner[w..w + r] {
                if let Some(j) = *slot {
                    verses_here[verse_of[j]] += 1;
                }
            }
            let Some((verse, &count)) = verses_here
                .iter()
                .enumerate()
                .max_by_key(|&(v, &c)| (c, std::cmp::Reverse(v)))
            else {
                continue;
            };
            if count == 0 {
                continue;
            }
            let similarity = lcs(run, &heard[w..w + r]) as f64 / r as f64;
            if best.is_none_or(|(b, _)| similarity > b + 1e-9) {
                best = Some((similarity, verse));
            }
        }
        // ... or the lyrics have it as a verse of their own
        for (v, words) in verse_words.iter().enumerate() {
            let similarity = lcs(run, words) as f64 / r as f64;
            if best.is_none_or(|(b, _)| similarity > b + 1e-9) {
                best = Some((similarity, v));
            }
        }
        // Several repeats of one lyrics verse in a row (the chorus sung four times, written once)
        {
            let tiles = verse_words
                .iter()
                .enumerate()
                .find_map(|(v, words)| tile_repeats(run, words, 3).map(|t| (v, t)));
            if let Some((v, parts)) = tiles {
                for (a, b) in parts {
                    out.push(Extra {
                        first: from + a,
                        last: from + b,
                        after_verse,
                        before_verse,
                        kind: ExtraKind::Repeat(v),
                    });
                }
                continue;
            }
        }
        if let Some((a, i, parts)) = ending {
            for (x, y) in parts {
                out.push(Extra {
                    first: from + x,
                    last: from + y,
                    after_verse,
                    before_verse,
                    kind: ExtraKind::RepeatEnd {
                        verse: a,
                        from_line: i,
                    },
                });
            }
            continue;
        }
        // The verse before is only the start of the verse this sounds like, and this is the rest of it (lyrics that write
        // "Hey Jude..." for the whole chorus)
        let continues = |source: usize| {
            let Some(a) = after_verse.filter(|&a| a != source) else {
                return false;
            };
            let (start, whole) = (&verse_words[a], &verse_words[source]);
            start.len() < whole.len()
                && lcs(start, &whole[..start.len()]) as f64
                    >= MIN_REPEAT_SIMILARITY * start.len() as f64
                && lcs(run, &whole[start.len()..]) as f64 >= MIN_REPEAT_SIMILARITY * r as f64
        };
        // ... or the verse before is sung elsewhere in the song with this right after it
        let continues_elsewhere = || {
            let Some(a) = after_verse else { return false };
            let start = &verse_words[a];
            let l = start.len();
            if l == 0 || lcs(run, start) as f64 >= MIN_REPEAT_SIMILARITY * r.min(l) as f64 {
                return false; // this is the verse again, not what follows it
            }
            (0..n.saturating_sub(l + r) + 1).any(|w| {
                let (end, run_end) = (w + l, w + l + r);
                run_end <= n
                    && (run_end <= from || w >= to)
                    && lcs(start, &heard[w..end]) as f64 >= MIN_REPEAT_SIMILARITY * l as f64
                    && lcs(run, &heard[end..run_end]) as f64 >= MIN_REPEAT_SIMILARITY * r as f64
            })
        };
        let kind = match best {
            _ if continues_elsewhere() => ExtraKind::Tail,
            Some((similarity, verse))
                if similarity >= MIN_REPEAT_SIMILARITY && continues(verse) =>
            {
                ExtraKind::Tail
            }
            Some((similarity, verse)) if similarity >= MIN_REPEAT_SIMILARITY => {
                ExtraKind::Repeat(verse)
            }
            _ if left.is_some_and(|(_, s)| starts[from] - starts[s] <= TAIL_GAP_SECONDS) => {
                ExtraKind::Tail
            }
            _ => ExtraKind::Other,
        };
        out.push(Extra {
            first: from,
            last: to - 1,
            after_verse,
            before_verse,
            kind,
        });
    }
    out
}

/// A verse's lines as the studio shows them (whitespace tidied)
fn split_lines(text: &str) -> Vec<String> {
    text.split('\n')
        .map(py::strip)
        .filter(|l| !l.is_empty())
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

/// A verse's lines as the units they are timed in
fn split_verse(text: &str) -> Vec<Vec<String>> {
    split_lines(text)
        .iter()
        .map(|l| l.split_whitespace().flat_map(units).collect())
        .collect()
}

fn clock(seconds: f64) -> String {
    let s = seconds.max(0.0).round() as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// Time every verse, line and word. `karaoke_minus_singer` is added to the transcript's times (the karaoke recording's time
/// of a moment minus the singer recording's time of it). `whole_song` is false when the transcript is only a piece of the
/// song (one verse timed again), where words around the piece are not extra.
pub fn time_words(
    verse_texts: &[String],
    transcript: &[Word],
    karaoke_minus_singer: f64,
    whole_song: bool,
) -> Result<Timed, String> {
    let verses: Vec<Vec<Vec<String>>> = verse_texts.iter().map(|t| split_verse(t)).collect();
    let line_texts: Vec<Vec<String>> = verse_texts.iter().map(|t| split_lines(t)).collect();
    if verses.iter().flatten().flatten().next().is_none() {
        return Err("אין מילים לתזמון. הוסף מילים קודם.".into());
    }
    if transcript.is_empty() {
        return Err("לא זוהו מילים בהקלטת הזמר. ודא שזו הקלטה עם שירה.".into());
    }
    // Heard and written text are compared in the same units (a character at a time in Japanese)
    let heard = heard_units(transcript);
    let transcript = &heard[..];
    let kept = drop_bunched(transcript);
    let (mut timed, extras) = time_verses(
        &verses,
        &line_texts,
        transcript,
        &kept,
        karaoke_minus_singer,
        whole_song,
    );
    let time_of = |s: usize| transcript[kept[s]].start + karaoke_minus_singer - LEAD_SECONDS;

    // Repeats the lyrics leave out are returned as optional suggestions instead of modifying the lyrics automatically,
    // because a misheard transcription can also look like a repeat.
    let mut suggested_repeats = Vec::new();
    for e in &extras {
        let (a, b) = (e.after_verse.map(|v| v + 1), e.before_verse.map(|v| v + 1));
        let place = match (a, b) {
            (Some(a), Some(b)) => format!("בין בית {} לבית {}", a, b),
            (Some(a), None) => format!("אחרי בית {}", a),
            (None, Some(b)) => format!("לפני בית {}", b),
            (None, None) => String::new(),
        };
        let start = time_of(e.first).max(0.0);
        let end = (transcript[kept[e.last]].end + karaoke_minus_singer).max(0.0);
        let when = format!("{}–{}", clock(start), clock(end));
        let heard: Vec<&str> = (e.first..=e.last)
            .take(8)
            .map(|s| transcript[kept[s]].text.as_str())
            .collect();
        let heard = format!(
            "{}{}",
            heard.join(" "),
            if e.last - e.first >= 8 { "…" } else { "" }
        );
        match &e.kind {
            ExtraKind::Repeat(v) => {
                let message = format!(
                    "{} ({}) נשמע שוב בית {} שאינו כתוב במילים: ״{}״",
                    place,
                    when,
                    v + 1,
                    heard
                );
                suggested_repeats.push(json!({
                    "after_verse": e.after_verse,
                    "source_verse": v,
                    "from_line": 0,
                    "text": verse_texts[*v],
                    "start_time": round2(start),
                    "end_time": round2(end),
                    "heard": heard,
                    "message": message,
                }));
            }
            ExtraKind::RepeatEnd { verse, from_line } => {
                let message = format!(
                    "{} ({}) נשמעות שוב השורות האחרונות של בית {} (משורה {}) שאינן כתובות במילים: ״{}״",
                    place,
                    when,
                    verse + 1,
                    from_line + 1,
                    heard
                );
                suggested_repeats.push(json!({
                    "after_verse": e.after_verse,
                    "source_verse": verse,
                    "from_line": from_line,
                    "text": line_texts[*verse][*from_line..].join("\n"),
                    "start_time": round2(start),
                    "end_time": round2(end),
                    "heard": heard,
                    "message": message,
                }));
            }
            ExtraKind::Tail => {
                timed.warnings.push(format!(
                    "אחרי בית {} ({}) נשמעות עוד מילים שאינן במילים: ״{}״. הבית נשאר על המסך עד שהן נגמרות",
                    e.after_verse.map_or(0, |v| v + 1),
                    when,
                    heard
                ));
            }
            ExtraKind::Other => {
                timed.warnings.push(format!(
                    "{} ({}) נשמעו {} מילים שאינן במילים: ״{}״. בזמן הקטע הזה לא מוצג בית",
                    place,
                    when,
                    e.last - e.first + 1,
                    heard
                ));
            }
        }
    }
    timed.verses = verse_texts.to_vec();
    timed.inserted = Vec::new();
    timed.suggested_repeats = suggested_repeats;
    Ok(timed)
}

/// `time_words` for verses split into lines of words and the words that survived `drop_bunched` (indexes into the transcript).
/// Also returns the stretches heard that are not in the lyrics (when `find` is set).
fn time_verses(
    verses: &[Vec<Vec<String>>],
    line_texts: &[Vec<String>],
    transcript: &[Word],
    kept: &[usize],
    karaoke_minus_singer: f64,
    find: bool,
) -> (Timed, Vec<Extra>) {
    let lyrics: Vec<String> = verses.iter().flatten().flatten().cloned().collect();
    let verse_of: Vec<usize> = verses
        .iter()
        .enumerate()
        .flat_map(|(v, verse)| std::iter::repeat_n(v, verse.iter().map(|l| l.len()).sum()))
        .collect();
    let sung: Vec<String> = kept.iter().map(|&k| transcript[k].text.clone()).collect();
    let matched = align_verses(&sung, &lyrics, &verse_of);
    let found = matched.iter().filter(|m| m.is_some()).count();
    let mut warnings = Vec::new();
    if (found as f64) < MIN_MATCH_SHARE * lyrics.len() as f64 {
        warnings.push(format!("זוהו בהקלטה רק {} מתוך {} מילות השיר. ייתכן שההקלטה או המילים לא תואמות, ולכן התזמון עלול להיות לא מדויק", found, lyrics.len()));
    }
    let extras = if find {
        let heard: Vec<String> = sung.iter().map(|w| normalize(w)).collect();
        let lyrics_normalized: Vec<String> = lyrics.iter().map(|w| normalize(w)).collect();
        let starts: Vec<f64> = kept.iter().map(|&k| transcript[k].start).collect();
        let unspaced = lyrics.iter().any(|w| w.chars().any(is_unspaced));
        let (min_extra, min_ending) = if unspaced {
            (MIN_EXTRA_CHARACTERS, MIN_ENDING_CHARACTERS)
        } else {
            (MIN_EXTRA_WORDS, MIN_ENDING_WORDS)
        };
        // Where each line of each verse starts among the verse's words
        let line_starts: Vec<Vec<usize>> = verses
            .iter()
            .map(|verse| {
                let mut at = 0;
                verse
                    .iter()
                    .map(|line| {
                        let start = at;
                        at += line.len();
                        start
                    })
                    .collect()
            })
            .collect();
        find_extras(
            &heard,
            &lyrics_normalized,
            &verse_of,
            &matched,
            &starts,
            &line_starts,
            min_extra,
            min_ending,
        )
    } else {
        Vec::new()
    };
    // Where each verse's rest ends: the last word of the stretch that follows it
    let mut tail_end: Vec<Option<f64>> = vec![None; verses.len()];
    for e in extras.iter().filter(|e| e.kind == ExtraKind::Tail) {
        if let Some(v) = e.after_verse {
            tail_end[v] = Some(
                (transcript[kept[e.last]].start + karaoke_minus_singer - LEAD_SECONDS).max(0.0),
            );
        }
    }

    // Each verse's words with the time the voice starts them (on the karaoke timeline), then the missing ones filled in
    let mut per_verse: Vec<Option<Vec<f64>>> = Vec::new();
    let mut k = 0;
    for (vi, verse) in verses.iter().enumerate() {
        let words: Vec<String> = verse.iter().flatten().cloned().collect();
        let heard: Vec<Option<f64>> = (0..words.len())
            .map(|i| {
                matched[k + i].map(|s| {
                    (transcript[kept[s]].start + karaoke_minus_singer - LEAD_SECONDS).max(0.0)
                })
            })
            .collect();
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
        let cap = next_start.map_or(f64::INFINITY, |n| n - 0.1);
        // The last word ends a little after it starts, but not after the next verse starts
        let last = *starts.last().unwrap();
        let end = (last + 0.8).min(cap).max(last + 0.3);
        // The verse stays on screen while its omitted lines are sung
        let shown_until = tail_end[vi].map_or(end, |t| (t + 0.8).min(cap).max(end));
        let mut lines = Vec::new();
        let mut at = 0;
        for (li, line) in verse.iter().enumerate() {
            let words: Vec<Value> = line
                .iter()
                .enumerate()
                .map(|(j, w)| {
                    let i = at + j;
                    let word_end = starts.get(i + 1).copied().unwrap_or(end);
                    json!({"text": w, "start_time": round2(starts[i]), "end_time": round2(word_end.max(starts[i]))})
                })
                .collect();
            let (ls, le) = (
                words[0]["start_time"].clone(),
                words.last().unwrap()["end_time"].clone(),
            );
            lines.push(json!({"text": line_texts[vi][li], "start_time": ls, "end_time": le, "words": words}));
            at += line.len();
        }
        timings.push(json!({"start_time": round2(starts[0]), "end_time": round2(shown_until.max(starts[0] + 0.1))}));
        lines_out.push(Value::Array(lines));
    }
    (
        Timed {
            timings,
            lines: lines_out,
            warnings,
            verses: Vec::new(),
            inserted: Vec::new(),
            suggested_repeats: Vec::new(),
        },
        extras,
    )
}

/// The result as the API returns it.
pub fn to_json(timed: Timed, extra: Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("timings".into(), Value::Array(timed.timings));
    out.insert("lines".into(), Value::Array(timed.lines));
    out.insert("warnings".into(), json!(timed.warnings));
    out.insert("verses".into(), json!(timed.verses));
    out.insert("inserted".into(), Value::Array(timed.inserted));
    out.insert(
        "suggested_repeats".into(),
        Value::Array(timed.suggested_repeats),
    );
    out.extend(extra);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(text: &str, start: f64) -> Word {
        Word {
            text: text.into(),
            start,
            end: start + 0.3,
        }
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
        assert_eq!(
            align(&sung, &lyrics),
            vec![
                Some(0),
                Some(1),
                Some(2),
                None,
                Some(4),
                Some(5),
                Some(6),
                None
            ]
        );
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
        assert_eq!(
            starts,
            vec![5.0 - GUESSED_WORD_SECONDS, 5.0, 5.0 + GUESSED_WORD_SECONDS]
        );
    }

    #[test]
    fn words_given_the_same_moment_are_spread_apart() {
        let mut t = vec![8.8, 8.8, 8.8, 9.6];
        spread_ties(&mut t, None);
        assert!(
            (t[1] - 9.067).abs() < 0.01 && (t[2] - 9.333).abs() < 0.01 && t[3] == 9.6,
            "{:?}",
            t
        );
        let mut t = vec![1.0, 1.0];
        spread_ties(&mut t, Some(5.0));
        assert_eq!(t, vec![1.0, 1.3]);
    }

    #[test]
    fn a_whole_song_from_a_transcript() {
        let verses = vec![
            "Listen baby\nAin't no mountain".to_string(),
            "If you need me".to_string(),
            "Never heard".to_string(),
        ];
        let transcript = vec![
            w("Listen,", 6.0),
            w("baby.", 7.0),
            w("Ain't", 8.0),
            w("no", 8.4),
            w("mountain", 8.8),
            w("If", 16.0),
            w("you", 16.3),
            w("need", 16.6),
            w("me", 17.0),
        ];
        // The karaoke recording runs 0.5 s behind the singer recording
        let timed = time_words(&verses, &transcript, 0.5, true).unwrap();
        let first = &timed.lines[0][0]["words"][0];
        assert_eq!(first["text"], "Listen");
        // 6.0 + 0.5 shift - 0.2 lead
        assert_eq!(first["start_time"], 6.3);
        assert_eq!(timed.timings[0]["start_time"], 6.3);
        assert_eq!(timed.timings[1]["start_time"], 16.3);
        // The second line of verse 1 is its own line; every word ends where the next starts
        assert_eq!(timed.lines[0][1]["words"][0]["start_time"], 8.3);
        assert_eq!(
            timed.lines[0][0]["words"][1]["end_time"],
            7.3 + 0.0 + (8.3 - 7.3)
        );
        // A verse nobody sang is left untimed, with a warning
        assert!(timed.timings[2]["start_time"].is_null());
        assert!(timed.lines[2].is_null());
        assert!(timed.warnings.iter().any(|m| m.contains("בית 3")));
    }

    /// "v1 | chorus | v2 | chorus" sung, with the chorus's words spread at 0.4 s from `at`
    fn sing(text: &str, at: f64) -> Vec<Word> {
        text.split_whitespace()
            .enumerate()
            .map(|(i, t)| w(t, at + 0.4 * i as f64))
            .collect()
    }

    #[test]
    fn a_chorus_the_lyrics_write_once_or_only_the_start_of() {
        let chorus = "hey jude dont make it bad take a sad song";
        let v1 = "remember to let her into your heart";
        let v2 = "and anytime you feel the pain";
        let mut t = sing(v1, 0.0);
        t.extend(sing(chorus, 10.0));
        t.extend(sing(v2, 20.0));
        t.extend(sing(chorus, 30.0));
        // Written in full: the second chorus is suggested as an optional repeat, without modifying the lyrics
        let verses = vec![v1.to_string(), chorus.to_string(), v2.to_string()];
        let timed = time_words(&verses, &t, 0.0, true).unwrap();
        assert_eq!(timed.verses, verses);
        assert!(timed.inserted.is_empty());
        assert_eq!(timed.timings.len(), 3);
        assert_eq!(timed.timings[1]["start_time"], 9.8);
        assert_eq!(timed.suggested_repeats.len(), 1);
        assert_eq!(timed.suggested_repeats[0]["after_verse"], 2);
        assert_eq!(timed.suggested_repeats[0]["source_verse"], 1);
        assert_eq!(timed.suggested_repeats[0]["from_line"], 0);
        assert_eq!(timed.suggested_repeats[0]["text"], chorus);
        assert_eq!(timed.suggested_repeats[0]["start_time"], 29.8);
        assert!(
            timed.suggested_repeats[0]["message"]
                .as_str()
                .unwrap()
                .contains("בית 2"),
            "{:?}",
            timed.suggested_repeats
        );

        // Accepting the suggestion (adding the chorus after verse 3) and re-timing times all 4 verses cleanly
        let expanded = vec![
            v1.to_string(),
            chorus.to_string(),
            v2.to_string(),
            chorus.to_string(),
        ];
        let retimed = time_words(&expanded, &t, 0.0, true).unwrap();
        assert_eq!(retimed.verses, expanded);
        assert!(retimed.suggested_repeats.is_empty());
        assert_eq!(retimed.timings[1]["start_time"], 9.8);
        assert_eq!(retimed.timings[3]["start_time"], 29.8);

        // Only the start of the chorus is written: its omitted rest is a tail of it, and the second chorus is suggested
        let verses = vec![v1.to_string(), "hey jude dont".to_string(), v2.to_string()];
        let timed = time_words(&verses, &t, 0.0, true).unwrap();
        assert_eq!(timed.verses, verses);
        assert_eq!(timed.suggested_repeats.len(), 1);
        assert_eq!(timed.suggested_repeats[0]["text"], "hey jude dont");
        // The chorus stays up while its omitted lines are sung (the last of them starts at 10 + 0.4 * 9 - 0.2)
        let end = timed.timings[1]["end_time"].as_f64().unwrap();
        assert!(end > 13.4 && end < 20.0, "{}", end);
        assert!(timed.timings.iter().all(|t| !t["start_time"].is_null()));
    }

    #[test]
    fn a_verse_stays_on_one_repeat_of_its_chorus() {
        // The first chorus has a misheard word, the second another: the verse must not be stitched from both
        let chorus = "hey jude dont make it bad take a sad song and make it better";
        let first = chorus.replace("make it bad", "bake it bad");
        let second = chorus.replace("sad song", "sad sock");
        let mut t = sing(&first, 0.0);
        t.extend(sing(
            "verse words that are not in the lyrics at all really",
            20.0,
        ));
        t.extend(sing(&second, 40.0));
        let timed = time_words(&[chorus.to_string()], &t, 0.0, true).unwrap();
        let words = &timed.lines[0][0]["words"];
        let start = words[0]["start_time"].as_f64().unwrap();
        let last = words.as_array().unwrap().last().unwrap()["start_time"]
            .as_f64()
            .unwrap();
        assert!(last - start < 8.0, "{} .. {}", start, last);
    }

    #[test]
    fn a_window_or_a_few_extra_words_add_no_verses() {
        let verses = vec!["one two three four five six".to_string()];
        let t = sing(
            "one two yeah yeah yeah yeah yeah yeah three four five six",
            0.0,
        );
        let timed = time_words(&verses, &t, 0.0, true).unwrap();
        assert_eq!(timed.verses, verses);
        assert!(timed.suggested_repeats.is_empty());
        // A window of the song holds words of the neighbours, not extra passages
        let t = sing(
            "one two three four five six and then seven more words follow here",
            0.0,
        );
        let windowed = time_words(&verses, &t, 0.0, false).unwrap();
        assert_eq!(windowed.verses, verses);
        assert!(windowed.suggested_repeats.is_empty());
        let timed = time_words(&verses, &t, 0.0, true).unwrap();
        assert_eq!(timed.verses, verses);
        assert!(timed.warnings.iter().any(|m| m.contains("אחרי בית 1")));
    }

    #[test]
    fn the_last_lines_of_a_verse_sung_again_are_suggested_as_repeats() {
        let v1 = "one two three four\nfive six seven eight";
        let v2 = "alpha beta gamma delta epsilon zeta";
        let ending = "five six seven eight";
        // The last line is sung a second and a third time: two short verse suggestions, lyrics untouched
        let mut t = sing("one two three four five six seven eight", 0.0);
        t.extend(sing(ending, 5.0));
        t.extend(sing(ending, 8.0));
        t.extend(sing(v2, 20.0));
        let verses = vec![v1.to_string(), v2.to_string()];
        let timed = time_words(&verses, &t, 0.0, true).unwrap();
        assert_eq!(timed.verses, verses);
        assert!(timed.inserted.is_empty());
        assert_eq!(timed.suggested_repeats.len(), 2);
        assert_eq!(timed.suggested_repeats[0]["after_verse"], 0);
        assert_eq!(timed.suggested_repeats[0]["source_verse"], 0);
        assert_eq!(timed.suggested_repeats[0]["from_line"], 1);
        assert_eq!(timed.suggested_repeats[0]["text"], ending);
        assert_eq!(timed.suggested_repeats[0]["start_time"], 4.8);
        assert_eq!(timed.suggested_repeats[1]["text"], ending);
        assert_eq!(timed.suggested_repeats[1]["start_time"], 7.8);
        assert!(timed.timings.iter().all(|t| !t["start_time"].is_null()));

        // Accepting both suggested endings and re-timing times all 4 verses cleanly
        let expanded = vec![
            v1.to_string(),
            ending.to_string(),
            ending.to_string(),
            v2.to_string(),
        ];
        let retimed = time_words(&expanded, &t, 0.0, true).unwrap();
        assert!(retimed.suggested_repeats.is_empty());
        assert_eq!(retimed.timings[1]["start_time"], 4.8);
        assert_eq!(retimed.timings[2]["start_time"], 7.8);

        // Three words sung again is below the usual size of an extra passage, but it is the end of the verse just before
        let mut t = sing("one two three four five six seven eight", 0.0);
        t.extend(sing("six seven eight", 6.0));
        t.extend(sing(v2, 20.0));
        let timed = time_words(&[v1.to_string(), v2.to_string()], &t, 0.0, true).unwrap();
        assert_eq!(timed.verses.len(), 2, "{:?}", timed.verses);
        assert_eq!(timed.suggested_repeats.len(), 1);
        assert_eq!(timed.suggested_repeats[0]["text"], "five six seven eight");
    }

    #[test]
    fn a_chorus_sung_many_times_and_a_chorus_written_as_its_start() {
        let chorus = "you are the best there is no one like you";
        let mut t = sing("a b c d e f g h", 0.0);
        for k in 0..4 {
            t.extend(sing(chorus, 10.0 + 10.0 * k as f64));
        }
        // Written once, the last time only as its first words
        let verses = vec![
            "a b c d e f g h".to_string(),
            chorus.to_string(),
            "you are".to_string(),
        ];
        let timed = time_words(&verses, &t, 0.0, true).unwrap();
        // The chorus is suggested twice without mutating the lyrics
        assert_eq!(timed.verses, verses);
        assert!(timed.inserted.is_empty());
        assert_eq!(timed.suggested_repeats.len(), 2);
        assert_eq!(timed.suggested_repeats[0]["after_verse"], 0);
        assert_eq!(timed.suggested_repeats[0]["source_verse"], 1);
        assert_eq!(timed.suggested_repeats[0]["text"], chorus);
        assert_eq!(timed.suggested_repeats[1]["after_verse"], 0);
        assert!(timed.timings.iter().all(|t| !t["start_time"].is_null()));
        // The last verse stays on screen through the rest of the chorus
        assert!(timed.timings[2]["end_time"].as_f64().unwrap() > 43.5);

        // Accepting both suggestions produces the full 5-verse song with all choruses timed
        let expanded = vec![
            "a b c d e f g h".to_string(),
            chorus.to_string(),
            chorus.to_string(),
            chorus.to_string(),
            "you are".to_string(),
        ];
        let retimed = time_words(&expanded, &t, 0.0, true).unwrap();
        assert!(retimed.suggested_repeats.is_empty());
        assert!(retimed.timings.iter().all(|t| !t["start_time"].is_null()));
        assert!(retimed.timings[4]["end_time"].as_f64().unwrap() > 43.5);
    }

    #[test]
    fn unspaced_scripts_are_cut_into_characters_and_spaced_ones_are_not() {
        assert_eq!(units("かっこいい"), vec!["か", "っ", "こ", "い", "い"]);
        // Opening brackets go with the next character, closing ones and marks with the one before; a Latin run stays whole
        assert_eq!(units("「ヒーロー」"), vec!["「ヒ", "ー", "ロ", "ー」"]);
        assert_eq!(units("LINEだって"), vec!["LINE", "だ", "っ", "て"]);
        assert_eq!(units("ふ\u{3099}"), vec!["ふ\u{3099}"]);
        assert_eq!(units("don't"), vec!["don't"]);
        assert_eq!(units("baby."), vec!["baby."]);
        assert_eq!(units("שלום,"), vec!["שלום,"]);
        assert_eq!(units("-"), vec!["-"]);
        // Thai: the vowel written first goes with its consonant, the marks with theirs
        assert_eq!(units("เที่ยว"), vec!["เที่", "ย", "ว"]);
        for text in [
            "あぁ 本当に愛してやまない貴方のこと",
            "「またね」ってひとりごと",
            "abc(def) ghi",
            "(-)",
        ] {
            for chunk in text.split_whitespace() {
                assert_eq!(units(chunk).concat(), chunk);
            }
        }
    }

    #[test]
    fn heard_japanese_tokens_are_cut_and_punctuation_joins_the_character_before() {
        let heard = vec![
            Word {
                text: "ありがとう".into(),
                start: 1.0,
                end: 2.0,
            },
            Word {
                text: "。".into(),
                start: 2.0,
                end: 2.0,
            },
            Word {
                text: "LINE".into(),
                start: 3.0,
                end: 3.4,
            },
        ];
        let units = heard_units(&heard);
        assert_eq!(
            units.iter().map(|u| u.text.as_str()).collect::<Vec<_>>(),
            vec!["あ", "り", "が", "と", "う。", "LINE"]
        );
        assert!((units[1].start - 1.2).abs() < 1e-9 && (units[4].end - 2.0).abs() < 1e-9);
    }

    #[test]
    fn characters_sung_fast_are_not_bunched_but_a_squeezed_phrase_is() {
        // Four characters in 0.4 s is ordinary Japanese singing
        let fast: Vec<Word> = (0..4).map(|i| w("あ", 1.0 + 0.1 * i as f64)).collect();
        assert_eq!(drop_bunched(&fast), vec![0, 1, 2, 3]);
        let squeezed: Vec<Word> = (0..9).map(|i| w("あ", 1.0 + 0.01 * i as f64)).collect();
        assert!(drop_bunched(&squeezed).is_empty());
    }

    #[test]
    fn a_japanese_song_is_timed_character_by_character() {
        let verses = vec![
            "かっこいいから\n好きだから".to_string(),
            "「ヒーロー」\nLINE だってしたい".to_string(),
            "夜空に月が昇る".to_string(),
        ];
        let line = |text: &str, at: f64| -> Vec<Word> {
            let mut out: Vec<Word> = text
                .chars()
                .enumerate()
                .map(|(i, c)| w(&c.to_string(), at + 0.15 * i as f64))
                .collect();
            out.push(w("。", at + 0.15 * text.chars().count() as f64));
            out
        };
        let mut t = line("かっこいいから", 5.0);
        t.extend(line("好きだから", 8.0));
        t.extend(line("ヒーロー", 12.0));
        t.push(w("LINE", 14.0));
        t.extend(line("だってしたい", 14.5));
        let timed = time_words(&verses, &t, 0.0, true).unwrap();
        // The line text is the written line, the words are its characters (the Latin word stays whole)
        assert_eq!(timed.lines[0][0]["text"], "かっこいいから");
        assert_eq!(timed.lines[0][0]["words"].as_array().unwrap().len(), 7);
        assert_eq!(timed.lines[1][0]["text"], "「ヒーロー」");
        assert_eq!(timed.lines[1][1]["text"], "LINE だってしたい");
        let words: Vec<&str> = timed.lines[1][1]["words"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w["text"].as_str().unwrap())
            .collect();
        assert_eq!(words, vec!["LINE", "だ", "っ", "て", "し", "た", "い"]);
        // Each character starts when it was sung (less the lead)
        assert_eq!(
            timed.lines[0][0]["words"][1]["start_time"],
            round2(5.15 - LEAD_SECONDS)
        );
        assert_eq!(timed.timings[0]["start_time"], round2(5.0 - LEAD_SECONDS));
        assert_eq!(timed.timings[1]["start_time"], round2(12.0 - LEAD_SECONDS));
        // The last verse was not sung at all
        assert!(timed.timings[2]["start_time"].is_null());
        assert_eq!(timed.verses, verses);
    }
}
