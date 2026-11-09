//! Word-by-word coloring of a verse in a PowerPoint slide: where each word stands, which parts of the lyrics are
//! colored as they are sung, when, and in which direction.
//!
//! PowerPoint cannot color part of a text on a schedule (an effect aimed at a range of characters colors the whole
//! paragraph, and its "Wipe" has a soft edge several words wide that bleeds into the next word), so `pptx.rs` builds the
//! lyrics from one small text box per word and lays a colored copy of each sung part over it. A colored copy shows its
//! text in a gradient with a hard stop: colored up to a point, transparent after it (a text gradient spans the text
//! of its own box, so the stop is at the fraction of the word that has been sung). Copies with the stop a little
//! further along appear one after another (`steps`), so a sharp edge crosses the word like the one in the video.
//! Because a word's black and colored text are the same text in the same box, they line up exactly whatever the
//! renderer's own measuring says; only where the words stand along a line comes from the measuring done here.
//!
//! Where words stand: every line is centered, characters are as wide as in bold Arial (`text_fit::char_advances_em`)
//! and their order follows the Unicode bidirectional algorithm, as in PowerPoint: a line with any Hebrew is a right to
//! left paragraph (see `pptx::paragraph_props`), Hebrew words read from the right, and an English word or a number
//! inside Hebrew (or the other way round) reads the other way.

use unicode_bidi::{bidi_class, BidiClass, BidiInfo, Level};

use crate::song::Verse;
use crate::storage::detect_language;
use crate::text_fit::char_advances_em;

/// Height of a line of Arial in em (ascent + descent + line gap), before the percentage of line spacing.
pub const LINE_HEIGHT_EM: f64 = 1.15;

/// A character of a line as laid out: which way it reads and where it stands (inches from the left edge of the box).
#[derive(Debug, Clone, PartialEq)]
struct Placed {
    ch: char,
    rtl: bool,
    left: f64,
    right: f64,
}

/// One line of the verse as shown (a line break inside a line of the lyrics starts another).
struct VisualLine {
    chars: Vec<Placed>,
}

/// A word of the plain lyrics: its text and the stretch of its line it covers, inches from the left edge of the box.
/// `rtl_paragraph`: its box reads right to left (the word has Hebrew).
#[derive(Debug, Clone, PartialEq)]
pub struct BaseWord {
    pub text: String,
    pub rtl_paragraph: bool,
    pub left: f64,
    pub right: f64,
    /// Which of the verse's lines it is on, counted from 0
    pub line: usize,
}

/// A part of the lyrics colored while it is sung: usually one word. `rtl` is the way it fills.
#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    pub text: String,
    pub rtl_paragraph: bool,
    pub rtl: bool,
    pub left: f64,
    pub right: f64,
    pub line: usize,
    /// Song time (seconds) at which it starts being sung and at which it is done
    pub start: f64,
    pub end: f64,
}

pub struct VerseWords {
    /// Number of lines on the slide
    pub lines: usize,
    pub base: Vec<BaseWord>,
    pub parts: Vec<Part>,
}

/// The character that stands for a word's direction when its punctuation is laid out: the word's first letter or digit
/// decides (Hebrew and Arabic letters read right to left, digits as numbers, anything else left to right).
fn direction_char(word: &[char]) -> Option<char> {
    let first = word.iter().find(|c| c.is_alphanumeric())?;
    Some(match bidi_class(*first) {
        BidiClass::R | BidiClass::AL => '\u{5d0}',
        BidiClass::EN => '0',
        _ => 'a',
    })
}

/// Place the characters of one line (no line breaks in it) centered in a box `box_width` inches wide.
///
/// A word is a box of its own and PowerPoint reads each box by itself, so a mark such as the "!" in "friend!" stays
/// with its word: for the order of the line the marks of a word take the direction of the word (the bidirectional
/// algorithm alone would send a "!" at the end of a right to left line to the far left, away from its word).
fn place_line(text: &str, size_pt: f64, box_width: f64, rtl_paragraph: bool) -> Vec<Placed> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return Vec::new();
    }
    let widths: Vec<f64> = char_advances_em(text)
        .iter()
        .map(|em| em * size_pt / 72.0)
        .collect();
    let line_width: f64 = widths.iter().sum();
    let mut ordered = chars.clone();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_whitespace() {
            i += 1;
            continue;
        }
        let end = (i..chars.len())
            .find(|&k| chars[k].is_whitespace())
            .unwrap_or(chars.len());
        if let Some(key) = direction_char(&chars[i..end]) {
            for k in i..end {
                if !chars[k].is_alphanumeric() {
                    ordered[k] = key;
                }
            }
        }
        i = end;
    }
    let ordered: String = ordered.into_iter().collect();
    let info = BidiInfo::new(
        &ordered,
        Some(if rtl_paragraph {
            Level::rtl()
        } else {
            Level::ltr()
        }),
    );
    let Some(para) = info.paragraphs.first() else {
        return Vec::new();
    };
    let (levels, runs) = info.visual_runs(para, para.range.clone());
    // Byte offset of every character, to find which characters a visual run holds
    let offsets: Vec<usize> = ordered.char_indices().map(|(i, _)| i).collect();
    let mut placed: Vec<Placed> = chars
        .iter()
        .map(|&ch| Placed {
            ch,
            rtl: false,
            left: 0.0,
            right: 0.0,
        })
        .collect();
    let mut cursor = (box_width - line_width) / 2.0;
    for run in runs {
        let members: Vec<usize> = (0..chars.len())
            .filter(|&i| run.contains(&offsets[i]))
            .collect();
        let rtl = levels.get(run.start).is_some_and(|l| l.is_rtl());
        let run_width: f64 = members.iter().map(|&i| widths[i]).sum();
        let mut before = 0.0;
        for &i in &members {
            // A right-to-left run is drawn from its right end, starting with its first character
            let left = if rtl {
                cursor + run_width - before - widths[i]
            } else {
                cursor + before
            };
            placed[i].rtl = rtl;
            placed[i].left = left;
            placed[i].right = left + widths[i];
            before += widths[i];
        }
        cursor += run_width;
    }
    placed
}

fn layout(verse: &Verse, size_pt: f64, box_width: f64) -> Vec<VisualLine> {
    let mut lines = Vec::new();
    for line in verse.text_lines() {
        let rtl_paragraph = detect_language(&line) == "he";
        for segment in line.split(['\n', '\u{0b}']) {
            lines.push(VisualLine {
                chars: place_line(segment.trim(), size_pt, box_width, rtl_paragraph),
            });
        }
    }
    lines
}

/// The extent of some of a line's characters: (left, right).
fn extent(chars: &[Placed]) -> (f64, f64) {
    let left = chars.iter().map(|c| c.left).fold(f64::INFINITY, f64::min);
    let right = chars
        .iter()
        .map(|c| c.right)
        .fold(f64::NEG_INFINITY, f64::max);
    (left, right)
}

/// The plain words and the colored parts of a verse, or None if the verse has no usable word timing (the same
/// condition and steps as the video's: see `video::karaoke_steps`). A timed word is one part; a step that covers several
/// words (a line timed as a whole), or text that reads both ways (a word like "ok-שלום", a line mixing Hebrew and
/// English), is cut into parts that read one way each, which share the step's time by their letters.
pub fn plan_verse(verse: &Verse, size_pt: f64, box_width: f64) -> Option<VerseWords> {
    let steps = crate::video::karaoke_steps(verse)?;
    let lines = layout(verse, size_pt, box_width);
    // Every letter (character that is not whitespace) as (line, index in the line)
    let letters: Vec<(usize, usize)> = lines
        .iter()
        .enumerate()
        .flat_map(|(li, l)| {
            l.chars
                .iter()
                .enumerate()
                .filter(|(_, c)| !c.ch.is_whitespace())
                .map(move |(ci, _)| (li, ci))
        })
        .collect();
    let mut parts = Vec::new();
    for (start, end, before, n) in steps {
        if n == 0 {
            continue;
        }
        let slice = letters.get(before..before + n)?;
        // (from, to, rtl, has a letter or digit, line) over the step's letters; a mark that is no letter or digit
        // joins the part before it
        let mut groups: Vec<(usize, usize, bool, bool, usize)> = Vec::new();
        for (k, &(li, ci)) in slice.iter().enumerate() {
            let p = &lines[li].chars[ci];
            let alnum = p.ch.is_alphanumeric();
            match groups.last_mut() {
                Some(g) if g.4 == li && (p.rtl == g.2 || !alnum) => {
                    g.1 = k + 1;
                    g.3 |= alnum;
                }
                // Only marks so far: they take the direction of the first real letter
                Some(g) if g.4 == li && !g.3 => {
                    g.1 = k + 1;
                    g.2 = p.rtl;
                    g.3 = true;
                }
                _ => groups.push((k, k + 1, p.rtl, alnum, li)),
            }
        }
        let total = (end - start).max(0.0);
        for (from, to, rtl, _, li) in groups {
            let (first, last) = (slice[from].1, slice[to - 1].1);
            let chars = &lines[li].chars[first..=last];
            let (left, right) = extent(chars);
            let text: String = chars.iter().map(|c| c.ch).collect();
            parts.push(Part {
                rtl_paragraph: detect_language(&text) == "he",
                text,
                rtl,
                left,
                right,
                line: li,
                start: start + total * from as f64 / n as f64,
                end: start + total * to as f64 / n as f64,
            });
        }
    }
    if parts.is_empty() {
        return None;
    }
    let mut base = Vec::new();
    for (li, line) in lines.iter().enumerate() {
        let mut from = None;
        for i in 0..=line.chars.len() {
            let ink = line.chars.get(i).is_some_and(|c| !c.ch.is_whitespace());
            match (from, ink) {
                (None, true) => from = Some(i),
                (Some(a), false) => {
                    let chars = &line.chars[a..i];
                    let (left, right) = extent(chars);
                    let text: String = chars.iter().map(|c| c.ch).collect();
                    base.push(BaseWord {
                        rtl_paragraph: detect_language(&text) == "he",
                        text,
                        left,
                        right,
                        line: li,
                    });
                    from = None;
                }
                _ => {}
            }
        }
    }
    Some(VerseWords {
        lines: lines.len(),
        base,
        parts,
    })
}

/// One colored copy of a part: it shows the first `progress` (0 to 1, 1 = all) of the part, counted from the side it
/// fills from, and appears at song time `at`.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub part: usize,
    pub progress: f64,
    pub at: f64,
}

/// The copies that make the parts fill in: one every `step_seconds` of a part's time (a part timed as instant is one
/// copy showing all of it). If that would be more than `max_steps` copies in the verse the steps are made longer.
pub fn steps(parts: &[Part], step_seconds: f64, max_steps: usize) -> Vec<Step> {
    let count = |len: f64, p: &Part| -> usize {
        if p.end > p.start {
            (((p.end - p.start) / len).round() as usize).max(1)
        } else {
            1
        }
    };
    let mut len = step_seconds;
    while parts.iter().map(|p| count(len, p)).sum::<usize>() > max_steps {
        len *= 1.25;
    }
    let mut out = Vec::new();
    for (i, p) in parts.iter().enumerate() {
        let k = count(len, p);
        for j in 0..k {
            out.push(Step {
                part: i,
                progress: (j + 1) as f64 / k as f64,
                at: p.start + (p.end - p.start) * j as f64 / k as f64,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: f64 = 11.333;

    /// The letters of one placed line: (character, rtl, left)
    fn placed(text: &str) -> Vec<(char, bool, f64)> {
        let rtl = detect_language(text) == "he";
        place_line(text, 40.0, W, rtl)
            .into_iter()
            .filter(|c| !c.ch.is_whitespace())
            .map(|c| (c.ch, c.rtl, c.left))
            .collect()
    }

    fn verse(text: &str, words: &[(&str, f64, f64)]) -> Verse {
        let ws: Vec<serde_json::Value> = words
            .iter()
            .map(|(t, a, b)| serde_json::json!({"text": t, "start_time": a, "end_time": b}))
            .collect();
        Verse::from_value(serde_json::json!({
            "text": text, "start_time": words[0].1,
            "lines": [{"text": text, "start_time": words[0].1, "end_time": words.last().unwrap().2, "words": ws}]
        }))
    }

    #[test]
    fn english_reads_from_the_left_and_hebrew_from_the_right() {
        let en = placed("Hello you");
        assert!(en.iter().all(|l| !l.1) && en.windows(2).all(|w| w[0].2 < w[1].2));
        let he = placed("שלום לכם");
        assert!(he.iter().all(|l| l.1) && he.windows(2).all(|w| w[0].2 > w[1].2));
        assert!(he[0].2 > he[4].2, "the first word stands to the right");
    }

    #[test]
    fn an_english_word_in_hebrew_fills_the_other_way() {
        // Logical order: שלום, hello, עולם. In the right to left paragraph: עולם hello שלום from the left
        let line = placed("שלום hello עולם");
        let (first, mid, last) = (&line[0..4], &line[4..9], &line[9..13]);
        assert!(first.iter().chain(last).all(|l| l.1) && mid.iter().all(|l| !l.1));
        assert!(mid.windows(2).all(|w| w[0].2 < w[1].2));
        let min = |w: &[(char, bool, f64)]| w.iter().map(|l| l.2).fold(f64::INFINITY, f64::min);
        let max = |w: &[(char, bool, f64)]| w.iter().map(|l| l.2).fold(f64::NEG_INFINITY, f64::max);
        assert!(max(last) < min(mid) && max(mid) < min(first));
        // ...and as parts of a verse the three words fill: right to left, left to right, right to left
        let v = verse(
            "שלום hello עולם",
            &[("שלום", 1.0, 1.5), ("hello", 1.5, 2.0), ("עולם", 2.0, 2.5)],
        );
        let plan = plan_verse(&v, 40.0, W).unwrap();
        let dirs: Vec<bool> = plan.parts.iter().map(|p| p.rtl).collect();
        assert_eq!(dirs, vec![true, false, true]);
        // Each box reads in the direction of its own word
        let boxes: Vec<bool> = plan.parts.iter().map(|p| p.rtl_paragraph).collect();
        assert_eq!(boxes, vec![true, false, true]);
    }

    #[test]
    fn a_hebrew_word_in_english_is_in_a_right_to_left_paragraph() {
        // A line with any Hebrew is a right to left paragraph (like `paragraph_props` makes it): from the left
        // you | שלום | Hello, each English word still reading left to right
        let line = placed("Hello שלום you");
        let (hello, hebrew, you) = (&line[0..5], &line[5..9], &line[9..12]);
        assert!(hebrew.iter().all(|l| l.1) && hello.iter().chain(you).all(|l| !l.1));
        assert!(hebrew.windows(2).all(|w| w[0].2 > w[1].2));
        let min = |w: &[(char, bool, f64)]| w.iter().map(|l| l.2).fold(f64::INFINITY, f64::min);
        let max = |w: &[(char, bool, f64)]| w.iter().map(|l| l.2).fold(f64::NEG_INFINITY, f64::max);
        assert!(max(you) < min(hebrew) && max(hebrew) < min(hello));
        // Digits in Hebrew, and everything in a line with no Hebrew, read left to right
        let nums = placed("שנת 2024");
        assert!(nums[3..].iter().all(|l| !l.1) && nums[3..].windows(2).all(|w| w[0].2 < w[1].2));
    }

    #[test]
    fn words_never_overlap_and_marks_stay_with_their_word() {
        // The "!" at the end of a right to left line would go to the far left by the algorithm alone, away from "friend"
        let v = verse(
            "Hello שלום, my friend!",
            &[
                ("Hello", 1.0, 1.5),
                ("שלום,", 1.5, 2.0),
                ("my", 2.0, 2.5),
                ("friend!", 2.5, 3.0),
            ],
        );
        let plan = plan_verse(&v, 40.0, W).unwrap();
        let mut boxes: Vec<(f64, f64)> = plan.base.iter().map(|b| (b.left, b.right)).collect();
        boxes.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
        assert!(
            boxes.windows(2).all(|w| w[0].1 <= w[1].0 + 1e-9),
            "{boxes:?}"
        );
        // Right to left paragraph: Hello and שלום, from the right, then the left to right run "my friend!"
        let at = |t: &str| plan.base.iter().find(|b| b.text == t).unwrap().left;
        assert!(
            at("Hello") > at("שלום,") && at("שלום,") > at("friend!") && at("friend!") > at("my")
        );
        // "friend!" is as wide as its text: its box is not stretched over its neighbor
        let friend = plan.base.iter().find(|b| b.text == "friend!").unwrap();
        let hello = plan.base.iter().find(|b| b.text == "Hello").unwrap();
        assert!(friend.right - friend.left < 2.0 * (hello.right - hello.left));
        // Its box reads left to right, so the "!" is at its right; the Hebrew word with its comma reads from the right
        assert!(!friend.rtl_paragraph);
        assert!(
            plan.base
                .iter()
                .find(|b| b.text == "שלום,")
                .unwrap()
                .rtl_paragraph
        );
    }

    #[test]
    fn plain_words_and_parts_share_their_boxes() {
        let v = verse(
            "Listen, baby",
            &[("Listen,", 10.0, 11.0), ("baby", 11.5, 12.0)],
        );
        let plan = plan_verse(&v, 40.0, W).unwrap();
        assert_eq!(plan.lines, 1);
        let words: Vec<&str> = plan.base.iter().map(|b| b.text.as_str()).collect();
        assert_eq!(words, vec!["Listen,", "baby"]);
        // A word timed as a word has the very same text and extent as its plain word, so the two layers coincide
        for (b, p) in plan.base.iter().zip(&plan.parts) {
            assert_eq!((&b.text, b.left, b.right), (&p.text, p.left, p.right));
        }
        // Left to right: the second word stands to the right of the first, with room between them
        assert!(plan.base[0].right < plan.base[1].left);
        // The line is centered in the box
        let mid = (plan.base[0].left + plan.base[1].right) / 2.0;
        assert!((mid - W / 2.0).abs() < 1e-9);
        assert_eq!((plan.parts[0].start, plan.parts[0].end), (10.0, 11.0));
    }

    #[test]
    fn a_line_timed_as_a_whole_is_one_part_and_mixed_text_is_cut_by_direction() {
        // A line with no word timing: one step over the whole line
        let whole = Verse::from_value(serde_json::json!({
            "text": "one two three", "start_time": 1.0,
            "lines": [{"text": "one two three", "start_time": 1.0, "end_time": 4.0}]
        }));
        let plan = plan_verse(&whole, 40.0, W).unwrap();
        assert_eq!(plan.parts.len(), 1);
        assert_eq!(plan.parts[0].text, "one two three");
        assert_eq!(plan.base.len(), 3);
        // A token that mixes the directions is cut where they change, sharing the time by letters (3 of 7, 4 of 7)
        let mixed = verse("ok-שלום", &[("ok-שלום", 0.0, 7.0)]);
        let plan = plan_verse(&mixed, 40.0, W).unwrap();
        let cut: Vec<(&str, bool)> = plan
            .parts
            .iter()
            .map(|p| (p.text.as_str(), p.rtl))
            .collect();
        assert_eq!(cut, vec![("ok-", false), ("שלום", true)]);
        assert_eq!((plan.parts[0].end, plan.parts[1].start), (3.0, 3.0));
        // A mark that reads the other way stays with its word
        let bang = verse("hi שלום!", &[("hi", 0.0, 1.0), ("שלום!", 1.0, 2.0)]);
        let plan = plan_verse(&bang, 40.0, W).unwrap();
        assert_eq!(plan.parts.len(), 2);
        assert_eq!(plan.parts[1].text, "שלום!");
        // Without usable timing there is no plan
        let bare = Verse::from_value(serde_json::json!({"text": "a b", "start_time": 1.0}));
        assert!(plan_verse(&bare, 40.0, W).is_none());
    }

    #[test]
    fn lines_with_a_break_inside_are_placed_one_below_the_other() {
        let v = Verse::from_value(serde_json::json!({
            "text": "one\u{0b}three four\nlast", "start_time": 1.0,
            "lines": [
                {"text": "one\u{0b}three four", "start_time": 1.0, "end_time": 3.0},
                {"text": "last", "start_time": 3.0, "end_time": 4.0}]
        }));
        let plan = plan_verse(&v, 40.0, W).unwrap();
        assert_eq!(plan.lines, 3);
        let lines: Vec<usize> = plan.base.iter().map(|b| b.line).collect();
        assert_eq!(lines, vec![0, 1, 1, 2]);
    }

    #[test]
    fn steps_follow_the_sung_time_and_are_capped() {
        let part = |start, end| Part {
            text: "x".into(),
            rtl_paragraph: false,
            rtl: false,
            left: 0.0,
            right: 1.0,
            line: 0,
            start,
            end,
        };
        let parts = vec![part(10.0, 10.5), part(11.0, 11.0)];
        let s = steps(&parts, 0.05, 1000);
        // 0.5 s in steps of 0.05 s, then the instant word in one step showing all of it
        assert_eq!(s.len(), 10 + 1);
        assert_eq!((s[0].progress, s[0].at), (0.1, 10.0));
        assert!((s[9].progress - 1.0).abs() < 1e-12 && (s[9].at - 10.45).abs() < 1e-9);
        assert_eq!((s[10].part, s[10].progress, s[10].at), (1, 1.0, 11.0));
        assert!(s.windows(2).all(|w| w[0].at <= w[1].at));
        // Too many steps for the cap: the steps get longer until they fit, every part keeping at least one
        let long = vec![part(0.0, 30.0), part(31.0, 61.0)];
        let n = steps(&long, 0.05, 1000).len();
        assert!((900..=1000).contains(&n), "{n} steps");
    }
}
