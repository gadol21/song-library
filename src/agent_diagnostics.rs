//! Deterministic Layer 1 diagnostics and pure lyrics/timing helpers for the AI song preparation agent.
//!
//! Evaluates the output of `auto_timing` + audio metadata without any network or LLM calls, surfacing:
//! - blocking errors that prevent finishing (untimed or out-of-order verses, broken karaoke/singer sync)
//! - advisory issues for the Gemini agent to inspect or repair (high FA loss, omitted repeats, Scribe-better verses,
//!   long non-musical leading/trailing gaps, suspicious audio lengths, minified ellipsis verses).

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

/// Below this onset sync agreement in two-versions mode, karaoke and singer do not match reliably.
pub const MIN_SYNC_AGREEMENT: f64 = 0.50;
/// Below this agreement, onset sync has no credible lock and Layer 1 must not trust projected offsets.
pub const BROKEN_SYNC_AGREEMENT: f64 = crate::auto_timing::BROKEN_SYNC_AGREEMENT;
/// Leading silence/skit threshold before first sung word (seconds AND share of song duration).
pub const LONG_LEADING_GAP_SECONDS: f64 = 30.0;
pub const LONG_LEADING_GAP_SHARE: f64 = 0.15;
/// Trailing silence/outro threshold after last sung word (seconds).
pub const LONG_TRAILING_GAP_SECONDS: f64 = 25.0;
/// Suspicious audio length bounds (seconds).
pub const MIN_AUDIO_DURATION_SECONDS: f64 = 45.0;
pub const MAX_AUDIO_DURATION_SECONDS: f64 = 540.0;
/// Maximum allowed duration difference between karaoke and singer when no automatic clip matched them.
pub const MAX_UNCLIPPED_DURATION_DIFF_SECONDS: f64 = 25.0;
/// Minimum FA per-verse properly-timed word share below which a `partial` verse is weak enough to
/// recommend Scribe as a candidate replacement in `scribe_better_verses_1based`.
const SCRIBE_BETTER_MAX_FA_WORD_SHARE: f64 = 0.75;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VerseRangeSummary {
    /// 1-based verse number
    pub verse: usize,
    pub start: Option<f64>,
    pub end: Option<f64>,
    pub fa_status: Option<String>,
    pub fa_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fa_properly_timed: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fa_total_words: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scribe_matched_words: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scribe_collapsed_words: Option<usize>,
    pub first_line: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TimingDiagnostics {
    /// True when neither blocking nor advisory issues were found.
    pub clean: bool,
    /// Blocking errors that forbid calling `finish` (must be fixed or escalated).
    pub blocking_issues: Vec<String>,
    /// Advisory issues the Gemini agent should investigate and repair if real.
    pub advisory_issues: Vec<String>,
    pub sync_agreement: Option<f64>,
    pub offset_seconds: f64,
    #[serde(default)]
    pub manual_offset_override: bool,
    #[serde(default)]
    pub raw_sync_offset_seconds: Option<f64>,
    #[serde(default = "default_true")]
    pub verse_ranges_projected: bool,
    pub timing_source: String,
    pub fa_accepted: Option<bool>,
    pub fa_level: Option<String>,
    pub fa_overall_loss: Option<f64>,
    pub fa_properly_timed_share: Option<f64>,
    pub fa_health_mismatch: bool,
    /// 1-based verse indices flagged by FA health or FA verse quality.
    pub flagged_verses: Vec<usize>,
    /// 1-based verse indices with no `start_time`.
    pub untimed_verses: Vec<usize>,
    /// 1-based verse indices whose `start_time` is earlier than the previous timed verse.
    pub out_of_order_verses: Vec<usize>,
    /// 1-based verse indices where FA failed/struggled (untimed, unfitted, or <75% words timed)
    /// while Scribe produced viable, non-collapsed timings.
    pub scribe_better_verses: Vec<usize>,
    pub suggested_repeats_count: usize,
    pub suggested_repeats_messages: Vec<String>,
    pub leading_gap_seconds: Option<f64>,
    pub trailing_gap_seconds: Option<f64>,
    pub singer_duration_seconds: Option<f64>,
    pub karaoke_duration_seconds: Option<f64>,
    pub verse_ranges: Vec<VerseRangeSummary>,
}

fn default_true() -> bool {
    true
}

impl TimingDiagnostics {
    pub fn has_blocking_issues(&self) -> bool {
        !self.blocking_issues.is_empty()
    }

    /// Compact structured JSON representation included in Gemini QA / repair prompts.
    pub fn to_prompt_json(&self) -> Value {
        json!({
            "layer1_clean": self.clean,
            "blocking_issues": self.blocking_issues,
            "advisory_issues": self.advisory_issues,
            "sync_agreement": self.sync_agreement,
            "offset_seconds": self.offset_seconds,
            "manual_offset_override": self.manual_offset_override,
            "raw_sync_offset_seconds": self.raw_sync_offset_seconds,
            "verse_ranges_projected_to_karaoke": self.verse_ranges_projected,
            "timing_source": self.timing_source,
            "fa_accepted": self.fa_accepted,
            "fa_level": self.fa_level,
            "fa_overall_loss": self.fa_overall_loss,
            "fa_properly_timed_share": self.fa_properly_timed_share,
            "fa_health_mismatch": self.fa_health_mismatch,
            "flagged_verses_1based": self.flagged_verses,
            "untimed_verses_1based": self.untimed_verses,
            "out_of_order_verses_1based": self.out_of_order_verses,
            "scribe_better_verses_1based": self.scribe_better_verses,
            "suggested_repeats_count": self.suggested_repeats_count,
            "suggested_repeats_messages": self.suggested_repeats_messages,
            "leading_gap_seconds": self.leading_gap_seconds,
            "trailing_gap_seconds": self.trailing_gap_seconds,
            "singer_duration_seconds": self.singer_duration_seconds,
            "karaoke_duration_seconds": self.karaoke_duration_seconds,
            "verse_ranges": self.verse_ranges,
        })
    }
}

/// Evaluate deterministic Layer 1 timing diagnostics from an `auto_timing` response and audio durations.
pub fn evaluate_timing(
    verses: &[String],
    timing_out: &Map<String, Value>,
    singer_duration_sec: Option<f64>,
    karaoke_duration_sec: Option<f64>,
    two_versions: bool,
) -> TimingDiagnostics {
    let mut blocking = Vec::new();
    let mut advisory = Vec::new();

    if verses.is_empty() {
        blocking.push("אין מילים לשיר".to_string());
    }

    let offset_seconds = timing_out
        .get("offset_seconds")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);

    let manual_offset_override = timing_out
        .get("manual_offset_override")
        .and_then(Value::as_bool)
        .or_else(|| {
            timing_out
                .get("transcript")
                .and_then(|t| t.get("manual_offset_override"))
                .and_then(Value::as_bool)
        })
        .unwrap_or(false);

    let raw_sync_offset_seconds = timing_out
        .get("raw_sync_offset_seconds")
        .and_then(Value::as_f64)
        .or_else(|| {
            timing_out
                .get("transcript")
                .and_then(|t| t.get("raw_sync_offset_seconds"))
                .and_then(Value::as_f64)
        })
        .filter(|v| v.is_finite());

    let sync_agreement = timing_out
        .get("transcript")
        .and_then(|t| t.get("sync_agreement"))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite());

    let singer_clipped = timing_out
        .get("transcript")
        .and_then(|t| t.get("singer_clip"))
        .is_some_and(|v| !v.is_null());

    let sync_broken = two_versions
        && !manual_offset_override
        && sync_agreement.is_some_and(|a| a < BROKEN_SYNC_AGREEMENT);
    let broken_large_offset = sync_broken && offset_seconds.abs() > 2.0;

    if two_versions {
        if manual_offset_override {
            advisory.push(format!(
                "היסט השמע נקבע ידנית ({:+.2} שניות) — מומלץ לאמת סנכרון בסטודיו",
                offset_seconds
            ));
        } else if let Some(agree) = sync_agreement {
            if agree < MIN_SYNC_AGREEMENT {
                blocking.push(format!(
                    "התאמת השמע בין הקריוקי לזמר נמוכה מדי ({:.0}%, נדרש לפחות {:.0}%)",
                    agree * 100.0,
                    MIN_SYNC_AGREEMENT * 100.0
                ));
            }
        }
        if let (Some(k_dur), Some(s_dur)) = (karaoke_duration_sec, singer_duration_sec) {
            if !singer_clipped && (k_dur - s_dur).abs() > MAX_UNCLIPPED_DURATION_DIFF_SECONDS {
                advisory.push(format!(
                    "פער משמעותי באורך בין הקריוקי ({:.0} שניות) לזמר ({:.0} שניות)",
                    k_dur, s_dur
                ));
            }
        }
    }

    let primary_dur = if two_versions {
        karaoke_duration_sec.or(singer_duration_sec)
    } else {
        singer_duration_sec
    };
    if let Some(dur) = primary_dur.filter(|d| d.is_finite() && *d > 0.0) {
        if dur < MIN_AUDIO_DURATION_SECONDS {
            advisory.push(format!("השמע קצר באופן חשוד ({:.0} שניות)", dur));
        } else if dur > MAX_AUDIO_DURATION_SECONDS {
            advisory.push(format!("השמע ארוך באופן חשוד ({:.0} שניות)", dur));
        }
    }

    let timing_source = timing_out
        .get("timing_source")
        .and_then(Value::as_str)
        .unwrap_or("scribe")
        .to_string();

    let timings = timing_out
        .get("timings")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let fa_quality = timing_out.get("forced_alignment_quality");
    let fa_accepted = fa_quality
        .and_then(|q| q.get("accepted"))
        .and_then(Value::as_bool);
    let fa_level = fa_quality
        .and_then(|q| q.get("level"))
        .and_then(Value::as_str)
        .map(String::from);
    let fa_verses = fa_quality
        .and_then(|q| q.get("verses"))
        .and_then(Value::as_array);

    let fa_health = timing_out.get("fa_health");
    let fa_health_mismatch = fa_health
        .and_then(|h| h.get("mismatch_detected"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let fa_overall_loss = fa_health
        .and_then(|h| h.get("overall_loss"))
        .and_then(Value::as_f64)
        .or_else(|| {
            fa_quality
                .and_then(|q| q.get("loss"))
                .and_then(Value::as_f64)
        });
    let fa_properly_timed_share = fa_health
        .and_then(|h| h.get("properly_timed_share"))
        .and_then(Value::as_f64)
        .or_else(|| {
            let ok = fa_quality?.get("properly_timed")?.as_f64()?;
            let total = fa_quality?.get("total_words")?.as_f64()?;
            (total > 0.0).then_some(ok / total)
        });

    let scribe_timings = timing_out
        .get("timing_versions")
        .and_then(|tv| tv.get("scribe"))
        .and_then(|s| s.get("timings"))
        .and_then(Value::as_array);

    let mut untimed_verses = Vec::new();
    let mut out_of_order_verses = Vec::new();
    let mut flagged_verses = Vec::new();
    let mut scribe_better_verses = Vec::new();
    let mut verse_ranges = Vec::with_capacity(verses.len());

    let mut prev_start = f64::NEG_INFINITY;
    let mut first_start: Option<f64> = None;
    let mut last_end: Option<f64> = None;
    let mut max_end_seen: f64 = 0.0;
    let mut zero_clamped_verses: usize = 0;
    let mut zero_start_verses: usize = 0;

    for (i, text) in verses.iter().enumerate() {
        let num = i + 1;
        let t = timings.get(i);
        let start = t
            .and_then(|x| x.get("start_time"))
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite());
        let end = t
            .and_then(|x| x.get("end_time"))
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite());

        if let Some(s) = start {
            if !broken_large_offset {
                if first_start.is_none() {
                    first_start = Some(s);
                }
                if s < prev_start {
                    out_of_order_verses.push(num);
                }
                prev_start = s;
                let e = end.unwrap_or(s);
                last_end = Some(last_end.map_or(e, |cur| cur.max(e)));
                max_end_seen = max_end_seen.max(e);
                if s <= 0.01 {
                    zero_start_verses += 1;
                    if e <= 0.05 {
                        zero_clamped_verses += 1;
                    }
                }
            }
        } else {
            untimed_verses.push(num);
        }

        let fa_v = fa_verses.and_then(|arr| arr.get(i));
        let fa_status = fa_v
            .and_then(|v| v.get("status"))
            .and_then(Value::as_str)
            .map(String::from);
        let fa_reason = fa_v
            .and_then(|v| v.get("reason"))
            .and_then(Value::as_str)
            .filter(|r| *r != "ok")
            .map(String::from);
        let fa_properly_timed = fa_v
            .and_then(|v| v.get("properly_timed"))
            .and_then(Value::as_u64)
            .map(|n| n as usize);
        let fa_total_words = fa_v
            .and_then(|v| v.get("total_words"))
            .and_then(Value::as_u64)
            .map(|n| n as usize);
        let scribe_word_stats = fa_v.and_then(verse_scribe_word_stats);

        let is_non_good = fa_status.as_deref().is_some_and(|st| st != "good");
        if is_non_good {
            flagged_verses.push(num);
            let scribe_has_timing = scribe_timings
                .and_then(|arr| arr.get(i))
                .and_then(|st| st.get("start_time"))
                .and_then(Value::as_f64)
                .is_some_and(f64::is_finite);
            let fa_word_share = match (fa_properly_timed, fa_total_words) {
                (Some(ok), Some(total)) if total > 0 => Some(ok as f64 / total as f64),
                _ => None,
            };
            let fa_struggled = start.is_none()
                || fa_status.as_deref() == Some("unfitted")
                || fa_word_share.is_some_and(|share| share < SCRIBE_BETTER_MAX_FA_WORD_SHARE);
            let scribe_viable = match (scribe_word_stats, fa_total_words) {
                (Some((sc_matched, sc_collapsed)), Some(total)) if total > 0 => {
                    let sc_clean = sc_matched.saturating_sub(sc_collapsed);
                    let fa_ok = fa_properly_timed.unwrap_or(0);
                    sc_clean > fa_ok
                        || (sc_clean * 2 >= total && sc_collapsed * 4 <= sc_matched.max(1))
                }
                _ => true,
            };
            if scribe_has_timing && fa_struggled && scribe_viable {
                scribe_better_verses.push(num);
            }
        }

        let first_line = text
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .trim()
            .chars()
            .take(60)
            .collect();
        verse_ranges.push(VerseRangeSummary {
            verse: num,
            start: if broken_large_offset { None } else { start },
            end: if broken_large_offset { None } else { end },
            fa_status,
            fa_reason,
            fa_properly_timed: is_non_good.then_some(fa_properly_timed).flatten(),
            fa_total_words: is_non_good.then_some(fa_total_words).flatten(),
            scribe_matched_words: is_non_good
                .then_some(scribe_word_stats.map(|(m, _)| m))
                .flatten(),
            scribe_collapsed_words: is_non_good
                .then_some(scribe_word_stats.map(|(_, c)| c))
                .flatten(),
            first_line,
        });
    }

    // Merge flagged_verses from fa_health (0-based in fa_health -> 1-based here)
    if let Some(arr) = fa_health
        .and_then(|h| h.get("flagged_verses"))
        .and_then(Value::as_array)
    {
        for idx in arr.iter().filter_map(Value::as_u64) {
            let num = idx as usize + 1;
            if num <= verses.len() && !flagged_verses.contains(&num) {
                flagged_verses.push(num);
            }
        }
        flagged_verses.sort_unstable();
    }

    if !untimed_verses.is_empty() {
        blocking.push(format!("בתים ללא תזמון: {}", join_nums(&untimed_verses)));
    }
    if !out_of_order_verses.is_empty() {
        blocking.push(format!(
            "בתים שאינם בסדר כרונולוגי: {}",
            join_nums(&out_of_order_verses)
        ));
    }

    // Bounds & clamping sanity checks on projected karaoke timings (catches both bad cached offsets and bad manual offsets)
    if two_versions && !broken_large_offset {
        if let Some(k_dur) = karaoke_duration_sec.filter(|d| d.is_finite() && *d > 0.0) {
            if max_end_seen > k_dur + 3.0 {
                blocking.push(format!(
                    "תזמון הבתים חורג מאורך הקריוקי (עד {:.1} שניות לעומת {:.1} שניות)",
                    max_end_seen, k_dur
                ));
            }
        }
        if zero_clamped_verses > 0 || (offset_seconds < -5.0 && zero_start_verses >= 2) {
            blocking.push(format!(
                "היסט שלילי גדול ({:.1} שניות) דחס בתים להתחלת השיר (0.0s)",
                offset_seconds
            ));
        }
    }

    if fa_health_mismatch {
        advisory.push(if flagged_verses.is_empty() {
            "ההתאמה הישירה (Forced Alignment) זיהתה אי-התאמה אפשרית בין המילים להקלטה".into()
        } else {
            format!(
                "ההתאמה הישירה זיהתה בעיות בבתים: {}",
                join_nums(&flagged_verses)
            )
        });
    } else if fa_accepted == Some(false) {
        advisory.push("ההתאמה הישירה לא עברה את סף האיכות (נעשה שימוש בתמלול Scribe)".into());
    }

    let suggested_repeats = timing_out
        .get("suggested_repeats")
        .and_then(Value::as_array);
    let suggested_repeats_count = suggested_repeats.map_or(0, Vec::len);
    let suggested_repeats_messages: Vec<String> = suggested_repeats
        .map(|arr| {
            arr.iter()
                .filter_map(|r| r.get("message").and_then(Value::as_str).map(String::from))
                .collect()
        })
        .unwrap_or_default();
    if suggested_repeats_count > 0 {
        advisory.push(format!(
            "זוהו {} חזרות/המשכים שנשמעים בהקלטה ואינם כתובים במילים",
            suggested_repeats_count
        ));
    }

    let leading_gap_seconds = if broken_large_offset {
        None
    } else {
        first_start.map(|s| (s * 10.0).round() / 10.0)
    };
    if let (Some(lead), Some(dur)) = (leading_gap_seconds, primary_dur.filter(|d| *d > 0.0)) {
        if lead > LONG_LEADING_GAP_SECONDS && (lead / dur) > LONG_LEADING_GAP_SHARE {
            advisory.push(format!(
                "השירה מתחילה רק ב-{:.1} שניות (ייתכן שיש הקדמה/דיבור בקליפ שכדאי לחתוך)",
                lead
            ));
        }
    }

    let trailing_gap_seconds = if broken_large_offset {
        None
    } else {
        match (primary_dur.filter(|d| *d > 0.0), last_end) {
            (Some(dur), Some(end)) if dur > end => Some(((dur - end) * 10.0).round() / 10.0),
            _ => None,
        }
    };
    if let Some(trail) = trailing_gap_seconds {
        if trail > LONG_TRAILING_GAP_SECONDS {
            advisory.push(format!(
                "נותרו {:.1} שניות בסוף השמע אחרי הבית האחרון (ייתכן שיש סיום שקט או קרדיטים שכדאי לחתוך)",
                trail
            ));
        }
    }

    let clean = blocking.is_empty() && advisory.is_empty();

    TimingDiagnostics {
        clean,
        blocking_issues: blocking,
        advisory_issues: advisory,
        sync_agreement,
        offset_seconds,
        manual_offset_override,
        raw_sync_offset_seconds,
        verse_ranges_projected: !sync_broken,
        timing_source,
        fa_accepted,
        fa_level,
        fa_overall_loss,
        fa_properly_timed_share,
        fa_health_mismatch,
        flagged_verses,
        untimed_verses,
        out_of_order_verses,
        scribe_better_verses,
        suggested_repeats_count,
        suggested_repeats_messages,
        leading_gap_seconds,
        trailing_gap_seconds,
        singer_duration_seconds: singer_duration_sec.map(|d| (d * 10.0).round() / 10.0),
        karaoke_duration_seconds: karaoke_duration_sec.map(|d| (d * 10.0).round() / 10.0),
        verse_ranges,
    }
}

fn join_nums(nums: &[usize]) -> String {
    nums.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Count Scribe-matched words and collapsed/zero-duration Scribe words (< 30 ms for spaced scripts)
/// from a verse entry in `forced_alignment_quality.verses[]`.
fn verse_scribe_word_stats(fa_v: &Value) -> Option<(usize, usize)> {
    let lines = fa_v.get("lines")?.as_array()?;
    let mut matched = 0usize;
    let mut collapsed = 0usize;
    for line in lines {
        let Some(words) = line.as_array() else {
            continue;
        };
        for w in words {
            let Some(sc_start) = w.get("scribe_start").and_then(Value::as_f64) else {
                continue;
            };
            if !sc_start.is_finite() {
                continue;
            }
            matched += 1;
            if let Some(sc_end) = w
                .get("scribe_end")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
            {
                let text = w.get("text").and_then(Value::as_str).unwrap_or("");
                let unspaced = text.chars().any(|c| {
                    matches!(
                        c as u32,
                        0x3040..=0x30FF | 0x3400..=0x9FFF | 0x0E00..=0x0EFF | 0x1000..=0x109F
                    )
                });
                let min_dur = if unspaced {
                    0.01
                } else {
                    crate::word_timing::MIN_RELIABLE_SCRIBE_ANCHOR_DURATION
                };
                if sc_end - sc_start < min_dur {
                    collapsed += 1;
                }
            }
        }
    }
    Some((matched, collapsed))
}

// ---------------------------------------------------------------- minified-verse expansion

fn is_niqqud(c: char) -> bool {
    ('\u{0591}'..='\u{05C7}').contains(&c)
}

fn normalize_verse_words(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|w| {
            w.chars()
                .filter(|c| !is_niqqud(*c) && c.is_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect::<String>()
        })
        .filter(|w| !w.is_empty())
        .collect()
}

/// Expand verses written in ellipsis shorthand (e.g. `"הכל פתוח עוד לא מאוחר..."`) that are an exact strict prefix
/// of a longer earlier/other verse in the same song. Returns `(expanded_verses, Vec<(target_0based, source_0based)>)`.
pub fn expand_minified_verses(verses: &[String]) -> (Vec<String>, Vec<(usize, usize)>) {
    let normalized: Vec<Vec<String>> = verses.iter().map(|v| normalize_verse_words(v)).collect();
    let mut out = verses.to_vec();
    let mut expanded = Vec::new();

    for (i, verse) in verses.iter().enumerate() {
        let trimmed = verse.trim();
        if !(trimmed.ends_with("...") || trimmed.ends_with('…')) {
            continue;
        }
        let short_words = &normalized[i];
        if short_words.len() < 2 {
            continue;
        }
        let short_lines = trimmed.lines().filter(|l| !l.trim().is_empty()).count();
        let source = verses.iter().enumerate().find_map(|(j, candidate)| {
            if j == i {
                return None;
            }
            let cand_words = &normalized[j];
            if cand_words.len() <= short_words.len() {
                return None;
            }
            let cand_lines = candidate
                .trim()
                .lines()
                .filter(|l| !l.trim().is_empty())
                .count();
            if cand_lines <= short_lines {
                return None;
            }
            (cand_words[..short_words.len()] == short_words[..]).then_some(j)
        });
        if let Some(src) = source {
            out[i] = verses[src].clone();
            expanded.push((i, src));
        }
    }

    (out, expanded)
}

// ---------------------------------------------------------------- structured lyrics edits

/// One structured edit operation issued by the agent's `edit_lyrics` tool (1-based verse numbers).
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LyricsEditOp {
    /// "replace", "delete", or "insert"
    pub kind: String,
    /// 1-based inclusive start verse for "replace" / "delete"
    pub from_verse: Option<usize>,
    /// 1-based inclusive end verse for "replace" / "delete"
    pub to_verse: Option<usize>,
    /// 1-based verse to insert after (0 = before verse 1) for "insert"
    pub after_verse: Option<usize>,
    /// Replacement or inserted verse texts (required for "replace" / "insert")
    #[serde(default)]
    pub verses: Vec<String>,
}

/// Apply a batch of structured non-overlapping lyrics edits to `current_verses`.
pub fn apply_lyrics_edits(
    current_verses: &[String],
    ops: &[LyricsEditOp],
) -> Result<Vec<String>, String> {
    apply_lyrics_edits_with_hints(current_verses, &[], ops).map(|(vs, _)| vs)
}

/// Apply structured lyrics edits while keeping unaffected verses' `VerseAlignmentHint` aligned with their new indices.
pub fn apply_lyrics_edits_with_hints(
    current_verses: &[String],
    current_hints: &[crate::scribe::VerseAlignmentHint],
    ops: &[LyricsEditOp],
) -> Result<(Vec<String>, Vec<crate::scribe::VerseAlignmentHint>), String> {
    if ops.is_empty() {
        return Err("operations list must not be empty".into());
    }
    let count = current_verses.len();
    let mut covered = vec![false; count];
    // (1-based from, 1-based to, replacement verses)
    let mut ranges: Vec<(usize, usize, Vec<String>)> = Vec::new();
    // (0..=count after_verse, inserted verses)
    let mut inserts: Vec<(usize, Vec<String>)> = Vec::new();

    for op in ops {
        let cleaned_verses: Vec<String> = op
            .verses
            .iter()
            .map(|v| crate::gemini_lyrics::clean_lyrics(v))
            .filter(|v| !v.is_empty())
            .collect();
        match op.kind.as_str() {
            "replace" | "delete" => {
                let from = op
                    .from_verse
                    .ok_or_else(|| format!("{} requires from_verse", op.kind))?;
                let to = op.to_verse.unwrap_or(from);
                if from == 0 || from > count || to < from || to > count {
                    return Err(format!(
                        "invalid verse range {}..={} (song has {} verses)",
                        from, to, count
                    ));
                }
                for slot in &mut covered[(from - 1)..to] {
                    if *slot {
                        return Err(format!("overlapping edit range {}..={}", from, to));
                    }
                    *slot = true;
                }
                if op.kind == "replace" && cleaned_verses.is_empty() {
                    return Err("replace requires non-empty verses".into());
                }
                ranges.push((
                    from,
                    to,
                    if op.kind == "delete" {
                        Vec::new()
                    } else {
                        cleaned_verses
                    },
                ));
            }
            "insert" => {
                if cleaned_verses.is_empty() {
                    return Err("insert requires non-empty verses".into());
                }
                let after = op.after_verse.unwrap_or(count).min(count);
                inserts.push((after, cleaned_verses));
            }
            other => return Err(format!("unknown edit kind: {}", other)),
        }
    }

    let mut out = Vec::new();
    let mut out_hints = Vec::new();
    let push_defaults =
        |vs: &[String],
         out: &mut Vec<String>,
         hints: &mut Vec<crate::scribe::VerseAlignmentHint>| {
            for v in vs {
                out.push(v.clone());
                hints.push(crate::scribe::VerseAlignmentHint::default());
            }
        };
    for (after, vs) in &inserts {
        if *after == 0 {
            push_defaults(vs, &mut out, &mut out_hints);
        }
    }

    let mut i = 1usize;
    while i <= count {
        if let Some((_, to, repl)) = ranges.iter().find(|(from, _, _)| *from == i) {
            push_defaults(repl, &mut out, &mut out_hints);
            for (after, vs) in &inserts {
                if *after >= i && *after <= *to {
                    push_defaults(vs, &mut out, &mut out_hints);
                }
            }
            i = *to + 1;
        } else {
            out.push(current_verses[i - 1].clone());
            out_hints.push(current_hints.get(i - 1).cloned().unwrap_or_default());
            for (after, vs) in &inserts {
                if *after == i {
                    push_defaults(vs, &mut out, &mut out_hints);
                }
            }
            i += 1;
        }
    }

    if out.is_empty() {
        return Err("cannot delete all verses from a song".into());
    }
    Ok((out, out_hints))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean_timing_map() -> Map<String, Value> {
        json!({
            "timing_source": "forced_alignment",
            "offset_seconds": 0.25,
            "timings": [
                {"start_time": 8.0, "end_time": 24.0},
                {"start_time": 26.0, "end_time": 44.0}
            ],
            "forced_alignment_quality": {
                "accepted": true,
                "level": "good",
                "loss": 0.35,
                "properly_timed": 20,
                "total_words": 20,
                "verses": [
                    {"verse": 0, "status": "good", "reason": "ok"},
                    {"verse": 1, "status": "good", "reason": "ok"}
                ]
            },
            "fa_health": {
                "mismatch_detected": false,
                "overall_loss": 0.35,
                "properly_timed_share": 1.0,
                "flagged_verses": []
            },
            "transcript": {
                "sync_agreement": 0.92
            },
            "suggested_repeats": []
        })
        .as_object()
        .unwrap()
        .clone()
    }

    #[test]
    fn clean_song_passes_layer1_without_issues() {
        let verses = vec!["בית ראשון\nשורה שנייה".into(), "בית שני\nסיום".into()];
        let d = evaluate_timing(&verses, &clean_timing_map(), Some(55.0), Some(55.0), true);
        assert!(d.clean);
        assert!(d.blocking_issues.is_empty());
        assert!(d.advisory_issues.is_empty());
        assert_eq!(d.sync_agreement, Some(0.92));
    }

    #[test]
    fn flags_low_sync_untimed_out_of_order_and_gaps() {
        let verses = vec!["v1".into(), "v2".into(), "v3".into()];
        let mut out = clean_timing_map();
        out.insert(
            "timings".into(),
            json!([
                {"start_time": 45.0, "end_time": 60.0},
                {"start_time": 40.0, "end_time": 50.0},
                {"start_time": null, "end_time": null}
            ]),
        );
        out.insert("transcript".into(), json!({"sync_agreement": 0.28}));
        out.insert(
            "fa_health".into(),
            json!({"mismatch_detected": true, "overall_loss": 1.9, "properly_timed_share": 0.6, "flagged_verses": [1, 2]}),
        );
        out.insert(
            "suggested_repeats".into(),
            json!([{"message": "חזרה של בית 1"}]),
        );
        let d = evaluate_timing(&verses, &out, Some(150.0), Some(150.0), true);
        assert!(!d.clean);
        assert_eq!(d.untimed_verses, vec![3]);
        assert_eq!(d.out_of_order_verses, vec![2]);
        assert!(d.blocking_issues.len() >= 3); // sync, untimed, out-of-order
        assert!(d.leading_gap_seconds.unwrap() > 30.0);
        assert!(d.trailing_gap_seconds.unwrap() > 25.0);
        assert_eq!(d.suggested_repeats_count, 1);
    }

    #[test]
    fn detects_scribe_better_verses() {
        let verses = vec!["v1".into(), "v2".into()];
        let mut out = clean_timing_map();
        out.insert(
            "forced_alignment_quality".into(),
            json!({
                "accepted": false,
                "level": "partial",
                "verses": [
                    {"verse": 0, "status": "good", "reason": "ok"},
                    {"verse": 1, "status": "unfitted", "reason": "collapsed_or_missing"}
                ]
            }),
        );
        out.insert(
            "timing_versions".into(),
            json!({
                "scribe": {
                    "timings": [
                        {"start_time": 8.0, "end_time": 24.0},
                        {"start_time": 26.0, "end_time": 44.0}
                    ]
                }
            }),
        );
        let d = evaluate_timing(&verses, &out, Some(60.0), None, false);
        assert_eq!(d.flagged_verses, vec![2]);
        assert_eq!(d.scribe_better_verses, vec![2]);
    }

    #[test]
    fn does_not_recommend_scribe_for_high_coverage_partial_fa_verses() {
        // Reproduces "יום יבוא": Verse 1 is good, Verse 2 is partial with 24/25 FA words OK while
        // Scribe dropped/collapsed words, and Verse 3 is genuinely unfitted/untimed (0/24 in FA) with
        // clean Scribe coverage. Only Verse 3 should appear in `scribe_better_verses_1based`.
        let verses = vec![
            "יום יבוא יום יבוא".into(),
            "הוא קרב זה היום".into(),
            "יום יבוא יום יבוא".into(),
        ];
        let mut out = clean_timing_map();
        out.insert(
            "timings".into(),
            json!([
                {"start_time": 6.4, "end_time": 22.0},
                {"start_time": 93.6, "end_time": 107.2},
                {"start_time": null, "end_time": null}
            ]),
        );
        out.insert(
            "forced_alignment_quality".into(),
            json!({
                "accepted": true,
                "level": "partial",
                "properly_timed": 44,
                "total_words": 69,
                "verses": [
                    {"verse": 0, "status": "good", "reason": "ok", "properly_timed": 20, "total_words": 20},
                    {
                        "verse": 1,
                        "status": "partial",
                        "reason": "unfitted_lines",
                        "properly_timed": 24,
                        "total_words": 25,
                        "lines": [[
                            {"text": "הוא", "scribe_start": null, "scribe_end": null},
                            {"text": "קרב,", "scribe_start": null, "scribe_end": null},
                            {"text": "זה", "scribe_start": 96.08, "scribe_end": 96.28},
                            {"text": "היום", "scribe_start": 96.28, "scribe_end": 96.30}
                        ]]
                    },
                    {
                        "verse": 2,
                        "status": "unfitted",
                        "reason": "collapsed_or_missing",
                        "properly_timed": 0,
                        "total_words": 24,
                        "lines": [[
                            {"text": "יום", "scribe_start": 210.2, "scribe_end": 210.6},
                            {"text": "יבוא", "scribe_start": 210.7, "scribe_end": 211.2}
                        ]]
                    }
                ]
            }),
        );
        out.insert(
            "timing_versions".into(),
            json!({
                "scribe": {
                    "timings": [
                        {"start_time": 6.4, "end_time": 22.0},
                        {"start_time": 96.08, "end_time": 107.3},
                        {"start_time": 210.2, "end_time": 222.0}
                    ]
                }
            }),
        );
        let d = evaluate_timing(&verses, &out, Some(255.0), None, false);
        assert_eq!(d.flagged_verses, vec![2, 3]);
        assert_eq!(d.scribe_better_verses, vec![3]);
        // Good verse omits extra word-count fields; non-good verses expose FA vs Scribe counts
        assert!(d.verse_ranges[0].fa_properly_timed.is_none());
        assert_eq!(d.verse_ranges[1].fa_properly_timed, Some(24));
        assert_eq!(d.verse_ranges[1].fa_total_words, Some(25));
        assert_eq!(d.verse_ranges[1].scribe_matched_words, Some(2));
        assert_eq!(d.verse_ranges[1].scribe_collapsed_words, Some(1));
        assert_eq!(d.verse_ranges[2].fa_properly_timed, Some(0));
        assert_eq!(d.verse_ranges[2].scribe_matched_words, Some(2));
        assert_eq!(d.verse_ranges[2].scribe_collapsed_words, Some(0));
    }

    #[test]
    fn expands_minified_ellipsis_verses() {
        let verses = vec![
            "הכל פתוח עוד לא מאוחר\nמצב הרוח ישתפר מחר".into(),
            "בית שני\nשורה שנייה".into(),
            "הכל פתוח עוד לא מאוחר...".into(),
        ];
        let (out, expanded) = expand_minified_verses(&verses);
        assert_eq!(expanded, vec![(2, 0)]);
        assert_eq!(out[2], verses[0]);
    }

    #[test]
    fn applies_non_overlapping_lyrics_edits_and_rejects_overlaps() {
        let verses = vec!["v1".into(), "v2".into(), "v3".into(), "v4".into()];
        let ops = vec![
            LyricsEditOp {
                kind: "replace".into(),
                from_verse: Some(2),
                to_verse: Some(3),
                after_verse: None,
                verses: vec!["v2-fixed".into()],
            },
            LyricsEditOp {
                kind: "insert".into(),
                from_verse: None,
                to_verse: None,
                after_verse: Some(4),
                verses: vec!["outro".into()],
            },
        ];
        let updated = apply_lyrics_edits(&verses, &ops).unwrap();
        assert_eq!(updated, vec!["v1", "v2-fixed", "v4", "outro"]);

        let bad = vec![
            LyricsEditOp {
                kind: "delete".into(),
                from_verse: Some(1),
                to_verse: Some(2),
                after_verse: None,
                verses: vec![],
            },
            LyricsEditOp {
                kind: "replace".into(),
                from_verse: Some(2),
                to_verse: Some(3),
                after_verse: None,
                verses: vec!["x".into()],
            },
        ];
        assert!(apply_lyrics_edits(&verses, &bad).is_err());
    }

    #[test]
    fn suppresses_broken_large_offset_projection_and_detects_bounds_errors() {
        let verses = vec!["v1".into(), "v2".into()];
        // Case 1: legacy/cached broken sync (+59s with 12% agreement) must not report projected 66s-245s ranges
        let mut broken = clean_timing_map();
        broken.insert("offset_seconds".into(), json!(59.0));
        broken.insert(
            "timings".into(),
            json!([
                {"start_time": 66.0, "end_time": 120.0},
                {"start_time": 180.0, "end_time": 245.0}
            ]),
        );
        broken.insert("transcript".into(), json!({"sync_agreement": 0.12}));
        let d_broken = evaluate_timing(&verses, &broken, Some(194.7), Some(196.0), true);
        assert!(!d_broken.verse_ranges_projected);
        assert!(d_broken.has_blocking_issues());
        assert!(d_broken
            .verse_ranges
            .iter()
            .all(|v| v.start.is_none() && v.end.is_none()));
        assert!(d_broken.leading_gap_seconds.is_none());

        // Case 2: manual_offset_override with in-bounds timings clears low-sync blocker and adds advisory
        let mut manual_ok = clean_timing_map();
        manual_ok.insert("offset_seconds".into(), json!(1.5));
        manual_ok.insert("manual_offset_override".into(), json!(true));
        manual_ok.insert(
            "transcript".into(),
            json!({"sync_agreement": 0.18, "manual_offset_override": true}),
        );
        let d_manual = evaluate_timing(&verses, &manual_ok, Some(55.0), Some(56.5), true);
        assert!(!d_manual.has_blocking_issues());
        assert!(d_manual.manual_offset_override);
        assert!(d_manual.verse_ranges_projected);
        assert!(!d_manual.advisory_issues.is_empty());

        // Case 3: manual offset that pushes verses past karaoke_duration or clamps verses to 0.0s is still blocked
        let mut manual_bad = manual_ok.clone();
        manual_bad.insert(
            "timings".into(),
            json!([
                {"start_time": 0.0, "end_time": 0.0},
                {"start_time": 20.0, "end_time": 90.0}
            ]),
        );
        manual_bad.insert("offset_seconds".into(), json!(-30.0));
        let d_bad = evaluate_timing(&verses, &manual_bad, Some(60.0), Some(60.0), true);
        assert!(d_bad.has_blocking_issues());
        assert!(d_bad.blocking_issues.len() >= 2);
    }
}
