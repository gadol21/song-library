//! Automatic timing of a song's words: transcribe the version with the singer, line the transcript up with the lyrics,
//! and move the times onto the karaoke version (see `word_timing`, `scribe`, `sync`).

use std::io::Read;
use std::path::Path;
use std::time::Instant;

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::{audio, gemini, gemini_lyrics_audit, scribe, storage, sync, telemetry, word_timing};

/// Optional song metadata passed to the Gemini lyrics audit for context.
#[derive(Debug, Default, Clone, Copy)]
pub struct SongMeta<'a> {
    pub title: Option<&'a str>,
    pub artist: Option<&'a str>,
}

/// Optional alignment overrides decoupling displayed lyrics from Forced Alignment / Scribe matching.
#[derive(Debug, Default, Clone)]
pub struct TimingOptions {
    /// Per-verse alignment hints (`[absorbed]` sponge tokens or `line_sweep` vocalization mode).
    pub verse_hints: Vec<scribe::VerseAlignmentHint>,
    /// Karaoke-timeline `(start, end)` spans to exclude from the Scribe transcript (e.g. delayed echoes).
    pub excluded_scribe_ranges: Vec<(f64, f64)>,
    /// Optional explicit agent-supplied audio offset override (`recompute_sync` / `set_audio_offset`).
    pub offset_override: Option<OffsetOverride>,
}

/// Below this share of stretches agreeing on one shift, the two recordings probably differ in tempo or arrangement
const MIN_SYNC_AGREEMENT: f64 = 0.5;
/// Below this agreement, onset sync has no credible lock; do not project timestamps onto the unverified offset.
pub const BROKEN_SYNC_AGREEMENT: f64 = 0.35;

/// Explicit offset override supplied by the AI agent (`recompute_sync` or `set_audio_offset`).
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct OffsetOverride {
    /// `karaoke_time - singer_time` (same sign convention as `offset_seconds`).
    pub offset_seconds: f64,
    /// Optional onset sync agreement measured near this offset (e.g. from `recompute_sync`).
    pub agreement: Option<f64>,
    /// True when the agent manually verified the offset by listening (e.g. synth/MIDI playback).
    pub manual: bool,
}

/// A previous full-song transcription that may still match the current singer (and karaoke) recording.
pub struct CachedTranscript {
    /// Stored transcript JSON (same shape returned in `transcript` and saved as `transcript.json`).
    pub value: Value,
    /// Older saved songs have a `transcript.json` without `singer_sha256`. When true (the saved singer file
    /// was not modified after `transcript.json` and was not cut separately), it may be reused.
    pub allow_legacy_match: bool,
}

/// Lowercase hex SHA-256 digest of a byte slice.
pub fn sha256_bytes(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{:02x}", b);
    }
    hex
}

/// Lowercase hex SHA-256 digest of a file on disk.
pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65_536];
    loop {
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{:02x}", b);
    }
    Ok(hex)
}

/// Returns `(transcript, hash_matched)` if `cached` was produced for this exact singer recording and language.
/// `hash_matched` is true when `singer_sha256` matched explicitly (false when matched via `allow_legacy_match`).
fn try_reuse_transcript(
    cached: &CachedTranscript,
    singer_sha256: &str,
    language: Option<&str>,
) -> Option<(scribe::Transcript, bool)> {
    let cached_lang = cached.value.get("language_code").and_then(Value::as_str);
    if cached_lang != language {
        return None;
    }
    let hash_matched = match cached.value.get("singer_sha256").and_then(Value::as_str) {
        Some(stored) if stored == singer_sha256 => true,
        Some(_) => return None,
        None if cached.allow_legacy_match => false,
        None => return None,
    };
    let raw = cached.value.get("response")?;
    let parsed = scribe::parse_response(raw).ok()?;
    Some((parsed, hash_matched))
}

/// Returns the cached forced alignment if `cached` holds one produced for this exact singer and alignment text.
fn try_reuse_forced_alignment(
    cached: &CachedTranscript,
    singer_sha256: &str,
    lyrics_sha256: &str,
) -> Option<scribe::ForcedAlignment> {
    let stored_singer = cached.value.get("singer_sha256").and_then(Value::as_str)?;
    let stored_lyrics = cached
        .value
        .get("forced_alignment_lyrics_sha256")
        .and_then(Value::as_str)?;
    if stored_singer != singer_sha256 || stored_lyrics != lyrics_sha256 {
        return None;
    }
    let raw = cached.value.get("forced_alignment")?;
    scribe::parse_forced_alignment(raw).ok()
}

/// Returns a cached Gemini lyrics audit if `cached` holds one produced for this exact singer and alignment text.
fn try_reuse_lyrics_audit(
    cached: &CachedTranscript,
    singer_sha256: &str,
    lyrics_sha256: &str,
) -> Option<gemini_lyrics_audit::LyricsAudit> {
    let stored_singer = cached.value.get("singer_sha256").and_then(Value::as_str)?;
    let stored_lyrics = cached
        .value
        .get("lyrics_audit_lyrics_sha256")
        .and_then(Value::as_str)?;
    if stored_singer != singer_sha256 || stored_lyrics != lyrics_sha256 {
        return None;
    }
    let raw = cached.value.get("lyrics_audit")?;
    serde_json::from_value(raw.clone()).ok()
}

/// Returns `(offset_seconds, sync_agreement)` if `cached` also recorded the alignment for this exact karaoke file.
fn try_reuse_sync(cached: &CachedTranscript, karaoke_sha256: &str) -> Option<(f64, f64)> {
    let stored = cached.value.get("karaoke_sha256").and_then(Value::as_str)?;
    if stored != karaoke_sha256 {
        return None;
    }
    let offset = cached
        .value
        .get("offset_seconds")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())?;
    let agreement = cached
        .value
        .get("sync_agreement")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())?;
    let manual = cached
        .value
        .get("manual_offset_override")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !manual && agreement < BROKEN_SYNC_AGREEMENT {
        return None;
    }
    Some((offset, agreement))
}

/// Minimum extra audio (seconds) outside the aligned karaoke span before clipping singer audio for transcription/FA.
const MIN_KARAOKE_CLIP_MARGIN_SECONDS: f64 = 1.0;
/// Small safety pad (seconds) kept at each cut edge so words right on the boundary are not clipped.
const KARAOKE_CLIP_PAD_SECONDS: f64 = 0.25;
/// Minimum clipped singer duration (seconds) to send for alignment.
const MIN_CLIPPED_SINGER_SECONDS: f64 = 5.0;

/// When the karaoke track is a shorter cut (or lacks an intro/outro present in the singer recording), returns the
/// `(from, to)` span of the singer recording that overlaps the karaoke track so Scribe and Forced Alignment run only
/// on the kept portion. Returns `None` when the two already cover the same span or sync agreement is too low.
fn karaoke_singer_clip(shift: f64, agreement: f64, k_dur: f64, s_dur: f64) -> Option<(f64, f64)> {
    if agreement < MIN_SYNC_AGREEMENT
        || !k_dur.is_finite()
        || k_dur <= 0.0
        || !s_dur.is_finite()
        || s_dur <= 0.0
    {
        return None;
    }
    // Karaoke [0, k_dur] maps to singer [-shift, k_dur - shift]
    let raw_start = (-shift).clamp(0.0, s_dur);
    let raw_end = (k_dur - shift).clamp(0.0, s_dur);
    let trim_start = raw_start >= MIN_KARAOKE_CLIP_MARGIN_SECONDS;
    let trim_end = s_dur - raw_end >= MIN_KARAOKE_CLIP_MARGIN_SECONDS;
    if !trim_start && !trim_end {
        return None;
    }
    let clip_from = if trim_start {
        (raw_start - KARAOKE_CLIP_PAD_SECONDS).max(0.0)
    } else {
        0.0
    };
    let clip_to = if trim_end {
        (raw_end + KARAOKE_CLIP_PAD_SECONDS).min(s_dur)
    } else {
        s_dur
    };
    if clip_to - clip_from < MIN_CLIPPED_SINGER_SECONDS {
        return None;
    }
    Some((
        crate::py::round_to(clip_from, 3),
        crate::py::round_to(clip_to, 3),
    ))
}

fn cached_singer_clip(cached: &CachedTranscript) -> Option<(f64, f64)> {
    let arr = cached.value.get("singer_clip")?.as_array()?;
    if arr.len() != 2 {
        return None;
    }
    let from = arr[0].as_f64().filter(|v| v.is_finite() && *v >= 0.0)?;
    let to = arr[1].as_f64().filter(|v| v.is_finite() && *v > from)?;
    Some((from, to))
}

fn clips_match(a: Option<(f64, f64)>, b: Option<(f64, f64)>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some((af, at)), Some((bf, bt))) => (af - bf).abs() <= 0.5 && (at - bt).abs() <= 0.5,
        _ => false,
    }
}

fn shift_json_timestamps(list: Option<&mut Value>, delta: f64) {
    let Some(items) = list.and_then(Value::as_array_mut) else {
        return;
    };
    for item in items {
        let Some(obj) = item.as_object_mut() else {
            continue;
        };
        for key in ["start", "end"] {
            if let Some(v) = obj.get(key).and_then(Value::as_f64) {
                obj.insert(key.into(), json!(v + delta));
            }
        }
    }
}

fn shift_transcript_timestamps(t: &mut scribe::Transcript, delta: f64) {
    if delta == 0.0 {
        return;
    }
    for w in t.words.iter_mut() {
        w.start += delta;
        w.end += delta;
    }
    shift_json_timestamps(t.raw.get_mut("words"), delta);
}

fn shift_forced_alignment_timestamps(fa: &mut scribe::ForcedAlignment, delta: f64) {
    if delta == 0.0 {
        return;
    }
    for w in fa.words.iter_mut() {
        w.start += delta;
        w.end += delta;
    }
    shift_json_timestamps(fa.raw.get_mut("words"), delta);
    shift_json_timestamps(fa.raw.get_mut("characters"), delta);
}

/// True when Scribe found an omitted repeat or minified-verse continuation that Forced Alignment could not align.
/// Regular omitted repeats are ignored if Forced Alignment already cleanly covers their time span (which guards
/// against Scribe mishearing unusual passages as repeats), or if they sit directly on a verse with `[absorbed]`
/// echo tokens / `line_sweep` mode, whereas `replace_verse` expansions always disqualify Forced Alignment because
/// the missing lines were literally absent from the text sent to the aligner.
fn has_omitted_repeats(
    suggested_repeats: &[Value],
    fa_timed: &word_timing::Timed,
    check: &word_timing::ForcedAlignmentCheck,
    hints: &[scribe::VerseAlignmentHint],
) -> bool {
    suggested_repeats.iter().any(|rep| {
        if rep.get("replace_verse").is_some_and(|v| !v.is_null()) {
            return true;
        }
        let (Some(rs), Some(re)) = (
            rep.get("start_time").and_then(Value::as_f64),
            rep.get("end_time").and_then(Value::as_f64),
        ) else {
            return true;
        };
        let covered_by_fa = fa_timed.timings.iter().enumerate().any(|(vi, t)| {
            let (Some(vs), Some(ve)) = (
                t.get("start_time").and_then(Value::as_f64),
                t.get("end_time").and_then(Value::as_f64),
            ) else {
                return false;
            };
            let ok_verse = check.verses.get(vi).is_some_and(|v| v.status != "unfitted");
            if !ok_verse {
                return false;
            }
            let pad = if hints
                .get(vi)
                .is_some_and(|h| h.has_absorbed_text() || h.is_line_sweep())
            {
                2.5
            } else {
                0.0
            };
            (vs - pad) < re && (ve + pad) > rs
        });
        !covered_by_fa
    })
}

/// Build the Forced Alignment quality review and both timing versions from a saved `transcript.json` and the song's
/// current verses (returns `None` when no Forced Alignment is stored or the lyrics no longer match it).
pub fn review_from_transcript(verses: &[String], transcript: &Value) -> Option<Value> {
    if verses.is_empty() {
        return None;
    }
    let stored_lyrics = transcript
        .get("forced_alignment_lyrics_sha256")
        .and_then(Value::as_str)?;
    let align_text = scribe::alignment_text(verses);
    if stored_lyrics != sha256_bytes(align_text.as_bytes()) {
        return None;
    }
    let sc = scribe::parse_response(transcript.get("response")?).ok()?;
    let fa = scribe::parse_forced_alignment(transcript.get("forced_alignment")?).ok()?;
    let shift = transcript
        .get("offset_seconds")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let fa_words = fa.to_words();
    let sc_timed = word_timing::time_words(verses, &sc.words, shift, true).ok()?;
    let fa_timed = word_timing::time_words(verses, &fa_words, shift, false).ok()?;
    let check = word_timing::evaluate_forced_alignment_with_losses(verses, &fa.words, &sc.words);
    let omitted_repeats = has_omitted_repeats(&sc_timed.suggested_repeats, &fa_timed, &check, &[]);
    let quality = check.to_json(fa.loss, omitted_repeats, shift);
    let recommended = if check.accepted && !omitted_repeats {
        "forced_alignment"
    } else {
        "scribe"
    };
    Some(json!({
        "timing_source": recommended,
        "forced_alignment_quality": quality,
        "timing_versions": {
            "forced_alignment": {
                "verses": fa_timed.verses,
                "timings": fa_timed.timings,
                "lines": fa_timed.lines,
            },
            "scribe": {
                "verses": sc_timed.verses,
                "timings": sc_timed.timings,
                "lines": sc_timed.lines,
            },
        },
    }))
}

/// Time every verse, line and word. `karaoke` is None when the karaoke audio was made from the singer recording itself
/// (the same timeline, nothing to line up). With `window` (from, to; on the karaoke timeline) only that piece of the
/// singer recording is transcribed, which is how a single verse is timed again: `verses` then holds just that verse.
/// When `window` is None and `cached` matches the singer recording and language, transcription is skipped and only
/// lyrics matching (plus audio alignment if the karaoke recording changed) runs.
/// When transcribing fresh, ElevenLabs Forced Alignment runs in parallel alongside Scribe v2 and its timings are used
/// only when the vast majority of words are properly timed and agree with Scribe's matched anchors.
pub async fn time_song(
    singer: &Path,
    karaoke: Option<&Path>,
    verses: &[String],
    window: Option<(f64, f64)>,
    cached: Option<&CachedTranscript>,
) -> Result<Map<String, Value>, String> {
    time_song_with_meta(singer, karaoke, verses, window, cached, SongMeta::default()).await
}

/// Same as `time_song`, with optional song title/artist context for the Gemini lyrics audit when Forced Alignment
/// detects a mismatch between the lyrics and the singer recording.
pub async fn time_song_with_meta(
    singer: &Path,
    karaoke: Option<&Path>,
    verses: &[String],
    window: Option<(f64, f64)>,
    cached: Option<&CachedTranscript>,
    meta: SongMeta<'_>,
) -> Result<Map<String, Value>, String> {
    time_song_with_telemetry(singer, karaoke, verses, window, cached, meta)
        .await
        .0
}

/// Run automatic word timing and also return a structured `TimingPipelineReport` covering every stage (success or error).
pub async fn time_song_with_telemetry(
    singer: &Path,
    karaoke: Option<&Path>,
    verses: &[String],
    window: Option<(f64, f64)>,
    cached: Option<&CachedTranscript>,
    meta: SongMeta<'_>,
) -> (
    Result<Map<String, Value>, String>,
    telemetry::TimingPipelineReport,
) {
    time_song_with_options(
        singer,
        karaoke,
        verses,
        window,
        cached,
        meta,
        &TimingOptions::default(),
    )
    .await
}

/// Like [`time_song_with_telemetry`], with an optional agent-supplied [`OffsetOverride`].
pub async fn time_song_with_telemetry_and_override(
    singer: &Path,
    karaoke: Option<&Path>,
    verses: &[String],
    window: Option<(f64, f64)>,
    cached: Option<&CachedTranscript>,
    meta: SongMeta<'_>,
    offset_override: Option<OffsetOverride>,
) -> (
    Result<Map<String, Value>, String>,
    telemetry::TimingPipelineReport,
) {
    time_song_with_options(
        singer,
        karaoke,
        verses,
        window,
        cached,
        meta,
        &TimingOptions {
            offset_override,
            ..Default::default()
        },
    )
    .await
}

/// Run automatic word timing with optional per-verse alignment hints (`[absorbed]` tokens / `line_sweep` mode),
/// Scribe time-range exclusions, and/or an explicit offset override, returning both the API response map and
/// structured pipeline telemetry.
pub async fn time_song_with_options(
    singer: &Path,
    karaoke: Option<&Path>,
    verses: &[String],
    window: Option<(f64, f64)>,
    cached: Option<&CachedTranscript>,
    meta: SongMeta<'_>,
    options: &TimingOptions,
) -> (
    Result<Map<String, Value>, String>,
    telemetry::TimingPipelineReport,
) {
    let mut report = telemetry::TimingPipelineReport::default();
    let started = Instant::now();
    let res = time_song_at_report(
        singer,
        karaoke,
        verses,
        window,
        cached,
        meta,
        options,
        None,
        None,
        &mut report,
    )
    .await;
    report.latency_ms_total = started.elapsed().as_millis() as u64;
    if let Err(ref err) = res {
        report.error_message = Some(err.clone());
        if report.error_stage.is_none() {
            report.error_stage = Some("unknown".into());
        }
    }
    (res, report)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
async fn time_song_at(
    singer: &Path,
    karaoke: Option<&Path>,
    verses: &[String],
    window: Option<(f64, f64)>,
    cached: Option<&CachedTranscript>,
    meta: SongMeta<'_>,
    endpoint: Option<(&str, &str)>,
    gemini_endpoint: Option<(&str, &str)>,
) -> Result<Map<String, Value>, String> {
    let mut report = telemetry::TimingPipelineReport::default();
    time_song_at_report(
        singer,
        karaoke,
        verses,
        window,
        cached,
        meta,
        &TimingOptions::default(),
        endpoint,
        gemini_endpoint,
        &mut report,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn time_song_at_report(
    singer: &Path,
    karaoke: Option<&Path>,
    verses: &[String],
    window: Option<(f64, f64)>,
    cached: Option<&CachedTranscript>,
    _meta: SongMeta<'_>,
    options: &TimingOptions,
    endpoint: Option<(&str, &str)>,
    _gemini_endpoint: Option<(&str, &str)>,
    report: &mut telemetry::TimingPipelineReport,
) -> Result<Map<String, Value>, String> {
    let hebrew = storage::detect_language(&verses.join("\n")) == "he";
    let language = hebrew.then_some("heb");
    report.language = language.map(String::from);
    let (align_text, align_tokens) = scribe::alignment_spec(verses, &options.verse_hints);
    let lyrics_sha256 = sha256_bytes(align_text.as_bytes());
    report.lyrics_sha256 = Some(lyrics_sha256.clone());

    let singer_sha256 = if window.is_none() {
        let path = singer.to_path_buf();
        Some(
            tokio::task::spawn_blocking(move || sha256_file(&path))
                .await
                .map_err(|e| e.to_string())??,
        )
    } else {
        None
    };
    report.singer_sha256 = singer_sha256.clone();

    let karaoke_sha256 = match (window, karaoke) {
        (None, Some(k)) => {
            let path = k.to_path_buf();
            Some(
                tokio::task::spawn_blocking(move || sha256_file(&path))
                    .await
                    .map_err(|e| e.to_string())??,
            )
        }
        _ => None,
    };
    report.karaoke_sha256 = karaoke_sha256.clone();

    // Preliminary check (ignoring singer_clip) to know whether cached sync can be reused without decoding audio
    let prelim_reused = match (&singer_sha256, cached) {
        (Some(hash), Some(c)) => try_reuse_transcript(c, hash, language),
        _ => None,
    };

    let mut warnings = Vec::new();

    // Where the karaoke recording is relative to the singer recording
    let mut shift = 0.0;
    let mut sync_agreement: Option<f64> = None;
    let mut manual_offset_override = false;
    let mut raw_sync_offset: Option<f64> = None;
    // When karaoke is shorter than singer (e.g. cut before timing), clip singer to the overlapping span
    let mut singer_clip: Option<(f64, f64)> = None;
    let mut decoded_singer_16k: Option<Vec<f32>> = None;
    if let Some(karaoke) = karaoke {
        let sync_start = Instant::now();
        if let Some(ovr) = options.offset_override {
            shift = ovr.offset_seconds;
            sync_agreement = ovr.agreement;
            manual_offset_override = ovr.manual;
            if ovr.agreement.is_some_and(|a| a < MIN_SYNC_AGREEMENT) && !ovr.manual {
                warnings.push("גרסת הזמר וגרסת הקריוקי לא מתאימות היטב זו לזו (קצב או מבנה שונים), ולכן התזמון עלול להיות לא מדויק".to_string());
            }
            crate::log::info(&format!(
                "auto timing: using {} offset {:+.3} s (agreement {:?})",
                if ovr.manual {
                    "manual override"
                } else {
                    "hint-guided sync"
                },
                shift,
                sync_agreement
            ));
        } else {
            let cached_sync = match (&prelim_reused, cached, &karaoke_sha256) {
                (Some((_, true)), Some(c), Some(k_hash)) => try_reuse_sync(c, k_hash),
                _ => None,
            };
            if let Some((cached_shift, agreement)) = cached_sync {
                report.reused_sync = true;
                manual_offset_override = cached
                    .and_then(|c| c.value.get("manual_offset_override"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if agreement < MIN_SYNC_AGREEMENT && !manual_offset_override {
                    warnings.push("גרסת הזמר וגרסת הקריוקי לא מתאימות היטב זו לזו (קצב או מבנה שונים), ולכן התזמון עלול להיות לא מדויק".to_string());
                }
                crate::log::info(&format!(
                    "auto timing: reusing cached sync offset {:+.3} s (agreement {:.0} %)",
                    cached_shift,
                    agreement * 100.0
                ));
                shift = cached_shift;
                sync_agreement = Some(agreement);
                if window.is_none() {
                    singer_clip = cached.and_then(cached_singer_clip);
                }
            } else {
                struct SyncOutcome {
                    sync: sync::Sync,
                    clip: Option<(f64, f64)>,
                    singer_16k: Option<Vec<f32>>,
                }
                let (singer_path, karaoke_path) = (singer.to_path_buf(), karaoke.to_path_buf());
                let want_clip = window.is_none();
                let found =
                    tokio::task::spawn_blocking(move || -> Result<Option<SyncOutcome>, String> {
                        let k = sync::mono_16k(
                            &audio::decode(&karaoke_path)
                                .map_err(|e| format!("קובץ השמע של השיר (גרסת הקריוקי): {}", e))?,
                        );
                        let s = sync::mono_16k(
                            &audio::decode(&singer_path)
                                .map_err(|e| format!("גרסת הזמר: {}", e))?,
                        );
                        let Some(sync_res) = sync::find_offset(&k, &s) else {
                            return Ok(None);
                        };
                        let clip = if want_clip {
                            let k_dur = k.len() as f64 / sync::RATE as f64;
                            let s_dur = s.len() as f64 / sync::RATE as f64;
                            karaoke_singer_clip(-sync_res.offset, sync_res.agreement, k_dur, s_dur)
                        } else {
                            None
                        };
                        let singer_16k = clip.map(|_| s);
                        Ok(Some(SyncOutcome {
                            sync: sync_res,
                            clip,
                            singer_16k,
                        }))
                    })
                    .await
                    .map_err(|e| {
                        report.error_stage = Some("sync".into());
                        e.to_string()
                    })?
                    .inspect_err(|_| {
                        report.error_stage = Some("sync".into());
                    })?;
                report.latency_ms_sync = Some(sync_start.elapsed().as_millis() as u64);
                let SyncOutcome {
                    sync: found,
                    clip,
                    singer_16k: kept_singer,
                } = found.ok_or_else(|| {
                    report.error_stage = Some("sync".into());
                    "לא הצלחתי להתאים את גרסת הזמר לגרסת הקריוקי (אחת ההקלטות קצרה מדי)."
                        .to_string()
                })?;
                if found.agreement < MIN_SYNC_AGREEMENT {
                    warnings.push("גרסת הזמר וגרסת הקריוקי לא מתאימות היטב זו לזו (קצב או מבנה שונים), ולכן התזמון עלול להיות לא מדויק".to_string());
                }
                if found.agreement < BROKEN_SYNC_AGREEMENT {
                    crate::log::info(&format!(
                        "auto timing: ignoring unreliable sync offset {:+.3} s (agreement {:.0} % < {:.0} %); keeping 0.0 s shift",
                        -found.offset,
                        found.agreement * 100.0,
                        BROKEN_SYNC_AGREEMENT * 100.0
                    ));
                    raw_sync_offset = Some(-found.offset);
                    shift = 0.0;
                    sync_agreement = Some(found.agreement);
                    singer_clip = None;
                } else {
                    crate::log::info(&format!(
                        "auto timing: singer = karaoke {:+.3} s (agreement {:.0} %)",
                        found.offset,
                        found.agreement * 100.0
                    ));
                    shift = -found.offset;
                    sync_agreement = Some(found.agreement);
                    singer_clip = clip;
                    decoded_singer_16k = kept_singer;
                    if let Some((from, to)) = singer_clip {
                        crate::log::info(&format!(
                            "auto timing: clipping singer audio to aligned karaoke span [{:.2}s, {:.2}s]",
                            from, to
                        ));
                    }
                }
            }
        }
    }
    report.offset_seconds = Some(shift);
    report.sync_agreement = sync_agreement;

    // A cached transcript only applies if it was produced for the same singer clip span
    let reused = match (prelim_reused, cached) {
        (Some(hit), Some(c)) if clips_match(cached_singer_clip(c), singer_clip) => Some(hit),
        _ => None,
    };
    let reused_forced = match (&singer_sha256, cached) {
        (Some(hash), Some(c)) if reused.is_some() => {
            try_reuse_forced_alignment(c, hash, &lyrics_sha256)
        }
        _ => None,
    };

    let need_scribe = reused.is_none();
    let need_forced =
        !align_text.is_empty() && (window.is_some() || reused.is_none() || reused_forced.is_none());
    let api_creds: Option<(String, String)> = if need_scribe {
        let (url, key) = match endpoint {
            Some((u, k)) => (u.to_string(), k.to_string()),
            None => (
                scribe::base_url(),
                scribe::api_key().map_err(|e| {
                    report.error_stage = Some("scribe".into());
                    report.scribe_error = Some(e.message.clone());
                    e.message
                })?,
            ),
        };
        Some((url, key))
    } else if need_forced {
        // Scribe is cached for this singer audio, but Forced Alignment is missing or stale (lyrics changed):
        // resolve credentials if available so we can run ONLY Forced Alignment without failing offline rematches.
        match endpoint {
            Some((u, k)) => Some((u.to_string(), k.to_string())),
            None => scribe::api_key().ok().map(|k| (scribe::base_url(), k)),
        }
    } else {
        None
    };

    let reused_scribe = reused.is_some();
    let reused_forced_hit = reused_forced.is_some();
    report.reused_scribe = reused_scribe;
    report.reused_forced = reused_forced_hit;
    let keyterms = if reused_scribe {
        Vec::new()
    } else {
        scribe::extract_keyterms(verses)
    };
    report.keyterms_count = keyterms.len();

    // Prepare clipped singer WAV when full-song timing needs Scribe or FA on a cut karaoke's overlapping singer span
    let will_call_api_full =
        window.is_none() && api_creds.is_some() && (!reused_scribe || !reused_forced_hit);
    let (_clip_dir, clipped_singer_path, clip_offset) = match (will_call_api_full, singer_clip) {
        (true, Some((clip_from, clip_to))) => {
            let singer_path = singer.to_path_buf();
            let predecoded = decoded_singer_16k.take();
            let wav = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
                let s = match predecoded {
                    Some(samples) => samples,
                    None => sync::mono_16k(
                        &audio::decode(&singer_path).map_err(|e| format!("גרסת הזמר: {}", e))?,
                    ),
                };
                Ok(sync::wav_clip(&s, clip_from, clip_to))
            })
            .await
            .map_err(|e| {
                report.error_stage = Some("clip".into());
                e.to_string()
            })?
            .inspect_err(|_| {
                report.error_stage = Some("clip".into());
            })?;
            let dir = tempfile::Builder::new()
                .prefix("singalong-singer-clip-")
                .tempdir()
                .map_err(|e| e.to_string())?;
            let path = dir.path().join("singer-clip.wav");
            std::fs::write(&path, wav).map_err(|e| e.to_string())?;
            (Some(dir), Some(path), clip_from)
        }
        _ => (None, None, 0.0),
    };
    let effective_singer = clipped_singer_path.as_deref().unwrap_or(singer);

    let (transcript, forced_alignment, ran_forced) = match (reused, window) {
        (Some((t, _)), None) => {
            if let Some(fa) = reused_forced {
                crate::log::info(
                    "auto timing: reusing cached transcript and forced alignment (singer and lyrics unchanged)",
                );
                (t, Some(fa), false)
            } else if align_text.is_empty() {
                (t, None, false)
            } else if let Some((base_url, key)) = api_creds.as_ref() {
                crate::log::info(
                    "auto timing: reusing cached Scribe transcript; running Forced Alignment for updated lyrics",
                );
                let fa_start = Instant::now();
                let fa_res =
                    scribe::force_align_at(base_url, key, effective_singer, &align_text).await;
                report.latency_ms_fa = Some(fa_start.elapsed().as_millis() as u64);
                match fa_res {
                    Ok(mut fa) => {
                        shift_forced_alignment_timestamps(&mut fa, clip_offset);
                        report.fa_http_status = Some(200);
                        (t, Some(fa), true)
                    }
                    Err(e) => {
                        report.fa_http_status = e.http_status;
                        report.fa_error = Some(e.message.clone());
                        report.fa_error_body = e.raw_body.clone();
                        crate::log::info(&format!(
                            "auto timing: forced alignment unavailable, keeping Scribe ({})",
                            e.message
                        ));
                        warnings.push(format!(
                            "ההתאמה הישירה (Forced Alignment) לא הייתה זמינה — נעשה שימוש בתמלול בלבד ({})",
                            e.message
                        ));
                        (t, None, false)
                    }
                }
            } else {
                crate::log::info(
                    "auto timing: reusing cached transcript (singer unchanged; no ElevenLabs key for forced alignment)",
                );
                (t, None, false)
            }
        }
        (_, None) => {
            let (base_url, key) = api_creds.as_ref().expect("api credentials checked");
            let ((scribe_res, scribe_ms), (forced_res, fa_ms)) = tokio::join!(
                async {
                    let t0 = Instant::now();
                    let r =
                        scribe::transcribe_at(base_url, key, effective_singer, language, &keyterms)
                            .await;
                    (r, t0.elapsed().as_millis() as u64)
                },
                async {
                    if align_text.is_empty() {
                        return (None, None);
                    }
                    let t0 = Instant::now();
                    let r =
                        scribe::force_align_at(base_url, key, effective_singer, &align_text).await;
                    (Some(r), Some(t0.elapsed().as_millis() as u64))
                },
            );
            report.latency_ms_scribe = Some(scribe_ms);
            report.latency_ms_fa = fa_ms;
            // Record FA response even if Scribe failed so we never lose diagnostics on partial failures
            let (forced, ran_fa) = match forced_res {
                Some(Ok(mut fa)) => {
                    shift_forced_alignment_timestamps(&mut fa, clip_offset);
                    report.fa_http_status = Some(200);
                    report.fa_raw = Some(fa.raw.clone());
                    (Some(fa), true)
                }
                Some(Err(e)) => {
                    report.fa_http_status = e.http_status;
                    report.fa_error = Some(e.message.clone());
                    report.fa_error_body = e.raw_body.clone();
                    crate::log::info(&format!(
                        "auto timing: forced alignment unavailable, keeping Scribe ({})",
                        e.message
                    ));
                    warnings.push(format!(
                        "ההתאמה הישירה (Forced Alignment) לא הייתה זמינה — נעשה שימוש בתמלול בלבד ({})",
                        e.message
                    ));
                    (None, false)
                }
                None => (None, false),
            };
            let transcript = match scribe_res {
                Ok(mut t) => {
                    shift_transcript_timestamps(&mut t, clip_offset);
                    report.scribe_http_status = Some(200);
                    t
                }
                Err(e) => {
                    report.error_stage = Some("scribe".into());
                    report.scribe_http_status = e.http_status;
                    report.scribe_error = Some(e.message.clone());
                    report.scribe_error_body = e.raw_body;
                    if let Some(fa) = forced.as_ref() {
                        let fa_cost = scribe::forced_alignment_cost_usd(fa.audio_seconds);
                        report.billed_audio_seconds = Some(fa.audio_seconds);
                        report.scribe_cost_usd = Some(0.0);
                        report.fa_cost_usd = Some(fa_cost);
                        report.cost_usd = Some(fa_cost);
                    }
                    return Err(e.message);
                }
            };
            (transcript, forced, ran_fa)
        }
        (_, Some((from, to))) => {
            let (base_url, key) = api_creds.as_ref().expect("api credentials checked");
            // The same moment is `shift` seconds later in the karaoke recording than in the singer recording
            let (from, to) = (from - shift, to - shift);
            let path = singer.to_path_buf();
            let (clip_from, clip) =
                tokio::task::spawn_blocking(move || -> Result<(f64, Vec<u8>), String> {
                    let x = sync::mono_16k(
                        &audio::decode(&path).map_err(|e| format!("גרסת הזמר: {}", e))?,
                    );
                    let from = from.max(0.0);
                    Ok((from, sync::wav_clip(&x, from, to)))
                })
                .await
                .map_err(|e| {
                    report.error_stage = Some("clip".into());
                    e.to_string()
                })?
                .inspect_err(|_| {
                    report.error_stage = Some("clip".into());
                })?;
            let dir = tempfile::Builder::new()
                .prefix("singalong-clip-")
                .tempdir()
                .map_err(|e| e.to_string())?;
            let clip_path = dir.path().join("verse.wav");
            std::fs::write(&clip_path, clip).map_err(|e| e.to_string())?;
            let ((scribe_res, scribe_ms), (forced_res, fa_ms)) = tokio::join!(
                async {
                    let t0 = Instant::now();
                    let r =
                        scribe::transcribe_at(base_url, key, &clip_path, language, &keyterms).await;
                    (r, t0.elapsed().as_millis() as u64)
                },
                async {
                    if align_text.is_empty() {
                        return (None, None);
                    }
                    let t0 = Instant::now();
                    let r = scribe::force_align_at(base_url, key, &clip_path, &align_text).await;
                    (Some(r), Some(t0.elapsed().as_millis() as u64))
                },
            );
            report.latency_ms_scribe = Some(scribe_ms);
            report.latency_ms_fa = fa_ms;
            let (forced, ran_fa) = match forced_res {
                Some(Ok(mut fa)) => {
                    report.fa_http_status = Some(200);
                    report.fa_raw = Some(fa.raw.clone());
                    for w in fa.words.iter_mut() {
                        w.start += clip_from;
                        w.end += clip_from;
                    }
                    (Some(fa), true)
                }
                Some(Err(e)) => {
                    report.fa_http_status = e.http_status;
                    report.fa_error = Some(e.message.clone());
                    report.fa_error_body = e.raw_body.clone();
                    crate::log::info(&format!(
                        "auto timing: forced alignment unavailable for verse clip, keeping Scribe ({})",
                        e.message
                    ));
                    warnings.push(format!(
                        "ההתאמה הישירה (Forced Alignment) לא הייתה זמינה — נעשה שימוש בתמלול בלבד ({})",
                        e.message
                    ));
                    (None, false)
                }
                None => (None, false),
            };
            let mut t = match scribe_res {
                Ok(t) => {
                    report.scribe_http_status = Some(200);
                    t
                }
                Err(e) => {
                    report.error_stage = Some("scribe".into());
                    report.scribe_http_status = e.http_status;
                    report.scribe_error = Some(e.message.clone());
                    report.scribe_error_body = e.raw_body;
                    if let Some(fa) = forced.as_ref() {
                        let fa_cost = scribe::forced_alignment_cost_usd(fa.audio_seconds);
                        report.billed_audio_seconds = Some(fa.audio_seconds);
                        report.scribe_cost_usd = Some(0.0);
                        report.fa_cost_usd = Some(fa_cost);
                        report.cost_usd = Some(fa_cost);
                    }
                    return Err(e.message);
                }
            };
            for w in t.words.iter_mut() {
                w.start += clip_from;
                w.end += clip_from;
            }
            (t, forced, ran_fa)
        }
    };

    let (scribe_cost, fa_cost) = if reused_scribe && !ran_forced {
        report.billed_audio_seconds = Some(0.0);
        report.scribe_cost_usd = Some(0.0);
        report.fa_cost_usd = Some(0.0);
        report.cost_usd = Some(0.0);
        (0.0, 0.0)
    } else if reused_scribe && ran_forced {
        let fa_cost = scribe::forced_alignment_cost_usd(transcript.audio_seconds);
        report.billed_audio_seconds = Some(transcript.audio_seconds);
        report.scribe_cost_usd = Some(0.0);
        report.fa_cost_usd = Some(fa_cost);
        report.cost_usd = Some(fa_cost);
        (0.0, fa_cost)
    } else {
        let scribe_cost = scribe::cost_usd_with_keyterms(transcript.audio_seconds, keyterms.len());
        let fa_cost = if ran_forced && !reused_forced_hit {
            scribe::forced_alignment_cost_usd(transcript.audio_seconds)
        } else {
            0.0
        };
        report.billed_audio_seconds = Some(transcript.audio_seconds);
        report.scribe_cost_usd = Some(scribe_cost);
        report.fa_cost_usd = Some(fa_cost);
        report.cost_usd = Some(scribe_cost + fa_cost);
        (scribe_cost, fa_cost)
    };

    report.scribe_raw = Some(transcript.raw.clone());
    if let Some(fa) = forced_alignment.as_ref() {
        report.fa_raw = Some(fa.raw.clone());
    }

    let filtered_scribe_words = word_timing::filter_scribe_words_by_ranges(
        &transcript.words,
        shift,
        &options.excluded_scribe_ranges,
    );
    let filtered_fa = forced_alignment
        .as_ref()
        .map(|fa| scribe::filter_absorbed_alignment(fa, &align_tokens));

    let sweep_mask: Vec<bool> = (0..verses.len())
        .map(|vi| {
            options
                .verse_hints
                .get(vi)
                .is_some_and(scribe::VerseAlignmentHint::is_line_sweep)
        })
        .collect();
    let any_sweep = sweep_mask.iter().any(|&s| s);
    let mut non_sweep_verses = Vec::new();
    let mut non_sweep_to_orig = Vec::new();
    for (vi, text) in verses.iter().enumerate() {
        if !sweep_mask[vi] {
            non_sweep_verses.push(text.clone());
            non_sweep_to_orig.push(vi);
        }
    }

    let scribe_timed = if !any_sweep {
        word_timing::time_words(verses, &filtered_scribe_words, shift, window.is_none())
            .inspect_err(|_| {
                report.error_stage = Some("word_timing".into());
            })?
    } else {
        let non_sweep_timed = if non_sweep_verses.is_empty() {
            None
        } else {
            Some(
                word_timing::time_words(
                    &non_sweep_verses,
                    &filtered_scribe_words,
                    shift,
                    window.is_none(),
                )
                .inspect_err(|_| {
                    report.error_stage = Some("word_timing".into());
                })?,
            )
        };
        word_timing::splice_line_sweep_verses(
            verses,
            &sweep_mask,
            non_sweep_timed,
            &non_sweep_to_orig,
            &filtered_scribe_words,
            shift,
            transcript.audio_seconds,
        )
        .0
    };

    let fa_candidate = filtered_fa.as_ref().and_then(|fa| {
        let fa_words = fa.to_words();
        let (fa_timed, check) = if !any_sweep {
            let fa_timed = word_timing::time_words(verses, &fa_words, shift, false).ok()?;
            let check = word_timing::evaluate_forced_alignment_with_losses(
                verses,
                &fa.words,
                &filtered_scribe_words,
            );
            (fa_timed, check)
        } else {
            let non_sweep_fa = if non_sweep_verses.is_empty() {
                None
            } else {
                Some(word_timing::time_words(&non_sweep_verses, &fa_words, shift, false).ok()?)
            };
            let (fa_timed, sweep_qualities) = word_timing::splice_line_sweep_verses(
                verses,
                &sweep_mask,
                non_sweep_fa,
                &non_sweep_to_orig,
                &filtered_scribe_words,
                shift,
                transcript.audio_seconds,
            );
            let base_check = if non_sweep_verses.is_empty() {
                None
            } else {
                Some(word_timing::evaluate_forced_alignment_with_losses(
                    &non_sweep_verses,
                    &fa.words,
                    &filtered_scribe_words,
                ))
            };
            let check = word_timing::expand_check_with_line_sweeps(
                base_check,
                verses.len(),
                &sweep_qualities,
                &non_sweep_to_orig,
            );
            (fa_timed, check)
        };
        let omitted_repeats = has_omitted_repeats(
            &scribe_timed.suggested_repeats,
            &fa_timed,
            &check,
            &options.verse_hints,
        );
        let accepted = if omitted_repeats {
            crate::log::info(
                "auto timing: Scribe detected omitted repeats in lyrics, keeping Scribe result",
            );
            false
        } else {
            crate::log::info(&format!(
                "auto timing: forced alignment check accepted={} level={} reason={} properly_timed={}/{} anchors={}/{} loss={:.3}",
                check.accepted,
                check.level,
                check.reason,
                check.properly_timed,
                check.total_words,
                check.agreeing_anchors,
                check.shared_anchors,
                fa.loss,
            ));
            check.accepted
        };
        let quality = check.to_json(fa.loss, omitted_repeats, shift);
        let fa_warnings = check.hebrew_warnings();
        report.omitted_repeats = Some(omitted_repeats);
        report.fa_accepted = Some(accepted);
        report.fa_level = quality
            .get("level")
            .and_then(Value::as_str)
            .map(String::from);
        report.fa_reason = quality
            .get("reason")
            .and_then(Value::as_str)
            .map(String::from);
        report.fa_properly_timed = Some(check.properly_timed);
        report.fa_total_words = Some(check.total_words);
        report.fa_shared_anchors = Some(check.shared_anchors);
        report.fa_agreeing_anchors = Some(check.agreeing_anchors);
        report.fa_loss = Some(fa.loss);
        report.fa_median_loss = check.median_loss;
        report.unfitted_verse_count = quality
            .get("unfitted_verses")
            .and_then(Value::as_array)
            .map(Vec::len);
        report.unfitted_line_count = quality
            .get("unfitted_lines")
            .and_then(Value::as_array)
            .map(Vec::len);
        report.fa_quality = Some(quality.clone());
        Some((fa_timed, accepted, quality, fa_warnings))
    });

    let timing_versions = match (&fa_candidate, window) {
        (Some((fa_timed, _, _, _)), None) => Some(json!({
            "forced_alignment": {
                "verses": fa_timed.verses,
                "timings": fa_timed.timings,
                "lines": fa_timed.lines,
            },
            "scribe": {
                "verses": scribe_timed.verses,
                "timings": scribe_timed.timings,
                "lines": scribe_timed.lines,
            },
        })),
        _ => None,
    };

    let forced_alignment_quality = fa_candidate.as_ref().map(|(_, _, q, _)| q.clone());
    let (timing_source, timed) = match fa_candidate {
        Some((fa_timed, true, _, fa_warnings)) => {
            warnings.extend(fa_warnings);
            ("forced_alignment", fa_timed)
        }
        _ => ("scribe", scribe_timed),
    };
    report.timing_source = Some(timing_source.to_string());

    // Layer 1 (Scribe-free): inspect Forced Alignment's own acoustic health. If a cached Layer 2 (Gemini) audit
    // already exists for this exact (singer_sha256, lyrics_sha256), return it immediately; otherwise the frontend
    // triggers `/api/ai/audit-lyrics` right after applying timings so the user sees a live progress update.
    let fa_health = match (filtered_fa.as_ref(), window) {
        (Some(fa), None) => {
            let h = if !any_sweep {
                word_timing::diagnose_forced_alignment(verses, fa)
            } else {
                let base_h = (!non_sweep_verses.is_empty())
                    .then(|| word_timing::diagnose_forced_alignment(&non_sweep_verses, fa));
                word_timing::expand_health_with_line_sweeps(
                    base_h,
                    verses.len(),
                    &non_sweep_to_orig,
                )
            };
            crate::log::info(&format!(
                "auto timing: forced alignment health mismatch={} overall_loss={:.3} properly_timed={}/{} flagged_verses={:?}",
                h.mismatch_detected,
                h.overall_loss,
                h.properly_timed,
                h.total_words,
                h.flagged_verses,
            ));
            report.fa_health_mismatch = Some(h.mismatch_detected);
            report.fa_health_flagged_count = Some(h.flagged_verses.len());
            report.fa_health_overall_loss = Some(h.overall_loss);
            report.fa_health = Some(h.to_json());
            Some(h)
        }
        _ => None,
    };

    let lyrics_audit: Option<gemini_lyrics_audit::LyricsAudit> =
        if fa_health.as_ref().is_some_and(|h| h.mismatch_detected) {
            let cached_audit = match (&singer_sha256, cached) {
                (Some(hash), Some(c)) if clips_match(cached_singer_clip(c), singer_clip) => {
                    try_reuse_lyrics_audit(c, hash, &lyrics_sha256)
                }
                _ => None,
            };
            if cached_audit.is_some() {
                crate::log::info("auto timing: reusing cached Gemini lyrics audit");
            }
            cached_audit
        } else {
            None
        };

    let mut extra = Map::new();
    extra.insert("timing_source".into(), json!(timing_source));
    if let Some(versions) = timing_versions {
        extra.insert("timing_versions".into(), versions);
    }
    if let Some(health) = fa_health.as_ref() {
        extra.insert("fa_health".into(), health.to_json());
    }
    if let Some(audit) = lyrics_audit.as_ref() {
        extra.insert("lyrics_audit".into(), json!(audit));
    }
    if let Some(quality) = forced_alignment_quality {
        extra.insert("forced_alignment_quality".into(), quality);
    }
    if reused_scribe && !ran_forced {
        extra.insert("reused_transcript".into(), json!(true));
    } else if reused_scribe && ran_forced {
        extra.insert("reused_scribe".into(), json!(true));
        extra.insert(
            "usage".into(),
            json!({
                "provider": "elevenlabs",
                "audio_seconds": transcript.audio_seconds,
                "reused_scribe": true,
                "forced_alignment_price_per_hour": scribe::FORCED_ALIGNMENT_PRICE_PER_HOUR_USD,
                "forced_alignment_cost_usd": fa_cost,
                "cost_usd": fa_cost
            }),
        );
    } else {
        let mut usage = json!({
            "provider": "elevenlabs",
            "audio_seconds": transcript.audio_seconds,
            "price_per_hour": scribe::price_per_hour(keyterms.len()),
            "cost_usd": scribe_cost
        });
        if ran_forced && !reused_forced_hit {
            if let Some(obj) = usage.as_object_mut() {
                obj.insert(
                    "forced_alignment_price_per_hour".into(),
                    json!(scribe::FORCED_ALIGNMENT_PRICE_PER_HOUR_USD),
                );
                obj.insert("forced_alignment_cost_usd".into(), json!(fa_cost));
                obj.insert("cost_usd".into(), json!(scribe_cost + fa_cost));
            }
        }
        extra.insert("usage".into(), usage);
    }
    extra.insert("offset_seconds".into(), json!(shift));
    if manual_offset_override {
        extra.insert("manual_offset_override".into(), json!(true));
    }
    if let Some(raw_off) = raw_sync_offset {
        extra.insert("raw_sync_offset_seconds".into(), json!(raw_off));
    }
    // The untouched response, for the studio to save with the song (a single verse's clip is only a piece of the song)
    if window.is_none() {
        let mut stored = json!({
            "provider": "elevenlabs",
            "model_id": "scribe_v2",
            "language_code": language,
            "singer_sha256": singer_sha256,
            "karaoke_sha256": karaoke_sha256,
            "sync_agreement": sync_agreement,
            "offset_seconds": shift,
            "response": transcript.raw
        });
        if manual_offset_override {
            if let Some(obj) = stored.as_object_mut() {
                obj.insert("manual_offset_override".into(), json!(true));
            }
        }
        if let (Some(raw_off), Some(obj)) = (raw_sync_offset, stored.as_object_mut()) {
            obj.insert("raw_sync_offset_seconds".into(), json!(raw_off));
        }
        if let (Some((from, to)), Some(obj)) = (singer_clip, stored.as_object_mut()) {
            obj.insert("singer_clip".into(), json!([from, to]));
        }
        if let (Some(fa), Some(obj)) = (forced_alignment.as_ref(), stored.as_object_mut()) {
            obj.insert("forced_alignment".into(), fa.raw.clone());
            obj.insert(
                "forced_alignment_lyrics_sha256".into(),
                json!(lyrics_sha256),
            );
        }
        if let (Some(audit), Some(obj)) = (lyrics_audit.as_ref(), stored.as_object_mut()) {
            obj.insert("lyrics_audit".into(), json!(audit));
            obj.insert("lyrics_audit_lyrics_sha256".into(), json!(lyrics_sha256));
        }
        extra.insert("transcript".into(), stored);
    }

    report.untimed_verse_count = Some(
        timed
            .timings
            .iter()
            .filter(|t| t.get("start_time").is_none_or(Value::is_null))
            .count(),
    );
    report.suggested_repeat_count = Some(timed.suggested_repeats.len());
    report.result_snapshot = Some(json!({
        "verses": timed.verses,
        "timings": timed.timings,
        "lines": timed.lines,
        "suggested_repeats": timed.suggested_repeats,
        "inserted": timed.inserted,
    }));

    let mut out = word_timing::to_json(timed, extra);
    if let Some(Value::Array(list)) = out.get_mut("warnings") {
        list.splice(0..0, warnings.into_iter().map(Value::from));
        let all_warnings: Vec<String> = list
            .iter()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect();
        report.warning_count = Some(all_warnings.len());
        report.warnings = all_warnings;
    }
    Ok(out)
}

/// Layer 2 (Gemini audio-vs-lyrics audit): compares the singer recording against the song's lyrics when Layer 1
/// (`fa_health.mismatch_detected`) flagged a mismatch. Reuses any cached audit matching `(singer_sha256, lyrics_sha256)`
/// so repeated runs never re-bill.
pub async fn audit_song_lyrics(
    singer: &Path,
    verses: &[String],
    flagged_verses: &[usize],
    cached: Option<&CachedTranscript>,
    meta: SongMeta<'_>,
) -> Result<Map<String, Value>, String> {
    audit_song_lyrics_at(singer, verses, flagged_verses, cached, meta, None).await
}

async fn audit_song_lyrics_at(
    singer: &Path,
    verses: &[String],
    flagged_verses: &[usize],
    cached: Option<&CachedTranscript>,
    meta: SongMeta<'_>,
    gemini_endpoint: Option<(&str, &str)>,
) -> Result<Map<String, Value>, String> {
    let align_text = scribe::alignment_text(verses);
    let lyrics_sha256 = sha256_bytes(align_text.as_bytes());
    let path = singer.to_path_buf();
    let singer_sha256 = tokio::task::spawn_blocking(move || sha256_file(&path))
        .await
        .map_err(|e| e.to_string())??;

    let mut out = Map::new();
    out.insert("lyrics_audit_lyrics_sha256".into(), json!(lyrics_sha256));

    if let Some(cached_audit) =
        cached.and_then(|c| try_reuse_lyrics_audit(c, &singer_sha256, &lyrics_sha256))
    {
        crate::log::info("auto timing: reusing cached Gemini lyrics audit");
        out.insert("lyrics_audit".into(), json!(cached_audit));
        out.insert("reused_audit".into(), json!(true));
        return Ok(out);
    }

    let client = match gemini_endpoint {
        Some((u, k)) => gemini::Client::new_at(u.to_string(), k.to_string()),
        None => {
            let Ok(key) = gemini::api_key() else {
                crate::log::info("auto timing: Gemini lyrics audit unavailable (missing API key)");
                out.insert("reused_audit".into(), json!(false));
                return Ok(out);
            };
            gemini::Client::new(key)
        }
    };

    // If the timing run clipped the singer audio to match a cut karaoke track, audit only that same clipped span
    let audit_clip = cached
        .filter(|c| {
            c.value
                .get("singer_sha256")
                .and_then(Value::as_str)
                .is_some_and(|s| s == singer_sha256)
        })
        .and_then(cached_singer_clip);
    let (_audit_clip_dir, clipped_audit_path) = if let Some((clip_from, clip_to)) = audit_clip {
        let singer_path = singer.to_path_buf();
        let wav = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
            let s = sync::mono_16k(
                &audio::decode(&singer_path).map_err(|e| format!("גרסת הזמר: {}", e))?,
            );
            Ok(sync::wav_clip(&s, clip_from, clip_to))
        })
        .await
        .map_err(|e| e.to_string())??;
        let dir = tempfile::Builder::new()
            .prefix("singalong-audit-clip-")
            .tempdir()
            .map_err(|e| e.to_string())?;
        let path = dir.path().join("singer-clip.wav");
        std::fs::write(&path, wav).map_err(|e| e.to_string())?;
        (Some(dir), Some(path))
    } else {
        (None, None)
    };
    let effective_singer = clipped_audit_path.as_deref().unwrap_or(singer);

    match gemini_lyrics_audit::audit_lyrics_with_client(
        &client,
        effective_singer,
        meta.title,
        meta.artist,
        verses,
        flagged_verses,
    )
    .await
    {
        Ok(outcome) => {
            crate::log::info(&format!(
                "auto timing: Gemini lyrics audit match={} changes={}",
                outcome.audit.overall_match,
                outcome.audit.changes.len(),
            ));
            out.insert("lyrics_audit".into(), json!(outcome.audit));
            out.insert("audit_cost".into(), Value::Object(outcome.cost));
            out.insert("reused_audit".into(), json!(false));
            Ok(out)
        }
        Err(e) => {
            crate::log::info(&format!(
                "auto timing: Gemini lyrics audit unavailable ({})",
                e.0
            ));
            Err(e.0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_raw() -> Value {
        json!({
            "language_code": "eng",
            "audio_duration_secs": 12.0,
            "words": [
                {"text": "Hello", "start": 1.0, "end": 1.4, "type": "word"},
                {"text": "world", "start": 1.5, "end": 1.9, "type": "word"},
                {"text": "again", "start": 2.1, "end": 2.6, "type": "word"}
            ]
        })
    }

    #[test]
    fn reuse_matches_same_hash_and_language() {
        let hash = sha256_bytes(b"singer-bytes");
        let cached = CachedTranscript {
            value: json!({
                "provider": "elevenlabs",
                "model_id": "scribe_v2",
                "language_code": null,
                "singer_sha256": hash,
                "offset_seconds": 0.0,
                "response": sample_raw()
            }),
            allow_legacy_match: false,
        };
        let (t, matched) = try_reuse_transcript(&cached, &hash, None).unwrap();
        assert!(matched);
        assert_eq!(t.words.len(), 3);
        // Different singer bytes -> miss
        assert!(try_reuse_transcript(&cached, &sha256_bytes(b"other"), None).is_none());
        // Different language (e.g. switched to Hebrew) -> miss
        assert!(try_reuse_transcript(&cached, &hash, Some("heb")).is_none());
    }

    #[test]
    fn legacy_transcript_only_reused_when_allowed() {
        let cached_allowed = CachedTranscript {
            value: json!({
                "provider": "elevenlabs",
                "model_id": "scribe_v2",
                "language_code": "heb",
                "offset_seconds": 0.0,
                "response": sample_raw()
            }),
            allow_legacy_match: true,
        };
        let (_, matched) = try_reuse_transcript(&cached_allowed, "any-hash", Some("heb")).unwrap();
        assert!(!matched); // legacy match, not explicit hash match

        let cached_disallowed = CachedTranscript {
            value: cached_allowed.value.clone(),
            allow_legacy_match: false,
        };
        assert!(try_reuse_transcript(&cached_disallowed, "any-hash", Some("heb")).is_none());
    }

    #[test]
    fn reuse_sync_requires_matching_karaoke_hash() {
        let k_hash = sha256_bytes(b"karaoke-bytes");
        let cached = CachedTranscript {
            value: json!({
                "karaoke_sha256": k_hash,
                "offset_seconds": -0.45,
                "sync_agreement": 0.91
            }),
            allow_legacy_match: false,
        };
        assert_eq!(try_reuse_sync(&cached, &k_hash), Some((-0.45, 0.91)));
        assert_eq!(
            try_reuse_sync(&cached, &sha256_bytes(b"different-karaoke")),
            None
        );
    }

    #[tokio::test]
    async fn time_song_reuses_transcript_without_api_call_or_audio_decode() {
        let dir = tempfile::tempdir().unwrap();
        let singer = dir.path().join("singer.mp3");
        let karaoke = dir.path().join("karaoke.mp3");
        // Not valid audio bytes: proves neither audio decode nor Scribe runs when both hashes match
        std::fs::write(&singer, b"fake-singer-audio").unwrap();
        std::fs::write(&karaoke, b"fake-karaoke-audio").unwrap();

        let s_hash = sha256_file(&singer).unwrap();
        let k_hash = sha256_file(&karaoke).unwrap();
        let cached = CachedTranscript {
            value: json!({
                "provider": "elevenlabs",
                "model_id": "scribe_v2",
                "language_code": null,
                "singer_sha256": s_hash,
                "karaoke_sha256": k_hash,
                "sync_agreement": 0.95,
                "offset_seconds": 0.5,
                "response": sample_raw()
            }),
            allow_legacy_match: false,
        };

        let out = time_song(
            &singer,
            Some(&karaoke),
            &["Hello world again".to_string()],
            None,
            Some(&cached),
        )
        .await
        .unwrap();

        assert_eq!(out.get("reused_transcript"), Some(&json!(true)));
        assert!(out.get("usage").is_none());
        assert_eq!(out.get("offset_seconds"), Some(&json!(0.5)));
        let timings = out.get("timings").unwrap().as_array().unwrap();
        assert_eq!(timings.len(), 1);
        // First word "Hello" at 1.0 + 0.5 offset - 0.2 lead = 1.3
        assert_eq!(timings[0].get("start_time"), Some(&json!(1.3)));
        let returned_transcript = out.get("transcript").unwrap();
        assert_eq!(
            returned_transcript.get("singer_sha256"),
            Some(&json!(s_hash))
        );
        assert_eq!(
            returned_transcript.get("karaoke_sha256"),
            Some(&json!(k_hash))
        );
    }

    #[tokio::test]
    async fn time_song_rematches_edited_lyrics_and_upgrades_legacy_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let singer = dir.path().join("singer.mp3");
        std::fs::write(&singer, b"same-singer-audio").unwrap();
        let s_hash = sha256_file(&singer).unwrap();

        // Legacy transcript (no singer_sha256) saved from an earlier version
        let cached = CachedTranscript {
            value: json!({
                "provider": "elevenlabs",
                "model_id": "scribe_v2",
                "language_code": null,
                "offset_seconds": 0.0,
                "response": sample_raw()
            }),
            allow_legacy_match: true,
        };

        // User split the lyrics into two verses
        let out = time_song(
            &singer,
            None,
            &["Hello world".to_string(), "again".to_string()],
            None,
            Some(&cached),
        )
        .await
        .unwrap();

        assert_eq!(out.get("reused_transcript"), Some(&json!(true)));
        assert!(out.get("usage").is_none());
        let timings = out.get("timings").unwrap().as_array().unwrap();
        assert_eq!(timings.len(), 2);
        // Verse 1: "Hello" at 1.0 - 0.2 = 0.8; Verse 2: "again" at 2.1 - 0.2 = 1.9
        assert_eq!(timings[0].get("start_time"), Some(&json!(0.8)));
        assert_eq!(timings[1].get("start_time"), Some(&json!(1.9)));
        // Returned transcript is upgraded with singer_sha256 for future exact matching
        assert_eq!(
            out.get("transcript").and_then(|t| t.get("singer_sha256")),
            Some(&json!(s_hash))
        );
    }

    async fn start_mock_elevenlabs(
        scribe_body: String,
        forced_status: axum::http::StatusCode,
        forced_body: String,
    ) -> String {
        use axum::{routing::post, Router};
        let app = Router::new()
            .route(
                "/v1/speech-to-text",
                post(move || {
                    let body = scribe_body.clone();
                    async move { body }
                }),
            )
            .route(
                "/v1/forced-alignment",
                post(move || {
                    let body = forced_body.clone();
                    async move { (forced_status, body) }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{}", addr)
    }

    #[tokio::test]
    async fn parallel_forced_alignment_wins_when_vast_majority_properly_timed_and_caches() {
        let dir = tempfile::tempdir().unwrap();
        let singer = dir.path().join("singer.mp3");
        std::fs::write(&singer, b"audio-bytes").unwrap();

        let verses = vec!["one two three four five six".to_string()];
        // Scribe mishears "three" completely as "zzz" (so Scribe would interpolate "three" at ~1.9 instead of 2.6)
        let scribe_body = json!({
            "language_code": "eng",
            "audio_duration_secs": 10.0,
            "words": [
                {"text": "one", "start": 1.0, "end": 1.4, "type": "word"},
                {"text": "two", "start": 1.5, "end": 1.9, "type": "word"},
                {"text": "zzz", "start": 2.6, "end": 3.0, "type": "word"},
                {"text": "four", "start": 3.1, "end": 3.5, "type": "word"},
                {"text": "five", "start": 3.6, "end": 4.0, "type": "word"},
                {"text": "six", "start": 4.1, "end": 4.5, "type": "word"}
            ]
        })
        .to_string();
        // Forced alignment gets every word right including "three" at 2.6
        let forced_body = json!({
            "loss": 0.11,
            "words": [
                {"text": "one", "start": 1.0, "end": 1.4, "loss": 0.1},
                {"text": "two", "start": 1.5, "end": 1.9, "loss": 0.1},
                {"text": "three", "start": 2.6, "end": 3.0, "loss": 0.12},
                {"text": "four", "start": 3.1, "end": 3.5, "loss": 0.1},
                {"text": "five", "start": 3.6, "end": 4.0, "loss": 0.1},
                {"text": "six", "start": 4.1, "end": 4.5, "loss": 0.1}
            ]
        })
        .to_string();

        let url = start_mock_elevenlabs(scribe_body, axum::http::StatusCode::OK, forced_body).await;
        let out = time_song_at(
            &singer,
            None,
            &verses,
            None,
            None,
            SongMeta::default(),
            Some((&url, "test-key")),
            None,
        )
        .await
        .unwrap();

        assert_eq!(out.get("timing_source"), Some(&json!("forced_alignment")));
        // "three" got its exact forced-alignment time 2.6 - 0.2 lead = 2.4
        let words = out["lines"][0][0]["words"].as_array().unwrap();
        assert_eq!(words[2]["start_time"], json!(2.4));
        // Both versions are returned so the user can switch back to Scribe without re-transcribing
        let versions = out.get("timing_versions").unwrap();
        assert_eq!(
            versions["forced_alignment"]["lines"][0][0]["words"][2]["start_time"],
            json!(2.4)
        );
        assert!(
            versions["scribe"]["lines"][0][0]["words"][2]["start_time"]
                .as_f64()
                .unwrap()
                < 2.3
        );
        // Combined usage includes both Scribe + Forced Alignment
        let usage = out.get("usage").unwrap();
        assert_eq!(
            usage.get("forced_alignment_price_per_hour"),
            Some(&json!(scribe::FORCED_ALIGNMENT_PRICE_PER_HOUR_USD))
        );
        assert!(
            usage["cost_usd"].as_f64().unwrap()
                > usage["forced_alignment_cost_usd"].as_f64().unwrap()
        );

        // Re-running with the returned cached transcript reuses forced alignment with zero API calls
        let cached = CachedTranscript {
            value: out.get("transcript").unwrap().clone(),
            allow_legacy_match: false,
        };
        let reused = time_song(&singer, None, &verses, None, Some(&cached))
            .await
            .unwrap();
        assert_eq!(reused.get("reused_transcript"), Some(&json!(true)));
        assert_eq!(
            reused.get("timing_source"),
            Some(&json!("forced_alignment"))
        );
        assert_eq!(reused["lines"][0][0]["words"][2]["start_time"], json!(2.4));
        assert!(reused.get("timing_versions").is_some());
    }

    #[tokio::test]
    async fn parallel_forced_alignment_falls_back_to_scribe_on_bad_alignment_or_http_error() {
        let dir = tempfile::tempdir().unwrap();
        let singer = dir.path().join("singer.mp3");
        std::fs::write(&singer, b"audio-bytes").unwrap();

        let verses = vec!["one two three four five six".to_string()];
        let scribe_body = json!({
            "language_code": "eng",
            "audio_duration_secs": 10.0,
            "words": [
                {"text": "one", "start": 1.0, "end": 1.4, "type": "word"},
                {"text": "two", "start": 1.5, "end": 1.9, "type": "word"},
                {"text": "three", "start": 2.0, "end": 2.4, "type": "word"},
                {"text": "four", "start": 2.5, "end": 2.9, "type": "word"},
                {"text": "five", "start": 3.0, "end": 3.4, "type": "word"},
                {"text": "six", "start": 3.5, "end": 3.9, "type": "word"}
            ]
        })
        .to_string();
        // Forced alignment drifted 5 seconds off Scribe's anchors -> must fall back to Scribe
        let bad_forced_body = json!({
            "loss": 0.9,
            "words": [
                {"text": "one", "start": 6.0, "end": 6.4, "loss": 0.9},
                {"text": "two", "start": 6.5, "end": 6.9, "loss": 0.9},
                {"text": "three", "start": 7.0, "end": 7.4, "loss": 0.9},
                {"text": "four", "start": 7.5, "end": 7.9, "loss": 0.9},
                {"text": "five", "start": 8.0, "end": 8.4, "loss": 0.9},
                {"text": "six", "start": 8.5, "end": 8.9, "loss": 0.9}
            ]
        })
        .to_string();

        let url = start_mock_elevenlabs(
            scribe_body.clone(),
            axum::http::StatusCode::OK,
            bad_forced_body,
        )
        .await;
        let out = time_song_at(
            &singer,
            None,
            &verses,
            None,
            None,
            SongMeta::default(),
            Some((&url, "test-key")),
            None,
        )
        .await
        .unwrap();
        assert_eq!(out.get("timing_source"), Some(&json!("scribe")));
        assert_eq!(out["timings"][0]["start_time"], json!(0.8));
        // Even when Scribe was recommended, both versions remain available to switch between
        assert!(out
            .get("timing_versions")
            .and_then(|v| v.get("forced_alignment"))
            .is_some());

        // HTTP 500 on /v1/forced-alignment falls back cleanly to Scribe without charging FA cost
        let err_url = start_mock_elevenlabs(
            scribe_body,
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            r#"{"detail":{"message":"boom"}}"#.to_string(),
        )
        .await;
        let out = time_song_at(
            &singer,
            None,
            &verses,
            None,
            None,
            SongMeta::default(),
            Some((&err_url, "test-key")),
            None,
        )
        .await
        .unwrap();
        assert_eq!(out.get("timing_source"), Some(&json!("scribe")));
        assert!(out["usage"].get("forced_alignment_cost_usd").is_none());
        assert!(out.get("timing_versions").is_none());
        assert!(out.get("forced_alignment_quality").is_none());
        assert!(out["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap_or("").contains("Forced Alignment")));
    }

    #[tokio::test]
    async fn parallel_forced_alignment_keeps_scribe_when_omitted_repeats_are_detected() {
        let dir = tempfile::tempdir().unwrap();
        let singer = dir.path().join("singer.mp3");
        std::fs::write(&singer, b"audio-bytes").unwrap();

        let v1 = "morning light shines across the open window";
        let chorus = "remember to let her into your heart forever";
        let v2 = "evening rain falls quietly along the empty street";
        let mut scribe_words = Vec::new();
        let mut push_phrase = |text: &str, at: f64| {
            for (i, w) in text.split_whitespace().enumerate() {
                let s = at + 0.4 * i as f64;
                scribe_words.push(json!({"text": w, "start": s, "end": s + 0.3, "type": "word"}));
            }
        };
        push_phrase(v1, 1.0);
        push_phrase(chorus, 10.0);
        push_phrase(v2, 20.0);
        push_phrase(chorus, 30.0); // omitted from lyrics!
        let scribe_body = json!({
            "language_code": "eng",
            "audio_duration_secs": 40.0,
            "words": scribe_words
        })
        .to_string();

        // Forced alignment only aligns the 3 written verses (cannot invent the omitted repeat)
        let mut fa_words = Vec::new();
        let mut push_fa = |text: &str, at: f64| {
            for (i, w) in text.split_whitespace().enumerate() {
                let s = at + 0.4 * i as f64;
                fa_words.push(json!({"text": w, "start": s, "end": s + 0.3, "loss": 0.1}));
            }
        };
        push_fa(v1, 1.0);
        push_fa(chorus, 10.0);
        push_fa(v2, 20.0);
        let forced_body = json!({"loss": 0.1, "words": fa_words}).to_string();

        let url = start_mock_elevenlabs(scribe_body, axum::http::StatusCode::OK, forced_body).await;
        let out = time_song_at(
            &singer,
            None,
            &[v1.to_string(), chorus.to_string(), v2.to_string()],
            None,
            None,
            SongMeta::default(),
            Some((&url, "test-key")),
            None,
        )
        .await
        .unwrap();
        assert_eq!(out.get("timing_source"), Some(&json!("scribe")));
        assert_eq!(out["verses"].as_array().unwrap().len(), 3);
        assert_eq!(out["suggested_repeats"].as_array().unwrap().len(), 1);
        assert_eq!(
            out["forced_alignment_quality"]["reason"],
            json!("omitted_repeats")
        );
    }

    #[tokio::test]
    async fn reused_scribe_runs_only_forced_alignment_when_lyrics_change() {
        use axum::{routing::post, Router};
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };

        let dir = tempfile::tempdir().unwrap();
        let singer = dir.path().join("singer.mp3");
        std::fs::write(&singer, b"audio-bytes").unwrap();

        let scribe_calls = Arc::new(AtomicUsize::new(0));
        let fa_calls = Arc::new(AtomicUsize::new(0));
        let sc_counter = scribe_calls.clone();
        let fa_counter = fa_calls.clone();

        let scribe_body = json!({
            "language_code": "eng",
            "audio_duration_secs": 30.0,
            "words": [
                {"text": "one", "start": 1.0, "end": 1.4, "type": "word"},
                {"text": "two", "start": 1.5, "end": 1.9, "type": "word"},
                {"text": "three", "start": 2.0, "end": 2.4, "type": "word"},
                {"text": "four", "start": 2.5, "end": 2.9, "type": "word"},
                {"text": "five", "start": 3.0, "end": 3.4, "type": "word"},
                {"text": "six", "start": 3.5, "end": 3.9, "type": "word"}
            ]
        })
        .to_string();
        let fa_body = json!({
            "loss": 0.1,
            "words": [
                {"text": "one", "start": 1.0, "end": 1.4, "loss": 0.1},
                {"text": "two", "start": 1.5, "end": 1.9, "loss": 0.1},
                {"text": "three", "start": 2.0, "end": 2.4, "loss": 0.1},
                {"text": "four", "start": 2.5, "end": 2.9, "loss": 0.1},
                {"text": "five", "start": 3.0, "end": 3.4, "loss": 0.1},
                {"text": "six", "start": 3.5, "end": 3.9, "loss": 0.1}
            ]
        })
        .to_string();

        let app = Router::new()
            .route(
                "/v1/speech-to-text",
                post(move || {
                    let body = scribe_body.clone();
                    let counter = sc_counter.clone();
                    async move {
                        counter.fetch_add(1, Ordering::SeqCst);
                        body
                    }
                }),
            )
            .route(
                "/v1/forced-alignment",
                post(move || {
                    let body = fa_body.clone();
                    let counter = fa_counter.clone();
                    async move {
                        counter.fetch_add(1, Ordering::SeqCst);
                        body
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        // Run 1: two verses -> both Scribe and Forced Alignment run
        let initial_verses = vec!["one two three".to_string(), "four five six".to_string()];
        let first = time_song_at(
            &singer,
            None,
            &initial_verses,
            None,
            None,
            SongMeta::default(),
            Some((&url, "test-key")),
            None,
        )
        .await
        .unwrap();
        assert_eq!(scribe_calls.load(Ordering::SeqCst), 1);
        assert_eq!(fa_calls.load(Ordering::SeqCst), 1);
        assert_eq!(first["forced_alignment_quality"]["level"], json!("good"));

        // Run 2: user deletes verse 2 and retimes -> Scribe is reused from cache (0 calls), ONLY Forced Alignment runs!
        let cached = CachedTranscript {
            value: first.get("transcript").unwrap().clone(),
            allow_legacy_match: false,
        };
        let shorter_verses = vec!["one two three".to_string()];
        let second = time_song_at(
            &singer,
            None,
            &shorter_verses,
            None,
            Some(&cached),
            SongMeta::default(),
            Some((&url, "test-key")),
            None,
        )
        .await
        .unwrap();
        assert_eq!(scribe_calls.load(Ordering::SeqCst), 1);
        assert_eq!(fa_calls.load(Ordering::SeqCst), 2);
        assert_eq!(second.get("reused_scribe"), Some(&json!(true)));
        assert!(second.get("reused_transcript").is_none());
        assert_eq!(second["usage"]["reused_scribe"], json!(true));
        assert_eq!(
            second["usage"]["cost_usd"],
            second["usage"]["forced_alignment_cost_usd"]
        );
        assert_eq!(
            second.get("timing_source"),
            Some(&json!("forced_alignment"))
        );
        assert!(second.get("timing_versions").is_some());

        // Run 3: retime again with the SAME deleted-verse lyrics -> neither API runs!
        let cached_after_delete = CachedTranscript {
            value: second.get("transcript").unwrap().clone(),
            allow_legacy_match: false,
        };
        let third = time_song_at(
            &singer,
            None,
            &shorter_verses,
            None,
            Some(&cached_after_delete),
            SongMeta::default(),
            Some((&url, "test-key")),
            None,
        )
        .await
        .unwrap();
        assert_eq!(scribe_calls.load(Ordering::SeqCst), 1);
        assert_eq!(fa_calls.load(Ordering::SeqCst), 2);
        assert_eq!(third.get("reused_transcript"), Some(&json!(true)));
        assert!(third.get("usage").is_none());
        assert!(third.get("timing_versions").is_some());
    }

    #[tokio::test]
    async fn forced_alignment_ignores_bogus_scribe_repeat_overlapping_timed_verses() {
        let dir = tempfile::tempdir().unwrap();
        let singer = dir.path().join("singer.mp3");
        std::fs::write(&singer, b"audio-bytes").unwrap();

        // Verse 1 uses invented Bet-language words that Scribe mishears as Verse 2's words,
        // triggering a bogus suggested_repeat over Verse 1's exact time span.
        let bet_chorus = "a-ba-ni-bi o-bo-he-bev a-ba-ni-bi o-bo-he-bev o-bo-te-bech";
        let real_verse = "morning light shines across the open window";
        let mut scribe_words = Vec::new();
        let mut push_sc = |text: &str, at: f64| {
            for (i, w) in text.split_whitespace().enumerate() {
                let s = at + 0.5 * i as f64;
                scribe_words.push(json!({"text": w, "start": s, "end": s + 0.4, "type": "word"}));
            }
        };
        // Scribe mishears the Bet-language verse at 1.0..4.5 as if it were the real_verse!
        push_sc(real_verse, 1.0);
        push_sc(real_verse, 10.0);
        let scribe_body = json!({
            "language_code": "eng",
            "audio_duration_secs": 20.0,
            "words": scribe_words
        })
        .to_string();

        // Forced alignment cleanly aligns both written verses at 1.0..4.5 and 10.0..13.5
        let mut fa_words = Vec::new();
        let mut push_fa = |text: &str, at: f64| {
            for (i, w) in text.split_whitespace().enumerate() {
                let s = at + 0.5 * i as f64;
                fa_words.push(json!({"text": w, "start": s, "end": s + 0.4, "loss": 0.2}));
            }
        };
        push_fa(bet_chorus, 1.0);
        push_fa(real_verse, 10.0);
        let forced_body = json!({"loss": 0.2, "words": fa_words}).to_string();

        let url = start_mock_elevenlabs(scribe_body, axum::http::StatusCode::OK, forced_body).await;
        let out = time_song_at(
            &singer,
            None,
            &[bet_chorus.to_string(), real_verse.to_string()],
            None,
            None,
            SongMeta::default(),
            Some((&url, "test-key")),
            None,
        )
        .await
        .unwrap();
        assert_eq!(out.get("timing_source"), Some(&json!("forced_alignment")));
        assert_eq!(out["forced_alignment_quality"]["accepted"], json!(true));
        assert_eq!(out["forced_alignment_quality"]["level"], json!("good"));
        assert_eq!(
            out["forced_alignment_quality"]["verses"][0]["status"],
            json!("good")
        );
    }

    #[tokio::test]
    async fn parallel_forced_alignment_keeps_scribe_when_minified_verse_expansion_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let singer = dir.path().join("singer.wav");
        std::fs::write(&singer, b"RIFF0000WAVE").unwrap();

        let v1 = "one two three four five six";
        let full_chorus = "alpha beta gamma delta\nepsilon zeta eta theta\niota kappa lambda mu";
        let v2 = "seven eight nine ten eleven twelve";
        let minified = "alpha beta gamma delta...";

        let mut scribe_words = Vec::new();
        let mut push_sc = |text: &str, at: f64| {
            for (i, w) in text.split_whitespace().enumerate() {
                let s = at + 0.5 * i as f64;
                scribe_words.push(json!({"text": w, "start": s, "end": s + 0.4, "type": "word"}));
            }
        };
        push_sc(v1, 1.0);
        push_sc(full_chorus, 10.0);
        push_sc(v2, 20.0);
        push_sc(full_chorus, 30.0);
        let scribe_body = json!({
            "language_code": "eng",
            "audio_duration_secs": 45.0,
            "words": scribe_words
        })
        .to_string();

        // Even if FA aligns all written words at plausible times (and stretches v2/minified),
        // the replace_verse expansion must disqualify FA and fall back to Scribe.
        let mut fa_words = Vec::new();
        let mut push_fa = |text: &str, at: f64| {
            for (i, w) in text.split_whitespace().enumerate() {
                let s = at + 0.5 * i as f64;
                fa_words.push(json!({"text": w, "start": s, "end": s + 0.4, "loss": 0.2}));
            }
        };
        push_fa(v1, 1.0);
        push_fa(full_chorus, 10.0);
        push_fa(v2, 20.0);
        push_fa(minified, 30.0);
        let forced_body = json!({"loss": 0.2, "words": fa_words}).to_string();

        let url = start_mock_elevenlabs(scribe_body, axum::http::StatusCode::OK, forced_body).await;
        let out = time_song_at(
            &singer,
            None,
            &[
                v1.to_string(),
                full_chorus.to_string(),
                v2.to_string(),
                minified.to_string(),
            ],
            None,
            None,
            SongMeta::default(),
            Some((&url, "test-key")),
            None,
        )
        .await
        .unwrap();

        assert_eq!(out.get("timing_source"), Some(&json!("scribe")));
        assert_eq!(out["forced_alignment_quality"]["accepted"], json!(false));
        assert_eq!(
            out["forced_alignment_quality"]["reason"],
            json!("omitted_repeats")
        );
        let reps = out["suggested_repeats"].as_array().unwrap();
        assert_eq!(reps.len(), 1);
        assert_eq!(reps[0]["replace_verse"], json!(3));
        assert_eq!(reps[0]["source_verse"], json!(1));
        assert_eq!(reps[0]["text"], json!(full_chorus));
    }

    #[tokio::test]
    async fn mismatch_triggers_gemini_audit_once_and_caches_in_transcript() {
        use axum::{
            extract::State,
            http::{HeaderMap, StatusCode},
            routing::{delete, post},
            Router,
        };
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };

        let dir = tempfile::tempdir().unwrap();
        let singer = dir.path().join("singer.mp3");
        std::fs::write(&singer, b"audio-bytes").unwrap();

        let verses = vec![
            "one two three four five".to_string(),
            "six seven eight nine ten".to_string(),
        ];
        let scribe_body = json!({
            "language_code": "eng",
            "audio_duration_secs": 20.0,
            "words": [
                {"text": "one", "start": 1.0, "end": 1.4, "type": "word"},
                {"text": "two", "start": 1.5, "end": 1.9, "type": "word"},
                {"text": "three", "start": 2.0, "end": 2.4, "type": "word"},
                {"text": "four", "start": 2.5, "end": 2.9, "type": "word"},
                {"text": "five", "start": 3.0, "end": 3.4, "type": "word"}
            ]
        })
        .to_string();
        // Verse 2 collapsed with high loss -> triggers Layer 1 mismatch_detected = true
        let broken_forced_body = json!({
            "loss": 5.1,
            "words": [
                {"text": "one", "start": 1.0, "end": 1.4, "loss": 0.4},
                {"text": "two", "start": 1.5, "end": 1.9, "loss": 0.4},
                {"text": "three", "start": 2.0, "end": 2.4, "loss": 0.4},
                {"text": "four", "start": 2.5, "end": 2.9, "loss": 0.4},
                {"text": "five", "start": 3.0, "end": 3.4, "loss": 0.4},
                {"text": "six", "start": 4.0, "end": 4.001, "loss": 9.1},
                {"text": "seven", "start": 4.0, "end": 4.001, "loss": 9.2},
                {"text": "eight", "start": 4.0, "end": 4.001, "loss": 9.3},
                {"text": "nine", "start": 4.0, "end": 4.001, "loss": 9.4},
                {"text": "ten", "start": 4.0, "end": 4.001, "loss": 9.5}
            ]
        })
        .to_string();

        let el_url = start_mock_elevenlabs(scribe_body, StatusCode::OK, broken_forced_body).await;

        let gemini_calls = Arc::new(AtomicUsize::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let g_base = format!("http://{}", listener.local_addr().unwrap());
        let g_state = (g_base.clone(), gemini_calls.clone());
        let g_app = Router::new()
            .route(
                "/upload/v1beta/files",
                post(|State((base, _)): State<(String, Arc<AtomicUsize>)>| async move {
                    let mut h = HeaderMap::new();
                    h.insert("x-goog-upload-url", format!("{}/up", base).parse().unwrap());
                    (StatusCode::OK, h, "{}")
                }),
            )
            .route(
                "/up",
                post(|| async move {
                    let mut h = HeaderMap::new();
                    h.insert("x-goog-upload-status", "final".parse().unwrap());
                    (
                        StatusCode::OK,
                        h,
                        r#"{"file":{"name":"files/a1","uri":"https://mock/files/a1","mimeType":"audio/mpeg","state":"ACTIVE"}}"#,
                    )
                }),
            )
            .route(
                "/v1beta/models/{m}",
                post(|State((_, calls)): State<(String, Arc<AtomicUsize>)>| async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    let answer = json!({
                        "overall_match": "major_mismatch",
                        "summary_he": "בית 2 לא מושר בהקלטה.",
                        "matching_verses": [1],
                        "changes": [{
                            "title_he": "מחיקת בית 2",
                            "kind": "delete",
                            "from_verse": 2,
                            "to_verse": 2,
                            "proposed_verses": [],
                            "notes_he": ""
                        }]
                    })
                    .to_string();
                    json!({
                        "candidates": [{"finishReason": "STOP", "content": {"parts": [{"text": answer}]}}],
                        "usageMetadata": {"promptTokenCount": 2000, "candidatesTokenCount": 200, "thoughtsTokenCount": 100, "totalTokenCount": 2300}
                    })
                    .to_string()
                }),
            )
            .route("/v1beta/files/{id}", delete(|| async { (StatusCode::OK, "{}") }))
            .with_state(g_state);
        tokio::spawn(async move { axum::serve(listener, g_app).await.unwrap() });

        let out = time_song_at(
            &singer,
            None,
            &verses,
            None,
            None,
            SongMeta {
                title: Some("Test Song"),
                artist: None,
            },
            Some((&el_url, "el-key")),
            Some((&g_base, "g-key")),
        )
        .await
        .unwrap();

        // Layer 1 flags the mismatch immediately without blocking on a fresh Gemini call
        assert_eq!(out["fa_health"]["mismatch_detected"], json!(true));
        assert_eq!(out["fa_health"]["flagged_verses"], json!([1]));
        assert!(out.get("lyrics_audit").is_none());
        assert_eq!(gemini_calls.load(Ordering::SeqCst), 0);

        // Layer 2 follow-up endpoint runs Gemini once and returns audit + hash + cost
        let audit_out = audit_song_lyrics_at(
            &singer,
            &verses,
            &[1],
            None,
            SongMeta {
                title: Some("Test Song"),
                artist: None,
            },
            Some((&g_base, "g-key")),
        )
        .await
        .unwrap();
        assert_eq!(
            audit_out["lyrics_audit"]["overall_match"],
            json!("major_mismatch")
        );
        assert_eq!(
            audit_out["lyrics_audit"]["changes"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(audit_out["reused_audit"], json!(false));
        assert!(audit_out.get("audit_cost").is_some());
        assert_eq!(gemini_calls.load(Ordering::SeqCst), 1);

        // Merging the audit into the saved transcript lets both time_song_at and audit_song_lyrics_at
        // reuse it with ZERO additional Gemini calls
        let mut stored_transcript = out["transcript"].clone();
        stored_transcript["lyrics_audit"] = audit_out["lyrics_audit"].clone();
        stored_transcript["lyrics_audit_lyrics_sha256"] =
            audit_out["lyrics_audit_lyrics_sha256"].clone();
        let cached = CachedTranscript {
            value: stored_transcript,
            allow_legacy_match: false,
        };
        let reused = time_song_at(
            &singer,
            None,
            &verses,
            None,
            Some(&cached),
            SongMeta::default(),
            Some((&el_url, "el-key")),
            Some((&g_base, "g-key")),
        )
        .await
        .unwrap();
        assert_eq!(
            reused["lyrics_audit"]["overall_match"],
            json!("major_mismatch")
        );
        assert!(reused.get("audit_cost").is_none());

        let reused_audit = audit_song_lyrics_at(
            &singer,
            &verses,
            &[1],
            Some(&cached),
            SongMeta::default(),
            Some((&g_base, "g-key")),
        )
        .await
        .unwrap();
        assert_eq!(reused_audit["reused_audit"], json!(true));
        assert!(reused_audit.get("audit_cost").is_none());
        assert_eq!(gemini_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn telemetry_report_captures_success_and_fa_fallback_details() {
        let dir = tempfile::tempdir().unwrap();
        let singer = dir.path().join("singer.mp3");
        std::fs::write(&singer, b"audio-bytes").unwrap();
        let verses = vec!["hello world again".to_string()];
        let scribe_body = json!({
            "language_code": "eng",
            "audio_duration_secs": 10.0,
            "words": [
                {"text": "hello", "start": 1.0, "end": 1.4, "type": "word"},
                {"text": "world", "start": 1.5, "end": 1.9, "type": "word"},
                {"text": "again", "start": 2.0, "end": 2.5, "type": "word"}
            ]
        })
        .to_string();
        let fa_body = json!({
            "loss": 0.25,
            "words": [
                {"text": "hello", "start": 1.0, "end": 1.4, "loss": 0.2},
                {"text": "world", "start": 1.5, "end": 1.9, "loss": 0.25},
                {"text": "again", "start": 2.0, "end": 2.5, "loss": 0.3}
            ]
        })
        .to_string();

        // 1. Clean success path: both raw responses + quality + health recorded
        let ok_url =
            start_mock_elevenlabs(scribe_body.clone(), axum::http::StatusCode::OK, fa_body).await;
        let mut ok_report = telemetry::TimingPipelineReport::default();
        let ok_out = time_song_at_report(
            &singer,
            None,
            &verses,
            None,
            None,
            SongMeta::default(),
            &TimingOptions::default(),
            Some((&ok_url, "test-key")),
            None,
            &mut ok_report,
        )
        .await
        .unwrap();
        assert_eq!(ok_out["timing_source"], json!("forced_alignment"));
        assert_eq!(ok_report.scribe_http_status, Some(200));
        assert_eq!(ok_report.fa_http_status, Some(200));
        assert_eq!(ok_report.timing_source.as_deref(), Some("forced_alignment"));
        assert_eq!(ok_report.fa_accepted, Some(true));
        assert_eq!(ok_report.fa_level.as_deref(), Some("good"));
        assert_eq!(ok_report.untimed_verse_count, Some(0));
        assert!(ok_report.scribe_raw.is_some());
        assert!(ok_report.fa_raw.is_some());
        assert!(ok_report.fa_quality.is_some());
        assert!(ok_report.fa_health.is_some());
        assert!(ok_report.result_snapshot.is_some());
        let expected_scribe = scribe::cost_usd_with_keyterms(10.0, ok_report.keyterms_count);
        let expected_fa = scribe::forced_alignment_cost_usd(10.0);
        assert_eq!(ok_report.billed_audio_seconds, Some(10.0));
        assert_eq!(ok_report.scribe_cost_usd, Some(expected_scribe));
        assert_eq!(ok_report.fa_cost_usd, Some(expected_fa));
        assert_eq!(ok_report.cost_usd, Some(expected_scribe + expected_fa));

        // 1b. Cached reuse: both Scribe and FA reused at $0 cost
        let cached = CachedTranscript {
            value: ok_out["transcript"].clone(),
            allow_legacy_match: false,
        };
        let mut cached_report = telemetry::TimingPipelineReport::default();
        let _ = time_song_at_report(
            &singer,
            None,
            &verses,
            None,
            Some(&cached),
            SongMeta::default(),
            &TimingOptions::default(),
            Some((&ok_url, "test-key")),
            None,
            &mut cached_report,
        )
        .await
        .unwrap();
        assert!(cached_report.reused_scribe);
        assert!(cached_report.reused_forced);
        assert_eq!(cached_report.billed_audio_seconds, Some(0.0));
        assert_eq!(cached_report.scribe_cost_usd, Some(0.0));
        assert_eq!(cached_report.fa_cost_usd, Some(0.0));
        assert_eq!(cached_report.cost_usd, Some(0.0));

        // 2. FA fails with HTTP 403 while Scribe succeeds: fallback recorded with raw FA HTTP error
        let fallback_url = start_mock_elevenlabs(
            scribe_body,
            axum::http::StatusCode::FORBIDDEN,
            r#"{"detail":{"status":"missing_permissions","message":"no forced alignment"}}"#.into(),
        )
        .await;
        let mut fb_report = telemetry::TimingPipelineReport::default();
        let fb_out = time_song_at_report(
            &singer,
            None,
            &verses,
            None,
            None,
            SongMeta::default(),
            &TimingOptions::default(),
            Some((&fallback_url, "test-key")),
            None,
            &mut fb_report,
        )
        .await
        .unwrap();
        assert_eq!(fb_out["timing_source"], json!("scribe"));
        assert_eq!(fb_report.scribe_http_status, Some(200));
        assert_eq!(fb_report.fa_http_status, Some(403));
        assert!(fb_report.fa_error.is_some());
        assert!(fb_report
            .fa_error_body
            .as_deref()
            .is_some_and(|b| b.contains("missing_permissions")));
        assert!(fb_report.scribe_raw.is_some());
        assert!(fb_report.fa_raw.is_none());
        assert_eq!(fb_report.billed_audio_seconds, Some(10.0));
        assert_eq!(fb_report.scribe_cost_usd, Some(expected_scribe));
        assert_eq!(fb_report.fa_cost_usd, Some(0.0));
        assert_eq!(fb_report.cost_usd, Some(expected_scribe));
    }

    #[test]
    fn karaoke_singer_clip_computes_overlap_and_ignores_minor_margins() {
        // Same-span tracks (offset < 1s) -> no clip
        assert_eq!(karaoke_singer_clip(-0.45, 0.95, 200.0, 200.0), None);
        // Low sync agreement -> never clip
        assert_eq!(karaoke_singer_clip(-30.0, 0.3, 120.0, 200.0), None);
        // Both start and end cut off karaoke (karaoke is [30s, 150s] of a 200s singer)
        assert_eq!(
            karaoke_singer_clip(-30.0, 0.9, 120.0, 200.0),
            Some((29.75, 150.25))
        );
        // End-only cut off karaoke (karaoke is [0s, 110s] of a 200s singer)
        assert_eq!(
            karaoke_singer_clip(0.0, 0.9, 110.0, 200.0),
            Some((0.0, 110.25))
        );
        // Start-only cut off karaoke (karaoke is [20s, 200s] of a 200s singer)
        assert_eq!(
            karaoke_singer_clip(-20.0, 0.9, 180.0, 200.0),
            Some((19.75, 200.0))
        );
    }

    #[tokio::test]
    async fn two_versions_cut_karaoke_clips_singer_before_scribe_and_forced_alignment() {
        use axum::{routing::post, Router};
        use std::sync::{Arc, Mutex};

        // Synthetic click track: 60s full singer, karaoke cut to [15s, 45s] (30s long)
        let mut times = Vec::new();
        let mut t = 0.3;
        let mut n = 42u32;
        while t < 59.0 {
            times.push(t);
            n = n.wrapping_mul(1103515245).wrapping_add(12345);
            t += 0.2 + (n >> 16) as f64 % 600.0 / 1000.0;
        }
        let make_clicks = |ts: &[f64], secs: f64| -> Vec<f32> {
            let mut x = vec![0.0f32; (secs * sync::RATE as f64) as usize];
            for (idx, &at_sec) in ts.iter().enumerate() {
                let at = (at_sec * sync::RATE as f64) as usize;
                for k in 0..400 {
                    if at + k < x.len() {
                        x[at + k] = ((k as f32 * (0.3 + 0.05 * (idx % 7) as f32)).sin())
                            * (1.0 - k as f32 / 400.0);
                    }
                }
            }
            x
        };
        let singer_samples = make_clicks(&times, 60.0);
        let karaoke_times: Vec<f64> = times
            .iter()
            .filter(|&&ts| (15.0..=45.0).contains(&ts))
            .map(|&ts| ts - 15.0)
            .collect();
        let karaoke_samples = make_clicks(&karaoke_times, 30.0);

        let dir = tempfile::tempdir().unwrap();
        let singer_path = dir.path().join("singer.wav");
        let karaoke_path = dir.path().join("karaoke.wav");
        let full_singer_wav = sync::wav_clip(&singer_samples, 0.0, 60.0);
        std::fs::write(&singer_path, &full_singer_wav).unwrap();
        std::fs::write(&karaoke_path, sync::wav_clip(&karaoke_samples, 0.0, 30.0)).unwrap();

        let scribe_bytes = Arc::new(Mutex::new(Vec::<usize>::new()));
        let fa_bytes = Arc::new(Mutex::new(Vec::<usize>::new()));
        let sb = scribe_bytes.clone();
        let fb = fa_bytes.clone();

        // Mock returns timestamps in clip coordinates (starting at 1.25s into the ~30.5s clip, which is ~16.0s in singer = ~1.0s in karaoke)
        let scribe_body = json!({
            "language_code": "eng",
            "audio_duration_secs": 30.5,
            "words": [
                {"text": "one", "start": 1.25, "end": 1.65, "type": "word"},
                {"text": "two", "start": 1.75, "end": 2.15, "type": "word"},
                {"text": "three", "start": 2.25, "end": 2.65, "type": "word"},
                {"text": "four", "start": 2.75, "end": 3.15, "type": "word"},
                {"text": "five", "start": 3.25, "end": 3.65, "type": "word"},
                {"text": "six", "start": 3.75, "end": 4.15, "type": "word"}
            ]
        })
        .to_string();
        let fa_body = json!({
            "loss": 0.12,
            "words": [
                {"text": "one", "start": 1.25, "end": 1.65, "loss": 0.1},
                {"text": "two", "start": 1.75, "end": 2.15, "loss": 0.1},
                {"text": "three", "start": 2.25, "end": 2.65, "loss": 0.1},
                {"text": "four", "start": 2.75, "end": 3.15, "loss": 0.1},
                {"text": "five", "start": 3.25, "end": 3.65, "loss": 0.1},
                {"text": "six", "start": 3.75, "end": 4.15, "loss": 0.1}
            ],
            "characters": []
        })
        .to_string();

        let app = Router::new()
            .route(
                "/v1/speech-to-text",
                post(move |body: axum::body::Bytes| {
                    let sb = sb.clone();
                    let body_out = scribe_body.clone();
                    async move {
                        sb.lock().unwrap().push(body.len());
                        (
                            [(axum::http::header::CONTENT_TYPE, "application/json")],
                            body_out,
                        )
                    }
                }),
            )
            .route(
                "/v1/forced-alignment",
                post(move |body: axum::body::Bytes| {
                    let fb = fb.clone();
                    let body_out = fa_body.clone();
                    async move {
                        fb.lock().unwrap().push(body.len());
                        (
                            [(axum::http::header::CONTENT_TYPE, "application/json")],
                            body_out,
                        )
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let url = format!("http://{}", addr);

        let verses = vec!["one two three".to_string(), "four five six".to_string()];
        let out = time_song_at(
            &singer_path,
            Some(&karaoke_path),
            &verses,
            None,
            None,
            SongMeta::default(),
            Some((&url, "test-key")),
            None,
        )
        .await
        .unwrap();

        // Both Scribe and FA must have received the ~30.5s clipped WAV, far smaller than the 60s singer WAV
        let s_sent = scribe_bytes.lock().unwrap()[0];
        let f_sent = fa_bytes.lock().unwrap()[0];
        assert!(
            s_sent < full_singer_wav.len() * 2 / 3,
            "Scribe received {} bytes vs full {} bytes",
            s_sent,
            full_singer_wav.len()
        );
        assert!(
            f_sent < full_singer_wav.len() * 2 / 3,
            "FA received {} bytes vs full {} bytes",
            f_sent,
            full_singer_wav.len()
        );

        // Word "one" was at 1.25s in the clip starting at ~14.75s -> ~16.0s in singer -> ~1.0s in karaoke -> 0.8s with 0.2s lead
        assert_eq!(out["timing_source"], json!("forced_alignment"));
        let start = out["timings"][0]["start_time"].as_f64().unwrap();
        assert!((start - 0.8).abs() < 0.05, "expected ~0.8s, got {}", start);

        // Stored transcript preserves singer_clip and shifted raw timestamps so review_from_transcript reproduces timings
        let stored = &out["transcript"];
        let clip = stored["singer_clip"].as_array().unwrap();
        assert!((clip[0].as_f64().unwrap() - 14.75).abs() < 0.05);
        assert!((clip[1].as_f64().unwrap() - 45.25).abs() < 0.05);
        let review = review_from_transcript(&verses, stored).unwrap();
        let rev_start = review["timing_versions"]["forced_alignment"]["timings"][0]["start_time"]
            .as_f64()
            .unwrap();
        assert!((rev_start - start).abs() < 0.01);
    }

    #[tokio::test]
    async fn alignment_hints_absorb_echoes_sweep_vocalizations_and_exclude_scribe_ranges() {
        use axum::{extract::Multipart, routing::post, Router};
        use std::sync::{Arc, Mutex};

        let dir = tempfile::tempdir().unwrap();
        let singer = dir.path().join("singer.wav");
        std::fs::write(&singer, b"audio-bytes").unwrap();

        let captured_fa_text = Arc::new(Mutex::new(String::new()));
        let captured_clone = captured_fa_text.clone();

        // Verse 1: "אני אוהב אותך" (1..2.5s) + delayed echo "אוהב אותך" (3..4s)
        // Verse 2: "לה לה לה" (line_sweep: 6..10s, Scribe hears 7 "לה"s from 6.5..9.5s)
        // Verse 3: "שלום עולם יפה" (12..13.5s)
        let scribe_body = json!({
            "language_code": "heb",
            "audio_duration_secs": 15.0,
            "words": [
                {"text": "אני", "start": 1.0, "end": 1.4, "type": "word"},
                {"text": "אוהב", "start": 1.5, "end": 1.9, "type": "word"},
                {"text": "אותך", "start": 2.0, "end": 2.4, "type": "word"},
                {"text": "אוהב", "start": 3.0, "end": 3.4, "type": "word"},
                {"text": "אותך", "start": 3.5, "end": 3.9, "type": "word"},
                {"text": "לה", "start": 6.5, "end": 6.8, "type": "word"},
                {"text": "לה", "start": 7.0, "end": 7.3, "type": "word"},
                {"text": "לה", "start": 7.5, "end": 7.8, "type": "word"},
                {"text": "לה", "start": 8.0, "end": 8.3, "type": "word"},
                {"text": "לה", "start": 8.5, "end": 8.8, "type": "word"},
                {"text": "לה", "start": 9.0, "end": 9.5, "type": "word"},
                {"text": "שלום", "start": 12.0, "end": 12.4, "type": "word"},
                {"text": "עולם", "start": 12.5, "end": 12.9, "type": "word"},
                {"text": "יפה", "start": 13.0, "end": 13.5, "type": "word"}
            ]
        })
        .to_string();

        // FA receives: "אני אוהב אותך אוהב אותך שלום עולם יפה" (echo absorbed, line_sweep excluded!)
        let fa_body = json!({
            "loss": 0.2,
            "words": [
                {"text": "אני", "start": 1.0, "end": 1.4, "loss": 0.2},
                {"text": "אוהב", "start": 1.5, "end": 1.9, "loss": 0.2},
                {"text": "אותך", "start": 2.0, "end": 2.4, "loss": 0.2},
                {"text": "אוהב", "start": 3.0, "end": 3.4, "loss": 0.2},
                {"text": "אותך", "start": 3.5, "end": 3.9, "loss": 0.2},
                {"text": "שלום", "start": 12.0, "end": 12.4, "loss": 0.2},
                {"text": "עולם", "start": 12.5, "end": 12.9, "loss": 0.2},
                {"text": "יפה", "start": 13.0, "end": 13.5, "loss": 0.2}
            ]
        })
        .to_string();

        let app = Router::new()
            .route(
                "/v1/speech-to-text",
                post({
                    let body = scribe_body.clone();
                    move |_req: axum::body::Bytes| {
                        let body = body.clone();
                        async move { body }
                    }
                }),
            )
            .route(
                "/v1/forced-alignment",
                post(move |mut mp: Multipart| {
                    let captured = captured_clone.clone();
                    let body = fa_body.clone();
                    async move {
                        while let Ok(Some(field)) = mp.next_field().await {
                            if field.name() == Some("text") {
                                if let Ok(txt) = field.text().await {
                                    *captured.lock().unwrap() = txt;
                                }
                            }
                        }
                        body
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let verses = vec![
            "אני אוהב אותך".to_string(),
            "לה לה לה".to_string(),
            "שלום עולם יפה".to_string(),
        ];
        let opts = TimingOptions {
            verse_hints: vec![
                scribe::VerseAlignmentHint {
                    alignment_text: Some("אני אוהב אותך [אוהב אותך]".into()),
                    timing_mode: None,
                },
                scribe::VerseAlignmentHint {
                    alignment_text: None,
                    timing_mode: Some("line_sweep".into()),
                },
                scribe::VerseAlignmentHint::default(),
            ],
            excluded_scribe_ranges: vec![(2.9, 4.1)],
            offset_override: None,
        };

        let mut report = telemetry::TimingPipelineReport::default();
        let out = time_song_at_report(
            &singer,
            None,
            &verses,
            None,
            None,
            SongMeta::default(),
            &opts,
            Some((&url, "test-key")),
            None,
            &mut report,
        )
        .await
        .unwrap();

        // FA received the sponge tokens for Verse 1 and skipped Verse 2 (line_sweep) completely
        assert_eq!(
            *captured_fa_text.lock().unwrap(),
            "אני אוהב אותך אוהב אותך שלום עולם יפה"
        );
        assert_eq!(out["timing_source"], json!("forced_alignment"));
        assert_eq!(out["fa_health"]["mismatch_detected"], json!(false));
        assert_eq!(out["forced_alignment_quality"]["level"], json!("good"));

        // Verse 1 display text & word count stay clean (3 words, anchored on lead 0.8..2.6, echo discarded!)
        let v1_words = out["lines"][0][0]["words"].as_array().unwrap();
        assert_eq!(v1_words.len(), 3);
        assert_eq!(v1_words[0]["start_time"], json!(0.8));
        assert_eq!(v1_words[2]["start_time"], json!(1.8));

        // Verse 2 (line_sweep) tightened to Scribe's vocalization activity [6.3..9.5] and swept evenly across 3 "לה"s
        assert_eq!(out["timings"][1]["start_time"], json!(6.3));
        assert_eq!(out["timings"][1]["end_time"], json!(9.5));
        let v2_words = out["lines"][1][0]["words"].as_array().unwrap();
        assert_eq!(v2_words.len(), 3);
        assert_eq!(v2_words[0]["start_time"], json!(6.3));
        assert_eq!(v2_words[2]["end_time"], json!(9.5));
        assert_eq!(
            out["forced_alignment_quality"]["verses"][1]["reason"],
            json!("line_sweep")
        );

        // Verse 3 cleanly aligned at 11.8
        assert_eq!(out["timings"][2]["start_time"], json!(11.8));
    }
}
