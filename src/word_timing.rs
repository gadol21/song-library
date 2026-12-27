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
use crate::scribe::{AlignedWord, Word};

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

/// Fold Hebrew final letters (sofiot) to their medial forms so split/merged words compare cleanly
/// (e.g. "יום" + "הולדת" vs "יומולדת", "מם" + "נו" vs "ממנו").
fn fold_char(c: char) -> char {
    match c {
        'ך' => 'כ',
        'ם' => 'מ',
        'ן' => 'נ',
        'ף' => 'פ',
        'ץ' => 'צ',
        _ => c,
    }
}

/// Lowercase letters and digits only: how words are compared between what was sung and the lyrics (so "Ain't", "Aint",
/// "'Cause" and "cause," are the same as their counterparts, and so are Hebrew words with or without a geresh, niqqud,
/// or final-letter variation).
fn normalize(word: &str) -> String {
    word.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .map(fold_char)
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
    heard_units_with_losses(transcript, None).0
}

/// Minimum per-word duration and inter-word onset spacing for a rapid short-syllable run
/// (e.g. fast "לה לה לה לה" singing) to be preserved instead of dropped as a collapsed Scribe bunch.
const MIN_RAPID_SYLLABLE_DURATION: f64 = 0.04;
const MIN_RAPID_SYLLABLE_STEP: f64 = 0.08;
const MAX_RAPID_SYLLABLE_OVERLAP: f64 = 0.05;
const MAX_RAPID_SYLLABLE_CHARS: usize = 3;

/// If `unit` is a spaced-script token whose alphanumeric core is an exact 3+ repetition of a 2–3 character
/// syllable (e.g. "להלהלה", "נהנהנה", "lalala"), split it into those syllables while keeping any leading/trailing
/// punctuation attached to the first/last piece.
fn split_repeated_syllable(unit: &str) -> Option<Vec<String>> {
    if unit.chars().any(is_unspaced) {
        return None;
    }
    let chars: Vec<char> = unit.chars().collect();
    let first_alnum = chars.iter().position(|c| c.is_alphanumeric())?;
    let last_alnum = chars.iter().rposition(|c| c.is_alphanumeric())?;
    let core = &chars[first_alnum..=last_alnum];
    if !core.iter().all(|c| c.is_alphanumeric()) || core.len() < 6 {
        return None;
    }
    let norm: Vec<char> = core
        .iter()
        .flat_map(|c| c.to_lowercase())
        .map(fold_char)
        .collect();
    for syl_len in 2..=3 {
        if !norm.len().is_multiple_of(syl_len) || norm.len() / syl_len < 3 {
            continue;
        }
        let first = &norm[..syl_len];
        if norm.chunks_exact(syl_len).all(|chunk| chunk == first) {
            let count = norm.len() / syl_len;
            let prefix: String = chars[..first_alnum].iter().collect();
            let suffix: String = chars[last_alnum + 1..].iter().collect();
            let mut out = Vec::with_capacity(count);
            for k in 0..count {
                let mut piece = String::new();
                if k == 0 {
                    piece.push_str(&prefix);
                }
                for &c in &core[k * syl_len..(k + 1) * syl_len] {
                    piece.push(c);
                }
                if k + 1 == count {
                    piece.push_str(&suffix);
                }
                out.push(piece);
            }
            return Some(out);
        }
    }
    None
}

fn heard_units_with_losses(
    transcript: &[Word],
    losses: Option<&[f64]>,
) -> (Vec<Word>, Vec<Option<f64>>) {
    let mut out: Vec<Word> = Vec::with_capacity(transcript.len());
    let mut out_losses: Vec<Option<f64>> = Vec::with_capacity(transcript.len());
    for (i, word) in transcript.iter().enumerate() {
        let parts: Vec<String> = units(&word.text)
            .into_iter()
            .flat_map(|u| match split_repeated_syllable(&u) {
                Some(split) => split,
                None => vec![u],
            })
            .collect();
        if !has_letters(&word.text) {
            if let Some(last) = out.last_mut() {
                last.text.push_str(&word.text);
            }
            continue;
        }
        let loss = losses
            .and_then(|ls| ls.get(i).copied())
            .filter(|v| v.is_finite() && *v >= 0.0);
        let n = parts.len();
        let span = word.end - word.start;
        for (k, text) in parts.into_iter().enumerate() {
            let (start, end) = (
                word.start + span * k as f64 / n as f64,
                word.start + span * (k + 1) as f64 / n as f64,
            );
            out.push(Word { text, start, end });
            out_losses.push(loss);
        }
    }
    (out, out_losses)
}

/// True when a dense window of spaced-script words looks like genuinely sung rapid short syllables
/// (e.g. fast "לה לה לה לה" at 8–12 syllables/sec) rather than a collapsed/overlapping Scribe or FA pile-up.
fn is_clean_rapid_syllable_run(run: &[Word]) -> bool {
    if run.len() < 2 {
        return false;
    }
    for w in run {
        let len = normalize(&w.text).chars().count();
        if len == 0 || len > MAX_RAPID_SYLLABLE_CHARS {
            return false;
        }
        if w.end - w.start < MIN_RAPID_SYLLABLE_DURATION {
            return false;
        }
    }
    run.windows(2).all(|pair| {
        let (a, b) = (&pair[0], &pair[1]);
        b.start - a.start >= MIN_RAPID_SYLLABLE_STEP
            && a.end <= b.start + MAX_RAPID_SYLLABLE_OVERLAP
    })
}

/// Indexes of the words that are kept: those not part of a run of `BUNCH_WORDS` or more starting within `BUNCH_SECONDS`
/// (`BUNCH_CHARACTERS` when the run is single characters of an unspaced script, which are sung several to a second).
/// Clean rapid runs of short syllables with real durations and rhythmic spacing are preserved.
pub fn drop_bunched(words: &[Word]) -> Vec<usize> {
    let mut dropped = vec![false; words.len()];
    let mut i = 0;
    while i < words.len() {
        let mut j = i;
        while j + 1 < words.len() && words[j + 1].start - words[i].start < BUNCH_SECONDS {
            j += 1;
        }
        let has_unspaced = words[i..=j].iter().any(|w| w.text.chars().any(is_unspaced));
        let needed = if has_unspaced {
            BUNCH_CHARACTERS
        } else {
            BUNCH_WORDS
        };
        if j + 1 - i >= needed && (has_unspaced || !is_clean_rapid_syllable_run(&words[i..=j])) {
            dropped[i..=j].iter_mut().for_each(|d| *d = true);
            i = j + 1;
        } else {
            i += 1;
        }
    }
    (0..words.len()).filter(|&k| !dropped[k]).collect()
}

/// Alignment scores (scaled x100 for deterministic integer DP). Words heard that are not in the lyrics cost little
/// between verses (a repeated chorus the lyrics leave out, an intro, an outro) and much inside a verse, so a verse stays
/// on one stretch of the recording instead of borrowing words from several repeats of the same chorus.
const MATCH: i32 = 800;
/// Score for phonetic vocalization equivalence (e.g. "לה" <-> "לא", "אההה" <-> "אה"): strictly below exact `MATCH`.
const VOCALIZATION_MATCH: i32 = 600;
const MISMATCH: i32 = -400;
const NOT_HEARD: i32 = -400;
const EXTRA_INSIDE_VERSE: i32 = -500;
const EXTRA_BETWEEN_VERSES: i32 = -200;
/// Minimum character similarity for a 1:1 fuzzy match (requires at least 3 characters in the longer word so short
/// unrelated words like "no"/"to" never match).
const MIN_FUZZY_SIMILARITY: f64 = 0.60;
/// Minimum character similarity for a 2:1 or 1:2 split/merge match.
const MIN_MERGE_SIMILARITY: f64 = 0.75;
/// Small penalty for 2:1 / 1:2 matches so exact 1:1 pairs always win when words were not split or merged.
const MERGE_PENALTY: i32 = 150;

/// How one lyric word was matched to the heard transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WordMatch {
    /// Matched directly to heard word `heard` (1:1 exact or fuzzy, or first word of a 2:1 merge).
    /// `heard_end` is the inclusive last heard word consumed (`heard` for 1:1, `heard + 1` for 2:1).
    Direct { heard: usize, heard_end: usize },
    /// One of two lyric words matched together to a single heard word `heard` (1:2 split).
    /// `weight_before` / `weight_total` is the character-length fraction through the heard word where this word starts.
    Split {
        heard: usize,
        weight_before: usize,
        weight_total: usize,
    },
}

impl WordMatch {
    /// The index of the (first) heard word this lyric word was matched to.
    pub fn first_heard(self) -> usize {
        match self {
            WordMatch::Direct { heard, .. } | WordMatch::Split { heard, .. } => heard,
        }
    }
}

/// Character-level Levenshtein edit distance.
fn levenshtein(a: &[char], b: &[char]) -> usize {
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0usize; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

/// Similarity score mapped from `[0.5, 1.0]` to `[0, MATCH]` (so `1.0 -> 800`, `0.75 -> 400`, `0.60 -> 160`).
fn fuzzy_match_score(similarity: f64) -> i32 {
    ((2.0 * similarity - 1.0) * MATCH as f64).round() as i32
}

/// Closed set of sung vocalization families (Hebrew & English) where ASR frequently substitutes
/// a homophone or elongates vowels (e.g. "לה" <-> "לא", "אההה" <-> "אה", "ooooh" <-> "oh").
fn vocalization_family(chars: &[char]) -> Option<u8> {
    if chars.len() < 2 {
        return None;
    }
    let mut collapsed = String::with_capacity(chars.len());
    for &c in chars {
        if !collapsed.ends_with(c) {
            collapsed.push(c);
        }
    }
    match collapsed.as_str() {
        // Hebrew vocalizations (note: final letters are already folded by `normalize`)
        "לה" | "לא" => Some(1),
        "נה" | "נא" => Some(2),
        "אה" | "הא" | "ה" | "א" => Some(3),
        "או" | "הו" | "ו" => Some(4),
        "יה" | "יא" => Some(5),
        "דה" | "דא" => Some(6),
        "המ" | "מ" => Some(7),
        // English vocalizations
        "la" | "lah" => Some(11),
        "na" | "nah" => Some(12),
        "ah" | "ha" | "a" => Some(13),
        "oh" | "whoa" | "woah" | "o" => Some(14),
        "ya" | "yah" | "yeah" => Some(15),
        "da" | "dah" => Some(16),
        "hm" | "m" => Some(17),
        _ => None,
    }
}

/// True when two normalized words belong to the same sung vocalization family.
fn vocalizations_match(a: &[char], b: &[char]) -> bool {
    vocalization_family(a).is_some_and(|fa| vocalization_family(b) == Some(fa))
}

/// True when two normalized words are equal or close enough to count as the same word (handles minor Scribe typos
/// and vocalization homophones/elongations).
fn words_similar(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }
    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    if vocalizations_match(&ac, &bc) {
        return true;
    }
    let max_len = ac.len().max(bc.len());
    if max_len < 3 {
        return false;
    }
    let diff = ac.len().abs_diff(bc.len());
    if (diff as f64) > (1.0 - MIN_FUZZY_SIMILARITY) * max_len as f64 + 1e-9 {
        return false;
    }
    let d = levenshtein(&ac, &bc);
    1.0 - d as f64 / max_len as f64 >= MIN_FUZZY_SIMILARITY - 1e-9
}

/// Score a 1:1 pairing of heard word `a` and lyric word `b`, returning `(score, matched)`.
fn score_1_1(a: &[char], b: &[char]) -> (i32, bool) {
    if a.is_empty() || b.is_empty() {
        return (MISMATCH, false);
    }
    if a == b {
        return (MATCH, true);
    }
    if vocalizations_match(a, b) {
        return (VOCALIZATION_MATCH, true);
    }
    let max_len = a.len().max(b.len());
    if max_len < 3 {
        return (MISMATCH, false);
    }
    let diff = a.len().abs_diff(b.len());
    if (diff as f64) > (1.0 - MIN_FUZZY_SIMILARITY) * max_len as f64 + 1e-9 {
        return (MISMATCH, false);
    }
    let d = levenshtein(a, b);
    let sim = 1.0 - d as f64 / max_len as f64;
    if sim >= MIN_FUZZY_SIMILARITY - 1e-9 {
        (fuzzy_match_score(sim), true)
    } else {
        (MISMATCH, false)
    }
}

/// Similarity between `part1 + part2` and `whole`, only when joining strictly improves over matching either part alone
/// (so an extra word next to an already-matching word is never swallowed into a merge).
fn merge_similarity(part1: &[char], part2: &[char], whole: &[char]) -> Option<f64> {
    if part1.is_empty() || part2.is_empty() || whole.is_empty() {
        return None;
    }
    let joined_len = part1.len() + part2.len();
    let max_len = joined_len.max(whole.len());
    if max_len < 3 {
        return None;
    }
    let diff = joined_len.abs_diff(whole.len());
    if (diff as f64) > (1.0 - MIN_MERGE_SIMILARITY) * max_len as f64 + 1e-9 {
        return None;
    }
    let mut joined = Vec::with_capacity(joined_len);
    joined.extend_from_slice(part1);
    joined.extend_from_slice(part2);
    let d = levenshtein(&joined, whole);
    let sim = 1.0 - d as f64 / max_len as f64;
    if sim < MIN_MERGE_SIMILARITY - 1e-9 {
        return None;
    }
    if d < levenshtein(part1, whole) && d < levenshtein(part2, whole) {
        Some(sim)
    } else {
        None
    }
}

/// Score a 2:1 pairing (two heard words `a1, a2` for one lyric word `b`).
fn score_2_1(a1: &[char], a2: &[char], b: &[char]) -> Option<i32> {
    merge_similarity(a1, a2, b).map(|sim| fuzzy_match_score(sim) - MERGE_PENALTY)
}

/// Score a 1:2 pairing (one heard word `a` for two lyric words `b1, b2`).
fn score_1_2(a: &[char], b1: &[char], b2: &[char]) -> Option<i32> {
    merge_similarity(b1, b2, a).map(|sim| 2 * fuzzy_match_score(sim) - MERGE_PENALTY)
}

#[derive(Clone, Copy)]
enum Step {
    Match11,
    Mismatch11,
    Match21,
    Match12,
    Extra,
    NotHeard,
}

/// `align_verses` for lyrics that are one verse
pub fn align(sung: &[String], lyrics: &[String]) -> Vec<Option<usize>> {
    align_verses(sung, lyrics, &vec![0; lyrics.len()])
}

/// Align the words that were sung to the lyrics' words (Needleman-Wunsch with fuzzy 1:1 and 2:1 / 1:2 split/merge);
/// `verse_of` is the verse of each lyrics word. Returns, per lyrics word, the index of the (first) sung word matched to it.
pub fn align_verses(sung: &[String], lyrics: &[String], verse_of: &[usize]) -> Vec<Option<usize>> {
    align_verses_detailed(sung, lyrics, verse_of)
        .into_iter()
        .map(|m| m.map(WordMatch::first_heard))
        .collect()
}

/// Detailed Needleman-Wunsch alignment supporting exact/fuzzy 1:1, 2:1 (two heard words -> one lyric word),
/// and 1:2 (one heard word -> two lyric words in the same verse).
pub fn align_verses_detailed(
    sung: &[String],
    lyrics: &[String],
    verse_of: &[usize],
) -> Vec<Option<WordMatch>> {
    let x: Vec<Vec<char>> = sung
        .iter()
        .map(|w| normalize(w).chars().collect())
        .collect();
    let y: Vec<Vec<char>> = lyrics
        .iter()
        .map(|w| normalize(w).chars().collect())
        .collect();
    let (n, m) = (x.len(), y.len());
    // Cost of a heard word that has no lyrics word, when `j` lyrics words have been used
    let is_inside_verse = |j: usize| j > 0 && j < m && verse_of[j] == verse_of[j - 1];
    let extra = |j: usize| {
        if is_inside_verse(j) {
            EXTRA_INSIDE_VERSE
        } else {
            EXTRA_BETWEEN_VERSES
        }
    };
    let mut score = vec![vec![0i32; m + 1]; n + 1];
    let mut back = vec![vec![Step::Mismatch11; m + 1]; n + 1];
    for i in 1..=n {
        score[i][0] = i as i32 * EXTRA_BETWEEN_VERSES;
        back[i][0] = Step::Extra;
    }
    for j in 1..=m {
        score[0][j] = j as i32 * NOT_HEARD;
        back[0][j] = Step::NotHeard;
    }
    for i in 1..=n {
        for j in 1..=m {
            let (s11, is_match) = score_1_1(&x[i - 1], &y[j - 1]);
            let mut best = score[i - 1][j - 1] + s11;
            let mut step = if is_match {
                Step::Match11
            } else {
                Step::Mismatch11
            };

            if i >= 2 {
                if let Some(s21) = score_2_1(&x[i - 2], &x[i - 1], &y[j - 1]) {
                    let cand = score[i - 2][j - 1] + s21;
                    if cand > best {
                        best = cand;
                        step = Step::Match21;
                    }
                }
            }
            if j >= 2 && verse_of[j - 2] == verse_of[j - 1] {
                if let Some(s12) = score_1_2(&x[i - 1], &y[j - 2], &y[j - 1]) {
                    let cand = score[i - 1][j - 2] + s12;
                    if cand > best {
                        best = cand;
                        step = Step::Match12;
                    }
                }
            }

            // Inside a verse, break ties in favor of `Extra` so a delayed echo or trailing extra
            // syllable is skipped and the earlier (lead) vocal keeps the match.
            let cand_extra = score[i - 1][j] + extra(j);
            if cand_extra > best || (is_inside_verse(j) && cand_extra == best) {
                best = cand_extra;
                step = Step::Extra;
            }
            let cand_not_heard = score[i][j - 1] + NOT_HEARD;
            if cand_not_heard > best {
                best = cand_not_heard;
                step = Step::NotHeard;
            }

            score[i][j] = best;
            back[i][j] = step;
        }
    }
    let mut out = vec![None; m];
    let (mut i, mut j) = (n, m);
    while i > 0 && j > 0 {
        match back[i][j] {
            Step::Match11 => {
                out[j - 1] = Some(WordMatch::Direct {
                    heard: i - 1,
                    heard_end: i - 1,
                });
                i -= 1;
                j -= 1;
            }
            Step::Mismatch11 => {
                i -= 1;
                j -= 1;
            }
            Step::Match21 => {
                out[j - 1] = Some(WordMatch::Direct {
                    heard: i - 2,
                    heard_end: i - 1,
                });
                i -= 2;
                j -= 1;
            }
            Step::Match12 => {
                let w1 = y[j - 2].len().max(1);
                let w2 = y[j - 1].len().max(1);
                let total = w1 + w2;
                out[j - 2] = Some(WordMatch::Split {
                    heard: i - 1,
                    weight_before: 0,
                    weight_total: total,
                });
                out[j - 1] = Some(WordMatch::Split {
                    heard: i - 1,
                    weight_before: w1,
                    weight_total: total,
                });
                i -= 1;
                j -= 2;
            }
            Step::Extra => i -= 1,
            Step::NotHeard => j -= 1,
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
    /// Follows a minified verse that only wrote the opening of `source_verse`: the rest of `source_verse` was sung
    Expand {
        target_verse: usize,
        source_verse: usize,
    },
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

/// Length of the longest common subsequence (using fuzzy word similarity so repeats with minor typos still match)
fn lcs(a: &[String], b: &[String]) -> usize {
    let mut row = vec![0usize; b.len() + 1];
    for x in a {
        let mut diagonal = 0;
        for (j, y) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = if words_similar(x, y) {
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
/// word, `matched` as `align_verses_detailed` returns it and `starts` the times the heard words start.
#[allow(clippy::too_many_arguments)]
fn find_extras(
    heard: &[String],
    lyrics: &[String],
    verse_of: &[usize],
    matched: &[Option<WordMatch>],
    starts: &[f64],
    line_starts: &[Vec<usize>],
    min_extra: usize,
    min_ending: usize,
) -> Vec<Extra> {
    let n = heard.len();
    let mut owner: Vec<Option<usize>> = vec![None; n];
    for (j, m) in matched.iter().enumerate() {
        match m {
            Some(WordMatch::Direct { heard, heard_end }) => {
                for slot in &mut owner[*heard..=*heard_end] {
                    *slot = Some(j);
                }
            }
            Some(WordMatch::Split { heard, .. }) => {
                owner[*heard] = Some(j);
            }
            None => {}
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
        // The verse before is only the start of a longer verse in the lyrics, and this is the rest of it
        // (lyrics that write "הכל פתוח עוד לא מאוחר..." or "Hey Jude..." for a repeated chorus)
        let continues = |source: usize| {
            let Some(a) = after_verse.filter(|&a| a != source) else {
                return false;
            };
            let (start, whole) = (&verse_words[a], &verse_words[source]);
            if start.is_empty() || start.len() >= whole.len() {
                return false;
            }
            let rest = &whole[start.len()..];
            lcs(start, &whole[..start.len()]) as f64 >= MIN_REPEAT_SIMILARITY * start.len() as f64
                && lcs(run, rest) as f64 >= MIN_REPEAT_SIMILARITY * r.max(rest.len()) as f64
        };
        let expand_source = after_verse.and_then(|_| {
            if let Some((similarity, verse)) = best {
                if similarity >= MIN_REPEAT_SIMILARITY && continues(verse) {
                    return Some(verse);
                }
            }
            (0..verse_words.len()).find(|&v| continues(v))
        });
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
        let kind = if let (Some(target_verse), Some(source_verse)) = (after_verse, expand_source) {
            ExtraKind::Expand {
                target_verse,
                source_verse,
            }
        } else {
            match best {
                _ if continues_elsewhere() => ExtraKind::Tail,
                Some((similarity, verse)) if similarity >= MIN_REPEAT_SIMILARITY => {
                    ExtraKind::Repeat(verse)
                }
                _ if left.is_some_and(|(_, s)| starts[from] - starts[s] <= TAIL_GAP_SECONDS) => {
                    ExtraKind::Tail
                }
                _ => ExtraKind::Other,
            }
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
            ExtraKind::Expand {
                target_verse,
                source_verse,
            } => {
                let message = format!(
                    "בית {} ({}) נראה מקוצר — אחריו נשמע המשך בית {}: ״{}״",
                    target_verse + 1,
                    when,
                    source_verse + 1,
                    heard
                );
                suggested_repeats.push(json!({
                    "after_verse": e.after_verse,
                    "replace_verse": target_verse,
                    "source_verse": source_verse,
                    "from_line": 0,
                    "text": verse_texts[*source_verse],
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
    let matched = align_verses_detailed(&sung, &lyrics, &verse_of);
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
    for e in extras
        .iter()
        .filter(|e| matches!(e.kind, ExtraKind::Tail | ExtraKind::Expand { .. }))
    {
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
                matched[k + i].map(|m| {
                    let start = match m {
                        WordMatch::Direct { heard, .. } => transcript[kept[heard]].start,
                        WordMatch::Split {
                            heard,
                            weight_before,
                            weight_total,
                        } => {
                            let w = &transcript[kept[heard]];
                            let span = (w.end - w.start).max(0.0);
                            w.start + span * (weight_before as f64 / weight_total as f64)
                        }
                    };
                    (start + karaoke_minus_singer - LEAD_SECONDS).max(0.0)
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

/// Share of lyric words that must have clean, non-bunched, finite, in-range forced-alignment timings
const MIN_FORCED_PROPERLY_TIMED_SHARE: f64 = 0.85;
/// Share of Scribe-matched anchor words whose timestamps must agree with forced alignment
const MIN_FORCED_ANCHOR_AGREEMENT: f64 = 0.85;
/// Maximum allowed difference between a forced-aligned word start and a Scribe anchor start
const MAX_ANCHOR_DIFF_SECONDS: f64 = 0.60;
/// Realistic per-word duration bounds: rejects zero-length collapses and words stretched over skipped gaps
const MIN_WORD_DURATION_SECONDS: f64 = 0.02;
const MIN_UNSPACED_UNIT_DURATION_SECONDS: f64 = 0.01;
/// Minimum Scribe word duration to treat a matched Scribe word as a reliable anchor (filters out
/// collapsed 0.00–0.02 s slivers produced when Scribe misses a repeated phrase and crams words together).
pub(crate) const MIN_RELIABLE_SCRIBE_ANCHOR_DURATION: f64 = 0.03;
const MAX_WORD_DURATION_SECONDS: f64 = 6.0;
/// Relative per-word alignment loss thresholds (compared to the song's median loss, with an absolute floor
/// so very clean spoken audio does not trigger false alarms).
const LOSS_MEDIAN_FLOOR: f64 = 0.5;
const MEDIUM_LOSS_MULTIPLIER: f64 = 2.0;
const MEDIUM_LOSS_FLOOR: f64 = 2.5;
const LOW_LOSS_MULTIPLIER: f64 = 3.0;
const LOW_LOSS_FLOOR: f64 = 4.5;
/// When Scribe drops out over an entire sung section (no Scribe words in the verse's window),
/// trust Forced Alignment instead of flagging `not_heard_by_scribe` if the verse's own per-word
/// alignment losses are healthy relative to the song's median loss and below this absolute ceiling.
const UNHEARD_OVERRIDE_LOSS_MULTIPLIER: f64 = 1.5;
const UNHEARD_OVERRIDE_MAX_MEDIAN_LOSS: f64 = 4.0;
const UNHEARD_OVERRIDE_MIN_HIGH_CONFIDENCE_SHARE: f64 = 0.75;

/// Fit quality of a single lyric word under forced alignment, with karaoke-timeline timestamps for inspection/playback.
#[derive(Debug, Clone, PartialEq)]
pub struct WordQuality {
    pub text: String,
    pub status: &'static str,
    pub fa_start: Option<f64>,
    pub fa_end: Option<f64>,
    pub scribe_start: Option<f64>,
    pub scribe_end: Option<f64>,
    pub loss: Option<f64>,
    pub confidence: Option<&'static str>,
}

/// Fit quality of a single lyric line under forced alignment.
#[derive(Debug, Clone, PartialEq)]
pub struct LineQuality {
    pub line: usize,
    pub text: String,
    pub properly_timed: usize,
    pub total_words: usize,
    pub shared_anchors: usize,
    pub agreeing_anchors: usize,
    pub fitted: bool,
    pub reason: &'static str,
}

/// Fit quality of a single verse under forced alignment.
#[derive(Debug, Clone, PartialEq)]
pub struct VerseQuality {
    pub verse: usize,
    pub status: &'static str,
    pub properly_timed: usize,
    pub total_words: usize,
    pub shared_anchors: usize,
    pub agreeing_anchors: usize,
    pub unfitted_lines: Vec<LineQuality>,
    pub lines: Vec<Vec<WordQuality>>,
    pub reason: &'static str,
}

/// Verdict on whether a parallel forced-alignment result is reliable enough to replace Scribe's word timings,
/// along with per-verse, per-line, and per-word fit diagnostics.
#[derive(Debug, Clone, PartialEq)]
pub struct ForcedAlignmentCheck {
    pub accepted: bool,
    pub level: &'static str,
    pub properly_timed: usize,
    pub total_words: usize,
    pub shared_anchors: usize,
    pub agreeing_anchors: usize,
    pub median_loss: Option<f64>,
    pub verses: Vec<VerseQuality>,
    pub reason: &'static str,
}

impl ForcedAlignmentCheck {
    /// Human-readable Hebrew warnings for any verse or line that forced alignment did not fit cleanly.
    pub fn hebrew_warnings(&self) -> Vec<String> {
        let mut out = Vec::new();
        for v in &self.verses {
            match v.status {
                "unfitted" => {
                    let why = match v.reason {
                        "collapsed_or_missing" => "מילות הבית נדחסו או חסרות",
                        "mismatched_with_scribe" => "התזמון שונה מהשירה שנשמעה בתמלול",
                        "not_heard_by_scribe" => "הבית לא זוהה בהקלטת השירה",
                        _ => "התאמה חלשה לשירה",
                    };
                    out.push(format!(
                        "התאמה ישירה: בית {} לא הותאם היטב ({}) — מומלץ לבדוק או לעבור לתמלול (Scribe).",
                        v.verse + 1,
                        why
                    ));
                }
                "partial" if !v.unfitted_lines.is_empty() => {
                    let only_scribe_mismatch = v
                        .unfitted_lines
                        .iter()
                        .all(|l| l.reason == "mismatched_with_scribe");
                    if v.unfitted_lines.len() == 1 {
                        let line = &v.unfitted_lines[0];
                        let preview: String = line.text.chars().take(40).collect();
                        if only_scribe_mismatch {
                            out.push(format!(
                                "התאמה ישירה: פער מול התמלול בשורה {} בבית {} (\"{}\").",
                                line.line + 1,
                                v.verse + 1,
                                preview
                            ));
                        } else {
                            out.push(format!(
                                "התאמה ישירה: שורה {} בבית {} (\"{}\") לא הותאמה היטב.",
                                line.line + 1,
                                v.verse + 1,
                                preview
                            ));
                        }
                    } else {
                        let nums: Vec<String> = v
                            .unfitted_lines
                            .iter()
                            .map(|l| (l.line + 1).to_string())
                            .collect();
                        if only_scribe_mismatch {
                            out.push(format!(
                                "התאמה ישירה: פער מול התמלול בשורות {} בבית {}.",
                                nums.join(", "),
                                v.verse + 1
                            ));
                        } else {
                            out.push(format!(
                                "התאמה ישירה: שורות {} בבית {} לא הותאמו היטב.",
                                nums.join(", "),
                                v.verse + 1
                            ));
                        }
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// Serialize quality diagnostics for `/api/ai/time-words` and `/api/songs/{id}/forced-alignment-review`.
    /// `shift` moves singer-timeline timestamps onto the karaoke playback timeline.
    pub fn to_json(&self, loss: f64, omitted_repeats: bool, shift: f64) -> Value {
        let shift_opt = |t: Option<f64>| t.map(|v| round2((v + shift).max(0.0)));
        let accepted = self.accepted && !omitted_repeats;
        let reason = if omitted_repeats {
            "omitted_repeats"
        } else {
            self.reason
        };
        let level = if !accepted { "poor" } else { self.level };
        let unfitted_verses: Vec<usize> = self
            .verses
            .iter()
            .filter(|v| v.status == "unfitted")
            .map(|v| v.verse)
            .collect();
        let unfitted_lines: Vec<Value> = self
            .verses
            .iter()
            .filter(|v| v.status != "unfitted")
            .flat_map(|v| {
                v.unfitted_lines.iter().map(move |l| {
                    json!({
                        "verse": v.verse,
                        "line": l.line,
                        "text": l.text,
                        "reason": l.reason,
                    })
                })
            })
            .collect();
        let verses: Vec<Value> = self
            .verses
            .iter()
            .map(|v| {
                let lines: Vec<Value> = v
                    .lines
                    .iter()
                    .map(|line| {
                        Value::Array(
                            line.iter()
                                .map(|w| {
                                    json!({
                                        "text": w.text,
                                        "status": w.status,
                                        "fa_start": shift_opt(w.fa_start),
                                        "fa_end": shift_opt(w.fa_end),
                                        "scribe_start": shift_opt(w.scribe_start),
                                        "scribe_end": shift_opt(w.scribe_end),
                                        "loss": w.loss.map(round2),
                                        "confidence": w.confidence,
                                    })
                                })
                                .collect(),
                        )
                    })
                    .collect();
                json!({
                    "verse": v.verse,
                    "status": v.status,
                    "properly_timed": v.properly_timed,
                    "total_words": v.total_words,
                    "shared_anchors": v.shared_anchors,
                    "agreeing_anchors": v.agreeing_anchors,
                    "reason": v.reason,
                    "unfitted_lines": v.unfitted_lines.iter().map(|l| json!({
                        "line": l.line,
                        "text": l.text,
                        "reason": l.reason,
                    })).collect::<Vec<_>>(),
                    "lines": lines,
                })
            })
            .collect();
        json!({
            "accepted": accepted,
            "level": level,
            "reason": reason,
            "properly_timed": self.properly_timed,
            "total_words": self.total_words,
            "shared_anchors": self.shared_anchors,
            "agreeing_anchors": self.agreeing_anchors,
            "loss": round2(loss),
            "median_loss": self.median_loss.map(round2),
            "unfitted_verses": unfitted_verses,
            "unfitted_lines": unfitted_lines,
            "offset_seconds": shift,
            "verses": verses,
        })
    }
}

fn match_start_seconds(m: WordMatch, transcript: &[Word], kept: &[usize]) -> f64 {
    match m {
        WordMatch::Direct { heard, .. } => transcript[kept[heard]].start,
        WordMatch::Split {
            heard,
            weight_before,
            weight_total,
        } => {
            let w = &transcript[kept[heard]];
            let span = (w.end - w.start).max(0.0);
            w.start + span * (weight_before as f64 / weight_total as f64)
        }
    }
}

fn match_max_loss(m: WordMatch, losses: &[Option<f64>], kept: &[usize]) -> Option<f64> {
    match m {
        WordMatch::Direct { heard, heard_end } => (heard..=heard_end)
            .filter_map(|h| {
                kept.get(h)
                    .and_then(|&idx| losses.get(idx).copied().flatten())
            })
            .reduce(f64::max),
        WordMatch::Split { heard, .. } => kept
            .get(heard)
            .and_then(|&idx| losses.get(idx).copied().flatten()),
    }
}

fn median_f64(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        Some(sorted[mid])
    } else {
        Some((sorted[mid - 1] + sorted[mid]) * 0.5)
    }
}

/// Classify a single word's alignment loss relative to the song's median loss.
fn classify_word_confidence(loss: f64, median_loss: f64) -> &'static str {
    let base = median_loss.max(LOSS_MEDIAN_FLOOR);
    if loss >= (base * LOW_LOSS_MULTIPLIER).max(LOW_LOSS_FLOOR) {
        "low"
    } else if loss >= (base * MEDIUM_LOSS_MULTIPLIER).max(MEDIUM_LOSS_FLOOR) {
        "medium"
    } else {
        "high"
    }
}

/// Evaluate whether `forced` properly timed the vast majority of `verses`' words AND agrees with Scribe's own
/// matched anchor words (so skipped verses, extra repeats, or wrong-song recordings fall back safely to Scribe),
/// and flag any individual verse or line that was not cleanly fitted.
pub fn evaluate_forced_alignment(
    verse_texts: &[String],
    forced: &[Word],
    scribe: &[Word],
) -> ForcedAlignmentCheck {
    evaluate_forced_alignment_inner(verse_texts, forced, None, scribe)
}

/// Same as `evaluate_forced_alignment`, also computing per-word relative confidence from ElevenLabs' per-word `loss`.
pub fn evaluate_forced_alignment_with_losses(
    verse_texts: &[String],
    forced: &[AlignedWord],
    scribe: &[Word],
) -> ForcedAlignmentCheck {
    let words: Vec<Word> = forced
        .iter()
        .map(|w| Word {
            text: w.text.clone(),
            start: w.start,
            end: w.end,
        })
        .collect();
    let losses: Vec<f64> = forced.iter().map(|w| w.loss).collect();
    evaluate_forced_alignment_inner(verse_texts, &words, Some(&losses), scribe)
}

fn evaluate_forced_alignment_inner(
    verse_texts: &[String],
    forced: &[Word],
    forced_losses: Option<&[f64]>,
    scribe: &[Word],
) -> ForcedAlignmentCheck {
    let verses: Vec<Vec<Vec<String>>> = verse_texts.iter().map(|t| split_verse(t)).collect();
    let line_texts: Vec<Vec<String>> = verse_texts
        .iter()
        .map(|t| {
            t.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(String::from)
                .collect()
        })
        .collect();
    let lyrics: Vec<String> = verses.iter().flatten().flatten().cloned().collect();
    let verse_of: Vec<usize> = verses
        .iter()
        .enumerate()
        .flat_map(|(v, verse)| std::iter::repeat_n(v, verse.iter().map(|l| l.len()).sum()))
        .collect();
    let total_words = lyrics.iter().filter(|w| has_letters(w)).count();
    if total_words == 0 || forced.is_empty() {
        return ForcedAlignmentCheck {
            accepted: false,
            level: "poor",
            properly_timed: 0,
            total_words,
            shared_anchors: 0,
            agreeing_anchors: 0,
            median_loss: None,
            verses: Vec::new(),
            reason: "empty_alignment",
        };
    }

    let (fa_units, fa_unit_losses) = heard_units_with_losses(forced, forced_losses);
    let fa_kept = drop_bunched(&fa_units);
    let fa_sung: Vec<String> = fa_kept.iter().map(|&k| fa_units[k].text.clone()).collect();
    let fa_matched = align_verses_detailed(&fa_sung, &lyrics, &verse_of);

    let sc_units = heard_units(scribe);
    let sc_kept = drop_bunched(&sc_units);
    let sc_sung: Vec<String> = sc_kept.iter().map(|&k| sc_units[k].text.clone()).collect();
    let sc_matched = align_verses_detailed(&sc_sung, &lyrics, &verse_of);

    let mut properly_timed = 0usize;
    let mut last_start = f64::NEG_INFINITY;
    let mut shared_anchors = 0usize;
    let mut agreeing_anchors = 0usize;

    // Track per-word outcomes so we can aggregate per-line and per-verse quality accurately
    let mut word_valid = vec![false; lyrics.len()];
    let mut word_stretched = vec![false; lyrics.len()];
    let mut word_fa_span: Vec<Option<(f64, f64)>> = vec![None; lyrics.len()];
    let mut word_sc_span: Vec<Option<(f64, f64)>> = vec![None; lyrics.len()];
    let mut word_sc_collapsed = vec![false; lyrics.len()];
    let mut word_loss: Vec<Option<f64>> = vec![None; lyrics.len()];
    let mut word_shared = vec![false; lyrics.len()];
    let mut word_agreed = vec![false; lyrics.len()];

    for (j, lyric) in lyrics.iter().enumerate() {
        if !has_letters(lyric) {
            continue;
        }
        if let Some(sc_m) = sc_matched[j] {
            let sc_word = &sc_units[sc_kept[sc_m.first_heard()]];
            let sc_start = match_start_seconds(sc_m, &sc_units, &sc_kept);
            let sc_end = sc_word.end.max(sc_start);
            word_sc_span[j] = Some((sc_start, sc_end));
            let min_sc_dur = if lyric.chars().any(is_unspaced) {
                MIN_UNSPACED_UNIT_DURATION_SECONDS
            } else {
                MIN_RELIABLE_SCRIBE_ANCHOR_DURATION
            };
            if sc_end - sc_start < min_sc_dur {
                word_sc_collapsed[j] = true;
            }
        }
        let Some(fa_m) = fa_matched[j] else {
            continue;
        };
        word_loss[j] = match_max_loss(fa_m, &fa_unit_losses, &fa_kept);
        let fa_word = &fa_units[fa_kept[fa_m.first_heard()]];
        let fa_start = match_start_seconds(fa_m, &fa_units, &fa_kept);
        let dur = fa_word.end - fa_word.start;
        let min_dur = if lyric.chars().any(is_unspaced) {
            MIN_UNSPACED_UNIT_DURATION_SECONDS
        } else {
            MIN_WORD_DURATION_SECONDS
        };
        let basic_ok = fa_word.start.is_finite()
            && fa_word.end.is_finite()
            && fa_word.start >= 0.0
            && fa_start >= last_start - 1e-6;
        let valid_time = basic_ok && dur >= min_dur && dur <= MAX_WORD_DURATION_SECONDS;
        if valid_time {
            properly_timed += 1;
            word_valid[j] = true;
            word_fa_span[j] = Some((fa_start, fa_word.end.max(fa_start)));
            last_start = fa_start;
        } else if basic_ok && dur > MAX_WORD_DURATION_SECONDS {
            word_stretched[j] = true;
            word_fa_span[j] = Some((fa_start, fa_word.end.max(fa_start)));
        }
        if let Some((sc_start, _)) = word_sc_span[j] {
            shared_anchors += 1;
            word_shared[j] = true;
            if (fa_start - sc_start).abs() <= MAX_ANCHOR_DIFF_SECONDS {
                agreeing_anchors += 1;
                word_agreed[j] = true;
            }
        }
    }

    // If any words were dropped as bunched (e.g. a collapsed unsung verse), still look up their raw loss from the
    // unfiltered Forced Alignment output so the review modal can display why they failed.
    if forced_losses.is_some()
        && lyrics
            .iter()
            .enumerate()
            .any(|(j, l)| has_letters(l) && word_loss[j].is_none())
    {
        let fa_all_indices: Vec<usize> = (0..fa_units.len()).collect();
        let fa_all_sung: Vec<String> = fa_units.iter().map(|u| u.text.clone()).collect();
        let fa_all_matched = align_verses_detailed(&fa_all_sung, &lyrics, &verse_of);
        for (j, lyric) in lyrics.iter().enumerate() {
            if !has_letters(lyric) || word_loss[j].is_some() {
                continue;
            }
            if let Some(m) = fa_all_matched[j] {
                word_loss[j] = match_max_loss(m, &fa_unit_losses, &fa_all_indices);
            }
        }
    }

    let valid_losses: Vec<f64> = word_loss
        .iter()
        .enumerate()
        .filter(|(j, _)| word_valid[*j])
        .filter_map(|(_, l)| *l)
        .collect();
    let median_loss = if !valid_losses.is_empty() {
        median_f64(&valid_losses)
    } else {
        let all_losses: Vec<f64> = word_loss.iter().filter_map(|l| *l).collect();
        median_f64(&all_losses)
    };
    let word_confidence: Vec<Option<&'static str>> = match median_loss {
        Some(med) => word_loss
            .iter()
            .map(|l| l.map(|v| classify_word_confidence(v, med)))
            .collect(),
        None => vec![None; lyrics.len()],
    };

    // Per-verse, per-line, and per-word breakdown
    let mut verse_qualities = Vec::with_capacity(verses.len());
    struct LineStats {
        li: usize,
        total: usize,
        properly: usize,
        shared: usize,
        agreeing: usize,
        sc_collapsed: usize,
        clean_shared: usize,
        clean_agreeing: usize,
        fa_line_confident: bool,
        fa_line_healthy: bool,
        fa_start: f64,
        fa_end: f64,
        sc_start: f64,
        sc_end: f64,
    }

    let mut cursor = 0usize;
    for (vi, verse) in verses.iter().enumerate() {
        let verse_start_cursor = cursor;
        let mut v_total = 0usize;
        let mut v_properly = 0usize;
        let mut v_shared = 0usize;
        let mut v_agreeing = 0usize;
        let mut v_fa_start = f64::INFINITY;
        let mut v_fa_end = f64::NEG_INFINITY;
        let mut v_sc_start = f64::INFINITY;
        let mut v_sc_end = f64::NEG_INFINITY;
        let mut non_empty_lines = 0usize;
        let mut line_stats = Vec::with_capacity(verse.len());

        for (li, line) in verse.iter().enumerate() {
            let mut l_total = 0usize;
            let mut l_properly = 0usize;
            let mut l_shared = 0usize;
            let mut l_agreeing = 0usize;
            let mut l_sc_collapsed = 0usize;
            let mut l_clean_shared = 0usize;
            let mut l_clean_agreeing = 0usize;
            let mut l_losses = Vec::new();
            let mut l_fa_start = f64::INFINITY;
            let mut l_fa_end = f64::NEG_INFINITY;
            let mut l_sc_start = f64::INFINITY;
            let mut l_sc_end = f64::NEG_INFINITY;
            for (wi, lyric) in line.iter().enumerate() {
                let idx = cursor + wi;
                if !has_letters(lyric) {
                    continue;
                }
                l_total += 1;
                if word_valid[idx] {
                    l_properly += 1;
                    if let Some(loss) = word_loss[idx] {
                        l_losses.push(loss);
                    }
                    if let Some((s, e)) = word_fa_span[idx] {
                        v_fa_start = v_fa_start.min(s);
                        v_fa_end = v_fa_end.max(e);
                        l_fa_start = l_fa_start.min(s);
                        l_fa_end = l_fa_end.max(e);
                    }
                }
                if word_shared[idx] {
                    l_shared += 1;
                    if word_sc_collapsed[idx] {
                        l_sc_collapsed += 1;
                    } else {
                        l_clean_shared += 1;
                        if word_agreed[idx] {
                            l_clean_agreeing += 1;
                        }
                    }
                    if let Some((s, e)) = word_sc_span[idx] {
                        v_sc_start = v_sc_start.min(s);
                        v_sc_end = v_sc_end.max(e);
                        l_sc_start = l_sc_start.min(s);
                        l_sc_end = l_sc_end.max(e);
                    }
                    if word_agreed[idx] {
                        l_agreeing += 1;
                    }
                }
            }
            cursor += line.len();
            v_total += l_total;
            v_properly += l_properly;
            v_shared += l_shared;
            v_agreeing += l_agreeing;

            if l_total > 0 {
                let (fa_line_confident, fa_line_healthy) = match median_loss {
                    Some(song_med) if l_properly == l_total && l_losses.len() == l_properly => {
                        let l_med = median_f64(&l_losses).unwrap_or(f64::INFINITY);
                        let max_med = (song_med.max(LOSS_MEDIAN_FLOOR)
                            * UNHEARD_OVERRIDE_LOSS_MULTIPLIER)
                            .clamp(MEDIUM_LOSS_FLOOR, UNHEARD_OVERRIDE_MAX_MEDIAN_LOSS);
                        let high_count = l_losses
                            .iter()
                            .filter(|&&l| classify_word_confidence(l, song_med) == "high")
                            .count();
                        let any_low = l_losses
                            .iter()
                            .any(|&l| classify_word_confidence(l, song_med) == "low");
                        let healthy = l_med <= max_med && high_count * 2 >= l_losses.len();
                        let confident = healthy
                            && !any_low
                            && (high_count as f64 / l_losses.len() as f64)
                                >= UNHEARD_OVERRIDE_MIN_HIGH_CONFIDENCE_SHARE;
                        (confident, healthy)
                    }
                    _ => (false, false),
                };
                non_empty_lines += 1;
                line_stats.push(LineStats {
                    li,
                    total: l_total,
                    properly: l_properly,
                    shared: l_shared,
                    agreeing: l_agreeing,
                    sc_collapsed: l_sc_collapsed,
                    clean_shared: l_clean_shared,
                    clean_agreeing: l_clean_agreeing,
                    fa_line_confident,
                    fa_line_healthy,
                    fa_start: l_fa_start,
                    fa_end: l_fa_end,
                    sc_start: l_sc_start,
                    sc_end: l_sc_end,
                });
            }
        }

        // Scribe may misspell invented/foreign/fast words (e.g. Bet-language "א-ב-ני-בי") while still hearing
        // singing at those exact timestamps, or drop out completely over a long sung section (e.g. melismatic
        // vocals). Only treat a verse as unheard when Scribe heard no vocals in its window AND Forced Alignment's
        // own per-word losses do not already show clean, high-confidence singing across the verse.
        let scribe_heard_in_window = v_fa_start.is_finite()
            && v_fa_end.is_finite()
            && scribe
                .iter()
                .any(|w| w.end >= v_fa_start - 0.5 && w.start <= v_fa_end + 0.5);

        let fa_verse_confident = match median_loss {
            Some(song_med)
                if v_total > 0
                    && (v_properly as f64 / v_total as f64) >= MIN_FORCED_PROPERLY_TIMED_SHARE =>
            {
                let v_losses: Vec<f64> = (verse_start_cursor..cursor)
                    .filter(|&idx| word_valid[idx])
                    .filter_map(|idx| word_loss[idx])
                    .collect();
                if v_losses.len() == v_properly {
                    let v_med = median_f64(&v_losses).unwrap_or(f64::INFINITY);
                    let max_med = (song_med.max(LOSS_MEDIAN_FLOOR)
                        * UNHEARD_OVERRIDE_LOSS_MULTIPLIER)
                        .clamp(MEDIUM_LOSS_FLOOR, UNHEARD_OVERRIDE_MAX_MEDIAN_LOSS);
                    let high_count = v_losses
                        .iter()
                        .filter(|&&l| classify_word_confidence(l, song_med) == "high")
                        .count();
                    let any_low = v_losses
                        .iter()
                        .any(|&l| classify_word_confidence(l, song_med) == "low");
                    v_med <= max_med
                        && !any_low
                        && (high_count as f64 / v_losses.len() as f64)
                            >= UNHEARD_OVERRIDE_MIN_HIGH_CONFIDENCE_SHARE
                } else {
                    false
                }
            }
            _ => false,
        };

        // When Forced Alignment itself timed the whole verse cleanly with healthy per-word losses, only let
        // Scribe anchors contradict it if Scribe actually heard at least half the verse without jumping across
        // a massive dropout gap (e.g. stealing words from another chorus 70 s later).
        let v_fa_span = if v_fa_start.is_finite() && v_fa_end.is_finite() {
            (v_fa_end - v_fa_start).max(0.0)
        } else {
            f64::INFINITY
        };
        let v_sc_coherent = v_shared < 2
            || !v_fa_span.is_finite()
            || (v_sc_end - v_sc_start) <= (v_fa_span * 1.5).max(v_fa_span + 10.0);
        let v_scribe_reliable = v_sc_coherent && v_shared * 2 >= v_total;
        let trust_scribe_mismatch = !fa_verse_confident || v_scribe_reliable;

        let mut unfitted_lines = Vec::new();
        let mut line_trust_scribe = vec![true; verse.len()];
        let mut v_eff_shared = 0usize;
        let mut v_eff_agreeing = 0usize;
        for ls in &line_stats {
            let l_timing_bad = ls.properly * 2 < ls.total;
            let l_fa_span = if ls.fa_start.is_finite() && ls.fa_end.is_finite() {
                (ls.fa_end - ls.fa_start).max(0.0)
            } else {
                f64::INFINITY
            };
            let l_sc_coherent = ls.shared < 2
                || !l_fa_span.is_finite()
                || (ls.sc_end - ls.sc_start) <= (l_fa_span * 2.0).max(l_fa_span + 6.0);
            // A collapsed Scribe sliver (0.00–0.02 s) on a line where Forced Alignment timed every word cleanly
            // with healthy per-word loss indicates Scribe missed/crammed the line, not that FA drifted.
            let l_scribe_collapsed_against_healthy_fa = ls.sc_collapsed > 0 && ls.fa_line_healthy;
            let l_scribe_ok = !l_scribe_collapsed_against_healthy_fa
                && (!fa_verse_confident
                    || (v_scribe_reliable && l_sc_coherent && ls.clean_shared * 2 >= ls.total))
                && (!ls.fa_line_confident
                    || (v_sc_coherent && l_sc_coherent && ls.clean_shared * 2 >= ls.total));
            line_trust_scribe[ls.li] = l_scribe_ok;
            if l_scribe_ok {
                v_eff_shared += ls.clean_shared;
                v_eff_agreeing += ls.clean_agreeing;
            }
            let l_anchor_bad = l_scribe_ok
                && (ls.clean_shared >= 2 || (ls.total == 1 && ls.clean_shared == 1))
                && ls.clean_agreeing * 2 < ls.clean_shared;
            if l_timing_bad || l_anchor_bad {
                let text = line_texts
                    .get(vi)
                    .and_then(|lines| lines.get(ls.li))
                    .cloned()
                    .unwrap_or_else(|| verse[ls.li].join(" "));
                unfitted_lines.push(LineQuality {
                    line: ls.li,
                    text,
                    properly_timed: ls.properly,
                    total_words: ls.total,
                    shared_anchors: ls.shared,
                    agreeing_anchors: ls.agreeing,
                    fitted: false,
                    reason: if l_timing_bad {
                        "collapsed_or_missing"
                    } else {
                        "mismatched_with_scribe"
                    },
                });
            }
        }

        let v_timing_bad = v_total > 0 && v_properly * 2 < v_total;
        let v_anchor_bad =
            trust_scribe_mismatch && v_eff_shared >= 2 && v_eff_agreeing * 2 < v_eff_shared;
        let v_unheard = v_total >= 3
            && v_shared == 0
            && shared_anchors >= 3
            && !scribe_heard_in_window
            && !fa_verse_confident;
        let all_lines_unfitted = non_empty_lines > 0 && unfitted_lines.len() == non_empty_lines;

        // Build per-word diagnostics for the "בדיקת התאמה אוטומטית" view
        let mut word_cursor = verse_start_cursor;
        let mut word_lines = Vec::with_capacity(verse.len());
        let mut v_has_low_confidence = false;
        for (li, line) in verse.iter().enumerate() {
            let trust_line = trust_scribe_mismatch && line_trust_scribe[li];
            let mut row = Vec::with_capacity(line.len());
            for (wi, lyric) in line.iter().enumerate() {
                let idx = word_cursor + wi;
                if !has_letters(lyric) {
                    continue;
                }
                let word_status = if !word_valid[idx] {
                    if word_stretched[idx] {
                        "stretched"
                    } else {
                        "collapsed"
                    }
                } else if trust_line
                    && word_shared[idx]
                    && !word_sc_collapsed[idx]
                    && !word_agreed[idx]
                {
                    "mismatch"
                } else if v_unheard {
                    "unheard"
                } else if word_confidence[idx] == Some("low") {
                    v_has_low_confidence = true;
                    "low_confidence"
                } else {
                    "ok"
                };
                row.push(WordQuality {
                    text: lyric.clone(),
                    status: word_status,
                    fa_start: word_fa_span[idx].map(|(s, _)| s),
                    fa_end: word_fa_span[idx].map(|(_, e)| e),
                    scribe_start: word_sc_span[idx].map(|(s, _)| s),
                    scribe_end: word_sc_span[idx].map(|(_, e)| e),
                    loss: word_loss[idx],
                    confidence: word_confidence[idx],
                });
            }
            word_cursor += line.len();
            if !row.is_empty() {
                word_lines.push(row);
            }
        }

        let (status, v_reason) = if v_timing_bad {
            ("unfitted", "collapsed_or_missing")
        } else if v_anchor_bad {
            // If Forced Alignment itself is cleanly timed with healthy per-word losses, a disagreement
            // with Scribe is a method discrepancy to inspect ("partial"), not a broken alignment ("unfitted").
            if fa_verse_confident {
                ("partial", "mismatched_with_scribe")
            } else {
                ("unfitted", "mismatched_with_scribe")
            }
        } else if v_unheard {
            ("unfitted", "not_heard_by_scribe")
        } else if all_lines_unfitted {
            if fa_verse_confident
                && unfitted_lines
                    .iter()
                    .all(|l| l.reason == "mismatched_with_scribe")
            {
                ("partial", "mismatched_with_scribe")
            } else {
                ("unfitted", "unfitted_lines")
            }
        } else if !unfitted_lines.is_empty() {
            ("partial", "unfitted_lines")
        } else if v_total > 0
            && (v_properly as f64 / v_total as f64) < MIN_FORCED_PROPERLY_TIMED_SHARE
        {
            ("partial", "low_properly_timed_share")
        } else if trust_scribe_mismatch
            && v_eff_shared >= 2
            && (v_eff_agreeing as f64 / v_eff_shared as f64) < MIN_FORCED_ANCHOR_AGREEMENT
        {
            ("partial", "low_anchor_agreement")
        } else if v_has_low_confidence {
            ("partial", "low_confidence")
        } else {
            ("good", "ok")
        };

        verse_qualities.push(VerseQuality {
            verse: vi,
            status,
            properly_timed: v_properly,
            total_words: v_total,
            shared_anchors: v_shared,
            agreeing_anchors: v_agreeing,
            unfitted_lines,
            lines: word_lines,
            reason: v_reason,
        });
    }

    let properly_timed_share = properly_timed as f64 / total_words as f64;
    if properly_timed_share < MIN_FORCED_PROPERLY_TIMED_SHARE {
        return ForcedAlignmentCheck {
            accepted: false,
            level: "poor",
            properly_timed,
            total_words,
            shared_anchors,
            agreeing_anchors,
            median_loss,
            verses: verse_qualities,
            reason: "low_properly_timed_share",
        };
    }

    let min_anchors = if total_words >= 5 {
        3.max((total_words as f64 * 0.15).ceil() as usize)
    } else {
        total_words.min(1)
    };
    if shared_anchors < min_anchors {
        return ForcedAlignmentCheck {
            accepted: false,
            level: "poor",
            properly_timed,
            total_words,
            shared_anchors,
            agreeing_anchors,
            median_loss,
            verses: verse_qualities,
            reason: "too_few_scribe_anchors",
        };
    }
    let anchor_agreement = agreeing_anchors as f64 / shared_anchors as f64;
    if anchor_agreement < MIN_FORCED_ANCHOR_AGREEMENT {
        return ForcedAlignmentCheck {
            accepted: false,
            level: "poor",
            properly_timed,
            total_words,
            shared_anchors,
            agreeing_anchors,
            median_loss,
            verses: verse_qualities,
            reason: "low_anchor_agreement",
        };
    }

    let has_any_issue = verse_qualities.iter().any(|v| v.status != "good");
    ForcedAlignmentCheck {
        accepted: true,
        level: if has_any_issue { "partial" } else { "good" },
        properly_timed,
        total_words,
        shared_anchors,
        agreeing_anchors,
        median_loss,
        verses: verse_qualities,
        reason: "ok",
    }
}

/// Maximum acceptable overall forced-alignment acoustic loss before flagging a likely lyrics/audio mismatch
const MAX_FORCED_OVERALL_LOSS: f64 = 3.8;
/// Per-verse median word loss above this indicates the verse was likely skipped or sung with different words
const MAX_FORCED_VERSE_MEDIAN_LOSS: f64 = 4.0;
/// Share of a verse's words that must be properly timed (not collapsed, bunched, or >6s stretched)
const MIN_FORCED_VERSE_TIMED_SHARE: f64 = 0.75;

/// Scribe-free health report derived purely from ElevenLabs Forced Alignment's own word timings and acoustic losses.
/// Identifies when the written lyrics diverge from the recording (skipped verses, wrong version, altered lines).
#[derive(Debug, Clone, PartialEq)]
pub struct ForcedAlignmentHealth {
    pub mismatch_detected: bool,
    pub overall_loss: f64,
    pub properly_timed: usize,
    pub total_words: usize,
    pub properly_timed_share: f64,
    /// 0-based indices of verses whose timings or acoustic loss indicate a mismatch with the audio
    pub flagged_verses: Vec<usize>,
    /// Per-verse median word acoustic loss (0.0 if the verse has no aligned words or loss data)
    pub verse_median_losses: Vec<f64>,
}

impl ForcedAlignmentHealth {
    pub fn to_json(&self) -> Value {
        json!({
            "mismatch_detected": self.mismatch_detected,
            "overall_loss": py::round_to(self.overall_loss, 3),
            "properly_timed": self.properly_timed,
            "total_words": self.total_words,
            "properly_timed_share": py::round_to(self.properly_timed_share, 3),
            "flagged_verses": self.flagged_verses,
            "verse_median_losses": self.verse_median_losses.iter().map(|&l| py::round_to(l, 3)).collect::<Vec<_>>(),
        })
    }
}

/// Diagnose whether Forced Alignment itself indicates that `verse_texts` do not match the recording, without relying on
/// Scribe's transcription. Checks per-word duration sanity (collapsed <0.02s, bunched, or >6s stretched) and acoustic loss.
pub fn diagnose_forced_alignment(
    verse_texts: &[String],
    forced: &crate::scribe::ForcedAlignment,
) -> ForcedAlignmentHealth {
    let verses: Vec<Vec<Vec<String>>> = verse_texts.iter().map(|t| split_verse(t)).collect();
    let lyrics: Vec<String> = verses.iter().flatten().flatten().cloned().collect();
    let verse_of: Vec<usize> = verses
        .iter()
        .enumerate()
        .flat_map(|(v, verse)| std::iter::repeat_n(v, verse.iter().map(|l| l.len()).sum()))
        .collect();
    let total_words = lyrics.iter().filter(|w| has_letters(w)).count();
    let verse_count = verses.len();
    if total_words == 0 || forced.words.is_empty() {
        return ForcedAlignmentHealth {
            mismatch_detected: false,
            overall_loss: forced.loss,
            properly_timed: 0,
            total_words,
            properly_timed_share: 0.0,
            flagged_verses: Vec::new(),
            verse_median_losses: vec![0.0; verse_count],
        };
    }

    // Track per-unit acoustic loss alongside the aligned units
    let mut fa_units = Vec::with_capacity(forced.words.len());
    let mut fa_unit_losses = Vec::with_capacity(forced.words.len());
    for word in &forced.words {
        let parts = units(&word.text);
        if !has_letters(&word.text) {
            if let Some(last) = fa_units.last_mut() {
                let last_word: &mut Word = last;
                last_word.text.push_str(&word.text);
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
            fa_units.push(Word { text, start, end });
            fa_unit_losses.push(word.loss);
        }
    }

    // Align raw units (including bunched) just to read per-verse acoustic losses even when a verse collapsed
    let raw_sung: Vec<String> = fa_units.iter().map(|w| w.text.clone()).collect();
    let raw_matched = align_verses_detailed(&raw_sung, &lyrics, &verse_of);

    let fa_kept = drop_bunched(&fa_units);
    let fa_sung: Vec<String> = fa_kept.iter().map(|&k| fa_units[k].text.clone()).collect();
    let fa_matched = align_verses_detailed(&fa_sung, &lyrics, &verse_of);

    let mut properly_timed = 0usize;
    let mut last_start = f64::NEG_INFINITY;
    let mut verse_total = vec![0usize; verse_count];
    let mut verse_ok = vec![0usize; verse_count];
    let mut verse_losses: Vec<Vec<f64>> = vec![Vec::new(); verse_count];

    for (j, lyric) in lyrics.iter().enumerate() {
        if !has_letters(lyric) {
            continue;
        }
        let vi = verse_of[j];
        verse_total[vi] += 1;
        if let Some(rm) = raw_matched[j] {
            let loss = fa_unit_losses[rm.first_heard()];
            if loss.is_finite() {
                verse_losses[vi].push(loss);
            }
        }
        let Some(fa_m) = fa_matched[j] else {
            continue;
        };
        let fa_word = &fa_units[fa_kept[fa_m.first_heard()]];
        let fa_start = match_start_seconds(fa_m, &fa_units, &fa_kept);
        let dur = fa_word.end - fa_word.start;
        let min_dur = if lyric.chars().any(is_unspaced) {
            MIN_UNSPACED_UNIT_DURATION_SECONDS
        } else {
            MIN_WORD_DURATION_SECONDS
        };
        let valid_time = fa_word.start.is_finite()
            && fa_word.end.is_finite()
            && fa_word.start >= 0.0
            && dur >= min_dur
            && dur <= MAX_WORD_DURATION_SECONDS
            && fa_start >= last_start - 1e-6;
        if valid_time {
            properly_timed += 1;
            verse_ok[vi] += 1;
            last_start = fa_start;
        }
    }

    let mut verse_median_losses = Vec::with_capacity(verse_count);
    let mut flagged_verses = Vec::new();
    for vi in 0..verse_count {
        let losses = &mut verse_losses[vi];
        losses.sort_by(|a, b| a.total_cmp(b));
        let med = if losses.is_empty() {
            0.0
        } else {
            losses[losses.len() / 2]
        };
        verse_median_losses.push(med);
        if verse_total[vi] == 0 {
            continue;
        }
        let v_share = verse_ok[vi] as f64 / verse_total[vi] as f64;
        if v_share < MIN_FORCED_VERSE_TIMED_SHARE || med >= MAX_FORCED_VERSE_MEDIAN_LOSS {
            flagged_verses.push(vi);
        }
    }

    let properly_timed_share = properly_timed as f64 / total_words as f64;
    let mismatch_detected = properly_timed_share < MIN_FORCED_PROPERLY_TIMED_SHARE
        || forced.loss >= MAX_FORCED_OVERALL_LOSS
        || !flagged_verses.is_empty();

    ForcedAlignmentHealth {
        mismatch_detected,
        overall_loss: forced.loss,
        properly_timed,
        total_words,
        properly_timed_share,
        flagged_verses,
        verse_median_losses,
    }
}

/// Filter out Scribe words whose karaoke-timeline midpoint falls inside any excluded `(start, end)` span
/// (e.g. delayed second-voice echoes or backing vocals masked by the agent).
pub fn filter_scribe_words_by_ranges(
    words: &[Word],
    shift: f64,
    excluded_karaoke_ranges: &[(f64, f64)],
) -> Vec<Word> {
    if excluded_karaoke_ranges.is_empty() {
        return words.to_vec();
    }
    words
        .iter()
        .filter(|w| {
            let mid = ((w.start + w.end) * 0.5 + shift).max(0.0);
            !excluded_karaoke_ranges
                .iter()
                .any(|&(s, e)| e > s && mid >= s && mid <= e)
        })
        .cloned()
        .collect()
}

/// Build smooth continuous character-weighted word timings across `[start, end]` (karaoke seconds) for a
/// `line_sweep` verse (e.g. concise `"לה לה לה..."`), returning `(timing_json, lines_json, VerseQuality)`.
/// `shift` is subtracted back when populating singer-timeline `fa_start`/`fa_end` in `VerseQuality` so
/// `ForcedAlignmentCheck::to_json(loss, omitted, shift)` shifts them back onto `[start, end]`.
pub fn build_line_sweep_verse(
    verse_text: &str,
    verse_idx: usize,
    start: f64,
    end: f64,
    shift: f64,
) -> (Value, Value, VerseQuality) {
    let start = start.max(0.0);
    let end = end.max(start + 0.3);
    let lines_units = split_verse(verse_text);
    let line_texts = split_lines(verse_text);
    let flat_words: Vec<String> = lines_units.iter().flatten().cloned().collect();
    if flat_words.is_empty() {
        return (
            json!({"start_time": round2(start), "end_time": round2(end)}),
            Value::Null,
            VerseQuality {
                verse: verse_idx,
                status: "good",
                properly_timed: 0,
                total_words: 0,
                shared_anchors: 0,
                agreeing_anchors: 0,
                unfitted_lines: Vec::new(),
                lines: Vec::new(),
                reason: "line_sweep",
            },
        );
    }

    let weights: Vec<f64> = flat_words
        .iter()
        .map(|w| w.chars().filter(|c| !c.is_whitespace()).count().max(1) as f64)
        .collect();
    let total_weight: f64 = weights.iter().sum::<f64>().max(1.0);
    let span = (end - start).max(0.1);

    let mut word_spans: Vec<(f64, f64)> = Vec::with_capacity(flat_words.len());
    let mut acc = 0.0;
    for &w in &weights {
        let ws = start + span * (acc / total_weight);
        acc += w;
        let we = start + span * (acc / total_weight);
        word_spans.push((ws, we.max(ws)));
    }

    let mut lines_json = Vec::with_capacity(lines_units.len());
    let mut quality_lines = Vec::with_capacity(lines_units.len());
    let mut at = 0usize;
    let mut total_letter_words = 0usize;
    for (li, line) in lines_units.iter().enumerate() {
        let mut words_json = Vec::with_capacity(line.len());
        let mut q_row = Vec::with_capacity(line.len());
        for (j, text) in line.iter().enumerate() {
            let (ws, we) = word_spans[at + j];
            words_json.push(json!({
                "text": text,
                "start_time": round2(ws),
                "end_time": round2(we),
            }));
            if has_letters(text) {
                total_letter_words += 1;
                let s_singer = (ws - shift).max(0.0);
                let e_singer = (we - shift).max(s_singer);
                q_row.push(WordQuality {
                    text: text.clone(),
                    status: "ok",
                    fa_start: Some(s_singer),
                    fa_end: Some(e_singer),
                    scribe_start: None,
                    scribe_end: None,
                    loss: None,
                    confidence: Some("high"),
                });
            }
        }
        let ls = words_json
            .first()
            .map(|w| w["start_time"].clone())
            .unwrap_or_else(|| json!(round2(start)));
        let le = words_json
            .last()
            .map(|w| w["end_time"].clone())
            .unwrap_or_else(|| json!(round2(end)));
        lines_json.push(json!({
            "text": line_texts.get(li).cloned().unwrap_or_else(|| line.join(" ")),
            "start_time": ls,
            "end_time": le,
            "words": words_json,
        }));
        if !q_row.is_empty() {
            quality_lines.push(q_row);
        }
        at += line.len();
    }

    let timing = json!({
        "start_time": round2(start),
        "end_time": round2(end),
    });
    let quality = VerseQuality {
        verse: verse_idx,
        status: "good",
        properly_timed: total_letter_words,
        total_words: total_letter_words,
        shared_anchors: 0,
        agreeing_anchors: 0,
        unfitted_lines: Vec::new(),
        lines: quality_lines,
        reason: "line_sweep",
    };
    (timing, Value::Array(lines_json), quality)
}

/// Re-insert `line_sweep` verses (excluded from word-level alignment) at their original indices, bracketing
/// each contiguous run between its neighboring timed verses and tightening to Scribe vocal activity inside
/// that gap when present. Returns `(full_timed, sweep_verse_qualities)`.
pub fn splice_line_sweep_verses(
    all_verses: &[String],
    sweep_mask: &[bool],
    non_sweep_timed: Option<Timed>,
    non_sweep_to_orig: &[usize],
    scribe_words: &[Word],
    shift: f64,
    audio_duration: f64,
) -> (Timed, Vec<(usize, VerseQuality)>) {
    let n = all_verses.len();
    let mut timings = vec![json!({"start_time": null, "end_time": null}); n];
    let mut lines = vec![Value::Null; n];
    let mut warnings = Vec::new();
    let mut suggested_repeats = Vec::new();

    if let Some(t) = non_sweep_timed {
        warnings = t.warnings;
        for (compact_i, &orig_i) in non_sweep_to_orig.iter().enumerate() {
            if let Some(slot) = t.timings.get(compact_i) {
                timings[orig_i] = slot.clone();
            }
            if let Some(slot) = t.lines.get(compact_i) {
                lines[orig_i] = slot.clone();
            }
        }
        // Remap compact verse indices inside suggested_repeats back to original indices
        for mut rep in t.suggested_repeats {
            if let Some(obj) = rep.as_object_mut() {
                for key in ["after_verse", "source_verse", "replace_verse"] {
                    if let Some(idx) = obj.get(key).and_then(Value::as_u64).map(|v| v as usize) {
                        if let Some(&orig) = non_sweep_to_orig.get(idx) {
                            obj.insert(key.into(), json!(orig));
                        }
                    }
                }
            }
            suggested_repeats.push(rep);
        }
    }

    // Prepare kept Scribe words on the karaoke timeline to tighten sweep bounds to actual vocal activity
    let sc_units = heard_units(scribe_words);
    let sc_kept = drop_bunched(&sc_units);
    let sc_karaoke: Vec<(f64, f64)> = sc_kept
        .iter()
        .map(|&k| {
            let w = &sc_units[k];
            ((w.start + shift).max(0.0), (w.end + shift).max(0.0))
        })
        .collect();

    fn end_of(timings: &[Value], idx: usize) -> Option<f64> {
        timings[idx]
            .get("end_time")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
            .or_else(|| {
                timings[idx]
                    .get("start_time")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite())
            })
    }
    fn start_of(timings: &[Value], idx: usize) -> Option<f64> {
        timings[idx]
            .get("start_time")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
    }

    let mut sweep_qualities = Vec::new();
    let mut i = 0usize;
    while i < n {
        if !sweep_mask.get(i).copied().unwrap_or(false) {
            i += 1;
            continue;
        }
        let run_start = i;
        while i + 1 < n && sweep_mask.get(i + 1).copied().unwrap_or(false) {
            i += 1;
        }
        let run_end = i;

        let min_bound = (0..run_start)
            .rev()
            .find_map(|idx| end_of(&timings, idx))
            .unwrap_or(0.0);
        let max_bound = (run_end + 1..n)
            .find_map(|idx| start_of(&timings, idx))
            .map(|ns| (ns - 0.1).max(min_bound + 0.5))
            .unwrap_or_else(|| {
                let fallback = (audio_duration + shift).max(min_bound + 2.0);
                fallback.max(min_bound + 0.5)
            });

        // Look for Scribe vocal activity inside [min_bound, max_bound]
        let active: Vec<(f64, f64)> = sc_karaoke
            .iter()
            .copied()
            .filter(|&(s, e)| s >= min_bound - 0.15 && s <= max_bound && e <= max_bound + 0.5)
            .collect();

        let (span_start, span_end) =
            if let (Some(&(first_s, _)), Some(&(_, last_e))) = (active.first(), active.last()) {
                let s = (first_s - LEAD_SECONDS).max(min_bound);
                let e = last_e.min(max_bound).max(s + 0.5);
                (s, e)
            } else {
                let gap = (max_bound - min_bound).max(0.5);
                let pad = (gap * 0.08).min(0.4);
                let s = min_bound + pad;
                let e = (max_bound - pad).max(s + 0.5);
                (s, e)
            };

        // Split [span_start, span_end] proportionally across any consecutive sweep verses
        let weights: Vec<f64> = (run_start..=run_end)
            .map(|vi| {
                all_verses[vi]
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .count()
                    .max(1) as f64
            })
            .collect();
        let total_w: f64 = weights.iter().sum::<f64>().max(1.0);
        let total_span = (span_end - span_start).max(0.5);
        let mut acc = 0.0;
        for (offset, vi) in (run_start..=run_end).enumerate() {
            let vs = span_start + total_span * (acc / total_w);
            acc += weights[offset];
            let ve = span_start + total_span * (acc / total_w);
            let (t_json, l_json, q) =
                build_line_sweep_verse(&all_verses[vi], vi, vs, ve.max(vs + 0.3), shift);
            timings[vi] = t_json;
            lines[vi] = l_json;
            sweep_qualities.push((vi, q));
        }

        i = run_end + 1;
    }

    (
        Timed {
            timings,
            lines,
            warnings,
            verses: all_verses.to_vec(),
            inserted: Vec::new(),
            suggested_repeats,
        },
        sweep_qualities,
    )
}

/// Expand a `ForcedAlignmentCheck` computed over non-sweep verses back to the full verse list,
/// inserting `line_sweep` `VerseQuality` entries at their original indices.
pub fn expand_check_with_line_sweeps(
    check: Option<ForcedAlignmentCheck>,
    total_verses: usize,
    sweep_qualities: &[(usize, VerseQuality)],
    non_sweep_to_orig: &[usize],
) -> ForcedAlignmentCheck {
    let mut full_verses: Vec<Option<VerseQuality>> = vec![None; total_verses];
    let mut sweep_words = 0usize;
    for (vi, q) in sweep_qualities {
        sweep_words += q.total_words;
        if let Some(slot) = full_verses.get_mut(*vi) {
            *slot = Some(q.clone());
        }
    }
    let Some(base) = check else {
        let verses: Vec<VerseQuality> = full_verses.into_iter().flatten().collect();
        return ForcedAlignmentCheck {
            accepted: !verses.is_empty(),
            level: if verses.is_empty() { "poor" } else { "good" },
            properly_timed: sweep_words,
            total_words: sweep_words,
            shared_anchors: 0,
            agreeing_anchors: 0,
            median_loss: None,
            verses,
            reason: if sweep_words > 0 {
                "ok"
            } else {
                "empty_alignment"
            },
        };
    };

    for (compact_i, mut vq) in base.verses.into_iter().enumerate() {
        if let Some(&orig_i) = non_sweep_to_orig.get(compact_i) {
            vq.verse = orig_i;
            if let Some(slot) = full_verses.get_mut(orig_i) {
                *slot = Some(vq);
            }
        }
    }
    let verses: Vec<VerseQuality> = full_verses.into_iter().flatten().collect();
    ForcedAlignmentCheck {
        accepted: base.accepted,
        level: base.level,
        properly_timed: base.properly_timed + sweep_words,
        total_words: base.total_words + sweep_words,
        shared_anchors: base.shared_anchors,
        agreeing_anchors: base.agreeing_anchors,
        median_loss: base.median_loss,
        verses,
        reason: base.reason,
    }
}

/// Expand a `ForcedAlignmentHealth` computed over non-sweep verses back to original verse indices.
pub fn expand_health_with_line_sweeps(
    health: Option<ForcedAlignmentHealth>,
    total_verses: usize,
    non_sweep_to_orig: &[usize],
) -> ForcedAlignmentHealth {
    let Some(base) = health else {
        return ForcedAlignmentHealth {
            mismatch_detected: false,
            overall_loss: 0.0,
            properly_timed: 0,
            total_words: 0,
            properly_timed_share: 1.0,
            flagged_verses: Vec::new(),
            verse_median_losses: vec![0.0; total_verses],
        };
    };
    let mut median_losses = vec![0.0; total_verses];
    for (compact_i, &loss) in base.verse_median_losses.iter().enumerate() {
        if let Some(&orig_i) = non_sweep_to_orig.get(compact_i) {
            median_losses[orig_i] = loss;
        }
    }
    let mut flagged: Vec<usize> = base
        .flagged_verses
        .into_iter()
        .filter_map(|ci| non_sweep_to_orig.get(ci).copied())
        .collect();
    flagged.sort_unstable();
    ForcedAlignmentHealth {
        mismatch_detected: base.mismatch_detected,
        overall_loss: base.overall_loss,
        properly_timed: base.properly_timed,
        total_words: base.total_words,
        properly_timed_share: base.properly_timed_share,
        flagged_verses: flagged,
        verse_median_losses: median_losses,
    }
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
        // The two omitted repeats and the expansion of the minified final chorus are suggested without mutating the lyrics
        assert_eq!(timed.verses, verses);
        assert!(timed.inserted.is_empty());
        assert_eq!(timed.suggested_repeats.len(), 3);
        assert_eq!(timed.suggested_repeats[0]["after_verse"], 0);
        assert_eq!(timed.suggested_repeats[0]["source_verse"], 1);
        assert_eq!(timed.suggested_repeats[0]["text"], chorus);
        assert_eq!(timed.suggested_repeats[1]["after_verse"], 0);
        assert_eq!(timed.suggested_repeats[2]["replace_verse"], 2);
        assert_eq!(timed.suggested_repeats[2]["source_verse"], 1);
        assert_eq!(timed.suggested_repeats[2]["text"], chorus);
        assert!(timed.timings.iter().all(|t| !t["start_time"].is_null()));
        // The last verse still stays on screen through the rest of the chorus
        assert!(timed.timings[2]["end_time"].as_f64().unwrap() > 43.5);

        // Accepting all suggestions (inserting the 2 repeats and expanding the minified chorus) times all 5 verses cleanly
        let expanded = vec![
            "a b c d e f g h".to_string(),
            chorus.to_string(),
            chorus.to_string(),
            chorus.to_string(),
            chorus.to_string(),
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

    #[test]
    fn fuzzy_matching_rescues_minor_typos_without_matching_short_unrelated_words() {
        // Hebrew ktiv maleh ("ביוונים" vs "ביונים") and 2-edit 6-letter word ("המצפון" vs "הנצחון")
        let sung = s("ביוונים נלחמנו המצפון");
        let lyrics = s("ביונים נלחמנו הנצחון");
        assert_eq!(align(&sung, &lyrics), vec![Some(0), Some(1), Some(2)]);

        // Short 2-letter unrelated words ("no" vs "to") must not fuzzy-match
        let sung = s("hello no world");
        let lyrics = s("hello to world");
        assert_eq!(align(&sung, &lyrics), vec![Some(0), None, Some(2)]);
    }

    #[test]
    fn split_and_merged_words_keep_accurate_timestamps() {
        // 2:1: Scribe split "שיר-החנוכה" into "שיר" + "החנוכה" and "יומולדת" into "יום" + "הולדת" (final ם folds to מ)
        let verses = vec!["שיר-החנוכה יומולדת".to_string()];
        let t = vec![
            Word {
                text: "שיר".into(),
                start: 5.0,
                end: 5.4,
            },
            Word {
                text: "החנוכה".into(),
                start: 5.5,
                end: 6.2,
            },
            Word {
                text: "יום".into(),
                start: 8.0,
                end: 8.3,
            },
            Word {
                text: "הולדת".into(),
                start: 8.4,
                end: 9.0,
            },
        ];
        let timed = time_words(&verses, &t, 0.0, true).unwrap();
        let words = timed.lines[0][0]["words"].as_array().unwrap();
        assert_eq!(words[0]["start_time"], round2(5.0 - LEAD_SECONDS));
        assert_eq!(words[1]["start_time"], round2(8.0 - LEAD_SECONDS));
        assert!(timed.warnings.is_empty(), "{:?}", timed.warnings);

        // 1:2: Scribe merged "every" (5) + "body" (4) into "everybody" (duration 0.9 s -> 5/9 of 0.9 = 0.5 s)
        let verses = vec!["hello every body now".to_string()];
        let t = vec![
            Word {
                text: "hello".into(),
                start: 1.0,
                end: 1.5,
            },
            Word {
                text: "everybody".into(),
                start: 2.0,
                end: 2.9,
            },
            Word {
                text: "now".into(),
                start: 4.0,
                end: 4.5,
            },
        ];
        let timed = time_words(&verses, &t, 0.0, true).unwrap();
        let words = timed.lines[0][0]["words"].as_array().unwrap();
        assert_eq!(words[1]["start_time"], round2(2.0 - LEAD_SECONDS));
        assert_eq!(words[2]["start_time"], round2(2.5 - LEAD_SECONDS));
        assert_eq!(words[3]["start_time"], round2(4.0 - LEAD_SECONDS));
    }

    #[test]
    fn merge_never_swallows_extra_word_or_crosses_verse_boundary() {
        // Extra "a" before exact "something": "something" must match index 1, not swallow index 0 into 2:1
        let sung = s("a something");
        let lyrics = s("something");
        assert_eq!(align(&sung, &lyrics), vec![Some(1)]);

        // 1:2 must never cross a verse boundary ("every" at end of verse 0 + "body" at start of verse 1)
        let sung = s("everybody");
        let lyrics = s("every body");
        let detailed = align_verses_detailed(&sung, &lyrics, &[0, 1]);
        assert!(detailed
            .iter()
            .all(|m| !matches!(m, Some(WordMatch::Split { .. }))));
    }

    #[test]
    fn repeated_chorus_with_minor_scribe_typos_is_still_detected() {
        let chorus = "remember to let her into your heart forever";
        let v1 = "morning light shines across the open window";
        let v2 = "evening rain falls quietly along the empty street";
        let typo_chorus = "remembr to let her into your hart forevr";
        let mut t = sing(v1, 0.0);
        t.extend(sing(chorus, 10.0));
        t.extend(sing(v2, 20.0));
        t.extend(sing(typo_chorus, 30.0));
        let verses = vec![v1.to_string(), chorus.to_string(), v2.to_string()];
        let timed = time_words(&verses, &t, 0.0, true).unwrap();
        assert_eq!(timed.verses, verses);
        assert!(timed.inserted.is_empty());
        assert_eq!(timed.suggested_repeats.len(), 1);
        assert_eq!(timed.suggested_repeats[0]["after_verse"], 2);
        assert_eq!(timed.suggested_repeats[0]["source_verse"], 1);
        assert_eq!(timed.suggested_repeats[0]["start_time"], 29.8);
    }

    #[test]
    fn forced_alignment_quality_gate_accepts_clean_alignment_and_rejects_broken_ones() {
        let verses = vec![
            "one two three four five".to_string(),
            "six seven eight nine ten".to_string(),
        ];
        let mut clean_fa = sing("one two three four five", 1.0);
        clean_fa.extend(sing("six seven eight nine ten", 6.0));
        // Scribe misheard 3 words completely, but its remaining 7 anchors match clean_fa closely
        let mut noisy_scribe = sing("one foo three bar five", 1.05);
        noisy_scribe.extend(sing("six seven baz nine ten", 6.05));
        let ok = evaluate_forced_alignment(&verses, &clean_fa, &noisy_scribe);
        assert!(ok.accepted, "{:?}", ok);
        assert_eq!(ok.properly_timed, 10);
        assert_eq!(ok.agreeing_anchors, ok.shared_anchors);

        // Collapsed / bunched second verse (as if the singer skipped verse 2): must be rejected
        let mut bunched_fa = sing("one two three four five", 1.0);
        for (i, word) in ["six", "seven", "eight", "nine", "ten"].iter().enumerate() {
            bunched_fa.push(Word {
                text: (*word).into(),
                start: 3.5 + 0.02 * i as f64,
                end: 3.5 + 0.02 * i as f64 + 0.01,
            });
        }
        let collapsed = evaluate_forced_alignment(&verses, &bunched_fa, &noisy_scribe);
        assert!(!collapsed.accepted, "{:?}", collapsed);
        assert_eq!(collapsed.reason, "low_properly_timed_share");

        // Forced alignment drifted onto a different part of the song (disagrees with Scribe anchors)
        let mut drifted_fa = sing("one two three four five", 1.0);
        drifted_fa.extend(sing("six seven eight nine ten", 20.0));
        let drifted = evaluate_forced_alignment(&verses, &drifted_fa, &noisy_scribe);
        assert!(!drifted.accepted, "{:?}", drifted);
        assert_eq!(drifted.reason, "low_anchor_agreement");

        // Wrong-song recording: Scribe heard unrelated words (no anchors)
        let wrong_scribe = sing(
            "completely unrelated lyrics from another track altogether",
            1.0,
        );
        let wrong = evaluate_forced_alignment(&verses, &clean_fa, &wrong_scribe);
        assert!(!wrong.accepted, "{:?}", wrong);
        assert_eq!(wrong.reason, "too_few_scribe_anchors");
    }

    #[test]
    fn diagnose_forced_alignment_flags_mismatched_verses_without_scribe() {
        use crate::scribe::{AlignedWord, ForcedAlignment};

        let verses = vec![
            "one two three four five".to_string(),
            "six seven eight nine ten".to_string(),
            "eleven twelve thirteen fourteen fifteen".to_string(),
        ];

        // Clean alignment across all 3 verses -> no mismatch
        let mut clean_words = Vec::new();
        for (vi, v) in verses.iter().enumerate() {
            for (wi, text) in v.split_whitespace().enumerate() {
                let start = 1.0 + vi as f64 * 10.0 + wi as f64 * 0.5;
                clean_words.push(AlignedWord {
                    text: text.into(),
                    start,
                    end: start + 0.35,
                    loss: 0.9,
                });
            }
        }
        let clean = ForcedAlignment {
            words: clean_words.clone(),
            loss: 0.9,
            audio_seconds: 25.0,
            raw: json!({}),
        };
        let ok = diagnose_forced_alignment(&verses, &clean);
        assert!(!ok.mismatch_detected, "{:?}", ok);
        assert!(ok.flagged_verses.is_empty());

        // Verse 2 collapsed to 0.001s spikes with high loss (as when verse 2 wasn't sung)
        let mut broken_words = clean_words.clone();
        for w in &mut broken_words[5..10] {
            w.start = 5.0;
            w.end = 5.001;
            w.loss = 8.5;
        }
        let broken = ForcedAlignment {
            words: broken_words,
            loss: 4.2,
            audio_seconds: 25.0,
            raw: json!({}),
        };
        let diag = diagnose_forced_alignment(&verses, &broken);
        assert!(diag.mismatch_detected, "{:?}", diag);
        assert_eq!(diag.flagged_verses, vec![1]);
        assert!(diag.verse_median_losses[1] >= 8.0);
        assert!(diag.verse_median_losses[0] < 1.5);
    }

    #[test]
    fn forced_alignment_reports_unfitted_verses_and_lines() {
        // 3 verses; verse 1 has 2 lines where line 2 drifts vs Scribe, verse 3 was not sung at all (0 Scribe anchors)
        let verses = vec![
            "alpha beta gamma delta\nepsilon zeta eta theta".to_string(),
            "iota kappa lambda mu\nnu xi omicron pi".to_string(),
            "rho sigma tau upsilon".to_string(),
        ];
        // Good song-wide forced alignment except line 2 of verse 1 drifted and verse 3 wasn't heard by Scribe
        let mut fa = sing("alpha beta gamma delta", 1.0);
        fa.extend(sing("epsilon zeta eta theta", 15.0)); // drifted from Scribe's 4.0
        fa.extend(sing("iota kappa lambda mu nu xi omicron pi", 20.0));
        fa.extend(sing("rho sigma tau upsilon", 30.0)); // hallucinated over instrumental

        let mut scribe = sing("alpha beta gamma delta", 1.0);
        scribe.extend(sing("epsilon zeta eta theta", 4.0));
        scribe.extend(sing("iota kappa lambda mu nu xi omicron pi", 20.0));
        // Verse 3 was skipped by the singer, so Scribe didn't hear it at all

        let check = evaluate_forced_alignment(&verses, &fa, &scribe);
        assert_eq!(check.verses.len(), 3);
        assert_eq!(check.verses[0].status, "partial");
        assert_eq!(check.verses[0].unfitted_lines.len(), 1);
        assert_eq!(check.verses[0].unfitted_lines[0].line, 1);
        assert_eq!(
            check.verses[0].unfitted_lines[0].reason,
            "mismatched_with_scribe"
        );
        assert_eq!(check.verses[1].status, "good");
        assert!(check.verses[1].unfitted_lines.is_empty());
        assert_eq!(check.verses[2].status, "unfitted");
        assert_eq!(check.verses[2].reason, "not_heard_by_scribe");

        let warnings = check.hebrew_warnings();
        assert!(
            warnings.iter().any(|w| w.contains("שורה 2 בבית 1")),
            "{:?}",
            warnings
        );
        assert!(
            warnings.iter().any(|w| w.contains("בית 3")),
            "{:?}",
            warnings
        );

        let payload = check.to_json(0.18, false, 0.0);
        assert_eq!(payload["unfitted_verses"], json!([2]));
        assert_eq!(payload["unfitted_lines"].as_array().unwrap().len(), 1);
        assert_eq!(payload["unfitted_lines"][0]["verse"], 0);
        assert_eq!(payload["unfitted_lines"][0]["line"], 1);
        assert_eq!(payload["verses"][0]["lines"][0][0]["status"], json!("ok"));
        assert_eq!(
            payload["verses"][0]["lines"][1][0]["status"],
            json!("mismatch")
        );
        assert_eq!(
            payload["verses"][2]["lines"][0][0]["status"],
            json!("unheard")
        );
        assert_eq!(payload["offset_seconds"], json!(0.0));
        assert_eq!(
            check.to_json(0.18, false, 1.25)["offset_seconds"],
            json!(1.25)
        );
    }

    #[test]
    fn forced_alignment_classifies_relative_loss_confidence() {
        let verses = vec![
            "alpha beta gamma delta epsilon".to_string(),
            "zeta eta theta iota kappa".to_string(),
        ];
        // Normal sung words around median loss 1.5; "eta" has medium loss (3.5), "theta" is missed by Scribe
        // and forced onto unrelated vocals with huge loss (6.2), while clean low-median audio stays high.
        let aligned = |text: &str, start: f64, loss: f64| AlignedWord {
            text: text.into(),
            start,
            end: start + 0.4,
            loss,
        };
        let fa = vec![
            aligned("alpha", 1.0, 1.2),
            aligned("beta", 1.5, 1.5),
            aligned("gamma", 2.0, 1.4),
            aligned("delta", 2.5, 1.6),
            aligned("epsilon", 3.0, 1.5),
            aligned("zeta", 6.0, 1.5),
            aligned("eta", 6.5, 3.5),
            aligned("theta", 7.0, 6.2),
            aligned("iota", 7.5, 1.4),
            aligned("kappa", 8.0, 1.5),
        ];
        let mut scribe = sing("alpha beta gamma delta epsilon", 1.0);
        scribe.extend(sing("zeta eta misheard iota kappa", 6.0));

        let check = evaluate_forced_alignment_with_losses(&verses, &fa, &scribe);
        assert!(check.accepted);
        assert_eq!(check.median_loss, Some(1.5));
        assert_eq!(check.verses[0].status, "good");
        assert_eq!(check.verses[1].status, "partial");
        assert_eq!(check.verses[1].reason, "low_confidence");

        let v2_words = &check.verses[1].lines[0];
        assert_eq!(v2_words[0].status, "ok");
        assert_eq!(v2_words[0].confidence, Some("high"));
        assert_eq!(v2_words[1].status, "ok");
        assert_eq!(v2_words[1].confidence, Some("medium"));
        assert_eq!(v2_words[2].status, "low_confidence");
        assert_eq!(v2_words[2].confidence, Some("low"));
        assert_eq!(v2_words[2].loss, Some(6.2));

        let payload = check.to_json(2.13, false, 0.0);
        assert_eq!(payload["median_loss"], json!(1.5));
        assert_eq!(
            payload["verses"][1]["lines"][0][2]["confidence"],
            json!("low")
        );
        assert_eq!(payload["verses"][1]["lines"][0][2]["loss"], json!(6.2));

        // Clean spoken audio (median 0.25) with one slightly noisier word (loss 1.2) must NOT false-alarm
        assert_eq!(classify_word_confidence(1.2, 0.25), "high");
        assert_eq!(classify_word_confidence(2.8, 0.25), "medium");
        assert_eq!(classify_word_confidence(4.6, 0.25), "low");
    }

    #[test]
    fn minified_verse_suggests_expansion_from_full_chorus() {
        let v1 = "ראיתי תכנרת זוהרת בטורקיז\nוגל סגול כהה הריע והתיז";
        let full_chorus =
            "הכל פתוח עוד לא מאוחר\nמצב הרוח ישתפר מחר\nזה יתכן זה אפשרי\nכל עוד אנחנו כאן שרים";
        let v2 = "בתל אביב טיילתי חופשי מדאגה\nלאן שהסתכלתי הייתה לי חגיגה";
        let minified = "הכל פתוח עוד לא מאוחר...";
        let v3 = "גלשתי בחרמון נפלתי על האף\nנפגשתי עם המון אנשים נשים וטף";

        let mut t = sing(&v1.replace('\n', " "), 0.0);
        t.extend(sing(&full_chorus.replace('\n', " "), 10.0));
        t.extend(sing(&v2.replace('\n', " "), 25.0));
        t.extend(sing(&full_chorus.replace('\n', " "), 40.0));
        t.extend(sing(&v3.replace('\n', " "), 55.0));

        let verses = vec![
            v1.to_string(),
            full_chorus.to_string(),
            v2.to_string(),
            minified.to_string(),
            v3.to_string(),
        ];
        let timed = time_words(&verses, &t, 0.0, true).unwrap();
        assert_eq!(timed.suggested_repeats.len(), 1);
        let rep = &timed.suggested_repeats[0];
        assert_eq!(rep["replace_verse"], json!(3));
        assert_eq!(rep["source_verse"], json!(1));
        assert_eq!(rep["text"], json!(full_chorus));
        // The minified verse stays up while its omitted lines are sung
        let end = timed.timings[3]["end_time"].as_f64().unwrap();
        assert!(end > 46.5 && end < 55.0, "end={}", end);
    }

    #[test]
    fn forced_alignment_trusts_healthy_loss_verse_on_scribe_dropout_and_flags_hallucinated_ones() {
        let verses = vec![
            "alpha beta gamma delta".to_string(),
            "epsilon zeta eta theta".to_string(),
            "iota kappa lambda mu".to_string(),
        ];
        let aligned = |text: &str, start: f64, loss: f64| AlignedWord {
            text: text.into(),
            start,
            end: start + 0.4,
            loss,
        };
        // Scribe dropped out completely during verse 2 (10..13 s), hearing only verses 1 and 3
        let mut scribe = sing("alpha beta gamma delta", 1.0);
        scribe.extend(sing("iota kappa lambda mu", 20.0));

        // Case 1: Verse 2 has healthy Forced Alignment losses matching the rest of the song -> accepted as good
        let healthy_fa = vec![
            aligned("alpha", 1.0, 1.8),
            aligned("beta", 1.4, 2.0),
            aligned("gamma", 1.8, 1.9),
            aligned("delta", 2.2, 2.1),
            aligned("epsilon", 10.0, 2.2),
            aligned("zeta", 10.4, 2.0),
            aligned("eta", 10.8, 2.4),
            aligned("theta", 11.2, 1.9),
            aligned("iota", 20.0, 2.0),
            aligned("kappa", 20.4, 2.1),
            aligned("lambda", 20.8, 1.8),
            aligned("mu", 21.2, 2.0),
        ];
        let check = evaluate_forced_alignment_with_losses(&verses, &healthy_fa, &scribe);
        assert!(check.accepted);
        assert_eq!(check.level, "good");
        assert_eq!(check.verses[1].status, "good");
        assert_eq!(check.verses[1].reason, "ok");

        // Case 2: Verse 2 was actually skipped by the singer and forced onto an instrumental (high loss) -> unfitted
        let hallucinated_fa = vec![
            aligned("alpha", 1.0, 1.8),
            aligned("beta", 1.4, 2.0),
            aligned("gamma", 1.8, 1.9),
            aligned("delta", 2.2, 2.1),
            aligned("epsilon", 10.0, 6.5),
            aligned("zeta", 10.4, 7.1),
            aligned("eta", 10.8, 6.8),
            aligned("theta", 11.2, 7.4),
            aligned("iota", 20.0, 2.0),
            aligned("kappa", 20.4, 2.1),
            aligned("lambda", 20.8, 1.8),
            aligned("mu", 21.2, 2.0),
        ];
        let check = evaluate_forced_alignment_with_losses(&verses, &hallucinated_fa, &scribe);
        assert_eq!(check.verses[1].status, "unfitted");
        assert_eq!(check.verses[1].reason, "not_heard_by_scribe");
        assert_eq!(check.verses[1].lines[0][0].status, "unheard");
    }

    #[test]
    fn forced_alignment_distinguishes_stretched_words_from_collapsed() {
        let verses = vec![
            "alpha beta gamma delta epsilon".to_string(),
            "zeta eta theta iota kappa".to_string(),
        ];
        let fa = vec![
            // "alpha" stretched 25 s across an instrumental break (> MAX_WORD_DURATION_SECONDS)
            Word {
                text: "alpha".into(),
                start: 1.0,
                end: 26.0,
            },
            w("beta", 26.1),
            w("gamma", 26.5),
            w("delta", 26.9),
            w("epsilon", 27.3),
            // "zeta" collapsed to 0.005 s (< MIN_WORD_DURATION_SECONDS)
            Word {
                text: "zeta".into(),
                start: 30.0,
                end: 30.005,
            },
            w("eta", 30.4),
            w("theta", 30.8),
            w("iota", 31.2),
            w("kappa", 31.6),
        ];
        let mut scribe = sing("alpha beta gamma delta epsilon", 25.7);
        scribe.extend(sing("zeta eta theta iota kappa", 30.0));

        let check = evaluate_forced_alignment(&verses, &fa, &scribe);
        let stretched = &check.verses[0].lines[0][0];
        assert_eq!(stretched.status, "stretched");
        assert_eq!(stretched.fa_start, Some(1.0));
        assert_eq!(stretched.fa_end, Some(26.0));

        let collapsed = &check.verses[1].lines[0][0];
        assert_eq!(collapsed.status, "collapsed");
        assert_eq!(collapsed.fa_start, None);
    }

    #[test]
    fn forced_alignment_ignores_sparse_cross_verse_scribe_dropout_and_softens_confident_disagreement(
    ) {
        let aligned = |text: &str, start: f64, loss: f64| AlignedWord {
            text: text.into(),
            start,
            end: start + 0.4,
            loss,
        };
        // 3 verses; verse 2 has 8 words across 2 lines where FA is cleanly aligned (10..13.2 s) with healthy loss,
        // while Scribe dropped out after word 1 (10.0 s) and jumped 70 s forward onto verse 3's repeat.
        let verses = vec![
            "alpha beta gamma delta".to_string(),
            "chorus one two three\nchorus four five six".to_string(),
            "chorus one two three\nchorus four five six".to_string(),
        ];
        let mut fa = vec![
            aligned("alpha", 1.0, 1.8),
            aligned("beta", 1.5, 1.9),
            aligned("gamma", 2.0, 2.0),
            aligned("delta", 2.5, 1.9),
        ];
        for (i, w) in [
            "chorus", "one", "two", "three", "chorus", "four", "five", "six",
        ]
        .iter()
        .enumerate()
        {
            fa.push(aligned(w, 10.0 + 0.4 * i as f64, 2.1));
        }
        for (i, w) in [
            "chorus", "one", "two", "three", "chorus", "four", "five", "six",
        ]
        .iter()
        .enumerate()
        {
            fa.push(aligned(w, 80.0 + 0.4 * i as f64, 2.0));
        }
        // Scribe heard verse 1, only the very first word "chorus" of verse 2, then went silent until verse 3 at 80 s
        let mut scribe = sing("alpha beta gamma delta", 1.0);
        scribe.push(w("chorus", 10.0));
        scribe.extend(sing("chorus one two three chorus four five six", 80.0));

        let check = evaluate_forced_alignment_with_losses(&verses, &fa, &scribe);
        assert!(check.accepted);
        assert_eq!(check.verses[1].status, "good", "{:?}", check.verses[1]);
        assert!(check.verses[1].unfitted_lines.is_empty());

        // Now test a coherent method disagreement: Scribe heard all 4 words of verse 2 cleanly at 40 s while
        // confident FA timed all 4 words cleanly at 10 s -> flagged "partial" (disagreement), NOT "unfitted"
        let verses2 = vec![
            "alpha beta gamma delta".to_string(),
            "epsilon zeta eta theta".to_string(),
            "iota kappa lambda mu".to_string(),
        ];
        let fa2 = vec![
            aligned("alpha", 1.0, 1.8),
            aligned("beta", 1.5, 1.9),
            aligned("gamma", 2.0, 2.0),
            aligned("delta", 2.5, 1.9),
            aligned("epsilon", 10.0, 2.0),
            aligned("zeta", 10.4, 2.1),
            aligned("eta", 10.8, 1.9),
            aligned("theta", 11.2, 2.0),
            aligned("iota", 50.0, 1.9),
            aligned("kappa", 50.4, 2.0),
            aligned("lambda", 50.8, 1.8),
            aligned("mu", 51.2, 2.0),
        ];
        let mut scribe2 = sing("alpha beta gamma delta", 1.0);
        scribe2.extend(sing("epsilon zeta eta theta", 40.0));
        scribe2.extend(sing("iota kappa lambda mu", 50.0));

        let check2 = evaluate_forced_alignment_with_losses(&verses2, &fa2, &scribe2);
        assert_eq!(check2.verses[1].status, "partial", "{:?}", check2.verses[1]);
        assert_eq!(check2.verses[1].reason, "mismatched_with_scribe");
    }

    #[test]
    fn forced_alignment_ignores_collapsed_scribe_slivers_on_healthy_lines() {
        let aligned = |text: &str, start: f64, end: f64, loss: f64| AlignedWord {
            text: text.into(),
            start,
            end,
            loss,
        };
        // Reproduces "יום יבוא" verses 6 & 7:
        // - Verse 1: clean baseline
        // - Verse 2: line 0 has healthy FA across all 4 words while Scribe missed 2 words and
        //   crushed word 4 into a 0.02 s sliver (even though line 1 has one collapsed FA word).
        // - Verse 3: line 0 has healthy FA across repeated phrase while Scribe missed the first
        //   repetition and crushed the final word to 0.00 s duration.
        let verses = vec![
            "alpha beta gamma delta".to_string(),
            "one two three four\nfive six seven eight".to_string(),
            "day comes day comes\nsoon very soon indeed".to_string(),
        ];
        let fa = vec![
            // Verse 1
            aligned("alpha", 1.0, 1.4, 2.0),
            aligned("beta", 1.5, 1.9, 2.1),
            aligned("gamma", 2.0, 2.4, 2.0),
            aligned("delta", 2.5, 2.9, 2.2),
            // Verse 2 line 0 (healthy FA, all high confidence)
            aligned("one", 93.58, 93.64, 3.2),
            aligned("two", 93.64, 93.96, 2.1),
            aligned("three", 94.94, 95.08, 2.6),
            aligned("four", 95.10, 96.00, 2.4),
            // Verse 2 line 1 (one collapsed word makes fa_verse_confident=false, testing per-line guard)
            aligned("five", 96.36, 96.37, 7.3),
            aligned("six", 96.80, 97.26, 1.4),
            aligned("seven", 97.34, 97.84, 1.1),
            aligned("eight", 97.86, 98.94, 2.5),
            // Verse 3 line 0 (healthy median loss, one noisy first word, clean durations)
            aligned("day", 109.68, 109.74, 4.0),
            aligned("comes", 109.76, 110.28, 2.9),
            aligned("day", 111.02, 111.24, 1.8),
            aligned("comes", 111.26, 111.84, 2.8),
            // Verse 3 line 1
            aligned("soon", 112.52, 113.22, 2.1),
            aligned("very", 113.28, 114.04, 1.5),
            aligned("soon", 114.04, 114.18, 2.1),
            aligned("indeed", 114.24, 114.84, 1.5),
        ];
        let mut scribe = sing("alpha beta gamma delta", 1.0);
        // Verse 2: Scribe missed "one two", shifted "three" +1.14 s, crushed "four" to 0.02 s
        scribe.push(Word {
            text: "three".into(),
            start: 96.08,
            end: 96.28,
        });
        scribe.push(Word {
            text: "four".into(),
            start: 96.28,
            end: 96.30,
        });
        scribe.push(Word {
            text: "five".into(),
            start: 96.38,
            end: 96.78,
        });
        scribe.push(Word {
            text: "six".into(),
            start: 96.84,
            end: 97.28,
        });
        scribe.push(Word {
            text: "seven".into(),
            start: 97.38,
            end: 97.84,
        });
        scribe.push(Word {
            text: "eight".into(),
            start: 97.86,
            end: 98.96,
        });
        // Verse 3: Scribe missed first "day comes" and crushed second "comes" to 0.00 s
        scribe.push(Word {
            text: "day".into(),
            start: 111.02,
            end: 111.24,
        });
        scribe.push(Word {
            text: "comes".into(),
            start: 111.26,
            end: 111.84,
        });
        scribe.push(Word {
            text: "day".into(),
            start: 111.84,
            end: 111.88,
        });
        scribe.push(Word {
            text: "comes".into(),
            start: 111.88,
            end: 111.88,
        });
        scribe.push(Word {
            text: "soon".into(),
            start: 112.52,
            end: 113.22,
        });
        scribe.push(Word {
            text: "very".into(),
            start: 113.30,
            end: 114.04,
        });
        scribe.push(Word {
            text: "soon".into(),
            start: 114.06,
            end: 114.18,
        });
        scribe.push(Word {
            text: "indeed".into(),
            start: 114.28,
            end: 114.84,
        });

        let check = evaluate_forced_alignment_with_losses(&verses, &fa, &scribe);
        assert!(
            check.verses[1].unfitted_lines.is_empty(),
            "{:?}",
            check.verses[1]
        );
        assert!(
            check.verses[2].unfitted_lines.is_empty(),
            "{:?}",
            check.verses[2]
        );
        assert_eq!(check.verses[2].status, "good", "{:?}", check.verses[2]);
    }

    #[test]
    fn in_verse_delayed_echo_keeps_earlier_lead_vocal() {
        // Second voice echoes "אוהב אותך" in delay mid-verse; alignment must pick the lead (indices 1, 2), not the echo (3, 4)
        let sung = s("אני אוהב אותך אוהב אותך תמיד בכל ליבי");
        let lyrics = s("אני אוהב אותך תמיד בכל ליבי");
        assert_eq!(
            align(&sung, &lyrics),
            vec![Some(0), Some(1), Some(2), Some(5), Some(6), Some(7)]
        );

        // Single-word in-verse echo also keeps the lead word
        let sung = s("תן לי יד יד ועוד יד");
        let lyrics = s("תן לי יד ועוד יד");
        assert_eq!(
            align(&sung, &lyrics),
            vec![Some(0), Some(1), Some(2), Some(4), Some(5)]
        );
    }

    #[test]
    fn rapid_short_syllable_singing_is_preserved_while_collapsed_pileups_are_dropped() {
        // Fast rhythmic "לה לה לה לה" (0.12 s apart, 0.10 s duration each -> 4 words in 0.36 s < 0.45 s): must be KEPT
        let fast_la: Vec<Word> = (0..6)
            .map(|i| Word {
                text: "לה".into(),
                start: 10.0 + 0.12 * i as f64,
                end: 10.0 + 0.12 * i as f64 + 0.10,
            })
            .collect();
        assert_eq!(drop_bunched(&fast_la), vec![0, 1, 2, 3, 4, 5]);

        // Genuine collapsed hallucination of "לה" (0.02 s apart, 0.01 s duration): must still be DROPPED
        let collapsed_la: Vec<Word> = (0..5)
            .map(|i| Word {
                text: "לה".into(),
                start: 10.0 + 0.02 * i as f64,
                end: 10.0 + 0.02 * i as f64 + 0.01,
            })
            .collect();
        assert!(drop_bunched(&collapsed_la).is_empty());

        // Long words packed tightly (even 0.10 s apart) are not short vocalizations -> still DROPPED
        let packed_long: Vec<Word> = (0..5)
            .map(|i| Word {
                text: "impossible".into(),
                start: 10.0 + 0.10 * i as f64,
                end: 10.0 + 0.10 * i as f64 + 0.09,
            })
            .collect();
        assert!(drop_bunched(&packed_long).is_empty());
    }

    #[test]
    fn vocalization_homophones_elongations_and_merged_repeats_align_cleanly() {
        // Scribe hears "לא" instead of "לה", elongates "אההה" for "אה", and merges "להלהלה" into one token
        let verses = vec!["לה לה לה\nאה לה לה לה".to_string()];
        let transcript = vec![
            Word {
                text: "לא".into(),
                start: 1.0,
                end: 1.25,
            },
            Word {
                text: "לא".into(),
                start: 1.3,
                end: 1.55,
            },
            Word {
                text: "לה".into(),
                start: 1.6,
                end: 1.9,
            },
            Word {
                text: "אההה".into(),
                start: 2.2,
                end: 2.9,
            },
            Word {
                text: "להלהלה".into(),
                start: 3.0,
                end: 3.9,
            },
        ];
        let timed = time_words(&verses, &transcript, 0.0, true).unwrap();
        let line0 = timed.lines[0][0]["words"].as_array().unwrap();
        let line1 = timed.lines[0][1]["words"].as_array().unwrap();
        assert_eq!(line0[0]["start_time"], round2(1.0 - LEAD_SECONDS));
        assert_eq!(line0[1]["start_time"], round2(1.3 - LEAD_SECONDS));
        assert_eq!(line0[2]["start_time"], round2(1.6 - LEAD_SECONDS));
        assert_eq!(line1[0]["start_time"], round2(2.2 - LEAD_SECONDS));
        // Merged "להלהלה" (3.0..3.9) splits into 3.0, 3.3, 3.6
        assert_eq!(line1[1]["start_time"], round2(3.0 - LEAD_SECONDS));
        assert_eq!(line1[2]["start_time"], round2(3.3 - LEAD_SECONDS));
        assert_eq!(line1[3]["start_time"], round2(3.6 - LEAD_SECONDS));
        assert!(timed.warnings.is_empty(), "{:?}", timed.warnings);

        // Single-letter Hebrew words must never cross-match via vocalization families
        assert_eq!(
            align(&s("א ה ו"), &s("ה ו א")),
            vec![Some(1), Some(2), None]
        );
        assert_eq!(align(&s("א"), &s("ה")), vec![None]);
    }

    #[test]
    fn filter_scribe_words_by_ranges_drops_overlapping_echo_midpoints() {
        let words = vec![
            Word {
                text: "שלום".into(),
                start: 1.0,
                end: 1.4,
            },
            Word {
                text: "שלום".into(),
                start: 1.7,
                end: 2.1,
            },
            Word {
                text: "עולם".into(),
                start: 2.4,
                end: 2.9,
            },
        ];
        // Karaoke shift = +0.5 -> echo midpoint is 1.9 + 0.5 = 2.4 in karaoke seconds
        let filtered = filter_scribe_words_by_ranges(&words, 0.5, &[(2.1, 2.7)]);
        assert_eq!(filtered.len(), 2);
        assert_eq!(filtered[0].start, 1.0);
        assert_eq!(filtered[1].text, "עולם");
    }

    #[test]
    fn splice_line_sweep_verses_uses_scribe_activity_and_silent_gap_fallback() {
        // 3 verses: v0 timed [1..3], v1 line_sweep (has Scribe vocalizations 4.2..7.8), v2 timed [9..11]
        // plus v3 line_sweep at end with NO Scribe words (pure humming gap 11..15)
        let all_verses = vec![
            "שורה ראשונה".to_string(),
            "לה לה לה\nלה לה לה".to_string(),
            "שורה שלישית".to_string(),
            "אה אה אה".to_string(),
        ];
        let sweep_mask = [false, true, false, true];
        let active_verses = vec![all_verses[0].clone(), all_verses[2].clone()];
        let active_transcript = vec![
            Word {
                text: "שורה".into(),
                start: 1.0,
                end: 1.8,
            },
            Word {
                text: "ראשונה".into(),
                start: 2.0,
                end: 3.0,
            },
            Word {
                text: "שורה".into(),
                start: 9.0,
                end: 9.8,
            },
            Word {
                text: "שלישית".into(),
                start: 10.0,
                end: 11.0,
            },
        ];
        let active_timed = time_words(&active_verses, &active_transcript, 0.0, true).unwrap();

        let mut full_scribe = active_transcript.clone();
        full_scribe.extend([
            Word {
                text: "לה".into(),
                start: 4.2,
                end: 5.0,
            },
            Word {
                text: "לה".into(),
                start: 6.5,
                end: 7.8,
            },
        ]);

        let (spliced, sweep_qualities) = splice_line_sweep_verses(
            &all_verses,
            &sweep_mask,
            Some(active_timed),
            &[0, 2],
            &full_scribe,
            0.0,
            15.0,
        );
        assert_eq!(spliced.timings.len(), 4);
        assert_eq!(spliced.lines.len(), 4);
        assert_eq!(sweep_qualities.len(), 2);

        // Verse 1 (line_sweep with Scribe activity 4.2..7.8)
        let v1_start = spliced.timings[1]["start_time"].as_f64().unwrap();
        let v1_end = spliced.timings[1]["end_time"].as_f64().unwrap();
        assert!((v1_start - 4.0).abs() < 0.05, "v1_start={v1_start}");
        assert!((v1_end - 7.8).abs() < 0.05, "v1_end={v1_end}");
        // Words in line 0 should sweep continuously without gaps
        let v1_line0 = spliced.lines[1][0]["words"].as_array().unwrap();
        assert_eq!(v1_line0.len(), 3);
        assert_eq!(v1_line0[0]["end_time"], v1_line0[1]["start_time"]);
        assert_eq!(v1_line0[1]["end_time"], v1_line0[2]["start_time"]);

        // Verse 3 (pure humming after v2, no Scribe words) falls back to padded [v2_end..15]
        let v2_end = spliced.timings[2]["end_time"].as_f64().unwrap();
        let v3_start = spliced.timings[3]["start_time"].as_f64().unwrap();
        let v3_end = spliced.timings[3]["end_time"].as_f64().unwrap();
        assert!(
            v3_start > v2_end && v3_start < v2_end + 1.0,
            "v2_end={v2_end} v3_start={v3_start}"
        );
        assert!(v3_end > 14.0 && v3_end <= 15.0, "v3_end={v3_end}");
    }
}
