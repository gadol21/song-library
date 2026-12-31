//! Deterministic, Gemini-free song-preparation MCP tools so external agents (such as Antigravity `agy`)
//! can drive the full Sing-Along Studio preparation pipeline using their own LLM reasoning, web search,
//! audio listening, and image generation without calling the app's paid Gemini API endpoints.
//!
//! Exposes 11 primitives wired into `mcp.rs`:
//! - `fetch_web_page`: browser-UA HTML fetcher with Hebrew charset decoding (`gemini_lyrics::fetch_page_text`)
//! - `search_youtube`: ranked singer/karaoke or custom YouTube search (`karaoke_search`)
//! - `download_youtube_audio`: downloads YouTube audio via managed `yt-dlp` into a scratch folder
//! - `trim_audio`: non-destructive MP3 trimming (`audio::trim_to_mp3`) into a new scratch file
//! - `time_song`: ElevenLabs Scribe + Forced Alignment + Layer 1 diagnostics with `$0` transcript caching, `[absorbed]` echoes, and `line_sweep` mode
//! - `inspect_verse_timing`: `$0` per-verse FA vs. Scribe timestamps, losses, active hints, and raw Scribe words
//! - `exclude_scribe_ranges`: `$0` Scribe echo/ad-lib time-range filter + local timing/anchor recompute
//! - `choose_timing_source`: `$0` global and per-verse FA vs. Scribe selection on a timing session
//! - `remove_vocals`: background 2-stem MDX-Net vocal removal through `vocal_queue` (polled via `get_job_status`)
//! - `get_song_assets`: inspects an existing library song's local media paths, lyrics, and saved alignment hints
//! - `save_song`: saves or updates a song (word timings, audio, background, review banner, BPM, live SSE)

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use crate::agent_diagnostics::{evaluate_timing, expand_minified_verses, TimingDiagnostics};
use crate::agent_sessions::{
    self, AgentSession, AgentStepEntry, AiReviewDetails, CostBreakdown, PinningConfig,
    SongStateSnapshot,
};
use crate::karaoke_search::{self, Kind};
use crate::live_events::{self, LiveEvent};
use crate::scribe::{self, VerseAlignmentHint};
use crate::song::{self, Song, Verse};
use crate::song_agent::{
    build_verses_from_timing, extract_youtube_video_id, inspect_verses_report,
    patch_windowed_verse_timing, split_lyrics_into_verses,
};
use crate::{
    audio, auto_timing, background, gemini_lyrics, jobs, py, storage, telemetry, theme, upscale,
    vocal_queue, youtube,
};

const TIMING_SESSION_TTL: Duration = Duration::from_secs(6 * 60 * 60);
const MAX_TIMING_SESSIONS: usize = 64;
const MIN_TRIM_KEPT_SECONDS: f64 = 5.0;
const DEFAULT_FETCH_MAX_CHARS: usize = 20_000;
const DEFAULT_YOUTUBE_LIMIT: usize = 8;

static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(1);
static TIMING_SEQ: AtomicU64 = AtomicU64::new(1);

// ---------------------------------------------------------------- scratch directory

fn scratch_dir() -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join("singalong-mcp-scratch");
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create MCP scratch folder: {}", e))?;
    Ok(dir)
}

fn next_scratch_path(prefix: &str, suffix: &str, ext: &str) -> Result<PathBuf, String> {
    let dir = scratch_dir()?;
    let seq = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
    let stamp = (py::time_now() * 1000.0) as u64;
    let safe_suffix: String = suffix
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(32)
        .collect();
    let filename = if safe_suffix.is_empty() {
        format!("{}-{}-{}{}", prefix, stamp, seq, ext)
    } else {
        format!("{}-{}-{}-{}{}", prefix, safe_suffix, stamp, seq, ext)
    };
    Ok(dir.join(filename))
}

// ---------------------------------------------------------------- timing session store

#[derive(Clone)]
struct TimingSession {
    verses: Vec<String>,
    verse_hints: Vec<VerseAlignmentHint>,
    excluded_scribe_ranges: Vec<(f64, f64)>,
    built_verses: Vec<Verse>,
    last_timing: Map<String, Value>,
    diagnostics: TimingDiagnostics,
    singer_path: PathBuf,
    karaoke_path: Option<PathBuf>,
    singer_duration: Option<f64>,
    karaoke_duration: Option<f64>,
    two_versions: bool,
    updated_at: Instant,
}

static TIMING_SESSIONS: Mutex<Option<HashMap<String, TimingSession>>> = Mutex::new(None);

fn next_timing_id() -> String {
    let seq = TIMING_SEQ.fetch_add(1, Ordering::Relaxed);
    let stamp = (py::time_now() * 1000.0) as u64;
    format!("timing-{}-{}", stamp, seq)
}

fn with_timing_sessions<R>(f: impl FnOnce(&mut HashMap<String, TimingSession>) -> R) -> R {
    let mut guard = TIMING_SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    map.retain(|_, s| s.updated_at.elapsed() < TIMING_SESSION_TTL);
    f(map)
}

fn store_timing_session(id: String, session: TimingSession) {
    with_timing_sessions(|map| {
        if map.len() >= MAX_TIMING_SESSIONS && !map.contains_key(&id) {
            if let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, s)| s.updated_at)
                .map(|(k, _)| k.clone())
            {
                map.remove(&oldest_key);
            }
        }
        map.insert(id, session);
    });
}

fn get_timing_session(id: &str) -> Option<TimingSession> {
    with_timing_sessions(|map| map.get(id).cloned())
}

fn scribe_preview_text(last_timing: &Map<String, Value>) -> String {
    let Some(words) = last_timing
        .get("transcript")
        .and_then(|t| t.get("response"))
        .and_then(|r| r.get("words"))
        .and_then(Value::as_array)
    else {
        return String::new();
    };
    let mut out = String::new();
    let mut last_bucket: Option<i64> = None;
    for w in words {
        if w.get("type").and_then(Value::as_str) == Some("spacing") {
            continue;
        }
        let Some(text) = w.get("text").and_then(Value::as_str) else {
            continue;
        };
        if let Some(start) = w.get("start").and_then(Value::as_f64) {
            let bucket = (start / 15.0).floor() as i64;
            if last_bucket != Some(bucket) {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&format!("[{:.1}s] ", start));
                last_bucket = Some(bucket);
            }
        }
        out.push_str(text);
        out.push(' ');
        if out.len() > 2600 {
            out.push_str("...");
            break;
        }
    }
    out.trim().to_string()
}

// ---------------------------------------------------------------- argument helpers

fn str_arg(args: &Map<String, Value>, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

fn req_str_arg(args: &Map<String, Value>, key: &str) -> Result<String, String> {
    str_arg(args, key).ok_or_else(|| format!("Missing required parameter '{}'", key))
}

fn bool_arg(args: &Map<String, Value>, key: &str) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn str_list_arg(args: &Map<String, Value>, key: &str) -> Vec<String> {
    args.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn is_light_hex(hex: &str) -> bool {
    let (r, g, b) = theme::hex_to_rgb(hex);
    0.2126 * r as f64 + 0.7152 * g as f64 + 0.0722 * b as f64 >= 128.0
}

fn recommended_background_tone(text_color: &str) -> &'static str {
    if is_light_hex(text_color) {
        "dark"
    } else {
        "light"
    }
}

fn strip_file_uri(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("file://") {
        // Handle Windows file:///C:/... -> C:/... while keeping Unix file:///home/... -> /home/...
        let bytes = rest.as_bytes();
        if bytes.len() >= 3
            && bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':'
        {
            return rest[1..].to_string();
        }
        return rest.to_string();
    }
    trimmed.to_string()
}

fn read_local_file(path_str: &str, label: &str) -> Result<(Vec<u8>, String), String> {
    let normalized = strip_file_uri(path_str);
    let path = Path::new(&normalized);
    if !path.is_file() {
        return Err(format!("{} file not found: {}", label, normalized));
    }
    let bytes = std::fs::read(path)
        .map_err(|e| format!("Failed to read {} file '{}': {}", label, normalized, e))?;
    if bytes.is_empty() {
        return Err(format!("{} file is empty: {}", label, normalized));
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()))
        .unwrap_or_else(|| ".mp3".into());
    Ok((bytes, ext))
}

/// Extract cleaned and ellipsis-expanded verse strings from either `verses` (array) or `lyrics` (string).
/// Returns `Ok(None)` when neither parameter was provided.
fn parse_verses_arg(args: &Map<String, Value>) -> Result<Option<(Vec<String>, usize)>, String> {
    let raw_verses: Option<Vec<String>> =
        if let Some(arr) = args.get("verses").and_then(Value::as_array) {
            let cleaned: Vec<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(gemini_lyrics::clean_lyrics)
                .filter(|v| !v.is_empty())
                .collect();
            if cleaned.is_empty() {
                return Err("'verses' array must contain at least one non-empty verse".into());
            }
            Some(cleaned)
        } else if let Some(raw_lyrics) = str_arg(args, "lyrics") {
            let split = split_lyrics_into_verses(&raw_lyrics);
            if split.is_empty() {
                return Err("'lyrics' must contain at least one non-empty verse".into());
            }
            Some(split)
        } else {
            None
        };

    Ok(raw_verses.map(|v| {
        let (expanded, expanded_list) = expand_minified_verses(&v);
        (expanded, expanded_list.len())
    }))
}

/// Apply optional `alignment_hints` array entries onto `base_hints` (resizing to `verses.len()`),
/// validating every `verse_index`, `alignment_text`, and `timing_mode`.
fn apply_alignment_hints_arg(
    args: &Map<String, Value>,
    verses: &[String],
    base_hints: &[VerseAlignmentHint],
) -> Result<Vec<VerseAlignmentHint>, String> {
    let mut next = base_hints.to_vec();
    next.resize(verses.len(), VerseAlignmentHint::default());
    let Some(raw) = args.get("alignment_hints") else {
        return Ok(next);
    };
    let arr = raw.as_array().ok_or_else(|| {
        "'alignment_hints' must be an array of per-verse hint objects".to_string()
    })?;
    for item in arr {
        let v_num = item
            .get("verse_index")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .ok_or_else(|| {
                "Each entry in 'alignment_hints' requires a 1-based integer 'verse_index'"
                    .to_string()
            })?;
        if v_num == 0 || v_num > verses.len() {
            return Err(format!(
                "Invalid alignment_hints verse_index {} (song has {} verses)",
                v_num,
                verses.len()
            ));
        }
        let vi = v_num - 1;
        let has_align = item.get("alignment_text").is_some();
        let has_mode = item.get("timing_mode").is_some();
        if !has_align && !has_mode {
            return Err(format!(
                "alignment_hints entry for verse {} must specify 'alignment_text' and/or 'timing_mode'",
                v_num
            ));
        }
        if let Some(raw_align) = item.get("alignment_text") {
            if raw_align.is_null() {
                next[vi].alignment_text = None;
            } else {
                let s = raw_align.as_str().ok_or_else(|| {
                    format!("alignment_text for verse {} must be a string", v_num)
                })?;
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    next[vi].alignment_text = None;
                } else {
                    scribe::validate_alignment_text(&verses[vi], trimmed)
                        .map_err(|e| format!("Verse {}: {}", v_num, e))?;
                    next[vi].alignment_text = Some(trimmed.to_string());
                }
            }
        }
        if let Some(raw_mode) = item.get("timing_mode") {
            if raw_mode.is_null() {
                next[vi].timing_mode = None;
            } else {
                let mode = raw_mode
                    .as_str()
                    .ok_or_else(|| format!("timing_mode for verse {} must be a string", v_num))?;
                match mode {
                    "line_sweep" => next[vi].timing_mode = Some("line_sweep".into()),
                    "word" | "" => next[vi].timing_mode = None,
                    other => {
                        return Err(format!(
                            "Invalid timing_mode '{}' for verse {} (expected 'word' or 'line_sweep')",
                            other, v_num
                        ));
                    }
                }
            }
        }
    }
    Ok(next)
}

/// Parse an array of `{start, end}` karaoke-timeline spans, sorted by start time.
fn parse_ranges_array(arr: &[Value]) -> Result<Vec<(f64, f64)>, String> {
    let mut parsed = Vec::with_capacity(arr.len());
    for item in arr {
        let start = item.get("start").and_then(Value::as_f64);
        let end = item.get("end").and_then(Value::as_f64);
        match (start, end) {
            (Some(s), Some(e)) if s.is_finite() && e.is_finite() && s >= 0.0 && e > s => {
                parsed.push((s, e));
            }
            _ => {
                return Err(
                    "Each range must have finite numbers 'start' >= 0 and 'end' > start".into(),
                );
            }
        }
    }
    parsed.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    Ok(parsed)
}

async fn probe_duration_opt(path: PathBuf) -> Option<f64> {
    let dur = tokio::task::spawn_blocking(move || audio::probe_duration(&path))
        .await
        .ok()
        .unwrap_or(0.0);
    (dur.is_finite() && dur > 0.0).then_some(py::round_to(dur, 2))
}

// ---------------------------------------------------------------- MCP tool schemas

pub(crate) fn prep_tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "fetch_web_page",
            "description": "Fetch a web page as plain text using Sing-Along Studio's browser headers and Hebrew charset detection (same scraper used for Shironet, Tab4u, Genius, etc.). Ideal after web search to read lyrics pages without copyright recitation issues.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "HTTP or HTTPS URL to download and extract readable text from" },
                    "max_chars": { "type": "integer", "description": "Maximum characters to return (default: 20000, range 500–100000)" }
                },
                "required": ["url"]
            }
        }),
        json!({
            "name": "search_youtube",
            "description": "Search YouTube for singer or karaoke video candidates (free YouTube Data API with automatic yt-dlp fallback; zero Gemini cost). Use kind='singer' or kind='karaoke' with title+artist for ranked results, or kind='custom' with a free-form query.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["singer", "karaoke", "custom"], "description": "Search mode: 'singer' (original artist recording), 'karaoke' (instrumental), or 'custom' (free-form query)" },
                    "title": { "type": "string", "description": "Song title (required for kind='singer' or 'karaoke')" },
                    "artist": { "type": "string", "description": "Artist name (required for kind='singer' or 'karaoke')" },
                    "query": { "type": "string", "description": "Custom YouTube search query (required for kind='custom')" },
                    "request": { "type": "string", "description": "Optional user guidance hint for ranked search (e.g. 'acoustic', 'live')" },
                    "limit": { "type": "integer", "description": "Maximum candidates to return (default: 8, max: 20)" }
                }
            }
        }),
        json!({
            "name": "download_youtube_audio",
            "description": "Download a YouTube video's audio as a 192 kbps MP3 into a local scratch folder using Sing-Along Studio's managed yt-dlp + YouTube cookies. Returns the local file path and duration so you can listen via read_file, trim, or time it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "Full YouTube URL (provide either url or video_id)" },
                    "video_id": { "type": "string", "description": "11-character YouTube video ID (alternative to url)" }
                }
            }
        }),
        json!({
            "name": "trim_audio",
            "description": "Non-destructively trim spoken intros, skits, or long outros off an audio file and write a new 192 kbps MP3 to the scratch folder (the original file is never overwritten, so subsequent trims from the original never compound).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "input_path": { "type": "string", "description": "Absolute local path to the untrimmed source audio file" },
                    "from_seconds": { "type": "number", "description": "New start time in seconds (default: 0.0)" },
                    "to_seconds": { "type": "number", "description": "Optional new end time in seconds (omit to keep until end; kept audio must be >= 5s)" }
                },
                "required": ["input_path"]
            }
        }),
        json!({
            "name": "time_song",
            "description": "Run ElevenLabs Scribe v2 + Forced Alignment word timing and Layer 1 diagnostics (zero Gemini API calls). Stores full word-level timings under a returned timing_id for save_song / choose_timing_source. Automatically reuses cached Scribe transcripts at $0 when re-timing after lyrics or alignment_hints edits (pass timing_id or song_id). Supports per-verse alignment_hints ([absorbed] echo sponge tokens or timing_mode='line_sweep' for concise repeating vocalizations like 'לה לה לה'), excluded_scribe_ranges, and single-verse windowed retiming (scope='verse').",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "scope": { "type": "string", "enum": ["full", "verse"], "description": "Timing scope: 'full' (default) or 'verse' (requires timing_id, verse_index, window_start, window_end)" },
                    "singer_file_path": { "type": "string", "description": "Absolute local path to the singer audio file (optional if reusing timing_id or song_id)" },
                    "karaoke_file_path": { "type": "string", "description": "Optional absolute local path to the karaoke audio file (for two_versions acoustic sync)" },
                    "verses": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Ordered array of verse texts (alternative to lyrics; Hebrew niqqud stripped and ellipsis choruses auto-expanded)"
                    },
                    "lyrics": { "type": "string", "description": "Full lyrics separated by blank lines between verses (alternative to verses)" },
                    "alignment_hints": {
                        "type": "array",
                        "description": "Optional per-verse alignment overrides decoupling displayed lyrics from Forced Alignment without changing what appears on screen",
                        "items": {
                            "type": "object",
                            "properties": {
                                "verse_index": { "type": "integer", "description": "1-based verse number" },
                                "alignment_text": {
                                    "type": "string",
                                    "description": "Alignment-only text with [bracketed] sponge tokens to absorb unwritten delayed echoes/second voices (e.g. 'אני אוהב אותך [אוהב אותך]'). Non-bracketed words must match displayed words in order. Pass empty string to clear."
                                },
                                "timing_mode": {
                                    "type": "string",
                                    "enum": ["word", "line_sweep"],
                                    "description": "Set 'line_sweep' for concise repeating vocalizations ('לה לה לה...') or 'word' (default) to reset"
                                }
                            },
                            "required": ["verse_index"]
                        }
                    },
                    "excluded_scribe_ranges": {
                        "type": "array",
                        "description": "Optional karaoke-timeline {start, end} spans to exclude from Scribe matching (replaces session ranges; pass [] to clear)",
                        "items": {
                            "type": "object",
                            "properties": {
                                "start": { "type": "number", "description": "Start time in karaoke seconds" },
                                "end": { "type": "number", "description": "End time in karaoke seconds" }
                            },
                            "required": ["start", "end"]
                        }
                    },
                    "timing_id": { "type": "string", "description": "Existing timing_id to reuse its cached Scribe transcript ($0) or run scope='verse'" },
                    "song_id": { "type": "string", "description": "Existing library song_id to reuse its saved audio/transcript cache and saved alignment hints" },
                    "verse_index": { "type": "integer", "description": "1-based verse index (required when scope='verse')" },
                    "verse_text": { "type": "string", "description": "Optional updated text for verse_index when scope='verse'" },
                    "window_start": { "type": "number", "description": "Window start in seconds (required when scope='verse')" },
                    "window_end": { "type": "number", "description": "Window end in seconds (required when scope='verse')" },
                    "title": { "type": "string", "description": "Optional song title for telemetry/metadata" },
                    "artist": { "type": "string", "description": "Optional artist name for telemetry/metadata" }
                }
            }
        }),
        json!({
            "name": "inspect_verse_timing",
            "description": "Inspect word-by-word Forced Alignment vs. Scribe timestamps, losses, active alignment hints, excluded Scribe ranges, and all raw Scribe heard words around 1-based verse number(s) on an existing timing_id at $0 cost. Use whenever Layer 1 flags a verse or you suspect a delayed echo, repeating vocalization ('לה לה לה'), or drifted line.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "timing_id": { "type": "string", "description": "Timing session ID returned by time_song" },
                    "verses": {
                        "type": "array",
                        "items": { "type": "integer" },
                        "description": "1-based verse numbers to inspect (max 6 per call)"
                    },
                    "margin_seconds": { "type": "number", "description": "Extra seconds before/after each verse window for raw Scribe words (default: 4.0, max: 15.0)" }
                },
                "required": ["timing_id", "verses"]
            }
        }),
        json!({
            "name": "exclude_scribe_ranges",
            "description": "Exclude specific karaoke-timeline time spans (e.g. delayed second-voice echoes or ad-libs seen in inspect_verse_timing) from the cached Scribe transcript on an existing timing_id and recompute Scribe timing & FA anchor checks locally at $0 cost (0 ElevenLabs API calls).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "timing_id": { "type": "string", "description": "Timing session ID returned by time_song" },
                    "ranges": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "start": { "type": "number", "description": "Start time in karaoke seconds" },
                                "end": { "type": "number", "description": "End time in karaoke seconds" }
                            },
                            "required": ["start", "end"]
                        }
                    },
                    "replace": {
                        "type": "boolean",
                        "description": "If true, replace previously excluded ranges (pass ranges=[] with replace=true to clear). Defaults to false (append)."
                    }
                },
                "required": ["timing_id", "ranges"]
            }
        }),
        json!({
            "name": "choose_timing_source",
            "description": "Select Forced Alignment or Scribe globally and/or override individual verses on an existing timing_id at $0 cost (no ElevenLabs call). When fa_accepted=true, keep default_source='forced_alignment' and use verse_overrides only for specific unfitted/untimed verses rather than downgrading the whole song to 'scribe'. Returns updated Layer 1 diagnostics.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "timing_id": { "type": "string", "description": "Timing session ID returned by time_song" },
                    "default_source": { "type": "string", "enum": ["forced_alignment", "scribe"], "description": "Global timing source to use across verses" },
                    "verse_overrides": {
                        "type": "array",
                        "description": "Optional per-verse timing source overrides",
                        "items": {
                            "type": "object",
                            "properties": {
                                "verse_index": { "type": "integer", "description": "1-based verse index" },
                                "source": { "type": "string", "enum": ["forced_alignment", "scribe"] }
                            },
                            "required": ["verse_index", "source"]
                        }
                    }
                },
                "required": ["timing_id", "default_source"]
            }
        }),
        json!({
            "name": "remove_vocals",
            "description": "Queue local 2-stem MDX-Net vocal removal on an audio file (strictly serialized via Sing-Along Studio's vocal queue so parallel work never overloads CPU/GPU). Returns a job_id; poll with get_job_status until state == 'done', then read result.karaoke_file_path.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "audio_file_path": { "type": "string", "description": "Absolute local path to the singer audio file to strip vocals from (optional if song_id is provided)" },
                    "song_id": { "type": "string", "description": "Optional existing library song_id whose saved singer audio should be used" }
                }
            }
        }),
        json!({
            "name": "get_song_assets",
            "description": "Get local file paths and metadata for an existing song in the library (audio_path, singer_path, background_path, transcript_path, text_color, theme, lyrics, saved alignment_hints) so you can inspect, audit, re-time, or regenerate a background for it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "song_id": { "type": "string", "description": "Song ID (slug)" }
                },
                "required": ["song_id"]
            }
        }),
        json!({
            "name": "save_song",
            "description": "Create a new song or update an existing song in the Sing-Along Studio library. Persists word-timed verses (including any alignment_text / timing_mode hints) and cached transcript from timing_id (or plain lyrics), singer/karaoke audio files, normalized 16:9 background image, Studio Review Banner metadata, enqueues BPM detection, and refreshes the live UI via SSE. For new songs, omit text_color to receive Studio's randomized dark text_color (contrasting with the white lyric pill) and recommended_background_tone ('light'), then attach the generated background image via a follow-up save_song(song_id, background_image_path) call.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "song_id": { "type": "string", "description": "Existing song ID to update (omit to create a new song)" },
                    "title": { "type": "string", "description": "Song title (required when creating a new song)" },
                    "artist": { "type": "string", "description": "Artist name (required when creating a new song)" },
                    "audio_mode": { "type": "string", "enum": ["singer_only", "two_versions"], "description": "Audio mode ('singer_only' for vocal-removed singer track, 'two_versions' for separate karaoke + singer)" },
                    "timing_id": { "type": "string", "description": "Timing session ID from time_song / choose_timing_source carrying full word-level timings and cached transcript" },
                    "lyrics": { "type": "string", "description": "Plain lyrics fallback when saving without timing_id (verses separated by blank lines)" },
                    "verses": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Plain verse array fallback when saving without timing_id"
                    },
                    "singer_file_path": { "type": "string", "description": "Absolute local path to the singer audio file (defaults to timing_id's singer file when omitted)" },
                    "karaoke_file_path": { "type": "string", "description": "Absolute local path to the karaoke/instrumental audio file (defaults to timing_id's karaoke file in two_versions mode)" },
                    "youtube_url": { "type": "string", "description": "Optional YouTube URL for the karaoke track" },
                    "singer_youtube_url": { "type": "string", "description": "Optional YouTube URL for the singer track" },
                    "background_image_path": { "type": "string", "description": "Optional absolute local path to a PNG/JPEG background image (normalized, automatically upscaled locally from 1K to crisp 2K 2720x1530 via Real-ESRGAN ONNX when <1920px wide, saved as the song's AI background, sets theme='ai', and refreshes Studio via SSE)" },
                    "upscale_background": { "type": "boolean", "description": "Locally upscale 1K backgrounds (<1920px wide) to 2K (2720x1530) via Real-ESRGAN ONNX at $0 cost (default: true)" },
                    "text_color": { "type": "string", "description": "Optional #RRGGBB lyrics text color. Omit on new songs to auto-assign Studio's randomized dark text color (matching song_agent and contrasting with the white lyric pill); existing songs preserve their current text_color when omitted." },
                    "ai_review_status": { "type": "string", "enum": ["needs_review", "needs_attention", "approved"], "description": "Review badge in Studio (default: 'needs_review'; use 'needs_attention' when escalating unresolved issues)" },
                    "summary_he": { "type": "string", "description": "Short Hebrew summary shown in Studio's Review Banner" },
                    "notes_for_reviewer_he": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional Hebrew pointers for the human reviewer"
                    },
                    "issues_he": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional Hebrew list of unresolved issues (when ai_review_status='needs_attention')"
                    },
                    "suggested_user_actions_he": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional Hebrew suggested actions for the user (when ai_review_status='needs_attention')"
                    },
                    "initial_lyrics": { "type": "string", "description": "Optional original lyrics before edits so Studio's Review Banner can display a lyrics diff" },
                    "allow_blocking_issues": { "type": "boolean", "description": "Override the blocking-diagnostics guard when saving with ai_review_status='needs_review' (default: false; prefer fixing issues or using ai_review_status='needs_attention')" }
                }
            }
        }),
        json!({
            "name": "colab_batch_gpu",
            "description": "Manage Sing-Along Studio's connected Google Colab GPU runtime for multi-song MCP batches. Call with action='start' before launching a 2+ song batch to arm the batch GPU lease lazily (no Colab VM boots until the first remove_vocals or 1K->2K background upscale job runs, and an idle VM auto-stops after 5 minutes while preserving the lease across waves). ALWAYS call action='stop' as soon as all workers finish so any active Colab runtime is deleted immediately.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["start", "stop", "status"], "description": "'start' arms the Colab GPU batch lease lazily (boots on first GPU job, auto-stops after 5 min idle across waves), 'stop' releases the lease and deletes any active runtime immediately, 'status' returns connection & runtime state." }
                },
                "required": ["action"]
            }
        }),
    ]
}

// ---------------------------------------------------------------- tool dispatch

/// Returns `Some(Result)` if `name` is one of the deterministic prep tools, or `None` if unknown here.
pub(crate) async fn try_call_prep_tool(
    name: &str,
    args: &Map<String, Value>,
) -> Option<Result<Value, String>> {
    match name {
        "fetch_web_page" => Some(tool_fetch_web_page(args).await),
        "search_youtube" => Some(tool_search_youtube(args).await),
        "download_youtube_audio" => Some(tool_download_youtube_audio(args).await),
        "trim_audio" => Some(tool_trim_audio(args).await),
        "time_song" => Some(tool_time_song(args).await),
        "inspect_verse_timing" => Some(tool_inspect_verse_timing(args)),
        "exclude_scribe_ranges" => Some(tool_exclude_scribe_ranges(args).await),
        "choose_timing_source" => Some(tool_choose_timing_source(args)),
        "remove_vocals" => Some(tool_remove_vocals(args).await),
        "get_song_assets" => Some(tool_get_song_assets(args).await),
        "save_song" => Some(tool_save_song(args).await),
        "colab_batch_gpu" => Some(tool_colab_batch_gpu(args).await),
        _ => None,
    }
}

async fn tool_colab_batch_gpu(args: &Map<String, Value>) -> Result<Value, String> {
    let action = req_str_arg(args, "action")?;
    match action.as_str() {
        "start" => Ok(crate::colab::mcp_batch_start().await),
        "stop" => Ok(crate::colab::mcp_batch_stop().await),
        "status" => Ok(crate::colab::status_json()),
        other => Err(format!(
            "Invalid colab_batch_gpu action '{}' (expected 'start', 'stop', or 'status')",
            other
        )),
    }
}

async fn tool_fetch_web_page(args: &Map<String, Value>) -> Result<Value, String> {
    let url = req_str_arg(args, "url")?;
    let max_chars = args
        .get("max_chars")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(DEFAULT_FETCH_MAX_CHARS);
    let (final_url, text, truncated) = gemini_lyrics::fetch_page_text(&url, max_chars).await?;
    let char_count = text.chars().count();
    Ok(json!({
        "url": url,
        "final_url": final_url,
        "char_count": char_count,
        "truncated": truncated,
        "text": text,
    }))
}

async fn tool_search_youtube(args: &Map<String, Value>) -> Result<Value, String> {
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).clamp(1, 20))
        .unwrap_or(DEFAULT_YOUTUBE_LIMIT);
    let kind_str = str_arg(args, "kind").unwrap_or_else(|| {
        if str_arg(args, "query").is_some() {
            "custom".into()
        } else {
            "singer".into()
        }
    });
    let candidates = match kind_str.as_str() {
        "custom" => {
            let query = req_str_arg(args, "query")?;
            karaoke_search::search_custom(&query, limit)
                .await
                .map_err(|e| e.0)?
        }
        "singer" | "karaoke" => {
            let title = req_str_arg(args, "title")?;
            let artist = req_str_arg(args, "artist")?;
            let request = str_arg(args, "request").unwrap_or_default();
            let kind = if kind_str == "karaoke" {
                Kind::Karaoke
            } else {
                Kind::Singer
            };
            karaoke_search::find_candidates(kind, &title, &artist, &request, limit)
                .await
                .map_err(|e| e.0)?
        }
        other => {
            return Err(format!(
                "Invalid kind '{}': expected 'singer', 'karaoke', or 'custom'",
                other
            ));
        }
    };
    let list: Vec<Value> = candidates.iter().map(|c| c.to_json()).collect();
    Ok(json!({
        "kind": kind_str,
        "count": list.len(),
        "candidates": list,
    }))
}

async fn tool_download_youtube_audio(args: &Map<String, Value>) -> Result<Value, String> {
    let url = if let Some(u) = str_arg(args, "url") {
        u
    } else if let Some(vid) = str_arg(args, "video_id") {
        format!("https://www.youtube.com/watch?v={}", vid)
    } else {
        return Err("Provide either 'url' or 'video_id'".into());
    };
    let video_id = str_arg(args, "video_id").or_else(|| extract_youtube_video_id(&url));
    let (bytes, info) = match youtube::download_audio_mp3(&url).await {
        Ok(res) => res,
        Err(e) => {
            if youtube::is_bot_check_error(&e.0) {
                return Err(format!(
                    "[YOUTUBE_BOT_CHECK] {}. Ask the user to sign in to YouTube inside Sing-Along Studio (or update cookies.txt), then retry.",
                    e.0
                ));
            }
            return Err(e.0);
        }
    };
    let suffix = video_id.as_deref().unwrap_or("audio");
    let out_path = next_scratch_path("yt", suffix, ".mp3")?;
    let bytes_len = bytes.len();
    let write_path = out_path.clone();
    tokio::task::spawn_blocking(move || std::fs::write(&write_path, &bytes))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("Failed to write downloaded MP3: {}", e))?;
    let duration_seconds = probe_duration_opt(out_path.clone()).await;
    Ok(json!({
        "path": out_path.to_string_lossy(),
        "video_id": video_id,
        "url": url,
        "title": info.title,
        "duration_seconds": duration_seconds,
        "bytes": bytes_len,
    }))
}

async fn tool_trim_audio(args: &Map<String, Value>) -> Result<Value, String> {
    let input_str = req_str_arg(args, "input_path")?;
    let input_path = PathBuf::from(&input_str);
    if !input_path.is_file() {
        return Err(format!("Source audio file not found: {}", input_str));
    }
    let from_seconds = args
        .get("from_seconds")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.0);
    let to_seconds = args
        .get("to_seconds")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0);
    if let Some(to) = to_seconds {
        if to - from_seconds < MIN_TRIM_KEPT_SECONDS {
            return Err(format!(
                "Kept audio must be at least {:.0} seconds (got {:.1}s to {:.1}s)",
                MIN_TRIM_KEPT_SECONDS, from_seconds, to
            ));
        }
    }
    let src_for_trim = input_path.clone();
    let (mp3, dur) = tokio::task::spawn_blocking(move || -> Result<(Vec<u8>, f64), String> {
        let (mp3, dur) = audio::trim_to_mp3(&src_for_trim, from_seconds, to_seconds, 192)?
            .ok_or_else(|| {
                "Trim range is too short or outside the recording bounds.".to_string()
            })?;
        if dur < MIN_TRIM_KEPT_SECONDS {
            return Err(format!(
                "Trimmed audio is too short ({:.1}s; minimum is {:.0}s).",
                dur, MIN_TRIM_KEPT_SECONDS
            ));
        }
        Ok((mp3, dur))
    })
    .await
    .map_err(|e| e.to_string())??;

    let stem = input_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("audio");
    let out_path = next_scratch_path("trim", stem, ".mp3")?;
    let bytes_len = mp3.len();
    let write_path = out_path.clone();
    tokio::task::spawn_blocking(move || std::fs::write(&write_path, &mp3))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("Failed to write trimmed MP3: {}", e))?;

    Ok(json!({
        "path": out_path.to_string_lossy(),
        "original_path": input_str,
        "from_seconds": from_seconds,
        "to_seconds": to_seconds,
        "duration_seconds": py::round_to(dur, 2),
        "bytes": bytes_len,
    }))
}

async fn tool_time_song(args: &Map<String, Value>) -> Result<Value, String> {
    let scope = str_arg(args, "scope").unwrap_or_else(|| "full".into());
    let existing_timing_id = str_arg(args, "timing_id");
    let existing_session = match existing_timing_id.as_deref() {
        Some(id) => Some(
            get_timing_session(id)
                .ok_or_else(|| format!("Timing session '{}' not found or expired", id))?,
        ),
        None => None,
    };
    let song_id = str_arg(args, "song_id");
    let existing_song = match song_id.as_deref() {
        Some(sid) => {
            let sid_owned = sid.to_string();
            let s = tokio::task::spawn_blocking(move || storage::get_song(&sid_owned))
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("Song '{}' not found", sid))?;
            Some(s)
        }
        None => None,
    };

    if scope == "verse" {
        let Some(mut session) = existing_session else {
            return Err(
                "scope='verse' requires an existing 'timing_id' from a prior full time_song call"
                    .into(),
            );
        };
        let timing_id = existing_timing_id.unwrap();
        let vi_1based = args
            .get("verse_index")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .ok_or_else(|| "scope='verse' requires 1-based 'verse_index'".to_string())?;
        let ws = args
            .get("window_start")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .ok_or_else(|| "scope='verse' requires 'window_start' (seconds)".to_string())?;
        let we = args
            .get("window_end")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > ws)
            .ok_or_else(|| "scope='verse' requires 'window_end' > window_start".to_string())?;
        if vi_1based == 0 || vi_1based > session.verses.len() {
            return Err(format!(
                "verse_index {} out of range (song has {} verses)",
                vi_1based,
                session.verses.len()
            ));
        }
        let vi = vi_1based - 1;
        if let Some(updated_text) = str_arg(args, "verse_text") {
            let cleaned = gemini_lyrics::clean_lyrics(&updated_text);
            if !cleaned.is_empty() {
                if cleaned != session.verses[vi] {
                    session.verses[vi] = cleaned.clone();
                    if let Some(h) = session.verse_hints.get_mut(vi) {
                        h.alignment_text = None;
                    }
                }
                if let Some(built) = session.built_verses.get_mut(vi) {
                    built.text = Some(cleaned);
                }
            }
        }
        session.verse_hints =
            apply_alignment_hints_arg(args, &session.verses, &session.verse_hints)?;
        if let Some(raw_ranges) = args.get("excluded_scribe_ranges") {
            let arr = raw_ranges
                .as_array()
                .ok_or_else(|| "'excluded_scribe_ranges' must be an array".to_string())?;
            session.excluded_scribe_ranges = parse_ranges_array(arr)?;
        }
        let cached =
            session
                .last_timing
                .get("transcript")
                .cloned()
                .map(|t| auto_timing::CachedTranscript {
                    value: t,
                    allow_legacy_match: false,
                });
        let title_arg = str_arg(args, "title");
        let artist_arg = str_arg(args, "artist");
        let meta = auto_timing::SongMeta {
            title: title_arg.as_deref(),
            artist: artist_arg.as_deref(),
        };
        let verses_to_send = vec![session.verses[vi].clone()];
        let timing_opts = auto_timing::TimingOptions {
            verse_hints: vec![session.verse_hints.get(vi).cloned().unwrap_or_default()],
            excluded_scribe_ranges: session.excluded_scribe_ranges.clone(),
            offset_override: None,
        };
        let (res, report) = auto_timing::time_song_with_options(
            &session.singer_path,
            session.karaoke_path.as_deref(),
            &verses_to_send,
            Some((ws, we)),
            cached.as_ref(),
            meta,
            &timing_opts,
        )
        .await;
        record_mcp_timing_telemetry(
            &song_id,
            title_arg.as_deref(),
            artist_arg.as_deref(),
            &verses_to_send,
            &session.singer_path,
            session.karaoke_path.as_deref(),
            session.singer_duration,
            session.karaoke_duration,
            Some((ws, we)),
            &report,
        );
        let out = res?;
        patch_windowed_verse_timing(
            &mut session.built_verses,
            &mut session.last_timing,
            vi,
            &out,
            session.verse_hints.get(vi),
        );
        let diag = evaluate_timing(
            &session.verses,
            &session.last_timing,
            session.singer_duration,
            session.karaoke_duration,
            session.two_versions,
        );
        session.diagnostics = diag.clone();
        session.updated_at = Instant::now();
        store_timing_session(timing_id.clone(), session);
        return Ok(json!({
            "timing_id": timing_id,
            "scope": "verse",
            "verse_index": vi_1based,
            "window_start": ws,
            "window_end": we,
            "cost_usd": report.cost_usd.unwrap_or(0.0),
            "diagnostics": diag.to_prompt_json(),
        }));
    }

    if scope != "full" {
        return Err(format!(
            "Invalid scope '{}': expected 'full' or 'verse'",
            scope
        ));
    }

    // Resolve singer audio path
    let singer_path: PathBuf = if let Some(p) = str_arg(args, "singer_file_path") {
        PathBuf::from(p)
    } else if let Some(ref s) = existing_session {
        s.singer_path.clone()
    } else if let Some(p) = existing_song.as_ref().and_then(|s| s.singer_path.clone()) {
        PathBuf::from(p)
    } else {
        return Err(
            "Missing 'singer_file_path' (or pass an existing timing_id / song_id with singer audio)"
                .into(),
        );
    };
    if !singer_path.is_file() {
        return Err(format!(
            "Singer audio file not found: {}",
            singer_path.display()
        ));
    }

    // Resolve optional karaoke path (only when explicitly supplied or inherited unless cleared)
    let karaoke_path: Option<PathBuf> = if let Some(p) = str_arg(args, "karaoke_file_path") {
        let pb = PathBuf::from(&p);
        if !pb.is_file() {
            return Err(format!("Karaoke audio file not found: {}", p));
        }
        Some(pb)
    } else if args.contains_key("karaoke_file_path") {
        // Explicit null / empty string clears karaoke (switching to singer_only single timeline)
        None
    } else if let Some(ref s) = existing_session {
        s.karaoke_path.clone()
    } else if existing_song
        .as_ref()
        .is_some_and(|s| s.audio_mode.as_deref() == Some("two_versions"))
    {
        existing_song
            .as_ref()
            .and_then(|s| s.audio_path.clone())
            .map(PathBuf::from)
            .filter(|p| p.is_file())
    } else {
        None
    };

    // Resolve verses (cleaned + ellipsis-expanded)
    let (verses, verses_expanded_count) = match parse_verses_arg(args)? {
        Some(pair) => pair,
        None => {
            if let Some(ref s) = existing_session {
                (s.verses.clone(), 0)
            } else if let Some(ref s) = existing_song {
                let existing_texts: Vec<String> = s
                    .verses
                    .iter()
                    .filter_map(|v| v.text.as_deref())
                    .map(gemini_lyrics::clean_lyrics)
                    .filter(|t| !t.is_empty())
                    .collect();
                if existing_texts.is_empty() {
                    return Err("Song has no lyrics; pass 'verses' or 'lyrics'".into());
                }
                let (exp, list) = expand_minified_verses(&existing_texts);
                (exp, list.len())
            } else {
                return Err("Missing 'verses' or 'lyrics'".into());
            }
        }
    };

    // Inherit matching alignment hints from existing session or saved song, then apply any explicit overrides
    let inherited_hints: Vec<VerseAlignmentHint> = if let Some(ref s) = existing_session {
        if s.verses.len() == verses.len() {
            s.verses
                .iter()
                .zip(&verses)
                .enumerate()
                .map(|(i, (prev, cur))| {
                    if prev.trim() == cur.trim() {
                        s.verse_hints.get(i).cloned().unwrap_or_default()
                    } else {
                        VerseAlignmentHint::default()
                    }
                })
                .collect()
        } else {
            Vec::new()
        }
    } else if let Some(ref s) = existing_song {
        if s.verses.len() == verses.len() {
            s.verses
                .iter()
                .zip(&verses)
                .map(|(sv, cur)| {
                    if sv.text().trim() == cur.trim() {
                        let alignment_text = sv
                            .alignment_text
                            .as_deref()
                            .map(str::trim)
                            .filter(|a| {
                                !a.is_empty() && scribe::validate_alignment_text(cur, a).is_ok()
                            })
                            .map(String::from);
                        let timing_mode = sv
                            .timing_mode
                            .as_deref()
                            .filter(|m| *m == "line_sweep")
                            .map(String::from);
                        VerseAlignmentHint {
                            alignment_text,
                            timing_mode,
                        }
                    } else {
                        VerseAlignmentHint::default()
                    }
                })
                .collect()
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };
    let verse_hints = apply_alignment_hints_arg(args, &verses, &inherited_hints)?;

    // Resolve excluded Scribe ranges (explicit arg replaces; otherwise inherit if audio paths didn't change)
    let excluded_scribe_ranges: Vec<(f64, f64)> =
        if let Some(raw_ranges) = args.get("excluded_scribe_ranges") {
            let arr = raw_ranges
                .as_array()
                .ok_or_else(|| "'excluded_scribe_ranges' must be an array".to_string())?;
            parse_ranges_array(arr)?
        } else if let Some(ref s) = existing_session {
            if s.singer_path == singer_path && s.karaoke_path == karaoke_path {
                s.excluded_scribe_ranges.clone()
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };

    // Reuse cached Scribe transcript ($0 when singer audio hash matches!)
    let cached = existing_session
        .as_ref()
        .and_then(|s| s.last_timing.get("transcript").cloned())
        .map(|t| auto_timing::CachedTranscript {
            value: t,
            allow_legacy_match: false,
        })
        .or_else(|| {
            song_id
                .as_deref()
                .and_then(storage::read_transcript)
                .map(|t| auto_timing::CachedTranscript {
                    value: t,
                    allow_legacy_match: true,
                })
        });

    let title_arg = str_arg(args, "title").or_else(|| {
        existing_song
            .as_ref()
            .map(|s| s.title().to_string())
            .filter(|t| !t.is_empty())
    });
    let artist_arg = str_arg(args, "artist").or_else(|| {
        existing_song
            .as_ref()
            .map(|s| s.artist().to_string())
            .filter(|a| !a.is_empty())
    });
    let meta = auto_timing::SongMeta {
        title: title_arg.as_deref(),
        artist: artist_arg.as_deref(),
    };

    let singer_duration = probe_duration_opt(singer_path.clone()).await;
    let karaoke_duration = match karaoke_path.clone() {
        Some(kp) => probe_duration_opt(kp).await,
        None => None,
    };

    let timing_opts = auto_timing::TimingOptions {
        verse_hints: verse_hints.clone(),
        excluded_scribe_ranges: excluded_scribe_ranges.clone(),
        offset_override: None,
    };

    let (res, report) = auto_timing::time_song_with_options(
        &singer_path,
        karaoke_path.as_deref(),
        &verses,
        None,
        cached.as_ref(),
        meta,
        &timing_opts,
    )
    .await;

    record_mcp_timing_telemetry(
        &song_id,
        title_arg.as_deref(),
        artist_arg.as_deref(),
        &verses,
        &singer_path,
        karaoke_path.as_deref(),
        singer_duration,
        karaoke_duration,
        None,
        &report,
    );

    let out = res?;
    let two_versions = karaoke_path.is_some();
    let built_verses = build_verses_from_timing(&verses, &verse_hints, &out);
    let diag = evaluate_timing(
        &verses,
        &out,
        singer_duration,
        karaoke_duration,
        two_versions,
    );
    let scribe_preview = scribe_preview_text(&out);
    let timing_source = out
        .get("timing_source")
        .and_then(Value::as_str)
        .unwrap_or("scribe")
        .to_string();
    let reused_transcript = out
        .get("reused_transcript")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let reused_scribe = out
        .get("reused_scribe")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let has_both_versions = out
        .get("timing_versions")
        .and_then(Value::as_object)
        .is_some_and(|m| m.contains_key("forced_alignment") && m.contains_key("scribe"));

    let timing_id = existing_timing_id.unwrap_or_else(next_timing_id);
    store_timing_session(
        timing_id.clone(),
        TimingSession {
            verses: verses.clone(),
            verse_hints,
            excluded_scribe_ranges,
            built_verses,
            last_timing: out,
            diagnostics: diag.clone(),
            singer_path,
            karaoke_path,
            singer_duration,
            karaoke_duration,
            two_versions,
            updated_at: Instant::now(),
        },
    );

    Ok(json!({
        "timing_id": timing_id,
        "scope": "full",
        "timing_source": timing_source,
        "has_both_timing_sources": has_both_versions,
        "verses_count": verses.len(),
        "verses_expanded_count": verses_expanded_count,
        "verses": verses,
        "reused_transcript": reused_transcript,
        "reused_scribe": reused_scribe,
        "cost_usd": report.cost_usd.unwrap_or(0.0),
        "singer_duration_seconds": singer_duration,
        "karaoke_duration_seconds": karaoke_duration,
        "diagnostics": diag.to_prompt_json(),
        "scribe_preview": scribe_preview,
    }))
}

#[allow(clippy::too_many_arguments)]
fn record_mcp_timing_telemetry(
    song_id: &Option<String>,
    title: Option<&str>,
    artist: Option<&str>,
    verses: &[String],
    singer_path: &Path,
    karaoke_path: Option<&Path>,
    singer_duration_sec: Option<f64>,
    karaoke_duration_sec: Option<f64>,
    window: Option<(f64, f64)>,
    report: &telemetry::TimingPipelineReport,
) {
    let ext_of = |p: &Path| {
        p.extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{}", e.to_ascii_lowercase()))
    };
    let size_of = |p: &Path| std::fs::metadata(p).ok().map(|m| m.len());
    let two_versions = karaoke_path.is_some();
    telemetry::record_timing_attempt(
        &telemetry::TimingRequestContext {
            attempt_id: telemetry::new_attempt_id(),
            parent_attempt_id: None,
            song_id: song_id.clone(),
            title: title.map(String::from),
            artist: artist.map(String::from),
            verses: verses.to_vec(),
            audio_mode: Some(if two_versions {
                "two_versions".into()
            } else {
                "singer_only".into()
            }),
            same_timeline: !two_versions,
            karaoke_from_singer: !two_versions,
            singer_recorded: false,
            window,
            karaoke_youtube_url: None,
            singer_youtube_url: None,
            singer_ext: ext_of(singer_path),
            singer_bytes: size_of(singer_path),
            singer_duration_sec,
            karaoke_ext: karaoke_path.and_then(ext_of),
            karaoke_bytes: karaoke_path.and_then(size_of),
            karaoke_duration_sec,
            audio_trim_start: None,
        },
        report,
    );
}

fn tool_inspect_verse_timing(args: &Map<String, Value>) -> Result<Value, String> {
    let timing_id = req_str_arg(args, "timing_id")?;
    let session = get_timing_session(&timing_id)
        .ok_or_else(|| format!("Timing session '{}' not found or expired", timing_id))?;
    let arr = args
        .get("verses")
        .and_then(Value::as_array)
        .ok_or_else(|| "'verses' must be a non-empty array of 1-based verse numbers".to_string())?;
    let mut verses: Vec<usize> = Vec::new();
    for item in arr {
        let Some(n) = item.as_u64().map(|v| v as usize) else {
            continue;
        };
        if n == 0 || n > session.verses.len() {
            return Err(format!(
                "Invalid verse number {} (song has {} verses)",
                n,
                session.verses.len()
            ));
        }
        if !verses.contains(&n) {
            verses.push(n);
        }
        if verses.len() >= 6 {
            break;
        }
    }
    if verses.is_empty() {
        return Err("'verses' must contain at least one valid 1-based verse number".into());
    }
    let margin = args
        .get("margin_seconds")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(4.0)
        .clamp(0.0, 15.0);
    let mut payload = inspect_verses_report(
        &session.verses,
        &session.built_verses,
        &session.verse_hints,
        &session.excluded_scribe_ranges,
        Some(&session.last_timing),
        session.singer_duration,
        &verses,
        margin,
    );
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("timing_id".into(), json!(timing_id));
    }
    Ok(payload)
}

async fn tool_exclude_scribe_ranges(args: &Map<String, Value>) -> Result<Value, String> {
    let timing_id = req_str_arg(args, "timing_id")?;
    let mut session = get_timing_session(&timing_id)
        .ok_or_else(|| format!("Timing session '{}' not found or expired", timing_id))?;
    let replace = bool_arg(args, "replace");
    let arr = args
        .get("ranges")
        .and_then(Value::as_array)
        .ok_or_else(|| "'ranges' must be an array of {start, end} objects".to_string())?;
    if !replace && arr.is_empty() {
        return Err("'ranges' must be non-empty unless replace=true".into());
    }
    let parsed = parse_ranges_array(arr)?;
    if replace {
        session.excluded_scribe_ranges = parsed;
    } else {
        session.excluded_scribe_ranges.extend(parsed);
        session
            .excluded_scribe_ranges
            .sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    }
    let cached =
        session
            .last_timing
            .get("transcript")
            .cloned()
            .map(|t| auto_timing::CachedTranscript {
                value: t,
                allow_legacy_match: false,
            });
    let timing_opts = auto_timing::TimingOptions {
        verse_hints: session.verse_hints.clone(),
        excluded_scribe_ranges: session.excluded_scribe_ranges.clone(),
        offset_override: None,
    };
    let (res, report) = auto_timing::time_song_with_options(
        &session.singer_path,
        session.karaoke_path.as_deref(),
        &session.verses,
        None,
        cached.as_ref(),
        auto_timing::SongMeta::default(),
        &timing_opts,
    )
    .await;
    let out = res?;
    let built_verses = build_verses_from_timing(&session.verses, &session.verse_hints, &out);
    let diag = evaluate_timing(
        &session.verses,
        &out,
        session.singer_duration,
        session.karaoke_duration,
        session.two_versions,
    );
    let ranges_json: Vec<Value> = session
        .excluded_scribe_ranges
        .iter()
        .map(|&(s, e)| {
            json!({
                "start": (s * 100.0).round() / 100.0,
                "end": (e * 100.0).round() / 100.0,
            })
        })
        .collect();
    session.built_verses = built_verses;
    session.last_timing = out;
    session.diagnostics = diag.clone();
    session.updated_at = Instant::now();
    store_timing_session(timing_id.clone(), session);
    Ok(json!({
        "timing_id": timing_id,
        "excluded_ranges": ranges_json,
        "cost_usd": report.cost_usd.unwrap_or(0.0),
        "diagnostics": diag.to_prompt_json(),
    }))
}

fn tool_choose_timing_source(args: &Map<String, Value>) -> Result<Value, String> {
    let timing_id = req_str_arg(args, "timing_id")?;
    let default_source = req_str_arg(args, "default_source")?;
    if !matches!(default_source.as_str(), "forced_alignment" | "scribe") {
        return Err(format!(
            "Invalid default_source '{}': expected 'forced_alignment' or 'scribe'",
            default_source
        ));
    }
    let mut session = get_timing_session(&timing_id)
        .ok_or_else(|| format!("Timing session '{}' not found or expired", timing_id))?;
    let timing_versions = session
        .last_timing
        .get("timing_versions")
        .cloned()
        .ok_or_else(|| {
            "Both forced_alignment and scribe versions are not available on this timing_id"
                .to_string()
        })?;
    let base_map = timing_versions
        .get(&default_source)
        .and_then(Value::as_object)
        .ok_or_else(|| format!("Timing version '{}' is not available", default_source))?;

    let mut next_built = build_verses_from_timing(&session.verses, &session.verse_hints, base_map);
    let mut overrides_applied = 0usize;
    if let Some(arr) = args.get("verse_overrides").and_then(Value::as_array) {
        for item in arr {
            let Some(vi) = item
                .get("verse_index")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
            else {
                continue;
            };
            let Some(src) = item.get("source").and_then(Value::as_str) else {
                continue;
            };
            if vi == 0 || vi > next_built.len() {
                continue;
            }
            let Some(src_map) = timing_versions.get(src).and_then(Value::as_object) else {
                continue;
            };
            let src_verses =
                build_verses_from_timing(&session.verses, &session.verse_hints, src_map);
            if let Some(v) = src_verses.get(vi - 1) {
                if v.start_time.is_some() {
                    next_built[vi - 1] = v.clone();
                    overrides_applied += 1;
                }
            }
        }
    }

    session.built_verses = next_built;
    session
        .last_timing
        .insert("timing_source".into(), json!(default_source));
    let timings_val: Vec<Value> = session
        .built_verses
        .iter()
        .map(|v| json!({"start_time": v.start_time, "end_time": v.end_time}))
        .collect();
    session
        .last_timing
        .insert("timings".into(), Value::Array(timings_val));
    let lines_val: Vec<Value> = session
        .built_verses
        .iter()
        .map(|v| serde_json::to_value(&v.lines).unwrap_or(Value::Null))
        .collect();
    session
        .last_timing
        .insert("lines".into(), Value::Array(lines_val));

    let diag = evaluate_timing(
        &session.verses,
        &session.last_timing,
        session.singer_duration,
        session.karaoke_duration,
        session.two_versions,
    );
    session.diagnostics = diag.clone();
    session.updated_at = Instant::now();
    store_timing_session(timing_id.clone(), session);

    Ok(json!({
        "timing_id": timing_id,
        "timing_source": default_source,
        "overrides_applied": overrides_applied,
        "diagnostics": diag.to_prompt_json(),
    }))
}

async fn tool_remove_vocals(args: &Map<String, Value>) -> Result<Value, String> {
    let source_path: PathBuf = if let Some(p) = str_arg(args, "audio_file_path") {
        PathBuf::from(p)
    } else if let Some(sid) = str_arg(args, "song_id") {
        let sid_owned = sid.clone();
        let song = tokio::task::spawn_blocking(move || storage::get_song(&sid_owned))
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("Song '{}' not found", sid))?;
        song.singer_path
            .map(PathBuf::from)
            .ok_or_else(|| format!("Song '{}' does not have a saved singer audio file", sid))?
    } else {
        return Err("Provide 'audio_file_path' (or 'song_id')".into());
    };
    if !source_path.is_file() {
        return Err(format!("Audio file not found: {}", source_path.display()));
    }
    let stem = source_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("song")
        .to_string();
    let out_path = next_scratch_path("vocals", &stem, ".mp3")?;
    let job_id = jobs::create("ממתין לתור הסרת שירה (MDX-Net)...");
    let jid = job_id.clone();
    let src_display = source_path.to_string_lossy().into_owned();

    tokio::spawn(async move {
        match vocal_queue::run_vocal_removal_job_mcp(source_path, &jid).await {
            Ok(outcome) => {
                let bytes_len = outcome.mp3.len();
                let write_path = out_path.clone();
                let write_res =
                    tokio::task::spawn_blocking(move || std::fs::write(&write_path, &outcome.mp3))
                        .await
                        .map_err(|e| e.to_string())
                        .and_then(|r| r.map_err(|e| e.to_string()));
                match write_res {
                    Ok(()) => {
                        let payload = json!({
                            "karaoke_file_path": out_path.to_string_lossy(),
                            "source_file_path": src_display,
                            "duration_seconds": outcome.duration_sec.map(|d| py::round_to(d, 2)),
                            "queue_wait_ms": outcome.queue_wait_ms,
                            "bytes": bytes_len,
                        });
                        let bytes = serde_json::to_vec(&payload).unwrap_or_default();
                        jobs::finish_with_type(&jid, bytes, "application/json");
                    }
                    Err(e) => {
                        jobs::fail(&jid, &format!("Failed to write vocal-removed MP3: {}", e))
                    }
                }
            }
            Err(e) => jobs::fail(&jid, &e),
        }
    });

    Ok(json!({
        "job_id": job_id,
        "status": "running",
        "note": "Poll get_job_status(job_id) until state == 'done'; result.karaoke_file_path contains the vocal-removed MP3 path.",
    }))
}

async fn tool_get_song_assets(args: &Map<String, Value>) -> Result<Value, String> {
    let song_id = req_str_arg(args, "song_id")?;
    let sid = song_id.clone();
    let song = tokio::task::spawn_blocking(move || storage::get_song(&sid))
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Song '{}' not found", song_id))?;

    let bg_path = background::ai_file(&song.id);
    let bg_path_str = bg_path
        .is_file()
        .then(|| bg_path.to_string_lossy().into_owned());
    let transcript_path = storage::transcript_path(&song.id);
    let transcript_path_str = transcript_path
        .is_file()
        .then(|| transcript_path.to_string_lossy().into_owned());
    let lyrics: String = song
        .verses
        .iter()
        .filter_map(|v| v.text.as_deref())
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");

    let alignment_hints: Vec<Value> = song
        .verses
        .iter()
        .enumerate()
        .filter_map(|(i, v)| {
            let align = v
                .alignment_text
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let mode = v.timing_mode.as_deref().filter(|m| *m == "line_sweep");
            if align.is_none() && mode.is_none() {
                return None;
            }
            Some(json!({
                "verse_index": i + 1,
                "alignment_text": align,
                "timing_mode": mode,
            }))
        })
        .collect();

    let rec_bg_tone = song
        .text_color
        .as_deref()
        .filter(|c| theme::is_hex_color(c))
        .map(recommended_background_tone)
        .unwrap_or("light");

    Ok(json!({
        "song_id": song.id,
        "title": song.title(),
        "artist": song.artist(),
        "audio_mode": song.audio_mode,
        "duration": song.duration,
        "text_color": song.text_color,
        "text_bg_color": song.text_bg_color,
        "recommended_background_tone": rec_bg_tone,
        "theme": song.theme,
        "has_audio": song.has_audio.unwrap_or(false),
        "audio_path": song.audio_path,
        "has_singer": song.has_singer.unwrap_or(false),
        "singer_path": song.singer_path,
        "has_background": song.has_background.unwrap_or(false),
        "background_path": bg_path_str,
        "has_transcript": song.has_transcript.unwrap_or(false),
        "transcript_path": transcript_path_str,
        "youtube_url": song.youtube_url,
        "singer_youtube_url": song.singer_youtube_url,
        "ai_review_status": song.ai_review_status,
        "ai_review_summary": song.ai_review_summary,
        "verses_count": song.verses.len(),
        "lyrics": lyrics,
        "alignment_hints": alignment_hints,
    }))
}

async fn tool_save_song(args: &Map<String, Value>) -> Result<Value, String> {
    let existing_song_id = str_arg(args, "song_id");
    let existing_song = match existing_song_id.as_deref() {
        Some(sid) => {
            let sid_owned = sid.to_string();
            let s = tokio::task::spawn_blocking(move || storage::get_song(&sid_owned))
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("Song '{}' not found", sid))?;
            Some(s)
        }
        None => None,
    };
    let existed_before = existing_song.is_some();

    let timing_session = match str_arg(args, "timing_id") {
        Some(tid) => Some(
            get_timing_session(&tid)
                .ok_or_else(|| format!("Timing session '{}' not found or expired", tid))?,
        ),
        None => None,
    };

    let review_status = str_arg(args, "ai_review_status").unwrap_or_else(|| {
        existing_song
            .as_ref()
            .and_then(|s| s.ai_review_status.clone())
            .unwrap_or_else(|| "needs_review".into())
    });
    if !matches!(
        review_status.as_str(),
        "needs_review" | "needs_attention" | "approved"
    ) {
        return Err(format!(
            "Invalid ai_review_status '{}': expected 'needs_review', 'needs_attention', or 'approved'",
            review_status
        ));
    }

    // Enforce blocking-diagnostics guard on clean saves (matching song_agent's `finish` guard)
    let allow_blocking = bool_arg(args, "allow_blocking_issues");
    if let Some(ref ts) = timing_session {
        if review_status == "needs_review"
            && !allow_blocking
            && ts.diagnostics.has_blocking_issues()
        {
            return Err(format!(
                "Refusing to save as 'needs_review' while blocking timing diagnostics remain: {}. Fix the issues and re-run time_song / choose_timing_source, or save with ai_review_status='needs_attention' (or allow_blocking_issues=true).",
                ts.diagnostics.blocking_issues.join("; ")
            ));
        }
    }

    let title = str_arg(args, "title").or_else(|| {
        existing_song
            .as_ref()
            .map(|s| s.title().to_string())
            .filter(|t| !t.is_empty())
    });
    let artist = str_arg(args, "artist").or_else(|| {
        existing_song
            .as_ref()
            .map(|s| s.artist().to_string())
            .filter(|a| !a.is_empty())
    });
    let title = title.ok_or_else(|| "Missing required parameter 'title'".to_string())?;
    let artist = artist.ok_or_else(|| "Missing required parameter 'artist'".to_string())?;

    // Resolve audio files to write
    let singer_path_opt = str_arg(args, "singer_file_path").or_else(|| {
        timing_session
            .as_ref()
            .filter(|ts| ts.singer_path.is_file())
            .map(|ts| ts.singer_path.to_string_lossy().into_owned())
    });
    let karaoke_path_opt = str_arg(args, "karaoke_file_path").or_else(|| {
        timing_session
            .as_ref()
            .filter(|ts| ts.two_versions)
            .and_then(|ts| ts.karaoke_path.as_ref())
            .filter(|p| p.is_file())
            .map(|p| p.to_string_lossy().into_owned())
    });

    let singer_file = match singer_path_opt.as_deref() {
        Some(p) => Some(read_local_file(p, "singer")?),
        None => None,
    };
    let karaoke_file = match karaoke_path_opt.as_deref() {
        Some(p) => Some(read_local_file(p, "karaoke")?),
        None => None,
    };

    // Normalize optional background image (and locally upscale 1K -> 2K via Real-ESRGAN ONNX when enabled)
    let upscale_bg = args
        .get("upscale_background")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let prepared_bg = match str_arg(args, "background_image_path") {
        Some(bg_path) => {
            let (raw, _) = read_local_file(&bg_path, "background_image")?;
            Some(upscale::prepare_background_image(raw, upscale_bg).await?)
        }
        None => None,
    };
    let bg_upscaled = prepared_bg.as_ref().is_some_and(|b| b.upscaled);
    let bg_dimensions = prepared_bg.as_ref().map(|b| json!([b.width, b.height]));
    let bg_bytes: Option<Vec<u8>> = prepared_bg.map(|b| b.bytes);

    let bg_written = bg_bytes.is_some();
    let mut song = existing_song.unwrap_or_else(|| Song {
        title: Some(title.clone()),
        artist: Some(artist.clone()),
        text_bg_color: Some(theme::DEFAULT_TEXT_BG_COLOR.into()),
        ..Default::default()
    });
    let old_pitch = song.pitch_profile();
    song.title = Some(title.clone());
    song.artist = Some(artist.clone());

    let audio_mode = str_arg(args, "audio_mode")
        .filter(|m| matches!(m.as_str(), "singer_only" | "two_versions"))
        .or_else(|| {
            timing_session.as_ref().map(|ts| {
                if ts.two_versions {
                    "two_versions".into()
                } else {
                    "singer_only".into()
                }
            })
        })
        .or_else(|| song.audio_mode.clone())
        .unwrap_or_else(|| "singer_only".into());

    song.audio_mode = Some(audio_mode.clone());
    song.karaoke_from_singer = (audio_mode == "singer_only").then_some(true);

    // Apply verses: prefer timing_session's word-timed verses, else explicit lyrics/verses fallback
    let plain_verses = parse_verses_arg(args)?;
    if let Some(ref ts) = timing_session {
        song.verses = ts.built_verses.clone();
    } else if let Some((texts, _)) = plain_verses {
        song.verses = texts
            .into_iter()
            .enumerate()
            .map(|(i, text)| Verse {
                id: Some(json!(i + 1)),
                text: Some(text),
                alignment_text: None,
                timing_mode: None,
                start_time: None,
                end_time: None,
                lines: None,
                extra: Map::new(),
            })
            .collect();
    }

    if let Some(url) = str_arg(args, "youtube_url") {
        song.youtube_url = Some(url);
    }
    if let Some(url) = str_arg(args, "singer_youtube_url") {
        song.singer_youtube_url = Some(url);
    }

    let text_color = str_arg(args, "text_color")
        .filter(|c| theme::is_hex_color(c))
        .map(|c| c.to_lowercase())
        .or_else(|| {
            song.text_color
                .as_deref()
                .filter(|c| theme::is_hex_color(c))
                .map(str::to_lowercase)
        })
        .unwrap_or_else(theme::random_dark_color);
    song.text_color = Some(text_color.clone());
    if !existed_before
        && !song
            .text_bg_color
            .as_deref()
            .is_some_and(theme::is_hex_color)
    {
        song.text_bg_color = Some(theme::DEFAULT_TEXT_BG_COLOR.into());
    }
    if bg_written {
        song.theme = Some("ai".into());
        song.background_text_color = Some(text_color.clone());
    }

    let summary_he = str_arg(args, "summary_he");
    let notes_for_reviewer_he = str_list_arg(args, "notes_for_reviewer_he");
    let issues_he = str_list_arg(args, "issues_he");
    let suggested_user_actions_he = str_list_arg(args, "suggested_user_actions_he");
    let initial_lyrics_arg = str_arg(args, "initial_lyrics");
    let has_new_review_payload = summary_he.is_some()
        || !notes_for_reviewer_he.is_empty()
        || !issues_he.is_empty()
        || !suggested_user_actions_he.is_empty()
        || initial_lyrics_arg.is_some();
    let mcp_run_id = format!("mcp-{}", (py::time_now() * 1000.0) as u64);

    if review_status == "approved" {
        song.ai_review_status = None;
        song.ai_review_summary = None;
        song.ai_review_details = None;
    } else {
        song.ai_review_status = Some(review_status.clone());
        if let Some(ref s) = summary_he {
            song.ai_review_summary = Some(s.clone());
        }
        if has_new_review_payload {
            let latest_lyrics: String = song
                .verses
                .iter()
                .filter_map(|v| v.text.as_deref())
                .collect::<Vec<_>>()
                .join("\n\n");
            let initial_lyrics = initial_lyrics_arg
                .clone()
                .unwrap_or_else(|| latest_lyrics.clone());
            let summary_text = summary_he.clone().unwrap_or_default();
            song.ai_review_details = Some(AiReviewDetails {
                last_run_id: Some(mcp_run_id.clone()),
                round_number: 1,
                issues_he: issues_he.clone(),
                suggested_user_actions_he: suggested_user_actions_he.clone(),
                notes_for_reviewer_he: notes_for_reviewer_he.clone(),
                initial_lyrics: (!initial_lyrics.is_empty()).then_some(initial_lyrics),
                latest_lyrics: (!latest_lyrics.is_empty()).then_some(latest_lyrics),
                action_log: vec![AgentStepEntry {
                    round: 1,
                    turn: 1,
                    tool: "save_song".into(),
                    summary_he: if summary_text.is_empty() {
                        "השיר הוכן ונשמר באמצעות Antigravity MCP".into()
                    } else {
                        summary_text
                    },
                    status: if review_status == "needs_attention" {
                        "info".into()
                    } else {
                        "ok".into()
                    },
                }],
                tried_videos: Vec::new(),
                pinning: Some(PinningConfig {
                    karaoke_pinned: false,
                    singer_pinned: false,
                    preferred_audio_mode: audio_mode.clone(),
                }),
                cost: None,
            });
        }
    }

    // Probe audio duration if writing new audio or if timing session knows it
    let probed_dur = if let Some(ref kp) = karaoke_path_opt {
        probe_duration_opt(PathBuf::from(kp)).await
    } else if let Some(ref sp) = singer_path_opt {
        probe_duration_opt(PathBuf::from(sp)).await
    } else {
        timing_session
            .as_ref()
            .and_then(|ts| ts.karaoke_duration.or(ts.singer_duration))
    };
    if let Some(dur) = probed_dur {
        song.duration = Some(py::round_to(dur, 1));
    }

    let audio_written = karaoke_file.is_some();
    if audio_written {
        song.bpm = song::Bpm::NotDetected;
    }

    let transcript_val = timing_session
        .as_ref()
        .and_then(|ts| ts.last_timing.get("transcript").cloned());

    let saved = tokio::task::spawn_blocking(move || -> Result<Song, String> {
        let audio_arg = karaoke_file
            .as_ref()
            .map(|(b, ext)| (b.as_slice(), ext.as_str()));
        let singer_arg = singer_file
            .as_ref()
            .map(|(b, ext)| (b.as_slice(), ext.as_str()));
        let mut saved = storage::save_song(song, audio_arg, singer_arg)
            .map_err(|e| format!("Failed to save song: {}", e))?;
        let background = match bg_bytes.as_deref() {
            Some(bytes) => storage::SidecarUpdate::Save(bytes),
            None => storage::SidecarUpdate::Keep,
        };
        let transcript = match transcript_val.as_ref() {
            Some(t) => storage::SidecarUpdate::Save(t),
            None => storage::SidecarUpdate::Keep,
        };
        storage::finalize_saved_song(
            &mut saved,
            storage::FinalizeSavedSong {
                old_pitch,
                audio_written,
                background,
                transcript,
                transcript_shift_cut_from: 0.0,
            },
        )
        .map_err(|e| format!("Failed to finalize saved song: {}", e))?;
        Ok(storage::get_song(&saved.id).unwrap_or(saved))
    })
    .await
    .map_err(|e| e.to_string())??;

    // Keep in-memory AgentSession in sync with persisted ai_review_details
    if review_status == "approved" {
        agent_sessions::remove(&saved.id);
    } else if has_new_review_payload {
        let latest_lyrics: String = saved
            .verses
            .iter()
            .filter_map(|v| v.text.as_deref())
            .collect::<Vec<_>>()
            .join("\n\n");
        let initial_lyrics = initial_lyrics_arg.unwrap_or_else(|| latest_lyrics.clone());
        let summary_text = summary_he.unwrap_or_default();
        agent_sessions::upsert(AgentSession {
            song_id: saved.id.clone(),
            last_run_id: mcp_run_id,
            round_number: 1,
            title: saved.title().to_string(),
            artist: saved.artist().to_string(),
            pinning: PinningConfig {
                karaoke_pinned: false,
                singer_pinned: false,
                preferred_audio_mode: audio_mode,
            },
            conversation: Vec::new(),
            tried_singer_ids: HashSet::new(),
            tried_karaoke_ids: HashSet::new(),
            tried_videos: Vec::new(),
            singer_candidates: Vec::new(),
            karaoke_candidates: Vec::new(),
            initial_lyrics,
            latest_lyrics: latest_lyrics.clone(),
            action_log: vec![AgentStepEntry {
                round: 1,
                turn: 1,
                tool: "save_song".into(),
                summary_he: if summary_text.is_empty() {
                    "השיר הוכן ונשמר באמצעות Antigravity MCP".into()
                } else {
                    summary_text.clone()
                },
                status: if review_status == "needs_attention" {
                    "info".into()
                } else {
                    "ok".into()
                },
            }],
            review_status: review_status.clone(),
            summary_he: summary_text,
            issues_he,
            suggested_user_actions_he,
            notes_for_reviewer_he,
            last_snapshot: SongStateSnapshot {
                lyrics_text: latest_lyrics,
                verse_count: saved.verses.len(),
                singer_sha256: None,
                karaoke_sha256: None,
                audio_mode: saved
                    .audio_mode
                    .clone()
                    .unwrap_or_else(|| "singer_only".into()),
                singer_youtube_url: saved.singer_youtube_url.clone(),
                karaoke_youtube_url: saved.youtube_url.clone(),
            },
            cost: CostBreakdown::default(),
            updated_at: Instant::now(),
        });
    }

    if bg_written {
        // storage::save_song publishes SongsChanged before finalize_saved_song writes background.*;
        // re-publish once the background file is on disk and refreshed in cache so live UIs load it.
        live_events::publish(LiveEvent::SongsChanged {
            song_id: Some(saved.id.clone()),
            reason: "song_background_saved".into(),
        });
    }

    if !existed_before {
        telemetry::record_song_milestone_for(
            "song_created",
            &saved,
            Some(json!({ "source": "mcp_agent", "review_status": review_status })),
        );
    }

    Ok(json!({
        "song_id": saved.id,
        "created": !existed_before,
        "review_status": review_status,
        "text_color": text_color,
        "text_bg_color": saved.text_bg_color,
        "recommended_background_tone": recommended_background_tone(&text_color),
        "has_audio": saved.has_audio.unwrap_or(false),
        "has_singer": saved.has_singer.unwrap_or(false),
        "has_background": saved.has_background.unwrap_or(false),
        "background_upscaled": bg_upscaled,
        "background_dimensions": bg_dimensions,
        "has_transcript": saved.has_transcript.unwrap_or(false),
        "verses_count": saved.verses.len(),
        "duration": saved.duration,
        "song": saved.to_value(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_timing_session(with_blocking: bool) -> (String, TimingSession) {
        let verses = vec![
            "שורה ראשונה\nשורה שניה".into(),
            "בית שני\nשורה רביעית".into(),
        ];
        let fa_ver = json!({
            "timings": [
                {"start_time": 10.0, "end_time": 20.0},
                {"start_time": 25.0, "end_time": 35.0}
            ],
            "lines": [
                [{"text": "שורה ראשונה", "start": 10.0, "end": 15.0, "words": []}],
                [{"text": "בית שני", "start": 25.0, "end": 30.0, "words": []}]
            ]
        });
        let scribe_ver = json!({
            "timings": [
                {"start_time": 10.5, "end_time": 20.5},
                {"start_time": 26.0, "end_time": 36.0}
            ],
            "lines": [
                [{"text": "שורה ראשונה", "start": 10.5, "end": 15.5, "words": []}],
                [{"text": "בית שני", "start": 26.0, "end": 31.0, "words": []}]
            ]
        });
        let mut last_timing = Map::new();
        last_timing.insert("timing_source".into(), json!("forced_alignment"));
        last_timing.insert(
            "timings".into(),
            if with_blocking {
                json!([{"start_time": 10.0, "end_time": 20.0}, {"start_time": null, "end_time": null}])
            } else {
                fa_ver["timings"].clone()
            },
        );
        last_timing.insert("lines".into(), fa_ver["lines"].clone());
        last_timing.insert(
            "timing_versions".into(),
            json!({
                "forced_alignment": fa_ver,
                "scribe": scribe_ver,
            }),
        );
        last_timing.insert(
            "transcript".into(),
            json!({
                "provider": "elevenlabs",
                "model_id": "scribe_v2",
                "response": {
                    "words": [
                        {"text": "שורה", "start": 10.0, "end": 10.5, "type": "word"},
                        {"text": "ראשונה", "start": 10.6, "end": 11.2, "type": "word"}
                    ]
                }
            }),
        );
        let built_verses = build_verses_from_timing(&verses, &[], &last_timing);
        let diagnostics = evaluate_timing(&verses, &last_timing, Some(60.0), None, false);
        let id = next_timing_id();
        let session = TimingSession {
            verses,
            verse_hints: Vec::new(),
            excluded_scribe_ranges: Vec::new(),
            built_verses,
            last_timing,
            diagnostics,
            singer_path: PathBuf::from("/nonexistent-test-singer.mp3"),
            karaoke_path: None,
            singer_duration: Some(60.0),
            karaoke_duration: None,
            two_versions: false,
            updated_at: Instant::now(),
        };
        (id, session)
    }

    #[test]
    fn parse_verses_cleans_niqqud_and_expands_minified_chorus() {
        let mut args = Map::new();
        args.insert(
            "lyrics".into(),
            json!("הַכֹּל פָּתוּחַ עוֹד לֹא מְאוּחָר\nמַצַּב הָרוּחַ יִשְׁתַּפֵּר מָחָר\n\nבית שני\nשורה שנייה\n\nהכל פתוח עוד לא מאוחר..."),
        );
        let (verses, expanded) = parse_verses_arg(&args).unwrap().unwrap();
        assert_eq!(verses.len(), 3);
        assert_eq!(expanded, 1);
        assert!(!verses[0].contains('\u{05B8}'));
        assert_eq!(verses[2], verses[0]);
    }

    #[test]
    fn choose_timing_source_switches_global_and_per_verse_at_zero_cost() {
        let (tid, session) = sample_timing_session(false);
        store_timing_session(tid.clone(), session);

        let mut args = Map::new();
        args.insert("timing_id".into(), json!(tid));
        args.insert("default_source".into(), json!("forced_alignment"));
        args.insert(
            "verse_overrides".into(),
            json!([{"verse_index": 2, "source": "scribe"}]),
        );

        let res = tool_choose_timing_source(&args).unwrap();
        assert_eq!(res["timing_source"], json!("forced_alignment"));
        assert_eq!(res["overrides_applied"], json!(1));

        let updated = get_timing_session(&tid).unwrap();
        assert_eq!(updated.built_verses[0].start_time, Some(10.0));
        assert_eq!(updated.built_verses[1].start_time, Some(26.0));
    }

    #[tokio::test]
    async fn save_song_rejects_needs_review_when_blocking_issues_remain() {
        let (tid, session) = sample_timing_session(true);
        assert!(session.diagnostics.has_blocking_issues());
        store_timing_session(tid.clone(), session);

        let mut args = Map::new();
        args.insert("title".into(), json!("בדיקה"));
        args.insert("artist".into(), json!("אמן"));
        args.insert("timing_id".into(), json!(tid));
        args.insert("ai_review_status".into(), json!("needs_review"));

        let err = tool_save_song(&args)
            .await
            .expect_err("should block needs_review save with blocking diagnostics");
        assert!(err.contains("blocking timing diagnostics"));
    }

    #[tokio::test]
    async fn fetch_web_page_decodes_hebrew_html_from_local_server() {
        use axum::{http::header, routing::get, Router};

        let app = Router::new().route(
            "/lyrics",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    "<html><body><h1>שיר לדוגמה</h1><p>שורה ראשונה<br>שורה שניה</p></body></html>",
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let mut args = Map::new();
        args.insert("url".into(), json!(format!("http://{}/lyrics", addr)));
        let res = tool_fetch_web_page(&args).await.unwrap();
        let text = res["text"].as_str().unwrap();
        assert!(text.contains("שורה ראשונה"));
        assert!(text.contains("שורה שניה"));
        assert_eq!(res["truncated"], json!(false));

        server.abort();
    }

    #[tokio::test]
    async fn trim_audio_writes_non_destructive_trimmed_mp3() {
        // Generate an 8-second 44.1 kHz mono sine wave MP3 in a temp dir
        let dir = tempfile::tempdir().unwrap();
        let src_path = dir.path().join("source.mp3");
        let rate = 44_100u32;
        let samples: Vec<f32> = (0..(rate * 8))
            .map(|i| (2.0 * std::f32::consts::PI * 440.0 * i as f32 / rate as f32).sin() * 0.2)
            .collect();
        let pcm = audio::Pcm {
            samples,
            rate,
            channels: 1,
        };
        let mp3 = audio::encode_mp3(&pcm, 128).unwrap();
        std::fs::write(&src_path, &mp3).unwrap();

        let mut args = Map::new();
        args.insert("input_path".into(), json!(src_path.to_string_lossy()));
        args.insert("from_seconds".into(), json!(1.5));
        args.insert("to_seconds".into(), json!(7.0));

        let res = tool_trim_audio(&args).await.unwrap();
        let trimmed_path = PathBuf::from(res["path"].as_str().unwrap());
        assert!(trimmed_path.is_file());
        assert_ne!(trimmed_path, src_path);
        let dur = res["duration_seconds"].as_f64().unwrap();
        assert!(
            (dur - 5.5).abs() < 0.4,
            "unexpected trimmed duration {}",
            dur
        );
        let _ = std::fs::remove_file(&trimmed_path);
    }

    #[test]
    fn inspect_verse_timing_returns_raw_scribe_window_hints_and_ranges() {
        let (tid, mut session) = sample_timing_session(false);
        session.verse_hints = vec![
            VerseAlignmentHint {
                alignment_text: Some("שורה [שורה] ראשונה\nשורה שניה".into()),
                timing_mode: None,
            },
            VerseAlignmentHint {
                alignment_text: None,
                timing_mode: Some("line_sweep".into()),
            },
        ];
        session.excluded_scribe_ranges = vec![(11.5, 12.2)];
        store_timing_session(tid.clone(), session);

        let mut args = Map::new();
        args.insert("timing_id".into(), json!(tid));
        args.insert("verses".into(), json!([1, 2]));
        args.insert("margin_seconds".into(), json!(2.0));

        let res = tool_inspect_verse_timing(&args).unwrap();
        assert_eq!(res["ok"], json!(true));
        assert_eq!(res["timing_id"], json!(tid));
        assert_eq!(
            res["excluded_scribe_ranges"],
            json!([{"start": 11.5, "end": 12.2}])
        );
        let v1 = &res["verses"][0];
        assert_eq!(v1["verse"], json!(1));
        assert_eq!(
            v1["alignment_hint"]["alignment_text"],
            json!("שורה [שורה] ראשונה\nשורה שניה")
        );
        assert_eq!(v1["fa_range"]["start"], json!(10.0));
        assert_eq!(v1["scribe_range"]["start"], json!(10.5));
        let words = v1["scribe_window"]["words"].as_array().unwrap();
        assert_eq!(words.len(), 2);
        assert_eq!(words[0]["t"], json!("שורה"));
        let v2 = &res["verses"][1];
        assert_eq!(v2["alignment_hint"]["timing_mode"], json!("line_sweep"));
    }

    #[test]
    fn apply_alignment_hints_arg_validates_brackets_and_modes() {
        let verses = vec!["אני שר את השיר".to_string(), "לה לה לה".to_string()];
        let mut ok_args = Map::new();
        ok_args.insert(
            "alignment_hints".into(),
            json!([
                {"verse_index": 1, "alignment_text": "אני שר [אני שר] את השיר"},
                {"verse_index": 2, "timing_mode": "line_sweep"}
            ]),
        );
        let hints = apply_alignment_hints_arg(&ok_args, &verses, &[]).unwrap();
        assert_eq!(
            hints[0].alignment_text.as_deref(),
            Some("אני שר [אני שר] את השיר")
        );
        assert!(hints[1].is_line_sweep());

        // Mismatched non-bracketed words must be rejected
        let mut bad_args = Map::new();
        bad_args.insert(
            "alignment_hints".into(),
            json!([{"verse_index": 1, "alignment_text": "מילים אחרות לגמרי"}]),
        );
        let err = apply_alignment_hints_arg(&bad_args, &verses, &[]).unwrap_err();
        assert!(err.contains("Verse 1"));
    }

    #[tokio::test]
    async fn save_song_defaults_to_dark_text_color_and_attaches_background_in_followup_call() {
        let test_home =
            std::env::temp_dir().join(format!("singalong-mcp-prep-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&test_home);
        crate::config::init(test_home);

        let unique_title = format!("MCP Dark Text Test {}", telemetry::new_attempt_id());
        let mut create_args = Map::new();
        create_args.insert("title".into(), json!(unique_title));
        create_args.insert("artist".into(), json!("בדיקה"));
        create_args.insert("lyrics".into(), json!("שורה ראשונה\nשורה שניה"));
        create_args.insert("initial_lyrics".into(), json!("שורה מקורית\nשורה שניה"));
        create_args.insert("summary_he".into(), json!("שיר בדיקה נשמר"));
        create_args.insert("notes_for_reviewer_he".into(), json!(["בדוק פזמון"]));

        let created = tool_save_song(&create_args).await.unwrap();
        let song_id = created["song_id"].as_str().unwrap().to_string();
        let chosen_color = created["text_color"].as_str().unwrap().to_string();

        assert_eq!(created["created"], json!(true));
        assert_eq!(created["has_background"], json!(false));
        assert_eq!(created["recommended_background_tone"], json!("light"));
        assert_eq!(
            created["text_bg_color"],
            json!(theme::DEFAULT_TEXT_BG_COLOR)
        );
        assert!(theme::is_hex_color(&chosen_color));
        assert_ne!(chosen_color.to_lowercase(), "#ffffff");
        assert!(!is_light_hex(&chosen_color));

        // Step 2: attach a 16:9 PNG background as the final action after the song is imported
        let dir = tempfile::tempdir().unwrap();
        let png_path = dir.path().join("bg.png");
        let (w, h) = (320usize, 180usize);
        let rgb = vec![245u8; w * h * 3]; // light pastel/cream image matching dark text
        let mut png_bytes = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png_bytes, w as u32, h as u32);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().unwrap();
            writer.write_image_data(&rgb).unwrap();
        }
        std::fs::write(&png_path, &png_bytes).unwrap();

        let mut bg_args = Map::new();
        bg_args.insert("song_id".into(), json!(song_id));
        bg_args.insert(
            "background_image_path".into(),
            json!(png_path.to_string_lossy()),
        );

        let updated = tool_save_song(&bg_args).await.unwrap();
        assert_eq!(updated["created"], json!(false));
        assert_eq!(updated["has_background"], json!(true));
        assert_eq!(updated["text_color"], json!(chosen_color));
        assert_eq!(updated["recommended_background_tone"], json!("light"));

        // Simulate app restart (drop in-memory session) and Studio autosave (no ai_review fields sent)
        agent_sessions::remove(&song_id);
        let mut autosave_song = storage::get_song(&song_id).unwrap();
        autosave_song.ai_review_status = None;
        autosave_song.ai_review_summary = None;
        autosave_song.ai_review_details = None;
        storage::save_song(autosave_song, None, None).unwrap();

        let stored = storage::get_song(&song_id).unwrap();
        assert_eq!(stored.theme.as_deref(), Some("ai"));
        assert_eq!(stored.has_background, Some(true));
        assert_eq!(stored.text_color.as_deref(), Some(chosen_color.as_str()));
        assert_eq!(
            stored.background_text_color.as_deref(),
            Some(chosen_color.as_str())
        );
        assert_eq!(stored.ai_review_status.as_deref(), Some("needs_review"));
        assert_eq!(stored.ai_review_summary.as_deref(), Some("שיר בדיקה נשמר"));
        let details = stored
            .ai_review_details
            .as_ref()
            .expect("review details should survive background attach, restart, and autosave");
        assert_eq!(details.notes_for_reviewer_he, vec!["בדוק פזמון"]);
        assert_eq!(
            details.initial_lyrics.as_deref(),
            Some("שורה מקורית\nשורה שניה")
        );
        assert_eq!(stored.verses.len(), 1);
        assert!(storage::background_path(&song_id).is_file());

        // Approving the song must clear ai_review_status, ai_review_summary, and ai_review_details
        let approved = storage::approve_song_review(&song_id).unwrap().unwrap();
        assert!(approved.ai_review_status.is_none());
        assert!(approved.ai_review_summary.is_none());
        assert!(approved.ai_review_details.is_none());

        let _ = storage::delete_song(&song_id);
    }
}
