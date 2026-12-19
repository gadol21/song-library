//! Shared Step-Up Scrolling Window timeline used by both MP4 video export (`video.rs`) and PowerPoint export (`pptx.rs`).
//!
//! Keeps one authoritative line-flattening and step-transition schedule so the Live Stage (`scroll-lyrics.ts`),
//! MP4 video, and PowerPoint slide-up animations stay tightly aligned and guarantee that every line lands at its
//! stationary focus row before its first word begins highlighting.

use crate::song::Verse;

/// How long before line 0 starts the scrolling window appears, at most (matches `video::SLIDE_LEAD_SECONDS`).
pub const STEP_LEAD_SECONDS: f64 = 3.0;
/// Brief pause after a line finishes singing before the window shifts up by one row.
pub const STEP_AFTER_END: f64 = 0.12;
/// Target duration of the smooth vertical step-up glide between consecutive lines.
pub const STEP_SLIDE_DUR: f64 = 0.36;
/// Minimum smooth glide duration before clamping to an instant step on tightly-packed lines.
pub const STEP_MIN_DUR: f64 = 0.14;
/// Minimum silence gap between line `i` end and line `i+1` start to show an instrumental break indicator.
pub const BREAK_MIN_GAP: f64 = 2.5;

/// One timed word (or whole line when only line timing exists) located inside its line's UTF-8 text.
#[derive(Debug, Clone, PartialEq)]
pub struct ScrollSpan {
    pub byte_start: usize,
    pub byte_end: usize,
    pub start: f64,
    pub end: f64,
}

/// One flat line in a song's step-up scrolling timeline.
#[derive(Debug, Clone, PartialEq)]
pub struct ScrollLine {
    /// Global 0-based index across the song.
    pub index: usize,
    /// 0-based index of the verse this line belongs to (among the song's timed verses).
    pub verse_index: usize,
    /// Total number of timed verses in the song (for header progress display).
    pub verse_total: usize,
    /// Trimmed text of the line.
    pub text: String,
    /// Timed word spans (empty for fallback untimed-word verses whose lines are shown plainly).
    pub spans: Vec<ScrollSpan>,
    /// Start timestamp (seconds) of this line's first word (or estimated start).
    pub start: f64,
    /// End timestamp (seconds) of this line's last word (or estimated end).
    pub end: f64,
}

/// One vertical step-up transition from line `from_index` to `from_index + 1`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollStep {
    pub from_index: usize,
    pub slide_start: f64,
    pub slide_dur: f64,
}

impl ScrollStep {
    pub fn slide_end(&self) -> f64 {
        self.slide_start + self.slide_dur
    }
}

/// Complete step-up scrolling schedule for a song.
#[derive(Debug, Clone, PartialEq)]
pub struct ScrollPlan {
    pub lines: Vec<ScrollLine>,
    /// One entry per adjacent pair `(i, i + 1)` — always `lines.len().saturating_sub(1)`.
    pub steps: Vec<ScrollStep>,
    /// Song time (seconds) when the scrolling window first appears (up to `STEP_LEAD_SECONDS` before line 0).
    pub window_appears: f64,
}

/// Cubic ease-in-out on `[0, 1]`, matching PowerPoint's 50% accel / 50% decel motion paths and the UI preview.
pub fn ease_in_out_cubic(x: f64) -> f64 {
    let u = x.clamp(0.0, 1.0);
    if u < 0.5 {
        4.0 * u * u * u
    } else {
        1.0 - (-2.0 * u + 2.0).powi(3) / 2.0
    }
}

impl ScrollPlan {
    /// Continuous vertical step position at time `t` (seconds):
    /// returns `(position, active_step_index, in_transition)` where `position == k` means line `k` is
    /// stationary at the focus row (lane 0), and `k < position < k + 1` means the window is gliding up.
    pub fn position_at(&self, t: f64) -> (f64, usize, bool) {
        if self.steps.is_empty() {
            return (0.0, 0, false);
        }
        // Binary search for the first step whose slide_start > t
        let next_idx = self.steps.partition_point(|s| s.slide_start <= t);
        if next_idx == 0 {
            return (0.0, 0, false);
        }
        let s = &self.steps[next_idx - 1];
        if s.slide_dur > 1e-6 && t < s.slide_end() {
            let u = (t - s.slide_start) / s.slide_dur;
            let pos = s.from_index as f64 + ease_in_out_cubic(u);
            (pos, s.from_index, true)
        } else {
            let target = s.from_index + 1;
            (target as f64, target, false)
        }
    }

    /// Which verse index is active at step `step_index`.
    pub fn verse_at_step(&self, step_index: usize) -> usize {
        self.lines
            .get(step_index.min(self.lines.len().saturating_sub(1)))
            .map_or(0, |l| l.verse_index)
    }
}

/// Extract per-line timed word spans for one verse, or None if the verse has no usable line timing matching its text.
pub fn verse_timed_spans(verse: &Verse) -> Option<Vec<(String, Vec<ScrollSpan>)>> {
    let timed = verse.lines.as_ref()?;
    let shown = verse.text_lines();
    if timed.len() != shown.len() || timed.is_empty() {
        return None;
    }
    let same = |a: &str, b: &str| a.split_whitespace().eq(b.split_whitespace());
    let mut out = Vec::with_capacity(shown.len());
    let mut prev_start = f64::NEG_INFINITY;
    for (line, text) in timed.iter().zip(shown) {
        if !same(line.text.as_deref()?, &text) {
            return None;
        }
        let words = line.words.as_ref().filter(|w| !w.is_empty());
        let words_match = words.is_some_and(|w| {
            w.iter()
                .filter_map(|x| x.text.as_deref())
                .flat_map(str::chars)
                .filter(|c| !c.is_whitespace())
                .eq(text.chars().filter(|c| !c.is_whitespace()))
        });
        let mut spans = Vec::new();
        if let (Some(words), true) = (words, words_match) {
            let mut chars = text.char_indices().filter(|&(_, c)| !c.is_whitespace());
            for w in words {
                let n = w
                    .text
                    .as_deref()?
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .count();
                if n == 0 {
                    continue;
                }
                let (byte_start, first_ch) = chars.next()?;
                let mut byte_end = byte_start + first_ch.len_utf8();
                for _ in 1..n {
                    let (idx, ch) = chars.next()?;
                    byte_end = idx + ch.len_utf8();
                }
                let start = w.start_time?;
                if start < prev_start {
                    return None;
                }
                prev_start = start;
                let end = w.end_time.unwrap_or(start).max(start);
                spans.push(ScrollSpan {
                    byte_start,
                    byte_end,
                    start,
                    end,
                });
            }
        } else {
            let start = line.start_time?;
            if start < prev_start {
                return None;
            }
            prev_start = start;
            let end = line.end_time.unwrap_or(start).max(start);
            spans.push(ScrollSpan {
                byte_start: 0,
                byte_end: text.len(),
                start,
                end,
            });
        }
        if spans.is_empty() {
            return None;
        }
        out.push((text, spans));
    }
    Some(out)
}

/// Build the Step-Up Scrolling Window plan for a song's verses (already filtered or unfiltered).
///
/// Returns `None` if the song has no timed verses with usable per-line/word timing (callers then gracefully fall back
/// to verse-by-verse display). If a song has line timing on most verses and one edited verse without matching `lines`,
/// that verse's lines are distributed evenly across its `[start_time, end_time]` as plain text so scrolling stays intact.
pub fn build_scroll_plan(verses: &[Verse]) -> Option<ScrollPlan> {
    let mut timed: Vec<&Verse> = verses.iter().filter(|v| v.is_timed()).collect();
    if timed.is_empty() {
        return None;
    }
    timed.sort_by(|a, b| {
        a.start()
            .partial_cmp(&b.start())
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let verse_total = timed.len();
    let mut any_real_line_timing = false;
    let mut lines: Vec<ScrollLine> = Vec::new();
    let mut prev_start = 0.0_f64;

    for (vi, v) in timed.iter().enumerate() {
        if let Some(v_lines) = verse_timed_spans(v) {
            any_real_line_timing = true;
            for (text, mut spans) in v_lines {
                // Clamp timestamps non-negative and monotonically non-decreasing across verses
                for sp in &mut spans {
                    sp.start = sp.start.max(prev_start);
                    sp.end = sp.end.max(sp.start);
                }
                let start = spans[0].start;
                let end = spans.last().map_or(start, |s| s.end).max(start);
                prev_start = start;
                let index = lines.len();
                lines.push(ScrollLine {
                    index,
                    verse_index: vi,
                    verse_total,
                    text,
                    spans,
                    start,
                    end,
                });
            }
        } else {
            let text_lines = v.text_lines();
            if text_lines.is_empty() {
                continue;
            }
            let v_start = v.start().max(prev_start);
            let fallback_end = timed
                .get(vi + 1)
                .map(|next| (next.start() - 0.2).max(v_start + 1.0))
                .unwrap_or(v_start + 5.0);
            let v_end = v
                .end()
                .filter(|&e| e > v_start)
                .unwrap_or(fallback_end)
                .max(v_start + 0.5);
            let slice = (v_end - v_start) / text_lines.len() as f64;
            for (li, text) in text_lines.into_iter().enumerate() {
                let start = (v_start + li as f64 * slice).max(prev_start);
                let end = (v_start + (li + 1) as f64 * slice).max(start);
                prev_start = start;
                let index = lines.len();
                lines.push(ScrollLine {
                    index,
                    verse_index: vi,
                    verse_total,
                    text,
                    spans: Vec::new(),
                    start,
                    end,
                });
            }
        }
    }

    if !any_real_line_timing || lines.is_empty() {
        return None;
    }

    // Compute non-overlapping step-up transitions guaranteeing every line lands before its first word starts.
    // Note: `word_timing.rs` and `words.ts` set each intra-verse word's `end_time` to the next word's `start_time`,
    // so `cur.end == next.start` on almost every intra-verse line break even when the singer pauses between lines.
    // When the explicit gap is too narrow for a smooth glide, carve the glide window out of the tail of
    // `[last_word.start, next.start]` while keeping enough time for the last word to finish highlighting first.
    const STEP_LAND_BUFFER: f64 = 0.04;
    const STEP_MIN_WORD_FRAC: f64 = 0.40;
    const STEP_MIN_WORD_CAP: f64 = 0.30;
    const STEP_MIN_ANIM_DUR: f64 = 0.08;

    let mut steps = Vec::with_capacity(lines.len().saturating_sub(1));
    let mut prev_slide_end = 0.0_f64;
    for i in 0..lines.len().saturating_sub(1) {
        let cur_end = lines[i].end;
        let next_start = lines[i + 1].start;
        let explicit_gap = (next_start - cur_end).max(0.0);

        let (slide_start, slide_dur) = if explicit_gap >= STEP_MIN_DUR + STEP_LAND_BUFFER {
            let extra = (explicit_gap - STEP_SLIDE_DUR - STEP_LAND_BUFFER).max(0.0);
            let start = (cur_end + STEP_AFTER_END.min(extra)).max(prev_slide_end);
            let avail = (next_start - start - STEP_LAND_BUFFER).max(0.0);
            (start, STEP_SLIDE_DUR.min(avail))
        } else {
            let last_word_start = lines[i]
                .spans
                .last()
                .map_or(lines[i].start, |s| s.start)
                .max(prev_slide_end);
            let tail_span = (next_start - last_word_start).max(0.0);
            let land_buf = STEP_LAND_BUFFER.min(tail_span * 0.12);
            let keep_word = (tail_span * STEP_MIN_WORD_FRAC).min(STEP_MIN_WORD_CAP);
            let latest_start = (next_start - land_buf).max(prev_slide_end);
            let desired_start = (next_start - land_buf - STEP_SLIDE_DUR)
                .max(last_word_start + keep_word)
                .min(latest_start)
                .max(prev_slide_end);
            let avail = (next_start - desired_start - land_buf).max(0.0);
            if avail >= STEP_MIN_ANIM_DUR {
                (desired_start, STEP_SLIDE_DUR.min(avail))
            } else {
                (cur_end.min(next_start).max(prev_slide_end), 0.0)
            }
        };

        // Clamp the last word's highlight end so it reaches 100% right as the line starts gliding upward.
        if slide_dur > 0.0 {
            if let Some(last_span) = lines[i].spans.last_mut() {
                if last_span.end > slide_start {
                    last_span.end = slide_start.max(last_span.start);
                }
            }
            if lines[i].end > slide_start {
                lines[i].end = slide_start.max(lines[i].start);
            }
        }

        prev_slide_end = slide_start + slide_dur;
        steps.push(ScrollStep {
            from_index: i,
            slide_start,
            slide_dur,
        });
    }

    let window_appears = (lines[0].start - STEP_LEAD_SECONDS).max(0.0);
    Some(ScrollPlan {
        lines,
        steps,
        window_appears,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    type TestLine<'a> = (&'a str, Vec<(&'a str, f64, f64)>);

    fn make_verse(start: f64, lines: Vec<TestLine<'_>>) -> Verse {
        let text = lines.iter().map(|(t, _)| *t).collect::<Vec<_>>().join("\n");
        let end = lines
            .last()
            .and_then(|(_, ws)| ws.last())
            .map(|(_, _, e)| *e)
            .unwrap_or(start + 2.0);
        let json_lines: Vec<_> = lines
            .into_iter()
            .map(|(t, ws)| {
                let ls = ws.first().map(|w| w.1).unwrap_or(start);
                let le = ws.last().map(|w| w.2).unwrap_or(end);
                json!({
                    "text": t,
                    "start_time": ls,
                    "end_time": le,
                    "words": ws.into_iter().map(|(wt, s, e)| json!({"text": wt, "start_time": s, "end_time": e})).collect::<Vec<_>>()
                })
            })
            .collect();
        Verse::from_value(json!({
            "text": text,
            "start_time": start,
            "end_time": end,
            "lines": json_lines,
        }))
    }

    #[test]
    fn returns_none_when_no_verse_has_line_timing() {
        let v = Verse::from_value(
            json!({"text": "Line 1\nLine 2", "start_time": 1.0, "end_time": 5.0}),
        );
        assert!(build_scroll_plan(&[v]).is_none());
    }

    #[test]
    fn steps_never_overlap_and_land_before_next_line_starts() {
        let v1 = make_verse(
            4.0,
            vec![
                (
                    "Hello world",
                    vec![("Hello", 4.0, 4.6), ("world", 4.7, 5.2)],
                ),
                // Rapid back-to-back line with tiny 0.05s gap
                ("Next fast", vec![("Next", 5.25, 5.6), ("fast", 5.65, 6.0)]),
                // Normal 0.6s gap
                ("Third line", vec![("Third", 6.6, 7.1), ("line", 7.15, 7.8)]),
            ],
        );
        let plan = build_scroll_plan(&[v1]).expect("plan");
        assert_eq!(plan.lines.len(), 3);
        assert_eq!(plan.steps.len(), 2);
        assert!((plan.window_appears - 1.0).abs() < 1e-6);

        for (idx, step) in plan.steps.iter().enumerate() {
            let next_start = plan.lines[idx + 1].start;
            assert!(
                step.slide_end() <= next_start + 1e-6,
                "step {} landed after next line started: {} > {}",
                idx,
                step.slide_end(),
                next_start
            );
            if idx > 0 {
                assert!(
                    step.slide_start >= plan.steps[idx - 1].slide_end() - 1e-6,
                    "steps {} and {} overlapped",
                    idx - 1,
                    idx
                );
            }
        }
        // Step 1 (0.6s gap) should be a full 0.36s smooth glide
        assert!((plan.steps[1].slide_dur - STEP_SLIDE_DUR).abs() < 1e-6);
    }

    #[test]
    fn position_at_tracks_stationary_and_eased_transitions() {
        let v = make_verse(
            2.0,
            vec![
                ("One", vec![("One", 2.0, 3.0)]),
                ("Two", vec![("Two", 4.0, 5.0)]),
            ],
        );
        let plan = build_scroll_plan(&[v]).expect("plan");
        assert_eq!(plan.position_at(0.0), (0.0, 0, false));
        assert_eq!(plan.position_at(2.5), (0.0, 0, false));
        let mid = plan.steps[0].slide_start + plan.steps[0].slide_dur * 0.5;
        let (pos, active, moving) = plan.position_at(mid);
        assert!(moving);
        assert_eq!(active, 0);
        assert!((pos - 0.5).abs() < 1e-6);
        assert_eq!(plan.position_at(4.0), (1.0, 1, false));
    }

    #[test]
    fn contiguous_intra_verse_lines_still_glide_smoothly() {
        // Mirrors real `word_timing.rs` output where each word's `end_time` equals the next word's `start_time`,
        // so `line[i].end == line[i+1].start` (zero explicit gap).
        let v = make_verse(
            4.0,
            vec![
                ("First line", vec![("First", 4.0, 4.6), ("line", 4.6, 5.8)]),
                (
                    "Second line",
                    vec![("Second", 5.8, 6.2), ("line", 6.2, 6.8)],
                ),
                ("Third line", vec![("Third", 6.8, 7.2), ("line", 7.2, 8.0)]),
            ],
        );
        let plan = build_scroll_plan(&[v]).expect("plan");
        // Line 0 -> 1 has 1.2s tail span -> full 0.36s smooth glide
        assert!((plan.steps[0].slide_dur - STEP_SLIDE_DUR).abs() < 1e-6);
        assert!(plan.steps[0].slide_end() < 5.8);
        assert!(plan.lines[0].spans[1].end <= plan.steps[0].slide_start + 1e-6);
        assert!(plan.lines[0].spans[1].end > plan.lines[0].spans[1].start);
        // Line 1 -> 2 has 0.6s tail span -> smooth glide > 0.25s
        assert!(plan.steps[1].slide_dur >= 0.25);
        assert!(plan.steps[1].slide_end() < 6.8);
        assert!(plan.lines[1].spans[1].end <= plan.steps[1].slide_start + 1e-6);
    }
}
